//! Restricted image decoding and comparison for Pitui's image diff view.
//!
//! The desktop client decodes binary files here instead of in the UI crate so
//! that every limit, every format decision and every pixel comparison lives in
//! one pure place: nothing in this crate touches the file system, a Git
//! repository or a window, and no hostile byte sequence panics it. Images are
//! charged by decoded size rather than file size because a few kilobytes of
//! compressed data can name a billion pixels, so [`MAX_PIXELS`] is checked
//! against the header before a single pixel is decoded.

#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};

/// The most this crate decodes; a larger file is reported, not decoded.
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

/// The most pixels this crate decodes on either side, counted from the header
/// before any pixel is decoded.
pub const MAX_PIXELS: u64 = 16_000_000;

/// How far two premultiplied channels may be apart while still describing the
/// same pixel. Two is below what a screen shows as a step, and it swallows the
/// rounding that a JPEG, a palette or an 8-bit copy of a 16-bit file adds.
const CHANNEL_TOLERANCE: u16 = 2;

/// The colour [`difference`] paints over a changed pixel.
const CHANGE: [u8; 4] = [214, 48, 49, 255];

/// The formats the image diff view can show.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Bmp,
    WebP,
    Tga,
}

impl ImageKind {
    /// From a file name extension, lower or upper case: "png", "jpg"/"jpeg",
    /// "gif", "bmp", "webp", "tga"; `None` for anything else. TIFF is
    /// deliberately absent: the `image` crate's TIFF decoder is not compiled in,
    /// so claiming it would only produce an error later.
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "gif" => Some(Self::Gif),
            "bmp" => Some(Self::Bmp),
            "webp" => Some(Self::WebP),
            "tga" => Some(Self::Tga),
            _ => None,
        }
    }

    /// The format's name as the UI spells it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Bmp => "BMP",
            Self::WebP => "WebP",
            Self::Tga => "TGA",
        }
    }

    fn format(self) -> ImageFormat {
        match self {
            Self::Png => ImageFormat::Png,
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Gif => ImageFormat::Gif,
            Self::Bmp => ImageFormat::Bmp,
            Self::WebP => ImageFormat::WebP,
            Self::Tga => ImageFormat::Tga,
        }
    }
}

/// The format the first bytes announce, by magic bytes only: the PNG
/// signature, JPEG `FF D8 FF`, `GIF87a`/`GIF89a`, the `BM` of a BMP and
/// `RIFF….WEBP`. TGA has no magic bytes at all, so this returns `None` for it
/// and the file name extension decides through [`decode_as`].
pub fn sniff(bytes: &[u8]) -> Option<ImageKind> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageKind::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageKind::Jpeg);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(ImageKind::Gif);
    }
    if bytes.starts_with(b"BM") {
        return Some(ImageKind::Bmp);
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        return Some(ImageKind::WebP);
    }
    None
}

/// One decoded image: the first frame only for an animated file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub kind: ImageKind,
    /// RGBA, 4 bytes per pixel, row-major, straight (non-premultiplied) alpha,
    /// EXIF orientation applied.
    pub rgba: Vec<u8>,
    /// Frames in the file; 1 unless animated.
    pub frames: usize,
}

impl Decoded {
    /// `[r, g, b, a]` at (x, y); `[0, 0, 0, 0]` outside the image, which is what
    /// makes a missing pixel comparable with a transparent one.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0; 4];
        }
        let start = (y as usize * self.width as usize + x as usize) * 4;
        let Some(pixel) = self.rgba.get(start..start + 4) else {
            return [0; 4];
        };
        [pixel[0], pixel[1], pixel[2], pixel[3]]
    }

    /// Width times height.
    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// Why a file could not be decoded. Every variant reads as a sentence through
/// `Display`, because the UI shows these to the user as they are and a bare
/// enum name would explain nothing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecodeError {
    /// Not a format [`sniff`] knows.
    NotAnImage,
    /// More than [`MAX_FILE_BYTES`] bytes.
    TooLarge(usize),
    /// The header names more pixels than [`MAX_PIXELS`] allows.
    TooManyPixels { width: u32, height: u32 },
    /// Sniffed as `kind` but the decoder refused it; `detail` is only the first
    /// line of the decoder's message, so nothing huge or multi-line leaks into
    /// the UI.
    Corrupt { kind: ImageKind, detail: String },
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAnImage => write!(f, "not an image"),
            Self::TooLarge(_) => write!(f, "larger than 16 MiB"),
            Self::TooManyPixels { width, height } => write!(
                f,
                "{width} × {height} pixels is more than this client decodes"
            ),
            Self::Corrupt { kind, detail } => {
                write!(f, "the {} could not be decoded: {detail}", kind.label())
            }
        }
    }
}

/// Sniffs the format, checks the header's dimensions before decoding any pixel,
/// decodes the first frame, applies EXIF orientation the way GPUI does, and
/// converts to RGBA8. The `image` crate narrows 16-bit channels by rounding to
/// the nearest 8-bit value, which is what we want: the same content saved as
/// 8-bit and as 16-bit compares equal.
pub fn decode(bytes: &[u8]) -> Result<Decoded, DecodeError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(DecodeError::TooLarge(bytes.len()));
    }
    let kind = sniff(bytes).ok_or(DecodeError::NotAnImage)?;
    decode_as(bytes, kind)
}

/// Like [`decode`] for bytes whose format the caller already knows: TGA, which
/// cannot be sniffed, or a file whose extension the UI has already resolved.
pub fn decode_as(bytes: &[u8], kind: ImageKind) -> Result<Decoded, DecodeError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(DecodeError::TooLarge(bytes.len()));
    }
    // The PNG decoder reads everything up to the pixel data while it is being
    // built, so a header that promises too much has to be turned away before
    // the decoder exists, or the refusal would look like a corrupt file.
    if kind == ImageKind::Png
        && let Some((width, height)) = png_header(bytes)
    {
        check_pixels(width, height)?;
    }
    let refused = |error: image::ImageError| DecodeError::Corrupt {
        kind,
        detail: first_line(&error),
    };
    let mut decoder = ImageReader::with_format(Cursor::new(bytes), kind.format())
        .into_decoder()
        .map_err(refused)?;
    let (width, height) = decoder.dimensions();
    check_pixels(width, height)?;
    let orientation = decoder.orientation().map_err(refused)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(refused)?;
    image.apply_orientation(orientation);
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(Decoded {
        width,
        height,
        kind,
        rgba: rgba.into_raw(),
        frames: frame_count(bytes, kind),
    })
}

/// The result of comparing the two sides of a binary diff.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Comparison {
    /// The canvas both images fit on: the larger width and the larger height.
    pub width: u32,
    pub height: u32,
    /// Whether both sides have the same width and height. A missing side counts
    /// as 0 × 0, so an added or deleted file is never the same size.
    pub same_size: bool,
    /// Pixels of the canvas that differ, including pixels present on one side
    /// only.
    pub changed: u64,
    /// Width times height.
    pub total: u64,
}

impl Comparison {
    /// Whether not one pixel of the canvas differs.
    pub fn identical(&self) -> bool {
        self.changed == 0
    }

    /// The changed share of the canvas, 0.0 to 100.0. An empty canvas is 0.0
    /// rather than a division by zero.
    pub fn percent(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        100.0 * self.changed as f32 / self.total as f32
    }
}

/// Compares the two sides on the union canvas. Two pixels are equal when, after
/// premultiplying alpha (component × alpha / 255, rounded), every channel
/// differs by at most 2, so fully transparent pixels never differ whatever
/// their RGB holds, and 16-bit files saved as 8-bit do not count as changes. A
/// pixel outside one side reads as `[0, 0, 0, 0]`: a visible pixel against a
/// missing one is a change, a transparent one against a missing one is not. A
/// side that is `None` (file added or deleted) is all-transparent, so every
/// pixel of the other side that survives premultiplying counts.
pub fn compare(old: Option<&Decoded>, new: Option<&Decoded>) -> Comparison {
    let (width, height) = canvas(old, new);
    Comparison {
        width,
        height,
        same_size: size(old) == size(new),
        changed: changed(old, new),
        total: u64::from(width) * u64::from(height),
    }
}

/// The canvas pixels that differ, counted by walking the two sides instead of
/// the canvas. A canvas pixel outside both sides is transparent on both and so
/// never differs, which leaves only the sides' own pixels to visit: two narrow
/// pictures of extreme aspect ratio can name a canvas of a million billion
/// pixels, and their comparison still costs no more than they do.
fn changed(old: Option<&Decoded>, new: Option<&Decoded>) -> u64 {
    let mut changed = 0;
    if let Some(old) = old {
        for y in 0..old.height {
            for x in 0..old.width {
                if differs(old.pixel(x, y), pixel_at(new, x, y)) {
                    changed += 1;
                }
            }
        }
    }
    if let Some(new) = new {
        let (old_width, old_height) = size(old);
        for y in 0..new.height {
            for x in 0..new.width {
                if (x >= old_width || y >= old_height) && differs([0; 4], new.pixel(x, y)) {
                    changed += 1;
                }
            }
        }
    }
    changed
}

/// `image` placed top-left on a `width` × `height` transparent canvas; `None`
/// when the image already has exactly that size, in which case the caller uses
/// the original. An image larger than the canvas is cropped, never scaled: a
/// diff view that resized its sides would compare two different pictures.
pub fn pad(image: &Decoded, width: u32, height: u32) -> Option<Decoded> {
    if image.width == width && image.height == height {
        return None;
    }
    let mut rgba = vec![0; width as usize * height as usize * 4];
    let rows = image.height.min(height) as usize;
    let row = image.width.min(width) as usize * 4;
    for y in 0..rows {
        let source = y * image.width as usize * 4;
        let target = y * width as usize * 4;
        rgba[target..target + row].copy_from_slice(&image.rgba[source..source + row]);
    }
    Some(Decoded {
        width,
        height,
        kind: image.kind,
        rgba,
        frames: image.frames,
    })
}

/// The 50/50 blend of both sides on the canvas, blended in premultiplied space
/// and returned as straight alpha: a = (a_old + a_new) / 2, and rgb = (rgb_old ·
/// a_old + rgb_new · a_new) / max(1, a_old + a_new) while that alpha is above
/// zero, else fully transparent. Pixels outside both sides stay transparent.
/// The result is a still image of one frame whose `kind` is the new side's, or
/// the old side's, or PNG when both sides are missing. The canvas is the
/// caller's to choose and is built as asked, four bytes per pixel of it, so a
/// canvas with more pixels than [`MAX_PIXELS`] is the caller's risk to take.
pub fn overlay(old: Option<&Decoded>, new: Option<&Decoded>, width: u32, height: u32) -> Decoded {
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            rgba.extend_from_slice(&blend(pixel_at(old, x, y), pixel_at(new, x, y)));
        }
    }
    composite(rgba, width, height, old, new)
}

/// The pixel difference image: a changed pixel is solid red (214, 48, 49, 255);
/// an unchanged pixel is the new side's pixel with its alpha divided by 4, so
/// the surface shows through and the unchanged content reads as dimmed; where
/// neither side has anything, the pixel is transparent. The canvas rules are
/// [`overlay`]'s.
pub fn difference(
    old: Option<&Decoded>,
    new: Option<&Decoded>,
    width: u32,
    height: u32,
) -> Decoded {
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let (before, after) = (pixel_at(old, x, y), pixel_at(new, x, y));
            if differs(before, after) {
                rgba.extend_from_slice(&CHANGE);
            } else {
                let mut dimmed = after;
                dimmed[3] /= 4;
                rgba.extend_from_slice(&dimmed);
            }
        }
    }
    composite(rgba, width, height, old, new)
}

/// Width and height of the canvas that fits both sides, with a missing side
/// contributing nothing.
fn canvas(old: Option<&Decoded>, new: Option<&Decoded>) -> (u32, u32) {
    let (old_width, old_height) = size(old);
    let (new_width, new_height) = size(new);
    (old_width.max(new_width), old_height.max(new_height))
}

fn size(image: Option<&Decoded>) -> (u32, u32) {
    image.map_or((0, 0), |image| (image.width, image.height))
}

fn pixel_at(image: Option<&Decoded>, x: u32, y: u32) -> [u8; 4] {
    image.map_or([0; 4], |image| image.pixel(x, y))
}

fn composite(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    old: Option<&Decoded>,
    new: Option<&Decoded>,
) -> Decoded {
    Decoded {
        width,
        height,
        kind: new.or(old).map_or(ImageKind::Png, |image| image.kind),
        rgba,
        frames: 1,
    }
}

/// The two sides averaged with equal weight. The divisor is the summed alpha
/// rather than the averaged alpha, which is what keeps the result a straight
/// colour instead of a half-strength one.
fn blend(old: [u8; 4], new: [u8; 4]) -> [u8; 4] {
    let total = u16::from(old[3]) + u16::from(new[3]);
    let alpha = total / 2;
    if alpha == 0 {
        return [0; 4];
    }
    let mut pixel = [0u8; 4];
    for channel in 0..3 {
        let sum = u32::from(old[channel]) * u32::from(old[3])
            + u32::from(new[channel]) * u32::from(new[3]);
        pixel[channel] = (sum / u32::from(total)) as u8;
    }
    pixel[3] = alpha as u8;
    pixel
}

/// Whether two straight-alpha pixels read as different. Alpha is multiplied in
/// first because a pixel with no coverage shows nothing, whatever its channels
/// hold.
fn differs(old: [u8; 4], new: [u8; 4]) -> bool {
    let old = premultiplied(old);
    let new = premultiplied(new);
    (0..4).any(|channel| old[channel].abs_diff(new[channel]) > CHANNEL_TOLERANCE)
}

/// Straight alpha multiplied into the colour channels, rounded to nearest. The
/// alpha channel itself is carried over unchanged.
fn premultiplied(pixel: [u8; 4]) -> [u16; 4] {
    let alpha = u16::from(pixel[3]);
    [
        (u16::from(pixel[0]) * alpha + 127) / 255,
        (u16::from(pixel[1]) * alpha + 127) / 255,
        (u16::from(pixel[2]) * alpha + 127) / 255,
        alpha,
    ]
}

fn check_pixels(width: u32, height: u32) -> Result<(), DecodeError> {
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(DecodeError::TooManyPixels { width, height });
    }
    Ok(())
}

fn first_line(error: &image::ImageError) -> String {
    error
        .to_string()
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Width and height from a PNG's leading IHDR chunk, which sits at a fixed
/// offset in every PNG. `None` when the bytes are not a PNG that opens with
/// IHDR, which leaves the diagnosing to the decoder.
fn png_header(bytes: &[u8]) -> Option<(u32, u32)> {
    let chunk = bytes.get(12..24)?;
    if chunk[..4] != *b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
    let height = u32::from_be_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
    Some((width, height))
}

/// Frames in the file, counted from the container itself because only the first
/// frame is ever decoded. GIF, WebP and APNG each store one chunk per frame, and
/// a count is all the UI needs in order to say "animated".
fn frame_count(bytes: &[u8], kind: ImageKind) -> usize {
    match kind {
        ImageKind::Gif => gif_frames(bytes),
        ImageKind::WebP => riff_frames(bytes, b"ANMF").max(1),
        ImageKind::Png => png_frames(bytes),
        ImageKind::Jpeg | ImageKind::Bmp | ImageKind::Tga => 1,
    }
}

fn gif_frames(bytes: &[u8]) -> usize {
    // The logical screen descriptor's packed field is the fifth byte of the
    // descriptor, and its low three bits size the global colour table.
    let Some(packed) = bytes.get(10).copied() else {
        return 1;
    };
    let mut position = 13
        + if packed & 0x80 != 0 {
            3 << ((packed & 0x07) + 1)
        } else {
            0
        };
    let mut frames = 0;
    while let Some(&block) = bytes.get(position) {
        position += 1;
        match block {
            0x3B => break,
            0x2C => {
                frames += 1;
                position += 9;
                let Some(&descriptor) = bytes.get(position - 1) else {
                    break;
                };
                if descriptor & 0x80 != 0 {
                    position += 3 << ((descriptor & 0x07) + 1);
                }
                position = sub_blocks_end(bytes, position + 1);
            }
            0x21 => position = sub_blocks_end(bytes, position + 1),
            0x00 => {}
            _ => break,
        }
    }
    frames.max(1)
}

/// Index just past a chain of GIF data sub-blocks, each a length byte followed
/// by that many bytes and terminated by a zero length. Returns a position past
/// the end of the file when the chain is unterminated, which stops the walk.
fn sub_blocks_end(bytes: &[u8], mut position: usize) -> usize {
    while let Some(&length) = bytes.get(position) {
        if length == 0 {
            return position + 1;
        }
        position += 1 + usize::from(length);
    }
    usize::MAX
}

/// Frames of a RIFF container such as WebP, counted by one four-character chunk
/// tag: `ANMF` is one frame of an animated file.
fn riff_frames(bytes: &[u8], tag: &[u8; 4]) -> usize {
    let mut position: usize = 12;
    let mut frames = 0;
    while let Some(header) = bytes.get(position..position.saturating_add(8)) {
        if &header[..4] == tag {
            frames += 1;
        }
        let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let Some(next) = position
            .checked_add(8)
            .and_then(|end| end.checked_add(length as usize))
            .and_then(|end| end.checked_add((length & 1) as usize))
        else {
            break;
        };
        position = next;
    }
    frames
}

/// Frames of an APNG, counted from its `fcTL` chunks. A PNG that never announces
/// animation with `acTL` is a still image whatever else it carries.
fn png_frames(bytes: &[u8]) -> usize {
    let mut position: usize = 8;
    let mut animated = false;
    let mut frames = 0;
    while let Some(header) = bytes.get(position..position.saturating_add(8)) {
        match &header[4..8] {
            b"acTL" => animated = true,
            b"fcTL" => frames += 1,
            b"IEND" => break,
            _ => {}
        }
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let Some(next) = position
            .checked_add(12)
            .and_then(|end| end.checked_add(length as usize))
        else {
            break;
        };
        position = next;
    }
    if animated { frames.max(1) } else { 1 }
}
