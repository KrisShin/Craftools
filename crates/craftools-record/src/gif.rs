//! 轻量 GIF89a 编码器：每帧使用局部调色板，跨帧只写入变化区域并合并静止帧。
//!
//! 为什么不直接用 `image::GifEncoder`：它每帧都把整幅画面交给 NeuQuant 重新量化，
//! 并强制以 Background 方式处置上一帧。录屏里大量静止区域（桌面、窗口背景）因此会
//! 在每一帧被重复编码，13 秒画面就能膨胀到数十 MB。这里改为：
//! - 与上一帧画布比较，只取确实变化的像素包围盒写成子矩形帧（GIF 默认 Do Not Dispose，
//!   未覆盖区域保留上一帧像素）；
//! - 连续静止帧不写帧数据，只累加上一帧的显示延迟；
//! - 调色板数量随导出画质分档（16/32/64/128/256），少色时 LZW 码宽从 8 位降到 4~7 位；
//! - 变化判定带容差并始终与“上次写出的画布”比较，既忽略 H.264 静止噪声又不会让缓慢
//!   漂移永远不刷新。
//!
//! LZW 编码器按 GIF 规范 LSB-first 打包，字典满 4096 项时插入 Clear Code 重置。

use std::io::Write;

const BIN_BITS: u32 = 5;
const BINS: usize = 1 << (BIN_BITS * 3); // 32 × 32 × 32 个 5-bit RGB 颜色桶
const MAX_CODES: usize = 4096;
const HASH_SIZE: usize = 8192;

/// 导出画质映射到的最大调色板颜色数；阈值落在 2 的幂上以真正缩短 LZW 码宽。
pub fn palette_colors_for_quality(quality: u8) -> usize {
    match quality {
        0..=20 => 16,
        21..=40 => 32,
        41..=60 => 64,
        61..=85 => 128,
        _ => 256,
    }
}

/// 变化判定容差：低于该通道差值的像素保持画布旧值，避免视频压缩噪声导致整帧重编码。
pub fn change_tolerance_for_quality(quality: u8) -> u8 {
    if quality >= 85 {
        4
    } else if quality >= 50 {
        6
    } else {
        10
    }
}

struct PendingFrame {
    left: u16,
    top: u16,
    width: u16,
    height: u16,
    palette: Vec<[u8; 3]>,
    indices: Vec<u8>,
    delay_cs: u16,
}

/// 流式 GIF 写出器；`push_frame` 接收完整画布 RGB（3 字节/像素，自上而下）。
pub struct GifWriter<W: Write> {
    out: W,
    width: usize,
    height: usize,
    palette_colors: usize,
    tolerance: u8,
    canvas: Vec<u8>,
    pending: Option<PendingFrame>,
    started: bool,
}

impl<W: Write> GifWriter<W> {
    pub fn new(out: W, width: u32, height: u32, quality: u8) -> std::io::Result<Self> {
        if width == 0 || height == 0 || width > u16::MAX as u32 || height > u16::MAX as u32 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "GIF 尺寸超出 16 位范围",
            ));
        }
        let mut out = out;
        out.write_all(b"GIF89a")?;
        out.write_all(&(width as u16).to_le_bytes())?;
        out.write_all(&(height as u16).to_le_bytes())?;
        // 无全局调色板（0x00）；颜色分辨率字段填 8 bit 的常见值 0x70，排序/表大小均为 0。
        out.write_all(&[0x70, 0, 0])?;
        // NETSCAPE2.0 无限循环扩展。
        out.write_all(b"\x21\xFF\x0BNETSCAPE2.0\x03\x01\x00\x00\x00")?;
        Ok(Self {
            out,
            width: width as usize,
            height: height as usize,
            palette_colors: palette_colors_for_quality(quality),
            tolerance: change_tolerance_for_quality(quality),
            canvas: vec![0u8; width as usize * height as usize * 3],
            pending: None,
            started: false,
        })
    }

    /// 写入一帧（RGB 缓冲长度必须为 width*height*3），`delay_cs` 单位为 1/100 秒。
    pub fn push_frame(&mut self, rgb: &[u8], delay_cs: u16) -> std::io::Result<()> {
        let expected = self.width * self.height * 3;
        if rgb.len() != expected {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "GIF 帧缓冲尺寸不匹配",
            ));
        }
        let delay_cs = delay_cs.max(1);
        if !self.started {
            self.started = true;
            self.canvas.copy_from_slice(rgb);
            let frame = self.build_frame(0, 0, self.width, self.height, rgb);
            self.pending = Some(PendingFrame { delay_cs, ..frame });
            return Ok(());
        }
        let Some((x0, y0, x1, y1)) = self.changed_bbox(rgb) else {
            if let Some(pending) = self.pending.as_mut() {
                pending.delay_cs = pending.delay_cs.saturating_add(delay_cs);
            }
            return Ok(());
        };
        let (left, top) = (x0, y0);
        let (fw, fh) = (x1 - x0 + 1, y1 - y0 + 1);
        let frame = self.build_frame(left, top, fw, fh, rgb);
        if let Some(pending) = self.pending.take() {
            self.write_pending(pending)?;
        }
        self.update_canvas_rect(rgb, left, top, fw, fh);
        self.pending = Some(PendingFrame { delay_cs, ..frame });
        Ok(())
    }

    /// 写出最后一帧与 GIF 尾部；至少已写入一帧。
    pub fn finish(mut self) -> std::io::Result<()> {
        if let Some(pending) = self.pending.take() {
            self.write_pending(pending)?;
        }
        self.out.write_all(&[0x3B])?;
        self.out.flush()
    }

    fn changed_bbox(&self, rgb: &[u8]) -> Option<(usize, usize, usize, usize)> {
        let tol = self.tolerance;
        let mut min_x = self.width;
        let mut min_y = self.height;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut found = false;
        for y in 0..self.height {
            let row = y * self.width * 3;
            let mut x = 0usize;
            while x < self.width {
                let i = row + x * 3;
                let d = rgb[i].abs_diff(self.canvas[i]);
                let d = d.max(rgb[i + 1].abs_diff(self.canvas[i + 1]));
                let d = d.max(rgb[i + 2].abs_diff(self.canvas[i + 2]));
                if d > tol {
                    found = true;
                    if x < min_x {
                        min_x = x;
                    }
                    if x > max_x {
                        max_x = x;
                    }
                    if y < min_y {
                        min_y = y;
                    }
                    if y > max_y {
                        max_y = y;
                    }
                }
                x += 1;
            }
        }
        found.then_some((min_x, min_y, max_x, max_y))
    }

    fn update_canvas_rect(&mut self, rgb: &[u8], left: usize, top: usize, w: usize, h: usize) {
        let row_bytes = w * 3;
        for y in top..top + h {
            let off = (y * self.width + left) * 3;
            self.canvas[off..off + row_bytes].copy_from_slice(&rgb[off..off + row_bytes]);
        }
    }

    fn build_frame(
        &self,
        left: usize,
        top: usize,
        w: usize,
        h: usize,
        rgb: &[u8],
    ) -> PendingFrame {
        let (palette, lut) = build_palette(rgb, self.width, left, top, w, h, self.palette_colors);
        let mut indices = Vec::with_capacity(w * h);
        for y in top..top + h {
            let base = (y * self.width + left) * 3;
            for x in 0..w {
                let i = base + x * 3;
                let bin = color_bin(rgb[i], rgb[i + 1], rgb[i + 2]) as usize;
                let idx = lut[bin];
                indices.push(if idx == u16::MAX { 0 } else { idx as u8 });
            }
        }
        PendingFrame {
            left: left as u16,
            top: top as u16,
            width: w as u16,
            height: h as u16,
            palette,
            indices,
            delay_cs: 1,
        }
    }

    fn write_pending(&mut self, frame: PendingFrame) -> std::io::Result<()> {
        // Graphic Control Extension：处置方式 1（Do Not Dispose），不透明，无用户输入。
        self.out.write_all(&[0x21, 0xF9, 0x04, 0x04])?;
        self.out.write_all(&frame.delay_cs.to_le_bytes())?;
        self.out.write_all(&[0x00, 0x00])?;

        // 局部调色板位数：2 色→1 位表（2 项），3~4 色→2 位，依次类推。
        let table_bits = palette_table_bits(frame.palette.len());
        let packed = 0x80 | (table_bits - 1);
        self.out.write_all(&[0x2C])?;
        self.out.write_all(&frame.left.to_le_bytes())?;
        self.out.write_all(&frame.top.to_le_bytes())?;
        self.out.write_all(&frame.width.to_le_bytes())?;
        self.out.write_all(&frame.height.to_le_bytes())?;
        self.out.write_all(&[packed])?;

        let table_len = 1usize << table_bits;
        let mut table = vec![0u8; table_len * 3];
        for (i, c) in frame.palette.iter().enumerate() {
            table[i * 3..i * 3 + 3].copy_from_slice(c);
        }
        self.out.write_all(&table)?;

        let min_code_size = table_bits.max(2);
        let compressed = lzw_encode(&frame.indices, min_code_size);
        self.out.write_all(&[min_code_size])?;
        let mut chunks = compressed.chunks(255);
        for chunk in &mut chunks {
            self.out.write_all(&[chunk.len() as u8])?;
            self.out.write_all(chunk)?;
        }
        self.out.write_all(&[0x00])
    }
}

fn palette_table_bits(colors: usize) -> u8 {
    let colors = colors.max(2);
    let mut bits = 1u8;
    while (1usize << bits) < colors && bits < 8 {
        bits += 1;
    }
    bits
}

fn color_bin(r: u8, g: u8, b: u8) -> u16 {
    let rb = (r >> (8 - BIN_BITS)) as u16;
    let gb = (g >> (8 - BIN_BITS)) as u16;
    let bb = (b >> (8 - BIN_BITS)) as u16;
    (rb << (BIN_BITS * 2)) | (gb << BIN_BITS) | bb
}

struct ColorBox {
    bins: Vec<u16>,
    count: u64,
}

fn box_channel_range(bins: &[u16], shift: u32) -> u8 {
    let mut lo = 31u8;
    let mut hi = 0u8;
    for &bin in bins {
        let v = ((bin >> shift) & 31) as u8;
        if v < lo {
            lo = v;
        }
        if v > hi {
            hi = v;
        }
    }
    hi - lo
}

fn box_score(b: &ColorBox) -> u64 {
    let r = box_channel_range(&b.bins, 10) as u64;
    let g = box_channel_range(&b.bins, 5) as u64;
    let bl = box_channel_range(&b.bins, 0) as u64;
    b.count.saturating_mul(r.max(g).max(bl))
}

/// 5-bit 直方图 + 加权中位切分（median cut）构建调色板，并返回颜色桶 → 索引查找表。
fn build_palette(
    rgb: &[u8],
    stride_w: usize,
    left: usize,
    top: usize,
    w: usize,
    h: usize,
    max_colors: usize,
) -> (Vec<[u8; 3]>, Vec<u16>) {
    let mut counts = vec![0u32; BINS];
    let mut sum_r = vec![0u32; BINS];
    let mut sum_g = vec![0u32; BINS];
    let mut sum_b = vec![0u32; BINS];
    let mut used: Vec<u16> = Vec::new();
    for y in top..top + h {
        let base = (y * stride_w + left) * 3;
        for x in 0..w {
            let i = base + x * 3;
            let (r, g, b) = (rgb[i], rgb[i + 1], rgb[i + 2]);
            let bin = color_bin(r, g, b) as usize;
            if counts[bin] == 0 {
                used.push(bin as u16);
            }
            counts[bin] += 1;
            sum_r[bin] += r as u32;
            sum_g[bin] += g as u32;
            sum_b[bin] += b as u32;
        }
    }
    let total: u64 = used.iter().map(|&b| counts[b as usize] as u64).sum();
    let mut boxes = vec![ColorBox {
        bins: used,
        count: total,
    }];

    while boxes.len() < max_colors.max(2) {
        let mut best: Option<(usize, u64)> = None;
        for (i, b) in boxes.iter().enumerate() {
            if b.bins.len() < 2 {
                continue;
            }
            let score = box_score(b);
            if best.map(|(_, s)| score > s).unwrap_or(true) {
                best = Some((i, score));
            }
        }
        let Some((idx, _)) = best else {
            break;
        };
        let mut b = boxes.swap_remove(idx);
        let rr = box_channel_range(&b.bins, 10);
        let gg = box_channel_range(&b.bins, 5);
        let bb = box_channel_range(&b.bins, 0);
        let shift = if rr >= gg && rr >= bb {
            10
        } else if gg >= bb {
            5
        } else {
            0
        };
        b.bins.sort_unstable_by_key(|&bin| (bin >> shift) & 31);
        let mut acc = 0u64;
        let mut split = b.bins.len() - 1;
        for (i, &bin) in b.bins.iter().enumerate() {
            acc += counts[bin as usize] as u64;
            if acc * 2 >= b.count {
                split = if i + 1 < b.bins.len() { i + 1 } else { b.bins.len() - 1 };
                break;
            }
        }
        split = split.max(1);
        let right_bins = b.bins.split_off(split);
        let left_count: u64 = b
            .bins
            .iter()
            .map(|&bin| counts[bin as usize] as u64)
            .sum();
        let right_count = b.count.saturating_sub(left_count);
        boxes.push(ColorBox {
            bins: b.bins,
            count: left_count,
        });
        boxes.push(ColorBox {
            bins: right_bins,
            count: right_count,
        });
    }

    let mut palette = Vec::with_capacity(boxes.len());
    let mut lut = vec![u16::MAX; BINS];
    for (idx, b) in boxes.iter().enumerate() {
        let mut sr = 0u64;
        let mut sg = 0u64;
        let mut sb = 0u64;
        for &bin in &b.bins {
            sr += sum_r[bin as usize] as u64;
            sg += sum_g[bin as usize] as u64;
            sb += sum_b[bin as usize] as u64;
            lut[bin as usize] = idx as u16;
        }
        let count = b.count.max(1);
        palette.push([
            (sr / count).min(255) as u8,
            (sg / count).min(255) as u8,
            (sb / count).min(255) as u8,
        ]);
    }
    if palette.is_empty() {
        palette.push([0, 0, 0]);
    }
    (palette, lut)
}

// ---------------------------------------------------------------------------
// GIF LZW：字典容量 4096，码宽随字典增长从 min_code_size+1 增至 12。
// ---------------------------------------------------------------------------

struct LzwTable {
    keys: Vec<u32>,
    vals: Vec<u16>,
}

impl LzwTable {
    fn new() -> Self {
        Self {
            keys: vec![u32::MAX; HASH_SIZE],
            vals: vec![0; HASH_SIZE],
        }
    }

    fn clear(&mut self) {
        self.keys.fill(u32::MAX);
    }

    fn get(&self, key: u32) -> Option<u16> {
        let mut slot = hash_key(key) & (HASH_SIZE - 1);
        loop {
            let k = self.keys[slot];
            if k == key {
                return Some(self.vals[slot]);
            }
            if k == u32::MAX {
                return None;
            }
            slot = (slot + 1) & (HASH_SIZE - 1);
        }
    }

    fn insert(&mut self, key: u32, val: u16) {
        let mut slot = hash_key(key) & (HASH_SIZE - 1);
        while self.keys[slot] != u32::MAX && self.keys[slot] != key {
            slot = (slot + 1) & (HASH_SIZE - 1);
        }
        self.keys[slot] = key;
        self.vals[slot] = val;
    }
}

fn hash_key(key: u32) -> usize {
    (key.wrapping_mul(2654435761) >> 13) as usize
}

struct BitWriter {
    bytes: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            acc: 0,
            bits: 0,
        }
    }

    fn write(&mut self, code: u16, code_size: u8) {
        self.acc |= (code as u64) << self.bits;
        self.bits += code_size as u32;
        while self.bits >= 8 {
            self.bytes.push((self.acc & 0xFF) as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.acc & 0xFF) as u8);
        }
        self.bytes
    }
}

fn lzw_encode(indices: &[u8], min_code_size: u8) -> Vec<u8> {
    let clear_code = 1u16 << min_code_size;
    let end_code = clear_code + 1;
    let mut next_code = end_code + 1;
    let mut code_size = min_code_size + 1;
    let mut bw = BitWriter::new();
    let mut table = LzwTable::new();
    bw.write(clear_code, code_size);
    if indices.is_empty() {
        bw.write(end_code, code_size);
        return bw.finish();
    }
    let mut prefix = indices[0] as u16;
    for &byte in &indices[1..] {
        let key = ((prefix as u32) << 8) | byte as u32;
        if let Some(found) = table.get(key) {
            prefix = found;
            continue;
        }
        bw.write(prefix, code_size);
        if next_code < MAX_CODES as u16 {
            table.insert(key, next_code);
            next_code += 1;
            if next_code as usize > (1usize << code_size) && code_size < 12 {
                code_size += 1;
            }
        } else {
            bw.write(clear_code, code_size);
            table.clear();
            next_code = end_code + 1;
            code_size = min_code_size + 1;
        }
        prefix = byte as u16;
    }
    bw.write(prefix, code_size);
    // 解码器读到最后一个数据码后还会补一条字典项，再读结束码；因此按与 weezl
    // 相同的“提前一位”条件，在结束码输出前判断是否需要加宽码宽。
    if next_code as usize > ((1usize << code_size) - 1) && code_size < 12 {
        code_size += 1;
    }
    bw.write(end_code, code_size);
    bw.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifDecoder;
    use image::AnimationDecoder;

    fn decode_frames(bytes: &[u8]) -> Vec<image::Frame> {
        let decoder = GifDecoder::new(std::io::Cursor::new(bytes.to_vec())).expect("gif decoder");
        decoder.into_frames().collect_frames().expect("decode frames")
    }

    #[test]
    fn static_frames_are_merged_into_a_single_small_frame() {
        let (w, h) = (32u32, 24u32);
        let rgb = vec![200u8; (w * h * 3) as usize];
        let mut out = Vec::new();
        {
            let mut enc = GifWriter::new(&mut out, w, h, 75).unwrap();
            for _ in 0..10 {
                enc.push_frame(&rgb, 8).unwrap();
            }
            enc.finish().unwrap();
        }
        let frames = decode_frames(&out);
        assert_eq!(frames.len(), 1, "unchanged frames should be merged");
        let (num, den) = frames[0].delay().numer_denom_ms();
        assert!(num * 1000 / den >= 750, "delay should accumulate, got {num}/{den}");
        assert!(out.len() < 200, "static gif should stay tiny, got {}", out.len());
    }

    #[test]
    fn changed_block_is_written_as_subrect_and_keeps_previous_pixels() {
        let (w, h) = (64u32, 48u32);
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for px in rgb.as_chunks_mut::<3>().0 {
            px.copy_from_slice(&[255, 0, 0]);
        }
        let mut out = Vec::new();
        {
            let mut enc = GifWriter::new(&mut out, w, h, 100).unwrap();
            enc.push_frame(&rgb, 5).unwrap();
            // 只改动 (10..20, 8..18) 的蓝色方块。
            for y in 8..18 {
                for x in 10..20 {
                    let i = ((y * w + x) * 3) as usize;
                    rgb[i..i + 3].copy_from_slice(&[0, 0, 255]);
                }
            }
            enc.push_frame(&rgb, 5).unwrap();
            enc.finish().unwrap();
        }
        let frames = decode_frames(&out);
        assert_eq!(frames.len(), 2);
        // 解码器会把子矩形帧合成到完整画布上：变化块为蓝色，其余保持首帧红色。
        assert_eq!(frames[0].buffer().dimensions(), (w, h));
        assert_eq!(frames[1].buffer().dimensions(), (w, h));
        assert_eq!(frames[1].buffer().get_pixel(10, 8).0, [0, 0, 255, 255]);
        assert_eq!(frames[1].buffer().get_pixel(19, 17).0, [0, 0, 255, 255]);
        assert_eq!(frames[1].buffer().get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(frames[1].buffer().get_pixel(20, 8).0, [255, 0, 0, 255]);
        // 第二帧的 Image Descriptor 应只写入变化包围盒 (left=10, top=8, 10×10)。
        let descriptor = [0x2C, 10, 0, 8, 0, 10, 0, 10, 0];
        assert!(
            out.windows(descriptor.len()).any(|w| w == descriptor),
            "changed frame should be encoded as a 10x10 sub-rectangle"
        );
    }

    #[test]
    fn many_distinct_colors_round_trip_through_gif_decoder() {
        let (w, h) = (96u32, 64u32);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 255 / w) as u8) & 0xF8;
                let g = ((y * 255 / h) as u8) & 0xF8;
                let b = (((x + y) * 3 % 256) as u8) & 0xC0;
                rgb.extend_from_slice(&[r, g, b]);
            }
        }
        let mut out = Vec::new();
        {
            let mut enc = GifWriter::new(&mut out, w, h, 75).unwrap();
            enc.push_frame(&rgb, 10).unwrap();
            enc.finish().unwrap();
        }
        let frames = decode_frames(&out);
        assert_eq!(frames.len(), 1);
        let img = frames[0].buffer();
        assert_eq!(img.dimensions(), (w, h));
        let src = image::RgbImage::from_raw(w, h, rgb).unwrap();
        let mut max_err = 0i32;
        for y in (0..h).step_by(7) {
            for x in (0..w).step_by(7) {
                let a = src.get_pixel(x, y);
                let b = img.get_pixel(x, y);
                for c in 0..3 {
                    max_err = max_err.max((a[c] as i32 - b[c] as i32).abs());
                }
            }
        }
        assert!(max_err <= 64, "quantization error too high: {max_err}");
    }

    #[test]
    fn large_random_frame_round_trips_with_lzw_dictionary_reset() {
        let (w, h) = (160u32, 120u32);
        let mut state = 0x1234_5678u32;
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for _ in 0..(w * h) {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let r = (state >> 24) as u8;
            let g = (state >> 16) as u8;
            let b = (state >> 8) as u8;
            rgb.extend_from_slice(&[r, g, b]);
        }
        let mut out = Vec::new();
        {
            let mut enc = GifWriter::new(&mut out, w, h, 100).unwrap();
            enc.push_frame(&rgb, 10).unwrap();
            enc.finish().unwrap();
        }
        let frames = decode_frames(&out);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].buffer().dimensions(), (w, h));
        // 解码必须完整输出全部像素且无错误。
        assert!(out.len() > 1000);
    }

    #[test]
    fn quality_tiers_map_to_power_of_two_palette_sizes() {
        assert_eq!(palette_colors_for_quality(10), 16);
        assert_eq!(palette_colors_for_quality(30), 32);
        assert_eq!(palette_colors_for_quality(50), 64);
        assert_eq!(palette_colors_for_quality(75), 128);
        assert_eq!(palette_colors_for_quality(95), 256);
    }
}
