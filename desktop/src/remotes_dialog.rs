//! The remotes dialog over the workspace: the remotes of the active tab as
//! Git lists them, and the forms that add, edit, rename or remove one. The
//! answers so far live in [`crate::remote_dialogs::RemotesDraft`]; the buttons
//! and the fields report to the workspace, which runs Git. Esc closes; Enter
//! submits the form; Cancel on a form goes back to the list. Removing a remote
//! edits this repository's configuration only — the note under the list says
//! so — and nothing on the host changes.

use gpui::{Context, Div, MouseDownEvent, Stateful, Window, div, prelude::*, px, rgb};

use crate::ref_dialog::action_button;
use crate::remote_dialogs::{RemoteRow, RemoteStep, RemotesDraft};
use crate::text_input;
use crate::theme;
use crate::workspace::Workspace;

/// Width of the panel.
const PANEL_WIDTH: f32 = 480.0;
/// Height the list is cut at, scrolled beyond.
const LIST_HEIGHT: f32 = 220.0;

/// One field of the dialog: the remote's name or its URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemotesField {
    Name,
    Url,
}

/// The placeholder of the URL field: both forms Git takes.
const URL_PLACEHOLDER: &str =
    "https://github.com/user/repository.git or git@github.com:user/repository.git";

/// The font of a name or an address.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

/// The dialog over the window while the remotes of the active tab are shown;
/// `None` when it is closed.
pub(crate) fn render_remotes_dialog(
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Option<Div> {
    let draft = view.remotes()?;
    Some(render(draft, view, window, cx))
}

/// The backdrop and the panel. A press outside the panel closes, and the
/// backdrop keeps everything beneath it from taking the pointer.
fn render(draft: &RemotesDraft, view: &Workspace, window: &Window, cx: &Context<Workspace>) -> Div {
    div()
        .key_context("RemotesDialog")
        .absolute()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x1d1d1f).alpha(0.35))
        .occlude()
        .child(panel(draft, view, window, cx))
}

/// The title, the body and the answers.
fn panel(
    draft: &RemotesDraft,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let title = if draft.busy {
        format!("{} \u{2026}", draft.title())
    } else {
        draft.title()
    };
    div()
        .id("remotes-dialog")
        .flex_none()
        .w(px(PANEL_WIDTH))
        .max_h(px(560.0))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(8.0))
        .shadow_lg()
        .on_mouse_down_out(
            cx.listener(|view: &mut Workspace, _: &MouseDownEvent, window, cx| {
                view.close_remotes(window, cx)
            }),
        )
        .child(
            div()
                .flex_none()
                .px(px(16.0))
                .pt(px(14.0))
                .pb(px(10.0))
                .text_size(px(13.0))
                .line_height(px(18.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(title),
        )
        .child(divider())
        .child(body(draft, view, window, cx))
        .child(divider())
        .children(draft.error.as_deref().map(error_line))
        .children(
            draft
                .test
                .as_ref()
                .and_then(|test| test.as_ref().ok())
                .map(|summary| verdict_line(summary.to_string())),
        )
        .child(answers(draft, cx))
}

fn divider() -> Div {
    div().flex_none().w_full().h(px(1.0)).bg(theme::border())
}

fn error_line(error: &str) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(theme::danger())
        .child(error.to_string())
}

/// What a connection test said when the remote answered; a refusal is the
/// error line instead.
fn verdict_line(summary: String) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(theme::success())
        .child(summary)
}

fn note(text: impl Into<String>) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(2.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(theme::text_muted())
        .child(text.into())
}

/// The list, or the form of the step the dialog is on.
fn body(draft: &RemotesDraft, view: &Workspace, window: &Window, cx: &Context<Workspace>) -> Div {
    let body = div().flex_none().py(px(8.0)).flex().flex_col().gap(px(4.0));
    match &draft.step {
        RemoteStep::List => body.children(list_body(draft, cx)),
        RemoteStep::Add => body
            .child(note(
                "A remote is a name and an address; fetch and pull use it.",
            ))
            .child(field(
                view,
                window,
                cx,
                RemotesField::Name,
                "Name, e.g. origin",
            ))
            .child(field(view, window, cx, RemotesField::Url, URL_PLACEHOLDER))
            .child(url_tools(draft, cx)),
        RemoteStep::Edit { original } => body
            .child(note(format!("Fetch and pull {original} from:")))
            .child(field(view, window, cx, RemotesField::Url, URL_PLACEHOLDER))
            .child(url_tools(draft, cx)),
        RemoteStep::Rename { original } => body
            .child(note(format!("{original} \u{2192}")))
            .child(field(
                view,
                window,
                cx,
                RemotesField::Name,
                "New name, e.g. upstream",
            ))
            .child(note(
                "The tracking refs are renamed with it; push and pull follow.",
            )),
    }
}

/// The rows as Git lists them, the buttons under them, and the note about
/// removing — `None` for a repository without a remote, whose list is never
/// shown: the Add form opens in its place.
fn list_body(draft: &RemotesDraft, cx: &Context<Workspace>) -> Option<Div> {
    if !draft.has_remotes() {
        return None;
    }
    let rows: Vec<_> = draft
        .rows()
        .iter()
        .enumerate()
        .map(|(index, row)| remote_row(row, index, draft.selected == Some(index), cx))
        .collect();
    let enabled = draft.can_edit();
    Some(
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .child(
                div()
                    .id("remotes-rows")
                    .flex_none()
                    .max_h(px(LIST_HEIGHT))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .children(rows),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(16.0))
                    .pt(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(tool_button(
                        "remotes-add",
                        "Add",
                        !draft.busy,
                        cx.listener(|view: &mut Workspace, _, _, cx| view.add_remote(cx)),
                    ))
                    .child(tool_button(
                        "remotes-edit",
                        "Edit",
                        enabled,
                        cx.listener(|view: &mut Workspace, _, _, cx| view.edit_remote(cx)),
                    ))
                    .child(tool_button(
                        "remotes-rename",
                        "Rename",
                        enabled,
                        cx.listener(|view: &mut Workspace, _, _, cx| view.rename_remote(cx)),
                    ))
                    .child(action_button(
                        "remotes-remove",
                        "Remove".to_string(),
                        enabled,
                        true,
                        cx.listener(|view: &mut Workspace, _, _, cx| view.remove_remote(cx)),
                    )),
            )
            .child(note(RemotesDraft::REMOVE_NOTE)),
    )
}

/// One remote: its name and what is fetched from, and what is pushed to when
/// that differs. A click selects it; a double click opens it for editing.
fn remote_row(
    row: &RemoteRow,
    index: usize,
    selected: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let mut line = div()
        .id(("remote-row", index))
        .px(px(16.0))
        .py(px(4.0))
        .flex()
        .flex_col()
        .gap(px(1.0))
        .cursor_pointer()
        .when(selected, |row| row.bg(theme::selection()))
        .hover(|style| style.bg(theme::hover()))
        .on_click(cx.listener(
            move |view: &mut Workspace, event: &gpui::ClickEvent, _, cx| {
                view.select_remote(index, event.click_count() == 2, cx)
            },
        ))
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .font_family(MONO.to_string())
                        .text_color(theme::text())
                        .child(row.name.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .font_family(MONO.to_string())
                        .text_color(theme::text_muted())
                        .child(row.fetch_url.clone()),
                ),
        );
    if let Some(push_url) = &row.push_url {
        line = line.child(
            div()
                .flex_none()
                .truncate()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .font_family(MONO.to_string())
                .text_color(theme::text_faint())
                .child(format!("push \u{2192} {push_url}")),
        );
    }
    line
}

/// Test connection, and the switch between HTTPS and SSH where both exist.
fn url_tools(draft: &RemotesDraft, cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(tool_button(
            "remotes-test",
            if draft.testing {
                "Testing\u{2026}"
            } else {
                "Test connection"
            },
            draft.can_test(),
            cx.listener(|view: &mut Workspace, _, _, cx| view.test_remotes_url(cx)),
        ))
        .child(tool_button(
            "remotes-toggle-url",
            "Switch HTTPS / SSH",
            !draft.url.trim().is_empty(),
            cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_remotes_url(cx)),
        ))
        .children(draft.testing.then(|| theme::hint("Asking Git\u{2026}")))
}

/// A text field of the dialog, with the focus of its own.
fn field(
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
    which: RemotesField,
    placeholder: &str,
) -> Div {
    let focus = view.remotes_focus(which);
    // A column of one: the input is laid out the same as directly in the
    // body, and the owned `Div` lets the borrowed focus go after rendering.
    div().flex().flex_col().child(text_input::render_input(
        view.remotes_input(which),
        placeholder,
        &focus,
        window,
        cx,
        move |view: &mut Workspace, keystroke: &gpui::Keystroke, window, cx| {
            view.remotes_field_key(which, keystroke, window, cx)
        },
    ))
}

/// The answers, right-aligned: on a form, back to the list and what the form
/// does — enabled once it says something to save, muted while Git runs it; on
/// the list, close.
fn answers(draft: &RemotesDraft, cx: &Context<Workspace>) -> Div {
    let mut row = div()
        .flex_none()
        .px(px(16.0))
        .py(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(theme::hint("esc closes"));
    match &draft.step {
        RemoteStep::List => {
            row = row.child(theme::button(
                "remotes-close",
                "Close",
                false,
                cx.listener(|view: &mut Workspace, _, window, cx| view.close_remotes(window, cx)),
            ));
        }
        step => {
            let (confirm, filled) = match step {
                RemoteStep::Rename { original } => ("Rename", draft.name.trim() != original),
                _ => (
                    "Save",
                    !draft.name.trim().is_empty() && !draft.url.trim().is_empty(),
                ),
            };
            row = row
                .child(theme::button(
                    "remotes-cancel",
                    "Cancel",
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.remotes_back_to_list(cx)),
                ))
                .child(action_button(
                    "remotes-confirm",
                    if draft.busy {
                        "Working\u{2026}".to_string()
                    } else {
                        confirm.to_string()
                    },
                    filled && !draft.busy,
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.submit_remotes(cx)),
                ));
        }
    }
    row
}

/// An outlined button, or a muted one that does nothing while `enabled` is
/// `false` — there is no row for it to act on, or nothing to ask Git.
fn tool_button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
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
        .font_weight(gpui::FontWeight::MEDIUM)
        .map(|button| {
            if enabled {
                button
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .text_color(theme::text())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
            } else {
                button.bg(theme::chip()).text_color(theme::text_faint())
            }
        })
        .on_click(on_click)
        .child(label)
}
