//! Application state shared by every window: which tabs are open in which
//! window, and the Git requests in flight for them. All Git work runs on the
//! background executor; every response is routed by tab id and checked against
//! the generation and commit it was requested for, so a closed tab, a tab
//! moved between windows or a superseded request can never receive stale data.

use std::{collections::HashMap, path::PathBuf};

use gpui::{
    AppContext as _, ClipboardItem, Context, PathPromptOptions, ScrollStrategy,
    UniformListScrollHandle, WindowId as NativeWindowId,
};
use pitui_core::CommitHash;
use pitui_git::GitFailure;
use pitui_git::desktop::{Snapshot, discovery::Repository};

use crate::git_io;
use crate::state::{self, Generation, Outcome, Pane, Session};
use crate::tabs::{OpenWindows, TabId, WindowId, WorktreeKey};

pub struct AppState {
    windows: OpenWindows,
    /// One scroll handle per tab, so a tab keeps its scroll offset while it is
    /// hidden behind another tab.
    scroll: HashMap<TabId, UniformListScrollHandle>,
    /// Native window behind every window of [`Self::windows`].
    native: HashMap<WindowId, NativeWindowId>,
    /// The folder that could not be opened last, shown in the window that asked.
    open_failure: Option<(WindowId, String)>,
}

/// One tab of a window's strip as the strip draws it.
pub struct TabItem {
    pub id: TabId,
    pub title: String,
    pub active: bool,
    pub dirty: bool,
}

impl AppState {
    pub(crate) fn new() -> Self {
        Self {
            windows: OpenWindows::empty(),
            scroll: HashMap::new(),
            native: HashMap::new(),
            open_failure: None,
        }
    }

    pub(crate) fn attach(&mut self, window: WindowId, native: NativeWindowId) {
        self.native.insert(window, native);
    }

    pub(crate) fn new_window(&mut self, cx: &mut Context<Self>) -> WindowId {
        let window = self.windows.open_empty_window();
        cx.notify();
        window
    }

    /// The native window closed: its tabs become reopenable in the window
    /// that takes over.
    pub(crate) fn window_closed(&mut self, window: WindowId, cx: &mut Context<Self>) {
        if let Some(strip) = self.windows.window(window) {
            for tab in strip.tabs() {
                self.scroll.remove(&tab.id);
            }
        }
        self.windows.window_closed(window);
        self.native.remove(&window);
        if self
            .open_failure
            .as_ref()
            .is_some_and(|(owner, _)| *owner == window)
        {
            self.open_failure = None;
        }
        cx.notify();
    }

    pub(crate) fn session(&self, window: WindowId) -> Option<&Session> {
        self.windows
            .window(window)
            .and_then(|window| window.active_tab())
            .map(|tab| &tab.session)
    }

    pub(crate) fn active_tab(&self, window: WindowId) -> Option<TabId> {
        self.windows
            .window(window)
            .and_then(|window| window.active_id())
    }

    pub(crate) fn scroll_handle(&self, tab: TabId) -> UniformListScrollHandle {
        self.scroll.get(&tab).cloned().unwrap_or_default()
    }

    pub(crate) fn open_failure(&self, window: WindowId) -> Option<&str> {
        self.open_failure
            .as_ref()
            .filter(|(owner, _)| *owner == window)
            .map(|(_, message)| message.as_str())
    }

    pub(crate) fn tab_strip(&self, window: WindowId) -> Vec<TabItem> {
        let Some(strip) = self.windows.window(window) else {
            return Vec::new();
        };
        strip
            .tabs()
            .iter()
            .map(|tab| TabItem {
                id: tab.id,
                title: strip.title(tab.id).unwrap_or_else(|| tab.worktree.name()),
                active: strip.active_id() == Some(tab.id),
                dirty: tab.is_dirty(),
            })
            .collect()
    }

    /// Opens `path` in `window` after Git resolves it to a worktree. The tab
    /// already showing that worktree, in any window, is brought forward unless
    /// `another` asks for a second view of it.
    pub(crate) fn open_path(
        &mut self,
        window: WindowId,
        path: PathBuf,
        another: bool,
        cx: &mut Context<Self>,
    ) {
        self.windows.focus(window);
        let task = cx.background_spawn(git_io::discover(path.clone()));
        cx.spawn(async move |this, cx| {
            let discovered = task.await;
            _ = this.update(cx, |app, cx| {
                app.accept_discovered(window, path, another, discovered, cx)
            });
        })
        .detach();
    }

    fn accept_discovered(
        &mut self,
        window: WindowId,
        path: PathBuf,
        another: bool,
        discovered: Result<Repository, GitFailure>,
        cx: &mut Context<Self>,
    ) {
        let worktree = match discovered {
            Ok(repository) => match WorktreeKey::from_repository(&repository) {
                Some(worktree) => worktree,
                None => {
                    self.fail_open(
                        window,
                        format!(
                            "{} is a bare repository; it has no working tree to show.",
                            state::display_path(&repository.common_dir)
                        ),
                        cx,
                    );
                    return;
                }
            },
            Err(failure) => {
                self.fail_open(
                    window,
                    format!(
                        "{}: {}",
                        state::display_path(&path),
                        state::sanitize_failure(&failure.stderr)
                    ),
                    cx,
                );
                return;
            }
        };
        self.open_failure = None;
        let tab = if another {
            self.windows.open_another(worktree)
        } else {
            self.windows.open(worktree)
        };
        let Some(tab) = tab else {
            return;
        };
        self.scroll.insert(tab, UniformListScrollHandle::new());
        self.load(tab, cx);
        if let Some(landed) = self.windows.find(tab).filter(|landed| *landed != window) {
            self.bring_to_front(landed, cx);
        }
        cx.notify();
    }

    fn fail_open(&mut self, window: WindowId, message: String, cx: &mut Context<Self>) {
        self.open_failure = Some((window, message));
        cx.notify();
    }

    /// Raises the native window so the user sees the tab that was activated.
    fn bring_to_front(&self, window: WindowId, cx: &mut Context<Self>) {
        let Some(native) = self.native.get(&window) else {
            return;
        };
        for handle in cx.windows() {
            if handle.window_id() == *native {
                _ = handle.update(cx, |_, native_window, _| native_window.activate_window());
            }
        }
    }

    pub(crate) fn open_repository(
        &mut self,
        window: WindowId,
        another: bool,
        cx: &mut Context<Self>,
    ) {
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
                    _ = this.update(cx, |app, cx| {
                        app.fail_open(
                            window,
                            format!("Could not read the folder picker: {error}"),
                            cx,
                        )
                    });
                    return;
                }
                Err(error) => {
                    _ = this.update(cx, |app, cx| {
                        app.fail_open(
                            window,
                            format!("Could not read the folder picker: {error}"),
                            cx,
                        )
                    });
                    return;
                }
            };
            if let Some(path) = picked {
                _ = this.update(cx, |app, cx| app.open_path(window, path, another, cx));
            }
        })
        .detach();
    }

    pub(crate) fn activate_tab(&mut self, window: WindowId, tab: TabId, cx: &mut Context<Self>) {
        if self.windows.activate(tab) {
            self.windows.focus(window);
            self.sync_details(tab, cx);
            cx.notify();
        }
    }

    pub(crate) fn close_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        if self.windows.close(tab).is_some() {
            self.scroll.remove(&tab);
            cx.notify();
        }
    }

    pub(crate) fn reopen_closed(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.windows.focus(window);
        let Some(tab) = self.windows.reopen_closed() else {
            return;
        };
        self.scroll.insert(tab, UniformListScrollHandle::new());
        self.load(tab, cx);
        cx.notify();
    }

    pub(crate) fn cycle_tab(&mut self, window: WindowId, delta: isize, cx: &mut Context<Self>) {
        let target = self
            .windows
            .window_mut(window)
            .and_then(|window| window.activate_offset(delta));
        let Some(tab) = target else {
            return;
        };
        self.sync_details(tab, cx);
        cx.notify();
    }

    pub(crate) fn refresh(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .windows
            .tab(tab)
            .is_some_and(|tab| tab.session.is_loading())
        {
            return;
        }
        self.load(tab, cx);
    }

    pub(crate) fn load_more(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.is_loading() {
            return;
        }
        if session.load_more() {
            self.load(tab, cx);
        }
    }

    fn load(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        // `begin_load` may reset the page for a new target, so read it after.
        let target = session.load_target().to_path_buf();
        let generation = session.begin_load(target.clone());
        let limit = session.limit;
        let task = cx.background_spawn(git_io::load_snapshot(target, limit));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                app.accept_snapshot(tab, generation, outcome, cx)
            });
        })
        .detach();
    }

    fn accept_snapshot(
        &mut self,
        tab: TabId,
        generation: Generation,
        outcome: Result<Snapshot, GitFailure>,
        cx: &mut Context<Self>,
    ) {
        match self.windows.apply_snapshot(tab, generation, outcome) {
            Outcome::Stale => {}
            Outcome::Applied { replaced } => {
                let selected = self
                    .windows
                    .tab(tab)
                    .and_then(|tab| tab.session.selected_index());
                if let Some(index) = selected {
                    let strategy = if replaced {
                        ScrollStrategy::Top
                    } else {
                        ScrollStrategy::Nearest
                    };
                    self.scroll_handle(tab).scroll_to_item(index, strategy);
                }
                self.sync_details(tab, cx);
                cx.notify();
            }
            Outcome::Failed => {
                // A refresh that kept its snapshot also kept its selection, but
                // the details request it interrupted is gone, so ask again.
                self.sync_details(tab, cx);
                cx.notify();
            }
        }
    }

    pub(crate) fn show_pane(&mut self, window: WindowId, pane: Pane, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.pane != pane {
            session.show_pane(pane);
            cx.notify();
        }
    }

    pub(crate) fn select_index(&mut self, window: WindowId, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if !session.select(Some(index)) {
            return;
        }
        self.scroll_handle(tab)
            .scroll_to_item(index, ScrollStrategy::Nearest);
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// Reveals a branch tip inside the loaded snapshot. This only moves the
    /// selection: the desktop client never checks out a branch.
    pub(crate) fn locate_commit(
        &mut self,
        window: WindowId,
        tip: &CommitHash,
        branch: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let index = session.find_commit(tip);
        session.show_pane(Pane::History);
        match index {
            Some(_) => session.set_notice(None),
            None => {
                let loaded = session.history().len();
                session.set_notice(Some(format!(
                    "{branch} points at {}, which is outside the {loaded} loaded commits. Load more history to reach it.",
                    tip.short()
                )));
            }
        }
        if let Some(index) = index {
            session.select(Some(index));
            self.scroll_handle(tab)
                .scroll_to_item(index, ScrollStrategy::Center);
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    pub(crate) fn move_selection(
        &mut self,
        window: WindowId,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.pane != Pane::History {
            return;
        }
        if !session.move_selection(delta) {
            return;
        }
        if let Some(index) = session.selected_index() {
            self.scroll_handle(tab)
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    pub(crate) fn copy_oid(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(oid) = self
            .session(window)
            .and_then(|session| session.selected_oid())
            .map(|oid| oid.0.clone())
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(oid));
        if let Some(tab) = self.active_tab(window)
            && let Some(session) = self.session_mut(tab)
        {
            session.mark_copied();
        }
        cx.notify();
    }

    pub(crate) fn retry_details(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if let Some(session) = self.session_mut(tab) {
            session.clear_details();
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    pub(crate) fn dismiss_notice(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if let Some(session) = self.session_mut(tab) {
            session.set_notice(None);
        }
        cx.notify();
    }

    /// Requests the details of the selected commit unless they are already on
    /// screen or already in flight for it.
    fn sync_details(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(oid) = session.selected_oid().cloned() else {
            session.clear_details();
            return;
        };
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        if session.details_current(&oid) || session.details_pending(&oid) {
            return;
        }
        let request = session.begin_details(oid.clone());
        let task = cx.background_spawn(git_io::load_details(root, oid));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                if app.windows.apply_details(tab, &request, outcome) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn session_mut(&mut self, tab: TabId) -> Option<&mut Session> {
        self.windows.tab_mut(tab).map(|tab| &mut tab.session)
    }
}
