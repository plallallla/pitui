//! Left rail: pane navigation, the first-parent switch and the ref tree with
//! its sections, folder groups, branches, tags and stash entries, under a
//! filter field.
//!
//! [`crate::ref_tree::RefTree`] decides which rows exist and in what order;
//! this module only draws them. Clicking a ref locates its tip in the history,
//! the funnel limits the history to that ref and the star only pins it. A
//! double click asks to check the ref out, and a right click (Control-click
//! on macOS) opens the menu of what can be done with it; the workspace and
//! the app decide what happens next.

use std::path::Path;

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, FontWeight, Hsla, MouseButton, MouseDownEvent,
    Pixels, Stateful, Window, div, prelude::*, px,
};
use pitui_core::{Branch, BranchKind, CommitHash, Tag};
use pitui_git::desktop::{Stash, ref_ops::Track};

use crate::ref_actions::count_text;
use crate::ref_tree::{RefRow, Section, Sort};
use crate::state::{Pane, Session};
use crate::text_input;
use crate::theme;
use crate::workspace::Workspace;

/// `session` is `None` while the window has no active tab. The rail is the
/// first stop of Tab's focus cycle, so it tracks a focus handle of its own.
pub(crate) fn render_sidebar(
    view: &Workspace,
    session: Option<&Session>,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    div()
        .track_focus(&view.sidebar_focus())
        .flex_none()
        .w(px(theme::SIDEBAR_WIDTH))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::panel())
        .border_r_1()
        .border_color(theme::border())
        .pt_1()
        .px_1()
        .child(nav_row(
            session.map(|session| session.pane),
            Pane::History,
            "nav-history",
            "All Commits",
            None,
            cx,
        ))
        .child(nav_row(
            session.map(|session| session.pane),
            Pane::Changes,
            "nav-changes",
            "Local Changes",
            session.map(Session::working_tree_count),
            cx,
        ))
        .child(nav_row(
            session.map(|session| session.pane),
            Pane::Search,
            "nav-search",
            "Search",
            session.map(|session| session.search().visible().len()),
            cx,
        ))
        .child(toggle_row(
            "nav-first-parent",
            "First Parent",
            session.is_some_and(Session::first_parent),
            cx.listener(|view, _, _, cx| view.toggle_first_parent(cx)),
        ))
        // The reflog of HEAD in place of the history: where the branch has
        // been, with the commits no ref holds.
        .child(toggle_row(
            "nav-reflog",
            "Reflog",
            session.is_some_and(Session::reflog_open),
            cx.listener(|view, _, _, cx| view.toggle_reflog(cx)),
        ))
        // The statistics of the history: commits by author, weekday, hour
        // and directory, over a span the page picks.
        .child(toggle_row(
            "nav-stats",
            "Statistics",
            session.is_some_and(|session| session.pane == Pane::Stats),
            cx.listener(|view, _, window, cx| view.open_stats(window, cx)),
        ))
        .child(div().flex_none().h(px(8.0)))
        .child(refs_header(session, cx))
        .children(session.map(|session| ref_filter(view, session, window, cx)))
        .child(ref_list(session, cx))
}

/// The filter over the ref tree: only the names holding its text stay, and
/// the tree is whole again once the text is gone. Enter locates the first ref
/// left, Escape hands the focus back to the rail, the text kept.
fn ref_filter(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let focus = view.ref_filter_focus();
    let field = text_input::render_input(
        session.ref_filter_input(),
        "Filter refs",
        &focus,
        window,
        cx,
        |view: &mut Workspace,
         keystroke: &gpui::Keystroke,
         window: &mut Window,
         cx: &mut Context<Workspace>| view.ref_filter_key(keystroke, window, cx),
    );
    div().flex_none().w_full().px_1().pb_1().child(field)
}

fn nav_row(
    current: Option<Pane>,
    pane: Pane,
    id: &'static str,
    label: &'static str,
    count: Option<usize>,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let selected = current == Some(pane);
    let count = count.filter(|count| *count > 0);
    div()
        .id(id)
        .h(px(26.0))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .rounded(px(4.0))
        .cursor_pointer()
        .when(selected, |this| this.bg(theme::selection()))
        .when(!selected, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, _, _, cx| view.show_pane(pane, cx)))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if selected {
                    theme::text()
                } else {
                    theme::text_muted()
                })
                .child(label),
        )
        .children(
            count.map(|count| theme::badge(count.to_string(), theme::text_muted(), theme::chip())),
        )
}

/// The look of a nav row for a switch instead of a pane: a check mark on the
/// right while it is on.
fn toggle_row(
    id: &'static str,
    label: &'static str,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.0))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_click(on_click)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if on {
                    theme::text()
                } else {
                    theme::text_muted()
                })
                .child(label),
        )
        .children(on.then(|| {
            div()
                .flex_none()
                .text_size(px(11.0))
                .line_height(px(13.0))
                .text_color(theme::accent())
                .child("✓")
        }))
}

/// `REFS` on the left and the sort order on the right; a click on the label
/// switches between alphabetical and most recent.
fn refs_header(session: Option<&Session>, cx: &Context<Workspace>) -> Div {
    let sort = session.map(|session| match session.ref_tree().sort() {
        Sort::Name => "A–Z",
        Sort::Recent => "Recent",
    });
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .pl_2()
        .pr_1()
        .child(theme::caption("REFS"))
        .child(div().flex_1())
        .children(
            session
                .filter(|session| {
                    !session
                        .ref_tree()
                        .rows(session.branches(), session.tags())
                        .is_empty()
                })
                .map(|_| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(header_button("refs-expand-all", "▾", cx, |view, cx| {
                            view.expand_ref_groups(cx)
                        }))
                        .child(header_button("refs-collapse-all", "▸", cx, |view, cx| {
                            view.collapse_ref_groups(cx)
                        }))
                }),
        )
        .children(sort.map(|sort| {
            div()
                .id("ref-sort")
                .flex_none()
                .px_1()
                .py(px(1.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .text_size(px(10.0))
                .line_height(px(13.0))
                .text_color(theme::text_faint())
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(|view, _, _, cx| view.toggle_ref_sort(cx)))
                .child(sort)
        }))
}

fn header_button(
    id: &'static str,
    label: &'static str,
    cx: &Context<Workspace>,
    action: fn(&mut Workspace, &mut Context<Workspace>),
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px_1()
        .py(px(1.0))
        .rounded(px(3.0))
        .cursor_pointer()
        .text_size(px(10.0))
        .line_height(px(13.0))
        .text_color(theme::text_faint())
        .hover(|style| style.bg(theme::hover()))
        .on_click(cx.listener(move |view, _, _, cx| action(view, cx)))
        .child(label)
}

fn ref_list(session: Option<&Session>, cx: &Context<Workspace>) -> Stateful<Div> {
    let mut items: Vec<AnyElement> = Vec::new();
    match session {
        Some(session) => collect_rows(session, &mut items, cx),
        None => items.push(hint_row("No repository").into_any_element()),
    }
    div()
        .id("refs")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .pb_2()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .children(items)
}

/// One element per [`RefRow`], plus the hint that says why the tree is empty.
/// A filter that matches nothing must not read as a repository without refs.
fn collect_rows(session: &Session, items: &mut Vec<AnyElement>, cx: &Context<Workspace>) {
    // Before the first snapshot lands there is nothing to describe yet; the
    // pane says that the repository is being read.
    if session.snapshot().is_none() {
        return;
    }
    let branches = session.branches();
    let tags = session.tags();
    let tree = session.ref_tree();
    let rows = tree.rows_with_stashes(branches, tags, session.stashes());
    if rows.is_empty() {
        let hint = if tree.filter().is_empty() {
            "No refs yet"
        } else {
            "No matching refs"
        };
        items.push(hint_row(hint).into_any_element());
        return;
    }
    let mut section = Section::Pinned;
    // Paths of the groups around the current leaf, outermost first.
    let mut groups: Vec<&str> = Vec::new();
    for row in &rows {
        match row {
            RefRow::Section(current) => {
                section = *current;
                groups.clear();
                items.push(section_caption(*current).into_any_element());
            }
            RefRow::Group {
                path,
                depth,
                expanded,
                count,
            } => {
                // A group at `depth` sits below the `depth` groups before it.
                groups.truncate(*depth);
                groups.push(path.as_str());
                items.push(
                    group_row(section, path, *depth, *expanded, *count, cx).into_any_element(),
                );
            }
            RefRow::Branch { index, depth } => {
                if let Some(branch) = branches.get(*index) {
                    items.push(
                        leaf_row(session, Leaf::branch(branch, &groups, session), *depth, cx)
                            .into_any_element(),
                    );
                }
            }
            RefRow::Tag { index, depth } => {
                if let Some(tag) = tags.get(*index) {
                    items.push(
                        leaf_row(session, Leaf::tag(tag, &groups), *depth, cx).into_any_element(),
                    );
                }
            }
            RefRow::Stash { index } => {
                if let Some(stash) = session.stashes().get(*index) {
                    items.push(stash_row(stash, cx).into_any_element());
                }
            }
        }
    }
}

fn section_caption(section: Section) -> Div {
    div()
        .flex_none()
        .pt_2()
        .pb_1()
        .pl_2()
        .child(theme::caption(section.label()))
}

/// Left padding of a group header: 8px plus 12px per nesting level.
fn group_indent(depth: usize) -> Pixels {
    px(8.0 + depth as f32 * 12.0)
}

/// Left padding of a branch or tag: 14px plus 12px per nesting level.
fn leaf_indent(depth: usize) -> Pixels {
    px(14.0 + depth as f32 * 12.0)
}

fn group_row(
    section: Section,
    path: &str,
    depth: usize,
    expanded: bool,
    count: usize,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    // The same folder can open two sections (a pinned `feature/one` beside the
    // rest of `feature/`), and GPUI keys element state by id, so the id names
    // the section as well.
    let id = format!("group/{}/{}", section.label().to_lowercase(), path);
    let name = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .to_string();
    let path = path.to_string();
    div()
        .id(id)
        .h(px(20.0))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .pl(group_indent(depth))
        .pr_1()
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_click(cx.listener(move |view, _, _, cx| view.toggle_ref_group(path.clone(), cx)))
        .child(
            div()
                .flex_none()
                .text_size(px(9.0))
                .text_color(theme::text_faint())
                .child(if expanded { "▾" } else { "▸" }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_muted())
                .child(name),
        )
        .child(theme::badge(
            count.to_string(),
            theme::text_muted(),
            theme::chip(),
        ))
}

/// One branch or tag as its row shows it.
#[derive(Clone, Copy)]
struct Leaf<'a> {
    /// `refs/heads/main`: the key for pinning, scoping and element ids.
    full_ref: &'a str,
    /// Name below the groups around it, `login` for `feature/auth/login`.
    label: &'a str,
    /// Whole name for the notice, `feature/auth/login` or `origin/main`.
    name: &'a str,
    /// The commit a click locates.
    tip: &'a CommitHash,
    short_tip: &'a str,
    is_current: bool,
    is_tag: bool,
    /// How the branch stands against its upstream; nothing to show when there
    /// is none or nothing to move.
    track: Option<Track>,
    /// Where another worktree has this branch checked out.
    worktree: Option<&'a Path>,
}

impl<'a> Leaf<'a> {
    fn branch(branch: &'a Branch, groups: &[&'a str], session: &'a Session) -> Self {
        let state = (branch.kind == BranchKind::Local)
            .then(|| session.branch_state(&branch.name.0))
            .flatten();
        Self {
            full_ref: &branch.full_ref,
            label: leaf_label(&branch.name.0, groups),
            name: &branch.name.0,
            tip: &branch.head,
            short_tip: &branch.short_head,
            is_current: branch.is_current,
            is_tag: false,
            track: state
                .map(|state| state.track)
                .filter(|track| !matches!(track, Track::None | Track::UpToDate)),
            worktree: state.and_then(|state| state.worktree.as_deref()),
        }
    }

    fn tag(tag: &'a Tag, groups: &[&'a str]) -> Self {
        Self {
            full_ref: &tag.full_ref,
            label: leaf_label(&tag.name, groups),
            name: &tag.name,
            tip: &tag.target,
            short_tip: &tag.short_target,
            is_current: false,
            is_tag: true,
            track: None,
            worktree: None,
        }
    }
}

/// The part of `name` below the deepest group around it, which is every prefix
/// the tree grouped. With no group rows the name stays whole, so a remote the
/// tree did not fold still reads `origin/main`.
fn leaf_label<'a>(name: &'a str, groups: &[&'a str]) -> &'a str {
    groups
        .iter()
        .rev()
        .find_map(|group| name.strip_prefix(*group))
        .unwrap_or(name)
}

/// A branch or tag. The name is one click target and the star and funnel are
/// its siblings rather than its children, so a click on either never also
/// locates the ref: GPUI fires the click listeners of every hovered element.
/// A single click on the name locates the tip, a double click asks to check
/// the ref out, and a right click (Control-click on macOS, which the platform
/// reports as a left button with the control key) locates the tip and opens
/// the menu for the ref under the pointer.
fn leaf_row(session: &Session, leaf: Leaf<'_>, depth: usize, cx: &Context<Workspace>) -> Div {
    let tree = session.ref_tree();
    let pinned = tree.is_pinned(leaf.full_ref);
    let scoped = session
        .scope()
        .is_some_and(|scope| scope.len() == 1 && scope[0] == leaf.full_ref);
    let current = leaf.is_current;
    let full_ref = leaf.full_ref.to_string();
    let name = leaf.name.to_string();
    let tip = leaf.tip.clone();
    let click_ref = full_ref.clone();
    let pin_target = full_ref.clone();
    let scope_target = full_ref.clone();
    let menu_ref = full_ref.clone();
    let menu_name = name.clone();
    let menu_tip = tip.clone();
    let control_ref = full_ref.clone();
    let control_name = name.clone();
    let control_tip = tip.clone();
    let elsewhere = !current && leaf.worktree.is_some();
    div()
        .h(px(22.0))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .pr_1()
        .rounded(px(4.0))
        .when(current, |this| this.bg(theme::selection()))
        .when(!current, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .child(
            div()
                .id(format!("ref/{full_ref}"))
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .pl(leaf_indent(depth))
                .pr_1()
                .cursor_pointer()
                .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                    if event.click_count() == 2 {
                        view.activate_ref(&click_ref, cx);
                    } else {
                        view.locate_commit(&tip, &name, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view: &mut Workspace, event: &MouseDownEvent, _, cx| {
                        view.locate_commit(&menu_tip, &menu_name, cx);
                        view.open_ref_menu(&menu_ref, event.position, cx);
                    }),
                )
                .when(cfg!(target_os = "macos"), |this| {
                    this.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view: &mut Workspace, event: &MouseDownEvent, _, cx| {
                            if event.modifiers.control {
                                view.locate_commit(&control_tip, &control_name, cx);
                                view.open_ref_menu(&control_ref, event.position, cx);
                            }
                        }),
                    )
                })
                .child(marker(leaf.is_tag, current, elsewhere))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .when(current, |this| {
                            this.font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                        })
                        .when(!current, |this| this.text_color(theme::text_muted()))
                        .child(leaf.label.to_string()),
                )
                .children(leaf.track.map(upstream_glyph))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.0))
                        .text_color(theme::text_faint())
                        .child(leaf.short_tip.to_string()),
                ),
        )
        .child(icon_button(
            format!("pin/{full_ref}"),
            if pinned { "★" } else { "☆" },
            if pinned {
                theme::warning()
            } else {
                theme::text_faint()
            },
            cx.listener(move |view, _, _, cx| view.toggle_pin(pin_target.clone(), cx)),
        ))
        .child(icon_button(
            format!("scope/{full_ref}"),
            if scoped { "◎" } else { "○" },
            if scoped {
                theme::accent()
            } else {
                theme::text_faint()
            },
            cx.listener(move |view, _, _, cx| {
                if scoped {
                    view.set_scope(None, cx)
                } else {
                    view.set_scope(Some(vec![scope_target.clone()]), cx)
                }
            }),
        ))
}

/// One stash entry: its subject, and `stash@{N}` as the person knows it. A
/// single click locates the entry's commit in the history; a right click
/// (Control-click on macOS) locates it and opens the menu of what can be done
/// with the entry. Unlike a leaf there is nothing to pin or to scope: the
/// entries are never grouped or sorted, and their place in the list is their
/// history, so the row is one click target and carries the listeners itself.
fn stash_row(stash: &Stash, cx: &Context<Workspace>) -> Stateful<Div> {
    let click_tip = stash.oid.clone();
    let click_label = stash.selector.clone();
    let menu_oid = stash.oid.clone();
    let menu_tip = stash.oid.clone();
    let menu_label = stash.selector.clone();
    let control_oid = stash.oid.clone();
    let control_tip = stash.oid.clone();
    let control_label = stash.selector.clone();
    div()
        .id(format!("stash/{}", stash.oid.0))
        .h(px(22.0))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .pl(leaf_indent(0))
        .pr_1()
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
            view.locate_commit(&click_tip, &click_label, cx)
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view: &mut Workspace, event: &MouseDownEvent, _, cx| {
                view.locate_commit(&menu_tip, &menu_label, cx);
                view.open_stash_menu(&menu_oid, event.position, cx);
            }),
        )
        .when(cfg!(target_os = "macos"), |this| {
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view: &mut Workspace, event: &MouseDownEvent, _, cx| {
                    if event.modifiers.control {
                        view.locate_commit(&control_tip, &control_label, cx);
                        view.open_stash_menu(&control_oid, event.position, cx);
                    }
                }),
            )
        })
        .child(
            div()
                .flex_none()
                .text_size(px(9.0))
                .text_color(theme::warning())
                .child("\u{25c6}"),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .text_color(theme::text())
                .child(stash.subject.clone()),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(10.5))
                .text_color(theme::text_faint())
                .child(stash.selector.clone()),
        )
}

/// The bullet before a leaf: a dot for a branch (accent while it is checked
/// out here, outlined while another worktree has it) and a small outlined
/// square for a tag. The tag mark is drawn instead of a `⬦` glyph, which the
/// system font may not carry.
fn marker(is_tag: bool, is_current: bool, elsewhere: bool) -> Div {
    if is_tag {
        div()
            .flex_none()
            .size(px(5.0))
            .rounded(px(1.0))
            .border_1()
            .border_color(theme::text_faint())
    } else if is_current {
        div()
            .flex_none()
            .size(px(5.0))
            .rounded(px(2.5))
            .bg(theme::accent())
    } else if elsewhere {
        div()
            .flex_none()
            .size(px(5.0))
            .rounded(px(2.5))
            .border_1()
            .border_color(theme::accent())
    } else {
        div()
            .flex_none()
            .size(px(5.0))
            .rounded(px(2.5))
            .bg(theme::text_faint())
    }
}

/// How the branch stands against its upstream, `↑2 ↓1` in the accent color,
/// or `gone` in the warning color for an upstream that is no longer there.
fn upstream_glyph(track: Track) -> Div {
    let (text, color) = match track {
        Track::Gone => ("gone".to_string(), theme::warning()),
        Track::None | Track::UpToDate => return div(),
        _ => (count_text(track).unwrap_or_default(), theme::accent()),
    };
    div()
        .flex_none()
        .text_size(px(10.0))
        .text_color(color)
        .child(text)
}

/// 16px glyph button at the right of a leaf: the pin star and the scope funnel.
fn icon_button(
    id: String,
    glyph: &'static str,
    color: Hsla,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .cursor_pointer()
        .text_size(px(11.0))
        .line_height(px(12.0))
        .text_color(color)
        .hover(|style| style.bg(theme::hover()))
        .on_click(on_click)
        .child(glyph)
}

fn hint_row(message: &'static str) -> Div {
    div()
        .flex_none()
        .pl_2()
        .pr_1()
        .py_1()
        .child(theme::hint(message))
}
