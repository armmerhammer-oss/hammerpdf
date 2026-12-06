# HammerPDF v1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build **HammerPDF** — a free, open-source (`MIT OR Apache-2.0`), offline-first Windows x64 Thai PDF workspace forked from `storytold/pdfcraft v0.23.2`, adding offline PaddleOCR Thai ONNX recognition (guided by targeted REA of installed `HippoCraft.exe`) and a native Acrobat-style Scanner-to-PDF subsystem supporting WIA 2.0, 32-bit TWAIN (`Canon G2010/G3010`), and network eSCL.

**Architecture:** Fork `storytold/pdfcraft v0.23.2` (Rust, `edition = "2024"`, `egui` desktop UI) into `d:\project\hippocraft` keeping `upstream` remote intact. Keep all core crates `#![forbid(unsafe_code)]`, isolating Windows WIA 2.0 COM in a tiny audited leaf crate (`crates/scan-wia`) and 32-bit TWAIN (`twain_32.dll`) in a standalone `i686-pc-windows-msvc` helper binary (`tools/hammerpdf-twain32`) communicating over JSON-lines stdin/stdout + temporary PNGs. Integrate offline Thai OCR as `PaddleThaiRecognizer` in `crates/ocr` (targeting `rten` first, with `ort` + bundled `onnxruntime.dll` as approved fallback).

**Tech Stack:** Rust 1.99.1 (`x86_64-pc-windows-msvc` + `i686-pc-windows-msvc`), `storytold/pdfcraft v0.23.2` (`egui`/`eframe`, `rten`, `pdfcraft-create`, `pdfcraft-ocr`, `pdfcraft-engine`), `windows` crate (WIA 2.0 COM), `twain_32.dll` FFI, HTTP/XML (eSCL), REA MCP + Ghidra 12.1.4.

**Spec:** `docs/superpowers/specs/2026-12-04-hammerpdf-design.md`

## Global Constraints

- **Workspace:** `d:\project\hippocraft`, target platform v1: Windows x64 (`x86_64-pc-windows-msvc`) + 32-bit TWAIN helper (`i686-pc-windows-msvc`).
- **Rust floor:** `edition = "2024"`, `rust-version = "1.95"` (host has `rustc 1.99.1`, VS 2022 Community; no `.NET SDK`).
- **Workspace lints (verbatim from `storytold/pdfcraft`):** `[workspace.lints.rust] unsafe_code = "forbid"`; `[workspace.lints.clippy] cognitive_complexity = "deny"`, `too_many_arguments = "deny"`, `wildcard_imports = "deny"`; crate-level `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]`. Any required Windows FFI `unsafe` MUST live only in `crates/scan-wia` or `tools/hammerpdf-twain32` (never in `crates/scan`, `crates/ocr`, `crates/engine`, or `crates/ui-egui`).
- **Naming & branding:** App name **HammerPDF** (`HammerPDF.exe`, `hammerpdf-cli.exe`, `hammerpdf-twain32.exe`), author `armmerhammer-oss`, dual-licensed **MIT OR Apache-2.0**. Zero proprietary `HippoCraft` assets or copied decompiled code; full attribution in `NOTICE` and `ATTRIBUTION.toml` for `storytold/pdfcraft`, Apache-2.0 ONNX models, and SIL OFL Thai fonts (`Sarabun`, `Noto Sans Thai`, `IBM Plex Sans Thai`).
- **Offline standalone runtime:** Zero separate user installs (no Python, .NET, Java, or Tesseract required). If `ort` fallback is needed for Thai ONNX models, `onnxruntime.dll` is bundled inside the portable app folder.
- **Non-blocking UI:** Scanner discovery, page acquisition, deskew, and Thai OCR must never block the `egui` UI thread; live progress and Cancel must remain responsive.

## Review Focus

1. **32-bit TWAIN helper crash, hang, or noisy stdout** → `Twain32Backend` must ignore non-JSON stdout noise, surface a clean `ScanError::HelperCrashed` without crashing `HammerPDF.exe`, and remove temp scan PNGs on drop/cancel *(pinned in Task 6)*.
2. **Zero/missing DPI or oversized raster from scanner** → `pages_to_pdf_bytes` must fall back to requested DPI (default `300.0`), reject/clamp invalid dimensions without `NaN` MediaBox or panic, and produce exact A4 points (`595.28 × 841.89 pt` at 300 DPI) *(pinned in Task 4)*.
3. **Cancel mid-scan or mid-OCR in UI** → Cancelling an active scan or OCR job in `dialogs/scan.rs` must stop background work cleanly, preserve already-staged pages, keep the UI responsive, and never partially mutate an open PDF *(pinned in Task 9)*.
4. **Blank scan page & Thai combining marks in `PaddleThaiRecognizer`** → Blank white pages must return `Ok(vec![])` without panic/NaN boxes; stacked Thai vowels/tone marks (`น้ำ`, `ผู้ใหญ่`, `ปั้นจั่น`, `กี่ปี่`) and mixed Thai/English/digits (`2569`, `๒๕๖๙`) must survive CTC decoding and searchable PDF text-layer extraction in exact UTF-8 order *(pinned in Task 3)*.
5. **Append-to-open-PDF Undo atomicity & unreachable eSCL host** → Appending N scanned pages to an open document must undo in a single `Ctrl+Z` restoring original page count, and an offline eSCL IP (e.g. `192.168.1.203` powered off) must fail/time out within 2 seconds without blocking WIA/TWAIN discovery *(pinned in Tasks 7 & 8)*.

---

## File Structure

- **Fork, branding, fonts & packaging:**
  - `Cargo.toml` — add `crates/scan`, `crates/scan-wia` to workspace members; exclude `tools/hammerpdf-twain32` (32-bit target).
  - `docs/brand/hammerpdf-mark.svg` & `apps/pdfcraft/assets/hammerpdf.ico` — original HammerPDF icon/mark.
  - `crates/ui-egui/src/brand.rs`, `apps/pdfcraft/Cargo.toml`, `apps/pdfcraft-cli/Cargo.toml`, `NOTICE`, `ATTRIBUTION.toml` — HammerPDF binary names (`HammerPDF`, `hammerpdf-cli`), attribution, Thai locale default.
  - `xtask/src/` — model/font/i18n fetchers + `package-win` portable packager.
- **Targeted REA report:**
  - `docs/rea/hippocraft-thai-ocr-notes.md` — clean-room specification of Thai OCR pre/post-processing constants and 207-command diff vs `v0.23.2` (with REA Evidence IDs and post-v1 backlog).
- **Offline Thai OCR:**
  - `crates/ocr/src/paddle_thai.rs` — `PaddleThaiRecognizer` implementing `Recognizer` (`rten` primary, optional `ort` fallback).
  - `crates/ocr/src/lib.rs`, `crates/engine/src/ocr.rs`, `crates/ui-egui/src/` — register `paddle-thai` (`th`, `th+en`).
- **Scanner subsystem:**
  - `crates/scan/Cargo.toml` & `crates/scan/src/{lib.rs, types.rs, manager.rs, mock.rs, pdf.rs, wia.rs, twain32.rs, escl.rs}` — `#![forbid(unsafe_code)]` unified scanner manager, backends, and PDF page builder.
  - `crates/scan-wia/Cargo.toml` & `crates/scan-wia/src/lib.rs` — minimal audited Windows WIA 2.0 COM wrapper.
  - `tools/hammerpdf-twain32/Cargo.toml` & `tools/hammerpdf-twain32/src/{main.rs, twain_ffi.rs, dib.rs, protocol.rs}` — standalone 32-bit (`i686-pc-windows-msvc`) TWAIN helper.
- **App, Engine & CLI wiring:**
  - `crates/engine/src/commands.rs`, `crates/engine/src/catalog.rs`, `crates/engine/src/scan.rs` — `create.scan` command, `Engine::create_from_scanned_pages`, `Engine::append_scanned_pages`.
  - `crates/automation/src/` & `apps/pdfcraft-cli/src/main.rs` — `doc_scan` tool & `hammerpdf-cli scan` subcommand.
  - `crates/ui-egui/src/dialogs/scan.rs`, `crates/ui-egui/src/dialogs.rs`, `crates/ui-egui/src/menus.rs`, `crates/ui-egui/src/commands.rs` — Acrobat-style Scan dialog, menu item, toolbar button, Thai/English copy.

---

### Task 1: Fork `storytold/pdfcraft v0.23.2`, Rebrand to HammerPDF, and Verify Baseline Build

**Files:**
- Create: `docs/brand/hammerpdf-mark.svg`, `apps/pdfcraft/assets/hammerpdf.ico`
- Modify: `Cargo.toml`, `apps/pdfcraft/Cargo.toml`, `apps/pdfcraft-cli/Cargo.toml`, `crates/ui-egui/src/brand.rs`, `crates/ui-egui/src/i18n.rs`, `NOTICE`, `ATTRIBUTION.toml`
- Fetch (local build inputs, gitignored if large): `../craft-i18n` (pinned at `craft-i18n.rev`), `fonts/` (SIL OFL `Sarabun`, `Noto Sans Thai`, `IBM Plex Sans Thai`)

**Interfaces:**
- Consumes: `storytold/pdfcraft` tag `v0.23.2`, `storytold/craft-i18n` at `craft-i18n.rev`.
- Produces: Clean git repo at `d:\project\hippocraft` (`upstream` → `storytold/pdfcraft`), building `HammerPDF.exe` and `hammerpdf-cli.exe` cleanly with Thai UI & bundled OFL Thai fonts.

- [ ] **Step 1: Initialize fork from `storytold/pdfcraft v0.23.2` without losing `docs/superpowers/`**
  Clone `https://github.com/storytold/pdfcraft.git` (at tag `v0.23.2`) into a temporary sibling folder, move `.git` and repository files into `d:\project\hippocraft` preserving `docs/superpowers/specs/` and `docs/superpowers/plans/`, rename remote `origin` → `upstream`, and create branch `main`.
  Run: `git status --short; git remote -v`
  Expected: `upstream` points to `https://github.com/storytold/pdfcraft.git`, `docs/superpowers/` intact.

- [ ] **Step 2: Fetch `craft-i18n` and SIL OFL Thai fonts**
  Clone `https://github.com/storytold/craft-i18n.git` at the commit recorded in `craft-i18n.rev` into `..\craft-i18n`. Download official SIL OFL TTFs for `Sarabun`, `Noto Sans Thai`, and `IBM Plex Sans Thai` (with their `OFL.txt` license files) into `fonts/`.

- [ ] **Step 3: Write failing brand/locale unit test**
  Add a unit test in `crates/ui-egui/src/brand.rs` (`test_hammerpdf_brand_assets_and_default_locale`) asserting `APP_NAME == "HammerPDF"`, `MARK` contains `"<svg"`, and `default_language_for_locale("th-TH") == "th"`.

- [ ] **Step 4: Run test to verify it fails**
  Run: `$env:CRAFT_I18N_DIR="..\craft-i18n"; $env:CRAFT_FONTS_DIR="fonts"; cargo test -p pdfcraft-ui-egui test_hammerpdf_brand_assets_and_default_locale`
  Expected: FAIL (`APP_NAME` / `default_language_for_locale` not defined).

- [ ] **Step 5: Implement HammerPDF rebranding, original SVG/ICO icon, attribution, and Thai locale auto-detect**
  - Create original geometric hammer+page SVG at `docs/brand/hammerpdf-mark.svg` and matching `apps/pdfcraft/assets/hammerpdf.ico`.
  - Add `pub const APP_NAME: &str = "HammerPDF";` in `crates/ui-egui/src/brand.rs` and update `MARK` to embed `hammerpdf-mark.svg`; update window title and About text to `"HammerPDF"`.
  - Configure `[[bin]] name = "HammerPDF"` in `apps/pdfcraft/Cargo.toml` and `[[bin]] name = "hammerpdf-cli"` in `apps/pdfcraft-cli/Cargo.toml`.
  - Implement `default_language_for_locale(tag: &str) -> &'static str` returning `"th"` for tags starting with `"th"` (case-insensitive) and `"en"` otherwise, wired into initial UI preference setup when no user preference is saved.
  - Update `NOTICE` and `ATTRIBUTION.toml` with full `storytold/pdfcraft` and SIL OFL font attributions.

- [ ] **Step 6: Verify build and test pass**
  Run: `$env:CRAFT_I18N_DIR="..\craft-i18n"; $env:CRAFT_FONTS_DIR="fonts"; cargo test -p pdfcraft-ui-egui test_hammerpdf_brand_assets_and_default_locale; cargo build --bin HammerPDF --bin hammerpdf-cli`
  Expected: PASS and `target/debug/HammerPDF.exe` + `target/debug/hammerpdf-cli.exe` exist.

- [ ] **Step 7: Commit**
  Run: `git add -A; git commit -m "feat: fork pdfcraft v0.23.2 and rebrand to HammerPDF with Thai fonts"`

---

### Task 2: Targeted REA of Installed `HippoCraft.exe` & 207-Command Inventory Diff

**Files:**
- Create: `docs/rea/hippocraft-thai-ocr-notes.md`

**Interfaces:**
- Consumes: Installed `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\HippoCraft.exe` (SHA-256 `e18f845cba6f20c63a86352a93e5aa3bfb876ce19887fc740b84167c2df92e22`, PE resources Evidence `ev_d3cc7eb5729481e2c81c2bfe63587247dc0240894e698c72e142a980c898839d`), `hippocraft-cli.exe` 207-command/182-tool dump, `models/ATTRIBUTION.txt`, and `hammerpdf-cli.exe run command_list`.
- Produces: `docs/rea/hippocraft-thai-ocr-notes.md` documenting exact verified constants (det input resize/mean/std/threshold/unclip, rec height/mean/std/CTC blank/dict mapping, Thai line/word grouping) plus command diff and post-v1 non-OCR delta backlog.

- [ ] **Step 1: Diff HippoCraft's 207 commands against HammerPDF (`v0.23.2`)**
  Run `target\debug\hammerpdf-cli.exe run command_list` and compare its command IDs against the 207 command IDs from installed `hippocraft-cli.exe`. Record any missing or Thai-specific commands.

- [ ] **Step 2: Run targeted REA/Ghidra queries on `HippoCraft.exe` for PaddleOCR Thai parameters**
  Call REA `open_binary` on `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\HippoCraft.exe` (`provider_id: "ghidra"`). Use targeted `search_strings` / `search_procedures` / `xrefs` / `analyze_function` ONLY around `"paddle-text-detection.onnx"`, `"paddle-thai-recognition.onnx"`, `"paddle-thai-dict.txt"`, and Thai OCR word/line placement. Record every Evidence ID, separating **Observed**, **Inferred**, and **Unknown**. Always finish by calling `close_binary`.

- [ ] **Step 3: Write `docs/rea/hippocraft-thai-ocr-notes.md`**
  Document:
  1. Target identity & Evidence IDs (`inspect_pe_resources` + Ghidra findings).
  2. Clean-room PaddleOCR Thai specification (det normalization/stride/DB threshold/unclip, rec height `48`, normalization, CTC greedy blank=0 & dict indexing, Thai combining-mark & word-box rules).
  3. 207-command inventory diff vs `v0.23.2` and explicit post-v1 backlog for any non-OCR `th16.10` deltas.

- [ ] **Step 4: Verify REA session closed and spec doc complete**
  Call REA `binary_session` with `{}` and verify `"open": false`. Verify `docs/rea/hippocraft-thai-ocr-notes.md` contains all 3 sections and cites Evidence IDs.

- [ ] **Step 5: Commit**
  Run: `git add docs/rea/hippocraft-thai-ocr-notes.md; git commit -m "docs(rea): record targeted HippoCraft Thai OCR findings and command diff"`

---

### Task 3: Offline Thai OCR Engine (`PaddleThaiRecognizer` in `crates/ocr`)

**Files:**
- Create: `crates/ocr/src/paddle_thai.rs`
- Modify: `crates/ocr/Cargo.toml`, `crates/ocr/src/lib.rs`, `crates/engine/src/ocr.rs`, `crates/ui-egui/src/` (OCR language list), `xtask/src/` (model download + SHA-256 verification), `ATTRIBUTION.toml`
- Test: `crates/ocr/src/paddle_thai.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `docs/rea/hippocraft-thai-ocr-notes.md`, `crates/ocr::Recognizer`, `OcrImage`, `RecognizeOptions`, `Line`, `Word`, `OcrError`, `crates/ocr::merge::rover_merge`.
- Produces:
  - `pub struct PaddleThaiRecognizer` implementing `Recognizer` (`id() -> "paddle-thai"`, `languages() -> vec![("th", "Thai"), ("th+en", "Thai + English")]`).
  - `pub fn decode_ctc_thai(indices: &[usize], probs: &[f32], dict: &[String]) -> (String, f32)`
  - `pub fn load_models(models_dir: &Path) -> Result<PaddleThaiRecognizer, OcrError>`
  - `cargo xtask models-thai` fetching Apache-2.0 `monkt/paddleocr-onnx` (`paddle-text-detection.onnx`, `paddle-thai-recognition.onnx`, `paddle-thai-dict.txt`) with SHA-256 check into `models/`.

- [ ] **Step 1: Add `cargo xtask models-thai` and verify ONNX runtime compatibility (`rten` vs `ort` fallback)**
  Implement `models-thai` in `xtask` downloading the Apache-2.0 `monkt/paddleocr-onnx` files (`PP-OCRv3_mobile_det`, `th_PP-OCRv5_mobile_rec`, `ppocrv5_th_dict.txt`) with SHA-256 verification into `models/` and updating `ATTRIBUTION.toml`.
  Run a quick load check with `rten::Model::load_file` on both ONNX files. **Branch decision per spec §5.2:** If `rten` loads and runs inference on both models cleanly, use pure-Rust `rten`; if `rten` reports an unsupported ONNX operator, add `ort` (`MIT OR Apache-2.0`) behind an `ort-thai` feature in `crates/ocr/Cargo.toml` bundling `onnxruntime.dll` into `target/` & `dist/`.

- [ ] **Step 2: Write failing unit tests (including Review Focus #4)**
  In `crates/ocr/src/paddle_thai.rs`, write tests:
  - `test_decode_ctc_thai_combining_marks_and_digits`: verifies repeated tokens collapse, blank `0` separates repeats, and Thai stacked vowels/tone marks (`น้ำ`, `ผู้ใหญ่`, `ปั้นจั่น`, `กี่ปี่`) + mixed digits (`2569`, `๒๕๖๙`) preserve exact UTF-8 codepoint order.
  - `test_blank_white_image_returns_empty_lines`: feeds a `400×200` pure white `OcrImage` into `PaddleThaiRecognizer::recognize` and asserts `Ok(vec![])` (no panic, no NaN boxes).
  - `test_thai_sample_image_searchable_pdf_roundtrip`: renders a Thai test phrase (`"ทดสอบสแกนเอกสารภาษาไทย ๒๕๖๙ / 2569"`) using bundled `Sarabun` into an `OcrImage`, runs `PaddleThaiRecognizer::recognize` (`language: "th+en"`), writes the invisible text layer via `crates/ocr`, and asserts extracted text contains Thai words and digits.

- [ ] **Step 3: Run tests to verify they fail**
  Run: `cargo test -p pdfcraft-ocr paddle_thai`
  Expected: FAIL (`paddle_thai` module not defined).

- [ ] **Step 4: Implement `PaddleThaiRecognizer` and register `th` / `th+en` in engine & UI**
  - Implement DBNet detection preprocessing, polygon/bbox extraction + unclip, crop + height-48 aspect-preserving resize, recognition inference (`rten`, or `ort` if Step 1 triggered fallback), `decode_ctc_thai`, and reading-order line/word grouping in `crates/ocr/src/paddle_thai.rs` matching `docs/rea/hippocraft-thai-ocr-notes.md`.
  - For `language == "th+en"`, use `ppocrv5_th_dict.txt` directly; if Latin accuracy on the mixed test is below threshold, fuse with `OcrsRecognizer` via `crates/ocr::merge::rover_merge`.
  - Wire `PaddleThaiRecognizer` into `crates/engine/src/ocr.rs` engine selection and expose `"th"` / `"th+en"` in the OCR dialog & `hammerpdf-cli batch --language th`.

- [ ] **Step 5: Run tests and clippy to verify pass**
  Run: `cargo test -p pdfcraft-ocr paddle_thai; cargo clippy -p pdfcraft-ocr -- -D warnings`
  Expected: PASS with zero clippy warnings.

- [ ] **Step 6: Commit**
  Run: `git add crates/ocr crates/engine crates/ui-egui xtask ATTRIBUTION.toml; git commit -m "feat(ocr): add offline PaddleOCR Thai ONNX recognizer"`

---

### Task 4: Core GUI-Agnostic Scanner Crate (`crates/scan`) & DPI-Accurate PDF Builder

**Files:**
- Create: `crates/scan/Cargo.toml`, `crates/scan/src/lib.rs`, `crates/scan/src/types.rs`, `crates/scan/src/manager.rs`, `crates/scan/src/mock.rs`, `crates/scan/src/pdf.rs`
- Modify: `Cargo.toml` (add `crates/scan` to workspace members & `[workspace.dependencies]`)
- Test: `crates/scan/src/pdf.rs`, `crates/scan/src/manager.rs`

**Interfaces:**
- Consumes: `pdfcraft-create`, `pdfcraft-cos`, `craft-image-codecs`.
- Produces:
  - `pub enum ScanBackendKind { Wia, Twain32, Escl, Mock }`
  - `pub enum ScanSource { Flatbed, Adf, Duplex }`
  - `pub enum ColorMode { Color, Grayscale, BlackWhite }`
  - `pub enum PaperSize { A4, Letter, Legal, Auto }`
  - `pub struct ScanDevice { pub id: String, pub name: String, pub backend: ScanBackendKind, pub supports_adf: bool, pub supports_vendor_ui: bool }`
  - `pub struct ScanRequest { pub device_id: String, pub backend: ScanBackendKind, pub source: ScanSource, pub color: ColorMode, pub dpi: u32, pub paper: PaperSize, pub show_vendor_ui: bool }`
  - `pub struct ScannedPage { pub png_bytes: Vec<u8>, pub width: u32, pub height: u32, pub dpi: f64, pub rotation_deg: u16 }`
  - `pub enum ScanEvent { Progress { message: String, fraction: Option<f32> }, Page(ScannedPage), Done { pages: usize }, Cancelled, Error(String) }`
  - `pub trait ScanBackend: Send + Sync { fn kind(&self) -> ScanBackendKind; fn discover(&self) -> Result<Vec<ScanDevice>, ScanError>; fn scan(&self, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError>; }`
  - `pub struct ScanManager` (`discover_all(&self) -> Vec<ScanDevice>`, `start_scan(...)`)
  - `pub fn pages_to_pdf_bytes(pages: &[ScannedPage], fallback_dpi: f64) -> Result<Vec<u8>, ScanError>`

- [ ] **Step 1: Write failing tests (including Review Focus #2)**
  In `crates/scan`:
  - `test_pages_to_pdf_a4_300dpi_exact_mediabox`: builds a `2480×3508` PNG at `dpi = 300.0`, calls `pages_to_pdf_bytes`, parses PDF via `pdfcraft_cos::Document::parse`, and asserts MediaBox width is within `595.2 ± 0.5 pt` and height is within `841.9 ± 0.5 pt`.
  - `test_zero_or_nan_dpi_falls_back_cleanly`: passes `dpi = 0.0` and `dpi = f64::NAN` with `fallback_dpi = 300.0`, asserts valid positive finite MediaBox (no panic, no NaN).
  - `test_rotation_swaps_page_dimensions`: passes `rotation_deg = 90` on a portrait image and asserts landscape MediaBox (`width > height`).
  - `test_scan_manager_merges_and_labels_backends_and_mock_streams_pages`: registers two `MockBackend` instances, verifies `discover_all` returns all devices and `start_scan` emits `Progress` → `Page` → `Done`, and respects `cancel` flag.

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo test -p pdfcraft-scan`
  Expected: FAIL (crate/functions not yet implemented).

- [ ] **Step 3: Implement `crates/scan` (`#![forbid(unsafe_code)]`, `[lints] workspace = true`)**
  Implement all types, `ScanManager`, `MockBackend`, and `pages_to_pdf_bytes` (wrapping `pdfcraft-create` image embedding, applying `rotation_deg`, clamping DPI to `72.0..=1200.0` with `fallback_dpi` default `300.0`, and capping pixel dimensions safely).

- [ ] **Step 4: Run tests and clippy**
  Run: `cargo test -p pdfcraft-scan; cargo clippy -p pdfcraft-scan -- -D warnings`
  Expected: PASS with zero warnings.

- [ ] **Step 5: Commit**
  Run: `git add Cargo.toml crates/scan; git commit -m "feat(scan): add GUI-agnostic scanner crate, mock backend, and DPI-accurate PDF builder"`

---

### Task 5: Windows WIA 2.0 Scanner Backend (`crates/scan-wia` + `WiaBackend`)

**Files:**
- Create: `crates/scan-wia/Cargo.toml`, `crates/scan-wia/src/lib.rs`, `crates/scan/src/wia.rs`
- Modify: `Cargo.toml`, `crates/scan/Cargo.toml`, `crates/scan/src/lib.rs`
- Test: `crates/scan-wia/src/lib.rs`, `crates/scan/src/wia.rs`

**Interfaces:**
- Consumes: `crates/scan::{ScanBackend, ScanBackendKind, ScanDevice, ScanRequest, ScannedPage, ScanEvent, ScanError}`.
- Produces:
  - `crates/scan-wia`: safe Rust API `list_wia_scanners() -> Result<Vec<WiaDeviceInfo>, WiaError>` and `acquire_wia_pages(opts: &WiaAcquireOptions, cancel: Arc<AtomicBool>, on_page: &mut dyn FnMut(WiaPage)) -> Result<(), WiaError>` (encapsulating all COM `unsafe` inside `crates/scan-wia`, with `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`).
  - `crates/scan::wia::WiaBackend` implementing `ScanBackend` (100% safe Rust).

- [ ] **Step 1: Write failing tests for WIA property mapping & safe zero-device discovery**
  - `test_wia_property_mapping`: verifies `ColorMode::{Color, Grayscale, BlackWhite}` → WIA `WIA_IPS_CUR_INTENT` / `WIA_IPA_DATATYPE`, `ScanSource::{Flatbed, Adf, Duplex}` → `WIA_DPS_DOCUMENT_HANDLING_SELECT`, and `PaperSize::A4` at `300 DPI` → `WIA_IPS_XEXTENT = 2480`, `WIA_IPS_YEXTENT = 3508`.
  - `test_wia_discover_does_not_panic_when_no_scanner_connected`: calls `WiaBackend::new().discover()` on Windows host and asserts `Ok(_)` (0 or more devices, never panics or leaks COM init).

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo test -p pdfcraft-scan-wia; cargo test -p pdfcraft-scan wia`
  Expected: FAIL.

- [ ] **Step 3: Implement `crates/scan-wia` and `crates/scan/src/wia.rs`**
  Use `windows` crate (`Win32_Devices_ImageAcquisition`, `Win32_System_Com`, `Win32_System_Com_StructuredStorage`) with STA COM initialization on the scan worker thread (`CoInitializeEx` + RAII guard), `IWiaDevMgr2::EnumDeviceInfo` (filtering `StiDeviceTypeScanner`), `IWiaItem2` property configuration, `IWiaDataTransfer` / `IWiaTransfer` PNG/BMP acquisition (and `DeviceDlg` when `show_vendor_ui == true`), and cooperative `cancel` checks between pages/bands.

- [ ] **Step 4: Run tests and clippy**
  Run: `cargo test -p pdfcraft-scan-wia; cargo test -p pdfcraft-scan wia; cargo clippy -p pdfcraft-scan-wia -p pdfcraft-scan -- -D warnings`
  Expected: PASS with zero warnings.

- [ ] **Step 5: Commit**
  Run: `git add Cargo.toml crates/scan-wia crates/scan; git commit -m "feat(scan): add Windows WIA 2.0 scanner backend"`

---

### Task 6: 32-Bit TWAIN Helper (`tools/hammerpdf-twain32`) & `Twain32Backend` (Canon G2010/G3010 Support)

**Files:**
- Create: `tools/hammerpdf-twain32/Cargo.toml`, `tools/hammerpdf-twain32/src/{main.rs, protocol.rs, twain_ffi.rs, dib.rs}`, `crates/scan/src/twain32.rs`
- Modify: `Cargo.toml` (add `"tools/hammerpdf-twain32"` to `exclude`), `crates/scan/src/lib.rs`
- Test: `tools/hammerpdf-twain32/src/dib.rs`, `tools/hammerpdf-twain32/src/protocol.rs`, `crates/scan/src/twain32.rs`

**Interfaces:**
- Consumes: `crates/scan::{ScanBackend, ScanDevice, ScanRequest, ScannedPage, ScanEvent, ScanError}`; Windows `C:\Windows\twain_32.dll` (`DSM_Entry`).
- Produces:
  - Standalone 32-bit binary `hammerpdf-twain32.exe` (`i686-pc-windows-msvc`) speaking JSON-lines:
    - stdin commands: `{"cmd":"list_sources"}`, `{"cmd":"scan","source_name":"...","dpi":300,"color":"color|gray|bw","paper":"a4|letter|legal|auto","source":"flatbed|adf|duplex","show_vendor_ui":false,"out_dir":"..."}`, `{"cmd":"cancel"}`.
    - stdout events: `{"event":"sources","devices":[...]}`, `{"event":"progress","message":"..."}`, `{"event":"page","path":"...","width":W,"height":H,"dpi":D}`, `{"event":"done","pages":N}`, `{"event":"error","message":"..."}`.
  - `crates/scan::twain32::Twain32Backend` (`with_helper_path(path: PathBuf)`) implementing `ScanBackend`.

- [ ] **Step 1: Add Rust `i686-pc-windows-msvc` target**
  Run: `rustup target add i686-pc-windows-msvc`
  Expected: `info: component 'rust-std' for target 'i686-pc-windows-msvc' is up to date` (or installed).

- [ ] **Step 2: Write failing tests (including Review Focus #1)**
  - In `tools/hammerpdf-twain32`: `test_dib_to_png_24bit_and_1bit` (converts synthetic 24-bit BGR bottom-up DIB and 1-bit monochrome DIB to valid PNG bytes with exact dimensions).
  - In `crates/scan/src/twain32.rs`:
    - `test_twain32_ignores_non_json_stdout_noise_and_reads_pages`: invokes a test script/mock helper emitting stray debug text lines alongside valid JSON `page` + `done` events, verifies pages are returned cleanly.
    - `test_twain32_helper_crash_returns_error_and_cleans_temp_dir`: invokes a mock helper that writes one temp PNG then exits with non-zero code without `done`, verifies `ScanError::HelperCrashed` is returned and `%TEMP%\hammerpdf-scan-*` session directory is cleaned up.
    - `test_twain32_real_list_sources_on_host`: invokes compiled 32-bit `hammerpdf-twain32.exe` with `{"cmd":"list_sources"}` and verifies valid JSON `sources` response listing installed 32-bit TWAIN sources (e.g. Canon G2010/G3010 / WIA-TWAIN bridge) without crashing.

- [ ] **Step 3: Run tests to verify failure**
  Run: `cargo test -p pdfcraft-scan twain32`
  Expected: FAIL.

- [ ] **Step 4: Implement `tools/hammerpdf-twain32` and `crates/scan/src/twain32.rs`**
  - Implement TWAIN 1.9/2.x state machine (States 1→7: hidden message-only HWND, `LoadLibraryW("twain_32.dll")`, `DG_CONTROL/DAT_PARENT/MSG_OPENDSM`, `DAT_IDENTITY/MSG_GETFIRST|MSG_GETNEXT`, `MSG_OPENDS`, capability negotiation `ICAP_XRESOLUTION`/`ICAP_YRESOLUTION`/`ICAP_PIXELTYPE`/`CAP_FEEDERENABLED`/`CAP_DUPLEXENABLED`/`ICAP_SUPPORTEDSIZES`, `MSG_ENABLEDS` with `ShowUI` from `show_vendor_ui`, Windows message pump handling `MSG_PROCESSEVENT` & `MSG_XFERREADY`, `DAT_IMAGENATIVEXFER` DIB→PNG conversion, clean teardown States 7→1).
  - Implement `Twain32Backend` in `crates/scan/src/twain32.rs` spawning `hammerpdf-twain32.exe` (resolved next to current executable or via `HAMMERPDF_TWAIN32_PATH`), managing a RAII temp session directory, streaming JSON-lines, forwarding `cancel` + process kill timeout (1.5s), and mapping exit failures to `ScanError::HelperCrashed`.

- [ ] **Step 5: Build 32-bit helper and run all TWAIN tests**
  Run: `cargo build --manifest-path tools/hammerpdf-twain32/Cargo.toml --target i686-pc-windows-msvc; cargo test --manifest-path tools/hammerpdf-twain32/Cargo.toml --target i686-pc-windows-msvc; $env:HAMMERPDF_TWAIN32_PATH="tools\hammerpdf-twain32\target\i686-pc-windows-msvc\debug\hammerpdf-twain32.exe"; cargo test -p pdfcraft-scan twain32`
  Expected: 32-bit helper builds cleanly and all tests PASS (including real `list_sources` against Windows `twain_32.dll`).

- [ ] **Step 6: Commit**
  Run: `git add Cargo.toml tools/hammerpdf-twain32 crates/scan; git commit -m "feat(scan): add 32-bit TWAIN helper and backend for Canon G2010/G3010"`

---

### Task 7: Network eSCL (AirScan) Scanner Backend (`crates/scan/src/escl.rs`)

**Files:**
- Create: `crates/scan/src/escl.rs`
- Modify: `crates/scan/Cargo.toml`, `crates/scan/src/lib.rs`, `crates/scan/src/manager.rs`
- Test: `crates/scan/src/escl.rs`

**Interfaces:**
- Consumes: `crates/scan::{ScanBackend, ScanBackendKind, ScanDevice, ScanRequest, ScannedPage, ScanEvent, ScanError}`.
- Produces: `crates/scan::escl::EsclBackend` supporting mDNS/UDP `_uscan._tcp.local.` discovery (bounded 1.5s window), explicit host/IP URLs (e.g. `http://192.168.1.203/eSCL`), `/eSCL/ScannerCapabilities` parsing, `/eSCL/ScanJobs` POST + `/NextDocument` download + `DELETE` on cancel.

- [ ] **Step 1: Write failing tests (including Review Focus #5)**
  - `test_escl_parse_capabilities_xml`: parses a Canon/Mopria `/eSCL/ScannerCapabilities` XML fixture and verifies supported DPIs, color modes, Platen/ADF flags, and max width/height.
  - `test_escl_malformed_xml_returns_clean_error`: verifies malformed XML yields `Err(ScanError::Protocol(_))` without panic.
  - `test_escl_unreachable_host_times_out_under_2_5s`: configures `EsclBackend` with an unreachable/blackhole address (`192.0.2.1` or refused localhost port) and asserts `discover()` completes in `< 2.5s` without blocking other backends.
  - `test_escl_scan_job_against_local_mock_http_server`: spins up a tiny `std::net::TcpListener` mock eSCL server serving `201 Created` (`Location: /eSCL/ScanJobs/1`) + PNG on `/NextDocument` then `404`, and verifies `EsclBackend::scan` emits `Page` + `Done` (and sends `DELETE` when cancelled).

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo test -p pdfcraft-scan escl`
  Expected: FAIL.

- [ ] **Step 3: Implement `crates/scan/src/escl.rs` (100% safe Rust) and register in `ScanManager::with_default_backends()`**
  Use workspace-compatible HTTP/XML crates with strict connect/read timeouts (`2s` discovery, `60s` page transfer) and wire `WiaBackend`, `Twain32Backend`, and `EsclBackend` into `ScanManager::with_default_backends()`.

- [ ] **Step 4: Run tests and clippy**
  Run: `cargo test -p pdfcraft-scan escl; cargo clippy -p pdfcraft-scan -- -D warnings`
  Expected: PASS with zero warnings.

- [ ] **Step 5: Commit**
  Run: `git add crates/scan; git commit -m "feat(scan): add network eSCL AirScan backend with timeout isolation"`

---

### Task 8: Engine & CLI Integration (`create.scan`, Append-with-Undo, and `hammerpdf-cli scan`)

**Files:**
- Create: `crates/engine/src/scan.rs`
- Modify: `crates/engine/Cargo.toml`, `crates/engine/src/lib.rs`, `crates/engine/src/commands.rs`, `crates/engine/src/catalog.rs`, `crates/automation/src/`, `apps/pdfcraft-cli/src/main.rs`
- Test: `crates/engine/src/scan.rs`, `apps/pdfcraft-cli/tests/`

**Interfaces:**
- Consumes: `crates/scan::{ScanManager, ScannedPage, pages_to_pdf_bytes}`, `crates/ocr::{preprocess, PaddleThaiRecognizer}`.
- Produces:
  - Registered command ID `"create.scan"` (`menu: "File"`, label `"Create PDF from Scanner…"`).
  - `pub struct ScanPostProcess { pub auto_deskew: bool, pub auto_ocr_language: Option<String> }`
  - `Engine::create_from_scanned_pages(&mut self, pages: &[ScannedPage], post: &ScanPostProcess) -> Result<DocId, EngineError>`
  - `Engine::append_scanned_pages(&mut self, doc: DocId, pages: &[ScannedPage], post: &ScanPostProcess) -> Result<usize, EngineError>` (single undoable history step)
  - CLI: `hammerpdf-cli scan --list` and `hammerpdf-cli scan --device <name> [--dpi 300] [--color color|gray|bw] [--source flatbed|adf] [--ocr th] --out <file.pdf>`
  - Automation tool: `doc_scan`

- [ ] **Step 1: Write failing tests (including Review Focus #5 Undo atomicity)**
  - `test_create_scan_command_registered_in_catalog`: asserts `"create.scan"` exists in `command_list` under `"File"` menu.
  - `test_append_scanned_pages_is_single_undoable_operation`: opens a 2-page blank PDF, calls `append_scanned_pages` with 3 mock `ScannedPage`s → asserts page count is `5`; calls `edit_undo` once → asserts page count returns to `2`; calls `edit_redo` once → asserts page count returns to `5`.
  - `test_create_from_scanned_pages_with_deskew_and_thai_ocr`: passes a synthetic Thai scanned `ScannedPage` with `auto_deskew: true` and `auto_ocr_language: Some("th".into())`, asserts resulting document has 1 page and searchable Thai text.

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo test -p pdfcraft-engine scan`
  Expected: FAIL.

- [ ] **Step 3: Implement `crates/engine/src/scan.rs`, command registration, `doc_scan`, and `hammerpdf-cli scan`**
  Wire `pages_to_pdf_bytes` + optional `pdfcraft_ocr::preprocess` deskew + optional `PaddleThaiRecognizer` text layer + engine document creation/page-append (wrapping multi-page append as one history transaction), then expose `hammerpdf-cli scan` and `doc_scan`.

- [ ] **Step 4: Run tests and clippy**
  Run: `cargo test -p pdfcraft-engine scan; cargo test -p pdfcraft-cli; cargo clippy -p pdfcraft-engine -p pdfcraft-cli -- -D warnings`
  Expected: PASS with zero warnings.

- [ ] **Step 5: Commit**
  Run: `git add crates/engine crates/automation apps/pdfcraft-cli; git commit -m "feat(engine,cli): wire create.scan, undoable page append, and hammerpdf-cli scan"`

---

### Task 9: Acrobat-Style Scan Dialog & Toolbar Integration in `crates/ui-egui`

**Files:**
- Create: `crates/ui-egui/src/dialogs/scan.rs`
- Modify: `crates/ui-egui/Cargo.toml`, `crates/ui-egui/src/dialogs.rs`, `crates/ui-egui/src/dialogs/host.rs`, `crates/ui-egui/src/menus.rs`, `crates/ui-egui/src/commands.rs`, `crates/ui-egui/src/i18n.rs` (Thai & English labels for Scan UI)
- Test: `crates/ui-egui/src/dialogs/scan.rs` (`egui_kittest` / dialog state tests)

**Interfaces:**
- Consumes: `crates/scan::{ScanManager, ScanDevice, ScanRequest, ScannedPage, ScanEvent, ScanSource, ColorMode, PaperSize}`, `crates/engine::{Engine::create_from_scanned_pages, Engine::append_scanned_pages, ScanPostProcess}`.
- Produces:
  - `pub struct ScanDialogState` rendered inside `dialogs/host.rs`, triggered by `File ▸ Create PDF from Scanner…` (`create.scan`), Toolbar Scan icon button, and Command Palette (`Ctrl+K`).
  - Features: device selector with backend badge (`WIA` / `TWAIN-32` / `eSCL`) + Refresh + optional manual eSCL IP input, Flatbed multi-page loop (`+ สแกนหน้าถัดไป`) & ADF mode, Color/DPI/Paper size selectors, `"ใช้หน้าต่างของเครื่องสแกนเอง"` (`show_vendor_ui`) checkbox, live thumbnail staging tray (preview, rotate 90° CW/CCW, move left/right, delete), Destination radio (`สร้าง PDF ใหม่` vs `ต่อท้ายไฟล์ที่เปิดอยู่`), Auto Deskew + Auto Thai OCR (`th`/`th+en`) checkboxes, non-blocking worker thread with live progress bar and Cancel button.

- [ ] **Step 1: Write failing UI state & cancel tests (including Review Focus #3)**
  In `crates/ui-egui/src/dialogs/scan.rs` tests (using `MockBackend`):
  - `test_scan_dialog_multipage_staging_rotate_reorder_delete`: runs two Flatbed scans via `MockBackend`, rotates page 1 CW (`rotation_deg == 90`), moves page 2 before page 1, deletes page 2, and asserts staged pages match expected order and rotation.
  - `test_scan_dialog_cancel_mid_scan_preserves_prior_pages_and_recovers`: stages 1 page, starts a slow mock scan for page 2, triggers Cancel, verifies worker stops, dialog returns to Idle with page 1 intact, and active document was not mutated.
  - `test_scan_dialog_append_option_disabled_when_no_document_open`: verifies Destination defaults to "Create new PDF" and disables "Append to active PDF" when no document tab is open.

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo test -p pdfcraft-ui-egui dialogs::scan`
  Expected: FAIL.

- [ ] **Step 3: Implement `crates/ui-egui/src/dialogs/scan.rs` and wire menu, toolbar, and Thai/English strings**
  Keep helper functions small to satisfy `clippy::cognitive_complexity` and `clippy::too_many_arguments`. Spawn scanner discovery and scan/OCR jobs on background threads communicating over `std::sync::mpsc::channel` with `ctx.request_repaint()` so the `egui` loop never blocks.

- [ ] **Step 4: Run tests and clippy**
  Run: `$env:CRAFT_I18N_DIR="..\craft-i18n"; $env:CRAFT_FONTS_DIR="fonts"; cargo test -p pdfcraft-ui-egui dialogs::scan; cargo clippy -p pdfcraft-ui-egui -- -D warnings`
  Expected: PASS with zero warnings.

- [ ] **Step 5: Commit**
  Run: `git add crates/ui-egui; git commit -m "feat(ui): add Acrobat-style Scan to PDF dialog with staging tray and Thai OCR"`

---

### Task 10: Portable Windows x64 Packaging, Attribution Audit, & Verification

**Files:**
- Modify: `xtask/src/` (add `package-win` command), `README.md`, `NOTICE`, `ATTRIBUTION.toml`
- Create (build output, gitignored): `dist/HammerPDF-win-x64/`

**Interfaces:**
- Consumes: All workspace release binaries (`HammerPDF.exe`, `hammerpdf-cli.exe`), 32-bit helper (`hammerpdf-twain32.exe`), `models/`, `fonts/`, and license files.
- Produces: Standalone portable bundle `dist/HammerPDF-win-x64/` containing `HammerPDF.exe`, `hammerpdf-cli.exe`, `hammerpdf-twain32.exe`, `models/`, `fonts/`, `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`, `ATTRIBUTION.toml` (and `onnxruntime.dll` only if Task 3 activated `ort` fallback).

- [ ] **Step 1: Implement `cargo xtask package-win` and update `README.md`**
  Build release x64 (`HammerPDF.exe`, `hammerpdf-cli.exe`) with `CRAFT_I18N_DIR` and `CRAFT_FONTS_DIR`, build release 32-bit (`hammerpdf-twain32.exe` for `i686-pc-windows-msvc`), and assemble `dist/HammerPDF-win-x64/` with all models, OFL fonts, and license/attribution files. Write clean `README.md` (Thai + English) documenting features, build steps, Canon/WIA/TWAIN/eSCL scanner support, and MIT/Apache-2.0 credits.

- [ ] **Step 2: Run full automated verification suite**
  Run:
  ```powershell
  $env:CRAFT_I18N_DIR="..\craft-i18n"
  $env:CRAFT_FONTS_DIR="fonts"
  cargo clippy --workspace -- -D warnings
  cargo test -p pdfcraft-ocr -p pdfcraft-scan -p pdfcraft-scan-wia -p pdfcraft-engine -p pdfcraft-ui-egui
  cargo test --manifest-path tools/hammerpdf-twain32/Cargo.toml --target i686-pc-windows-msvc
  cargo xtask package-win
  ```
  Expected: Zero warnings, all tests PASS, `dist/HammerPDF-win-x64\` populated.

- [ ] **Step 3: Run portable bundle smoke test & open-source compliance check**
  Run:
  ```powershell
  .\dist\HammerPDF-win-x64\hammerpdf-cli.exe --version
  .\dist\HammerPDF-win-x64\hammerpdf-cli.exe scan --list
  .\dist\HammerPDF-win-x64\hammerpdf-cli.exe run command_list | Select-String "create.scan"
  ```
  Verify `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`, and `ATTRIBUTION.toml` exist in `dist\HammerPDF-win-x64\` and no proprietary `HippoCraft` icons/assets are present.

- [ ] **Step 4: Commit**
  Run: `git add xtask README.md NOTICE ATTRIBUTION.toml; git commit -m "chore: add Windows x64 portable packager and HammerPDF documentation"`

- [ ] **Step 5: Hardware Acceptance Checklist (run with user when Canon G2010 USB / Canon G3010 Wi-Fi is powered on)**
  1. Launch `dist\HammerPDF-win-x64\HammerPDF.exe` → confirm Thai UI loads and **File ▸ สแกนจากเครื่องสแกน...** opens Scan dialog.
  2. Confirm Canon G2010 (`TWAIN-32` / `WIA`) or Canon G3010 (`TWAIN-32` Network / `eSCL`) appears in device list.
  3. Scan 2 Thai pages via Flatbed loop, rotate/reorder in staging tray, enable **Auto Thai OCR** → create new PDF → verify Thai text is selectable/searchable and A4 proportions are exact.
  4. Scan 1 more page with **Append to currently open PDF** → verify page count increases and `Ctrl+Z` cleanly undoes the append.
