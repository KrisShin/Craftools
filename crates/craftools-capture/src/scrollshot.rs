//! 滚动长截图拼接：比较相邻两帧的纵向滚动位移，只把新出现在底部的行追加到结果图。
//!
//! 为什么采用手动滚动而不是程序合成滚轮：
//! - 不同应用对 `WM_MOUSEWHEEL` / `SendInput` 的响应不一致（Chromium、UWP、Java 应用与
//!   自定义滚动容器各有偏好），合成输入容易漏滚动或一次滚动超过一个视口；
//! - 用户手动滚动时由屏幕采集到的像素本身就是最终渲染结果，不依赖目标窗口的消息循环。
//!
//! 拼接算法：
//! - 每行计算 64 位哈希与「是否纯色行」标记；纯色空白行不参与匹配计数，避免大面积留白
//!   在多组位移下产生相同的错误匹配；
//! - 在 1..frame_height 内寻找位移 s，使旧帧 y+s 行与新帧 y 行在重叠区内有足够多的
//!   非纯色行哈希一致；固定页眉/页脚与闪烁光标只占少量行，不会破坏整体匹配；
//! - 成功后仅追加新帧底部 s 行；找不到重叠或超过最大高度时保持原结果不变，等待用户
//!   小幅滚动后重试。

/// 单张长截图允许的最大像素高度（与贴图窗口 16384 上限兼容）。
pub const MAX_SCROLLSHOT_HEIGHT: u32 = 16000;
/// 单张长截图的像素缓冲上限，避免 4K/8K 宽选区高度过大导致内存暴涨。
pub const MAX_SCROLLSHOT_BYTES: usize = 128 * 1024 * 1024;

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
    /// 两帧之间没有足够的可匹配重叠区（滚动过快或画面变化过大）。
    NoOverlap,
    /// 已达最大高度限制，结果保持不变。
    HeightLimit,
    /// 帧尺寸/字节长度不匹配。
    InvalidFrame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowSig {
    hash: u64,
    informative: bool,
}

fn row_signature(row: &[u8]) -> RowSig {
    if row.len() < 4 {
        return RowSig { hash: 0, informative: false };
    }
    let first = u32::from_ne_bytes([row[0], row[1], row[2], row[3]]);
    let mut uniform = true;
    let mut hash = 0xcbf29ce484222325u64;
    for chunk in row.chunks_exact(4) {
        let v = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        if v != first {
            uniform = false;
        }
        hash ^= v as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    RowSig {
        hash,
        informative: !uniform,
    }
}

fn frame_signatures(frame: &[u8], width: usize, height: usize) -> Vec<RowSig> {
    let row_bytes = width * 4;
    (0..height)
        .map(|y| {
            let off = y * row_bytes;
            row_signature(&frame[off..off + row_bytes])
        })
        .collect()
}

/// 在旧帧中寻找被滚动上去的位移：旧帧 `y + shift` 行对应新帧 `y` 行。
fn find_scroll_shift(old: &[RowSig], new: &[RowSig], height: usize) -> Option<u32> {
    if height < 4 || old.len() != height || new.len() != height {
        return None;
    }
    let min_overlap = (height / 12).max(12).min(height);
    let mut best: Option<(usize, usize)> = None;
    for shift in 1..height {
        let overlap = height - shift;
        if overlap < min_overlap {
            break;
        }
        let mut informative = 0usize;
        let mut matched = 0usize;
        for y in 0..overlap {
            let o = old[y + shift];
            let n = new[y];
            if !o.informative && !n.informative {
                continue;
            }
            informative += 1;
            if o.informative && n.informative && o.hash == n.hash {
                matched += 1;
            }
        }
        if informative == 0 {
            continue;
        }
        // 至少匹配 3 行且覆盖重叠区内一半以上的非纯色行，固定页眉/页脚与光标闪烁仍在容忍内。
        if matched < 3 || matched * 2 < informative {
            continue;
        }
        let better = match best {
            None => true,
            Some((best_shift, best_matched)) => {
                matched > best_matched || (matched == best_matched && shift < best_shift)
            }
        };
        if better {
            best = Some((shift, matched));
        }
    }
    best.map(|(shift, _)| shift as u32)
}

/// 维护长截图结果像素缓冲与上一帧行签名。
pub struct ScrollStitcher {
    width: u32,
    frame_height: u32,
    max_height: u32,
    data: Vec<u8>,
    total_height: u32,
    last_sigs: Vec<RowSig>,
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
        })
    }

    /// 尝试把新帧拼接到结果图底部。
    pub fn push_frame(&mut self, frame: &[u8]) -> ScrollAppend {
        let width = self.width as usize;
        let height = self.frame_height as usize;
        let expected = width.saturating_mul(height).saturating_mul(4);
        if frame.len() != expected {
            return ScrollAppend::InvalidFrame;
        }
        let new_sigs = frame_signatures(frame, width, height);
        if new_sigs == self.last_sigs {
            return ScrollAppend::Unchanged;
        }
        let Some(shift) = find_scroll_shift(&self.last_sigs, &new_sigs, height) else {
            return ScrollAppend::NoOverlap;
        };
        let Some(total_height) = self.total_height.checked_add(shift) else {
            return ScrollAppend::HeightLimit;
        };
        if total_height > self.max_height {
            return ScrollAppend::HeightLimit;
        }
        let row_bytes = width * 4;
        let src_start = (height - shift as usize) * row_bytes;
        let src_end = src_start + shift as usize * row_bytes;
        self.data.extend_from_slice(&frame[src_start..src_end]);
        self.total_height = total_height;
        self.last_sigs = new_sigs;
        ScrollAppend::Appended {
            shift,
            total_height,
        }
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
        let mut out = Vec::with_capacity(width * logical_rows.len() * 4);
        for logical in logical_rows {
            for x in 0..width {
                let v = logical
                    .wrapping_mul(2654435761)
                    .wrapping_add((x as u32).wrapping_mul(40503));
                out.extend_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8, 255]);
            }
        }
        out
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
            rows.extend(std::iter::repeat(999_999u32).take(header_rows));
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
    fn rejected_scroll_does_not_corrupt_state_and_can_retry_with_smaller_scroll() {
        let width = 12usize;
        let height = 80usize;
        let first = frame_from_rows(width, &(0..height as u32).collect::<Vec<_>>());
        let far = frame_from_rows(
            width,
            &(500..500 + height as u32).collect::<Vec<_>>(),
        );
        let near = frame_from_rows(
            width,
            &(12..12 + height as u32).collect::<Vec<_>>(),
        );
        let mut stitcher = ScrollStitcher::new(width as u32, height as u32, 1000, &first).unwrap();
        assert_eq!(stitcher.push_frame(&far), ScrollAppend::NoOverlap);
        assert_eq!(stitcher.total_height(), height as u32);
        assert_eq!(
            stitcher.push_frame(&near),
            ScrollAppend::Appended {
                shift: 12,
                total_height: 92
            }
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
    fn max_height_respects_memory_cap_for_wide_selections() {
        assert_eq!(max_scrollshot_height(1920, 1080), MAX_SCROLLSHOT_HEIGHT);
        let wide = max_scrollshot_height(7680, 2160);
        assert!(wide < MAX_SCROLLSHOT_HEIGHT);
        assert!((wide as usize) * 7680 * 4 <= MAX_SCROLLSHOT_BYTES);
        assert!(max_scrollshot_height(7680, 4000) >= 4000);
    }
}
