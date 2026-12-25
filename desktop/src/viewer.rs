//! The diff viewer the Changes page of the details pane and the Local Changes
//! pane share: the file column beside the patch of the selected file, the
//! find bar over the patch while a find is open, and the Patch menu over the
//! column while it is open.

use std::{ops::Range, rc::Rc};

use gpui::{App, Context, Div, Size, Window, canvas, div, prelude::*, px};

use crate::diff_state::DiffRow;
use crate::diff_view::{self, DiffAction, RowSource};
use crate::file_column::render_file_column;
use crate::image_view::Images;
use crate::patch_menu;
use crate::state::Session;
use crate::text_input;
use crate::theme;
use crate::workspace::Workspace;

pub(crate) fn render_viewer(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .h_full()
        .flex()
        .flex_row()
        .child(render_file_column(view, session, window, cx))
        .child(patch_column(view, session, window, cx))
}

fn patch_column(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let diff = session.diff().clone();
    let scrolls = view.diff_scrolls(cx);
    let diff_focus = view.diff_focus();
    let bounds_cell = view.diff_bounds_cell();
    let find_open = session.find_open();
    let patch_menu_open = session.patch_menu_open();
    let input = session.find_input().clone();
    let find_focus = view.find_focus();
    let rows = view.rows_source();
    let lines = view.lines_source();
    let images = Images {
        image: session.image(),
        gpu: view.image_cache(),
        // The pictures get the column under the header, as it was last
        // painted.
        area: view.diff_bounds().map(|bounds| Size {
            width: bounds.size.width,
            height: bounds.size.height - px(diff_view::HEADER_HEIGHT),
        }),
        swipe_bounds: view.image_bounds_cell(),
    };
    let on_action = |view: &mut Workspace,
                     action: DiffAction,
                     _: &mut Window,
                     cx: &mut Context<Workspace>| view.diff_action(action, cx);
    div()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .h_full()
        .relative()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .track_focus(&diff_focus)
        // Fills the column without taking space, so its bounds are the
        // column's: the wrap budget is measured against them.
        .child(
            canvas(
                move |bounds, _window, _cx| bounds_cell.set(Some(bounds)),
                |_, _, _window, _cx| {},
            )
            .absolute()
            .size_full(),
        )
        .child(diff_view::render_diff(
            &diff,
            &scrolls,
            window,
            Some(images),
            lines,
            rows,
            on_action,
            cx,
        ))
        .when(find_open, |this| {
            let field = text_input::render_input(
                &input,
                "Find in patch",
                &find_focus,
                window,
                cx,
                |view: &mut Workspace,
                 keystroke: &gpui::Keystroke,
                 window: &mut Window,
                 cx: &mut Context<Workspace>| view.find_key(keystroke, window, cx),
            );
            this.child(diff_view::render_find_bar(&diff, field, on_action, cx))
        })
        // The menu goes last, so it drops over the patch under the strip
        // instead of pushing it down.
        .when(patch_menu_open, |this| {
            this.child(
                patch_menu::render_patch_menu(session, cx)
                    .absolute()
                    .top(px(diff_view::HEADER_HEIGHT))
                    .right(px(0.0)),
            )
        })
}

impl Workspace {
    /// The rows the patch draws, read from the state when a range is asked
    /// for rather than cloned per frame.
    pub(crate) fn rows_source(&self) -> RowSource<Workspace> {
        Rc::new(|view: &Workspace, range: Range<usize>, cx: &App| {
            view.session(cx)
                .and_then(|session| session.diff().rows().get(range).map(<[DiffRow]>::to_vec))
                .unwrap_or_default()
        })
    }
}
