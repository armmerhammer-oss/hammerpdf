use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pdfcraft_scan_wia::{
    WiaAcquireOptions, WiaColorMode, WiaError, WiaPage, WiaPaperSize, WiaPropertyMapping, WiaSource, acquire_wia_pages, list_wia_scanners,
    map_wia_properties, normalize_dib_to_bmp,
};

use crate::pdf::{DEFAULT_FALLBACK_DPI, MAX_PAGE_SIDE_PX, MAX_TOTAL_PIXELS, clamp_dpi};
use crate::types::{ColorMode, PaperSize, ScanBackend, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest, ScanSource, ScannedPage};

const MAX_DECODED_BYTES: u64 = 1 << 30;

/// Windows Image Acquisition (WIA 2.0) scanner backend.
#[derive(Debug, Clone, Copy, Default)]
pub struct WiaBackend;

impl WiaBackend {
    /// Creates a WIA 2.0 scanner backend instance.
    pub const fn new() -> Self {
        Self
    }
}

/// Maps a [`ScanRequest`] into `pdfcraft-scan-wia` acquisition options.
pub fn map_request_to_wia_options(req: &ScanRequest) -> WiaAcquireOptions {
    let source = match req.source {
        ScanSource::Flatbed => WiaSource::Flatbed,
        ScanSource::Adf => WiaSource::Adf,
        ScanSource::Duplex => WiaSource::Duplex,
    };
    let color = match req.color {
        ColorMode::Color => WiaColorMode::Color,
        ColorMode::Grayscale => WiaColorMode::Grayscale,
        ColorMode::BlackWhite => WiaColorMode::BlackWhite,
    };
    let paper = match req.paper {
        PaperSize::A4 => WiaPaperSize::A4,
        PaperSize::Letter => WiaPaperSize::Letter,
        PaperSize::Legal => WiaPaperSize::Legal,
        PaperSize::Auto => WiaPaperSize::Auto,
    };
    WiaAcquireOptions {
        device_id: req.device_id.clone(),
        source,
        color,
        dpi: pdfcraft_scan_wia::normalize_wia_dpi(req.dpi),
        paper,
        show_vendor_ui: req.show_vendor_ui,
    }
}

/// Maps a [`ScanRequest`] into WIA property settings for unit verification and diagnostics.
pub fn map_request_to_wia_properties(req: &ScanRequest) -> WiaPropertyMapping {
    let opts = map_request_to_wia_options(req);
    map_wia_properties(opts.source, opts.color, opts.dpi, opts.paper)
}

/// Converts a raw [`WiaPage`] (PNG, BMP, DIB, JPEG, or TIFF) into a validated PNG [`ScannedPage`].
pub fn wia_page_to_scanned_page(page: &WiaPage, fallback_dpi: f64) -> Result<ScannedPage, ScanError> {
    if page.bytes.is_empty() {
        return Err(ScanError::Image("WIA driver returned empty image bytes".into()));
    }
    let fallback = clamp_dpi(fallback_dpi, DEFAULT_FALLBACK_DPI);
    let owned_bmp;
    let payload: &[u8] = if craft_image_codecs::detect(&page.bytes).is_none()
        && let Some(bmp) = normalize_dib_to_bmp(&page.bytes)
    {
        owned_bmp = bmp;
        &owned_bmp
    } else {
        &page.bytes
    };

    if craft_image_codecs::detect(payload) == Some(craft_image_codecs::Format::Png) {
        let (width, height) = craft_image_codecs::probe_size(payload).map_err(|e| ScanError::Image(e.to_string()))?;
        if width == 0 || height == 0 {
            return Err(ScanError::Image("WIA PNG page has zero pixel dimensions".into()));
        }
        let dpi = resolve_effective_dpi(page.dpi, payload, fallback);
        return Ok(ScannedPage { png_bytes: payload.to_vec(), width, height, dpi, rotation_deg: 0 });
    }

    let limits = craft_image_codecs::Limits::new(MAX_PAGE_SIDE_PX, MAX_PAGE_SIDE_PX, MAX_TOTAL_PIXELS, MAX_DECODED_BYTES);
    let decode_opts = craft_image_codecs::DecodeOptions { keep_orientation: false, limits };
    let mut img = craft_image_codecs::decode_with(payload, &decode_opts).map_err(|e| ScanError::Image(e.to_string()))?;
    let (width, height) = (img.width(), img.height());
    if width == 0 || height == 0 {
        return Err(ScanError::Image("WIA decoded page has zero pixel dimensions".into()));
    }
    let dpi = if page.dpi.is_finite() && page.dpi > 0.0 {
        clamp_dpi(page.dpi, fallback)
    } else if let Some((dx, _)) = img.meta.dpi {
        clamp_dpi(f64::from(dx), fallback)
    } else {
        fallback
    };
    img.meta.dpi = Some((dpi as f32, dpi as f32));
    let enc_opts =
        craft_image_codecs::EncodeOptions { png_compression: craft_image_codecs::PngCompression::Fast, embed_metadata: true, ..Default::default() };
    let png_bytes = craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &enc_opts).map_err(|e| ScanError::Image(e.to_string()))?;
    Ok(ScannedPage { png_bytes, width, height, dpi, rotation_deg: 0 })
}

fn resolve_effective_dpi(declared_dpi: f64, bytes: &[u8], fallback: f64) -> f64 {
    if declared_dpi.is_finite() && declared_dpi > 0.0 {
        return clamp_dpi(declared_dpi, fallback);
    }
    if let Some((dx, _)) = craft_image_codecs::resolution_probe::file_resolution(bytes) {
        return clamp_dpi(f64::from(dx), fallback);
    }
    fallback
}

fn map_wia_error(err: WiaError) -> ScanError {
    match err {
        WiaError::UnsupportedPlatform => ScanError::UnsupportedBackend(ScanBackendKind::Wia),
        WiaError::DeviceNotFound(id) => ScanError::DeviceNotFound(id),
        WiaError::Cancelled => ScanError::Cancelled,
        WiaError::InvalidInput(msg) => ScanError::InvalidInput(msg),
        WiaError::ComInit(msg) | WiaError::Backend(msg) => ScanError::Backend(msg),
        WiaError::Io(msg) => ScanError::Io(msg),
    }
}

impl ScanBackend for WiaBackend {
    fn kind(&self) -> ScanBackendKind {
        ScanBackendKind::Wia
    }

    fn discover(&self) -> Result<Vec<ScanDevice>, ScanError> {
        match list_wia_scanners() {
            Ok(list) => Ok(list
                .into_iter()
                .map(|d| ScanDevice {
                    id: d.id,
                    name: d.name,
                    backend: ScanBackendKind::Wia,
                    supports_adf: d.supports_adf,
                    supports_vendor_ui: d.supports_vendor_ui,
                })
                .collect()),
            Err(WiaError::UnsupportedPlatform) => Ok(Vec::new()),
            Err(err) => Err(map_wia_error(err)),
        }
    }

    fn scan(&self, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
        scan_with_acquire(req, cancel, sink, acquire_wia_pages)
    }
}

fn scan_with_acquire<F>(req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent), mut acquire_fn: F) -> Result<(), ScanError>
where
    F: FnMut(&WiaAcquireOptions, Arc<AtomicBool>, &mut dyn FnMut(WiaPage)) -> Result<(), WiaError>,
{
    if cancel.load(Ordering::Acquire) {
        sink(ScanEvent::Cancelled);
        return Err(ScanError::Cancelled);
    }
    if req.backend != ScanBackendKind::Wia {
        let err = ScanError::UnsupportedBackend(req.backend);
        sink(ScanEvent::Error(err.to_string()));
        return Err(err);
    }
    if req.device_id.trim().is_empty() {
        let err = ScanError::DeviceNotFound(req.device_id.clone());
        sink(ScanEvent::Error(err.to_string()));
        return Err(err);
    }

    let opts = map_request_to_wia_options(req);
    let fallback_dpi = clamp_dpi(f64::from(opts.dpi), DEFAULT_FALLBACK_DPI);
    sink(ScanEvent::Progress { message: format!("Scanning with WIA device {}...", req.device_id), fraction: None });

    let mut page_count = 0usize;
    let mut conversion_err: Option<ScanError> = None;

    // Keep an internal `page_cancel` flag separate from the caller's `cancel` flag so a decode
    // failure stops remaining ADF transfers without ever mutating the caller's flag.
    let page_cancel = Arc::new(AtomicBool::new(cancel.load(Ordering::Acquire)));
    let bridge_done = Arc::new(AtomicBool::new(false));
    let res = std::thread::scope(|scope| {
        let ext_cancel = Arc::clone(&cancel);
        let int_cancel = Arc::clone(&page_cancel);
        let done = Arc::clone(&bridge_done);
        let bridge = scope.spawn(move || {
            while !done.load(Ordering::Acquire) {
                if ext_cancel.load(Ordering::Acquire) {
                    int_cancel.store(true, Ordering::Release);
                    break;
                }
                std::thread::park_timeout(std::time::Duration::from_millis(25));
            }
        });

        let acquire_res = acquire_fn(&opts, Arc::clone(&page_cancel), &mut |wia_page| {
            if cancel.load(Ordering::Acquire) {
                page_cancel.store(true, Ordering::Release);
                return;
            }
            if conversion_err.is_some() || page_cancel.load(Ordering::Acquire) {
                return;
            }
            match wia_page_to_scanned_page(&wia_page, fallback_dpi) {
                Ok(scanned) => {
                    page_count = page_count.saturating_add(1);
                    sink(ScanEvent::Progress { message: format!("Acquired page {page_count}"), fraction: None });
                    sink(ScanEvent::Page(scanned));
                }
                Err(err) => {
                    conversion_err = Some(err);
                    page_cancel.store(true, Ordering::Release);
                }
            }
        });

        bridge_done.store(true, Ordering::Release);
        bridge.thread().unpark();
        let _ = bridge.join();
        acquire_res
    });

    if let Some(err) = conversion_err {
        sink(ScanEvent::Error(err.to_string()));
        return Err(err);
    }

    match res {
        Ok(()) => {
            if cancel.load(Ordering::Acquire) {
                sink(ScanEvent::Cancelled);
                return Err(ScanError::Cancelled);
            }
            sink(ScanEvent::Done { pages: page_count });
            Ok(())
        }
        Err(WiaError::Cancelled) => {
            sink(ScanEvent::Cancelled);
            Err(ScanError::Cancelled)
        }
        Err(err) => {
            let scan_err = map_wia_error(err);
            sink(ScanEvent::Error(scan_err.to_string()));
            Err(scan_err)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use pdfcraft_scan_wia::{WiaError, WiaImageFormat, WiaPage, props};

    use super::{WiaBackend, map_request_to_wia_properties, scan_with_acquire, wia_page_to_scanned_page};
    use crate::pdf::{DEFAULT_FALLBACK_DPI, pages_to_pdf_bytes};
    use crate::types::{ColorMode, PaperSize, ScanBackend, ScanBackendKind, ScanError, ScanEvent, ScanRequest, ScanSource};

    #[test]
    fn test_wia_property_mapping() {
        let base = ScanRequest { backend: ScanBackendKind::Wia, dpi: 300, paper: PaperSize::A4, ..Default::default() };

        let color_flatbed = map_request_to_wia_properties(&ScanRequest { color: ColorMode::Color, source: ScanSource::Flatbed, ..base.clone() });
        assert_eq!(color_flatbed.cur_intent, props::WIA_INTENT_IMAGE_TYPE_COLOR);
        assert_eq!(color_flatbed.data_type, props::WIA_DATA_COLOR);
        assert_eq!(color_flatbed.document_handling_select, props::FLATBED);
        assert_eq!(color_flatbed.x_extent, Some(2480));
        assert_eq!(color_flatbed.y_extent, Some(3508));

        let gray_adf = map_request_to_wia_properties(&ScanRequest { color: ColorMode::Grayscale, source: ScanSource::Adf, ..base.clone() });
        assert_eq!(gray_adf.cur_intent, props::WIA_INTENT_IMAGE_TYPE_GRAYSCALE);
        assert_eq!(gray_adf.data_type, props::WIA_DATA_GRAYSCALE);
        assert_eq!(gray_adf.document_handling_select, props::FEEDER);

        let bw_duplex = map_request_to_wia_properties(&ScanRequest { color: ColorMode::BlackWhite, source: ScanSource::Duplex, ..base });
        assert_eq!(bw_duplex.cur_intent, props::WIA_INTENT_IMAGE_TYPE_TEXT);
        assert_eq!(bw_duplex.data_type, props::WIA_DATA_THRESHOLD);
        assert_eq!(bw_duplex.document_handling_select, props::FEEDER | props::DUPLEX);
    }

    #[test]
    fn test_wia_discover_does_not_panic_when_no_scanner_connected() {
        let res = WiaBackend::new().discover();
        assert!(res.is_ok(), "WiaBackend::discover() must never panic or error when no scanner is connected: {res:?}");
    }

    #[test]
    fn test_wia_page_bmp_and_dib_convert_to_valid_png_for_pdf() {
        let pixels = vec![220u8; 32 * 48 * 3];
        let mut img = craft_image_codecs::Image::from_u8(32, 48, craft_image_codecs::ChannelLayout::Rgb, pixels).unwrap();
        img.meta.dpi = Some((300.0, 300.0));
        let bmp = craft_image_codecs::encode(&img, craft_image_codecs::Format::Bmp, &craft_image_codecs::EncodeOptions::default()).unwrap();

        let from_bmp =
            wia_page_to_scanned_page(&WiaPage { bytes: bmp.clone(), format: WiaImageFormat::Bmp, dpi: 300.0 }, DEFAULT_FALLBACK_DPI).unwrap();
        assert_eq!(craft_image_codecs::detect(&from_bmp.png_bytes), Some(craft_image_codecs::Format::Png));
        assert_eq!((from_bmp.width, from_bmp.height), (32, 48));

        // Simulate a WIA driver delivering a headerless DIB (`WiaImgFmt_MEMORYBMP`).
        let dib = bmp[14..].to_vec();
        let from_dib = wia_page_to_scanned_page(&WiaPage { bytes: dib, format: WiaImageFormat::Unknown, dpi: 300.0 }, DEFAULT_FALLBACK_DPI).unwrap();
        assert_eq!(craft_image_codecs::detect(&from_dib.png_bytes), Some(craft_image_codecs::Format::Png));
        assert_eq!((from_dib.width, from_dib.height), (32, 48));

        let pdf = pages_to_pdf_bytes(&[from_bmp, from_dib], DEFAULT_FALLBACK_DPI).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
    }

    #[test]
    fn test_wia_page_png_passthrough_preserves_bytes_and_dims() {
        let pixels = vec![240u8; 24 * 36];
        let mut img = craft_image_codecs::Image::from_u8(24, 36, craft_image_codecs::ChannelLayout::Gray, pixels).unwrap();
        img.meta.dpi = Some((150.0, 150.0));
        let png = craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap();

        let scanned =
            wia_page_to_scanned_page(&WiaPage { bytes: png.clone(), format: WiaImageFormat::Png, dpi: 150.0 }, DEFAULT_FALLBACK_DPI).unwrap();
        assert_eq!(scanned.png_bytes, png);
        assert_eq!((scanned.width, scanned.height, scanned.dpi), (24, 36, 150.0));
    }

    #[test]
    fn test_wia_scan_pre_cancelled_and_empty_device() {
        let backend = WiaBackend::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let cancelled = backend.scan(
            &ScanRequest { device_id: "wia-dev".into(), backend: ScanBackendKind::Wia, ..Default::default() },
            Arc::new(AtomicBool::new(true)),
            &|ev| sink.lock().unwrap().push(ev),
        );
        assert_eq!(cancelled, Err(ScanError::Cancelled));
        assert!(matches!(events.lock().unwrap().last(), Some(ScanEvent::Cancelled)));

        let missing = backend.scan(
            &ScanRequest { device_id: String::new(), backend: ScanBackendKind::Wia, ..Default::default() },
            Arc::new(AtomicBool::new(false)),
            &|ev| sink.lock().unwrap().push(ev),
        );
        assert_eq!(missing, Err(ScanError::DeviceNotFound(String::new())));
        assert!(matches!(events.lock().unwrap().last(), Some(ScanEvent::Error(_))));
    }

    #[test]
    fn test_wia_device_dlg_zero_dpi_prefers_embedded_dpi_then_fallback() {
        let pixels = vec![200u8; 20 * 30];
        let mut png_with_dpi_img = craft_image_codecs::Image::from_u8(20, 30, craft_image_codecs::ChannelLayout::Gray, pixels.clone()).unwrap();
        png_with_dpi_img.meta.dpi = Some((200.0, 200.0));
        let png_with_dpi =
            craft_image_codecs::encode(&png_with_dpi_img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap();

        let scanned_png = wia_page_to_scanned_page(&WiaPage { bytes: png_with_dpi, format: WiaImageFormat::Png, dpi: 0.0 }, 300.0).unwrap();
        assert_eq!(scanned_png.dpi, 200.0);

        let rgb_pixels = vec![180u8; 16 * 24 * 3];
        let mut bmp_with_dpi_img = craft_image_codecs::Image::from_u8(16, 24, craft_image_codecs::ChannelLayout::Rgb, rgb_pixels.clone()).unwrap();
        bmp_with_dpi_img.meta.dpi = Some((150.0, 150.0));
        let bmp_with_dpi =
            craft_image_codecs::encode(&bmp_with_dpi_img, craft_image_codecs::Format::Bmp, &craft_image_codecs::EncodeOptions::default()).unwrap();

        let scanned_bmp = wia_page_to_scanned_page(&WiaPage { bytes: bmp_with_dpi, format: WiaImageFormat::Bmp, dpi: 0.0 }, 300.0).unwrap();
        assert_eq!(scanned_bmp.dpi, 150.0);
        assert_eq!(craft_image_codecs::detect(&scanned_bmp.png_bytes), Some(craft_image_codecs::Format::Png));

        let no_dpi_img = craft_image_codecs::Image::from_u8(20, 30, craft_image_codecs::ChannelLayout::Gray, pixels).unwrap();
        let no_meta_opts = craft_image_codecs::EncodeOptions { embed_metadata: false, ..Default::default() };
        let png_without_dpi = craft_image_codecs::encode(&no_dpi_img, craft_image_codecs::Format::Png, &no_meta_opts).unwrap();
        let scanned_png_fallback =
            wia_page_to_scanned_page(&WiaPage { bytes: png_without_dpi, format: WiaImageFormat::Png, dpi: 0.0 }, 300.0).unwrap();
        assert_eq!(scanned_png_fallback.dpi, 300.0);

        let bmp_no_dpi_img = craft_image_codecs::Image::from_u8(16, 24, craft_image_codecs::ChannelLayout::Rgb, rgb_pixels).unwrap();
        let bmp_without_dpi = craft_image_codecs::encode(&bmp_no_dpi_img, craft_image_codecs::Format::Bmp, &no_meta_opts).unwrap();
        let scanned_bmp_fallback =
            wia_page_to_scanned_page(&WiaPage { bytes: bmp_without_dpi, format: WiaImageFormat::Bmp, dpi: 0.0 }, 250.0).unwrap();
        assert_eq!(scanned_bmp_fallback.dpi, 250.0);
    }

    #[test]
    fn test_wia_decode_error_does_not_mutate_caller_cancel_flag() {
        let cancel = Arc::new(AtomicBool::new(false));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let req = ScanRequest { device_id: "wia-dev".into(), backend: ScanBackendKind::Wia, ..Default::default() };

        let mut pages_delivered = 0usize;
        let res = scan_with_acquire(&req, Arc::clone(&cancel), &|ev| sink.lock().unwrap().push(ev), |_opts, internal_cancel, on_page| {
            pages_delivered += 1;
            // Corrupt/empty payload triggers `wia_page_to_scanned_page` error.
            on_page(WiaPage { bytes: Vec::new(), format: WiaImageFormat::Unknown, dpi: 300.0 });
            assert!(internal_cancel.load(Ordering::Acquire), "decode error must abort internal transfer flag");
            if !internal_cancel.load(Ordering::Acquire) {
                pages_delivered += 1;
                on_page(WiaPage { bytes: vec![1, 2, 3], format: WiaImageFormat::Unknown, dpi: 300.0 });
                Ok(())
            } else {
                Err(WiaError::Cancelled)
            }
        });

        assert_eq!(pages_delivered, 1);
        assert!(matches!(res, Err(ScanError::Image(_))), "expected ScanError::Image, got {res:?}");
        assert!(!cancel.load(Ordering::Acquire), "caller cancel flag must remain false on decode error");
        assert!(matches!(events.lock().unwrap().last(), Some(ScanEvent::Error(_))));
    }

    #[test]
    fn test_wia_external_cancel_propagates_to_internal_transfer_flag() {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let req = ScanRequest { device_id: "wia-dev".into(), backend: ScanBackendKind::Wia, ..Default::default() };

        let res = scan_with_acquire(&req, Arc::clone(&cancel), &|ev| sink.lock().unwrap().push(ev), |_opts, internal_cancel, _on_page| {
            cancel_bg.store(true, Ordering::Release);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !internal_cancel.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(internal_cancel.load(Ordering::Acquire), "external cancel should propagate to internal_cancel");
            Err(WiaError::Cancelled)
        });

        assert_eq!(res, Err(ScanError::Cancelled));
        assert!(matches!(events.lock().unwrap().last(), Some(ScanEvent::Cancelled)));
    }
}
