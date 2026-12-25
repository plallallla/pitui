//! The pictures of a binary file as the patch column draws them: both ends
//! side by side, swiped, overlaid or differenced, each with the caption that
//! says which end it is; the badges and the buttons the header shows for them;
//! and the quiet column for a binary file that is no picture. The pictures are
//! the `RenderImage`s the workspace uploaded for the pictures on screen; one
//! not uploaded yet draws its place blank for a frame.

use std::{cell::Cell, collections::HashMap, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, Bounds, Context, CursorStyle, Div, DragMoveEvent, ObjectFit, Pixels, RenderImage,
    Size, canvas, div, img, prelude::*, px,
};
use pitui_git::desktop::DiffEnd;
use pitui_image::Decoded;

use crate::diff_view::{
    DiffAction, OnAction, empty_state, failure_state, option_button, sizes_text,
};
use crate::image_state::{self, ImageMode, ImageStatus, ImageView, Picture, Side};
use crate::state::end_label;
use crate::theme;

/// Height of the caption above a picture.
const CAPTION_HEIGHT: f32 = 16.0;
/// Space around and between the pictures.
const PAD: f32 = 12.0;
/// Width of the swipe divider.
const DIVIDER_WIDTH: f32 = 2.0;

/// The drag of the swipe divider.
struct DragSwipe;

/// What the column knows about the pictures of the file on screen beyond the
/// view itself.
pub struct Images<'a> {
    pub image: &'a ImageView,
    /// The uploaded copy of each picture on screen, by its number.
    pub gpu: &'a HashMap<u64, Arc<RenderImage>>,
    /// The size of the area under the header, as the column was last painted.
    pub area: Option<Size<Pixels>>,
    /// Bounds of the swipe box as last painted, for the divider drag.
    pub swipe_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// The badges the header shows for the pictures on screen: the format, the
/// dimensions and what changed; nothing until both ends are known.
pub(crate) fn header_badges(image: &ImageView) -> Vec<AnyElement> {
    if image.status() != ImageStatus::Ready {
        return Vec::new();
    }
    let mut badges = Vec::new();
    if let Some(text) = image_state::format_text(image) {
        badges.push(theme::badge(text, theme::accent(), theme::accent_soft()).into_any_element());
    }
    if let Some(text) = image_state::dimensions_text(image) {
        badges.push(theme::badge(text, theme::text_muted(), theme::chip()).into_any_element());
    }
    if let Some(text) = image_state::change_text(image) {
        badges.push(theme::badge(text, theme::text_muted(), theme::chip()).into_any_element());
    }
    badges
}

/// The buttons the header of a binary file shows: the mode the pictures draw
/// in, once there are any, and the way to the file itself.
pub(crate) fn header_controls<V: 'static>(
    image: &ImageView,
    on_action: OnAction<V>,
    cx: &Context<V>,
) -> Vec<AnyElement> {
    let mut controls = Vec::new();
    if image.status() == ImageStatus::Ready {
        let mode = image.mode();
        for candidate in ImageMode::ALL {
            controls.push(
                option_button(
                    button_id(candidate),
                    candidate.label(),
                    candidate == mode,
                    DiffAction::ImageMode(candidate),
                    on_action.clone(),
                    cx,
                )
                .into_any_element(),
            );
        }
    }
    controls.push(
        option_button(
            "binary-reveal",
            reveal_label(),
            false,
            DiffAction::RevealFile,
            on_action,
            cx,
        )
        .into_any_element(),
    );
    controls
}

/// The element id of a mode's button.
fn button_id(mode: ImageMode) -> &'static str {
    match mode {
        ImageMode::SideBySide => "image-mode-side-by-side",
        ImageMode::Swipe => "image-mode-swipe",
        ImageMode::Overlay => "image-mode-overlay",
        ImageMode::Difference => "image-mode-difference",
    }
}

/// What the system's file manager is called here.
pub(crate) fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else {
        "Show in Explorer"
    }
}

/// The area under the header for a binary file: the pictures in the mode
/// chosen, a word while they load, what Git said when it failed, or the
/// summary of a binary file that is no picture.
pub fn render_images<V: 'static>(
    images: &Images<'_>,
    sizes: (Option<u64>, Option<u64>),
    on_action: OnAction<V>,
    cx: &Context<V>,
) -> Div {
    let image = images.image;
    match image.status() {
        ImageStatus::Ready => {}
        ImageStatus::Pending | ImageStatus::Empty => {
            return empty_state(vec![theme::hint("Loading…").into_any_element()]);
        }
        ImageStatus::Failed(sentence) => {
            return failure_state(&sentence, DiffAction::RetryImage, on_action, cx);
        }
        ImageStatus::NotImage => return binary_summary(sizes, on_action, cx),
    }
    if image.layers_pending() {
        return empty_state(vec![theme::hint("Preparing…").into_any_element()]);
    }
    // The column measures itself as it paints; the pictures wait a frame.
    let Some(area) = images.area else {
        return empty_state(Vec::new());
    };
    let available = Size {
        width: area.width - px(PAD * 2.0),
        height: area.height - px(PAD * 2.0 + CAPTION_HEIGHT),
    };
    if f32::from(available.width) <= 0.0 || f32::from(available.height) <= 0.0 {
        return empty_state(Vec::new());
    }
    match image.mode() {
        ImageMode::SideBySide => side_by_side(images, available),
        ImageMode::Swipe => swipe(images, available, on_action, cx),
        // Until the blend is built — or when it came back empty — the two
        // sides are shown as they are.
        ImageMode::Overlay | ImageMode::Difference => match image.blend() {
            Some(_) => blend(images, available),
            None => side_by_side(images, available),
        },
    }
}

/// A binary file that is no picture: what the patch knows of it, and the way
/// to the file itself.
fn binary_summary<V: 'static>(
    sizes: (Option<u64>, Option<u64>),
    on_action: OnAction<V>,
    cx: &Context<V>,
) -> Div {
    let mut lines = vec![theme::hint("Binary file, no preview").into_any_element()];
    if let Some(sizes) = sizes_text(sizes) {
        lines.push(theme::hint(sizes).into_any_element());
    }
    lines.push(
        option_button(
            "binary-reveal",
            reveal_label(),
            false,
            DiffAction::RevealFile,
            on_action,
            cx,
        )
        .into_any_element(),
    );
    empty_state(lines)
}

/// Both ends next to each other at one scale, the old one on the left.
fn side_by_side(images: &Images<'_>, available: Size<Pixels>) -> Div {
    let image = images.image;
    let (canvas_width, canvas_height) = image.canvas().unwrap_or((0, 0));
    let box_size = Size {
        width: px((f32::from(available.width) - PAD) / 2.0),
        height: px(f32::from(available.height) - CAPTION_HEIGHT),
    };
    let scale = fit(
        canvas_width,
        canvas_height,
        f32::from(box_size.width),
        f32::from(box_size.height),
    );
    div()
        .flex_1()
        .min_h(px(0.0))
        .p(px(PAD))
        .flex()
        .flex_row()
        .items_start()
        .justify_center()
        .gap(px(PAD))
        .child(pane(images, true, box_size, scale))
        .child(pane(images, false, box_size, scale))
}

/// One end: its caption above, the picture or the reason there is none below.
fn pane(images: &Images<'_>, old: bool, box_size: Size<Pixels>, scale: f32) -> Div {
    let image = images.image;
    let side = image.side_of(old);
    let end = if old {
        &image.target().map(|target| target.base.clone())
    } else {
        &image.target().map(|target| target.target.clone())
    };
    let title = end.as_ref().map(end_title).unwrap_or_default();
    let caption = match side.and_then(Side::picture) {
        Some(_) => format!(
            "{title} · {}",
            image_state::side_text(image, old).unwrap_or_default()
        ),
        None => title,
    };
    let body = match side.and_then(Side::picture) {
        Some(picture) => match images.gpu.get(&picture.id) {
            Some(gpu) => picture_at(gpu, picture, scale).into_any_element(),
            None => div()
                .w(px(picture.width() as f32 * scale))
                .h(px(picture.height() as f32 * scale))
                .bg(theme::chip())
                .into_any_element(),
        },
        None => div()
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .p(px(PAD))
            .child(theme::hint(
                image_state::side_text(image, old).unwrap_or_default(),
            ))
            .into_any_element(),
    };
    div()
        .w(box_size.width)
        .h(box_size.height)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(theme::caption(caption))
        .child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .items_center()
                .justify_center()
                .child(body),
        )
}

/// Both ends on top of each other: the new one everywhere, the old one to the
/// left of a divider that is dragged sideways.
fn swipe<V: 'static>(
    images: &Images<'_>,
    available: Size<Pixels>,
    on_action: OnAction<V>,
    cx: &Context<V>,
) -> Div {
    let image = images.image;
    let (canvas_width, canvas_height) = image.canvas().unwrap_or((0, 0));
    let scale = fit(
        canvas_width,
        canvas_height,
        f32::from(available.width),
        f32::from(available.height) - CAPTION_HEIGHT,
    );
    let size = Size {
        width: px(canvas_width as f32 * scale),
        height: px(canvas_height as f32 * scale),
    };
    let fraction = image.swipe();
    let bounds_cell = images.swipe_bounds.clone();
    let painted_cell = images.swipe_bounds.clone();
    let old = layer(images, image.swipe_layer(true));
    let new = layer(images, image.swipe_layer(false));
    let old_title = image
        .target()
        .map(|target| end_title(&target.base))
        .unwrap_or_default();
    let new_title = image
        .target()
        .map(|target| end_title(&target.target))
        .unwrap_or_default();
    let stage = div()
        .id("image-swipe")
        .relative()
        .w(size.width)
        .h(size.height)
        .bg(theme::surface())
        .cursor(CursorStyle::ResizeLeftRight)
        .on_drag(DragSwipe, |_, _, _, cx| cx.new(|_| gpui::Empty))
        .on_drag_move(
            cx.listener(move |view, event: &DragMoveEvent<DragSwipe>, window, cx| {
                let Some(bounds) = bounds_cell.get() else {
                    return;
                };
                let fraction = f32::from(event.event.position.x - bounds.origin.x)
                    / f32::from(bounds.size.width);
                on_action(view, DiffAction::Swipe { fraction }, window, cx);
            }),
        )
        .children(new.map(|gpu| picture_element(&gpu, size)))
        .children(old.map(|gpu| {
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .w(px(f32::from(size.width) * fraction))
                .h(size.height)
                .overflow_hidden()
                .child(picture_element(&gpu, size))
        }))
        .child(
            div()
                .absolute()
                .top(px(0.0))
                .left(px(f32::from(size.width) * fraction - DIVIDER_WIDTH / 2.0))
                .w(px(DIVIDER_WIDTH))
                .h(size.height)
                .bg(theme::accent()),
        )
        // Fills the box without taking space, so its bounds are the box's.
        .child(
            canvas(
                move |painted, _, _| painted_cell.set(Some(painted)),
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        );
    div()
        .flex_1()
        .min_h(px(0.0))
        .p(px(PAD))
        .flex()
        .flex_col()
        .items_center()
        .justify_start()
        .gap(px(4.0))
        .child(
            div()
                .w(size.width)
                .flex()
                .flex_row()
                .justify_between()
                .child(theme::caption(old_title))
                .child(theme::caption(new_title)),
        )
        .child(stage)
}

/// The one picture Overlay or Difference draws.
fn blend(images: &Images<'_>, available: Size<Pixels>) -> Div {
    let image = images.image;
    let Some(picture) = image.blend() else {
        return empty_state(vec![theme::hint("Preparing…").into_any_element()]);
    };
    let scale = fit(
        picture.width(),
        picture.height(),
        f32::from(available.width),
        f32::from(available.height) - CAPTION_HEIGHT,
    );
    let caption = match image_state::change_text(image) {
        Some(change) => format!("{} · {change}", image.mode().label()),
        None => image.mode().label().to_string(),
    };
    div()
        .flex_1()
        .min_h(px(0.0))
        .p(px(PAD))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.0))
        .child(theme::caption(caption))
        .child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .child(match images.gpu.get(&picture.id) {
                    Some(gpu) => picture_at(gpu, picture, scale).into_any_element(),
                    None => div()
                        .w(px(picture.width() as f32 * scale))
                        .h(px(picture.height() as f32 * scale))
                        .bg(theme::chip())
                        .into_any_element(),
                }),
        )
}

/// The uploaded copy of a layer, when it is on screen and uploaded.
fn layer(images: &Images<'_>, picture: Option<&Picture>) -> Option<Arc<RenderImage>> {
    picture.and_then(|picture| images.gpu.get(&picture.id).cloned())
}

/// The picture drawn into `size`, whatever its own proportions: the size was
/// fitted from them.
fn picture_element(gpu: &Arc<RenderImage>, size: Size<Pixels>) -> gpui::Img {
    img(Arc::clone(gpu))
        .w(size.width)
        .h(size.height)
        .object_fit(ObjectFit::Fill)
}

/// The picture drawn at `scale` times its size.
fn picture_at(gpu: &Arc<RenderImage>, picture: &Picture, scale: f32) -> gpui::Img {
    picture_element(
        gpu,
        Size {
            width: px(picture.width() as f32 * scale),
            height: px(picture.height() as f32 * scale),
        },
    )
}

/// The share of its size a picture of `width × height` draws at inside
/// `max_width × max_height`: the smaller fit, and never scaled up.
pub(crate) fn fit(width: u32, height: u32, max_width: f32, max_height: f32) -> f32 {
    if width == 0 || height == 0 || max_width <= 0.0 || max_height <= 0.0 {
        return 0.0;
    }
    (max_width / width as f32)
        .min(max_height / height as f32)
        .min(1.0)
}

/// A decoded picture as the GPU takes it: one BGRA frame, the order GPUI
/// draws in (`decode_static_image_from_decoder` does the same swap). `None`
/// for a picture whose bytes do not add up to its size.
pub(crate) fn to_render_image(decoded: &Decoded) -> Option<Arc<RenderImage>> {
    let (width, height) = (decoded.width as usize, decoded.height as usize);
    if width == 0 || height == 0 || decoded.rgba.len() != width * height * 4 {
        return None;
    }
    let mut bgra = decoded.rgba.clone();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let frame = image::RgbaImage::from_raw(decoded.width, decoded.height, bgra)?;
    Some(Arc::new(RenderImage::new(smallvec::SmallVec::from_const(
        [image::Frame::new(frame)],
    ))))
}

/// What an end is called above a picture.
pub(crate) fn end_title(end: &DiffEnd) -> String {
    match end {
        DiffEnd::EmptyTree => String::from("Empty tree"),
        DiffEnd::Index => String::from("Index"),
        DiffEnd::Worktree => String::from("Working tree"),
        DiffEnd::Commit(_) | DiffEnd::Stash(_) => end_label(end).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_never_scaled_up() {
        assert_eq!(fit(100, 50, 400.0, 400.0), 1.0);
        assert_eq!(fit(100, 50, 50.0, 400.0), 0.5);
        assert_eq!(fit(100, 50, 400.0, 10.0), 0.2);
        assert_eq!(fit(0, 50, 400.0, 400.0), 0.0);
        assert_eq!(fit(100, 0, 400.0, 400.0), 0.0);
        assert_eq!(fit(100, 50, 0.0, 400.0), 0.0);
        assert_eq!(fit(100, 50, 400.0, -1.0), 0.0);
    }

    #[test]
    fn an_end_is_named_above_its_picture() {
        use pitui_core::CommitHash;
        assert_eq!(end_title(&DiffEnd::EmptyTree), "Empty tree");
        assert_eq!(end_title(&DiffEnd::Index), "Index");
        assert_eq!(end_title(&DiffEnd::Worktree), "Working tree");
        assert_eq!(end_title(&DiffEnd::Stash(2)), end_label(&DiffEnd::Stash(2)));
        let oid = CommitHash(String::from("0123456789abcdef0123456789abcdef01234567"));
        assert_eq!(end_title(&DiffEnd::Commit(oid)), "01234567");
    }

    #[test]
    fn every_mode_has_a_button() {
        for mode in ImageMode::ALL {
            assert!(!mode.label().is_empty());
        }
        assert!(!reveal_label().is_empty());
    }

    #[test]
    fn a_picture_becomes_one_bgra_frame() {
        use pitui_image::{Decoded, ImageKind};
        let decoded = Decoded {
            width: 1,
            height: 2,
            kind: ImageKind::Png,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 128],
            frames: 1,
        };
        let rendered = to_render_image(&decoded).expect("one frame");
        assert_eq!(rendered.frame_count(), 1);
        assert_eq!(i32::from(rendered.size(0).width), 1);
        assert_eq!(i32::from(rendered.size(0).height), 2);
        // Red first and green second: the swap puts blue where red was.
        let bytes = rendered.as_bytes(0).expect("pixels");
        assert_eq!(bytes, &[0, 0, 255, 255, 0, 255, 0, 128]);
        let broken = Decoded {
            rgba: vec![1, 2, 3],
            ..decoded
        };
        assert!(to_render_image(&broken).is_none());
    }
}
