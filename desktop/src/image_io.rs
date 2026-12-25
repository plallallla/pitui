//! The picture half of a binary file: both ends read through [`crate::git_io`],
//! decoded under the limits of `pitui_image`, and the layers a mode draws
//! built from the two. Like `git_io` every call blocks, so it runs on the
//! background executor and never on the UI thread; nothing here touches a
//! window.

use std::{path::PathBuf, sync::Arc};

use pitui_image::{Decoded, ImageKind, MAX_FILE_BYTES, MAX_PIXELS};

use pitui_git::GitFailure;
use pitui_git::desktop::blob::{self, BlobRead};

use crate::diff_state::DiffTarget;
use crate::diff_view::format_size;
use crate::git_io;
use crate::image_state::{ImageLoad, ImageMode, Layers, Picture, Side, kind_of_name};

/// What is read of either end: the lesser of what Git reads in one go and
/// what the decoder takes, so nothing is ever read that could not be decoded.
pub const MAX_IMAGE_BYTES: usize = if MAX_FILE_BYTES < blob::MAX_BLOB_BYTES {
    MAX_FILE_BYTES
} else {
    blob::MAX_BLOB_BYTES
};

/// Reads and decodes the file of `target` on both ends and compares the two.
///
/// The file name or the first bytes decide whether the bytes are a picture at
/// all: without either, the view shows the binary summary and nothing is
/// decoded. A side the end lacks is [`Side::Missing`]; a side too large to
/// read or that the decoder refused is [`Side::Unreadable`] with the sentence
/// the view shows. Only Git itself failing is an `Err`.
pub async fn load(root: PathBuf, target: DiffTarget) -> Result<ImageLoad, GitFailure> {
    let path = target.entry.path.clone();
    let old_path = target
        .entry
        .old_path
        .clone()
        .unwrap_or_else(|| path.clone());
    let hint = kind_of_name(path.as_str()).or_else(|| kind_of_name(old_path.as_str()));
    let new_read = git_io::blob(root.clone(), target.target.clone(), path, MAX_IMAGE_BYTES).await?;
    let old_read = git_io::blob(root, target.base.clone(), old_path, MAX_IMAGE_BYTES).await?;
    if hint.is_none() && prefix_kind(&new_read).is_none() && prefix_kind(&old_read).is_none() {
        return Ok(ImageLoad::NotImage);
    }
    let old = decode_side(old_read, hint);
    let new = decode_side(new_read, hint);
    let comparison = pitui_image::compare(
        old.picture().map(|picture| picture.decoded.as_ref()),
        new.picture().map(|picture| picture.decoded.as_ref()),
    );
    Ok(ImageLoad::Loaded {
        old,
        new,
        comparison,
    })
}

/// Builds what `mode` draws beyond the two pictures: both sides padded onto
/// the `canvas` a swipe lines them up on — a side already that size is taken
/// as it is — or the one picture Overlay and Difference blend them into.
pub fn composite(
    old: Option<Arc<Decoded>>,
    new: Option<Arc<Decoded>>,
    canvas: (u32, u32),
    mode: ImageMode,
) -> Layers {
    let (width, height) = canvas;
    // The session asks for no layer of a canvas this large; the layers take
    // four bytes a pixel of it, so the answer is not built here either.
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Layers::default();
    }
    let (old_side, new_side) = (old, new);
    let (old, new) = (old_side.as_deref(), new_side.as_deref());
    let composite = match mode {
        ImageMode::Overlay => Some(fresh(pitui_image::overlay(old, new, width, height))),
        ImageMode::Difference => Some(fresh(pitui_image::difference(old, new, width, height))),
        ImageMode::SideBySide | ImageMode::Swipe => None,
    };
    let (old, new) = match mode {
        // A side already the size of the canvas is taken as it is, bytes
        // shared rather than copied.
        ImageMode::Swipe => (
            pad(old, width, height).or_else(|| old_side.map(fresh_shared)),
            pad(new, width, height).or_else(|| new_side.map(fresh_shared)),
        ),
        _ => (None, None),
    };
    Layers {
        old,
        new,
        composite,
    }
}

/// The format the start of a read file announces, when it announces one.
fn prefix_kind(read: &BlobRead) -> Option<ImageKind> {
    match read {
        BlobRead::Present { bytes, .. } => pitui_image::sniff(bytes),
        _ => None,
    }
}

/// Decodes one end: the bytes name their format by their magic bytes, or by
/// the extension when they cannot (TGA); a file that is not a picture at all
/// says so rather than failing the whole comparison.
fn decode_side(read: BlobRead, hint: Option<ImageKind>) -> Side {
    match read {
        BlobRead::Missing => Side::Missing,
        BlobRead::TooLarge { size } => {
            Side::Unreadable(format!("{} is too large to decode", format_size(size)))
        }
        BlobRead::Present { bytes, .. } => {
            let kind = pitui_image::sniff(&bytes).or(hint);
            match kind {
                Some(kind) => match pitui_image::decode_as(&bytes, kind) {
                    Ok(decoded) => Side::Picture(fresh(decoded)),
                    Err(error) => Side::Unreadable(error.to_string()),
                },
                None => Side::Unreadable(String::from("not an image")),
            }
        }
    }
}

fn pad(image: Option<&Decoded>, width: u32, height: u32) -> Option<Picture> {
    image
        .and_then(|image| pitui_image::pad(image, width, height))
        .map(fresh)
}

/// A picture as a job hands it back: the session gives it its number.
fn fresh(decoded: Decoded) -> Picture {
    Picture {
        id: 0,
        decoded: Arc::new(decoded),
    }
}

fn fresh_shared(decoded: Arc<Decoded>) -> Picture {
    Picture { id: 0, decoded }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageEncoder;

    #[test]
    fn the_read_limit_is_what_the_decoder_takes() {
        assert_eq!(MAX_IMAGE_BYTES, MAX_FILE_BYTES);
        assert_eq!(MAX_IMAGE_BYTES, blob::MAX_BLOB_BYTES);
    }

    #[test]
    fn a_swipe_pads_both_sides_and_a_blend_builds_one_picture() {
        let old = decoded(2, 2);
        let new = decoded(3, 2);
        let layers = composite(
            Some(Arc::new(old.clone())),
            Some(Arc::new(new.clone())),
            (3, 2),
            ImageMode::Swipe,
        );
        let size = |picture: &Picture| (picture.width(), picture.height());
        assert_eq!(layers.old.as_ref().map(size), Some((3, 2)));
        assert_eq!(layers.new.as_ref().map(size), Some((3, 2)));
        assert!(layers.composite.is_none());
        assert_eq!(
            layers.old.as_ref().map(|picture| picture.id),
            Some(0),
            "unnumbered until interned"
        );
        for mode in [ImageMode::Overlay, ImageMode::Difference] {
            let layers = composite(
                Some(Arc::new(old.clone())),
                Some(Arc::new(new.clone())),
                (3, 2),
                mode,
            );
            assert!(layers.old.is_none() && layers.new.is_none());
            assert_eq!(
                layers.composite.as_ref().map(|picture| picture.width()),
                Some(3)
            );
        }
    }

    #[test]
    fn a_canvas_beyond_the_pixel_budget_builds_nothing() {
        let old = Arc::new(decoded(16_000, 1));
        let new = Arc::new(decoded(1, 16_000));
        for mode in ImageMode::ALL {
            assert_eq!(
                composite(Some(old.clone()), Some(new.clone()), (16_000, 16_000), mode),
                Layers::default()
            );
        }
    }

    #[test]
    fn a_side_by_side_builds_nothing() {
        let layers = composite(None, None, (1, 1), ImageMode::SideBySide);
        assert_eq!(layers, Layers::default());
    }

    #[test]
    fn an_unreadable_side_says_why() {
        assert_eq!(decode_side(BlobRead::Missing, None), Side::Missing);
        assert_eq!(
            decode_side(
                BlobRead::TooLarge {
                    size: 20 * 1024 * 1024
                },
                None
            ),
            Side::Unreadable(String::from("20.0 MB is too large to decode"))
        );
        assert_eq!(
            decode_side(
                BlobRead::Present {
                    bytes: vec![1, 2, 3],
                    size: 3
                },
                None
            ),
            Side::Unreadable(String::from("not an image"))
        );
        let png = pitui_image::decode_as(&encoded(), ImageKind::Png).expect("decodes");
        match decode_side(
            BlobRead::Present {
                bytes: encoded(),
                size: 0,
            },
            None,
        ) {
            Side::Picture(picture) => assert_eq!(*picture.decoded, png),
            other => panic!("a picture, not {other:?}"),
        }
    }

    fn decoded(width: u32, height: u32) -> Decoded {
        Decoded {
            width,
            height,
            kind: ImageKind::Png,
            rgba: [10, 20, 30, 255].repeat((width * height) as usize),
            frames: 1,
        }
    }

    fn encoded() -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        let encoder = image::codecs::png::PngEncoder::new(&mut bytes);
        encoder
            .write_image(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .expect("encodes");
        bytes.into_inner()
    }
}
