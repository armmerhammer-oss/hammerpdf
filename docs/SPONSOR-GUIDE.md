# HammerPDF Remote Sponsor Banner Guide (ไทย / English)

คู่มือการตั้งค่า ลงนามดิจิทัลด้วย Ed25519 และเผยแพร่แบนเนอร์ผู้สนับสนุนแบบโปร่งใส (SignPath-compliant) สำหรับ **HammerPDF**  
Guide to generating keys, signing, building, and publishing transparent, Ed25519-verified remote sponsor notices for **HammerPDF**.

---

## ภาษาไทย

### 1. หลักการออกแบบและความปลอดภัย (SignPath Foundation Compliance)

แบนเนอร์ผู้สนับสนุนด้านล่างหน้าต่างถูกออกแบบให้โปร่งใสและเคารพความเป็นส่วนตัวของผู้ใช้ 100%:

- **ไม่มีการติดตาม (Zero Tracking / Telemetry):** ไม่ส่งคุกกี้ ไม่เก็บ User/Machine ID และไม่มี SDK โฆษณาจากบุคคลที่สาม (ใช้ `ureq` ยิง `GET` แบบไม่มีสถานะพร้อม `User-Agent: HammerPDF` และ Timeout 5 วินาทีใน Background Thread)
- **ตรวจสอบลายเซ็น Ed25519 ทุกครั้ง:** ทั้งไฟล์ที่โหลดจากเครือข่ายและแคชบนดิสก์ (`sponsor-cache.json`) จะถูกตรวจสอบลายเซ็น `Ed25519` (`verify_strict`), เวอร์ชันสคีมา (`version: 1`), วันหมดอายุ (`expires_at` แบบ RFC 3339), ขนาดไฟล์ไม่เกิน `64 KiB`, และ URL ต้องขึ้นต้นด้วย `https://` เท่านั้น (ความยาวไม่เกิน `512` ไบต์)
- **ล็อก URL และ Public Key ตอนคอมไพล์:** ใช้ `option_env!("HAMMERPDF_SPONSOR_URL")` และ `option_env!("HAMMERPDF_SPONSOR_PUBKEY")` เพื่อป้องกันไม่ให้โปรแกรมหรือผู้ใช้แก้ไขเป้าหมายตอนรัน (หากไม่ได้ตั้งค่าตอน Build จะใช้ข้อความ Open Source ในตัวโดยไม่ต่อเน็ต)
- **โหมดอ่านเต็มจอ:** ซ่อนอัตโนมัติเมื่อเข้าโหมด Full Screen, Presentation (`F11`) หรือ Read Mode

### 2. ขั้นตอนที่ 1 — สร้างคู่กุญแจ Ed25519 (`keygen`)

เก็บไฟล์ `sponsor-private.hex` ไว้ในที่ปลอดภัย (เช่น Password Manager หรือเครื่องผู้ดูแลโครงการ) **ห้าม commit ลง Git เด็ดขาด**

```powershell
cargo run --manifest-path tools/sign-sponsor/Cargo.toml -- keygen --out-dir .\secrets\sponsor-keys
```

ผลลัพธ์จะได้:
- `secrets\sponsor-keys\sponsor-private.hex` — กุญแจส่วนตัว 32 ไบต์ (64 hex chars) สำหรับลงนามไฟล์
- `secrets\sponsor-keys\sponsor-public.hex` — กุญแจสาธารณะ 32 ไบต์ (64 hex chars) สำหรับฝังใน Binary

### 3. ขั้นตอนที่ 2 — ฝัง URL และ Public Key ตอน Build / Release CI

ตั้งตัวแปรสภาพแวดล้อมตอนคอมไพล์:

```powershell
$env:HAMMERPDF_SPONSOR_URL = "https://hammerpdf.example.org/sponsor.json"
$env:HAMMERPDF_SPONSOR_PUBKEY = (Get-Content .\secrets\sponsor-keys\sponsor-public.hex -Raw).Trim()
$env:CRAFT_I18N_DIR = "..\craft-i18n"
$env:CRAFT_FONTS_DIR = "fonts"
cargo build --release -p pdfcraft
```

สำหรับ **GitHub Actions**: เก็บ `HAMMERPDF_SPONSOR_URL` และ `HAMMERPDF_SPONSOR_PUBKEY` เป็น Repository Variables (ไม่ต้องเก็บ Private Key ใน Repo CI ก็ได้ — เซ็นไฟล์บนเครื่องผู้ดูแลแล้วอัปโหลดเฉพาะไฟล์ที่เซ็นแล้วขึ้นเว็บ)

### 4. ขั้นตอนที่ 3 — แก้ไขและลงนามไฟล์ `sponsor.json`

คัดลอก [`docs/sponsor-example.json`](sponsor-example.json) มาแก้ไขข้อความ ลิงก์ `https://...` และ `expires_at` (RFC 3339 UTC หรือเว้น/ลบฟิลด์หากไม่หมดอายุ) จากนั้นสั่งลงนามพร้อมตรวจสอบ:

```powershell
cargo run --manifest-path tools/sign-sponsor/Cargo.toml -- sign `
  --key .\secrets\sponsor-keys\sponsor-private.hex `
  --in .\sponsor-draft.json `
  --out .\sponsor.json `
  --verify
```

ตรวจสอบซ้ำด้วย Public Key อย่างเดียว:

```powershell
cargo run --manifest-path tools/sign-sponsor/Cargo.toml -- verify `
  --pubkey .\secrets\sponsor-keys\sponsor-public.hex `
  --in .\sponsor.json
```

### 5. ขั้นตอนที่ 4 — เผยแพร่ขึ้น GitHub Pages หรือ Cloudflare R2

- **GitHub Pages:** วาง `sponsor.json` ไว้ใน Branch/Folder ที่เสิร์ฟผ่าน HTTPS (`https://<user>.github.io/<repo>/sponsor.json`)
- **Cloudflare R2:** อัปโหลด `sponsor.json` โดยตั้ง `Content-Type: application/json; charset=utf-8` และ `Cache-Control: public, max-age=300` ผ่าน Custom Domain ที่เปิด HTTPS
- ไฟล์ที่อัปโหลดต้องไม่เกิน **64 KiB** และเมื่ออัปเดตบนเซิร์ฟเวอร์ แอป HammerPDF ที่ผู้ใช้เปิดใหม่จะดึงอัปเดตให้อัตโนมัติโดยไม่ต้องออก Release ใหม่

---

## English

### 1. Design & SignPath Foundation Compliance

The HammerPDF sponsor bar is designed to be transparent, verifiable, and privacy-preserving:

- **Zero Tracking / Telemetry:** No cookies, no user or machine IDs, and no third-party ad SDKs. Remote refresh runs once in a background thread via `ureq` with `https_only(true)`, `User-Agent: HammerPDF`, and a 5-second timeout.
- **Strict Ed25519 Verification:** Both remote responses and the on-disk cache (`sponsor-cache.json`) are re-verified on load using Ed25519 (`verify_strict`), schema `version == 1`, RFC 3339 `expires_at` expiration check, `64 KiB` max size cap, and strict `https://` CTA URL validation (max `512` bytes, no control/whitespace/bidi characters or userinfo).
- **Compile-Time Pinning:** `option_env!("HAMMERPDF_SPONSOR_URL")` and `option_env!("HAMMERPDF_SPONSOR_PUBKEY")` are baked in at build time so end-user runtime environments cannot spoof or bypass the feed. When unset, offline, expired, or invalid, HammerPDF displays its built-in MIT/Apache-2.0 open-source notice.
- **Auto-Hide in Presentation Modes:** Automatically hidden in Full Screen (`Ctrl+L`/`⌘L`), Presentation (`F11`), Read Mode, OCR Verify, and documents hiding window UI.

### 2. Step 1 — Generate an Ed25519 Keypair

Keep `sponsor-private.hex` outside version control in a secure vault:

```powershell
cargo run --manifest-path tools/sign-sponsor/Cargo.toml -- keygen --out-dir .\secrets\sponsor-keys
```

This creates:
- `sponsor-private.hex` — 32-byte Ed25519 seed (64 hex chars). **Never commit this file.**
- `sponsor-public.hex` — 32-byte Ed25519 verifying key (64 hex chars) for `HAMMERPDF_SPONSOR_PUBKEY`.

### 3. Step 2 — Configure Compile-Time Env Vars in Build / CI

```powershell
$env:HAMMERPDF_SPONSOR_URL = "https://hammerpdf.example.org/sponsor.json"
$env:HAMMERPDF_SPONSOR_PUBKEY = (Get-Content .\secrets\sponsor-keys\sponsor-public.hex -Raw).Trim()
$env:CRAFT_I18N_DIR = "..\craft-i18n"
$env:CRAFT_FONTS_DIR = "fonts"
cargo build --release -p pdfcraft
```

In GitHub Actions, set `HAMMERPDF_SPONSOR_URL` and `HAMMERPDF_SPONSOR_PUBKEY` as workflow/repository variables; keep the private signing key offline and sign `sponsor.json` locally before publishing.

### 4. Step 3 — Edit & Sign `sponsor.json`

Start from [`docs/sponsor-example.json`](sponsor-example.json), update the text/URL/expiry, then sign and verify:

```powershell
cargo run --manifest-path tools/sign-sponsor/Cargo.toml -- sign `
  --key .\secrets\sponsor-keys\sponsor-private.hex `
  --in .\sponsor-draft.json `
  --out .\sponsor.json `
  --verify
```

### 5. Step 4 — Host on GitHub Pages or Cloudflare R2

- **GitHub Pages:** Serve `sponsor.json` over HTTPS at the exact URL configured in `HAMMERPDF_SPONSOR_URL`.
- **Cloudflare R2:** Upload `sponsor.json` with `Content-Type: application/json; charset=utf-8` and `Cache-Control: public, max-age=300` behind an HTTPS custom domain.
- Ensure the final JSON file stays under `64 KiB` and never redirects to `http://`.

### 6. Canonical Signing Payload (`HAMMERPDF_SPONSOR_V1`)

The Ed25519 signature is computed over the following deterministic byte sequence (independent of JSON formatting or key order):

1. Domain prefix: `"HAMMERPDF_SPONSOR_V1\0"` (21 bytes)
2. `version`: `u32` big-endian
3. Length-prefixed UTF-8 strings (`u32` big-endian byte length + UTF-8 bytes), in order:
   `id`, `title`, `subtitle`, `cta_label`, `url`, `badge`
4. `expires_at`: `0x00` if `None`, or `0x01` followed by length-prefixed UTF-8 RFC 3339 string if `Some(...)`
