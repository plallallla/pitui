//! Details of the selected commit — message, people, parents, refs and files —
//! or the files of a comparison, plus the splitter that sizes the pane.

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, CursorStyle, Div, DragMoveEvent, ElementId,
    Entity, FontWeight, Hsla, Pixels, Stateful, Window, div, prelude::*, px,
};
use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::{ChangeKind, Details, FileChange};

use std::rc::Rc;

use crate::blame_state::BlameSubject;
use crate::history_state::HistorySubject;
use crate::patch_menu;
use crate::state::{self, Copied, DetailsPage, Session};
use crate::theme;
use crate::viewer;
use crate::workspace::Workspace;

/// File rows listed in the pane; the rest are only counted.
const MAX_FILE_ROWS: usize = 200;
/// The splitter's hit area; the line drawn in it is one pixel wide.
const DIVIDER_SIZE: f32 = 6.0;
/// A drag this close to the midpoint snaps to an even split.
const MIDPOINT_SNAP: f64 = 0.02;
const HEADER_HEIGHT: f32 = 32.0;

#[derive(Clone, Copy, PartialEq)]
struct DragSplit;

/// The pane: a header over the commit or the comparison on screen, or over
/// the diff viewer once the Changes tab is picked.
pub(crate) fn render_details(
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> AnyElement {
    let body = match view.session(cx) {
        Some(session) if session.compare_ends().is_some() => {
            comparison_body(view, session, window, cx).into_any_element()
        }
        Some(session) => commit_body(view, session, window, cx).into_any_element(),
        None => {
            hint_body("Select a commit to read its message and changed files.").into_any_element()
        }
    };
    div()
        .track_focus(&view.details_focus())
        .size_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .child(body)
        .into_any_element()
}

/// The splitter between the list and the details. `horizontal` is a divider
/// that is dragged up and down (details below the list); otherwise it is
/// dragged sideways. A double-click restores the default split.
pub(crate) fn render_divider(
    view: &Workspace,
    horizontal: bool,
    cx: &Context<Workspace>,
) -> AnyElement {
    let split_bounds = view.split_bounds_cell();
    div()
        .id("details-divider")
        .flex_none()
        .bg(theme::border())
        .map(|this| {
            if horizontal {
                this.h(px(DIVIDER_SIZE))
                    .w_full()
                    .cursor(CursorStyle::ResizeUpDown)
            } else {
                this.w(px(DIVIDER_SIZE))
                    .h_full()
                    .cursor(CursorStyle::ResizeLeftRight)
            }
        })
        .on_drag(DragSplit, |_, _, _, cx| cx.new(|_| gpui::Empty))
        .on_drag_move(
            cx.listener(move |view, event: &DragMoveEvent<DragSplit>, _window, cx| {
                let Some(bounds) = split_bounds.get() else {
                    return;
                };
                let ratio = share(bounds, event.event.position, horizontal);
                let ratio = if (ratio - 0.5).abs() < MIDPOINT_SNAP {
                    0.5
                } else {
                    ratio
                };
                view.set_details_ratio(ratio, cx);
            }),
        )
        .on_click(cx.listener(|view, event: &ClickEvent, _window, cx| {
            if event.click_count() == 2 {
                view.reset_details_ratio(cx);
            }
        }))
        .into_any_element()
}

/// The share of the container above or left of `position`, as the list's
/// fraction of the whole.
fn share(bounds: Bounds<Pixels>, position: gpui::Point<Pixels>, horizontal: bool) -> f64 {
    if horizontal {
        f64::from((position.y - bounds.origin.y) / bounds.size.height)
    } else {
        f64::from((position.x - bounds.origin.x) / bounds.size.width)
    }
}

fn commit_body(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let Some(row) = session.selected_row().cloned() else {
        return column(
            Vec::new(),
            hint_body("Select a commit to read its message and changed files."),
        );
    };
    let header = div()
        .flex_none()
        .h(px(HEADER_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_3()
        .border_b_1()
        .border_color(theme::border())
        .child(page_tabs(session, cx))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme::text_muted())
                .child(row.oid.short().to_string()),
        )
        .children(copied_label(session.copied()))
        .child(div().flex_1().min_w(px(0.0)))
        .child(small_button(
            "copy-oid",
            "Copy SHA",
            cx.listener(|view, _, _, cx| view.copy_oid(cx)),
        ))
        .child(small_button(
            "copy-message",
            "Copy Message",
            cx.listener(|view, _, _, cx| view.copy_message(cx)),
        ))
        .child(small_button(
            "copy-author",
            "Copy Author",
            cx.listener(|view, _, _, cx| view.copy_author(cx)),
        ))
        .child(small_button(
            "open-review",
            "Open in Window",
            cx.listener(|view, _, _, cx| view.open_review(cx)),
        ))
        .child(patch_menu::patch_button(
            view,
            session.patch_menu_open(),
            cx,
        ));
    let content: AnyElement = match (session.details(), session.details_failure()) {
        (Some(details), _) if session.details_page() == DetailsPage::Commit => {
            let own = session
                .selected_index()
                .is_some_and(|index| session.is_own_commit(index));
            let refs = state::ref_labels(&row.decorations);
            let links = session
                .details_target()
                .map(|from| file_links_from(cx, from));
            commit_content(details, &refs, session.details_parent(), own, links, cx)
        }
        (Some(_), _) => viewer::render_viewer(view, session, window, cx).into_any_element(),
        (None, Some(failure)) => failure_body(failure, cx).into_any_element(),
        (None, None) => hint_body("Loading commit…").into_any_element(),
    };
    column(vec![header.into_any_element()], content)
}

/// Everything below the header of one commit.
fn commit_content(
    details: &Details,
    refs: &[String],
    parent: usize,
    own: bool,
    links: Option<FileLinks>,
    cx: &Context<Workspace>,
) -> AnyElement {
    let parents = parents_cell(
        &details.parents,
        parent,
        &cx.entity(),
        Workspace::jump_to,
        Workspace::set_details_parent,
    );
    scroll(vec![
        message_section(&details.message).into_any_element(),
        people_section(details, own).into_any_element(),
        meta_section(&details.oid, refs, parents).into_any_element(),
        files_section_with(&details.files, "commit", Some(restore_from(cx)), links)
            .into_any_element(),
    ])
    .into_any_element()
}

/// The Commit and Changes pages of the pane, as Fork's tabs above the
/// details; the active one is tinted.
fn page_tabs(session: &Session, cx: &Context<Workspace>) -> Div {
    let page = session.details_page();
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .child(page_tab(
            "details-commit",
            "Commit",
            page == DetailsPage::Commit,
            cx.listener(|view, _, _, cx| view.show_details_page(DetailsPage::Commit, cx)),
        ))
        .child(page_tab(
            "details-changes",
            "Changes",
            page == DetailsPage::Changes,
            cx.listener(|view, _, _, cx| view.show_details_page(DetailsPage::Changes, cx)),
        ))
}

fn page_tab(
    id: &'static str,
    label: &'static str,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(22.0))
        .px_2()
        .flex()
        .items_center()
        .rounded(px(4.0))
        .when(active, |this| {
            this.bg(theme::chip())
                .text_color(theme::accent())
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |this| this.hover(|style| style.bg(theme::hover())))
        .text_size(px(11.0))
        .line_height(px(13.0))
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

/// The two ends of a comparison and the files between them.
fn comparison_body(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let (base, target) = session
        .compare_end_oids()
        .map(|(base, target)| (base.short().to_string(), target.short().to_string()))
        .unwrap_or_default();
    let header = div()
        .flex_none()
        .h(px(HEADER_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_3()
        .border_b_1()
        .border_color(theme::border())
        .child(page_tabs(session, cx))
        .child(theme::caption("COMPARING"))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(theme::badge(base, theme::accent(), theme::accent_soft()))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme::text_faint())
                        .child("…"),
                )
                .child(theme::badge(target, theme::accent(), theme::accent_soft())),
        )
        .children(copied_label(session.copied()))
        .child(div().flex_1().min_w(px(0.0)))
        .child(small_button(
            "swap-ends",
            "⇄ Swap",
            cx.listener(|view, _, _, cx| view.swap_ends(cx)),
        ))
        .child(small_button(
            "clear-compare",
            "× Close",
            cx.listener(|view, _, _, cx| view.clear_compare(cx)),
        ))
        .child(patch_menu::patch_button(
            view,
            session.patch_menu_open(),
            cx,
        ));
    let content: AnyElement = match (session.comparison(), session.comparison_failure()) {
        (Some(comparison), _) if session.details_page() == DetailsPage::Commit => {
            let count = comparison.files.len();
            scroll(vec![
                comparison_summary(count).into_any_element(),
                files_section(&comparison.files, "comparison", None).into_any_element(),
            ])
            .into_any_element()
        }
        (Some(_), _) => viewer::render_viewer(view, session, window, cx).into_any_element(),
        (None, Some(failure)) => failure_body(failure, cx).into_any_element(),
        (None, None) if session.comparison_pending() => hint_body("Comparing…").into_any_element(),
        (None, None) => {
            hint_body("The files between the two commits are not loaded yet.").into_any_element()
        }
    };
    column(vec![header.into_any_element()], content)
}

fn comparison_summary(count: usize) -> Div {
    let files = if count == 1 { "file" } else { "files" };
    theme::hint(format!("{count} {files} differ between the two commits."))
}

fn column(header: Vec<AnyElement>, content: impl IntoElement) -> Div {
    div()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .flex()
        .flex_col()
        .children(header)
        .child(content)
}

fn scroll(children: Vec<AnyElement>) -> Stateful<Div> {
    div()
        .id("commit-details")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .px_3()
        .py_2()
        .flex()
        .flex_col()
        .gap_2()
        .children(children)
}

fn hint_body(message: &'static str) -> Stateful<Div> {
    scroll(vec![theme::hint(message).into_any_element()])
}

fn failure_body(failure: &str, cx: &Context<Workspace>) -> Stateful<Div> {
    scroll(vec![
        div()
            .text_size(px(11.0))
            .line_height(px(16.0))
            .text_color(theme::danger())
            .child(failure.to_string())
            .into_any_element(),
        div()
            .flex_none()
            .child(theme::button(
                "retry-details",
                "Try Again",
                false,
                cx.listener(|view, _, _, cx| view.retry_details(cx)),
            ))
            .into_any_element(),
    ])
}

fn copied_label(copied: Option<Copied>) -> Option<Div> {
    copied.map(|what| {
        div()
            .flex_none()
            .text_size(px(10.5))
            .text_color(theme::success())
            .child(format!("Copied {}", what.label()))
    })
}

/// A text button of the header; `theme::button` is taller than the strip.
pub(crate) fn small_button(
    id: impl Into<ElementId>,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(22.0))
        .px_2()
        .flex()
        .items_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(theme::border())
        .bg(theme::surface())
        .hover(|style| style.bg(theme::hover()))
        .text_size(px(10.5))
        .line_height(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text())
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

/// Subject and the lines below it; a recognised leading verb is coloured
/// apart from the rest.
pub(crate) fn message_section(message: &str) -> Div {
    let mut lines = message.lines();
    let subject = lines.next().unwrap_or_default();
    let mut children = vec![
        div()
            .w_full()
            .text_size(px(13.0))
            .line_height(px(18.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(subject_span(subject))
            .into_any_element(),
    ];
    children.extend(lines.map(|line| {
        div()
            .w_full()
            .text_size(px(11.5))
            .line_height(px(16.0))
            .text_color(theme::text_muted())
            .child(if line.is_empty() {
                " ".to_string()
            } else {
                line.to_string()
            })
            .into_any_element()
    }));
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .children(children)
}

fn subject_span(subject: &str) -> AnyElement {
    match state::split_subject(subject) {
        Some((verb, rest)) => div()
            .flex()
            .flex_row()
            .items_baseline()
            .child(div().text_color(theme::accent()).child(verb.to_string()))
            .child(div().text_color(theme::text()).child(format!(" {rest}")))
            .into_any_element(),
        None => div().child(subject.to_string()).into_any_element(),
    }
}

/// Author and committer with avatars; the user's own commits stand out.
pub(crate) fn people_section(details: &Details, own: bool) -> Div {
    let same_person =
        details.author == details.committer && details.author_email == details.committer_email;
    let mut rows = vec![
        person_row(
            &details.author,
            &details.author_email,
            &format!(
                "authored {}",
                state::format_absolute_date(&details.author_date)
            ),
            own,
        )
        .into_any_element(),
    ];
    if !same_person {
        rows.push(
            person_row(
                &details.committer,
                &details.committer_email,
                &format!(
                    "committed {}",
                    state::format_absolute_date(&details.committer_date)
                ),
                false,
            )
            .into_any_element(),
        );
    }
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .py(px(2.0))
        .children(rows)
}

fn person_row(name: &str, email: &str, when: &str, own: bool) -> Div {
    div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(avatar(name))
        .child(
            div()
                .flex()
                .flex_row()
                .items_baseline()
                .gap_1()
                .text_size(px(11.5))
                .child(
                    div()
                        .when(own, |this| {
                            this.font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::accent())
                        })
                        .when(!own, |this| this.text_color(theme::text()))
                        .child(name.to_string()),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::text_faint())
                        .child(format!("<{email}>")),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::text_faint())
                        .child(when.to_string()),
                ),
        )
}

/// A circle with the initials of `name`; no avatar images are fetched.
pub(crate) fn avatar(name: &str) -> Div {
    div()
        .flex_none()
        .size(px(18.0))
        .rounded(px(9.0))
        .bg(theme::chip())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(8.5))
        .line_height(px(9.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(state::initials(name))
}

/// Labelled rows: parents with the diff switch, refs, the commit id. The
/// pane and the review window supply their own parent links.
pub(crate) fn meta_section(oid: &CommitHash, refs: &[String], parents: impl IntoElement) -> Div {
    let mut rows = vec![meta_row("PARENTS", parents).into_any_element()];
    if !refs.is_empty() {
        rows.push(
            meta_row(
                "REFS",
                div().flex().flex_row().flex_wrap().gap_1().children(
                    refs.iter().map(|label| {
                        theme::badge(label.clone(), theme::text_muted(), theme::chip())
                    }),
                ),
            )
            .into_any_element(),
        );
    }
    rows.push(meta_row("COMMIT", oid_cell(oid)).into_any_element());
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .children(rows)
}

fn meta_row(label: &'static str, value: impl IntoElement) -> Div {
    div()
        .w_full()
        .flex()
        .flex_row()
        .items_start()
        .gap_2()
        .child(div().flex_none().w(px(56.0)).child(theme::caption(label)))
        .child(div().flex_1().min_w(px(0.0)).child(value))
}

/// Every parent as a link that jumps to it; the one the file list is diffed
/// against is marked, and a merge offers to switch. `jump` and `switch` run
/// on `view`, whichever view shows the details.
pub(crate) fn parents_cell<V: 'static>(
    parents: &[CommitHash],
    parent: usize,
    view: &Entity<V>,
    jump: fn(&mut V, &CommitHash, &mut Context<V>),
    switch: fn(&mut V, usize, &mut Context<V>),
) -> Stateful<Div> {
    div()
        .id("details-parents")
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .when(parents.is_empty(), |this| {
            this.child(theme::hint("none (root commit)"))
        })
        .children(parents.iter().enumerate().map(|(position, oid)| {
            let target = oid.clone();
            let view = view.downgrade();
            let current = position == parent;
            div()
                .id(("parent", position))
                .px_1()
                .py(px(1.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .text_size(px(11.0))
                .line_height(px(14.0))
                .font_weight(FontWeight::MEDIUM)
                .map(|this| {
                    if current {
                        this.bg(theme::accent_soft()).text_color(theme::accent())
                    } else {
                        this.hover(|style| style.bg(theme::hover()))
                            .text_color(theme::text())
                    }
                })
                .on_click(move |_, _window, cx| {
                    _ = view.update(cx, |view, cx| jump(view, &target, cx));
                })
                .child(oid.short().to_string())
        }))
        .when(parents.len() > 1, |this| {
            let other = if parent == 0 { 1 } else { 0 };
            let label = if other == 0 {
                "Diff vs 1st parent"
            } else {
                "Diff vs 2nd parent"
            };
            let view = view.downgrade();
            this.child(div().flex_none().w(px(4.0))).child(small_button(
                "switch-parent",
                label,
                move |_, _window, cx| {
                    _ = view.update(cx, |view, cx| switch(view, other, cx));
                },
            ))
        })
}

fn oid_cell(oid: &CommitHash) -> Div {
    div()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(theme::text_muted())
        .child(oid.0.clone())
}

/// What a file row's Restore button reports the path to: the workspace, which
/// asks before the path takes the content of the commit whose files are
/// listed.
pub(crate) type Restore = Rc<dyn Fn(&GitPath, &mut Window, &mut App) + 'static>;

/// What a row's History and Blame buttons ask of the workspace, the way
/// [`Restore`] asks it: open the page for the path, at the commit whose files
/// are listed.
type Navigate = Rc<dyn Fn(&GitPath, &mut Window, &mut App) + 'static>;

/// The History and Blame buttons of one commit's file rows, as the calls they
/// make on the workspace; cloned for every row.
#[derive(Clone)]
struct FileLinks {
    history: Navigate,
    blame: Navigate,
}

/// The links of one commit on screen, whose details the session loaded: the
/// file's history starts at `from` instead of HEAD, and the version blamed is
/// the one the commit holds.
fn file_links_from(cx: &Context<Workspace>, from: CommitHash) -> FileLinks {
    let blame_from = from.clone();
    let history = cx.listener(move |view, path: &GitPath, _, cx| {
        view.open_file_history(
            HistorySubject::File {
                path: path.clone(),
                from: Some(from.clone()),
            },
            cx,
        )
    });
    let blame = cx.listener(move |view, path: &GitPath, _, cx| {
        view.open_blame(
            BlameSubject {
                path: path.clone(),
                at: Some(blame_from.clone()),
            },
            cx,
        )
    });
    FileLinks {
        history: Rc::new(history),
        blame: Rc::new(blame),
    }
}

/// The Restore report of the main window, where the commit on screen is the
/// one the session loaded.
pub(crate) fn restore_from(cx: &Context<Workspace>) -> Restore {
    Rc::new(cx.listener(|view: &mut Workspace, path: &GitPath, _, cx| {
        view.restore_from_details(path.clone(), cx)
    }))
}

/// The file list of a commit or a comparison, with status letters. Where
/// `restore` is given — a commit's list in the main window — every row offers,
/// while hovered, to restore the file from that commit; a comparison has no
/// content to restore from, and a window without the session has no way to
/// ask.
pub(crate) fn files_section(
    files: &[FileChange],
    id: &'static str,
    restore: Option<Restore>,
) -> Div {
    files_section_with(files, id, restore, None)
}

/// [`files_section`] with the History and Blame buttons of the rows as well,
/// which the commit details of the main window add; the other callers keep
/// the Restore button alone.
fn files_section_with(
    files: &[FileChange],
    id: &'static str,
    restore: Option<Restore>,
    links: Option<FileLinks>,
) -> Div {
    let mut children: Vec<AnyElement> = vec![
        div()
            .flex_none()
            .w_full()
            .pt(px(2.0))
            .border_t_1()
            .border_color(theme::border())
            .child(theme::caption(format!("FILES ({})", files.len())))
            .into_any_element(),
    ];
    if files.is_empty() {
        children.push(theme::hint("No file changes recorded.").into_any_element());
    }
    children.extend(
        files
            .iter()
            .take(MAX_FILE_ROWS)
            .enumerate()
            .map(|(position, change)| {
                file_row(id, position, change, restore.clone(), links.clone())
            }),
    );
    if files.len() > MAX_FILE_ROWS {
        children.push(
            theme::hint(format!(
                "Showing the first {MAX_FILE_ROWS} of {} files; {} more not listed.",
                files.len(),
                files.len() - MAX_FILE_ROWS
            ))
            .into_any_element(),
        );
    }
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(children)
}

/// One file: its status letter, then the path; a rename or copy shows the
/// old path before an arrow. Where `restore` is given the row carries the
/// Restore button that shows while the row is hovered, and where `links` are
/// given it carries History and Blame the same way.
fn file_row(
    id: &'static str,
    position: usize,
    change: &FileChange,
    restore: Option<Restore>,
    links: Option<FileLinks>,
) -> AnyElement {
    let path = match &change.old_path {
        Some(old) => format!("{} → {}", old.as_str(), change.path.as_str()),
        None => change.path.as_str().to_string(),
    };
    div()
        .id((id, position))
        .when(restore.is_some() || links.is_some(), |row| {
            row.group(file_row_group(id, position))
        })
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .child(theme::badge(
            change.kind.letter().to_string(),
            status_color(change.kind),
            theme::chip(),
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_color(theme::text())
                .child(path),
        )
        .children(restore.map(|restore| restore_button(id, position, &change.path, restore)))
        .children(
            links
                .map(|links| link_buttons(id, position, change, links))
                .unwrap_or_default(),
        )
        .into_any_element()
}

/// The hover group of one file row, unique to it: the row is the group's only
/// member, so its buttons show while that row is hovered and no other.
fn file_row_group(id: &str, position: usize) -> String {
    format!("{id}-file-row-{position}")
}

/// The History and Blame buttons of one row: the history of the path from the
/// commit on screen, and the blame of the version that commit holds — which a
/// `Deleted` change does not, so it offers the history alone.
fn link_buttons(
    id: &'static str,
    position: usize,
    change: &FileChange,
    links: FileLinks,
) -> Vec<Stateful<Div>> {
    let FileLinks { history, blame } = links;
    let group = file_row_group(id, position);
    let path = change.path.clone();
    let mut buttons = vec![hover_button(
        (ElementId::from((id, position)), "history"),
        "History",
        &group,
        move |_, window, cx| history(&path, window, cx),
    )];
    if change.kind != ChangeKind::Deleted {
        let path = change.path.clone();
        buttons.push(hover_button(
            (ElementId::from((id, position)), "blame"),
            "Blame",
            &group,
            move |_, window, cx| blame(&path, window, cx),
        ));
    }
    buttons
}

/// The button that reports `path` to `restore`: hidden until its row is
/// hovered, and not there to press while it is not.
fn restore_button(
    id: &'static str,
    position: usize,
    path: &GitPath,
    restore: Restore,
) -> Stateful<Div> {
    let path = path.clone();
    hover_button(
        (ElementId::from((id, position)), "restore"),
        "Restore\u{2026}",
        &file_row_group(id, position),
        move |_, window, cx| restore(&path, window, cx),
    )
}

/// A button hidden until the group it names — the row it sits in — is
/// hovered. Shared with the file column, whose rows work the same way.
pub(crate) fn hover_button(
    id: impl Into<ElementId>,
    label: &'static str,
    group: &str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    small_button(id, label, on_click)
        .invisible()
        .group_hover(group.to_owned(), |style| style.visible())
}

pub(crate) fn status_color(kind: ChangeKind) -> Hsla {
    match kind {
        ChangeKind::Added => theme::success(),
        ChangeKind::Deleted | ChangeKind::Unmerged => theme::danger(),
        ChangeKind::Modified | ChangeKind::TypeChanged => theme::warning(),
        ChangeKind::Renamed | ChangeKind::Copied => theme::accent(),
        ChangeKind::Ignored | ChangeKind::Unknown => theme::text_muted(),
    }
}
