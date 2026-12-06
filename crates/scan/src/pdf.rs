use std::borrow::Cow;

use pdfcraft_cos::{Dict, Document, Object, SaveOptions, Stream, write_full};
use pdfcraft_create::{ImageResolution, from_images_with_resolution, image_xobject};

use crate::types::{ScanError, ScannedPage};

/// Default fallback resolution in dots per inch when a page reports zero, negative, or non-finite DPI.
pub const DEFAULT_FALLBACK_DPI: f64 = 300.0;
/// Minimum allowed effective DPI when sizing PDF pages.
pub const MIN_DPI: f64 = 72.0;
/// Maximum allowed effective DPI when sizing PDF pages.
pub const MAX_DPI: f64 = 1200.0;
/// Maximum single pixel dimension accepted for scanned pages.
pub const MAX_PAGE_SIDE_PX: u32 = 20_000;
/// Maximum pixel area accepted for a single scanned page (200 MP, covering Legal @ 1200 DPI).
pub const MAX_TOTAL_PIXELS: u64 = 200_000_000;
/// Maximum decoded pixel buffer size allowed per page (1 GiB).
const MAX_DECODED_BYTES: u64 = 1 << 30;
/// Maximum page side allowed by PDF specification (ISO 32000-2 Annex C: 14,400 units).
const MAX_PDF_SIDE_PT: f64 = 14_400.0;

struct PreparedPage<'a> {
    name: String,
    png_bytes: Cow<'a, [u8]>,
    width: u32,
    height: u32,
    dpi: f64,
}

/// Normalizes and clamps `dpi` to [`MIN_DPI`]..=[`MAX_DPI`], falling back to `fallback_dpi` (or [`DEFAULT_FALLBACK_DPI`]).
pub fn clamp_dpi(dpi: f64, fallback_dpi: f64) -> f64 {
    let fb = if fallback_dpi.is_finite() && fallback_dpi > 0.0 { fallback_dpi.clamp(MIN_DPI, MAX_DPI) } else { DEFAULT_FALLBACK_DPI };
    if dpi.is_finite() && dpi > 0.0 { dpi.clamp(MIN_DPI, MAX_DPI) } else { fb }
}

/// Converts a sequence of scanned PNG pages into a DPI-accurate multi-page PDF byte vector.
pub fn pages_to_pdf_bytes(pages: &[ScannedPage], fallback_dpi: f64) -> Result<Vec<u8>, ScanError> {
    if pages.is_empty() {
        return Err(ScanError::EmptyPages);
    }

    let mut prepared = Vec::with_capacity(pages.len());
    for (idx, page) in pages.iter().enumerate() {
        prepared.push(prepare_page(page, idx + 1, fallback_dpi)?);
    }

    let first_dpi = prepared[0].dpi;
    let uniform_dpi = prepared.iter().all(|p| p.dpi.to_bits() == first_dpi.to_bits());
    let doc = if uniform_dpi { build_uniform_dpi_doc(prepared, first_dpi)? } else { build_mixed_dpi_doc(&prepared)? };
    write_full(&doc, &SaveOptions::default()).map_err(|e| ScanError::Pdf(e.to_string()))
}

fn decode_limits() -> craft_image_codecs::Limits {
    craft_image_codecs::Limits::new(MAX_PAGE_SIDE_PX, MAX_PAGE_SIDE_PX, MAX_TOTAL_PIXELS, MAX_DECODED_BYTES)
}

fn validate_dimensions(w: u32, h: u32, label: &str, page_no: usize) -> Result<(), ScanError> {
    if w > MAX_PAGE_SIDE_PX || h > MAX_PAGE_SIDE_PX {
        return Err(ScanError::InvalidInput(format!("page {page_no} {label} dimensions {w}x{h} exceed {MAX_PAGE_SIDE_PX}-px side limit")));
    }
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    if pixels > MAX_TOTAL_PIXELS {
        return Err(ScanError::InvalidInput(format!("page {page_no} {label} pixel area {pixels} exceeds {MAX_TOTAL_PIXELS}-px limit")));
    }
    Ok(())
}

fn orientation_for_rotation(rotation_deg: u16, page_no: usize) -> Result<Option<u16>, ScanError> {
    match rotation_deg % 360 {
        0 => Ok(None),
        90 => Ok(Some(6)),
        180 => Ok(Some(3)),
        270 => Ok(Some(8)),
        _ => Err(ScanError::InvalidInput(format!("page {page_no} has unsupported rotation {rotation_deg} deg (expected 0, 90, 180, or 270)"))),
    }
}

fn prepare_page<'a>(page: &'a ScannedPage, page_no: usize, fallback_dpi: f64) -> Result<PreparedPage<'a>, ScanError> {
    if page.png_bytes.is_empty() {
        return Err(ScanError::InvalidInput(format!("page {page_no} has empty image bytes")));
    }
    validate_dimensions(page.width, page.height, "declared", page_no)?;
    if craft_image_codecs::detect(&page.png_bytes) != Some(craft_image_codecs::Format::Png) {
        return Err(ScanError::Image(format!("page {page_no} is not a valid PNG image")));
    }
    let (w, h) = craft_image_codecs::probe_size(&page.png_bytes).map_err(|e| ScanError::Image(format!("page {page_no}: {e}")))?;
    if w == 0 || h == 0 {
        return Err(ScanError::Image(format!("page {page_no} has zero pixel dimensions")));
    }
    validate_dimensions(w, h, "probed", page_no)?;

    let dpi = clamp_dpi(page.dpi, fallback_dpi);
    let orient = orientation_for_rotation(page.rotation_deg, page_no)?;
    let name = format!("scan-page-{page_no}.png");

    if let Some(o) = orient {
        let decode_opts = craft_image_codecs::DecodeOptions { keep_orientation: true, limits: decode_limits() };
        let img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Png, &page.png_bytes, &decode_opts)
            .map_err(|e| ScanError::Image(format!("page {page_no}: {e}")))?;
        let mut rotated = img.oriented(o).map_err(|e| ScanError::Image(format!("page {page_no}: {e}")))?;
        rotated.meta.dpi = Some((dpi as f32, dpi as f32));
        let (rw, rh) = (rotated.width(), rotated.height());
        let enc_opts = craft_image_codecs::EncodeOptions {
            png_compression: craft_image_codecs::PngCompression::Fast,
            embed_metadata: true,
            ..Default::default()
        };
        let png_bytes = craft_image_codecs::encode(&rotated, craft_image_codecs::Format::Png, &enc_opts)
            .map_err(|e| ScanError::Image(format!("page {page_no}: {e}")))?;
        return Ok(PreparedPage { name, png_bytes: Cow::Owned(png_bytes), width: rw, height: rh, dpi });
    }

    Ok(PreparedPage { name, png_bytes: Cow::Borrowed(&page.png_bytes), width: w, height: h, dpi })
}

fn build_uniform_dpi_doc(pages: Vec<PreparedPage<'_>>, dpi: f64) -> Result<Document, ScanError> {
    let images: Vec<(String, Vec<u8>)> = pages.into_iter().map(|p| (p.name, p.png_bytes.into_owned())).collect();
    from_images_with_resolution(&images, ImageResolution::Dpi(dpi)).map_err(|e| ScanError::Pdf(e.to_string()))
}

fn page_points(px_w: u32, px_h: u32, dpi: f64) -> (f64, f64) {
    let raw_w = f64::from(px_w) * 72.0 / dpi;
    let raw_h = f64::from(px_h) * 72.0 / dpi;
    let scale = (MAX_PDF_SIDE_PT / raw_w.max(raw_h)).min(1.0);
    (raw_w * scale, raw_h * scale)
}

fn build_mixed_dpi_doc(pages: &[PreparedPage<'_>]) -> Result<Document, ScanError> {
    let mut doc = Document::new_empty();
    let tree = doc
        .root()
        .and_then(|r| doc.get(r).as_dict().and_then(|d| d.reference(b"Pages")))
        .ok_or_else(|| ScanError::Pdf("new document has no page tree".into()))?;
    let mut kids = Vec::with_capacity(pages.len());

    for p in pages {
        let (xr, _) = image_xobject(&mut doc, &p.name, &p.png_bytes).map_err(|e| ScanError::Pdf(e.to_string()))?;
        let (w, h) = page_points(p.width, p.height, p.dpi);
        let mut xobj = Dict::new();
        xobj.set(b"Im0".to_vec(), Object::Ref(xr));
        let mut res = Dict::new();
        res.set(b"XObject".to_vec(), Object::Dict(xobj));

        let content = format!("q {w:.3} 0 0 {h:.3} 0 0 cm /Im0 Do Q\n").into_bytes();
        let content_ref = doc.add(Object::Stream(Stream::flate(Dict::new(), &content)));

        let mut page = Dict::new();
        page.set(b"Type".to_vec(), Object::name("Page"));
        page.set(b"Parent".to_vec(), Object::Ref(tree));
        page.set(b"MediaBox".to_vec(), Object::Array(vec![0.into(), 0.into(), Object::Real(w), Object::Real(h)]));
        page.set(b"Resources".to_vec(), Object::Dict(res));
        page.set(b"Contents".to_vec(), Object::Ref(content_ref));
        kids.push(Object::Ref(doc.add(page)));
    }

    let count = i64::try_from(kids.len()).map_err(|_| ScanError::Pdf("too many pages".into()))?;
    doc.update_dict(tree, |d| {
        d.set(b"Count".to_vec(), Object::Int(count));
        d.set(b"Kids".to_vec(), Object::Array(kids));
    })
    .map_err(|e| ScanError::Pdf(e.to_string()))?;

    Ok(doc)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{DEFAULT_FALLBACK_DPI, MAX_PAGE_SIDE_PX, clamp_dpi, pages_to_pdf_bytes};
    use crate::types::{ScanError, ScannedPage};

    fn make_png(width: u32, height: u32, dpi: Option<f32>) -> Vec<u8> {
        let data = vec![255u8; (width as usize) * (height as usize)];
        let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Gray, data).unwrap();
        img.meta.dpi = dpi.map(|d| (d, d));
        let opts = craft_image_codecs::EncodeOptions {
            png_compression: craft_image_codecs::PngCompression::Fast,
            embed_metadata: dpi.is_some(),
            ..Default::default()
        };
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &opts).unwrap()
    }

    fn all_mediaboxes(pdf_bytes: &[u8]) -> Vec<[f64; 4]> {
        let doc = pdfcraft_cos::Document::open(Arc::new(pdf_bytes.to_vec())).unwrap();
        let root = doc.root().unwrap();
        let pages_ref = doc.get(root).as_dict().unwrap().reference(b"Pages").unwrap();
        let kids = doc.get(pages_ref).as_dict().unwrap().get(b"Kids").unwrap().as_array().unwrap().clone();
        kids.iter()
            .map(|kid| {
                let page = doc.resolve(kid).as_dict().cloned().unwrap();
                let mb = page.get(b"MediaBox").unwrap().as_array().unwrap();
                [mb[0].as_f64().unwrap(), mb[1].as_f64().unwrap(), mb[2].as_f64().unwrap(), mb[3].as_f64().unwrap()]
            })
            .collect()
    }

    fn first_page_mediabox(pdf_bytes: &[u8]) -> [f64; 4] {
        all_mediaboxes(pdf_bytes)[0]
    }

    fn first_page_image_dims(pdf_bytes: &[u8]) -> (i64, i64) {
        let doc = pdfcraft_cos::Document::open(Arc::new(pdf_bytes.to_vec())).unwrap();
        let root = doc.root().unwrap();
        let pages_ref = doc.get(root).as_dict().unwrap().reference(b"Pages").unwrap();
        let kids = doc.get(pages_ref).as_dict().unwrap().get(b"Kids").unwrap().as_array().unwrap().clone();
        let page = doc.resolve(&kids[0]).as_dict().cloned().unwrap();
        let res = doc.resolve(page.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
        let xobj = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
        let img = doc.resolve(xobj.get(b"Im0").unwrap());
        let dict = match &*img {
            pdfcraft_cos::Object::Stream(s) => &s.dict,
            _ => panic!("expected image stream for Im0"),
        };
        (dict.int(b"Width").unwrap(), dict.int(b"Height").unwrap())
    }

    #[test]
    fn test_pages_to_pdf_a4_300dpi_exact_mediabox() {
        let page = ScannedPage { png_bytes: make_png(2480, 3508, Some(300.0)), width: 2480, height: 3508, dpi: 300.0, rotation_deg: 0 };
        let pdf = pages_to_pdf_bytes(&[page], DEFAULT_FALLBACK_DPI).unwrap();
        let [x0, y0, x1, y1] = first_page_mediabox(&pdf);
        let width = x1 - x0;
        let height = y1 - y0;
        assert!((width - 595.2).abs() <= 0.5, "expected width ~595.2 pt, got {width}");
        assert!((height - 841.9).abs() <= 0.5, "expected height ~841.9 pt, got {height}");
        assert_eq!(first_page_image_dims(&pdf), (2480, 3508));
    }

    #[test]
    fn test_zero_or_nan_dpi_falls_back_cleanly() {
        let png = make_png(300, 600, None);
        for dpi in [0.0, f64::NAN, -72.0, f64::INFINITY] {
            let page = ScannedPage { png_bytes: png.clone(), width: 300, height: 600, dpi, rotation_deg: 0 };
            let pdf = pages_to_pdf_bytes(&[page], 300.0).unwrap();
            let [x0, y0, x1, y1] = first_page_mediabox(&pdf);
            let width = x1 - x0;
            let height = y1 - y0;
            assert!(width.is_finite() && width > 0.0, "invalid width {width} for dpi={dpi}");
            assert!(height.is_finite() && height > 0.0, "invalid height {height} for dpi={dpi}");
            assert!((width - 72.0).abs() <= 0.5, "expected 72 pt at fallback 300 DPI, got {width}");
            assert!((height - 144.0).abs() <= 0.5, "expected 144 pt at fallback 300 DPI, got {height}");
        }
        assert_eq!(clamp_dpi(f64::NAN, f64::NAN), DEFAULT_FALLBACK_DPI);
        assert_eq!(clamp_dpi(10.0, 300.0), 72.0);
        assert_eq!(clamp_dpi(2400.0, 300.0), 1200.0);
    }

    #[test]
    fn test_rotation_swaps_page_dimensions() {
        let portrait = make_png(120, 240, Some(300.0));
        let pdf_90 =
            pages_to_pdf_bytes(&[ScannedPage { png_bytes: portrait.clone(), width: 120, height: 240, dpi: 300.0, rotation_deg: 90 }], 300.0).unwrap();
        let [x0, y0, x1, y1] = first_page_mediabox(&pdf_90);
        assert!((x1 - x0) > (y1 - y0), "expected landscape MediaBox after 90 deg rotation, got {}x{}", x1 - x0, y1 - y0);
        assert_eq!(first_page_image_dims(&pdf_90), (240, 120));

        let pdf_270 =
            pages_to_pdf_bytes(&[ScannedPage { png_bytes: portrait.clone(), width: 120, height: 240, dpi: 300.0, rotation_deg: 270 }], 300.0)
                .unwrap();
        let [x0, y0, x1, y1] = first_page_mediabox(&pdf_270);
        assert!((x1 - x0) > (y1 - y0), "expected landscape MediaBox after 270 deg rotation, got {}x{}", x1 - x0, y1 - y0);

        let pdf_180 =
            pages_to_pdf_bytes(&[ScannedPage { png_bytes: portrait, width: 120, height: 240, dpi: 300.0, rotation_deg: 180 }], 300.0).unwrap();
        let [x0, y0, x1, y1] = first_page_mediabox(&pdf_180);
        assert!((y1 - y0) > (x1 - x0), "expected portrait MediaBox after 180 deg rotation, got {}x{}", x1 - x0, y1 - y0);
    }

    #[test]
    fn test_mixed_dpi_and_error_guards() {
        assert_eq!(pages_to_pdf_bytes(&[], 300.0), Err(ScanError::EmptyPages));
        let empty = ScannedPage { png_bytes: Vec::new(), width: 10, height: 10, dpi: 300.0, rotation_deg: 0 };
        assert!(matches!(pages_to_pdf_bytes(&[empty], 300.0), Err(ScanError::InvalidInput(_))));

        let png = make_png(120, 240, Some(300.0));
        let bad_rot = ScannedPage { png_bytes: png.clone(), width: 120, height: 240, dpi: 300.0, rotation_deg: 45 };
        assert!(matches!(pages_to_pdf_bytes(&[bad_rot], 300.0), Err(ScanError::InvalidInput(_))));

        let huge_meta = ScannedPage { png_bytes: png.clone(), width: MAX_PAGE_SIDE_PX + 1, height: 100, dpi: 300.0, rotation_deg: 0 };
        assert!(matches!(pages_to_pdf_bytes(&[huge_meta], 300.0), Err(ScanError::InvalidInput(_))));

        let not_png = ScannedPage { png_bytes: b"not a png".to_vec(), width: 10, height: 10, dpi: 300.0, rotation_deg: 0 };
        assert!(matches!(pages_to_pdf_bytes(&[not_png], 300.0), Err(ScanError::Image(_))));

        // Mixed DPI pages (page 1 clamped 10 -> 72 DPI, page 2 clamped 2400 -> 1200 DPI)
        let p1 = ScannedPage { png_bytes: png.clone(), width: 120, height: 240, dpi: 10.0, rotation_deg: 0 };
        let p2 = ScannedPage { png_bytes: png, width: 120, height: 240, dpi: 2400.0, rotation_deg: 0 };
        let pdf = pages_to_pdf_bytes(&[p1, p2], 300.0).unwrap();
        let boxes = all_mediaboxes(&pdf);
        assert_eq!(boxes.len(), 2);
        assert!((boxes[0][2] - 120.0).abs() <= 0.1, "72 DPI -> 1 px = 1 pt: {:?}", boxes[0]);
        assert!((boxes[1][2] - 7.2).abs() <= 0.1, "1200 DPI -> 120*72/1200 = 7.2 pt: {:?}", boxes[1]);
    }

    fn make_patterned_rgb_png(width: u32, height: u32, dpi: f32) -> Vec<u8> {
        let mut data = vec![250u8; (width as usize) * (height as usize) * 3];
        for y in (120..height.saturating_sub(120)).step_by(60) {
            let row = (y as usize) * (width as usize) * 3;
            for x in 160..width.saturating_sub(160) as usize {
                if (x / 18) % 3 != 0 {
                    let off = row + x * 3;
                    data[off] = 30;
                    data[off + 1] = 32;
                    data[off + 2] = 36;
                }
            }
        }
        let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Rgb, data).unwrap();
        img.meta.dpi = Some((dpi, dpi));
        let opts = craft_image_codecs::EncodeOptions {
            png_compression: craft_image_codecs::PngCompression::Fast,
            embed_metadata: true,
            ..Default::default()
        };
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &opts).unwrap()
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
    fn bench_scan_to_pdf_300dpi() {
        let png = make_patterned_rgb_png(2480, 3508, 300.0);
        let pages_rot0: Vec<ScannedPage> =
            (0..4).map(|_| ScannedPage { png_bytes: png.clone(), width: 2480, height: 3508, dpi: 300.0, rotation_deg: 0 }).collect();
        let pages_rot90: Vec<ScannedPage> =
            (0..4).map(|_| ScannedPage { png_bytes: png.clone(), width: 2480, height: 3508, dpi: 300.0, rotation_deg: 90 }).collect();

        // Warmup
        let _ = pages_to_pdf_bytes(&pages_rot0, 300.0).unwrap();
        let _ = pages_to_pdf_bytes(&pages_rot90, 300.0).unwrap();

        let mut rot0_ms = Vec::with_capacity(5);
        let mut rot90_ms = Vec::with_capacity(5);
        for _ in 0..5 {
            let t0 = std::time::Instant::now();
            let pdf0 = pages_to_pdf_bytes(&pages_rot0, 300.0).unwrap();
            assert!(!pdf0.is_empty());
            rot0_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = std::time::Instant::now();
            let pdf90 = pages_to_pdf_bytes(&pages_rot90, 300.0).unwrap();
            assert!(!pdf90.is_empty());
            rot90_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
        }
        let (min0, med0, mean0) = summarize_ms(&mut rot0_ms);
        let (min90, med90, mean90) = summarize_ms(&mut rot90_ms);
        eprintln!(
            "BENCH_SCAN_TO_PDF_4PAGES_300DPI: rot0 min={min0:.2}ms median={med0:.2}ms mean={mean0:.2}ms | rot90 min={min90:.2}ms median={med90:.2}ms mean={mean90:.2}ms"
        );
    }
}
