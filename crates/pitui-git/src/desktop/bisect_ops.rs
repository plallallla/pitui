//! `git bisect`: the state, the marks, and the way back.
//!
//! What Git does here was verified with 2.54 and 2.56, and the code relies on it:
//!
//! * The region Git bisects is the ancestors of `refs/bisect/bad` that no
//!   `refs/bisect/good-<oid>` reaches. A skipped commit stays in the region —
//!   `refs/bisect/skip-<oid>` only keeps Git from stepping onto it — so the
//!   candidates listed here are the suspects, skipped ones included, because
//!   any of them may still be the first bad commit.
//! * When the region is the bad commit alone, the bisect is done and Git
//!   prints "<oid> is the first bad commit" (2.56 quotes the term: "the first
//!   'bad' commit"), followed by `git show` of it. When nothing but skipped
//!   commits remain, Git exits with "The first bad commit could be any of:"
//!   and the bisect stays in progress: ambiguous. Nothing is claimed in that
//!   case that Git did not say. The decision is read from the refs, never
//!   from this text, which is passed on to the client as Git said it.
//! * `git bisect start` writes `BISECT_LOG` at once, so the bisect is in
//!   progress before any term is known ("waiting for both good and bad
//!   commits", quoted the same way by 2.56), and a start over a stopped
//!   cherry-pick succeeds only for the first mark to fail on the unmerged
//!   index — so the operation is refused here before Git runs.
//! * `bisect start <rev>...` takes the first revision as bad and the rest as
//!   good; good commits without a bad one are given to `bisect good` after a
//!   bare start, which Git accepts.
//! * `BISECT_START` records where to return to: the branch name, or the
//!   commit id while detached. `bisect reset` checks out the branch —
//!   "Switched to branch" — or leaves `HEAD` detached at the commit — "HEAD
//!   is now at". Without a bisect in progress `bisect reset` exits 0 without
//!   a word, and `bisect good` and `bisect skip` exit 1 with "You need to
//!   start by \"git bisect start\""; both are read from the state here before
//!   Git runs.

use std::{
    collections::HashMap,
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
};

use pitui_core::CommitHash;

use crate::GitFailure;

use super::{
    full_oid, is_full_oid, lossy,
    ongoing::{self, Operation, Progress},
    optional, path_from_bytes, run_git, run_git_any, strip_newline,
};

/// The commands whose names a failure of this module reports, without an
/// object id in them: those belong in what Git said.
const START_COMMAND: &str = "git bisect start [<bad> [<good>...]]";
const RESET_COMMAND: &str = "git bisect reset";
const REF_COMMAND: &str = "git rev-parse --verify --quiet <ref>^{commit}";
const MARK_FORMAT: &str = "--format=%(refname)%00%(objectname)";
const DESCRIBE_FORMAT: &str = "--format=%H%x00%h%x00%s";

/// The state file whose presence means a bisect is in progress.
const LOG_FILE: &str = "BISECT_LOG";
/// The state file naming where `bisect reset` returns to.
const START_FILE: &str = "BISECT_START";

/// The most commits a region lists; `truncated` says when there were more.
const MAX_REGION: usize = 100_000;
/// The most candidates the state describes; `candidates_total` counts them
/// all.
const MAX_CANDIDATES: usize = 200;
/// The most bytes of what Git said a mark or a reset keeps.
const MAX_SAID_BYTES: usize = 400;

/// A commit of a bisect, described for display.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BisectCommit {
    pub oid: CommitHash,
    pub short: String,
    pub subject: String,
}

/// What Git has recorded of a bisect in the worktree at `root`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BisectState {
    /// Whether a bisect is in progress: Git wrote `BISECT_LOG` and has not
    /// removed it.
    pub running: bool,
    /// Where `git bisect reset` returns to, as Git recorded it: the branch
    /// name, or the commit id while detached; `None` when Git wrote nothing.
    pub started_from: Option<String>,
    /// The commits marked good, in the order Git listed their refs.
    pub good: Vec<BisectCommit>,
    /// The commit marked bad — `refs/bisect/bad` first.
    pub bad: Vec<BisectCommit>,
    /// The commits skipped.
    pub skipped: Vec<BisectCommit>,
    /// The commit `HEAD` names, where Git stepped to have it tested, while it
    /// is in the region and there is something left to test; `None` when the
    /// bisect is done, ambiguous, or `HEAD` was moved elsewhere.
    pub step: Option<BisectCommit>,
    /// The suspects other than the bad commit — skipped ones included —
    /// nearest the bad commit first, at most [`MAX_CANDIDATES`] of them.
    pub candidates: Vec<BisectCommit>,
    /// How many suspects there are, all of them.
    pub candidates_total: usize,
    /// Whether both a good and a bad commit are known, without which Git
    /// narrows nothing and the numbers above say nothing.
    pub candidates_known: bool,
    /// The commit Git named the first bad one: the bad commit, once no other
    /// suspect is left. `None` while the bisect goes on or cannot decide.
    pub first_bad: Option<BisectCommit>,
    /// Whether only skipped commits are left to test: Git cannot say which is
    /// the first bad commit, and `candidates` lists the ones it could be.
    pub ambiguous: bool,
}

/// The region of a bisect in three listings, newest first in each: every
/// suspect, the ones a bad step would make bad — the descendants of the
/// current step — and the ones a good step would make good — the step and its
/// ancestors. Without a step in the region, everything is on the bad side.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BisectRegions {
    pub suspects: Vec<String>,
    pub from_bad: Vec<String>,
    pub from_good: Vec<String>,
    /// Whether any listing left commits out: a region of more than
    /// [`MAX_REGION`] commits.
    pub truncated: bool,
}

/// The terms to start a bisect with; both may be left out, in which case Git
/// waits for the first mark.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BisectStart {
    pub bad: Option<CommitHash>,
    pub good: Vec<CommitHash>,
}

/// How to judge commits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mark {
    Good,
    Bad,
    Skip,
}

impl Mark {
    /// The word of Git's command.
    pub fn word(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::Bad => "bad",
            Self::Skip => "skip",
        }
    }
}

/// What a mark or a start did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BisectMark {
    /// What Git printed, minus its dump of the first bad commit.
    pub said: String,
    /// Whether Git named the first bad commit.
    pub finished: bool,
    /// Whether only skipped commits are left.
    pub ambiguous: bool,
    /// The state after the command.
    pub state: BisectState,
}

/// What a reset did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BisectReset {
    /// The commit `HEAD` named before the reset.
    pub from: Option<CommitHash>,
    /// The commit `HEAD` names now.
    pub to: Option<CommitHash>,
    /// The branch checked out now, `None` while `HEAD` is detached.
    pub branch: Option<String>,
    /// Whether `HEAD` is back where the bisect started, as Git recorded it;
    /// `false` when Git recorded no start or it names no commit.
    pub back: bool,
    pub said: String,
}

/// Why a bisect command did not run, or did not do what was asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BisectError {
    /// The request was refused before Git ran: the sentence says why.
    Options(String),
    /// The request names no commit: Git's words for it.
    Unknown(String),
    /// Git ran and refused, and its state is as it was; the command and what
    /// Git said.
    Refused { command: String, stderr: String },
    /// Git already has another operation in progress, so a bisect cannot
    /// start; the sentence says what Git has in progress.
    Busy(String),
    /// There is no bisect to mark or to reset.
    NotRunning,
    /// A bisect is in progress already; reset it before starting another.
    AlreadyRunning,
    /// Anything else Git failed at.
    Git(GitFailure),
}

impl fmt::Display for BisectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Options(reason) => write!(formatter, "{reason}"),
            Self::Unknown(reason) => write!(formatter, "{reason}"),
            Self::Refused { command, stderr } => write!(formatter, "{command}: {stderr}"),
            Self::Busy(reason) => write!(formatter, "{reason}"),
            Self::NotRunning => write!(
                formatter,
                "Git has no bisect in progress; start one before marking or resetting"
            ),
            Self::AlreadyRunning => write!(
                formatter,
                "Git has a bisect in progress already; reset it before starting another"
            ),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for BisectError {}

impl From<GitFailure> for BisectError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Reads the bisect of the worktree at `root` from Git's state files and refs:
/// the marks, the suspects, the step, and whether Git has decided. Nothing is
/// run besides reads, and a repository without a bisect reads as one not
/// running.
pub fn state(root: &Path) -> Result<BisectState, GitFailure> {
    let git_dir = git_dir(root)?;
    if !git_dir.join(LOG_FILE).is_file() {
        return Ok(BisectState {
            running: false,
            started_from: None,
            good: Vec::new(),
            bad: Vec::new(),
            skipped: Vec::new(),
            step: None,
            candidates: Vec::new(),
            candidates_total: 0,
            candidates_known: false,
            first_bad: None,
            ambiguous: false,
        });
    }
    let started_from = read_text(&git_dir.join(START_FILE));
    let refs = bisect_refs(root)?;
    let head = head(root)?;
    let (region, count) = if refs.bad.is_empty() {
        (Vec::new(), 0)
    } else {
        region(root, MAX_REGION)?
    };
    let classified = classify(&refs, &region, count);
    let step = if classified.has_step {
        // The step is where Git put `HEAD`; a `HEAD` moved out of the region
        // is no step, and a region too large to list is asked of Git.
        head.filter(|oid| {
            if classified.truncated {
                head_in_region(root, oid, &refs).unwrap_or(false)
            } else {
                region.contains(&oid.0)
            }
        })
    } else {
        None
    };
    let mut wanted: Vec<&str> = Vec::new();
    wanted.extend(refs.good.iter().map(|oid| oid.0.as_str()));
    wanted.extend(refs.bad.iter().map(|oid| oid.0.as_str()));
    wanted.extend(refs.skipped.iter().map(|oid| oid.0.as_str()));
    wanted.extend(
        classified
            .candidates
            .iter()
            .take(MAX_CANDIDATES)
            .map(String::as_str),
    );
    if let Some(step) = &step {
        wanted.push(step.0.as_str());
    }
    let described = describe(root, &wanted)?;
    // The first bad commit is the bad commit too, so nothing is taken out of
    // the descriptions, only read.
    let take = |oid: &str| described.get(oid).cloned();
    Ok(BisectState {
        running: true,
        started_from,
        good: refs.good.iter().filter_map(|oid| take(&oid.0)).collect(),
        bad: refs.bad.iter().filter_map(|oid| take(&oid.0)).collect(),
        skipped: refs.skipped.iter().filter_map(|oid| take(&oid.0)).collect(),
        step: step.and_then(|oid| take(&oid.0)),
        candidates: classified
            .candidates
            .iter()
            .take(MAX_CANDIDATES)
            .filter_map(|oid| take(oid))
            .collect(),
        candidates_total: classified.total,
        candidates_known: !refs.good.is_empty() && !refs.bad.is_empty(),
        first_bad: classified.first_bad.and_then(|oid| take(&oid)),
        ambiguous: classified.ambiguous,
    })
}

/// The region of the bisect in the worktree at `root`, newest first in each
/// listing, from one `git rev-list` in topological order — so the descendants
/// of the step come before it and its ancestors after — split at the step. A
/// repository without a bisect, or one whose bad commit is not known yet,
/// lists nothing.
pub fn regions(root: &Path) -> Result<BisectRegions, GitFailure> {
    let git_dir = git_dir(root)?;
    if !git_dir.join(LOG_FILE).is_file() {
        return Ok(BisectRegions::default());
    }
    let refs = bisect_refs(root)?;
    if refs.bad.is_empty() {
        return Ok(BisectRegions::default());
    }
    let (suspects, count) = region(root, MAX_REGION)?;
    let step = head(root)?.filter(|oid| suspects.contains(&oid.0));
    let split = step.map_or(suspects.len(), |oid| {
        suspects
            .iter()
            .position(|suspect| *suspect == oid.0)
            .unwrap_or(suspects.len())
    });
    Ok(BisectRegions {
        suspects: suspects.clone(),
        from_bad: suspects[..split].to_vec(),
        from_good: suspects[split..].to_vec(),
        truncated: count > suspects.len(),
    })
}

/// Starts a bisect: with a bad commit and good ones when given, as
/// `git bisect start` takes them — the first revision bad, the rest good — or
/// with the good ones alone after a bare start, which Git accepts. An
/// operation in progress is refused before Git runs, since Git would start the
/// bisect over it and fail on the first mark; a bisect already running is
/// refused too. The state is read again afterwards, so the report says what
/// Git did rather than what it was asked.
pub fn start(root: &Path, request: &BisectStart) -> Result<BisectMark, BisectError> {
    refuse_busy(root)?;
    let bad = request
        .bad
        .as_ref()
        .map(|oid| commit_at(root, oid))
        .transpose()?;
    let good = request
        .good
        .iter()
        .map(|oid| commit_at(root, oid))
        .collect::<Result<Vec<CommitHash>, BisectError>>()?;
    let mut args: Vec<OsString> = vec!["bisect".into(), "start".into()];
    let mut said: Vec<u8> = Vec::new();
    let mut complained: Vec<u8> = Vec::new();
    let mut run = |args: Vec<OsString>| -> Result<(), BisectError> {
        let output = run_git_any(root, args, &[])?;
        said.extend(output.stdout);
        complained.extend(output.stderr);
        Ok(())
    };
    match &bad {
        Some(bad) => {
            args.push(bad.0.clone().into());
            args.extend(good.iter().map(|oid| oid.0.clone().into()));
            run(args)?;
        }
        None if good.is_empty() => run(args)?,
        None => {
            // The first revision of `bisect start` is the bad one, so the
            // good commits go to Git one command later.
            run(args)?;
            let mut args: Vec<OsString> = vec!["bisect".into(), "good".into()];
            args.extend(good.iter().map(|oid| oid.0.clone().into()));
            run(args)?;
        }
    }
    let said = said_text(&said, &complained);
    let state = state(root)?;
    if !state.running {
        return Err(BisectError::Refused {
            command: START_COMMAND.to_string(),
            stderr: if said.is_empty() {
                "Git said nothing about why it started no bisect".to_string()
            } else {
                said
            },
        });
    }
    Ok(BisectMark {
        finished: state.first_bad.is_some(),
        ambiguous: state.ambiguous,
        said,
        state,
    })
}

/// Marks commits good, bad or skipped — none means the commit `HEAD` names,
/// as Git takes it — and reads the state again: `finished` when Git named the
/// first bad commit, `ambiguous` when only skipped commits are left. A bisect
/// that is not running is refused before Git runs, since Git would say so
/// itself with an exit status that is not an outcome.
pub fn mark(root: &Path, mark: Mark, oids: &[CommitHash]) -> Result<BisectMark, BisectError> {
    if !running(root)? {
        return Err(BisectError::NotRunning);
    }
    let commits = oids
        .iter()
        .map(|oid| commit_at(root, oid))
        .collect::<Result<Vec<CommitHash>, BisectError>>()?;
    let before = raw_refs(root)?;
    let mut args: Vec<OsString> = vec!["bisect".into(), mark.word().into()];
    args.extend(commits.iter().map(|oid| oid.0.clone().into()));
    let output = run_git_any(root, args, &[])?;
    let said = said_text(&output.stdout, &output.stderr);
    let state = state(root)?;
    let command = format!("git bisect {}", mark.word());
    if !state.running || (!output.status.success() && raw_refs(root)? == before) {
        let stderr = words(&output.stdout, &output.stderr);
        return Err(BisectError::Refused {
            command,
            stderr: if stderr.is_empty() {
                "Git said nothing about why it marked nothing".to_string()
            } else {
                stderr
            },
        });
    }
    Ok(BisectMark {
        finished: state.first_bad.is_some(),
        ambiguous: state.ambiguous,
        said,
        state,
    })
}

/// Ends the bisect: `git bisect reset`, back to the branch or the commit Git
/// recorded at the start. `HEAD` and the branch are read again afterwards, and
/// `back` says whether `HEAD` is where the bisect started; a bisect that is
/// not running is refused before Git runs, because Git would exit 0 and do
/// nothing.
pub fn reset(root: &Path) -> Result<BisectReset, BisectError> {
    let git_dir = git_dir(root)?;
    if !git_dir.join(LOG_FILE).is_file() {
        return Err(BisectError::NotRunning);
    }
    let started_from = read_text(&git_dir.join(START_FILE));
    let start = started_from
        .as_deref()
        .and_then(|text| text.split_whitespace().next())
        .map(|word| commit_named(root, word))
        .transpose()?
        .flatten();
    let from = head(root)?;
    let output = run_git_any(root, ["bisect", "reset"], &[])?;
    if running(root)? {
        let stderr = words(&output.stdout, &output.stderr);
        return Err(BisectError::Refused {
            command: RESET_COMMAND.to_string(),
            stderr: if stderr.is_empty() {
                "Git said nothing about why the bisect goes on".to_string()
            } else {
                stderr
            },
        });
    }
    let to = head(root)?;
    Ok(BisectReset {
        back: to == start,
        from,
        to,
        branch: current_branch(root)?,
        said: said_text(&output.stdout, &output.stderr),
    })
}

/// Refuses to start a bisect over what Git already has: a bisect in progress,
/// another operation, state files this client does not recognise, or unmerged
/// paths with no operation at all — `git bisect start` would go through with
/// all but the first and fail on the first mark instead.
fn refuse_busy(root: &Path) -> Result<(), BisectError> {
    match ongoing::probe(root)? {
        Progress::Running(ongoing) => match &ongoing.operation {
            Operation::Bisect { .. } => Err(BisectError::AlreadyRunning),
            operation => Err(BisectError::Busy(format!(
                "Git has a {} in progress, so no bisect can start; continue or abort it first",
                operation.noun()
            ))),
        },
        Progress::Unrecognized { detail } => Err(BisectError::Busy(format!(
            "Git's in-progress state is not recognised ({detail}), so no bisect can start"
        ))),
        Progress::None => {
            let count = ongoing::conflicts(root)?.len();
            if count == 0 {
                return Ok(());
            }
            Err(BisectError::Busy(format!(
                "{count} {} still unmerged with no operation in progress, so no bisect can start; \
                 mark {} resolved first",
                if count == 1 { "path is" } else { "paths are" },
                if count == 1 { "it" } else { "them" }
            )))
        }
    }
}

/// The refs under `refs/bisect/`, by kind, in the order Git lists them.
#[derive(Default)]
struct BisectRefs {
    good: Vec<CommitHash>,
    bad: Vec<CommitHash>,
    skipped: Vec<CommitHash>,
}

fn parse_refs(bytes: &[u8]) -> BisectRefs {
    let mut refs = BisectRefs::default();
    for record in bytes.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            continue;
        }
        let Some(separator) = record.iter().position(|byte| *byte == 0) else {
            continue;
        };
        let name = lossy(&record[..separator]);
        let Some(name) = name.strip_prefix("refs/bisect/") else {
            continue;
        };
        let oid = lossy(&record[separator + 1..]);
        if !is_full_oid(&oid) {
            continue;
        }
        let oid = CommitHash(oid);
        // `old-` and `new-` are the marks of a bisect started with Git's
        // older vocabulary, read the way `ongoing` reads them.
        if name.starts_with("good-") || name.starts_with("old-") {
            refs.good.push(oid);
        } else if name == "bad" || name.starts_with("new-") {
            refs.bad.push(oid);
        } else if name.starts_with("skip-") {
            refs.skipped.push(oid);
        }
    }
    refs
}

fn bisect_refs(root: &Path) -> Result<BisectRefs, GitFailure> {
    let output = run_git(
        root,
        ["for-each-ref", MARK_FORMAT, "refs/bisect/"],
        &[0],
        &[],
    )?;
    Ok(parse_refs(&output.stdout))
}

/// The refs as Git printed them, to tell a mark that changed nothing.
fn raw_refs(root: &Path) -> Result<Vec<u8>, GitFailure> {
    Ok(run_git(
        root,
        ["for-each-ref", MARK_FORMAT, "refs/bisect/"],
        &[0],
        &[],
    )?
    .stdout)
}

/// The region of the bisect — the ancestors of `refs/bisect/bad` that no good
/// ref reaches — newest first in topological order, at most `cap` commits,
/// and how many there are altogether.
fn region(root: &Path, cap: usize) -> Result<(Vec<String>, usize), GitFailure> {
    let count = run_git(
        root,
        [
            "rev-list",
            "--count",
            "refs/bisect/bad",
            "--not",
            "--glob=refs/bisect/good-*",
        ],
        &[0],
        &[],
    )?;
    let count = String::from_utf8_lossy(&count.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    let output = run_git(
        root,
        [
            "rev-list",
            "--topo-order",
            &format!("--max-count={cap}"),
            "refs/bisect/bad",
            "--not",
            "--glob=refs/bisect/good-*",
        ],
        &[0],
        &[],
    )?;
    let suspects = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| is_full_oid(line))
        .map(str::to_string)
        .collect();
    Ok((suspects, count))
}

/// What the refs and the region say about the bisect, before anything is
/// described for display.
struct Classified {
    /// The suspects other than the bad ones, nearest the bad commit first.
    candidates: Vec<String>,
    /// How many suspects there are other than the bad ones.
    total: usize,
    /// Whether a step is there to be tested: something is left, and not only
    /// skipped commits.
    has_step: bool,
    first_bad: Option<String>,
    ambiguous: bool,
    truncated: bool,
}

/// Reads the refs and the region the way Git's own bisect does: the suspects
/// are the region without the bad commits; nothing else to test means the bad
/// commit is the first bad one; skipped commits only means Git cannot decide.
/// A skipped commit is counted as a suspect, because it may still be the
/// first bad one, and as not there to test, because Git will not step onto it.
fn classify(refs: &BisectRefs, region: &[String], count: usize) -> Classified {
    let in_region = |oid: &CommitHash| region.iter().any(|suspect| suspect == &oid.0);
    let bad = refs.bad.iter().filter(|oid| in_region(oid)).count();
    let total = count.saturating_sub(bad);
    let candidates: Vec<String> = region
        .iter()
        .filter(|suspect| !refs.bad.iter().any(|oid| &oid.0 == *suspect))
        .cloned()
        .collect();
    let skipped = refs.skipped.len();
    let untested = total.saturating_sub(skipped);
    let first_bad = (total == 0).then(|| refs.bad.first().map(|oid| oid.0.clone()));
    Classified {
        total,
        has_step: untested > 0,
        first_bad: first_bad.flatten(),
        ambiguous: total > 0 && untested == 0,
        truncated: count > region.len(),
        candidates,
    }
}

/// Whether `oid` is in the region without listing it: listing the region with
/// `oid` added names nothing more when `oid` is already one of its commits.
/// For a region too large to list.
fn head_in_region(root: &Path, oid: &CommitHash, refs: &BisectRefs) -> Result<bool, GitFailure> {
    let list = |with: Option<&CommitHash>| -> Result<usize, GitFailure> {
        let mut args: Vec<OsString> = vec!["rev-list".into(), "--count".into()];
        args.extend(with.map(|oid| oid.0.clone().into()));
        args.extend(refs.bad.iter().map(|bad| bad.0.clone().into()));
        args.push("--not".into());
        args.push("--glob=refs/bisect/good-*".into());
        let output = run_git(root, args, &[0], &[])?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .unwrap_or(0))
    };
    let count = list(None)?;
    Ok(count > 0 && list(Some(oid))? == count)
}

/// Describes commits — id, abbreviation and subject — in one call over stdin,
/// so a long list never meets a command line's length limit. An id that is
/// not a full one is left out: the caller finds nothing where it expected a
/// commit.
fn describe(root: &Path, oids: &[&str]) -> Result<HashMap<String, BisectCommit>, GitFailure> {
    let mut commits = HashMap::new();
    let oids: Vec<&str> = oids
        .iter()
        .copied()
        .filter(|oid| is_full_oid(oid))
        .collect();
    if oids.is_empty() {
        return Ok(commits);
    }
    let input: Vec<u8> = oids
        .iter()
        .flat_map(|oid| format!("{oid}\n").into_bytes())
        .collect();
    let output = run_git(
        root,
        ["rev-list", "--stdin", "--no-walk=unsorted", DESCRIBE_FORMAT],
        &[0],
        &input,
    )?;
    let mut lines = output.stdout.split(|byte| *byte == b'\n');
    while let (Some(header), Some(record)) = (lines.next(), lines.next()) {
        if !header.starts_with(b"commit ") {
            continue;
        }
        let fields: Vec<&[u8]> = record.split(|byte| *byte == 0).collect();
        if fields.len() < 3 {
            continue;
        }
        let oid = lossy(fields[0]);
        commits.insert(
            oid.clone(),
            BisectCommit {
                oid: CommitHash(oid),
                short: lossy(fields[1]),
                subject: lossy(fields[2]),
            },
        );
    }
    Ok(commits)
}

/// Whether Git has a bisect in progress: `BISECT_LOG` is there.
fn running(root: &Path) -> Result<bool, GitFailure> {
    Ok(git_dir(root)?.join(LOG_FILE).is_file())
}

/// The git-dir of the worktree at `root` as Git reports it: `.git` itself, or
/// the private directory of a linked worktree, which is where the state files
/// of a bisect live.
fn git_dir(root: &Path) -> Result<PathBuf, GitFailure> {
    let output = run_git(root, ["rev-parse", "--git-dir"], &[0], &[])?;
    let path = path_from_bytes(strip_newline(&output.stdout));
    Ok(if path.is_absolute() {
        path
    } else {
        root.join(path)
    })
}

/// A state file as text, trimmed; `None` when it cannot be read or is empty.
fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// The commit `HEAD` names, `None` while the current branch is unborn.
fn head(root: &Path) -> Result<Option<CommitHash>, GitFailure> {
    ref_head(root, "HEAD")
}

/// The commit a ref names, `None` when there is no such ref.
fn ref_head(root: &Path, reference: &str) -> Result<Option<CommitHash>, GitFailure> {
    optional(root, ["rev-parse", "--verify", "--quiet", reference])?
        .map(|oid| full_oid(REF_COMMAND, &oid))
        .transpose()
}

/// The current branch's short name, `None` while `HEAD` is detached.
fn current_branch(root: &Path) -> Result<Option<String>, GitFailure> {
    optional(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])
}

/// The commit `text` names, as a full id; `None` when it names none.
fn commit_named(root: &Path, text: &str) -> Result<Option<CommitHash>, BisectError> {
    Ok(optional(
        root,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{text}^{{commit}}"),
        ],
    )?
    .map(|oid| full_oid(REF_COMMAND, &oid))
    .transpose()?)
}

/// A commit by full id, or Git's words for why there is none: an id that is
/// not a full one is refused before Git runs, since this client hands Git
/// nothing else.
fn commit_at(root: &Path, oid: &CommitHash) -> Result<CommitHash, BisectError> {
    if !is_full_oid(&oid.0) {
        return Err(BisectError::Options(format!(
            "{:?} is not a full commit id, and this client hands Git nothing else; no Git command \
             was run",
            oid.0
        )));
    }
    commit_named(root, &oid.0)?
        .ok_or_else(|| BisectError::Unknown(format!("Git has no commit {oid:?}; nothing was run")))
}

/// What Git printed, stdout first and then stderr, trimmed, with its dump of
/// the first bad commit — everything from the `commit <oid>` line on — left
/// out, capped at [`MAX_SAID_BYTES`] bytes without splitting a character.
fn said_text(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::new();
    for stream in [stdout, stderr] {
        for line in String::from_utf8_lossy(stream)
            .split(['\n', '\r'])
            .map(str::trim_end)
            .filter(|line| !line.is_empty())
        {
            // `git show` names the commit first, decorations or not.
            if line
                .strip_prefix("commit ")
                .and_then(|rest| rest.split_whitespace().next())
                .is_some_and(is_full_oid)
            {
                break;
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
        }
    }
    if text.len() > MAX_SAID_BYTES {
        let mut cut = MAX_SAID_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
    text
}

/// What Git printed on both streams, trimmed: stderr when it said anything,
/// as a refusal does, and stdout otherwise.
fn words(stdout: &[u8], stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    String::from_utf8_lossy(stdout).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const C: &str = "3333333333333333333333333333333333333333";
    const D: &str = "4444444444444444444444444444444444444444";

    fn oid(text: &str) -> CommitHash {
        CommitHash(text.to_string())
    }

    #[test]
    fn marks_name_themselves_the_way_git_does() {
        assert_eq!(Mark::Good.word(), "good");
        assert_eq!(Mark::Bad.word(), "bad");
        assert_eq!(Mark::Skip.word(), "skip");
    }

    #[test]
    fn bisect_refs_are_sorted_by_kind_and_by_git_s_vocabulary() {
        let record = format!(
            "refs/bisect/bad\0{A}\nrefs/bisect/good-{B}\0{B}\nrefs/bisect/old-{C}\0{C}\nrefs/bisect/skip-{D}\0{D}\nrefs/bisect/new-{D}\0{D}\nrefs/bisect/pending\0not-an-id\n"
        );
        let refs = parse_refs(record.as_bytes());
        assert_eq!(refs.bad, vec![oid(A), oid(D)]);
        assert_eq!(refs.good, vec![oid(B), oid(C)]);
        assert_eq!(refs.skipped, vec![oid(D)]);
    }

    #[test]
    fn the_bad_commit_is_the_first_bad_one_once_nothing_else_is_a_suspect() {
        let mut refs = BisectRefs::default();
        refs.bad.push(oid(A));
        // The region is the bad commit alone: done.
        let classified = classify(&refs, &[A.to_string()], 1);
        assert_eq!(classified.total, 0);
        assert_eq!(classified.first_bad, Some(A.to_string()));
        assert!(!classified.has_step);
        assert!(!classified.ambiguous);
        // Two suspects left: a step is there to test.
        let classified = classify(&refs, &[A, B, C].map(String::from), 3);
        assert_eq!(classified.total, 2);
        assert_eq!(classified.candidates, vec![B.to_string(), C.to_string()]);
        assert!(classified.has_step);
        assert_eq!(classified.first_bad, None);
        // Both suspects skipped: ambiguous, and the candidates are them.
        refs.skipped = vec![oid(B), oid(C)];
        let classified = classify(&refs, &[A, B, C].map(String::from), 3);
        assert!(classified.ambiguous);
        assert!(!classified.has_step);
        assert_eq!(classified.candidates.len(), 2);
        assert_eq!(classified.first_bad, None);
        // One of them unskipped: a step again.
        refs.skipped = vec![oid(B)];
        let classified = classify(&refs, &[A, B, C].map(String::from), 3);
        assert!(!classified.ambiguous);
        assert!(classified.has_step);
    }

    #[test]
    fn a_region_too_large_to_list_says_so() {
        let mut refs = BisectRefs::default();
        refs.bad.push(oid(A));
        let classified = classify(&refs, &[A.to_string()], 50_000);
        assert!(classified.truncated);
        assert_eq!(classified.total, 49_999);
        assert!(classified.has_step);
    }

    #[test]
    fn said_drops_git_s_dump_of_the_first_bad_commit_and_keeps_the_rest() {
        let stdout = format!(
            "{A} is the first bad commit\ncommit {A}\nAuthor: T <t@x>\n    subject\ndiff --git a/f b/f\n"
        );
        let stderr = "Bisecting: 0 revisions left to test after this (roughly 0 steps)\n";
        assert_eq!(
            said_text(stdout.as_bytes(), stderr.as_bytes()),
            format!(
                "{A} is the first bad commit\nBisecting: 0 revisions left to test after this (roughly 0 steps)"
            )
        );
        // A subject that happens to start with "commit" is no header.
        assert_eq!(
            said_text(b"[abc] commit the thing\n", b""),
            "[abc] commit the thing"
        );
        let long = "x".repeat(MAX_SAID_BYTES + 10);
        let text = said_text(long.as_bytes(), b"");
        assert_eq!(text.len(), MAX_SAID_BYTES + '…'.len_utf8());
        assert!(text.ends_with('…'));
        assert_eq!(words(b"out", b" err "), "err");
        assert_eq!(words(b" out ", b""), "out");
    }
}
