use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::GenericImageView;
use serde_json::Value;

/// Options controlling the local Ollama Vision Bridge preprocessing.
#[derive(Debug, Clone)]
pub struct VisionRequestOptions {
    pub ollama_endpoint: String,
    pub vision_model: String,
    /// `"low"` caps long edge at 768px (default, ultra-fast); `"high"` caps at 1536px.
    pub detail: String,
    /// Optional crop region `(x, y, width, height)` for zooming in on fine details.
    pub crop: Option<(u32, u32, u32, u32)>,
}

impl Default for VisionRequestOptions {
    fn default() -> Self {
        Self {
            ollama_endpoint: "http://localhost:11434".to_string(),
            vision_model: "qwen2.5vl".to_string(),
            detail: "low".to_string(),
            crop: None,
        }
    }
}

/// Crop (optional), downscale to fit token/latency budget, and encode an image
/// to compact JPEG base64 ready for Ollama `/api/chat`.
pub fn prepare_vision_image_base64(
    path: &Path,
    detail: &str,
    crop: Option<(u32, u32, u32, u32)>,
) -> Result<(String, u32, u32)> {
    let mut img =
        image::open(path).with_context(|| format!("Failed to open image {:?}", path))?;

    if let Some((x, y, w, h)) = crop {
        let (cw, ch) = img.dimensions();
        let cx = x.min(cw.saturating_sub(1));
        let cy = y.min(ch.saturating_sub(1));
        let cw_crop = w.min(cw.saturating_sub(cx)).max(1);
        let ch_crop = h.min(ch.saturating_sub(cy)).max(1);
        img = img.crop_imm(cx, cy, cw_crop, ch_crop);
    }

    let max_edge: u32 = if detail.eq_ignore_ascii_case("high") {
        1536
    } else {
        768
    };
    let (w, h) = img.dimensions();
    if w > max_edge || h > max_edge {
        img = img.resize(max_edge, max_edge, FilterType::Lanczos3);
    }

    let (final_w, final_h) = img.dimensions();
    let rgb = img.to_rgb8();
    let mut jpeg_buf = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(Cursor::new(&mut jpeg_buf), 82);
    encoder.encode(
        rgb.as_raw(),
        rgb.width(),
        rgb.height(),
        image::ExtendedColorType::Rgb8,
    )?;

    let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg_buf);
    Ok((b64, final_w, final_h))
}

/// Local Vision Bridge: routes image understanding to a local Ollama VLM
/// (`$0` API cost) so text-only DeepSeek can inspect images and scanned PDFs.
pub async fn understand_image_via_ollama(
    path: &Path,
    question: &str,
    opts: &VisionRequestOptions,
) -> Result<String> {
    let (b64, w, h) = prepare_vision_image_base64(path, &opts.detail, opts.crop)?;

    let base = opts.ollama_endpoint.trim_end_matches('/');
    let url = format!("{}/api/chat", base);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .context("Failed to create Ollama vision HTTP client")?;

    let body = serde_json::json!({
        "model": opts.vision_model,
        "stream": false,
        "messages": [
            {
                "role": "user",
                "content": question,
                "images": [b64]
            }
        ]
    });

    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .with_context(|| {
            format!(
                "Failed to reach local Ollama vision endpoint '{}' (model '{}'). Make sure Ollama is running locally.",
                url, opts.vision_model
            )
        })?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!(
            "Ollama Vision API error ({}) for model '{}': {}",
            status.as_u16(),
            opts.vision_model,
            text
        );
    }

    let parsed: Value = serde_json::from_str(&text)
        .with_context(|| format!("Failed to parse Ollama vision response: {}", text))?;
    let answer = parsed["message"]["content"]
        .as_str()
        .unwrap_or("")
        .trim();

    Ok(format!(
        "[Ollama Local Vision '{}' ({}x{}, detail={})]\n{}",
        opts.vision_model, w, h, opts.detail, answer
    ))
}
