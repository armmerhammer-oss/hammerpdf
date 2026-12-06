# HammerPDF Performance Optimization Log

All benchmarks were measured in `--release` mode on:
- **CPU**: 12th Gen Intel(R) Core(TM) i5-12500H (12 cores / 16 logical processors)
- **Memory**: 16 GiB RAM (15.69 GiB usable)
- **OS / Toolchain**: Windows 11 x64 (`x86_64-pc-windows-msvc`), `CARGO_INCREMENTAL=0`, `-j 2`

---

## Release Binary Size Baselines

| Artifact | Configuration | Size (bytes) | Notes |
|---|---|---|---|
| `dist\HammerPDF-win-x64\HammerPDF.exe` (main workspace) | Default `[profile.release]` (`lto = "thin"`, `codegen-units = 1`, `opt-level = 3`), with `craft-i18n` & `craft-fonts` | `206,606,848` | Packaged baseline (~197.04 MiB) |
| `dist\HammerPDF-win-x64\hammerpdf-cli.exe` (main workspace) | Default `[profile.release]`, with `craft-i18n` & `craft-fonts` | `74,024,960` | Packaged baseline (~70.60 MiB) |
| `target\release\hammerpdf-cli.exe` (share worktree) | Default `[profile.release]` (`lto = "thin"`, `codegen-units = 1`, `opt-level = 3`), without external `craft-i18n` / `craft-fonts` | `72,029,184` | Exact share baseline (`cargo build -j 2 --release --locked -p pdfcraft-cli`, 2493.65s under concurrent build load) |

---

## Experiment Ledger (Kept & Reverted)

| # | Area / File | Hypothesis / Change | Baseline → Result | Verdict | Why |
|---|---|---|---|---|---|
| 1 | `crates/ocr/src/paddle_thai.rs` | Enable `ModelOptions::with_all_ops().prepack_weights(true)` in `load_models` so `rten` packs GEMM/conv weights once at load time instead of per inference call | Thai OCR 300-DPI (`2480×3508`, 8 lines): `419.62ms` median (`min=403.27ms`, `mean=427.83ms`) → `368.12ms` median (`min=355.73ms`, `mean=379.54ms`); repeat `386.03ms` median (`min=348.47ms`); `det_infer` `91.87ms → 75.16–80.36ms`, `rec_infer` `301.30ms → 263.11–282.27ms` | **Kept** | Clear ~8–12% end-to-end speedup well outside run-to-run variance; total bench binary runtime (including model load) also dropped `5.13s → 4.42–4.46s`. |
| 2 | `crates/ocr/src/paddle_thai.rs` | Batch line recognition (`[B, 3, 48, batch_pad_w]`, `MAX_REC_BATCH=8` grouped by `pad_w`) to amortize `rec.run_one` dispatch | Thai OCR 300-DPI: `368.12–386.03ms` median (`min=348.47ms`) → `569.47ms` median (`min=513.33ms`, `mean=573.68ms`) | **Reverted** | +48% regression (+183–201ms slower). Padding shorter lines to `batch_pad_w` expands SVTR/CTC sequence compute and blows L2/L3 cache while `rten` already parallelizes within a single line. |
| 3 | `crates/ocr/src/paddle_thai.rs` (env probe) | Limit `RTEN_NUM_THREADS` (`4` or `8`) vs `rten` default pool | `rten` default `379.33ms` median vs `RTEN_NUM_THREADS=4` (`584.83ms`) and `RTEN_NUM_THREADS=8` (`432.18ms`) | **Reverted / Kept default** | `rten`'s default thread-pool sizing beats both `4` and `8` threads; no code change made. |
| 4 | `crates/ocr/src/paddle_thai.rs` | Replace per-pixel `bilinear_bgr` helper in `prepare_det_input` & `prepare_rec_input` with shared `fill_bilinear_bgr_chw` (precomputed row/col LUT, fused `scale`/`bias` normalization, sequential CHW row writes) | `prep_det`: `11.93ms → 4.52ms` (-62%); `prep_rec`: `6.66ms → 2.67ms` (-60%); combined preprocessing `18.59ms → 7.19ms` (-61%, 2.59× faster) | **Kept** | Eliminates redundant per-pixel index/coordinate math, 3× divisions by `255.0`, and strided plane writes across 3 planes. |
| 5 | `crates/scan/src/pdf.rs` | Use `Cow<'a, [u8]>` in `PreparedPage<'a>` and consume `Vec<PreparedPage<'_>>` in `build_uniform_dpi_doc` to avoid cloning `png_bytes` on `rotation_deg == 0` and mixed-DPI assembly | 4-page 300-DPI A4 RGB (`2480×3508`): `rot0` `140.17ms → 131.24ms` median (`min 135.07ms → 127.49ms`, -6.4%); `rot90` `327.93ms → 303.53ms` median (`min 308.95ms → 301.56ms`, -7.4%) | **Kept** | Eliminates 1 full multi-MB PNG buffer clone per page on uniform-DPI `rotation_deg == 0` and all clones on mixed-DPI assembly. |
| 6 | `crates/engine/src/scan.rs` | In `deskew_single_page`, return `page.clone()` directly when `orient.is_none()` and `pre.inverse_transform == InverseTransform::identity()`, skipping `rgba_to_compact_image` and PNG re-encode | 2-page 300-DPI A4 RGB (`auto_deskew=true` on straight pages): `754.32ms → 671.62ms` median (`min 721.33ms → 661.68ms`, `mean 761.95ms → 673.60ms`, -11.0%) | **Kept** | Skips 8.7M-pixel RGB packing and full PNG compression when deskew/orientation made zero pixel changes. Remaining ~670ms is inside `pdfcraft_ocr::preprocess::estimate_skew` (outside owned files). |
| 7 | `Cargo.toml` (`[profile.release]`) | Add `strip = "symbols"` to `[profile.release]` | `target\release\hammerpdf-cli.exe`: `72,029,184 B → 72,026,112 B` (`-3,072 B` / `-0.004%`, build 1973.92s) | **Reverted** | Neutral on `x86_64-pc-windows-msvc` because `[profile.release]` already defaults to `debug = false` and MSVC PDBs are external. |
| 8 | `Cargo.toml` (`[profile.release]`) | Explicit `opt-level = 3` vs default `[profile.release]` | No change (`opt-level = 3` is Cargo's release default) | **Reverted / Unchanged** | Cargo `[profile.release]` already defaults to `opt-level = 3`; kept `Cargo.toml` unmodified. |

---

## Reproducible Benchmark Commands

```powershell
# Ensure Thai OCR tests load local models/fonts (when present in models/ and fonts/)
Remove-Item Env:CRAFT_FONTS_DIR, Env:CRAFT_I18N_DIR -ErrorAction SilentlyContinue
$env:CARGO_INCREMENTAL = "0"

# 1. Thai OCR 300-DPI stage breakdown (requires models/*.onnx and fonts/Sarabun-Regular.ttf)
cargo test -j 2 --release -p pdfcraft-ocr --lib paddle_thai::tests::bench_thai_ocr_300dpi_stages -- --ignored --nocapture

# 2. Scan-to-PDF 4-page 300-DPI A4 benchmark (rot0 and rot90)
cargo test -j 2 --release -p pdfcraft-scan --lib pdf::tests::bench_scan_to_pdf_300dpi -- --ignored --nocapture

# 3. Engine scan creation 2-page 300-DPI A4 benchmark (no_deskew vs straight auto_deskew)
cargo test -j 2 --release -p pdfcraft-engine --lib scan::tests::bench_engine_scan_create_300dpi -- --ignored --nocapture
```
