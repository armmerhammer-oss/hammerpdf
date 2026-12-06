//! Offline Thai + mixed Thai/English OCR using PaddleOCR ONNX models via `rten`.

use std::fmt;
use std::path::{Path, PathBuf};

use rten::{Model, ModelOptions, Value};
use sha2::{Digest, Sha256};

use crate::{Line, Models, OcrError, OcrImage, RecognizeOptions, Recognizer, Word};

/// Filename of the PP-OCRv3 DBNet text detection model (Apache-2.0, `monkt/paddleocr-onnx`).
pub const THAI_DETECTION_MODEL: &str = "paddle-text-detection.onnx";
/// SHA-256 of [`THAI_DETECTION_MODEL`].
pub const THAI_DETECTION_MODEL_SHA256: &str = "ee40e80071ba3a320d4efda75f3e22047a7d049e9bf7bcaaf9daea23fc21b935";
/// Filename of the Thai PP-OCRv5 mobile CTC recognition model (Apache-2.0, `monkt/paddleocr-onnx`).
pub const THAI_RECOGNITION_MODEL: &str = "paddle-thai-recognition.onnx";
/// SHA-256 of [`THAI_RECOGNITION_MODEL`].
pub const THAI_RECOGNITION_MODEL_SHA256: &str = "2b6e56b1872200349e227574c25aeb0e0f9af9b8356e9ff5f75ac543a535669a";
/// Filename of the 524-symbol Thai + Latin dictionary paired with [`THAI_RECOGNITION_MODEL`].
pub const THAI_DICT_FILE: &str = "paddle-thai-dict.txt";
/// SHA-256 of [`THAI_DICT_FILE`].
pub const THAI_DICT_SHA256: &str = "57f5406f94bb6688fb7077f7be65f08bbd71cecf48c01ea26c522cb5c4836b7a";

const RECOGNIZER_ID: &str = "paddle-thai";
const DET_LIMIT_SIDE_LEN: u32 = 960;
const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];
const DB_THRESH: f32 = 0.3;
const DB_BOX_THRESH: f32 = 0.5;
const DB_MIN_SIZE: usize = 3;
const DB_UNCLIP_RATIO: f32 = 1.6;
const THAI_TOP_MARGIN_RATIO: f32 = 0.25;
const THAI_BOTTOM_MARGIN_RATIO: f32 = 0.12;
const REC_HEIGHT: usize = 48;
const REC_WIDTH_ALIGN: usize = 8;
const MAX_REC_WIDTH: usize = 4096;

/// Offline Thai + mixed Thai/English recognizer powered by PP-OCRv3 detection and Thai PP-OCRv5
/// recognition running on pure-Rust `rten`.
pub struct PaddleThaiRecognizer {
    det: Model,
    rec: Model,
    dict: Vec<String>,
}

impl fmt::Debug for PaddleThaiRecognizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaddleThaiRecognizer").field("dict_len", &self.dict.len()).finish()
    }
}

#[derive(Clone, Copy, Debug)]
struct DetComponent {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    ext_y0: usize,
    ext_y1: usize,
    mean_prob: f32,
}

#[derive(Clone, Copy, Debug)]
struct TextBox {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    core_y0: f32,
    core_y1: f32,
}

struct ResizedRecInput {
    pad_w: usize,
    resized_w: usize,
    data: Vec<f32>,
}

struct TokenStep {
    t: usize,
    symbol: String,
    prob: f32,
    is_space: bool,
}

impl PaddleThaiRecognizer {
    /// Discover and load the Thai OCR models from the standard model directories (`PDFCRAFT_MODELS`,
    /// beside the executable, user data directories, or development workspace `models/`).
    pub fn find() -> Result<Self, OcrError> {
        for dir in candidate_model_dirs() {
            if has_model_files(&dir) {
                return load_models(&dir);
            }
        }
        Err(OcrError::NoModels)
    }

    /// Whether the Thai ONNX models and dictionary exist in any candidate search directory.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn models_present() -> bool {
        candidate_model_dirs().into_iter().any(|dir| has_model_files(&dir))
    }

    /// The web build has no local filesystem models.
    #[cfg(target_arch = "wasm32")]
    pub fn models_present() -> bool {
        false
    }
}

impl Recognizer for PaddleThaiRecognizer {
    fn id(&self) -> &'static str {
        RECOGNIZER_ID
    }

    fn available(&self) -> bool {
        true
    }

    fn languages(&self) -> Vec<(String, String)> {
        vec![("th".into(), "Thai".into()), ("th+en".into(), "Thai + English".into())]
    }

    fn recognize(&self, image: &OcrImage, _options: &RecognizeOptions) -> Result<Vec<Line>, OcrError> {
        if image.width() == 0 || image.height() == 0 {
            return Ok(Vec::new());
        }
        let boxes = self.detect_lines(image)?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }
        let mut grouped = group_lines(boxes);
        clip_adjacent_rows(&mut grouped);
        let mut lines = Vec::with_capacity(grouped.len());
        for row in grouped {
            let mut words = Vec::new();
            for rect in &row {
                words.extend(self.recognize_box(image, rect)?);
            }
            if !words.is_empty() {
                lines.push(Line { words });
            }
        }
        Ok(lines)
    }
}

impl PaddleThaiRecognizer {
    fn detect_lines(&self, image: &OcrImage) -> Result<Vec<TextBox>, OcrError> {
        let (rw, rh) = det_dimensions(image.width(), image.height());
        let det_input = prepare_det_input(image, rw, rh);
        let tensor = Value::from_shape([1, 3, rh, rw], det_input).map_err(|e| OcrError::Recognize(format!("det tensor error: {e}")))?;
        let output = self.det.run_one(tensor.as_view().into(), None).map_err(|e| OcrError::Recognize(format!("det inference error: {e}")))?;
        let (shape, probs) = output.into_shape_vec::<f32, 4>().map_err(|e| OcrError::Recognize(format!("det output shape error: {e}")))?;
        validate_det_output(shape, probs.len(), (rw, rh))?;
        extract_boxes(&probs, (rw, rh), (image.width(), image.height()))
    }

    fn recognize_box(&self, image: &OcrImage, rect: &TextBox) -> Result<Vec<Word>, OcrError> {
        let Some(rec_in) = prepare_rec_input(image, rect) else {
            return Ok(Vec::new());
        };
        let tensor =
            Value::from_shape([1, 3, REC_HEIGHT, rec_in.pad_w], rec_in.data).map_err(|e| OcrError::Recognize(format!("rec tensor error: {e}")))?;
        let output = self.rec.run_one(tensor.as_view().into(), None).map_err(|e| OcrError::Recognize(format!("rec inference error: {e}")))?;
        let (shape, probs) = output.into_shape_vec::<f32, 3>().map_err(|e| OcrError::Recognize(format!("rec output shape error: {e}")))?;
        let (steps, classes) = validate_rec_output(shape, probs.len())?;
        let tokens = extract_ctc_tokens(&probs, steps, classes, &self.dict);
        Ok(tokens_to_words(&tokens, rect, rec_in.resized_w, rec_in.pad_w, steps))
    }
}

fn validate_det_output(shape: [usize; 4], len: usize, expected_dims: (usize, usize)) -> Result<(), OcrError> {
    let [n, c, rh, rw] = shape;
    if n < 1 || c < 1 || rh == 0 || rw == 0 || (rw, rh) != expected_dims {
        return Err(OcrError::Recognize(format!(
            "unexpected Thai detection output shape [{n}, {c}, {rh}, {rw}] (expected >= [1, 1, {}, {}])",
            expected_dims.1, expected_dims.0
        )));
    }
    let plane = rh.checked_mul(rw).ok_or_else(|| OcrError::Recognize("Thai detection output spatial size overflow".into()))?;
    let total = n
        .checked_mul(c)
        .and_then(|nc| nc.checked_mul(plane))
        .ok_or_else(|| OcrError::Recognize("Thai detection output tensor size overflow".into()))?;
    if len < plane || len < total {
        return Err(OcrError::Recognize(format!("Thai detection output buffer too short: got {len} elements for shape [{n}, {c}, {rh}, {rw}]")));
    }
    Ok(())
}

fn validate_rec_output(shape: [usize; 3], len: usize) -> Result<(usize, usize), OcrError> {
    let [n, steps, classes] = shape;
    if n < 1 || steps == 0 || classes == 0 {
        return Err(OcrError::Recognize(format!("unexpected Thai recognition output shape [{n}, {steps}, {classes}]")));
    }
    let per_batch = steps.checked_mul(classes).ok_or_else(|| OcrError::Recognize("Thai recognition output step/class size overflow".into()))?;
    let total = n.checked_mul(per_batch).ok_or_else(|| OcrError::Recognize("Thai recognition output tensor size overflow".into()))?;
    if len < per_batch || len < total {
        return Err(OcrError::Recognize(format!("Thai recognition output buffer too short: got {len} elements for shape [{n}, {steps}, {classes}]")));
    }
    Ok((steps, classes))
}

/// Load and SHA-256-verify the Thai detection, recognition, and dictionary files from `models_dir`.
pub fn load_models(models_dir: &Path) -> Result<PaddleThaiRecognizer, OcrError> {
    if !has_model_files(models_dir) {
        return Err(OcrError::NoModels);
    }
    let det_bytes = read_verified(models_dir, THAI_DETECTION_MODEL, THAI_DETECTION_MODEL_SHA256)?;
    let rec_bytes = read_verified(models_dir, THAI_RECOGNITION_MODEL, THAI_RECOGNITION_MODEL_SHA256)?;
    let dict_bytes = read_verified(models_dir, THAI_DICT_FILE, THAI_DICT_SHA256)?;

    let mut model_opts = ModelOptions::with_all_ops();
    model_opts.prepack_weights(true);
    let det = model_opts.load(det_bytes).map_err(|e| OcrError::Recognize(format!("failed to load Thai detection model: {e}")))?;
    let rec = model_opts.load(rec_bytes).map_err(|e| OcrError::Recognize(format!("failed to load Thai recognition model: {e}")))?;
    let dict_text = String::from_utf8(dict_bytes).map_err(|e| OcrError::Recognize(format!("invalid Thai dictionary encoding: {e}")))?;
    let dict: Vec<String> = dict_text.lines().filter(|line| !line.is_empty()).map(str::to_string).collect();
    if dict.is_empty() {
        return Err(OcrError::Recognize("Thai recognition dictionary is empty".into()));
    }
    Ok(PaddleThaiRecognizer { det, rec, dict })
}

/// Decode a sequence of greedy CTC class indices and corresponding token probabilities using
/// PaddleOCR's Thai dictionary mapping (`0` = CTC blank, `1..=dict.len()` = dictionary glyph,
/// `dict.len() + 1` = space `' '`), returning `(decoded_text, confidence_0_to_100)`.
pub fn decode_ctc_thai(indices: &[usize], probs: &[f32], dict: &[String]) -> (String, f32) {
    let mut prev: Option<usize> = None;
    let mut text = String::new();
    let mut prob_sum = 0.0f32;
    let mut prob_count = 0usize;

    for (&idx, &raw_prob) in indices.iter().zip(probs.iter()) {
        if idx == 0 {
            prev = Some(0);
            continue;
        }
        if prev == Some(idx) {
            continue;
        }
        prev = Some(idx);
        let emitted = if idx <= dict.len() {
            text.push_str(&dict[idx - 1]);
            true
        } else if idx == dict.len() + 1 {
            text.push(' ');
            true
        } else {
            false
        };
        if emitted {
            let p = if raw_prob.is_finite() { raw_prob.clamp(0.0, 1.0) } else { 0.0 };
            prob_sum += p;
            prob_count += 1;
        }
    }

    let conf = if prob_count > 0 { (prob_sum / prob_count as f32 * 100.0).clamp(0.0, 100.0) } else { 0.0 };
    (text, conf)
}

fn has_model_files(dir: &Path) -> bool {
    [THAI_DETECTION_MODEL, THAI_RECOGNITION_MODEL, THAI_DICT_FILE].iter().all(|name| dir.join(name).is_file())
}

fn candidate_model_dirs() -> Vec<PathBuf> {
    if let Some(env_dir) = std::env::var_os("PDFCRAFT_MODELS")
        && !env_dir.is_empty()
    {
        return vec![PathBuf::from(env_dir)];
    }
    let mut dirs = Models::search_dirs();
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent().map(Path::to_path_buf);
        for _ in 0..4 {
            let Some(parent) = cur else { break };
            let candidate = parent.join("models");
            if !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
            cur = parent.parent().map(Path::to_path_buf);
        }
    }
    dirs
}

fn read_verified(dir: &Path, name: &str, expected_sha256: &str) -> Result<Vec<u8>, OcrError> {
    let path = dir.join(name);
    let bytes = std::fs::read(&path).map_err(|e| OcrError::Recognize(format!("could not read {name}: {e}")))?;
    let actual = hex_sha256(&bytes);
    if actual != expected_sha256 {
        return Err(OcrError::Recognize(format!("{name} checksum mismatch: expected {expected_sha256}, got {actual}")));
    }
    Ok(bytes)
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn det_dimensions(width: u32, height: u32) -> (usize, usize) {
    let max_dim = width.max(height);
    let ratio = if max_dim > DET_LIMIT_SIDE_LEN { DET_LIMIT_SIDE_LEN as f32 / max_dim as f32 } else { 1.0 };
    let round32 = |v: f32| (((v / 32.0).round() as usize).max(1)) * 32;
    (round32(width as f32 * ratio), round32(height as f32 * ratio))
}

struct BilinearCol {
    x0_off: usize,
    x1_off: usize,
    fx0: f32,
    fx1: f32,
}

struct BilinearSpec {
    crop: [f32; 4],
    dst_w: usize,
    dst_h: usize,
    dst_stride: usize,
    mean: [f32; 3],
    std: [f32; 3],
}

fn fill_bilinear_bgr_chw(image: &OcrImage, spec: &BilinearSpec, out: &mut [f32]) {
    let img_w = image.width() as usize;
    let img_h = image.height() as usize;
    if img_w == 0 || img_h == 0 || spec.dst_w == 0 || spec.dst_h == 0 {
        return;
    }
    let rgba = image.rgba();
    let row_stride = img_w * 4;
    if rgba.len() < img_h * row_stride {
        return;
    }
    let [cx0, cy0, cx1, cy1] = spec.crop;
    let cw = cx1 - cx0;
    let ch = cy1 - cy0;
    let max_x = (cx1 - 1.0).max(cx0);
    let max_y = (cy1 - 1.0).max(cy0);

    let mut cols = Vec::with_capacity(spec.dst_w);
    let max_xi = (img_w - 1) as isize;
    for x in 0..spec.dst_w {
        let sx = (cx0 + (x as f32 + 0.5) * cw / spec.dst_w as f32 - 0.5).clamp(cx0, max_x);
        let x0 = (sx.floor() as isize).clamp(0, max_xi) as usize;
        let x1 = (x0 + 1).min(img_w - 1);
        let fx1 = sx - x0 as f32;
        cols.push(BilinearCol { x0_off: x0 * 4, x1_off: x1 * 4, fx0: 1.0 - fx1, fx1 });
    }

    let scale = [1.0 / (255.0 * spec.std[0]), 1.0 / (255.0 * spec.std[1]), 1.0 / (255.0 * spec.std[2])];
    let bias = [-spec.mean[0] / spec.std[0], -spec.mean[1] / spec.std[1], -spec.mean[2] / spec.std[2]];
    let plane = spec.dst_h * spec.dst_stride;
    let (plane_b, rest) = out.split_at_mut(plane);
    let (plane_g, plane_r) = rest.split_at_mut(plane);

    let max_yi = (img_h - 1) as isize;
    for y in 0..spec.dst_h {
        let sy = (cy0 + (y as f32 + 0.5) * ch / spec.dst_h as f32 - 0.5).clamp(cy0, max_y);
        let y0 = (sy.floor() as isize).clamp(0, max_yi) as usize;
        let y1 = (y0 + 1).min(img_h - 1);
        let fy1 = sy - y0 as f32;
        let fy0 = 1.0 - fy1;

        let row0 = &rgba[y0 * row_stride..(y0 + 1) * row_stride];
        let row1 = &rgba[y1 * row_stride..(y1 + 1) * row_stride];
        let dst_row = y * spec.dst_stride;
        let dst_b = &mut plane_b[dst_row..dst_row + spec.dst_w];
        let dst_g = &mut plane_g[dst_row..dst_row + spec.dst_w];
        let dst_r = &mut plane_r[dst_row..dst_row + spec.dst_w];

        for (x, col) in cols.iter().enumerate() {
            let w00 = col.fx0 * fy0;
            let w10 = col.fx1 * fy0;
            let w01 = col.fx0 * fy1;
            let w11 = col.fx1 * fy1;

            let p00 = &row0[col.x0_off..col.x0_off + 3];
            let p10 = &row0[col.x1_off..col.x1_off + 3];
            let p01 = &row1[col.x0_off..col.x0_off + 3];
            let p11 = &row1[col.x1_off..col.x1_off + 3];

            let b = f32::from(p00[2]) * w00 + f32::from(p10[2]) * w10 + f32::from(p01[2]) * w01 + f32::from(p11[2]) * w11;
            let g = f32::from(p00[1]) * w00 + f32::from(p10[1]) * w10 + f32::from(p01[1]) * w01 + f32::from(p11[1]) * w11;
            let r = f32::from(p00[0]) * w00 + f32::from(p10[0]) * w10 + f32::from(p01[0]) * w01 + f32::from(p11[0]) * w11;

            dst_b[x] = b * scale[0] + bias[0];
            dst_g[x] = g * scale[1] + bias[1];
            dst_r[x] = r * scale[2] + bias[2];
        }
    }
}

fn prepare_det_input(image: &OcrImage, rw: usize, rh: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; 3 * rh * rw];
    let spec = BilinearSpec {
        crop: [0.0, 0.0, image.width() as f32, image.height() as f32],
        dst_w: rw,
        dst_h: rh,
        dst_stride: rw,
        mean: DET_MEAN,
        std: DET_STD,
    };
    fill_bilinear_bgr_chw(image, &spec, &mut out);
    out
}

fn extract_boxes(probs: &[f32], det_dims: (usize, usize), img_dims: (u32, u32)) -> Result<Vec<TextBox>, OcrError> {
    let (rw, rh) = det_dims;
    let plane = rw.checked_mul(rh).filter(|&p| p > 0).ok_or_else(|| OcrError::Recognize("invalid Thai detection dimensions".into()))?;
    if probs.len() < plane {
        return Err(OcrError::Recognize(format!("Thai detection probability slice too short: got {}, expected at least {plane}", probs.len())));
    }
    let mut visited = vec![false; plane];
    let mut stack = Vec::new();
    let mut components = Vec::new();

    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            if visited[idx] || probs[idx] <= DB_THRESH {
                continue;
            }
            if let Some(comp) = flood_component(probs, det_dims, (x, y), &mut visited, &mut stack) {
                let width = comp.x1 - comp.x0;
                let height = comp.y1 - comp.y0;
                if comp.mean_prob >= DB_BOX_THRESH && width.min(height) >= DB_MIN_SIZE {
                    components.push(comp);
                }
            }
        }
    }
    Ok(merge_diacritic_fragments(components).into_iter().map(|comp| unclip_box(&comp, det_dims, img_dims)).collect())
}

/// Attach small detached Thai tone-mark / vowel islands to the adjacent full-height line box
/// directly above or below them before unclipping, so upper marks are neither read as a separate
/// line nor clipped off the parent line.
fn merge_diacritic_fragments(mut comps: Vec<DetComponent>) -> Vec<DetComponent> {
    let mut absorbed = vec![false; comps.len()];
    let mut has_children = vec![false; comps.len()];
    for i in 0..comps.len() {
        if has_children[i] {
            continue;
        }
        let frag = comps[i];
        let fh = frag.y1 - frag.y0;
        let fw = frag.x1 - frag.x0;
        let mut best_parent: Option<(usize, usize)> = None;
        for (j, parent) in comps.iter().enumerate() {
            if i == j || absorbed[j] {
                continue;
            }
            let ph = parent.y1 - parent.y0;
            let pw = parent.x1 - parent.x0;
            if fh * 4 > ph * 3 || fw * 2 > pw {
                continue;
            }
            let overlap_x = frag.x1.min(parent.x1).saturating_sub(frag.x0.max(parent.x0));
            if overlap_x * 4 < fw * 3 {
                continue;
            }
            let vgap = parent.y0.saturating_sub(frag.y1).max(frag.y0.saturating_sub(parent.y1));
            if vgap * 4 <= ph * 3 && best_parent.is_none_or(|(_, best_gap)| vgap < best_gap) {
                best_parent = Some((j, vgap));
            }
        }
        if let Some((p, _)) = best_parent {
            comps[p].x0 = comps[p].x0.min(frag.x0);
            comps[p].x1 = comps[p].x1.max(frag.x1);
            comps[p].ext_y0 = comps[p].ext_y0.min(frag.ext_y0);
            comps[p].ext_y1 = comps[p].ext_y1.max(frag.ext_y1);
            absorbed[i] = true;
            has_children[p] = true;
        }
    }
    comps.into_iter().enumerate().filter_map(|(idx, c)| (!absorbed[idx]).then_some(c)).collect()
}

fn flood_component(
    probs: &[f32],
    det_dims: (usize, usize),
    start: (usize, usize),
    visited: &mut [bool],
    stack: &mut Vec<(usize, usize)>,
) -> Option<DetComponent> {
    let (rw, rh) = det_dims;
    stack.clear();
    stack.push(start);
    visited[start.1 * rw + start.0] = true;

    let (mut x0, mut y0, mut x1, mut y1) = (start.0, start.1, start.0 + 1, start.1 + 1);
    let mut sum_prob = 0.0f32;
    let mut count = 0usize;

    while let Some((cx, cy)) = stack.pop() {
        let p = probs[cy * rw + cx];
        x0 = x0.min(cx);
        y0 = y0.min(cy);
        x1 = x1.max(cx + 1);
        y1 = y1.max(cy + 1);
        sum_prob += p;
        count += 1;

        for (nx, ny) in [(cx.wrapping_sub(1), cy), (cx + 1, cy), (cx, cy.wrapping_sub(1)), (cx, cy + 1)] {
            if nx < rw && ny < rh {
                let nidx = ny * rw + nx;
                if !visited[nidx] && probs[nidx] > DB_THRESH {
                    visited[nidx] = true;
                    stack.push((nx, ny));
                }
            }
        }
    }

    (count > 0).then_some(DetComponent { x0, y0, x1, y1, ext_y0: y0, ext_y1: y1, mean_prob: sum_prob / count as f32 })
}

fn unclip_box(comp: &DetComponent, det_dims: (usize, usize), img_dims: (u32, u32)) -> TextBox {
    let (rw, rh) = (det_dims.0 as f32, det_dims.1 as f32);
    let (img_w, img_h) = (img_dims.0 as f32, img_dims.1 as f32);
    let ix0 = comp.x0 as f32 * img_w / rw;
    let iy0 = comp.y0 as f32 * img_h / rh;
    let ix1 = comp.x1 as f32 * img_w / rw;
    let iy1 = comp.y1 as f32 * img_h / rh;
    let ey0 = comp.ext_y0 as f32 * img_h / rh;
    let ey1 = comp.ext_y1 as f32 * img_h / rh;

    let bw = (ix1 - ix0).max(1.0);
    let bh = (iy1 - iy0).max(1.0);
    let delta = (bw * bh * DB_UNCLIP_RATIO) / (2.0 * (bw + bh));

    TextBox {
        x0: (ix0 - delta).max(0.0),
        y0: (iy0 - delta - bh * THAI_TOP_MARGIN_RATIO).min(ey0 - bh * 0.55).max(0.0),
        x1: (ix1 + delta).min(img_w),
        y1: (iy1 + delta + bh * THAI_BOTTOM_MARGIN_RATIO).max(ey1 + bh * 0.35).min(img_h),
        core_y0: ey0.min(iy0),
        core_y1: ey1.max(iy1),
    }
}

fn clip_adjacent_rows(rows: &mut [Vec<TextBox>]) {
    for pair in 0..rows.len().saturating_sub(1) {
        let (head, tail) = rows.split_at_mut(pair + 1);
        let upper_row = &mut head[pair];
        let lower_row = &mut tail[0];
        for upper in upper_row.iter_mut() {
            for lower in lower_row.iter_mut() {
                if upper.x0 < lower.x1 && lower.x0 < upper.x1 && upper.y1 > lower.y0 {
                    let lo = upper.core_y0.min(lower.core_y0) + 1.0;
                    let hi = (lower.core_y1 - 1.0).max(lo);
                    let mid_y = (0.5 * (upper.core_y1 + lower.core_y0)).clamp(lo, hi);
                    upper.y1 = upper.y1.min(mid_y).max(upper.y0 + 1.0);
                    lower.y0 = lower.y0.max(mid_y).min(lower.y1 - 1.0);
                }
            }
        }
    }
}

fn group_lines(mut boxes: Vec<TextBox>) -> Vec<Vec<TextBox>> {
    boxes.sort_by(|a, b| {
        let ay = 0.5 * (a.y0 + a.y1);
        let by = 0.5 * (b.y0 + b.y1);
        ay.total_cmp(&by).then_with(|| a.x0.total_cmp(&b.x0))
    });

    let mut rows: Vec<(f32, f32, Vec<TextBox>)> = Vec::new();
    for b in boxes {
        let cy = 0.5 * (b.y0 + b.y1);
        let bh = (b.y1 - b.y0).max(1.0);
        if let Some((row_y, row_h, row_boxes)) = rows.last_mut()
            && (cy - *row_y).abs() <= 0.5 * bh.min(*row_h)
        {
            row_boxes.push(b);
            let n = row_boxes.len() as f32;
            *row_y = (*row_y * (n - 1.0) + cy) / n;
            *row_h = row_h.max(bh);
            continue;
        }
        rows.push((cy, bh, vec![b]));
    }

    rows.into_iter()
        .map(|(_, _, mut row)| {
            row.sort_by(|a, b| a.x0.total_cmp(&b.x0));
            row
        })
        .collect()
}

fn prepare_rec_input(image: &OcrImage, rect: &TextBox) -> Option<ResizedRecInput> {
    let img_w = image.width() as f32;
    let img_h = image.height() as f32;
    let cx0 = rect.x0.clamp(0.0, img_w);
    let cy0 = rect.y0.clamp(0.0, img_h);
    let cx1 = rect.x1.clamp(0.0, img_w);
    let cy1 = rect.y1.clamp(0.0, img_h);
    let cw = cx1 - cx0;
    let ch = cy1 - cy0;
    if !(cw >= 1.0 && ch >= 1.0) {
        return None;
    }

    let raw_w = (REC_HEIGHT as f64 * f64::from(cw) / f64::from(ch)).ceil();
    if !raw_w.is_finite() || raw_w <= 0.0 {
        return None;
    }
    let resized_w = (raw_w.min(MAX_REC_WIDTH as f64) as usize).clamp(REC_WIDTH_ALIGN, MAX_REC_WIDTH);
    let pad_w = (resized_w.div_ceil(REC_WIDTH_ALIGN) * REC_WIDTH_ALIGN).min(MAX_REC_WIDTH);
    let mut data = vec![0.0f32; 3 * REC_HEIGHT * pad_w];
    let spec = BilinearSpec { crop: [cx0, cy0, cx1, cy1], dst_w: resized_w, dst_h: REC_HEIGHT, dst_stride: pad_w, mean: [0.5; 3], std: [0.5; 3] };
    fill_bilinear_bgr_chw(image, &spec, &mut data);
    Some(ResizedRecInput { pad_w, resized_w, data })
}

fn extract_ctc_tokens(data: &[f32], steps: usize, classes: usize, dict: &[String]) -> Vec<TokenStep> {
    if steps == 0 || classes == 0 {
        return Vec::new();
    }
    let mut prev: Option<usize> = None;
    let mut out = Vec::new();

    for (t, row) in data.chunks_exact(classes).take(steps).enumerate() {
        let (mut best_i, mut best_p) = (0usize, f32::NEG_INFINITY);
        for (i, &p) in row.iter().enumerate() {
            if p > best_p {
                best_p = p;
                best_i = i;
            }
        }
        if best_i == 0 {
            prev = Some(0);
            continue;
        }
        if prev == Some(best_i) {
            continue;
        }
        prev = Some(best_i);
        let prob = if best_p.is_finite() { best_p.clamp(0.0, 1.0) } else { 0.0 };
        if best_i <= dict.len() {
            out.push(TokenStep { t, symbol: dict[best_i - 1].clone(), prob, is_space: false });
        } else if best_i == dict.len() + 1 {
            out.push(TokenStep { t, symbol: " ".into(), prob, is_space: true });
        }
    }
    out
}

fn step_to_x(t: usize, steps: usize, crop: &TextBox, resized_w: usize, pad_w: usize) -> f32 {
    if steps == 0 || resized_w == 0 {
        return crop.x0;
    }
    let x_padded = (t as f32 + 0.5) * (pad_w as f32 / steps as f32);
    let frac = (x_padded / resized_w as f32).clamp(0.0, 1.0);
    crop.x0 + frac * (crop.x1 - crop.x0)
}

fn tokens_to_words(tokens: &[TokenStep], crop: &TextBox, resized_w: usize, pad_w: usize, steps: usize) -> Vec<Word> {
    let mut words = Vec::new();
    let mut idx = 0usize;

    while idx < tokens.len() {
        while idx < tokens.len() && tokens[idx].is_space {
            idx += 1;
        }
        if idx >= tokens.len() {
            break;
        }
        let start = idx;
        while idx < tokens.len() && !tokens[idx].is_space {
            idx += 1;
        }
        let segment = &tokens[start..idx];
        let text: String = segment.iter().map(|tok| tok.symbol.as_str()).collect();
        if text.is_empty() {
            continue;
        }
        let wx0 = if start == 0 { crop.x0 } else { step_to_x(tokens[start - 1].t, steps, crop, resized_w, pad_w).clamp(crop.x0, crop.x1) };
        let wx1_raw = if idx >= tokens.len() { crop.x1 } else { step_to_x(tokens[idx].t, steps, crop, resized_w, pad_w).clamp(crop.x0, crop.x1) };
        let wx1 = wx1_raw.max((wx0 + 1.0).min(crop.x1));
        let mean_p = segment.iter().map(|tok| tok.prob).sum::<f32>() / segment.len() as f32;
        words.push(Word::new(text, [wx0, crop.y0, wx1, crop.y1], RECOGNIZER_ID).with_confidence(mean_p * 100.0));
    }
    words
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        DetComponent, MAX_REC_WIDTH, PaddleThaiRecognizer, REC_HEIGHT, TextBox, decode_ctc_thai, extract_boxes, has_model_files, load_models,
        merge_diacritic_fragments, prepare_rec_input, validate_det_output, validate_rec_output,
    };
    use crate::{OcrError, OcrImage, PlacedWord, RecognizeOptions, Recognizer, lines_from_json, lines_to_json, text_layer};

    fn repo_dir(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(name)
    }

    fn sarabun_font_path() -> PathBuf {
        repo_dir("fonts").join("Sarabun-Regular.ttf")
    }

    fn load_dict(models_dir: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let raw = std::fs::read_to_string(models_dir.join("paddle-thai-dict.txt"))?;
        Ok(raw.lines().filter(|line| !line.is_empty()).map(str::to_string).collect())
    }

    fn dict_index(dict: &[String], symbol: &str) -> usize {
        if symbol == " " {
            return dict.len() + 1;
        }
        dict.iter().position(|entry| entry == symbol).map_or(0, |pos| pos + 1)
    }

    fn rasterize_sarabun_lines(lines_text: &[&str], px_size: f64, line_spacing: f64) -> Result<OcrImage, Box<dyn std::error::Error>> {
        let font_bytes = std::fs::read(sarabun_font_path())?;
        let pad = (px_size * 0.75).ceil() as i32;
        let mut shaped_rows = Vec::with_capacity(lines_text.len());
        let mut max_adv = 0.0f64;
        for &line in lines_text {
            let shaped = pdfcraft_fonts::source_shaping::shape(&font_bytes, line)?;
            max_adv = max_adv.max(shaped.advance);
            shaped_rows.push(shaped);
        }
        let step_y = px_size * line_spacing;
        let width = ((max_adv * px_size).ceil() as i32 + pad * 2).max(64) as u32;
        let height = (((lines_text.len().saturating_sub(1) as f64) * step_y + px_size * 2.5).ceil() as i32 + pad * 2).max(64) as u32;
        let mut rgba = vec![255u8; (width * height * 4) as usize];

        let mut polys: Vec<Vec<[f64; 2]>> = Vec::new();
        for (row_idx, shaped) in shaped_rows.iter().enumerate() {
            let baseline_y = f64::from(pad) + px_size * 1.4 + row_idx as f64 * step_y;
            for glyph in &shaped.glyphs {
                let outline = pdfcraft_fonts::face_glyph(&font_bytes, glyph.id.to_u32()).map_err(|e| format!("{e:?}"))?;
                let ox = f64::from(pad) + glyph.position[0] * px_size;
                let oy = baseline_y - glyph.position[1] * px_size;
                for contour in &outline.contours {
                    polys.push(contour.iter().map(|p| [ox + p[0] * px_size, oy - p[1] * px_size]).collect());
                }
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
        Ok(OcrImage::new(width, height, rgba)?)
    }

    fn rasterize_sarabun(text: &str, px_size: f64) -> Result<OcrImage, Box<dyn std::error::Error>> {
        rasterize_sarabun_lines(&[text], px_size, 1.5)
    }

    #[test]
    fn test_decode_ctc_thai_combining_marks_and_digits() -> Result<(), Box<dyn std::error::Error>> {
        let dict = load_dict(&repo_dir("models"))?;
        assert_eq!(dict.len(), 524, "expected 524 symbols in paddle-thai-dict.txt");

        let g = |s: &str| dict_index(&dict, s);
        let tokens = [
            0,
            g("ก"),
            g("ก"),
            g("\u{0e34}"),
            0,
            g("\u{0e48}"),
            g("ง"),
            g(" "),
            g("ป"),
            g("\u{0e39}"),
            0,
            g("\u{0e48}"),
            g(" "),
            g("๒"),
            g("๕"),
            g("๖"),
            g("๙"),
            g(" "),
            g("/"),
            g(" "),
            g("2"),
            0,
            g("2"),
        ];
        let probs = vec![0.9; tokens.len()];
        let (text, conf) = decode_ctc_thai(&tokens, &probs, &dict);
        assert_eq!(text, "กิ่ง ปู่ ๒๕๖๙ / 22");
        assert!((conf - 90.0).abs() < 0.01, "expected confidence ~90.0, got {conf}");

        let (empty, zero_conf) = decode_ctc_thai(&[0, 0, 999], &[0.9, 0.8, 0.7], &dict);
        assert_eq!(empty, "");
        assert_eq!(zero_conf, 0.0);
        Ok(())
    }

    #[test]
    fn test_blank_white_image_returns_empty_lines() -> Result<(), Box<dyn std::error::Error>> {
        let models_dir = repo_dir("models");
        if !has_model_files(&models_dir) {
            eprintln!("skipped: Thai OCR models not installed in {}", models_dir.display());
            return Ok(());
        }
        let recognizer: PaddleThaiRecognizer = load_models(&models_dir)?;
        assert_eq!(recognizer.id(), "paddle-thai");
        assert!(recognizer.available());
        assert_eq!(recognizer.languages(), vec![("th".into(), "Thai".into()), ("th+en".into(), "Thai + English".into())]);

        let blank = OcrImage::new(400, 200, vec![255u8; 400 * 200 * 4])?;
        let lines = recognizer.recognize(&blank, &RecognizeOptions { language: "th".into() })?;
        assert!(lines.is_empty(), "expected no lines on blank white image, got {lines:?}");
        Ok(())
    }

    #[test]
    fn test_thai_sample_image_searchable_pdf_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let models_dir = repo_dir("models");
        if !has_model_files(&models_dir) || !sarabun_font_path().is_file() {
            eprintln!("skipped: Thai OCR models or Sarabun-Regular.ttf not installed");
            return Ok(());
        }
        let recognizer = load_models(&models_dir)?;
        let phrase = "ทดสอบสแกน HammerPDF ๒๕๖๙ / 2569";
        let image = rasterize_sarabun(phrase, 44.0)?;

        let lines = recognizer.recognize(&image, &RecognizeOptions { language: "th+en".into() })?;
        assert!(!lines.is_empty(), "expected recognized Thai+English lines");

        let joined: String = lines.iter().map(crate::Line::text).collect::<Vec<_>>().join(" ");
        assert!(joined.contains("ทดสอบสแกน"), "missing Thai phrase in {joined:?}");
        assert!(joined.contains("HammerPDF"), "missing English alphabetic word in {joined:?}");
        assert!(joined.contains("๒๕๖๙"), "missing Thai numerals in {joined:?}");
        assert!(joined.contains("2569"), "missing Arabic digits in {joined:?}");

        for line in &lines {
            for word in &line.words {
                assert_eq!(word.source, "paddle-thai");
                let conf = word.confidence.ok_or("missing word confidence")?;
                assert!(conf > 50.0 && conf <= 100.0, "unexpected confidence {conf} for {:?}", word.text);
                assert!(word.rect[2] > word.rect[0] && word.rect[3] > word.rect[1], "empty box {:?}", word.rect);
            }
        }

        let json = lines_to_json(&lines);
        let decoded = lines_from_json(&json, "paddle-thai")?;
        assert_eq!(decoded, lines);

        let placed: Vec<PlacedWord> = lines
            .iter()
            .flat_map(|line| &line.words)
            .map(|word| PlacedWord::place(word, |x, y| [f64::from(x), f64::from(image.height()) - f64::from(y)]))
            .collect();
        let plan = pdfcraft_fonts::TextPlan::for_words(placed.iter().map(|w| w.text.as_str()));
        let stream = String::from_utf8(text_layer(&placed, &plan))?;
        assert!(stream.starts_with("/OCR BMC") && stream.contains("3 Tr") && stream.ends_with("EMC\n"), "{stream}");
        if !plan.fonts.is_empty() {
            assert!(!stream.contains("(?) Tj"), "Thai glyphs should map via Type3 fonts, not `?`: {stream}");
        }
        Ok(())
    }

    #[test]
    fn test_multiline_thai_paragraph_separates_lines_without_overlap() -> Result<(), Box<dyn std::error::Error>> {
        let models_dir = repo_dir("models");
        if !has_model_files(&models_dir) || !sarabun_font_path().is_file() {
            eprintln!("skipped: Thai OCR models or Sarabun-Regular.ttf not installed");
            return Ok(());
        }
        let recognizer = load_models(&models_dir)?;
        let image =
            rasterize_sarabun_lines(&["ทดสอบบรรทัดที่หนึ่ง กิ่งก่า 2569", "รายงานการเงิน HammerPDF ปี 2026", "เอกสารภาษาไทย ๒๕๖๙ สำหรับค้นหา"], 44.0, 1.35)?;

        let lines = recognizer.recognize(&image, &RecognizeOptions { language: "th+en".into() })?;
        assert_eq!(lines.len(), 3, "expected 3 distinct lines, got {lines:?}");

        let line0 = lines[0].text();
        let line1 = lines[1].text();
        let line2 = lines[2].text();
        assert!(line0.contains("ทดสอบบรรทัดที่หนึ่ง") && line0.contains("กิ่งก่า") && line0.contains("2569"), "unexpected line 0: {line0:?}");
        assert!(line1.contains("HammerPDF") && line1.contains("2026"), "unexpected line 1: {line1:?}");
        assert!(line2.contains("เอกสารภาษาไทย") && line2.contains("๒๕๖๙"), "unexpected line 2: {line2:?}");

        for pair in lines.windows(2) {
            for upper in &pair[0].words {
                for lower in &pair[1].words {
                    if upper.rect[0] < lower.rect[2] && lower.rect[0] < upper.rect[2] {
                        assert!(
                            upper.rect[3] <= lower.rect[1],
                            "vertical box overlap between {:?} ({:?}) and {:?} ({:?})",
                            upper.text,
                            upper.rect,
                            lower.text,
                            lower.rect
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn test_validate_det_and_rec_outputs_reject_malformed_shapes() {
        assert!(validate_det_output([1, 1, 32, 64], 32 * 64, (64, 32)).is_ok());
        assert!(matches!(validate_det_output([0, 1, 32, 64], 0, (64, 32)), Err(OcrError::Recognize(_))));
        assert!(matches!(validate_det_output([1, 0, 32, 64], 0, (64, 32)), Err(OcrError::Recognize(_))));
        assert!(matches!(validate_det_output([1, 1, 0, 64], 0, (64, 0)), Err(OcrError::Recognize(_))));
        assert!(matches!(validate_det_output([1, 1, 32, 64], 100, (64, 32)), Err(OcrError::Recognize(_))));
        assert!(matches!(validate_det_output([1, 1, 32, 32], 32 * 32, (64, 32)), Err(OcrError::Recognize(_))));
        assert!(matches!(extract_boxes(&[0.0; 10], (32, 32), (32, 32)), Err(OcrError::Recognize(_))));

        assert_eq!(validate_rec_output([1, 12, 526], 12 * 526).unwrap(), (12, 526));
        assert!(matches!(validate_rec_output([0, 12, 526], 0), Err(OcrError::Recognize(_))));
        assert!(matches!(validate_rec_output([1, 0, 526], 0), Err(OcrError::Recognize(_))));
        assert!(matches!(validate_rec_output([1, 12, 0], 0), Err(OcrError::Recognize(_))));
        assert!(matches!(validate_rec_output([1, 12, 526], 12 * 526 - 1), Err(OcrError::Recognize(_))));
        assert!(matches!(validate_rec_output([1, usize::MAX, 2], 100), Err(OcrError::Recognize(_))));
    }

    #[test]
    fn test_prepare_rec_input_clamps_extreme_aspect_ratio() -> Result<(), Box<dyn std::error::Error>> {
        let img = OcrImage::new(10_000, 10, vec![255u8; 10_000 * 10 * 4])?;
        let rect = TextBox { x0: 0.0, y0: 4.0, x1: 10_000.0, y1: 5.0, core_y0: 4.0, core_y1: 5.0 };
        let rec_in = prepare_rec_input(&img, &rect).ok_or("expected non-empty clamped crop")?;
        assert_eq!(rec_in.resized_w, MAX_REC_WIDTH);
        assert_eq!(rec_in.pad_w, MAX_REC_WIDTH);
        assert_eq!(rec_in.data.len(), 3 * REC_HEIGHT * MAX_REC_WIDTH);
        Ok(())
    }

    #[test]
    fn test_merge_diacritic_fragments_keeps_trailing_short_line_separate_and_merges_marks() {
        // Wide line + full-height short trailing paragraph line below it must NOT merge.
        let wide_line = DetComponent { x0: 20, y0: 40, x1: 620, y1: 62, ext_y0: 40, ext_y1: 62, mean_prob: 0.9 };
        let short_trailing_line = DetComponent { x0: 20, y0: 76, x1: 160, y1: 96, ext_y0: 76, ext_y1: 96, mean_prob: 0.9 };
        let kept = merge_diacritic_fragments(vec![wide_line, short_trailing_line]);
        assert_eq!(kept.len(), 2, "full-height trailing line must stay separate, got {kept:?}");

        // Shorter numeral-only trailing line across normal inter-line gap must NOT merge either.
        let numeral_trailing_line = DetComponent { x0: 20, y0: 94, x1: 140, y1: 108, ext_y0: 94, ext_y1: 108, mean_prob: 0.9 };
        let kept_num = merge_diacritic_fragments(vec![wide_line, numeral_trailing_line]);
        assert_eq!(kept_num.len(), 2, "trailing line across line spacing must stay separate, got {kept_num:?}");

        // Small detached above-tone-mark and below-vowel islands over/under the parent line MUST merge.
        let above_mark = DetComponent { x0: 110, y0: 28, x1: 126, y1: 36, ext_y0: 28, ext_y1: 36, mean_prob: 0.8 };
        let below_vowel = DetComponent { x0: 210, y0: 66, x1: 228, y1: 74, ext_y0: 66, ext_y1: 74, mean_prob: 0.8 };
        let merged = merge_diacritic_fragments(vec![wide_line, above_mark, below_vowel]);
        assert_eq!(merged.len(), 1, "above/below Thai diacritic islands should merge into parent line");
        assert_eq!(merged[0].ext_y0, 28);
        assert_eq!(merged[0].ext_y1, 74);
    }

    #[test]
    fn test_multiline_thai_with_short_trailing_line_and_vowels() -> Result<(), Box<dyn std::error::Error>> {
        let models_dir = repo_dir("models");
        if !has_model_files(&models_dir) || !sarabun_font_path().is_file() {
            eprintln!("skipped: Thai OCR models or Sarabun-Regular.ttf not installed");
            return Ok(());
        }
        let recognizer = load_models(&models_dir)?;
        let image = rasterize_sarabun_lines(&["ผู้ใหญ่ ฎีกา ปรากฏการณ์ ทุจริต ปูพื้นฐาน", "๒๕๖๙"], 44.0, 1.35)?;
        let lines = recognizer.recognize(&image, &RecognizeOptions { language: "th+en".into() })?;
        assert_eq!(lines.len(), 2, "short trailing line must not be absorbed into the line above: {lines:?}");
        let joined = lines.iter().map(crate::Line::text).collect::<Vec<_>>().join(" ");
        for expected in ["ผู้ใหญ่", "ฎีกา", "ทุจริต", "ปูพื้นฐาน", "๒๕๖๙"] {
            assert!(joined.contains(expected), "missing {expected:?} in {joined:?}");
        }
        Ok(())
    }

    fn rasterize_sarabun_lines_fast(lines_text: &[&str], px_size: f64, line_spacing: f64) -> Result<OcrImage, Box<dyn std::error::Error>> {
        let font_bytes = std::fs::read(sarabun_font_path())?;
        let pad = (px_size * 0.75).ceil() as i32;
        let mut shaped_rows = Vec::with_capacity(lines_text.len());
        let mut max_adv = 0.0f64;
        for &line in lines_text {
            let shaped = pdfcraft_fonts::source_shaping::shape(&font_bytes, line)?;
            max_adv = max_adv.max(shaped.advance);
            shaped_rows.push(shaped);
        }
        let step_y = px_size * line_spacing;
        let width = ((max_adv * px_size).ceil() as i32 + pad * 2).max(64) as u32;
        let height = (((lines_text.len().saturating_sub(1) as f64) * step_y + px_size * 2.5).ceil() as i32 + pad * 2).max(64) as u32;
        let mut rgba = vec![255u8; (width * height * 4) as usize];

        struct PolyBbox {
            pts: Vec<[f64; 2]>,
            min_x: f64,
            max_x: f64,
            min_y: f64,
            max_y: f64,
        }
        let mut polys: Vec<PolyBbox> = Vec::new();
        for (row_idx, shaped) in shaped_rows.iter().enumerate() {
            let baseline_y = f64::from(pad) + px_size * 1.4 + row_idx as f64 * step_y;
            for glyph in &shaped.glyphs {
                let outline = pdfcraft_fonts::face_glyph(&font_bytes, glyph.id.to_u32()).map_err(|e| format!("{e:?}"))?;
                let ox = f64::from(pad) + glyph.position[0] * px_size;
                let oy = baseline_y - glyph.position[1] * px_size;
                for contour in &outline.contours {
                    if contour.len() < 3 {
                        continue;
                    }
                    let pts: Vec<[f64; 2]> = contour.iter().map(|p| [ox + p[0] * px_size, oy - p[1] * px_size]).collect();
                    let (mut min_x, mut max_x, mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
                    for p in &pts {
                        min_x = min_x.min(p[0]);
                        max_x = max_x.max(p[0]);
                        min_y = min_y.min(p[1]);
                        max_y = max_y.max(p[1]);
                    }
                    polys.push(PolyBbox { pts, min_x, max_x, min_y, max_y });
                }
            }
        }

        let mut row_polys: Vec<usize> = Vec::new();
        for py in 0..height {
            let y_lo = f64::from(py);
            let y_hi = y_lo + 1.0;
            row_polys.clear();
            for (idx, poly) in polys.iter().enumerate() {
                if poly.max_y >= y_lo && poly.min_y <= y_hi {
                    row_polys.push(idx);
                }
            }
            if row_polys.is_empty() {
                continue;
            }
            for px in 0..width {
                let x_lo = f64::from(px);
                let mut hits = 0u8;
                for sy in [0.25, 0.75] {
                    let y = y_lo + sy;
                    for sx in [0.25, 0.75] {
                        let x = x_lo + sx;
                        let mut inside = false;
                        for &pidx in &row_polys {
                            let poly = &polys[pidx];
                            if x < poly.min_x || x > poly.max_x || y < poly.min_y || y > poly.max_y {
                                continue;
                            }
                            let pts = &poly.pts;
                            let n = pts.len();
                            let mut j = n - 1;
                            for i in 0..n {
                                let (xi, yi) = (pts[i][0], pts[i][1]);
                                let (xj, yj) = (pts[j][0], pts[j][1]);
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
        Ok(OcrImage::new(width, height, rgba)?)
    }

    fn blit_onto_a4_300dpi(block: &OcrImage, offset_x: u32, offset_y: u32) -> Result<OcrImage, Box<dyn std::error::Error>> {
        let page_w = 2480u32;
        let page_h = 3508u32;
        let mut rgba = vec![255u8; (page_w * page_h * 4) as usize];
        let src = block.rgba();
        let copy_w = block.width().min(page_w.saturating_sub(offset_x)) as usize;
        let copy_h = block.height().min(page_h.saturating_sub(offset_y)) as usize;
        for y in 0..copy_h {
            let src_start = y * block.width() as usize * 4;
            let dst_start = ((offset_y as usize + y) * page_w as usize + offset_x as usize) * 4;
            rgba[dst_start..dst_start + copy_w * 4].copy_from_slice(&src[src_start..src_start + copy_w * 4]);
        }
        Ok(OcrImage::new(page_w, page_h, rgba)?)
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
    fn bench_thai_ocr_300dpi_stages() -> Result<(), Box<dyn std::error::Error>> {
        let models_dir = repo_dir("models");
        if !has_model_files(&models_dir) || !sarabun_font_path().is_file() {
            return Err("Thai OCR models or Sarabun-Regular.ttf not installed".into());
        }
        let recognizer = load_models(&models_dir)?;
        let lines_text = [
            "ทดสอบสแกนเอกสารภาษาไทย HammerPDF ๒๕๖๙ / 2569",
            "รายงานการเงินประจำปี 2026 สำนักงานใหญ่ กรุงเทพมหานคร",
            "ผู้ใหญ่ ฎีกา ปรากฏการณ์ ทุจริต ปูพื้นฐาน และระบบค้นหาข้อความ",
            "การตรวจสอบความถูกต้องของเอกสารสัญญาซื้อขายฉบับที่ ๑๒๓/๒๕๖๙",
            "บันทึกข้อความ ส่วนราชการ กลุ่มงานพัฒนาระบบสารสนเทศและเครือข่าย",
            "สรุปผลการดำเนินงานไตรมาสที่สี่ ประจำปีงบประมาณ พ.ศ. ๒๕๖๙",
            "Page 1 of 10 - Invoice #INV-2026-0084 Total THB 145,900.00",
            "ลงชื่อผู้ตรวจสอบเอกสาร นายสมชาย ใจดี วันที่ 6 ธันวาคม 2569",
        ];
        let block = rasterize_sarabun_lines_fast(&lines_text, 44.0, 1.4)?;
        let image = blit_onto_a4_300dpi(&block, 180, 220)?;
        let opts = RecognizeOptions { language: "th+en".into() };

        // Warmup
        let warm = recognizer.recognize(&image, &opts)?;
        assert_eq!(warm.len(), lines_text.len(), "expected {} lines, got {}", lines_text.len(), warm.len());

        let runs = 5usize;
        let mut total_ms = Vec::with_capacity(runs);
        let mut prep_det_ms = Vec::with_capacity(runs);
        let mut det_infer_ms = Vec::with_capacity(runs);
        let mut box_extract_ms = Vec::with_capacity(runs);
        let mut prep_rec_ms = Vec::with_capacity(runs);
        let mut rec_infer_ms = Vec::with_capacity(runs);
        let mut ctc_decode_ms = Vec::with_capacity(runs);

        for _ in 0..runs {
            let t_all = std::time::Instant::now();
            let lines = recognizer.recognize(&image, &opts)?;
            assert_eq!(lines.len(), lines_text.len());
            total_ms.push(t_all.elapsed().as_secs_f64() * 1000.0);

            let t0 = std::time::Instant::now();
            let (rw, rh) = super::det_dimensions(image.width(), image.height());
            let det_input = super::prepare_det_input(&image, rw, rh);
            prep_det_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = std::time::Instant::now();
            let tensor = rten::Value::from_shape([1, 3, rh, rw], det_input)?;
            let output = recognizer.det.run_one(tensor.as_view().into(), None)?;
            let (shape, probs) = output.into_shape_vec::<f32, 4>()?;
            super::validate_det_output(shape, probs.len(), (rw, rh))?;
            det_infer_ms.push(t1.elapsed().as_secs_f64() * 1000.0);

            let t2 = std::time::Instant::now();
            let boxes = extract_boxes(&probs, (rw, rh), (image.width(), image.height()))?;
            let mut grouped = super::group_lines(boxes);
            super::clip_adjacent_rows(&mut grouped);
            box_extract_ms.push(t2.elapsed().as_secs_f64() * 1000.0);

            let mut p_rec = 0.0f64;
            let mut r_inf = 0.0f64;
            let mut ctc = 0.0f64;
            for row in &grouped {
                for rect in row {
                    let tr0 = std::time::Instant::now();
                    let Some(rec_in) = prepare_rec_input(&image, rect) else { continue };
                    p_rec += tr0.elapsed().as_secs_f64() * 1000.0;

                    let tr1 = std::time::Instant::now();
                    let rt = rten::Value::from_shape([1, 3, REC_HEIGHT, rec_in.pad_w], rec_in.data)?;
                    let ro = recognizer.rec.run_one(rt.as_view().into(), None)?;
                    let (rshape, rprobs) = ro.into_shape_vec::<f32, 3>()?;
                    let (steps, classes) = validate_rec_output(rshape, rprobs.len())?;
                    r_inf += tr1.elapsed().as_secs_f64() * 1000.0;

                    let tr2 = std::time::Instant::now();
                    let tokens = super::extract_ctc_tokens(&rprobs, steps, classes, &recognizer.dict);
                    let _words = super::tokens_to_words(&tokens, rect, rec_in.resized_w, rec_in.pad_w, steps);
                    ctc += tr2.elapsed().as_secs_f64() * 1000.0;
                }
            }
            prep_rec_ms.push(p_rec);
            rec_infer_ms.push(r_inf);
            ctc_decode_ms.push(ctc);
        }

        let (tmin, tmed, tmean) = summarize_ms(&mut total_ms);
        let (_, dprep, _) = summarize_ms(&mut prep_det_ms);
        let (_, dinf, _) = summarize_ms(&mut det_infer_ms);
        let (_, bext, _) = summarize_ms(&mut box_extract_ms);
        let (_, rprep, _) = summarize_ms(&mut prep_rec_ms);
        let (_, rinf, _) = summarize_ms(&mut rec_infer_ms);
        let (_, ctc, _) = summarize_ms(&mut ctc_decode_ms);
        eprintln!(
            "BENCH_THAI_OCR_300DPI: total min={tmin:.2}ms median={tmed:.2}ms mean={tmean:.2}ms | stages(median): prep_det={dprep:.2}ms det_infer={dinf:.2}ms extract_boxes={bext:.2}ms prep_rec={rprep:.2}ms rec_infer={rinf:.2}ms ctc_decode={ctc:.2}ms"
        );
        Ok(())
    }
}
