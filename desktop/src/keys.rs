//! Actions and their key bindings.

use gpui::{Action, App, KeyBinding, NoAction, actions};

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
        HunkNext,
        QuickLaunch,
        QuickBranch,
        NewBranch,
        NewTag,
        ShowSearch,
        ShowStats,
        BlameOlder,
        BlameJumpNext,
        BlameJumpPrev,
        StageLines,
        UnstageLines,
        ConfirmGo,
        RemoveSearchHit,
        ExportPatch,
        ApplyPatch,
        PastePatch,
        Fetch,
        FetchAll,
        Pull,
        Push,
        Clone,
        ShowRemotes,
        ShowActivity,
        Commit,
        CommitAndPush,
        MergeSave,
        MergeNextConflict,
        MergePrevConflict,
        MergeTakeOurs,
        MergeTakeTheirs,
        MergeTakeBoth,
        ToggleReflog,
        BisectGood,
        BisectBad,
        BisectSkip
    ]
);

/// Every global binding — the action, its keys on macOS and its keys
/// everywhere else — in one table: [`install`] binds these keys and
/// [`shortcut`] labels them, so the palette never shows a key nothing is
/// bound to. The two contextual bindings, Space under `FileColumn` and Delete
/// under `SearchList`, are bound by [`install`] directly.
const BINDINGS: &[(&str, &str, &str)] = &[
    ("OpenRepository", "cmd-o", "ctrl-o"),
    ("NewTab", "cmd-t", "ctrl-t"),
    ("NewWindow", "cmd-n", "ctrl-n"),
    ("CloseTab", "cmd-w", "ctrl-w"),
    ("ReopenTab", "cmd-shift-t", "ctrl-shift-t"),
    ("PreviousTab", "cmd-shift-[", "ctrl-shift-tab"),
    ("NextTab", "cmd-shift-]", "ctrl-tab"),
    ("Refresh", "cmd-r", "ctrl-r"),
    ("Quit", "cmd-q", "ctrl-q"),
    ("SelectPrev", "up", "up"),
    ("SelectNext", "down", "down"),
    ("FoldMerge", "left", "left"),
    ("UnfoldMerge", "right", "right"),
    ("FoldAll", "cmd-shift-left", "ctrl-shift-left"),
    ("UnfoldAll", "cmd-shift-right", "ctrl-shift-right"),
    ("ToggleDetails", "cmd-d", "ctrl-shift-d"),
    ("GoToParent", "cmd-up", "ctrl-up"),
    ("GoBack", "cmd-[", "alt-left"),
    ("GoForward", "cmd-]", "alt-right"),
    ("SwapCompareEnds", "cmd-shift-r", "ctrl-shift-r"),
    ("Escape", "escape", "escape"),
    ("CopyOid", "cmd-c", "ctrl-c"),
    ("CopySubject", "cmd-shift-s", "ctrl-shift-s"),
    ("CopyMessage", "cmd-shift-c", "ctrl-shift-c"),
    ("CopyAuthor", "cmd-shift-a", "ctrl-shift-a"),
    ("OpenReviewWindow", "cmd-shift-o", "ctrl-shift-o"),
    ("OpenManager", "cmd-shift-m", "ctrl-shift-m"),
    // Fork pulls with ⌘⇧L and pushes with ⌘⇧K; the layout cycle, a project
    // supplement, moves to ⌘⌥⇧L for it, as the fetch of every remote sits.
    ("CycleLayout", "cmd-alt-shift-l", "ctrl-alt-shift-l"),
    ("Pull", "cmd-shift-l", "ctrl-shift-l"),
    ("Push", "cmd-shift-k", "ctrl-shift-k"),
    ("CycleFocus", "tab", "tab"),
    ("CycleFocusBack", "shift-tab", "shift-tab"),
    ("Find", "cmd-f", "ctrl-f"),
    ("FindNext", "cmd-g", "f3"),
    // ⌘⇧G is the new tag, as in Fork; the previous hit takes ⌘⌥G there.
    ("FindPrev", "cmd-alt-g", "shift-f3"),
    ("HunkNext", "cmd-down", "ctrl-down"),
    ("QuickLaunch", "cmd-p", "ctrl-p"),
    ("QuickBranch", "cmd-b", "ctrl-b"),
    ("NewBranch", "cmd-shift-b", "ctrl-shift-b"),
    ("NewTag", "cmd-shift-g", "ctrl-shift-g"),
    ("ShowSearch", "cmd-shift-f", "ctrl-shift-f"),
    ("StageLines", "cmd-s", "ctrl-s"),
    ("UnstageLines", "cmd-alt-s", "ctrl-alt-s"),
    ("ConfirmGo", "cmd-enter", "ctrl-enter"),
    ("ExportPatch", "cmd-shift-e", "ctrl-shift-e"),
    ("ApplyPatch", "cmd-alt-p", "ctrl-alt-p"),
    ("PastePatch", "cmd-v", "ctrl-v"),
    // Fork fetches with ⌘⇧F; here that is the commit search, so fetch takes
    // ⌘⇧U (update) and every remote ⌘⌥⇧U, where Fork's quick fetch sits.
    ("Fetch", "cmd-shift-u", "ctrl-shift-u"),
    ("FetchAll", "cmd-alt-shift-u", "ctrl-alt-shift-u"),
    ("Clone", "cmd-shift-n", "ctrl-shift-n"),
    ("ShowActivity", "cmd-shift-j", "ctrl-shift-j"),
    // The reflog of HEAD in place of the history; Fork reaches it from the
    // sidebar only, and ⌘⇧R is the compare swap here.
    ("ToggleReflog", "cmd-alt-r", "ctrl-alt-r"),
    // The bisect marks the commit selected in the history while it runs;
    // Fork reaches the marks from the commit's menu only, and ⌘G, ⌘B and ⌘K
    // are the find next, the branch picker and the push here.
    ("BisectGood", "cmd-alt-shift-g", "ctrl-alt-shift-g"),
    ("BisectBad", "cmd-alt-shift-b", "ctrl-alt-shift-b"),
    ("BisectSkip", "cmd-alt-shift-k", "ctrl-alt-shift-k"),
    // The statistics page; Fork has no shortcut for it, and ⌘⇧S copies the
    // subject here.
    ("ShowStats", "cmd-alt-shift-s", "ctrl-alt-shift-s"),
    // The blame page: "blame older" on the selected line and the jumps to
    // the next and the previous stretch of another commit; ⌘[ and ⌘] step
    // along the trail of files blamed before, as elsewhere.
    ("BlameOlder", "cmd-shift-up", "ctrl-shift-up"),
    ("BlameJumpNext", "alt-down", "alt-down"),
    ("BlameJumpPrev", "alt-up", "alt-up"),
];

/// The merge editor's own bindings — ⌘/Ctrl+S saves and resolves,
/// ⌘/Ctrl+↓ and ⌘/Ctrl+↑ move between conflicts, ⌘/Ctrl+1, -2 and -3 take
/// ours, theirs or both for the selected conflict — bound under the
/// `MergeEditor` context only. The keys repeat global ones on purpose: the
/// deeper context outranks the global save, the hunk step and the parent step
/// of the same names, and only inside the editor, where they mean the merge.
const MERGE_EDITOR_BINDINGS: &[(&str, &str, &str)] = &[
    ("MergeSave", "cmd-s", "ctrl-s"),
    ("MergeNextConflict", "cmd-down", "ctrl-down"),
    ("MergePrevConflict", "cmd-up", "ctrl-up"),
    ("MergeTakeOurs", "cmd-1", "ctrl-1"),
    ("MergeTakeTheirs", "cmd-2", "ctrl-2"),
    ("MergeTakeBoth", "cmd-3", "ctrl-3"),
];

/// The keys of the two contextual commit bindings on this platform: ⌘/Ctrl+Enter
/// commits, ⌘/Ctrl+⇧Enter commits and pushes. Kept apart from [`BINDINGS`],
/// as the global ⌘/Ctrl+Enter answers a confirmation.
fn commit_keys(action: &str) -> &'static str {
    let macos = cfg!(target_os = "macos");
    match action {
        "Commit" if macos => "cmd-enter",
        "Commit" => "ctrl-enter",
        "CommitAndPush" if macos => "cmd-shift-enter",
        _ => "ctrl-shift-enter",
    }
}

/// The keys `action` of a table is bound to on this platform; `""` for a name
/// the table does not hold, which binds nothing.
fn contextual(table: &[(&'static str, &'static str, &'static str)], action: &str) -> &'static str {
    table
        .iter()
        .find(|(name, ..)| *name == action)
        .map(|(_, macos, other)| {
            if cfg!(target_os = "macos") {
                *macos
            } else {
                *other
            }
        })
        .unwrap_or("")
}

/// The keys `action` of [`BINDINGS`] is bound to on this platform.
fn keys(action: &str) -> &'static str {
    contextual(BINDINGS, action)
}

/// The keys bound to the action under the `MergeEditor` context, and only
/// when the table holds them: a missing row binds nothing, where an empty
/// keystroke string would not parse.
fn bound(keys: &'static str, action: impl Action) -> Option<KeyBinding> {
    (!keys.is_empty()).then(|| KeyBinding::new(keys, action, Some("MergeEditor")))
}

/// `cmd` on macOS and `ctrl` elsewhere, bound globally so the workspace root
/// only has to stay focused.
pub fn install(cx: &mut App) {
    let mut bindings = vec![
        KeyBinding::new(keys("OpenRepository"), OpenRepository, None),
        KeyBinding::new(keys("NewTab"), NewTab, None),
        KeyBinding::new(keys("NewWindow"), NewWindow, None),
        KeyBinding::new(keys("CloseTab"), CloseTab, None),
        KeyBinding::new(keys("ReopenTab"), ReopenTab, None),
        KeyBinding::new(keys("PreviousTab"), PreviousTab, None),
        KeyBinding::new(keys("NextTab"), NextTab, None),
        KeyBinding::new(keys("Refresh"), Refresh, None),
        KeyBinding::new(keys("Quit"), Quit, None),
        KeyBinding::new(keys("SelectPrev"), SelectPrev, None),
        KeyBinding::new(keys("SelectNext"), SelectNext, None),
        KeyBinding::new(keys("FoldMerge"), FoldMerge, None),
        KeyBinding::new(keys("UnfoldMerge"), UnfoldMerge, None),
        KeyBinding::new(keys("FoldAll"), FoldAll, None),
        KeyBinding::new(keys("UnfoldAll"), UnfoldAll, None),
        KeyBinding::new(keys("ToggleDetails"), ToggleDetails, None),
        KeyBinding::new(keys("GoToParent"), GoToParent, None),
        KeyBinding::new(keys("GoBack"), GoBack, None),
        KeyBinding::new(keys("GoForward"), GoForward, None),
        KeyBinding::new(keys("SwapCompareEnds"), SwapCompareEnds, None),
        KeyBinding::new(keys("Escape"), Escape, None),
        KeyBinding::new(keys("CopyOid"), CopyOid, None),
        KeyBinding::new(keys("CopySubject"), CopySubject, None),
        KeyBinding::new(keys("CopyMessage"), CopyMessage, None),
        KeyBinding::new(keys("CopyAuthor"), CopyAuthor, None),
        KeyBinding::new(keys("OpenReviewWindow"), OpenReviewWindow, None),
        KeyBinding::new(keys("OpenManager"), OpenManager, None),
        KeyBinding::new(keys("CycleLayout"), CycleLayout, None),
        KeyBinding::new(keys("CycleFocus"), CycleFocus, None),
        KeyBinding::new(keys("CycleFocusBack"), CycleFocusBack, None),
        KeyBinding::new(keys("Find"), Find, None),
        KeyBinding::new(keys("FindNext"), FindNext, None),
        KeyBinding::new(keys("FindPrev"), FindPrev, None),
        KeyBinding::new(keys("HunkNext"), HunkNext, None),
        KeyBinding::new(keys("QuickLaunch"), QuickLaunch, None),
        KeyBinding::new(keys("QuickBranch"), QuickBranch, None),
        KeyBinding::new(keys("NewBranch"), NewBranch, None),
        KeyBinding::new(keys("NewTag"), NewTag, None),
        KeyBinding::new(keys("ShowSearch"), ShowSearch, None),
        KeyBinding::new(keys("StageLines"), StageLines, None),
        KeyBinding::new(keys("UnstageLines"), UnstageLines, None),
        KeyBinding::new(keys("ConfirmGo"), ConfirmGo, None),
        KeyBinding::new(keys("ExportPatch"), ExportPatch, None),
        KeyBinding::new(keys("ApplyPatch"), ApplyPatch, None),
        KeyBinding::new(keys("PastePatch"), PastePatch, None),
        KeyBinding::new(keys("Fetch"), Fetch, None),
        KeyBinding::new(keys("FetchAll"), FetchAll, None),
        KeyBinding::new(keys("Pull"), Pull, None),
        KeyBinding::new(keys("Push"), Push, None),
        KeyBinding::new(keys("Clone"), Clone, None),
        KeyBinding::new(keys("ShowActivity"), ShowActivity, None),
        KeyBinding::new(keys("ToggleReflog"), ToggleReflog, None),
        KeyBinding::new(keys("BisectGood"), BisectGood, None),
        KeyBinding::new(keys("BisectBad"), BisectBad, None),
        KeyBinding::new(keys("BisectSkip"), BisectSkip, None),
        // Space stages or unstages the selected files where the file column of
        // the Local Changes pane has the focus — the only element that carries
        // the `FileColumn` context. Everywhere else the key stays free for the
        // quick look, which listens for it directly.
        KeyBinding::new("space", ToggleStage, Some("FileColumn")),
        // Delete removes the selected hit from the results list, and only
        // there: the `SearchList` context is the list's alone.
        KeyBinding::new("delete", RemoveSearchHit, Some("SearchList")),
        // ⌘/Ctrl+Enter commits from the message editor and ⌘/Ctrl+⇧Enter
        // commits and pushes; only there, where the message is — the
        // `CommitEditor` context is the editor's own.
        KeyBinding::new(commit_keys("Commit"), Commit, Some("CommitEditor")),
        KeyBinding::new(
            commit_keys("CommitAndPush"),
            CommitAndPush,
            Some("CommitEditor"),
        ),
    ];
    // The merge editor's keys are bound where its element carries the
    // `MergeEditor` context and nowhere else, so they may repeat the global
    // ones: the deeper context outranks the global save, the hunk step and
    // the parent step of the same keys, and only inside the editor.
    bindings.extend(
        [
            bound(contextual(MERGE_EDITOR_BINDINGS, "MergeSave"), MergeSave),
            bound(
                contextual(MERGE_EDITOR_BINDINGS, "MergeNextConflict"),
                MergeNextConflict,
            ),
            bound(
                contextual(MERGE_EDITOR_BINDINGS, "MergePrevConflict"),
                MergePrevConflict,
            ),
            bound(
                contextual(MERGE_EDITOR_BINDINGS, "MergeTakeOurs"),
                MergeTakeOurs,
            ),
            bound(
                contextual(MERGE_EDITOR_BINDINGS, "MergeTakeTheirs"),
                MergeTakeTheirs,
            ),
            bound(
                contextual(MERGE_EDITOR_BINDINGS, "MergeTakeBoth"),
                MergeTakeBoth,
            ),
        ]
        .into_iter()
        .flatten(),
    );
    // A text field edits through a key-down listener, but gpui runs the
    // bindings before any listener and a handled action keeps the key from
    // reaching it. Bound to no action inside a field, these keys fall through
    // to the field instead: same depth as the global ones, added later. Space
    // is among them because the file column's own filter field sits inside the
    // `FileColumn` context, where the key would otherwise stage; the deeper
    // `TextInput` context outranks it. Delete is among them for the same
    // reason, for the search form beside the results list, and so is the
    // paste shortcut: in a field it always inserts text, and only outside one
    // does it offer the clipboard as a patch.
    #[cfg(target_os = "macos")]
    let field_keys: [&str; 11] = [
        "escape",
        "left",
        "right",
        "up",
        "down",
        "space",
        "delete",
        "cmd-c",
        "cmd-left",
        "cmd-right",
        "cmd-v",
    ];
    #[cfg(not(target_os = "macos"))]
    let field_keys: [&str; 11] = [
        "escape",
        "left",
        "right",
        "up",
        "down",
        "space",
        "delete",
        "ctrl-c",
        "alt-left",
        "alt-right",
        "ctrl-v",
    ];
    bindings.extend(
        field_keys
            .into_iter()
            .map(|keys| KeyBinding::new(keys, NoAction {}, Some("TextInput"))),
    );
    // Tab steps through the fields of the search form and reaches nothing in
    // the palette, instead of cycling the focus out of either. The context of
    // the form and of the panel outranks the global binding; the fields
    // inside still carry `TextInput` and read the key themselves.
    for keys in ["tab", "shift-tab"] {
        bindings.push(KeyBinding::new(keys, NoAction {}, Some("SearchForm")));
        bindings.push(KeyBinding::new(keys, NoAction {}, Some("Palette")));
    }
    cx.bind_keys(bindings);
}

/// The label of the keys `action` is bound to on this platform, as the palette
/// shows it, or `None` for an action without a global shortcut.
pub fn shortcut(action: &str) -> Option<String> {
    let bound = keys(action);
    (!bound.is_empty()).then(|| label(bound))
}

/// `keys` as a label: the macOS glyphs run together (`⌘⇧O`, `⌘[`), and
/// elsewhere the names are capitalized and joined with `+` (`Ctrl+Shift+O`).
fn label(keys: &str) -> String {
    let macos = cfg!(target_os = "macos");
    keys.split('-')
        .map(|part| {
            match part {
                "cmd" if macos => "⌘",
                "cmd" => "Cmd",
                "shift" if macos => "⇧",
                "shift" => "Shift",
                "alt" if macos => "⌥",
                "alt" => "Alt",
                "ctrl" if macos => "⌃",
                "ctrl" => "Ctrl",
                "up" if macos => "↑",
                "down" if macos => "↓",
                "left" if macos => "←",
                "right" if macos => "→",
                "tab" if macos => "⇥",
                "up" => "Up",
                "down" => "Down",
                "left" => "Left",
                "right" => "Right",
                "escape" => "Esc",
                other => return other.to_uppercase(),
            }
            .to_owned()
        })
        .collect::<Vec<_>>()
        .join(if macos { "" } else { "+" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_palette_action_has_a_shortcut_or_is_reached_without_one() {
        // The two panes the sidebar already lists, the remotes the toolbar's
        // button opens, the conflicts the strip's count opens, and the merge,
        // rebase, cherry-pick, revert and reset dialogs that open from the
        // menus as in Fork, without a key: Fork gives none of them one.
        let global_less = [
            "AllCommits",
            "LocalChanges",
            "ShowRemotes",
            "ShowConflicts",
            "Merge",
            "Rebase",
            "InteractiveRebase",
            "CherryPick",
            "Revert",
            "Reset",
            "BisectStart",
        ];
        for (action, ..) in crate::palette::ACTIONS {
            let listed = global_less.contains(action);
            assert!(
                shortcut(action).is_some() || listed,
                "{action} has no shortcut and is not listed as one without"
            );
        }
    }

    #[test]
    fn the_labels_come_from_the_bound_keys() {
        if cfg!(target_os = "macos") {
            assert_eq!(shortcut("ShowSearch").as_deref(), Some("⌘⇧F"));
            assert_eq!(shortcut("GoBack").as_deref(), Some("⌘["));
            // Review is ⌘⇧O and the manager ⌘⇧M, as `install` binds them.
            assert_eq!(shortcut("OpenReviewWindow").as_deref(), Some("⌘⇧O"));
            assert_eq!(shortcut("OpenManager").as_deref(), Some("⌘⇧M"));
            assert_eq!(shortcut("FoldAll").as_deref(), Some("⌘⇧←"));
            // Fetch is not Fork's ⌘⇧F here: the search has it.
            assert_eq!(shortcut("Fetch").as_deref(), Some("⌘⇧U"));
            assert_eq!(shortcut("FetchAll").as_deref(), Some("⌘⌥⇧U"));
            assert_eq!(shortcut("Clone").as_deref(), Some("⌘⇧N"));
            assert_eq!(shortcut("ShowActivity").as_deref(), Some("⌘⇧J"));
            // Pull and push are Fork's; the layout cycle moved for them.
            assert_eq!(shortcut("Pull").as_deref(), Some("⌘⇧L"));
            assert_eq!(shortcut("Push").as_deref(), Some("⌘⇧K"));
            assert_eq!(shortcut("CycleLayout").as_deref(), Some("⌘⌥⇧L"));
            assert_eq!(shortcut("ToggleReflog").as_deref(), Some("⌘⌥R"));
            assert_eq!(shortcut("BisectGood").as_deref(), Some("⌘⌥⇧G"));
            assert_eq!(shortcut("BisectBad").as_deref(), Some("⌘⌥⇧B"));
            assert_eq!(shortcut("BisectSkip").as_deref(), Some("⌘⌥⇧K"));
            assert_eq!(commit_keys("Commit"), "cmd-enter");
            assert_eq!(commit_keys("CommitAndPush"), "cmd-shift-enter");
        } else {
            assert_eq!(shortcut("ShowSearch").as_deref(), Some("Ctrl+Shift+F"));
            assert_eq!(shortcut("GoBack").as_deref(), Some("Alt+Left"));
            assert_eq!(
                shortcut("OpenReviewWindow").as_deref(),
                Some("Ctrl+Shift+O")
            );
            assert_eq!(shortcut("OpenManager").as_deref(), Some("Ctrl+Shift+M"));
            assert_eq!(shortcut("Fetch").as_deref(), Some("Ctrl+Shift+U"));
            assert_eq!(shortcut("FetchAll").as_deref(), Some("Ctrl+Alt+Shift+U"));
            assert_eq!(shortcut("ShowActivity").as_deref(), Some("Ctrl+Shift+J"));
            assert_eq!(shortcut("Pull").as_deref(), Some("Ctrl+Shift+L"));
            assert_eq!(shortcut("Push").as_deref(), Some("Ctrl+Shift+K"));
            assert_eq!(shortcut("CycleLayout").as_deref(), Some("Ctrl+Alt+Shift+L"));
            assert_eq!(shortcut("ToggleReflog").as_deref(), Some("Ctrl+Alt+R"));
            assert_eq!(shortcut("BisectGood").as_deref(), Some("Ctrl+Alt+Shift+G"));
            assert_eq!(shortcut("BisectBad").as_deref(), Some("Ctrl+Alt+Shift+B"));
            assert_eq!(shortcut("BisectSkip").as_deref(), Some("Ctrl+Alt+Shift+K"));
            assert_eq!(commit_keys("Commit"), "ctrl-enter");
            assert_eq!(commit_keys("CommitAndPush"), "ctrl-shift-enter");
        }
        assert_eq!(shortcut("Nope"), None);
        assert_eq!(shortcut("AllCommits"), None);
        // Merge and rebase open from the branch menus without a key, as the
        // pick, the revert and the reset do from the commit menu.
        assert_eq!(shortcut("Merge"), None);
        assert_eq!(shortcut("Rebase"), None);
        assert_eq!(shortcut("CherryPick"), None);
        assert_eq!(shortcut("Revert"), None);
        assert_eq!(shortcut("Reset"), None);
        // The interactive rebase opens from the commit's menu as the pick
        // does; the bisect marks have keys of their own.
        assert_eq!(shortcut("InteractiveRebase"), None);
        assert_eq!(shortcut("BisectStart"), None);
    }

    #[test]
    fn no_two_actions_share_a_shortcut() {
        // The merge editor's keys repeat some of the global ones on purpose,
        // its deeper context outranking them there, so the tables are checked
        // apart.
        for (table, what) in [
            (BINDINGS, "action"),
            (MERGE_EDITOR_BINDINGS, "merge editor action"),
        ] {
            for platform in ["macOS", "Windows"] {
                let mut seen: Vec<&str> = table
                    .iter()
                    .map(|(_, macos, other)| if platform == "macOS" { *macos } else { *other })
                    .collect();
                seen.sort_unstable();
                let before = seen.len();
                seen.dedup();
                assert_eq!(seen.len(), before, "{platform} binds one key to two {what}");
            }
        }
    }

    #[test]
    fn the_merge_editor_binds_its_own_keys_under_its_context() {
        if cfg!(target_os = "macos") {
            assert_eq!(contextual(MERGE_EDITOR_BINDINGS, "MergeSave"), "cmd-s");
            assert_eq!(
                contextual(MERGE_EDITOR_BINDINGS, "MergeNextConflict"),
                "cmd-down"
            );
            assert_eq!(
                contextual(MERGE_EDITOR_BINDINGS, "MergePrevConflict"),
                "cmd-up"
            );
            assert_eq!(contextual(MERGE_EDITOR_BINDINGS, "MergeTakeOurs"), "cmd-1");
            assert_eq!(
                contextual(MERGE_EDITOR_BINDINGS, "MergeTakeTheirs"),
                "cmd-2"
            );
            assert_eq!(contextual(MERGE_EDITOR_BINDINGS, "MergeTakeBoth"), "cmd-3");
        } else {
            assert_eq!(contextual(MERGE_EDITOR_BINDINGS, "MergeSave"), "ctrl-s");
            assert_eq!(
                contextual(MERGE_EDITOR_BINDINGS, "MergeNextConflict"),
                "ctrl-down"
            );
            assert_eq!(
                contextual(MERGE_EDITOR_BINDINGS, "MergePrevConflict"),
                "ctrl-up"
            );
            assert_eq!(contextual(MERGE_EDITOR_BINDINGS, "MergeTakeOurs"), "ctrl-1");
            assert_eq!(
                contextual(MERGE_EDITOR_BINDINGS, "MergeTakeTheirs"),
                "ctrl-2"
            );
            assert_eq!(contextual(MERGE_EDITOR_BINDINGS, "MergeTakeBoth"), "ctrl-3");
        }
        // A name the table does not hold binds nothing, and the merge actions
        // are not among the globals either.
        assert_eq!(contextual(MERGE_EDITOR_BINDINGS, "StageLines"), "");
        assert_eq!(keys("MergeSave"), "");
        // A missing row binds nothing; a held one binds under the context.
        assert!(bound("", MergeSave).is_none());
        assert!(bound("cmd-s", MergeSave).is_some());
    }
}
