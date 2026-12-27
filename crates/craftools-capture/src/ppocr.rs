//! 组件包内的 PP-OCRv6（RapidOCR 分发）ONNX 推理：文本检测 → 透视裁剪 → CTC 识别。
//!
//! 与系统 `Windows.Media.Ocr` 的取舍：系统 OCR 完全依赖用户安装的 OCR 语言包，中文常按字
//! 插入空格且低对比度/小字号下漏字明显；组件包内的 PP-OCRv6 模型与 ONNX Runtime 由用户
//! 按需下载（MSIX 版随安装包内置到 `Packs/`，优先只读使用），能提供更稳定的中英文混排效果。
//! 未安装组件包（或加载失败）时由上层回退系统 OCR。
//!
//! 预处理与后处理按 PaddleOCR/RapidOCR 的推理约定实现，且刻意保持纯 Rust、可单测：
//! - 检测前处理：按最长边 960 限制缩放并向上对齐到 32 的倍数，BGR 通道、ImageNet 均值方差；
//! - 检测后处理：概率图阈值 0.3、8 连通域、框均值阈值 0.5，再按 DB 的
//!   `distance = area * unclip_ratio / perimeter` 外扩；屏幕文字绝大多数为水平排版，
//!   这里采用轴对齐外接框而不是旋转最小外接矩形，减少无谓复杂度；
//! - 识别前处理：高度固定 48、等比缩放宽度，右侧用 0 填充到至少 320 宽（与 PaddleOCR
//!   `resize_norm_img` 的 padding 值一致），归一化到 [-1,1]；
//! - 识别后处理：贪心 CTC 解码；字典取 `PP-OCRv6_rec_small.onnx` 内嵌的 `character`
//!   metadata（按换行分隔），类别排列为 `blank(0) + 字典项 + 空格`。
//!
//! 模型输入名/输出名固定为组件包版本的 `x` / `fetch_name_0`；包的 SHA-256 已由 manifest
//! 固定，模型升级时需要同步核对这里的类别排列与通道顺序。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{anyhow, bail, Context, Result};

use crate::bgra::ImageBuf;
use crate::ocr::tidy_ocr_text;
use crate::ort::{OrtRuntime, OrtSession};

/// 检测模型最长边上限：与 PaddleOCR 默认 `limit_side_len=960` 一致，兼顾小字与内存。
const DET_MAX_SIDE: u32 = 960;
/// 检测概率图二值化阈值。
const DET_THRESH: f32 = 0.3;
/// 检测框平均置信度阈值。
const DET_BOX_THRESH: f32 = 0.5;
/// DB 外扩比例（PaddleOCR 默认 1.5）。
const DET_UNCLIP_RATIO: f32 = 1.5;
/// 检测连通域最少像素数。
const DET_MIN_PIXELS: usize = 4;

/// 识别模型输入高度。
const REC_HEIGHT: u32 = 48;
/// 识别输入最小宽度（右侧补 0 到该宽度）。
const REC_MIN_WIDTH: u32 = 320;
/// 识别输入最大宽度，避免超长行把输出张量撑得过大；4K 全屏截图的一条长行通常在 2k–3.5k 缩放宽度。
const REC_MAX_WIDTH: u32 = 4096;

/// 组件包推理引擎的展示名称。
pub(crate) const ENGINE_NAME: &str = "PP-OCRv6";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PackPaths {
    pub(crate) dll: PathBuf,
    pub(crate) det_model: PathBuf,
    pub(crate) rec_model: PathBuf,
}

/// 在组件包根目录下查找已安装的 ONNX Runtime 与 PP-OCRv6 模型。
///
/// 只按文件是否存在判断，不读取 `state.json`：解压是原子替换，文件齐全才视为可用；
/// 这样设置页刚安装完、下次截图即可生效，无需重启。
pub(crate) fn discover_packs(root: &Path) -> Option<PackPaths> {
    let dll = find_in_pack(root, "onnxruntime-cpu", "onnxruntime.dll")?;
    let ppocr_dir = root.join("ppocr-mobile");
    let mut versions: Vec<PathBuf> = fs::read_dir(&ppocr_dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.path())
        .collect();
    // 版本号目录按名称倒序优先取新版本；同版本内必须同时存在 det/rec。
    versions.sort();
    for dir in versions.into_iter().rev() {
        let det = dir.join("PP-OCRv6_det_small.onnx");
        let rec = dir.join("PP-OCRv6_rec_small.onnx");
        if det.is_file() && rec.is_file() {
            return Some(PackPaths {
                dll: dll.clone(),
                det_model: det,
                rec_model: rec,
            });
        }
    }
    None
}

fn find_in_pack(root: &Path, pack_id: &str, file: &str) -> Option<PathBuf> {
    let dir = root.join(pack_id);
    let mut versions: Vec<PathBuf> = fs::read_dir(&dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.path())
        .collect();
    versions.sort();
    for dir in versions.into_iter().rev() {
        let p = dir.join(file);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 进程内缓存的 PP-OCRv6 引擎。组件包未安装时 `None`，安装后下一次 OCR 会重新探测加载。
static ENGINE: OnceLock<Mutex<Option<Arc<PpOcrEngine>>>> = OnceLock::new();

fn engine_slot() -> &'static Mutex<Option<Arc<PpOcrEngine>>> {
    ENGINE.get_or_init(|| Mutex::new(None))
}

/// 按优先级在多个根目录中查找 PP-OCRv6 所需文件：先找 MSIX 内置的 `Packs/`，
/// 再回退 `%LOCALAPPDATA%\Craftools\packs`（NSIS/MSI/便携版的按需安装目录）。
pub(crate) fn discover_packs_in_roots(roots: &[PathBuf]) -> Option<PackPaths> {
    roots.iter().find_map(|root| discover_packs(root))
}

fn installed_pack_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(bundled) = craftools_core::paths::bundled_packs_dir() {
        roots.push(bundled);
    }
    roots.push(craftools_core::paths::packs_dir());
    roots
}

/// 组件包是否完整安装（仅文件检查，不加载 DLL/模型）。
pub(crate) fn packs_installed() -> bool {
    discover_packs_in_roots(&installed_pack_roots()).is_some()
}

/// 获取或按需加载组件包 OCR 引擎；未安装返回 `None`，加载或模型错误会写 WARN 日志。
pub(crate) fn engine() -> Option<Arc<PpOcrEngine>> {
    let mut slot = engine_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(engine) = slot.as_ref() {
        return Some(Arc::clone(engine));
    }
    let paths = discover_packs_in_roots(&installed_pack_roots())?;
    match PpOcrEngine::load(&paths) {
        Ok(engine) => {
            craftools_core::log_info!(
                "OCR 推理引擎已加载：{ENGINE_NAME}（ONNX Runtime {}）",
                engine.runtime_version
            );
            let engine = Arc::new(engine);
            *slot = Some(Arc::clone(&engine));
            Some(engine)
        }
        Err(e) => {
            craftools_core::log_warn!("组件包 OCR 推理引擎加载失败，将回退系统 OCR: {e:#}");
            None
        }
    }
}

/// 纯文本字符表：索引 0 为 CTC blank，1..=字典长度 为字典项，最后一项为空格。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Charset {
    entries: Vec<String>,
}

impl Charset {
    fn from_character_metadata(raw: &str) -> Self {
        let mut lines: Vec<&str> = raw.split('\n').collect();
        if lines.last() == Some(&"") {
            lines.pop();
        }
        let mut entries = Vec::with_capacity(lines.len() + 2);
        entries.push(String::new()); // index 0: blank
        entries.extend(lines.into_iter().map(|s| s.to_string()));
        entries.push(" ".to_string()); // 最后一项: use_space_char
        Self { entries }
    }

    pub(crate) fn classes(&self) -> usize {
        self.entries.len()
    }

    fn entry(&self, idx: usize) -> Option<&str> {
        self.entries.get(idx).map(|s| s.as_str())
    }
}

/// 从 ONNX 模型文件中读取 `ModelProto.metadata_props` 里键为 `character` 的字典字符串。
/// 只实现所需的 protobuf 线格式解析，避免为这一小块元数据引入 protobuf 依赖。
pub(crate) fn parse_character_metadata(model: &[u8]) -> Result<String> {
    let mut pos = 0usize;
    while pos < model.len() {
        let (tag, next) = read_varint(model, pos).context("解析 ONNX 顶层字段失败")?;
        pos = next;
        let field = tag >> 3;
        let wire = tag & 7;
        if field == 14 && wire == 2 {
            let (len, next) = read_varint(model, pos).context("解析 ONNX metadata 长度失败")?;
            pos = next;
            let end = pos
                .checked_add(len as usize)
                .filter(|end| *end <= model.len())
                .ok_or_else(|| anyhow!("ONNX metadata 长度越界"))?;
            if let Some(value) = parse_metadata_entry(&model[pos..end])? {
                return Ok(value);
            }
            pos = end;
        } else {
            pos = skip_field(model, pos, wire)?;
        }
    }
    bail!("识别模型缺少 character metadata，无法构建字典")
}

fn parse_metadata_entry(msg: &[u8]) -> Result<Option<String>> {
    let mut pos = 0usize;
    let mut key: Option<String> = None;
    let mut value: Option<String> = None;
    while pos < msg.len() {
        let (tag, next) = read_varint(msg, pos).context("解析 metadata 字段失败")?;
        pos = next;
        let field = tag >> 3;
        let wire = tag & 7;
        if (field == 1 || field == 2) && wire == 2 {
            let (len, next) = read_varint(msg, pos).context("解析 metadata 字符串长度失败")?;
            pos = next;
            let end = pos
                .checked_add(len as usize)
                .filter(|end| *end <= msg.len())
                .ok_or_else(|| anyhow!("metadata 字符串长度越界"))?;
            let text = std::str::from_utf8(&msg[pos..end])
                .context("metadata 不是合法 UTF-8")?
                .to_string();
            if field == 1 {
                key = Some(text);
            } else {
                value = Some(text);
            }
            pos = end;
        } else {
            pos = skip_field(msg, pos, wire)?;
        }
    }
    if key.as_deref() == Some("character") {
        Ok(Some(value.ok_or_else(|| anyhow!("character metadata 缺少 value"))?))
    } else {
        Ok(None)
    }
}

fn read_varint(data: &[u8], mut pos: usize) -> Result<(u64, usize)> {
    let mut value = 0u64;
    let mut shift = 0u32;
    loop {
        if pos >= data.len() {
            bail!("protobuf varint 截断");
        }
        let byte = data[pos];
        pos += 1;
        if shift >= 64 {
            bail!("protobuf varint 过长");
        }
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Ok((value, pos));
        }
        shift += 7;
    }
}

fn skip_field(data: &[u8], pos: usize, wire: u64) -> Result<usize> {
    match wire {
        0 => {
            let (_, next) = read_varint(data, pos)?;
            Ok(next)
        }
        1 => pos
            .checked_add(8)
            .filter(|p| *p <= data.len())
            .ok_or_else(|| anyhow!("protobuf fixed64 越界")),
        2 => {
            let (len, next) = read_varint(data, pos)?;
            next.checked_add(len as usize)
                .filter(|p| *p <= data.len())
                .ok_or_else(|| anyhow!("protobuf 长度字段越界"))
        }
        5 => pos
            .checked_add(4)
            .filter(|p| *p <= data.len())
            .ok_or_else(|| anyhow!("protobuf fixed32 越界")),
        other => bail!("不支持的 protobuf wire type {other}"),
    }
}

/// PP-OCRv6 引擎：持有检测/识别两个会话与字典。
pub(crate) struct PpOcrEngine {
    runtime_version: String,
    charset: Charset,
    det: OrtSession,
    rec: OrtSession,
    _runtime: Arc<OrtRuntime>,
}

impl PpOcrEngine {
    pub(crate) fn load(paths: &PackPaths) -> Result<Self> {
        let rec_bytes = fs::read(&paths.rec_model)
            .with_context(|| format!("读取识别模型失败: {}", paths.rec_model.display()))?;
        let character = parse_character_metadata(&rec_bytes)?;
        let charset = Charset::from_character_metadata(&character);
        if charset.classes() <= 2 {
            bail!("识别模型字库为空");
        }
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(2);
        let runtime = Arc::new(OrtRuntime::load(&paths.dll)?);
        let runtime_version = runtime.version().to_string();
        let det = runtime.create_session(&paths.det_model, threads)?;
        let rec = runtime.create_session(&paths.rec_model, threads)?;
        Ok(Self {
            runtime_version,
            charset,
            det,
            rec,
            _runtime: runtime,
        })
    }

    pub(crate) fn recognize(&self, img: &ImageBuf) -> Result<String> {
        if img.width == 0
            || img.height == 0
            || img.data.len() != (img.width as usize) * (img.height as usize) * 4
        {
            bail!("待识别图像尺寸无效");
        }
        let (mut det_input, dw, dh) = det_preprocess(img);
        let (dims, det_out) = self
            .det
            .run(&[1, 3, dh as i64, dw as i64], &mut det_input)
            .context("PP-OCRv6 文本检测失败")?;
        let (pw, ph) = match dims.as_slice() {
            [1, 1, h, w] if *h > 0 && *w > 0 => (*w as u32, *h as u32),
            [1, h, w] if *h > 0 && *w > 0 => (*w as u32, *h as u32),
            _ => (dw, dh),
        };
        let boxes = det_postprocess(&det_out, pw, ph, img.width, img.height);
        if boxes.is_empty() {
            return Ok(String::new());
        }
        let mut items: Vec<(Rect, String)> = Vec::new();
        for rect in boxes {
            let (mut rec_input, target_w) = rec_preprocess(img, rect);
            let (rdims, rout) = self
                .rec
                .run(&[1, 3, REC_HEIGHT as i64, target_w as i64], &mut rec_input)
                .with_context(|| format!("PP-OCRv6 文本识别失败: {rect:?}"))?;
            let text = decode_rec_output(&rdims, &rout, &self.charset)?;
            let tidied = tidy_ocr_text(&text);
            if !tidied.trim().is_empty() {
                items.push((rect, tidied.trim().to_string()));
            }
        }
        Ok(arrange_lines(items))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

/// 按最长边 960 缩放并向上对齐到 32 的倍数。
fn det_resize_dims(w: u32, h: u32) -> (u32, u32) {
    let max_side = w.max(h).max(1);
    let ratio = if max_side > DET_MAX_SIDE {
        DET_MAX_SIDE as f32 / max_side as f32
    } else {
        1.0
    };
    let rw = ((w as f32 * ratio).round() as u32).max(1);
    let rh = ((h as f32 * ratio).round() as u32).max(1);
    let rw = rw.div_ceil(32) * 32;
    let rh = rh.div_ceil(32) * 32;
    (rw.max(32), rh.max(32))
}

#[inline]
fn bgra_at(img: &ImageBuf, x: usize, y: usize) -> [f32; 3] {
    let idx = (y * img.width as usize + x) * 4;
    [
        img.data[idx] as f32,
        img.data[idx + 1] as f32,
        img.data[idx + 2] as f32,
    ]
}

/// 双线性采样，输出 BGR 原始 0..255 值；`fx/fy` 需已限制在源图范围内。
#[inline]
fn sample_bilinear(img: &ImageBuf, fx: f32, fy: f32) -> [f32; 3] {
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let x1 = (x0 + 1).min(img.width as i32 - 1).max(0);
    let y1 = (y0 + 1).min(img.height as i32 - 1).max(0);
    let x0 = x0.clamp(0, img.width as i32 - 1) as usize;
    let x1 = x1 as usize;
    let y0 = y0.clamp(0, img.height as i32 - 1) as usize;
    let y1 = y1 as usize;
    let wx = (fx - x0 as f32).clamp(0.0, 1.0);
    let wy = (fy - y0 as f32).clamp(0.0, 1.0);
    let p00 = bgra_at(img, x0, y0);
    let p10 = bgra_at(img, x1, y0);
    let p01 = bgra_at(img, x0, y1);
    let p11 = bgra_at(img, x1, y1);
    let mut out = [0f32; 3];
    for c in 0..3 {
        let top = p00[c] * (1.0 - wx) + p10[c] * wx;
        let bottom = p01[c] * (1.0 - wx) + p11[c] * wx;
        out[c] = top * (1.0 - wy) + bottom * wy;
    }
    out
}

const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];

/// 检测前处理：返回 CHW 浮点张量（BGR 通道，ImageNet 归一化）与模型输入宽高。
fn det_preprocess(img: &ImageBuf) -> (Vec<f32>, u32, u32) {
    let (dw, dh) = det_resize_dims(img.width, img.height);
    let plane = (dw as usize) * (dh as usize);
    let mut tensor = vec![0f32; 3 * plane];
    let sw = img.width as f32;
    let sh = img.height as f32;
    for y in 0..dh {
        let fy = (((y as f32 + 0.5) * sh / dh as f32) - 0.5).clamp(0.0, sh - 1.0);
        for x in 0..dw {
            let fx = (((x as f32 + 0.5) * sw / dw as f32) - 0.5).clamp(0.0, sw - 1.0);
            let px = sample_bilinear(img, fx, fy);
            let idx = y as usize * dw as usize + x as usize;
            for c in 0..3 {
                let v = (px[c] / 255.0 - DET_MEAN[c]) / DET_STD[c];
                tensor[c * plane + idx] = v;
            }
        }
    }
    (tensor, dw, dh)
}

/// 检测后处理：阈值化 + 8 连通域 + DB 外扩，返回原图坐标系下的文本框。
fn det_postprocess(prob: &[f32], pw: u32, ph: u32, orig_w: u32, orig_h: u32) -> Vec<Rect> {
    let n = (pw as usize) * (ph as usize);
    if n == 0 || prob.len() < n || orig_w == 0 || orig_h == 0 {
        return Vec::new();
    }
    let pw = pw as usize;
    let ph = ph as usize;
    let mask: Vec<bool> = prob[..n].iter().map(|p| *p > DET_THRESH).collect();
    let mut visited = vec![false; n];
    let mut stack: Vec<u32> = Vec::new();
    let mut boxes = Vec::new();

    for start in 0..n {
        if !mask[start] || visited[start] {
            continue;
        }
        visited[start] = true;
        stack.clear();
        stack.push(start as u32);
        let mut pixels = 0usize;
        let mut sum = 0f64;
        let mut min_x = pw;
        let mut max_x = 0usize;
        let mut min_y = ph;
        let mut max_y = 0usize;
        while let Some(idx) = stack.pop() {
            let i = idx as usize;
            let x = i % pw;
            let y = i / pw;
            pixels += 1;
            sum += prob[i] as f64;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
            let y0 = y.saturating_sub(1);
            let y1 = (y + 1).min(ph - 1);
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(pw - 1);
            for ny in y0..=y1 {
                for nx in x0..=x1 {
                    let ni = ny * pw + nx;
                    if mask[ni] && !visited[ni] {
                        visited[ni] = true;
                        stack.push(ni as u32);
                    }
                }
            }
        }
        if pixels < DET_MIN_PIXELS {
            continue;
        }
        let bw = max_x - min_x + 1;
        let bh = max_y - min_y + 1;
        if bw < 2 || bh < 2 {
            continue;
        }
        let score = (sum / pixels as f64) as f32;
        if score < DET_BOX_THRESH {
            continue;
        }
        // 用连通域面积近似多边形面积，再用 DB 的外扩公式得到文本行外框。
        let distance = (pixels as f32 * DET_UNCLIP_RATIO / (2.0 * (bw + bh) as f32)).max(1.0);
        let sx = orig_w as f32 / pw as f32;
        let sy = orig_h as f32 / ph as f32;
        let x0 = (((min_x as f32 - distance) * sx).floor() as i64).clamp(0, orig_w as i64) as u32;
        let x1 = (((max_x as f32 + 1.0 + distance) * sx).ceil() as i64)
            .clamp(0, orig_w as i64) as u32;
        let y0 = (((min_y as f32 - distance) * sy).floor() as i64).clamp(0, orig_h as i64) as u32;
        let y1 = (((max_y as f32 + 1.0 + distance) * sy).ceil() as i64)
            .clamp(0, orig_h as i64) as u32;
        if x1 > x0 && y1 > y0 {
            boxes.push(Rect {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            });
        }
    }
    boxes
}

/// 识别前处理：裁剪并等比缩放到高度 48，右侧补 0.0 到至少 320 宽（且按 8 对齐）。
fn rec_preprocess(img: &ImageBuf, rect: Rect) -> (Vec<f32>, u32) {
    let cw = rect.w.max(1);
    let ch = rect.h.max(1);
    let ratio = cw as f32 / ch as f32;
    let resized_w = ((REC_HEIGHT as f32 * ratio).ceil() as u32).max(1);
    let target_w = resized_w
        .max(REC_MIN_WIDTH)
        .div_ceil(8)
        .saturating_mul(8)
        .min(REC_MAX_WIDTH.max(REC_MIN_WIDTH));
    let actual_w = resized_w.min(target_w);
    let plane = (target_w as usize) * (REC_HEIGHT as usize);
    // PaddleOCR 的 padding 是在归一化之后补 0.0，而不是补 -1.0。
    let mut tensor = vec![0f32; 3 * plane];
    let x0 = rect.x as f32;
    let y0 = rect.y as f32;
    let x_max = (rect.x + rect.w - 1).min(img.width - 1) as f32;
    let y_max = (rect.y + rect.h - 1).min(img.height - 1) as f32;
    for y in 0..REC_HEIGHT {
        let fy = (y0 + (y as f32 + 0.5) * ch as f32 / REC_HEIGHT as f32 - 0.5).clamp(y0, y_max);
        for x in 0..actual_w {
            let fx = (x0 + (x as f32 + 0.5) * cw as f32 / actual_w as f32 - 0.5).clamp(x0, x_max);
            let px = sample_bilinear(img, fx, fy);
            let idx = y as usize * target_w as usize + x as usize;
            for c in 0..3 {
                let v = (px[c] / 255.0 - 0.5) / 0.5;
                tensor[c * plane + idx] = v;
            }
        }
    }
    (tensor, target_w)
}

/// 从识别模型输出 `[1, T, C]`（或 `[T, C]`）解码文本。
fn decode_rec_output(dims: &[i64], probs: &[f32], charset: &Charset) -> Result<String> {
    let classes = *dims.last().ok_or_else(|| anyhow!("识别输出维度为空"))?;
    if classes <= 0 {
        bail!("识别输出类别数无效: {dims:?}");
    }
    let classes = classes as usize;
    if charset.classes() != classes {
        bail!(
            "识别模型类别数 {classes} 与字典类别数 {} 不一致",
            charset.classes()
        );
    }
    let steps = probs.len() / classes;
    if steps == 0 {
        bail!("识别输出为空");
    }
    let (indices, _confidence) = ctc_greedy_decode(probs, steps, classes);
    let mut text = String::new();
    for idx in indices {
        if let Some(s) = charset.entry(idx) {
            text.push_str(s);
        }
    }
    Ok(text)
}

/// 贪心 CTC：每步取最大值，跳过 blank(0)，折叠连续重复类别；返回类别索引与平均置信度。
fn ctc_greedy_decode(probs: &[f32], steps: usize, classes: usize) -> (Vec<usize>, f32) {
    let mut out = Vec::new();
    let mut prev = 0usize;
    let mut score_sum = 0f32;
    let mut score_n = 0usize;
    for t in 0..steps {
        let row = &probs[t * classes..(t + 1) * classes];
        let mut best_idx = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_val {
                best_val = v;
                best_idx = i;
            }
        }
        if best_idx != 0 && best_idx != prev {
            out.push(best_idx);
            score_sum += best_val;
            score_n += 1;
        }
        prev = best_idx;
    }
    let confidence = if score_n > 0 {
        score_sum / score_n as f32
    } else {
        0.0
    };
    (out, confidence)
}

/// 将检测框按视觉行分组排序，行内按 x 排序；框间先以空格拼接，再统一清理中文间多余空格。
fn arrange_lines(mut items: Vec<(Rect, String)>) -> String {
    items.sort_by(|a, b| a.0.y.cmp(&b.0.y).then(a.0.x.cmp(&b.0.x)));
    let mut lines: Vec<Vec<(Rect, String)>> = Vec::new();
    for item in items {
        let (rect, _) = &item;
        let mut best: Option<(usize, i64)> = None;
        for (i, line) in lines.iter().enumerate() {
            let ly0 = line.iter().map(|(r, _)| r.y).min().unwrap_or(rect.y);
            let ly1 = line
                .iter()
                .map(|(r, _)| r.y + r.h)
                .max()
                .unwrap_or(rect.y + rect.h);
            let overlap = (ly1.min(rect.y + rect.h) as i64 - ly0.max(rect.y) as i64).max(0);
            let min_h = (ly1 - ly0).min(rect.h).max(1) as i64;
            if overlap * 2 < min_h {
                continue;
            }
            let line_x0 = line.iter().map(|(r, _)| r.x).min().unwrap_or(rect.x);
            let line_x1 = line
                .iter()
                .map(|(r, _)| r.x + r.w)
                .max()
                .unwrap_or(rect.x + rect.w);
            let gap = if rect.x >= line_x1 {
                rect.x - line_x1
            } else {
                line_x0.saturating_sub(rect.x + rect.w)
            };
            let line_h = (ly1 - ly0).max(1);
            if gap <= line_h.saturating_mul(2)
                && best.is_none_or(|(_, prev)| overlap > prev)
            {
                best = Some((i, overlap));
            }
        }
        match best {
            Some((i, _)) => lines[i].push(item),
            None => lines.push(vec![item]),
        }
    }
    lines.sort_by_key(|line| {
        let y = line.iter().map(|(r, _)| r.y).min().unwrap_or(0);
        let x = line.iter().map(|(r, _)| r.x).min().unwrap_or(0);
        (y, x)
    });
    let mut out_lines = Vec::new();
    for mut line in lines {
        line.sort_by_key(|(r, _)| r.x);
        let joined = line
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let tidied = tidy_ocr_text(&joined);
        if !tidied.is_empty() {
            out_lines.push(tidied);
        }
    }
    out_lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn len_field(field: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        push_varint(&mut out, (field << 3) | 2);
        push_varint(&mut out, payload.len() as u64);
        out.extend_from_slice(payload);
        out
    }

    fn metadata_proto(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut model = Vec::new();
        // 模拟顶层无关字段（graph field 7）与 varint 字段。
        model.extend_from_slice(&len_field(7, b"fake-graph"));
        for (k, v) in entries {
            let mut entry = Vec::new();
            entry.extend_from_slice(&len_field(1, k.as_bytes()));
            entry.extend_from_slice(&len_field(2, v.as_bytes()));
            model.extend_from_slice(&len_field(14, &entry));
        }
        model
    }

    #[test]
    fn character_metadata_is_extracted_from_onnx_model_bytes() {
        let model = metadata_proto(&[("other", "x"), ("character", "A\nB\n中")]);
        assert_eq!(parse_character_metadata(&model).unwrap(), "A\nB\n中");
        assert!(parse_character_metadata(&metadata_proto(&[("other", "x")])).is_err());
    }

    #[test]
    fn charset_places_blank_first_and_space_last() {
        let charset = Charset::from_character_metadata("A\nB\n中");
        assert_eq!(charset.classes(), 5);
        assert_eq!(charset.entry(0), Some(""));
        assert_eq!(charset.entry(1), Some("A"));
        assert_eq!(charset.entry(3), Some("中"));
        assert_eq!(charset.entry(4), Some(" "));
    }

    #[test]
    fn ctc_decode_collapses_repeats_and_skips_blank() {
        // steps=5, classes=4: blank=0, A=1, B=2, space=3
        let probs = vec![
            0.9, 0.05, 0.03, 0.02, // blank
            0.05, 0.9, 0.03, 0.02, // A
            0.02, 0.9, 0.05, 0.03, // A (repeat -> drop)
            0.05, 0.05, 0.05, 0.85, // space
            0.05, 0.05, 0.85, 0.05, // B
        ];
        let (idx, conf) = ctc_greedy_decode(&probs, 5, 4);
        assert_eq!(idx, vec![1, 3, 2]);
        assert!(conf > 0.8);
        let charset = Charset::from_character_metadata("A\nB");
        let text: String = idx.into_iter().filter_map(|i| charset.entry(i)).collect();
        assert_eq!(text, "A B");
    }

    #[test]
    fn det_resize_caps_long_side_and_aligns_to_32() {
        assert_eq!(det_resize_dims(1000, 260), (960, 256));
        assert_eq!(det_resize_dims(1920, 1080), (960, 544));
        assert_eq!(det_resize_dims(20, 10), (32, 32));
    }

    #[test]
    fn det_postprocess_expands_a_probability_component_into_original_coordinates() {
        let mut prob = vec![0f32; 100 * 100];
        for y in 40..50 {
            for x in 20..60 {
                prob[y * 100 + x] = 0.9;
            }
        }
        let boxes = det_postprocess(&prob, 100, 100, 100, 100);
        assert_eq!(boxes.len(), 1);
        let b = boxes[0];
        assert!(b.x < 20 && b.y < 40, "未按 DB 公式外扩: {b:?}");
        assert!(b.x + b.w > 60 && b.y + b.h > 50);
    }

    #[test]
    fn blank_probability_map_yields_no_text_boxes() {
        let prob = vec![0f32; 64 * 64];
        assert!(det_postprocess(&prob, 64, 64, 64, 64).is_empty());
    }

    #[test]
    fn boxes_on_the_same_visual_line_are_joined_and_lines_sorted() {
        let items = vec![
            (Rect { x: 10, y: 80, w: 60, h: 20 }, "第二行".to_string()),
            (Rect { x: 100, y: 10, w: 60, h: 20 }, "World".to_string()),
            (Rect { x: 10, y: 10, w: 60, h: 20 }, "Hello".to_string()),
        ];
        assert_eq!(arrange_lines(items), "Hello World\n第二行");
    }

    #[test]
    fn installed_pack_paths_are_discovered_only_when_required_files_exist() {
        let tmp = std::env::temp_dir().join(format!(
            "craftools_ppocr_paths_{}_{}",
            std::process::id(),
            craftools_core::paths::now_unix()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("onnxruntime-cpu/1.20.1")).unwrap();
        fs::create_dir_all(tmp.join("ppocr-mobile/6.0.0")).unwrap();
        fs::write(tmp.join("onnxruntime-cpu/1.20.1/onnxruntime.dll"), b"x").unwrap();
        fs::write(tmp.join("ppocr-mobile/6.0.0/PP-OCRv6_det_small.onnx"), b"d").unwrap();
        assert!(discover_packs(&tmp).is_none());
        fs::write(tmp.join("ppocr-mobile/6.0.0/PP-OCRv6_rec_small.onnx"), b"r").unwrap();
        let paths = discover_packs(&tmp).expect("all files present");
        assert!(paths.dll.ends_with("onnxruntime.dll"));
        assert!(paths.det_model.ends_with("PP-OCRv6_det_small.onnx"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bundled_pack_root_takes_priority_and_missing_bundle_falls_back_to_user_packs() {
        let base = std::env::temp_dir().join(format!(
            "craftools_ppocr_roots_{}_{}",
            std::process::id(),
            craftools_core::paths::now_unix()
        ));
        let _ = fs::remove_dir_all(&base);
        let bundled = base.join("bundled");
        let user = base.join("user");
        for (root, marker) in [(&bundled, b"b"), (&user, b"u")] {
            fs::create_dir_all(root.join("onnxruntime-cpu/1.20.1")).unwrap();
            fs::create_dir_all(root.join("ppocr-mobile/6.0.0")).unwrap();
            fs::write(root.join("onnxruntime-cpu/1.20.1/onnxruntime.dll"), marker).unwrap();
            fs::write(
                root.join("ppocr-mobile/6.0.0/PP-OCRv6_det_small.onnx"),
                marker,
            )
            .unwrap();
            fs::write(
                root.join("ppocr-mobile/6.0.0/PP-OCRv6_rec_small.onnx"),
                marker,
            )
            .unwrap();
        }

        let from_bundled = discover_packs_in_roots(&[bundled.clone(), user.clone()])
            .expect("内置目录优先命中");
        assert!(from_bundled.dll.starts_with(&bundled));

        let from_user = discover_packs_in_roots(&[base.join("missing"), user.clone()])
            .expect("内置缺失时回退用户目录");
        assert!(from_user.dll.starts_with(&user));
        assert!(discover_packs_in_roots(&[base.join("missing")]).is_none());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    #[ignore = "需要本机已安装组件包 onnxruntime-cpu 与 ppocr-mobile，验证真实 PP-OCRv6 中文识别链路"]
    fn installed_packs_recognize_chinese_and_english_screenshot_text() {
        let root = craftools_core::paths::packs_dir();
        let paths = discover_packs(&root).expect("组件包未安装：onnxruntime-cpu + ppocr-mobile");
        let engine = PpOcrEngine::load(&paths).expect("加载 PP-OCRv6 引擎失败");
        let bytes = include_bytes!("../tests/data/ocr_sample.png");
        let rgba = image::load_from_memory(bytes).expect("读取样张").to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for p in rgba.pixels() {
            bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
        let img = ImageBuf {
            width: w,
            height: h,
            data: bgra,
        };
        let text = engine.recognize(&img).expect("PP-OCRv6 识别失败");
        eprintln!("PP-OCRv6 识别结果:\n{text}");
        assert!(text.contains("今天天气真好"), "未识别到中文样张第一行: {text}");
        assert!(text.contains("Hello World 2026"), "未识别到英文样张第二行: {text}");
        assert!(text.contains("大爆炸"), "未识别到中文样张第三行: {text}");
    }

    #[test]
    #[ignore = "需要本机已安装组件包 onnxruntime-cpu 与 ppocr-mobile，验证深色主题/彩色/小字识别"]
    fn installed_packs_recognize_dark_theme_colored_and_small_text() {
        let root = craftools_core::paths::packs_dir();
        let paths = discover_packs(&root).expect("组件包未安装：onnxruntime-cpu + ppocr-mobile");
        let engine = PpOcrEngine::load(&paths).expect("加载 PP-OCRv6 引擎失败");
        let bytes = include_bytes!("../tests/data/ocr_sample_dark.png");
        let rgba = image::load_from_memory(bytes).expect("读取样张").to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for p in rgba.pixels() {
            bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
        let img = ImageBuf {
            width: w,
            height: h,
            data: bgra,
        };
        let text = engine.recognize(&img).expect("PP-OCRv6 识别失败");
        eprintln!("PP-OCRv6 深色样张识别结果:\n{text}");
        assert!(text.contains("组件包"), "未识别到标题: {text}");
        assert!(text.contains("modelscope.cn"), "未识别到彩色链接行: {text}");
        assert!(text.contains("v0.8.1"), "未识别到版本行: {text}");
        assert!(text.contains("quick brown fox"), "未识别到小字英文行: {text}");
    }

    #[test]
    #[ignore = "需要本机已安装组件包 onnxruntime-cpu 与 ppocr-mobile，验证超长文本行识别"]
    fn installed_packs_recognize_long_single_line_text() {
        let root = craftools_core::paths::packs_dir();
        let paths = discover_packs(&root).expect("组件包未安装：onnxruntime-cpu + ppocr-mobile");
        let engine = PpOcrEngine::load(&paths).expect("加载 PP-OCRv6 引擎失败");
        let bytes = include_bytes!("../tests/data/ocr_sample_long.png");
        let rgba = image::load_from_memory(bytes).expect("读取样张").to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for p in rgba.pixels() {
            bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
        let img = ImageBuf {
            width: w,
            height: h,
            data: bgra,
        };
        let text = engine.recognize(&img).expect("PP-OCRv6 识别失败");
        eprintln!("PP-OCRv6 超长行识别结果:\n{text}");
        assert!(text.contains("Craftools"), "未识别到长行内容: {text}");
        assert!(text.contains("中英文混排"), "未识别到长行中文: {text}");
    }
}
