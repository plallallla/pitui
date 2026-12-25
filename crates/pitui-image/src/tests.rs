use image::codecs::bmp::BmpEncoder;
use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::tga::TgaEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, Frame, ImageEncoder, Rgba, RgbaImage};

use super::*;

const WIDTH: u32 = 7;
const HEIGHT: u32 = 5;

/// 7 × 5 RGBA with a different colour in every pixel and one fully transparent
/// pixel at the top-left corner, which is the shape every round trip is tested
/// against.
fn sample() -> Vec<u8> {
    let mut rgba = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            if (x, y) == (0, 0) {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                rgba.extend_from_slice(&[
                    (5 + x * 30) as u8,
                    (11 + y * 47) as u8,
                    (200 + (x + y) * 5) as u8,
                    255,
                ]);
            }
        }
    }
    rgba
}

fn encode(kind: ImageKind, pixels: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    match kind {
        ImageKind::Png => {
            PngEncoder::new(&mut bytes).write_image(pixels, WIDTH, HEIGHT, ExtendedColorType::Rgba8)
        }
        ImageKind::Gif => {
            GifEncoder::new(&mut bytes).write_image(pixels, WIDTH, HEIGHT, ExtendedColorType::Rgba8)
        }
        ImageKind::Bmp => {
            BmpEncoder::new(&mut bytes).write_image(pixels, WIDTH, HEIGHT, ExtendedColorType::Rgba8)
        }
        ImageKind::WebP => WebPEncoder::new_lossless(&mut bytes).write_image(
            pixels,
            WIDTH,
            HEIGHT,
            ExtendedColorType::Rgba8,
        ),
        ImageKind::Tga => {
            TgaEncoder::new(&mut bytes).write_image(pixels, WIDTH, HEIGHT, ExtendedColorType::Rgba8)
        }
        // JPEG has no alpha channel, so it is encoded from the colours alone.
        ImageKind::Jpeg => {
            let rgb: Vec<u8> = pixels
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            JpegEncoder::new_with_quality(&mut bytes, 95).write_image(
                &rgb,
                WIDTH,
                HEIGHT,
                ExtendedColorType::Rgb8,
            )
        }
    }
    .unwrap();
    bytes
}

/// A decoded image of one flat colour, which is all the comparison rules need.
fn flat(width: u32, height: u32, kind: ImageKind, pixel: [u8; 4]) -> Decoded {
    Decoded {
        width,
        height,
        kind,
        rgba: pixel.to_vec().repeat((width * height) as usize),
        frames: 1,
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// A PNG that is nothing but a valid signature and IHDR chunk, which is all a
/// decoder needs to learn the dimensions and all this crate needs to refuse it.
fn png_header_only(width: u32, height: u32) -> Vec<u8> {
    let mut chunk = b"IHDR".to_vec();
    chunk.extend_from_slice(&width.to_be_bytes());
    chunk.extend_from_slice(&height.to_be_bytes());
    chunk.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(&chunk);
    bytes.extend_from_slice(&crc32(&chunk).to_be_bytes());
    bytes
}

/// The same JPEG with its SOF0 rewritten to name `width` × `height`, the way a
/// corrupt or hostile file can.
fn jpeg_claiming(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = encode(ImageKind::Jpeg, &sample());
    let start = bytes
        .windows(2)
        .position(|pair| pair == [0xFF, 0xC0])
        .expect("the encoder writes a baseline SOF0");
    bytes[start + 5..start + 7].copy_from_slice(&(height as u16).to_be_bytes());
    bytes[start + 7..start + 9].copy_from_slice(&(width as u16).to_be_bytes());
    bytes
}

/// `jpeg` with an APP1 Exif segment carrying `orientation` inserted after the
/// start-of-image marker, which is where a camera puts it.
fn jpeg_with_orientation(orientation: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II\x2a\x00\x08\x00\x00\x00");
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&0u16.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    let mut payload = b"Exif\x00\x00".to_vec();
    payload.extend_from_slice(&tiff);

    let bytes = encode(ImageKind::Jpeg, &sample());
    let mut with_exif = vec![0xFF, 0xD8];
    with_exif.extend_from_slice(&[0xFF, 0xE1]);
    with_exif.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    with_exif.extend_from_slice(&payload);
    with_exif.extend_from_slice(&bytes[2..]);
    with_exif
}

#[test]
fn lossless_formats_round_trip_exactly() {
    let pixels = sample();
    for kind in [
        ImageKind::Png,
        ImageKind::Gif,
        ImageKind::Bmp,
        ImageKind::WebP,
    ] {
        let decoded = decode(&encode(kind, &pixels)).unwrap();
        assert_eq!(decoded.kind, kind, "{kind:?}");
        assert_eq!((decoded.width, decoded.height), (WIDTH, HEIGHT), "{kind:?}");
        assert_eq!(decoded.frames, 1, "{kind:?}");
        assert_eq!(decoded.pixels(), u64::from(WIDTH * HEIGHT));
        assert_eq!(decoded.rgba, pixels, "{kind:?}");
    }
}

/// Quality 95 keeps every channel within 16 of the original even at a hard
/// colour step; on this machine the worst step measured 11.
#[test]
fn jpeg_round_trips_within_its_loss() {
    let pixels = sample();
    let decoded = decode(&encode(ImageKind::Jpeg, &pixels)).unwrap();
    assert_eq!(decoded.kind, ImageKind::Jpeg);
    assert_eq!((decoded.width, decoded.height), (WIDTH, HEIGHT));
    assert_eq!(decoded.frames, 1);
    for (before, after) in pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(decoded.rgba.as_chunks::<4>().0)
    {
        // JPEG carries no alpha at all, so every pixel comes back opaque.
        assert_eq!(after[3], 255);
        for channel in 0..3 {
            assert!(
                before[channel].abs_diff(after[channel]) <= 16,
                "{before:?} became {after:?}"
            );
        }
    }
}

#[test]
fn tga_is_decided_by_the_extension_because_it_has_no_magic() {
    let pixels = sample();
    let bytes = encode(ImageKind::Tga, &pixels);
    assert_eq!(sniff(&bytes), None);
    assert_eq!(decode(&bytes), Err(DecodeError::NotAnImage));
    let decoded = decode_as(&bytes, ImageKind::Tga).unwrap();
    assert_eq!(decoded.kind, ImageKind::Tga);
    assert_eq!((decoded.width, decoded.height), (WIDTH, HEIGHT));
    assert_eq!(decoded.frames, 1);
    assert_eq!(decoded.rgba, pixels);
}

#[test]
fn sniff_recognises_each_magic_and_nothing_else() {
    let pixels = sample();
    for kind in [
        ImageKind::Png,
        ImageKind::Jpeg,
        ImageKind::Gif,
        ImageKind::Bmp,
        ImageKind::WebP,
    ] {
        assert_eq!(sniff(&encode(kind, &pixels)), Some(kind), "{kind:?}");
    }
    assert_eq!(sniff(b""), None);
    assert_eq!(sniff(b"\x89PNG"), None);
    assert_eq!(sniff(b"GIF"), None);
    assert_eq!(sniff(b"RIFF\x04\x00\x00\x00WAVE"), None);
    assert_eq!(sniff(b"BM"), Some(ImageKind::Bmp));
    assert_eq!(sniff(b"not an image at all"), None);
    assert_eq!(sniff(&[0x00, 0x01, 0x02, 0x03]), None);
}

#[test]
fn extensions_are_matched_case_insensitively() {
    assert_eq!(ImageKind::from_extension("png"), Some(ImageKind::Png));
    assert_eq!(ImageKind::from_extension("PNG"), Some(ImageKind::Png));
    assert_eq!(ImageKind::from_extension("jpg"), Some(ImageKind::Jpeg));
    assert_eq!(ImageKind::from_extension("JPG"), Some(ImageKind::Jpeg));
    assert_eq!(ImageKind::from_extension("jpeg"), Some(ImageKind::Jpeg));
    assert_eq!(ImageKind::from_extension("Gif"), Some(ImageKind::Gif));
    assert_eq!(ImageKind::from_extension("BMP"), Some(ImageKind::Bmp));
    assert_eq!(ImageKind::from_extension("webp"), Some(ImageKind::WebP));
    assert_eq!(ImageKind::from_extension("TGA"), Some(ImageKind::Tga));
    assert_eq!(ImageKind::from_extension("tif"), None);
    assert_eq!(ImageKind::from_extension("tiff"), None);
    assert_eq!(ImageKind::from_extension(""), None);
    assert_eq!(ImageKind::from_extension("txt"), None);
}

#[test]
fn labels_spell_the_format_out() {
    assert_eq!(ImageKind::Png.label(), "PNG");
    assert_eq!(ImageKind::Jpeg.label(), "JPEG");
    assert_eq!(ImageKind::Gif.label(), "GIF");
    assert_eq!(ImageKind::Bmp.label(), "BMP");
    assert_eq!(ImageKind::WebP.label(), "WebP");
    assert_eq!(ImageKind::Tga.label(), "TGA");
}

#[test]
fn a_16_bit_png_compares_equal_to_its_8_bit_copy() {
    let pixels = sample();
    let eight = decode(&encode(ImageKind::Png, &pixels)).unwrap();
    let encode_wide = |noise: u32| {
        // 16-bit samples are stored in the file's own byte order by the
        // encoder, so the widening happens in u32 where a full-scale value
        // plus noise still fits.
        let wide: Vec<u8> = pixels
            .iter()
            .flat_map(|value| {
                ((u32::from(*value) * 257 + noise).min(u32::from(u16::MAX)) as u16).to_ne_bytes()
            })
            .collect();
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&wide, WIDTH, HEIGHT, ExtendedColorType::Rgba16)
            .unwrap();
        decode(&bytes).unwrap()
    };
    let sixteen = encode_wide(0);
    assert_eq!(sixteen.rgba, eight.rgba);
    assert!(compare(Some(&eight), Some(&sixteen)).identical());
    // The low byte of a 16-bit sample is beneath what an 8-bit channel keeps.
    let noisy = encode_wide(3);
    assert_eq!(noisy.rgba, eight.rgba);
    assert!(compare(Some(&eight), Some(&noisy)).identical());
}

#[test]
fn transparent_pixels_compare_equal_whatever_their_colour() {
    let old = flat(3, 3, ImageKind::Png, [255, 40, 0, 0]);
    let new = flat(3, 3, ImageKind::Png, [0, 200, 90, 0]);
    assert!(compare(Some(&old), Some(&new)).identical());
}

#[test]
fn a_transparent_pixel_against_a_missing_one_is_not_a_change() {
    let old = flat(2, 2, ImageKind::Png, [0, 0, 0, 0]);
    let new = flat(1, 2, ImageKind::Png, [70, 70, 70, 0]);
    let comparison = compare(Some(&old), Some(&new));
    assert_eq!((comparison.width, comparison.height), (2, 2));
    assert!(comparison.identical());
}

#[test]
fn a_visible_pixel_against_a_missing_one_is_a_change() {
    let old = flat(2, 2, ImageKind::Png, [0, 0, 0, 0]);
    let new = flat(1, 2, ImageKind::Png, [70, 70, 70, 255]);
    assert_eq!(compare(Some(&old), Some(&new)).changed, 2);
}

#[test]
fn two_levels_apart_is_the_same_pixel_and_three_is_a_change() {
    let base = flat(1, 1, ImageKind::Png, [100, 100, 100, 255]);
    let near = flat(1, 1, ImageKind::Png, [102, 98, 100, 255]);
    assert!(compare(Some(&base), Some(&near)).identical());
    let far = flat(1, 1, ImageKind::Png, [103, 100, 100, 255]);
    assert_eq!(compare(Some(&base), Some(&far)).changed, 1);
    let far = flat(1, 1, ImageKind::Png, [100, 100, 100, 97]);
    assert_eq!(compare(Some(&base), Some(&far)).changed, 1);
}

/// The count comes from a walk of the two sides rather than of the canvas, so
/// it is checked against the obvious walk of every canvas pixel here, and on a
/// pair whose canvas is far larger than either side.
#[test]
fn the_changed_count_matches_a_walk_of_the_whole_canvas() {
    fn walk_of_the_canvas(old: Option<&Decoded>, new: Option<&Decoded>) -> u64 {
        let (width, height) = canvas(old, new);
        let mut count = 0;
        for y in 0..height {
            for x in 0..width {
                if differs(pixel_at(old, x, y), pixel_at(new, x, y)) {
                    count += 1;
                }
            }
        }
        count
    }
    let pairs = [
        (
            flat(4, 3, ImageKind::Png, [10, 20, 30, 255]),
            flat(6, 3, ImageKind::Png, [10, 20, 30, 255]),
        ),
        (
            flat(3, 3, ImageKind::Png, [10, 20, 30, 255]),
            flat(3, 3, ImageKind::Png, [10, 20, 34, 255]),
        ),
        (
            flat(2, 5, ImageKind::Png, [10, 20, 30, 0]),
            flat(4, 1, ImageKind::Png, [10, 20, 30, 255]),
        ),
        (
            flat(1, 500, ImageKind::Png, [10, 20, 30, 255]),
            flat(500, 1, ImageKind::Png, [10, 20, 30, 255]),
        ),
    ];
    for (old, new) in pairs {
        assert_eq!(
            compare(Some(&old), Some(&new)).changed,
            walk_of_the_canvas(Some(&old), Some(&new))
        );
    }
    let one = flat(3, 1, ImageKind::Png, [10, 20, 30, 255]);
    assert_eq!(
        compare(None, Some(&one)).changed,
        walk_of_the_canvas(None, Some(&one))
    );
    assert_eq!(
        compare(Some(&one), None).changed,
        walk_of_the_canvas(Some(&one), None)
    );
    // Two thin pictures crossing name a canvas of a quarter of a million
    // pixels, of which the walk visits the thousand that exist. The one pixel
    // they share is the same on both sides, so it is not a change.
    assert_eq!(
        compare(
            Some(&flat(1, 500, ImageKind::Png, [10, 20, 30, 255])),
            Some(&flat(500, 1, ImageKind::Png, [10, 20, 30, 255])),
        )
        .changed,
        998
    );
}

#[test]
fn different_sizes_compare_on_a_canvas_that_fits_both() {
    let old = flat(4, 3, ImageKind::Png, [10, 20, 30, 255]);
    let new = flat(6, 3, ImageKind::Png, [10, 20, 30, 255]);
    let comparison = compare(Some(&old), Some(&new));
    assert_eq!(
        comparison,
        Comparison {
            width: 6,
            height: 3,
            same_size: false,
            changed: 6,
            total: 18,
        }
    );
    assert!((comparison.percent() - 33.3333).abs() < 0.001);
    let tall = flat(4, 4, ImageKind::Png, [10, 20, 30, 255]);
    let comparison = compare(Some(&old), Some(&tall));
    assert_eq!((comparison.width, comparison.height), (4, 4));
    assert_eq!(comparison.changed, 4);
}

#[test]
fn an_added_or_deleted_file_counts_every_visible_pixel() {
    let mut rgba = Vec::new();
    for index in 0..12 {
        if index % 3 == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            rgba.extend_from_slice(&[7, 7, 7, 255]);
        }
    }
    let decoded = Decoded {
        width: 4,
        height: 3,
        kind: ImageKind::Gif,
        rgba,
        frames: 1,
    };
    let added = compare(None, Some(&decoded));
    assert_eq!(added.changed, 8);
    assert_eq!((added.width, added.height), (4, 3));
    assert!(!added.same_size);
    assert_eq!(compare(Some(&decoded), None).changed, 8);
    assert_eq!(
        compare(None, None),
        Comparison {
            width: 0,
            height: 0,
            same_size: true,
            changed: 0,
            total: 0,
        }
    );
    assert_eq!(compare(None, None).percent(), 0.0);
}

#[test]
fn pad_wraps_an_image_on_a_transparent_canvas() {
    let small = flat(2, 2, ImageKind::WebP, [1, 2, 3, 255]);
    assert_eq!(pad(&small, 2, 2), None);
    let padded = pad(&small, 3, 2).unwrap();
    assert_eq!((padded.width, padded.height), (3, 2));
    assert_eq!(padded.kind, ImageKind::WebP);
    assert_eq!(padded.frames, 1);
    assert_eq!(padded.rgba.len(), 3 * 2 * 4);
    assert_eq!(padded.pixel(0, 0), [1, 2, 3, 255]);
    assert_eq!(padded.pixel(1, 1), [1, 2, 3, 255]);
    assert_eq!(padded.pixel(2, 0), [0, 0, 0, 0]);
    assert_eq!(pad(&small, 1, 1).unwrap().rgba, [1, 2, 3, 255]);
}

#[test]
fn overlay_blends_both_sides_on_the_canvas() {
    let old = flat(2, 1, ImageKind::Png, [200, 0, 0, 255]);
    let mut rgba = Vec::new();
    rgba.extend_from_slice(&[200, 0, 0, 255]);
    rgba.extend_from_slice(&[0, 0, 200, 255]);
    let new = Decoded {
        width: 2,
        height: 1,
        kind: ImageKind::Jpeg,
        rgba,
        frames: 1,
    };
    let blended = overlay(Some(&old), Some(&new), 3, 1);
    assert_eq!((blended.width, blended.height), (3, 1));
    assert_eq!(blended.frames, 1);
    assert_eq!(blended.kind, ImageKind::Jpeg);
    assert_eq!(blended.pixel(0, 0), [200, 0, 0, 255]);
    assert_eq!(blended.pixel(1, 0), [100, 0, 100, 255]);
    assert_eq!(blended.pixel(2, 0), [0, 0, 0, 0]);
    // Half-transparent red under opaque blue: the divisors are the summed
    // alpha, so the colour stays full strength and only the coverage shrinks.
    let faint = flat(1, 1, ImageKind::Png, [100, 100, 100, 128]);
    let solid = flat(1, 1, ImageKind::Png, [200, 200, 200, 255]);
    assert_eq!(
        overlay(Some(&faint), Some(&solid), 1, 1).pixel(0, 0),
        [166, 166, 166, 191]
    );
    assert_eq!(
        overlay(None, None, 2, 1).pixel(1, 0),
        [0, 0, 0, 0],
        "a canvas with nothing on it stays transparent"
    );
    assert_eq!(overlay(None, None, 2, 1).kind, ImageKind::Png);
    assert_eq!(overlay(Some(&faint), None, 1, 1).kind, ImageKind::Png);
    assert_eq!(overlay(None, Some(&new), 1, 1).kind, ImageKind::Jpeg);
}

#[test]
fn difference_paints_changes_red_and_dims_the_rest() {
    let old = flat(2, 1, ImageKind::Png, [200, 0, 0, 255]);
    let mut rgba = Vec::new();
    rgba.extend_from_slice(&[200, 0, 0, 255]);
    rgba.extend_from_slice(&[0, 0, 200, 255]);
    let new = Decoded {
        width: 2,
        height: 1,
        kind: ImageKind::Jpeg,
        rgba,
        frames: 1,
    };
    let diff = difference(Some(&old), Some(&new), 3, 1);
    assert_eq!((diff.width, diff.height), (3, 1));
    assert_eq!(diff.kind, ImageKind::Jpeg);
    assert_eq!(diff.frames, 1);
    assert_eq!(diff.pixel(0, 0), [200, 0, 0, 63]);
    assert_eq!(diff.pixel(1, 0), [214, 48, 49, 255]);
    assert_eq!(diff.pixel(2, 0), [0, 0, 0, 0]);
    assert_eq!(difference(None, None, 1, 1).pixel(0, 0), [0, 0, 0, 0]);
    assert_eq!(difference(None, None, 1, 1).kind, ImageKind::Png);
}

#[test]
fn malformed_files_are_reported_rather_than_decoded() {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&[0x5A; 64]);
    // The decoder's own message is kept, but only its first line, so the UI
    // never shows a paragraph or a stack of detail.
    match decode(&bytes) {
        Err(DecodeError::Corrupt { kind, detail }) => {
            assert_eq!(kind, ImageKind::Png);
            assert!(!detail.is_empty());
            assert_eq!(detail.lines().count(), 1);
        }
        other => panic!("expected a corrupt PNG, got {other:?}"),
    }
    assert_eq!(decode(&[]), Err(DecodeError::NotAnImage));
    assert_eq!(decode(b"hello"), Err(DecodeError::NotAnImage));
    // A WebP container that announces an image but carries no chunk.
    let mut stub = b"RIFF".to_vec();
    stub.extend_from_slice(&4u32.to_le_bytes());
    stub.extend_from_slice(b"WEBP");
    assert!(matches!(
        decode(&stub),
        Err(DecodeError::Corrupt {
            kind: ImageKind::WebP,
            ..
        })
    ));
}

#[test]
fn a_truncated_png_is_reported_as_corrupt() {
    let bytes = encode(ImageKind::Png, &sample());
    let truncated = &bytes[..bytes.len() / 2];
    // The `image` crate's PNG decoder refuses a file that ends inside its
    // pixel data instead of zero-filling the missing rows.
    match decode(truncated) {
        Err(DecodeError::Corrupt { kind, detail }) => {
            assert_eq!(kind, ImageKind::Png);
            assert!(!detail.is_empty() && !detail.contains('\n'));
        }
        other => panic!("expected a corrupt PNG, got {other:?}"),
    }
}

#[test]
fn a_file_larger_than_the_limit_is_reported_without_being_read() {
    let bytes = vec![0u8; MAX_FILE_BYTES + 1];
    assert_eq!(
        decode(&bytes),
        Err(DecodeError::TooLarge(MAX_FILE_BYTES + 1))
    );
    assert_eq!(
        decode_as(&bytes, ImageKind::Png),
        Err(DecodeError::TooLarge(MAX_FILE_BYTES + 1))
    );
}

#[test]
fn a_header_naming_too_many_pixels_is_refused_before_decoding() {
    assert_eq!(
        decode(&png_header_only(20_000, 20_000)),
        Err(DecodeError::TooManyPixels {
            width: 20_000,
            height: 20_000,
        })
    );
    assert_eq!(
        decode(&jpeg_claiming(20_000, 20_000)),
        Err(DecodeError::TooManyPixels {
            width: 20_000,
            height: 20_000,
        })
    );
    // The same file one pixel under the limit reaches the decoder, which is
    // where a header with no pixel data behind it fails.
    assert!(matches!(
        decode(&png_header_only(4_000, 4_000)),
        Err(DecodeError::Corrupt {
            kind: ImageKind::Png,
            ..
        })
    ));
}

#[test]
fn exif_orientation_is_applied_like_gpui_does() {
    let plain = decode(&encode(ImageKind::Jpeg, &sample())).unwrap();
    assert_eq!((plain.width, plain.height), (WIDTH, HEIGHT));
    let rotated = decode(&jpeg_with_orientation(6)).unwrap();
    assert_eq!((rotated.width, rotated.height), (HEIGHT, WIDTH));
    // A 90 degree turn clockwise reads the old left column upwards as the new
    // top row.
    assert_eq!(rotated.pixel(0, 0), plain.pixel(0, HEIGHT - 1));
    assert_eq!(rotated.pixel(1, 0), plain.pixel(0, HEIGHT - 2));
    assert_eq!(rotated.pixel(0, 1), plain.pixel(1, HEIGHT - 1));
}

#[test]
fn animated_files_report_how_many_frames_they_hold() {
    let mut bytes = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut bytes);
        for step in 0..3u8 {
            let frame = Frame::new(RgbaImage::from_pixel(4, 4, Rgba([step * 40, 0, 0, 255])));
            encoder.encode_frame(frame).unwrap();
        }
    }
    let decoded = decode(&bytes).unwrap();
    assert_eq!(decoded.frames, 3);
    assert_eq!((decoded.width, decoded.height), (4, 4));
    assert_eq!(decoded.pixel(0, 0), [0, 0, 0, 255]);

    let mut riff = b"RIFF".to_vec();
    riff.extend_from_slice(&0u32.to_le_bytes());
    riff.extend_from_slice(b"WEBP");
    for tag in ["VP8X", "ANMF", "ANMF"] {
        riff.extend_from_slice(tag.as_bytes());
        riff.extend_from_slice(&16u32.to_le_bytes());
        riff.extend_from_slice(&[0; 16]);
    }
    assert_eq!(sniff(&riff), Some(ImageKind::WebP));
    assert_eq!(riff_frames(&riff, b"ANMF"), 2);

    let mut odd = b"RIFF".to_vec();
    odd.extend_from_slice(&0u32.to_le_bytes());
    odd.extend_from_slice(b"WEBP");
    odd.extend_from_slice(b"VP8X");
    odd.extend_from_slice(&3u32.to_le_bytes());
    odd.extend_from_slice(&[0; 4]);
    odd.extend_from_slice(b"ANMF");
    odd.extend_from_slice(&2u32.to_le_bytes());
    odd.extend_from_slice(&[0; 2]);
    assert_eq!(
        riff_frames(&odd, b"ANMF"),
        1,
        "odd chunk sizes are padded and the walk stays aligned"
    );
}

#[test]
fn apng_frames_are_counted_from_their_control_chunks() {
    assert_eq!(png_frames(&encode(ImageKind::Png, &sample())), 1);
    let mut animated = b"\x89PNG\r\n\x1a\n".to_vec();
    for tag in ["acTL", "fcTL", "fcTL", "IEND"] {
        animated.extend_from_slice(&0u32.to_be_bytes());
        animated.extend_from_slice(tag.as_bytes());
        animated.extend_from_slice(&[0; 4]);
    }
    assert_eq!(png_frames(&animated), 2);
    let mut still = b"\x89PNG\r\n\x1a\n".to_vec();
    for tag in ["fcTL", "IEND"] {
        still.extend_from_slice(&0u32.to_be_bytes());
        still.extend_from_slice(tag.as_bytes());
        still.extend_from_slice(&[0; 4]);
    }
    assert_eq!(
        png_frames(&still),
        1,
        "a frame control chunk without an animation declaration is not animation"
    );
}

#[test]
fn every_error_reads_as_a_sentence() {
    assert_eq!(DecodeError::NotAnImage.to_string(), "not an image");
    assert_eq!(DecodeError::TooLarge(20).to_string(), "larger than 16 MiB");
    assert_eq!(
        DecodeError::TooManyPixels {
            width: 120_000,
            height: 90_000,
        }
        .to_string(),
        "120000 × 90000 pixels is more than this client decodes"
    );
    assert_eq!(
        DecodeError::Corrupt {
            kind: ImageKind::WebP,
            detail: "no VP8 chunk".to_owned(),
        }
        .to_string(),
        "the WebP could not be decoded: no VP8 chunk"
    );
}

#[test]
fn pixels_outside_an_image_read_as_transparent() {
    let decoded = decode(&encode(ImageKind::Png, &sample())).unwrap();
    assert_eq!(decoded.pixel(WIDTH, 0), [0, 0, 0, 0]);
    assert_eq!(decoded.pixel(0, HEIGHT), [0, 0, 0, 0]);
    assert_eq!(decoded.pixel(u32::MAX, u32::MAX), [0, 0, 0, 0]);
    assert_eq!(decoded.pixel(1, 0)[3], 255);
    assert_eq!(decoded.pixel(0, 0), [0, 0, 0, 0]);
}
