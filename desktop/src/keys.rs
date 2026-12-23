//! Actions and their key bindings.

use gpui::{App, KeyBinding, actions};

actions!(
    pitui,
    [
        OpenRepository,
        NewTab,
        NewWindow,
        CloseTab,
        ReopenTab,
        PreviousTab,
        NextTab,
        Refresh,
        Quit,
        SelectPrev,
        SelectNext,
        FoldMerge,
        UnfoldMerge,
        FoldAll,
        UnfoldAll
    ]
);

/// `cmd` on macOS and `ctrl` elsewhere, bound globally so the workspace root
/// only has to stay focused.
pub fn install(cx: &mut App) {
    #[cfg(target_os = "macos")]
    let (open, new_tab, new_window, close_tab, reopen, previous, next, refresh, quit) = (
        "cmd-o",
        "cmd-t",
        "cmd-n",
        "cmd-w",
        "cmd-shift-t",
        "cmd-shift-[",
        "cmd-shift-]",
        "cmd-r",
        "cmd-q",
    );
    #[cfg(not(target_os = "macos"))]
    let (open, new_tab, new_window, close_tab, reopen, previous, next, refresh, quit) = (
        "ctrl-o",
        "ctrl-t",
        "ctrl-n",
        "ctrl-w",
        "ctrl-shift-t",
        "ctrl-shift-tab",
        "ctrl-tab",
        "ctrl-r",
        "ctrl-q",
    );
    #[cfg(target_os = "macos")]
    let (fold_all, unfold_all) = ("cmd-shift-left", "cmd-shift-right");
    #[cfg(not(target_os = "macos"))]
    let (fold_all, unfold_all) = ("ctrl-shift-left", "ctrl-shift-right");

    cx.bind_keys([
        KeyBinding::new(open, OpenRepository, None),
        KeyBinding::new(new_tab, NewTab, None),
        KeyBinding::new(new_window, NewWindow, None),
        KeyBinding::new(close_tab, CloseTab, None),
        KeyBinding::new(reopen, ReopenTab, None),
        KeyBinding::new(previous, PreviousTab, None),
        KeyBinding::new(next, NextTab, None),
        KeyBinding::new(refresh, Refresh, None),
        KeyBinding::new(quit, Quit, None),
        KeyBinding::new("up", SelectPrev, None),
        KeyBinding::new("down", SelectNext, None),
        KeyBinding::new("left", FoldMerge, None),
        KeyBinding::new("right", UnfoldMerge, None),
        KeyBinding::new(fold_all, FoldAll, None),
        KeyBinding::new(unfold_all, UnfoldAll, None),
    ]);
}
