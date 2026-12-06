//! `pdfcraft-scan-wia` — Windows WIA 2.0 COM scanner discovery and acquisition (L3).
//!
//! All `unsafe` Windows COM FFI calls are strictly encapsulated inside this crate so
//! `pdfcraft-scan` remains `#![forbid(unsafe_code)]`.

#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable,
    clippy::cognitive_complexity,
    clippy::too_many_arguments,
    clippy::wildcard_imports,
    unsafe_op_in_unsafe_fn
)]

mod mapping;
#[cfg(windows)]
mod win;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub use mapping::{
    DEFAULT_WIA_DPI, MAX_WIA_DPI, MIN_WIA_DPI, detect_image_format, map_wia_properties, normalize_dib_to_bmp, normalize_wia_dpi, paper_extents_px,
    snap_i32_to_range,
};

/// Color mode requested from a WIA 2.0 scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WiaColorMode {
    #[default]
    Color,
    Grayscale,
    BlackWhite,
}

/// Paper feed path requested from a WIA 2.0 scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WiaSource {
    #[default]
    Flatbed,
    Adf,
    Duplex,
}

/// Target paper frame size requested from a WIA 2.0 scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WiaPaperSize {
    #[default]
    A4,
    Letter,
    Legal,
    Auto,
}

/// Encoded image format returned by a WIA 2.0 acquisition transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WiaImageFormat {
    Png,
    Bmp,
    Jpeg,
    Tiff,
    Unknown,
}

/// Scanner device metadata discovered via WIA 2.0 `IWiaDevMgr2::EnumDeviceInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WiaDeviceInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub manufacturer: String,
    pub supports_adf: bool,
    pub supports_duplex: bool,
    pub supports_vendor_ui: bool,
}

/// Acquisition parameters passed to [`acquire_wia_pages`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WiaAcquireOptions {
    pub device_id: String,
    pub source: WiaSource,
    pub color: WiaColorMode,
    pub dpi: u32,
    pub paper: WiaPaperSize,
    pub show_vendor_ui: bool,
}

impl Default for WiaAcquireOptions {
    fn default() -> Self {
        Self {
            device_id: String::new(),
            source: WiaSource::Flatbed,
            color: WiaColorMode::Color,
            dpi: 300,
            paper: WiaPaperSize::A4,
            show_vendor_ui: false,
        }
    }
}

/// Raw image payload acquired for one WIA page.
#[derive(Debug, Clone, PartialEq)]
pub struct WiaPage {
    pub bytes: Vec<u8>,
    pub format: WiaImageFormat,
    pub dpi: f64,
}

/// Errors returned by WIA 2.0 discovery and acquisition.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum WiaError {
    #[error("WIA 2.0 is only available on Windows")]
    UnsupportedPlatform,
    #[error("scanner device not found: {0}")]
    DeviceNotFound(String),
    #[error("scan cancelled")]
    Cancelled,
    #[error("invalid WIA scan input: {0}")]
    InvalidInput(String),
    #[error("WIA COM initialization failed: {0}")]
    ComInit(String),
    #[error("WIA backend error: {0}")]
    Backend(String),
    #[error("WIA I/O error: {0}")]
    Io(String),
}

/// Canonical WIA property IDs and mapped values for configuring a scan item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WiaPropertyMapping {
    pub cur_intent: i32,
    pub data_type: i32,
    pub document_handling_select: i32,
    pub pages: i32,
    pub x_res: i32,
    pub y_res: i32,
    pub page_size: i32,
    pub x_extent: Option<i32>,
    pub y_extent: Option<i32>,
}

/// WIA property constants mirrored for cross-platform property mapping verification.
pub mod props {
    pub const WIA_IPS_CUR_INTENT: u32 = 6146;
    pub const WIA_IPA_DATATYPE: u32 = 4103;
    pub const WIA_DPS_DOCUMENT_HANDLING_SELECT: u32 = 3088;
    pub const WIA_IPS_PAGES: u32 = 3096;
    pub const WIA_IPS_PAGE_SIZE: u32 = 3097;
    pub const WIA_IPS_XRES: u32 = 6147;
    pub const WIA_IPS_YRES: u32 = 6148;
    pub const WIA_IPS_XPOS: u32 = 6149;
    pub const WIA_IPS_YPOS: u32 = 6150;
    pub const WIA_IPS_XEXTENT: u32 = 6151;
    pub const WIA_IPS_YEXTENT: u32 = 6152;

    pub const WIA_INTENT_IMAGE_TYPE_COLOR: i32 = 1;
    pub const WIA_INTENT_IMAGE_TYPE_GRAYSCALE: i32 = 2;
    pub const WIA_INTENT_IMAGE_TYPE_TEXT: i32 = 4;

    pub const WIA_DATA_THRESHOLD: i32 = 0;
    pub const WIA_DATA_GRAYSCALE: i32 = 2;
    pub const WIA_DATA_COLOR: i32 = 3;

    pub const FEEDER: i32 = 1;
    pub const FLATBED: i32 = 2;
    pub const DUPLEX: i32 = 4;
    pub const ALL_PAGES: i32 = 0;

    pub const WIA_PAGE_A4: i32 = 0;
    pub const WIA_PAGE_LETTER: i32 = 1;
    pub const WIA_PAGE_USLEGAL: i32 = 3;
    pub const WIA_PAGE_AUTO: i32 = 100;
}

/// Discovers scanner devices registered in Windows Image Acquisition (WIA 2.0).
pub fn list_wia_scanners() -> Result<Vec<WiaDeviceInfo>, WiaError> {
    #[cfg(windows)]
    {
        win::list_wia_scanners_win()
    }
    #[cfg(not(windows))]
    {
        Err(WiaError::UnsupportedPlatform)
    }
}

/// Acquires one or more pages from a WIA 2.0 scanner device, streaming each completed page to `on_page`.
pub fn acquire_wia_pages(opts: &WiaAcquireOptions, cancel: Arc<AtomicBool>, on_page: &mut dyn FnMut(WiaPage)) -> Result<(), WiaError> {
    #[cfg(windows)]
    {
        win::acquire_wia_pages_win(opts, cancel, on_page)
    }
    #[cfg(not(windows))]
    {
        let _ = (opts, cancel, on_page);
        Err(WiaError::UnsupportedPlatform)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::{
        WiaAcquireOptions, WiaColorMode, WiaError, WiaImageFormat, WiaPaperSize, WiaSource, acquire_wia_pages, detect_image_format,
        list_wia_scanners, map_wia_properties, normalize_dib_to_bmp, props, snap_i32_to_range,
    };

    #[test]
    fn test_wia_property_mapping() {
        let color_flatbed = map_wia_properties(WiaSource::Flatbed, WiaColorMode::Color, 300, WiaPaperSize::A4);
        assert_eq!(color_flatbed.cur_intent, props::WIA_INTENT_IMAGE_TYPE_COLOR);
        assert_eq!(color_flatbed.data_type, props::WIA_DATA_COLOR);
        assert_eq!(color_flatbed.document_handling_select, props::FLATBED);
        assert_eq!(color_flatbed.pages, 1);
        assert_eq!(color_flatbed.x_res, 300);
        assert_eq!(color_flatbed.y_res, 300);
        assert_eq!(color_flatbed.x_extent, Some(2480));
        assert_eq!(color_flatbed.y_extent, Some(3508));

        let gray_adf = map_wia_properties(WiaSource::Adf, WiaColorMode::Grayscale, 300, WiaPaperSize::Letter);
        assert_eq!(gray_adf.cur_intent, props::WIA_INTENT_IMAGE_TYPE_GRAYSCALE);
        assert_eq!(gray_adf.data_type, props::WIA_DATA_GRAYSCALE);
        assert_eq!(gray_adf.document_handling_select, props::FEEDER);
        assert_eq!(gray_adf.pages, props::ALL_PAGES);
        assert_eq!(gray_adf.x_extent, Some(2550));
        assert_eq!(gray_adf.y_extent, Some(3300));

        let bw_duplex = map_wia_properties(WiaSource::Duplex, WiaColorMode::BlackWhite, 200, WiaPaperSize::Auto);
        assert_eq!(bw_duplex.cur_intent, props::WIA_INTENT_IMAGE_TYPE_TEXT);
        assert_eq!(bw_duplex.data_type, props::WIA_DATA_THRESHOLD);
        assert_eq!(bw_duplex.document_handling_select, props::FEEDER | props::DUPLEX);
        assert_eq!(bw_duplex.pages, props::ALL_PAGES);
        assert_eq!(bw_duplex.x_extent, None);
        assert_eq!(bw_duplex.y_extent, None);
    }

    #[cfg(windows)]
    #[test]
    fn test_wia_constants_match_windows_sdk() {
        use windows::Win32::Devices::ImageAcquisition as wia;

        assert_eq!(props::WIA_IPS_CUR_INTENT, wia::WIA_IPS_CUR_INTENT);
        assert_eq!(props::WIA_IPA_DATATYPE, wia::WIA_IPA_DATATYPE);
        assert_eq!(props::WIA_DPS_DOCUMENT_HANDLING_SELECT, wia::WIA_DPS_DOCUMENT_HANDLING_SELECT);
        assert_eq!(props::WIA_IPS_PAGES, wia::WIA_IPS_PAGES);
        assert_eq!(props::WIA_IPS_PAGE_SIZE, wia::WIA_IPS_PAGE_SIZE);
        assert_eq!(props::WIA_IPS_XRES, wia::WIA_IPS_XRES);
        assert_eq!(props::WIA_IPS_YRES, wia::WIA_IPS_YRES);
        assert_eq!(props::WIA_IPS_XPOS, wia::WIA_IPS_XPOS);
        assert_eq!(props::WIA_IPS_YPOS, wia::WIA_IPS_YPOS);
        assert_eq!(props::WIA_IPS_XEXTENT, wia::WIA_IPS_XEXTENT);
        assert_eq!(props::WIA_IPS_YEXTENT, wia::WIA_IPS_YEXTENT);
        assert_eq!(props::WIA_INTENT_IMAGE_TYPE_COLOR, wia::WIA_INTENT_IMAGE_TYPE_COLOR as i32);
        assert_eq!(props::WIA_INTENT_IMAGE_TYPE_GRAYSCALE, wia::WIA_INTENT_IMAGE_TYPE_GRAYSCALE as i32);
        assert_eq!(props::WIA_INTENT_IMAGE_TYPE_TEXT, wia::WIA_INTENT_IMAGE_TYPE_TEXT as i32);
        assert_eq!(props::WIA_DATA_THRESHOLD, wia::WIA_DATA_THRESHOLD as i32);
        assert_eq!(props::WIA_DATA_GRAYSCALE, wia::WIA_DATA_GRAYSCALE as i32);
        assert_eq!(props::WIA_DATA_COLOR, wia::WIA_DATA_COLOR as i32);
        assert_eq!(props::FEEDER, wia::FEEDER as i32);
        assert_eq!(props::FLATBED, wia::FLATBED as i32);
        assert_eq!(props::DUPLEX, wia::DUPLEX as i32);
        assert_eq!(props::ALL_PAGES, wia::ALL_PAGES as i32);
        assert_eq!(props::WIA_PAGE_A4, wia::WIA_PAGE_A4 as i32);
        assert_eq!(props::WIA_PAGE_LETTER, wia::WIA_PAGE_LETTER as i32);
        assert_eq!(props::WIA_PAGE_USLEGAL, wia::WIA_PAGE_USLEGAL as i32);
        assert_eq!(props::WIA_PAGE_AUTO, wia::WIA_PAGE_AUTO as i32);
    }

    #[cfg(windows)]
    #[test]
    fn test_wia_discover_does_not_panic_when_no_scanner_connected() {
        // Call twice on the same thread to also verify STA COM init/uninit never leaks or breaks reuse.
        let first = list_wia_scanners();
        assert!(first.is_ok(), "WIA discovery must succeed safely even when 0 scanners are connected: {first:?}");
        let second = list_wia_scanners();
        assert!(second.is_ok(), "Repeated WIA discovery must succeed cleanly: {second:?}");
    }

    #[test]
    fn test_wia_acquire_guards_empty_device_and_pre_cancel() {
        let missing = acquire_wia_pages(&WiaAcquireOptions::default(), Arc::new(AtomicBool::new(false)), &mut |_| {});
        assert!(matches!(missing, Err(WiaError::DeviceNotFound(_)) | Err(WiaError::UnsupportedPlatform)));

        let cancelled =
            acquire_wia_pages(&WiaAcquireOptions { device_id: "dummy".into(), ..Default::default() }, Arc::new(AtomicBool::new(true)), &mut |_| {});
        assert!(matches!(cancelled, Err(WiaError::Cancelled) | Err(WiaError::UnsupportedPlatform)));
    }

    #[test]
    fn test_normalize_dib_to_bmp_and_format_detection() {
        let mut dib = vec![0u8; 40 + 4];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
        dib[4..8].copy_from_slice(&1i32.to_le_bytes());
        dib[8..12].copy_from_slice(&1i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes = 1
        dib[14..16].copy_from_slice(&24u16.to_le_bytes()); // 24bpp
        let bmp = normalize_dib_to_bmp(&dib).unwrap();
        assert!(bmp.starts_with(b"BM"));
        assert_eq!(detect_image_format(&bmp), WiaImageFormat::Bmp);
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54);
        assert_eq!(detect_image_format(b"\x89PNG\r\n\x1a\n"), WiaImageFormat::Png);
    }

    #[test]
    fn test_recompute_extents_for_clamped_dpi() {
        let mapped = map_wia_properties(WiaSource::Flatbed, WiaColorMode::Color, 300, WiaPaperSize::A4);
        assert_eq!((mapped.x_res, mapped.y_res), (300, 300));
        assert_eq!((mapped.x_extent, mapped.y_extent), (Some(2480), Some(3508)));

        // Unclamped DPI keeps the mapped extents unchanged.
        assert_eq!(crate::mapping::recompute_extents_for_dpi(WiaPaperSize::A4, &mapped, 300, 300), Some((2480, 3508)));

        // Driver clamps 300 -> 200 DPI: extents shrink proportionally instead of 1.5x over-scanning.
        assert_eq!(crate::mapping::recompute_extents_for_dpi(WiaPaperSize::A4, &mapped, 200, 200), Some((1654, 2339)));

        // Anisotropic clamped resolution updates each axis independently.
        assert_eq!(crate::mapping::recompute_extents_for_dpi(WiaPaperSize::A4, &mapped, 200, 300), Some((1654, 3508)));

        // Auto paper frame preserves `None` even when DPI clamps.
        let auto = map_wia_properties(WiaSource::Flatbed, WiaColorMode::Color, 300, WiaPaperSize::Auto);
        assert_eq!(crate::mapping::recompute_extents_for_dpi(WiaPaperSize::Auto, &auto, 200, 200), None);
    }

    #[test]
    fn test_snap_i32_to_range_handles_wide_signed_ranges_without_overflow() {
        assert_eq!(snap_i32_to_range(100, i32::MIN, i32::MAX, 2), 100);
        assert_eq!(snap_i32_to_range(101, i32::MIN, i32::MAX, 2), 100);
        assert_eq!(snap_i32_to_range(2_000_000_000, -2_000_000_000, 2_000_000_000, 3), 1_999_999_999);
        assert_eq!(snap_i32_to_range(310, 100, 600, 50), 300);
        assert_eq!(snap_i32_to_range(50, 100, 600, 50), 100);
        assert_eq!(snap_i32_to_range(999, 100, 600, 50), 600);
        assert_eq!(snap_i32_to_range(123, 600, 100, 50), 123);
    }
}
