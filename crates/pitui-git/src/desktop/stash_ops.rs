//! The stash list of the desktop client: [`list`] reads its entries, [`save`]
//! puts changes away as a new one, [`apply`] and [`pop`] bring one back,
//! [`drop`] removes entries, [`rename`] gives one a new message, and
//! [`details`] and [`patch`] show what one holds.
//!
//! An entry is known by the full object id of its commit, never by its
//! `stash@{N}` position: another process may push a stash at any moment and
//! shift every number. Every operation that takes an id reads the list first
//! and refuses an id that is not in it ([`StashError::Missing`]), so nothing is
//! ever applied or dropped by a position read earlier. The one command Git
//! takes a position for and nothing else is `git stash drop`; it gets
//! `stash@{N}` from a list read immediately before, and the list is read again
//! after it to confirm the entry is gone. Should another process push a stash
//! in the moment between the two, the number has moved on to the entry below
//! and Git drops that one instead: the list read after shows it, that entry is
//! stored again at the top of the list under the subject it had, and the drop
//! is reported as failed with the entry asked for still in the list.
//!
//! What is refused before Git runs, as [`StashError::Options`]: a partial
//! stash with a path that must not reach Git as a pathspec — judged by
//! [`super::writes::check_paths`]: not empty, not absolute, no `..` component,
//! no leading `:` — or with no path at all; `keep_index` together with
//! `staged_only`, which Git accepts but answers by reverting the working tree
//! to `HEAD` while the index keeps the staged changes; and a rename to an empty
//! message. A message reaches Git as one argument, whatever it holds. Paths
//! reach Git as NUL-separated bytes on stdin under `--literal-pathspecs`, as in
//! [`super::writes`]. Everything else is what Git said
//! ([`StashError::Git`]).
//!
//! [`apply`] never drops the entry. [`pop`] drops it only after a clean apply:
//! a conflict leaves the paths unmerged and the entry in the list
//! ([`ApplyOutcome::Conflict`]), and local changes in the way change nothing
//! and keep the entry ([`ApplyOutcome::WouldOverwrite`]). An untracked file of
//! the entry that exists on disk is neither: Git applies the tracked changes
//! and then says it could not restore the untracked ones, which comes back as
//! Git's failure with the entry kept. A save is judged by whether `refs/stash`
//! moved rather than by Git's exit status: a staged-only save of a file whose
//! working tree holds changes beyond the staged ones makes the entry, then
//! says `Cannot remove worktree changes` and leaves the working tree as it is.
//! The same state saved twice within one second is one commit, which the top
//! entry already is: Git stores it again without a new entry and says it
//! saved, so the save is reported with the top entry, which holds the state.
//! Neither push nor apply takes the exit status for an answer, because Git
//! builds disagree on it: 2.54 folds every result to 0 or 1, 2.56 keeps 1 for
//! conflicts and exits 128 for every other failure. Both read the repository
//! instead.
//! [`rename`] stores the same commit again under the new message and drops the
//! old entry, so the entry moves to the top of the list; Git folds a newline in
//! a message into a space. Git gives a ref that already points at a commit no
//! new entry when that commit is stored again, so for the entry at the top —
//! the one `refs/stash` points at — the old entry is dropped before the new one
//! is recorded, the one moment in which an entry is not on the list. Both drops
//! are confirmed from the list read after as every drop is, and when the store
//! fails after the first one, the entry is put back on the list before the
//! failure is reported.

use std::{ffi::OsString, fmt, path::Path};

use pitui_core::{CommitHash, GitPath};

use crate::GitFailure;

use super::{
    DiffEnd, FileChange, compare, full_oid, lossy, optional,
    patch_io::MAX_PATCH_IO_BYTES,
    remote_ops::FailureKind,
    run_git, run_git_any,
    writes::{check_paths, pathspec_args, pathspec_input},
};

/// The listing every operation reads, five NUL-terminated fields per entry in
/// Git's order (newest first): full id, `stash@{N}`, reflog subject, committer
/// date, parents. The `format:` spelling makes Git separate entries with a bare
/// newline and print nothing after the last, so stdout is exactly the fields,
/// and neither the newline nor a NUL can occur inside one.
const LIST_FORMAT: &str = "--format=format:%H%x00%gd%x00%gs%x00%ci%x00%P%x00";
const LIST_FIELDS: usize = 5;
const LIST_COMMAND: &str = "git stash list --format=<id, position, subject, date, parents>";

const PUSH_COMMAND: &str =
    "git stash push [-m <message>] [-u] [-k] [-S] [--pathspec-from-file=- --pathspec-file-nul]";
const APPLY_COMMAND: &str = "git stash apply [--index] <stash>";
const DROP_COMMAND: &str = "git stash drop stash@{<n>}";
const STORE_COMMAND: &str = "git stash store -m <message> <stash>";
const UNMERGED_COMMAND: &str = "git ls-files -u -z";
const TIP_COMMAND: &str = "git rev-parse --verify --quiet refs/stash";

/// How `git stash apply` says it refused because of what is in the working
/// tree; the paths follow, each on an indented line of its own.
const OVERWRITTEN: &str = "would be overwritten";

/// What `git stash push` prints when it found nothing to save.
const NOTHING_TO_SAVE: &str = "No local changes to save";

/// What `git stash push` prints once it stored the entry.
const SAVED_STATE: &str = "Saved working directory";

const KEEP_AND_STAGED_ONLY: &str = "A stash cannot keep the index and take only what is staged at the same time: Git would revert the working tree to HEAD while the index kept the staged changes; nothing was stashed";

/// One entry of the stash list as the client shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stash {
    /// The full object id of the stash commit: what every operation here
    /// names an entry by.
    pub oid: CommitHash,
    /// Where the entry is in the list now, `0` the newest. Informational: the
    /// next stash pushed anywhere shifts it.
    pub index: usize,
    /// `stash@{N}`, the position as the person knows it.
    pub selector: String,
    /// The reflog subject: `WIP on main: abc1234 subject` for an entry saved
    /// without a message, `On main: <message>` for one saved with
    /// [`save`], and the message alone for one [`rename`]d.
    pub subject: String,
    /// When the entry was saved, the committer date as Git prints it.
    pub when: String,
    /// The commit `HEAD` was at when the entry was saved: its first parent.
    pub base: CommitHash,
    /// The commit holding what was staged, the second parent. Every stash has
    /// one; `None` means Git listed an entry that is not a stash.
    pub index_commit: Option<CommitHash>,
    /// The commit holding the untracked files, the third parent; present
    /// exactly when the entry was saved with untracked files.
    pub untracked_commit: Option<CommitHash>,
}

/// Lists the stash entries of the worktree at `root`, newest first as Git
/// lists them. Anything unexpected in Git's answer is a failure naming the
/// command, never an entry with a made-up position.
pub fn list(root: &Path) -> Result<Vec<Stash>, StashError> {
    let output = run_git(
        root,
        ["stash", "list", "--no-color", LIST_FORMAT],
        &[0],
        &[],
    )?;
    Ok(parse_stashes(&output.stdout)?)
}

/// Splits the listing into entries. Git separates entries with a newline and
/// ends every field with a NUL; neither byte occurs inside a field — Git folds
/// a newline in a message into a space — so no subject can break a record,
/// and any structural surprise is an error instead of a silently missing
/// entry.
fn parse_stashes(bytes: &[u8]) -> Result<Vec<Stash>, GitFailure> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|record| !record.is_empty())
        .enumerate()
        .map(|(position, record)| stash_row(position, record))
        .collect()
}

fn stash_row(position: usize, record: &[u8]) -> Result<Stash, GitFailure> {
    // Every field ends with a NUL, the parents too.
    let Some(body) = record.strip_suffix(b"\0") else {
        return Err(malformed(LIST_COMMAND));
    };
    let fields = body.split(|byte| *byte == 0).collect::<Vec<_>>();
    let [oid, selector, subject, when, parents] = fields.as_slice() else {
        return Err(GitFailure::new(
            LIST_COMMAND,
            format!(
                "Git stash list output held {} fields instead of {LIST_FIELDS} in an entry",
                fields.len()
            ),
        ));
    };
    let selector = lossy(selector);
    // `%gd` is the reflog position, which is the position in this list.
    let index = selector
        .strip_prefix("stash@{")
        .and_then(|rest| rest.strip_suffix('}'))
        .and_then(|rest| rest.parse::<usize>().ok())
        .filter(|index| *index == position)
        .ok_or_else(|| malformed(LIST_COMMAND))?;
    let mut parents = parents
        .split(|byte| *byte == b' ')
        .filter(|parent| !parent.is_empty())
        .map(|parent| full_oid(LIST_COMMAND, &lossy(parent)));
    let base = parents.next().ok_or_else(|| malformed(LIST_COMMAND))??;
    let index_commit = parents.next().transpose()?;
    let untracked_commit = parents.next().transpose()?;
    if parents.next().is_some() {
        return Err(malformed(LIST_COMMAND));
    }
    Ok(Stash {
        oid: full_oid(LIST_COMMAND, &lossy(oid))?,
        index,
        selector,
        subject: lossy(subject),
        when: lossy(when),
        base,
        index_commit,
        untracked_commit,
    })
}

/// How [`save`] runs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StashOptions {
    /// The message of the entry; `None`, empty or whitespace leaves Git's own
    /// `WIP on <branch>: <subject>`.
    pub message: Option<String>,
    /// Untracked files go into the entry too, and leave the working tree.
    pub untracked: bool,
    /// What is staged stays staged after the save.
    pub keep_index: bool,
    /// Only what is staged goes into the entry; Git puts the working tree back
    /// to `HEAD` for those paths and leaves every other change where it is.
    pub staged_only: bool,
}

/// What [`save`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaveOutcome {
    /// The entry Git made, now at the top of the list.
    Saved(Stash),
    /// Nothing was changed where Git looked, so no entry was made.
    NothingToSave,
}

/// Puts the changes of the worktree at `root` away as a new stash entry.
///
/// `paths` makes it a partial stash: only the listed files go into the entry
/// and every other change stays. Each path passes [`check_paths`] first — one
/// bad path or an empty list refuses the whole request before Git runs — and
/// reaches Git as raw bytes on stdin, never as a pattern or an option.
/// `keep_index` with `staged_only` is refused, since Git's answer to that pair
/// is a working tree reverted to `HEAD` under an index that keeps the staged
/// changes. Whether an entry was made is read from `refs/stash` before and
/// after, so a working tree with nothing to save is [`SaveOutcome::NothingToSave`]
/// whatever Git printed. When the tip stayed but Git said it saved, the state
/// was the top entry's already and that entry is reported.
pub fn save(
    root: &Path,
    paths: Option<&[GitPath]>,
    options: &StashOptions,
) -> Result<SaveOutcome, StashError> {
    if options.keep_index && options.staged_only {
        return Err(StashError::Options(KEEP_AND_STAGED_ONLY.to_string()));
    }
    let message = options
        .message
        .as_deref()
        .map(str::trim)
        .filter(|message| !message.is_empty());
    let mut flags: Vec<&str> = vec!["push"];
    if let Some(message) = message {
        flags.extend(["-m", message]);
    }
    if options.untracked {
        flags.push("-u");
    }
    if options.keep_index {
        flags.push("-k");
    }
    if options.staged_only {
        flags.push("-S");
    }
    let (args, input) = match paths {
        Some(paths) => {
            check_paths(paths).map_err(|failure| StashError::Options(failure.stderr))?;
            let args = pathspec_args("stash", &flags);
            // Only the pre-check can fail here, so this too is Git never having run.
            let input = pathspec_input(PUSH_COMMAND, paths)
                .map_err(|failure| StashError::Options(failure.stderr))?;
            (args, input)
        }
        None => {
            let mut args: Vec<OsString> = vec!["stash".into()];
            args.extend(flags.into_iter().map(OsString::from));
            (args, Vec::new())
        }
    };
    let before = tip(root)?;
    // The exit status is not the answer (see the module text): Git makes the
    // entry first and may still fail to put the working tree back.
    let output = run_git_any(root, args, &input)?;
    let after = tip(root)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if before == after {
        let said_nothing = stdout.contains(NOTHING_TO_SAVE);
        let said_saved = stdout.contains(SAVED_STATE);
        if !said_nothing && said_saved {
            // The commit Git made is the one the top entry is — the same state
            // saved again within the second — so Git added no entry; the top
            // one holds what was saved.
            let top = list(root)?.into_iter().next().ok_or_else(|| {
                GitFailure::new(
                    PUSH_COMMAND,
                    "Git said it saved, but the stash list is empty",
                )
            })?;
            return Ok(SaveOutcome::Saved(top));
        }
        if output.status.success() || said_nothing {
            return Ok(SaveOutcome::NothingToSave);
        }
        return Err(GitFailure::new(PUSH_COMMAND, lossy(&output.stderr).trim().to_string()).into());
    }
    let saved = list(root)?.into_iter().next().ok_or_else(|| {
        GitFailure::new(PUSH_COMMAND, "refs/stash moved but the stash list is empty")
    })?;
    if Some(&saved.oid) == before.as_ref() {
        return Err(GitFailure::new(PUSH_COMMAND, "refs/stash did not move to a new entry").into());
    }
    Ok(SaveOutcome::Saved(saved))
}

/// The commit `refs/stash` points at, `None` while the list is empty.
fn tip(root: &Path) -> Result<Option<CommitHash>, StashError> {
    Ok(
        optional(root, ["rev-parse", "--verify", "--quiet", "refs/stash"])?
            .map(|oid| full_oid(TIP_COMMAND, &oid))
            .transpose()?,
    )
}

/// What [`apply`] did to the working tree. Nothing is dropped in any case.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApplyOutcome {
    /// Applied cleanly; what was staged is staged again when `restore_index`
    /// was asked for.
    Applied,
    /// Git left these paths unmerged; the entry stays in the list.
    Conflict { paths: Vec<GitPath> },
    /// Git refused: local changes to these paths are in the way. Nothing
    /// changed and the entry stays in the list.
    WouldOverwrite { paths: Vec<GitPath> },
}

/// Brings the entry `oid` back into the working tree at `root` without
/// dropping it.
///
/// `restore_index` is Git's `--index`: what was staged when the entry was
/// saved is staged again; without it everything lands in the working tree. A
/// conflict is a report ([`ApplyOutcome::Conflict`] with the unmerged paths),
/// read from the index rather than from Git's text, and so is a refusal
/// because of local changes ([`ApplyOutcome::WouldOverwrite`], with the paths
/// Git named). Anything else Git said is [`StashError::Git`].
pub fn apply(
    root: &Path,
    oid: &CommitHash,
    restore_index: bool,
) -> Result<ApplyOutcome, StashError> {
    let entry = member(root, oid)?;
    let mut args: Vec<OsString> = vec!["stash".into(), "apply".into()];
    if restore_index {
        args.push("--index".into());
    }
    args.push(OsString::from(entry.oid.0.clone()));
    // Conflicts and refusals are read from the index and from Git's words, not
    // from the exit status, which differs between Git builds.
    let output = run_git_any(root, args, &[])?;
    if output.status.success() {
        return Ok(ApplyOutcome::Applied);
    }
    let paths = unmerged(root)?;
    if !paths.is_empty() {
        return Ok(ApplyOutcome::Conflict { paths });
    }
    let stderr = lossy(&output.stderr).trim().to_string();
    match overwritten(&stderr) {
        Some(paths) => Ok(ApplyOutcome::WouldOverwrite { paths }),
        None => Err(GitFailure::new(APPLY_COMMAND, stderr).into()),
    }
}

/// The paths Git left unmerged, each once: `git ls-files -u -z` lists one
/// record per stage, and a conflicted path has up to three.
fn unmerged(root: &Path) -> Result<Vec<GitPath>, StashError> {
    let output = run_git(root, ["ls-files", "-u", "-z"], &[0], &[])?;
    Ok(parse_unmerged(&output.stdout)?)
}

fn parse_unmerged(bytes: &[u8]) -> Result<Vec<GitPath>, GitFailure> {
    let mut paths: Vec<GitPath> = Vec::new();
    for record in bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        // `<mode> <object> <stage>`, a tab, then the raw path.
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            return Err(malformed(UNMERGED_COMMAND));
        };
        let path = GitPath::from_bytes(record[tab + 1..].to_vec());
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// The paths Git lists under the line that says local changes would be
/// overwritten: each on an indented line of its own, until the next line that
/// is not. `None` when Git said no such thing or named no path.
fn overwritten(stderr: &str) -> Option<Vec<GitPath>> {
    let mut lines = stderr.lines();
    lines.find(|line| line.contains(OVERWRITTEN))?;
    let paths = lines
        .take_while(|line| line.starts_with(char::is_whitespace))
        .map(|line| GitPath::from(line.trim()))
        .collect::<Vec<_>>();
    (!paths.is_empty()).then_some(paths)
}

/// What [`pop`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PopReport {
    pub outcome: ApplyOutcome,
    /// Whether the entry is gone from the list: it was dropped after a clean
    /// apply, or it was gone already. `false` after a conflict or a refusal,
    /// when nothing is dropped, and when Git refused to drop it after applying
    /// — the entry then stays for the person to drop by hand.
    pub dropped: bool,
}

/// Brings the entry `oid` back into the working tree at `root` and drops it
/// only when that went cleanly ([`apply`] decides): a conflict keeps the
/// source, and so does a refusal because of local changes.
pub fn pop(root: &Path, oid: &CommitHash, restore_index: bool) -> Result<PopReport, StashError> {
    let outcome = apply(root, oid, restore_index)?;
    if outcome != ApplyOutcome::Applied {
        return Ok(PopReport {
            outcome,
            dropped: false,
        });
    }
    let dropped = matches!(drop_one(root, oid)?, Deletion::Dropped | Deletion::Missing);
    Ok(PopReport { outcome, dropped })
}

/// What [`drop`] did to one entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Deletion {
    /// The entry is gone from the list.
    Dropped,
    /// No entry of that id was in the list, so Git did not run.
    Missing,
    /// Git refused to drop the entry, or it is still in the list afterwards:
    /// what Git said, or this module's sentence.
    Failed(String),
}

/// Drops the entries `oids` name, one after the other, and says for each one
/// in the same order what became of it: an id that is not in the list is
/// [`Deletion::Missing`] and a Git that refused is [`Deletion::Failed`] with
/// its reason, and the rest of the batch still runs. Only a list Git would
/// not let be read fails the whole call, since nothing can be dropped by
/// position without it.
pub fn drop(root: &Path, oids: &[CommitHash]) -> Result<Vec<Deletion>, StashError> {
    oids.iter().map(|oid| drop_one(root, oid)).collect()
}

/// Drops the entry `oid` names, by the position a list read just before gives
/// it, and confirms it is gone.
fn drop_one(root: &Path, oid: &CommitHash) -> Result<Deletion, StashError> {
    let entries = list(root)?;
    let Some(index) = entries.iter().position(|entry| entry.oid == *oid) else {
        return Ok(Deletion::Missing);
    };
    drop_entry(root, oid, index, &entries)
}

/// Runs `git stash drop stash@{{index}}` for the entry `oid` that `before`,
/// the list read just before, has at `index`, and reads the list again to
/// confirm that this entry left. The one thing that can go wrong is a stash
/// another process pushed in the moment between the list and the drop: every
/// number moved down by one, so Git dropped the entry below the one asked
/// for. Whatever the list read after lacks is stored again at the top of the
/// list under the subject it had — the commit never left the repository — and
/// the drop is [`Deletion::Failed`] saying so, the entry asked for still in
/// the list. A list that cannot be read after the drop is reported as a
/// failure too, since it is then not known what left.
fn drop_entry(
    root: &Path,
    oid: &CommitHash,
    index: usize,
    before: &[Stash],
) -> Result<Deletion, StashError> {
    if let Err(failure) = drop_at(root, index) {
        return Ok(Deletion::Failed(failure.stderr));
    }
    let after = match list(root) {
        Ok(after) => after,
        Err(error) => {
            return Ok(Deletion::Failed(format!(
                "git stash drop ran, and the stash list could not be read after it: {error}"
            )));
        }
    };
    let count = |entries: &[Stash]| entries.iter().filter(|entry| entry.oid == *oid).count();
    if count(&after) < count(before) {
        return Ok(Deletion::Dropped);
    }
    // The entry asked for is still there, so whatever left is what stood at
    // the number once the list had shifted.
    let taken = gone(before, &after);
    if taken.is_empty() {
        return Ok(Deletion::Failed(format!(
            "stash@{{{index}}} is still in the stash list after git stash drop"
        )));
    }
    let names = taken
        .iter()
        .map(|entry| format!("{} ({})", entry.subject, entry.oid.short()))
        .collect::<Vec<_>>()
        .join(", ");
    let how = format!(
        "a stash was pushed while stash@{{{index}}} was being dropped, so git stash drop took \
         {names} instead"
    );
    // Stored again from the bottom up, so they end up at the top in the order
    // they had.
    let mut failures = Vec::new();
    for entry in taken.iter().rev() {
        if let Err(error) = put_back(root, entry) {
            failures.push(error.to_string());
        }
    }
    if failures.is_empty() {
        return Ok(Deletion::Failed(format!(
            "{how}; that is at the top of the stash list again, and the entry asked for is still \
             in the list"
        )));
    }
    let by_hand = taken
        .iter()
        .map(|entry| format!("git stash store -m {:?} {}", entry.subject, entry.oid.0))
        .collect::<Vec<_>>()
        .join("; ");
    Ok(Deletion::Failed(format!(
        "{how}, and storing it again failed: {}; the commit stays in the repository until git gc \
         removes it, and this puts it back: {by_hand}",
        failures.join("; ")
    )))
}

/// The entries of `before` that `after` has no counterpart of, in the order of
/// `before`: what left the list between the two readings.
fn gone<'a>(before: &'a [Stash], after: &[Stash]) -> Vec<&'a Stash> {
    let mut left: Vec<&Stash> = after.iter().collect();
    before
        .iter()
        .filter(
            |entry| match left.iter().position(|other| other.oid == entry.oid) {
                Some(at) => {
                    left.swap_remove(at);
                    false
                }
                None => true,
            },
        )
        .collect()
}

/// Stores the commit of `entry` again as the top entry of the list, under the
/// subject it had: what takes back a drop that went to another entry.
fn put_back(root: &Path, entry: &Stash) -> Result<(), StashError> {
    run_git(
        root,
        [
            "stash",
            "store",
            "-m",
            entry.subject.as_str(),
            entry.oid.0.as_str(),
        ],
        &[0],
        &[],
    )?;
    Ok(())
}

/// The failure of the store [`rename`] runs, together with what became of the
/// entry it dropped before the store when it dropped one: `entry` is that
/// entry, put back on the list when that goes, and named with the command
/// that puts it back by hand when it does not. Without a drop before the
/// store the failure stands alone.
fn store_failed(
    root: &Path,
    entry: &Stash,
    dropped_first: bool,
    failure: GitFailure,
) -> GitFailure {
    if !dropped_first {
        return failure;
    }
    match put_back(root, entry) {
        Ok(()) => GitFailure::new(
            STORE_COMMAND,
            format!(
                "{}; the stash is on the list again under its old subject, and nothing was renamed",
                failure.stderr
            ),
        ),
        Err(error) => GitFailure::new(
            STORE_COMMAND,
            format!(
                "{}; the stash is out of the list, and putting it back failed: {error}; its commit \
                 stays in the repository until git gc removes it, and this puts it back: git \
                 stash store -m {:?} {}",
                failure.stderr, entry.subject, entry.oid.0
            ),
        ),
    }
}

fn drop_at(root: &Path, index: usize) -> Result<(), GitFailure> {
    run_git(
        root,
        ["stash", "drop", &format!("stash@{{{index}}}")],
        &[0],
        &[],
    )?;
    Ok(())
}

/// Gives the entry `oid` a new message and returns it as it is listed now.
///
/// Git has no way to edit a stash entry, so the commit is stored again under
/// the new message — its subject is the message alone, without the
/// `On main:` that [`save`] adds — and the old entry is dropped; the entry
/// therefore moves to the top of the list, its content and id unchanged. For
/// the entry that is already at the top the old one is dropped first, since
/// Git gives `refs/stash` no new entry for the commit it points at; should
/// the store fail after that, the entry is put back on the list under its old
/// subject and the failure reported with it. The message is refused when it
/// is empty or whitespace. Git folds a newline in a message into a space.
pub fn rename(root: &Path, oid: &CommitHash, message: &str) -> Result<Stash, StashError> {
    if message.trim().is_empty() {
        return Err(StashError::Options(
            "A stash is renamed to a message, and this one is empty; nothing was renamed"
                .to_string(),
        ));
    }
    let before = list(root)?;
    let Some(index) = before.iter().position(|entry| entry.oid == *oid) else {
        return Err(StashError::Missing(oid.clone()));
    };
    let on_top = index == 0;
    if on_top && let Deletion::Failed(reason) = drop_entry(root, oid, 0, &before)? {
        return Err(GitFailure::new(DROP_COMMAND, reason).into());
    }
    let stored = match run_git(
        root,
        ["stash", "store", "-m", message, oid.0.as_str()],
        &[0],
        &[],
    ) {
        Ok(_) => list(root)?,
        Err(failure) => return Err(store_failed(root, &before[0], on_top, failure).into()),
    };
    // Git put the renamed entry at the top; the old one, when it is still on
    // the list, is the next of that id. The positions come from this list,
    // whatever was pushed in the meantime, and a count other than the one
    // this sequence produces means Git did something else.
    let positions: Vec<usize> = stored
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.oid == *oid)
        .map(|(index, _)| index)
        .collect();
    let expected = before.iter().filter(|entry| entry.oid == *oid).count() + usize::from(!on_top);
    if positions.first() != Some(&0) || positions.len() != expected {
        return Err(GitFailure::new(
            STORE_COMMAND,
            "git stash store did not put the renamed stash at the top of the list; the stash list was left as Git wrote it",
        )
        .into());
    }
    if !on_top && let Deletion::Failed(reason) = drop_entry(root, oid, positions[1], &stored)? {
        return Err(GitFailure::new(
            DROP_COMMAND,
            format!(
                "the renamed stash is at the top of the list with its old entry still below it, \
                 since that could not be dropped: {reason}"
            ),
        )
        .into());
    }
    list(root)?
        .into_iter()
        .find(|entry| entry.oid == *oid)
        .ok_or_else(|| {
            GitFailure::new(
                STORE_COMMAND,
                "The stash left the list while it was being renamed",
            )
            .into()
        })
}

/// What a stash entry holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StashDetails {
    /// Everything the entry changed against the commit it was saved on, the
    /// working tree and what was staged together.
    pub worktree: Vec<FileChange>,
    /// What was staged when the entry was saved; empty for an entry without an
    /// index commit.
    pub staged: Vec<FileChange>,
    /// The untracked files the entry holds; empty unless it was saved with
    /// untracked files.
    pub untracked: Vec<GitPath>,
}

/// Lists what the entry `stash` holds. The id and the parents are read from
/// the list again rather than taken from `stash`, so only ids Git listed reach
/// Git; an entry no longer in it is [`StashError::Missing`].
pub fn details(root: &Path, stash: &Stash) -> Result<StashDetails, StashError> {
    let entry = member(root, &stash.oid)?;
    let base = DiffEnd::Commit(entry.base.clone());
    let worktree = compare(root, &base, &DiffEnd::Commit(entry.oid.clone()))?.files;
    let staged = match &entry.index_commit {
        Some(index_commit) => compare(root, &base, &DiffEnd::Commit(index_commit.clone()))?.files,
        None => Vec::new(),
    };
    let untracked = match &entry.untracked_commit {
        Some(commit) => untracked_files(root, commit)?,
        None => Vec::new(),
    };
    Ok(StashDetails {
        worktree,
        staged,
        untracked,
    })
}

fn untracked_files(root: &Path, commit: &CommitHash) -> Result<Vec<GitPath>, StashError> {
    let output = run_git(
        root,
        ["ls-tree", "-r", "--name-only", "-z", commit.0.as_str()],
        &[0],
        &[],
    )?;
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| GitPath::from_bytes(path.to_vec()))
        .collect())
}

/// The entry `stash` as one patch, as Git prints it, for the clipboard or a
/// file; with `include_untracked` the untracked files come as additions.
/// External diff drivers and textconv filters never run. Bytes that are not
/// UTF-8 are shown replaced, and more than [`MAX_PATCH_IO_BYTES`] is
/// [`StashError::TooLarge`] rather than a cut patch.
pub fn patch(root: &Path, stash: &Stash, include_untracked: bool) -> Result<String, StashError> {
    let entry = member(root, &stash.oid)?;
    let mut args: Vec<OsString> = vec![
        "stash".into(),
        "show".into(),
        "-p".into(),
        "--binary".into(),
        "--no-color".into(),
        "--no-ext-diff".into(),
        "--no-textconv".into(),
    ];
    if include_untracked {
        args.push("--include-untracked".into());
    }
    args.push(OsString::from(entry.oid.0.clone()));
    let output = run_git(root, args, &[0], &[])?;
    if output.stdout.len() > MAX_PATCH_IO_BYTES {
        return Err(StashError::TooLarge(output.stdout.len()));
    }
    Ok(lossy(&output.stdout))
}

/// The entry `oid` names in the list as it is now; an id that is not there is
/// [`StashError::Missing`], so nothing is ever done by a stale id.
fn member(root: &Path, oid: &CommitHash) -> Result<Stash, StashError> {
    list(root)?
        .into_iter()
        .find(|entry| entry.oid == *oid)
        .ok_or_else(|| StashError::Missing(oid.clone()))
}

/// Why a stash operation did not happen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StashError {
    /// Git could not be run, or refused: what it said.
    Git(GitFailure),
    /// No entry of that id is in the stash list — it was dropped, or another
    /// process changed the list — so nothing was done.
    Missing(CommitHash),
    /// The request was refused before Git ran; the reason.
    Options(String),
    /// The patch is larger than [`MAX_PATCH_IO_BYTES`]: its length.
    TooLarge(usize),
}

impl StashError {
    /// The kind of a failure, in the terms the activity list shows.
    pub fn kind(&self) -> FailureKind {
        match self {
            Self::Git(failure) => FailureKind::classify(&failure.stderr),
            Self::Missing(_) | Self::Options(_) | Self::TooLarge(_) => FailureKind::Other,
        }
    }
}

impl fmt::Display for StashError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Missing(oid) => {
                write!(formatter, "stash {} is no longer in the list.", oid.0)
            }
            Self::Options(reason) => write!(formatter, "{reason}"),
            Self::TooLarge(len) => write!(
                formatter,
                "The patch is {len} bytes, more than the {MAX_PATCH_IO_BYTES} this client moves at \
                 once"
            ),
        }
    }
}

impl std::error::Error for StashError {}

impl From<GitFailure> for StashError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

fn malformed(command: &str) -> GitFailure {
    GitFailure::new(command, "unexpected output")
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, process::Command};

    use super::*;

    const OVERWRITE_STDERR: &str = "error: Your local changes to the following files would be overwritten by merge:\n\tb.txt\n\tsub/a.txt\nPlease commit your changes or stash them before you merge.\nAborting";

    #[test]
    fn a_listing_splits_into_entries_newest_first() {
        let base = "b".repeat(40);
        let first = "1".repeat(40);
        let index = "2".repeat(40);
        let untracked = "3".repeat(40);
        let second = "4".repeat(40);
        let bytes = format!(
            "{first}\0stash@{{0}}\0On main: tabs\tand \"quotes\" and <angle>\02026-12-26 06:46:07 +0800\0{base} {index} {untracked}\0\n{second}\0stash@{{1}}\0WIP on main: abc1234 initial\02026-12-25 23:00:00 +0000\0{base} {index}\0"
        );
        let entries = parse_stashes(bytes.as_bytes()).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            (entries[0].index, entries[0].selector.as_str()),
            (0, "stash@{0}")
        );
        assert_eq!(entries[0].oid.0, first);
        // Anything but a newline stays in the subject.
        assert_eq!(
            entries[0].subject,
            "On main: tabs\tand \"quotes\" and <angle>"
        );
        assert_eq!(entries[0].base.0, base);
        assert_eq!(entries[0].index_commit, Some(CommitHash(index.clone())));
        assert_eq!(
            entries[0].untracked_commit,
            Some(CommitHash(untracked.clone()))
        );
        assert_eq!(entries[1].index, 1);
        assert_eq!(entries[1].subject, "WIP on main: abc1234 initial");
        assert_eq!(entries[1].untracked_commit, None);
        assert_eq!(parse_stashes(b"").unwrap(), Vec::<Stash>::new());
    }

    #[test]
    fn a_listing_that_is_not_whole_records_is_an_error() {
        for bytes in [
            &b"abc".to_vec(),
            &b"1\0stash@{0}\0s\0d\0p".to_vec(),
            &format!("{}\0stash@{{0}}\0s\0d\0p\0", "1".repeat(40))
                .as_bytes()
                .to_vec(),
            &format!(
                "{}\0stash@{{1}}\0s\0d\0{}\0",
                "1".repeat(40),
                "2".repeat(40)
            )
            .as_bytes()
            .to_vec(),
            &format!(
                "{}\0refs/stash@{{0}}\0s\0d\0{}\0",
                "1".repeat(40),
                "2".repeat(40)
            )
            .as_bytes()
            .to_vec(),
            &format!(
                "{}\0stash@{{0}}\0s\0d\0{} not-an-id\0",
                "1".repeat(40),
                "2".repeat(40)
            )
            .as_bytes()
            .to_vec(),
            &format!(
                "{}\0stash@{{0}}\0s\0d\0{} {} {} {}\0",
                "1".repeat(40),
                "2".repeat(40),
                "3".repeat(40),
                "4".repeat(40),
                "5".repeat(40)
            )
            .as_bytes()
            .to_vec(),
            &format!(
                "{}\0stash@{{0}}\0s\0d\0{}\0x",
                "1".repeat(40),
                "2".repeat(40)
            )
            .as_bytes()
            .to_vec(),
            &format!("{}\0stash@{{0}}\0s\0d\0", "1".repeat(40))
                .as_bytes()
                .to_vec(),
            &format!(
                "{}\0stash@{{0}}\0s\0d\0{}\0\n{}\0stash@{{0}}\0s\0d\0{}\0",
                "1".repeat(40),
                "2".repeat(40),
                "1".repeat(40),
                "2".repeat(40)
            )
            .as_bytes()
            .to_vec(),
        ] {
            assert!(
                parse_stashes(bytes).is_err(),
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    #[test]
    fn unmerged_records_name_each_path_once() {
        let bytes = b"100644 b77b4eb1 1\tb.txt\x00100644 e80ec67c 2\tb.txt\x00100644 7061c57f 3\tb.txt\x00100644 11111111 2\ta b.txt\0";
        let paths = parse_unmerged(bytes).unwrap();
        assert_eq!(paths, [GitPath::from("b.txt"), GitPath::from("a b.txt")]);
        assert_eq!(parse_unmerged(b"").unwrap(), Vec::<GitPath>::new());
        assert!(parse_unmerged(b"100644 b77b4eb1 1 b.txt\0").is_err());
    }

    #[test]
    fn a_refusal_names_the_paths_under_its_header_only() {
        let paths = overwritten(OVERWRITE_STDERR).unwrap();
        assert_eq!(paths, [GitPath::from("b.txt"), GitPath::from("sub/a.txt")]);
        assert_eq!(overwritten("fatal: bad object"), None);
        assert_eq!(
            overwritten(
                "error: Your local changes to the following files would be overwritten by merge:\nAborting"
            ),
            None
        );
    }

    #[test]
    fn failures_are_classified_and_worded() {
        let failure = GitFailure::new(APPLY_COMMAND, "fatal: not a git repository");
        assert_eq!(StashError::from(failure.clone()).kind(), FailureKind::Other);
        let missing = StashError::Missing(CommitHash("a".repeat(40)));
        assert_eq!(
            missing.to_string(),
            format!("stash {} is no longer in the list.", "a".repeat(40))
        );
        assert_eq!(
            StashError::Options("nothing selected".to_string()).to_string(),
            "nothing selected"
        );
        assert_eq!(
            StashError::TooLarge(20_000_000).to_string(),
            "The patch is 20000000 bytes, more than the 16777216 this client moves at once"
        );
        for error in [
            StashError::Missing(CommitHash("a".repeat(40))),
            StashError::Options(String::new()),
            StashError::TooLarge(0),
        ] {
            assert_eq!(error.kind(), FailureKind::Other);
        }
        let failure: StashError = GitFailure::new(APPLY_COMMAND, "x").into();
        assert!(matches!(failure, StashError::Git(_)));
    }

    fn stash(id: char) -> Stash {
        Stash {
            oid: CommitHash(id.to_string()),
            index: 0,
            selector: "stash@{0}".to_string(),
            subject: String::new(),
            when: String::new(),
            base: CommitHash("base".to_string()),
            index_commit: None,
            untracked_commit: None,
        }
    }

    #[test]
    fn what_left_a_list_is_read_by_id_and_by_count() {
        let before = [stash('a'), stash('b'), stash('a')];
        let after = [stash('a'), stash('c')];
        let left = gone(&before, &after);
        assert_eq!(
            left.iter()
                .map(|entry| entry.oid.0.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert!(gone(&before, &before).is_empty());
        assert!(gone(&[], &after).is_empty());
        assert_eq!(gone(&before, &[]).len(), 3);
    }

    /// A throwaway repository with `a.txt` committed and a stash for every
    /// name, oldest first, each made through the code under test with its name
    /// as the message. The Git of the fixture runs with an empty configuration
    /// of its own and neither a repository nor an identity of the caller's
    /// environment.
    struct Fixture {
        _temp: tempfile::TempDir,
        config: PathBuf,
        path: PathBuf,
    }

    impl Fixture {
        fn with_stashes(names: &[&str]) -> (Self, Vec<Stash>) {
            let temp = tempfile::tempdir().unwrap();
            let config = temp.path().join("gitconfig");
            fs::write(&config, "").unwrap();
            let path = temp.path().join("repo");
            fs::create_dir_all(&path).unwrap();
            let fixture = Self {
                _temp: temp,
                config,
                path,
            };
            fixture.git(&["init", "--quiet", "-b", "main"]);
            fixture.git(&["config", "core.autocrlf", "false"]);
            fixture.git(&["config", "commit.gpgsign", "false"]);
            fs::write(fixture.path.join("a.txt"), "a\n").unwrap();
            fixture.git(&["add", "--", "a.txt"]);
            fixture.git(&["commit", "--quiet", "-m", "initial"]);
            let mut entries = Vec::new();
            for name in names {
                fs::write(fixture.path.join("a.txt"), format!("change {name}\n")).unwrap();
                fixture.git(&["stash", "push", "--quiet", "-m", name]);
                entries.push(list(&fixture.path).unwrap().remove(0));
            }
            (fixture, entries)
        }

        fn git(&self, args: &[&str]) {
            let mut command = Command::new("git");
            command
                .current_dir(&self.path)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &self.config)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_AUTHOR_NAME", "Pitui Test")
                .env("GIT_AUTHOR_EMAIL", "pitui@example.invalid")
                .env("GIT_COMMITTER_NAME", "Pitui Test")
                .env("GIT_COMMITTER_EMAIL", "pitui@example.invalid");
            for name in [
                "GIT_DIR",
                "GIT_WORK_TREE",
                "GIT_INDEX_FILE",
                "GIT_OBJECT_DIRECTORY",
                "GIT_COMMON_DIR",
                "GIT_NAMESPACE",
            ] {
                command.env_remove(name);
            }
            let output = command.args(args).output().expect("git executable to run");
            assert!(
                output.status.success(),
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn ids(entries: &[Stash]) -> Vec<&str> {
        entries.iter().map(|entry| entry.oid.0.as_str()).collect()
    }

    fn subjects(entries: &[Stash]) -> Vec<&str> {
        entries.iter().map(|entry| entry.subject.as_str()).collect()
    }

    #[test]
    fn a_drop_that_took_the_entry_below_because_one_was_pushed_puts_it_back() {
        let (fixture, made) = Fixture::with_stashes(&["a", "b"]);
        let [a, b] = made.as_slice() else {
            panic!("two stashes were made");
        };
        let before = list(&fixture.path).unwrap();
        assert_eq!(ids(&before), [b.oid.0.as_str(), a.oid.0.as_str()]);

        // Another process pushes a stash in the moment after the list was
        // read: every number moves down by one, and `stash@{1}`, the number
        // of `a` in that list, now names `b`.
        fs::write(fixture.path.join("a.txt"), "from elsewhere\n").unwrap();
        fixture.git(&["stash", "push", "--quiet", "-m", "from elsewhere"]);
        let pushed = list(&fixture.path).unwrap().remove(0);

        // The drop takes `b`, reads the list again, finds `a` still there and
        // `b` gone, stores `b` again and says what happened; nothing is lost
        // and the entry asked for is where it was.
        match drop_entry(&fixture.path, &a.oid, 1, &before).unwrap() {
            Deletion::Failed(reason) => {
                assert!(
                    reason.starts_with(
                        "a stash was pushed while stash@{1} was being dropped, so git stash drop \
                         took On main: b ("
                    ),
                    "{reason}"
                );
                assert!(
                    reason.ends_with(
                        ") instead; that is at the top of the stash list again, and the entry \
                         asked for is still in the list"
                    ),
                    "{reason}"
                );
            }
            other => panic!("expected the drop to be reported as failed, got {other:?}"),
        }
        let after = list(&fixture.path).unwrap();
        assert_eq!(
            ids(&after),
            [b.oid.0.as_str(), pushed.oid.0.as_str(), a.oid.0.as_str()]
        );
        assert_eq!(
            subjects(&after),
            ["On main: b", "On main: from elsewhere", "On main: a"]
        );
        assert_eq!(
            after.iter().map(|entry| entry.index).collect::<Vec<_>>(),
            [0, 1, 2]
        );
        // The entry put back is the one that was made: it still applies.
        fixture.git(&["reset", "--quiet", "--hard", "HEAD"]);
        fixture.git(&["clean", "--quiet", "-f"]);
        assert_eq!(
            apply(&fixture.path, &b.oid, false).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(
            fs::read_to_string(fixture.path.join("a.txt")).unwrap(),
            "change b\n"
        );
    }

    #[test]
    fn a_drop_that_went_right_says_so_and_one_that_git_refused_names_its_words() {
        let (fixture, made) = Fixture::with_stashes(&["a", "b"]);
        let [a, b] = made.as_slice() else {
            panic!("two stashes were made");
        };
        let before = list(&fixture.path).unwrap();
        assert_eq!(
            drop_entry(&fixture.path, &a.oid, 1, &before).unwrap(),
            Deletion::Dropped
        );
        assert_eq!(ids(&list(&fixture.path).unwrap()), [b.oid.0.as_str()]);

        // A list that says the entry is elsewhere than it is: Git is given a
        // number the list does not have, and its words come back.
        let only = list(&fixture.path).unwrap();
        match drop_entry(&fixture.path, &b.oid, 5, &only).unwrap() {
            Deletion::Failed(reason) => assert!(!reason.is_empty(), "{reason}"),
            other => panic!("expected the drop to be reported as failed, got {other:?}"),
        }
        assert_eq!(ids(&list(&fixture.path).unwrap()), [b.oid.0.as_str()]);
    }
}
