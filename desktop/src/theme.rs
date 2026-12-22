//! Cold gray and white light palette with blue selection, plus the shared
//! metrics that keep panes aligned.

use gpui::{
    App, ClickEvent, Div, FontWeight, Hsla, SharedString, Stateful, Window, div, prelude::*, px,
    rgb,
};

pub const TOPBAR_HEIGHT: f32 = 46.0;
pub const SIDEBAR_WIDTH: f32 = 220.0;
pub const ROW_HEIGHT: f32 = 24.0;
pub const DETAILS_HEIGHT: f32 = 216.0;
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

/// One color per history lane, cycled by lane index.
pub fn lane_color(lane: usize) -> Hsla {
    const LANES: [u32; 6] = [0x2f6ce0, 0x8a5cd6, 0x2c8f7a, 0xc08a2e, 0xc45a8a, 0x6d7783];
    rgb(LANES[lane % LANES.len()]).into()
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
