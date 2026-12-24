//! Scanner document creation, append-with-undo, deskew, and automatic OCR integration.

use std::borrow::Cow;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

pub use pdfcraft_scan::{
    ColorMode, EsclBackend, PaperSize, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanManager, ScanRequest, ScanSource, ScannedPage,
    WsdBackend,
};

use crate::ocr::{EngineChoice, LANGUAGES, OcrSettings};
use crate::{DocId, Edit, EditError, FieldConflicts, Session};

const MAX_SCAN_DECODE_SIDE: u32 = 20_000;
const MAX_SCAN_DECODE_PIXELS: u64 = 200_000_000;
const MAX_SCAN_DECODE_BYTES: u64 = 1 << 30;
const FALLBACK_SCAN_DPI: f64 = 300.0;

/// Optional post-processing applied when importing [`ScannedPage`]s into the engine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanPostProcess {
    /// Straighten slightly skewed page rasters before building PDF pages.
    pub auto_deskew: bool,
    /// Optional OCR language code (for example `"th"`, `"en"`, or `"th+en"`).
    pub auto_ocr_language: Option<String>,
}

/// Parses a CLI/automation colour mode string (`"color"`, `"gray"`/`"grayscale"`, `"bw"`/`"blackwhite"`).
pub fn parse_color_mode(value: &str) -> Result<ColorMode, EditError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "color" | "colour" => Ok(ColorMode::Color),
        "gray" | "grey" | "grayscale" | "greyscale" => Ok(ColorMode::Grayscale),
        "bw" | "b&w" | "blackwhite" | "black-white" | "mono" | "monochrome" => Ok(ColorMode::BlackWhite),
        _ => Err(EditError::Invalid(format!("unknown scan color mode `{value}` (expected color, gray, or bw)"))),
    }
}

/// Parses a CLI/automation paper source string (`"flatbed"`, `"adf"`, `"duplex"`).
pub fn parse_scan_source(value: &str) -> Result<ScanSource, EditError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "flatbed" => Ok(ScanSource::Flatbed),
        "adf" => Ok(ScanSource::Adf),
        "duplex" => Ok(ScanSource::Duplex),
        _ => Err(EditError::Invalid(format!("unknown scan source `{value}` (expected flatbed, adf, or duplex)"))),
    }
}

/// Parses a CLI/automation paper size string (`"a4"`, `"letter"`, `"legal"`, `"auto"`).
pub fn parse_paper_size(value: &str) -> Result<PaperSize, EditError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "a4" => Ok(PaperSize::A4),
        "letter" => Ok(PaperSize::Letter),
        "legal" => Ok(PaperSize::Legal),
        "auto" => Ok(PaperSize::Auto),
        _ => Err(EditError::Invalid(format!("unknown paper size `{value}` (expected a4, letter, legal, or auto)"))),
    }
}

/// Validates an optional OCR language code against the supported OCR languages.
pub fn validate_ocr_language(language: Option<&str>) -> Result<(), EditError> {
    if let Some(lang) = language
        && !LANGUAGES.iter().any(|(code, _)| *code == lang)
    {
        return Err(EditError::Invalid(format!("unsupported OCR language `{lang}`")));
    }
    Ok(())
}

/// Output of [`discover_scanners`]: the configured manager, discovered devices, and per-backend errors.
pub struct DiscoveredScanners {
    /// Manager configured for the backends that ran discovery (or explicit eSCL endpoint).
    pub manager: ScanManager,
    /// Discovered or probed scanner devices.
    pub devices: Vec<ScanDevice>,
    /// Non-fatal per-backend discovery failures.
    pub errors: Vec<(ScanBackendKind, ScanError)>,
}

/// Discovers scanners from all default backends, or probes `escl` (falling back to WSD) directly if provided.
pub fn discover_scanners(escl: Option<&str>) -> Result<DiscoveredScanners, EditError> {
    if let Some(endpoint) = escl {
        let dev = match EsclBackend::probe_endpoint(endpoint) {
            Ok(dev) => {
                let mut manager = ScanManager::new();
                manager.register(EsclBackend::with_endpoints(vec![dev.id.clone()]));
                return Ok(DiscoveredScanners { manager, devices: vec![dev], errors: Vec::new() });
            }
            Err(escl_err) => match WsdBackend::probe_endpoint(endpoint) {
                Ok(dev) => dev,
                Err(_) => return Err(map_scan_error(escl_err)),
            },
        };
        let mut manager = ScanManager::new();
        manager.register(WsdBackend::with_endpoints(vec![dev.id.clone()]));
        return Ok(DiscoveredScanners { manager, devices: vec![dev], errors: Vec::new() });
    }
    let manager = ScanManager::with_default_backends();
    let (devices, errors) = manager.discover_all_with_errors();
    Ok(DiscoveredScanners { manager, devices, errors })
}

fn strip_backend_label(name: &str) -> &str {
    for kind in [ScanBackendKind::Wia, ScanBackendKind::Twain32, ScanBackendKind::Escl, ScanBackendKind::Wsd, ScanBackendKind::Mock] {
        let suffix = format!(" ({})", kind.label());
        if let Some(base) = name.strip_suffix(&suffix) {
            return base.trim();
        }
    }
    name.trim()
}

/// Matches a user-supplied scanner id or name against discovered devices.
pub fn find_device<'a>(devices: &'a [ScanDevice], query: &str) -> Result<&'a ScanDevice, EditError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(EditError::Invalid("scanner device name or id cannot be empty".into()));
    }
    if let Some(dev) = devices.iter().find(|d| d.id == trimmed) {
        return Ok(dev);
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(dev) = devices.iter().find(|d| d.name.to_ascii_lowercase() == lower || strip_backend_label(&d.name).to_ascii_lowercase() == lower) {
        return Ok(dev);
    }
    let partial: Vec<&ScanDevice> =
        devices.iter().filter(|d| d.name.to_ascii_lowercase().contains(&lower) || d.id.to_ascii_lowercase().contains(&lower)).collect();
    match partial.as_slice() {
        [only] => Ok(only),
        [] => Err(EditError::Scan(ScanError::DeviceNotFound(trimmed.to_string()))),
        _ => Err(EditError::Invalid(format!("multiple scanners match `{trimmed}`; pass an exact device id"))),
    }
}

/// Acquires all pages from `manager` for `req` synchronously and collects errors or cancellation.
pub fn acquire_pages(manager: &ScanManager, req: &ScanRequest) -> Result<Vec<ScannedPage>, EditError> {
    let cancel = Arc::new(AtomicBool::new(false));
    let pages: Mutex<Vec<ScannedPage>> = Mutex::new(Vec::new());
    let scan_err: Mutex<Option<String>> = Mutex::new(None);
    let outcome = manager.start_scan(req, cancel, &|event| match event {
        ScanEvent::Page(page) => {
            if let Ok(mut guard) = pages.lock() {
                guard.push(page);
            }
        }
        ScanEvent::Error(msg) => {
            if let Ok(mut guard) = scan_err.lock() {
                *guard = Some(msg);
            }
        }
        ScanEvent::Progress { .. } | ScanEvent::Done { .. } | ScanEvent::Cancelled => {}
    });
    if let Err(err) = outcome {
        return Err(map_scan_error(err));
    }
    if let Ok(guard) = scan_err.lock()
        && let Some(msg) = guard.as_deref()
    {
        return Err(EditError::Invalid(msg.to_string()));
    }
    let collected = pages.into_inner().map_err(|_| EditError::Invalid("failed to collect scanned pages".into()))?;
    if collected.is_empty() {
        return Err(EditError::Scan(ScanError::EmptyPages));
    }
    Ok(collected)
}

impl Session {
    /// Converts `pages` into a new PDF document, runs optional deskew/OCR post-processing, and opens
    /// it in the session as a new unsaved document with an empty undo stack.
    pub fn create_from_scanned_pages(&mut self, pages: &[ScannedPage], post: &ScanPostProcess) -> Result<DocId, EditError> {
        validate_post_process(post)?;
        let prepared = prepare_pages(pages, post.auto_deskew)?;
        let raw_pdf = Arc::new(pdfcraft_scan::pages_to_pdf_bytes(&prepared, FALLBACK_SCAN_DPI).map_err(map_scan_error)?);
        let final_pdf = if let Some(lang) = post.auto_ocr_language.as_deref() {
            let mut scratch = Session::new();
            if let Some(clock) = self.clock {
                scratch = scratch.with_clock(clock);
            }
            let scratch_id = scratch.open_new("Scanned.pdf", raw_pdf).map_err(|e| EditError::Reopen(e.to_string()))?;
            let settings = ocr_settings_for_scan(lang);
            scratch.recognize_text(scratch_id, &[], settings).map_err(EditError::Invalid)?;
            scratch.save_full_bytes(scratch_id)?
        } else {
            raw_pdf
        };
        self.open_new("Scanned.pdf", final_pdf).map_err(|e| EditError::Reopen(e.to_string()))
    }

    /// Converts `pages` with optional deskew/OCR post-processing and appends them to `doc` as a
    /// single undoable edit, returning the number of appended pages.
    pub fn append_scanned_pages(&mut self, doc: DocId, pages: &[ScannedPage], post: &ScanPostProcess) -> Result<usize, EditError> {
        validate_post_process(post)?;
        let target = self.get(doc).ok_or(EditError::NoDocument)?;
        if let Some(reason) = &target.read_only_reason {
            return Err(EditError::ReadOnly(reason.clone()));
        }
        let before_count = target.info.pages.len();

        let prepared = prepare_pages(pages, post.auto_deskew)?;
        let added_count = prepared.len();
        let pdf_bytes = Arc::new(pdfcraft_scan::pages_to_pdf_bytes(&prepared, FALLBACK_SCAN_DPI).map_err(map_scan_error)?);

        let ocr_edits = collect_ocr_edits(&pdf_bytes, before_count, post.auto_ocr_language.as_deref())?;
        let insert = Edit::InsertPagesFrom {
            name: "scan.pdf".into(),
            bytes: pdf_bytes,
            pages: None,
            at: before_count,
            field_conflicts: FieldConflicts::Rename,
        };
        let edit = if ocr_edits.is_empty() {
            insert
        } else {
            let mut edits = Vec::with_capacity(1 + ocr_edits.len());
            edits.push(insert);
            edits.extend(ocr_edits);
            Edit::Batch { label: "Insert scanned pages".into(), edits }
        };

        self.apply(doc, edit)?;
        Ok(added_count)
    }
}

fn validate_post_process(post: &ScanPostProcess) -> Result<(), EditError> {
    validate_ocr_language(post.auto_ocr_language.as_deref())
}

fn map_scan_error(err: ScanError) -> EditError {
    match err {
        ScanError::Cancelled => EditError::Cancelled,
        other => EditError::Scan(other),
    }
}

fn ocr_settings_for_scan(lang: &str) -> OcrSettings {
    OcrSettings {
        dpi: FALLBACK_SCAN_DPI as f32,
        language: lang.to_string(),
        skip_text_pages: false,
        force_ocr: true,
        engine: EngineChoice::Auto,
        deskew: false,
        ..OcrSettings::default()
    }
}

fn collect_ocr_edits(pdf_bytes: &Arc<Vec<u8>>, page_offset: usize, lang: Option<&str>) -> Result<Vec<Edit>, EditError> {
    let Some(lang) = lang else {
        return Ok(Vec::new());
    };
    let mut scratch = Session::new();
    let scratch_id = scratch.open_new("scan.pdf", pdf_bytes.clone()).map_err(|e| EditError::Reopen(e.to_string()))?;
    let settings = ocr_settings_for_scan(lang);
    let job = scratch.ocr_job(scratch_id, &[], settings).ok_or(EditError::NoDocument)?;
    let recs = crate::ocr::recognizers(&job.settings).map_err(EditError::Invalid)?;
    let found = job.run(&recs, |_, _| true);
    Ok(found.into_iter().filter(|p| !p.words.is_empty()).map(|p| Edit::AddOcrText { page: page_offset + p.page, words: p.words }).collect())
}

fn prepare_pages<'a>(pages: &'a [ScannedPage], auto_deskew: bool) -> Result<Cow<'a, [ScannedPage]>, EditError> {
    if pages.is_empty() {
        return Err(EditError::Scan(ScanError::EmptyPages));
    }
    if !auto_deskew {
        return Ok(Cow::Borrowed(pages));
    }
    let mut out = Vec::with_capacity(pages.len());
    for (idx, page) in pages.iter().enumerate() {
        out.push(deskew_single_page(page, idx + 1)?);
    }
    Ok(Cow::Owned(out))
}

fn exif_orientation_for_rotation(rotation_deg: u16, page_no: usize) -> Result<Option<u16>, EditError> {
    match rotation_deg % 360 {
        0 => Ok(None),
        90 => Ok(Some(6)),
        180 => Ok(Some(3)),
        270 => Ok(Some(8)),
        _ => Err(EditError::Scan(ScanError::InvalidInput(format!(
            "page {page_no} has unsupported rotation {rotation_deg} deg (expected 0, 90, 180, or 270)"
        )))),
    }
}

fn deskew_single_page(page: &ScannedPage, page_no: usize) -> Result<ScannedPage, EditError> {
    if page.png_bytes.is_empty() {
        return Err(EditError::Scan(ScanError::InvalidInput(format!("page {page_no} has empty image bytes"))));
    }
    let orient = exif_orientation_for_rotation(page.rotation_deg, page_no)?;
    let limits = craft_image_codecs::Limits::new(MAX_SCAN_DECODE_SIDE, MAX_SCAN_DECODE_SIDE, MAX_SCAN_DECODE_PIXELS, MAX_SCAN_DECODE_BYTES);
    let decode_opts = craft_image_codecs::DecodeOptions { keep_orientation: true, limits };
    let decoded = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Png, &page.png_bytes, &decode_opts)
        .map_err(|e| EditError::Scan(ScanError::Image(format!("page {page_no}: {e}"))))?;
    let upright = match orient {
        Some(o) => decoded.oriented(o).map_err(|e| EditError::Scan(ScanError::Image(format!("page {page_no}: {e}"))))?,
        None => decoded,
    };

    let source_dpi = pdfcraft_scan::clamp_dpi(page.dpi, FALLBACK_SCAN_DPI) as f32;
    let ocr_image = pdfcraft_ocr::OcrImage::new(upright.width(), upright.height(), upright.to_rgba8())
        .map_err(|e| EditError::Invalid(format!("page {page_no}: {e}")))?;
    let opts = pdfcraft_ocr::preprocess::PreprocessOptions { deskew: true, ..Default::default() };
    let pre = pdfcraft_ocr::preprocess::preprocess(ocr_image, source_dpi, &opts).map_err(|e| EditError::Invalid(format!("page {page_no}: {e}")))?;

    if orient.is_none() && pre.inverse_transform == pdfcraft_ocr::preprocess::InverseTransform::identity() {
        return Ok(page.clone());
    }

    let (width, height, dpi) = (pre.image.width(), pre.image.height(), pre.dpi);
    let mut out_img = rgba_to_compact_image(width, height, pre.image.rgba())?;
    out_img.meta.dpi = Some((dpi, dpi));
    let enc_opts =
        craft_image_codecs::EncodeOptions { png_compression: craft_image_codecs::PngCompression::Fast, embed_metadata: true, ..Default::default() };
    let png_bytes = craft_image_codecs::encode(&out_img, craft_image_codecs::Format::Png, &enc_opts)
        .map_err(|e| EditError::Scan(ScanError::Image(format!("page {page_no}: {e}"))))?;

    Ok(ScannedPage { png_bytes, width, height, dpi: f64::from(dpi), rotation_deg: 0 })
}

fn rgba_to_compact_image(width: u32, height: u32, rgba: &[u8]) -> Result<craft_image_codecs::Image, EditError> {
    let pixels = rgba.as_chunks::<4>().0;
    let opaque = pixels.iter().all(|px| px[3] == 255);
    let (layout, data) = if opaque {
        (craft_image_codecs::ChannelLayout::Rgb, pixels.iter().flat_map(|px| [px[0], px[1], px[2]]).collect::<Vec<u8>>())
    } else {
        (craft_image_codecs::ChannelLayout::Rgba, rgba.to_vec())
    };
    craft_image_codecs::Image::from_u8(width, height, layout, data).map_err(|e| EditError::Scan(ScanError::Image(e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png(width: u32, height: u32, gray: u8) -> Vec<u8> {
        let mut img =
            craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Gray, vec![gray; (width * height) as usize])
                .unwrap();
        img.meta.dpi = Some((300.0, 300.0));
        let opts = craft_image_codecs::EncodeOptions {
            png_compression: craft_image_codecs::PngCompression::Fast,
            embed_metadata: true,
            ..Default::default()
        };
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &opts).unwrap()
    }

    #[test]
    fn test_create_scan_command_registered_in_catalog() {
        let cmd = crate::commands::command("create.scan").expect("create.scan should be registered in COMMANDS");
        assert_eq!(cmd.menu, Some("File"));
        assert_eq!(cmd.label, "Create PDF from Scanner…");
    }

    #[test]
    fn test_append_scanned_pages_is_single_undoable_operation() {
        let mut session = Session::new().with_clock(|| 1_700_000_000);
        let blank = session.create_blank(595.0, 842.0, 2).unwrap();
        let doc = session.open_new("base.pdf", blank).unwrap();
        assert_eq!(session.get(doc).unwrap().info.pages.len(), 2);

        let pages = vec![
            ScannedPage { png_bytes: sample_png(2480, 3508, 250), width: 2480, height: 3508, dpi: 300.0, rotation_deg: 0 },
            ScannedPage { png_bytes: sample_png(2480, 3508, 240), width: 2480, height: 3508, dpi: 300.0, rotation_deg: 0 },
        ];
        let added = session.append_scanned_pages(doc, &pages, &ScanPostProcess::default()).unwrap();
        assert_eq!(added, 2);
        assert_eq!(session.get(doc).unwrap().info.pages.len(), 4);

        session.undo(doc).unwrap();
        assert_eq!(session.get(doc).unwrap().info.pages.len(), 2, "single undo should remove all appended scanned pages");

        session.redo(doc).unwrap();
        assert_eq!(session.get(doc).unwrap().info.pages.len(), 4, "single redo should restore all appended scanned pages");
    }

    fn render_skewed_thai_page(phrase: &str) -> Option<ScannedPage> {
        if !pdfcraft_ocr::PaddleThaiRecognizer::models_present() {
            eprintln!("skipped: Thai OCR models not installed");
            return None;
        }
        let font_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts/Sarabun-Regular.ttf");
        if !font_path.is_file() {
            eprintln!("skipped: Sarabun-Regular.ttf not installed at {}", font_path.display());
            return None;
        }

        let font_bytes = std::fs::read(font_path).unwrap();
        let px_size = 44.0f64;
        let shaped = pdfcraft_fonts::source_shaping::shape(&font_bytes, phrase).unwrap();
        let pad = (px_size * 1.5).ceil() as i32;
        let width = ((shaped.advance * px_size).ceil() as i32 + pad * 2).max(128) as u32;
        let height = ((px_size * 3.0).ceil() as i32 + pad * 2).max(128) as u32;
        let baseline_y = f64::from(pad) + px_size * 1.6;
        let mut rgba = vec![255u8; (width * height * 4) as usize];
        let mut polys: Vec<Vec<[f64; 2]>> = Vec::new();
        for glyph in &shaped.glyphs {
            let outline = pdfcraft_fonts::face_glyph(&font_bytes, glyph.id.to_u32()).unwrap();
            let ox = f64::from(pad) + glyph.position[0] * px_size;
            let oy = baseline_y - glyph.position[1] * px_size;
            for contour in &outline.contours {
                polys.push(contour.iter().map(|p| [ox + p[0] * px_size, oy - p[1] * px_size]).collect());
            }
        }
        for py in 0..height {
            for px in 0..width {
                let mut hits = 0u8;
                for sy in [0.25, 0.75] {
                    for sx in [0.25, 0.75] {
                        let x = f64::from(px) + sx;
                        let y = f64::from(py) + sy;
                        let mut inside = false;
                        for poly in &polys {
                            let n = poly.len();
                            if n < 3 {
                                continue;
                            }
                            let mut j = n - 1;
                            for i in 0..n {
                                let (xi, yi) = (poly[i][0], poly[i][1]);
                                let (xj, yj) = (poly[j][0], poly[j][1]);
                                if ((yi > y) != (yj > y)) && (x < (xj - xi) * (y - yi) / (yj - yi) + xi) {
                                    inside = !inside;
                                }
                                j = i;
                            }
                        }
                        if inside {
                            hits += 1;
                        }
                    }
                }
                if hits > 0 {
                    let shade = (255.0 * (1.0 - f32::from(hits) / 4.0)).round().clamp(0.0, 255.0) as u8;
                    let off = ((py * width + px) * 4) as usize;
                    rgba[off] = shade;
                    rgba[off + 1] = shade;
                    rgba[off + 2] = shade;
                }
            }
        }

        // Introduce a small 1.8-degree skew around center to exercise auto_deskew.
        let angle = 1.8f64.to_radians();
        let (cos_a, sin_a) = (angle.cos(), angle.sin());
        let (cx, cy) = (f64::from(width) / 2.0, f64::from(height) / 2.0);
        let mut skewed = vec![255u8; rgba.len()];
        for py in 0..height {
            for px in 0..width {
                let dx = f64::from(px) - cx;
                let dy = f64::from(py) - cy;
                let sx = (cx + dx * cos_a + dy * sin_a).round() as i32;
                let sy = (cy - dx * sin_a + dy * cos_a).round() as i32;
                if sx >= 0 && sx < width as i32 && sy >= 0 && sy < height as i32 {
                    let src_off = ((sy as u32 * width + sx as u32) * 4) as usize;
                    let dst_off = ((py * width + px) * 4) as usize;
                    skewed[dst_off..dst_off + 4].copy_from_slice(&rgba[src_off..src_off + 4]);
                }
            }
        }

        let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Rgba, skewed).unwrap();
        img.meta.dpi = Some((300.0, 300.0));
        let png_bytes = craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap();
        Some(ScannedPage { png_bytes, width, height, dpi: 300.0, rotation_deg: 0 })
    }

    #[test]
    fn test_create_from_scanned_pages_with_deskew_and_thai_ocr() {
        let Some(page) = render_skewed_thai_page("ทดสอบสแกนเอกสารภาษาไทย ๒๕๖๙") else {
            return;
        };
        let mut session = Session::new().with_clock(|| 1_700_000_000);
        let doc = session.create_from_scanned_pages(&[page], &ScanPostProcess { auto_deskew: true, auto_ocr_language: Some("th".into()) }).unwrap();
        let state = session.get(doc).unwrap();
        assert_eq!(state.undo_depth(), 0, "initial scan OCR must not push an undoable step onto a brand-new scan");
        assert!(state.can_undo().is_none(), "Ctrl+Z must not strip OCR from a brand-new scanned PDF");
        let extracted = &crate::tests::page_texts(&session, doc)[0];
        let has_thai = extracted.chars().any(|c| ('\u{0E01}'..='\u{0E5B}').contains(&c));
        assert!(has_thai, "expected Thai OCR text layer on deskewed scanned page, got {extracted:?}");
    }

    #[test]
    fn test_append_scanned_pages_with_deskew_and_thai_ocr_is_single_undoable_operation() {
        let Some(page) = render_skewed_thai_page("เอกสารทดสอบ ๒๕๖๙") else {
            return;
        };
        let mut session = Session::new().with_clock(|| 1_700_000_000);
        let blank = session.create_blank(595.0, 842.0, 1).unwrap();
        let doc = session.open_new("base.pdf", blank).unwrap();

        let added = session.append_scanned_pages(doc, &[page], &ScanPostProcess { auto_deskew: true, auto_ocr_language: Some("th".into()) }).unwrap();
        assert_eq!(added, 1);
        let texts = crate::tests::page_texts(&session, doc);
        assert_eq!(texts.len(), 2);
        assert!(texts[1].chars().any(|c| ('\u{0E01}'..='\u{0E5B}').contains(&c)), "appended page missing Thai OCR text: {:?}", texts[1]);

        session.undo(doc).unwrap();
        assert_eq!(session.get(doc).unwrap().info.pages.len(), 1);
        session.redo(doc).unwrap();
        let redone = crate::tests::page_texts(&session, doc);
        assert_eq!(redone.len(), 2);
        assert!(redone[1].chars().any(|c| ('\u{0E01}'..='\u{0E5B}').contains(&c)), "redone page missing Thai OCR text: {:?}", redone[1]);
    }

    #[test]
    fn test_scan_rejects_empty_pages_and_unknown_ocr_language() {
        let mut session = Session::new().with_clock(|| 1_700_000_000);
        let empty = session.create_from_scanned_pages(&[], &ScanPostProcess::default());
        assert!(matches!(empty, Err(EditError::Scan(ScanError::EmptyPages))), "got {empty:?}");

        let bad_lang = session.create_from_scanned_pages(
            &[ScannedPage { png_bytes: sample_png(100, 100, 255), width: 100, height: 100, dpi: 300.0, rotation_deg: 0 }],
            &ScanPostProcess { auto_deskew: false, auto_ocr_language: Some("zz".into()) },
        );
        assert!(matches!(bad_lang, Err(EditError::Invalid(_))), "got {bad_lang:?}");
    }

    fn make_straight_text_like_page(width: u32, height: u32) -> ScannedPage {
        let mut data = vec![250u8; (width as usize) * (height as usize) * 3];
        for y in (160..height.saturating_sub(160)).step_by(56) {
            for dy in 0..14 {
                let row = ((y + dy) as usize) * (width as usize) * 3;
                for x in 180..width.saturating_sub(180) as usize {
                    if (x / 16) % 4 != 0 {
                        let off = row + x * 3;
                        data[off] = 24;
                        data[off + 1] = 24;
                        data[off + 2] = 28;
                    }
                }
            }
        }
        let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Rgb, data).unwrap();
        img.meta.dpi = Some((300.0, 300.0));
        let opts = craft_image_codecs::EncodeOptions {
            png_compression: craft_image_codecs::PngCompression::Fast,
            embed_metadata: true,
            ..Default::default()
        };
        let png_bytes = craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &opts).unwrap();
        ScannedPage { png_bytes, width, height, dpi: 300.0, rotation_deg: 0 }
    }

    fn summarize_ms(samples: &mut [f64]) -> (f64, f64, f64) {
        samples.sort_by(f64::total_cmp);
        let min = samples[0];
        let median = samples[samples.len() / 2];
        let mean = samples.iter().sum::<f64>() / samples.len() as f64;
        (min, median, mean)
    }

    #[test]
    #[ignore]
    fn bench_engine_scan_create_300dpi() {
        let straight = make_straight_text_like_page(2480, 3508);
        let pages = vec![straight.clone(), straight];

        let mut session = Session::new().with_clock(|| 1_700_000_000);
        // Warmup
        let _ = session.create_from_scanned_pages(&pages, &ScanPostProcess { auto_deskew: false, auto_ocr_language: None }).unwrap();
        let _ = session.create_from_scanned_pages(&pages, &ScanPostProcess { auto_deskew: true, auto_ocr_language: None }).unwrap();

        let mut no_deskew_ms = Vec::with_capacity(5);
        let mut deskew_noop_ms = Vec::with_capacity(5);
        for _ in 0..5 {
            let mut s = Session::new().with_clock(|| 1_700_000_000);
            let t0 = std::time::Instant::now();
            let _ = s.create_from_scanned_pages(&pages, &ScanPostProcess { auto_deskew: false, auto_ocr_language: None }).unwrap();
            no_deskew_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = std::time::Instant::now();
            let _ = s.create_from_scanned_pages(&pages, &ScanPostProcess { auto_deskew: true, auto_ocr_language: None }).unwrap();
            deskew_noop_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
        }
        let (min0, med0, mean0) = summarize_ms(&mut no_deskew_ms);
        let (min1, med1, mean1) = summarize_ms(&mut deskew_noop_ms);
        eprintln!(
            "BENCH_ENGINE_SCAN_CREATE_2PAGES_300DPI: no_deskew min={min0:.2}ms median={med0:.2}ms mean={mean0:.2}ms | deskew_straight min={min1:.2}ms median={med1:.2}ms mean={mean1:.2}ms"
        );
    }
}
