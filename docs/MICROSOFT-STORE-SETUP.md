# Microsoft Store MSIX Setup & Submission Guide (HammerPDF)

คู่มือเผยแพร่ **HammerPDF** ขึ้น **Microsoft Store** แบบ **Win32 MSIX (`runFullTrust`)** เพื่อให้ Microsoft ลงนามดิจิทัลให้ฟรี (**ไม่มีค่าสมัครนักพัฒนาบุคคลธรรมดา \$0** และผู้ใช้ Windows จะไม่เจอคำเตือน SmartScreen)

---

## เหตุใดจึงใช้ Microsoft Store MSIX? (Why Microsoft Store MSIX?)

- **Free Individual Developer Registration:** ปัจจุบัน Microsoft ยกเว้นค่าลงทะเบียน \$19 สำหรับนักพัฒนาบุคคลธรรมดาที่ [storedeveloper.microsoft.com](https://storedeveloper.microsoft.com/) (ใช้บัญชี Microsoft ส่วนตัว + ยืนยันบัตรประชาชน/หนังสือเดินทางและเซลฟี่ รองรับประเทศไทย)
- **Free Microsoft Code Signing & Zero SmartScreen:** เมื่ออัปโหลดไฟล์ `HammerPDF-<version>-windows-x64.msix` และผ่านการรับรอง (Store Certification) Microsoft จะเซ็นแพ็กเกจด้วยใบรับรองของ Store ให้อัตโนมัติ พร้อมระบบอัปเดตอัตโนมัติผ่าน Microsoft Store
- **Full Win32 Hardware & Local File Access (`runFullTrust`):** HammerPDF ต้องการสิทธิ์ `runFullTrust` เพื่อเข้าถึงเครื่องสแกนเนอร์ (Windows WIA 2.0 COM, โปรเซสลูก 32-bit `hammerpdf-twain32.exe`, และ eSCL/AirScan ผ่าน LAN), อ่าน/เขียนไฟล์ PDF ที่ผู้ใช้เลือก, และรัน CLI (`hammerpdf-cli.exe`)
- **Writable App Storage:** สคริปต์ [`packaging/windows/hammerpdf-msix.ps1`](../packaging/windows/hammerpdf-msix.ps1) จะ **ไม่ใส่ `portable.txt`** เข้าไปใน `.msix` เพื่อไม่ให้โปรแกรมพยายามเขียนข้อมูลลงโฟลเดอร์ `WindowsApps` ที่อ่านอย่างเดียว (จะใช้ `%APPDATA%` / virtualized app data ของ Windows โดยอัตโนมัติ)

---

## ขั้นตอนการตั้งค่าและเผยแพร่ (Step-by-Step)

### 1. สมัครบัญชี Microsoft Store Individual Developer (ฟรี)
1. ไปที่ [https://storedeveloper.microsoft.com/](https://storedeveloper.microsoft.com/) และลงชื่อเข้าใช้ด้วยบัญชี Microsoft ส่วนตัว (เช่น Outlook / Hotmail)
2. เลือกประเภทบัญชี **Individual** (บุคคลธรรมดา) และยืนยันตัวตนด้วยเอกสารราชการ (บัตรประชาชนหรือหนังสือเดินทาง) + เซลฟี่ตามขั้นตอนใน **Microsoft Partner Center**

### 2. จองชื่อแอปและดึงค่า Product Identity (Reserve App Name & Get Identity)
1. ใน **Microsoft Partner Center** ▸ **Apps and games** ▸ กด **New product** ▸ **MSIX or PWA app**
2. จองชื่อแอป **`HammerPDF`** (หรือชื่อที่ว่างตามที่ Partner Center อนุมัติ)
3. เปิดหน้า **Product management** ▸ **Product Identity** และจดค่า 3 ช่องนี้ไว้:
   - **`Package/Identity/Name`** (เช่น `12345YourName.HammerPDF`)
   - **`Package/Identity/Publisher`** (เช่น `CN=XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX`)
   - **`Package/Properties/PublisherDisplayName`** (ชื่อผู้เผยแพร่ที่แสดงใน Store)

> [!IMPORTANT]
> ค่าเริ่มต้นใน [`AppxManifest.xml.template`](../packaging/windows/msix/AppxManifest.xml.template) คือ `armmerhammer-oss.HammerPDF` และ `CN=armmerhammer-oss` สำหรับการทดสอบแพ็กในเครื่อง/CI ก่อนส่ง Store เท่านั้น — เมื่อจะอัปโหลดขึ้น Store **ต้องใช้ค่าตรงตัวจากหน้า Product Identity** ใน Partner Center และเลขเวอร์ชัน 4 หลักที่ลงท้ายด้วย `.0` (เช่น `1.0.2.0` ซึ่งสคริปต์จัดรูปแบบให้อัตโนมัติ)

### 3. ตั้งค่า GitHub Repository Variables (Configure GitHub Actions)
ไปที่ GitHub Repository ▸ **Settings** ▸ **Secrets and variables** ▸ **Actions** ▸ แท็บ **Variables** ▸ กด **New repository variable** เพิ่ม 3 ตัวแปร:

| Variable Name | Value Source in Partner Center |
| :--- | :--- |
| `MSIX_IDENTITY_NAME` | `Package/Identity/Name` |
| `MSIX_PUBLISHER` | `Package/Identity/Publisher` |
| `MSIX_PUBLISHER_DISPLAY_NAME` | `Package/Properties/PublisherDisplayName` |

จากนั้นสั่งรัน Workflow **`HammerPDF Windows Release`** (`Actions` ▸ `Run workflow`) หรือ push tag ใหม่ (`v1.0.x`) แล้วดาวน์โหลดไฟล์ `HammerPDF-<version>-windows-x64.msix` จากหน้า GitHub Releases หรือ Workflow Artifacts

### 4. กรอก Submission & ยื่นขอ `runFullTrust` ใน Partner Center
1. **Packages:** อัปโหลด `HammerPDF-<version>-windows-x64.msix`
2. **Properties / Support:**
   - **Privacy policy URL:** `https://github.com/armmerhammer-oss/hammerpdf/blob/main/PRIVACY.md`
   - **Website / Support URL:** `https://github.com/armmerhammer-oss/hammerpdf`
   - **Category:** Productivity / Utilities & tools
3. **Age ratings:** กรอกแบบสอบถาม (แอปอ่าน/แก้ไข PDF ออฟไลน์ ไม่มีเนื้อหาจำกัดอายุ ไม่มีโฆษณาติดตามตัว)
4. **Submission options / Notes for certification (`runFullTrust` Justification):**
   คัดลอกข้อความภาษาอังกฤษด้านล่างนี้ใส่ในช่องอธิบายเหตุผลการขอสิทธิ์ `runFullTrust`:

   > HammerPDF is an offline-first desktop PDF viewer, editor, OCR, and physical document scanner suite built in Rust. It requires the `runFullTrust` restricted capability for four core desktop workflows that cannot run inside a strict UWP AppContainer:
   > 1. Windows WIA 2.0 COM (`IWiaDevMgr2`) device discovery and flatbed/ADF image acquisition.
   > 2. Spawning its bundled 32-bit helper binary (`hammerpdf-twain32.exe`) over stdio to communicate with legacy 32-bit Windows TWAIN `.ds` scanner drivers (e.g., Canon G2010 / G3010).
   > 3. Discovering and polling local-network eSCL/AirScan scanners over HTTP/HTTPS on the user's LAN.
   > 4. Opening, editing, OCR-processing, and saving user-selected PDF files directly from the desktop file system, as well as exposing the companion `hammerpdf-cli.exe` command-line execution alias.
   > All OCR (`rten` + PaddleOCR ONNX) runs 100% locally with zero telemetry (see PRIVACY.md).

---

## การสร้างและทดสอบติดตั้ง MSIX ในเครื่อง (Local Build & Sideload Testing)

### สร้าง `.msix` ในเครื่อง
ต้องมีชุดพัฒนา Windows 10/11 SDK (`makeappx.exe`) และโฟลเดอร์ผลลัพธ์จาก `cargo xtask package-win` (`dist\HammerPDF-win-x64\`):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File packaging/windows/hammerpdf-msix.ps1 `
  -BundleDir dist\HammerPDF-win-x64 `
  -OutDir dist\release `
  -Version 1.0.2 `
  -UpdateChecksums
```

หากต้องการระบุ `Identity Name` และ `Publisher` จาก Partner Center ทดสอบในเครื่อง:

```powershell
$env:MSIX_IDENTITY_NAME = "12345YourName.HammerPDF"
$env:MSIX_PUBLISHER = "CN=XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX"
$env:MSIX_PUBLISHER_DISPLAY_NAME = "Your Display Name"
powershell -NoProfile -ExecutionPolicy Bypass -File packaging/windows/hammerpdf-msix.ps1 -Version 1.0.2
```

### ทดสอบติดตั้ง (Sideload) ด้วย Self-Signed Test Certificate
Windows ไม่อนุญาตให้ติดตั้ง `.msix` ที่ยังไม่เซ็นบนเครื่องผู้ใช้ทั่วไป เว้นแต่จะเซ็นด้วยใบรับรองทดสอบ (สำหรับทดสอบในเครื่องเท่านั้น ห้ามอัปโหลดไฟล์ที่เซ็นด้วย self-signed cert ขึ้น Partner Center — Partner Center ต้องการไฟล์ที่ยังไม่ได้เซ็นจาก Store เพื่อเซ็นให้ใหม่):

```powershell
# 1) สร้างใบรับรองทดสอบที่ Subject ตรงกับ Publisher ใน AppxManifest.xml
$cert = New-SelfSignedCertificate -Type Custom -Subject "CN=armmerhammer-oss" `
  -KeyUsage DigitalSignature -FriendlyName "HammerPDF Dev Test" `
  -CertStoreLocation "Cert:\CurrentUser\My" `
  -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")

# 2) ติดตั้งใบรับรองเข้า Trusted People ของเครื่อง (ต้องรัน PowerShell แบบ Administrator หรือติดตั้งเฉพาะ CurrentUser\TrustedPeople)
Export-Certificate -Cert $cert -FilePath "$env:TEMP\hammerpdf-test.cer"
Import-Certificate -FilePath "$env:TEMP\hammerpdf-test.cer" -CertStoreLocation "Cert:\CurrentUser\TrustedPeople"

# 3) เซ็นไฟล์ .msix ด้วย signtool.exe แล้วติดตั้ง
signtool sign /fd SHA256 /sha1 $cert.Thumbprint dist\release\HammerPDF-1.0.2-windows-x64.msix
Add-AppxPackage -Path dist\release\HammerPDF-1.0.2-windows-x64.msix
```
