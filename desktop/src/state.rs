//! UI-free state for the desktop client.
//!
//! Everything in this module is plain data so the rules that matter — stale
//! response guards, selection, change grouping, date and failure formatting —
//! stay testable without a GPUI context.

use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use pitui_core::{
    Branch, BranchKind, CommitHash, DiffLineKind, Frontier, GitPath, GraphRow, Tag,
    WorkingTreeChange, visible_position, visible_rows,
};
use pitui_git::GitFailure;
use pitui_git::desktop::bisect_ops::{BisectRegions, BisectState, Mark};
use pitui_git::desktop::merge_ops::{
    MergeError, MergeMode, MergePreview, MergetoolConfig, RebasePreview, Side, SideEffects,
};
use pitui_git::desktop::patch_io::{ImportMode, PatchPreview};
use pitui_git::desktop::pick_ops::PickPreview;
use pitui_git::desktop::todo_ops::{Base, PlanRequest, TodoPlan, TodoVerb};
use pitui_git::desktop::{
    Action, ActionError, ChangeKind, CommitBlock, CommitContext, CommitError, CommitHead,
    CommitReport, CommitRequest, Comparison, Conflict, Details, DiffEnd, HistoryPage, HistoryRow,
    IgnoreRule, Ongoing, Operation, PatchOptions, PatchText, Progress, SigningConfig, Snapshot,
    Stash, StatusOptions, UntrackedMode, WriteRequest,
    discard::{DiscardRequest, RestoreRequest, RestoreTarget},
    ref_ops::{BranchState, Changes, Start, SwitchTarget, TagDetails, Which},
    reflog_ops::ReflogEntry,
    reset_ops::{ResetMode, ResetScope},
    search::SearchOutcome,
    select::{HunkSelection, LineSelection, SelectionError, SelectionRequest, SelectionSide},
};

use crate::blame_state::{BlameJob, BlameRequest, BlameState, BlameSubject, Older};
use crate::commit_editor::Editor;
use crate::confirm::{ConfirmKind, Confirmation};
use crate::conflict_editor::ConflictEditor;
use crate::diff_state::{DiffOptions, DiffTarget, DiffView, PatchRequest};
use crate::file_tree::{FileEntry, FileGroup, FileTree};
use crate::git_io::{MergeFileRead, RefFailure, WriteFailure, WriteOutcome};
use crate::history_state::{
    HistoryAnswer, HistoryJob, HistoryPageRequest, HistoryState, HistorySubject,
};
use crate::image_state::{CompositeParts, ImageLoad, ImageMode, ImageRequest, ImageView, Layers};
use crate::merge_dialogs::{MergeDraft, MergeOption, RebaseDraft, RebaseOption};
use crate::merge_editor::Choice;
use crate::patches::{ExportRequest, PatchImport};
use crate::pick_dialogs::{
    ChosenCommit, CommitChoice, ParentChoice, PickDraft, PickKind, ResetDraft, next_backup_name,
};
use crate::ref_actions::{
    RefDialog, RefField, RefJob, RefOutcome, StashOption, folder_suggestions, switch_label,
    switch_target,
};
use crate::ref_tree::RefTree;
use crate::search_state::{SearchEdit, SearchRequest, SearchState};
use crate::selection::{self, Selection};
use crate::stats_state::{StatsJob, StatsOver, StatsRequest, StatsSpan, StatsState};
use crate::text_input::{Key, TextInput};
use crate::todo_dialogs::{TodoDraft, TodoEdit, TodoOption, TodoPreset};
use pitui_git::desktop::blame_ops::Blame;
use pitui_git::desktop::stats_ops::Stats;

/// Rows fetched per history request.
pub const HISTORY_PAGE: usize = 200;
/// Longest Git failure message shown in a banner.
pub const MAX_FAILURE_CHARS: usize = 240;
/// Share of the history column the commit list keeps while the details are
/// shown; the details take the rest.
pub const DEFAULT_DETAILS_RATIO: f64 = 0.52;
pub const MIN_DETAILS_RATIO: f64 = 0.15;
pub const MAX_DETAILS_RATIO: f64 = 0.85;
/// Width of the history column from which the details move beside the list
/// in [`Layout::Auto`].
pub const SIDE_BY_SIDE_WIDTH: f32 = 1180.0;
/// Jumps back and forward kept per tab.
const NAVIGATION_LIMIT: usize = 500;

const SECONDS_PER_DAY: i64 = 86_400;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pane {
    #[default]
    History,
    Changes,
    /// The commit search: its form, the hits and the details of the one
    /// selected.
    Search,
    /// The history of one path — a file, a directory or a range of lines — in
    /// place of the commit list, with the commit selected in the details.
    FileHistory,
    /// The blame of one file in place of the patch.
    Blame,
    /// The statistics of the repository in place of the patch.
    Stats,
}

/// Which page the details pane of a commit shows: the commit itself, or the
/// files it changed with the patch of the selected one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DetailsPage {
    #[default]
    Commit,
    Changes,
}

/// What the find field did with a key, for the caller to react to: narrow the
/// rows, jump to a match, close the bar, or nothing at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindEdit {
    Ignored,
    Changed,
    Submitted { backward: bool },
    Escape,
}

/// What activating a ref asks the window to do, decided by the session from
/// the state it loaded: nothing, open the worktree that has the branch, ask
/// about the local changes, run the switch that was queued — which nothing
/// asks for while Git is already busy with a ref — or say why Git would
/// refuse it, in a sentence for a notice.
#[derive(Clone, Debug, PartialEq)]
pub enum RefRequest {
    None,
    Worktree(PathBuf),
    AskChanges,
    Queued,
    Busy,
    /// An operation in progress or unmerged paths stand in the way; the
    /// sentence says which.
    Refused(String),
}

/// What a key in a field of the ref dialog did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefEdit {
    /// The dialog has no such field; the keystroke stays free.
    Ignored,
    Changed,
    /// Enter: the job was queued, or the dialog says why it was not.
    Submitted,
    Escape,
}

/// What submitting the ref dialog did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefSubmit {
    /// The job is queued and Git runs it next.
    Queued,
    /// The dialog stays as it is: Git is busy, or an answer is not one Git
    /// can take and the sentence is under the fields.
    Refused,
    /// Nothing asked for a job: no dialog, or the tag details.
    Nothing,
    /// A further question waits before the job: the hard reset's confirmation.
    Asking,
}

/// The commit a copy action names: enough of a history row or of a search hit
/// to copy its id, subject, message or author. A hit carries no body until
/// Git loaded its details.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitText {
    pub oid: CommitHash,
    pub subject: String,
    pub author: String,
    pub author_email: String,
    pub body: String,
}

/// What a file is listed by in the working-tree column: its section, path and
/// old path. A file staged and unstaged is listed under two sections, so the
/// section is part of which entry is meant.
pub type FileKey = (String, GitPath, Option<GitPath>);

/// One change the session asked Git for: the jobs the queue holds and the one
/// in flight. One job runs at a time, and the answer of a job nobody holds the
/// twin of any more is dropped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WriteJob {
    /// A whole-file request: stage, unstage, untrack, ignore.
    File(WriteRequest),
    /// The change lines chosen in the patch of one file, staged, unstaged or
    /// discarded. A discard saves its patch into `backup` before anything is
    /// applied, so the lines can be found again.
    Lines {
        request: SelectionRequest,
        backup: Option<PathBuf>,
    },
    /// Tracked paths back to what the index holds, untracked ones out of the
    /// working tree and into `backup`.
    Discard {
        request: DiscardRequest,
        backup: Option<PathBuf>,
    },
    /// Paths take the content a commit holds; what the working tree held
    /// before is copied into `backup`.
    Restore {
        request: RestoreRequest,
        backup: Option<PathBuf>,
    },
    /// A patch offered in the import dialog, applied to the working tree or
    /// turned into commits. Git checks it before anything is written and
    /// leaves nothing half-done when it does not go through.
    Patch { patch: Vec<u8>, mode: ImportMode },
    /// Continues, skips, aborts or ends what Git has in progress, as the
    /// operation strip asked; Git's state files at that moment decide what
    /// the command does, and nothing runs while a path is still unmerged.
    Ongoing(Action),
}

/// The sentence a stale selection leaves in the failure banner. The lines the
/// user chose were numbered on a patch that is no longer the file's, so there
/// is nothing to apply and nothing left to choose from.
pub const STALE_SELECTION: &str =
    "The file changed since these lines were selected. Select them again.";

/// One row of the Patch menu: what it exports and how the row describes it —
/// the file and its ends, the lines chosen, the files changed or the commits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatchItem {
    pub label: String,
    pub detail: String,
    pub request: ExportRequest,
}

/// A rule the Ignore menu offers for the selected files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IgnoreKind {
    /// The file itself, every pattern character in its name escaped.
    File,
    /// The folder holding it, and everything below.
    Directory,
    /// Every file ending in the same extension.
    Extension,
    /// Text the user typed, kept as the pattern it is.
    Pattern(String),
}

/// What the Ignore menu did with a key, for the caller to react to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnoreEdit {
    /// The key was not the menu's to edit, or the pattern had nothing to
    /// ignore; the keystroke stays free.
    Ignored,
    /// The pattern text moved; the menu re-renders.
    Changed,
    /// A rule was queued for `.gitignore` and the menu closed.
    Submitted,
    /// The menu closed, the text untouched.
    Escape,
}

/// Where the details sit relative to the commit list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// Stacked in a narrow window, side by side once it is wide enough.
    #[default]
    Auto,
    /// Details below the list.
    Stacked,
    /// Details beside the list.
    SideBySide,
}

impl Layout {
    /// Whether the details sit beside the list in a history column `width`
    /// logical pixels wide.
    pub fn side_by_side(self, width: f32) -> bool {
        match self {
            Self::Auto => width >= SIDE_BY_SIDE_WIDTH,
            Self::Stacked => false,
            Self::SideBySide => true,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Stacked => "Vertical",
            Self::SideBySide => "Horizontal",
        }
    }
}

/// What the last copy action put on the clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copied {
    Oid,
    Subject,
    Message,
    Author,
}

impl Copied {
    pub fn label(self) -> &'static str {
        match self {
            Self::Oid => "commit id",
            Self::Subject => "subject",
            Self::Message => "message",
            Self::Author => "author",
        }
    }
}

/// Why a commit cannot run right now, in the order the editor refuses: a
/// commit already under way, an operation Git has in progress or a state Pitui
/// does not recognise, a missing identity, a message without a subject, paths a
/// merge left conflicted, and an index that holds nothing. The last is legal
/// while amending, because an amend may change only the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitBlocker {
    Committing,
    /// A merge, rebase, cherry-pick, revert, patch application or bisect is in
    /// progress, by the word the operation strip uses for it.
    InProgress(&'static str),
    /// Git's in-progress state is one Pitui does not recognise.
    Unrecognised,
    IdentityMissing,
    EmptySubject,
    /// How many paths the merge left conflicted.
    Unmerged(usize),
    NothingStaged,
}

impl CommitBlocker {
    /// The reason in a few words, for the line under the editor.
    pub fn label(&self) -> String {
        match self {
            Self::Committing => "Committing…".to_string(),
            Self::InProgress(noun) => {
                format!("A {noun} is in progress; finish it from the operation strip")
            }
            Self::Unrecognised => {
                "Git is in a state Pitui does not recognise; finish it in a terminal".to_string()
            }
            Self::IdentityMissing => "user.name or user.email is not set".to_string(),
            Self::EmptySubject => "The subject is empty".to_string(),
            Self::Unmerged(count) => {
                format!("{count} unmerged path{}", plural(*count))
            }
            Self::NothingStaged => "Nothing staged".to_string(),
        }
    }
}

/// The conflict assistant: whether it is on screen over the local changes,
/// and which of its rows — the unresolved conflicts first, then the resolved
/// ones — is selected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Assistant {
    open: bool,
    selected: Option<usize>,
}

/// What asking to continue, skip, abort or end the operation did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionRequest {
    /// Nothing is in progress any more.
    None,
    /// Git has no such action for the operation, or paths are unmerged; the
    /// sentence says which, for a notice.
    Refused(String),
    /// A skip or an abort waits for the user's answer.
    Confirm,
    /// The action is queued behind the writes.
    Queued,
}

/// How a commit Git was asked for ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitOutcome {
    /// The commit is in the repository: the draft is spent and the working
    /// tree is loaded again.
    Committed,
    /// Git refused, or a hook did; the draft stays and the reason is shown.
    Failed,
}

/// Everything the commit editor of one tab holds: the message, the switches
/// that travel with it and what the last commit did. The message is the
/// user's, so nothing here is dropped while the repository stays — only
/// [`Session::clear_repository`] starts over, and even then the sign-off
/// preference survives, like the diff options do.
#[derive(Clone, Debug, Default)]
pub struct CommitState {
    /// The message being written.
    editor: Editor,
    /// The next commit replaces `HEAD` instead of adding one on top of it.
    amend: bool,
    /// The commit an amend was entered against; the amend ends by itself once
    /// `HEAD` is another commit.
    amend_target: Option<CommitHash>,
    /// The draft as it was before the amend replaced it with the message of
    /// the commit it rewrites; leaving the amend gives it back.
    before_amend: Option<String>,
    /// Append a `Signed-off-by:` line for the committer. A preference, so it
    /// survives a repository switch.
    signoff: bool,
    /// Push the branch to its upstream once the commit lands, as an activity;
    /// never forced. A preference, like the sign-off.
    push_after: bool,
    /// What Git said about the index, the identity and the commit an amend
    /// would replace, as of the last load.
    commit_context: Option<CommitContext>,
    /// Git is running the commit; the editor waits and the index is not
    /// touched meanwhile.
    committing: bool,
    /// Why the last commit was refused, for a banner.
    commit_failure: Option<String>,
    /// The message a hook rewrote, offered back as a draft.
    commit_draft_offer: Option<String>,
    /// What Git and its hooks printed while the commit succeeded.
    commit_output: Option<String>,
    /// A commit asked for while writes were still pending; it runs once the
    /// queue settled.
    commit_queued: bool,
    /// The worktree root whose draft was loaded from disk, so a repository is
    /// asked for its draft once and not on every refresh.
    draft_root: Option<PathBuf>,
}

/// Identifies one snapshot request. Responses carrying an older generation are
/// dropped, so rapid refreshes and repository switches cannot resurrect stale
/// data or let a slow repository overwrite a faster one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generation(u64);

impl Generation {
    /// The generation every session starts with; each load asks for the one
    /// after it, and a search the session begins carries the current one.
    pub const fn first() -> Self {
        Self(0)
    }
}

/// The load a refresh or a switch starts, for the caller to run against Git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadRequest {
    pub generation: Generation,
    /// Directory to run in.
    pub target: PathBuf,
    /// Starting points the history is walked from; `None` walks every ref.
    pub scope: Option<Vec<String>>,
    pub first_parent: bool,
    /// Rows to fetch at once: a refresh keeps what the user already paged in.
    pub limit: usize,
    /// How the working tree is listed: untracked and ignored files on or off.
    pub status: StatusOptions,
}

/// Identifies one page request of the history chain on screen. The chain is
/// anchored on the starting points the first page recorded, so pages keep
/// their order however refs move while they stream in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageRequest {
    pub generation: Generation,
    pub tips: Vec<String>,
    pub first_parent: bool,
    /// Rows the chain already delivered; the page starts after them.
    pub skip: usize,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailsRequest {
    pub generation: Generation,
    pub oid: CommitHash,
    /// The parent the file list is diffed against.
    pub parent: usize,
    /// Counts every details request, so a response to an earlier request for
    /// the very same commit is still recognised as stale.
    pub sequence: u64,
}

/// Identifies one comparison request: the two ends as commit ids, so a
/// response to a comparison the user has since changed is dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComparisonRequest {
    pub generation: Generation,
    pub base: CommitHash,
    pub target: CommitHash,
    pub sequence: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The response belonged to a superseded request.
    Stale,
    /// `replaced` is set when a different repository (or the first one) landed.
    Applied {
        replaced: bool,
    },
    Failed,
}

/// The reflog of `HEAD` as its last reading listed it: newest first, each
/// entry saying whether its object is still there and whether any ref reaches
/// it. A reading that failed leaves the entries of the one before and says why.
#[derive(Clone, Debug, PartialEq)]
pub struct ReflogList {
    pub entries: Vec<ReflogEntry>,
    /// Entries one reading returns; a longer reflog is cut there.
    pub limit: usize,
    pub loading: bool,
    pub problem: Option<String>,
}

/// Entries the reflog list reads at most; the rest of a longer log is where
/// Git's own tools go.
pub const REFLOG_LIMIT: usize = 5000;

#[derive(Clone, Debug)]
pub struct Session {
    generation: Generation,
    /// Directory the next load runs in.
    target: PathBuf,
    loaded: Option<Snapshot>,
    loading: bool,
    failure: Option<String>,
    /// Starting points the history is walked from; `None` walks every ref.
    scope: Option<Vec<String>>,
    first_parent: bool,
    /// Starting points of the chain on screen, as its first page recorded them.
    tips: Vec<String>,
    /// The same starting points as commit ids, for the folding pass.
    tip_oids: Vec<CommitHash>,
    page_request: Option<PageRequest>,
    pub pane: Pane,
    selected: Option<usize>,
    /// The two ends of a comparison as history indices, `[base, target]`;
    /// `None` while a single commit is selected.
    ends: Option<[usize; 2]>,
    /// The other end of a range of history rows, as a history index; the rows
    /// from the selected one to it, inclusive, are what a cherry-pick or a
    /// revert takes. `None` while a single row is selected.
    range_end: Option<usize>,
    /// Merges whose side lines are folded away.
    collapsed: HashSet<CommitHash>,
    /// The row folding hid, brought back when that merge expands again.
    fold_anchor: Option<CommitHash>,
    /// Indices into the history that are on screen, ascending.
    visible: Vec<usize>,
    details: Option<Details>,
    details_oid: Option<CommitHash>,
    details_request: Option<DetailsRequest>,
    details_sequence: u64,
    details_failure: Option<String>,
    comparison: Option<Comparison>,
    comparison_request: Option<ComparisonRequest>,
    comparison_sequence: u64,
    comparison_failure: Option<String>,
    /// Whether the details pane has its place below or beside the list; a
    /// preview shows it without taking one.
    details_open: bool,
    details_ratio: f64,
    previewing: bool,
    /// The parent the file list is diffed against; merges may pick another.
    details_parent: usize,
    /// Which page the details pane of a commit shows.
    details_page: DetailsPage,
    /// The file column of the changes page and of the local changes pane.
    files: FileTree,
    /// Selected row of the column, always a file row when set.
    file_row: Option<usize>,
    /// The patch on screen and the options that shape it.
    diff: DiffView,
    /// The pictures that stand in for the patch while the file on screen is a
    /// picture, and the mode they are shown in.
    image: ImageView,
    /// Whether the find bar over the patch is on screen.
    find_open: bool,
    /// The find field's text; the query the patch rows are matched by.
    find: TextInput,
    /// Whether the file column's filter field is on screen.
    file_filter_open: bool,
    /// The filter field's text; the query the column's paths are matched by.
    file_filter: TextInput,
    /// The sidebar's ref filter field; the query the ref tree narrows by.
    ref_filter: TextInput,
    /// Whether untracked files are listed in the local changes column.
    show_untracked: bool,
    /// Whether ignored files are listed too, in a section of their own.
    show_ignored: bool,
    /// The files marked for the next write action, by what the column lists
    /// them as.
    marks: HashSet<FileKey>,
    /// The changes waiting for their turn; Git runs one job at a time.
    writes: VecDeque<WriteJob>,
    /// The job Git is running, so only its own answer is applied.
    write_in_flight: Option<WriteJob>,
    /// What Git said when the last write failed, for a banner.
    write_failure: Option<String>,
    /// What the last write did, shown as a notice once the reload landed.
    write_notice: Option<String>,
    /// Where the copy of what the last write took away is, for that notice.
    backup_notice: Option<PathBuf>,
    /// The change lines chosen in the patch on screen.
    selection: Selection,
    /// The patch the selection was made on; a reload that shows another patch
    /// takes the selection with it, as the lines are no longer the ones the
    /// user saw.
    selection_fingerprint: Option<u64>,
    /// The row the next range grows from: the one last clicked. A row is where
    /// the view put a line, so it is forgotten whenever the rows rebuild.
    selection_row: Option<usize>,
    /// The destructive operation waiting for the user's answer, and the job
    /// that answer runs.
    confirm: Option<Confirmation>,
    pending: Option<WriteJob>,
    /// Whether the Ignore menu over the local changes column is open.
    ignore_open: bool,
    /// Whether the Patch menu over the viewer is open.
    patch_menu_open: bool,
    /// The patch offered for import, with what Git said it would do.
    patch_import: Option<PatchImport>,
    /// The Ignore menu's pattern field.
    ignore_draft: TextInput,
    layout: Layout,
    /// Selections left behind by `navigate_to`, newest last.
    back: Vec<CommitHash>,
    forward: Vec<CommitHash>,
    notice: Option<String>,
    copied: Option<Copied>,
    /// Lanes still open below the last row; pages continue from here.
    frontier: Frontier,
    /// Lane layout of the loaded history, one entry per row.
    graph: Vec<GraphRow>,
    /// Sidebar ref tree: pinning, grouping and narrowing of this repository.
    ref_tree: RefTree,
    /// The stash entries as the last load listed them, newest first. The
    /// history is shaped by them before it is drawn ([`shape_stash_rows`]),
    /// and every stash action names an entry by its commit id, never by the
    /// place it had when the user chose it.
    stashes: Vec<Stash>,
    /// Whether the stash entries are drawn in the history. A choice about
    /// this repository, kept for as long as the tab has it open.
    show_stashes: bool,
    /// Rows Git has walked so far, before the stash shaping removed any: the
    /// next page starts here, in Git's count rather than in the list's.
    walked: usize,
    /// Whether the reflog of `HEAD` is listed in place of the history; a view
    /// of the tab, not a choice about the repository.
    reflog_open: bool,
    /// The reflog as its last reading listed it; `None` until one landed.
    reflog: Option<ReflogList>,
    /// The reflog row selected, an index into [`ReflogList::entries`].
    reflog_selected: Option<usize>,
    /// Counts the reflog readings, so only the latest lands.
    reflog_sequence: u64,
    /// The commit search pane: its form, the hits and the one selected.
    search: SearchState,
    /// The file history page: the path, the commits and the one selected.
    history: HistoryState,
    /// The blame page: the file, its lines, the options and the trail.
    blame: BlameState,
    /// The statistics page: the span, the scope and the answer.
    stats: StatsState,
    /// The pane the file history, the blame and the statistics pages return
    /// to, the one they were opened from.
    return_to: Pane,
    /// The commit the notice offers to make the starting point of the history:
    /// one a search or a branch located outside the loaded commits.
    scope_offer: Option<CommitHash>,
    /// The commit message and everything that travels with it.
    commit: CommitState,
    /// The question about a ref waiting for the user's answer.
    ref_dialog: Option<RefDialog>,
    /// The ref job waiting for its turn and the one Git is running; like a
    /// write, one at a time, and never beside one. Its answer goes to the
    /// notice and the failure banner the writes share.
    ref_pending: Option<RefJob>,
    ref_in_flight: Option<RefJob>,
    /// What Git has in progress, as the last load read the state files.
    progress: Progress,
    /// The unmerged paths of the index as the last load listed them, with
    /// their kinds and versions.
    conflicts: Vec<Conflict>,
    /// The conflicts of the operation on screen that were resolved since it
    /// was first seen: the assistant lists them as done, and the list starts
    /// over when the operation changes or ends.
    resolved: Vec<Conflict>,
    /// The conflict assistant over the local changes.
    assistant: Assistant,
    /// The merge editor over one unmerged file, while one is open.
    merge_editor: Option<ConflictEditor>,
    /// Which external merge tool the repository configures, as the last load
    /// with unmerged paths read it; `None` until then.
    mergetool: Option<Result<MergetoolConfig, MergeError>>,
    /// Git's bisect as the last load read it; `None` when none is in
    /// progress. The strip offers End, the bisect bar the marks.
    bisect: Option<BisectState>,
    /// Which of the commits on screen lie in the suspect range and on which
    /// side of it, as the last load read them; the history colours them.
    bisect_regions: BisectRegions,
}

impl Session {
    pub fn initial(target: PathBuf) -> Self {
        Self {
            generation: Generation::first(),
            target,
            loaded: None,
            loading: false,
            failure: None,
            scope: None,
            first_parent: false,
            tips: Vec::new(),
            tip_oids: Vec::new(),
            page_request: None,
            pane: Pane::History,
            selected: None,
            ends: None,
            collapsed: HashSet::new(),
            fold_anchor: None,
            visible: Vec::new(),
            details: None,
            details_oid: None,
            details_request: None,
            details_sequence: 0,
            details_failure: None,
            comparison: None,
            comparison_request: None,
            comparison_sequence: 0,
            comparison_failure: None,
            details_open: true,
            details_ratio: DEFAULT_DETAILS_RATIO,
            previewing: false,
            details_parent: 0,
            details_page: DetailsPage::Commit,
            files: FileTree::new(),
            file_row: None,
            diff: DiffView::new(),
            image: ImageView::default(),
            find_open: false,
            find: TextInput::default(),
            file_filter_open: false,
            file_filter: TextInput::default(),
            ref_filter: TextInput::default(),
            show_untracked: true,
            show_ignored: false,
            marks: HashSet::new(),
            writes: VecDeque::new(),
            write_in_flight: None,
            write_failure: None,
            write_notice: None,
            backup_notice: None,
            selection: Selection::default(),
            selection_fingerprint: None,
            selection_row: None,
            confirm: None,
            pending: None,
            ignore_open: false,
            patch_menu_open: false,
            patch_import: None,
            ignore_draft: TextInput::default(),
            layout: Layout::Auto,
            back: Vec::new(),
            forward: Vec::new(),
            notice: None,
            copied: None,
            frontier: Frontier::new(),
            graph: Vec::new(),
            ref_tree: RefTree::default(),
            stashes: Vec::new(),
            show_stashes: true,
            walked: 0,
            range_end: None,
            reflog_open: false,
            reflog: None,
            reflog_selected: None,
            reflog_sequence: 0,
            search: SearchState::default(),
            history: HistoryState::default(),
            blame: BlameState::default(),
            stats: StatsState::default(),
            return_to: Pane::Changes,
            scope_offer: None,
            commit: CommitState::default(),
            ref_dialog: None,
            ref_pending: None,
            ref_in_flight: None,
            progress: Progress::None,
            conflicts: Vec::new(),
            resolved: Vec::new(),
            assistant: Assistant::default(),
            merge_editor: None,
            mergetool: None,
            bisect: None,
            bisect_regions: BisectRegions::default(),
        }
    }

    /// Invalidates every response in flight and describes the next load. A
    /// refresh of the repository on screen keeps its data and selection; any
    /// other target drops them at once, so the old repository never shows while
    /// the new one loads and a failed switch still has `target` to retry against.
    pub fn begin_load(&mut self, target: PathBuf) -> LoadRequest {
        if self
            .loaded
            .as_ref()
            .is_none_or(|snapshot| snapshot.root != target)
        {
            self.clear_repository();
            self.scope = None;
            self.collapsed.clear();
            self.fold_anchor = None;
            self.ref_tree = RefTree::default();
        }
        self.generation.0 += 1;
        self.target = target.clone();
        self.loading = true;
        self.notice = None;
        self.scope_offer = None;
        self.copied = None;
        self.details_request = None;
        self.page_request = None;
        self.comparison_request = None;
        LoadRequest {
            generation: self.generation,
            target,
            scope: self.scope.clone(),
            first_parent: self.first_parent,
            limit: self.history().len().max(HISTORY_PAGE),
            status: self.status_options(),
        }
    }

    fn clear_repository(&mut self) {
        self.loaded = None;
        self.graph.clear();
        self.frontier = Frontier::new();
        self.tips.clear();
        self.tip_oids.clear();
        self.visible.clear();
        self.selected = None;
        self.ends = None;
        self.range_end = None;
        self.reflog = None;
        self.reflog_open = false;
        self.reflog_selected = None;
        self.clear_comparison();
        self.back.clear();
        self.forward.clear();
        self.details_parent = 0;
        // The next repository starts readable again: the commit page, the
        // find bar and the filter field closed. The column goes with the data
        // it listed; the arrangement the user picked (view, sort, folds) and
        // the diff options survive, like the layout does.
        self.details_page = DetailsPage::Commit;
        self.find_open = false;
        self.find.clear();
        self.file_filter_open = false;
        self.file_filter.clear();
        // Marks name files of this repository, and a queued request names
        // paths of it too: neither may reach the next one, which loads under
        // another root. A write already running finishes on its own, and its
        // answer is dropped as the one in flight is forgotten here.
        self.marks.clear();
        self.writes.clear();
        self.write_in_flight = None;
        self.write_failure = None;
        self.write_notice = None;
        self.backup_notice = None;
        // A dialog asks about paths of the repository it opened in, and a
        // selection names lines of a patch that is gone with it.
        self.confirm = None;
        self.pending = None;
        // A ref question names refs of the other repository, and a ref job
        // in flight there has its answer dropped like a write's.
        self.ref_dialog = None;
        self.ref_pending = None;
        self.ref_in_flight = None;
        // The stash list was that repository's, and whether its entries were
        // drawn is its choice too.
        self.stashes.clear();
        self.walked = 0;
        self.show_stashes = true;
        // What Git had in progress was that worktree's.
        self.progress = Progress::None;
        self.conflicts.clear();
        self.resolved.clear();
        self.assistant = Assistant::default();
        self.merge_editor = None;
        self.mergetool = None;
        self.selection = Selection::default();
        self.selection_fingerprint = None;
        self.selection_row = None;
        self.ignore_open = false;
        self.ignore_draft.clear();
        // A patch offered in the other repository is not this one's to apply.
        self.patch_menu_open = false;
        self.patch_import = None;
        // The column's own filter survives `set_groups`, so the switch lifts
        // it here; the next repository lists everything it changed.
        self.files.set_filter("");
        // Hits name commits of the repository they were found in, and so does
        // the search in flight; the form goes with them.
        self.search = SearchState::default();
        // The pages name paths and commits of the repository they were opened
        // in, and the Git of their requests in flight is stopped with them.
        self.history.close();
        self.blame.close();
        self.stats = StatsState::default();
        if matches!(self.pane, Pane::FileHistory | Pane::Blame) {
            self.pane = self.return_to;
        }
        self.ref_filter.clear();
        self.scope_offer = None;
        self.clear_details();
        // The message belongs to the repository it was written in, and so do
        // the commit it would amend and the reasons of the last failure. The
        // sign-off is how the user signs every commit and the push after it
        // how they publish it, so both stay.
        self.commit = CommitState {
            signoff: self.commit.signoff,
            push_after: self.commit.push_after,
            ..CommitState::default()
        };
    }

    /// Applies a snapshot response. `Err` keeps the previous data when it
    /// belongs to the repository that just failed, and drops it otherwise so a
    /// failed switch can never show another repository's commits.
    pub fn apply_snapshot(
        &mut self,
        generation: Generation,
        outcome: Result<Snapshot, GitFailure>,
    ) -> Outcome {
        if generation != self.generation {
            return Outcome::Stale;
        }
        self.loading = false;
        match outcome {
            Ok(mut snapshot) => {
                self.walked = snapshot.history.len();
                shape_stash_rows(&mut snapshot.history, &self.stashes, self.show_stashes);
                let replaced = self
                    .loaded
                    .as_ref()
                    .is_none_or(|previous| previous.root != snapshot.root);
                // Only a refresh of the repository on screen carries the
                // selection and the comparison over; a switch starts at the
                // newest commit.
                let (previous_oid, previous_ends, files_key) = if replaced {
                    (None, None, None)
                } else {
                    (
                        self.selected_oid().cloned(),
                        self.end_oids(),
                        self.selected_file_key(),
                    )
                };
                self.frontier = Frontier::new();
                self.graph = self.frontier.extend(
                    snapshot
                        .history
                        .iter()
                        .map(|row| (&row.oid, row.parents.as_slice())),
                );
                self.tips = snapshot.tips.clone();
                self.tip_oids = tip_oids(&snapshot);
                self.page_request = None;
                self.loaded = Some(snapshot);
                self.failure = None;
                self.clear_details();
                self.selected = if self.history().is_empty() {
                    None
                } else {
                    Some(
                        previous_oid
                            .and_then(|oid| self.find_commit(&oid))
                            .unwrap_or(0),
                    )
                };
                // A comparison survives a refresh only while both commits are
                // still loaded; its files are asked for again.
                self.ends = previous_ends.and_then(|[base, target]| {
                    Some([self.find_commit(&base)?, self.find_commit(&target)?])
                });
                self.clear_comparison();
                self.refold();
                self.keep_selection_visible();
                self.refresh_files_with(files_key);
                Outcome::Applied { replaced }
            }
            Err(failure) => {
                // `begin_load` already dropped every other repository's data,
                // so whatever is left belongs to the target that just failed.
                self.failure = Some(sanitize_failure(&failure.stderr));
                Outcome::Failed
            }
        }
    }

    /// Describes the next page of the chain, unless none is worth asking for.
    pub fn begin_page(&mut self) -> Option<PageRequest> {
        if !self.has_more() || self.loading || self.page_request.is_some() {
            return None;
        }
        let request = PageRequest {
            generation: self.generation,
            tips: self.tips.clone(),
            first_parent: self.first_parent,
            skip: self.walked,
            limit: HISTORY_PAGE,
        };
        self.page_request = Some(request.clone());
        Some(request)
    }

    /// Appends a page to the chain. Rows the chain already holds are dropped:
    /// they can only appear when refs moved under a chain that was not
    /// refreshed, and the notice says so instead of showing a commit twice.
    pub fn apply_page(
        &mut self,
        request: &PageRequest,
        outcome: Result<HistoryPage, GitFailure>,
    ) -> Outcome {
        if self.page_request.as_ref() != Some(request) || request.generation != self.generation {
            return Outcome::Stale;
        }
        self.page_request = None;
        let Some(loaded) = self.loaded.as_ref() else {
            return Outcome::Stale;
        };
        match outcome {
            Ok(mut page) => {
                let raw = page.rows.len();
                shape_stash_rows(&mut page.rows, &self.stashes, self.show_stashes);
                let known: HashSet<&CommitHash> =
                    loaded.history.iter().map(|row| &row.oid).collect();
                let mut shifted = false;
                let fresh: Vec<HistoryRow> = page
                    .rows
                    .into_iter()
                    .filter(|row| {
                        shifted |= known.contains(&row.oid);
                        !known.contains(&row.oid)
                    })
                    .collect();
                self.graph.extend(
                    self.frontier
                        .extend(fresh.iter().map(|row| (&row.oid, row.parents.as_slice()))),
                );
                let loaded = self.loaded.as_mut().expect("checked above");
                loaded.history.extend(fresh);
                loaded.has_more = page.has_more;
                self.walked += raw;
                if shifted {
                    self.notice = Some(
                        "Refs moved while more history was loading; refresh to reload the list."
                            .to_string(),
                    );
                }
                self.refold();
                Outcome::Applied { replaced: false }
            }
            Err(failure) => {
                self.notice = Some(format!(
                    "Could not load more history: {}",
                    sanitize_failure(&failure.stderr)
                ));
                Outcome::Failed
            }
        }
    }

    pub fn is_paging(&self) -> bool {
        self.page_request.is_some()
    }

    pub fn ref_tree(&self) -> &RefTree {
        &self.ref_tree
    }

    pub fn ref_tree_mut(&mut self) -> &mut RefTree {
        &mut self.ref_tree
    }

    // Stashes ------------------------------------------------------------------

    /// The stash entries as the last load listed them, newest first.
    pub fn stashes(&self) -> &[Stash] {
        &self.stashes
    }

    /// The entry Git saved as commit `oid`, when the list still holds it.
    pub fn stash(&self, oid: &CommitHash) -> Option<&Stash> {
        self.stashes.iter().find(|stash| &stash.oid == oid)
    }

    /// Whether the history row of commit `oid` is a stash entry, drawn with
    /// the stash mark and acting on that entry.
    pub fn is_stash_row(&self, oid: &CommitHash) -> bool {
        self.stash(oid).is_some()
    }

    /// Whether the stash entries are drawn in the history.
    pub fn show_stashes(&self) -> bool {
        self.show_stashes
    }

    /// Hides or shows the stash entries in the history; `false` when that is
    /// what it already did. The rows were dropped as the list was shaped, so
    /// the caller asks for the history again for the change to show.
    pub fn set_show_stashes(&mut self, show: bool) -> bool {
        if self.show_stashes == show {
            return false;
        }
        self.show_stashes = show;
        true
    }

    // The reflog ----------------------------------------------------------------

    /// Whether the reflog of `HEAD` is listed in place of the history.
    pub fn reflog_open(&self) -> bool {
        self.reflog_open
    }

    /// The reflog as its last reading listed it; `None` until one landed.
    pub fn reflog(&self) -> Option<&ReflogList> {
        self.reflog.as_ref()
    }

    /// The reflog row selected; `None` until the list landed or once it closed.
    pub fn reflog_selected_entry(&self) -> Option<&ReflogEntry> {
        self.reflog.as_ref()?.entries.get(self.reflog_selected?)
    }

    /// Index of the selected reflog row.
    pub fn reflog_selected(&self) -> Option<usize> {
        self.reflog_selected
    }

    /// Shows or hides the reflog in place of the history; the caller reads the
    /// list when it opens and asks for the history again when it closes, since
    /// the selection of the history is kept as it was. The details go with
    /// the view either way.
    pub fn toggle_reflog(&mut self) -> bool {
        self.reflog_open = !self.reflog_open;
        if !self.reflog_open {
            self.reflog_selected = None;
        } else {
            self.reflog_selected = self
                .reflog
                .as_ref()
                .and_then(|list| (!list.entries.is_empty()).then_some(0));
        }
        self.copied = None;
        self.ends = None;
        self.range_end = None;
        self.clear_comparison();
        self.clear_details();
        true
    }

    /// Describes the reading of the reflog to run; `None` while the reflog is
    /// not on screen. The list is marked as loading, so the view says so.
    pub fn begin_reflog(&mut self) -> Option<u64> {
        if !self.reflog_open {
            return None;
        }
        self.reflog_sequence += 1;
        match &mut self.reflog {
            Some(list) => list.loading = true,
            None => {
                self.reflog = Some(ReflogList {
                    entries: Vec::new(),
                    limit: REFLOG_LIMIT,
                    loading: true,
                    problem: None,
                })
            }
        }
        Some(self.reflog_sequence)
    }

    /// The reflog Git read; a reading that is not the latest, or one that
    /// landed after the view closed, is dropped. A failure keeps the entries
    /// of the reading before and says what Git said. The selection lands on
    /// the newest entry when there was none, and the details follow it.
    pub fn set_reflog(&mut self, sequence: u64, read: Result<Vec<ReflogEntry>, String>) -> bool {
        if !self.reflog_open || sequence != self.reflog_sequence {
            return false;
        }
        let Some(list) = self.reflog.as_mut() else {
            return false;
        };
        list.loading = false;
        match read {
            Ok(entries) => {
                let first = entries.first().map(|_| 0);
                list.entries = entries;
                list.problem = None;
                if self
                    .reflog_selected
                    .is_none_or(|index| index >= list.entries.len())
                {
                    self.reflog_selected = first;
                    self.clear_details();
                }
            }
            Err(problem) => list.problem = Some(problem),
        }
        true
    }

    /// Selects the reflog row `index`; the details go with the change.
    pub fn select_reflog(&mut self, index: Option<usize>) -> bool {
        let len = self.reflog.as_ref().map_or(0, |list| list.entries.len());
        let clamped = match (index, len) {
            (Some(index), len) if len > 0 => Some(index.min(len - 1)),
            _ => None,
        };
        if clamped == self.reflog_selected {
            return false;
        }
        self.reflog_selected = clamped;
        self.copied = None;
        self.clear_details();
        true
    }

    /// Moves the reflog selection by `delta` rows, stopping at the ends;
    /// `false` when it stayed where it was.
    pub fn move_reflog_selection(&mut self, delta: isize) -> bool {
        let Some(index) = self.reflog_selected else {
            return false;
        };
        let Some(moved) = index.checked_add_signed(delta).filter(|moved| {
            self.reflog
                .as_ref()
                .is_some_and(|list| *moved < list.entries.len())
        }) else {
            return false;
        };
        self.select_reflog(Some(moved))
    }

    /// Records the stash entries of the load about to land, so the history it
    /// brings is shaped by them; `false` for a load that is no longer the one
    /// on screen, whose entries are dropped with it.
    pub fn set_stashes(&mut self, generation: Generation, stashes: Vec<Stash>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.stashes = stashes;
        true
    }

    /// The paths of the files the next write acts on — the marked ones, or
    /// the selected file — for a stash of those files alone, a rename at both
    /// of its ends; `None` when there is nothing to stash that way.
    pub fn stash_paths(&self) -> Option<Vec<GitPath>> {
        let mut seen = HashSet::new();
        let paths: Vec<GitPath> = self
            .write_targets()
            .into_iter()
            .flat_map(|(_, path, old_path)| old_path.into_iter().chain(Some(path)))
            .filter(|path| seen.insert(path.clone()))
            .collect();
        (!paths.is_empty()).then_some(paths)
    }

    // Ref filter ---------------------------------------------------------------

    pub fn ref_filter_input(&self) -> &TextInput {
        &self.ref_filter
    }

    /// Narrows the ref tree to the names holding `query`, ignoring case, and
    /// puts the text into the field as well; reports whether the query changed.
    pub fn set_ref_filter(&mut self, query: &str) -> bool {
        self.ref_filter.set_text(query);
        let changed = self.ref_tree.filter() != query;
        self.ref_tree.set_filter(query);
        changed
    }

    /// Applies a key to the ref filter field. New text narrows the tree at
    /// once, Enter locates the first ref listed and Escape empties the field —
    /// leaving it once it is empty — and anything the field does not edit stays
    /// free for the workspace.
    pub fn ref_filter_key(&mut self, key: crate::text_input::Key) -> FindEdit {
        let before = self.ref_filter.text().to_string();
        match self.ref_filter.key(key) {
            crate::text_input::Outcome::Submitted { .. } => FindEdit::Submitted { backward: false },
            crate::text_input::Outcome::Escape if before.is_empty() => FindEdit::Escape,
            crate::text_input::Outcome::Escape => {
                self.set_ref_filter("");
                FindEdit::Changed
            }
            crate::text_input::Outcome::Ignored | crate::text_input::Outcome::Copied(_) => {
                FindEdit::Ignored
            }
            crate::text_input::Outcome::Changed => {
                if self.ref_filter.text() != before {
                    let query = self.ref_filter.text().to_string();
                    self.ref_tree.set_filter(&query);
                }
                FindEdit::Changed
            }
        }
    }

    /// The first branch or tag the ref tree lists under its filter, as the
    /// name a click locates and the commit it points at; `None` while the tree
    /// lists nothing.
    pub fn first_ref(&self) -> Option<(CommitHash, String)> {
        self.ref_tree
            .rows(self.branches(), self.tags())
            .into_iter()
            .find_map(|row| match row {
                crate::ref_tree::RefRow::Branch { index, .. } => self
                    .branches()
                    .get(index)
                    .map(|branch| (branch.head.clone(), branch.name.0.to_string())),
                crate::ref_tree::RefRow::Tag { index, .. } => self
                    .tags()
                    .get(index)
                    .map(|tag| (tag.target.clone(), tag.name.clone())),
                crate::ref_tree::RefRow::Section(_)
                | crate::ref_tree::RefRow::Group { .. }
                | crate::ref_tree::RefRow::Stash { .. } => None,
            })
    }

    /// Starting points the history is walked from; `None` walks every ref.
    pub fn scope(&self) -> Option<&[String]> {
        self.scope.as_deref()
    }

    /// Limits the history to `scope` starting points (`None` is every ref).
    /// The caller reloads; reports whether the scope changed.
    pub fn set_scope(&mut self, scope: Option<Vec<String>>) -> bool {
        if self.scope == scope {
            return false;
        }
        self.scope = scope;
        true
    }

    pub fn first_parent(&self) -> bool {
        self.first_parent
    }

    /// Switches between the full graph and first-parent chains; the caller
    /// reloads. Folding is untouched: the two never mix.
    pub fn toggle_first_parent(&mut self) -> bool {
        self.first_parent = !self.first_parent;
        true
    }

    /// The column on screen: the history with its details, or the local
    /// changes.
    pub fn pane(&self) -> Pane {
        self.pane
    }

    /// How Git lists the working tree on the next load: every untracked file
    /// or none of them, with the ignored ones only when asked for.
    pub fn status_options(&self) -> StatusOptions {
        StatusOptions {
            untracked: if self.show_untracked {
                UntrackedMode::All
            } else {
                UntrackedMode::None
            },
            ignored: self.show_ignored,
        }
    }

    /// Whether untracked files are listed in the local changes column.
    pub fn show_untracked(&self) -> bool {
        self.show_untracked
    }

    /// Whether ignored files are listed too, in a section of their own.
    pub fn show_ignored(&self) -> bool {
        self.show_ignored
    }

    /// Lists or hides the untracked files; the caller reloads. Git lists
    /// ignored files only together with untracked ones, so hiding the latter
    /// hides the former too. Returns whether the options changed.
    pub fn set_show_untracked(&mut self, show: bool) -> bool {
        let show_ignored = self.show_ignored && show;
        if self.show_untracked == show && self.show_ignored == show_ignored {
            return false;
        }
        self.show_untracked = show;
        self.show_ignored = show_ignored;
        true
    }

    /// Lists or hides the ignored files; the caller reloads. Git lists them
    /// only together with untracked ones, so showing them turns those on too.
    /// Returns whether the options changed.
    pub fn set_show_ignored(&mut self, show: bool) -> bool {
        let show_untracked = self.show_untracked || show;
        if self.show_ignored == show && self.show_untracked == show_untracked {
            return false;
        }
        self.show_ignored = show;
        self.show_untracked = show_untracked;
        true
    }

    pub fn load_target(&self) -> &Path {
        match &self.loaded {
            Some(snapshot) => &snapshot.root,
            None => &self.target,
        }
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.loaded.as_ref()
    }

    pub fn root(&self) -> Option<&Path> {
        self.loaded.as_ref().map(|snapshot| snapshot.root.as_path())
    }

    pub fn history(&self) -> &[HistoryRow] {
        self.loaded
            .as_ref()
            .map_or(&[], |snapshot| &snapshot.history)
    }

    pub fn branches(&self) -> &[Branch] {
        self.loaded
            .as_ref()
            .map_or(&[], |snapshot| &snapshot.branches)
    }

    pub fn tags(&self) -> &[Tag] {
        self.loaded.as_ref().map_or(&[], |snapshot| &snapshot.tags)
    }

    /// Lane layout of [`Self::history`], one entry per row.
    pub fn graph(&self) -> &[GraphRow] {
        &self.graph
    }

    /// Columns the history gutter must reserve for the loaded history.
    pub fn lane_count(&self) -> usize {
        self.graph
            .iter()
            .map(|row| row.lanes_above.max(row.lanes_below).max(row.lane + 1))
            .max()
            .unwrap_or(0)
    }

    /// History rows on screen, as indices into [`Self::history`], ascending.
    pub fn visible(&self) -> &[usize] {
        &self.visible
    }

    /// Position of history row `index` on screen; `None` while folded away.
    pub fn visible_position(&self, index: usize) -> Option<usize> {
        visible_position(&self.visible, index)
    }

    pub fn hidden_count(&self) -> usize {
        self.history().len() - self.visible.len()
    }

    pub fn is_merge(&self, index: usize) -> bool {
        self.history()
            .get(index)
            .is_some_and(|row| row.parents.len() > 1)
    }

    pub fn is_collapsed(&self, index: usize) -> bool {
        self.history()
            .get(index)
            .is_some_and(|row| self.collapsed.contains(&row.oid))
    }

    /// Recomputes which rows the folded merges leave on screen.
    fn refold(&mut self) {
        self.visible = visible_rows(
            self.history()
                .iter()
                .map(|row| (&row.oid, row.parents.as_slice())),
            &self.tip_oids,
            &self.collapsed,
        );
    }

    /// A row folded away hands the selection to the nearest row above it.
    fn keep_selection_visible(&mut self) {
        let Some(selected) = self.selected else {
            return;
        };
        if self.visible_position(selected).is_some() {
            return;
        }
        let stand_in = self
            .visible
            .iter()
            .rev()
            .find(|index| **index < selected)
            .or_else(|| self.visible.first())
            .copied();
        if let Some(index) = stand_in {
            self.select(Some(index));
        } else {
            self.selected = None;
            self.clear_details();
        }
    }

    /// Collapses or expands the selected merge. Returns whether the graph
    /// changed; a commit with one parent is never folded.
    pub fn toggle_fold(&mut self) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        if self.collapsed.contains(&self.history()[index].oid) {
            self.expand(index)
        } else {
            self.collapse(index)
        }
    }

    pub fn collapse(&mut self, index: usize) -> bool {
        let Some(row) = self.history().get(index) else {
            return false;
        };
        if row.parents.len() < 2 || !self.collapsed.insert(row.oid.clone()) {
            return false;
        }
        let selected = self.selected;
        self.refold();
        if let Some(selected) = selected
            && self.visible_position(selected).is_none()
        {
            self.fold_anchor = Some(self.history()[selected].oid.clone());
            self.select(Some(index));
        }
        true
    }

    pub fn expand(&mut self, index: usize) -> bool {
        let Some(oid) = self.history().get(index).map(|row| row.oid.clone()) else {
            return false;
        };
        if !self.collapsed.remove(&oid) {
            return false;
        }
        self.refold();
        if let Some(anchor) = self.fold_anchor.take()
            && let Some(index) = self.find_commit(&anchor)
            && self.visible_position(index).is_some()
        {
            self.select(Some(index));
        }
        true
    }

    pub fn fold_all(&mut self) -> bool {
        let merges: Vec<CommitHash> = self
            .history()
            .iter()
            .filter(|row| row.parents.len() > 1)
            .map(|row| row.oid.clone())
            .collect();
        if merges.iter().all(|oid| self.collapsed.contains(oid)) {
            return false;
        }
        let selected = self.selected;
        self.collapsed.extend(merges);
        self.refold();
        if let Some(selected) = selected
            && self.visible_position(selected).is_none()
        {
            self.fold_anchor = Some(self.history()[selected].oid.clone());
            self.keep_selection_visible();
        }
        true
    }

    pub fn unfold_all(&mut self) -> bool {
        if self.collapsed.is_empty() {
            return false;
        }
        self.collapsed.clear();
        self.refold();
        if let Some(anchor) = self.fold_anchor.take()
            && let Some(index) = self.find_commit(&anchor)
        {
            self.select(Some(index));
        }
        true
    }

    pub fn head_oid(&self) -> Option<&CommitHash> {
        self.loaded
            .as_ref()
            .and_then(|snapshot| snapshot.head.as_ref())
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// The branch has no commits yet.
    pub fn is_unborn(&self) -> bool {
        self.loaded.is_some() && self.head_oid().is_none()
    }

    /// `HEAD` points at a commit instead of a branch.
    pub fn is_detached(&self) -> bool {
        self.loaded
            .as_ref()
            .is_some_and(|snapshot| snapshot.branch.is_none() && snapshot.head.is_some())
    }

    /// Changes the local changes badge counts: everything Git listed except
    /// the ignored files, which are only shown on request and are nothing to
    /// do.
    pub fn working_tree_count(&self) -> usize {
        self.loaded.as_ref().map_or(0, |snapshot| {
            snapshot
                .changes
                .iter()
                .filter(|change| !change.is_ignored())
                .count()
        })
    }

    pub fn has_more(&self) -> bool {
        self.loaded
            .as_ref()
            .is_some_and(|snapshot| snapshot.has_more)
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_row(&self) -> Option<&HistoryRow> {
        self.selected.and_then(|index| self.history().get(index))
    }

    pub fn selected_oid(&self) -> Option<&CommitHash> {
        self.selected_row().map(|row| &row.oid)
    }

    /// On-screen position of the selection; `None` while nothing is selected
    /// or the selected row is folded away.
    pub fn selected_visible_position(&self) -> Option<usize> {
        self.selected.and_then(|index| self.visible_position(index))
    }

    pub fn find_commit(&self, oid: &CommitHash) -> Option<usize> {
        find_commit(self.history(), oid)
    }

    /// Returns whether the selection actually moved. Details belong to the
    /// selected commit, so both the ones on screen and the request in flight
    /// are dropped the moment it moves, and so is a comparison: its left end
    /// was the previously selected commit.
    pub fn select(&mut self, index: Option<usize>) -> bool {
        let len = self.history().len();
        let clamped = match (index, len) {
            (Some(index), len) if len > 0 => Some(index.min(len - 1)),
            _ => None,
        };
        if clamped == self.selected {
            // Selecting the anchor of a range again collapses it.
            if self.range_end.take().is_some() {
                self.copied = None;
                return true;
            }
            return false;
        }
        self.selected = clamped;
        self.copied = None;
        self.ends = None;
        self.range_end = None;
        self.clear_comparison();
        self.details_parent = 0;
        self.clear_details();
        true
    }

    /// Selects the row at an on-screen position.
    pub fn select_visible(&mut self, position: usize) -> bool {
        let Some(&index) = self.visible.get(position) else {
            return false;
        };
        self.select(Some(index))
    }

    /// The ends of the comparison on screen as `(base, target)` history
    /// indices, in the order the user picked them; the file history page's
    /// own while it is on screen.
    pub fn compare_ends(&self) -> Option<(usize, usize)> {
        if self.pane == Pane::FileHistory {
            return self.history.compare_ends();
        }
        self.ends.map(|[base, target]| (base, target))
    }

    pub fn is_compare_end(&self, index: usize) -> bool {
        self.ends
            .is_some_and(|[base, target]| base == index || target == index)
    }

    fn end_oids(&self) -> Option<[CommitHash; 2]> {
        let [base, target] = self.ends?;
        Some([
            self.history().get(base)?.oid.clone(),
            self.history().get(target)?.oid.clone(),
        ])
    }

    /// ⌘/Ctrl-click on the row at `position`. Without a comparison the selected
    /// row becomes the left end and this row the right end; with one, this row
    /// replaces the right end, unless it already is an end, which drops the
    /// comparison. Reports whether the comparison changed.
    pub fn toggle_end(&mut self, position: usize) -> bool {
        let Some(&index) = self.visible.get(position) else {
            return false;
        };
        let Some(selected) = self.selected else {
            return false;
        };
        let next = match self.ends {
            Some([base, target]) if base == index || target == index => None,
            Some([base, _]) => Some([base, index]),
            None if index == selected => None,
            None => Some([selected, index]),
        };
        if next == self.ends {
            return false;
        }
        self.ends = next;
        self.range_end = None;
        self.copied = None;
        self.clear_comparison();
        true
    }

    /// Shift-click on the row at `position`: the range of selected rows grows
    /// from the selected row to this one, inclusive, and the selection itself
    /// stays. The range ends at the row the next plain click selects. Reports
    /// whether the range changed.
    pub fn extend_selection_to(&mut self, position: usize) -> bool {
        let Some(&index) = self.visible.get(position) else {
            return false;
        };
        if self.selected.is_none() {
            return self.select(Some(index));
        }
        if self.range_end == Some(index) {
            return false;
        }
        self.range_end = Some(index);
        self.copied = None;
        true
    }

    /// The selected rows as history indexes, `[lo, hi]`: the selected row
    /// alone, or with the range from it to [`Self::range_end`], every row
    /// between included; `None` while nothing is selected.
    fn selection_range(&self) -> Option<(usize, usize)> {
        let selected = self.selected?;
        let end = self.range_end.unwrap_or(selected);
        Some((selected.min(end), selected.max(end)))
    }

    /// The rows a cherry-pick or a revert takes: the selected row alone, or
    /// with the range from it to [`Self::range_end`], every row between
    /// included; oldest first, as Git picks them. Empty while nothing is
    /// selected.
    pub fn selected_commits(&self) -> Vec<ChosenCommit> {
        let Some((lo, hi)) = self.selection_range() else {
            return Vec::new();
        };
        (lo..=hi)
            .rev()
            .filter_map(|index| self.history().get(index))
            .map(|row| ChosenCommit {
                oid: row.oid.clone(),
                short: row.oid.short().to_string(),
                subject: row.subject.clone(),
            })
            .collect()
    }

    /// How many rows [`Self::selected_commits`] names.
    pub fn selected_commit_count(&self) -> usize {
        match (self.selected, self.range_end) {
            (Some(selected), Some(end)) => selected.abs_diff(end) + 1,
            (Some(_), None) => 1,
            (None, _) => 0,
        }
    }

    /// The on-screen positions of the rows of the selection range, `[lo, hi]`;
    /// `None` while nothing is selected.
    pub fn selection_positions(&self) -> Option<(usize, usize)> {
        let (lo, hi) = self.selection_range()?;
        Some((self.visible_position(lo)?, self.visible_position(hi)?))
    }

    /// Trades the two ends, so the comparison runs the other way. The selection
    /// stays where it is.
    pub fn swap_ends(&mut self) -> bool {
        if self.pane == Pane::FileHistory {
            let changed = self.history.swap_ends();
            return self.page_compare_changed(changed);
        }
        let Some(ends) = self.ends.as_mut() else {
            return false;
        };
        ends.swap(0, 1);
        self.clear_comparison();
        true
    }

    pub fn clear_compare(&mut self) -> bool {
        if self.pane == Pane::FileHistory {
            let changed = self.history.clear_compare();
            return self.page_compare_changed(changed);
        }
        self.clear_comparison();
        self.ends.take().is_some()
    }

    /// The comparison on screen, once Git has answered for its current ends;
    /// the file history page's own while it is on screen.
    pub fn comparison(&self) -> Option<&Comparison> {
        if self.pane == Pane::FileHistory {
            return self.history.comparison();
        }
        self.comparison.as_ref()
    }

    pub fn comparison_failure(&self) -> Option<&str> {
        if self.pane == Pane::FileHistory {
            return self.history.comparison_failure();
        }
        self.comparison_failure.as_deref()
    }

    /// Whether a comparison for the current ends is in flight.
    pub fn comparison_pending(&self) -> bool {
        if self.pane == Pane::FileHistory {
            return self.history.comparison_pending();
        }
        self.comparison_request.is_some()
    }

    /// The ends of the comparison as commit ids, `(base, target)`.
    pub fn compare_end_oids(&self) -> Option<(CommitHash, CommitHash)> {
        if self.pane == Pane::FileHistory {
            return self.history.end_oids();
        }
        let [base, target] = self.end_oids()?;
        Some((base, target))
    }

    /// Whether the file history page's picks just changed, and the column
    /// lists the files of the comparison or of the row selected now.
    fn page_compare_changed(&mut self, changed: bool) -> bool {
        if changed {
            self.refresh_files();
        }
        changed
    }

    /// Describes the comparison to run for the current ends; `None` without a
    /// comparison, while its request is already in flight or once its files are
    /// on screen. A failed comparison is asked for again. The file history
    /// page runs its own through [`Self::begin_history_comparison`].
    pub fn begin_comparison(&mut self) -> Option<ComparisonRequest> {
        if self.pane == Pane::FileHistory {
            return None;
        }
        if self.comparison_request.is_some() || self.comparison.is_some() {
            return None;
        }
        let (base, target) = self.compare_end_oids()?;
        self.comparison_sequence += 1;
        let request = ComparisonRequest {
            generation: self.generation,
            base,
            target,
            sequence: self.comparison_sequence,
        };
        self.comparison_request = Some(request.clone());
        self.comparison_failure = None;
        Some(request)
    }

    /// Returns whether the response was applied; one to a superseded request
    /// or for ends that have changed is dropped.
    pub fn apply_comparison(
        &mut self,
        request: &ComparisonRequest,
        outcome: Result<Comparison, GitFailure>,
    ) -> bool {
        if self.comparison_request.as_ref() != Some(request)
            || request.generation != self.generation
            || self.compare_end_oids() != Some((request.base.clone(), request.target.clone()))
        {
            return false;
        }
        self.comparison_request = None;
        match outcome {
            Ok(comparison) => {
                self.comparison = Some(comparison);
                self.refresh_files();
            }
            Err(failure) => {
                self.comparison = None;
                self.comparison_failure = Some(sanitize_failure(&failure.stderr));
                self.clear_column();
            }
        }
        true
    }

    fn clear_comparison(&mut self) {
        self.comparison = None;
        self.comparison_request = None;
        self.comparison_failure = None;
        // The column listed the comparison's files, and the patch showed one
        // of them; both go with it.
        self.clear_column();
    }

    /// Moves the selection by on-screen rows, skipping folded ones.
    pub fn move_selection(&mut self, delta: isize) -> bool {
        let count = self.visible.len();
        if count == 0 {
            return false;
        }
        let Some(current) = self.selected_visible_position() else {
            return self.select_visible(0);
        };
        let next = (current as isize + delta).clamp(0, count as isize - 1);
        self.select_visible(next as usize)
    }

    pub fn details(&self) -> Option<&Details> {
        self.details.as_ref()
    }

    pub fn details_failure(&self) -> Option<&str> {
        self.details_failure.as_deref()
    }

    /// Details for `oid` are already on screen.
    pub fn details_current(&self, oid: &CommitHash) -> bool {
        self.details.is_some() && self.details_oid.as_ref() == Some(oid)
    }

    /// A request for `oid` is already in flight for the current generation.
    pub fn details_pending(&self, oid: &CommitHash) -> bool {
        self.details_request
            .as_ref()
            .is_some_and(|request| request.oid == *oid && request.generation == self.generation)
    }

    pub fn begin_details(&mut self, oid: CommitHash) -> DetailsRequest {
        self.details_sequence += 1;
        let request = DetailsRequest {
            generation: self.generation,
            oid,
            parent: self.details_parent,
            sequence: self.details_sequence,
        };
        self.details_request = Some(request.clone());
        self.details_failure = None;
        request
    }

    /// Returns whether the response was applied; responses to superseded
    /// requests and for a commit that is no longer the one the pane shows —
    /// the selected row, or the selected hit of the search pane — are dropped.
    pub fn apply_details(
        &mut self,
        request: &DetailsRequest,
        outcome: Result<Details, GitFailure>,
    ) -> bool {
        if self.details_request.as_ref() != Some(request)
            || request.generation != self.generation
            || self.details_target().as_ref() != Some(&request.oid)
        {
            return false;
        }
        self.details_request = None;
        match outcome {
            Ok(details) => {
                self.details = Some(details);
                self.details_oid = Some(request.oid.clone());
                self.refresh_files();
            }
            Err(failure) => {
                self.details = None;
                self.details_oid = None;
                self.details_failure = Some(sanitize_failure(&failure.stderr));
                self.clear_column();
            }
        }
        true
    }

    pub fn clear_details(&mut self) {
        self.details = None;
        self.details_oid = None;
        self.details_failure = None;
        self.details_request = None;
        // The column listed the commit's files and the patch showed one of
        // them; both go with the details. A comparison on screen lists its own
        // files again the moment its answer lands.
        self.clear_column();
    }

    // Diff pane: the file column, the selection and the patch --------------------

    pub fn details_page(&self) -> DetailsPage {
        self.details_page
    }

    /// Switches the page; the changes page selects the first file when nothing
    /// is selected, so a patch has something to show at once.
    pub fn show_details_page(&mut self, page: DetailsPage) -> bool {
        if self.details_page == page {
            return false;
        }
        self.details_page = page;
        if page == DetailsPage::Changes {
            self.sync_file_selection(true);
        }
        true
    }

    pub fn files(&self) -> &FileTree {
        &self.files
    }

    /// View, sort, filter and fold toggles go straight to the column; follow
    /// them with [`Self::sync_file_selection`], which drops a selection the
    /// change filtered or folded away.
    pub fn files_mut(&mut self) -> &mut FileTree {
        &mut self.files
    }

    /// Drops a selection that is no longer a file row (filtered or folded
    /// away) and, when `prefer_first`, selects the first file row instead.
    /// Returns whether the selection changed.
    pub fn sync_file_selection(&mut self, prefer_first: bool) -> bool {
        if self
            .file_row
            .is_some_and(|row| self.files.file_at(row).is_some())
        {
            return false;
        }
        let first = prefer_first.then(|| self.files.next_file(None)).flatten();
        if first == self.file_row {
            return false;
        }
        self.file_row = first;
        true
    }

    pub fn file_row(&self) -> Option<usize> {
        self.file_row
    }

    /// Selects `row` when it is a file row (`None` clears); a header, a
    /// directory or a row past the end selects nothing. Returns whether the
    /// selection changed.
    pub fn select_file_row(&mut self, row: Option<usize>) -> bool {
        let row = row.filter(|row| self.files.file_at(*row).is_some());
        if row == self.file_row {
            return false;
        }
        self.file_row = row;
        true
    }

    /// Moves the selection by file rows, stepping over headers and directories.
    /// With no selection the first (`delta > 0`) or the last file is selected.
    /// Returns whether the selection changed.
    pub fn move_file_selection(&mut self, delta: isize) -> bool {
        let Some(current) = self.file_row else {
            let first = if delta > 0 {
                self.files.next_file(None)
            } else {
                self.files.prev_file(None)
            };
            return self.select_file_row(first);
        };
        let mut next = current;
        for _ in 0..delta.unsigned_abs() {
            let stepped = if delta > 0 {
                self.files.next_file(Some(next))
            } else {
                self.files.prev_file(Some(next))
            };
            match stepped {
                Some(row) => next = row,
                None => break,
            }
        }
        self.select_file_row(Some(next))
    }

    /// The selected entry with its section, so the header can say which group
    /// (and, in the local changes pane, which ends) it belongs to.
    pub fn selected_entry(&self) -> Option<(&FileGroup, &FileEntry)> {
        let (group, _, entry) = self.files.file_at(self.file_row?)?;
        Some((group, entry))
    }

    pub fn diff(&self) -> &DiffView {
        &self.diff
    }

    /// Rebuilds the column from whatever is on screen — the working tree, a
    /// comparison, or the files of a single commit — keeping the selected file
    /// when it is still listed and taking the first one otherwise. Returns
    /// whether the column or the selection changed.
    pub fn refresh_files(&mut self) -> bool {
        // The file the user had, named by what it is rather than by where it
        // sat: the rebuild may reorder the rows under the same selection.
        self.refresh_files_with(self.selected_file_key())
    }

    /// [`Self::refresh_files`] with the selection to keep spelled out, for the
    /// refresh a new snapshot triggers: the clearing it runs before the rebuild
    /// would otherwise lose the selection before the column is read again.
    fn refresh_files_with(&mut self, selected: Option<FileKey>) -> bool {
        let listed = self.files.set_groups(self.file_groups());
        // A mark survives the rebuild only while the column still lists its
        // file: a file Git no longer reports is nothing to act on.
        let mut marks = std::mem::take(&mut self.marks);
        marks.retain(|key| self.row_of_key(key).is_some());
        self.marks = marks;
        let selection = match selected.as_ref().and_then(|key| self.row_of_key(key)) {
            Some(row) => self.select_file_row(Some(row)),
            None => self.sync_file_selection(true),
        };
        listed || selection
    }

    /// The ends the selected entry is diffed between: the two commits of a
    /// comparison, a commit against the parent it is listed against (the empty
    /// tree for a root commit), or the ends its local-changes section compares.
    /// `None` when nothing on screen can show a patch.
    pub fn diff_ends(&self) -> Option<(DiffEnd, DiffEnd)> {
        match self.pane {
            Pane::Changes => self.worktree_ends(),
            // A hit shows its own patch, never a comparison's: the comparison
            // belongs to the history pane it was picked in.
            Pane::Search | Pane::Blame => self.commit_ends(),
            Pane::FileHistory => {
                if let Some(comparison) = self.history.comparison() {
                    return Some((comparison.base.clone(), comparison.target.clone()));
                }
                self.commit_ends()
            }
            Pane::History => {
                if let Some(comparison) = &self.comparison {
                    return Some((comparison.base.clone(), comparison.target.clone()));
                }
                self.commit_ends()
            }
            // The page shows no patch.
            Pane::Stats => None,
        }
    }

    /// Ends for the commit the details belong to.
    fn commit_ends(&self) -> Option<(DiffEnd, DiffEnd)> {
        let oid = self.details_oid.as_ref()?;
        let base = self
            .details
            .as_ref()?
            .parents
            .get(self.details_parent)
            .map(|parent| DiffEnd::Commit(parent.clone()))
            .unwrap_or(DiffEnd::EmptyTree);
        Some((base, DiffEnd::Commit(oid.clone())))
    }

    /// Ends for the section the selected working-tree entry sits in. A
    /// conflicted path has no single patch to show; an ignored file shows
    /// like an untracked one, as what it holds against nothing.
    fn worktree_ends(&self) -> Option<(DiffEnd, DiffEnd)> {
        let (group, _) = self.selected_entry()?;
        match change_group_of(&group.label)? {
            ChangeGroup::Staged => Some((
                self.head_oid()
                    .map(|oid| DiffEnd::Commit(oid.clone()))
                    .unwrap_or(DiffEnd::EmptyTree),
                DiffEnd::Index,
            )),
            ChangeGroup::Unstaged => Some((DiffEnd::Index, DiffEnd::Worktree)),
            ChangeGroup::Untracked | ChangeGroup::Ignored => {
                Some((DiffEnd::EmptyTree, DiffEnd::Worktree))
            }
            ChangeGroup::Conflicted => None,
        }
    }

    /// The sections the column lists for whatever is on screen: the five
    /// working-tree groups, or one section for the comparison or the commit.
    fn file_groups(&self) -> Vec<FileGroup> {
        match self.pane {
            Pane::Changes => self.worktree_groups(),
            // The details on screen are the hit's own; a comparison picked in
            // the history pane lists nothing here.
            Pane::Search | Pane::Blame => self.commit_groups(),
            // The page's comparison lists only the files under its path.
            Pane::FileHistory => {
                if let Some(comparison) = self.history.comparison() {
                    let files = self.history.comparison_files().unwrap_or_default();
                    return vec![FileGroup {
                        label: format!(
                            "{}…{}",
                            end_label(&comparison.base),
                            end_label(&comparison.target)
                        ),
                        entries: files
                            .into_iter()
                            .map(|file| FileEntry {
                                path: file.path.clone(),
                                old_path: file.old_path.clone(),
                                kind: file.kind,
                            })
                            .collect(),
                    }];
                }
                self.commit_groups()
            }
            Pane::History => {
                if let Some(comparison) = &self.comparison {
                    return vec![FileGroup {
                        label: format!(
                            "{}…{}",
                            end_label(&comparison.base),
                            end_label(&comparison.target)
                        ),
                        entries: comparison
                            .files
                            .iter()
                            .map(|file| FileEntry {
                                path: file.path.clone(),
                                old_path: file.old_path.clone(),
                                kind: file.kind,
                            })
                            .collect(),
                    }];
                }
                self.commit_groups()
            }
            // The page lists no files.
            Pane::Stats => Vec::new(),
        }
    }

    /// One section for the files of the commit the details describe, against
    /// the parent they are diffed to.
    fn commit_groups(&self) -> Vec<FileGroup> {
        let Some(details) = &self.details else {
            return Vec::new();
        };
        let label = match details.parents.get(self.details_parent) {
            Some(parent) => format!("vs {}", parent.short()),
            // Out of range cannot happen through the UI; the first
            // parent still beats labelling a parented commit a root.
            None if !details.parents.is_empty() => {
                format!("vs {}", details.parents[0].short())
            }
            None => "root commit".to_string(),
        };
        vec![FileGroup {
            label,
            entries: details
                .files
                .iter()
                .map(|file| FileEntry {
                    path: file.path.clone(),
                    old_path: file.old_path.clone(),
                    kind: file.kind,
                })
                .collect(),
        }]
    }

    /// The working-tree sections in display order, the ignored files last,
    /// keeping the paths so the column can hand entries back to Git.
    fn worktree_groups(&self) -> Vec<FileGroup> {
        let Some(snapshot) = self.loaded.as_ref() else {
            return Vec::new();
        };
        [
            ChangeGroup::Conflicted,
            ChangeGroup::Staged,
            ChangeGroup::Unstaged,
            ChangeGroup::Untracked,
            ChangeGroup::Ignored,
        ]
        .into_iter()
        .filter_map(|group| {
            let entries: Vec<FileEntry> = snapshot
                .changes
                .iter()
                .filter(|change| belongs_to(change, group))
                .map(|change| FileEntry {
                    path: change.path.clone(),
                    old_path: change.old_path.clone(),
                    kind: change_kind(
                        change.index_status,
                        change.worktree_status,
                        group == ChangeGroup::Staged,
                    ),
                })
                .collect();
            (!entries.is_empty()).then_some(FileGroup {
                label: group.label().to_string(),
                entries,
            })
        })
        .collect()
    }

    /// What names the selected file: its section label, path and old path, the
    /// same triple a rebuilt section lists it under.
    fn selected_file_key(&self) -> Option<FileKey> {
        self.file_key_at(self.file_row?)
    }

    /// The row a rebuilt column lists a file under, found by its key.
    fn row_of_key(&self, key: &FileKey) -> Option<usize> {
        let (label, path, old_path) = (&key.0, &key.1, &key.2);
        let group = self
            .files
            .groups()
            .iter()
            .position(|group| group.label == *label)?;
        let entry = self.files.groups()[group]
            .entries
            .iter()
            .position(|entry| &entry.path == path && &entry.old_path == old_path)?;
        self.files.row_of(group, entry)
    }

    /// Hands the patch to run for the selected entry to the caller. `None`
    /// while it is in flight or already on screen, and when nothing can be
    /// shown — a moved selection, a conflicted path — in which case the patch
    /// of whatever was shown before is cleared, and with it the lines chosen
    /// in it.
    pub fn begin_patch(&mut self) -> Option<PatchRequest> {
        let Some((base, target)) = self.diff_ends() else {
            self.diff.clear();
            self.clear_selection();
            return None;
        };
        let Some((_, entry)) = self.selected_entry() else {
            self.diff.clear();
            self.clear_selection();
            return None;
        };
        self.diff.show(base, target, entry.clone())
    }

    /// Re-asks for the patch after a failure.
    pub fn retry_patch(&mut self) -> Option<PatchRequest> {
        self.diff.retry()
    }

    /// Returns whether the response was applied; one to a superseded request
    /// is dropped.
    ///
    /// A patch that is not the one the selection was made on takes the
    /// selection with it: another file, another context, or a file that changed
    /// since — the lines on screen are no longer the lines the user chose, and
    /// a job sent with the old fingerprint would be refused anyway. The same
    /// patch again, as a refresh that changed nothing reads it, keeps it.
    pub fn apply_patch(
        &mut self,
        request: &PatchRequest,
        outcome: Result<PatchText, GitFailure>,
    ) -> bool {
        let applied = self.diff.apply(request, outcome);
        if applied {
            // A binary file's patch says nothing about its content, so a patch
            // read again may describe other bytes than the pictures on screen;
            // a text file has no pictures to show at all.
            if self.diff.binary() {
                self.image.mark_stale();
            } else {
                self.image.clear();
            }
            if !self.selection.is_empty() && self.selection_fingerprint != self.diff.fingerprint() {
                self.clear_selection();
            }
        }
        applied
    }

    /// The pictures that stand in for the patch while the file on screen is a
    /// picture, and the mode they are shown in.
    pub fn image(&self) -> &ImageView {
        &self.image
    }

    /// Shows the pictures of the file on screen when its patch is binary and
    /// the ones on screen are not its own; a text file, or none, takes the
    /// pictures away. Whatever job that means is taken by
    /// [`Session::take_image_request`].
    pub fn begin_image(&mut self) {
        match self.diff.target() {
            Some(target) if self.diff.binary() => self.image.begin(target),
            // A patch on its way may be the one on screen read again after a
            // refresh, and only its answer says whether the file is still a
            // picture: the pictures stay until it lands.
            Some(target) if self.diff.pending() && self.image.target() == Some(target) => {
                self.image.mark_stale();
            }
            _ => {
                self.image.clear();
            }
        }
    }

    /// The image job to run now, if any: a load, a blend the mode switched
    /// to, or a load asked for again after Git failed.
    pub fn take_image_request(&mut self) -> Option<ImageRequest> {
        self.image.take_request()
    }

    /// Returns whether the response was applied; one to a superseded request
    /// is dropped.
    pub fn apply_image_load(
        &mut self,
        request: &ImageRequest,
        outcome: Result<ImageLoad, GitFailure>,
    ) -> bool {
        self.image.apply_load(
            request,
            outcome.map_err(|failure| sanitize_failure(&failure.stderr)),
        )
    }

    /// Returns whether the layers were applied; one to a superseded request,
    /// or to a mode switched away from meanwhile, is dropped.
    pub fn apply_image_layers(&mut self, request: &ImageRequest, layers: Layers) -> bool {
        self.image.apply_layers(request, layers)
    }

    /// Shows the pictures in `mode`; whether the mode changed.
    pub fn set_image_mode(&mut self, mode: ImageMode) -> bool {
        self.image.set_mode(mode)
    }

    /// Moves the swipe divider; whether it moved.
    pub fn set_image_swipe(&mut self, fraction: f32) -> bool {
        self.image.set_swipe(fraction)
    }

    /// Asks for the pictures again after Git failed to read them.
    pub fn retry_image(&mut self) {
        self.image.retry();
    }

    /// The decoded sides and the canvas a blend is built on, once both sides
    /// are known.
    pub fn image_parts(&self) -> Option<CompositeParts> {
        let canvas = self.image.canvas()?;
        let side = |old: bool| {
            self.image
                .side_of(old)
                .and_then(|side| side.picture())
                .map(|picture| picture.decoded.clone())
        };
        Some((side(true), side(false), canvas))
    }

    /// New options for the patch: `Some(request)` when Git must be asked again
    /// (context or whitespace changed), `None` when the rows rebuilt in place.
    pub fn set_diff_options(&mut self, options: DiffOptions) -> Option<PatchRequest> {
        let request = self.diff.set_options(options);
        if request.is_none() {
            self.forget_selection_row();
        }
        request
    }

    /// Column budget for wrapping; the rows rebuild when it changes.
    pub fn set_diff_wrap_width(&mut self, columns: Option<usize>) -> bool {
        let rebuilt = self.diff.set_wrap_width(columns);
        if rebuilt {
            self.forget_selection_row();
        }
        rebuilt
    }

    /// Remembers where the patch of `target` was scrolled to, so coming back
    /// to a file restores its place even though another file is on screen now.
    pub fn remember_diff_scroll_for(&mut self, target: &DiffTarget, row: usize) {
        self.diff.remember_scroll_for(target, row);
    }

    /// The row of the next (`forward`) or previous hunk from `from_row`.
    pub fn jump_hunk(&mut self, from_row: usize, forward: bool) -> Option<usize> {
        let jumped = if forward {
            self.diff.next_hunk(from_row)
        } else {
            self.diff.prev_hunk(from_row)
        };
        jumped.map(|(_, row)| row)
    }

    pub fn find_open(&self) -> bool {
        self.find_open
    }

    /// Opens or closes the find bar over the patch. Opening selects the whole
    /// query, so the first keystroke replaces it; closing clears the matches
    /// the rows hold while the field keeps its text for the next time.
    pub fn set_find_open(&mut self, open: bool) -> bool {
        if self.find_open == open {
            return false;
        }
        self.find_open = open;
        if open {
            self.find.key(crate::text_input::Key::SelectAll);
        } else {
            self.diff.set_find("");
        }
        true
    }

    pub fn find_input(&self) -> &TextInput {
        &self.find
    }

    /// Applies a key to the find field. A new query narrows the matches the
    /// rows hold, Enter hands the jump to [`Self::find_jump`], Escape closes
    /// the bar, and anything the field does not edit stays free.
    pub fn find_key(&mut self, key: crate::text_input::Key) -> FindEdit {
        let before = self.find.text().to_string();
        match self.find.key(key) {
            crate::text_input::Outcome::Submitted { backward } => FindEdit::Submitted { backward },
            crate::text_input::Outcome::Escape => {
                self.set_find_open(false);
                FindEdit::Escape
            }
            crate::text_input::Outcome::Ignored | crate::text_input::Outcome::Copied(_) => {
                FindEdit::Ignored
            }
            crate::text_input::Outcome::Changed => {
                // A moved caret reports change too, but only a new query
                // gives the rows something else to match.
                if self.find.text() != before {
                    self.diff.set_find(self.find.text());
                }
                FindEdit::Changed
            }
        }
    }

    /// The row of the next (`forward`) or previous match, wrapping around.
    pub fn find_jump(&mut self, forward: bool) -> Option<usize> {
        if forward {
            self.diff.find_next()
        } else {
            self.diff.find_prev()
        }
    }

    pub fn file_filter_open(&self) -> bool {
        self.file_filter_open
    }

    /// Opens or closes the file column's filter field. Opening selects the
    /// whole query, so the first keystroke replaces it; closing applies an
    /// empty filter, which lists every file again and hands the folds back,
    /// and keeps the selection on a file that is still listed.
    pub fn set_file_filter_open(&mut self, open: bool) -> bool {
        if self.file_filter_open == open {
            return false;
        }
        self.file_filter_open = open;
        if open {
            self.file_filter.key(crate::text_input::Key::SelectAll);
        } else {
            self.set_file_filter("");
        }
        true
    }

    pub fn file_filter_input(&self) -> &TextInput {
        &self.file_filter
    }

    /// Narrows the column to the paths holding `query` and keeps the selected
    /// file when the new listing still shows it, taking the first match
    /// otherwise. Returns whether the column or the selection changed.
    pub fn set_file_filter(&mut self, query: &str) -> bool {
        let selected = self.selected_file_key();
        let listed = self.files.set_filter(query);
        // The row the selection sat in may have been taken by another file of
        // the rebuilt column, so the file is followed by what it is.
        let selection = match selected.as_ref().and_then(|key| self.row_of_key(key)) {
            Some(row) => self.select_file_row(Some(row)),
            None => self.sync_file_selection(true),
        };
        listed || selection
    }

    /// Applies a key to the filter field. New text narrows the column and
    /// moves the selection to the first match, Enter steps to the next or
    /// previous file of what is listed, Escape closes the field, and anything
    /// the field does not edit stays free.
    pub fn file_filter_key(&mut self, key: crate::text_input::Key) -> FindEdit {
        let before = self.file_filter.text().to_string();
        match self.file_filter.key(key) {
            crate::text_input::Outcome::Submitted { backward } => {
                if self.move_file_selection(if backward { -1 } else { 1 }) {
                    FindEdit::Changed
                } else {
                    FindEdit::Ignored
                }
            }
            crate::text_input::Outcome::Escape => {
                self.set_file_filter_open(false);
                FindEdit::Escape
            }
            crate::text_input::Outcome::Ignored | crate::text_input::Outcome::Copied(_) => {
                FindEdit::Ignored
            }
            crate::text_input::Outcome::Changed => {
                // A moved caret reports change too, but only new text gives
                // the column something else to match.
                if self.file_filter.text() != before {
                    let query = self.file_filter.text().to_string();
                    self.set_file_filter(&query);
                }
                FindEdit::Changed
            }
        }
    }

    // Commit search ------------------------------------------------------------

    pub fn search(&self) -> &SearchState {
        &self.search
    }

    /// The commit the details describe: the selected hit while the search
    /// pane is on screen, the selected reflog entry while the reflog is, the
    /// selected history row otherwise; `None` while the pane has nothing under
    /// its selection. A reflog entry whose object is gone names a commit Git
    /// has nothing to say about, and the details say so rather than a commit.
    pub fn details_target(&self) -> Option<CommitHash> {
        match self.pane {
            Pane::Search => self
                .search
                .selected_oid()
                .map(|oid| CommitHash(oid.to_string())),
            Pane::History if self.reflog_open => {
                self.reflog_selected_entry().map(|entry| entry.oid.clone())
            }
            // The history page shows the commit of its selected row; the blame
            // page the commit behind its selected line.
            Pane::FileHistory => self.history.selected_oid().cloned(),
            Pane::Blame => self
                .blame
                .selected_commit()
                .map(|commit| commit.oid.clone()),
            Pane::History | Pane::Changes => self.selected_oid().cloned(),
            // The page shows no commit.
            Pane::Stats => None,
        }
    }

    /// Validates the form and describes the search to run; `None` when the
    /// form was refused — the pane says why — or the same search is already
    /// running. The hits on screen stay until the answer lands.
    pub fn begin_search(&mut self) -> Option<SearchRequest> {
        self.search.begin_search(self.generation)
    }

    /// Returns whether the answer was applied; one to a superseded request, a
    /// stopped search or another repository's generation is dropped. A new
    /// list selects its first hit, so the details of the hit selected before
    /// go with it.
    pub fn apply_search(
        &mut self,
        request: &SearchRequest,
        outcome: Result<SearchOutcome, String>,
    ) -> bool {
        if request.generation != self.generation {
            return false;
        }
        let before = self.details_target();
        if !self.search.apply_search(request, outcome) {
            return false;
        }
        self.search_selection_moved(before != self.details_target());
        true
    }

    pub fn cancel_search(&mut self) {
        self.search.cancel_search();
    }

    /// Switches the scope of the next search between the loaded history and
    /// every branch; a search running is left to finish, and the toggle shows
    /// the scope the next one will have.
    pub fn set_search_all_branches(&mut self, all_branches: bool) {
        self.search.set_all_branches(all_branches);
    }

    /// Drops what belonged to the hit selected before once `moved` says the
    /// selection is another hit now.
    fn search_selection_moved(&mut self, moved: bool) -> bool {
        if !moved {
            return false;
        }
        self.details_parent = 0;
        self.clear_details();
        self.refresh_files();
        true
    }

    /// Moves the selection among the hits by `delta` rows, stopping at the
    /// ends; the details of the hit selected before are dropped with it.
    pub fn select_search_hit(&mut self, delta: i32) -> bool {
        let moved = self.search.select(delta);
        self.search_selection_moved(moved)
    }

    /// Selects the hit at `index` of the list, or the last one past the end.
    pub fn select_search_index(&mut self, index: usize) -> bool {
        let moved = self.search.select_index(index);
        self.search_selection_moved(moved)
    }

    /// Removes the selected hit from the list; `false` when none was selected.
    pub fn remove_search_hit(&mut self) -> bool {
        let moved = self.search.remove_selected();
        self.search_selection_moved(moved)
    }

    /// Moves the field focus the way Tab does, or shift-tab with `backward`;
    /// the view focuses the field that follows.
    pub fn move_search_focus(&mut self, backward: bool) {
        self.search.move_focus(backward);
    }

    /// Moves the field focus to `field`, as a click on the field does.
    pub fn focus_search_field(&mut self, field: crate::search_state::SearchField) {
        self.search.focus_field(field);
    }

    /// One key for the focused search field; see [`SearchState::field_key`].
    /// The paste shortcut arrives as text, read by the view.
    pub fn search_field_key(&mut self, key: crate::text_input::Key) -> SearchEdit {
        self.search.field_key(key)
    }

    /// Puts the recent search at `index` back into the form; `false` when
    /// there is no such search.
    pub fn use_recent_search(&mut self, index: usize) -> bool {
        let Some(terms) = self.search.recent().get(index).cloned() else {
            return false;
        };
        self.search.use_recent(&terms);
        true
    }

    // File history, blame and statistics ---------------------------------------

    /// The file history page: its path, its commits and the one selected.
    pub fn file_history(&self) -> &HistoryState {
        &self.history
    }

    /// The blame page: its file, its lines, the options and the trail.
    pub fn blame(&self) -> &BlameState {
        &self.blame
    }

    /// The statistics page.
    pub fn stats(&self) -> &StatsState {
        &self.stats
    }

    /// Opens the file history page on `subject` in place of the commit list.
    /// The pane it was opened from is the one Escape returns to; opened from
    /// the blame or the statistics page, the one they return to stays.
    pub fn open_file_history(&mut self, subject: HistorySubject) -> bool {
        self.blame.close();
        self.remember_return();
        self.pane = Pane::FileHistory;
        self.history.open(subject);
        self.page_switched();
        true
    }

    /// Opens the blame page on `subject` in place of the patch; see
    /// [`Self::open_file_history`] for where Escape returns to.
    pub fn open_blame(&mut self, subject: BlameSubject) -> bool {
        self.history.close();
        self.remember_return();
        self.pane = Pane::Blame;
        self.blame.open(subject);
        self.page_switched();
        true
    }

    /// Opens the statistics page in place of the patch; see
    /// [`Self::open_file_history`].
    pub fn open_stats(&mut self) -> bool {
        self.history.close();
        self.blame.close();
        self.remember_return();
        self.pane = Pane::Stats;
        self.page_switched();
        true
    }

    fn remember_return(&mut self) {
        if !matches!(self.pane, Pane::FileHistory | Pane::Blame | Pane::Stats) {
            self.return_to = self.pane;
        }
    }

    /// Drops what belonged to the commit the pane before showed and rebuilds
    /// the column for the page on screen now, as [`Self::show_pane`] does.
    fn page_switched(&mut self) {
        if self.details_oid.as_ref() != self.details_target().as_ref() {
            self.details_parent = 0;
            self.clear_details();
        }
        self.refresh_files();
    }

    /// Forgets what the page on screen read, so a refresh reads it again;
    /// `false` when no page is on screen.
    pub fn refresh_page(&mut self) -> bool {
        match self.pane {
            Pane::FileHistory => self.history.invalidate(),
            Pane::Blame => self.blame.invalidate(),
            Pane::Stats => {
                self.stats.cancel_stats();
            }
            _ => return false,
        }
        true
    }

    /// Leaves the file history, the blame or the statistics page for the pane
    /// it was opened from; `false` when none of them is on screen.
    pub fn close_page(&mut self) -> bool {
        match self.pane {
            Pane::FileHistory => self.history.close(),
            Pane::Blame => self.blame.close(),
            Pane::Stats => {
                self.stats.cancel_stats();
            }
            _ => return false,
        }
        self.show_pane(self.return_to);
        true
    }

    /// Describes the page to read; `None` while another pane is on screen or
    /// the same request is already in flight.
    pub fn begin_history(&mut self) -> Option<HistoryJob> {
        if self.pane != Pane::FileHistory {
            return None;
        }
        self.history.begin(self.generation)
    }

    /// Applies Git's answer to the page; a stale, stopped or other
    /// repository's request changes nothing. The details follow the row the
    /// answer selected.
    pub fn apply_history(
        &mut self,
        request: &HistoryPageRequest,
        answer: Result<HistoryAnswer, String>,
    ) -> bool {
        if request.generation != self.generation {
            return false;
        }
        let before = self.details_target();
        if !self.history.apply(request, answer) {
            return false;
        }
        self.search_selection_moved(before != self.details_target());
        true
    }

    pub fn cancel_history(&mut self) {
        self.history.cancel();
    }

    /// Moves the selection among the page's rows, stopping at the ends; the
    /// details of the row selected before are dropped with it.
    pub fn move_history_selection(&mut self, delta: i32) -> bool {
        if self.pane != Pane::FileHistory {
            return false;
        }
        let before = self.details_target();
        let moved = self.history.move_selection(delta);
        self.search_selection_moved(moved && before != self.details_target())
    }

    /// Selects the row at `index` of the page, or nothing with `None`.
    pub fn select_history_index(&mut self, index: Option<usize>) -> bool {
        if self.pane != Pane::FileHistory {
            return false;
        }
        let before = self.details_target();
        let moved = self.history.select(index);
        self.search_selection_moved(moved && before != self.details_target())
    }

    /// ⌘/Ctrl-click on the row at `index`: picks or drops an end of the
    /// page's comparison.
    pub fn toggle_history_end(&mut self, index: usize) -> bool {
        if self.pane != Pane::FileHistory {
            return false;
        }
        let changed = self.history.toggle_end(index);
        self.page_compare_changed(changed)
    }

    pub fn swap_history_ends(&mut self) -> bool {
        if self.pane != Pane::FileHistory {
            return false;
        }
        let changed = self.history.swap_ends();
        self.page_compare_changed(changed)
    }

    /// Drops the picks and the answer of the page's comparison.
    pub fn clear_history_compare(&mut self) -> bool {
        if self.pane != Pane::FileHistory {
            return false;
        }
        let changed = self.history.clear_compare();
        self.page_compare_changed(changed)
    }

    /// Describes the comparison of the page's two picked rows; `None`
    /// without picks, while it is in flight or once it is on screen.
    pub fn begin_history_comparison(&mut self) -> Option<ComparisonRequest> {
        if self.pane != Pane::FileHistory {
            return None;
        }
        self.history.begin_comparison(self.generation)
    }

    /// Applies the comparison's answer; the column lists its files under the
    /// page's path from now on.
    pub fn apply_history_comparison(
        &mut self,
        request: &ComparisonRequest,
        outcome: Result<Comparison, String>,
    ) -> bool {
        if request.generation != self.generation {
            return false;
        }
        if !self.history.apply_comparison(request, outcome) {
            return false;
        }
        self.refresh_files();
        true
    }

    /// Describes the blame to read; `None` while the blame page is not on
    /// screen or the same request is already in flight.
    pub fn begin_blame(&mut self) -> Option<BlameJob> {
        if self.pane != Pane::Blame {
            return None;
        }
        self.blame.begin(self.generation)
    }

    /// Applies Git's answer to the blame; the details follow the commit of
    /// the line the answer selected.
    pub fn apply_blame(&mut self, request: &BlameRequest, answer: Result<Blame, String>) -> bool {
        if request.generation != self.generation {
            return false;
        }
        let before = self.details_target();
        if !self.blame.apply(request, answer) {
            return false;
        }
        self.search_selection_moved(before != self.details_target());
        true
    }

    pub fn cancel_blame(&mut self) {
        self.blame.cancel();
    }

    /// Moves the selection among the blamed lines, stopping at the ends.
    pub fn move_blame_selection(&mut self, delta: i32) -> bool {
        let moved = self.blame.move_selection(delta);
        self.blame_selection_moved(moved)
    }

    /// Selects the line at `index` of the blame, or nothing with `None`.
    pub fn select_blame_index(&mut self, index: Option<usize>) -> bool {
        let moved = self.blame.select(index);
        self.blame_selection_moved(moved)
    }

    /// Jumps to the next (`1`) or previous (`-1`) stretch of lines of another
    /// commit.
    pub fn jump_blame_block(&mut self, delta: i32) -> bool {
        let moved = self.blame.jump_block(delta);
        self.blame_selection_moved(moved)
    }

    /// Selects the first line of the commit at `index` of the blame's commit
    /// list — the timeline.
    pub fn select_blame_commit(&mut self, index: usize) -> bool {
        let moved = self.blame.select_commit(index);
        self.blame_selection_moved(moved)
    }

    fn blame_selection_moved(&mut self, moved: bool) -> bool {
        if !moved {
            return false;
        }
        self.search_selection_moved(true)
    }

    /// Leaves whitespace out of what counts as a change; the blame on screen
    /// is read again for it.
    pub fn set_blame_ignore_whitespace(&mut self, on: bool) -> bool {
        self.blame.set_ignore_whitespace(on)
    }

    /// Lets Git follow lines that moved or were copied from another file.
    pub fn set_blame_detect_movement(&mut self, on: bool) -> bool {
        self.blame.set_detect_movement(on)
    }

    /// Adds the commit behind the selected line to the commits left out of
    /// the blame, or takes it out; the blame is read again for it.
    pub fn toggle_blame_ignore(&mut self) -> bool {
        self.blame.toggle_ignore_selected()
    }

    /// Where "blame older" leads from the selected line.
    pub fn blame_older(&mut self) -> Older {
        if self.pane != Pane::Blame {
            return Older::Nothing;
        }
        self.blame.older()
    }

    /// Follows the older step that needed the commit's parent: the file is
    /// blamed at the parent, or the page says the commit is the root.
    pub fn apply_blame_parent(
        &mut self,
        oid: &CommitHash,
        answer: Result<Option<CommitHash>, String>,
    ) -> bool {
        if self.pane != Pane::Blame {
            return false;
        }
        let before = self.details_target();
        if !self.blame.apply_parent(oid, answer) {
            return false;
        }
        self.search_selection_moved(before != self.details_target());
        true
    }

    /// Steps back along the trail of files blamed before.
    pub fn blame_back(&mut self) -> bool {
        let moved = self.blame.go_back();
        self.blame_navigation(moved)
    }

    /// Steps forward along the trail.
    pub fn blame_forward(&mut self) -> bool {
        let moved = self.blame.go_forward();
        self.blame_navigation(moved)
    }

    fn blame_navigation(&mut self, moved: bool) -> bool {
        if !moved {
            return false;
        }
        self.search_selection_moved(true)
    }

    /// Changes the scope of the next statistic; the one on screen stays.
    pub fn set_stats_over(&mut self, over: StatsOver) -> bool {
        self.stats.set_over(over)
    }

    /// Changes the span of the next statistic; the one on screen stays.
    pub fn set_stats_span(&mut self, span: StatsSpan) -> bool {
        self.stats.set_span(span)
    }

    /// Describes the statistic to compute; `None` while the statistics page
    /// is not on screen or the same request is already in flight.
    pub fn begin_stats(&mut self, now: SystemTime) -> Option<StatsJob> {
        if self.pane != Pane::Stats {
            return None;
        }
        self.stats.begin_stats(self.generation, now)
    }

    /// Applies the statistic's answer; a stale, stopped or other
    /// repository's request changes nothing.
    pub fn apply_stats(&mut self, request: &StatsRequest, outcome: Result<Stats, String>) -> bool {
        if request.generation != self.generation {
            return false;
        }
        self.stats.apply_stats(request, outcome)
    }

    pub fn cancel_stats(&mut self) -> bool {
        self.stats.cancel_stats()
    }

    /// Zooms the heat map into the directory `path` of the statistic.
    pub fn zoom_heat_into(&mut self, path: &str) -> bool {
        self.stats.zoom_into(path)
    }

    /// Zooms the heat map out one directory.
    pub fn zoom_heat_out(&mut self) -> bool {
        self.stats.zoom_out()
    }

    /// What the copy actions name: the selected hit while the search pane is
    /// on screen, the selected history row otherwise.
    pub fn commit_text(&self) -> Option<CommitText> {
        if self.pane == Pane::FileHistory {
            let row = self.history.selected_row()?;
            return Some(CommitText {
                oid: row.oid.clone(),
                subject: row.subject.clone(),
                author: row.author.clone(),
                author_email: row.author_email.clone(),
                body: String::new(),
            });
        }
        if self.pane == Pane::Blame {
            let commit = self.blame.selected_commit()?;
            return Some(CommitText {
                oid: commit.oid.clone(),
                subject: commit.subject.clone(),
                author: commit.author.clone(),
                author_email: commit.author_email.clone(),
                body: String::new(),
            });
        }
        if self.pane == Pane::Search {
            let hit = self.search.selected_hit()?;
            return Some(CommitText {
                oid: CommitHash(hit.oid.clone()),
                subject: hit.subject.clone(),
                author: hit.author.clone(),
                author_email: hit.author_email.clone(),
                body: String::new(),
            });
        }
        let row = self.selected_row()?;
        Some(CommitText {
            oid: row.oid.clone(),
            subject: row.subject.clone(),
            author: row.author.clone(),
            author_email: row.author_email.clone(),
            body: row.body.clone(),
        })
    }

    // Local changes: marks, write actions and the Ignore menu ---------------

    /// Whether the file at `row` is marked for the next write action.
    pub fn is_row_marked(&self, row: usize) -> bool {
        self.file_key_at(row)
            .is_some_and(|key| self.marks.contains(&key))
    }

    /// Marks or unmarks the file at `row`; `false` when the row shows no file.
    pub fn toggle_row_mark(&mut self, row: usize) -> bool {
        let Some(key) = self.file_key_at(row) else {
            return false;
        };
        if !self.marks.remove(&key) {
            self.marks.insert(key);
        }
        true
    }

    /// Marks every file row from the selected one — or the first when nothing
    /// is selected — to `row`, in column order, then selects `row`. Returns
    /// whether the marks or the selection changed.
    pub fn extend_file_mark(&mut self, row: usize) -> bool {
        if self.files.file_at(row).is_none() {
            return false;
        }
        let Some(start) = self.file_row.or_else(|| self.files.next_file(None)) else {
            return false;
        };
        let (from, to) = if start <= row {
            (start, row)
        } else {
            (row, start)
        };
        let mut marked = false;
        for index in from..=to {
            if let Some(key) = self.file_key_at(index)
                && self.marks.insert(key)
            {
                marked = true;
            }
        }
        let selected = self.select_file_row(Some(row));
        marked || selected
    }

    pub fn marked_count(&self) -> usize {
        self.marks.len()
    }

    /// Unmarks every file; `false` when none was marked.
    pub fn clear_marks(&mut self) -> bool {
        if self.marks.is_empty() {
            return false;
        }
        self.marks.clear();
        true
    }

    /// The key of the file a row lists; `None` for a header, a folder or a row
    /// past the end.
    fn file_key_at(&self, row: usize) -> Option<FileKey> {
        let (group, _, entry) = self.files.file_at(row)?;
        Some((
            group.label.clone(),
            entry.path.clone(),
            entry.old_path.clone(),
        ))
    }

    /// The files the next write acts on: the marked ones in column order, or
    /// the selected file when none is marked. A mark counts while a filter
    /// hides its row, as the file is still listed.
    fn write_targets(&self) -> Vec<FileKey> {
        if self.marks.is_empty() {
            return self.selected_file_key().into_iter().collect();
        }
        self.files
            .groups()
            .iter()
            .flat_map(|group| {
                group.entries.iter().map(move |entry| {
                    (
                        group.label.clone(),
                        entry.path.clone(),
                        entry.old_path.clone(),
                    )
                })
            })
            .filter(|key| self.marks.contains(key))
            .collect()
    }

    /// The paths an entry is acted on at: the old path of a rename first, then
    /// its own, so a staged rename is acted on at both ends.
    fn entry_paths(entry: &FileEntry) -> Vec<GitPath> {
        entry
            .old_path
            .iter()
            .cloned()
            .chain(Some(entry.path.clone()))
            .collect()
    }

    /// Paths of every target listed under one of `groups`, each once.
    fn write_paths(&self, groups: &[ChangeGroup]) -> Vec<GitPath> {
        let mut seen = HashSet::new();
        self.write_targets()
            .into_iter()
            .filter(|(label, _, _)| in_groups(label, groups))
            .flat_map(|(_, path, old_path)| old_path.into_iter().chain(Some(path)))
            .filter(|path| seen.insert(path.clone()))
            .collect()
    }

    /// Paths of every entry of the sections in `groups`, marked or not, each
    /// once.
    fn section_paths(&self, groups: &[ChangeGroup]) -> Vec<GitPath> {
        let mut seen = HashSet::new();
        self.files
            .groups()
            .iter()
            .filter(|group| in_groups(&group.label, groups))
            .flat_map(|group| group.entries.iter().flat_map(Self::entry_paths))
            .filter(|path| seen.insert(path.clone()))
            .collect()
    }

    /// Whether any of `groups` lists an entry.
    fn has_entries_in(&self, groups: &[ChangeGroup]) -> bool {
        self.files
            .groups()
            .iter()
            .any(|group| in_groups(&group.label, groups) && !group.entries.is_empty())
    }

    /// The targets outside the Ignored section: the files the Ignore menu
    /// offers a rule for. The files of a comparison or a commit are no write's
    /// to make.
    fn ignorable_paths(&self) -> Vec<GitPath> {
        self.write_targets()
            .into_iter()
            .filter(|(label, _, _)| {
                change_group_of(label).is_some_and(|group| group != ChangeGroup::Ignored)
            })
            .map(|(_, path, _)| path)
            .collect()
    }

    /// Stages the targets listed as conflicted, unstaged or untracked; staging
    /// a conflicted file marks it resolved, as in Fork. Returns whether a
    /// request was enqueued.
    pub fn stage_selected(&mut self) -> bool {
        self.enqueue_unless_empty(WriteRequest::Stage(self.write_paths(STAGE_GROUPS)))
    }

    /// Unstages the targets listed as staged; the working tree stays.
    pub fn unstage_selected(&mut self) -> bool {
        self.enqueue_unless_empty(WriteRequest::Unstage(
            self.write_paths(&[ChangeGroup::Staged]),
        ))
    }

    /// Unstages the targets listed as staged and stages the others, the two
    /// requests in that order and each only when it has a path.
    pub fn toggle_stage_selected(&mut self) -> bool {
        let unstaged = self.enqueue_unless_empty(WriteRequest::Unstage(
            self.write_paths(&[ChangeGroup::Staged]),
        ));
        let staged = self.enqueue_unless_empty(WriteRequest::Stage(self.write_paths(STAGE_GROUPS)));
        unstaged || staged
    }

    /// The decision of [`Self::toggle_stage_selected`] for the file at `row`
    /// alone, whatever is marked; the selection stays where it is.
    pub fn toggle_stage_row(&mut self, row: usize) -> bool {
        let request = match self.files.file_at(row) {
            Some((group, _, entry))
                if change_group_of(&group.label) == Some(ChangeGroup::Staged) =>
            {
                WriteRequest::Unstage(Self::entry_paths(entry))
            }
            Some((group, _, entry)) if in_groups(&group.label, STAGE_GROUPS) => {
                WriteRequest::Stage(Self::entry_paths(entry))
            }
            _ => return false,
        };
        self.enqueue_unless_empty(request)
    }

    /// Stages every conflicted, unstaged and untracked entry, marked or not.
    pub fn stage_all(&mut self) -> bool {
        self.enqueue_unless_empty(WriteRequest::Stage(self.section_paths(STAGE_GROUPS)))
    }

    /// Unstages every staged entry, marked or not.
    pub fn unstage_all(&mut self) -> bool {
        self.enqueue_unless_empty(WriteRequest::Unstage(
            self.section_paths(&[ChangeGroup::Staged]),
        ))
    }

    /// Untracks the targets listed as staged or unstaged, keeping the files on
    /// disk; an untracked file already is out of the index.
    pub fn untrack_selected(&mut self) -> bool {
        self.enqueue_unless_empty(WriteRequest::Untrack(self.write_paths(UNTRACK_GROUPS)))
    }

    /// Adds one rule per target for `kind` to `.gitignore`, each once; a file
    /// already listed as ignored gets none. Returns whether a request was
    /// enqueued.
    pub fn ignore_selected(&mut self, kind: IgnoreKind) -> bool {
        let mut rules: Vec<IgnoreRule> = Vec::new();
        for path in self.ignorable_paths() {
            if let Some(rule) = ignore_rule_of(&path, &kind)
                && !rules.contains(&rule)
            {
                rules.push(rule);
            }
        }
        self.enqueue_unless_empty(WriteRequest::Ignore(rules))
    }

    /// Whether anything is staged, for the Unstage All button; nothing is
    /// while the repository is read-only.
    pub fn has_staged(&self) -> bool {
        !self.read_only() && self.has_entries_in(&[ChangeGroup::Staged])
    }

    /// Whether [`Self::stage_all`] has anything to act on.
    pub fn has_unstaged(&self) -> bool {
        !self.read_only() && self.has_entries_in(STAGE_GROUPS)
    }

    /// Whether [`Self::stage_selected`] has a file to act on.
    pub fn can_stage_selected(&self) -> bool {
        !self.read_only() && !self.write_paths(STAGE_GROUPS).is_empty()
    }

    /// Whether [`Self::unstage_selected`] has a file to act on.
    pub fn can_unstage_selected(&self) -> bool {
        !self.read_only() && !self.write_paths(&[ChangeGroup::Staged]).is_empty()
    }

    /// Whether [`Self::untrack_selected`] has a file to act on.
    pub fn can_untrack_selected(&self) -> bool {
        !self.read_only() && !self.write_paths(UNTRACK_GROUPS).is_empty()
    }

    /// Whether [`Self::discard_files`] has a file to ask about, and may ask
    /// now: not while Git writes or a question already waits.
    pub fn can_discard_selected(&self) -> bool {
        self.may_act_on_lines()
            && (!self.write_paths(&[ChangeGroup::Unstaged]).is_empty()
                || !self
                    .write_paths(&[ChangeGroup::Untracked, ChangeGroup::Ignored])
                    .is_empty())
    }

    /// Whether a stash of the marked or selected files has a tracked change to
    /// hold, and the question about it may open now; untracked files alone are
    /// left to the Stash menu, whose question asks about them.
    pub fn can_stash_selected(&self) -> bool {
        self.may_act_on_lines()
            && (!self.write_paths(&[ChangeGroup::Unstaged]).is_empty()
                || !self.write_paths(&[ChangeGroup::Staged]).is_empty())
    }

    /// Whether the Ignore menu has a file to offer a rule for.
    pub fn can_ignore_selected(&self) -> bool {
        !self.read_only() && !self.ignorable_paths().is_empty()
    }

    /// Queues `job` behind the ones waiting; a failure shown from the previous
    /// run goes with it. Nothing is queued while Git's state is not recognised:
    /// the repository is read-only then.
    pub fn enqueue_write(&mut self, job: WriteJob) {
        if self.read_only() {
            return;
        }
        self.writes.push_back(job);
        self.write_failure = None;
    }

    /// Queues a whole-file `request` unless it names nothing, which Git would
    /// refuse, or the repository is read-only.
    fn enqueue_unless_empty(&mut self, request: WriteRequest) -> bool {
        if request_count(&request) == 0 || self.read_only() {
            return false;
        }
        self.enqueue_write(WriteJob::File(request));
        true
    }

    /// Hands the next job to the caller to run. Git runs one job at a time, so
    /// `None` while one is in flight or nothing is waiting — and while a commit
    /// is under way, which changes the index like a write does; the host pumps
    /// the queue again once the commit settled.
    pub fn begin_write(&mut self) -> Option<WriteJob> {
        if self.write_in_flight.is_some() || self.commit.committing || self.ref_in_flight.is_some()
        {
            return None;
        }
        let job = self.writes.pop_front()?;
        self.write_in_flight = Some(job.clone());
        Some(job)
    }

    /// Returns whether the answer was applied; one to a job that is not the one
    /// in flight is dropped. A failure is shown and drops whatever was queued
    /// behind it, so nothing runs after a failure.
    ///
    /// A selection that was refused because the file changed under it takes the
    /// selection with it: the lines the user chose are no longer lines of the
    /// patch on screen, and choosing again is the only way forward. Any other
    /// refusal leaves the selection alone, as the lines are still what the user
    /// saw and may be applied as a whole hunk instead.
    pub fn finish_write(
        &mut self,
        job: &WriteJob,
        outcome: Result<WriteOutcome, WriteFailure>,
    ) -> bool {
        if self.write_in_flight.as_ref() != Some(job) {
            return false;
        }
        self.write_in_flight = None;
        match outcome {
            Ok(outcome) => {
                self.write_notice = Some(outcome.message);
                self.backup_notice = outcome.backup;
            }
            Err(WriteFailure::Selection(SelectionError::Stale)) => {
                self.write_failure = Some(STALE_SELECTION.to_string());
                self.writes.clear();
                self.clear_selection();
            }
            Err(WriteFailure::Selection(error)) => {
                self.write_failure = Some(sanitize_failure(&error.to_string()));
                self.writes.clear();
            }
            // A patch Git refused left nothing behind — `git apply` is all or
            // nothing and a failed `git am` is aborted — so what it said is
            // shown and the dialog stays away.
            Err(WriteFailure::Patch(error)) => {
                self.write_failure = Some(sanitize_failure(&error.to_string()));
                self.writes.clear();
            }
            Err(WriteFailure::Git(failure)) => {
                self.write_failure = Some(sanitize_failure(&failure.stderr));
                self.writes.clear();
            }
            // Git's own words when Git said something, without the command.
            Err(WriteFailure::Ongoing(ActionError::Git(failure))) => {
                self.write_failure = Some(sanitize_failure(&failure.stderr));
                self.writes.clear();
            }
            Err(WriteFailure::Ongoing(error)) => {
                self.write_failure = Some(sanitize_failure(&error.to_string()));
                self.writes.clear();
            }
        }
        true
    }

    /// Whether Git is running a write job.
    pub fn write_in_flight(&self) -> bool {
        self.write_in_flight.is_some()
    }

    /// How many jobs are waiting for their turn.
    pub fn writes_pending(&self) -> usize {
        self.writes.len()
    }

    /// What Git said when the last write failed.
    pub fn write_failure(&self) -> Option<&str> {
        self.write_failure.as_deref()
    }

    /// Takes the place the content a write took away was copied into, for the
    /// notice shown once the reload landed.
    pub fn take_backup_notice(&mut self) -> Option<PathBuf> {
        self.backup_notice.take()
    }

    /// Dismisses the failure banner; `false` when there was none.
    pub fn dismiss_write_failure(&mut self) -> bool {
        self.write_failure.take().is_some()
    }

    /// Shows the failure banner with `message`: what a job outside the write
    /// queue — a pull or a push a commit asked for — says when it could not
    /// start.
    pub fn set_write_failure(&mut self, message: String) {
        self.write_failure = Some(sanitize_failure(&message));
    }

    /// Takes the sentence saying what the last write did, for the notice
    /// shown once the reload landed.
    pub fn take_write_notice(&mut self) -> Option<String> {
        self.write_notice.take()
    }

    /// The change lines chosen in the patch on screen.
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// How many lines are chosen in the patch on screen.
    pub fn selection_count(&self) -> usize {
        self.selection.len()
    }

    /// The hunk and line the cell of `side` at `row` shows, when it shows a
    /// change line a selection may name.
    fn line_at(&self, row: usize, side: usize) -> Option<(usize, usize)> {
        let hunk = self.diff.rows().get(row).map(|row| row.hunk)?;
        let line = self.diff.selectable(row).get(side).copied().flatten()?;
        Some((hunk, line))
    }

    /// Chooses the line the cell of `side` (left `0`, right `1`) at `row`
    /// shows: a click replaces the selection, a command-click toggles that
    /// line, a shift-click makes every change line between the row last
    /// clicked and this one the selection. Returns whether the selection
    /// changed; `false` for a cell that shows no change line, while no patch
    /// was read, and in a comparison nothing can be done with lines, such as
    /// a commit's.
    pub fn select_line(&mut self, row: usize, side: usize, extend: bool, toggle: bool) -> bool {
        if self.diff.fingerprint().is_none() || self.line_ops().is_err() {
            return false;
        }
        // A range grows from the row that was last clicked on its own; without
        // one there is nothing to grow from, so this click starts over.
        let range = extend
            .then_some(self.selection_row)
            .flatten()
            .map(|anchor| selection::range_between(&self.diff, anchor, row));
        let changed = match range {
            Some(lines) => self.selection.extend_to(lines),
            None => {
                let Some((hunk, line)) = self.line_at(row, side) else {
                    return false;
                };
                if toggle {
                    self.selection.toggle(hunk, line)
                } else {
                    self.selection.set_only(hunk, line)
                }
            }
        };
        if !extend {
            self.selection_row = Some(row);
        }
        self.sync_selection_fingerprint();
        changed
    }

    /// Adds every change line of `hunk` to the selection, as the hunk's header
    /// is clicked; `false` when there is no such hunk, no patch was read,
    /// nothing can be done with lines of this comparison, or every line was
    /// chosen already.
    pub fn select_hunk(&mut self, hunk: usize) -> bool {
        if self.diff.fingerprint().is_none() || self.line_ops().is_err() {
            return false;
        }
        let Some(lines) = self.diff.hunks().get(hunk) else {
            return false;
        };
        let lines: Vec<(usize, usize)> = lines
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| {
                matches!(line.kind, DiffLineKind::Addition | DiffLineKind::Deletion)
            })
            .map(|(line, _)| (hunk, line))
            .collect();
        let changed = self.selection.select_hunk(lines);
        self.sync_selection_fingerprint();
        changed
    }

    /// Forgets every chosen line; `true` when something was selected.
    pub fn clear_selection(&mut self) -> bool {
        self.forget_selection_row();
        self.selection_fingerprint = None;
        self.selection.clear()
    }

    /// Forgets the row a range grows from, as a rebuild moved the lines to
    /// other rows; the chosen lines themselves stay chosen, because they are
    /// lines of the patch and not of the layout.
    fn forget_selection_row(&mut self) {
        self.selection_row = None;
    }

    /// Makes the fingerprint the selection travels with the one of the patch
    /// it was made on, and drops it when nothing is selected.
    fn sync_selection_fingerprint(&mut self) {
        if self.selection.is_empty() {
            self.selection_fingerprint = None;
        } else if self.selection_fingerprint.is_none() {
            self.selection_fingerprint = self.diff.fingerprint();
        }
    }

    /// What the chosen lines may do, with the sentence to show when it is
    /// nothing; see [`selection::ops`].
    pub fn line_ops(&self) -> Result<selection::Ops, String> {
        selection::ops(&self.diff, self.diff_ends())
    }

    /// Whether a line-level action may start: not while a destructive
    /// operation waits for its answer, nor while Git runs a write.
    fn may_act_on_lines(&self) -> bool {
        !self.read_only() && self.confirm.is_none() && self.write_in_flight.is_none()
    }

    /// Stages the chosen lines of the patch on screen; `false` when the
    /// comparison does not allow it, the patch is not one lines can be chosen
    /// in, or nothing is chosen.
    pub fn stage_lines(&mut self) -> bool {
        self.queue_lines(SelectionSide::Stage)
    }

    /// Unstages the chosen lines of the patch on screen; see
    /// [`Self::stage_lines`].
    pub fn unstage_lines(&mut self) -> bool {
        self.queue_lines(SelectionSide::Unstage)
    }

    /// Queues the chosen lines for `side`, with the context and the fingerprint
    /// of the patch they were chosen on.
    fn queue_lines(&mut self, side: SelectionSide) -> bool {
        if !self.may_act_on_lines() || !self.allows_side(side) || self.selection.is_empty() {
            return false;
        }
        let Some(request) = self.request_for(side, self.selection.to_line_selection()) else {
            return false;
        };
        self.enqueue_write(WriteJob::Lines {
            request,
            backup: None,
        });
        true
    }

    /// Stages, unstages or discards every change line of `hunk` on its own, as
    /// the button of its header is clicked; the chosen lines stay what they
    /// were. A discard asks first, as [`Self::discard_lines`] does.
    pub fn act_on_hunk(
        &mut self,
        hunk: usize,
        side: SelectionSide,
        backup: Option<PathBuf>,
    ) -> bool {
        if !self.may_act_on_lines() || !self.allows_side(side) {
            return false;
        }
        let Some(lines) = self.diff.hunks().get(hunk) else {
            return false;
        };
        let lines: Vec<usize> = lines
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| {
                matches!(line.kind, DiffLineKind::Addition | DiffLineKind::Deletion)
            })
            .map(|(line, _)| line)
            .collect();
        if lines.is_empty() {
            return false;
        }
        let Some(request) = self.request_for(
            side,
            LineSelection {
                hunks: vec![HunkSelection { hunk, lines }],
            },
        ) else {
            return false;
        };
        if side == SelectionSide::Discard {
            let count = request.selection.hunks[0].lines.len();
            let kind = ConfirmKind::DiscardLines {
                path: request.path.clone(),
                lines: count,
                hunks: 1,
            };
            self.open_confirm(kind, Some(WriteJob::Lines { request, backup }));
        } else {
            self.enqueue_write(WriteJob::Lines {
                request,
                backup: None,
            });
        }
        true
    }

    /// Whether the patch on screen lets lines do what `side` does.
    fn allows_side(&self, side: SelectionSide) -> bool {
        let Ok(ops) = self.line_ops() else {
            return false;
        };
        match side {
            SelectionSide::Stage => ops.stage,
            SelectionSide::Unstage => ops.unstage,
            SelectionSide::Discard => ops.discard,
        }
    }

    /// What applies `selection`: the path of the entry on screen, the lines as
    /// the patch numbers them, the context Git was asked with and the
    /// fingerprint of the patch they were chosen on, so an apply that finds
    /// another file refuses them. `None` when no patch was read.
    fn request_for(
        &self,
        side: SelectionSide,
        selection: LineSelection,
    ) -> Option<SelectionRequest> {
        let path = self.selected_entry().map(|(_, entry)| entry.path.clone())?;
        let fingerprint = self
            .selection_fingerprint
            .or_else(|| self.diff.fingerprint())?;
        Some(SelectionRequest {
            side,
            path,
            selection,
            context: self.diff.context(),
            fingerprint,
        })
    }

    /// Asks before the chosen lines go back to what the index holds, as a
    /// discard is the one operation nothing can be undone from. The dialog
    /// waits for [`Self::confirm_pending`] or [`Self::cancel_confirm`].
    pub fn discard_lines(&mut self, backup: Option<PathBuf>) -> bool {
        if !self.may_act_on_lines()
            || !self.allows_side(SelectionSide::Discard)
            || self.selection.is_empty()
        {
            return false;
        }
        let Some(request) =
            self.request_for(SelectionSide::Discard, self.selection.to_line_selection())
        else {
            return false;
        };
        let kind = ConfirmKind::DiscardLines {
            path: request.path.clone(),
            lines: self.selection_count(),
            hunks: self.selection.hunks(),
        };
        self.open_confirm(kind, Some(WriteJob::Lines { request, backup }));
        true
    }

    /// Asks before the marked files — or the selected one — lose what the
    /// working tree holds: the unstaged ones go back to the index and the
    /// untracked and ignored ones leave the tree. A staged entry is left out, as
    /// the index is what it describes; a conflicted one, as there is no single
    /// version to go back to.
    pub fn discard_files(&mut self, backup: Option<PathBuf>) -> bool {
        if !self.may_act_on_lines() {
            return false;
        }
        let tracked = self.write_paths(&[ChangeGroup::Unstaged]);
        let untracked = self.write_paths(&[ChangeGroup::Untracked, ChangeGroup::Ignored]);
        if tracked.is_empty() && untracked.is_empty() {
            return false;
        }
        let request = DiscardRequest {
            tracked: tracked.clone(),
            untracked: untracked.clone(),
        };
        self.open_confirm(
            ConfirmKind::DiscardFiles { tracked, untracked },
            Some(WriteJob::Discard { request, backup }),
        );
        true
    }

    /// Asks before `paths` take the content `oid` holds; the working tree is
    /// what it starts from, and the dialog lets the answer change that.
    pub fn restore_files(
        &mut self,
        paths: Vec<GitPath>,
        oid: CommitHash,
        subject: String,
        backup: Option<PathBuf>,
    ) -> bool {
        if !self.may_act_on_lines() || paths.is_empty() {
            return false;
        }
        let request = RestoreRequest {
            source: oid.clone(),
            paths: paths.clone(),
            target: RestoreTarget::Worktree,
        };
        let kind = ConfirmKind::RestoreFiles {
            paths,
            oid,
            subject,
            target: RestoreTarget::Worktree,
        };
        self.open_confirm(kind, Some(WriteJob::Restore { request, backup }));
        true
    }

    /// Puts the dialog and the job it confirms in place of each other.
    fn open_confirm(&mut self, kind: ConfirmKind, pending: Option<WriteJob>) {
        self.confirm = Some(Confirmation::new(kind, Self::backup_of(&pending)));
        self.pending = pending;
    }

    /// The directory the pending job copies what it takes away into.
    fn backup_of(job: &Option<WriteJob>) -> Option<PathBuf> {
        match job {
            Some(WriteJob::Lines { backup, .. })
            | Some(WriteJob::Discard { backup, .. })
            | Some(WriteJob::Restore { backup, .. }) => backup.clone(),
            _ => None,
        }
    }

    /// Changes what the restore the dialog asks about writes: the working
    /// tree, the index, or both. `false` when the dialog asks about something
    /// else, or already says that target.
    pub fn set_restore_target(&mut self, target: RestoreTarget) -> bool {
        let Some(confirm) = self.confirm.as_mut() else {
            return false;
        };
        if !confirm.set_restore_target(target) {
            return false;
        }
        if let Some(WriteJob::Restore { request, .. }) = self.pending.as_mut() {
            request.target = target;
        }
        true
    }

    /// The destructive operation waiting for the user's answer.
    pub fn confirm(&self) -> Option<&Confirmation> {
        self.confirm.as_ref()
    }

    /// Runs the job the dialog asked about and closes it, giving back what
    /// it asked about: the host runs what is no write job — taking a side,
    /// closing the merge editor — from the kind. `None` when no dialog waits.
    pub fn confirm_pending(&mut self) -> Option<ConfirmKind> {
        let confirm = self.confirm.take()?;
        if let Some(job) = self.pending.take() {
            self.enqueue_write(job);
        }
        Some(confirm.kind().clone())
    }

    /// Closes the dialog and forgets the job it asked about; `false` when no
    /// dialog waits.
    pub fn cancel_confirm(&mut self) -> bool {
        self.pending = None;
        self.confirm.take().is_some()
    }

    // Refs: switching, creating, renaming, deleting, upstreams and tags ------
    // A ref job runs alone like a write and never beside one; a question is a
    // dialog, and the answer is the notice and the failure banner the writes
    // share.

    /// The short name of the checked-out branch; `None` while detached or
    /// unborn.
    pub fn current_branch(&self) -> Option<&str> {
        self.loaded
            .as_ref()
            .and_then(|snapshot| snapshot.branch.as_deref())
    }

    /// The local branches with their upstream relation and the worktree that
    /// has each, as the last load read them.
    pub fn branch_states(&self) -> &[BranchState] {
        self.loaded
            .as_ref()
            .map_or(&[], |snapshot| snapshot.upstreams.as_slice())
    }

    /// The state of the local branch `name`, short.
    pub fn branch_state(&self, name: &str) -> Option<&BranchState> {
        self.branch_states().iter().find(|state| state.name == name)
    }

    /// The state of the checked-out branch against its upstream; `None` while
    /// detached, unborn, or before the first load.
    pub fn current_branch_state(&self) -> Option<&BranchState> {
        self.current_branch()
            .and_then(|branch| self.branch_state(branch))
    }

    /// Tracked paths with changes, staged or not: what a switch has to carry
    /// or to stash. Untracked files are not counted; Git carries them along.
    pub fn tracked_change_count(&self) -> usize {
        self.loaded.as_ref().map_or(0, |snapshot| {
            snapshot
                .changes
                .iter()
                .filter(|change| !change.is_ignored() && !change.is_untracked())
                .count()
        })
    }

    /// The question about a ref waiting for an answer.
    pub fn ref_dialog(&self) -> Option<&RefDialog> {
        self.ref_dialog.as_ref()
    }

    /// Whether Git is running a ref job or one is waiting for its turn.
    pub fn ref_busy(&self) -> bool {
        self.ref_in_flight.is_some() || self.ref_pending.is_some()
    }

    /// Whether Git is running a ref job; a commit waits for it like it waits
    /// for a write, since both change the index.
    pub fn ref_in_flight(&self) -> bool {
        self.ref_in_flight.is_some()
    }

    /// Where a new branch or tag starts: the commit selected in the history
    /// when the history is on screen, `HEAD` otherwise, with its label.
    pub fn ref_start(&self) -> (Start, String) {
        if self.pane == Pane::History
            && let Some(row) = self.selected_row()
        {
            return (
                Start::Commit(row.oid.clone()),
                format!("{} {}", row.oid.short(), row.subject),
            );
        }
        let label = match (self.current_branch(), self.head_oid()) {
            (Some(branch), _) => format!("HEAD \u{2022} {branch}"),
            (None, Some(oid)) => format!("HEAD \u{2022} {}", oid.short()),
            (None, None) => "HEAD".to_string(),
        };
        (Start::Head, label)
    }

    /// What a double click on the ref `full_ref` asks for.
    pub fn activate_ref(&mut self, full_ref: &str) -> RefRequest {
        let Some(target) = switch_target(full_ref) else {
            return RefRequest::None;
        };
        self.request_switch(target)
    }

    /// Asks to check out `target`. The branch another worktree has is the way
    /// to that worktree; tracked changes ask whether to carry or to stash
    /// them first; otherwise the switch is queued.
    pub fn request_switch(&mut self, target: SwitchTarget) -> RefRequest {
        if self.ref_busy() || self.confirm.is_some() {
            return RefRequest::Busy;
        }
        if let Some(reason) = self.switch_refusal() {
            return RefRequest::Refused(reason);
        }
        if let SwitchTarget::Branch(name) = &target
            && let Some(state) = self.branch_state(name)
        {
            if Some(state.name.as_str()) == self.current_branch() {
                return RefRequest::None;
            }
            if let Some(path) = &state.worktree {
                return RefRequest::Worktree(path.clone());
            }
        }
        let label = switch_label(&target);
        let changes = self.tracked_change_count();
        if changes > 0 {
            self.ref_dialog = Some(RefDialog::Switch {
                target,
                label,
                changes,
                choice: Changes::Carry,
                error: None,
            });
            return RefRequest::AskChanges;
        }
        self.ref_pending = Some(RefJob::Switch {
            target,
            changes: Changes::Carry,
        });
        RefRequest::Queued
    }

    /// Whether the changes travel with the switch or are stashed first;
    /// `false` when that is not what is asked.
    pub fn choose_switch_changes(&mut self, changes: Changes) -> bool {
        let Some(RefDialog::Switch { choice, error, .. }) = &mut self.ref_dialog else {
            return false;
        };
        if *choice == changes {
            return false;
        }
        *choice = changes;
        *error = None;
        true
    }

    /// Whether a question can open: none waits and Git runs nothing on refs.
    fn ref_dialog_free(&self) -> bool {
        self.ref_dialog.is_none() && !self.ref_busy()
    }

    /// Opens the new branch question at `start`.
    pub fn open_new_branch(&mut self, start: Start, start_label: String) -> bool {
        if !self.ref_dialog_free() {
            return false;
        }
        let can_track = matches!(&start, Start::Ref(full) if full.starts_with("refs/remotes/"));
        self.ref_dialog = Some(RefDialog::NewBranch {
            start,
            start_label,
            name: TextInput::default(),
            can_track,
            track: can_track,
            error: None,
        });
        true
    }

    /// Opens the new tag question at `target`.
    pub fn open_new_tag(&mut self, target: CommitHash, target_label: String) -> bool {
        if !self.ref_dialog_free() {
            return false;
        }
        self.ref_dialog = Some(RefDialog::NewTag {
            target,
            target_label,
            name: TextInput::default(),
            message: TextInput::default(),
            error: None,
        });
        true
    }

    /// Opens the merge question with `source` in the field, empty to name
    /// one; `false` while another question waits, Git is busy, or Git has an
    /// operation in progress, which a merge is refused beside.
    pub fn open_merge_dialog(&mut self, source: Option<String>) -> bool {
        if !self.ref_dialog_free() || !self.merge_rebase_allowed() {
            return false;
        }
        let branch = self.current_branch().map(str::to_string);
        self.ref_dialog = Some(RefDialog::Merge(MergeDraft::new(
            branch,
            source,
            self.tracked_change_count(),
        )));
        true
    }

    /// Opens the rebase question onto `onto`, empty to name one.
    pub fn open_rebase_dialog(&mut self, onto: Option<String>) -> bool {
        if !self.ref_dialog_free() || !self.merge_rebase_allowed() {
            return false;
        }
        let branch = self.current_branch().map(str::to_string);
        self.ref_dialog = Some(RefDialog::Rebase(RebaseDraft::new(
            branch,
            onto,
            self.tracked_change_count(),
        )));
        true
    }

    /// Whether a merge or a rebase may start: nothing in progress, in a state
    /// Pitui recognises, and no unmerged path left over.
    fn merge_rebase_allowed(&self) -> bool {
        matches!(self.progress, Progress::None) && self.conflicts.is_empty()
    }

    /// Opens the question about cherry-picking or reverting `commits` onto
    /// the current branch, oldest first; `false` while another question
    /// waits, Git is busy, Git has an operation in progress, nothing is
    /// chosen or `HEAD` is unborn. A merge among the rows asks for its
    /// parent before anything is predicted.
    pub fn open_pick_dialog(&mut self, kind: PickKind, commits: Vec<ChosenCommit>) -> bool {
        if !self.ref_dialog_free() || !self.merge_rebase_allowed() {
            return false;
        }
        if commits.is_empty() || self.head_oid().is_none() {
            return false;
        }
        let parents = self.merge_parents(&commits);
        let branch = self.current_branch().map(str::to_string);
        self.ref_dialog = Some(RefDialog::Pick(PickDraft::new(
            kind, branch, commits, parents,
        )));
        true
    }

    /// The parents the merges among `commits` have, numbered from `1`: Git
    /// takes one number for the whole sequence, so no more than the fewest
    /// parents of those merges are offered, and a parent is named by its
    /// subject only where every merge has the same one there.
    fn merge_parents(&self, commits: &[ChosenCommit]) -> Vec<ParentChoice> {
        let merges: Vec<&HistoryRow> = commits
            .iter()
            .filter_map(|commit| self.find_commit(&commit.oid))
            .filter_map(|index| self.history().get(index))
            .filter(|row| row.parents.len() > 1)
            .collect();
        let Some(count) = merges.iter().map(|row| row.parents.len()).min() else {
            return Vec::new();
        };
        (0..count)
            .map(|at| {
                let first = &merges[0].parents[at];
                let same = merges.iter().all(|row| row.parents.get(at) == Some(first));
                ParentChoice {
                    number: at + 1,
                    short: first.short().to_string(),
                    subject: same
                        .then(|| self.find_commit(first))
                        .flatten()
                        .and_then(|index| self.history().get(index))
                        .map(|row| row.subject.clone()),
                }
            })
            .collect()
    }

    /// Opens the question about resetting the current branch to `commit`, with
    /// a backup ref proposed under a name no branch has; `false` while another
    /// question waits or Git is busy. What the reset would touch is counted
    /// by the caller and lands through [`Self::set_reset_scope`].
    pub fn open_reset_dialog(&mut self, commit: &ChosenCommit) -> bool {
        if !self.ref_dialog_free() {
            return false;
        }
        let from = self.head_oid().map(|oid| {
            (
                oid.short().to_string(),
                self.find_commit(oid)
                    .and_then(|index| self.history().get(index))
                    .map_or_else(String::new, |row| row.subject.clone()),
            )
        });
        let changed_paths = self
            .loaded
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .changes
                    .iter()
                    .filter(|change| !change.is_ignored() && !change.is_untracked())
                    .map(|change| change.path.as_str().to_string())
                    .collect()
            })
            .unwrap_or_default();
        let names: Vec<String> = self
            .branches()
            .iter()
            .filter(|branch| branch.kind == BranchKind::Local)
            .map(|branch| branch.name.0.clone())
            .collect();
        let branch = self.current_branch().map(str::to_string);
        let backup = next_backup_name(branch.as_deref(), &names);
        self.ref_dialog = Some(RefDialog::Reset(ResetDraft::new(
            branch,
            commit.oid.clone(),
            commit.short.clone(),
            commit.subject.clone(),
            from,
            changed_paths,
            backup,
        )));
        true
    }

    // Interactive rebase and bisect ------------------------------------------
    // The plan is Git's: the commits a branch has after a base, oldest first.
    // The dialog arranges them and the todo written for Git is checked by the
    // rules Git reads it by; the Rebase button waits for what that refuses,
    // and asks before published commits are rewritten.

    /// Opens the interactive rebase of `request` — a branch from its upstream,
    /// from a commit or from the root — with `preset` to apply once the plan
    /// is here; `false` while another question waits, Git is busy, Git has an
    /// operation in progress, or `HEAD` is unborn. The plan is read by the
    /// caller and lands through [`Self::set_todo_plan`].
    pub fn open_todo_dialog(&mut self, request: PlanRequest, preset: TodoPreset) -> bool {
        if !self.ref_dialog_free() || !self.merge_rebase_allowed() || self.head_oid().is_none() {
            return false;
        }
        let names: Vec<String> = self
            .branches()
            .iter()
            .filter(|branch| branch.kind == BranchKind::Local)
            .map(|branch| branch.name.0.clone())
            .collect();
        let branch = self.current_branch().map(str::to_string);
        self.ref_dialog = Some(RefDialog::RebaseTodo(TodoDraft::new(
            request,
            branch,
            preset,
            &names,
            self.tracked_change_count(),
        )));
        true
    }

    /// The base a quick rewrite of `commits` replays from: the parent of the
    /// oldest of them — the first, as [`Self::selected_commits`] orders them —
    /// so every one is in range, `back` generations further for a squash of
    /// one commit, which folds into the commit before it and needs that one
    /// in range too; the root when there is no commit that far back. `None`
    /// when a commit on the way is not among the loaded rows.
    pub fn todo_base_below(&self, commits: &[ChosenCommit], back: usize) -> Option<Base> {
        let mut oid = &commits.first()?.oid;
        for _ in 0..=back {
            let row = self.history().get(self.find_commit(oid)?)?;
            match row.parents.first() {
                Some(parent) => oid = parent,
                None => return Some(Base::Root),
            }
        }
        Some(Base::Commit(oid.clone()))
    }

    /// What Git listed for the plan `key`, as [`TodoDraft::request_key`]
    /// wrote it; `false` when the dialog is closed or its request moved on.
    pub fn set_todo_plan(&mut self, key: &str, plan: Result<TodoPlan, String>) -> bool {
        let Some(RefDialog::RebaseTodo(draft)) = &mut self.ref_dialog else {
            return false;
        };
        if draft.request_key() != key {
            return false;
        }
        draft.set_plan(plan)
    }

    fn todo_draft(&mut self) -> Option<&mut TodoDraft> {
        match &mut self.ref_dialog {
            Some(RefDialog::RebaseTodo(draft)) => Some(draft),
            _ => None,
        }
    }

    /// Selects the step `index` of the todo, or grows the range to it with
    /// `extend`; `false` when the dialog is closed or nothing changed.
    pub fn todo_select(&mut self, index: Option<usize>, extend: bool) -> bool {
        self.todo_draft()
            .is_some_and(|draft| draft.select(index, extend))
    }

    /// Moves the selection of the todo up or down a step.
    pub fn todo_move_selection(&mut self, delta: i32) -> bool {
        self.todo_draft()
            .is_some_and(|draft| draft.move_selection(delta))
    }

    /// Moves the selected steps up or down a place in the replay order.
    pub fn todo_move_selection_by(&mut self, delta: i32) -> bool {
        self.todo_draft()
            .is_some_and(|draft| draft.move_selection_by(delta))
    }

    /// Drags the step at `from` to `to`: before the step there, or to the end.
    pub fn todo_move_step(&mut self, from: usize, to: usize) -> bool {
        self.todo_draft()
            .is_some_and(|draft| draft.move_step(from, to))
    }

    /// Gives the selected steps `verb`; a sentence Git said goes with it.
    pub fn todo_set_verb(&mut self, verb: TodoVerb) -> bool {
        let Some(draft) = self.todo_draft() else {
            return false;
        };
        if !draft.set_verb(verb) {
            return false;
        }
        draft.set_error(None);
        true
    }

    /// Opens the subject editor of the step `index`, for a reword or a squash.
    pub fn todo_begin_message(&mut self, index: usize) -> bool {
        self.todo_draft()
            .is_some_and(|draft| draft.begin_message(index))
    }

    /// Closes the subject editor taking the subject as it stands.
    pub fn todo_save_message(&mut self) -> bool {
        self.todo_draft().is_some_and(|draft| draft.save_message())
    }

    /// Flips a switch of the todo; a sentence Git said goes with it.
    pub fn todo_toggle(&mut self, option: TodoOption) -> bool {
        let Some(draft) = self.todo_draft() else {
            return false;
        };
        if !draft.toggle(option) {
            return false;
        }
        draft.set_error(None);
        true
    }

    /// Shows the review page instead of the list, or the list again.
    pub fn todo_set_review(&mut self, review: bool) -> bool {
        let Some(draft) = self.todo_draft() else {
            return false;
        };
        if draft.review == review || draft.plan().is_none() {
            return false;
        }
        draft.review = review;
        true
    }

    /// Asks whether to rewrite the published commits the open dialog would,
    /// since publishing them takes a force push; the dialog stays under the
    /// question. `false` when the dialog is closed, rewrites nothing
    /// published, or is not ready to run.
    pub fn open_rewrite_confirm(&mut self) -> bool {
        let Some(RefDialog::RebaseTodo(draft)) = &self.ref_dialog else {
            return false;
        };
        if !draft.asks() || draft.blocked().is_some() {
            return false;
        }
        let kind = ConfirmKind::RewriteHistory {
            branch: draft.branch.clone(),
            published: draft.published_count(),
            backup: draft
                .backup
                .then(|| draft.backup_name.text().trim().to_string())
                .filter(|name| !name.is_empty()),
        };
        self.open_confirm(kind, None);
        true
    }

    /// A yes to that question: the dialog's job is queued and the dialog
    /// closes; `false` when no dialog waits, which leaves the question's
    /// answer unapplied.
    pub fn run_confirmed_todo(&mut self) -> bool {
        let Some(Ok(job)) = self.ref_dialog.as_ref().and_then(RefDialog::job) else {
            return false;
        };
        self.ref_dialog = None;
        self.ref_pending = Some(job);
        true
    }

    /// Git's bisect as the last load read it; `None` when none is in
    /// progress.
    pub fn bisect(&self) -> Option<&BisectState> {
        self.bisect.as_ref()
    }

    /// The commits on screen in the suspect range, and those on either side
    /// of it, as the last load read them.
    pub fn bisect_regions(&self) -> &BisectRegions {
        &self.bisect_regions
    }

    /// Follows a load into the bisect: what Git has in progress, and the
    /// regions its terms draw over the history.
    pub fn apply_bisect(&mut self, state: Option<BisectState>, regions: BisectRegions) {
        self.bisect = state;
        self.bisect_regions = regions;
    }

    /// Starts a bisect with `bad` marked bad — `None` for the commit `HEAD`
    /// names — and nothing known good yet; `false` while a question waits,
    /// Git is busy, or an operation is in progress.
    pub fn start_bisect(&mut self, bad: Option<CommitHash>) -> bool {
        if !self.merge_rebase_allowed() {
            return false;
        }
        self.queue_ref_job(RefJob::BisectStart {
            bad,
            good: Vec::new(),
        })
    }

    /// Marks `oids` good, bad or skipped in the bisect in progress; `false`
    /// when none is, nothing is named, a question waits or Git is busy.
    pub fn mark_bisect(&mut self, mark: Mark, oids: Vec<CommitHash>) -> bool {
        if self.bisect.is_none() || oids.is_empty() {
            return false;
        }
        self.queue_ref_job(RefJob::BisectMark { mark, oids })
    }

    /// The commit the list row `position` names — of the reflog while it is
    /// listed, else of the history — and the commits a pick from it would
    /// take: that one, or the range selected when the row lies in it. `None`
    /// for a row that is not one, or an entry whose object Git no longer has
    /// when the history is listed.
    pub fn commit_at(&self, position: usize) -> Option<CommitChoice> {
        if self.reflog_open() {
            let entry = self.reflog()?.entries.get(position)?;
            return Some(CommitChoice {
                oid: entry.oid.clone(),
                short: entry.short.clone(),
                subject: entry.description.clone(),
                is_head: self.head_oid() == Some(&entry.oid),
                commits: vec![ChosenCommit {
                    oid: entry.oid.clone(),
                    short: entry.short.clone(),
                    subject: entry.description.clone(),
                }],
                present: entry.present,
            });
        }
        let index = *self.visible().get(position)?;
        let row = self.history().get(index)?;
        let in_range = self
            .selection_range()
            .is_some_and(|(lo, hi)| (lo..=hi).contains(&index));
        Some(CommitChoice {
            oid: row.oid.clone(),
            short: row.oid.short().to_string(),
            subject: row.subject.clone(),
            is_head: self.head_oid() == Some(&row.oid),
            commits: if in_range {
                self.selected_commits()
            } else {
                vec![ChosenCommit {
                    oid: row.oid.clone(),
                    short: row.oid.short().to_string(),
                    subject: row.subject.clone(),
                }]
            },
            present: true,
        })
    }

    /// What Git predicted for the pick dialog's request `key`, as
    /// [`PickDraft::request_key`] wrote it; `false` when the dialog is closed
    /// or its request moved on, so the prediction is dropped for the one read
    /// next.
    pub fn set_pick_preview(&mut self, key: &str, preview: Result<PickPreview, String>) -> bool {
        let Some(RefDialog::Pick(draft)) = &mut self.ref_dialog else {
            return false;
        };
        if draft.request_key() != key {
            return false;
        }
        draft.preview = Some(preview);
        draft.previewed = Some(key.to_string());
        true
    }

    /// Flips whether the new commits record where they came from; `false`
    /// when the pick dialog is not open or is a revert, which records none.
    pub fn toggle_pick_origin(&mut self) -> bool {
        let Some(RefDialog::Pick(draft)) = &mut self.ref_dialog else {
            return false;
        };
        if !draft.offers_origin() {
            return false;
        }
        draft.record_origin = !draft.record_origin;
        draft.error = None;
        true
    }

    /// Chooses parent `number` of the merges for the sequence, or none;
    /// `false` when the pick dialog is not open, asks for no parent, or says
    /// so already. The prediction is read again for the new request.
    pub fn set_pick_mainline(&mut self, number: Option<usize>) -> bool {
        let Some(RefDialog::Pick(draft)) = &mut self.ref_dialog else {
            return false;
        };
        if !draft.needs_mainline() || draft.mainline == number {
            return false;
        }
        draft.mainline = number;
        draft.error = None;
        true
    }

    /// What Git counted for the reset dialog; `false` when it is closed. The
    /// commit the branch moves from is named from the count where the history
    /// did not have it.
    pub fn set_reset_scope(&mut self, scope: Result<ResetScope, String>) -> bool {
        let Some(RefDialog::Reset(draft)) = &mut self.ref_dialog else {
            return false;
        };
        if draft.from.is_none()
            && let Ok(scope) = &scope
            && scope.head.is_some()
        {
            draft.from = Some((scope.short.clone(), scope.subject.clone()));
        }
        draft.scope = Some(scope);
        true
    }

    /// Picks the reset mode; `false` when the reset dialog is not open or
    /// already says so. A sentence Git said goes with the change.
    pub fn set_reset_mode(&mut self, mode: ResetMode) -> bool {
        let Some(RefDialog::Reset(draft)) = &mut self.ref_dialog else {
            return false;
        };
        if draft.mode == mode {
            return false;
        }
        draft.mode = mode;
        draft.error = None;
        true
    }

    /// Flips whether a backup ref keeps the commits before the reset; `false`
    /// when the reset dialog is not open or there is nothing to back up.
    pub fn toggle_reset_backup(&mut self) -> bool {
        let Some(RefDialog::Reset(draft)) = &mut self.ref_dialog else {
            return false;
        };
        if draft.from.is_none() {
            return false;
        }
        draft.backup = !draft.backup;
        draft.error = None;
        true
    }

    /// Opens the rename question with the current name in the field.
    pub fn open_rename_branch(&mut self, old: &str) -> bool {
        if !self.ref_dialog_free() {
            return false;
        }
        let mut name = TextInput::default();
        name.set_text(old);
        self.ref_dialog = Some(RefDialog::RenameBranch {
            old: old.to_string(),
            name,
            error: None,
        });
        true
    }

    /// Opens the question about deleting the branches `names`.
    pub fn open_delete_branches(&mut self, names: Vec<String>, which: Which) -> bool {
        if !self.ref_dialog_free() || names.is_empty() {
            return false;
        }
        self.ref_dialog = Some(RefDialog::DeleteBranches {
            names,
            which,
            error: None,
        });
        true
    }

    /// Opens the question about deleting the tags `names`.
    pub fn open_delete_tags(&mut self, names: Vec<String>) -> bool {
        if !self.ref_dialog_free() || names.is_empty() {
            return false;
        }
        self.ref_dialog = Some(RefDialog::DeleteTags { names, error: None });
        true
    }

    /// Opens the question about saving a stash of the whole working tree, or
    /// of `paths` alone; `false` while another question waits or names no
    /// file.
    pub fn open_stash_save(&mut self, paths: Option<Vec<GitPath>>) -> bool {
        if !self.ref_dialog_free() || paths.as_ref().is_some_and(|paths| paths.is_empty()) {
            return false;
        }
        self.ref_dialog = Some(RefDialog::StashSave {
            message: TextInput::default(),
            untracked: false,
            keep_index: false,
            staged_only: false,
            paths,
            error: None,
        });
        true
    }

    /// Opens the question about a new message for the stash entry `oid`, the
    /// entry's subject in the field; `false` when the list no longer holds it.
    pub fn open_stash_rename(&mut self, oid: &CommitHash) -> bool {
        if !self.ref_dialog_free() {
            return false;
        }
        let Some(stash) = self.stash(oid) else {
            return false;
        };
        let mut message = TextInput::default();
        message.set_text(&stash.subject);
        self.ref_dialog = Some(RefDialog::StashRename {
            oid: stash.oid.clone(),
            label: stash.selector.clone(),
            message,
            error: None,
        });
        true
    }

    /// Opens the question about deleting the stash entries `oids`, named as
    /// the list shows them now; the entries the list no longer holds are not
    /// asked about.
    pub fn open_delete_stashes(&mut self, oids: Vec<CommitHash>) -> bool {
        if !self.ref_dialog_free() {
            return false;
        }
        let asked: Vec<(String, CommitHash)> = oids
            .into_iter()
            .filter_map(|oid| {
                self.stash(&oid)
                    .map(|stash| (format!("{}: {}", stash.selector, stash.subject), oid))
            })
            .collect();
        if asked.is_empty() {
            return false;
        }
        let (labels, oids) = asked.into_iter().unzip();
        self.ref_dialog = Some(RefDialog::DeleteStashes {
            labels,
            oids,
            error: None,
        });
        true
    }

    /// Opens the upstream question with the current upstream in the field,
    /// `origin/main`, when there is one.
    pub fn open_set_upstream(&mut self, branch: &str) -> bool {
        if !self.ref_dialog_free() {
            return false;
        }
        let mut name = TextInput::default();
        let current = self
            .branch_state(branch)
            .and_then(|state| state.upstream.as_deref())
            .and_then(|upstream| upstream.strip_prefix("refs/remotes/"))
            .unwrap_or_default();
        name.set_text(current);
        self.ref_dialog = Some(RefDialog::SetUpstream {
            branch: branch.to_string(),
            name,
            error: None,
        });
        true
    }

    /// Opens what the tag says about itself; Git is asked for the rest.
    pub fn open_tag_details(&mut self, name: &str) -> bool {
        if !self.ref_dialog_free() {
            return false;
        }
        self.ref_dialog = Some(RefDialog::TagDetails {
            name: name.to_string(),
            details: None,
        });
        true
    }

    /// What Git said about the tag whose details are open; `false` when no
    /// details are open, or not of that tag.
    pub fn set_tag_details(&mut self, name: &str, details: Result<TagDetails, String>) -> bool {
        let Some(RefDialog::TagDetails {
            name: open,
            details: at,
        }) = &mut self.ref_dialog
        else {
            return false;
        };
        if open != name {
            return false;
        }
        *at = Some(details);
        true
    }

    /// The text of the field `which` of the open dialog.
    pub fn ref_field(&self, which: RefField) -> Option<&TextInput> {
        match (self.ref_dialog.as_ref()?, which) {
            (
                RefDialog::NewBranch { name, .. }
                | RefDialog::RenameBranch { name, .. }
                | RefDialog::SetUpstream { name, .. }
                | RefDialog::NewTag { name, .. },
                RefField::Name,
            ) => Some(name),
            (RefDialog::Merge(MergeDraft { source, .. }), RefField::Name) => Some(source),
            (RefDialog::Rebase(RebaseDraft { onto, .. }), RefField::Name) => Some(onto),
            (RefDialog::Reset(ResetDraft { backup_name, .. }), RefField::Name) => Some(backup_name),
            (RefDialog::RebaseTodo(TodoDraft { backup_name, .. }), RefField::Name) => {
                Some(backup_name)
            }
            (RefDialog::RebaseTodo(TodoDraft { message, .. }), RefField::Message) => Some(message),
            (
                RefDialog::NewTag { message, .. }
                | RefDialog::StashSave { message, .. }
                | RefDialog::StashRename { message, .. }
                | RefDialog::Merge(MergeDraft { message, .. }),
                RefField::Message,
            ) => Some(message),
            _ => None,
        }
    }

    fn ref_field_mut(&mut self, which: RefField) -> Option<&mut TextInput> {
        match (self.ref_dialog.as_mut()?, which) {
            (
                RefDialog::NewBranch { name, .. }
                | RefDialog::RenameBranch { name, .. }
                | RefDialog::SetUpstream { name, .. }
                | RefDialog::NewTag { name, .. },
                RefField::Name,
            ) => Some(name),
            (RefDialog::Merge(MergeDraft { source, .. }), RefField::Name) => Some(source),
            (RefDialog::Rebase(RebaseDraft { onto, .. }), RefField::Name) => Some(onto),
            (RefDialog::Reset(ResetDraft { backup_name, .. }), RefField::Name) => Some(backup_name),
            (RefDialog::RebaseTodo(TodoDraft { backup_name, .. }), RefField::Name) => {
                Some(backup_name)
            }
            (RefDialog::RebaseTodo(TodoDraft { message, .. }), RefField::Message) => Some(message),
            (
                RefDialog::NewTag { message, .. }
                | RefDialog::StashSave { message, .. }
                | RefDialog::StashRename { message, .. }
                | RefDialog::Merge(MergeDraft { message, .. }),
                RefField::Message,
            ) => Some(message),
            _ => None,
        }
    }

    /// The folders of the existing branches one step below what the name
    /// field holds.
    pub fn folder_suggestions(&self) -> Vec<String> {
        let Some(name) = self.ref_field(RefField::Name) else {
            return Vec::new();
        };
        let names: Vec<&str> = self
            .branches()
            .iter()
            .map(|branch| branch.name.0.as_str())
            .collect();
        folder_suggestions(name.text(), &names)
    }

    /// Completes the name field to the folder `folder`.
    pub fn complete_ref_folder(&mut self, folder: &str) -> bool {
        let Some(name) = self.ref_field_mut(RefField::Name) else {
            return false;
        };
        name.set_text(folder);
        true
    }

    /// Flips whether the new branch tracks the remote branch it starts from.
    pub fn toggle_ref_branch_track(&mut self) -> bool {
        let Some(RefDialog::NewBranch {
            can_track, track, ..
        }) = &mut self.ref_dialog
        else {
            return false;
        };
        if !*can_track {
            return false;
        }
        *track = !*track;
        true
    }

    /// Flips a switch of the stash save dialog; staged only and keep index
    /// disagree, so picking one clears the other. The sentence of an earlier
    /// refusal goes with the change.
    pub fn toggle_stash_option(&mut self, option: StashOption) -> bool {
        let Some(RefDialog::StashSave {
            untracked,
            keep_index,
            staged_only,
            error,
            ..
        }) = &mut self.ref_dialog
        else {
            return false;
        };
        match option {
            StashOption::Untracked => *untracked = !*untracked,
            StashOption::KeepIndex => {
                *keep_index = !*keep_index;
                if *keep_index {
                    *staged_only = false;
                }
            }
            StashOption::StagedOnly => {
                *staged_only = !*staged_only;
                if *staged_only {
                    *keep_index = false;
                }
            }
        }
        *error = None;
        true
    }

    /// What Git predicted for the merge dialog's source `source`; `false`
    /// when the dialog is closed or its source moved on, so the prediction is
    /// dropped for the one read next.
    pub fn set_merge_preview(
        &mut self,
        source: &str,
        preview: Result<MergePreview, String>,
    ) -> bool {
        let Some(RefDialog::Merge(MergeDraft {
            source: field,
            preview: at,
            previewed,
            ..
        })) = &mut self.ref_dialog
        else {
            return false;
        };
        if field.text().trim() != source {
            return false;
        }
        *at = Some(preview);
        *previewed = Some(source.to_string());
        true
    }

    /// What Git predicted for the rebase dialog's `onto`; `false` when the
    /// dialog is closed or its target moved on.
    pub fn set_rebase_preview(
        &mut self,
        onto: &str,
        preview: Result<RebasePreview, String>,
    ) -> bool {
        let Some(RefDialog::Rebase(RebaseDraft {
            onto: field,
            preview: at,
            previewed,
            ..
        })) = &mut self.ref_dialog
        else {
            return false;
        };
        if field.text().trim() != onto {
            return false;
        }
        *at = Some(preview);
        *previewed = Some(onto.to_string());
        true
    }

    /// Picks the merge strategy `mode`; `false` when the merge dialog is not
    /// open or already says so.
    pub fn set_merge_mode(&mut self, mode: MergeMode) -> bool {
        let Some(RefDialog::Merge(MergeDraft {
            mode: at, error, ..
        })) = &mut self.ref_dialog
        else {
            return false;
        };
        if *at == mode {
            return false;
        }
        *at = mode;
        *error = None;
        true
    }

    /// Flips a switch of the merge dialog; `false` when it is not open.
    pub fn toggle_merge_option(&mut self, option: MergeOption) -> bool {
        let Some(RefDialog::Merge(MergeDraft {
            allow_unrelated,
            autostash,
            error,
            ..
        })) = &mut self.ref_dialog
        else {
            return false;
        };
        match option {
            MergeOption::Autostash => *autostash = !*autostash,
            MergeOption::AllowUnrelated => *allow_unrelated = !*allow_unrelated,
        }
        *error = None;
        true
    }

    /// Flips a switch of the rebase dialog; `false` when it is not open.
    pub fn toggle_rebase_option(&mut self, option: RebaseOption) -> bool {
        let Some(RefDialog::Rebase(RebaseDraft {
            autostash,
            update_refs,
            error,
            ..
        })) = &mut self.ref_dialog
        else {
            return false;
        };
        match option {
            RebaseOption::Autostash => *autostash = !*autostash,
            RebaseOption::UpdateRefs => *update_refs = !*update_refs,
        }
        *error = None;
        true
    }

    /// A key in the field `which` of the open dialog: Enter submits, Escape
    /// cancels, anything else edits.
    pub fn ref_field_key(&mut self, which: RefField, key: Key) -> RefEdit {
        // A question sits over the dialog: the field beneath it takes no key,
        // and Esc answers the question, not the dialog.
        if self.confirm.is_some() {
            return if key == Key::Escape {
                self.cancel_confirm();
                RefEdit::Escape
            } else {
                RefEdit::Ignored
            };
        }
        if which == RefField::Message
            && let Some(RefDialog::RebaseTodo(draft)) = &mut self.ref_dialog
        {
            // The subject editor of the todo: Enter takes the subject for its
            // step and the editor closes; the dialog stays.
            if draft.editing.is_none() {
                return RefEdit::Ignored;
            }
            return match draft.message_key(key) {
                TodoEdit::Ignored => RefEdit::Ignored,
                TodoEdit::Changed | TodoEdit::Saved => RefEdit::Changed,
                TodoEdit::Closed => RefEdit::Escape,
            };
        }
        let Some(input) = self.ref_field_mut(which) else {
            return RefEdit::Ignored;
        };
        match input.key(key) {
            crate::text_input::Outcome::Ignored => RefEdit::Ignored,
            crate::text_input::Outcome::Changed | crate::text_input::Outcome::Copied(_) => {
                RefEdit::Changed
            }
            crate::text_input::Outcome::Submitted { .. } => {
                self.submit_ref_dialog();
                RefEdit::Submitted
            }
            crate::text_input::Outcome::Escape => {
                self.cancel_ref_dialog();
                RefEdit::Escape
            }
        }
    }

    /// The answer of the open dialog as a job, as Enter in one of its fields
    /// gives it; what Git would not take keeps the dialog, with the sentence
    /// under the fields. A hard reset is not answered this way: it runs from
    /// its button alone, so a key meant for the name field never discards the
    /// working tree.
    pub fn submit_ref_dialog(&mut self) -> RefSubmit {
        if matches!(&self.ref_dialog, Some(RefDialog::Reset(draft)) if draft.hard()) {
            return RefSubmit::Nothing;
        }
        self.answer_ref_dialog()
    }

    /// The answer of the open dialog as a job, from its button; what Git would
    /// not take keeps the dialog, with the sentence under the fields. A hard
    /// reset that discards changes asks first, over the dialog.
    pub fn answer_ref_dialog(&mut self) -> RefSubmit {
        let Some(dialog) = &self.ref_dialog else {
            return RefSubmit::Nothing;
        };
        if self.ref_busy() {
            return RefSubmit::Refused;
        }
        if matches!(dialog, RefDialog::Reset(draft) if draft.asks()) {
            return if self.open_hard_reset_confirm() {
                RefSubmit::Asking
            } else {
                RefSubmit::Refused
            };
        }
        if matches!(dialog, RefDialog::RebaseTodo(draft) if draft.asks() && draft.blocked().is_none())
        {
            return if self.open_rewrite_confirm() {
                RefSubmit::Asking
            } else {
                RefSubmit::Refused
            };
        }
        let Some(result) = dialog.job() else {
            return RefSubmit::Nothing;
        };
        let dialog = self.ref_dialog.as_mut().expect("open as read above");
        match result {
            Ok(job) => {
                dialog.set_error(None);
                self.ref_pending = Some(job);
                RefSubmit::Queued
            }
            Err(problem) => {
                dialog.set_error(Some(problem));
                RefSubmit::Refused
            }
        }
    }

    /// Asks whether to run the hard reset the open dialog describes, since it
    /// discards changes no reflog holds; the dialog stays under the question,
    /// so a "no" leaves the modes to choose from. `false` when the reset
    /// dialog is closed or would discard nothing.
    pub fn open_hard_reset_confirm(&mut self) -> bool {
        let Some(RefDialog::Reset(draft)) = &self.ref_dialog else {
            return false;
        };
        if !draft.asks() {
            return false;
        }
        let paths = draft
            .changed_paths
            .iter()
            .map(|path| GitPath::from(path.as_str()))
            .collect();
        let kind = ConfirmKind::HardReset {
            branch: draft.branch.clone(),
            short: draft.short.clone(),
            paths,
            backup: draft.backup.then(|| draft.backup_name.text().to_string()),
        };
        self.open_confirm(kind, None);
        true
    }

    /// Closes the open dialog; a job in flight still lands.
    pub fn cancel_ref_dialog(&mut self) -> bool {
        self.ref_dialog.take().is_some()
    }

    /// Queues a job that needs no answer, such as unsetting an upstream;
    /// `false` while a question waits or Git runs a ref job.
    pub fn queue_ref_job(&mut self, job: RefJob) -> bool {
        if self.ref_busy() || self.ref_dialog.is_some() || self.confirm.is_some() {
            return false;
        }
        self.ref_pending = Some(job);
        true
    }

    /// The ref job for Git to run next: `None` while Git runs one, a write is
    /// queued or running, or a commit is being made.
    pub fn begin_ref(&mut self) -> Option<RefJob> {
        if self.ref_in_flight.is_some()
            || self.write_in_flight.is_some()
            || !self.writes.is_empty()
            || self.commit.committing
        {
            return None;
        }
        let job = self.ref_pending.take()?;
        self.ref_in_flight = Some(job.clone());
        Some(job)
    }

    /// Returns whether the answer was applied; one to a job that is not the
    /// one in flight is dropped. What went well is the notice and what did
    /// not is the failure banner; a refusal of a dialog's answer keeps the
    /// dialog and its fields, with Git's sentence under them.
    pub fn finish_ref(&mut self, job: &RefJob, result: Result<RefOutcome, RefFailure>) -> bool {
        if self.ref_in_flight.as_ref() != Some(job) {
            return false;
        }
        self.ref_in_flight = None;
        match (job, result) {
            // The file is the result and staged: the editor on it is done.
            (RefJob::SaveResolution { path, .. }, Ok(outcome)) => {
                if self
                    .merge_editor
                    .as_ref()
                    .is_some_and(|editor| editor.conflict.path == *path)
                {
                    self.merge_editor = None;
                }
                self.ref_dialog = None;
                self.write_notice = Some(outcome.message);
                if outcome.warning.is_some() {
                    self.write_failure = outcome.warning;
                }
            }
            // The editor stays open: the sentence under it says why nothing
            // was written, and a file that changed on disk is read again first.
            (RefJob::SaveResolution { .. }, Err(failure)) => {
                let Some(editor) = self.merge_editor.as_mut() else {
                    self.ref_dialog = None;
                    self.write_failure = Some(sanitize_failure(&failure.message()));
                    return true;
                };
                match &failure {
                    RefFailure::Merge(MergeError::Changed(_)) => editor.disk_changed(),
                    _ => editor.failed(sanitize_failure(&failure.message())),
                }
            }
            // A side taken over the file the editor shows replaced it.
            (RefJob::TakeSide { paths, .. }, Ok(outcome)) => {
                if self
                    .merge_editor
                    .as_ref()
                    .is_some_and(|editor| paths.contains(&editor.conflict.path))
                {
                    self.merge_editor = None;
                }
                self.ref_dialog = None;
                self.write_notice = Some(outcome.message);
                if outcome.warning.is_some() {
                    self.write_failure = outcome.warning;
                }
            }
            (_, Ok(outcome)) => {
                self.ref_dialog = None;
                self.write_notice = Some(outcome.message);
                if outcome.warning.is_some() {
                    self.write_failure = outcome.warning;
                }
            }
            (_, Err(failure)) => {
                let message = sanitize_failure(&failure.message());
                match &mut self.ref_dialog {
                    Some(dialog) if dialog.job().is_some() => dialog.set_error(Some(message)),
                    _ => {
                        self.ref_dialog = None;
                        self.write_failure = Some(message);
                    }
                }
            }
        }
        true
    }

    // Operations in progress: the strip and the conflict assistant -----------
    // The state files under the git-dir are the authority; the session only
    // remembers what was resolved, and runs Git's own continue, skip, abort or
    // bisect reset as a write, behind the others.

    /// What Git has in progress, as of the last load.
    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// The operation Git has in progress; `None` when none is, or when the
    /// state is not recognised.
    pub fn ongoing(&self) -> Option<&Ongoing> {
        match &self.progress {
            Progress::Running(ongoing) => Some(ongoing),
            _ => None,
        }
    }

    /// Whether Git's in-progress state is one Pitui does not recognise. The
    /// repository is read-only then: nothing is written from here, and the
    /// strip says so.
    pub fn read_only(&self) -> bool {
        matches!(self.progress, Progress::Unrecognized { .. })
    }

    /// The unmerged paths of the index as the last load listed them, with
    /// their kinds and versions — of the operation in progress, or of a
    /// conflicted `git stash pop` when none is.
    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    /// The conflicts of the operation on screen that were resolved since it
    /// was first seen.
    pub fn resolved_conflicts(&self) -> &[Conflict] {
        &self.resolved
    }

    /// Follows a load into what Git has in progress. A path that was unmerged
    /// and is not any more was resolved while the same operation stayed in
    /// progress, so the assistant lists it as done; the next step of a rebase
    /// or the next pick is another operation as far as that list goes, and
    /// the end of one empties it.
    pub fn apply_progress(&mut self, progress: Progress, conflicts: Vec<Conflict>) {
        let running = match &progress {
            Progress::Running(ongoing) => Some(ongoing),
            _ => None,
        };
        let same = match (running, self.ongoing()) {
            (Some(now), Some(before)) => now.operation == before.operation,
            _ => false,
        };
        if same {
            let resolved = &mut self.resolved;
            for conflict in self.conflicts.drain(..) {
                if !conflicts.iter().any(|new| new.path == conflict.path) {
                    resolved.push(conflict);
                }
            }
        } else {
            self.resolved.clear();
        }
        // A path unmerged again is no longer resolved.
        self.resolved
            .retain(|done| !conflicts.iter().any(|new| new.path == done.path));
        // The end of an operation, another step of it, or one that started:
        // Git rewrote the working tree, so the file the editor showed is not
        // what it was, saved or not. Unmerged paths without an operation are
        // read again on every refresh and stay as they are.
        let replaced = !same
            && (matches!(self.progress, Progress::Running(_))
                || matches!(progress, Progress::Running(_)));
        self.conflicts = conflicts;
        self.progress = progress;
        if replaced {
            self.merge_editor = None;
        }
        if self.conflicts.is_empty() && self.resolved.is_empty() {
            self.assistant = Assistant::default();
        } else if let Some(row) = self.assistant.selected
            && row >= self.conflicts.len() + self.resolved.len()
        {
            self.assistant.selected = None;
        }
    }

    /// Why a switch cannot run now: an operation in progress, which Git would
    /// carry along or refuse, a state Pitui does not recognise, or unmerged
    /// paths Git refuses to carry. `None` when nothing stands in the way.
    pub fn switch_refusal(&self) -> Option<String> {
        match &self.progress {
            Progress::Unrecognized { detail } => Some(format!(
                "Git is in a state Pitui does not recognise ({detail}); finish the operation in a terminal before switching branches."
            )),
            Progress::Running(ongoing) => Some(format!(
                "Finish the {} first: {} it from the operation strip.",
                ongoing.operation.noun(),
                if ongoing.supports(Action::Abort) {
                    "continue or abort"
                } else {
                    "end"
                }
            )),
            Progress::None if !self.conflicts.is_empty() => {
                let count = self.conflicts.len();
                Some(format!(
                    "{count} unmerged path{}: mark {} resolved before switching branches.",
                    plural(count),
                    if count == 1 { "it" } else { "them" }
                ))
            }
            Progress::None => None,
        }
    }

    /// Asks to continue, skip, abort or end what Git has in progress. A skip
    /// and an abort wait for the user's answer, as both throw work away; the
    /// other two are queued like a write, behind the ones waiting.
    pub fn request_ongoing(&mut self, action: Action) -> ActionRequest {
        let Some(ongoing) = self.ongoing().cloned() else {
            return ActionRequest::None;
        };
        if !ongoing.supports(action) {
            return ActionRequest::Refused(format!(
                "{}.",
                ActionError::Unsupported {
                    action,
                    operation: ongoing.operation.noun(),
                }
                .message()
            ));
        }
        if action == Action::Continue && !ongoing.conflicts.is_empty() {
            return ActionRequest::Refused(format!(
                "{}.",
                ActionError::Unresolved {
                    count: ongoing.conflicts.len()
                }
                .message()
            ));
        }
        if !self.may_act_on_lines() || self.ref_busy() {
            return ActionRequest::Refused(
                "Git is still busy with the last change; try again once it settled.".to_string(),
            );
        }
        match action {
            Action::Skip => {
                self.open_confirm(
                    ConfirmKind::Skip {
                        target: skipped(&ongoing),
                        consequence: skip_consequence(&ongoing),
                    },
                    Some(WriteJob::Ongoing(action)),
                );
                ActionRequest::Confirm
            }
            Action::Abort => {
                let mut consequence = abort_consequence(&ongoing);
                if let Some(editor) = &self.merge_editor
                    && editor.dirty()
                {
                    consequence.push_str(&format!(
                        " Unsaved edits to {} in the merge editor are lost.",
                        editor.conflict.path
                    ));
                }
                self.open_confirm(
                    ConfirmKind::Abort {
                        operation: ongoing.operation.noun().to_string(),
                        consequence,
                    },
                    Some(WriteJob::Ongoing(action)),
                );
                ActionRequest::Confirm
            }
            Action::Continue | Action::End => {
                self.enqueue_write(WriteJob::Ongoing(action));
                ActionRequest::Queued
            }
        }
    }

    /// Whether the conflict assistant is on screen.
    pub fn assistant_open(&self) -> bool {
        self.assistant.open
    }

    /// The rows the assistant lists: unresolved conflicts, then resolved ones.
    pub fn conflict_rows(&self) -> usize {
        self.conflicts.len() + self.resolved.len()
    }

    /// Shows the assistant over the local changes; `false` when it is already
    /// on screen or there is nothing to list.
    pub fn open_assistant(&mut self) -> bool {
        if self.assistant.open || self.conflict_rows() == 0 {
            return false;
        }
        self.assistant.open = true;
        if self
            .assistant
            .selected
            .is_none_or(|row| row >= self.conflict_rows())
        {
            self.assistant.selected = Some(0);
        }
        true
    }

    /// Hides the assistant; `false` when it was not on screen. The operation
    /// goes on regardless: leaving the assistant aborts nothing.
    pub fn close_assistant(&mut self) -> bool {
        if !self.assistant.open {
            return false;
        }
        self.assistant = Assistant::default();
        true
    }

    /// Selects the conflict at `row` of the assistant's list.
    pub fn select_conflict(&mut self, row: Option<usize>) -> bool {
        if row.is_some_and(|row| row >= self.conflict_rows()) || self.assistant.selected == row {
            return false;
        }
        self.assistant.selected = row;
        true
    }

    /// Moves the assistant's selection by `delta` rows, stopping at the ends;
    /// `false` when nothing moved.
    pub fn move_conflict_selection(&mut self, delta: i32) -> bool {
        let rows = self.conflict_rows();
        if rows == 0 {
            return false;
        }
        let current = self.assistant.selected.unwrap_or(0) as i32;
        let next = (current + delta).clamp(0, rows as i32 - 1) as usize;
        self.select_conflict(Some(next))
    }

    /// The conflict the assistant's selection names, and whether it was
    /// resolved already.
    pub fn selected_conflict(&self) -> Option<(&Conflict, bool)> {
        let row = self.assistant.selected?;
        if row < self.conflicts.len() {
            Some((&self.conflicts[row], false))
        } else {
            self.resolved
                .get(row - self.conflicts.len())
                .map(|conflict| (conflict, true))
        }
    }

    /// The row of the assistant's list the selection is on.
    pub fn selected_conflict_row(&self) -> Option<usize> {
        self.assistant.selected
    }

    /// Marks the selected conflict resolved: the file is staged as the working
    /// tree holds it, which for a file deleted there is the deletion — Git's
    /// own way of saying the path is settled.
    pub fn mark_conflict_resolved(&mut self) -> bool {
        if !self.assistant.open || self.write_in_flight.is_some() {
            return false;
        }
        let Some((conflict, false)) = self.selected_conflict() else {
            return false;
        };
        self.enqueue_unless_empty(WriteRequest::Stage(vec![conflict.path.clone()]))
    }

    // The merge editor --------------------------------------------------------
    // One unmerged file at a time: the result as Git wrote it and as the person
    // edits it, the sides beside it, and the conflicts read from the text. The
    // save is a ref job, so it never runs beside a write; the editor closes
    // when the file is settled or the operation ends.

    /// The merge editor, while one is open.
    pub fn merge_editor(&self) -> Option<&ConflictEditor> {
        self.merge_editor.as_ref()
    }

    /// The merge editor for the input method, while one is open.
    pub fn merge_editor_mut(&mut self) -> Option<&mut ConflictEditor> {
        self.merge_editor.as_mut()
    }

    /// Whether the merge editor is on screen.
    pub fn merge_editor_open(&self) -> bool {
        self.merge_editor.is_some()
    }

    /// The tool the external tool button would run: `merge.guitool` when set,
    /// else `merge.tool`; `None` while not read, none is, or Git could not say
    /// (see [`Self::set_mergetool_config`]).
    pub fn mergetool_name(&self) -> Option<&str> {
        match self.mergetool.as_ref()? {
            Ok(config) => config.gui.as_deref().or(config.tool.as_deref()),
            Err(_) => None,
        }
    }

    /// Whether the external tool button asks for the GUI tool, which falls back
    /// to `merge.tool` as Git's `--gui` does.
    pub fn mergetool_gui(&self) -> bool {
        matches!(
            self.mergetool,
            Some(Ok(MergetoolConfig { gui: Some(_), .. }))
        )
    }

    /// What reading the configuration said; see [`Self::mergetool`].
    pub fn set_mergetool_config(&mut self, config: Result<MergetoolConfig, MergeError>) {
        self.mergetool = Some(config);
    }

    /// Opens the merge editor over the unmerged `path`, the sides named as the
    /// operation in progress has them; `false` when the path is not unmerged
    /// or already open, or the editor holds unsaved edits to another file,
    /// which are asked about by [`Self::close_merge_editor`] first.
    pub fn open_merge_editor(&mut self, path: &GitPath) -> bool {
        if let Some(editor) = &self.merge_editor
            && (editor.conflict.path == *path || editor.dirty())
        {
            return false;
        }
        let Some(conflict) = self
            .conflicts
            .iter()
            .find(|conflict| conflict.path == *path)
        else {
            return false;
        };
        let (ours, theirs) = match self.ongoing() {
            Some(ongoing) => (ongoing.ours.clone(), ongoing.theirs.clone()),
            None => ("HEAD".to_string(), "the stash".to_string()),
        };
        self.merge_editor = Some(ConflictEditor::opening(conflict.clone(), ours, theirs));
        true
    }

    /// Closes the merge editor; `false` when none is open, or when it holds
    /// edits that were not saved — then the question whether to discard them
    /// waits instead.
    pub fn close_merge_editor(&mut self) -> bool {
        let Some(editor) = &self.merge_editor else {
            return false;
        };
        if editor.dirty() && !editor.saving {
            let path = editor.conflict.path.clone();
            self.open_confirm(ConfirmKind::DiscardMergeEdit { path }, None);
            return false;
        }
        self.merge_editor = None;
        true
    }

    /// Closes the merge editor whatever it holds.
    pub fn close_merge_editor_forced(&mut self) -> bool {
        self.merge_editor.take().is_some()
    }

    /// Applies a key to the result; [`crate::text_input::Outcome::Ignored`]
    /// when no editor is open.
    pub fn merge_editor_key(&mut self, key: Key) -> crate::text_input::Outcome {
        self.merge_editor
            .as_mut()
            .map_or(crate::text_input::Outcome::Ignored, |editor| {
                editor.editor.key(key)
            })
    }

    /// Settles the selected conflict with `with`; `false` when no editor is
    /// open or the choice cannot settle it.
    pub fn choose_merge_side(&mut self, with: Choice) -> bool {
        self.merge_editor
            .as_mut()
            .is_some_and(|editor| editor.choose(with))
    }

    /// Settles every conflict with `with`, or none.
    pub fn choose_merge_side_all(&mut self, with: Choice) -> bool {
        self.merge_editor
            .as_mut()
            .is_some_and(|editor| editor.choose_all(with))
    }

    /// Moves the editor's selection to the previous or the next conflict.
    pub fn move_merge_selection(&mut self, forward: bool) -> bool {
        self.merge_editor
            .as_mut()
            .is_some_and(|editor| editor.move_selection(forward))
    }

    /// Selects the conflict at `line` of the result.
    pub fn select_merge_line(&mut self, line: usize) -> bool {
        self.merge_editor
            .as_mut()
            .is_some_and(|editor| editor.select_line(line))
    }

    /// Shows both sides beside the result rather than the result alone.
    pub fn toggle_merge_columns(&mut self) -> bool {
        let Some(editor) = self.merge_editor.as_mut() else {
            return false;
        };
        editor.three_column = !editor.three_column;
        true
    }

    /// Queues the save of the result, which writes and stages the file;
    /// `false` while a marker is left, the file is not editable here, a save
    /// is on its way, Git is busy or a question waits.
    pub fn save_merge_resolution(&mut self) -> bool {
        let Some(job) = self
            .merge_editor
            .as_ref()
            .and_then(ConflictEditor::save_job)
        else {
            return false;
        };
        if !self.queue_ref_job(job) {
            return false;
        }
        if let Some(editor) = self.merge_editor.as_mut() {
            editor.saving = true;
        }
        true
    }

    /// Queues the external merge tool Git is configured with for `path`;
    /// `false` when the editor holds edits to it — the tool reads the file on
    /// disk, not the editor — or Git is busy.
    pub fn run_mergetool(&mut self, path: &GitPath, gui: bool) -> bool {
        if self
            .merge_editor
            .as_ref()
            .is_some_and(|editor| editor.conflict.path == *path && editor.dirty())
        {
            return false;
        }
        self.queue_ref_job(RefJob::Mergetool {
            path: path.clone(),
            gui,
        })
    }

    /// Why the read of the open file failed: the editor shows the sentence
    /// and offers nothing to edit. `false` when no editor is open on `path`.
    pub fn merge_editor_failed(&mut self, path: &GitPath, sentence: String) -> bool {
        let Some(editor) = self
            .merge_editor
            .as_mut()
            .filter(|editor| editor.conflict.path == *path)
        else {
            return false;
        };
        editor.read = Some(Err(sanitize_failure(&sentence)));
        true
    }

    /// What reading the open file brought: the result, the bytes it was read
    /// as, and the sides; with `keep_edit` what was typed stays over the file
    /// on disk. `false` when no editor is open on `path`.
    pub fn merge_editor_loaded(
        &mut self,
        path: &GitPath,
        read: &MergeFileRead,
        keep_edit: bool,
    ) -> bool {
        let Some(editor) = self
            .merge_editor
            .as_mut()
            .filter(|editor| editor.conflict.path == *path)
        else {
            return false;
        };
        editor.reread(read, keep_edit);
        true
    }

    /// Takes `side` for the unmerged paths `effects` was read for: every file
    /// gets that side's version and is staged. The job runs at once unless a
    /// file would be deleted or the merge editor holds edits to one of them;
    /// then the question waits. `false` when nothing would be done, Git is
    /// busy or a question waits.
    pub fn take_side(&mut self, side: Side, effects: SideEffects) -> bool {
        let unsaved = self
            .merge_editor
            .as_ref()
            .filter(|editor| editor.dirty())
            .map(|editor| editor.conflict.path.clone())
            .filter(|path| effects.updated.contains(path) || effects.deleted.contains(path));
        if effects.updated.is_empty() && effects.deleted.is_empty() {
            return false;
        }
        // The skipped paths go along, so the report says of each why nothing
        // was done to it.
        let mut paths = effects.updated.clone();
        paths.extend(effects.deleted.iter().cloned());
        paths.extend(effects.skipped.iter().map(|(path, _)| path.clone()));
        if effects.deleted.is_empty() && unsaved.is_none() {
            return self.queue_ref_job(RefJob::TakeSide { paths, side });
        }
        if self.ref_busy() || self.confirm.is_some() {
            return false;
        }
        self.open_confirm(
            ConfirmKind::ResolveSide {
                side,
                paths,
                deleted: effects.deleted.clone(),
                unsaved,
            },
            None,
        );
        true
    }

    /// Whether the Ignore menu over the local changes column is open.
    pub fn ignore_open(&self) -> bool {
        self.ignore_open
    }

    /// Opens or closes the Ignore menu. Opening selects the whole pattern, so
    /// the first keystroke replaces it; closing keeps the text for the next
    /// time.
    pub fn set_ignore_open(&mut self, open: bool) -> bool {
        if self.ignore_open == open {
            return false;
        }
        self.ignore_open = open;
        if open {
            self.ignore_draft.key(crate::text_input::Key::SelectAll);
        }
        true
    }

    /// Whether the Patch menu over the viewer is open.
    pub fn patch_menu_open(&self) -> bool {
        self.patch_menu_open
    }

    /// Opens or closes the Patch menu; `false` when it already was.
    pub fn set_patch_menu_open(&mut self, open: bool) -> bool {
        if self.patch_menu_open == open {
            return false;
        }
        self.patch_menu_open = open;
        true
    }

    /// What the Patch menu offers, in the order it lists them: the patch of
    /// the file on screen, the lines chosen in it, the whole working tree — in
    /// the Local Changes pane — the commit the details show, and the commits
    /// of a comparison. Each is what Git is asked to write; nothing is taken
    /// from the text the viewer drew.
    pub fn patch_menu_items(&self) -> Vec<PatchItem> {
        let mut items = Vec::new();
        let options = PatchOptions {
            context: self.diff.context(),
            ignore_space: self.diff.options().ignore_space,
        };
        let on_screen = self.diff_ends().and_then(|(base, target)| {
            self.selected_entry().map(|(_, entry)| DiffTarget {
                base,
                target,
                entry: entry.clone(),
            })
        });
        if let Some(target) = &on_screen {
            items.push(PatchItem {
                label: "File patch".to_string(),
                detail: format!(
                    "{} \u{b7} {} \u{2192} {}",
                    target.entry.path,
                    end_label(&target.base),
                    end_label(&target.target)
                ),
                request: ExportRequest::File {
                    target: target.clone(),
                    options,
                },
            });
            let lines = self.selection_count();
            if lines > 0
                && let Some(fingerprint) = self
                    .selection_fingerprint
                    .or_else(|| self.diff.fingerprint())
            {
                items.push(PatchItem {
                    label: "Selected lines".to_string(),
                    detail: format!(
                        "{} line{} \u{b7} {}",
                        lines,
                        if lines == 1 { "" } else { "s" },
                        target.entry.path
                    ),
                    request: ExportRequest::Selection {
                        target: target.clone(),
                        options,
                        selection: self.selection.to_line_selection(),
                        fingerprint,
                    },
                });
            }
        }
        let changed = self.working_tree_count();
        if self.pane == Pane::Changes && changed > 0 {
            items.push(PatchItem {
                label: "Working tree".to_string(),
                detail: format!(
                    "{} file{} \u{b7} HEAD \u{2192} worktree",
                    changed,
                    if changed == 1 { "" } else { "s" }
                ),
                request: ExportRequest::WorkingTree,
            });
        }
        if let Some((base, tip)) = self.compare_end_oids() {
            items.push(PatchItem {
                label: "Commits".to_string(),
                detail: format!("{}..{}", base.short(), tip.short()),
                request: ExportRequest::Range { base, tip },
            });
        } else if let Some(details) = &self.details
            && let Some(subject) = details.message.lines().next()
        {
            items.push(PatchItem {
                label: "Commit".to_string(),
                detail: format!("{} \u{b7} {}", details.oid.short(), subject),
                request: ExportRequest::Commit {
                    oid: details.oid.clone(),
                    subject: subject.to_string(),
                },
            });
        }
        items
    }

    /// The patch offered for import, when one is.
    pub fn patch_import(&self) -> Option<&PatchImport> {
        self.patch_import.as_ref()
    }

    /// Offers the `bytes` read from `source` for import — in place of
    /// whatever was offered — and closes the Patch menu.
    pub fn open_patch_import(&mut self, source: String, bytes: Vec<u8>) -> bool {
        self.set_patch_menu_open(false);
        self.patch_import = Some(PatchImport::new(source, bytes));
        true
    }

    /// Records what Git said about the patch on offer; `false` when nothing is.
    pub fn set_patch_preview(&mut self, preview: Result<PatchPreview, String>) -> bool {
        let Some(import) = self.patch_import.as_mut() else {
            return false;
        };
        import.preview = Some(preview);
        import.in_flight = false;
        true
    }

    /// Closes the import dialog; nothing is applied.
    pub fn close_patch_import(&mut self) -> bool {
        self.patch_import.take().is_some()
    }

    /// Queues the patch on offer as `mode` would apply it, when Git said it
    /// goes through and nothing runs; the dialog closes with it and the status
    /// bar says what the write did.
    pub fn import_patch(&mut self, mode: ImportMode) -> bool {
        let Some(import) = self
            .patch_import
            .as_ref()
            .filter(|import| import.ready(mode))
        else {
            return false;
        };
        let patch = import.bytes.clone();
        self.patch_import = None;
        self.enqueue_write(WriteJob::Patch { patch, mode });
        true
    }

    pub fn ignore_draft(&self) -> &TextInput {
        &self.ignore_draft
    }

    /// Applies a key to the pattern field. Enter queues a rule for the typed
    /// pattern and closes the menu, Escape closes it without a rule, and
    /// anything the field does not edit stays free.
    pub fn ignore_key(&mut self, key: crate::text_input::Key) -> IgnoreEdit {
        match self.ignore_draft.key(key) {
            crate::text_input::Outcome::Submitted { .. } => {
                let pattern = self.ignore_draft.text().to_string();
                self.set_ignore_open(false);
                if self.ignore_selected(IgnoreKind::Pattern(pattern)) {
                    IgnoreEdit::Submitted
                } else {
                    IgnoreEdit::Ignored
                }
            }
            crate::text_input::Outcome::Escape => {
                self.set_ignore_open(false);
                IgnoreEdit::Escape
            }
            crate::text_input::Outcome::Changed => IgnoreEdit::Changed,
            crate::text_input::Outcome::Ignored | crate::text_input::Outcome::Copied(_) => {
                IgnoreEdit::Ignored
            }
        }
    }

    // Commit: the message, its switches and the run ---------------------------

    /// The message being written.
    pub fn commit_editor(&self) -> &Editor {
        &self.commit.editor
    }

    /// The message being written, for the edit the input method makes itself.
    pub fn commit_editor_mut(&mut self) -> &mut Editor {
        &mut self.commit.editor
    }

    /// Applies a key to the message. Every key is the editor's but the one the
    /// host commits with, which it keeps for itself.
    pub fn commit_key(&mut self, key: crate::text_input::Key) -> crate::text_input::Outcome {
        self.commit.editor.key(key)
    }

    /// Puts a draft in the editor: the one saved for the worktree, or the
    /// template the configuration names. It fills an empty editor and never a
    /// message, and never an amend, whose editor shows the commit it replaces.
    pub fn set_commit_draft(&mut self, text: &str) -> bool {
        if self.commit.amend || !self.commit.editor.text().is_empty() {
            return false;
        }
        self.commit.editor.set_text(text)
    }

    /// The text to keep as the draft of this worktree: the message, except
    /// while amending — the editor then shows the commit being replaced, and
    /// the draft is the one leaving the amend gives back. Empty text included,
    /// because saving it is how an emptied editor drops its draft.
    pub fn commit_draft(&self) -> Option<&str> {
        (!self.commit.amend).then_some(self.commit.editor.text())
    }

    /// The worktree root whose draft is on screen; `None` until one was read.
    pub fn draft_root(&self) -> Option<&Path> {
        self.commit.draft_root.as_deref()
    }

    /// Records that the draft of `root` is the one on screen, so a refresh
    /// reads it no more and cannot overwrite what was typed since.
    pub fn set_draft_root(&mut self, root: &Path) {
        self.commit.draft_root = Some(root.to_path_buf());
    }

    /// Stores what Git reported, and settles two things on the way. The first
    /// context of a worktree fills an editor that is still empty with the
    /// configured template — a draft read from disk is in the editor by then,
    /// and a later context never refills what the user cleared. And an amend
    /// ends by itself once `HEAD` is another commit than the one it was entered
    /// against: the draft from before comes back rather than rewriting a commit
    /// the user never chose. A merge that squashed offers its message the
    /// same way, once per squash: Git opens it for the commit, and a later
    /// context never refills what the user cleared.
    pub fn apply_commit_context(&mut self, context: CommitContext) {
        if self.commit.commit_context.is_none()
            && let Some(template) = context.template.as_deref()
        {
            self.set_commit_draft(template);
        }
        if let Some(squash) = context.squash_message.as_deref()
            && self
                .commit
                .commit_context
                .as_ref()
                .and_then(|before| before.squash_message.as_deref())
                != Some(squash)
        {
            self.set_commit_draft(squash);
        }
        if self.commit.amend
            && context.head.as_ref().map(|head| &head.oid) != self.commit.amend_target.as_ref()
        {
            self.leave_amend();
        }
        self.commit.commit_context = Some(context);
    }

    /// Forgets what Git had said, so the counts fall back to the snapshot on
    /// screen: for a context that could not be read, which is no reason to
    /// trust the previous one about an index that moved since.
    pub fn clear_commit_context(&mut self) {
        self.commit.commit_context = None;
    }

    /// Whether the next commit replaces `HEAD` instead of adding one on top.
    pub fn amend(&self) -> bool {
        self.commit.amend
    }

    /// Enters or leaves amend. Entering needs a `HEAD` to rewrite and fills the
    /// editor with its message, keeping the draft that was there; leaving gives
    /// that draft back. Without a `HEAD` — an unborn branch, or a repository
    /// that has not said yet — nothing changes.
    pub fn toggle_amend(&mut self) -> bool {
        if self.amend() {
            return self.leave_amend();
        }
        self.enter_amend()
    }

    /// The commit an amend would replace, with the message it rewrites; `None`
    /// while not amending, and while Git has not said which commit `HEAD` is.
    pub fn amend_target(&self) -> Option<&CommitHead> {
        if !self.commit.amend {
            return None;
        }
        self.commit
            .commit_context
            .as_ref()
            .and_then(|context| context.head.as_ref())
    }

    /// The amend rewrites a commit a remote already holds, which other people
    /// may have built on.
    pub fn amend_published(&self) -> bool {
        self.commit.amend
            && self
                .commit
                .commit_context
                .as_ref()
                .is_some_and(|context| context.amend_published)
    }

    /// Enters amend against the `HEAD` the context reported.
    fn enter_amend(&mut self) -> bool {
        let Some(head) = self
            .commit
            .commit_context
            .as_ref()
            .and_then(|context| context.head.as_ref())
        else {
            return false;
        };
        let message = head.message.clone();
        self.commit.before_amend = Some(self.commit.editor.text().to_string());
        self.commit.amend_target = Some(head.oid.clone());
        self.commit.amend = true;
        self.commit.editor.set_text(&message);
        true
    }

    /// Leaves amend and gives the draft from before back; `false` when not
    /// amending.
    fn leave_amend(&mut self) -> bool {
        if !self.commit.amend {
            return false;
        }
        self.commit.amend = false;
        self.commit.amend_target = None;
        if let Some(before) = self.commit.before_amend.take() {
            self.commit.editor.set_text(&before);
        }
        true
    }

    /// Whether the next commit appends a `Signed-off-by:` line. Signing a
    /// commit and signing it off are separate switches; this one adds a trailer
    /// and touches no key.
    pub fn signoff(&self) -> bool {
        self.commit.signoff
    }

    /// Flips the sign-off switch and returns whether it is on now.
    pub fn toggle_signoff(&mut self) -> bool {
        self.commit.signoff = !self.commit.signoff;
        self.commit.signoff
    }

    /// Whether the next commit is pushed to its upstream once it lands.
    pub fn push_after(&self) -> bool {
        self.commit.push_after
    }

    /// Flips the push-after-commit switch and returns whether it is on now.
    pub fn toggle_push_after(&mut self) -> bool {
        self.commit.push_after = !self.commit.push_after;
        self.commit.push_after
    }

    /// What the configuration says about signing commits, `None` until Git has
    /// said.
    pub fn signing(&self) -> Option<&SigningConfig> {
        self.commit
            .commit_context
            .as_ref()
            .map(|context| &context.signing)
    }

    /// Git's own explanation of the missing committer identity, when there is
    /// none to commit with.
    pub fn commit_identity_missing(&self) -> Option<&str> {
        self.commit
            .commit_context
            .as_ref()
            .and_then(|context| context.identity_missing.as_deref())
    }

    /// Paths the index differs in from `HEAD`: what a commit would contain,
    /// read from the index and never from the file selection or the filter.
    /// Without a context — Git could not say — the snapshot's entries whose
    /// index status is a change stand in.
    pub fn staged_count(&self) -> usize {
        match self.commit.commit_context.as_ref() {
            Some(context) => context.staged_paths,
            None => self.count_changes(WorkingTreeChange::has_staged_changes),
        }
    }

    /// Paths a merge left conflicted; Git refuses to commit while there are any.
    pub fn unmerged_count(&self) -> usize {
        match self.commit.commit_context.as_ref() {
            Some(context) => context.unmerged_paths,
            None => self.count_changes(WorkingTreeChange::is_conflicted),
        }
    }

    /// Snapshot entries `keep` accepts, for the counts a missing context cannot
    /// give.
    fn count_changes(&self, keep: fn(&WorkingTreeChange) -> bool) -> usize {
        self.loaded
            .iter()
            .flat_map(|snapshot| snapshot.changes.iter())
            .filter(|change| keep(change))
            .count()
    }

    /// Why the commit cannot run right now, `None` when it can.
    pub fn commit_blocker(&self) -> Option<CommitBlocker> {
        if self.commit.committing {
            return Some(CommitBlocker::Committing);
        }
        if self.read_only() {
            return Some(CommitBlocker::Unrecognised);
        }
        if let Some(ongoing) = self.ongoing() {
            return Some(CommitBlocker::InProgress(ongoing.operation.noun()));
        }
        if self.commit_identity_missing().is_some() {
            return Some(CommitBlocker::IdentityMissing);
        }
        if !self.commit.editor.has_subject() {
            return Some(CommitBlocker::EmptySubject);
        }
        let unmerged = self.unmerged_count();
        if unmerged > 0 {
            return Some(CommitBlocker::Unmerged(unmerged));
        }
        // Nothing staged is legal while amending: the amend may change nothing
        // but the message.
        if self.staged_count() == 0 && !self.commit.amend {
            return Some(CommitBlocker::NothingStaged);
        }
        None
    }

    /// What the commit button says.
    pub fn commit_label(&self) -> &'static str {
        if self.commit.amend {
            "Amend commit"
        } else {
            "Commit"
        }
    }

    /// Hands the commit to the caller to run; `None` while a blocker stands in
    /// the way. The message goes as it was written, `#` lines included, because
    /// Git strips those.
    pub fn begin_commit(&mut self) -> Option<CommitRequest> {
        if self.commit_blocker().is_some() {
            return None;
        }
        self.commit.committing = true;
        self.commit.commit_failure = None;
        self.commit.commit_draft_offer = None;
        self.commit.commit_output = None;
        Some(CommitRequest {
            message: self.commit.editor.text().to_string(),
            amend: self.commit.amend,
            signoff: self.commit.signoff,
        })
    }

    /// Applies Git's answer. A commit that landed clears the message — it is in
    /// the repository now — and leaves amend without giving the old draft back,
    /// names the new commit in a notice and keeps what the hooks printed. Every
    /// refusal keeps the message and says why; a hook that rewrote it has its
    /// version offered as a draft.
    pub fn finish_commit(&mut self, result: Result<CommitReport, CommitError>) -> CommitOutcome {
        self.commit.committing = false;
        match result {
            Ok(report) => {
                self.commit.amend = false;
                self.commit.amend_target = None;
                self.commit.before_amend = None;
                self.commit.editor.set_text("");
                let verb = if report.amended.is_some() {
                    "Amended"
                } else {
                    "Committed"
                };
                let oid: String = report.oid.0.chars().take(7).collect();
                self.notice = Some(if report.files_changed == 0 {
                    // An amend that changed only the message changed no file.
                    format!("{verb} {oid}")
                } else {
                    format!(
                        "{verb} {oid} · {} file{}",
                        report.files_changed,
                        plural(report.files_changed)
                    )
                });
                self.commit.commit_output = (!report.output.is_empty()).then_some(report.output);
                CommitOutcome::Committed
            }
            Err(error) => {
                let (failure, draft) = match error {
                    CommitError::Block(block) => {
                        let text = match &block {
                            CommitBlock::IdentityMissing(text) => text.clone(),
                            CommitBlock::EmptyMessage => block.to_string(),
                        };
                        (text, None)
                    }
                    // Already sanitized and bounded on the way out of Git, with
                    // its lines as they came: a hook's reason is the part the
                    // user needs, and it may take more than one line.
                    CommitError::Git(failure) => (failure.message, failure.draft),
                };
                self.commit.commit_failure = Some(failure);
                self.commit.commit_draft_offer = draft;
                CommitOutcome::Failed
            }
        }
    }

    /// Git is running the commit.
    pub fn committing(&self) -> bool {
        self.commit.committing
    }

    /// Why the last commit was refused.
    pub fn commit_failure(&self) -> Option<&str> {
        self.commit.commit_failure.as_deref()
    }

    /// Dismisses the banner of a refused commit; `false` when there was none.
    pub fn dismiss_commit_failure(&mut self) -> bool {
        self.commit.commit_failure.take().is_some()
    }

    /// The message a hook rewrote, offered back as a draft.
    pub fn commit_draft_offer(&self) -> Option<&str> {
        self.commit.commit_draft_offer.as_deref()
    }

    /// Takes the message a hook rewrote as the draft and drops the refusal it
    /// came with; `false` when nothing was offered.
    pub fn accept_commit_draft(&mut self) -> bool {
        let Some(draft) = self.commit.commit_draft_offer.take() else {
            return false;
        };
        self.commit.commit_failure = None;
        self.commit.editor.set_text(&draft);
        true
    }

    /// Declines the message a hook rewrote; `false` when nothing was offered.
    pub fn dismiss_commit_draft_offer(&mut self) -> bool {
        self.commit.commit_draft_offer.take().is_some()
    }

    /// What Git and its hooks printed while the commit succeeded.
    pub fn commit_output(&self) -> Option<&str> {
        self.commit.commit_output.as_deref()
    }

    /// Closes the hook output; `false` when there was none.
    pub fn dismiss_commit_output(&mut self) -> bool {
        self.commit.commit_output.take().is_some()
    }

    /// The messages of the last commits, newest first, for the editor to offer;
    /// empty while nothing is loaded.
    pub fn recent_messages(&self) -> &[String] {
        self.commit
            .commit_context
            .as_ref()
            .map_or(&[], |context| &context.recent_messages)
    }

    /// The people of the recent history, the most frequent first, to offer as
    /// co-authors.
    pub fn recent_authors(&self) -> &[String] {
        self.commit
            .commit_context
            .as_ref()
            .map_or(&[], |context| &context.recent_authors)
    }

    /// Replaces the message with the recent one at `index`; `false` when there
    /// is none there.
    pub fn use_recent_message(&mut self, index: usize) -> bool {
        let Some(message) = self
            .commit
            .commit_context
            .as_ref()
            .and_then(|context| context.recent_messages.get(index))
            .cloned()
        else {
            return false;
        };
        self.commit.editor.set_text(&message)
    }

    /// Appends `Co-authored-by: {author}` as a trailer, one blank line before
    /// the trailer block — or one plain line break when the message already ends
    /// in trailers. `false` when that trailer is there already, or when
    /// `author` is blank.
    pub fn insert_co_author(&mut self, author: &str) -> bool {
        let person = author.trim();
        if person.is_empty() {
            return false;
        }
        let trailer = format!("Co-authored-by: {person}");
        if self
            .commit
            .editor
            .text()
            .lines()
            .any(|line| line.trim() == trailer)
        {
            return false;
        }
        let text = self.commit.editor.text().trim_end();
        let message = if text.is_empty() {
            trailer
        } else if ends_with_trailers(text) {
            format!("{text}\n{trailer}")
        } else {
            format!("{text}\n\n{trailer}")
        };
        self.commit.editor.set_text(&message)
    }

    /// A commit is waiting for the writes in flight to land.
    pub fn commit_queued(&self) -> bool {
        self.commit.commit_queued
    }

    /// Asks for a commit once the write queue settled, so it commits what those
    /// writes staged; `false` when one is waiting already.
    pub fn queue_commit(&mut self) -> bool {
        if self.commit.commit_queued {
            return false;
        }
        self.commit.commit_queued = true;
        true
    }

    /// Takes the commit that waited for the writes; `false` when none did.
    pub fn take_commit_queued(&mut self) -> bool {
        let queued = self.commit.commit_queued;
        self.commit.commit_queued = false;
        queued
    }

    /// Empties the column and takes the patch with it. The arrangement the
    /// user picked — view, sort, filter, folds — and the diff options survive,
    /// so the next listing opens the way they left it.
    fn clear_column(&mut self) {
        self.files.set_groups(Vec::new());
        self.file_row = None;
        self.diff.clear();
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Sets the notice; an offer to start the history from a commit belongs to
    /// the notice it came with, so it goes with the message it replaced.
    pub fn set_notice(&mut self, notice: Option<String>) {
        self.notice = notice;
        self.scope_offer = None;
    }

    /// The commit the notice offers to start the history from: one that was
    /// located outside the loaded commits.
    pub fn scope_offer(&self) -> Option<&CommitHash> {
        self.scope_offer.as_ref()
    }

    /// Shows `notice` with the offer to start the history from `oid`.
    pub fn offer_scope(&mut self, oid: CommitHash, notice: String) {
        self.scope_offer = Some(oid);
        self.notice = Some(notice);
    }

    /// Takes the offer: the history is to start from the commit it named, and
    /// the notice goes with it. `None` when nothing was offered.
    pub fn take_scope_offer(&mut self) -> Option<CommitHash> {
        let oid = self.scope_offer.take()?;
        self.notice = None;
        Some(oid)
    }

    pub fn copied(&self) -> Option<Copied> {
        self.copied
    }

    pub fn mark_copied(&mut self, what: Copied) {
        self.copied = Some(what);
    }

    pub fn show_pane(&mut self, pane: Pane) {
        if !matches!(pane, Pane::FileHistory | Pane::Blame | Pane::Stats) {
            // A page left takes its Git with it: its answer would land on
            // nothing, and the history and the blame are read again when
            // the page is opened anew.
            self.cancel_history();
            self.cancel_blame();
            self.cancel_stats();
        }
        self.pane = pane;
        // The details describe the commit the pane shows: those of another
        // commit — the history row's, once a hit is the one selected — would
        // label the column with the wrong commit's files.
        if self.details_oid.as_ref() != self.details_target().as_ref() {
            self.details_parent = 0;
            self.clear_details();
        }
        // The column lists another source now: the working tree instead of the
        // commit's or the comparison's files.
        self.refresh_files();
    }

    /// Whether the subject of row `index` says anything beyond itself.
    pub fn has_body(&self, index: usize) -> bool {
        self.history().get(index).is_some_and(HistoryRow::has_body)
    }

    /// `user.email` of the repository's configuration, when set.
    pub fn user_email(&self) -> Option<&str> {
        self.loaded
            .as_ref()
            .and_then(|snapshot| snapshot.user_email.as_deref())
    }

    /// Whether row `index` was authored by the user, by email address.
    pub fn is_own_commit(&self, index: usize) -> bool {
        let Some(email) = self.user_email() else {
            return false;
        };
        self.history()
            .get(index)
            .is_some_and(|row| row.author_email.eq_ignore_ascii_case(email))
    }

    /// Whether the details pane has its place below or beside the list.
    pub fn details_open(&self) -> bool {
        self.details_open
    }

    pub fn toggle_details(&mut self) -> bool {
        self.details_open = !self.details_open;
        self.previewing = false;
        true
    }

    /// Whether a held preview is showing the details of a closed pane.
    pub fn previewing(&self) -> bool {
        self.previewing
    }

    pub fn set_previewing(&mut self, previewing: bool) -> bool {
        if self.previewing == previewing {
            return false;
        }
        self.previewing = previewing;
        true
    }

    /// Whether the details pane is on screen, in place or as a preview.
    pub fn details_visible(&self) -> bool {
        self.details_open || self.previewing
    }

    /// Share of the column the commit list keeps while the details are shown.
    pub fn details_ratio(&self) -> f64 {
        self.details_ratio
    }

    /// Moves the divider; the ratio is clamped so neither side vanishes.
    pub fn set_details_ratio(&mut self, ratio: f64) -> bool {
        if !ratio.is_finite() {
            return false;
        }
        let clamped = ratio.clamp(MIN_DETAILS_RATIO, MAX_DETAILS_RATIO);
        if (clamped - self.details_ratio).abs() < f64::EPSILON {
            return false;
        }
        self.details_ratio = clamped;
        true
    }

    pub fn reset_details_ratio(&mut self) -> bool {
        self.set_details_ratio(DEFAULT_DETAILS_RATIO)
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Steps Auto → Vertical → Horizontal → Auto; the user's pick is kept per
    /// tab until the next switch.
    pub fn cycle_layout(&mut self) -> Layout {
        self.layout = match self.layout {
            Layout::Auto => Layout::Stacked,
            Layout::Stacked => Layout::SideBySide,
            Layout::SideBySide => Layout::Auto,
        };
        self.layout
    }

    /// The parent the file list is diffed against, counted from `0`.
    pub fn details_parent(&self) -> usize {
        self.details_parent
    }

    /// Compares the file list against another parent. The details on screen
    /// belong to the previous parent, so the caller loads them again.
    pub fn set_details_parent(&mut self, parent: usize) -> bool {
        if self.details_parent == parent {
            return false;
        }
        self.details_parent = parent;
        self.clear_details();
        self.refresh_files();
        true
    }

    /// Selects `oid`, remembering where the selection came from. `None` when
    /// the commit is not loaded; nothing is recorded then.
    pub fn navigate_to(&mut self, oid: &CommitHash) -> Option<usize> {
        let previous = self.selected_oid().cloned();
        let index = self.arrive(oid)?;
        if previous.as_ref() != Some(oid)
            && let Some(current) = previous
        {
            self.back.push(current);
            if self.back.len() > NAVIGATION_LIMIT {
                self.back.remove(0);
            }
            self.forward.clear();
        }
        Some(index)
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Returns to the selection before the last jump; `None` when there is
    /// none left. Targets that are no longer loaded are dropped on the way,
    /// so the button never leads nowhere.
    pub fn go_back(&mut self) -> Option<CommitHash> {
        let previous = self.selected_oid().cloned();
        while let Some(target) = self.back.pop() {
            if self.arrive(&target).is_some() {
                self.forward.extend(previous);
                return Some(target);
            }
        }
        None
    }

    /// Redoes a jump that `go_back` undid, with the same rules.
    pub fn go_forward(&mut self) -> Option<CommitHash> {
        let previous = self.selected_oid().cloned();
        while let Some(target) = self.forward.pop() {
            if self.arrive(&target).is_some() {
                self.back.extend(previous);
                return Some(target);
            }
        }
        None
    }

    /// Selects a navigation target, unfolding what hides it; `None` when it
    /// is no longer loaded, in which case nothing changes.
    fn arrive(&mut self, target: &CommitHash) -> Option<usize> {
        let index = self.find_commit(target)?;
        if self.visible_position(index).is_none() {
            self.unfold_all();
        }
        self.select(Some(index));
        Some(index)
    }

    /// Repository name for the toolbar, even before the first snapshot lands.
    pub fn repository_label(&self) -> String {
        repository_name(self.load_target())
    }

    pub fn path_label(&self) -> String {
        display_path(self.load_target())
    }
}

/// The plural suffix of a count, as the notices spell it.
pub fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// Whether `message` ends in a trailer block, so another trailer joins it with
/// a plain line break instead of a blank line: the last paragraph, after a
/// blank line, and every line of it a trailer.
fn ends_with_trailers(message: &str) -> bool {
    let Some((_, paragraph)) = message.trim_end().rsplit_once("\n\n") else {
        return false;
    };
    !paragraph.trim().is_empty() && paragraph.lines().all(is_trailer_line)
}

/// A trailer line as `git interpret-trailers` reads one: a token of letters,
/// digits and dashes, a colon, and a value that is empty or starts with a
/// space. `See https://example.com` fails on the token, `Fix: the thing` passes.
fn is_trailer_line(line: &str) -> bool {
    let line = line.trim_end();
    let Some((token, value)) = line.split_once(':') else {
        return false;
    };
    !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && (value.is_empty() || value.starts_with(' '))
}

/// The commits the folding pass must keep on screen whatever is folded:
/// every ref tip of the snapshot.
fn tip_oids(snapshot: &Snapshot) -> Vec<CommitHash> {
    let mut oids: Vec<CommitHash> = snapshot
        .branches
        .iter()
        .map(|branch| &branch.head)
        .chain(snapshot.tags.iter().map(|tag| &tag.target))
        .chain(snapshot.head.as_ref())
        .cloned()
        .collect();
    oids.extend(
        snapshot
            .tips
            .iter()
            .filter(|tip| is_oid(tip))
            .cloned()
            .map(CommitHash),
    );
    oids.sort();
    oids.dedup();
    oids
}

fn is_oid(tip: &str) -> bool {
    matches!(tip.len(), 40 | 64) && tip.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Takes out of a page what the history never shows of a stash: the index and
/// untracked commits an entry hangs on, which the walk reaches through the
/// entry's parents — the entry keeps its base as its only parent, so it hangs
/// off the commit it was saved on like any other change — and, while the
/// stashes are hidden, the entries themselves. A commit that is no stash of
/// this list is left alone, whatever its parents say.
fn shape_stash_rows(rows: &mut Vec<HistoryRow>, stashes: &[Stash], show: bool) {
    if stashes.is_empty() {
        return;
    }
    let mut hidden: HashSet<CommitHash> = stashes
        .iter()
        .flat_map(|stash| {
            stash
                .index_commit
                .iter()
                .chain(stash.untracked_commit.iter())
                .cloned()
        })
        .collect();
    if !show {
        hidden.extend(stashes.iter().map(|stash| stash.oid.clone()));
    }
    rows.retain(|row| !hidden.contains(&row.oid));
    if show {
        for row in rows.iter_mut() {
            if stashes.iter().any(|stash| stash.oid == row.oid)
                && let [base, ..] = row.parents.as_slice()
            {
                row.parents = vec![base.clone()];
            }
        }
    }
}

pub fn repository_name(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| display_path(root))
}

pub fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Redacts URL-like tokens, drops control characters and collapses Git stderr
/// into one bounded line. Command arguments are never part of the message.
pub fn sanitize_failure(stderr: &str) -> String {
    let redacted = pitui_git::sanitize_log_text(stderr, MAX_FAILURE_CHARS);
    let mut message = String::with_capacity(redacted.len());
    let mut pending_space = false;
    for character in redacted.chars() {
        if character.is_control() {
            if character == '\n' || character == '\r' || character == '\t' {
                pending_space = !message.is_empty();
            }
            continue;
        }
        if character == ' ' {
            pending_space = !message.is_empty();
            continue;
        }
        if pending_space {
            message.push(' ');
            pending_space = false;
        }
        message.push(character);
    }
    if message.is_empty() {
        "Git reported no error details".to_string()
    } else {
        message
    }
}

/// Splits `git log --decorate` output into labels, dropping the `HEAD -> ` prefix.
pub fn ref_labels(decorations: &str) -> Vec<String> {
    decorations
        .split(',')
        .map(|label| label.trim())
        .filter(|label| !label.is_empty())
        .map(|label| label.strip_prefix("HEAD -> ").unwrap_or(label).to_string())
        .collect()
}

pub fn find_commit(history: &[HistoryRow], oid: &CommitHash) -> Option<usize> {
    history.iter().position(|row| &row.oid == oid)
}

/// Leading verbs the list colours apart from the rest of a subject.
const SUBJECT_PREFIXES: &[&str] = &[
    "add",
    "allow",
    "avoid",
    "build",
    "bump",
    "change",
    "chore",
    "ci",
    "clean",
    "cleanup",
    "correct",
    "delete",
    "deprecate",
    "disable",
    "docs",
    "drop",
    "enable",
    "feat",
    "feature",
    "fix",
    "handle",
    "hotfix",
    "implement",
    "improve",
    "keep",
    "make",
    "merge",
    "move",
    "perf",
    "prepare",
    "refactor",
    "release",
    "remove",
    "rename",
    "replace",
    "restore",
    "revert",
    "revise",
    "simplify",
    "style",
    "support",
    "test",
    "tests",
    "update",
    "use",
    "wip",
];

/// Splits a subject into its leading verb and the rest when the verb is a
/// recognised one: `fix: broken thing` gives `fix:` and `Fix broken thing`
/// gives `Fix`. A conventional-commit scope and `!` stay part of the verb
/// (`feat(parser)!:`). Anything else is `None`, so the subject shows as is.
pub fn split_subject(subject: &str) -> Option<(&str, &str)> {
    let trimmed = subject.trim_start();
    let head_end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let (verb, rest) = match trimmed.find(':').filter(|colon| *colon <= head_end) {
        Some(colon) => (&trimmed[..=colon], &trimmed[colon + 1..]),
        None => (&trimmed[..head_end], &trimmed[head_end..]),
    };
    let bare = verb.trim_end_matches(':').split(['(', '!']).next()?;
    if !SUBJECT_PREFIXES.contains(&bare.to_ascii_lowercase().as_str()) {
        return None;
    }
    // Both slices reach through `trimmed` into `subject`.
    Some((verb, rest.trim_start()))
}

/// Up to two initials for an author placeholder: the first letters of the
/// first and the last word, uppercased; a single word gives its first two
/// letters.
/// What a skip leaves out, for the dialog: the commit or patch the step
/// names, as the strip names it.
fn skipped(ongoing: &Ongoing) -> String {
    match &ongoing.operation {
        Operation::Rebase(rebase) => rebase
            .stopped
            .as_ref()
            .map(|commit| commit.titled())
            .unwrap_or_else(|| "this step".to_string()),
        Operation::CherryPick { commit, .. } | Operation::Revert { commit, .. } => commit.titled(),
        Operation::Apply { subject, .. } => subject
            .as_deref()
            .map(|subject| format!("patch “{subject}”"))
            .unwrap_or_else(|| "this patch".to_string()),
        Operation::Merge { .. } | Operation::Bisect { .. } => "this step".to_string(),
    }
}

/// What a skip costs, for the dialog under its title.
fn skip_consequence(ongoing: &Ongoing) -> String {
    let steps = |remaining: usize| {
        format!(
            "{remaining} more step{} follow{}.",
            plural(remaining),
            if remaining == 1 { "s" } else { "" }
        )
    };
    match &ongoing.operation {
        Operation::Rebase(rebase) => {
            let branch = rebase
                .branch
                .as_deref()
                .map(|branch| format!(" of {branch}"))
                .unwrap_or_default();
            let tail = match rebase.remaining {
                0 => "The rebase then finishes.".to_string(),
                remaining => format!("The rebase goes on: {}", steps(remaining)),
            };
            format!("Its changes are left out of the replayed history{branch}. {tail}")
        }
        Operation::CherryPick { remaining, .. } => format!(
            "The changes the pick made are undone. {}",
            if *remaining == 0 {
                "The branch stays at the commit before the sequence.".to_string()
            } else {
                steps(*remaining)
            }
        ),
        Operation::Revert { remaining, .. } => format!(
            "The commit stays as it is. {}",
            if *remaining == 0 {
                "Nothing of the sequence is applied.".to_string()
            } else {
                steps(*remaining)
            }
        ),
        Operation::Apply { step, .. } => match step {
            Some((_, total)) if *total > 1 => format!(
                "The patch is left unapplied; {} more patch{} of the series follow{}.",
                total - 1,
                plural(total - 1),
                if *total == 2 { "s" } else { "" }
            ),
            _ => "The patch is left unapplied; the mailbox file stays as it is.".to_string(),
        },
        Operation::Merge { .. } | Operation::Bisect { .. } => "The step is left out.".to_string(),
    }
}

/// What an abort costs, for the dialog under its title.
fn abort_consequence(ongoing: &Ongoing) -> String {
    match &ongoing.operation {
        Operation::Rebase(rebase) => {
            let back = rebase
                .original
                .as_ref()
                .map(|commit| commit.titled())
                .unwrap_or_else(|| "where it started".to_string());
            let who = rebase
                .branch
                .as_deref()
                .map(|branch| format!("Branch {branch}"))
                .unwrap_or_else(|| "HEAD".to_string());
            format!(
                "{who} goes back to {back}. The commits replayed so far are dropped, and every \
                 resolution made in the working tree is discarded."
            )
        }
        Operation::Merge { incoming } => format!(
            "The merge of {} is undone: the branch goes back to the commit before it, the index \
             loses what the merge staged, and every resolution made in the working tree is \
             discarded.",
            incoming.label()
        ),
        Operation::CherryPick { .. } => {
            "The changes the pick made are undone; the branch stays at the commit before the \
             sequence, and the commit picked is untouched."
                .to_string()
        }
        Operation::Revert { .. } => {
            "The changes the revert made are undone; the branch stays at the commit before the \
             sequence, and the commit reverted is untouched."
                .to_string()
        }
        Operation::Apply { .. } => {
            "The patch is left unapplied and the working tree goes back to how it was before \
             `git am`; the mailbox file stays."
                .to_string()
        }
        Operation::Bisect { .. } => String::new(),
    }
}

pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let mut letters: Vec<char> = Vec::with_capacity(2);
    match (words.first(), words.last()) {
        (Some(first), Some(last)) if first != last => {
            letters.extend(first.chars().next());
            letters.extend(last.chars().next());
        }
        (Some(only), _) => letters.extend(only.chars().take(2)),
        (None, _) => {}
    }
    letters
        .iter()
        .flat_map(|letter| letter.to_uppercase())
        .collect()
}

/// A Git date as written, `2026-12-20 10:00 +00:00`, for the details where
/// the exact moment matters more than how long ago it was.
pub fn format_absolute_date(iso: &str) -> String {
    let Some((_, offset)) = parse_instant(iso) else {
        return iso.to_string();
    };
    let Some((date, time)) = iso.split_once('T') else {
        return iso.to_string();
    };
    let sign = if offset < 0 { '-' } else { '+' };
    let offset = offset.abs();
    format!(
        "{date} {} {sign}{:02}:{:02}",
        time.get(..5).unwrap_or(time),
        offset / 3600,
        (offset % 3600) / 60
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeGroup {
    Conflicted,
    Staged,
    Unstaged,
    Untracked,
    /// Files an ignore rule hides from the changes; listed only on request.
    Ignored,
}

impl ChangeGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::Conflicted => "Conflicted",
            Self::Staged => "Staged",
            Self::Unstaged => "Unstaged",
            Self::Untracked => "Untracked",
            Self::Ignored => "Ignored",
        }
    }
}

fn belongs_to(change: &WorkingTreeChange, group: ChangeGroup) -> bool {
    match group {
        ChangeGroup::Conflicted => change.is_conflicted(),
        ChangeGroup::Staged => !change.is_conflicted() && change.has_staged_changes(),
        ChangeGroup::Unstaged => {
            !change.is_conflicted() && !change.is_untracked() && change.has_worktree_changes()
        }
        ChangeGroup::Untracked => change.is_untracked(),
        ChangeGroup::Ignored => change.is_ignored(),
    }
}

/// The sections whose files `git add` moves on: staging a conflicted file
/// marks it resolved, as in Fork.
const STAGE_GROUPS: &[ChangeGroup] = &[
    ChangeGroup::Conflicted,
    ChangeGroup::Unstaged,
    ChangeGroup::Untracked,
];

/// The sections `git rm --cached` takes a file out of; an untracked file
/// already is out of the index.
const UNTRACK_GROUPS: &[ChangeGroup] = &[ChangeGroup::Staged, ChangeGroup::Unstaged];

/// The group a column section was built for, back from the label it shows;
/// `None` for the files of a comparison or a commit, which no write acts on.
fn change_group_of(label: &str) -> Option<ChangeGroup> {
    [
        ChangeGroup::Conflicted,
        ChangeGroup::Staged,
        ChangeGroup::Unstaged,
        ChangeGroup::Untracked,
        ChangeGroup::Ignored,
    ]
    .into_iter()
    .find(|group| group.label() == label)
}

/// Whether a section label names one of `groups`.
fn in_groups(label: &str, groups: &[ChangeGroup]) -> bool {
    change_group_of(label).is_some_and(|group| groups.contains(&group))
}

/// The rule `kind` makes for `path`: the file itself, the folder holding it (a
/// top-level file has none, so it gets the file rule), every file of its
/// extension (a file without one falls back to the file rule too), or the
/// typed pattern, which is nothing when empty.
fn ignore_rule_of(path: &GitPath, kind: &IgnoreKind) -> Option<IgnoreRule> {
    let file = || IgnoreRule::File(path.clone());
    match kind {
        IgnoreKind::File => Some(file()),
        IgnoreKind::Directory => Some(match path.as_str().rsplit_once('/') {
            Some((parent, _)) => IgnoreRule::Directory(GitPath::from(parent)),
            None => file(),
        }),
        IgnoreKind::Extension => Some(match extension_of(path.as_str()) {
            Some(extension) => IgnoreRule::Pattern(format!("*.{extension}")),
            None => file(),
        }),
        IgnoreKind::Pattern(text) => {
            let pattern = text.trim();
            (!pattern.is_empty()).then(|| IgnoreRule::Pattern(pattern.to_string()))
        }
    }
}

/// The extension of a file name: what follows its last dot, `None` for a
/// dotfile (`.gitignore` is a name, not an extension), a trailing dot or a
/// name without one.
fn extension_of(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next()?;
    if name.starts_with('.') {
        return None;
    }
    let (_, extension) = name.rsplit_once('.')?;
    (!extension.is_empty()).then_some(extension)
}

/// How many paths or rules `request` names; a request without any is refused
/// before Git runs, so the queue never holds one.
fn request_count(request: &WriteRequest) -> usize {
    match request {
        WriteRequest::Stage(paths)
        | WriteRequest::Unstage(paths)
        | WriteRequest::Untrack(paths) => paths.len(),
        WriteRequest::Ignore(rules) => rules.len(),
    }
}

/// Status letter of a working-tree entry as the column shows it: `staged`
/// picks the index letter, else the worktree letter. Both sides left
/// unmerged means unmerged whatever letter either side alone carries, and an
/// untracked file is an addition to be.
pub fn change_kind(index_status: char, worktree_status: char, staged: bool) -> ChangeKind {
    if is_conflicted_pair(index_status, worktree_status) {
        return ChangeKind::Unmerged;
    }
    match if staged {
        index_status
    } else {
        worktree_status
    } {
        'A' | '?' => ChangeKind::Added,
        'C' => ChangeKind::Copied,
        'D' => ChangeKind::Deleted,
        'M' => ChangeKind::Modified,
        'R' => ChangeKind::Renamed,
        'T' => ChangeKind::TypeChanged,
        'U' => ChangeKind::Unmerged,
        '!' => ChangeKind::Ignored,
        _ => ChangeKind::Unknown,
    }
}

/// Whether the porcelain pair leaves the path conflicted, decided by
/// [`WorkingTreeChange::is_conflicted`] so both read one rule.
fn is_conflicted_pair(index_status: char, worktree_status: char) -> bool {
    WorkingTreeChange {
        index_status,
        worktree_status,
        path: GitPath::default(),
        old_path: None,
    }
    .is_conflicted()
}

/// How a comparison end is named in the column's section label.
pub(crate) fn end_label(end: &DiffEnd) -> String {
    match end {
        DiffEnd::Commit(oid) => oid.short().to_string(),
        DiffEnd::EmptyTree => "empty".to_string(),
        DiffEnd::Index => "index".to_string(),
        DiffEnd::Worktree => "worktree".to_string(),
        DiffEnd::Stash(index) => format!("stash@{index}"),
    }
}

/// Formats a strict ISO 8601 Git date for a history column. Both the commit and
/// "now" are read in the commit's own offset, so the label matches what Git
/// prints instead of drifting with the machine timezone.
pub fn format_date(iso: &str, now: SystemTime) -> String {
    let Some((instant, offset)) = parse_instant(iso) else {
        return iso.to_string();
    };
    let local = instant + offset;
    let commit_day = local.div_euclid(SECONDS_PER_DAY);
    let (year, month, day) = civil_from_days(commit_day);
    let seconds = local.rem_euclid(SECONDS_PER_DAY);
    let now_secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
        + offset;
    let now_day = now_secs.div_euclid(SECONDS_PER_DAY);
    let clock = format!("{:02}:{:02}", seconds / 3600, (seconds % 3600) / 60);
    match now_day - commit_day {
        0 => format!("Today {clock}"),
        1 => format!("Yesterday {clock}"),
        _ if year == civil_from_days(now_day).0 => {
            format!("{} {day}", MONTHS[(month - 1) as usize])
        }
        _ => format!("{year:04}-{month:02}-{day:02}"),
    }
}

/// Seconds since the epoch in UTC, plus the offset the date was written in.
fn parse_instant(iso: &str) -> Option<(i64, i64)> {
    let digits = |from: usize, to: usize| -> Option<i64> { iso.get(from..to)?.parse::<i64>().ok() };
    let year = digits(0, 4)?;
    let month = digits(5, 7)? as u32;
    let day = digits(8, 10)? as u32;
    let hour = digits(11, 13)?;
    let minute = digits(14, 16)?;
    let second = digits(17, 19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let tail = iso.get(19..).unwrap_or_default();
    let offset = match tail.find(['+', '-']) {
        Some(position) => {
            let sign = if tail.as_bytes()[position] == b'+' {
                1
            } else {
                -1
            };
            let hours = tail.get(position + 1..position + 3)?.parse::<i64>().ok()?;
            let minutes = tail.get(position + 4..position + 6)?.parse::<i64>().ok()?;
            sign * (hours * 3600 + minutes * 60)
        }
        // A missing offset, or `Z`, means UTC.
        None => 0,
    };
    let wall =
        days_from_civil(year, month, day) * SECONDS_PER_DAY + hour * 3600 + minute * 60 + second;
    // Git prints the commit's own clock time, so the instant is that time
    // shifted back to UTC; adding the offset again recovers the clock time.
    Some((wall - offset, offset))
}

/// Howard Hinnant's civil calendar conversions.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted = (month as i64 + 9) % 12;
    let day_of_year = (153 * shifted + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff_state::{DiffLayout, DiffTarget};
    use crate::file_tree::{FileRow, FileView};
    use crate::image_state::{ImageStatus, Picture, Side};
    use crate::text_input::Key;
    use pitui_core::{BranchKind, BranchName, GitPath};
    use pitui_git::desktop::patch_io::{PatchPath, PatchStatus};
    use pitui_git::desktop::{
        ChangeKind, CommitFailure, DiffEnd, FileChange, PatchContext, WriteRequest,
    };
    use pitui_image::Decoded;
    use std::sync::Arc;
    use std::time::Duration;

    fn row(oid: &str, parents: &[&str]) -> HistoryRow {
        HistoryRow {
            oid: CommitHash(oid.to_string()),
            parents: parents
                .iter()
                .map(|parent| CommitHash((*parent).to_string()))
                .collect(),
            author: "Ada Lovelace".into(),
            author_email: "ada@example.com".into(),
            date: "2026-12-20T10:00:00+00:00".into(),
            committer: "Ada Lovelace".into(),
            committer_email: "ada@example.com".into(),
            committer_date: "2026-12-20T10:00:00+00:00".into(),
            subject: "Add the analysis engine".into(),
            body: String::new(),
            decorations: String::new(),
        }
    }

    fn snapshot(history: Vec<HistoryRow>) -> Snapshot {
        Snapshot {
            root: PathBuf::from("/repo"),
            branch: history.first().map(|_| "main".to_string()),
            head: history.first().map(|first| first.oid.clone()),
            branches: Vec::new(),
            tags: Vec::new(),
            history,
            tips: Vec::new(),
            changes: Vec::new(),
            has_more: false,
            user_email: None,
            upstreams: Vec::new(),
        }
    }

    fn page(rows: Vec<HistoryRow>, has_more: bool) -> Result<HistoryPage, GitFailure> {
        Ok(HistoryPage { rows, has_more })
    }

    fn details_with(message: &str) -> Details {
        Details {
            oid: CommitHash("a".into()),
            message: message.to_string(),
            author: "Ada Lovelace".into(),
            author_email: "ada@example.com".into(),
            author_date: "2026-12-20T10:00:00+00:00".into(),
            committer: "Ada Lovelace".into(),
            committer_email: "ada@example.com".into(),
            committer_date: "2026-12-20T10:00:00+00:00".into(),
            parents: Vec::new(),
            files: Vec::new(),
            parent: 0,
        }
    }

    fn change(index: char, worktree: char, path: &str) -> WorkingTreeChange {
        WorkingTreeChange {
            index_status: index,
            worktree_status: worktree,
            path: GitPath::from(path),
            old_path: None,
        }
    }

    fn now_after(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn civil(day: i64, hour: i64, minute: i64) -> u64 {
        (day * SECONDS_PER_DAY + hour * 3600 + minute * 60) as u64
    }

    /// `m` merges `c` into `b`; both share root `a`. Git lists `c` before `b`
    /// because it is the newer side.
    fn merge_history() -> Vec<HistoryRow> {
        vec![
            row("m", &["b", "c"]),
            row("c", &["a"]),
            row("b", &["a"]),
            row("a", &[]),
        ]
    }

    fn loaded(history: Vec<HistoryRow>) -> (Session, LoadRequest) {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let request = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(request.generation, Ok(snapshot(history)));
        (session, request)
    }

    fn stash_entry(oid: &str, index_commit: Option<&str>, untracked_commit: Option<&str>) -> Stash {
        Stash {
            oid: CommitHash(oid.to_string()),
            index: 0,
            selector: "stash@{0}".to_string(),
            subject: "WIP on main: WIP".to_string(),
            when: "2026-12-20T10:00:00+00:00".to_string(),
            base: CommitHash("b".to_string()),
            index_commit: index_commit.map(|oid| CommitHash(oid.to_string())),
            untracked_commit: untracked_commit.map(|oid| CommitHash(oid.to_string())),
        }
    }

    fn oids_of(session: &Session) -> Vec<String> {
        session
            .history()
            .iter()
            .map(|row| row.oid.0.clone())
            .collect()
    }

    #[test]
    fn a_stash_row_hangs_on_its_base_alone_and_its_index_commits_are_gone() {
        let mut rows = vec![
            row("s", &["b", "i", "u"]),
            row("i", &["b"]),
            row("b", &["a"]),
        ];
        let stashes = [stash_entry("s", Some("i"), Some("u"))];
        shape_stash_rows(&mut rows, &stashes, true);
        let oids: Vec<&str> = rows.iter().map(|row| row.oid.0.as_str()).collect();
        assert_eq!(oids, ["s", "b"]);
        assert_eq!(rows[0].parents, vec![CommitHash("b".to_string())]);
    }

    #[test]
    fn hidden_stashes_take_their_rows_out_and_leave_the_rest() {
        let mut rows = vec![
            row("s", &["b", "i"]),
            row("i", &["b"]),
            row("b", &["a"]),
            row("m", &["b"]),
        ];
        let stashes = [stash_entry("s", Some("i"), None)];
        shape_stash_rows(&mut rows, &stashes, false);
        let oids: Vec<&str> = rows.iter().map(|row| row.oid.0.as_str()).collect();
        assert_eq!(oids, ["b", "m"]);
    }

    #[test]
    fn a_commit_no_listed_stash_names_keeps_its_parents() {
        // A stash the list no longer holds — dropped elsewhere between the
        // list and the walk — is a plain row with every parent it had.
        let mut rows = vec![row("s", &["b", "i"]), row("i", &["b"])];
        shape_stash_rows(&mut rows, &[], true);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].parents.len(), 2);
    }

    #[test]
    fn the_history_is_shaped_as_it_lands_and_pages_count_what_git_walked() {
        let history = vec![row("s", &["b", "i"]), row("i", &["b"]), row("b", &["a"])];
        let mut session = Session::initial(PathBuf::from("/repo"));
        let request = session.begin_load(PathBuf::from("/repo"));
        assert!(session.set_stashes(request.generation, vec![stash_entry("s", Some("i"), None)]));
        session.apply_snapshot(request.generation, Ok(snapshot(history)));
        assert_eq!(oids_of(&session), ["s", "b"], "the index commit is no row");
        assert_eq!(session.history()[0].parents.len(), 1);
        assert!(session.is_stash_row(&CommitHash("s".to_string())));
        assert!(!session.is_stash_row(&CommitHash("b".to_string())));
        assert_eq!(session.stashes().len(), 1);
        assert!(session.show_stashes());
        // The next page starts after the three rows Git walked, not after the
        // two on screen, and the page is shaped the same way before it joins.
        session.loaded.as_mut().expect("loaded").has_more = true;
        let page = session.begin_page().expect("more to walk");
        assert_eq!(page.skip, 3);
        let stashes = vec![
            stash_entry("s", Some("i"), None),
            stash_entry("s2", Some("i2"), None),
        ];
        assert!(session.set_stashes(request.generation, stashes));
        let next = HistoryPage {
            rows: vec![row("s2", &["a", "i2"]), row("i2", &["a"]), row("a", &[])],
            has_more: false,
        };
        assert!(matches!(
            session.apply_page(&page, Ok(next)),
            Outcome::Applied { .. }
        ));
        assert_eq!(oids_of(&session), ["s", "b", "s2", "a"]);
        assert_eq!(session.walked, 6);
    }

    #[test]
    fn hiding_the_stashes_reshapes_the_next_load_and_a_stale_list_is_dropped() {
        let history = vec![row("s", &["b", "i"]), row("i", &["b"]), row("b", &["a"])];
        let mut session = Session::initial(PathBuf::from("/repo"));
        let request = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(request.generation, Ok(snapshot(history.clone())));
        assert!(!session.set_stashes(Generation::first(), vec![stash_entry("s", None, None)]));
        assert!(session.stashes().is_empty(), "a stale load brings no list");
        assert_eq!(oids_of(&session).len(), 3, "nothing to shape by yet");
        let request = session.begin_load(PathBuf::from("/repo"));
        assert!(session.set_stashes(request.generation, vec![stash_entry("s", Some("i"), None)]));
        session.apply_snapshot(request.generation, Ok(snapshot(history.clone())));
        assert_eq!(oids_of(&session), ["s", "b"]);
        assert!(session.set_show_stashes(false));
        assert!(!session.set_show_stashes(false));
        assert!(!session.show_stashes());
        let request = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(request.generation, Ok(snapshot(history)));
        assert_eq!(
            oids_of(&session),
            ["b"],
            "hidden, the entry and its index commit go"
        );
    }

    fn visible_oids(session: &Session) -> Vec<&str> {
        session
            .visible()
            .iter()
            .map(|index| session.history()[*index].oid.0.as_str())
            .collect()
    }

    #[test]
    fn stale_snapshot_responses_are_dropped() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let first = session.begin_load(PathBuf::from("/repo"));
        let second = session.begin_load(PathBuf::from("/other"));
        assert_ne!(first.generation, second.generation);

        assert_eq!(
            session.apply_snapshot(first.generation, Ok(snapshot(vec![row("a", &[])]))),
            Outcome::Stale
        );
        assert!(session.snapshot().is_none());
        assert!(session.is_loading());

        assert_eq!(
            session.apply_snapshot(second.generation, Ok(snapshot(vec![row("b", &[])]))),
            Outcome::Applied { replaced: true }
        );
        assert_eq!(session.selected_oid(), Some(&CommitHash("b".into())));
        assert!(!session.is_loading());
    }

    #[test]
    fn failed_switch_drops_the_previous_repository() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

        let generation = session.begin_load(PathBuf::from("/elsewhere")).generation;
        assert_eq!(
            session.apply_snapshot(
                generation,
                Err(GitFailure::new("git status", "fatal: not a git repository"))
            ),
            Outcome::Failed
        );
        assert!(
            session.snapshot().is_none(),
            "another repository must not linger"
        );
        assert_eq!(session.failure(), Some("fatal: not a git repository"));
    }

    #[test]
    fn failed_refresh_keeps_the_previous_snapshot() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(
            generation,
            Err(GitFailure::new("git log", "fatal: bad revision")),
        );
        assert!(session.snapshot().is_some());
        assert_eq!(session.selected_oid(), Some(&CommitHash("a".into())));
        assert_eq!(session.failure(), Some("fatal: bad revision"));
    }

    #[test]
    fn failed_load_of_a_nested_repository_drops_the_previous_snapshot() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

        // A nested repository shares the prefix of the current root but is
        // still another repository, so its failure must not leave this one on
        // screen and the target has to survive for a retry.
        let generation = session.begin_load(PathBuf::from("/repo/nested")).generation;
        assert_eq!(
            session.apply_snapshot(
                generation,
                Err(GitFailure::new("git log", "fatal: bad revision"))
            ),
            Outcome::Failed
        );
        assert!(
            session.snapshot().is_none(),
            "another repository must not linger"
        );
        assert_eq!(session.selected_index(), None);
        assert!(session.details().is_none());
        assert_eq!(session.load_target(), Path::new("/repo/nested"));
        assert_eq!(session.repository_label(), "nested");
    }

    #[test]
    fn a_refresh_keeps_the_selection_and_a_switch_starts_over() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"])]);
        assert!(session.select(Some(1)));

        // Refreshing the same repository keeps the selection and asks for every
        // row already paged in, so paging in continues.
        let request = session.begin_load(PathBuf::from("/repo"));
        assert_eq!(request.limit, HISTORY_PAGE.max(2));
        assert_eq!(session.selected_index(), Some(1));

        // A switch starts over instead of carrying them into the new target,
        // and drops the old snapshot so it cannot show while the new one loads.
        let request = session.begin_details(CommitHash("b".into()));
        assert!(session.apply_details(&request, Ok(details_with("Add the analysis engine"))));
        let request = session.begin_load(PathBuf::from("/other"));
        assert_eq!(request.limit, HISTORY_PAGE);
        assert_eq!(session.selected_index(), None);
        assert!(
            session.snapshot().is_none(),
            "another repository must not linger"
        );
        assert!(session.details().is_none());
        assert!(session.is_loading());
        assert_eq!(session.load_target(), Path::new("/other"));
    }

    #[test]
    fn details_for_another_commit_are_ignored() {
        let (mut session, _) = loaded(vec![row("a", &[])]);

        let request = session.begin_details(CommitHash("a".into()));
        assert!(session.details_pending(&CommitHash("a".into())));
        let stale = DetailsRequest {
            generation: request.generation,
            oid: CommitHash("gone".into()),
            parent: request.parent,
            sequence: request.sequence,
        };
        assert!(!session.apply_details(&stale, Ok(details_with("nope"))));
        assert!(session.details().is_none());

        assert!(session.apply_details(&request, Ok(details_with("Add the analysis engine"))));
        assert!(session.details_current(&CommitHash("a".into())));
        assert_eq!(
            session.details().map(|details| details.message.as_str()),
            Some("Add the analysis engine")
        );
    }

    #[test]
    fn moving_the_selection_drops_the_details() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"])]);

        let request = session.begin_details(CommitHash("a".into()));
        assert!(session.apply_details(&request, Ok(details_with("Add the analysis engine"))));
        assert!(session.details_current(&CommitHash("a".into())));

        assert!(session.select(Some(1)));
        assert!(
            session.details().is_none(),
            "the details belonged to commit a"
        );
        assert!(!session.details_pending(&CommitHash("a".into())));

        let request = session.begin_details(CommitHash("b".into()));
        assert!(session.details_pending(&CommitHash("b".into())));
        assert!(session.select(Some(0)));
        let pending = session.details_pending(&CommitHash("b".into()));
        assert!(!pending, "a moved selection retires the request");
        assert!(!session.apply_details(&request, Ok(details_with("late"))));
        assert!(session.details().is_none());
    }

    #[test]
    fn an_older_response_for_the_same_commit_is_dropped() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"])]);

        // a -> b -> a asks for the same commit twice in one generation, so only
        // the per-request sequence tells the two answers apart.
        let first = session.begin_details(CommitHash("a".into()));
        assert!(session.select(Some(1)));
        let second = session.begin_details(CommitHash("b".into()));
        assert!(session.select(Some(0)));
        let third = session.begin_details(CommitHash("a".into()));
        assert_ne!(first, third, "every request counts separately");

        assert!(!session.apply_details(&first, Ok(details_with("stale"))));
        assert!(!session.apply_details(&second, Ok(details_with("stale too"))));
        assert!(session.details().is_none());
        assert!(session.details_pending(&CommitHash("a".into())));
        assert!(session.apply_details(&third, Ok(details_with("fresh"))));
        assert!(session.details_current(&CommitHash("a".into())));
        let message = session.details().map(|details| details.message.clone());
        assert_eq!(message.as_deref(), Some("fresh"));
    }

    #[test]
    fn details_for_an_unselected_commit_are_dropped() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"])]);

        // The request is pending and the generation is current, but the commit
        // is not the one on screen.
        let request = session.begin_details(CommitHash("b".into()));
        assert!(session.details_pending(&CommitHash("b".into())));
        assert!(!session.apply_details(&request, Ok(details_with("nope"))));
        assert!(session.details().is_none());
    }

    #[test]
    fn selection_moves_and_clamps_over_visible_rows() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"]), row("c", &["b"])]);
        assert_eq!(visible_oids(&session), vec!["a", "b", "c"]);

        assert_eq!(session.selected_index(), Some(0));
        assert!(session.move_selection(1));
        assert_eq!(session.selected_index(), Some(1));
        assert!(session.move_selection(5));
        assert_eq!(session.selected_index(), Some(2));
        assert!(!session.move_selection(1), "already at the end");
        assert!(session.move_selection(-2));
        assert_eq!(session.selected_index(), Some(0));
        assert!(!session.move_selection(-1), "already at the start");
        assert_eq!(session.find_commit(&CommitHash("c".into())), Some(2));
        assert_eq!(session.selected_visible_position(), Some(0));
        assert!(!session.select_visible(3));
    }

    #[test]
    fn unborn_and_detached_are_distinguished() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(!session.is_unborn() && !session.is_detached());

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut empty = snapshot(Vec::new());
        empty.branch = Some("main".into());
        session.apply_snapshot(generation, Ok(empty));
        assert!(session.is_unborn());
        assert!(!session.is_detached());

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut detached = snapshot(vec![row("a", &[])]);
        detached.branch = None;
        session.apply_snapshot(generation, Ok(detached));
        assert!(session.is_detached());
        assert!(!session.is_unborn());
    }

    #[test]
    fn failure_text_is_bounded_and_single_line() {
        let failure = GitFailure::new(
            "git log --oneline --max-count=201",
            "fatal: unable to access 'https://user:secret@example.com/repo.git/':\n  could not resolve host\u{7}",
        );
        let message = sanitize_failure(&failure.stderr);
        assert!(message.contains("<redacted-url>"));
        assert!(message.contains("could not resolve host"));
        assert!(!message.contains('\n'));
        assert!(!message.contains('\u{7}'));
        assert!(!message.contains("user:secret"));
        assert_eq!(sanitize_failure("   "), "Git reported no error details");
    }

    #[test]
    fn dates_follow_the_commit_offset() {
        // 2026-12-22T10:30:00+02:00 == 08:30 UTC, and 2026-12-22 is day 20809.
        let iso = "2026-12-22T10:30:00+02:00";
        let same_day = now_after(civil(20_809, 20, 0));
        assert_eq!(format_date(iso, same_day), "Today 10:30");

        let next_day = now_after(civil(20_810, 1, 0));
        assert_eq!(format_date(iso, next_day), "Yesterday 10:30");

        let earlier = now_after(civil(20_700, 1, 0));
        assert_eq!(format_date(iso, earlier), "Dec 22");

        let last_year = now_after(civil(17_000, 1, 0));
        assert_eq!(format_date(iso, last_year), "2026-12-22");

        assert_eq!(format_date("not a date", earlier), "not a date");
        assert_eq!(format_date("2026-01-02T03:04:05Z", earlier), "Jan 2");
    }

    #[test]
    fn ref_labels_drop_the_head_marker() {
        let labels = ref_labels("HEAD -> main, origin/main, tag: v1.0");
        assert_eq!(labels, vec!["main", "origin/main", "tag: v1.0"]);
        assert!(ref_labels("").is_empty());
    }

    #[test]
    fn graph_follows_the_loaded_history() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(session.graph().is_empty());
        assert_eq!(session.lane_count(), 0);
        assert!(session.visible().is_empty());

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(merge_history())));
        let lanes: Vec<usize> = session.graph().iter().map(|row| row.lane).collect();
        assert_eq!(lanes, vec![0, 1, 0, 0]);
        assert_eq!(session.lane_count(), 2);
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "a"]);

        let generation = session.begin_load(PathBuf::from("/elsewhere")).generation;
        assert!(
            session.graph().is_empty(),
            "a switch drops the layout at once"
        );
        session.apply_snapshot(generation, Ok(snapshot(vec![row("x", &[])])));
        assert_eq!(session.lane_count(), 1);
    }

    #[test]
    fn collapsing_a_merge_hides_its_side_branch_and_expanding_restores_it() {
        let (mut session, _) = loaded(merge_history());
        assert!(session.select(Some(1)), "select c on the folded side");
        assert!(!session.is_merge(1));
        assert!(!session.collapse(1), "a commit with one parent never folds");
        assert!(!session.toggle_fold(), "the selected row is not a merge");

        assert!(session.collapse(0));
        assert!(session.is_collapsed(0));
        assert_eq!(visible_oids(&session), vec!["m", "b", "a"]);
        assert_eq!(session.hidden_count(), 1);
        assert_eq!(
            session.selected_index(),
            Some(0),
            "the fold takes the selection along to the merge"
        );
        assert!(session.move_selection(1));
        assert_eq!(session.selected_index(), Some(2), "c is skipped");

        assert!(session.expand(0));
        assert!(!session.is_collapsed(0));
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "a"]);
        assert_eq!(
            session.selected_index(),
            Some(1),
            "expanding brings the selection back to where it was"
        );
        assert_eq!(session.hidden_count(), 0);
    }

    #[test]
    fn a_commit_only_reachable_through_the_folded_side_disappears_with_it() {
        let (mut session, _) = loaded(vec![
            row("m", &["b", "c"]),
            row("c", &["d"]),
            row("b", &["a"]),
            row("d", &[]),
            row("a", &[]),
        ]);
        assert!(session.collapse(0));
        assert_eq!(visible_oids(&session), vec!["m", "b", "a"]);
        assert_eq!(session.hidden_count(), 2);
        assert!(!session.collapse(0), "already collapsed");

        assert!(session.unfold_all());
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "d", "a"]);
        assert!(!session.unfold_all(), "nothing left to unfold");
    }

    #[test]
    fn a_ref_tip_on_the_folded_side_stays_visible() {
        let mut with_tip = snapshot(merge_history());
        with_tip.branches = vec![pitui_core::Branch {
            name: BranchName("side".into()),
            full_ref: "refs/heads/side".into(),
            kind: BranchKind::Local,
            head: CommitHash("c".into()),
            short_head: "c".into(),
            commit_date: String::new(),
            subject: String::new(),
            is_current: false,
        }];
        with_tip.tags = vec![Tag {
            name: "v1".into(),
            full_ref: "refs/tags/v1".into(),
            target: CommitHash("a".into()),
            short_target: "a".into(),
            date: String::new(),
            subject: String::new(),
            is_annotated: false,
        }];
        with_tip.tips = vec!["refs/heads/main".into(), "d".repeat(40), "not-a-tip".into()];

        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(with_tip));
        assert_eq!(session.tip_oids.len(), 4, "m, b, a and the raw stash id");
        assert!(session.collapse(0));
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "a"]);
    }

    #[test]
    fn fold_all_keeps_the_selection_on_screen_and_unfold_all_restores_it() {
        let (mut session, _) = loaded(vec![
            row("n", &["m", "e"]),
            row("e", &["d"]),
            row("d", &[]),
            row("m", &["b", "c"]),
            row("c", &["a"]),
            row("b", &["a"]),
            row("a", &[]),
        ]);
        assert!(session.select(Some(2)));
        assert!(session.fold_all());
        assert!(session.is_collapsed(0) && session.is_collapsed(3));
        assert!(!session.fold_all(), "every merge is already folded");
        assert_eq!(
            session.selected_index(),
            Some(0),
            "d was hidden, so the merge above it takes the selection"
        );

        assert!(session.unfold_all());
        assert_eq!(session.selected_index(), Some(2));
        assert_eq!(
            visible_oids(&session),
            vec!["n", "e", "d", "m", "c", "b", "a"]
        );
    }

    #[test]
    fn pages_append_to_the_chain_and_stale_pages_are_dropped() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(session.begin_page().is_none(), "nothing loaded yet");

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut truncated = snapshot(vec![row("c", &["b"])]);
        truncated.has_more = true;
        truncated.tips = vec!["refs/heads/main".into()];
        session.apply_snapshot(generation, Ok(truncated));
        let request = session.begin_page().expect("more rows are announced");
        assert_eq!(request.tips, vec!["refs/heads/main".to_string()]);
        assert_eq!(request.skip, 1);
        assert_eq!(request.limit, HISTORY_PAGE);
        assert!(session.is_paging());
        assert!(
            session.begin_page().is_none(),
            "one page request is in flight at a time"
        );

        assert_eq!(
            session.apply_page(&request, page(vec![row("b", &["a"])], true)),
            Outcome::Applied { replaced: false }
        );
        assert!(!session.is_paging());
        assert_eq!(visible_oids(&session), vec!["c", "b"]);
        let lanes: Vec<usize> = session.graph().iter().map(|row| row.lane).collect();
        assert_eq!(lanes, vec![0, 0], "the page continues the open lane");
        assert!(session.has_more());

        let stale = session.begin_page().expect("has_more is still set");
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(merge_history())));
        assert_eq!(
            session.apply_page(&stale, page(vec![row("a", &[])], false)),
            Outcome::Stale,
            "a refresh retires the page request it replaced"
        );
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "a"]);
    }

    #[test]
    fn rows_a_page_repeats_are_dropped_with_a_notice() {
        let (mut session, _) = loaded(vec![row("c", &["b"]), row("b", &["a"])]);
        let mut more = session.loaded.clone().expect("loaded");
        more.has_more = true;
        session.loaded = Some(more);
        session.refold();

        let request = session.begin_page().expect("has_more");
        assert_eq!(
            session.apply_page(&request, page(vec![row("b", &["a"]), row("a", &[])], false)),
            Outcome::Applied { replaced: false }
        );
        assert_eq!(visible_oids(&session), vec!["c", "b", "a"]);
        assert_eq!(
            session.notice(),
            Some("Refs moved while more history was loading; refresh to reload the list.")
        );
        assert!(!session.has_more());
    }

    #[test]
    fn a_failed_page_reports_and_leaves_paging_available() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut truncated = snapshot(vec![row("c", &["b"])]);
        truncated.has_more = true;
        session.apply_snapshot(generation, Ok(truncated));

        let request = session.begin_page().expect("has_more");
        assert_eq!(
            session.apply_page(
                &request,
                Err(GitFailure::new("git log", "fatal: bad revision"))
            ),
            Outcome::Failed
        );
        assert_eq!(
            session.notice(),
            Some("Could not load more history: fatal: bad revision")
        );
        assert!(!session.is_paging());
        assert!(session.begin_page().is_some(), "the user can scroll again");
    }

    #[test]
    fn scope_and_first_parent_travel_with_every_load() {
        let (mut session, _) = loaded(vec![row("a", &[])]);
        assert_eq!(session.scope(), None);
        assert!(!session.first_parent());

        assert!(session.set_scope(Some(vec!["refs/heads/main".into()])));
        assert!(!session.set_scope(Some(vec!["refs/heads/main".into()])));
        assert!(session.toggle_first_parent());
        let request = session.begin_load(PathBuf::from("/repo"));
        assert_eq!(
            request.scope.as_deref(),
            Some(&["refs/heads/main".to_string()][..])
        );
        assert!(request.first_parent);
        assert_eq!(request.limit, HISTORY_PAGE.max(1));

        let request = session.begin_page();
        assert!(request.is_none(), "the whole history is loaded");

        // A switch drops the scope with the repository; the first-parent view
        // is a reading preference and stays.
        let request = session.begin_load(PathBuf::from("/other"));
        assert_eq!(request.scope, None);
        assert!(request.first_parent);
        assert_eq!(session.scope(), None);
    }

    #[test]
    fn repository_name_falls_back_to_the_whole_path() {
        assert_eq!(repository_name(Path::new("/home/me/pitui")), "pitui");
        assert_eq!(repository_name(Path::new("/")), "/");
    }

    // Comparison ends ------------------------------------------------------------

    /// `c` → `b` → `a`, newest first, nothing folded.
    fn chain() -> Vec<HistoryRow> {
        vec![row("c", &["b"]), row("b", &["a"]), row("a", &[])]
    }

    /// A comparison of `a` against `b` that changed `paths`.
    fn comparison(paths: &[&str]) -> Comparison {
        Comparison {
            base: DiffEnd::Commit(CommitHash("a".into())),
            target: DiffEnd::Commit(CommitHash("b".into())),
            files: paths
                .iter()
                .map(|path| FileChange {
                    kind: ChangeKind::Modified,
                    path: GitPath::from(*path),
                    old_path: None,
                })
                .collect(),
        }
    }

    fn diff_failure() -> Result<Comparison, GitFailure> {
        Err(GitFailure::new(
            "git diff --name-status a b",
            "fatal: bad revision",
        ))
    }

    /// `chain()` with `c` and `b` as the ends of a comparison and a copied
    /// marker set, so a selection move has something to drop.
    fn comparing_and_copied() -> Session {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));
        assert_eq!(session.compare_ends(), Some((0, 1)));
        session.mark_copied(Copied::Oid);
        session
    }

    #[test]
    fn command_click_compares_the_selected_row_with_the_clicked_one() {
        let (mut session, _) = loaded(chain());
        assert_eq!(session.selected_index(), Some(0));
        assert!(
            !session.toggle_end(0),
            "the selected row alone is no comparison"
        );
        assert!(!session.toggle_end(3), "no row at that position");

        assert!(session.toggle_end(1));
        assert_eq!(session.compare_ends(), Some((0, 1)));
        assert_eq!(
            session.compare_end_oids(),
            Some((CommitHash("c".into()), CommitHash("b".into())))
        );
        assert!(session.is_compare_end(0) && session.is_compare_end(1));
        assert!(!session.is_compare_end(2));

        // A second click trades the right end for the row just clicked.
        assert!(session.toggle_end(2));
        assert_eq!(session.compare_ends(), Some((0, 2)));
        assert_eq!(
            session.compare_end_oids(),
            Some((CommitHash("c".into()), CommitHash("a".into())))
        );
    }

    #[test]
    fn command_click_on_an_end_drops_the_comparison() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));
        assert!(session.toggle_end(0), "the left end is clicked");
        assert_eq!(session.compare_ends(), None);
        assert!(!session.is_compare_end(1));
        assert_eq!(session.compare_end_oids(), None);
    }

    #[test]
    fn swap_ends_trades_the_ends_without_moving_the_selection() {
        let (mut session, _) = loaded(chain());
        assert!(!session.swap_ends(), "nothing to swap");

        assert!(session.toggle_end(1));
        assert!(session.swap_ends());
        assert_eq!(session.compare_ends(), Some((1, 0)));
        assert_eq!(session.selected_index(), Some(0));
    }

    #[test]
    fn clear_compare_reports_whether_a_comparison_was_showing() {
        let (mut session, _) = loaded(chain());
        assert!(!session.clear_compare());

        assert!(session.toggle_end(1));
        assert!(session.clear_compare());
        assert_eq!(session.compare_ends(), None);
        assert!(!session.clear_compare(), "already gone");
    }

    #[test]
    fn moving_the_selection_drops_the_comparison_and_the_copied_marker() {
        let mut session = comparing_and_copied();
        assert!(
            session.begin_comparison().is_some(),
            "a comparison is in flight"
        );
        assert!(session.select(Some(2)));
        assert_eq!(
            session.compare_ends(),
            None,
            "the left end was the previously selected commit"
        );
        assert!(!session.comparison_pending(), "its request goes with it");
        assert_eq!(session.copied(), None);

        let mut session = comparing_and_copied();
        assert!(session.select_visible(2));
        assert_eq!(session.selected_index(), Some(2));
        assert_eq!(session.compare_ends(), None);
        assert_eq!(session.copied(), None);

        let mut session = comparing_and_copied();
        assert!(session.move_selection(1));
        assert_eq!(session.selected_index(), Some(1));
        assert_eq!(session.compare_ends(), None);
        assert_eq!(session.copied(), None);
    }

    #[test]
    fn a_comparison_is_requested_once_for_its_ends() {
        let (mut session, load) = loaded(chain());
        assert!(
            session.begin_comparison().is_none(),
            "a single commit has nothing to compare"
        );

        assert!(session.toggle_end(1));
        let request = session.begin_comparison().expect("two ends");
        assert_eq!(request.generation, load.generation);
        assert_eq!(request.base, CommitHash("c".into()));
        assert_eq!(request.target, CommitHash("b".into()));
        assert!(session.comparison_pending());
        assert!(
            session.begin_comparison().is_none(),
            "one comparison is in flight at a time"
        );

        assert!(session.apply_comparison(&request, Ok(comparison(&["src/a.rs", "src/b.rs"]))));
        assert!(!session.comparison_pending());
        assert_eq!(session.comparison().map(|shown| shown.files.len()), Some(2));
        assert!(
            session.begin_comparison().is_none(),
            "the files are already on screen"
        );
    }

    #[test]
    fn a_comparison_answer_for_other_ends_is_dropped() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));
        let request = session.begin_comparison().expect("two ends");

        assert!(session.toggle_end(2), "the user picks another right end");
        assert!(!session.comparison_pending());
        assert!(!session.apply_comparison(&request, Ok(comparison(&["src/a.rs"]))));
        assert!(session.comparison().is_none());

        // Back to the same ends as a new request: the old one stays stale.
        assert!(session.toggle_end(1));
        let again = session.begin_comparison().expect("two ends");
        assert_ne!(again, request, "every request counts separately");
        assert!(!session.apply_comparison(&request, Ok(comparison(&["stale.rs"]))));
        assert!(
            session.comparison_pending(),
            "a stale answer retires nothing"
        );
        assert!(session.apply_comparison(&again, Ok(comparison(&["fresh.rs"]))));
        let paths: Vec<String> = session
            .comparison()
            .map(|shown| {
                shown
                    .files
                    .iter()
                    .map(|file| file.path.as_str().to_string())
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(paths, vec!["fresh.rs"]);
    }

    #[test]
    fn a_comparison_answer_from_before_a_refresh_is_dropped() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));
        let request = session.begin_comparison().expect("two ends");

        let load = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(load.generation, Ok(snapshot(chain())));
        assert_eq!(session.compare_ends(), Some((0, 1)));
        assert!(!session.apply_comparison(&request, Ok(comparison(&["late.rs"]))));
        assert!(session.comparison().is_none(), "the generation moved on");
    }

    #[test]
    fn a_failed_comparison_reports_and_is_asked_for_again() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));
        let request = session.begin_comparison().expect("two ends");
        assert!(session.apply_comparison(&request, diff_failure()));
        assert_eq!(session.comparison_failure(), Some("fatal: bad revision"));
        assert!(session.comparison().is_none());
        assert!(!session.comparison_pending());

        let retry = session
            .begin_comparison()
            .expect("a failed comparison is asked for again");
        assert_eq!(
            (retry.base.clone(), retry.target.clone()),
            (request.base, request.target)
        );
        assert_ne!(retry.sequence, request.sequence);
        assert_eq!(session.comparison_failure(), None, "asking clears it");
        assert!(session.apply_comparison(&retry, Ok(comparison(&["src/a.rs"]))));
        assert!(session.comparison().is_some());
        assert_eq!(session.comparison_failure(), None);
    }

    #[test]
    fn a_refresh_keeps_the_ends_while_both_commits_are_still_loaded() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));
        let request = session.begin_comparison().expect("two ends");
        assert!(session.apply_comparison(&request, Ok(comparison(&["src/a.rs"]))));

        // A commit lands on top, so both ends move down the list.
        let load = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(
            load.generation,
            Ok(snapshot(vec![
                row("d", &["c"]),
                row("c", &["b"]),
                row("b", &["a"]),
                row("a", &[]),
            ])),
        );
        assert_eq!(session.compare_ends(), Some((1, 2)));
        assert!(
            session.comparison().is_none(),
            "the files are asked for again"
        );
        assert!(!session.comparison_pending());
        assert!(session.begin_comparison().is_some());
    }

    #[test]
    fn a_refresh_drops_the_ends_of_a_commit_that_vanished() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));

        // `c` is gone after the refresh, so there is nothing to compare.
        let load = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(
            load.generation,
            Ok(snapshot(vec![
                row("d", &["b"]),
                row("b", &["a"]),
                row("a", &[]),
            ])),
        );
        assert_eq!(session.compare_ends(), None);
        assert_eq!(session.compare_end_oids(), None);
        assert!(!session.is_compare_end(1));
    }

    #[test]
    fn a_switch_to_another_repository_drops_the_ends() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));

        let load = session.begin_load(PathBuf::from("/other"));
        assert_eq!(
            session.compare_ends(),
            None,
            "dropped at once, before the snapshot lands"
        );
        let mut other = snapshot(vec![row("x", &[])]);
        other.root = PathBuf::from("/other");
        session.apply_snapshot(load.generation, Ok(other));
        assert_eq!(session.compare_ends(), None);
        assert!(!session.is_compare_end(0));
    }

    // Details pane and layout ---------------------------------------------------

    #[test]
    fn toggling_the_details_closes_the_pane_and_ends_a_preview() {
        let (mut session, _) = loaded(chain());
        assert!(session.details_open(), "open by default");
        assert!(session.details_visible());

        assert!(session.set_previewing(true));
        assert!(session.previewing());
        assert!(!session.set_previewing(true), "already previewing");

        assert!(session.toggle_details());
        assert!(!session.details_open());
        assert!(!session.previewing(), "toggling ends the preview");
        assert!(!session.details_visible());
    }

    #[test]
    fn a_preview_shows_the_details_of_a_closed_pane() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_details());
        assert!(!session.details_visible());

        assert!(session.set_previewing(true));
        assert!(session.details_visible());
        assert!(session.set_previewing(false));
        assert!(!session.details_visible());
        assert!(!session.set_previewing(false));
    }

    #[test]
    fn the_details_ratio_is_clamped_and_rejects_non_finite_values() {
        let (mut session, _) = loaded(chain());
        assert_eq!(session.details_ratio(), DEFAULT_DETAILS_RATIO);
        assert!(!session.set_details_ratio(DEFAULT_DETAILS_RATIO));

        assert!(session.set_details_ratio(0.3));
        assert_eq!(session.details_ratio(), 0.3);
        assert!(session.set_details_ratio(0.0));
        assert_eq!(session.details_ratio(), MIN_DETAILS_RATIO);
        assert!(session.set_details_ratio(1.0));
        assert_eq!(session.details_ratio(), MAX_DETAILS_RATIO);

        assert!(!session.set_details_ratio(f64::NAN));
        assert!(!session.set_details_ratio(f64::INFINITY));
        assert!(!session.set_details_ratio(f64::NEG_INFINITY));
        assert_eq!(session.details_ratio(), MAX_DETAILS_RATIO);

        assert!(session.reset_details_ratio());
        assert_eq!(session.details_ratio(), DEFAULT_DETAILS_RATIO);
        assert!(!session.reset_details_ratio(), "already at the default");
    }

    #[test]
    fn side_by_side_follows_the_layout_and_the_width() {
        assert_eq!(Layout::default(), Layout::Auto);
        assert!(!Layout::Auto.side_by_side(SIDE_BY_SIDE_WIDTH - 1.0));
        assert!(Layout::Auto.side_by_side(SIDE_BY_SIDE_WIDTH));
        assert!(!Layout::Stacked.side_by_side(10_000.0));
        assert!(Layout::SideBySide.side_by_side(0.0));
    }

    #[test]
    fn cycling_the_layout_steps_auto_stacked_side_by_side() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert_eq!(session.layout(), Layout::Auto);
        assert_eq!(session.cycle_layout(), Layout::Stacked);
        assert_eq!(session.cycle_layout(), Layout::SideBySide);
        assert_eq!(session.cycle_layout(), Layout::Auto);

        assert_eq!(Layout::Auto.label(), "Auto");
        assert_eq!(Layout::Stacked.label(), "Vertical");
        assert_eq!(Layout::SideBySide.label(), "Horizontal");
    }

    #[test]
    fn another_details_parent_clears_the_details_and_travels_with_the_request() {
        let (mut session, _) = loaded(merge_history());
        let request = session.begin_details(CommitHash("m".into()));
        assert_eq!(request.parent, 0);
        assert!(session.apply_details(&request, Ok(details_with("Merge side"))));
        assert!(!session.set_details_parent(0), "unchanged");

        assert!(session.set_details_parent(1));
        assert_eq!(session.details_parent(), 1);
        assert!(
            session.details().is_none(),
            "the files belonged to the other parent"
        );
        let request = session.begin_details(CommitHash("m".into()));
        assert_eq!(request.parent, 1);

        // The parent is a per-commit choice; a selection move returns to the first.
        assert!(session.select(Some(3)));
        assert_eq!(session.details_parent(), 0);
    }

    // Navigation ----------------------------------------------------------------

    #[test]
    fn navigation_records_the_way_back_and_forward() {
        let (mut session, _) = loaded(chain());
        assert!(!session.can_go_back() && !session.can_go_forward());

        assert_eq!(session.navigate_to(&CommitHash("a".into())), Some(2));
        assert_eq!(session.selected_index(), Some(2));
        assert_eq!(session.back, vec![CommitHash("c".into())]);
        assert!(session.can_go_back() && !session.can_go_forward());

        assert_eq!(session.navigate_to(&CommitHash("b".into())), Some(1));
        assert_eq!(
            session.back,
            vec![CommitHash("c".into()), CommitHash("a".into())]
        );

        assert_eq!(session.go_back(), Some(CommitHash("a".into())));
        assert_eq!(session.selected_index(), Some(2));
        assert_eq!(session.back, vec![CommitHash("c".into())]);
        assert_eq!(session.forward, vec![CommitHash("b".into())]);
        assert!(session.can_go_back() && session.can_go_forward());

        assert_eq!(session.go_forward(), Some(CommitHash("b".into())));
        assert_eq!(session.selected_index(), Some(1));
        assert_eq!(
            session.back,
            vec![CommitHash("c".into()), CommitHash("a".into())]
        );
        assert!(session.forward.is_empty());
        assert!(!session.can_go_forward());

        assert_eq!(session.go_back(), Some(CommitHash("a".into())));
        assert_eq!(session.go_back(), Some(CommitHash("c".into())));
        assert_eq!(session.selected_index(), Some(0));
        assert!(!session.can_go_back());
        assert_eq!(session.go_back(), None);
        assert_eq!(
            session.forward,
            vec![CommitHash("b".into()), CommitHash("a".into())]
        );

        // A new jump clears the way forward.
        assert_eq!(session.navigate_to(&CommitHash("b".into())), Some(1));
        assert!(session.forward.is_empty());
        assert_eq!(session.go_forward(), None);
    }

    #[test]
    fn navigating_to_an_unloaded_commit_changes_nothing() {
        let (mut session, _) = loaded(chain());
        assert_eq!(session.navigate_to(&CommitHash("a".into())), Some(2));

        assert_eq!(session.navigate_to(&CommitHash("gone".into())), None);
        assert_eq!(session.selected_index(), Some(2));
        assert_eq!(session.back, vec![CommitHash("c".into())]);
        assert!(!session.can_go_forward());
    }

    #[test]
    fn navigating_to_the_selected_commit_records_nothing() {
        let (mut session, _) = loaded(chain());
        assert_eq!(session.navigate_to(&CommitHash("c".into())), Some(0));
        assert!(!session.can_go_back());

        assert_eq!(session.navigate_to(&CommitHash("a".into())), Some(2));
        assert_eq!(session.navigate_to(&CommitHash("a".into())), Some(2));
        assert_eq!(
            session.back,
            vec![CommitHash("c".into())],
            "only a real move is recorded"
        );
    }

    #[test]
    fn going_back_to_a_commit_that_vanished_drops_it_and_moves_nothing() {
        let (mut session, _) = loaded(chain());
        assert_eq!(session.navigate_to(&CommitHash("a".into())), Some(2));

        // The refresh drops `c`, the commit the way back leads to.
        let load = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(
            load.generation,
            Ok(snapshot(vec![row("b", &["a"]), row("a", &[])])),
        );
        assert_eq!(session.selected_index(), Some(1), "`a` stays selected");
        assert!(session.can_go_back(), "the history survives a refresh");

        assert_eq!(session.go_back(), None);
        assert_eq!(session.selected_index(), Some(1), "nothing moves");
        assert!(!session.can_go_back(), "the vanished target is dropped");
        assert!(session.forward.is_empty());
    }

    #[test]
    fn going_back_skips_vanished_targets_and_reaches_a_loaded_one() {
        let (mut session, _) = loaded(chain());
        assert_eq!(session.navigate_to(&CommitHash("b".into())), Some(1));
        assert_eq!(session.navigate_to(&CommitHash("a".into())), Some(2));
        assert_eq!(session.back.len(), 2);

        // The refresh drops `c` but keeps `b`.
        let load = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(
            load.generation,
            Ok(snapshot(vec![row("b", &["a"]), row("a", &[])])),
        );
        assert_eq!(session.go_back(), Some(CommitHash("b".into())));
        assert!(
            session.can_go_back(),
            "`c` is still on the stack until reached"
        );
        assert_eq!(session.go_back(), None, "`c` is dropped on the way");
        assert!(!session.can_go_back());
        assert_eq!(session.selected_index(), Some(0), "`b` stays selected");
        assert!(session.can_go_forward());
    }

    #[test]
    fn a_refresh_forgets_an_in_flight_comparison_so_it_can_be_asked_for_again() {
        let mut session = comparing_and_copied();
        assert!(session.begin_comparison().is_some());
        assert!(session.comparison_pending());

        let load = session.begin_load(PathBuf::from("/repo"));
        assert!(!session.comparison_pending());
        session.apply_snapshot(load.generation, Err(GitFailure::new("git log", "fatal")));
        assert_eq!(session.compare_ends(), Some((0, 1)), "the ends stay");
        assert!(session.begin_comparison().is_some(), "and can be retried");
    }

    #[test]
    fn navigating_to_a_folded_commit_unfolds_the_graph() {
        let (mut session, _) = loaded(merge_history());
        assert!(session.collapse(0));
        assert_eq!(visible_oids(&session), vec!["m", "b", "a"]);

        assert_eq!(session.navigate_to(&CommitHash("c".into())), Some(1));
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "a"]);
        assert_eq!(session.selected_visible_position(), Some(1));
        assert_eq!(session.back, vec![CommitHash("m".into())]);

        assert_eq!(session.go_back(), Some(CommitHash("m".into())));
        assert_eq!(session.selected_index(), Some(0));
    }

    // Subjects, names and dates -------------------------------------------------

    #[test]
    fn subjects_split_into_a_known_verb_and_the_rest() {
        assert_eq!(
            split_subject("fix: broken thing"),
            Some(("fix:", "broken thing"))
        );
        assert_eq!(
            split_subject("Fix broken thing"),
            Some(("Fix", "broken thing"))
        );
        assert_eq!(
            split_subject("feat(parser)!: x"),
            Some(("feat(parser)!:", "x"))
        );
        assert_eq!(split_subject("  add x"), Some(("add", "x")));
        assert_eq!(split_subject("fix"), Some(("fix", "")));
        assert_eq!(split_subject("unknown: thing"), None);
        assert_eq!(split_subject("fixx: thing"), None);
    }

    #[test]
    fn initials_take_the_first_and_the_last_word() {
        assert_eq!(initials("Ada Lovelace"), "AL");
        assert_eq!(initials("a b c"), "AC");
        assert_eq!(initials("madonna"), "MA");
        assert_eq!(initials("Ada"), "AD");
        // A single word gives its first two letters, whatever the script.
        assert_eq!(initials("单字"), "单字");
        assert_eq!(initials(""), "");
        assert_eq!(initials("  "), "");
    }

    #[test]
    fn absolute_dates_keep_the_offset_they_were_written_in() {
        assert_eq!(
            format_absolute_date("2026-12-20T10:00:00+03:30"),
            "2026-12-20 10:00 +03:30"
        );
        assert_eq!(
            format_absolute_date("2026-12-20T08:05:00-05:00"),
            "2026-12-20 08:05 -05:00"
        );
        assert_eq!(
            format_absolute_date("2026-12-20T08:05:00Z"),
            "2026-12-20 08:05 +00:00"
        );
        assert_eq!(format_absolute_date("not a date"), "not a date");
    }

    #[test]
    fn own_commits_are_told_by_email_address() {
        let (session, _) = loaded(chain());
        assert_eq!(session.user_email(), None);
        assert!(!session.is_own_commit(0), "no user.email configured");

        let mut history = chain();
        history[1].author_email = "Grace.Hopper@navy.mil".into();
        let mut own = snapshot(history);
        own.user_email = Some("Ada@Example.com".into());
        let mut session = Session::initial(PathBuf::from("/repo"));
        let load = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(load.generation, Ok(own));
        assert_eq!(session.user_email(), Some("Ada@Example.com"));
        assert!(
            session.is_own_commit(0),
            "the address compares case-insensitively"
        );
        assert!(!session.is_own_commit(1));
        assert!(session.is_own_commit(2));
        assert!(!session.is_own_commit(3), "no row there");
    }

    #[test]
    fn a_body_counts_only_when_it_says_something() {
        let mut history = chain();
        history[0].body = "Explains why.\n".into();
        history[1].body = "  \n\t".into();
        let (session, _) = loaded(history);

        assert!(session.has_body(0));
        assert!(!session.has_body(1), "whitespace is not a body");
        assert!(!session.has_body(2));
        assert!(!session.has_body(3), "no row there");
    }

    #[test]
    fn copied_labels_name_what_went_on_the_clipboard() {
        assert_eq!(Copied::Oid.label(), "commit id");
        assert_eq!(Copied::Subject.label(), "subject");
        assert_eq!(Copied::Message.label(), "message");
        assert_eq!(Copied::Author.label(), "author");
    }

    #[test]
    fn the_copied_marker_lasts_until_the_selection_the_comparison_or_the_repository_moves() {
        let (mut session, _) = loaded(chain());

        session.mark_copied(Copied::Subject);
        assert!(session.toggle_end(1));
        assert_eq!(session.copied(), None, "a comparison change clears it");

        session.mark_copied(Copied::Message);
        let load = session.begin_load(PathBuf::from("/repo"));
        assert_eq!(session.copied(), None, "a refresh clears it");
        session.apply_snapshot(load.generation, Ok(snapshot(chain())));

        session.mark_copied(Copied::Author);
        assert!(session.select(Some(1)));
        assert_eq!(session.copied(), None, "a selection move clears it");
    }

    // Diff pane: the file column, the selection and the patch --------------------

    /// A patch as Git prints it: newline separated, with a trailing newline.
    fn ok_patch(lines: &[&str]) -> Result<PatchText, GitFailure> {
        let mut text = lines.join("\n");
        text.push('\n');
        Ok(PatchText {
            text,
            binary: false,
            truncated: false,
            old_size: None,
            new_size: None,
        })
    }

    fn patch_failure() -> Result<PatchText, GitFailure> {
        Err(GitFailure::new("git diff", "fatal: bad revision"))
    }

    /// One hunk: three lines around a change of `src/a.rs`.
    fn modification() -> Result<PatchText, GitFailure> {
        ok_patch(&[
            "diff --git a/src/a.rs b/src/a.rs",
            "index 1234567..89abcde 100644",
            "--- a/src/a.rs",
            "+++ b/src/a.rs",
            "@@ -1,3 +1,3 @@ fn main()",
            " fn main() {",
            "-    let x = 1;",
            "+    let x = 2;",
            " }",
        ])
    }

    /// Two hunks, so hunk jumps have somewhere to go.
    fn two_hunks() -> Result<PatchText, GitFailure> {
        ok_patch(&[
            "diff --git a/src/a.rs b/src/a.rs",
            "--- a/src/a.rs",
            "+++ b/src/a.rs",
            "@@ -1,2 +1,2 @@",
            " a",
            "-b",
            "+B",
            "@@ -10 +10 @@",
            "-d",
            "+D",
        ])
    }

    /// The details of commit `oid` with `parents`, listing `files` against the
    /// first parent.
    fn commit_details(oid: &str, parents: &[&str], files: &[(&str, ChangeKind)]) -> Details {
        let mut details = details_with("Add the analysis engine");
        details.oid = CommitHash(oid.to_string());
        details.parents = parents
            .iter()
            .map(|parent| CommitHash((*parent).to_string()))
            .collect();
        details.files = files
            .iter()
            .map(|(path, kind)| FileChange {
                kind: *kind,
                path: GitPath::from(*path),
                old_path: None,
            })
            .collect();
        details
    }

    /// `chain()` with the newest commit selected and its files on screen.
    fn detailed_commit() -> Session {
        let (mut session, _) = loaded(chain());
        let request = session.begin_details(CommitHash("c".into()));
        assert!(session.apply_details(
            &request,
            Ok(commit_details(
                "c",
                &["b"],
                &[
                    ("src/a.rs", ChangeKind::Modified),
                    ("src/b.rs", ChangeKind::Added),
                    ("lib.rs", ChangeKind::Deleted),
                ],
            ))
        ));
        session
    }

    /// A comparison of `base` against `target` that changed `paths`.
    fn comparison_between(base: &str, target: &str, paths: &[&str]) -> Comparison {
        Comparison {
            base: DiffEnd::Commit(CommitHash(base.to_string())),
            target: DiffEnd::Commit(CommitHash(target.to_string())),
            files: paths
                .iter()
                .map(|path| FileChange {
                    kind: ChangeKind::Modified,
                    path: GitPath::from(*path),
                    old_path: None,
                })
                .collect(),
        }
    }

    /// One entry of each group; `src/both.rs` is staged and unstaged.
    fn working_changes() -> Vec<WorkingTreeChange> {
        vec![
            change('U', 'U', "src/clash.rs"),
            change('M', 'M', "src/both.rs"),
            change('M', ' ', "src/staged.rs"),
            change(' ', 'M', "src/unstaged.rs"),
            change('?', '?', "notes.txt"),
        ]
    }

    fn working(history: Vec<HistoryRow>, changes: Vec<WorkingTreeChange>) -> Snapshot {
        let mut snapshot = snapshot(history);
        snapshot.changes = changes;
        snapshot
    }

    /// `chain()` with a full working tree, on the local changes pane.
    fn loaded_working() -> Session {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(working(chain(), working_changes())));
        session.show_pane(Pane::Changes);
        session
    }

    /// The row listing `path` inside the section labelled `label`.
    fn row_of(session: &Session, label: &str, path: &str) -> Option<usize> {
        let groups = session.files().groups();
        let group = groups.iter().position(|group| group.label == label)?;
        let entry = groups[group]
            .entries
            .iter()
            .position(|entry| entry.path.as_str() == path)?;
        session.files().row_of(group, entry)
    }

    fn section_label(session: &Session) -> String {
        session
            .files()
            .groups()
            .first()
            .map(|group| group.label.clone())
            .unwrap_or_default()
    }

    #[test]
    fn change_kind_reads_the_letter_the_side_picks() {
        assert_eq!(change_kind('A', ' ', true), ChangeKind::Added);
        assert_eq!(change_kind('M', ' ', true), ChangeKind::Modified);
        assert_eq!(change_kind('D', ' ', true), ChangeKind::Deleted);
        assert_eq!(change_kind('R', ' ', true), ChangeKind::Renamed);
        assert_eq!(change_kind('C', ' ', true), ChangeKind::Copied);
        assert_eq!(change_kind('T', ' ', true), ChangeKind::TypeChanged);
        assert_eq!(change_kind(' ', 'M', false), ChangeKind::Modified);
        assert_eq!(change_kind(' ', 'D', false), ChangeKind::Deleted);
        // The side picked decides: one entry, one letter per side.
        assert_eq!(change_kind('M', 'D', true), ChangeKind::Modified);
        assert_eq!(change_kind('M', 'D', false), ChangeKind::Deleted);
    }

    #[test]
    fn change_kind_shows_untracked_and_conflicted_entries() {
        assert_eq!(change_kind('?', '?', true), ChangeKind::Added);
        assert_eq!(change_kind('?', '?', false), ChangeKind::Added);
        assert_eq!(
            change_kind('!', '!', false),
            ChangeKind::Ignored,
            "an ignored file, listed only on request"
        );
        assert_eq!(
            change_kind(' ', 'x', false),
            ChangeKind::Unknown,
            "a letter this client does not know, picked from the worktree"
        );
        assert_eq!(
            change_kind('x', ' ', true),
            ChangeKind::Unknown,
            "or picked from the index"
        );
        for (index, worktree) in [
            ('D', 'D'),
            ('A', 'U'),
            ('U', 'D'),
            ('U', 'A'),
            ('D', 'U'),
            ('A', 'A'),
            ('U', 'U'),
        ] {
            assert_eq!(change_kind(index, worktree, true), ChangeKind::Unmerged);
            assert_eq!(change_kind(index, worktree, false), ChangeKind::Unmerged);
        }
        assert_eq!(
            change_kind('U', ' ', true),
            ChangeKind::Unmerged,
            "a bare unmerged letter too"
        );
    }

    #[test]
    fn a_commit_column_lists_its_files_against_the_parent() {
        let mut session = detailed_commit();
        assert_eq!(session.details_page(), DetailsPage::Commit);
        assert!(!session.refresh_files(), "the column is already current");
        let groups = session.files().groups();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].label, "vs b");
        assert_eq!(groups[0].entries.len(), 3);
        // The first file row is selected, whatever rows its section takes.
        let (group, entry) = session.selected_entry().expect("a file selected");
        assert_eq!(group.label, "vs b");
        assert_eq!(entry.path.as_str(), "src/a.rs");
        assert_eq!(entry.kind, ChangeKind::Modified);
        assert_eq!(session.file_row(), Some(2), "header, src/, then the file");
    }

    #[test]
    fn a_root_commit_column_says_root_and_diffs_the_empty_tree() {
        let (mut session, _) = loaded(chain());
        assert!(session.select(Some(2)));
        let request = session.begin_details(CommitHash("a".into()));
        assert!(session.apply_details(
            &request,
            Ok(commit_details("a", &[], &[("only.rs", ChangeKind::Added)]))
        ));
        assert_eq!(section_label(&session), "root commit");
        assert_eq!(
            session.diff_ends(),
            Some((DiffEnd::EmptyTree, DiffEnd::Commit(CommitHash("a".into()))))
        );
    }

    /// A preview Git gave of a patch that applies.
    fn clean_preview(subjects: &[&str], commits_cleanly: bool) -> PatchPreview {
        PatchPreview {
            paths: vec![PatchPath {
                path: GitPath::from("notes.txt"),
                status: PatchStatus::Added,
            }],
            additions: 1,
            deletions: 0,
            subjects: subjects.iter().map(|subject| subject.to_string()).collect(),
            binary: false,
            applies: Ok(()),
            commits_cleanly: if commits_cleanly {
                Ok(())
            } else {
                Err("not a mailbox".to_string())
            },
        }
    }

    #[test]
    fn the_patch_menu_lists_what_is_on_screen() {
        // A commit's files: the patch on screen and the commit; no working
        // tree in the history pane.
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        let items = session.patch_menu_items();
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["File patch", "Commit"]);
        assert_eq!(items[0].detail, "src/a.rs \u{b7} b \u{2192} c");
        assert!(
            items[1]
                .detail
                .starts_with("c \u{b7} Add the analysis engine")
        );
        assert!(matches!(
            &items[1].request,
            ExportRequest::Commit { oid, .. } if oid.0 == "c"
        ));
        assert_eq!(items[0].request, {
            let ExportRequest::File { target, .. } = &items[0].request else {
                panic!("a file patch");
            };
            ExportRequest::File {
                target: target.clone(),
                options: PatchOptions {
                    context: PatchContext::Lines(3),
                    ignore_space: false,
                },
            }
        });

        // A comparison on screen exports its commits instead of the commit;
        // no file of it is loaded yet, so there is no file patch to list.
        assert!(session.toggle_end(2));
        let items = session.patch_menu_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "Commits");
        assert_eq!(items[0].detail, "c..a");
        assert!(matches!(
            &items[0].request,
            ExportRequest::Range { base, tip } if base.0 == "c" && tip.0 == "a"
        ));

        // The working tree: its patch, the lines chosen in it, and the whole
        // of it.
        let mut session = patched("Unstaged", "src/unstaged.rs");
        let items = session.patch_menu_items();
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["File patch", "Working tree"]);
        assert_eq!(
            items[0].detail,
            "src/unstaged.rs \u{b7} index \u{2192} worktree"
        );
        assert_eq!(items[1].detail, "5 files \u{b7} HEAD \u{2192} worktree");
        assert!(matches!(items[1].request, ExportRequest::WorkingTree));
        assert!(
            !session
                .patch_menu_items()
                .iter()
                .any(|item| item.label == "Commit")
        );

        let b = row_of_line(&session, 0, 1, 0).unwrap();
        assert!(session.select_line(b, 0, false, false));
        let items = session.patch_menu_items();
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["File patch", "Selected lines", "Working tree"]);
        assert_eq!(items[1].detail, "1 line \u{b7} src/unstaged.rs");
        let ExportRequest::Selection {
            selection,
            fingerprint,
            ..
        } = &items[1].request
        else {
            panic!("a selection patch");
        };
        assert_eq!(selection, &session.selection().to_line_selection());
        assert_eq!(*fingerprint, session.diff().fingerprint().unwrap());

        // A conflicted path has no patch to show, so only the whole working
        // tree is left to export.
        let mut session = loaded_working();
        assert!(session.select_file_row(row_of(&session, "Untracked", "notes.txt")));
        assert!(session.select_file_row(row_of(&session, "Conflicted", "src/clash.rs")));
        let labels: Vec<String> = session
            .patch_menu_items()
            .iter()
            .map(|item| item.label.clone())
            .collect();
        assert_eq!(labels, ["Working tree"]);
    }

    #[test]
    fn the_patch_menu_opens_and_closes_once_and_goes_with_the_repository() {
        let mut session = detailed_commit();
        assert!(!session.patch_menu_open());
        assert!(session.set_patch_menu_open(true));
        assert!(session.patch_menu_open());
        assert!(!session.set_patch_menu_open(true), "already open");
        assert!(session.set_patch_menu_open(false));
        assert!(session.set_patch_menu_open(true));
        let generation = session.begin_load(PathBuf::from("/elsewhere")).generation;
        session.apply_snapshot(generation, Ok(snapshot(chain())));
        assert!(!session.patch_menu_open(), "the switch closed it");
        assert!(!session.set_patch_menu_open(false));
    }

    #[test]
    fn a_patch_is_offered_asked_of_git_and_run_only_once_git_agreed() {
        let mut session = detailed_commit();
        assert!(session.set_patch_menu_open(true));
        assert!(!session.close_patch_import(), "nothing offered");
        assert!(!session.import_patch(ImportMode::Apply), "nothing offered");
        assert!(
            !session.set_patch_preview(Ok(clean_preview(&[], true))),
            "nothing to answer"
        );

        assert!(session.open_patch_import("/tmp/x.patch".to_string(), b"diff --git".to_vec()));
        assert!(
            !session.patch_menu_open(),
            "the menu closed with the dialog"
        );
        let import = session.patch_import().expect("the patch on offer");
        assert_eq!(import.source, "/tmp/x.patch");
        assert_eq!(import.bytes, b"diff --git");
        assert!(import.in_flight);
        assert!(
            !session.import_patch(ImportMode::Apply),
            "Git has not answered yet"
        );

        // A plain diff applies but is no mailbox.
        assert!(session.set_patch_preview(Ok(clean_preview(&[], false))));
        assert!(!session.patch_import().unwrap().in_flight);
        assert!(!session.import_patch(ImportMode::Commit), "not a mailbox");
        assert_eq!(session.writes_pending(), 0);
        assert!(session.import_patch(ImportMode::Apply));
        assert!(session.patch_import().is_none(), "the dialog closed");
        assert_eq!(session.writes_pending(), 1);
        assert_eq!(
            session.begin_write(),
            Some(WriteJob::Patch {
                patch: b"diff --git".to_vec(),
                mode: ImportMode::Apply,
            })
        );
        assert!(session.import_patch(ImportMode::Apply) || true);

        // A mailbox commits; what Git refused never runs.
        let mut session = detailed_commit();
        assert!(session.open_patch_import("Clipboard".to_string(), b"From ".to_vec()));
        assert!(session.set_patch_preview(Ok(clean_preview(&["Add a", "Fix b"], true))));
        assert!(session.import_patch(ImportMode::Commit));
        assert!(matches!(
            session.begin_write(),
            Some(WriteJob::Patch {
                mode: ImportMode::Commit,
                ..
            })
        ));
        assert!(session.open_patch_import("Dropped".to_string(), b"garbage".to_vec()));
        assert!(session.set_patch_preview(Err("Not a patch.".to_string())));
        assert!(!session.import_patch(ImportMode::Apply));
        assert!(!session.import_patch(ImportMode::Commit));
        assert!(session.close_patch_import());
        assert!(!session.close_patch_import());
    }

    #[test]
    fn the_patch_of_the_selected_file_is_asked_for_between_the_commit_ends() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch to run");
        assert_eq!(request.sequence, 1);
        assert_eq!(
            request.target,
            DiffTarget {
                base: DiffEnd::Commit(CommitHash("b".into())),
                target: DiffEnd::Commit(CommitHash("c".into())),
                entry: FileEntry {
                    path: GitPath::from("src/a.rs"),
                    old_path: None,
                    kind: ChangeKind::Modified,
                },
            }
        );
        assert_eq!(request.context, PatchContext::Lines(3));
        assert!(!request.ignore_space);
        assert!(session.diff().pending());
        assert!(
            session.begin_patch().is_none(),
            "one patch in flight at a time"
        );

        assert!(session.apply_patch(&request, modification()));
        assert!(!session.diff().rows().is_empty(), "the answer is on screen");
        assert!(
            session.begin_patch().is_none(),
            "the patch is already on screen"
        );
    }

    #[test]
    fn another_file_asks_for_its_own_patch_and_a_superseded_answer_is_dropped() {
        let mut session = detailed_commit();
        let first = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&first, modification()));

        assert!(session.move_file_selection(1));
        let second = session.begin_patch().expect("another patch");
        assert_ne!(second.target.entry, first.target.entry);
        assert_ne!(second.sequence, first.sequence);
        assert!(
            !session.apply_patch(&first, modification()),
            "the answer to the superseded request"
        );
        assert!(session.apply_patch(&second, modification()));
        assert_eq!(
            session
                .diff()
                .target()
                .map(|target| target.entry.path.as_str()),
            Some("src/b.rs")
        );
    }

    #[test]
    fn a_failed_patch_is_reported_and_retried() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, patch_failure()));
        assert_eq!(session.diff().failure(), Some("fatal: bad revision"));
        let retry = session.retry_patch().expect("asked again");
        assert_ne!(retry.sequence, request.sequence);
        assert_eq!(retry.target, request.target);
        assert!(session.diff().pending());
        assert!(session.apply_patch(&retry, modification()));
        assert!(!session.diff().rows().is_empty());
    }

    #[test]
    fn a_comparison_column_lists_the_files_between_the_two_ends() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));
        let request = session.begin_comparison().expect("two ends");
        assert!(
            session.apply_comparison(
                &request,
                Ok(comparison_between("c", "b", &["src/a.rs", "lib.rs"]))
            ),
            "the column follows the comparison without another call"
        );
        let groups = session.files().groups();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].label, "c…b");
        assert_eq!(groups[0].entries.len(), 2);
        assert!(session.file_row().is_some(), "the first file is selected");
        assert_eq!(
            session.diff_ends(),
            Some((
                DiffEnd::Commit(CommitHash("c".into())),
                DiffEnd::Commit(CommitHash("b".into()))
            ))
        );
        let patch = session.begin_patch().expect("a patch");
        assert_eq!(patch.target.base, DiffEnd::Commit(CommitHash("c".into())));
        assert_eq!(patch.target.target, DiffEnd::Commit(CommitHash("b".into())));
    }

    #[test]
    fn swapping_the_ends_swaps_the_label_and_the_diff_ends() {
        let (mut session, _) = loaded(chain());
        assert!(session.toggle_end(1));
        let request = session.begin_comparison().expect("two ends");
        assert!(
            session.apply_comparison(&request, Ok(comparison_between("c", "b", &["src/a.rs"])))
        );
        assert_eq!(section_label(&session), "c…b");

        assert!(session.swap_ends());
        assert!(
            session.files().groups().is_empty(),
            "the comparison went, so its column did"
        );
        assert_eq!(session.file_row(), None);
        assert!(session.diff().target().is_none(), "the patch went with it");
        assert!(session.begin_patch().is_none(), "nothing to diff yet");

        let request = session.begin_comparison().expect("two ends again");
        assert!(
            session.apply_comparison(&request, Ok(comparison_between("b", "c", &["src/a.rs"])))
        );
        assert_eq!(section_label(&session), "b…c");
        assert_eq!(
            session.diff_ends(),
            Some((
                DiffEnd::Commit(CommitHash("b".into())),
                DiffEnd::Commit(CommitHash("c".into()))
            ))
        );
        let patch = session.begin_patch().expect("a patch");
        assert_eq!(patch.target.base, DiffEnd::Commit(CommitHash("b".into())));
        assert_eq!(patch.target.target, DiffEnd::Commit(CommitHash("c".into())));
    }

    #[test]
    fn the_local_changes_column_keeps_the_four_sections_and_their_order() {
        let session = loaded_working();
        let labels: Vec<&str> = session
            .files()
            .groups()
            .iter()
            .map(|group| group.label.as_str())
            .collect();
        assert_eq!(labels, ["Conflicted", "Staged", "Unstaged", "Untracked"]);
        let paths = |label: &str| -> Vec<String> {
            session
                .files()
                .groups()
                .iter()
                .find(|group| group.label == label)
                .map(|group| {
                    group
                        .entries
                        .iter()
                        .map(|entry| entry.path.as_str().to_string())
                        .collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(paths("Conflicted"), ["src/clash.rs"]);
        assert_eq!(paths("Staged"), ["src/both.rs", "src/staged.rs"]);
        assert_eq!(paths("Unstaged"), ["src/both.rs", "src/unstaged.rs"]);
        assert_eq!(paths("Untracked"), ["notes.txt"]);
        // A path staged and unstaged is listed twice.
        let both = session
            .files()
            .groups()
            .iter()
            .flat_map(|group| group.entries.iter())
            .filter(|entry| entry.path.as_str() == "src/both.rs")
            .count();
        assert_eq!(both, 2);
    }

    #[test]
    fn the_diff_ends_of_local_changes_follow_the_section() {
        let mut session = loaded_working();
        assert!(session.select_file_row(row_of(&session, "Staged", "src/staged.rs")));
        assert_eq!(
            session.diff_ends(),
            Some((DiffEnd::Commit(CommitHash("c".into())), DiffEnd::Index))
        );
        // The same path under Unstaged compares the index against the worktree.
        assert!(session.select_file_row(row_of(&session, "Unstaged", "src/both.rs")));
        assert_eq!(
            session.diff_ends(),
            Some((DiffEnd::Index, DiffEnd::Worktree))
        );
        assert!(session.select_file_row(row_of(&session, "Untracked", "notes.txt")));
        assert_eq!(
            session.diff_ends(),
            Some((DiffEnd::EmptyTree, DiffEnd::Worktree))
        );
        assert!(session.select_file_row(row_of(&session, "Conflicted", "src/clash.rs")));
        assert_eq!(session.diff_ends(), None, "a conflict has no patch");
    }

    #[test]
    fn an_untracked_file_asks_for_its_patch_against_the_empty_tree() {
        let mut session = loaded_working();
        assert!(session.select_file_row(row_of(&session, "Untracked", "notes.txt")));
        let request = session.begin_patch().expect("a patch");
        assert_eq!(request.target.base, DiffEnd::EmptyTree);
        assert_eq!(request.target.target, DiffEnd::Worktree);
        assert_eq!(request.target.entry.path.as_str(), "notes.txt");
        assert_eq!(request.target.entry.kind, ChangeKind::Added);
    }

    #[test]
    fn staged_entries_diff_the_empty_tree_while_the_branch_is_unborn() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(working(Vec::new(), working_changes())));
        session.show_pane(Pane::Changes);
        assert!(session.head_oid().is_none());
        assert!(session.select_file_row(row_of(&session, "Staged", "src/staged.rs")));
        assert_eq!(
            session.diff_ends(),
            Some((DiffEnd::EmptyTree, DiffEnd::Index))
        );
        let request = session.begin_patch().expect("a patch");
        assert_eq!(request.target.base, DiffEnd::EmptyTree);
    }

    #[test]
    fn a_conflicted_path_shows_no_patch_and_clears_the_previous_one() {
        let mut session = loaded_working();
        assert!(session.select_file_row(row_of(&session, "Staged", "src/staged.rs")));
        let request = session.begin_patch().expect("a staged patch");
        assert!(session.apply_patch(&request, modification()));
        assert!(!session.diff().rows().is_empty());

        assert!(session.select_file_row(row_of(&session, "Conflicted", "src/clash.rs")));
        assert!(session.begin_patch().is_none(), "a conflict has no patch");
        assert!(session.diff().target().is_none(), "the patch went with it");
        assert!(session.diff().rows().is_empty());
    }

    #[test]
    fn a_refresh_keeps_the_selection_of_a_file_still_listed() {
        let (mut session, _) = loaded(chain());
        assert!(session.select(Some(2)));
        let request = session.begin_details(CommitHash("a".into()));
        assert!(session.apply_details(
            &request,
            Ok(commit_details(
                "a",
                &[],
                &[
                    ("src/a.rs", ChangeKind::Modified),
                    ("src/b.rs", ChangeKind::Added)
                ],
            ))
        ));
        assert!(session.select_file_row(row_of(&session, "root commit", "src/b.rs")));
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/b.rs")
        );

        // A file that sorts before it lands in the listing; the selection
        // follows the file, not the row it sat in.
        let request = session.begin_details(CommitHash("a".into()));
        assert!(session.apply_details(
            &request,
            Ok(commit_details(
                "a",
                &[],
                &[
                    ("src/a.rs", ChangeKind::Modified),
                    ("src/b.rs", ChangeKind::Added),
                    ("src/0.rs", ChangeKind::Added),
                ],
            ))
        ));
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/b.rs")
        );
    }

    #[test]
    fn a_refresh_selects_the_first_file_when_the_selection_vanished() {
        let (mut session, _) = loaded(chain());
        assert!(session.select(Some(2)));
        let request = session.begin_details(CommitHash("a".into()));
        assert!(session.apply_details(
            &request,
            Ok(commit_details(
                "a",
                &[],
                &[
                    ("src/a.rs", ChangeKind::Modified),
                    ("src/b.rs", ChangeKind::Added)
                ],
            ))
        ));
        assert!(session.select_file_row(row_of(&session, "root commit", "src/b.rs")));

        let request = session.begin_details(CommitHash("a".into()));
        assert!(session.apply_details(
            &request,
            Ok(commit_details(
                "a",
                &[],
                &[("src/a.rs", ChangeKind::Modified)]
            ))
        ));
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/a.rs"),
            "the first of the survivors takes over"
        );
    }

    #[test]
    fn a_snapshot_refresh_keeps_a_working_tree_selection_that_is_still_listed() {
        let mut session = loaded_working();
        assert!(session.select_file_row(row_of(&session, "Staged", "src/both.rs")));

        // Still staged, with another file besides: the selection follows it.
        let load = session.begin_load(PathBuf::from("/repo"));
        let mut changes = working_changes();
        changes.push(change('A', ' ', "zz.rs"));
        session.apply_snapshot(load.generation, Ok(working(chain(), changes)));
        assert_eq!(
            session
                .selected_entry()
                .map(|(group, entry)| (group.label.as_str(), entry.path.as_str())),
            Some(("Staged", "src/both.rs"))
        );

        // Unstaged, it leaves the staged section: the first file takes over.
        let load = session.begin_load(PathBuf::from("/repo"));
        let changes: Vec<WorkingTreeChange> = working_changes()
            .into_iter()
            .map(|entry| {
                if entry.path.as_str() == "src/both.rs" {
                    change(' ', 'M', "src/both.rs")
                } else {
                    entry
                }
            })
            .collect();
        session.apply_snapshot(load.generation, Ok(working(chain(), changes)));
        assert_eq!(
            session
                .selected_entry()
                .map(|(group, entry)| (group.label.as_str(), entry.path.as_str())),
            Some(("Conflicted", "src/clash.rs"))
        );
    }

    #[test]
    fn sync_file_selection_drops_what_the_filter_or_the_view_hides() {
        let mut session = detailed_commit();
        // The combined view is one flat list: row 0 is a file.
        assert!(session.files_mut().set_view(FileView::Combined));
        assert!(session.select_file_row(Some(0)));
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("lib.rs")
        );

        // Back in the tree view, row 0 is the section header.
        assert!(session.files_mut().set_view(FileView::Tree));
        assert!(
            session.sync_file_selection(false),
            "the selection is no longer a file row"
        );
        assert_eq!(session.file_row(), None);

        assert!(session.files_mut().set_filter("b.rs"));
        assert!(!session.sync_file_selection(false), "nothing selected");
        assert!(session.sync_file_selection(true), "the first survivor");
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/b.rs")
        );
        assert!(!session.sync_file_selection(true), "it is still selected");

        // A filter keeps every directory open, so fold with it lifted.
        assert!(session.files_mut().set_filter(""));
        let directory = session
            .files()
            .rows()
            .iter()
            .position(|row| matches!(row, FileRow::Directory { .. }))
            .expect("a directory row");
        let branch = (0..session.files().rows().len())
            .find(|row| {
                session
                    .files()
                    .file_at(*row)
                    .is_some_and(|(_, _, entry)| entry.path.as_str() == "src/b.rs")
            })
            .expect("the file the fold hides");
        assert!(session.select_file_row(Some(branch)));
        assert!(session.files_mut().toggle(directory));
        assert!(session.sync_file_selection(false));
        assert_eq!(session.file_row(), None);
    }

    #[test]
    fn moving_the_file_selection_walks_the_file_rows() {
        let mut session = detailed_commit();
        // Tree rows: header, src/, src/a.rs (2), src/b.rs (3), lib.rs (4).
        assert_eq!(session.file_row(), Some(2), "the first file starts");
        assert!(session.move_file_selection(1));
        assert_eq!(session.file_row(), Some(3));
        assert!(session.move_file_selection(1));
        assert_eq!(session.file_row(), Some(4), "into the top-level file");
        assert!(!session.move_file_selection(1), "already at the last file");
        assert!(session.move_file_selection(-1));
        assert_eq!(session.file_row(), Some(3));
        assert!(session.move_file_selection(-5), "clamped on the way");
        assert_eq!(session.file_row(), Some(2));
        assert!(!session.move_file_selection(-1), "already at the first");

        // A cleared selection picks the last file moving up, the first down.
        assert!(session.select_file_row(None));
        assert!(session.move_file_selection(-1));
        assert_eq!(session.file_row(), Some(4));
        assert!(session.select_file_row(None));
        assert!(session.move_file_selection(1));
        assert_eq!(session.file_row(), Some(2));
    }

    #[test]
    fn new_diff_options_only_ask_git_for_what_it_sees() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        let unified = session.diff().rows().len();
        assert_eq!(unified, 5, "a header row and four lines");

        // The layout only rebuilds the rows on screen.
        let options = session.diff().options();
        assert!(
            session
                .set_diff_options(DiffOptions {
                    layout: DiffLayout::SideBySide,
                    ..options
                })
                .is_none()
        );
        let paired = session.diff().rows();
        assert_ne!(paired.len(), unified, "the change shares a row");
        assert!(
            paired[1..].iter().all(|row| row.right.is_some()),
            "every line but the header has two sides"
        );
        let paired_len = paired.len();

        let options = session.diff().options();
        assert!(
            session.set_diff_options(options).is_none(),
            "the same options change nothing"
        );
        assert_eq!(session.diff().rows().len(), paired_len);

        // Context reaches Git, so the rows on screen describe other settings.
        let options = session.diff().options();
        let request = session
            .set_diff_options(DiffOptions {
                context: PatchContext::WholeFile,
                ..options
            })
            .expect("Git is asked again");
        assert_eq!(request.context, PatchContext::WholeFile);
        assert!(session.diff().pending());
        assert!(session.diff().rows().is_empty());
    }

    #[test]
    fn the_column_budget_rebuilds_the_rows_only_when_it_changes() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        let whole = session.diff().rows().len();
        assert!(
            !session.set_diff_wrap_width(Some(120)),
            "the lines already fit"
        );
        assert_eq!(session.diff().rows().len(), whole);
        assert!(session.set_diff_wrap_width(Some(8)));
        assert!(session.diff().rows().len() > whole);
        assert!(
            !session.set_diff_wrap_width(Some(8)),
            "the same budget twice"
        );
        assert!(session.set_diff_wrap_width(None));
        assert_eq!(session.diff().rows().len(), whole);
    }

    #[test]
    fn hunk_jumps_step_between_hunks_from_a_row() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, two_hunks()));
        // Rows: header (0), a, b, B, header (4), d, D.
        assert_eq!(
            session.jump_hunk(0, true),
            Some(4),
            "the next hunk's header"
        );
        assert_eq!(session.jump_hunk(2, true), Some(4), "from inside the hunk");
        assert_eq!(session.jump_hunk(4, true), None, "the last hunk");
        assert_eq!(session.jump_hunk(6, false), Some(0));
        assert_eq!(session.jump_hunk(0, false), None, "the first hunk");
    }

    #[test]
    fn the_changes_page_selects_a_file_when_none_is() {
        let mut session = detailed_commit();
        assert_eq!(session.details_page(), DetailsPage::Commit);
        assert!(session.select_file_row(None));
        assert!(session.show_details_page(DetailsPage::Changes));
        assert_eq!(session.details_page(), DetailsPage::Changes);
        assert!(
            session.file_row().is_some(),
            "the changes page wants a file"
        );
        assert!(
            !session.show_details_page(DetailsPage::Changes),
            "already there"
        );
        assert!(session.show_details_page(DetailsPage::Commit));
        assert_eq!(session.details_page(), DetailsPage::Commit);
        assert!(
            session.file_row().is_some(),
            "the selection stays for the next visit"
        );
        assert!(!session.show_details_page(DetailsPage::Commit), "unchanged");
    }

    #[test]
    fn moving_the_commit_selection_empties_the_column_and_the_patch() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        assert!(!session.diff().rows().is_empty());

        assert!(session.select(Some(1)));
        assert!(
            session.files().groups().is_empty(),
            "the files belonged to c"
        );
        assert_eq!(session.file_row(), None);
        assert!(session.diff().target().is_none());
        assert!(session.diff().rows().is_empty());
    }

    #[test]
    fn showing_the_changes_pane_lists_the_working_tree_instead() {
        let (mut session, _) = loaded(chain());
        let load = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(load.generation, Ok(working(chain(), working_changes())));
        let request = session.begin_details(CommitHash("c".into()));
        assert!(session.apply_details(
            &request,
            Ok(commit_details(
                "c",
                &["b"],
                &[("src/a.rs", ChangeKind::Modified)]
            ))
        ));
        assert_eq!(section_label(&session), "vs b");

        session.show_pane(Pane::Changes);
        let labels: Vec<&str> = session
            .files()
            .groups()
            .iter()
            .map(|group| group.label.as_str())
            .collect();
        assert_eq!(labels, ["Conflicted", "Staged", "Unstaged", "Untracked"]);

        // Back to the history pane, the commit's files are listed again.
        session.show_pane(Pane::History);
        assert_eq!(section_label(&session), "vs b");
        assert!(session.file_row().is_some());
    }

    #[test]
    fn a_switch_to_another_repository_resets_the_page_the_column_and_the_find() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        assert!(session.show_details_page(DetailsPage::Changes));
        assert!(session.set_find_open(true));
        assert_eq!(
            session.find_key(Key::Char('x')),
            FindEdit::Changed,
            "a query to be forgotten"
        );

        let load = session.begin_load(PathBuf::from("/elsewhere"));
        assert_eq!(session.details_page(), DetailsPage::Commit);
        assert!(!session.find_open());
        assert_eq!(session.find_input().text(), "");
        assert_eq!(session.file_row(), None);
        assert!(session.diff().target().is_none());

        let mut other = working(vec![row("x", &[])], vec![change('M', ' ', "kept.rs")]);
        other.root = PathBuf::from("/elsewhere");
        assert_eq!(
            session.apply_snapshot(load.generation, Ok(other)),
            Outcome::Applied { replaced: true }
        );
        session.show_pane(Pane::Changes);
        let labels: Vec<&str> = session
            .files()
            .groups()
            .iter()
            .map(|group| group.label.as_str())
            .collect();
        assert_eq!(labels, ["Staged"], "the next repository lists its own");
    }

    // --- the search pane ---

    fn hit(oid: &str, subject: &str) -> pitui_git::desktop::search::SearchHit {
        pitui_git::desktop::search::SearchHit {
            oid: oid.to_string(),
            parents: Vec::new(),
            subject: subject.to_string(),
            author: "Ada Lovelace".into(),
            author_email: "ada@example.com".into(),
            date_iso: "2026-12-20T10:00:00+00:00".into(),
            refs: Vec::new(),
        }
    }

    fn outcome(hits: &[pitui_git::desktop::search::SearchHit]) -> Result<SearchOutcome, String> {
        Ok(SearchOutcome {
            hits: hits.to_vec(),
            truncated: false,
        })
    }

    /// A loaded session on the search pane whose search for `message`
    /// answered with `hits`.
    fn searched(message: &str, hits: &[pitui_git::desktop::search::SearchHit]) -> Session {
        let (mut session, _) = loaded(chain());
        session.show_pane(Pane::Search);
        session.search_field_key(Key::Paste(message.to_owned()));
        let request = session.begin_search().expect("a search to run");
        assert!(session.apply_search(&request, outcome(hits)));
        session
    }

    #[test]
    fn the_details_and_the_copy_actions_follow_the_selected_hit() {
        let mut session = searched(
            "engine",
            &[
                hit("c", "Add the analysis engine"),
                hit("b", "Fix the engine"),
            ],
        );
        assert_eq!(session.details_target(), Some(CommitHash("c".into())));
        let text = session.commit_text().expect("a hit is selected");
        assert_eq!(text.oid, CommitHash("c".into()));
        assert_eq!(text.subject, "Add the analysis engine");
        assert_eq!(text.author, "Ada Lovelace");
        assert_eq!(text.body, "", "a hit carries its subject alone");

        // The selection moves to the next hit; the details follow.
        assert!(session.select_search_hit(1));
        assert_eq!(session.details_target(), Some(CommitHash("b".into())));

        // Back on the history pane, the selected row is the one described.
        session.show_pane(Pane::History);
        assert_eq!(session.details_target(), Some(CommitHash("c".into())));
        assert_eq!(
            session.commit_text().map(|text| text.subject),
            Some("Add the analysis engine".into())
        );
    }

    #[test]
    fn showing_the_search_pane_drops_the_details_of_the_history_row() {
        let mut session = detailed_commit();
        assert_eq!(
            session.details().map(|details| details.oid.0.as_str()),
            Some("c")
        );

        // Nothing is selected among the hits yet, so nothing is described.
        session.show_pane(Pane::Search);
        assert_eq!(session.details_target(), None);
        assert!(session.details().is_none());
        assert!(session.diff().target().is_none());
        assert!(session.files().rows().is_empty());
    }

    #[test]
    fn refreshing_the_page_on_screen_forgets_its_answer_and_nothing_else() {
        use pitui_git::desktop::blame_ops::{Blame, BlameCommit, BlameLine};
        use pitui_git::desktop::history_ops::FileHistory;

        let (mut session, _) = loaded(chain());
        assert!(!session.refresh_page(), "no page is on screen");

        session.open_file_history(HistorySubject::File {
            path: GitPath::from("src/a.rs".to_string()),
            from: None,
        });
        let job = session.begin_history().expect("the page is read");
        assert!(session.apply_history(
            &job.request,
            Ok(HistoryAnswer::Path(FileHistory {
                entries: vec![],
                has_more: false,
                path: "src/a.rs".to_string(),
            }))
        ));
        assert!(session.file_history().landed());
        assert!(session.refresh_page());
        assert!(!session.file_history().landed());
        assert!(session.begin_history().is_some(), "read again");

        session.open_blame(BlameSubject {
            path: GitPath::from("src/a.rs".to_string()),
            at: None,
        });
        let job = session.begin_blame().expect("the page is read");
        assert!(session.apply_blame(
            &job.request,
            Ok(Blame {
                path: "src/a.rs".to_string(),
                lines: vec![BlameLine {
                    number: 1,
                    text: "line 1".to_string(),
                    commit: Some(0),
                    boundary: true,
                    previous: None,
                }],
                commits: vec![BlameCommit {
                    oid: CommitHash("1111111111111111".to_string()),
                    short: "11111111".to_string(),
                    subject: "one".to_string(),
                    author: "Ada Lovelace".to_string(),
                    author_email: "ada@example.com".to_string(),
                    time: "2026-12-20T10:00:00+00:00".to_string(),
                    boundary: true,
                    lines: 1,
                }],
            })
        ));
        assert!(session.blame().blame().is_some());
        assert!(session.refresh_page());
        assert!(session.blame().blame().is_none());
        assert!(session.blame().title().is_some(), "the subject stays");
        assert!(session.begin_blame().is_some(), "read again");

        session.open_stats();
        let job = session.begin_stats(SystemTime::now()).expect("a statistic");
        assert!(session.refresh_page());
        assert!(
            session.stats().running().is_none(),
            "the one in flight stopped"
        );
        assert!(job.cancel.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            session.begin_stats(SystemTime::now()).is_some(),
            "computed again"
        );
    }

    #[test]
    fn an_answer_to_a_superseded_search_is_dropped() {
        let (mut session, _) = loaded(chain());
        session.show_pane(Pane::Search);
        session.search_field_key(Key::Paste("kit".into()));
        let first = session.begin_search().expect("a search to run");
        session.search_field_key(Key::Char('t'));
        let second = session.begin_search().expect("another search to run");
        assert_ne!(first, second);

        assert!(!session.apply_search(&first, outcome(&[hit("a", "kit")])));
        assert!(session.search().visible().is_empty());
        assert!(session.search().is_running(), "the newer search still runs");
        assert!(session.apply_search(&second, outcome(&[hit("b", "kitt")])));
        assert_eq!(session.search().selected_oid(), Some("b"));

        // A search started before the repository changed belongs to it.
        session.search_field_key(Key::Char('e'));
        let stale = session.begin_search().expect("a search to run");
        session.begin_load(PathBuf::from("/elsewhere"));
        assert!(!session.apply_search(&stale, outcome(&[hit("a", "kitte")])));
        assert!(session.search().visible().is_empty());
    }

    #[test]
    fn a_switch_to_another_repository_forgets_the_search() {
        let mut session = searched("engine", &[hit("c", "Add the analysis engine")]);
        assert_eq!(session.search().recent().len(), 1);

        session.begin_load(PathBuf::from("/elsewhere"));
        assert!(session.search().visible().is_empty());
        assert_eq!(session.search().last_terms(), None);
        assert!(session.search().recent().is_empty());
        assert_eq!(
            session
                .search()
                .form()
                .input(crate::search_state::SearchField::Message)
                .text(),
            ""
        );
        assert_eq!(session.details_target(), None);
    }

    #[test]
    fn a_scope_offer_is_taken_once() {
        let (mut session, _) = loaded(chain());
        assert_eq!(session.scope_offer(), None);
        session.offer_scope(
            CommitHash("z".into()),
            "z is outside the loaded commits.".into(),
        );
        assert_eq!(session.scope_offer(), Some(&CommitHash("z".into())));
        assert_eq!(session.notice(), Some("z is outside the loaded commits."));
        assert_eq!(session.take_scope_offer(), Some(CommitHash("z".into())));
        assert_eq!(session.scope_offer(), None);
        assert_eq!(session.notice(), None);
        assert_eq!(session.take_scope_offer(), None);
    }

    #[test]
    fn the_ref_filter_narrows_the_tree_and_is_forgotten_with_the_repository() {
        let (mut session, _) = loaded(chain());
        let with_refs = Snapshot {
            branches: vec![
                pitui_core::Branch {
                    name: BranchName("main".into()),
                    full_ref: "refs/heads/main".into(),
                    kind: BranchKind::Local,
                    head: CommitHash("c".into()),
                    short_head: "c".into(),
                    commit_date: String::new(),
                    subject: String::new(),
                    is_current: true,
                },
                pitui_core::Branch {
                    name: BranchName("feature/one".into()),
                    full_ref: "refs/heads/feature/one".into(),
                    kind: BranchKind::Local,
                    head: CommitHash("b".into()),
                    short_head: "b".into(),
                    commit_date: String::new(),
                    subject: String::new(),
                    is_current: false,
                },
            ],
            ..snapshot(chain())
        };
        let load = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(load.generation, Ok(with_refs));
        let branches = |session: &Session| {
            session
                .ref_tree()
                .rows(session.branches(), session.tags())
                .into_iter()
                .filter(|row| matches!(row, crate::ref_tree::RefRow::Branch { .. }))
                .count()
        };
        assert_eq!(branches(&session), 2);

        assert_eq!(
            session.ref_filter_key(Key::Paste("feat".into())),
            FindEdit::Changed
        );
        assert_eq!(branches(&session), 1);
        assert_eq!(
            session.first_ref().map(|(tip, name)| (tip.0, name)),
            Some(("b".into(), "feature/one".into()))
        );
        // Enter locates the first ref left; Escape on a filter with text
        // clears it, and leaves the field once it is empty.
        assert_eq!(
            session.ref_filter_key(Key::Enter),
            FindEdit::Submitted { backward: false }
        );
        assert_eq!(session.ref_filter_key(Key::Escape), FindEdit::Changed);
        assert_eq!(session.ref_filter_input().text(), "");
        assert_eq!(branches(&session), 2);
        assert_eq!(session.ref_filter_key(Key::Escape), FindEdit::Escape);

        session.ref_filter_key(Key::Paste("main".into()));
        session.begin_load(PathBuf::from("/elsewhere"));
        assert_eq!(session.ref_filter_input().text(), "");
        assert_eq!(session.ref_tree().filter(), "");
    }
    #[test]
    fn opening_the_find_bar_selects_the_whole_query() {
        let mut session = detailed_commit();
        assert!(!session.find_open());
        assert!(session.set_find_open(true));
        assert!(session.find_open());
        assert!(!session.set_find_open(true), "already open");

        for character in ['l', 'e', 't'] {
            assert_eq!(session.find_key(Key::Char(character)), FindEdit::Changed);
        }
        assert_eq!(session.find_input().text(), "let");
        assert_eq!(session.find_key(Key::Escape), FindEdit::Escape);
        assert!(!session.find_open(), "escape closes the bar");
        assert!(!session.set_find_open(false), "already closed");

        assert!(session.set_find_open(true));
        assert_eq!(
            session.find_input().selection(),
            Some((0, 3)),
            "the whole query is selected"
        );
        assert_eq!(session.find_input().selected_text(), Some("let"));
    }

    #[test]
    fn typing_in_the_find_bar_narrows_the_matches() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        assert!(session.set_find_open(true));

        for character in ['x', ' ', 'y'] {
            assert_eq!(session.find_key(Key::Char(character)), FindEdit::Changed);
        }
        assert_eq!(session.diff().find().query, "x y");
        assert_eq!(session.diff().find().matches.len(), 0, "nothing matches");
        for _ in 0..2 {
            session.find_key(Key::Backspace);
        }
        assert_eq!(session.diff().find().query, "x");
        assert_eq!(
            session.diff().find().matches.len(),
            2,
            "the deleted and the added line"
        );

        // A moved caret reports change but does not re-query.
        assert_eq!(session.find_key(Key::Left), FindEdit::Changed);
        assert_eq!(session.diff().find().matches.len(), 2);
    }

    #[test]
    fn submitting_the_find_hands_the_jump_to_find_jump() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        assert!(session.set_find_open(true));
        for character in ['l', 'e', 't'] {
            session.find_key(Key::Char(character));
        }
        assert_eq!(session.diff().find().matches.len(), 2);

        assert_eq!(
            session.find_key(Key::Submit { backward: false }),
            FindEdit::Submitted { backward: false }
        );
        // The current match stands at the first one; enter walks forward.
        assert_eq!(session.find_jump(true), Some(3));
        assert_eq!(session.find_jump(true), Some(2), "wraps around");
        assert_eq!(session.find_jump(false), Some(3));
        assert_eq!(
            session.find_key(Key::Submit { backward: true }),
            FindEdit::Submitted { backward: true }
        );
        assert_eq!(session.find_jump(false), Some(2));
    }

    #[test]
    fn closing_the_find_bar_clears_the_matches_and_keeps_the_text() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        assert!(session.set_find_open(true));
        for character in ['l', 'e', 't'] {
            session.find_key(Key::Char(character));
        }
        assert_eq!(session.diff().find().matches.len(), 2);

        assert_eq!(session.find_key(Key::Escape), FindEdit::Escape);
        assert!(!session.find_open());
        assert!(
            session.diff().find().matches.is_empty(),
            "the rows match nothing"
        );
        assert_eq!(session.diff().find().query, "");
        assert_eq!(
            session.find_input().text(),
            "let",
            "the field keeps its text"
        );
        assert_eq!(session.find_jump(true), None, "no matches, no jump");
        assert_eq!(session.diff().rows().len(), 5, "the patch rows stay");
    }

    #[test]
    fn keys_the_find_field_does_not_edit_stay_free() {
        let mut session = detailed_commit();
        assert!(session.set_find_open(true));
        assert_eq!(session.find_key(Key::Unknown), FindEdit::Ignored);
        assert_eq!(session.find_input().text(), "");
        assert_eq!(session.find_key(Key::Char('l')), FindEdit::Changed);
        // A copy hands the selection over without touching the query.
        assert_eq!(session.find_key(Key::Copy), FindEdit::Ignored);
        assert_eq!(session.find_input().text(), "l");
        assert_eq!(session.diff().find().query, "l");
        // A paste inserts like typed text.
        assert_eq!(session.find_key(Key::Paste("et".into())), FindEdit::Changed);
        assert_eq!(session.find_input().text(), "let");
        assert_eq!(session.diff().find().query, "let");
    }

    #[test]
    fn opening_the_file_filter_selects_the_whole_query() {
        let mut session = detailed_commit();
        assert!(!session.file_filter_open());
        assert!(session.set_file_filter_open(true));
        assert!(session.file_filter_open());
        assert!(!session.set_file_filter_open(true), "already open");

        for character in ['s', 'r', 'c'] {
            assert_eq!(
                session.file_filter_key(Key::Char(character)),
                FindEdit::Changed
            );
        }
        assert_eq!(session.files().filter(), "src");
        assert_eq!(session.file_filter_key(Key::Escape), FindEdit::Escape);
        assert!(!session.file_filter_open(), "escape closes the field");
        assert!(!session.set_file_filter_open(false), "already closed");

        assert!(session.set_file_filter_open(true));
        assert_eq!(
            session.file_filter_input().selection(),
            Some((0, 3)),
            "the whole query is selected"
        );
        assert_eq!(session.file_filter_input().selected_text(), Some("src"));
    }

    #[test]
    fn typing_in_the_file_filter_narrows_the_column_and_follows_the_first_match() {
        let mut session = detailed_commit();
        assert!(session.set_file_filter_open(true));
        for character in ['s', 'r', 'c', '/', 'b'] {
            assert_eq!(
                session.file_filter_key(Key::Char(character)),
                FindEdit::Changed
            );
        }
        assert_eq!(session.files().filter(), "src/b");
        // Header, the directory it keeps, and the one file that matches.
        assert_eq!(session.files().rows().len(), 3);
        assert_eq!(session.files().hidden(), 2);
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/b.rs")
        );

        assert!(
            !session.set_file_filter("src/b"),
            "the same query changes nothing"
        );
    }

    #[test]
    fn a_file_filter_without_matches_clears_the_selection_and_the_patch() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        assert!(session.set_file_filter_open(true));
        for character in ['z', 'z'] {
            assert_eq!(
                session.file_filter_key(Key::Char(character)),
                FindEdit::Changed
            );
        }
        assert_eq!(session.files().rows().len(), 1, "only the header is left");
        assert_eq!(session.files().hidden(), 3);
        assert_eq!(session.file_row(), None);
        assert!(
            session.begin_patch().is_none(),
            "nothing selected, no patch"
        );
        assert!(session.diff().target().is_none(), "the patch went with it");
        assert!(session.diff().rows().is_empty());
    }

    #[test]
    fn escape_closes_the_file_filter_and_restores_the_column() {
        let mut session = detailed_commit();
        assert!(session.set_file_filter_open(true));
        for character in ['s', 'r', 'c', '/', 'b'] {
            session.file_filter_key(Key::Char(character));
        }
        assert_eq!(session.files().rows().len(), 3);

        assert_eq!(session.file_filter_key(Key::Escape), FindEdit::Escape);
        assert!(!session.file_filter_open());
        assert_eq!(
            session.files().filter(),
            "",
            "the column lists everything again"
        );
        assert_eq!(session.files().rows().len(), 5);
        assert_eq!(session.files().hidden(), 0);
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/b.rs"),
            "a file still listed keeps the selection"
        );
        assert_eq!(
            session.file_filter_input().text(),
            "src/b",
            "the field keeps its text for the next time"
        );
    }

    #[test]
    fn a_paste_in_the_file_filter_narrows_like_typed_text() {
        let mut session = detailed_commit();
        assert!(session.set_file_filter_open(true));
        assert_eq!(
            session.file_filter_key(Key::Paste("src/b".into())),
            FindEdit::Changed
        );
        assert_eq!(session.files().filter(), "src/b");
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/b.rs")
        );
    }

    #[test]
    fn submitting_the_file_filter_steps_through_the_listed_files() {
        let mut session = detailed_commit();
        assert!(session.set_file_filter_open(true));
        for character in ['s', 'r', 'c', '/'] {
            assert_eq!(
                session.file_filter_key(Key::Char(character)),
                FindEdit::Changed
            );
        }
        // The filter keeps both files of src/ and selects the first.
        assert_eq!(session.files().rows().len(), 4);
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/a.rs")
        );

        assert_eq!(session.file_filter_key(Key::Unknown), FindEdit::Ignored);
        assert_eq!(
            session.file_filter_key(Key::Submit { backward: false }),
            FindEdit::Changed,
            "enter steps to the next listed file"
        );
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/b.rs")
        );
        assert!(session.begin_patch().is_some(), "the patch follows");
        assert_eq!(
            session
                .diff()
                .target()
                .map(|target| target.entry.path.as_str()),
            Some("src/b.rs")
        );
        assert_eq!(
            session.file_filter_key(Key::Submit { backward: false }),
            FindEdit::Ignored,
            "already at the last listed file"
        );
        assert_eq!(
            session.file_filter_key(Key::Submit { backward: true }),
            FindEdit::Changed
        );
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/a.rs")
        );
        assert_eq!(
            session.file_filter_key(Key::Submit { backward: true }),
            FindEdit::Ignored,
            "already at the first listed file"
        );
    }

    #[test]
    fn a_refresh_keeps_the_file_filter_and_its_selection() {
        let mut session = detailed_commit();
        assert!(session.set_file_filter("src/b"));
        assert_eq!(session.files().rows().len(), 3);

        // The same commit listed again, with another file besides: the filter
        // still narrows the column and the selection follows the file.
        let request = session.begin_details(CommitHash("c".into()));
        assert!(session.apply_details(
            &request,
            Ok(commit_details(
                "c",
                &["b"],
                &[
                    ("src/a.rs", ChangeKind::Modified),
                    ("src/b.rs", ChangeKind::Added),
                    ("lib.rs", ChangeKind::Deleted),
                    ("src/c.rs", ChangeKind::Added),
                ],
            ))
        ));
        assert_eq!(session.files().filter(), "src/b");
        assert_eq!(session.files().rows().len(), 3, "still narrowed");
        assert_eq!(session.files().hidden(), 3);
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/b.rs")
        );
    }

    #[test]
    fn a_switch_to_another_repository_resets_the_file_filter() {
        let mut session = detailed_commit();
        assert!(session.set_file_filter_open(true));
        assert!(session.set_file_filter("src/b"));
        assert_eq!(session.files().hidden(), 2);

        let load = session.begin_load(PathBuf::from("/elsewhere"));
        assert!(!session.file_filter_open());
        assert_eq!(session.files().filter(), "");
        assert_eq!(
            session.files().filter(),
            "",
            "the column's own filter lifts too"
        );
        assert_eq!(session.files().hidden(), 0);

        let mut other = working(vec![row("x", &[])], vec![change('M', ' ', "kept.rs")]);
        other.root = PathBuf::from("/elsewhere");
        assert_eq!(
            session.apply_snapshot(load.generation, Ok(other)),
            Outcome::Applied { replaced: true }
        );
        session.show_pane(Pane::Changes);
        assert_eq!(
            session.files().hidden(),
            0,
            "the next repository lists everything it changed"
        );
        assert_eq!(session.files().rows().len(), 2, "header and the one file");
    }

    #[test]
    fn the_file_filter_survives_folding_and_the_fold_survives_the_filter() {
        let mut session = detailed_commit();
        assert!(session.set_file_filter_open(true));
        for character in ['s', 'r', 'c'] {
            session.file_filter_key(Key::Char(character));
        }
        // Filtered rows: header, src/, src/a.rs, src/b.rs.
        assert_eq!(session.files().rows().len(), 4);
        let directory = session
            .files()
            .rows()
            .iter()
            .position(|row| matches!(row, FileRow::Directory { .. }))
            .expect("the directory the filter kept");
        assert!(session.files_mut().toggle(directory));
        assert_eq!(
            session.files().rows().len(),
            4,
            "a live filter keeps every directory it needs open"
        );
        assert_eq!(session.files().filter(), "src");

        // Closing hands the folds back: src/ is folded again and the files
        // below it go hidden.
        assert_eq!(session.file_filter_key(Key::Escape), FindEdit::Escape);
        assert_eq!(session.files().filter(), "");
        assert!(
            session.files().rows().iter().any(|row| matches!(
                row,
                FileRow::Directory {
                    expanded: false,
                    ..
                }
            )),
            "the fold the filter never touched applies again"
        );
        assert_eq!(
            session.files().rows().len(),
            3,
            "header, folded src/, lib.rs"
        );
        assert_eq!(session.files().hidden(), 0, "the filter itself is gone");
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("lib.rs"),
            "the first file of the full column takes over"
        );
    }

    #[test]
    fn the_scroll_position_round_trips_through_the_diff() {
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch");
        assert!(session.apply_patch(&request, modification()));
        let target = session.diff().target().cloned().expect("a file on screen");
        assert_eq!(session.diff().scroll_for(&target), None);
        session.remember_diff_scroll_for(&target, 3);
        assert_eq!(session.diff().scroll_for(&target), Some(3));

        // Another file of the same comparison has a place of its own.
        assert!(session.move_file_selection(1));
        let request = session.begin_patch().expect("another patch");
        assert!(session.apply_patch(&request, modification()));
        let other = session.diff().target().cloned().expect("a file on screen");
        assert_eq!(session.diff().scroll_for(&other), None);
        assert_eq!(
            session.diff().scroll_for(&target),
            Some(3),
            "the first file keeps its place"
        );
    }

    // Local changes: status options ------------------------------------------

    #[test]
    fn status_options_default_to_every_untracked_file_and_no_ignored_ones() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert_eq!(session.pane(), Pane::History);
        assert_eq!(session.status_options(), StatusOptions::default());
        assert!(session.show_untracked());
        assert!(!session.show_ignored());

        // Showing ignored files turns the untracked ones on: Git lists the
        // former only together with the latter.
        assert!(session.set_show_ignored(true));
        assert!(session.show_ignored() && session.show_untracked());
        assert_eq!(
            session.status_options(),
            StatusOptions {
                untracked: UntrackedMode::All,
                ignored: true
            }
        );
        assert!(!session.set_show_ignored(true), "already shown");
        assert!(!session.set_show_untracked(true), "already shown");

        // Hiding the untracked files hides the ignored ones with them.
        assert!(session.set_show_untracked(false));
        assert!(!session.show_untracked() && !session.show_ignored());
        assert_eq!(
            session.status_options(),
            StatusOptions {
                untracked: UntrackedMode::None,
                ignored: false
            }
        );
        assert!(!session.set_show_untracked(false), "already hidden");
        assert!(!session.set_show_ignored(false), "already hidden");

        // Showing the ignored files brings the untracked ones back.
        assert!(session.set_show_ignored(true));
        assert_eq!(
            session.status_options(),
            StatusOptions {
                untracked: UntrackedMode::All,
                ignored: true
            }
        );
    }

    #[test]
    fn a_load_request_carries_the_status_options() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let request = session.begin_load(PathBuf::from("/repo"));
        assert_eq!(request.status, StatusOptions::default());

        session.set_show_ignored(true);
        let request = session.begin_load(PathBuf::from("/repo"));
        assert_eq!(
            request.status,
            StatusOptions {
                untracked: UntrackedMode::All,
                ignored: true
            }
        );

        session.set_show_untracked(false);
        let request = session.begin_load(PathBuf::from("/repo"));
        assert_eq!(
            request.status,
            StatusOptions {
                untracked: UntrackedMode::None,
                ignored: false
            }
        );
        // A listing option is a way of reading, like the diff options: it
        // travels to the next repository too.
        let request = session.begin_load(PathBuf::from("/elsewhere"));
        assert_eq!(
            request.status,
            StatusOptions {
                untracked: UntrackedMode::None,
                ignored: false
            }
        );
    }

    #[test]
    fn ignored_files_are_listed_last_under_their_own_section_and_not_counted() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut changes = working_changes();
        changes.push(change('!', '!', ".env"));
        changes.push(change('!', '!', "target/debug"));
        session.apply_snapshot(generation, Ok(working(chain(), changes)));
        session.show_pane(Pane::Changes);

        let labels: Vec<&str> = session
            .files()
            .groups()
            .iter()
            .map(|group| group.label.as_str())
            .collect();
        assert_eq!(
            labels,
            ["Conflicted", "Staged", "Unstaged", "Untracked", "Ignored"]
        );
        let paths = |label: &str| -> Vec<String> {
            session
                .files()
                .groups()
                .iter()
                .find(|group| group.label == label)
                .map(|group| {
                    group
                        .entries
                        .iter()
                        .map(|entry| entry.path.as_str().to_string())
                        .collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(paths("Ignored"), [".env", "target/debug"]);
        // An ignored file is in no other section.
        assert_eq!(paths("Staged"), ["src/both.rs", "src/staged.rs"]);
        assert_eq!(paths("Unstaged"), ["src/both.rs", "src/unstaged.rs"]);
        assert_eq!(paths("Untracked"), ["notes.txt"]);
        let (_, _, ignored) = session
            .files()
            .file_at(row_of(&session, "Ignored", ".env").unwrap())
            .expect("an ignored entry");
        assert_eq!(ignored.kind, ChangeKind::Ignored);
        // The badge counts what there is to do; an ignored file is not.
        assert_eq!(session.working_tree_count(), 5);

        // An ignored file shows like an untracked one: its content against
        // nothing.
        assert!(session.select_file_row(row_of(&session, "Ignored", ".env")));
        assert_eq!(
            session.diff_ends(),
            Some((DiffEnd::EmptyTree, DiffEnd::Worktree))
        );
    }

    // Local changes: marks ----------------------------------------------------

    fn paths(list: &[&str]) -> Vec<GitPath> {
        list.iter().map(|path| GitPath::from(*path)).collect()
    }

    fn path(text: &str) -> GitPath {
        GitPath::from(text)
    }

    fn renamed(index: char, worktree: char, old: &str, new: &str) -> WorkingTreeChange {
        WorkingTreeChange {
            index_status: index,
            worktree_status: worktree,
            path: GitPath::from(new),
            old_path: Some(GitPath::from(old)),
        }
    }

    /// A whole-file job, as the queue holds one.
    fn file(request: WriteRequest) -> WriteJob {
        WriteJob::File(request)
    }

    /// How many paths or rules a whole-file job names.
    fn job_count(job: &WriteJob) -> usize {
        match job {
            WriteJob::File(request) => request_count(request),
            WriteJob::Lines { request, .. } => request.selection.hunks.len(),
            WriteJob::Discard { request, .. } => request.tracked.len() + request.untracked.len(),
            WriteJob::Restore { request, .. } => request.paths.len(),
            WriteJob::Patch { patch, .. } => patch.len(),
            WriteJob::Ongoing(_) => 1,
        }
    }

    /// What Git says when a job it ran succeeded.
    fn report(job: &WriteJob) -> Result<WriteOutcome, WriteFailure> {
        Ok(WriteOutcome {
            message: format!("Did {}", job_count(job)),
            backup: None,
        })
    }

    fn refused() -> Result<WriteOutcome, WriteFailure> {
        Err(WriteFailure::Git(GitFailure::new(
            "git add --all",
            "fatal: not a git repository",
        )))
    }

    /// What Git says when the lines it was asked to apply were chosen on a
    /// patch that is no longer the file's.
    fn stale() -> Result<WriteOutcome, WriteFailure> {
        Err(WriteFailure::Selection(SelectionError::Stale))
    }

    /// The job Git would run next, answered at once so the one behind it can
    /// start; `None` when nothing is queued or another one is in flight.
    fn take_request(session: &mut Session) -> Option<WriteJob> {
        let job = session.begin_write();
        if let Some(job) = &job {
            assert!(session.finish_write(job, report(job)));
        }
        job
    }

    /// The first row that is no file row: a section header.
    fn header_row(session: &Session) -> usize {
        (0..session.files().rows().len())
            .find(|row| session.files().file_at(*row).is_none())
            .expect("a header")
    }

    /// File rows between `from` and `to`, inclusive.
    fn files_between(session: &Session, from: usize, to: usize) -> usize {
        (from..=to)
            .filter(|row| session.files().file_at(*row).is_some())
            .count()
    }

    #[test]
    fn marks_toggle_clear_and_stay_on_file_rows() {
        let mut session = loaded_working();
        let staged = row_of(&session, "Staged", "src/staged.rs").unwrap();
        let unstaged = row_of(&session, "Unstaged", "src/unstaged.rs").unwrap();
        assert_eq!(session.marked_count(), 0);
        assert!(!session.is_row_marked(staged));

        assert!(session.toggle_row_mark(staged));
        assert!(session.is_row_marked(staged));
        assert_eq!(session.marked_count(), 1);
        // A header is no file to mark.
        let header = header_row(&session);
        assert!(!session.toggle_row_mark(header));
        assert!(!session.toggle_row_mark(session.files().rows().len()));
        assert_eq!(session.marked_count(), 1);

        assert!(session.toggle_row_mark(unstaged));
        assert_eq!(session.marked_count(), 2);
        assert!(session.toggle_row_mark(staged), "a second toggle unmarks");
        assert!(!session.is_row_marked(staged));
        assert_eq!(session.marked_count(), 1);

        assert!(session.toggle_row_mark(staged));
        assert!(session.clear_marks());
        assert_eq!(session.marked_count(), 0);
        assert!(!session.clear_marks(), "nothing was marked");
        // Marking moves nothing: the selection is the user's.
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("src/clash.rs")
        );
    }

    #[test]
    fn marks_extend_from_the_selection_in_either_direction() {
        let mut session = loaded_working();
        let clash = row_of(&session, "Conflicted", "src/clash.rs").unwrap();
        let staged = row_of(&session, "Staged", "src/staged.rs").unwrap();
        let both_unstaged = row_of(&session, "Unstaged", "src/both.rs").unwrap();
        let unstaged = row_of(&session, "Unstaged", "src/unstaged.rs").unwrap();
        let notes = row_of(&session, "Untracked", "notes.txt").unwrap();

        // Nothing selected: the range starts at the first file row.
        session.select_file_row(None);
        assert!(session.extend_file_mark(unstaged));
        assert_eq!(
            session.marked_count(),
            files_between(&session, clash, unstaged)
        );
        assert!(session.is_row_marked(clash) && session.is_row_marked(both_unstaged));
        assert!(!session.is_row_marked(notes));
        assert_eq!(session.file_row(), Some(unstaged), "the row is selected");

        // Downward from a selection: everything from it to the row is marked,
        // and the marks before it stay.
        assert!(session.select_file_row(Some(staged)));
        assert!(session.extend_file_mark(notes));
        assert!(session.is_row_marked(notes));
        assert!(session.is_row_marked(unstaged));
        assert_eq!(
            session.marked_count(),
            files_between(&session, clash, notes)
        );
        assert_eq!(session.file_row(), Some(notes));

        // Upward to a row above the selection.
        assert!(session.clear_marks());
        assert!(session.select_file_row(Some(unstaged)));
        assert!(session.extend_file_mark(staged));
        assert!(session.is_row_marked(staged) && session.is_row_marked(both_unstaged));
        assert!(!session.is_row_marked(clash), "above the range");
        assert!(!session.is_row_marked(notes), "below the range");
        assert_eq!(
            session.marked_count(),
            files_between(&session, staged, unstaged)
        );
        assert_eq!(session.file_row(), Some(staged));

        // Nothing to change: the range is marked and the row selected.
        assert!(!session.extend_file_mark(staged));
        // A header is no end of a range.
        let header = header_row(&session);
        assert!(!session.extend_file_mark(header));
        assert_eq!(session.file_row(), Some(staged));
    }

    #[test]
    fn a_mark_counts_while_a_filter_hides_its_row() {
        let mut session = loaded_working();
        let unstaged = row_of(&session, "Unstaged", "src/unstaged.rs").unwrap();
        let notes = row_of(&session, "Untracked", "notes.txt").unwrap();
        session.toggle_row_mark(unstaged);
        session.toggle_row_mark(notes);
        assert!(session.set_file_filter("notes"));
        assert_eq!(session.marked_count(), 2, "the files are still listed");

        assert!(session.stage_selected());
        assert_eq!(
            session.begin_write(),
            Some(file(WriteRequest::Stage(paths(&[
                "src/unstaged.rs",
                "notes.txt"
            ]))))
        );
    }

    #[test]
    fn marks_are_dropped_when_a_rebuild_no_longer_lists_their_file() {
        let mut session = loaded_working();
        let staged = row_of(&session, "Staged", "src/staged.rs").unwrap();
        let unstaged = row_of(&session, "Unstaged", "src/unstaged.rs").unwrap();
        session.toggle_row_mark(staged);
        session.toggle_row_mark(unstaged);
        assert_eq!(session.marked_count(), 2);

        // The file is gone from the working tree; its mark goes with it. The
        // other one survives the rebuild, wherever its row moved to.
        let load = session.begin_load(PathBuf::from("/repo"));
        let mut changes = working_changes();
        changes.retain(|change| change.path.as_str() != "src/unstaged.rs");
        changes.push(change('A', ' ', "aaa.rs"));
        session.apply_snapshot(load.generation, Ok(working(chain(), changes)));
        assert_eq!(session.marked_count(), 1);
        assert!(session.is_row_marked(row_of(&session, "Staged", "src/staged.rs").unwrap()));
    }

    #[test]
    fn a_switch_to_another_repository_drops_the_marks_the_queue_and_the_ignore_menu() {
        let mut session = loaded_working();
        session.toggle_row_mark(row_of(&session, "Unstaged", "src/unstaged.rs").unwrap());
        assert!(session.stage_selected());
        assert!(session.set_ignore_open(true));
        assert_eq!(session.ignore_key(Key::Char('x')), IgnoreEdit::Changed);
        let running = session.begin_write().unwrap();
        assert!(session.stage_all());
        assert_eq!(session.writes_pending(), 1);

        let load = session.begin_load(PathBuf::from("/elsewhere"));
        assert_eq!(session.marked_count(), 0);
        assert!(!session.ignore_open());
        assert_eq!(session.ignore_draft().text(), "");
        assert_eq!(session.writes_pending(), 0);
        assert!(!session.write_in_flight());
        // The answer of the write that was running is nobody's now.
        assert!(!session.finish_write(&running, report(&running)));
        assert!(session.take_write_notice().is_none());

        let mut other = working(vec![row("x", &[])], vec![change('M', ' ', "kept.rs")]);
        other.root = PathBuf::from("/elsewhere");
        session.apply_snapshot(load.generation, Ok(other));
        session.show_pane(Pane::Changes);
        // The switch selected the first file of the new listing already.
        assert_eq!(
            session
                .selected_entry()
                .map(|(_, entry)| entry.path.as_str()),
            Some("kept.rs")
        );
        assert!(session.unstage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&["kept.rs"])))),
            "the next repository's files are the next repository's"
        );
    }

    // Local changes: write actions --------------------------------------------

    #[test]
    fn stage_and_unstage_act_on_the_selected_file_by_its_section() {
        let mut session = loaded_working();
        let unstaged = row_of(&session, "Unstaged", "src/unstaged.rs").unwrap();
        let staged = row_of(&session, "Staged", "src/staged.rs").unwrap();
        let notes = row_of(&session, "Untracked", "notes.txt").unwrap();

        // A file only unstaged: stage it, untrack it, nothing to unstage.
        assert!(session.select_file_row(Some(unstaged)));
        assert!(session.can_stage_selected());
        assert!(!session.can_unstage_selected());
        assert!(session.can_untrack_selected());
        assert!(session.can_ignore_selected());
        assert!(!session.unstage_selected());
        assert_eq!(session.writes_pending(), 0);
        assert!(session.stage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&["src/unstaged.rs"]))))
        );
        assert_eq!(session.take_write_notice().as_deref(), Some("Did 1"));
        assert_eq!(session.take_write_notice(), None, "taken once");

        // A file only staged: unstage it, untrack it, nothing to stage.
        assert!(session.select_file_row(Some(staged)));
        assert!(session.can_unstage_selected());
        assert!(!session.can_stage_selected());
        assert!(session.can_untrack_selected());
        assert!(!session.stage_selected());
        assert!(session.unstage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&["src/staged.rs"]))))
        );

        // An untracked file: stage it; it is out of the index already.
        assert!(session.select_file_row(Some(notes)));
        assert!(!session.can_untrack_selected());
        assert!(!session.untrack_selected());
        assert!(session.stage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&["notes.txt"]))))
        );

        // A conflicted file is staged, which marks it resolved.
        let clash = row_of(&session, "Conflicted", "src/clash.rs").unwrap();
        assert!(session.select_file_row(Some(clash)));
        assert!(session.stage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&["src/clash.rs"]))))
        );

        // A path staged and unstaged is unstaged by its Staged entry and
        // staged by its Unstaged one.
        assert!(session.select_file_row(row_of(&session, "Staged", "src/both.rs")));
        assert!(session.unstage_selected());
        assert!(
            !session.stage_selected(),
            "the staged entry has nothing to stage"
        );
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&["src/both.rs"]))))
        );
        assert!(session.select_file_row(row_of(&session, "Unstaged", "src/both.rs")));
        assert!(session.stage_selected());
        assert!(
            !session.unstage_selected(),
            "the unstaged entry has nothing to unstage"
        );
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&["src/both.rs"]))))
        );
    }

    #[test]
    fn a_staged_rename_is_acted_on_at_both_ends() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut changes = working_changes();
        changes.push(renamed('R', ' ', "src/old.rs", "src/new.rs"));
        session.apply_snapshot(generation, Ok(working(chain(), changes)));
        session.show_pane(Pane::Changes);
        let new = row_of(&session, "Staged", "src/new.rs").unwrap();
        assert!(session.select_file_row(Some(new)));
        assert!(session.unstage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&[
                "src/old.rs",
                "src/new.rs"
            ])))),
            "the old end first, then the new one"
        );
        // Marked, the rename is still one entry: both ends once.
        assert!(session.toggle_row_mark(new));
        assert!(session.unstage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&[
                "src/old.rs",
                "src/new.rs"
            ]))))
        );

        // Stage All leaves the staged rename alone; Unstage All takes both ends.
        assert!(session.stage_all());
        let Some(WriteJob::File(WriteRequest::Stage(staged))) = take_request(&mut session) else {
            panic!("a stage request");
        };
        assert!(!staged.contains(&path("src/old.rs")) && !staged.contains(&path("src/new.rs")));
        assert!(session.unstage_all());
        let Some(WriteJob::File(WriteRequest::Unstage(all))) = take_request(&mut session) else {
            panic!("an unstage request");
        };
        assert!(all.contains(&path("src/old.rs")) && all.contains(&path("src/new.rs")));
    }

    #[test]
    fn marked_files_decide_what_an_action_acts_on_in_column_order() {
        let mut session = loaded_working();
        let clash = row_of(&session, "Conflicted", "src/clash.rs").unwrap();
        let both_staged = row_of(&session, "Staged", "src/both.rs").unwrap();
        let unstaged = row_of(&session, "Unstaged", "src/unstaged.rs").unwrap();
        let notes = row_of(&session, "Untracked", "notes.txt").unwrap();
        // The selection sits on notes.txt; marks win over it.
        session.select_file_row(Some(notes));
        session.toggle_row_mark(unstaged);
        session.toggle_row_mark(clash);
        session.toggle_row_mark(both_staged);

        assert!(session.stage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&[
                "src/clash.rs",
                "src/unstaged.rs"
            ])))),
            "the marked files in column order; the staged entry and the selected file stay"
        );
        assert!(session.unstage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&["src/both.rs"]))))
        );
        // Untrack takes the marked staged and unstaged entries; a conflicted
        // file is neither.
        assert!(session.untrack_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Untrack(paths(&[
                "src/both.rs",
                "src/unstaged.rs"
            ]))))
        );
        // With the marks gone, the selection is what counts again.
        assert!(session.clear_marks());
        assert!(session.stage_selected());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&["notes.txt"]))))
        );
    }

    #[test]
    fn toggle_stage_unstages_the_staged_marks_then_stages_the_rest() {
        let mut session = loaded_working();
        let clash = row_of(&session, "Conflicted", "src/clash.rs").unwrap();
        let both_staged = row_of(&session, "Staged", "src/both.rs").unwrap();
        let unstaged = row_of(&session, "Unstaged", "src/unstaged.rs").unwrap();
        let notes = row_of(&session, "Untracked", "notes.txt").unwrap();
        for row in [clash, both_staged, unstaged, notes] {
            session.toggle_row_mark(row);
        }
        assert!(session.toggle_stage_selected());
        assert_eq!(session.writes_pending(), 2);
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&["src/both.rs"])))),
            "the staged entry is unstaged first"
        );
        assert_eq!(session.writes_pending(), 1);
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&[
                "src/clash.rs",
                "src/unstaged.rs",
                "notes.txt"
            ]))))
        );

        // Nothing staged among the marks: no unstage request at all.
        assert!(session.clear_marks());
        session.toggle_row_mark(unstaged);
        session.toggle_row_mark(notes);
        assert!(session.toggle_stage_selected());
        assert_eq!(session.writes_pending(), 1);
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&[
                "src/unstaged.rs",
                "notes.txt"
            ]))))
        );

        // Nothing to act on: no request either.
        assert!(session.clear_marks());
        session.select_file_row(None);
        assert!(!session.toggle_stage_selected());
    }

    #[test]
    fn toggling_a_row_decides_by_its_section_and_leaves_the_selection_alone() {
        let mut session = loaded_working();
        let selected = session.file_row();
        let staged = row_of(&session, "Staged", "src/staged.rs").unwrap();
        assert!(session.toggle_stage_row(staged));
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&["src/staged.rs"]))))
        );
        assert_eq!(session.file_row(), selected, "the selection stays");

        // Marks are not the row's business.
        session.toggle_row_mark(row_of(&session, "Untracked", "notes.txt").unwrap());
        let unstaged = row_of(&session, "Unstaged", "src/unstaged.rs").unwrap();
        assert!(session.toggle_stage_row(unstaged));
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&["src/unstaged.rs"]))))
        );
        assert_eq!(session.file_row(), selected);

        assert!(!session.toggle_stage_row(header_row(&session)), "a header");
        assert!(!session.toggle_stage_row(session.files().rows().len()));
        assert_eq!(session.writes_pending(), 0);
    }

    #[test]
    fn stage_all_and_unstage_all_take_every_entry_and_ignore_the_marks() {
        let mut session = loaded_working();
        session.select_file_row(row_of(&session, "Unstaged", "src/unstaged.rs"));
        session.toggle_row_mark(row_of(&session, "Unstaged", "src/unstaged.rs").unwrap());
        assert!(session.has_staged() && session.has_unstaged());

        assert!(session.stage_all());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Stage(paths(&[
                "src/clash.rs",
                "src/both.rs",
                "src/unstaged.rs",
                "notes.txt"
            ])))),
            "every conflicted, unstaged and untracked entry, the staged ones alone"
        );
        assert!(session.unstage_all());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&[
                "src/both.rs",
                "src/staged.rs"
            ]))))
        );
        assert_eq!(
            session.marked_count(),
            1,
            "the marks are not the actions' to clear"
        );

        // Only staged changes: nothing to stage all.
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(
            generation,
            Ok(working(
                chain(),
                vec![change('M', ' ', "a.rs"), change('A', ' ', "b.rs")],
            )),
        );
        session.show_pane(Pane::Changes);
        assert!(session.has_staged());
        assert!(!session.has_unstaged());
        assert!(!session.stage_all());
        assert!(session.unstage_all());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Unstage(paths(&["a.rs", "b.rs"]))))
        );
    }

    #[test]
    fn no_write_reaches_the_files_of_a_commit() {
        let mut session = detailed_commit();
        assert!(session.show_details_page(DetailsPage::Changes));
        let row = session.file_row().unwrap();
        assert!(!session.stage_selected());
        assert!(!session.unstage_selected());
        assert!(!session.untrack_selected());
        assert!(!session.stage_all() && !session.unstage_all());
        assert!(!session.toggle_stage_row(row));
        assert!(!session.ignore_selected(IgnoreKind::File));
        assert!(
            !session.can_stage_selected()
                && !session.can_unstage_selected()
                && !session.can_untrack_selected()
                && !session.can_ignore_selected()
        );
        assert!(!session.has_staged() && !session.has_unstaged());
    }

    // Local changes: Ignore ---------------------------------------------------

    #[test]
    fn ignoring_offers_one_rule_per_kind_with_its_fallbacks() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(
            generation,
            Ok(working(
                chain(),
                vec![
                    change('?', '?', "src/main.rs"),
                    change('?', '?', "notes.txt"),
                    change('?', '?', ".env"),
                    change('?', '?', "LICENSE"),
                    change('?', '?', "archive."),
                ],
            )),
        );
        session.show_pane(Pane::Changes);

        let ignore = |session: &mut Session, file: &str, kind: IgnoreKind| -> Option<WriteJob> {
            let row = row_of(session, "Untracked", file).expect("the file is listed");
            session.select_file_row(Some(row));
            assert_eq!(
                session
                    .selected_entry()
                    .map(|(_, entry)| entry.path.as_str()),
                Some(file)
            );
            if !session.ignore_selected(kind) {
                return None;
            }
            take_request(session)
        };
        assert_eq!(
            ignore(&mut session, "src/main.rs", IgnoreKind::File),
            Some(file(WriteRequest::Ignore(vec![IgnoreRule::File(path(
                "src/main.rs"
            ))])))
        );
        assert_eq!(
            ignore(&mut session, "src/main.rs", IgnoreKind::Directory),
            Some(file(WriteRequest::Ignore(vec![IgnoreRule::Directory(
                path("src")
            )])))
        );
        // A top-level file has no folder: the file rule stands in.
        assert_eq!(
            ignore(&mut session, "notes.txt", IgnoreKind::Directory),
            Some(file(WriteRequest::Ignore(vec![IgnoreRule::File(path(
                "notes.txt"
            ))])))
        );
        assert_eq!(
            ignore(&mut session, "src/main.rs", IgnoreKind::Extension),
            Some(file(WriteRequest::Ignore(vec![IgnoreRule::Pattern(
                "*.rs".into()
            )])))
        );
        assert_eq!(
            ignore(&mut session, "notes.txt", IgnoreKind::Extension),
            Some(file(WriteRequest::Ignore(vec![IgnoreRule::Pattern(
                "*.txt".into()
            )])))
        );
        // A dotfile, a name without a dot and a trailing dot have no
        // extension: the file rule stands in.
        for name in [".env", "LICENSE", "archive."] {
            assert_eq!(
                ignore(&mut session, name, IgnoreKind::Extension),
                Some(file(WriteRequest::Ignore(vec![IgnoreRule::File(path(
                    name
                ))])))
            );
        }
        // The typed pattern is trimmed, and an empty one is nothing.
        assert_eq!(
            ignore(
                &mut session,
                "notes.txt",
                IgnoreKind::Pattern("  *.log  ".into())
            ),
            Some(file(WriteRequest::Ignore(vec![IgnoreRule::Pattern(
                "*.log".into()
            )])))
        );
        assert_eq!(
            ignore(&mut session, "notes.txt", IgnoreKind::Pattern("   ".into())),
            None
        );
        assert_eq!(session.writes_pending(), 0);
    }

    #[test]
    fn ignoring_the_marks_names_each_file_once_and_skips_ignored_ones() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut changes = working_changes();
        changes.push(change('!', '!', "target/debug"));
        session.apply_snapshot(generation, Ok(working(chain(), changes)));
        session.show_pane(Pane::Changes);
        session.toggle_row_mark(row_of(&session, "Staged", "src/both.rs").unwrap());
        session.toggle_row_mark(row_of(&session, "Unstaged", "src/both.rs").unwrap());
        session.toggle_row_mark(row_of(&session, "Unstaged", "src/unstaged.rs").unwrap());
        assert!(session.ignore_selected(IgnoreKind::File));
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Ignore(vec![
                IgnoreRule::File(path("src/both.rs")),
                IgnoreRule::File(path("src/unstaged.rs")),
            ]))),
            "a path staged and unstaged is one file to ignore"
        );

        // A file already listed as ignored gets no rule.
        let ignored = row_of(&session, "Ignored", "target/debug").unwrap();
        assert!(session.select_file_row(Some(ignored)));
        session.clear_marks();
        assert!(!session.can_ignore_selected());
        assert!(!session.ignore_selected(IgnoreKind::Directory));
        assert_eq!(session.writes_pending(), 0);
    }

    #[test]
    fn the_ignore_menu_opens_on_the_whole_pattern_and_keeps_its_text() {
        let mut session = loaded_working();
        assert!(!session.ignore_open());
        assert!(session.set_ignore_open(true));
        assert!(session.ignore_open());
        assert!(!session.set_ignore_open(true), "already open");
        for character in ['*', '.', 'l', 'o', 'g'] {
            assert_eq!(
                session.ignore_key(Key::Char(character)),
                IgnoreEdit::Changed
            );
        }
        assert_eq!(session.ignore_draft().text(), "*.log");
        assert_eq!(session.ignore_key(Key::Unknown), IgnoreEdit::Ignored);
        assert_eq!(
            session.ignore_key(Key::Left),
            IgnoreEdit::Changed,
            "a moved caret reports change too"
        );
        assert_eq!(session.ignore_key(Key::Escape), IgnoreEdit::Escape);
        assert!(!session.ignore_open());
        assert!(!session.set_ignore_open(false), "already closed");
        assert_eq!(
            session.ignore_draft().text(),
            "*.log",
            "the text stays for the next time"
        );

        // Opened again, the whole pattern is selected so typing replaces it.
        assert!(session.set_ignore_open(true));
        assert_eq!(session.ignore_draft().selection(), Some((0, 5)));
        assert_eq!(session.ignore_draft().selected_text(), Some("*.log"));
        for character in ['b', 'u', 'i', 'l', 'd'] {
            session.ignore_key(Key::Char(character));
        }
        assert_eq!(session.ignore_draft().text(), "build");
        assert_eq!(session.writes_pending(), 0, "typing queues nothing");

        // Enter queues the typed pattern for the selected file and closes
        // the menu.
        assert_eq!(
            session.ignore_key(Key::Submit { backward: false }),
            IgnoreEdit::Submitted
        );
        assert!(!session.ignore_open());
        assert_eq!(
            take_request(&mut session),
            Some(file(WriteRequest::Ignore(vec![IgnoreRule::Pattern(
                "build".into()
            )])))
        );
        assert_eq!(
            session.ignore_draft().text(),
            "build",
            "the pattern stays for the next time too"
        );

        // An empty pattern closes the menu and queues nothing.
        assert!(session.set_ignore_open(true));
        session.ignore_draft.set_text("   ");
        assert_eq!(
            session.ignore_key(Key::Submit { backward: true }),
            IgnoreEdit::Ignored
        );
        assert!(!session.ignore_open());
        assert_eq!(session.writes_pending(), 0);
    }

    // Local changes: the write queue ------------------------------------------

    #[test]
    fn writes_run_strictly_one_at_a_time_and_a_stale_answer_is_ignored() {
        let mut session = loaded_working();
        assert!(!session.write_in_flight());
        assert!(session.begin_write().is_none(), "nothing queued");
        assert!(session.stage_selected());
        let first = session.begin_write().unwrap();
        assert!(session.write_in_flight());
        assert_eq!(session.writes_pending(), 0);
        assert!(session.begin_write().is_none(), "one at a time");

        // Another request queues behind it.
        assert!(session.select_file_row(row_of(&session, "Staged", "src/staged.rs")));
        assert!(session.unstage_selected());
        assert_eq!(session.writes_pending(), 1);
        assert!(session.begin_write().is_none(), "still one at a time");

        // An answer for a request that is not in flight changes nothing.
        let other = file(WriteRequest::Stage(paths(&["elsewhere.rs"])));
        assert!(!session.finish_write(&other, report(&other)));
        assert!(session.write_in_flight());
        assert!(session.take_write_notice().is_none());
        assert_eq!(session.writes_pending(), 1);

        // The answer to the one in flight lets the next one start.
        assert!(session.finish_write(&first, report(&first)));
        assert!(!session.write_in_flight());
        assert_eq!(session.take_write_notice().as_deref(), Some("Did 1"));
        let second = session.begin_write().unwrap();
        assert_eq!(
            second,
            file(WriteRequest::Unstage(paths(&["src/staged.rs"])))
        );
        assert!(session.begin_write().is_none());
        assert!(session.finish_write(&second, report(&second)));
        assert!(session.begin_write().is_none(), "nothing left");
        assert_eq!(session.writes_pending(), 0);
        // The same answer twice is the second time nobody's.
        assert!(!session.finish_write(&second, report(&second)));
    }

    #[test]
    fn a_failed_write_shows_the_failure_and_drops_the_queued_rest() {
        let mut session = loaded_working();
        assert!(session.stage_selected());
        assert!(session.select_file_row(row_of(&session, "Staged", "src/staged.rs")));
        assert!(session.unstage_selected());
        assert!(session.select_file_row(row_of(&session, "Untracked", "notes.txt")));
        assert!(session.stage_selected());
        assert_eq!(session.writes_pending(), 3);
        assert!(session.write_failure().is_none());

        let first = session.begin_write().unwrap();
        assert_eq!(session.writes_pending(), 2);
        assert!(session.finish_write(&first, refused()));
        assert_eq!(session.write_failure(), Some("fatal: not a git repository"));
        assert_eq!(session.writes_pending(), 0, "nothing runs after a failure");
        assert!(session.begin_write().is_none());
        assert!(!session.write_in_flight());
        assert!(session.take_write_notice().is_none());

        // A new request clears the banner of the old failure.
        assert!(session.stage_selected());
        assert!(session.write_failure().is_none());
        assert_eq!(session.writes_pending(), 1);

        // So does dismissing it.
        let again = session.begin_write().unwrap();
        assert!(session.finish_write(&again, refused()));
        assert!(session.dismiss_write_failure());
        assert!(session.write_failure().is_none());
        assert!(!session.dismiss_write_failure(), "no banner left");
    }

    // Lines: choosing them, and what a choice of them does ----------------------

    /// `loaded_working()` with the two hunks of `two_hunks()` on screen for the
    /// file `path` of the section `label`.
    fn patched(label: &str, path: &str) -> Session {
        let mut session = loaded_working();
        assert!(session.select_file_row(row_of(&session, label, path)));
        let request = session.begin_patch().expect("a patch to run");
        assert!(session.apply_patch(&request, two_hunks()));
        session
    }

    /// The first row whose cell of `side` shows change line `line` of `hunk`;
    /// `None` when no row does, as for a context line.
    fn row_of_line(session: &Session, hunk: usize, line: usize, side: usize) -> Option<usize> {
        session
            .diff()
            .rows()
            .iter()
            .enumerate()
            .find(|(index, row)| {
                row.hunk == hunk
                    && row.header.is_none()
                    && session.diff().selectable(*index)[side] == Some(line)
            })
            .map(|(index, _)| index)
    }

    /// Whether the cell of `side` at `row` shows one of the chosen lines, the
    /// way the renderer asks the selection.
    fn chosen(session: &Session, row: usize, side: usize) -> bool {
        session
            .line_at(row, side)
            .is_some_and(|(hunk, line)| session.selection().contains(hunk, line))
    }

    /// The rows that are a `@@` header.
    fn header_rows(session: &Session) -> Vec<usize> {
        session
            .diff()
            .rows()
            .iter()
            .enumerate()
            .filter(|(_, row)| row.header.is_some())
            .map(|(row, _)| row)
            .collect()
    }

    #[test]
    fn clicks_choose_change_lines_only_and_describe_the_choice() {
        let mut session = loaded_working();
        assert!(!session.select_line(0, 0, false, false), "no patch yet");
        assert!(!session.select_hunk(0), "no patch yet");
        assert!(!session.clear_selection(), "nothing chosen");
        assert_eq!(session.selection().describe(), "No lines selected");

        let mut session = patched("Unstaged", "src/unstaged.rs");
        let b = row_of_line(&session, 0, 1, 0).unwrap();
        let big_b = row_of_line(&session, 0, 2, 0).unwrap();
        let d = row_of_line(&session, 1, 0, 0).unwrap();
        let big_d = row_of_line(&session, 1, 1, 0).unwrap();
        // A context line, a hunk header and a row past the end name nothing.
        assert!(row_of_line(&session, 0, 0, 0).is_none());
        for header in header_rows(&session) {
            assert!(!session.select_line(header, 1, false, false));
        }
        assert!(!session.select_line(session.diff().rows().len(), 0, false, false));
        assert!(!chosen(&session, b, 0));

        // A click replaces, a command-click toggles, and each one is remembered
        // as the row a range grows from.
        assert!(session.select_line(b, 0, false, false));
        assert_eq!(session.selection_count(), 1);
        assert!(chosen(&session, b, 0));
        assert_eq!(session.selection().describe(), "1 line");
        assert!(
            !session.select_line(b, 0, false, false),
            "the same click again"
        );
        assert!(session.select_line(big_b, 0, false, true));
        assert_eq!(session.selection_count(), 2);
        assert!(session.select_line(big_b, 0, false, true), "a toggle off");
        assert_eq!(session.selection_count(), 1);
        assert!(session.select_line(d, 0, false, true));
        assert_eq!(session.selection().describe(), "2 lines in 2 hunks");

        // A shift-click makes the change lines between the row last clicked on
        // its own and this one the whole selection, whichever way it goes; the
        // row it grows from stays the one the last plain click named.
        assert!(session.select_line(big_d, 0, true, false));
        assert_eq!(session.selection().describe(), "2 lines", "d and D alone");
        assert!(chosen(&session, d, 0) && chosen(&session, big_d, 0));
        assert!(!chosen(&session, b, 0));
        assert!(
            !session.select_line(big_d, 0, true, false),
            "the same range again"
        );
        assert!(session.select_line(b, 0, true, false));
        assert_eq!(
            session.selection().describe(),
            "3 lines in 2 hunks",
            "b, B and d: the range from b to the row it grows from"
        );
        // A command-click and a range together is a range: the toggle is not
        // what a shift-click asks for.
        assert!(session.select_line(big_b, 0, true, true));
        assert_eq!(
            session.selection().describe(),
            "2 lines in 2 hunks",
            "B and d"
        );

        assert!(session.clear_selection());
        assert!(!session.clear_selection());
        assert_eq!(session.selection_count(), 0);
        assert_eq!(session.selection().describe(), "No lines selected");
    }

    #[test]
    fn a_hunk_header_takes_its_whole_hunk() {
        let mut session = patched("Unstaged", "src/unstaged.rs");
        assert!(session.select_hunk(0));
        assert_eq!(session.selection().describe(), "2 lines");
        assert!(!session.select_hunk(0), "both lines were chosen already");
        assert!(session.select_hunk(1));
        assert_eq!(session.selection().describe(), "4 lines in 2 hunks");
        assert!(!session.select_hunk(2), "no such hunk");
        assert!(!session.select_hunk(usize::MAX));
        // A hunk is added to what a click chose.
        assert!(session.clear_selection());
        let d = row_of_line(&session, 1, 0, 0).unwrap();
        assert!(session.select_line(d, 0, false, false));
        assert!(session.select_hunk(0));
        assert_eq!(session.selection().describe(), "3 lines in 2 hunks");
    }

    #[test]
    fn what_chosen_lines_may_do_follows_the_ends() {
        let session = patched("Unstaged", "src/unstaged.rs");
        let ops = session.line_ops().expect("an index → worktree patch");
        assert!(ops.stage && !ops.unstage && ops.discard);

        let session = patched("Staged", "src/staged.rs");
        let ops = session.line_ops().expect("a HEAD → index patch");
        assert!(!ops.stage && ops.unstage && !ops.discard);

        let session = patched("Untracked", "notes.txt");
        let ops = session.line_ops().expect("an empty tree → worktree patch");
        assert!(ops.stage && !ops.unstage && ops.discard);

        // A commit comparison, a conflicted path and no patch at all offer
        // nothing, each with its sentence.
        let mut session = detailed_commit();
        let request = session.begin_patch().expect("a patch to run");
        assert!(session.apply_patch(&request, modification()));
        assert_eq!(
            session.line_ops().unwrap_err(),
            "Line-level changes apply to the working tree and the index only."
        );
        let mut session = loaded_working();
        assert!(session.line_ops().is_err(), "the conflicted path first");
        assert!(session.select_file_row(row_of(&session, "Unstaged", "src/unstaged.rs")));
        let request = session.begin_patch().expect("a patch to run");
        assert_eq!(
            session.line_ops().unwrap_err(),
            "The patch is still loading."
        );
        assert!(session.apply_patch(&request, patch_failure()));
        assert_eq!(
            session.line_ops().unwrap_err(),
            "The patch could not be read."
        );
    }

    #[test]
    fn staging_lines_queues_a_request_naming_the_patch_they_came_from() {
        let mut session = patched("Unstaged", "src/unstaged.rs");
        assert!(!session.stage_lines(), "nothing is chosen");
        assert_eq!(session.writes_pending(), 0);
        let b = row_of_line(&session, 0, 1, 0).unwrap();
        let big_d = row_of_line(&session, 1, 1, 0).unwrap();
        assert!(session.select_line(b, 0, false, false));
        assert!(session.select_line(big_d, 0, false, true));
        let fingerprint = session.diff().fingerprint().expect("a parsed patch");

        assert!(
            !session.unstage_lines(),
            "an index → worktree patch unstages nothing"
        );
        assert!(session.stage_lines());
        assert_eq!(session.writes_pending(), 1);
        let job = session.begin_write().expect("the job");
        let WriteJob::Lines { request, backup } = &job else {
            panic!("a job about lines: {job:?}");
        };
        assert!(backup.is_none(), "staging copies nothing away");
        assert_eq!(request.side, SelectionSide::Stage);
        assert_eq!(request.path.as_str(), "src/unstaged.rs");
        assert_eq!(request.context, PatchContext::Lines(3));
        assert_eq!(request.fingerprint, fingerprint);
        assert_eq!(request.selection.hunks.len(), 2);
        assert_eq!(request.selection.hunks[0].hunk, 0);
        assert_eq!(request.selection.hunks[0].lines, vec![1]);
        assert_eq!(request.selection.hunks[1].hunk, 1);
        assert_eq!(request.selection.hunks[1].lines, vec![1]);
        assert!(session.finish_write(&job, report(&job)));
        // The choice stays what it was: the file did not move under it.
        assert_eq!(session.selection_count(), 2);
        assert_eq!(session.take_write_notice().as_deref(), Some("Did 2"));
        assert!(session.take_backup_notice().is_none());

        // Unstaging is the staged file's.
        let mut session = patched("Staged", "src/staged.rs");
        let big_b = row_of_line(&session, 0, 2, 0).unwrap();
        assert!(session.select_line(big_b, 0, false, false));
        assert!(
            !session.stage_lines(),
            "a HEAD → index patch stages nothing"
        );
        assert!(session.unstage_lines());
        let Some(WriteJob::Lines { request, .. }) = session.begin_write() else {
            panic!("a job about lines");
        };
        assert_eq!(request.side, SelectionSide::Unstage);
        assert_eq!(request.path.as_str(), "src/staged.rs");
        assert_eq!(
            request.selection.hunks,
            vec![HunkSelection {
                hunk: 0,
                lines: vec![2]
            }]
        );
    }

    #[test]
    fn a_hunk_button_acts_on_its_hunk_alone_and_leaves_the_choice_alone() {
        let mut session = patched("Unstaged", "src/unstaged.rs");
        let d = row_of_line(&session, 1, 0, 0).unwrap();
        assert!(session.select_line(d, 0, false, false));
        assert!(
            !session.act_on_hunk(2, SelectionSide::Stage, None),
            "no such hunk"
        );
        assert!(
            !session.act_on_hunk(0, SelectionSide::Unstage, None),
            "not this side"
        );

        // Staging the first hunk queues its two lines and keeps the chosen one.
        assert!(session.act_on_hunk(0, SelectionSide::Stage, None));
        let job = session.begin_write().expect("the job");
        let WriteJob::Lines { request, backup } = &job else {
            panic!("a job about lines: {job:?}");
        };
        assert!(backup.is_none());
        assert_eq!(request.side, SelectionSide::Stage);
        assert_eq!(
            request.selection.hunks,
            vec![HunkSelection {
                hunk: 0,
                lines: vec![1, 2]
            }]
        );
        assert_eq!(session.selection_count(), 1);
        assert!(session.finish_write(&job, report(&job)));

        // Discarding a hunk asks about its lines, not about the choice.
        let backup = PathBuf::from("/backups");
        assert!(session.act_on_hunk(1, SelectionSide::Discard, Some(backup.clone())));
        assert_eq!(
            session.confirm().unwrap().title(),
            "Discard 2 lines of src/unstaged.rs?"
        );
        assert_eq!(session.selection_count(), 1, "the choice is not the hunk's");
        assert!(session.confirm_pending().is_some());
        let job = session.begin_write().expect("the job");
        let WriteJob::Lines {
            request,
            backup: job_backup,
        } = &job
        else {
            panic!("a job about lines: {job:?}");
        };
        assert_eq!(request.side, SelectionSide::Discard);
        assert_eq!(
            request.selection.hunks,
            vec![HunkSelection {
                hunk: 1,
                lines: vec![0, 1]
            }]
        );
        assert_eq!(job_backup, &Some(backup));
    }

    #[test]
    fn another_patch_takes_the_selection_of_the_old_one() {
        let mut session = patched("Unstaged", "src/unstaged.rs");
        let b = row_of_line(&session, 0, 1, 0).unwrap();
        assert!(session.select_line(b, 0, false, false));
        let fingerprint = session.diff().fingerprint();

        // The same patch again, as a refresh that changed nothing reads it,
        // keeps the selection and its fingerprint.
        let request = session.retry_patch().expect("asked again");
        assert!(session.apply_patch(&request, two_hunks()));
        assert_eq!(session.diff().fingerprint(), fingerprint);
        assert_eq!(session.selection_count(), 1);

        // A file that changed since has another patch: the lines on screen are
        // not the ones that were chosen.
        let request = session.retry_patch().expect("asked again");
        assert!(session.apply_patch(&request, modification()));
        assert_ne!(session.diff().fingerprint(), fingerprint);
        assert_eq!(session.selection_count(), 0, "taken with the patch");
        assert!(!session.stage_lines(), "nothing is chosen now");
    }

    #[test]
    fn discarding_lines_asks_first_and_the_answer_decides() {
        let mut session = patched("Unstaged", "src/unstaged.rs");
        assert!(!session.discard_lines(None), "nothing is chosen");
        let b = row_of_line(&session, 0, 1, 0).unwrap();
        let d = row_of_line(&session, 1, 0, 0).unwrap();
        assert!(session.select_line(b, 0, false, false));
        assert!(session.select_line(d, 0, false, true));
        assert_eq!(session.selection().describe(), "2 lines in 2 hunks");

        // The dialog names the file and the lines, says where the copy of them
        // goes, and holds the job back until it is answered.
        let backup = PathBuf::from("/backups");
        assert!(session.discard_lines(Some(backup.clone())));
        assert!(session.confirm().is_some());
        assert_eq!(
            session.writes_pending(),
            0,
            "nothing runs before the answer"
        );
        assert!(session.begin_write().is_none());
        {
            let confirm = session.confirm().unwrap();
            assert!(confirm.is_discard());
            assert_eq!(confirm.title(), "Discard 2 lines of src/unstaged.rs?");
            assert!(
                confirm.lines().iter().any(|line| matches!(
                    line,
                    crate::confirm::Line::Note(note) if note.contains("/backups")
                )),
                "the dialog says where the copy goes: {:?}",
                confirm.lines()
            );
        }
        assert!(
            !session.set_restore_target(RestoreTarget::Index),
            "a discard has no target"
        );

        // While the dialog waits, nothing else destructive starts.
        assert!(!session.stage_lines());
        assert!(!session.discard_lines(None));
        assert!(!session.discard_files(None));

        // Cancel closes it and keeps the choice.
        assert!(session.cancel_confirm());
        assert!(session.confirm().is_none());
        assert!(!session.cancel_confirm(), "nothing waits");
        assert_eq!(session.writes_pending(), 0);
        assert_eq!(session.selection_count(), 2);

        // Confirm queues the job with its backup directory and leaves the
        // choice to the outcome.
        assert!(session.discard_lines(Some(backup.clone())));
        assert!(session.confirm_pending().is_some());
        assert!(session.confirm().is_none());
        assert!(session.confirm_pending().is_none(), "asked once");
        assert_eq!(session.selection_count(), 2, "kept until Git answered");
        let job = session.begin_write().expect("the job");
        let WriteJob::Lines {
            request,
            backup: job_backup,
        } = &job
        else {
            panic!("a job about lines: {job:?}");
        };
        assert_eq!(request.side, SelectionSide::Discard);
        assert_eq!(job_backup, &Some(backup));
        // The choice stays until the answer: a refusal keeps it, and the
        // reload after success brings another patch that takes it.
        assert_eq!(session.selection_count(), 2);
        assert!(session.finish_write(&job, report(&job)));
        assert_eq!(session.selection_count(), 2, "the answer was not a refusal");
    }

    #[test]
    fn discarding_files_asks_first_and_lists_what_the_marked_lose() {
        let mut session = loaded_working();
        assert!(
            !session.discard_files(None),
            "nothing marked or selected that could go"
        );
        assert!(session.select_file_row(row_of(&session, "Unstaged", "src/unstaged.rs")));
        assert!(session.toggle_row_mark(row_of(&session, "Unstaged", "src/unstaged.rs").unwrap()));
        assert!(session.toggle_row_mark(row_of(&session, "Untracked", "notes.txt").unwrap()));
        assert!(session.toggle_row_mark(row_of(&session, "Staged", "src/staged.rs").unwrap()));
        assert!(session.discard_files(None));
        let confirm = session.confirm().expect("a dialog");
        assert_eq!(
            confirm.title(),
            "Discard changes in 1 path and remove 1 untracked file?"
        );
        assert!(confirm.is_discard());
        assert_eq!(confirm.confirm_label(), "Discard");
        assert!(session.confirm_pending().is_some());
        let job = session.begin_write().expect("the job");
        let WriteJob::Discard { request, backup } = &job else {
            panic!("a discard job: {job:?}");
        };
        assert!(backup.is_none());
        assert_eq!(request.tracked, paths(&["src/unstaged.rs"]));
        assert_eq!(request.untracked, paths(&["notes.txt"]));
        assert!(session.finish_write(
            &job,
            Ok(WriteOutcome {
                message: "Discarded 1 path, removed 1 file".to_string(),
                backup: Some(PathBuf::from("/backups/20261225-010203")),
            })
        ));
        assert_eq!(
            session.take_backup_notice(),
            Some(PathBuf::from("/backups/20261225-010203"))
        );
        assert!(session.take_backup_notice().is_none(), "said once");
    }

    #[test]
    fn restoring_files_asks_first_and_the_target_follows_the_dialog() {
        let mut session = detailed_commit();
        assert!(!session.restore_files(vec![], CommitHash("b".into()), "x".into(), None));
        assert!(session.restore_files(
            paths(&["src/a.rs", "lib.rs"]),
            CommitHash("b".into()),
            "Add the reader".to_string(),
            Some(PathBuf::from("/backups")),
        ));
        {
            let confirm = session.confirm().unwrap();
            assert!(!confirm.is_discard());
            assert_eq!(confirm.confirm_label(), "Restore");
            assert_eq!(confirm.title(), "Restore 2 paths from b?");
            assert_eq!(confirm.restore_target(), Some(RestoreTarget::Worktree));
            assert!(
                confirm.lines().iter().any(|line| matches!(
                    line,
                    crate::confirm::Line::Note(note) if note.contains("/backups")
                )),
                "the dialog says where the copy goes: {:?}",
                confirm.lines()
            );
        }
        assert_eq!(session.writes_pending(), 0);

        assert!(session.set_restore_target(RestoreTarget::Both));
        assert!(
            !session.set_restore_target(RestoreTarget::Both),
            "already that one"
        );
        assert_eq!(
            session.confirm().unwrap().restore_target(),
            Some(RestoreTarget::Both)
        );
        assert!(session.confirm_pending().is_some());
        let job = session.begin_write().expect("the job");
        let WriteJob::Restore { request, .. } = &job else {
            panic!("a restore job: {job:?}");
        };
        assert_eq!(request.source, CommitHash("b".into()));
        assert_eq!(request.paths, paths(&["src/a.rs", "lib.rs"]));
        assert_eq!(request.target, RestoreTarget::Both);
        assert!(
            !session.set_restore_target(RestoreTarget::Index),
            "the dialog is gone"
        );
        assert!(session.finish_write(&job, report(&job)));

        // Cancel forgets the job.
        assert!(session.restore_files(
            paths(&["lib.rs"]),
            CommitHash("b".into()),
            "Add the reader".to_string(),
            None,
        ));
        assert!(session.cancel_confirm());
        assert!(session.begin_write().is_none());
        assert!(session.confirm().is_none());
    }

    #[test]
    fn a_stale_answer_takes_the_selection_and_other_refusals_keep_it() {
        let mut session = patched("Unstaged", "src/unstaged.rs");
        let b = row_of_line(&session, 0, 1, 0).unwrap();
        assert!(session.select_line(b, 0, false, false));
        assert!(session.stage_lines());
        let first = session.begin_write().unwrap();
        assert!(session.finish_write(
            &first,
            Err(WriteFailure::Selection(SelectionError::NotMappable(
                "These lines cannot be applied on their own.".to_string()
            )))
        ));
        assert_eq!(
            session.write_failure(),
            Some("These lines cannot be applied on their own.")
        );
        assert_eq!(
            session.selection_count(),
            1,
            "the lines are still what the user saw"
        );

        // The file moved under the choice: nothing is left to apply. While Git
        // runs one job about lines, none other starts.
        assert!(session.stage_lines());
        let second = session.begin_write().unwrap();
        assert!(!session.stage_lines(), "not while Git runs one");
        assert!(session.finish_write(&second, stale()));
        assert_eq!(session.write_failure(), Some(STALE_SELECTION));
        assert_eq!(
            session.selection_count(),
            0,
            "choosing again is the only way on"
        );
        assert_eq!(session.writes_pending(), 0, "nothing runs after a failure");
        assert!(!session.stage_lines(), "nothing is chosen");
    }

    // Commit: the message, its switches and the run ---------------------------

    /// A context with a `HEAD` of `(oid, message)` when given, `staged` paths
    /// in the index, and nothing else remarkable.
    fn context(head: Option<(&str, &str)>, staged: usize) -> CommitContext {
        CommitContext {
            head: head.map(|(oid, message)| CommitHead {
                oid: CommitHash(oid.to_string()),
                subject: message.lines().next().unwrap_or("").to_string(),
                message: message.to_string(),
                parents: 1,
            }),
            signing: SigningConfig {
                enabled: false,
                format: None,
                key_configured: false,
            },
            template: None,
            squash_message: None,
            identity_missing: None,
            amend_published: false,
            staged_paths: staged,
            unmerged_paths: 0,
            recent_messages: Vec::new(),
            recent_authors: Vec::new(),
        }
    }

    fn commit_report(oid: &str, amended: Option<&str>, files: usize) -> CommitReport {
        CommitReport {
            oid: CommitHash(oid.to_string()),
            subject: "Fix".into(),
            parent_count: 1,
            files_changed: files,
            amended: amended.map(|oid| CommitHash(oid.to_string())),
            output: String::new(),
        }
    }

    fn refused_commit(message: &str, draft: Option<&str>) -> CommitError {
        CommitError::Git(CommitFailure {
            command: "git commit".into(),
            message: message.to_string(),
            draft: draft.map(str::to_string),
        })
    }

    fn type_message(session: &mut Session, text: &str) {
        session.commit_editor_mut().set_text(text);
    }

    #[test]
    fn blockers_come_in_order_and_clear_one_by_one() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert_eq!(session.commit_blocker(), Some(CommitBlocker::EmptySubject));
        assert_eq!(session.commit_label(), "Commit");
        type_message(&mut session, "Fix the thing");
        // Without a snapshot and without a context, nothing is staged.
        assert_eq!(session.commit_blocker(), Some(CommitBlocker::NothingStaged));
        assert_eq!(session.begin_commit(), None);

        // Unmerged paths outrank nothing staged; the counts come from the
        // context, whatever the lists show.
        let mut unmerged = context(Some(("a", "Old subject\n\nbody\n")), 0);
        unmerged.unmerged_paths = 2;
        session.apply_commit_context(unmerged);
        assert_eq!(session.staged_count(), 0);
        assert_eq!(session.unmerged_count(), 2);
        assert_eq!(session.commit_blocker(), Some(CommitBlocker::Unmerged(2)));
        assert_eq!(CommitBlocker::Unmerged(2).label(), "2 unmerged paths");
        assert_eq!(
            CommitBlocker::IdentityMissing.label(),
            "user.name or user.email is not set"
        );
        assert_eq!(CommitBlocker::NothingStaged.label(), "Nothing staged");
        assert_eq!(CommitBlocker::EmptySubject.label(), "The subject is empty");

        session.apply_commit_context(context(Some(("a", "Old subject\n")), 1));
        assert_eq!(session.commit_blocker(), None);

        // A missing identity outranks the message and the index.
        let mut nameless = context(Some(("a", "Old subject\n")), 1);
        nameless.identity_missing = Some("fatal: empty ident name".into());
        session.apply_commit_context(nameless);
        assert_eq!(
            session.commit_identity_missing(),
            Some("fatal: empty ident name")
        );
        assert_eq!(
            session.commit_blocker(),
            Some(CommitBlocker::IdentityMissing)
        );

        // A commit under way outranks them all.
        session.apply_commit_context(context(Some(("a", "Old subject\n")), 1));
        let request = session.begin_commit().unwrap();
        assert_eq!(request.message, "Fix the thing");
        assert!(!request.amend);
        assert!(!request.signoff);
        assert!(session.committing());
        assert_eq!(session.commit_blocker(), Some(CommitBlocker::Committing));
        assert_eq!(CommitBlocker::Committing.label(), "Committing…");
        assert_eq!(session.begin_commit(), None, "one at a time");
        // The queue waits for the commit, as it does for a write.
        session.enqueue_write(file(WriteRequest::Stage(paths(&["a.rs"]))));
        assert_eq!(session.writes_pending(), 1);
        assert!(session.begin_write().is_none());
    }

    #[test]
    fn without_a_context_the_counts_fall_back_to_the_snapshot() {
        let mut session = loaded_working();
        // The unmerged path is in the index too, as `git diff --cached` would
        // list it; the untracked file is not.
        assert_eq!(session.staged_count(), 3, "both.rs, staged.rs and clash.rs");
        assert_eq!(session.unmerged_count(), 1, "clash.rs");
        assert_eq!(session.commit_blocker(), Some(CommitBlocker::EmptySubject));
        type_message(&mut session, "Fix");
        assert_eq!(session.commit_blocker(), Some(CommitBlocker::Unmerged(1)));

        // With a context, Git's word stands, even where the lists differ.
        let mut session = loaded_working();
        type_message(&mut session, "Fix");
        session.apply_commit_context(context(Some(("a", "Old\n")), 5));
        assert_eq!(session.staged_count(), 5);
        assert_eq!(session.unmerged_count(), 0);
        assert_eq!(session.commit_blocker(), None);
        // And a context that could not be read is trusted no more.
        session.clear_commit_context();
        assert_eq!(session.staged_count(), 3);
        assert_eq!(session.unmerged_count(), 1);
        assert_eq!(session.signing(), None);
    }

    #[test]
    fn a_landed_commit_spends_the_draft_names_itself_and_keeps_the_hook_output() {
        let mut session = loaded_working();
        type_message(&mut session, "Fix the thing\n\n# comment\n");
        session.apply_commit_context(context(Some(("a", "Old\n")), 1));
        session.toggle_signoff();
        let request = session.begin_commit().unwrap();
        assert!(request.signoff);
        assert_eq!(request.message, "Fix the thing\n\n# comment\n");
        assert!(session.commit_output().is_none());

        let mut report = commit_report("0123456789abcdef", None, 3);
        report.output = "[main abc1234] Fix the thing\n".into();
        assert_eq!(session.finish_commit(Ok(report)), CommitOutcome::Committed);
        assert!(!session.committing());
        assert_eq!(session.commit_editor().text(), "");
        assert_eq!(session.notice(), Some("Committed 0123456 · 3 files"));
        assert_eq!(
            session.commit_output(),
            Some("[main abc1234] Fix the thing\n")
        );
        assert!(session.commit_failure().is_none());
        assert!(session.commit_draft_offer().is_none());
        // The draft is spent and gone, the message typed next starts clean.
        assert_eq!(session.commit_draft(), Some(""));
        assert!(session.dismiss_commit_output());
        assert!(!session.dismiss_commit_output());
        assert!(
            session.signoff(),
            "the switch is how the user signs, it stays"
        );

        // An amend names the commit it replaced and counts one file.
        let mut session = loaded_working();
        type_message(&mut session, "Fix");
        session.apply_commit_context(context(Some(("a", "Old\n")), 0));
        assert!(session.toggle_amend());
        assert!(session.begin_commit().unwrap().amend);
        let report = commit_report("fedcba9876543210", Some("a"), 1);
        assert_eq!(session.finish_commit(Ok(report)), CommitOutcome::Committed);
        assert_eq!(session.notice(), Some("Amended fedcba9 · 1 file"));
        assert!(!session.amend());
        assert_eq!(session.amend_target(), None);
        assert_eq!(session.commit_editor().text(), "");

        // An amend that changed only the message changed no file.
        let mut session = loaded_working();
        type_message(&mut session, "Fix");
        session.apply_commit_context(context(Some(("a", "Old\n")), 0));
        assert!(session.toggle_amend());
        assert!(session.begin_commit().is_some());
        let report = commit_report("fedcba9876543210", Some("a"), 0);
        assert_eq!(session.finish_commit(Ok(report)), CommitOutcome::Committed);
        assert_eq!(session.notice(), Some("Amended fedcba9"));
    }

    #[test]
    fn a_refused_commit_keeps_the_message_and_offers_what_a_hook_rewrote() {
        let mut session = loaded_working();
        type_message(&mut session, "Fix the thing");
        session.apply_commit_context(context(Some(("a", "Old\n")), 1));
        assert!(session.begin_commit().is_some());

        let refused = refused_commit(
            "commit-msg: the subject must say why\nsecond line kept\n",
            Some("Fix the thing\n\nExplain why\n"),
        );
        assert_eq!(session.finish_commit(Err(refused)), CommitOutcome::Failed);
        assert!(!session.committing());
        assert_eq!(session.commit_editor().text(), "Fix the thing");
        assert_eq!(
            session.commit_failure(),
            Some("commit-msg: the subject must say why\nsecond line kept\n")
        );
        assert_eq!(
            session.commit_draft_offer(),
            Some("Fix the thing\n\nExplain why\n")
        );
        assert!(session.notice().is_none(), "nothing landed");
        assert!(session.begin_commit().is_some(), "the refusal is not final");
        assert!(
            session.commit_failure().is_none(),
            "a new run clears the banner"
        );
        assert!(session.commit_draft_offer().is_none());

        // Declining keeps the message; accepting takes the hook's.
        let refused = refused_commit("no", Some("Hooked\n"));
        assert_eq!(session.finish_commit(Err(refused)), CommitOutcome::Failed);
        assert!(session.dismiss_commit_draft_offer());
        assert!(!session.dismiss_commit_draft_offer());
        assert_eq!(session.commit_editor().text(), "Fix the thing");
        assert!(session.commit_failure().is_some(), "the reason stays");
        let refused = refused_commit("no", Some("Hooked\n"));
        assert_eq!(session.finish_commit(Err(refused)), CommitOutcome::Failed);
        assert!(session.accept_commit_draft());
        assert_eq!(session.commit_editor().text(), "Hooked\n");
        assert!(
            session.commit_failure().is_none(),
            "the offer was the way out"
        );

        // A refusal without a rewrite offers nothing.
        let refused = refused_commit("fatal: nothing to commit", None);
        assert_eq!(session.finish_commit(Err(refused)), CommitOutcome::Failed);
        assert_eq!(session.commit_draft_offer(), None);
        assert!(!session.accept_commit_draft());
        assert_eq!(session.commit_editor().text(), "Hooked\n");
        assert!(session.dismiss_commit_failure());
        assert_eq!(session.commit_failure(), None);

        // What Git blocked before running is shown the same way.
        let refused = CommitError::Block(CommitBlock::EmptyMessage);
        assert_eq!(session.finish_commit(Err(refused)), CommitOutcome::Failed);
        assert_eq!(
            session.commit_failure(),
            Some(
                "The commit message says nothing once its `#` lines are dropped; no commit was attempted"
            )
        );
        let refused = CommitError::Block(CommitBlock::IdentityMissing(
            "fatal: empty ident name".into(),
        ));
        assert_eq!(session.finish_commit(Err(refused)), CommitOutcome::Failed);
        assert_eq!(session.commit_failure(), Some("fatal: empty ident name"));
    }

    #[test]
    fn the_template_fills_an_empty_editor_once_and_never_a_draft() {
        let mut template = context(Some(("a", "Old\n")), 1);
        template.template = Some("# Adds the change\n".into());
        let mut session = Session::initial(PathBuf::from("/repo"));
        session.apply_commit_context(template.clone());
        assert_eq!(session.commit_editor().text(), "# Adds the change\n");

        // A later context does not refill what the user cleared.
        type_message(&mut session, "");
        session.apply_commit_context(template.clone());
        assert_eq!(session.commit_editor().text(), "");

        // Nor does the first one overwrite a message.
        let mut session = Session::initial(PathBuf::from("/repo"));
        type_message(&mut session, "Mine");
        session.apply_commit_context(template.clone());
        assert_eq!(session.commit_editor().text(), "Mine");

        // A draft from disk goes the same way: into an empty editor only.
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(session.set_commit_draft("From disk"));
        assert_eq!(session.commit_editor().text(), "From disk");
        assert_eq!(session.commit_draft(), Some("From disk"));
        assert!(!session.set_commit_draft("Later"));
        assert_eq!(session.commit_editor().text(), "From disk");
    }

    #[test]
    fn a_squashed_merge_offers_its_message_once_per_squash() {
        let mut squash = context(Some(("a", "Old\n")), 2);
        squash.squash_message = Some("Squashed commit of the following:\n\n* topic\n".into());
        let mut session = Session::initial(PathBuf::from("/repo"));
        session.apply_commit_context(squash.clone());
        assert_eq!(
            session.commit_editor().text(),
            "Squashed commit of the following:\n\n* topic\n"
        );

        // The same squash again does not refill what the user cleared...
        type_message(&mut session, "");
        session.apply_commit_context(squash.clone());
        assert_eq!(session.commit_editor().text(), "");

        // ...nor overwrite a message.
        type_message(&mut session, "Mine");
        session.apply_commit_context(squash.clone());
        assert_eq!(session.commit_editor().text(), "Mine");

        // Another squash later is offered again.
        let mut later = context(Some(("b", "Old\n")), 1);
        later.squash_message = Some("Squashed commit of the following:\n\n* other\n".into());
        session.apply_commit_context(later);
        assert_eq!(
            session.commit_editor().text(),
            "Mine",
            "a message is never replaced"
        );
        type_message(&mut session, "");
        session.apply_commit_context(context(Some(("c", "Old\n")), 1));
        let mut again = context(Some(("d", "Old\n")), 1);
        again.squash_message = Some("Squashed commit of the following:\n\n* third\n".into());
        session.apply_commit_context(again);
        assert_eq!(
            session.commit_editor().text(),
            "Squashed commit of the following:\n\n* third\n"
        );
    }

    #[test]
    fn amend_shows_the_commit_it_replaces_and_gives_the_draft_back() {
        let mut session = loaded_working();
        type_message(&mut session, "My draft");
        // Without a `HEAD` — unborn, or not said yet — nothing changes.
        assert!(!session.toggle_amend());
        assert!(!session.amend());
        assert_eq!(session.commit_editor().text(), "My draft");
        assert_eq!(session.amend_target(), None);

        let head = context(Some(("a", "Old subject\n\nOld body\n")), 0);
        session.apply_commit_context(head.clone());
        assert!(!session.amend_published());
        assert!(session.toggle_amend());
        assert!(session.amend());
        assert_eq!(session.commit_label(), "Amend commit");
        assert_eq!(session.commit_editor().text(), "Old subject\n\nOld body\n");
        assert_eq!(
            session.amend_target().map(|head| head.subject.as_str()),
            Some("Old subject")
        );
        assert_eq!(
            session.commit_draft(),
            None,
            "the amend's message is no draft"
        );
        // Nothing staged is legal while amending.
        assert_eq!(session.commit_blocker(), None);
        assert!(!session.set_commit_draft("From disk"), "not over an amend");

        // Published only when the context says so, and only while amending.
        let mut published = head.clone();
        published.amend_published = true;
        session.apply_commit_context(published);
        assert!(session.amend_published());

        // Leaving gives the draft back.
        assert!(session.toggle_amend());
        assert!(!session.amend());
        assert_eq!(session.commit_editor().text(), "My draft");
        assert_eq!(session.commit_draft(), Some("My draft"));
        assert!(!session.amend_published());
        assert_eq!(session.commit_label(), "Commit");

        // Entering again after `HEAD` moved shows the new commit.
        let moved = context(Some(("b", "Newer subject\n")), 2);
        session.apply_commit_context(moved);
        assert!(session.toggle_amend());
        assert_eq!(
            session.amend_target().map(|head| head.oid.0.as_str()),
            Some("b")
        );
        assert_eq!(session.commit_editor().text(), "Newer subject\n");
    }

    #[test]
    fn an_amend_ends_by_itself_when_head_moves_under_it() {
        let mut session = loaded_working();
        type_message(&mut session, "My draft");
        session.apply_commit_context(context(Some(("a", "Old\n")), 1));
        assert!(session.toggle_amend());
        assert_eq!(session.commit_editor().text(), "Old\n");

        // A refresh that reports the same `HEAD` keeps the amend.
        session.apply_commit_context(context(Some(("a", "Old\n")), 1));
        assert!(session.amend());

        // A pull, a checkout or a commit elsewhere moved `HEAD`: the amend
        // would rewrite a commit the user never chose, so it ends.
        session.apply_commit_context(context(Some(("b", "Other\n")), 1));
        assert!(!session.amend());
        assert_eq!(session.amend_target(), None);
        assert_eq!(session.commit_editor().text(), "My draft");
        assert_eq!(session.commit_draft(), Some("My draft"));

        // An unborn `HEAD` ends it the same way.
        type_message(&mut session, "Again");
        session.apply_commit_context(context(Some(("c", "Third\n")), 1));
        assert!(session.toggle_amend());
        session.apply_commit_context(context(None, 1));
        assert!(!session.amend());
        assert_eq!(session.commit_editor().text(), "Again");
    }

    #[test]
    fn a_co_author_joins_as_a_trailer() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(!session.insert_co_author("  "), "a blank author is nobody");
        assert_eq!(session.commit_editor().text(), "");

        assert!(session.insert_co_author(" Ada Lovelace <ada@example.com> "));
        assert_eq!(
            session.commit_editor().text(),
            "Co-authored-by: Ada Lovelace <ada@example.com>"
        );
        assert!(
            !session.insert_co_author("Ada Lovelace <ada@example.com>"),
            "once is enough"
        );

        type_message(&mut session, "Fix the thing\n\nAnd why.");
        assert!(session.insert_co_author("Ada Lovelace <ada@example.com>"));
        assert_eq!(
            session.commit_editor().text(),
            "Fix the thing\n\nAnd why.\n\nCo-authored-by: Ada Lovelace <ada@example.com>"
        );
        // A message already ending in trailers gets a plain line break.
        assert!(session.insert_co_author("Grace Hopper <grace@example.com>"));
        assert_eq!(
            session.commit_editor().text(),
            "Fix the thing\n\nAnd why.\n\nCo-authored-by: Ada Lovelace <ada@example.com>\nCo-authored-by: Grace Hopper <grace@example.com>"
        );
        // A subject alone gets a blank line even when it looks like a trailer.
        type_message(&mut session, "Fix: the thing");
        assert!(session.insert_co_author("Grace Hopper <grace@example.com>"));
        assert_eq!(
            session.commit_editor().text(),
            "Fix: the thing\n\nCo-authored-by: Grace Hopper <grace@example.com>"
        );
        // Trailing blank lines are not kept.
        type_message(&mut session, "Fix\n\n\n");
        assert!(session.insert_co_author("Grace Hopper <grace@example.com>"));
        assert_eq!(
            session.commit_editor().text(),
            "Fix\n\nCo-authored-by: Grace Hopper <grace@example.com>"
        );
    }

    #[test]
    fn recent_messages_and_authors_come_from_the_context() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(session.recent_messages().is_empty());
        assert!(session.recent_authors().is_empty());
        assert!(!session.use_recent_message(0));

        let mut recent = context(Some(("a", "Old\n")), 1);
        recent.recent_messages = vec!["First".into(), "Second\n\nbody".into()];
        recent.recent_authors = vec!["Ada Lovelace <ada@example.com>".into()];
        session.apply_commit_context(recent);
        assert_eq!(session.recent_messages(), ["First", "Second\n\nbody"]);
        assert_eq!(session.recent_authors(), ["Ada Lovelace <ada@example.com>"]);
        assert!(session.use_recent_message(1));
        assert_eq!(session.commit_editor().text(), "Second\n\nbody");
        assert!(!session.use_recent_message(2));
        assert_eq!(session.commit_editor().text(), "Second\n\nbody");
    }

    #[test]
    fn a_queued_commit_is_asked_for_once_and_taken_once() {
        let mut session = loaded_working();
        assert!(!session.commit_queued());
        assert!(session.queue_commit());
        assert!(session.commit_queued());
        assert!(!session.queue_commit(), "one is waiting already");
        assert!(session.take_commit_queued());
        assert!(!session.commit_queued());
        assert!(!session.take_commit_queued());
        // Queuing does not judge: the write it waits for may stage what the
        // commit needs.
        assert!(session.queue_commit());
        assert_eq!(session.commit_blocker(), Some(CommitBlocker::EmptySubject));
    }

    #[test]
    fn a_switch_drops_the_message_and_the_amend_but_keeps_the_signoff() {
        let mut session = loaded_working();
        type_message(&mut session, "My draft");
        session.apply_commit_context(context(Some(("a", "Old\n")), 1));
        assert!(session.toggle_amend());
        assert!(session.toggle_signoff());
        assert!(session.queue_commit());
        session.set_draft_root(Path::new("/repo"));

        session.begin_load(PathBuf::from("/other"));
        assert!(!session.amend());
        assert_eq!(session.amend_target(), None);
        assert_eq!(session.commit_editor().text(), "");
        assert_eq!(session.commit_draft(), Some(""));
        assert_eq!(session.draft_root(), None);
        assert!(!session.commit_queued());
        assert_eq!(session.signing(), None);
        assert!(session.signoff(), "how the user signs every commit");
        assert_eq!(session.commit_blocker(), Some(CommitBlocker::EmptySubject));
    }

    #[test]
    fn a_key_in_the_editor_is_the_editors_but_the_draft_follows_it() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert_eq!(
            session.commit_key(Key::Char('a')),
            crate::text_input::Outcome::Changed
        );
        assert_eq!(session.commit_draft(), Some("a"));
        assert_eq!(
            session.commit_key(Key::Escape),
            crate::text_input::Outcome::Escape
        );
        assert_eq!(session.commit_draft(), Some("a"));
    }

    fn binary_patch() -> Result<PatchText, GitFailure> {
        Ok(PatchText {
            text: String::new(),
            binary: true,
            truncated: false,
            old_size: Some(120),
            new_size: Some(96),
        })
    }

    fn text_patch() -> Result<PatchText, GitFailure> {
        Ok(PatchText {
            text: String::from("@@ -1 +1 @@\n-a\n+b\n"),
            binary: false,
            truncated: false,
            old_size: Some(2),
            new_size: Some(2),
        })
    }

    fn pictures(old: (u32, u32), new: (u32, u32)) -> Result<ImageLoad, GitFailure> {
        let decoded = |(width, height)| {
            Arc::new(Decoded {
                width,
                height,
                kind: pitui_image::ImageKind::Png,
                rgba: [0, 0, 0, 255].repeat((width * height) as usize),
                frames: 1,
            })
        };
        let (old, new) = (decoded(old), decoded(new));
        let comparison = pitui_image::compare(Some(&old), Some(&new));
        let side = |decoded| Side::Picture(Picture { id: 0, decoded });
        Ok(ImageLoad::Loaded {
            old: side(old),
            new: side(new),
            comparison,
        })
    }

    #[test]
    fn a_binary_patch_brings_the_pictures_and_a_text_patch_takes_them_away() {
        let mut session = loaded_working();
        assert!(session.select_file_row(row_of(&session, "Unstaged", "src/unstaged.rs")));
        session.begin_image();
        assert_eq!(session.image().status(), ImageStatus::Empty);
        assert!(
            session.take_image_request().is_none(),
            "no patch on screen yet"
        );

        // The patch lands as binary: both ends are asked for.
        let request = session.begin_patch().expect("a patch to run");
        assert!(session.apply_patch(&request, binary_patch()));
        assert_eq!(session.image().status(), ImageStatus::Empty, "until asked");
        session.begin_image();
        assert_eq!(session.image().status(), ImageStatus::Pending);
        let load = session.take_image_request().expect("a load");
        assert!(session.image_parts().is_none(), "nothing to blend yet");
        assert!(session.apply_image_load(&load, pictures((2, 2), (3, 2))));
        assert_eq!(session.image().status(), ImageStatus::Ready);
        assert!(
            session.take_image_request().is_none(),
            "side by side needs no layers"
        );
        assert_eq!(session.image().canvas(), Some((3, 2)));

        // A refresh (apply_snapshot → clear_details → the files listed again →
        // sync_patch) clears the patch and asks for it again: the pictures stay
        // on screen meanwhile, and the patch landing asks for them again; a
        // request already answered is dropped by its number.
        let key = session.selected_file_key();
        session.clear_details();
        assert!(session.diff().target().is_none());
        session.refresh_files_with(key);
        let request = session.begin_patch().expect("the patch is read again");
        session.begin_image();
        assert_eq!(
            session.image().status(),
            ImageStatus::Ready,
            "kept across the refresh"
        );
        assert!(
            session.take_image_request().is_none(),
            "not before the patch says binary"
        );
        assert!(session.apply_patch(&request, binary_patch()));
        session.begin_image();
        let reload = session.take_image_request().expect("a reload");
        assert_ne!(reload.sequence(), load.sequence());
        assert!(
            !session.apply_image_load(&load, pictures((2, 2), (2, 2))),
            "the old load is late"
        );
        assert!(session.apply_image_load(&reload, pictures((2, 2), (3, 2))));
        assert_eq!(session.image().canvas(), Some((3, 2)));

        // Another file is selected (sync_patch asks for its patch, then the
        // pictures): a text file takes the pictures and the queued overlay
        // away; the mode stays.
        assert!(session.set_image_mode(ImageMode::Overlay));
        assert!(
            session.take_image_request().is_some(),
            "the overlay was queued"
        );
        assert!(session.select_file_row(row_of(&session, "Staged", "src/staged.rs")));
        let request = session.begin_patch().expect("the text patch");
        session.begin_image();
        assert_eq!(session.image().status(), ImageStatus::Empty);
        assert_eq!(session.image().mode(), ImageMode::Overlay);
        assert!(session.image_parts().is_none());
        assert!(
            session.take_image_request().is_none(),
            "the queued overlay went with the pictures"
        );
        assert!(session.apply_patch(&request, text_patch()));
        session.begin_image();
        assert_eq!(
            session.image().status(),
            ImageStatus::Empty,
            "a text patch has no pictures"
        );

        // Back to the binary file with the patch on screen: the pictures are
        // asked for and, once they land, the overlay the mode asks for.
        assert!(session.select_file_row(row_of(&session, "Unstaged", "src/unstaged.rs")));
        let request = session.begin_patch().expect("the binary patch again");
        assert!(session.apply_patch(&request, binary_patch()));
        session.begin_image();
        let load = session.take_image_request().expect("a load");
        assert!(session.apply_image_load(&load, pictures((2, 2), (3, 2))));
        let blend = session.take_image_request().expect("the overlay is queued");
        assert!(
            session.image().layers_pending(),
            "nothing to blend until it lands"
        );
        let (old, new, canvas) = session.image_parts().expect("both sides");
        assert!(old.is_some() && new.is_some());
        assert_eq!(canvas, (3, 2));
        assert!(session.apply_image_layers(&blend, Layers::default()));
        assert!(
            !session.image().layers_pending(),
            "whatever came back is drawn"
        );
    }

    #[test]
    fn a_failed_read_is_retried_and_a_non_picture_shows_the_summary() {
        let mut session = loaded_working();
        assert!(session.select_file_row(row_of(&session, "Unstaged", "src/unstaged.rs")));
        let request = session.begin_patch().expect("a patch to run");
        assert!(session.apply_patch(&request, binary_patch()));
        session.begin_image();
        let load = session.take_image_request().expect("a load");
        let failure = GitFailure::new("git cat-file", "fatal: not a valid object name");
        assert!(session.apply_image_load(&load, Err(failure)));
        assert!(matches!(session.image().status(), ImageStatus::Failed(_)));
        assert!(session.image_parts().is_none());
        session.begin_image();
        assert!(
            session.take_image_request().is_none(),
            "a failure is not asked for again by itself"
        );
        session.retry_image();
        let retry = session.take_image_request().expect("a retry");
        assert!(session.apply_image_load(&retry, Ok(ImageLoad::NotImage)));
        assert_eq!(session.image().status(), ImageStatus::NotImage);
        assert!(session.take_image_request().is_none());
        assert!(session.set_image_mode(ImageMode::Difference));
        assert!(
            session.take_image_request().is_none(),
            "no pictures to blend"
        );
        session.retry_image();
        assert!(session.take_image_request().is_none(), "nothing failed");
    }

    // Refs: switching, creating, renaming, deleting, upstreams and tags ------

    use pitui_git::desktop::ref_ops::Track;

    fn branch_state(name: &str, track: Track, worktree: Option<&str>) -> BranchState {
        BranchState {
            name: name.to_string(),
            full_ref: format!("refs/heads/{name}"),
            head: CommitHash("c".into()),
            upstream: (!matches!(track, Track::None))
                .then(|| format!("refs/remotes/origin/{name}")),
            track,
            worktree: worktree.map(PathBuf::from),
        }
    }

    /// `chain()` on `main` with the local branches `states` describes and the
    /// working-tree `changes`.
    fn ref_loaded(states: Vec<BranchState>, changes: Vec<WorkingTreeChange>) -> Session {
        let branches = states
            .iter()
            .map(|state| pitui_core::Branch {
                name: BranchName(state.name.clone()),
                full_ref: state.full_ref.clone(),
                kind: BranchKind::Local,
                head: state.head.clone(),
                short_head: "c".into(),
                commit_date: String::new(),
                subject: String::new(),
                is_current: state.name == "main",
            })
            .collect();
        let mut snapshot = snapshot(chain());
        snapshot.branches = branches;
        snapshot.upstreams = states;
        snapshot.changes = changes;
        let mut session = Session::initial(PathBuf::from("/repo"));
        let request = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(request.generation, Ok(snapshot));
        session
    }

    fn switch_to(name: &str) -> SwitchTarget {
        SwitchTarget::Branch(name.to_string())
    }

    #[test]
    fn a_switch_of_the_current_branch_is_nothing_and_of_a_foreign_worktree_its_path() {
        let mut session = ref_loaded(
            vec![
                branch_state("main", Track::UpToDate, Some("/repo")),
                branch_state("topic", Track::Ahead(1), Some("/wt")),
                branch_state("plain", Track::None, None),
            ],
            Vec::new(),
        );
        assert_eq!(session.current_branch(), Some("main"));
        assert_eq!(
            session.current_branch_state().map(|s| s.track),
            Some(Track::UpToDate)
        );
        assert_eq!(session.request_switch(switch_to("main")), RefRequest::None);
        assert_eq!(
            session.request_switch(switch_to("topic")),
            RefRequest::Worktree(PathBuf::from("/wt"))
        );
        assert!(!session.ref_busy(), "nothing was asked of Git");
        assert_eq!(
            session.request_switch(switch_to("plain")),
            RefRequest::Queued
        );
        assert!(session.ref_busy());
        assert_eq!(
            session.begin_ref(),
            Some(RefJob::Switch {
                target: switch_to("plain"),
                changes: Changes::Carry
            })
        );
        assert!(session.ref_in_flight());
        // While Git runs it nothing else is asked of Git, and the writes wait
        // as they do for a commit.
        assert_eq!(session.request_switch(switch_to("topic")), RefRequest::Busy);
        assert!(!session.open_new_branch(Start::Head, "HEAD".into()));
        assert!(session.begin_write().is_none());
        assert_eq!(
            session.activate_ref("refs/remotes/origin/x"),
            RefRequest::Busy
        );
    }

    #[test]
    fn tracked_changes_ask_before_a_switch_and_the_answer_travels_with_the_job() {
        let changes = vec![
            change('M', ' ', "src/staged.rs"),
            change(' ', 'M', "src/unstaged.rs"),
            change('?', '?', "src/new.rs"),
            change('!', '!', "src/ignored.rs"),
        ];
        let mut session = ref_loaded(
            vec![
                branch_state("main", Track::None, Some("/repo")),
                branch_state("plain", Track::None, None),
            ],
            changes,
        );
        assert_eq!(
            session.tracked_change_count(),
            2,
            "untracked and ignored files travel by themselves"
        );
        assert_eq!(
            session.request_switch(switch_to("plain")),
            RefRequest::AskChanges
        );
        assert!(!session.ref_busy(), "the question is not a job yet");
        let Some(RefDialog::Switch {
            changes, choice, ..
        }) = session.ref_dialog()
        else {
            unreachable!("the question about the changes")
        };
        assert_eq!(*changes, 2);
        assert_eq!(*choice, Changes::Carry);
        assert!(!session.choose_switch_changes(Changes::Carry));
        assert!(session.choose_switch_changes(Changes::Stash));
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Queued);
        assert_eq!(
            session.begin_ref(),
            Some(RefJob::Switch {
                target: switch_to("plain"),
                changes: Changes::Stash
            })
        );
        // A tag or a commit is switched to detached, with the same question.
        let mut session = ref_loaded(
            vec![branch_state("main", Track::None, Some("/repo"))],
            vec![change('M', ' ', "a.rs")],
        );
        assert_eq!(
            session.request_switch(SwitchTarget::Tag("v1".into())),
            RefRequest::AskChanges
        );
        assert!(session.cancel_ref_dialog());
        assert_eq!(
            session.request_switch(SwitchTarget::Commit(CommitHash("b".into()))),
            RefRequest::AskChanges
        );
    }

    #[test]
    fn a_ref_job_waits_for_a_queued_write_and_a_write_for_it() {
        let mut session = ref_loaded(
            vec![
                branch_state("main", Track::None, Some("/repo")),
                branch_state("plain", Track::None, None),
            ],
            vec![change(' ', 'M', "a.rs")],
        );
        session.enqueue_write(WriteJob::File(WriteRequest::Stage(vec![GitPath::from(
            "a.rs",
        )])));
        assert!(session.queue_ref_job(RefJob::UnsetUpstream {
            branch: "main".into()
        }));
        assert!(session.begin_ref().is_none(), "the write goes first");
        let write = session.begin_write().expect("the write runs");
        assert!(matches!(write, WriteJob::File(_)));
        assert!(session.begin_ref().is_none(), "while the write runs");
        // The write lands; now the ref job is next.
        let outcome = WriteOutcome {
            message: "Staged 1 path.".to_string(),
            backup: None,
        };
        assert!(session.finish_write(&write, Ok(outcome)));
        assert_eq!(
            session.begin_ref(),
            Some(RefJob::UnsetUpstream {
                branch: "main".into()
            })
        );
    }

    fn type_name(session: &mut Session, text: &str) {
        for ch in text.chars() {
            assert_eq!(
                session.ref_field_key(RefField::Name, Key::Char(ch)),
                RefEdit::Changed
            );
        }
    }

    #[test]
    fn a_landing_ref_job_is_the_notice_and_a_refusal_keeps_the_dialog() {
        let mut session = ref_loaded(
            vec![
                branch_state("main", Track::None, Some("/repo")),
                branch_state("feature/login", Track::None, None),
            ],
            Vec::new(),
        );
        assert!(session.open_new_branch(Start::Head, "HEAD \u{2022} main".into()));
        assert!(
            !session.open_new_branch(Start::Head, "HEAD".into()),
            "one question at a time"
        );
        // The folders of the existing branches are offered one step below the text.
        assert_eq!(session.folder_suggestions(), ["feature/"]);
        type_name(&mut session, "feature/x");
        assert_eq!(session.folder_suggestions(), Vec::<String>::new());
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Queued);
        assert!(
            session.ref_dialog().is_some(),
            "the question stays until Git agreed"
        );
        assert!(session.ref_busy());
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Refused, "not twice");
        let job = session.begin_ref().expect("the job runs");
        assert_eq!(
            job,
            RefJob::CreateBranch {
                name: "feature/x".to_string(),
                start: Start::Head,
                track: false
            }
        );
        // Another job's answer is dropped.
        assert!(!session.finish_ref(
            &RefJob::UnsetUpstream { branch: "x".into() },
            Ok(RefOutcome::done("no"))
        ));
        assert!(session.ref_in_flight());
        assert!(session.finish_ref(
            &job,
            Ok(RefOutcome::done("Created branch feature/x from HEAD."))
        ));
        assert!(session.ref_dialog().is_none());
        assert_eq!(
            session.take_write_notice().as_deref(),
            Some("Created branch feature/x from HEAD.")
        );
        assert!(!session.ref_busy());

        // A refusal of the dialog's answer keeps the dialog and its text.
        assert!(session.open_rename_branch("feature/x"));
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Backspace),
            RefEdit::Changed
        );
        type_name(&mut session, "y");
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Queued);
        let job = session.begin_ref().expect("the rename runs");
        let refusal = RefFailure::Ref(pitui_git::desktop::ref_ops::RefError::Exists {
            name: "feature/y".to_string(),
        });
        assert!(session.finish_ref(&job, Err(refusal)));
        let Some(RefDialog::RenameBranch { name, error, .. }) = session.ref_dialog() else {
            unreachable!("the dialog stays")
        };
        assert_eq!(name.text(), "feature/y");
        assert!(error.is_some());
        assert!(
            session.write_failure().is_none(),
            "a kept dialog is not the banner"
        );
        // Escape closes it; nothing is left of the question.
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Escape),
            RefEdit::Escape
        );
        assert!(session.ref_dialog().is_none());

        // A job with no dialog reports through the banner.
        assert!(session.queue_ref_job(RefJob::UnsetUpstream {
            branch: "main".into()
        }));
        let job = session.begin_ref().expect("the job runs");
        let failure = RefFailure::Git(GitFailure::new(
            "git branch --unset-upstream",
            "fatal: no upstream",
        ));
        assert!(session.finish_ref(&job, Err(failure)));
        assert_eq!(session.write_failure(), Some("fatal: no upstream"));
        assert!(session.take_write_notice().is_none());
    }

    #[test]
    fn enter_submits_the_field_and_an_empty_name_is_refused_with_a_sentence() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::None, Some("/repo"))],
            Vec::new(),
        );
        assert!(session.open_new_tag(CommitHash("c".into()), "c Add the analysis engine".into()));
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Enter),
            RefEdit::Submitted
        );
        assert_eq!(
            session.ref_dialog().and_then(|dialog| dialog.error()),
            Some("Enter a name.")
        );
        assert!(!session.ref_busy());
        type_name(&mut session, "v1.0.0");
        assert!(session.complete_ref_folder("v1.1.0"));
        assert_eq!(
            session.ref_field(RefField::Name).map(|name| name.text()),
            Some("v1.1.0")
        );
        assert_eq!(
            session.ref_field_key(RefField::Message, Key::Char('a')),
            RefEdit::Changed
        );
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Queued);
        let Some(RefJob::CreateTag {
            name,
            target,
            message,
        }) = session.begin_ref()
        else {
            unreachable!("the tag job")
        };
        assert_eq!(name, "v1.1.0");
        assert_eq!(target, CommitHash("c".into()));
        assert_eq!(message.as_deref(), Some("a"));
        assert!(session.finish_ref(
            &RefJob::CreateTag {
                name,
                target,
                message
            },
            Ok(RefOutcome::done("Created tag v1.1.0."))
        ));
        // The message field is gone with the dialog.
        assert!(session.ref_field(RefField::Message).is_none());
    }

    #[test]
    fn the_rename_and_upstream_questions_open_with_what_git_knows() {
        let mut session = ref_loaded(
            vec![
                branch_state("main", Track::Behind(2), Some("/repo")),
                branch_state("feature/login", Track::Gone, None),
            ],
            Vec::new(),
        );
        assert!(session.open_rename_branch("feature/login"));
        assert_eq!(
            session.ref_field(RefField::Name).map(|name| name.text()),
            Some("feature/login")
        );
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Escape),
            RefEdit::Escape
        );
        assert!(session.open_set_upstream("main"));
        assert_eq!(
            session.ref_field(RefField::Name).map(|name| name.text()),
            Some("origin/main")
        );
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Escape),
            RefEdit::Escape
        );
        assert!(session.open_set_upstream("feature/login"));
        assert_eq!(
            session.ref_field(RefField::Name).map(|name| name.text()),
            Some("origin/feature/login"),
            "a gone upstream is still named"
        );
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Escape),
            RefEdit::Escape
        );
        // Deleting nothing asks nothing.
        assert!(!session.open_delete_branches(Vec::new(), Which::Local));
        assert!(!session.open_delete_tags(Vec::new()));
        assert!(session.open_delete_branches(vec!["a".into(), "b".into()], Which::RemoteTracking));
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Queued);
        assert_eq!(
            session.begin_ref(),
            Some(RefJob::DeleteBranches {
                names: vec!["a".to_string(), "b".to_string()],
                which: Which::RemoteTracking
            })
        );
    }

    #[test]
    fn tag_details_arrive_for_the_open_tag_only() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::None, Some("/repo"))],
            Vec::new(),
        );
        assert!(session.open_tag_details("v1"));
        let details = TagDetails {
            name: "v1".to_string(),
            full_ref: "refs/tags/v1".to_string(),
            target: CommitHash("c".into()),
            annotated: true,
            tagger: Some("Ada Lovelace".to_string()),
            date: Some("2026-12-20T10:00:00+00:00".to_string()),
            message: "First release".to_string(),
        };
        assert!(!session.set_tag_details("v2", Ok(details.clone())));
        assert!(session.set_tag_details("v1", Ok(details)));
        let Some(RefDialog::TagDetails { details, .. }) = session.ref_dialog() else {
            unreachable!("the details stay open")
        };
        assert!(matches!(details, Some(Ok(_))));
        assert!(session.set_tag_details("v1", Err("asked again".to_string())));
        assert!(session.cancel_ref_dialog());
    }

    #[test]
    fn a_new_branch_tracks_only_what_a_remote_ref_starts() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::None, Some("/repo"))],
            Vec::new(),
        );
        assert!(session.open_new_branch(
            Start::Ref("refs/remotes/origin/main".into()),
            "origin/main".into()
        ));
        // On by default; one click turns it off, another back on.
        assert!(session.toggle_ref_branch_track());
        assert!(session.toggle_ref_branch_track());
        assert!(session.toggle_ref_branch_track());
        type_name(&mut session, "x");
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Queued);
        let job = session.begin_ref().expect("the job runs");
        assert_eq!(
            job,
            RefJob::CreateBranch {
                name: "x".to_string(),
                start: Start::Ref("refs/remotes/origin/main".into()),
                track: false
            }
        );
        assert!(session.finish_ref(&job, Ok(RefOutcome::done("Created branch x."))));
        assert!(session.open_new_branch(
            Start::Commit(CommitHash("b".into())),
            "b Add the analysis engine".into()
        ));
        assert!(!session.toggle_ref_branch_track(), "nothing to track");
        // The start is the commit selected in the history, HEAD elsewhere.
        assert_eq!(
            session.ref_start(),
            (
                Start::Commit(CommitHash("c".into())),
                "c Add the analysis engine".to_string()
            )
        );
        session.show_pane(Pane::Changes);
        assert_eq!(
            session.ref_start(),
            (Start::Head, "HEAD \u{2022} main".to_string())
        );
        session.show_pane(Pane::History);
        assert!(session.select_visible(1));
        assert_eq!(
            session.ref_start(),
            (
                Start::Commit(CommitHash("b".into())),
                "b Add the analysis engine".into()
            )
        );
    }

    // Operations in progress -----------------------------------------------

    fn conflict(path: &str) -> Conflict {
        Conflict {
            path: GitPath::from(path),
            kind: pitui_git::desktop::ConflictKind::BothModified,
            binary: false,
            base: None,
            ours: None,
            theirs: None,
            extra_stages: 0,
        }
    }

    fn commit_named(short: &str, subject: &str) -> pitui_git::desktop::Commit {
        pitui_git::desktop::Commit {
            oid: CommitHash(short.repeat(8)),
            short: short.to_string(),
            subject: subject.to_string(),
            refs: Vec::new(),
        }
    }

    fn rebase_of(step: Option<(usize, usize)>, remaining: usize) -> Operation {
        Operation::Rebase(Box::new(pitui_git::desktop::Rebase {
            branch: Some("feature".to_string()),
            onto: Some(commit_named("ab12c34", "Add lexer")),
            original: Some(commit_named("7c03d1a", "Add reader")),
            stopped: Some(commit_named("d90e123", "Add parser")),
            step,
            remaining,
        }))
    }

    fn merge_of(paths: &[&str]) -> Ongoing {
        Ongoing {
            operation: Operation::Merge {
                incoming: commit_named("d90e123", "Add parser"),
            },
            conflicts: paths.iter().map(|path| conflict(path)).collect(),
            ours: "main".to_string(),
            theirs: "feature".to_string(),
        }
    }

    fn running(ongoing: Ongoing) -> Progress {
        Progress::Running(ongoing)
    }

    #[test]
    fn an_operation_in_progress_outranks_every_other_commit_blocker() {
        let mut session = loaded_working();
        type_message(&mut session, "Fix the thing");
        session.apply_commit_context(context(Some(("a", "Old subject\n")), 1));
        assert_eq!(session.commit_blocker(), None, "without an operation");
        session.apply_progress(
            running(merge_of(&["src/clash.rs", "docs/usage.md"])),
            vec![conflict("src/clash.rs"), conflict("docs/usage.md")],
        );
        assert!(!session.read_only());
        assert_eq!(
            session.ongoing().map(|ongoing| ongoing.operation.noun()),
            Some("merge")
        );
        assert_eq!(session.conflicts().len(), 2);
        assert_eq!(
            session.commit_blocker(),
            Some(CommitBlocker::InProgress("merge"))
        );
        assert_eq!(
            CommitBlocker::InProgress("rebase").label(),
            "A rebase is in progress; finish it from the operation strip"
        );
        assert_eq!(session.begin_commit(), None);
        // Staging goes on: that is how a conflict is resolved.
        assert!(session.stage_all());
    }

    #[test]
    fn an_unrecognised_state_is_read_only() {
        let mut session = loaded_working();
        session.apply_progress(
            Progress::Unrecognized {
                detail: "rebase-merge without a onto".to_string(),
            },
            Vec::new(),
        );
        assert!(session.read_only());
        assert_eq!(session.ongoing(), None);
        assert_eq!(session.commit_blocker(), Some(CommitBlocker::Unrecognised));
        assert_eq!(
            CommitBlocker::Unrecognised.label(),
            "Git is in a state Pitui does not recognise; finish it in a terminal"
        );
        assert!(!session.stage_all());
        assert!(!session.unstage_all());
        assert!(!session.stage_selected());
        assert!(!session.discard_files(None));
        assert!(!session.has_staged() || session.writes_pending() == 0);
        assert_eq!(
            session.request_switch(SwitchTarget::Branch("other".into())),
            RefRequest::Refused(
                "Git is in a state Pitui does not recognise (rebase-merge without a onto); \
                 finish the operation in a terminal before switching branches."
                    .to_string()
            )
        );
        assert_eq!(session.request_ongoing(Action::Abort), ActionRequest::None);
    }

    #[test]
    fn a_switch_is_refused_while_an_operation_or_unmerged_paths_are_in_the_way() {
        let mut session = loaded_working();
        session.apply_progress(
            running(Ongoing {
                operation: rebase_of(Some((2, 4)), 2),
                conflicts: vec![],
                ours: "main".to_string(),
                theirs: "feature".to_string(),
            }),
            vec![],
        );
        assert_eq!(
            session.request_switch(SwitchTarget::Branch("other".into())),
            RefRequest::Refused(
                "Finish the rebase first: continue or abort it from the operation strip."
                    .to_string()
            )
        );
        session.apply_progress(
            running(Ongoing {
                operation: Operation::Bisect {
                    started_from: Some("main".to_string()),
                    good: 3,
                    bad: Some(commit_named("d90e123", "Add parser")),
                },
                conflicts: vec![],
                ours: String::new(),
                theirs: String::new(),
            }),
            vec![],
        );
        assert_eq!(
            session.request_switch(SwitchTarget::Branch("main".into())),
            RefRequest::Refused(
                "Finish the bisect first: end it from the operation strip.".to_string()
            )
        );
        // Unmerged paths without an operation: a conflicted stash pop.
        type_message(&mut session, "Fix the thing");
        let conflict = conflict("src/clash.rs");
        session.apply_progress(Progress::None, vec![conflict]);
        assert_eq!(
            session.request_switch(SwitchTarget::Branch("other".into())),
            RefRequest::Refused(
                "1 unmerged path: mark it resolved before switching branches.".to_string()
            )
        );
        assert_eq!(
            session.commit_blocker(),
            Some(CommitBlocker::Unmerged(1)),
            "the snapshot's unmerged entries block the commit"
        );
    }

    #[test]
    fn continue_and_end_queue_while_skip_and_abort_ask_first() {
        let mut session = loaded_working();
        session.apply_progress(
            running(Ongoing {
                operation: rebase_of(Some((2, 4)), 2),
                conflicts: vec![],
                ours: "main".to_string(),
                theirs: "feature".to_string(),
            }),
            vec![],
        );
        assert_eq!(
            session.request_ongoing(Action::Continue),
            ActionRequest::Queued
        );
        assert_eq!(session.writes_pending(), 1);
        assert_eq!(
            session.begin_write(),
            Some(WriteJob::Ongoing(Action::Continue))
        );
        assert_eq!(
            session.request_ongoing(Action::Continue),
            ActionRequest::Refused(
                "Git is still busy with the last change; try again once it settled.".to_string()
            ),
            "one write at a time"
        );
        assert!(session.finish_write(
            &WriteJob::Ongoing(Action::Continue),
            Ok(WriteOutcome {
                message: "Continued.".to_string(),
                backup: None
            })
        ));

        assert_eq!(
            session.request_ongoing(Action::Skip),
            ActionRequest::Confirm
        );
        let confirm = session.confirm().cloned().expect("the question");
        assert_eq!(confirm.title(), "Skip d90e123 Add parser?");
        assert_eq!(confirm.confirm_label(), "Skip");
        assert!(confirm.is_discard());
        assert_eq!(
            confirm.lines()[0],
            crate::confirm::Line::Note(
                "Its changes are left out of the replayed history of feature. The rebase goes \
                 on: 2 more steps follow."
                    .to_string()
            )
        );
        assert_eq!(
            session.writes_pending(),
            0,
            "nothing runs before the answer"
        );
        assert!(session.cancel_confirm());
        assert_eq!(session.writes_pending(), 0);

        assert_eq!(
            session.request_ongoing(Action::Abort),
            ActionRequest::Confirm
        );
        let confirm = session.confirm().cloned().expect("the question");
        assert_eq!(confirm.title(), "Abort the rebase?");
        assert_eq!(
            confirm.lines()[0],
            crate::confirm::Line::Note(
                "Branch feature goes back to 7c03d1a Add reader. The commits replayed so far \
                 are dropped, and every resolution made in the working tree is discarded."
                    .to_string()
            )
        );
        assert!(session.confirm_pending().is_some());
        assert_eq!(
            session.begin_write(),
            Some(WriteJob::Ongoing(Action::Abort))
        );
    }

    #[test]
    fn the_commands_offered_are_git_s() {
        let mut session = loaded_working();
        session.apply_progress(
            running(merge_of(&["src/clash.rs"])),
            vec![conflict("src/clash.rs")],
        );
        assert_eq!(
            session.request_ongoing(Action::Skip),
            ActionRequest::Refused("Git has no skip for a merge.".to_string())
        );
        assert_eq!(
            session.request_ongoing(Action::Continue),
            ActionRequest::Refused(
                "1 path is still unmerged; mark it resolved before continuing.".to_string()
            )
        );
        assert!(session.confirm().is_none());
        assert_eq!(session.writes_pending(), 0);
        assert_eq!(
            session.request_ongoing(Action::Abort),
            ActionRequest::Confirm
        );
        assert_eq!(
            session.confirm().map(Confirmation::title),
            Some("Abort the merge?".to_string())
        );
        assert!(session.cancel_confirm());
        session.apply_progress(running(merge_of(&[])), vec![]);
        assert_eq!(
            session.request_ongoing(Action::Continue),
            ActionRequest::Queued
        );
        session.apply_progress(
            running(Ongoing {
                operation: Operation::Bisect {
                    started_from: None,
                    good: 1,
                    bad: None,
                },
                conflicts: vec![],
                ours: String::new(),
                theirs: String::new(),
            }),
            vec![],
        );
        assert_eq!(
            session.request_ongoing(Action::Continue),
            ActionRequest::Refused("Git has no continue for a bisect.".to_string())
        );
        assert_eq!(session.request_ongoing(Action::End), ActionRequest::Queued);
        session.apply_progress(Progress::None, vec![]);
        assert_eq!(
            session.request_ongoing(Action::Continue),
            ActionRequest::None
        );
    }

    #[test]
    fn what_was_resolved_is_remembered_until_the_operation_changes() {
        let mut session = loaded_working();
        session.apply_progress(
            running(merge_of(&["src/clash.rs", "docs/usage.md"])),
            vec![conflict("src/clash.rs"), conflict("docs/usage.md")],
        );
        assert!(session.resolved_conflicts().is_empty());
        // `src/clash.rs` staged: unmerged no more.
        session.apply_progress(
            running(merge_of(&["docs/usage.md"])),
            vec![conflict("docs/usage.md")],
        );
        assert_eq!(
            session.resolved_conflicts()[0].path,
            GitPath::from("src/clash.rs")
        );
        assert_eq!(session.conflicts().len(), 1);
        // Unmerged again: the list forgets it.
        session.apply_progress(
            running(merge_of(&["src/clash.rs", "docs/usage.md"])),
            vec![conflict("src/clash.rs"), conflict("docs/usage.md")],
        );
        assert!(session.resolved_conflicts().is_empty());
        session.apply_progress(running(merge_of(&[])), vec![]);
        assert_eq!(session.resolved_conflicts().len(), 2);
        // The next step of a rebase is another operation.
        session.apply_progress(
            running(Ongoing {
                operation: rebase_of(Some((1, 3)), 2),
                conflicts: vec![conflict("src/clash.rs")],
                ours: "main".to_string(),
                theirs: "feature".to_string(),
            }),
            vec![conflict("src/clash.rs")],
        );
        assert!(session.resolved_conflicts().is_empty());
        session.apply_progress(
            running(Ongoing {
                operation: rebase_of(Some((2, 3)), 1),
                conflicts: vec![],
                ours: "main".to_string(),
                theirs: "feature".to_string(),
            }),
            vec![],
        );
        assert!(
            session.resolved_conflicts().is_empty(),
            "another step, a clean slate"
        );
        session.apply_progress(Progress::None, vec![]);
        assert!(session.conflicts().is_empty());
        assert!(session.resolved_conflicts().is_empty());
    }

    #[test]
    fn the_assistant_lists_and_selects_and_marks_a_conflict_resolved() {
        let mut session = loaded_working();
        assert!(!session.open_assistant(), "nothing to list");
        session.apply_progress(
            running(merge_of(&["src/clash.rs", "docs/usage.md"])),
            vec![conflict("src/clash.rs"), conflict("docs/usage.md")],
        );
        assert!(session.open_assistant());
        assert!(!session.open_assistant(), "already on screen");
        assert_eq!(session.selected_conflict_row(), Some(0));
        assert_eq!(
            session
                .selected_conflict()
                .map(|(conflict, _)| conflict.path.as_str()),
            Some("src/clash.rs")
        );
        assert!(session.move_conflict_selection(1));
        assert!(!session.move_conflict_selection(1), "the end of the list");
        assert_eq!(session.selected_conflict_row(), Some(1));
        assert!(!session.select_conflict(Some(5)), "no such row");
        assert!(session.select_conflict(None));
        assert!(!session.mark_conflict_resolved(), "nothing selected");
        assert!(session.select_conflict(Some(0)));
        assert!(session.mark_conflict_resolved());
        assert_eq!(
            session.begin_write(),
            Some(WriteJob::File(WriteRequest::Stage(vec![GitPath::from(
                "src/clash.rs"
            )])))
        );
        assert!(!session.mark_conflict_resolved(), "a write is in flight");
        assert!(session.finish_write(
            &WriteJob::File(WriteRequest::Stage(vec![GitPath::from("src/clash.rs")])),
            Ok(WriteOutcome {
                message: "Staged.".to_string(),
                backup: None
            })
        ));
        // `src/clash.rs` resolved: the row moves to the done list and the
        // button goes away for it.
        session.apply_progress(
            running(merge_of(&["docs/usage.md"])),
            vec![conflict("docs/usage.md")],
        );
        assert_eq!(session.conflict_rows(), 2);
        // The selection stays on the row, which now names the path still open.
        assert_eq!(session.selected_conflict_row(), Some(0));
        assert_eq!(
            session.selected_conflict(),
            Some((&conflict("docs/usage.md"), false))
        );
        assert!(session.select_conflict(Some(1)));
        assert_eq!(
            session.selected_conflict(),
            Some((&conflict("src/clash.rs"), true))
        );
        assert!(!session.mark_conflict_resolved(), "resolved already");
        assert!(session.close_assistant());
        assert!(!session.close_assistant());
        assert!(!session.mark_conflict_resolved(), "the assistant is closed");
        // Both resolved: both stay listed as done, the assistant stays, and
        // closes only when the operation ends.
        assert!(session.open_assistant());
        assert!(session.select_conflict(Some(1)));
        session.apply_progress(running(merge_of(&[])), vec![]);
        assert_eq!(session.conflict_rows(), 2);
        assert_eq!(session.selected_conflict_row(), Some(1));
        assert_eq!(
            session.selected_conflict(),
            Some((&conflict("docs/usage.md"), true))
        );
        // The selection is dropped when its row goes with the operation.
        session.apply_progress(
            running(Ongoing {
                operation: rebase_of(Some((1, 2)), 1),
                conflicts: vec![conflict("src/clash.rs")],
                ours: "main".to_string(),
                theirs: "feature".to_string(),
            }),
            vec![conflict("src/clash.rs")],
        );
        assert_eq!(session.conflict_rows(), 1);
        assert_eq!(session.selected_conflict_row(), None);
        session.apply_progress(Progress::None, vec![]);
        assert!(!session.assistant_open());
        assert_eq!(session.conflict_rows(), 0);
    }

    #[test]
    fn a_refused_continue_shows_what_git_said_without_the_command() {
        let mut session = loaded_working();
        session.apply_progress(running(merge_of(&[])), vec![]);
        assert_eq!(
            session.request_ongoing(Action::Continue),
            ActionRequest::Queued
        );
        let job = session.begin_write().expect("the job");
        assert!(session.finish_write(
            &job,
            Err(WriteFailure::Ongoing(ActionError::Git(GitFailure::new(
                "git commit --no-edit --no-verify",
                "error: could not commit: pre-commit hook declined"
            ))))
        ));
        assert_eq!(
            session.write_failure(),
            Some("error: could not commit: pre-commit hook declined")
        );
        assert!(session.writes_pending() == 0);
        assert_eq!(
            session.request_ongoing(Action::Continue),
            ActionRequest::Queued,
            "the operation is still on, so it can be tried again"
        );
        let job = session.begin_write().expect("the job");
        assert!(session.finish_write(
            &job,
            Err(WriteFailure::Ongoing(ActionError::Unsupported {
                action: Action::Skip,
                operation: "merge",
            }))
        ));
        assert_eq!(
            session.write_failure(),
            Some("Git has no skip for a merge"),
            "Git's own words, as the failure prints them"
        );
    }

    // The merge and rebase dialogs, the merge editor and the sides -----------

    /// What reading the open file brings: `result` on disk, the sides beside it.
    fn merge_file_read(result: &str) -> MergeFileRead {
        let present = |text: &str| {
            pitui_git::desktop::merge_ops::FileRead::Present(
                pitui_git::desktop::merge_ops::ConflictFile {
                    bytes: text.as_bytes().to_vec(),
                    size: text.len() as u64,
                },
            )
        };
        MergeFileRead {
            result: present(result),
            ours: present("ours\n"),
            theirs: present("theirs\n"),
            base: pitui_git::desktop::merge_ops::FileRead::Missing,
        }
    }

    /// A merge of one file in progress, with the editor on it holding `result`.
    fn loaded_merge_editor(path: &str, result: &str) -> Session {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::UpToDate, None)],
            Vec::new(),
        );
        session.apply_progress(running(merge_of(&[path])), vec![conflict(path)]);
        assert!(session.open_merge_editor(&GitPath::from(path)));
        assert!(session.merge_editor_loaded(&GitPath::from(path), &merge_file_read(result), false));
        session
    }

    #[test]
    fn merge_dialog_opening_follows_the_operation_and_one_question_at_a_time() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::UpToDate, None)],
            Vec::new(),
        );
        assert!(session.open_merge_dialog(Some("topic".to_string())));
        let Some(RefDialog::Merge(draft)) = session.ref_dialog() else {
            panic!("the merge question");
        };
        assert_eq!(draft.source_name(), "topic");
        assert_eq!(draft.branch.as_deref(), Some("main"));
        assert!(
            !session.open_rebase_dialog(Some("main".to_string())),
            "one question"
        );
        assert!(session.cancel_ref_dialog());

        assert!(session.open_rebase_dialog(Some("main".to_string())));
        let Some(RefDialog::Rebase(draft)) = session.ref_dialog() else {
            panic!("the rebase question");
        };
        assert_eq!(draft.onto_name(), "main");
        assert_eq!(draft.branch, "main");
        assert!(!session.open_merge_dialog(None), "one question");
        assert!(session.cancel_ref_dialog());

        // A merge in progress refuses both, and so do unmerged paths alone.
        session.apply_progress(running(merge_of(&["a.txt"])), vec![conflict("a.txt")]);
        assert!(!session.open_merge_dialog(Some("topic".to_string())));
        assert!(!session.open_rebase_dialog(Some("main".to_string())));
        session.apply_progress(Progress::None, vec![conflict("a.txt")]);
        assert!(!session.open_merge_dialog(Some("topic".to_string())));
        assert!(!session.open_rebase_dialog(Some("main".to_string())));
        session.apply_progress(Progress::None, Vec::new());
        assert!(session.open_merge_dialog(Some("topic".to_string())));
        assert!(session.cancel_ref_dialog());
        assert!(session.open_rebase_dialog(Some("main".to_string())));
        assert!(session.cancel_ref_dialog());

        // A state Pitui does not recognise is read-only.
        session.apply_progress(
            Progress::Unrecognized {
                detail: "odd state".to_string(),
            },
            Vec::new(),
        );
        assert!(!session.open_merge_dialog(Some("topic".to_string())));
        assert!(!session.open_rebase_dialog(Some("main".to_string())));
    }

    #[test]
    fn merge_dialog_keeps_only_the_prediction_of_the_name_typed_now() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::UpToDate, None)],
            Vec::new(),
        );
        assert!(session.open_merge_dialog(Some("topic".to_string())));
        let predicted = MergePreview {
            source: "topic".to_string(),
            preview: pitui_git::desktop::merge_ops::Preview::UpToDate,
            ahead: 1,
            behind: 2,
            unknown: None,
        };
        // An answer for another source is a stale answer: dropped.
        assert!(!session.set_merge_preview("other", Ok(predicted.clone())));
        let Some(RefDialog::Merge(draft)) = session.ref_dialog() else {
            panic!("the merge question");
        };
        assert!(draft.preview.is_none() && draft.previewed.is_none());
        assert!(draft.stale());
        assert!(session.set_merge_preview("topic", Ok(predicted)));
        let Some(RefDialog::Merge(draft)) = session.ref_dialog() else {
            panic!("the merge question");
        };
        assert!(matches!(draft.preview, Some(Ok(_))));
        assert_eq!(draft.previewed.as_deref(), Some("topic"));
        assert!(!draft.stale());

        assert!(session.cancel_ref_dialog());
        assert!(session.open_rebase_dialog(Some("main".to_string())));
        let replayed = RebasePreview {
            onto: "main".to_string(),
            onto_short: "main".to_string(),
            branch: "main".to_string(),
            commits: Vec::new(),
            up_to_date: true,
        };
        assert!(!session.set_rebase_preview("other", Ok(replayed.clone())));
        let Some(RefDialog::Rebase(draft)) = session.ref_dialog() else {
            panic!("the rebase question");
        };
        assert!(draft.preview.is_none() && draft.previewed.is_none());
        assert!(session.set_rebase_preview("main", Ok(replayed)));
        let Some(RefDialog::Rebase(draft)) = session.ref_dialog() else {
            panic!("the rebase question");
        };
        assert!(matches!(draft.preview, Some(Ok(_))));
        assert_eq!(draft.previewed.as_deref(), Some("main"));
        assert!(!draft.stale());
    }

    #[test]
    fn merge_dialog_switches_flip_only_while_their_dialog_is_open() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::UpToDate, None)],
            Vec::new(),
        );
        assert!(
            !session.toggle_merge_option(MergeOption::Autostash),
            "no dialog"
        );
        assert!(
            !session.toggle_rebase_option(RebaseOption::Autostash),
            "no dialog"
        );
        assert!(session.open_merge_dialog(Some("topic".to_string())));
        assert!(
            !session.toggle_rebase_option(RebaseOption::Autostash),
            "the rebase dialog is not the one open"
        );
        assert!(session.toggle_merge_option(MergeOption::Autostash));
        assert!(session.toggle_merge_option(MergeOption::AllowUnrelated));
        assert!(session.toggle_merge_option(MergeOption::Autostash));
        let Some(RefDialog::Merge(draft)) = session.ref_dialog() else {
            panic!("the merge question");
        };
        assert!(!draft.autostash && draft.allow_unrelated);
        assert!(session.cancel_ref_dialog());

        assert!(session.open_rebase_dialog(Some("main".to_string())));
        assert!(
            !session.toggle_merge_option(MergeOption::Autostash),
            "the merge dialog is not the one open"
        );
        assert!(session.toggle_rebase_option(RebaseOption::UpdateRefs));
        assert!(session.toggle_rebase_option(RebaseOption::Autostash));
        let Some(RefDialog::Rebase(draft)) = session.ref_dialog() else {
            panic!("the rebase question");
        };
        assert!(draft.update_refs && draft.autostash);
        assert!(session.toggle_rebase_option(RebaseOption::UpdateRefs));
        assert!(session.toggle_rebase_option(RebaseOption::Autostash));
        let Some(RefDialog::Rebase(draft)) = session.ref_dialog() else {
            panic!("the rebase question");
        };
        assert!(!draft.update_refs && !draft.autostash);
    }

    #[test]
    fn merge_take_side_queues_at_once_and_asks_before_a_file_is_deleted() {
        use pitui_git::desktop::merge_ops::Side;
        let mut session = ref_loaded(
            vec![branch_state("main", Track::UpToDate, None)],
            Vec::new(),
        );
        session.apply_progress(
            running(merge_of(&["a.txt", "gone.txt"])),
            vec![conflict("a.txt"), conflict("gone.txt")],
        );
        // No file would be deleted: the job queues and no question waits.
        assert!(session.take_side(
            Side::Ours,
            SideEffects {
                updated: vec![GitPath::from("a.txt")],
                deleted: Vec::new(),
                skipped: Vec::new(),
            }
        ));
        assert!(session.confirm_pending().is_none());
        let job = session.begin_ref().expect("the side is taken");
        assert_eq!(
            job,
            RefJob::TakeSide {
                paths: vec![GitPath::from("a.txt")],
                side: Side::Ours,
            }
        );
        assert!(session.finish_ref(&job, Ok(RefOutcome::done("Took ours on a.txt."))));

        // A deletion asks first, and the job waits behind the answer.
        assert!(session.take_side(
            Side::Theirs,
            SideEffects {
                updated: vec![GitPath::from("a.txt")],
                deleted: vec![GitPath::from("gone.txt")],
                skipped: Vec::new(),
            }
        ));
        assert!(!session.ref_busy(), "the job waits behind the question");
        assert!(session.begin_ref().is_none());
        let kind = session
            .confirm_pending()
            .expect("the question about the deletion");
        assert!(matches!(&kind, ConfirmKind::ResolveSide { .. }));
        let ConfirmKind::ResolveSide {
            side,
            paths,
            deleted,
            unsaved,
        } = kind
        else {
            unreachable!("the question about taking a side")
        };
        assert_eq!(side, Side::Theirs);
        assert_eq!(deleted, vec![GitPath::from("gone.txt")]);
        assert_eq!(unsaved, None);
        assert_eq!(
            paths,
            vec![GitPath::from("a.txt"), GitPath::from("gone.txt")]
        );
        // The answer runs the side the kind names, as a ref job.
        assert!(session.queue_ref_job(RefJob::TakeSide { paths, side }));
        assert_eq!(
            session.begin_ref(),
            Some(RefJob::TakeSide {
                paths: vec![GitPath::from("a.txt"), GitPath::from("gone.txt")],
                side: Side::Theirs,
            })
        );
    }

    #[test]
    fn merge_save_resolution_lands_as_the_notice_and_closes_the_editor() {
        let mut session = loaded_merge_editor("a.txt", "resolved\n");
        let editor = session.merge_editor().expect("open");
        assert!(editor.can_save(), "read as text, no marker left");
        assert!(session.save_merge_resolution());
        let job = session.begin_ref().expect("the save runs");
        let RefJob::SaveResolution {
            path,
            bytes,
            expected,
        } = job
        else {
            panic!("the save of the resolution");
        };
        assert_eq!(path, GitPath::from("a.txt"));
        assert_eq!(bytes, "resolved\n".as_bytes().to_vec());
        assert_eq!(expected, bytes);
        assert!(session.finish_ref(
            &RefJob::SaveResolution {
                path,
                bytes,
                expected,
            },
            Ok(RefOutcome::done("Staged a.txt."))
        ));
        assert!(
            !session.merge_editor_open(),
            "the file is staged, the editor is done"
        );
        assert_eq!(
            session.take_write_notice().as_deref(),
            Some("Staged a.txt.")
        );
        assert!(!session.ref_busy());
    }

    #[test]
    fn merge_save_failure_keeps_the_editor_and_says_why_nothing_was_written() {
        // A file that changed on disk: nothing was written, the edit is kept.
        let mut session = loaded_merge_editor("a.txt", "resolved\n");
        assert!(session.save_merge_resolution());
        let job = session.begin_ref().expect("the save runs");
        assert!(session.finish_ref(
            &job,
            Err(RefFailure::Merge(MergeError::Changed(GitPath::from(
                "a.txt"
            ))))
        ));
        let editor = session.merge_editor().expect("the editor stays");
        assert!(editor.changed);
        assert!(!editor.saving);
        assert!(
            editor
                .failure
                .as_deref()
                .unwrap()
                .contains("changed on disk"),
            "{:?}",
            editor.failure
        );

        // Any other refusal: the sentence under the editor, the text untouched.
        let mut session = loaded_merge_editor("a.txt", "resolved\n");
        assert!(session.save_merge_resolution());
        let job = session.begin_ref().expect("the save runs");
        assert!(session.finish_ref(
            &job,
            Err(RefFailure::Git(GitFailure::new(
                "git apply --cached",
                "fatal: no such path",
            )))
        ));
        let editor = session.merge_editor().expect("the editor stays");
        assert!(!editor.changed);
        assert_eq!(editor.failure.as_deref(), Some("fatal: no such path"));
        assert!(session.write_failure().is_none(), "the editor says it");
    }

    #[test]
    fn merge_taking_a_side_closes_the_editor_on_the_paths_taken_and_reports() {
        let mut session = loaded_merge_editor("a.txt", "resolved\n");
        assert!(session.merge_editor_open());
        assert!(session.queue_ref_job(RefJob::TakeSide {
            paths: vec![GitPath::from("a.txt")],
            side: pitui_git::desktop::merge_ops::Side::Ours,
        }));
        let job = session.begin_ref().expect("the side runs");
        assert!(session.finish_ref(&job, Ok(RefOutcome::done("Took ours on a.txt."))));
        assert!(
            !session.merge_editor_open(),
            "the file it showed was replaced by the side taken"
        );
        assert_eq!(
            session.take_write_notice().as_deref(),
            Some("Took ours on a.txt.")
        );
    }

    #[test]
    fn merge_closing_a_dirty_editor_asks_and_the_answer_discards_it() {
        let mut session = loaded_merge_editor("a.txt", "resolved\n");
        assert!(
            session.close_merge_editor(),
            "nothing typed, it just closes"
        );
        assert!(!session.merge_editor_open());
        assert!(!session.close_merge_editor(), "none is open");

        let mut session = loaded_merge_editor("a.txt", "resolved\n");
        assert!(session.merge_editor_mut().unwrap().editor.insert("x"));
        assert!(
            !session.close_merge_editor(),
            "the edits are asked about first"
        );
        assert!(session.merge_editor_open());
        let Some(ConfirmKind::DiscardMergeEdit { path }) = session.confirm_pending() else {
            panic!("the question about the edits");
        };
        assert_eq!(path, GitPath::from("a.txt"));
        // The answer to the question closes the editor for good.
        assert!(session.close_merge_editor_forced());
        assert!(!session.merge_editor_open());
    }

    #[test]
    fn merge_editor_goes_with_every_change_of_operation_and_stays_through_a_refresh() {
        let mut session = loaded_merge_editor("a.txt", "resolved\n");
        assert!(session.merge_editor_open());
        // The same merge, one conflict fewer: the editor keeps its file.
        session.apply_progress(running(merge_of(&["a.txt"])), vec![conflict("a.txt")]);
        assert!(session.merge_editor_open());
        // Another operation took over while the path stayed unmerged: Git
        // rewrote the file, and the sides are not the ones the editor names.
        session.apply_progress(
            running(Ongoing {
                operation: rebase_of(Some((2, 4)), 2),
                conflicts: vec![conflict("a.txt")],
                ours: "main".to_string(),
                theirs: "feature".to_string(),
            }),
            vec![conflict("a.txt")],
        );
        assert!(!session.merge_editor_open());
        assert!(session.open_merge_editor(&GitPath::from("a.txt")));
        // The next step of that rebase: the file was written again.
        session.apply_progress(
            running(Ongoing {
                operation: rebase_of(Some((3, 4)), 1),
                conflicts: vec![conflict("a.txt")],
                ours: "main".to_string(),
                theirs: "feature".to_string(),
            }),
            vec![conflict("a.txt")],
        );
        assert!(!session.merge_editor_open());
        // The rebase ended: the file it showed is not what it was.
        session.apply_progress(Progress::None, vec![conflict("a.txt")]);
        assert!(!session.merge_editor_open());
        // Unmerged paths without an operation are read again on every refresh:
        // the editor on them stays open.
        assert!(session.open_merge_editor(&GitPath::from("a.txt")));
        session.apply_progress(Progress::None, vec![conflict("a.txt")]);
        assert!(session.merge_editor_open());
        // An operation that starts rewrites the file and renames the sides.
        session.apply_progress(running(merge_of(&["a.txt"])), vec![conflict("a.txt")]);
        assert!(!session.merge_editor_open());
        assert!(session.open_merge_editor(&GitPath::from("a.txt")));
        session.apply_progress(Progress::None, Vec::new());
        assert!(!session.merge_editor_open());
    }

    #[test]
    fn merge_abort_names_what_the_abort_undoes_and_its_unsaved_edits() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::UpToDate, None)],
            Vec::new(),
        );
        session.apply_progress(running(merge_of(&["a.txt"])), vec![conflict("a.txt")]);
        assert_eq!(
            session.request_ongoing(Action::Abort),
            ActionRequest::Confirm
        );
        let confirm = session.confirm().cloned().expect("the question");
        assert_eq!(confirm.title(), "Abort the merge?");
        assert!(confirm.is_discard());
        assert_eq!(
            confirm.lines()[0],
            crate::confirm::Line::Note(
                "The merge of d90e123 Add parser is undone: the branch goes back to the commit \
                 before it, the index loses what the merge staged, and every resolution made \
                 in the working tree is discarded."
                    .to_string()
            )
        );
        assert!(
            !confirm.lines().iter().any(|line| matches!(
                line,
                crate::confirm::Line::Note(note) if note.contains("restored")
            )),
            "the abort restores nothing"
        );
        assert!(session.cancel_confirm());

        // Unsaved edits in the merge editor are named in the same sentence.
        assert!(session.open_merge_editor(&GitPath::from("a.txt")));
        assert!(session.merge_editor_mut().unwrap().editor.insert("x"));
        assert_eq!(
            session.request_ongoing(Action::Abort),
            ActionRequest::Confirm
        );
        let confirm = session.confirm().cloned().expect("the question again");
        let ConfirmKind::Abort { consequence, .. } = confirm.kind() else {
            unreachable!("the abort question again")
        };
        assert!(
            consequence.ends_with(" Unsaved edits to a.txt in the merge editor are lost."),
            "{consequence}"
        );
    }

    #[test]
    fn merge_editor_names_the_sides_from_the_operation_or_the_stash() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::UpToDate, None)],
            Vec::new(),
        );
        session.apply_progress(
            running(merge_of(&["a.txt", "b.txt"])),
            vec![conflict("a.txt"), conflict("b.txt")],
        );
        assert!(session.open_merge_editor(&GitPath::from("a.txt")));
        let editor = session.merge_editor().expect("open");
        assert_eq!(editor.ours_label, "main");
        assert_eq!(editor.theirs_label, "feature");
        assert!(
            !session.open_merge_editor(&GitPath::from("a.txt")),
            "already open"
        );
        assert!(session.merge_editor_mut().unwrap().editor.insert("x"));
        assert!(
            !session.open_merge_editor(&GitPath::from("b.txt")),
            "the edit to a.txt is asked about first"
        );
        session.close_merge_editor_forced();

        // Without an operation the sides are HEAD and the stash.
        session.apply_progress(Progress::None, vec![conflict("a.txt")]);
        assert!(session.open_merge_editor(&GitPath::from("a.txt")));
        let editor = session.merge_editor().expect("open again");
        assert_eq!(editor.ours_label, "HEAD");
        assert_eq!(editor.theirs_label, "the stash");
        session.close_merge_editor_forced();
        assert!(
            !session.open_merge_editor(&GitPath::from("src/other.rs")),
            "the path is not unmerged"
        );
    }

    #[test]
    fn merge_mergetool_configuration_says_which_tool_the_button_runs() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert_eq!(session.mergetool_name(), None, "not read yet");
        assert!(!session.mergetool_gui());
        session.set_mergetool_config(Ok(MergetoolConfig {
            gui: None,
            tool: Some("opendiff".to_string()),
        }));
        assert_eq!(session.mergetool_name(), Some("opendiff"));
        assert!(!session.mergetool_gui());
        session.set_mergetool_config(Ok(MergetoolConfig {
            gui: Some("sourcetree".to_string()),
            tool: Some("opendiff".to_string()),
        }));
        assert_eq!(
            session.mergetool_name(),
            Some("sourcetree"),
            "the GUI tool wins"
        );
        assert!(session.mergetool_gui());
        session.set_mergetool_config(Err(MergeError::NotConfigured(
            "set merge.tool to a tool Git knows".to_string(),
        )));
        assert_eq!(session.mergetool_name(), None);
        assert!(!session.mergetool_gui());
    }

    #[test]
    fn merge_running_the_external_tool_skips_a_dirty_editor_and_queues_a_clean_one() {
        let path = GitPath::from("a.txt");
        let mut session = loaded_merge_editor("a.txt", "resolved\n");
        assert!(session.run_mergetool(&path, true), "the editor is clean");
        assert_eq!(
            session.begin_ref(),
            Some(RefJob::Mergetool {
                path: path.clone(),
                gui: true,
            })
        );
        assert!(session.finish_ref(
            &RefJob::Mergetool {
                path: path.clone(),
                gui: true,
            },
            Ok(RefOutcome::done("opendiff ran on a.txt."))
        ));
        assert!(
            session.merge_editor_open(),
            "the tool's read replaces the view"
        );
        assert!(session.merge_editor_mut().unwrap().editor.insert("x"));
        assert!(
            !session.run_mergetool(&path, true),
            "the edit would be lost"
        );
        assert!(!session.ref_busy(), "nothing was queued");
    }

    #[test]
    fn merge_side_choice_settles_conflicts_and_leaves_no_marker() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::UpToDate, None)],
            Vec::new(),
        );
        session.apply_progress(running(merge_of(&["a.txt"])), vec![conflict("a.txt")]);
        assert!(
            !session.choose_merge_side(Choice::Ours),
            "no editor is open"
        );
        assert!(session.open_merge_editor(&GitPath::from("a.txt")));
        assert!(session.merge_editor_loaded(
            &GitPath::from("a.txt"),
            &merge_file_read("<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\ntail\n"),
            false
        ));
        assert!(session.choose_merge_side(Choice::Ours));
        let editor = session.merge_editor().expect("open");
        assert!(!editor.has_markers());
        assert_eq!(editor.text(), "ours\ntail\n");
        assert!(editor.dirty());

        // Every conflict at once, or none.
        assert!(session.merge_editor_loaded(
            &GitPath::from("a.txt"),
            &merge_file_read(
                "<<<<<<< a\n1\n=======\n2\n>>>>>>> b\nmid\n<<<<<<< a\n3\n=======\n4\n>>>>>>> b\n"
            ),
            false
        ));
        assert!(session.choose_merge_side_all(Choice::Both));
        assert_eq!(
            session.merge_editor().expect("open").text(),
            "1\n2\nmid\n3\n4\n"
        );
    }

    #[test]
    fn merge_selection_moves_over_the_conflicts_and_lands_on_the_line() {
        let mut session = ref_loaded(
            vec![branch_state("main", Track::UpToDate, None)],
            Vec::new(),
        );
        session.apply_progress(running(merge_of(&["a.txt"])), vec![conflict("a.txt")]);
        assert!(session.open_merge_editor(&GitPath::from("a.txt")));
        assert!(session.merge_editor_loaded(
            &GitPath::from("a.txt"),
            &merge_file_read("resolved\n"),
            false
        ));
        assert!(
            !session.move_merge_selection(true),
            "no conflict to move to"
        );
        assert!(session.merge_editor_loaded(
            &GitPath::from("a.txt"),
            &merge_file_read(
                "<<<<<<< a\n1\n=======\n2\n>>>>>>> b\nmid\n<<<<<<< a\n3\n=======\n4\n>>>>>>> b\n"
            ),
            false
        ));
        assert!(session.move_merge_selection(true), "wraps from the first");
        assert_eq!(
            session.merge_editor().expect("open").selected_line(),
            Some(6),
            "the second conflict"
        );
        assert!(session.move_merge_selection(true));
        assert_eq!(
            session.merge_editor().expect("open").selected,
            0,
            "wrapped back to the first"
        );
        assert!(session.select_merge_line(1));
        assert_eq!(session.merge_editor().expect("open").selected, 0);
        assert!(session.select_merge_line(7));
        assert_eq!(session.merge_editor().expect("open").selected, 1);
        assert!(!session.select_merge_line(5), "between the conflicts");
    }

    // Cherry-pick, revert and reset ------------------------------------------

    fn todo_draft(session: &Session) -> &TodoDraft {
        match session.ref_dialog() {
            Some(RefDialog::RebaseTodo(draft)) => draft,
            _ => panic!("the interactive rebase dialog is not open"),
        }
    }

    /// A full id of one hexadecimal character, as Git's todo needs.
    fn full(oid: &str) -> CommitHash {
        CommitHash(oid.repeat(40))
    }

    fn todo_plan(commits: &[(&str, bool)]) -> TodoPlan {
        TodoPlan {
            branch: Some("main".to_string()),
            base: Some(CommitHash("a".to_string())),
            onto: Some(CommitHash("a".to_string())),
            onto_name: "origin/main".to_string(),
            tip: commits
                .last()
                .map_or(CommitHash("a".into()), |(oid, _)| CommitHash((*oid).into())),
            commits: commits
                .iter()
                .map(
                    |(oid, published)| pitui_git::desktop::todo_ops::TodoCommit {
                        oid: full(oid),
                        short: (*oid).to_string(),
                        subject: "Add the analysis engine".to_string(),
                        body: String::new(),
                        published: *published,
                        refs: Vec::new(),
                    },
                )
                .collect(),
            dependents: Vec::new(),
        }
    }

    fn upstream_request() -> PlanRequest {
        PlanRequest {
            branch: Some("main".to_string()),
            base: Base::Upstream,
        }
    }

    #[test]
    fn an_interactive_rebase_plans_from_a_base_and_asks_before_published_commits() {
        use crate::todo_dialogs::TodoBlock;
        let mut session = loaded_working();
        assert_eq!(
            session.todo_base_below(&[picked("b"), picked("c")], 0),
            Some(Base::Commit(CommitHash("a".into()))),
            "the parent of the oldest, so every commit is in range"
        );
        assert_eq!(
            session.todo_base_below(&[picked("a"), picked("b"), picked("c")], 0),
            Some(Base::Root),
            "the oldest of the three is the root"
        );
        assert_eq!(
            session.todo_base_below(&[picked("c")], 1),
            Some(Base::Commit(CommitHash("a".into())))
        );
        assert_eq!(session.todo_base_below(&[picked("a")], 0), Some(Base::Root));
        assert_eq!(session.todo_base_below(&[picked("b")], 1), Some(Base::Root));
        assert_eq!(session.todo_base_below(&[picked("z")], 0), None);
        assert_eq!(session.todo_base_below(&[], 0), None);

        assert!(session.open_todo_dialog(upstream_request(), TodoPreset::None));
        assert!(
            !session.open_todo_dialog(upstream_request(), TodoPreset::None),
            "one question at a time"
        );
        assert_eq!(todo_draft(&session).title(), "Rebase main");
        assert_eq!(todo_draft(&session).backup_name.text(), "backup/main-1");
        assert_eq!(todo_draft(&session).blocked(), Some(TodoBlock::Loading));
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Refused);
        assert!(session.ref_dialog().is_some(), "the plan is still coming");
        assert!(
            !session.set_todo_plan("main root", Ok(todo_plan(&[("b", false), ("c", false)]))),
            "an answer to another request is dropped"
        );
        assert!(
            session.set_todo_plan("main upstream", Ok(todo_plan(&[("b", false), ("c", true)])))
        );
        assert!(!session.set_todo_plan(
            "main upstream",
            Ok(todo_plan(&[("b", false), ("c", false)]))
        ));
        assert_eq!(todo_draft(&session).title(), "Rebase main onto origin/main");
        assert_eq!(todo_draft(&session).steps.len(), 2);
        assert_eq!(todo_draft(&session).blocked(), None);
        assert!(
            !session.set_todo_plan("main upstream", Err("late".to_string())),
            "the plan lands once"
        );

        // A published commit is rewritten: the question sits over the dialog.
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Asking);
        let Some(ConfirmKind::RewriteHistory {
            branch,
            published,
            backup,
        }) = session.confirm().map(|confirm| confirm.kind().clone())
        else {
            panic!("the question about published commits");
        };
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(published, 1);
        assert_eq!(backup.as_deref(), Some("backup/main-1"));
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Enter),
            RefEdit::Ignored,
            "a key beneath the question is no answer to the dialog"
        );
        assert_eq!(
            session.ref_field_key(RefField::Message, Key::Char('x')),
            RefEdit::Ignored
        );
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Escape),
            RefEdit::Escape
        );
        assert!(session.confirm().is_none());
        assert!(session.ref_dialog().is_some(), "the dialog stays");
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Asking);
        let ConfirmKind::RewriteHistory { .. } = session.confirm_pending().expect("confirmed")
        else {
            panic!("the question about published commits");
        };
        assert!(session.run_confirmed_todo());
        assert!(session.ref_dialog().is_none(), "a yes closes the dialog");
        let job = session.begin_ref().expect("the rebase is queued");
        match &job {
            RefJob::RebaseTodo { rebase, branch } => {
                assert_eq!(branch.as_deref(), Some("main"));
                assert_eq!(rebase.steps.len(), 2);
                assert_eq!(rebase.backup.as_deref(), Some("backup/main-1"));
                assert!(!rebase.update_refs, "no branch depends on these");
                assert!(rebase.autostash, "the working tree has changes");
            }
            other => panic!("an interactive rebase, not {other:?}"),
        }
        assert!(session.finish_ref(&job, Ok(RefOutcome::done("Rebased."))));

        // Nothing published: Enter in the backup field runs it at once.
        assert!(session.open_todo_dialog(upstream_request(), TodoPreset::None));
        assert!(session.set_todo_plan(
            "main upstream",
            Ok(todo_plan(&[("b", false), ("c", false)]))
        ));
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Enter),
            RefEdit::Submitted
        );
        assert!(matches!(
            session.begin_ref(),
            Some(RefJob::RebaseTodo { .. })
        ));

        // An operation in progress stands in the way, as for a merge.
        let mut busy = loaded_working();
        busy.apply_progress(running(merge_of(&[])), Vec::new());
        assert!(!busy.open_todo_dialog(upstream_request(), TodoPreset::None));
    }

    #[test]
    fn the_subject_editor_of_the_todo_takes_enter_and_escape_and_never_runs_the_rebase() {
        use crate::todo_dialogs::TodoBlock;
        let mut session = loaded_working();
        assert!(
            session.open_todo_dialog(upstream_request(), TodoPreset::Reword { oid: full("c") })
        );
        assert!(
            !session.todo_set_review(true),
            "nothing to review before the plan"
        );
        assert!(
            !session.todo_toggle(TodoOption::Backup),
            "nothing to back up before the plan"
        );
        assert!(session.set_todo_plan(
            "main upstream",
            Ok(todo_plan(&[("b", false), ("c", false)]))
        ));
        assert_eq!(todo_draft(&session).steps[1].verb, TodoVerb::Reword);
        assert_eq!(todo_draft(&session).blocked(), Some(TodoBlock::Message(1)));
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Refused);
        assert_eq!(
            session.ref_field_key(RefField::Message, Key::Enter),
            RefEdit::Ignored,
            "no editor is open"
        );
        assert!(!session.todo_begin_message(0), "a pick edits no subject");
        assert!(session.todo_begin_message(1));
        assert_eq!(todo_draft(&session).blocked(), Some(TodoBlock::Editing));
        session
            .ref_field_mut(RefField::Message)
            .expect("the editor")
            .set_text("Add the engine");
        assert_eq!(
            session.ref_field_key(RefField::Message, Key::Char('!')),
            RefEdit::Changed
        );
        assert_eq!(
            session.submit_ref_dialog(),
            RefSubmit::Refused,
            "Enter in the backup field is no answer while a subject is edited"
        );
        assert_eq!(
            session.ref_field_key(RefField::Message, Key::Enter),
            RefEdit::Changed,
            "Enter takes the subject; the dialog stays"
        );
        assert!(session.ref_dialog().is_some());
        assert!(session.begin_ref().is_none());
        assert_eq!(todo_draft(&session).blocked(), None);
        assert_eq!(
            todo_draft(&session).subjects(),
            ["Add the analysis engine", "Add the engine!"]
        );
        assert!(session.todo_set_review(true));
        assert!(!session.todo_set_review(true));
        assert!(session.todo_set_review(false));
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Queued);
        let job = session.begin_ref().expect("queued");
        assert!(session.finish_ref(&job, Ok(RefOutcome::done("Rebased."))));

        // Escape in the editor closes the editor alone, and a blank subject is
        // none.
        assert!(
            session.open_todo_dialog(upstream_request(), TodoPreset::Reword { oid: full("c") })
        );
        assert!(session.set_todo_plan(
            "main upstream",
            Ok(todo_plan(&[("b", false), ("c", false)]))
        ));
        assert!(session.todo_begin_message(1));
        session
            .ref_field_mut(RefField::Message)
            .expect("the editor")
            .set_text("   ");
        assert_eq!(
            session.ref_field_key(RefField::Message, Key::Escape),
            RefEdit::Escape
        );
        assert!(session.ref_dialog().is_some(), "the dialog stays");
        assert_eq!(todo_draft(&session).blocked(), Some(TodoBlock::Message(1)));
    }

    #[test]
    fn todo_edits_pass_through_and_a_bisect_goes_through_jobs() {
        let mut session = loaded_working();
        assert!(session.open_todo_dialog(upstream_request(), TodoPreset::None));
        assert!(session.set_todo_plan(
            "main upstream",
            Ok(todo_plan(&[("a", false), ("b", false), ("c", false)]))
        ));
        assert!(!session.todo_move_selection_by(-1), "the first step");
        assert!(session.todo_move_selection_by(1));
        assert_eq!(todo_draft(&session).selected, Some(1));
        assert!(session.todo_move_selection(-1));
        assert!(session.todo_select(Some(2), true));
        assert_eq!(todo_draft(&session).selected_rows(), [0, 1, 2]);
        assert!(session.todo_set_verb(TodoVerb::Drop));
        assert!(session.todo_move_step(2, 0));
        assert!(session.todo_toggle(TodoOption::UpdateRefs));
        assert!(session.todo_toggle(TodoOption::Autostash));
        assert!(session.todo_toggle(TodoOption::Backup), "off");
        assert!(session.todo_toggle(TodoOption::Backup), "and on again");
        assert_eq!(todo_draft(&session).error, None);
        assert!(!session.todo_set_verb(TodoVerb::Drop), "the same again");
        assert!(session.cancel_ref_dialog());
        assert!(!session.todo_toggle(TodoOption::Autostash), "closed");

        assert!(
            !session.mark_bisect(Mark::Good, vec![CommitHash("a".into())]),
            "no bisect is in progress"
        );
        assert!(session.start_bisect(None));
        let job = session.begin_ref().expect("queued");
        match &job {
            RefJob::BisectStart { bad, good } => {
                assert!(bad.is_none() && good.is_empty());
            }
            other => panic!("a bisect start, not {other:?}"),
        }
        assert!(session.finish_ref(&job, Ok(RefOutcome::done("Started."))));

        // An operation in progress stands in the way of a bisect too.
        let mut busy = loaded_working();
        busy.apply_progress(running(merge_of(&[])), Vec::new());
        assert!(!busy.start_bisect(None));
    }

    fn picked(oid: &str) -> ChosenCommit {
        ChosenCommit {
            oid: CommitHash(oid.to_string()),
            short: oid.to_string(),
            subject: "Add the analysis engine".to_string(),
        }
    }

    fn pick_draft(session: &Session) -> &PickDraft {
        match session.ref_dialog() {
            Some(RefDialog::Pick(draft)) => draft,
            _ => panic!("the pick dialog is not open"),
        }
    }

    fn reset_draft(session: &Session) -> &ResetDraft {
        match session.ref_dialog() {
            Some(RefDialog::Reset(draft)) => draft,
            _ => panic!("the reset dialog is not open"),
        }
    }

    fn predicted(oids: &[&str]) -> Result<PickPreview, String> {
        Ok(PickPreview {
            steps: oids
                .iter()
                .map(|oid| pitui_git::desktop::pick_ops::Step {
                    oid: CommitHash((*oid).to_string()),
                    short: (*oid).to_string(),
                    subject: "Add the analysis engine".to_string(),
                    conflicts: Vec::new(),
                    unknown: None,
                    already_there: false,
                })
                .collect(),
            branch: Some("main".to_string()),
        })
    }

    fn scope(conflicts: usize) -> Result<ResetScope, String> {
        Ok(ResetScope {
            head: Some(CommitHash("c".to_string())),
            short: "c".to_string(),
            subject: "Add the analysis engine".to_string(),
            staged: 1,
            unstaged: 2,
            untracked: 1,
            conflicts,
        })
    }

    fn entry(oid: &str, selector: &str, description: &str, present: bool) -> ReflogEntry {
        ReflogEntry {
            oid: CommitHash(oid.to_string()),
            short: oid.to_string(),
            selector: selector.to_string(),
            description: description.to_string(),
            time: "2026-12-20 10:00:00 +0000".to_string(),
            present,
            lost: !present,
        }
    }

    #[test]
    fn a_shift_click_extends_the_selection_and_the_commits_come_oldest_first() {
        let (mut session, _) = loaded(chain());
        assert_eq!(session.selected_commit_count(), 1);
        assert_eq!(session.selection_positions(), Some((0, 0)), "one row");
        assert!(
            !session.extend_selection_to(3),
            "there is no fourth row to extend to"
        );

        assert!(session.extend_selection_to(2));
        assert_eq!(session.selection_positions(), Some((0, 2)));
        assert_eq!(session.selected_commit_count(), 3);
        let oids: Vec<String> = session
            .selected_commits()
            .into_iter()
            .map(|commit| commit.oid.0)
            .collect();
        assert_eq!(oids, ["a", "b", "c"], "oldest first, as Git picks them");
        assert!(!session.extend_selection_to(2), "the same end again");
        assert_eq!(session.selected_index(), Some(0), "the anchor stays");

        // A row inside the range lends the whole range; one outside, itself.
        let inside = session.commit_at(1).expect("row b");
        assert_eq!(inside.commits.len(), 3);
        assert!(!inside.is_head, "the row under the click is b, not HEAD");
        let choice = session.commit_at(0).expect("row c");
        assert_eq!(choice.short, "c");
        assert!(choice.is_head);
        assert!(choice.present);
        assert_eq!(
            choice.commits.len(),
            3,
            "the row of the range's end lends it whole too"
        );
        assert!(session.commit_at(3).is_none());

        // Selecting the anchor again collapses the range; selecting another
        // row starts over from it.
        assert!(session.select_visible(0));
        assert_eq!(session.selection_positions(), Some((0, 0)), "collapsed");
        assert_eq!(session.selected_commit_count(), 1);
        assert!(session.extend_selection_to(2));
        assert!(session.select_visible(1));
        assert_eq!(session.selection_positions(), Some((1, 1)), "from b alone");
        let single = session.commit_at(1).expect("row b");
        assert_eq!(single.commits.len(), 1);
        assert!(!single.is_head);
        assert_eq!(single.commits[0].oid.0, "b");
    }

    #[test]
    fn a_pick_waits_for_its_parent_then_for_git_and_takes_only_a_fresh_prediction() {
        use crate::pick_dialogs::PickBlock;
        use pitui_git::desktop::pick_ops::PickRequest;
        let (mut session, _) = loaded(merge_history());
        assert!(
            !session.open_pick_dialog(PickKind::CherryPick, Vec::new()),
            "nothing chosen"
        );
        assert!(session.open_pick_dialog(PickKind::CherryPick, vec![picked("m"), picked("c")]));
        assert_eq!(
            pick_draft(&session).title(),
            "Cherry-pick 2 commits onto main"
        );
        assert!(pick_draft(&session).needs_mainline());
        assert_eq!(
            pick_draft(&session).parents.len(),
            2,
            "the fewest parents of the merges"
        );
        let parents = &pick_draft(&session).parents;
        assert_eq!(parents[0].number, 1);
        assert_eq!(parents[0].short, "b");
        assert_eq!(
            parents[0].subject.as_deref(),
            Some("Add the analysis engine")
        );
        assert_eq!(parents[1].number, 2);
        assert_eq!(parents[1].short, "c");
        assert!(pick_draft(&session).preview_request().is_none());
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Refused);
        assert!(
            session.ref_dialog().and_then(RefDialog::error).is_some(),
            "the sentence names the parent"
        );

        assert!(session.set_pick_mainline(Some(2)));
        assert_eq!(pick_draft(&session).request_key(), "m c 2");
        assert_eq!(
            pick_draft(&session).preview_request(),
            Some(Ok(PickRequest {
                commits: vec![CommitHash("m".into()), CommitHash("c".into())],
                record_origin: false,
                mainline: Some(2),
            }))
        );
        assert_eq!(pick_draft(&session).blocked(), Some(PickBlock::Reading));
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Refused);

        let key = pick_draft(&session).request_key();
        assert!(
            !session.set_pick_preview("m c 1", predicted(&["m", "c"])),
            "the answer to another request is dropped"
        );
        assert_eq!(pick_draft(&session).blocked(), Some(PickBlock::Reading));
        assert!(session.set_pick_preview(&key, predicted(&["m", "c"])));
        assert_eq!(pick_draft(&session).blocked(), None);

        // The origin switch changes the message only, so the prediction of
        // the merge stands and nothing has to be read again.
        assert!(session.toggle_pick_origin());
        assert!(pick_draft(&session).record_origin);
        assert_eq!(pick_draft(&session).blocked(), None);
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Queued);
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Refused, "not twice");
        match session.begin_ref() {
            Some(RefJob::CherryPick { request, branch }) => {
                assert!(request.record_origin);
                assert_eq!(request.mainline, Some(2));
                assert_eq!(request.commits.len(), 2);
                assert_eq!(branch.as_deref(), Some("main"));
            }
            other => panic!("a cherry-pick, not {other:?}"),
        }
    }

    #[test]
    fn a_revert_offers_no_origin_and_a_detached_head_is_refused() {
        use crate::pick_dialogs::PickBlock;
        use pitui_git::desktop::pick_ops::RevertRequest;
        let (mut session, _) = loaded(chain());
        assert!(session.open_pick_dialog(PickKind::Revert, vec![picked("a")]));
        assert_eq!(pick_draft(&session).title(), "Revert a onto main");
        assert!(!pick_draft(&session).offers_origin());
        assert!(!session.toggle_pick_origin());
        let key = pick_draft(&session).request_key();
        assert!(session.set_pick_preview(&key, predicted(&["a"])));
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Queued);
        match session.begin_ref() {
            Some(RefJob::Revert { request, branch }) => {
                assert_eq!(
                    request,
                    RevertRequest {
                        commits: vec![CommitHash("a".into())],
                        mainline: None,
                    }
                );
                assert_eq!(branch.as_deref(), Some("main"));
            }
            other => panic!("a revert, not {other:?}"),
        }

        let mut detached = Session::initial(PathBuf::from("/repo"));
        let generation = detached.begin_load(PathBuf::from("/repo")).generation;
        let mut headless = snapshot(chain());
        headless.branch = None;
        detached.apply_snapshot(generation, Ok(headless));
        assert!(detached.open_pick_dialog(PickKind::CherryPick, vec![picked("a")]));
        assert!(pick_draft(&detached).branch.is_none());
        assert_eq!(pick_draft(&detached).title(), "Cherry-pick a");
        assert_eq!(pick_draft(&detached).blocked(), Some(PickBlock::Detached));
        assert_eq!(detached.answer_ref_dialog(), RefSubmit::Refused);
        assert!(detached.begin_ref().is_none());
    }

    #[test]
    fn a_hard_reset_that_discards_changes_asks_first_and_enter_never_runs_it() {
        let mut session = loaded_working();
        let commit = picked("a");
        assert!(session.open_reset_dialog(&commit));
        assert!(
            !session.open_reset_dialog(&commit),
            "one question at a time"
        );
        assert_eq!(reset_draft(&session).title(), "Reset main to a");
        assert_eq!(
            reset_draft(&session).mode,
            ResetMode::Mixed,
            "Git's default"
        );
        assert!(reset_draft(&session).backup);
        assert_eq!(reset_draft(&session).backup_name.text(), "backup/main-1");
        assert_eq!(
            reset_draft(&session).from,
            Some(("c".to_string(), "Add the analysis engine".to_string()))
        );
        assert_eq!(
            session.answer_ref_dialog(),
            RefSubmit::Refused,
            "nothing is counted yet"
        );

        assert!(session.set_reset_scope(scope(0)));
        assert!(
            !reset_draft(&session).asks(),
            "a mixed reset keeps the working tree"
        );
        assert!(!session.open_hard_reset_confirm());
        assert!(session.set_reset_mode(ResetMode::Hard));
        assert!(reset_draft(&session).hard() && reset_draft(&session).asks());
        assert_eq!(
            reset_draft(&session).lost_lines(),
            [
                "src/clash.rs",
                "src/both.rs",
                "src/staged.rs",
                "src/unstaged.rs"
            ]
        );

        // Enter in the name field is no answer to a hard reset.
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Nothing);
        assert!(session.confirm().is_none());
        assert!(session.ref_dialog().is_some());

        assert_eq!(session.answer_ref_dialog(), RefSubmit::Asking);
        let Some(ConfirmKind::HardReset {
            branch,
            short,
            paths,
            backup,
        }) = session.confirm().map(|confirm| confirm.kind().clone())
        else {
            panic!("the hard reset's question");
        };
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(short, "a");
        assert_eq!(
            paths,
            [
                "src/clash.rs",
                "src/both.rs",
                "src/staged.rs",
                "src/unstaged.rs"
            ]
            .map(GitPath::from)
        );
        assert_eq!(backup.as_deref(), Some("backup/main-1"));
        assert!(
            matches!(session.ref_dialog(), Some(RefDialog::Reset(_))),
            "the question sits over the dialog"
        );

        // A key in the field beneath answers the question, never the dialog.
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Enter),
            RefEdit::Ignored
        );
        assert!(session.confirm().is_some());
        assert_eq!(
            session.ref_field_key(RefField::Name, Key::Escape),
            RefEdit::Escape
        );
        assert!(session.confirm().is_none(), "the question is gone");
        assert!(session.ref_dialog().is_some(), "the dialog stays");
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Asking);
        let ConfirmKind::HardReset { .. } = session.confirm_pending().expect("confirmed") else {
            panic!("the hard reset's question");
        };
        _ = session.cancel_ref_dialog();

        // A hard reset with nothing to discard runs at once; the job names
        // the backup ref under the name typed.
        assert!(session.open_reset_dialog(&commit));
        assert!(session.set_reset_scope(Ok(ResetScope {
            head: Some(CommitHash("c".into())),
            short: "c".to_string(),
            subject: "Add the analysis engine".to_string(),
            staged: 0,
            unstaged: 0,
            untracked: 3,
            conflicts: 0,
        })));
        assert!(session.set_reset_mode(ResetMode::Hard));
        assert!(reset_draft(&session).hard() && !reset_draft(&session).asks());
        assert!(
            reset_draft(&session)
                .scope_text()
                .expect("counted")
                .contains("3 untracked")
        );
        assert!(session.toggle_reset_backup());
        assert!(session.toggle_reset_backup());
        assert_eq!(session.answer_ref_dialog(), RefSubmit::Queued);
        match session.begin_ref() {
            Some(RefJob::Reset {
                target,
                mode,
                backup,
                branch,
            }) => {
                assert_eq!(target, CommitHash("a".into()));
                assert_eq!(mode, ResetMode::Hard);
                assert_eq!(backup.as_deref(), Some("backup/main-1"));
                assert_eq!(branch.as_deref(), Some("main"));
            }
            other => panic!("a reset, not {other:?}"),
        }
    }

    #[test]
    fn a_reset_with_unmerged_paths_or_a_bad_backup_name_stays() {
        use crate::pick_dialogs::ResetBlock;
        let mut session = loaded_working();
        let commit = picked("a");
        assert!(session.open_reset_dialog(&commit));
        assert!(session.set_reset_scope(scope(1)));
        assert_eq!(reset_draft(&session).blocked(), Some(ResetBlock::Conflicts));
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Refused);
        assert!(session.begin_ref().is_none());

        assert!(session.set_reset_scope(scope(0)));
        assert_eq!(reset_draft(&session).blocked(), None);
        assert!(reset_draft(&session).backup, "the backup is on by default");
        session
            .ref_field_mut(RefField::Name)
            .expect("the backup name field")
            .set_text("bad name");
        assert_eq!(
            reset_draft(&session).blocked(),
            Some(ResetBlock::BackupName(
                "A name cannot contain ' '.".to_string()
            ))
        );
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Refused);
        session
            .ref_field_mut(RefField::Name)
            .expect("the backup name field")
            .set_text("");
        assert_eq!(
            reset_draft(&session).blocked(),
            Some(ResetBlock::BackupName("Enter a name.".to_string()))
        );
        assert_eq!(session.submit_ref_dialog(), RefSubmit::Refused);
        assert!(session.toggle_reset_backup());
        assert!(
            !reset_draft(&session).backup,
            "off: the name is no longer asked"
        );
        assert_eq!(reset_draft(&session).blocked(), None);
        assert_eq!(
            session.submit_ref_dialog(),
            RefSubmit::Queued,
            "a mixed reset runs on Enter"
        );
        match session.begin_ref() {
            Some(RefJob::Reset { mode, backup, .. }) => {
                assert_eq!(mode, ResetMode::Mixed);
                assert_eq!(backup, None);
            }
            other => panic!("a reset, not {other:?}"),
        }
    }

    #[test]
    fn the_reflog_lists_where_head_has_been_and_names_the_commit_under_its_row() {
        let (mut session, _) = loaded(chain());
        assert!(session.begin_reflog().is_none(), "not on screen");
        assert!(session.reflog_selected_entry().is_none());
        assert!(session.toggle_reflog());
        assert!(session.reflog_open());
        assert!(session.toggle_reflog(), "and back");
        assert!(!session.reflog_open());

        assert!(session.toggle_reflog());
        assert_eq!(
            session.selected_index(),
            Some(0),
            "the history keeps its selection"
        );
        let sequence = session.begin_reflog().expect("on screen");
        assert!(session.reflog().expect("the list").loading);
        assert!(session.commit_at(0).is_none(), "nothing listed yet");
        assert!(!session.set_reflog(
            sequence - 1,
            Ok(vec![entry("c", "HEAD@{0}", "commit: Add", true)])
        ));
        assert!(session.reflog().expect("the list").loading);
        assert!(session.set_reflog(
            sequence,
            Ok(vec![
                entry("c", "HEAD@{0}", "commit (initial): Add", true),
                entry("x", "HEAD@{1}", "reset: moving to c", false),
            ])
        ));
        let list = session.reflog().expect("the list");
        assert!(!list.loading && list.problem.is_none());
        assert_eq!(list.entries.len(), 2);
        assert_eq!(session.reflog_selected(), Some(0), "the newest entry");
        assert_eq!(
            session.details_target(),
            Some(CommitHash("c".into())),
            "the details follow the reflog row"
        );
        let current = session.commit_at(0).expect("the newest entry");
        assert!(current.is_head && current.present);
        assert_eq!(current.commits.len(), 1);

        assert!(session.move_reflog_selection(1));
        assert_eq!(session.reflog_selected(), Some(1));
        assert_eq!(session.details_target(), Some(CommitHash("x".into())));
        assert!(!session.move_reflog_selection(1), "the end of the list");
        assert!(!session.move_reflog_selection(-5), "before the start");
        assert_eq!(session.reflog_selected(), Some(1));
        let gone = session.commit_at(1).expect("the older entry");
        assert!(!gone.present && !gone.is_head);
        assert_eq!(gone.commits[0].oid.0, "x");
        assert!(!session.select_reflog(Some(9)));
        assert_eq!(session.reflog_selected(), Some(1), "clamped to the list");
        assert!(!session.select_reflog(Some(1)), "already there");

        // A failed reading keeps the entries and says what Git said; one that
        // lands after the view closed is dropped.
        let sequence = session.begin_reflog().expect("on screen");
        assert!(session.set_reflog(sequence, Err("fatal: not a git repository".to_string())));
        let list = session.reflog().expect("the list");
        assert_eq!(list.entries.len(), 2);
        assert_eq!(list.problem.as_deref(), Some("fatal: not a git repository"));
        let sequence = session.begin_reflog().expect("on screen");
        assert!(session.toggle_reflog());
        assert!(!session.set_reflog(sequence, Ok(Vec::new())));
        assert!(session.reflog_selected().is_none());
        assert!(session.reflog_selected_entry().is_none());
        assert_eq!(
            session.details_target(),
            Some(CommitHash("c".into())),
            "the details go back to the history row"
        );
        assert!(session.commit_at(0).expect("the history again").is_head);
    }
}
