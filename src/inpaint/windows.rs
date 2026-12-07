//! Windows: the parts of the page the model is asked about.
//!
//! A page with fifteen lines of text does not need fifteen model runs. The
//! lines that lie near each other are merged into one window, and the window
//! gets a margin so the model sees the neighbourhood of the hole instead of
//! a strip of pixels.

use crate::inpaint::hints::HintLine;
use crate::inpaint::masks::effective_boxes;

/// A window of the page: `x`, `y`, `width`, `height`.
pub type Window = (u32, u32, u32, u32);

/// Merge the lines into windows and add a margin around each of them.
///
/// * `gap` — how close two lines must be to be merged;
/// * `margin_min`, `margin_max` — the margin around the merged box, as a
///   fraction of its height, clamped to these pixel bounds.
pub fn windows(
    lines: &[HintLine],
    width: u32,
    height: u32,
    gap: i32,
    margin_min: i32,
    margin_max: i32,
) -> Vec<Window> {
    let (width, height) = (width as i32, height as i32);
    // Окно обязано накрывать маску целиком, а окно строится по коробкам
    // символов: коробка строки у распознавателя иногда уже и уже, чем сами
    // символы, и тогда часть текста осталась бы за окном.
    let mut boxes: Vec<(i32, i32, i32, i32)> = lines
        .iter()
        .flat_map(effective_boxes)
        .map(|box_| {
            (
                (box_[0] as i32 - gap).max(0),
                (box_[1] as i32 - gap).max(0),
                (box_[2] as i32 + gap).min(width),
                (box_[3] as i32 + gap).min(height),
            )
        })
        .collect();
    // Merge the boxes that touch, until nothing merges any more.
    loop {
        let mut merged = false;
        'outer: for index in 0..boxes.len() {
            for other in (index + 1)..boxes.len() {
                let (left, right) = (boxes[index], boxes[other]);
                let overlaps = left.0 <= right.2
                    && right.0 <= left.2
                    && left.1 <= right.3
                    && right.1 <= left.3;
                if overlaps {
                    boxes[index] = (
                        left.0.min(right.0),
                        left.1.min(right.1),
                        left.2.max(right.2),
                        left.3.max(right.3),
                    );
                    boxes.remove(other);
                    merged = true;
                    break 'outer;
                }
            }
        }
        if !merged {
            break;
        }
    }
    boxes
        .into_iter()
        .map(|(x0, y0, x1, y1)| {
            let margin = (((y1 - y0) as f32 * 0.75) as i32).clamp(margin_min, margin_max);
            let (x0, y0) = ((x0 - margin).max(0), (y0 - margin).max(0));
            let (x1, y1) = ((x1 + margin).min(width), (y1 + margin).min(height));
            // A window must have some room even for a tiny line, and it must
            // stay inside the page.
            let min_width = 64.min(width);
            let min_height = 64.min(height);
            let (x0, y0) = (x0.min(width - min_width), y0.min(height - min_height));
            let (x1, y1) = (
                x1.max(x0 + min_width).min(width),
                y1.max(y0 + min_height).min(height),
            );
            (
                x0.max(0) as u32,
                y0.max(0) as u32,
                (x1 - x0).max(1) as u32,
                (y1 - y0).max(1) as u32,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::windows;
    use crate::inpaint::hints::HintLine;

    fn line(x: f64, y: f64, w: f64, h: f64) -> HintLine {
        HintLine {
            x,
            y,
            w,
            h,
            ..HintLine::default()
        }
    }

    #[test]
    fn nearby_lines_share_one_window() {
        let lines = vec![line(10.0, 10.0, 100.0, 20.0), line(10.0, 40.0, 100.0, 20.0)];
        let boxes = windows(&lines, 800, 600, 24, 32, 160);
        assert_eq!(boxes.len(), 1);
    }

    #[test]
    fn distant_lines_get_windows_of_their_own() {
        let lines = vec![
            line(10.0, 10.0, 100.0, 20.0),
            line(10.0, 400.0, 100.0, 20.0),
        ];
        let boxes = windows(&lines, 800, 600, 24, 32, 160);
        assert_eq!(boxes.len(), 2);
    }

    #[test]
    fn a_window_stays_inside_the_page() {
        let lines = vec![line(0.0, 0.0, 20.0, 10.0)];
        let boxes = windows(&lines, 100, 80, 24, 32, 160);
        let (x, y, width, height) = boxes[0];
        assert!(x + width <= 100);
        assert!(y + height <= 80);
    }
}
