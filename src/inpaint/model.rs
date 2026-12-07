//! The inpainting model: an ONNX session that takes an image and a mask.
//!
//! The exports of the same network disagree about the details — the shape of
//! the input, the polarity of the mask, the range of the output — and getting
//! any of them wrong turns the page white or black. So the contract is
//! **detected**, not assumed:
//!
//! | Model | Image | Mask | Output |
//! |---|---|---|---|
//! | LaMa, fixed 512² (Carve, OpenCV Zoo) | f32, 0..1 | f32, 1 = hole | f32, 0..255 |
//! | LaMa, dynamic (neavo) | f32, 0..1 | f32, 1 = hole | f32, 0..1 |
//! | MI-GAN pipeline v2 | u8 | u8, 0 = erase | u8, composited |

use std::path::Path;

use image::imageops::FilterType;
use image::{GrayImage, RgbImage};
use ort::{
    ep,
    session::{
        Session,
        builder::{GraphOptimizationLevel, SessionBuilder},
    },
    value::{Value, ValueType},
};

use crate::error::RembgError;

/// What the model expects and gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
    /// A fixed square input (512×512): the crop is padded to a square, so the
    /// aspect ratio of the page survives.
    SquareFixed,
    /// A dynamic input whose height and width are multiples of 64.
    Dynamic,
    /// A pipeline that takes the image at its own size and composites the
    /// result itself.
    PipelineU8,
}

/// The detected contract of one model file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contract {
    /// The shape of the model.
    pub kind: ModelKind,
    /// The input dtype.
    pub float_input: bool,
    /// The mask polarity: `true` when 1 marks the hole.
    pub mask_is_hole: bool,
    /// The output range: `true` when the output is 0..1 and has to be scaled.
    pub output_is_unit: bool,
}

/// A loaded inpainting model.
pub struct InpaintModel {
    session: Session,
    contract: Contract,
    image_input: String,
    mask_input: String,
    output_name: String,
    /// Detected on the first run: the exports disagree about the output range.
    output_scale: Option<f32>,
}

impl InpaintModel {
    /// Load a model file.
    ///
    /// The CUDA provider is registered before the CPU one, and cuDNN is
    /// opened globally first — the same way the background-removal manager
    /// does it, because some builds of the provider do not list cuDNN as a
    /// dependency and every model would silently run on the CPU.
    pub fn from_file(path: &Path) -> Result<Self, RembgError> {
        if !path.is_file() {
            return Err(RembgError::ModelNotFound(path.display().to_string()));
        }
        crate::manager::ensure_onnxruntime_available()?;

        let mut builder = SessionBuilder::new()?;
        builder = builder
            .with_execution_providers([ep::CUDA::default().build(), ep::CPU::default().build()])
            .map_err(|error| RembgError::OnnxError(error.into()))?;
        builder = builder
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|error| RembgError::OnnxError(error.into()))?;
        builder = builder
            .with_intra_threads(4)
            .map_err(|error| RembgError::OnnxError(error.into()))?;
        let session = builder.commit_from_file(path)?;

        let contract = detect_contract(&session);
        let image_input = session
            .inputs()
            .first()
            .map(|input| input.name().to_string())
            .ok_or_else(|| RembgError::TensorError("the model has no inputs".to_string()))?;
        let mask_input = session
            .inputs()
            .get(1)
            .map(|input| input.name().to_string())
            .ok_or_else(|| RembgError::TensorError("the model has no mask input".to_string()))?;
        let output_name = session
            .outputs()
            .first()
            .map(|output| output.name().to_string())
            .ok_or_else(|| RembgError::TensorError("the model has no outputs".to_string()))?;

        Ok(Self {
            session,
            contract,
            image_input,
            mask_input,
            output_name,
            output_scale: None,
        })
    }

    /// The detected contract.
    pub fn contract(&self) -> Contract {
        self.contract
    }

    /// A human-readable description of the contract, for the logs.
    pub fn describe(&self) -> String {
        let input = if self.contract.float_input {
            "f32"
        } else {
            "u8"
        };
        let polarity = if self.contract.mask_is_hole {
            "1 = hole"
        } else {
            "0 = hole"
        };
        let output = if self.contract.output_is_unit {
            "0..1"
        } else {
            "0..255"
        };
        format!(
            "{input} image, {input} mask ({polarity}), {output} output, {:?}",
            self.contract.kind
        )
    }

    /// Fill the hole of `crop` under `mask` (255 = hole) and return the crop
    /// at its own resolution.
    pub fn inpaint(&mut self, crop: &RgbImage, mask: &GrayImage) -> Result<RgbImage, RembgError> {
        match self.contract.kind {
            ModelKind::SquareFixed => {
                let (width, height) = crop.dimensions();
                let side = width.max(height);
                // Pad to a square with clamped edges, so the resize to the
                // model's square keeps the aspect ratio of the crop.
                let mut padded = RgbImage::new(side, side);
                let mut padded_mask = GrayImage::new(side, side);
                for y in 0..side {
                    for x in 0..side {
                        let (source_x, source_y) = (x.min(width - 1), y.min(height - 1));
                        padded.put_pixel(x, y, *crop.get_pixel(source_x, source_y));
                        padded_mask.put_pixel(
                            x,
                            y,
                            if x < width && y < height {
                                *mask.get_pixel(source_x, source_y)
                            } else {
                                image::Luma([0])
                            },
                        );
                    }
                }
                let image = image::imageops::resize(&padded, 512, 512, FilterType::CatmullRom);
                let mask = image::imageops::resize(&padded_mask, 512, 512, FilterType::Nearest);
                let output = self.run_float(&image, &mask)?;
                let filled = image::imageops::resize(&output, side, side, FilterType::CatmullRom);
                Ok(image::imageops::crop_imm(&filled, 0, 0, width, height).to_image())
            }
            ModelKind::Dynamic => {
                let (width, height) = crop.dimensions();
                let long = width.max(height);
                let scale = if long > 1024 {
                    long as f32 / 1024.0
                } else {
                    1.0
                };
                let small_width = ((width as f32 / scale).round() as u32).max(64);
                let small_height = ((height as f32 / scale).round() as u32).max(64);
                let small = if scale > 1.0 {
                    image::imageops::resize(crop, small_width, small_height, FilterType::CatmullRom)
                } else {
                    crop.clone()
                };
                let small_mask = if scale > 1.0 {
                    image::imageops::resize(mask, small_width, small_height, FilterType::Nearest)
                } else {
                    mask.clone()
                };
                let padded_width = next_multiple(small_width, 64);
                let padded_height = next_multiple(small_height, 64);
                let mut padded = RgbImage::new(padded_width, padded_height);
                let mut padded_mask = GrayImage::new(padded_width, padded_height);
                for y in 0..small_height {
                    for x in 0..small_width {
                        padded.put_pixel(x, y, *small.get_pixel(x, y));
                        padded_mask.put_pixel(x, y, *small_mask.get_pixel(x, y));
                    }
                }
                let output = self.run_float(&padded, &padded_mask)?;
                let filled =
                    image::imageops::crop_imm(&output, 0, 0, small_width, small_height).to_image();
                if scale > 1.0 {
                    Ok(image::imageops::resize(
                        &filled,
                        width,
                        height,
                        FilterType::Lanczos3,
                    ))
                } else {
                    Ok(filled)
                }
            }
            ModelKind::PipelineU8 => {
                let output = self.run_bytes(crop, mask)?;
                let (width, height) = crop.dimensions();
                let plane = (width * height) as usize;
                let mut filled = RgbImage::new(width, height);
                for y in 0..height {
                    for x in 0..width {
                        let index = (y * width + x) as usize;
                        filled.put_pixel(
                            x,
                            y,
                            image::Rgb([
                                output[index],
                                output[plane + index],
                                output[2 * plane + index],
                            ]),
                        );
                    }
                }
                Ok(filled)
            }
        }
    }

    fn run_float(&mut self, image: &RgbImage, mask: &GrayImage) -> Result<RgbImage, RembgError> {
        let (width, height) = image.dimensions();
        let data = to_chw_f32(image);
        let mask_data = mask_chw_f32(mask);
        let (shape, data) = {
            let outputs = self.session.run(ort::inputs![
                self.image_input.as_str() => Value::from_array((data.0.as_slice(), data.1))?,
                self.mask_input.as_str() => Value::from_array((mask_data.0.as_slice(), mask_data.1))?,
            ])?;
            let output = outputs.get(self.output_name.as_str()).ok_or_else(|| {
                RembgError::TensorError("the model returned no output".to_string())
            })?;
            let (shape, data) = output.try_extract_tensor::<f32>()?;
            let shape: Vec<usize> = shape.as_ref().iter().map(|&value| value as usize).collect();
            (shape, data.to_vec())
        };
        let output_width = shape.last().copied().unwrap_or(width as usize);
        let output_height = shape
            .get(shape.len().wrapping_sub(2))
            .copied()
            .unwrap_or(height as usize);
        self.learn_scale(&data);
        let scale = self.output_scale.unwrap_or(255.0);
        let plane = output_width * output_height;
        let mut filled = RgbImage::new(output_width as u32, output_height as u32);
        for y in 0..output_height {
            for x in 0..output_width {
                let index = y * output_width + x;
                let pixel = [
                    (data[index] * scale).round().clamp(0.0, 255.0) as u8,
                    (data[plane + index] * scale).round().clamp(0.0, 255.0) as u8,
                    (data[2 * plane + index] * scale).round().clamp(0.0, 255.0) as u8,
                ];
                filled.put_pixel(x as u32, y as u32, image::Rgb(pixel));
            }
        }
        Ok(filled)
    }

    fn run_bytes(&mut self, image: &RgbImage, mask: &GrayImage) -> Result<Vec<u8>, RembgError> {
        let data = to_chw_u8(image);
        // The pipeline erases where the mask is zero: the polarity is the
        // opposite of LaMa's.
        let mask_data = mask_chw_u8(mask, !self.contract.mask_is_hole);
        let outputs = self.session.run(ort::inputs![
            self.image_input.as_str() => Value::from_array((data.0.as_slice(), data.1))?,
            self.mask_input.as_str() => Value::from_array((mask_data.0.as_slice(), mask_data.1))?,
        ])?;
        let output = outputs
            .get(self.output_name.as_str())
            .ok_or_else(|| RembgError::TensorError("the model returned no output".to_string()))?;
        let (_, data) = output.try_extract_tensor::<u8>()?;
        Ok(data.to_vec())
    }

    /// Detect whether the float output is 0..1 or 0..255.
    fn learn_scale(&mut self, data: &[f32]) {
        if self.output_scale.is_some() {
            return;
        }
        let max = data
            .iter()
            .fold(f32::NEG_INFINITY, |max, value| max.max(*value));
        let min = data
            .iter()
            .fold(f32::INFINITY, |min, value| min.min(*value));
        let scale = if max <= 1.5 { 255.0 } else { 1.0 };
        tracing::info!(min, max, scale, "the model output range was detected");
        self.output_scale = Some(scale);
    }
}

/// Detect the contract of a session from its declared shapes.
fn detect_contract(session: &Session) -> Contract {
    let float_input = matches!(
        session.inputs().first().map(|input| input.dtype()),
        Some(ValueType::Tensor { ty, .. }) if *ty == ort::value::TensorElementType::Float32
    );
    let mask_is_hole = match session.inputs().get(1).map(|input| input.dtype()) {
        Some(ValueType::Tensor { ty, .. }) => *ty == ort::value::TensorElementType::Float32,
        _ => true,
    };
    let fixed = session
        .inputs()
        .first()
        .and_then(|input| match input.dtype() {
            ValueType::Tensor { shape, .. } if shape.len() == 4 => {
                let height = shape[2];
                let width = shape[3];
                Some((width, height))
            }
            _ => None,
        })
        .filter(|(width, height)| *width > 0 && *height > 0);
    let kind = model_kind(float_input, fixed);
    Contract {
        kind,
        float_input,
        mask_is_hole,
        output_is_unit: true,
    }
}

/// The next multiple of `multiple` at or above `value`.
fn next_multiple(value: u32, multiple: u32) -> u32 {
    value.div_ceil(multiple) * multiple
}

/// An image as `f32` in the channel-first layout the models expect.
fn to_chw_f32(image: &RgbImage) -> (Vec<usize>, Vec<f32>) {
    let (width, height) = image.dimensions();
    let mut data = Vec::with_capacity((width * height * 3) as usize);
    for channel in 0..3 {
        for pixel in image.pixels() {
            data.push(f32::from(pixel.0[channel]) / 255.0);
        }
    }
    (vec![1, 3, height as usize, width as usize], data)
}

/// An image as bytes in the channel-first layout.
fn to_chw_u8(image: &RgbImage) -> (Vec<usize>, Vec<u8>) {
    let (width, height) = image.dimensions();
    let mut data = Vec::with_capacity((width * height * 3) as usize);
    for channel in 0..3 {
        for pixel in image.pixels() {
            data.push(pixel.0[channel]);
        }
    }
    (vec![1, 3, height as usize, width as usize], data)
}

/// A mask as `f32`.
fn mask_chw_f32(mask: &GrayImage) -> (Vec<usize>, Vec<f32>) {
    let (width, height) = mask.dimensions();
    (
        vec![1, 1, height as usize, width as usize],
        mask.pixels()
            .map(|pixel| f32::from(pixel.0[0]) / 255.0)
            .collect(),
    )
}

/// A mask as bytes, optionally inverted.
fn mask_chw_u8(mask: &GrayImage, invert: bool) -> (Vec<usize>, Vec<u8>) {
    let (width, height) = mask.dimensions();
    (
        vec![1, 1, height as usize, width as usize],
        mask.pixels()
            .map(|pixel| if invert { 255 - pixel.0[0] } else { pixel.0[0] })
            .collect(),
    )
}

/// The runner of a model: the dtype decides before the shape does.
///
/// MI-GAN is a `u8` pipeline with dynamic shapes; deciding by the shape alone
/// sent it down the `f32` path, and ONNX Runtime refused the tensor. The
/// dynamic LaMa is `f32`, so its dynamic shape still picks [`ModelKind::Dynamic`].
fn model_kind(float_input: bool, fixed: Option<(i64, i64)>) -> ModelKind {
    if !float_input {
        ModelKind::PipelineU8
    } else if fixed.is_some() {
        ModelKind::SquareFixed
    } else {
        ModelKind::Dynamic
    }
}

#[cfg(test)]
mod tests {
    use super::{ModelKind, model_kind, next_multiple};

    #[test]
    fn the_padding_rounds_up_to_the_multiple() {
        assert_eq!(next_multiple(64, 64), 64);
        assert_eq!(next_multiple(65, 64), 128);
        assert_eq!(next_multiple(1, 64), 64);
    }

    #[test]
    fn the_dtype_decides_the_runner_before_the_shape() {
        // MI-GAN: u8 inputs, dynamic shapes — it is still the u8 pipeline.
        assert_eq!(model_kind(false, None), ModelKind::PipelineU8);
        assert_eq!(model_kind(false, Some((512, 512))), ModelKind::PipelineU8);
        // LaMa: f32, fixed square and dynamic shapes.
        assert_eq!(model_kind(true, Some((512, 512))), ModelKind::SquareFixed);
        assert_eq!(model_kind(true, None), ModelKind::Dynamic);
    }
}
