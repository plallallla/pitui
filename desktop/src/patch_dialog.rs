//! The patch offered for import, drawn over everything: where it came from,
//! the paths it touches and how many lines, the commits it carries, and
//! whether Git said it applies — then the answers: apply it to the working
//! tree, turn it into commits (a mailbox only), or cancel. Nothing here
//! decides anything: the model in [`crate::patches`] holds the patch and what
//! Git said, and the buttons report to the workspace. Esc cancels.

use gpui::{
    App, ClickEvent, Context, Div, Hsla, MouseDownEvent, Stateful, Window, div, prelude::*, px, rgb,
};
use pitui_git::desktop::patch_io::{ImportMode, PatchPath, PatchPreview, PatchStatus};

use crate::patches::PatchImport;
use crate::theme;
use crate::workspace::Workspace;

/// Width of the panel.
const PANEL_WIDTH: f32 = 480.0;
/// Height the list of paths is cut at, scrolled beyond.
const LIST_HEIGHT: f32 = 200.0;
/// Paths drawn at most; the rest are counted.
const MAX_PATH_ROWS: usize = 200;

/// The dialog over the window while a patch is offered; empty when none is.
pub(crate) fn render_patch_dialog(view: &Workspace, cx: &Context<Workspace>) -> Option<Div> {
    let import = view.session(cx)?.patch_import().cloned()?;
    Some(render(&import, cx))
}

/// The backdrop and the panel. A press outside the panel cancels, and the
/// backdrop keeps everything beneath it from taking the pointer.
fn render(import: &PatchImport, cx: &Context<Workspace>) -> Div {
    div()
        .key_context("PatchDialog")
        .absolute()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x1d1d1f).alpha(0.35))
        .occlude()
        .child(panel(import, cx))
}

/// What the patch would do, and the answers.
fn panel(import: &PatchImport, cx: &Context<Workspace>) -> Div {
    let answer = import
        .preview
        .as_ref()
        .and_then(|result| result.as_ref().ok());
    let mailbox = answer.is_some_and(|preview| !preview.subjects.is_empty());
    let can_apply = import.ready(ImportMode::Apply);
    let can_commit = mailbox && import.ready(ImportMode::Commit);
    let paths: Vec<_> = answer
        .map(|preview| {
            preview
                .paths
                .iter()
                .take(MAX_PATH_ROWS)
                .enumerate()
                .map(|(index, path)| path_row(("patch-path", index), path))
                .collect()
        })
        .unwrap_or_default();
    let commits: Vec<_> = answer
        .map(|preview| {
            preview
                .subjects
                .iter()
                .enumerate()
                .map(|(index, subject)| {
                    commit_row(("patch-commit", index), index + 1, subject.clone())
                })
                .collect()
        })
        .unwrap_or_default();
    let commit_count = commits.len();
    div()
        .flex_none()
        .w(px(PANEL_WIDTH))
        .max_h(px(640.0))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(8.0))
        .shadow_lg()
        .on_mouse_down_out(
            cx.listener(|view, _: &MouseDownEvent, _, cx| view.close_patch_import(cx)),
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
                .child("Apply patch?"),
        )
        .child(divider())
        .child(source(import, answer))
        .child(divider())
        .child(
            div()
                .id("patch-paths")
                .flex_1()
                .min_h(px(0.0))
                .max_h(px(LIST_HEIGHT))
                .overflow_y_scroll()
                .px(px(16.0))
                .py(px(8.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(paths),
        )
        .when(!commits.is_empty(), |this| this.child(divider()))
        .child(
            div()
                .flex_none()
                .px(px(16.0))
                .py(px(8.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(commits),
        )
        .child(divider())
        .child(status(import))
        .child(answers(can_apply, can_commit, commit_count, cx))
}

/// The strip under the title: where the patch came from and what it holds —
/// lines added and removed, binary content, files, commits.
fn source(import: &PatchImport, answer: Option<&PatchPreview>) -> Div {
    let mut row = div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .text_color(theme::text_muted())
                .child(format!("From {}", import.source)),
        );
    if let Some(preview) = answer {
        row = row
            .child(
                theme::hint(format!("+{}", preview.additions))
                    .flex_none()
                    .text_color(theme::success()),
            )
            .child(
                theme::hint(format!("\u{2212}{}", preview.deletions))
                    .flex_none()
                    .text_color(theme::danger()),
            )
            .children(preview.binary.then(|| {
                theme::hint("binary")
                    .flex_none()
                    .text_color(theme::warning())
            }));
    }
    row
}

/// One path the patch touches, with what happens to it on the right.
fn path_row(id: (&'static str, usize), path: &PatchPath) -> Stateful<Div> {
    let (letter, tone) = match path.status {
        PatchStatus::Added => ("added", theme::success()),
        PatchStatus::Deleted => ("deleted", theme::danger()),
        PatchStatus::Renamed => ("renamed", theme::accent()),
        PatchStatus::Copied => ("copied", theme::accent()),
        PatchStatus::Modified => ("modified", theme::warning()),
    };
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_baseline()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .font_family(MONO.to_string())
                .text_color(theme::text())
                .child(path.path.as_str().to_string()),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(11.0))
                .line_height(px(16.0))
                .text_color(tone)
                .child(letter),
        )
}

/// One commit the mailbox would create: its number and subject.
fn commit_row(id: (&'static str, usize), number: usize, subject: String) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_baseline()
        .gap(px(8.0))
        .child(
            div()
                .flex_none()
                .text_size(px(11.0))
                .line_height(px(16.0))
                .text_color(theme::text_faint())
                .child(format!("{number}.")),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(theme::text())
                .child(subject),
        )
}

/// What Git said: still being asked, what it refused, or that the patch
/// applies — and, for a mailbox, that it commits.
fn status(import: &PatchImport) -> Div {
    let (text, tone) = match import.preview.as_ref() {
        None => ("Asking Git\u{2026}".to_string(), theme::text_muted()),
        Some(Err(error)) => (error.clone(), theme::danger()),
        Some(Ok(preview)) => match &preview.applies {
            Err(error) => (error.clone(), theme::danger()),
            Ok(()) => match (&preview.commits_cleanly, preview.subjects.is_empty()) {
                (Ok(()), _) => (
                    "Applies cleanly to the working tree, and commits as a mailbox.".to_string(),
                    theme::success(),
                ),
                (Err(_), true) => (
                    "Applies cleanly to the working tree.".to_string(),
                    theme::success(),
                ),
                (Err(error), false) => (
                    format!("Applies to the working tree, but does not commit cleanly: {error}"),
                    theme::warning(),
                ),
            },
        },
    };
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(8.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(tone)
        .child(text)
}

/// The answers, right-aligned: cancel first, then apply, then the commits a
/// mailbox would create — each enabled only once Git said it goes through.
fn answers(can_apply: bool, can_commit: bool, commits: usize, cx: &Context<Workspace>) -> Div {
    let commit_label = if commits == 1 {
        "Create 1 commit".to_string()
    } else {
        format!("Create {commits} commits")
    };
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(theme::hint("esc cancels"))
        .child(div().flex_1())
        .child(theme::button(
            "patch-cancel",
            "Cancel",
            false,
            cx.listener(|view, _, _, cx| view.close_patch_import(cx)),
        ))
        .child(action_button(
            "patch-apply",
            "Apply".to_string(),
            can_apply,
            (theme::accent(), rgb(0x2a5fc2)),
            cx.listener(|view, _, _, cx| view.import_patch(ImportMode::Apply, cx)),
        ))
        .children((commits > 0).then(|| {
            action_button(
                "patch-commit",
                commit_label,
                can_commit,
                (theme::accent(), rgb(0x2a5fc2)),
                cx.listener(|view, _, _, cx| view.import_patch(ImportMode::Commit, cx)),
            )
        }))
}

/// A filled button, or a muted one that does nothing while `enabled` is
/// `false` — the answer Git has not agreed to is not given.
fn action_button(
    id: &'static str,
    label: String,
    enabled: bool,
    (fill, hover): (Hsla, gpui::Rgba),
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
        .font_weight(gpui::FontWeight::MEDIUM)
        .map(|button| {
            if enabled {
                button
                    .bg(fill)
                    .text_color(rgb(0xffffff))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
            } else {
                button.bg(theme::chip()).text_color(theme::text_faint())
            }
        })
        .on_click(on_click)
        .child(label)
}

fn divider() -> Div {
    div().flex_none().w_full().h(px(1.0)).bg(theme::border())
}

/// The font of a path.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};
