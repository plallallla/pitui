//! Actions and their key bindings.

use gpui::{App, KeyBinding, NoAction, actions};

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
        ToggleStage,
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
        OpenManager,
        CycleLayout,
        CycleFocus,
        CycleFocusBack,
        Find,
        FindNext,
        FindPrev,
        HunkNext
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
        manager,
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
        "cmd-shift-m",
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
        manager,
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
        "ctrl-shift-m",
        "ctrl-shift-l",
    );
    // Fork finds in the diff with ⌘F and steps through matches with ⌘G; the
    // next hunk is ⌘↓. ⌘↑ stays "go to parent" and doubles as the previous
    // hunk while the patch has the focus.
    #[cfg(target_os = "macos")]
    let (find, find_next, find_prev, hunk_next) = ("cmd-f", "cmd-g", "cmd-shift-g", "cmd-down");
    #[cfg(not(target_os = "macos"))]
    let (find, find_next, find_prev, hunk_next) = ("ctrl-f", "f3", "shift-f3", "ctrl-down");

    let mut bindings = vec![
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
        KeyBinding::new(manager, OpenManager, None),
        KeyBinding::new(layout, CycleLayout, None),
        KeyBinding::new("tab", CycleFocus, None),
        KeyBinding::new("shift-tab", CycleFocusBack, None),
        KeyBinding::new(find, Find, None),
        KeyBinding::new(find_next, FindNext, None),
        KeyBinding::new(find_prev, FindPrev, None),
        KeyBinding::new(hunk_next, HunkNext, None),
        // Space stages or unstages the selected files where the file column of
        // the Local Changes pane has the focus — the only element that carries
        // the `FileColumn` context. Everywhere else the key stays free for the
        // quick look, which listens for it directly.
        KeyBinding::new("space", ToggleStage, Some("FileColumn")),
    ];
    // A text field edits through a key-down listener, but gpui runs the
    // bindings before any listener and a handled action keeps the key from
    // reaching it. Bound to no action inside a field, these keys fall through
    // to the field instead: same depth as the global ones, added later. Space
    // is among them because the file column's own filter field sits inside the
    // `FileColumn` context, where the key would otherwise stage; the deeper
    // `TextInput` context outranks it.
    #[cfg(target_os = "macos")]
    let field_keys: [&str; 9] = [
        "escape",
        "left",
        "right",
        "up",
        "down",
        "space",
        "cmd-c",
        "cmd-left",
        "cmd-right",
    ];
    #[cfg(not(target_os = "macos"))]
    let field_keys: [&str; 9] = [
        "escape",
        "left",
        "right",
        "up",
        "down",
        "space",
        "ctrl-c",
        "alt-left",
        "alt-right",
    ];
    bindings.extend(
        field_keys
            .into_iter()
            .map(|keys| KeyBinding::new(keys, NoAction {}, Some("TextInput"))),
    );
    cx.bind_keys(bindings);
}
