//! pitui Desktop: a read-only native Git client built on GPUI.
//!
//! The app opens a single window over one repository. A repository path may be
//! passed as the only command line argument; otherwise the working directory is
//! used. Every Git call runs off the UI thread and never writes.

mod changes;
mod git_io;
mod history;
mod keys;
mod sidebar;
mod state;
mod tabs;
mod theme;
mod workspace;

use std::path::PathBuf;

use gpui::{
    App, AppContext as _, Bounds, QuitMode, TaskExt, TitlebarOptions, WindowBounds, WindowOptions,
    px, size,
};
use gpui_platform::application;

use crate::workspace::Workspace;

const WINDOW_TITLE: &str = "pitui Desktop";

fn main() {
    application().run(|cx: &mut App| {
        cx.activate(true);
        cx.set_quit_mode(QuitMode::LastWindowClosed);
        keys::install(cx);

        let bounds = Bounds::centered(None, size(px(1200.0), px(780.0)), cx);
        let target = initial_target();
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
            move |window, cx| {
                let view = cx.new(|cx| Workspace::new(target.clone(), cx));
                let handle = view.read(cx).focus_handle();
                window.focus(&handle, cx);
                view
            },
        )
        .detach_and_log_err(cx);
    });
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
