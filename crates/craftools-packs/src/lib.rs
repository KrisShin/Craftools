//! craftools-packs — 可选组件包管理（manifest / 下载或本地导入 / SHA-256 校验 / 原子安装 / 卸载）。
//!
//! # 目录布局
//!
//! ```text
//! <root_dir>/
//!   state.json                     已安装组件包清单（原子写入）
//!   .tmp/                          临时下载的 zip（安装结束后清理）
//!   <id>/
//!     <version>/                   最终安装目录（解压内容）
//!     <version>.tmp/               临时解压目录（成功后 rename 为 <version>/）
//! ```
//!
//! # 行为概览
//!
//! - [`PackManager::new`] 幂等地创建 `root_dir` 并读取 `state.json` 恢复安装状态；目录缺失的记录会被丢弃。
//! - [`PackManager::new_with_bundled`] 额外接收一个只读的内置组件包目录（MSIX 包内的
//!   `Packs/`）：其中与清单版本一致的 `<id>/<version>/` 视为已安装、优先于用户目录，
//!   不能在应用内卸载或覆盖，也不会写入 `state.json`。非 MSIX 安装包不传该目录，行为不变。
//! - [`PackManager::install_blocking`] / [`PackManager::install_async`] / [`PackManager::install_from_file`]
//!   共享同一套安装逻辑：检查 `requires_elevation` → 递归安装 `depends_on`（检测循环依赖）→
//!   获取 zip（按 `urls` 顺序尝试 http/https、file://、本地路径，或离线导入文件）→
//!   校验 SHA-256 → 安全解压到 `<version>.tmp/` → 重命名到 `<version>/` → 更新 `state.json`。
//! - `sha256` 比较不区分大小写；`size_bytes` 仅作展示参考，不用于拦截安装。
//! - 进度回调：下载/复制阶段按已读字节比例映射到 `0.0..=0.9`（长度未知时单调递增），
//!   校验/解压阶段继续推进，成功结束时回调 `1.0`。含依赖时依赖占用前 15% 的进度区间。
//! - `state.json` 中记录的 `size_bytes` 是解压后实际写入的字节数。

mod archive;
mod download;
mod state;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

pub use state::{InstalledRecord, StateFile, STATE_FILE_NAME, STATE_SCHEMA};

/// 单个可选组件包在 manifest 中的定义。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackManifestEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: String,
    pub version: String,
    /// 参考下载体积（字节），仅用于界面展示，不严格拦截安装。
    pub size_bytes: u64,
    /// 压缩包 SHA-256（64 位十六进制，比较时不区分大小写）。
    pub sha256: String,
    /// 按顺序尝试的下载来源：`http(s)://`、`file:///...` 或本地路径。
    pub urls: Vec<String>,
    /// 依赖的组件包 id，安装本包前会先确保它们已安装。
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// 是否需要管理员权限；MVP 不支持提权安装，置为 `true` 的包会直接报错。
    #[serde(default)]
    pub requires_elevation: bool,
}

/// 组件包清单。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackManifest {
    pub schema: u32,
    pub packs: Vec<PackManifestEntry>,
}

impl PackManifest {
    /// 在清单中按 id 查找条目。
    pub fn find(&self, id: &str) -> Option<&PackManifestEntry> {
        self.packs.iter().find(|p| p.id == id)
    }

    /// 从 JSON 文本解析清单（例如设置页加载外部 `manifest.json`）。
    pub fn from_json_str(json: &str) -> Result<Self> {
        serde_json::from_str(json).context("解析组件包 manifest JSON 失败")
    }
}

/// 组件包的当前状态。
#[derive(Clone, Debug, PartialEq)]
pub enum InstallStatus {
    NotInstalled,
    Installed {
        version: String,
        path: PathBuf,
        size_bytes: u64,
    },
    Downloading {
        progress: f32,
    },
    Failed {
        error: String,
    },
}

/// 进度回调（已适配为可跨线程共享）。
type ProgressFn = Arc<dyn Fn(f32) + Send + Sync>;

struct Inner {
    root_dir: PathBuf,
    manifest: PackManifest,
    state: Mutex<ManagerState>,
}

struct ManagerState {
    /// 已安装记录（与 state.json 的 `installed` 对应）。
    installed: BTreeMap<String, InstalledRecord>,
    /// 安装包内置的只读组件包记录（来自 MSIX 包内 `Packs/`，不写入 state.json）。
    bundled: BTreeMap<String, InstalledRecord>,
    /// 当前进行中或最近失败的临时状态（Downloading / Failed），成功后移除。
    transient: BTreeMap<String, InstallStatus>,
    /// 正在安装或卸载中的组件包 id，防止并发操作同一目录。
    active: BTreeSet<String>,
}

impl ManagerState {
    /// 生成用于写入 `state.json` 的快照。
    fn snapshot(&self) -> StateFile {
        StateFile {
            schema: STATE_SCHEMA,
            installed: self.installed.clone(),
        }
    }
}

/// 可选组件包管理器。内部共享状态由 `Arc<Mutex<..>>` 保护，可克隆后跨线程使用。
#[derive(Clone)]
pub struct PackManager {
    inner: Arc<Inner>,
}

impl PackManager {
    /// 创建管理器：容错创建 `root_dir`，读取 `root_dir/state.json`（若存在）恢复已安装状态。
    ///
    /// 该方法不会失败：目录不可创建或 `state.json` 损坏时保持空状态，具体错误会在安装/卸载时暴露。
    pub fn new(root_dir: PathBuf, manifest: PackManifest) -> Self {
        Self::new_with_bundled(root_dir, manifest, None)
    }

    /// 与 [`PackManager::new`] 相同，但把 `bundled_dir`（MSIX 安装包内的 `Packs/`）中
    /// 清单版本齐全的组件包视为只读的内置组件：状态显示已安装、不可卸载、不会再次下载。
    pub fn new_with_bundled(
        root_dir: PathBuf,
        manifest: PackManifest,
        bundled_dir: Option<PathBuf>,
    ) -> Self {
        let root_dir = absolutize(root_dir);
        let _ = fs::create_dir_all(&root_dir);
        let loaded = state::load(&root_dir);
        let bundled = match bundled_dir {
            Some(dir) => scan_bundled(&absolutize(dir), &manifest),
            None => BTreeMap::new(),
        };
        Self {
            inner: Arc::new(Inner {
                root_dir,
                manifest,
                state: Mutex::new(ManagerState {
                    installed: loaded.installed,
                    bundled,
                    transient: BTreeMap::new(),
                    active: BTreeSet::new(),
                }),
            }),
        }
    }

    /// 组件包是否随安装包内置（只读，跨更新由安装包整体替换）。
    pub fn is_bundled(&self, id: &str) -> bool {
        lock_state(&self.inner).bundled.contains_key(id)
    }

    /// 当前使用的清单。
    pub fn manifest(&self) -> &PackManifest {
        &self.inner.manifest
    }

    /// 组件包根目录（已转为绝对路径）。
    pub fn root_dir(&self) -> &Path {
        &self.inner.root_dir
    }

    /// 按 id 查找清单条目。
    pub fn entry(&self, id: &str) -> Option<&PackManifestEntry> {
        self.inner.manifest.find(id)
    }

    /// 查询组件包状态。未知 id 返回 [`InstallStatus::NotInstalled`]。
    ///
    /// 正在安装或最近安装失败时返回 [`InstallStatus::Downloading`] / [`InstallStatus::Failed`]；
    /// 内置组件包（见 [`PackManager::new_with_bundled`]）优先返回已安装；
    /// 否则根据 `state.json` 记录返回 [`InstallStatus::Installed`] 或 [`InstallStatus::NotInstalled`]。
    pub fn status(&self, id: &str) -> InstallStatus {
        let st = lock_state(&self.inner);
        if let Some(rec) = st.bundled.get(id) {
            return InstallStatus::Installed {
                version: rec.version.clone(),
                path: rec.path.clone(),
                size_bytes: rec.size_bytes,
            };
        }
        if let Some(t) = st.transient.get(id) {
            if matches!(t, InstallStatus::Downloading { .. } | InstallStatus::Failed { .. }) {
                return t.clone();
            }
        }
        match st.installed.get(id) {
            Some(rec) => InstallStatus::Installed {
                version: rec.version.clone(),
                path: rec.path.clone(),
                size_bytes: rec.size_bytes,
            },
            None => InstallStatus::NotInstalled,
        }
    }

    /// 在后台线程安装组件包，立即返回。
    ///
    /// 未知 id、`requires_elevation` 或同一组件包正在安装时同步返回 `Err`；
    /// 相同版本已安装（且依赖完整）时直接返回 `Ok(())`。
    /// 后台进度通过 [`PackManager::status`] 观察：`Downloading { progress }` → `Installed` / `Failed`。
    pub fn install_async(&self, id: &str) -> Result<()> {
        let entry = self
            .inner
            .manifest
            .find(id)
            .cloned()
            .ok_or_else(|| anyhow!("未知的组件包: {id}"))?;
        validate_entry(&entry)?;

        // 内置组件包已随安装包提供：幂等返回，不启动下载线程。
        if bundled_pack_path(&self.inner, &entry.id).is_some() {
            return Ok(());
        }

        // 已安装相同版本且依赖完整：无需启动线程。
        if is_currently_installed(&self.inner, &entry) && deps_satisfied(&self.inner, &entry) {
            return Ok(());
        }

        {
            let mut st = lock_state(&self.inner);
            if !st.active.insert(entry.id.clone()) {
                bail!("组件包 {} 正在安装中，请稍候重试", entry.id);
            }
            st.transient.insert(
                entry.id.clone(),
                InstallStatus::Downloading { progress: 0.0 },
            );
        }

        let inner = Arc::clone(&self.inner);
        let thread_id = entry.id.clone();
        let spawn_result = std::thread::Builder::new()
            .name(format!("craftools-pack-install-{thread_id}"))
            .spawn(move || {
                let noop: ProgressFn = Arc::new(|_| {});
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut stack = Vec::new();
                    install_inner(&inner, &thread_id, &noop, &mut stack, None, true)
                }));
                if outcome.is_err() {
                    // 线程内 panic（正常路径不会发生）：兜底标记失败并释放占用。
                    let mut st = lock_state(&inner);
                    st.active.remove(&thread_id);
                    st.transient.insert(
                        thread_id.clone(),
                        InstallStatus::Failed {
                            error: format!("安装线程异常终止（{thread_id}）"),
                        },
                    );
                }
                // Ok(Err(_))：install_inner 已写入 Failed 状态并释放占用。
            });

        if let Err(e) = spawn_result {
            let mut st = lock_state(&self.inner);
            st.active.remove(&entry.id);
            st.transient.remove(&entry.id);
            return Err(anyhow!("无法启动安装线程: {e}"));
        }
        Ok(())
    }

    /// 在当前线程同步安装组件包（自动先装依赖），返回最终安装目录 `<root_dir>/<id>/<version>/`。
    ///
    /// 相同版本已安装（且目录存在、依赖完整）时直接返回现有路径（幂等）。
    /// 失败时状态变为 `Failed { error }`，不会残留半成品目录。
    pub fn install_blocking(
        &self,
        id: &str,
        progress: Option<Box<dyn Fn(f32) + Send>>,
    ) -> Result<PathBuf> {
        let progress = wrap_progress(progress);
        let mut stack = Vec::new();
        install_inner(&self.inner, id, &progress, &mut stack, None, false)
    }

    /// 从本地 zip 离线导入组件包，校验方式与在线安装一致（SHA-256、安全解压、原子切换）。
    ///
    /// 依赖仍按清单解析并安装；相同版本已安装时幂等返回现有路径；内置组件包直接返回包内路径。
    pub fn install_from_file(&self, id: &str, archive: &Path) -> Result<PathBuf> {
        if let Some(path) = bundled_pack_path(&self.inner, id) {
            return Ok(path);
        }
        // 显式导入时先确认用户选择的文件存在（即使该包已安装，也不静默忽略无效路径）。
        let meta = fs::metadata(archive)
            .with_context(|| format!("无法读取本地安装包 {}", archive.display()))?;
        if !meta.is_file() {
            bail!("本地安装包不是文件: {}", archive.display());
        }
        let noop: ProgressFn = Arc::new(|_| {});
        let mut stack = Vec::new();
        install_inner(&self.inner, id, &noop, &mut stack, Some(archive), false)
    }

    /// 卸载组件包：删除 `<root_dir>/<id>/` 目录并更新 `state.json`。
    ///
    /// 幂等：未安装的 id（合法路径名）返回 `Ok(())`。正在安装中的组件包返回 `Err`；
    /// 随安装包内置的只读组件包返回 `Err`，不触碰包内文件。
    pub fn uninstall(&self, id: &str) -> Result<()> {
        if !is_safe_segment(id) {
            bail!("组件包 id 非法（不能包含路径分隔符或 ..）: {id:?}");
        }
        if self.is_bundled(id) {
            bail!("组件包 {id} 已内置在安装包中，无法卸载");
        }
        {
            let mut st = lock_state(&self.inner);
            if !st.active.insert(id.to_owned()) {
                bail!("组件包 {id} 正在安装中，无法卸载");
            }
            st.transient.remove(id);
        }
        let _guard = ActiveGuard {
            inner: Arc::clone(&self.inner),
            id: id.to_owned(),
        };

        let pack_dir = self.inner.root_dir.join(id);
        if pack_dir.exists() {
            fs::remove_dir_all(&pack_dir)
                .with_context(|| format!("无法删除组件包目录 {}", pack_dir.display()))?;
        }

        let mut st = lock_state(&self.inner);
        let was_installed = st.installed.remove(id).is_some();
        if was_installed {
            state::save(&self.inner.root_dir, &st.snapshot()).context("更新 state.json 失败")?;
        }
        Ok(())
    }

    /// 内置组件包清单：OCR 运行时、OCR 模型与可选的图像修补模型。
    ///
    /// 资产托管在魔搭社区仓库 `KrisShin/Craftools-Packs`（与 Bead 的 OCR 资产方案一致，
    /// 国内可直连下载，不依赖 GitHub Releases）；`sha256` 与 `size_bytes` 对应仓库内实际 zip。
    pub fn builtin_manifest() -> PackManifest {
        const MODELSCOPE_BASE: &str = "https://modelscope.cn/models/KrisShin/Craftools-Packs/resolve/master";

        PackManifest {
            schema: 1,
            packs: vec![
                PackManifestEntry {
                    id: "onnxruntime-cpu".to_owned(),
                    name: "ONNX Runtime (CPU)".to_owned(),
                    description: "ONNX Runtime 1.20.1 CPU 推理运行时（Windows x64，含 onnxruntime.dll 与许可证），\
                        OCR 引擎的底层运行时依赖。"
                        .to_owned(),
                    kind: "runtime".to_owned(),
                    version: "1.20.1".to_owned(),
                    size_bytes: 4_573_700,
                    sha256: "8e99cc8d1f4be7e8ae9492df370c85cf22688cc872df73edc77ef52ff57342b0".to_owned(),
                    urls: vec![format!("{MODELSCOPE_BASE}/onnxruntime-cpu-1.20.1.zip")],
                    depends_on: Vec::new(),
                    requires_elevation: false,
                },
                PackManifestEntry {
                    id: "ppocr-mobile".to_owned(),
                    name: "PP-OCRv6 Mobile 模型".to_owned(),
                    description: "PP-OCRv6 Mobile 离线文字识别模型（small 检测 + 识别，字符字典内嵌），\
                        支持中英/多语种识别，用于截图取字等 OCR 功能；安装时自动安装 onnxruntime-cpu。"
                        .to_owned(),
                    kind: "ocr-model".to_owned(),
                    version: "6.0.0".to_owned(),
                    size_bytes: 26_566_965,
                    sha256: "03f2b2ad1dff36eaa8656967d60ce11421d31e42cfc0f90f07bedae01051b356".to_owned(),
                    urls: vec![format!("{MODELSCOPE_BASE}/ppocr-mobile-6.0.0.zip")],
                    depends_on: vec!["onnxruntime-cpu".to_owned()],
                    requires_elevation: false,
                },
                PackManifestEntry {
                    id: "mi-gan-inpaint".to_owned(),
                    name: "MI-GAN 图像修补模型".to_owned(),
                    description: "MI-GAN 图像修补（inpainting）ONNX 模型（流水线 v2），可选组件，\
                        用于擦除截图/贴图中的多余内容。"
                        .to_owned(),
                    kind: "model".to_owned(),
                    version: "1.0.0".to_owned(),
                    size_bytes: 24_523_466,
                    sha256: "f87e4934248e057277a4a548586de6808eaa0101e7b7e3032565b3272879dc86".to_owned(),
                    urls: vec![format!("{MODELSCOPE_BASE}/mi-gan-inpaint-1.0.0.zip")],
                    depends_on: Vec::new(),
                    requires_elevation: false,
                },
            ],
        }
    }
}

// ---------------------------------------------------------------------------
// 内部实现
// ---------------------------------------------------------------------------

/// 释放 `active` 占用的 RAII 守卫（正常返回、错误返回与 panic 展开都会执行）。
struct ActiveGuard {
    inner: Arc<Inner>,
    id: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut st = lock_state(&self.inner);
        st.active.remove(&self.id);
    }
}

fn lock_state(inner: &Inner) -> MutexGuard<'_, ManagerState> {
    inner
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(p),
            Err(_) => p,
        }
    }
}

/// 校验 id / version 可作为单层目录名安全使用，并检查提权标记。
fn validate_entry(entry: &PackManifestEntry) -> Result<()> {
    if !is_safe_segment(&entry.id) {
        bail!(
            "组件包 id 非法（不能包含路径分隔符、冒号、.. 或首尾点号）: {:?}",
            entry.id
        );
    }
    if !is_safe_segment(&entry.version) {
        bail!(
            "组件包 {} 的版本号非法（不能用作目录名）: {:?}",
            entry.id,
            entry.version
        );
    }
    if entry.requires_elevation {
        bail!(
            "组件包 {}（{}）需要管理员权限，MVP 不支持提权安装",
            entry.id,
            entry.name
        );
    }
    Ok(())
}

/// 判断字符串是否可安全地作为 `<root_dir>` 下的单层目录名（id 或 version）。
///
/// 拒绝：空串、过长、以 `.` 开头或结尾、包含 `..`、控制字符、Windows 保留字符 `/\:*?"<>|`。
pub(crate) fn is_safe_segment(s: &str) -> bool {
    if s.is_empty() || s.len() > 128 {
        return false;
    }
    if s.starts_with('.') || s.ends_with('.') || s.ends_with(' ') {
        return false;
    }
    if s.contains("..") {
        return false;
    }
    !s.chars()
        .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
}

fn install_dir(inner: &Inner, entry: &PackManifestEntry) -> PathBuf {
    inner.root_dir.join(&entry.id).join(&entry.version)
}

/// 查找内置组件包路径（只读，来自安装包 `Packs/`）。
fn bundled_pack_path(inner: &Inner, id: &str) -> Option<PathBuf> {
    let st = lock_state(inner);
    st.bundled.get(id).map(|r| r.path.clone())
}

/// 扫描安装包内置组件目录：只接受清单中完全匹配的 `<id>/<version>/` 且目录非空。
fn scan_bundled(dir: &Path, manifest: &PackManifest) -> BTreeMap<String, InstalledRecord> {
    let mut bundled = BTreeMap::new();
    if !dir.is_dir() {
        return bundled;
    }
    for entry in &manifest.packs {
        if !is_safe_segment(&entry.id) || !is_safe_segment(&entry.version) {
            continue;
        }
        let pack_dir = dir.join(&entry.id).join(&entry.version);
        if !pack_dir.is_dir() {
            continue;
        }
        let size_bytes = directory_size(&pack_dir);
        if size_bytes == 0 {
            continue;
        }
        bundled.insert(
            entry.id.clone(),
            InstalledRecord {
                id: entry.id.clone(),
                version: entry.version.clone(),
                path: pack_dir,
                size_bytes,
                installed_at: 0,
            },
        );
    }
    bundled
}

fn directory_size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            total = total.saturating_add(directory_size(&entry.path()));
        } else if ft.is_file() {
            total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
        }
    }
    total
}

/// 清单中的版本是否已安装且目录存在（内置组件包视为已安装）。
fn is_currently_installed(inner: &Inner, entry: &PackManifestEntry) -> bool {
    let st = lock_state(inner);
    if st.bundled.contains_key(&entry.id) {
        return true;
    }
    match st.installed.get(&entry.id) {
        Some(rec) => rec.version == entry.version && install_dir(inner, entry).is_dir(),
        None => false,
    }
}

/// 递归检查 entry 的所有传递依赖是否都已按清单版本安装（带 visited 防止清单自环）。
fn deps_satisfied(inner: &Inner, entry: &PackManifestEntry) -> bool {
    fn check(inner: &Inner, entry: &PackManifestEntry, visited: &mut BTreeSet<String>) -> bool {
        for dep_id in &entry.depends_on {
            if !visited.insert(dep_id.clone()) {
                continue;
            }
            let Some(dep) = inner.manifest.find(dep_id) else {
                return false;
            };
            if !is_currently_installed(inner, dep) {
                return false;
            }
            if !check(inner, dep, visited) {
                return false;
            }
        }
        true
    }
    let mut visited = BTreeSet::new();
    check(inner, entry, &mut visited)
}

/// 已安装记录的 size_bytes（慢路径命中幂等时沿用）。
fn installed_size_of(inner: &Inner, entry: &PackManifestEntry) -> u64 {
    let st = lock_state(inner);
    st.installed
        .get(&entry.id)
        .or_else(|| st.bundled.get(&entry.id))
        .map(|r| r.size_bytes)
        .unwrap_or(0)
}

/// 把调用方的 `Box<dyn Fn(f32) + Send>` 适配成可在内部共享的进度回调。
fn wrap_progress(cb: Option<Box<dyn Fn(f32) + Send>>) -> ProgressFn {
    match cb {
        Some(cb) => {
            // Mutex 让闭包满足 Sync；只在当前安装线程内串行调用。
            let cb = Mutex::new(cb);
            Arc::new(move |p: f32| {
                if let Ok(guard) = cb.lock() {
                    guard(p.clamp(0.0, 1.0));
                }
            })
        }
        None => Arc::new(|_| {}),
    }
}

/// 把子区间 [0,1] 的进度映射到父回调的 [start, end]。
fn map_progress(parent: &ProgressFn, start: f32, end: f32) -> ProgressFn {
    let parent = Arc::clone(parent);
    Arc::new(move |p: f32| {
        let p = if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 };
        parent(start + (end - start) * p);
    })
}

/// 安装核心：依赖递归、来源获取、校验、解压、原子切换与状态持久化。
///
/// - `stack`：当前递归调用链（用于循环依赖检测）。
/// - `source`：`Some(path)` 表示离线导入（仅顶层使用，依赖仍走 manifest 的 urls）。
/// - `already_claimed`：调用方（`install_async`）是否已预先占用 `active` 并写入初始状态。
fn install_inner(
    inner: &Arc<Inner>,
    id: &str,
    progress: &ProgressFn,
    stack: &mut Vec<String>,
    source: Option<&Path>,
    already_claimed: bool,
) -> Result<PathBuf> {
    if stack.iter().any(|s| s == id) {
        bail!("检测到循环依赖: {} -> {id}", stack.join(" -> "));
    }
    let entry = inner
        .manifest
        .find(id)
        .cloned()
        .ok_or_else(|| anyhow!("未知的组件包: {id}"))?;
    validate_entry(&entry)?;

    // 内置组件包已随安装包提供：直接返回只读包内路径，不下载、不解压、不写 state.json。
    if let Some(path) = bundled_pack_path(inner, &entry.id) {
        return Ok(path);
    }

    // 幂等快速路径：相同版本已安装且依赖完整 → 直接返回现有路径。
    if !already_claimed && is_currently_installed(inner, &entry) && deps_satisfied(inner, &entry) {
        return Ok(install_dir(inner, &entry));
    }

    if !already_claimed {
        let mut st = lock_state(inner);
        if !st.active.insert(entry.id.clone()) {
            bail!("组件包 {} 正在安装中，请稍候重试", entry.id);
        }
        st.transient.insert(
            entry.id.clone(),
            InstallStatus::Downloading { progress: 0.0 },
        );
    }
    let _guard = ActiveGuard {
        inner: Arc::clone(inner),
        id: entry.id.clone(),
    };

    let dep_count = entry.depends_on.len();
    let dep_share: f32 = if dep_count > 0 { 0.15 } else { 0.0 };
    let self_progress = map_progress(progress, dep_share, 1.0);
    let target_dir = install_dir(inner, &entry);
    let pack_dir = inner.root_dir.join(&entry.id);
    let staging_dir = pack_dir.join(format!("{}.tmp", entry.version));

    let outcome: Result<(PathBuf, u64)> = (|| {
        // 1) 依赖：安装前先递归确保全部依赖就绪。
        stack.push(entry.id.clone());
        let mut deps_result: Result<()> = Ok(());
        for (i, dep_id) in entry.depends_on.iter().enumerate() {
            let start = dep_share * i as f32 / dep_count as f32;
            let end = dep_share * (i + 1) as f32 / dep_count as f32;
            let dep_progress = map_progress(progress, start, end);
            if let Err(e) = install_inner(inner, dep_id, &dep_progress, stack, None, false) {
                deps_result = Err(e.context(format!(
                    "安装 {} 的依赖 {} 失败",
                    entry.id, dep_id
                )));
                break;
            }
        }
        stack.pop();
        deps_result?;

        // 2) 自身：依赖安装后再次检查幂等（慢路径：依赖刚被补装）。
        if is_currently_installed(inner, &entry) {
            self_progress(0.0);
            self_progress(1.0);
            return Ok((target_dir.clone(), installed_size_of(inner, &entry)));
        }

        // 清理上次失败遗留的临时解压目录（pack_dir 本身延迟到解压阶段才创建）。
        if staging_dir.exists() {
            let _ = fs::remove_dir_all(&staging_dir);
        }

        // 3) 获取 zip：离线导入直接用给定文件，否则按 urls 顺序尝试。
        let (temp_guard, archive_path, hash_range, extract_range) = match source {
            Some(user_path) => {
                let meta = fs::metadata(user_path)
                    .with_context(|| format!("无法读取本地安装包 {}", user_path.display()))?;
                if !meta.is_file() {
                    bail!("不是有效的文件: {}", user_path.display());
                }
                (
                    None,
                    user_path.to_path_buf(),
                    (0.0f32, 0.88f32),
                    (0.88f32, 0.99f32),
                )
            }
            None => {
                let fetch_progress = map_progress(&self_progress, 0.0, 0.88);
                let temp = download::fetch_archive(
                    &inner.root_dir,
                    &entry.id,
                    &entry.urls,
                    fetch_progress.as_ref(),
                )?;
                let path = temp.path().to_path_buf();
                (
                    Some(temp),
                    path,
                    (0.88f32, 0.91f32),
                    (0.91f32, 0.99f32),
                )
            }
        };

        // 4) SHA-256 校验：不一致立即失败（不安装、不写 state.json，临时文件随 guard 清理）。
        let hash_progress = map_progress(&self_progress, hash_range.0, hash_range.1);
        download::verify_sha256(&archive_path, &entry.sha256, Some(hash_progress.as_ref()))
            .with_context(|| format!("组件包 {} 校验失败，未安装", entry.id))?;

        // 5) 安全解压到 <root>/<id>/<version>.tmp/
        let extract_progress = map_progress(&self_progress, extract_range.0, extract_range.1);
        let extracted_size =
            archive::extract_zip(&archive_path, &staging_dir, extract_progress.as_ref())
                .with_context(|| format!("解压组件包 {} 失败", entry.id))?;
        drop(temp_guard); // 压缩包用完即可删除

        // 6) 原子切换：删除已存在的目标目录后 rename 到最终位置。
        let final_dir = finalize_staging(&staging_dir, &target_dir)
            .with_context(|| format!("无法将 {} 安装到 {}", entry.id, target_dir.display()))?;
        cleanup_old_entries(&pack_dir, &entry.version);
        self_progress(1.0);
        Ok((final_dir, extracted_size))
    })();

    match outcome {
        Ok((final_dir, extracted_size)) => {
            let mut st = lock_state(inner);
            st.transient.remove(&entry.id);
            st.installed.insert(
                entry.id.clone(),
                InstalledRecord {
                    id: entry.id.clone(),
                    version: entry.version.clone(),
                    path: final_dir.clone(),
                    size_bytes: extracted_size,
                    installed_at: state::now_unix(),
                },
            );
            if let Err(e) = state::save(&inner.root_dir, &st.snapshot()) {
                // 状态持久化失败则回滚已切换的目录，保证磁盘与 state.json 一致。
                let _ = fs::remove_dir_all(&final_dir);
                st.installed.remove(&entry.id);
                let msg = format!(
                    "写入 state.json 失败，已回滚组件包 {} 的安装: {e:#}",
                    entry.id
                );
                st.transient.insert(
                    entry.id.clone(),
                    InstallStatus::Failed { error: msg.clone() },
                );
                return Err(anyhow!(msg));
            }
            Ok(final_dir)
        }
        Err(e) => {
            // 清理半成品解压目录，以及本次新建且已为空的 <root>/<id>/ 目录
            // （若其中仍有旧版本，remove_dir 会因非空而失败，不会误删）；
            // 临时 zip 已由 TempArchive 的 Drop 清理。
            let _ = fs::remove_dir_all(&staging_dir);
            let _ = fs::remove_dir(&pack_dir);
            let msg = format!("{e:#}");
            let mut st = lock_state(inner);
            st.transient
                .insert(entry.id.clone(), InstallStatus::Failed { error: msg });
            Err(e)
        }
    }
}

/// 把暂存目录切换到最终目录：先把旧目标改名为备份，再 rename 暂存目录；
/// 若切换失败则恢复备份，避免旧版本被提前删除导致状态不一致。
fn finalize_staging(staging: &Path, target: &Path) -> Result<PathBuf> {
    let backup = target.with_file_name(format!(
        ".{}.old.{}",
        target.file_name().unwrap_or_default().to_string_lossy(),
        crate::download::unique_suffix()
    ));
    let had_target = target.exists();
    if had_target {
        let _ = fs::remove_dir_all(&backup);
        fs::rename(target, &backup)
            .with_context(|| format!("无法暂存已存在的目录 {}", target.display()))?;
    }
    if let Err(e) = fs::rename(staging, target) {
        if had_target {
            let _ = fs::rename(&backup, target);
        }
        return Err(e).with_context(|| {
            format!(
                "重命名 {} -> {} 失败",
                staging.display(),
                target.display()
            )
        });
    }
    if had_target {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(target.to_path_buf())
}

/// 安装成功后清理 `<root>/<id>/` 下除当前版本外的旧版本目录与残留 `.tmp`（尽力而为）。
fn cleanup_old_entries(pack_dir: &Path, keep_version: &str) {
    let Ok(entries) = fs::read_dir(pack_dir) else {
        return;
    };
    for ent in entries.flatten() {
        let name = ent.file_name();
        if name.to_string_lossy() == keep_version {
            continue;
        }
        let path = ent.path();
        let res = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        let _ = res;
    }
}

#[cfg(test)]
mod tests;
