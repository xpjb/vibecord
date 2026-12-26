use std::io::Cursor;

pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub struct GifFrame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

pub fn decode_rgba(bytes: &[u8]) -> Result<RgbaImage, String> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().map_err(|e| format!("PNG header: {e}"))?;
        let buf_len = reader.output_buffer_size();
        let mut buf = vec![0u8; buf_len];
        let info = reader.next_frame(&mut buf).map_err(|e| format!("PNG frame: {e}"))?;
        let raw = &buf[..info.buffer_size()];
        let (w, h) = (info.width, info.height);
        let pixels = (w as usize) * (h as usize);
        let mut rgba = Vec::with_capacity(pixels * 4);
        match info.color_type {
            png::ColorType::Rgba => rgba.extend_from_slice(raw),
            png::ColorType::Rgb => {
                for px in raw.chunks_exact(3) {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for px in raw.chunks_exact(2) {
                    rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                }
            }
            png::ColorType::Grayscale => {
                for &g in raw {
                    rgba.extend_from_slice(&[g, g, g, 255]);
                }
            }
            other => return Err(format!("Unsupported PNG color type: {other:?}")),
        }
        return Ok(RgbaImage {
            width: w,
            height: h,
            data: rgba,
        });
    }

    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        let opts = zune_jpeg::zune_core::options::DecoderOptions::default()
            .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGBA);
        let mut dec = zune_jpeg::JpegDecoder::new_with_options(Cursor::new(bytes), opts);
        let raw = dec.decode().map_err(|e| format!("JPEG decode: {e:?}"))?;
        let info = dec.info().ok_or_else(|| "JPEG missing info".to_owned())?;
        let (w, h) = (info.width as u32, info.height as u32);
        let data = match dec.output_colorspace() {
            Some(zune_jpeg::zune_core::colorspace::ColorSpace::RGBA) => raw,
            Some(zune_jpeg::zune_core::colorspace::ColorSpace::RGB) => {
                let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
                for px in raw.chunks_exact(3) {
                    out.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                out
            }
            Some(zune_jpeg::zune_core::colorspace::ColorSpace::Luma) => {
                let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
                for &g in &raw {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
                out
            }
            other => return Err(format!("Unsupported JPEG colorspace: {other:?}")),
        };
        return Ok(RgbaImage {
            width: w,
            height: h,
            data,
        });
    }

    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let mut dec = image_webp::WebPDecoder::new(Cursor::new(bytes))
            .map_err(|e| format!("WebP header: {e:?}"))?;
        let (w, h) = dec.dimensions();
        let out_size = dec
            .output_buffer_size()
            .ok_or_else(|| "WebP output size overflow".to_owned())?;
        let mut raw = vec![0u8; out_size];
        dec.read_image(&mut raw)
            .map_err(|e| format!("WebP decode: {e:?}"))?;
        let data = if dec.has_alpha() {
            raw
        } else {
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for px in raw.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        };
        return Ok(RgbaImage {
            width: w,
            height: h,
            data,
        });
    }

    if bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a") {
        let (w, h, mut frames) = decode_gif(bytes, 1, 64 * 1024 * 1024)?;
        let first = frames.pop().ok_or_else(|| "GIF has no frames".to_owned())?;
        return Ok(RgbaImage {
            width: w,
            height: h,
            data: first.rgba,
        });
    }

    Err("Unsupported or corrupted image (use PNG, WebP, JPG, or GIF)".into())
}

pub fn decode_gif(
    bytes: &[u8],
    max_frames: usize,
    max_bytes: usize,
) -> Result<(u32, u32, Vec<GifFrame>), String> {
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let mut dec = opts
        .read_info(Cursor::new(bytes))
        .map_err(|e| format!("GIF header: {e}"))?;
    let w = dec.width() as u32;
    let h = dec.height() as u32;
    if w == 0 || h == 0 {
        return Err("GIF has zero dimensions".into());
    }
    let frame_bytes = (w as usize)
        .checked_mul(h as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| "GIF dimensions overflow".to_owned())?;
    let mut canvas = vec![0u8; frame_bytes];
    let mut prev_canvas = vec![0u8; frame_bytes];
    let mut frames = Vec::new();
    let mut total_bytes = 0usize;

    while let Some(frame) = dec.read_next_frame().map_err(|e| format!("GIF frame: {e}"))? {
        if frame.dispose == gif::DisposalMethod::Previous {
            prev_canvas.copy_from_slice(&canvas);
        }
        let fx = frame.left as usize;
        let fy = frame.top as usize;
        let fw = frame.width as usize;
        let fh = frame.height as usize;
        let buf = frame.buffer.as_ref();
        for row in 0..fh {
            let cy = fy + row;
            if cy >= h as usize {
                break;
            }
            for col in 0..fw {
                let cx = fx + col;
                if cx >= w as usize {
                    break;
                }
                let si = (row * fw + col) * 4;
                if si + 4 > buf.len() {
                    break;
                }
                if buf[si + 3] != 0 {
                    let di = (cy * w as usize + cx) * 4;
                    canvas[di..di + 4].copy_from_slice(&buf[si..si + 4]);
                }
            }
        }
        let delay_ms = ((frame.delay as u32) * 10).max(20);
        frames.push(GifFrame {
            rgba: canvas.clone(),
            delay_ms,
        });
        total_bytes += frame_bytes;

        match frame.dispose {
            gif::DisposalMethod::Background => {
                for row in 0..fh {
                    let cy = fy + row;
                    if cy >= h as usize {
                        break;
                    }
                    let start = (cy * w as usize + fx.min(w as usize)) * 4;
                    let end = (cy * w as usize + (fx + fw).min(w as usize)) * 4;
                    if start < end && end <= canvas.len() {
                        canvas[start..end].fill(0);
                    }
                }
            }
            gif::DisposalMethod::Previous => {
                canvas.copy_from_slice(&prev_canvas);
            }
            _ => {}
        }

        if frames.len() >= max_frames || total_bytes >= max_bytes {
            break;
        }
    }
    Ok((w, h, frames))
}

pub fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc
            .write_header()
            .map_err(|e| format!("PNG encode header: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("PNG encode data: {e}"))?;
    }
    Ok(out)
}

pub fn encode_gif(w: u32, h: u32, frames: &[GifFrame], speed: i32) -> Result<Vec<u8>, String> {
    let gw = u16::try_from(w).map_err(|_| "GIF width exceeds u16".to_owned())?;
    let gh = u16::try_from(h).map_err(|_| "GIF height exceeds u16".to_owned())?;
    let mut out = Vec::new();
    {
        let mut enc = gif::Encoder::new(&mut out, gw, gh, &[])
            .map_err(|e| format!("GIF encode init: {e}"))?;
        enc.set_repeat(gif::Repeat::Infinite)
            .map_err(|e| format!("GIF encode repeat: {e}"))?;
        for f in frames {
            let mut pixels = f.rgba.clone();
            let mut gf = gif::Frame::from_rgba_speed(gw, gh, &mut pixels, speed);
            gf.delay = ((f.delay_ms + 5) / 10).clamp(2, u16::MAX as u32) as u16;
            gf.dispose = gif::DisposalMethod::Background;
            enc.write_frame(&gf)
                .map_err(|e| format!("GIF encode frame: {e}"))?;
        }
    }
    Ok(out)
}

#[derive(Clone, Copy)]
pub enum Filter {
    Bilinear,
    Lanczos3,
}

pub fn resize_rgba(
    sw: u32,
    sh: u32,
    rgba: &[u8],
    dw: u32,
    dh: u32,
    filter: Filter,
) -> Vec<u8> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return Vec::new();
    }
    if sw == dw && sh == dh {
        return rgba[..(sw as usize * sh as usize * 4)].to_vec();
    }
    let radius = match filter {
        Filter::Bilinear => 1.0f32,
        Filter::Lanczos3 => 3.0f32,
    };
    let kernel = |x: f32| -> f32 {
        let ax = x.abs();
        match filter {
            Filter::Bilinear => (1.0 - ax).max(0.0),
            Filter::Lanczos3 => {
                if ax < 1e-6 {
                    1.0
                } else if ax >= 3.0 {
                    0.0
                } else {
                    let px = std::f32::consts::PI * ax;
                    (px.sin() / px) * ((px / 3.0).sin() / (px / 3.0))
                }
            }
        }
    };

    // Horizontal pass: sw x sh -> dw x sh (stored as f32 RGBA)
    let mut horiz = vec![0.0f32; dw as usize * sh as usize * 4];
    let x_scale = sw as f32 / dw as f32;
    let x_support = radius * x_scale.max(1.0);
    let x_inv = 1.0 / x_scale.max(1.0);
    let mut weights = Vec::new();
    for dx in 0..dw {
        let center = (dx as f32 + 0.5) * x_scale - 0.5;
        let left = (center - x_support).floor().max(0.0) as u32;
        let right = (center + x_support).ceil().min((sw - 1) as f32) as u32;
        weights.clear();
        let mut sum = 0.0f32;
        for sx in left..=right {
            let w = kernel((sx as f32 - center) * x_inv);
            weights.push(w);
            sum += w;
        }
        let norm = if sum.abs() > 1e-6 { 1.0 / sum } else { 1.0 };
        for w in &mut weights {
            *w *= norm;
        }
        for sy in 0..sh {
            let mut acc = [0.0f32; 4];
            let row_off = sy as usize * sw as usize;
            for (i, &w) in weights.iter().enumerate() {
                if w == 0.0 {
                    continue;
                }
                let si = (row_off + left as usize + i) * 4;
                acc[0] += rgba[si] as f32 * w;
                acc[1] += rgba[si + 1] as f32 * w;
                acc[2] += rgba[si + 2] as f32 * w;
                acc[3] += rgba[si + 3] as f32 * w;
            }
            let di = (sy as usize * dw as usize + dx as usize) * 4;
            horiz[di..di + 4].copy_from_slice(&acc);
        }
    }

    // Vertical pass: dw x sh -> dw x dh
    let mut out = vec![0u8; dw as usize * dh as usize * 4];
    let y_scale = sh as f32 / dh as f32;
    let y_support = radius * y_scale.max(1.0);
    let y_inv = 1.0 / y_scale.max(1.0);
    for dy in 0..dh {
        let center = (dy as f32 + 0.5) * y_scale - 0.5;
        let top = (center - y_support).floor().max(0.0) as u32;
        let bot = (center + y_support).ceil().min((sh - 1) as f32) as u32;
        weights.clear();
        let mut sum = 0.0f32;
        for sy in top..=bot {
            let w = kernel((sy as f32 - center) * y_inv);
            weights.push(w);
            sum += w;
        }
        let norm = if sum.abs() > 1e-6 { 1.0 / sum } else { 1.0 };
        for w in &mut weights {
            *w *= norm;
        }
        for dx in 0..dw {
            let mut acc = [0.0f32; 4];
            for (i, &w) in weights.iter().enumerate() {
                if w == 0.0 {
                    continue;
                }
                let si = ((top as usize + i) * dw as usize + dx as usize) * 4;
                acc[0] += horiz[si] * w;
                acc[1] += horiz[si + 1] * w;
                acc[2] += horiz[si + 2] * w;
                acc[3] += horiz[si + 3] * w;
            }
            let di = (dy as usize * dw as usize + dx as usize) * 4;
            out[di] = acc[0].clamp(0.0, 255.0).round() as u8;
            out[di + 1] = acc[1].clamp(0.0, 255.0).round() as u8;
            out[di + 2] = acc[2].clamp(0.0, 255.0).round() as u8;
            out[di + 3] = acc[3].clamp(0.0, 255.0).round() as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gif_round_trip_and_resize_preserve_frames() {
        let mut f1 = vec![0u8; 8 * 8 * 4];
        let mut f2 = vec![0u8; 8 * 8 * 4];
        for px in f1.chunks_exact_mut(4) {
            px.copy_from_slice(&[220, 40, 40, 255]);
        }
        for px in f2.chunks_exact_mut(4) {
            px.copy_from_slice(&[40, 80, 220, 255]);
        }
        let encoded = encode_gif(
            8,
            8,
            &[
                GifFrame { rgba: f1, delay_ms: 80 },
                GifFrame { rgba: f2, delay_ms: 120 },
            ],
            10,
        )
        .unwrap();
        let (w, h, frames) = decode_gif(&encoded, 16, 1024 * 1024).unwrap();
        assert_eq!((w, h), (8, 8));
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].delay_ms, 80);
        assert_eq!(frames[1].delay_ms, 120);
        assert!(frames[0].rgba[0] > 180 && frames[0].rgba[2] < 80);
        assert!(frames[1].rgba[2] > 180 && frames[1].rgba[0] < 80);

        let resized = resize_rgba(8, 8, &frames[0].rgba, 4, 4, Filter::Bilinear);
        assert_eq!(resized.len(), 4 * 4 * 4);
        assert!(resized[0] > 180 && resized[3] == 255);
    }
}
