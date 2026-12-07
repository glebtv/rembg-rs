//! OCR hints: where the text is, in image pixels.
//!
//! The caller knows which text it turned into editable content; the eraser
//! does not detect text and does not guess. A hint is a line box, optionally
//! with the boxes of its characters and the colour of its ink. Coordinates
//! are pixels of the image being erased — the caller converts them from its
//! own frame.

use serde::{Deserialize, Serialize};

/// One line of text, as the recogniser saw it.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HintLine {
    /// What is written. Carried for the caller's convenience; the eraser
    /// never looks at it.
    #[serde(default)]
    pub text: String,
    /// Left edge, in pixels of the image.
    #[serde(default)]
    pub x: f64,
    /// Top edge.
    #[serde(default)]
    pub y: f64,
    /// Width.
    #[serde(default)]
    pub w: f64,
    /// Height.
    #[serde(default)]
    pub h: f64,
    /// Colour of the ink, `#rrggbb`. Used by the stroke mask to separate the
    /// glyphs from the surface around them.
    #[serde(default)]
    pub color: Option<String>,
    /// Boxes of the characters, `[x0, y0, x1, y1]`, in pixels of the image.
    /// The tightest mask comes from these.
    #[serde(default)]
    pub chars: Vec<[f64; 4]>,
    /// Polygon of the line, `[x, y]`. Only rotated text needs it.
    #[serde(default)]
    pub poly: Vec<[f64; 2]>,
}

impl HintLine {
    /// The colour of the ink, parsed. White when the caller did not say.
    pub fn ink(&self) -> [u8; 3] {
        let Some(color) = self.color.as_deref() else {
            return [255, 255, 255];
        };
        parse_hex_color(color)
    }
}

/// All the lines of one image.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hints {
    /// Width of the image the hints belong to, when the caller knows it.
    #[serde(default)]
    pub width: u32,
    /// Height of the image.
    #[serde(default)]
    pub height: u32,
    /// The lines.
    #[serde(default)]
    pub lines: Vec<HintLine>,
}

impl Hints {
    /// Read hints from JSON.
    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|error| format!("hints are not valid JSON: {error}"))
    }

    /// Write hints as JSON.
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|error| format!("hints are not writable: {error}"))
    }

    /// Whether any line carries character boxes: the tightest mask needs them.
    pub fn has_char_boxes(&self) -> bool {
        self.lines.iter().any(|line| !line.chars.is_empty())
    }

    /// The lines that touch the given image size, with coordinates clamped
    /// into it. A hint outside the image would ask for a window that does not
    /// exist.
    pub fn clamped(&self, width: u32, height: u32) -> Vec<HintLine> {
        let max_x = f64::from(width.saturating_sub(1));
        let max_y = f64::from(height.saturating_sub(1));
        self.lines
            .iter()
            .filter_map(|line| {
                let x = line.x.clamp(0.0, max_x);
                let y = line.y.clamp(0.0, max_y);
                let w = line.w.clamp(0.0, max_x - x);
                let h = line.h.clamp(0.0, max_y - y);
                if w <= 0.0 || h <= 0.0 {
                    return None;
                }
                let mut clamped = line.clone();
                clamped.x = x;
                clamped.y = y;
                clamped.w = w;
                clamped.h = h;
                clamped.chars = line
                    .chars
                    .iter()
                    .filter_map(|char| {
                        let cx0 = char[0].clamp(0.0, max_x);
                        let cy0 = char[1].clamp(0.0, max_y);
                        let cx1 = char[2].clamp(cx0, max_x);
                        let cy1 = char[3].clamp(cy0, max_y);
                        if cx1 <= cx0 || cy1 <= cy0 {
                            return None;
                        }
                        Some([cx0, cy0, cx1, cy1])
                    })
                    .collect();
                Some(clamped)
            })
            .collect()
    }
}

/// Parse `#rrggbb` (with or without the hash). Anything else is white.
pub fn parse_hex_color(color: &str) -> [u8; 3] {
    let hex = color.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return [255, 255, 255];
    }
    let channel = |index: usize| u8::from_str_radix(&hex[index..index + 2], 16).unwrap_or(255);
    [channel(0), channel(2), channel(4)]
}

#[cfg(test)]
mod tests {
    use super::Hints;

    const JSON: &str = r##"{
        "width": 1280, "height": 720,
        "lines": [
            {"text": "WHY NOW", "x": 96, "y": 64, "w": 320, "h": 48, "color": "#ffffff",
             "chars": [[96,64,120,112],[120,64,144,112]]}
        ]
    }"##;

    #[test]
    fn reads_lines_with_character_boxes() {
        let hints = Hints::from_json(JSON).expect("hints");
        assert_eq!(hints.lines.len(), 1);
        assert_eq!(hints.lines[0].chars.len(), 2);
        assert!(hints.has_char_boxes());
    }

    #[test]
    fn a_line_without_character_boxes_is_still_a_line() {
        let hints = Hints::from_json(r#"{"lines":[{"x":1,"y":2,"w":3,"h":4}]}"#).expect("hints");
        assert!(!hints.has_char_boxes());
    }

    #[test]
    fn broken_json_is_an_error_with_a_reason() {
        let error = Hints::from_json("{").expect_err("broken");
        assert!(error.contains("JSON"), "{error}");
    }

    #[test]
    fn lines_outside_the_image_are_clamped_or_dropped() {
        let hints = Hints::from_json(
            r#"{"lines":[{"x":-10,"y":-10,"w":30,"h":30},{"x":900,"y":700,"w":10,"h":10}]}"#,
        )
        .expect("hints");
        let clamped = hints.clamped(100, 50);
        assert_eq!(clamped.len(), 1);
        assert_eq!(clamped[0].x, 0.0);
    }
}
