//! Integration tests for the history of one path: the commits behind a file,
//! followed through its rename, and behind a directory, and the commits behind
//! a range of lines of a file — and the refusals that come before Git runs.

use std::{
    fmt::Debug,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::AtomicBool,
};

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::{
    ChangeKind, FileHistory, HistoryError, HistoryRequest, HunkRange, LineHistory,
    LineHistoryError, LineHistoryRequest, MAX_HISTORY_PATHS, file_history, line_history,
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
    /// host ignores is hidden from the history.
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
/// history reads.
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

    /// A Git call a test expects to refuse, such as a conflicted merge.
    fn git_allowed_to_fail(&self, args: &[&str]) -> Output {
        self.fixture
            .command(&self.repo)
            .args(args)
            .output()
            .unwrap()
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
    fn commit_file(&self, name: &str, contents: &str, message: &str) -> String {
        self.commit_file_as(AUTHOR, EMAIL, name, contents, message, None)
    }

    /// Same as [`Worktree::commit_file`], with the author's clock set too, so
    /// the dates the history reports are the test's and not the machine's.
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
        self.commit_staged_as(author, email, message, date)
    }

    /// Commits everything staged, by the identity of the repository.
    fn commit_staged(&self, message: &str) -> String {
        self.commit_staged_as(AUTHOR, EMAIL, message, None)
    }

    fn commit_staged_as(
        &self,
        author: &str,
        email: &str,
        message: &str,
        date: Option<&str>,
    ) -> String {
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

    /// Runs the file history, reporting what went wrong when it did not answer.
    fn file_history(&self, request: &HistoryRequest) -> FileHistory {
        match file_history(&self.repo, request, &AtomicBool::new(false)) {
            Ok(history) => history,
            Err(error) => panic!("file history failed: {error}"),
        }
    }

    /// Runs the line history, reporting what went wrong when it did not answer.
    fn line_history(&self, request: &LineHistoryRequest) -> LineHistory {
        match line_history(&self.repo, request, &AtomicBool::new(false)) {
            Ok(history) => history,
            Err(error) => panic!("line history failed: {error}"),
        }
    }
}

fn path(text: &str) -> GitPath {
    GitPath::from_bytes(text.as_bytes().to_vec())
}

fn request(name: &str, directory: bool, from: Option<&str>, limit: usize) -> HistoryRequest {
    HistoryRequest {
        path: path(name),
        directory,
        from: from.map(|oid| CommitHash(oid.to_string())),
        limit,
    }
}

fn lines(name: &str, from: Option<&str>, start: u32, end: u32, limit: usize) -> LineHistoryRequest {
    LineHistoryRequest {
        path: path(name),
        from: from.map(|oid| CommitHash(oid.to_string())),
        start,
        end,
        limit,
    }
}

/// The subjects of `entries`, in the order they came back.
fn subjects_of<T>(entries: &[T]) -> Vec<&str>
where
    T: HasSubject,
{
    entries.iter().map(T::subject).collect()
}

trait HasSubject {
    fn subject(&self) -> &str;
}

impl HasSubject for pitui_git::desktop::FileHistoryEntry {
    fn subject(&self) -> &str {
        &self.subject
    }
}

impl HasSubject for pitui_git::desktop::LineHistoryEntry {
    fn subject(&self) -> &str {
        &self.subject
    }
}

/// A value on one line, for a message that says what was found.
fn flat<T: Debug>(value: &T) -> String {
    format!("{value:?}").replace('\n', " | ")
}

#[test]
fn a_file_history_lists_the_commits_newest_first_with_their_people() {
    let worktree = Worktree::new();
    let root =
        worktree.commit_file_dated("a.txt", "one\n", "Add a.txt", "2024-02-29T23:30:00-03:30");
    let head = worktree.commit_file_dated(
        "a.txt",
        "one\ntwo\n",
        "Add a second line",
        "2024-03-01T10:00:00+08:00",
    );
    let history = worktree.file_history(&request("a.txt", false, None, 50));
    assert_eq!(history.path, "a.txt", "{}", flat(&history));
    assert!(!history.has_more, "{}", flat(&history));
    assert_eq!(
        subjects_of(&history.entries),
        ["Add a second line", "Add a.txt"]
    );
    let [newer, older] = history.entries.as_slice() else {
        panic!("{}", flat(&history));
    };
    assert_eq!(newer.oid.0, head, "{}", flat(&newer));
    assert_eq!(newer.short, head[..8], "{}", flat(&newer));
    assert_eq!(newer.author, AUTHOR, "{}", flat(&newer));
    assert_eq!(newer.author_email, EMAIL, "{}", flat(&newer));
    assert_eq!(newer.date, "2024-03-01T10:00:00+08:00", "{}", flat(&newer));
    assert!(newer.kind == ChangeKind::Modified, "{}", flat(&newer));
    assert_eq!(newer.path, "a.txt", "{}", flat(&newer));
    assert_eq!(newer.previous_path, None, "{}", flat(&newer));
    assert_eq!(
        (newer.added, newer.removed),
        (Some(1), Some(0)),
        "{}",
        flat(&newer)
    );
    assert!(!newer.binary, "{}", flat(&newer));
    assert_eq!(newer.paths, ["a.txt"], "{}", flat(&newer));
    assert_eq!(newer.paths_total, 1, "{}", flat(&newer));
    assert_eq!(older.oid.0, root, "{}", flat(&older));
    assert_eq!(older.date, "2024-02-29T23:30:00-03:30", "{}", flat(&older));
    assert!(older.kind == ChangeKind::Added, "{}", flat(&older));
    assert_eq!(
        (older.added, older.removed),
        (Some(1), Some(0)),
        "{}",
        flat(&older)
    );
}

#[test]
fn a_deletion_is_listed_with_the_file_it_removed() {
    let worktree = Worktree::new();
    worktree.commit_file("gone.txt", "a\nb\n", "Add gone.txt");
    fs::remove_file(worktree.repo.join("gone.txt")).unwrap();
    worktree.commit_staged("Remove gone.txt");
    let history = worktree.file_history(&request("gone.txt", false, None, 50));
    assert_eq!(
        subjects_of(&history.entries),
        ["Remove gone.txt", "Add gone.txt"]
    );
    let [removal, added] = history.entries.as_slice() else {
        panic!("{}", flat(&history));
    };
    assert!(removal.kind == ChangeKind::Deleted, "{}", flat(&removal));
    assert!(added.kind == ChangeKind::Added, "{}", flat(&added));
    assert_eq!(
        (added.added, added.removed),
        (Some(2), Some(0)),
        "{}",
        flat(&added)
    );
    assert_eq!(
        (removal.added, removal.removed),
        (Some(0), Some(2)),
        "{}",
        flat(&removal)
    );
}

#[test]
fn a_rename_is_followed_with_both_names() {
    let worktree = Worktree::new();
    worktree.commit_file("old.txt", "a\nb\n", "Add old.txt");
    worktree.git(&["mv", "old.txt", "new.txt"]);
    worktree.commit_file("new.txt", "a\nb\nc\n", "Rename and extend");
    let history = worktree.file_history(&request("new.txt", false, None, 50));
    assert_eq!(
        subjects_of(&history.entries),
        ["Rename and extend", "Add old.txt"]
    );
    let [rename, added] = history.entries.as_slice() else {
        panic!("{}", flat(&history));
    };
    assert!(rename.kind == ChangeKind::Renamed, "{}", flat(&rename));
    assert_eq!(rename.path, "new.txt", "{}", flat(&rename));
    assert_eq!(
        rename.previous_path.as_deref(),
        Some("old.txt"),
        "{}",
        flat(&rename)
    );
    assert_eq!(
        (rename.added, rename.removed),
        (Some(1), Some(0)),
        "{}",
        flat(&rename)
    );
    assert_eq!(rename.paths, ["new.txt"], "{}", flat(&rename));
    assert!(added.kind == ChangeKind::Added, "{}", flat(&added));
    assert_eq!(added.path, "old.txt", "{}", flat(&added));
    assert_eq!(added.previous_path, None, "{}", flat(&added));
}

#[test]
fn a_history_from_an_older_commit_stops_there() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "one\n", "Root");
    let second = worktree.commit_file("a.txt", "one\ntwo\n", "Second");
    worktree.commit_file("a.txt", "one\ntwo\nthree\n", "Third");
    let history = worktree.file_history(&request("a.txt", false, Some(&second), 50));
    assert_eq!(subjects_of(&history.entries), ["Second", "Root"]);
    let history = worktree.file_history(&request("a.txt", false, None, 50));
    assert_eq!(subjects_of(&history.entries), ["Third", "Second", "Root"]);
}

#[test]
fn a_directory_history_lists_only_the_paths_under_it() {
    let worktree = Worktree::new();
    worktree.commit_file("docs/x.md", "x\n", "Add docs/x.md");
    worktree.commit_file("docs-old/y.md", "y\n", "Add docs-old/y.md");
    worktree.commit_file("docs/x.md", "x\nx2\n", "Touch docs/x.md");
    let history = worktree.file_history(&request("docs", true, None, 50));
    assert_eq!(
        subjects_of(&history.entries),
        ["Touch docs/x.md", "Add docs/x.md"]
    );
    assert_eq!(history.path, "docs", "{}", flat(&history));
    let [touch, added] = history.entries.as_slice() else {
        panic!("{}", flat(&history));
    };
    assert_eq!(touch.paths, ["docs/x.md"], "{}", flat(&touch));
    assert_eq!(touch.paths_total, 1, "{}", flat(&touch));
    assert_eq!(touch.path, "docs", "{}", flat(&touch));
    assert_eq!(touch.previous_path, None, "{}", flat(&touch));
    assert_eq!(
        (touch.added, touch.removed),
        (Some(1), Some(0)),
        "{}",
        flat(&touch)
    );
    assert!(added.kind == ChangeKind::Added, "{}", flat(&added));
}

#[test]
fn the_paths_of_a_directory_entry_are_capped_and_all_counted() {
    let worktree = Worktree::new();
    for number in 0..60 {
        worktree.write(&format!("docs/{number}.md"), "line\n");
    }
    worktree.commit_staged("Add sixty docs");
    let history = worktree.file_history(&request("docs", true, None, 50));
    let [entry] = history.entries.as_slice() else {
        panic!("{}", flat(&history));
    };
    assert_eq!(entry.paths.len(), MAX_HISTORY_PATHS, "{}", flat(&entry));
    assert_eq!(entry.paths_total, 60, "{}", flat(&entry));
    assert_eq!(entry.added, Some(60), "{}", flat(&entry));
    assert_eq!(entry.paths[0], "docs/0.md", "{}", flat(&entry));
}

#[test]
fn a_limit_cuts_the_entries_and_says_so() {
    let worktree = Worktree::new();
    for message in ["Root", "Second", "Third"] {
        worktree.commit_file("a.txt", &format!("{message}\n"), message);
    }
    let history = worktree.file_history(&request("a.txt", false, None, 2));
    assert_eq!(subjects_of(&history.entries), ["Third", "Second"]);
    assert!(history.has_more, "{}", flat(&history));
    let history = worktree.file_history(&request("a.txt", false, None, 3));
    assert!(!history.has_more, "{}", flat(&history));
    let history = worktree.file_history(&request("a.txt", false, None, 0));
    assert_eq!(history.entries.len(), 1, "{}", flat(&history));
    assert!(history.has_more, "{}", flat(&history));
}

#[test]
fn a_merge_that_resolved_a_conflict_is_listed_for_the_directory_without_paths() {
    let worktree = Worktree::new();
    worktree.commit_file("docs/x.md", "a\nb\nc\n", "Root docs");
    worktree.git(&["checkout", "--quiet", "-b", "side"]);
    worktree.commit_file("docs/x.md", "a\nside\nc\n", "Side edit");
    worktree.git(&["checkout", "--quiet", "main"]);
    worktree.commit_file("docs/x.md", "a\nmain\nc\n", "Main edit");
    let merge = worktree.git_allowed_to_fail(&["merge", "--quiet", "side"]);
    assert!(
        !merge.status.success(),
        "{}",
        flat(&String::from_utf8_lossy(&merge.stdout))
    );
    worktree.write("docs/x.md", "a\nresolved\nc\n");
    let merged = worktree.commit_staged("Merge side");
    let history = worktree.file_history(&request("docs", true, None, 50));
    assert_eq!(subjects_of(&history.entries)[0], "Merge side");
    let [merge, ..] = history.entries.as_slice() else {
        panic!("{}", flat(&history));
    };
    assert_eq!(merge.oid.0, merged, "{}", flat(&merge));
    assert!(merge.paths.is_empty(), "{}", flat(&merge));
    assert_eq!(merge.paths_total, 0, "{}", flat(&merge));
    assert!(merge.kind == ChangeKind::Modified, "{}", flat(&merge));
    // `--follow` hides the merge; what Git lists is what is reported.
    let history = worktree.file_history(&request("docs/x.md", false, None, 50));
    assert!(
        !subjects_of(&history.entries).contains(&"Merge side"),
        "{}",
        flat(&history)
    );
}

#[test]
fn a_binary_file_is_listed_without_counts() {
    let worktree = Worktree::new();
    worktree.commit_file_as(
        AUTHOR,
        EMAIL,
        "pic.bin",
        b"\x00\x01\x02\x03\n",
        "Add a picture",
        None,
    );
    let history = worktree.file_history(&request("pic.bin", false, None, 50));
    let [entry] = history.entries.as_slice() else {
        panic!("{}", flat(&history));
    };
    assert!(entry.binary, "{}", flat(&entry));
    assert_eq!(
        (entry.added, entry.removed),
        (None, None),
        "{}",
        flat(&entry)
    );
    assert!(entry.kind == ChangeKind::Added, "{}", flat(&entry));
}

#[test]
fn a_repository_without_a_commit_has_an_empty_history() {
    let fixture = Fixture::repo();
    let repo = fixture.path().join("repo");
    let history = file_history(
        &repo,
        &request("a.txt", false, None, 50),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(history.entries.is_empty(), "{}", flat(&history));
    assert!(!history.has_more, "{}", flat(&history));
    assert_eq!(history.path, "a.txt");
}

#[test]
fn a_path_or_id_that_cannot_be_walked_is_refused_before_git_runs() {
    // Not a repository: Git would fail on every call, so a refusal proves Git
    // never ran.
    let fixture = Fixture::empty();
    let nowhere = fixture.path().join("nowhere");
    fs::create_dir(&nowhere).unwrap();
    for bad in ["", "..", "/etc/passwd", "docs/../../elsewhere"] {
        let error = file_history(
            &nowhere,
            &request(bad, false, None, 50),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(
            matches!(error, HistoryError::Refused(_)),
            "{bad:?}: {}",
            flat(&error)
        );
    }
    let error = file_history(
        &nowhere,
        &request("a.txt", false, Some("9b78618"), 50),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(
        matches!(error, HistoryError::Refused(_)),
        "{}",
        flat(&error)
    );
    let error = file_history(
        &nowhere,
        &request("a.txt", false, Some("HEAD"), 50),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(
        matches!(error, HistoryError::Refused(_)),
        "{}",
        flat(&error)
    );
}

#[test]
fn a_path_holding_a_nul_is_refused() {
    let worktree = Worktree::new();
    let error = file_history(
        &worktree.repo,
        &HistoryRequest {
            path: GitPath::from_bytes(b"a\0b".to_vec()),
            directory: false,
            from: None,
            limit: 50,
        },
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(
        matches!(error, HistoryError::Refused(_)),
        "{}",
        flat(&error)
    );
}

#[test]
fn a_cancel_flag_set_beforehand_stops_before_git_runs() {
    let fixture = Fixture::empty();
    let nowhere = fixture.path().join("nowhere");
    fs::create_dir(&nowhere).unwrap();
    let error = file_history(
        &nowhere,
        &request("a.txt", false, None, 50),
        &AtomicBool::new(true),
    )
    .unwrap_err();
    assert!(matches!(error, HistoryError::Cancelled), "{}", flat(&error));
    assert_eq!(error.to_string(), "stopped");
}

/// Reads the hunk headers of `git log -L` the way Git prints them, for a
/// comparison with what the line history reports.
fn git_hunks(
    worktree: &Worktree,
    start: u32,
    end: u32,
    name: &str,
) -> Vec<(String, Vec<HunkRange>)> {
    let output = worktree.git(&[
        "log",
        "--format=%x01%H",
        "--no-color",
        &format!("-L{start},{end}:{name}"),
    ]);
    let mut hunks = Vec::new();
    let mut current: Option<(String, Vec<HunkRange>)> = None;
    for line in output.lines() {
        if let Some(oid) = line.strip_prefix('\x01') {
            if let Some(done) = current.take() {
                hunks.push(done);
            }
            current = Some((oid.to_string(), Vec::new()));
        } else if let Some(header) = line.strip_prefix("@@ ") {
            let mut sides = header.trim_end_matches(" @@").split(' ');
            let old = sides.next().unwrap();
            let new = sides.next().unwrap();
            let side = |text: &str| {
                let text = &text[1..];
                let mut parts = text.split(',');
                let start = parts.next().unwrap().parse().unwrap();
                let lines = parts.next().map_or(1, |lines| lines.parse().unwrap());
                (start, lines)
            };
            let (old_start, old_lines) = side(old);
            let (new_start, new_lines) = side(new);
            current.as_mut().unwrap().1.push(HunkRange {
                old_start,
                old_lines,
                new_start,
                new_lines,
            });
        }
    }
    if let Some(done) = current.take() {
        hunks.push(done);
    }
    hunks
}

#[test]
fn a_line_history_lists_the_commits_that_changed_the_range() {
    let worktree = Worktree::new();
    worktree.commit_file_dated(
        "a.txt",
        "one\ntwo\nthree\n",
        "Root",
        "2024-02-29T23:30:00-03:30",
    );
    worktree.commit_file("a.txt", "ONE\ntwo\nthree\n", "Shout one");
    let head = worktree.commit_file("a.txt", "ONE\ntwo\nTHREE\n", "Shout three");
    let history = worktree.line_history(&lines("a.txt", None, 1, 3, 50));
    assert!(!history.has_more, "{}", flat(&history));
    assert_eq!(
        subjects_of(&history.entries),
        ["Shout three", "Shout one", "Root"]
    );
    let [newer, ..] = history.entries.as_slice() else {
        panic!("{}", flat(&history));
    };
    assert_eq!(newer.oid.0, head, "{}", flat(&newer));
    assert_eq!(newer.short, head[..8], "{}", flat(&newer));
    assert_eq!(newer.author, AUTHOR, "{}", flat(&newer));
    assert_eq!(newer.author_email, EMAIL, "{}", flat(&newer));
    assert_eq!(newer.path, "a.txt", "{}", flat(&newer));
    assert_eq!(
        history.entries[2].date,
        "2024-02-29T23:30:00-03:30",
        "{}",
        flat(&history)
    );
    let ours: Vec<(String, Vec<HunkRange>)> = history
        .entries
        .iter()
        .map(|entry| (entry.oid.0.clone(), entry.hunks.clone()))
        .collect();
    assert_eq!(
        ours,
        git_hunks(&worktree, 1, 3, "a.txt"),
        "{}",
        flat(&history)
    );
    // Only the commits that touched lines 2..=2 — the one that touched line
    // 3 alone is not among them.
    let history = worktree.line_history(&lines("a.txt", None, 2, 2, 50));
    assert_eq!(subjects_of(&history.entries), ["Root"]);
}

#[test]
fn a_line_history_starts_from_the_old_side_of_a_rename() {
    let worktree = Worktree::new();
    worktree.commit_file("old.txt", "a\nb\n", "Add old.txt");
    let old = worktree.head();
    worktree.git(&["mv", "old.txt", "new.txt"]);
    worktree.commit_file("new.txt", "a\nb\nc\n", "Rename and extend");
    let history = worktree.line_history(&lines("old.txt", Some(&old), 1, 2, 50));
    assert_eq!(subjects_of(&history.entries), ["Add old.txt"]);
    assert_eq!(history.entries[0].path, "old.txt", "{}", flat(&history));
    let history = worktree.line_history(&lines("new.txt", None, 1, 3, 50));
    assert_eq!(
        subjects_of(&history.entries),
        ["Rename and extend", "Add old.txt"]
    );
    assert_eq!(history.entries[0].path, "new.txt", "{}", flat(&history));
    assert_eq!(history.entries[1].path, "old.txt", "{}", flat(&history));
}

#[test]
fn a_range_past_the_end_of_the_file_is_refused() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "one\ntwo\nthree\n", "Root");
    let error = line_history(
        &worktree.repo,
        &lines("a.txt", None, 2, 9, 50),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert_eq!(
        error,
        LineHistoryError::Range {
            start: 2,
            end: 9,
            lines: 3
        }
    );
    // A file without a trailing newline still has its last line.
    worktree.commit_file("nonl.txt", "a\nb", "No newline");
    assert!(
        line_history(
            &worktree.repo,
            &lines("nonl.txt", None, 2, 2, 50),
            &AtomicBool::new(false)
        )
        .is_ok()
    );
    assert!(matches!(
        line_history(
            &worktree.repo,
            &lines("nonl.txt", None, 3, 3, 50),
            &AtomicBool::new(false)
        ),
        Err(LineHistoryError::Range { lines: 2, .. })
    ));
}

#[test]
fn a_reversed_range_and_line_zero_are_refused() {
    let fixture = Fixture::empty();
    let nowhere = fixture.path().join("nowhere");
    fs::create_dir(&nowhere).unwrap();
    for (start, end) in [(4, 2), (0, 3), (0, 0)] {
        let error = line_history(
            &nowhere,
            &lines("a.txt", None, start, end, 50),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(
            matches!(error, LineHistoryError::Refused(_)),
            "{}",
            flat(&error)
        );
    }
    let error = line_history(
        &nowhere,
        &lines("../x", None, 1, 1, 50),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(
        matches!(error, LineHistoryError::Refused(_)),
        "{}",
        flat(&error)
    );
    let error = line_history(
        &nowhere,
        &lines("a.txt", Some("HEAD"), 1, 1, 50),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(
        matches!(error, LineHistoryError::Refused(_)),
        "{}",
        flat(&error)
    );
}

#[test]
fn a_directory_is_reported_missing_for_line_history() {
    let worktree = Worktree::new();
    worktree.commit_file("docs/x.md", "a\n", "Root");
    let error = line_history(
        &worktree.repo,
        &lines("docs", None, 1, 1, 50),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert_eq!(
        error,
        LineHistoryError::Missing {
            path: "docs".to_string()
        }
    );
}

#[test]
fn a_path_missing_at_the_commit_is_reported() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "one\n", "Root");
    worktree.commit_file("later.txt", "x\n", "Add later.txt");
    let root = worktree.git(&["rev-parse", "HEAD~1"]);
    for request in [
        lines("never.txt", None, 1, 1, 50),
        lines("later.txt", Some(&root), 1, 1, 50),
    ] {
        let error = line_history(&worktree.repo, &request, &AtomicBool::new(false)).unwrap_err();
        assert!(
            matches!(error, LineHistoryError::Missing { ref path } if path == request.path.as_str()),
            "{}",
            flat(&error)
        );
    }
}

#[test]
fn a_file_too_large_for_the_line_history_is_reported() {
    let worktree = Worktree::new();
    // One byte over what a blob read allows; Git reports the size and nothing
    // of it is read.
    worktree.commit_file("big.txt", &"line\n".repeat(3_400_000), "Add a big file");
    let error = line_history(
        &worktree.repo,
        &lines("big.txt", None, 1, 1, 50),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(
        matches!(error, LineHistoryError::TooLarge { size } if size == 17_000_000),
        "{}",
        flat(&error)
    );
}

#[test]
fn a_line_history_limit_cuts_the_entries_and_says_so() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "one\ntwo\n", "Root");
    worktree.commit_file("a.txt", "ONE\ntwo\n", "Second");
    worktree.commit_file("a.txt", "ONE\ntwo\nthree\n", "Third");
    let history = worktree.line_history(&lines("a.txt", None, 1, 2, 1));
    assert_eq!(history.entries.len(), 1, "{}", flat(&history));
    assert!(history.has_more, "{}", flat(&history));
    let history = worktree.line_history(&lines("a.txt", None, 1, 2, 10));
    assert!(!history.has_more, "{}", flat(&history));
}

#[test]
fn a_line_history_of_a_binary_file_has_no_hunks() {
    let worktree = Worktree::new();
    worktree.commit_file_as(
        AUTHOR,
        EMAIL,
        "pic.bin",
        b"\x00\x01\x02\x03\n",
        "Add a picture",
        None,
    );
    let history = worktree.line_history(&lines("pic.bin", None, 1, 1, 50));
    let [entry] = history.entries.as_slice() else {
        panic!("{}", flat(&history));
    };
    assert!(entry.hunks.is_empty(), "{}", flat(&entry));
    assert_eq!(entry.path, "pic.bin", "{}", flat(&entry));
    assert_eq!(entry.subject, "Add a picture");
}

#[test]
fn a_line_history_of_a_non_ascii_path_names_it() {
    let worktree = Worktree::new();
    worktree.commit_file("dir/中文 space.md", "x\n", "Add a doc");
    let history = worktree.line_history(&lines("dir/中文 space.md", None, 1, 1, 50));
    assert_eq!(
        history.entries[0].path,
        "dir/中文 space.md",
        "{}",
        flat(&history)
    );
    assert_eq!(
        history.entries[0].hunks,
        [HunkRange {
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: 1
        }],
        "{}",
        flat(&history)
    );
    let history = worktree.file_history(&request("dir/中文 space.md", false, None, 50));
    assert_eq!(
        history.entries[0].paths,
        ["dir/中文 space.md"],
        "{}",
        flat(&history)
    );
}

#[test]
fn a_line_history_in_a_repository_without_a_commit_is_refused() {
    let fixture = Fixture::repo();
    let repo = fixture.path().join("repo");
    let error = line_history(
        &repo,
        &lines("a.txt", None, 1, 1, 50),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(
        matches!(error, LineHistoryError::Refused(_)),
        "{}",
        flat(&error)
    );
}

#[test]
fn a_cancelled_line_history_is_stopped() {
    let fixture = Fixture::empty();
    let nowhere = fixture.path().join("nowhere");
    fs::create_dir(&nowhere).unwrap();
    let error = line_history(
        &nowhere,
        &lines("a.txt", None, 1, 1, 50),
        &AtomicBool::new(true),
    )
    .unwrap_err();
    assert!(
        matches!(error, LineHistoryError::Cancelled),
        "{}",
        flat(&error)
    );
    assert_eq!(error.to_string(), "stopped");
}
