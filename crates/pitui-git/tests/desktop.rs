//! Integration tests for the read-only Git boundary of the GPUI client: the
//! snapshot, commit details and repository identity.

use std::{ffi::OsStr, fs, path::PathBuf, process::Command};

use pitui_core::{BranchKind, CommitHash, EdgeKind, GitPath, GraphRow, WorkingTreeChange, layout};
use pitui_git::desktop::{
    Details, HistoryRow, Snapshot, details, discovery::Head, discovery::ObjectFormat,
    discovery::discover, snapshot,
};
use tempfile::TempDir;

const AUTHOR: &str = "Pitui Test";
const EMAIL: &str = "pitui@example.invalid";

/// Variables that would redirect the throwaway repository's writes into the
/// caller's repository, for example when the tests run from a Git hook.
const INHERITED_REPO_ENV: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// A throwaway repository in `<temp>/repo`, with an empty Git config of its own
/// so nothing from the host (signing, hooks, line endings) leaks into the tests.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    path: PathBuf,
}

impl Repo {
    fn init(args: &[&str], directory: impl AsRef<OsStr>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let path = temp.path().join(directory.as_ref());
        fs::create_dir(&path).unwrap();
        let repository = Self {
            _temp: temp,
            config,
            path,
        };
        repository.git(args);
        repository
    }

    fn worktree() -> Self {
        Self::init(&["init", "-b", "main"], "repo")
    }

    fn git(&self, args: &[&str]) -> String {
        let mut command = Command::new("git");
        command
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", AUTHOR)
            .env("GIT_AUTHOR_EMAIL", EMAIL)
            .env("GIT_COMMITTER_NAME", AUTHOR)
            .env("GIT_COMMITTER_EMAIL", EMAIL);
        for name in INHERITED_REPO_ENV {
            command.env_remove(name);
        }
        let output = command.output().expect("git executable to run");
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.path.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn commit(&self, message: &str) -> CommitHash {
        self.git(&["add", "--all", "."]);
        self.git(&["commit", "-m", message]);
        self.head()
    }

    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }
}

fn change<'a>(snapshot: &'a Snapshot, path: &str) -> &'a WorkingTreeChange {
    snapshot
        .changes
        .iter()
        .find(|change| change.path.as_str() == path)
        .unwrap_or_else(|| panic!("no working-tree change for {path}"))
}

fn row<'a>(snapshot: &'a Snapshot, oid: &CommitHash) -> &'a HistoryRow {
    snapshot
        .history
        .iter()
        .find(|row| &row.oid == oid)
        .unwrap_or_else(|| panic!("no history row for {}", oid.0))
}

#[test]
fn snapshot_collects_a_normal_worktree_from_its_root() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let root_commit = repository.commit("initial");
    repository.write("nested/second.txt", "two\n");
    let tip = repository.commit("second");

    let snapshot = snapshot(&repository.path.join("nested"), 50).unwrap();

    assert!(snapshot.root.is_absolute());
    assert_eq!(snapshot.root.file_name(), repository.path.file_name());
    assert!(snapshot.root.join("tracked.txt").exists());
    assert_eq!(snapshot.branch.as_deref(), Some("main"));
    assert_eq!(snapshot.head.as_ref(), Some(&tip));
    assert_eq!(snapshot.history.len(), 2);
    let tip_row = row(&snapshot, &tip);
    assert_eq!(tip_row.parents, vec![root_commit.clone()]);
    assert_eq!(tip_row.subject, "second");
    assert_eq!(tip_row.author, AUTHOR);
    assert!(tip_row.date.contains('T'));
    assert!(tip_row.decorations.contains("main"));
    assert!(row(&snapshot, &root_commit).parents.is_empty());
    assert!(!snapshot.has_more);
    assert!(snapshot.changes.is_empty());
    assert_eq!(snapshot.branches.len(), 1);
    assert!(snapshot.branches[0].is_current);
    assert_eq!(snapshot.branches[0].kind, BranchKind::Local);
}

#[test]
fn snapshot_reports_an_unborn_branch_without_failing() {
    let repository = Repo::worktree();
    repository.write("untracked.txt", "one\n");

    let snapshot = snapshot(&repository.path, 10).unwrap();

    assert_eq!(snapshot.branch.as_deref(), Some("main"));
    assert!(snapshot.head.is_none());
    assert!(snapshot.history.is_empty());
    assert!(!snapshot.has_more);
    assert!(snapshot.branches.is_empty());
    assert_eq!(snapshot.changes.len(), 1);
    let untracked = change(&snapshot, "untracked.txt");
    assert!(untracked.is_untracked());
    assert_eq!(untracked.path.as_str(), "untracked.txt");
}

#[test]
fn snapshot_reports_staged_modified_and_untracked_paths() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    repository.commit("initial");
    repository.write("tracked.txt", "one\ntwo\n");
    repository.write("staged.txt", "staged\n");
    repository.git(&["add", "staged.txt"]);
    repository.write("nested/untracked.txt", "new\n");

    let snapshot = snapshot(&repository.path, 10).unwrap();

    assert_eq!(snapshot.changes.len(), 3);
    assert_eq!(change(&snapshot, "tracked.txt").status_code(), " M");
    assert_eq!(change(&snapshot, "staged.txt").status_code(), "A ");
    let untracked = change(&snapshot, "nested/untracked.txt");
    assert!(untracked.is_untracked());
    assert_eq!(untracked.path.as_str(), "nested/untracked.txt");
}

#[test]
fn snapshot_reports_a_detached_head() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let tip = repository.commit("initial");
    repository.git(&["checkout", "--detach", "HEAD"]);

    let snapshot = snapshot(&repository.path, 10).unwrap();

    assert!(snapshot.branch.is_none());
    assert_eq!(snapshot.head.as_ref(), Some(&tip));
    assert!(row(&snapshot, &tip).decorations.contains("HEAD"));
    assert!(snapshot.branches.iter().all(|branch| !branch.is_current));
}

#[test]
fn snapshot_lists_commits_that_only_a_detached_head_reaches() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let base = repository.commit("on main");
    repository.git(&["checkout", "--detach", "HEAD"]);
    repository.write("detached.txt", "detached\n");
    let detached = repository.commit("only reachable from HEAD");

    let snapshot = snapshot(&repository.path, 50).unwrap();

    assert!(snapshot.branch.is_none());
    assert_eq!(snapshot.history.len(), 2);
    let detached_row = row(&snapshot, &detached);
    assert_eq!(detached_row.parents, vec![base.clone()]);
    assert!(detached_row.decorations.contains("HEAD"));
    assert!(!detached_row.decorations.contains("main"));
    assert!(row(&snapshot, &base).decorations.contains("main"));
}

#[test]
fn snapshot_keeps_a_subject_containing_the_record_separator_byte() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let root = repository.commit("initial");
    let subject = "before\u{1e}after";
    repository.write("tracked.txt", "two\n");
    let tip = repository.commit(subject);

    let snapshot = snapshot(&repository.path, 50).unwrap();

    assert_eq!(snapshot.history.len(), 2);
    let tip_row = row(&snapshot, &tip);
    assert_eq!(tip_row.subject, subject);
    assert_eq!(tip_row.parents, vec![root.clone()]);
    assert_eq!(row(&snapshot, &root).subject, "initial");
}

#[test]
fn snapshot_exposes_merge_parents_and_details_follow_the_first_parent() {
    let repository = Repo::worktree();
    repository.write("base.txt", "base\n");
    let base = repository.commit("base");
    repository.git(&["checkout", "-b", "feature"]);
    repository.write("feature.txt", "feature\n");
    repository.commit("feature");
    repository.git(&["checkout", "main"]);
    repository.write("main.txt", "main\n");
    repository.commit("main");
    repository.git(&["merge", "--no-ff", "feature", "-m", "merge feature"]);
    let merge = repository.head();

    let snapshot = snapshot(&repository.path, 50).unwrap();

    assert_eq!(snapshot.history.len(), 4);
    let merge_row = row(&snapshot, &merge);
    assert_eq!(merge_row.parents.len(), 2);
    assert_eq!(merge_row.subject, "merge feature");
    assert_eq!(snapshot.branches.len(), 2);
    assert_eq!(
        details(&snapshot.root, &merge).unwrap(),
        Details {
            message: "merge feature".into(),
            paths: vec![GitPath::from("feature.txt")],
        }
    );
    assert_eq!(
        details(&snapshot.root, &base).unwrap(),
        Details {
            message: "base".into(),
            paths: vec![GitPath::from("base.txt")],
        }
    );
}

#[test]
fn history_from_git_lays_out_with_every_parent_edge_reaching_its_commit() {
    let repository = Repo::worktree();
    repository.write("base.txt", "base\n");
    let base = repository.commit("base");
    repository.git(&["checkout", "-b", "feature"]);
    repository.write("feature.txt", "feature\n");
    repository.commit("feature");
    repository.git(&["checkout", "main"]);
    repository.write("main.txt", "main\n");
    repository.commit("main");
    repository.git(&["merge", "--no-ff", "feature", "-m", "merge feature"]);
    repository.git(&["checkout", "-b", "side", &base.0]);
    repository.write("side.txt", "side\n");
    repository.commit("side");
    repository.git(&["checkout", "main"]);
    repository.git(&["merge", "--no-ff", "side", "-m", "merge side"]);

    let snapshot = snapshot(&repository.path, 50).unwrap();
    let oids: Vec<&CommitHash> = snapshot.history.iter().map(|row| &row.oid).collect();
    let rows: Vec<GraphRow> = layout(
        snapshot
            .history
            .iter()
            .map(|row| (&row.oid, row.parents.as_slice())),
    );
    assert_eq!(rows.len(), snapshot.history.len());
    assert_eq!(rows[0].lane, 0);

    for (index, row) in rows.iter().enumerate() {
        let outgoing: Vec<_> = row
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::OutOf)
            .collect();
        assert_eq!(outgoing.len(), snapshot.history[index].parents.len());
        for edge in outgoing {
            let reached = lane_leads_to(&rows, &oids, index, edge.to);
            assert!(
                snapshot.history[index].parents.contains(reached),
                "edge below {} reaches {}, which is not its parent",
                oids[index].0,
                reached.0
            );
        }
        assert!(
            row.edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::OutOf)
                .all(|edge| edge.from == row.lane && edge.to < row.lanes_below),
            "outgoing edges leave the dot for open lanes"
        );
        assert!(
            row.edges
                .iter()
                .filter(|edge| edge.kind != EdgeKind::OutOf)
                .all(|edge| edge.from < row.lanes_above),
            "incoming and passing edges start in lanes open above"
        );
        if let Some(next) = rows.get(index + 1) {
            assert_eq!(
                row.lanes_below, next.lanes_above,
                "lanes continue between rows"
            );
            let mut froms: Vec<usize> = next
                .edges
                .iter()
                .filter(|edge| edge.kind != EdgeKind::OutOf)
                .map(|edge| edge.from)
                .collect();
            froms.sort_unstable();
            froms.dedup();
            assert_eq!(froms, (0..next.lanes_above).collect::<Vec<_>>());
        } else {
            assert_eq!(row.lanes_below, 0, "every lane closes at the root");
        }
    }
}

/// Follows the lane at `column` below row `index` until it reaches a dot.
fn lane_leads_to<'a>(
    rows: &[GraphRow],
    oids: &[&'a CommitHash],
    index: usize,
    mut column: usize,
) -> &'a CommitHash {
    for (offset, row) in rows.iter().enumerate().skip(index + 1) {
        if let Some(edge) = row
            .edges
            .iter()
            .find(|edge| edge.kind == EdgeKind::Into && edge.from == column)
        {
            assert_eq!(edge.to, row.lane);
            return oids[offset];
        }
        let edge = row
            .edges
            .iter()
            .find(|edge| edge.kind == EdgeKind::Through && edge.from == column)
            .expect("an open lane continues into the next row");
        column = edge.to;
    }
    panic!("the lane never reaches a commit");
}

#[test]
fn snapshot_truncates_history_at_the_limit_and_reports_more() {
    let repository = Repo::worktree();
    let mut commits = Vec::new();
    for index in 0..3 {
        repository.write("file.txt", &format!("revision {index}\n"));
        commits.push(repository.commit(&format!("commit {index}")));
    }

    let truncated = snapshot(&repository.path, 2).unwrap();
    assert_eq!(truncated.history.len(), 2);
    assert!(truncated.has_more);
    assert_eq!(truncated.history[0].oid, commits[2]);
    assert_eq!(truncated.history[1].oid, commits[1]);

    let complete = snapshot(&repository.path, 3).unwrap();
    assert_eq!(complete.history.len(), 3);
    assert!(!complete.has_more);

    let empty = snapshot(&repository.path, 0).unwrap();
    assert!(empty.history.is_empty());
    assert!(empty.has_more);
}

#[test]
fn details_returns_the_whole_commit_message() {
    let repository = Repo::worktree();
    repository.git(&[
        "commit",
        "--allow-empty",
        "-m",
        "subject",
        "-m",
        "body line",
    ]);
    let tip = repository.head();
    let snapshot = snapshot(&repository.path, 10).unwrap();

    let detail = details(&snapshot.root, &tip).unwrap();

    assert_eq!(detail.message, "subject\n\nbody line");
    assert!(detail.paths.is_empty());
}

#[test]
fn details_keeps_trailing_whitespace_of_the_message() {
    let repository = Repo::worktree();
    repository.git(&[
        "commit",
        "--allow-empty",
        "--cleanup=verbatim",
        "-m",
        "subject\n\nbody line  ",
    ]);
    let tip = repository.head();

    let detail = details(&repository.path, &tip).unwrap();

    assert_eq!(detail.message, "subject\n\nbody line  ");
}

#[test]
fn details_rejects_object_ids_that_are_not_full_hex() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    repository.commit("initial");
    let snapshot = snapshot(&repository.path, 10).unwrap();

    for invalid in [
        "",
        "abc1234",
        "HEAD",
        "--all",
        "z23456789012345678901234567890123456789",
    ] {
        assert!(
            details(&snapshot.root, &CommitHash(invalid.into())).is_err(),
            "unexpectedly accepted {invalid:?}"
        );
    }

    let missing = CommitHash("0123456789abcdef0123456789abcdef01234567".into());
    assert!(details(&snapshot.root, &missing).is_err());
}

#[test]
fn snapshot_rejects_paths_without_a_worktree() {
    let plain = tempfile::tempdir().unwrap();
    let failure = snapshot(plain.path(), 10).unwrap_err();
    assert!(!failure.command.is_empty());
    assert!(!failure.stderr.is_empty());
    assert!(snapshot(&plain.path().join("missing"), 10).is_err());

    let bare = Repo::init(&["init", "--bare"], "repo");
    assert!(snapshot(&bare.path, 10).is_err());
}

#[cfg(unix)]
#[test]
fn snapshot_keeps_trailing_bytes_of_the_worktree_root() {
    let repository = Repo::init(&["init", "-b", "main"], "repo ");
    repository.write("tracked.txt", "one\n");
    repository.commit("initial");

    let snapshot = snapshot(&repository.path, 10).unwrap();

    assert_eq!(snapshot.root.file_name(), repository.path.file_name());
    assert!(snapshot.root.join("tracked.txt").exists());
    assert_eq!(snapshot.branch.as_deref(), Some("main"));
}

#[test]
fn discovery_reports_the_worktree_the_git_dirs_and_an_attached_head() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let tip = repository.commit("initial");

    let found = discover(&repository.path).unwrap();

    assert!(!found.is_bare());
    let root = found.root.as_deref().unwrap();
    assert!(root.is_absolute());
    assert!(root.join("tracked.txt").exists());
    assert!(found.git_dir.is_absolute());
    assert_eq!(found.git_dir.file_name(), Some(OsStr::new(".git")));
    assert_eq!(found.common_dir, found.git_dir);
    assert_eq!(found.object_format, ObjectFormat::Sha1);
    assert_eq!(
        found.head,
        Head::Attached {
            reference: "refs/heads/main".into(),
            oid: tip,
        }
    );
}

#[test]
fn discovery_distinguishes_unborn_and_detached_heads() {
    let repository = Repo::worktree();
    let unborn = discover(&repository.path).unwrap();
    assert_eq!(
        unborn.head,
        Head::Unborn {
            reference: "refs/heads/main".into()
        }
    );

    repository.write("tracked.txt", "one\n");
    let tip = repository.commit("initial");
    repository.git(&["checkout", "--detach", "HEAD"]);
    let detached = discover(&repository.path).unwrap();
    assert_eq!(detached.head, Head::Detached(tip));
}

#[test]
fn discovery_treats_subdirectories_and_aliased_paths_as_one_worktree() {
    let repository = Repo::worktree();
    repository.write("nested/tracked.txt", "one\n");
    repository.commit("initial");
    let from_root = discover(&repository.path).unwrap();

    for alias in [
        repository.path.join("nested"),
        repository.path.join("."),
        repository.path.join("nested").join(".."),
    ] {
        let found = discover(&alias).unwrap();
        assert_eq!(found.repo_id(), from_root.repo_id(), "{alias:?}");
        assert_eq!(found.worktree_id(), from_root.worktree_id(), "{alias:?}");
        assert_eq!(found.root, from_root.root, "{alias:?}");
        assert_eq!(found.git_dir, from_root.git_dir, "{alias:?}");
    }
}

#[cfg(unix)]
#[test]
fn discovery_resolves_a_symlinked_checkout_to_the_same_worktree() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    repository.commit("initial");
    let link = repository.path.parent().unwrap().join("link");
    std::os::unix::fs::symlink(&repository.path, &link).unwrap();
    let from_root = discover(&repository.path).unwrap();

    let found = discover(&link).unwrap();

    assert_eq!(found.repo_id(), from_root.repo_id());
    assert_eq!(found.worktree_id(), from_root.worktree_id());
    assert_eq!(found.root, from_root.root);
}

#[test]
fn discovery_separates_repositories_with_the_same_directory_name() {
    let first = Repo::worktree();
    let second = Repo::worktree();
    assert_eq!(first.path.file_name(), second.path.file_name());

    let found_first = discover(&first.path).unwrap();
    let found_second = discover(&second.path).unwrap();

    let first_root = found_first.root.as_deref().unwrap();
    let second_root = found_second.root.as_deref().unwrap();
    assert_eq!(first_root.file_name(), second_root.file_name());
    assert_ne!(first_root, second_root);
    assert_ne!(found_first.repo_id(), found_second.repo_id());
    assert_ne!(found_first.worktree_id(), found_second.worktree_id());
}

#[test]
fn discovery_shares_the_repository_between_linked_worktrees() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let main_tip = repository.commit("on main");
    let linked = repository.path.parent().unwrap().join("linked");
    repository.git(&[
        "worktree",
        "add",
        "-b",
        "side",
        linked.to_str().unwrap(),
        "main",
    ]);

    let main = discover(&repository.path).unwrap();
    let side = discover(&linked).unwrap();

    assert_eq!(side.repo_id(), main.repo_id());
    assert_ne!(side.worktree_id(), main.worktree_id());
    assert_eq!(side.common_dir, main.common_dir);
    assert_ne!(side.git_dir, main.git_dir);
    assert!(side.git_dir.starts_with(main.git_dir.join("worktrees")));
    assert_ne!(side.root, main.root);
    assert!(side.root.as_deref().unwrap().join("tracked.txt").exists());
    assert_eq!(
        side.head,
        Head::Attached {
            reference: "refs/heads/side".into(),
            oid: main_tip,
        }
    );
}

#[test]
fn discovery_reports_a_bare_repository_without_a_worktree() {
    let bare = Repo::init(&["init", "--bare", "-b", "main"], "bare.git");

    let found = discover(&bare.path).unwrap();

    assert!(found.is_bare());
    assert_eq!(found.root, None);
    assert_eq!(found.git_dir.file_name(), bare.path.file_name());
    assert_eq!(found.common_dir, found.git_dir);
    assert_eq!(
        found.head,
        Head::Unborn {
            reference: "refs/heads/main".into()
        }
    );
}

#[test]
fn discovery_rejects_a_directory_outside_any_repository_without_creating_one() {
    let plain = tempfile::tempdir().unwrap();

    let failure = discover(plain.path()).unwrap_err();

    assert_eq!(failure.command, "git rev-parse --is-bare-repository");
    assert!(!failure.stderr.is_empty());
    assert!(!plain.path().join(".git").exists());
    assert!(discover(&plain.path().join("missing")).is_err());
}

#[test]
fn discovery_reports_the_sha256_object_format() {
    let repository = Repo::init(&["init", "-b", "main", "--object-format=sha256"], "repo");
    repository.write("tracked.txt", "one\n");
    let tip = repository.commit("initial");
    assert_eq!(tip.0.len(), 64);

    let found = discover(&repository.path).unwrap();

    assert_eq!(found.object_format, ObjectFormat::Sha256);
    assert_eq!(
        found.head,
        Head::Attached {
            reference: "refs/heads/main".into(),
            oid: tip,
        }
    );
}
