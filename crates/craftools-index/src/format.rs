//! Chunk 二进制格式（docs/INDEX_FORMAT.md §2）与 manifest 结构。
//!
//! 只读打开时用 `memmap2` 映射，访问器直接从映射页读取，不做整块反序列化。

use crate::util::{align8, join_path_str, truncate_utf8};
use anyhow::{bail, Context, Result};
use memmap2::Mmap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::Mutex;

pub const MAGIC: &[u8; 8] = b"CRFTCHK1";
pub const FORMAT_VERSION: u32 = 1;
pub const HEADER_SIZE: usize = 64;

pub const META_LEN_MASK: u32 = 0xff;
pub const META_IS_DIR: u32 = 1 << 8;
pub const META_IS_ASCII: u32 = 1 << 9;
pub const META_HIDDEN: u32 = 1 << 10;
pub const META_SYSTEM: u32 = 1 << 11;
pub const META_READONLY: u32 = 1 << 12;
pub const PARENT_TOP: u32 = u32::MAX;

/// `size[i] == u32::MAX` 时表示大小在溢出表中（≥ u32::MAX）。
pub const SIZE_SENTINEL: u32 = u32::MAX;

// ---------------------------------------------------------------------------
// manifest.json
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub config_hash: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub chunks: Vec<ChunkManifestEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChunkManifestEntry {
    pub id: String,
    pub root: String,
    pub top: String,
    pub file: String,
    #[serde(default)]
    pub entry_count: u64,
    #[serde(default)]
    pub name_bytes: u64,
    #[serde(default)]
    pub file_size: u64,
    #[serde(default)]
    pub crc32: String,
    #[serde(default)]
    pub complete: bool,
    #[serde(default)]
    pub built_at: u64,
}

// ---------------------------------------------------------------------------
// 序列化（构建器写入）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct EntryRecord {
    pub name: String,
    pub is_dir: bool,
    pub parent: u32,
    pub size: u64,
    pub mtime: u32,
    pub hidden: bool,
    pub system: bool,
    pub readonly: bool,
}

pub struct SerializedChunk {
    pub bytes: Vec<u8>,
    pub crc32: u32,
    pub entry_count: u64,
    pub name_bytes: u64,
    pub file_size: u64,
}

fn put_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// 按文档 §2 布局序列化 chunk。所有段 8 字节对齐。
pub fn serialize_chunk(entries: &[EntryRecord]) -> SerializedChunk {
    let n = entries.len();
    let meta_off = HEADER_SIZE;
    let name_off_off = align8(meta_off + 4 * n);
    let names_off = align8(name_off_off + 4 * n);

    let mut names: Vec<u8> = Vec::with_capacity(n * 24);
    let mut name_offs: Vec<u32> = Vec::with_capacity(n);
    let mut metas: Vec<u32> = Vec::with_capacity(n);
    for e in entries {
        name_offs.push(names.len() as u32);
        let raw = e.name.as_bytes();
        let bytes = if raw.len() > 255 {
            truncate_utf8(&e.name, 255).as_bytes()
        } else {
            raw
        };
        names.extend_from_slice(bytes);
        let mut m = bytes.len() as u32;
        if e.is_dir {
            m |= META_IS_DIR;
        }
        if e.name.is_ascii() {
            m |= META_IS_ASCII;
        }
        if e.hidden {
            m |= META_HIDDEN;
        }
        if e.system {
            m |= META_SYSTEM;
        }
        if e.readonly {
            m |= META_READONLY;
        }
        metas.push(m);
    }
    let names_len = names.len();
    let parent_off = align8(names_off + names_len);
    let size_off = align8(parent_off + 4 * n);
    let mtime_off = align8(size_off + 4 * n);
    let cold_end = align8(mtime_off + 4 * n);

    let mut large: Vec<(u32, u64)> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        if e.size >= SIZE_SENTINEL as u64 {
            large.push((i as u32, e.size));
        }
    }
    let total_len = if large.is_empty() {
        cold_end
    } else {
        cold_end + 8 + 16 * large.len()
    };
    let mut buf = vec![0u8; total_len];
    buf[0..8].copy_from_slice(MAGIC);
    put_u32(&mut buf, 8, FORMAT_VERSION);
    put_u32(&mut buf, 12, n as u32);
    put_u64(&mut buf, 16, meta_off as u64);
    put_u64(&mut buf, 24, name_off_off as u64);
    put_u64(&mut buf, 32, names_off as u64);
    put_u64(&mut buf, 40, names_len as u64);
    put_u64(&mut buf, 48, parent_off as u64);
    put_u64(&mut buf, 56, cold_end as u64);

    for i in 0..n {
        put_u32(&mut buf, meta_off + 4 * i, metas[i]);
        put_u32(&mut buf, name_off_off + 4 * i, name_offs[i]);
        put_u32(&mut buf, parent_off + 4 * i, entries[i].parent);
        let sz = if entries[i].size >= SIZE_SENTINEL as u64 {
            SIZE_SENTINEL
        } else {
            entries[i].size as u32
        };
        put_u32(&mut buf, size_off + 4 * i, sz);
        put_u32(&mut buf, mtime_off + 4 * i, entries[i].mtime);
    }
    buf[names_off..names_off + names_len].copy_from_slice(&names);
    if !large.is_empty() {
        put_u32(&mut buf, cold_end, large.len() as u32);
        for (k, (idx, size)) in large.iter().enumerate() {
            let off = cold_end + 8 + 16 * k;
            put_u32(&mut buf, off, *idx);
            put_u32(&mut buf, off + 4, 0);
            put_u64(&mut buf, off + 8, *size);
        }
    }
    let crc32 = crc32fast::hash(&buf);
    SerializedChunk {
        bytes: buf,
        crc32,
        entry_count: n as u64,
        name_bytes: names_len as u64,
        file_size: cold_end as u64,
    }
}

// ---------------------------------------------------------------------------
// 只读 mmap 视图
// ---------------------------------------------------------------------------

/// 惰性构建的“父子目录索引”（CSR 布局）：仅在增量 diff / 对账需要查子项时构建。
pub struct ChildrenIndex {
    offsets: Vec<u32>,
    children: Vec<u32>,
}

impl ChildrenIndex {
    fn build(chunk: &Chunk) -> Self {
        let n = chunk.n;
        let slots = n + 1; // slot n 表示父为 PARENT_TOP 的顶层条目
        let mut counts = vec![0u32; slots];
        for i in 0..n {
            let p = chunk.parent(i);
            let s = if p == PARENT_TOP {
                n
            } else if (p as usize) < n {
                p as usize
            } else {
                continue;
            };
            counts[s] = counts[s].saturating_add(1);
        }
        let mut offsets = vec![0u32; slots + 1];
        let mut acc: u32 = 0;
        for s in 0..slots {
            offsets[s] = acc;
            acc = acc.saturating_add(counts[s]);
        }
        offsets[slots] = acc;
        let mut cursor = offsets.clone();
        let mut children = vec![0u32; acc as usize];
        for i in 0..n {
            let p = chunk.parent(i);
            let s = if p == PARENT_TOP {
                n
            } else if (p as usize) < n {
                p as usize
            } else {
                continue;
            };
            let c = cursor[s] as usize;
            if c < children.len() {
                children[c] = i as u32;
                cursor[s] += 1;
            }
        }
        Self { offsets, children }
    }

    pub fn children_of(&self, parent: u32, n: usize) -> &[u32] {
        let s = if parent == PARENT_TOP {
            n
        } else {
            parent as usize
        };
        if s + 1 >= self.offsets.len() {
            return &[];
        }
        let a = self.offsets[s] as usize;
        let b = self.offsets[s + 1] as usize;
        &self.children[a..b]
    }
}

pub struct Chunk {
    pub uid: u64,
    pub info: ChunkManifestEntry,
    pub is_root_chunk: bool,
    pub top_key: String,
    pub root_key: String,
    /// 本会话从 manifest 加载（需要后台对账）；本次新构建的 chunk 为 false。
    pub needs_reconcile: bool,
    /// 目录条目数（打开时扫描热区得到）
    pub dir_count: usize,
    mmap: Mmap,
    n: usize,
    meta_off: usize,
    name_off_off: usize,
    names_off: usize,
    names_len: usize,
    parent_off: usize,
    size_off: usize,
    mtime_off: usize,
    large: Vec<(u32, u64)>,
    children: Mutex<Option<ChildrenIndex>>,
}

impl std::fmt::Debug for Chunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chunk")
            .field("id", &self.info.id)
            .field("top", &self.info.top)
            .field("n", &self.n)
            .field("uid", &self.uid)
            .finish()
    }
}

impl Chunk {
    /// 打开并校验一个 chunk 文件（magic/version/偏移/CRC32），成功则建立只读映射。
    pub fn open(
        path: &Path,
        info: ChunkManifestEntry,
        uid: u64,
        needs_reconcile: bool,
    ) -> Result<Chunk> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let len = file.metadata()?.len() as usize;
        if len < HEADER_SIZE {
            bail!("chunk too small: {} bytes", len);
        }
        // SAFETY: 只读映射一个已完成的 chunk 文件；文件在映射生命周期内可能被 rename 替换，
        // 但旧映射仍指向旧文件数据，不会出现悬垂。
        let mmap =
            unsafe { Mmap::map(&file) }.with_context(|| format!("mmap {}", path.display()))?;
        if mmap.len() < HEADER_SIZE {
            bail!("chunk mmap too small");
        }
        if &mmap[0..8] != MAGIC {
            bail!("bad chunk magic");
        }
        let rd_u32 = |o: usize| -> u32 {
            u32::from_le_bytes([mmap[o], mmap[o + 1], mmap[o + 2], mmap[o + 3]])
        };
        let rd_u64 = |o: usize| -> u64 {
            let mut b = [0u8; 8];
            b.copy_from_slice(&mmap[o..o + 8]);
            u64::from_le_bytes(b)
        };
        let version = rd_u32(8);
        if version != FORMAT_VERSION {
            bail!("unsupported chunk version {}", version);
        }
        let n = rd_u32(12) as usize;
        if n as u64 != info.entry_count {
            bail!(
                "entry_count mismatch: header {} manifest {}",
                n,
                info.entry_count
            );
        }
        let meta_off = rd_u64(16) as usize;
        let name_off_off = rd_u64(24) as usize;
        let names_off = rd_u64(32) as usize;
        let names_len = rd_u64(40) as usize;
        let parent_off = rd_u64(48) as usize;
        let file_size = rd_u64(56) as usize;

        // 用带溢出检查的方式重算布局（不信任 header 之外的内容）。
        let layout_end: Option<(usize, usize)> = (|| {
            let mut off = HEADER_SIZE;
            if meta_off != off {
                return None;
            }
            off = off.checked_add(n.checked_mul(4)?)?;
            off = off.checked_add(7)? & !7;
            if name_off_off != off {
                return None;
            }
            off = off.checked_add(n.checked_mul(4)?)?;
            off = off.checked_add(7)? & !7;
            if names_off != off || names_len > mmap.len() {
                return None;
            }
            off = off.checked_add(names_len)?;
            off = off.checked_add(7)? & !7;
            if parent_off != off {
                return None;
            }
            off = off.checked_add(n.checked_mul(4)?)?;
            off = off.checked_add(7)? & !7;
            let size_off = off;
            off = off.checked_add(n.checked_mul(4)?)?;
            off = off.checked_add(7)? & !7;
            let mtime_off = off;
            off = off.checked_add(n.checked_mul(4)?)?;
            off = off.checked_add(7)? & !7;
            if file_size != off {
                return None;
            }
            Some((size_off, mtime_off))
        })();
        let Some((size_off, mtime_off)) = layout_end else {
            bail!("chunk layout invalid");
        };
        if mmap.len() < file_size {
            bail!("chunk truncated: {} < {}", mmap.len(), file_size);
        }
        // CRC32 校验
        let expect = u32::from_str_radix(info.crc32.trim(), 16)
            .map_err(|_| anyhow::anyhow!("chunk crc32 invalid: {}", info.crc32))?;
        let actual = crc32fast::hash(&mmap[..]);
        if expect == 0 || expect != actual {
            bail!(
                "chunk crc32 mismatch: manifest {:08x} actual {:08x}",
                expect,
                actual
            );
        }

        let mut large = Vec::new();
        if mmap.len() >= file_size + 8 {
            let count = rd_u32(file_size) as usize;
            let need = file_size
                .checked_add(8)
                .and_then(|x| count.checked_mul(16).and_then(|b| x.checked_add(b)));
            if need.is_none_or(|e| e > mmap.len()) {
                bail!("chunk overflow table truncated");
            }
            large.reserve(count.min(1 << 20));
            for k in 0..count {
                let off = file_size + 8 + 16 * k;
                let idx = rd_u32(off);
                let mut b = [0u8; 8];
                b.copy_from_slice(&mmap[off + 8..off + 16]);
                large.push((idx, u64::from_le_bytes(b)));
            }
            large.sort_unstable_by_key(|(k, _)| *k);
            large.dedup_by_key(|(k, _)| *k);
        }

        let top_key = crate::util::path_key(Path::new(&info.top));
        let root_key = crate::util::path_key(Path::new(&info.root));
        let is_root_chunk = top_key == root_key;
        let mut dir_count = 0usize;
        for i in 0..n {
            let off = meta_off + i * 4;
            let m = u32::from_le_bytes([mmap[off], mmap[off + 1], mmap[off + 2], mmap[off + 3]]);
            if m & META_IS_DIR != 0 {
                dir_count += 1;
            }
        }
        Ok(Chunk {
            uid,
            info,
            is_root_chunk,
            top_key,
            root_key,
            needs_reconcile,
            dir_count,
            mmap,
            n,
            meta_off,
            name_off_off,
            names_off,
            names_len,
            parent_off,
            size_off,
            mtime_off,
            large,
            children: Mutex::new(None),
        })
    }

    #[inline(always)]
    fn read_u32_at(&self, off: usize) -> u32 {
        // SAFETY: 显式边界检查后 off..off+4 位于映射内；read_unaligned 不要求对齐。
        assert!(
            off.checked_add(4).is_some_and(|end| end <= self.mmap.len()),
            "chunk read out of bounds: off={off}, len={}",
            self.mmap.len()
        );
        unsafe { (self.mmap.as_ptr().add(off) as *const u32).read_unaligned() }.to_le()
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.n
    }

    #[inline(always)]
    pub fn meta(&self, i: usize) -> u32 {
        assert!(i < self.n, "chunk index out of bounds: {i} >= {}", self.n);
        self.read_u32_at(self.meta_off + i * 4)
    }

    #[inline(always)]
    pub fn name_off(&self, i: usize) -> u32 {
        assert!(i < self.n, "chunk index out of bounds: {i} >= {}", self.n);
        self.read_u32_at(self.name_off_off + i * 4)
    }

    #[inline(always)]
    pub fn name_bytes(&self, i: usize, meta: u32) -> &[u8] {
        let off = self.name_off(i) as usize;
        let len = (meta & META_LEN_MASK) as usize;
        match off.checked_add(len) {
            Some(end) if end <= self.names_len => {
                &self.mmap[self.names_off + off..self.names_off + end]
            }
            _ => &[],
        }
    }

    pub fn name_string(&self, i: usize) -> String {
        let m = self.meta(i);
        String::from_utf8_lossy(self.name_bytes(i, m)).into_owned()
    }

    #[inline(always)]
    pub fn parent(&self, i: usize) -> u32 {
        assert!(i < self.n, "chunk index out of bounds: {i} >= {}", self.n);
        self.read_u32_at(self.parent_off + i * 4)
    }

    #[inline(always)]
    pub fn mtime(&self, i: usize) -> u32 {
        assert!(i < self.n, "chunk index out of bounds: {i} >= {}", self.n);
        self.read_u32_at(self.mtime_off + i * 4)
    }

    #[inline(always)]
    pub fn size(&self, i: usize) -> u64 {
        assert!(i < self.n, "chunk index out of bounds: {i} >= {}", self.n);
        let v = self.read_u32_at(self.size_off + i * 4);
        if v == SIZE_SENTINEL {
            self.large_size(i).unwrap_or(v as u64)
        } else {
            v as u64
        }
    }

    fn large_size(&self, i: usize) -> Option<u64> {
        let key = i as u32;
        if self.large.len() <= 8 {
            self.large.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
        } else {
            self.large
                .binary_search_by_key(&key, |(k, _)| *k)
                .ok()
                .map(|p| self.large[p].1)
        }
    }

    pub fn top(&self) -> &str {
        &self.info.top
    }

    /// 取得（必要时构建）子项索引后执行闭包。
    pub fn with_children<R>(&self, f: impl FnOnce(&ChildrenIndex) -> R) -> R {
        let mut g = self.children.lock().unwrap_or_else(|p| p.into_inner());
        if g.is_none() {
            *g = Some(ChildrenIndex::build(self));
        }
        f(g.as_ref().expect("children index"))
    }

    /// 某目录条目的直接子项下标；根 chunk 用 `parent = PARENT_TOP` 取顶层文件。
    pub fn children_of(&self, parent: u32) -> Vec<u32> {
        self.with_children(|ci| ci.children_of(parent, self.n).to_vec())
    }

    /// 在 `parent` 目录中按名字（不区分大小写）查找直接子目录项。
    pub fn find_child_dir(&self, parent: u32, name: &str) -> Option<u32> {
        self.with_children(|ci| {
            ci.children_of(parent, self.n).iter().copied().find(|&c| {
                let m = self.meta(c as usize);
                if m & META_IS_DIR == 0 {
                    return false;
                }
                self.name_bytes(c as usize, m)
                    .eq_ignore_ascii_case(name.as_bytes())
            })
        })
    }

    /// 沿相对路径分量（相对 chunk 的 top）解析目录条目下标；空分量返回 Some(0)（top 自身）。
    pub fn resolve_dir(&self, rel_components: &[&str]) -> Option<u32> {
        if self.is_root_chunk {
            return None;
        }
        let mut cur: u32 = 0;
        for comp in rel_components {
            cur = self.find_child_dir(cur, comp)?;
        }
        Some(cur)
    }

    /// 重建条目完整路径（原始大小写）。`cache` 为本次查询/批次内的下标→路径缓存。
    pub fn path_of(&self, idx: usize, cache: &mut HashMap<u32, String>) -> String {
        let top = self.info.top.as_str();
        if idx >= self.n {
            return top.to_string();
        }
        if let Some(p) = cache.get(&(idx as u32)) {
            return p.clone();
        }
        if self.is_root_chunk {
            let p = join_path_str(top, &self.name_string(idx));
            if cache.len() < 65536 {
                cache.insert(idx as u32, p.clone());
            }
            return p;
        }
        if idx == 0 {
            return top.to_string();
        }
        let mut chain: Vec<u32> = Vec::new();
        let mut cur = idx as u32;
        let base: String;
        loop {
            if cur == 0 || cur == PARENT_TOP {
                base = top.to_string();
                break;
            }
            if let Some(p) = cache.get(&cur) {
                base = p.clone();
                break;
            }
            if (cur as usize) >= self.n {
                base = top.to_string();
                break;
            }
            chain.push(cur);
            let pa = self.parent(cur as usize);
            if pa == cur || (pa as usize) >= self.n {
                base = top.to_string();
                break;
            }
            cur = pa;
        }
        let mut path = base;
        for &ci in chain.iter().rev() {
            path = join_path_str(&path, &self.name_string(ci as usize));
            if cache.len() < 65536 {
                cache.insert(ci, path.clone());
            }
        }
        path
    }
}
