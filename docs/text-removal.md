# Removing imprinted text from page images — research report

Status: research, 2026-12-07. Scope: RS Point (`/a/rspoint`) page import —
OCR turns the text of a page image into editable nodes, and the image that
stays behind as the slide background must lose exactly that text and keep
everything else. The engine for it is `rembg-rs` (`/a/rembg-rs`), which already
serves background removal to the node and is to serve this as an additional
mode. OCR material and experiments live in `/b/_ocr`.

The report is the same file in three places:
`/a/rembg-rs/docs/text-removal.md`, `/b/_ocr/text-removal.md`,
`/a/rspoint/docs/research/text-removal.md`. Sources are cloned under
`/b/_ocr/text-removal/`, model weights under `/b/_ocr/models/`, and every number
below was measured on this node (RTX 5070 Ti, ONNX Runtime 1.29, `ort`
2.0.0-rc.12 — the binding `rembg-rs` pins) with the probe in
`/b/_ocr/text-removal/probe/`.

**Recommendation in one paragraph.** Do not build text removal out of
end-to-end scene-text-removal research models: the strong ones (ViTEraser,
CTRNet++, DiffSTR, ConText) are PyTorch-only, large, and erase *every* text in
an image, which is the opposite of what we need — we need to erase *the lines
our OCR found* and leave everything else pixel-identical. Use a mask-constrained
inpainter (LaMa family; MI-GAN as a light fallback), drive it with the OCR
hints we already have, run it per-cluster of line boxes at a crop of each
cluster, and composite **only** the masked pixels. Flat and gradient areas —
which is most of what deck text sits on — are filled exactly by a cheap,
deterministic tier before the model is asked at all. Expose it as a second
task in `rembg-rs` (`POST /api/erase-text`, CLI `erase-text`) with an overlay
mask input, because that is also how editable layers are normally served.

---

## 1. Problem statement, and what "text removal" means for us

Two different tasks share the name:

| Task | What it erases | Who needs it |
|---|---|---|
| **Scene text removal (STR)** | *all* text in a natural image, replacing it with plausible background | privacy protection, dataset anonymisation, research benchmarks (SCUT-EnsText, SCUT-Syn) |
| **Masked inpainting / text erasing** | exactly the region a caller marks | text editing, translation (manga/documents), watermark and label removal |

RS Point needs the second. The caller is not "an image", it is the OCR result:
`ocr::Line { text, x, y, w, h, color, font_size, bold, em_width }` per line,
from oar-ocr (PP-OCRv6 detector + PP-OCRv5 east-Slavic recogniser) in
`/a/rspoint/crates/rspoint-server/src/ocr.rs`. A slide is then built by
`page_slide::content_of` — one absolutely positioned freeform node per line —
and today the background is made by `ocr::erase_text`, which fills each line
box with a horizontal gradient sampled left and right of the box.

Requirements this implies:

1. **Precision over recall.** Removing a logo that shares a line box with text
   is a defect; leaving a glyph is a defect too. The caller's mask is the
   contract: whatever is marked goes, whatever is not marked must come back
   *bit for bit* (real inpainters redraw the whole window, so compositing, not
   prompting, is what keeps the rest intact).
2. **Hints, not guesses.** We know where the text is, its ink colour per line,
   and — with `return_word_box(true)` — per-character boxes. The engine should
   accept hints instead of running its own text detector.
3. **Progressive quality by content.** Deck text usually sits on a flat fill, a
   gradient, a rounded badge or a photo. The first three are solved exactly and
   cheaply without a neural network; only the last needs a model. Paying a
   model for every line is both slower and *worse* than a exact fill on flat
   colour.
4. **Pure Rust preferred.** The node already owns the `ort` binding through
   `rembg-rs`; a Python service would be a second runtime and a second GPU
   consumer. Python is acceptable only as a training/conversion toolchain.
5. **Sane failure.** No model file must mean "gradient fills only" and a note,
   not a broken import.

---

## 2. The landscape

### 2.1 End-to-end scene-text-removal models (the research line)

These take an image (usually with a text mask or a box mask) and *generate* a
text-free image. Reported numbers are on SCUT-EnsText (real pages) unless
stated; PSNR measures image fidelity, the "detection" side measures how much
text a detector still finds afterwards (lower is better).

| Model | Year | Where | Weights | Runtime | Notes |
|---|---|---|---|---|---|
| EnsNet | 2019 | TIP/TPAMI line | GaRNet repo links (Drive) | PyTorch | baseline, 29.5 dB |
| EraseNet | 2020 | TIP | Drive | PyTorch | 32.3 dB, needs its own network code |
| MTRNet++ | 2020 | — | Drive | PyTorch | 32.3 dB |
| **PERT** | 2023 | TIP | Drive | PyTorch | 33.6 dB; region-based, light |
| **GaRNet** | 2022 | ECCV | **HF `naverpapago/garnet`, 49.6 MB, Apache-2.0 code** | PyTorch (traceable) | 34.7 dB; gated attention + ROI generator; trained partly on SCUT-EnsText → card says *non-commercial research only* for those weights |
| **CTRNet / CTRNet++** | 2022/2024 | ECCV / TOMM | GitHub, Apache-2.0 | PyTorch | 35.2 / 35.7 dB; Transformer-CNN hybrid, 160 M params for CTRNet++ |
| **ViTEraser** | AAAI 2024 | — | Drive/Baidu | PyTorch, 192 M params (Base) | 36.3 dB, 37.1 with SegMIM pretraining; SOTA of the one-stage line |
| **DeepEraser** | TMM 2024 | — | **in repo: `deeperaser.pth`, 5.8 MB, MIT** | PyTorch | 1.4 M params, 8 recurrent iterations, **takes a custom stroke mask** — the closest research model to our use case; 36.5 dB with its own mask, ~2.4 FPS on GPU in the paper |
| DiffSTR | 2024 | arXiv | — | Stable Diffusion + ControlNet | 37.3 dB, ~2 FPS, needs a diffusion stack |
| TextDestroyer | 2024 | — | — | diffusion | training-free, explicitly about not leaving recognisable traces |
| **ConText / ConTextV** | 2025 | SII-Ferenas | HF, 1.18 GB `.pt` | PyTorch | in-context text removal *and* segmentation |
| CLEARSTR | ICME 2025 | — | — | DDPM | depth-guided textures |

Takeaways: the research frontier does buy 3–5 dB of PSNR over a generic
inpainter **when there is no reliable text mask**; with a good mask the gap
narrows sharply (GaRNet's own numbers with ground-truth boxes reach 41.4 dB).
None of them ship ONNX; all are Linux/PyTorch research code of varying quality;
most inherit SCUT-EnsText's non-commercial restriction. Two are directly
usable as weights today (`GaRNet`, `DeepEraser`), and `DeepEraser` is
interesting precisely because it takes *our* mask — the path to using it in
Rust would be `torch.onnx.export` of the 1.4 M-param graph (cheap to export,
untested here) and then it is just another mask-in/image-out session.

### 2.2 Mask-constrained inpainting (the practical line)

| Model | Params / size | ONNX available | Inputs / outputs (verified here) | Licence |
|---|---|---|---|---|
| **LaMa** (big-lama, Fourier convolutions) | ~51 M, 208 MB fp32 | **yes, several exports** | `image` f32 [1,3,512,512] 0..1, `mask` f32 [1,1,512,512] 1 = hole, mask applied *inside*; out f32 **0..255** | Apache-2.0 |
| LaMa, OpenCV Zoo 2025-jan export | same weights, 92.6 MB | yes | same; **fails on the CUDA EP** here (quantized `DequantizeLinear`, unsupported type on ORT 1.29) | Apache-2.0 |
| LaMa manga finetune (`mayocream/lama-manga-onnx`) | 207 MB | yes | same, out f32 0..1 | Apache-2.0 |
| LaMa dynamic (`neavo/LaMa-Large-ONNX-FP32`) | 204 MB | yes | `image`/`mask` f32 [1,3,H,W], H,W multiples of 64 | MIT |
| **MI-GAN** (ICCV 2023, mobile) | 28 MB pipeline | **yes** | u8 `image`/`mask` [1,3,H,W], **mask 0 = erase / 255 = keep**; graph does crop-to-bbox, resize-to-512, composite inside → returns the image | MIT |
| MAT, FcF, ZITS, AOT, LDM | 60–400 MB | some | — | IOPaint wraps them |

LaMa is the de-facto standard for "erase this region and leave the rest": it
fills from context without inventing objects, works on 2k images, and is small
enough to run on CPU (though slowly). MI-GAN is 7× smaller and, in our runs,
about as good on text strokes.

### 2.3 Tools and pipelines that already do what we want

| Tool | How it does it | What to take |
|---|---|---|
| **IOPaint** (lama-cleaner, ~22k stars) | LaMa / MI-GAN / MAT / LDM behind a unified `InpaintModel` (crop to mask boxes, pad to a multiple of 8/512, forward, paste only masked pixels) | the crop/pad/paste conventions (`iopaint/model/base.py`), `migan.py` padding rules |
| **koharu** (manga translation, Rust, MIT/Apache) | the closest analogue: OCR on bubbles → masks per line → **tiered fill**: flat colour → Telea → LaMa; then nodes for translations. Pure-Rust Telea port, `Vec`-based mask ops, crop windows with 256 px context | its `stages/inpaint/{flat,telea,windows}.rs` (555/576/222 lines) are directly reusable; its LaMa is libtorch, not ONNX |
| **gemini-dewatermark** (Rust) | LaMa ONNX via `ort` 2.0.0-rc.12 + a rectangular watermark mask | a 300-line reference implementation of exactly our plumbing |
| **crabcrop** (Rust, image service) | `OnnxInpaintProvider`: square window centred on the mask bbox, twice its larger axis, composite only masked pixels | window geometry, load-time probe of the model |
| **studio-worker** (Rust) | LaMa ONNX engine for "remove the object" | same |
| **BallonsTranslator** (Python) | manga text removal with LaMa/AOT finetunes and per-text boxes | the "hints → per-bubble masks" pattern |
| **watermark-remover** (Python) | Florence-2 detections → IOPaint LaMa/MI-GAN, crops per mark, padded | crop-per-mark, backends behind one interface |
| **cleanup.pictures, SnapEdit** ($0.004/img API), Pixelcut, Photoshop Generative Fill, InPaint Web | commercial/generative | what a user compares us against |

Nothing in the list consumes OCR *hints*: they either take pixels a user
brushed, or detect text themselves (and then remove all of it). Our hints
layer — line boxes, ink colour, character boxes — is the differentiating
input, and it is exactly what makes the "remove only what we converted to
editable text" contract possible.

### 2.4 Pure-Rust building blocks

| Piece | Crate / code | State |
|---|---|---|
| ONNX Runtime session | `ort` 2.0.0-rc.12 (rembg-rs pins it for ORT 1.29) · rc.15 (oar-ocr pins it, ORT ≥ 1.31, ships its own binaries) | both work; **rembg-rs must stay on rc.12** while the node has ORT 1.29 |
| LaMa | `lama` 0.5.1 crate, `koharu-models` 0.10.1 | pure Rust **via libtorch**, not ONNX — unusable for us as-is |
| LaMa ONNX | `gemini-dewatermark`, `crabcrop`, `studio-worker` | reference code, none published as a reusable crate |
| Telea / Navier-Stokes inpainting | koharu `stages/inpaint/telea.rs` (MIT, tested against OpenCV) | directly reusable (copy with attribution, or extract to a small crate) |
| PatchMatch inpainting | `rust-motion-inpaint`, `oximedia-restoration` | texture synthesis, useful as a no-model fallback on photos |
| Simple `inpaint` crate 0.1.7 | codeberg, EUPL-1.2 | licence is a blocker for us |
| Morphology / connected components | `imageproc` 0.25 | already a rembg-rs dependency |

---

## 3. Measurements

### 3.1 What was measured

* **Synthetic scenes** (known ground truth): a 1600×900 "slide" (gradient,
  white panel, accent circles, 8 text lines in four styles) and a
  1600×1600 photo (rembg-rs's `dragon.jpg`) with 4 overlaid lines.
* **The real case**: all 16 pages of `/a/rspoint/tmp/LUMO AUTO-GAME.pdf`
  (native 1280×720 JPEGs, `pdfimages -j`), 3–76 OCR lines per page, **891 lines
  / 8 612 character boxes in total**, OCR 51–228 ms per page on CPU.
* Every model: 1 warm-up + N timed runs; crops are merged per cluster of
  nearby line boxes with a context margin, then composited only inside the mask.
* CPU = 4 intra-op threads on a 16-core box; GPU = RTX 5070 Ti, CUDA EP +
  cuDNN 9.

### 3.2 Model IO contracts, verified through `ort` rc.12 / ORT 1.29

| Model | Contract found | Traps |
|---|---|---|
| `lama_fp32.onnx` (Carve) | `image` f32 [1,3,512,512], `mask` f32 [1,1,512,512] → `output` f32 **0..255** | output scale differs per export (0..1 vs 0..255) — detect it, don't assume; fixed 512² input stretches a non-square crop unless it is padded to a square |
| OpenCV-Zoo LaMa | same, 0..255 | **CUDA EP fails**: `DequantizeLinear … Unsupported quantization type` (works on CPU) |
| `lama-manga.onnx` | same, f32 **0..1** | output scale flipped versus Carve |
| `lama-dynamic` (`neavo`) | `image`/`mask` f32 [1,3,H,W], H,W multiple of 64 → `inpainted` f32 0..1 | truly dynamic: no square padding, no stretching |
| `migan_pipeline_v2.onnx` | `image` u8 [1,3,H,W], `mask` u8 [1,1,H,W], **0 = erase, 255 = keep** → `result` u8 [1,3,H,W] | mask polarity is the opposite of LaMa's; the graph crops and composites itself, so pasting must still be restricted to our mask |

Load 0.6–4 s per model (level-3 graph optimisation), MI-GAN 0.8 s. Every
model is a two-input session `(image, mask)` — a single generic
"mask-in/image-out" runner covers all of them, plus DeepEraser if it is
exported.

### 3.3 Erasing the LUMO deck (16 pages, LaMa, all hint modes)

| Mask source | Line boxes | Rounded badge line (page 3) | Visually |
|---|---|---|---|
| `box` — dilated line box (+12 % of h) | gone | gone | clean on all 16 pages; the safest default |
| `chars` — OCR **character** boxes (+2 px, closed 3×) | gone | gone | same, mask ≈ box |
| `stroke` — ink axis inside the line box | gone | gone | same, mask 2× smaller |

The OCR hint itself is the whole solution on this deck. What is left on
"busy" pages is not text but *details that were inside the boxes*: page 7's
phone screen (a mock UI inside a large line box) is smoothed into a dark slab,
page 4's country badges lose their text but keep their frames. That is the
precision/recall tension in §1.1: a character mask is the only way to keep a
frame whose text sits inside it, and `chars` gives that for free.

### 3.4 Flat and gradient fills: exact, cheap, no model

The pages of this deck are full of 1–2 line clusters on a uniform dark
background and on the white content panel. Our deterministic tiers handle them
exactly:

* a **plane fit** per channel over a ring 3–8 px around the hole (median/MAD
  robust) — exact on a flat fill, exact on a linear gradient, and it preserves
  "text on a coloured panel" without a model;
* the model is only asked where the ring is *one smooth surface* but not flat
  (MAD < 20): a badge, a soft vignette, a blurred backdrop.

That is enough for about half of this deck's line clusters; the remainder go
to the model.

### 3.5 Speed (per page, 1280×720, 1–8 crop windows)

| Model / device | Page mean | Per 512² window | Notes |
|---|---|---|---|
| LaMa, **CPU** (4 threads) | **~5.5–6.2 s** | ~0.95–1.05 s | unusable inside an import of 16 pages |
| LaMa, **CUDA** | **~0.99 s** (stroke 0.92 s) | ~0.2 s | GPU memory +~1.5 GB idle, 2.4 GB peak |
| LaMa dynamic, CUDA | ~1.2 s | — | no square padding; slightly slower per window |
| MI-GAN pipeline, CUDA | ~0.85 s | ~0.2 s | 28 MB model |
| LaMa manga finetune, CPU | ~7.4 s | — | no speed gain |
| OCR (oar-ocr, CPU) | 0.05–0.23 s | — | for comparison: the hints are nearly free |

A16-page import therefore costs ~16 s of GPU time with LaMa, ~2.5 min on CPU.
Optimisation levers found: merge windows harder (each window costs a fixed 0.2 s
GPU regardless of size), shrink crops for single-line clusters (a phrase on a
flat panel can use a 256² crop and 3 windows become 1), and skip the model
entirely for the ~half of clusters the flat tier solves.

### 3.6 Correctness traps found the hard way

These are the things that decide whether the output is "clean" or "almost
clean", and none of them shows up in a benchmark table:

1. **Output scale.** Carve's LaMa returns 0..255, the manga exports 0..1.
   Assume 0..1 and the page turns white; assume 0..255 and it turns black.
2. **Square padding.** The 512² exports stretch a non-square crop. Pad to a
   square with clamped edges first (aspect preserved, model sees a real
   neighbourhood).
3. **Mask polarity.** LaMa: 1 = hole. MI-GAN pipeline: 0 = hole.
4. **Composite, don't take the whole window.** Every model re-renders its
   entire window; outside the mask it comes back *plausible, not identical*.
   Copy back only masked pixels; everything else must be the original.
5. **The fill is 2–3 levels off the surface.** Measured mean delta inside the
   hole: LaMa +2.6, MI-GAN −2.5, dynamic LaMa −3.0 (RGB, on a 236/240/250
   panel). On a photo this is invisible; on a flat panel it draws a *ghost of
   the text*, and no amount of model choice fixes it — a ring-based shift (or
   the exact plane fit) does.
6. **Feathering must not blend the original ink back.** Our first version
   feathered the mask edge with the original crop and re-introduced the glyph
   strokes; feather only *outside* the mask, take the hole at full weight.
7. **The ring must be read away from the hole.** Anti-aliased glyph fringes
   sit 1–2 px outside a stroke mask; read the ring at 3–8 px or a flat panel
   measures as "textured" and the flat tier is skipped.
8. **Dark surfaces need a floor, not a blur.** The model fills near-black with
   ~+1 level and a blur of the result carries that haze. On dark surfaces
   replace residue with the darkest decile of unmasked window pixels.
9. **Outline vs stroke.** Post-processing "off-surface" pieces by size alone
   either leaves hairlines or deletes badge frames; restricting removal to the
   band around the OCR boxes and requiring "long and thin, not isolated, not
   square" kept frames and removed letter fragments.
10. **Line boxes are not character boxes.** A large line box swallows art (page
    7's phone screen). Character boxes (`return_word_box`) or an ink-colour
    stroke mask inside the line box avoids it.

Figures: `fig-whynow-input.jpg`, `fig-whynow-rspoint-gradient.jpg` (today's
left/right gradient fill: box-shaped smears, the badge interior painted over),
`fig-whynow-lama.jpg` (the same page with box hints + LaMa + composite: no
text, art intact, badge frame intact), `fig-market-rspoint-gradient.jpg` /
`fig-market-lama.jpg` (a busier page), `fig-synthetic-slide.jpg`,
`fig-synthetic-photo.jpg` (flat-and-photo synthetic scenes before/after),
`fig-models-badge.png` (input, LaMa, MI-GAN, dynamic LaMa on a 1× badge crop at
1:1: LaMa clean, MI-GAN ghosted, dynamic clean), `fig-stroke-mask-residue.png`
and `fig-badge-2pass.png` (the 2-pixel hairline a stroke mask can miss, and the
same window after a second pass).

---

## 4. The suggested algorithm (hints in, clean image out)

```
inputs: image I (RGB), hints H (lines with boxes, ink colours, char boxes,
        optional detector polygons), options (quality tier, model)

1  masks
   M_box   = union of line boxes, dilated max(3 px, 12 % of line height)
   M_chars = union of character boxes (if hints carry them), dilated 2 px,
             then closed 3× so letters of a word join into one band
   mode    = chars if present else box      (a caller may force either)
2  windows
   cluster the lines whose dilated boxes overlap or are within 24 px;
   per cluster: bbox + margin 0.75·h clamped [32, 160] px;
   square-pad where the model needs 512² (LaMa classic) — not for MI-GAN/
   dynamic LaMa
3  per window
   ring   = 3..8 px band around the crop's mask
   (median, MAD) of the ring per channel
   a) MAD < 2 (flat or linear gradient): fill = least-squares plane over the
      ring, evaluated per pixel; never call the model
   b) MAD < 20 (one smooth surface: badge, vignette, blur): model fill,
      then shift by (ring median − fill mean)
   c) otherwise (photo, neon, texture): model fill as it is
   paste: inside mask -> fill; outside -> original bytes
4  refine (only in case b)
   pieces of "off-surface" pixels inside the OCR band that are long and thin
   (aspect < 0.25, length ≥ 5, not isolated) are surface residue:
   bright surface -> local blur colour, dark surface -> darkest-decile colour
5  optional second pass: run steps 2–3 once more on the result with M_box —
   clears the last hairlines a stroke mask missed
outputs: clean image, the mask actually removed, per-window stats
```

Why the tiers matter: on the LUMO deck, tiers (a) and (b) cover most text
clusters and are exact; only tier (c) costs GPU time. On the synthetic photo,
the ring is never smooth, everything goes to the model, and the result is
indistinguishable from the original outside the text.

**Hints contract.** Minimum useful input: line boxes. Adding the line ink
colour lets the engine build a stroke mask (thin, 2× smaller than the box, and
the badge-frame problem disappears). Adding character boxes (already available
from oar-ocr's `return_word_box`) gives the best precision for free. Detector
polygons (`dt_poly`) only help rotated text, which deck pages rarely have.

---

## 5. Where it should live

### 5.1 `rembg-rs`: a second task beside background removal

rembg-rs is already the node's GPU image engine, a single ~1 400-line crate
plus an Axum server, and a 53 MB binary with the `cli`/`server` features. It
already has the pieces this needs:

| Need | rembg-rs today |
|---|---|
| ONNX session with CUDA→CPU fallback, cuDNN preload | `manager.rs::ModelManager` (pinned `ort` rc.12, ORT 1.29) |
| model discovery for `/api/config` | `discover_models` over the models directory |
| multipart upload, auth, format handling, PNG compression | `server/routes.rs` |
| image I/O | `image`, `imageproc` |

The gaps are small: `ModelManager` assumes one input and one output bounded by
"input dimensions from the first input's shape" and a 4-D float output — a
mask-in/image-out model needs a second input, a mask channel, and per-export
scale handling. Nothing wants a fork of the crate; the clean shape is:

* `src/inpaint/model.rs` — `InpaintModel` (kind, input dtype, mask polarity,
  output scale, fixed vs dynamic size) + a generic `run(image, mask)`.
* `src/inpaint/hints.rs` — `LineHint { x, y, w, h, color, chars }` parsing
  from a JSON/multipart side-channel.
* `src/inpaint/masks.rs` — box / chars / stroke masks, dilation, closing.
* `src/inpaint/windows.rs` — clustering, margins, square padding.
* `src/inpaint/fill.rs` — plane fit, ring statistics, harmonisation, refine.
* `src/inpaint/mod.rs` — `erase_text(model, image, hints, options) -> CleanImage`
  orchestrating the algorithm of §4.
* CLI `rembg-rs erase-text --input page.png --output clean.png --hints hints.json
  [--overlay mask.png] --model models/lama_fp32.onnx`, server
  `POST /api/erase-text` (fields: `image`, optional `mask`, optional `hints`
  JSON, `model`, `mode=box|chars|stroke`, `quality=flat|full`, `returnMask`),
  and a `models/` entry for LaMa + MI-GAN in `models/models.rs` with URLs and
  sha256.
* Feature gating: `inpaint` under the existing `cli`/`server` features or its
  own; the library core (`ort`-free parts) testable without a model.

Effort estimate: the probe that produced this report is ~1 400 lines including
all the experiments, its own model handling and diagnostics; the production
slice (masks, windows, fill, orchestration, CLI and server wiring, tests) is
on the order of 700–900 lines plus a JSON schema and hand-written tests with
synthetic images (no model needed for the flat tier; one ignored integration
test for the model path, as the repo already does).

### 5.2 Why not a second process or a Python service

* rspoint's binary pins `oar-ocr` → `ort` **rc.15** (needs ORT ≥ 1.31 and ships
  its own runtime); rembg-rs pins **rc.12** against the node's ORT 1.29. Two
  different `ort` release candidates cannot coexist in one binary, and moving
  either is an upgrade of the other product. Keeping text removal inside
  rembg-rs keeps the version conflict out of rspoint entirely.
* A Python service (IOPaint) would add a CUDA context of its own (1.5–2.5 GB),
  a model download path, a license surface and a second packaging story, for
  the two ONNX files we can already run.
* The only Python *toolchain* worth keeping is TorchScript→ONNX conversion, if
  we later want DeepEraser or GaRNet.

### 5.3 How rspoint would call it

1. `ocr::recognize` already returns `Line`s per page (and `word_boxes` are a
   one-line change away).
2. New `clean_page` step in `import_pdf_ocr` (and the agent's
   `clean_page_background`): POST the page image + the JSON hints to
   `rembg-rs /api/erase-text` and store the returned clean image as the slide
   background. The existing `ocr::erase_text` gradient fill stays as the
   fallback when rembg-rs is not configured — it already is a tier-0 version of
   the same idea.
3. The `Line` struct gains `chars` (from `word_boxes`) so the engine can use
   the precise mask.

`aichaos`'s `flux-2-klein-4b` image edit stays as the "make a *new* clean
background" button — the screenshots show why it is not the same thing: it
regenerated the whole cover (logo moved and cropped). A mask-constrained
inpainter cannot move anything it was not asked to touch, which is the
property an import needs.

### 5.4 Verification plan

* Unit: masks from hints (box/char/stroke), window clustering, plane fit on
  synthetic gradients (exact to ±1 level), ring statistics, refine on synthetic
  outline+stroke images.
* Integration (ignored, needs a model): the LUMO page set — every page must
  come back with no OCR-detectable text inside the hint boxes and ≤1-level
  difference outside them (byte-identical outside the mask is the contract).
* Timing regression: per-page budget with LaMa on CUDA.
* A golden set of "hard pages" (dark neon, badge frames, photo) kept next to
  the test, drawn from the LUMO deck.

---

## 6. Decisions, and what we deliberately do not do

**Decided**

1. Mask-constrained inpainting with OCR hints, not end-to-end STR. The hint
   mask *is* the product requirement ("only the text we converted"), and STR
   models cannot promise it.
2. LaMa as the primary model (quality), MI-GAN as the small/fast fallback
   (28 MB, MIT, competitive on strokes). Optional manga finetunes for
   illustrative decks.
3. Deterministic flat/gradient tier before the model; the model only where the
   surface is not uniform.
4. Crop per cluster of lines, composite only masked pixels.
5. The engine lives in `rembg-rs` as a second task; rspoint hands it hints.

**Not doing (now)**

* Training or converting an STR network. `DeepEraser` is the only one worth a
  spike later (MIT, 5.8 MB, takes our mask); treat it as an optional third
  model behind the same interface.
* Generative fill (flux/Qwen/diffusion inpainting) in the import path: it
  redraws more than asked (the cover screenshot) and costs seconds per page.
* A user-facing brush in rspoint: the OCR hints already give the mask; the
  agent can still fall back to a mask-based endpoint if a page needs manual
  fixing.
* GPU-less production: LaMa on CPU is ~6 s/page here, acceptable only for
  single-page re-dos, so the flat tier must be able to run alone.

---

## 7. Sources

Clones (shallow) of everything below: `/b/_ocr/text-removal/`.

**Inpainting and pipelines**

* LaMa — *Resolution-robust Large Mask Inpainting with Fourier Convolutions*, WACV 2022 —
  https://github.com/advimman/lama · ONNX export https://github.com/Carve-Photos/lama ·
  weights https://huggingface.co/Carve/LaMa-ONNX (Apache-2.0)
* OpenCV Zoo LaMa — https://github.com/opencv/opencv_zoo/tree/main/models/inpainting_lama (92.6 MB export, Apache)
* LaMa dynamic — https://huggingface.co/neavo/LaMa-Large-ONNX-FP32 (MIT)
* LaMa manga ONNX — https://huggingface.co/mayocream/lama-manga-onnx (Apache-2.0)
* MI-GAN — *A Simple Baseline for Image Inpainting on Mobile Devices*, ICCV 2023 —
  https://github.com/Picsart-AI-Research/MI-GAN · ONNX pipeline (28 MB, MIT, 0 = erase)
  https://huggingface.co/andraniksargsyan/migan
* IOPaint — https://github.com/Sanster/IOPaint (`iopaint/model/{lama,mi_gan,base}.py`,
  crop/pad/paste conventions)
* koharu — https://github.com/koharu-rs/koharu (MIT/Apache; Rust Telea
  `crates/koharu-pipeline/src/stages/inpaint/telea.rs`, tiered fill `flat.rs/windows.rs`,
  LaMa via libtorch `crates/koharu-ml/src/lama/`)
* gemini-dewatermark — https://github.com/jimmystridh/gemini-dewatermark (LaMa ONNX via `ort` rc.12)
* crabcrop — https://github.com/dayvson/crabcrop (`src/ai/inpaint.rs`)
* studio-worker — https://github.com/webbertakken/studio-worker (LaMa ONNX engine, PR #42)
* BallonsTranslator — https://github.com/dmMaze/BallonsTranslator · PyModel/watermark-remover
  (https://github.com/PyModel/watermark-remover) — hints→masks, crop per mark
* `lama` crate 0.5.1 / `koharu-models` 0.10.1 (libtorch) —
  https://docs.rs/lama · `rust-motion-inpaint`, `oximedia-restoration` (PatchMatch/Telea in Rust)

**Scene text removal (for contrast and later spikes)**

* EnsNet / EraseNet / MTRNet++ — https://github.com/lcy0604/EraseNet and links therein
* PERT — https://github.com/wangyuxin87/PERT (TIP 2023, weights on Drive)
* GaRNet — ECCV 2022 — https://github.com/naver/garnet · weights
  https://huggingface.co/naverpapago/garnet (49.6 MB; SCUT-EnsText → non-commercial)
* CTRNet / CTRNet++ — https://github.com/lcy0604/CTRNet, https://github.com/lcy0604/CTRNet-plus (TOMM 2024)
* ViTEraser — AAAI 2024 — https://github.com/shannanyinxiang/ViTEraser (192 M params)
* DeepEraser — TMM 2024 — https://github.com/fh2019ustC/DeepEraser (1.4 M params, MIT,
  `deeperaser.pth` 5.8 MB, custom stroke mask)
* DiffSTR — https://arxiv.org/abs/2410.21721 · TextDestroyer — https://arxiv.org/abs/2411.00355
* ConText — https://huggingface.co/SII-Ferenas/ConText (1.18 GB) · CLEARSTR — ICME 2025
  (doi:10.1109/icme59968.2025.11209847)
* Survey of the field — https://github.com/shuyansy/Visual-Text-Processing-survey
* Benchmarks: SCUT-EnsText, SCUT-Syn (text-removal metrics: PSNR/MSSIM and detection
  recall of a text detector on the result)

**Commercial references** — cleanup.pictures (LaMa-based, Pro $5/mo), SnapEdit text
removal API (from $0.004/image), Pixelcut, Adobe Photoshop Generative Fill,
InPaint Web (https://github.com/lxfater/inpaint-web), seika (Flutter, LaMa+MI-GAN via ONNX).

**This repository's context** — `rembg-rs` `src/{manager,rembg,options,result}.rs`,
`src/server/{routes,state,types}.rs`, `web/src/api/client.ts`; rspoint
`crates/rspoint-server/src/{ocr,page_slide,import,file_pages,writer}.rs`,
`docs/plans/79-agent-file-tools-and-image-slides.md` (R-29.12…14, Q-79.1–4).

---

## Appendix A — the probe

`/b/_ocr/text-removal/probe/` (Rust, `ort` rc.12). It is a research tool, not
the proposed implementation, but it exercises every step of §4 against real
weights.

```
inpaint-probe [--cuda] [--models DIR] [--out DIR] [--passes N] [--only SUBSTR]
              [--modes box,stroke,chars] [--hints hints.jsonl --images DIR]
              [--second-pass]
```

* `--passes` synthetic scenes (slide, photo); `--hints/--images` real pages;
  `--modes` mask sources; `--second-pass` the optional clean-up pass.
* prints the model IO contract, the detected output scale, ring statistics
  (`ring: median … mad … plane … trust …`), per-window pieces and timing.
* `probe-ocr/` (`ocr-hints`) runs the rspoint OCR pipeline over images and
  emits `{image,width,height,ms,lines:[{text,x,y,w,h,confidence,color,poly,words}]}`.

## Appendix B — how the probe's pieces map to the proposal

| Probe function | Proposed location |
|---|---|
| `Model::load`, `run_f32/u8`, `describe_io`, scale detection | `src/inpaint/model.rs` |
| `params` / `line parsing` (`Hint`, `HintLine`) | `src/inpaint/hints.rs` |
| `box_mask`, `chars_mask`, `stroke_mask`, `dilate`, `blur(_gray)`, `ink_extent` | `src/inpaint/masks.rs` |
| `windows` | `src/inpaint/windows.rs` |
| `region_stats`, `plane_fit_fill`, `post_process`, `refine_flat` | `src/inpaint/fill.rs` |
| `erase` | `src/inpaint/mod.rs::erase_text` |
| `pages_mode` timing plumbing | tests / benchmark, not shipped |

## Appendix C — figure catalogue

| Figure | What it shows |
|---|---|
| `fig-whynow-input.jpg` | LUMO page 4 ("WHY NOW"), the original |
| `fig-whynow-rspoint-gradient.jpg` | the same page as rspoint's `ocr::erase_text` leaves it: gradient-filled line boxes, the badge interior painted over, slider text smeared |
| `fig-whynow-lama.jpg` | box hints + LaMa + ring harmonisation + composite: no text; neon, slider, mesh and badge frame intact |
| `fig-market-rspoint-gradient.jpg` / `fig-market-lama.jpg` | the busier page 5 before / after the same treatment |
| `fig-synthetic-slide.jpg` | synthetic slide before / after (flat panel exact, title and footer on gradient clean) |
| `fig-synthetic-photo.jpg` | synthetic photo with overlaid text before / after — the case only the model solves |
| `fig-models-badge.png` | 1:1 badge crop: input, LaMa, MI-GAN pipeline, dynamic LaMa — raw fills sit 2–3 levels off the surface (ghosts) until harmonised |
| `fig-stroke-mask-residue.png` | a 2-pixel hairline under a letter that a stroke mask missed |
| `fig-badge-2pass.png` | input, stroke-mask result, same window after the optional second pass |
