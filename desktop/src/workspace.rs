//! The single window view: repository toolbar, banner, sidebar and the active
//! pane. All Git work is spawned onto the background executor and every
//! response is checked against the generation and commit it was requested for.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    App, ClipboardItem, Context, Div, FocusHandle, Focusable, FontWeight, PathPromptOptions,
    ScrollStrategy, UniformListScrollHandle, Window, div, prelude::*, px, rgb,
};
use pitui_core::CommitHash;
use pitui_git::GitFailure;
use pitui_git::desktop::Snapshot;

use crate::changes::render_changes;
use crate::git_io;
use crate::history::render_history;
use crate::keys::{OpenRepository, Quit, Refresh, SelectNext, SelectPrev};
use crate::sidebar::render_sidebar;
use crate::state::{self, Generation, Outcome, Pane, Session};
use crate::theme;

pub struct Workspace {
    focus_handle: FocusHandle,
    pub(crate) session: Session,
    pub(crate) history_scroll: UniformListScrollHandle,
    /// Lane of every loaded commit, derived once per snapshot rather than per frame.
    pub(crate) lanes: Rc<Vec<usize>>,
}

impl Workspace {
    pub(crate) fn new(target: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            session: Session::initial(target),
            history_scroll: UniformListScrollHandle::new(),
            lanes: Rc::default(),
        };
        let target = this.session.load_target().to_path_buf();
        this.load(target, cx);
        this
    }

    pub(crate) fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    fn load(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        // `begin_load` may reset the page for a new target, so read it after.
        let generation = self.session.begin_load(target.clone());
        let limit = self.session.limit;
        let task = cx.background_spawn(git_io::load_snapshot(target, limit));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |view, cx| view.accept_snapshot(generation, outcome, cx));
        })
        .detach();
    }

    fn accept_snapshot(
        &mut self,
        generation: Generation,
        outcome: Result<Snapshot, GitFailure>,
        cx: &mut Context<Self>,
    ) {
        match self.session.apply_snapshot(generation, outcome) {
            Outcome::Stale => {}
            Outcome::Applied { replaced } => {
                self.lanes = Rc::new(state::graph(self.session.history()));
                if let Some(index) = self.session.selected_index() {
                    let strategy = if replaced {
                        ScrollStrategy::Top
                    } else {
                        ScrollStrategy::Nearest
                    };
                    self.history_scroll.scroll_to_item(index, strategy);
                }
                self.sync_details(cx);
                cx.notify();
            }
            Outcome::Failed => {
                // A refresh that kept its snapshot also kept its selection, but
                // the details request it interrupted is gone, so ask again.
                self.sync_details(cx);
                cx.notify();
            }
        }
    }

    /// Reloads the repository that is currently on screen.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.session.is_loading() {
            return;
        }
        let target = self.session.load_target().to_path_buf();
        self.load(target, cx);
    }

    pub(crate) fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.session.is_loading() {
            return;
        }
        if self.session.load_more() {
            self.refresh(cx);
        }
    }

    pub(crate) fn open_repository(&mut self, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a Git repository".into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = match answer.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    _ = this.update(cx, |view, cx| {
                        view.report(format!("Could not read the folder picker: {error}"), cx)
                    });
                    return;
                }
                Err(error) => {
                    _ = this.update(cx, |view, cx| {
                        view.report(format!("Could not read the folder picker: {error}"), cx)
                    });
                    return;
                }
            };
            if picked.is_some() {
                _ = this.update(cx, |view, cx| view.accept_picked(picked, cx));
            }
        })
        .detach();
    }

    fn accept_picked(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.session.show_pane(Pane::History);
        if let Some(path) = path {
            self.load(path, cx);
        }
        cx.notify();
    }

    pub(crate) fn show_pane(&mut self, pane: Pane, cx: &mut Context<Self>) {
        if self.session.pane != pane {
            self.session.show_pane(pane);
            cx.notify();
        }
    }

    pub(crate) fn select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.session.select(Some(index)) {
            self.history_scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
            self.sync_details(cx);
            cx.notify();
        }
    }

    /// Reveals a branch tip inside the loaded snapshot. This only moves the
    /// selection: the desktop client never checks out a branch.
    pub(crate) fn locate_commit(&mut self, tip: &CommitHash, branch: &str, cx: &mut Context<Self>) {
        self.session.show_pane(Pane::History);
        match self.session.find_commit(tip) {
            Some(index) => {
                self.session.select(Some(index));
                self.history_scroll
                    .scroll_to_item(index, ScrollStrategy::Center);
                self.sync_details(cx);
                self.session.set_notice(None);
            }
            None => {
                let loaded = self.session.history().len();
                self.session.set_notice(Some(format!(
                    "{branch} points at {}, which is outside the {loaded} loaded commits. Load more history to reach it.",
                    tip.short()
                )));
            }
        }
        cx.notify();
    }

    pub(crate) fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.session.pane != Pane::History {
            return;
        }
        if self.session.move_selection(delta) {
            if let Some(index) = self.session.selected_index() {
                self.history_scroll
                    .scroll_to_item(index, ScrollStrategy::Nearest);
            }
            self.sync_details(cx);
            cx.notify();
        }
    }

    pub(crate) fn copy_oid(&mut self, cx: &mut Context<Self>) {
        if let Some(oid) = self.session.selected_oid().map(|oid| oid.0.clone()) {
            cx.write_to_clipboard(ClipboardItem::new_string(oid));
            self.session.mark_copied();
            cx.notify();
        }
    }

    pub(crate) fn retry_details(&mut self, cx: &mut Context<Self>) {
        self.session.clear_details();
        self.sync_details(cx);
        cx.notify();
    }

    pub(crate) fn retry(&mut self, cx: &mut Context<Self>) {
        self.refresh(cx);
    }

    pub(crate) fn report(&mut self, message: String, cx: &mut Context<Self>) {
        self.session.set_notice(Some(message));
        cx.notify();
    }

    /// Requests the details of the selected commit unless they are already on
    /// screen or already in flight for it.
    fn sync_details(&mut self, cx: &mut Context<Self>) {
        let Some(oid) = self.session.selected_oid().cloned() else {
            self.session.clear_details();
            return;
        };
        let Some(root) = self.session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        if self.session.details_current(&oid) || self.session.details_pending(&oid) {
            return;
        }
        let request = self.session.begin_details(oid.clone());
        let task = cx.background_spawn(git_io::load_details(root, oid));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |view, cx| {
                if view.session.apply_details(&request, outcome) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let changes = self.session.working_tree_count();
        div()
            .flex_none()
            .h(px(theme::TOPBAR_HEIGHT))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .bg(theme::topbar())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.0))
                            .line_height(px(17.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(self.session.repository_label()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(10.5))
                            .line_height(px(13.0))
                            .text_color(theme::text_faint())
                            .child(self.session.path_label()),
                    ),
            )
            .child(self.render_branch_badge())
            .child(theme::hint(if self.session.is_loading() {
                "Loading…".to_string()
            } else {
                format!("{} change{}", changes, if changes == 1 { "" } else { "s" })
            }))
            .child(theme::button(
                "refresh",
                "Refresh",
                false,
                cx.listener(|view, _, _window, cx| view.refresh(cx)),
            ))
            .child(theme::button(
                "open",
                "Open Repository",
                true,
                cx.listener(|view, _, _window, cx| view.open_repository(cx)),
            ))
    }

    fn render_branch_badge(&self) -> Div {
        let snapshot = self.session.snapshot();
        let branch = snapshot.and_then(|snapshot| snapshot.branch.as_deref());
        let head = snapshot.and_then(|snapshot| snapshot.head.as_ref());
        let (label, color, background) = match (branch, head) {
            (None, Some(head)) => (
                format!("detached HEAD @ {}", head.short()),
                theme::warning(),
                rgb(0xf6eedb).into(),
            ),
            // A snapshot without `HEAD` sits on an unborn branch.
            (branch, None) if snapshot.is_some() => (
                format!("{} · no commits yet", branch.unwrap_or("HEAD")),
                theme::text_muted(),
                theme::chip(),
            ),
            (Some(branch), Some(_)) => (branch.to_string(), theme::accent(), theme::accent_soft()),
            _ => ("no branch".to_string(), theme::text_muted(), theme::chip()),
        };
        theme::badge(label, color, background)
    }

    fn render_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        if let Some(message) = self.session.failure().map(|message| message.to_string()) {
            return Some(
                div()
                    .flex_none()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .bg(theme::danger_soft())
                    .border_b_1()
                    .border_color(rgb(0xecd9d6))
                    .child(theme::caption("GIT ERROR").text_color(theme::danger()))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .text_color(theme::danger())
                            .child(message),
                    )
                    .child(theme::button(
                        "retry",
                        "Try Again",
                        false,
                        cx.listener(|view, _, _window, cx| view.retry(cx)),
                    )),
            );
        }
        self.session
            .notice()
            .map(|notice| notice.to_string())
            .map(|notice| {
                div()
                    .flex_none()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .bg(theme::notice_soft())
                    .border_b_1()
                    .border_color(rgb(0xd2e0f3))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .text_color(theme::text_muted())
                            .child(notice),
                    )
                    .child(theme::button(
                        "dismiss",
                        "Dismiss",
                        false,
                        cx.listener(|view, _, _window, cx| {
                            view.session.set_notice(None);
                            cx.notify();
                        }),
                    ))
            })
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> Div {
        let failed = self.session.failure().is_some();
        let (title, message) = if self.session.is_loading() {
            (
                "Reading repository…",
                "Fetching the first snapshot from Git.",
            )
        } else if failed {
            (
                "No repository available",
                "The selected folder could not be read. Try again, or open another folder.",
            )
        } else {
            (
                "No repository selected",
                "Open a folder that contains a Git repository.",
            )
        };
        let picker_hint = if cfg!(target_os = "macos") {
            "Press ⌘O to browse for a repository."
        } else {
            "Press Ctrl+O to browse for a repository."
        };
        div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .bg(theme::surface())
            .child(
                div()
                    .text_size(px(15.0))
                    .line_height(px(20.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(title),
            )
            .child(theme::hint(message))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .pt_1()
                    .child(theme::button(
                        "empty-open",
                        "Open Repository",
                        true,
                        cx.listener(|view, _, _window, cx| view.open_repository(cx)),
                    ))
                    .when(failed, |this| {
                        this.child(theme::button(
                            "empty-retry",
                            "Try Again",
                            false,
                            cx.listener(|view, _, _window, cx| view.retry(cx)),
                        ))
                    }),
            )
            .child(theme::hint(picker_hint))
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = self.session.pane;
        let content = if self.session.snapshot().is_some() {
            match pane {
                Pane::History => render_history(self, cx),
                Pane::Changes => render_changes(self, cx),
            }
        } else {
            self.render_empty(cx)
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::window())
            .text_size(px(12.0))
            .line_height(px(17.0))
            .text_color(theme::text())
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|view, _: &OpenRepository, _, cx| view.open_repository(cx)))
            .on_action(cx.listener(|view, _: &Refresh, _, cx| view.refresh(cx)))
            .on_action(cx.listener(|_view, _: &Quit, _window, cx| cx.quit()))
            .on_action(cx.listener(|view, _: &SelectPrev, _, cx| view.move_selection(-1, cx)))
            .on_action(cx.listener(|view, _: &SelectNext, _, cx| view.move_selection(1, cx)))
            .child(self.render_toolbar(cx))
            .children(self.render_banner(cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .child(render_sidebar(self, cx))
                    .child(content),
            )
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
