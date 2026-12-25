//! 搜索引擎核心：快照加载/查询、后台构建、实时增量（脏目录防抖 diff）、启动对账、重建与关闭。

use crate::builder::{self, ChunkTask, FileMeta, ScanCounters};
use crate::delta::{make_dir_prefix, Delta, DeltaEntry};
use crate::format::{Chunk, ChunkManifestEntry, Manifest, FORMAT_VERSION, PARENT_TOP};
use crate::query::{self, Cand, TopK};
use crate::reconcile::{self, DirProbe};
use crate::rules::CompiledRules;
use crate::util;
use crate::{IndexOptions, IndexStats, SearchResult};
use anyhow::Result;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FLUSH_THRESHOLD: u64 = 32_768;
const META_DIR: u32 = crate::format::META_IS_DIR;

fn dbg_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CRAFTOOLS_INDEX_DEBUG").is_some())
}

macro_rules! idbg {
    ($($t:tt)*) => {
        if dbg_on() {
            eprintln!("[craftools-index] {}", format_args!($($t)*));
        }
    };
}

macro_rules! iwarn {
    ($($t:tt)*) => {
        eprintln!("[craftools-index WARN] {}", format_args!($($t)*));
    };
}

static NEXT_UID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_chunk_uid() -> u64 {
    NEXT_UID.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// 内部状态
// ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Snapshot {
    pub chunks: Vec<Arc<Chunk>>,
    pub entries: u64,
    pub files: u64,
    pub dirs: u64,
    pub cache_bytes: u64,
}

impl Snapshot {
    fn recalc(&mut self) {
        let mut entries = 0u64;
        let mut dirs = 0u64;
        let mut cache = 0u64;
        for c in &self.chunks {
            entries += c.len() as u64;
            dirs += c.dir_count as u64;
            cache += c.info.file_size;
        }
        self.entries = entries;
        self.dirs = dirs;
        self.files = entries.saturating_sub(dirs);
        self.cache_bytes = cache;
    }
}

#[derive(Default)]
struct Lifecycle {
    running: bool,
    stop: Option<Arc<AtomicBool>>,
    handles: Vec<JoinHandle<()>>,
}

#[derive(Default)]
pub(crate) struct DirtyQueue {
    /// 脏目录（key → 路径）
    pub dirs: HashMap<String, PathBuf>,
    /// 溢出需要整根重扫的根目录
    pub overflow: HashMap<String, PathBuf>,
    /// 事件序号（用于防抖判断是否有新事件）
    pub seq: u64,
}

enum DirCtxKind {
    Chunk {
        chunk: Arc<Chunk>,
        dir_idx: Option<u32>,
        root_mode: bool,
    },
    DeltaDir,
}

#[derive(Clone)]
struct OldChild {
    name: String,
    is_dir: bool,
    size: u64,
    modified: u32,
    snap_ref: Option<(u64, u32)>,
    from_delta: bool,
}

struct FinalItem {
    quality: u8,
    name_lower: Vec<u8>,
    path_lower: Vec<u8>,
    result: SearchResult,
}

pub(crate) struct EngineInner {
    pub rules: CompiledRules,
    pub roots: Vec<PathBuf>,
    pub config_hash: String,
    pub data_dir: PathBuf,
    snapshot: RwLock<Snapshot>,
    delta: RwLock<Arc<Delta>>,
    mutation: Mutex<()>,
    manifest: Mutex<Manifest>,
    lifecycle: Mutex<Lifecycle>,
    build_done: Mutex<bool>,
    build_done_cv: Condvar,
    dirty: Mutex<DirtyQueue>,
    dirty_cv: Condvar,
    scanning: AtomicBool,
    ready: AtomicBool,
    progress_scanned: AtomicU64,
    progress_total: AtomicU64,
    pub excluded: AtomicU64,
    pub errors: AtomicU64,
    last_updated: AtomicU64,
}

// ---------------------------------------------------------------------------
// 路径辅助
// ---------------------------------------------------------------------------

/// `C:\a\b` → `C:\a`；`C:\b` → `C:\`。
fn parent_display_of(disp: &str) -> String {
    match disp.rfind('\\') {
        Some(2) if disp.as_bytes().get(1) == Some(&b':') => disp[..3].to_string(),
        Some(p) if p > 0 => disp[..p].to_string(),
        _ => disp.to_string(),
    }
}

fn parent_key_of_display(disp: &str) -> String {
    util::str_key(&parent_display_of(disp))
}

/// 相对 chunk top 的路径分量。
fn rel_components<'a>(top_key: &str, key: &'a str) -> Vec<&'a str> {
    if key.len() <= top_key.len() {
        return Vec::new();
    }
    let rest = key[top_key.len()..].trim_start_matches('\\');
    rest.split('\\').filter(|s| !s.is_empty()).collect()
}

/// `top_key` 是否恰为 `root_key` 的直接子目录键。
fn is_direct_child_key(top_key: &str, root_key: &str) -> bool {
    if top_key.len() <= root_key.len() || !util::key_is_within(top_key, root_key) {
        return false;
    }
    let rel = if root_key.ends_with('\\') {
        &top_key[root_key.len()..]
    } else {
        &top_key[root_key.len() + 1..]
    };
    !rel.contains('\\')
}

fn make_delta_entry(dkey: &str, cdisp: &str, ckey: &str, nm: &FileMeta) -> DeltaEntry {
    DeltaEntry {
        path: cdisp.to_string(),
        name: nm.name.clone(),
        is_dir: nm.is_dir,
        size: if nm.is_dir { 0 } else { nm.size },
        modified: nm.mtime,
        hidden: nm.hidden,
        system: nm.system,
        readonly: nm.readonly,
        parent_key: dkey.to_string(),
        path_key: ckey.to_string(),
    }
}

// ---------------------------------------------------------------------------
// open
// ---------------------------------------------------------------------------

impl EngineInner {
    pub(crate) fn open(opts: IndexOptions) -> Result<Arc<EngineInner>> {
        Self::open_impl(opts, false)
    }

    /// 只读打开已有快照：忽略 config_hash（由 manifest 自身提供 roots），用于 CLI 查询/统计。
    pub(crate) fn open_existing(data_dir: &Path) -> Result<Arc<EngineInner>> {
        let opts = IndexOptions {
            roots: Vec::new(),
            rules: Vec::new(),
            whitelist: Vec::new(),
            data_dir: data_dir.to_path_buf(),
        };
        Self::open_impl(opts, true)
    }

    fn open_impl(opts: IndexOptions, ignore_config_hash: bool) -> Result<Arc<EngineInner>> {
        let data_dir = opts.data_dir.clone();
        fs::create_dir_all(&data_dir)?;
        fs::create_dir_all(data_dir.join("chunks"))?;

        let mut roots: Vec<PathBuf> = {
            let mut v: Vec<PathBuf> = opts.roots.iter().map(|p| util::normalize_root(p)).collect();
            v.sort();
            v.dedup();
            v
        };
        let rules = {
            let mut r = CompiledRules::new(&opts.rules, &opts.whitelist);
            // 自动排除索引自身所在目录（当它位于某个索引根之下时），避免写入 chunk/manifest
            // 触发监听→增量→flush→再写入的自我循环。
            let data_norm = util::normalize_root(&data_dir);
            let data_key = util::path_key(&data_norm);
            if roots
                .iter()
                .any(|root| util::key_is_within(&data_key, &util::path_key(root)))
            {
                let prefix = util::str_key(&data_norm.to_string_lossy());
                if !prefix.is_empty() && !r.path_prefixes.contains(&prefix) {
                    r.path_prefixes.push(prefix);
                }
            }
            r
        };
        let mut config_hash = util::compute_config_hash(&roots, &opts.rules, &opts.whitelist);

        let manifest_path = data_dir.join("manifest.json");
        let mut manifest = Manifest {
            format: FORMAT_VERSION,
            config_hash: config_hash.clone(),
            created_at: util::now_unix(),
            chunks: Vec::new(),
        };
        let mut snap = Snapshot::default();
        let mut loaded_ok = false;

        if let Ok(text) = fs::read_to_string(&manifest_path) {
            if let Ok(m) = serde_json::from_str::<Manifest>(&text) {
                let hash_ok = ignore_config_hash || m.config_hash == config_hash;
                if m.format == FORMAT_VERSION && hash_ok {
                    loaded_ok = true;
                    if ignore_config_hash {
                        config_hash = m.config_hash.clone();
                        for c in &m.chunks {
                            let r = util::normalize_root(Path::new(&c.root));
                            if !roots.contains(&r) {
                                roots.push(r);
                            }
                        }
                        roots.sort();
                        roots.dedup();
                    }
                    let declared = m.chunks.len();
                    for entry in m.chunks {
                        if !entry.complete {
                            continue;
                        }
                        let rel = entry.file.replace('/', "\\");
                        let path = data_dir.join(rel);
                        let uid = next_chunk_uid();
                        match Chunk::open(&path, entry.clone(), uid, true) {
                            Ok(c) => {
                                snap.chunks.push(Arc::new(c));
                                manifest.chunks.push(entry);
                            }
                            Err(_) => {
                                // 损坏/缺失的 chunk 丢弃，稍后由 start() 重建
                            }
                        }
                    }
                    // manifest 声明了 chunk 但一个都加载不了 → 视为损坏，回退为重建
                    if declared > 0 && manifest.chunks.is_empty() {
                        loaded_ok = false;
                    }
                }
            }
        }
        snap.recalc();
        // 仅在 manifest 有效并成功加载时清理未被引用的残留 chunk 文件；
        // manifest 损坏/配置变化时不预先删除旧文件（由后续重建逐个覆盖/清理）。
        if loaded_ok {
            cleanup_chunks_dir(&data_dir, &manifest);
        }

        let entries = snap.entries;
        let last_updated = manifest
            .chunks
            .iter()
            .map(|c| c.built_at)
            .max()
            .unwrap_or(0);

        let inner = Arc::new(EngineInner {
            rules,
            roots,
            config_hash,
            data_dir,
            snapshot: RwLock::new(snap),
            delta: RwLock::new(Arc::new(Delta::default())),
            mutation: Mutex::new(()),
            manifest: Mutex::new(manifest),
            lifecycle: Mutex::new(Lifecycle::default()),
            build_done: Mutex::new(false),
            build_done_cv: Condvar::new(),
            dirty: Mutex::new(DirtyQueue::default()),
            dirty_cv: Condvar::new(),
            scanning: AtomicBool::new(false),
            ready: AtomicBool::new(loaded_ok),
            progress_scanned: AtomicU64::new(0),
            progress_total: AtomicU64::new(entries),
            excluded: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            last_updated: AtomicU64::new(last_updated),
        });
        Ok(inner)
    }

    // -----------------------------------------------------------------------
    // 生命周期
    // -----------------------------------------------------------------------

    pub(crate) fn start(self: &Arc<Self>) {
        let mut lc = self.lifecycle.lock().unwrap_or_else(|p| p.into_inner());
        if lc.running {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        lc.running = true;
        lc.stop = Some(stop.clone());
        *self.build_done.lock().unwrap_or_else(|p| p.into_inner()) = false;
        self.scanning.store(true, Ordering::SeqCst);
        self.progress_scanned.store(0, Ordering::Relaxed);
        {
            let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            self.progress_total.store(snap.entries, Ordering::Relaxed);
        }

        let mut handles: Vec<JoinHandle<()>> = Vec::new();

        // 协调构建线程
        {
            let inner = self.clone();
            let stop = stop.clone();
            if let Ok(h) = thread::Builder::new()
                .name("craftools-index-build".into())
                .spawn(move || {
                    let r = catch_unwind(AssertUnwindSafe(|| inner.run_build(&stop)));
                    if r.is_err() {
                        inner.errors.fetch_add(1, Ordering::Relaxed);
                        inner.finish_build();
                        inner.signal_build_done();
                    }
                })
            {
                handles.push(h);
            }
        }
        // 增量工作线程
        {
            let inner = self.clone();
            let stop = stop.clone();
            if let Ok(h) = thread::Builder::new()
                .name("craftools-index-delta".into())
                .spawn(move || {
                    let _ = catch_unwind(AssertUnwindSafe(|| inner.delta_worker(&stop)));
                })
            {
                handles.push(h);
            }
        }
        // 启动对账线程
        {
            let inner = self.clone();
            let stop = stop.clone();
            if let Ok(h) = thread::Builder::new()
                .name("craftools-index-reconcile".into())
                .spawn(move || {
                    let _ = catch_unwind(AssertUnwindSafe(|| inner.reconcile_worker(&stop)));
                })
            {
                handles.push(h);
            }
        }
        // 每个根目录一个 RDCW 监听线程
        for root in &self.roots {
            let inner = self.clone();
            let stop = stop.clone();
            let root = root.clone();
            if let Ok(h) = thread::Builder::new()
                .name("craftools-index-watch".into())
                .spawn(move || {
                    crate::watcher::watch_root(inner, root, stop);
                })
            {
                handles.push(h);
            }
        }
        lc.handles = handles;
    }

    /// 停止并 join 所有后台线程（不 flush delta）。
    fn stop_threads(&self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut lc = self.lifecycle.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(s) = &lc.stop {
                s.store(true, Ordering::SeqCst);
            }
            lc.running = false;
            self.dirty_cv.notify_all();
            self.build_done_cv.notify_all();
            std::mem::take(&mut lc.handles)
        };
        // 先通知（可能在持锁期间有其他线程在等待），再 join
        self.dirty_cv.notify_all();
        self.build_done_cv.notify_all();
        for h in handles {
            let _ = h.join();
        }
    }

    /// 优雅关闭：停止线程；若 delta 有改动则重写受影响 chunk 并更新 manifest。
    pub(crate) fn shutdown(&self) {
        self.stop_threads();
        if catch_unwind(AssertUnwindSafe(|| self.flush_delta())).is_err() {
            iwarn!("flush_delta panicked during shutdown");
        }
        self.last_updated.store(util::now_unix(), Ordering::Relaxed);
    }

    /// 快速关闭：停止后台线程并丢弃尚未落盘的内存 delta，不重扫 chunk。
    /// 退出时重扫整个顶层 chunk（如 C:\Users）可能耗时数秒，阻塞 UI；丢弃的变更会在
    /// 下次启动对账时由目录 mtime 差异重新发现并重扫，因此不会永久丢失。
    pub(crate) fn shutdown_fast(&self) {
        self.stop_threads();
        *self.delta.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(Delta::default());
        self.last_updated.store(util::now_unix(), Ordering::Relaxed);
    }

    pub(crate) fn rebuild(self: &Arc<Self>) -> Result<()> {
        self.stop_threads();
        {
            let mut snap = self.snapshot.write().unwrap_or_else(|p| p.into_inner());
            snap.chunks.clear();
            snap.recalc();
        }
        *self.delta.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(Delta::default());
        {
            let mut m = self.manifest.lock().unwrap_or_else(|p| p.into_inner());
            *m = Manifest {
                format: FORMAT_VERSION,
                config_hash: self.config_hash.clone(),
                created_at: util::now_unix(),
                chunks: Vec::new(),
            };
        }
        let _ = fs::remove_file(self.data_dir.join("manifest.json"));
        if let Ok(rd) = fs::read_dir(self.data_dir.join("chunks")) {
            for e in rd.flatten() {
                let _ = fs::remove_file(e.path());
            }
        }
        self.excluded.store(0, Ordering::Relaxed);
        self.progress_scanned.store(0, Ordering::Relaxed);
        self.progress_total.store(0, Ordering::Relaxed);
        self.ready.store(false, Ordering::SeqCst);
        self.scanning.store(true, Ordering::SeqCst);
        {
            let mut q = self.dirty.lock().unwrap_or_else(|p| p.into_inner());
            q.dirs.clear();
            q.overflow.clear();
        }
        self.start();
        Ok(())
    }

    fn finish_build(&self) {
        let scanned = self.progress_scanned.load(Ordering::Relaxed);
        let prev = self.progress_total.load(Ordering::Relaxed);
        self.progress_total.store(prev.max(scanned), Ordering::Relaxed);
        self.scanning.store(false, Ordering::SeqCst);
        self.ready.store(true, Ordering::SeqCst);
        self.last_updated.store(util::now_unix(), Ordering::Relaxed);
    }

    fn signal_build_done(&self) {
        let mut g = self.build_done.lock().unwrap_or_else(|p| p.into_inner());
        *g = true;
        drop(g);
        self.build_done_cv.notify_all();
    }

    // -----------------------------------------------------------------------
    // 后台构建
    // -----------------------------------------------------------------------

    fn run_build(&self, stop: &AtomicBool) {
        let (existing, snap_tops, snap_entries): (HashMap<String, String>, HashSet<String>, u64) = {
            let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            let mut ex = HashMap::new();
            let mut tops = HashSet::new();
            for c in &snap.chunks {
                ex.insert(c.top_key.clone(), c.info.id.clone());
                tops.insert(c.top_key.clone());
            }
            (ex, tops, snap.entries)
        };
        let tasks = builder::discover_tasks(
            &self.roots,
            &self.rules,
            &existing,
            &self.excluded,
            &self.errors,
        );
        let task_keys: HashSet<String> = tasks.iter().map(|t| util::path_key(&t.top)).collect();
        // 清理本会话快照中 top 已不存在于磁盘的过期 chunk（根目录本身不存在的除外）
        let stale: Vec<(String, String)> = {
            let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            snap.chunks
                .iter()
                .filter(|c| !task_keys.contains(&c.top_key) && !Path::new(&c.info.top).is_dir())
                .map(|c| (c.info.id.clone(), c.top_key.clone()))
                .collect()
        };
        if !stale.is_empty() {
            self.remove_chunks(&stale);
        }
        let to_build: Vec<ChunkTask> = tasks
            .into_iter()
            .filter(|t| !snap_tops.contains(&util::path_key(&t.top)))
            .collect();

        // 粗估进度总量（沿用 manifest 中已有条目数作为估计）
        let est: u64 = {
            let m = self.manifest.lock().unwrap_or_else(|p| p.into_inner());
            let mut e = snap_entries;
            for t in &to_build {
                let k = util::path_key(&t.top);
                if let Some(c) = m.chunks.iter().find(|c| util::path_key(Path::new(&c.top)) == k) {
                    e += c.entry_count;
                }
            }
            e
        };
        self.progress_total.store(est, Ordering::Relaxed);

        let ctr = ScanCounters {
            progress: &self.progress_scanned,
            excluded: &self.excluded,
            errors: &self.errors,
        };
        to_build.par_iter().for_each(|task| {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let res = catch_unwind(AssertUnwindSafe(|| {
                builder::build_chunk_to_disk(&self.data_dir, task, &self.rules, stop, &ctr)
            }));
            match res {
                Ok(Ok(Some((info, chunk)))) => self.commit_chunk(info, chunk, stop),
                Ok(Ok(None)) => {}
                Ok(Err(_)) | Err(_) => {
                    self.errors.fetch_add(1, Ordering::Relaxed);
                }
            }
        });

        self.finish_build();
        self.signal_build_done();
    }

    fn commit_chunk(&self, info: ChunkManifestEntry, chunk: Chunk, stop: &AtomicBool) {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let chunk = Arc::new(chunk);
        // 先落盘 manifest，成功后再更新内存快照，避免内存与磁盘分叉。
        {
            let mut m = self.manifest.lock().unwrap_or_else(|p| p.into_inner());
            let mut nm = m.clone();
            if let Some(pos) = nm.chunks.iter().position(|c| c.id == info.id) {
                nm.chunks[pos] = info;
            } else {
                nm.chunks.push(info);
            }
            nm.chunks.sort_by(|a, b| a.top.cmp(&b.top));
            if let Err(e) = builder::write_manifest(&self.data_dir, &nm) {
                iwarn!("write manifest failed: {e:#}");
                self.errors.fetch_add(1, Ordering::Relaxed);
                return;
            }
            *m = nm;
        }
        {
            let mut snap = self.snapshot.write().unwrap_or_else(|p| p.into_inner());
            if let Some(pos) = snap.chunks.iter().position(|c| c.info.id == chunk.info.id) {
                snap.chunks[pos] = chunk;
            } else {
                snap.chunks.push(chunk);
            }
            snap.recalc();
        }
        self.last_updated.store(util::now_unix(), Ordering::Relaxed);
    }

    /// 从快照与 manifest 中移除若干 chunk（id, top_key）。
    fn remove_chunks(&self, ids: &[(String, String)]) {
        if ids.is_empty() {
            return;
        }
        {
            let mut m = self.manifest.lock().unwrap_or_else(|p| p.into_inner());
            let mut nm = m.clone();
            nm.chunks.retain(|c| !ids.iter().any(|(id, _)| *id == c.id));
            if let Err(e) = builder::write_manifest(&self.data_dir, &nm) {
                iwarn!("write manifest failed: {e:#}");
                self.errors.fetch_add(1, Ordering::Relaxed);
                return;
            }
            *m = nm;
        }
        {
            let mut snap = self.snapshot.write().unwrap_or_else(|p| p.into_inner());
            snap.chunks
                .retain(|c| !ids.iter().any(|(id, _)| *id == c.info.id));
            snap.recalc();
        }
        self.last_updated.store(util::now_unix(), Ordering::Relaxed);
    }

    // -----------------------------------------------------------------------
    // 统计
    // -----------------------------------------------------------------------

    pub(crate) fn stats(&self) -> IndexStats {
        let (entries, files, dirs, cache_bytes) = {
            let s = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            (s.entries, s.files, s.dirs, s.cache_bytes)
        };
        let delta = self.delta.read().unwrap_or_else(|p| p.into_inner()).clone();
        let mut d_files = 0u64;
        let mut d_dirs = 0u64;
        for e in delta.entries.values() {
            if e.is_dir {
                d_dirs += 1;
            } else {
                d_files += 1;
            }
        }
        // deleted_refs/override_refs 中既含文件也含目录，需按快照元数据区分后扣减。
        // 用 uid -> chunk 索引表避免每条引用线性扫描全部 chunk（设置页每帧调用 stats）。
        let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
        let by_uid: std::collections::HashMap<u64, usize> = snap
            .chunks
            .iter()
            .enumerate()
            .map(|(i, c)| (c.uid, i))
            .collect();
        let mut hidden_files = 0u64;
        let mut hidden_dirs = 0u64;
        for &(uid, idx) in delta.deleted_refs.iter().chain(delta.override_refs.iter()) {
            if let Some(&ci) = by_uid.get(&uid) {
                let c = &snap.chunks[ci];
                if (idx as usize) < c.len() {
                    if c.meta(idx as usize) & META_DIR != 0 {
                        hidden_dirs += 1;
                    } else {
                        hidden_files += 1;
                    }
                }
            }
        }
        let hidden = hidden_files + hidden_dirs;
        let added = delta.entries.len() as u64;
        let scanned = self.progress_scanned.load(Ordering::Relaxed);
        let total = self.progress_total.load(Ordering::Relaxed).max(scanned);
        IndexStats {
            entries: (entries + added).saturating_sub(hidden),
            files: (files + d_files).saturating_sub(hidden_files),
            dirs: (dirs + d_dirs).saturating_sub(hidden_dirs),
            cache_bytes,
            scanning: self.scanning.load(Ordering::SeqCst),
            progress_scanned: scanned,
            progress_total: total,
            ready: self.ready.load(Ordering::SeqCst),
            excluded_entries: self.excluded.load(Ordering::Relaxed),
            last_updated: self.last_updated.load(Ordering::Relaxed).min(u32::MAX as u64) as u32,
        }
    }

    pub(crate) fn error_count(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    // -----------------------------------------------------------------------
    // 查询
    // -----------------------------------------------------------------------

    pub(crate) fn search(&self, query_str: &str, limit: usize) -> Vec<SearchResult> {
        if limit == 0 {
            return Vec::new();
        }
        let q = query::parse_query(query_str);
        if q.is_empty() {
            return Vec::new();
        }
        let chunks: Vec<Arc<Chunk>> = {
            let s = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            s.chunks.clone()
        };
        let delta: Arc<Delta> = self.delta.read().unwrap_or_else(|p| p.into_inner()).clone();

        // 把各 chunk 切成扫描分片以便 rayon 并行
        let mut pieces: Vec<(u32, usize, usize)> = Vec::new();
        for (ci, c) in chunks.iter().enumerate() {
            let n = c.len();
            if n == 0 {
                continue;
            }
            let piece_size = (n / 16).clamp(8192, 65536);
            let mut s = 0usize;
            while s < n {
                let e = (s + piece_size).min(n);
                pieces.push((ci as u32, s, e));
                s = e;
            }
        }
        let scan_chunks = |allow_fuzzy: bool, min_quality: u8, global: &mut TopK| {
            if pieces.is_empty() {
                return;
            }
            let per_piece: Vec<Vec<Cand>> = pieces
                .par_iter()
                .map(|&(ci, s, e)| {
                    let chunk = &chunks[ci as usize];
                    let mut topk = TopK::new(&chunks, limit);
                    query::scan_range(
                        ci,
                        chunk,
                        s,
                        e,
                        &q,
                        &delta,
                        limit,
                        allow_fuzzy,
                        min_quality,
                        &mut topk,
                    );
                    topk.into_vec()
                })
                .collect();
            for v in per_piece {
                for c in v {
                    global.offer(c);
                }
            }
        };
        // 第一阶段：字面量 + 拼音。只有第一阶段零命中且存在可模糊词项时，
        // 第二阶段才扫描仅由模糊匹配命中的候选；有字面量/拼音结果时不追加模糊噪声，
        // 同时让常见查询完全跳过模糊扫描成本。
        let mut global = TopK::new(&chunks, limit);
        scan_chunks(false, 0, &mut global);
        let mut delta_hits = if delta.entries.is_empty() {
            Vec::new()
        } else {
            query::scan_delta(&delta, &q, limit, false, 0)
        };
        if global.len() + delta_hits.len() == 0 && q.may_fuzzy() {
            let fuzzy_min = crate::smart::Q_FUZZY_SUBSEQ;
            scan_chunks(true, fuzzy_min, &mut global);
            if !delta.entries.is_empty() {
                delta_hits.extend(query::scan_delta(&delta, &q, limit, true, fuzzy_min));
            }
        }
        let cands = global.into_vec();

        let mut items: Vec<FinalItem> = Vec::with_capacity(cands.len() + delta_hits.len() + 8);
        let mut chunk_caches: HashMap<u32, HashMap<u32, String>> = HashMap::new();
        for c in cands {
            let ch = &chunks[c.chunk as usize];
            let idx = c.idx as usize;
            if idx >= ch.len() {
                continue;
            }
            let meta = ch.meta(idx);
            let is_dir = meta & META_DIR != 0;
            let name = ch.name_string(idx);
            let cache = chunk_caches.entry(c.chunk).or_default();
            let path = ch.path_of(idx, cache);
            let size = if is_dir { 0 } else { ch.size(idx) };
            let modified = ch.mtime(idx);
            let name_lower = name.bytes().map(|b| b.to_ascii_lowercase()).collect();
            let path_lower = util::str_key(&path).into_bytes();
            items.push(FinalItem {
                quality: c.quality,
                name_lower,
                path_lower,
                result: SearchResult {
                    path: PathBuf::from(&path),
                    name,
                    is_dir,
                    size,
                    modified,
                },
            });
        }
        for h in delta_hits {
            let e = h.entry;
            let name_lower = e.name.bytes().map(|b| b.to_ascii_lowercase()).collect();
            items.push(FinalItem {
                quality: h.quality,
                name_lower,
                path_lower: e.path_key.clone().into_bytes(),
                result: SearchResult {
                    path: PathBuf::from(&e.path),
                    name: e.name,
                    is_dir: e.is_dir,
                    size: if e.is_dir { 0 } else { e.size },
                    modified: e.modified,
                },
            });
        }
        items.sort_by(|a, b| {
            a.quality
                .cmp(&b.quality)
                .then_with(|| a.name_lower.cmp(&b.name_lower))
                .then_with(|| a.path_lower.cmp(&b.path_lower))
        });
        items.truncate(limit);
        items.into_iter().map(|i| i.result).collect()
    }

    // -----------------------------------------------------------------------
    // 增量通知（供 watcher 调用）
    // -----------------------------------------------------------------------

    pub(crate) fn notify_dirty_dirs(&self, dirs: &[PathBuf]) {
        let mut q = self.dirty.lock().unwrap_or_else(|p| p.into_inner());
        let mut any = false;
        for d in dirs {
            let k = util::path_key(d);
            if self.is_dir_key_excluded(&k) {
                continue;
            }
            q.dirs.entry(k).or_insert_with(|| d.clone());
            any = true;
        }
        if any {
            q.seq = q.seq.wrapping_add(1);
        }
        drop(q);
        if any {
            self.dirty_cv.notify_all();
        }
    }

    pub(crate) fn notify_overflow(&self, root: &Path) {
        idbg!("notify_overflow {}", root.display());
        let mut q = self.dirty.lock().unwrap_or_else(|p| p.into_inner());
        let k = util::path_key(root);
        q.overflow.entry(k).or_insert_with(|| root.to_path_buf());
        q.seq = q.seq.wrapping_add(1);
        drop(q);
        self.dirty_cv.notify_all();
    }

    // -----------------------------------------------------------------------
    // 增量工作线程
    // -----------------------------------------------------------------------

    fn wait_build_done(&self, stop: &AtomicBool) {
        let mut g = self.build_done.lock().unwrap_or_else(|p| p.into_inner());
        while !*g && !stop.load(Ordering::Relaxed) {
            let (ng, _) = self
                .build_done_cv
                .wait_timeout(g, Duration::from_millis(50))
                .unwrap_or_else(|p| p.into_inner());
            g = ng;
        }
    }

    fn delta_worker(&self, stop: &AtomicBool) {
        self.wait_build_done(stop);
        while !stop.load(Ordering::Relaxed) {
            let (dirs, overflows) = {
                let mut q = self.dirty.lock().unwrap_or_else(|p| p.into_inner());
                while !stop.load(Ordering::Relaxed) && q.dirs.is_empty() && q.overflow.is_empty() {
                    let (ng, _) = self
                        .dirty_cv
                        .wait_timeout(q, Duration::from_millis(50))
                        .unwrap_or_else(|p| p.into_inner());
                    q = ng;
                }
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                // 防抖：静默 150ms 或总计 1s 后批量处理
                let start = Instant::now();
                let mut last_seq = q.seq;
                let mut last_event = Instant::now();
                loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let now = Instant::now();
                    if now.duration_since(last_event) >= Duration::from_millis(150)
                        || now.duration_since(start) >= Duration::from_millis(1000)
                    {
                        break;
                    }
                    let wait = Duration::from_millis(150)
                        .saturating_sub(now.duration_since(last_event))
                        .min(Duration::from_millis(1000).saturating_sub(now.duration_since(start)))
                        .max(Duration::from_millis(1));
                    let (ng, _) = self
                        .dirty_cv
                        .wait_timeout(q, wait)
                        .unwrap_or_else(|p| p.into_inner());
                    q = ng;
                    if q.seq != last_seq {
                        last_seq = q.seq;
                        last_event = Instant::now();
                    }
                }
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let dirs: Vec<PathBuf> = q.dirs.drain().map(|(_, v)| v).collect();
                let ovs: Vec<PathBuf> = q.overflow.drain().map(|(_, v)| v).collect();
                (dirs, ovs)
            };
            for root in overflows {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let rk = util::path_key(&root);
                let r = catch_unwind(AssertUnwindSafe(|| self.rescan_root(&rk)));
                if r.is_err() {
                    self.errors.fetch_add(1, Ordering::Relaxed);
                }
            }
            for d in dirs {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let r = catch_unwind(AssertUnwindSafe(|| self.process_dirty_dir(&d)));
                if r.is_err() {
                    self.errors.fetch_add(1, Ordering::Relaxed);
                }
            }
            let modified = self
                .delta
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .modified_count;
            if modified >= FLUSH_THRESHOLD && !stop.load(Ordering::Relaxed) {
                let r = catch_unwind(AssertUnwindSafe(|| self.flush_delta()));
                if r.is_err() {
                    self.errors.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // 目录 diff 与 delta 应用
    // -----------------------------------------------------------------------

    fn find_owner_chunk<'a>(&self, snap: &'a Snapshot, key: &str) -> Option<&'a Arc<Chunk>> {
        let mut best: Option<&Arc<Chunk>> = None;
        for c in &snap.chunks {
            if util::key_is_within(key, &c.top_key) {
                match best {
                    Some(b) if b.top_key.len() >= c.top_key.len() => {}
                    _ => best = Some(c),
                }
            }
        }
        best
    }

    fn resolve_dir_ctx(&self, snap: &Snapshot, delta: &Delta, dkey: &str) -> Option<(DirCtxKind, String)> {
        if let Some(c) = snap
            .chunks
            .iter()
            .find(|c| !c.is_root_chunk && c.top_key == dkey)
        {
            return Some((
                DirCtxKind::Chunk {
                    chunk: c.clone(),
                    dir_idx: Some(0),
                    root_mode: false,
                },
                c.info.id.clone(),
            ));
        }
        for c in snap.chunks.iter().filter(|c| !c.is_root_chunk) {
            if dkey.len() > c.top_key.len() && util::key_is_within(dkey, &c.top_key) {
                let rel = rel_components(&c.top_key, dkey);
                if !rel.is_empty() {
                    if let Some(idx) = c.resolve_dir(&rel) {
                        if c.meta(idx as usize) & META_DIR != 0 {
                            return Some((
                                DirCtxKind::Chunk {
                                    chunk: c.clone(),
                                    dir_idx: Some(idx),
                                    root_mode: false,
                                },
                                c.info.id.clone(),
                            ));
                        }
                    }
                }
            }
        }
        if let Some(e) = delta.entries.get(dkey) {
            if e.is_dir {
                let owner = self
                    .find_owner_chunk(snap, dkey)
                    .map(|c| c.info.id.clone())
                    .unwrap_or_default();
                return Some((DirCtxKind::DeltaDir, owner));
            }
        }
        None
    }

    /// 目录键（小写 `\` 分隔）在索引根以下的部分是否被排除规则命中。
    /// 仅检查根目录及其后代，不检查根路径本身的祖先目录（根下的事件/目录才属于本索引）。
    fn is_dir_key_excluded(&self, dir_key: &str) -> bool {
        if self.rules.dir_names.is_empty() && self.rules.path_prefixes.is_empty() {
            return false;
        }
        let root_key = self
            .roots
            .iter()
            .map(|r| util::path_key(r))
            .filter(|rk| util::key_is_within(dir_key, rk))
            .max_by_key(|rk| rk.len());
        let Some(rk) = root_key else {
            return false;
        };
        if dir_key.len() <= rk.len() {
            return false;
        }
        let rest = if rk.ends_with('\\') {
            &dir_key[rk.len()..]
        } else {
            &dir_key[rk.len() + 1..]
        };
        let mut cur = rk;
        for comp in rest.split('\\') {
            if comp.is_empty() {
                continue;
            }
            if !cur.ends_with('\\') {
                cur.push('\\');
            }
            cur.push_str(comp);
            if self.rules.is_excluded(Path::new(&cur), comp) {
                return true;
            }
        }
        false
    }

    /// 从 `ancestor_key`（不含）到 `dkey`（含）之间是否有目录被排除规则命中。
    fn path_excluded_between(&self, ancestor_key: &str, dkey: &str) -> bool {
        let comps = rel_components(ancestor_key, dkey);
        let mut cur = ancestor_key.to_string();
        for comp in comps {
            if !cur.ends_with('\\') {
                cur.push('\\');
            }
            cur.push_str(comp);
            if self.rules.is_excluded(Path::new(&cur), comp) {
                return true;
            }
        }
        false
    }

    fn build_old_children(
        &self,
        kind: &DirCtxKind,
        delta: &Delta,
        dkey: &str,
        files_only: bool,
    ) -> HashMap<String, OldChild> {
        let mut old: HashMap<String, OldChild> = HashMap::new();
        if let DirCtxKind::Chunk {
            chunk,
            dir_idx,
            root_mode,
        } = kind
        {
            let kids: Vec<u32> = if *root_mode {
                chunk.children_of(PARENT_TOP)
            } else {
                chunk.children_of(dir_idx.unwrap_or(0))
            };
            for ci in kids {
                let m = chunk.meta(ci as usize);
                let is_dir = m & META_DIR != 0;
                if files_only && is_dir {
                    continue;
                }
                let name = chunk.name_string(ci as usize);
                let name_key = util::name_key(&name);
                let size = if is_dir { 0 } else { chunk.size(ci as usize) };
                let modified = chunk.mtime(ci as usize);
                old.insert(
                    name_key,
                    OldChild {
                        name,
                        is_dir,
                        size,
                        modified,
                        snap_ref: Some((chunk.uid, ci)),
                        from_delta: false,
                    },
                );
            }
        }
        for e in delta.entries.values() {
            if e.parent_key == dkey {
                if files_only && e.is_dir {
                    continue;
                }
                let nk = util::name_key(&e.name);
                let snap_ref = old.get(&nk).and_then(|o| o.snap_ref);
                old.insert(
                    nk,
                    OldChild {
                        name: e.name.clone(),
                        is_dir: e.is_dir,
                        size: e.size,
                        modified: e.modified,
                        snap_ref,
                        from_delta: true,
                    },
                );
            }
        }
        old
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_diff(
        &self,
        delta: &mut Delta,
        dir: &Path,
        dir_disp: &str,
        dkey: &str,
        kind: &DirCtxKind,
        owner_chunk_id: &str,
        new_list: Vec<FileMeta>,
        files_only: bool,
    ) {
        let old = self.build_old_children(kind, delta, dkey, files_only);
        let mut new_seen: HashSet<String> = HashSet::with_capacity(new_list.len());
        let mut expand_dirs: Vec<(PathBuf, String)> = Vec::new();

        for nm in &new_list {
            let nk = util::name_key(&nm.name);
            if !new_seen.insert(nk.clone()) {
                continue;
            }
            let cdisp = util::join_path_str(dir_disp, &nm.name);
            let ckey = util::key_add_child(dkey, &nm.name);
            match old.get(&nk) {
                Some(o) if o.from_delta => {
                    if o.name != nm.name
                        || o.is_dir != nm.is_dir
                        || o.size != nm.size
                        || o.modified != nm.mtime
                    {
                        delta
                            .entries
                            .insert(ckey.clone(), make_delta_entry(dkey, &cdisp, &ckey, nm));
                        delta.modified_count += 1;
                    }
                }
                Some(o) => {
                    if let Some(r) = o.snap_ref {
                        let ref_hidden =
                            delta.deleted_refs.contains(&r) || delta.override_refs.contains(&r);
                        let changed = o.name != nm.name
                            || o.is_dir != nm.is_dir
                            || o.size != nm.size
                            || o.modified != nm.mtime;
                        if ref_hidden || changed {
                            delta.deleted_refs.remove(&r);
                            delta.override_refs.insert(r);
                            delta
                                .entries
                                .insert(ckey.clone(), make_delta_entry(dkey, &cdisp, &ckey, nm));
                            delta.modified_count += 1;
                        }
                    }
                }
                None => {
                    delta
                        .entries
                        .insert(ckey.clone(), make_delta_entry(dkey, &cdisp, &ckey, nm));
                    delta.modified_count += 1;
                    if nm.is_dir && !files_only {
                        let child_path = dir.join(&nm.name);
                        if self.rules.is_excluded(&child_path, &nm.name) {
                            self.excluded.fetch_add(1, Ordering::Relaxed);
                        } else {
                            expand_dirs.push((child_path, cdisp.clone()));
                        }
                    }
                }
            }
        }

        // 旧子项消失
        for (nk, o) in &old {
            if new_seen.contains(nk) {
                continue;
            }
            if let Some(r) = o.snap_ref {
                if delta.deleted_refs.insert(r) {
                    delta.modified_count += 1;
                }
                delta.override_refs.remove(&r);
            }
            let okey = util::key_add_child(dkey, &o.name);
            let removed = delta.entries.remove(&okey);
            let was_dir = o.is_dir || removed.is_some_and(|e| e.is_dir);
            if was_dir {
                let prefix = make_dir_prefix(&okey);
                delta.remove_entries_under_prefix(&prefix);
                delta.add_deleted_prefix(prefix);
            }
            delta.modified_count += 1;
        }

        // 新目录子树展开
        for (path, disp) in expand_dirs {
            self.expand_subtree_into_delta(delta, &path, &disp);
        }
        delta.record_affected(owner_chunk_id);
    }

    fn expand_subtree_into_delta(&self, delta: &mut Delta, path: &Path, disp: &str) {
        let mut subs: Vec<(String, FileMeta)> = Vec::new();
        builder::enumerate_subtree(path, &self.rules, &self.excluded, &self.errors, &mut subs);
        idbg!("expand_subtree_into_delta {} disp={} added={}", path.display(), disp, subs.len());
        for (sdisp, sm) in subs {
            let skey = util::str_key(&sdisp);
            let parent_key = parent_key_of_display(&sdisp);
            delta.entries.insert(
                skey.clone(),
                DeltaEntry {
                    path: sdisp,
                    name: sm.name,
                    is_dir: sm.is_dir,
                    size: if sm.is_dir { 0 } else { sm.size },
                    modified: sm.mtime,
                    hidden: sm.hidden,
                    system: sm.system,
                    readonly: sm.readonly,
                    parent_key,
                    path_key: skey,
                },
            );
            delta.modified_count += 1;
        }
        let _ = disp;
    }

    /// 根目录自身被标记为脏：diff 根 chunk 的直接文件 + 一级目录（各自对应独立 chunk）。
    #[allow(clippy::too_many_arguments)]
    fn diff_root_dir(
        &self,
        snap: &Snapshot,
        delta: &mut Delta,
        root_chunk: &Arc<Chunk>,
        dir: &Path,
        dir_disp: &str,
        dkey: &str,
    ) -> Option<Vec<(String, String)>> {
        let mut removals: Vec<(String, String)> = Vec::new();
        let items = if dir.is_dir() {
            match builder::read_dir_entries(dir, &self.errors) {
                Ok(items) => items,
                Err(e) => {
                    // 瞬时读取失败不能当成空目录，否则会误删全部旧条目。
                    iwarn!("read_dir {} failed: {e:#}", dir.display());
                    self.errors.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
            }
        } else {
            Vec::new()
        };
        let (files, dirs): (Vec<FileMeta>, Vec<FileMeta>) = items.into_iter().partition(|m| !m.is_dir);

        // 1) 根 chunk 的直接文件
        let kind = DirCtxKind::Chunk {
            chunk: root_chunk.clone(),
            dir_idx: None,
            root_mode: true,
        };
        self.apply_diff(
            delta,
            dir,
            dir_disp,
            dkey,
            &kind,
            &root_chunk.info.id,
            files,
            true,
        );

        // 2) 一级目录
        let mut disk_dirs: HashMap<String, FileMeta> = HashMap::new();
        for d in dirs {
            disk_dirs.insert(util::name_key(&d.name), d);
        }
        let top_chunks: Vec<Arc<Chunk>> = snap
            .chunks
            .iter()
            .filter(|c| {
                c.root_key == dkey && !c.is_root_chunk && is_direct_child_key(&c.top_key, dkey)
            })
            .cloned()
            .collect();
        let snap_top_keys: HashSet<String> = top_chunks.iter().map(|c| c.top_key.clone()).collect();

        let mut expand: Vec<(PathBuf, String)> = Vec::new();
        for (nk, d) in &disk_dirs {
            let ckey = util::key_add_child(dkey, &d.name);
            if snap_top_keys.contains(&ckey) {
                continue;
            }
            let child_path = dir.join(&d.name);
            if self.rules.is_excluded(&child_path, &d.name) {
                delta.entries.remove(&ckey);
                continue;
            }
            let cdisp = util::join_path_str(dir_disp, &d.name);
            match delta.entries.get(&ckey) {
                Some(prev)
                    if prev.name == d.name
                        && prev.is_dir == d.is_dir
                        && prev.size == d.size
                        && prev.modified == d.mtime => {}
                _ => {
                    delta
                        .entries
                        .insert(ckey.clone(), make_delta_entry(dkey, &cdisp, &ckey, d));
                    delta.modified_count += 1;
                    expand.push((child_path, cdisp));
                }
            }
            let _ = nk;
        }
        // 快照中的一级目录 chunk 对应的目录已消失 → 移除 chunk
        for c in &top_chunks {
            let name_key_of_top = c
                .top_key
                .rsplit('\\')
                .next()
                .unwrap_or("")
                .to_string();
            if !disk_dirs.contains_key(&name_key_of_top) {
                removals.push((c.info.id.clone(), c.top_key.clone()));
                let prefix = make_dir_prefix(&c.top_key);
                delta.remove_entries_under_prefix(&prefix);
                delta.add_deleted_prefix(prefix);
                delta.modified_count += 1;
            }
        }
        // delta 中新增的一级目录消失
        let stale_delta_dirs: Vec<String> = delta
            .entries
            .values()
            .filter(|e| e.is_dir && e.parent_key == dkey)
            .filter(|e| !disk_dirs.contains_key(&util::name_key(&e.name)))
            .map(|e| e.path_key.clone())
            .collect();
        for k in stale_delta_dirs {
            delta.entries.remove(&k);
            let prefix = make_dir_prefix(&k);
            delta.remove_entries_under_prefix(&prefix);
            if delta.deleted_prefixes.len() < 8192
                && !delta.deleted_prefixes.contains(&prefix)
            {
                delta.deleted_prefixes.push(prefix);
            }
            delta.modified_count += 1;
        }
        if !expand.is_empty() {
            idbg!(
                "diff_root_dir {}: top_chunks={} snap_top_keys={} disk_dirs={} expand={:?}",
                dkey,
                top_chunks.len(),
                snap_top_keys.len(),
                disk_dirs.len(),
                expand.iter().map(|(_, d)| d.as_str()).collect::<Vec<_>>()
            );
        }
        for (path, disp) in expand {
            self.expand_subtree_into_delta(delta, &path, &disp);
        }
        delta.record_affected(&root_chunk.info.id);
        Some(removals)
    }

    /// 处理一个被标记为脏的目录（重新枚举一级子项，与快照+delta 做 diff）。
    fn process_dirty_dir(&self, dir: &Path) {
        let dir_n = util::normalize_root(dir);
        let dkey = util::path_key(&dir_n);
        // 排除目录及其子目录内的变更不进入索引：直接丢弃，避免把被排除目录的内容展开进 delta。
        if self.is_dir_key_excluded(&dkey) {
            return;
        }
        idbg!("process_dirty_dir {}", dir.display());
        let dir_disp = util::path_display(&dir_n).into_owned();
        let _g = self.mutation.lock().unwrap_or_else(|p| p.into_inner());
        let prev_arc = self
            .delta
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let removals = match catch_unwind(AssertUnwindSafe(|| {
            let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            let mut delta = (*prev_arc).clone();
            let removals = if let Some(rc) = snap
                .chunks
                .iter()
                .find(|c| c.is_root_chunk && c.top_key == dkey)
            {
                self.diff_root_dir(&snap, &mut delta, rc, &dir_n, &dir_disp, &dkey)
            } else if let Some((kind, owner)) = self.resolve_dir_ctx(&snap, &delta, &dkey) {
                let new_list = if dir_n.is_dir() {
                    match builder::read_dir_entries(&dir_n, &self.errors) {
                        Ok(items) => items,
                        Err(e) => {
                            // 读取失败时保留旧 delta，绝不当成空目录造成批量误删。
                            iwarn!("read_dir {} failed: {e:#}", dir_n.display());
                            self.errors.fetch_add(1, Ordering::Relaxed);
                            return None;
                        }
                    }
                } else {
                    Vec::new()
                };
                self.apply_diff(&mut delta, &dir_n, &dir_disp, &dkey, &kind, &owner, new_list, false);
                Some(Vec::new())
            } else if let Some(owner_chunk) = self.find_owner_chunk(&snap, &dkey) {
                // 未知目录：可能是新建目录 → 若位于某个 chunk 之下且中间没有被排除目录，则递归加入 delta
                if dir_n.is_dir()
                    && dkey != owner_chunk.top_key
                    && !self.path_excluded_between(&owner_chunk.top_key, &dkey)
                {
                    let name = dir_n
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if !name.is_empty() {
                        let owner_id = owner_chunk.info.id.clone();
                        if let Ok(md) = fs::metadata(&dir_n) {
                            if let Some(fm) = FileMeta::from_metadata(name.clone(), &md) {
                                let pdisp = parent_display_of(&dir_disp);
                                let pkey = util::str_key(&pdisp);
                                let mut de = make_delta_entry(&pkey, &dir_disp, &dkey, &fm);
                                de.is_dir = true;
                                de.size = 0;
                                delta.entries.insert(dkey.clone(), de);
                                delta.modified_count += 1;
                                self.expand_subtree_into_delta(&mut delta, &dir_n, &dir_disp);
                                delta.record_affected(&owner_id);
                            }
                        }
                    }
                }
                Some(Vec::new())
            } else {
                Some(Vec::new())
            };
            *self.delta.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(delta);
            removals
        })) {
            Ok(Some(r)) => r,
            Ok(None) => Vec::new(),
            Err(_) => {
                self.errors.fetch_add(1, Ordering::Relaxed);
                Vec::new()
            }
        };
        if !removals.is_empty() {
            self.remove_chunks(&removals);
        }
    }

    /// 对账发现目录条目已消失：标记该目录（及其子树）删除。
    fn mark_missing_dir(&self, chunk: &Arc<Chunk>, idx: u32, dkey: &str) {
        let _g = self.mutation.lock().unwrap_or_else(|p| p.into_inner());
        let prev = self
            .delta
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let mut d = (*prev).clone();
        let r = (chunk.uid, idx);
        if d.deleted_refs.insert(r) {
            d.modified_count += 1;
        }
        d.override_refs.remove(&r);
        d.entries.remove(dkey);
        let prefix = make_dir_prefix(dkey);
        d.remove_entries_under_prefix(&prefix);
        d.add_deleted_prefix(prefix);
        d.record_affected(&chunk.info.id);
        *self.delta.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(d);
    }

    // -----------------------------------------------------------------------
    // 启动对账
    // -----------------------------------------------------------------------

    fn reconcile_worker(&self, stop: &AtomicBool) {
        reconcile::lower_current_thread_priority();
        self.wait_build_done(stop);
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let chunks: Vec<Arc<Chunk>> = {
            let s = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            s.chunks.iter().filter(|c| c.needs_reconcile).cloned().collect()
        };
        for c in chunks {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let _ = catch_unwind(AssertUnwindSafe(|| self.reconcile_chunk(&c, stop)));
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn reconcile_chunk(&self, c: &Arc<Chunk>, stop: &AtomicBool) {
        let t0 = Instant::now();
        let mut probed = 0u64;
        let mut mismatch = 0u64;
        let mut missing = 0u64;
        self.reconcile_chunk_inner(c, stop, &mut probed, &mut mismatch, &mut missing);
        if probed > 0 || mismatch > 0 || missing > 0 {
            idbg!(
                "reconcile chunk {} top={} probed={} mismatch={} missing={} took={:?}",
                c.info.id,
                c.info.top,
                probed,
                mismatch,
                missing,
                t0.elapsed()
            );
        }
        
    }

    fn reconcile_chunk_inner(
        &self,
        c: &Arc<Chunk>,
        stop: &AtomicBool,
        probed: &mut u64,
        mismatch: &mut u64,
        missing: &mut u64,
    ) {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if c.is_root_chunk {
            let p = PathBuf::from(&c.info.top);
            if p.is_dir() {
                self.process_dirty_dir(&p);
            }
            return;
        }
        if c.len() == 0 {
            return;
        }
        // 顶层目录
        *probed += 1;
        match reconcile::probe_dir(Path::new(c.top())) {
            DirProbe::Missing => {
                *missing += 1;
                let ids = vec![(c.info.id.clone(), c.top_key.clone())];
                {
                    let _g = self.mutation.lock().unwrap_or_else(|p| p.into_inner());
                    let prev = self.delta.read().unwrap_or_else(|p| p.into_inner()).clone();
                    let mut d = (*prev).clone();
                    d.remove_entries_under_prefix(&make_dir_prefix(&c.top_key));
                    d.record_affected(&c.info.id);
                    *self.delta.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(d);
                }
                self.remove_chunks(&ids);
                return;
            }
            DirProbe::Ok(mt) if mt != c.mtime(0) => {
                *mismatch += 1;
                self.process_dirty_dir(Path::new(c.top()));
            }
            _ => {}
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let mut cache: HashMap<u32, String> = HashMap::new();
        for i in 1..c.len() {
            if i % 2048 == 0 && stop.load(Ordering::Relaxed) {
                return;
            }
            let meta = c.meta(i);
            if meta & META_DIR == 0 {
                continue;
            }
            let p = c.path_of(i, &mut cache);
            let stored = c.mtime(i);
            let key = util::str_key(&p);
            if self.is_dir_key_excluded(&key) {
                continue;
            }
            *probed += 1;
            match reconcile::probe_dir(Path::new(&p)) {
                DirProbe::Missing => {
                    *missing += 1;
                    self.mark_missing_dir(c, i as u32, &key);
                }
                DirProbe::Ok(mt) if mt != stored => {
                    *mismatch += 1;
                    self.process_dirty_dir(Path::new(&p));
                }
                _ => {}
            }
        }
    }

    // -----------------------------------------------------------------------
    // 持久化（flush / 重扫）
    // -----------------------------------------------------------------------

    /// 重扫若干 chunk（调用方持有 mutation 锁）。top 不存在的 chunk 被移除。
    /// 返回是否全部重扫成功；失败时调用方应保留 delta 以便下次重试。
    fn rescan_chunk_ids(&self, ids: &[String]) -> bool {
        let mut all_ok = true;
        let p = AtomicU64::new(0);
        let ctr = ScanCounters {
            progress: &p,
            excluded: &self.excluded,
            errors: &self.errors,
        };
        let stop = AtomicBool::new(false);
        let mut removals: Vec<(String, String)> = Vec::new();
        for id in ids {
            let info = {
                let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
                snap.chunks
                    .iter()
                    .find(|c| c.info.id == *id)
                    .map(|c| c.info.clone())
            };
            let Some(info) = info else { continue };
            let top = PathBuf::from(&info.top);
            let root = PathBuf::from(&info.root);
            if !top.is_dir() {
                removals.push((info.id.clone(), util::path_key(&top)));
                continue;
            }
            let is_root_chunk = util::path_key(&top) == util::path_key(&root);
            let task = ChunkTask {
                id: info.id.clone(),
                root,
                top,
                is_root_chunk,
            };
            match builder::build_chunk_to_disk(&self.data_dir, &task, &self.rules, &stop, &ctr) {
                Ok(Some((new_info, chunk))) => self.commit_chunk(new_info, chunk, &stop),
                Ok(None) => {}
                Err(e) => {
                    iwarn!("rescan chunk {} failed: {e:#}", info.id);
                    self.errors.fetch_add(1, Ordering::Relaxed);
                    all_ok = false;
                }
            }
        }
        if !removals.is_empty() {
            self.remove_chunks(&removals);
        }
        all_ok
    }

    /// 发现根下新出现的一级目录 / 缺失的根 chunk 并构建之；清理 top 已消失的 chunk。
    /// 调用方持有 mutation 锁。返回是否全部构建成功。
    fn build_missing_chunks_locked(&self) -> bool {
        let mut all_ok = true;
        let (existing, snap_tops): (HashMap<String, String>, HashSet<String>) = {
            let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            let mut ex = HashMap::new();
            let mut tops = HashSet::new();
            for c in &snap.chunks {
                ex.insert(c.top_key.clone(), c.info.id.clone());
                tops.insert(c.top_key.clone());
            }
            (ex, tops)
        };
        let tmp_excluded = AtomicU64::new(0);
        let tasks = builder::discover_tasks(
            &self.roots,
            &self.rules,
            &existing,
            &tmp_excluded,
            &self.errors,
        );
        let task_keys: HashSet<String> = tasks.iter().map(|t| util::path_key(&t.top)).collect();
        let stale: Vec<(String, String)> = {
            let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            snap.chunks
                .iter()
                .filter(|c| !task_keys.contains(&c.top_key) && !Path::new(&c.info.top).is_dir())
                .map(|c| (c.info.id.clone(), c.top_key.clone()))
                .collect()
        };
        if !stale.is_empty() {
            self.remove_chunks(&stale);
        }
        let p = AtomicU64::new(0);
        let ctr = ScanCounters {
            progress: &p,
            excluded: &self.excluded,
            errors: &self.errors,
        };
        let stop = AtomicBool::new(false);
        for task in tasks {
            let k = util::path_key(&task.top);
            if snap_tops.contains(&k) {
                continue;
            }
            if !task.top.is_dir() {
                continue;
            }
            match builder::build_chunk_to_disk(&self.data_dir, &task, &self.rules, &stop, &ctr) {
                Ok(Some((info, chunk))) => self.commit_chunk(info, chunk, &stop),
                Ok(None) => {}
                Err(e) => {
                    iwarn!("build chunk {} failed: {e:#}", task.top.display());
                    self.errors.fetch_add(1, Ordering::Relaxed);
                    all_ok = false;
                }
            }
        }
        all_ok
    }

    /// 把 delta 中的改动尽力持久化：重扫受影响 chunk + 构建新出现的 top chunk；
    /// 只有全部成功才清空 delta，否则保留 delta 供下次重试，避免条目永久丢失。
    fn flush_delta(&self) {
        let _g = self.mutation.lock().unwrap_or_else(|p| p.into_inner());
        let cur = self.delta.read().unwrap_or_else(|p| p.into_inner()).clone();
        if !cur.has_changes() {
            return;
        }
        idbg!(
            "flush_delta modified={} entries={} affected={} deleted_refs={} override_refs={}",
            cur.modified_count,
            cur.entries.len(),
            cur.affected.len(),
            cur.deleted_refs.len(),
            cur.override_refs.len()
        );
        let affected: Vec<String> = if cur.prefixes_overflow {
            iwarn!("delta deleted_prefixes overflow: forcing full rescan");
            let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            snap.chunks.iter().map(|c| c.info.id.clone()).collect()
        } else {
            cur.affected.iter().cloned().collect()
        };
        let ok1 = self.rescan_chunk_ids(&affected);
        let ok2 = self.build_missing_chunks_locked();
        if ok1 && ok2 {
            *self.delta.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(Delta::default());
            self.last_updated.store(util::now_unix(), Ordering::Relaxed);
        } else {
            iwarn!("flush_delta incomplete: keeping delta for retry");
        }
    }

    /// 监视器溢出：重扫某根下的全部 chunk，全部成功后才清空 delta。
    fn rescan_root(&self, root_key: &str) {
        idbg!("rescan_root {}", root_key);
        let _g = self.mutation.lock().unwrap_or_else(|p| p.into_inner());
        let ids: Vec<String> = {
            let snap = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
            snap.chunks
                .iter()
                .filter(|c| c.root_key == root_key)
                .map(|c| c.info.id.clone())
                .collect()
        };
        let ok1 = self.rescan_chunk_ids(&ids);
        let ok2 = self.build_missing_chunks_locked();
        if ok1 && ok2 {
            *self.delta.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(Delta::default());
            self.last_updated.store(util::now_unix(), Ordering::Relaxed);
        } else {
            iwarn!("rescan_root incomplete: keeping delta for retry");
        }
    }
}

/// 清理 chunks 目录中未被 manifest 引用的文件（上次异常退出/被替换后的残留）。
fn cleanup_chunks_dir(data_dir: &Path, manifest: &Manifest) {
    let referenced: HashSet<String> = manifest
        .chunks
        .iter()
        .map(|c| c.file.replace('\\', "/"))
        .collect();
    let dir = data_dir.join("chunks");
    let Ok(rd) = fs::read_dir(&dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // 兼容更名前的 `.t10c` 旧索引文件：新 manifest 不会引用它们，启动对账时一并清理。
        if !(name.ends_with(".craftoolsc") || name.ends_with(".t10c") || name.ends_with(".tmp")) {
            continue;
        }
        let rel = format!("chunks/{}", name);
        if !referenced.contains(&rel) {
            let _ = fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[test]
    fn stale_legacy_chunk_files_are_removed_while_referenced_chunks_survive() {
        let base = std::env::temp_dir().join(format!("craftools_cleanup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let chunks = base.join("chunks");
        fs::create_dir_all(&chunks).unwrap();
        fs::write(chunks.join("old.t10c"), b"legacy").unwrap();
        fs::write(chunks.join("active.craftoolsc"), b"active").unwrap();
        fs::write(chunks.join("partial.tmp"), b"tmp").unwrap();
        fs::write(chunks.join("notes.txt"), b"keep").unwrap();
        let manifest = Manifest {
            format: FORMAT_VERSION,
            config_hash: String::new(),
            created_at: 0,
            chunks: vec![ChunkManifestEntry {
                id: "c1".into(),
                root: "C:\\".into(),
                top: String::new(),
                file: "chunks/active.craftoolsc".into(),
                entry_count: 1,
                name_bytes: 0,
                file_size: 6,
                crc32: String::new(),
                complete: true,
                built_at: 0,
            }],
        };
        cleanup_chunks_dir(&base, &manifest);
        assert!(!chunks.join("old.t10c").exists(), "legacy .t10c must be removed");
        assert!(!chunks.join("partial.tmp").exists(), "orphan .tmp must be removed");
        assert!(chunks.join("active.craftoolsc").exists(), "referenced chunk must survive");
        assert!(chunks.join("notes.txt").exists(), "unrelated files must be left alone");
        let _ = fs::remove_dir_all(&base);
    }
}
