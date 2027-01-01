//! Compute exact RGBA differences at source resolution. Only bounded, static
//! PNGs reach the page, even when the original was an animated image.
use super::super::{MAX_SOURCE, viewer_policy};
use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use image::{ExtendedColorType, GrayImage, ImageEncoder, ImageReader, RgbaImage, imageops};
use serde_json::{Value, json};
use std::io::Cursor;

type Input = (&'static str, Option<Vec<u8>>);
const MAX_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_EDGE: u32 = 8192;

fn check_size(w: u32, h: u32) -> Result<()> {
    ensure!(w > 0 && h > 0, "No image to compare");
    ensure!(
        w <= MAX_EDGE && h <= MAX_EDGE && u64::from(w) * u64::from(h) <= MAX_PIXELS,
        "Comparison image exceeds 16 megapixels or 8,192 pixels per edge"
    );
    Ok(())
}

fn decode(bytes: Option<Vec<u8>>) -> Result<RgbaImage> {
    let Some(bytes) = bytes else {
        return Ok(RgbaImage::default());
    };
    ensure!(
        !bytes.starts_with(b"version https://git-lfs.github.com/spec/"),
        "Git LFS pointer found. This comparison needs image bytes in Git"
    );
    let format = image::guess_format(&bytes).context("Unrecognized image data")?;
    let read = || {
        let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_EDGE);
        limits.max_image_height = Some(MAX_EDGE);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        reader
    };
    let (w, h) = read()
        .into_dimensions()
        .context("Cannot read image dimensions")?;
    check_size(w, h)?;
    let rgba = read().decode().context("Cannot decode image")?.into_rgba8();
    ensure!(rgba.dimensions() == (w, h), "Unexpected image dimensions");
    Ok(rgba)
}

struct Comparison {
    left: RgbaImage,
    right: RgbaImage,
    w: u32,
    h: u32,
}

impl Comparison {
    fn new(left: RgbaImage, right: RgbaImage) -> Result<Self> {
        let w = left.width().max(right.width());
        let h = left.height().max(right.height());
        check_size(w, h)?;
        Ok(Self { left, right, w, h })
    }

    // A pixel missing on just one side counts as changed. The corner outside
    // both rectangles (e.g. comparing a landscape and a portrait) is skipped.
    // Pool the mask by maximum so an isolated change survives reduction.
    fn differences(&self, size: Size) -> (GrayImage, u32, u32) {
        let mut mask = GrayImage::new(size.w, size.h);
        let (mut changed, mut total) = (0, 0);
        for y in 0..self.h {
            for x in 0..self.w {
                let left = self.left.get_pixel_checked(x, y);
                let right = self.right.get_pixel_checked(x, y);
                if left.is_some() || right.is_some() {
                    total += 1;
                }
                if left != right {
                    changed += 1;
                    mask.put_pixel(x * size.w / self.w, y * size.h / self.h, image::Luma([255]));
                }
            }
        }
        (mask, changed, total)
    }

    fn render(&self, labels: (&str, &str), edge: u32) -> Result<String> {
        let size = Size::fit(self.w, self.h, edge);
        let (mask, changed, total) = self.differences(size);
        let before = size.plane(&self.left, self.w, self.h)?;
        let after = size.plane(&self.right, self.w, self.h)?;
        let difference = size.png(&mask, ExtendedColorType::L8)?;
        let caption = |label: &str, image: &RgbaImage| {
            if image.width() == 0 {
                format!("{label} · Absent")
            } else {
                format!("{label} · {} × {}", image.width(), image.height())
            }
        };
        let style = include_str!("view.css");
        let controls = include_str!("view.js");
        Ok(format!(
            include_str!("view.html"),
            policy = viewer_policy(style, controls),
            before = before,
            after = after,
            difference = difference,
            left = caption(labels.0, &self.left),
            right = caption(labels.1, &self.right),
            percent = 100.0 * f64::from(changed) / f64::from(total),
            changed = changed,
            total = total,
            style = style,
            controls = controls
        ))
    }
}

#[derive(Clone, Copy)]
struct Size {
    w: u32,
    h: u32,
}

impl Size {
    fn fit(w: u32, h: u32, edge: u32) -> Self {
        let divisor = w.max(h).max(edge);
        Self {
            w: (w * edge / divisor).max(1),
            h: (h * edge / divisor).max(1),
        }
    }

    fn png(self, bytes: &[u8], color: ExtendedColorType) -> Result<String> {
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png).write_image(bytes, self.w, self.h, color)?;
        Ok(base64::engine::general_purpose::STANDARD.encode(png))
    }

    fn plane(self, src: &RgbaImage, w: u32, h: u32) -> Result<String> {
        let mut canvas = RgbaImage::new(self.w, self.h);
        if src.width() != 0 {
            let sw = (src.width() * self.w / w).max(1);
            let sh = (src.height() * self.h / h).max(1);
            if (sw, sh) == src.dimensions() {
                imageops::replace(&mut canvas, src, 0, 0);
            } else {
                let small = imageops::thumbnail(src, sw, sh);
                imageops::replace(&mut canvas, &small, 0, 0);
            }
        }
        self.png(&canvas, ExtendedColorType::Rgba8)
    }
}

pub(super) fn page((a, left): Input, (b, right): Input) -> Result<Value> {
    let comparison = Comparison::new(decode(left)?, decode(right)?)?;
    let mut html = comparison.render((a, b), 1280)?;
    if html.len() > MAX_SOURCE {
        html = comparison.render((a, b), 768)?;
    }
    ensure!(html.len() <= MAX_SOURCE, "Image comparison exceeds 8 MiB");
    Ok(json!({"html":html}))
}

#[cfg(test)]
mod tests {
    use super::{Comparison, Size, check_size};
    use image::{Rgba, RgbaImage};

    #[test]
    fn a_single_changed_pixel_survives_fitting_the_mask_to_the_preview() {
        let old = RgbaImage::new(40, 20);
        let mut new = old.clone();
        new.put_pixel(23, 18, Rgba([4, 5, 6, 255]));
        let compare = Comparison::new(old, new).unwrap();
        let (mask, changed, total) = compare.differences(Size::fit(40, 20, 8));
        assert_eq!((changed, total), (1, 800));
        assert_eq!(mask.dimensions(), (8, 4));
        assert_eq!(mask.get_pixel(4, 3).0[0], 255);
        assert_eq!(mask.as_raw().iter().filter(|v| **v > 0).count(), 1);
    }

    #[test]
    fn two_narrow_images_cannot_force_an_oversized_shared_canvas() {
        assert!(check_size(0, 0).is_err());
        assert!(check_size(8193, 1).is_err());
        assert!(check_size(4096, 4096).is_ok());
        assert!(Comparison::new(RgbaImage::new(8192, 2), RgbaImage::new(2, 8192)).is_err());
    }
}
