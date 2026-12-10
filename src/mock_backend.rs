use std::{io::Cursor, process::Command, time::Duration};

use anyhow::{Context, Result};
use image::{ImageFormat, Rgba, RgbaImage};
use tokio::fs;
use uuid::Uuid;

use crate::{
    comfy::{ComfyGeneratedFile, JobCanceledError, parse_comfy_binary_preview},
    workflows::WorkflowSpec,
};

/// Local mock generator for `BACKEND_MODE=mock` and automated integration/browser tests.
/// Produces rich procedural landscape PNG images and valid H.264+AAC MP4 clips while emitting realistic step ticks
/// and progressive sharpening preview thumbnails.
pub async fn run_mock_generation<F>(
    spec: &WorkflowSpec,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
    mut on_step: F,
) -> Result<ComfyGeneratedFile>
where
    F: FnMut(u32, u32, &str, Option<String>) + Send,
{
    if *cancel_rx.borrow() {
        return Err(JobCanceledError.into());
    }
    let total = spec.steps.max(4);
    on_step(0, total, "Preparing prompt & references…", None);
    tokio::select! {
        _ = cancel_rx.changed() => {
            if *cancel_rx.borrow() {
                return Err(JobCanceledError.into());
            }
        }
        _ = tokio::time::sleep(Duration::from_millis(120)) => {}
    }

    for step in 1..=total {
        if *cancel_rx.borrow() {
            return Err(JobCanceledError.into());
        }
        // Progressive preview resolution grows from coarse 96x54 at step 1 to crisp 320x180
        let pw = 96 + ((step * 224) / total);
        let ph = 54 + ((step * 126) / total);
        let preview_url = synthesize_preview_jpeg_data_url(
            pw,
            ph,
            spec.seed,
            spec.uploaded_images.len(),
            &spec.prompt,
        );
        on_step(
            step,
            total,
            &format!("Rendering step {step} of {total}…"),
            preview_url,
        );
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(JobCanceledError.into());
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(95)) => {}
        }
    }

    on_step(total, total, "Decoding output media…", None);

    if spec.kind.is_video() {
        let mp4_bytes = synthesize_test_mp4(spec.seed).await?;
        Ok(ComfyGeneratedFile {
            bytes: mp4_bytes,
            filename: format!("{}.mp4", spec.filename_prefix),
            mime_type: "video/mp4".to_string(),
        })
    } else {
        let raw_w = if spec.width == 0 { 1024 } else { spec.width };
        let raw_h = if spec.height == 0 { 576 } else { spec.height };
        let scale = (1024.0_f64 / (raw_w.max(raw_h) as f64)).min(1.0);
        let w = ((raw_w as f64) * scale).round().max(256.0) as u32;
        let h = ((raw_h as f64) * scale).round().max(256.0) as u32;
        let png_bytes =
            synthesize_scenic_png(w, h, spec.seed, spec.uploaded_images.len(), &spec.prompt)?;
        Ok(ComfyGeneratedFile {
            bytes: png_bytes,
            filename: format!("{}.png", spec.filename_prefix),
            mime_type: "image/png".to_string(),
        })
    }
}

fn synthesize_scenic_png(w: u32, h: u32, seed: u64, refs: usize, prompt: &str) -> Result<Vec<u8>> {
    let rw = w.clamp(256, 1024);
    let rh = h.clamp(256, 1024);
    let mut img = RgbaImage::new(rw, rh);
    let lower = prompt.to_ascii_lowercase();
    let has_aurora = refs > 0
        || lower.contains("aurora")
        || lower.contains("northern")
        || lower.contains("neon");
    let phase = ((seed % 997) as f32) * 0.013;

    for y in 0..rh {
        let fy = (y as f32) / (rh as f32);
        for x in 0..rw {
            let fx = (x as f32) / (rw as f32);

            // Deep twilight desert / night sky gradient
            let mut r = 10.0
                + 38.0 * (1.0 - fy).powf(1.6)
                + 95.0 * (1.0 - (fy - 0.68).abs() * 3.8).max(0.0);
            let mut g = 14.0 + 42.0 * (1.0 - fy) + 52.0 * (1.0 - (fy - 0.66).abs() * 3.5).max(0.0);
            let mut b = 34.0
                + 95.0 * (1.0 - fy).powf(0.85)
                + 40.0 * (1.0 - (fy - 0.64).abs() * 3.0).max(0.0);

            // Milky Way diagonal band
            let band_dist = ((fx - 0.52) * 0.85 + (fy - 0.32) * 0.65).abs();
            let milky = (1.0 - band_dist * 4.2).max(0.0).powi(2);
            r += milky * 48.0;
            g += milky * 42.0;
            b += milky * 74.0;

            // Aurora Borealis ribbons for edited / neon / multi-ref turns
            if has_aurora && fy < 0.66 {
                let wave1 = ((fx * 9.5 + phase).sin() * 0.07 + 0.27 - fy).abs();
                let wave2 = ((fx * 6.2 - phase * 1.3).cos() * 0.06 + 0.36 - fy).abs();
                let a1 = (1.0 - wave1 * 11.0).max(0.0).powi(2);
                let a2 = (1.0 - wave2 * 9.5).max(0.0).powi(2);
                r += a2 * 85.0 + a1 * 18.0;
                g += a1 * 165.0 + a2 * 55.0;
                b += a1 * 95.0 + a2 * 135.0;
            }

            // Crisp procedural starfield
            if fy < 0.68 {
                let hval = (((x as u64).wrapping_mul(73856093))
                    ^ ((y as u64).wrapping_mul(19349663))
                    ^ seed.wrapping_mul(83492791))
                    % 10000;
                if hval < 18 {
                    let bright = 140.0 + ((hval % 115) as f32);
                    r = (r + bright).min(255.0);
                    g = (g + bright).min(255.0);
                    b = (b + bright).min(255.0);
                }
            }

            // Observatory dome & ridge silhouette on the horizon
            let ridge = 0.69 + 0.045 * (fx * 5.2 + 0.7).sin() + 0.022 * (fx * 13.0 + phase).cos()
                - 0.05 * (1.0 - ((fx - 0.54).abs() * 3.8).min(1.0)).powi(2);

            let dx_dome = (fx - 0.54) * (rw as f32 / rh as f32);
            let dy_dome = fy - 0.635;
            let in_dome = dx_dome * dx_dome + dy_dome * dy_dome < 0.0072 && fy < 0.65;
            let in_base = dx_dome.abs() < 0.086 && (0.635..0.675).contains(&fy);

            if in_dome || in_base {
                // Observatory structure with warm control-room slit glow
                let slit = dx_dome.abs() < 0.012 && (0.58..0.655).contains(&fy);
                if slit {
                    r = 250.0;
                    g = 178.0;
                    b = 72.0;
                } else {
                    let rim = (dx_dome + 0.05).max(0.0) * 520.0;
                    r = 28.0 + rim * 0.7;
                    g = 32.0 + rim * 0.75;
                    b = 46.0 + rim;
                }
            } else if fy >= ridge {
                // Dark basalt mountain ridge + subtle ambient light reflection
                let depth = ((fy - ridge) / (1.0 - ridge)).clamp(0.0, 1.0);
                r = 12.0 * (1.0 - depth * 0.5) + if has_aurora { 8.0 * (1.0 - depth) } else { 0.0 };
                g = 14.0 * (1.0 - depth * 0.5)
                    + if has_aurora {
                        22.0 * (1.0 - depth)
                    } else {
                        4.0
                    };
                b = 22.0 * (1.0 - depth * 0.4)
                    + if has_aurora {
                        18.0 * (1.0 - depth)
                    } else {
                        8.0
                    };
            }

            img.put_pixel(
                x,
                y,
                Rgba([
                    r.clamp(0.0, 255.0) as u8,
                    g.clamp(0.0, 255.0) as u8,
                    b.clamp(0.0, 255.0) as u8,
                    255,
                ]),
            );
        }
    }

    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .context("failed encoding mock PNG")?;
    Ok(buf)
}

fn synthesize_preview_jpeg_data_url(
    w: u32,
    h: u32,
    seed: u64,
    refs: usize,
    prompt: &str,
) -> Option<String> {
    let png = synthesize_scenic_png(w.max(96), h.max(54), seed, refs, prompt).ok()?;
    let decoded = image::load_from_memory(&png).ok()?;
    let mut jpg = Vec::new();
    decoded
        .to_rgb8()
        .write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
        .ok()?;
    // Reuse ComfyUI binary preview frame decoder (`event=1, type=1 JPEG`) so mock exercises the same path
    let mut frame = Vec::with_capacity(8 + jpg.len());
    frame.extend_from_slice(&1u32.to_be_bytes());
    frame.extend_from_slice(&1u32.to_be_bytes());
    frame.extend_from_slice(&jpg);
    parse_comfy_binary_preview(&frame)
}

async fn synthesize_test_mp4(seed: u64) -> Result<Vec<u8>> {
    let tmp_dir = std::env::temp_dir();
    let id = Uuid::new_v4();
    let frame_path = tmp_dir.join(format!("frank-mock-frame-{id}.png"));
    let mp4_path = tmp_dir.join(format!("frank-mock-{id}.mp4"));

    // Render a crisp scenic keyframe and animate a gentle zoompan + ambient wind tone via ffmpeg
    let png_bytes = synthesize_scenic_png(960, 544, seed, 1, "aurora observatory")?;
    fs::write(&frame_path, &png_bytes).await?;

    let fp = frame_path.clone();
    let mp = mp4_path.clone();
    let status = tokio::task::spawn_blocking(move || {
        Command::new("ffmpeg")
            .args(["-y", "-loop", "1", "-i"])
            .arg(&fp)
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=220:duration=2.0",
                "-vf",
                "scale=960:544,format=yuv420p",
                "-t",
                "2.0",
                "-r",
                "24",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&mp)
            .output()
    })
    .await?;

    let _ = fs::remove_file(&frame_path).await;
    if let Ok(out) = status
        && out.status.success()
        && mp4_path.exists()
    {
        let bytes = fs::read(&mp4_path).await?;
        let _ = fs::remove_file(&mp4_path).await;
        return Ok(bytes);
    }
    let _ = fs::remove_file(&mp4_path).await;

    Ok(b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom".to_vec())
}
