//! State of the picture comparison that stands in for the patch when the
//! file on screen is a picture: what each end decoded to, the mode the two
//! are shown in, and the layers a mode needs beyond the pictures themselves.
//!
//! Nothing here touches GPUI. The bytes are read and decoded in the background
//! by [`crate::image_io`] and handed back through the session; the view keeps
//! GPU-side copies of the pictures keyed by [`Picture::id`], so a picture is
//! uploaded once however many frames it is drawn in, and a picture that went
//! off screen is never uploaded again under the same number.

use std::sync::Arc;

use pitui_image::{Comparison, Decoded, ImageKind, MAX_PIXELS};

use crate::diff_state::DiffTarget;

/// How the two pictures of a file are shown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageMode {
    /// The old picture on the left, the new one on the right, at one scale.
    SideBySide,
    /// Both pictures on top of each other; the old one shows to the left of
    /// a divider that is dragged sideways.
    Swipe,
    /// Both pictures blended half and half.
    Overlay,
    /// The new picture dimmed, every pixel that differs painted red.
    Difference,
}

impl ImageMode {
    pub const ALL: [ImageMode; 4] = [
        ImageMode::SideBySide,
        ImageMode::Swipe,
        ImageMode::Overlay,
        ImageMode::Difference,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ImageMode::SideBySide => "Side by side",
            ImageMode::Swipe => "Swipe",
            ImageMode::Overlay => "Overlay",
            ImageMode::Difference => "Difference",
        }
    }

    /// Whether the mode draws one picture built from both sides.
    fn blends(self) -> bool {
        matches!(self, ImageMode::Overlay | ImageMode::Difference)
    }
}

/// One decoded picture under the number the view knows its GPU copy by. A
/// picture coming out of a background job carries `0`; the session assigns
/// the number when it takes the picture in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Picture {
    pub id: u64,
    pub decoded: Arc<Decoded>,
}

impl Picture {
    pub fn width(&self) -> u32 {
        self.decoded.width
    }

    pub fn height(&self) -> u32 {
        self.decoded.height
    }
}

/// What one end's file became.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Side {
    Picture(Picture),
    /// The end has no file at the path: an addition or a deletion.
    Missing,
    /// The file is there but no picture came out of it; the sentence says
    /// why, as the view shows it.
    Unreadable(String),
}

impl Side {
    pub fn picture(&self) -> Option<&Picture> {
        match self {
            Side::Picture(picture) => Some(picture),
            _ => None,
        }
    }
}

/// The pictures a mode draws that neither side holds as it is: both sides
/// padded onto the canvas a swipe lines them up on, and the one picture
/// Overlay and Difference draw.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Layers {
    pub old: Option<Picture>,
    pub new: Option<Picture>,
    pub composite: Option<Picture>,
}

/// A job for [`crate::image_io`]: read and decode both ends, or build the
/// layers of a mode from the pictures on screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImageRequest {
    Load { sequence: u64, target: DiffTarget },
    Composite { sequence: u64, mode: ImageMode },
}

impl ImageRequest {
    pub fn sequence(&self) -> u64 {
        match self {
            ImageRequest::Load { sequence, .. } | ImageRequest::Composite { sequence, .. } => {
                *sequence
            }
        }
    }
}

/// The pictures a composite is built from and the size it gets.
pub type CompositeParts = (Option<Arc<Decoded>>, Option<Arc<Decoded>>, (u32, u32));

/// What reading both ends came back with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImageLoad {
    /// Neither end is a picture; the binary summary shows instead.
    NotImage,
    Loaded {
        old: Side,
        new: Side,
        comparison: Comparison,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImageStatus {
    /// Nothing is on screen.
    Empty,
    /// The ends are being read.
    Pending,
    /// Both ends are known, as pictures or as the reason they are not.
    Ready,
    /// The file is binary but no picture.
    NotImage,
    /// Git could not read an end; the sentence is what it said.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImageView {
    mode: ImageMode,
    /// Where the swipe divider sits, as a share of the width from the left.
    swipe: f32,
    status: ImageStatus,
    target: Option<DiffTarget>,
    pending: Option<ImageRequest>,
    /// The request the next `take_request` hands out.
    queued: Option<ImageRequest>,
    /// The patch on screen was read again since the pictures were, so they may
    /// describe bytes that are no longer there.
    stale: bool,
    old: Option<Side>,
    new: Option<Side>,
    comparison: Option<Comparison>,
    layers: Layers,
    /// The mode `layers` were built for, when they were.
    layers_mode: Option<ImageMode>,
    sequence: u64,
    next_id: u64,
}

impl Default for ImageView {
    fn default() -> Self {
        Self {
            mode: ImageMode::SideBySide,
            swipe: 0.5,
            status: ImageStatus::Empty,
            target: None,
            pending: None,
            queued: None,
            stale: false,
            old: None,
            new: None,
            comparison: None,
            layers: Layers::default(),
            layers_mode: None,
            sequence: 0,
            next_id: 0,
        }
    }
}

impl ImageView {
    pub fn mode(&self) -> ImageMode {
        self.mode
    }

    pub fn swipe(&self) -> f32 {
        self.swipe
    }

    pub fn status(&self) -> ImageStatus {
        self.status.clone()
    }

    pub fn target(&self) -> Option<&DiffTarget> {
        self.target.as_ref()
    }

    pub fn old(&self) -> Option<&Side> {
        self.old.as_ref()
    }

    pub fn new_side(&self) -> Option<&Side> {
        self.new.as_ref()
    }

    pub fn comparison(&self) -> Option<Comparison> {
        self.comparison
    }

    /// The request a job should run now, if any; handed out once.
    pub fn take_request(&mut self) -> Option<ImageRequest> {
        self.queued.take()
    }

    /// Shows the pictures of `target` when they are not the ones on screen;
    /// a load is queued for a new target, a stale one or an empty view, and
    /// the mode and the divider stay where the user put them.
    pub fn begin(&mut self, target: &DiffTarget) {
        let fresh = self.target.as_ref() != Some(target);
        if !fresh && !self.stale && self.status != ImageStatus::Empty {
            return;
        }
        if fresh {
            self.old = None;
            self.new = None;
            self.comparison = None;
            self.layers = Layers::default();
            self.layers_mode = None;
            self.status = ImageStatus::Pending;
        }
        // A reload keeps the pictures on screen, layers included, under the
        // badges that describe them, until the new ones land.
        self.target = Some(target.clone());
        self.stale = false;
        self.queue_load();
    }

    /// The patch on screen was read again: whatever the pictures describe may
    /// be older than what Git just said about the file.
    pub fn mark_stale(&mut self) {
        self.stale = true;
    }

    /// Asks for the pictures of the target on screen again after Git failed.
    pub fn retry(&mut self) {
        if self.target.is_none() || !matches!(self.status, ImageStatus::Failed(_)) {
            return;
        }
        self.status = ImageStatus::Pending;
        self.queue_load();
    }

    /// Forgets the file on screen; the mode and the divider survive. Returns
    /// whether anything was on screen.
    pub fn clear(&mut self) -> bool {
        let had = self.status != ImageStatus::Empty;
        self.status = ImageStatus::Empty;
        self.target = None;
        self.pending = None;
        self.queued = None;
        self.stale = false;
        self.old = None;
        self.new = None;
        self.comparison = None;
        self.layers = Layers::default();
        self.layers_mode = None;
        had
    }

    fn queue_load(&mut self) {
        let Some(target) = self.target.clone() else {
            return;
        };
        self.sequence += 1;
        let request = ImageRequest::Load {
            sequence: self.sequence,
            target,
        };
        self.pending = Some(request.clone());
        self.queued = Some(request);
    }

    /// Whether a response belongs to the request in flight.
    fn accepts(&self, request: &ImageRequest) -> bool {
        self.pending.as_ref() == Some(request) && request.sequence() == self.sequence
    }

    /// Takes what the load of both ends came back with. A load for a target
    /// that is no longer on screen is dropped; one that lands queues the
    /// layers of the current mode when it needs any.
    pub fn apply_load(
        &mut self,
        request: &ImageRequest,
        outcome: Result<ImageLoad, String>,
    ) -> bool {
        if !self.accepts(request) {
            return false;
        }
        self.pending = None;
        match outcome {
            Ok(ImageLoad::NotImage) => {
                self.status = ImageStatus::NotImage;
            }
            Ok(ImageLoad::Loaded {
                old,
                new,
                comparison,
            }) => {
                // A side that read the same stays as it is, number and GPU
                // copy included; layers built for other bytes are not
                // pictures of these.
                let (keep_old, keep_new) =
                    (self.same_bytes(true, &old), self.same_bytes(false, &new));
                if !(keep_old && keep_new) {
                    self.layers = Layers::default();
                    self.layers_mode = None;
                }
                let old = if keep_old {
                    self.old.take().expect("the side compared equal")
                } else {
                    self.intern(old)
                };
                let new = if keep_new {
                    self.new.take().expect("the side compared equal")
                } else {
                    self.intern(new)
                };
                self.old = Some(old);
                self.new = Some(new);
                self.comparison = Some(comparison);
                self.status = ImageStatus::Ready;
            }
            Err(sentence) => {
                self.status = ImageStatus::Failed(sentence);
                self.old = None;
                self.new = None;
                self.comparison = None;
            }
        }
        self.queue_layers();
        true
    }

    /// Takes the layers of `request`'s mode; a mode switched away from in the
    /// meantime is served right after, as the next queued request.
    pub fn apply_layers(&mut self, request: &ImageRequest, layers: Layers) -> bool {
        if !self.accepts(request) {
            return false;
        }
        self.pending = None;
        let ImageRequest::Composite { mode, .. } = request else {
            return true;
        };
        self.layers = Layers {
            old: layers.old.map(|picture| self.intern_picture(picture)),
            new: layers.new.map(|picture| self.intern_picture(picture)),
            composite: layers.composite.map(|picture| self.intern_picture(picture)),
        };
        self.layers_mode = Some(*mode);
        self.queue_layers();
        true
    }

    /// Shows the two sides in `mode`; the layers it needs are queued when
    /// they are not on screen. Returns whether the mode changed.
    pub fn set_mode(&mut self, mode: ImageMode) -> bool {
        if mode == self.mode {
            return false;
        }
        self.mode = mode;
        self.queue_layers();
        true
    }

    /// Moves the swipe divider to `fraction` of the width, kept between the
    /// two edges. Returns whether it moved.
    pub fn set_swipe(&mut self, fraction: f32) -> bool {
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            self.swipe
        };
        let moved = fraction != self.swipe;
        self.swipe = fraction;
        moved
    }

    /// Whether the current mode needs layers that are not on screen yet, in
    /// which case the view says so instead of drawing the wrong thing.
    pub fn layers_pending(&self) -> bool {
        self.status == ImageStatus::Ready && self.layers_missing()
    }

    /// Whether the layers of a mode can be built at all: they take four bytes
    /// per pixel of the canvas, and two narrow pictures of extreme aspect
    /// ratio can name a canvas no side is charged for.
    fn canvas_fits(&self) -> bool {
        self.canvas()
            .is_some_and(|(width, height)| u64::from(width) * u64::from(height) <= MAX_PIXELS)
    }

    fn layers_missing(&self) -> bool {
        match self.mode {
            ImageMode::SideBySide => false,
            ImageMode::Swipe => {
                self.sizes_differ() && self.canvas_fits() && self.layers_mode != Some(self.mode)
            }
            // Whatever came back for a mode is what the mode draws; an answer
            // without a composite is not asked for again.
            ImageMode::Overlay | ImageMode::Difference => {
                self.canvas_fits() && self.layers_mode != Some(self.mode)
            }
        }
    }

    fn queue_layers(&mut self) {
        // Nothing is queued over a load in flight: its answer looks for what
        // the mode needs next, and would be dropped otherwise.
        if matches!(self.pending, Some(ImageRequest::Load { .. }))
            || self.status != ImageStatus::Ready
            || !self.layers_missing()
        {
            return;
        }
        self.sequence += 1;
        let request = ImageRequest::Composite {
            sequence: self.sequence,
            mode: self.mode,
        };
        self.pending = Some(request.clone());
        self.queued = Some(request);
    }

    /// Whether the two sides are pictures of different sizes, which is when
    /// a swipe needs them padded onto one canvas.
    pub fn sizes_differ(&self) -> bool {
        self.comparison
            .is_some_and(|comparison| !comparison.same_size)
    }

    /// The canvas both sides line up on: the larger width and the larger
    /// height, once both sides are known.
    pub fn canvas(&self) -> Option<(u32, u32)> {
        self.comparison
            .map(|comparison| (comparison.width, comparison.height))
    }

    /// The picture a swipe draws for a side: the padded one when the sizes
    /// differ, the side's own picture otherwise or when the canvas is too
    /// large to build, and `None` while a padded one is still being built.
    pub fn swipe_layer(&self, old: bool) -> Option<&Picture> {
        if self.sizes_differ() && self.canvas_fits() {
            if self.layers_mode != Some(ImageMode::Swipe) {
                return None;
            }
            return if old {
                &self.layers.old
            } else {
                &self.layers.new
            }
            .as_ref();
        }
        self.side_of(old).and_then(Side::picture)
    }

    /// The picture Overlay or Difference draws, once it is built.
    pub fn blend(&self) -> Option<&Picture> {
        if self.layers_mode != Some(self.mode) || !self.mode.blends() {
            return None;
        }
        self.layers.composite.as_ref()
    }

    /// Every picture on screen, whatever it is drawn for; what the view keeps
    /// GPU copies of.
    pub fn pictures(&self) -> Vec<Picture> {
        let mut pictures = Vec::new();
        for side in [self.old.as_ref(), self.new.as_ref()].into_iter().flatten() {
            if let Some(picture) = side.picture() {
                pictures.push(picture.clone());
            }
        }
        pictures.extend(self.layers.old.iter().cloned());
        pictures.extend(self.layers.new.iter().cloned());
        pictures.extend(self.layers.composite.iter().cloned());
        pictures
    }

    /// What one end became, once both are known.
    pub fn side_of(&self, old: bool) -> Option<&Side> {
        if old {
            self.old.as_ref()
        } else {
            self.new.as_ref()
        }
    }

    fn intern(&mut self, side: Side) -> Side {
        match side {
            Side::Picture(picture) => Side::Picture(self.intern_picture(picture)),
            other => other,
        }
    }

    /// Whether the side on screen shows the bytes `side` came back with: what
    /// a refresh that changed nothing hands back.
    fn same_bytes(&self, old: bool, side: &Side) -> bool {
        match (self.side_of(old), side) {
            (Some(Side::Picture(own)), Side::Picture(fresh)) => *own.decoded == *fresh.decoded,
            (Some(own), fresh) => own == fresh,
            (None, _) => false,
        }
    }

    fn intern_picture(&mut self, picture: Picture) -> Picture {
        // A layer built from a side's own bytes is that side's picture, number
        // and GPU copy included.
        let shared = [self.old.as_ref(), self.new.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(Side::picture)
            .find(|own| Arc::ptr_eq(&own.decoded, &picture.decoded))
            .cloned();
        if let Some(own) = shared {
            return own;
        }
        let id = self.next_id;
        self.next_id += 1;
        Picture { id, ..picture }
    }
}

/// The format of the pictures on screen as the header shows it, with the
/// frames of an animated file, of which only the first is compared.
pub fn format_text(image: &ImageView) -> Option<String> {
    let picture = image
        .old()
        .and_then(Side::picture)
        .or_else(|| image.new_side().and_then(Side::picture))?;
    let decoded = &picture.decoded;
    let frames = if decoded.frames > 1 {
        format!(" · {} frames, first shown", decoded.frames)
    } else {
        String::new()
    };
    Some(format!("{}{frames}", decoded.kind.label()))
}

/// The sizes of the two pictures as the header shows them: one pair when
/// they match, the old and the new one otherwise.
pub fn dimensions_text(image: &ImageView) -> Option<String> {
    let dimensions = |old: bool| {
        image
            .side_of(old)
            .and_then(Side::picture)
            .map(|picture| format!("{} × {}", picture.width(), picture.height()))
    };
    match (dimensions(true), dimensions(false)) {
        (Some(old), Some(new)) if old == new => Some(old),
        (Some(old), Some(new)) => Some(format!("{old} → {new}")),
        (Some(one), None) | (None, Some(one)) => Some(one),
        (None, None) => None,
    }
}

/// What the pixel comparison found, in a sentence.
pub fn change_text(image: &ImageView) -> Option<String> {
    let comparison = image.comparison()?;
    let size = if comparison.same_size {
        ""
    } else {
        " · sizes differ"
    };
    if comparison.changed == 0 {
        return Some(format!(
            "{}{size}",
            if comparison.same_size {
                "Identical pixels"
            } else {
                "Same pixels"
            }
        ));
    }
    Some(format!(
        "{} pixels changed · {:.1}%{size}",
        thousands(comparison.changed),
        comparison.percent()
    ))
}

/// The line under a picture: its size, that the side has nothing, or why
/// nothing could be decoded.
pub fn side_text(image: &ImageView, old: bool) -> Option<String> {
    match image.side_of(old)? {
        Side::Picture(picture) => Some(format!("{} × {}", picture.width(), picture.height())),
        Side::Missing => Some(String::from("Not on this side")),
        Side::Unreadable(sentence) => Some(sentence.clone()),
    }
}

/// `12,345`: a count the way a file manager writes it.
pub fn thousands(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// The kind a file name announces, by its extension alone: the cheap check
/// that decides whether a binary file is worth reading for a picture at all.
pub fn kind_of_name(path: &str) -> Option<ImageKind> {
    let extension = path.rsplit_once('.')?.1;
    ImageKind::from_extension(extension)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_tree::FileEntry;
    use pitui_core::GitPath;
    use pitui_git::desktop::ChangeKind;
    use pitui_git::desktop::DiffEnd;

    fn target() -> DiffTarget {
        DiffTarget {
            base: DiffEnd::Index,
            target: DiffEnd::Worktree,
            entry: FileEntry {
                path: GitPath::from("logo.png"),
                old_path: None,
                kind: ChangeKind::Modified,
            },
        }
    }

    fn decoded(width: u32, height: u32, pixel: [u8; 4]) -> Arc<Decoded> {
        Arc::new(Decoded {
            width,
            height,
            kind: ImageKind::Png,
            rgba: pixel.repeat(width as usize * height as usize),
            frames: 1,
        })
    }

    fn loaded(old: Option<(u32, u32)>, new: Option<(u32, u32)>) -> ImageLoad {
        let side = |size, pixel| match size {
            Some((width, height)) => Side::Picture(Picture {
                id: 0,
                decoded: decoded(width, height, pixel),
            }),
            None => Side::Missing,
        };
        let old_side = side(old, [0, 0, 0, 255]);
        let new_side = side(new, [0, 0, 0, 255]);
        let comparison = pitui_image::compare(
            old_side.picture().map(|picture| picture.decoded.as_ref()),
            new_side.picture().map(|picture| picture.decoded.as_ref()),
        );
        ImageLoad::Loaded {
            old: old_side,
            new: new_side,
            comparison,
        }
    }

    fn ready(old: Option<(u32, u32)>, new: Option<(u32, u32)>) -> ImageView {
        let mut image = ImageView::default();
        image.begin(&target());
        let request = image.take_request().expect("a load is queued");
        assert!(image.apply_load(&request, Ok(loaded(old, new))));
        image
    }

    #[test]
    fn a_new_target_queues_a_load_and_the_same_target_does_not() {
        let mut image = ImageView::default();
        image.begin(&target());
        let request = image.take_request().expect("a load is queued");
        assert_eq!(request.sequence(), 1);
        assert_eq!(image.status(), ImageStatus::Pending);
        image.begin(&target());
        assert!(image.take_request().is_none(), "nothing new to run");
        assert!(image.apply_load(&request, Ok(ImageLoad::NotImage)));
        assert_eq!(image.status(), ImageStatus::NotImage);
        image.begin(&target());
        assert!(
            image.take_request().is_none(),
            "the answer for this target is on screen"
        );
    }

    #[test]
    fn a_stale_view_loads_again_and_a_new_target_drops_the_old_answer() {
        let mut image = ready(Some((2, 2)), Some((2, 2)));
        let before = image.pictures();
        image.mark_stale();
        image.begin(&target());
        let request = image.take_request().expect("a fresh load is queued");
        assert_eq!(request.sequence(), 2);
        assert_eq!(
            image.status(),
            ImageStatus::Ready,
            "the old pictures stay on screen"
        );
        assert_eq!(image.pictures(), before);
        assert!(image.apply_load(&request, Ok(loaded(Some((4, 4)), Some((4, 4))))));
        assert_eq!(image.canvas(), Some((4, 4)));
        assert!(
            image.pictures().iter().all(|picture| picture.width() == 4),
            "the old pictures are gone"
        );
        let mut other = target();
        other.entry.path = GitPath::from("other.png");
        image.begin(&other);
        let newer = image.take_request().expect("the other file loads");
        assert!(
            !image.apply_load(&request, Ok(loaded(None, None))),
            "stale answer dropped"
        );
        assert!(image.apply_load(&newer, Ok(loaded(None, None))));
    }

    #[test]
    fn a_reload_that_read_the_same_keeps_the_layers_and_the_numbers() {
        let mut image = ready(Some((2, 2)), Some((3, 2)));
        image.set_mode(ImageMode::Swipe);
        let request = image.take_request().expect("padding is queued");
        let padded = Picture {
            id: 0,
            decoded: decoded(3, 2, [0, 0, 0, 255]),
        };
        assert!(image.apply_layers(
            &request,
            Layers {
                old: Some(padded),
                ..Layers::default()
            }
        ));
        let ids = |image: &ImageView| {
            image
                .pictures()
                .iter()
                .map(|picture| picture.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&image), vec![0, 1, 2]);
        let padding = image.swipe_layer(true).cloned();

        // A refresh reads the same bytes: nothing on screen changes.
        image.mark_stale();
        image.begin(&target());
        let reload = image.take_request().expect("a reload is queued");
        assert_eq!(image.status(), ImageStatus::Ready);
        assert_eq!(ids(&image), vec![0, 1, 2]);
        assert!(image.apply_load(&reload, Ok(loaded(Some((2, 2)), Some((3, 2))))));
        assert_eq!(
            ids(&image),
            vec![0, 1, 2],
            "the same bytes keep their numbers"
        );
        assert_eq!(
            image.swipe_layer(true).cloned(),
            padding,
            "the padding built for them stays"
        );
        assert!(image.take_request().is_none(), "nothing to build again");

        // Bytes that changed: the padding goes, and is built for the new picture.
        image.mark_stale();
        image.begin(&target());
        let reload = image.take_request().expect("a reload is queued");
        assert!(image.apply_load(&reload, Ok(loaded(Some((4, 4)), Some((3, 2))))));
        assert!(image.swipe_layer(true).is_none(), "the old padding is gone");
        let padding = image.take_request().expect("padding is queued");
        assert!(matches!(
            padding,
            ImageRequest::Composite {
                mode: ImageMode::Swipe,
                ..
            }
        ));
    }

    #[test]
    fn pictures_get_distinct_numbers_however_they_arrive() {
        let mut image = ready(Some((2, 2)), Some((2, 2)));
        let ids: Vec<u64> = image.pictures().iter().map(|picture| picture.id).collect();
        assert_eq!(ids, vec![0, 1]);
        image.set_mode(ImageMode::Overlay);
        let request = image.take_request().expect("an overlay is queued");
        let blend = Picture {
            id: 0,
            decoded: decoded(2, 2, [1, 1, 1, 255]),
        };
        assert!(image.apply_layers(
            &request,
            Layers {
                composite: Some(blend),
                ..Layers::default()
            }
        ));
        let ids: Vec<u64> = image.pictures().iter().map(|picture| picture.id).collect();
        assert_eq!(ids, vec![0, 1, 2]);
        assert_eq!(image.blend().map(|picture| picture.id), Some(2));
    }

    #[test]
    fn a_failed_load_queues_nothing_until_asked_again() {
        let mut image = ImageView::default();
        image.begin(&target());
        let request = image.take_request().expect("a load is queued");
        assert!(image.apply_load(&request, Err(String::from("git said no"))));
        assert_eq!(
            image.status(),
            ImageStatus::Failed(String::from("git said no"))
        );
        assert!(image.take_request().is_none());
        image.set_mode(ImageMode::Difference);
        assert!(image.take_request().is_none(), "no pictures to blend");
        image.retry();
        let request = image.take_request().expect("a retry loads again");
        assert_eq!(request.sequence(), 2);
    }

    #[test]
    fn same_sized_pictures_swipe_without_layers_and_blends_queue_one() {
        let mut image = ready(Some((2, 2)), Some((2, 2)));
        image.set_mode(ImageMode::Swipe);
        assert!(
            image.take_request().is_none(),
            "the pictures line up already"
        );
        assert!(!image.layers_pending());
        assert!(image.swipe_layer(true).is_some());
        assert!(image.set_mode(ImageMode::Overlay));
        let request = image.take_request().expect("an overlay is queued");
        assert!(image.layers_pending(), "nothing to draw until it lands");
        assert!(image.blend().is_none());
        assert!(image.apply_layers(&request, Layers::default()));
        assert!(
            !image.layers_pending(),
            "an empty answer is still an answer"
        );
    }

    #[test]
    fn different_sizes_queue_padding_for_a_swipe_and_serve_the_latest_mode() {
        let mut image = ready(Some((2, 2)), Some((3, 2)));
        assert!(image.sizes_differ());
        assert_eq!(image.canvas(), Some((3, 2)));
        image.set_mode(ImageMode::Swipe);
        let request = image.take_request().expect("padding is queued");
        assert!(image.swipe_layer(true).is_none(), "not until it lands");
        // The user moves on before the padding lands.
        assert!(image.set_mode(ImageMode::Difference));
        let blend_request = image.take_request().expect("the difference is queued");
        assert!(
            !image.apply_layers(&request, Layers::default()),
            "the old one is dropped"
        );
        let blend = Picture {
            id: 0,
            decoded: decoded(3, 2, [9, 9, 9, 255]),
        };
        assert!(image.apply_layers(
            &blend_request,
            Layers {
                composite: Some(blend),
                ..Layers::default()
            }
        ));
        assert!(image.take_request().is_none(), "nothing else was waiting");
        assert!(image.blend().is_some());
        // Back to swipe: the padding was never built, so it is asked for now.
        image.set_mode(ImageMode::Swipe);
        assert!(image.take_request().is_some());
        assert!(image.layers_pending());
    }

    #[test]
    fn a_canvas_too_large_to_build_is_never_asked_for() {
        // Each side fits the pixel budget; the canvas they name does not.
        let wide = decoded(16_000, 1, [0, 0, 0, 255]);
        let tall = decoded(1, 16_000, [0, 0, 0, 255]);
        let comparison = pitui_image::compare(Some(&wide), Some(&tall));
        let mut image = ImageView::default();
        image.begin(&target());
        let request = image.take_request().expect("a load is queued");
        assert!(image.apply_load(
            &request,
            Ok(ImageLoad::Loaded {
                old: Side::Picture(Picture {
                    id: 0,
                    decoded: wide
                }),
                new: Side::Picture(Picture {
                    id: 0,
                    decoded: tall
                }),
                comparison,
            })
        ));
        assert_eq!(image.canvas(), Some((16_000, 16_000)));
        assert!(image.sizes_differ());
        for mode in [ImageMode::Swipe, ImageMode::Overlay, ImageMode::Difference] {
            assert!(image.set_mode(mode));
            assert!(
                image.take_request().is_none(),
                "nothing is built for {mode:?}"
            );
            assert!(!image.layers_pending());
        }
        assert!(
            image.swipe_layer(true).is_some(),
            "the sides are shown as they are"
        );
        assert!(
            image.blend().is_none(),
            "and the view shows them side by side"
        );
    }

    #[test]
    fn a_layer_sharing_a_sides_bytes_keeps_that_sides_number() {
        let mut image = ready(Some((2, 2)), Some((3, 2)));
        let new_id = image
            .new_side()
            .and_then(Side::picture)
            .map(|picture| picture.id)
            .expect("a picture");
        image.set_mode(ImageMode::Swipe);
        let request = image.take_request().expect("padding is queued");
        // The new side is already the size of the canvas, so the job hands its
        // own bytes back instead of a copy.
        let shared = image
            .new_side()
            .and_then(Side::picture)
            .map(|picture| Picture {
                id: 0,
                decoded: Arc::clone(&picture.decoded),
            });
        assert!(image.apply_layers(
            &request,
            Layers {
                old: Some(Picture {
                    id: 0,
                    decoded: decoded(3, 2, [0, 0, 0, 0]),
                }),
                new: shared,
                composite: None,
            }
        ));
        assert_eq!(
            image.swipe_layer(false).map(|picture| picture.id),
            Some(new_id)
        );
        assert!(
            image
                .swipe_layer(true)
                .is_some_and(|picture| picture.id != new_id)
        );
    }

    #[test]
    fn the_swipe_divider_stays_between_the_edges() {
        let mut image = ImageView::default();
        assert_eq!(image.swipe(), 0.5);
        assert!(image.set_swipe(1.4));
        assert_eq!(image.swipe(), 1.0);
        assert!(image.set_swipe(-0.2));
        assert_eq!(image.swipe(), 0.0);
        assert!(!image.set_swipe(0.0));
        assert!(!image.set_swipe(f32::NAN), "a NaN moves nothing");
        assert_eq!(image.swipe(), 0.0);
        image.set_swipe(0.25);
        image.clear();
        assert_eq!(image.swipe(), 0.25, "the divider is the user's, kept");
        assert_eq!(image.mode(), ImageMode::SideBySide);
    }

    #[test]
    fn clearing_forgets_the_file_but_keeps_the_arrangement() {
        let mut image = ready(Some((2, 2)), Some((2, 2)));
        image.set_mode(ImageMode::Difference);
        assert!(image.clear());
        assert_eq!(image.status(), ImageStatus::Empty);
        assert!(image.target().is_none());
        assert!(image.comparison().is_none());
        assert!(image.pictures().is_empty());
        assert!(!image.clear(), "nothing left to forget");
        assert_eq!(image.mode(), ImageMode::Difference);
    }

    #[test]
    fn header_texts_describe_the_pictures() {
        let same = ready(Some((1024, 768)), Some((1024, 768)));
        assert_eq!(format_text(&same).as_deref(), Some("PNG"));
        assert_eq!(dimensions_text(&same).as_deref(), Some("1024 × 768"));
        assert_eq!(change_text(&same).as_deref(), Some("Identical pixels"));

        let resized = ready(Some((1024, 768)), Some((800, 600)));
        assert_eq!(
            dimensions_text(&resized).as_deref(),
            Some("1024 × 768 → 800 × 600")
        );
        let change = change_text(&resized).expect("a comparison");
        assert!(change.ends_with(" · sizes differ"), "{change}");
        assert!(change.contains("pixels changed · "), "{change}");

        let added = ready(None, Some((800, 600)));
        assert_eq!(dimensions_text(&added).as_deref(), Some("800 × 600"));
        assert_eq!(side_text(&added, true).as_deref(), Some("Not on this side"));
        assert_eq!(side_text(&added, false).as_deref(), Some("800 × 600"));
        assert!(change_text(&added).is_some_and(|text| text.contains("pixels changed")));
    }

    #[test]
    fn an_unreadable_side_is_shown_by_its_sentence() {
        let mut image = ImageView::default();
        image.begin(&target());
        let request = image.take_request().expect("a load is queued");
        let unreadable = Side::Unreadable(String::from("the PNG could not be decoded: broken"));
        let new = Side::Picture(Picture {
            id: 0,
            decoded: decoded(4, 4, [3, 3, 3, 255]),
        });
        let comparison = pitui_image::compare(None, Some(new.picture().unwrap().decoded.as_ref()));
        assert!(image.apply_load(
            &request,
            Ok(ImageLoad::Loaded {
                old: unreadable,
                new: new.clone(),
                comparison,
            })
        ));
        assert_eq!(
            side_text(&image, true).as_deref(),
            Some("the PNG could not be decoded: broken")
        );
        assert_eq!(dimensions_text(&image).as_deref(), Some("4 × 4"));
        assert_eq!(format_text(&image).as_deref(), Some("PNG"));
    }

    #[test]
    fn counts_are_grouped_and_extensions_recognised() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(12), "12");
        assert_eq!(thousands(12345), "12,345");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(kind_of_name("a/b/logo.PNG"), Some(ImageKind::Png));
        assert_eq!(kind_of_name("photo.jpeg"), Some(ImageKind::Jpeg));
        assert_eq!(kind_of_name("noext"), None);
        assert_eq!(kind_of_name("dir.d/file"), None);
        assert_eq!(kind_of_name("font.ttf"), None);
    }

    #[test]
    fn an_empty_view_has_nothing_to_show() {
        let mut image = ImageView::default();
        assert_eq!(image.status(), ImageStatus::Empty);
        assert!(format_text(&image).is_none());
        assert!(dimensions_text(&image).is_none());
        assert!(change_text(&image).is_none());
        assert!(side_text(&image, false).is_none());
        assert!(!image.layers_pending());
        image.retry();
        assert!(image.take_request().is_none(), "nothing to retry");
    }

    #[test]
    fn mode_labels_and_cycle() {
        let labels: Vec<&str> = ImageMode::ALL.iter().map(|mode| mode.label()).collect();
        assert_eq!(labels, ["Side by side", "Swipe", "Overlay", "Difference"]);
    }
}
