//! pitui Desktop: a read-only native Git client built on GPUI.
//!
//! The app opens windows over repositories; the first one shows the path
//! passed as the only command line argument, else the working directory.
//! Every Git call runs off the UI thread; the ones that write go through the
//! session's serial queue, one at a time.

mod activity;
mod activity_jobs;
mod activity_panel;
mod app_state;
mod bisect_dialogs;
mod blame_state;
mod blame_view;
mod changes;
mod commit_editor;
mod commit_pane;
mod config;
mod confirm;
mod confirm_dialog;
mod conflict_editor;
mod details;
mod diff_state;
mod diff_view;
mod drafts;
mod file_column;
mod file_tree;
mod fuzzy;
mod git_io;
mod history;
mod history_page;
mod history_state;
mod ignore_menu;
mod image_io;
mod image_state;
mod image_view;
mod keys;
mod manager;
mod manager_window;
mod merge_dialog;
mod merge_dialogs;
mod merge_editor;
mod merge_view;
mod operation_bar;
mod palette;
mod patch_dialog;
mod patch_menu;
mod patches;
mod pick_dialog;
mod pick_dialogs;
mod quick_launch;
mod ref_actions;
mod ref_dialog;
mod ref_menu;
mod ref_tree;
mod remote_dialogs;
mod remotes_dialog;
mod review;
mod search_page;
mod search_state;
mod selection;
mod settings;
mod sidebar;
mod state;
mod stats_page;
mod stats_state;
mod sync_dialog;
mod sync_dialogs;
mod syntax;
mod tabs;
mod text_input;
mod theme;
mod todo_dialog;
mod todo_dialogs;
mod treemap;
mod viewer;
mod watcher;
mod workspace;

use std::path::PathBuf;

use gpui::{
    App, AppContext as _, Bounds, Entity, QuitMode, TaskExt, TitlebarOptions, WindowBounds,
    WindowOptions, px, size,
};
use gpui_platform::application;

use crate::app_state::AppState;
use crate::manager::Manager;
use crate::tabs::WindowId;
use crate::workspace::Workspace;

const WINDOW_TITLE: &str = "pitui Desktop";

fn main() {
    application().run(|cx: &mut App| {
        cx.activate(true);
        cx.set_quit_mode(QuitMode::LastWindowClosed);
        keys::install(cx);

        // The repository book is read before any window opens, so the first
        // window's repository is recorded in it like every later one.
        let manager = cx.new(|_| Manager::new(config::open()));
        let app = cx.new(|_| AppState::new(manager));
        app.update(cx, |_, cx| AppState::start_auto_fetch(cx));
        open_window(&app, Some(initial_target()), cx);
    });
}

/// Opens a native window over the shared state and, when `target` is given,
/// resolves it into the window's first tab. The window's id is returned before
/// the native window is on screen, so a caller can open more in it.
pub(crate) fn open_window(
    app: &Entity<AppState>,
    target: Option<PathBuf>,
    cx: &mut App,
) -> WindowId {
    let bounds = Bounds::centered(None, size(px(1200.0), px(780.0)), cx);
    let window = app.update(cx, |app, cx| app.new_window(cx));
    let view_app = app.clone();
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(WINDOW_TITLE.into()),
                ..Default::default()
            }),
            window_min_size: Some(size(px(880.0), px(560.0))),
            app_id: Some("pitui-desktop".into()),
            focus: true,
            show: true,
            ..Default::default()
        },
        move |native, cx| {
            let view = cx.new(|cx| {
                Workspace::new(
                    view_app.clone(),
                    window,
                    native.window_handle().window_id(),
                    cx,
                )
            });
            let handle = view.read(cx).focus_handle();
            native.focus(&handle, cx);
            let closing_app = view_app.clone();
            native.on_window_should_close(cx, move |_, cx| {
                closing_app.update(cx, |app, cx| app.window_closed(window, cx));
                true
            });
            view
        },
    )
    .detach_and_log_err(cx);
    if let Some(target) = target {
        app.update(cx, |app, cx| app.open_path(window, target, false, cx));
    }
    window
}

/// The repository to open first: the first command line argument when present,
/// otherwise the current working directory.
fn initial_target() -> PathBuf {
    std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}
