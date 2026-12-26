//! Integration tests for the read-only Git boundary of the GPUI client: the
//! snapshot, refs, paged history, commit details and repository identity.

use std::{
    env, ffi::OsStr, fs, io::Write, path::Path, path::PathBuf, process::Command, process::Stdio,
};

use pitui_core::{
    BranchKind, CommitHash, DiffLineKind, EdgeKind, GitPath, GraphRow, WorkingTreeChange, layout,
    parse_file_patch,
};
use pitui_git::desktop::{
    ChangeKind, Details, DiffEnd, FileChange, HistoryRow, MAX_TIPS, PatchContext, PatchOptions,
    PatchText, Snapshot, compare, details, discovery::Head, discovery::ObjectFormat,
    discovery::discover, file_sizes, history, patch, patch_with_limit, refs, scoped_snapshot,
    snapshot, status, tips, untracked, untracked_patch,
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

/// Marks the child process a test with an isolated configuration runs in, so
/// it does not start another one.
const ISOLATED_CONFIG: &str = "PITUI_TEST_ISOLATED_CONFIG";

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
        self.run(args, None)
    }

    /// Runs Git with `input` on its stdin.
    fn git_with_input(&self, args: &[&str], input: &str) -> String {
        self.run(args, Some(input))
    }

    fn run(&self, args: &[&str], input: Option<&str>) -> String {
        self.run_as(AUTHOR, EMAIL, args, input)
    }

    /// Runs Git with `name` and `email` as the author and the committer
    /// instead of [`AUTHOR`] and [`EMAIL`].
    fn run_as(&self, name: &str, email: &str, args: &[&str], input: Option<&str>) -> String {
        let mut command = Command::new("git");
        command
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&self.path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_NAME", name)
            .env("GIT_COMMITTER_EMAIL", email);
        for name in INHERITED_REPO_ENV {
            command.env_remove(name);
        }
        let output = match input {
            None => command.output().expect("git executable to run"),
            // The streams fed here are small and Git prints little while it
            // reads them, so writing before reading cannot block.
            Some(input) => {
                let mut child = command
                    .stdin(Stdio::piped())
                    .spawn()
                    .expect("git executable to run");
                child
                    .stdin
                    .take()
                    .expect("stdin is piped")
                    .write_all(input.as_bytes())
                    .expect("Git stdin to take the stream");
                child.wait_with_output().expect("git executable to run")
            }
        };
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

    /// Commits the working tree as `name` and `email`, so a test can ask what
    /// Git reports about an identity that is not the one every other commit of
    /// the throwaway repositories carries. `commit_args` are the arguments
    /// after `git commit`, for example `-m` pairs.
    fn commit_as(&self, name: &str, email: &str, commit_args: &[&str]) -> CommitHash {
        self.git(&["add", "--all", "."]);
        let mut args = vec!["commit"];
        args.extend_from_slice(commit_args);
        self.run_as(name, email, &args, None);
        self.head()
    }

    /// Appends `count` commits to the current branch in one `fast-import` call,
    /// which writes a single pack; one process per commit costs a hundred
    /// milliseconds each here. The tree stays the same and dates increase, so
    /// the chain also orders by date.
    fn chain(&self, count: usize) {
        let mut parent = self.head().0;
        let mut stream = String::new();
        for index in 0..count {
            let subject = format!("bulk {index}");
            let date = 1_700_000_000 + index;
            stream.push_str(&format!(
                "commit refs/heads/main\nmark :{}\nauthor {AUTHOR} <{EMAIL}> {date} +0000\ncommitter {AUTHOR} <{EMAIL}> {date} +0000\ndata {}\n{subject}\nfrom {parent}\n",
                index + 1,
                subject.len() + 1,
            ));
            parent = format!(":{}", index + 1);
        }
        self.git_with_input(&["fast-import", "--quiet"], &stream);
        assert_eq!(self.head().0.len(), 40);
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

fn oids(rows: &[HistoryRow]) -> Vec<CommitHash> {
    rows.iter().map(|row| row.oid.clone()).collect()
}

/// A file that differs in one way, reported with its path alone.
fn changed(kind: ChangeKind, path: &str) -> FileChange {
    FileChange {
        kind,
        path: GitPath::from(path),
        old_path: None,
    }
}

fn added(path: &str) -> FileChange {
    changed(ChangeKind::Added, path)
}

fn deleted(path: &str) -> FileChange {
    changed(ChangeKind::Deleted, path)
}

fn modified(path: &str) -> FileChange {
    changed(ChangeKind::Modified, path)
}

/// A rename, which Git reports as one entry with both paths.
fn renamed(old_path: &str, path: &str) -> FileChange {
    FileChange {
        kind: ChangeKind::Renamed,
        path: GitPath::from(path),
        old_path: Some(GitPath::from(old_path)),
    }
}

/// The paths of `files` in the order Git listed them.
fn paths(files: &[FileChange]) -> Vec<&str> {
    files.iter().map(|file| file.path.as_str()).collect()
}

/// Runs the test called `name` again in a child process of this test binary,
/// with a Git configuration of its own, and runs `body` there.
///
/// [`snapshot`] and [`refs`] read `user.email` from whatever configuration Git
/// finds, the configuration of whoever runs the tests included, and a Git
/// child inherits this process's environment: only a child process of our own
/// keeps an identity the host happens to have out of an assertion.
fn with_isolated_config(name: &'static str, body: impl FnOnce()) {
    if env::var_os(ISOLATED_CONFIG).is_some() {
        body();
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let global = config.path().join("gitconfig");
    fs::write(&global, "").unwrap();
    let status = Command::new(env::current_exe().unwrap())
        .args(["--exact", name])
        .env(ISOLATED_CONFIG, "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &global)
        .status()
        .expect("this test binary to run again");
    assert!(status.success(), "the isolated run of {name} failed");
}

/// Two commits on `main` and one more on a `feature` branch that is merged
/// back without fast-forwarding, so main's history has a side branch.
fn merged_worktree() -> (Repo, CommitHash, CommitHash, CommitHash, CommitHash) {
    let repository = Repo::worktree();
    repository.write("base.txt", "base\n");
    let base = repository.commit("base");
    repository.git(&["checkout", "-b", "feature"]);
    repository.write("feature.txt", "feature\n");
    let feature = repository.commit("feature");
    repository.git(&["checkout", "main"]);
    repository.write("main.txt", "main\n");
    let main = repository.commit("main");
    repository.git(&["merge", "--no-ff", "feature", "-m", "merge feature"]);
    let merge = repository.head();
    (repository, base, feature, main, merge)
}

#[test]
fn snapshot_collects_a_normal_worktree_from_its_root() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let root_commit = repository.commit("initial");
    repository.write("nested/second.txt", "two\n");
    let tip = repository.commit("second");

    let snapshot = snapshot(&repository.path.join("nested"), false, 50).unwrap();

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

    // No branch, tag, stash or `HEAD` names a starting point, so the walk
    // falls back to every ref; the reading mode must not change that.
    for first_parent in [false, true] {
        let snapshot = snapshot(&repository.path, first_parent, 10).unwrap();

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

    let snapshot = snapshot(&repository.path, false, 10).unwrap();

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

    let snapshot = snapshot(&repository.path, false, 10).unwrap();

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

    let snapshot = snapshot(&repository.path, false, 50).unwrap();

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

    let snapshot = snapshot(&repository.path, false, 50).unwrap();

    assert_eq!(snapshot.history.len(), 2);
    let tip_row = row(&snapshot, &tip);
    assert_eq!(tip_row.subject, subject);
    assert_eq!(tip_row.parents, vec![root.clone()]);
    assert_eq!(row(&snapshot, &root).subject, "initial");
}

#[test]
fn history_rows_carry_committer_body_and_mailmap_names() {
    let repository = Repo::worktree();
    // `.mailmap` folds the second identity of this test into the one every
    // other commit of these repositories carries.
    repository.write(
        ".mailmap",
        &format!("{AUTHOR} <{EMAIL}> <other@example.invalid>\n"),
    );
    repository.write("plain.txt", "plain\n");
    let plain = repository.commit("plain subject");
    repository.write("mapped.txt", "mapped\n");
    let mapped = repository.commit_as(
        "Other Name",
        "other@example.invalid",
        &["-m", "mapped subject", "-m", "mapped body"],
    );

    let snapshot = snapshot(&repository.path, false, 10).unwrap();

    let mapped_row = row(&snapshot, &mapped);
    assert_eq!(mapped_row.author, AUTHOR);
    assert_eq!(mapped_row.author_email, EMAIL);
    assert_eq!(mapped_row.committer, AUTHOR);
    assert_eq!(mapped_row.committer_email, EMAIL);
    assert_eq!(mapped_row.committer_date, mapped_row.date);
    assert_eq!(mapped_row.subject, "mapped subject");
    assert_eq!(mapped_row.body, "mapped body");
    assert!(mapped_row.has_body());

    // A commit without a body reports an empty one rather than its subject.
    let plain_row = row(&snapshot, &plain);
    assert_eq!(plain_row.body, "");
    assert!(!plain_row.has_body());
}

#[test]
fn snapshot_reports_user_email_when_configured_and_none_when_not() {
    with_isolated_config(
        "snapshot_reports_user_email_when_configured_and_none_when_not",
        || {
            let repository = Repo::worktree();
            repository.write("tracked.txt", "one\n");
            repository.commit("initial");

            // No configuration names an identity, so there is none to report.
            let fresh = snapshot(&repository.path, false, 10).unwrap();
            assert_eq!(fresh.user_email, None);
            assert_eq!(refs(&repository.path).unwrap().user_email, None);

            repository.git(&["config", "user.email", "me@example.invalid"]);

            let configured = snapshot(&repository.path, false, 10).unwrap();
            assert_eq!(
                configured.user_email,
                Some("me@example.invalid".to_string())
            );
            assert_eq!(
                refs(&repository.path).unwrap().user_email,
                Some("me@example.invalid".to_string())
            );
        },
    );
}

#[test]
fn snapshot_exposes_merge_parents_and_details_follow_the_first_parent() {
    let (repository, base, feature, main, merge) = merged_worktree();

    let snapshot = snapshot(&repository.path, false, 50).unwrap();

    assert_eq!(snapshot.history.len(), 4);
    let merge_row = row(&snapshot, &merge);
    assert_eq!(merge_row.parents, vec![main.clone(), feature.clone()]);
    assert_eq!(merge_row.subject, "merge feature");
    assert_eq!(snapshot.branches.len(), 2);
    assert_eq!(
        details(&snapshot.root, &merge, 0).unwrap(),
        Details {
            oid: merge.clone(),
            message: "merge feature".into(),
            author: AUTHOR.into(),
            author_email: EMAIL.into(),
            author_date: merge_row.date.clone(),
            committer: AUTHOR.into(),
            committer_email: EMAIL.into(),
            committer_date: merge_row.committer_date.clone(),
            parents: vec![main.clone(), feature.clone()],
            files: vec![added("feature.txt")],
            parent: 0,
        }
    );
    // A root commit reports no parent, and its files are the whole tree.
    let base_row = row(&snapshot, &base);
    assert_eq!(
        details(&snapshot.root, &base, 0).unwrap(),
        Details {
            oid: base.clone(),
            message: "base".into(),
            author: AUTHOR.into(),
            author_email: EMAIL.into(),
            author_date: base_row.date.clone(),
            committer: AUTHOR.into(),
            committer_email: EMAIL.into(),
            committer_date: base_row.committer_date.clone(),
            parents: Vec::new(),
            files: vec![added("base.txt")],
            parent: 0,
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

    let snapshot = snapshot(&repository.path, false, 50).unwrap();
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

    let truncated = snapshot(&repository.path, false, 2).unwrap();
    assert_eq!(truncated.history.len(), 2);
    assert!(truncated.has_more);
    assert_eq!(truncated.history[0].oid, commits[2]);
    assert_eq!(truncated.history[1].oid, commits[1]);

    let complete = snapshot(&repository.path, false, 3).unwrap();
    assert_eq!(complete.history.len(), 3);
    assert!(!complete.has_more);

    let empty = snapshot(&repository.path, false, 0).unwrap();
    assert!(empty.history.is_empty());
    assert!(empty.has_more);
}

#[test]
fn refs_lists_lightweight_and_annotated_tags_in_ref_name_order() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let first = repository.commit("first");
    repository.write("tracked.txt", "two\n");
    let second = repository.commit("second");
    repository.git(&["tag", "v10", &first.0]);
    repository.git(&["tag", "-a", "v2", "-m", "release two", &second.0]);
    repository.git(&["tag", "alpha", &second.0]);

    let refs = refs(&repository.path).unwrap();

    let names: Vec<&str> = refs.tags.iter().map(|tag| tag.name.as_str()).collect();
    assert_eq!(names, ["alpha", "v10", "v2"], "Git orders tags by ref name");
    let [alpha, v10, v2] = refs.tags.as_slice() else {
        panic!("expected three tags");
    };
    assert_eq!(alpha.full_ref, "refs/tags/alpha");
    assert_eq!(alpha.target, second);
    assert!(!alpha.is_annotated);
    assert_eq!(v10.full_ref, "refs/tags/v10");
    assert_eq!(v10.target, first);
    assert!(!v10.is_annotated);
    assert_eq!(v2.full_ref, "refs/tags/v2");
    assert_eq!(v2.target, second);
    assert!(v2.is_annotated);
    assert!(v2.date.contains('T'));
    assert_eq!(v2.subject, "second");
    for tag in &refs.tags {
        assert!(tag.target.0.starts_with(&tag.short_target), "{}", tag.name);
    }
    assert_eq!(refs.stash, None);

    assert_eq!(
        snapshot(&repository.path, false, 10).unwrap().tags,
        refs.tags
    );
}

#[test]
fn tips_name_each_starting_commit_once() {
    let (repository, base, feature, _main, merge) = merged_worktree();
    repository.git(&["tag", "light", &merge.0]);
    repository.git(&["tag", "-a", "release", "-m", "release", &base.0]);
    repository.write("main.txt", "changed\n");
    repository.git(&["stash"]);
    let stash = CommitHash(repository.git(&["rev-parse", "refs/stash"]));

    let refs = refs(&repository.path).unwrap();
    assert_eq!(refs.stash, Some(stash.clone()));
    assert_eq!(refs.head, Some(merge.clone()));

    // Both branches, then the tag on the older commit, then the stash; the
    // tag on the merge and `HEAD` repeat ids already listed.
    let tips = tips(&refs);
    assert_eq!(
        tips,
        [
            merge.0.as_str(),
            feature.0.as_str(),
            base.0.as_str(),
            stash.0.as_str()
        ]
    );
    assert_eq!(snapshot(&repository.path, false, 10).unwrap().tips, tips);
}

#[test]
fn every_stash_entry_is_a_starting_point_and_a_row_of_the_history() {
    let (repository, _base, _feature, _main, _merge) = merged_worktree();
    repository.write("main.txt", "changed\n");
    repository.git(&["stash"]);
    repository.write("main.txt", "changed again\n");
    repository.git(&["stash", "-m", "second"]);
    let listed: Vec<String> = repository
        .git(&["stash", "list", "--format=%H"])
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(listed.len(), 2);

    // No entry is reachable from another, so the walk starts from each.
    let refs = refs(&repository.path).unwrap();
    assert_eq!(
        refs.stashes
            .iter()
            .map(|oid| oid.0.clone())
            .collect::<Vec<_>>(),
        listed
    );
    assert_eq!(refs.stash.as_ref(), refs.stashes.first());
    let tips = tips(&refs);
    assert_eq!(
        tips.iter().filter(|tip| listed.contains(tip)).count(),
        2,
        "{tips:?}"
    );

    let snapshot = snapshot(&repository.path, false, 10).unwrap();
    let rows: Vec<&str> = snapshot
        .history
        .iter()
        .map(|row| row.oid.0.as_str())
        .collect();
    for oid in &listed {
        assert!(rows.contains(&oid.as_str()), "{oid} is not a row: {rows:?}");
    }
    // The commits behind an entry — its base and its index commit, nothing
    // untracked here — are rows too; the client hides them.
    let parents: usize = listed
        .iter()
        .filter_map(|oid| snapshot.history.iter().find(|row| &row.oid.0 == oid))
        .map(|row| row.parents.len())
        .sum();
    assert_eq!(parents, 4, "each entry has its base and its index commit");
}

#[test]
fn history_pages_a_chain_that_concatenate_into_one_walk() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let root = repository.commit("initial");
    repository.chain(449);
    let tips = tips(&refs(&repository.path).unwrap());
    assert_eq!(tips.len(), 1);

    let whole = history(&repository.path, &tips, false, 0, 1000).unwrap();
    assert_eq!(whole.rows.len(), 450);
    assert!(!whole.has_more);
    assert_eq!(whole.rows[0].subject, "bulk 448");
    assert_eq!(whole.rows[449].oid, root);
    assert_eq!(whole.rows[0].date, "2023-11-14T22:20:48Z");

    let first = history(&repository.path, &tips, false, 0, 200).unwrap();
    let middle = history(&repository.path, &tips, false, 200, 200).unwrap();
    let last = history(&repository.path, &tips, false, 400, 200).unwrap();
    assert_eq!(
        (first.rows.len(), middle.rows.len(), last.rows.len()),
        (200, 200, 50)
    );
    assert!(first.has_more && middle.has_more);
    assert!(!last.has_more);

    let paged: Vec<CommitHash> = oids(&first.rows)
        .into_iter()
        .chain(oids(&middle.rows))
        .chain(oids(&last.rows))
        .collect();
    assert_eq!(paged, oids(&whole.rows));

    let beyond = history(&repository.path, &tips, false, 450, 200).unwrap();
    assert!(beyond.rows.is_empty());
    assert!(!beyond.has_more);
}

#[test]
fn history_keeps_walking_the_chain_it_was_started_from() {
    let repository = Repo::worktree();
    let mut commits = Vec::new();
    for index in 0..5 {
        repository.write("tracked.txt", &format!("revision {index}\n"));
        commits.push(repository.commit(&format!("commit {index}")));
    }
    let mut newest_first = commits.clone();
    newest_first.reverse();

    let first_page = snapshot(&repository.path, false, 2).unwrap();
    assert_eq!(oids(&first_page.history), newest_first[0..2]);
    assert!(first_page.has_more);

    // `main` moves on and a new branch points at the new tip.
    repository.write("tracked.txt", "revision 5\n");
    let new_tip = repository.commit("commit 5");
    repository.git(&["checkout", "-b", "after", "main"]);

    let second_page = history(&first_page.root, &first_page.tips, false, 2, 2).unwrap();
    assert_eq!(oids(&second_page.rows), newest_first[2..4]);
    assert!(second_page.has_more);
    let last_page = history(&first_page.root, &first_page.tips, false, 4, 2).unwrap();
    assert_eq!(oids(&last_page.rows), newest_first[4..]);
    assert!(!last_page.has_more);
    for page in [&second_page, &last_page] {
        assert!(page.rows.iter().all(|row| row.oid != new_tip));
    }

    // A fresh load starts from the refs as they are now.
    let fresh = snapshot(&repository.path, false, 10).unwrap();
    assert_eq!(fresh.history.len(), 6);
    assert_eq!(fresh.history[0].oid, new_tip);
    assert_eq!(oids(&fresh.history)[1..], newest_first);
    assert_ne!(fresh.tips, first_page.tips);
    assert!(fresh.tips.contains(&new_tip.0));
}

#[test]
fn history_walks_only_the_branches_it_is_given() {
    let (repository, base, feature, main, merge) = merged_worktree();
    let everything = tips(&refs(&repository.path).unwrap());
    assert_eq!(everything, [merge.0.as_str(), feature.0.as_str()]);

    let all = history(&repository.path, &everything, false, 0, 50).unwrap();
    assert_eq!(all.rows.len(), 4);

    let side = history(
        &repository.path,
        &["refs/heads/feature".into()],
        false,
        0,
        50,
    )
    .unwrap();
    assert_eq!(oids(&side.rows), [feature.clone(), base.clone()]);

    // An object id names the same start as its ref.
    let by_id = history(
        &repository.path,
        std::slice::from_ref(&merge.0),
        false,
        0,
        50,
    )
    .unwrap();
    assert_eq!(all.rows, by_id.rows);
    assert!(side.rows.iter().all(|row| row.oid != main));
}

#[test]
fn history_first_parent_hides_the_merged_side_branch() {
    let (repository, base, feature, main, merge) = merged_worktree();
    let main_only = ["refs/heads/main".to_string()];

    let merged = history(&repository.path, &main_only, false, 0, 50).unwrap();
    assert_eq!(merged.rows.len(), 4);
    assert!(merged.rows.iter().any(|row| row.oid == feature));

    let straight = history(&repository.path, &main_only, true, 0, 50).unwrap();
    assert_eq!(
        oids(&straight.rows),
        [merge.clone(), main.clone(), base.clone()]
    );
    // First-parent narrows the walk, not the parents a merge reports.
    assert_eq!(straight.rows[0].parents, vec![main, feature]);
}

#[test]
fn snapshot_first_parent_applies_to_the_chain_walked_from_every_ref() {
    let (repository, base, feature, main, merge) = merged_worktree();

    // A branch that still exists is a starting point of its own, so the mode
    // keeps its commits.
    let kept = snapshot(&repository.path, true, 50).unwrap();
    assert_eq!(kept.history.len(), 4);
    assert!(kept.history.iter().any(|row| row.oid == feature));

    // Once the branch is deleted only the merge's second parent reaches the
    // feature commit, which first-parent then leaves out.
    repository.git(&["branch", "-d", "feature"]);
    let merged = snapshot(&repository.path, false, 50).unwrap();
    assert_eq!(merged.history.len(), 4);

    let straight = snapshot(&repository.path, true, 50).unwrap();
    assert_eq!(
        oids(&straight.history),
        [merge.clone(), main.clone(), base.clone()]
    );
    // The mode narrows the walk only: the merge still reports both parents,
    // and the starting points and refs are read the same way.
    assert_eq!(straight.history[0].parents, vec![main, feature]);
    assert_eq!(straight.tips, merged.tips);
    assert_eq!(straight.branches, merged.branches);
    assert!(!straight.has_more);
}

#[test]
fn history_rejects_starting_points_that_are_not_revisions() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    repository.commit("initial");

    for invalid in [
        "main",
        "",
        "HEAD",
        "--all",
        "refs/heads/main^",
        "refs/heads/main..refs/heads/other",
        "refs/heads/main^{tree}",
        "refs/heads/ma in",
        "0123456789abcdef0123456789abcdef012345",
    ] {
        let tips = [invalid.to_string()];
        let failure = history(&repository.path, &tips, false, 0, 10).unwrap_err();
        assert!(
            failure.stderr.contains("no revision was run"),
            "{invalid:?}: {}",
            failure.stderr
        );
        let failure = scoped_snapshot(&repository.path, &tips, false, 10).unwrap_err();
        assert!(
            failure.stderr.contains("no revision was run"),
            "{invalid:?}: {}",
            failure.stderr
        );
    }

    let too_many = vec!["refs/heads/main".to_string(); MAX_TIPS + 1];
    let failure = history(&repository.path, &too_many, false, 0, 10).unwrap_err();
    assert!(failure.stderr.contains("no revision was run"));
    assert!(failure.stderr.contains(&MAX_TIPS.to_string()));

    // The limit itself passes, and a list far larger than a pipe buffer is
    // written without blocking the call.
    let allowed = vec!["refs/heads/main".to_string(); MAX_TIPS];
    let page = history(&repository.path, &allowed, false, 0, 10).unwrap();
    assert_eq!(page.rows.len(), 1);

    // A well-formed id that names nothing is Git's to report.
    let missing = ["0123456789abcdef0123456789abcdef01234567".to_string()];
    let failure = history(&repository.path, &missing, false, 0, 10).unwrap_err();
    assert!(failure.command.starts_with("git log --stdin"));
    assert!(!failure.stderr.is_empty());
}

#[test]
fn snapshot_leaves_notes_out_of_the_history_but_lists_the_stash() {
    let (repository, _base, _feature, _main, _merge) = merged_worktree();
    repository.git(&["notes", "add", "-m", "a note", "HEAD"]);
    let note = CommitHash(repository.git(&["rev-parse", "refs/notes/commits"]));
    repository.write("main.txt", "changed\n");
    repository.git(&["stash"]);
    let stash = CommitHash(repository.git(&["rev-parse", "refs/stash"]));

    let snapshot = snapshot(&repository.path, false, 50).unwrap();

    let history = oids(&snapshot.history);
    assert!(history.contains(&stash));
    assert!(!history.contains(&note));
    // The four commits of the merge plus the stash and its index commit.
    assert_eq!(history.len(), 6);
    assert!(snapshot.changes.is_empty());
    assert!(snapshot.tips.contains(&stash.0));
    assert!(!snapshot.tips.contains(&note.0));
}

#[test]
fn scoped_snapshot_without_tips_loads_the_state_but_no_history() {
    let (repository, base, feature, _main, _merge) = merged_worktree();
    repository.write("untracked.txt", "new\n");

    let scoped = scoped_snapshot(&repository.path, &[], false, 10).unwrap();
    assert!(scoped.history.is_empty());
    assert!(!scoped.has_more);
    assert!(scoped.tips.is_empty());
    assert_eq!(scoped.branch.as_deref(), Some("main"));
    assert!(scoped.head.is_some());
    assert_eq!(scoped.branches.len(), 2);
    assert!(scoped.tags.is_empty());
    assert_eq!(scoped.changes, status(&scoped.root).unwrap());
    assert_eq!(scoped.changes.len(), 1);

    let chosen = vec!["refs/heads/feature".to_string()];
    let scoped = scoped_snapshot(&repository.path, &chosen, false, 10).unwrap();
    assert_eq!(scoped.tips, chosen);
    assert_eq!(oids(&scoped.history), [feature, base]);
    assert!(!scoped.has_more);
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
    let snapshot = snapshot(&repository.path, false, 10).unwrap();

    let detail = details(&snapshot.root, &tip, 0).unwrap();

    assert_eq!(detail.message, "subject\n\nbody line");
    assert!(detail.files.is_empty());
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

    let detail = details(&repository.path, &tip, 0).unwrap();

    assert_eq!(detail.message, "subject\n\nbody line  ");
}

#[test]
fn details_switches_the_file_list_to_the_second_parent_of_a_merge() {
    let (repository, _base, feature, main, merge) = merged_worktree();

    let first_parent = details(&repository.path, &merge, 0).unwrap();
    assert_eq!(first_parent.parents, vec![main.clone(), feature.clone()]);
    assert_eq!(first_parent.parent, 0);
    assert_eq!(first_parent.files, [added("feature.txt")]);

    // Read against the branch the merge closed, the same commit lists what
    // main had and that branch did not.
    let second_parent = details(&repository.path, &merge, 1).unwrap();
    assert_eq!(second_parent.parent, 1);
    assert_eq!(second_parent.files, [added("main.txt")]);

    // A parent past the last one means the last parent there is.
    let clamped = details(&repository.path, &merge, 9).unwrap();
    assert_eq!(clamped.parent, 1);
    assert_eq!(clamped.message, "merge feature");
    assert_eq!(clamped.files, second_parent.files);
}

#[test]
fn details_reports_renames_and_root_files() {
    let repository = Repo::worktree();
    repository.write("gone.txt", "gone\n");
    repository.write("kept.txt", "kept\n");
    repository.write("moved.txt", "moved\n");
    let root = repository.commit("root");

    // A root commit is compared with an empty tree, so it added everything.
    let root_detail = details(&repository.path, &root, 0).unwrap();
    assert_eq!(root_detail.parent, 0);
    assert!(root_detail.parents.is_empty());
    assert_eq!(
        root_detail.files,
        [added("gone.txt"), added("kept.txt"), added("moved.txt"),]
    );

    repository.git(&["mv", "moved.txt", "renamed.txt"]);
    repository.write("kept.txt", "kept\nchanged\n");
    fs::remove_file(repository.path.join("gone.txt")).unwrap();
    let change = repository.commit("rename, modify and delete");

    let detail = details(&repository.path, &change, 0).unwrap();
    assert_eq!(detail.parents, vec![root.clone()]);
    assert_eq!(
        detail.files,
        [
            deleted("gone.txt"),
            modified("kept.txt"),
            renamed("moved.txt", "renamed.txt"),
        ]
    );
    let letters: Vec<char> = detail.files.iter().map(|file| file.kind.letter()).collect();
    assert_eq!(letters, ['D', 'M', 'R']);
}

#[test]
fn details_need_no_ref_to_point_at_the_commit() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let undecorated = repository.commit("first");
    repository.git(&["checkout", "--detach", "HEAD"]);
    repository.write("tracked.txt", "two\n");
    let tip = repository.commit("second");
    // The branch was the only ref that named the first commit.
    repository.git(&["branch", "-d", "main"]);

    let snapshot = snapshot(&repository.path, false, 10).unwrap();
    assert!(row(&snapshot, &undecorated).decorations.is_empty());
    assert!(row(&snapshot, &tip).decorations.contains("HEAD"));

    let detail = details(&snapshot.root, &undecorated, 0).unwrap();
    assert_eq!(detail.message, "first");
    assert!(detail.parents.is_empty());
    assert_eq!(detail.files, [added("tracked.txt")]);
}

#[test]
fn compare_lists_files_between_two_commits_in_either_direction() {
    let repository = Repo::worktree();
    repository.write("kept.txt", "one\n");
    repository.write("removed.txt", "gone\n");
    let first = repository.commit("first");
    repository.write("between.txt", "between\n");
    repository.commit("second");
    repository.write("kept.txt", "one\ntwo\n");
    fs::remove_file(repository.path.join("removed.txt")).unwrap();
    repository.write("third.txt", "third\n");
    let third = repository.commit("third");

    // The commit in between is not part of the comparison.
    let forward = compare(
        &repository.path,
        &DiffEnd::Commit(first.clone()),
        &DiffEnd::Commit(third.clone()),
    )
    .unwrap();
    assert_eq!(forward.base, DiffEnd::Commit(first.clone()));
    assert_eq!(forward.target, DiffEnd::Commit(third.clone()));
    assert_eq!(
        forward.files,
        [
            added("between.txt"),
            modified("kept.txt"),
            deleted("removed.txt"),
            added("third.txt"),
        ]
    );

    let backward = compare(
        &repository.path,
        &DiffEnd::Commit(third.clone()),
        &DiffEnd::Commit(first.clone()),
    )
    .unwrap();
    assert_eq!(
        backward.files,
        [
            deleted("between.txt"),
            modified("kept.txt"),
            added("removed.txt"),
            deleted("third.txt"),
        ]
    );
    assert_eq!(paths(&backward.files), paths(&forward.files));
}

#[test]
fn compare_matches_an_empty_tree_against_a_root_commit() {
    let repository = Repo::worktree();
    repository.write("nested/one.txt", "one\n");
    repository.write("two.txt", "two\n");
    let root = repository.commit("root");

    let comparison = compare(
        &repository.path,
        &DiffEnd::EmptyTree,
        &DiffEnd::Commit(root.clone()),
    )
    .unwrap();

    assert_eq!(comparison.base, DiffEnd::EmptyTree);
    assert_eq!(
        comparison.files,
        [added("nested/one.txt"), added("two.txt")]
    );
    assert_eq!(
        comparison.files,
        details(&repository.path, &root, 0).unwrap().files
    );
}

#[test]
fn compare_reads_the_index_and_the_worktree() {
    let repository = Repo::worktree();
    repository.write("staged.txt", "one\n");
    repository.write("unstaged.txt", "one\n");
    let head = repository.commit("root");

    repository.write("staged.txt", "one\ntwo\n");
    repository.git(&["add", "staged.txt"]);
    repository.write("unstaged.txt", "one\ntwo\n");
    // A file neither the index nor a commit holds is part of no diff at all;
    // only the working-tree changes of a snapshot list it.
    repository.write("untracked.txt", "new\n");

    let staged = compare(
        &repository.path,
        &DiffEnd::Commit(head.clone()),
        &DiffEnd::Index,
    )
    .unwrap();
    assert_eq!(staged.files, [modified("staged.txt")]);

    let on_disk = compare(
        &repository.path,
        &DiffEnd::Commit(head.clone()),
        &DiffEnd::Worktree,
    )
    .unwrap();
    assert_eq!(
        on_disk.files,
        [modified("staged.txt"), modified("unstaged.txt")]
    );
    assert!(!paths(&on_disk.files).contains(&"untracked.txt"));

    let unstaged = compare(&repository.path, &DiffEnd::Index, &DiffEnd::Worktree).unwrap();
    assert_eq!(unstaged.files, [modified("unstaged.txt")]);
}

#[test]
fn compare_reads_a_stash_entry() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let head = repository.commit("root");
    repository.write("tracked.txt", "one\ntwo\n");
    repository.git(&["stash", "push", "-m", "work in progress"]);
    let stash = CommitHash(repository.git(&["rev-parse", "refs/stash"]));
    assert_eq!(refs(&repository.path).unwrap().stash, Some(stash.clone()));

    let stashed = compare(
        &repository.path,
        &DiffEnd::Commit(head.clone()),
        &DiffEnd::Stash(0),
    )
    .unwrap();
    assert_eq!(stashed.target, DiffEnd::Stash(0));
    assert_eq!(stashed.files, [modified("tracked.txt")]);

    // An entry the stash list does not have is Git's to report, so the failure
    // names the revision that was actually run.
    let missing = compare(
        &repository.path,
        &DiffEnd::Commit(head.clone()),
        &DiffEnd::Stash(3),
    )
    .unwrap_err();
    assert!(missing.command.starts_with("git diff --name-status"));
    assert!(missing.command.contains("refs/stash@{3}"));
    assert!(missing.stderr.contains("refs/stash"));
    assert!(!missing.abort_attempted);
}

#[test]
fn compare_refuses_a_worktree_base_and_index_against_index() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    let head = repository.commit("root");

    let worktree_base = compare(
        &repository.path,
        &DiffEnd::Worktree,
        &DiffEnd::Commit(head.clone()),
    )
    .unwrap_err();
    assert_eq!(
        worktree_base.command,
        "git diff --name-status <base> <target>"
    );
    assert!(worktree_base.stderr.contains("Worktree"));
    assert!(worktree_base.stderr.contains("cannot be the left end"));

    let index_against_index =
        compare(&repository.path, &DiffEnd::Index, &DiffEnd::Index).unwrap_err();
    assert_eq!(
        index_against_index.command,
        "git diff --name-status <base> <target>"
    );
    assert!(index_against_index.stderr.contains("Index"));
    assert!(
        index_against_index
            .stderr
            .contains("cannot be the left end")
    );
    assert!(!index_against_index.abort_attempted);
}

#[test]
fn details_rejects_object_ids_that_are_not_full_hex() {
    let repository = Repo::worktree();
    repository.write("tracked.txt", "one\n");
    repository.commit("initial");
    let snapshot = snapshot(&repository.path, false, 10).unwrap();

    for invalid in [
        "",
        "abc1234",
        "HEAD",
        "--all",
        "z23456789012345678901234567890123456789",
    ] {
        assert!(
            details(&snapshot.root, &CommitHash(invalid.into()), 0).is_err(),
            "unexpectedly accepted {invalid:?}"
        );
    }

    let missing = CommitHash("0123456789abcdef0123456789abcdef01234567".into());
    assert!(details(&snapshot.root, &missing, 0).is_err());
}

#[test]
fn snapshot_rejects_paths_without_a_worktree() {
    let plain = tempfile::tempdir().unwrap();
    let failure = snapshot(plain.path(), false, 10).unwrap_err();
    assert!(!failure.command.is_empty());
    assert!(!failure.stderr.is_empty());
    assert!(snapshot(&plain.path().join("missing"), false, 10).is_err());

    let bare = Repo::init(&["init", "--bare"], "repo");
    assert!(snapshot(&bare.path, false, 10).is_err());
}

#[cfg(unix)]
#[test]
fn snapshot_keeps_trailing_bytes_of_the_worktree_root() {
    let repository = Repo::init(&["init", "-b", "main"], "repo ");
    repository.write("tracked.txt", "one\n");
    repository.commit("initial");

    let snapshot = snapshot(&repository.path, false, 10).unwrap();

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

/// The patch of `path` with the default options, as the diff view asks for it.
fn file_patch(root: &Path, base: &DiffEnd, target: &DiffEnd, path: &str) -> PatchText {
    patch(
        root,
        base,
        target,
        &GitPath::from(path),
        &PatchOptions::default(),
    )
    .unwrap()
}

/// The lines of the hunks of `text`, without the header that describes the file
/// and without hunk headers.
fn body(text: &PatchText) -> Vec<&str> {
    text.text
        .lines()
        .skip_while(|line| !line.starts_with("@@"))
        .filter(|line| !line.starts_with("@@"))
        .collect()
}

/// The lines a patch adds or removes, without the context around them.
fn changes(text: &PatchText) -> Vec<&str> {
    body(text)
        .into_iter()
        .filter(|line| line.starts_with(['+', '-']))
        .collect()
}

/// A repository whose `file.txt` says `one`, with that state committed.
fn patched_worktree() -> (Repo, CommitHash) {
    let repository = Repo::worktree();
    repository.write("file.txt", "one\n");
    let base = repository.commit("base");
    (repository, base)
}

#[test]
fn patch_shows_an_added_file_as_whole_lines_of_additions() {
    let (repository, base) = patched_worktree();
    repository.write("added.txt", "one\ntwo\n");
    let tip = repository.commit("added");

    let text = file_patch(
        &repository.path,
        &DiffEnd::Commit(base),
        &DiffEnd::Commit(tip),
        "added.txt",
    );

    assert!(
        text.text
            .starts_with("diff --git a/added.txt b/added.txt\n")
    );
    assert!(text.text.contains("new file mode 100644\n"));
    assert!(!text.binary);
    assert!(!text.truncated);
    assert_eq!(body(&text), ["+one", "+two"]);
    assert_eq!((text.old_size, text.new_size), (None, Some(8)));
}

#[test]
fn patch_shows_the_requested_context_lines() {
    let repository = Repo::worktree();
    let mut contents = String::new();
    for index in 0..12 {
        contents.push_str(&format!("line {index}\n"));
    }
    repository.write("file.txt", &contents);
    let base = repository.commit("twelve lines");
    let mut changed = contents.clone();
    changed.push_str("line 12\n");
    repository.write("file.txt", &changed);
    let path = GitPath::from("file.txt");

    let three = patch(
        &repository.path,
        &DiffEnd::Commit(base.clone()),
        &DiffEnd::Worktree,
        &path,
        &PatchOptions::default(),
    )
    .unwrap();
    assert_eq!(PatchOptions::default().context, PatchContext::Lines(3));
    assert!(three.text.contains("@@ -10,3 +10,4 @@"));
    assert_eq!(body(&three).len(), 4);
    assert_eq!(
        body(&three)
            .iter()
            .filter(|line| line.starts_with(' '))
            .count(),
        3
    );

    let none = patch(
        &repository.path,
        &DiffEnd::Commit(base.clone()),
        &DiffEnd::Worktree,
        &path,
        &PatchOptions {
            context: PatchContext::Lines(0),
            ignore_space: false,
        },
    )
    .unwrap();
    assert_eq!(body(&none), ["+line 12"]);
    assert!(none.text.contains("@@ -12,0 +13 @@"));

    let whole = patch(
        &repository.path,
        &DiffEnd::Commit(base),
        &DiffEnd::Worktree,
        &path,
        &PatchOptions {
            context: PatchContext::WholeFile,
            ignore_space: false,
        },
    )
    .unwrap();
    assert!(whole.text.contains("@@ -1,12 +1,13 @@"));
    // The first line of the file is context, not a change.
    assert_eq!(body(&whole)[0], " line 0");
    assert_eq!(body(&whole)[11], " line 11");
    assert_eq!(body(&whole)[12], "+line 12");
    assert_eq!(changes(&whole), ["+line 12"]);
}

#[test]
fn patch_shows_a_deleted_file_as_whole_lines_of_deletions() {
    let repository = Repo::worktree();
    repository.write("gone.txt", "one\ntwo\n");
    let tip = repository.commit("added a file");
    fs::remove_file(repository.path.join("gone.txt")).unwrap();

    let text = file_patch(
        &repository.path,
        &DiffEnd::Commit(tip),
        &DiffEnd::Worktree,
        "gone.txt",
    );

    assert!(text.text.starts_with("diff --git a/gone.txt b/gone.txt\n"));
    assert!(text.text.contains("deleted file mode 100644\n"));
    assert_eq!(body(&text), ["-one", "-two"]);
    assert_eq!((text.old_size, text.new_size), (Some(8), None));
}

#[test]
fn patch_follows_a_rename_to_the_name_it_came_from() {
    let repository = Repo::worktree();
    let mut before = String::new();
    for index in 0..20 {
        before.push_str(&format!("line {index}\n"));
    }
    let after = before.replace("line 10", "LINE 10");
    repository.write("old.txt", &before);
    let base = repository.commit("base");
    repository.git(&["mv", "old.txt", "new.txt"]);
    repository.write("new.txt", &after);
    let tip = repository.commit("renamed with an edit");

    let text = file_patch(
        &repository.path,
        &DiffEnd::Commit(base.clone()),
        &DiffEnd::Commit(tip.clone()),
        "new.txt",
    );

    assert!(text.text.starts_with("diff --git a/old.txt b/new.txt\n"));
    assert!(text.text.contains("similarity index 94%\n"));
    assert!(
        text.text
            .contains("rename from old.txt\nrename to new.txt\n")
    );
    assert!(!text.text.contains("new file mode"));
    assert_eq!(changes(&text), ["-line 10", "+LINE 10"]);
    assert_eq!(
        (text.old_size, text.new_size),
        (Some(before.len() as u64), Some(after.len() as u64))
    );
    assert_eq!(
        file_sizes(
            &repository.path,
            &DiffEnd::Commit(base),
            &DiffEnd::Commit(tip),
            &GitPath::from("new.txt")
        )
        .unwrap(),
        (Some(before.len() as u64), Some(after.len() as u64))
    );
}

#[test]
fn patch_reports_a_binary_file_without_hunks() {
    let repository = Repo::worktree();
    fs::write(repository.path.join("blob.bin"), [0u8, 1, 2, 3, 4, 5, 6, 7]).unwrap();
    let base = repository.commit("base");
    fs::write(repository.path.join("blob.bin"), [7u8, 6, 5, 4, 3, 2, 1, 0]).unwrap();

    let text = file_patch(
        &repository.path,
        &DiffEnd::Commit(base),
        &DiffEnd::Worktree,
        "blob.bin",
    );

    assert!(text.binary);
    assert!(!text.text.is_empty());
    assert!(
        text.text
            .contains("Binary files a/blob.bin and b/blob.bin differ")
    );
    assert!(body(&text).is_empty());
    assert_eq!((text.old_size, text.new_size), (Some(8), Some(8)));
}

#[test]
fn patch_leaves_whitespace_changes_out_when_asked() {
    let (repository, base) = patched_worktree();
    repository.write("file.txt", "one  \n");
    let path = GitPath::from("file.txt");
    let mut options = PatchOptions::default();

    let plain = patch(
        &repository.path,
        &DiffEnd::Commit(base.clone()),
        &DiffEnd::Worktree,
        &path,
        &options,
    )
    .unwrap();
    assert_eq!(body(&plain), ["-one", "+one  "]);

    options.ignore_space = true;
    let ignored = patch(
        &repository.path,
        &DiffEnd::Commit(base),
        &DiffEnd::Worktree,
        &path,
        &options,
    )
    .unwrap();
    assert_eq!(ignored.text, "");
    assert!(!ignored.binary);
    assert!(!ignored.truncated);
    assert_eq!((ignored.old_size, ignored.new_size), (Some(4), Some(6)));
}

#[cfg(unix)]
#[test]
fn patch_reports_a_mode_change_without_hunks() {
    let (repository, base) = patched_worktree();
    repository.git(&["config", "core.fileMode", "true"]);
    repository.git(&["update-index", "--chmod=+x", "file.txt"]);

    let text = file_patch(
        &repository.path,
        &DiffEnd::Commit(base),
        &DiffEnd::Index,
        "file.txt",
    );

    assert!(text.text.contains("old mode 100644\n"));
    assert!(text.text.contains("new mode 100755\n"));
    assert!(body(&text).is_empty());
    assert_eq!((text.old_size, text.new_size), (Some(4), Some(4)));
}

#[test]
fn patch_reads_the_staged_and_the_unstaged_part_of_one_file() {
    let (repository, base) = patched_worktree();
    let staged = "one\ntwo\n";
    let unstaged = "one\ntwo\nthree\n";
    repository.write("file.txt", staged);
    repository.git(&["add", "file.txt"]);
    repository.write("file.txt", unstaged);
    let path = GitPath::from("file.txt");

    let index_to_worktree = file_patch(
        &repository.path,
        &DiffEnd::Index,
        &DiffEnd::Worktree,
        "file.txt",
    );
    assert_eq!(changes(&index_to_worktree), ["+three"]);

    let commit_to_index = file_patch(
        &repository.path,
        &DiffEnd::Commit(base.clone()),
        &DiffEnd::Index,
        "file.txt",
    );
    assert_eq!(changes(&commit_to_index), ["+two"]);

    let commit_to_worktree = file_patch(
        &repository.path,
        &DiffEnd::Commit(base),
        &DiffEnd::Worktree,
        "file.txt",
    );
    assert_eq!(changes(&commit_to_worktree), ["+two", "+three"]);
    assert_eq!(
        file_sizes(&repository.path, &DiffEnd::Index, &DiffEnd::Worktree, &path).unwrap(),
        (Some(staged.len() as u64), Some(unstaged.len() as u64))
    );

    // The working tree is only ever the right end of a comparison.
    for target in [DiffEnd::Index, DiffEnd::Worktree] {
        let failure = patch(
            &repository.path,
            &DiffEnd::Worktree,
            &target,
            &path,
            &PatchOptions::default(),
        )
        .unwrap_err();
        assert_eq!(
            failure.command,
            "git diff --unified=<context> <base> <target> -- <path>"
        );
        assert!(failure.stderr.contains("Worktree"));
        assert!(failure.stderr.contains("cannot be the left end"));
        assert!(!failure.abort_attempted);
    }
    let index_against_index = patch(
        &repository.path,
        &DiffEnd::Index,
        &DiffEnd::Index,
        &path,
        &PatchOptions::default(),
    )
    .unwrap_err();
    assert!(
        index_against_index
            .stderr
            .contains("cannot be the left end")
    );
}

#[test]
fn patch_reads_a_root_commit_and_a_stash_entry() {
    let (repository, root) = patched_worktree();
    let path = GitPath::from("file.txt");

    let added = file_patch(
        &repository.path,
        &DiffEnd::EmptyTree,
        &DiffEnd::Commit(root.clone()),
        "file.txt",
    );
    assert!(added.text.contains("new file mode 100644\n"));
    assert_eq!(changes(&added), ["+one"]);
    assert_eq!((added.old_size, added.new_size), (None, Some(4)));

    repository.write("file.txt", "one\ntwo\n");
    repository.git(&["stash", "push", "-m", "work in progress"]);
    let stashed = file_patch(
        &repository.path,
        &DiffEnd::Commit(root),
        &DiffEnd::Stash(0),
        "file.txt",
    );
    assert_eq!(changes(&stashed), ["+two"]);
    assert_eq!((stashed.old_size, stashed.new_size), (Some(4), Some(8)));

    // An entry the stash list does not have is Git's to report.
    let missing = patch(
        &repository.path,
        &DiffEnd::Stash(0),
        &DiffEnd::Stash(3),
        &path,
        &PatchOptions::default(),
    )
    .unwrap_err();
    assert!(missing.command.contains("refs/stash@{3}"));
    assert!(!missing.stderr.is_empty());
}

#[test]
fn patch_takes_the_path_literally() {
    let repository = Repo::worktree();
    repository.write("a[b].txt", "brackets\n");
    repository.write("ab.txt", "no brackets\n");
    repository.write("-x.txt", "leading dash\n");
    let tip = repository.commit("odd names");
    repository.write("a[b].txt", "brackets!\n");
    repository.write("-x.txt", "leading dash!\n");

    let brackets = file_patch(
        &repository.path,
        &DiffEnd::Commit(tip.clone()),
        &DiffEnd::Worktree,
        "a[b].txt",
    );
    assert!(
        brackets
            .text
            .starts_with("diff --git a/a[b].txt b/a[b].txt\n")
    );
    // `a[b].txt` as a pattern would also have matched `ab.txt`.
    assert!(!brackets.text.contains("ab.txt"));
    assert_eq!(body(&brackets), ["-brackets", "+brackets!"]);

    let dash = file_patch(
        &repository.path,
        &DiffEnd::Commit(tip.clone()),
        &DiffEnd::Worktree,
        "-x.txt",
    );
    assert!(dash.text.starts_with("diff --git a/-x.txt b/-x.txt\n"));
    assert_eq!(body(&dash), ["-leading dash", "+leading dash!"]);

    // A path that differs nowhere is no error, and has no size on either end.
    let missing = file_patch(
        &repository.path,
        &DiffEnd::Commit(tip.clone()),
        &DiffEnd::Worktree,
        "no-such.txt",
    );
    assert_eq!(missing.text, "");
    assert!(!missing.binary);
    assert!(!missing.truncated);
    assert_eq!(
        file_sizes(
            &repository.path,
            &DiffEnd::Commit(tip),
            &DiffEnd::Worktree,
            &GitPath::from("no-such.txt")
        )
        .unwrap(),
        (None, None)
    );
}

#[test]
fn patch_stops_at_the_byte_limit_on_a_line_boundary() {
    let repository = Repo::worktree();
    let line = "0123456789abcdef".repeat(8);
    let mut contents = String::new();
    for index in 0..20 {
        contents.push_str(&format!("{line} {index}\n"));
    }
    repository.write("file.txt", &contents);
    let base = repository.commit("long lines");
    let mut longer = contents.clone();
    longer.push_str(&format!("{line} 20\n"));
    repository.write("file.txt", &longer);
    let path = GitPath::from("file.txt");
    let options = PatchOptions::default();

    let full = patch(
        &repository.path,
        &DiffEnd::Commit(base.clone()),
        &DiffEnd::Worktree,
        &path,
        &options,
    )
    .unwrap();
    assert!(!full.truncated);
    assert!(!full.text.is_empty());

    let cut = patch_with_limit(
        &repository.path,
        &DiffEnd::Commit(base.clone()),
        &DiffEnd::Worktree,
        &path,
        &options,
        64,
    )
    .unwrap();
    assert!(cut.truncated);
    assert!(cut.text.len() < full.text.len());
    assert!(cut.text.ends_with('\n'), "{}", cut.text);
    assert!(full.text.starts_with(&cut.text));
    assert_eq!(cut.binary, full.binary);

    // Git was stopped and reaped, so the repository answers the next call.
    let again = patch(
        &repository.path,
        &DiffEnd::Commit(base),
        &DiffEnd::Worktree,
        &path,
        &options,
    )
    .unwrap();
    assert_eq!(again, full);
}

#[cfg(unix)]
#[test]
fn patch_never_runs_a_configured_diff_program() {
    use std::os::unix::fs::PermissionsExt;

    let (repository, base) = patched_worktree();
    let marker = repository.path.join("diff-program-ran");
    let script = repository.path.join("diff-program.sh");
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();
    repository.git(&["config", "diff.external", script.to_str().unwrap()]);
    repository.write("file.txt", "one\ntwo\n");

    let external = file_patch(
        &repository.path,
        &DiffEnd::Commit(base.clone()),
        &DiffEnd::Worktree,
        "file.txt",
    );
    assert_eq!(changes(&external), ["+two"]);
    assert!(!marker.exists(), "the configured external diff ran");

    // A textconv driver is another program repository configuration names.
    repository.git(&["config", "--unset", "diff.external"]);
    repository.git(&["config", "diff.up.textconv", script.to_str().unwrap()]);
    repository.write(".gitattributes", "*.txt diff=up\n");
    let textconv = file_patch(
        &repository.path,
        &DiffEnd::Commit(base),
        &DiffEnd::Worktree,
        "file.txt",
    );
    assert_eq!(changes(&textconv), ["+two"]);
    assert!(!marker.exists(), "the configured textconv ran");
}

#[test]
fn patch_keeps_the_carriage_returns_of_a_file() {
    let repository = Repo::worktree();
    repository.write("file.txt", "one\r\ntwo\r\n");
    let base = repository.commit("base");
    repository.write("file.txt", "one\r\nTWO\r\n");

    let text = file_patch(
        &repository.path,
        &DiffEnd::Commit(base),
        &DiffEnd::Worktree,
        "file.txt",
    );

    // Every line keeps the byte Git read, so the patch still says `\r\n`.
    assert!(
        text.text.contains("\n one\r\n-two\r\n+TWO\r\n"),
        "{}",
        text.text
    );
    assert!(!text.text.contains("-two\n"));
    assert_eq!((text.old_size, text.new_size), (Some(10), Some(10)));
}

/// The patch of an untracked file, as the diff view shows it when Git's own
/// diff has nothing for the path.
fn untracked_file_patch(root: &Path, path: &str) -> PatchText {
    untracked(root, &GitPath::from(path)).unwrap()
}

#[test]
fn untracked_shows_a_whole_file_as_additions() {
    let repository = Repo::worktree();
    repository.write("added.txt", "one\ntwo\nthree\n");
    let path = GitPath::from("added.txt");

    // Git's diff prints nothing for a path that is not in the index, which is
    // why the patch is synthesized from the working tree.
    let from_git = patch(
        &repository.path,
        &DiffEnd::Index,
        &DiffEnd::Worktree,
        &path,
        &PatchOptions::default(),
    )
    .unwrap();
    assert_eq!(from_git.text, "");

    let text = untracked(&repository.path, &path).unwrap();
    assert!(
        text.text
            .starts_with("diff --git a/added.txt b/added.txt\n")
    );
    assert!(text.text.contains("new file mode 100644\n"));
    assert!(text.text.contains("index 0000000..0000000\n"));
    assert!(text.text.contains("--- /dev/null\n+++ b/added.txt\n"));
    assert!(text.text.contains("@@ -0,0 +1,3 @@\n+one\n+two\n+three\n"));
    assert!(!text.binary);
    assert!(!text.truncated);
    assert_eq!((text.old_size, text.new_size), (None, Some(14)));

    let parsed = parse_file_patch(&text.text).expect("a patch");
    assert_eq!(parsed.header.old_path, None);
    assert_eq!(parsed.header.new_path, "added.txt");
    assert_eq!(parsed.header.new_mode, Some(0o100644));
    assert_eq!(parsed.hunks.len(), 1);
    let hunk = &parsed.hunks[0];
    assert_eq!(
        (
            hunk.old_start,
            hunk.old_count,
            hunk.new_start,
            hunk.new_count
        ),
        (0, 0, 1, 3)
    );
    assert!(
        hunk.lines
            .iter()
            .all(|line| line.kind == DiffLineKind::Addition)
    );
    assert_eq!(hunk.lines.len(), 3);
}

#[test]
fn untracked_marks_a_last_line_without_a_newline() {
    let repository = Repo::worktree();
    repository.write("tail.txt", "one\ntwo");

    let text = untracked_file_patch(&repository.path, "tail.txt");

    assert!(
        text.text
            .contains("@@ -0,0 +1,2 @@\n+one\n+two\n\\ No newline at end of file\n")
    );
    assert!(!text.truncated);
    assert_eq!(text.new_size, Some(7));

    let parsed = parse_file_patch(&text.text).expect("a patch");
    assert!(parsed.no_newline.new);
    assert!(!parsed.no_newline.old);
    assert_eq!(parsed.hunks[0].lines.len(), 2);
}

#[test]
fn untracked_reports_a_binary_file_without_hunks() {
    let repository = Repo::worktree();
    fs::write(repository.path.join("blob.bin"), [0u8, 1, 2, 3, 4, 5, 6, 7]).unwrap();

    let text = untracked_file_patch(&repository.path, "blob.bin");

    assert!(text.binary);
    assert!(
        text.text
            .contains("Binary files /dev/null and b/blob.bin differ\n")
    );
    assert!(!text.text.contains("--- /dev/null"));
    assert!(body(&text).is_empty());
    assert_eq!(text.new_size, Some(8));

    let parsed = parse_file_patch(&text.text).expect("a patch");
    assert!(parsed.header.binary);
    assert!(parsed.hunks.is_empty());
    assert_eq!(parsed.header.new_path, "blob.bin");
}

#[test]
fn untracked_applies_gits_binary_rule_to_the_first_8000_bytes() {
    let repository = Repo::worktree();
    let mut late = vec![b'a'; 8000];
    late.push(0);
    late.push(b'\n');
    fs::write(repository.path.join("late-nul.txt"), &late).unwrap();
    let mut early = vec![b'a'; 7999];
    early.push(0);
    fs::write(repository.path.join("early-nul.txt"), &early).unwrap();

    let late_text = untracked_file_patch(&repository.path, "late-nul.txt");
    assert!(!late_text.binary);
    assert!(late_text.text.contains("@@ -0,0 +1 @@"));

    let early_text = untracked_file_patch(&repository.path, "early-nul.txt");
    assert!(early_text.binary);
    assert!(
        early_text
            .text
            .contains("Binary files /dev/null and b/early-nul.txt differ")
    );
}

#[test]
fn untracked_stops_at_the_byte_limit_on_a_line_boundary() {
    let repository = Repo::worktree();
    let mut contents = String::new();
    for index in 0..20 {
        contents.push_str(&format!("line {index:02}\n"));
    }
    repository.write("file.txt", &contents);

    let full = untracked(&repository.path, &GitPath::from("file.txt")).unwrap();
    assert!(!full.truncated);
    assert!(full.text.contains("@@ -0,0 +1,20 @@"));

    let cut = untracked_patch(&repository.path, &GitPath::from("file.txt"), 150).unwrap();
    assert!(cut.truncated);
    assert!(cut.text.len() < full.text.len());
    assert!(cut.text.ends_with('\n'), "{}", cut.text);
    // The header is a prefix of the full patch, and the lines it kept are the
    // first ones of it; only the hunk header differs, because it names the
    // lines that were actually emitted.
    let hunk = full.text.find("@@ -").unwrap();
    assert!(cut.text.starts_with(&full.text[..hunk]));
    let cut_body = body(&cut);
    assert_eq!(cut_body, &body(&full)[..cut_body.len()]);

    let parsed = parse_file_patch(&cut.text).expect("a cut patch");
    assert_eq!(parsed.hunks.len(), 1);
    let emitted = parsed.hunks[0]
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Addition)
        .count();
    // The hunk header still names exactly the lines that follow it.
    assert_eq!(parsed.hunks[0].new_count, emitted as u32);
    assert_eq!(emitted, 3);
    assert!(cut.text.contains("@@ -0,0 +1,3 @@"));
    assert!(!cut.text.contains("line 03"));
}

#[test]
fn untracked_keeps_the_carriage_returns_of_a_file() {
    let repository = Repo::worktree();
    repository.write("crlf.txt", "one\r\ntwo\r\n");

    let text = untracked_file_patch(&repository.path, "crlf.txt");

    assert!(
        text.text.contains("@@ -0,0 +1,2 @@\n+one\r\n+two\r\n"),
        "{}",
        text.text
    );

    let parsed = parse_file_patch(&text.text).expect("a patch");
    let texts: Vec<&str> = parsed.hunks[0]
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(texts, ["one\r", "two\r"]);
}

#[test]
fn untracked_replaces_bytes_that_are_not_utf8() {
    let repository = Repo::worktree();
    fs::write(repository.path.join("latin1.txt"), b"caf\xe9 menu\n").unwrap();

    let text = untracked_file_patch(&repository.path, "latin1.txt");

    assert!(text.text.contains("+caf\u{FFFD} menu\n"), "{}", text.text);
    assert_eq!(text.new_size, Some(10));

    let parsed = parse_file_patch(&text.text).expect("a patch");
    assert_eq!(parsed.hunks[0].lines[0].text, "caf\u{FFFD} menu");
}

#[cfg(unix)]
#[test]
fn untracked_reports_the_executable_mode() {
    use std::os::unix::fs::PermissionsExt;

    let repository = Repo::worktree();
    repository.write("run.sh", "#!/bin/sh\n");
    let script = repository.path.join("run.sh");
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();

    let text = untracked_file_patch(&repository.path, "run.sh");

    assert!(text.text.contains("new file mode 100755\n"));
    assert!(!text.truncated);

    let parsed = parse_file_patch(&text.text).expect("a patch");
    assert_eq!(parsed.header.new_mode, Some(0o100755));
    assert_eq!(parsed.hunks[0].lines[0].text, "#!/bin/sh");
}

#[cfg(unix)]
#[test]
fn untracked_shows_a_symlink_as_the_path_it_names() {
    let repository = Repo::worktree();
    repository.write("target.txt", "TARGET\n");
    std::os::unix::fs::symlink("target.txt", repository.path.join("link")).unwrap();

    let text = untracked_file_patch(&repository.path, "link");

    // The content is the path the link names, not the file behind it.
    assert!(text.text.contains("new file mode 120000\n"));
    assert!(
        text.text
            .contains("@@ -0,0 +1 @@\n+target.txt\n\\ No newline at end of file\n")
    );
    assert_eq!(text.new_size, Some(10));

    let parsed = parse_file_patch(&text.text).expect("a patch");
    assert_eq!(parsed.header.new_mode, Some(0o120000));
    assert!(parsed.no_newline.new);
    assert!(!parsed.no_newline.old);
    assert_eq!(parsed.hunks[0].lines[0].text, "target.txt");
}

#[test]
fn untracked_shows_an_empty_file_without_hunks() {
    let repository = Repo::worktree();
    repository.write("empty.txt", "");

    let text = untracked_file_patch(&repository.path, "empty.txt");

    assert_eq!(
        text.text,
        "diff --git a/empty.txt b/empty.txt\nnew file mode 100644\nindex 0000000..0000000\n"
    );
    assert!(!text.binary);
    assert!(!text.truncated);
    assert_eq!(text.new_size, Some(0));

    let parsed = parse_file_patch(&text.text).expect("a patch");
    assert!(parsed.hunks.is_empty());
    assert_eq!(parsed.header.new_path, "empty.txt");
}

#[test]
fn untracked_fails_for_a_missing_file() {
    let repository = Repo::worktree();

    let failure = untracked(&repository.path, &GitPath::from("no-such.txt")).unwrap_err();

    assert!(
        failure.command.contains("no-such.txt"),
        "{}",
        failure.command
    );
    assert!(!failure.stderr.is_empty());
}

#[test]
fn untracked_refuses_a_path_outside_the_worktree() {
    let repository = Repo::worktree();

    for path in ["../outside.txt", "sub/../../outside.txt", "/etc/passwd"] {
        let failure = untracked(&repository.path, &GitPath::from(path)).unwrap_err();
        assert!(
            failure.stderr.contains("worktree"),
            "{path}: {}",
            failure.stderr
        );
    }
}

#[test]
fn untracked_carries_a_path_with_spaces_and_cjk() {
    let repository = Repo::worktree();
    repository.write("新 目录/文件 名.txt", "内容\n");

    let text = untracked_file_patch(&repository.path, "新 目录/文件 名.txt");

    assert!(
        text.text
            .contains("diff --git a/新 目录/文件 名.txt b/新 目录/文件 名.txt\n")
    );
    assert!(text.text.contains("+++ b/新 目录/文件 名.txt\n"));
    assert!(text.text.contains("@@ -0,0 +1 @@\n+内容\n"));
    assert_eq!(text.new_size, Some(7));

    let parsed = parse_file_patch(&text.text).expect("a patch");
    assert_eq!(parsed.header.new_path, "新 目录/文件 名.txt");
    assert_eq!(parsed.hunks[0].lines[0].text, "内容");
}
