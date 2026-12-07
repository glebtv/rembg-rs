//! Masks: which pixels are to be erased.
//!
//! Three ways to build the mask, all from the same hints:
//!
//! * `box` — the line box, dilated. What a caller gets from OCR boxes alone.
//! * `chars` — the boxes of the characters, joined into a band. The tightest
//!   mask, and the one that leaves a logo or a frame that shares the line box.
//! * `stroke` — the pixels of the glyphs themselves, found inside the line box
//!   by the colour of the ink. Smaller than the box, so the frame of a badge
//!   survives.

use image::{GrayImage, Luma, Rgb, RgbImage};

use crate::inpaint::hints::HintLine;

/// How the mask is built from the hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaskMode {
    /// The line box, dilated.
    Box,
    /// The character boxes, joined.
    #[default]
    Chars,
    /// The ink axis inside the line box.
    Stroke,
}

impl MaskMode {
    /// The name used on the wire and in the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Box => "box",
            Self::Chars => "chars",
            Self::Stroke => "stroke",
        }
    }

    /// Read the name. Unknown names are refused rather than guessed.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "box" => Some(Self::Box),
            "chars" | "characters" => Some(Self::Chars),
            "stroke" => Some(Self::Stroke),
            _ => None,
        }
    }
}

/// The boxes a line really occupies.
///
/// The recogniser gives two shapes: the box of the line and the boxes of its
/// characters. They do not always agree — a detector can return a narrow strip
/// where the characters are wide — and the *characters* are the truth: the
/// mask is built from them, and the windows must cover them.
pub fn effective_boxes(line: &HintLine) -> Vec<[f64; 4]> {
    if line.chars.is_empty() {
        return vec![[line.x, line.y, line.x + line.w, line.y + line.h]];
    }
    line.chars.to_vec()
}

/// Build the mask of the given lines over an image of the given size.
pub fn build_mask(image: &RgbImage, lines: &[HintLine], mode: MaskMode) -> GrayImage {
    match mode {
        MaskMode::Box => box_mask(image, lines, 3),
        MaskMode::Stroke => stroke_mask(image, lines, 2),
        MaskMode::Chars => chars_mask(image, lines, 2),
    }
}

/// The dilated line box of every line.
pub fn box_mask(image: &RgbImage, lines: &[HintLine], pad: i32) -> GrayImage {
    let mut mask = GrayImage::new(image.width(), image.height());
    for line in lines {
        // Anti-aliased fringes and descenders escape a tight OCR box, so the
        // padding grows with the height of the line and never falls below
        // `pad`.
        let padding = pad.max((0.12 * line.h).ceil() as i32);
        fill_rect(
            &mut mask,
            line.x as i32 - padding,
            line.y as i32 - padding,
            (line.x + line.w) as i32 + padding,
            (line.y + line.h) as i32 + padding,
        );
    }
    mask
}

/// The union of the character boxes; the line box where the caller gave none.
pub fn chars_mask(image: &RgbImage, lines: &[HintLine], pad: i32) -> GrayImage {
    let mut mask = GrayImage::new(image.width(), image.height());
    for line in lines {
        if line.chars.is_empty() {
            fill_rect(
                &mut mask,
                line.x as i32 - pad,
                line.y as i32 - pad,
                (line.x + line.w) as i32 + pad,
                (line.y + line.h) as i32 + pad,
            );
            continue;
        }
        for character in &line.chars {
            fill_rect(
                &mut mask,
                character[0] as i32 - pad,
                character[1] as i32 - pad,
                character[2] as i32 + pad,
                character[3] as i32 + pad,
            );
        }
    }
    mask
}

/// The glyphs themselves: inside each padded line box, the pixels that lie on
/// the ink side of the background-to-ink colour axis.
pub fn stroke_mask(image: &RgbImage, lines: &[HintLine], dilate_radius: i32) -> GrayImage {
    let (width, height) = image.dimensions();
    let mut mask = GrayImage::new(width, height);
    for line in lines {
        let padding = (0.12 * line.h).ceil() as i32;
        let (x0, y0, x1, y1) = (
            (line.x as i32 - padding).max(0),
            (line.y as i32 - padding).max(0),
            ((line.x + line.w) as i32 + padding).min(width as i32),
            ((line.y + line.h) as i32 + padding).min(height as i32),
        );
        let ink = line.ink();
        let ink = [f32::from(ink[0]), f32::from(ink[1]), f32::from(ink[2])];
        // The background of the region: the pixels that are far from the ink.
        let mut sum = [0.0f32; 3];
        let mut count = 0.0f32;
        for y in y0..y1 {
            for x in x0..x1 {
                let pixel = image.get_pixel(x as u32, y as u32).0;
                if distance(pixel, ink) > 90.0 {
                    for channel in 0..3 {
                        sum[channel] += f32::from(pixel[channel]);
                    }
                    count += 1.0;
                }
            }
        }
        if count == 0.0 {
            // No background visible: the box is all there is to erase.
            fill_rect(&mut mask, x0, y0, x1, y1);
            continue;
        }
        let background = [sum[0] / count, sum[1] / count, sum[2] / count];
        let axis = [
            ink[0] - background[0],
            ink[1] - background[1],
            ink[2] - background[2],
        ];
        let length = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
        if length < 30.0 * 30.0 {
            // The ink and the background are the same colour: nothing to tell
            // them apart, so the whole box goes.
            fill_rect(&mut mask, x0, y0, x1, y1);
            continue;
        }
        for y in y0..y1 {
            for x in x0..x1 {
                let pixel = image.get_pixel(x as u32, y as u32).0;
                let projection = ((f32::from(pixel[0]) - background[0]) * axis[0]
                    + (f32::from(pixel[1]) - background[1]) * axis[1]
                    + (f32::from(pixel[2]) - background[2]) * axis[2])
                    / length;
                if projection > 0.3 {
                    mask.put_pixel(x as u32, y as u32, Luma([255]));
                }
            }
        }
    }
    dilate(&mask, dilate_radius)
}

/// Paint a rectangle into a mask.
pub fn fill_rect(mask: &mut GrayImage, x0: i32, y0: i32, x1: i32, y1: i32) {
    let (width, height) = (mask.width() as i32, mask.height() as i32);
    for y in y0.max(0)..y1.min(height) {
        for x in x0.max(0)..x1.min(width) {
            mask.put_pixel(x as u32, y as u32, Luma([255]));
        }
    }
}

/// Grow a mask by `radius` pixels.
pub fn dilate(mask: &GrayImage, radius: i32) -> GrayImage {
    if radius <= 0 {
        return mask.clone();
    }
    let (width, height) = (mask.width() as i32, mask.height() as i32);
    let mut horizontal = vec![0u8; (width * height) as usize];
    let mut vertical = vec![0u8; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let mut value = 0u8;
            for delta in -radius..=radius {
                let xx = (x + delta).clamp(0, width - 1);
                value = value.max(mask.get_pixel(xx as u32, y as u32).0[0]);
            }
            horizontal[(y * width + x) as usize] = value;
        }
    }
    for y in 0..height {
        for x in 0..width {
            let mut value = 0u8;
            for delta in -radius..=radius {
                let yy = (y + delta).clamp(0, height - 1);
                value = value.max(horizontal[(yy * width + x) as usize]);
            }
            vertical[(y * width + x) as usize] = value;
        }
    }
    GrayImage::from_raw(width as u32, height as u32, vertical)
        .unwrap_or_else(|| GrayImage::new(width as u32, height as u32))
}

/// Box blur of a grayscale mask.
pub fn blur_gray(mask: &GrayImage, radius: i32) -> GrayImage {
    let (width, height) = (mask.width() as i32, mask.height() as i32);
    let mut temporary = vec![0.0f32; (width * height) as usize];
    let mut blurred = vec![0u8; (width * height) as usize];
    let count = (2 * radius + 1) as f32;
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0f32;
            for delta in -radius..=radius {
                let xx = (x + delta).clamp(0, width - 1);
                sum += f32::from(mask.get_pixel(xx as u32, y as u32).0[0]);
            }
            temporary[(y * width + x) as usize] = sum / count;
        }
    }
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0f32;
            for delta in -radius..=radius {
                let yy = (y + delta).clamp(0, height - 1);
                sum += temporary[(yy * width + x) as usize];
            }
            blurred[(y * width + x) as usize] = (sum / count).round().clamp(0.0, 255.0) as u8;
        }
    }
    GrayImage::from_raw(width as u32, height as u32, blurred)
        .unwrap_or_else(|| GrayImage::new(width as u32, height as u32))
}

/// Box blur of an image, per channel.
pub fn blur(image: &RgbImage, radius: i32) -> RgbImage {
    let (width, height) = (image.width() as i32, image.height() as i32);
    let count = (2 * radius + 1) as f32;
    let mut temporary = vec![[0.0f32; 3]; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0.0f32; 3];
            for delta in -radius..=radius {
                let xx = (x + delta).clamp(0, width - 1);
                let pixel = image.get_pixel(xx as u32, y as u32).0;
                for channel in 0..3 {
                    sum[channel] += f32::from(pixel[channel]);
                }
            }
            temporary[(y * width + x) as usize] = [sum[0] / count, sum[1] / count, sum[2] / count];
        }
    }
    let mut blurred = RgbImage::new(width as u32, height as u32);
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0.0f32; 3];
            for delta in -radius..=radius {
                let yy = (y + delta).clamp(0, height - 1);
                let row = temporary[(yy * width + x) as usize];
                for channel in 0..3 {
                    sum[channel] += row[channel];
                }
            }
            blurred.put_pixel(
                x as u32,
                y as u32,
                Rgb([
                    (sum[0] / count).round().clamp(0.0, 255.0) as u8,
                    (sum[1] / count).round().clamp(0.0, 255.0) as u8,
                    (sum[2] / count).round().clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }
    blurred
}

/// The distance between a pixel and a colour.
pub fn distance(pixel: [u8; 3], other: [f32; 3]) -> f32 {
    ((f32::from(pixel[0]) - other[0]).powi(2)
        + (f32::from(pixel[1]) - other[1]).powi(2)
        + (f32::from(pixel[2]) - other[2]).powi(2))
    .sqrt()
}

#[cfg(test)]
mod tests {
    use super::{MaskMode, blur_gray, build_mask, dilate, fill_rect};
    use crate::inpaint::hints::HintLine;
    use image::{GrayImage, Rgb, RgbImage};

    fn image(width: u32, height: u32) -> RgbImage {
        RgbImage::from_pixel(width, height, Rgb([10, 10, 10]))
    }

    #[test]
    fn the_box_mode_covers_the_line() {
        let lines = vec![HintLine {
            x: 10.0,
            y: 10.0,
            w: 40.0,
            h: 20.0,
            ..HintLine::default()
        }];
        let mask = build_mask(&image(100, 100), &lines, MaskMode::Box);
        assert!(mask.get_pixel(20, 15).0[0] > 0);
        assert_eq!(mask.get_pixel(80, 80).0[0], 0);
    }

    #[test]
    fn the_character_mode_is_tighter_than_the_box() {
        let lines = vec![HintLine {
            x: 10.0,
            y: 10.0,
            w: 80.0,
            h: 20.0,
            chars: vec![[10.0, 10.0, 20.0, 30.0]],
            ..HintLine::default()
        }];
        let box_mask = build_mask(&image(100, 100), &lines, MaskMode::Box);
        let chars = build_mask(&image(100, 100), &lines, MaskMode::Chars);
        let count = |mask: &GrayImage| mask.pixels().filter(|pixel| pixel.0[0] > 0).count();
        assert!(count(&chars) < count(&box_mask));
        assert!(chars.get_pixel(15, 20).0[0] > 0);
        assert_eq!(chars.get_pixel(60, 20).0[0], 0);
    }

    #[test]
    fn dilation_grows_the_mask() {
        let mut mask = GrayImage::new(20, 20);
        fill_rect(&mut mask, 10, 10, 12, 12);
        let grown = dilate(&mask, 2);
        assert!(grown.get_pixel(8, 8).0[0] > 0);
        assert_eq!(grown.get_pixel(2, 2).0[0], 0);
    }

    #[test]
    fn the_blur_of_a_mask_keeps_its_extent() {
        let mut mask = GrayImage::new(20, 20);
        fill_rect(&mut mask, 5, 5, 15, 15);
        let blurred = blur_gray(&mask, 2);
        assert!(blurred.get_pixel(10, 10).0[0] > 0);
        assert_eq!(blurred.get_pixel(0, 0).0[0], 0);
    }

    #[test]
    fn the_stroke_mode_finds_the_glyphs() {
        let mut canvas = image(60, 30);
        for x in 10..20 {
            for y in 10..20 {
                canvas.put_pixel(x, y, Rgb([240, 240, 240]));
            }
        }
        let lines = vec![HintLine {
            x: 5.0,
            y: 5.0,
            w: 30.0,
            h: 20.0,
            color: Some("#ffffff".to_string()),
            ..HintLine::default()
        }];
        let mask = build_mask(&canvas, &lines, MaskMode::Stroke);
        assert!(
            mask.get_pixel(15, 15).0[0] > 0,
            "the glyph is inside the mask"
        );
        assert_eq!(mask.get_pixel(50, 25).0[0], 0, "the background is not");
    }
}
