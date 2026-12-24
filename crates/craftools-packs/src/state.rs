//! 安装状态持久化：`<root_dir>/state.json`。
//!
//! 文件格式（JSON，UTF-8）：
//!
//! ```json
//! {
//!   "schema": 1,
//!   "installed": {
//!     "onnxruntime-cpu": {
//!       "id": "onnxruntime-cpu",
//!       "version": "1.20.1",
//!       "path": "C:\\Users\\me\\AppData\\Local\\Craftools\\packs\\onnxruntime-cpu\\1.20.1",
//!       "size_bytes": 20971520,
//!       "installed_at": 1766300000
//!     }
//!   }
//! }
//! ```
//!
//! - `size_bytes` 为解压后实际写入磁盘的字节数（不是 manifest 中的参考下载体积）。
//! - `installed_at` 为安装完成时的 Unix 时间戳（秒）。
//! - 写入采用“先写 `state.json.tmp` 再 rename 覆盖”的原子方式。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const STATE_FILE_NAME: &str = "state.json";
pub const STATE_SCHEMA: u32 = 1;

/// 单条已安装组件包记录（对应 `state.json` 中 `installed.<id>` 的值）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledRecord {
    pub id: String,
    pub version: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub installed_at: u64,
}

fn default_schema() -> u32 {
    STATE_SCHEMA
}

/// `state.json` 的完整内容。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StateFile {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub installed: BTreeMap<String, InstalledRecord>,
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            schema: STATE_SCHEMA,
            installed: BTreeMap::new(),
        }
    }
}

pub fn state_path(root: &Path) -> PathBuf {
    root.join(STATE_FILE_NAME)
}

/// 读取 `state.json`。文件不存在、无法读取或内容损坏时返回空状态（容错，不 panic）。
///
/// 加载时以当前 `root_dir` 重新计算每条记录的安装目录，并丢弃目录已不存在的记录
/// （例如用户手动删除了 `packs/<id>/`），保证 `status()` 反映磁盘真实情况。
pub fn load(root: &Path) -> StateFile {
    let bytes = match fs::read(state_path(root)) {
        Ok(b) => b,
        Err(_) => return StateFile::default(),
    };
    let parsed: StateFile = match serde_json::from_slice(&bytes) {
        Ok(s) => s,
        Err(_) => return StateFile::default(),
    };
    let mut kept = BTreeMap::new();
    for (key, mut rec) in parsed.installed {
        if rec.id.is_empty() {
            rec.id = key.clone();
        }
        if rec.id != key {
            continue;
        }
        if !crate::is_safe_segment(&rec.id) || !crate::is_safe_segment(&rec.version) {
            continue;
        }
        let dir = root.join(&rec.id).join(&rec.version);
        if !dir.is_dir() {
            continue;
        }
        rec.path = dir;
        kept.insert(key, rec);
    }
    StateFile {
        schema: STATE_SCHEMA,
        installed: kept,
    }
}

/// 原子写入 `state.json`：先写 `state.json.tmp`，再 rename 覆盖正式文件。
pub fn save(root: &Path, state: &StateFile) -> Result<()> {
    fs::create_dir_all(root).with_context(|| format!("无法创建组件包目录 {}", root.display()))?;
    let payload = serde_json::to_vec_pretty(state).context("序列化 state.json 失败")?;
    let tmp = root.join(format!("{STATE_FILE_NAME}.tmp"));
    let dst = state_path(root);
    fs::write(&tmp, &payload).with_context(|| format!("写入 {} 失败", tmp.display()))?;
    if let Err(e) = fs::rename(&tmp, &dst) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("替换 {} 失败", dst.display()));
    }
    Ok(())
}

/// 当前 Unix 时间戳（秒）；系统时间早于 1970 时返回 0。
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
