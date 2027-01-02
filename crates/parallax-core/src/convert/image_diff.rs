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
    // Images of one kind are compared as they are, without a converted copy of each.
    if let (Some(a), Some(b)) = (&a.1, &b.1)
        && a.color() == b.color()
    {
        let size = a.color().bytes_per_pixel() as usize;
        let pixels = a.as_bytes().chunks(size).zip(b.as_bytes().chunks(size));
        return Some(pixels.map(|(p, q)| p != q).collect());
    }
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
        a.into_rgba32f().pixels().zip(b.into_rgba32f().pixels()).map(|(p, q)| bits(p) != bits(q)).collect()
    } else {
        a.into_rgba16().pixels().zip(b.into_rgba16().pixels()).map(|(p, q)| p != q).collect()
    })
}

/// What differs in images beyond the first of a file: the frames of an animation,
/// the pages of a TIFF, the sizes of an icon. What cannot be decoded counts as
/// different, as nothing shows that it is the same.
fn later_images_differ(left: &[u8], right: &[u8]) -> Option<&'static str> {
    let (lf, rf) = (image::guess_format(left).ok()?, image::guess_format(right).ok()?);
    let (same, what) = match (lf, rf) {
        (ImageFormat::Ico, ImageFormat::Ico) => (same_icons(left, right), "The icons differ in another of their sizes"),
        (ImageFormat::Tiff, ImageFormat::Tiff) => {
            (same_pages(left, right).unwrap_or(false), "The first pages are equal, but later pages differ")
        }
        _ => match (animation(left, lf), animation(right, rf)) {
            (Some(l), Some(r)) => {
                (same_frames(l, r), "The first frames are equal, but later frames, their timing or repetition differ")
            }
            // Of different kinds: the same only when neither holds more than one image.
            _ => (
                !holds_several(left, lf) && !holds_several(right, rf),
                "The first images are equal, but one file holds more of them",
            ),
        },
    };
    (!same).then_some(what)
}

/// Whether a file holds more than one image; one that cannot be read may.
fn holds_several(data: &[u8], format: ImageFormat) -> bool {
    match format {
        ImageFormat::Ico => icon_entries(data).is_none_or(|images| images.len() > 1),
        ImageFormat::Tiff => tiff::decoder::Decoder::new(Cursor::new(data)).map_or(true, |d| d.more_images()),
        _ => animation(data, format).is_some_and(|a| {
            let mut frames = a.frames;
            let first = frames.next();
            // An animated PNG can show another image where animations are not supported.
            let is_the_image = first.is_some_and(|frame| {
                let image = image::load_from_memory_with_format(data, format);
                frame.is_ok_and(|f| image.is_ok_and(|i| i.into_rgba8() == *f.buffer()))
            });
            !is_the_image || frames.next().is_some()
        }),
    }
}

/// The images of an icon file, each with its entry in the directory; `None` when
/// there are none, one is empty, or the file ends before one of them does.
fn icon_entries(data: &[u8]) -> Option<Vec<(&[u8; 16], &[u8])>> {
    let count = data.get(4..6).map(|n| u16::from_le_bytes([n[0], n[1]]) as usize)?;
    let entries = data.get(6..)?.as_chunks::<16>().0.get(..count)?;
    let number = |e: &[u8; 16], at: usize| u32::from_le_bytes([e[at], e[at + 1], e[at + 2], e[at + 3]]) as usize;
    let image = |e| data.get(number(e, 12)..)?.get(..number(e, 8)).filter(|image| !image.is_empty());
    let images: Option<Vec<_>> = entries.iter().map(|e| Some((e, image(e)?))).collect();
    images.filter(|images| !images.is_empty())
}

/// Whether two icon files hold the same images, in any order and encoding. One that
/// cannot be decoded is compared as it is stored; a file that is cut is not the same
/// as another.
fn same_icons(left: &[u8], right: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    // Only a hash of each image is kept, and one that several entries share is
    // decoded once: a small file can name thousands of large images.
    let images = |data: &[u8]| {
        let mut known = std::collections::HashMap::new();
        let mut images: Vec<(u32, u32, [u8; 32])> = icon_entries(data)?
            .into_iter()
            .map(|(entry, image)| {
                *known.entry(entry).or_insert_with(|| {
                    // As an icon file of its own, with the image right behind the directory.
                    let mut single = vec![0, 0, 1, 0, 1, 0];
                    single.extend_from_slice(&entry[..12]);
                    single.extend_from_slice(&22u32.to_le_bytes());
                    single.extend_from_slice(image);
                    match image::load_from_memory_with_format(&single, ImageFormat::Ico) {
                        Ok(img) => (img.width(), img.height(), Sha256::digest(img.into_rgba8().as_raw()).into()),
                        Err(_) => (0, 0, Sha256::digest([&entry[..8], image].concat()).into()),
                    }
                })
            })
            .collect();
        images.sort_unstable();
        Some(images)
    };
    images(left).is_some_and(|l| images(right).is_some_and(|r| l == r))
}

fn are_icons(left: &[u8], right: &[u8]) -> bool {
    [left, right].into_iter().all(|data| matches!(image::guess_format(data), Ok(ImageFormat::Ico)))
}

struct Animation<'a> {
    frames: image::Frames<'a>,
    repeats: image::metadata::LoopCount,
}

/// The frames of an animated image; `None` for a still one (but a GIF, which is
/// read as an animation of one frame).
fn animation(data: &[u8], format: ImageFormat) -> Option<Animation<'_>> {
    fn of<'a>(decoder: impl AnimationDecoder<'a>) -> Animation<'a> {
        Animation { repeats: decoder.loop_count(), frames: decoder.into_frames() }
    }
    let data = Cursor::new(data);
    match format {
        ImageFormat::Gif => Some(of(image::codecs::gif::GifDecoder::new(data).ok()?)),
        ImageFormat::WebP => {
            let decoder = image::codecs::webp::WebPDecoder::new(data).ok()?;
            decoder.has_animation().then(|| of(decoder))
        }
        ImageFormat::Png => {
            let decoder = image::codecs::png::PngDecoder::new(data).ok()?;
            decoder.is_apng().ok()?.then(|| decoder.apng().ok()).flatten().map(of)
        }
        _ => None,
    }
}

fn same_frames(mut left: Animation<'_>, mut right: Animation<'_>) -> bool {
    let mut count = 0;
    let times = |a: &Animation| match a.repeats {
        image::metadata::LoopCount::Infinite => 0,
        image::metadata::LoopCount::Finite(n) => n.get(),
    };
    let mut same_timing = times(&left) == times(&right);
    loop {
        match (left.frames.next(), right.frames.next()) {
            // Time and repetition mean nothing for a single frame.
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

/// The pixels of the current page, of all its colour planes: a file can store them one
/// after the other, and the decoder leaves out what is over its limit.
fn page_bytes(page: &mut tiff::decoder::Decoder<Cursor<&[u8]>>) -> Option<Vec<u8>> {
    let mut pixels = tiff::decoder::DecodingResult::U8(Vec::new());
    let layout = page.read_image_to_buffer(&mut pixels).ok()?;
    let bytes = pixels.as_buffer(0).as_bytes().to_vec();
    (bytes.len() >= layout.complete_len).then_some(bytes)
}

/// Whether the pages of two TIFF files are the same; `None` when one cannot be read.
fn same_pages(left: &[u8], right: &[u8]) -> Option<bool> {
    let open = |data| tiff::decoder::Decoder::new(Cursor::new(data)).ok();
    let (mut l, mut r) = (open(left)?, open(right)?);
    loop {
        match (l.more_images(), r.more_images()) {
            (false, false) => return Some(true),
            (true, true) => {}
            _ => return Some(false),
        }
        l.next_image().ok()?;
        r.next_image().ok()?;
        if l.dimensions().ok()? != r.dimensions().ok()?
            || l.colortype().ok()? != r.colortype().ok()?
            || page_bytes(&mut l)? != page_bytes(&mut r)?
        {
            return Some(false);
        }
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
        if later.is_some_and(|(l, r)| are_icons(l, r) && same_icons(l, r)) {
            // Which of several images of one size is shown depends on their order.
            diff.total_pixels = a.width() as u64 * a.height() as u64;
        } else if a.dimensions() != b.dimensions() {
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
    if are_icons(left, right) {
        return Some(same_icons(left, right));
    }
    let (a, b) = (image::load_from_memory(left).ok()?, image::load_from_memory(right).ok()?);
    if a.color() == b.color() {
        let same = (a.width(), a.height()) == (b.width(), b.height()) && a.as_bytes() == b.as_bytes();
        drop((a, b));
        return Some(same && later_images_differ(left, right).is_none());
    }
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
    fn repetition_counts() {
        let twice = |repeat| {
            let mut out = Vec::new();
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut out);
            encoder.set_repeat(repeat).unwrap();
            for grey in [1, 200] {
                let img = RgbaImage::from_pixel(4, 4, image::Rgba([grey, grey, grey, 255]));
                encoder.encode_frame(image::Frame::new(img)).unwrap();
            }
            drop(encoder);
            out
        };
        use image::codecs::gif::Repeat;
        assert!(note(&twice(Repeat::Infinite), &twice(Repeat::Finite(1))).is_some());
        assert_eq!(note(&twice(Repeat::Infinite), &twice(Repeat::Infinite)), None);
    }

    /// An icon of several sizes, each stored as the PNG or the BMP given.
    fn icon(images: &[(u8, Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![0, 0, 1, 0, images.len() as u8, 0];
        let mut at = 6 + 16 * images.len();
        for (size, data) in images {
            out.extend_from_slice(&[*size, *size, 0, 0, 1, 0, 32, 0]);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(at as u32).to_le_bytes());
            at += data.len();
        }
        images.iter().for_each(|(_, data)| out.extend_from_slice(data));
        out
    }

    #[test]
    fn all_sizes_of_an_icon_count() {
        let png = |size: u8, color: [u8; 4]| {
            (size, encode_png(&RgbaImage::from_pixel(size as u32, size as u32, image::Rgba(color))).unwrap())
        };
        // The same pixels as a bitmap: a header with twice the height, BGRA rows, and the mask.
        let bmp = |size: u8, [r, g, b, a]: [u8; 4]| {
            let (n, mut out) = (size as u32, Vec::new());
            for v in [40, n, 2 * n, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend((0..n * n).flat_map(|_| [b, g, r, a]));
            out.extend(vec![0; (n.div_ceil(32) * 4 * n) as usize]);
            (size, out)
        };
        const RED: [u8; 4] = [255, 0, 0, 255];
        const BLUE: [u8; 4] = [0, 0, 255, 255];
        let both = icon(&[png(16, RED), png(8, RED)]);
        assert_eq!(note(&both, &icon(&[png(8, RED), png(16, RED)])), None, "another order");
        let (one, other) = (icon(&[png(16, RED), png(16, BLUE)]), icon(&[png(16, BLUE), png(16, RED)]));
        assert_eq!(note(&one, &other), None, "two of one size, in another order");
        assert_eq!(note(&both, &icon(&[bmp(16, RED), bmp(8, RED)])), None, "another encoding");
        assert!(note(&both, &icon(&[png(16, RED), png(8, BLUE)])).is_some(), "the small one differs");
        assert!(note(&both, &png(16, RED).1).is_some(), "a PNG has one size");
        // No image at all, with something else behind.
        let none = |rest: &[u8]| [&[0, 0, 1, 0, 0, 0], rest].concat();
        assert_eq!(pixels_equal(&none(b"AAAA"), &none(b"BBBB")), Some(false));
        let empty = |rest: &[u8]| [icon(&[(16, Vec::new())]), rest.to_vec()].concat();
        assert_eq!(pixels_equal(&empty(b"AAAA"), &empty(b"BBBB")), Some(false));
        // The second image is cut, or is no image, and differs in what is there.
        for declared in [100u32, 4] {
            let with = |rest: &[u8; 4]| {
                let mut file = icon(&[png(16, RED), (8, rest.to_vec())]);
                file[6 + 16 + 8..][..4].copy_from_slice(&declared.to_le_bytes());
                file
            };
            assert!(note(&with(b"AAAA"), &with(b"BBBB")).is_some(), "{declared}");
        }
        assert_eq!(note(&icon(&[png(16, RED)]), &png(16, RED).1), None);
    }

    #[test]
    fn a_page_is_no_animation() {
        let mut page = Cursor::new(Vec::new());
        let red = RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        DynamicImage::ImageRgba8(red).write_to(&mut page, ImageFormat::Tiff).unwrap();
        let page = page.into_inner();
        assert_eq!(note(&page, &gif(&[([255, 0, 0, 255], 50)])), None);
        assert!(note(&page, &gif(&[([255, 0, 0, 255], 50), ([0, 0, 255, 255], 50)])).is_some());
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

    /// Pages that store red, green and blue one after the other.
    #[test]
    fn all_planes_of_later_pages_count() {
        let tiff = |pages: &[[u8; 3]]| {
            let mut out = b"II*\0\x08\0\0\0".to_vec();
            for (i, planes) in pages.iter().enumerate() {
                let at = out.len() as u32;
                let fields = 10u32;
                let behind = at + 2 + 12 * fields + 4;
                // Bits per sample, where the planes are, their sizes, and the planes.
                let (bits, offsets, counts, pixels) = (behind, behind + 6, behind + 18, behind + 30);
                let end = pixels + 12;
                out.extend((fields as u16).to_le_bytes());
                let (short, long) = (3u16, 4u16);
                for (tag, kind, count, value) in [
                    (256u16, short, 1u32, 2u32),
                    (257, short, 1, 2),
                    (258, short, 3, bits),
                    (259, short, 1, 1),
                    (262, short, 1, 2),
                    (273, long, 3, offsets),
                    (277, short, 1, 3),
                    (278, short, 1, 2),
                    (279, long, 3, counts),
                    (284, short, 1, 2),
                ] {
                    out.extend(tag.to_le_bytes());
                    out.extend(kind.to_le_bytes());
                    out.extend(count.to_le_bytes());
                    out.extend(value.to_le_bytes());
                }
                out.extend(if i + 1 < pages.len() { end } else { 0 }.to_le_bytes());
                out.extend([8u16; 3].iter().flat_map(|b| b.to_le_bytes()));
                out.extend((0..3).flat_map(|p| (pixels + 4 * p).to_le_bytes()));
                out.extend([4u32; 3].iter().flat_map(|n| n.to_le_bytes()));
                out.extend(planes.iter().flat_map(|&p| [p; 4]));
            }
            out
        };
        let two = tiff(&[[1, 5, 9], [1, 10, 20]]);
        assert_eq!(load(&two).unwrap().1.get_pixel(0, 0).0, [1, 5, 9, 255], "a valid image");
        assert_eq!(note(&two, &two), None);
        assert!(note(&two, &tiff(&[[1, 5, 9], [1, 30, 20]])).is_some(), "the green of the second page");
        assert!(note(&two, &tiff(&[[1, 5, 9], [1, 10, 21]])).is_some(), "the blue of the second page");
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
