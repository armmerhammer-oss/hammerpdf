# Privacy Policy — HammerPDF

**Effective Date:** December 2026  
**Project:** HammerPDF (`https://github.com/armmerhammer-oss/hammerpdf`)  
**Maintainer:** `armmerhammer-oss`  
**License:** Dual-licensed under `MIT OR Apache-2.0`

HammerPDF is an open-source, offline-first PDF reader, editor, and document scanner suite for Windows. This document explains what data HammerPDF accesses, stores locally, or optionally requests over the network.

---

## 1. Zero Telemetry and Zero Personal Data Collection

- **No analytics or telemetry:** HammerPDF contains no analytics SDKs, crash-reporting uploads, usage counters, behavioral tracking, or advertising networks.
- **No accounts or tracking identifiers:** HammerPDF does not require registration and never generates, stores, or transmits device fingerprints, machine IDs, user IDs, or tracking cookies.
- **100% offline document processing:** All PDF viewing, editing, page organization, form filling, digital signing, redaction, printing, and Thai/English OCR (`rten` + bundled PaddleOCR ONNX weights in `models/`) run strictly locally on your computer. Your documents and OCR text never leave your device.

---

## 2. Optional Network Operations

HammerPDF is offline by default. Network requests occur only in the specific cases below:

### 2.1 Optional Sponsor Manifest (`sponsor.json`)
- Official builds may optionally include a compile-time URL (`HAMMERPDF_SPONSOR_URL`) and Ed25519 public key (`HAMMERPDF_SPONSOR_PUBKEY`) to display a single community/sponsor notice bar in the desktop UI.
- When configured at build time, HammerPDF performs at most a periodic read-only `HTTPS GET` request for a static JSON manifest (`sponsor.json`, capped at 64 KiB, 5-second timeout).
- **Zero tracking:** The request sends **no cookies, no authentication tokens, no device/user IDs, and no telemetry headers**.
- **Cryptographic verification:** The manifest must carry a valid Ed25519 signature matching the build-time public key and an active expiration timestamp; invalid or unverified manifests are rejected locally.
- **User-initiated links only:** Opening a sponsor link occurs only when you explicitly click the link/button, and only strict `https://` URLs are accepted.

### 2.2 Local Scanner Discovery (eSCL / AirScan and WSD)
- When you open the Scan dialog, HammerPDF can discover or connect to document scanners on your local area network (LAN) via eSCL (`HTTP`/`HTTPS` over local mDNS/DNS-SD or a user-entered local IP/host), as well as local USB scanners via Windows WIA 2.0 and the bundled 32-bit TWAIN helper (`hammerpdf-twain32.exe`). No scan images are sent to external servers.
- HammerPDF also finds and uses LAN scanners through WSD (Web Services for Devices). Opening the Scan dialog sends a WS-Discovery search message to your local network (multicast `239.255.255.250`, UDP port `3702`), and HammerPDF then exchanges scan settings, status, and scanned pages directly with the scanners that answer. These messages carry a random message ID and the name "HammerPDF", not your name or any document content, and scanned pages travel only from the scanner to your PC.
- When a scanner found this way is an Epson flatbed, HammerPDF asks it for pages over Epson's own scan service on that scanner (TCP port `1865`), which is faster than WSD. This connection carries only scan settings and the scanned pages, and goes only to the scanner you selected.

### 2.3 Update Check
- When it starts, and when you choose Help ▸ Check for updates, HammerPDF makes a read-only `HTTPS` request to GitHub for the list of HammerPDF releases (`armmerhammer-oss/hammerpdf`), without sending personal data or usage metrics. You can turn off the check at start in Preferences. Copies installed from the Microsoft Store do not make this request; the Store updates them.

### 2.4 Opt-in Automation & MCP Server
- `hammerpdf-cli mcp` and `HammerPDF.exe --control <PORT>` are **disabled by default**, bind strictly to loopback (`127.0.0.1`) or local stdio when explicitly invoked by the user, and require explicit `--automation-read-root` / `--automation-write-root` or token parameters.

---

## 3. Local Data Storage

HammerPDF stores preferences, recent file lists, recovery autosaves, logs, and optional verified sponsor cache (`sponsor-cache.json`) only on your local machine:
- **Standard installation:** Under your Windows user profile (`%APPDATA%\PdfCraft` / `%LOCALAPPDATA%\PdfCraft`).
- **Portable mode (`portable.txt` next to `HammerPDF.exe`):** In the `PdfCraftData\` folder alongside `HammerPDF.exe`, without writing to `%APPDATA%`.

Uninstalling the MSI package removes program binaries, shortcuts, and Explorer context menu/file-association entries cleanly.

---

## 4. Contact

For privacy or security questions, please open an issue or private security advisory at:  
`https://github.com/armmerhammer-oss/hammerpdf`
