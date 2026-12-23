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
        UnfoldAll,
        ToggleDetails,
        GoToParent,
        GoBack,
        GoForward,
        SwapCompareEnds,
        Escape,
        CopyOid,
        CopySubject,
        CopyMessage,
        CopyAuthor,
        OpenReviewWindow,
        CycleLayout,
        CycleFocus,
        CycleFocusBack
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
    // Fork folds or opens the details with ⌘D on macOS and Ctrl+Shift+D on
    // Windows; everything below follows the same split.
    #[cfg(target_os = "macos")]
    let (
        toggle_details,
        go_to_parent,
        back,
        forward,
        swap,
        copy_oid,
        copy_subject,
        copy_message,
        copy_author,
        review,
        layout,
    ) = (
        "cmd-d",
        "cmd-up",
        "cmd-[",
        "cmd-]",
        "cmd-shift-r",
        "cmd-c",
        "cmd-shift-s",
        "cmd-shift-c",
        "cmd-shift-a",
        "cmd-shift-o",
        "cmd-shift-l",
    );
    #[cfg(not(target_os = "macos"))]
    let (
        toggle_details,
        go_to_parent,
        back,
        forward,
        swap,
        copy_oid,
        copy_subject,
        copy_message,
        copy_author,
        review,
        layout,
    ) = (
        "ctrl-shift-d",
        "ctrl-up",
        "alt-left",
        "alt-right",
        "ctrl-shift-r",
        "ctrl-c",
        "ctrl-shift-s",
        "ctrl-shift-c",
        "ctrl-shift-a",
        "ctrl-shift-o",
        "ctrl-shift-l",
    );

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
        KeyBinding::new(toggle_details, ToggleDetails, None),
        KeyBinding::new(go_to_parent, GoToParent, None),
        KeyBinding::new(back, GoBack, None),
        KeyBinding::new(forward, GoForward, None),
        KeyBinding::new(swap, SwapCompareEnds, None),
        KeyBinding::new("escape", Escape, None),
        KeyBinding::new(copy_oid, CopyOid, None),
        KeyBinding::new(copy_subject, CopySubject, None),
        KeyBinding::new(copy_message, CopyMessage, None),
        KeyBinding::new(copy_author, CopyAuthor, None),
        KeyBinding::new(review, OpenReviewWindow, None),
        KeyBinding::new(layout, CycleLayout, None),
        KeyBinding::new("tab", CycleFocus, None),
        KeyBinding::new("shift-tab", CycleFocusBack, None),
    ]);
}
