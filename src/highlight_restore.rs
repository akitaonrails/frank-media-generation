//! Keep a highlighted-region edit inside the highlight: everything outside the user's feathered
//! red-brush mask is restored to the original `<Picture 1>` pixels.
//!
//! The studio's "Mark area" guide is `<Picture 1>` (downscaled to ≤1024 px) with `#ff3b3b`
//! strokes blended over it at 48% opacity. The mask is recovered by comparing the guide with
//! the source at the same size: per pixel, the best-fit blend amount `a` in
//! `guide = source + a · (red − source)`.

use anyhow::{Context, Result};
use image::{
    DynamicImage, GrayImage, ImageFormat, Luma, RgbImage,
    imageops::{self, FilterType},
};
use std::io::Cursor;

/// Brush color used by the studio highlighter (`#ff3b3b`).
const BRUSH_RGB: [f32; 3] = [255.0, 59.0, 59.0];
/// Strokes are drawn at 48% opacity: half of that separates stroke from noise.
const STROKE_ALPHA_THRESHOLD: f32 = 0.24;

/// Why a restore was skipped (the edit is then kept as the model returned it).
#[derive(Debug, PartialEq, Eq)]
pub enum Skip {
    /// The guide has no detectable strokes, or they cover nearly the whole picture.
    NoUsableMask,
    /// The edit changed the picture's shape, so pixels no longer line up.
    Reframed,
}

/// Open an image with its EXIF orientation applied (as browsers and ComfyUI `LoadImage` do).
pub fn open_oriented(path: &std::path::Path) -> Result<DynamicImage> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// Recover the highlight mask at the guide's resolution (255 = inside a stroke).
pub fn guide_mask(source: &DynamicImage, guide: &DynamicImage) -> GrayImage {
    let guide = guide.to_rgb8();
    let (w, h) = guide.dimensions();
    let source = source.resize_exact(w, h, FilterType::Triangle).to_rgb8();
    GrayImage::from_fn(w, h, |x, y| {
        let g = guide.get_pixel(x, y).0;
        let s = source.get_pixel(x, y).0;
        let (mut num, mut den) = (0.0f32, 0.0f32);
        for c in 0..3 {
            let toward_red = BRUSH_RGB[c] - f32::from(s[c]);
            num += (f32::from(g[c]) - f32::from(s[c])) * toward_red;
            den += toward_red * toward_red;
        }
        // Pixels that are already brush-red carry no signal; the dilation below covers them.
        let alpha = if den > 900.0 { num / den } else { 0.0 };
        Luma([if alpha > STROKE_ALPHA_THRESHOLD {
            255
        } else {
            0
        }])
    })
}

/// Square max filter (separable) with the given radius.
fn dilate(mask: &GrayImage, radius: u32) -> GrayImage {
    let (w, h) = mask.dimensions();
    let r = radius as i64;
    let pass = |src: &GrayImage, horizontal: bool| {
        GrayImage::from_fn(w, h, |x, y| {
            let mut best = 0u8;
            for d in -r..=r {
                let (sx, sy) = if horizontal {
                    (x as i64 + d, y as i64)
                } else {
                    (x as i64, y as i64 + d)
                };
                if sx >= 0 && sy >= 0 && sx < w as i64 && sy < h as i64 {
                    best = best.max(src.get_pixel(sx as u32, sy as u32).0[0]);
                    if best == 255 {
                        break;
                    }
                }
            }
            Luma([best])
        })
    };
    pass(&pass(mask, true), false)
}

/// Blend `edited` with `source` so only the (dilated, feathered) highlighted region keeps the
/// edit. Returns PNG bytes, or why the restore does not apply.
pub fn restore_outside_highlight(
    edited_bytes: &[u8],
    source: &DynamicImage,
    guide: &DynamicImage,
) -> Result<std::result::Result<Vec<u8>, Skip>> {
    let edited = image::load_from_memory(edited_bytes)
        .context("decode edited image")?
        .to_rgb8();
    let (ew, eh) = edited.dimensions();
    let source_ratio = f64::from(source.width()) / f64::from(source.height().max(1));
    let edited_ratio = f64::from(ew) / f64::from(eh.max(1));
    if (source_ratio / edited_ratio - 1.0).abs() > 0.02 {
        return Ok(Err(Skip::Reframed));
    }

    let mask = guide_mask(source, guide);
    let (gw, gh) = mask.dimensions();
    let covered = mask.pixels().filter(|p| p.0[0] > 0).count() as f64 / f64::from(gw * gh);
    if !(0.0005..=0.9).contains(&covered) {
        return Ok(Err(Skip::NoUsableMask));
    }

    // Close small gaps (strokes over red-ish pixels), then feather the border at output size.
    let short_side = gw.min(gh);
    let mask = dilate(&mask, (short_side / 64).max(2));
    let mask = imageops::resize(&mask, ew, eh, FilterType::Triangle);
    let feather = (ew.min(eh) as f32 / 96.0).max(3.0);
    let mask = imageops::blur(&mask, feather);

    let source = source.resize_exact(ew, eh, FilterType::Lanczos3).to_rgb8();
    let out = RgbImage::from_fn(ew, eh, |x, y| {
        let m = f32::from(mask.get_pixel(x, y).0[0]) / 255.0;
        let e = edited.get_pixel(x, y).0;
        let s = source.get_pixel(x, y).0;
        image::Rgb(std::array::from_fn(|c| {
            (m * f32::from(e[c]) + (1.0 - m) * f32::from(s[c])).round() as u8
        }))
    });
    let mut png = Vec::new();
    DynamicImage::ImageRgb8(out)
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .context("encode restored image")?;
    Ok(Ok(png))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn gradient(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(w, h, |x, y| {
            Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 120])
        }))
    }

    /// The studio's guide: source downscaled, a 48% `#ff3b3b` disc painted at (cx, cy).
    fn guide_with_disc(
        source: &DynamicImage,
        w: u32,
        h: u32,
        cx: u32,
        cy: u32,
        r: u32,
    ) -> DynamicImage {
        let mut g = source.resize_exact(w, h, FilterType::Triangle).to_rgb8();
        for (x, y, p) in g.enumerate_pixels_mut() {
            let (dx, dy) = (x as i64 - cx as i64, y as i64 - cy as i64);
            if dx * dx + dy * dy <= (r * r) as i64 {
                for c in 0..3 {
                    p.0[c] = (0.52 * f32::from(p.0[c]) + 0.48 * BRUSH_RGB[c]).round() as u8;
                }
            }
        }
        DynamicImage::ImageRgb8(g)
    }

    #[test]
    fn only_the_highlighted_region_keeps_the_edit() {
        let source = gradient(1600, 1200);
        let guide = guide_with_disc(&source, 800, 600, 200, 150, 60);
        let mask = guide_mask(&source, &guide);
        assert_eq!(mask.get_pixel(200, 150).0[0], 255);
        assert_eq!(mask.get_pixel(600, 450).0[0], 0);

        // The model "edited" the whole picture flat blue (and returned it at a new size).
        let edited = DynamicImage::ImageRgb8(RgbImage::from_pixel(1200, 900, Rgb([0, 0, 255])));
        let mut bytes = Vec::new();
        edited
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        let out = restore_outside_highlight(&bytes, &source, &guide)
            .unwrap()
            .unwrap();
        let out = image::load_from_memory(&out).unwrap().to_rgb8();
        assert_eq!(out.dimensions(), (1200, 900));
        // Inside the stroke: the edit.
        assert_eq!(out.get_pixel(300, 225).0, [0, 0, 255]);
        // Far outside: the original pixels.
        let original = source
            .resize_exact(1200, 900, FilterType::Lanczos3)
            .to_rgb8();
        let (o, s) = (out.get_pixel(900, 700).0, original.get_pixel(900, 700).0);
        assert!((0..3).all(|c| o[c].abs_diff(s[c]) <= 1), "{o:?} vs {s:?}");
    }

    #[test]
    fn reframed_edits_and_blank_guides_are_left_alone() {
        let source = gradient(1600, 1200);
        let guide = guide_with_disc(&source, 800, 600, 200, 150, 60);
        let wide = DynamicImage::ImageRgb8(RgbImage::new(1600, 900));
        let mut bytes = Vec::new();
        wide.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        assert_eq!(
            restore_outside_highlight(&bytes, &source, &guide).unwrap(),
            Err(Skip::Reframed)
        );

        let blank = source.resize_exact(800, 600, FilterType::Triangle);
        let same = DynamicImage::ImageRgb8(RgbImage::new(1600, 1200));
        let mut bytes = Vec::new();
        same.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        assert_eq!(
            restore_outside_highlight(&bytes, &source, &blank).unwrap(),
            Err(Skip::NoUsableMask)
        );
    }
}
