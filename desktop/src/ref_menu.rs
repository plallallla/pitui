//! The menu a ref row of the sidebar opens on a right click (Control-click on
//! macOS arrives as one): the commands that fit the kind of ref — a local
//! branch, a remote-tracking branch, a tag or a stash entry — from the
//! frequent to the rare, each enabled only where Git would take it. The menu
//! is an overlay over the whole window at the pointer, closing on a press
//! anywhere outside it.
//!
//! Merging and rebasing arrived with theirs; pull requests still wait, and
//! the menu lists a command only once its Git side exists.

use std::path::PathBuf;

use gpui::{Context, Div, MouseDownEvent, Pixels, Point, Stateful, div, prelude::*, px};
use pitui_core::CommitHash;
use pitui_git::desktop::ref_ops::Track;

use crate::pick_dialogs::ChosenCommit;
use crate::state::{Session, display_path};
use crate::sync_dialogs::remote_of;
use crate::theme;
use crate::workspace::Workspace;

/// Width of the menu.
const MENU_WIDTH: f32 = 260.0;

/// The ref a menu is about, with what decides its commands.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuTarget {
    pub full_ref: String,
    pub kind: MenuKind,
}

/// What sort of ref the menu is about.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuKind {
    /// A local branch: `name` is short, `worktree` the worktree that has it
    /// checked out, this one included.
    Local {
        name: String,
        is_current: bool,
        upstream: Option<String>,
        /// The branch against its upstream, as the last fetch left it: what
        /// decides whether a fast-forward would do anything.
        track: Track,
        worktree: Option<PathBuf>,
    },
    /// A remote-tracking branch, `origin/main`.
    Remote {
        name: String,
    },
    Tag {
        name: String,
    },
    /// A stash entry: identified by its commit, since a stash made elsewhere
    /// moves every number; `label` is its selector as last listed,
    /// `stash@{2}`, shown as the menu's caption.
    Stash {
        oid: CommitHash,
        label: String,
    },
    /// The Stash menu of the toolbar: the whole list. `has_changes` is
    /// whether the working tree holds anything, `marked` whether files are
    /// marked for a partial stash, `show` whether the entries are in the
    /// history, `count` how many there are.
    Stashes {
        has_changes: bool,
        marked: bool,
        show: bool,
        count: usize,
    },
    /// A commit of the history, or one the reflog names, as `short` and
    /// `subject` say; `is_head` while it is where HEAD is. `commits` are the
    /// rows a cherry-pick or a revert would take — this one, or the range
    /// selected when it lies in it — oldest first. `present` is false for a
    /// reflog entry whose object Git no longer has.
    Commit {
        oid: CommitHash,
        short: String,
        subject: String,
        is_head: bool,
        commits: Vec<ChosenCommit>,
        present: bool,
    },
}

/// One command of the menu.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem {
    pub id: MenuId,
    pub label: String,
    /// Why the command is greyed, when it is.
    pub reason: Option<&'static str>,
    /// Drawn as a danger: the command deletes something.
    pub danger: bool,
}

/// What a menu row asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuId {
    Checkout,
    /// Open the worktree that has the branch checked out, in a new tab.
    OpenWorktree,
    Rename,
    SetUpstream,
    UnsetUpstream,
    /// Move the branch to its upstream, when it is only behind; the branch
    /// is not checked out for it.
    FastForward,
    /// The push dialog, on this branch alone — or on the tag the menu is about.
    Push,
    /// The merge dialog, with the ref as the source of the merge.
    Merge,
    /// The rebase dialog, with the ref as the one to rebase onto.
    Rebase,
    /// Delete local branches, or the remote-tracking ref alone.
    Delete,
    NewBranch,
    NewTag,
    TagDetails,
    /// Apply the stash entry, keeping it.
    StashApply,
    /// Apply the stash entry and drop it.
    StashPop,
    StashExport,
    StashCopy,
    /// The save dialog over the whole working tree.
    StashSave,
    /// The save dialog over the marked files alone.
    StashSaveMarked,
    /// Whether the entries sit in the history; the list is asked for again.
    ToggleStashes,
    /// The delete dialog over every entry.
    StashDeleteAll,
    /// The pick dialog, with this commit or the selected range as the
    /// sequence.
    CherryPick,
    /// The revert dialog, with this commit or the selected range.
    Revert,
    /// The reset dialog, with this commit as the target.
    Reset,
    /// The interactive rebase of the current branch from this commit: the
    /// commits after it, this one left where it is.
    RebaseFrom,
    /// The interactive rebase with the commit's message to edit.
    Reword,
    /// The interactive rebase with the commits folded into the first of them,
    /// or one into the commit before it.
    Squash,
    /// As [`Self::Squash`], keeping the first commit's message.
    Fixup,
    /// The interactive rebase with the commits dropped.
    Drop,
    /// Start a bisect with this commit marked bad.
    BisectStart,
    /// Mark this commit good, bad or skipped in the bisect in progress.
    BisectGood,
    BisectBad,
    BisectSkip,
}

impl MenuId {
    fn item(self, label: impl Into<String>) -> MenuItem {
        MenuItem {
            id: self,
            label: label.into(),
            reason: None,
            danger: false,
        }
    }
}

impl MenuItem {
    fn greyed(mut self, reason: &'static str) -> Self {
        self.reason = Some(reason);
        self
    }

    fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    /// Whether the row takes a click.
    pub fn enabled(&self) -> bool {
        self.reason.is_none()
    }
}

const CURRENT: &str = "the current branch";
const ELSEWHERE: &str = "checked out in another worktree";
const UP_TO_DATE: &str = "up to date";
const NO_STASHES: &str = "no stashes";
/// Merging the branch into itself moves nothing, and neither does rebasing
/// onto it.
const ALREADY_CURRENT: &str = "already the current branch";
/// A merge, a rebase, a pick or a reset would stack on the operation Git has
/// in progress, or on the unmerged paths one left.
const IN_PROGRESS: &str = "finish the operation in progress first";
/// A reflog entry whose object is gone: nothing can be done with it.
const GONE: &str = "object no longer exists";
/// Cherry-picking the commit HEAD is does nothing but stop on an empty pick.
const ALREADY_HEAD: &str = "already the current commit";
/// An interactive rebase from the commit HEAD is replays nothing.
const NOTHING_AFTER_HEAD: &str = "no commit after it";
/// One message is edited at a time; a range folds or drops instead.
const ONE_COMMIT: &str = "select one commit";
/// A bisect is in progress: the rewrites wait for it to end, since they
/// would move the commits it is asking about.
const BISECTING: &str = "end the bisect first";

/// The commands for the ref, frequent first; the ones Git would refuse are
/// listed greyed with the reason, so the menu never hides why. The session
/// tells whether an operation is in progress, which holds the merge and
/// rebase rows off whatever the ref, and whether a bisect is running, which
/// changes what a commit's rows offer.
pub fn menu_items(target: &MenuTarget, session: Option<&Session>) -> Vec<MenuItem> {
    commands(
        target,
        session
            .is_some_and(|session| session.ongoing().is_some() || !session.conflicts().is_empty()),
        session.is_some_and(|session| session.bisect().is_some()),
    )
}

/// The commands for the ref with whether an operation is in progress or has
/// left unmerged paths — both a merge and a rebase would stack on it, so the
/// rows wait for it to finish — and whether a bisect is running.
fn commands(target: &MenuTarget, busy: bool, bisect: bool) -> Vec<MenuItem> {
    match &target.kind {
        MenuKind::Local {
            name,
            is_current,
            upstream,
            track,
            worktree,
        } => {
            let mut items = Vec::new();
            // A branch another worktree has cannot be checked out here; the
            // way to it is that worktree.
            if worktree.is_some() && !is_current {
                if let Some(path) = worktree {
                    items.push(
                        MenuId::OpenWorktree.item(format!("Open worktree {}", display_path(path))),
                    );
                }
            } else {
                items.push(
                    MenuId::Checkout
                        .item(format!("Checkout {name}"))
                        .greyed_if(*is_current, CURRENT),
                );
            }
            items.push(MenuId::Rename.item("Rename\u{2026}"));
            items.push(MenuId::SetUpstream.item("Set upstream\u{2026}"));
            if upstream.is_some() {
                items.push(MenuId::UnsetUpstream.item("Unset upstream"));
            }
            // The fast-forward needs an upstream with something to pull; a
            // push is offered whatever the counts, since the dialog shows what
            // Git would do before anything moves.
            let tracking = upstream
                .as_deref()
                .and_then(|upstream| remote_of(Some(upstream)))
                .unwrap_or_else(|| "origin".to_string());
            let fast_forward =
                MenuId::FastForward.item(format!("Fast-forward to {tracking}/{name}"));
            items.push(if upstream.is_none() {
                fast_forward.greyed("no upstream")
            } else {
                match track {
                    Track::Behind(_) => fast_forward,
                    Track::UpToDate => fast_forward.greyed(UP_TO_DATE),
                    Track::Ahead(_) => fast_forward.greyed("nothing to pull"),
                    Track::Diverged { .. } => fast_forward.greyed("diverged; merge or rebase"),
                    Track::Gone => fast_forward.greyed("upstream is gone"),
                    Track::None => fast_forward.greyed("no upstream"),
                }
            });
            items.push(MenuId::Push.item(format!("Push to {tracking}\u{2026}")));
            // Merging the branch into itself moves nothing, and neither does
            // rebasing onto it; an operation in progress holds both off
            // whatever the ref is.
            let held = busy || *is_current;
            let reason = if busy { IN_PROGRESS } else { ALREADY_CURRENT };
            for (id, label) in [
                (MenuId::Merge, "Merge into current branch\u{2026}"),
                (MenuId::Rebase, "Rebase current branch onto this\u{2026}"),
            ] {
                items.push(id.item(label).greyed_if(held, reason));
            }
            items.push(MenuId::NewBranch.item(format!("New branch from {name}\u{2026}")));
            items.push(MenuId::NewTag.item(format!("New tag at {name}\u{2026}")));
            let delete = MenuId::Delete.item("Delete").danger();
            items.push(match (*is_current, worktree) {
                (true, _) => delete.greyed(CURRENT),
                (false, Some(_)) => delete.greyed(ELSEWHERE),
                _ => delete,
            });
            items
        }
        MenuKind::Remote { name } => vec![
            MenuId::Checkout.item(format!("Checkout {name}")),
            MenuId::Merge
                .item("Merge into current branch\u{2026}")
                .greyed_if(busy, IN_PROGRESS),
            MenuId::Rebase
                .item("Rebase current branch onto this\u{2026}")
                .greyed_if(busy, IN_PROGRESS),
            MenuId::NewBranch.item(format!("New branch from {name}\u{2026}")),
            // Only the local copy that tracks the remote goes; the branch on
            // the remote is another package's command, with its own question.
            MenuId::Delete.item("Remove tracking ref").danger(),
        ],
        MenuKind::Tag { name } => vec![
            MenuId::TagDetails.item("Tag details\u{2026}"),
            MenuId::Checkout.item(format!("Checkout {name} (detached)")),
            MenuId::Merge
                .item("Merge into current branch\u{2026}")
                .greyed_if(busy, IN_PROGRESS),
            MenuId::Rebase
                .item("Rebase current branch onto this\u{2026}")
                .greyed_if(busy, IN_PROGRESS),
            MenuId::NewBranch.item(format!("New branch from {name}\u{2026}")),
            MenuId::Push.item("Push tag\u{2026}"),
            MenuId::Delete.item("Delete").danger(),
        ],
        // Every entry takes every command: Git refuses an apply that would
        // overwrite local changes, and the failure lands as the message that
        // keeps the entry.
        MenuKind::Stash { .. } => vec![
            MenuId::StashApply.item("Apply"),
            MenuId::StashPop.item("Pop"),
            MenuId::Rename.item("Rename\u{2026}"),
            MenuId::StashExport.item("Export patch\u{2026}"),
            MenuId::StashCopy.item("Copy patch"),
            MenuId::Delete.item("Delete stash").danger(),
        ],
        MenuKind::Commit {
            short,
            is_head,
            commits,
            present,
            ..
        } => {
            // An object Git no longer has holds every row off; so does an
            // operation in progress, for what would stack on it. Cherry-picking
            // the commit HEAD is would only stop on an empty pick.
            let gone = (!present).then_some(GONE);
            let held = gone.or(busy.then_some(if bisect { BISECTING } else { IN_PROGRESS }));
            let count = commits.len();
            let caption = match count {
                1 => short.clone(),
                count => format!("{count} commits"),
            };
            let pick = MenuId::CherryPick.item(format!("Cherry-pick {caption}\u{2026}"));
            let pick = match held {
                Some(reason) => pick.greyed(reason),
                None if *is_head && count == 1 => pick.greyed(ALREADY_HEAD),
                None => pick,
            };
            let revert = MenuId::Revert.item(format!("Revert {caption}\u{2026}"));
            let revert = match held {
                Some(reason) => revert.greyed(reason),
                None => revert,
            };
            let reset = MenuId::Reset
                .item(format!("Reset current branch to {short}\u{2026}"))
                .danger();
            let reset = match held {
                Some(reason) => reset.greyed(reason),
                None => reset,
            };
            // The quick rewrites open the interactive rebase with the edit
            // made, to be looked over before anything runs. A rebase from
            // the commit HEAD is has nothing to replay.
            let rebase_from = MenuId::RebaseFrom.item("Interactive rebase from here\u{2026}");
            let rebase_from = match held {
                Some(reason) => rebase_from.greyed(reason),
                None if *is_head => rebase_from.greyed(NOTHING_AFTER_HEAD),
                None => rebase_from,
            };
            let fold = |id: MenuId, verb: &str| {
                let label = match count {
                    1 => format!("{verb} into previous commit\u{2026}"),
                    count => format!("{verb} {count} commits\u{2026}"),
                };
                match held {
                    Some(reason) => id.item(label).greyed(reason),
                    None => id.item(label),
                }
            };
            let reword = MenuId::Reword.item("Edit message\u{2026}");
            let reword = match held {
                Some(reason) => reword.greyed(reason),
                None if count > 1 => reword.greyed(ONE_COMMIT),
                None => reword,
            };
            let drop = MenuId::Drop
                .item(match count {
                    1 => "Delete commit\u{2026}".to_string(),
                    count => format!("Delete {count} commits\u{2026}"),
                })
                .danger();
            let drop = match held {
                Some(reason) => drop.greyed(reason),
                None => drop,
            };
            // A bisect runs beside nothing else, so none starts under an
            // operation; its marks are offered for the commit clicked, whatever
            // Git has checked out, and only while the bisect runs.
            let bisect_rows: Vec<MenuItem> = if bisect {
                [
                    (MenuId::BisectGood, "good"),
                    (MenuId::BisectBad, "bad"),
                    (MenuId::BisectSkip, "skipped"),
                ]
                .into_iter()
                .map(|(id, verb)| {
                    let item = id.item(format!("Mark {short} {verb}"));
                    match gone {
                        Some(reason) => item.greyed(reason),
                        None => item,
                    }
                })
                .collect()
            } else {
                let start = MenuId::BisectStart.item(format!("Start bisect, mark {short} bad"));
                vec![match held {
                    Some(reason) => start.greyed(reason),
                    None => start,
                }]
            };
            let mut items = vec![
                pick,
                revert,
                reset,
                rebase_from,
                reword,
                fold(MenuId::Squash, "Squash"),
                fold(MenuId::Fixup, "Fixup"),
                drop,
                MenuId::NewBranch
                    .item(format!("New branch from {short}\u{2026}"))
                    .greyed_if(gone.is_some(), GONE),
                MenuId::NewTag
                    .item(format!("New tag at {short}\u{2026}"))
                    .greyed_if(gone.is_some(), GONE),
            ];
            items.extend(bisect_rows);
            items
        }
        MenuKind::Stashes {
            has_changes,
            marked,
            show,
            count,
        } => {
            let nothing = (*count == 0).then_some(NO_STASHES);
            vec![
                MenuId::StashSave
                    .item("Stash All Changes\u{2026}")
                    .greyed_if(!has_changes, "nothing to stash"),
                MenuId::StashSaveMarked
                    .item("Stash Marked Files\u{2026}")
                    .greyed_if(!marked, "no files marked"),
                MenuId::ToggleStashes
                    .item(if *show {
                        "Hide Stashes in History"
                    } else {
                        "Show Stashes in History"
                    })
                    .greyed_if(nothing.is_some(), NO_STASHES),
                MenuId::StashDeleteAll
                    .item("Delete All Stashes\u{2026}")
                    .greyed_if(nothing.is_some(), NO_STASHES)
                    .danger(),
            ]
        }
    }
}

impl MenuItem {
    fn greyed_if(self, greyed: bool, reason: &'static str) -> Self {
        if greyed { self.greyed(reason) } else { self }
    }
}

/// The menu while one is open: the ref it is about and where the pointer
/// opened it, in window coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct RefMenu {
    pub target: MenuTarget,
    pub at: Point<Pixels>,
}

/// The menu over the window: a backdrop that takes every press outside the
/// menu and closes it, and the menu itself at the pointer, kept inside the
/// window's right edge.
pub(crate) fn render_ref_menu(
    view: &Workspace,
    window: &gpui::Window,
    cx: &Context<Workspace>,
) -> Option<Stateful<Div>> {
    let menu = view.ref_menu()?;
    let items = menu_items(&menu.target, view.session(cx));
    let rows: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(index, item)| row(("ref-menu-item", index), item, cx))
        .collect();
    // The menu is `MENU_WIDTH` wide; where the pointer is nearer the right
    // edge than that, it opens to the left of the pointer.
    let width = f32::from(window.bounds().size.width);
    let left = f32::from(menu.at.x).min((width - MENU_WIDTH - 8.0).max(0.0));
    Some(
        div()
            .id("ref-menu-backdrop")
            .absolute()
            .size_full()
            .occlude()
            .child(
                div()
                    .id("ref-menu")
                    .absolute()
                    .left(px(left))
                    .top(menu.at.y)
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
                    .on_mouse_down_out(cx.listener(
                        |view: &mut Workspace, _: &MouseDownEvent, _, cx| view.close_ref_menu(cx),
                    ))
                    .child(
                        theme::caption(menu.target.full_ref.clone())
                            .px_2()
                            .pt_1()
                            .pb_0p5()
                            .truncate(),
                    )
                    .children(rows),
            ),
    )
}

/// One command: its label, or the reason it is greyed.
fn row(id: (&'static str, usize), item: &MenuItem, cx: &Context<Workspace>) -> Stateful<Div> {
    let command = item.id;
    let tone = if item.reason.is_some() {
        theme::text_faint()
    } else if item.danger {
        theme::danger()
    } else {
        theme::text()
    };
    let reason = item.reason;
    div()
        .id(id)
        .h(px(22.0))
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .flex_none()
        .rounded(px(4.0))
        .cursor_pointer()
        .when(item.enabled(), |this| {
            this.hover(|style| style.bg(theme::hover())).on_click(
                cx.listener(move |view, _, window, cx| view.choose_ref_menu(command, window, cx)),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.5))
                .text_color(tone)
                .child(item.label.clone()),
        )
        .children(reason.map(|reason| {
            div()
                .flex_none()
                .text_size(px(10.0))
                .text_color(theme::text_faint())
                .child(reason)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(
        name: &str,
        is_current: bool,
        upstream: Option<&str>,
        worktree: Option<&str>,
    ) -> MenuTarget {
        tracked(name, is_current, upstream, Track::UpToDate, worktree)
    }

    fn tracked(
        name: &str,
        is_current: bool,
        upstream: Option<&str>,
        track: Track,
        worktree: Option<&str>,
    ) -> MenuTarget {
        MenuTarget {
            full_ref: format!("refs/heads/{name}"),
            kind: MenuKind::Local {
                name: name.to_string(),
                is_current,
                upstream: upstream.map(str::to_string),
                track,
                worktree: worktree.map(PathBuf::from),
            },
        }
    }

    fn ids(target: &MenuTarget) -> Vec<(MenuId, bool)> {
        menu_items(target, None)
            .into_iter()
            .map(|item| (item.id, item.enabled()))
            .collect()
    }

    #[test]
    fn another_local_branch_is_checked_out_renamed_and_deleted() {
        let target = local(
            "feature/x",
            false,
            Some("refs/remotes/origin/feature/x"),
            None,
        );
        assert_eq!(
            ids(&target),
            [
                (MenuId::Checkout, true),
                (MenuId::Rename, true),
                (MenuId::SetUpstream, true),
                (MenuId::UnsetUpstream, true),
                // Up to date: nothing for a fast-forward to do.
                (MenuId::FastForward, false),
                (MenuId::Push, true),
                (MenuId::Merge, true),
                (MenuId::Rebase, true),
                (MenuId::NewBranch, true),
                (MenuId::NewTag, true),
                (MenuId::Delete, true)
            ]
        );
        let items = menu_items(&target, None);
        assert_eq!(items[0].label, "Checkout feature/x");
        assert_eq!(items[4].label, "Fast-forward to origin/feature/x");
        assert_eq!(items[4].reason, Some(UP_TO_DATE));
        assert_eq!(items[5].label, "Push to origin\u{2026}");
        assert_eq!(items[6].label, "Merge into current branch\u{2026}");
        assert_eq!(items[7].label, "Rebase current branch onto this\u{2026}");
        assert_eq!(items[6].reason, None);
        assert_eq!(items[7].reason, None);
        assert!(items[10].danger);
        assert_eq!(items[10].reason, None);
    }

    #[test]
    fn a_branch_that_is_only_behind_fast_forwards_and_one_without_an_upstream_does_not() {
        let behind = tracked(
            "main",
            true,
            Some("refs/remotes/origin/main"),
            Track::Behind(2),
            None,
        );
        assert_eq!(
            menu_items(&behind, None)
                .iter()
                .find(|item| item.id == MenuId::FastForward),
            Some(&MenuId::FastForward.item("Fast-forward to origin/main"))
        );
        for (track, reason) in [
            (
                Track::Diverged {
                    ahead: 1,
                    behind: 1,
                },
                "diverged; merge or rebase",
            ),
            (Track::Ahead(1), "nothing to pull"),
            (Track::Gone, "upstream is gone"),
        ] {
            let target = tracked("main", true, Some("refs/remotes/origin/main"), track, None);
            let item = menu_items(&target, None)
                .into_iter()
                .find(|item| item.id == MenuId::FastForward)
                .expect("listed");
            assert_eq!(item.reason, Some(reason));
        }
        // Without an upstream there is no UnsetUpstream row, and whatever the
        // session counts, nothing names a branch to fast-forward to.
        let loose = local("main", true, None, None);
        let items = menu_items(&loose, None);
        assert_eq!(items[3].label, "Fast-forward to origin/main");
        assert_eq!(items[3].reason, Some("no upstream"));
        assert_eq!(items[4].label, "Push to origin\u{2026}");
        assert_eq!(items[4].reason, None);
    }

    #[test]
    fn a_tag_is_pushed_from_its_menu() {
        let target = MenuTarget {
            full_ref: "refs/tags/v1".to_string(),
            kind: MenuKind::Tag {
                name: "v1".to_string(),
            },
        };
        let ids: Vec<MenuId> = menu_items(&target, None)
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(
            ids,
            [
                MenuId::TagDetails,
                MenuId::Checkout,
                MenuId::Merge,
                MenuId::Rebase,
                MenuId::NewBranch,
                MenuId::Push,
                MenuId::Delete
            ]
        );
    }

    #[test]
    fn the_current_branch_is_never_checked_out_or_deleted() {
        let target = local("main", true, None, Some("/repos/kit"));
        let items = menu_items(&target, None);
        assert_eq!(items[0].id, MenuId::Checkout);
        assert_eq!(items[0].reason, Some(CURRENT));
        assert!(!items[0].enabled());
        // Its own merge and rebase would move nothing.
        let merge = items.iter().find(|item| item.id == MenuId::Merge);
        assert_eq!(merge.map(|item| item.reason), Some(Some(ALREADY_CURRENT)));
        let rebase = items.iter().find(|item| item.id == MenuId::Rebase);
        assert_eq!(rebase.map(|item| item.reason), Some(Some(ALREADY_CURRENT)));
        // This worktree is where it is checked out: no way to it is offered.
        assert!(!items.iter().any(|item| item.id == MenuId::OpenWorktree));
        assert!(!items.iter().any(|item| item.id == MenuId::UnsetUpstream));
        let delete = items.last().expect("delete is last");
        assert_eq!(delete.reason, Some(CURRENT));
        assert!(delete.danger);
    }

    #[test]
    fn a_branch_in_another_worktree_offers_that_worktree_instead() {
        let target = local("feature", false, None, Some("/repos/kit-feature"));
        let items = menu_items(&target, None);
        assert!(!items.iter().any(|item| item.id == MenuId::Checkout));
        assert_eq!(items[0].id, MenuId::OpenWorktree);
        assert_eq!(items[0].label, "Open worktree /repos/kit-feature");
        assert!(items[0].enabled());
        // Merging it in reads the ref, so the row stays on offer even though
        // the checkout is elsewhere.
        let merge = items.iter().find(|item| item.id == MenuId::Merge);
        assert_eq!(merge.map(|item| item.enabled()), Some(true));
        let delete = items.last().expect("delete is last");
        assert_eq!(delete.reason, Some(ELSEWHERE));
    }

    #[test]
    fn a_remote_branch_is_checked_out_and_its_tracking_ref_removed() {
        let target = MenuTarget {
            full_ref: "refs/remotes/origin/main".to_string(),
            kind: MenuKind::Remote {
                name: "origin/main".to_string(),
            },
        };
        let items = menu_items(&target, None);
        assert_eq!(
            items
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            [
                "Checkout origin/main",
                "Merge into current branch\u{2026}",
                "Rebase current branch onto this\u{2026}",
                "New branch from origin/main\u{2026}",
                "Remove tracking ref"
            ]
        );
        assert!(items.iter().all(|item| item.enabled()));
        assert!(items[4].danger);
    }

    #[test]
    fn a_stash_entry_is_applied_popped_renamed_exported_and_deleted() {
        let target = MenuTarget {
            full_ref: "stash@{1}".to_string(),
            kind: MenuKind::Stash {
                oid: CommitHash("0123456789abcdef0123456789abcdef01234567".to_string()),
                label: "stash@{1}".to_string(),
            },
        };
        assert_eq!(
            ids(&target),
            [
                (MenuId::StashApply, true),
                (MenuId::StashPop, true),
                (MenuId::Rename, true),
                (MenuId::StashExport, true),
                (MenuId::StashCopy, true),
                (MenuId::Delete, true)
            ]
        );
        let items = menu_items(&target, None);
        assert_eq!(items[1].label, "Pop");
        assert_eq!(items[5].label, "Delete stash");
        assert!(items[5].danger);
        // An entry is applied, not merged: no merge or rebase is offered.
        assert!(!items.iter().any(|item| item.id == MenuId::Merge));
        assert!(!items.iter().any(|item| item.id == MenuId::Rebase));
    }

    #[test]
    fn the_stash_menu_saves_whole_or_marked_and_greys_what_has_nothing_to_do() {
        let list = |has_changes: bool, marked: bool, show: bool, count: usize| MenuTarget {
            full_ref: "Stashes".to_string(),
            kind: MenuKind::Stashes {
                has_changes,
                marked,
                show,
                count,
            },
        };
        let full = list(true, true, true, 2);
        assert_eq!(
            ids(&full),
            [
                (MenuId::StashSave, true),
                (MenuId::StashSaveMarked, true),
                (MenuId::ToggleStashes, true),
                (MenuId::StashDeleteAll, true)
            ]
        );
        let items = menu_items(&full, None);
        assert_eq!(items[0].label, "Stash All Changes\u{2026}");
        assert_eq!(items[1].label, "Stash Marked Files\u{2026}");
        assert_eq!(items[2].label, "Hide Stashes in History");
        assert_eq!(items[3].label, "Delete All Stashes\u{2026}");
        assert!(items[3].danger);
        // The list has no ref to name as a source or an onto.
        assert!(!items.iter().any(|item| item.id == MenuId::Merge));
        assert!(!items.iter().any(|item| item.id == MenuId::Rebase));

        let empty = list(false, false, false, 0);
        assert_eq!(
            ids(&empty),
            [
                (MenuId::StashSave, false),
                (MenuId::StashSaveMarked, false),
                (MenuId::ToggleStashes, false),
                (MenuId::StashDeleteAll, false)
            ]
        );
        let items = menu_items(&empty, None);
        assert_eq!(items[0].reason, Some("nothing to stash"));
        assert_eq!(items[1].reason, Some("no files marked"));
        assert_eq!(items[2].reason, Some(NO_STASHES));
        assert_eq!(items[2].label, "Show Stashes in History");
        assert_eq!(items[3].reason, Some(NO_STASHES));
    }

    #[test]
    fn a_tag_has_its_details_a_detached_checkout_and_a_delete() {
        let target = MenuTarget {
            full_ref: "refs/tags/v1".to_string(),
            kind: MenuKind::Tag {
                name: "v1".to_string(),
            },
        };
        assert_eq!(
            ids(&target),
            [
                (MenuId::TagDetails, true),
                (MenuId::Checkout, true),
                (MenuId::Merge, true),
                (MenuId::Rebase, true),
                (MenuId::NewBranch, true),
                (MenuId::Push, true),
                (MenuId::Delete, true)
            ]
        );
    }

    #[test]
    fn an_operation_in_progress_greys_the_merge_and_rebase_of_every_ref() {
        let remote = MenuTarget {
            full_ref: "refs/remotes/origin/main".to_string(),
            kind: MenuKind::Remote {
                name: "origin/main".to_string(),
            },
        };
        let tag = MenuTarget {
            full_ref: "refs/tags/v1".to_string(),
            kind: MenuKind::Tag {
                name: "v1".to_string(),
            },
        };
        for target in [&remote, &tag] {
            for id in [MenuId::Merge, MenuId::Rebase] {
                let item = commands(target, true, false)
                    .into_iter()
                    .find(|item| item.id == id)
                    .expect("the row is listed");
                assert_eq!(item.reason, Some(IN_PROGRESS));
                // Without the operation the same rows are on offer again.
                let item = menu_items(target, None)
                    .into_iter()
                    .find(|item| item.id == id)
                    .expect("the row is listed");
                assert_eq!(item.reason, None);
            }
        }
        // A repository open with nothing of its own in flight leaves the rows
        // on offer too.
        let session = Session::initial(PathBuf::from("/repo/kit"));
        let item = menu_items(&remote, Some(&session))
            .into_iter()
            .find(|item| item.id == MenuId::Merge)
            .expect("the row is listed");
        assert_eq!(item.reason, None);
        // On the current branch the operation outranks the branch itself as
        // the reason: the merge would wait for it either way.
        let current = local("main", true, None, None);
        let item = commands(&current, true, false)
            .into_iter()
            .find(|item| item.id == MenuId::Merge)
            .expect("the row is listed");
        assert_eq!(item.reason, Some(IN_PROGRESS));
        let item = commands(&current, true, false)
            .into_iter()
            .find(|item| item.id == MenuId::Rebase)
            .expect("the row is listed");
        assert_eq!(item.reason, Some(IN_PROGRESS));
    }

    fn commit(short: &str, is_head: bool, count: usize, present: bool) -> MenuTarget {
        let commits: Vec<ChosenCommit> = (0..count)
            .map(|at| ChosenCommit {
                oid: CommitHash(format!("{at:040}")),
                short: format!("{short}{at}"),
                subject: format!("Subject {at}"),
            })
            .collect();
        MenuTarget {
            full_ref: format!("{short} Subject 0"),
            kind: MenuKind::Commit {
                oid: CommitHash("0".repeat(40)),
                short: short.to_string(),
                subject: "Subject 0".to_string(),
                is_head,
                commits,
                present,
            },
        }
    }

    #[test]
    fn a_commit_is_picked_reverted_and_reset_to() {
        let target = commit("abc12345", false, 1, true);
        let items = menu_items(&target, None);
        let ids: Vec<MenuId> = items.iter().map(|item| item.id).collect();
        assert_eq!(
            ids,
            [
                MenuId::CherryPick,
                MenuId::Revert,
                MenuId::Reset,
                MenuId::RebaseFrom,
                MenuId::Reword,
                MenuId::Squash,
                MenuId::Fixup,
                MenuId::Drop,
                MenuId::NewBranch,
                MenuId::NewTag,
                MenuId::BisectStart,
            ]
        );
        assert_eq!(items[0].label, "Cherry-pick abc12345\u{2026}");
        assert_eq!(items[1].label, "Revert abc12345\u{2026}");
        assert_eq!(items[2].label, "Reset current branch to abc12345\u{2026}");
        assert!(items[2].danger);
        assert_eq!(items[3].label, "Interactive rebase from here\u{2026}");
        assert_eq!(items[4].label, "Edit message\u{2026}");
        assert_eq!(items[5].label, "Squash into previous commit\u{2026}");
        assert_eq!(items[6].label, "Fixup into previous commit\u{2026}");
        assert_eq!(items[7].label, "Delete commit\u{2026}");
        assert!(items[7].danger);
        assert_eq!(items[8].label, "New branch from abc12345\u{2026}");
        assert_eq!(items[9].label, "New tag at abc12345\u{2026}");
        assert_eq!(items[10].label, "Start bisect, mark abc12345 bad");
        assert!(items.iter().all(|item| item.enabled()));
    }

    #[test]
    fn a_quick_rewrite_names_its_count_and_the_bisect_rows_follow_the_bisect() {
        let target = commit("abc12345", false, 3, true);
        let items = menu_items(&target, None);
        let row = |id: MenuId| {
            items
                .iter()
                .find(|item| item.id == id)
                .expect("the row is listed")
        };
        assert_eq!(row(MenuId::Reword).label, "Edit message\u{2026}");
        assert_eq!(row(MenuId::Reword).reason, Some(ONE_COMMIT));
        assert_eq!(row(MenuId::Squash).label, "Squash 3 commits\u{2026}");
        assert_eq!(row(MenuId::Fixup).label, "Fixup 3 commits\u{2026}");
        assert_eq!(row(MenuId::Drop).label, "Delete 3 commits\u{2026}");
        assert!(row(MenuId::Drop).danger);
        // The commit HEAD is has nothing after it to rebase; the other
        // rewrites still apply to it.
        let head = commit("abc12345", true, 1, true);
        let items = menu_items(&head, None);
        let rebase_from = items
            .iter()
            .find(|item| item.id == MenuId::RebaseFrom)
            .expect("the row is listed");
        assert_eq!(rebase_from.reason, Some(NOTHING_AFTER_HEAD));
        // Under an operation nothing of the rewrites runs, nor does a bisect
        // start; a bisect running replaces the start row with the marks,
        // which stay on offer.
        let busy = commit("abc12345", false, 1, true);
        for id in [
            MenuId::RebaseFrom,
            MenuId::Reword,
            MenuId::Squash,
            MenuId::Fixup,
            MenuId::Drop,
            MenuId::BisectStart,
        ] {
            let item = commands(&busy, true, false)
                .into_iter()
                .find(|item| item.id == id)
                .expect("the row is listed");
            assert_eq!(item.reason, Some(IN_PROGRESS));
        }
        let items = commands(&busy, true, true);
        let count = items.len();
        let ids: Vec<MenuId> = items.iter().map(|item| item.id).collect();
        assert_eq!(
            &ids[count - 3..],
            [MenuId::BisectGood, MenuId::BisectBad, MenuId::BisectSkip]
        );
        assert_eq!(items[count - 3].label, "Mark abc12345 good");
        assert!(items[count - 3..].iter().all(|item| item.enabled()));
        // The rewrites name the bisect as what holds them.
        for id in [MenuId::RebaseFrom, MenuId::Reword, MenuId::Drop] {
            let item = items
                .iter()
                .find(|item| item.id == id)
                .expect("the row is listed");
            assert_eq!(item.reason, Some(BISECTING));
        }
        let gone = commit("abc12345", false, 1, false);
        for item in commands(&gone, true, true) {
            assert_eq!(item.reason, Some(GONE));
        }
    }

    #[test]
    fn a_range_is_named_by_its_count() {
        let target = commit("abc12345", false, 3, true);
        let items = menu_items(&target, None);
        assert_eq!(items[0].label, "Cherry-pick 3 commits\u{2026}");
        assert_eq!(items[1].label, "Revert 3 commits\u{2026}");
        // A revert of the last few commits may include HEAD; a cherry-pick of a
        // range with HEAD in it still has the others to take.
        let head = commit("abc12345", true, 3, true);
        assert!(menu_items(&head, None)[0].enabled());
        assert!(menu_items(&head, None)[1].enabled());
    }

    #[test]
    fn the_commit_head_is_is_not_picked_and_a_gone_object_does_nothing() {
        let head = commit("abc12345", true, 1, true);
        let items = menu_items(&head, None);
        assert_eq!(items[0].reason, Some(ALREADY_HEAD));
        assert_eq!(items[1].reason, None, "reverting HEAD is a way to undo it");
        assert_eq!(items[2].reason, None, "a reset to HEAD discards changes");
        let gone = commit("abc12345", false, 1, false);
        for item in menu_items(&gone, None) {
            assert_eq!(item.reason, Some(GONE));
            assert!(!item.enabled());
        }
        let busy = commit("abc12345", false, 1, true);
        for item in menu_items(&busy, None).into_iter().take(3) {
            assert_eq!(item.reason, None);
        }
        for id in [MenuId::CherryPick, MenuId::Revert, MenuId::Reset] {
            let item = commands(&busy, true, false)
                .into_iter()
                .find(|item| item.id == id)
                .expect("the row is listed");
            assert_eq!(item.reason, Some(IN_PROGRESS));
        }
    }
}
