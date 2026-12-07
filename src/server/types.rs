use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    pub model_path: PathBuf,
    pub host: String,
    pub port: u16,
    pub auth_required: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveBgRequest {
    pub model: Option<String>,
    pub threshold: Option<u8>,
    pub binary: Option<bool>,
    pub sticker: Option<bool>,
    pub compress: Option<bool>,
    pub format: Option<String>,
    pub include_mask: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveBgResponse {
    pub image_data: String,
    pub image_format: String,
    pub filename: String,
    pub mask_data: Option<String>,
    pub mask_format: Option<String>,
    pub mask_filename: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EraseTextRequest {
    pub mode: Option<String>,
    pub quality: Option<String>,
    pub second_pass: Option<bool>,
    pub format: Option<String>,
    pub include_mask: Option<bool>,
    pub compress: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EraseTextResponse {
    pub image_data: String,
    pub image_format: String,
    pub filename: String,
    pub mask_data: Option<String>,
    pub mask_format: Option<String>,
    pub mask_filename: Option<String>,
    pub windows: usize,
    pub model_calls: usize,
    pub elapsed_ms: u128,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigResponse {
    pub model_path: String,
    pub default_model: String,
    pub models: Vec<ModelResponse>,
    pub host: String,
    pub port: u16,
    pub auth_required: bool,
    /// The inpainting model of this server, when it was started with one.
    pub inpaint_model: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelResponse {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorResponse {
    pub error: String,
    pub message: String,
}
