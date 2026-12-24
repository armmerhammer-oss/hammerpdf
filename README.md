<p align="center">
  <img src="docs/brand/hammerpdf-mark.svg" width="96" height="96" alt="HammerPDF mark">
</p>

<h1 align="center">HammerPDF</h1>

<p align="center">
  <b>โปรแกรมจัดการและสแกน PDF โอเพนซอร์สสำหรับภาษาไทยบน Windows · Open-source offline Thai PDF workbench &amp; scanner suite in pure Rust</b><br>
  สร้างโดย <code>armmerhammer-oss</code> · พัฒนาต่อยอดแบบโอเพนซอร์สจาก <a href="https://github.com/storytold/pdfcraft"><code>storytold/pdfcraft</code></a> (v0.23.2)<br>
  Dual-licensed: <b>MIT OR Apache-2.0</b>
</p>

<p align="center">
  <a href="#ภาษาไทย">ภาษาไทย</a> ·
  <a href="#english">English</a> ·
  <a href="#building-from-source-windows-x64">Build &amp; Package</a> ·
  <a href="#license-and-credits">License &amp; Credits</a>
</p>

<p align="center">
  <a href="docs/MICROSOFT-STORE-SETUP.md">Microsoft Store MSIX Guide</a> ·
  <a href="SIGNING_POLICY.md">Signing Policy</a> ·
  <a href="PRIVACY.md">Privacy Policy</a>
</p>

---

## ภาษาไทย

**HammerPDF** เป็นโปรแกรมอ่าน แก้ไข จัดเรียงหน้า กรอกฟอร์ม เซ็นเอกสาร ปกปิดข้อมูล และสแกนเอกสารเป็น PDF ที่ทำงาน **ออฟไลน์ 100%** บน Windows x64 (`HammerPDF.exe`, `hammerpdf-cli.exe`, `hammerpdf-twain32.exe`) เขียนด้วยภาษา Rust โดยไม่ต้องติดตั้ง Python, .NET, Java หรือ Tesseract แยกต่างหาก

### ความสามารถหลัก

- **สแกนจากเครื่องสแกนเนอร์เป็น PDF ในตัว** (`ไฟล์ ▸ สร้าง PDF จากเครื่องสแกน…` / ปุ่มสแกนบนแถบเครื่องมือ / Command Palette `create.scan`):
  - **WIA 2.0 (`crates/scan-wia`):** ติดต่อเครื่องสแกน Windows WIA 2.0 COM (`IWiaDevMgr2`) โดยตรงในโปรเซส
  - **TWAIN 32-bit Bridge (`tools/hammerpdf-twain32`):** สะพานประมวลผล 32-bit แยกโปรเซส (`hammerpdf-twain32.exe`, เป้าหมาย `i686-pc-windows-msvc`) สำหรับไดรเวอร์ TWAIN `.ds` แบบ 32-bit บน Windows เช่น **Canon G2010 (USB — `CNC183AD.ds`)** และ **Canon G3010 (Wi-Fi/Network — `CNC183AD_Network.ds`)** พร้อมตัวเลือกเปิดหน้าต่างไดรเวอร์ของเครื่องสแกนเอง
  - **Network eSCL / AirScan (`crates/scan/src/escl.rs`):** ค้นหาและสแกนผ่านเครือข่าย Wi-Fi/LAN ด้วยโปรโตคอล eSCL (HTTP/HTTPS) พร้อมช่องระบุ IP โดยตรง
  - **WSD และช่องสแกนของ Epson (`crates/scan/src/wsd.rs`, `epson.rs`):** ค้นหาเครื่องสแกนบน LAN ด้วย WS-Discovery; เครื่อง Epson แบบวางบนกระจกจะรับภาพผ่านบริการสแกนของ Epson เอง (TCP `1865`) ซึ่งเร็วกว่า และกลับไปใช้ WSD เองเมื่อใช้ช่องนั้นไม่ได้
  - **ถาดพักหน้าสแกนแบบ Acrobat (Staging Tray):** สแกนต่อเนื่องหลายหน้าจาก Flatbed หรือป้อนกระดาษอัตโนมัติ (ADF / Duplex), เลือก DPI (`75`–`600`), โหมดสี (`Color` / `Grayscale` / `B&W`), ขนาดกระดาษ (`A4` / `Letter` / `Legal` / `Auto`), หมุนภาพ 90°, จัดลำดับ/ลบหน้า, ปรับภาพเอียงอัตโนมัติ (**Auto Deskew**), และเลือก **สร้าง PDF ใหม่** หรือ **ต่อท้ายไฟล์ที่เปิดอยู่** (ย้อนกลับด้วย `Ctrl+Z` ได้ในขั้นตอนเดียว)
- **OCR ภาษาไทยและไทย+อังกฤษแบบออฟไลน์ (`crates/ocr`):**
  - รันโมเดล **PaddleOCR ONNX** (`PP-OCRv3` detection + `th_PP-OCRv5` Thai recognition + พจนานุกรม 524 สัญลักษณ์) ผ่านเอนจิน **`rten`** แบบ Rust แท้ (ไม่ต้องใช้ `onnxruntime.dll` หรือไลบรารีภายนอก)
  - สร้างชั้นข้อความที่ค้นหาและคัดลอกภาษาไทย-อังกฤษใน PDF ได้ทันที และรองรับการวางโมเดล `ocrs` สำหรับภาษาอังกฤษล้วนในโฟลเดอร์ `models/` เดียวกัน
- **รองรับภาษาไทยครบชุดและฟอนต์เสรี SIL OFL 1.1 (`fonts/`):**
  - ตรวจจับภาษา Windows เพื่อแสดงเมนูภาษาไทยอัตโนมัติ (เปลี่ยนภาษาได้ใน Preferences) พร้อมการตัดคำภาษาไทยด้วย ICU4X (`icu_segmenter_data`)
  - ฝังฟอนต์ไทยเสรี **Noto Sans Thai**, **Sarabun** และ **IBM Plex Sans Thai** (`CRAFT_FONTS_DIR=fonts`) สำหรับส่วนติดต่อผู้ใช้ การแก้ไขข้อความ กรอกฟอร์ม และเซ็นเอกสาร
- **การบันทึกที่ปลอดภัยและเครื่องมือบรรทัดคำสั่ง (`hammerpdf-cli.exe`):**
  - บันทึกแบบ Incremental (คงไบต์เดิมไว้) และ Atomic write พร้อมประวัติ Undo/Redo
  - สั่งงานผ่าน CLI และ JSON Automation (`hammerpdf-cli scan --list`, `hammerpdf-cli run doc_scan`, `hammerpdf-cli mcp`)

### การใช้งานแบบพกพา (`dist\HammerPDF-win-x64\`)

แตกโฟลเดอร์ `HammerPDF-win-x64` แล้วเปิด `HammerPDF.exe` ได้ทันที (มีไฟล์ `portable.txt` เพื่อเก็บการตั้งค่า บันทึก และไฟล์กู้คืนไว้ในโฟลเดอร์ `PdfCraftData\` ข้างโปรแกรมโดยไม่เขียนทับ `%APPDATA%`) และ `hammerpdf-cli.exe` จะค้นหา `hammerpdf-twain32.exe`, `models\`, และ `fonts\` ในโฟลเดอร์เดียวกันโดยอัตโนมัติ

---

## English

**HammerPDF** is an open-source, offline-first PDF reader, editor, forms/signature workbench, and document scanner suite for Windows x64, built in pure Rust by `armmerhammer-oss` and forked from [`storytold/pdfcraft`](https://github.com/storytold/pdfcraft) (`v0.23.2`).

### Key Features

- **Integrated Scan-to-PDF (`File ▸ Create PDF from Scanner…`, toolbar Scan button, command ID `create.scan`):**
  - **WIA 2.0 (`crates/scan-wia`):** Native in-process Windows COM (`IWiaDevMgr2`) discovery and acquisition.
  - **32-bit TWAIN Bridge (`tools/hammerpdf-twain32` -> `hammerpdf-twain32.exe`):** Isolated 32-bit (`i686-pc-windows-msvc`) helper process communicating over JSON-lines stdio so 64-bit `HammerPDF.exe` / `hammerpdf-cli.exe` can drive legacy 32-bit TWAIN `.ds` drivers such as **Canon G2010 USB (`CNC183AD.ds`)** and **Canon G3010 Network (`CNC183AD_Network.ds`)**, with an optional native vendor-dialog toggle (`show_vendor_ui`).
  - **eSCL / AirScan (`crates/scan/src/escl.rs`):** Network scanner discovery and HTTP/HTTPS `ScanJobs` with manual IP/host probing and per-source capability negotiation.
  - **WSD and Epson scan service (`crates/scan/src/wsd.rs`, `epson.rs`):** LAN scanner discovery through WS-Discovery. Epson flatbeds send pages over their own scan service (TCP `1865`), which is faster, and fall back to WSD when it is unavailable.
  - **Non-blocking Acrobat-style Workflow:** Multi-page Flatbed loop and ADF/Duplex capture, DPI (`75`–`600`), Color / Grayscale / B&W, Paper size (`A4` / `Letter` / `Legal` / `Auto`) with exact PDF point geometry, thumbnail staging tray (preview, rotate 90° CW/CCW, reorder, delete), Auto Deskew, **Create New PDF** or **Append to Active PDF** (single undoable transaction), and live Cancel without blocking the UI thread.
- **Offline Thai + English OCR (`crates/ocr`):**
  - Runs Apache-2.0 PaddleOCR ONNX weights (`paddle-text-detection.onnx`, `paddle-thai-recognition.onnx`, `paddle-thai-dict.txt`) natively on pure-Rust **`rten`** with zero external Python, .NET, Java, Tesseract, or `onnxruntime.dll` dependencies.
  - Supports Thai (`th`), mixed Thai + English (`th+en`), and English (`en` via `ocrs` models when present in `models/`).
- **Thai Typography & SIL OFL 1.1 Font Stack (`fonts/`):**
  - Embeds **Noto Sans Thai**, **Sarabun**, and **IBM Plex Sans Thai** (`Regular` & `Bold`) via `CRAFT_FONTS_DIR=fonts`, paired with ICU4X Southeast Asian word segmentation (`icu_segmenter_data`) and locale-aware Thai UI selection.
- **CLI & Agent Automation (`hammerpdf-cli.exe`):**
  - Headless scanning, PDF inspection/rendering/editing, JSON automation (`hammerpdf-cli run`), and opt-in stdio MCP server (`hammerpdf-cli mcp --root <DIR>`):
    ```powershell
    .\dist\HammerPDF-win-x64\hammerpdf-cli.exe --version
    .\dist\HammerPDF-win-x64\hammerpdf-cli.exe scan --list
    .\dist\HammerPDF-win-x64\hammerpdf-cli.exe scan --device "Canon G2010" --dpi 300 --deskew --ocr th+en --out scanned.pdf
    .\dist\HammerPDF-win-x64\hammerpdf-cli.exe run command_list
    ```

---

## Building from Source (Windows x64)

### Prerequisites

- **Rust 1.95+** (`edition = "2024"`) with targets:
  - `x86_64-pc-windows-msvc`
  - `i686-pc-windows-msvc` (`rustup target add i686-pc-windows-msvc`)
- **Visual Studio 2022 Build Tools / C++ desktop workload** (both x64 and x86 MSVC toolsets + Windows SDK)
- *(Optional)* Sibling [`storytold/craft-i18n`](https://github.com/storytold/craft-i18n) checkout at `..\craft-i18n` (pinned in `craft-i18n.rev`) for localized UI menus/dialogs.

### Fetch Thai OCR Models & Build Portable Bundle

1. Fetch and SHA-256-verify the Apache-2.0 Thai OCR models into `models/` (and optionally the CC-BY-SA-4.0 English `ocrs` models into `assets/models/`):
   ```powershell
   cargo xtask models-thai
   # Optional: also fetch standalone English ocrs models
   # cargo xtask models
   ```
2. Build release binaries (`HammerPDF.exe`, `hammerpdf-cli.exe`, `hammerpdf-twain32.exe`) and assemble `dist\HammerPDF-win-x64\`:
   ```powershell
   $env:CRAFT_I18N_DIR = "..\craft-i18n"
   $env:CRAFT_FONTS_DIR = "fonts"
   cargo xtask package-win
   ```

### Portable Bundle Layout (`dist\HammerPDF-win-x64\`)

- `HammerPDF.exe` — Windows x64 GUI application (static CRT `+crt-static`)
- `hammerpdf-cli.exe` — Windows x64 CLI, automation runner, and opt-in MCP server
- `hammerpdf-twain32.exe` — 32-bit Windows TWAIN bridge helper (discovered automatically beside the x64 executables)
- `models\` — Apache-2.0 Thai OCR ONNX models, `paddle-thai-dict.txt`, `ATTRIBUTION.txt`, and `*.LICENCE.txt` (plus English `ocrs` models if `assets\models\` was populated)
- `fonts\` — SIL OFL 1.1 Thai fonts (`Noto Sans Thai`, `Sarabun`, `IBM Plex Sans Thai`), `manifest.txt`, and `OFL-*.txt`
- `LICENSE-MIT`, `LICENSE-APACHE`, `LICENSE-document.txt`, `NOTICE`, `ATTRIBUTION.toml`, `ATTRIBUTION.md`, `portable.txt`, `README.md`

### Running Verification Checks

```powershell
# Formatting & repository gates
cargo fmt --all -- --check
cargo xtask assets
cargo xtask license-check
cargo xtask layers
cargo xtask netcheck
cargo xtask parity

# Clippy on HammerPDF crates & 32-bit TWAIN helper
cargo clippy --no-deps -p pdfcraft-fonts -p pdfcraft-ocr -p pdfcraft-scan -p pdfcraft-scan-wia -p pdfcraft-engine -p pdfcraft-automation -p pdfcraft-ui-egui -p pdfcraft -p pdfcraft-cli -p xtask --all-targets -- -D warnings
cargo clippy --manifest-path tools/hammerpdf-twain32/Cargo.toml --target i686-pc-windows-msvc --all-targets -- -D warnings

# Tests for OCR & engine (without CRAFT_FONTS_DIR so upstream CJK tests skip cleanly while Thai tests load fonts/Sarabun-Regular.ttf)
Remove-Item Env:CRAFT_FONTS_DIR -ErrorAction SilentlyContinue
$env:HAMMERPDF_TWAIN32_PATH = "tools\hammerpdf-twain32\target\i686-pc-windows-msvc\debug\hammerpdf-twain32.exe"
cargo test -p pdfcraft-ocr -p pdfcraft-scan -p pdfcraft-scan-wia -p pdfcraft-engine -p pdfcraft-automation

# Tests with Thai fonts & i18n catalogs
$env:CRAFT_I18N_DIR = "..\craft-i18n"
$env:CRAFT_FONTS_DIR = "fonts"
cargo test -p pdfcraft-fonts -p pdfcraft-ui-egui -p pdfcraft -p pdfcraft-cli -p xtask
cargo test --manifest-path tools/hammerpdf-twain32/Cargo.toml --target i686-pc-windows-msvc
```

---

## License and Credits

- **HammerPDF** is dual-licensed under the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE), at your option. Copyright (c) 2026 `armmerhammer-oss`.
- **Upstream Base:** Based on [`storytold/pdfcraft`](https://github.com/storytold/pdfcraft) (`v0.23.2`), Copyright (c) 2026 ArtCraft Team and the PdfCraft contributors (`MIT OR Apache-2.0`). All ArtCraft trademark brand marks are excluded from HammerPDF's branding per [`docs/brand/LICENSE-brand.txt`](docs/brand/LICENSE-brand.txt).
- **Thai OCR Models (`models/`):** `paddle-text-detection.onnx` (`PP-OCRv3`), `paddle-thai-recognition.onnx` (`th_PP-OCRv5`), and `paddle-thai-dict.txt` from [`monkt/paddleocr-onnx`](https://huggingface.co/monkt/paddleocr-onnx), derived from PaddleOCR (PaddlePaddle Authors), licensed under **Apache-2.0** (`models/ATTRIBUTION.txt`, `models/*.LICENCE.txt`).
- **Thai Fonts (`fonts/`):** `Noto Sans Thai` (The Noto Project Authors), `Sarabun` (The Sarabun Project Authors / Cadson Demak), and `IBM Plex Sans Thai` (IBM Corp., Reserved Font Name "Plex"), licensed under **SIL OFL 1.1** (`fonts/OFL-*.txt`).
- Full third-party notices and per-asset SHA-256 provenance are maintained in [`NOTICE`](NOTICE), [`ATTRIBUTION.toml`](ATTRIBUTION.toml), and [`ATTRIBUTION.md`](ATTRIBUTION.md).
