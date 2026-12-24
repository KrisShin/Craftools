//! 目录枚举、chunk 构建与原子落盘。

use crate::format::{
    serialize_chunk, ChunkManifestEntry, EntryRecord, Manifest, PARENT_TOP,
};
use crate::rules::CompiledRules;
use crate::util::{self, join_path_str, path_display};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// 单个目录项/文件项的元数据快照。
#[derive(Clone, Debug)]
pub struct FileMeta {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: u32,
    pub hidden: bool,
    pub system: bool,
    pub readonly: bool,
}

impl FileMeta {
    pub fn from_metadata(name: String, md: &fs::Metadata) -> Option<FileMeta> {
        let attrs = md.file_attributes();
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY != 0) || md.is_dir();
        Some(FileMeta {
            name,
            is_dir,
            size: if is_dir { 0 } else { md.len() },
            mtime: util::unix_from_filetime(md.last_write_time()),
            hidden: attrs & FILE_ATTRIBUTE_HIDDEN != 0,
            system: attrs & FILE_ATTRIBUTE_SYSTEM != 0,
            readonly: attrs & FILE_ATTRIBUTE_READONLY != 0,
        })
    }
}

/// 读取目录一级子项（跳过重解析点/符号链接），按名称排序。权限错误通过 `errors` 计数。
pub fn read_dir_entries(dir: &Path, errors: &AtomicU64) -> io::Result<Vec<FileMeta>> {
    let rd = fs::read_dir(dir)?;
    let mut out = Vec::new();
    for ent in rd {
        let ent = match ent {
            Ok(e) => e,
            Err(_) => {
                errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        let ft = match ent.file_type() {
            Ok(ft) => ft,
            Err(_) => {
                errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        if ft.is_symlink() {
            continue;
        }
        let md = match ent.metadata() {
            Ok(m) => m,
            Err(_) => {
                errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        let name = ent.file_name().to_string_lossy().into_owned();
        if let Some(fm) = FileMeta::from_metadata(name, &md) {
            out.push(fm);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

// ---------------------------------------------------------------------------
// chunk 任务发现
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ChunkTask {
    pub id: String,
    pub root: PathBuf,
    pub top: PathBuf,
    pub is_root_chunk: bool,
}

/// 枚举每个根的一级子目录（各成一个 chunk 任务）+ 根自身（存放根下直接文件的 chunk）。
/// `existing` 为 manifest 中已有的 `top_key → id` 映射，尽量保持 id 稳定。
pub fn discover_tasks(
    roots: &[PathBuf],
    rules: &CompiledRules,
    existing: &HashMap<String, String>,
    excluded: &AtomicU64,
    errors: &AtomicU64,
) -> Vec<ChunkTask> {
    let mut cands: Vec<(String, PathBuf, PathBuf, bool)> = Vec::new();
    let mut seen_roots: HashSet<String> = HashSet::new();
    for r in roots {
        let root = util::normalize_root(r);
        let rk = util::path_key(&root);
        if !seen_roots.insert(rk) {
            continue;
        }
        let md = match fs::metadata(&root) {
            Ok(m) if m.is_dir() => m,
            _ => {
                errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        let _ = md;
        // 根自身 chunk（存放根目录下直接文件）
        let root_key = util::path_key(&root);
        cands.push((
            root_key,
            root.clone(),
            root.clone(),
            true,
        ));
        match read_dir_entries(&root, errors) {
            Ok(items) => {
                for it in items {
                    if !it.is_dir {
                        continue;
                    }
                    let p = root.join(&it.name);
                    if rules.is_excluded(&p, &it.name) {
                        excluded.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    let k = util::path_key(&p);
                    cands.push((k.clone(), root.clone(), p, false));
                }
            }
            Err(_) => {
                errors.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    cands.sort_by(|a, b| a.0.cmp(&b.0));
    cands.dedup_by(|a, b| a.0 == b.0);

    let mut used: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(cands.len());
    for (key, root, top, is_root_chunk) in cands {
        let mut id = match existing.get(&key) {
            Some(id) if !id.is_empty() && !used.contains(id) => id.clone(),
            _ => util::sanitize_id(&key),
        };
        if used.contains(&id) {
            let base = id.clone();
            let mut n = 2u32;
            loop {
                let cand = format!("{}_{}", base, n);
                if !used.contains(&cand) {
                    id = cand;
                    break;
                }
                n += 1;
            }
        }
        used.insert(id.clone());
        out.push(ChunkTask {
            id,
            root,
            top,
            is_root_chunk,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// 扫描
// ---------------------------------------------------------------------------

pub struct ScanCounters<'a> {
    pub progress: &'a AtomicU64,
    pub excluded: &'a AtomicU64,
    pub errors: &'a AtomicU64,
}

pub struct ScanOutcome {
    pub entries: Vec<EntryRecord>,
    pub aborted: bool,
}

struct Frame {
    path: PathBuf,
    idx: u32,
    children: Vec<FileMeta>,
    pos: usize,
    loaded: bool,
}

/// 扫描一个 chunk 对应的子树（DFS 先序：目录条目先占下标再递归子项）。
pub fn scan_chunk(
    task: &ChunkTask,
    rules: &CompiledRules,
    stop: &AtomicBool,
    ctr: &ScanCounters,
) -> ScanOutcome {
    if task.is_root_chunk {
        let mut out = Vec::new();
        match read_dir_entries(&task.top, ctr.errors) {
            Ok(items) => {
                for m in items {
                    if m.is_dir {
                        continue;
                    }
                    out.push(EntryRecord {
                        name: m.name,
                        is_dir: false,
                        parent: PARENT_TOP,
                        size: m.size,
                        mtime: m.mtime,
                        hidden: m.hidden,
                        system: m.system,
                        readonly: m.readonly,
                    });
                    ctr.progress.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(_) => {
                ctr.errors.fetch_add(1, Ordering::Relaxed);
            }
        }
        return ScanOutcome {
            entries: out,
            aborted: false,
        };
    }

    let md = match fs::metadata(&task.top) {
        Ok(m) if m.is_dir() => m,
        _ => {
            ctr.errors.fetch_add(1, Ordering::Relaxed);
            return ScanOutcome {
                entries: Vec::new(),
                aborted: false,
            };
        }
    };
    let top_name = task
        .top
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path_display(&task.top).into_owned());
    let top_meta = match FileMeta::from_metadata(top_name, &md) {
        Some(m) => m,
        None => {
            ctr.errors.fetch_add(1, Ordering::Relaxed);
            return ScanOutcome {
                entries: Vec::new(),
                aborted: false,
            };
        }
    };
    let mut entries: Vec<EntryRecord> = Vec::with_capacity(256);
    entries.push(EntryRecord {
        name: top_meta.name,
        is_dir: true,
        parent: PARENT_TOP,
        size: 0,
        mtime: top_meta.mtime,
        hidden: top_meta.hidden,
        system: top_meta.system,
        readonly: top_meta.readonly,
    });
    ctr.progress.fetch_add(1, Ordering::Relaxed);

    let mut stack: Vec<Frame> = Vec::new();
    stack.push(Frame {
        path: task.top.clone(),
        idx: 0,
        children: Vec::new(),
        pos: 0,
        loaded: false,
    });

    while !stack.is_empty() {
        if stop.load(Ordering::Relaxed) {
            return ScanOutcome {
                entries: Vec::new(),
                aborted: true,
            };
        }
        let ti = stack.len() - 1;
        if !stack[ti].loaded {
            stack[ti].loaded = true;
            match read_dir_entries(&stack[ti].path, ctr.errors) {
                Ok(items) => stack[ti].children = items,
                Err(_) => {
                    ctr.errors.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if stack[ti].pos >= stack[ti].children.len() {
            stack.pop();
            continue;
        }
        let child = stack[ti].children[stack[ti].pos].clone();
        stack[ti].pos += 1;
        let parent_idx = stack[ti].idx;
        if entries.len() >= u32::MAX as usize - 1 {
            // 超过单 chunk 下标上限，停止展开（实际不可达）
            break;
        }
        let idx = entries.len() as u32;
        entries.push(EntryRecord {
            name: child.name.clone(),
            is_dir: child.is_dir,
            parent: parent_idx,
            size: if child.is_dir { 0 } else { child.size },
            mtime: child.mtime,
            hidden: child.hidden,
            system: child.system,
            readonly: child.readonly,
        });
        ctr.progress.fetch_add(1, Ordering::Relaxed);
        if child.is_dir {
            let child_path = stack[ti].path.join(&child.name);
            if rules.is_excluded(&child_path, &child.name) {
                ctr.excluded.fetch_add(1, Ordering::Relaxed);
            } else {
                stack.push(Frame {
                    path: child_path,
                    idx,
                    children: Vec::new(),
                    pos: 0,
                    loaded: false,
                });
            }
        }
    }
    ScanOutcome {
        entries,
        aborted: false,
    }
}

/// 递归枚举一个新建目录的子树（用于运行期增量：新目录/重命名目录），输出各子项的完整显示路径。
/// 不展开被排除目录（但目录条目本身仍输出）；跳过重解析点；不包含 `dir` 自身。
pub fn enumerate_subtree(
    dir: &Path,
    rules: &CompiledRules,
    excluded: &AtomicU64,
    errors: &AtomicU64,
    out: &mut Vec<(String, FileMeta)>,
) {
    let disp = path_display(dir).into_owned();
    let mut stack: Vec<(PathBuf, String)> = vec![(dir.to_path_buf(), disp)];
    while let Some((path, disp)) = stack.pop() {
        match read_dir_entries(&path, errors) {
            Ok(items) => {
                let mut subdirs = Vec::new();
                for it in items {
                    let cdisp = join_path_str(&disp, &it.name);
                    if it.is_dir {
                        let cpath = path.join(&it.name);
                        if rules.is_excluded(&cpath, &it.name) {
                            excluded.fetch_add(1, Ordering::Relaxed);
                        } else {
                            subdirs.push((cpath, cdisp.clone()));
                        }
                    }
                    out.push((cdisp, it));
                }
                for s in subdirs.into_iter().rev() {
                    stack.push(s);
                }
            }
            Err(_) => {
                errors.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 落盘
// ---------------------------------------------------------------------------

static NEXT_GEN: AtomicU64 = AtomicU64::new(0);

/// 写 chunk 文件：先写 `chunks/<id>.craftoolsc.tmp`，sync 后 rename 覆盖；若旧文件仍被映射导致
/// rename 失败，则回退为带时间戳/序号的版本化文件名，并返回相对 manifest 的路径。
pub fn write_chunk_file(data_dir: &Path, id: &str, bytes: &[u8]) -> io::Result<String> {
    let dir = data_dir.join("chunks");
    fs::create_dir_all(&dir)?;
    let primary = dir.join(format!("{}.craftoolsc", id));
    let tmp = dir.join(format!("{}.craftoolsc.tmp", id));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
    }
    let mut last_err: Option<io::Error> = None;
    for attempt in 0..3 {
        match fs::rename(&tmp, &primary) {
            Ok(()) => return Ok(format!("chunks/{}.craftoolsc", id)),
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
    // 回退：版本化文件名（避免覆盖仍被 mmap 的旧文件）
    let gen = format!(
        "{}-{}-{}",
        id,
        util::now_unix(),
        NEXT_GEN.fetch_add(1, Ordering::Relaxed)
    );
    let alt_name = format!("{}.craftoolsc", gen);
    let alt = dir.join(&alt_name);
    match fs::rename(&tmp, &alt) {
        Ok(()) => Ok(format!("chunks/{}", alt_name)),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(last_err.unwrap_or(e))
        }
    }
}

pub fn write_manifest(data_dir: &Path, manifest: &Manifest) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(manifest)
        .map_err(io::Error::other)?;
    util::write_atomic(&data_dir.join("manifest.json"), &json)
}

/// 构建单个 chunk 并落盘，返回 (manifest 条目, 新 chunk 供引擎 mmap)。
pub fn build_chunk_to_disk(
    data_dir: &Path,
    task: &ChunkTask,
    rules: &CompiledRules,
    stop: &AtomicBool,
    ctr: &ScanCounters,
) -> anyhow::Result<Option<(ChunkManifestEntry, crate::format::Chunk)>> {
    let outcome = scan_chunk(task, rules, stop, ctr);
    if outcome.aborted {
        return Ok(None);
    }
    let ser = serialize_chunk(&outcome.entries);
    drop(outcome);
    let rel = write_chunk_file(data_dir, &task.id, &ser.bytes)?;
    let info = ChunkManifestEntry {
        id: task.id.clone(),
        root: path_display(&util::normalize_root(&task.root)).into_owned(),
        top: path_display(&task.top).into_owned(),
        file: rel.clone(),
        entry_count: ser.entry_count,
        name_bytes: ser.name_bytes,
        file_size: ser.file_size,
        crc32: format!("{:08x}", ser.crc32),
        complete: true,
        built_at: util::now_unix(),
    };
    let uid = crate::engine::next_chunk_uid();
    let chunk = crate::format::Chunk::open(&data_dir.join(&rel), info.clone(), uid, false)?;
    Ok(Some((info, chunk)))
}
