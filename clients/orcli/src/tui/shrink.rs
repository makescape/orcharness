//! An image too large for the harness, made to fit before it is sent, the way OpenCode does
//! (`packages/core/src/image/photon-normalize.ts`): scaled down to the longest side the harness
//! takes, then a quarter smaller each time, until one encoding is under its size limit. JPEG at
//! falling qualities first; PNG first for an image with transparency, which JPEG would lose.
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader};
use std::io::Cursor;

const JPEG_QUALITIES: [u8; 4] = [80, 70, 55, 40];
/// Sizes tried before giving up, each a quarter smaller than the one before.
const SIZES: usize = 32;

/// `bytes` within `max_edge` pixels on their longest side and `max_bytes` bytes, and their new
/// media type when they changed. Unchanged when they already fit, when they cannot be decoded,
/// or when no size fits: the harness then says what it refuses.
pub fn fit(bytes: Vec<u8>, max_edge: u32, max_bytes: usize) -> (Vec<u8>, Option<&'static str>) {
    let reader = || {
        ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .ok()
    };
    let Some((width, height)) = reader().and_then(|reader| reader.into_dimensions().ok()) else {
        return (bytes, None);
    };
    if width.max(height) <= max_edge && bytes.len() <= max_bytes {
        return (bytes, None);
    }
    let Some(image) = reader().and_then(|reader| reader.decode().ok()) else {
        return (bytes, None);
    };
    let transparent = transparent(&image);
    let scale = (f64::from(max_edge) / f64::from(width.max(height))).min(1.0);
    let mut size = (
        ((f64::from(width) * scale).round() as u32).max(1),
        ((f64::from(height) * scale).round() as u32).max(1),
    );
    for _ in 0..SIZES {
        let resized = match size == (width, height) {
            true => image.clone(),
            false => image.resize_exact(size.0, size.1, FilterType::Lanczos3),
        };
        let png = || encode_png(&resized).map(|data| (data, "image/png"));
        let jpegs = JPEG_QUALITIES
            .iter()
            .map(|quality| encode_jpeg(&resized, *quality).map(|data| (data, "image/jpeg")));
        let found = match transparent {
            true => std::iter::once(png())
                .chain(jpegs)
                .flatten()
                .find(|(data, _)| data.len() <= max_bytes),
            false => jpegs
                .chain(std::iter::once(png()))
                .flatten()
                .find(|(data, _)| data.len() <= max_bytes),
        };
        if let Some((data, media)) = found {
            return (data, Some(media));
        }
        let next = (((size.0 * 3) / 4).max(1), ((size.1 * 3) / 4).max(1));
        if next == size {
            break;
        }
        size = next;
    }
    (bytes, None)
}

/// Whether more than 5% of an evenly spaced grid of up to 64x64 pixels is see-through.
fn transparent(image: &DynamicImage) -> bool {
    if !image.color().has_alpha() {
        return false;
    }
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let (columns, rows) = (width.min(64), height.min(64));
    let mut clear = 0;
    for row in 0..rows {
        let y = ((u64::from(row) * 2 + 1) * u64::from(height) / (u64::from(rows) * 2)) as u32;
        for column in 0..columns {
            let x =
                ((u64::from(column) * 2 + 1) * u64::from(width) / (u64::from(columns) * 2)) as u32;
            if rgba.get_pixel(x, y)[3] < 250 {
                clear += 1;
            }
        }
    }
    clear * 20 > columns * rows
}

fn encode_png(image: &DynamicImage) -> Option<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

fn encode_jpeg(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(&image.to_rgb8())
        .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};

    fn png(image: DynamicImage) -> Vec<u8> {
        encode_png(&image).unwrap()
    }

    fn size_of(bytes: &[u8]) -> (u32, u32) {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap()
    }

    /// The screenshot the harness refused: 3180x1363 px, past its 3000 px.
    #[test]
    fn a_screenshot_past_the_longest_side_is_scaled_down_to_it_as_jpeg() {
        let shot = RgbImage::from_fn(3180, 1363, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 90])
        });
        let (data, media) = fit(png(shot.into()), 3000, 3_750_000);
        assert_eq!(media, Some("image/jpeg"));
        assert_eq!(size_of(&data), (3000, 1286));
        assert!(data.len() <= 3_750_000);
    }

    #[test]
    fn a_transparent_image_stays_png_and_one_that_fits_is_untouched() {
        let clear = RgbaImage::from_fn(400, 100, |x, _| Rgba([200, 10, 10, (x % 2 * 255) as u8]));
        let (data, media) = fit(png(clear.into()), 200, 3_750_000);
        assert_eq!(media, Some("image/png"));
        assert_eq!(size_of(&data), (200, 50));
        let small = png(RgbImage::new(10, 10).into());
        assert_eq!(fit(small.clone(), 200, 3_750_000), (small, None));
        // What cannot be decoded goes as it is: the harness says why it refuses it.
        assert_eq!(fit(vec![0u8; 50], 200, 10), (vec![0u8; 50], None));
    }

    /// Too heavy at the longest side, it gets smaller until one encoding fits.
    #[test]
    fn an_image_too_heavy_at_full_size_gets_smaller_until_it_fits() {
        let noise = RgbImage::from_fn(800, 800, |x, y| {
            let seed = x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503);
            Rgb([seed as u8, (seed >> 8) as u8, (seed >> 16) as u8])
        });
        let (data, media) = fit(png(noise.into()), 800, 60_000);
        assert_eq!(media, Some("image/jpeg"));
        assert!(data.len() <= 60_000 && size_of(&data).0 < 800);
    }
}
