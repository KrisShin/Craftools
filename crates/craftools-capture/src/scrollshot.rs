//! 滚动长截图拼接：先分类固定顶/底栏与滚动内容，再在内容区估计纵向位移、只把新出现的行追加到结果图。
//!
//! 为什么采用手动滚动而不是程序合成滚轮：
//! - 不同应用对 `WM_MOUSEWHEEL` / `SendInput` 的响应不一致（Chromium、UWP、Java 应用与
//!   自定义滚动容器各有偏好），合成输入容易漏滚动或一次滚动超过一个视口；
//! - 用户手动滚动时由屏幕采集到的像素本身就是最终渲染结果，不依赖目标窗口的消息循环。
//!
//! 拼接算法（参考成熟移动端长截图的「先判固定栏、再扫内容重叠、无重叠直连」思路）：
//! - 整行哈希会在滚动条滑块移动、固定侧栏/顶部导航、动图等场景失效；因此每行切块记录精确哈希
//!   与内容权重（0–4，见 `block_weight`），纯色/渐变/低对比块权重为 0，单线/极小装饰降权，
//!   文字/图标/密集内容权重高，精确匹配按权重占比且要求最低一致权重；
//! - 先探测固定顶/底栏（群名标题、浏览器标签/地址栏、输入框/dock）：逐行比较同位置剖面平均
//!   亮度差（白底稀疏文字页不会被大片背景稀释；整列静止的固定侧栏列先排除），再对半透明/
//!   悬浮栏用水平强边位置 Jaccard 兜底；单侧最多 30%、中间内容至少保留 30%，带内允许少量
//!   动态图标/时间行；灰度差已给出精确边界时不叠加 Jaccard 留白，避免误裁内容行；
//! - 位移求解顺序：精确块哈希 → 有符号偏差剖面位移估计 → 固定容差剖面兜底。位移估计在内容区
//!   逐行扫描所有候选（谷底窄，跳过任一行都可能错过），使用相对行中位亮度的有符号偏差并先扣除
//!   行级偏移以归一化亮度漂移/固定侧栏造成的背景基准变化，只比较有文字的采样列；每个候选保留
//!   误差最低的 50% 列（忽略固定侧栏、滚动条、宽动画列），对多个低分谷底 ±6 精化并按平均/中位
//!   惩罚排序，最后用 B 内容区顶部有纹理行的接缝误差中位数（≤16 或相对 ±2..4 邻域深坑 ≤0.6 倍）
//!   确认并 ±24 吸附到真实行；支持相邻旧行 1/2 混合以覆盖高 DPI 小数像素滚动；
//! - 画面仍在原位置（仅光标/局部动图变化）时判为未变化并推进上一帧签名，避免误报无重叠或误拼；
//! - 有位移时只追加新帧内容区底部 `shift` 行，固定底栏首次识别后从结果与后续追加中剔除、顶栏只
//!   保留一次；内容区确实没有重叠（滚动跨过一屏或页面整体切换）时按「首尾直连」把新帧内容区
//!   从顶栏下沿第一行有纹理处接到结果底部（跳过新帧顶/底固定栏），而不是直接失败；纯色/无纹理帧
//!   仍返回 `NoOverlap`，超过最大高度时保持原结果不变。

/// 单张长截图允许的最大像素高度（与贴图窗口 16384 上限兼容）。
pub const MAX_SCROLLSHOT_HEIGHT: u32 = 16000;
/// 单张长截图的像素缓冲上限，避免 4K/8K 宽选区高度过大导致内存暴涨。
pub const MAX_SCROLLSHOT_BYTES: usize = 128 * 1024 * 1024;

/// 每块的最小宽度（物理像素），块数上限避免极宽选区带来过多比较开销。
const MIN_BLOCK_PX: usize = 8;
const MAX_BLOCKS: usize = 24;
/// 块内亮度极差达到该值才可能含实际内容（文字/图标/边缘），排除纯色与平滑渐变。
const CONTENT_LUMA_RANGE: u8 = 12;
/// 与块内主导背景亮度相差达到该值才计为“墨迹”像素（文字/线条/图形）。
const INK_LUMA_DELTA: u8 = 16;
/// 相邻像素亮度差达到该值才视为锐利边缘；只有平滑渐变没有边缘的块权重为 0。
const EDGE_LUMA_DELTA: u8 = 12;
/// 行参与匹配/判稳所需的最低总权重：单根线（权重 1）或孤立小装饰不足以单独作为一行证据。
const MIN_ROW_WEIGHT: u32 = 3;
/// 容错剖面匹配只采样权重至少为该值的块，单根线等低参考块不参与。
const FUZZY_MIN_BLOCK_WEIGHT: u8 = 2;
/// 行匹配要求一致内容块的最低权重比例（60%）：可容忍滚动条 + 较宽的固定侧栏或小动画。
const ROW_MATCH_NUM: usize = 3;
const ROW_MATCH_DEN: usize = 5;
/// 横向亮度剖面采样数上限：亚像素滚动时相邻行混叠，精确哈希失效，用剖面容错匹配。
const MAX_PROFILE_SAMPLES: usize = 64;
/// 容错匹配：剖面亮度差容限、行内一致样本比例与整体匹配行比例。
const FUZZY_SAMPLE_TOL: u8 = 3;
const FUZZY_ROW_NUM: usize = 13;
const FUZZY_ROW_DEN: usize = 20;
const FUZZY_OVERALL_NUM: usize = 7;
const FUZZY_OVERALL_DEN: usize = 10;
/// 同位置匹配行达到该比例时视为画面未滚动（仅光标闪烁/局部动图/视频变化）。
/// 阈值取 40%：既能容忍占选区大半高度的通栏动图（未变化的内容行仍匹配），
/// 又低于正常页面固定页眉占选区高度的比例，避免滚动过程中被误判为静止。
const STATIC_MATCH_NUM: usize = 2;
const STATIC_MATCH_DEN: usize = 5;
/// 固定顶栏/底栏（如聊天窗口群名标题、浏览器标签/地址栏、滚动区外输入框）
/// 先于内容匹配单独探测：同行零位移灰度差小、或强边位置重合度高（半透明悬浮栏），
/// 单侧最多占选区高度 30%，中间内容区至少保留 30%。
const CHROME_MAX_SIDE_NUM: usize = 3;
const CHROME_MAX_SIDE_DEN: usize = 10;
const CHROME_MIN_CONTENT_NUM: usize = 3;
const CHROME_MIN_CONTENT_DEN: usize = 10;
/// 同行零位移平均亮度差低于该值视为固定行。
const CHROME_ROW_DIFF: f32 = 6.0;
/// 同位置判稳：只统计两侧任一有纹理（偏差 ≥4）的采样列，平均绝对差低于该值才视为同一行。
/// 不能对整行所有列求平均：暗色页面/稀疏文字页上文字只占少数列，滚动后不同文字行
/// 即使内容已变，整行平均差也会被大量纯背景列稀释到阈值以下，被误判成「未滚动」而提前触底。
const STATIC_ROW_DIFF: f32 = 8.0;
/// 整列同位置平均亮度差低于该值的列视为固定侧栏列，不参与固定横栏探测。
const CHROME_COL_ACTIVE_DIFF: f32 = 3.0;
/// 固定带内允许的连续非固定行数（容忍标题里的时间、转圈图标、闪烁光标等动态元素）。
const CHROME_GAP_ROWS: usize = 4;
/// 边缘 Jaccard：固定栏图标/文字的水平强边位置逐帧重合，用于半透明悬浮输入框/dock。
const CHROME_JAC_EDGE_THR: u8 = 25;
const CHROME_JAC_MIN: f32 = 0.40;
const CHROME_JAC_MIN_EDGES: usize = 4;
const CHROME_JAC_RUN: usize = 3;
const CHROME_JAC_GAP: usize = 1;
const CHROME_JAC_MARGIN_RATIO: f32 = 0.025;
const CHROME_JAC_ZONE_RATIO: f32 = 0.25;
/// 位移估计（只估滚动位移，不判内容语义）参数：参考长截图全区间扫描与接缝复核思路，
/// 在内容区所有候选中按行偏差代价找最优，再用接缝处有纹理行的中位数与峰锐度确认。
/// 采样列的偏差绝对值（相对该行中位亮度的有符号偏差）达到该值才参与比较。
const MOTION_INK_MIN: u8 = 4;
const MOTION_COL_KEEP_NUM: usize = 1;
const MOTION_COL_KEEP_DEN: usize = 2;
/// 候选谷底去重间隔（两个粗扫谷底相距不超过该值时合并，保留误差更低者）。
const MOTION_SCAN_STEP: usize = 4;
const MOTION_SCAN_REFINE_RADIUS: usize = 6;
const MOTION_SCAN_MAX_CANDIDATES: usize = 8;
/// 扫描分数上限（平均偏差差）与行纹理有效比例下限。
const MOTION_SCAN_ACCEPT: f32 = 40.0;
const MOTION_MIN_OVERLAP_ROWS: usize = 8;
const MOTION_MIN_OVERLAP_RATIO_NUM: usize = 6;
const MOTION_MIN_OVERLAP_RATIO_DEN: usize = 100;
/// 接缝复核：取 B 内容区顶部最多 100 行有纹理行，逐行误差中位数。
/// 中位数 ≤16 直接采信；亚像素滚动可到 17~21，只要相对 ±2..4 邻域是深坑（≤0.6 倍）也采信。
const SEAM_BAND_ROWS: usize = 100;
const SEAM_MIN_ROWS: usize = 4;
const SEAM_SNAP_GATE: f32 = 16.0;
const SEAM_SHARP_RATIO: f32 = 0.6;
const MOTION_RANK_MEAN_WEIGHT: f32 = 0.6;

/// 根据宽度计算当前选区可拼接的最大高度（至少保留一帧高度）。
pub fn max_scrollshot_height(width: u32, frame_height: u32) -> u32 {
    let row_bytes = (width.max(1) as usize).saturating_mul(4);
    let by_memory = (MAX_SCROLLSHOT_BYTES / row_bytes).min(u32::MAX as usize) as u32;
    by_memory
        .min(MAX_SCROLLSHOT_HEIGHT)
        .max(frame_height.min(MAX_SCROLLSHOT_HEIGHT))
}

/// 一次追加帧尝试的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollAppend {
    /// 与上一帧完全相同，没有新内容。
    Unchanged,
    /// 匹配到纵向位移并追加了新行。
    Appended { shift: u32, total_height: u32 },
    /// 两帧内容没有真正重叠（滚动跨过一屏或内容整体切换）：按参考长截图的
    /// 「首尾直连」策略，把新帧内容区从顶部接到已有结果底部（跳过新帧头/底固定栏），
    /// 而不是拒绝拼接导致长截图完全失效。
    DirectConcat { total_height: u32 },
    /// 两帧之间没有可用的内容证据（如纯色帧）或尺寸无效。
    NoOverlap,
    /// 已达最大高度限制，结果保持不变。
    HeightLimit,
    /// 帧尺寸/字节长度不匹配。
    InvalidFrame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BlockSig {
    /// 块内原始 BGRA 字节的精确哈希。
    hash: u64,
    /// 内容参考权重：0 纯色/平滑渐变/低对比，1 单线/极小墨迹，2 小装饰，3 稀疏文字，4 密集内容。
    weight: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FrameSig {
    blocks: usize,
    profile_samples: usize,
    rows: Vec<BlockSig>,
    /// 每行的横向亮度剖面（每行 `profile_samples` 个采样），用于亚像素滚动容错匹配。
    profile: Vec<u8>,
    /// 每行亮度剖面相对该行中位亮度的有符号偏差：纯背景/留白列为 0，
    /// 位移估计只比较有内容的采样列，既不会被大片白色背景稀释，也保留亮/暗极性避免
    /// 不同文本行仅因凸起幅度相近就被误判匹配。
    deviation: Vec<i16>,
}

impl FrameSig {
    fn row(&self, y: usize) -> &[BlockSig] {
        let start = y * self.blocks;
        &self.rows[start..start + self.blocks]
    }

    fn profile_row(&self, y: usize) -> &[u8] {
        let start = y * self.profile_samples;
        &self.profile[start..start + self.profile_samples]
    }

    fn deviation_row(&self, y: usize) -> &[i16] {
        let start = y * self.profile_samples;
        &self.deviation[start..start + self.profile_samples]
    }

    fn row_has_content(row: &[BlockSig]) -> bool {
        // 纯线/孤立小点不能单独构成一行内容证据；至少需要一个非低权重块且总权重达标。
        row.iter().any(|b| b.weight >= FUZZY_MIN_BLOCK_WEIGHT)
            && row.iter().map(|b| b.weight as u32).sum::<u32>() >= MIN_ROW_WEIGHT
    }
}

/// 根据块内主导背景、墨迹像素覆盖率与边缘存在性计算内容权重（0–4）。
/// 纯色/平滑渐变（无锐利边缘）或低对比块权重为 0；单线/极小点（≤2 个墨迹像素或 <5%）
/// 权重 1；小装饰（5–15%）权重 2；稀疏文字/图形（15–30%）权重 3；密集内容（≥30%）权重 4。
fn block_weight(
    luma_row: &[u8],
    x0: usize,
    x1: usize,
    luma_range: u8,
    histogram: &[u32; 32],
) -> u8 {
    let width = x1.saturating_sub(x0);
    if width == 0 || luma_range < CONTENT_LUMA_RANGE {
        return 0;
    }
    let bg_bin = histogram
        .iter()
        .enumerate()
        .max_by_key(|&(bin, &count)| (count, std::cmp::Reverse(bin)))
        .map(|(bin, _)| bin)
        .unwrap_or(0);
    let bg_luma = (bg_bin * 8 + 4).min(255) as u8;
    let mut ink_pixels = 0usize;
    let mut edges = 0usize;
    let mut prev = luma_row[x0];
    for &v in &luma_row[x0..x1] {
        if v.abs_diff(bg_luma) >= INK_LUMA_DELTA {
            ink_pixels += 1;
        }
        if v.abs_diff(prev) >= EDGE_LUMA_DELTA {
            edges += 1;
        }
        prev = v;
    }
    if edges == 0 {
        // 只有缓慢亮度变化、没有锐利边缘的块（平滑渐变/虚化背景）参考价值低，不参与匹配。
        return 0;
    }
    let pct = ink_pixels * 100 / width;
    let mut weight = if pct < 5 {
        1
    } else if pct < 15 {
        2
    } else if pct < 30 {
        3
    } else {
        4
    };
    // 绝对墨迹只有 1 个像素（单根细线）或 2 个像素时，无论块多窄都不应获得高权重。
    if ink_pixels <= 1 {
        weight = 1;
    } else if ink_pixels <= 2 {
        weight = weight.min(2);
    }
    weight
}

fn block_layout(width: usize) -> Vec<(usize, usize)> {
    let blocks = (width / MIN_BLOCK_PX).clamp(1, MAX_BLOCKS);
    // 均分宽度并保证每块至少 1 像素；宽度不足 MIN_BLOCK_PX 时仍按 1 块处理。
    let blocks = blocks.min(width.max(1));
    (0..blocks)
        .map(|b| (b * width / blocks, (b + 1) * width / blocks))
        .collect()
}

fn frame_signatures(frame: &[u8], width: usize, height: usize) -> FrameSig {
    let layout = block_layout(width);
    let profile_samples = width.clamp(1, MAX_PROFILE_SAMPLES);
    let row_bytes = width * 4;
    let mut rows = Vec::with_capacity(layout.len() * height);
    let mut profile = Vec::with_capacity(profile_samples * height);
    let mut deviation = Vec::with_capacity(profile_samples * height);
    let mut luma_row = vec![0u8; width];
    for y in 0..height {
        let row = &frame[y * row_bytes..(y + 1) * row_bytes];
        for &(x0, x1) in &layout {
            let mut hash = 0xcbf29ce484222325u64;
            let mut min_luma = 255u8;
            let mut max_luma = 0u8;
            let mut histogram = [0u32; 32];
            for (offset_x, luma_slot) in luma_row[x0..x1].iter_mut().enumerate() {
                let x = x0 + offset_x;
                let off = x * 4;
                let b = row[off] as u32;
                let g = row[off + 1] as u32;
                let r = row[off + 2] as u32;
                let v = u32::from_ne_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]]);
                hash ^= v as u64;
                hash = hash.wrapping_mul(0x100000001b3);
                let luma = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
                *luma_slot = luma;
                histogram[(luma >> 3) as usize] += 1;
                min_luma = min_luma.min(luma);
                max_luma = max_luma.max(luma);
            }
            rows.push(BlockSig {
                hash,
                weight: block_weight(
                    &luma_row,
                    x0,
                    x1,
                    max_luma.saturating_sub(min_luma),
                    &histogram,
                ),
            });
        }
        for s in 0..profile_samples {
            let x0 = s * width / profile_samples;
            let x1 = ((s + 1) * width / profile_samples).max(x0 + 1).min(width);
            let sum: u32 = luma_row[x0..x1].iter().map(|&v| v as u32).sum();
            profile.push((sum / (x1 - x0).max(1) as u32).min(255) as u8);
        }
        let row_start = profile.len() - profile_samples;
        let mut sorted = [0u8; MAX_PROFILE_SAMPLES];
        sorted[..profile_samples].copy_from_slice(&profile[row_start..]);
        sorted[..profile_samples].sort_unstable();
        let bg = sorted[profile_samples / 2];
        for &v in &profile[row_start..] {
            deviation.push(v as i16 - bg as i16);
        }
    }
    FrameSig {
        blocks: layout.len(),
        profile_samples,
        rows,
        profile,
        deviation,
    }
}

/// 两行在相同位置是否可视为同一行：按内容权重统计一致比例。
/// 纯背景权重 0 不参与；有内容块权重大者决定比较权重，单线/小装饰权重低，
/// 即使全部匹配也无法单独支撑一行匹配（要求一致总权重 ≥ MIN_ROW_WEIGHT）。
fn exact_row_matches(old_row: &[BlockSig], new_row: &[BlockSig]) -> bool {
    let mut compared_weight = 0u32;
    let mut matched_weight = 0u32;
    for (a, b) in old_row.iter().zip(new_row.iter()) {
        let aw = a.weight as u32;
        let bw = b.weight as u32;
        if aw == 0 && bw == 0 {
            continue;
        }
        let weight = aw.max(bw);
        compared_weight += weight;
        if aw > 0 && bw > 0 && a.hash == b.hash {
            matched_weight += weight;
        }
    }
    compared_weight > 0
        && matched_weight >= MIN_ROW_WEIGHT
        && matched_weight * ROW_MATCH_DEN as u32 >= compared_weight * ROW_MATCH_NUM as u32
}

/// 计算单帧的分块签名与横向亮度剖面；帧尺寸/字节长度无效时返回 None。
pub(crate) fn analyze_frame(frame: &[u8], width: usize, height: usize) -> Option<FrameSig> {
    let expected = width.checked_mul(height)?.checked_mul(4)?;
    if width == 0 || height == 0 || frame.len() != expected {
        return None;
    }
    Some(frame_signatures(frame, width, height))
}

/// 两帧在同一位置仍有足够多行一致时返回 true：仅局部动图/视频/光标在变化，页面并未滚动。
/// 顶/底固定栏在滚动时也保持同位置一致，因此若整帧比例只靠边界固定栏凑够，
/// 还需要用去除固定栏后的中部一致性或是否存在有效滚动位移来区分「真滚动」与「静止动图」。
pub(crate) fn frames_mostly_same(old: &FrameSig, new: &FrameSig) -> bool {
    if old.blocks != new.blocks || old.rows.len() != new.rows.len() {
        return false;
    }
    let height = old.rows.len() / old.blocks.max(1);
    if height == 0 {
        return false;
    }
    let (matched, informative) = count_same_position_matches(old, new, height, 0, height);
    if informative == 0 {
        return true;
    }
    if !(matched >= 3 && matched * STATIC_MATCH_DEN >= informative * STATIC_MATCH_NUM) {
        return false;
    }
    let (top, bottom) = detect_fixed_chrome(old, new, height);
    if top == 0 && bottom == 0 {
        return true;
    }
    let (mid_matched, mid_informative) =
        count_same_position_matches(old, new, height, top, height - bottom);
    if mid_informative == 0
        || (mid_matched >= 3
            && mid_matched * STATIC_MATCH_DEN >= mid_informative * STATIC_MATCH_NUM)
    {
        return true;
    }
    // 中部匹配不足但边界同位置一致：若能找到有效滚动位移，说明是含固定顶/底栏的真实滚动。
    find_scroll_shift(old, new, height, None).is_none()
}

fn tie_break_prefers_shift(shift: usize, best_shift: usize, hint: Option<u32>) -> bool {
    if let Some(hint) = hint {
        let h = hint as usize;
        let candidate_dist = shift.abs_diff(h);
        let best_dist = best_shift.abs_diff(h);
        if candidate_dist != best_dist {
            return candidate_dist < best_dist;
        }
    }
    shift < best_shift
}

fn count_same_position_matches(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    start_y: usize,
    end_y: usize,
) -> (usize, usize) {
    let samples = old.profile_samples.min(new.profile_samples);
    if samples == 0 {
        return (0, 0);
    }
    let mut informative = 0usize;
    let mut matched = 0usize;
    for y in start_y..end_y.min(height) {
        let o = old.deviation_row(y);
        let n = new.deviation_row(y);
        let ink = i16::from(MOTION_INK_MIN);
        // 只比较有纹理的采样列并对其求平均：暗色/白底稀疏页面中大片纯背景列不参与，
        // 避免不同文字行因背景留白被算成平均差很小而误判为同一行。
        let mut sum = 0u32;
        let mut cnt = 0usize;
        for s in 0..samples {
            if o[s].abs() < ink && n[s].abs() < ink {
                continue;
            }
            sum += o[s].abs_diff(n[s]) as u32;
            cnt += 1;
        }
        if cnt == 0 {
            continue;
        }
        informative += 1;
        // 固定侧栏列两帧同为 0 差，有纹理的内容列变化会抬高均值，不会被固定侧栏支配。
        if (sum as f32 / cnt as f32) < STATIC_ROW_DIFF {
            matched += 1;
        }
    }
    (matched, informative)
}

/// 固定侧栏/列在整帧同位置保持不变；用整列平均差识别出「确实随滚动变化的列」，
/// 顶/底固定栏只在变化列上判灰度差，避免宽固定侧栏把滚动行的变化摊薄到阈值以下。
fn active_profile_columns(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    samples: usize,
) -> [bool; MAX_PROFILE_SAMPLES] {
    let mut active = [true; MAX_PROFILE_SAMPLES];
    if height == 0 || samples == 0 {
        return active;
    }
    let mut active_count = 0usize;
    for (s, slot) in active.iter_mut().enumerate().take(samples) {
        let mut sum = 0u32;
        for y in 0..height {
            sum += old.profile_row(y)[s].abs_diff(new.profile_row(y)[s]) as u32;
        }
        let mean = sum as f32 / height as f32;
        *slot = mean >= CHROME_COL_ACTIVE_DIFF;
        if *slot {
            active_count += 1;
        }
    }
    if active_count >= 2 {
        active
    } else {
        [true; MAX_PROFILE_SAMPLES]
    }
}

fn chrome_row_fixed(
    old: &FrameSig,
    new: &FrameSig,
    y: usize,
    samples: usize,
    active: &[bool; MAX_PROFILE_SAMPLES],
) -> bool {
    let o = old.profile_row(y);
    let n = new.profile_row(y);
    let mut sum = 0u32;
    let mut cnt = 0usize;
    for s in 0..samples {
        if !active[s] {
            continue;
        }
        sum += o[s].abs_diff(n[s]) as u32;
        cnt += 1;
    }
    if cnt == 0 {
        return false;
    }
    let mean = sum as f32 / cnt as f32;
    // 与参考 detectChrome 一致只看平均灰度差；不能用「接近列比例」否则
    // 白底稀疏文字页上大片背景列会让滚动内容行被误判成固定栏。
    mean < CHROME_ROW_DIFF
}

/// 边缘 Jaccard：同一行两侧同时存在强水平边（亮度剖面相邻差 > 阈值）的位置占比。
/// 半透明悬浮输入框/dock 的背景随内容滚动，但图标与文字的横向边缘位置固定，
/// 逐像素灰度差测不到，Jaccard 仍可识别。
fn chrome_edge_jaccard(old: &FrameSig, new: &FrameSig, y: usize, samples: usize) -> f32 {
    if samples < 2 {
        return 0.0;
    }
    let o = old.profile_row(y);
    let n = new.profile_row(y);
    let mut both = 0usize;
    let mut any = 0usize;
    for s in 0..samples - 1 {
        let ea = o[s].abs_diff(o[s + 1]) > CHROME_JAC_EDGE_THR;
        let eb = n[s].abs_diff(n[s + 1]) > CHROME_JAC_EDGE_THR;
        if ea && eb {
            both += 1;
        }
        if ea || eb {
            any += 1;
        }
    }
    if any < CHROME_JAC_MIN_EDGES {
        0.0
    } else {
        both as f32 / any as f32
    }
}

fn walk_fixed_chrome_band(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    samples: usize,
    max_side: usize,
    from_bottom: bool,
    active: &[bool; MAX_PROFILE_SAMPLES],
) -> usize {
    let mut last = 0usize;
    let mut miss = 0usize;
    let mut fixed_count = 0usize;
    let mut textured_fixed = 0usize;
    let ink_min = i16::from(MOTION_INK_MIN);
    let has_ink = |sig: &FrameSig, y: usize| {
        sig.deviation_row(y)[..samples]
            .iter()
            .any(|&v| v.abs() >= ink_min)
    };
    for i in 0..max_side {
        let y = if from_bottom { height - 1 - i } else { i };
        if chrome_row_fixed(old, new, y, samples, active) {
            last = i + 1;
            miss = 0;
            fixed_count += 1;
            // 纯背景/空白行在滚动前后同位置差也是 0，不能单独作为固定栏证据：
            // 暗色稀疏页面底部可能有十几行空白行，若把它们当固定底栏会误裁正常内容。
            if has_ink(old, y) || has_ink(new, y) {
                textured_fixed += 1;
            }
        } else {
            miss += 1;
            if miss > CHROME_GAP_ROWS {
                break;
            }
        }
    }
    // 边缘附近偶发的空白/留白同色行不能单独撑起一条固定带：
    // 带内至少一半行要真正同位置一致（动态图标/时间等零星行仍被容忍），
    // 且至少 2 行固定行含有文字/图标/边缘纹理，避免把大片空白背景判成底栏。
    if last == 0 || fixed_count * 2 < last || textured_fixed < 2 {
        0
    } else {
        last
    }
}

/// 边缘 Jaccard 固定带：允许段内 1 行断点，取最靠近内容一侧的一段（顶部取最靠下、
/// 底部取最靠上）并加上圆角/阴影留白；返回距边缘的行数。
fn chrome_jaccard_band(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    samples: usize,
    zone: usize,
    max_side: usize,
    from_bottom: bool,
) -> usize {
    if zone == 0 {
        return 0;
    }
    let mut vals = Vec::with_capacity(zone);
    for i in 0..zone {
        let y = if from_bottom { height - 1 - i } else { i };
        vals.push(chrome_edge_jaccard(old, new, y, samples));
    }
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    let mut miss = 0usize;
    for (i, &v) in vals.iter().enumerate() {
        if v >= CHROME_JAC_MIN {
            if start.is_none() {
                start = Some(i);
            }
            miss = 0;
        } else if let Some(st) = start {
            miss += 1;
            if miss > CHROME_JAC_GAP {
                let end = i - miss;
                if end + 1 - st >= CHROME_JAC_RUN {
                    runs.push((st, end));
                }
                start = None;
                miss = 0;
            }
        }
    }
    if let Some(st) = start {
        if zone - st >= CHROME_JAC_RUN {
            runs.push((st, zone - 1));
        }
    }
    let Some(&(_, end)) = runs.last() else {
        return 0;
    };
    let margin = (height as f32 * CHROME_JAC_MARGIN_RATIO).round() as usize;
    (end + 1 + margin).min(max_side)
}

/// 先于内容匹配探测固定顶栏/底栏（群名标题、浏览器标签/地址栏、输入框/dock 等）：
/// 同时使用同行零位移亮度差（容忍标题里的动态图标/光标）与水平强边 Jaccard
/// （识别半透明悬浮栏）。单侧上限 30% 选区高度；若探测后中间内容区不足 30%，
/// 说明是静态整帧或不可信探测，返回 (0, 0)。
fn detect_fixed_chrome(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
) -> (usize, usize) {
    if old.blocks != new.blocks
        || old.rows.len() != new.rows.len()
        || old.profile_samples != new.profile_samples
        || old.rows.len() / old.blocks.max(1) != height
        || height == 0
    {
        return (0, 0);
    }
    let samples = old.profile_samples.min(new.profile_samples);
    if samples < 2 || height < 16 {
        return (0, 0);
    }
    let max_side = (height * CHROME_MAX_SIDE_NUM / CHROME_MAX_SIDE_DEN)
        .min(height.saturating_sub(2));
    if max_side == 0 {
        return (0, 0);
    }
    let active = active_profile_columns(old, new, height, samples);
    let top_row = walk_fixed_chrome_band(old, new, height, samples, max_side, false, &active);
    let bottom_row = walk_fixed_chrome_band(old, new, height, samples, max_side, true, &active);
    // 边缘 Jaccard 只在宽度足够、且中部内容行边缘位置确实随滚动变化时启用：
    // 固定侧栏/列会在中部行也保持高边缘重合，此时不能把上下边界判成固定横栏。
    let mut top_jac = 0usize;
    let mut bottom_jac = 0usize;
    if samples >= 32 {
        let mut mid_sum = 0.0f32;
        let mut mid_cnt = 0usize;
        for frac in [35usize, 45, 50, 55, 65] {
            let y = (height * frac / 100).min(height - 1);
            mid_sum += chrome_edge_jaccard(old, new, y, samples);
            mid_cnt += 1;
        }
        let mid_jac = mid_sum / mid_cnt.max(1) as f32;
        if mid_jac < CHROME_JAC_MIN * 0.75 {
            let zone =
                ((height as f32 * CHROME_JAC_ZONE_RATIO).round() as usize).clamp(1, max_side);
            top_jac = chrome_jaccard_band(old, new, height, samples, zone, max_side, false);
            bottom_jac = chrome_jaccard_band(old, new, height, samples, zone, max_side, true);
        }
    }
    // 零位移灰度差已逐行给出精确边界时直接采用，不再叠加 Jaccard 的圆角/阴影留白，
    // 避免把紧邻固定栏的正常内容行误裁掉；Jaccard 只在灰度差测不到半透明悬浮栏时兜底。
    let top = if top_row > 0 { top_row } else { top_jac }.min(max_side);
    let bottom = if bottom_row > 0 { bottom_row } else { bottom_jac }.min(max_side);
    let min_content = height * CHROME_MIN_CONTENT_NUM / CHROME_MIN_CONTENT_DEN;
    if top + bottom + min_content > height {
        return (0, 0);
    }
    (top, bottom)
}

/// 精确匹配：旧帧 `y + shift` 行与新帧 `y` 行逐块哈希比较，跳过不随滚动的顶/底固定栏。
fn find_scroll_shift_exact(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    hint: Option<u32>,
) -> Option<u32> {
    if old.blocks != new.blocks {
        return None;
    }
    let (fixed_top, fixed_bottom) = detect_fixed_chrome(old, new, height);
    let content_bottom = height.saturating_sub(fixed_bottom);
    let scrollable = content_bottom.saturating_sub(fixed_top);
    if scrollable == 0 {
        return None;
    }
    let min_overlap = (scrollable / 12).max(12).min(scrollable);
    let mut best: Option<(usize, usize)> = None;
    for shift in 1..scrollable {
        let overlap_content = scrollable - shift;
        if overlap_content < min_overlap {
            break;
        }
        let mut informative = 0usize;
        let mut matched = 0usize;
        for y in fixed_top..(content_bottom - shift) {
            let o = old.row(y + shift);
            let n = new.row(y);
            if !FrameSig::row_has_content(o) && !FrameSig::row_has_content(n) {
                continue;
            }
            informative += 1;
            if exact_row_matches(o, n) {
                matched += 1;
            }
        }
        if informative == 0 {
            continue;
        }
        // 至少匹配 3 行且覆盖重叠区内一半以上的有内容行，固定侧栏/页脚与动画仍在容忍内。
        if matched < 3 || matched * 2 < informative {
            continue;
        }
        let better = match best {
            None => true,
            Some((best_shift, best_matched)) => {
                matched > best_matched
                    || (matched == best_matched
                        && tie_break_prefers_shift(shift, best_shift, hint))
            }
        };
        if better {
            best = Some((shift, matched));
        }
    }
    best.map(|(shift, _)| shift as u32)
}

/// 容错匹配：横向亮度剖面与相邻两行 1/2 混合比较，覆盖高 DPI 小数像素滚动。
fn find_scroll_shift_fuzzy(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    hint: Option<u32>,
) -> Option<u32> {
    let samples = old.profile_samples.min(new.profile_samples);
    if old.blocks == 0
        || samples == 0
        || old.blocks != new.blocks
        || old.rows.len() != new.rows.len()
        || old.profile_samples != new.profile_samples
    {
        return None;
    }
    let (fixed_top, fixed_bottom) = detect_fixed_chrome(old, new, height);
    let content_bottom = height.saturating_sub(fixed_bottom);
    let scrollable = content_bottom.saturating_sub(fixed_top);
    if scrollable == 0 {
        return None;
    }
    let min_overlap = (scrollable / 12).max(12).min(scrollable);
    let all_indices: Vec<usize> = (0..samples).collect();
    // (shift, matched_rows, error_sum)
    let mut best: Option<(usize, usize, usize)> = None;
    for shift in 1..scrollable {
        let overlap_content = scrollable - shift;
        if overlap_content < min_overlap {
            break;
        }
        let mut informative = 0usize;
        let mut matched = 0usize;
        let mut error = 0usize;
        for y in fixed_top..(content_bottom - shift) {
            let o1 = old.deviation_row(y + shift);
            let o2 = (y + shift + 1 < content_bottom).then(|| old.deviation_row(y + shift + 1));
            let n = new.deviation_row(y);
            let (off_s, off_b) = motion_row_offsets(o1, o2, n, &all_indices);
            let mut compared = 0usize;
            let mut good = 0usize;
            for s in 0..samples {
                // 只比较有偏差（文字/图标/边缘）的列，纯背景列不帮助错误位移蒙混过关。
                if let Some(d) = motion_sample_distance(o1, o2, n, s, off_s, off_b) {
                    compared += 1;
                    if d <= FUZZY_SAMPLE_TOL {
                        good += 1;
                    }
                    error = error.saturating_add(d as usize);
                }
            }
            if compared == 0 {
                continue;
            }
            informative += 1;
            if good * FUZZY_ROW_DEN >= compared * FUZZY_ROW_NUM {
                matched += 1;
            }
        }
        if informative == 0 {
            continue;
        }
        if matched < 3 || matched * FUZZY_OVERALL_DEN < informative * FUZZY_OVERALL_NUM {
            continue;
        }
        let better = match best {
            None => true,
            Some((best_shift, best_matched, best_error)) => {
                matched > best_matched
                    || (matched == best_matched && error < best_error)
                    || (matched == best_matched
                        && error == best_error
                        && tie_break_prefers_shift(shift, best_shift, hint))
            }
        };
        if better {
            best = Some((shift, matched, error));
        }
    }
    best.map(|(shift, _, _)| shift as u32)
}

/// 每行旧/新剖面的整体偏移：有符号偏差以行中位亮度为基准，固定侧栏/动画列改变各行中位数时，
/// 正确位移下所有内容列仍共享同一个常数偏移；先减去采样列差值中位数再逐列比较，
/// 可抵消该偏移与整体亮度漂移，只留下固定侧栏/动画列的随机残差供列裁剪丢弃。
fn motion_row_offsets(
    o1_dev: &[i16],
    o2_dev: Option<&[i16]>,
    n_dev: &[i16],
    sample_indices: &[usize],
) -> (i16, Option<i16>) {
    let mut single = [0i16; MAX_PROFILE_SAMPLES];
    let mut blend = [0i16; MAX_PROFILE_SAMPLES];
    let mut len = 0usize;
    for &s in sample_indices.iter().take(MAX_PROFILE_SAMPLES) {
        single[len] = o1_dev[s].saturating_sub(n_dev[s]);
        if let Some(p) = o2_dev {
            let b = (o1_dev[s] as i32 + p[s] as i32) / 2;
            blend[len] = (b - n_dev[s] as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        }
        len += 1;
    }
    if len == 0 {
        return (0, None);
    }
    single[..len].sort_unstable();
    let off_single = single[len / 2];
    let off_blend = o2_dev.map(|_| {
        blend[..len].sort_unstable();
        blend[len / 2]
    });
    (off_single, off_blend)
}

/// 单个剖面采样点的有符号偏差行差：只比较至少一侧偏差绝对值 ≥ `MOTION_INK_MIN` 的采样列，
/// 纯背景/留白列不参与，避免大片白色背景把错误位移的平均误差稀释；保留符号可区分
/// 亮背景上的暗文字与暗背景上的亮文字；行级偏移由 `motion_row_offsets` 先扣除；
/// 同时允许与相邻旧行 1/2 混合比较，覆盖高 DPI 小数像素滚动。
fn motion_sample_distance(
    o1_dev: &[i16],
    o2_dev: Option<&[i16]>,
    n_dev: &[i16],
    s: usize,
    off_single: i16,
    off_blend: Option<i16>,
) -> Option<u8> {
    let max_abs = o1_dev[s]
        .abs()
        .max(n_dev[s].abs())
        .max(o2_dev.map_or(0, |p| p[s].abs()));
    if max_abs < MOTION_INK_MIN as i16 {
        return None;
    }
    let d_single = (o1_dev[s] as i32 - n_dev[s] as i32 - off_single as i32).abs();
    let d_blend = match (o2_dev, off_blend) {
        (Some(p), Some(ob)) => {
            let blend = (o1_dev[s] as i32 + p[s] as i32) / 2;
            (blend - n_dev[s] as i32 - ob as i32).abs()
        }
        _ => i32::MAX,
    };
    Some(d_single.min(d_blend).min(255) as u8)
}

/// 统计候选位移下各采样列的平均行差，保留误差最低的 50% 列后给出整体代价。
/// 保留最低列可直接忽略固定侧栏、滚动条或局部动画列；被丢弃列不参与后续判定。
#[allow(clippy::too_many_arguments)]
fn motion_analyze_columns(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    shift: usize,
    fixed_top: usize,
    content_bottom: usize,
    sample_indices: &[usize],
    row_stride: usize,
) -> Option<([bool; MAX_PROFILE_SAMPLES], f32)> {
    let row_end = content_bottom.checked_sub(shift)?;
    if row_end <= fixed_top || row_end > height {
        return None;
    }
    let col_count = sample_indices.len().min(MAX_PROFILE_SAMPLES);
    let mut col_err = [0.0f32; MAX_PROFILE_SAMPLES];
    let mut col_cnt = [0u32; MAX_PROFILE_SAMPLES];
    let stride = row_stride.max(1);
    let mut y = fixed_top;
    while y < row_end {
        let o1_idx = y + shift;
        let o1_ink = old.deviation_row(o1_idx);
        let n_ink = new.deviation_row(y);
        let has_o2 = o1_idx + 1 < content_bottom;
        let o2_ink = has_o2.then(|| old.deviation_row(o1_idx + 1));
        let (off_s, off_b) = motion_row_offsets(o1_ink, o2_ink, n_ink, sample_indices);
        let mut row_informative = false;
        for m in 0..col_count {
            let s = sample_indices[m];
            if let Some(d) = motion_sample_distance(o1_ink, o2_ink, n_ink, s, off_s, off_b) {
                col_err[m] += d as f32;
                col_cnt[m] += 1;
                row_informative = true;
            }
        }
        // 粗扫描隔行采样；遇到整行无内容（留白/背景）时只前进 1 行，避免隔行恰好全落在空白行。
        y += if row_informative { stride } else { 1 };
    }
    let mut active = [0usize; MAX_PROFILE_SAMPLES];
    let mut active_len = 0usize;
    for (m, &cnt) in col_cnt.iter().enumerate().take(col_count) {
        if cnt > 0 {
            active[active_len] = m;
            active_len += 1;
        }
    }
    if active_len == 0 {
        return None;
    }
    let active_slice = &mut active[..active_len];
    active_slice.sort_by(|&a, &b| {
        let ma = col_err[a] / col_cnt[a] as f32;
        let mb = col_err[b] / col_cnt[b] as f32;
        ma.total_cmp(&mb)
    });
    let keep = (active_len * MOTION_COL_KEEP_NUM).div_ceil(MOTION_COL_KEEP_DEN);
    let keep = keep.max(1).min(active_len);
    let mut kept = [false; MAX_PROFILE_SAMPLES];
    let mut sum = 0.0f32;
    for &m in &active_slice[..keep] {
        kept[m] = true;
        sum += col_err[m] / col_cnt[m] as f32;
    }
    Some((kept, sum / keep as f32))
}

#[derive(Clone, Copy)]
struct MotionMetrics {
    mean: f32,
    median: f32,
    informative: usize,
}

impl MotionMetrics {
    fn rank(&self) -> f32 {
        self.mean * MOTION_RANK_MEAN_WEIGHT + self.median * (1.0 - MOTION_RANK_MEAN_WEIGHT)
    }
}

fn f32_median(vals: &mut [f32]) -> Option<f32> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    Some(vals[vals.len() / 2])
}

/// 对指定位移做全行复核：使用列统计选出的有效列计算每行行差，给出平均/中位行差，
/// 并返回有效列掩码供接缝复核复用。中位数对视频/轮播/动画等少数行变化更稳健。
#[allow(clippy::too_many_arguments)]
fn motion_refined_metrics(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    shift: usize,
    fixed_top: usize,
    content_bottom: usize,
    sample_indices: &[usize],
) -> Option<(MotionMetrics, [bool; MAX_PROFILE_SAMPLES])> {
    let (kept, _) = motion_analyze_columns(
        old,
        new,
        height,
        shift,
        fixed_top,
        content_bottom,
        sample_indices,
        1,
    )?;
    let row_end = content_bottom.checked_sub(shift)?;
    if row_end <= fixed_top {
        return None;
    }
    let col_count = sample_indices.len().min(MAX_PROFILE_SAMPLES);
    let mut row_vals: Vec<f32> = Vec::with_capacity(row_end - fixed_top);
    for y in fixed_top..row_end {
        let o1_idx = y + shift;
        let o1_dev = old.deviation_row(o1_idx);
        let n_dev = new.deviation_row(y);
        let has_o2 = o1_idx + 1 < content_bottom;
        let o2_dev = has_o2.then(|| old.deviation_row(o1_idx + 1));
        let (off_s, off_b) = motion_row_offsets(o1_dev, o2_dev, n_dev, sample_indices);
        let mut row_err = 0u32;
        let mut row_cnt = 0u32;
        for (m, &s) in sample_indices.iter().enumerate().take(col_count) {
            if !kept[m] {
                continue;
            }
            if let Some(d) = motion_sample_distance(o1_dev, o2_dev, n_dev, s, off_s, off_b) {
                row_err += d as u32;
                row_cnt += 1;
            }
        }
        if row_cnt == 0 {
            continue;
        }
        row_vals.push(row_err as f32 / row_cnt as f32);
    }
    let informative = row_vals.len();
    if informative == 0 {
        return None;
    }
    let mean = row_vals.iter().sum::<f32>() / informative as f32;
    let median = f32_median(&mut row_vals)?;
    Some((
        MotionMetrics {
            mean,
            median,
            informative,
        },
        kept,
    ))
}

/// 接缝复核：只看 B 内容区顶部最多 `SEAM_BAND_ROWS` 行有纹理行（与 A 的 `y+shift` 行对应），
/// 返回逐行平均误差的中位数与有效行数。大片留白/平坦行不参与，避免空白区制造完美假峰。
#[allow(clippy::too_many_arguments)]
fn motion_seam_median(
    old: &FrameSig,
    new: &FrameSig,
    shift: usize,
    fixed_top: usize,
    content_bottom: usize,
    sample_indices: &[usize],
    kept: &[bool; MAX_PROFILE_SAMPLES],
    max_rows: usize,
) -> Option<(f32, usize)> {
    let row_end = content_bottom.checked_sub(shift)?;
    if row_end <= fixed_top {
        return None;
    }
    let end = row_end.min(fixed_top.saturating_add(max_rows));
    let col_count = sample_indices.len().min(MAX_PROFILE_SAMPLES);
    let mut vals: Vec<f32> = Vec::with_capacity(end - fixed_top);
    for y in fixed_top..end {
        let o1_idx = y + shift;
        let o1_dev = old.deviation_row(o1_idx);
        let n_dev = new.deviation_row(y);
        let has_o2 = o1_idx + 1 < content_bottom;
        let o2_dev = has_o2.then(|| old.deviation_row(o1_idx + 1));
        let (off_s, off_b) = motion_row_offsets(o1_dev, o2_dev, n_dev, sample_indices);
        let mut row_err = 0u32;
        let mut row_cnt = 0u32;
        for (m, &s) in sample_indices.iter().enumerate().take(col_count) {
            if !kept[m] {
                continue;
            }
            if let Some(d) = motion_sample_distance(o1_dev, o2_dev, n_dev, s, off_s, off_b) {
                row_err += d as u32;
                row_cnt += 1;
            }
        }
        if row_cnt == 0 {
            continue;
        }
        vals.push(row_err as f32 / row_cnt as f32);
    }
    let n = vals.len();
    let med = f32_median(&mut vals)?;
    Some((med, n))
}

/// 只依据像素滚动位移（不做内容块哈希判重）的位移估计：
/// 1) 先用零位移/边缘 Jaccard 探测顶/底固定栏，得到内容区；
/// 2) 内容区所有候选位移按误差最低的列统计逐行扫描（度量谷底窄，不跨步），取多个低分谷底
///    并在 ±6 精化，以平均误差/中位数混合分排序，结合滚轮提示做轨迹择优；
/// 3) 在最优位移 ±24 内做接缝复核（B 内容区顶部有纹理行的中位数误差），
///    中位数 ≤16 或相对 ±2..4 邻域是深坑（≤0.6 倍）才确认；否则判定内容无重叠。
fn find_scroll_shift_motion(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    hint: Option<u32>,
) -> Option<u32> {
    let blocks = old.blocks.min(new.blocks);
    let samples = old.profile_samples.min(new.profile_samples);
    if blocks == 0
        || samples == 0
        || old.blocks != new.blocks
        || old.rows.len() != new.rows.len()
        || old.profile_samples != new.profile_samples
    {
        return None;
    }
    let (fixed_top, fixed_bottom) = detect_fixed_chrome(old, new, height);
    let content_bottom = height.saturating_sub(fixed_bottom);
    let scrollable = content_bottom.saturating_sub(fixed_top);
    if scrollable < 16 {
        return None;
    }
    let min_overlap = (scrollable * MOTION_MIN_OVERLAP_RATIO_NUM / MOTION_MIN_OVERLAP_RATIO_DEN)
        .max(MOTION_MIN_OVERLAP_ROWS)
        .min(scrollable);
    let max_shift = scrollable.checked_sub(min_overlap)?;
    if max_shift < 1 {
        return None;
    }
    let sample_step = samples.div_ceil(32).max(1);
    let sample_indices: Vec<usize> = (0..samples).step_by(sample_step).collect();
    let coarse_stride = if scrollable > 256 {
        4
    } else if scrollable > 64 {
        2
    } else {
        1
    };
    let mut coarse: Vec<(usize, f32)> = Vec::new();
    let mut shift = 1usize;
    while shift <= max_shift {
        if let Some((_, cost)) = motion_analyze_columns(
            old,
            new,
            height,
            shift,
            fixed_top,
            content_bottom,
            &sample_indices,
            coarse_stride,
        ) {
            coarse.push((shift, cost));
        }
        // 有符号偏差剖面在错开 1 行时误差就迅速升高，谷底很窄；
        // 粗扫必须逐行扫描，否则步长 4 会直接跨过真实位移，邻点也进不了候选。
        shift += 1;
    }
    if coarse.is_empty() {
        return None;
    }
    coarse.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut basins: Vec<usize> = Vec::new();
    for &(s, cost) in &coarse {
        if basins.len() >= MOTION_SCAN_MAX_CANDIDATES {
            break;
        }
        if cost > MOTION_SCAN_ACCEPT * 3.0 {
            continue;
        }
        if basins
            .iter()
            .any(|&b| b.abs_diff(s) <= MOTION_SCAN_STEP * 2)
        {
            continue;
        }
        basins.push(s);
    }
    if let Some(h) = hint.map(|v| v as usize) {
        if h >= 1
            && h <= max_shift
            && !basins
                .iter()
                .any(|&b| b.abs_diff(h) <= MOTION_SCAN_STEP * 2)
        {
            if let Some((_, cost)) = motion_analyze_columns(
                old,
                new,
                height,
                h,
                fixed_top,
                content_bottom,
                &sample_indices,
                coarse_stride,
            ) {
                if cost.is_finite() {
                    if basins.len() >= MOTION_SCAN_MAX_CANDIDATES {
                        basins.pop();
                    }
                    basins.push(h);
                }
            }
        }
    }
    if basins.is_empty() {
        return None;
    }
    struct Candidate {
        shift: usize,
        metrics: MotionMetrics,
        kept: [bool; MAX_PROFILE_SAMPLES],
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    for &center in &basins {
        let lo = center.saturating_sub(MOTION_SCAN_REFINE_RADIUS).max(1);
        let hi = (center + MOTION_SCAN_REFINE_RADIUS).min(max_shift);
        for s in lo..=hi {
            if candidates.iter().any(|c| c.shift == s) {
                continue;
            }
            if let Some((metrics, kept)) = motion_refined_metrics(
                old,
                new,
                height,
                s,
                fixed_top,
                content_bottom,
                &sample_indices,
            ) {
                candidates.push(Candidate {
                    shift: s,
                    metrics,
                    kept,
                });
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| a.metrics.rank().total_cmp(&b.metrics.rank()));
    let best_rank = candidates[0].metrics.rank();
    let mut best_idx = 0usize;
    if let Some(h) = hint.map(|v| v as usize) {
        let radius = (scrollable / 4).max(32);
        if let Some(idx) = candidates.iter().position(|c| {
            c.shift.abs_diff(h) <= radius && c.metrics.rank() - best_rank < 4.0
        }) {
            best_idx = idx;
        }
    }
    let raw_shift = candidates[best_idx].shift;
    let kept = candidates[best_idx].kept;
    let best_metrics = candidates[best_idx].metrics;
    if best_metrics.mean > MOTION_SCAN_ACCEPT && best_metrics.median > SEAM_SNAP_GATE {
        return None;
    }
    // 接缝复核 + 吸附：在最优位移 ±24 内寻找接缝中位数极小值，允许亚像素深坑。
    let lo = raw_shift.saturating_sub(24).max(1);
    let hi = (raw_shift + 24).min(max_shift);
    let mut seam_vals: Vec<(usize, f32)> = Vec::new();
    for s in lo..=hi {
        if let Some((med, n)) = motion_seam_median(
            old,
            new,
            s,
            fixed_top,
            content_bottom,
            &sample_indices,
            &kept,
            SEAM_BAND_ROWS,
        ) {
            if n >= SEAM_MIN_ROWS {
                seam_vals.push((s, med));
            }
        }
    }
    let mut best_seam: Option<(usize, f32)> = None;
    for &(s, med) in &seam_vals {
        let better = match best_seam {
            None => true,
            Some((bs, bm)) => {
                med < bm || (med == bm && s.abs_diff(raw_shift) < bs.abs_diff(raw_shift))
            }
        };
        if better {
            best_seam = Some((s, med));
        }
    }
    if let Some((seam_shift, seam_med)) = best_seam {
        let mut neighbor = f32::INFINITY;
        for delta in [-4isize, -3, -2, 2, 3, 4] {
            let ns = seam_shift as isize + delta;
            if ns < 1 || ns as usize > max_shift {
                continue;
            }
            if let Some((med, n)) = motion_seam_median(
                old,
                new,
                ns as usize,
                fixed_top,
                content_bottom,
                &sample_indices,
                &kept,
                SEAM_BAND_ROWS,
            ) {
                if n >= SEAM_MIN_ROWS && med < neighbor {
                    neighbor = med;
                }
            }
        }
        let sharp = neighbor.is_finite() && seam_med <= neighbor * SEAM_SHARP_RATIO;
        if seam_med <= SEAM_SNAP_GATE || sharp {
            return Some(seam_shift as u32);
        }
        return None;
    }
    // 接缝处全是平坦留白（证据不足）：退回全局中位数置信。
    if best_metrics.informative >= SEAM_MIN_ROWS && best_metrics.median <= SEAM_SNAP_GATE {
        Some(raw_shift as u32)
    } else {
        None
    }
}

/// 候选滚动位移求解顺序：精确块哈希 → 有符号偏差剖面位移估计 → 固定容差剖面匹配。
fn find_scroll_shift(
    old: &FrameSig,
    new: &FrameSig,
    height: usize,
    hint: Option<u32>,
) -> Option<u32> {
    find_scroll_shift_exact(old, new, height, hint)
        .or_else(|| find_scroll_shift_motion(old, new, height, hint))
        .or_else(|| find_scroll_shift_fuzzy(old, new, height, hint))
}

/// 直连起点：从顶带下沿开始向下最多 6% 高度找第一行有纹理内容，
/// 跳过顶带本身（避免重复拼入群名/标签/地址栏）以及内容区顶部留白；整帧无纹理返回 None（不拼纯色帧）。
fn find_entry_row(
    sig: &FrameSig,
    top: usize,
    content_bottom: usize,
    height: usize,
) -> Option<usize> {
    if content_bottom == 0 || sig.rows.is_empty() {
        return None;
    }
    let lo = top.min(content_bottom);
    let hi = (top + (height * 6 / 100).max(1)).min(content_bottom);
    for y in lo..hi {
        let dev = sig.deviation_row(y);
        if dev.iter().any(|v| v.unsigned_abs() >= MOTION_INK_MIN as u16) {
            return Some(y);
        }
    }
    None
}

/// 维护长截图结果像素缓冲与上一帧块签名。
pub struct ScrollStitcher {
    width: u32,
    frame_height: u32,
    max_height: u32,
    data: Vec<u8>,
    total_height: u32,
    last_sigs: FrameSig,
    /// 首次滚动时识别出的底部固定栏高度（如输入框）；一旦确认就从结果和后续追加中剔除，
    /// 否则每滚动一次都会把固定底栏重复拼进长图并丢失同样行数的新内容。0 表示未发现底栏。
    fixed_bottom: usize,
}

impl ScrollStitcher {
    pub fn new(width: u32, height: u32, max_height: u32, first_frame: &[u8]) -> Option<Self> {
        if width == 0 || height == 0 || height > MAX_SCROLLSHOT_HEIGHT {
            return None;
        }
        let expected = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if first_frame.len() != expected {
            return None;
        }
        let max_height = max_height.max(height).min(MAX_SCROLLSHOT_HEIGHT);
        let last_sigs = frame_signatures(first_frame, width as usize, height as usize);
        Some(Self {
            width,
            frame_height: height,
            max_height,
            data: first_frame.to_vec(),
            total_height: height,
            last_sigs,
            fixed_bottom: 0,
        })
    }

    /// 尝试把新帧拼接到结果图底部（仅测试用的便捷入口；长截图实际流程复用已计算的签名）。
    #[cfg(test)]
    pub fn push_frame(&mut self, frame: &[u8]) -> ScrollAppend {
        let width = self.width as usize;
        let height = self.frame_height as usize;
        let Some(sig) = analyze_frame(frame, width, height) else {
            return ScrollAppend::InvalidFrame;
        };
        self.push_frame_with_sig(frame, sig, None)
    }

    /// 复用调用方已计算的帧签名尝试拼接；`hint` 为鼠标滚轮估算的预期位移（仅用于
    /// 多个候选匹配行数相同时择优，最终位移仍以像素行匹配为准）。
    pub(crate) fn push_frame_with_sig(
        &mut self,
        frame: &[u8],
        new_sigs: FrameSig,
        hint: Option<u32>,
    ) -> ScrollAppend {
        let width = self.width as usize;
        let height = self.frame_height as usize;
        let expected = width.saturating_mul(height).saturating_mul(4);
        if frame.len() != expected {
            return ScrollAppend::InvalidFrame;
        }
        if new_sigs.blocks != self.last_sigs.blocks || new_sigs.rows.len() != self.last_sigs.rows.len() {
            return ScrollAppend::InvalidFrame;
        }
        if new_sigs == self.last_sigs {
            return ScrollAppend::Unchanged;
        }
        // 画面仍在原位置（仅光标闪烁/动图/视频等局部内容变化导致整帧不完全相等）时不拼接
        // 也不报错，同时把上一帧签名推进到最新状态，避免后续滚动与过时帧比较。
        if frames_mostly_same(&self.last_sigs, &new_sigs) {
            self.last_sigs = new_sigs;
            return ScrollAppend::Unchanged;
        }
        let shift = find_scroll_shift(&self.last_sigs, &new_sigs, height, hint);
        let (detected_top, detected_bottom) =
            detect_fixed_chrome(&self.last_sigs, &new_sigs, height);
        // 确认滚动（或首尾直连）后裁剪固定底栏，避免静止/动图帧被误判而提前裁掉结果末尾。
        if detected_bottom > self.fixed_bottom {
            let row_bytes = width * 4;
            if self.fixed_bottom == 0 && self.data.len() >= detected_bottom * row_bytes {
                let keep_rows = (self.data.len() / row_bytes).saturating_sub(detected_bottom);
                self.data.truncate(keep_rows * row_bytes);
                self.total_height = keep_rows as u32;
            }
            self.fixed_bottom = detected_bottom;
        }
        let row_bytes = width * 4;
        let content_bottom = height.saturating_sub(self.fixed_bottom);
        if let Some(shift) = shift {
            let Some(total_height) = self.total_height.checked_add(shift) else {
                return ScrollAppend::HeightLimit;
            };
            if total_height > self.max_height {
                return ScrollAppend::HeightLimit;
            }
            let shift_rows = shift as usize;
            let src_start = content_bottom.saturating_sub(shift_rows) * row_bytes;
            let src_end = src_start + shift_rows * row_bytes;
            self.data.extend_from_slice(&frame[src_start..src_end]);
            self.total_height = total_height;
            self.last_sigs = new_sigs;
            return ScrollAppend::Appended {
                shift,
                total_height,
            };
        }
        // 内容区没有真正重叠（滚动跨过一屏或页面切换）：参考分类式拼接的「首尾直连」，
        // 把新帧内容区（跳过顶栏与底栏）从首行有纹理处接到结果底部，而不是拒绝拼接。
        let Some(entry) = find_entry_row(&new_sigs, detected_top, content_bottom, height) else {
            return ScrollAppend::NoOverlap;
        };
        if content_bottom <= entry {
            return ScrollAppend::NoOverlap;
        }
        let add_rows = content_bottom - entry;
        let Some(total_height) = self.total_height.checked_add(add_rows as u32) else {
            return ScrollAppend::HeightLimit;
        };
        if total_height > self.max_height {
            return ScrollAppend::HeightLimit;
        }
        self.data
            .extend_from_slice(&frame[entry * row_bytes..content_bottom * row_bytes]);
        self.total_height = total_height;
        self.last_sigs = new_sigs;
        ScrollAppend::DirectConcat { total_height }
    }

    /// 当前帧是否仍停在同一屏位置（含仅局部动图/视频变化的情况）。
    pub(crate) fn is_same_position_as_base(&self, sig: &FrameSig) -> bool {
        sig == &self.last_sigs || frames_mostly_same(&self.last_sigs, sig)
    }

    /// 相对上一张已拼接帧计算当前滚动后的重叠行数（选区顶部「上一屏已有」的区域高度）。
    /// 返回 `None` 表示当前帧相对基准帧没有有效向下滚动（未动、动图变化、滚动方向相反或位移过大）。
    pub(crate) fn overlap_preview(&self, sig: &FrameSig, hint: Option<u32>) -> Option<u32> {
        if self.is_same_position_as_base(sig) {
            return None;
        }
        if sig.blocks != self.last_sigs.blocks
            || sig.rows.len() != self.last_sigs.rows.len()
            || sig.profile_samples != self.last_sigs.profile_samples
        {
            return None;
        }
        let height = self.frame_height as usize;
        let shift = find_scroll_shift(&self.last_sigs, sig, height, hint)?;
        let shift = shift as usize;
        let (fixed_top, fixed_bottom) = detect_fixed_chrome(&self.last_sigs, sig, height);
        let scrollable = height.saturating_sub(fixed_bottom).saturating_sub(fixed_top);
        if shift == 0 || shift >= scrollable {
            return None;
        }
        // 绿色覆盖从选区顶部向下覆盖新帧中仍属于上一屏的行：固定顶栏也算已知内容，
        // 固定底栏不属于滚动内容，不标为重叠。
        let band = height.saturating_sub(fixed_bottom).saturating_sub(shift);
        if band == 0 {
            return None;
        }
        Some(band as u32)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn total_height(&self) -> u32 {
        self.total_height
    }

    pub fn max_height(&self) -> u32 {
        self.max_height
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造 width×height 帧，每行用 `logical_rows[0..height]` 的编号填充不同像素，
    /// 让同一逻辑行在不同帧中完全一致、不同逻辑行互不相同。
    fn frame_from_rows(width: usize, logical_rows: &[u32]) -> Vec<u8> {
        // 模拟真实文字/图形行：高对比度 2px 条纹、相位与行亮度都随逻辑行变化，
        // 避免随机噪声平均成近似水平剖面（那样固定栏检测会把普通内容行误当静态行）。
        let mut out = Vec::with_capacity(width * logical_rows.len() * 4);
        for &logical in logical_rows {
            let row_seed = logical
                .wrapping_mul(2654435761)
                .wrapping_add(0x9e37_79b9);
            for x in 0..width {
                let cell = (x as u32) / ((width / 32).max(1) as u32);
                let mut h = row_seed ^ cell.wrapping_mul(2246822519);
                h ^= h >> 15;
                h = h.wrapping_mul(0x2c1b_3c6d);
                h ^= h >> 12;
                h = h.wrapping_mul(0x297a_2d39);
                h ^= h >> 15;
                let luma = if (h & 0xff) < 46 { 130u8 } else { 230u8 };
                out.extend_from_slice(&[luma, luma, luma, 255]);
            }
        }
        out
    }

    fn set_pixel(frame: &mut [u8], width: usize, x: usize, y: usize, bgra: [u8; 4]) {
        let off = (y * width + x) * 4;
        frame[off..off + 4].copy_from_slice(&bgra);
    }

    #[test]
    fn scrolling_down_appends_only_new_bottom_rows() {
        let width = 16usize;
        let height = 100usize;
        let first_rows: Vec<u32> = (0..height as u32).collect();
        let second_rows: Vec<u32> = (30..30 + height as u32).collect();
        let first = frame_from_rows(width, &first_rows);
        let second = frame_from_rows(width, &second_rows);
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        let outcome = stitcher.push_frame(&second);
        assert_eq!(
            outcome,
            ScrollAppend::Appended {
                shift: 30,
                total_height: 130
            }
        );
        assert_eq!(stitcher.data().len(), width * 130 * 4);
        // 追加部分必须等于第二帧底部的 30 行（逻辑行 100..130）。
        let appended = &stitcher.data()[width * 100 * 4..];
        let expected = &second[(height - 30) * width * 4..];
        assert_eq!(appended, expected);
    }

    #[test]
    fn identical_frame_is_unchanged() {
        let width = 12usize;
        let height = 60usize;
        let rows: Vec<u32> = (0..height as u32).collect();
        let frame = frame_from_rows(width, &rows);
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 500, &frame).unwrap();
        assert_eq!(stitcher.push_frame(&frame), ScrollAppend::Unchanged);
        assert_eq!(stitcher.total_height(), height as u32);
    }

    #[test]
    fn fixed_header_rows_do_not_prevent_overlap_detection() {
        let width = 12usize;
        let height = 80usize;
        let header_rows = 10usize;
        let build = |scroll: u32| -> Vec<u8> {
            let mut rows = Vec::with_capacity(height);
            rows.extend(std::iter::repeat_n(999_999u32, header_rows));
            rows.extend((scroll..scroll + (height - header_rows) as u32).map(|v| v + 1));
            frame_from_rows(width, &rows)
        };
        let first = build(0);
        let second = build(25);
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        assert_eq!(
            stitcher.push_frame(&second),
            ScrollAppend::Appended {
                shift: 25,
                total_height: 105
            }
        );
    }

    #[test]
    fn sticky_chat_header_and_input_bar_are_excluded_from_scroll_matching() {
        // 模拟微信聊天记录：选区同时框进固定群名顶栏（35 行）和固定输入框底栏（30 行），
        // 中间只有 35 行可滚动消息。旧算法把顶/底固定栏都算进重叠区，有效匹配不足一半而报无重叠。
        let width = 64usize;
        let height = 100usize;
        let top = 35usize;
        let bottom = 30usize;
        let scrollable = height - top - bottom;
        let build = |scroll: usize| -> Vec<u8> {
            let mut rows: Vec<u32> = Vec::with_capacity(height);
            rows.extend((0..top).map(|i| 900_000 + i as u32));
            rows.extend((0..scrollable).map(|i| (scroll + i) as u32 + 1));
            rows.extend((0..bottom).map(|i| 800_000 + i as u32));
            frame_from_rows(width, &rows)
        };
        let first = build(0);
        let second = build(10);
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        let second_sig = analyze_frame(&second, width, height).unwrap();
        assert_eq!(stitcher.overlap_preview(&second_sig, None), Some(60));
        let outcome = stitcher.push_frame(&second);
        assert_eq!(
            outcome,
            ScrollAppend::Appended {
                shift: 10,
                // 首帧底部的固定输入框被裁掉，只保留群名顶栏 + 可滚动消息 + 新增 10 行。
                total_height: (height - bottom + 10) as u32
            }
        );
        let row_bytes = width * 4;
        assert_eq!(&stitcher.data()[..(height - bottom) * row_bytes], &first[..(height - bottom) * row_bytes]);
        // 追加段是第二帧可滚动内容的最后 10 行（逻辑消息 35..45），不包含固定底栏。
        let appended = &stitcher.data()[(height - bottom) * row_bytes..];
        let src_start = (height - bottom - 10) * row_bytes;
        let src_end = (height - bottom) * row_bytes;
        assert_eq!(appended, &second[src_start..src_end]);
    }

    #[test]
    fn moving_scrollbar_thumb_does_not_hide_scroll_overlap() {
        let width = 64usize;
        let height = 100usize;
        let content = |scroll: u32| -> Vec<u8> {
            frame_from_rows(width, &(scroll..scroll + height as u32).collect::<Vec<_>>())
        };
        // 滑块很长（覆盖 70% 高度）：整行哈希会把所有滑块行都判为不同。
        let paint_scrollbar = |frame: &mut Vec<u8>, thumb_top: usize| {
            for y in 0..height {
                let color = if (thumb_top..thumb_top + 70).contains(&y) {
                    [236, 236, 236, 255]
                } else {
                    [70, 70, 70, 255]
                };
                for x in (width - 6)..width {
                    set_pixel(frame, width, x, y, color);
                }
            }
        };
        let mut first = content(0);
        paint_scrollbar(&mut first, 0);
        let mut second = content(20);
        paint_scrollbar(&mut second, 20);
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        assert_eq!(
            stitcher.push_frame(&second),
            ScrollAppend::Appended {
                shift: 20,
                total_height: 120
            }
        );
    }

    #[test]
    fn fixed_sidebar_columns_do_not_hide_scroll_overlap() {
        let width = 80usize;
        let height = 100usize;
        let sidebar_w = 20usize;
        let content = |scroll: u32| -> Vec<u8> {
            let mut frame =
                frame_from_rows(width, &(scroll..scroll + height as u32).collect::<Vec<_>>());
            // 左侧固定导航：像素只取决于固定的屏幕行 y，不随内容滚动。
            for y in 0..height {
                for x in 0..sidebar_w {
                    let v = (y as u32).wrapping_mul(2246822519).wrapping_add(x as u32);
                    set_pixel(
                        &mut frame,
                        width,
                        x,
                        y,
                        [v as u8, (v >> 8) as u8, (v >> 16) as u8, 255],
                    );
                }
            }
            frame
        };
        let first = content(0);
        let second = content(15);
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        assert_eq!(
            stitcher.push_frame(&second),
            ScrollAppend::Appended {
                shift: 15,
                total_height: 115
            }
        );
    }

    #[test]
    fn fractional_pixel_scroll_matches_blended_rows() {
        let width = 64usize;
        let height = 100usize;
        let shift = 18usize;
        let first = frame_from_rows(width, &(0..height as u32).collect::<Vec<_>>());
        // 模拟 1/2 物理像素滚动：新帧每行是旧帧 y+shift 与 y+shift+1 行逐像素平均，
        // 精确块哈希全部失效，只能靠块平均亮度容错匹配。
        let mut second = vec![0u8; width * height * 4];
        for y in 0..height {
            let a = y + shift;
            if a + 1 < height {
                for x in 0..width {
                    let o1 = (a * width + x) * 4;
                    let o2 = ((a + 1) * width + x) * 4;
                    let dst = (y * width + x) * 4;
                    for c in 0..4 {
                        second[dst + c] = ((first[o1 + c] as u16 + first[o2 + c] as u16) / 2) as u8;
                    }
                }
            } else {
                // 底部新出现的行。
                let logical = 5000 + y as u32;
                for x in 0..width {
                    let v = logical
                        .wrapping_mul(2654435761)
                        .wrapping_add((x as u32).wrapping_mul(40503));
                    let dst = (y * width + x) * 4;
                    second[dst..dst + 4].copy_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8, 255]);
                }
            }
        }
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        match stitcher.push_frame(&second) {
            ScrollAppend::Appended { shift: found, .. } => assert_eq!(found, shift as u32),
            other => panic!("expected fractional shift to append, got {other:?}"),
        }
    }

    #[test]
    fn caret_blink_without_scrolling_reports_unchanged_not_no_overlap() {
        let width = 64usize;
        let height = 100usize;
        let mut frame = frame_from_rows(width, &(0..height as u32).collect::<Vec<_>>());
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &frame).unwrap();
        // 只改变一行中的几列（模拟光标闪烁），内容没有滚动。
        for x in 20..24 {
            set_pixel(&mut frame, width, x, 50, [255, 255, 255, 255]);
        }
        assert_eq!(stitcher.push_frame(&frame), ScrollAppend::Unchanged);
        assert_eq!(stitcher.total_height(), height as u32);
    }

    /// 构造含一块滚动内容的帧：逻辑行落在 `banner` 范围内的行使用随 `tick` 变化的像素
    /// 模拟动图/视频，其余行保持稳定内容。
    fn frame_with_animated_banner(
        width: usize,
        height: usize,
        scroll: u32,
        tick: u32,
        banner: std::ops::Range<u32>,
    ) -> Vec<u8> {
        let mut logical_rows = Vec::with_capacity(height);
        for y in 0..height as u32 {
            let logical = scroll + y;
            let seed = if banner.contains(&logical) {
                logical.wrapping_add(tick.wrapping_mul(1_000_003))
            } else {
                logical
            };
            logical_rows.push(seed);
        }
        frame_from_rows(width, &logical_rows)
    }

    #[test]
    fn animated_banner_without_scrolling_is_unchanged_not_no_overlap() {
        let width = 64usize;
        let height = 100usize;
        let banner = 30..50;
        let first = frame_with_animated_banner(width, height, 0, 0, banner.clone());
        let second = frame_with_animated_banner(width, height, 0, 1, banner);
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        assert_eq!(stitcher.push_frame(&second), ScrollAppend::Unchanged);
        assert_eq!(stitcher.total_height(), height as u32);
    }

    #[test]
    fn animated_banner_does_not_block_scroll_stitching() {
        let width = 64usize;
        let height = 100usize;
        let banner = 30..50;
        let first = frame_with_animated_banner(width, height, 0, 0, banner.clone());
        let second = frame_with_animated_banner(width, height, 25, 1, banner);
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        assert_eq!(
            stitcher.push_frame(&second),
            ScrollAppend::Appended {
                shift: 25,
                total_height: 125
            }
        );
    }

    #[test]
    fn frames_mostly_same_ignores_animated_region_but_detects_scroll() {
        let width = 64usize;
        let height = 100usize;
        let banner = 40..55;
        let base = frame_with_animated_banner(width, height, 0, 0, banner.clone());
        let animated = frame_with_animated_banner(width, height, 0, 1, banner.clone());
        let scrolled = frame_with_animated_banner(width, height, 12, 1, banner);
        let base_sig = analyze_frame(&base, width, height).unwrap();
        let animated_sig = analyze_frame(&animated, width, height).unwrap();
        let scrolled_sig = analyze_frame(&scrolled, width, height).unwrap();
        assert!(frames_mostly_same(&base_sig, &animated_sig));
        assert!(!frames_mostly_same(&base_sig, &scrolled_sig));
    }

    #[test]
    fn sparse_dark_page_scroll_is_not_misclassified_as_static() {
        // 模拟暗色评论区：每行只有左侧很窄的一段文字，背景大片纯黑，文字行像素随逻辑行变化。
        // 整行 64 个采样列求平均时，两帧不同文字行的差异会被纯背景列稀释到阈值以下，
        // 自动滚动会误判「未滚动」而提前提示到底；只对有纹理列求平均后能正确识别为已滚动。
        let width = 240usize;
        let height = 100usize;
        let bg = 25u8;
        let fg = 115u8;
        let build = |scroll: u32| -> Vec<u8> {
            let mut frame = vec![0u8; width * height * 4];
            for y in 0..height {
                let logical = scroll + y as u32;
                for x in 0..width {
                    let off = (y * width + x) * 4;
                    frame[off..off + 4].copy_from_slice(&[bg, bg, bg, 255]);
                }
                let seed = logical.wrapping_mul(2654435761).rotate_left(9);
                let lit = (seed % 7) + 1;
                for slot in 0..3u32 {
                    if lit & (1 << slot) == 0 {
                        continue;
                    }
                    let x0 = 18 + slot as usize * 8;
                    for x in x0..x0 + 6 {
                        let off = (y * width + x) * 4;
                        frame[off..off + 4].copy_from_slice(&[fg, fg, fg, 255]);
                    }
                }
            }
            frame
        };
        let first = build(0);
        let scrolled = build(25);
        let first_sig = analyze_frame(&first, width, height).unwrap();
        let scrolled_sig = analyze_frame(&scrolled, width, height).unwrap();
        assert!(!frames_mostly_same(&first_sig, &scrolled_sig));
    }

    #[test]
    fn blank_background_rows_at_bottom_are_not_treated_as_fixed_footer() {
        // 暗色稀疏页面底部常有整片纯背景留白：同位置差为 0，但不能据此判成固定底栏，
        // 否则会从首帧裁掉正常内容并把后续拼接的底栏行数算错。
        let width = 240usize;
        let height = 100usize;
        let content_bottom = 80usize;
        let build = |scroll: u32| -> Vec<u8> {
            let mut frame = vec![0u8; width * height * 4];
            for y in 0..height {
                for x in 0..width {
                    let off = (y * width + x) * 4;
                    frame[off..off + 4].copy_from_slice(&[25, 25, 25, 255]);
                }
                if y >= content_bottom {
                    continue;
                }
                let logical = scroll + y as u32;
                let seed = logical.wrapping_mul(2654435761).rotate_left(9);
                let lit = (seed % 7) + 1;
                for slot in 0..3u32 {
                    if lit & (1 << slot) == 0 {
                        continue;
                    }
                    let x0 = 18 + slot as usize * 8;
                    for x in x0..x0 + 6 {
                        let off = (y * width + x) * 4;
                        frame[off..off + 4].copy_from_slice(&[115, 115, 115, 255]);
                    }
                }
            }
            frame
        };
        let first = build(0);
        let scrolled = build(25);
        let first_sig = analyze_frame(&first, width, height).unwrap();
        let scrolled_sig = analyze_frame(&scrolled, width, height).unwrap();
        let (top, bottom) = detect_fixed_chrome(&first_sig, &scrolled_sig, height);
        assert_eq!(top, 0);
        assert_eq!(bottom, 0);
    }

    #[test]
    fn overlap_preview_reports_previous_screen_region_while_scrolling() {
        let width = 64usize;
        let height = 100usize;
        let banner = 30..50;
        let first = frame_with_animated_banner(width, height, 0, 0, banner.clone());
        let stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        // 向下滚动 30 行后，选区顶部 70 行仍是上一屏已有内容。
        let scrolled = frame_with_animated_banner(width, height, 30, 0, banner.clone());
        let scrolled_sig = analyze_frame(&scrolled, width, height).unwrap();
        assert_eq!(stitcher.overlap_preview(&scrolled_sig, None), Some(70));
        // 仅动图变化、未滚动时不显示重叠标记。
        let animated = frame_with_animated_banner(width, height, 0, 1, banner);
        let animated_sig = analyze_frame(&animated, width, height).unwrap();
        assert_eq!(stitcher.overlap_preview(&animated_sig, None), None);
    }

    #[test]
    fn direct_concat_appends_new_screen_and_allows_later_overlap_stitching() {
        let width = 12usize;
        let height = 80usize;
        let first = frame_from_rows(width, &(0..height as u32).collect::<Vec<_>>());
        let far = frame_from_rows(
            width,
            &(500..500 + height as u32).collect::<Vec<_>>(),
        );
        let near = frame_from_rows(
            width,
            &(512..512 + height as u32).collect::<Vec<_>>(),
        );
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        // 没有重叠证据时不再拒绝，而是把新一屏内容直接接到尾部。
        assert_eq!(
            stitcher.push_frame(&far),
            ScrollAppend::DirectConcat { total_height: 160 }
        );
        assert_eq!(stitcher.total_height(), 160);
        // 直连后状态已更新为以第二帧为基准，后续与第二帧有重叠的滚动仍可正常去重拼接。
        assert_eq!(
            stitcher.push_frame(&near),
            ScrollAppend::Appended {
                shift: 12,
                total_height: 172
            }
        );
    }

    #[test]
    fn direct_concat_skips_fixed_header_and_footer_and_trims_first_footer_once() {
        let width = 64usize;
        let height = 100usize;
        let header = 10usize;
        let footer = 25usize;
        let content_rows = height - header - footer;
        let build = |content_base: u32| -> Vec<u8> {
            let mut rows: Vec<u32> = Vec::with_capacity(height);
            rows.extend((0..header).map(|i| 900_000 + i as u32));
            rows.extend((0..content_rows).map(|i| content_base + i as u32 + 1));
            rows.extend((0..footer).map(|i| 800_000 + i as u32));
            frame_from_rows(width, &rows)
        };
        let first = build(0);
        let far = build(10_000);
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        let expected = ScrollAppend::DirectConcat {
            total_height: (height - footer + content_rows) as u32,
        };
        assert_eq!(stitcher.push_frame(&far), expected);
        let row_bytes = width * 4;
        // 首帧只裁掉固定底栏一次，顶栏保留在结果最上方。
        let first_kept = (height - footer) * row_bytes;
        assert_eq!(&stitcher.data()[..first_kept], &first[..first_kept]);
        // 直连段只包含第二帧内容区，不重复拼接群名顶栏/地址栏和底部输入框。
        assert_eq!(
            &stitcher.data()[first_kept..],
            &far[header * row_bytes..(height - footer) * row_bytes]
        );
    }

    #[test]
    fn semi_transparent_floating_dock_is_detected_and_trimmed() {
        let width = 64usize;
        let height = 100usize;
        let dock_h = 20usize;
        let dock_top = height - dock_h;
        let build = |scroll: u32| -> Vec<u8> {
            let mut frame = frame_from_rows(
                width,
                &(scroll..scroll + height as u32).collect::<Vec<_>>(),
            );
            // dock 是半透明悬浮层：空白处透出下方滚动内容（逐帧不同），
            // 但固定位置的图标产生水平强边，边缘 Jaccard 仍能定位 dock 带。
            for y in dock_top..height {
                for x in 0..width {
                    let off = (y * width + x) * 4;
                    let base = frame[off] as u16;
                    let luma = if (2..=4).contains(&(x % 8)) {
                        20u8
                    } else {
                        (base / 4 + 150) as u8
                    };
                    frame[off..off + 4].copy_from_slice(&[luma, luma, luma, 255]);
                }
            }
            frame
        };
        let first = build(0);
        let second = build(15);
        let first_sig = analyze_frame(&first, width, height).unwrap();
        let second_sig = analyze_frame(&second, width, height).unwrap();
        let (top, bottom) = detect_fixed_chrome(&first_sig, &second_sig, height);
        assert_eq!(top, 0);
        assert!(
            (dock_h..=dock_h + 4).contains(&bottom),
            "expected floating dock band near {dock_h}, got {bottom}"
        );
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        let content_bottom = height - bottom;
        assert_eq!(
            stitcher.push_frame(&second),
            ScrollAppend::Appended {
                shift: 15,
                total_height: (content_bottom + 15) as u32
            }
        );
        let row_bytes = width * 4;
        assert_eq!(
            &stitcher.data()[content_bottom * row_bytes..],
            &second[(content_bottom - 15) * row_bytes..content_bottom * row_bytes]
        );
    }

    #[test]
    fn max_height_limit_preserves_existing_image() {
        let width = 12usize;
        let height = 80usize;
        let first = frame_from_rows(width, &(0..height as u32).collect::<Vec<_>>());
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 90, &first).unwrap();
        let too_far = frame_from_rows(width, &(20..20 + height as u32).collect::<Vec<_>>());
        assert_eq!(stitcher.push_frame(&too_far), ScrollAppend::HeightLimit);
        assert_eq!(stitcher.total_height(), height as u32);
        assert_eq!(stitcher.data(), first.as_slice());
        let small = frame_from_rows(width, &(5..5 + height as u32).collect::<Vec<_>>());
        assert_eq!(
            stitcher.push_frame(&small),
            ScrollAppend::Appended {
                shift: 5,
                total_height: 85
            }
        );
    }

    #[test]
    fn blank_region_does_not_fabricate_scroll_overlap() {
        let width = 12usize;
        let height = 80usize;
        let content = frame_from_rows(width, &(0..height as u32).collect::<Vec<_>>());
        let blank = vec![255u8; width * height * 4];
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &content).unwrap();
        assert_eq!(stitcher.push_frame(&blank), ScrollAppend::NoOverlap);
        // 纯色帧与纯色帧视为未变化，不产生无限重复空白。
        let mut blank_stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &blank).unwrap();
        assert_eq!(blank_stitcher.push_frame(&blank), ScrollAppend::Unchanged);
    }

    #[test]
    fn sparse_line_tiny_decoration_and_flat_blocks_get_low_or_zero_weight() {
        let width = 480usize; // 24 块 × 20px
        let mut frame = vec![255u8; width * 4]; // 白色纯色背景
        // 块 0：一根 1px 竖线。
        set_pixel(&mut frame, width, 5, 0, [0, 0, 0, 255]);
        // 块 1：2px 小装饰。
        set_pixel(&mut frame, width, 22, 0, [0, 0, 0, 255]);
        set_pixel(&mut frame, width, 24, 0, [0, 0, 0, 255]);
        // 块 2：密集高对比内容（模拟文字行）。
        for x in (40..60).step_by(2) {
            set_pixel(&mut frame, width, x, 0, [0, 0, 0, 255]);
        }
        // 块 4：平滑亮度渐变（无锐利边缘）。
        for i in 0..20usize {
            let luma = (60 + i * 3) as u8;
            set_pixel(&mut frame, width, 80 + i, 0, [luma, luma, luma, 255]);
        }
        let sig = analyze_frame(&frame, width, 1).unwrap();
        let row = sig.row(0);
        assert_eq!(row[0].weight, 1, "single line must be low weight");
        assert_eq!(row[1].weight, 2, "tiny decoration must be low weight");
        assert_eq!(row[2].weight, 4, "dense content must have full weight");
        assert_eq!(row[3].weight, 0, "flat block must be ignored");
        assert_eq!(row[4].weight, 0, "smooth gradient without edges must be ignored");
        // 纯线行总权重不足以单独作为匹配证据。
        assert!(!FrameSig::row_has_content(&row[0..1]));
        assert!(FrameSig::row_has_content(&row[2..3]));
    }

    #[test]
    fn rich_block_mismatch_outweighs_matching_sparse_blocks() {
        let bg = BlockSig { hash: 1, weight: 0 };
        let line = |hash| BlockSig { hash, weight: 1 };
        let small = |hash| BlockSig { hash, weight: 2 };
        let rich = |hash| BlockSig { hash, weight: 4 };
        // 单线块全部一致（权重 1+1=2）也不足以单独匹配一行。
        let line_row = [line(2), bg, bg];
        assert!(!exact_row_matches(&line_row, &line_row));
        // 关键密集块不一致（权重 4），即使两个小装饰块一致（2+2=4）也只有 50% 权重，判为不同行；
        // 旧版按块个数 2/3=66.7% 会误判为同一行。
        let old = [rich(10), small(20), small(21)];
        let new = [rich(11), small(20), small(21)];
        assert!(!exact_row_matches(&old, &new));
        // 关键密集块一致（权重 4），两侧单线块不同（各权重 1）仍占 4/6=66.7%，判为同一行；
        // 旧版按块个数 1/3=33.3% 会误判为不同行。
        let old = [rich(10), line(30), line(31)];
        let new = [rich(10), line(32), line(33)];
        assert!(exact_row_matches(&old, &new));
    }

    #[test]
    fn shift_is_estimated_when_animated_columns_break_block_hashes() {
        // 右侧 45% 宽度是持续变化的动画/视频列，旧精确哈希与固定阈值容错匹配都凑不够比例；
        // 位移估计通过保留误差最低的列与全行代价找位移，仍能正确拼接。
        let width = 200usize;
        let height = 100usize;
        let build = |scroll: u32, tick: u32| -> Vec<u8> {
            let mut frame =
                frame_from_rows(width, &(scroll..scroll + height as u32).collect::<Vec<_>>());
            for y in 0..height {
                for x in 110..width {
                    let v = (y as u32)
                        .wrapping_mul(2246822519)
                        .wrapping_add((x as u32).wrapping_mul(3266489917))
                        .wrapping_add(tick.wrapping_mul(668265263))
                        ^ tick.wrapping_mul(0x9e37_79b9);
                    set_pixel(
                        &mut frame,
                        width,
                        x,
                        y,
                        [v as u8, (v >> 8) as u8, (v >> 16) as u8, 255],
                    );
                }
            }
            frame
        };
        let first = build(0, 0);
        let second = build(20, 1);
        let first_sig = analyze_frame(&first, width, height).unwrap();
        let second_sig = analyze_frame(&second, width, height).unwrap();
        assert_eq!(find_scroll_shift_exact(&first_sig, &second_sig, height, None), None);
        assert_eq!(find_scroll_shift_fuzzy(&first_sig, &second_sig, height, None), None);
        let mut stitcher =
            ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        assert_eq!(
            stitcher.push_frame(&second),
            ScrollAppend::Appended {
                shift: 20,
                total_height: 120
            }
        );
    }

    #[test]
    fn uniform_brightness_shift_is_normalized_out_of_profile_matching() {
        // 模拟白底稀疏文字页（文字只占列宽约 27%，其余为背景留白，且间隔少量空行）：
        // 两帧整体亮度偏移 +8/-8（模拟主题/浮动高亮/重采样偏移），精确块哈希失败；
        // 带符号偏差剖面先减去行背景亮度，整体偏移被归一化掉，且只比较有内容的采样列，
        // 仍能定位真实位移 24 行。
        let width = 240usize;
        let height = 100usize;
        let bg = 230i32;
        let build = |scroll: u32, tick: u32| -> Vec<u8> {
            let bias: i32 = if tick == 0 { 8 } else { -8 };
            let bg_b = (bg + bias) as u8;
            let fg_b = (30 + bias) as u8;
            let mut frame = vec![0u8; width * height * 4];
            for y in 0..height {
                let logical = scroll + y as u32;
                for x in 0..width {
                    let off = (y * width + x) * 4;
                    frame[off..off + 4].fill(bg_b);
                    frame[off + 3] = 255;
                }
                if logical % 4 == 3 {
                    continue; // 留白行
                }
                let seed = logical.wrapping_mul(2654435761).rotate_left(7);
                for k in 0..5u32 {
                    let x0 = (seed.wrapping_mul(k + 1) as usize) % width;
                    let run = 6 + ((seed.rotate_right(k + 2) as usize) % 14);
                    for d in 0..run {
                        let x = (x0 + d) % width;
                        let off = (y * width + x) * 4;
                        frame[off] = fg_b;
                        frame[off + 1] = fg_b;
                        frame[off + 2] = fg_b;
                    }
                }
            }
            frame
        };
        let first = build(0, 0);
        let second = build(24, 1);
        let first_sig = analyze_frame(&first, width, height).unwrap();
        let second_sig = analyze_frame(&second, width, height).unwrap();
        assert_eq!(find_scroll_shift_exact(&first_sig, &second_sig, height, None), None);
        assert_eq!(find_scroll_shift_fuzzy(&first_sig, &second_sig, height, None), Some(24));
        let mut stitcher =
            ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        assert_eq!(
            stitcher.push_frame(&second),
            ScrollAppend::Appended {
                shift: 24,
                total_height: 124
            }
        );
    }

    #[test]
    fn wide_fixed_sidebar_leaves_shift_estimation_working() {
        // 左侧 45% 宽度是固定导航栏（不随滚动移动），剩余 55% 内容滚动 20 行；
        // 旧匹配规则按块权重比例不达标，位移估计保留低误差列后仍定位 20 行。
        let width = 200usize;
        let height = 100usize;
        let sidebar_w = 90usize;
        let build = |scroll: u32| -> Vec<u8> {
            let mut frame =
                frame_from_rows(width, &(scroll..scroll + height as u32).collect::<Vec<_>>());
            for y in 0..height {
                for x in 0..sidebar_w {
                    let v = (y as u32)
                        .wrapping_mul(2246822519)
                        .wrapping_add((x as u32).wrapping_mul(3266489917));
                    set_pixel(
                        &mut frame,
                        width,
                        x,
                        y,
                        [v as u8, (v >> 8) as u8, (v >> 16) as u8, 255],
                    );
                }
            }
            frame
        };
        let first = build(0);
        let second = build(20);
        let mut stitcher =
            ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        assert_eq!(
            stitcher.push_frame(&second),
            ScrollAppend::Appended {
                shift: 20,
                total_height: 120
            }
        );
    }

    #[test]
    fn max_height_respects_memory_cap_for_wide_selections() {
        assert_eq!(max_scrollshot_height(1920, 1080), MAX_SCROLLSHOT_HEIGHT);
        let wide = max_scrollshot_height(7680, 2160);
        assert!(wide < MAX_SCROLLSHOT_HEIGHT);
        assert!((wide as usize) * 7680 * 4 <= MAX_SCROLLSHOT_BYTES);
        assert!(max_scrollshot_height(7680, 4000) >= 4000);
    }
}
