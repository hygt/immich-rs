use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow};
use image::imageops::FilterType;
use image::{DynamicImage, ImageBuffer, RgbImage};

#[derive(Clone, Debug)]
pub struct RgbImageData {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbImageData {
    pub fn to_buffer(&self) -> RgbImage {
        ImageBuffer::from_raw(self.width, self.height, self.data.clone())
            .expect("rgb image buffer length matches dimensions")
    }

    pub fn from_buffer(buffer: RgbImage) -> Self {
        let (width, height) = buffer.dimensions();
        Self {
            width,
            height,
            data: buffer.into_raw(),
        }
    }
}

fn decode_with_ffmpeg(bytes: &[u8]) -> Result<RgbImageData> {
    let ffmpeg = std::env::var("IMMICH_FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".to_string());
    let mut child = Command::new(&ffmpeg)
        .args([
            "-v",
            "error",
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("unable to start ffmpeg ({ffmpeg})"))?;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("ffmpeg stdin unavailable"))?;
        stdin.write_all(bytes)?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "ffmpeg image decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let decoded =
        image::load_from_memory(&output.stdout).context("unable to decode ffmpeg image output")?;
    Ok(RgbImageData::from_buffer(decoded.to_rgb8()))
}

fn apply_icc_profile(image: &mut RgbImageData, icc: &[u8]) -> Result<()> {
    use moxcms::{ColorProfile, Layout, TransformOptions};
    let source = ColorProfile::new_from_slice(icc)
        .map_err(|error| anyhow!("unable to parse ICC profile: {error}"))?;
    let destination = ColorProfile::new_srgb();
    let transform = source
        .create_transform_8bit(
            Layout::Rgb,
            &destination,
            Layout::Rgb,
            TransformOptions::default(),
        )
        .map_err(|error| anyhow!("unable to create ICC transform: {error}"))?;
    let mut destination_bytes = vec![0u8; image.data.len()];
    transform
        .transform(&image.data, &mut destination_bytes)
        .map_err(|error| anyhow!("unable to apply ICC transform: {error}"))?;
    image.data = destination_bytes;
    Ok(())
}

fn decode_image_buffer(bytes: &[u8]) -> Result<(image::DynamicImage, Option<Vec<u8>>)> {
    use image::ImageDecoder;
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .context("unable to guess image format")?;
    let mut decoder = reader
        .into_decoder()
        .context("unable to create image decoder")?;
    let icc = decoder.icc_profile().ok().flatten();
    let image = image::DynamicImage::from_decoder(decoder).context("unable to decode image")?;
    Ok((image, icc))
}

pub fn decode_image(bytes: &[u8]) -> Result<RgbImageData> {
    if bytes.is_empty() {
        return Err(anyhow!("Image has zero width or height"));
    }
    match decode_image_buffer(bytes) {
        Ok((image, icc)) => {
            let width = image.width();
            let height = image.height();
            if width == 0 || height == 0 {
                return Err(anyhow!("Image has zero width or height"));
            }
            let mut decoded = RgbImageData::from_buffer(image.to_rgb8());
            if let Some(icc) = icc {
                if !icc.is_empty() {
                    if let Err(error) = apply_icc_profile(&mut decoded, &icc) {
                        tracing::debug!("ignoring ICC profile: {error:#}");
                    }
                }
            }
            Ok(decoded)
        }
        Err(primary_error) => match decode_with_ffmpeg(bytes) {
            Ok(decoded) => {
                if decoded.width == 0 || decoded.height == 0 {
                    return Err(anyhow!("Image has zero width or height"));
                }
                Ok(decoded)
            }
            Err(ffmpeg_error) => Err(anyhow!(
                "unable to decode image: {primary_error:#} (ffmpeg fallback: {ffmpeg_error:#})"
            )),
        },
    }
}

pub fn decode_image_srgb(bytes: &[u8]) -> Result<DynamicImage> {
    if bytes.is_empty() {
        return Err(anyhow!("Image has zero width or height"));
    }
    let (image, icc) = decode_image_buffer(bytes)?;
    if image.width() == 0 || image.height() == 0 {
        return Err(anyhow!("Image has zero width or height"));
    }
    let Some(icc) = icc.filter(|profile| !profile.is_empty()) else {
        return Ok(image);
    };
    let mut decoded = RgbImageData::from_buffer(image.to_rgb8());
    if let Err(error) = apply_icc_profile(&mut decoded, &icc) {
        tracing::debug!("ignoring ICC profile: {error:#}");
    }
    Ok(DynamicImage::ImageRgb8(decoded.to_buffer()))
}

pub fn decode_dynamic_image(bytes: &[u8]) -> Result<DynamicImage> {
    match decode_image_srgb(bytes) {
        Ok(image) => Ok(image),
        Err(error) => match decode_with_ffmpeg(bytes) {
            Ok(decoded) => Ok(DynamicImage::ImageRgb8(decoded.to_buffer())),
            Err(_) => Err(anyhow!("unable to decode image: {error}")),
        },
    }
}

pub fn filter_for_interpolation(name: &str) -> FilterType {
    match name.to_ascii_lowercase().as_str() {
        "nearest" => FilterType::Nearest,
        "bilinear" => FilterType::Triangle,
        "hamming" => FilterType::Triangle,
        "box" => FilterType::Triangle,
        "lanczos" => FilterType::Lanczos3,
        "bicubic" => FilterType::CatmullRom,
        _ => FilterType::CatmullRom,
    }
}

fn pil_kernel(filter: FilterType) -> Option<(fn(f64) -> f64, f64)> {
    fn bicubic(x: f64) -> f64 {
        let x = x.abs();
        let a = -0.5f64;
        if x < 1.0 {
            ((a + 2.0) * x - (a + 3.0)) * x * x + 1.0
        } else if x < 2.0 {
            (((x - 5.0) * x + 8.0) * x - 4.0) * a
        } else {
            0.0
        }
    }
    fn bilinear(x: f64) -> f64 {
        let x = x.abs();
        if x < 1.0 { 1.0 - x } else { 0.0 }
    }
    fn sinc(x: f64) -> f64 {
        if x == 0.0 {
            1.0
        } else {
            let x = x * std::f64::consts::PI;
            x.sin() / x
        }
    }
    fn lanczos(x: f64) -> f64 {
        if (-3.0..3.0).contains(&x) {
            sinc(x) * sinc(x / 3.0)
        } else {
            0.0
        }
    }
    match filter {
        FilterType::CatmullRom => Some((bicubic, 2.0)),
        FilterType::Triangle => Some((bilinear, 1.0)),
        FilterType::Lanczos3 => Some((lanczos, 3.0)),
        _ => None,
    }
}

fn pil_coefficients(
    in_size: usize,
    out_size: usize,
    kernel: fn(f64) -> f64,
    support_base: f64,
) -> Vec<(usize, Vec<i32>)> {
    const PRECISION_BITS: i32 = 22;
    let scale = in_size as f64 / out_size as f64;
    let filterscale = scale.max(1.0);
    let support = support_base * filterscale;
    let inv_filterscale = 1.0 / filterscale;
    let mut result = Vec::with_capacity(out_size);
    for xx in 0..out_size {
        let center = (xx as f64 + 0.5) * scale;
        let mut xmin = (center - support + 0.5) as i32;
        if xmin < 0 {
            xmin = 0;
        }
        let mut xmax = (center + support + 0.5) as i32;
        if xmax > in_size as i32 {
            xmax = in_size as i32;
        }
        let count = (xmax - xmin).max(0) as usize;
        let mut weights = Vec::with_capacity(count);
        let mut sum = 0.0f64;
        for x in 0..count {
            let distance = (x as i32 + xmin - center as i32) as f64 + (center.fract() * -1.0 + 0.5);
            let _ = distance;
        }
        for x in 0..count {
            let position = x as f64 + xmin as f64 - center + 0.5;
            let weight = kernel(position * inv_filterscale);
            weights.push(weight);
            sum += weight;
        }
        if sum != 0.0 {
            for weight in &mut weights {
                *weight /= sum;
            }
        }
        let fixed = weights
            .into_iter()
            .map(|weight| {
                if weight < 0.0 {
                    (-0.5 + weight * (1i64 << PRECISION_BITS) as f64) as i32
                } else {
                    (0.5 + weight * (1i64 << PRECISION_BITS) as f64) as i32
                }
            })
            .collect();
        result.push((xmin.max(0) as usize, fixed));
    }
    result
}

fn resample_horizontal(
    src: &RgbImageData,
    out_width: usize,
    kernel: fn(f64) -> f64,
    support: f64,
) -> (Vec<u8>, usize, usize) {
    const PRECISION_BITS: i32 = 22;
    let height = src.height as usize;
    let width = src.width as usize;
    let coefficients = pil_coefficients(width, out_width, kernel, support);
    let mut out = vec![0u8; out_width * height * 3];
    for y in 0..height {
        for x in 0..out_width {
            let (xmin, weights) = &coefficients[x];
            let mut sums = [1i64 << (PRECISION_BITS - 1); 3];
            for (index, weight) in weights.iter().enumerate() {
                let src_x = xmin + index;
                if src_x >= width {
                    break;
                }
                let base = (y * width + src_x) * 3;
                sums[0] += src.data[base] as i64 * *weight as i64;
                sums[1] += src.data[base + 1] as i64 * *weight as i64;
                sums[2] += src.data[base + 2] as i64 * *weight as i64;
            }
            let dst = (y * out_width + x) * 3;
            for channel in 0..3 {
                let value = (sums[channel] >> PRECISION_BITS).clamp(0, 255) as u8;
                out[dst + channel] = value;
            }
        }
    }
    (out, out_width, height)
}

fn resample_vertical(
    src: &RgbImageData,
    out_height: usize,
    kernel: fn(f64) -> f64,
    support: f64,
) -> RgbImageData {
    const PRECISION_BITS: i32 = 22;
    let width = src.width as usize;
    let height = src.height as usize;
    let coefficients = pil_coefficients(height, out_height, kernel, support);
    let mut out = vec![0u8; width * out_height * 3];
    for y in 0..out_height {
        let (ymin, weights) = &coefficients[y];
        for x in 0..width {
            let mut sums = [1i64 << (PRECISION_BITS - 1); 3];
            for (index, weight) in weights.iter().enumerate() {
                let src_y = ymin + index;
                if src_y >= height {
                    break;
                }
                let base = (src_y * width + x) * 3;
                sums[0] += src.data[base] as i64 * *weight as i64;
                sums[1] += src.data[base + 1] as i64 * *weight as i64;
                sums[2] += src.data[base + 2] as i64 * *weight as i64;
            }
            let dst = (y * width + x) * 3;
            for channel in 0..3 {
                out[dst + channel] = (sums[channel] >> PRECISION_BITS).clamp(0, 255) as u8;
            }
        }
    }
    RgbImageData {
        width: width as u32,
        height: out_height as u32,
        data: out,
    }
}

pub fn resize_exact(
    img: &RgbImageData,
    width: u32,
    height: u32,
    filter: FilterType,
) -> RgbImageData {
    let width = width.max(1) as usize;
    let height = height.max(1) as usize;
    if let Some((kernel, support)) = pil_kernel(filter) {
        let in_width = img.width as usize;
        let in_height = img.height as usize;
        let need_horizontal = width != in_width;
        let need_vertical = height != in_height;
        if !need_horizontal && !need_vertical {
            return img.clone();
        }
        let horizontal_first = !((in_height as i64 - height as i64) > 0
            && (in_height as i64 - height as i64) > (in_width as i64 - width as i64) * 2);
        if horizontal_first {
            let (horizontal, w, h) = if need_horizontal {
                resample_horizontal(img, width, kernel, support)
            } else {
                (img.data.clone(), in_width, in_height)
            };
            let intermediate = RgbImageData {
                width: w as u32,
                height: h as u32,
                data: horizontal,
            };
            if need_vertical {
                resample_vertical(&intermediate, height, kernel, support)
            } else {
                intermediate
            }
        } else {
            let intermediate = if need_vertical {
                resample_vertical(img, height, kernel, support)
            } else {
                img.clone()
            };
            if need_horizontal {
                let (horizontal, w, h) = resample_horizontal(&intermediate, width, kernel, support);
                RgbImageData {
                    width: w as u32,
                    height: h as u32,
                    data: horizontal,
                }
            } else {
                intermediate
            }
        }
    } else {
        let source = img.to_buffer();
        let resized = image::imageops::resize(&source, width as u32, height as u32, filter);
        RgbImageData::from_buffer(resized)
    }
}

pub fn resize_shortest(img: &RgbImageData, size: u32, filter: FilterType) -> RgbImageData {
    let width = img.width as f64;
    let height = img.height as f64;
    let (new_width, new_height) = if img.width < img.height {
        (size, ((height / width) * size as f64) as u32)
    } else {
        (((width / height) * size as f64) as u32, size)
    };
    let resized = resize_exact(img, new_width.max(1), new_height.max(1), filter);
    let left = (resized.width as f64 / 2.0 - size as f64 / 2.0) as i32;
    let upper = (resized.height as f64 / 2.0 - size as f64 / 2.0) as i32;
    crop_rgb(&resized, left.max(0), upper.max(0), size, size)
}

fn crop_rgb(img: &RgbImageData, left: i32, upper: i32, width: u32, height: u32) -> RgbImageData {
    let mut out = vec![0u8; (width * height * 3) as usize];
    for y in 0..height {
        let src_y = upper + y as i32;
        if src_y < 0 || src_y >= img.height as i32 {
            continue;
        }
        for x in 0..width {
            let src_x = left + x as i32;
            if src_x < 0 || src_x >= img.width as i32 {
                continue;
            }
            let src_index = ((src_y as u32 * img.width + src_x as u32) * 3) as usize;
            let dst_index = ((y * width + x) * 3) as usize;
            out[dst_index..dst_index + 3].copy_from_slice(&img.data[src_index..src_index + 3]);
        }
    }
    RgbImageData {
        width,
        height,
        data: out,
    }
}

pub fn letterbox(img: &RgbImageData, size: u32) -> (RgbImageData, f32) {
    let source = img.to_buffer();
    let (new_width, new_height) = if img.height > img.width {
        (
            ((size as f64 * img.width as f64 / img.height as f64) as u32).max(1),
            size,
        )
    } else {
        (
            size,
            ((size as f64 * img.height as f64 / img.width as f64) as u32).max(1),
        )
    };
    let resized = image::imageops::resize(&source, new_width, new_height, FilterType::Triangle);
    let mut canvas = vec![0u8; (size * size * 3) as usize];
    for y in 0..new_height.min(size) {
        for x in 0..new_width.min(size) {
            let src_index = ((y * new_width + x) * 3) as usize;
            let dst_index = ((y * size + x) * 3) as usize;
            canvas[dst_index..dst_index + 3]
                .copy_from_slice(&resized.as_raw()[src_index..src_index + 3]);
        }
    }
    let scale = new_height as f32 / img.height as f32;
    (
        RgbImageData {
            width: size,
            height: size,
            data: canvas,
        },
        scale,
    )
}

pub fn rgb_to_chw_u8(img: &RgbImageData) -> Vec<u8> {
    let pixels = (img.width * img.height) as usize;
    let mut out = vec![0u8; pixels * 3];
    for i in 0..pixels {
        let base = i * 3;
        out[i] = img.data[base];
        out[pixels + i] = img.data[base + 1];
        out[2 * pixels + i] = img.data[base + 2];
    }
    out
}

pub fn normalized_chw_f32(img: &RgbImageData, mean: [f32; 3], std: [f32; 3]) -> Vec<f32> {
    let pixels = (img.width * img.height) as usize;
    let mut out = vec![0.0f32; pixels * 3];
    for c in 0..3 {
        let inv_std = 1.0 / std[c];
        let offset = mean[c] / std[c];
        for i in 0..pixels {
            let value = img.data[i * 3 + c] as f32 / 255.0;
            out[c * pixels + i] = value * inv_std - offset;
        }
    }
    out
}

pub fn normalized_chw_f32_scaled(img: &RgbImageData, mean: f32, std: f32) -> Vec<f32> {
    let pixels = (img.width * img.height) as usize;
    let mut out = vec![0.0f32; pixels * 3];
    for c in 0..3 {
        for i in 0..pixels {
            let value = img.data[i * 3 + c] as f32;
            out[c * pixels + i] = value / std - mean / std;
        }
    }
    out
}

pub fn warp_affine_rgb(
    src: &RgbImageData,
    matrix: [[f32; 3]; 2],
    width: u32,
    height: u32,
) -> RgbImageData {
    let det = matrix[0][0] * matrix[1][1] - matrix[0][1] * matrix[1][0];
    if det.abs() < 1e-12 {
        return RgbImageData {
            width,
            height,
            data: vec![0; (width * height * 3) as usize],
        };
    }
    let inv = [
        [
            matrix[1][1] / det,
            -matrix[0][1] / det,
            (matrix[0][1] * matrix[1][2] - matrix[1][1] * matrix[0][2]) / det,
        ],
        [
            -matrix[1][0] / det,
            matrix[0][0] / det,
            (matrix[1][0] * matrix[0][2] - matrix[0][0] * matrix[1][2]) / det,
        ],
    ];
    let mut out = vec![0u8; (width * height * 3) as usize];
    let sample = |x: i32, y: i32, channel: usize| -> f32 {
        if x < 0 || y < 0 || x >= src.width as i32 || y >= src.height as i32 {
            0.0
        } else {
            src.data[((y as u32 * src.width + x as u32) * 3) as usize + channel] as f32
        }
    };
    for y in 0..height {
        for x in 0..width {
            let fx = x as f32;
            let fy = y as f32;
            let sx = inv[0][0] * fx + inv[0][1] * fy + inv[0][2];
            let sy = inv[1][0] * fx + inv[1][1] * fy + inv[1][2];
            let x0 = sx.floor() as i32;
            let y0 = sy.floor() as i32;
            let wx = sx - x0 as f32;
            let wy = sy - y0 as f32;
            for c in 0..3 {
                let v00 = sample(x0, y0, c);
                let v10 = sample(x0 + 1, y0, c);
                let v01 = sample(x0, y0 + 1, c);
                let v11 = sample(x0 + 1, y0 + 1, c);
                let top = v00 * (1.0 - wx) + v10 * wx;
                let bottom = v01 * (1.0 - wx) + v11 * wx;
                let value = top * (1.0 - wy) + bottom * wy;
                out[((y * width + x) * 3) as usize + c] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    RgbImageData {
        width,
        height,
        data: out,
    }
}
