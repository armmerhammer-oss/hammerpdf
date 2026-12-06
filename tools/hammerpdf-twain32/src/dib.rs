use std::io::Cursor;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const MAX_DIB_SIDE: u32 = 32_768;
const MAX_DIB_PIXELS: u64 = 250_000_000;

/// Encoded PNG output from a Windows DIB buffer.
pub struct EncodedDib {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub dpi: f64,
}

struct DibHeader {
    width: u32,
    height: u32,
    top_down: bool,
    bit_count: u16,
    masks: [u32; 3],
    palette_offset: usize,
    palette_entries: usize,
    pixel_offset: usize,
    stride: usize,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
}

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, String> {
    let slice = buf.get(off..off + 2).ok_or_else(|| "truncated DIB header (u16)".to_owned())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let slice = buf.get(off..off + 4).ok_or_else(|| "truncated DIB header (u32)".to_owned())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(buf: &[u8], off: usize) -> Result<i32, String> {
    let slice = buf.get(off..off + 4).ok_or_else(|| "truncated DIB header (i32)".to_owned())?;
    Ok(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_dib_header(dib: &[u8]) -> Result<DibHeader, String> {
    if dib.len() < 40 {
        return Err("DIB buffer smaller than BITMAPINFOHEADER (40 bytes)".into());
    }
    let bi_size = read_u32_le(dib, 0)? as usize;
    if !matches!(bi_size, 40 | 52 | 56 | 108 | 124) || bi_size > dib.len() {
        return Err(format!("unsupported DIB header size: {bi_size}"));
    }

    let width_i32 = read_i32_le(dib, 4)?;
    let height_i32 = read_i32_le(dib, 8)?;
    if width_i32 <= 0 || height_i32 == 0 {
        return Err(format!("invalid DIB dimensions: {width_i32}x{height_i32}"));
    }
    let width = width_i32 as u32;
    let top_down = height_i32 < 0;
    let height = height_i32.unsigned_abs();
    if width > MAX_DIB_SIDE || height > MAX_DIB_SIDE || u64::from(width) * u64::from(height) > MAX_DIB_PIXELS {
        return Err(format!("DIB dimensions exceed safe limits: {width}x{height}"));
    }

    let planes = read_u16_le(dib, 12)?;
    if planes != 1 {
        return Err(format!("unsupported DIB plane count: {planes}"));
    }
    let bit_count = read_u16_le(dib, 14)?;
    if !matches!(bit_count, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(format!("unsupported DIB bit depth: {bit_count}"));
    }
    let compression = read_u32_le(dib, 16)?;
    if !(compression == BI_RGB || (compression == BI_BITFIELDS && matches!(bit_count, 16 | 32))) {
        return Err(format!("unsupported DIB compression mode: {compression}"));
    }

    let x_pels_per_meter = read_i32_le(dib, 24)?;
    let y_pels_per_meter = read_i32_le(dib, 28)?;
    let clr_used = read_u32_le(dib, 32)? as usize;

    let (masks, palette_offset) = if compression == BI_BITFIELDS {
        let mask_off = 40usize;
        let masks = [read_u32_le(dib, mask_off)?, read_u32_le(dib, mask_off + 4)?, read_u32_le(dib, mask_off + 8)?];
        let pal_off = if bi_size == 40 { 52 } else { bi_size };
        (masks, pal_off)
    } else {
        let masks = if bit_count == 16 { [0x7C00, 0x03E0, 0x001F] } else { [0x00FF_0000, 0x0000_FF00, 0x0000_00FF] };
        (masks, bi_size)
    };

    let palette_entries = if clr_used != 0 {
        clr_used
    } else if bit_count <= 8 {
        1usize << bit_count
    } else {
        0
    };
    if bit_count <= 8 && palette_entries > 256 {
        return Err(format!("invalid DIB palette size: {palette_entries}"));
    }

    let palette_bytes = palette_entries.checked_mul(4).ok_or_else(|| "palette size overflow".to_owned())?;
    let pixel_offset = palette_offset.checked_add(palette_bytes).ok_or_else(|| "pixel offset overflow".to_owned())?;
    let row_bits = (width as usize).checked_mul(bit_count as usize).ok_or_else(|| "row bit count overflow".to_owned())?;
    let stride = row_bits.div_ceil(32).checked_mul(4).ok_or_else(|| "DIB stride overflow".to_owned())?;
    let data_bytes = stride.checked_mul(height as usize).ok_or_else(|| "DIB pixel buffer size overflow".to_owned())?;
    let total_needed = pixel_offset.checked_add(data_bytes).ok_or_else(|| "DIB total size overflow".to_owned())?;
    if dib.len() < total_needed {
        return Err(format!("DIB data truncated: got {} bytes, expected at least {total_needed}", dib.len()));
    }

    Ok(DibHeader {
        width,
        height,
        top_down,
        bit_count,
        masks,
        palette_offset,
        palette_entries,
        pixel_offset,
        stride,
        x_pels_per_meter,
        y_pels_per_meter,
    })
}

fn read_palette(dib: &[u8], hdr: &DibHeader) -> Vec<[u8; 3]> {
    let mut palette = Vec::with_capacity(hdr.palette_entries);
    for i in 0..hdr.palette_entries {
        let off = hdr.palette_offset + i * 4;
        if let Some(q) = dib.get(off..off + 4) {
            // DIB RGBQUAD is [B, G, R, Reserved]
            palette.push([q[2], q[1], q[0]]);
        }
    }
    palette
}

fn dib_row<'a>(dib: &'a [u8], hdr: &DibHeader, y: u32) -> &'a [u8] {
    let src_row = if hdr.top_down { y as usize } else { (hdr.height - 1 - y) as usize };
    let start = hdr.pixel_offset + src_row * hdr.stride;
    &dib[start..start + hdr.stride]
}

fn extract_channel(val: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let shifted = (val & mask) >> shift;
    let bits = (mask >> shift).count_ones();
    if bits >= 8 {
        (shifted >> (bits - 8)) as u8
    } else {
        let max_val = (1u32 << bits) - 1;
        ((u64::from(shifted) * 255 + u64::from(max_val) / 2) / u64::from(max_val)) as u8
    }
}

fn resolve_ppm(dpi: f64, fallback_dpi: f64, hdr: &DibHeader) -> (Option<(u32, u32)>, f64) {
    if dpi.is_finite() && dpi > 0.0 {
        let ppm = (dpi / 0.0254).round().clamp(1.0, u32::MAX as f64) as u32;
        return (Some((ppm, ppm)), dpi);
    }
    if hdr.x_pels_per_meter > 0 && hdr.y_pels_per_meter > 0 {
        let xppm = hdr.x_pels_per_meter as u32;
        let yppm = hdr.y_pels_per_meter as u32;
        let eff_dpi = f64::from(xppm) * 0.0254;
        return (Some((xppm, yppm)), eff_dpi);
    }
    if fallback_dpi.is_finite() && fallback_dpi > 0.0 {
        let ppm = (fallback_dpi / 0.0254).round().clamp(1.0, u32::MAX as f64) as u32;
        return (Some((ppm, ppm)), fallback_dpi);
    }
    (None, 300.0)
}

fn encode_png_buffer(
    width: u32,
    height: u32,
    color: png::ColorType,
    depth: png::BitDepth,
    ppm: Option<(u32, u32)>,
    raw: &[u8],
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(Cursor::new(&mut out), width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        encoder.set_compression(png::Compression::Fast);
        if let Some((xppu, yppu)) = ppm {
            encoder.set_pixel_dims(Some(png::PixelDimensions { xppu, yppu, unit: png::Unit::Meter }));
        }
        let mut writer = encoder.write_header().map_err(|e| format!("PNG header error: {e}"))?;
        writer.write_image_data(raw).map_err(|e| format!("PNG write error: {e}"))?;
    }
    Ok(out)
}

fn encode_1bit(dib: &[u8], hdr: &DibHeader, palette: &[[u8; 3]], ppm: Option<(u32, u32)>) -> Result<Vec<u8>, String> {
    let c0 = palette.first().copied().unwrap_or([0, 0, 0]);
    let c1 = palette.get(1).copied().unwrap_or([255, 255, 255]);
    let bw_normal = c0 == [0, 0, 0] && c1 == [255, 255, 255];
    let bw_inverted = c0 == [255, 255, 255] && c1 == [0, 0, 0];

    if bw_normal || bw_inverted {
        let row_bytes = (hdr.width as usize).div_ceil(8);
        let mut packed = Vec::with_capacity(row_bytes * hdr.height as usize);
        for y in 0..hdr.height {
            let row = &dib_row(dib, hdr, y)[..row_bytes];
            if bw_inverted {
                packed.extend(row.iter().map(|b| !b));
            } else {
                packed.extend_from_slice(row);
            }
        }
        return encode_png_buffer(hdr.width, hdr.height, png::ColorType::Grayscale, png::BitDepth::One, ppm, &packed);
    }

    let mut rgb = Vec::with_capacity(hdr.width as usize * hdr.height as usize * 3);
    for y in 0..hdr.height {
        let row = dib_row(dib, hdr, y);
        for x in 0..hdr.width as usize {
            let bit = (row[x / 8] >> (7 - (x % 8))) & 1;
            let c = if bit == 0 { c0 } else { c1 };
            rgb.extend_from_slice(&c);
        }
    }
    encode_png_buffer(hdr.width, hdr.height, png::ColorType::Rgb, png::BitDepth::Eight, ppm, &rgb)
}

fn encode_indexed_4_or_8(dib: &[u8], hdr: &DibHeader, palette: &[[u8; 3]], ppm: Option<(u32, u32)>) -> Result<Vec<u8>, String> {
    let is_gray = !palette.is_empty() && palette.iter().all(|c| c[0] == c[1] && c[1] == c[2]);
    let w = hdr.width as usize;
    let h = hdr.height as usize;

    if is_gray {
        let mut gray = Vec::with_capacity(w * h);
        for y in 0..hdr.height {
            let row = dib_row(dib, hdr, y);
            for x in 0..w {
                let idx = if hdr.bit_count == 4 {
                    if x % 2 == 0 { (row[x / 2] >> 4) as usize } else { (row[x / 2] & 0x0F) as usize }
                } else {
                    row[x] as usize
                };
                gray.push(palette.get(idx).map_or(idx as u8, |c| c[0]));
            }
        }
        return encode_png_buffer(hdr.width, hdr.height, png::ColorType::Grayscale, png::BitDepth::Eight, ppm, &gray);
    }

    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..hdr.height {
        let row = dib_row(dib, hdr, y);
        for x in 0..w {
            let idx =
                if hdr.bit_count == 4 { if x % 2 == 0 { (row[x / 2] >> 4) as usize } else { (row[x / 2] & 0x0F) as usize } } else { row[x] as usize };
            let c = palette.get(idx).copied().unwrap_or([idx as u8, idx as u8, idx as u8]);
            rgb.extend_from_slice(&c);
        }
    }
    encode_png_buffer(hdr.width, hdr.height, png::ColorType::Rgb, png::BitDepth::Eight, ppm, &rgb)
}

fn encode_truecolor(dib: &[u8], hdr: &DibHeader, ppm: Option<(u32, u32)>) -> Result<Vec<u8>, String> {
    let w = hdr.width as usize;
    let h = hdr.height as usize;
    let mut rgb = Vec::with_capacity(w * h * 3);

    for y in 0..hdr.height {
        let row = dib_row(dib, hdr, y);
        match hdr.bit_count {
            16 => {
                for x in 0..w {
                    let px = u32::from(u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]));
                    rgb.push(extract_channel(px, hdr.masks[0]));
                    rgb.push(extract_channel(px, hdr.masks[1]));
                    rgb.push(extract_channel(px, hdr.masks[2]));
                }
            }
            24 => {
                for x in 0..w {
                    let off = x * 3;
                    rgb.push(row[off + 2]);
                    rgb.push(row[off + 1]);
                    rgb.push(row[off]);
                }
            }
            32 => {
                for x in 0..w {
                    let off = x * 4;
                    let px = u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]]);
                    rgb.push(extract_channel(px, hdr.masks[0]));
                    rgb.push(extract_channel(px, hdr.masks[1]));
                    rgb.push(extract_channel(px, hdr.masks[2]));
                }
            }
            other => return Err(format!("unexpected bit depth in truecolor encoder: {other}")),
        }
    }
    encode_png_buffer(hdr.width, hdr.height, png::ColorType::Rgb, png::BitDepth::Eight, ppm, &rgb)
}

/// Converts a raw Windows DIB (`BITMAPINFOHEADER` + optional palette + pixel bits) to PNG bytes.
pub fn dib_to_png_with_fallback(dib: &[u8], dpi: f64, fallback_dpi: f64) -> Result<EncodedDib, String> {
    let hdr = parse_dib_header(dib)?;
    let palette = read_palette(dib, &hdr);
    let (ppm, eff_dpi) = resolve_ppm(dpi, fallback_dpi, &hdr);

    let png_bytes = match hdr.bit_count {
        1 => encode_1bit(dib, &hdr, &palette, ppm)?,
        4 | 8 => encode_indexed_4_or_8(dib, &hdr, &palette, ppm)?,
        16 | 24 | 32 => encode_truecolor(dib, &hdr, ppm)?,
        other => return Err(format!("unsupported DIB bit depth: {other}")),
    };

    Ok(EncodedDib { png_bytes, width: hdr.width, height: hdr.height, dpi: eff_dpi })
}

/// Converts a raw Windows DIB (`BITMAPINFOHEADER` + optional palette + pixel bits) to PNG bytes.
#[cfg(test)]
pub fn dib_to_png(dib: &[u8], dpi: f64) -> Result<EncodedDib, String> {
    dib_to_png_with_fallback(dib, dpi, 300.0)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::dib_to_png;

    fn make_24bit_bottom_up_dib(width: u32, height: u32) -> Vec<u8> {
        let row_bytes = width as usize * 3;
        let stride = (row_bytes + 3) & !3;
        let pixel_size = stride * height as usize;
        let mut dib = Vec::with_capacity(40 + pixel_size);
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
        dib.extend_from_slice(&(height as i32).to_le_bytes()); // biHeight > 0 => bottom-up
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&24u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
        dib.extend_from_slice(&(pixel_size as u32).to_le_bytes()); // biSizeImage
        dib.extend_from_slice(&11811i32.to_le_bytes()); // biXPelsPerMeter (~300 DPI)
        dib.extend_from_slice(&11811i32.to_le_bytes()); // biYPelsPerMeter
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

        // Row 0 in memory is bottom row (y = height - 1): blue [255, 0, 0] in BGR => RGB [0, 0, 255].
        // Top row (y = 0, last in memory): red [0, 0, 255] in BGR => RGB [255, 0, 0].
        for mem_row in 0..height as usize {
            let mut row = vec![0u8; stride];
            let (b, g, r) = if mem_row == 0 { (255, 0, 0) } else { (0, 0, 255) };
            for x in 0..width as usize {
                row[x * 3] = b;
                row[x * 3 + 1] = g;
                row[x * 3 + 2] = r;
            }
            dib.extend_from_slice(&row);
        }
        dib
    }

    fn make_1bit_bottom_up_dib(width: u32, height: u32) -> Vec<u8> {
        let row_bytes = (width as usize).div_ceil(8);
        let stride = (row_bytes + 3) & !3;
        let pixel_size = stride * height as usize;
        let mut dib = Vec::with_capacity(40 + 8 + pixel_size);
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&(width as i32).to_le_bytes());
        dib.extend_from_slice(&(height as i32).to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&(pixel_size as u32).to_le_bytes());
        dib.extend_from_slice(&0i32.to_le_bytes());
        dib.extend_from_slice(&0i32.to_le_bytes());
        dib.extend_from_slice(&2u32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        // Palette: 0 = black (0,0,0,0), 1 = white (255,255,255,0)
        dib.extend_from_slice(&[0, 0, 0, 0, 255, 255, 255, 0]);
        // Bottom row (mem_row=0): all 0 (black); Top row (mem_row=height-1): all 1 (white)
        for mem_row in 0..height as usize {
            let mut row = vec![0u8; stride];
            let fill = if mem_row + 1 == height as usize { 0xFF } else { 0x00 };
            for byte in row.iter_mut().take(row_bytes) {
                *byte = fill;
            }
            dib.extend_from_slice(&row);
        }
        dib
    }

    #[test]
    fn test_dib_to_png_24bit_and_1bit() {
        let dib24 = make_24bit_bottom_up_dib(5, 2);
        let enc24 = dib_to_png(&dib24, 300.0).expect("24-bit DIB should convert to PNG");
        assert_eq!((enc24.width, enc24.height), (5, 2));
        let dec24 = png::Decoder::new(Cursor::new(&enc24.png_bytes));
        let mut reader24 = dec24.read_info().expect("valid 24-bit PNG header");
        assert_eq!((reader24.info().width, reader24.info().height), (5, 2));
        assert!(reader24.info().pixel_dims.is_some());
        let mut buf24 = vec![0u8; reader24.output_buffer_size().expect("output size")];
        let info24 = reader24.next_frame(&mut buf24).expect("decode 24-bit PNG frame");
        let bytes24 = &buf24[..info24.buffer_size()];
        // Top row (y=0) must be RGB red [255, 0, 0]; bottom row (y=1) must be RGB blue [0, 0, 255].
        assert_eq!(&bytes24[0..3], &[255, 0, 0]);
        assert_eq!(&bytes24[bytes24.len() - 3..], &[0, 0, 255]);

        let dib1 = make_1bit_bottom_up_dib(9, 2);
        let enc1 = dib_to_png(&dib1, 200.0).expect("1-bit DIB should convert to PNG");
        assert_eq!((enc1.width, enc1.height), (9, 2));
        let dec1 = png::Decoder::new(Cursor::new(&enc1.png_bytes));
        let mut reader1 = dec1.read_info().expect("valid 1-bit PNG header");
        assert_eq!((reader1.info().width, reader1.info().height), (9, 2));
        let mut buf1 = vec![0u8; reader1.output_buffer_size().expect("output size")];
        let info1 = reader1.next_frame(&mut buf1).expect("decode 1-bit PNG frame");
        let bytes1 = &buf1[..info1.buffer_size()];
        assert_eq!(bytes1[0], 0xFF);
        assert_eq!(bytes1[2], 0x00);
    }

    #[test]
    fn test_dib_sparse_bitfield_mask_does_not_overflow() {
        // Sparse mask with < 8 set bits (`0x8000_0001`) previously overflowed `u32` in `(shifted * 255 + max_val / 2)`.
        let _ = super::extract_channel(0x8000_0001, 0x8000_0001);
        assert_eq!(super::extract_channel(0, 0x8000_0001), 0);

        // 1x1 32-bit BI_BITFIELDS DIB using sparse mask `0x8000_0001` for red.
        let mut dib = Vec::with_capacity(40 + 12 + 4);
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&1i32.to_le_bytes()); // biWidth
        dib.extend_from_slice(&1i32.to_le_bytes()); // biHeight
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&3u32.to_le_bytes()); // biCompression = BI_BITFIELDS
        dib.extend_from_slice(&4u32.to_le_bytes()); // biSizeImage
        dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
        dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
        dib.extend_from_slice(&0x8000_0001u32.to_le_bytes()); // red mask (sparse)
        dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // green mask
        dib.extend_from_slice(&0x0000_00FEu32.to_le_bytes()); // blue mask
        dib.extend_from_slice(&0x8000_FF01u32.to_le_bytes()); // pixel

        let enc = dib_to_png(&dib, 300.0).expect("sparse BI_BITFIELDS DIB should not panic or overflow");
        assert_eq!((enc.width, enc.height), (1, 1));
    }
}
