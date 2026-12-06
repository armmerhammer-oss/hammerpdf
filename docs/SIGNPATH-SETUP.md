# SignPath Foundation Code Signing Setup Guide (Thai + English)

คู่มือการตั้งค่าการเซ็นโค้ดดิจิทัล (Authenticode Code Signing) ฟรีสำหรับซอฟต์แวร์โอเพนซอร์สผ่าน **SignPath Foundation** สำหรับโปรเจกต์ **HammerPDF** (`armmerhammer-oss/hammerpdf`)

---

## ภาษาไทย: ขั้นตอนตั้งแต่สร้าง Repo จนเซ็นไฟล์ผ่าน GitHub Actions

### ขั้นตอนที่ 1: เตรียม Repository สาธารณะ (`armmerhammer-oss/hammerpdf`)
1. สร้าง Public Repository บน GitHub ชื่อ `armmerhammer-oss/hammerpdf`
2. ตรวจสอบว่าไฟล์สำคัญต่อไปนี้อยู่ใน branch `main`:
   - `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`, `ATTRIBUTION.toml`, `ATTRIBUTION.md`
   - `PRIVACY.md` (ระบุชัดเจนว่าไม่มี telemetry / ไม่มี tracking)
   - `SIGNING_POLICY.md` (ระบุวัตถุประสงค์, กฎการ build จาก GitHub Actions เท่านั้น, รายชื่อผู้ดูแล และไฟล์ที่เซ็น)
   - `packaging/windows/hammerpdf.wxs`, `hammerpdf-installer-ui.wxs`, `hammerpdf-package.ps1`, `hammerpdf-sign.ps1`
   - `.github/workflows/hammerpdf-release.yml`
3. ตั้งค่า Repository Variables (Optional — สำหรับ Sponsor Banner ถ้าใช้งาน):
   - `HAMMERPDF_SPONSOR_URL` (เช่น `https://.../sponsor.json`)
   - `HAMMERPDF_SPONSOR_PUBKEY` (Ed25519 public key 32-byte hex)

### ขั้นตอนที่ 2: ออก GitHub Release เวอร์ชันแรกแบบยังไม่ได้เซ็น (`v1.0.0`)
> **สำคัญ:** SignPath Foundation กำหนดให้โปรเจกต์โอเพนซอร์สต้องมีโค้ดสาธารณะและมี Release จริงอย่างน้อย 1 รุ่นเพื่อให้ทีมตรวจสอบก่อนอนุมัติใบรับรอง

1. ยังไม่ต้องใส่ `SIGNPATH_API_TOKEN` ใน GitHub Secrets
2. สร้างและ push tag แรก:
   ```powershell
   git tag v1.0.0
   git push origin v1.0.0
   ```
3. Workflow `.github/workflows/hammerpdf-release.yml` จะทำงานอัตโนมัติ:
   - คอมไพล์ `HammerPDF.exe`, `hammerpdf-cli.exe`, `hammerpdf-twain32.exe`
   - ดึงโมเดล OCR ภาษาไทย (`cargo xtask models-thai`) และแพ็ก `fonts/`
   - สร้าง `HammerPDF-*-windows-x64.msi` และ `HammerPDF-*-windows-x64-portable.zip`
   - ข้ามขั้นตอน SignPath อย่างปลอดภัย (แสดง Notice ชัดเจน) และเผยแพร่ GitHub Release `v1.0.0` แบบ Unsigned

### ขั้นตอนที่ 3: สมัครขอใช้งาน SignPath Foundation
1. เข้าไปที่เว็บไซต์ [https://about.signpath.io/product/open-source](https://about.signpath.io/product/open-source) หรือ [https://signpath.org](https://signpath.org)
2. สมัครและกรอกแบบฟอร์มสำหรับ **Free Open-Source Code Signing**:
   - **Repository URL:** `https://github.com/armmerhammer-oss/hammerpdf`
   - **Privacy Policy URL:** `https://github.com/armmerhammer-oss/hammerpdf/blob/main/PRIVACY.md`
   - **Signing Policy URL:** `https://github.com/armmerhammer-oss/hammerpdf/blob/main/SIGNING_POLICY.md`
   - **Latest Public Release URL:** `https://github.com/armmerhammer-oss/hammerpdf/releases/tag/v1.0.0`
3. รอทีมงาน SignPath Foundation ตรวจสอบและอนุมัติบัญชี Organization

### ขั้นตอนที่ 4: ตั้งค่าใน SignPath Dashboard
เมื่อได้รับอนุมัติแล้ว ให้ตั้งค่าใน SignPath ดังนี้:
1. **GitHub Connector:** เชื่อมต่อ SignPath App เข้ากับ `armmerhammer-oss/hammerpdf`
2. **Project:** สร้าง Project ชื่อ `hammerpdf`
3. **Artifact Configuration:** กำหนดให้รับไฟล์ `HammerPDF.exe`, `hammerpdf-cli.exe`, `hammerpdf-twain32.exe`, และ `HammerPDF-*.msi`
4. **Signing Policy:** สร้าง Policy ชื่อ `release-signing` ผูกกับ Origin (`hammerpdf-release.yml` บน `refs/tags/v*`) และกำหนด Approver เป็น `armmerhammer-oss`
5. **API Token:** สร้าง CI User / API Token สำหรับยื่นคำขอเซ็นจาก GitHub Actions

### ขั้นตอนที่ 5: เพิ่ม Secrets ใน GitHub Repository
ไปที่ `GitHub Repo ▸ Settings ▸ Secrets and variables ▸ Actions ▸ New repository secret` แล้วเพิ่ม:
- `SIGNPATH_ORGANIZATION_ID` — Organization ID (GUID) จาก SignPath
- `SIGNPATH_PROJECT_SLUG` — `hammerpdf` (หรือ slug ที่ตั้งไว้)
- `SIGNPATH_API_TOKEN` — API Token ของ CI submitter จาก SignPath
- *(Optional Repository Variable)* `SIGNPATH_SIGNING_POLICY_SLUG` — ค่าเริ่มต้นคือ `release-signing`

### ขั้นตอนที่ 6: ออก Release เวอร์ชันที่เซ็นแล้ว และตรวจสอบ SmartScreen
1. Push tag ใหม่ (เช่น `v1.0.1`):
   ```powershell
   git tag v1.0.1
   git push origin v1.0.1
   ```
2. หาก Signing Policy ตั้งค่าให้รออนุมัติ (Manual Approval) ให้เข้าไปกด **Approve** ใน SignPath Dashboard แล้ว Workflow จะดาวน์โหลดไฟล์ที่เซ็นแล้วมาแพ็ก `portable.zip`, คำนวณ `SHA256SUMS.txt`, และปล่อย GitHub Release ให้อัตโนมัติ
3. ดาวน์โหลดไฟล์มาทดสอบบน Windows:
   ```powershell
   Get-AuthenticodeSignature .\HammerPDF.exe, .\hammerpdf-cli.exe, .\hammerpdf-twain32.exe, .\HammerPDF-1.0.1-windows-x64.msi | Format-Table Path, Status, SignerCertificate
   ```
   ตรวจสอบว่า `Status` เป็น `Valid` และชื่อ Publisher แสดงเป็น **SignPath Foundation** / **HammerPDF** อย่างถูกต้อง

---

## English: Step-by-Step Checklist

### 1. Prepare `armmerhammer-oss/hammerpdf` Repository
- Ensure `main` contains:
  - `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`, `ATTRIBUTION.toml`, `ATTRIBUTION.md`
  - [`PRIVACY.md`](../PRIVACY.md)
  - [`SIGNING_POLICY.md`](../SIGNING_POLICY.md)
  - `packaging/windows/hammerpdf.wxs`, `hammerpdf-installer-ui.wxs`, `hammerpdf-package.ps1`, `hammerpdf-sign.ps1`
  - `.github/workflows/hammerpdf-release.yml`
- *(Optional)* Set GitHub Actions repository variables `HAMMERPDF_SPONSOR_URL` and `HAMMERPDF_SPONSOR_PUBKEY` if building with a signed sponsor manifest.

### 2. Publish Initial Unsigned Release (`v1.0.0`)
SignPath Foundation requires a working public repository and at least one published release to evaluate eligibility.
1. Leave `SIGNPATH_API_TOKEN` unset in GitHub Secrets.
2. Push tag `v1.0.0` (or trigger `workflow_dispatch` with `publish_release: true`).
3. Confirm `.github/workflows/hammerpdf-release.yml` skips signing cleanly with a notice and publishes unsigned `HammerPDF-1.0.0-windows-x64.msi`, `HammerPDF-1.0.0-windows-x64-portable.zip`, and `SHA256SUMS.txt`.

### 3. Apply at SignPath Foundation
1. Submit an application at [https://about.signpath.io/product/open-source](https://about.signpath.io/product/open-source) / [https://signpath.org](https://signpath.org).
2. Provide links to:
   - Repository: `https://github.com/armmerhammer-oss/hammerpdf`
   - Privacy Policy: `https://github.com/armmerhammer-oss/hammerpdf/blob/main/PRIVACY.md`
   - Signing Policy: `https://github.com/armmerhammer-oss/hammerpdf/blob/main/SIGNING_POLICY.md`
   - Initial Release: `https://github.com/armmerhammer-oss/hammerpdf/releases/tag/v1.0.0`

### 4. Configure GitHub Secrets
Once approved and configured in SignPath (Project `hammerpdf`, Policy `release-signing`, GitHub Connector enabled), add these secrets in **Settings ▸ Secrets and variables ▸ Actions**:
- `SIGNPATH_ORGANIZATION_ID`
- `SIGNPATH_PROJECT_SLUG`
- `SIGNPATH_API_TOKEN`
- *(Optional Variable)* `SIGNPATH_SIGNING_POLICY_SLUG` (defaults to `release-signing`)

### 5. Cut Signed Release & Verify Windows SmartScreen Reputation
1. Push a new version tag (e.g. `git tag v1.0.1; git push origin v1.0.1`).
2. Approve the signing request in SignPath if approval is enabled.
3. Download the released `.msi` and `.zip` on a clean Windows 10/11 machine and verify:
   - PowerShell: `Get-AuthenticodeSignature HammerPDF.exe, hammerpdf-cli.exe, hammerpdf-twain32.exe, HammerPDF-*.msi` reports `Status : Valid`.
   - Windows Explorer Properties ▸ **Digital Signatures** shows the SignPath Foundation certificate and SHA-256 timestamp.
   - Windows Defender SmartScreen displays the verified publisher instead of "Unknown publisher". Note that Microsoft SmartScreen reputation builds automatically as signed downloads/installs accumulate across releases (using the same SignPath certificate preserves reputation across future updates).
