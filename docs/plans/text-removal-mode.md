# Plan: text removal mode (`erase-text`) in rembg-rs

Status: **implemented (2026-12-07)** — the slices R1–R9 are in the tree:
`src/inpaint/` (hints, masks, windows, fill, model), `POST /api/erase-text`
with `--inpaint-model`, the CLI `erase-text`, and the model entries
(`lama`, `migan` with sha256 in `src/models/models.rs`). Three defects found
by the end-to-end run and fixed: the composite used the line band instead of
the mask (pixels outside the mask changed), the windows were built from the
line box, which the recogniser sometimes returns narrower than the characters
themselves, and the runner was chosen by shape before dtype, so MI-GAN — a
`u8` pipeline with dynamic shapes — was sent down the `f32` path and ONNX
Runtime refused the tensor. Research: [`docs/text-removal.md`](../text-removal.md)
(identical copies: `/b/_ocr/text-removal.md`,
`/a/rspoint/docs/research/text-removal.md`). Probe that produced every number:
`/b/_ocr/text-removal/probe/` (Rust, `ort` rc.12 — the binding this crate pins).
Companion plans: `/a/server/docs/plans/text-removal-engine.md` (node side),
`/a/krasichki/docs/plans/text-removal-gateway.md` (gateway),
`/a/rspoint/docs/plans/80-text-removal-via-krasichki.md` (consumer).

## Why

Background removal answers "which pixels are foreground". Text removal answers
"erase exactly this region and leave everything else bit-for-bit" — a masked
inpainting task. The research concluded that the right shape for RS Point is
**OCR hints → mask → crop windows → inpaint → composite only the masked
pixels**, with a deterministic flat/gradient tier before any model is called.

rembg-rs is where this belongs: it already owns the ONNX session (including the
global cuDNN preload and CUDA→CPU registration), model download, API-key auth,
PNG compression and the HTTP surface, and `/a/server` already runs it as a
resident sidecar (`kind: rembg`) with health checks, permits and TTL unload.

## What exists today (verified 2026-12-07)

| Piece | Where |
|---|---|
| One-input/one-output session, input size from the first input's shape, CUDA→CPU, cuDNN preload, explicit ORT probe | `src/manager.rs` (`ModelManager`) |
| Preprocessing, inference, mask normalisation, alpha application | `src/rembg.rs` |
| Server state, lazily swapped active model, `discover_models` over sibling `.onnx` files | `src/server/state.rs` |
| Routes `/healthz`, `/api/auth/validate`, `/api/remove-bg`, `/api/config`; auth via `X-API-Key` or `Authorization: Bearer` | `src/server/routes.rs`, `src/bin/server.rs` (`--model --host --port --no-build --api-key`) |
| CLI `rembg-rs remove-bg …`, model downloader `download-models` | `src/bin/main.rs`, `src/cli/cli.rs`, `src/models/*` |
| Pinned `ort = "=2.0.0-rc.12"` for ONNX Runtime 1.29 | `Cargo.toml` |

Missing: a two-input (image + mask) session, a typed model list (a LaMa file in
`models/` is currently advertised as a background-removal model), mask
construction from hints, crop windows, the flat/gradient tier, masked-only
compositing, the HTTP/CLI surface for it.

## Decisions

- **D1 — same crate, same binaries, new task.** No new package: a separate
  crate would duplicate session handling, model download, auth and artifacts,
  and would need a new engine, installer and catalog kind in `/a/server`. No
  in-process inference in the node either (that would pull `ort` and the ORT
  dynamic library into `krs` and lose crash isolation).
- **D2 — a separate process per task.** `/a/server` starts one
  `rembg-server` per task with its own `--model` (see the node plan, D1), so
  the two tasks never share GPU memory or a crash. Therefore rembg-rs only
  needs a **mode**: `--mode remove-bg | erase-text` (default `remove-bg`).
  In `erase-text` mode `/api/config` and the model list expose inpainting
  models only and `/api/remove-bg` answers `404`.
- **D3 — a second session type, not a change to `ModelManager`.**
  `src/inpaint/model.rs` owns `InpaintModel`: two inputs, mask polarity,
  output scale and geometry, all detected from the session and verified at
  load:

  | Model | Contract (verified with `ort` rc.12 / ORT 1.29) |
  |---|---|
  | `lama_fp32.onnx` (Carve, Apache-2.0) | `image` f32 [1,3,512,512] 0..1, `mask` f32 [1,1,512,512] (1 = hole) → `output` f32 **0..255**; fixed 512², pad the crop to a square first |
  | OpenCV-Zoo LaMa (92.6 MB) | same contract, 0..255; **fails on the CUDA EP** (`DequantizeLinear`, unsupported quantization type) — CPU only |
  | `lama-manga.onnx` | same inputs, output f32 **0..1** |
  | LaMa dynamic (`neavo`, MIT) | `image`/`mask` f32 [1,3,H,W], H/W multiples of 64, output 0..1 — no square padding |
  | `migan_pipeline_v2.onnx` (28 MB, MIT) | u8 `image`/`mask`, **mask 0 = erase / 255 = keep**; the graph crops and composites itself |

  Detect the output scale and the polarity instead of assuming them; assume
  0..1 and the page turns white, assume 0..255 and it turns black.
- **D4 — masks come from hints.** `hints` JSON (line boxes, optional per-char
  boxes, optional ink colour) or a ready `mask` PNG. Modes: `box` (dilated
  line box), `chars` (per-character boxes + 2 px, closed 3×), `stroke` (ink
  axis inside the line box). Default `chars` when character boxes are present.
- **D5 — tiers before the model.** Per window, measure the ring 3–8 px around
  the mask (median and MAD per channel):
  1. MAD < 2 — flat or linear gradient: least-squares plane over the ring,
     no model call (exact, and this is most deck text);
  2. MAD < 20 — one smooth surface: model fill, then shift by
     (ring median − fill mean);
  3. otherwise — model fill as is.
  The 2–3 level offset of raw fills (LaMa +2.6, MI-GAN −2.5 on a 236/240/250
  panel) is what draws ghost text on flat panels; the ring shift is what
  removes it.
- **D6 — composite only masked pixels.** Every model re-renders its whole
  window; outside the mask the result is plausible, not identical. Copy back
  only masked pixels; everything else stays the original bytes. Feather only
  *outside* the mask (feathering the edge with the original crop brings the
  glyph strokes back).
- **D7 — no preload, no model required.** `quality=flat` must work with no
  inpainting model installed at all; a missing model answers `503` for
  `quality=full`, not a crash. As today, do not preload every model: GPU
  memory is constrained.
- **D8 — `ort` stays pinned** to `=2.0.0-rc.12` (ORT 1.29 on the node). Both
  LaMa families and MI-GAN were verified on it.

## Slices

| # | Slice | Where | Done when |
|---|---|---|---|
| R1 | `InpaintModel`: load, IO contract detection (dtype, shapes, polarity, output scale), `run(image, mask)`, CPU/CUDA | new `src/inpaint/model.rs` | a table-driven test asserts the detected contract for each shipped model file |
| R2 | Masks: `box`, `chars`, `stroke` from hints; dilation, closing, ink-colour axis; `mask` PNG input | new `src/inpaint/masks.rs` | unit tests on synthetic hints produce the expected pixel counts |
| R3 | Windows: cluster nearby line boxes, margin `0.75·h` clamped to 32…160 px, square padding where the model needs it, dynamic padding for the dynamic LaMa | new `src/inpaint/windows.rs` | a 15-line page yields 8 windows, as in the probe |
| R4 | Fill: ring statistics, plane fit, model call, ring shift, dark-surface floor, residue refine, masked-only composite, optional second pass | new `src/inpaint/fill.rs` | on a synthetic flat panel the fill is within ±1 level; outside the mask bytes are identical |
| R5 | Orchestration `erase_text(model, image, hints, options) -> CleanImage` and the `hints` JSON types | new `src/inpaint/mod.rs` | the 16 LUMO pages come back with no text inside the hint boxes and identical bytes outside |
| R6 | Server: `--mode`, `POST /api/erase-text` (fields per the node plan D4), `GET /api/v1/inpaint/models`, results store, auth, error codes, typed model list in `/api/config` | `src/server/*`, `src/bin/server.rs` | `bin/test-api.sh`-style run against the new endpoint; `docs/rest-api.md` and `docs/server.md` updated |
| R7 | CLI: `rembg-rs erase-text --input --output --hints|--mask --model --mode --quality [--second-pass]` | `src/cli/cli.rs`, `src/bin/main.rs` | a page is cleaned from the command line |
| R8 | Models: LaMa (Carve, Apache-2.0) and MI-GAN (MIT) in `src/models/models.rs` + downloader, with sha256; keep `/models/` free of inpainting weights for the `remove-bg` mode | `src/models/*` | `download-models --name lama` works; licences noted in `docs/` |
| R9 | Verification: unit tests without a model (flat tier), one `#[ignore]` integration test with a model over the LUMO pages | tests | `cargo fmt --all -- --check`, `cargo clippy --all-features --all-targets -- -D warnings`, `cargo test --all-features` |

## Order

R1 → R2 → R3 → R4 → R5 → R6/R7 (parallel) → R8 → R9. R2–R4 need no model and
no server, so they can be reviewed as pure functions first.

## Open questions

1. **One process, both tasks?** The node plan recommends two processes (D1
   there). If GPU memory matters more, add `--inpaint-model` to the existing
   server and type the model list instead of the directory.
2. **Which LaMa export ships?** Carve (`lama_fp32.onnx`, 208 MB, CUDA works)
   as the default, MI-GAN as the small fallback, dynamic LaMa for native
   resolution. OpenCV-Zoo's export is CPU-only here.
3. **DeepEraser later?** MIT, 5.8 MB, takes a custom stroke mask — an
   optional third model behind the same interface if a PyTorch→ONNX export
   proves cheap. Not in this plan.
4. **Hint coordinates.** The contract says image pixels; RS Point converts
   from its slide frame. Keep the server ignorant of frames.

## Verification

- Unit: masks, windows, plane fit on synthetic gradients (exact to ±1 level),
  ring statistics, refine on synthetic outline + stroke images, contract
  detection.
- Integration (ignored, needs a model): the LUMO page set — no OCR-detectable
  text inside the hint boxes, byte-identical outside the mask.
- Timing budget: ~1 s per 1280×720 page on CUDA, ~5.5–6 s on CPU (measured
  in the probe); the flat tier must not call the model.
