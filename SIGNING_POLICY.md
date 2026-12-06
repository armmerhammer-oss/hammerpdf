# Code Signing Policy — HammerPDF

**Project:** HammerPDF  
**Repository:** `https://github.com/armmerhammer-oss/hammerpdf`  
**License:** `MIT OR Apache-2.0` (forked from `storytold/pdfcraft` v0.23.2)  
**Signing Service:** SignPath Foundation (Free Code Signing for Open Source)

---

## 1. Purpose and Scope

**HammerPDF** is a free, open-source, offline-first PDF reader, editor, form/signature workbench, and document scanner suite for Windows x64 written in pure Rust, featuring built-in offline Thai & English OCR (`PaddleOCR` ONNX via `rten`), SIL OFL 1.1 Thai fonts, WIA 2.0 / eSCL network scanning, and a 32-bit TWAIN bridge (`hammerpdf-twain32.exe`) for legacy Windows scanner drivers.

Free code signing provided by **SignPath.io**, certificate by **SignPath Foundation**, is used strictly to assure Windows users of binary authenticity and publisher integrity.

---

## 2. Privacy and Software Integrity Commitment

In accordance with the [SignPath Foundation Terms of Service](https://about.signpath.io/terms) and our [Privacy Policy](PRIVACY.md):
- HammerPDF collects **zero telemetry, zero analytics, and zero personal data**.
- HammerPDF bundles **no adware, no spyware, no bundled third-party installers, and no tracking SDKs**.
- All source code, build scripts, WiX installer manifests, and third-party license/provenance records (`LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`, `ATTRIBUTION.toml`, `ATTRIBUTION.md`) are publicly auditable in this repository.

---

## 3. Build and Origin Rules

1. **GitHub Actions Exclusivity:** Release artifacts eligible for SignPath signing MUST be built exclusively on GitHub-hosted runners (`windows-latest`) by the workflow [`.github/workflows/hammerpdf-release.yml`](.github/workflows/hammerpdf-release.yml) from clean commits/tags in `https://github.com/armmerhammer-oss/hammerpdf`.
2. **Credential Isolation:** Build steps run `./packaging/windows/hammerpdf-sign.ps1 -CheckBuildEnvironment` prior to compilation to ensure no signing credentials or API tokens exist in the build environment.
3. **Pinned Supply Chain:** Rust dependencies are locked in `Cargo.lock`, UI translations are pinned to a commit hash in `craft-i18n.rev`, Thai OCR ONNX models are verified by SHA-256 (`cargo xtask models-thai`), and Thai fonts are verified against `fonts/manifest.txt`.
4. **No Local Developer Signing:** Binaries compiled on developer workstations are never submitted to SignPath for release signing.

---

## 4. Team Roles and Approval Controls

| Role | GitHub / SignPath Identity | Responsibility |
| :--- | :--- | :--- |
| **Organization / Maintainer** | `armmerhammer-oss` | Owns the GitHub repository, SignPath organization, secrets, and release tags |
| **Authors / Submitters** | `armmerhammer-oss` maintainers & GitHub Actions CI (`hammerpdf-release.yml`) | Triggers builds from tagged commits (`v*`) or approved `workflow_dispatch` runs |
| **Approvers** | `armmerhammer-oss` maintainers | Reviews build provenance and approves SignPath `release-signing` requests prior to release publication |

All production signing requests use the SignPath `release-signing` policy and require explicit maintainer approval (or protected release-tag authorization) before certificate issuance.

---

## 5. Signed Artifacts

Only the following build outputs produced by `.github/workflows/hammerpdf-release.yml` are submitted for Authenticode signing:

1. `HammerPDF.exe` — Windows x64 GUI desktop application (`x86_64-pc-windows-msvc`, static CRT)
2. `hammerpdf-cli.exe` — Windows x64 CLI, automation runner, and opt-in MCP server (`x86_64-pc-windows-msvc`, static CRT)
3. `hammerpdf-twain32.exe` — Windows 32-bit TWAIN scanner bridge helper (`i686-pc-windows-msvc`, static CRT)
4. `HammerPDF-<version>-windows-x64.msi` — Windows Installer dual-scope MSI package built with WiX Toolset v5 (`packaging/windows/hammerpdf.wxs`)

The portable archive `HammerPDF-<version>-windows-x64-portable.zip` packages the signed `.exe` files together with `models/`, `fonts/`, `portable.txt`, `PRIVACY.md`, and license/attribution files, accompanied by `SHA256SUMS.txt`.
