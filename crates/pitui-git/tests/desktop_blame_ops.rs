//! Integration tests for the blame of one file: the commits behind each line,
//! the lines nothing has committed yet, the options that look past whitespace
//! and moved text, and the refusals that come before Git runs.

use std::{
    fmt::Debug,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::{Blame, BlameError, BlameRequest, MAX_BLAME_BYTES, blame, parent};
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
/// the tests, and the empty ignore file every repository it makes is pointed at.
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

    /// A repository in `<temp>/repo`, on `main`, without any commit.
    fn repo() -> Self {
        let fixture = Self::empty();
        let path = fixture.path().join("repo");
        fs::create_dir(&path).unwrap();
        fixture.git_in(&path, &["init", "--quiet", "-b", "main"]);
        fixture.configure(&path);
        fixture
    }

    /// The files a test writes are the same bytes everywhere, and nothing the
    /// host ignores is hidden from the blame.
    fn configure(&self, path: &Path) {
        self.git_in(path, &["config", "core.autocrlf", "false"]);
        self.git_in(path, &["config", "user.name", AUTHOR]);
        self.git_in(path, &["config", "user.email", EMAIL]);
        let ignores = self.ignores.to_string_lossy().to_string();
        self.git_in(path, &["config", "core.excludesFile", ignores.as_str()]);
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
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }
}

/// A repository in `<temp>/repo` with a configuration of its own: what the
/// blame reads.
struct Worktree {
    fixture: Fixture,
    repo: PathBuf,
}

impl Worktree {
    fn new() -> Self {
        let fixture = Fixture::repo();
        let repo = fixture.path().join("repo");
        Self { fixture, repo }
    }

    fn git(&self, args: &[&str]) -> String {
        self.fixture.git_in(&self.repo, args)
    }

    /// Writes a file without committing it.
    fn write(&self, name: &str, contents: impl AsRef<[u8]>) {
        let path = self.repo.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    /// Writes a file with the bytes it is given, stages it and commits it as the
    /// identity of the repository.
    fn commit_file(&self, name: &str, contents: impl AsRef<[u8]>, message: &str) -> String {
        self.commit_file_as(AUTHOR, EMAIL, name, contents, message, None)
    }

    /// Same as [`Worktree::commit_file`], with the author's clock set too, so
    /// the times the blame reports are the test's and not the machine's.
    fn commit_file_dated(&self, name: &str, contents: &str, message: &str, date: &str) -> String {
        self.commit_file_as(AUTHOR, EMAIL, name, contents, message, Some(date))
    }

    /// Same as [`Worktree::commit_file`], committed by another author and, when
    /// `date` is some, at that author date.
    fn commit_file_as(
        &self,
        author: &str,
        email: &str,
        name: &str,
        contents: impl AsRef<[u8]>,
        message: &str,
        date: Option<&str>,
    ) -> String {
        self.write(name, contents);
        self.git(&["add", "--all"]);
        let mut command = self.fixture.command(&self.repo);
        command
            .args(["commit", "--quiet", "-m", message])
            .env("GIT_AUTHOR_NAME", author)
            .env("GIT_AUTHOR_EMAIL", email);
        if let Some(date) = date {
            command
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.head()
    }

    /// The full object id of `HEAD`.
    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// Runs the blame, reporting what went wrong when it did not answer.
    fn blame(&self, request: &BlameRequest) -> Blame {
        match blame(&self.repo, request, &AtomicBool::new(false)) {
            Ok(blame) => blame,
            Err(error) => panic!("blame failed: {error}"),
        }
    }
}

fn path(text: &str) -> GitPath {
    GitPath::from_bytes(text.as_bytes().to_vec())
}

fn request(name: &str) -> BlameRequest {
    BlameRequest {
        path: path(name),
        at: None,
        ignore_whitespace: false,
        detect_movement: false,
        ignore: Vec::new(),
    }
}

/// A value on one line, for a message that says what was found.
fn flat<T: Debug>(value: &T) -> String {
    format!("{value:?}").replace('\n', " | ")
}

/// The subjects of the commits of a blame, in the order they first appear.
fn subjects(blame: &Blame) -> Vec<&str> {
    blame
        .commits
        .iter()
        .map(|commit| commit.subject.as_str())
        .collect()
}

/// The texts of the lines of a blame.
fn texts(blame: &Blame) -> Vec<&str> {
    blame.lines.iter().map(|line| line.text.as_str()).collect()
}

/// The subject of the commit a line belongs to; `None` for a line nothing has
/// committed yet.
fn subject_of(blame: &Blame, number: u32) -> Option<&str> {
    let line = &blame.lines[usize::try_from(number).unwrap() - 1];
    line.commit
        .map(|index| blame.commits[index].subject.as_str())
}

#[test]
fn a_blame_names_the_commit_behind_each_line() {
    let worktree = Worktree::new();
    let root =
        worktree.commit_file_dated("a.txt", "one\ntwo\n", "Root", "2024-02-29T23:30:00-03:30");
    let head = worktree.commit_file_as(
        "Ada Lovelace",
        "ada@example.invalid",
        "a.txt",
        "ONE\ntwo\n",
        "Shout one",
        Some("2024-03-01T10:00:00+08:00"),
    );
    let blame = worktree.blame(&request("a.txt"));
    assert_eq!(blame.path, "a.txt", "{}", flat(&blame));
    assert_eq!(texts(&blame), ["ONE", "two"], "{}", flat(&blame));
    assert_eq!(
        blame
            .lines
            .iter()
            .map(|line| line.number)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(subjects(&blame), ["Shout one", "Root"], "{}", flat(&blame));
    let [shout, root_commit] = blame.commits.as_slice() else {
        panic!("{}", flat(&blame));
    };
    assert_eq!(shout.oid.0, head, "{}", flat(&shout));
    assert_eq!(shout.short, head[..8], "{}", flat(&shout));
    assert_eq!(shout.author, "Ada Lovelace", "{}", flat(&shout));
    assert_eq!(
        shout.author_email,
        "ada@example.invalid",
        "{}",
        flat(&shout)
    );
    assert_eq!(shout.time, "2024-03-01T10:00:00+08:00", "{}", flat(&shout));
    assert!(!shout.boundary, "{}", flat(&shout));
    assert_eq!(shout.lines, 1, "{}", flat(&shout));
    assert_eq!(root_commit.oid.0, root, "{}", flat(&root_commit));
    assert_eq!(root_commit.author, AUTHOR, "{}", flat(&root_commit));
    assert_eq!(root_commit.author_email, EMAIL, "{}", flat(&root_commit));
    assert_eq!(
        root_commit.time,
        "2024-02-29T23:30:00-03:30",
        "{}",
        flat(&root_commit)
    );
    assert!(root_commit.boundary, "{}", flat(&root_commit));
    assert_eq!(root_commit.lines, 1, "{}", flat(&root_commit));
    assert_eq!(blame.lines[0].commit, Some(0), "{}", flat(&blame));
    assert_eq!(
        blame.lines[0].previous,
        Some((CommitHash(root.clone()), "a.txt".to_string())),
        "{}",
        flat(&blame)
    );
    assert!(!blame.lines[0].boundary, "{}", flat(&blame));
    assert_eq!(blame.lines[1].commit, Some(1), "{}", flat(&blame));
    assert_eq!(blame.lines[1].previous, None, "{}", flat(&blame));
    assert!(blame.lines[1].boundary, "{}", flat(&blame));
}

#[test]
fn a_line_nothing_has_committed_yet_belongs_to_no_commit() {
    let worktree = Worktree::new();
    let head = worktree.commit_file("a.txt", "one\ntwo\n", "Root");
    worktree.write("a.txt", "one\nTWO\n");
    let blame = worktree.blame(&request("a.txt"));
    assert_eq!(texts(&blame), ["one", "TWO"], "{}", flat(&blame));
    assert_eq!(subject_of(&blame, 1), Some("Root"), "{}", flat(&blame));
    assert_eq!(blame.lines[1].commit, None, "{}", flat(&blame));
    assert_eq!(
        blame.lines[1].previous,
        Some((CommitHash(head), "a.txt".to_string())),
        "{}",
        flat(&blame)
    );
    // The commits of the answer are only those some line belongs to.
    assert_eq!(subjects(&blame), ["Root"], "{}", flat(&blame));
}

#[test]
fn whitespace_only_changes_are_left_with_the_older_commit_on_request() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "alpha\nbeta\n", "Root");
    worktree.commit_file("a.txt", "    alpha\nbeta\n", "Re-indent");
    let blame = worktree.blame(&request("a.txt"));
    assert_eq!(subject_of(&blame, 1), Some("Re-indent"), "{}", flat(&blame));
    let mut ignoring = request("a.txt");
    ignoring.ignore_whitespace = true;
    let blame = worktree.blame(&ignoring);
    assert_eq!(texts(&blame), ["    alpha", "beta"], "{}", flat(&blame));
    assert_eq!(subject_of(&blame, 1), Some("Root"), "{}", flat(&blame));
    assert_eq!(subject_of(&blame, 2), Some("Root"), "{}", flat(&blame));
}

#[test]
fn an_ignored_revision_leaves_its_lines_with_the_revision_before_it() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "alpha\nbeta\n", "Root");
    let shouted = worktree.commit_file("a.txt", "ALPHA\nbeta\n", "Shout");
    let mut ignoring = request("a.txt");
    ignoring.ignore = vec![CommitHash(shouted)];
    let blame = worktree.blame(&ignoring);
    assert_eq!(texts(&blame), ["ALPHA", "beta"], "{}", flat(&blame));
    assert_eq!(subject_of(&blame, 1), Some("Root"), "{}", flat(&blame));
    assert_eq!(subjects(&blame), ["Root"], "{}", flat(&blame));
}

#[test]
fn text_moved_from_another_file_is_followed_on_request() {
    let worktree = Worktree::new();
    let block = "const ALPHA_BLOCK: usize = 1;\n".repeat(3);
    let added = worktree.commit_file("src.txt", format!("{block}rest\n"), "Add src");
    let introduced = worktree.commit_file("dst.txt", "intro\n", "Add dst");
    worktree.write("src.txt", "rest\n");
    // The commit stages everything, so the removal from src.txt is part of it.
    worktree.commit_file("dst.txt", format!("intro\n{block}"), "Move the block");
    // Without the option the move is an addition like any other.
    let blame = worktree.blame(&request("dst.txt"));
    assert_eq!(blame.lines.len(), 4, "{}", flat(&blame));
    assert_eq!(
        subject_of(&blame, 2),
        Some("Move the block"),
        "{}",
        flat(&blame)
    );
    let mut following = request("dst.txt");
    following.detect_movement = true;
    let blame = worktree.blame(&following);
    assert_eq!(
        texts(&blame),
        [
            "intro",
            "const ALPHA_BLOCK: usize = 1;",
            "const ALPHA_BLOCK: usize = 1;",
            "const ALPHA_BLOCK: usize = 1;"
        ],
        "{}",
        flat(&blame)
    );
    let moved = blame
        .commits
        .iter()
        .find(|commit| commit.subject == "Add src");
    assert!(moved.is_some(), "{}", flat(&blame));
    let moved = moved.unwrap();
    assert_eq!(moved.oid.0, added, "{}", flat(&moved));
    assert_eq!(moved.lines, 3, "{}", flat(&moved));
    assert!(moved.boundary, "{}", flat(&moved));
    assert_eq!(blame.lines[1].commit, Some(1), "{}", flat(&blame));
    // The line that stayed where it was belongs to the commit that introduced
    // it; the file began there, so Git names no earlier version of it.
    assert_eq!(
        blame.commits[blame.lines[0].commit.unwrap()].oid.0,
        introduced,
        "{}",
        flat(&blame)
    );
    assert_eq!(blame.lines[0].previous, None, "{}", flat(&blame));
    assert_eq!(blame.lines[1].previous, None, "{}", flat(&blame));
}

#[test]
fn a_binary_file_is_refused() {
    let worktree = Worktree::new();
    worktree.commit_file("pic.bin", b"\x00\x01\x02\x03\n", "Add a picture");
    let error = blame(&worktree.repo, &request("pic.bin"), &AtomicBool::new(false)).unwrap_err();
    assert_eq!(
        error,
        BlameError::Binary {
            path: "pic.bin".to_string()
        }
    );
    assert_eq!(error.to_string(), "pic.bin is a binary file");
}

#[test]
fn a_path_git_cannot_blame_is_a_git_failure() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "one\n", "Root");
    worktree.write("untracked.txt", "x\n");
    let error = blame(
        &worktree.repo,
        &request("untracked.txt"),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("no such path"), "{message}");
    assert!(matches!(error, BlameError::Git(_)), "{}", flat(&error));
}

#[test]
fn lines_keep_their_bytes_beyond_the_newline() {
    let worktree = Worktree::new();
    worktree.commit_file("nonl.txt", "a\nb", "No trailing newline");
    let blame = worktree.blame(&request("nonl.txt"));
    assert_eq!(texts(&blame), ["a", "b"], "{}", flat(&blame));
    worktree.commit_file("crlf.txt", "a\r\nb\r\n", "Carriage returns");
    let blame = worktree.blame(&request("crlf.txt"));
    assert_eq!(texts(&blame), ["a\r", "b\r"], "{}", flat(&blame));
    worktree.commit_file("empty.txt", "", "Empty");
    let blame = worktree.blame(&request("empty.txt"));
    assert!(blame.lines.is_empty(), "{}", flat(&blame));
    assert!(blame.commits.is_empty(), "{}", flat(&blame));
}

#[test]
fn a_blame_at_an_older_commit_reads_that_commit() {
    let worktree = Worktree::new();
    let root = worktree.commit_file("a.txt", "one\ntwo\n", "Root");
    worktree.commit_file("a.txt", "ONE\ntwo\n", "Shout one");
    let mut at_root = request("a.txt");
    at_root.at = Some(CommitHash(root.clone()));
    let blame = worktree.blame(&at_root);
    assert_eq!(texts(&blame), ["one", "two"], "{}", flat(&blame));
    assert_eq!(subjects(&blame), ["Root"], "{}", flat(&blame));
    assert_eq!(blame.commits[0].oid.0, root, "{}", flat(&blame));
}

#[test]
fn a_missing_file_is_reported_and_never_blamed() {
    let worktree = Worktree::new();
    let root = worktree.commit_file("a.txt", "one\n", "Root");
    worktree.commit_file("later.txt", "x\n", "Add later.txt");
    for (name, at) in [("never.txt", None), ("later.txt", Some(root.clone()))] {
        let mut request = request(name);
        request.at = at.map(CommitHash);
        let error = blame(&worktree.repo, &request, &AtomicBool::new(false)).unwrap_err();
        assert_eq!(
            error,
            BlameError::Missing {
                path: name.to_string()
            }
        );
    }
}

#[test]
fn a_file_too_large_to_blame_is_reported_by_its_size() {
    let worktree = Worktree::new();
    let size = MAX_BLAME_BYTES + 1;
    worktree.write("big.txt", "x".repeat(size));
    let error = blame(&worktree.repo, &request("big.txt"), &AtomicBool::new(false)).unwrap_err();
    assert!(
        matches!(error, BlameError::TooLarge { size: found } if found == size as u64),
        "{}",
        flat(&error)
    );
    assert_eq!(
        error.to_string(),
        format!("the file holds {size} bytes, more than this client blames")
    );
}

#[test]
fn a_path_or_id_that_cannot_be_blamed_is_refused_before_git_runs() {
    // Not a repository: Git would fail on every call, so a refusal proves Git
    // never ran.
    let fixture = Fixture::empty();
    let nowhere = fixture.path().join("nowhere");
    fs::create_dir(&nowhere).unwrap();
    for bad in ["", "..", "/etc/passwd", "docs/../../elsewhere"] {
        let error = blame(&nowhere, &request(bad), &AtomicBool::new(false)).unwrap_err();
        assert!(
            matches!(error, BlameError::Refused(_)),
            "{bad:?}: {}",
            flat(&error)
        );
    }
    let mut short = request("a.txt");
    short.at = Some(CommitHash("9b78618".to_string()));
    let error = blame(&nowhere, &short, &AtomicBool::new(false)).unwrap_err();
    assert!(matches!(error, BlameError::Refused(_)), "{}", flat(&error));
    let mut short = request("a.txt");
    short.ignore = vec![CommitHash("HEAD".to_string())];
    let error = blame(&nowhere, &short, &AtomicBool::new(false)).unwrap_err();
    assert!(matches!(error, BlameError::Refused(_)), "{}", flat(&error));
}

#[test]
fn a_cancel_flag_set_beforehand_stops_before_git_runs() {
    // The file is read without Git, so it has to exist for the stop to be the
    // one Git would have been asked for.
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "one\n", "Root");
    let error = blame(&worktree.repo, &request("a.txt"), &AtomicBool::new(true)).unwrap_err();
    assert!(matches!(error, BlameError::Cancelled), "{}", flat(&error));
    assert_eq!(error.to_string(), "stopped");
}

#[test]
fn a_commit_parent_is_the_commit_before_it_and_none_at_the_root() {
    let worktree = Worktree::new();
    let root = worktree.commit_file("a.txt", "one\n", "Root");
    let second = worktree.commit_file("a.txt", "one\ntwo\n", "Second");
    let root = CommitHash(root);
    let second = CommitHash(second);
    assert_eq!(parent(&worktree.repo, &root).unwrap(), None);
    assert_eq!(parent(&worktree.repo, &second).unwrap(), Some(root));
    let error = parent(&worktree.repo, &CommitHash("9b78618".to_string())).unwrap_err();
    assert!(error.to_string().contains("9b78618"), "{error}");
}

#[test]
fn a_non_ascii_path_is_blamed_by_its_name() {
    let worktree = Worktree::new();
    worktree.commit_file("dir/中文 space.md", "x\n", "Add a doc");
    let blame = worktree.blame(&request("dir/中文 space.md"));
    assert_eq!(blame.path, "dir/中文 space.md", "{}", flat(&blame));
    assert_eq!(texts(&blame), ["x"], "{}", flat(&blame));
    assert_eq!(subjects(&blame), ["Add a doc"], "{}", flat(&blame));
}

#[test]
fn a_symlink_is_missing_rather_than_followed() {
    let worktree = Worktree::new();
    worktree.commit_file("target.txt", "x\n", "Add target");
    #[cfg(unix)]
    std::os::unix::fs::symlink("target.txt", worktree.repo.join("link.txt")).unwrap();
    #[cfg(unix)]
    assert!(
        matches!(
            blame(&worktree.repo, &request("link.txt"), &AtomicBool::new(false)),
            Err(BlameError::Missing { path }) if path == "link.txt"
        ),
        "a symlink should not be blamed through"
    );
}
