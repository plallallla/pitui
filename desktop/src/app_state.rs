//! Application state shared by every window: which tabs are open in which
//! window, and the Git requests in flight for them. All Git work runs on the
//! background executor; every response is routed by tab id and checked against
//! the generation and commit it was requested for, so a closed tab, a tab
//! moved between windows or a superseded request can never receive stale data.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::{Instant, SystemTime},
};

use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Entity, PathPromptOptions,
    ScrollStrategy, TitlebarOptions, UniformListScrollHandle, WindowBounds,
    WindowId as NativeWindowId, WindowOptions, px, size,
};
use pitui_core::{CommitHash, GitPath};
use pitui_git::GitFailure;
use pitui_git::desktop::bisect_ops::Mark;
use pitui_git::desktop::blob::{self, BlobRead};
use pitui_git::desktop::merge_ops::{MergeMode, Side};
use pitui_git::desktop::patch_io::{Exported, ImportMode, PatchError};
use pitui_git::desktop::reset_ops::ResetMode;
use pitui_git::desktop::todo_ops::{PlanRequest, TodoVerb};
use pitui_git::desktop::{
    Action, ChangeKind, CommitContext, CommitError, CommitReport, Conflict, DiffEnd, HistoryPage,
    discard::RestoreTarget,
    discovery::Repository,
    ref_ops::{Changes, Start, SwitchTarget, Which},
    select::SelectionSide,
    sync_ops::PushOptions,
};

use crate::activity::{ActivityId, ActivityLog};
use crate::activity_jobs::{SyncJob, SyncLanded, SyncRequest};
use crate::blame_state::{BlameJob, BlameSubject, Older};
use crate::confirm::ConfirmKind;
use crate::diff_state::{DiffOptions, DiffTarget, PatchRequest};
use crate::diff_view::DiffScrolls;
use crate::drafts::{self, Drafts};
use crate::file_tree::{FileSort, FileView};
use crate::git_io::{self, RefFailure};
use crate::history_state::{HistoryAnswer, HistoryCall, HistoryJob, HistorySubject};
use crate::image_io;
use crate::image_state::{CompositeParts, ImageMode, ImageRequest};
use crate::manager::Manager;
use crate::manager_window::ManagerWindow;
use crate::merge_dialogs::{MergeOption, RebaseOption};
use crate::merge_editor::Choice;
use crate::patches::{self, Destination, ExportRequest};
use crate::pick_dialogs::{ChosenCommit, PickKind};
use crate::ref_actions::{RefDialog, RefField, RefJob, RefOutcome, StashOption};
use crate::search_state::{SEARCH_LIMIT, SearchEdit, SearchField, SearchRequest};
use crate::settings::Settings;
use crate::state::{
    self, ActionRequest, CommitOutcome, Copied, DetailsPage, FindEdit, IgnoreEdit, IgnoreKind,
    Outcome, PageRequest, Pane, REFLOG_LIMIT, RefEdit, RefRequest, RefSubmit, Session,
    display_path,
};
use crate::stats_state::{STATS_LIMIT, StatsJob, StatsOver, StatsSpan};
use crate::sync_dialogs::{PushCandidate, remote_of};
use crate::tabs::{OpenWindows, TabId, WindowId, WorktreeKey};
use crate::text_input::{Key, Outcome as EditOutcome};
use crate::todo_dialogs::{TodoOption, TodoPreset};
use crate::watcher::{POLL, WorktreeWatcher};

pub struct AppState {
    pub(crate) windows: OpenWindows,
    /// One scroll handle per tab, so a tab keeps its scroll offset while it is
    /// hidden behind another tab.
    scroll: HashMap<TabId, UniformListScrollHandle>,
    /// The same for the patch column of each tab.
    diff_scrolls: HashMap<TabId, DiffScrolls>,
    /// Native window behind every window of [`Self::windows`].
    native: HashMap<WindowId, NativeWindowId>,
    /// The folder that could not be opened last, shown in the window that asked.
    open_failure: Option<(WindowId, String)>,
    /// File-system watcher per tab, alive as long as the tab.
    watchers: HashMap<TabId, WorktreeWatcher>,
    /// The commit message drafts of the worktrees the user typed in; `None`
    /// when there is no data directory to keep them in, and then a draft lives
    /// only as long as its tab.
    drafts: Option<Drafts>,
    /// The repository book behind the manager window, which every open of a
    /// main window is recorded in whether or not that window is on screen.
    manager: Entity<Manager>,
    /// The manager window, of which there is at most one.
    manager_window: Option<NativeWindowId>,
    /// How many tabs were closed and not reopened yet, across every window:
    /// what the palette's "Reopen Closed Tab" is offered on. Only a count is
    /// kept here; the closed tabs themselves belong to the window strips.
    closed_tabs: usize,
    /// Every fetch, push, pull and clone the app runs or ran, newest first:
    /// the jobs the activity list shows. The app owns them, so closing a tab
    /// or a window never cancels one; only the list's own button does. See
    /// [`crate::activity`] and [`crate::activity_jobs`].
    pub(crate) activity: ActivityLog,
    /// What each push or pull was asked as, by activity, so a retry runs the
    /// same request again; see [`crate::activity_jobs::SyncRequest`].
    pub(crate) sync_requests: HashMap<ActivityId, SyncRequest>,
    /// The answer to each push or pull, by activity, for the dialog that asked
    /// to show once it lands; see [`crate::activity_jobs::SyncLanded`].
    pub(crate) sync_landed: HashMap<ActivityId, SyncLanded>,
    /// The cancel flag of every live activity, handed to its Git process.
    pub(crate) cancels: HashMap<ActivityId, Arc<AtomicBool>>,
    /// The jobs waiting for a free slot of [`crate::activity_jobs::MAX_CONCURRENT`],
    /// by activity.
    pub(crate) queued: HashMap<ActivityId, crate::activity_jobs::QueuedJob>,
    /// The user's settings: the automatic fetch interval and the clone
    /// directory.
    pub(crate) settings: Settings,
    /// When each repository was last fetched automatically, by common dir, so
    /// the interval counts from that fetch and not from the clock's origin.
    pub(crate) auto_fetched: HashMap<PathBuf, Instant>,
    /// A clone asked for while the manager window was closed: opened for it,
    /// the window starts the clone dialog once it is on screen.
    pub(crate) clone_when_manager_opens: bool,
    /// The main window that asked for the clone dialog while the manager was
    /// closed, where the clone opens once it landed; `None` when the manager
    /// itself asked.
    pub(crate) clone_open_in: Option<WindowId>,
}

/// The title of the repository manager window.
const MANAGER_TITLE: &str = "pitui — Repositories";

/// Where a repository opened from the manager lands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OpenHow {
    /// The main window that had the focus last; its tab for the worktree, or
    /// a new one.
    FocusedWindow,
    /// A second tab for the worktree in that window.
    NewTab,
    /// A window of its own.
    NewWindow,
}

/// One tab of a window's strip as the strip draws it.
pub struct TabItem {
    pub id: TabId,
    pub title: String,
    pub active: bool,
    pub dirty: bool,
}

impl AppState {
    pub(crate) fn new(manager: Entity<Manager>) -> Self {
        Self {
            windows: OpenWindows::empty(),
            scroll: HashMap::new(),
            diff_scrolls: HashMap::new(),
            native: HashMap::new(),
            open_failure: None,
            watchers: HashMap::new(),
            drafts: Drafts::open().ok(),
            manager,
            manager_window: None,
            closed_tabs: 0,
            activity: ActivityLog::default(),
            sync_requests: HashMap::new(),
            sync_landed: HashMap::new(),
            cancels: HashMap::new(),
            queued: HashMap::new(),
            settings: Settings::load(),
            auto_fetched: HashMap::new(),
            clone_when_manager_opens: false,
            clone_open_in: None,
        }
    }

    /// The activity list, for the windows to draw.
    pub(crate) fn activity(&self) -> &ActivityLog {
        &self.activity
    }

    /// The user's settings.
    pub(crate) fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Every tab whose repository is the one at `repo_key`, the active tab of
    /// a window first: what a fetch that landed reloads.
    pub(crate) fn repo_tabs(&self, repo_key: &Path) -> Vec<TabId> {
        let mut tabs = Vec::new();
        for window in self.windows.ids() {
            if let Some(active) = self.active_tab(window)
                && self
                    .windows
                    .tab(active)
                    .is_some_and(|tab| tab.worktree.repo.as_path() == repo_key)
            {
                tabs.push(active);
            }
        }
        for window in self.windows.ids() {
            if let Some(tabs_of_window) = self.windows.window(window).map(|window| window.tabs()) {
                for tab in tabs_of_window {
                    if tab.worktree.repo.as_path() == repo_key && !tabs.contains(&tab.id) {
                        tabs.push(tab.id);
                    }
                }
            }
        }
        tabs
    }

    /// The repository book, for the manager window to read and the main
    /// windows to record into.
    pub(crate) fn manager(&self) -> Entity<Manager> {
        self.manager.clone()
    }

    /// Whether a closed tab is waiting to be reopened in some window.
    pub(crate) fn can_reopen(&self) -> bool {
        self.closed_tabs > 0
    }

    /// Opens the repository manager, or brings it forward when it is open.
    pub(crate) fn open_manager(&mut self, cx: &mut Context<Self>) {
        let open = self
            .manager_window
            .filter(|id| cx.windows().iter().any(|handle| handle.window_id() == *id));
        if let Some(open) = open {
            Self::raise(open, cx);
            return;
        }
        self.manager_window = None;
        let bounds = Bounds::centered(None, size(px(920.0), px(600.0)), cx);
        let app = cx.entity();
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(MANAGER_TITLE.into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(680.0), px(420.0))),
                app_id: Some("pitui-desktop".into()),
                focus: true,
                show: true,
                ..Default::default()
            },
            move |window, cx| {
                let view = cx.new(|cx| ManagerWindow::new(app.clone(), cx));
                let handle = view.read(cx).focus_handle();
                window.focus(&handle, cx);
                // A clone asked for while the window was closed starts here.
                let asked = {
                    let app = app.read(cx);
                    (app.clone_when_manager_opens, app.clone_open_in)
                };
                if asked.0 {
                    app.update(cx, |app, _| {
                        app.clone_when_manager_opens = false;
                        app.clone_open_in = None;
                    });
                    view.update(cx, |view, cx| view.start_clone(asked.1, window, cx));
                }
                let closing_app = app.clone();
                window.on_window_should_close(cx, move |_, cx| {
                    closing_app.update(cx, |app, cx| app.manager_closed(cx));
                    true
                });
                view
            },
        );
        cx.spawn(async move |this, cx| match opened.await {
            Ok(handle) => {
                _ = this.update(cx, |app, cx| {
                    app.manager_window = Some(handle.window_id());
                    cx.notify();
                });
            }
            Err(error) => eprintln!("pitui: could not open the repository manager: {error:#}"),
        })
        .detach();
    }

    /// Opens the repository manager on its clone dialog — `open_in` is the
    /// main window that asked, where the clone opens once it landed, and
    /// `None` when the manager itself asks — or, with the manager open, brings
    /// it forward and starts the dialog there. A clone in flight is left
    /// alone: its dialog is already the one open.
    pub(crate) fn open_clone(&mut self, open_in: Option<WindowId>, cx: &mut Context<Self>) {
        let open = self
            .manager_window
            .filter(|id| cx.windows().iter().any(|handle| handle.window_id() == *id));
        let Some(open) = open else {
            self.clone_open_in = open_in;
            self.clone_when_manager_opens = true;
            self.open_manager(cx);
            return;
        };
        Self::raise(open, cx);
        for handle in cx.windows() {
            if handle.window_id() == open {
                _ = handle.update(cx, |root, window, cx| {
                    if let Ok(view) = root.downcast::<ManagerWindow>() {
                        view.update(cx, |view, cx| view.start_clone(open_in, window, cx));
                    }
                });
            }
        }
    }

    /// Remembers `directory` as where the next clone is offered: the folder
    /// the user picked for this one. `None` goes back to the home directory.
    pub(crate) fn set_clone_directory(
        &mut self,
        directory: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.settings.clone_directory == directory {
            return;
        }
        self.settings.clone_directory = directory;
        let _ = self.settings.save();
        cx.notify();
    }

    /// The manager window closed; the next request for it opens a new one.
    pub(crate) fn manager_closed(&mut self, cx: &mut Context<Self>) {
        self.manager_window = None;
        cx.notify();
    }

    /// Opens the repository at `path` for the manager: in the main window that
    /// had the focus last — brought forward — as a new tab of it or in a window
    /// of its own, and in a new window when there is none. The manager already
    /// counted this open in the book, so nothing is recorded here.
    pub(crate) fn open_from_manager(
        &mut self,
        path: PathBuf,
        how: OpenHow,
        cx: &mut Context<Self>,
    ) {
        let window = match how {
            OpenHow::NewWindow => None,
            OpenHow::FocusedWindow | OpenHow::NewTab => self.windows.focused_id(),
        };
        let (window, another) = match window {
            Some(window) => {
                self.bring_to_front(window, cx);
                (window, how == OpenHow::NewTab)
            }
            None => (crate::open_window(&cx.entity(), None, cx), false),
        };
        self.open_in(window, path, another, false, cx);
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
                self.diff_scrolls.remove(&tab.id);
                self.watchers.remove(&tab.id);
            }
        }
        let tabs = self
            .windows
            .window(window)
            .map_or(0, |strip| strip.tabs().len());
        self.windows.window_closed(window);
        // The tabs of the closed window are reopenable in its successor, as
        // long as one is left to hold them.
        if self.windows.focused_id().is_some() {
            self.closed_tabs += tabs;
        } else {
            self.closed_tabs = 0;
        }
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

    /// Scroll handles of the tab's patch column; the handles are shared with
    /// the view, so the offset lives as long as the tab.
    pub(crate) fn diff_scrolls(&self, tab: TabId) -> DiffScrolls {
        self.diff_scrolls.get(&tab).cloned().unwrap_or_default()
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

    /// Opens `path` in `window` after Git resolves it to a worktree, and records
    /// the worktree in the repository book once it is. The tab already showing
    /// that worktree, in any window, is brought forward unless `another` asks
    /// for a second view of it.
    pub(crate) fn open_path(
        &mut self,
        window: WindowId,
        path: PathBuf,
        another: bool,
        cx: &mut Context<Self>,
    ) {
        self.open_in(window, path, another, true, cx);
    }

    /// [`Self::open_path`] without the book: the manager opens a repository it
    /// already counted.
    fn open_in(
        &mut self,
        window: WindowId,
        path: PathBuf,
        another: bool,
        record: bool,
        cx: &mut Context<Self>,
    ) {
        self.windows.focus(window);
        let task = cx.background_spawn(git_io::discover(path.clone()));
        cx.spawn(async move |this, cx| {
            let discovered = task.await;
            _ = this.update(cx, |app, cx| {
                app.accept_discovered(window, path, another, record, discovered, cx)
            });
        })
        .detach();
    }

    fn accept_discovered(
        &mut self,
        window: WindowId,
        path: PathBuf,
        another: bool,
        record: bool,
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
        if record {
            self.manager.update(cx, |manager, _| {
                manager.record_open(worktree.root.clone(), crate::manager::now());
            });
        }
        let tab = if another {
            self.windows.open_another(worktree)
        } else {
            self.windows.open(worktree)
        };
        let Some(tab) = tab else {
            return;
        };
        self.scroll.insert(tab, UniformListScrollHandle::new());
        self.diff_scrolls.insert(tab, DiffScrolls::default());
        self.load(tab, cx);
        self.watch(tab, cx);
        if let Some(landed) = self.windows.find(tab).filter(|landed| *landed != window) {
            self.bring_to_front(landed, cx);
        }
        cx.notify();
    }

    /// Starts watching the tab's worktree for external writes; see
    /// [`crate::watcher`].
    fn watch(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(worktree) = self.windows.tab(tab).map(|tab| {
            (
                tab.worktree.root.clone(),
                tab.worktree.worktree.as_path().to_path_buf(),
                tab.worktree.repo.as_path().to_path_buf(),
            )
        }) else {
            return;
        };
        let (root, git_dir, common_dir) = worktree;
        self.watchers
            .insert(tab, WorktreeWatcher::new(&root, &git_dir, &common_dir));
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let watching = this
                    .update(cx, |app, cx| app.poll_watcher(tab, cx))
                    .unwrap_or(false);
                if !watching {
                    break;
                }
            }
        })
        .detach();
    }

    /// One tick of the watcher of `tab`: refreshes once its writes went quiet.
    /// Returns whether the tab is still watched.
    fn poll_watcher(&mut self, tab: TabId, cx: &mut Context<Self>) -> bool {
        let Some(watcher) = self.watchers.get_mut(&tab) else {
            return false;
        };
        if !watcher.due(Instant::now()) {
            return true;
        }
        // A load in flight would be superseded and the refresh it triggers
        // would only repeat it, so the change waits for that load to land.
        if self
            .windows
            .tab(tab)
            .is_some_and(|tab| tab.session.is_loading() || tab.session.is_paging())
        {
            watcher.defer(Instant::now());
            return true;
        }
        watcher.reset();
        self.load(tab, cx);
        true
    }

    fn fail_open(&mut self, window: WindowId, message: String, cx: &mut Context<Self>) {
        self.open_failure = Some((window, message));
        cx.notify();
    }

    /// Raises the native window so the user sees the tab that was activated.
    pub(crate) fn bring_to_front(&self, window: WindowId, cx: &mut Context<Self>) {
        let Some(native) = self.native.get(&window) else {
            return;
        };
        Self::raise(*native, cx);
    }

    /// Raises the native window `native` so the user sees it.
    fn raise(native: NativeWindowId, cx: &mut App) {
        for handle in cx.windows() {
            if handle.window_id() == native {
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
            self.sync_comparison(tab, cx);
            self.sync_patch(tab, cx);
            self.sync_pages(tab, cx);
            self.sync_stats(tab, cx);
            cx.notify();
        }
    }

    pub(crate) fn close_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        if self.windows.close(tab).is_some() {
            self.scroll.remove(&tab);
            self.diff_scrolls.remove(&tab);
            self.watchers.remove(&tab);
            self.closed_tabs += 1;
            cx.notify();
        }
    }

    pub(crate) fn reopen_closed(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.windows.focus(window);
        let Some(tab) = self.windows.reopen_closed() else {
            return;
        };
        self.closed_tabs = self.closed_tabs.saturating_sub(1);
        self.scroll.insert(tab, UniformListScrollHandle::new());
        self.diff_scrolls.insert(tab, DiffScrolls::default());
        self.load(tab, cx);
        self.watch(tab, cx);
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
        self.sync_comparison(tab, cx);
        self.sync_patch(tab, cx);
        self.sync_pages(tab, cx);
        self.sync_stats(tab, cx);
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
        // The page on screen is read again once the snapshot lands; the
        // statistic has nothing to wait for.
        let stats = self.session_mut(tab).is_some_and(|session| {
            let stats = session.pane() == Pane::Stats;
            session.refresh_page();
            stats
        });
        self.load(tab, cx);
        if stats {
            self.sync_stats(tab, cx);
        }
    }

    /// Loads the next page of the history on screen, unless none is pending.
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
        let Some(request) = session.begin_page() else {
            return;
        };
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        let task = cx.background_spawn(git_io::load_page(root, request.clone()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| app.accept_page(tab, request, outcome, cx));
        })
        .detach();
    }

    fn accept_page(
        &mut self,
        tab: TabId,
        request: PageRequest,
        outcome: Result<HistoryPage, GitFailure>,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            self.windows.apply_page(tab, &request, outcome),
            Outcome::Stale
        ) {
            cx.notify();
        }
    }

    pub(crate) fn load(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        // `begin_load` resets the chain for a new target, so read it after.
        let request = session.begin_load(session.load_target().to_path_buf());
        let generation = request.generation;
        let task = cx.background_spawn(git_io::load_with_context(request));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let loaded = task.await;
            _ = this.update(cx, |app, cx| {
                app.accept_snapshot(tab, generation, loaded, cx)
            });
        })
        .detach();
    }

    fn accept_snapshot(
        &mut self,
        tab: TabId,
        generation: crate::state::Generation,
        loaded: git_io::Loaded,
        cx: &mut Context<Self>,
    ) {
        let git_io::Loaded {
            snapshot,
            context,
            progress,
            conflicts,
            stashes,
            bisect,
            bisect_regions,
        } = loaded;
        // The list lands before the history it shapes; a failure to read it
        // costs the list alone, and the snapshot that landed says so.
        let stash_problem = stashes
            .as_ref()
            .err()
            .filter(|_| snapshot.is_ok())
            .map(|error| error.to_string());
        let stashes = stashes.unwrap_or_default();
        let listed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_stashes(generation, stashes));
        match self.windows.apply_snapshot(tab, generation, snapshot) {
            Outcome::Stale => {}
            Outcome::Applied { replaced } => {
                // Before anything reads the blocker: a commit queued while the
                // writes ran must not start under an operation in progress.
                let unmerged = self.session_mut(tab).is_some_and(|session| {
                    session.apply_progress(progress, conflicts);
                    session.apply_bisect(bisect, bisect_regions);
                    if listed && let Some(problem) = stash_problem {
                        session.set_notice(Some(format!(
                            "The history is shown without its stashes: {problem}"
                        )));
                    }
                    !session.conflicts().is_empty()
                });
                if unmerged {
                    self.read_mergetool_config(tab, cx);
                }
                self.apply_commit_context(tab, context);
                self.run_queued_commit(tab, cx);
                let selected = self
                    .windows
                    .tab(tab)
                    .and_then(|tab| tab.session.selected_visible_position());
                if let Some(position) = selected {
                    let strategy = if replaced {
                        ScrollStrategy::Top
                    } else {
                        ScrollStrategy::Nearest
                    };
                    self.scroll_handle(tab).scroll_to_item(position, strategy);
                }
                self.sync_details(tab, cx);
                self.sync_comparison(tab, cx);
                self.sync_patch(tab, cx);
                // A page with nothing to show yet is read now; one with its
                // answer on screen keeps it, since a change to the working
                // tree need not re-read a blame and move the selected line.
                self.sync_unfilled_pages(tab, cx);
                self.sync_reflog(tab, cx);
                cx.notify();
            }
            Outcome::Failed => {
                // A refresh that kept its snapshot also kept its selection, but
                // the requests it interrupted are gone, so ask again.
                self.apply_commit_context(tab, context);
                self.run_queued_commit(tab, cx);
                self.sync_details(tab, cx);
                self.sync_comparison(tab, cx);
                self.sync_patch(tab, cx);
                cx.notify();
            }
        }
    }

    /// Follows a snapshot into the commit editor of `tab`: the draft saved for
    /// the worktree, when it is another one than the draft on screen — so a
    /// refresh never reads the draft again over what was typed since — and
    /// then the context Git reported for it, or the forgetting of the previous
    /// context when Git could not say.
    fn apply_commit_context(
        &mut self,
        tab: TabId,
        context: Option<Result<CommitContext, GitFailure>>,
    ) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        let same_draft = session.draft_root() == Some(root.as_path());
        let draft = (!same_draft)
            .then(|| self.drafts.as_ref().and_then(|drafts| drafts.load(&root)))
            .flatten();
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if !same_draft {
            session.set_draft_root(&root);
            if let Some(draft) = draft {
                session.set_commit_draft(&draft);
            }
        }
        match context {
            Some(Ok(context)) => session.apply_commit_context(context),
            _ => session.clear_commit_context(),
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
            // The pane shows another commit now — a hit's details in place of
            // the history row's, or the other way round — so it asks for them.
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            self.sync_pages(tab, cx);
            self.sync_stats(tab, cx);
            cx.notify();
        }
    }

    /// Starts the search the form describes, unless it was refused; the answer
    /// lands through [`Self::run_search`]. A refusal is a failure line on the
    /// pane, so the view re-renders either way.
    pub(crate) fn search(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(request) = session.begin_search() else {
            cx.notify();
            return;
        };
        self.run_search(tab, request, cx);
    }

    /// Stops the search in flight; its answer is dropped when it comes.
    pub(crate) fn cancel_search(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if let Some(session) = self.session_mut(tab) {
            session.cancel_search();
        }
        cx.notify();
    }

    // File history, blame and statistics -------------------------------------

    /// Opens the file history page on `subject` and reads its list; the answer
    /// lands through [`Self::run_history`].
    pub(crate) fn open_file_history(
        &mut self,
        window: WindowId,
        subject: HistorySubject,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.open_file_history(subject))
        {
            self.sync_pages(tab, cx);
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Opens the blame page on `subject` and reads the blame; the answer lands
    /// through [`Self::run_blame`].
    pub(crate) fn open_blame(
        &mut self,
        window: WindowId,
        subject: BlameSubject,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.open_blame(subject))
        {
            self.sync_pages(tab, cx);
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Opens the statistics page and computes the statistic; the answer lands
    /// through [`Self::run_stats`].
    pub(crate) fn open_stats(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self.session_mut(tab).is_some_and(Session::open_stats) {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            self.sync_stats(tab, cx);
            cx.notify();
        }
    }

    /// Leaves the file history, the blame or the statistics page for the pane
    /// it was opened from.
    pub(crate) fn close_page(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self.session_mut(tab).is_some_and(Session::close_page) {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Reads the page on screen after a snapshot landed, only while it has
    /// nothing to show yet.
    fn sync_unfilled_pages(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let unfilled = self
            .windows
            .tab(tab)
            .is_some_and(|tab| match tab.session.pane() {
                Pane::FileHistory => !tab.session.file_history().landed(),
                Pane::Blame => {
                    tab.session.blame().blame().is_none() && tab.session.blame().failure().is_none()
                }
                _ => false,
            });
        if unfilled {
            self.sync_pages(tab, cx);
        }
    }

    /// Reads the file history list or the blame of the page on screen unless
    /// it is already in flight.
    fn sync_pages(&mut self, tab: TabId, cx: &mut Context<Self>) {
        if let Some(job) = self.session_mut(tab).and_then(Session::begin_history) {
            self.run_history(tab, job, cx);
        }
        if let Some(job) = self.session_mut(tab).and_then(Session::begin_blame) {
            self.run_blame(tab, job, cx);
        }
    }

    /// Computes the statistic of the statistics page unless one is already in
    /// flight.
    fn sync_stats(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(job) = self
            .session_mut(tab)
            .and_then(|session| session.begin_stats(SystemTime::now()))
        else {
            return;
        };
        self.run_stats(tab, job, cx);
    }

    /// Runs one page request; a late answer is dropped by the session, and the
    /// flag stops Git when the page is left or asks for another file.
    fn run_history(&mut self, tab: TabId, job: HistoryJob, cx: &mut Context<Self>) {
        let HistoryJob {
            request,
            call,
            cancel,
        } = job;
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let task = cx.background_spawn(async move {
            match call {
                HistoryCall::Path(call) => git_io::file_history(root, call, cancel)
                    .await
                    .map(HistoryAnswer::Path)
                    .map_err(|error| error.to_string()),
                HistoryCall::Lines(call) => git_io::line_history(root, call, cancel)
                    .await
                    .map(HistoryAnswer::Lines)
                    .map_err(|error| error.to_string()),
            }
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                let Some(session) = app.session_mut(tab) else {
                    return;
                };
                if session.apply_history(&request, outcome) {
                    app.sync_details(tab, cx);
                    app.sync_patch(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Runs one blame request under the rules of [`Self::run_history`].
    fn run_blame(&mut self, tab: TabId, job: BlameJob, cx: &mut Context<Self>) {
        let BlameJob { request, cancel } = job;
        let call = request.call();
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let task = cx.background_spawn(async move {
            git_io::blame(root, call, cancel)
                .await
                .map_err(|error| error.to_string())
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                let Some(session) = app.session_mut(tab) else {
                    return;
                };
                if session.apply_blame(&request, outcome) {
                    app.sync_details(tab, cx);
                    app.sync_patch(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Runs one statistic request under the rules of [`Self::run_history`].
    fn run_stats(&mut self, tab: TabId, job: StatsJob, cx: &mut Context<Self>) {
        let StatsJob { request, cancel } = job;
        let call = request.call(STATS_LIMIT);
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let task = cx.background_spawn(async move {
            git_io::stats(root, call, cancel)
                .await
                .map_err(|error| error.to_string())
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                if app
                    .session_mut(tab)
                    .is_some_and(|session| session.apply_stats(&request, outcome))
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Requests the comparison of the page's two picked rows unless it is
    /// already in flight or on screen.
    fn sync_history_comparison(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(request) = self
            .session_mut(tab)
            .and_then(Session::begin_history_comparison)
        else {
            return;
        };
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let base = DiffEnd::Commit(request.base.clone());
        let target = DiffEnd::Commit(request.target.clone());
        let task = cx.background_spawn(git_io::compare(root, base, target));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                let applied = app.session_mut(tab).is_some_and(|session| {
                    session.apply_history_comparison(
                        &request,
                        outcome.map_err(|error| error.to_string()),
                    )
                });
                if applied {
                    app.sync_patch(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Puts the path of the file on screen on the clipboard: as the repository
    /// names it, or absolute from the root.
    pub(crate) fn copy_file_path(
        &mut self,
        window: WindowId,
        absolute: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((root, path)) = self.session(window).and_then(|session| {
            Some((session.root()?, session.diff().target()?.entry.path.clone()))
        }) else {
            return;
        };
        let text = if absolute {
            root.join(path.to_os_string()).display().to_string()
        } else {
            path.to_string()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.notify(window, "Copied the path.", cx);
    }

    /// "Save As…": asks where to put a copy of the file on screen as a commit
    /// holds it, and writes it there — never into the repository, so the
    /// working tree stays what it is.
    pub(crate) fn save_file_copy(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some((root, end, path, name)) = self.session(window).and_then(|session| {
            let target = session.diff().target()?;
            let deleted = target.entry.kind == ChangeKind::Deleted;
            if !matches!(
                if deleted {
                    &target.base
                } else {
                    &target.target
                },
                DiffEnd::Commit(_)
            ) {
                return None;
            }
            let end = if deleted {
                target.base.clone()
            } else {
                target.target.clone()
            };
            let path = if deleted {
                target.entry.old_path.clone()
            } else {
                Some(target.entry.path.clone())
            }?;
            let name = path
                .as_str()
                .rsplit('/')
                .find(|part| !part.is_empty())
                .unwrap_or("file")
                .to_string();
            Some((session.root()?.to_path_buf(), end, path, name))
        }) else {
            return;
        };
        let answer = cx.prompt_for_new_path(&root, Some(name.as_str()));
        cx.spawn(async move |this, cx| {
            let picked = match answer.await {
                Ok(Ok(Some(path))) => Some(path),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    _ = this.update(cx, |app, cx| {
                        app.notify(
                            window,
                            &format!("Could not read the save dialog: {error}"),
                            cx,
                        )
                    });
                    None
                }
                Err(error) => {
                    _ = this.update(cx, |app, cx| {
                        app.notify(
                            window,
                            &format!("Could not read the save dialog: {error}"),
                            cx,
                        )
                    });
                    None
                }
            };
            let Some(target) = picked else {
                return;
            };
            if target.starts_with(&root) {
                _ = this.update(cx, |app, cx| {
                    app.notify(
                        window,
                        "Save the copy outside the repository; the working tree stays as it is.",
                        cx,
                    )
                });
                return;
            }
            let read = cx
                .background_spawn(async move {
                    git_io::blob(root, end, path, blob::MAX_BLOB_BYTES).await
                })
                .await;
            let shown = display_path(&target);
            let saved = match read {
                Ok(BlobRead::Present { bytes, .. }) => cx
                    .background_spawn(async move { std::fs::write(&target, &bytes) })
                    .await
                    .map_err(|error| error.to_string()),
                Ok(BlobRead::Missing) => Err("The commit holds no file at that path.".to_string()),
                Ok(BlobRead::TooLarge { size }) => Err(format!(
                    "The file is {size} bytes; a copy is saved only up to {} bytes.",
                    blob::MAX_BLOB_BYTES
                )),
                Err(failure) => Err(failure.to_string()),
            };
            _ = this.update(cx, |app, cx| match saved {
                Ok(()) => app.notify(window, &format!("Saved the copy to {shown}."), cx),
                Err(error) => app.notify(window, &error, cx),
            });
        })
        .detach();
    }

    /// Drops the comparison of the file history page; the selected row's
    /// details come back.
    pub(crate) fn clear_history_compare(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(Session::clear_history_compare)
        {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Moves the selection among the rows of the file history page and loads
    /// the details of the commit landed on.
    pub(crate) fn move_history_selection(
        &mut self,
        window: WindowId,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.move_history_selection(delta))
        {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Selects the row at `index` of the file history page, as a click does.
    pub(crate) fn select_history_index(
        &mut self,
        window: WindowId,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.select_history_index(index))
        {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// ⌘/Ctrl-click on the row at `index`: picks or drops an end of the page's
    /// comparison and runs it for two picks.
    pub(crate) fn toggle_history_end(
        &mut self,
        window: WindowId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.toggle_history_end(index))
        {
            self.sync_history_comparison(tab, cx);
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    pub(crate) fn swap_history_ends(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(Session::swap_history_ends)
        {
            self.sync_history_comparison(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Moves the selection among the blamed lines and loads the details of
    /// the commit behind the line landed on.
    pub(crate) fn move_blame_selection(
        &mut self,
        window: WindowId,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.move_blame_selection(delta))
        {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Selects the line at `index` of the blame, as a click does.
    pub(crate) fn select_blame_index(
        &mut self,
        window: WindowId,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.select_blame_index(index))
        {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Jumps to the next (`1`) or previous (`-1`) stretch of lines of another
    /// commit.
    pub(crate) fn jump_blame_block(
        &mut self,
        window: WindowId,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.jump_blame_block(delta))
        {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Selects the first line of the commit at `index` of the blame's commit
    /// list.
    pub(crate) fn select_blame_commit(
        &mut self,
        window: WindowId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.select_blame_commit(index))
        {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Changes a blame option; the blame on screen is read again for it.
    fn blame_option(
        &mut self,
        window: WindowId,
        change: impl FnOnce(&mut Session) -> bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self.session_mut(tab).is_some_and(change) {
            self.sync_pages(tab, cx);
            cx.notify();
        }
    }

    pub(crate) fn set_blame_ignore_whitespace(
        &mut self,
        window: WindowId,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        self.blame_option(
            window,
            |session| session.set_blame_ignore_whitespace(on),
            cx,
        );
    }

    pub(crate) fn set_blame_detect_movement(
        &mut self,
        window: WindowId,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        self.blame_option(window, |session| session.set_blame_detect_movement(on), cx);
    }

    pub(crate) fn toggle_blame_ignore(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.blame_option(window, Session::toggle_blame_ignore, cx);
    }

    /// Blames the file as it was before the selected line's commit: directly
    /// when the line names that version, else once Git named the parent.
    pub(crate) fn blame_older(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let mut opened = false;
        let step = self.session_mut(tab).map(|session| {
            let step = session.blame_older();
            if let Older::Previous { path, at } = &step {
                opened = session.open_blame(BlameSubject {
                    path: path.clone(),
                    at: Some(at.clone()),
                });
            }
            step
        });
        if opened {
            self.sync_pages(tab, cx);
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
            return;
        }
        if let Some(Older::Parent(oid)) = step {
            self.run_blame_parent(tab, oid, cx);
            return;
        }
        cx.notify();
    }

    /// Asks Git for the parent of `oid`; the file is blamed at it, or the page
    /// says the commit is the root.
    fn run_blame_parent(&mut self, tab: TabId, oid: CommitHash, cx: &mut Context<Self>) {
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let task = cx.background_spawn(git_io::blame_parent(root, oid.clone()));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                let Some(session) = app.session_mut(tab) else {
                    return;
                };
                if session.apply_blame_parent(&oid, outcome.map_err(|error| error.to_string())) {
                    app.sync_pages(tab, cx);
                    app.sync_details(tab, cx);
                    app.sync_patch(tab, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Steps back along the trail of files blamed before.
    pub(crate) fn blame_back(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.blame_navigation(window, Session::blame_back, cx);
    }

    /// Steps forward along the trail.
    pub(crate) fn blame_forward(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.blame_navigation(window, Session::blame_forward, cx);
    }

    fn blame_navigation(
        &mut self,
        window: WindowId,
        step: impl FnOnce(&mut Session) -> bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self.session_mut(tab).is_some_and(step) {
            self.sync_pages(tab, cx);
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Changes what the next statistic measures; the page computes it at once.
    fn stats_option(
        &mut self,
        window: WindowId,
        change: impl FnOnce(&mut Session) -> bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self.session_mut(tab).is_some_and(change) {
            self.sync_stats(tab, cx);
            cx.notify();
        }
    }

    pub(crate) fn set_stats_over(
        &mut self,
        window: WindowId,
        over: StatsOver,
        cx: &mut Context<Self>,
    ) {
        self.stats_option(window, |session| session.set_stats_over(over), cx);
    }

    pub(crate) fn set_stats_span(
        &mut self,
        window: WindowId,
        span: StatsSpan,
        cx: &mut Context<Self>,
    ) {
        self.stats_option(window, |session| session.set_stats_span(span), cx);
    }

    /// Computes the statistic again, as Enter on the page asks.
    pub(crate) fn refresh_stats(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        self.sync_stats(tab, cx);
    }

    /// Zooms the heat map into the directory `path` of the statistic.
    pub(crate) fn zoom_heat_into(
        &mut self,
        window: WindowId,
        path: String,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.zoom_heat_into(&path))
        {
            cx.notify();
        }
    }

    /// Zooms the heat map out one directory.
    pub(crate) fn zoom_heat_out(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self.session_mut(tab).is_some_and(Session::zoom_heat_out) {
            cx.notify();
        }
    }

    /// Runs one search request; a late answer is dropped by the session. The
    /// query is built by the state layer from the text the user typed, and
    /// nothing here adds a revision, an option or a pathspec to it.
    fn run_search(&mut self, tab: TabId, request: SearchRequest, cx: &mut Context<Self>) {
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let query = request.terms.to_git_query(SEARCH_LIMIT);
        let task = cx.background_spawn(git_io::search(root, query));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                let Some(session) = app.session_mut(tab) else {
                    return;
                };
                if session.apply_search(&request, outcome.map_err(|error| error.to_string())) {
                    app.sync_details(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Moves the selection among the hits of the search pane and loads the
    /// details of the hit landed on.
    pub(crate) fn select_search_hit(
        &mut self,
        window: WindowId,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.pane != Pane::Search || !session.select_search_hit(delta) {
            return;
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// Selects the hit at `index` of the list and shows its details; a click
    /// or a double-click on a row starts here.
    pub(crate) fn select_search_index(
        &mut self,
        window: WindowId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if !session.select_search_index(index) {
            return;
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// Removes the selected hit from the list and shows the details of the
    /// hit that takes its place.
    pub(crate) fn remove_search_hit(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.pane != Pane::Search || !session.remove_search_hit() {
            return;
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// Switches the search between the history of HEAD and every branch; the
    /// next search walks the other scope.
    pub(crate) fn set_search_all_branches(
        &mut self,
        window: WindowId,
        all_branches: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .active_tab(window)
            .and_then(|tab| self.session_mut(tab))
        else {
            return;
        };
        session.set_search_all_branches(all_branches);
        cx.notify();
    }

    /// Puts the recent search at `index` back into the form.
    pub(crate) fn use_recent_search(
        &mut self,
        window: WindowId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .active_tab(window)
            .and_then(|tab| self.session_mut(tab))
        else {
            return;
        };
        if session.use_recent_search(index) {
            cx.notify();
        }
    }

    /// One key for the search field the platform focused; the form keeps its
    /// own field focus in step with it, so Tab steps on from the field that
    /// was clicked.
    pub(crate) fn search_field_key(
        &mut self,
        window: WindowId,
        field: SearchField,
        key: Key,
        cx: &mut Context<Self>,
    ) -> SearchEdit {
        let Some(session) = self
            .active_tab(window)
            .and_then(|tab| self.session_mut(tab))
        else {
            return SearchEdit::None;
        };
        session.focus_search_field(field);
        let edit = session.search_field_key(key);
        cx.notify();
        edit
    }

    /// Steps the search form's field focus the way Tab does; the view focuses
    /// the field that follows.
    pub(crate) fn move_search_focus(
        &mut self,
        window: WindowId,
        backward: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .active_tab(window)
            .and_then(|tab| self.session_mut(tab))
        else {
            return;
        };
        session.move_search_focus(backward);
        cx.notify();
    }

    /// One key for the filter field of the sidebar's refs; see
    /// [`Session::ref_filter_key`].
    pub(crate) fn ref_filter_key(
        &mut self,
        window: WindowId,
        key: Key,
        cx: &mut Context<Self>,
    ) -> FindEdit {
        let Some(session) = self
            .active_tab(window)
            .and_then(|tab| self.session_mut(tab))
        else {
            return FindEdit::Ignored;
        };
        let edit = session.ref_filter_key(key);
        cx.notify();
        edit
    }

    /// Shows `message` in the banner of the window, as a notice to dismiss.
    pub(crate) fn notify(&mut self, window: WindowId, message: &str, cx: &mut Context<Self>) {
        let Some(session) = self
            .active_tab(window)
            .and_then(|tab| self.session_mut(tab))
        else {
            return;
        };
        session.set_notice(Some(message.to_string()));
        cx.notify();
    }

    /// Reveals the selected hit in the history: selects it when it is loaded,
    /// else offers to start the history from it.
    pub(crate) fn locate_hit(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(oid) = self.session(window).and_then(|session| {
            session
                .search()
                .selected_hit()
                .map(|hit| CommitHash(hit.oid.clone()))
        }) else {
            return;
        };
        self.locate_commit(window, &oid, "The commit", cx);
    }

    /// Starts the history from the commit the notice offered: the walk is
    /// limited to it and the history pane shows its commits.
    pub(crate) fn show_history_from_offer(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(oid) = self
            .session_mut(tab)
            .and_then(|session| session.take_scope_offer())
        else {
            return;
        };
        // A complete object id is a legal starting point: `pitui_git` accepts
        // one like a ref name, and it names exactly the commit located.
        self.set_scope(window, Some(vec![oid.0]), cx);
        self.show_pane(window, Pane::History, cx);
        cx.notify();
    }

    /// `position` is a row of the list as drawn, folded rows not counted; a
    /// row of the reflog while it is listed.
    pub(crate) fn select_index(
        &mut self,
        window: WindowId,
        position: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let changed = if session.reflog_open() {
            session.select_reflog(Some(position))
        } else {
            session.select_visible(position)
        };
        if !changed {
            return;
        }
        self.scroll_handle(tab)
            .scroll_to_item(position, ScrollStrategy::Nearest);
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// Folds or unfolds the merge at `position`; other rows never fold.
    pub(crate) fn toggle_fold_at(
        &mut self,
        window: WindowId,
        position: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let changed = match session.visible().get(position).copied() {
            Some(index) if session.is_collapsed(index) => session.expand(index),
            Some(index) => session.collapse(index),
            None => false,
        };
        if changed {
            self.keep_visible(tab, cx);
        }
    }

    pub(crate) fn toggle_fold(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.pane != Pane::History {
            return;
        }
        if session.toggle_fold() {
            self.keep_visible(tab, cx);
        }
    }

    pub(crate) fn fold_all(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.fold_all() {
            self.keep_visible(tab, cx);
        }
    }

    pub(crate) fn unfold_all(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.unfold_all() {
            self.keep_visible(tab, cx);
        }
    }

    /// After a fold: the selection stays on screen, details follow it.
    fn keep_visible(&mut self, tab: TabId, cx: &mut Context<Self>) {
        if let Some(position) = self
            .windows
            .tab(tab)
            .and_then(|tab| tab.session.selected_visible_position())
        {
            self.scroll_handle(tab)
                .scroll_to_item(position, ScrollStrategy::Nearest);
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// Limits the history to `scope` starting points (`None` is every ref)
    /// and reloads. The scope is a reading filter: nothing is checked out.
    pub(crate) fn set_scope(
        &mut self,
        window: WindowId,
        scope: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.set_scope(scope) {
            self.load(tab, cx);
        }
    }

    pub(crate) fn toggle_first_parent(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.toggle_first_parent() {
            self.load(tab, cx);
        }
    }

    /// Reveals a branch tip or a search hit inside the loaded snapshot. This
    /// only moves the selection: the desktop client never checks out a branch.
    /// A commit outside the loaded history is offered as the starting point of
    /// the walk instead.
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
                session.offer_scope(
                    tip.clone(),
                    format!(
                        "{branch} is at {}, which is outside the {loaded} loaded commits.",
                        tip.short()
                    ),
                );
            }
        }
        if let Some(index) = index {
            // A tip on a folded side line is what the user asked to see, so
            // the fold that hides it gives way.
            if session.visible_position(index).is_none() {
                session.unfold_all();
            }
            session.select(Some(index));
            if let Some(position) = session.visible_position(index) {
                self.scroll_handle(tab)
                    .scroll_to_item(position, ScrollStrategy::Center);
            }
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// Moves the selection by rows of the list on screen: the history, or the
    /// hits of the search pane.
    pub(crate) fn move_selection(
        &mut self,
        window: WindowId,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let step = delta.clamp(i32::MIN as isize, i32::MAX as isize) as i32;
        match self.session(window).map(|session| session.pane()) {
            Some(Pane::Search) => {
                self.select_search_hit(window, step, cx);
                return;
            }
            Some(Pane::FileHistory) => {
                self.move_history_selection(window, step, cx);
                return;
            }
            Some(Pane::Blame) => {
                self.move_blame_selection(window, step, cx);
                return;
            }
            Some(Pane::Stats) => return,
            _ => {}
        }
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.pane != Pane::History {
            return;
        }
        let moved = if session.reflog_open() {
            session.move_reflog_selection(delta)
        } else {
            session.move_selection(delta)
        };
        if !moved {
            return;
        }
        let position = if session.reflog_open() {
            session.reflog_selected()
        } else {
            session.selected_visible_position()
        };
        if let Some(position) = position {
            self.scroll_handle(tab)
                .scroll_to_item(position, ScrollStrategy::Nearest);
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// The four copy actions name the commit the pane shows: the selected
    /// history row, or the selected hit while the search pane is on screen.
    pub(crate) fn copy_oid(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let oid = self
            .session(window)
            .and_then(Session::commit_text)
            .map(|commit| commit.oid.0);
        self.copy_text(window, oid, Copied::Oid, cx);
    }

    pub(crate) fn copy_subject(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let subject = self
            .session(window)
            .and_then(Session::commit_text)
            .map(|commit| commit.subject);
        self.copy_text(window, subject, Copied::Subject, cx);
    }

    /// The whole message; the details hold it once loaded, until then the
    /// subject and body the history row carries.
    pub(crate) fn copy_message(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let message = self.session(window).and_then(|session| {
            let commit = session.commit_text()?;
            Some(match session.details() {
                Some(details) if details.oid == commit.oid => details.message.clone(),
                _ if !commit.body.trim().is_empty() => {
                    format!("{}\n\n{}", commit.subject, commit.body)
                }
                _ => commit.subject.clone(),
            })
        });
        self.copy_text(window, message, Copied::Message, cx);
    }

    pub(crate) fn copy_author(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let author = self
            .session(window)
            .and_then(Session::commit_text)
            .map(|commit| format!("{} <{}>", commit.author, commit.author_email));
        self.copy_text(window, author, Copied::Author, cx);
    }

    fn copy_text(
        &mut self,
        window: WindowId,
        text: Option<String>,
        what: Copied,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = text else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if let Some(tab) = self.active_tab(window)
            && let Some(session) = self.session_mut(tab)
        {
            session.mark_copied(what);
        }
        cx.notify();
    }

    /// Exports what `request` names from the active tab's repository — Git
    /// writes the patch, never the viewer — to `destination`: the clipboard
    /// takes it as text, a file is asked for first, named after what is
    /// exported, and written where the user said. The Patch menu closes with
    /// the choice.
    pub(crate) fn export_patch(
        &mut self,
        window: WindowId,
        request: ExportRequest,
        destination: Destination,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self
            .session(window)
            .and_then(Session::root)
            .map(Path::to_path_buf)
        else {
            return;
        };
        if let Some(tab) = self.active_tab(window)
            && let Some(session) = self.session_mut(tab)
        {
            session.set_patch_menu_open(false);
        }
        let name = patches::suggested_name(&request, &root);
        let task = cx.background_spawn(git_io::export(root, request));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                app.accept_patch_export(window, outcome, destination, &name, cx)
            });
        })
        .detach();
    }

    /// Hands an exported patch to the clipboard, or asks where to save it and
    /// writes it there; what Git refused to export is said in the notice.
    fn accept_patch_export(
        &mut self,
        window: WindowId,
        outcome: Result<Exported, PatchError>,
        destination: Destination,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let exported = match outcome {
            Ok(exported) => exported,
            Err(error) => {
                self.notify(window, &error.to_string(), cx);
                return;
            }
        };
        if destination == Destination::Clipboard {
            cx.write_to_clipboard(ClipboardItem::new_string(
                String::from_utf8_lossy(&exported.bytes).into_owned(),
            ));
            self.notify(window, "Copied the patch to the clipboard.", cx);
            return;
        }
        let Some(root) = self
            .session(window)
            .and_then(Session::root)
            .map(Path::to_path_buf)
        else {
            return;
        };
        let answer = cx.prompt_for_new_path(&root, Some(name));
        cx.spawn(async move |this, cx| {
            let picked = match answer.await {
                Ok(Ok(Some(path))) => Some(path),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    _ = this.update(cx, |app, cx| {
                        app.notify(
                            window,
                            &format!("Could not read the save dialog: {error}"),
                            cx,
                        )
                    });
                    None
                }
                Err(error) => {
                    _ = this.update(cx, |app, cx| {
                        app.notify(
                            window,
                            &format!("Could not read the save dialog: {error}"),
                            cx,
                        )
                    });
                    None
                }
            };
            let Some(path) = picked else {
                return;
            };
            let shown = display_path(&path);
            let written = cx
                .background_spawn(async move {
                    std::fs::write(&path, &exported.bytes)
                        .map_err(|error| format!("{}: {error}", path.display()))
                })
                .await;
            _ = this.update(cx, |app, cx| match written {
                Ok(()) => {
                    app.notify(window, &format!("Saved the patch to {shown}."), cx);
                }
                Err(error) => app.notify(window, &error, cx),
            });
        })
        .detach();
    }

    /// "Apply Patch…": asks for a patch file and offers it for import.
    pub(crate) fn choose_patch_file(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose a patch".into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = match answer.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    _ = this.update(cx, |app, cx| {
                        app.notify(
                            window,
                            &format!("Could not read the file picker: {error}"),
                            cx,
                        )
                    });
                    None
                }
                Err(error) => {
                    _ = this.update(cx, |app, cx| {
                        app.notify(
                            window,
                            &format!("Could not read the file picker: {error}"),
                            cx,
                        )
                    });
                    None
                }
            };
            if let Some(path) = picked {
                _ = this.update(cx, |app, cx| app.offer_patch_file(window, path, cx));
            }
        })
        .detach();
    }

    /// Offers the patch file at `path` — picked or dropped — for import: read
    /// in the background, then asked of Git.
    pub(crate) fn offer_patch_file(
        &mut self,
        window: WindowId,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_spawn(async move {
            let read = patches::read_patch_file(&path);
            (path, read)
        });
        cx.spawn(async move |this, cx| {
            let (path, read) = task.await;
            _ = this.update(cx, |app, cx| match read {
                Ok(bytes) => app.open_patch_import(window, path.display().to_string(), bytes, cx),
                Err(error) => app.notify(window, &error, cx),
            });
        })
        .detach();
    }

    /// Offers `bytes` from `source` for import and asks Git what they would
    /// do; the dialog shows the answer once it lands.
    pub(crate) fn open_patch_import(
        &mut self,
        window: WindowId,
        source: String,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if bytes.len() > patches::MAX_PATCH_BYTES {
            self.notify(
                window,
                &format!(
                    "The patch is larger than the {} MiB Git is asked to read.",
                    patches::MAX_PATCH_BYTES / (1024 * 1024)
                ),
                cx,
            );
            return;
        }
        if !self
            .session_mut(tab)
            .is_some_and(|session| session.open_patch_import(source, bytes))
        {
            return;
        }
        self.run_patch_preview(tab, cx);
        cx.notify();
    }

    /// Asks Git what the patch on offer would do to the repository; the
    /// answer lands in the dialog.
    fn run_patch_preview(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some((root, patch)) = self.session_mut(tab).and_then(|session| {
            Some((
                session.root()?.to_path_buf(),
                session.patch_import()?.bytes.clone(),
            ))
        }) else {
            return;
        };
        let task = cx.background_spawn(git_io::preview(root, patch));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                let shown = app.session_mut(tab).is_some_and(|session| {
                    session.set_patch_preview(outcome.map_err(|error| error.to_string()))
                });
                if shown {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Closes the import dialog without applying anything.
    pub(crate) fn close_patch_import(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_session_action(window, Session::close_patch_import, cx);
    }

    /// Applies the patch on offer, or turns it into commits, when Git said it
    /// goes through: the dialog closes and the queue runs the write.
    pub(crate) fn import_patch(
        &mut self,
        window: WindowId,
        mode: ImportMode,
        cx: &mut Context<Self>,
    ) {
        self.run_write_action(window, |session| session.import_patch(mode), cx);
    }

    /// ⌘/Ctrl+V outside a text field: the clipboard is offered as a patch when
    /// it holds one, and the notice says when it holds none.
    pub(crate) fn paste_patch(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|text| patches::looks_like_patch(text));
        let Some(text) = text else {
            self.notify(window, "The clipboard holds no patch.", cx);
            return;
        };
        self.open_patch_import(window, "Clipboard".to_string(), text.into_bytes(), cx);
    }

    /// Folds or opens the details pane; a held preview ends with it.
    pub(crate) fn toggle_details(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if let Some(session) = self.session_mut(tab) {
            session.toggle_details();
        }
        cx.notify();
    }

    /// Space shows the details while it is held, pane open or not.
    pub(crate) fn set_previewing(
        &mut self,
        window: WindowId,
        previewing: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_previewing(previewing));
        if changed {
            cx.notify();
        }
    }

    pub(crate) fn cycle_layout(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if let Some(session) = self.session_mut(tab) {
            session.cycle_layout();
        }
        cx.notify();
    }

    /// `ratio` is the share of the column the commit list keeps.
    pub(crate) fn set_details_ratio(
        &mut self,
        window: WindowId,
        ratio: f64,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_details_ratio(ratio));
        if changed {
            cx.notify();
        }
    }

    pub(crate) fn reset_details_ratio(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.reset_details_ratio());
        if changed {
            cx.notify();
        }
    }

    /// ⌘/Ctrl-click on the row at `position`: the second end of a comparison.
    pub(crate) fn toggle_end_at(
        &mut self,
        window: WindowId,
        position: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.toggle_end(position));
        if changed {
            self.sync_comparison(tab, cx);
            cx.notify();
        }
    }

    pub(crate) fn swap_ends(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.swap_ends());
        if changed {
            self.sync_comparison(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    pub(crate) fn clear_compare(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.clear_compare());
        if changed {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Diff: the file list of a merge against another parent.
    pub(crate) fn set_details_parent(
        &mut self,
        window: WindowId,
        parent: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_details_parent(parent));
        if changed {
            self.sync_details(tab, cx);
            cx.notify();
        }
    }

    /// Jumps to parent `parent` of the selected commit, remembering the way
    /// back.
    pub(crate) fn go_to_parent(&mut self, window: WindowId, parent: usize, cx: &mut Context<Self>) {
        let target = self
            .session(window)
            .and_then(|session| session.selected_row())
            .and_then(|row| row.parents.get(parent))
            .cloned();
        if let Some(target) = target {
            self.jump_to(window, &target, cx);
        }
    }

    /// Selects a commit that a link named, keeping the navigation history.
    pub(crate) fn jump_to(&mut self, window: WindowId, oid: &CommitHash, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(index) = session.navigate_to(oid) else {
            session.set_notice(Some(format!(
                "{} is outside the loaded history. Load more history to reach it.",
                oid.short()
            )));
            cx.notify();
            return;
        };
        if let Some(position) = session.visible_position(index) {
            self.scroll_handle(tab)
                .scroll_to_item(position, ScrollStrategy::Center);
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    pub(crate) fn go_back(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.step_history(window, Session::go_back, cx);
    }

    pub(crate) fn go_forward(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.step_history(window, Session::go_forward, cx);
    }

    fn step_history(
        &mut self,
        window: WindowId,
        step: fn(&mut Session) -> Option<CommitHash>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(_) = step(session) else {
            return;
        };
        if let Some(position) = session.selected_visible_position() {
            self.scroll_handle(tab)
                .scroll_to_item(position, ScrollStrategy::Center);
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// Escape answers a waiting question with no first — nothing runs and the
    /// chosen lines stay — then closes the patch waiting for import, then the
    /// Patch menu, then the Ignore menu, then the file filter, then the find
    /// field, then the conflict assistant, then clears the comparison, then a
    /// held preview, then the chosen lines, then the notice, so one key steps
    /// back through whatever is on top.
    pub(crate) fn escape(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let selected = self.selected_file_of(tab);
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let mut moved = false;
        // The question of a destructive operation sits over a dialog it was
        // opened from, so it answers first.
        let closed = session.cancel_confirm()
            || session.cancel_ref_dialog()
            || session.close_patch_import()
            || session.set_patch_menu_open(false)
            || session.set_ignore_open(false)
            || session.set_file_filter_open(false)
            || session.set_find_open(false);
        if closed {
            cx.notify();
            return;
        }
        // The merge editor closes before the assistant under it does; with edits
        // in it, the question whether to discard them waits instead.
        if session.merge_editor_open() {
            _ = session.close_merge_editor();
            cx.notify();
            return;
        }
        if session.close_assistant() || session.clear_history_compare() || session.clear_compare() {
            cx.notify();
            return;
        }
        // The file history, the blame and the statistics pages leave for the
        // pane they were opened from before anything under them is touched.
        if session.close_page() {
            self.sync_details(tab, cx);
            self.sync_patch(tab, cx);
            cx.notify();
            return;
        }
        if session.set_previewing(false) || session.clear_selection() {
            moved = session
                .selected_entry()
                .map(|(_, entry)| entry.path.clone())
                != selected;
            cx.notify();
        } else if session.notice().is_some() {
            session.set_notice(None);
            cx.notify();
        }
        if moved {
            self.sync_patch(tab, cx);
        }
    }

    /// Requests the files of the comparison on screen unless they are already
    /// shown or already in flight for its ends.
    fn sync_comparison(&mut self, tab: TabId, cx: &mut Context<Self>) {
        self.sync_history_comparison(tab, cx);
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(request) = session.begin_comparison() else {
            return;
        };
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        let base = DiffEnd::Commit(request.base.clone());
        let target = DiffEnd::Commit(request.target.clone());
        let task = cx.background_spawn(git_io::compare(root, base, target));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                if app.windows.apply_comparison(tab, &request, outcome) {
                    app.sync_patch(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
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

    /// Requests the details of the commit the pane shows — the selected row,
    /// or the selected hit of the search pane — unless they are already on
    /// screen or already in flight for it.
    fn sync_details(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(oid) = session.details_target() else {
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
        let task = cx.background_spawn(git_io::load_details(root, oid, request.parent));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                if app.windows.apply_details(tab, &request, outcome) {
                    app.sync_patch(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Requests the patch of the selected file unless it is already on screen
    /// or already in flight for it, and keeps the pictures of a binary file in
    /// step with what the patch says about it.
    fn sync_patch(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let request = self.session_mut(tab).and_then(Session::begin_patch);
        if let Some(request) = request {
            self.run_patch(tab, request, cx);
        }
        self.sync_image(tab, cx);
    }

    /// Brings the pictures of a binary file on screen, or clears them when the
    /// file on screen is text, and runs whatever jobs the view queued.
    fn sync_image(&mut self, tab: TabId, cx: &mut Context<Self>) {
        if let Some(session) = self.session_mut(tab) {
            session.begin_image();
        }
        self.run_image_requests(tab, cx);
    }

    /// Drains the jobs the image view queued, each on the background executor;
    /// a response applies the layers or the load and the next job is looked
    /// for, as a landed load queues the layers of the current mode.
    fn run_image_requests(&mut self, tab: TabId, cx: &mut Context<Self>) {
        loop {
            let Some(session) = self.session_mut(tab) else {
                return;
            };
            let Some(request) = session.take_image_request() else {
                return;
            };
            let Some(root) = session.root().map(|root| root.to_path_buf()) else {
                return;
            };
            let parts = session.image_parts();
            match &request {
                ImageRequest::Load { target, .. } => {
                    self.run_image_load(tab, root, request.clone(), target.clone(), cx)
                }
                ImageRequest::Composite { mode, .. } => {
                    let Some(parts) = parts else {
                        return;
                    };
                    self.run_image_composite(tab, request.clone(), parts, *mode, cx)
                }
            }
        }
    }

    /// Reads and decodes both ends of `target` off the UI thread; a late
    /// answer is dropped by the session.
    fn run_image_load(
        &mut self,
        tab: TabId,
        root: PathBuf,
        request: ImageRequest,
        target: DiffTarget,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_spawn(image_io::load(root, target));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                let Some(session) = app.session_mut(tab) else {
                    return;
                };
                if session.apply_image_load(&request, outcome) {
                    app.run_image_requests(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Builds the layers of `mode` from the pictures on screen off the UI
    /// thread; a late answer is dropped by the session.
    fn run_image_composite(
        &mut self,
        tab: TabId,
        request: ImageRequest,
        parts: CompositeParts,
        mode: ImageMode,
        cx: &mut Context<Self>,
    ) {
        let task = cx
            .background_spawn(async move { image_io::composite(parts.0, parts.1, parts.2, mode) });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let layers = task.await;
            _ = this.update(cx, |app, cx| {
                let Some(session) = app.session_mut(tab) else {
                    return;
                };
                if session.apply_image_layers(&request, layers) {
                    app.run_image_requests(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Shows the pictures of the binary file on screen in `mode`; the layers
    /// the mode needs are requested when they are not on screen.
    pub(crate) fn set_image_mode(
        &mut self,
        window: WindowId,
        mode: ImageMode,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_image_mode(mode));
        if changed {
            self.run_image_requests(tab, cx);
            cx.notify();
        }
    }

    /// Moves the divider of a swipe to `fraction` of the width from the left.
    pub(crate) fn set_image_swipe(
        &mut self,
        window: WindowId,
        fraction: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_image_swipe(fraction));
        if changed {
            cx.notify();
        }
    }

    /// Asks for the pictures of the file on screen again after Git failed.
    pub(crate) fn retry_image(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if let Some(session) = self.session_mut(tab) {
            session.retry_image();
        }
        self.run_image_requests(tab, cx);
        cx.notify();
    }

    /// Reveals the file on screen in Finder or Explorer when the working tree
    /// has it; otherwise the status bar says it does not.
    pub(crate) fn reveal_selected_file(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(target) = session.diff().target() else {
            return;
        };
        let Some(root) = session.root() else {
            return;
        };
        let path = root.join(target.entry.path.to_os_string());
        let notice =
            (!path.is_file()).then(|| String::from("The file is not in the working tree."));
        if notice.is_none() {
            cx.reveal_path(&path);
        }
        let _ = session;
        if let Some(notice) = notice {
            if let Some(session) = self.session_mut(tab) {
                session.set_notice(Some(notice));
            }
            cx.notify();
        }
    }

    /// Runs one patch request; a late answer is dropped by the session.
    fn run_patch(&mut self, tab: TabId, request: PatchRequest, cx: &mut Context<Self>) {
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let task = cx.background_spawn(git_io::patch(root, request.clone()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                let Some(session) = app.session_mut(tab) else {
                    return;
                };
                if session.apply_patch(&request, outcome) {
                    let _ = session;
                    app.sync_image(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Folds or unfolds every directory of the file column; the selection
    /// stays on its file if that is still shown.
    pub(crate) fn fold_file_column(
        &mut self,
        window: WindowId,
        unfold: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let changed = if unfold {
            session.files_mut().expand_all()
        } else {
            session.files_mut().collapse_all()
        };
        let selection = session.sync_file_selection(false);
        if changed || selection {
            cx.notify();
        }
    }

    /// Folds or unfolds the directory at `row`; file rows are selected instead.
    pub(crate) fn toggle_file_row(&mut self, window: WindowId, row: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let clicked = session.files().file_at(row).is_some();
        let changed = if clicked {
            session.select_file_row(Some(row))
        } else {
            let toggled = session.files_mut().toggle(row);
            let selection = session.sync_file_selection(true);
            toggled || selection
        };
        if changed {
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Moves the selection of the file column by file rows.
    pub(crate) fn move_file_selection(
        &mut self,
        window: WindowId,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.move_file_selection(delta));
        if changed {
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Steps the arrangement of the file column: tree → list → combined.
    pub(crate) fn cycle_file_view(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self.session_mut(tab).is_some_and(|session| {
            let next = match session.files().view() {
                FileView::Tree => FileView::List,
                FileView::List => FileView::Combined,
                FileView::Combined => FileView::Tree,
            };
            let changed = session.files_mut().set_view(next);
            let selection = session.sync_file_selection(true);
            changed || selection
        });
        if changed {
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Switches the file column between path and status order.
    pub(crate) fn toggle_file_sort(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self.session_mut(tab).is_some_and(|session| {
            let next = match session.files().sort() {
                FileSort::Path => FileSort::Status,
                FileSort::Status => FileSort::Path,
            };
            let changed = session.files_mut().set_sort(next);
            let selection = session.sync_file_selection(true);
            changed || selection
        });
        if changed {
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Switches the details pane between the commit page and its files.
    pub(crate) fn show_details_page(
        &mut self,
        window: WindowId,
        page: DetailsPage,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.show_details_page(page));
        if changed {
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// New options for the patch; Git is asked again when they change what it
    /// would print.
    pub(crate) fn set_diff_options(
        &mut self,
        window: WindowId,
        options: DiffOptions,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let request = session.set_diff_options(options);
        if let Some(request) = request {
            self.run_patch(tab, request, cx);
        }
        cx.notify();
    }

    /// Column budget for wrapping, measured by the view; the rows follow it.
    pub(crate) fn set_diff_wrap_width(
        &mut self,
        window: WindowId,
        columns: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_diff_wrap_width(columns));
        if changed {
            cx.notify();
        }
    }

    /// Where the patch column of `tab` was scrolled to for the file it drew
    /// last; the view keeps the offset and tells the session before the file
    /// or the tab moves.
    pub(crate) fn remember_diff_scroll(&mut self, tab: TabId, target: &DiffTarget, row: usize) {
        if let Some(session) = self.session_mut(tab) {
            session.remember_diff_scroll_for(target, row);
        }
    }

    /// Scrolls the patch to its next or previous hunk, counting from the first
    /// row on screen.
    pub(crate) fn jump_hunk(&mut self, window: WindowId, forward: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let from = self.diff_scrolls(tab).scroll_row();
        let Some(row) = self
            .session_mut(tab)
            .and_then(|session| session.jump_hunk(from, forward))
        else {
            return;
        };
        self.diff_scrolls(tab).scroll_to_row(row);
        cx.notify();
    }

    /// Opens or closes the find field of the patch column.
    pub(crate) fn set_find_open(&mut self, window: WindowId, open: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_find_open(open));
        if changed {
            cx.notify();
        }
    }

    /// A key typed into the find field; a submitted query scrolls to its
    /// next or previous match.
    pub(crate) fn find_key(
        &mut self,
        window: WindowId,
        key: Key,
        cx: &mut Context<Self>,
    ) -> FindEdit {
        let Some(tab) = self.active_tab(window) else {
            return FindEdit::Ignored;
        };
        let Some(session) = self.session_mut(tab) else {
            return FindEdit::Ignored;
        };
        let edit = session.find_key(key);
        if let FindEdit::Submitted { .. } = edit
            && let Some(row) = session
                .diff()
                .find()
                .current
                .and_then(|current| session.diff().find().matches.get(current).map(|m| m.0))
        {
            self.diff_scrolls(tab).scroll_to_row(row);
        }
        cx.notify();
        edit
    }

    /// Steps through the matches of the find field with its ▲ ▼ buttons.
    pub(crate) fn find_jump(&mut self, window: WindowId, forward: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(row) = self
            .session_mut(tab)
            .and_then(|session| session.find_jump(forward))
        else {
            return;
        };
        self.diff_scrolls(tab).scroll_to_row(row);
        cx.notify();
    }

    /// Opens or closes the file column's filter field; closing lifts the
    /// filter, so the selection and the patch follow what is listed again.
    pub(crate) fn set_file_filter_open(
        &mut self,
        window: WindowId,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_file_filter_open(open));
        if changed {
            self.sync_patch(tab, cx);
            cx.notify();
        }
    }

    /// Closes the file column's filter field, lifting the filter with it.
    pub(crate) fn close_file_filter(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.set_file_filter_open(window, false, cx);
    }

    /// A key typed into the file column's filter field; new text narrows the
    /// column, Enter steps through the files it still lists, and the patch
    /// follows the selection.
    pub(crate) fn file_filter_key(
        &mut self,
        window: WindowId,
        key: Key,
        cx: &mut Context<Self>,
    ) -> FindEdit {
        let Some(tab) = self.active_tab(window) else {
            return FindEdit::Ignored;
        };
        let edit = self
            .session_mut(tab)
            .map(|session| session.file_filter_key(key))
            .unwrap_or(FindEdit::Ignored);
        if edit != FindEdit::Ignored {
            self.sync_patch(tab, cx);
        }
        cx.notify();
        edit
    }

    /// The selected file's path, so a lifted filter can be told apart from a
    /// selection that silently moved to another row of the rebuilt column.
    fn selected_file_of(&self, tab: TabId) -> Option<GitPath> {
        self.windows.tab(tab).and_then(|tab| {
            tab.session
                .selected_entry()
                .map(|(_, entry)| entry.path.clone())
        })
    }

    /// Asks for the patch again after Git refused it.
    pub(crate) fn retry_patch(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(request) = self
            .session_mut(tab)
            .and_then(|session| session.retry_patch())
        else {
            return;
        };
        self.run_patch(tab, request, cx);
    }

    // Local changes: status options, marks, write actions, Ignore menu ------

    /// Lists or hides the untracked files of the active tab and loads again.
    pub(crate) fn set_show_untracked(
        &mut self,
        window: WindowId,
        show: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.set_show_untracked(show))
        {
            self.load(tab, cx);
        }
    }

    /// Lists or hides the ignored files of the active tab and loads again.
    pub(crate) fn set_show_ignored(
        &mut self,
        window: WindowId,
        show: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.set_show_ignored(show))
        {
            self.load(tab, cx);
        }
    }

    /// Marks or unmarks the file at `row`; the marks are what the next write
    /// action acts on.
    pub(crate) fn toggle_file_mark(
        &mut self,
        window: WindowId,
        row: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.toggle_row_mark(row))
        {
            cx.notify();
        }
    }

    /// Marks every file from the selected one to `row` and selects `row`; the
    /// patch follows the selection.
    pub(crate) fn extend_file_mark(
        &mut self,
        window: WindowId,
        row: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let selected = self.selected_file_of(tab);
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.extend_file_mark(row));
        if !changed {
            return;
        }
        if self.selected_file_of(tab) != selected {
            self.sync_patch(tab, cx);
        }
        cx.notify();
    }

    /// Drops every mark; the selection stays.
    pub(crate) fn clear_marks(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.clear_marks())
        {
            cx.notify();
        }
    }

    /// Unstages the marked or selected files that are staged and stages the
    /// others.
    pub(crate) fn toggle_stage_selected(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_write_action(window, Session::toggle_stage_selected, cx);
    }

    /// Stages the marked or selected files.
    pub(crate) fn stage_selected(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_write_action(window, Session::stage_selected, cx);
    }

    /// Unstages the marked or selected files.
    pub(crate) fn unstage_selected(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_write_action(window, Session::unstage_selected, cx);
    }

    /// Stages every change of the working tree, marks or not.
    pub(crate) fn stage_all(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_write_action(window, Session::stage_all, cx);
    }

    /// Unstages every staged change, marks or not.
    pub(crate) fn unstage_all(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_write_action(window, Session::unstage_all, cx);
    }

    /// Untracks the marked or selected files, keeping them on disk.
    pub(crate) fn untrack_selected(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_write_action(window, Session::untrack_selected, cx);
    }

    /// Stages or unstages the file at `row` alone; the selection stays.
    pub(crate) fn toggle_stage_row(
        &mut self,
        window: WindowId,
        row: usize,
        cx: &mut Context<Self>,
    ) {
        self.run_write_action(window, |session| session.toggle_stage_row(row), cx);
    }

    /// Stages the change lines chosen in the patch on screen.
    pub(crate) fn stage_lines(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_write_action(window, Session::stage_lines, cx);
    }

    /// Unstages the change lines chosen in the patch on screen.
    pub(crate) fn unstage_lines(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_write_action(window, Session::unstage_lines, cx);
    }

    /// Asks before the change lines chosen in the patch on screen are discarded,
    /// with a copy of them saved under the user's data directory when there is
    /// one.
    pub(crate) fn discard_lines(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let backup = self.backup_dir();
        self.run_session_action(window, |session| session.discard_lines(backup), cx);
    }

    /// Asks before the marked or selected files lose what the working tree
    /// holds, with a copy saved under the user's data directory when there is
    /// one.
    pub(crate) fn discard_files(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let backup = self.backup_dir();
        self.run_session_action(window, move |session| session.discard_files(backup), cx);
    }

    /// Asks before `paths` take the content `oid` holds.
    pub(crate) fn restore_files(
        &mut self,
        window: WindowId,
        paths: Vec<GitPath>,
        oid: CommitHash,
        subject: String,
        cx: &mut Context<Self>,
    ) {
        let backup = self.backup_dir();
        self.run_session_action(
            window,
            move |session| session.restore_files(paths, oid, subject, backup),
            cx,
        );
    }

    /// Changes what the restore the dialog asks about writes.
    pub(crate) fn set_restore_target(
        &mut self,
        window: WindowId,
        target: RestoreTarget,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(
            window,
            move |session| session.set_restore_target(target),
            cx,
        );
    }

    /// Runs the destructive operation the dialog asks about, and starts the
    /// queue it joins. Taking a side is a ref job and closing the merge editor
    /// is the session's own; both are run here from what was agreed to.
    pub(crate) fn confirm_pending(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(kind) = session.confirm_pending() else {
            return;
        };
        let mut refs = false;
        match &kind {
            ConfirmKind::ResolveSide { side, paths, .. } => {
                refs = true;
                let job = RefJob::TakeSide {
                    paths: paths.clone(),
                    side: *side,
                };
                if !session.queue_ref_job(job) {
                    session.set_write_failure(
                        "Git is still busy with the last change; take the side again once it \
                         settled."
                            .to_string(),
                    );
                    refs = false;
                }
            }
            ConfirmKind::DiscardMergeEdit { .. } => {
                session.close_merge_editor_forced();
            }
            // The reset dialog stays under the question; a yes closes it and
            // runs the reset as the dialog described it.
            ConfirmKind::HardReset {
                short,
                backup,
                branch,
                ..
            } => {
                let job = RefJob::Reset {
                    target: CommitHash(short.clone()),
                    mode: ResetMode::Hard,
                    backup: backup.clone(),
                    branch: branch.clone(),
                };
                _ = session.cancel_ref_dialog();
                refs = session.queue_ref_job(job);
                if !refs {
                    session.set_write_failure(
                        "Git is still busy with the last change; reset again once it settled."
                            .to_string(),
                    );
                }
            }
            // The todo dialog stays under the question; a yes queues the
            // rebase it describes and closes it.
            ConfirmKind::RewriteHistory { .. } => {
                refs = session.run_confirmed_todo();
            }
            _ => {}
        }
        self.pump_writes(tab, cx);
        if refs {
            self.run_ref_job_in(tab, cx);
        }
        cx.notify();
    }

    /// Closes the dialog without running what it asks about.
    pub(crate) fn cancel_confirm(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_session_action(window, Session::cancel_confirm, cx);
    }

    /// Chooses the change line the cell of `side` at `row` shows; a shift-click
    /// extends from the row clicked last and a command-click toggles.
    pub(crate) fn select_line(
        &mut self,
        window: WindowId,
        row: usize,
        side: usize,
        extend: bool,
        toggle: bool,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(
            window,
            move |session| session.select_line(row, side, extend, toggle),
            cx,
        );
    }

    /// Adds every change line of `hunk` to the chosen lines.
    pub(crate) fn select_hunk(&mut self, window: WindowId, hunk: usize, cx: &mut Context<Self>) {
        self.run_session_action(window, move |session| session.select_hunk(hunk), cx);
    }

    /// Stages, unstages or discards every change line of `hunk` on its own; a
    /// discard asks first, with a copy saved under the user's data directory
    /// when there is one.
    pub(crate) fn act_on_hunk(
        &mut self,
        window: WindowId,
        hunk: usize,
        side: SelectionSide,
        cx: &mut Context<Self>,
    ) {
        let backup = (side == SelectionSide::Discard)
            .then(|| self.backup_dir())
            .flatten();
        if side == SelectionSide::Discard {
            self.run_session_action(
                window,
                move |session| session.act_on_hunk(hunk, side, backup),
                cx,
            );
        } else {
            self.run_write_action(
                window,
                move |session| session.act_on_hunk(hunk, side, None),
                cx,
            );
        }
    }

    /// Forgets every chosen line.
    pub(crate) fn clear_selection(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_session_action(window, Session::clear_selection, cx);
    }

    /// The directory the content a discard or a restore takes away is copied
    /// into, under the user's data directory; `None` when there is none, and
    /// then nothing is copied and the dialog says so.
    pub(crate) fn backup_dir(&self) -> Option<PathBuf> {
        drafts::data_local_dir().map(|dir| dir.join("pitui").join("backups"))
    }

    /// Runs one of the session's actions on the active tab and re-renders when
    /// it changed something.
    fn run_session_action(
        &mut self,
        window: WindowId,
        action: impl FnOnce(&mut Session) -> bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if !self.session_mut(tab).is_some_and(action) {
            return;
        }
        cx.notify();
    }

    /// Adds a rule of `kind` to `.gitignore` for the marked or selected files
    /// and closes the Ignore menu it was chosen from.
    pub(crate) fn ignore_selected(
        &mut self,
        window: WindowId,
        kind: IgnoreKind,
        cx: &mut Context<Self>,
    ) {
        self.run_write_action(window, |session| session.ignore_selected(kind), cx);
        self.set_ignore_open(window, false, cx);
    }

    /// Runs one of the session's write actions on the active tab; when it
    /// queued a request the queue starts draining.
    fn run_write_action(
        &mut self,
        window: WindowId,
        action: impl FnOnce(&mut Session) -> bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if !self.session_mut(tab).is_some_and(action) {
            return;
        }
        self.pump_writes(tab, cx);
        cx.notify();
    }

    /// Runs the queued write jobs strictly one at a time, so Git never sees two
    /// at once and the second runs against what the first left. Once the last
    /// one settled the working tree is loaded again and what the write did is
    /// shown as a notice, with the place the copy of what it took away is in; a
    /// failure keeps the banner up and nothing further runs. A commit asked for
    /// while the writes ran waits here too, and runs once they settled and the
    /// working tree is loaded — a commit under way holds the queue back, since
    /// both change the index. A tab closed meanwhile drops everything.
    fn pump_writes(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        let Some(job) = session.begin_write() else {
            return;
        };
        let task = cx.background_spawn(git_io::run_write(root, job.clone()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| {
                if !app
                    .session_mut(tab)
                    .is_some_and(|session| session.finish_write(&job, outcome))
                {
                    return;
                }
                let settled = app.windows.tab(tab).is_some_and(|tab| {
                    !tab.session.write_in_flight()
                        && tab.session.writes_pending() == 0
                        && !tab.session.committing()
                });
                if settled {
                    // `load` clears the notice on its way, so the sentence
                    // saying what the write did is set after it. A commit
                    // queued behind these waits for that load: its blocker
                    // reads the index as the load reports it, not as it was
                    // before the writes landed.
                    app.load(tab, cx);
                    let notice = app.session_mut(tab).and_then(|session| {
                        let notice = session.take_write_notice()?;
                        Some(match session.take_backup_notice() {
                            Some(backup) => {
                                format!("{notice} A copy is in {}.", display_path(&backup))
                            }
                            None => notice,
                        })
                    });
                    if let Some(session) = app.session_mut(tab)
                        && let Some(notice) = notice
                    {
                        session.set_notice(Some(notice));
                    }
                    // A ref job that waited for these runs now.
                    app.run_ref_job_in(tab, cx);
                } else {
                    app.pump_writes(tab, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens or closes the Ignore menu over the local changes column.
    pub(crate) fn set_ignore_open(&mut self, window: WindowId, open: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.set_ignore_open(open))
        {
            cx.notify();
        }
    }

    /// Opens or closes the Patch menu over the viewer.
    pub(crate) fn set_patch_menu_open(
        &mut self,
        window: WindowId,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.set_patch_menu_open(open))
        {
            cx.notify();
        }
    }

    /// A key typed into the Ignore menu's pattern field; a submitted pattern
    /// queues a rule for `.gitignore`, and the menu closes either way.
    pub(crate) fn ignore_key(
        &mut self,
        window: WindowId,
        key: Key,
        cx: &mut Context<Self>,
    ) -> IgnoreEdit {
        let Some(tab) = self.active_tab(window) else {
            return IgnoreEdit::Ignored;
        };
        let Some(session) = self.session_mut(tab) else {
            return IgnoreEdit::Ignored;
        };
        let edit = session.ignore_key(key);
        if edit != IgnoreEdit::Ignored {
            if edit == IgnoreEdit::Submitted {
                self.pump_writes(tab, cx);
            }
            cx.notify();
        }
        edit
    }

    /// Dismisses the banner of a failed write.
    pub(crate) fn dismiss_write_failure(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.dismiss_write_failure())
        {
            cx.notify();
        }
    }

    // Refs --------------------------------------------------------------------

    /// What a double click on the ref `full_ref` asks for: the switch, the
    /// question about the local changes, or the worktree that has the branch.
    pub(crate) fn activate_ref(
        &mut self,
        window: WindowId,
        full_ref: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let request = session.activate_ref(full_ref);
        self.after_ref_request(window, tab, request, cx);
    }

    /// Asks to check out `target`; see [`Session::request_switch`].
    pub(crate) fn request_switch(
        &mut self,
        window: WindowId,
        target: SwitchTarget,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let request = session.request_switch(target);
        self.after_ref_request(window, tab, request, cx);
    }

    /// Does what the request asks: a worktree opens in a new tab of the
    /// window, a switch runs at once, Git still busy with another ref change
    /// says so, and so does the operation or the unmerged paths that stand in
    /// the way of the switch.
    fn after_ref_request(
        &mut self,
        window: WindowId,
        tab: TabId,
        request: RefRequest,
        cx: &mut Context<Self>,
    ) {
        match request {
            RefRequest::None | RefRequest::AskChanges => cx.notify(),
            RefRequest::Busy => self.notify(
                window,
                "Git is still busy with the last branch or tag change.",
                cx,
            ),
            RefRequest::Refused(reason) => self.notify(window, &reason, cx),
            RefRequest::Worktree(path) => self.open_path(window, path, true, cx),
            RefRequest::Queued => self.run_ref_job_in(tab, cx),
        }
    }

    /// Continues, skips, aborts or ends the operation Git has in progress on
    /// the active tab: a skip and an abort open their question, the others
    /// run as a write, and a refusal says why.
    pub(crate) fn request_ongoing_action(
        &mut self,
        window: WindowId,
        action: Action,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(request) = self
            .session_mut(tab)
            .map(|session| session.request_ongoing(action))
        else {
            return;
        };
        match request {
            ActionRequest::None | ActionRequest::Confirm => cx.notify(),
            ActionRequest::Refused(reason) => self.notify(window, &reason, cx),
            ActionRequest::Queued => {
                self.pump_writes(tab, cx);
                cx.notify();
            }
        }
    }

    /// Shows the conflict assistant over the local changes of the active tab,
    /// and reads again which external merge tool the repository configures: the
    /// configuration may have changed since the last load.
    pub(crate) fn open_conflict_assistant(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_session_action(window, Session::open_assistant, cx);
        if let Some(tab) = self.active_tab(window) {
            self.read_mergetool_config(tab, cx);
        }
    }

    /// Hides the conflict assistant of the active tab; the operation in
    /// progress goes on.
    pub(crate) fn close_conflict_assistant(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_session_action(window, Session::close_assistant, cx);
    }

    /// Selects the conflict at `row` of the assistant's list.
    pub(crate) fn select_conflict(
        &mut self,
        window: WindowId,
        row: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.select_conflict(row), cx);
    }

    /// Moves the assistant's selection of the active tab by `delta` rows.
    pub(crate) fn move_conflict_selection(
        &mut self,
        window: WindowId,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.move_conflict_selection(delta), cx);
    }

    /// Stages the selected conflict's path as the working tree holds it, which
    /// tells Git the path is settled.
    pub(crate) fn mark_conflict_resolved(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_write_action(window, Session::mark_conflict_resolved, cx);
    }

    /// Runs the ref job the session queued, alone: never beside a write or a
    /// commit, which [`Session::begin_ref`] decides.
    fn run_ref_job_in(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        let Some(job) = session.begin_ref() else {
            return;
        };
        let task = cx.background_spawn(git_io::run_ref(root, job.clone()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| app.finish_ref(tab, job, outcome, cx));
        })
        .detach();
    }

    /// Applies Git's answer to the ref job of `tab`. A job that landed closes
    /// its dialog and loads the working tree again, so the branch badge, the
    /// sidebar counts and the history follow, with the notice kept over the
    /// load; a dialog whose answer Git refused stays with its fields and the
    /// sentence, and nothing is loaded. The write queue goes on either way; a
    /// commit queued meanwhile waits for the load, as it does behind writes.
    fn finish_ref(
        &mut self,
        tab: TabId,
        job: RefJob,
        outcome: Result<RefOutcome, RefFailure>,
        cx: &mut Context<Self>,
    ) {
        // The external tool had the file the merge editor shows: what it left
        // is read back before anything else, while the index still knows the
        // path's versions.
        let reread = match &job {
            RefJob::Mergetool { path, .. } => self.session_mut(tab).and_then(|session| {
                let open = session
                    .merge_editor()
                    .is_some_and(|editor| editor.conflict.path == *path);
                open.then(|| session.merge_editor().map(|editor| editor.conflict.clone()))
                    .flatten()
            }),
            _ => None,
        };
        if !self
            .session_mut(tab)
            .is_some_and(|session| session.finish_ref(&job, outcome))
        {
            return;
        }
        if let Some(conflict) = reread {
            self.read_merge_file_in(tab, conflict.path.clone(), conflict, false, cx);
        }
        let landed = self
            .session_mut(tab)
            .is_some_and(|session| session.ref_dialog().is_none());
        if landed {
            self.load(tab, cx);
            let notice = self
                .session_mut(tab)
                .and_then(|session| session.take_write_notice());
            if let Some(session) = self.session_mut(tab)
                && let Some(notice) = notice
            {
                session.set_notice(Some(notice));
            }
        }
        self.pump_writes(tab, cx);
        cx.notify();
    }

    /// Opens the question `open` describes in the window's active tab; `false`
    /// when another question waits, Git runs a ref job, or there is no tab.
    fn open_ref_dialog(
        &mut self,
        window: WindowId,
        open: impl FnOnce(&mut Session) -> bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.active_tab(window) else {
            return false;
        };
        let opened = self.session_mut(tab).is_some_and(open);
        if opened {
            cx.notify();
        }
        opened
    }

    /// Asks the name of a new branch at `start`, which the window names as
    /// the selected commit or `HEAD`.
    pub(crate) fn open_new_branch_at(
        &mut self,
        window: WindowId,
        start: Start,
        start_label: String,
        cx: &mut Context<Self>,
    ) -> bool {
        self.open_ref_dialog(
            window,
            |session| session.open_new_branch(start, start_label),
            cx,
        )
    }

    /// Asks the name of a new tag at `target`, which the window names as the
    /// selected commit or `HEAD`.
    pub(crate) fn open_new_tag_at(
        &mut self,
        window: WindowId,
        target: CommitHash,
        target_label: String,
        cx: &mut Context<Self>,
    ) -> bool {
        self.open_ref_dialog(
            window,
            |session| session.open_new_tag(target, target_label),
            cx,
        )
    }

    /// Queues a ref job that needs no answer, such as unsetting an upstream,
    /// and runs it; `false` while a question waits or Git runs a ref job.
    pub(crate) fn run_ref_job(
        &mut self,
        window: WindowId,
        job: RefJob,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.active_tab(window) else {
            return false;
        };
        if !self
            .session_mut(tab)
            .is_some_and(|session| session.queue_ref_job(job))
        {
            return false;
        }
        self.run_ref_job_in(tab, cx);
        true
    }

    /// Asks what a new stash is to hold: the whole working tree, or the
    /// files `paths` alone.
    pub(crate) fn open_stash_save(
        &mut self,
        window: WindowId,
        paths: Option<Vec<GitPath>>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.open_ref_dialog(window, |session| session.open_stash_save(paths), cx)
    }

    /// Asks the new message of the stash entry `oid`.
    pub(crate) fn open_stash_rename(
        &mut self,
        window: WindowId,
        oid: &CommitHash,
        cx: &mut Context<Self>,
    ) -> bool {
        self.open_ref_dialog(window, |session| session.open_stash_rename(oid), cx)
    }

    /// Asks whether to delete the stash entries `oids`.
    pub(crate) fn open_delete_stashes(
        &mut self,
        window: WindowId,
        oids: Vec<CommitHash>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.open_ref_dialog(window, |session| session.open_delete_stashes(oids), cx)
    }

    /// Hides or shows the stash entries in the history and asks for the
    /// history again, since the list was shaped as it landed.
    pub(crate) fn toggle_show_stashes(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let changed = self
            .session_mut(tab)
            .is_some_and(|session| session.set_show_stashes(!session.show_stashes()));
        if changed {
            self.load(tab, cx);
            cx.notify();
        }
    }

    /// Copies or saves the patch of the stash entry `oid`, untracked files
    /// included when the entry holds any.
    pub(crate) fn export_stash(
        &mut self,
        window: WindowId,
        oid: &CommitHash,
        destination: Destination,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(stash) = self
            .session(window)
            .and_then(|session| session.stash(oid).cloned())
        else {
            return false;
        };
        self.export_patch(
            window,
            ExportRequest::Stash {
                untracked: stash.untracked_commit.is_some(),
                stash,
            },
            destination,
            cx,
        );
        true
    }

    /// Asks the new name of the local branch `old`.
    pub(crate) fn open_rename_branch(
        &mut self,
        window: WindowId,
        old: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let old = old.to_string();
        self.open_ref_dialog(window, |session| session.open_rename_branch(&old), cx)
    }

    /// Asks whether to delete the branches `names`.
    pub(crate) fn open_delete_branches(
        &mut self,
        window: WindowId,
        names: Vec<String>,
        which: Which,
        cx: &mut Context<Self>,
    ) -> bool {
        self.open_ref_dialog(
            window,
            |session| session.open_delete_branches(names, which),
            cx,
        )
    }

    /// Asks whether to delete the tags `names`.
    pub(crate) fn open_delete_tags(
        &mut self,
        window: WindowId,
        names: Vec<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.open_ref_dialog(window, |session| session.open_delete_tags(names), cx)
    }

    /// Asks which remote branch the local branch `branch` is to track.
    pub(crate) fn open_set_upstream(
        &mut self,
        window: WindowId,
        branch: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let branch = branch.to_string();
        self.open_ref_dialog(window, |session| session.open_set_upstream(&branch), cx)
    }

    /// Shows what the tag `name` says about itself, and asks Git for it.
    pub(crate) fn open_tag_details(
        &mut self,
        window: WindowId,
        name: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let name = name.to_string();
        if !self.open_ref_dialog(window, |session| session.open_tag_details(&name), cx) {
            return false;
        }
        let Some(tab) = self.active_tab(window) else {
            return false;
        };
        let Some(root) = self
            .windows
            .tab(tab)
            .and_then(|tab| tab.session.root().map(|root| root.to_path_buf()))
        else {
            return false;
        };
        let task = cx.background_spawn(git_io::tag_details(root, name.clone()));
        cx.spawn(async move |this, cx| {
            let details = task
                .await
                .map_err(|error| crate::state::sanitize_failure(&RefFailure::Ref(error).message()));
            _ = this.update(cx, |app, cx| {
                if app
                    .session_mut(tab)
                    .is_some_and(|session| session.set_tag_details(&name, details))
                {
                    cx.notify();
                }
            });
        })
        .detach();
        true
    }

    /// Closes the open dialog; a job in flight still lands.
    pub(crate) fn cancel_ref_dialog(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.cancel_ref_dialog())
        {
            cx.notify();
        }
    }

    /// Whether the changes travel with the switch or are stashed first.
    pub(crate) fn choose_switch_changes(
        &mut self,
        window: WindowId,
        changes: Changes,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.choose_switch_changes(changes))
        {
            cx.notify();
        }
    }

    /// Flips whether the new branch tracks the remote branch it starts from.
    /// Flips a switch of the stash save dialog.
    pub(crate) fn toggle_stash_option(
        &mut self,
        window: WindowId,
        option: StashOption,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.toggle_stash_option(option))
        {
            cx.notify();
        }
    }

    pub(crate) fn toggle_ref_branch_track(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.toggle_ref_branch_track())
        {
            cx.notify();
        }
    }

    // Merges and rebases ------------------------------------------------------
    // The dialog asks for a prediction of exactly what it will ask Git to do;
    // the prediction is read in the background for the source as typed, and
    // one that lands for a source typed since is dropped.

    /// Opens the merge question, with `source` named or empty.
    pub(crate) fn open_merge_dialog(
        &mut self,
        window: WindowId,
        source: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let source = source.filter(|source| !source.is_empty());
        if !self.open_ref_dialog(window, |session| session.open_merge_dialog(source), cx) {
            return false;
        }
        if let Some(tab) = self.active_tab(window) {
            self.predict_in(tab, cx);
        }
        true
    }

    /// Opens the rebase question onto `onto`, named or empty.
    pub(crate) fn open_rebase_dialog(
        &mut self,
        window: WindowId,
        onto: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let onto = onto.filter(|onto| !onto.is_empty());
        if !self.open_ref_dialog(window, |session| session.open_rebase_dialog(onto), cx) {
            return false;
        }
        if let Some(tab) = self.active_tab(window) {
            self.predict_in(tab, cx);
        }
        true
    }

    /// Reads Git's prediction for the merge or rebase dialog's answer as it
    /// stands; nothing is read for an empty source.
    pub(crate) fn check_ref_dialog(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        self.predict_in(tab, cx);
    }

    /// The prediction for the dialog of `tab`, when its source names something.
    fn predict_in(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        match session.ref_dialog() {
            Some(RefDialog::Merge(draft)) => {
                let source = draft.source_name().to_string();
                if source.is_empty() {
                    return;
                }
                let task = cx.background_spawn(git_io::merge_preview(root, draft.request()));
                cx.spawn(async move |this, cx| {
                    let preview = task.await;
                    _ = this.update(cx, |app, cx| {
                        if app
                            .session_mut(tab)
                            .is_some_and(|session| session.set_merge_preview(&source, preview))
                        {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            Some(RefDialog::Rebase(draft)) => {
                let onto = draft.onto_name().to_string();
                if onto.is_empty() {
                    return;
                }
                let task = cx.background_spawn(git_io::rebase_preview(root, draft.request()));
                cx.spawn(async move |this, cx| {
                    let preview = task.await;
                    _ = this.update(cx, |app, cx| {
                        if app
                            .session_mut(tab)
                            .is_some_and(|session| session.set_rebase_preview(&onto, preview))
                        {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            Some(RefDialog::Pick(draft)) => {
                let Some(request) = draft.preview_request() else {
                    return;
                };
                let key = draft.request_key();
                let task = cx.background_spawn(git_io::pick_preview(root, request));
                cx.spawn(async move |this, cx| {
                    let preview = task.await;
                    _ = this.update(cx, |app, cx| {
                        if app
                            .session_mut(tab)
                            .is_some_and(|session| session.set_pick_preview(&key, preview))
                        {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            Some(RefDialog::RebaseTodo(draft)) => {
                if draft.plan().is_some() {
                    return;
                }
                let key = draft.request_key();
                let request = draft.request.clone();
                let task = cx.background_spawn(git_io::todo_plan(root, request));
                cx.spawn(async move |this, cx| {
                    let plan = task.await;
                    _ = this.update(cx, |app, cx| {
                        if app
                            .session_mut(tab)
                            .is_some_and(|session| session.set_todo_plan(&key, plan))
                        {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            _ => {}
        }
    }

    /// Opens the interactive rebase of `request` — a branch from its
    /// upstream, from a commit or from the root — with the quick rewrite
    /// `preset` to apply once the plan is here; the plan is read in the
    /// background.
    pub(crate) fn open_todo_dialog(
        &mut self,
        window: WindowId,
        request: PlanRequest,
        preset: TodoPreset,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.open_ref_dialog(
            window,
            |session| session.open_todo_dialog(request, preset),
            cx,
        ) {
            return false;
        }
        if let Some(tab) = self.active_tab(window) {
            self.predict_in(tab, cx);
        }
        true
    }

    /// Selects the step `index` of the todo, or grows the range to it with
    /// `extend`.
    pub(crate) fn todo_select(
        &mut self,
        window: WindowId,
        index: Option<usize>,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.todo_select(index, extend), cx);
    }

    /// Moves the selection of the todo up or down a step.
    pub(crate) fn todo_move_selection(
        &mut self,
        window: WindowId,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.todo_move_selection(delta), cx);
    }

    /// Moves the selected steps of the todo up or down a place.
    pub(crate) fn todo_move_selection_by(
        &mut self,
        window: WindowId,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.todo_move_selection_by(delta), cx);
    }

    /// Drags the step at `from` of the todo to `to`.
    pub(crate) fn todo_move_step(
        &mut self,
        window: WindowId,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.todo_move_step(from, to), cx);
    }

    /// Gives the selected steps of the todo `verb`.
    pub(crate) fn todo_set_verb(
        &mut self,
        window: WindowId,
        verb: TodoVerb,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.todo_set_verb(verb), cx);
    }

    /// Opens the subject editor of the step `index` of the todo.
    pub(crate) fn todo_begin_message(
        &mut self,
        window: WindowId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.todo_begin_message(index), cx);
    }

    /// Closes the subject editor of the todo, taking the subject as it stands.
    pub(crate) fn todo_save_message(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_session_action(window, Session::todo_save_message, cx);
    }

    /// Flips a switch of the todo.
    pub(crate) fn todo_toggle(
        &mut self,
        window: WindowId,
        option: TodoOption,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.todo_toggle(option), cx);
    }

    /// Shows the review page of the todo instead of the list, or the list.
    pub(crate) fn todo_set_review(
        &mut self,
        window: WindowId,
        review: bool,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.todo_set_review(review), cx);
    }

    /// Starts a bisect with `bad` marked bad, `None` for `HEAD`; the terms are
    /// resolved by Git and the job runs alone.
    pub(crate) fn start_bisect(
        &mut self,
        window: WindowId,
        bad: Option<CommitHash>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.active_tab(window) else {
            return false;
        };
        if !self
            .session_mut(tab)
            .is_some_and(|session| session.start_bisect(bad))
        {
            return false;
        }
        self.run_ref_job_in(tab, cx);
        true
    }

    /// Marks `oids` good, bad or skipped in the bisect in progress.
    pub(crate) fn mark_bisect(
        &mut self,
        window: WindowId,
        mark: Mark,
        oids: Vec<CommitHash>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.active_tab(window) else {
            return false;
        };
        if !self
            .session_mut(tab)
            .is_some_and(|session| session.mark_bisect(mark, oids))
        {
            return false;
        }
        self.run_ref_job_in(tab, cx);
        true
    }

    /// Picks the merge strategy.
    pub(crate) fn set_merge_mode(
        &mut self,
        window: WindowId,
        mode: MergeMode,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.set_merge_mode(mode))
        {
            self.predict_in(tab, cx);
            cx.notify();
        }
    }

    /// Flips a switch of the merge dialog, and reads the prediction again,
    /// since the switches are part of what is predicted.
    pub(crate) fn toggle_merge_option(
        &mut self,
        window: WindowId,
        option: MergeOption,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.toggle_merge_option(option))
        {
            self.predict_in(tab, cx);
            cx.notify();
        }
    }

    /// Flips a switch of the rebase dialog.
    pub(crate) fn toggle_rebase_option(
        &mut self,
        window: WindowId,
        option: RebaseOption,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.toggle_rebase_option(option))
        {
            self.predict_in(tab, cx);
            cx.notify();
        }
    }

    // Cherry-picks, reverts, resets and the reflog ---------------------------
    // The pick dialog asks for a prediction of exactly what it will ask Git to
    // do, as the merge dialog does; the reset dialog has Git count what the
    // reset would touch, and a hard reset that discards asks once more.

    /// Opens the question about cherry-picking or reverting the selected rows,
    /// and reads what Git predicts for them.
    pub(crate) fn open_pick_dialog(
        &mut self,
        window: WindowId,
        kind: PickKind,
        commits: Vec<ChosenCommit>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.open_ref_dialog(
            window,
            |session| session.open_pick_dialog(kind, commits),
            cx,
        ) {
            return false;
        }
        if let Some(tab) = self.active_tab(window) {
            self.predict_in(tab, cx);
        }
        true
    }

    /// Opens the question about resetting the current branch to `commit`, and
    /// has Git count what the reset would touch.
    pub(crate) fn open_reset_dialog(
        &mut self,
        window: WindowId,
        commit: &ChosenCommit,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.open_ref_dialog(window, |session| session.open_reset_dialog(commit), cx) {
            return false;
        }
        if let Some(tab) = self.active_tab(window) {
            self.read_reset_scope_in(tab, cx);
        }
        true
    }

    /// Counts what the reset would touch for the dialog of `tab`.
    fn read_reset_scope_in(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let task = cx.background_spawn(git_io::reset_scope(root));
        cx.spawn(async move |this, cx| {
            let scope = task.await;
            _ = this.update(cx, |app, cx| {
                if app
                    .session_mut(tab)
                    .is_some_and(|session| session.set_reset_scope(scope))
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Flips whether the picked commits record where they came from, and reads
    /// the prediction again.
    pub(crate) fn toggle_pick_origin(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.toggle_pick_origin())
        {
            self.predict_in(tab, cx);
            cx.notify();
        }
    }

    /// Chooses parent `number` for the merges among the picked commits, and
    /// reads the prediction again.
    pub(crate) fn set_pick_mainline(
        &mut self,
        window: WindowId,
        number: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.set_pick_mainline(number))
        {
            self.predict_in(tab, cx);
            cx.notify();
        }
    }

    /// Picks the reset mode of the reset dialog.
    pub(crate) fn set_reset_mode(
        &mut self,
        window: WindowId,
        mode: ResetMode,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.set_reset_mode(mode), cx);
    }

    /// Flips whether a backup ref keeps the commits before the reset.
    pub(crate) fn toggle_reset_backup(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_session_action(window, Session::toggle_reset_backup, cx);
    }

    /// The answer of the open dialog from its button; a hard reset that
    /// discards changes opens the question over the dialog instead.
    pub(crate) fn answer_ref_dialog(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        match self.session_mut(tab).map(Session::answer_ref_dialog) {
            Some(RefSubmit::Queued) => self.run_ref_job_in(tab, cx),
            Some(_) => cx.notify(),
            None => {}
        }
    }

    /// Shows the reflog of `HEAD` in place of the history and reads it, or
    /// shows the history again.
    pub(crate) fn toggle_reflog(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if !session.toggle_reflog() {
            return;
        }
        let open = session.reflog_open();
        if open && session.pane != Pane::History {
            session.show_pane(Pane::History);
        }
        cx.notify();
        if open {
            self.load_reflog_in(tab, cx);
        } else {
            self.sync_details(tab, cx);
            self.sync_comparison(tab, cx);
            self.sync_patch(tab, cx);
        }
    }

    /// Reads the reflog for the view of `tab` when it is on screen; a reading
    /// that lands after the view closed, or after a newer one started, is
    /// dropped by the session.
    fn load_reflog_in(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(sequence) = session.begin_reflog() else {
            return;
        };
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        let limit = session.reflog().map_or(REFLOG_LIMIT, |list| list.limit);
        let task = cx.background_spawn(git_io::reflog(root, limit));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let read = task.await;
            _ = this.update(cx, |app, cx| {
                if app
                    .session_mut(tab)
                    .is_some_and(|session| session.set_reflog(sequence, read))
                {
                    app.sync_details(tab, cx);
                    app.sync_comparison(tab, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads the reflog again when it is on screen, so it follows a load that
    /// landed after a ref job.
    fn sync_reflog(&mut self, tab: TabId, cx: &mut Context<Self>) {
        if self
            .session_mut(tab)
            .is_some_and(|session| session.reflog_open())
        {
            self.load_reflog_in(tab, cx);
        }
    }

    /// Selects the reflog row `index`; the details follow it.
    pub(crate) fn select_reflog(
        &mut self,
        window: WindowId,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if !session.select_reflog(index) {
            return;
        }
        if let Some(index) = session.reflog_selected() {
            self.scroll_handle(tab)
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
        self.sync_details(tab, cx);
        cx.notify();
    }

    /// Extends the selection of the history from the row selected to the list
    /// row `position`; the selected row and its details stay.
    pub(crate) fn extend_selection_to(
        &mut self,
        window: WindowId,
        position: usize,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.extend_selection_to(position), cx);
    }

    // Conflicts: sides, the merge editor, the external tool ------------------

    /// Takes `side` for the unmerged `paths`. What that would do is read
    /// first, so a file that would be deleted is asked about before anything
    /// goes; the reasons of paths nothing would be done to are the banner's.
    pub(crate) fn take_side(
        &mut self,
        window: WindowId,
        paths: Vec<GitPath>,
        side: Side,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let task = cx.background_spawn(git_io::side_effects(root, paths, side));
        cx.spawn(async move |this, cx| {
            let effects = task.await;
            _ = this.update(cx, |app, cx| {
                let Some(session) = app.session_mut(tab) else {
                    return;
                };
                match effects {
                    Ok(effects) => {
                        let asked = session.take_side(side, effects.clone());
                        if !asked {
                            let reasons: Vec<String> = effects
                                .skipped
                                .iter()
                                .map(|(path, reason)| format!("{path} {reason}"))
                                .collect();
                            if !reasons.is_empty() {
                                session.set_write_failure(format!(
                                    "Nothing to take: {}.",
                                    reasons.join("; ")
                                ));
                            }
                        }
                        if asked {
                            app.run_ref_job_in(tab, cx);
                        }
                    }
                    Err(message) => session.set_write_failure(message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads which external merge tool the repository configures, for the
    /// assistant's button: only the tool Git would run is offered.
    fn read_mergetool_config(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let task = cx.background_spawn(git_io::mergetool_config(root));
        cx.spawn(async move |this, cx| {
            let config = task.await;
            _ = this.update(cx, |app, cx| {
                if let Some(session) = app.session_mut(tab) {
                    session.set_mergetool_config(config);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens the merge editor over the unmerged `path` and reads the file and
    /// its sides.
    pub(crate) fn open_merge_editor(
        &mut self,
        window: WindowId,
        path: GitPath,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(conflict) = self.session_mut(tab).and_then(|session| {
            session
                .open_merge_editor(&path)
                .then(|| session.merge_editor().map(|editor| editor.conflict.clone()))
                .flatten()
        }) else {
            return;
        };
        cx.notify();
        self.read_merge_file_in(tab, path, conflict, false, cx);
        self.read_mergetool_config(tab, cx);
    }

    /// Reads the file the merge editor shows, as it is on disk now, with its
    /// sides; `keep_edit` keeps what the editor holds over the file.
    pub(crate) fn reread_merge_editor(
        &mut self,
        window: WindowId,
        keep_edit: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(conflict) = self
            .session_mut(tab)
            .and_then(|session| session.merge_editor().map(|editor| editor.conflict.clone()))
        else {
            return;
        };
        self.read_merge_file_in(tab, conflict.path.clone(), conflict, keep_edit, cx);
    }

    /// Spawns the read of `conflict` for the merge editor of `tab`.
    fn read_merge_file_in(
        &mut self,
        tab: TabId,
        path: GitPath,
        conflict: Conflict,
        keep_edit: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self
            .session_mut(tab)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
        else {
            return;
        };
        let task = cx.background_spawn(git_io::read_merge_file(root, conflict));
        cx.spawn(async move |this, cx| {
            let read = task.await;
            _ = this.update(cx, |app, cx| {
                let Some(session) = app.session_mut(tab) else {
                    return;
                };
                match read {
                    Ok(read) => {
                        if session.merge_editor_loaded(&path, &read, keep_edit) {
                            cx.notify();
                        }
                    }
                    Err(message) => {
                        session.merge_editor_failed(&path, message);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Closes the merge editor of the active tab; with edits in it the question
    /// whether to discard them waits instead, and `false` comes back.
    pub(crate) fn close_merge_editor(&mut self, window: WindowId, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.active_tab(window) else {
            return false;
        };
        let Some(session) = self.session_mut(tab) else {
            return false;
        };
        let closed = session.close_merge_editor();
        if closed || session.confirm().is_some() {
            cx.notify();
        }
        closed
    }

    /// Settles the selected conflict of the merge editor with `with`.
    pub(crate) fn choose_merge_side(
        &mut self,
        window: WindowId,
        with: Choice,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.choose_merge_side(with), cx);
    }

    /// Settles every conflict of the merge editor with `with`, or none.
    pub(crate) fn choose_merge_side_all(
        &mut self,
        window: WindowId,
        with: Choice,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.choose_merge_side_all(with), cx);
    }

    /// Moves the merge editor's selection to the previous or the next conflict;
    /// the line it starts on, for the view to scroll to.
    pub(crate) fn move_merge_selection(
        &mut self,
        window: WindowId,
        forward: bool,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let tab = self.active_tab(window)?;
        let session = self.session_mut(tab)?;
        if !session.move_merge_selection(forward) {
            return None;
        }
        let line = session
            .merge_editor()
            .and_then(|editor| editor.selected_line());
        cx.notify();
        line
    }

    /// Selects the conflict at `line` of the merge editor's result.
    pub(crate) fn select_merge_line(
        &mut self,
        window: WindowId,
        line: usize,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(window, |session| session.select_merge_line(line), cx);
    }

    /// Shows both sides beside the result of the merge editor, or the result
    /// alone.
    pub(crate) fn toggle_merge_columns(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.run_session_action(window, Session::toggle_merge_columns, cx);
    }

    /// Writes and stages the result in the merge editor.
    pub(crate) fn save_merge_resolution(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.save_merge_resolution())
        {
            self.run_ref_job_in(tab, cx);
        }
    }

    /// Runs the external merge tool Git is configured with over the file the
    /// merge editor shows; the file is read again when the tool returns (see
    /// [`Self::finish_ref`]), since what it left is the result whatever its
    /// exit code said.
    pub(crate) fn run_mergetool(
        &mut self,
        window: WindowId,
        path: GitPath,
        gui: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.run_mergetool(&path, gui))
        {
            self.run_ref_job_in(tab, cx);
        }
    }

    /// Completes the name field to the folder `folder`.
    pub(crate) fn complete_ref_folder(
        &mut self,
        window: WindowId,
        folder: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.complete_ref_folder(folder))
        {
            cx.notify();
        }
    }

    /// A key in the field `which` of the open dialog; a submitted answer runs.
    pub(crate) fn ref_field_key(
        &mut self,
        window: WindowId,
        which: RefField,
        key: Key,
        cx: &mut Context<Self>,
    ) -> RefEdit {
        let Some(tab) = self.active_tab(window) else {
            return RefEdit::Ignored;
        };
        let Some(session) = self.session_mut(tab) else {
            return RefEdit::Ignored;
        };
        let edit = session.ref_field_key(which, key);
        if edit != RefEdit::Ignored {
            if edit == RefEdit::Submitted {
                self.run_ref_job_in(tab, cx);
            } else if edit == RefEdit::Changed
                && which == RefField::Name
                && matches!(
                    session.ref_dialog(),
                    Some(RefDialog::Merge(_)) | Some(RefDialog::Rebase(_))
                )
            {
                // The source of a merge or a rebase changed: Git's prediction
                // is read again for what it says now.
                self.predict_in(tab, cx);
            }
            cx.notify();
        }
        edit
    }

    /// From the tag details: the question about deleting the tag.
    pub(crate) fn delete_tag_from_details(
        &mut self,
        window: WindowId,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let names = vec![name.to_string()];
        let opened = self.session_mut(tab).is_some_and(|session| {
            session.cancel_ref_dialog();
            session.open_delete_tags(names)
        });
        if opened {
            cx.notify();
        }
    }

    /// From the tag details: a detached checkout of the tag, with the question
    /// about local changes when there are any.
    pub(crate) fn checkout_tag_from_details(
        &mut self,
        window: WindowId,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        session.cancel_ref_dialog();
        let request = session.request_switch(SwitchTarget::Tag(name.to_string()));
        self.after_ref_request(window, tab, request, cx);
    }

    // Commit ------------------------------------------------------------------

    /// Commits the index of the window's active tab with the message the user
    /// wrote. While a write is running or waiting — staging and committing in
    /// one motion is the common case — the commit waits for it, and
    /// [`Self::pump_writes`] loads what they staged and the snapshot's arrival
    /// runs the commit, so it commits what they staged; a blocker then keeps
    /// the message, and the editor says why.
    pub(crate) fn commit(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        self.commit_in(tab, cx);
    }

    /// The commit queued behind the writes, once the load that followed them
    /// is on screen: the index count the blocker reads is the loaded one.
    fn run_queued_commit(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let queued = self
            .session_mut(tab)
            .is_some_and(|session| session.take_commit_queued());
        if queued {
            self.commit_in(tab, cx);
        }
    }

    /// [`Self::commit`] on `tab`.
    fn commit_in(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if session.write_in_flight() || session.writes_pending() > 0 || session.ref_in_flight() {
            if session.queue_commit() {
                cx.notify();
            }
            return;
        }
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        let Some(request) = session.begin_commit() else {
            return;
        };
        let task = cx.background_spawn(git_io::commit(root, request));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |app, cx| app.finish_commit(tab, outcome, cx));
        })
        .detach();
    }

    /// Applies Git's answer to the commit of `tab`. A commit that landed spends
    /// the draft and loads the working tree again, so the history and the file
    /// list show it, with its notice kept over the load. Either way the write
    /// queue goes on: it waited for the commit. A tab closed meanwhile drops
    /// the answer, and so does a commit that is not the one under way.
    fn finish_commit(
        &mut self,
        tab: TabId,
        outcome: Result<CommitReport, CommitError>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        if !session.committing() {
            return;
        }
        let committed = session.finish_commit(outcome) == CommitOutcome::Committed;
        // `load` clears the notice on its way, so the sentence naming the
        // commit is set after it.
        let notice = session.notice().map(str::to_owned);
        self.save_draft(tab);
        if committed {
            self.load(tab, cx);
            if let Some(session) = self.session_mut(tab)
                && let Some(notice) = notice
            {
                session.set_notice(Some(notice));
            }
            // The push the switch asks for is an activity: it shows in the
            // list, and a refusal there says the commit exists.
            self.push_after_commit(tab, cx);
        }
        self.pump_writes(tab, cx);
        // A ref job that waited for the commit runs now.
        self.run_ref_job_in(tab, cx);
        cx.notify();
    }

    /// Keeps the draft of the tab's worktree in step with the editor. Nothing
    /// to save — while amending, the editor shows the commit being replaced —
    /// leaves the saved draft alone, and so does having nowhere to save it.
    fn save_draft(&mut self, tab: TabId) {
        let Some(session) = self.session_mut(tab) else {
            return;
        };
        let Some(text) = session.commit_draft().map(str::to_owned) else {
            return;
        };
        let Some(root) = session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        // A draft that cannot be written is a nuisance the next refresh
        // survives, not a failure worth a banner: the editor still has it.
        if let Some(drafts) = &self.drafts {
            let _ = drafts.save(&root, &text);
        }
    }

    /// A key typed into the commit editor of the window's active tab; the draft
    /// follows the text.
    pub(crate) fn commit_key(
        &mut self,
        window: WindowId,
        key: Key,
        cx: &mut Context<Self>,
    ) -> EditOutcome {
        let Some(tab) = self.active_tab(window) else {
            return EditOutcome::Ignored;
        };
        let Some(session) = self.session_mut(tab) else {
            return EditOutcome::Ignored;
        };
        let before = session.commit_editor().text().to_owned();
        let outcome = session.commit_key(key);
        let changed = session.commit_editor().text() != before;
        if changed {
            self.save_draft(tab);
        }
        if changed || outcome != EditOutcome::Ignored {
            cx.notify();
        }
        outcome
    }

    /// A key in the merge editor's result: the editor takes it, and the line
    /// the caret ends on selects the conflict it sits in.
    pub(crate) fn merge_key(
        &mut self,
        window: WindowId,
        key: Key,
        cx: &mut Context<Self>,
    ) -> EditOutcome {
        let Some(tab) = self.active_tab(window) else {
            return EditOutcome::Ignored;
        };
        let Some(session) = self.session_mut(tab) else {
            return EditOutcome::Ignored;
        };
        let outcome = session.merge_editor_key(key);
        if !matches!(outcome, EditOutcome::Ignored) {
            let line = session
                .merge_editor()
                .map(|editor| editor.editor.position_of(editor.editor.cursor()).0);
            if let Some(line) = line {
                session.select_merge_line(line);
            }
            cx.notify();
        }
        outcome
    }

    /// Saves the draft of the window's active tab after an edit the input
    /// method made through [`Session::commit_editor_mut`], which no key saw.
    pub(crate) fn commit_draft_changed(&mut self, window: WindowId) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        self.save_draft(tab);
    }

    /// Enters or leaves amend for the window's active tab: the editor swaps the
    /// draft and the message of the commit being replaced.
    pub(crate) fn toggle_amend(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self.session_mut(tab).is_some_and(Session::toggle_amend) {
            self.save_draft(tab);
            cx.notify();
        }
    }

    /// Flips the sign-off switch of the window's active tab.
    pub(crate) fn toggle_signoff(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if let Some(session) = self.session_mut(tab) {
            session.toggle_signoff();
            cx.notify();
        }
    }

    /// Flips the switch that pushes the branch to its upstream after every
    /// commit of the window's active tab.
    pub(crate) fn toggle_push_after(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if let Some(session) = self.session_mut(tab) {
            session.toggle_push_after();
            cx.notify();
        }
    }

    /// Commits the window's active tab and pushes the branch afterwards, as
    /// the switch asks: it is switched on for the commits to come, so the pane
    /// says so.
    pub(crate) fn commit_and_push(&mut self, window: WindowId, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab(window)
            && let Some(session) = self.session_mut(tab)
            && !session.push_after()
        {
            session.toggle_push_after();
        }
        self.commit(window, cx);
    }

    /// The push the commit of `tab` asked for: the current branch to its
    /// upstream's remote, never forced and with no lease. A branch without an
    /// upstream is said in the banner; the commit is in the repository.
    fn push_after_commit(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(tab) = self.windows.tab(tab) else {
            return;
        };
        if !tab.session.push_after() {
            return;
        }
        let Some(state) = tab.session.current_branch_state().cloned() else {
            return;
        };
        let Some(root) = tab.session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        let Some(remote) = remote_of(state.upstream.as_deref()) else {
            let branch = state.name.clone();
            if let Some(session) = self.session_mut(tab.id) {
                session.set_write_failure(format!(
                    "The commit was created; {branch} has no upstream to push to."
                ));
            }
            return;
        };
        let request = SyncRequest {
            job: SyncJob::Push {
                root,
                remote: remote.clone(),
                targets: vec![
                    PushCandidate::new(&state.name, state.upstream.as_deref(), state.track, None)
                        .target(),
                ],
                options: PushOptions::default(),
            },
            repo_key: tab.worktree.repo.as_path().to_path_buf(),
            label: tab.session.repository_label(),
            remote,
            after_commit: true,
        };
        self.start_sync(request, cx);
    }

    /// Closes the banner of a refused commit.
    pub(crate) fn dismiss_commit_failure(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.dismiss_in(window, Session::dismiss_commit_failure, cx);
    }

    /// Declines the message a hook rewrote.
    pub(crate) fn dismiss_commit_draft_offer(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.dismiss_in(window, Session::dismiss_commit_draft_offer, cx);
    }

    /// Closes what the hooks printed while the commit succeeded.
    pub(crate) fn dismiss_commit_output(&mut self, window: WindowId, cx: &mut Context<Self>) {
        self.dismiss_in(window, Session::dismiss_commit_output, cx);
    }

    /// Runs a dismissal on the window's active tab, and redraws when it closed
    /// something.
    fn dismiss_in(
        &mut self,
        window: WindowId,
        dismiss: fn(&mut Session) -> bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self.session_mut(tab).is_some_and(dismiss) {
            cx.notify();
        }
    }

    /// Takes the message a hook rewrote as the draft of the window's active tab.
    pub(crate) fn accept_commit_draft(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(Session::accept_commit_draft)
        {
            self.save_draft(tab);
            cx.notify();
        }
    }

    /// Replaces the message of the window's active tab with the recent one at
    /// `index`.
    pub(crate) fn use_recent_message(
        &mut self,
        window: WindowId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.use_recent_message(index))
        {
            self.save_draft(tab);
            cx.notify();
        }
    }

    /// Appends `author` as a co-author of the window's active tab message.
    pub(crate) fn insert_co_author(
        &mut self,
        window: WindowId,
        author: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab(window) else {
            return;
        };
        if self
            .session_mut(tab)
            .is_some_and(|session| session.insert_co_author(author))
        {
            self.save_draft(tab);
            cx.notify();
        }
    }

    fn session_mut(&mut self, tab: TabId) -> Option<&mut Session> {
        self.windows.tab_mut(tab).map(|tab| &mut tab.session)
    }

    /// Session of the window's active tab, for the sidebar's own state.
    pub(crate) fn window_session_mut(&mut self, window: WindowId) -> Option<&mut Session> {
        self.windows
            .window_mut(window)
            .and_then(|window| window.active_tab_mut())
            .map(|tab| &mut tab.session)
    }
}
