//! Removing text from a page: hints in, a clean image out.
//!
//! The pipeline is the one the research settled on
//! (`docs/text-removal.md`):
//!
//! 1. the hints become a mask — the line boxes, the character boxes or the
//!    ink strokes;
//! 2. the lines are grouped into windows, and the window gets a margin so
//!    the model sees the neighbourhood of the hole;
//! 3. every window is filled: a flat or linear surface is reproduced exactly
//!    by a plane over the ring around the hole (no model at all), a quiet
//!    surface is filled by the model and harmonised with the ring, a busy one
//!    is filled by the model as it is;
//! 4. only the pixels of the mask are replaced — everything else stays the
//!    original, byte for byte.

pub mod fill;
pub mod hints;
pub mod masks;
pub mod model;
pub mod windows;

use std::time::Instant;

use image::{GrayImage, RgbImage};

use crate::error::RembgError;
use crate::inpaint::fill::{page_ink, plane_fit_fill, post_process, refine_flat};
use crate::inpaint::hints::Hints;
use crate::inpaint::masks::{MaskMode, build_mask};
use crate::inpaint::model::InpaintModel;
use crate::inpaint::windows::windows;

/// How much work the eraser does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    /// Only the deterministic fill: flat and gradient surfaces are repaired
    /// exactly, and nothing else is touched. Works without a model.
    Flat,
    /// The deterministic fill plus the model for the windows that need it.
    #[default]
    Full,
}

impl Quality {
    /// The name used on the wire and in the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Full => "full",
        }
    }

    /// Read the name. Unknown names are refused rather than guessed.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "flat" => Some(Self::Flat),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// What the caller asks for.
#[derive(Debug, Clone, Default)]
pub struct EraseOptions {
    /// How the mask is built.
    pub mode: MaskMode,
    /// How much work is done.
    pub quality: Quality,
    /// A second pass over the same mask: the model sees the already cleaned
    /// page, so only the hairlines a stroke mask missed are left.
    pub second_pass: bool,
}

/// What the eraser produced.
#[derive(Debug)]
pub struct EraseResult {
    /// The clean image.
    pub image: RgbImage,
    /// The mask that was erased.
    pub mask: GrayImage,
    /// How many windows were processed.
    pub windows: usize,
    /// How many times the model was called.
    pub model_calls: usize,
    /// How long it took.
    pub elapsed_ms: u128,
}

/// Erase the text the hints point at.
///
/// The model is optional: with [`Quality::Flat`] only the deterministic fill
/// runs, and a page whose text sits on flat surfaces is cleaned exactly.
pub fn erase_text(
    model: Option<&mut InpaintModel>,
    image: &RgbImage,
    hints: &Hints,
    options: &EraseOptions,
) -> Result<EraseResult, RembgError> {
    let started = Instant::now();
    let (width, height) = image.dimensions();
    let lines = hints.clamped(width, height);
    let mut model = model;
    let mut result = EraseResult {
        image: image.clone(),
        mask: fill::empty_mask(width, height),
        windows: 0,
        model_calls: 0,
        elapsed_ms: 0,
    };
    if lines.is_empty() {
        result.elapsed_ms = started.elapsed().as_millis();
        return Ok(result);
    }
    let mask = build_mask(image, &lines, options.mode);
    result.mask = mask.clone();

    let mut out = image.clone();
    let (cleaned, calls) = run_pass(&mut model, image, &lines, &mask, &out, options.quality)?;
    out = cleaned;
    result.model_calls += calls;

    if options.second_pass {
        // The second pass works on the same mask: the model sees the cleaned
        // page, so what is left is only what the first pass missed.
        let second_mask = build_mask(image, &lines, MaskMode::Box);
        let (cleaned, calls) = run_pass(
            &mut model,
            &out,
            &lines,
            &second_mask,
            &out,
            options.quality,
        )?;
        out = cleaned;
        result.model_calls += calls;
    }

    result.image = out;
    result.windows = windows(&lines, width, height, 24, 32, 160).len();
    result.elapsed_ms = started.elapsed().as_millis();
    Ok(result)
}

/// One pass over the windows of the page.
fn run_pass(
    model: &mut Option<&mut InpaintModel>,
    image: &RgbImage,
    lines: &[hints::HintLine],
    mask: &GrayImage,
    out: &RgbImage,
    quality: Quality,
) -> Result<(RgbImage, usize), RembgError> {
    let (width, height) = image.dimensions();
    let ink = page_ink(image, lines);
    let mut result = out.clone();
    let mut calls = 0usize;

    for (x, y, window_width, window_height) in windows(lines, width, height, 24, 32, 160) {
        let crop = image::imageops::crop_imm(image, x, y, window_width, window_height).to_image();
        let window_mask =
            image::imageops::crop_imm(mask, x, y, window_width, window_height).to_image();
        if window_mask.pixels().all(|pixel| pixel.0[0] == 0) {
            continue;
        }
        // The ring around the hole decides what the window needs.
        let (outer, inner) = (
            masks::dilate(&window_mask, 8),
            masks::dilate(&window_mask, 3),
        );
        let ring =
            |x: u32, y: u32| outer.get_pixel(x, y).0[0] > 0 && inner.get_pixel(x, y).0[0] == 0;
        let (_, spread) = fill::region_stats(&crop, &ring);
        let flat = spread.iter().all(|value| *value < 2.0);

        let filled = if flat {
            // A flat or linear surface: the plane over the ring reproduces it
            // exactly, and no model is needed.
            plane_fit_fill(&crop, &window_mask, &ring)
        } else {
            if quality == Quality::Flat {
                // The caller asked for the deterministic fill only: this
                // window is left as it is.
                continue;
            }
            let Some(model) = model.as_mut() else {
                return Err(RembgError::InvalidInput(
                    "the page needs the model, but none was given".to_string(),
                ));
            };
            calls += 1;
            model.inpaint(&crop, &window_mask)?
        };

        let harmonised = post_process(&crop, &window_mask, &filled, ink);
        // Only the pixels of the mask are replaced.
        let mut patched = crop.clone();
        for row in 0..window_height {
            for column in 0..window_width {
                if window_mask.get_pixel(column, row).0[0] > 0 {
                    patched.put_pixel(column, row, *harmonised.get_pixel(column, row));
                }
            }
        }
        // Остатки чистятся только внутри маски: за её пределами страница
        // остаётся исходной, пиксель в пиксель.
        refine_flat(
            &patched,
            &window_mask,
            mask,
            &mut result,
            (x, y, window_width, window_height),
        );
    }
    Ok((result, calls))
}

#[cfg(test)]
mod tests {
    use super::{EraseOptions, MaskMode, Quality, erase_text};
    use crate::inpaint::hints::{HintLine, Hints};
    use image::{Rgb, RgbImage};

    fn page_with_text() -> (RgbImage, Hints) {
        let mut page = RgbImage::from_pixel(120, 60, Rgb([240, 240, 245]));
        for x in 20..80 {
            for y in 20..40 {
                page.put_pixel(x, y, Rgb([10, 10, 10]));
            }
        }
        let hints = Hints {
            width: 120,
            height: 60,
            lines: vec![HintLine {
                x: 20.0,
                y: 20.0,
                w: 60.0,
                h: 20.0,
                ..HintLine::default()
            }],
        };
        (page, hints)
    }

    #[test]
    fn a_flat_page_is_cleaned_without_a_model() {
        let (page, hints) = page_with_text();
        let result = erase_text(None, &page, &hints, &EraseOptions::default()).expect("erase");
        assert_eq!(result.model_calls, 0);
        let inside = result.image.get_pixel(50, 30).0;
        assert!(inside[0] > 200, "the text is still there: {inside:?}");
    }

    #[test]
    fn the_pixels_outside_the_mask_are_untouched() {
        let (page, hints) = page_with_text();
        let result = erase_text(None, &page, &hints, &EraseOptions::default()).expect("erase");
        assert_eq!(result.image.get_pixel(5, 5).0, page.get_pixel(5, 5).0);
        assert_eq!(result.image.get_pixel(110, 55).0, page.get_pixel(110, 55).0);
    }

    #[test]
    fn without_hints_the_page_is_untouched() {
        let (page, _) = page_with_text();
        let result =
            erase_text(None, &page, &Hints::default(), &EraseOptions::default()).expect("erase");
        assert_eq!(result.image.as_raw(), page.as_raw());
    }

    #[test]
    fn the_flat_quality_keeps_the_model_away() {
        let (page, hints) = page_with_text();
        let options = EraseOptions {
            mode: MaskMode::Box,
            quality: Quality::Flat,
            second_pass: false,
        };
        let result = erase_text(None, &page, &hints, &options).expect("erase");
        assert_eq!(result.model_calls, 0);
    }
}
