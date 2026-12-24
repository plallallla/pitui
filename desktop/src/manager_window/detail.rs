//! The right side of the manager: the selected repository's name, path and
//! actions, then what Git said about it — the counts, the branch and its
//! upstream, the remote with the forge's links, the first and latest commits,
//! the branches, the tags and the README. Everything is local: nothing is
//! fetched, and what Git did not answer is drawn as a dash, never as zero.

use gpui::{Context, Div, FontWeight, Stateful, div, prelude::*, px};
use pitui_git::desktop::summary::{
    RemoteKind, RepoSummary, SummaryBranch, SummaryCommit, SummaryTag,
};

use crate::app_state::OpenHow;
use crate::config::Entry;
use crate::manager::{Manager, SummaryStatus};
use crate::state::{display_path, format_absolute_date, repository_name};
use crate::theme;

use super::ManagerWindow;

/// What no answer is drawn as: never a zero, which would read as a count.
const DASH: &str = "\u{2014}";
/// Rows of branches shown at most, like the sidebar's history page.
const MAX_BRANCH_ROWS: usize = 200;
/// Lines of the README shown at most.
const README_LINES: usize = 60;
/// The monospace family of the README block: Menlo on macOS, Consolas elsewhere.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};
/// Width of the columns of the branch and tag tables.
const NAME_WIDTH: f32 = 150.0;
const AUTHOR_WIDTH: f32 = 110.0;
const DATE_WIDTH: f32 = 130.0;
const TARGET_WIDTH: f32 = 70.0;

/// The pane; nothing but a hint when the selection is a group header or the
/// list is empty.
pub(super) fn render(manager: &Manager, cx: &Context<ManagerWindow>) -> Div {
    let Some(entry) = manager.selected_entry() else {
        let hint = if manager.rows().is_empty() {
            "No repository is listed yet."
        } else {
            "Select a repository."
        };
        return pane().child(div().p_4().child(theme::hint(hint)));
    };
    let missing = !entry.path().exists();
    pane()
        .child(header(entry, missing, cx))
        .child(divider())
        .child(body(manager, cx))
}

/// The pane itself: the right half of the window.
fn pane() -> Div {
    div().flex_1().min_w(px(0.0)).flex().flex_col()
}

/// The name, the path and the actions.
fn header(entry: &Entry, missing: bool, cx: &Context<ManagerWindow>) -> Div {
    let name = entry
        .alias()
        .map(str::to_owned)
        .unwrap_or_else(|| repository_name(entry.path()));
    let path = entry.path().to_path_buf();
    let alias = entry.alias().map(str::to_owned);
    let alias_path = path.clone();
    let locate_path = path.clone();
    div()
        .flex_none()
        .w_full()
        .px_4()
        .pt_3()
        .pb_2()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(16.0))
                        .line_height(px(20.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if missing {
                            theme::danger()
                        } else {
                            theme::text()
                        })
                        .child(name),
                )
                .child(theme::button(
                    "manager-open",
                    "Open",
                    true,
                    cx.listener(|view, _, _, cx| view.open_selected(OpenHow::FocusedWindow, cx)),
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(if missing {
                            theme::danger()
                        } else {
                            theme::text_muted()
                        })
                        .child(display_path(entry.path())),
                )
                .when(missing, |this| this.child(theme::caption("not found"))),
        )
        .child(book_facts(entry))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .flex_wrap()
                .child(theme::button(
                    "manager-open-tab",
                    "New Tab",
                    false,
                    cx.listener(|view, _, _, cx| view.open_selected(OpenHow::NewTab, cx)),
                ))
                .child(theme::button(
                    "manager-open-window",
                    "New Window",
                    false,
                    cx.listener(|view, _, _, cx| view.open_selected(OpenHow::NewWindow, cx)),
                ))
                .child(theme::button(
                    "manager-alias",
                    "Alias…",
                    false,
                    cx.listener(move |view, _, window, cx| {
                        view.ask_alias(alias_path.clone(), alias.clone(), window, cx)
                    }),
                ))
                .child(theme::button(
                    "manager-move-to-group",
                    "Move to Group…",
                    false,
                    cx.listener(|view, _, _, cx| view.ask_move_group(cx)),
                ))
                .when(missing, |this| {
                    this.child(theme::button(
                        "manager-locate",
                        "Locate…",
                        false,
                        cx.listener(move |view, _, _, cx| view.locate(locate_path.clone(), cx)),
                    ))
                })
                .child(theme::button(
                    "manager-remove",
                    "Remove from List…",
                    false,
                    cx.listener(move |view, _, _, cx| {
                        view.manager
                            .update(cx, |manager, _| manager.ask_remove(&path))
                    }),
                )),
        )
}

/// What the book knows and Git cannot say: when the repository was added and
/// when it was last opened, as durations from now.
fn book_facts(entry: &Entry) -> Div {
    div()
        .flex_none()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(theme::text_faint())
        .child(book_notes(entry, crate::manager::now()))
}

/// The words of [`book_facts`]: one part per fact the book has, joined by a
/// middle dot. An entry from a file that omitted `added_at` has no such part.
fn book_notes(entry: &Entry, now: u64) -> String {
    let mut parts = Vec::new();
    if let Some(added) = entry.added_at() {
        parts.push(format!("added {}", ago(added, now)));
    }
    parts.push(match entry.last_opened_at() {
        Some(at) => format!("opened {} times, last {}", entry.open_count(), ago(at, now)),
        None => "never opened".to_owned(),
    });
    parts.join(" \u{00b7} ")
}

/// How long ago `at` was, in the unit that reads best. A duration between two
/// moments needs no time zone, so the words are the same on every machine; a
/// moment in the future reads as just now.
fn ago(at: u64, now: u64) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    const MONTH: u64 = 30 * DAY;
    const YEAR: u64 = 365 * DAY;
    let passed = now.saturating_sub(at);
    let (unit, seconds) = if passed < MINUTE {
        return "just now".to_owned();
    } else if passed < HOUR {
        ("minute", MINUTE)
    } else if passed < DAY {
        ("hour", HOUR)
    } else if passed < MONTH {
        ("day", DAY)
    } else if passed < YEAR {
        ("month", MONTH)
    } else {
        ("year", YEAR)
    };
    let count = passed / seconds;
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

/// The summary, in a column of its own that scrolls.
fn body(manager: &Manager, cx: &Context<ManagerWindow>) -> Stateful<Div> {
    let scroll = div()
        .id("manager-detail")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .px_4()
        .py_3()
        .flex()
        .flex_col()
        .gap_2();
    match manager.summary().map(|state| &state.status) {
        Some(SummaryStatus::Loaded(summary)) => scroll.children(sections(summary, cx)),
        Some(SummaryStatus::Loading) => scroll.child(theme::hint("Reading repository…")),
        Some(SummaryStatus::Failed(message)) => scroll
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.0))
                    .line_height(px(15.0))
                    .text_color(theme::danger())
                    .child(format!("Could not read the repository: {message}")),
            )
            .child(theme::button(
                "manager-summary-retry",
                "Retry",
                false,
                cx.listener(|view, _, _, cx| {
                    view.manager.update(cx, |manager, _| manager.refresh_summary());
                    cx.notify();
                }),
            )),
        Some(SummaryStatus::Missing) | None => scroll.child(theme::hint(
            "The folder is not where the book remembers it; Locate… points the entry at its new place.",
        )),
    }
}

/// Everything a loaded summary shows, top to bottom.
fn sections(summary: &RepoSummary, cx: &Context<ManagerWindow>) -> Vec<gpui::AnyElement> {
    let mut sections: Vec<gpui::AnyElement> = Vec::with_capacity(12);
    sections.push(facts(summary).into_any_element());
    sections.push(branch_line(summary).into_any_element());
    sections.extend(remote_line(summary, cx).map(|line| line.into_any_element()));
    sections.push(latest_first(summary).into_any_element());
    sections.push(divider().into_any_element());
    sections.push(branches_section(&summary.branches).into_any_element());
    sections.push(tags_section(&summary.tags).into_any_element());
    if let Some(readme) = &summary.readme {
        sections.push(readme_section(readme).into_any_element());
    }
    sections
}

/// Changed entries, commits and the size of the object store, each a value
/// over its label, with the words that qualify the repository beside them.
fn facts(summary: &RepoSummary) -> Div {
    let cells: [(&'static str, String); 3] = [
        (
            "CHANGED",
            summary
                .changed
                .map(|count| format_count(u64::from(count)))
                .unwrap_or_else(|| DASH.to_owned()),
        ),
        (
            "COMMITS",
            summary
                .commit_count
                .map(format_count)
                .unwrap_or_else(|| DASH.to_owned()),
        ),
        (
            "OBJECTS",
            summary
                .size_bytes
                .map(format_size)
                .unwrap_or_else(|| DASH.to_owned()),
        ),
    ];
    div()
        .flex_none()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_row()
                .items_end()
                .gap_5()
                .children(cells.into_iter().map(|(label, value)| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(theme::caption(label))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .line_height(px(18.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .child(value),
                        )
                })),
        )
        .children(
            notes(summary)
                .into_iter()
                .map(|note| theme::badge(note, theme::text_muted(), theme::chip())),
        )
}

/// The words that say what the counts cannot: a bare repository, a branch
/// with no commit yet, a detached `HEAD`.
fn notes(summary: &RepoSummary) -> Vec<String> {
    let mut notes = Vec::new();
    if summary.is_bare {
        notes.push("bare".to_owned());
    }
    if summary.unborn {
        notes.push("no commits yet".to_owned());
    }
    if let Some(detached) = &summary.detached {
        notes.push(format!("HEAD detached at {}", short(&detached.0)));
    }
    notes
}

/// The branch, where it publishes to and how far it moved from there.
fn branch_line(summary: &RepoSummary) -> Div {
    let mut line = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .flex_wrap();
    match &summary.branch {
        Some(branch) => {
            line = line.child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(16.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::accent())
                    .child(branch.0.clone()),
            );
        }
        None if summary.detached.is_none() => {
            line = line.child(theme::hint("no branch"));
        }
        None => {}
    }
    match &summary.upstream {
        Some(upstream) => {
            line = line.child(
                div()
                    .text_size(px(11.0))
                    .line_height(px(15.0))
                    .text_color(theme::text_muted())
                    .child(format!("{}/{}", upstream.remote, upstream.branch)),
            );
            if upstream.ahead > 0 {
                line = line.child(theme::badge(
                    format!("ahead {}", upstream.ahead),
                    theme::success(),
                    theme::hover(),
                ));
            }
            if upstream.behind > 0 {
                line = line.child(theme::badge(
                    format!("behind {}", upstream.behind),
                    theme::warning(),
                    theme::hover(),
                ));
            }
            if upstream.ahead == 0 && upstream.behind == 0 {
                line = line.child(theme::hint("up to date"));
            }
        }
        None if summary.branch.is_some() => {
            line = line.child(theme::hint("no upstream"));
        }
        None => {}
    }
    line
}

/// The remote: its name, the host and the repository path, and the pages the
/// forge has for it.
fn remote_line(summary: &RepoSummary, cx: &Context<ManagerWindow>) -> Option<Div> {
    let remote = summary.remote.as_ref()?;
    let mut line = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .flex_wrap()
        .child(theme::caption(remote.name.clone()));
    match (&remote.host, &remote.path) {
        (Some(host), Some(path)) => {
            line = line.child(
                div()
                    .text_size(px(11.0))
                    .line_height(px(15.0))
                    .text_color(theme::text())
                    .child(format!("{host} \u{00b7} {path}")),
            );
        }
        _ => {
            line = line.child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(11.0))
                    .line_height(px(15.0))
                    .text_color(theme::text_muted())
                    .child(remote.url.clone()),
            );
        }
    }
    for (label, url) in forge_links(remote.kind, &remote.url) {
        line = line.child(theme::button(
            forge_button_id(label),
            label,
            false,
            cx.listener(move |_, _, _, cx| cx.open_url(&url)),
        ));
    }
    Some(line)
}

/// The id of a forge's button; the labels are a fixed set.
fn forge_button_id(label: &str) -> &'static str {
    match label {
        "Repository" => "manager-forge-repository",
        "Issues" => "manager-forge-issues",
        _ => "manager-forge-pulls",
    }
}

/// The commit `HEAD` points at and the oldest one, each on a line.
fn latest_first(summary: &RepoSummary) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(commit_line("LATEST", summary.latest_commit.as_ref()))
        .child(commit_line("FIRST", summary.first_commit.as_ref()))
}

/// One commit: its label, subject, author, date and short oid.
fn commit_line(label: &'static str, commit: Option<&SummaryCommit>) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(div().flex_none().w(px(44.0)).child(theme::caption(label)))
        .child(match commit {
            Some(commit) => div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .line_height(px(15.0))
                .text_color(theme::text())
                .child(format!(
                    "{} \u{00b7} {} \u{00b7} {}",
                    commit.subject,
                    commit.author,
                    format_absolute_date(&commit.date_iso)
                )),
            None => div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(11.5))
                .line_height(px(15.0))
                .text_color(theme::text_faint())
                .child(DASH.to_owned()),
        })
        .children(commit.map(|commit| {
            div()
                .flex_none()
                .text_size(px(10.5))
                .line_height(px(14.0))
                .text_color(theme::text_faint())
                .child(short(&commit.oid.0))
        }))
}

/// The branches, the current one marked and the remote ones faint.
fn branches_section(branches: &[SummaryBranch]) -> Div {
    let mut section = div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(theme::caption("BRANCHES"));
    if branches.is_empty() {
        return section.child(theme::hint("No branches"));
    }
    section = section.child(table_head([
        ("", 10.0),
        ("BRANCH", NAME_WIDTH),
        ("LAST COMMIT", f32::MAX),
        ("AUTHOR", AUTHOR_WIDTH),
        ("DATE", DATE_WIDTH),
    ]));
    for branch in branches.iter().take(MAX_BRANCH_ROWS) {
        section = section.child(branch_row(branch));
    }
    section
}

fn branch_row(branch: &SummaryBranch) -> Div {
    table_row(vec![
        div()
            .flex_none()
            .w(px(10.0))
            .text_size(px(10.0))
            .text_color(theme::success())
            .child(if branch.is_current { "\u{25cf}" } else { "" })
            .into_any_element(),
        cell(
            &branch.name,
            NAME_WIDTH,
            if branch.is_remote {
                theme::text_faint()
            } else {
                theme::text()
            },
            branch.is_current,
        ),
        cell(&branch.last_subject, f32::MAX, theme::text(), false),
        cell(
            &branch.last_author,
            AUTHOR_WIDTH,
            theme::text_muted(),
            false,
        ),
        cell(
            &format_absolute_date(&branch.last_date_iso),
            DATE_WIDTH,
            theme::text_faint(),
            false,
        ),
    ])
}

/// The tags: name, target and date.
fn tags_section(tags: &[SummaryTag]) -> Div {
    let mut section = div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(theme::caption("TAGS"));
    if tags.is_empty() {
        return section.child(theme::hint("No tags"));
    }
    section = section.child(table_head([
        ("", 10.0),
        ("TAG", NAME_WIDTH),
        ("TARGET", TARGET_WIDTH),
        ("", f32::MAX),
        ("DATE", DATE_WIDTH),
    ]));
    for tag in tags {
        section = section.child(tag_row(tag));
    }
    section
}

fn tag_row(tag: &SummaryTag) -> Div {
    table_row(vec![
        div().flex_none().w(px(10.0)).into_any_element(),
        cell(&tag.name, NAME_WIDTH, theme::text(), false),
        cell(
            &short(&tag.target),
            TARGET_WIDTH,
            theme::text_faint(),
            false,
        ),
        div().flex_1().min_w(px(0.0)).into_any_element(),
        cell(
            &format_absolute_date(&tag.date_iso),
            DATE_WIDTH,
            theme::text_faint(),
            false,
        ),
    ])
}

/// The head of a table: each label over the column its rows put theirs in.
fn table_head(labels: [(&'static str, f32); 5]) -> Div {
    table_row(
        labels
            .into_iter()
            .map(|(label, width)| cell(label, width, theme::text_faint(), false))
            .collect(),
    )
}

/// One line of a table; the cell with no width takes the room that is left.
fn table_row(cells: Vec<gpui::AnyElement>) -> Div {
    div()
        .flex_none()
        .h(px(20.0))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .children(cells)
}

/// A table cell: fixed and cut, or the one that takes the rest of the line.
fn cell(text: &str, width: f32, color: gpui::Hsla, medium: bool) -> gpui::AnyElement {
    let this = if width.is_finite() {
        div().flex_none().w(px(width))
    } else {
        div().flex_1().min_w(px(0.0))
    };
    this.truncate()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(color)
        .when(medium, |this| this.font_weight(FontWeight::MEDIUM))
        .child(text.to_owned())
        .into_any_element()
}

/// The README, as plain text in a block, cut at [`README_LINES`].
fn readme_section(readme: &pitui_git::desktop::summary::Readme) -> Div {
    let lines = readme_lines(&readme.text);
    let cut = lines.len() >= README_LINES || readme.truncated;
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_1()
        .child(theme::caption(format!(
            "README \u{00b7} {}",
            readme.file_name
        )))
        .child(
            div()
                .w_full()
                .p_2()
                .border_1()
                .border_color(theme::border())
                .rounded(px(4.0))
                .bg(theme::panel())
                .flex()
                .flex_col()
                .children(lines.iter().map(|line| {
                    div()
                        .text_size(px(11.0))
                        .line_height(px(16.0))
                        .font_family(MONO)
                        .text_color(theme::text())
                        .child(if line.is_empty() {
                            " ".to_owned()
                        } else {
                            (*line).to_owned()
                        })
                })),
        )
        .when(cut, |this| {
            this.child(theme::hint("showing the first lines"))
        })
}

/// The lines of a README, at most [`README_LINES`], trailing blank ones gone.
fn readme_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.lines().take(README_LINES).collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    lines
}

/// The line between the header and the summary.
fn divider() -> Div {
    div().flex_none().h(px(1.0)).w_full().bg(theme::border())
}

/// The pages a forge has for a repository, from its web URL.
fn forge_links(kind: RemoteKind, url: &str) -> Vec<(&'static str, String)> {
    let Some(base) = https_url(url) else {
        return Vec::new();
    };
    match kind {
        RemoteKind::GitHub | RemoteKind::Bitbucket => vec![
            ("Repository", base.clone()),
            ("Issues", format!("{base}/issues")),
            ("Pull requests", format!("{base}/pulls")),
        ],
        RemoteKind::BitbucketServer => vec![
            ("Repository", base.clone()),
            ("Issues", format!("{base}/issues")),
            ("Pull requests", format!("{base}/pull-requests")),
        ],
        RemoteKind::GitLab => vec![
            ("Repository", base.clone()),
            ("Issues", format!("{base}/-/issues")),
            ("Merge requests", format!("{base}/-/merge_requests")),
        ],
        RemoteKind::Other => vec![("Repository", base)],
    }
}

/// The `https` address of what a remote URL names, or `None` for a local
/// path, a `file://` URL or anything without a repository path: the scp-like
/// `git@host:owner/repo.git`, `ssh://`, `git://` and `https://` all read the
/// same, without the user, the port and the trailing `.git`.
fn https_url(url: &str) -> Option<String> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            if scheme.eq_ignore_ascii_case("file") {
                return None;
            }
            rest.split_once('/')?
        }
        None => {
            // A drive letter before a colon is a Windows path, not a host.
            let (authority, path) = url.split_once(':')?;
            if authority.contains('/') || is_drive_letter(authority) {
                return None;
            }
            (authority, path)
        }
    };
    // The user before the @ and the port after the host are not part of it.
    let host = authority.rsplit('@').next()?.split(':').next()?;
    if host.is_empty() {
        return None;
    }
    let path = path
        .trim_matches('/')
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or(path.trim_matches('/'))
        .trim_end_matches('/');
    if path.is_empty() || path.split('/').any(str::is_empty) {
        return None;
    }
    Some(format!("https://{host}/{path}"))
}

/// Whether `authority` is a Windows drive letter rather than a host.
fn is_drive_letter(authority: &str) -> bool {
    authority.len() == 1 && authority.as_bytes()[0].is_ascii_alphabetic()
}

/// A count with its thousands separated, the way a listing shows it.
fn format_count(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A size in bytes as B, KB, MB or GB, with one decimal under ten.
fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < 10 * KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else if bytes < MB {
        format!("{} KB", bytes / KB)
    } else if bytes < 10 * MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes < GB {
        format!("{} MB", bytes / MB)
    } else if bytes < 10 * GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else {
        format!("{} GB", bytes / GB)
    }
}

/// The first seven characters of an oid, as the listings abbreviate it.
fn short(oid: &str) -> String {
    oid.chars().take(7).collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pitui_git::desktop::summary::RemoteKind;

    use super::{
        ago, book_notes, forge_links, format_count, format_size, https_url, readme_lines, short,
    };
    use crate::config::Book;

    #[test]
    fn every_remote_form_becomes_an_https_address() {
        assert_eq!(
            https_url("git@github.com:owner/repo.git").as_deref(),
            Some("https://github.com/owner/repo")
        );
        assert_eq!(
            https_url("ssh://git@github.com/owner/repo.git").as_deref(),
            Some("https://github.com/owner/repo")
        );
        assert_eq!(
            https_url("ssh://git@github.com:22/owner/repo.git").as_deref(),
            Some("https://github.com/owner/repo")
        );
        assert_eq!(
            https_url("https://github.com/owner/repo").as_deref(),
            Some("https://github.com/owner/repo")
        );
        assert_eq!(
            https_url("https://user@gitlab.com/group/sub/repo.git/").as_deref(),
            Some("https://gitlab.com/group/sub/repo")
        );
        assert_eq!(
            https_url("git://bitbucket.org/owner/repo.git").as_deref(),
            Some("https://bitbucket.org/owner/repo")
        );
    }

    #[test]
    fn a_local_path_names_no_address() {
        assert_eq!(https_url("/srv/git/repo.git"), None);
        assert_eq!(https_url("C:\\src\\repo"), None);
        assert_eq!(https_url("C:/src/repo"), None);
        assert_eq!(https_url("file:///srv/git/repo.git"), None);
        assert_eq!(https_url("https://github.com"), None);
        assert_eq!(https_url(""), None);
    }

    #[test]
    fn the_forges_name_their_pages_their_own_way() {
        let links = forge_links(RemoteKind::GitHub, "git@github.com:o/r.git");
        assert_eq!(
            links,
            [
                ("Repository", "https://github.com/o/r".to_owned()),
                ("Issues", "https://github.com/o/r/issues".to_owned()),
                ("Pull requests", "https://github.com/o/r/pulls".to_owned()),
            ]
        );
        let links = forge_links(RemoteKind::GitLab, "git@gitlab.com:o/r.git");
        assert_eq!(
            links[2],
            (
                "Merge requests",
                "https://gitlab.com/o/r/-/merge_requests".to_owned()
            )
        );
        let links = forge_links(
            RemoteKind::BitbucketServer,
            "https://bb.example.com/o/r.git",
        );
        assert_eq!(
            links[2],
            (
                "Pull requests",
                "https://bb.example.com/o/r/pull-requests".to_owned()
            )
        );
        let links = forge_links(RemoteKind::Other, "https://gitea.example.com/o/r.git");
        assert_eq!(
            links,
            [("Repository", "https://gitea.example.com/o/r".to_owned())]
        );
        assert!(forge_links(RemoteKind::Other, "/srv/repo").is_empty());
    }

    #[test]
    fn sizes_keep_one_decimal_under_ten() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(10 * 1024), "10 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_size(512 * 1024 * 1024), "512 MB");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.0 GB");
        assert_eq!(format_size(10 * 1024 * 1024 * 1024), "10 GB");
    }

    #[test]
    fn counts_show_their_thousands_and_oids_their_first_seven() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(2143), "2,143");
        assert_eq!(format_count(1_234_567), "1,234,567");
        assert_eq!(short("0123456789abcdef"), "0123456");
        assert_eq!(short("abc"), "abc");
    }

    #[test]
    fn the_readme_is_cut_at_sixty_lines_without_the_trailing_blanks() {
        let text: String = (0..70).map(|_| "line\n").collect();
        let lines = readme_lines(&text);
        assert_eq!(lines.len(), 60);
        assert_eq!(readme_lines("a\n\n\nb\n\n"), ["a", "", "", "b"]);
        assert!(readme_lines("").is_empty());
    }

    #[test]
    fn durations_read_in_the_unit_that_fits() {
        let now = 1_700_000_000;
        const DAY: u64 = 86_400;
        assert_eq!(ago(now, now), "just now");
        assert_eq!(ago(now + 5, now), "just now");
        assert_eq!(ago(now - 59, now), "just now");
        assert_eq!(ago(now - 60, now), "1 minute ago");
        assert_eq!(ago(now - 5 * 60, now), "5 minutes ago");
        assert_eq!(ago(now - 3 * 3600, now), "3 hours ago");
        assert_eq!(ago(now - 2 * DAY, now), "2 days ago");
        assert_eq!(ago(now - 45 * DAY, now), "1 month ago");
        assert_eq!(ago(now - 400 * DAY, now), "1 year ago");
        assert_eq!(ago(now - 3 * 365 * DAY, now), "3 years ago");
    }

    #[test]
    fn the_book_says_when_the_repository_was_added_and_last_opened() {
        let mut book = Book::default();
        book.open("/src/kit", 1_700_000_000);
        book.open("/src/kit", 1_700_003_600);
        let kit = book.get(Path::new("/src/kit")).unwrap();
        assert_eq!(
            book_notes(kit, 1_700_003_600),
            "added 1 hour ago \u{00b7} opened 2 times, last just now"
        );
        // An entry from a file that has neither date was never opened, and
        // says nothing about when it was added.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(
            &path,
            r#"{"schema_version": 1, "repositories": [{"path": "/src/old"}]}"#,
        )
        .unwrap();
        let outcome = crate::config::load_from(&path);
        let old = outcome.book.get(Path::new("/src/old")).unwrap();
        assert_eq!(book_notes(old, 1_700_003_600), "never opened");
    }
}
