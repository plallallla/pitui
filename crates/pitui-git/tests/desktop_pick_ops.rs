//! Integration tests for the cherry-picks and reverts of the desktop client,
//! all against throwaway repositories on disk: what a sequence would do before
//! anything runs, what it did afterwards — read from `HEAD`, the sequencer and
//! the index, never from an exit status — what Git refused and left untouched,
//! the merge-commit rule, the empty pick Git stops on, and resuming or aborting
//! through the operation strip's own actions.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use pitui_core::CommitHash;
use pitui_git::desktop::{
    ongoing::{self, Action, Operation, Progress},
    pick_ops::{
        PickError, PickOutcome, PickPreview, PickRequest, RevertRequest, cherry_pick, preview_pick,
        preview_revert, revert,
    },
};
use tempfile::TempDir;

const AUTHOR: &str = "Pitui Test";
const EMAIL: &str = "pitui@example.invalid";

/// Variables that would point the throwaway repository at the caller's, for
/// example when the tests run from inside a Git hook.
const INHERITED_REPO_ENV: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// Identity the caller's environment may already carry; the throwaway
/// repositories name their own.
const INHERITED_IDENTITY_ENV: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// A throwaway repository in `<temp>/repo` with two files committed on `main`
/// and no remote: picks and reverts never leave the repository. The Git of the
/// fixture runs with an empty configuration of its own; the boundary under test
/// runs with this process's, so the repository configures what a host could
/// otherwise decide — line endings, signing, identity.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    path: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let path = temp.path().join("repo");
        fs::create_dir_all(&path).unwrap();
        let repository = Self {
            _temp: temp,
            config,
            path,
        };
        repository.git(&["init", "--quiet", "-b", "main"]);
        // The files a test writes are the same bytes everywhere, so a fixture
        // reads back identically on macOS and on Windows.
        repository.git(&["config", "core.autocrlf", "false"]);
        repository.git(&["config", "user.name", AUTHOR]);
        repository.git(&["config", "user.email", EMAIL]);
        repository.git(&["config", "commit.gpgsign", "false"]);
        repository.write("a.txt", "base\n");
        repository.write("b.txt", "b\n");
        repository.commit("initial", &["a.txt", "b.txt"]);
        repository
    }

    /// The Git process of the fixture: an empty configuration of its own, and
    /// neither a repository nor an identity of the caller's environment.
    fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", ":");
        for name in INHERITED_REPO_ENV {
            command.env_remove(name);
        }
        for name in INHERITED_IDENTITY_ENV {
            command.env_remove(name);
        }
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self
            .command(&self.path)
            .args(args)
            .output()
            .expect("git executable to run");
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    }

    /// Runs Git where a failure is part of the fixture, for example a merge that
    /// is meant to stop on a conflict.
    fn attempt(&self, args: &[&str]) -> Output {
        self.command(&self.path).args(args).output().unwrap()
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }

    /// The contents of the files named, to compare them in one go.
    fn files(&self, names: &[&str]) -> Vec<String> {
        names.iter().map(|name| self.read(name)).collect()
    }

    fn exists(&self, name: &str) -> bool {
        self.path.join(name).exists()
    }

    fn stage(&self, paths: &[&str]) {
        let mut add = vec!["add", "--"];
        add.extend_from_slice(paths);
        self.git(&add);
    }

    /// A fixture commit of the files named, with the identity of the
    /// repository; the new `HEAD`.
    fn commit(&self, message: &str, paths: &[&str]) -> CommitHash {
        self.stage(paths);
        self.git(&["commit", "--quiet", "-m", message]);
        self.head()
    }

    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    fn branch(&self) -> String {
        self.git(&["branch", "--show-current"])
    }

    /// The subject of `oid` as Git prints it.
    fn subject(&self, oid: &CommitHash) -> String {
        self.git(&["log", "-1", "--format=%s", &oid.0])
    }

    /// The whole message of `oid`, which is where `-x` leaves the origin and a
    /// revert names what it undid.
    fn message(&self, oid: &CommitHash) -> String {
        self.git(&["log", "-1", "--format=%B", &oid.0])
    }

    fn checkout(&self, branch: &str) {
        self.git(&["checkout", "--quiet", branch]);
    }

    /// The porcelain status without untracked files, leading spaces kept: they
    /// are the state.
    fn status(&self) -> String {
        self.git(&["status", "--porcelain", "--untracked-files=no"])
    }

    /// The unmerged paths of the index, as Git lists them.
    fn unmerged(&self) -> Vec<String> {
        self.git(&["diff", "--name-only", "--diff-filter=U"])
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect()
    }

    /// The parents of a commit, in Git's order.
    fn parents(&self, oid: &CommitHash) -> Vec<CommitHash> {
        self.git(&["rev-list", "--parents", "-1", &oid.0])
            .split_whitespace()
            .skip(1)
            .map(|oid| CommitHash(oid.to_string()))
            .collect()
    }

    /// Abbreviated the way Git abbreviates `oid` in this repository.
    fn short(&self, oid: &CommitHash) -> String {
        self.git(&["rev-parse", "--short", &oid.0])
    }

    fn checkout_side(&self) {
        self.git(&["checkout", "--quiet", "-b", "side", "main"]);
    }

    /// `side` adds three commits off `main`, one file each, so picking all three
    /// onto `main` is clean; leaves `main` checked out. The commits, oldest
    /// first.
    fn clean_three(&self) -> Vec<CommitHash> {
        self.checkout_side();
        self.write("c.txt", "c\n");
        let first = self.commit("side adds c", &["c.txt"]);
        self.write("d.txt", "d\n");
        let second = self.commit("side adds d", &["d.txt"]);
        self.write("e.txt", "e\n");
        let third = self.commit("side adds e", &["e.txt"]);
        self.checkout("main");
        vec![first, second, third]
    }

    /// `main` fast-forwards to `side`, so its commits are in `HEAD`: what a
    /// revert needs, since undoing a change `HEAD` does not have is empty.
    fn take_side(&self) {
        self.git(&["merge", "--quiet", "--ff-only", "side"]);
    }

    /// `side` adds three commits off `main` — `c.txt`, a rewrite of `a.txt`,
    /// `d.txt` — and `main` itself rewrote `a.txt` afterwards, so the middle one
    /// conflicts and the others do not; leaves `main` checked out. The commits,
    /// oldest first.
    fn three_with_a_conflict_in_the_middle(&self) -> Vec<CommitHash> {
        self.checkout_side();
        self.write("c.txt", "c\n");
        let first = self.commit("side adds c", &["c.txt"]);
        self.write("a.txt", "theirs\n");
        let second = self.commit("side rewrites a", &["a.txt"]);
        self.write("d.txt", "d\n");
        let third = self.commit("side adds d", &["d.txt"]);
        self.checkout("main");
        self.write("a.txt", "ours\n");
        self.commit("main rewrites a", &["a.txt"]);
        vec![first, second, third]
    }

    /// `side` adds three commits that each rewrite `n.txt` in turn, so picking
    /// them oldest first is clean and picking one without the one before it is
    /// not; leaves `main` checked out. The commits, oldest first.
    fn three_layers(&self) -> Vec<CommitHash> {
        self.git(&["checkout", "--quiet", "-b", "layers", "main"]);
        self.write("n.txt", "1\n");
        let first = self.commit("side adds n", &["n.txt"]);
        self.write("n.txt", "2\n");
        let second = self.commit("side rewrites n", &["n.txt"]);
        self.write("n.txt", "3\n");
        let third = self.commit("side rewrites n again", &["n.txt"]);
        self.checkout("main");
        vec![first, second, third]
    }

    /// A merge commit: `topic` adds `t.txt` off `main`, `main` adds `p.txt`, and
    /// the branch `with-merge` merges `topic` into that; leaves `main` checked
    /// out at the commit before the merge. The merge commit and the commit
    /// `main` is at.
    fn merge_commit(&self) -> (CommitHash, CommitHash) {
        self.git(&["checkout", "--quiet", "-b", "topic"]);
        self.write("t.txt", "t\n");
        self.commit("topic adds t", &["t.txt"]);
        self.checkout("main");
        self.write("p.txt", "p\n");
        let before = self.commit("main adds p", &["p.txt"]);
        self.git(&["checkout", "--quiet", "-b", "with-merge"]);
        self.git(&["merge", "--quiet", "--no-ff", "--no-edit", "topic"]);
        let merge = self.head();
        assert_eq!(self.parents(&merge).len(), 2);
        self.checkout("main");
        (merge, before)
    }

    /// An orphan branch `fresh` with one root commit holding `z.txt` only; leaves
    /// `main` checked out. The root commit.
    fn root_commit(&self) -> CommitHash {
        self.git(&["checkout", "--quiet", "--orphan", "fresh"]);
        self.git(&["rm", "--quiet", "-r", "--cached", "."]);
        self.git(&["clean", "--quiet", "-f"]);
        self.write("z.txt", "z\n");
        let root = self.commit("root of fresh", &["z.txt"]);
        self.checkout("main");
        root
    }

    /// Stops a merge of `side` into `main` on the conflict of `a.txt`, as the
    /// client finds it; `side` has to disagree with `main` there.
    fn stop_merge_of_side(&self, side: &CommitHash) {
        self.attempt(&["merge", "--no-edit", "--no-autostash", "--", &side.0]);
        assert_eq!(self.unmerged(), ["a.txt"]);
    }
}

fn pick(commits: &[CommitHash]) -> PickRequest {
    PickRequest {
        commits: commits.to_vec(),
        record_origin: false,
        mainline: None,
    }
}

fn revert_of(commits: &[CommitHash]) -> RevertRequest {
    RevertRequest {
        commits: commits.to_vec(),
        mainline: None,
    }
}

/// A one-commit request from a reference.
fn one(oid: &CommitHash) -> &[CommitHash] {
    std::slice::from_ref(oid)
}

/// What `ongoing` reports while an operation waits for the person.
fn running(repo: &Repo) -> ongoing::Ongoing {
    match ongoing::probe(&repo.path).unwrap() {
        Progress::Running(ongoing) => ongoing,
        Progress::None | Progress::Unrecognized { .. } => {
            panic!("expected an operation to be in progress")
        }
    }
}

#[test]
fn a_clean_pick_applies_three_oldest_first_and_records_where_each_came_from() {
    let repo = Repo::new();
    let commits = repo.clean_three();
    let from = repo.head();
    let mut request = pick(&commits);
    request.record_origin = true;
    let report = cherry_pick(&repo.path, &request).unwrap();
    let to = repo.head();
    assert_eq!(
        report.outcome,
        PickOutcome::Applied {
            from: from.clone(),
            to: to.clone(),
            applied: 3
        }
    );
    assert_eq!(repo.branch(), "main");
    assert_eq!(repo.status(), "");
    // One new commit per requested commit, in the order given, each on the one
    // before, and each carrying the id of the commit it came from.
    let mut walk = vec![to.clone()];
    for _ in 0..2 {
        let parent = repo.parents(walk.last().unwrap())[0].clone();
        walk.push(parent);
    }
    for (new, origin) in walk.iter().zip(commits.iter().rev()) {
        assert_eq!(repo.subject(new), repo.subject(origin));
        assert!(
            repo.message(new)
                .contains(&format!("(cherry picked from commit {})", origin.0)),
            "{}",
            repo.message(new)
        );
    }
    assert_eq!(repo.parents(&walk[2]), std::slice::from_ref(&from));
    // The files of all three are there.
    assert_eq!(
        repo.files(&["c.txt", "d.txt", "e.txt"]),
        ["c\n", "d\n", "e\n"]
    );
    assert_eq!(repo.read("a.txt"), "base\n");
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
}

#[test]
fn a_sequence_stops_on_the_conflicting_commit_and_says_what_is_left() {
    let repo = Repo::new();
    let commits = repo.three_with_a_conflict_in_the_middle();
    let from = repo.head();
    let report = cherry_pick(&repo.path, &pick(&commits)).unwrap();
    assert_eq!(
        report.outcome,
        PickOutcome::Stopped {
            at: commits[1].clone(),
            done: 1,
            remaining: 1,
            conflicts: vec![pitui_core::GitPath::from("a.txt")]
        }
    );
    // The repository agrees: the first got its commit, the second is in progress
    // with the third still queued, and `a.txt` is unmerged.
    assert_eq!(repo.subject(&repo.head()), "side adds c");
    assert_eq!(repo.parents(&repo.head()), std::slice::from_ref(&from));
    let ongoing = running(&repo);
    assert_eq!(ongoing.operation.noun(), "cherry-pick");
    match ongoing.operation {
        Operation::CherryPick { commit, remaining } => {
            assert_eq!(commit.oid, commits[1]);
            assert_eq!(remaining, 1);
        }
        other => panic!("expected a cherry-pick, got {}", other.noun()),
    }
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert!(!repo.exists("d.txt"));
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("CONFLICT") && line.contains("a.txt")),
        "{:?}",
        report.said
    );
    // The strip's own continue finishes it once the path is resolved.
    repo.write("a.txt", "resolved\n");
    repo.stage(&["a.txt"]);
    ongoing::execute(&repo.path, Action::Continue).unwrap();
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
    assert_eq!(repo.status(), "");
    let to = repo.head();
    assert_eq!(repo.subject(&to), "side adds d");
    let resolved = repo.parents(&to)[0].clone();
    assert_eq!(repo.subject(&resolved), "side rewrites a");
    assert_eq!(repo.read("a.txt"), "resolved\n");
    assert_eq!(repo.read("d.txt"), "d\n");
    // One sequence of three: the whole of it is `from..HEAD`.
    assert_eq!(
        repo.git(&["rev-list", "--count", &format!("{}..{}", from.0, to.0)]),
        "3"
    );
}

#[test]
fn aborting_a_stopped_pick_puts_everything_back() {
    let repo = Repo::new();
    let commits = repo.three_with_a_conflict_in_the_middle();
    let from = repo.head();
    let report = cherry_pick(&repo.path, &pick(&commits)).unwrap();
    assert!(matches!(report.outcome, PickOutcome::Stopped { .. }));
    // The conflict is in the working tree until the sequence is aborted.
    assert!(repo.read("a.txt").contains("<<<<<<<"));
    assert!(repo.exists("c.txt"));
    ongoing::execute(&repo.path, Action::Abort).unwrap();
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
    assert_eq!(repo.head(), from);
    assert_eq!(repo.status(), "");
    assert_eq!(repo.read("a.txt"), "ours\n");
    assert!(!repo.exists("c.txt"));
    assert!(!repo.exists("d.txt"));
    assert!(!repo.exists(".git/sequencer"));
}

#[test]
fn a_merge_is_refused_without_a_mainline_and_applied_with_one() {
    let repo = Repo::new();
    let (merge, before) = repo.merge_commit();
    let from = repo.head();
    assert_eq!(from, before);
    // Without a mainline the request is refused before Git runs, whatever way
    // it goes.
    for error in [
        cherry_pick(&repo.path, &pick(one(&merge))).unwrap_err(),
        revert(&repo.path, &revert_of(one(&merge))).unwrap_err(),
        preview_pick(&repo.path, &pick(one(&merge))).unwrap_err(),
        preview_revert(&repo.path, &revert_of(one(&merge))).unwrap_err(),
    ] {
        let PickError::Options(reason) = error else {
            panic!("expected a refusal before Git ran, got {error:?}")
        };
        assert!(reason.contains("is a merge commit"), "{reason}");
    }
    assert_eq!(repo.head(), from);
    // A mainline that is not a parent, or one named for commits that are no
    // merge, is refused the same way.
    let mut request = pick(one(&merge));
    request.mainline = Some(3);
    match cherry_pick(&repo.path, &request) {
        Err(PickError::Options(reason)) => assert!(reason.contains("parent 3"), "{reason}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    match cherry_pick(
        &repo.path,
        &PickRequest {
            mainline: Some(1),
            ..pick(one(&before))
        },
    ) {
        Err(PickError::Options(reason)) => assert!(reason.contains("no commit"), "{reason}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), from);
    // With the first parent named, the merge lands on `main` as one commit
    // carrying exactly the merge's tree.
    request.mainline = Some(1);
    let preview = preview_pick(&repo.path, &request).unwrap();
    assert!(preview.steps[0].conflicts.is_empty());
    assert!(!preview.steps[0].already_there);
    let report = cherry_pick(&repo.path, &request).unwrap();
    let PickOutcome::Applied { applied, .. } = report.outcome else {
        panic!("expected the pick to apply, got {:?}", report.outcome)
    };
    assert_eq!(applied, 1);
    let to = repo.head();
    assert_eq!(repo.parents(&to), [from]);
    assert_eq!(
        repo.git(&["rev-parse", &format!("{}^{{tree}}", to.0)]),
        repo.git(&["rev-parse", &format!("{}^{{tree}}", merge.0)])
    );
    assert_eq!(repo.files(&["p.txt", "t.txt"]), ["p\n", "t\n"]);
    assert_eq!(repo.status(), "");
    // Undoing the merge itself needs the mainline too: on the branch that has
    // it, the revert takes the side's change back out and nothing else.
    repo.checkout("with-merge");
    let report = revert(
        &repo.path,
        &RevertRequest {
            commits: vec![merge.clone()],
            mainline: Some(1),
        },
    )
    .unwrap();
    assert!(matches!(
        report.outcome,
        PickOutcome::Applied { applied: 1, .. }
    ));
    assert_eq!(
        repo.subject(&repo.head()),
        format!("Revert \"{}\"", repo.subject(&merge))
    );
    assert!(!repo.exists("t.txt"));
    assert_eq!(repo.read("p.txt"), "p\n");
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^{tree}"]),
        repo.git(&["rev-parse", &format!("{}^{{tree}}", before.0)])
    );
}

#[test]
fn a_request_naming_nothing_or_no_commit_is_refused_before_git_runs() {
    let repo = Repo::new();
    let commits = repo.clean_three();
    let from = repo.head();
    match cherry_pick(&repo.path, &pick(&[])) {
        Err(PickError::Options(reason)) => {
            assert!(reason.contains("No commit was selected"), "{reason}")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    // An abbreviated id is never handed to Git, whatever it would resolve to.
    let short = CommitHash(repo.short(&commits[0]));
    match cherry_pick(&repo.path, &pick(&[short])) {
        Err(PickError::Options(reason)) => {
            assert!(reason.contains("not a full commit id"), "{reason}")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    // A full id that names nothing, and one that names a tree: Git's words.
    let nowhere = CommitHash("ab".repeat(20));
    match cherry_pick(&repo.path, &pick(one(&nowhere))) {
        Err(PickError::Unknown(reason)) => {
            assert!(reason.contains(&nowhere.0), "{reason}");
            assert!(reason.contains("ababab"), "{reason}")
        }
        other => panic!("expected Git's words, got {other:?}"),
    }
    let tree = CommitHash(repo.git(&["rev-parse", &format!("{}^{{tree}}", commits[0].0)]));
    match preview_revert(&repo.path, &revert_of(one(&tree))) {
        Err(PickError::Unknown(reason)) => assert!(reason.contains(&tree.0), "{reason}"),
        other => panic!("expected Git's words, got {other:?}"),
    }
    // Nothing moved, and nothing is in progress.
    assert_eq!(repo.head(), from);
    assert_eq!(repo.status(), "");
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
}

#[test]
fn nothing_starts_over_an_operation_in_progress_or_over_unmerged_paths() {
    let repo = Repo::new();
    let commits = repo.three_with_a_conflict_in_the_middle();
    let side = commits[2].clone();
    let from = repo.head();
    repo.stop_merge_of_side(&side);
    match cherry_pick(&repo.path, &pick(&commits)) {
        Err(PickError::Busy(reason)) => {
            assert!(reason.contains("merge in progress"), "{reason}")
        }
        other => panic!("expected a busy refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), from);
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert!(repo.exists(".git/MERGE_HEAD"));
    // The same rule for a stopped pick: a second sequence does not start.
    repo.git(&["merge", "--abort"]);
    let report = cherry_pick(&repo.path, &pick(&commits)).unwrap();
    assert!(matches!(report.outcome, PickOutcome::Stopped { .. }));
    let stopped = repo.head();
    match revert(&repo.path, &revert_of(one(&side))) {
        Err(PickError::Busy(reason)) => {
            assert!(reason.contains("cherry-pick in progress"), "{reason}")
        }
        other => panic!("expected a busy refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), stopped);
    ongoing::execute(&repo.path, Action::Abort).unwrap();
    // Unmerged paths with no operation at all — what `merge --quit` leaves — are
    // refused too, since Git would refuse them itself.
    repo.stop_merge_of_side(&side);
    repo.git(&["merge", "--quit"]);
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
    assert_eq!(repo.unmerged(), ["a.txt"]);
    let head = repo.head();
    match cherry_pick(&repo.path, &pick(&[side])) {
        Err(PickError::Busy(reason)) => {
            assert!(reason.contains("1 path is still unmerged"), "{reason}")
        }
        other => panic!("expected a busy refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), head);
}

#[test]
fn local_changes_in_the_way_are_refused_and_left_alone() {
    let repo = Repo::new();
    let commits = repo.clean_three();
    let from = repo.head();
    // An untracked file the first commit would add: Git refuses before touching
    // anything, and leaves its sequencer behind for a sequence of several.
    repo.write("c.txt", "mine\n");
    match cherry_pick(&repo.path, &pick(&commits)) {
        Err(PickError::Refused { command, stderr }) => {
            assert!(command.starts_with("git cherry-pick"), "{command}");
            assert!(stderr.contains("would be overwritten"), "{stderr}");
        }
        other => panic!("expected Git's refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), from);
    assert_eq!(repo.read("c.txt"), "mine\n");
    assert!(!repo.exists("d.txt"));
    // The sequencer Git left is put back: nothing is in progress and nothing is
    // left behind for the next sequence to trip over.
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
    assert!(!repo.exists(".git/sequencer"));
    assert_eq!(repo.status(), "");
    // The same for a change Git refuses at the second commit: the first was
    // applied by then, and the refusal undoes it with the sequence.
    repo.git(&["add", "--", "c.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main adds c its way"]);
    repo.write("d.txt", "mine\n");
    repo.git(&["add", "--", "d.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main adds d its way"]);
    let from = repo.head();
    repo.write("d.txt", "dirty\n");
    match cherry_pick(&repo.path, &pick(&commits[1..3])) {
        Err(PickError::Refused { stderr, .. }) => {
            assert!(stderr.contains("would be overwritten"), "{stderr}");
        }
        other => panic!("expected Git's refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), from);
    assert_eq!(repo.read("d.txt"), "dirty\n");
    assert!(!repo.exists("e.txt"));
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
    assert!(!repo.exists(".git/sequencer"));
    // A single commit leaves nothing behind for Git to be put back from.
    repo.write("e.txt", "mine\n");
    match cherry_pick(&repo.path, &pick(&commits[2..3])) {
        Err(PickError::Refused { stderr, .. }) => {
            assert!(stderr.contains("would be overwritten"), "{stderr}");
        }
        other => panic!("expected Git's refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), from);
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
}

#[test]
fn a_preview_names_the_conflicts_of_each_step_and_the_branch() {
    let repo = Repo::new();
    let commits = repo.three_with_a_conflict_in_the_middle();
    let preview: PickPreview = preview_pick(&repo.path, &pick(&commits)).unwrap();
    assert_eq!(preview.branch.as_deref(), Some("main"));
    assert_eq!(preview.steps.len(), 3);
    for (step, oid) in preview.steps.iter().zip(&commits) {
        assert_eq!(step.oid, *oid);
        assert_eq!(step.short, repo.short(oid));
        assert_eq!(step.subject, repo.subject(oid));
        assert!(step.unknown.is_none(), "{:?}", step.unknown);
        assert!(!step.already_there);
    }
    assert!(preview.steps[0].conflicts.is_empty());
    assert_eq!(
        preview.steps[1].conflicts,
        [pitui_core::GitPath::from("a.txt")]
    );
    assert!(preview.steps[2].conflicts.is_empty());
    // The preview changes nothing.
    assert_eq!(repo.status(), "");
    // Each step is tried against `HEAD` on its own, so a sequence that applies
    // cleanly can still be predicted to conflict: a commit that rewrites what
    // the one before it added looks like a modify/delete against `HEAD`, which
    // does not have the file yet. Only the commit that adds the file is clean,
    // and the sequence itself is clean, oldest first.
    let layered = repo.three_layers();
    let preview = preview_pick(&repo.path, &pick(&layered)).unwrap();
    assert!(preview.steps[0].conflicts.is_empty());
    assert_eq!(
        preview.steps[1].conflicts,
        [pitui_core::GitPath::from("n.txt")]
    );
    assert_eq!(
        preview.steps[2].conflicts,
        [pitui_core::GitPath::from("n.txt")]
    );
    let report = cherry_pick(&repo.path, &pick(&layered)).unwrap();
    assert!(matches!(
        report.outcome,
        PickOutcome::Applied { applied: 3, .. }
    ));
    assert_eq!(repo.read("n.txt"), "3\n");
    // A detached `HEAD` is no branch to land on.
    repo.git(&["checkout", "--quiet", "--detach"]);
    let preview = preview_pick(&repo.path, &pick(&layered)).unwrap();
    assert_eq!(preview.branch, None);
}

#[test]
fn a_root_commit_is_not_predicted_but_picks_fine() {
    let repo = Repo::new();
    let root = repo.root_commit();
    let from = repo.head();
    let preview = preview_pick(&repo.path, &pick(one(&root))).unwrap();
    assert_eq!(
        preview.steps[0].unknown,
        Some(format!(
            "{} has no parent, so there is no base to try it against",
            repo.short(&root)
        ))
    );
    assert!(preview.steps[0].conflicts.is_empty());
    let preview = preview_revert(&repo.path, &revert_of(one(&root))).unwrap();
    assert_eq!(
        preview.steps[0].unknown,
        Some(format!(
            "{} has no parent, so there is nothing to try the revert against",
            repo.short(&root)
        ))
    );
    // Git itself tries it against the empty tree, so it applies.
    let report = cherry_pick(&repo.path, &pick(&[root])).unwrap();
    assert!(matches!(
        report.outcome,
        PickOutcome::Applied { applied: 1, .. }
    ));
    assert_eq!(repo.parents(&repo.head()), [from]);
    assert_eq!(repo.read("z.txt"), "z\n");
}

#[test]
fn a_commit_already_in_head_is_predicted_and_stops_the_pick_empty() {
    let repo = Repo::new();
    let commits = repo.clean_three();
    assert!(matches!(
        cherry_pick(&repo.path, &pick(&commits)).unwrap().outcome,
        PickOutcome::Applied { applied: 3, .. }
    ));
    let before = repo.head();
    // Every pick would change nothing: merge-tree hands back `HEAD`'s own tree.
    // The reverts are real changes — the commits are in `HEAD` — and clean.
    let preview = preview_pick(&repo.path, &pick(&commits)).unwrap();
    assert_eq!(preview.steps.len(), 3);
    assert!(
        preview
            .steps
            .iter()
            .all(|step| step.already_there && step.conflicts.is_empty() && step.unknown.is_none())
    );
    let preview = preview_revert(&repo.path, &revert_of(&commits)).unwrap();
    assert!(
        preview
            .steps
            .iter()
            .all(|step| !step.already_there && step.conflicts.is_empty())
    );
    // Git stops an empty pick rather than making an empty commit: nothing is
    // unmerged and nothing else is queued, and the strip's skip ends it.
    let report = cherry_pick(&repo.path, &pick(&commits[0..1])).unwrap();
    assert_eq!(
        report.outcome,
        PickOutcome::Stopped {
            at: commits[0].clone(),
            done: 0,
            remaining: 0,
            conflicts: vec![]
        }
    );
    assert_eq!(repo.head(), before);
    assert_eq!(repo.unmerged(), Vec::<String>::new());
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("nothing to commit"))
    );
    assert_eq!(running(&repo).operation.noun(), "cherry-pick");
    ongoing::execute(&repo.path, Action::Skip).unwrap();
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
    assert_eq!(repo.head(), before);
}

#[test]
fn a_revert_commits_the_inverse_and_names_what_it_undid() {
    let repo = Repo::new();
    let commits = repo.clean_three();
    repo.take_side();
    let from = repo.head();
    let report = revert(&repo.path, &revert_of(&commits[0..2])).unwrap();
    let to = repo.head();
    assert_eq!(
        report.outcome,
        PickOutcome::Applied {
            from: from.clone(),
            to: to.clone(),
            applied: 2
        }
    );
    assert_eq!(repo.subject(&to), "Revert \"side adds d\"");
    let earlier = repo.parents(&to)[0].clone();
    assert_eq!(repo.subject(&earlier), "Revert \"side adds c\"");
    assert_eq!(repo.parents(&earlier), [from]);
    assert!(
        repo.message(&earlier)
            .contains(&format!("This reverts commit {}.", commits[0].0))
    );
    assert!(
        repo.message(&to)
            .contains(&format!("This reverts commit {}.", commits[1].0))
    );
    assert_eq!(repo.read("a.txt"), "base\n");
    assert!(!repo.exists("c.txt"));
    assert!(!repo.exists("d.txt"));
    assert!(repo.exists("e.txt"));
    assert_eq!(repo.status(), "");
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
}

#[test]
fn a_revert_of_what_is_already_out_is_refused_as_nothing_to_commit() {
    let repo = Repo::new();
    let commits = repo.clean_three();
    repo.take_side();
    revert(&repo.path, &revert_of(&commits[0..1])).unwrap();
    let before = repo.head();
    let preview = preview_revert(&repo.path, &revert_of(&commits[0..1])).unwrap();
    assert!(preview.steps[0].already_there);
    assert!(preview.steps[0].conflicts.is_empty());
    match revert(&repo.path, &revert_of(&commits[0..1])) {
        Err(PickError::Refused { command, stderr }) => {
            assert!(command.starts_with("git revert"), "{command}");
            assert!(stderr.contains("nothing to commit"), "{stderr}");
        }
        other => panic!("expected Git's refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), before);
    assert_eq!(repo.status(), "");
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
}

#[test]
fn a_revert_sequence_stops_on_a_conflict_and_continues_from_the_strip() {
    let repo = Repo::new();
    repo.write("c.txt", "c\n");
    let adds_c = repo.commit("adds c", &["c.txt"]);
    repo.write("a.txt", "second\n");
    let rewrites = repo.commit("rewrites a", &["a.txt"]);
    repo.write("a.txt", "third\n");
    let latest = repo.commit("rewrites a again", &["a.txt"]);
    // Undoing the first rewrite while a later one sits on top conflicts; the
    // commit before it is still queued.
    let report = revert(&repo.path, &revert_of(&[rewrites.clone(), adds_c.clone()])).unwrap();
    assert_eq!(
        report.outcome,
        PickOutcome::Stopped {
            at: rewrites.clone(),
            done: 0,
            remaining: 1,
            conflicts: vec![pitui_core::GitPath::from("a.txt")]
        }
    );
    assert_eq!(repo.head(), latest);
    let ongoing = running(&repo);
    match ongoing.operation {
        Operation::Revert { commit, remaining } => {
            assert_eq!(commit.oid, rewrites);
            assert_eq!(remaining, 1);
        }
        other => panic!("expected a revert, got {}", other.noun()),
    }
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("CONFLICT") && line.contains("a.txt"))
    );
    repo.write("a.txt", "base\n");
    repo.stage(&["a.txt"]);
    ongoing::execute(&repo.path, Action::Continue).unwrap();
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
    assert_eq!(repo.status(), "");
    let to = repo.head();
    assert_eq!(repo.subject(&to), "Revert \"adds c\"");
    assert!(!repo.exists("c.txt"));
    assert_eq!(repo.read("a.txt"), "base\n");
    assert_eq!(
        repo.git(&["rev-list", "--count", &format!("{}..{}", latest.0, to.0)]),
        "2"
    );
    // The preview saw the conflict first.
    let repo = Repo::new();
    repo.write("c.txt", "c\n");
    let adds_c = repo.commit("adds c", &["c.txt"]);
    repo.write("a.txt", "second\n");
    let rewrites = repo.commit("rewrites a", &["a.txt"]);
    repo.write("a.txt", "third\n");
    repo.commit("rewrites a again", &["a.txt"]);
    let preview = preview_revert(&repo.path, &revert_of(&[rewrites, adds_c])).unwrap();
    assert_eq!(
        preview.steps[0].conflicts,
        [pitui_core::GitPath::from("a.txt")]
    );
    assert!(preview.steps[1].conflicts.is_empty());
}
