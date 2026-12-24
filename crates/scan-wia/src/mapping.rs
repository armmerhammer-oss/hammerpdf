use crate::{WiaColorMode, WiaImageFormat, WiaPaperSize, WiaPropertyMapping, WiaSource, props};

/// Minimum DPI clamped for WIA requests.
pub const MIN_WIA_DPI: u32 = 72;
/// Maximum DPI clamped for WIA requests.
pub const MAX_WIA_DPI: u32 = 1200;
/// Default DPI used when a request passes 0.
pub const DEFAULT_WIA_DPI: u32 = 300;

/// Snaps `desired` into `[min, max]` along `step` increments using `i64` arithmetic so
/// wide signed ranges (`max - min > i32::MAX`) never overflow.
pub fn snap_i32_to_range(desired: i32, min: i32, max: i32, step: i32) -> i32 {
    if min > max {
        return desired;
    }
    let clamped = desired.clamp(min, max);
    if step > 1 {
        let offset = (i64::from(clamped) - i64::from(min)) / i64::from(step);
        let snapped = i64::from(min) + offset * i64::from(step);
        snapped.clamp(i64::from(min), i64::from(max)) as i32
    } else {
        clamped
    }
}

/// Normalizes scan DPI into `[72, 1200]`, falling back to `300` when `0` is passed.
pub fn normalize_wia_dpi(dpi: u32) -> u32 {
    if dpi == 0 { DEFAULT_WIA_DPI } else { dpi.clamp(MIN_WIA_DPI, MAX_WIA_DPI) }
}

/// Computes target pixel extents `(x_extent, y_extent)` for a standard paper size at `(x_dpi, y_dpi)`.
pub fn paper_extents_px_xy(paper: WiaPaperSize, x_dpi: u32, y_dpi: u32) -> Option<(i32, i32)> {
    let (w_in, h_in) = match paper {
        WiaPaperSize::A4 => (210.0 / 25.4, 297.0 / 25.4),
        WiaPaperSize::Letter => (8.5, 11.0),
        WiaPaperSize::Legal => (8.5, 14.0),
        WiaPaperSize::Auto => return None,
    };
    let x_dpi_f = f64::from(x_dpi.max(1));
    let y_dpi_f = f64::from(y_dpi.max(1));
    let w_px = (w_in * x_dpi_f).round().clamp(1.0, f64::from(i32::MAX)) as i32;
    let h_px = (h_in * y_dpi_f).round().clamp(1.0, f64::from(i32::MAX)) as i32;
    Some((w_px, h_px))
}

/// Computes target pixel extents `(x_extent, y_extent)` for a standard paper size at `dpi`.
pub fn paper_extents_px(paper: WiaPaperSize, dpi: u32) -> Option<(i32, i32)> {
    let norm = normalize_wia_dpi(dpi);
    paper_extents_px_xy(paper, norm, norm)
}

/// Recomputes target paper extents when the scanner driver clamps `WIA_IPS_XRES` / `WIA_IPS_YRES`.
/// Only the Windows acquisition code calls it; the tests check it on every platform.
#[cfg(any(windows, test))]
pub(crate) fn recompute_extents_for_dpi(paper: WiaPaperSize, mapped: &WiaPropertyMapping, x_res: i32, y_res: i32) -> Option<(i32, i32)> {
    if x_res == mapped.x_res && y_res == mapped.y_res {
        return Some((mapped.x_extent?, mapped.y_extent?));
    }
    let eff_x = if x_res > 0 { x_res as u32 } else { mapped.x_res.max(1) as u32 };
    let eff_y = if y_res > 0 { y_res as u32 } else { mapped.y_res.max(1) as u32 };
    paper_extents_px_xy(paper, eff_x, eff_y)
}

/// Maps high-level scan options into WIA 2.0 property values.
pub fn map_wia_properties(source: WiaSource, color: WiaColorMode, dpi: u32, paper: WiaPaperSize) -> WiaPropertyMapping {
    let eff_dpi = normalize_wia_dpi(dpi);
    let (cur_intent, data_type) = match color {
        WiaColorMode::Color => (props::WIA_INTENT_IMAGE_TYPE_COLOR, props::WIA_DATA_COLOR),
        WiaColorMode::Grayscale => (props::WIA_INTENT_IMAGE_TYPE_GRAYSCALE, props::WIA_DATA_GRAYSCALE),
        WiaColorMode::BlackWhite => (props::WIA_INTENT_IMAGE_TYPE_TEXT, props::WIA_DATA_THRESHOLD),
    };
    let (document_handling_select, pages) = match source {
        WiaSource::Flatbed => (props::FLATBED, 1),
        WiaSource::Adf => (props::FEEDER, props::ALL_PAGES),
        WiaSource::Duplex => (props::FEEDER | props::DUPLEX, props::ALL_PAGES),
    };
    let page_size = match paper {
        WiaPaperSize::A4 => props::WIA_PAGE_A4,
        WiaPaperSize::Letter => props::WIA_PAGE_LETTER,
        WiaPaperSize::Legal => props::WIA_PAGE_USLEGAL,
        WiaPaperSize::Auto => props::WIA_PAGE_AUTO,
    };
    let (x_extent, y_extent) = match paper_extents_px(paper, eff_dpi) {
        Some((w, h)) => (Some(w), Some(h)),
        None => (None, None),
    };
    let res = eff_dpi as i32;
    WiaPropertyMapping { cur_intent, data_type, document_handling_select, pages, x_res: res, y_res: res, page_size, x_extent, y_extent }
}

/// Detects the image container format from leading magic bytes.
pub fn detect_image_format(bytes: &[u8]) -> WiaImageFormat {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        WiaImageFormat::Png
    } else if bytes.len() >= 14 && bytes.starts_with(b"BM") {
        WiaImageFormat::Bmp
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        WiaImageFormat::Jpeg
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") || bytes.starts_with(b"II+\0") || bytes.starts_with(b"MM\0+") {
        WiaImageFormat::Tiff
    } else {
        WiaImageFormat::Unknown
    }
}

/// If `bytes` is a headerless Windows DIB (`BITMAPINFOHEADER` or later without a 14-byte `BM` file header),
/// returns a full `.bmp` byte vector with a synthesized `BITMAPFILEHEADER`.
pub fn normalize_dib_to_bmp(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.starts_with(b"BM") || bytes.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?);
    if !matches!(header_size, 40 | 52 | 56 | 108 | 124) {
        return None;
    }
    let width = i32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
    let height = i32::from_le_bytes(bytes.get(8..12)?.try_into().ok()?);
    let planes = u16::from_le_bytes(bytes.get(12..14)?.try_into().ok()?);
    let bit_count = u16::from_le_bytes(bytes.get(14..16)?.try_into().ok()?);
    let compression = u32::from_le_bytes(bytes.get(16..20)?.try_into().ok()?);
    let clr_used = u32::from_le_bytes(bytes.get(32..36)?.try_into().ok()?);

    if width <= 0 || height == 0 || planes != 1 || !matches!(bit_count, 1 | 4 | 8 | 16 | 24 | 32) {
        return None;
    }

    let bitfields_bytes: usize = if header_size == 40 && compression == 3 && matches!(bit_count, 16 | 32) { 12 } else { 0 };
    let palette_entries: usize = if clr_used != 0 {
        usize::try_from(clr_used).ok()?
    } else if bit_count <= 8 {
        1usize << bit_count
    } else {
        0
    };
    let palette_bytes = palette_entries.checked_mul(4)?;
    let pixel_offset = 14usize.checked_add(usize::try_from(header_size).ok()?)?.checked_add(bitfields_bytes)?.checked_add(palette_bytes)?;
    let total_size = 14usize.checked_add(bytes.len())?;
    if pixel_offset > total_size || total_size > u32::MAX as usize {
        return None;
    }

    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(total_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
    out.extend_from_slice(bytes);
    Some(out)
}
