//! The Search page: the form, the scope, the results and the details of the
//! hit under the selection.
//!
//! [`SearchState`] owns the form, the request in flight and the hits; this
//! module draws them. The text the user types is plain text everywhere — the
//! state layer turns it into the query `pitui_git` checks, and nothing here
//! names a revision, an option or a pathspec. The rows are read-only: a click
//! selects and loads the details, a double-click reveals the hit in the
//! history, and Delete or the × of the selected row hides it from the list.

use std::ops::Range;
use std::time::SystemTime;

use gpui::{
    AnyElement, ClickEvent, Context, Div, KeyDownEvent, Stateful, Window, canvas, div, prelude::*,
    px, uniform_list,
};
use pitui_git::desktop::search::SearchHit;

use crate::changes;
use crate::details;
use crate::keys::RemoveSearchHit;
use crate::patch_menu;
use crate::search_state::{self, SEARCH_LIMIT, SearchField, SearchState};
use crate::state::{self, DetailsPage, Session};
use crate::text_input;
use crate::theme;
use crate::viewer;
use crate::workspace::Workspace;

const COLUMN_REFS: f32 = 132.0;
/// Ten characters of an object id, more than the history list needs to tell
/// two commits apart after a search for a prefix.
const COLUMN_OID: f32 = 80.0;
const COLUMN_AUTHOR: f32 = 140.0;
const COLUMN_DATE: f32 = 104.0;
const MAX_REF_BADGES: usize = 2;
const MENU_WIDTH: f32 = 320.0;
const MENU_HEIGHT: f32 = 220.0;
const HEADER_HEIGHT: f32 = 32.0;
const BLANK_HINT: &str = "Search the message, the author, an object id, a path or the patch.";

pub(crate) fn render_search(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let search = session.search();
    let empty = search.visible().is_empty();
    let body: AnyElement = if !empty {
        split(view, session, window, cx)
    } else {
        message_state(match empty_state(search) {
            Empty::Blank => BLANK_HINT.to_owned(),
            Empty::Running(terms) => format!("Searching {terms}…"),
            Empty::NoMatch(terms) => format!("No commit matches {terms}."),
        })
        .into_any_element()
    };
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .child(form(view, session, window, cx))
        .children(search.failure().map(failure_strip))
        .children(status_line(search).map(|line| strip(theme::hint(line))))
        .child(body)
}

/// What the list says while it is empty.
#[derive(Debug, Eq, PartialEq)]
enum Empty {
    Blank,
    /// The terms of the search in flight, so a slow one says what it waits for.
    Running(String),
    NoMatch(String),
}

fn empty_state(search: &SearchState) -> Empty {
    if let Some(terms) = search.running().map(|request| request.terms.describe()) {
        Empty::Running(terms)
    } else {
        search
            .last_terms()
            .map(|terms| Empty::NoMatch(terms.describe()))
            .unwrap_or(Empty::Blank)
    }
}

/// The line under the form once a search answered: how many commits are
/// listed and what was asked, and a notice when Git had more than the limit.
fn status_line(search: &SearchState) -> Option<String> {
    let terms = search.last_terms()?;
    let count = search.visible().len();
    let mut line = format!(
        "{} commit{} · {}",
        count,
        if count == 1 { "" } else { "s" },
        terms.describe()
    );
    if search.truncated() {
        line.push_str(&format!(
            " · Git had more than {SEARCH_LIMIT}; narrow the search."
        ));
    }
    Some(line)
}

/// The badges of a hit: `HEAD -> main` reads as `main`, since the row is
/// marked as HEAD itself, and `tag: v1` as `v1`.
fn ref_labels(refs: &[String]) -> Vec<String> {
    refs.iter()
        .map(|label| {
            let bare = label.strip_prefix("HEAD -> ").unwrap_or(label);
            bare.strip_prefix("tag: ").unwrap_or(bare).trim().to_owned()
        })
        .filter(|label| !label.is_empty())
        .collect()
}

/// Ten characters of an object id, or the whole of a shorter one.
fn short_oid(oid: &str) -> String {
    oid.chars().take(10).collect()
}

// --- the form -------------------------------------------------------------

/// Two rows of fields under the pane's top: Message, Author and SHA, then
/// Path and Diff with the scope switch, the button and the recent searches.
/// The strip carries the `SearchForm` context, where Tab steps to the next
/// field instead of cycling the focus out of the pane.
fn form(view: &Workspace, session: &Session, window: &Window, cx: &Context<Workspace>) -> Div {
    let running = session.search().is_running();
    let all_branches = session.search().all_branches();
    div()
        .key_context("SearchForm")
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .pt_1()
        .pb_1()
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(field(view, session, window, cx, SearchField::Message, 2.0))
                .child(field(view, session, window, cx, SearchField::Author, 1.0))
                .child(field(view, session, window, cx, SearchField::Sha, 1.0)),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(field(view, session, window, cx, SearchField::Path, 1.0))
                .child(field(view, session, window, cx, SearchField::Diff, 1.0))
                .child(changes::toggle(
                    "search-all",
                    "All branches",
                    all_branches,
                    cx.listener(move |view, _, _, cx| {
                        view.set_search_all_branches(!all_branches, cx)
                    }),
                ))
                .child(theme::button(
                    "search-run",
                    if running { "Stop" } else { "Search" },
                    true,
                    cx.listener(move |view, _, window, cx| {
                        if running {
                            view.cancel_search(cx);
                        } else {
                            view.search(window, cx);
                        }
                    }),
                ))
                .child(recent(view, session, cx)),
        )
}

/// One field with its name on the left; `grow` is its share of the row next
/// to the others. A click focuses the field, and the keystrokes go to it.
fn field(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
    which: SearchField,
    grow: f32,
) -> Div {
    let focus = view.search_focus(which);
    let input = text_input::render_input(
        session.search().form().input(which),
        "",
        &focus,
        window,
        cx,
        move |view: &mut Workspace,
              keystroke: &gpui::Keystroke,
              window: &mut Window,
              cx: &mut Context<Workspace>| {
            view.search_field_key(which, keystroke, window, cx)
        },
    );
    div()
        .flex_none()
        .min_w(px(0.0))
        .flex_grow(grow)
        .flex_shrink(1.0)
        .flex_basis(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .child(theme::caption(which.placeholder()).flex_none())
        .child(div().flex_1().min_w(px(0.0)).child(input))
}

/// `Recent ▾` over the room its menu drops into, and the menu while it is
/// open: the past searches, newest first, each one a click away from filling
/// the form. A press anywhere outside closes it, save for the button.
fn recent(view: &Workspace, session: &Session, cx: &Context<Workspace>) -> Div {
    let shown = !session.search().recent().is_empty();
    let bounds = view.search_recent_bounds_cell();
    let open = view.search_menu_open();
    div()
        .flex_none()
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .children(shown.then(|| {
            div()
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
                    "search-recent",
                    if open {
                        "Recent \u{25b4}"
                    } else {
                        "Recent \u{25be}"
                    },
                    cx.listener(|view: &mut Workspace, _, window, cx| {
                        view.toggle_search_menu(window, cx)
                    }),
                ))
        }))
        // The menu hangs from the same wrapper as its button, so it opens
        // right under the button whatever the row's width.
        .when(open, |this| this.child(recent_menu(session, cx)))
}

fn recent_menu(session: &Session, cx: &Context<Workspace>) -> Stateful<Div> {
    let rows: Vec<AnyElement> = session
        .search()
        .recent()
        .iter()
        .enumerate()
        .map(|(index, terms)| {
            let describe = terms.describe();
            div()
                .id(("search-recent", index))
                .w_full()
                .px_2()
                .py_1()
                .flex_none()
                .rounded(px(4.0))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(move |view: &mut Workspace, _, window, cx| {
                    view.use_recent_search(index, window, cx)
                }))
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .line_height(px(15.0))
                        .text_color(theme::text())
                        .child(describe),
                )
                .into_any_element()
        })
        .collect();
    div()
        .id("search-recent-menu")
        .absolute()
        .top(px(26.0))
        .right(px(0.0))
        .flex()
        .flex_col()
        .w(px(MENU_WIDTH))
        .max_h(px(MENU_HEIGHT))
        .overflow_y_scroll()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(6.0))
        .shadow_md()
        .p_1()
        .gap_0p5()
        .on_mouse_down_out(cx.listener(
            |view: &mut Workspace, event: &gpui::MouseDownEvent, window, cx| {
                // The button the menu opened from toggles it; it sits outside
                // these bounds, so its press is left alone.
                let inside = view
                    .search_recent_bounds()
                    .is_some_and(|bounds| bounds.contains(&event.position));
                if !inside {
                    view.close_search_menu(window, cx);
                }
            },
        ))
        .children(rows)
}

// --- the results ----------------------------------------------------------

/// The list of hits, and below it the details while they have their place.
/// The list carries the `SearchList` context, where Delete hides the
/// selected hit, and tracks the focus the arrow keys need.
fn split(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> AnyElement {
    let open = session.details_open();
    let ratio = session.details_ratio() as f32;
    let split_bounds = view.split_bounds_cell();
    let list = div()
        .relative()
        .flex()
        .flex_col()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .map(|this| {
            if open {
                this.flex_grow(ratio).flex_shrink(0.0).flex_basis(px(0.0))
            } else {
                this.flex_1()
            }
        })
        .child(results(view, session, cx));
    div()
        .relative()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex()
        .flex_col()
        // Fills the container without taking space, so its bounds are the
        // container's: the splitter drag measures against them.
        .child(
            canvas(
                move |bounds, _window, _cx| split_bounds.set(Some(bounds)),
                |_, _, _window, _cx| {},
            )
            .absolute()
            .size_full(),
        )
        .child(list)
        .when(open, |this| {
            this.child(details::render_divider(view, true, cx)).child(
                div()
                    .flex()
                    .flex_col()
                    .min_h(px(0.0))
                    .min_w(px(0.0))
                    .flex_grow(1.0 - ratio)
                    .flex_shrink(0.0)
                    .flex_basis(px(0.0))
                    .child(hit_details(view, session, window, cx)),
            )
        })
        .into_any_element()
}

fn results(view: &Workspace, session: &Session, cx: &Context<Workspace>) -> Div {
    let scroll = view.search_scroll_handle();
    let count = session.search().visible().len();
    div()
        .key_context("SearchList")
        .track_focus(&view.results_focus())
        .flex_1()
        .min_h(px(0.0))
        .relative()
        .on_action(cx.listener(|view, _: &RemoveSearchHit, _, cx| view.remove_search_hit(cx)))
        // Enter does what a double-click does: the hit is revealed in the
        // history.
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "enter" {
                view.locate_hit(cx);
                cx.stop_propagation();
            }
        }))
        .child(
            uniform_list(
                "search-results",
                count,
                cx.processor(move |view, range: Range<usize>, _window, cx| {
                    let Some(session) = view.session(cx) else {
                        return Vec::new();
                    };
                    let search = session.search();
                    let hits = search.visible();
                    let selected = search.selected_hit().map(|hit| hit.oid.as_str());
                    let head = session.head_oid().map(|oid| oid.0.as_str());
                    let user = session.user_email();
                    let needle = search
                        .last_terms()
                        .map(|terms| terms.message.as_str())
                        .unwrap_or("");
                    let mut rows: Vec<Stateful<Div>> =
                        Vec::with_capacity(range.end.saturating_sub(range.start));
                    for position in range {
                        let Some(hit) = hits.get(position).copied() else {
                            continue;
                        };
                        let ranges = search_state::highlight(&hit.subject, needle);
                        rows.push(hit_row(
                            position,
                            hit,
                            selected == Some(hit.oid.as_str()),
                            head == Some(hit.oid.as_str()),
                            user.is_some_and(|email| hit.author_email.eq_ignore_ascii_case(email)),
                            &ranges,
                            cx,
                        ));
                    }
                    rows
                }),
            )
            .size_full()
            .track_scroll(&scroll),
        )
}

/// One hit: the subject with the message needle coloured, the ref badges,
/// ten characters of the id, the author over an avatar and the date — the
/// history list's columns, without the graph. The selected row alone carries
/// the × that hides it.
fn hit_row(
    position: usize,
    hit: &SearchHit,
    selected: bool,
    is_head: bool,
    own: bool,
    ranges: &[(usize, usize)],
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let refs = ref_labels(&hit.refs);
    div()
        .id(("search-hit", position))
        .h(px(theme::ROW_HEIGHT))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .when(selected, |this| this.bg(theme::selection()))
        .when(!selected, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
            view.select_search_index(position, cx);
            if event.click_count() == 2 {
                view.locate_hit(cx);
            }
        }))
        .child(subject_cell(&hit.subject, ranges, is_head))
        .child(refs_cell(&refs, is_head))
        .child(oid_cell(&hit.oid))
        .child(author_cell(&hit.author, own))
        .child(date_cell(&hit.date_iso))
        .when(selected, |this| {
            this.child(theme::tab_button(
                ("search-hit-remove", position),
                "\u{00d7}",
                cx.listener(|view: &mut Workspace, _, _, cx| {
                    view.remove_search_hit(cx);
                    cx.stop_propagation();
                }),
            ))
        })
}

/// The subject on one line, every occurrence of the message needle in the
/// accent; the rest may shrink, so a long subject ellipsizes at the end.
fn subject_cell(subject: &str, ranges: &[(usize, usize)], is_head: bool) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .pr_2()
        .flex()
        .flex_row()
        .items_baseline()
        .overflow_hidden()
        .text_size(px(12.0))
        .text_color(theme::text())
        .when(is_head, |this| this.font_weight(gpui::FontWeight::SEMIBOLD))
        .children(
            search_state::pieces(subject, ranges)
                .into_iter()
                .map(|(piece, hit)| {
                    div()
                        .text_color(if hit { theme::accent() } else { theme::text() })
                        .child(piece)
                        .into_any_element()
                }),
        )
}

/// Ref badges as the history list draws them: the first one of the HEAD row
/// in the accent, the rest neutral, two at most and a count for the others.
fn refs_cell(refs: &[String], is_head: bool) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_REFS))
        .pr_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .overflow_hidden()
        .children(
            refs.iter()
                .take(MAX_REF_BADGES)
                .enumerate()
                .map(|(position, label)| {
                    if position == 0 && is_head {
                        theme::badge(label.clone(), theme::accent(), theme::accent_soft())
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                    } else {
                        theme::badge(label.clone(), theme::text_muted(), theme::chip())
                    }
                }),
        )
        .children(
            (refs.len() > MAX_REF_BADGES)
                .then(|| theme::hint(format!("+{}", refs.len() - MAX_REF_BADGES)).flex_none()),
        )
}

fn oid_cell(oid: &str) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_OID))
        .pr_2()
        .truncate()
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .child(short_oid(oid))
}

/// The author over an avatar placeholder; the user's own commits take the
/// accent, as they do in the history.
fn author_cell(author: &str, own: bool) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_AUTHOR))
        .pr_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .text_size(px(11.0))
        .map(|this| {
            if own {
                this.font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::accent())
            } else {
                this.text_color(theme::text_muted())
            }
        })
        .child(avatar(author))
        .child(div().min_w(px(0.0)).truncate().child(author.to_string()))
}

/// A 16px circle with the initials of `name`, as the history list draws it.
fn avatar(name: &str) -> Div {
    div()
        .flex_none()
        .size(px(16.0))
        .rounded(px(8.0))
        .bg(theme::chip())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(7.5))
        .line_height(px(8.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(state::initials(name))
}

fn date_cell(iso: &str) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_DATE))
        .pr_1()
        .truncate()
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .child(state::format_date(iso, SystemTime::now()))
}

// --- the details ----------------------------------------------------------

/// The details of the selected hit: the Commit and Changes pages over the
/// message, the people, the parents and the files, or the diff viewer. The
/// history's details pane reads the selected history row, which a hit is
/// not, so the page has its own.
fn hit_details(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let Some(hit) = session.search().selected_hit() else {
        return column(
            Vec::new(),
            hint_body("Select a hit to read its message and changed files."),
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
                .child(short_oid(&hit.oid)),
        )
        .children(copied_label(session.copied()))
        .child(div().flex_1().min_w(px(0.0)))
        .child(details::small_button(
            "hit-locate",
            "Show in All Commits",
            cx.listener(|view, _, _, cx| view.locate_hit(cx)),
        ))
        .child(details::small_button(
            "hit-copy-oid",
            "Copy SHA",
            cx.listener(|view, _, _, cx| view.copy_oid(cx)),
        ))
        .child(details::small_button(
            "hit-copy-message",
            "Copy Message",
            cx.listener(|view, _, _, cx| view.copy_message(cx)),
        ))
        .child(details::small_button(
            "hit-copy-author",
            "Copy Author",
            cx.listener(|view, _, _, cx| view.copy_author(cx)),
        ))
        .child(details::small_button(
            "hit-open-review",
            "Open in Window",
            cx.listener(|view, _, _, cx| view.open_review(cx)),
        ))
        .child(patch_menu::patch_button(
            view,
            session.patch_menu_open(),
            cx,
        ));
    let shown = session.details().filter(|details| details.oid.0 == hit.oid);
    let content: AnyElement = match (shown, session.details_failure()) {
        (Some(details), _) if session.details_page() == DetailsPage::Commit => {
            let own = session
                .user_email()
                .is_some_and(|email| hit.author_email.eq_ignore_ascii_case(email));
            let refs = ref_labels(&hit.refs);
            commit_content(details, &refs, session.details_parent(), own, cx)
        }
        (Some(_), _) => viewer::render_viewer(view, session, window, cx).into_any_element(),
        (None, Some(failure)) => failure_body(failure, cx).into_any_element(),
        (None, None) => hint_body("Loading commit…").into_any_element(),
    };
    column(vec![header.into_any_element()], content)
}

/// Everything below the header of one hit, as the history's details pane
/// arranges it; a parent link reveals that commit in the history, since the
/// list here holds hits and not the commits around them.
fn commit_content(
    details: &pitui_git::desktop::Details,
    refs: &[String],
    parent: usize,
    own: bool,
    cx: &Context<Workspace>,
) -> AnyElement {
    let links = details::parents_cell(
        &details.parents,
        parent,
        &cx.entity(),
        Workspace::locate_in_history,
        Workspace::set_details_parent,
    );
    scroll(vec![
        details::message_section(&details.message).into_any_element(),
        details::people_section(details, own).into_any_element(),
        details::meta_section(&details.oid, refs, links).into_any_element(),
        details::files_section(&details.files, "search", Some(details::restore_from(cx)))
            .into_any_element(),
    ])
    .into_any_element()
}

/// The Commit and Changes pages of the details, as the history's tabs.
fn page_tabs(session: &Session, cx: &Context<Workspace>) -> Div {
    let page = session.details_page();
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .child(page_tab(
            "search-details-commit",
            "Commit",
            page == DetailsPage::Commit,
            cx.listener(|view, _, _, cx| view.show_details_page(DetailsPage::Commit, cx)),
        ))
        .child(page_tab(
            "search-details-changes",
            "Changes",
            page == DetailsPage::Changes,
            cx.listener(|view, _, _, cx| view.show_details_page(DetailsPage::Changes, cx)),
        ))
}

fn page_tab(
    id: &'static str,
    label: &'static str,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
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
                .font_weight(gpui::FontWeight::MEDIUM)
        })
        .when(!active, |this| this.hover(|style| style.bg(theme::hover())))
        .text_size(px(11.0))
        .line_height(px(13.0))
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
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
        .id("hit-details")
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
                "retry-hit-details",
                "Try Again",
                false,
                cx.listener(|view, _, _, cx| view.retry_details(cx)),
            ))
            .into_any_element(),
    ])
}

fn copied_label(copied: Option<state::Copied>) -> Option<Div> {
    copied.map(|what| {
        div()
            .flex_none()
            .text_size(px(10.5))
            .text_color(theme::success())
            .child(format!("Copied {}", what.label()))
    })
}

// --- the strips -----------------------------------------------------------

fn strip(inline: Div) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .py_1()
        .child(inline)
}

/// Why the last search was refused, until the next one replaces it.
fn failure_strip(failure: &str) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .bg(theme::danger_soft())
        .border_b_1()
        .border_color(theme::danger_soft())
        .child(theme::caption("COULD NOT SEARCH").text_color(theme::danger()))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(theme::danger())
                .child(failure.to_string()),
        )
}

/// The empty list's one line, centred where the rows would be.
fn message_state(message: String) -> Div {
    div()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(theme::hint(message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Generation;
    use crate::text_input::Key;
    use pitui_git::desktop::search::SearchOutcome;

    /// Types `message` into the Message field, as the paste shortcut would.
    fn typed(state: &mut SearchState, message: &str) {
        state.field_key(Key::Paste(message.to_owned()));
    }

    fn answered(message: &str, count: usize, truncated: bool) -> SearchState {
        let mut state = SearchState::default();
        typed(&mut state, message);
        let request = state
            .begin_search(Generation::first())
            .expect("a search to run");
        let hits = (0..count)
            .map(|index| SearchHit {
                oid: format!("{index:040x}"),
                parents: Vec::new(),
                subject: format!("fix {index}"),
                author: "Ada Lovelace".to_owned(),
                author_email: "ada@example.com".to_owned(),
                date_iso: "2026-12-20T10:00:00+00:00".to_owned(),
                refs: Vec::new(),
            })
            .collect();
        assert!(state.apply_search(&request, Ok(SearchOutcome { hits, truncated })));
        state
    }

    // --- the labels ---

    #[test]
    fn ref_labels_drop_the_head_arrow_and_the_tag_marker() {
        let refs = vec![
            "HEAD -> main".to_owned(),
            "tag: v1".to_owned(),
            "origin/main".to_owned(),
            "  ".to_owned(),
        ];
        assert_eq!(ref_labels(&refs), ["main", "v1", "origin/main"]);
        assert!(ref_labels(&[]).is_empty());
    }

    #[test]
    fn the_short_oid_is_ten_characters() {
        assert_eq!(short_oid("1a2b3c4d5e6f778899"), "1a2b3c4d5e");
        assert_eq!(short_oid("1a2b"), "1a2b");
        assert_eq!(short_oid(""), "");
    }

    // --- the strips ---

    #[test]
    fn the_empty_list_says_why_it_is_empty() {
        assert!(matches!(empty_state(&SearchState::default()), Empty::Blank));
        let mut running = SearchState::default();
        typed(&mut running, "kit");
        assert!(running.begin_search(Generation::first()).is_some());
        assert_eq!(
            empty_state(&running),
            Empty::Running("message: kit".to_owned())
        );
        let none = answered("kit", 0, false);
        assert_eq!(
            empty_state(&none),
            Empty::NoMatch("message: kit".to_owned())
        );
    }

    #[test]
    fn nothing_is_said_before_the_first_answer() {
        assert_eq!(status_line(&SearchState::default()), None);
        let mut running = SearchState::default();
        typed(&mut running, "kit");
        assert!(running.begin_search(Generation::first()).is_some());
        assert_eq!(status_line(&running), None);
    }

    #[test]
    fn the_status_counts_the_hits_and_names_the_terms() {
        let state = answered("kit", 1, false);
        assert_eq!(
            status_line(&state).as_deref(),
            Some("1 commit · message: kit")
        );
        let state = answered("kit", 3, false);
        assert_eq!(
            status_line(&state).as_deref(),
            Some("3 commits · message: kit")
        );
        let state = answered("kit", 200, true);
        assert_eq!(
            status_line(&state),
            Some(format!(
                "200 commits · message: kit · Git had more than {SEARCH_LIMIT}; narrow the search."
            ))
        );
    }

    #[test]
    fn a_hidden_hit_is_not_counted() {
        let mut state = answered("kit", 3, false);
        assert!(state.remove_selected());
        assert_eq!(
            status_line(&state).as_deref(),
            Some("2 commits · message: kit")
        );
    }

    #[test]
    fn a_hidden_hit_leaves_the_list_empty_with_its_terms() {
        let mut state = answered("kit", 1, false);
        assert!(state.remove_selected());
        assert_eq!(
            empty_state(&state),
            Empty::NoMatch("message: kit".to_owned())
        );
    }
}
