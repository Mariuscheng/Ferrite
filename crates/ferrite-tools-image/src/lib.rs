pub mod vision;

use std::fs;
use std::io::BufWriter;
use std::path::Path;

use anyhow::{Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat, Rgba, RgbaImage};
use imageproc::drawing::draw_filled_rect_mut;
use imageproc::rect::Rect;
use serde_json::Value;

pub use vision::{prepare_vision_image_base64, understand_image_via_ollama, VisionRequestOptions};

/// Parse a hex color string like `#RRGGBB` or `#RRGGBBAA` into `Rgba<u8>`.
pub fn parse_hex_color(hex: &str) -> Rgba<u8> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() == 6 {
        let r = u8::from_str_radix(&clean[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&clean[2..4], 16).unwrap_or(0);
        let b = u8::from_str_radix(&clean[4..6], 16).unwrap_or(0);
        return Rgba([r, g, b, 255]);
    }
    if clean.len() == 8 {
        let r = u8::from_str_radix(&clean[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&clean[2..4], 16).unwrap_or(0);
        let b = u8::from_str_radix(&clean[4..6], 16).unwrap_or(0);
        let a = u8::from_str_radix(&clean[6..8], 16).unwrap_or(255);
        return Rgba([r, g, b, a]);
    }
    Rgba([255, 0, 0, 255])
}

/// Inspect image metadata locally with zero Vision API tokens.
pub fn inspect_image(path: &Path, display_path: &str) -> Result<String> {
    let meta = fs::metadata(path)
        .with_context(|| format!("Failed to stat image '{}'", display_path))?;
    let format = ImageFormat::from_path(path).ok();
    let img = image::open(path)
        .with_context(|| format!("Failed to decode image '{}'", display_path))?;
    let (w, h) = img.dimensions();

    // Sample up to 64x64 pixels for average color estimate (fast, O(1)).
    let thumb = img.thumbnail_exact(16.min(w.max(1)), 16.min(h.max(1))).to_rgba8();
    let (mut r_sum, mut g_sum, mut b_sum, mut count) = (0u64, 0u64, 0u64, 0u64);
    for p in thumb.pixels() {
        r_sum += p[0] as u64;
        g_sum += p[1] as u64;
        b_sum += p[2] as u64;
        count += 1;
    }
    let avg_hex = format!(
        "#{:02X}{:02X}{:02X}",
        r_sum.checked_div(count).unwrap_or(0) as u8,
        g_sum.checked_div(count).unwrap_or(0) as u8,
        b_sum.checked_div(count).unwrap_or(0) as u8
    );

    let ratio = if h > 0 { w as f64 / h as f64 } else { 0.0 };

    Ok(format!(
        "# Image Inspect: {}\n\
         - Dimensions: {} x {} px (aspect {:.2}:1)\n\
         - Format: {:?}\n\
         - Color Type: {:?}\n\
         - File Size: {} bytes ({:.1} KB)\n\
         - Average Color: {}\n",
        display_path,
        w,
        h,
        ratio,
        format,
        img.color(),
        meta.len(),
        meta.len() as f64 / 1024.0,
        avg_hex
    ))
}

/// Apply an ordered list of local deterministic image edits in memory.
pub fn apply_ops(mut img: DynamicImage, ops: &[Value]) -> Result<DynamicImage> {
    for op_val in ops {
        let op = op_val["op"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_lowercase();
        match op.as_str() {
            "resize" => {
                let (cur_w, cur_h) = img.dimensions();
                if let Some(scale) = op_val["scale"].as_f64() {
                    let nw = ((cur_w as f64) * scale).round().max(1.0) as u32;
                    let nh = ((cur_h as f64) * scale).round().max(1.0) as u32;
                    img = img.resize_exact(nw, nh, FilterType::Lanczos3);
                } else {
                    let keep_aspect = op_val["keep_aspect"].as_bool().unwrap_or(true);
                    let target_w = op_val["width"].as_u64().map(|v| v as u32);
                    let target_h = op_val["height"].as_u64().map(|v| v as u32);
                    match (target_w, target_h) {
                        (Some(w), Some(h)) if keep_aspect => {
                            img = img.resize(w.max(1), h.max(1), FilterType::Lanczos3);
                        }
                        (Some(w), Some(h)) => {
                            img = img.resize_exact(w.max(1), h.max(1), FilterType::Lanczos3);
                        }
                        (Some(w), None) => {
                            let nh = ((cur_h as f64) * (w as f64 / cur_w.max(1) as f64))
                                .round()
                                .max(1.0) as u32;
                            img = img.resize_exact(w.max(1), nh, FilterType::Lanczos3);
                        }
                        (None, Some(h)) => {
                            let nw = ((cur_w as f64) * (h as f64 / cur_h.max(1) as f64))
                                .round()
                                .max(1.0) as u32;
                            img = img.resize_exact(nw, h.max(1), FilterType::Lanczos3);
                        }
                        (None, None) => {
                            anyhow::bail!("resize op requires `width`, `height`, or `scale`");
                        }
                    }
                }
            }
            "crop" => {
                let (cur_w, cur_h) = img.dimensions();
                let x = op_val["x"].as_u64().unwrap_or(0) as u32;
                let y = op_val["y"].as_u64().unwrap_or(0) as u32;
                let w = op_val["width"]
                    .as_u64()
                    .map(|v| v as u32)
                    .unwrap_or_else(|| cur_w.saturating_sub(x));
                let h = op_val["height"]
                    .as_u64()
                    .map(|v| v as u32)
                    .unwrap_or_else(|| cur_h.saturating_sub(y));
                let x = x.min(cur_w.saturating_sub(1));
                let y = y.min(cur_h.saturating_sub(1));
                let w = w.min(cur_w.saturating_sub(x)).max(1);
                let h = h.min(cur_h.saturating_sub(y)).max(1);
                img = img.crop_imm(x, y, w, h);
            }
            "rotate" => {
                let deg = op_val["degrees"].as_i64().unwrap_or(90).rem_euclid(360);
                img = match deg {
                    90 => img.rotate90(),
                    180 => img.rotate180(),
                    270 => img.rotate270(),
                    0 => img,
                    other => anyhow::bail!(
                        "rotate op supports 90, 180, or 270 degrees (got {})",
                        other
                    ),
                };
            }
            "flip" => {
                let dir = op_val["direction"]
                    .as_str()
                    .unwrap_or("horizontal")
                    .to_lowercase();
                img = match dir.as_str() {
                    "h" | "horizontal" => img.fliph(),
                    "v" | "vertical" => img.flipv(),
                    other => anyhow::bail!("Unknown flip direction '{}'", other),
                };
            }
            "adjust" => {
                if let Some(b) = op_val["brightness"].as_i64() {
                    img = img.brighten(b as i32);
                }
                if let Some(c) = op_val["contrast"].as_f64() {
                    img = img.adjust_contrast(c as f32);
                }
                if let Some(h) = op_val["huerotate"].as_i64() {
                    img = img.huerotate(h as i32);
                }
                if let Some(sigma) = op_val["blur"].as_f64().filter(|&s| s > 0.0) {
                    img = img.blur(sigma as f32);
                }
                if let Some(sigma) = op_val["sharpen"].as_f64().filter(|&s| s > 0.0) {
                    let threshold = op_val["threshold"].as_i64().unwrap_or(5) as i32;
                    img = img.unsharpen(sigma as f32, threshold);
                }
                if op_val["grayscale"].as_bool().unwrap_or(false) {
                    img = img.grayscale();
                }
                if op_val["invert"].as_bool().unwrap_or(false) {
                    img.invert();
                }
            }
            "pad" => {
                let top = op_val["top"].as_u64().unwrap_or(0) as u32;
                let bottom = op_val["bottom"].as_u64().unwrap_or(0) as u32;
                let left = op_val["left"].as_u64().unwrap_or(0) as u32;
                let right = op_val["right"].as_u64().unwrap_or(0) as u32;
                let color = parse_hex_color(op_val["color"].as_str().unwrap_or("#FFFFFF"));
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                let mut canvas = RgbaImage::from_pixel(w + left + right, h + top + bottom, color);
                image::imageops::overlay(&mut canvas, &rgba, left as i64, top as i64);
                img = DynamicImage::ImageRgba8(canvas);
            }
            other => anyhow::bail!(
                "Unsupported image op '{}'. Supported: resize, crop, rotate, flip, adjust, pad",
                other
            ),
        }
    }
    Ok(img)
}

/// Save a `DynamicImage` honoring output extension and optional JPEG quality (1..=100).
pub fn save_image(img: &DynamicImage, output_path: &Path, quality: Option<u8>) -> Result<u64> {
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let ext = output_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_lowercase();

    if ext == "jpg" || ext == "jpeg" {
        let q = quality.unwrap_or(85).clamp(1, 100);
        let file = fs::File::create(output_path)?;
        let writer = BufWriter::new(file);
        let mut encoder = JpegEncoder::new_with_quality(writer, q);
        let rgb = img.to_rgb8();
        encoder.encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )?;
    } else {
        img.save(output_path)
            .with_context(|| format!("Failed to save image {:?}", output_path))?;
    }

    Ok(fs::metadata(output_path).map(|m| m.len()).unwrap_or(0))
}

/// Load `input`, apply an ordered list of local edits, and save to `output`.
pub fn edit_image(
    input_path: &Path,
    output_path: &Path,
    display_output: &str,
    ops: &[Value],
    quality: Option<u8>,
) -> Result<String> {
    let img = image::open(input_path)
        .with_context(|| format!("Failed to open image {:?}", input_path))?;
    let (old_w, old_h) = img.dimensions();
    let edited = apply_ops(img, ops)?;
    let (new_w, new_h) = edited.dimensions();
    let bytes = save_image(&edited, output_path, quality)?;

    Ok(format!(
        "Saved edited image '{}' ({}x{} -> {}x{}, {} ops, {} bytes)",
        display_output,
        old_w,
        old_h,
        new_w,
        new_h,
        ops.len(),
        bytes
    ))
}

/// Overlay a watermark/logo onto a base image with position and opacity.
pub fn overlay_image(
    base_path: &Path,
    overlay_path: &Path,
    output_path: &Path,
    display_output: &str,
    args: &Value,
) -> Result<String> {
    let mut base = image::open(base_path)
        .with_context(|| format!("Failed to open base image {:?}", base_path))?
        .to_rgba8();
    let mut ov = image::open(overlay_path)
        .with_context(|| format!("Failed to open overlay image {:?}", overlay_path))?;

    if let Some(scale) = args["scale"].as_f64().filter(|&s| s > 0.0 && s != 1.0) {
        let (ow, oh) = ov.dimensions();
        ov = ov.resize_exact(
            ((ow as f64) * scale).round().max(1.0) as u32,
            ((oh as f64) * scale).round().max(1.0) as u32,
            FilterType::Lanczos3,
        );
    }

    let mut ov_rgba = ov.to_rgba8();
    let opacity = args["opacity"].as_f64().unwrap_or(1.0).clamp(0.0, 1.0);
    if (opacity - 1.0).abs() > f64::EPSILON {
        for px in ov_rgba.pixels_mut() {
            px[3] = ((px[3] as f64) * opacity).round().clamp(0.0, 255.0) as u8;
        }
    }

    let margin = args["margin"].as_i64().unwrap_or(16);
    let (bw, bh) = (base.width() as i64, base.height() as i64);
    let (ow, oh) = (ov_rgba.width() as i64, ov_rgba.height() as i64);

    let (x, y) = if args.get("x").is_some() || args.get("y").is_some() {
        (
            args["x"].as_i64().unwrap_or(0),
            args["y"].as_i64().unwrap_or(0),
        )
    } else {
        match args["position"]
            .as_str()
            .unwrap_or("bottom-right")
            .to_lowercase()
            .as_str()
        {
            "top-left" => (margin, margin),
            "top-right" => ((bw - ow - margin).max(0), margin),
            "bottom-left" => (margin, (bh - oh - margin).max(0)),
            "center" => (((bw - ow) / 2).max(0), ((bh - oh) / 2).max(0)),
            _ => ((bw - ow - margin).max(0), (bh - oh - margin).max(0)),
        }
    };

    image::imageops::overlay(&mut base, &ov_rgba, x, y);
    let out_img = DynamicImage::ImageRgba8(base);
    let bytes = save_image(&out_img, output_path, args["quality"].as_u64().map(|q| q as u8))?;
    Ok(format!(
        "Composited overlay onto '{}' at ({}, {}) ({} bytes)",
        display_output, x, y, bytes
    ))
}

/// Stitch multiple images horizontally (`horizontal`) or vertically (`vertical`).
pub fn stitch_images(
    input_paths: &[std::path::PathBuf],
    output_path: &Path,
    display_output: &str,
    direction: &str,
    gap: u32,
    bg_hex: &str,
) -> Result<String> {
    if input_paths.len() < 2 {
        anyhow::bail!("stitch requires at least 2 input images");
    }

    let decoded: Vec<RgbaImage> = input_paths
        .iter()
        .map(|p| {
            image::open(p)
                .with_context(|| format!("Failed to open {:?}", p))
                .map(|i| i.to_rgba8())
        })
        .collect::<Result<Vec<_>>>()?;

    let bg = parse_hex_color(bg_hex);
    let total_gap = gap.saturating_mul((decoded.len() - 1) as u32);
    let horizontal = matches!(direction.to_lowercase().as_str(), "h" | "horizontal" | "stitch_h");

    let (canvas_w, canvas_h) = if horizontal {
        let w: u32 = decoded.iter().map(|i| i.width()).sum::<u32>() + total_gap;
        let h: u32 = decoded.iter().map(|i| i.height()).max().unwrap_or(1);
        (w, h)
    } else {
        let w: u32 = decoded.iter().map(|i| i.width()).max().unwrap_or(1);
        let h: u32 = decoded.iter().map(|i| i.height()).sum::<u32>() + total_gap;
        (w, h)
    };

    let mut canvas = RgbaImage::from_pixel(canvas_w, canvas_h, bg);
    let mut cursor = 0i64;
    for img in &decoded {
        if horizontal {
            image::imageops::overlay(&mut canvas, img, cursor, 0);
            cursor += (img.width() + gap) as i64;
        } else {
            image::imageops::overlay(&mut canvas, img, 0, cursor);
            cursor += (img.height() + gap) as i64;
        }
    }

    let out_img = DynamicImage::ImageRgba8(canvas);
    let bytes = save_image(&out_img, output_path, None)?;
    Ok(format!(
        "Stitched {} images into '{}' ({}x{}, {} bytes)",
        decoded.len(),
        display_output,
        canvas_w,
        canvas_h,
        bytes
    ))
}

/// Draw highlight boxes, solid redaction bars, or pixelate/mosaic regions onto an image.
pub fn annotate_image(
    input_path: &Path,
    output_path: &Path,
    display_output: &str,
    annotations: &[Value],
) -> Result<String> {
    let mut rgba = image::open(input_path)
        .with_context(|| format!("Failed to open {:?}", input_path))?
        .to_rgba8();
    let (img_w, img_h) = rgba.dimensions();

    for ann in annotations {
        let kind = ann["type"].as_str().unwrap_or("rect").to_lowercase();
        let x = ann["x"].as_i64().unwrap_or(0).max(0) as u32;
        let y = ann["y"].as_i64().unwrap_or(0).max(0) as u32;
        let w = ann["width"].as_u64().unwrap_or(50).max(1) as u32;
        let h = ann["height"].as_u64().unwrap_or(50).max(1) as u32;
        let color = parse_hex_color(ann["color"].as_str().unwrap_or("#FF3B30"));

        match kind.as_str() {
            "fill" | "redact" => {
                let rect = Rect::at(x as i32, y as i32).of_size(w, h);
                draw_filled_rect_mut(&mut rgba, rect, color);
            }
            "rect" | "box" => {
                let thickness = ann["thickness"].as_u64().unwrap_or(4).clamp(1, 40) as u32;
                // Top, bottom, left, right border bars
                draw_filled_rect_mut(
                    &mut rgba,
                    Rect::at(x as i32, y as i32).of_size(w, thickness.min(h)),
                    color,
                );
                draw_filled_rect_mut(
                    &mut rgba,
                    Rect::at(x as i32, (y + h.saturating_sub(thickness)) as i32)
                        .of_size(w, thickness.min(h)),
                    color,
                );
                draw_filled_rect_mut(
                    &mut rgba,
                    Rect::at(x as i32, y as i32).of_size(thickness.min(w), h),
                    color,
                );
                draw_filled_rect_mut(
                    &mut rgba,
                    Rect::at((x + w.saturating_sub(thickness)) as i32, y as i32)
                        .of_size(thickness.min(w), h),
                    color,
                );
            }
            "mosaic" | "pixelate" => {
                let block = ann["block_size"].as_u64().unwrap_or(12).clamp(2, 64) as u32;
                let x_end = (x + w).min(img_w);
                let y_end = (y + h).min(img_h);
                let mut by = y;
                while by < y_end {
                    let mut bx = x;
                    while bx < x_end {
                        let bw = block.min(x_end - bx);
                        let bh = block.min(y_end - by);
                        let (mut rs, mut gs, mut bs, mut cnt) = (0u64, 0u64, 0u64, 0u64);
                        for py in by..(by + bh) {
                            for px in bx..(bx + bw) {
                                let p = rgba.get_pixel(px, py);
                                rs += p[0] as u64;
                                gs += p[1] as u64;
                                bs += p[2] as u64;
                                cnt += 1;
                            }
                        }
                        if let (Some(r), Some(g), Some(b)) = (
                            rs.checked_div(cnt),
                            gs.checked_div(cnt),
                            bs.checked_div(cnt),
                        ) {
                            let avg = Rgba([r as u8, g as u8, b as u8, 255]);
                            for py in by..(by + bh) {
                                for px in bx..(bx + bw) {
                                    rgba.put_pixel(px, py, avg);
                                }
                            }
                        }
                        bx += block;
                    }
                    by += block;
                }
            }
            other => anyhow::bail!(
                "Unsupported annotation type '{}'. Supported: rect, fill, mosaic",
                other
            ),
        }
    }

    let out_img = DynamicImage::ImageRgba8(rgba);
    let bytes = save_image(&out_img, output_path, None)?;
    Ok(format!(
        "Annotated '{}' with {} annotation(s) ({} bytes)",
        display_output,
        annotations.len(),
        bytes
    ))
}

/// Deterministic batch pipeline across a directory of images in ONE tool call.
pub fn batch_edit_images(
    input_dir: &Path,
    output_dir: &Path,
    ops: &[Value],
    target_format: Option<&str>,
    quality: Option<u8>,
) -> Result<String> {
    if !input_dir.is_dir() {
        anyhow::bail!("Input directory {:?} does not exist", input_dir);
    }
    fs::create_dir_all(output_dir)?;

    let mut processed = 0usize;
    let mut total_in_bytes = 0u64;
    let mut total_out_bytes = 0u64;

    let mut entries: Vec<_> = fs::read_dir(input_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && ImageFormat::from_path(p).is_ok())
        .collect();
    entries.sort();

    for path in entries {
        total_in_bytes += fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("image");
        let ext = target_format
            .map(|f| f.trim_start_matches('.').to_lowercase())
            .or_else(|| {
                path.extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_lowercase())
            })
            .unwrap_or_else(|| "png".to_string());

        let out_path = output_dir.join(format!("{}.{}", stem, ext));
        let img = image::open(&path)?;
        let edited = apply_ops(img, ops)?;
        total_out_bytes += save_image(&edited, &out_path, quality)?;
        processed += 1;
    }

    Ok(format!(
        "Batch edited {} image(s) ({} ops): {} KB -> {} KB",
        processed,
        ops.len(),
        total_in_bytes / 1024,
        total_out_bytes / 1024
    ))
}

/// Rasterize an SVG string or `.svg` file (including exported `mermaid.js` SVGs)
/// into a crisp high-DPI PNG using pure Rust `resvg`.
pub fn svg_to_png(
    svg_text: &str,
    output_path: &Path,
    display_output: &str,
    scale: f32,
    background_hex: Option<&str>,
) -> Result<String> {
    let mut opt = resvg::usvg::Options::default();
    opt.fontdb_mut().load_system_fonts();

    let tree = resvg::usvg::Tree::from_str(svg_text, &opt)
        .context("Failed to parse SVG content for rasterization")?;

    let scale = scale.clamp(0.25, 8.0);
    let size = tree.size();
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .context("Failed to allocate PNG pixmap")?;

    if let Some(bg_hex) = background_hex {
        let rgba = parse_hex_color(bg_hex);
        pixmap.fill(resvg::tiny_skia::Color::from_rgba8(
            rgba[0], rgba[1], rgba[2], rgba[3],
        ));
    }

    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    pixmap
        .save_png(output_path)
        .with_context(|| format!("Failed to save rendered PNG '{}'", display_output))?;

    let bytes = fs::metadata(output_path).map(|m| m.len()).unwrap_or(0);
    Ok(format!(
        "Rendered SVG to PNG '{}' ({}x{} px, scale {:.2}x, {} bytes)",
        display_output, width, height, scale, bytes
    ))
}
