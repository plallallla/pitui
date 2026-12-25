//! The menu a ref row of the sidebar opens on a right click (Control-click on
//! macOS arrives as one): the commands that fit the kind of ref — a local
//! branch, a remote-tracking branch or a tag — from the frequent to the rare,
//! each enabled only where Git would take it. The menu is an overlay over the
//! whole window at the pointer, closing on a press anywhere outside it.
//!
//! Merging, rebasing and pull requests come with their own packages; the menu
//! lists a command only once its Git side exists.

use std::path::PathBuf;

use gpui::{Context, Div, MouseDownEvent, Pixels, Point, Stateful, div, prelude::*, px};
use pitui_git::desktop::ref_ops::Track;

use crate::state::display_path;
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
    /// Delete local branches, or the remote-tracking ref alone.
    Delete,
    NewBranch,
    NewTag,
    TagDetails,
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

/// The commands for the ref, frequent first; the ones Git would refuse are
/// listed greyed with the reason, so the menu never hides why.
pub fn menu_items(target: &MenuTarget) -> Vec<MenuItem> {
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
            MenuId::NewBranch.item(format!("New branch from {name}\u{2026}")),
            // Only the local copy that tracks the remote goes; the branch on
            // the remote is another package's command, with its own question.
            MenuId::Delete.item("Remove tracking ref").danger(),
        ],
        MenuKind::Tag { name } => vec![
            MenuId::TagDetails.item("Tag details\u{2026}"),
            MenuId::Checkout.item(format!("Checkout {name} (detached)")),
            MenuId::NewBranch.item(format!("New branch from {name}\u{2026}")),
            MenuId::Push.item("Push tag\u{2026}"),
            MenuId::Delete.item("Delete").danger(),
        ],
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
    let items = menu_items(&menu.target);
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
        menu_items(target)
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
                (MenuId::NewBranch, true),
                (MenuId::NewTag, true),
                (MenuId::Delete, true)
            ]
        );
        let items = menu_items(&target);
        assert_eq!(items[0].label, "Checkout feature/x");
        assert_eq!(items[4].label, "Fast-forward to origin/feature/x");
        assert_eq!(items[4].reason, Some(UP_TO_DATE));
        assert_eq!(items[5].label, "Push to origin\u{2026}");
        assert!(items[8].danger);
        assert_eq!(items[8].reason, None);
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
            menu_items(&behind)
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
            let item = menu_items(&target)
                .into_iter()
                .find(|item| item.id == MenuId::FastForward)
                .expect("listed");
            assert_eq!(item.reason, Some(reason));
        }
        // Without an upstream there is no UnsetUpstream row, and whatever the
        // session counts, nothing names a branch to fast-forward to.
        let loose = local("main", true, None, None);
        let items = menu_items(&loose);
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
        let ids: Vec<MenuId> = menu_items(&target)
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(
            ids,
            [
                MenuId::TagDetails,
                MenuId::Checkout,
                MenuId::NewBranch,
                MenuId::Push,
                MenuId::Delete
            ]
        );
    }

    #[test]
    fn the_current_branch_is_never_checked_out_or_deleted() {
        let target = local("main", true, None, Some("/repos/kit"));
        let items = menu_items(&target);
        assert_eq!(items[0].id, MenuId::Checkout);
        assert_eq!(items[0].reason, Some(CURRENT));
        assert!(!items[0].enabled());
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
        let items = menu_items(&target);
        assert!(!items.iter().any(|item| item.id == MenuId::Checkout));
        assert_eq!(items[0].id, MenuId::OpenWorktree);
        assert_eq!(items[0].label, "Open worktree /repos/kit-feature");
        assert!(items[0].enabled());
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
        let items = menu_items(&target);
        assert_eq!(
            items
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            [
                "Checkout origin/main",
                "New branch from origin/main\u{2026}",
                "Remove tracking ref"
            ]
        );
        assert!(items.iter().all(|item| item.enabled()));
        assert!(items[2].danger);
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
                (MenuId::NewBranch, true),
                (MenuId::Push, true),
                (MenuId::Delete, true)
            ]
        );
    }
}
