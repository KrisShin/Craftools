//! craftools-index — 无提权目录索引、分块快照 mmap、查询与实时增量。
//!
//! 接口契约见 `docs/ARCHITECTURE.md` §3.2 与 `docs/INDEX_FORMAT.md`。
//! - 构建：`default_exclusion_rules()` + `SearchEngine::open(opts)` + `start()`；
//! - 查询：任何时刻可调用 `search(query, limit)`（构建中也返回已加载部分）；
//! - 增量：`ReadDirectoryChangesW` 脏目录 150ms 防抖重枚举 + 内存 delta 层；
//! - 对账：启动后后台用 `GetFileAttributesExW` 比较目录 mtime，仅重枚举变化目录；
//! - 关闭：`shutdown()` 停止线程并把 delta 改动尽力重写回 chunk；`shutdown_fast()` 丢弃内存 delta 不做重扫，供应用退出使用。

mod builder;
mod delta;
mod engine;
mod format;
mod query;
mod reconcile;
mod rules;
mod smart;
mod util;
mod watcher;

use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use format::{Manifest, FORMAT_VERSION};
pub use rules::default_rules as default_exclusion_rules;
// 启动器中的应用/命令/书签/笔记等非索引结果复用同一套字面量 + 拼音 + 模糊匹配，
// 避免两处实现语义漂移。返回值越低匹配越好（0 完全相等 … 6 单字符容错）；
// `match_text_basic` 只做字面量与拼音，供长辅助字段（关键字/URL）避免模糊噪声。
pub use smart::{match_text, match_text_basic, match_text_query};

#[derive(Clone, Debug)]
pub struct IndexOptions {
    pub roots: Vec<PathBuf>,
    pub rules: Vec<ExclusionRule>,
    pub whitelist: Vec<PathBuf>,
    /// 索引根目录本身：`manifest.json` 与 `chunks/` 直接放在此目录下。
    pub data_dir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ExclusionRule {
    pub id: String,
    pub pattern: String,
    pub kind: RuleKind,
    pub enabled: bool,
    pub builtin: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleKind {
    DirName,
    PathPrefix,
}

#[derive(Clone, Debug)]
pub struct SearchResult {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Unix 秒
    pub modified: u32,
}

#[derive(Clone, Debug, Default)]
pub struct IndexStats {
    pub entries: u64,
    pub files: u64,
    pub dirs: u64,
    pub cache_bytes: u64,
    pub scanning: bool,
    pub progress_scanned: u64,
    pub progress_total: u64,
    pub ready: bool,
    pub excluded_entries: u64,
    pub last_updated: u32,
}

pub struct SearchEngine {
    inner: Arc<engine::EngineInner>,
}

impl SearchEngine {
    /// 加载快照/初始化，不阻塞全量构建。manifest 损坏/缺 chunk/版本不符时自动回退为重建。
    pub fn open(opts: IndexOptions) -> Result<Self> {
        let inner = engine::EngineInner::open(opts)?;
        Ok(Self { inner })
    }

    /// 只读加载已有快照（忽略 config_hash 校验，roots 取自 manifest），用于 CLI 查询/统计。
    /// 仅用于只读场景；需要构建/增量时请使用 `open`。
    pub fn open_existing(data_dir: &Path) -> Result<Self> {
        let inner = engine::EngineInner::open_existing(data_dir)?;
        Ok(Self { inner })
    }

    /// 启动后台构建 + 每根一个 RDCW 监听线程 + 启动对账线程。幂等。
    pub fn start(&self) {
        self.inner.start();
    }

    /// 查询。线程安全，可在任意时刻调用（构建/更新期间返回已生效的部分）。
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchResult> {
        self.inner.search(query, limit)
    }

    pub fn stats(&self) -> IndexStats {
        self.inner.stats()
    }

    /// 清空缓存并后台重建（状态回到 scanning）。
    pub fn rebuild(&self) -> Result<()> {
        self.inner.rebuild()
    }

    /// 轮询直到首轮构建完成（`ready && !scanning`）。
    pub fn wait_until_ready(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let st = self.inner.stats();
            if st.ready && !st.scanning {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 优雅关闭：停止全部后台线程；若 delta 有改动则尽力重写受影响 chunk 并更新 manifest。
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    /// 快速关闭：停止全部后台线程并丢弃未落盘的内存 delta，不重扫受影响 chunk。
    /// 用于应用退出/切换引擎等不能阻塞 UI 的场景；丢弃的增量会在下次启动对账时重新发现。
    pub fn shutdown_fast(&self) {
        self.inner.shutdown_fast();
    }

    /// 扫描过程中因权限/IO 错误跳过的次数（IndexStats 之外的扩展统计）。
    pub fn error_count(&self) -> u64 {
        self.inner.error_count()
    }

    /// 索引数据目录（`manifest.json` 与 `chunks/` 所在目录）。
    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }
}

impl Drop for SearchEngine {
    fn drop(&mut self) {
        self.inner.shutdown();
    }
}
