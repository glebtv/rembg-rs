//! Filling the hole: what goes into the pixels the mask covers.
//!
//! Three tiers, in this order:
//!
//! 1. **A flat or linear surface.** The pixels around the hole (a ring 3 to 8
//!    pixels wide) are one colour or a gradient; a least-squares plane over
//!    the ring reproduces it exactly. No model is called, and the result is
//!    exact rather than plausible.
//! 2. **One smooth surface.** The ring is not flat but it is quiet (a badge,
//!    a vignette, a blurred backdrop). The model fills the hole and the fill
//!    is shifted onto the ring's median — without that shift the fill sits
//!    two or three levels off the surface and draws a ghost of the text.
//! 3. **Texture.** The ring is busy: a photo, neon, a mesh. The model's fill
//!    is used as it is.

use image::{GrayImage, Luma, Rgb, RgbImage};

use crate::inpaint::masks::{blur, blur_gray, dilate, distance};

/// Median and robust spread (MAD × 1.4826) per channel over the selected
/// pixels. Robustness keeps a few anti-aliased fringe pixels from making a
/// flat ring look textured.
pub fn region_stats(image: &RgbImage, select: &dyn Fn(u32, u32) -> bool) -> ([f32; 3], [f32; 3]) {
    let mut channels: [Vec<f32>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (x, y, pixel) in image.enumerate_pixels() {
        if !select(x, y) {
            continue;
        }
        for (channel, values) in channels.iter_mut().enumerate() {
            values.push(f32::from(pixel.0[channel]));
        }
    }
    let mut median = [0.0f32; 3];
    let mut spread = [0.0f32; 3];
    for channel in 0..3 {
        let values = &mut channels[channel];
        if values.is_empty() {
            continue;
        }
        values.sort_by(|left, right| left.total_cmp(right));
        let middle = values[values.len() / 2];
        median[channel] = middle;
        let mut deviations: Vec<f32> = values.iter().map(|value| (value - middle).abs()).collect();
        deviations.sort_by(|left, right| left.total_cmp(right));
        spread[channel] = deviations[deviations.len() / 2] * 1.4826;
    }
    (median, spread)
}

/// The least-squares plane `a + b·x + c·y` per channel over the ring pixels,
/// evaluated at every masked pixel.
pub fn plane_fit_fill(
    image: &RgbImage,
    mask: &GrayImage,
    ring: &dyn Fn(u32, u32) -> bool,
) -> RgbImage {
    let (width, height) = image.dimensions();
    let (center_x, center_y) = (f64::from(width) / 2.0, f64::from(height) / 2.0);
    let scale = f64::from(width.max(height));
    let mut normal = [[0.0f64; 3]; 3];
    let mut right = [[0.0f64; 3]; 3];
    for (x, y, pixel) in image.enumerate_pixels() {
        if !ring(x, y) {
            continue;
        }
        let basis = [
            1.0,
            (f64::from(x) - center_x) / scale,
            (f64::from(y) - center_y) / scale,
        ];
        for row in 0..3 {
            for column in 0..3 {
                normal[row][column] += basis[row] * basis[column];
            }
            for (channel, values) in right.iter_mut().enumerate() {
                values[row] += basis[row] * f64::from(pixel.0[channel]);
            }
        }
    }
    let coefficients: Vec<[f64; 3]> = (0..3)
        .map(|channel| {
            let mut matrix = normal;
            let mut vector = right[channel];
            solve3(&mut matrix, &mut vector)
        })
        .collect();
    let mut filled = image.clone();
    for (x, y, pixel) in mask.enumerate_pixels() {
        if pixel.0[0] == 0 {
            continue;
        }
        let basis = [
            1.0,
            (f64::from(x) - center_x) / scale,
            (f64::from(y) - center_y) / scale,
        ];
        let value = |channel: usize| {
            (coefficients[channel][0]
                + coefficients[channel][1] * basis[1]
                + coefficients[channel][2] * basis[2])
                .round()
                .clamp(0.0, 255.0) as u8
        };
        filled.put_pixel(x, y, Rgb([value(0), value(1), value(2)]));
    }
    filled
}

/// Solve a 3×3 system by Gaussian elimination with partial pivoting.
fn solve3(matrix: &mut [[f64; 3]; 3], vector: &mut [f64; 3]) -> [f64; 3] {
    for column in 0..3 {
        let pivot = (column..3)
            .max_by(|&left, &right| {
                matrix[left][column]
                    .abs()
                    .total_cmp(&matrix[right][column].abs())
            })
            .unwrap_or(column);
        matrix.swap(column, pivot);
        vector.swap(column, pivot);
        let divisor = matrix[column][column];
        if divisor.abs() < 1e-12 {
            continue;
        }
        let head = &mut matrix[column];
        for value in head.iter_mut().skip(column) {
            *value /= divisor;
        }
        vector[column] /= divisor;
        for row in 0..3 {
            if row == column {
                continue;
            }
            let factor = matrix[row][column];
            let head: Vec<f64> = matrix[column].to_vec();
            let tail = &mut matrix[row];
            for (index, value) in tail.iter_mut().enumerate().skip(column) {
                *value -= factor * head[index];
            }
            vector[row] -= factor * vector[column];
        }
    }
    *vector
}

/// The ring around the hole: 3 to 8 pixels away from the mask.
fn ring_of(mask: &GrayImage) -> (GrayImage, GrayImage) {
    (dilate(mask, 8), dilate(mask, 3))
}

/// Harmonise the model's fill with the surface around it.
///
/// * `crop` — the window as it was;
/// * `mask` — the hole inside the window;
/// * `filled` — what the model produced;
/// * `reference_ink` — the colour of the text on the page, used to find the
///   glyph fringes a stroke mask missed.
pub fn post_process(
    crop: &RgbImage,
    mask: &GrayImage,
    filled: &RgbImage,
    reference_ink: [f32; 3],
) -> RgbImage {
    let (outer, inner) = ring_of(mask);
    let ring = |x: u32, y: u32| outer.get_pixel(x, y).0[0] > 0 && inner.get_pixel(x, y).0[0] == 0;
    let hole = |x: u32, y: u32| mask.get_pixel(x, y).0[0] > 0;
    let (background_median, background_spread) = region_stats(crop, &ring);
    let (fill_mean, _) = region_stats(filled, &hole);
    let ring_pixels = (0..crop.height())
        .flat_map(|y| (0..crop.width()).map(move |x| (x, y)))
        .filter(|(x, y)| ring(*x, *y))
        .count();
    if ring_pixels < 8 {
        return filled.clone();
    }
    // The model is trusted only where the ring looks like one surface.
    let plane = background_spread.iter().all(|value| *value < 2.0);
    let trust = !plane && background_spread.iter().all(|value| *value < 20.0);
    // On a flat or linear surface the plane over the ring reproduces the
    // surface exactly, and the model is not needed at all.
    let plane_image = if plane {
        Some(plane_fit_fill(crop, mask, &ring))
    } else {
        None
    };
    let shift = [
        background_median[0] - fill_mean[0],
        background_median[1] - fill_mean[1],
        background_median[2] - fill_mean[2],
    ];
    // Glyphs may still sit in the crop: widen the mask to the ink and let the
    // model fill the whole band when the ring is one surface.
    let widened = if trust {
        let band = blur_gray(&dilate(mask, 7), 4);
        ink_extent(&widen_to_ink(crop, &band, reference_ink), 20, 3)
    } else {
        ink_extent(mask, 6, 2)
    };
    let feather = blur_gray(&widened, 1);
    let mut out = crop.clone();
    for (x, y, pixel) in out.enumerate_pixels_mut() {
        let inside = hole(x, y);
        let alpha = if inside {
            1.0
        } else {
            f32::from(feather.get_pixel(x, y).0[0]) / 255.0
        };
        if alpha <= 0.0 {
            continue;
        }
        let original = crop.get_pixel(x, y).0;
        let source = if let Some(plane_image) = &plane_image {
            let value = plane_image.get_pixel(x, y).0;
            [
                f32::from(value[0]),
                f32::from(value[1]),
                f32::from(value[2]),
            ]
        } else {
            let model = filled.get_pixel(x, y).0;
            [
                f32::from(model[0]) + if trust { shift[0] } else { 0.0 },
                f32::from(model[1]) + if trust { shift[1] } else { 0.0 },
                f32::from(model[2]) + if trust { shift[2] } else { 0.0 },
            ]
        };
        for channel in 0..3 {
            let value = alpha * source[channel] + (1.0 - alpha) * f32::from(original[channel]);
            pixel.0[channel] = value.round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Add to the mask every pixel of the area that stands out against its own
/// blurred neighbourhood and is closer to the ink than to that background:
/// the glyph fringes a stroke mask missed.
pub fn widen_to_ink(image: &RgbImage, area: &GrayImage, ink: [f32; 3]) -> GrayImage {
    let mut mask = area.clone();
    let background = blur(image, 6);
    for (x, y, pixel) in mask.enumerate_pixels_mut() {
        if pixel.0[0] == 0 {
            continue;
        }
        let value = image.get_pixel(x, y).0;
        let around = background.get_pixel(x, y).0;
        let around = [
            f32::from(around[0]),
            f32::from(around[1]),
            f32::from(around[2]),
        ];
        // Local contrast marks a glyph stroke: a pixel standing well clear of
        // its own blurred neighbourhood.
        let contrast = distance(value, around);
        if contrast > 40.0 && distance(value, ink) < distance(value, around) {
            pixel.0[0] = 255;
        }
    }
    dilate(&mask, 2)
}

/// Grow a mask by a step, a number of rounds, keeping only the added pixels
/// that lie within `reach` pixels of the original mask: letters of a word
/// join into one band without the band spilling into the background.
pub fn ink_extent(mask: &GrayImage, reach: i32, rounds: i32) -> GrayImage {
    let original = mask.clone();
    let mut grown = mask.clone();
    for _ in 0..rounds {
        let next_dilated = dilate(&grown, 12);
        let within = dilate(&original, reach);
        let mut next = grown.clone();
        for (x, y, pixel) in next.enumerate_pixels_mut() {
            if next_dilated.get_pixel(x, y).0[0] > 0 && within.get_pixel(x, y).0[0] > 0 {
                pixel.0[0] = 255;
            }
        }
        grown = next;
    }
    grown
}

/// The pieces of the result that still stand out from the surface, restricted
/// to the band around the caller's hints.
///
/// A piece is a leftover glyph when it is long, thin and inside the band;
/// an outline, a divider or a symmetric speck is kept. The replacement is the
/// surface colour: the local blur on a bright surface, the darkest decile of
/// the window on a dark one, where a model fill sits slightly above black.
pub fn refine_flat(
    filled: &RgbImage,
    model_mask: &GrayImage,
    hints: &GrayImage,
    out: &mut RgbImage,
    at: (u32, u32, u32, u32),
) {
    let (x0, y0, width, height) = at;
    let (crop_width, crop_height) = filled.dimensions();
    let band = image::imageops::crop_imm(hints, x0, y0, width, height).to_image();
    let band = blur_gray(&dilate(&band, 10), 6);
    let background = blur(filled, 6);
    let off_surface = |x: u32, y: u32| {
        let value = filled.get_pixel(x, y).0;
        let around = background.get_pixel(x, y).0;
        let around = [
            f32::from(around[0]),
            f32::from(around[1]),
            f32::from(around[2]),
        ];
        distance(value, around) > 36.0
    };
    let mut seen = vec![false; (crop_width * crop_height) as usize];
    let mut remove = vec![false; (crop_width * crop_height) as usize];
    for start_y in 0..crop_height {
        for start_x in 0..crop_width {
            let index = (start_y * crop_width + start_x) as usize;
            if seen[index] || !off_surface(start_x, start_y) {
                continue;
            }
            let mut stack = vec![(start_x, start_y)];
            seen[index] = true;
            let mut piece = Vec::new();
            while let Some((x, y)) = stack.pop() {
                piece.push((x, y));
                for (dx, dy) in [
                    (-1i32, 0i32),
                    (1, 0),
                    (0, -1),
                    (0, 1),
                    (-1, -1),
                    (1, -1),
                    (-1, 1),
                    (1, 1),
                ] {
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= crop_width as i32 || ny >= crop_height as i32 {
                        continue;
                    }
                    let (nx, ny) = (nx as u32, ny as u32);
                    let next = (ny * crop_width + nx) as usize;
                    if !seen[next] && off_surface(nx, ny) {
                        seen[next] = true;
                        stack.push((nx, ny));
                    }
                }
            }
            if piece.len() < 4 {
                continue;
            }
            let mut min_x = u32::MAX;
            let mut min_y = u32::MAX;
            let mut max_x = 0u32;
            let mut max_y = 0u32;
            for (x, y) in &piece {
                min_x = min_x.min(*x);
                min_y = min_y.min(*y);
                max_x = max_x.max(*x);
                max_y = max_y.max(*y);
            }
            let piece_width = max_x - min_x + 1;
            let piece_height = max_y - min_y + 1;
            let long = piece_width.max(piece_height) as f32;
            let square = (piece_width as f32 - piece_height as f32).abs() / long;
            let isolated = piece.len() as f32 <= long * 1.6;
            let center = ((min_x + max_x) / 2, (min_y + max_y) / 2);
            let in_band = band.get_pixel(center.0, center.1).0[0] > 0;
            if in_band && !isolated && long >= 5.0 && square < 0.25 {
                for (x, y) in &piece {
                    remove[(y * crop_width + x) as usize] = true;
                }
            }
        }
    }
    // The surface colour of the patches.
    let mut luminance: Vec<(f32, Rgb<u8>)> = Vec::new();
    for (x, y, pixel) in filled.enumerate_pixels() {
        if model_mask.get_pixel(x, y).0[0] == 0 {
            luminance.push((
                0.299 * f32::from(pixel.0[0])
                    + 0.587 * f32::from(pixel.0[1])
                    + 0.114 * f32::from(pixel.0[2]),
                *pixel,
            ));
        }
    }
    luminance.sort_by(|left, right| left.0.total_cmp(&right.0));
    let floor = if luminance.is_empty() {
        [0.0f32; 3]
    } else {
        let decile = &luminance[..luminance.len().div_ceil(10).max(1)];
        let count = decile.len() as f32;
        let sum = decile.iter().fold([0.0f32; 3], |accumulator, (_, pixel)| {
            [
                accumulator[0] + f32::from(pixel.0[0]),
                accumulator[1] + f32::from(pixel.0[1]),
                accumulator[2] + f32::from(pixel.0[2]),
            ]
        });
        [sum[0] / count, sum[1] / count, sum[2] / count]
    };
    let dark = (floor[0] + floor[1] + floor[2]) / 3.0 < 48.0;
    let mut patched = filled.clone();
    for y in 0..crop_height {
        for x in 0..crop_width {
            if remove[(y * crop_width + x) as usize] {
                let colour = if dark {
                    Rgb([floor[0] as u8, floor[1] as u8, floor[2] as u8])
                } else {
                    *background.get_pixel(x, y)
                };
                patched.put_pixel(x, y, colour);
            }
        }
    }
    // Only the pixels the caller's mask marks are ours to change.
    for y in 0..height {
        for x in 0..width {
            if hints.get_pixel(x0 + x, y0 + y).0[0] > 0 {
                out.put_pixel(x0 + x, y0 + y, *patched.get_pixel(x, y));
            }
        }
    }
}

/// A mask of the whole page that marks the boxes of the lines: the band the
/// refine step is allowed to touch.
pub fn hint_band(width: u32, height: u32, lines: &[crate::inpaint::hints::HintLine]) -> GrayImage {
    let mut band = GrayImage::new(width, height);
    for line in lines {
        let padding = (0.12 * line.h).ceil() as i32;
        crate::inpaint::masks::fill_rect(
            &mut band,
            line.x as i32 - padding,
            line.y as i32 - padding,
            (line.x + line.w) as i32 + padding,
            (line.y + line.h) as i32 + padding,
        );
    }
    band
}

/// The colour of the ink on the page: the mean of the pixels inside the line
/// boxes.
pub fn page_ink(image: &RgbImage, lines: &[crate::inpaint::hints::HintLine]) -> [f32; 3] {
    // Цвет букв берём по коробкам символов: коробка строки может быть уже
    // самих символов.
    let boxes = crate::inpaint::masks::chars_mask(image, lines, 0);
    let mut sum = [0.0f32; 3];
    let mut count = 0.0f32;
    for (x, y, pixel) in image.enumerate_pixels() {
        if boxes.get_pixel(x, y).0[0] == 0 {
            continue;
        }
        for (channel, value) in sum.iter_mut().enumerate() {
            *value += f32::from(pixel.0[channel]);
        }
        count += 1.0;
    }
    if count == 0.0 {
        [0.0; 3]
    } else {
        [sum[0] / count, sum[1] / count, sum[2] / count]
    }
}

/// A mask that marks nothing.
pub fn empty_mask(width: u32, height: u32) -> GrayImage {
    GrayImage::from_pixel(width, height, Luma([0]))
}

#[cfg(test)]
mod tests {
    use super::{plane_fit_fill, post_process, region_stats};
    use crate::inpaint::masks::fill_rect;
    use image::{GrayImage, Rgb, RgbImage};

    #[test]
    fn a_flat_ring_is_recognised() {
        let image = RgbImage::from_pixel(40, 40, Rgb([120, 130, 140]));
        let (median, spread) = region_stats(&image, &|_, _| true);
        assert_eq!(median[0], 120.0);
        assert!(spread.iter().all(|value| *value < 1.0));
    }

    #[test]
    fn the_plane_fit_reproduces_a_gradient() {
        let mut image = RgbImage::from_pixel(40, 40, Rgb([0, 0, 0]));
        for y in 0..40u32 {
            for x in 0..40u32 {
                image.put_pixel(x, y, Rgb([x as u8, 0, 0]));
            }
        }
        let mut mask = GrayImage::new(40, 40);
        fill_rect(&mut mask, 10, 10, 30, 30);
        let filled = plane_fit_fill(&image, &mask, &|x, y| {
            (!(8..=31).contains(&x) || !(8..=31).contains(&y))
                && (!(9..=30).contains(&x) || !(9..=30).contains(&y))
        });
        let inside = filled.get_pixel(20, 20).0[0];
        assert!((i32::from(inside) - 20).abs() <= 2, "got {inside}");
    }

    #[test]
    fn a_flat_fill_leaves_no_ghost() {
        // A dark panel with a light "word" in it.
        let mut crop = RgbImage::from_pixel(60, 30, Rgb([20, 20, 24]));
        for x in 20..40 {
            for y in 10..20 {
                crop.put_pixel(x, y, Rgb([220, 220, 220]));
            }
        }
        let mut mask = GrayImage::new(60, 30);
        fill_rect(&mut mask, 18, 8, 42, 22);
        let filled = crop.clone();
        let out = post_process(&crop, &mask, &filled, [220.0, 220.0, 220.0]);
        let centre = out.get_pixel(30, 15).0;
        assert!(centre[0] < 40, "the glyph is still there: {centre:?}");
    }
}
