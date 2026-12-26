//! One native window: its tab strip, the repository toolbar, the banner, the
//! sidebar and the active pane. The Git state itself lives in [`AppState`],
//! which every window shares; this view only reads it and forwards actions.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
};

use gpui::{
    App, AppContext as _, Bounds, ClickEvent, ClipboardItem, Context, Div, Entity,
    EntityInputHandler, ExternalPaths, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    KeyUpEvent, Keystroke, Pixels, Point, RenderImage, ScrollStrategy, Subscription,
    UTF16Selection, Window, WindowId as NativeWindowId, div, prelude::*, px, rgb,
};
use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::bisect_ops::Mark;
use pitui_git::desktop::merge_ops::{MergeMode, Side};
use pitui_git::desktop::reset_ops::ResetMode;
use pitui_git::desktop::sync_ops::{PullStrategy, PushError, PushReport};
use pitui_git::desktop::todo_ops::{Base, PlanRequest, TodoVerb};
use pitui_git::desktop::{
    Action, Refs,
    discard::RestoreTarget,
    ref_ops::{Changes, Start, SwitchTarget, Track, Which},
    remote_ops::{Remote, RemoteError},
    select::SelectionSide,
};

use crate::activity::{ActivityId, ActivityState};
use crate::activity_jobs::{SyncJob, SyncLanded, SyncRequest};
use crate::activity_panel;
use crate::app_state::{AppState, TabItem};
use crate::blame_state::BlameSubject;
use crate::blame_view;
use crate::changes::render_changes;
use crate::commit_editor::Editor;
use crate::confirm_dialog;
use crate::diff_state::{DiffOptions, DiffTarget, next_context};
use crate::diff_view::{self, DiffAction, DiffScrolls, wrap_columns};
use crate::file_tree::FileRow;
use crate::git_io;
use crate::history::render_history;
use crate::history_page;
use crate::history_state::HistorySubject;
use crate::image_state::ImageMode;
use crate::image_view::to_render_image;
use crate::keys::{
    ApplyPatch, BisectBad, BisectGood, BisectSkip, BlameJumpNext, BlameJumpPrev, BlameOlder, Clone,
    CloseTab, Commit, CommitAndPush, ConfirmGo, CopyAuthor, CopyMessage, CopyOid, CopySubject,
    CycleFocus, CycleFocusBack, CycleLayout, Escape, ExportPatch, Fetch, FetchAll, Find, FindNext,
    FindPrev, FoldAll, FoldMerge, GoBack, GoForward, GoToParent, HunkNext, NewTab, NewWindow,
    NextTab, OpenManager, OpenRepository, OpenReviewWindow, PastePatch, PreviousTab, Pull, Push,
    QuickBranch, QuickLaunch, Quit, Refresh, ReopenTab, SelectNext, SelectPrev, ShowActivity,
    ShowRemotes, ShowSearch, ShowStats, StageLines, SwapCompareEnds, ToggleDetails, ToggleReflog,
    ToggleStage, UnfoldAll, UnfoldMerge, UnstageLines,
};
use crate::merge_dialogs::{MergeOption, RebaseOption};
use crate::merge_editor::Choice;
use crate::palette::{self, Palette, render_palette};
use crate::patch_dialog;
use crate::patches::{self, Destination, ExportRequest};
use crate::pick_dialogs::{ChosenCommit, PickKind};
use crate::quick_launch::{LaunchId, LaunchItem, Outcome as LaunchOutcome};
use crate::ref_actions::{
    RefDialog, RefField, RefJob, StashOption, count_text, start_label, switch_target, track_text,
};
use crate::ref_dialog;
use crate::ref_menu::{self, MenuId, MenuKind, MenuTarget, RefMenu};
use crate::ref_tree::Sort;
use crate::remote_dialogs::{
    RemoteRequest, RemoteRow, RemoteStep, RemotesDraft, test_failure, test_summary,
};
use crate::remotes_dialog::{self, RemotesField};
use crate::search_page::render_search;
use crate::search_state::{SearchEdit, SearchField};
use crate::sidebar::render_sidebar;
use crate::state::{DetailsPage, IgnoreEdit, IgnoreKind, Pane, RefEdit, Session};
use crate::stats_page;
use crate::stats_state::{StatsOver, StatsSpan};
use crate::sync_dialog::{render_pull_dialog, render_push_dialog};
use crate::sync_dialogs::{
    PullDraft, PushDraft, SyncPhase, ahead_text, behind_text, candidates, remote_of,
};
use crate::tabs::{TabId, WindowId};
use crate::text_input::{Key, Outcome, TextInput, is_paste, key_from_keystroke};
use crate::theme;
use crate::todo_dialogs::{TodoDraft, TodoOption, TodoPreset};
use pitui_git::desktop::patch_io::ImportMode;

pub struct Workspace {
    focus_handle: FocusHandle,
    /// The panes Tab cycles through; each focuses on click.
    sidebar_focus: FocusHandle,
    list_focus: FocusHandle,
    details_focus: FocusHandle,
    files_focus: FocusHandle,
    diff_focus: FocusHandle,
    find_focus: FocusHandle,
    file_filter_focus: FocusHandle,
    ignore_focus: FocusHandle,
    commit_focus: FocusHandle,
    /// The result column of the merge editor, where the text is edited.
    merge_focus: FocusHandle,
    /// The filter field of the sidebar's refs.
    ref_filter_focus: FocusHandle,
    /// One handle per field of the search form, in [`SearchField::ALL`] order.
    search_focus: Vec<FocusHandle>,
    /// The results list of the search pane, where the arrow keys and Delete go.
    results_focus: FocusHandle,
    /// The query field of the palette.
    palette_focus: FocusHandle,
    /// The quick-launch palette, while it is open; `None` otherwise.
    palette: Option<Palette>,
    /// Where the focus was when the palette opened, to put it back there.
    palette_return: Option<FocusHandle>,
    /// The fields of the ref dialog, one handle each.
    ref_name_focus: FocusHandle,
    ref_message_focus: FocusHandle,
    /// The step list of the interactive rebase dialog, which has the focus
    /// while that dialog is open: the arrow bindings reach it as actions.
    todo_focus: FocusHandle,
    /// The step dragged in that list and where it would land, as its rows saw
    /// the pointer; the release is read here, since it can end over anything.
    todo_drag: Rc<Cell<Option<(usize, usize)>>>,
    /// The menu a ref row opened on a right click, while it is open.
    ref_menu: Option<RefMenu>,
    /// Where the focus was when the ref dialog opened, to put it back there.
    ref_return: Option<FocusHandle>,
    /// The remotes dialog of the active tab, while it is open; see
    /// [`crate::remotes_dialog`].
    remotes: Option<RemotesDraft>,
    /// The repository the dialog is about; the dialog closes when the active
    /// tab shows another one.
    remotes_root: Option<std::path::PathBuf>,
    /// The fields of the remotes dialog: the remote's name and its URL.
    remotes_name_focus: FocusHandle,
    remotes_url_focus: FocusHandle,
    /// The two fields as they are typed; the draft gets every change, and they
    /// are re-filled from it when its step moves.
    remotes_name: TextInput,
    remotes_url: TextInput,
    /// Where the focus goes once the dialog is drawn: a field of its form, or
    /// back where it was before it opened when the list shows.
    remotes_focus_pending: Option<RemotesTarget>,
    /// Where the focus was when the remotes dialog opened, to put it back.
    remotes_return: Option<FocusHandle>,
    /// The cancel flag of the connection test the remotes dialog runs; the
    /// process is killed when the dialog closes or the test is asked again.
    remotes_test_cancel: Option<Arc<AtomicBool>>,
    /// The push dialog of the active tab, while it is open; see
    /// [`crate::sync_dialogs`].
    push: Option<PushDraft>,
    /// The pull dialog of the active tab, while it is open.
    pull: Option<PullDraft>,
    /// The repository the sync dialogs are about; they close when the active
    /// tab shows another one.
    sync_repo: Option<SyncRepo>,
    /// Where the focus was when a sync dialog opened, to put it back.
    sync_return: Option<FocusHandle>,
    /// Takes the focus once a sync dialog is drawn, so its keys go there.
    sync_focus: FocusHandle,
    /// Set when the push dialog opened after its read landed; the next frame
    /// hands it the focus.
    sync_focus_pending: bool,
    /// The cancel flag of the push plan in flight; the process is killed when
    /// the dialog closes or another plan is asked for.
    plan_cancel: Option<Arc<AtomicBool>>,
    /// Whether the activity list is expanded over the content; the strip at
    /// the bottom shows a running job either way.
    activity_open: bool,
    /// The activity whose detail the list shows under its row, while it is
    /// the one.
    activity_expanded: Option<ActivityId>,
    /// The results list of the search pane, kept on screen while the
    /// selection moves with the keyboard.
    search_scroll: gpui::UniformListScrollHandle,
    /// The rows of the file history page and the lines of the blame page.
    history_scroll: gpui::UniformListScrollHandle,
    blame_scroll: gpui::UniformListScrollHandle,
    /// Whether the Recent menu of the search form is open. Purely a view
    /// concern: the searches it lists belong to the session.
    search_menu_open: bool,
    /// Bounds of the search form's Recent button as last painted, for the
    /// menu it opens.
    search_recent_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Set when something showed the history pane from outside the list; the
    /// next frame hands the list the focus, which may sit in a pane that is
    /// no longer drawn.
    list_focus_pending: bool,
    /// Bounds of the history column, measured at paint time: the layout
    /// decision needs its width before the details are arranged.
    column_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The bounds of the statistics page's body, read one frame late for the
    /// treemap's layout.
    page_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Bounds of the list/divider/details container, for the splitter drag.
    split_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Bounds of the patch column as last painted, for the wrap budget.
    diff_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Bounds of the Ignore button as last painted, so the menu it opens can
    /// leave a press on it alone.
    ignore_button_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Bounds of the Patch button as last painted, for the same reason.
    patch_button_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Bounds of the Recent button as last painted, for the menu it opens.
    recent_button_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Where the commit editor's caret was last painted: the window the input
    /// method asks about when it places its candidates.
    commit_caret_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// First line of the commit message on screen, kept between frames.
    commit_first_line: Rc<Cell<usize>>,
    /// Where the merge editor's caret was last painted, for the input method.
    merge_caret_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The left column of the merge editor shows the common ancestor rather
    /// than our side; a view concern.
    merge_base: bool,
    /// Whether the Recent menu of the commit pane is open. Purely a view
    /// concern: the messages it lists belong to the session.
    commit_menu_open: bool,
    /// The patch the column drew last, per tab: its scroll offset belongs to
    /// it until another patch is drawn.
    rendered_diff: Option<(TabId, DiffTarget)>,
    /// Bounds of the swipe box of a binary file's pictures as last painted,
    /// for the divider drag.
    image_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The pictures on screen as the GPU takes them, by picture number: the
    /// conversion runs off the UI thread and lands a frame later.
    image_cache: HashMap<u64, Arc<RenderImage>>,
    /// The pictures whose conversion is running, so none is started twice.
    image_uploading: HashSet<u64>,
    /// Keeps the selected file on screen while the column is stepped through
    /// with the keyboard.
    file_scroll: gpui::UniformListScrollHandle,
    /// Scrolls the merge editor's lines, and keeps the selected conflict on
    /// screen.
    merge_scroll: gpui::UniformListScrollHandle,
    window: WindowId,
    app: Entity<AppState>,
    title: String,
    /// Re-renders whenever the shared state changes.
    _subscription: Subscription,
}

impl Workspace {
    pub(crate) fn new(
        app: Entity<AppState>,
        window: WindowId,
        native: NativeWindowId,
        cx: &mut Context<Self>,
    ) -> Self {
        app.update(cx, |app, _| app.attach(window, native));
        let subscription = cx.observe(&app, |view, app, cx| {
            view.sync_landed(&app, cx);
            cx.notify();
        });
        Self {
            focus_handle: cx.focus_handle(),
            sidebar_focus: cx.focus_handle(),
            list_focus: cx.focus_handle(),
            details_focus: cx.focus_handle(),
            files_focus: cx.focus_handle(),
            diff_focus: cx.focus_handle(),
            find_focus: cx.focus_handle(),
            file_filter_focus: cx.focus_handle(),
            ignore_focus: cx.focus_handle(),
            commit_focus: cx.focus_handle(),
            merge_focus: cx.focus_handle(),
            ref_filter_focus: cx.focus_handle(),
            search_focus: SearchField::ALL.iter().map(|_| cx.focus_handle()).collect(),
            results_focus: cx.focus_handle(),
            palette_focus: cx.focus_handle(),
            palette: None,
            palette_return: None,
            ref_name_focus: cx.focus_handle(),
            ref_message_focus: cx.focus_handle(),
            todo_focus: cx.focus_handle(),
            todo_drag: Rc::new(Cell::new(None)),
            ref_menu: None,
            ref_return: None,
            remotes: None,
            remotes_root: None,
            remotes_name_focus: cx.focus_handle(),
            remotes_url_focus: cx.focus_handle(),
            remotes_name: TextInput::default(),
            remotes_url: TextInput::default(),
            remotes_focus_pending: None,
            remotes_return: None,
            remotes_test_cancel: None,
            push: None,
            pull: None,
            sync_repo: None,
            sync_return: None,
            sync_focus: cx.focus_handle(),
            sync_focus_pending: false,
            plan_cancel: None,
            activity_open: false,
            activity_expanded: None,
            search_scroll: gpui::UniformListScrollHandle::new(),
            history_scroll: gpui::UniformListScrollHandle::new(),
            blame_scroll: gpui::UniformListScrollHandle::new(),
            search_menu_open: false,
            search_recent_bounds: Rc::new(Cell::new(None)),
            list_focus_pending: false,
            column_bounds: Rc::new(Cell::new(None)),
            page_bounds: Rc::new(Cell::new(None)),
            split_bounds: Rc::new(Cell::new(None)),
            diff_bounds: Rc::new(Cell::new(None)),
            ignore_button_bounds: Rc::new(Cell::new(None)),
            patch_button_bounds: Rc::new(Cell::new(None)),
            recent_button_bounds: Rc::new(Cell::new(None)),
            commit_caret_bounds: Rc::new(Cell::new(None)),
            commit_first_line: Rc::new(Cell::new(0)),
            merge_caret_bounds: Rc::new(Cell::new(None)),
            merge_base: false,
            commit_menu_open: false,
            rendered_diff: None,
            image_bounds: Rc::new(Cell::new(None)),
            image_cache: HashMap::new(),
            image_uploading: HashSet::new(),
            file_scroll: gpui::UniformListScrollHandle::new(),
            merge_scroll: gpui::UniformListScrollHandle::new(),
            window,
            app,
            title: String::new(),
            _subscription: subscription,
        }
    }

    pub(crate) fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub(crate) fn sidebar_focus(&self) -> FocusHandle {
        self.sidebar_focus.clone()
    }

    pub(crate) fn list_focus(&self) -> FocusHandle {
        self.list_focus.clone()
    }

    pub(crate) fn details_focus(&self) -> FocusHandle {
        self.details_focus.clone()
    }

    pub(crate) fn files_focus(&self) -> FocusHandle {
        self.files_focus.clone()
    }

    pub(crate) fn diff_focus(&self) -> FocusHandle {
        self.diff_focus.clone()
    }

    pub(crate) fn find_focus(&self) -> FocusHandle {
        self.find_focus.clone()
    }

    pub(crate) fn file_filter_focus(&self) -> FocusHandle {
        self.file_filter_focus.clone()
    }

    pub(crate) fn ignore_focus(&self) -> FocusHandle {
        self.ignore_focus.clone()
    }

    pub(crate) fn commit_focus(&self) -> FocusHandle {
        self.commit_focus.clone()
    }

    pub(crate) fn merge_focus(&self) -> FocusHandle {
        self.merge_focus.clone()
    }

    pub(crate) fn merge_scroll_handle(&self) -> gpui::UniformListScrollHandle {
        self.merge_scroll.clone()
    }

    pub(crate) fn merge_caret_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.merge_caret_bounds.clone()
    }

    /// Whether the merge editor's left column shows the ancestor.
    pub(crate) fn merge_base_shown(&self) -> bool {
        self.merge_base
    }

    pub(crate) fn ref_filter_focus(&self) -> FocusHandle {
        self.ref_filter_focus.clone()
    }

    /// The focus handle of one field of the search form.
    pub(crate) fn search_focus(&self, field: SearchField) -> FocusHandle {
        self.search_focus[field as usize].clone()
    }

    pub(crate) fn results_focus(&self) -> FocusHandle {
        self.results_focus.clone()
    }

    pub(crate) fn palette_focus(&self) -> FocusHandle {
        self.palette_focus.clone()
    }

    pub(crate) fn palette(&self) -> Option<&Palette> {
        self.palette.as_ref()
    }

    /// Scroll handle of the search pane's results list.
    pub(crate) fn search_scroll_handle(&self) -> gpui::UniformListScrollHandle {
        self.search_scroll.clone()
    }

    /// Scroll handle of the file history page's rows.
    pub(crate) fn history_scroll_handle(&self) -> gpui::UniformListScrollHandle {
        self.history_scroll.clone()
    }

    /// Scroll handle of the blame page's lines.
    pub(crate) fn blame_scroll_handle(&self) -> gpui::UniformListScrollHandle {
        self.blame_scroll.clone()
    }

    /// Whether the Recent menu of the search form is open.
    pub(crate) fn search_menu_open(&self) -> bool {
        self.search_menu_open
    }

    /// Bounds of the search form's Recent button as last painted, if it was.
    pub(crate) fn search_recent_bounds(&self) -> Option<Bounds<Pixels>> {
        self.search_recent_bounds.get()
    }

    /// Cell the search form's Recent button writes its bounds into at paint
    /// time.
    pub(crate) fn search_recent_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.search_recent_bounds.clone()
    }

    /// Whether the Recent menu of the commit pane is open.
    pub(crate) fn commit_menu_open(&self) -> bool {
        self.commit_menu_open
    }

    /// Cell the commit editor writes the first line it drew into.
    pub(crate) fn commit_first_line_cell(&self) -> Rc<Cell<usize>> {
        self.commit_first_line.clone()
    }

    /// Cell the commit editor's caret writes its bounds into at paint time.
    pub(crate) fn commit_caret_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.commit_caret_bounds.clone()
    }

    /// Bounds of the Recent button as last painted, if it was.
    pub(crate) fn recent_button_bounds(&self) -> Option<Bounds<Pixels>> {
        self.recent_button_bounds.get()
    }

    /// Cell the Recent button writes its bounds into at paint time.
    pub(crate) fn recent_button_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.recent_button_bounds.clone()
    }

    /// Cell the patch column writes its bounds into at paint time.
    pub(crate) fn diff_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.diff_bounds.clone()
    }

    /// Bounds of the Ignore button as last painted, if it was.
    pub(crate) fn ignore_button_bounds(&self) -> Option<Bounds<Pixels>> {
        self.ignore_button_bounds.get()
    }

    /// Cell the Ignore button writes its bounds into at paint time.
    pub(crate) fn ignore_button_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.ignore_button_bounds.clone()
    }

    /// Bounds of the Patch button as last painted, if it was.
    pub(crate) fn patch_button_bounds(&self) -> Option<Bounds<Pixels>> {
        self.patch_button_bounds.get()
    }

    /// Cell the Patch button writes its bounds into at paint time.
    pub(crate) fn patch_button_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.patch_button_bounds.clone()
    }

    /// Scroll handles of the active tab's patch column.
    pub(crate) fn diff_scrolls(&self, cx: &App) -> DiffScrolls {
        let app = self.app.read(cx);
        app.active_tab(self.window)
            .map(|tab| app.diff_scrolls(tab))
            .unwrap_or_default()
    }

    /// Bounds of the history column as last painted, if it was.
    pub(crate) fn column_bounds(&self) -> Option<Bounds<Pixels>> {
        self.column_bounds.get()
    }

    /// Cell the history column writes its bounds into at paint time; a canvas
    /// or prepaint listener keeps a clone.
    pub(crate) fn column_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.column_bounds.clone()
    }

    /// The bounds the statistics page's body had on the previous frame.
    pub(crate) fn page_bounds(&self) -> Option<Bounds<Pixels>> {
        self.page_bounds.get()
    }

    pub(crate) fn page_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.page_bounds.clone()
    }

    /// Bounds of the list/divider/details container as last painted.
    pub(crate) fn split_bounds(&self) -> Option<Bounds<Pixels>> {
        self.split_bounds.get()
    }

    /// Bounds of the patch column as last painted.
    pub(crate) fn diff_bounds(&self) -> Option<Bounds<Pixels>> {
        self.diff_bounds.get()
    }

    pub(crate) fn split_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.split_bounds.clone()
    }

    pub(crate) fn session<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        self.app.read(cx).session(self.window)
    }

    /// Scroll handle of the active tab's history list.
    pub(crate) fn scroll_handle(&self, cx: &App) -> gpui::UniformListScrollHandle {
        let app = self.app.read(cx);
        app.active_tab(self.window)
            .map(|tab| app.scroll_handle(tab))
            .unwrap_or_default()
    }

    pub(crate) fn file_scroll_handle(&self) -> gpui::UniformListScrollHandle {
        self.file_scroll.clone()
    }

    pub(crate) fn with_app<R>(
        &mut self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut AppState, &mut Context<AppState>) -> R,
    ) -> R {
        self.app.update(cx, update)
    }

    /// Keeps the native title in step with the active tab so several windows
    /// of one repository stay tellable apart in the system's window list.
    fn sync_title(&mut self, window: &mut Window, cx: &App) {
        let title = self
            .app
            .read(cx)
            .tab_strip(self.window)
            .into_iter()
            .find(|tab| tab.active)
            .map(|tab| tab.title)
            .unwrap_or_else(|| "pitui".to_string());
        if self.title != title {
            self.title = title;
            window.set_window_title(&self.title);
        }
    }

    fn render_tabs(&self, cx: &Context<Self>) -> Div {
        let tabs = self.app.read(cx).tab_strip(self.window);
        div()
            .flex_none()
            .h(px(theme::TAB_STRIP_HEIGHT))
            .w_full()
            .flex()
            .flex_row()
            .items_end()
            .gap_1()
            .px_2()
            .pb_1()
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .children(tabs.into_iter().map(|tab| render_tab(tab, cx)))
            .child(theme::tab_button(
                "new-tab",
                "+",
                cx.listener(|view, _, _, cx| view.open_repository(true, cx)),
            ))
    }

    fn render_toolbar(&self, cx: &Context<Self>) -> Div {
        let (label, path, changes, loading, can_back, can_forward, layout) = {
            let app = self.app.read(cx);
            match app.session(self.window) {
                Some(session) => (
                    session.repository_label(),
                    session.path_label(),
                    Some(session.working_tree_count()),
                    session.is_loading(),
                    session.can_go_back(),
                    session.can_go_forward(),
                    session.layout().label(),
                ),
                None => (
                    "No repository open".to_string(),
                    String::new(),
                    None,
                    false,
                    false,
                    false,
                    "Auto",
                ),
            }
        };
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
                            .child(label),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(10.5))
                            .line_height(px(13.0))
                            .text_color(theme::text_faint())
                            .child(path),
                    ),
            )
            .children(self.render_branch_badge(cx))
            .children(self.render_upstream_badge(cx))
            .children(changes.map(|changes| {
                theme::hint(if loading {
                    "Loading…".to_string()
                } else {
                    format!("{} change{}", changes, if changes == 1 { "" } else { "s" })
                })
            }))
            .children(can_back.then(|| {
                theme::button(
                    "go-back",
                    "← Back",
                    false,
                    cx.listener(|view, _, _, cx| view.go_back(cx)),
                )
            }))
            .children(can_forward.then(|| {
                theme::button(
                    "go-forward",
                    "Forward →",
                    false,
                    cx.listener(|view, _, _, cx| view.go_forward(cx)),
                )
            }))
            .children(self.app.read(cx).session(self.window).map(|_| {
                theme::button(
                    "cycle-layout",
                    format!("Layout: {layout}"),
                    false,
                    cx.listener(|view, _, _, cx| view.cycle_layout(cx)),
                )
            }))
            .children(self.app.read(cx).session(self.window).map(|_| {
                theme::button(
                    "fetch",
                    "Fetch",
                    false,
                    cx.listener(|view, _, _, cx| view.fetch(false, cx)),
                )
            }))
            // Pull and Push carry the counts of the current branch against its
            // upstream; the dialogs they open say the rest.
            .children(self.sync_counts(cx).map(|(behind, ahead)| {
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .child(theme::button(
                        "pull",
                        behind.map_or_else(|| "Pull".to_string(), |count| format!("Pull {count}")),
                        false,
                        cx.listener(|view, _, window, cx| view.open_pull(window, cx)),
                    ))
                    .child(theme::button(
                        "push",
                        ahead.map_or_else(|| "Push".to_string(), |count| format!("Push {count}")),
                        false,
                        cx.listener(|view, _, window, cx| {
                            view.open_push(Vec::new(), None, window, cx)
                        }),
                    ))
            }))
            // The Stash menu drops from its button: what there is to stash,
            // whether the entries show in the history, and the whole list.
            .children(self.app.read(cx).session(self.window).map(|_| {
                theme::button(
                    "stash",
                    "Stash \u{25be}",
                    false,
                    cx.listener(|view, event: &ClickEvent, _, cx| {
                        view.open_stashes_menu(event.position(), cx)
                    }),
                )
            }))
            .children(self.app.read(cx).session(self.window).map(|_| {
                theme::button(
                    "remotes",
                    "Remotes",
                    false,
                    cx.listener(|view, _, window, cx| view.open_remotes(window, cx)),
                )
            }))
            .child(theme::button(
                "refresh",
                "Refresh",
                false,
                cx.listener(|view, _, _, cx| view.refresh(cx)),
            ))
            .child(theme::button(
                "open",
                "Open Repository",
                true,
                cx.listener(|view, _, _, cx| view.open_repository(false, cx)),
            ))
            .child(theme::button(
                "repositories",
                "Repositories",
                false,
                cx.listener(|view, _, _, cx| view.open_manager(cx)),
            ))
    }

    /// The counts the Pull and Push buttons show of the current branch, once a
    /// repository is loaded; `None` of either when there is nothing to say.
    fn sync_counts(&self, cx: &Context<Self>) -> Option<(Option<String>, Option<String>)> {
        let session = self.app.read(cx).session(self.window)?;
        let track = session
            .current_branch_state()
            .map_or(Track::None, |state| state.track);
        Some((behind_text(track), ahead_text(track)))
    }

    fn render_branch_badge(&self, cx: &Context<Self>) -> Option<Div> {
        let session = self.app.read(cx).session(self.window)?;
        let snapshot = session.snapshot();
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
        Some(theme::badge(label, color, background))
    }

    /// The current branch against its upstream, beside the branch: no
    /// upstream, up to date, the counts to push and pull, or an upstream that
    /// is gone — each reads its own way, and none of them is a zero. Nothing
    /// while detached, unborn, or before the first load listed the branches.
    fn render_upstream_badge(&self, cx: &Context<Self>) -> Option<Div> {
        let session = self.app.read(cx).session(self.window)?;
        let state = session.current_branch_state()?;
        let upstream = state
            .upstream
            .as_deref()
            .and_then(|upstream| upstream.strip_prefix("refs/remotes/"))
            .unwrap_or("");
        let relation = match state.track {
            track @ (Track::Ahead(_) | Track::Behind(_) | Track::Diverged { .. }) => {
                count_text(track).unwrap_or_default()
            }
            track => track_text(track).to_string(),
        };
        let (label, color, background) = match state.track {
            Track::None => (relation, theme::text_muted(), theme::chip()),
            Track::UpToDate => (
                format!("{upstream} \u{2022} {relation}"),
                theme::text_muted(),
                theme::chip(),
            ),
            Track::Gone => (
                format!("{upstream} \u{2022} {relation}"),
                theme::warning(),
                rgb(0xf6eedb).into(),
            ),
            _ => (
                format!("{upstream} \u{2022} {relation}"),
                theme::accent(),
                theme::accent_soft(),
            ),
        };
        Some(theme::badge(label, color, background))
    }

    fn render_banner(&self, cx: &Context<Self>) -> Option<Div> {
        let (failure, notice, open_failure, write_failure) = {
            let app = self.app.read(cx);
            let session = app.session(self.window);
            (
                session
                    .and_then(|session| session.failure())
                    .map(str::to_string),
                session
                    .and_then(|session| session.notice())
                    .map(str::to_string),
                app.open_failure(self.window).map(str::to_string),
                session
                    .and_then(|session| session.write_failure())
                    .map(str::to_string),
            )
        };
        if let Some(message) = failure {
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
                        cx.listener(|view, _, _, cx| view.refresh(cx)),
                    )),
            );
        }
        if let Some(message) = write_failure {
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
                    .child(theme::caption("COULD NOT WRITE").text_color(theme::danger()))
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
                    // What Git refused is not retried from here: the working
                    // tree it would write to may have changed under it.
                    .child(theme::button(
                        "dismiss-write-failure",
                        "Dismiss",
                        false,
                        cx.listener(|view, _, _, cx| view.dismiss_write_failure(cx)),
                    )),
            );
        }
        if let Some(message) = open_failure {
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
                    .child(theme::caption("COULD NOT OPEN").text_color(theme::danger()))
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
                        "open-another",
                        "Open Repository",
                        false,
                        cx.listener(|view, _, _, cx| view.open_repository(false, cx)),
                    ))
                    .child(theme::button(
                        "open-manager",
                        "Repositories",
                        false,
                        cx.listener(|view, _, _, cx| view.open_manager(cx)),
                    )),
            );
        }
        // A commit outside the loaded history is offered as the start of the
        // walk; the notice that says so carries the button that takes it.
        let offer = self
            .session(cx)
            .is_some_and(|session| session.scope_offer().is_some());
        notice.map(|notice| {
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
                .children(offer.then(|| {
                    theme::button(
                        "show-history-from",
                        "Show the history from here",
                        false,
                        cx.listener(|view, _, _, cx| view.show_history_from_offer(cx)),
                    )
                }))
                .child(theme::button(
                    "dismiss",
                    "Dismiss",
                    false,
                    cx.listener(|view, _, _, cx| view.dismiss_notice(cx)),
                ))
        })
    }

    fn render_empty(&self, cx: &Context<Self>) -> Div {
        let (title, message, can_retry) = {
            let app = self.app.read(cx);
            match app.session(self.window) {
                Some(session) if session.is_loading() => (
                    "Reading repository…",
                    "Fetching the first snapshot from Git.",
                    false,
                ),
                Some(_) => (
                    "No repository available",
                    "The selected folder could not be read. Try again, or open another folder.",
                    true,
                ),
                None if app.open_failure(self.window).is_some() => (
                    "No repository available",
                    "The selected folder could not be opened. Open another folder.",
                    false,
                ),
                None => (
                    "No repository open",
                    "Open a folder that contains a Git repository.",
                    false,
                ),
            }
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
                        cx.listener(|view, _, _, cx| view.open_repository(false, cx)),
                    ))
                    .child(theme::button(
                        "empty-repositories",
                        "Repositories",
                        false,
                        cx.listener(|view, _, _, cx| view.open_manager(cx)),
                    ))
                    .when(can_retry, |this| {
                        this.child(theme::button(
                            "empty-retry",
                            "Try Again",
                            false,
                            cx.listener(|view, _, _, cx| view.refresh(cx)),
                        ))
                    }),
            )
            .child(theme::hint(picker_hint))
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.refresh(window, cx));
    }

    pub(crate) fn load_more(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.load_more(window, cx));
    }

    /// `another` opens a second tab for a worktree that is already open;
    /// otherwise that tab is brought forward.
    pub(crate) fn open_repository(&mut self, another: bool, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.open_repository(window, another, cx));
    }

    pub(crate) fn open_manager(&mut self, cx: &mut Context<Self>) {
        self.with_app(cx, |app, cx| app.open_manager(cx));
    }

    /// Opens the clone dialog of the repository manager, which comes forward
    /// for it: a clone is no repository window's own job, and the result lands
    /// in the list and in this window.
    pub(crate) fn open_clone(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.open_clone(Some(window), cx));
    }

    /// Fetches the remote of the current branch, or every remote — pruning
    /// the tracking refs that are gone — with `all`; the job shows in the
    /// activity list, never in a dialog.
    pub(crate) fn fetch(&mut self, all: bool, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.fetch_window(window, all, cx));
    }

    /// Asks the Git process of activity `id` to stop.
    pub(crate) fn cancel_activity(&mut self, id: ActivityId, cx: &mut Context<Self>) {
        self.with_app(cx, |app, cx| app.cancel_activity(id, cx));
    }

    /// Runs the fetch of activity `id` again, in a tab of its repository.
    pub(crate) fn retry_activity(&mut self, id: ActivityId, cx: &mut Context<Self>) {
        self.with_app(cx, |app, cx| app.retry_activity(id, cx));
    }

    pub(crate) fn clear_finished_activities(&mut self, cx: &mut Context<Self>) {
        self.with_app(cx, |app, cx| app.clear_finished_activities(cx));
    }

    /// Sets the automatic fetch interval; `None` switches it off.
    pub(crate) fn set_auto_fetch(&mut self, minutes: Option<u32>, cx: &mut Context<Self>) {
        self.with_app(cx, |app, cx| app.set_auto_fetch(minutes, cx));
    }

    /// Shows or hides the activity list over the content.
    pub(crate) fn toggle_activity(&mut self, cx: &mut Context<Self>) {
        self.activity_open = !self.activity_open;
        cx.notify();
    }

    pub(crate) fn activity_open(&self) -> bool {
        self.activity_open
    }

    /// The activity whose detail the list shows under its row; a click on the
    /// row shows it, a click on the one shown hides it.
    pub(crate) fn activity_expanded(&self) -> Option<ActivityId> {
        self.activity_expanded
    }

    pub(crate) fn toggle_activity_detail(&mut self, id: ActivityId, cx: &mut Context<Self>) {
        self.activity_expanded = (self.activity_expanded != Some(id)).then_some(id);
        cx.notify();
    }

    pub(crate) fn app(&self) -> &Entity<AppState> {
        &self.app
    }

    // Remotes dialog -----------------------------------------------------------

    /// The remotes dialog of the active tab, while it is open; see
    /// [`crate::remotes_dialog`].
    pub(crate) fn remotes(&self) -> Option<&RemotesDraft> {
        self.remotes.as_ref()
    }

    /// Opens the remotes dialog of the active tab. The remotes are read on a
    /// background thread and the dialog opens once Git answered: on the list,
    /// straight onto the Add form for a repository without a remote, with
    /// Git's words for one it could not read. Where the focus was is
    /// remembered for when the dialog closes.
    pub(crate) fn open_remotes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.remotes.is_some()
            || self.remotes_root.is_some()
            || self.repository_root(cx).is_none()
        {
            return;
        }
        self.remotes_return = Some(
            window
                .focused(cx)
                .unwrap_or_else(|| self.list_focus.clone()),
        );
        self.read_remotes(cx);
    }

    /// Reads the remotes on a background thread and opens the dialog once Git
    /// answered; the focus goes back where [`Workspace::remotes_return`] says.
    fn read_remotes(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.repository_root(cx) else {
            return;
        };
        self.remotes_root = Some(root.clone());
        let task = cx.background_spawn(git_io::remotes(root));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            _ = this.update(cx, |view, cx| view.remotes_loaded(result, cx));
        })
        .detach();
        cx.notify();
    }

    /// The root of the active tab's repository, as Git is asked for it.
    fn repository_root(&self, cx: &App) -> Option<std::path::PathBuf> {
        self.session(cx)
            .and_then(|session| session.root().map(|root| root.to_path_buf()))
    }

    /// The remotes as Git gave them: the dialog opens on the list, or on the
    /// Add form for a repository without one; a read that failed opens it with
    /// Git's words and nothing in the list.
    fn remotes_loaded(&mut self, result: Result<Vec<Remote>, RemoteError>, cx: &mut Context<Self>) {
        let failed = result.is_err();
        let mut draft = match result {
            Ok(remotes) => RemotesDraft::new(remotes.into_iter().map(row_of).collect()),
            Err(error) => {
                let mut draft = RemotesDraft::new(Vec::new());
                draft.error = Some(error.to_string());
                draft
            }
        };
        let form = !failed && draft.begin_add_or_nothing();
        self.remotes = Some(draft);
        self.sync_remotes_inputs();
        self.remotes_focus_pending = form.then_some(RemotesTarget::Field(RemotesField::Name));
        cx.notify();
    }

    /// Re-fills the two fields of the dialog from the draft where they differ:
    /// after its step moved, the URL was switched or a write landed. While the
    /// user types they already agree, so the caret stays where it is.
    fn sync_remotes_inputs(&mut self) {
        let Some(draft) = &self.remotes else {
            return;
        };
        self.remotes_name.set_text(&draft.name);
        self.remotes_url.set_text(&draft.url);
    }

    /// The focus handle of one field of the remotes dialog.
    pub(crate) fn remotes_focus(&self, field: RemotesField) -> FocusHandle {
        match field {
            RemotesField::Name => self.remotes_name_focus.clone(),
            RemotesField::Url => self.remotes_url_focus.clone(),
        }
    }

    /// A key of one of the dialog's fields: the edit reaches the draft as
    /// typed, Enter submits the form, Escape closes the dialog, and a copy or
    /// cut goes to the clipboard.
    pub(crate) fn remotes_field_key(
        &mut self,
        which: RemotesField,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.field_key(keystroke, cx) else {
            return;
        };
        let input = match which {
            RemotesField::Name => &mut self.remotes_name,
            RemotesField::Url => &mut self.remotes_url,
        };
        let outcome = input.key(key);
        match outcome {
            Outcome::Ignored => return,
            Outcome::Changed => {
                let text = input.text().to_owned();
                if let Some(draft) = self.remotes.as_mut() {
                    match which {
                        RemotesField::Name => draft.edit_name(text),
                        RemotesField::Url => draft.edit_url(text),
                    }
                }
            }
            Outcome::Submitted { .. } => self.submit_remotes(cx),
            Outcome::Escape => self.close_remotes(window, cx),
            Outcome::Copied(text) => {
                if let Some(text) = text {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
        }
        cx.notify();
        cx.stop_propagation();
    }

    /// Test connection: `ls-remote` on a background thread against the URL as
    /// typed, from the repository; the verdict lands in the draft, in place.
    pub(crate) fn test_remotes_url(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.remotes.as_mut() else {
            return;
        };
        if !draft.begin_test() {
            return;
        }
        let url = draft.url.trim().to_owned();
        let Some(root) = self.remotes_root.clone() else {
            return;
        };
        self.stop_remotes_test();
        let cancel = Arc::new(AtomicBool::new(false));
        self.remotes_test_cancel = Some(cancel.clone());
        let task = cx.background_spawn(git_io::test_url(root, url, cancel));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            _ = this.update(cx, |view, cx| {
                view.remotes_test_cancel = None;
                let verdict = result.map_or_else(
                    |error| Err(test_failure(&error)),
                    |report| Ok(test_summary(&report)),
                );
                if let Some(draft) = view.remotes.as_mut() {
                    draft.finish_test(verdict);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Switches the URL field between HTTPS and SSH, where both forms exist.
    pub(crate) fn toggle_remotes_url(&mut self, cx: &mut Context<Self>) {
        let toggled = self
            .remotes
            .as_mut()
            .is_some_and(|draft| draft.toggle_url(git_io::toggle_url));
        if toggled {
            self.sync_remotes_inputs();
        }
        cx.notify();
    }

    /// Add, Edit or Rename: the form is validated first, so a refusal costs no
    /// write; the write goes to Git on a background thread and the list is
    /// read again once it landed. The dialog stays open — on the list after a
    /// write that landed, on the form with Git's words after one that did not.
    pub(crate) fn submit_remotes(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.remotes.as_ref() else {
            return;
        };
        let names: Vec<String> = draft.rows().iter().map(|row| row.name.clone()).collect();
        let checked = draft.validate(
            |name| git_io::check_remote_name(name).map_err(|error| error.to_string()),
            |url| git_io::check_url(url).map_err(|error| error.to_string()),
            |name| names.iter().any(|existing| existing == name),
        );
        if let Err(error) = checked {
            if let Some(draft) = self.remotes.as_mut() {
                draft.error = Some(error);
            }
            cx.notify();
            return;
        }
        let Some(request) = draft.request() else {
            return;
        };
        if !self
            .remotes
            .as_mut()
            .is_some_and(|draft| draft.begin_write())
        {
            return;
        }
        self.stop_remotes_test();
        let Some(root) = self.remotes_root.clone() else {
            return;
        };
        let select = select_after(&request);
        let task = cx.background_spawn(async move {
            let written = match &request {
                RemoteRequest::Add { name, url } => {
                    git_io::add_remote(root.clone(), name.clone(), url.clone())
                        .await
                        .map(|_| ())
                }
                RemoteRequest::SetUrl { name, url } => {
                    git_io::set_remote_url(root.clone(), name.clone(), url.clone(), false).await
                }
                RemoteRequest::Rename { old, new } => {
                    git_io::rename_remote(root.clone(), old.clone(), new.clone()).await
                }
            };
            write_and_reread(root, written).await
        });
        cx.spawn(async move |this, cx| {
            let (written, rows) = task.await;
            _ = this.update(cx, |view, cx| {
                view.remotes_written(written, rows, select, cx)
            });
        })
        .detach();
        cx.notify();
    }

    /// Remove: the selected remote goes from this repository's configuration —
    /// its tracking refs with it, nothing on the host — and the list is read
    /// again once it landed.
    pub(crate) fn remove_remote(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.remotes.as_mut().and_then(RemotesDraft::begin_remove) else {
            return;
        };
        let Some(root) = self.remotes_root.clone() else {
            return;
        };
        let task = cx.background_spawn(async move {
            let removed = git_io::remove_remote(root.clone(), name).await;
            write_and_reread(root, removed).await
        });
        cx.spawn(async move |this, cx| {
            let (written, rows) = task.await;
            _ = this.update(cx, |view, cx| view.remotes_written(written, rows, None, cx));
        })
        .detach();
        cx.notify();
    }

    /// Lands a write: the draft hears how it went, and the list as Git gives
    /// it now replaces the stale one — `select` named first while it is there,
    /// so a renamed remote stays the selected one.
    fn remotes_written(
        &mut self,
        written: Result<(), String>,
        rows: Option<Vec<Remote>>,
        select: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let on_list = {
            let Some(draft) = self.remotes.as_mut() else {
                return;
            };
            let _ = draft.finish_write(written);
            if let Some(remotes) = rows {
                draft.accept_remotes(remotes.into_iter().map(row_of).collect());
                if let Some(name) = select
                    && let Some(at) = draft.rows().iter().position(|row| row.name == name)
                {
                    draft.select(at);
                }
            }
            draft.step == RemoteStep::List
        };
        self.sync_remotes_inputs();
        if on_list {
            self.remotes_focus_pending = Some(RemotesTarget::Back);
        }
        cx.notify();
    }

    /// Add from the list: the empty form, the name field focused.
    pub(crate) fn add_remote(&mut self, cx: &mut Context<Self>) {
        self.remotes_form(
            |draft| {
                draft.begin_add();
                true
            },
            RemotesField::Name,
            cx,
        );
    }

    /// Edit from the list, or a double click on a row: the selected remote's
    /// URL as the form, the URL field focused.
    pub(crate) fn edit_remote(&mut self, cx: &mut Context<Self>) {
        self.remotes_form(RemotesDraft::begin_edit, RemotesField::Url, cx);
    }

    /// Rename from the list: the selected remote's name as the form, the name
    /// field focused.
    pub(crate) fn rename_remote(&mut self, cx: &mut Context<Self>) {
        self.remotes_form(RemotesDraft::begin_rename, RemotesField::Name, cx);
    }

    /// A click on a row of the list selects it; a double click opens it for
    /// editing.
    pub(crate) fn select_remote(&mut self, index: usize, edit: bool, cx: &mut Context<Self>) {
        let opened = self
            .remotes
            .as_mut()
            .map(|draft| {
                draft.select(index);
                edit && draft.begin_edit()
            })
            .unwrap_or(false);
        if opened {
            self.stop_remotes_test();
            self.sync_remotes_inputs();
            self.remotes_focus_pending = Some(RemotesTarget::Field(RemotesField::Url));
        }
        cx.notify();
    }

    /// Opens one of the dialog's forms through `begin`, which says whether it
    /// did; the fields follow the draft and `field` takes the focus once the
    /// form is drawn.
    fn remotes_form(
        &mut self,
        begin: impl FnOnce(&mut RemotesDraft) -> bool,
        field: RemotesField,
        cx: &mut Context<Self>,
    ) {
        let opened = self.remotes.as_mut().is_some_and(begin);
        if !opened {
            return;
        }
        self.stop_remotes_test();
        self.sync_remotes_inputs();
        self.remotes_focus_pending = Some(RemotesTarget::Field(field));
        cx.notify();
    }

    /// Cancel on a form: back to the list, the form forgotten; a connection
    /// test still running is killed, since its answer is no longer wanted.
    pub(crate) fn remotes_back_to_list(&mut self, cx: &mut Context<Self>) {
        if let Some(draft) = self.remotes.as_mut() {
            draft.back();
        }
        self.stop_remotes_test();
        self.sync_remotes_inputs();
        self.remotes_focus_pending = Some(RemotesTarget::Back);
        cx.notify();
    }

    /// Closes the dialog — a connection test still running is killed — and
    /// puts the focus back where it was when it opened.
    pub(crate) fn close_remotes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.remotes.take().is_none() {
            return;
        }
        self.remotes_root = None;
        self.remotes_focus_pending = None;
        self.stop_remotes_test();
        self.remotes_refocus(window, cx, true);
        cx.notify();
    }

    /// Kills the connection test of the dialog, if one runs.
    fn stop_remotes_test(&mut self) {
        if let Some(flag) = self.remotes_test_cancel.take() {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// The focus back where it was before the dialog opened, or in the commit
    /// list; the place is kept for the dialog's close unless `closing`.
    fn remotes_refocus(&mut self, window: &mut Window, cx: &mut Context<Self>, closing: bool) {
        let back = if closing {
            self.remotes_return.take()
        } else {
            self.remotes_return.clone()
        }
        .unwrap_or_else(|| self.list_focus.clone());
        back.focus(window, cx);
    }

    /// A key of one of the dialog's fields, for the renderer.
    pub(crate) fn remotes_input(&self, which: RemotesField) -> &TextInput {
        match which {
            RemotesField::Name => &self.remotes_name,
            RemotesField::Url => &self.remotes_url,
        }
    }

    // Sync dialogs: push and pull ------------------------------------------
    //
    // The push dialog asks Git what a push would do (`git_io::push_plan`) and
    // shows that; the push itself, and the pull, run as activities
    // (`AppState::start_sync`), so they show in the activity list and outlive
    // the dialog. Git's answer lands in `AppState::sync_landed`, and
    // [`Workspace::sync_landed`] hands it to the dialog waiting for it.

    /// The push dialog of the active tab, while it is open.
    pub(crate) fn push(&self) -> Option<&PushDraft> {
        self.push.as_ref()
    }

    /// The pull dialog of the active tab, while it is open.
    pub(crate) fn pull(&self) -> Option<&PullDraft> {
        self.pull.as_ref()
    }

    /// The handle that takes the focus while a sync dialog is open.
    pub(crate) fn sync_focus(&self) -> FocusHandle {
        self.sync_focus.clone()
    }

    /// What the activity list says of the push or pull `id` right now, for the
    /// dialog that waits for it.
    pub(crate) fn sync_status(&self, id: ActivityId, cx: &App) -> Option<String> {
        let log = self.app.read(cx).activity();
        Some(log.status_text(log.get(id)?))
    }

    /// Whether the push or pull `id` can still be stopped.
    pub(crate) fn sync_cancellable(&self, id: ActivityId, cx: &App) -> bool {
        self.app
            .read(cx)
            .activity()
            .get(id)
            .is_some_and(|activity| {
                matches!(
                    activity.state,
                    ActivityState::Queued | ActivityState::Running
                )
            })
    }

    /// The repository the sync dialogs are about: where Git runs, the key
    /// every tab of it shares, and what the window calls it.
    fn sync_repo(&self, cx: &App) -> Option<SyncRepo> {
        let app = self.app.read(cx);
        let tab = app
            .active_tab(self.window)
            .and_then(|tab| app.windows.tab(tab))?;
        Some(SyncRepo {
            root: tab.session.root()?.to_path_buf(),
            repo_key: tab.worktree.repo.as_path().to_path_buf(),
            label: tab.session.repository_label(),
        })
    }

    /// Opens the push dialog of the active tab: on `tags`, or on the current
    /// branch and the others when there are none — `branch` narrows it to one
    /// branch. The remotes and the refs are read on a background thread and
    /// the dialog opens once Git answered; a repository without a remote goes
    /// to the remotes dialog, as a push has nowhere to go. Where the focus was
    /// is remembered for when the dialog closes.
    pub(crate) fn open_push(
        &mut self,
        tags: Vec<String>,
        branch: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.push.is_some() || self.pull.is_some() || self.sync_repo.is_some() {
            return;
        }
        let Some(repo) = self.sync_repo(cx) else {
            return;
        };
        self.sync_repo = Some(repo.clone());
        self.sync_return = Some(
            window
                .focused(cx)
                .unwrap_or_else(|| self.list_focus.clone()),
        );
        let task = cx.background_spawn(async move {
            let remotes = git_io::remotes(repo.root.clone()).await;
            let refs = git_io::refs(repo.root).await.ok();
            (remotes, refs)
        });
        cx.spawn(async move |this, cx| {
            let (remotes, refs) = task.await;
            _ = this.update(cx, |view, cx| {
                view.push_opened(tags, branch, remotes, refs, cx)
            });
        })
        .detach();
        cx.notify();
    }

    /// The remotes and refs as Git gave them: the dialog opens on the rows of
    /// the branches, planning the push — or on the remotes dialog for a
    /// repository without a remote. A repository the tab no longer shows
    /// opens nothing.
    fn push_opened(
        &mut self,
        tags: Vec<String>,
        branch: Option<String>,
        remotes: Result<Vec<Remote>, RemoteError>,
        refs: Option<Refs>,
        cx: &mut Context<Self>,
    ) {
        if self.sync_repo.is_none()
            || self.sync_repo.as_ref().map(|repo| repo.root.as_path())
                != self.repository_root(cx).as_deref()
        {
            self.sync_repo = None;
            return;
        }
        let names: Vec<String> = match &remotes {
            Ok(remotes) => remotes.iter().map(|remote| remote.name.clone()).collect(),
            Err(_) => Vec::new(),
        };
        if names.is_empty() {
            // Nowhere to push to: the remotes dialog opens on its Add form,
            // or with Git's words for a read that failed.
            self.sync_repo = None;
            self.remotes_return = self.sync_return.take();
            self.read_remotes(cx);
            return;
        }
        let Some(session) = self.session(cx) else {
            self.sync_repo = None;
            return;
        };
        let wanted = branch
            .as_deref()
            .and_then(|name| session.branch_state(name))
            .or_else(|| session.current_branch_state())
            .and_then(|state| remote_of(state.upstream.as_deref()));
        let remote = wanted
            .filter(|remote| names.contains(remote))
            .or_else(|| names.iter().find(|name| name.as_str() == "origin").cloned())
            .unwrap_or_else(|| names[0].clone());
        let mut candidates = refs
            .as_ref()
            .map(|refs| candidates(refs, branch.as_deref()))
            .unwrap_or_default();
        if tags.is_empty() && branch.is_none() {
            // From the toolbar: the current branch alone is picked, the others
            // are listed to be ticked.
            let current = session.current_branch();
            for candidate in &mut candidates {
                candidate.selected &= Some(candidate.name.as_str()) == current;
            }
        }
        let mut draft = PushDraft::new(remote, candidates, tags);
        draft.error = remotes.err().map(|error| error.to_string());
        self.push = Some(draft);
        self.plan_push(cx);
        self.sync_focus_pending = true;
        cx.notify();
    }

    /// Asks Git what the push would do with the rows picked now — fetching the
    /// remote first when the last answer said it was stale, so the rows speak
    /// of the remote as it is. A late answer to a dialog that re-asked or
    /// closed is dropped.
    fn plan_push(&mut self, cx: &mut Context<Self>) {
        let Some((draft, repo)) = self.push.as_mut().zip(self.sync_repo.clone()) else {
            return;
        };
        let targets = draft.targets();
        let options = draft.options();
        let remote = draft.remote.clone();
        let fetch = draft.again;
        let generation = draft.replan();
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(old) = self.plan_cancel.replace(cancel.clone()) {
            old.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let task = cx.background_spawn(async move {
            let fetched = if fetch {
                // The fetch's progress goes nowhere: the dialog says a fetch
                // runs, and the push plan is what it waits for.
                let (sender, _receiver) = std::sync::mpsc::channel();
                git_io::fetch(
                    repo.root.clone(),
                    Some(remote.clone()),
                    false,
                    cancel.clone(),
                    sender,
                )
                .await
                .is_ok()
            } else {
                false
            };
            let refs = if fetched {
                git_io::refs(repo.root.clone()).await.ok()
            } else {
                None
            };
            let plan = git_io::push_plan(repo.root, remote, targets, options, cancel).await;
            (fetched, refs, plan)
        });
        cx.spawn(async move |this, cx| {
            let (fetched, refs, result) = task.await;
            _ = this.update(cx, |view, cx| {
                view.push_planned(generation, fetched, refs, result, cx)
            });
        })
        .detach();
        cx.notify();
    }

    /// Git's answer to the plan: the rows say what it would do, and the button
    /// frees. After a fetch the rows are read again, keeping what was picked,
    /// and the tabs of the repository reload for the sidebar.
    fn push_planned(
        &mut self,
        generation: u64,
        fetched: bool,
        refs: Option<Refs>,
        result: Result<PushReport, PushError>,
        cx: &mut Context<Self>,
    ) {
        if self.push.as_ref().map(|draft| draft.generation()) != Some(generation) {
            return;
        }
        self.plan_cancel = None;
        let Some(draft) = self.push.as_mut() else {
            return;
        };
        if let (true, Some(refs)) = (fetched, &refs) {
            let listed: Vec<String> = draft
                .candidates
                .iter()
                .map(|candidate| candidate.name.clone())
                .collect();
            let picked: HashSet<String> = draft
                .candidates
                .iter()
                .filter(|candidate| candidate.selected)
                .map(|candidate| candidate.name.clone())
                .collect();
            draft.candidates = candidates(refs, None)
                .into_iter()
                .filter(|candidate| listed.contains(&candidate.name))
                .map(|mut candidate| {
                    candidate.selected = picked.contains(&candidate.name);
                    candidate
                })
                .collect();
        }
        draft.apply_plan(
            generation,
            match result {
                Ok(report) => Ok(report),
                Err(error) => Err(plan_error(&error)),
            },
        );
        if fetched && let Some(repo) = self.sync_repo.clone() {
            self.with_app(cx, |app, cx| app.reload_tabs(&repo.repo_key, cx));
        }
        cx.notify();
    }

    /// Ticks or unticks row `index`.
    pub(crate) fn toggle_push_row(&mut self, index: usize, cx: &mut Context<Self>) {
        self.change_push(|draft| draft.toggle_row(index), cx);
    }

    /// Switches the atomic push: every row goes or none does.
    pub(crate) fn toggle_push_atomic(&mut self, cx: &mut Context<Self>) {
        self.change_push(|draft| draft.toggle_atomic(), cx);
    }

    /// Switches the tags reachable from the branches pushed along with them.
    pub(crate) fn toggle_push_tags(&mut self, cx: &mut Context<Self>) {
        self.change_push(|draft| draft.toggle_follow_tags(), cx);
    }

    /// Switches the protection that lets a row rewrite the remote, with the
    /// lease naming the commit the remote has to be at.
    pub(crate) fn toggle_push_protected(&mut self, cx: &mut Context<Self>) {
        self.change_push(|draft| draft.toggle_protected(), cx);
    }

    /// Applies `change` to the push dialog and asks Git again what the push
    /// would do, as every change may alter it.
    fn change_push(&mut self, change: impl FnOnce(&mut PushDraft) -> bool, cx: &mut Context<Self>) {
        if self.push.as_mut().is_some_and(change) {
            self.plan_push(cx);
        }
        cx.notify();
    }

    /// Fetches the remote and asks again, after Git said the remote changed
    /// since the plan was made or refused a row.
    pub(crate) fn refetch_push(&mut self, cx: &mut Context<Self>) {
        self.change_push(|draft| draft.refetch(), cx);
    }

    /// Starts the push as an activity; the dialog shows the list's words for
    /// it and Git's answer once it lands.
    pub(crate) fn start_push(&mut self, cx: &mut Context<Self>) {
        let request = self
            .push
            .as_mut()
            .zip(self.sync_repo.clone())
            .filter(|(draft, _)| draft.can_push())
            .map(|(draft, repo)| SyncRequest {
                job: SyncJob::Push {
                    root: repo.root,
                    remote: draft.remote.clone(),
                    targets: draft.targets(),
                    options: draft.options(),
                },
                repo_key: repo.repo_key,
                label: repo.label,
                remote: draft.remote.clone(),
                after_commit: false,
            });
        let Some(request) = request else {
            return;
        };
        let id = self.with_app(cx, |app, cx| app.start_sync(request, cx));
        if let Some(draft) = self.push.as_mut() {
            draft.begin(id);
        }
        cx.notify();
    }

    /// Asks the push the dialog waits for to stop.
    pub(crate) fn cancel_push(&mut self, cx: &mut Context<Self>) {
        if let Some(SyncPhase::Running(id)) = self.push.as_ref().map(|draft| draft.phase) {
            self.cancel_activity(id, cx);
        }
    }

    /// Closes the dialog — a plan still being asked for is killed, a push
    /// that started goes on in the activity list — and puts the focus back
    /// where it was when it opened.
    pub(crate) fn close_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.push.take() else {
            return;
        };
        if let SyncPhase::Running(id) = draft.phase {
            self.with_app(cx, |app, _| app.forget_landed(id));
        }
        self.stop_plan();
        self.sync_repo = None;
        self.sync_refocus(window, cx, true);
        cx.notify();
    }

    /// Opens the pull dialog of the active tab: the current branch, what it
    /// tracks, the strategy picked last time and the local changes a pull has
    /// to carry. A detached `HEAD` or a branch without an upstream is said in
    /// the banner instead.
    pub(crate) fn open_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.push.is_some() || self.pull.is_some() || self.sync_repo.is_some() {
            return;
        }
        let Some(repo) = self.sync_repo(cx) else {
            return;
        };
        let Some(session) = self.session(cx) else {
            return;
        };
        let Some(state) = session.current_branch_state() else {
            let window_id = self.window;
            let message = match session.current_branch() {
                Some(branch) => format!("{branch} has no upstream to pull from."),
                None => "HEAD is detached; check out a branch to pull into.".to_string(),
            };
            self.with_app(cx, |app, cx| app.notify(window_id, &message, cx));
            return;
        };
        let Some(upstream) = state
            .upstream
            .as_deref()
            .and_then(|upstream| upstream.strip_prefix("refs/remotes/").map(str::to_string))
        else {
            let window_id = self.window;
            let message = format!("{} has no upstream to pull from.", state.name);
            self.with_app(cx, |app, cx| app.notify(window_id, &message, cx));
            return;
        };
        let strategy = self.app.read(cx).settings().pull_strategy;
        self.pull = Some(PullDraft::new(
            state.name.clone(),
            upstream,
            strategy,
            session.tracked_change_count(),
        ));
        self.sync_repo = Some(repo);
        self.sync_return = Some(
            window
                .focused(cx)
                .unwrap_or_else(|| self.list_focus.clone()),
        );
        self.sync_focus.focus(window, cx);
        cx.notify();
    }

    /// Picks how the pull integrates the upstream; the choice is kept for the
    /// next pull.
    pub(crate) fn set_pull_strategy(&mut self, strategy: PullStrategy, cx: &mut Context<Self>) {
        if let Some(draft) = self.pull.as_mut() {
            draft.set_strategy(strategy);
        }
        self.with_app(cx, |app, cx| app.set_pull_strategy(strategy, cx));
        cx.notify();
    }

    /// Switches the autostash of the pull dialog.
    pub(crate) fn toggle_pull_autostash(&mut self, cx: &mut Context<Self>) {
        if let Some(draft) = self.pull.as_mut() {
            draft.toggle_autostash();
        }
        cx.notify();
    }

    /// Starts the pull as an activity; a conflict it stops on shows in the
    /// list and reloads the tab for the assistant's strip.
    pub(crate) fn start_pull(&mut self, cx: &mut Context<Self>) {
        let remote = remote_of(
            self.session(cx)
                .and_then(|session| session.current_branch_state())
                .and_then(|state| state.upstream.as_deref()),
        )
        .unwrap_or_default();
        let request = self
            .pull
            .as_mut()
            .zip(self.sync_repo.clone())
            .filter(|(draft, _)| draft.can_pull())
            .map(|(draft, repo)| SyncRequest {
                job: SyncJob::Pull {
                    root: repo.root,
                    options: draft.options(),
                },
                repo_key: repo.repo_key,
                label: repo.label,
                remote,
                after_commit: false,
            });
        let Some(request) = request else {
            return;
        };
        let id = self.with_app(cx, |app, cx| app.start_sync(request, cx));
        if let Some(draft) = self.pull.as_mut() {
            draft.begin(id);
        }
        cx.notify();
    }

    /// Asks the pull the dialog waits for to stop.
    pub(crate) fn cancel_pull(&mut self, cx: &mut Context<Self>) {
        if let Some(SyncPhase::Running(id)) = self.pull.as_ref().map(|draft| draft.phase) {
            self.cancel_activity(id, cx);
        }
    }

    /// Closes the dialog — a pull that started goes on in the activity list —
    /// and puts the focus back where it was when it opened.
    pub(crate) fn close_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.pull.take() else {
            return;
        };
        if let SyncPhase::Running(id) = draft.phase {
            self.with_app(cx, |app, _| app.forget_landed(id));
        }
        if self.push.is_none() {
            self.stop_plan();
            self.sync_repo = None;
        }
        self.sync_refocus(window, cx, true);
        cx.notify();
    }

    /// Hands the dialogs the answers that landed in the activity list since
    /// the last change; each answer is read once.
    fn sync_landed(&mut self, app: &Entity<AppState>, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.push
            && let SyncPhase::Running(id) = draft.phase
            && let Some(SyncLanded::Push(result)) = app.read(cx).sync_landed.get(&id)
        {
            let result = result.clone();
            app.update(cx, |app, _| app.forget_landed(id));
            draft.finish(result);
        }
        if let Some(draft) = &mut self.pull
            && let SyncPhase::Running(id) = draft.phase
            && let Some(SyncLanded::Pull(result)) = app.read(cx).sync_landed.get(&id)
        {
            let result = result.clone();
            app.update(cx, |app, _| app.forget_landed(id));
            draft.finish(result);
        }
    }

    /// Kills the plan in flight, if one runs.
    fn stop_plan(&mut self) {
        if let Some(flag) = self.plan_cancel.take() {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// The focus back where it was before a sync dialog opened.
    fn sync_refocus(&mut self, window: &mut Window, cx: &mut Context<Self>, closing: bool) {
        let back = if closing {
            self.sync_return.take()
        } else {
            self.sync_return.clone()
        }
        .unwrap_or_else(|| self.list_focus.clone());
        back.focus(window, cx);
    }

    /// Flips the switch that pushes the branch to its upstream after a commit
    /// of the active tab.
    pub(crate) fn toggle_push_after(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.toggle_push_after(id, cx));
    }

    /// Commits the active tab and pushes the branch afterwards.
    pub(crate) fn commit_and_push(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.commit_and_push(id, cx));
    }

    /// Folders dropped on the window: the first is opened as if it was picked,
    /// the rest are ignored. A patch file dropped on it — by its extension — is
    /// offered for import into the active tab instead.
    pub(crate) fn dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let window = self.window;
        if let Some(path) = paths
            .paths()
            .iter()
            .find(|path| patches::is_patch_path(path))
        {
            self.with_app(cx, |app, cx| app.offer_patch_file(window, path.clone(), cx));
            return;
        }
        if let Some(path) = paths.0.first() {
            self.with_app(cx, |app, cx| app.open_path(window, path.clone(), false, cx));
        }
    }

    pub(crate) fn new_window(&mut self, cx: &mut Context<Self>) {
        crate::open_window(&self.app, None, cx);
    }

    pub(crate) fn activate_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.activate_tab(window, tab, cx));
    }

    pub(crate) fn close_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        self.with_app(cx, |app, cx| app.close_tab(tab, cx));
    }

    pub(crate) fn close_active_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.app.read(cx).active_tab(self.window) {
            self.close_tab(tab, cx);
        }
    }

    pub(crate) fn reopen_tab(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.reopen_closed(window, cx));
    }

    pub(crate) fn cycle_tab(&mut self, delta: isize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.cycle_tab(window, delta, cx));
    }

    pub(crate) fn show_pane(&mut self, pane: Pane, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.show_pane(window, pane, cx));
    }

    /// `position` is a row of the history list as drawn, folded rows not counted.
    pub(crate) fn select_index(&mut self, position: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.select_index(window, position, cx));
    }

    /// Folds or unfolds the merge drawn at `position`, whatever is selected.
    pub(crate) fn toggle_fold_at(&mut self, position: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_fold_at(window, position, cx));
    }

    /// Folds or unfolds the selected merge.
    pub(crate) fn toggle_fold(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_fold(window, cx));
    }

    /// ⌘⇧← folds every merge on the graph, or every directory of the file
    /// column while it has the focus.
    pub(crate) fn fold_all(&mut self, window: &Window, cx: &mut Context<Self>) {
        let id = self.window;
        if self.files_focus.is_focused(window) {
            self.with_app(cx, |app, cx| app.fold_file_column(id, false, cx));
            self.reveal_file_row(cx);
        } else {
            self.with_app(cx, |app, cx| app.fold_all(id, cx));
        }
    }

    pub(crate) fn unfold_all(&mut self, window: &Window, cx: &mut Context<Self>) {
        let id = self.window;
        if self.files_focus.is_focused(window) {
            self.with_app(cx, |app, cx| app.fold_file_column(id, true, cx));
            self.reveal_file_row(cx);
        } else {
            self.with_app(cx, |app, cx| app.unfold_all(id, cx));
        }
    }

    /// Limits the history to `scope` starting points (`None` is every ref).
    pub(crate) fn set_scope(&mut self, scope: Option<Vec<String>>, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_scope(window, scope, cx));
    }

    pub(crate) fn toggle_first_parent(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_first_parent(window, cx));
    }

    pub(crate) fn toggle_ref_group(&mut self, path: String, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| {
            if let Some(session) = app.window_session_mut(window) {
                session.ref_tree_mut().toggle_group(&path);
                cx.notify();
            }
        });
    }

    pub(crate) fn toggle_pin(&mut self, full_ref: String, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| {
            if let Some(session) = app.window_session_mut(window) {
                session.ref_tree_mut().toggle_pin(&full_ref);
                cx.notify();
            }
        });
    }

    pub(crate) fn expand_ref_groups(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| {
            if let Some(session) = app.window_session_mut(window) {
                session.ref_tree_mut().expand_all();
                cx.notify();
            }
        });
    }

    pub(crate) fn collapse_ref_groups(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| {
            if let Some(session) = app.window_session_mut(window) {
                session.ref_tree_mut().collapse_all();
                cx.notify();
            }
        });
    }

    /// Switches the sidebar between alphabetical and most-recent order.
    pub(crate) fn toggle_ref_sort(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| {
            if let Some(session) = app.window_session_mut(window) {
                let sort = match session.ref_tree().sort() {
                    Sort::Name => Sort::Recent,
                    Sort::Recent => Sort::Name,
                };
                session.ref_tree_mut().set_sort(sort);
                cx.notify();
            }
        });
    }

    /// Reveals a branch tip inside the loaded snapshot. This only moves the
    /// selection: the desktop client never checks out a branch. The history
    /// pane is shown, so the list takes the focus on the next frame — the
    /// focus may sit in a search field that is no longer drawn.
    pub(crate) fn locate_commit(
        &mut self,
        tip: &pitui_core::CommitHash,
        branch: &str,
        cx: &mut Context<Self>,
    ) {
        let window = self.window;
        let tip = tip.clone();
        let branch = branch.to_string();
        self.with_app(cx, |app, cx| app.locate_commit(window, &tip, &branch, cx));
        self.list_focus_pending = true;
    }

    pub(crate) fn copy_oid(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.copy_oid(window, cx));
    }

    pub(crate) fn copy_subject(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.copy_subject(window, cx));
    }

    pub(crate) fn copy_message(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.copy_message(window, cx));
    }

    pub(crate) fn copy_author(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.copy_author(window, cx));
    }

    /// Folds or opens the details pane.
    pub(crate) fn toggle_details(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_details(window, cx));
    }

    /// Space shows the details while it is held.
    pub(crate) fn set_previewing(&mut self, previewing: bool, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_previewing(window, previewing, cx));
    }

    /// Steps Auto → Vertical → Horizontal.
    pub(crate) fn cycle_layout(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.cycle_layout(window, cx));
    }

    /// `ratio` is the share of the column the commit list keeps.
    pub(crate) fn set_details_ratio(&mut self, ratio: f64, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_details_ratio(window, ratio, cx));
    }

    pub(crate) fn reset_details_ratio(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.reset_details_ratio(window, cx));
    }

    /// ⌘/Ctrl-click on the row at `position` makes it a comparison end.
    pub(crate) fn toggle_end_at(&mut self, position: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_end_at(window, position, cx));
    }

    pub(crate) fn swap_ends(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.swap_ends(window, cx));
    }

    pub(crate) fn clear_compare(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.clear_compare(window, cx));
    }

    /// Shows the file list of a merge as diffed against parent `parent`.
    pub(crate) fn set_details_parent(&mut self, parent: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_details_parent(window, parent, cx));
    }

    /// Jumps to parent `parent` of the selected commit.
    pub(crate) fn go_to_parent(&mut self, parent: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.go_to_parent(window, parent, cx));
    }

    /// Selects the commit a link named, remembering the way back.
    pub(crate) fn jump_to(&mut self, oid: &CommitHash, cx: &mut Context<Self>) {
        let window = self.window;
        let oid = oid.clone();
        self.with_app(cx, move |app, cx| app.jump_to(window, &oid, cx));
    }

    pub(crate) fn go_back(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.go_back(window, cx));
    }

    pub(crate) fn go_forward(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.go_forward(window, cx));
    }

    /// Clears whatever sits on top: the palette, else the ref menu, else —
    /// through the app — the ref dialog, the confirm, a menu, the comparison, a
    /// held preview, the notice. The palette goes first because it covers the
    /// workspace; its own field reads Escape itself while it has the focus.
    pub(crate) fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        if self.ref_menu.take().is_some() {
            cx.notify();
            return;
        }
        // The remotes dialog, the sync dialogs and the activity list are this
        // view's own; a test the remotes dialog runs is killed with it, a job
        // the list shows or a dialog started is not.
        if self.remotes.is_some() {
            self.close_remotes(window, cx);
            return;
        }
        if self.push.is_some() {
            self.close_push(window, cx);
            return;
        }
        if self.pull.is_some() {
            self.close_pull(window, cx);
            return;
        }
        if self.activity_open {
            self.activity_open = false;
            self.activity_expanded = None;
            cx.notify();
            return;
        }
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.escape(window_id, cx));
        // The merge editor closed under the focus; the file column takes it.
        if self.merge_focus.is_focused(window)
            && self
                .session(cx)
                .is_none_or(|session| !session.merge_editor_open())
        {
            self.files_focus.focus(window, cx);
        }
    }

    // Quick launch -------------------------------------------------------------

    /// Opens the palette over the workspace with the actions and the
    /// repositories of the book, and remembers where the focus was. Opening
    /// it again refreshes the items and keeps the query.
    pub(crate) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_none() {
            self.palette_return = Some(
                window
                    .focused(cx)
                    .unwrap_or_else(|| self.list_focus.clone()),
            );
        }
        let items = self.launch_items(cx);
        match self.palette.as_mut() {
            Some(palette) => palette.launch_mut().set_items(items),
            None => self.palette = Some(Palette::open(items)),
        }
        self.palette_focus.focus(window, cx);
        cx.notify();
    }

    /// Closes the palette and puts the focus back where it was when it
    /// opened, or in the commit list when that place is gone.
    pub(crate) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_none() {
            return;
        }
        let back = self
            .palette_return
            .take()
            .unwrap_or_else(|| self.list_focus.clone());
        back.focus(window, cx);
        cx.notify();
    }

    /// The root items of the palette: every action, then the repositories.
    fn launch_items(&self, cx: &App) -> Vec<LaunchItem> {
        let app = self.app.read(cx);
        let mut items = palette::action_items(app, self.window);
        items.extend(palette::repository_items(app, cx));
        items
    }

    /// A key of the palette's field. The field consumes every key it knows;
    /// what it did with the arrows, Enter and Esc is acted on here.
    pub(crate) fn palette_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.field_key(keystroke, cx) else {
            return;
        };
        let Some(outcome) = self
            .palette
            .as_mut()
            .map(|palette| palette.launch_mut().key(key))
        else {
            return;
        };
        cx.notify();
        match outcome {
            LaunchOutcome::Chosen(item) => self.dispatch_launch(item, window, cx),
            LaunchOutcome::Closed => self.close_palette(window, cx),
            LaunchOutcome::Back | LaunchOutcome::Changed | LaunchOutcome::Ignored => {}
        }
        cx.stop_propagation();
    }

    /// The item at `position` of the ranking, as a click on its row chooses
    /// it.
    pub(crate) fn choose_launch(
        &mut self,
        position: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let item = self.palette.as_ref().and_then(|palette| {
            palette
                .launch()
                .ranked()
                .get(position)
                .and_then(|index| palette.launch().items().get(*index))
                .cloned()
        });
        if let Some(item) = item {
            self.dispatch_launch(item, window, cx);
        }
    }

    /// Runs what the chosen item stands for. Everything but the branch
    /// picker closes the palette first, so the focus is back in the
    /// workspace before the action moves it on.
    fn dispatch_launch(&mut self, item: LaunchItem, window: &mut Window, cx: &mut Context<Self>) {
        match item.id {
            LaunchId::Action("QuickBranch") => self.open_branch_picker(window, cx),
            LaunchId::Action(name) => {
                self.close_palette(window, cx);
                self.run_action(name, window, cx);
            }
            LaunchId::Repository(path) => {
                self.close_palette(window, cx);
                let window_id = self.window;
                self.with_app(cx, |app, cx| app.open_path(window_id, path, false, cx));
            }
            LaunchId::Branch(full_ref) => {
                self.close_palette(window, cx);
                // The picker checks a branch out; a click on the sidebar's row
                // is what locates it in the history.
                if let Some(target) = switch_target(&full_ref) {
                    self.switch_to(target, cx);
                }
            }
        }
    }

    /// The action a palette item named; the names are those of `keys.rs`,
    /// and the palette's table lists no other.
    fn run_action(&mut self, name: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        match name {
            "OpenRepository" => self.open_repository(false, cx),
            "NewTab" => self.open_repository(true, cx),
            "NewWindow" => self.new_window(cx),
            "CloseTab" => self.close_active_tab(cx),
            "ReopenTab" => self.reopen_tab(cx),
            "Refresh" => self.refresh(cx),
            "AllCommits" => self.open_pane(Pane::History, window, cx),
            "LocalChanges" => self.open_pane(Pane::Changes, window, cx),
            "ShowConflicts" => self.show_conflicts(window, cx),
            "ShowSearch" => self.open_pane(Pane::Search, window, cx),
            "ShowStats" => self.open_stats(window, cx),
            "ToggleDetails" => self.toggle_details(cx),
            "Find" => self.open_find(window, cx),
            "OpenManager" => self.open_manager(cx),
            "OpenReviewWindow" => self.open_review(cx),
            "CycleLayout" => self.cycle_layout(cx),
            "PreviousTab" => self.cycle_tab(-1, cx),
            "NextTab" => self.cycle_tab(1, cx),
            "GoBack" => match self.session(cx).map(|session| session.pane) {
                Some(Pane::Blame) => self.blame_back(cx),
                Some(Pane::FileHistory) => self.close_page(window, cx),
                _ => self.go_back(cx),
            },
            "GoForward" => match self.session(cx).map(|session| session.pane) {
                Some(Pane::Blame) => self.blame_forward(cx),
                _ => self.go_forward(cx),
            },
            "BlameOlder" => self.blame_older(cx),
            "BlameJumpNext" => self.jump_blame_block(1, cx),
            "BlameJumpPrev" => self.jump_blame_block(-1, cx),
            "CopyOid" => self.copy_oid(cx),
            "CopySubject" => self.copy_subject(cx),
            "CopyMessage" => self.copy_message(cx),
            "CopyAuthor" => self.copy_author(cx),
            "ExportPatch" => self.toggle_patch_menu(cx),
            "ApplyPatch" => self.apply_patch_file(cx),
            "PastePatch" => self.paste_patch(cx),
            "NewBranch" => self.open_new_branch_dialog(window, cx),
            "NewTag" => self.open_new_tag_dialog(window, cx),
            "Merge" => self.open_merge_dialog(None, window, cx),
            "Rebase" => self.open_rebase_dialog(None, window, cx),
            "CherryPick" => self.pick_selected(PickKind::CherryPick, window, cx),
            "Revert" => self.pick_selected(PickKind::Revert, window, cx),
            "Reset" => self.reset_to_selected(window, cx),
            "InteractiveRebase" => self.interactive_rebase_from_selected(window, cx),
            "BisectStart" => self.start_bisect_at_selected(cx),
            "BisectGood" => self.mark_selected(Mark::Good, cx),
            "BisectBad" => self.mark_selected(Mark::Bad, cx),
            "BisectSkip" => self.mark_selected(Mark::Skip, cx),
            "ToggleReflog" => self.toggle_reflog(cx),
            "Fetch" => self.fetch(false, cx),
            "FetchAll" => self.fetch(true, cx),
            "Pull" => self.open_pull(window, cx),
            "Push" => self.open_push(Vec::new(), None, window, cx),
            "Clone" => self.open_clone(cx),
            "ShowRemotes" => self.open_remotes(window, cx),
            "ShowActivity" => self.toggle_activity(cx),
            "Quit" => cx.quit(),
            _ => {}
        }
    }

    /// Shows `pane` and puts the focus in its list, where the arrows work.
    fn open_pane(&mut self, pane: Pane, window: &mut Window, cx: &mut Context<Self>) {
        self.show_pane(pane, cx);
        let list = if matches!(pane, Pane::Search | Pane::FileHistory | Pane::Blame) {
            self.results_focus()
        } else {
            self.list_focus()
        };
        list.focus(window, cx);
    }

    /// ⌘/Ctrl+B: the palette on its branch step, listing the branches of the
    /// open repository with the current one first. A repository without any
    /// says so in the banner instead of opening an empty list.
    pub(crate) fn open_branch_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self
            .session(cx)
            .map(palette::branch_items)
            .unwrap_or_default();
        if items.is_empty() {
            let window_id = self.window;
            self.with_app(cx, |app, cx| {
                app.notify(window_id, "This repository has no branches yet.", cx)
            });
            return;
        }
        if self.palette.is_none() {
            self.open_palette(window, cx);
        }
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        palette
            .launch_mut()
            .show_parameter("QuickBranch", "Branch".to_owned(), items);
        self.palette_focus.focus(window, cx);
        cx.notify();
    }

    // Refs: the menu, the dialog and their fields -----------------------------

    /// The menu of the ref `full_ref` at the pointer, over everything; a ref
    /// the session does not know opens nothing.
    pub(crate) fn open_ref_menu(
        &mut self,
        full_ref: &str,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self
            .session(cx)
            .and_then(|session| menu_target(session, full_ref))
        else {
            return;
        };
        self.ref_menu = Some(RefMenu { target, at });
        cx.notify();
    }

    /// The menu of the stash entry `oid` at the pointer; an entry the session
    /// does not know — one deleted elsewhere — opens nothing.
    pub(crate) fn open_stash_menu(
        &mut self,
        oid: &CommitHash,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.session(cx).and_then(|session| {
            let label = session.stash(oid)?.selector.clone();
            Some(MenuTarget {
                full_ref: label.clone(),
                kind: MenuKind::Stash {
                    oid: oid.clone(),
                    label,
                },
            })
        }) else {
            return;
        };
        self.ref_menu = Some(RefMenu { target, at });
        cx.notify();
    }

    /// The Stash menu of the toolbar at the pointer, over everything: what
    /// there is to stash, whether the entries show, and the whole list.
    pub(crate) fn open_stashes_menu(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else {
            return;
        };
        let target = MenuTarget {
            full_ref: "Stashes".to_string(),
            kind: MenuKind::Stashes {
                has_changes: session.working_tree_count() > 0,
                marked: session.stash_paths().is_some(),
                show: session.show_stashes(),
                count: session.stashes().len(),
            },
        };
        self.ref_menu = Some(RefMenu { target, at });
        cx.notify();
    }

    /// The menu of the list row `position` at the pointer, over everything: a
    /// commit of the history, or of the reflog while it is listed. The pick
    /// rows take the range selected when the row lies in it.
    pub(crate) fn open_commit_menu(
        &mut self,
        position: usize,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self
            .session(cx)
            .and_then(|session| session.commit_at(position))
            .map(|choice| MenuTarget {
                full_ref: format!("{} {}", choice.short, choice.subject),
                kind: MenuKind::Commit {
                    oid: choice.oid,
                    short: choice.short,
                    subject: choice.subject,
                    is_head: choice.is_head,
                    commits: choice.commits,
                    present: choice.present,
                },
            })
        else {
            return;
        };
        self.ref_menu = Some(RefMenu { target, at });
        cx.notify();
    }

    pub(crate) fn ref_menu(&self) -> Option<&RefMenu> {
        self.ref_menu.as_ref()
    }

    pub(crate) fn close_ref_menu(&mut self, cx: &mut Context<Self>) {
        if self.ref_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Runs the row chosen from the ref menu: the switch, the dialog, or the
    /// worktree. A greyed row has no click, so every command here is one Git
    /// takes.
    pub(crate) fn choose_ref_menu(
        &mut self,
        command: MenuId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.ref_menu.take() else {
            return;
        };
        cx.notify();
        let full_ref = menu.target.full_ref.clone();
        let start = Start::Ref(full_ref.clone());
        match (&menu.target.kind, command) {
            (MenuKind::Local { name, .. }, MenuId::Checkout) => {
                self.switch_to(SwitchTarget::Branch(name.clone()), cx)
            }
            (
                MenuKind::Local {
                    worktree: Some(path),
                    ..
                },
                MenuId::OpenWorktree,
            ) => {
                let window_id = self.window;
                let path = path.clone();
                self.with_app(cx, |app, cx| app.open_path(window_id, path, true, cx));
            }
            (MenuKind::Remote { name }, MenuId::Checkout) => {
                if let Some((remote, branch)) = name.split_once('/') {
                    self.switch_to(
                        SwitchTarget::RemoteBranch {
                            remote: remote.to_string(),
                            name: branch.to_string(),
                        },
                        cx,
                    );
                }
            }
            (MenuKind::Tag { name }, MenuId::Checkout) => {
                self.switch_to(SwitchTarget::Tag(name.clone()), cx)
            }
            (MenuKind::Local { name, .. }, MenuId::Rename) => {
                let name = name.clone();
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_rename_branch(id, &name, cx)
                });
            }
            (MenuKind::Local { name, .. }, MenuId::SetUpstream) => {
                let name = name.clone();
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_set_upstream(id, &name, cx)
                });
            }
            (MenuKind::Local { name, .. }, MenuId::UnsetUpstream) => {
                let name = name.clone();
                let job = RefJob::UnsetUpstream { branch: name };
                self.run_ref_job(job, cx);
            }
            (MenuKind::Local { name, .. }, MenuId::FastForward) => {
                let job = RefJob::FastForward {
                    branch: name.clone(),
                };
                self.run_ref_job(job, cx);
            }
            (MenuKind::Local { name, .. }, MenuId::Push) => {
                self.open_push(Vec::new(), Some(name.clone()), window, cx);
            }
            (MenuKind::Tag { name }, MenuId::Push) => {
                self.open_push(vec![name.clone()], None, window, cx);
            }
            (MenuKind::Local { name, .. }, MenuId::Delete) => {
                let names = vec![name.clone()];
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_delete_branches(id, names, Which::Local, cx)
                });
            }
            (MenuKind::Remote { name }, MenuId::Delete) => {
                let names = vec![name.clone()];
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_delete_branches(id, names, Which::RemoteTracking, cx)
                });
            }
            (MenuKind::Tag { name }, MenuId::Delete) => {
                let names = vec![name.clone()];
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_delete_tags(id, names, cx)
                });
            }
            // A commit is its own starting point: the branch or the tag is made
            // at it, the pick takes the commits the menu carries, and the reset
            // moves the branch to it.
            (MenuKind::Commit { oid, .. }, MenuId::NewBranch) => {
                let start = Start::Commit(oid.clone());
                let label = start_label(&start);
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_new_branch_at(id, start.clone(), label.clone(), cx)
                });
            }
            (MenuKind::Commit { oid, .. }, MenuId::NewTag) => {
                let start = Start::Commit(oid.clone());
                let label = start_label(&start);
                let target = oid.clone();
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_new_tag_at(id, target.clone(), label.clone(), cx)
                });
            }
            (MenuKind::Commit { commits, .. }, MenuId::CherryPick) => {
                self.open_pick_dialog(PickKind::CherryPick, commits.clone(), window, cx);
            }
            (MenuKind::Commit { commits, .. }, MenuId::Revert) => {
                self.open_pick_dialog(PickKind::Revert, commits.clone(), window, cx);
            }
            (
                MenuKind::Commit {
                    oid,
                    short,
                    subject,
                    ..
                },
                MenuId::Reset,
            ) => {
                let commit = ChosenCommit {
                    oid: oid.clone(),
                    short: short.clone(),
                    subject: subject.clone(),
                };
                self.open_reset_dialog(&commit, window, cx);
            }
            // The rebase from here replays what comes after the commit; the
            // quick rewrites open the rebase with the edit made, to be looked
            // over before anything runs.
            (MenuKind::Commit { oid, .. }, MenuId::RebaseFrom) => {
                let request = PlanRequest {
                    branch: self
                        .session(cx)
                        .and_then(|session| session.current_branch().map(str::to_string)),
                    base: Base::Commit(oid.clone()),
                };
                self.open_todo_dialog(request, TodoPreset::None, window, cx);
            }
            (MenuKind::Commit { commits, .. }, MenuId::Reword) => {
                self.open_quick_rewrite(
                    commits,
                    0,
                    |oids| TodoPreset::Reword {
                        oid: oids[0].clone(),
                    },
                    window,
                    cx,
                );
            }
            (MenuKind::Commit { commits, .. }, MenuId::Squash) => {
                let back = usize::from(commits.len() == 1);
                self.open_quick_rewrite(
                    commits,
                    back,
                    |oids| TodoPreset::Squash { oids, fixup: false },
                    window,
                    cx,
                );
            }
            (MenuKind::Commit { commits, .. }, MenuId::Fixup) => {
                let back = usize::from(commits.len() == 1);
                self.open_quick_rewrite(
                    commits,
                    back,
                    |oids| TodoPreset::Squash { oids, fixup: true },
                    window,
                    cx,
                );
            }
            (MenuKind::Commit { commits, .. }, MenuId::Drop) => {
                self.open_quick_rewrite(commits, 0, |oids| TodoPreset::Drop { oids }, window, cx);
            }
            (MenuKind::Commit { oid, .. }, MenuId::BisectStart) => {
                self.start_bisect(Some(oid.clone()), cx);
            }
            (MenuKind::Commit { oid, .. }, MenuId::BisectGood) => {
                self.mark_bisect(Mark::Good, oid.clone(), cx);
            }
            (MenuKind::Commit { oid, .. }, MenuId::BisectBad) => {
                self.mark_bisect(Mark::Bad, oid.clone(), cx);
            }
            (MenuKind::Commit { oid, .. }, MenuId::BisectSkip) => {
                self.mark_bisect(Mark::Skip, oid.clone(), cx);
            }
            (_, MenuId::NewBranch) => {
                let label = start_label(&start);
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_new_branch_at(id, start.clone(), label.clone(), cx)
                });
            }
            (_, MenuId::NewTag) => {
                let label = start_label(&start);
                let target = self.ref_tip(&full_ref, cx);
                match target {
                    Some(target) => self.open_ref_dialog(window, cx, |app, id, cx| {
                        app.open_new_tag_at(id, target.clone(), label.clone(), cx)
                    }),
                    None => {
                        let window_id = self.window;
                        self.with_app(cx, |app, cx| {
                            app.notify(window_id, "That ref points at nothing Git listed.", cx)
                        });
                    }
                }
            }
            (MenuKind::Tag { name }, MenuId::TagDetails) => {
                let name = name.clone();
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_tag_details(id, &name, cx)
                });
            }
            // The ref the menu is about is what the merge brings in or what
            // the rebase moves onto; the dialog names it and predicts the rest.
            (_, MenuId::Merge) => {
                let name = ref_name(&menu.target.kind);
                self.open_merge_dialog(Some(name), window, cx);
            }
            (_, MenuId::Rebase) => {
                let name = ref_name(&menu.target.kind);
                self.open_rebase_dialog(Some(name), window, cx);
            }
            (MenuKind::Stash { oid, .. }, MenuId::StashApply) => {
                let job = RefJob::StashApply { oid: oid.clone() };
                self.run_ref_job(job, cx);
            }
            (MenuKind::Stash { oid, .. }, MenuId::StashPop) => {
                let job = RefJob::StashPop { oid: oid.clone() };
                self.run_ref_job(job, cx);
            }
            (MenuKind::Stash { oid, .. }, MenuId::Rename) => {
                let oid = oid.clone();
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_stash_rename(id, &oid, cx)
                });
            }
            (MenuKind::Stash { oid, .. }, MenuId::StashExport) => {
                let oid = oid.clone();
                let window_id = self.window;
                self.with_app(cx, |app, cx| {
                    app.export_stash(window_id, &oid, Destination::File, cx)
                });
            }
            (MenuKind::Stash { oid, .. }, MenuId::StashCopy) => {
                let oid = oid.clone();
                let window_id = self.window;
                self.with_app(cx, |app, cx| {
                    app.export_stash(window_id, &oid, Destination::Clipboard, cx)
                });
            }
            (MenuKind::Stash { oid, .. }, MenuId::Delete) => {
                let oids = vec![oid.clone()];
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_delete_stashes(id, oids, cx)
                });
            }
            (MenuKind::Stashes { .. }, MenuId::StashSave) => {
                self.open_ref_dialog(window, cx, |app, id, cx| app.open_stash_save(id, None, cx));
            }
            (MenuKind::Stashes { .. }, MenuId::StashSaveMarked) => {
                let paths = self.session(cx).and_then(|session| session.stash_paths());
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_stash_save(id, paths.clone(), cx)
                });
            }
            (MenuKind::Stashes { .. }, MenuId::ToggleStashes) => {
                let window_id = self.window;
                self.with_app(cx, |app, cx| app.toggle_show_stashes(window_id, cx));
            }
            (MenuKind::Stashes { .. }, MenuId::StashDeleteAll) => {
                let oids = self
                    .session(cx)
                    .map(|session| {
                        session
                            .stashes()
                            .iter()
                            .map(|stash| stash.oid.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                self.open_ref_dialog(window, cx, |app, id, cx| {
                    app.open_delete_stashes(id, oids, cx)
                });
            }
            _ => {}
        }
    }

    /// The commit the ref `full_ref` points at, as the last load listed it.
    fn ref_tip(&self, full_ref: &str, cx: &App) -> Option<CommitHash> {
        let session = self.session(cx)?;
        session
            .branches()
            .iter()
            .find(|branch| branch.full_ref == full_ref)
            .map(|branch| branch.head.clone())
            .or_else(|| {
                session
                    .tags()
                    .iter()
                    .find(|tag| tag.full_ref == full_ref)
                    .map(|tag| CommitHash(tag.target.0.clone()))
            })
    }

    /// Asks to check out `target`; the app decides whether the question about
    /// local changes comes first.
    fn switch_to(&mut self, target: SwitchTarget, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.request_switch(window_id, target, cx));
    }

    /// A double click on the ref `full_ref`: the switch, the question about
    /// the local changes, or the worktree that has the branch.
    pub(crate) fn activate_ref(&mut self, full_ref: &str, cx: &mut Context<Self>) {
        let window_id = self.window;
        let full_ref = full_ref.to_string();
        self.with_app(cx, |app, cx| app.activate_ref(window_id, &full_ref, cx));
    }

    /// Queues a ref job that needs no answer and runs it.
    fn run_ref_job(&mut self, job: crate::ref_actions::RefJob, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.run_ref_job(window_id, job, cx));
    }

    /// Opens a ref dialog through the app, remembers where the focus was and
    /// puts it in the name field; a dialog that did not open puts nothing back.
    fn open_ref_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        open: impl FnOnce(&mut AppState, WindowId, &mut Context<AppState>) -> bool,
    ) {
        if self
            .session(cx)
            .is_some_and(|session| session.ref_dialog().is_some())
        {
            return;
        }
        self.ref_return = Some(
            window
                .focused(cx)
                .unwrap_or_else(|| self.list_focus.clone()),
        );
        let window_id = self.window;
        if self.with_app(cx, |app, cx| open(app, window_id, cx)) {
            // The interactive rebase has no name to type first: its step list
            // takes the focus, so the arrows act on it at once.
            if self.todo_draft(cx).is_some() {
                self.todo_focus.focus(window, cx);
            } else {
                self.ref_name_focus.focus(window, cx);
            }
        } else {
            self.ref_return = None;
        }
        cx.notify();
    }

    /// ⌘/Ctrl+⇧B: the new branch, from the commit selected in the history or
    /// from `HEAD`.
    pub(crate) fn open_new_branch_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((start, label)) = self.session(cx).map(Session::ref_start) else {
            return;
        };
        self.open_ref_dialog(window, cx, |app, id, cx| {
            app.open_new_branch_at(id, start.clone(), label.clone(), cx)
        });
    }

    /// ⌘/Ctrl+⇧G: the new tag, at the commit selected in the history or at
    /// `HEAD`; a branch without a commit has nothing to tag.
    pub(crate) fn open_new_tag_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((start, label)) = self.session(cx).map(Session::ref_start) else {
            return;
        };
        let target = match start {
            Start::Commit(oid) => Some(oid),
            _ => self
                .session(cx)
                .and_then(|session| session.head_oid().cloned()),
        };
        let Some(target) = target else {
            let window_id = self.window;
            self.with_app(cx, |app, cx| {
                app.notify(
                    window_id,
                    "Nothing to tag yet: this branch has no commit.",
                    cx,
                )
            });
            return;
        };
        self.open_ref_dialog(window, cx, |app, id, cx| {
            app.open_new_tag_at(id, target.clone(), label.clone(), cx)
        });
    }

    /// The folders of the existing branches one step below the name field.
    pub(crate) fn folder_suggestions(&self, cx: &App) -> Vec<String> {
        self.session(cx)
            .map(Session::folder_suggestions)
            .unwrap_or_default()
    }

    /// Completes the name field to the folder `folder`.
    pub(crate) fn complete_ref_folder(
        &mut self,
        folder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.complete_ref_folder(window_id, folder, cx));
        self.ref_name_focus.focus(window, cx);
    }

    /// Whether the changes travel with the switch or are stashed first.
    pub(crate) fn choose_switch_changes(
        &mut self,
        changes: Changes,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.choose_switch_changes(window_id, changes, cx)
        });
    }

    /// Flips whether the new branch tracks the remote branch it starts from.
    pub(crate) fn toggle_ref_branch_track(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.toggle_ref_branch_track(window_id, cx));
    }

    pub(crate) fn toggle_stash_option(&mut self, option: StashOption, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.toggle_stash_option(window_id, option, cx));
    }

    /// Reads what Git predicts for the merge or rebase dialog's answer as it
    /// stands.
    pub(crate) fn check_ref_dialog(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.check_ref_dialog(window_id, cx));
    }

    /// Picks the merge strategy of the merge dialog.
    pub(crate) fn set_merge_mode(&mut self, mode: MergeMode, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.set_merge_mode(window_id, mode, cx));
    }

    /// Flips a switch of the merge dialog.
    pub(crate) fn toggle_merge_option(&mut self, option: MergeOption, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.toggle_merge_option(window_id, option, cx));
    }

    /// Flips a switch of the rebase dialog.
    pub(crate) fn toggle_rebase_option(&mut self, option: RebaseOption, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.toggle_rebase_option(window_id, option, cx)
        });
    }

    /// Opens the merge dialog over the active tab, `source` filled in or
    /// empty; a dialog already open, an operation in progress or unmerged
    /// paths keep it from opening.
    pub(crate) fn open_merge_dialog(
        &mut self,
        source: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ref_dialog(window, cx, |app, id, cx| {
            app.open_merge_dialog(id, source.clone(), cx)
        });
    }

    /// Opens the rebase dialog over the active tab, `onto` filled in or empty.
    pub(crate) fn open_rebase_dialog(
        &mut self,
        onto: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ref_dialog(window, cx, |app, id, cx| {
            app.open_rebase_dialog(id, onto.clone(), cx)
        });
    }

    /// Opens the cherry-pick or the revert dialog over the active tab with
    /// `commits` as the sequence, oldest first; a dialog already open, an
    /// operation in progress or unmerged paths keep it from opening.
    pub(crate) fn open_pick_dialog(
        &mut self,
        kind: PickKind,
        commits: Vec<ChosenCommit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ref_dialog(window, cx, |app, id, cx| {
            app.open_pick_dialog(id, kind, commits.clone(), cx)
        });
    }

    /// Opens the reset dialog over the active tab with `commit` as the target.
    pub(crate) fn open_reset_dialog(
        &mut self,
        commit: &ChosenCommit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ref_dialog(window, cx, |app, id, cx| {
            app.open_reset_dialog(id, commit, cx)
        });
    }

    /// Opens the interactive rebase of `request` over the active tab, with
    /// `preset` to apply once the plan is here; a dialog already open, an
    /// operation in progress or unmerged paths keep it from opening.
    pub(crate) fn open_todo_dialog(
        &mut self,
        request: PlanRequest,
        preset: TodoPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ref_dialog(window, cx, |app, id, cx| {
            app.open_todo_dialog(id, request.clone(), preset.clone(), cx)
        });
    }

    /// Opens the interactive rebase with the quick rewrite `preset` over
    /// `commits`, from the base that keeps every one of them in range — and
    /// `back` generations of commits before, which a squash of one commit
    /// needs, since it folds into the commit before it.
    fn open_quick_rewrite(
        &mut self,
        commits: &[ChosenCommit],
        back: usize,
        preset: impl FnOnce(Vec<CommitHash>) -> TodoPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.session(cx).and_then(|session| {
            session
                .todo_base_below(commits, back)
                .map(|base| PlanRequest {
                    branch: session.current_branch().map(str::to_string),
                    base,
                })
        }) else {
            return;
        };
        let oids = commits.iter().map(|commit| commit.oid.clone()).collect();
        self.open_todo_dialog(request, preset(oids), window, cx);
    }

    /// Selects the step `index` of the todo, or grows the range to it with
    /// `extend`.
    pub(crate) fn todo_select(
        &mut self,
        index: Option<usize>,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.todo_select(window_id, index, extend, cx));
    }

    /// Moves the selection of the todo up or down a step.
    pub(crate) fn todo_move_selection(&mut self, delta: i32, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.todo_move_selection(window_id, delta, cx));
    }

    /// Moves the selected steps of the todo up or down a place.
    pub(crate) fn todo_move_selection_by(&mut self, delta: i32, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.todo_move_selection_by(window_id, delta, cx)
        });
    }

    /// Drags the step at `from` of the todo to `to`.
    pub(crate) fn todo_move_step(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.todo_move_step(window_id, from, to, cx));
    }

    /// Gives the selected steps of the todo `verb`.
    pub(crate) fn todo_set_verb(&mut self, verb: TodoVerb, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.todo_set_verb(window_id, verb, cx));
    }

    /// Opens the subject editor of the step `index` of the todo.
    pub(crate) fn todo_begin_message(&mut self, index: usize, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.todo_begin_message(window_id, index, cx));
    }

    /// Closes the subject editor of the todo, taking the subject as it stands.
    pub(crate) fn todo_save_message(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.todo_save_message(window_id, cx));
    }

    /// Flips a switch of the todo.
    pub(crate) fn todo_toggle(&mut self, option: TodoOption, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.todo_toggle(window_id, option, cx));
    }

    /// Shows the review page of the todo instead of the list, or the list.
    pub(crate) fn todo_set_review(&mut self, review: bool, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.todo_set_review(window_id, review, cx));
    }

    /// The focus of the todo's step list, for the list to track.
    pub(crate) fn todo_focus(&self) -> FocusHandle {
        self.todo_focus.clone()
    }

    /// The step dragged in the todo's list and where it would land, while a
    /// drag is under way.
    pub(crate) fn todo_drag(&self) -> Option<(usize, usize)> {
        self.todo_drag.get()
    }

    /// Follows the pointer over the rows while a step is dragged: where it
    /// would land, or nowhere once it left the rows.
    pub(crate) fn set_todo_drag(&mut self, drag: Option<(usize, usize)>, cx: &mut Context<Self>) {
        if self.todo_drag.replace(drag) != drag {
            cx.notify();
        }
    }

    /// Ends a drag on release: the step lands where the pointer left it, and
    /// nowhere when the release came outside the rows.
    pub(crate) fn todo_drop(&mut self, cx: &mut Context<Self>) {
        let Some((from, to)) = self.todo_drag.take() else {
            return;
        };
        self.todo_move_step(from, to, cx);
        cx.notify();
    }

    /// The draft of the interactive rebase dialog, while it is the one open.
    fn todo_draft<'a>(&self, cx: &'a App) -> Option<&'a TodoDraft> {
        match self.session(cx)?.ref_dialog()? {
            RefDialog::RebaseTodo(draft) => Some(draft),
            _ => None,
        }
    }

    /// A key of the todo's list that no binding claims: Enter opens the
    /// subject editor of the reword or squash step selected. The arrows are
    /// bindings, so they reach the list as actions instead.
    pub(crate) fn todo_list_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.field_key(keystroke, cx) != Some(Key::Enter) {
            return;
        }
        let Some(index) = self.todo_draft(cx).and_then(|draft| draft.selected) else {
            return;
        };
        if self.todo_edit_subject(index, window, cx) {
            cx.stop_propagation();
        }
    }

    /// Opens the subject editor of step `index` and puts the focus in its
    /// field; `false` when the step takes no message to edit — a pick, an
    /// edit, a fixup or a drop — or the dialog is not open.
    pub(crate) fn todo_edit_subject(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.todo_begin_message(index, cx);
        let open = self
            .todo_draft(cx)
            .is_some_and(|draft| draft.editing == Some(index));
        if open {
            self.ref_message_focus.focus(window, cx);
        }
        open
    }

    /// Closes the subject editor taking the subject as it stands, and puts
    /// the focus back on the list.
    pub(crate) fn todo_finish_subject(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.todo_save_message(cx);
        self.todo_focus.focus(window, cx);
    }

    /// Starts a bisect with `bad` marked bad — `None` for `HEAD`.
    pub(crate) fn start_bisect(&mut self, bad: Option<CommitHash>, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.start_bisect(window_id, bad, cx));
    }

    /// Marks `oid` good, bad or skipped in the bisect in progress.
    pub(crate) fn mark_bisect(&mut self, mark: Mark, oid: CommitHash, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.mark_bisect(window_id, mark, vec![oid], cx)
        });
    }

    /// The cherry-pick or the revert of the rows selected in the history, from
    /// the palette.
    pub(crate) fn pick_selected(
        &mut self,
        kind: PickKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(commits) = self.session(cx).map(Session::selected_commits) else {
            return;
        };
        self.open_pick_dialog(kind, commits, window, cx);
    }

    /// The reset of the current branch to the row selected in the history,
    /// from the palette.
    pub(crate) fn reset_to_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(commit) = self.session(cx).and_then(|session| {
            let row = session.selected_row()?;
            Some(ChosenCommit {
                oid: row.oid.clone(),
                short: row.oid.short().to_string(),
                subject: row.subject.clone(),
            })
        }) else {
            return;
        };
        self.open_reset_dialog(&commit, window, cx);
    }

    /// The interactive rebase of the current branch from the row selected in
    /// the history, from the palette; the commit HEAD is replays nothing.
    pub(crate) fn interactive_rebase_from_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.session(cx).and_then(|session| {
            let oid = session.selected_oid()?;
            if session.head_oid() == Some(oid) {
                return None;
            }
            Some(PlanRequest {
                branch: session.current_branch().map(str::to_string),
                base: Base::Commit(oid.clone()),
            })
        }) else {
            return;
        };
        self.open_todo_dialog(request, TodoPreset::None, window, cx);
    }

    /// Starts the bisect with the row selected in the history marked bad,
    /// from the palette.
    pub(crate) fn start_bisect_at_selected(&mut self, cx: &mut Context<Self>) {
        let Some(oid) = self
            .session(cx)
            .and_then(|session| session.selected_oid().cloned())
        else {
            return;
        };
        self.start_bisect(Some(oid), cx);
    }

    /// Marks the row selected in the history `mark` in the bisect in
    /// progress, from the palette or the keys.
    pub(crate) fn mark_selected(&mut self, mark: Mark, cx: &mut Context<Self>) {
        let Some(oid) = self
            .session(cx)
            .and_then(|session| session.selected_oid().cloned())
        else {
            return;
        };
        self.mark_bisect(mark, oid, cx);
    }

    /// Flips whether the picked commits record where they came from.
    pub(crate) fn toggle_pick_origin(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.toggle_pick_origin(window_id, cx));
    }

    /// Chooses parent `number` for the merges among the picked commits.
    pub(crate) fn set_pick_mainline(&mut self, number: Option<usize>, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.set_pick_mainline(window_id, number, cx));
    }

    /// Picks the reset mode of the reset dialog.
    pub(crate) fn set_reset_mode(&mut self, mode: ResetMode, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.set_reset_mode(window_id, mode, cx));
    }

    /// Flips whether a backup ref keeps the commits before the reset.
    pub(crate) fn toggle_reset_backup(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.toggle_reset_backup(window_id, cx));
    }

    /// The answer of the dialog from its button; a hard reset that discards
    /// changes asks once more, over the dialog.
    pub(crate) fn answer_ref_dialog(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.answer_ref_dialog(window_id, cx));
    }

    /// Shows the reflog of `HEAD` in place of the history, or the history
    /// again.
    pub(crate) fn toggle_reflog(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.toggle_reflog(window_id, cx));
    }

    /// Selects the reflog row `index`.
    pub(crate) fn select_reflog(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.select_reflog(window_id, index, cx));
    }

    /// Extends the selection of the history from the row selected to the list
    /// row `position`.
    pub(crate) fn extend_selection_to(&mut self, position: usize, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.extend_selection_to(window_id, position, cx)
        });
    }

    /// Takes `side` for the unmerged `paths`: every file gets that side's
    /// version and is staged; a file that would be deleted is asked about
    /// first.
    pub(crate) fn take_side(&mut self, paths: Vec<GitPath>, side: Side, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.take_side(window_id, paths, side, cx));
    }

    /// Opens the merge editor over the unmerged `path` and gives it the focus.
    pub(crate) fn open_merge_editor(
        &mut self,
        path: &GitPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = self.window;
        let opened = self.with_app(cx, |app, cx| {
            app.open_merge_editor(window_id, path.clone(), cx);
            app.session(window_id)
                .and_then(|session| session.merge_editor())
                .is_some_and(|editor| editor.path() == path)
        });
        if opened {
            self.merge_focus.focus(window, cx);
        }
    }

    /// Closes the merge editor; with edits in it, the question whether to
    /// discard them waits instead. The file column takes the focus back.
    pub(crate) fn close_merge_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.close_merge_editor(window_id, cx));
        if !self.merge_focus.is_focused(window)
            || self
                .session(cx)
                .is_none_or(|session| !session.merge_editor_open())
        {
            self.files_focus.focus(window, cx);
        }
    }

    /// Reads the file the merge editor shows again, as it is on disk now;
    /// `keep_edit` keeps what the editor holds over it.
    pub(crate) fn reread_merge_editor(&mut self, keep_edit: bool, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.reread_merge_editor(window_id, keep_edit, cx)
        });
    }

    /// Writes and stages the result in the merge editor.
    pub(crate) fn save_merge_resolution(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.save_merge_resolution(window_id, cx));
    }

    /// Runs the external merge tool over the unmerged `path`: the GUI tool
    /// when one is configured, else `merge.tool`. The file is read again when
    /// the tool returns.
    pub(crate) fn run_mergetool(&mut self, path: &GitPath, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            let gui = app.session(window_id).is_some_and(Session::mergetool_gui);
            app.run_mergetool(window_id, path.clone(), gui, cx);
        });
    }

    /// Settles the selected conflict of the merge editor with `with`.
    pub(crate) fn choose_merge_side(&mut self, with: Choice, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.choose_merge_side(window_id, with, cx));
    }

    /// Settles every conflict of the merge editor with `with`, or none.
    pub(crate) fn choose_merge_side_all(&mut self, with: Choice, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.choose_merge_side_all(window_id, with, cx));
    }

    /// Moves the merge editor's selection to the previous or the next conflict
    /// and keeps it on screen.
    pub(crate) fn move_merge_selection(&mut self, forward: bool, cx: &mut Context<Self>) {
        let window_id = self.window;
        let line = self.with_app(cx, |app, cx| {
            app.move_merge_selection(window_id, forward, cx)
        });
        if let Some(line) = line {
            self.merge_scroll
                .scroll_to_item(line, ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// Selects the conflict at `line` of the result.
    pub(crate) fn select_merge_line(&mut self, line: usize, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.select_merge_line(window_id, line, cx));
    }

    /// Shows both sides beside the result or the result alone.
    pub(crate) fn toggle_merge_columns(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.toggle_merge_columns(window_id, cx));
    }

    /// Shows the common ancestor or our side in the merge editor's left column.
    pub(crate) fn toggle_merge_base(&mut self, cx: &mut Context<Self>) {
        self.merge_base = !self.merge_base;
        cx.notify();
    }

    /// Hands the focus to the merge editor's result.
    pub(crate) fn focus_merge_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.merge_focus.focus(window, cx);
    }

    /// A key typed while the merge editor's result has the focus, as
    /// [`Self::commit_key`] does for the message; Escape closes the editor,
    /// asking about edits in it.
    pub(crate) fn merge_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.field_key(keystroke, cx) else {
            return;
        };
        let id = self.window;
        let outcome = self.with_app(cx, |app, cx| app.merge_key(id, key, cx));
        match &outcome {
            Outcome::Copied(Some(text)) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
            }
            Outcome::Escape => self.escape(window, cx),
            _ => {}
        }
        // The caret the arrows moved stays on screen; a scroll by hand is left
        // alone until then.
        if matches!(outcome, Outcome::Changed)
            && let Some(line) = self
                .session(cx)
                .and_then(|session| session.merge_editor())
                .map(|editor| editor.editor.position_of(editor.editor.cursor()).0)
        {
            self.merge_scroll
                .scroll_to_item(line, ScrollStrategy::Nearest);
        }
        cx.notify();
        if matches!(outcome, Outcome::Changed) {
            window.notify_text_input_changed(&self.merge_focus);
        }
        if !matches!(outcome, Outcome::Ignored) {
            cx.stop_propagation();
        }
    }

    /// Closes the dialog; a job in flight still lands.
    pub(crate) fn cancel_ref_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.cancel_ref_dialog(window_id, cx));
        self.refocus_after_dialog(window, cx);
    }

    /// From the tag details: the question about deleting the tag.
    pub(crate) fn delete_tag_from_details(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.delete_tag_from_details(window_id, name, cx)
        });
        self.refocus_after_dialog(window, cx);
    }

    /// From the tag details: a detached checkout of the tag.
    pub(crate) fn checkout_tag_from_details(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.checkout_tag_from_details(window_id, name, cx)
        });
        self.refocus_after_dialog(window, cx);
    }

    /// Puts the focus back where it was before the dialog opened, once no
    /// dialog is open; one still open keeps the focus where it is.
    fn refocus_after_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .session(cx)
            .is_some_and(|session| session.ref_dialog().is_some())
        {
            cx.notify();
            return;
        }
        if let Some(back) = self.ref_return.take() {
            back.focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn ref_field_focus(&self, which: RefField) -> FocusHandle {
        match which {
            RefField::Name => self.ref_name_focus.clone(),
            RefField::Message => self.ref_message_focus.clone(),
        }
    }

    /// A key of the dialog's field `which`: Enter submits, Escape cancels,
    /// anything else edits the text.
    pub(crate) fn ref_field_key(
        &mut self,
        which: RefField,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.field_key(keystroke, cx) else {
            return;
        };
        let window_id = self.window;
        let edit = self.with_app(cx, |app, cx| app.ref_field_key(window_id, which, key, cx));
        if edit == RefEdit::Ignored {
            return;
        }
        if edit == RefEdit::Escape {
            self.refocus_after_dialog(window, cx);
        } else {
            cx.notify();
        }
        // The todo's subject editor closed on that key — Enter took the
        // subject, Esc kept the old one — so the list takes the focus back
        // for the arrows.
        if which == RefField::Message
            && self
                .todo_draft(cx)
                .is_some_and(|draft| draft.editing.is_none())
        {
            self.todo_focus.focus(window, cx);
        }
        cx.stop_propagation();
    }

    // Commit search ------------------------------------------------------------

    /// Starts the search the form describes; a refusal is a line on the pane.
    /// Once the search is under way the results list takes the focus, so
    /// the arrows step through the hits as they come.
    pub(crate) fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.search(window_id, cx));
        if self
            .session(cx)
            .is_some_and(|session| session.search().is_running())
        {
            self.results_focus.focus(window, cx);
        }
    }

    /// Stops the search in flight; the hits on screen stay.
    pub(crate) fn cancel_search(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.cancel_search(window_id, cx));
    }

    /// Selects the hit at `index` of the list and shows its details.
    pub(crate) fn select_search_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.select_search_index(window_id, index, cx));
        self.reveal_search_hit(cx);
    }

    /// Hides the selected hit from the list.
    pub(crate) fn remove_search_hit(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.remove_search_hit(window_id, cx));
        self.reveal_search_hit(cx);
    }

    fn reveal_search_hit(&self, cx: &App) {
        if let Some(index) = self
            .session(cx)
            .map(|session| session.search().selected_index())
        {
            self.search_scroll
                .scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    // File history, blame and statistics pages -----------------------------

    /// Lists the history of a file, a directory or a range of lines of a
    /// file in place of the commit list; Escape returns to the pane before.
    pub(crate) fn open_file_history(&mut self, subject: HistorySubject, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.open_file_history(window_id, subject, cx));
        self.reveal_history_row(cx);
    }

    /// Shows the blame of a file in place of the commit list.
    pub(crate) fn open_blame(&mut self, subject: BlameSubject, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.open_blame(window_id, subject, cx));
        self.reveal_blame_line(cx);
    }

    /// Shows the statistics page in place of the commit list.
    pub(crate) fn open_stats(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.open_stats(window_id, cx));
        self.results_focus.focus(_window, cx);
    }

    /// Leaves the page on screen for the pane it was opened from.
    pub(crate) fn close_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.close_page(window_id, cx));
        if let Some(pane) = self.session(cx).map(|session| session.pane) {
            self.open_pane(pane, window, cx);
        }
    }

    fn reveal_history_row(&self, cx: &App) {
        if let Some(index) = self
            .session(cx)
            .and_then(|session| session.file_history().selected())
        {
            self.history_scroll
                .scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    fn reveal_blame_line(&self, cx: &App) {
        if let Some(index) = self
            .session(cx)
            .and_then(|session| session.blame().selected())
        {
            self.blame_scroll
                .scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    pub(crate) fn select_history_index(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.select_history_index(window_id, index, cx));
        self.reveal_history_row(cx);
    }

    /// ⌘/Ctrl-click on the row at `index`: an end of the page's comparison.
    pub(crate) fn toggle_history_end(&mut self, index: usize, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.toggle_history_end(window_id, index, cx));
    }

    pub(crate) fn swap_history_ends(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.swap_history_ends(window_id, cx));
    }

    /// Drops the comparison of the page; the selected row's details return.
    pub(crate) fn clear_history_compare(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.clear_history_compare(window_id, cx));
    }

    pub(crate) fn select_blame_index(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.select_blame_index(window_id, index, cx));
        self.reveal_blame_line(cx);
    }

    pub(crate) fn jump_blame_block(&mut self, delta: i32, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.jump_blame_block(window_id, delta, cx));
        self.reveal_blame_line(cx);
    }

    pub(crate) fn select_blame_commit(&mut self, index: usize, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.select_blame_commit(window_id, index, cx));
        self.reveal_blame_line(cx);
    }

    pub(crate) fn set_blame_ignore_whitespace(&mut self, on: bool, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.set_blame_ignore_whitespace(window_id, on, cx)
        });
    }

    pub(crate) fn set_blame_detect_movement(&mut self, on: bool, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.set_blame_detect_movement(window_id, on, cx)
        });
    }

    pub(crate) fn toggle_blame_ignore(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.toggle_blame_ignore(window_id, cx));
    }

    pub(crate) fn blame_older(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.blame_older(window_id, cx));
        self.reveal_blame_line(cx);
    }

    pub(crate) fn blame_back(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.blame_back(window_id, cx));
        self.reveal_blame_line(cx);
    }

    pub(crate) fn blame_forward(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.blame_forward(window_id, cx));
        self.reveal_blame_line(cx);
    }

    pub(crate) fn set_stats_over(&mut self, over: StatsOver, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.set_stats_over(window_id, over, cx));
    }

    pub(crate) fn set_stats_span(&mut self, span: StatsSpan, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.set_stats_span(window_id, span, cx));
    }

    pub(crate) fn refresh_stats(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.refresh_stats(window_id, cx));
    }

    pub(crate) fn zoom_heat_into(&mut self, path: String, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.zoom_heat_into(window_id, path, cx));
    }

    pub(crate) fn zoom_heat_out(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.zoom_heat_out(window_id, cx));
    }

    /// Switches the scope of the next search between the history of HEAD
    /// and every branch.
    pub(crate) fn set_search_all_branches(&mut self, all_branches: bool, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| {
            app.set_search_all_branches(window_id, all_branches, cx)
        });
    }

    /// Puts the recent search at `index` back into the form and closes the
    /// menu it came from.
    pub(crate) fn use_recent_search(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.use_recent_search(window_id, index, cx));
        self.close_search_menu(window, cx);
    }

    /// Reveals the selected hit in the history, or offers to start the
    /// history from it when it is not loaded.
    pub(crate) fn locate_hit(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.locate_hit(window_id, cx));
        self.follow_history_focus(cx);
    }

    /// Starts the history from the commit the banner offered.
    pub(crate) fn show_history_from_offer(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.show_history_from_offer(window_id, cx));
        self.follow_history_focus(cx);
    }

    /// The history pane was just shown from somewhere else, so the list takes
    /// the focus on the next frame.
    fn follow_history_focus(&mut self, cx: &App) {
        if self
            .session(cx)
            .is_some_and(|session| session.pane() == Pane::History)
        {
            self.list_focus_pending = true;
        }
    }

    /// Reveals a commit the details of a hit link to in the history: the
    /// list here holds hits, not the commits around them.
    pub(crate) fn locate_in_history(&mut self, oid: &CommitHash, cx: &mut Context<Self>) {
        self.locate_commit(oid, "The commit", cx);
    }

    /// A key of the search field `field`. Tab steps to the next field and
    /// shift-tab to the previous one — the binding under the form keeps the
    /// key from cycling the focus out of the pane — Enter starts the search,
    /// and Escape leaves the form for the results.
    pub(crate) fn search_field_key(
        &mut self,
        field: SearchField,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if keystroke.key == "tab" {
            let window_id = self.window;
            self.with_app(cx, |app, cx| {
                app.move_search_focus(window_id, !keystroke.modifiers.shift, cx)
            });
            self.focus_search_field(window, cx);
            cx.stop_propagation();
            return;
        }
        let Some(key) = self.field_key(keystroke, cx) else {
            return;
        };
        let window_id = self.window;
        let edit = self.with_app(cx, |app, cx| {
            app.search_field_key(window_id, field, key, cx)
        });
        cx.notify();
        match edit {
            SearchEdit::Submitted => self.search(window, cx),
            SearchEdit::Escaped => self.results_focus.focus(window, cx),
            SearchEdit::Changed | SearchEdit::None => {}
        }
        cx.stop_propagation();
    }

    /// Hands the focus to the field the form says is current.
    fn focus_search_field(&self, window: &mut Window, cx: &mut App) {
        if let Some(field) = self.session(cx).map(|session| session.search().focus()) {
            self.search_focus(field).focus(window, cx);
        }
    }

    /// A key of the sidebar's ref filter. Enter locates the first ref the
    /// filter leaves; Escape hands the focus back to the sidebar, the field
    /// keeping its text.
    pub(crate) fn ref_filter_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.field_key(keystroke, cx) else {
            return;
        };
        let window_id = self.window;
        let edit = self.with_app(cx, |app, cx| app.ref_filter_key(window_id, key, cx));
        cx.notify();
        match edit {
            crate::state::FindEdit::Submitted { .. } => {
                let first = self.session(cx).and_then(|session| session.first_ref());
                if let Some((tip, name)) = first {
                    self.locate_commit(&tip, &name, cx);
                }
            }
            crate::state::FindEdit::Escape => self.sidebar_focus.focus(window, cx),
            crate::state::FindEdit::Changed | crate::state::FindEdit::Ignored => {}
        }
        cx.stop_propagation();
    }

    /// Opens the Recent menu of the search form, or closes it. The form
    /// takes the focus either way: whatever is typed next belongs to a field.
    pub(crate) fn toggle_search_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_menu_open = !self.search_menu_open;
        self.focus_search_field(window, cx);
        cx.notify();
    }

    /// Closes the Recent menu and hands the focus back to the form.
    pub(crate) fn close_search_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_menu_open {
            return;
        }
        self.search_menu_open = false;
        self.focus_search_field(window, cx);
        cx.notify();
    }

    /// Moves the keyboard focus between the panes on screen: sidebar, the
    /// refs filter, the commit list — or the search form, one stop for all its
    /// fields, and the results — then the file column and the patch of the
    /// Changes page or of the Local Changes pane, else the commit details, and
    /// in the Local Changes pane last the commit editor.
    pub(crate) fn cycle_focus(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session(cx);
        let pane = session.map(|session| session.pane);
        let in_search = matches!(pane, Some(Pane::Search | Pane::FileHistory | Pane::Blame));
        let in_changes = pane == Some(Pane::Changes);
        let patch_shown = session.is_some_and(|session| {
            session.pane == Pane::Changes || session.details_page() == DetailsPage::Changes
        });
        let mut stops = vec![self.sidebar_focus.clone()];
        if session.is_some() {
            stops.push(self.ref_filter_focus.clone());
        }
        // The search form is one stop whichever of its fields has the focus;
        // Tab inside it steps between the fields themselves.
        let form_stop = stops.len();
        let in_form = in_search
            && pane == Some(Pane::Search)
            && self
                .search_focus
                .iter()
                .any(|focus| focus.is_focused(window));
        if in_search {
            if pane == Some(Pane::Search) {
                let field =
                    session.map_or(SearchField::Message, |session| session.search().focus());
                stops.push(self.search_focus(field));
            }
            stops.push(self.results_focus.clone());
        } else {
            stops.push(self.list_focus.clone());
        }
        if patch_shown && session.is_some_and(|session| !session.files().is_empty()) {
            stops.push(self.files_focus.clone());
            stops.push(self.diff_focus.clone());
        } else if session.is_some_and(|session| session.details_visible()) {
            stops.push(self.details_focus.clone());
        }
        if in_changes {
            // The merge editor takes the commit pane's place while it is open.
            if session.is_some_and(|session| session.merge_editor_open()) {
                stops.push(self.merge_focus.clone());
            } else {
                stops.push(self.commit_focus.clone());
            }
        }
        let current = stops
            .iter()
            .position(|stop| stop.is_focused(window))
            .or(in_form.then_some(form_stop));
        let next = match current {
            Some(current) => (current as isize + delta).rem_euclid(stops.len() as isize) as usize,
            None => {
                if delta < 0 {
                    stops.len() - 1
                } else {
                    0
                }
            }
        };
        stops[next].focus(window, cx);
        cx.notify();
    }

    /// Shows the commit the details are about — the selected history row or
    /// the selected search hit — in a window of its own.
    pub(crate) fn open_review(&mut self, cx: &mut Context<Self>) {
        let Some((root, oid, parent)) = self.session(cx).and_then(|session| {
            Some((
                session.root()?.to_path_buf(),
                session.details_target()?,
                session.details_parent(),
            ))
        }) else {
            return;
        };
        crate::review::open_review_window(root, oid, parent, cx);
    }

    pub(crate) fn retry_details(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.retry_details(window, cx));
    }

    /// Up and down move the file column while it has the focus, else the
    /// commit list — or the hits of the search pane, which are kept on screen.
    pub(crate) fn move_selection(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        if self.files_focus.is_focused(window) {
            let window = self.window;
            self.with_app(cx, |app, cx| app.move_file_selection(window, delta, cx));
            self.reveal_file_row(cx);
        } else {
            let window = self.window;
            self.with_app(cx, |app, cx| app.move_selection(window, delta, cx));
            self.reveal_search_hit(cx);
        }
    }

    /// Left folds the directory on the selected row, right unfolds it; any
    /// other row leaves the key to the history rules.
    pub(crate) fn fold_file_row(&mut self, unfold: bool, cx: &mut Context<Self>) {
        let row = self.session(cx).and_then(|session| {
            match session.files().rows().get(session.file_row()?) {
                Some(FileRow::Directory { expanded, .. }) if *expanded != unfold => {
                    session.file_row()
                }
                _ => None,
            }
        });
        if let Some(row) = row {
            self.toggle_file_row(row, cx);
        }
    }

    fn reveal_file_row(&self, cx: &App) {
        if let Some(row) = self.session(cx).and_then(|session| session.file_row()) {
            self.file_scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    /// ⌘/Ctrl+↑ goes to the parent commit, unless the patch has the focus,
    /// where it steps to the previous hunk like Fork's diff navigation.
    pub(crate) fn up(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.diff_focus.is_focused(window) && self.shows_patch(cx) {
            self.jump_hunk(false, cx);
        } else {
            self.go_to_parent(0, cx);
        }
    }

    pub(crate) fn jump_hunk(&mut self, forward: bool, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.jump_hunk(window, forward, cx));
    }

    /// Whether a patch is on screen for the focus rules to apply to.
    fn shows_patch(&self, cx: &App) -> bool {
        self.session(cx).is_some_and(|session| {
            (session.pane == Pane::Changes || session.details_page() == DetailsPage::Changes)
                && session.diff().target().is_some()
        })
    }

    pub(crate) fn toggle_file_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_file_row(window, row, cx));
    }

    pub(crate) fn cycle_file_view(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.cycle_file_view(window, cx));
    }

    pub(crate) fn toggle_file_sort(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_file_sort(window, cx));
    }

    pub(crate) fn show_details_page(&mut self, page: DetailsPage, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.show_details_page(window, page, cx));
    }

    pub(crate) fn set_diff_options(&mut self, options: DiffOptions, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_diff_options(window, options, cx));
    }

    /// One step of the patch column's header buttons.
    pub(crate) fn diff_action(&mut self, action: DiffAction, cx: &mut Context<Self>) {
        let options = self.session(cx).map(|session| session.diff().options());
        let Some(options) = options else {
            return;
        };
        match action {
            DiffAction::ToggleLayout => {
                let layout = options.layout.other();
                self.set_diff_options(DiffOptions { layout, ..options }, cx);
            }
            DiffAction::CycleContext => {
                let context = next_context(options.context);
                self.set_diff_options(DiffOptions { context, ..options }, cx);
            }
            DiffAction::ToggleIgnoreSpace => {
                let ignore_space = !options.ignore_space;
                self.set_diff_options(
                    DiffOptions {
                        ignore_space,
                        ..options
                    },
                    cx,
                );
            }
            DiffAction::ToggleWrap => {
                let wrap = !options.wrap;
                self.set_diff_options(DiffOptions { wrap, ..options }, cx);
            }
            DiffAction::ToggleWhitespace => {
                let show_whitespace = !options.show_whitespace;
                self.set_diff_options(
                    DiffOptions {
                        show_whitespace,
                        ..options
                    },
                    cx,
                );
            }
            DiffAction::ToggleInline => {
                let inline_highlight = !options.inline_highlight;
                self.set_diff_options(
                    DiffOptions {
                        inline_highlight,
                        ..options
                    },
                    cx,
                );
            }
            DiffAction::ToggleSyntax => {
                let syntax = !options.syntax;
                self.set_diff_options(DiffOptions { syntax, ..options }, cx);
            }
            DiffAction::FindNext => self.find_jump(true, cx),
            DiffAction::FindPrev => self.find_jump(false, cx),
            DiffAction::HunkNext => self.jump_hunk(true, cx),
            DiffAction::HunkPrev => self.jump_hunk(false, cx),
            DiffAction::Retry => self.retry_patch(cx),
            DiffAction::CloseFind => {
                let window = self.window;
                self.with_app(cx, |app, cx| app.set_find_open(window, false, cx));
            }
            DiffAction::SelectLine {
                row,
                side,
                extend,
                toggle,
            } => self.select_line(row, side, extend, toggle, cx),
            DiffAction::ExtendLine { row, side } => self.select_line(row, side, true, false, cx),
            DiffAction::SelectHunk(hunk) => self.select_hunk(hunk, cx),
            DiffAction::StageHunk(hunk) => self.act_on_hunk(hunk, SelectionSide::Stage, cx),
            DiffAction::UnstageHunk(hunk) => self.act_on_hunk(hunk, SelectionSide::Unstage, cx),
            DiffAction::DiscardHunk(hunk) => self.act_on_hunk(hunk, SelectionSide::Discard, cx),
            DiffAction::StageLines => self.stage_lines(cx),
            DiffAction::UnstageLines => self.unstage_lines(cx),
            DiffAction::DiscardLines => self.discard_lines(cx),
            DiffAction::HistoryOfLines { side } => self.history_of_lines(side, cx),
            DiffAction::CopyPath { absolute } => self.copy_file_path(absolute, cx),
            DiffAction::SaveCopy => self.save_file_copy(cx),
            DiffAction::ClearSelection => self.clear_selection(cx),
            DiffAction::ImageMode(mode) => self.set_image_mode(mode, cx),
            DiffAction::Swipe { fraction } => self.set_image_swipe(fraction, cx),
            DiffAction::RetryImage => self.retry_image(cx),
            DiffAction::RevealFile => self.reveal_selected_file(cx),
        }
    }

    /// Shows the pictures of the binary file on screen in `mode`.
    pub(crate) fn set_image_mode(&mut self, mode: ImageMode, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_image_mode(window, mode, cx));
    }

    /// Moves the divider of a swipe to `fraction` of the width from the left.
    pub(crate) fn set_image_swipe(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_image_swipe(window, fraction, cx));
    }

    /// Asks for the pictures of the binary file on screen again.
    pub(crate) fn retry_image(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.retry_image(window, cx));
    }

    /// Reveals the file on screen in the system's file manager.
    pub(crate) fn reveal_selected_file(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.reveal_selected_file(window, cx));
    }

    /// The pictures on screen as the GPU takes them, by picture number.
    pub(crate) fn image_cache(&self) -> &HashMap<u64, Arc<RenderImage>> {
        &self.image_cache
    }

    /// The bounds of the swipe box as last painted, kept between frames.
    pub(crate) fn image_bounds_cell(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.image_bounds.clone()
    }

    /// Before the column is drawn: every picture on screen without a GPU copy
    /// gets one, converted off the UI thread; the copies of pictures no longer
    /// on screen are dropped, so a long session does not hold every picture it
    /// showed.
    fn prepare_images(&mut self, cx: &mut Context<Self>) {
        let pictures = self
            .session(cx)
            .map(|session| session.image().pictures())
            .unwrap_or_default();
        let live: HashSet<u64> = pictures.iter().map(|picture| picture.id).collect();
        self.image_cache.retain(|id, _| live.contains(id));
        self.image_uploading.retain(|id| live.contains(id));
        for picture in pictures {
            if self.image_cache.contains_key(&picture.id)
                || self.image_uploading.contains(&picture.id)
            {
                continue;
            }
            self.image_uploading.insert(picture.id);
            let decoded = Arc::clone(&picture.decoded);
            let id = picture.id;
            let task = cx.background_spawn(async move { to_render_image(&decoded) });
            cx.spawn(async move |this, cx| {
                let rendered = task.await;
                _ = this.update(cx, |view, cx| {
                    view.image_uploading.remove(&id);
                    if let Some(rendered) = rendered {
                        view.image_cache.insert(id, rendered);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// ⌘/Ctrl+F opens the find field over the patch with the previous query
    /// selected; the field takes the focus so the keys typed reach it.
    pub(crate) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shows_patch(cx) {
            return;
        }
        {
            let window = self.window;
            self.with_app(cx, |app, cx| app.set_find_open(window, true, cx));
        }
        self.find_focus.focus(window, cx);
    }

    /// A key typed while the find field has the focus. The field consumes
    /// every key it knows; shortcuts such as ⌘F and Tab pass through.
    pub(crate) fn find_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.field_key(keystroke, cx) else {
            return;
        };
        let edit = {
            let window = self.window;
            self.with_app(cx, |app, cx| app.find_key(window, key, cx))
        };
        cx.notify();
        if matches!(edit, crate::state::FindEdit::Escape) {
            let id = self.window;
            self.with_app(cx, |app, cx| app.set_find_open(id, false, cx));
            self.diff_focus.focus(window, cx);
        }
        cx.stop_propagation();
    }

    pub(crate) fn find_jump(&mut self, forward: bool, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.find_jump(window, forward, cx));
    }

    /// The Filter button opens the file column's filter field and focuses it,
    /// so the keys typed reach it.
    pub(crate) fn open_file_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        {
            let id = self.window;
            self.with_app(cx, |app, cx| app.set_file_filter_open(id, true, cx));
        }
        self.file_filter_focus.focus(window, cx);
    }

    /// A key typed while the filter field has the focus. The field consumes
    /// every key it knows; shortcuts such as Tab pass through.
    pub(crate) fn file_filter_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.field_key(keystroke, cx) else {
            return;
        };
        let edit = {
            let id = self.window;
            self.with_app(cx, |app, cx| app.file_filter_key(id, key, cx))
        };
        cx.notify();
        if matches!(edit, crate::state::FindEdit::Escape) {
            self.close_file_filter(window, cx);
        }
        cx.stop_propagation();
    }

    /// The editing key a text field of this window receives for `keystroke`;
    /// `None` for a key the field does not claim, so the keystroke stays free.
    /// The paste shortcut reads the clipboard here and arrives as text.
    fn field_key(&self, keystroke: &Keystroke, cx: &Context<Self>) -> Option<Key> {
        if is_paste(keystroke) {
            return cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .filter(|text| !text.is_empty())
                .map(Key::Paste);
        }
        match key_from_keystroke(keystroke) {
            Key::Unknown => None,
            key => Some(key),
        }
    }

    /// Closes the filter field and hands the focus back to the file column.
    pub(crate) fn close_file_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        {
            let id = self.window;
            self.with_app(cx, |app, cx| app.close_file_filter(id, cx));
        }
        self.files_focus.focus(window, cx);
    }

    /// Lists or hides the untracked files of the local changes.
    pub(crate) fn set_show_untracked(&mut self, show: bool, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_show_untracked(window, show, cx));
    }

    /// Lists or hides the ignored files of the local changes.
    pub(crate) fn set_show_ignored(&mut self, show: bool, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_show_ignored(window, show, cx));
    }

    /// Stages the marked or selected files that are not staged, and unstages
    /// the others.
    pub(crate) fn toggle_stage_selected(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_stage_selected(window, cx));
    }

    /// Stages the marked or selected files.
    pub(crate) fn stage_selected(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.stage_selected(window, cx));
    }

    /// Unstages the marked or selected files.
    pub(crate) fn unstage_selected(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.unstage_selected(window, cx));
    }

    /// Continues, skips, aborts or ends the operation Git has in progress.
    pub(crate) fn request_ongoing(&mut self, action: Action, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.request_ongoing_action(window, action, cx));
    }

    /// Shows the local changes with the conflict assistant over them.
    pub(crate) fn show_conflicts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_pane(Pane::Changes, window, cx);
        self.open_conflict_assistant(cx);
    }

    /// Shows the conflict assistant over the local changes.
    pub(crate) fn open_conflict_assistant(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.open_conflict_assistant(window, cx));
    }

    /// Hides the conflict assistant; the operation in progress goes on.
    pub(crate) fn close_conflict_assistant(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.close_conflict_assistant(window, cx));
    }

    /// Selects the conflict at `row` of the assistant's list.
    pub(crate) fn select_conflict(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.select_conflict(window, row, cx));
    }

    /// Moves the assistant's selection by `delta` rows.
    pub(crate) fn move_conflict_selection(&mut self, delta: i32, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.move_conflict_selection(window, delta, cx));
    }

    /// Stages the selected conflict's path as the working tree holds it.
    pub(crate) fn mark_conflict_resolved(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.mark_conflict_resolved(window, cx));
    }

    /// Stages every change of the working tree.
    pub(crate) fn stage_all(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.stage_all(window, cx));
    }

    /// Unstages every staged change.
    pub(crate) fn unstage_all(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.unstage_all(window, cx));
    }

    /// Untracks the marked or selected files, keeping them on disk.
    pub(crate) fn untrack_selected(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.untrack_selected(window, cx));
    }

    /// Stages or unstages the file at `row` alone; the selection stays.
    pub(crate) fn toggle_stage_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_stage_row(window, row, cx));
    }

    /// Marks the file at `row` for the next write action, or unmarks it.
    pub(crate) fn toggle_file_mark(&mut self, row: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.toggle_file_mark(window, row, cx));
    }

    /// Marks every file from the selected one to `row`.
    pub(crate) fn extend_file_mark(&mut self, row: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.extend_file_mark(window, row, cx));
    }

    /// Drops every mark; the selection stays.
    pub(crate) fn clear_marks(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.clear_marks(window, cx));
    }

    /// Chooses the change line the cell of `side` at `row` of the patch shows.
    pub(crate) fn select_line(
        &mut self,
        row: usize,
        side: usize,
        extend: bool,
        toggle: bool,
        cx: &mut Context<Self>,
    ) {
        let window = self.window;
        self.with_app(cx, |app, cx| {
            app.select_line(window, row, side, extend, toggle, cx)
        });
    }

    /// Adds every change line of `hunk` to the chosen lines.
    pub(crate) fn select_hunk(&mut self, hunk: usize, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.select_hunk(window, hunk, cx));
    }

    /// Forgets every chosen line.
    pub(crate) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.clear_selection(window, cx));
    }

    /// Stages the chosen lines.
    pub(crate) fn stage_lines(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.stage_lines(window, cx));
    }

    /// Unstages the chosen lines.
    pub(crate) fn unstage_lines(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.unstage_lines(window, cx));
    }

    /// Asks before the chosen lines go back to what the index holds.
    pub(crate) fn discard_lines(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.discard_lines(window, cx));
    }

    /// Puts the path of the file on screen on the clipboard, relative to the
    /// repository or absolute.
    pub(crate) fn copy_file_path(&mut self, absolute: bool, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.copy_file_path(window_id, absolute, cx));
    }

    /// Asks where to save a copy of the file on screen as a commit holds it.
    pub(crate) fn save_file_copy(&mut self, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.save_file_copy(window_id, cx));
    }

    /// Lists the history of the lines chosen on `side` of the patch on
    /// screen, read at the end that side shows: the commit before or the
    /// commit whose details are shown, and `HEAD` for the index or the
    /// working tree, whose own content no history reads.
    pub(crate) fn history_of_lines(&mut self, side: usize, cx: &mut Context<Self>) {
        let subject = self.session(cx).and_then(|session| {
            let (start, end) = session.selection().line_range(session.diff(), side)?;
            let path = session
                .selected_entry()
                .map(|(_, entry)| entry.path.clone())?;
            let commit = |end: &pitui_git::desktop::DiffEnd| match end {
                pitui_git::desktop::DiffEnd::Commit(oid) => Some(oid.clone()),
                _ => None,
            };
            let from = session
                .diff_ends()
                .and_then(|(base, target)| commit(if side == 0 { &base } else { &target }));
            Some(HistorySubject::Lines {
                path,
                from,
                start,
                end,
            })
        });
        if let Some(subject) = subject {
            self.open_file_history(subject, cx);
        }
    }

    /// Stages, unstages or asks before discarding every change line of `hunk`.
    pub(crate) fn act_on_hunk(&mut self, hunk: usize, side: SelectionSide, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.act_on_hunk(window, hunk, side, cx));
    }

    /// Asks before the marked or selected paths lose their changes.
    pub(crate) fn discard_files(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.discard_files(window, cx));
    }

    /// Asks what a stash of the marked or selected paths alone is to hold.
    pub(crate) fn stash_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.session(cx).and_then(|session| session.stash_paths());
        self.open_ref_dialog(window, cx, move |app, id, cx| {
            app.open_stash_save(id, paths, cx)
        });
    }

    /// Asks before `path` takes the content of the commit whose details are
    /// shown; nothing when no commit is shown.
    pub(crate) fn restore_from_details(&mut self, path: GitPath, cx: &mut Context<Self>) {
        let Some((oid, subject)) = self.session(cx).and_then(|session| {
            session
                .details()
                .map(|details| (details.oid.clone(), subject_of(&details.message)))
        }) else {
            return;
        };
        let window = self.window;
        self.with_app(cx, |app, cx| {
            app.restore_files(window, vec![path], oid, subject, cx)
        });
    }

    /// Changes what the restore the dialog asks about writes.
    pub(crate) fn set_restore_target(&mut self, target: RestoreTarget, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.set_restore_target(window, target, cx));
    }

    /// Answers the question the dialog asks with yes: the write it waited for
    /// runs.
    pub(crate) fn confirm_go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let window_id = self.window;
        self.with_app(cx, |app, cx| app.confirm_pending(window_id, cx));
        self.refocus_after_dialog(window, cx);
    }

    /// Answers the question the dialog asks with no: nothing runs, and the
    /// chosen lines stay chosen.
    pub(crate) fn confirm_cancel(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.cancel_confirm(window, cx));
    }

    /// The chosen lines of the patch on screen and what they may do, read
    /// while the list paints.
    pub(crate) fn lines_source(&self) -> diff_view::LineSource<Workspace> {
        Rc::new(|view: &Workspace, cx: &App| {
            view.session(cx)
                .map(|session| diff_view::LineSelections {
                    chosen: session.selection().clone(),
                    ops: session.line_ops(),
                    history: [
                        session.selection().line_range(session.diff(), 0),
                        session.selection().line_range(session.diff(), 1),
                    ],
                })
                .unwrap_or_default()
        })
    }

    /// Opens the Ignore menu with its pattern field focused, or closes it.
    pub(crate) fn toggle_ignore_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .session(cx)
            .is_some_and(|session| session.ignore_open())
        {
            self.close_ignore_menu(window, cx);
            return;
        }
        {
            let id = self.window;
            self.with_app(cx, |app, cx| app.set_ignore_open(id, true, cx));
        }
        self.ignore_focus.focus(window, cx);
    }

    /// Closes the Ignore menu and hands the focus back to the file column.
    pub(crate) fn close_ignore_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        {
            let id = self.window;
            self.with_app(cx, |app, cx| app.set_ignore_open(id, false, cx));
        }
        self.files_focus.focus(window, cx);
    }

    /// Opens the Patch menu over the viewer, or closes it; ⌘/Ctrl+⇧E.
    pub(crate) fn toggle_patch_menu(&mut self, cx: &mut Context<Self>) {
        let open = !self
            .session(cx)
            .is_some_and(|session| session.patch_menu_open());
        let id = self.window;
        self.with_app(cx, |app, cx| app.set_patch_menu_open(id, open, cx));
    }

    /// Closes the Patch menu.
    pub(crate) fn close_patch_menu(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.set_patch_menu_open(id, false, cx));
    }

    /// Exports row `index` of the Patch menu to the clipboard or into a file.
    pub(crate) fn choose_patch(
        &mut self,
        index: usize,
        destination: Destination,
        cx: &mut Context<Self>,
    ) {
        let request = self
            .session(cx)
            .and_then(|session| session.patch_menu_items().into_iter().nth(index))
            .map(|item| item.request);
        let Some(request) = request else {
            return;
        };
        self.export_patch(request, destination, cx);
    }

    /// Exports what `request` names; Git writes the patch on the background.
    pub(crate) fn export_patch(
        &mut self,
        request: ExportRequest,
        destination: Destination,
        cx: &mut Context<Self>,
    ) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.export_patch(id, request, destination, cx));
    }

    /// "Apply Patch…": asks for a file and shows what it would do.
    pub(crate) fn apply_patch_file(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.choose_patch_file(id, cx));
    }

    /// ⌘/Ctrl+V outside a text field: the clipboard is offered as a patch.
    pub(crate) fn paste_patch(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.paste_patch(id, cx));
    }

    /// Applies the patch on offer, or turns it into commits.
    pub(crate) fn import_patch(&mut self, mode: ImportMode, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.import_patch(id, mode, cx));
    }

    /// Closes the patch dialog without applying anything.
    pub(crate) fn close_patch_import(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.close_patch_import(id, cx));
    }

    /// Queues a rule of `kind` for the marked or selected files; the menu it
    /// was chosen from closes, so the focus goes back to the column.
    pub(crate) fn choose_ignore(
        &mut self,
        kind: IgnoreKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        {
            let id = self.window;
            self.with_app(cx, |app, cx| app.ignore_selected(id, kind, cx));
        }
        self.files_focus.focus(window, cx);
    }

    /// A key typed while the Ignore menu's pattern field has the focus. The
    /// field consumes every key it knows; shortcuts such as Tab pass through.
    pub(crate) fn ignore_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> IgnoreEdit {
        let Some(key) = self.field_key(keystroke, cx) else {
            return IgnoreEdit::Ignored;
        };
        let edit = {
            let id = self.window;
            self.with_app(cx, |app, cx| app.ignore_key(id, key, cx))
        };
        cx.notify();
        if matches!(edit, IgnoreEdit::Escape) {
            self.close_ignore_menu(window, cx);
        }
        cx.stop_propagation();
        edit
    }

    /// Dismisses the banner of a write Git refused.
    pub(crate) fn dismiss_write_failure(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.dismiss_write_failure(window, cx));
    }

    /// Whether Space stages or unstages here rather than showing the preview:
    /// the file column of the Local Changes pane has the focus, which is where
    /// the `FileColumn` key context — and with it the binding — lives.
    fn stages_on_space(&self, window: &Window, cx: &App) -> bool {
        self.files_focus.is_focused(window)
            && self
                .session(cx)
                .is_some_and(|session| session.pane() == Pane::Changes)
    }

    pub(crate) fn retry_patch(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.retry_patch(window, cx));
    }

    /// Before the patch column is drawn: the offset on screen is kept for the
    /// patch it belongs to, the new patch gets its own back, and the wrap
    /// budget follows the column's width.
    fn sync_diff_view(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(tab) = self.app.read(cx).active_tab(self.window) else {
            return;
        };
        let Some((target, layout, wrap_width, restored_row)) = self.session(cx).map(|session| {
            let diff = session.diff();
            (
                diff.target().cloned(),
                diff.options().layout,
                diff.wrap_width(),
                diff.target()
                    .and_then(|target| diff.scroll_for(target))
                    .unwrap_or(0),
            )
        }) else {
            return;
        };
        let drawn = self
            .rendered_diff
            .as_ref()
            .map(|(tab, target)| (*tab, target.clone()));
        let moved = match (&drawn, &target) {
            (None, None) => false,
            (Some((drawn_tab, _)), _) if *drawn_tab != tab => true,
            (Some((_, drawn)), Some(target)) => drawn != target,
            _ => true,
        };
        if moved {
            if let Some((previous_tab, previous)) = self.rendered_diff.take() {
                let row = self.app.read(cx).diff_scrolls(previous_tab).scroll_row();
                self.app.update(cx, |app, _| {
                    app.remember_diff_scroll(previous_tab, &previous, row)
                });
            }
            self.app
                .read(cx)
                .diff_scrolls(tab)
                .scroll_to_row(restored_row);
            self.rendered_diff = target.map(|target| (tab, target));
        }
        let columns = self
            .diff_bounds
            .get()
            .map(|bounds| wrap_columns(bounds.size.width, layout, window))
            .unwrap_or(None);
        if columns != wrap_width {
            let window = self.window;
            self.with_app(cx, |app, cx| app.set_diff_wrap_width(window, columns, cx));
        }
    }

    pub(crate) fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        let window = self.window;
        self.with_app(cx, |app, cx| app.dismiss_notice(window, cx));
    }

    /// Hands the focus to the commit message editor.
    pub(crate) fn focus_commit_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_focus.focus(window, cx);
    }

    /// A key typed while the commit editor has the focus. The editor consumes
    /// every key it knows, so Space in a message never reaches the quick look
    /// and the arrows never move the file column; anything it ignores stays
    /// free for the workspace.
    pub(crate) fn commit_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.field_key(keystroke, cx) else {
            return;
        };
        let id = self.window;
        let outcome = self.with_app(cx, |app, cx| app.commit_key(id, key, cx));
        // Typing in the editor is a choice against the menu it might have
        // picked from.
        if self.commit_menu_open && !matches!(outcome, Outcome::Ignored) {
            self.close_commit_menu(window, cx);
        }
        match &outcome {
            Outcome::Copied(Some(text)) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
            }
            Outcome::Escape => self.files_focus.focus(window, cx),
            _ => {}
        }
        cx.notify();
        if matches!(outcome, Outcome::Changed) {
            window.notify_text_input_changed(&self.commit_focus);
        }
        if !matches!(outcome, Outcome::Ignored) {
            cx.stop_propagation();
        }
    }

    /// Turns the next commit into an amend of `HEAD`, or back into a commit.
    pub(crate) fn toggle_amend(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.toggle_amend(id, cx));
    }

    /// Adds or drops the `Signed-off-by` line of the message.
    pub(crate) fn toggle_signoff(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.toggle_signoff(id, cx));
    }

    /// Creates the commit the pane describes.
    pub(crate) fn commit(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.commit(id, cx));
    }

    /// Clears the block that says why the last commit did not happen, and with
    /// it the message a hook proposed: dismissing the refusal declines the
    /// offer, which only makes sense beside it.
    pub(crate) fn dismiss_commit_failure(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| {
            app.dismiss_commit_failure(id, cx);
            app.dismiss_commit_draft_offer(id, cx);
        });
    }

    /// Takes the message a hook proposed for the commit it refused.
    pub(crate) fn accept_commit_draft(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.accept_commit_draft(id, cx));
    }

    /// Clears what a hook printed.
    pub(crate) fn dismiss_commit_output(&mut self, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.dismiss_commit_output(id, cx));
    }

    /// Puts an earlier message into the editor.
    pub(crate) fn use_recent_message(&mut self, index: usize, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.use_recent_message(id, index, cx));
    }

    /// Adds `author` as a co-author of the commit.
    pub(crate) fn insert_co_author(&mut self, author: &str, cx: &mut Context<Self>) {
        let id = self.window;
        self.with_app(cx, |app, cx| app.insert_co_author(id, author, cx));
    }

    /// Opens the Recent menu over the commit editor, or closes it. The editor
    /// takes the focus either way: the menu is picked with the mouse, and
    /// whatever is typed next belongs to the message.
    pub(crate) fn toggle_commit_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_menu_open = !self.commit_menu_open;
        self.commit_focus.focus(window, cx);
        cx.notify();
    }

    /// Closes the Recent menu and hands the focus back to the editor.
    pub(crate) fn close_commit_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.commit_menu_open {
            return;
        }
        self.commit_menu_open = false;
        self.commit_focus.focus(window, cx);
        cx.notify();
    }

    /// Edits the commit message of the active session through `edit`, and
    /// tells the window the text changed. `None` when no session is open. The
    /// edit came from the platform, so no key saw it: the draft is saved here.
    fn edit_commit_editor<R>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Editor) -> R,
    ) -> Option<R> {
        let id = self.window;
        let merge = self.merge_focus.is_focused(window);
        let edited = self.with_app(cx, |app, cx| {
            let session = app.window_session_mut(id)?;
            let edited = if merge {
                edit(&mut session.merge_editor_mut()?.editor)
            } else {
                edit(session.commit_editor_mut())
            };
            cx.notify();
            Some(edited)
        });
        if edited.is_some() && !merge {
            let id = self.window;
            self.with_app(cx, |app, _| app.commit_draft_changed(id));
        }
        // The platform is told about the editor it asked about.
        window.notify_text_input_changed(if merge {
            &self.merge_focus
        } else {
            &self.commit_focus
        });
        edited
    }

    /// The text editor of the active session that has the focus — the merge
    /// editor's result or the commit message — the only case the platform is
    /// asking about.
    fn focused_editor<'a>(&self, window: &Window, cx: &'a Context<Self>) -> Option<&'a Editor> {
        if self.merge_focus.is_focused(window) {
            return Some(&self.session(cx)?.merge_editor()?.editor);
        }
        if !self.commit_focus.is_focused(window) {
            return None;
        }
        Some(self.session(cx)?.commit_editor())
    }
}

/// The input method's half of the commit editor: the platform reads and
/// replaces text in UTF-16 units, the editor counts bytes, and the bridge
/// between them is the editor's own. Every call is a no-op unless the editor
/// has the focus, which is also the only case in which the platform makes one.
impl EntityInputHandler for Workspace {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        // A question, not an edit: the platform asks this between keystrokes
        // of a composition, so nothing is notified or saved.
        let editor = self.focused_editor(window, cx)?;
        let range = editor.range_from_utf16(range_utf16);
        *adjusted_range = Some(editor.range_to_utf16(range.clone()));
        Some(editor.text()[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let editor = self.focused_editor(window, cx)?;
        let (range, reversed) = match editor.selection() {
            Some((start, end)) => (start..end, editor.cursor() == start),
            None => (editor.cursor()..editor.cursor(), false),
        };
        Some(UTF16Selection {
            range: editor.range_to_utf16(range),
            reversed,
        })
    }

    fn marked_text_range(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let editor = self.focused_editor(window, cx)?;
        editor
            .marked_range()
            .map(|marked| editor.range_to_utf16(marked))
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focused_editor(window, cx).is_none() {
            return;
        }
        self.edit_commit_editor(window, cx, |editor| match range_utf16 {
            // Without a range the platform means the selection, else the caret.
            None => editor.insert(text),
            Some(range) => editor.replace_range(editor.range_from_utf16(range), text),
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focused_editor(window, cx).is_none() {
            return;
        }
        self.edit_commit_editor(window, cx, |editor| {
            let range = range_utf16.map(|range| editor.range_from_utf16(range));
            // The editor counts the selection inside the new text in
            // characters, the platform in UTF-16 units.
            let selected = new_selected_range.map(|range| char_range(new_text, range));
            editor.replace_and_mark(range, new_text, selected)
        });
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focused_editor(window, cx).is_none() {
            return;
        }
        self.edit_commit_editor(window, cx, |editor| editor.unmark());
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Where the caret was painted: the candidate window belongs there,
        // whatever range the platform asks about.
        if self.merge_focus.is_focused(_window) {
            self.merge_caret_bounds.get()
        } else {
            self.commit_caret_bounds.get()
        }
    }

    /// Click-to-caret is not part of this: the editor only takes a caret from
    /// the keyboard.
    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn text_length_utf16(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        Some(
            self.focused_editor(window, cx)?
                .text()
                .encode_utf16()
                .count(),
        )
    }
}

/// `range`, counted in UTF-16 units from the start of `text`, in the
/// characters the editor counts in; an offset inside a surrogate pair counts
/// up to the character it starts.
fn char_range(text: &str, range: Range<usize>) -> Range<usize> {
    chars_before_utf16(text, range.start)..chars_before_utf16(text, range.end)
}

/// The first line of a commit message, trimmed: what a dialog names a commit
/// by when its short id is not enough.
fn subject_of(message: &str) -> String {
    message
        .lines()
        .next()
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

/// How many characters of `text` stand before UTF-16 unit `units`.
fn chars_before_utf16(text: &str, units: usize) -> usize {
    let mut seen = 0;
    let mut chars = 0;
    for ch in text.chars() {
        if seen >= units {
            break;
        }
        seen += ch.len_utf16();
        chars += 1;
    }
    chars
}

/// The name a merge or rebase dialog fills in for the ref a menu is about:
/// the branch, the remote-tracking branch or the tag, as Git resolves it.
fn ref_name(kind: &MenuKind) -> String {
    match kind {
        MenuKind::Local { name, .. } | MenuKind::Remote { name } | MenuKind::Tag { name } => {
            name.clone()
        }
        _ => String::new(),
    }
}

/// What the menu about `full_ref` is to hold, from the session's state: a
/// local branch with its upstream and worktree, a remote-tracking branch, or
/// a tag; anything else is no menu.
fn menu_target(session: &Session, full_ref: &str) -> Option<MenuTarget> {
    let kind = if let Some(name) = full_ref.strip_prefix("refs/heads/") {
        let state = session.branch_state(name);
        MenuKind::Local {
            name: name.to_string(),
            is_current: session.current_branch() == Some(name),
            upstream: state.and_then(|state| state.upstream.clone()),
            track: state.map_or(Track::None, |state| state.track),
            worktree: state.and_then(|state| state.worktree.clone()),
        }
    } else if let Some(name) = full_ref.strip_prefix("refs/remotes/") {
        MenuKind::Remote {
            name: name.to_string(),
        }
    } else {
        let name = full_ref.strip_prefix("refs/tags/")?;
        MenuKind::Tag {
            name: name.to_string(),
        }
    };
    Some(MenuTarget {
        full_ref: full_ref.to_string(),
        kind,
    })
}

/// The tab body activates; the close button sits beside it as a sibling, so
/// clicking `×` never also activates the tab.
fn render_tab(tab: TabItem, cx: &Context<Workspace>) -> Div {
    let id = tab.id;
    let active = tab.active;
    let dirty = tab.dirty;
    let title = tab.title;
    div()
        .flex_none()
        .h(px(theme::TAB_HEIGHT))
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(5.0))
        .map(|this| {
            if active {
                this.bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
            } else {
                this.hover(|style| style.bg(theme::hover()))
            }
        })
        .child(
            div()
                .id(("tab", id.as_u64()))
                .h_full()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .pl_2()
                .pr_1()
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, _, cx| view.activate_tab(id, cx)))
                .children(dirty.then(|| {
                    div()
                        .flex_none()
                        .size(px(6.0))
                        .rounded(px(3.0))
                        .bg(theme::warning())
                }))
                .child(
                    div()
                        .max_w(px(theme::TAB_MAX_WIDTH))
                        .truncate()
                        .text_size(px(11.5))
                        .line_height(px(15.0))
                        .map(|this| {
                            if active {
                                this.font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                            } else {
                                this.text_color(theme::text_muted())
                            }
                        })
                        .child(title),
                ),
        )
        .child(theme::tab_button(
            ("close-tab", id.as_u64()),
            "×",
            cx.listener(move |view, _, _, cx| view.close_tab(id, cx)),
        ))
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_title(window, cx);
        // Reaching the end of a chain that continues asks for the next page,
        // so the list fills as the user scrolls instead of waiting for the
        // button.
        let at_end = self
            .app
            .read(cx)
            .session(self.window)
            .is_some_and(|session| session.has_more() && !session.is_paging())
            && self.scroll_handle(cx).is_scrolled_to_end() == Some(true);
        if at_end {
            self.load_more(cx);
        }
        // A window deactivated while Space was held never sees the key go up.
        if !window.is_window_active()
            && self.session(cx).is_some_and(|session| session.previewing())
        {
            self.set_previewing(false, cx);
        }
        self.sync_diff_view(window, cx);
        self.prepare_images(cx);
        // The history pane may have been shown from outside the list, leaving
        // the focus in a pane that is gone; the list takes it back.
        if std::mem::take(&mut self.list_focus_pending) {
            self.list_focus.focus(window, cx);
        }
        // The remotes dialog is about the repository of the active tab; a tab
        // switch or a closed tab ends it, with the focus back where it was.
        if self.remotes.is_some() && self.remotes_root != self.repository_root(cx) {
            self.close_remotes(window, cx);
        }
        // The push and pull dialogs are about the repository of the active
        // tab too; a switch ends them the same way, and a push still runs.
        if self.sync_repo.is_some()
            && self.sync_repo.as_ref().map(|repo| repo.root.as_path())
                != self.repository_root(cx).as_deref()
        {
            if self.push.is_some() {
                self.close_push(window, cx);
            }
            if self.pull.is_some() {
                self.close_pull(window, cx);
            }
        }
        match self.remotes_focus_pending.take() {
            Some(RemotesTarget::Field(field)) => self.remotes_focus(field).focus(window, cx),
            Some(RemotesTarget::Back) => self.remotes_refocus(window, cx, false),
            None => {}
        }
        if std::mem::take(&mut self.sync_focus_pending) && self.push.is_some() {
            self.sync_focus.focus(window, cx);
        }
        // A ref dialog that closed while the focus sat in one of its fields
        // leaves the focus nowhere drawn; it goes back to where it was before
        // the dialog opened.
        if self.ref_return.is_some()
            && !self
                .session(cx)
                .is_some_and(|session| session.ref_dialog().is_some())
            && let Some(back) = self.ref_return.take()
        {
            back.focus(window, cx);
        }
        let (sidebar, content) = {
            let app = self.app.read(cx);
            let session = app.session(self.window);
            let content = match session.filter(|session| session.snapshot().is_some()) {
                Some(session) => match session.pane {
                    Pane::History => render_history(self, session, window, cx).into_any_element(),
                    Pane::Changes => render_changes(self, session, window, cx).into_any_element(),
                    Pane::Search => render_search(self, session, window, cx).into_any_element(),
                    Pane::FileHistory => {
                        history_page::render_history_page(self, session, window, cx)
                            .into_any_element()
                    }
                    Pane::Blame => {
                        blame_view::render_blame_page(self, session, window, cx).into_any_element()
                    }
                    Pane::Stats => {
                        stats_page::render_stats_page(self, session, window, cx).into_any_element()
                    }
                },
                None => self.render_empty(cx).into_any_element(),
            };
            let sidebar = render_sidebar(self, session, window, cx);
            (sidebar, content)
        };
        let palette_open = self.palette.is_some();
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::window())
            .text_size(px(12.0))
            .line_height(px(17.0))
            .text_color(theme::text())
            .track_focus(&self.focus_handle)
            .on_action(
                cx.listener(|view, _: &OpenRepository, _, cx| view.open_repository(false, cx)),
            )
            .on_action(cx.listener(|view, _: &NewTab, _, cx| view.open_repository(true, cx)))
            .on_action(cx.listener(|view, _: &NewWindow, _, cx| view.new_window(cx)))
            .on_action(cx.listener(|view, _: &CloseTab, _, cx| view.close_active_tab(cx)))
            .on_action(cx.listener(|view, _: &ReopenTab, _, cx| view.reopen_tab(cx)))
            .on_action(cx.listener(|view, _: &PreviousTab, _, cx| view.cycle_tab(-1, cx)))
            .on_action(cx.listener(|view, _: &NextTab, _, cx| view.cycle_tab(1, cx)))
            .on_action(cx.listener(|view, _: &Refresh, _, cx| view.refresh(cx)))
            .on_action(cx.listener(|_view, _: &Quit, _window, cx| cx.quit()))
            .on_action(
                cx.listener(|view, _: &SelectPrev, window, cx| view.move_selection(-1, window, cx)),
            )
            .on_action(
                cx.listener(|view, _: &SelectNext, window, cx| view.move_selection(1, window, cx)),
            )
            // The state layer folds and unfolds alike, so both directions share
            // it; the file column folds the directory on its selected row.
            .on_action(cx.listener(|view, _: &FoldMerge, window, cx| {
                if view.files_focus().is_focused(window) {
                    view.fold_file_row(false, cx);
                } else {
                    view.toggle_fold(cx);
                }
            }))
            .on_action(cx.listener(|view, _: &UnfoldMerge, window, cx| {
                if view.files_focus().is_focused(window) {
                    view.fold_file_row(true, cx);
                } else {
                    view.toggle_fold(cx);
                }
            }))
            .on_action(cx.listener(|view, _: &FoldAll, window, cx| view.fold_all(window, cx)))
            .on_action(cx.listener(|view, _: &UnfoldAll, window, cx| view.unfold_all(window, cx)))
            .on_action(cx.listener(|view, _: &ToggleDetails, _, cx| view.toggle_details(cx)))
            .on_action(cx.listener(|view, _: &ToggleStage, _, cx| view.toggle_stage_selected(cx)))
            .on_action(cx.listener(|view, _: &GoToParent, window, cx| view.up(window, cx)))
            .on_action(cx.listener(|view, _: &HunkNext, _, cx| view.jump_hunk(true, cx)))
            .on_action(cx.listener(|view, _: &GoBack, _, cx| view.go_back(cx)))
            .on_action(cx.listener(|view, _: &GoForward, _, cx| view.go_forward(cx)))
            .on_action(cx.listener(|view, _: &SwapCompareEnds, _, cx| view.swap_ends(cx)))
            .on_action(cx.listener(|view, _: &Escape, window, cx| view.escape(window, cx)))
            // ⌘/Ctrl+P and ⌘/Ctrl+B open the palette over the workspace;
            // ⌘/Ctrl+Shift+F the search pane.
            .on_action(
                cx.listener(|view, _: &QuickLaunch, window, cx| view.open_palette(window, cx)),
            )
            .on_action(
                cx.listener(|view, _: &QuickBranch, window, cx| {
                    view.open_branch_picker(window, cx)
                }),
            )
            .on_action(cx.listener(|view, _: &ShowSearch, _, cx| view.show_pane(Pane::Search, cx)))
            .on_action(cx.listener(|view, _: &ShowStats, window, cx| view.open_stats(window, cx)))
            .on_action(cx.listener(|view, _: &BlameOlder, _, cx| view.blame_older(cx)))
            .on_action(cx.listener(|view, _: &BlameJumpNext, _, cx| view.jump_blame_block(1, cx)))
            .on_action(cx.listener(|view, _: &BlameJumpPrev, _, cx| view.jump_blame_block(-1, cx)))
            .on_action(cx.listener(|view, _: &CopyOid, _, cx| view.copy_oid(cx)))
            .on_action(cx.listener(|view, _: &CopySubject, _, cx| view.copy_subject(cx)))
            .on_action(cx.listener(|view, _: &CopyMessage, _, cx| view.copy_message(cx)))
            .on_action(cx.listener(|view, _: &CopyAuthor, _, cx| view.copy_author(cx)))
            .on_action(cx.listener(|view, _: &OpenReviewWindow, _, cx| view.open_review(cx)))
            .on_action(cx.listener(|view, _: &OpenManager, _, cx| view.open_manager(cx)))
            // ⌘/Ctrl+⇧U fetches the remote of the current branch, with ⌥ too
            // every remote; ⌘/Ctrl+⇧N clones, ⌘/Ctrl+⇧J shows the activity.
            .on_action(cx.listener(|view, _: &Fetch, _, cx| view.fetch(false, cx)))
            .on_action(cx.listener(|view, _: &FetchAll, _, cx| view.fetch(true, cx)))
            // ⌘/Ctrl+⇧L pulls and ⌘/Ctrl+⇧K pushes, both through their dialogs.
            .on_action(cx.listener(|view, _: &Pull, window, cx| view.open_pull(window, cx)))
            .on_action(cx.listener(|view, _: &Push, window, cx| {
                view.open_push(Vec::new(), None, window, cx)
            }))
            // ⌘/Ctrl+Enter and ⌘/Ctrl+⇧Enter reach these only inside the
            // message editor, where the `CommitEditor` context is bound.
            .on_action(cx.listener(|view, _: &Commit, _, cx| view.commit(cx)))
            .on_action(cx.listener(|view, _: &CommitAndPush, _, cx| view.commit_and_push(cx)))
            .on_action(cx.listener(|view, _: &Clone, _, cx| view.open_clone(cx)))
            .on_action(
                cx.listener(|view, _: &ShowRemotes, window, cx| view.open_remotes(window, cx)),
            )
            .on_action(cx.listener(|view, _: &ShowActivity, _, cx| view.toggle_activity(cx)))
            // ⌘/Ctrl+⌥R shows the reflog of HEAD; ⌘/Ctrl+⌥⇧G, -B and -K mark
            // the commit selected in the history for the bisect in progress.
            .on_action(cx.listener(|view, _: &ToggleReflog, _, cx| view.toggle_reflog(cx)))
            .on_action(
                cx.listener(|view, _: &BisectGood, _, cx| view.mark_selected(Mark::Good, cx)),
            )
            .on_action(cx.listener(|view, _: &BisectBad, _, cx| view.mark_selected(Mark::Bad, cx)))
            .on_action(
                cx.listener(|view, _: &BisectSkip, _, cx| view.mark_selected(Mark::Skip, cx)),
            )
            .on_action(cx.listener(|view, _: &CycleLayout, _, cx| view.cycle_layout(cx)))
            .on_action(cx.listener(|view, _: &Find, window, cx| view.open_find(window, cx)))
            .on_action(cx.listener(|view, _: &FindNext, _, cx| view.find_jump(true, cx)))
            .on_action(cx.listener(|view, _: &FindPrev, _, cx| view.find_jump(false, cx)))
            .on_action(cx.listener(|view, _: &StageLines, _, cx| view.stage_lines(cx)))
            .on_action(cx.listener(|view, _: &UnstageLines, _, cx| view.unstage_lines(cx)))
            .on_action(cx.listener(|view, _: &ConfirmGo, window, cx| view.confirm_go(window, cx)))
            .on_action(cx.listener(|view, _: &ExportPatch, _, cx| view.toggle_patch_menu(cx)))
            .on_action(cx.listener(|view, _: &ApplyPatch, _, cx| view.apply_patch_file(cx)))
            .on_action(cx.listener(|view, _: &PastePatch, _, cx| view.paste_patch(cx)))
            .on_action(
                cx.listener(|view, _: &CycleFocus, window, cx| view.cycle_focus(1, window, cx)),
            )
            .on_action(
                cx.listener(|view, _: &CycleFocusBack, window, cx| {
                    view.cycle_focus(-1, window, cx)
                }),
            )
            // Quick look: the details show while Space is down, whatever else
            // has the focus inside the window. The file column of the Local
            // Changes pane is the one exception: there Space stages, an action
            // the binding runs before this listener, and a stage is no preview.
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if is_space(&event.keystroke) && !view.stages_on_space(window, cx) {
                    view.set_previewing(true, cx);
                }
            }))
            .on_key_up(cx.listener(|view, event: &KeyUpEvent, _, cx| {
                if is_space(&event.keystroke) {
                    view.set_previewing(false, cx);
                }
            }))
            .on_drop(cx.listener(|view, paths: &ExternalPaths, _, cx| view.dropped(paths, cx)))
            .child(self.render_tabs(cx))
            .child(self.render_toolbar(cx))
            .children(self.render_banner(cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .child(sidebar)
                    .child(content),
            )
            .children(activity_panel::render_activity_bar(self, cx))
            // The palette goes last so it paints over everything, dimmed
            // backdrop included; a question waiting for its answer goes over
            // even the palette, and a patch waiting to be applied over that.
            .children(activity_panel::render_activity_list(self, cx))
            .children(palette_open.then(|| render_palette(self, window, cx)))
            .children(patch_dialog::render_patch_dialog(self, cx))
            .children(ref_dialog::render_ref_dialog(self, window, cx))
            .children(confirm_dialog::render_confirm(self, cx))
            .children(ref_menu::render_ref_menu(self, window, cx))
            .children(remotes_dialog::render_remotes_dialog(self, window, cx))
            .children(render_push_dialog(self, window, cx))
            .children(render_pull_dialog(self, window, cx))
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Where the next frame puts the focus for the remotes dialog: a field of its
/// form, or back where it was before the dialog opened — its list has no
/// field of its own.
enum RemotesTarget {
    Field(RemotesField),
    Back,
}

/// The repository a sync dialog is about: where Git runs, the key every tab
/// of it shares, and what the window calls it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SyncRepo {
    root: std::path::PathBuf,
    repo_key: std::path::PathBuf,
    label: String,
}

/// Why Git could not say what a push would do, in its words, sanitized like
/// everything the activity list shows; an empty output reads as the failure
/// itself.
fn plan_error(error: &PushError) -> String {
    let text = match error {
        PushError::Git(failure) if !failure.stderr.trim().is_empty() => failure.stderr.clone(),
        other => other.to_string(),
    };
    crate::activity::sanitize(&text)
}

/// The dialog's row of a remote as Git lists it.
fn row_of(remote: Remote) -> RemoteRow {
    RemoteRow {
        name: remote.name,
        fetch_url: remote.fetch_url,
        push_url: remote.push_url,
    }
}

/// The remote a write leaves selected: the renamed one, under its new name.
fn select_after(request: &RemoteRequest) -> Option<String> {
    match request {
        RemoteRequest::Rename { new, .. } => Some(new.clone()),
        _ => None,
    }
}

/// A write's answer in words, and the list read again once it landed — so the
/// dialog shows what the configuration says, not what the form asked for. A
/// write that failed leaves the list alone.
async fn write_and_reread(
    root: std::path::PathBuf,
    written: Result<(), RemoteError>,
) -> (Result<(), String>, Option<Vec<Remote>>) {
    match written {
        Err(error) => (Err(error.to_string()), None),
        Ok(()) => (Ok(()), git_io::remotes(root).await.ok()),
    }
}

/// The bare Space key, without a modifier that would make it another shortcut.
fn is_space(keystroke: &gpui::Keystroke) -> bool {
    let modifiers = &keystroke.modifiers;
    keystroke.key == "space"
        && !(modifiers.platform
            || modifiers.control
            || modifiers.alt
            || modifiers.shift
            || modifiers.function)
}
