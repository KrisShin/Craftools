//! 纯数据图像缓冲（32 位 BGRA，自上而下）以及 PNG / DIB 的编解码。
//!
//! 这里不依赖 Win32，便于单元测试：
//! - `ImageBuf::encode_png` / `decode_png`：PNG 编解码；
//! - `ImageBuf::to_dib24` / `parse_dib`：剪贴板 CF_DIB 的生成与解析（24/32 位、自底向上/自顶向下、BI_BITFIELDS、8 位调色板）。

use anyhow::{anyhow, bail, Context, Result};

/// 32 位 BGRA 图像缓冲，行优先，自上而下，每像素 4 字节（B,G,R,A）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageBuf {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl ImageBuf {
    /// 用单一颜色填充的新图像。
    pub fn new_filled(width: u32, height: u32, bgra: [u8; 4]) -> Self {
        let len = (width as usize) * (height as usize) * 4;
        let mut data = vec![0u8; len];
        for px in data.chunks_exact_mut(4) {
            px.copy_from_slice(&bgra);
        }
        Self { width, height, data }
    }

    /// 校验尺寸与数据长度后构造。
    pub fn from_bgra(data: Vec<u8>, width: u32, height: u32) -> Result<Self> {
        if width == 0 || height == 0 {
            bail!("图片尺寸无效: {width}x{height}");
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| anyhow!("图片尺寸溢出: {width}x{height}"))?;
        if data.len() != expected {
            bail!("像素数据长度不匹配: 期望 {expected}，实际 {}", data.len());
        }
        Ok(Self { width, height, data })
    }

    /// 将所有像素的 alpha 置为 255。
    pub fn ensure_opaque(&mut self) {
        for px in self.data.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }

    /// 是否含有非不透明像素。
    pub fn has_transparency(&self) -> bool {
        self.data.chunks_exact(4).any(|px| px[3] != 255)
    }

    /// 将有透明度的像素与其 alpha 混合到白色背景上（GDI 绘制不支持逐像素 alpha）。
    pub fn flatten_on_white(&mut self) {
        for px in self.data.chunks_exact_mut(4) {
            let a = px[3] as u32;
            if a < 255 {
                for c in px.iter_mut().take(3) {
                    *c = ((*c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
                }
                px[3] = 255;
            }
        }
    }

    /// 裁剪子区域（越界返回 None）。
    pub fn crop(&self, x: i32, y: i32, w: i32, h: i32) -> Option<ImageBuf> {
        if w <= 0 || h <= 0 || x < 0 || y < 0 {
            return None;
        }
        let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
        if x + w > self.width as usize || y + h > self.height as usize {
            return None;
        }
        let src_stride = self.width as usize * 4;
        let row_bytes = w * 4;
        let mut data = vec![0u8; row_bytes * h];
        for row in 0..h {
            let src = (y + row) * src_stride + x * 4;
            let dst = row * row_bytes;
            data[dst..dst + row_bytes].copy_from_slice(&self.data[src..src + row_bytes]);
        }
        Some(ImageBuf { width: w as u32, height: h as u32, data })
    }

    /// 编码为 PNG（RGBA 8 位，保留 alpha）。
    pub fn encode_png(&self) -> Result<Vec<u8>> {
        let mut rgba = vec![0u8; self.data.len()];
        for (dst, src) in rgba.chunks_exact_mut(4).zip(self.data.chunks_exact(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        let mut out = Vec::with_capacity(rgba.len() / 4 + 1024);
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().context("PNG 头写入失败")?;
            writer.write_image_data(&rgba).context("PNG 数据写入失败")?;
            writer.finish().context("PNG 收尾失败")?;
        }
        Ok(out)
    }

    /// 生成 CF_DIB 数据：BITMAPINFOHEADER(40) + 24 位 BI_RGB 自底向上像素（每行 4 字节对齐）。
    pub fn to_dib24(&self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        let row_bytes = (w * 3 + 3) & !3;
        let mut out = vec![0u8; 40 + row_bytes * h];
        out[0..4].copy_from_slice(&40u32.to_le_bytes());
        out[4..8].copy_from_slice(&(self.width as i32).to_le_bytes());
        // 正高度表示自底向上
        out[8..12].copy_from_slice(&(self.height as i32).to_le_bytes());
        out[12..14].copy_from_slice(&1u16.to_le_bytes());
        out[14..16].copy_from_slice(&24u16.to_le_bytes());
        out[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
        out[20..24].copy_from_slice(&((row_bytes * h) as u32).to_le_bytes());
        for y in 0..h {
            let src_row = &self.data[y * w * 4..(y + 1) * w * 4];
            let dst_start = 40 + (h - 1 - y) * row_bytes;
            for x in 0..w {
                let s = x * 4;
                let d = dst_start + x * 3;
                out[d] = src_row[s];
                out[d + 1] = src_row[s + 1];
                out[d + 2] = src_row[s + 2];
            }
        }
        out
    }
}

fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn rd_i32(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let v = (pixel & mask) >> shift;
    if bits == 0 {
        0
    } else if bits >= 8 {
        ((v >> (bits - 8)) & 0xFF) as u8
    } else {
        let max = (1u64 << bits) - 1;
        ((v as u64 * 255 + max / 2) / max) as u8
    }
}

/// 解析剪贴板 DIB 数据（BITMAPINFOHEADER / V4 / V5）。
///
/// 支持：24/32 bpp BI_RGB、32 bpp BI_BITFIELDS（含 V4/V5 头部内掩码）、8 bpp 调色板；
/// 正高度（自底向上）与负高度（自顶向下）。
pub fn parse_dib(bytes: &[u8]) -> Result<ImageBuf> {
    if bytes.len() < 40 {
        bail!("DIB 数据过短（{} 字节）", bytes.len());
    }
    let header_size = rd_u32(bytes, 0) as usize;
    if header_size < 40 || header_size > bytes.len() {
        bail!("不支持的 DIB 头大小: {header_size}");
    }
    let width = rd_i32(bytes, 4);
    let height_raw = rd_i32(bytes, 8);
    let planes = rd_u16(bytes, 12);
    let bpp = rd_u16(bytes, 14);
    let compression = rd_u32(bytes, 16);
    let clr_used = rd_u32(bytes, 32) as usize;

    if planes != 1 {
        bail!("DIB 平面数无效: {planes}");
    }
    if !(1..=32768).contains(&width) {
        bail!("DIB 宽度无效: {width}");
    }
    let top_down = height_raw < 0;
    let height_i = height_raw.unsigned_abs();
    if !(1..=32768).contains(&height_i) {
        bail!("DIB 高度无效: {height_raw}");
    }
    let w = width as usize;
    let h = height_i as usize;

    const BI_RGB_C: u32 = 0;
    const BI_BITFIELDS_C: u32 = 3;

    let mut offset = header_size;
    let mut masks: Option<(u32, u32, u32, u32)> = None;
    let palette_count: usize;

    match bpp {
        24 | 32 => {
            if compression == BI_BITFIELDS_C {
                if header_size >= 52 {
                    // BITMAPV4HEADER / BITMAPV5HEADER 内含掩码
                    let r = rd_u32(bytes, 40);
                    let g = rd_u32(bytes, 44);
                    let b = rd_u32(bytes, 48);
                    let a = if header_size >= 56 { rd_u32(bytes, 52) } else { 0 };
                    masks = Some((r, g, b, a));
                } else {
                    // BITMAPINFOHEADER + 紧跟在头后的 3 个掩码
                    if bytes.len() < 52 {
                        bail!("DIB 位域掩码缺失");
                    }
                    masks = Some((rd_u32(bytes, 40), rd_u32(bytes, 44), rd_u32(bytes, 48), 0));
                    offset += 12;
                }
            } else if compression != BI_RGB_C {
                bail!("不支持的 DIB 压缩方式: {compression}");
            }
            palette_count = clr_used;
        }
        8 => {
            if compression != BI_RGB_C {
                bail!("不支持的 8 位 DIB 压缩方式: {compression}");
            }
            palette_count = if clr_used == 0 { 256 } else { clr_used.min(256) };
        }
        _ => bail!("不支持的 DIB 位深: {bpp}"),
    }

    let palette_bytes = palette_count
        .checked_mul(4)
        .ok_or_else(|| anyhow!("DIB 调色板尺寸溢出"))?;
    if bytes.len() < offset + palette_bytes {
        bail!("DIB 调色板数据不完整");
    }
    let palette = &bytes[offset..offset + palette_bytes];
    offset += palette_bytes;

    let stride = (w * bpp as usize).div_ceil(32) * 4;
    let data_len = stride.checked_mul(h).ok_or_else(|| anyhow!("DIB 像素尺寸溢出"))?;
    let need = offset.checked_add(data_len).ok_or_else(|| anyhow!("DIB 尺寸溢出"))?;
    if bytes.len() < need {
        bail!("DIB 像素数据不完整: 需要 {need} 字节，实际 {} 字节", bytes.len());
    }

    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let row = &bytes[offset + src_y * stride..offset + src_y * stride + stride];
        let dst = &mut out[y * w * 4..(y + 1) * w * 4];
        match bpp {
            24 => {
                for x in 0..w {
                    dst[x * 4] = row[x * 3];
                    dst[x * 4 + 1] = row[x * 3 + 1];
                    dst[x * 4 + 2] = row[x * 3 + 2];
                    dst[x * 4 + 3] = 255;
                }
            }
            32 => {
                if let Some((rm, gm, bm, am)) = masks {
                    for x in 0..w {
                        let p = rd_u32(row, x * 4);
                        dst[x * 4] = extract_channel(p, bm);
                        dst[x * 4 + 1] = extract_channel(p, gm);
                        dst[x * 4 + 2] = extract_channel(p, rm);
                        dst[x * 4 + 3] = if am == 0 { 255 } else { extract_channel(p, am) };
                    }
                } else {
                    for x in 0..w {
                        dst[x * 4..x * 4 + 4].copy_from_slice(&row[x * 4..x * 4 + 4]);
                    }
                }
            }
            8 => {
                let entries = palette.len() / 4;
                for x in 0..w {
                    let idx = row[x] as usize;
                    if idx < entries {
                        dst[x * 4] = palette[idx * 4];
                        dst[x * 4 + 1] = palette[idx * 4 + 1];
                        dst[x * 4 + 2] = palette[idx * 4 + 2];
                    }
                    dst[x * 4 + 3] = 255;
                }
            }
            _ => unreachable!(),
        }
    }

    // 32bpp BI_RGB 的 alpha 字节常常是 0（未使用）；全 0 时视为不透明。
    if bpp == 32
        && masks.map(|m| m.3 == 0).unwrap_or(true)
        && out.chunks_exact(4).all(|px| px[3] == 0)
    {
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }

    ImageBuf::from_bgra(out, width as u32, height_i)
}

/// 用 `image` crate 解码 PNG 为 BGRA。
pub fn decode_png(bytes: &[u8]) -> Result<ImageBuf> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).context("PNG 解码失败")?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let mut data = rgba.into_raw();
    for px in data.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    ImageBuf::from_bgra(data, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(w: u32, h: u32) -> ImageBuf {
        let mut img = ImageBuf::new_filled(w, h, [255, 255, 255, 255]);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                img.data[i] = (x * 37 + 11) as u8;
                img.data[i + 1] = (y * 53 + 7) as u8;
                img.data[i + 2] = (x * y + 3) as u8;
                img.data[i + 3] = 255;
            }
        }
        img
    }

    #[test]
    fn png_roundtrip_opaque() {
        let img = sample(13, 7);
        let png = img.encode_png().expect("encode png");
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let back = decode_png(&png).expect("decode png");
        assert_eq!(back, img);
    }

    #[test]
    fn png_roundtrip_alpha() {
        let mut img = sample(5, 3);
        img.data[3] = 128;
        img.data[7] = 0;
        let png = img.encode_png().expect("encode png");
        let back = decode_png(&png).expect("decode png");
        assert_eq!(back, img);
    }

    #[test]
    fn dib24_layout_and_roundtrip() {
        let img = sample(6, 4);
        let dib = img.to_dib24();
        // 头 40 字节 + 每行 (6*3=18 -> 20) * 4 行
        assert_eq!(dib.len(), 40 + 20 * 4);
        assert_eq!(rd_u32(&dib, 0), 40);
        assert_eq!(rd_i32(&dib, 4), 6);
        assert_eq!(rd_i32(&dib, 8), 4);
        assert_eq!(rd_u16(&dib, 12), 1);
        assert_eq!(rd_u16(&dib, 14), 24);
        // 自底向上：DIB 数据第一行是图像最后一行
        let last_row_first_px = 40;
        let src = ((3 * 6) * 4) as usize;
        assert_eq!(dib[last_row_first_px], img.data[src]);
        assert_eq!(dib[last_row_first_px + 1], img.data[src + 1]);
        assert_eq!(dib[last_row_first_px + 2], img.data[src + 2]);
        // 行尾填充为 0
        assert_eq!(&dib[40 + 18..40 + 20], &[0, 0]);
        let back = parse_dib(&dib).expect("parse dib");
        assert_eq!(back, img);
    }

    #[test]
    fn dib32_top_down_and_zero_alpha() {
        // 2x2 自顶向下 32bpp，alpha 全 0
        let mut dib = vec![0u8; 40 + 2 * 2 * 4];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&2i32.to_le_bytes());
        dib[8..12].copy_from_slice(&(-2i32).to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        // 第一行: px0 = B=1,G=2,R=3,A=0 ; px1 = B=4,G=5,R=6,A=0
        dib[40..44].copy_from_slice(&[1, 2, 3, 0]);
        dib[44..48].copy_from_slice(&[4, 5, 6, 0]);
        // 第二行: px0 = B=7,G=8,R=9,A=0 ; px1 = B=10,G=11,R=12,A=0
        dib[48..52].copy_from_slice(&[7, 8, 9, 0]);
        dib[52..56].copy_from_slice(&[10, 11, 12, 0]);
        let img = parse_dib(&dib).expect("parse 32 top-down");
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        assert_eq!(&img.data[0..4], &[1, 2, 3, 255]);
        assert_eq!(&img.data[8..12], &[7, 8, 9, 255]);
        assert_eq!(&img.data[12..16], &[10, 11, 12, 255]);
    }

    #[test]
    fn dib32_bitfields_v5() {
        // BITMAPV5HEADER (124 字节)，ABGR 掩码（R=0x000000FF 等），2x1 自顶向下
        let mut dib = vec![0u8; 124 + 2 * 4];
        dib[0..4].copy_from_slice(&124u32.to_le_bytes());
        dib[4..8].copy_from_slice(&2i32.to_le_bytes());
        dib[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        dib[40..44].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // R
        dib[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        dib[48..52].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // B
        dib[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // A
        // pixel0: R=10, G=20, B=30, A=255 => 0xFF1E140A
        dib[124..128].copy_from_slice(&0xFF1E_140Au32.to_le_bytes());
        // pixel1: 半透明
        dib[128..132].copy_from_slice(&0x801E_140Au32.to_le_bytes());
        let img = parse_dib(&dib).expect("parse bitfields");
        assert_eq!(&img.data[0..4], &[30, 20, 10, 255]);
        assert_eq!(&img.data[4..8], &[30, 20, 10, 128]);
    }

    #[test]
    fn dib_bottom_up_rows() {
        // 1x2 自底向上 24bpp：数据第一行对应图像最后一行
        let mut dib = vec![0u8; 40 + 2 * 4];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1i32.to_le_bytes());
        dib[8..12].copy_from_slice(&2i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        dib[40..43].copy_from_slice(&[9, 8, 7]); // 底部像素
        dib[44..47].copy_from_slice(&[3, 2, 1]); // 顶部像素
        let img = parse_dib(&dib).expect("parse bottom-up");
        assert_eq!(&img.data[0..4], &[3, 2, 1, 255]);
        assert_eq!(&img.data[4..8], &[9, 8, 7, 255]);
    }

    #[test]
    fn dib8_palette() {
        let mut dib = vec![0u8; 40 + 4 + 2 * 4];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&2i32.to_le_bytes());
        dib[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&8u16.to_le_bytes());
        dib[32..36].copy_from_slice(&2u32.to_le_bytes());
        // palette[0]=(10,20,30), palette[1]=(40,50,60)
        dib[40..44].copy_from_slice(&[10, 20, 30, 0]);
        dib[44..48].copy_from_slice(&[40, 50, 60, 0]);
        // 像素索引 1, 0 + 2 字节填充
        dib[48..52].copy_from_slice(&[1, 0, 0, 0]);
        let img = parse_dib(&dib).expect("parse 8bpp");
        assert_eq!(&img.data[0..4], &[40, 50, 60, 255]);
        assert_eq!(&img.data[4..8], &[10, 20, 30, 255]);
    }

    #[test]
    fn dib_rejects_bad_input() {
        assert!(parse_dib(&[]).is_err());
        assert!(parse_dib(&[0u8; 20]).is_err());
        let mut dib = vec![0u8; 64];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&100i32.to_le_bytes());
        dib[8..12].copy_from_slice(&100i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        assert!(parse_dib(&dib).is_err()); // 数据不足
        dib[12..14].copy_from_slice(&2u16.to_le_bytes());
        assert!(parse_dib(&dib).is_err()); // planes 无效
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&7u16.to_le_bytes());
        assert!(parse_dib(&dib).is_err()); // 不支持的位深
    }

    #[test]
    fn crop_and_flatten() {
        let img = sample(4, 3);
        let c = img.crop(1, 1, 2, 2).expect("crop");
        assert_eq!(c.width, 2);
        assert_eq!(c.height, 2);
        assert_eq!(&c.data[0..4], &img.data[20..24]);
        assert!(img.crop(3, 0, 2, 1).is_none());
        assert!(img.crop(0, 0, 0, 1).is_none());

        let mut t = ImageBuf::new_filled(1, 1, [0, 0, 0, 0]);
        t.flatten_on_white();
        assert_eq!(t.data, vec![255, 255, 255, 255]);
        let mut h = ImageBuf::new_filled(1, 1, [0, 0, 255, 128]);
        h.flatten_on_white();
        // 蓝色权重 1 - 128/255 = 127/255，混合白底后为 127；红色分量保持 255。
        assert_eq!(h.data[0], 127);
        assert_eq!(h.data[2], 255);
        assert_eq!(h.data[3], 255);
    }
}
