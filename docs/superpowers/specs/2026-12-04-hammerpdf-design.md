# HammerPDF — Design Document

- **Date:** 2026-12-04
- **Author / Brand:** `armmerhammer-oss` (Suchakree)
- **App Name:** **HammerPDF** (`HammerPDF.exe`, `hammerpdf-cli.exe`, `hammerpdf-twain32.exe`)
- **License:** Dual-licensed **MIT OR Apache-2.0** (compatible with upstream `storytold/pdfcraft`, Apache-2.0 OCR models, and SIL OFL Thai fonts)
- **Workspace:** `d:\project\hippocraft`

---

## 1. Intent & Why

The user wants a **free, open-source, offline-first Thai PDF workspace on Windows** that combines:
1. **Full Acrobat-class PDF reading, editing, forms, signing, and Thai language/OCR capabilities** comparable to (and newer than) the installed `HippoCraft` (`0.16.1-th16.10.b3944`), whose source repository (`dojojin/hippocraft`) is currently private.
2. **First-class, built-in "Scan from Printer → PDF" inside the app (like Adobe Acrobat)** — supporting the user's real hardware (**Canon G2010 USB** and **Canon G3010 Wi-Fi**, both using 32-bit TWAIN drivers on Windows) as well as standard WIA 2.0 and network eSCL scanners, with multi-page capture, page staging, and optional automatic offline Thai OCR.

Because `HippoCraft.exe` is itself a fork of the open-source Rust project **`storytold/pdfcraft`** (MIT OR Apache-2.0, now at `v0.23.2`, which already merged Thai UI, Thai dictionary word-wrapping, Thai in-place text editing, and Thai Fill & Sign), building **HammerPDF** as a clean open-source fork of `storytold/pdfcraft` lets us inherit all 207+ PDF commands legally and cleanly, focus targeted Reverse Engineering (REA) only on the Thai-specific gaps between `HippoCraft.exe` and upstream `pdfcraft`, and invest engineering effort into a rock-solid native Windows Scanner-to-PDF subsystem.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals (v1)
1. **Complete Acrobat-class PDF editor on Windows x64** inherited from `storytold/pdfcraft` (`v0.23.2` / `main`), branded cleanly as **HammerPDF** (`HammerPDF.exe` + `hammerpdf-cli.exe`), with Thai UI (`th`) selectable/default and full attribution to `storytold/pdfcraft`.
2. **Native "Scan from Scanner → PDF" inside HammerPDF** (File menu `File ▸ Create PDF from Scanner…`, Toolbar Scan button, Command Palette `create.scan`, and `hammerpdf-cli scan`):
   - **3 Windows scanner backends** behind one unified abstraction:
     - **WIA 2.0** (native in-process COM `IWiaDevMgr2` on Windows x64)
     - **32-bit TWAIN helper (`hammerpdf-twain32.exe`)** to drive 32-bit Windows TWAIN `.ds` drivers such as Canon `C:\Windows\twain_32\SG20\CNC183AD.ds` (G2010 USB) and `CNC183AD_Network.ds` (G3010 Network), plus optional toggle to open the vendor's native scanner UI
     - **Network eSCL (AirScan)** for driverless Wi-Fi MFPs over HTTP/HTTPS
   - **Acrobat-like workflow**: device selector + refresh, Flatbed (multi-page loop: scan → preview → "Scan next page" → finish) & ADF feeder, Color / Grayscale / B&W, DPI (150 / 200 / 300 / 600), Paper size (A4 / Letter / Legal / Auto), live thumbnail staging tray (preview, rotate 90° CW/CCW, reorder, delete), destination (**Create new PDF** or **Append to currently open PDF**), and post-processing toggles (**Auto Deskew** + **Auto Thai OCR**).
3. **Offline Thai OCR & Thai Font Parity (via targeted REA + clean-room implementation)**:
   - Integrate an offline ONNX recognizer in `crates/ocr` (targeting pure-Rust `rten` first, with `ort` + bundled `onnxruntime.dll` as fallback if needed) using open-source **Apache-2.0** Thai OCR models from `monkt/paddleocr-onnx` (`PP-OCRv3_mobile_det` + `th_PP-OCRv5_mobile_rec` + `ppocrv5_th_dict.txt`) so scanned Thai documents produce accurate searchable PDFs completely offline.
   - Bundle/configure open-source **OFL** Thai fonts (**Sarabun**, **Noto Sans Thai**, **IBM Plex Sans Thai**) via `CRAFT_FONTS_DIR` so Thai editing, forms, and OCR text layers render reliably.
   - Use **REA (Ghidra 12.1.4)** selectively on the installed `HippoCraft.exe` (`0.16.1-th16.10.b3944`, SHA-256 `e18f845cba6f20c63a86352a93e5aa3bfb876ce19887fc740b84167c2df92e22`, PE resources Evidence `ev_d3cc7eb5729481e2c81c2bfe63587247dc0240894e698c72e142a980c898839d`) and the extracted 207-command / 182-tool inventory to verify Thai OCR pre/post-processing parameters and any Thai font/export gaps — re-implementing cleanly in Rust without copying decompiled code, and logging any non-OCR `th16.10` deltas for post-v1 backlog.
4. **Clean Open-Source Distribution**: MIT OR Apache-2.0 license, `NOTICE` / `ATTRIBUTION.toml` covering upstream `storytold/pdfcraft`, ONNX models, and OFL fonts, plus a portable Windows x64 build (`HammerPDF.exe`, `hammerpdf-cli.exe`, `hammerpdf-twain32.exe`, `models/`, `fonts/`).

### Non-Goals (Deferred beyond v1)
- WebAssembly / browser edition (`pdfcraft-web`).
- macOS and Linux builds/installers (keep core crates clean so cross-platform support can be added later, but v1 tests & ships Windows x64 only).
- Microsoft Store (MSIX) packaging or code-signed installers.
- Cloud handwriting OCR (e.g., OpenTyphoon API).
- Full binary-wide decompilation of `HippoCraft.exe` (redundant because >95% is open-source `storytold/pdfcraft`).

### Anti-Goals (What would make v1 a failure even if it compiles)
- **Can't scan from Canon G2010 / G3010**: Implementing only 64-bit TWAIN or WIA without a 32-bit TWAIN bridge would leave the user's Canon `twain_32\SG20` drivers unusable.
- **UI freezes during scanning or OCR**: Scanner warm-up, image transfer, and Thai OCR must run asynchronously off the `egui` UI thread with live progress and a working Cancel button.
- **External runtime dependency hell**: Requiring the user to install Python, .NET, Java, or Tesseract separately for scanning or Thai OCR violates the standalone offline desktop experience.
- **Licensing / branding contamination**: Shipping proprietary HippoCraft icons/branding or copying decompiled binary output directly would taint the open-source release.

---

## 3. Constraints & Environment Findings

- **Host environment (verified):**
  - OS: Windows x64 (`d:\project\hippocraft`)
  - Toolchain: `rustc 1.99.1`, `cargo 1.99.1` (`x86_64-pc-windows-msvc`), Visual Studio 2022 Community (`C:\Program Files\Microsoft Visual Studio\2022\Community`). Note: `.NET SDK` is not installed (`dotnet --list-sdks` is empty), so building the 32-bit TWAIN helper in Rust (`rustup target add i686-pc-windows-msvc`) avoids adding any foreign toolchain.
  - REA / Ghidra: `D:\rea-tools\ghidra_12.1.4_PUBLIC` + JDK 21 ready via REA MCP server.
  - Local scanners detected on machine:
    - **Canon G3010 TCP** (`IP_192.168.1.203`, currently powered off during recon) — 32-bit TWAIN driver `C:\Windows\twain_32\SG20\CNC183AD_Network.ds`
    - **Canon G2010 series** (`USB003`, currently disconnected during recon) — 32-bit TWAIN driver `C:\Windows\twain_32\SG20\CNC183AD.ds`, plus WIA PnP device `Image\Canon G2010 series`
    - Windows WIA-to-TWAIN bridge `C:\Windows\twain_32\wiatwain.ds`
- **Upstream `storytold/pdfcraft` constraints:**
  - Rust `edition = "2024"`, `rust-version = "1.95"` (satisfied by local `1.99.1`).
  - Strict workspace lints (`#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]`) — all new crates (`crates/scan`, `apps/hammerpdf-twain32`, Thai OCR additions) MUST obey these lints.
  - `crates/ui-egui` embeds interface translations from public `storytold/craft-i18n` (pinned by `craft-i18n.rev`) and uses `craft-menu` / `craft-ui` from `storytold/craft-libs`.
  - `crates/ocr` already depends on `rten` (`features = ["onnx_format", "rten_format"]`) and `rten-imageproc`, exposing a `Recognizer` trait, `preprocess`, and invisible searchable Type3+ToUnicode text-layer generation.
- **Architecture boundary for 32-bit TWAIN:**
  - A 64-bit Windows process (`HammerPDF.exe`) **cannot** `LoadLibrary` 32-bit `twain_32.dll` / `CNC183AD.ds`. Therefore, TWAIN 32-bit MUST execute in an isolated 32-bit child process (`hammerpdf-twain32.exe`) managed by `crates/scan`.

---

## 4. Approaches Considered

| Approach | Summary | Trade-offs |
|---|---|---|
| **Approach A (Selected)** | **Fork `storytold/pdfcraft` (`v0.23.2`, Rust) + targeted REA on `HippoCraft.exe` for Thai OCR/font gaps + native Scanner-to-PDF (WIA + 32-bit TWAIN helper + eSCL)** | **Pros:** Full 207+ Acrobat-class PDF commands immediately; newer than installed HippoCraft (`0.23.2` vs `0.16.1`); 100% clean MIT/Apache-2.0 open source; pure-Rust stack with zero external runtime dependencies. **Cons:** Large Rust workspace (~33 crates), first compile takes ~5–10 minutes. |
| **Approach B (Rejected)** | Full REA blueprint of `HippoCraft.exe` → clean-room rewrite from scratch (e.g., Tauri + React + PDFium/MuPDF) | **Pros:** Lighter codebase, modern web UI easier to tweak. **Cons:** Rebuilding 207 PDF features (incremental save, Thai text editing, forms, digital signatures, redaction, PDF/A) from scratch is a multi-month effort; v1 would lose most Acrobat-class features. |
| **Approach C (Rejected)** | Deep whole-binary REA/Ghidra report of 112 MB `HippoCraft.exe` first before choosing stack | **Pros:** Zero upfront build commitment. **Cons:** Heavy Ghidra analysis time/RAM spent largely re-analyzing the >95% of code that is already readable open-source in `storytold/pdfcraft`. |

**Why Approach A was chosen:** The user selected Approach A to get full Acrobat/HippoCraft-class PDF functionality, genuine open-source ownership (`HammerPDF`), and native Canon-compatible scanning in the shortest reliable path.

---

## 5. Architecture & Design Decisions

### 5.1 Decisions Made by User
- **Project strategy:** Approach A (open-source fork of `storytold/pdfcraft` + targeted REA of `HippoCraft.exe` + native scanner subsystem).
- **App Name:** **HammerPDF** (under `armmerhammer-oss`).
- **Scanner UX & Flow:** Acrobat-style dialog inside the app (File menu + Toolbar), supporting Flatbed multi-page loop + ADF, DPI/color/paper size settings, thumbnail preview with rotate/reorder/delete, create new PDF or append to current PDF, and optional Auto Deskew + Auto Thai OCR.

### 5.2 Engineering Calls Made by Us (Reviewable Defaults)
1. **32-bit TWAIN helper in pure Rust (`i686-pc-windows-msvc`)** instead of C#/C++:
   - *Reason:* Local machine already has `rustup` + VS2022 Build Tools (no .NET SDK). Keeps one language/build pipeline and produces a tiny standalone `hammerpdf-twain32.exe` with zero runtime dependencies.
2. **Helper IPC protocol**: JSON-lines (`stdin`/`stdout`) + temporary PNG files in `%TEMP%\hammerpdf-scan-<session>\`:
   - *Reason:* Simple, crash-isolated (if a flaky vendor TWAIN driver crashes, `HammerPDF.exe` stays alive and reports an error cleanly), and easy to unit-test with a mock helper binary.
   - Commands: `list_sources`, `scan` (args: `source_name`, `dpi`, `color_mode`, `paper_size`, `feeder`, `show_vendor_ui`, `out_dir`), `cancel`.
   - Events emitted on `stdout`: `{"event":"progress",...}`, `{"event":"page","path":"...","width":...,"height":...,"dpi":...}`, `{"event":"done","pages":N}`, `{"event":"error","message":"..."}`.
3. **Unified `crates/scan` crate (GUI-agnostic)** following `storytold/pdfcraft`'s crate separation ("engines remain independent of egui"):
   - Exposes `ScanManager`, `ScanDevice`, `ScanBackendKind` (`Wia`, `Twain32`, `Escl`, plus `Mock` for tests), `ScanRequest`, `ScannedPage`, and `ScanEvent` channel.
   - Discovery merges devices from all 3 backends and deduplicates/labels by backend so the user clearly sees e.g. `Canon G3010 (TWAIN-32)` vs `Canon G2010 (WIA)` vs `Canon G3010 (eSCL)`.
   - Also supports a **"Use scanner's own dialog" (`show_vendor_ui`)** checkbox for TWAIN/WIA power-users who want Canon's native ScanGear settings.
4. **PDF Assembly & Append Path**:
   - Reuse upstream `crates/create` image-to-PDF pipeline (the same core used by `create.images` / `--create-images`) with explicit DPI metadata so an A4 300 DPI scan produces exact A4 PDF page dimensions (`595.28 × 841.89 pt`), and reuse `crates/organize` / engine page-insert APIs when destination = **"Append to currently open PDF"**.
5. **Offline Thai OCR Pipeline (`crates/ocr`)** *(refined with engineering calls)*:
   - **Primary model selection (verified from `HippoCraft\models\ATTRIBUTION.txt`, Apache-2.0):** Use `monkt/paddleocr-onnx` pre-converted ONNX models — `paddle-text-detection.onnx` (`PP-OCRv3_mobile_det`), `paddle-thai-recognition.onnx` (`th_PP-OCRv5_mobile_rec`), and `paddle-thai-dict.txt` (`ppocrv5_th_dict.txt`). *(Optional upgrade to OpenThai 2.0 ONNX can follow later once verified against the runtime.)*
   - **`th+en` mixed-language strategy *(engineering call)*:** Use `ppocrv5_th_dict.txt` directly when it covers Thai + ASCII/Latin characters; if Latin/digit accuracy on mixed documents needs improvement, combine `PaddleThaiRecognizer` with upstream `OcrsRecognizer` using `crates/ocr::merge` (`rover_merge`).
   - **Inference runtime & fallback *(engineering call)*:** Target pure-Rust `rten` (`onnx_format`, already in `crates/ocr/Cargo.toml`) first. If `rten` lacks any ONNX operator required by `PP-OCRv3 det` or `th_PP-OCRv5_mobile_rec` during the initial model-load check, fall back cleanly to the `ort` crate (MIT/Apache-2.0) bundling `onnxruntime.dll` inside the portable app directory — preserving 100% offline, standalone execution with zero separate user installs.
   - **Targeted REA scope & non-OCR deltas *(engineering call)*:** Run targeted REA/Ghidra on `HippoCraft.exe` (`0.16.1-th16.10.b3944`) specifically on PaddleOCR/Thai symbols & strings to verify image normalization (mean/std, resize stride, box unclip ratio, CTC blank index, Thai combining-mark ordering, and word/line grouping into PDF invisible text runs), plus diff the 207-command / 182-tool inventory against `storytold/pdfcraft v0.23.2`. In v1, implement the Thai OCR pipeline, bundled OFL Thai fonts, and any critical Thai font/rendering gaps cleanly in Rust without copying decompiled code; any non-OCR `th16.10` cosmetic/preset differences discovered by REA are documented in `docs/rea/hippocraft-thai-ocr-notes.md` for a post-v1 backlog rather than expanding v1 scope.
   - Register `th` / `th+en` language option in `crates/ocr`, `crates/ui-egui` OCR dialog, `crates/ui-egui` Scan dialog ("Auto Thai OCR"), and `hammerpdf-cli`.
6. **Thai Fonts & Branding**:
   - Bundle SIL OFL **Sarabun**, **Noto Sans Thai**, and **IBM Plex Sans Thai** in `fonts/` (downloaded cleanly from official Google Fonts / OFL sources via `xtask`, never copying proprietary HippoCraft assets).
   - Default UI language auto-detects Windows locale (Thai `th` when system locale is Thai) and stays switchable in Preferences.
   - Custom **HammerPDF** original SVG/ICO app icon, window title, CLI binary name (`hammerpdf-cli`), and clean `README.md` + `ATTRIBUTION.toml` + `NOTICE`.
7. **Target base commit & Git layout**:
   - Initialize `d:\project\hippocraft` as the **HammerPDF** git repository forked from `storytold/pdfcraft` `v0.23.2` (keeping `upstream` remote pointing to `https://github.com/storytold/pdfcraft.git` so future upstream fixes can be merged cleanly).

---

## 6. Component & Data Flow Overview

```text
┌─────────────────────────────────────────────────────────────────────────┐
│ HammerPDF.exe (x64, crates/ui-egui + apps/hammerpdf)                    │
│  ├── File ▸ Create PDF from Scanner… / Toolbar Scan / Command Palette  │
│  ├── dialogs/scan.rs (Device, Source, DPI, Color, Thumbnails, OCR opt)  │
│  └── Background Worker Thread (non-blocking progress + Cancel)          │
│         │                                                               │
│         ▼                                                               │
│  crates/scan (GUI-agnostic ScanManager + ScanEvent channel)             │
│   ├── WiaBackend      (in-process Windows COM IWiaDevMgr2)              │
│   ├── Twain32Backend  ──► spawns hammerpdf-twain32.exe (i686)           │
│   │                       └── twain_32.dll (Canon SG20 USB & Network)   │
│   ├── EsclBackend     (HTTP/HTTPS AirScan discovery & ScanJobs)         │
│   └── MockBackend     (deterministic unit/integration tests)            │
│         │  Vec<ScannedPage { png_bytes, width, height, dpi }>           │
│         ▼                                                               │
│  Post-Processing Pipeline                                               │
│   ├── Optional Auto Deskew (crates/ocr::preprocess)                     │
│   ├── Image → PDF Pages    (crates/create with exact DPI sizing)        │
│   ├── Optional Thai OCR    (crates/ocr::paddle_thai via rten ONNX)      │
│   └── Open as New Tab OR Append to Active Document (crates/engine)      │
└─────────────────────────────────────────────────────────────────────────┘
```

---

## 7. What's Left to the Builder (Implementation Plan Phase)

The following implementation details are intentionally left to `writing-plans` and the implementer:
- Exact crate Cargo dependency versions (`windows` crate feature selection for WIA2, HTTP client reuse for eSCL, `rten` tensor helper signatures).
- Exact `crates/ui-egui/src/dialogs/scan.rs` layout spacing, thumbnail caching, and `craft-i18n` Thai/English localization keys.
- Exact `xtask` subcommands for fetching OFL Thai fonts, Apache-2.0 Thai OCR ONNX models (with SHA-256 verification), and packaging portable Windows releases (`dist/HammerPDF-win-x64/`).
- Exact `hammerpdf-cli scan` CLI flags and automation tool schema registration (`doc_scan`).
- Exact REA Ghidra function addresses and evidence ledger saved under `docs/rea/hippocraft-thai-ocr-notes.md` during the targeted REA milestone.

---

## 8. Verification & Acceptance Criteria

1. **Workspace hygiene & build:** `cargo build --release` (x64) and `cargo build --release --target i686-pc-windows-msvc -p hammerpdf-twain32` succeed with zero warnings and pass workspace `#![deny(clippy::unwrap_used, ...)]` lints.
2. **Automated tests (no physical hardware required):**
   - `crates/scan`: unit tests for `MockBackend`, IPC JSON protocol parser/serializer for `hammerpdf-twain32`, eSCL XML capabilities/job parser, and multi-page PDF dimension calculation (300 DPI A4 → `595 × 842 pt`).
   - `crates/ocr`: unit tests for `PaddleThaiRecognizer` preprocessing, CTC decoding with `paddle-thai-dict.txt`, Thai combining-character placement, and searchable PDF text-layer extraction round-trip on a Thai sample image.
   - `crates/engine` / `crates/ui-egui`: command registration test verifying `create.scan` is present in `command_list` and opens/appends scanned pages cleanly.
3. **Real hardware acceptance (with user's Canon G2010 USB / Canon G3010 Wi-Fi powered on):**
   - Device appears in HammerPDF Scan dialog.
   - Multi-page Flatbed scan (2+ pages), rotate/reorder in staging tray, create new PDF with Auto Thai OCR enabled → opens in HammerPDF with searchable, copyable Thai text and intact page aspect ratio.
   - Append scan to an existing open PDF preserves prior pages and supports Undo (`Ctrl+Z`).
4. **Open-source compliance check:** No `HippoCraft` proprietary assets remain; `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`, and `ATTRIBUTION.toml` are complete and accurate.
