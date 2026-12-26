//! Integration tests for the merges, rebases and conflict resolution of the
//! desktop client, all against throwaway repositories on disk: what a merge and
//! a rebase would do before anything runs, what each mode did afterwards — read
//! from the repository, never from an exit status — what Git refused and left
//! untouched, what became of an autostash, taking one side of every conflicted
//! path whole, reading and saving one file's resolution, the external merge
//! tool, and the rule every operation keeps: a name the person typed is resolved
//! to a commit id before Git sees it, and a path never reaches Git as an
//! argument.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::{
    blob::MAX_BLOB_BYTES,
    merge_ops::{
        ConflictFile, FileRead, MergeError, MergeMode, MergeOutcome, MergeRequest, MergetoolConfig,
        Preview, RebaseOutcome, RebaseRequest, Side, has_conflict_markers, merge, mergetool_config,
        preview_merge, preview_rebase, read_conflict_file, read_version, rebase, run_mergetool,
        save_resolution, side_effects, take_side,
    },
    ongoing::{self, ConflictKind, Operation, Progress, Version},
    sync_ops::Autostash,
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

/// Marks the child process a test with an isolated configuration runs in, so it
/// does not start another one.
const ISOLATED_CONFIG: &str = "PITUI_TEST_ISOLATED_CONFIG";

/// A throwaway repository in `<temp>/repo` with two files committed on `main`
/// and no remote: merges and rebases never leave the repository. The Git of the
/// fixture runs with an empty configuration of its own; the boundary under test
/// runs with this process's, so the repository configures what a host could
/// otherwise decide — line endings, signing, identity, merge tools.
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

    /// The commit a branch points at.
    fn tip(&self, branch: &str) -> CommitHash {
        CommitHash(self.git(&["rev-parse", &format!("refs/heads/{branch}")]))
    }

    fn branch(&self) -> String {
        self.git(&["branch", "--show-current"])
    }

    fn checkout(&self, branch: &str) {
        self.git(&["checkout", "--quiet", branch]);
    }

    /// The porcelain status without untracked files, leading spaces kept: they
    /// are the state.
    fn status(&self) -> String {
        self.git(&["status", "--porcelain", "--untracked-files=no"])
    }

    /// The porcelain status line of one path, leading spaces kept; empty when
    /// the path has no change to report.
    fn status_line(&self, name: &str) -> String {
        self.status()
            .lines()
            .find(|line| line.ends_with(&format!(" {name}")))
            .unwrap_or_default()
            .to_string()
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

    /// The first parent of a commit: where it was replayed onto.
    fn onto(&self, oid: &CommitHash) -> CommitHash {
        self.parents(oid)[0].clone()
    }

    /// Abbreviated the way Git abbreviates `oid` in this repository.
    fn short(&self, oid: &CommitHash) -> String {
        self.git(&["rev-parse", "--short", &oid.0])
    }

    fn checkout_side(&self) {
        self.git(&["branch", "--quiet", "side", "main"]);
        self.checkout("side");
    }

    /// `side` branches off `main` and adds one commit, so `main` can
    /// fast-forward to it; leaves `main` checked out. The commit `side` points
    /// at.
    fn ahead(&self) -> CommitHash {
        self.checkout_side();
        self.write("c.txt", "c\n");
        let side = self.commit("side adds c", &["c.txt"]);
        self.checkout("main");
        side
    }

    /// `side` and `main` each add a commit off the same base and disagree on
    /// `a.txt`, so merging `side` into `main` stops on a conflict; leaves `main`
    /// checked out. The commit `side` points at.
    fn diverge(&self) -> CommitHash {
        self.checkout_side();
        self.write("a.txt", "theirs\n");
        self.write("d.txt", "d\n");
        let side = self.commit("side rewrites a", &["a.txt", "d.txt"]);
        self.checkout("main");
        self.write("a.txt", "ours\n");
        self.write("c.txt", "c\n");
        self.commit("main rewrites a", &["a.txt", "c.txt"]);
        side
    }

    /// An orphan branch `fresh` with one root commit holding its own `a.txt`,
    /// sharing no history with `main`; leaves `fresh` checked out.
    fn orphan(&self) -> CommitHash {
        self.git(&["checkout", "--quiet", "--orphan", "fresh"]);
        self.git(&["rm", "--quiet", "-r", "--cached", "."]);
        self.git(&["clean", "--quiet", "-f"]);
        self.write("a.txt", "fresh\n");
        self.commit("root of fresh", &["a.txt"])
    }

    /// Stops a merge of `side` into `main` on the conflict of `a.txt`, as the
    /// client finds it. The commit `side` points at.
    fn stop_on_conflict(&self) -> CommitHash {
        let side = self.diverge();
        self.attempt(&["merge", "--no-edit", "--no-autostash", "--", &side.0]);
        assert_eq!(self.unmerged(), ["a.txt"]);
        side
    }
}

fn path(name: &str) -> GitPath {
    GitPath::from(name)
}

fn names(paths: &[GitPath]) -> Vec<String> {
    paths.iter().map(|path| path.as_str().to_string()).collect()
}

fn request(source: &str) -> MergeRequest {
    MergeRequest {
        source: source.to_string(),
        ..MergeRequest::default()
    }
}

fn rebase_onto(onto: &str) -> RebaseRequest {
    RebaseRequest {
        onto: onto.to_string(),
        ..RebaseRequest::default()
    }
}

/// The paths of the conflicts `ongoing` reports.
fn conflict_paths(ongoing: &[ongoing::Conflict]) -> Vec<String> {
    names(
        &ongoing
            .iter()
            .map(|conflict| conflict.path.clone())
            .collect::<Vec<_>>(),
    )
}

/// The conflict `ongoing` reports for a path, which is the list every read here
/// goes through.
fn conflict<'a>(ongoing: &'a [ongoing::Conflict], name: &str) -> &'a ongoing::Conflict {
    ongoing
        .iter()
        .find(|conflict| conflict.path.as_str() == name)
        .unwrap_or_else(|| panic!("no conflict named {name}"))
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

/// Runs the test called `name` again in a child process of this test binary,
/// with a Git configuration of its own: the boundary under test spawns Git with
/// this process's environment, so a `merge.tool` of the host would decide what
/// "no tool is configured" means here.
fn with_isolated_config(name: &'static str, body: impl FnOnce()) {
    if env::var_os(ISOLATED_CONFIG).is_some() {
        body();
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let global = config.path().join("gitconfig");
    fs::write(&global, "").unwrap();
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args(["--exact", name])
        .env(ISOLATED_CONFIG, "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &global);
    for name in INHERITED_REPO_ENV {
        child.env_remove(name);
    }
    for name in INHERITED_IDENTITY_ENV {
        child.env_remove(name);
    }
    let status = child.status().expect("this test binary to run again");
    assert!(status.success(), "the isolated run of {name} failed");
}

#[test]
fn a_preview_reads_the_relation_of_head_to_the_source() {
    let repo = Repo::new();
    let side = repo.ahead();
    let preview = preview_merge(&repo.path, &request("side")).unwrap();
    assert_eq!(preview.source, "side");
    assert_eq!(preview.preview, Preview::FastForward { to: side.clone() });
    assert_eq!(
        (preview.ahead, preview.behind, preview.unknown),
        (0, 1, None)
    );
    // The same answer for the id, for a tag and for a revision expression.
    repo.git(&["tag", "v1", &side.0]);
    for source in [side.0.as_str(), "v1", "side~0", "refs/heads/side"] {
        let preview = preview_merge(&repo.path, &request(source)).unwrap();
        assert_eq!(
            preview.preview,
            Preview::FastForward { to: side.clone() },
            "{source}"
        );
    }
    // From the other side the source is already contained: nothing to merge.
    repo.checkout("side");
    let preview = preview_merge(&repo.path, &request("main")).unwrap();
    assert_eq!(preview.preview, Preview::UpToDate);
    assert_eq!((preview.ahead, preview.behind), (1, 0));
}

#[test]
fn a_preview_names_the_conflicts_merge_tree_predicts() {
    let repo = Repo::new();
    repo.diverge();
    let preview = preview_merge(&repo.path, &request("side")).unwrap();
    assert_eq!(
        (preview.ahead, preview.behind, preview.unknown),
        (1, 1, None)
    );
    assert_eq!(
        preview.preview,
        Preview::Merge {
            conflicts: vec![path("a.txt")]
        }
    );
    // The modes that make a merge commit, or none, predict the same content.
    for mode in [
        MergeMode::NoFastForward,
        MergeMode::Squash,
        MergeMode::NoCommit,
        MergeMode::FastForwardOnly,
    ] {
        let preview = preview_merge(
            &repo.path,
            &MergeRequest {
                mode,
                ..request("side")
            },
        )
        .unwrap();
        assert!(
            matches!(&preview.preview, Preview::Merge { conflicts } if conflicts == &[path("a.txt")]),
            "{mode:?}"
        );
    }
    // Where nothing conflicts, the prediction is a merge with no path.
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    repo.commit("main adds c", &["c.txt"]);
    let preview = preview_merge(&repo.path, &request("side")).unwrap();
    assert_eq!(
        (preview.preview, preview.unknown),
        (
            Preview::Merge {
                conflicts: Vec::new()
            },
            None
        )
    );
    assert_eq!(repo.status(), "");
}

#[test]
fn a_preview_of_unrelated_histories_needs_the_flag() {
    let repo = Repo::new();
    repo.orphan();
    let preview = preview_merge(&repo.path, &request("main")).unwrap();
    assert_eq!(preview.preview, Preview::Unrelated);
    assert_eq!(
        (preview.ahead, preview.behind, preview.unknown),
        (1, 1, None)
    );
    let preview = preview_merge(
        &repo.path,
        &MergeRequest {
            allow_unrelated: true,
            ..request("main")
        },
    )
    .unwrap();
    assert_eq!(
        preview.preview,
        Preview::Merge {
            conflicts: vec![path("a.txt")]
        }
    );
    assert_eq!(preview.unknown, None);
}

#[test]
fn a_name_that_is_no_commit_is_refused_before_anything_runs() {
    let repo = Repo::new();
    let head = repo.head();
    for source in ["no-such-branch", "", "   ", "--squash", "-x"] {
        assert!(
            preview_merge(&repo.path, &request(source)).is_err(),
            "{source}"
        );
        assert!(merge(&repo.path, &request(source)).is_err(), "{source}");
    }
    let found = preview_merge(&repo.path, &request("no-such-branch")).unwrap_err();
    assert!(
        matches!(&found, MergeError::Unknown(reason) if reason.starts_with("Git knows no commit called \"no-such-branch\": fatal: Needed a single revision")),
        "{found}"
    );
    assert_eq!(
        found.to_string(),
        "Git knows no commit called \"no-such-branch\": fatal: Needed a single revision"
    );
    assert_eq!(
        preview_merge(&repo.path, &request("")).unwrap_err(),
        MergeError::Options(
            "The merge source is named by a branch, a tag or a commit id, and this name is \
             empty; no Git command was run"
                .to_string()
        )
    );
    assert_eq!(
        preview_merge(&repo.path, &request("--squash")).unwrap_err(),
        MergeError::Options(
            "\"--squash\" starts with `-`, so it is not a merge source this client hands to Git; \
             no Git command was run"
                .to_string()
        )
    );
    assert_eq!(repo.head(), head);
    assert_eq!(repo.status(), "");
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
}

#[test]
fn a_merge_fast_forwards_where_the_branches_did_not_diverge() {
    let repo = Repo::new();
    let before = repo.head();
    let side = repo.ahead();
    let report = merge(&repo.path, &request("side")).unwrap();
    assert_eq!(
        report.outcome,
        MergeOutcome::FastForwarded {
            from: before.clone(),
            to: side.clone()
        }
    );
    assert_eq!(
        (report.autostash, repo.head()),
        (Autostash::NotNeeded, side.clone())
    );
    assert_eq!(repo.status(), "");
    assert!(
        report.said.iter().any(|line| line.contains("Fast-forward")),
        "{}",
        report.said.join(" | ")
    );
    // Doing it again is up to date.
    let report = merge(&repo.path, &request("side")).unwrap();
    assert_eq!(report.outcome, MergeOutcome::UpToDate);
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("Already up to date")),
        "{}",
        report.said.join(" | ")
    );
    assert_eq!(repo.head(), side);
}

#[test]
fn a_merge_makes_a_merge_commit_when_the_branches_diverged() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    let side = repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    let before = repo.commit("main adds c", &["c.txt"]);
    let report = merge(&repo.path, &request("side")).unwrap();
    assert_eq!(report.outcome, MergeOutcome::Merged { oid: repo.head() });
    assert_eq!(repo.parents(&repo.head()), [before.clone(), side.clone()]);
    assert_eq!(repo.files(&["c.txt", "d.txt"]), ["c\n", "d\n"]);
    assert_eq!(repo.status(), "");
    assert_eq!(report.autostash, Autostash::NotNeeded);
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("Merge made by the")),
        "{}",
        report.said.join(" | ")
    );
    // The message of the merge commit is Git's own, naming the commit merged
    // in by its id, since that is all Git was given.
    let subject = repo.git(&["log", "-1", "--format=%s"]);
    assert!(subject.starts_with("Merge commit '"), "{subject}");
    assert!(subject.contains(&side.0), "{subject}");
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
    // The source branch itself is untouched, and main is the merge.
    assert_eq!(repo.tip("side"), side);
    assert_eq!(repo.tip("main"), repo.head());
    assert_ne!(repo.head(), before);
}

#[test]
fn a_merge_takes_the_message_it_was_given() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    let side = repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    let before = repo.commit("main adds c", &["c.txt"]);
    let report = merge(
        &repo.path,
        &MergeRequest {
            message: Some("  Bring side in --whole  ".to_string()),
            ..request("side")
        },
    )
    .unwrap();
    assert_eq!(report.outcome, MergeOutcome::Merged { oid: repo.head() });
    assert_eq!(
        repo.git(&["log", "-1", "--format=%B"]),
        "Bring side in --whole"
    );
    assert_eq!(repo.parents(&repo.head()), [before, side]);
}

#[test]
fn no_fast_forward_makes_a_merge_commit_where_a_fast_forward_would_do() {
    let repo = Repo::new();
    let before = repo.head();
    let side = repo.ahead();
    let report = merge(
        &repo.path,
        &MergeRequest {
            mode: MergeMode::NoFastForward,
            ..request("side")
        },
    )
    .unwrap();
    assert_eq!(report.outcome, MergeOutcome::Merged { oid: repo.head() });
    assert_eq!(repo.parents(&repo.head()), [before, side]);
}

#[test]
fn fast_forward_only_is_refused_where_the_branches_diverged() {
    let repo = Repo::new();
    repo.diverge();
    let before = repo.head();
    let found = merge(
        &repo.path,
        &MergeRequest {
            mode: MergeMode::FastForwardOnly,
            ..request("side")
        },
    )
    .unwrap_err();
    let MergeError::Refused { command, stderr } = &found else {
        panic!("expected a refusal, got {found}");
    };
    assert_eq!(
        *command,
        "git merge --no-edit [--ff|--no-ff|--ff-only] [--squash|--no-commit] [-m <message>] \
         [--allow-unrelated-histories] [--autostash|--no-autostash] -- <commit>"
    );
    assert!(
        stderr.contains("Not possible to fast-forward, aborting."),
        "{stderr}"
    );
    assert_eq!(repo.head(), before);
    assert_eq!(repo.status(), "");
    assert!(repo.unmerged().is_empty());
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
    // Where it can fast-forward, it does.
    let repo = Repo::new();
    let side = repo.ahead();
    let report = merge(
        &repo.path,
        &MergeRequest {
            mode: MergeMode::FastForwardOnly,
            ..request("side")
        },
    )
    .unwrap();
    assert!(
        matches!(&report.outcome, MergeOutcome::FastForwarded { to, .. } if *to == side),
        "{:?}",
        report.outcome
    );
}

#[test]
fn a_merge_stops_on_conflicts_and_names_them() {
    let repo = Repo::new();
    repo.diverge();
    let before = repo.head();
    let report = merge(&repo.path, &request("side")).unwrap();
    assert_eq!(
        report.outcome,
        MergeOutcome::Stopped {
            conflicts: vec![path("a.txt")]
        }
    );
    assert_eq!(repo.head(), before);
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert_eq!(report.autostash, Autostash::NotNeeded);
    let ongoing = running(&repo);
    assert!(matches!(ongoing.operation, Operation::Merge { .. }));
    assert_eq!(conflict_paths(&ongoing.conflicts), ["a.txt"]);
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("CONFLICT (content): Merge conflict in a.txt")),
        "{}",
        report.said.join(" | ")
    );
    assert!(has_conflict_markers(
        &fs::read(repo.path.join("a.txt")).unwrap()
    ));
    // Git's own abort puts everything back.
    repo.git(&["merge", "--abort"]);
    assert_eq!(repo.head(), before);
    assert_eq!(repo.status(), "");
}

#[test]
fn no_commit_leaves_the_merge_in_the_index_waiting() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    let side = repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    let before = repo.commit("main adds c", &["c.txt"]);
    let report = merge(
        &repo.path,
        &MergeRequest {
            mode: MergeMode::NoCommit,
            ..request("side")
        },
    )
    .unwrap();
    assert_eq!(report.outcome, MergeOutcome::NotCommitted);
    assert_eq!(repo.head(), before);
    assert_eq!(repo.read("d.txt"), "d\n");
    assert_eq!(repo.status(), "A  d.txt");
    assert_eq!(repo.git(&["rev-parse", "MERGE_HEAD"]), side.0);
    assert!(matches!(running(&repo).operation, Operation::Merge { .. }));
    // Where a fast-forward would do, HEAD moves and nothing waits.
    let repo = Repo::new();
    let before = repo.head();
    let side = repo.ahead();
    let report = merge(
        &repo.path,
        &MergeRequest {
            mode: MergeMode::NoCommit,
            ..request("side")
        },
    )
    .unwrap();
    assert_eq!(
        report.outcome,
        MergeOutcome::FastForwarded {
            from: before,
            to: side
        }
    );
    assert!(!repo.exists(".git/MERGE_HEAD"));
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
}

#[test]
fn a_squash_stages_the_changes_and_moves_nothing() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    let side = repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    let before = repo.commit("main adds c", &["c.txt"]);
    let report = merge(
        &repo.path,
        &MergeRequest {
            mode: MergeMode::Squash,
            ..request("side")
        },
    )
    .unwrap();
    assert_eq!(
        report.outcome,
        MergeOutcome::Squashed {
            conflicts: Vec::new()
        }
    );
    assert_eq!(repo.head(), before);
    assert_eq!(repo.status(), "A  d.txt");
    assert!(!repo.exists(".git/MERGE_HEAD"));
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("Squash commit -- not updating HEAD")),
        "{}",
        report.said.join(" | ")
    );
    // The person commits the staged changes as one commit on top.
    repo.git(&["commit", "--quiet", "-m", "one commit for side"]);
    assert_eq!(repo.parents(&repo.head()), [before]);
    assert_eq!(repo.read("d.txt"), "d\n");
    assert_eq!(repo.tip("side"), side);
}

#[test]
fn a_squash_that_stops_on_a_conflict_leaves_no_operation() {
    let repo = Repo::new();
    repo.diverge();
    let before = repo.head();
    let report = merge(
        &repo.path,
        &MergeRequest {
            mode: MergeMode::Squash,
            ..request("side")
        },
    )
    .unwrap();
    assert_eq!(
        report.outcome,
        MergeOutcome::Squashed {
            conflicts: vec![path("a.txt")]
        }
    );
    assert_eq!(repo.head(), before);
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert!(!repo.exists(".git/MERGE_HEAD"));
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
}

#[test]
fn unrelated_histories_merge_only_when_asked_to() {
    let repo = Repo::new();
    repo.orphan();
    let before = repo.head();
    let found = merge(&repo.path, &request("main")).unwrap_err();
    assert!(
        matches!(&found, MergeError::Refused { stderr, .. } if stderr.contains("refusing to merge unrelated histories")),
        "{found}"
    );
    assert_eq!(repo.head(), before);
    assert!(repo.unmerged().is_empty());
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
    let report = merge(
        &repo.path,
        &MergeRequest {
            allow_unrelated: true,
            ..request("main")
        },
    )
    .unwrap();
    assert_eq!(
        report.outcome,
        MergeOutcome::Stopped {
            conflicts: vec![path("a.txt")]
        }
    );
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert_eq!(
        conflict(&running(&repo).conflicts, "a.txt").kind,
        ConflictKind::AddedByBoth
    );
}

#[test]
fn a_merge_that_local_changes_block_is_refused_and_changes_nothing() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("b.txt", "side\n");
    let side = repo.commit("side rewrites b", &["b.txt"]);
    repo.checkout("main");
    let before = repo.head();
    repo.write("b.txt", "local\n");
    let found = merge(&repo.path, &request("side")).unwrap_err();
    let MergeError::Refused { command, stderr } = &found else {
        panic!("expected a refusal, got {found}");
    };
    assert!(stderr.contains("would be overwritten by merge"), "{stderr}");
    assert!(command.starts_with("git merge --no-edit"), "{command}");
    assert_eq!(repo.head(), before);
    assert_eq!(repo.read("b.txt"), "local\n");
    assert_eq!(repo.status(), " M b.txt");
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
    assert_eq!(repo.tip("side"), side);
}

#[test]
fn an_autostash_is_applied_after_a_merge_that_finished() {
    let repo = Repo::new();
    let side = repo.ahead();
    repo.write("b.txt", "local\n");
    let report = merge(
        &repo.path,
        &MergeRequest {
            autostash: true,
            ..request("side")
        },
    )
    .unwrap();
    assert!(
        matches!(report.outcome, MergeOutcome::FastForwarded { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(report.autostash, Autostash::Applied);
    assert_eq!(repo.read("b.txt"), "local\n");
    assert_eq!(repo.head(), side);
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("Applied autostash.")),
        "{}",
        report.said.join(" | ")
    );
    // Not asked for, the same change is simply left alone: it did not block.
    let repo = Repo::new();
    let side = repo.ahead();
    repo.write("b.txt", "local\n");
    let report = merge(&repo.path, &request("side")).unwrap();
    assert_eq!(report.autostash, Autostash::NotNeeded);
    assert_eq!(repo.read("b.txt"), "local\n");
    assert_eq!(repo.head(), side);
}

#[test]
fn an_autostash_is_kept_while_a_merge_waits_for_the_person() {
    let repo = Repo::new();
    repo.diverge();
    repo.write("u.txt", "local\n");
    repo.stage(&["u.txt"]);
    let report = merge(
        &repo.path,
        &MergeRequest {
            autostash: true,
            ..request("side")
        },
    )
    .unwrap();
    assert!(
        matches!(report.outcome, MergeOutcome::Stopped { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(report.autostash, Autostash::Kept);
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("Created autostash:")),
        "{}",
        report.said.join(" | ")
    );
    // Git keeps it itself: no entry in the stash list, no file back yet.
    assert!(repo.git(&["stash", "list"]).is_empty());
    assert!(!repo.exists("u.txt"));
    // Aborting the merge puts it back.
    repo.git(&["merge", "--abort"]);
    assert_eq!(repo.read("u.txt"), "local\n");
    assert!(repo.git(&["stash", "list"]).is_empty());
}

#[test]
fn an_unborn_branch_has_nothing_to_merge_into() {
    let repo = Repo::new();
    let main = repo.tip("main");
    repo.git(&["checkout", "--quiet", "--orphan", "empty"]);
    let error = MergeError::Options(
        "The current branch has no commit yet, so there is nothing to merge into; no Git command \
         was run"
            .to_string(),
    );
    assert_eq!(
        preview_merge(&repo.path, &request("main")).unwrap_err(),
        error.clone()
    );
    assert_eq!(merge(&repo.path, &request("main")).unwrap_err(), error);
    assert_eq!(
        preview_rebase(&repo.path, &rebase_onto("main")).unwrap_err(),
        MergeError::Options(
            "HEAD names no commit yet, so there is nothing to rebase; no Git command was run"
                .to_string()
        )
    );
    // The orphan branch is still unborn: nothing was committed onto it.
    assert!(
        !repo
            .attempt(&["rev-parse", "--verify", "--quiet", "HEAD"])
            .status
            .success()
    );
    assert_eq!(repo.tip("main"), main);
}

#[test]
fn a_rebase_preview_lists_what_would_be_replayed_and_what_would_conflict() {
    let repo = Repo::new();
    // Two commits on side: the first conflicts with main's a.txt, the second
    // only adds a file.
    repo.checkout_side();
    repo.write("a.txt", "theirs\n");
    let conflicting = repo.commit("side rewrites a", &["a.txt"]);
    repo.write("d.txt", "d\n");
    let clean = repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("a.txt", "ours\n");
    let main = repo.commit("main rewrites a", &["a.txt"]);
    repo.checkout("side");
    let preview = preview_rebase(&repo.path, &rebase_onto("main")).unwrap();
    assert_eq!(
        (preview.onto.as_str(), preview.branch.as_str()),
        ("main", "side")
    );
    assert_eq!(preview.onto_short, repo.short(&main));
    assert!(!preview.up_to_date);
    assert_eq!(repo.branch(), "side");
    let subjects: Vec<&str> = preview
        .commits
        .iter()
        .map(|replay| replay.subject.as_str())
        .collect();
    assert_eq!(subjects, ["side rewrites a", "side adds d"]);
    let oids: Vec<&CommitHash> = preview.commits.iter().map(|replay| &replay.oid).collect();
    assert_eq!(oids, [&conflicting, &clean]);
    assert_eq!(names(&preview.commits[0].conflicts), ["a.txt"]);
    assert!(preview.commits[1].conflicts.is_empty());
    assert!(
        preview
            .commits
            .iter()
            .all(|replay| replay.unknown.is_none())
    );
    assert_eq!(preview.commits[1].short, repo.short(&clean));
    assert_eq!(repo.status(), "");
}

#[test]
fn a_rebase_preview_predicts_each_commit_on_its_own() {
    let repo = Repo::new();
    // main rewrites a.txt; side's first commit rewrites it too, and its second
    // builds on that: tried alone against main, the second conflicts as well,
    // which the rebase itself never reaches before the first is resolved.
    repo.checkout_side();
    repo.write("a.txt", "theirs\n");
    repo.commit("side rewrites a", &["a.txt"]);
    repo.write("a.txt", "theirs again\n");
    repo.commit("side rewrites a again", &["a.txt"]);
    repo.checkout("main");
    repo.write("a.txt", "ours\n");
    repo.commit("main rewrites a", &["a.txt"]);
    repo.checkout("side");
    let preview = preview_rebase(&repo.path, &rebase_onto("main")).unwrap();
    let predicted: Vec<usize> = preview
        .commits
        .iter()
        .map(|replay| replay.conflicts.len())
        .collect();
    assert_eq!(predicted, [1, 1]);
}

#[test]
fn a_rebase_preview_says_when_nothing_would_be_replayed() {
    let repo = Repo::new();
    let side = repo.ahead();
    // Side is ahead of main, so main is already its base: Git would replay
    // nothing, though the range still names the commit.
    repo.checkout("side");
    let preview = preview_rebase(&repo.path, &rebase_onto("main")).unwrap();
    assert!(preview.up_to_date);
    assert_eq!(preview.commits.len(), 1);
    assert_eq!(preview.commits[0].oid, side);
    assert!(preview.commits[0].conflicts.is_empty());
    assert_eq!(preview.branch, "side");
    // The other way round, main lacks the commit side has and would move: not
    // up to date, and nothing to replay.
    repo.checkout("main");
    let preview = preview_rebase(&repo.path, &rebase_onto("side")).unwrap();
    assert!(!preview.up_to_date);
    assert!(preview.commits.is_empty());
    assert_eq!(preview.branch, "main");
    // Which is what the rebase does: the branch moves, no commit is replayed.
    let before = repo.head();
    let report = rebase(&repo.path, &rebase_onto("side")).unwrap();
    assert_eq!(
        report.outcome,
        RebaseOutcome::Finished {
            from: before,
            to: side,
            rebased: 0
        }
    );
}

#[test]
fn a_rebase_preview_of_a_root_commit_says_why_it_could_not_be_tried() {
    let repo = Repo::new();
    let root = repo.orphan();
    let preview = preview_rebase(&repo.path, &rebase_onto("main")).unwrap();
    assert_eq!(preview.branch, "fresh");
    assert!(!preview.up_to_date);
    assert_eq!(preview.commits.len(), 1);
    let replay = &preview.commits[0];
    assert_eq!(replay.oid, root);
    assert!(replay.conflicts.is_empty());
    let unknown = replay.unknown.as_deref().unwrap_or_default();
    assert!(
        unknown.starts_with(&format!("{} has no parent", repo.short(&root))),
        "{unknown}"
    );
}

#[test]
fn a_rebase_preview_names_the_branch_and_allows_a_detached_head_for_it() {
    let repo = Repo::new();
    repo.ahead();
    repo.write("c.txt", "main too\n");
    repo.commit("main adds c", &["c.txt"]);
    // Another branch, from main: nothing is checked out.
    let preview = preview_rebase(
        &repo.path,
        &RebaseRequest {
            branch: Some("side".to_string()),
            ..rebase_onto("main")
        },
    )
    .unwrap();
    assert_eq!(preview.branch, "side");
    assert!(!preview.up_to_date);
    assert_eq!(preview.commits.len(), 1);
    assert_eq!(preview.commits[0].subject, "side adds c");
    assert_eq!(names(&preview.commits[0].conflicts), ["c.txt"]);
    assert_eq!(repo.branch(), "main");
    // The current branch by name is the same preview.
    repo.checkout("side");
    let current = preview_rebase(
        &repo.path,
        &RebaseRequest {
            branch: Some("side".to_string()),
            ..rebase_onto("main")
        },
    )
    .unwrap();
    assert_eq!(current, preview);
    // Detached, the current branch is reported as HEAD.
    let side = repo.head();
    repo.git(&["checkout", "--quiet", "--detach", "side"]);
    let preview = preview_rebase(&repo.path, &rebase_onto("main")).unwrap();
    assert_eq!(preview.branch, "HEAD");
    assert_eq!((repo.head(), repo.branch()), (side, String::new()));
}

#[test]
fn a_rebase_preview_refuses_what_must_not_reach_git() {
    let repo = Repo::new();
    let head = repo.head();
    let named = |branch: &str| RebaseRequest {
        branch: Some(branch.to_string()),
        ..rebase_onto("main")
    };
    assert_eq!(
        preview_rebase(&repo.path, &named("no-such-branch")).unwrap_err(),
        MergeError::Unknown(
            "Git has no branch called \"no-such-branch\" in this repository; nothing was run"
                .to_string()
        )
    );
    assert_eq!(
        preview_rebase(&repo.path, &named("--force")).unwrap_err(),
        MergeError::Options(
            "\"--force\" starts with `-`, so it is not a branch name this client hands to Git; no \
             Git command was run"
                .to_string()
        )
    );
    assert_eq!(
        preview_rebase(&repo.path, &named("  ")).unwrap_err(),
        MergeError::Options(
            "The branch to rebase is named by its short name, and this name is empty; no Git \
             command was run"
                .to_string()
        )
    );
    for branch in ["HEAD", "main~1"] {
        assert!(
            matches!(
                preview_rebase(&repo.path, &named(branch)),
                Err(MergeError::Options(reason)) if reason.starts_with(&format!("{branch:?}: "))
            ),
            "{branch}"
        );
        assert!(rebase(&repo.path, &named(branch)).is_err(), "{branch}");
    }
    // A full ref name is a revision to Git, and would detach HEAD to it.
    assert!(matches!(
        preview_rebase(&repo.path, &named("refs/heads/side")),
        Err(MergeError::Options(reason)) if reason.starts_with("\"refs/heads/side\" is a full ref name")
    ));
    assert!(rebase(&repo.path, &named("refs/heads/side")).is_err());
    assert!(matches!(
        preview_rebase(&repo.path, &rebase_onto("no-such-thing")),
        Err(MergeError::Unknown(reason)) if reason.contains("Needed a single revision")
    ));
    assert_eq!(
        preview_rebase(&repo.path, &rebase_onto("")).unwrap_err(),
        MergeError::Options(
            "The rebase base is named by a branch, a tag or a commit id, and this name is empty; \
             no Git command was run"
                .to_string()
        )
    );
    assert_eq!((repo.head(), repo.branch()), (head, "main".to_string()));
    assert_eq!(repo.status(), "");
}

#[test]
fn a_rebase_replays_the_commits_onto_the_base() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    repo.commit("side adds d", &["d.txt"]);
    repo.write("e.txt", "e\n");
    let second = repo.commit("side adds e", &["e.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    let main = repo.commit("main adds c", &["c.txt"]);
    repo.checkout("side");
    let report = rebase(&repo.path, &rebase_onto("main")).unwrap();
    let to = repo.head();
    assert_eq!(
        report.outcome,
        RebaseOutcome::Finished {
            from: second.clone(),
            to: to.clone(),
            rebased: 2
        }
    );
    assert_eq!(
        (report.autostash, repo.branch()),
        (Autostash::NotNeeded, "side".to_string())
    );
    assert_eq!(repo.tip("side"), to);
    // The oldest commit replayed now sits on main; main itself did not move.
    assert_eq!(repo.onto(&repo.onto(&to)), main);
    assert_eq!(repo.tip("main"), main);
    assert_eq!(
        repo.git(&["log", "--format=%s", &format!("{main}..{to}")]),
        "side adds e\nside adds d"
    );
    assert_eq!(
        repo.files(&["c.txt", "d.txt", "e.txt"]),
        ["c\n", "d\n", "e\n"]
    );
    assert_eq!(repo.status(), "");
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("Successfully rebased and updated refs/heads/side.")),
        "{}",
        report.said.join(" | ")
    );
}

#[test]
fn a_rebase_of_the_current_branch_by_name_passes_no_branch_to_git() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    let before = repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    let main = repo.commit("main adds c", &["c.txt"]);
    repo.checkout("side");
    let report = rebase(
        &repo.path,
        &RebaseRequest {
            branch: Some("side".to_string()),
            ..rebase_onto("main")
        },
    )
    .unwrap();
    assert!(
        matches!(&report.outcome, RebaseOutcome::Finished { from, rebased: 1, .. } if *from == before),
        "{:?}",
        report.outcome
    );
    assert_eq!(repo.branch(), "side");
    assert_eq!(repo.onto(&repo.head()), main);
}

#[test]
fn a_rebase_of_another_branch_checks_it_out_first() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    let before = repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    let main = repo.commit("main adds c", &["c.txt"]);
    let report = rebase(
        &repo.path,
        &RebaseRequest {
            branch: Some("side".to_string()),
            ..rebase_onto("main")
        },
    )
    .unwrap();
    assert_eq!(
        report.outcome,
        RebaseOutcome::Finished {
            from: before,
            to: repo.head(),
            rebased: 1
        }
    );
    // The branch is the current one afterwards, attached: a full ref name
    // passed to Git would have detached HEAD instead.
    assert_eq!(repo.branch(), "side");
    assert_eq!(
        repo.git(&["symbolic-ref", "--quiet", "HEAD"]),
        "refs/heads/side"
    );
    assert_eq!(repo.onto(&repo.tip("side")), main);
    assert_eq!(repo.status(), "");
}

#[test]
fn a_rebase_of_an_up_to_date_branch_does_nothing() {
    let repo = Repo::new();
    let side = repo.ahead();
    repo.checkout("side");
    let report = rebase(&repo.path, &rebase_onto("main")).unwrap();
    assert_eq!(report.outcome, RebaseOutcome::UpToDate);
    assert_eq!(repo.head(), side);
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("is up to date")),
        "{}",
        report.said.join(" | ")
    );
}

#[test]
fn a_rebase_stops_on_a_conflict_and_an_abort_restores_the_branch() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("a.txt", "theirs\n");
    let side = repo.commit("side rewrites a", &["a.txt"]);
    repo.checkout("main");
    repo.write("a.txt", "ours\n");
    repo.commit("main rewrites a", &["a.txt"]);
    repo.checkout("side");
    let report = rebase(&repo.path, &rebase_onto("main")).unwrap();
    assert_eq!(
        report.outcome,
        RebaseOutcome::Stopped {
            conflicts: vec![path("a.txt")]
        }
    );
    assert_eq!(repo.tip("side"), side);
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert_eq!(report.autostash, Autostash::NotNeeded);
    let ongoing = running(&repo);
    assert!(matches!(ongoing.operation, Operation::Rebase(_)));
    assert_eq!(conflict_paths(&ongoing.conflicts), ["a.txt"]);
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("could not apply")),
        "{}",
        report.said.join(" | ")
    );
    repo.git(&["rebase", "--abort"]);
    assert_eq!((repo.head(), repo.branch()), (side, "side".to_string()));
    assert_eq!(repo.status(), "");
}

#[test]
fn a_rebase_that_unstaged_changes_block_is_refused_unless_autostash_takes_them() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    repo.commit("main adds c", &["c.txt"]);
    repo.checkout("side");
    let before = repo.head();
    repo.write("b.txt", "local\n");
    let found = rebase(&repo.path, &rebase_onto("main")).unwrap_err();
    let MergeError::Refused { command, stderr } = &found else {
        panic!("expected a refusal, got {found}");
    };
    assert_eq!(
        *command,
        "git rebase [--autostash|--no-autostash] [--update-refs] -- <commit> [<branch>]"
    );
    assert!(
        stderr.contains("cannot rebase: You have unstaged changes"),
        "{stderr}"
    );
    assert_eq!(repo.head(), before);
    assert_eq!(repo.read("b.txt"), "local\n");
    assert!(matches!(
        ongoing::probe(&repo.path).unwrap(),
        Progress::None
    ));
    // With the autostash, the rebase runs and the change comes back.
    let report = rebase(
        &repo.path,
        &RebaseRequest {
            autostash: true,
            ..rebase_onto("main")
        },
    )
    .unwrap();
    assert!(
        matches!(report.outcome, RebaseOutcome::Finished { rebased: 1, .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(report.autostash, Autostash::Applied);
    assert_eq!(repo.read("b.txt"), "local\n");
    assert_eq!(repo.status(), " M b.txt");
}

#[test]
fn an_autostash_is_kept_while_a_rebase_waits_for_the_person() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("a.txt", "theirs\n");
    repo.commit("side rewrites a", &["a.txt"]);
    repo.checkout("main");
    repo.write("a.txt", "ours\n");
    repo.commit("main rewrites a", &["a.txt"]);
    repo.checkout("side");
    repo.write("u.txt", "local\n");
    repo.stage(&["u.txt"]);
    let report = rebase(
        &repo.path,
        &RebaseRequest {
            autostash: true,
            ..rebase_onto("main")
        },
    )
    .unwrap();
    assert!(
        matches!(report.outcome, RebaseOutcome::Stopped { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(report.autostash, Autostash::Kept);
    assert!(
        report
            .said
            .iter()
            .any(|line| line.contains("Created autostash:")),
        "{}",
        report.said.join(" | ")
    );
    assert!(repo.git(&["stash", "list"]).is_empty());
    assert!(!repo.exists("u.txt"));
    repo.git(&["rebase", "--abort"]);
    assert_eq!(repo.read("u.txt"), "local\n");
}

#[test]
fn a_rebase_of_a_detached_head_rebases_it_as_it_stands() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("d.txt", "d\n");
    let before = repo.commit("side adds d", &["d.txt"]);
    repo.checkout("main");
    repo.write("c.txt", "c\n");
    let main = repo.commit("main adds c", &["c.txt"]);
    repo.git(&["checkout", "--quiet", "--detach", &before.0]);
    let report = rebase(&repo.path, &rebase_onto("main")).unwrap();
    assert!(
        matches!(&report.outcome, RebaseOutcome::Finished { from, rebased: 1, .. } if *from == before),
        "{:?}",
        report.outcome
    );
    assert_eq!(repo.onto(&repo.head()), main);
    assert_eq!(repo.branch(), "");
    assert_eq!(repo.tip("side"), before);
}

#[test]
fn side_effects_say_what_taking_a_side_whole_would_do() {
    let repo = Repo::new();
    repo.stop_on_conflict();
    let ongoing = running(&repo);
    let a = conflict(&ongoing.conflicts, "a.txt");
    assert_eq!(a.kind, ConflictKind::BothModified);
    assert!(
        a.base.is_some() && a.ours.is_some() && a.theirs.is_some(),
        "the content conflict has all three versions"
    );
    assert_eq!(a.extra_stages, 0);
    for side in [Side::Ours, Side::Theirs] {
        let effects = side_effects(&repo.path, &[path("a.txt")], side).unwrap();
        assert_eq!(names(&effects.updated), ["a.txt"], "{side:?}");
        assert!(
            effects.deleted.is_empty() && effects.skipped.is_empty(),
            "{side:?}"
        );
    }
    // A path that is not unmerged is skipped with the reason, and so is one
    // that does not exist.
    let effects = side_effects(
        &repo.path,
        &[path("a.txt"), path("b.txt"), path("nowhere.txt")],
        Side::Ours,
    )
    .unwrap();
    assert_eq!(names(&effects.updated), ["a.txt"]);
    assert_eq!(names(&effects.deleted), Vec::<String>::new());
    let skipped: Vec<(&str, &str)> = effects
        .skipped
        .iter()
        .map(|(path, reason)| (path.as_str(), reason.as_str()))
        .collect();
    assert_eq!(
        skipped,
        [
            (
                "b.txt",
                "is not unmerged any more, so there is nothing to take from either side"
            ),
            (
                "nowhere.txt",
                "is not unmerged any more, so there is nothing to take from either side"
            )
        ]
    );
    // An empty selection and a path that must not reach Git are refused.
    let empty = MergeError::Options("No path was selected; no Git command was run".to_string());
    assert_eq!(
        side_effects(&repo.path, &[], Side::Ours).unwrap_err(),
        empty
    );
    assert_eq!(take_side(&repo.path, &[], Side::Ours).unwrap_err(), empty);
    let found = side_effects(&repo.path, &[path("../outside.txt")], Side::Ours).unwrap_err();
    assert!(
        matches!(&found, MergeError::Options(reason) if reason.contains("contains a `..` component")),
        "{found}"
    );
    // Nothing ran.
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert_eq!(repo.read("b.txt"), "b\n");
}

/// Stops a merge on a deletion of `a.txt` on one side and a change on the
/// other. The commit `side` points at.
fn stop_on_deletion(repo: &Repo) -> CommitHash {
    repo.checkout_side();
    repo.write("a.txt", "theirs\n");
    let side = repo.commit("side rewrites a", &["a.txt"]);
    repo.checkout("main");
    repo.git(&["rm", "--quiet", "--", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main deletes a"]);
    repo.attempt(&["merge", "--no-edit", "--no-autostash", "--", &side.0]);
    assert_eq!(repo.unmerged(), ["a.txt"]);
    side
}

#[test]
fn a_deleting_side_leaves_no_version_to_take() {
    let repo = Repo::new();
    stop_on_deletion(&repo);
    let ongoing = running(&repo);
    let a = conflict(&ongoing.conflicts, "a.txt");
    assert_eq!(a.kind, ConflictKind::DeletedByUs);
    assert!(a.ours.is_none() && a.theirs.is_some());
    assert_eq!(
        names(
            &side_effects(&repo.path, &[path("a.txt")], Side::Ours)
                .unwrap()
                .deleted
        ),
        ["a.txt"]
    );
    assert_eq!(
        names(
            &side_effects(&repo.path, &[path("a.txt")], Side::Theirs)
                .unwrap()
                .updated
        ),
        ["a.txt"]
    );
    // The file is there with the conflict told in its content, not in markers.
    let FileRead::Present(file) = read_conflict_file(&repo.path, &path("a.txt"), 1024).unwrap()
    else {
        panic!("expected the file");
    };
    let text = String::from_utf8_lossy(&file.bytes).to_string();
    assert!(text.contains("theirs\n"), "{text}");
    assert!(!has_conflict_markers(&file.bytes));
}

#[test]
fn taking_a_side_writes_its_version_and_stages_the_path() {
    let repo = Repo::new();
    repo.stop_on_conflict();
    let report = take_side(&repo.path, &[path("a.txt")], Side::Theirs).unwrap();
    assert_eq!(names(&report.updated), ["a.txt"]);
    assert!(report.deleted.is_empty() && report.failed.is_empty());
    assert_eq!(repo.read("a.txt"), "theirs\n");
    assert_eq!(repo.status_line("a.txt"), "M  a.txt");
    assert!(repo.unmerged().is_empty());
    // What the merge staged itself is still staged, waiting for the commit.
    assert_eq!(repo.status_line("d.txt"), "A  d.txt");
    // Ours, on a fresh conflict, writes ours.
    let repo = Repo::new();
    repo.stop_on_conflict();
    take_side(&repo.path, &[path("a.txt")], Side::Ours).unwrap();
    assert_eq!(repo.read("a.txt"), "ours\n");
    assert!(repo.unmerged().is_empty());
    // With nothing left unmerged, Git's own continue makes the merge commit.
    repo.git(&["commit", "--quiet", "--no-edit"]);
    assert_eq!(repo.parents(&repo.head()).len(), 2);
    assert_eq!(repo.read("a.txt"), "ours\n");
    assert_eq!(repo.status(), "");
}

#[test]
fn taking_a_deleting_side_removes_the_file_and_resolves_the_path() {
    let repo = Repo::new();
    stop_on_deletion(&repo);
    let report = take_side(&repo.path, &[path("a.txt")], Side::Ours).unwrap();
    assert_eq!(names(&report.deleted), ["a.txt"]);
    assert!(report.updated.is_empty() && report.failed.is_empty());
    assert!(!repo.exists("a.txt"));
    assert!(repo.unmerged().is_empty());
    assert_eq!(repo.status(), "");
    // And the other way round, on a fresh conflict, the file comes back.
    let repo = Repo::new();
    stop_on_deletion(&repo);
    let report = take_side(&repo.path, &[path("a.txt")], Side::Theirs).unwrap();
    assert_eq!(names(&report.updated), ["a.txt"]);
    assert!(report.deleted.is_empty() && report.failed.is_empty());
    assert_eq!(repo.read("a.txt"), "theirs\n");
    assert_eq!(repo.status(), "A  a.txt");
    assert!(repo.unmerged().is_empty());
}

#[test]
fn taking_a_side_reports_the_paths_it_did_nothing_to() {
    let repo = Repo::new();
    repo.stop_on_conflict();
    let report = take_side(&repo.path, &[path("a.txt"), path("b.txt")], Side::Theirs).unwrap();
    assert_eq!(names(&report.updated), ["a.txt"]);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, path("b.txt"));
    assert!(
        report.failed[0].1.contains("is not unmerged any more"),
        "{}",
        report.failed[0].1
    );
    assert_eq!(repo.files(&["a.txt", "b.txt"]), ["theirs\n", "b\n"]);
}

#[test]
fn taking_a_side_of_an_add_add_conflict_reads_both_versions() {
    let repo = Repo::new();
    // Both sides add new.txt with different content: stages 2 and 3, no base.
    repo.checkout_side();
    repo.write("new.txt", "theirs\n");
    repo.commit("side adds new", &["new.txt"]);
    repo.checkout("main");
    repo.write("new.txt", "ours\n");
    repo.commit("main adds new", &["new.txt"]);
    repo.attempt(&["merge", "--no-edit", "--no-autostash", "--", "side"]);
    assert_eq!(repo.unmerged(), ["new.txt"]);
    let ongoing = running(&repo);
    let new = conflict(&ongoing.conflicts, "new.txt");
    assert_eq!(new.kind, ConflictKind::AddedByBoth);
    assert!(new.base.is_none());
    let FileRead::Present(ours) =
        read_version(&repo.path, new.ours.as_ref().unwrap(), 1024).unwrap()
    else {
        panic!("expected ours");
    };
    assert_eq!(ours.bytes, b"ours\n");
    let report = take_side(&repo.path, &[path("new.txt")], Side::Theirs).unwrap();
    assert_eq!(names(&report.updated), ["new.txt"]);
    assert_eq!(repo.read("new.txt"), "theirs\n");
    // Git reports a path both sides added, once resolved, as a change to be
    // committed; which letter it gives it is Git's to decide.
    assert!(
        matches!(
            repo.status_line("new.txt").as_str(),
            "A  new.txt" | "M  new.txt"
        ),
        "{}",
        repo.status()
    );
}

#[test]
fn a_conflicted_file_is_read_with_its_markers_and_its_versions() {
    let repo = Repo::new();
    let side = repo.stop_on_conflict();
    let side_short = repo.short(&side);
    let a = conflict(&running(&repo).conflicts, "a.txt").clone();
    let FileRead::Present(file) = read_conflict_file(&repo.path, &path("a.txt"), 1024).unwrap()
    else {
        panic!("expected the file");
    };
    assert_eq!(file.size, file.bytes.len() as u64);
    assert_eq!(
        file.size,
        fs::metadata(repo.path.join("a.txt")).unwrap().len()
    );
    let text = String::from_utf8_lossy(&file.bytes).to_string();
    // Theirs is named by the commit id, since that is all Git was given.
    assert!(
        text.contains("<<<<<<< HEAD") && text.contains(&format!(">>>>>>> {}", side_short)),
        "{text}"
    );
    assert!(has_conflict_markers(&file.bytes));
    // The three stages are the versions the conflict list named, and they are
    // the blobs of the index stages.
    let stages: Vec<String> = repo
        .git(&["ls-files", "-u", "--", "a.txt"])
        .lines()
        .map(|line| line.split_whitespace().nth(1).unwrap().to_string())
        .collect();
    let listed =
        [&a.base, &a.ours, &a.theirs].map(|version| version.as_ref().unwrap().oid.0.clone());
    assert_eq!(stages, listed);
    for (version, expected) in [
        (&a.base, &b"base\n"[..]),
        (&a.ours, &b"ours\n"[..]),
        (&a.theirs, &b"theirs\n"[..]),
    ] {
        let version = version.as_ref().unwrap();
        assert_eq!(version.mode, "100644");
        let FileRead::Present(read) = read_version(&repo.path, version, 1024).unwrap() else {
            panic!("expected a version");
        };
        assert_eq!(read.bytes, expected);
        assert_eq!(read.size, expected.len() as u64);
    }
}

#[test]
fn a_read_past_the_limit_or_of_no_file_says_so() {
    let repo = Repo::new();
    repo.stop_on_conflict();
    let a = conflict(&running(&repo).conflicts, "a.txt").clone();
    let size = fs::metadata(repo.path.join("a.txt")).unwrap().len();
    assert_eq!(
        read_conflict_file(&repo.path, &path("a.txt"), 4).unwrap(),
        FileRead::TooLarge { size }
    );
    assert_eq!(
        read_version(&repo.path, a.ours.as_ref().unwrap(), 2).unwrap(),
        FileRead::TooLarge { size: 5 }
    );
    assert_eq!(
        read_conflict_file(&repo.path, &path("b.txt"), 1024).unwrap(),
        FileRead::Present(ConflictFile {
            bytes: b"b\n".to_vec(),
            size: 2
        })
    );
    assert_eq!(
        read_conflict_file(&repo.path, &path("nowhere.txt"), 1024).unwrap(),
        FileRead::Missing
    );
    // A directory reads as missing, not as its listing.
    fs::create_dir_all(repo.path.join("dir.txt")).unwrap();
    assert_eq!(
        read_conflict_file(&repo.path, &path("dir.txt"), 1024).unwrap(),
        FileRead::Missing
    );
    // A submodule's gitlink has no blob here, and an id that is not a full one
    // is refused.
    let gitlink = Version {
        oid: a.ours.clone().unwrap().oid,
        mode: "160000".to_string(),
    };
    assert_eq!(
        read_version(&repo.path, &gitlink, 1024).unwrap(),
        FileRead::Missing
    );
    let short = Version {
        oid: CommitHash("1234567".to_string()),
        mode: "100644".to_string(),
    };
    assert!(matches!(
        read_version(&repo.path, &short, 1024),
        Err(MergeError::Unknown(reason)) if reason.contains("not a full object id")
    ));
    // A path outside the worktree reads nothing.
    let outside = GitPath::from_bytes(b"../b.txt".to_vec());
    assert!(matches!(
        read_conflict_file(&repo.path, &outside, 1024),
        Err(MergeError::Git(_))
    ));
}

#[test]
fn a_resolution_is_written_and_staged_only_while_the_file_is_as_it_was() {
    let repo = Repo::new();
    repo.stop_on_conflict();
    let loaded = fs::read(repo.path.join("a.txt")).unwrap();
    // Changed since the editor loaded it: nothing is written.
    repo.write("a.txt", "someone else\n");
    let found = save_resolution(&repo.path, &path("a.txt"), b"resolved\n", &loaded).unwrap_err();
    assert_eq!(found, MergeError::Changed(path("a.txt")));
    assert_eq!(
        found.to_string(),
        "a.txt changed since the merge editor read it; nothing was written"
    );
    assert_eq!(repo.read("a.txt"), "someone else\n");
    assert_eq!(repo.unmerged(), ["a.txt"]);
    // Loaded as it is now, the resolution lands and the path is staged.
    let now = fs::read(repo.path.join("a.txt")).unwrap();
    let resolution = save_resolution(&repo.path, &path("a.txt"), b"resolved\n", &now).unwrap();
    assert_eq!(
        (resolution.path.as_str(), resolution.remaining),
        ("a.txt", 0)
    );
    assert_eq!(repo.read("a.txt"), "resolved\n");
    assert_eq!(repo.status_line("a.txt"), "M  a.txt");
    assert!(repo.unmerged().is_empty());
    // Nothing unmerged any more: there is no resolution to save.
    let found = save_resolution(&repo.path, &path("a.txt"), b"again\n", b"resolved\n").unwrap_err();
    assert!(
        matches!(&found, MergeError::Options(reason) if reason.contains("is not unmerged any more")),
        "{found}"
    );
    assert_eq!(repo.read("a.txt"), "resolved\n");
    // A path that must not reach Git is refused before anything is written.
    let found = save_resolution(&repo.path, &path("../outside.txt"), b"x\n", b"").unwrap_err();
    assert!(
        matches!(&found, MergeError::Options(reason) if reason.contains("contains a `..` component")),
        "{found}"
    );
    assert!(!repo.path.join("outside.txt").exists());
}

#[test]
fn a_resolution_counts_what_is_still_unmerged() {
    let repo = Repo::new();
    // Two conflicted paths.
    repo.checkout_side();
    repo.write("a.txt", "theirs\n");
    repo.write("b.txt", "theirs\n");
    let side = repo.commit("side rewrites both", &["a.txt", "b.txt"]);
    repo.checkout("main");
    repo.write("a.txt", "ours\n");
    repo.write("b.txt", "ours\n");
    repo.commit("main rewrites both", &["a.txt", "b.txt"]);
    repo.attempt(&["merge", "--no-edit", "--no-autostash", "--", &side.0]);
    assert_eq!(repo.unmerged(), ["a.txt", "b.txt"]);
    let loaded = fs::read(repo.path.join("a.txt")).unwrap();
    let resolution = save_resolution(&repo.path, &path("a.txt"), b"one\n", &loaded).unwrap();
    assert_eq!(resolution.remaining, 1);
    assert_eq!(repo.unmerged(), ["b.txt"]);
    let loaded = fs::read(repo.path.join("b.txt")).unwrap();
    let resolution = save_resolution(&repo.path, &path("b.txt"), b"two\n", &loaded).unwrap();
    assert_eq!(resolution.remaining, 0);
    assert!(repo.unmerged().is_empty());
    assert_eq!(repo.status(), "M  a.txt\nM  b.txt");
}

#[test]
fn a_resolution_of_a_missing_file_brings_it_back() {
    let repo = Repo::new();
    repo.checkout_side();
    repo.write("dir/new.txt", "theirs\n");
    repo.commit("side adds new", &["dir/new.txt"]);
    repo.checkout("main");
    repo.write("dir/new.txt", "ours\n");
    repo.commit("main adds new", &["dir/new.txt"]);
    repo.attempt(&["merge", "--no-edit", "--no-autostash", "--", "side"]);
    assert_eq!(repo.unmerged(), ["dir/new.txt"]);
    // The person deleted the file in the editor, directory and all.
    fs::remove_dir_all(repo.path.join("dir")).unwrap();
    assert_eq!(
        read_conflict_file(&repo.path, &path("dir/new.txt"), 1024).unwrap(),
        FileRead::Missing
    );
    // A stale expectation is still refused for a file that is not there.
    let found =
        save_resolution(&repo.path, &path("dir/new.txt"), b"merged\n", b"ours\n").unwrap_err();
    assert_eq!(found, MergeError::Changed(path("dir/new.txt")));
    let resolution = save_resolution(&repo.path, &path("dir/new.txt"), b"merged\n", b"").unwrap();
    assert_eq!(resolution.remaining, 0);
    assert_eq!(repo.read("dir/new.txt"), "merged\n");
    assert!(
        matches!(
            repo.status_line("dir/new.txt").as_str(),
            "A  dir/new.txt" | "M  dir/new.txt"
        ),
        "{}",
        repo.status()
    );
}

#[test]
fn a_resolution_larger_than_the_cap_is_refused() {
    let repo = Repo::new();
    repo.stop_on_conflict();
    let loaded = fs::read(repo.path.join("a.txt")).unwrap();
    let huge = vec![b'x'; MAX_BLOB_BYTES + 1];
    let found = save_resolution(&repo.path, &path("a.txt"), &huge, &loaded).unwrap_err();
    assert!(
        matches!(&found, MergeError::Options(reason) if reason.contains("more than the")),
        "{found}"
    );
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert_eq!(fs::read(repo.path.join("a.txt")).unwrap(), loaded);
}

#[test]
fn the_merge_tool_runs_only_when_one_is_configured() {
    with_isolated_config("the_merge_tool_runs_only_when_one_is_configured", || {
        let repo = Repo::new();
        repo.stop_on_conflict();
        assert_eq!(
            mergetool_config(&repo.path).unwrap(),
            MergetoolConfig {
                gui: None,
                tool: None
            }
        );
        let found = run_mergetool(&repo.path, &path("a.txt"), false).unwrap_err();
        assert!(
            matches!(&found, MergeError::NotConfigured(guidance) if guidance.starts_with("No merge tool is configured")),
            "{found}"
        );
        // Asking for a graphical tool without either configured is the same.
        let found = run_mergetool(&repo.path, &path("a.txt"), true).unwrap_err();
        assert!(matches!(found, MergeError::NotConfigured(_)), "{found}");
        assert_eq!(repo.unmerged(), ["a.txt"]);
        assert!(has_conflict_markers(
            &fs::read(repo.path.join("a.txt")).unwrap()
        ));

        // A tool named, a path that is not unmerged, and one Git would read as
        // an option or read as outside the worktree.
        repo.git(&["config", "merge.tool", "ptest"]);
        repo.git(&["config", "mergetool.ptest.cmd", "true"]);
        let found = run_mergetool(&repo.path, &path("b.txt"), false).unwrap_err();
        assert!(
            matches!(&found, MergeError::Options(reason) if reason.contains("is not unmerged any more")),
            "{found}"
        );
        let found = run_mergetool(&repo.path, &path("-x.txt"), false).unwrap_err();
        assert!(
            matches!(&found, MergeError::Options(reason) if reason.contains("starts with `-`")),
            "{found}"
        );
        let found = run_mergetool(&repo.path, &path("../outside.txt"), false).unwrap_err();
        assert!(
            matches!(&found, MergeError::Options(reason) if reason.contains("contains a `..` component")),
            "{found}"
        );
        assert_eq!(repo.unmerged(), ["a.txt"]);
    });
}

/// Configures a merge tool that copies `$REMOTE` over `$MERGED`, which resolves
/// the file as far as Git is concerned.
fn copying_tool(repo: &Repo, tool: &str, source: &str) {
    repo.git(&[
        "config",
        &format!("mergetool.{tool}.cmd"),
        &format!("cp \"${source}\" \"$MERGED\""),
    ]);
    repo.git(&["config", &format!("mergetool.{tool}.trustExitCode"), "true"]);
}

#[test]
fn a_merge_tool_that_resolves_the_file_leaves_it_staged() {
    let repo = Repo::new();
    repo.stop_on_conflict();
    // Git runs a tool's command through its own shell, on every platform.
    repo.git(&["config", "merge.tool", "ptest"]);
    copying_tool(&repo, "ptest", "REMOTE");
    let report = run_mergetool(&repo.path, &path("a.txt"), false).unwrap();
    assert_eq!(report.tool, "ptest");
    assert_eq!((report.staged_by_git, report.markers_left), (true, false));
    assert_eq!(repo.read("a.txt"), "theirs\n");
    assert_eq!(repo.status_line("a.txt"), "M  a.txt");
    assert!(repo.unmerged().is_empty());
    assert!(
        report.said.contains("Normal merge conflict for 'a.txt'"),
        "{}",
        report.said
    );
    // The merge is still on: committing it makes the merge commit.
    assert!(matches!(running(&repo).operation, Operation::Merge { .. }));
}

#[test]
fn a_merge_tool_that_changes_nothing_leaves_the_markers_and_the_path_unmerged() {
    let repo = Repo::new();
    repo.stop_on_conflict();
    repo.git(&["config", "merge.tool", "ptest"]);
    repo.git(&["config", "mergetool.ptest.cmd", "true"]);
    let report = run_mergetool(&repo.path, &path("a.txt"), false).unwrap();
    assert_eq!(report.tool, "ptest");
    assert!(
        (!report.staged_by_git && report.markers_left),
        "{}",
        report.said
    );
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert!(report.said.contains("seems unchanged"), "{}", report.said);
    assert!(has_conflict_markers(
        &fs::read(repo.path.join("a.txt")).unwrap()
    ));
}

#[test]
fn the_gui_tool_is_preferred_when_gui_is_asked_for() {
    let repo = Repo::new();
    repo.stop_on_conflict();
    repo.git(&["config", "merge.tool", "ptest"]);
    copying_tool(&repo, "ptest", "REMOTE");
    repo.git(&["config", "merge.guitool", "guiptest"]);
    copying_tool(&repo, "guiptest", "LOCAL");
    assert_eq!(
        mergetool_config(&repo.path).unwrap(),
        MergetoolConfig {
            gui: Some("guiptest".to_string()),
            tool: Some("ptest".to_string())
        }
    );
    // Without gui, merge.tool runs.
    let report = run_mergetool(&repo.path, &path("a.txt"), false).unwrap();
    assert_eq!(report.tool, "ptest");
    assert_eq!(repo.read("a.txt"), "theirs\n");
    assert!(repo.unmerged().is_empty());
    // With it, merge.guitool is preferred.
    let repo = Repo::new();
    repo.stop_on_conflict();
    repo.git(&["config", "merge.tool", "ptest"]);
    copying_tool(&repo, "ptest", "REMOTE");
    repo.git(&["config", "merge.guitool", "guiptest"]);
    copying_tool(&repo, "guiptest", "LOCAL");
    let report = run_mergetool(&repo.path, &path("a.txt"), true).unwrap();
    assert_eq!(report.tool, "guiptest");
    assert_eq!(repo.read("a.txt"), "ours\n");
    assert!(repo.unmerged().is_empty());
    // With only merge.tool set, it stands in for the graphical one, as in
    // Git's own `--gui`.
    let repo = Repo::new();
    repo.stop_on_conflict();
    repo.git(&["config", "merge.tool", "ptest"]);
    copying_tool(&repo, "ptest", "REMOTE");
    let report = run_mergetool(&repo.path, &path("a.txt"), true).unwrap();
    assert_eq!(report.tool, "ptest");
    assert_eq!(repo.read("a.txt"), "theirs\n");
}

#[test]
fn the_sides_are_named_as_git_names_them() {
    assert_eq!((Side::Ours.name(), Side::Ours.flag()), ("ours", "--ours"));
    assert_eq!(
        (Side::Theirs.name(), Side::Theirs.flag()),
        ("theirs", "--theirs")
    );
    assert_ne!(Side::Ours, Side::Theirs);
}
