//! Cold gray and white light palette with blue selection, plus the shared
//! metrics that keep panes aligned.

use crate::syntax::Scope;
use gpui::{
    App, ClickEvent, Div, ElementId, FontWeight, Hsla, SharedString, Stateful, Window, div,
    prelude::*, px, rgb,
};
use pitui_core::TrackId;

pub const TAB_STRIP_HEIGHT: f32 = 36.0;
pub const TAB_HEIGHT: f32 = 28.0;
pub const TAB_MAX_WIDTH: f32 = 200.0;
pub const TOPBAR_HEIGHT: f32 = 46.0;
pub const SIDEBAR_WIDTH: f32 = 220.0;
pub const ROW_HEIGHT: f32 = 24.0;
pub const LANE_WIDTH: f32 = 10.0;
pub const MAX_LANES: usize = 6;

pub fn window() -> Hsla {
    rgb(0xf4f5f7).into()
}

pub fn panel() -> Hsla {
    rgb(0xeef0f3).into()
}

pub fn topbar() -> Hsla {
    rgb(0xfafbfc).into()
}

pub fn surface() -> Hsla {
    rgb(0xffffff).into()
}

pub fn border() -> Hsla {
    rgb(0xdcdfe4).into()
}

pub fn hover() -> Hsla {
    rgb(0xe7eaee).into()
}

pub fn selection() -> Hsla {
    rgb(0xdde8fa).into()
}

/// Soft amber of a row marked for the next write action: warm, so a mark never
/// reads as the blue selection, and pale enough for the dark text to stay.
pub fn mark() -> Hsla {
    rgb(0xfbe7c6).into()
}

pub fn text() -> Hsla {
    rgb(0x22262b).into()
}

pub fn text_muted() -> Hsla {
    rgb(0x68707b).into()
}

pub fn text_faint() -> Hsla {
    rgb(0x98a0aa).into()
}

pub fn accent() -> Hsla {
    rgb(0x2f6ce0).into()
}

pub fn accent_soft() -> Hsla {
    rgb(0xe8eefb).into()
}

pub fn chip() -> Hsla {
    rgb(0xe6e9ed).into()
}

pub fn danger() -> Hsla {
    rgb(0xb23a2b).into()
}

pub fn danger_soft() -> Hsla {
    rgb(0xfbeeec).into()
}

pub fn warning() -> Hsla {
    rgb(0x9a6712).into()
}

pub fn success() -> Hsla {
    rgb(0x2c7a4b).into()
}

pub fn notice_soft() -> Hsla {
    rgb(0xeaf1fb).into()
}

/// Color of one syntax scope of the diff viewer's tokenizer, tuned to read on
/// the surface the rows draw on: a muted grey-green for comments, violet
/// keywords, green strings, amber numbers, yellow types, blue functions and
/// coral constants; punctuation keeps the text color.
pub fn syntax(scope: Scope) -> Hsla {
    match scope {
        Scope::Comment => rgb(0x5e7166).into(),
        Scope::Keyword => rgb(0x8250df).into(),
        Scope::String => rgb(0x2e7d4f).into(),
        Scope::Number => rgb(0xa8621a).into(),
        Scope::Type => rgb(0x8a7d20).into(),
        Scope::Function => rgb(0x2f6ac0).into(),
        Scope::Constant => rgb(0xbf4d34).into(),
        Scope::Punctuation => text(),
    }
}

/// One color per graph track, cycled by track id so a line keeps its color
/// across rows and column shifts.
pub fn track_color(track: TrackId) -> Hsla {
    const TRACKS: [u32; 6] = [0x2f6ce0, 0x8a5cd6, 0x2c8f7a, 0xc08a2e, 0xc45a8a, 0x6d7783];
    rgb(TRACKS[(track.as_u32() % TRACKS.len() as u32) as usize]).into()
}

/// Uppercase 10px label used for column heads and section titles.
pub fn caption(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(10.0))
        .line_height(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(text_faint())
        .child(text.into())
}

/// Small secondary text for counts and hints.
pub fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(text_muted())
        .child(text.into())
}

/// Rounded label for refs, statuses and ids.
pub fn badge(text: impl Into<SharedString>, color: Hsla, background: Hsla) -> Div {
    div()
        .px_1()
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(background)
        .text_color(color)
        .text_size(px(10.0))
        .line_height(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .child(text.into())
}

/// Small square button of the tab strip: `+` and each tab's close box.
pub fn tab_button(
    id: impl Into<ElementId>,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(18.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .cursor_pointer()
        .text_size(px(12.0))
        .line_height(px(12.0))
        .text_color(text_muted())
        .hover(|style| style.bg(hover()))
        .on_click(on_click)
        .child(label)
}

/// Flat 26px button. `primary` picks the blue fill used for the main action of
/// a toolbar; every other button is outlined.
pub fn button(
    id: &'static str,
    label: impl Into<SharedString>,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.0))
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .text_size(px(11.5))
        .line_height(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .map(|this| {
            if primary {
                this.bg(accent())
                    .text_color(rgb(0xffffff))
                    .hover(|style| style.bg(rgb(0x2a5fc2)))
            } else {
                this.bg(surface())
                    .border_1()
                    .border_color(border())
                    .text_color(text())
                    .hover(|style| style.bg(hover()))
            }
        })
        .on_click(on_click)
        .child(label.into())
}
