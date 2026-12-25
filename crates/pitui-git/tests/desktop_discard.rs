//! Integration tests for discarding whole files and restoring them from a
//! commit: the bytes each of them writes, the backup each of them keeps of the
//! bytes it destroys, and the refusals that come before anything is written —
//! all against throwaway repositories.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::discard::{
    DiscardRequest, RestoreRequest, RestoreTarget, discard, restore,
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

/// A throwaway directory, with an empty Git configuration of its own so nothing
/// from the host (signing, hooks, line endings, ignore files, identity) reaches
/// the tests.
struct Fixture {
    temp: TempDir,
    config: PathBuf,
    ignores: PathBuf,
}

impl Fixture {
    fn empty() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let ignores = temp.path().join("gitignore");
        fs::write(&ignores, "").unwrap();
        Self {
            temp,
            config,
            ignores,
        }
    }

    /// The directory everything of this fixture lives in.
    fn path(&self) -> &Path {
        self.temp.path()
    }

    /// The Git process of the fixture: an empty configuration of its own, and no
    /// repository or identity of the caller's environment.
    fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .current_dir(directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_TERMINAL_PROMPT", "0");
        for name in INHERITED_REPO_ENV {
            command.env_remove(name);
        }
        for name in INHERITED_IDENTITY_ENV {
            command.env_remove(name);
        }
        command
    }

    fn git_in(&self, directory: &Path, args: &[&str]) -> String {
        let output = self.command(directory).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        // Only the newline Git ends its answer with is dropped: the leading
        // column of a status line says where a change is.
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    }
}

/// A repository in `<temp>/repo` with a configuration of its own, and the
/// directory `<temp>/backup` the backups of a request are asked to go to: it
/// sits outside the repository, so nothing a test backs up shows up as an
/// untracked file of the next request.
struct Worktree {
    fixture: Fixture,
    repo: PathBuf,
    backup: PathBuf,
}

impl Worktree {
    fn new() -> Self {
        let fixture = Fixture::empty();
        let repo = fixture.path().join("repo");
        fs::create_dir(&repo).unwrap();
        fixture.git_in(&repo, &["init", "--quiet", "-b", "main"]);
        fixture.git_in(&repo, &["config", "core.autocrlf", "false"]);
        fixture.git_in(&repo, &["config", "user.name", AUTHOR]);
        fixture.git_in(&repo, &["config", "user.email", EMAIL]);
        let ignores = fixture.ignores.to_string_lossy().to_string();
        fixture.git_in(&repo, &["config", "core.excludesFile", ignores.as_str()]);
        let backup = fixture.path().join("backup");
        Self {
            fixture,
            repo,
            backup,
        }
    }

    fn git(&self, args: &[&str]) -> String {
        self.fixture.git_in(&self.repo, args)
    }

    /// Where `name` is in the working tree.
    fn file(&self, name: &str) -> PathBuf {
        self.repo.join(name)
    }

    /// The backup directory the tests name, which nothing creates before a
    /// request has something to keep.
    fn backup(&self) -> &Path {
        &self.backup
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.file(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, contents).unwrap();
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.file(name)).unwrap()
    }

    /// Stages one file by its literal name, so `a[b].txt` never means a pattern.
    fn stage(&self, name: &str) {
        self.git(&["add", "--", &format!(":(literal){name}")]);
    }

    fn commit(&self, message: &str) -> CommitHash {
        self.git(&["commit", "--quiet", "-m", message]);
        self.head()
    }

    /// Writes a file, stages it alone and commits it.
    fn commit_file(&self, name: &str, contents: &str, message: &str) -> CommitHash {
        self.write(name, contents);
        self.stage(name);
        self.commit(message)
    }

    /// The full object id of `HEAD`.
    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    /// The blob the index holds for `name`, `None` while the index lacks it.
    fn index_oid(&self, name: &str) -> Option<String> {
        let listed = self.git(&["ls-files", "-s", "--", &format!(":(literal){name}")]);
        listed.split_whitespace().nth(1).map(|oid| oid.to_string())
    }

    /// The blob `commit` holds for `name`.
    fn blob_of(&self, commit: &CommitHash, name: &str) -> String {
        self.git(&["rev-parse", &format!("{}:{name}", commit.0)])
    }

    fn status(&self) -> String {
        self.git(&["status", "--porcelain"])
    }

    /// The one directory a request backed up into, below the backup directory
    /// the test named.
    fn stamp_dir(&self) -> PathBuf {
        let mut stamps: Vec<PathBuf> = fs::read_dir(self.backup())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(stamps.len(), 1, "one backup directory, got {stamps:?}");
        stamps.pop().unwrap()
    }
}

/// Whether two paths name the same place: a temp directory may be an 8.3 short
/// name on Windows, which Git and this module spell differently, so both sides
/// are canonicalized.
fn same_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn paths(names: &[&str]) -> Vec<GitPath> {
    names.iter().map(|name| GitPath::from(*name)).collect()
}

/// A discard of tracked paths alone.
fn tracked(names: &[&str]) -> DiscardRequest {
    DiscardRequest {
        tracked: paths(names),
        untracked: Vec::new(),
    }
}

/// A discard of untracked paths alone.
fn untracked(names: &[&str]) -> DiscardRequest {
    DiscardRequest {
        tracked: Vec::new(),
        untracked: paths(names),
    }
}

/// A restore of `names` from `source` into `target`.
fn into(source: &CommitHash, names: &[&str], target: RestoreTarget) -> RestoreRequest {
    RestoreRequest {
        source: source.clone(),
        paths: paths(names),
        target,
    }
}

#[test]
fn a_modified_tracked_file_goes_back_to_the_bytes_of_the_index() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("a.txt", "edited\n");

    let report = discard(
        &worktree.repo,
        &tracked(&["a.txt"]),
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(worktree.read("a.txt"), b"committed\n");
    // The index entry is the same one, and the working tree is clean again.
    assert_eq!(worktree.status(), "");
    assert_eq!(report.restored, 1);
    assert_eq!(report.removed, 0);
    assert_eq!(report.message, "Discarded changes in 1 path");
    // What the file held is what the backup holds.
    let backup = report.backup.unwrap();
    assert!(same_path(backup.parent().unwrap(), worktree.backup()));
    assert_eq!(fs::read(backup.join("a.txt")).unwrap(), b"edited\n");
}

#[test]
fn a_deletion_in_the_working_tree_is_undone() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    fs::remove_file(worktree.file("a.txt")).unwrap();

    let report = discard(
        &worktree.repo,
        &tracked(&["a.txt"]),
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(worktree.read("a.txt"), b"committed\n");
    assert_eq!(report.restored, 1);
    // There were no bytes to keep, so no backup was made and no directory was
    // created for one.
    assert_eq!(report.backup, None);
    assert!(!worktree.backup().exists());
}

#[test]
fn a_staged_new_file_goes_back_to_the_staged_bytes() {
    let worktree = Worktree::new();
    worktree.write("new.txt", "staged\n");
    worktree.stage("new.txt");
    worktree.write("new.txt", "edited\n");

    let report = discard(
        &worktree.repo,
        &tracked(&["new.txt"]),
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(worktree.read("new.txt"), b"staged\n");
    // Discarding touches the working tree alone: the entry stays staged.
    assert!(worktree.index_oid("new.txt").is_some());
    assert_eq!(report.message, "Discarded changes in 1 path");
    assert_eq!(
        fs::read(worktree.stamp_dir().join("new.txt")).unwrap(),
        b"edited\n"
    );
}

#[test]
fn an_untracked_file_leaves_the_working_tree_for_the_backup() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("notes.txt", "never added\n");

    let report = discard(
        &worktree.repo,
        &untracked(&["notes.txt"]),
        Some(worktree.backup()),
    )
    .unwrap();

    assert!(fs::symlink_metadata(worktree.file("notes.txt")).is_err());
    assert_eq!(
        fs::read(report.backup.clone().unwrap().join("notes.txt")).unwrap(),
        b"never added\n"
    );
    assert_eq!(report.restored, 0);
    assert_eq!(report.removed, 1);
    assert_eq!(report.message, "Removed 1 untracked file");
    // The tracked file was not named and is not touched.
    assert_eq!(worktree.read("a.txt"), b"committed\n");
    assert_eq!(worktree.status(), "");
}

#[test]
fn an_untracked_file_keeps_its_relative_path_in_the_backup() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("sub/dir/deep.txt", "deep inside\n");

    let report = discard(
        &worktree.repo,
        &untracked(&["sub/dir/deep.txt"]),
        Some(worktree.backup()),
    )
    .unwrap();

    let backup = report.backup.unwrap();
    assert_eq!(
        fs::read(backup.join("sub/dir/deep.txt")).unwrap(),
        b"deep inside\n"
    );
    assert!(fs::symlink_metadata(worktree.file("sub/dir/deep.txt")).is_err());
}

#[test]
fn a_path_listed_as_untracked_that_is_tracked_is_refused() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("a.txt", "edited\n");

    let failure = discard(
        &worktree.repo,
        &untracked(&["a.txt"]),
        Some(worktree.backup()),
    )
    .unwrap_err();

    assert!(
        failure
            .stderr
            .contains("\"a.txt\" is tracked; discard its changes instead"),
        "{}",
        failure.stderr
    );
    // Nothing changed, on disk or in a backup directory.
    assert_eq!(worktree.read("a.txt"), b"edited\n");
    assert_eq!(worktree.status(), " M a.txt");
    assert!(!worktree.backup().exists());
}

#[test]
fn a_tracked_path_the_index_does_not_hold_is_refused() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("fresh.txt", "never added\n");

    let failure = discard(
        &worktree.repo,
        &tracked(&["a.txt", "fresh.txt"]),
        Some(worktree.backup()),
    )
    .unwrap_err();

    assert!(
        failure
            .stderr
            .contains("\"fresh.txt\" is not in the index; nothing was discarded"),
        "{}",
        failure.stderr
    );
    assert_eq!(
        failure.command,
        "git --literal-pathspecs checkout-index --force -z --stdin"
    );
    // The file the caller got wrong is still there, and the tracked one still
    // holds the change the request would have dropped.
    assert_eq!(worktree.read("fresh.txt"), b"never added\n");
    assert_eq!(worktree.read("a.txt"), b"committed\n");
    assert!(!worktree.backup().exists());
}

#[test]
fn an_untracked_path_with_no_file_in_the_working_tree_is_refused() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");

    let failure = discard(
        &worktree.repo,
        &untracked(&["gone.txt"]),
        Some(worktree.backup()),
    )
    .unwrap_err();

    assert!(
        failure
            .stderr
            .contains("\"gone.txt\" is missing from the working tree; nothing was discarded"),
        "{}",
        failure.stderr
    );
    assert!(!worktree.backup().exists());
}

#[test]
fn a_mixed_request_counts_both_halves_and_names_them() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("a.txt", "edited\n");
    worktree.write("one.txt", "one\n");
    worktree.write("two.txt", "two\n");

    let report = discard(
        &worktree.repo,
        &DiscardRequest {
            tracked: paths(&["a.txt"]),
            untracked: paths(&["one.txt", "two.txt"]),
        },
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(report.restored, 1);
    assert_eq!(report.removed, 2);
    assert_eq!(
        report.message,
        "Discarded changes in 1 path and removed 2 untracked files"
    );
    assert_eq!(worktree.read("a.txt"), b"committed\n");
    assert_eq!(worktree.status(), "");
    // Every byte the request destroyed is in the one directory of the request.
    let backup = report.backup.unwrap();
    assert_eq!(fs::read(backup.join("a.txt")).unwrap(), b"edited\n");
    assert_eq!(fs::read(backup.join("one.txt")).unwrap(), b"one\n");
    assert_eq!(fs::read(backup.join("two.txt")).unwrap(), b"two\n");
    assert!(fs::symlink_metadata(worktree.file("one.txt")).is_err());
    assert!(fs::symlink_metadata(worktree.file("two.txt")).is_err());
}

#[test]
fn a_backup_that_cannot_be_written_discards_nothing() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("a.txt", "edited\n");
    worktree.write("notes.txt", "never added\n");
    // A file where the backup directory should be.
    fs::write(worktree.backup(), "not a directory").unwrap();

    let failure = discard(
        &worktree.repo,
        &DiscardRequest {
            tracked: paths(&["a.txt"]),
            untracked: paths(&["notes.txt"]),
        },
        Some(worktree.backup()),
    )
    .unwrap_err();

    assert!(
        failure.stderr.contains("could not be created"),
        "{}",
        failure.stderr
    );
    // The working tree is exactly as it was.
    assert_eq!(worktree.read("a.txt"), b"edited\n");
    assert_eq!(worktree.read("notes.txt"), b"never added\n");
    assert_eq!(fs::read(worktree.backup()).unwrap(), b"not a directory");
}

#[test]
fn names_that_need_a_literal_pathspec_are_discarded_one_by_one() {
    let worktree = Worktree::new();
    worktree.write("with space.txt", "space\n");
    worktree.write("unicodé-文件.txt", "unicode\n");
    worktree.write("a[b].txt", "brackets\n");
    worktree.write("ab.txt", "no brackets\n");
    worktree.git(&["add", "--all"]);
    worktree.commit("Add names a pattern would confuse");
    for (name, contents) in [
        ("with space.txt", "edited space\n"),
        ("unicodé-文件.txt", "edited unicode\n"),
        ("a[b].txt", "edited brackets\n"),
    ] {
        worktree.write(name, contents);
    }
    worktree.write("new [x].txt", "untracked brackets\n");

    let report = discard(
        &worktree.repo,
        &DiscardRequest {
            tracked: paths(&["with space.txt", "unicodé-文件.txt", "a[b].txt"]),
            untracked: paths(&["new [x].txt"]),
        },
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(worktree.read("with space.txt"), b"space\n");
    assert_eq!(worktree.read("unicodé-文件.txt"), b"unicode\n");
    assert_eq!(worktree.read("a[b].txt"), b"brackets\n");
    // The file a pattern `a[b].txt` would have matched is not the one named.
    assert_eq!(worktree.read("ab.txt"), b"no brackets\n");
    assert!(fs::symlink_metadata(worktree.file("new [x].txt")).is_err());
    assert_eq!(report.restored, 3);
    assert_eq!(report.removed, 1);
    // The backups keep the names they were written under.
    let backup = report.backup.unwrap();
    assert_eq!(
        fs::read(backup.join("with space.txt")).unwrap(),
        b"edited space\n"
    );
    assert_eq!(
        fs::read(backup.join("unicodé-文件.txt")).unwrap(),
        b"edited unicode\n"
    );
    assert_eq!(
        fs::read(backup.join("a[b].txt")).unwrap(),
        b"edited brackets\n"
    );
    assert_eq!(
        fs::read(backup.join("new [x].txt")).unwrap(),
        b"untracked brackets\n"
    );
}

#[test]
fn without_a_backup_directory_the_untracked_file_is_removed() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("notes.txt", "never added\n");

    let report = discard(&worktree.repo, &untracked(&["notes.txt"]), None).unwrap();

    assert!(fs::symlink_metadata(worktree.file("notes.txt")).is_err());
    assert_eq!(report.backup, None);
    assert_eq!(report.removed, 1);
    assert!(!worktree.backup().exists());
}

#[test]
fn a_second_request_of_the_same_second_gets_its_own_directory() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("one.txt", "one\n");
    worktree.write("two.txt", "two\n");

    let first = discard(
        &worktree.repo,
        &untracked(&["one.txt"]),
        Some(worktree.backup()),
    )
    .unwrap();
    let second = discard(
        &worktree.repo,
        &untracked(&["two.txt"]),
        Some(worktree.backup()),
    )
    .unwrap();

    let (first, second) = (first.backup.unwrap(), second.backup.unwrap());
    assert_ne!(first, second, "two requests, two directories");
    assert!(same_path(first.parent().unwrap(), worktree.backup()));
    assert!(same_path(second.parent().unwrap(), worktree.backup()));
    // Each holds what its own request destroyed.
    assert_eq!(fs::read(first.join("one.txt")).unwrap(), b"one\n");
    assert_eq!(fs::read(second.join("two.txt")).unwrap(), b"two\n");
    assert!(!first.join("two.txt").exists());
}

#[test]
fn a_request_with_more_paths_than_one_listing_names_is_discarded_whole() {
    let worktree = Worktree::new();
    // More paths than one `git ls-files` call can name, so the index is read in
    // batches and the request still covers all of them.
    let names: Vec<String> = (0..250).map(|index| format!("sub/{index}.txt")).collect();
    for name in &names {
        worktree.write(name, "committed\n");
    }
    worktree.git(&["add", "--all"]);
    worktree.commit("Add many files");
    for name in &names {
        worktree.write(name, "edited\n");
    }
    let mut request = tracked(&names.iter().map(String::as_str).collect::<Vec<_>>());
    request.untracked = paths(&["untracked.txt"]);
    worktree.write("untracked.txt", "never added\n");

    let report = discard(&worktree.repo, &request, Some(worktree.backup())).unwrap();

    assert_eq!(report.restored, 250);
    assert_eq!(report.removed, 1);
    assert_eq!(worktree.status(), "");
    for name in &names {
        assert_eq!(worktree.read(name), b"committed\n", "{name}");
    }
    assert!(fs::symlink_metadata(worktree.file("untracked.txt")).is_err());
}

#[test]
fn a_request_without_any_path_is_refused() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");

    let failure = discard(
        &worktree.repo,
        &DiscardRequest::default(),
        Some(worktree.backup()),
    )
    .unwrap_err();
    assert!(
        failure
            .stderr
            .contains("No path was selected; nothing was discarded"),
        "{}",
        failure.stderr
    );

    let failure = restore(
        &worktree.repo,
        &into(&worktree.head(), &[], RestoreTarget::Both),
        Some(worktree.backup()),
    )
    .unwrap_err();
    assert!(
        failure
            .stderr
            .contains("No path was selected; nothing was restored"),
        "{}",
        failure.stderr
    );
    assert!(!worktree.backup().exists());
}

#[test]
fn a_path_that_must_not_reach_git_is_refused_by_both() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("a.txt", "edited\n");
    let source = worktree.head();

    let failure = discard(
        &worktree.repo,
        &tracked(&["../outside.txt"]),
        Some(worktree.backup()),
    )
    .unwrap_err();
    assert!(
        failure
            .stderr
            .contains("\"../outside.txt\" contains a `..` component"),
        "{}",
        failure.stderr
    );

    let failure = restore(
        &worktree.repo,
        &into(&source, &["/absolute.txt"], RestoreTarget::Worktree),
        Some(worktree.backup()),
    )
    .unwrap_err();
    assert!(
        failure.stderr.contains("is an absolute path"),
        "{}",
        failure.stderr
    );
    assert_eq!(worktree.read("a.txt"), b"edited\n");
    assert!(!worktree.backup().exists());
}

#[cfg(unix)]
#[test]
fn a_symlink_is_restored_to_the_link_the_index_holds() {
    use std::os::unix::fs::symlink;

    let worktree = Worktree::new();
    worktree.write("target.txt", "target\n");
    symlink("target.txt", worktree.file("link")).unwrap();
    worktree.git(&["add", "--all"]);
    worktree.commit("Add a link");
    // The link on disk points somewhere else now.
    fs::remove_file(worktree.file("link")).unwrap();
    symlink("elsewhere.txt", worktree.file("link")).unwrap();
    // An untracked link, and a broken one: a copy could not have kept it.
    symlink("no-such-file.txt", worktree.file("untracked-link")).unwrap();

    let report = discard(
        &worktree.repo,
        &DiscardRequest {
            tracked: paths(&["link"]),
            untracked: paths(&["untracked-link"]),
        },
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(
        fs::read_link(worktree.file("link")).unwrap(),
        Path::new("target.txt")
    );
    assert!(fs::symlink_metadata(worktree.file("untracked-link")).is_err());
    // Both links are links in the backup, pointing where they pointed.
    let backup = report.backup.unwrap();
    assert_eq!(
        fs::read_link(backup.join("link")).unwrap(),
        Path::new("elsewhere.txt")
    );
    assert_eq!(
        fs::read_link(backup.join("untracked-link")).unwrap(),
        Path::new("no-such-file.txt")
    );
    assert_eq!(report.restored, 1);
    assert_eq!(report.removed, 1);
}

#[test]
fn the_working_tree_is_restored_and_the_index_keeps_its_entry() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "first\n", "First");
    let first = worktree.head();
    worktree.commit_file("a.txt", "second\n", "Second");
    worktree.write("a.txt", "edited\n");

    let report = restore(
        &worktree.repo,
        &into(&first, &["a.txt"], RestoreTarget::Worktree),
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(worktree.read("a.txt"), b"first\n");
    // The index entry is still the second commit's blob.
    assert_eq!(
        worktree.index_oid("a.txt").as_deref(),
        Some(worktree.blob_of(&worktree.head(), "a.txt").as_str())
    );
    assert_eq!(report.paths, 1);
    assert_eq!(report.target, RestoreTarget::Worktree);
    assert_eq!(
        report.message,
        format!(
            "Restored 1 path from {} into the working tree",
            &first.0[..7]
        )
    );
    // The bytes that were on disk are the bytes in the backup.
    let backup = report.backup.unwrap();
    assert!(same_path(backup.parent().unwrap(), worktree.backup()));
    assert_eq!(fs::read(backup.join("a.txt")).unwrap(), b"edited\n");
}

#[test]
fn the_index_is_restored_and_the_working_tree_keeps_its_file() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "first\n", "First");
    let first = worktree.head();
    worktree.commit_file("a.txt", "second\n", "Second");
    worktree.write("a.txt", "edited\n");

    let report = restore(
        &worktree.repo,
        &into(&first, &["a.txt"], RestoreTarget::Index),
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(
        worktree.index_oid("a.txt").as_deref(),
        Some(worktree.blob_of(&first, "a.txt").as_str())
    );
    assert_eq!(worktree.read("a.txt"), b"edited\n");
    assert_eq!(
        report.message,
        format!("Restored 1 path from {} into the index", &first.0[..7])
    );
    // Nothing on disk was touched, so nothing was backed up.
    assert_eq!(report.backup, None);
    assert!(!worktree.backup().exists());
}

#[test]
fn the_index_and_the_working_tree_are_restored_together() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "first\n", "First");
    let first = worktree.head();
    worktree.commit_file("a.txt", "second\n", "Second");
    worktree.write("a.txt", "edited\n");

    let report = restore(
        &worktree.repo,
        &into(&first, &["a.txt"], RestoreTarget::Both),
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(worktree.read("a.txt"), b"first\n");
    assert_eq!(
        worktree.index_oid("a.txt").as_deref(),
        Some(worktree.blob_of(&first, "a.txt").as_str())
    );
    // Both ends hold the first commit's content, which against the second
    // commit is a change the index holds: staged, and nothing left unstaged.
    assert_eq!(worktree.status(), "M  a.txt");
    assert_eq!(report.target, RestoreTarget::Both);
    assert_eq!(
        report.message,
        format!(
            "Restored 1 path from {} into the index and the working tree",
            &first.0[..7]
        )
    );
    assert_eq!(
        fs::read(report.backup.unwrap().join("a.txt")).unwrap(),
        b"edited\n"
    );
}

#[test]
fn a_path_git_does_not_know_fails_the_request_and_changes_nothing() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "first\n", "First");
    let first = worktree.head();
    worktree.commit_file("a.txt", "second\n", "Second");
    worktree.write("a.txt", "edited\n");
    worktree.write("fresh.txt", "never added\n");

    let failure = restore(
        &worktree.repo,
        &into(&first, &["a.txt", "fresh.txt"], RestoreTarget::Worktree),
        Some(worktree.backup()),
    )
    .unwrap_err();

    assert!(
        failure.stderr.contains("fresh.txt"),
        "Git names the path it does not know: {}",
        failure.stderr
    );
    assert!(
        failure
            .command
            .starts_with("git --literal-pathspecs restore --source="),
        "{}",
        failure.command
    );
    // Git refused before writing either path.
    assert_eq!(worktree.read("a.txt"), b"edited\n");
    assert_eq!(worktree.read("fresh.txt"), b"never added\n");
    // The backup was written before Git ran, and it stays.
    assert_eq!(
        fs::read(worktree.stamp_dir().join("a.txt")).unwrap(),
        b"edited\n"
    );
}

#[test]
fn a_tracked_path_the_source_lacks_is_removed_with_its_bytes_in_the_backup() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "first\n", "First");
    let first = worktree.head();
    worktree.commit_file("b.txt", "added later\n", "Second");
    worktree.write("b.txt", "edited\n");

    let report = restore(
        &worktree.repo,
        &into(&first, &["b.txt"], RestoreTarget::Both),
        Some(worktree.backup()),
    )
    .unwrap();

    // Git's own default for a restore: a path is made to match the source, and
    // the source has no such file. Its bytes are in the backup.
    assert!(fs::symlink_metadata(worktree.file("b.txt")).is_err());
    assert_eq!(worktree.index_oid("b.txt"), None);
    assert_eq!(
        fs::read(report.backup.unwrap().join("b.txt")).unwrap(),
        b"edited\n"
    );
    assert_eq!(
        report.message,
        format!(
            "Restored 1 path from {} into the index and the working tree",
            &first.0[..7]
        )
    );
}

#[test]
fn names_that_need_a_literal_pathspec_are_restored_one_by_one() {
    let worktree = Worktree::new();
    worktree.write("with space.txt", "first space\n");
    worktree.write("a[b].txt", "first brackets\n");
    worktree.write("ab.txt", "first no brackets\n");
    worktree.git(&["add", "--all"]);
    worktree.commit("Add names a pattern would confuse");
    let first = worktree.head();
    for (name, contents) in [
        ("with space.txt", "second space\n"),
        ("a[b].txt", "second brackets\n"),
        ("ab.txt", "second no brackets\n"),
    ] {
        worktree.write(name, contents);
        worktree.stage(name);
    }
    worktree.commit("Change them all");

    let report = restore(
        &worktree.repo,
        &into(
            &first,
            &["with space.txt", "a[b].txt"],
            RestoreTarget::Worktree,
        ),
        Some(worktree.backup()),
    )
    .unwrap();

    assert_eq!(worktree.read("with space.txt"), b"first space\n");
    assert_eq!(worktree.read("a[b].txt"), b"first brackets\n");
    // The file a pattern `a[b].txt` would have matched keeps its content.
    assert_eq!(worktree.read("ab.txt"), b"second no brackets\n");
    assert_eq!(report.paths, 2);
    let backup = report.backup.unwrap();
    assert_eq!(
        fs::read(backup.join("with space.txt")).unwrap(),
        b"second space\n"
    );
    assert_eq!(
        fs::read(backup.join("a[b].txt")).unwrap(),
        b"second brackets\n"
    );
    assert!(!backup.join("ab.txt").exists());
}

#[test]
fn a_source_that_is_not_a_full_oid_is_refused_before_git_runs() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "committed\n", "One");
    worktree.write("a.txt", "edited\n");

    for source in ["HEAD", "1a2b3c4", "", "HEAD~1", "main", "a.txt"] {
        let source = CommitHash(source.into());
        let failure = restore(
            &worktree.repo,
            &into(&source, &["a.txt"], RestoreTarget::Both),
            Some(worktree.backup()),
        )
        .unwrap_err();
        assert!(
            failure
                .stderr
                .contains("Expected a full 40 or 64 digit commit id"),
            "{source:?}: {}",
            failure.stderr
        );
        assert_eq!(
            failure.command,
            "git --literal-pathspecs restore --source=<commit> --pathspec-from-file=- --pathspec-file-nul"
        );
    }

    // Nothing ran, so nothing changed and nothing was backed up.
    assert_eq!(worktree.read("a.txt"), b"edited\n");
    assert_eq!(worktree.status(), " M a.txt");
    assert!(!worktree.backup().exists());
}
