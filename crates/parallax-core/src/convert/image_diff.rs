//! Pixel comparison of raster images; SVG is passed through for rendering.

use std::io::Cursor;

use image::{AnimationDecoder, DynamicImage, ImageFormat, RgbaImage};
use rayon::prelude::*;
use serde::Serialize;

use crate::{Error, Result};

/// Mask row, number of differing pixels and the x range they span.
type RowDiff = (Vec<u8>, u64, Option<(u32, u32)>);

/// Images above this many pixels are shown without a difference mask.
const MAX_MASK_PIXELS: u64 = 120_000_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSide {
    pub mime: String,
    /// Bytes the web view can display directly (the original file, or a PNG re-encoding).
    #[serde(skip)]
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub format: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageDiff {
    pub left: Option<ImageSide>,
    pub right: Option<ImageSide>,
    /// PNG of the same size as the images: differing pixels opaque, the rest transparent.
    #[serde(skip)]
    pub mask: Option<Vec<u8>>,
    pub different_pixels: u64,
    pub total_pixels: u64,
    /// x, y, width, height of the area that contains all differences.
    pub bounds: Option<[u32; 4]>,
    /// SVG paths in image pixels of the tiles that hold differing pixels: their
    /// area and its outline. Drawn over the images side by side, these keep them
    /// recognizable however much differs, where the pixel mask would cover them.
    pub area: Option<String>,
    pub outline: Option<String>,
    pub note: Option<String>,
}

/// The images are divided into at most this many tiles across and down for the outline.
const OUTLINE_TILES: u32 = 128;

/// SVG paths of the area of the tiles in `set` (row-major, `cols` × `rows` tiles of
/// `size` pixels, cut at `w` × `h`) and of its outline.
fn tile_paths(set: &[bool], cols: u32, rows: u32, size: u32, w: u32, h: u32) -> (String, String) {
    use std::fmt::Write as _;
    let at = |c: i64, r: i64| {
        c >= 0 && r >= 0 && c < cols as i64 && r < rows as i64 && set[(r as u32 * cols + c as u32) as usize]
    };
    let (x, y) = (|c: u32| (c * size).min(w), |r: u32| (r * size).min(h));
    let (mut area, mut outline) = (String::new(), String::new());
    for r in 0..rows {
        let mut c = 0;
        while c < cols {
            if !at(c as i64, r as i64) {
                c += 1;
                continue;
            }
            let start = c;
            while c < cols && at(c as i64, r as i64) {
                c += 1;
            }
            let _ = write!(area, "M{} {}H{}V{}H{}Z", x(start), y(r), x(c), y(r + 1), x(start));
        }
    }
    // Edges between a differing tile and one that is not, merged into runs.
    for r in 0..=rows {
        let mut c = 0;
        while c < cols {
            let edge = |c: u32| at(c as i64, r as i64 - 1) != at(c as i64, r as i64);
            if !edge(c) {
                c += 1;
                continue;
            }
            let start = c;
            while c < cols && edge(c) {
                c += 1;
            }
            let _ = write!(outline, "M{} {}H{}", x(start), y(r), x(c));
        }
    }
    for c in 0..=cols {
        let mut r = 0;
        while r < rows {
            let edge = |r: u32| at(c as i64 - 1, r as i64) != at(c as i64, r as i64);
            if !edge(r) {
                r += 1;
                continue;
            }
            let start = r;
            while r < rows && edge(r) {
                r += 1;
            }
            let _ = write!(outline, "M{} {}V{}", x(c), y(start), y(r));
        }
    }
    (area, outline)
}

fn browser_mime(format: ImageFormat) -> Option<&'static str> {
    Some(match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::WebP => "image/webp",
        ImageFormat::Bmp => "image/bmp",
        ImageFormat::Ico => "image/x-icon",
        _ => return None,
    })
}

fn encode_png(img: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
        &mut out,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Adaptive,
    );
    img.write_with_encoder(encoder).map_err(|e| Error::Unsupported(format!("PNG: {e}")))?;
    Ok(out.into_inner())
}

/// The image as decoded, when its channels have more than 8 bits.
fn deep(img: DynamicImage) -> Option<DynamicImage> {
    (img.color().bytes_per_pixel() > img.color().channel_count()).then_some(img)
}

/// Per pixel, whether it differs in all bits the images have; `None` when both
/// have 8 bits per channel, which the 8-bit comparison covers.
fn deep_differences(a: (&RgbaImage, Option<DynamicImage>), b: (&RgbaImage, Option<DynamicImage>)) -> Option<Vec<bool>> {
    if a.1.is_none() && b.1.is_none() {
        return None;
    }
    let whole = |(eight, deep): (&RgbaImage, Option<DynamicImage>)| {
        deep.unwrap_or_else(|| DynamicImage::ImageRgba8(eight.clone()))
    };
    let (a, b) = (whole(a), whole(b));
    let float = |img: &DynamicImage| matches!(img, DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_));
    Some(if float(&a) || float(&b) {
        let bits = |p: &image::Rgba<f32>| p.0.map(f32::to_bits);
        a.to_rgba32f().pixels().zip(b.to_rgba32f().pixels()).map(|(p, q)| bits(p) != bits(q)).collect()
    } else {
        a.to_rgba16().pixels().zip(b.to_rgba16().pixels()).map(|(p, q)| p != q).collect()
    })
}

/// What differs in images beyond the first of a file: the frames of an animation,
/// the pages of a TIFF, the sizes of an icon. What cannot be decoded counts as
/// different, as nothing shows that it is the same.
fn later_images_differ(left: &[u8], right: &[u8]) -> Option<&'static str> {
    let (lf, rf) = (image::guess_format(left).ok()?, image::guess_format(right).ok()?);
    if lf == ImageFormat::Ico && rf == ImageFormat::Ico {
        let (l, r) = (icon_images(left), icon_images(right));
        return ((l.len() > 1 || r.len() > 1) && l != r)
            .then_some("The icons hold several sizes, and not all of them are stored alike");
    }
    if lf == ImageFormat::Tiff || rf == ImageFormat::Tiff {
        return (!same_pages(left, right, [lf, rf]).unwrap_or(false))
            .then_some("The first pages are equal, but later pages differ");
    }
    (!same_frames(frames(left, lf), frames(right, rf)))
        .then_some("The first frames are equal, but later frames or their timing differ")
}

/// The images of an icon file, each with its entry in the directory less its offset.
fn icon_images(data: &[u8]) -> Vec<(&[u8], &[u8])> {
    let count = data.get(4..6).map_or(0, |n| u16::from_le_bytes([n[0], n[1]]) as usize);
    let mut images: Vec<_> = data
        .get(6..)
        .unwrap_or_default()
        .as_chunks::<16>()
        .0
        .iter()
        .take(count)
        .map(|entry| {
            let number =
                |at: usize| u32::from_le_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]]) as usize;
            let (size, offset) = (number(8), number(12));
            (&entry[..8], data.get(offset..offset.saturating_add(size)).unwrap_or_default())
        })
        .collect();
    images.sort_unstable();
    images
}

/// The frames of an animated image; `None` for a still one.
fn frames(data: &[u8], format: ImageFormat) -> Option<image::Frames<'_>> {
    let data = Cursor::new(data);
    match format {
        ImageFormat::Gif => Some(image::codecs::gif::GifDecoder::new(data).ok()?.into_frames()),
        ImageFormat::WebP => {
            let decoder = image::codecs::webp::WebPDecoder::new(data).ok()?;
            decoder.has_animation().then(|| decoder.into_frames())
        }
        ImageFormat::Png => {
            let decoder = image::codecs::png::PngDecoder::new(data).ok()?;
            decoder.is_apng().ok()?.then(|| decoder.apng().ok()).flatten().map(AnimationDecoder::into_frames)
        }
        _ => None,
    }
}

fn same_frames(left: Option<image::Frames<'_>>, right: Option<image::Frames<'_>>) -> bool {
    let (mut left, mut right) = match (left, right) {
        (None, None) => return true,
        (Some(l), Some(r)) => (l, r),
        // An animation of one frame is a still image.
        (Some(one), None) | (None, Some(one)) => return one.take(2).count() < 2,
    };
    let (mut count, mut same_timing) = (0, true);
    loop {
        match (left.next(), right.next()) {
            // How long a frame is shown means nothing when it is the only one.
            (None, None) => return same_timing || count < 2,
            (Some(Ok(l)), Some(Ok(r))) => {
                count += 1;
                same_timing &= l.delay() == r.delay();
                if l.buffer() != r.buffer() || (l.left(), l.top()) != (r.left(), r.top()) {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// Whether the pages of two files are the same, where one that is no TIFF has one.
fn same_pages(left: &[u8], right: &[u8], formats: [ImageFormat; 2]) -> Option<bool> {
    let open = |data, format| match format {
        ImageFormat::Tiff => tiff::decoder::Decoder::new(Cursor::new(data)).ok().map(Some),
        _ => Some(None),
    };
    match (open(left, formats[0])?, open(right, formats[1])?) {
        (Some(mut l), Some(mut r)) => loop {
            match (l.more_images(), r.more_images()) {
                (false, false) => return Some(true),
                (true, true) => {}
                _ => return Some(false),
            }
            l.next_image().ok()?;
            r.next_image().ok()?;
            if l.dimensions().ok()? != r.dimensions().ok()?
                || l.colortype().ok()? != r.colortype().ok()?
                || l.read_image().ok()?.as_buffer(0).as_bytes() != r.read_image().ok()?.as_buffer(0).as_bytes()
            {
                return Some(false);
            }
        },
        (Some(one), None) | (None, Some(one)) => Some(!one.more_images()),
        (None, None) => Some(true),
    }
}

fn load(data: &[u8]) -> Result<(ImageSide, RgbaImage, Option<DynamicImage>)> {
    let format = image::guess_format(data).map_err(|e| Error::Unsupported(format!("image: {e}")))?;
    let img =
        image::load_from_memory_with_format(data, format).map_err(|e| Error::Unsupported(format!("image: {e}")))?;
    let rgba = img.to_rgba8();
    let (mime, bytes) = match browser_mime(format) {
        Some(mime) => (mime.to_string(), data.to_vec()),
        None => ("image/png".to_string(), encode_png(&rgba)?),
    };
    let side = ImageSide { mime, bytes, width: rgba.width(), height: rgba.height(), format: format!("{format:?}") };
    Ok((side, rgba, deep(img)))
}

fn svg_side(data: &[u8]) -> ImageSide {
    ImageSide { mime: "image/svg+xml".into(), bytes: data.to_vec(), width: 0, height: 0, format: "SVG".into() }
}

pub fn image_diff(name: &str, left: Option<&[u8]>, right: Option<&[u8]>) -> Result<ImageDiff> {
    if name.to_ascii_lowercase().ends_with(".svg") {
        return Ok(ImageDiff {
            left: left.map(svg_side),
            right: right.map(svg_side),
            note: Some("SVG is shown rendered; pixels are not compared".into()),
            ..Default::default()
        });
    }
    let later = left.zip(right);
    let mut left = left.map(load).transpose()?;
    let mut right = right.map(load).transpose()?;
    let mut diff = ImageDiff::default();
    if let (Some((_, a, deep_a)), Some((_, b, deep_b))) = (&mut left, &mut right) {
        if a.dimensions() != b.dimensions() {
            diff.note = Some(format!("Sizes differ: {}×{} vs {}×{}", a.width(), a.height(), b.width(), b.height()));
        } else if (a.width() as u64 * a.height() as u64) > MAX_MASK_PIXELS {
            diff.note = Some("The image is too large for a pixel comparison".into());
        } else {
            let (w, h) = a.dimensions();
            diff.total_pixels = w as u64 * h as u64;
            let deep = deep_differences((a, deep_a.take()), (b, deep_b.take()));
            // Rows are compared in parallel; each yields its mask row and differing span.
            let rows: Vec<RowDiff> = (0..h)
                .into_par_iter()
                .map(|y| {
                    let start = (y * w * 4) as usize;
                    let (ra, rb) =
                        (&a.as_raw()[start..start + w as usize * 4], &b.as_raw()[start..start + w as usize * 4]);
                    let mut mask = vec![0u8; w as usize * 4];
                    let (mut count, mut span) = (0u64, None::<(u32, u32)>);
                    for x in 0..w as usize {
                        let in_depth = deep.as_ref().is_some_and(|d| d[y as usize * w as usize + x]);
                        if in_depth || ra[x * 4..x * 4 + 4] != rb[x * 4..x * 4 + 4] {
                            mask[x * 4..x * 4 + 4].copy_from_slice(&[255, 0, 90, 255]);
                            count += 1;
                            let x = x as u32;
                            span = Some(span.map_or((x, x), |(lo, hi)| (lo.min(x), hi.max(x))));
                        }
                    }
                    (mask, count, span)
                })
                .collect();
            let mut bounds: Option<[u32; 4]> = None;
            let mut mask = Vec::with_capacity(diff.total_pixels as usize * 4);
            for (y, (row, count, span)) in rows.into_iter().enumerate() {
                mask.extend_from_slice(&row);
                diff.different_pixels += count;
                if let Some((lo, hi)) = span {
                    let y = y as u32;
                    bounds = Some(match bounds {
                        None => [lo, y, hi, y],
                        Some([x0, y0, x1, _]) => [x0.min(lo), y0, x1.max(hi), y],
                    });
                }
            }
            diff.bounds = bounds.map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0 + 1, y1 - y0 + 1]);
            if diff.different_pixels > 0 {
                let size = w.max(h).div_ceil(OUTLINE_TILES).max(4);
                let (cols, rows) = (w.div_ceil(size), h.div_ceil(size));
                let mut set = vec![false; (cols * rows) as usize];
                for (i, px) in mask.as_chunks::<4>().0.iter().enumerate() {
                    if px[3] != 0 {
                        let (px_x, px_y) = (i as u32 % w, i as u32 / w);
                        set[((px_y / size) * cols + px_x / size) as usize] = true;
                    }
                }
                let (area, outline) = tile_paths(&set, cols, rows, size, w, h);
                (diff.area, diff.outline) = (Some(area), Some(outline));
                let img = RgbaImage::from_raw(w, h, mask).expect("mask has the image size");
                diff.mask = Some(encode_png(&img)?);
            } else {
                diff.note = later.and_then(|(l, r)| later_images_differ(l, r)).map(str::to_string);
            }
        }
    }
    diff.left = left.map(|(s, ..)| s);
    diff.right = right.map(|(s, ..)| s);
    Ok(diff)
}

/// Whether two encoded images have identical pixels, in every frame or page.
pub fn pixels_equal(left: &[u8], right: &[u8]) -> Option<bool> {
    let (a, b) = (image::load_from_memory(left).ok()?, image::load_from_memory(right).ok()?);
    let (a8, b8) = (a.to_rgba8(), b.to_rgba8());
    if a8.dimensions() != b8.dimensions() || a8.as_raw() != b8.as_raw() {
        return Some(false);
    }
    let deep = deep_differences((&a8, deep(a)), (&b8, deep(b)));
    Some(!deep.is_some_and(|d| d.contains(&true)) && later_images_differ(left, right).is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gif(frames: &[([u8; 4], u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut out);
        for &(color, ms) in frames {
            let img = RgbaImage::from_pixel(4, 4, image::Rgba(color));
            let delay = image::Delay::from_numer_denom_ms(ms, 1);
            encoder.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).unwrap();
        }
        drop(encoder);
        out
    }

    fn note(a: &[u8], b: &[u8]) -> Option<String> {
        let diff = image_diff("a", Some(a), Some(b)).unwrap();
        assert_eq!(pixels_equal(a, b).unwrap(), diff.note.is_none() && diff.different_pixels == 0);
        diff.note
    }

    #[test]
    fn later_frames_count() {
        const RED: [u8; 4] = [255, 0, 0, 255];
        const BLUE: [u8; 4] = [0, 0, 255, 255];
        let two = gif(&[(RED, 50), (BLUE, 50)]);
        assert_eq!(note(&two, &two), None);
        assert!(note(&two, &gif(&[(RED, 50), (RED, 50)])).is_some(), "another second frame");
        assert!(note(&two, &gif(&[(RED, 50)])).is_some(), "one frame less");
        assert!(note(&two, &gif(&[(RED, 50), (BLUE, 90)])).is_some(), "another speed");
        assert_eq!(note(&gif(&[(RED, 50)]), &gif(&[(RED, 90)])), None, "a still image has no speed");
        let still = encode_png(&RgbaImage::from_pixel(4, 4, image::Rgba(RED))).unwrap();
        assert_eq!(note(&gif(&[(RED, 50)]), &still), None, "a still GIF and a PNG");
        assert!(note(&two, &still).is_some(), "an animation and a PNG");
    }

    #[test]
    fn later_pages_count() {
        let tiff = |pages: &[u8]| {
            let mut out = Cursor::new(Vec::new());
            let mut encoder = tiff::encoder::TiffEncoder::new(&mut out).unwrap();
            for &grey in pages {
                encoder.write_image::<tiff::encoder::colortype::Gray8>(4, 4, &[grey; 16]).unwrap();
            }
            out.into_inner()
        };
        assert_eq!(note(&tiff(&[1, 2]), &tiff(&[1, 2])), None);
        assert!(note(&tiff(&[1, 2]), &tiff(&[1, 3])).is_some());
        assert!(note(&tiff(&[1, 2]), &tiff(&[1])).is_some());
    }

    #[test]
    fn all_bits_of_a_channel_count() {
        let png = |grey: u16| {
            let img = image::ImageBuffer::from_pixel(4, 4, image::Luma([grey]));
            let mut out = Cursor::new(Vec::new());
            DynamicImage::ImageLuma16(img).write_to(&mut out, ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let diff = image_diff("a.png", Some(&png(1000)), Some(&png(1001))).unwrap();
        assert_eq!((diff.different_pixels, diff.note), (16, None));
        assert_eq!(pixels_equal(&png(1000), &png(1001)), Some(false));
        // The same grey with 8 and with 16 bits.
        let eight = encode_png(&RgbaImage::from_pixel(4, 4, image::Rgba([7, 7, 7, 255]))).unwrap();
        assert_eq!(pixels_equal(&png(7 * 257), &eight), Some(true));
    }

    #[test]
    fn outline_marks_the_differing_area_only() {
        // One tile of four differs: its square, outlined.
        let (area, outline) = tile_paths(&[false, true, false, false], 2, 2, 8, 16, 16);
        assert_eq!(area, "M8 0H16V8H8Z");
        assert_eq!(outline, "M8 0H16M8 8H16M8 0V8M16 0V8");
        // All differ: the outline is the image's border, nothing inside.
        let (_, outline) = tile_paths(&[true; 4], 2, 2, 8, 16, 12);
        assert_eq!(outline, "M0 0H16M0 12H16M0 0V12M16 0V12");
    }
}
