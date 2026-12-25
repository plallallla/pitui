//! The Patch menu over the viewer: what Git can export from what is on screen
//! — the file's patch, the lines chosen in it, the working tree, a commit or
//! the commits of a comparison — each to the clipboard or into a file. The
//! menu only names the request; the patch is Git's to write, never the
//! viewer's text.
//!
//! An overlay like the Ignore menu: it draws over the top right of the patch
//! column and closes on a press anywhere outside itself, save for its own
//! button, which toggles it.

use gpui::{AnyElement, Context, Div, MouseDownEvent, Stateful, canvas, div, prelude::*, px};

use crate::details;
use crate::patches::Destination;
use crate::state::{PatchItem, Session};
use crate::theme;
use crate::workspace::Workspace;

/// Width of the menu that drops over the top right of the patch column.
const MENU_WIDTH: f32 = 320.0;

pub(crate) fn render_patch_menu(session: &Session, cx: &Context<Workspace>) -> Stateful<Div> {
    let items = session.patch_menu_items();
    let rows: Vec<AnyElement> = if items.is_empty() {
        vec![
            theme::hint("Nothing on screen to export.")
                .px_2()
                .py_1()
                .into_any_element(),
        ]
    } else {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| row(index, item, cx))
            .collect()
    };
    div()
        .id("patch-menu")
        .w(px(MENU_WIDTH))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(6.0))
        .shadow_md()
        .p_1()
        .gap_0p5()
        .child(theme::caption("EXPORT PATCH").px_2().pt_1().pb_0p5())
        .children(rows)
        .on_mouse_down_out(cx.listener(|view, event: &MouseDownEvent, _, cx| {
            // The button the menu opened from toggles it; it sits outside
            // these bounds, so its press is left alone.
            let inside = view
                .patch_button_bounds()
                .is_some_and(|bounds| bounds.contains(&event.position));
            if !inside {
                view.close_patch_menu(cx);
            }
        }))
}

/// One row of the menu: what is exported and where it goes — the two targets
/// as buttons on the right — with the file, the ends, the lines or the
/// commits muted under the label.
fn row(index: usize, item: &PatchItem, cx: &Context<Workspace>) -> AnyElement {
    div()
        .flex_none()
        .px_2()
        .py_1()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(theme::text())
                        .child(item.label.clone()),
                )
                .child(details::small_button(
                    ("patch-copy", index),
                    "Copy",
                    cx.listener(move |view, _, _, cx| {
                        view.choose_patch(index, Destination::Clipboard, cx)
                    }),
                ))
                .child(details::small_button(
                    ("patch-save", index),
                    "Save\u{2026}",
                    cx.listener(move |view, _, _, cx| {
                        view.choose_patch(index, Destination::File, cx)
                    }),
                )),
        )
        .child(
            div()
                .truncate()
                .text_size(px(10.5))
                .line_height(px(14.0))
                .text_color(theme::text_faint())
                .child(item.detail.clone()),
        )
        .into_any_element()
}

/// `Patch ▾` while the menu is closed and `Patch ▴` while it is open, in the
/// header of the pane that shows the viewer. A canvas fills the room around
/// it, so the menu can tell a press on its own button — which toggles it —
/// from one anywhere else, which closes it.
pub(crate) fn patch_button(view: &Workspace, open: bool, cx: &Context<Workspace>) -> Div {
    let bounds = view.patch_button_bounds_cell();
    div()
        .flex_none()
        .relative()
        .flex()
        .child(
            canvas(
                move |painted, _window, _cx| bounds.set(Some(painted)),
                |_, _, _window, _cx| {},
            )
            .absolute()
            .size_full(),
        )
        .child(details::small_button(
            "patch-toggle",
            if open {
                "Patch \u{25b4}"
            } else {
                "Patch \u{25be}"
            },
            cx.listener(|view, _, _, cx| view.toggle_patch_menu(cx)),
        ))
}
