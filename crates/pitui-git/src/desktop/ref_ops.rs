//! Branch and tag operations of the desktop client's ref panel and branch
//! picker: [`branch_states`] lists the local branches with their upstream
//! state, [`create_branch`], [`rename_branch`] and [`delete_branches`] move
//! branch refs, [`switch`] checks out a branch, a remote branch, a commit or a
//! tag with the local changes carried or stashed, [`set_upstream`] and
//! [`unset_upstream`] edit what a branch tracks, and [`create_tag`],
//! [`tag_details`] and [`delete_tags`] do the same for tags. Pushing, pulling
//! and fast-forwarding are in [`super::sync_ops`].
//!
//! Every name reaches Git the way Git itself judges names: a branch, tag or
//! upstream name passes `git check-ref-format --branch` first ([`check_name`]),
//! which refuses a leading `-`, `..`, `~`, `^`, `:`, a space, a leading dot, a
//! trailing slash and `.lock` with Git's own sentence, and a full ref name
//! passes `git check-ref-format` once it is seen to start with `refs/`, since
//! without `--branch` the command reads a leading `-` as an option and takes no
//! `--` at all. A commit is only ever a complete object id. Nothing here hands
//! Git a revision, a range or a path, and `--` ends the options of every
//! subcommand that has it.
//!
//! What this module refuses before Git runs, from state it read itself: the
//! current branch and a branch checked out in another worktree are not deleted;
//! a branch is not created, renamed or switched onto a name that exists or
//! that is not there; an upstream is not set to a ref that is not there.
//! Everything else is what Git said, as [`RefError::Git`]. [`switch`] never
//! passes `--force` or `--discard-changes`: Git's own refusal to overwrite
//! local changes comes back as [`SwitchError::LocalChanges`] with the
//! repository as it was, and a switch that stashed puts the stash back whether
//! the switch worked or not. A stash that cannot be put back stays in the
//! stash list and is reported as [`Restore::Conflict`].

use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
};

use pitui_core::CommitHash;

use crate::GitFailure;

use super::{full_oid, is_full_oid, line, lossy, optional, path_from_bytes, run_git, status};

/// The listing every branch action reads, one `git for-each-ref` over the local
/// branches: full ref, short name, commit id, upstream ref, upstream relation
/// and the worktree the branch is checked out in, each NUL-terminated.
///
/// `%(upstream:track,nobracket)` is the relation in words — `ahead 1`,
/// `ahead 1, behind 2`, `gone`, and nothing when up to date. `trackshort` says
/// less: `>`, `<>`, `=` and nothing at all for a gone upstream, with no counts.
/// Git has had the `nobracket` form since 2.13.
const BRANCH_STATE_FORMAT: &str = "--format=%(refname)%00%(refname:short)%00%(objectname)%00%(upstream)%00%(upstream:track,nobracket)%00%(worktreepath)%00";
const BRANCH_STATE_FIELDS: usize = 6;

/// What a failure of the listing names: the format is long, and the reason is
/// in what came back rather than in what was asked for.
const LIST_COMMAND: &str = "git for-each-ref --format=<branch state> refs/heads";

/// One tag as `git for-each-ref` describes it: its ref, the kind of object the
/// ref points at (`tag` for an annotated tag, the commit itself otherwise),
/// who tagged, when, the whole message, the commit an annotated tag peels to,
/// and the object the ref itself points at, each NUL-terminated.
const TAG_DETAILS_FORMAT: &str = "--format=%(refname)%00%(objecttype)%00%(taggername)%00%(taggerdate:iso8601-strict)%00%(contents)%00%(*objectname)%00%(objectname)%00";
const TAG_DETAILS_FIELDS: usize = 7;
const TAG_DETAILS_COMMAND: &str = "git for-each-ref --format=<tag details> refs/tags/<name>";

/// The commands the refusals before Git name.
const CREATE_COMMAND: &str = "git branch --track|--no-track <name> <start>";
const SWITCH_COMMAND: &str = "git switch <branch>";
const TAG_COMMAND: &str = "git tag [-a --cleanup=strip -F -] <name> <commit>";

/// How `git switch` says it would overwrite local changes. Both of its
/// spellings end with it, the one about modified tracked files and the one
/// about untracked files the target holds.
const OVERWRITTEN_BY_CHECKOUT: &str = "would be overwritten by checkout";

/// The prefix of the stash entries a switch makes, so the stash list shows
/// which client made an entry and what for.
const STASH_MESSAGE: &str = "pitui: switch to";

/// What a local branch's upstream is to it, as the sidebar and toolbar show it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Track {
    /// No upstream is configured.
    None,
    UpToDate,
    Ahead(u32),
    Behind(u32),
    Diverged {
        ahead: u32,
        behind: u32,
    },
    /// The configured upstream ref no longer exists (the remote branch was deleted).
    Gone,
}

/// A local branch with everything the sidebar and the ref actions need.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BranchState {
    /// Short name, e.g. `feature/x`.
    pub name: String,
    /// `refs/heads/<name>`.
    pub full_ref: String,
    pub head: CommitHash,
    /// Full ref name of the configured upstream (`refs/remotes/origin/main`),
    /// present even when [`Track::Gone`].
    pub upstream: Option<String>,
    pub track: Track,
    /// The worktree this branch is checked out in, when it is checked out
    /// anywhere (this one included).
    pub worktree: Option<PathBuf>,
}

/// Lists the local branches of the worktree at `root` in Git's ref name order,
/// each with its upstream relation and the worktree it is checked out in.
///
/// The numbers describe the remote-tracking refs the repository holds, that is
/// the last fetch, not the remote: nothing here talks to the network. Anything
/// unexpected in Git's answer is a failure naming the command, never a row
/// with made-up numbers.
pub fn branch_states(root: &Path) -> Result<Vec<BranchState>, GitFailure> {
    let output = run_git(
        root,
        ["for-each-ref", BRANCH_STATE_FORMAT, "refs/heads"],
        &[0],
        &[],
    )?;
    records(LIST_COMMAND, &output.stdout, BRANCH_STATE_FIELDS)?
        .into_iter()
        .map(branch_state)
        .collect()
}

/// One row of [`branch_states`].
fn branch_state(fields: Vec<&[u8]>) -> Result<BranchState, GitFailure> {
    let [full_ref, name, head, upstream, relation, worktree] = fields.as_slice() else {
        return Err(malformed(LIST_COMMAND));
    };
    Ok(BranchState {
        name: lossy(name),
        full_ref: lossy(full_ref),
        head: full_oid(LIST_COMMAND, &lossy(head))?,
        upstream: (!upstream.is_empty()).then(|| lossy(upstream)),
        track: track(upstream, relation)?,
        worktree: (!worktree.is_empty()).then(|| path_from_bytes(worktree)),
    })
}

/// The relation `%(upstream:track,nobracket)` put into words: nothing at all
/// with no upstream, nothing with an upstream everything agrees with, `gone`
/// for an upstream that is no longer there, and ahead and behind counts
/// otherwise — one of them, or both.
fn track(upstream: &[u8], relation: &[u8]) -> Result<Track, GitFailure> {
    let relation = lossy(relation);
    if relation.is_empty() {
        return Ok(if upstream.is_empty() {
            Track::None
        } else {
            Track::UpToDate
        });
    }
    // A relation without an upstream is nothing Git prints; neither is a word
    // it does not say, a count that is not a number, or the same count twice.
    if relation == "gone" {
        return if upstream.is_empty() {
            Err(malformed(LIST_COMMAND))
        } else {
            Ok(Track::Gone)
        };
    }
    if upstream.is_empty() {
        return Err(malformed(LIST_COMMAND));
    }
    let mut ahead = None;
    let mut behind = None;
    for part in relation.split(", ") {
        let Some((word, count)) = part.split_once(' ') else {
            return Err(malformed(LIST_COMMAND));
        };
        let count = count.parse().map_err(|_| malformed(LIST_COMMAND))?;
        let slot = match word {
            "ahead" => &mut ahead,
            "behind" => &mut behind,
            _ => return Err(malformed(LIST_COMMAND)),
        };
        if slot.replace(count).is_some() {
            return Err(malformed(LIST_COMMAND));
        }
    }
    match (ahead, behind) {
        (Some(ahead), None) => Ok(Track::Ahead(ahead)),
        (None, Some(behind)) => Ok(Track::Behind(behind)),
        (Some(ahead), Some(behind)) => Ok(Track::Diverged { ahead, behind }),
        (None, None) => Err(malformed(LIST_COMMAND)),
    }
}

/// Why an operation on a ref did not happen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RefError {
    /// `name` failed `git check-ref-format`; `reason` is Git's one line,
    /// without its `fatal:` prefix.
    Invalid {
        name: String,
        reason: String,
    },
    /// A ref of that name already exists.
    Exists {
        name: String,
    },
    /// No ref of that name, and no commit a full object id named.
    Missing {
        name: String,
    },
    /// The ref is the current branch of this worktree.
    Current {
        name: String,
    },
    /// The branch is checked out in another worktree at `path`.
    InWorktree {
        name: String,
        path: PathBuf,
    },
    Git(GitFailure),
}

impl RefError {
    /// The failure as the sentence a notice shows, the same text [`Display`]
    /// prints.
    pub fn message(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for RefError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid { reason, .. } => write!(formatter, "{reason}"),
            Self::Exists { name } => write!(formatter, "\"{name}\" already exists"),
            Self::Missing { name } => write!(formatter, "\"{name}\" does not exist"),
            Self::Current { name } => write!(formatter, "\"{name}\" is the current branch"),
            Self::InWorktree { name, path } => write!(
                formatter,
                "\"{name}\" is checked out in the worktree at {}",
                path.display()
            ),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for RefError {}

impl From<GitFailure> for RefError {
    /// A Git that could not be run at all, or that refused, is reported as
    /// what it said.
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Checks `name` as Git judges a branch name (`git check-ref-format --branch`),
/// which is also how it judges a tag name and the `remote/name` of an
/// upstream; [`RefError::Invalid`] carries Git's sentence otherwise.
///
/// `--branch` reads the very next argument as the name whatever it starts
/// with, so a leading `-` is refused as a name and never read as an option.
/// It also expands `@{-1}` to the branch that names, which is not the name
/// asked for, so an answer other than `name` is refused too.
pub fn check_name(root: &Path, name: &str) -> Result<(), RefError> {
    let output = run_git(
        root,
        ["check-ref-format", "--branch", name],
        &[0, 1, 128],
        &[],
    )?;
    if output.status.success() {
        let printed = line(&output.stdout);
        return if printed == name {
            Ok(())
        } else {
            Err(RefError::Invalid {
                name: name.to_string(),
                reason: format!("'{name}' names the branch '{printed}'"),
            })
        };
    }
    let mut reason = first_line(&output.stderr);
    if let Some(rest) = reason.strip_prefix("fatal: ") {
        reason = rest.to_string();
    }
    if reason.is_empty() {
        reason = format!("'{name}' is not a valid branch name");
    }
    Err(RefError::Invalid {
        name: name.to_string(),
        reason,
    })
}

/// A full ref name, which has to start with `refs/` and pass
/// `git check-ref-format` besides. The prefix is judged here because without
/// `--branch` the command reads a leading `-` as an option and takes no `--`,
/// and a name behind the prefix can never start with one; its exit status 1
/// prints nothing, so the reason is this module's own.
pub(super) fn check_full_ref(root: &Path, full: &str) -> Result<(), RefError> {
    let invalid = |reason: &str| RefError::Invalid {
        name: full.to_string(),
        reason: reason.to_string(),
    };
    if !full.starts_with("refs/") {
        return Err(invalid(
            "is not a full ref name: it does not start with refs/",
        ));
    }
    match run_git(root, ["check-ref-format", full], &[0, 1], &[]) {
        Ok(output) if output.status.success() => Ok(()),
        Ok(_) => Err(invalid("is not a valid ref name")),
        Err(failure) => Err(RefError::Git(failure)),
    }
}

/// Whether a local branch called `name` exists.
///
/// An impossible name reports `false` like a missing one: `git show-ref
/// --verify` answers "no such ref" for both and runs nothing else.
pub fn branch_exists(root: &Path, name: &str) -> Result<bool, GitFailure> {
    ref_exists(root, &format!("refs/heads/{name}"))
}

/// Whether a tag called `name` exists; an impossible name is `false`, as in
/// [`branch_exists`].
pub fn tag_exists(root: &Path, name: &str) -> Result<bool, GitFailure> {
    ref_exists(root, &format!("refs/tags/{name}"))
}

/// `git show-ref --verify --quiet <ref>`: exit status 1 means no such ref.
pub(super) fn ref_exists(root: &Path, full: &str) -> Result<bool, GitFailure> {
    let output = run_git(
        root,
        ["show-ref", "--verify", "--quiet", full],
        &[0, 1],
        &[],
    )?;
    Ok(output.status.success())
}

/// Whether the complete object id `oid` names a commit, the one thing a branch
/// starts from and a tag of this module points at. An id that names nothing,
/// or a blob or a tree, is `false`.
fn commit_exists(root: &Path, oid: &str) -> Result<bool, GitFailure> {
    let output = run_git(
        root,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{oid}^{{commit}}"),
        ],
        &[0, 1],
        &[],
    )?;
    Ok(output.status.success())
}

/// Refuses an object id that is not complete, before anything is run.
fn require_full_oid(command: &str, oid: &CommitHash) -> Result<(), GitFailure> {
    if is_full_oid(&oid.0) {
        return Ok(());
    }
    Err(GitFailure::new(
        command,
        format!(
            "Expected a full 40 or 64 digit commit id, got {:?}; no Git command was run",
            oid.0
        ),
    ))
}

/// Where a new branch starts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Start {
    /// At whatever `HEAD` names, a branch or a detached commit.
    Head,
    /// At the commit a full object id names.
    Commit(CommitHash),
    /// At a full ref name, a branch, a remote-tracking ref or a tag.
    Ref(String),
}

/// Creates the local branch `name` at `start`.
///
/// `track` sets the upstream when `start` is a remote-tracking ref, and never
/// otherwise: Git refuses to track a tag or a commit, and `--no-track` is
/// passed in every other case so `branch.autoSetupMerge` cannot make the new
/// branch track something the client did not ask for. A name that exists, an
/// invalid name and a start that is not there are refused before Git runs.
pub fn create_branch(root: &Path, name: &str, start: &Start, track: bool) -> Result<(), RefError> {
    check_name(root, name)?;
    if branch_exists(root, name)? {
        return Err(RefError::Exists {
            name: name.to_string(),
        });
    }
    let (point, remote_tracking) = match start {
        Start::Head => (OsString::from("HEAD"), false),
        Start::Commit(oid) => {
            require_full_oid(CREATE_COMMAND, oid)?;
            if !commit_exists(root, &oid.0)? {
                return Err(RefError::Missing {
                    name: oid.0.clone(),
                });
            }
            (OsString::from(oid.0.clone()), false)
        }
        Start::Ref(full) => {
            check_full_ref(root, full)?;
            if !ref_exists(root, full)? {
                return Err(RefError::Missing { name: full.clone() });
            }
            (
                OsString::from(full.clone()),
                full.starts_with("refs/remotes/"),
            )
        }
    };
    let tracking = if track && remote_tracking {
        "--track"
    } else {
        "--no-track"
    };
    run_git(
        root,
        [
            OsString::from("branch"),
            OsString::from(tracking),
            OsString::from("--"),
            // `git branch` takes the new name first and the start after it.
            OsString::from(name),
            point,
        ],
        &[0],
        &[],
    )
    .map(|_| ())
    .map_err(RefError::Git)
}

/// Renames the local branch `old` to `new` with `git branch -m`, which moves
/// the branch's configuration and reflog along. `HEAD` follows when `old` is
/// the current branch, and so does the `HEAD` of any other worktree that has
/// it checked out (Git has done that since 2.9). A `new` that exists or is
/// not valid is refused before Git runs, and so is an `old` that is not there;
/// renaming a branch to the name it has is nothing.
pub fn rename_branch(root: &Path, old: &str, new: &str) -> Result<(), RefError> {
    check_name(root, old)?;
    check_name(root, new)?;
    if !branch_exists(root, old)? {
        return Err(RefError::Missing {
            name: old.to_string(),
        });
    }
    if old != new && branch_exists(root, new)? {
        return Err(RefError::Exists {
            name: new.to_string(),
        });
    }
    run_git(root, ["branch", "-m", "--", old, new], &[0], &[])
        .map(|_| ())
        .map_err(RefError::Git)
}

/// Which branches a deletion names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Which {
    /// Local branches, `refs/heads/<name>`.
    Local,
    /// Remote-tracking refs, `refs/remotes/<name>` as `origin/<name>`: what the
    /// repository last fetched, never anything on the remote itself.
    RemoteTracking,
}

/// The outcome of one deletion in a batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Deletion {
    pub name: String,
    /// What Git said when it refused, its stderr as it printed it.
    pub result: Result<(), String>,
}

/// Deletes each of `names` with its own `git branch -d`, or `-D` when `force`
/// is set, so that every one has its own outcome.
///
/// For local branches, the current one and one checked out in another worktree
/// are refused before Git runs, and so is a name that is not there or not
/// valid; an unmerged branch is Git's own refusal, which `force` overrides.
/// Remote-tracking deletions only remove what the repository fetched: the
/// branch on the remote stays, and is back with the next fetch.
pub fn delete_branches(
    root: &Path,
    names: &[String],
    which: Which,
    force: bool,
) -> Result<Vec<Deletion>, GitFailure> {
    let current = if which == Which::Local {
        optional(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])?
    } else {
        None
    };
    let states = if which == Which::Local {
        Some(branch_states(root)?)
    } else {
        None
    };
    Ok(names
        .iter()
        .map(|name| Deletion {
            name: name.clone(),
            result: delete_branch(
                root,
                name,
                which,
                force,
                current.as_deref(),
                states.as_deref(),
            ),
        })
        .collect())
}

fn delete_branch(
    root: &Path,
    name: &str,
    which: Which,
    force: bool,
    current: Option<&str>,
    states: Option<&[BranchState]>,
) -> Result<(), String> {
    // Every name is checked first, so nothing that starts with `-` reaches Git.
    check_name(root, name).map_err(|error| error.message())?;
    let flag = if force { "-D" } else { "-d" };
    let deleted = match which {
        Which::RemoteTracking => {
            return run_git(root, ["branch", "-r", flag, "--", name], &[0], &[])
                .map(|_| ())
                .map_err(|failure| failure.stderr);
        }
        Which::Local => {
            if current == Some(name) {
                return Err(RefError::Current {
                    name: name.to_string(),
                }
                .message());
            }
            // The current branch was refused above, so a worktree here is another one.
            let Some(state) =
                states.and_then(|states| states.iter().find(|state| state.name == name))
            else {
                return Err(RefError::Missing {
                    name: name.to_string(),
                }
                .message());
            };
            if let Some(path) = &state.worktree {
                return Err(RefError::InWorktree {
                    name: name.to_string(),
                    path: path.clone(),
                }
                .message());
            }
            run_git(root, ["branch", flag, "--", name], &[0], &[])
        }
    };
    deleted.map(|_| ()).map_err(|failure| failure.stderr)
}

/// Makes `branch` track `upstream` (`origin/main`), which has to be a ref the
/// repository holds: a remote-tracking ref, or a local branch. Git's own name
/// lookup would take a local branch called `origin/main` over the remote one
/// when both exist, so the full ref is what reaches Git; a remote-tracking ref
/// is preferred over a local branch of the same name.
pub fn set_upstream(root: &Path, branch: &str, upstream: &str) -> Result<(), RefError> {
    check_name(root, branch)?;
    check_name(root, upstream)?;
    if !branch_exists(root, branch)? {
        return Err(RefError::Missing {
            name: branch.to_string(),
        });
    }
    let remote_tracking = format!("refs/remotes/{upstream}");
    let full = if ref_exists(root, &remote_tracking)? {
        remote_tracking
    } else if ref_exists(root, &format!("refs/heads/{upstream}"))? {
        format!("refs/heads/{upstream}")
    } else {
        return Err(RefError::Missing {
            name: upstream.to_string(),
        });
    };
    run_git(
        root,
        ["branch", &format!("--set-upstream-to={full}"), "--", branch],
        &[0],
        &[],
    )
    .map(|_| ())
    .map_err(RefError::Git)
}

/// Takes the upstream away from `branch`. Git refuses a branch that has none,
/// which comes back as [`RefError::Git`].
pub fn unset_upstream(root: &Path, branch: &str) -> Result<(), RefError> {
    check_name(root, branch)?;
    if !branch_exists(root, branch)? {
        return Err(RefError::Missing {
            name: branch.to_string(),
        });
    }
    run_git(
        root,
        ["branch", "--unset-upstream", "--", branch],
        &[0],
        &[],
    )
    .map(|_| ())
    .map_err(RefError::Git)
}

/// What [`switch`] checks out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SwitchTarget {
    /// An existing local branch, by short name.
    Branch(String),
    /// `remote/name`: switches to the local `name` when it exists, otherwise
    /// creates it tracking `remote/name`.
    RemoteBranch { remote: String, name: String },
    /// Detached at a full object id.
    Commit(CommitHash),
    /// Detached at the commit the tag points at.
    Tag(String),
}

/// What happens to the local changes a switch would carry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Changes {
    /// Git carries them along when they do not conflict with the target, and
    /// refuses the switch otherwise.
    Carry,
    /// They are stashed first and put back after the switch, so a conflicting
    /// change does not stop it.
    Stash,
}

/// What happened to a stash a switch made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Restore {
    /// The switch made no stash.
    NotNeeded,
    /// The stash was applied and dropped.
    Restored,
    /// `git stash pop` failed; the entry stays in the stash list and `message`
    /// is Git's line saying why — a merge conflict, or a file in the way.
    Conflict(String),
}

/// What [`switch`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SwitchReport {
    /// Short name of the branch now checked out, `None` when detached.
    pub branch: Option<String>,
    pub head: CommitHash,
    /// A stash entry was made for this switch; it is put back before this
    /// report exists, or kept when that failed.
    pub stashed: bool,
    pub restore: Restore,
}

/// Why a switch did not happen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SwitchError {
    /// The target was refused before Git ran, or Git refused it for a reason
    /// of its own; the repository is as it was.
    Ref(RefError),
    /// Git refused because local changes would be overwritten; nothing changed.
    /// The text is Git's first error line.
    LocalChanges(String),
    /// Git failed; `restored` says whether a stash taken for this switch was
    /// put back. It is `false` when none was taken, and when putting it back
    /// failed, in which case the entry stays in the stash list.
    Git { failure: GitFailure, restored: bool },
}

impl fmt::Display for SwitchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ref(error) => write!(formatter, "{error}"),
            Self::LocalChanges(line) => write!(formatter, "Nothing was switched. {line}"),
            Self::Git { failure, restored } => {
                write!(formatter, "{failure}")?;
                if *restored {
                    write!(formatter, "; the stash was put back")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for SwitchError {}

impl From<GitFailure> for SwitchError {
    /// A failure before or after the switch itself: no stash of this switch is
    /// left to put back, or the report says so separately.
    fn from(failure: GitFailure) -> Self {
        Self::Git {
            failure,
            restored: false,
        }
    }
}

impl From<RefError> for SwitchError {
    fn from(error: RefError) -> Self {
        Self::Ref(error)
    }
}

/// Checks out `target` in the worktree at `root`.
///
/// The target is checked first: names as [`check_name`] judges them, and a
/// branch, remote-tracking ref, tag or commit that is not there is
/// [`RefError::Missing`] before anything changes. With [`Changes::Stash`] and
/// a working tree that has changes, `git stash push --include-untracked` puts
/// them away first — whether an entry was made is read from the stash tip
/// having moved, since Git exits 0 and saves nothing when it finds nothing to
/// save — and the entry is put back after the switch whether it worked or not.
/// A pop that fails leaves the entry in the stash list and is reported as
/// [`Restore::Conflict`]; the switch itself still counts. The refusal of a
/// conflicting change under [`Changes::Carry`] is [`SwitchError::LocalChanges`]
/// with nothing changed.
pub fn switch(
    root: &Path,
    target: &SwitchTarget,
    changes: Changes,
) -> Result<SwitchReport, SwitchError> {
    let (args, label) = prepare_switch(root, target)?;
    let mut stashed = false;
    if changes == Changes::Stash && !status(root)?.is_empty() {
        let before = stash_tip(root)?;
        run_git(
            root,
            [
                "stash",
                "push",
                "--include-untracked",
                "--message",
                &format!("{STASH_MESSAGE} {label}"),
            ],
            &[0],
            &[],
        )?;
        stashed = stash_tip(root)?.as_ref() != before.as_ref();
    }
    let switched = run_git(root, &args, &[0], &[]);
    // The stash goes back whatever came of the switch, so the working tree the
    // user left is never left in the stash list by a switch that did not happen.
    let restore = if stashed {
        pop(root)
    } else {
        Restore::NotNeeded
    };
    if let Err(failure) = switched {
        // After a stash the working tree was clean, so this refusal can only
        // be about changes Git carried; a stash that could not be put back is
        // reported by `restore` in the other arm, and as `restored` here.
        if !stashed && failure.stderr.contains(OVERWRITTEN_BY_CHECKOUT) {
            return Err(SwitchError::LocalChanges(first_line(
                failure.stderr.as_bytes(),
            )));
        }
        return Err(SwitchError::Git {
            failure,
            restored: restore == Restore::Restored,
        });
    }
    let shown = "git rev-parse --verify --quiet HEAD";
    let branch = optional(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let head = optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?
        .map(|oid| full_oid(shown, &oid))
        .transpose()?
        .ok_or_else(|| GitFailure::new(shown, "HEAD names no commit after the switch"))?;
    Ok(SwitchReport {
        branch,
        head,
        stashed,
        restore,
    })
}

/// Checks the target and names the `git switch` that checks it out, with a
/// short label for the stash entry.
fn prepare_switch(root: &Path, target: &SwitchTarget) -> Result<(Vec<OsString>, String), RefError> {
    let switch_to = |name: &str| {
        vec![
            OsString::from("switch"),
            OsString::from("--"),
            OsString::from(name),
        ]
    };
    let detach_at = |point: String| {
        vec![
            OsString::from("switch"),
            OsString::from("--detach"),
            OsString::from("--"),
            OsString::from(point),
        ]
    };
    match target {
        // `git switch` takes a branch by short name: a full ref name it reads
        // as a commit to detach at. Where a tag has the same name, Git takes
        // the branch and says so in a warning.
        SwitchTarget::Branch(name) => {
            check_name(root, name)?;
            if !branch_exists(root, name)? {
                return Err(RefError::Missing { name: name.clone() });
            }
            Ok((switch_to(name), name.clone()))
        }
        SwitchTarget::RemoteBranch { remote, name } => {
            check_name(root, name)?;
            // The start point reaches Git as one argument, so it is judged as one name.
            let start = format!("{remote}/{name}");
            check_name(root, &start)?;
            if !ref_exists(root, &format!("refs/remotes/{start}"))? {
                return Err(RefError::Missing {
                    name: start.clone(),
                });
            }
            if branch_exists(root, name)? {
                return Ok((switch_to(name), name.clone()));
            }
            let args = [
                OsString::from("switch"),
                OsString::from("--create"),
                OsString::from(name),
                // Explicit, so the number of remotes holding the branch never decides.
                OsString::from("--track"),
                OsString::from("--"),
                OsString::from(start),
            ];
            Ok((args.to_vec(), name.clone()))
        }
        SwitchTarget::Commit(oid) => {
            require_full_oid(SWITCH_COMMAND, oid)?;
            if !commit_exists(root, &oid.0)? {
                return Err(RefError::Missing {
                    name: oid.0.clone(),
                });
            }
            Ok((detach_at(oid.0.clone()), oid.short().to_string()))
        }
        SwitchTarget::Tag(name) => {
            check_name(root, name)?;
            let full = format!("refs/tags/{name}");
            if !ref_exists(root, &full)? {
                return Err(RefError::Missing { name: name.clone() });
            }
            Ok((detach_at(full), name.clone()))
        }
    }
}

/// The stash tip, `None` while nothing is stashed.
fn stash_tip(root: &Path) -> Result<Option<String>, GitFailure> {
    optional(root, ["rev-parse", "--verify", "--quiet", "refs/stash"])
}

/// Puts the stash a switch made back. Exit status 1 means Git kept the entry —
/// a merge conflict, or local changes in the way — and did not drop it; the
/// sentence says which, from stdout or stderr, as Git says it.
fn pop(root: &Path) -> Restore {
    match run_git(root, ["stash", "pop"], &[0, 1], &[]) {
        Ok(output) if output.status.success() => Restore::Restored,
        Ok(output) => Restore::Conflict(problem(&output.stdout, &output.stderr)),
        Err(failure) => Restore::Conflict(problem(b"", failure.stderr.as_bytes())),
    }
}

/// Why `git stash pop` did not put the entry back: Git says it on stdout
/// (`CONFLICT (content): Merge conflict in <file>`) or on stderr (`error:
/// could not restore untracked files from stash`), so the first line of either
/// that is an error is the sentence, and otherwise the first line there is.
fn problem(stdout: &[u8], stderr: &[u8]) -> String {
    let lines: Vec<String> = stdout
        .split(|byte| *byte == b'\n')
        .chain(stderr.split(|byte| *byte == b'\n'))
        .map(|line| lossy(line).trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    lines
        .iter()
        .find(|line| line.starts_with("error:") || line.starts_with("CONFLICT"))
        .or_else(|| lines.first())
        .cloned()
        .unwrap_or_else(|| "git stash pop failed; the stash entry is kept".to_string())
}

/// Creates the tag `name` at the commit `target` names: a lightweight tag with
/// `message` unset, an annotated one otherwise, with the message read from
/// stdin so none of it is ever an argument, cleaned the way Git strips a
/// message (`--cleanup=strip`: no leading or trailing blank lines). An empty
/// message makes an annotated tag with an empty message, which Git accepts. A
/// name that exists or is not valid is refused before Git runs.
pub fn create_tag(
    root: &Path,
    name: &str,
    target: &CommitHash,
    message: Option<&str>,
) -> Result<(), RefError> {
    check_name(root, name)?;
    if tag_exists(root, name)? {
        return Err(RefError::Exists {
            name: name.to_string(),
        });
    }
    require_full_oid(TAG_COMMAND, target)?;
    if !commit_exists(root, &target.0)? {
        return Err(RefError::Missing {
            name: target.0.clone(),
        });
    }
    let created = match message {
        None => run_git(root, ["tag", "--", name, target.0.as_str()], &[0], &[]),
        Some(message) => run_git(
            root,
            [
                "tag",
                "-a",
                "--cleanup=strip",
                "-F",
                "-",
                "--",
                name,
                target.0.as_str(),
            ],
            &[0],
            message.as_bytes(),
        ),
    };
    created.map(|_| ()).map_err(RefError::Git)
}

/// One tag as the tag panel shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TagDetails {
    pub name: String,
    /// `refs/tags/<name>`.
    pub full_ref: String,
    /// The commit the tag points at, peeled when the tag is annotated.
    pub target: CommitHash,
    /// An annotated tag is an object of its own, with a tagger, a date and a
    /// message; a lightweight tag is the ref alone.
    pub annotated: bool,
    /// Who made the tag, for an annotated one.
    pub tagger: Option<String>,
    /// When the tag was made, in strict ISO 8601, for an annotated one.
    pub date: Option<String>,
    /// The whole message of an annotated tag, empty for a lightweight one.
    pub message: String,
}

/// Reads the tag `name`: whether it is annotated, who made it and when, its
/// message and the commit it points at. A tag that is not there is
/// [`RefError::Missing`].
pub fn tag_details(root: &Path, name: &str) -> Result<TagDetails, RefError> {
    check_name(root, name)?;
    let full = format!("refs/tags/{name}");
    // `for-each-ref` lists everything below a pattern too, so the record with
    // exactly this ref is the one read.
    let output = run_git(
        root,
        ["for-each-ref", TAG_DETAILS_FORMAT, full.as_str()],
        &[0],
        &[],
    )?;
    let record = records(TAG_DETAILS_COMMAND, &output.stdout, TAG_DETAILS_FIELDS)?
        .into_iter()
        .find(|fields| fields[0] == full.as_bytes())
        .ok_or(RefError::Missing {
            name: name.to_string(),
        })?;
    let [_, kind, tagger, date, contents, peeled, oid] = record.as_slice() else {
        return Err(RefError::Git(malformed(TAG_DETAILS_COMMAND)));
    };
    let annotated = *kind == b"tag";
    // A lightweight tag is the commit itself: `%(contents)` is the commit's
    // message there and `%(*objectname)` is empty, so nothing of either is read.
    let target = if annotated { peeled } else { oid };
    Ok(TagDetails {
        name: name.to_string(),
        full_ref: full,
        target: full_oid(TAG_DETAILS_COMMAND, &lossy(target))?,
        annotated,
        tagger: (annotated && !tagger.is_empty()).then(|| lossy(tagger)),
        date: (annotated && !date.is_empty()).then(|| lossy(date)),
        // The message as Git stores it ends with one newline; the record's own
        // terminator is not part of it.
        message: if annotated {
            line(contents)
        } else {
            String::new()
        },
    })
}

/// Deletes each of `names` with its own `git tag -d`, so that every one has
/// its own outcome; a name that is not valid or not there is Git's refusal.
pub fn delete_tags(root: &Path, names: &[String]) -> Result<Vec<Deletion>, GitFailure> {
    Ok(names
        .iter()
        .map(|name| Deletion {
            name: name.clone(),
            result: check_name(root, name)
                .map_err(|error| error.message())
                .and_then(|()| {
                    run_git(root, ["tag", "-d", "--", name], &[0], &[])
                        .map(|_| ())
                        .map_err(|failure| failure.stderr)
                }),
        })
        .collect())
}

/// Splits `for-each-ref` output into records of `count` NUL-terminated fields.
/// Git ends every record with a newline, which lands in front of the next
/// record's first field, so a newline inside a field — a worktree path can
/// hold one — breaks nothing. Any other shape is a failure naming the command.
fn records<'a>(
    command: &str,
    bytes: &'a [u8],
    count: usize,
) -> Result<Vec<Vec<&'a [u8]>>, GitFailure> {
    let Some(body) = bytes.strip_suffix(b"\n") else {
        return if bytes.is_empty() {
            Ok(Vec::new())
        } else {
            Err(malformed(command))
        };
    };
    let mut pieces = body.split(|byte| *byte == 0);
    let mut records = Vec::new();
    let mut pending = None;
    loop {
        let first = match pending.take() {
            Some(field) => field,
            None => match pieces.next() {
                Some(field) => field,
                None => break,
            },
        };
        let mut fields = vec![first];
        for _ in 1..count {
            fields.push(pieces.next().ok_or_else(|| malformed(command))?);
        }
        // The piece after the last field holds the next record's first field
        // behind the newline that ended this one, and nothing after the last.
        let after = pieces.next().ok_or_else(|| malformed(command))?;
        if after.is_empty() {
            records.push(fields);
            return if pieces.next().is_none() {
                Ok(records)
            } else {
                Err(malformed(command))
            };
        }
        pending = Some(
            after
                .strip_prefix(b"\n")
                .ok_or_else(|| malformed(command))?,
        );
        records.push(fields);
    }
    Ok(records)
}

fn malformed(command: &str) -> GitFailure {
    GitFailure::new(
        command,
        "Git for-each-ref output did not have the shape expected",
    )
}

/// The first line of what Git printed, without its edges.
fn first_line(bytes: &[u8]) -> String {
    bytes
        .split(|byte| *byte == b'\n')
        .map(|line| lossy(line).trim().to_string())
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One record as Git ends it: the fields NUL-terminated, then a newline.
    fn output(records: &[&[&str]]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for fields in records {
            for field in *fields {
                bytes.extend_from_slice(field.as_bytes());
                bytes.push(0);
            }
            bytes.push(b'\n');
        }
        bytes
    }

    #[test]
    fn records_split_on_the_newline_between_them() {
        let bytes = output(&[
            &["refs/heads/main", "main", "1a", "", "", "/repo"],
            &["refs/heads/topic", "topic", "2b", "", "", ""],
        ]);
        let split = records(LIST_COMMAND, &bytes, 6).unwrap();
        assert_eq!(split.len(), 2);
        assert_eq!(split[0][1], b"main");
        assert_eq!(split[0][5], b"/repo");
        assert_eq!(split[1][0], b"refs/heads/topic");
        assert_eq!(split[1][5], b"");
        // A newline inside a field is part of the field, not a record's end.
        let bytes = output(&[&["refs/heads/a", "a", "1a", "", "", "/repo\n dir"]]);
        assert_eq!(
            records(LIST_COMMAND, &bytes, 6).unwrap()[0][5],
            b"/repo\n dir"
        );
        // Nothing listed is nothing to read.
        assert!(records(LIST_COMMAND, b"", 6).unwrap().is_empty());
    }

    #[test]
    fn records_refuse_a_shape_git_never_prints() {
        // Not newline-terminated, a field too few, a field too many, and a
        // record that does not start after a newline.
        for bytes in [
            output(&[&["a", "b", "c"]]),
            output(&[&["a", "b", "c", "d", "e", "f", "g"]]),
            {
                let mut bytes = output(&[
                    &["a", "b", "c", "d", "e", "f"],
                    &["1", "2", "3", "4", "5", "6"],
                ]);
                let newline = bytes.iter().position(|byte| *byte == b'\n').unwrap();
                bytes.remove(newline);
                bytes
            },
        ] {
            let failure = records(LIST_COMMAND, &bytes, 6).unwrap_err();
            assert_eq!(failure.command, LIST_COMMAND);
        }
    }

    #[test]
    fn the_relation_reads_ahead_behind_diverged_and_gone() {
        assert_eq!(track(b"", b"").unwrap(), Track::None);
        assert_eq!(
            track(b"refs/remotes/origin/main", b"").unwrap(),
            Track::UpToDate
        );
        assert_eq!(track(b"r", b"ahead 1").unwrap(), Track::Ahead(1));
        assert_eq!(track(b"r", b"behind 12").unwrap(), Track::Behind(12));
        assert_eq!(
            track(b"r", b"ahead 1, behind 2").unwrap(),
            Track::Diverged {
                ahead: 1,
                behind: 2
            }
        );
        assert_eq!(track(b"r", b"gone").unwrap(), Track::Gone);
        // A number Git does not print, a word it does not say, and a relation
        // with no upstream are failures rather than guesses.
        let pairs: &[(&[u8], &[u8])] = &[
            (b"r", b"ahead x"),
            (b"r", b"sideways 1"),
            (b"r", b"ahead 1, ahead 2"),
            (b"", b"ahead 1"),
            (b"", b"gone"),
            (b"r", b"ahead"),
        ];
        for (upstream, relation) in pairs {
            assert!(track(upstream, relation).is_err(), "{relation:?}");
        }
    }

    #[test]
    fn the_problem_line_is_the_error_git_printed() {
        // A merge conflict is reported on stdout, an untracked file in the way
        // on stderr, and the status Git prints first is not the reason.
        assert_eq!(
            problem(
                b"Auto-merging shared.txt\nCONFLICT (content): Merge conflict in shared.txt\nOn branch topic\nThe stash entry is kept in case you need it again.\n",
                b""
            ),
            "CONFLICT (content): Merge conflict in shared.txt"
        );
        assert_eq!(
            problem(b"On branch topic\n", b"t.txt already exists, no checkout\nerror: could not restore untracked files from stash\n"),
            "error: could not restore untracked files from stash"
        );
        assert_eq!(
            problem(b"", b"error: Your local changes to the following files would be overwritten by merge:\n\tshared.txt\n"),
            "error: Your local changes to the following files would be overwritten by merge:"
        );
        // Nothing Git said that helps still gives the UI a sentence.
        assert_eq!(
            problem(b"", b""),
            "git stash pop failed; the stash entry is kept"
        );
    }

    #[test]
    fn messages_name_the_ref_and_its_reason() {
        let failure = GitFailure::new(
            "git branch -d -- x",
            "error: the branch 'x' is not fully merged",
        );
        assert_eq!(
            RefError::Invalid {
                name: "a..b".into(),
                reason: "'a..b' is not a valid branch name".into()
            }
            .message(),
            "'a..b' is not a valid branch name"
        );
        assert_eq!(
            RefError::Exists { name: "v1".into() }.message(),
            "\"v1\" already exists"
        );
        assert_eq!(
            RefError::Missing {
                name: "origin/x".into()
            }
            .message(),
            "\"origin/x\" does not exist"
        );
        assert_eq!(
            RefError::Current {
                name: "main".into()
            }
            .message(),
            "\"main\" is the current branch"
        );
        assert_eq!(
            RefError::InWorktree {
                name: "topic".into(),
                path: PathBuf::from("/wt")
            }
            .message(),
            "\"topic\" is checked out in the worktree at /wt"
        );
        assert_eq!(
            RefError::Git(failure.clone()).message(),
            "git branch -d -- x: error: the branch 'x' is not fully merged"
        );
        let error: SwitchError = failure.into();
        assert_eq!(
            error.to_string(),
            "git branch -d -- x: error: the branch 'x' is not fully merged"
        );
        assert_eq!(
            SwitchError::Git {
                failure: GitFailure::new(
                    "git switch -- x",
                    "fatal: 'x' is already used by worktree at '/wt'"
                ),
                restored: true
            }
            .to_string(),
            "git switch -- x: fatal: 'x' is already used by worktree at '/wt'; the stash was put back"
        );
        assert_eq!(
            SwitchError::LocalChanges("error: Your local changes to the following files would be overwritten by checkout:".into()).to_string(),
            "Nothing was switched. error: Your local changes to the following files would be overwritten by checkout:"
        );
    }
}
