# HippoCraft (`th16.10.b3944`) — Targeted REA, PaddleOCR Thai Spec & Command Inventory Diff

**Date:** 2026-12-04  
**Workspace branch:** `feat/hammerpdf-v1` (base commit `94adbf30a8475086b50cbf27791eaaca87d1e8e8`)  
**Scope:** Clean-room behavioral and interface specification for Thai OCR (`PaddleThaiRecognizer` in `crates/ocr`) and inventory comparison between installed `HippoCraft` (`0.16.1 (th16.10.b3944)`) and HammerPDF (`0.23.2`, forked from `storytold/pdfcraft`). Zero proprietary code or assets are copied.

---

## 1. Target Identity & REA Evidence

### 1.1 Inspected Artifacts (Observed)

| Artifact | Path | Size (bytes) | SHA-256 | Role / Licence |
| :--- | :--- | ---: | :--- | :--- |
| `HippoCraft.exe` | `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\HippoCraft.exe` | 112,721,920 | `e18f845cba6f20c63a86352a93e5aa3bfb876ce19887fc740b84167c2df92e22` | Desktop GUI PE32+ (`x86_64`) |
| `hippocraft-cli.exe` | `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\hippocraft-cli.exe` | 75,995,136 | `5a5448362a5b2b60729aa4264f534d5fcb9d8abef8ff4821466e147839be8502` | CLI & MCP binary (`pdfcraft-cli 0.16.1 (th16.10.b3944)`) |
| `ATTRIBUTION.txt` | `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\models\ATTRIBUTION.txt` | 2,360 | — | Model provenance notice |
| `paddle-text-detection.onnx` | `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\models\paddle-text-detection.onnx` | 2,429,873 | `ee40e80071ba3a320d4efda75f3e22047a7d049e9bf7bcaaf9daea23fc21b935` | Apache-2.0 (`PP-OCRv3_mobile_det`, `monkt/paddleocr-onnx`) |
| `paddle-thai-recognition.onnx` | `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\models\paddle-thai-recognition.onnx` | 7,873,480 | `2b6e56b1872200349e227574c25aeb0e0f9af9b8356e9ff5f75ac543a535669a` | Apache-2.0 (`th_PP-OCRv5_mobile_rec`, `monkt/paddleocr-onnx`) |
| `paddle-thai-dict.txt` | `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\models\paddle-thai-dict.txt` | 1,767 | `57f5406f94bb6688fb7077f7be65f08bbd71cecf48c01ea26c522cb5c4836b7a` | Apache-2.0 (`ppocrv5_th_dict.txt`, `monkt/paddleocr-onnx`) |

Additional observed installation facts:
- No `onnxruntime.dll` (or any other `.dll`) is present in `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\`.
- `hippocraft-cli.exe --version` outputs `pdfcraft-cli 0.16.1 (th16.10.b3944)` (`Web: https://dojojin.tech`, `Source: https://github.com/dojojin/hippocraft`).
- `hippocraft-cli.exe run ocr_status` reports `available: true`, `languages: [{"available": true, "code": "en", "name": "English"}, {"available": true, "code": "th", "name": "Thai"}]`, and `search_dirs` resolving `%LOCALAPPDATA%\Programs\Dojo-mAn\HippoCraft\models`.

### 1.2 REA Tool Results & Evidence IDs

- **`inspect_pe_resources` on `HippoCraft.exe`** (`max_file_bytes: 268435456`, `max_entries: 4096`):
  - **Evidence ID:** `ev_3fb68405e33187c7680a433ff7e8c3cba0cecf2345a196901bff35c7b41e4320`
  - **Also noted in task brief (prior run with different parameter budget):** `ev_d3cc7eb5729481e2c81c2bfe63587247dc0240894e698c72e142a980c898839d`
  - **Observed result:** `format: "pe32-plus"`, `machine: 34404` (`0x8664`, `x86_64`), `bytes: 112721920`, `coverage.status: "complete"`, `examined_entries: 48`, `resources: 22` (18× `RT_ICON` id=3, 2× `RT_GROUP_ICON` id=14 with 9 sizes each `16..256`, 1× `RT_VERSION` id=16, 1× `RT_MANIFEST` id=24; all language `1033`). Payloads other than `RT_GROUP_ICON` remain opaque hashes.
- **Ghidra headless session (`open_binary` → `search_strings` → `close_binary` → `binary_session`):**
  - `open_binary` (`provider_id: "ghidra"`): succeeded on `HippoCraft.exe` (`format: "pe"`, `kind: "executable"`, `architecture: "x86_64"`, `sha256: "e18f845cba6f20c63a86352a93e5aa3bfb876ce19887fc740b84167c2df92e22"`). Provider: Ghidra `12.1.4` (`D:\rea-tools\ghidra_12.1.4_PUBLIC`) on JDK `21.0.12.1`.
  - `search_strings` (`pattern: "paddle-text-detection.onnx"`, `mode: "literal"`, `case_sensitive: false`): **timed out after 3m0s** (`context deadline exceeded`). Per REA's `binary_session` capability contract, the Windows Ghidra provider serves queries only after Ghidra completes full default auto-analysis on the 112,721,920-byte Rust PE, and cancelling an active request terminates the ephemeral database. Consequently, `xrefs` and `analyze_function` could not obtain analyzed string/function addresses within the 3-minute MCP deadline.
  - `close_binary` (`overwrite: false`): succeeded (`{"result": null}`).
  - `binary_session` (`{}`): verified `"open": false` and `analysis_provider_binding: null`.

### 1.3 Epistemic Separation Summary

- **Observed:** File hashes/sizes, PE32+ resource tree (`ev_3fb68405...`), `hippocraft-cli.exe` version/commands/tools/`ocr_status`, `models/ATTRIBUTION.txt`, `paddle-thai-dict.txt` exact content/line structure, ONNX ModelProto headers/tensors/op-types/conv-pool strides in `paddle-text-detection.onnx` and `paddle-thai-recognition.onnx`, absence of `onnxruntime.dll`.
- **Inferred:** Preprocessing normalization constants, channel ordering, DBNet binarization/unclip constants, CTC greedy decode & confidence formula, and Thai combining-mark word/line placement rules (derived from upstream `PaddlePaddle/PaddleOCR` `PP-OCRv3_mobile_det` + `th_PP-OCRv5_mobile_rec` / `monkt/paddleocr-onnx` specs and HammerPDF `crates/ocr` `Line`/`Word` contract).
- **Unknown (unverified statically due to Ghidra 3m0s timeout):** Exact hardcoded constants inside `HippoCraft.exe` for `limit_side_len`, `db_thresh`, `db_box_thresh`, `unclip_ratio`, BGR vs RGB channel order in det/rec tensors, rec batch width limit/padding value, exact inference runtime linked into `HippoCraft.exe` (`rten` vs statically-linked `ort`), and exact sub-box horizontal coordinate interpolation formula.

---

## 2. Clean-Room PaddleOCR Thai Specification (for `crates/ocr` / `PaddleThaiRecognizer`)

### 2.1 Model Files & Runtime Compatibility (Observed)

1. **Detection Model (`paddle-text-detection.onnx`):**
   - **Provenance:** `PP-OCRv3_mobile_det` (`PaddlePaddle/PaddleOCR`, converted by `monkt/paddleocr-onnx`, `detection/v3`, Apache-2.0).
   - **ONNX metadata:** IR version `7`, opset `14`, `572` graph nodes.
   - **Input tensor:** name `"x"`, `float32`, shape `[N, 3, H, W]` (`DynamicDimension.0..2`).
   - **Output tensor:** name `"fetch_name_0"`, `float32`, shape `[N, 1, H, W]` (`DynamicDimension.3..5`), terminated by `Sigmoid.0` (per-pixel text probability in `[0.0, 1.0]`).
   - **Downsample / stride structure:** 5 `Conv` layers with `strides=[2, 2]` (`Conv.0`, `Conv.5`, `Conv.11`, `Conv.20`, `Conv.38` → cumulative backbone stride **32**), fused via nearest-neighbor `Resize` (`mode="nearest"`, `coordinate_transformation_mode="asymmetric"`) and upsampled via 2 `ConvTranspose` layers with `strides=[2, 2], kernel=[2, 2]`. Therefore **both `H` and `W` must be divisible by `32`** (minimum `32`).
   - **Op inventory (14 ops):** `Add`, `BatchNormalization`, `Concat`, `Constant`, `Conv`, `ConvTranspose`, `GlobalAveragePool`, `HardSigmoid`, `HardSwish`, `Mul`, `Relu`, `Reshape`, `Resize`, `Sigmoid`.

2. **Recognition Model (`paddle-thai-recognition.onnx`):**
   - **Provenance:** `th_PP-OCRv5_mobile_rec` (`PaddlePaddle/PaddleOCR`, converted by `monkt/paddleocr-onnx`, `languages/thai`, Apache-2.0).
   - **ONNX metadata:** IR version `7`, opset `14`, `746` graph nodes.
   - **Input tensor:** name `"x"`, `float32`, shape `[N, 3, 48, W]` (fixed height **`48`**, dynamic batch `N` and width `W`).
   - **Output tensor:** name `"fetch_name_0"`, `float32`, shape `[N, T, 526]`, terminated by `Softmax.2` along `axis=2` (already normalized probabilities, not raw logits).
   - **Downsample / stride structure:** vertical strides `2 × 2 × 1 × 2 × 2 × 3 = 48` (collapsing `H = 48` to `1` via `Conv.0 [2,2]`, `Conv.7 [2,1]`, `Conv.21 [2,1]`, `Conv.29 [2,1]`, `AveragePool.0 [3,2]`), horizontal strides `2 × 1 × 2 × 1 × 1 × 2 = 8` (`Conv.0 [2,2]`, `Conv.11 [1,2]`, `AveragePool.0 [3,2]`) → sequence length `T = floor(W / 8)`.
   - **Op inventory (25 ops):** `Add`, `AveragePool`, `BatchNormalization`, `Concat`, `Constant`, `Conv`, `Div`, `GlobalAveragePool`, `HardSigmoid`, `HardSwish`, `MatMul`, `Mul`, `Pow`, `ReduceMean`, `Relu`, `Reshape`, `Shape`, `Sigmoid`, `Slice`, `Softmax`, `Sqrt`, `Squeeze`, `Sub`, `Transpose`, `Unsqueeze`.
   - **Implementation note for Task 3:** HammerPDF `crates/ocr` already uses `rten = "0.26.0"` (`onnx_format`). Verify `rten::Model::load_file` against both `paddle-text-detection.onnx` and `paddle-thai-recognition.onnx` first (especially `ConvTranspose`, `Resize` asymmetric nearest, `Slice`, `Shape`); if `rten` rejects or mis-executes any op, use `ort` with bundled `onnxruntime.dll` per Global Constraints. Note also that **no angle-classifier (`cls`) model** is shipped in `HippoCraft\models\`; page orientation continues to rely on `crates/ocr/src/preprocess.rs` (`auto_rotate` / `deskew`).

3. **Recognition Dictionary (`paddle-thai-dict.txt`):**
   - **Observed format:** `1,767` bytes, LF (`\n`) delimited with trailing newline, **524** single-codepoint non-empty lines (`! .. ๚`).
   - **Observed absent character:** ASCII space `' '` (`U+0020`) is **not** in the file.
   - **Observed Thai coverage (lines 442–524, 83 characters):** `U+0E01` (`ก`) through `U+0E5A` (`๚`), including `U+0E3F` (`฿`), excluding `U+0E5B` (`๛`). Lines 1–441 cover ASCII punctuation/digits/Latin, math/geometry/arrows, currency symbols, Roman/circled numerals, Latin-1 accents, and Greek letters.
   - **Observed class dimension alignment:** `526 = 1 (CTC blank at index 0) + 524 (dict lines 1..524 at indices 1..524) + 1 (space ' ' at index 525)`.

---

### 2.2 Detection Stage Specification (`PP-OCRv3_mobile_det`)

#### Input Preprocessing (Inferred from PP-OCRv3 DBNet; verify channel order in Task 3)
1. **Source:** `OcrImage` RGBA8 `[width, height]`. Composite/ignore alpha (PDF page renders are opaque white-backed RGB).
2. **Resize to multiple of 32:**
   - Standard PaddleOCR `DetResizeForTest` (`limit_type = "max"`, `limit_side_len = 960`):
     - Let `ratio = 1.0`. If `max(w, h) > 960`, `ratio = 960.0 / max(w, h)`.
     - `resize_w = max(32, round(w * ratio / 32.0) * 32)` and `resize_h = max(32, round(h * ratio / 32.0) * 32)`.
     - Scale factors back to original pixels: `scale_x = w as f32 / resize_w as f32`, `scale_y = h as f32 / resize_h as f32`.
     - *(Task 3 trade-off note: for dense 300 DPI A4 Thai documents ~2480×3508 px, `960` shrinks small 8–10 pt Thai tone marks heavily; tiling via `crates/ocr/src/tiles.rs` or testing `960` vs `1280` / tiled windows against real Thai scans is recommended while keeping `resize_w, resize_h` multiples of `32`.)*
3. **Channel Order & Normalization:**
   - Standard PaddleOCR `NormalizeImage`: `scale = 1.0 / 255.0`, `mean = [0.485, 0.456, 0.406]`, `std = [0.229, 0.224, 0.225]`, NCHW `[1, 3, resize_h, resize_w]`, i.e., `val[c] = (px[c] / 255.0 - mean[c]) / std[c]`.
   - **Unknown / Must-Test in Task 3:** Upstream PaddleOCR Python / `monkt/paddleocr-onnx` passes **BGR** channels (`px = [B, G, R]`) into `mean = [0.485, 0.456, 0.406]`. Confirm on a color-highlighted Thai test page whether `BGR` yields tighter/more accurate DB probabilities than `RGB`.

#### DBNet Post-Processing (Inferred from PaddleOCR `DBPostProcess`)
1. **Binary mask:** `mask[y, x] = prob[0, 0, y, x] > db_thresh`, where standard `db_thresh = 0.3`.
2. **Connected regions / contours:** Extract connected components (or contour polygons) from `mask`. Ignore tiny noise components whose min side `< min_size` (`3` px) or area `< 9` px².
3. **Box score filtering:** Compute mean probability over pixels inside each candidate box/contour on `prob[0, 0, ..]`; discard candidates with `score < db_box_thresh` (standard `0.6`, or `0.5` if faint text drops).
4. **DB Unclip expansion:** Expand each candidate box/polygon outward by distance `D = area * unclip_ratio / perimeter`, where standard `unclip_ratio = 1.5` (or `1.6`). For an axis-aligned bounding box `[x0, y0, x1, y1]` with `bw = x1 - x0`, `bh = y1 - y0`, `D = (bw * bh * unclip_ratio) / (2.0 * (bw + bh))`, yielding `[x0 - D, y0 - D, x1 + D, y1 + D]`.
   - **Thai-specific vertical margin:** Because Thai stacks below-base vowels (`ุ`, `ู`), above-base vowels (`ิ`, `ี`, `ึ`, `ื`, `ั`), and tone marks (`่`, `้`, `๊`, `๋`, `็`, `์`) above tall ascenders (`ป`, `ฝ`, `ฟ`, `ฬ`), ensure unclip expansion (or a slight vertical crop pad, e.g., `~5–8%` of `bh`) does not clip top tone marks before passing crops to recognition.
5. **Coordinate mapping:** Multiply `[x0, y0, x1, y1]` by `(scale_x, scale_y)` and clamp to `[0.0 .. width, 0.0 .. height]`. Discard degenerate boxes (`w < 2` or `h < 2`).

---

### 2.3 Recognition Stage Specification (`th_PP-OCRv5_mobile_rec`)

#### Crop Preprocessing (Observed shape + Inferred normalization)
1. **Target shape:** Fixed height `img_h = 48` (observed in ONNX input `[N, 3, 48, W]`).
2. **Aspect resize:** Given crop `[w_c, h_c]`:
   - `ratio = w_c as f32 / h_c as f32`.
   - `resized_w = ceil(48.0 * ratio).max(8.0) as usize`.
   - Optional batching / width cap: if batching multiple crops of similar aspect ratio, pad `W_batch = ceil(max_resized_w / 8) * 8` (minimum `8`, and cap e.g. at `320` or `1024` or run `N=1` per crop so long Thai lines are never squeezed below readable width!). Running `N = 1` with `W = ceil(resized_w / 8) * 8` avoids squishing wide Thai text lines into `320 px`!
   - Right-pad `[resized_w .. W]` with `0.0` (which corresponds to mid-gray `127.5` after `[-1, 1]` normalization, matching PaddleOCR `np.zeros((3, 48, max_w))` zero-padding).
3. **Normalization:**
   - Standard PaddleOCR `RecResizeImg`: `(pixel / 255.0 - 0.5) / 0.5`, mapping `[0, 255]` → `[-1.0, 1.0]` (`mean = [0.5, 0.5, 0.5]`, `std = [0.5, 0.5, 0.5]`), NCHW `[N, 3, 48, W]`. (Confirm BGR vs RGB empirically in Task 3; symmetric `0.5/0.5` mean/std makes channel order matter only for colored text/backgrounds.)

#### CTC Greedy Decoding & Confidence (Observed vocab `526` + Inferred CTC decode)
1. **Output tensor:** `probs` has shape `[N, T, 526]` (`T = floor(W / 8)`), already normalized by `Softmax(axis=2)`.
2. **Vocabulary lookup table (`vocab: Vec<char>` of length `525` for indices `1..=525`):**
   - Index `0`: CTC blank (not emitted).
   - Indices `1..=524`: the 524 lines of `paddle-thai-dict.txt` in order (`line 1` `'!'` → index `1`, ..., `line 524` `'๚'` → index `524`).
   - Index `525`: `' '` (ASCII space, appended because `paddle-thai-dict.txt` has 524 lines and output classes = `526`).
3. **Greedy CTC decode per crop `n`:**
   - Track `prev_idx: Option<usize> = None`, `kept_probs: Vec<f32>`, and per-emitted-token `(char, t_start, t_end)` spans:
     - For `t` in `0..T`:
       - `best_idx = argmax_{c in 0..526} probs[n, t, c]`
       - `best_prob = probs[n, t, best_idx]`
       - If `best_idx != 0 && Some(best_idx) != prev_idx`:
         - Map `ch = if best_idx <= 524 { dict[best_idx - 1] } else if best_idx == 525 { ' ' } else { ... }`
         - Emit `(ch, t)` and push `best_prob` to `kept_probs`.
       - `prev_idx = Some(best_idx)`.
4. **Confidence mapping:**
   - If `kept_probs` is empty, skip empty crop.
   - `confidence = (kept_probs.iter().sum::<f32>() / kept_probs.len() as f32) * 100.0`, passed to `Word::with_confidence(confidence)` (0–100 scale matching `crates/ocr/src/confidence.rs`).

---

### 2.4 Thai Combining Marks & Word/Line Placement Rules

1. **Unicode combining-mark attachment (Inferred clean-room rule for Thai):**
   - Thai script has **zero inter-word spaces** in standard prose; spaces separate clauses/phrases/numbers, while above/below vowels and tone marks are non-spacing combining characters that attach to their preceding base consonant.
   - Combining codepoints in `paddle-thai-dict.txt`:
     - `U+0E31` (`ั`), `U+0E34..=U+0E3A` (`ิ`, `ี`, `ึ`, `ื`, `ุ`, `ู`, `ฺ`), `U+0E47..=U+0E4E` (`็`, `่`, `้`, `๊`, `๋`, `์`, `ํ`, `๎` — note dict includes `U+0E47..=U+0E4D`).
   - **Rule:** Never split a token between a base character and following Thai combining marks; treat each `(base_char + combining_marks*)` as one atomic grapheme cluster.
2. **Word emission within `Line` (Critical `crates/ocr` invariant):**
   - `Line::text(&self)` in `crates/ocr/src/lib.rs` joins `self.words` with `" "`.
   - Therefore, **do not** run dictionary word segmentation to split continuous Thai words into separate `Word` entries inside a `Line` (doing so would inject spaces between Thai words in `Line::text()` and searchable PDF copy-paste!).
   - Instead, split a recognized crop string only on ASCII space `' '` (`index 525`) / whitespace runs. Each non-empty whitespace-delimited token becomes one `Word` with `source = "paddle-thai"` (or recognizer `id()`).
   - **Sub-box horizontal placement `[l, t, r, b]`:**
     - If a crop contains 1 token: keep `[x0, y0, x1, y1]`.
     - If a crop contains multiple space-separated tokens: compute each token's `[l, r]` proportionally across `[x0, x1]` using either:
       - **Preferred:** CTC timestep span `[t_first, t_last + 1]` mapped via `l = x0 + (t_first as f32 / T as f32) * (x1 - x0)` and `r = x0 + ((t_last + 1) as f32 / T as f32) * (x1 - x0)` (accounting for any resize padding ratio `resized_w / W`), OR
       - **Fallback:** Grapheme-cluster count proportion (counting base clusters only so zero-width Thai combining marks contribute 0 horizontal advance).
     - Ensure `l < r` and `t < b` and clamp inside `[x0, y0, x1, y1]`.
3. **Line grouping & reading order:**
   - Sort detected word/segment boxes into visual lines: two boxes belong to the same `Line` when their vertical overlap / center-y delta satisfies `|cy_a - cy_b| <= 0.5 * min(h_a, h_b)`.
   - Sort `Line`s top-to-bottom by line `cy` (mean `y_center`), and sort `Word`s within each `Line` left-to-right by `rect[0]` (`left`).

---

## 3. 207-Command Inventory Diff vs `v0.23.2` & Post-v1 Delta Backlog

### 3.1 Inventory Counts (Observed)

| Surface | HippoCraft (`0.16.1 (th16.10.b3944)`) | HammerPDF (`0.23.2`) | In HippoCraft Only | In HammerPDF Only |
| :--- | ---: | ---: | ---: | ---: |
| Commands (`run command_list`) | 207 (36 enabled, 171 disabled) | 237 (39 enabled, 198 disabled) | **0** | **+30** |
| Automation Tools (`tools`) | 182 | 217 | **0** | **+35** |

Every single one of HippoCraft's 207 command IDs and 182 tool names already exists in HammerPDF `v0.23.2`.

### 3.2 Commands & Tools Present in HammerPDF (`v0.23.2`) Only

#### 30 HammerPDF-only Commands
- **Viewer / Navigation / Canvas Tools (17):** `view.select_tool`, `view.hand_tool`, `view.zoom.in`, `view.zoom.out`, `view.zoom.page_level`, `view.zoom.actual_size`, `view.zoom.fit_width`, `view.rotate.cw`, `view.rotate.ccw`, `view.first_page`, `view.last_page`, `view.next_page`, `view.previous_page`, `view.full_screen_with_menu_bar`, `view.split`, `view.toggle_interface`, `view.rulers`
- **Edit / Comment / Optimize (5):** `edit.replace` (`text_replace`), `comment.copy`, `comment.paste`, `comment.freehand_highlight`, `optimize.audit`
- **OCR / Scan Cleanup (2):** `ocr.enhance` (`page_enhance_scan`), `ocr.correct` (`ocr_review_apply`)
- **Prepress (4):** `prepress.marks` (`doc_printer_marks`), `prepress.marks.remove`, `prepress.convert_colors` (`doc_convert_colours`), `prepress.hairlines` (`doc_fix_hairlines`)
- **Help Links (2):** `help.discord`, `help.website`

#### 35 HammerPDF-only Tools
- **OCR / Text (6):** `ocr_words`, `ocr_review_apply`, `ocr_dictionary`, `page_enhance_scan`, `text_replace`, `text_prepare`, `text_script` *(7 items total)*
- **Bates / Prepress / Print (6):** `doc_bates_multi`, `doc_fix_hairlines`, `doc_convert_colours`, `doc_printer_marks`, `print_color_profiles`, `printer_papers`
- **Comments / Bookmarks / Attachments / Objects (11):** `comment_popup`, `comments_copy`, `comments_paste`, `bookmark_export`, `bookmark_import`, `bookmark_copy`, `bookmark_suggest`, `attachment_edit`, `doc_rename`, `object_copy`, `object_paste`
- **Page Templates / 3D / Forms / JS / A11y (11):** `page_templates`, `page_template_spawn`, `page_template_set_hidden`, `model_add`, `model_render`, `form_focus`, `link_run_javascript`, `js_event`, `js_page`, `js_advance`, `accessibility_layout_table_to_blocks`

*(Count check: 7 + 6 + 11 + 11 = 35.)*

### 3.3 `th16.10` Behavioral & Parameter Deltas on Shared Commands/Tools

Comparing the 207 shared commands and 182 shared tools reveals two distinct categories of difference:

1. **`th16.10` Thai-fork additions in HippoCraft absent from HammerPDF `v0.23.2`:**
   - **Bundled font-family enum / parameters on 6 writing/annotation tools:**
     HippoCraft exposes 9 font choices (`["helvetica", "times", "courier", "sarabun", "noto-sans-thai", "ibm-plex-sans-thai", "noto-sans", "open-sans", "lora"]`) on:
     - `page_add_text` (`edit.text`): `font` enum has all 9 families (`v0.23.2` has only `["helvetica", "times", "courier"]`).
     - `content_update`: `font` enum has all 9 families (`v0.23.2` has only `["helvetica", "times", "courier"]`).
     - `comment_edit`: adds `font` property with all 9 families for text box / typewriter / callout comments (`v0.23.2` omits `font`).
     - `doc_header_footer` (`edit.header_footer`): `font` is a `string` accepting `"Helvetica (default), Times, Courier, or a family: helvetica, times, courier, sarabun, noto-sans-thai, ibm-plex-sans-thai, noto-sans, open-sans, lora"` (`v0.23.2` restricts to `enum ["Helvetica", "Times", "Courier"]`).
     - `doc_watermark` (`edit.watermark`): adds `font` property with the same 9-family description (`v0.23.2` omits `font`).
     - `fill_sign_add` (`sign.fill.text`): adds `font` enum with all 9 families for `type: "text" | "date"` (`v0.23.2` omits `font`).
     *(Note: `HippoCraft`'s installation also ships additional SIL OFL licenses for `biz-ud-mincho`, `biz-ud-pgothic`, `lora`, `noto-sans`, `noto-sans-arabic`, `noto-sans-cjk-sc`, `open-sans`, `shippori-mincho`, alongside `sarabun`, `noto-sans-thai`, `ibm-plex-sans-thai`.)*
   - **Thai OCR availability (`ocr_status`):**
     - `ocr_status` in `th16.10` returns `languages: [{"available": true, "code": "en", "name": "English"}, {"available": true, "code": "th", "name": "Thai"}]` and includes `../share/hippocraft/models` in `search_dirs`.
     - Note a schema lag in `th16.10`: `ocr_recognize` (`ocr.recognize`) and `ocr_recognize_files` (`ocr.recognize_batch`) still list `"language": {"enum": ["en"]}` in JSON schema even though `ocr_status` reports `"th"` and `doc_batch` leaves `language` as an unconstrained string.
   - **Shared-command metadata diff:**
     - `comment.list` has shortcut `""` in `th16.10` vs `"Ctrl+M"` in `v0.23.2`. All other 206 shared commands have identical `id`, `label`, `menu`, `tool`, and `shortcut`.

2. **Upstream `v0.23.2` features already in HammerPDF and absent from `th16.10`:**
   - `ocr_recognize` & `ocr_recognize_files` in `v0.23.2` add `engine` (`auto`/`ocrs`/`tesseract`), `strategy` (`primary`/`confidence`/`rover`), `output_mode` (`searchable`/`editable`), `out`, `region`, `auto_rotate`, `binarize`, `denoise`, `deskew`, `force_ocr`, `skip_text_files`.
   - Shared tools also gain `v0.23.2` parameters: `doc_batch.dry_run`, `text_find.stop_at_limit`, `text_extract.format`, `stamp_custom.line`, `form_set_image.field_id`, `redact_mark.{regex,validate}`, `doc_print` (10 color-management/booklet/marks parameters), `page_add_text` / `content_update` `{cmyk, gray}`, `link_add` / `link_edit.zoom`, `comment_add` / `comment_edit.{border_color, border_shape, fill_opacity, text_opacity, ortho}`, `sign_document.run_form_scripts`, `doc_export_office.html_mode`, `js_run.{answers, field_id}`, `fill_sign_add.{border, border_color, border_shape}`, `image_edit.matrix`, `text_edit.paragraph_spacing` + `builtin:thai` in `font_resource`, `doc_optimize.{discard_external_refs, discard_form_actions, discard_search_index, target_bytes}`.

### 3.4 Post-v1 Non-OCR Delta Backlog (vs Task 1 Already Shipped)

- **Already shipped in HammerPDF Task 1 (`94adbf30`):**
  - Rebranding (`HammerPDF`, `HammerPDF.exe`, `hammerpdf-cli.exe`, icon/SVG mark), Thai UI localization entries in `crates/ui-egui/src/i18n.rs`, and embedded SIL OFL Thai fonts (`Sarabun`, `Noto Sans Thai`, `IBM Plex Sans Thai`) in `crates/fonts` (`fonts/manifest.txt`, `NOTICE`, `ATTRIBUTION.toml`), plus upstream `v0.23.2`'s `builtin:thai` support in `text_edit`/`form_fill`/`doc_header_footer`/`doc_watermark`/`fill_sign_add`.
- **v1 OCR Scope (Tasks 3–7, NOT in this backlog):**
  - Implement `PaddleThaiRecognizer` (`"th"` / Thai OCR via `paddle-text-detection.onnx`, `paddle-thai-recognition.onnx`, `paddle-thai-dict.txt`) and wire `"th"` into `ocr_status`, `ocr_recognize`, `ocr_recognize_files`, `ocr_words`, `doc_batch`, and scan/OCR UI.
- **Post-v1 Non-OCR Delta Backlog (explicitly deferred out of HammerPDF v1):**
  1. **Explicit Thai/bundled font selection (`font` param) on page & annotation tools:** Expose `["sarabun", "noto-sans-thai", "ibm-plex-sans-thai"]` (and decide whether to ship optional OFL families `noto-sans`, `open-sans`, `lora` or omit them) in `page_add_text`, `content_update`, `comment_edit`, `doc_header_footer`, `doc_watermark`, and `fill_sign_add` tool schemas and UI font dropdowns, rather than relying only on `v0.23.2`'s automatic Thai fallback (`Noto Sans Thai`) and `text_edit.font_resource = "builtin:thai"`.
  2. **Additional non-Thai script font packs (if international scope expands post-v1):** Evaluate whether `Noto Sans`, `Open Sans`, `Lora`, Japanese (`BIZ UD*` / `Shippori Mincho`), Arabic, or CJK-SC fonts (seen as OFL licenses in HippoCraft's install directory) are needed beyond `craft-fonts`.
  3. **Preserve `v0.23.2` regressions check:** Ensure any future font-enum additions preserve HammerPDF `v0.23.2`'s `cmyk`/`gray` print color options, `border_shape`/`fill_opacity`/`text_opacity`, and `builtin:thai` `text_edit` compatibility.
