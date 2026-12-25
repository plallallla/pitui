//! Integration tests for line-level staging, unstaging and discarding: the lines
//! a view selected in one file's patch, applied to a throwaway repository by the
//! Git commands the client runs — and the refusals that come before Git writes.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use pitui_core::{CommitHash, DiffLineKind, GitPath, parse_file_patch};
use pitui_git::desktop::{
    DiffEnd,
    patch::{PatchContext, PatchOptions, PatchText, patch, untracked},
    select::{
        HunkSelection, LineSelection, SelectionError, SelectionReport, SelectionRequest,
        SelectionSide, apply,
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

    /// What a Git command printed, reporting what it said when it failed.
    fn bytes_in(&self, directory: &Path, args: &[&str]) -> Vec<u8> {
        let output = self.command(directory).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn text_in(&self, directory: &Path, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.bytes_in(directory, args))
            .trim()
            .to_string()
    }

    /// What a Git command printed when it succeeded, and `None` when it failed
    /// without being an error: a `HEAD` that does not resolve yet, for example.
    fn text_if(&self, directory: &Path, args: &[&str]) -> Option<String> {
        let output = self.command(directory).args(args).output().unwrap();
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

/// A repository in `<temp>/repo` with a configuration of its own: what the
/// selections are applied to.
struct Worktree {
    fixture: Fixture,
    repo: PathBuf,
}

impl Worktree {
    /// A repository on `main`, without any commit.
    fn new() -> Self {
        let fixture = Fixture::empty();
        let repo = fixture.path().join("repo");
        fs::create_dir(&repo).unwrap();
        fixture.text_in(&repo, &["init", "--quiet", "-b", "main"]);
        // The files a test writes are the same bytes everywhere, and nothing the
        // host ignores is hidden from Git.
        fixture.text_in(&repo, &["config", "core.autocrlf", "false"]);
        fixture.text_in(&repo, &["config", "user.name", AUTHOR]);
        fixture.text_in(&repo, &["config", "user.email", EMAIL]);
        let ignores = fixture.ignores.to_string_lossy().to_string();
        fixture.text_in(&repo, &["config", "core.excludesFile", ignores.as_str()]);
        Self { fixture, repo }
    }

    /// A repository on `main` whose first commit holds `name` with `contents`.
    fn with_file(name: &str, contents: impl AsRef<[u8]>) -> Self {
        let worktree = Self::new();
        worktree.write(name, contents);
        worktree.commit("initial");
        worktree
    }

    fn git(&self, args: &[&str]) -> String {
        self.fixture.text_in(&self.repo, args)
    }

    /// The bytes a Git command of the repository prints.
    fn git_bytes(&self, args: &[&str]) -> Vec<u8> {
        self.fixture.bytes_in(&self.repo, args)
    }

    /// Writes a file of the working tree with the bytes it is given.
    fn write(&self, name: &str, contents: impl AsRef<[u8]>) {
        let path = self.repo.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, contents).unwrap();
    }

    /// Stages everything and commits it as the identity of the repository.
    fn commit(&self, message: &str) -> String {
        self.git(&["add", "--all"]);
        let output = self
            .fixture
            .command(&self.repo)
            .args(["commit", "--quiet", "-m", message])
            .output()
            .unwrap();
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

    /// The bytes of `name` in the working tree.
    fn worktree_bytes(&self, name: &str) -> Vec<u8> {
        fs::read(self.repo.join(name)).unwrap()
    }

    /// The bytes of `name` as the index holds it.
    fn index_bytes(&self, name: &str) -> Vec<u8> {
        self.git_bytes(&["cat-file", "blob", &format!(":{name}")])
    }

    /// The two status columns of `name`, as `git status --porcelain` prints them
    /// before its path.
    fn status(&self, name: &str) -> String {
        let status = self.git_bytes(&["status", "--porcelain", "--", name]);
        String::from_utf8_lossy(status.get(..2).unwrap_or_default()).into_owned()
    }

    /// `git diff --cached` of `name` without its `index` line: what the index
    /// holds beyond `HEAD`.
    fn cached_diff(&self, name: &str) -> String {
        without_index(&self.git(&["diff", "--cached", "--", name]))
    }

    /// `git diff` of `name` without its `index` line: what the working tree
    /// holds beyond the index.
    fn worktree_diff(&self, name: &str) -> String {
        without_index(&self.git(&["diff", "--", name]))
    }

    /// The patch the view shows for `name` on `side`, read the way the view
    /// reads it, with the lines the view numbers.
    fn view_patch(&self, side: SelectionSide, name: &str, context: PatchContext) -> PatchText {
        let options = PatchOptions {
            context,
            ignore_space: false,
        };
        let path = GitPath::from(name);
        match side {
            SelectionSide::Stage | SelectionSide::Discard => {
                let text = patch(
                    &self.repo,
                    &DiffEnd::Index,
                    &DiffEnd::Worktree,
                    &path,
                    &options,
                )
                .unwrap();
                if text.text.is_empty() {
                    untracked(&self.repo, &path).unwrap()
                } else {
                    text
                }
            }
            // Before the first commit the view shows the Staged section against
            // the empty tree, which is the patch `apply` reads again too.
            SelectionSide::Unstage => {
                let base = self
                    .fixture
                    .text_if(&self.repo, &["rev-parse", "--verify", "--quiet", "HEAD"])
                    .map(|head| DiffEnd::Commit(CommitHash(head)))
                    .unwrap_or(DiffEnd::EmptyTree);
                patch(&self.repo, &base, &DiffEnd::Index, &path, &options).unwrap()
            }
        }
    }

    /// What the view asks for: `hunks` selected on the patch it showed.
    fn request(
        &self,
        side: SelectionSide,
        name: &str,
        context: PatchContext,
        hunks: Vec<HunkSelection>,
    ) -> SelectionRequest {
        let text = self.view_patch(side, name, context);
        SelectionRequest {
            side,
            path: GitPath::from(name),
            selection: LineSelection { hunks },
            context,
            fingerprint: text.fingerprint(),
        }
    }

    /// Where a discard keeps its patch.
    fn backup_dir(&self) -> PathBuf {
        self.fixture.path().join("backups")
    }

    /// Runs [`apply`] with a backup directory of the fixture's own.
    fn apply(&self, request: &SelectionRequest) -> Result<SelectionReport, SelectionError> {
        apply(&self.repo, request, Some(&self.backup_dir()))
    }

    /// Runs [`apply`] and reports what went wrong when it did.
    fn applied(&self, request: &SelectionRequest) -> SelectionReport {
        match self.apply(request) {
            Ok(report) => report,
            Err(error) => panic!("apply failed: {error}"),
        }
    }
}

/// A diff without its `index` line, which names blobs no test fixes.
fn without_index(diff: &str) -> String {
    diff.lines()
        .filter(|line| !line.starts_with("index "))
        .map(|line| format!("{line}\n"))
        .collect()
}

/// A selection of `lines` in hunk `hunk`.
fn hunk(hunk: usize, lines: Vec<usize>) -> HunkSelection {
    HunkSelection { hunk, lines }
}

/// The numbers the view gives the change lines of `text` in hunk `hunk` whose
/// kind is `kind` and whose content reads `wanted` (a `\r` the file ends its
/// lines with left out), in the order the hunk prints them. The numbers count
/// the body lines of the hunk with the `\ No newline at end of file` markers
/// left out, which is what `parse_file_patch` numbers.
fn lines_of(text: &str, hunk: usize, kind: DiffLineKind, wanted: &str) -> Vec<usize> {
    let patch = parse_file_patch(text).expect("the patch of one file");
    let lines = &patch.hunks[hunk].lines;
    let found: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.kind == kind && line.text.trim_end_matches('\r') == wanted)
        .map(|(index, _)| index)
        .collect();
    assert!(
        !found.is_empty(),
        "no {kind:?} line reading {wanted:?} in hunk {hunk}"
    );
    found
}

/// The first line [`lines_of`] finds.
fn line_of(text: &str, hunk: usize, kind: DiffLineKind, wanted: &str) -> usize {
    lines_of(text, hunk, kind, wanted)[0]
}

/// `l1` to `l20`, one per line.
fn twenty_lines() -> String {
    (1..=20).map(|number| format!("l{number}\n")).collect()
}

/// [`twenty_lines`] with the second, the tenth and the eighteenth line changed,
/// far enough apart that Git prints three hunks at three lines of context.
fn twenty_lines_changed() -> String {
    twenty_lines()
        .replace("l2\n", "L2\n")
        .replace("l10\n", "L10\n")
        .replace("l18\n", "L18\n")
}

/// A repository with `f.txt` committed as [`twenty_lines`] and changed to
/// [`twenty_lines_changed`] in the working tree, nothing staged.
fn three_changes() -> Worktree {
    let worktree = Worktree::with_file("f.txt", twenty_lines());
    worktree.write("f.txt", twenty_lines_changed());
    worktree
}

/// Whether `name` is the name of a backup: `<YYYYMMDD-HHMMSS>-<16 hex digits>.patch`.
fn is_backup_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 8 + 1 + 6 + 1 + 16 + 6
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[8] == b'-'
        && bytes[9..15].iter().all(u8::is_ascii_digit)
        && bytes[15] == b'-'
        && bytes[16..32]
            .iter()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && &bytes[32..] == b".patch"
}

#[test]
fn staging_a_subset_stages_those_lines_and_no_others() {
    let worktree = three_changes();
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Stage, "f.txt", context);
    // Three hunks, and the change of the second one is `-l10` and `+L10`.
    assert_eq!(text.text.matches("@@ -").count(), 3, "{}", text.text);
    let request = worktree.request(
        SelectionSide::Stage,
        "f.txt",
        context,
        vec![hunk(
            1,
            vec![
                line_of(&text.text, 1, DiffLineKind::Deletion, "l10"),
                line_of(&text.text, 1, DiffLineKind::Addition, "L10"),
            ],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.side, SelectionSide::Stage);
    assert_eq!(report.path, GitPath::from("f.txt"));
    assert_eq!(report.lines, 2);
    assert_eq!(report.hunks, 1);
    assert_eq!(report.message, "Staged 2 lines of f.txt");
    assert_eq!(report.backup, None);
    // Only the tenth line is staged; the other two changes stay in the working
    // tree, and the working tree itself is not touched.
    assert_eq!(
        worktree.index_bytes("f.txt"),
        twenty_lines().replace("l10\n", "L10\n").as_bytes()
    );
    assert_eq!(
        worktree.worktree_bytes("f.txt"),
        twenty_lines_changed().as_bytes()
    );
    assert_eq!(worktree.status("f.txt"), "MM");
    assert_eq!(
        worktree.cached_diff("f.txt"),
        "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -7,7 +7,7 @@ l6\n l7\n l8\n \
         l9\n-l10\n+L10\n l11\n l12\n l13\n"
    );
    assert_eq!(worktree.worktree_diff("f.txt").matches("@@ -").count(), 2);
}

#[test]
fn unstaging_a_subset_takes_those_lines_back_out_of_the_index() {
    let worktree = three_changes();
    worktree.git(&["add", "f.txt"]);
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Unstage, "f.txt", context);
    let request = worktree.request(
        SelectionSide::Unstage,
        "f.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Deletion, "l2"),
                line_of(&text.text, 0, DiffLineKind::Addition, "L2"),
            ],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.side, SelectionSide::Unstage);
    assert_eq!(report.lines, 2);
    assert_eq!(report.hunks, 1);
    assert_eq!(report.message, "Unstaged 2 lines of f.txt");
    assert_eq!(report.backup, None);
    // The index is back at the second line and keeps the other two changes; the
    // working tree keeps all three.
    assert_eq!(
        worktree.index_bytes("f.txt"),
        twenty_lines()
            .replace("l10\n", "L10\n")
            .replace("l18\n", "L18\n")
            .as_bytes()
    );
    assert_eq!(
        worktree.worktree_bytes("f.txt"),
        twenty_lines_changed().as_bytes()
    );
    assert_eq!(worktree.status("f.txt"), "MM");
    assert_eq!(worktree.cached_diff("f.txt").matches("-l").count(), 2);
    assert_eq!(worktree.worktree_diff("f.txt").matches("+L").count(), 1);
}

#[test]
fn discarding_a_subset_restores_those_lines_and_keeps_a_backup() {
    let worktree = three_changes();
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Discard, "f.txt", context);
    let request = worktree.request(
        SelectionSide::Discard,
        "f.txt",
        context,
        vec![hunk(
            2,
            vec![
                line_of(&text.text, 2, DiffLineKind::Deletion, "l18"),
                line_of(&text.text, 2, DiffLineKind::Addition, "L18"),
            ],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.side, SelectionSide::Discard);
    assert_eq!(report.lines, 2);
    assert_eq!(report.hunks, 1);
    assert_eq!(report.message, "Discarded 2 lines of f.txt");
    // The working tree is back at the eighteenth line and keeps the other two
    // changes; the index never changed.
    assert_eq!(
        worktree.worktree_bytes("f.txt"),
        twenty_lines()
            .replace("l2\n", "L2\n")
            .replace("l10\n", "L10\n")
            .as_bytes()
    );
    assert_eq!(worktree.index_bytes("f.txt"), twenty_lines().as_bytes());
    assert_eq!(worktree.status("f.txt"), " M");

    // The backup is the patch that was applied, named for the moment and the
    // patch. It is built the way round it was applied — the working tree is its
    // old side, the line that comes back is added and the one that goes is
    // removed — so applying it in reverse brings the discarded lines back.
    let backup = report.backup.expect("a discard keeps a backup");
    assert_eq!(backup.parent(), Some(worktree.backup_dir().as_path()));
    let name = backup.file_name().unwrap().to_string_lossy().to_string();
    assert!(is_backup_name(&name), "{name}");
    assert_eq!(
        without_index(&fs::read_to_string(&backup).unwrap()),
        "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -15,6 +15,6 @@ l14\n l15\n \
         l16\n l17\n+l18\n-L18\n l19\n l20\n"
    );
    worktree.git(&["apply", "-R", backup.to_string_lossy().as_ref()]);
    assert_eq!(
        worktree.worktree_bytes("f.txt"),
        twenty_lines_changed().as_bytes()
    );
}

#[test]
fn a_subset_of_an_untracked_file_is_staged_into_the_index() {
    let worktree = Worktree::new();
    worktree.write("new.txt", "alpha\nbeta\ngamma\n");
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Stage, "new.txt", context);
    assert!(text.text.contains("new file mode 100644"), "{}", text.text);
    let request = worktree.request(
        SelectionSide::Stage,
        "new.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Addition, "alpha"),
                line_of(&text.text, 0, DiffLineKind::Addition, "gamma"),
            ],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.message, "Staged 2 lines of new.txt");
    assert_eq!(worktree.index_bytes("new.txt"), b"alpha\ngamma\n");
    assert_eq!(worktree.worktree_bytes("new.txt"), b"alpha\nbeta\ngamma\n");
    assert_eq!(worktree.status("new.txt"), "AM");
    assert_eq!(
        worktree.cached_diff("new.txt"),
        "diff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ \
         b/new.txt\n@@ -0,0 +1,2 @@\n+alpha\n+gamma\n"
    );
    assert_eq!(
        worktree.worktree_diff("new.txt"),
        "diff --git a/new.txt b/new.txt\n--- a/new.txt\n+++ b/new.txt\n@@ -1,2 +1,3 @@\n \
         alpha\n+beta\n gamma\n"
    );
}

#[test]
fn a_subset_of_a_deleted_file_is_staged_as_a_modification() {
    let worktree = Worktree::with_file("gone.txt", "one\ntwo\nthree\n");
    fs::remove_file(worktree.repo.join("gone.txt")).unwrap();
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Stage, "gone.txt", context);
    assert!(
        text.text.contains("deleted file mode 100644"),
        "{}",
        text.text
    );
    let request = worktree.request(
        SelectionSide::Stage,
        "gone.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Deletion, "two")],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.message, "Staged 1 line of gone.txt");
    // Two lines are left, so the file is modified in the index rather than gone
    // from it, and deleted in the working tree.
    assert_eq!(worktree.index_bytes("gone.txt"), b"one\nthree\n");
    assert_eq!(worktree.status("gone.txt"), "MD");
    assert_eq!(
        worktree.cached_diff("gone.txt"),
        "diff --git a/gone.txt b/gone.txt\n--- a/gone.txt\n+++ b/gone.txt\n@@ -1,3 +1,2 @@\n \
         one\n-two\n three\n"
    );

    // The two lines left are the whole deletion now, the patch Git printed,
    // header and all, and the file is gone from the index.
    let text = worktree.view_patch(SelectionSide::Stage, "gone.txt", context);
    assert!(
        text.text.contains("deleted file mode 100644"),
        "{}",
        text.text
    );
    let request = worktree.request(
        SelectionSide::Stage,
        "gone.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Deletion, "one"),
                line_of(&text.text, 0, DiffLineKind::Deletion, "three"),
            ],
        )],
    );
    assert_eq!(
        worktree.applied(&request).message,
        "Staged 2 lines of gone.txt"
    );
    assert_eq!(worktree.status("gone.txt"), "D ");
    assert!(
        worktree
            .cached_diff("gone.txt")
            .contains("deleted file mode")
    );
}

#[test]
fn a_file_with_crlf_lines_is_staged_byte_for_byte() {
    let worktree = Worktree::with_file("crlf.txt", "one\r\ntwo\r\nthree\r\n");
    worktree.write("crlf.txt", "one\r\nTWO\r\nthree\r\n");
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Stage, "crlf.txt", context);
    assert!(text.text.contains("+TWO\r\n"), "{}", text.text);
    // Only the added line: the removed one stays, as the context it now is.
    let request = worktree.request(
        SelectionSide::Stage,
        "crlf.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Addition, "TWO")],
        )],
    );

    worktree.applied(&request);

    assert_eq!(
        worktree.index_bytes("crlf.txt"),
        b"one\r\ntwo\r\nTWO\r\nthree\r\n"
    );
    assert_eq!(
        worktree.worktree_bytes("crlf.txt"),
        b"one\r\nTWO\r\nthree\r\n"
    );

    // The removed line is the one change left, and staging it makes the file in
    // the index the file in the working tree, down to every `\r`.
    let text = worktree.view_patch(SelectionSide::Stage, "crlf.txt", context);
    assert!(text.text.contains("-two\r\n"), "{}", text.text);
    let request = worktree.request(
        SelectionSide::Stage,
        "crlf.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Deletion, "two")],
        )],
    );
    worktree.applied(&request);
    assert_eq!(worktree.index_bytes("crlf.txt"), b"one\r\nTWO\r\nthree\r\n");
    assert_eq!(worktree.status("crlf.txt"), "M ");
    assert_eq!(worktree.worktree_diff("crlf.txt"), "");
}

#[test]
fn a_file_without_a_trailing_newline_stages_and_discards_its_whole_hunk() {
    let context = PatchContext::Lines(3);
    // The last line ends without a newline on both sides, and the marker behind
    // the context line stays the last line of the hunk.
    let worktree = Worktree::with_file("end.txt", "a\nb\nc");
    worktree.write("end.txt", "a\nB\nc");
    let text = worktree.view_patch(SelectionSide::Stage, "end.txt", context);
    assert!(
        text.text.ends_with(" c\n\\ No newline at end of file\n"),
        "{}",
        text.text
    );
    let request = worktree.request(
        SelectionSide::Stage,
        "end.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Deletion, "b"),
                line_of(&text.text, 0, DiffLineKind::Addition, "B"),
            ],
        )],
    );

    worktree.applied(&request);

    assert_eq!(worktree.index_bytes("end.txt"), b"a\nB\nc");
    assert_eq!(worktree.status("end.txt"), "M ");

    // Discarding the same change puts the working tree back, still without a
    // newline.
    let worktree = Worktree::with_file("end.txt", "a\nb\nc");
    worktree.write("end.txt", "a\nB\nc");
    let text = worktree.view_patch(SelectionSide::Discard, "end.txt", context);
    let request = worktree.request(
        SelectionSide::Discard,
        "end.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Deletion, "b"),
                line_of(&text.text, 0, DiffLineKind::Addition, "B"),
            ],
        )],
    );
    worktree.applied(&request);
    assert_eq!(worktree.worktree_bytes("end.txt"), b"a\nb\nc");
    assert_eq!(worktree.status("end.txt"), "");
}

#[test]
fn a_selection_that_straddles_the_last_line_is_refused_and_nothing_is_applied() {
    // The old file ends without a newline; the new one has a line after the
    // last one, so the last line gains one.
    let context = PatchContext::Lines(3);
    let worktree = Worktree::with_file("end.txt", "a\nb\nc");
    worktree.write("end.txt", "a\nb\nc\nd");
    let text = worktree.view_patch(SelectionSide::Stage, "end.txt", context);
    assert!(
        text.text
            .contains("-c\n\\ No newline at end of file\n+c\n+d\n"),
        "{}",
        text.text
    );
    let added = |wanted: &str| line_of(&text.text, 0, DiffLineKind::Addition, wanted);
    let removed = |wanted: &str| line_of(&text.text, 0, DiffLineKind::Deletion, wanted);
    let refused = |lines: Vec<usize>| {
        let request = worktree.request(
            SelectionSide::Stage,
            "end.txt",
            context,
            vec![hunk(0, lines)],
        );
        let error = worktree.apply(&request).unwrap_err();
        assert_eq!(
            error.to_string(),
            "The last line of the file changes its line ending here; stage the whole hunk \
             instead."
        );
    };
    // The added lines without the removed one: it would become context, its
    // marker would say the new file ends there, and lines follow it.
    refused(vec![added("c")]);
    refused(vec![added("d")]);
    refused(vec![added("c"), added("d")]);
    assert_eq!(worktree.index_bytes("end.txt"), b"a\nb\nc");
    assert_eq!(worktree.status("end.txt"), " M");

    // The removed line with the added one that replaces it only gains the last
    // line its newline; the whole hunk is the change the working tree has.
    let request = worktree.request(
        SelectionSide::Stage,
        "end.txt",
        context,
        vec![hunk(0, vec![removed("c"), added("c")])],
    );
    assert_eq!(worktree.applied(&request).lines, 2);
    assert_eq!(worktree.index_bytes("end.txt"), b"a\nb\nc\n");

    let worktree = Worktree::with_file("end.txt", "a\nb\nc");
    worktree.write("end.txt", "a\nb\nc\nd");
    let text = worktree.view_patch(SelectionSide::Stage, "end.txt", context);
    let request = worktree.request(
        SelectionSide::Stage,
        "end.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Deletion, "c"),
                line_of(&text.text, 0, DiffLineKind::Addition, "c"),
                line_of(&text.text, 0, DiffLineKind::Addition, "d"),
            ],
        )],
    );
    assert_eq!(worktree.applied(&request).lines, 3);
    assert_eq!(worktree.index_bytes("end.txt"), b"a\nb\nc\nd");
    assert_eq!(worktree.status("end.txt"), "M ");
}

#[test]
fn a_fingerprint_of_another_patch_is_stale() {
    let worktree = three_changes();
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Stage, "f.txt", context);
    let mut request = worktree.request(
        SelectionSide::Stage,
        "f.txt",
        context,
        vec![hunk(
            1,
            vec![line_of(&text.text, 1, DiffLineKind::Addition, "L10")],
        )],
    );
    request.fingerprint ^= 1;

    let error = worktree.apply(&request).unwrap_err();

    assert!(matches!(error, SelectionError::Stale), "{error}");
    assert_eq!(
        error.to_string(),
        "The file changed since its patch was read; nothing was applied"
    );
    assert_eq!(worktree.index_bytes("f.txt"), twenty_lines().as_bytes());
    assert_eq!(worktree.status("f.txt"), " M");
}

#[test]
fn a_file_changed_since_the_view_read_it_is_stale() {
    let worktree = three_changes();
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Stage, "f.txt", context);
    let request = worktree.request(
        SelectionSide::Stage,
        "f.txt",
        context,
        vec![hunk(
            1,
            vec![line_of(&text.text, 1, DiffLineKind::Addition, "L10")],
        )],
    );
    // A change far from the selected lines still changes the patch.
    worktree.write("f.txt", twenty_lines_changed().replace("l20\n", "L20\n"));

    let error = worktree.apply(&request).unwrap_err();

    assert!(matches!(error, SelectionError::Stale), "{error}");
    assert_eq!(worktree.index_bytes("f.txt"), twenty_lines().as_bytes());
    assert_eq!(worktree.status("f.txt"), " M");
    // The patch as it is now, with the last line's change joined to the hunk
    // before it, applies.
    let text = worktree.view_patch(SelectionSide::Stage, "f.txt", context);
    assert!(text.text.contains("+L20\n"), "{}", text.text);
    assert_eq!(text.text.matches("@@ -").count(), 3, "{}", text.text);
    let request = worktree.request(
        SelectionSide::Stage,
        "f.txt",
        context,
        vec![hunk(
            1,
            vec![line_of(&text.text, 1, DiffLineKind::Addition, "L10")],
        )],
    );
    assert_eq!(worktree.applied(&request).message, "Staged 1 line of f.txt");
}

#[test]
fn a_binary_file_is_whole_file_only() {
    let mut before = vec![0u8];
    before.extend(1..=8);
    let mut after = vec![0u8];
    after.extend((1..=8).rev());
    let worktree = Worktree::with_file("blob.bin", &before);
    worktree.write("blob.bin", &after);
    let request = worktree.request(
        SelectionSide::Stage,
        "blob.bin",
        PatchContext::Lines(3),
        vec![hunk(0, vec![0])],
    );

    let error = worktree.apply(&request).unwrap_err();

    assert!(
        matches!(&error, SelectionError::WholeFileOnly(reason) if reason.contains("binary")),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        "The file is binary, so its changes can only be applied as a whole."
    );
    assert_eq!(worktree.index_bytes("blob.bin"), before);
    assert_eq!(worktree.status("blob.bin"), " M");
}

#[test]
fn a_file_with_bytes_that_are_not_utf8_is_whole_file_only() {
    // The patch shows the byte that is not UTF-8 replaced; applying that would
    // write the replacement into the file.
    let worktree = Worktree::with_file("latin1.txt", b"caf\xe9 one\n");
    worktree.write("latin1.txt", b"caf\xe9 two\n");
    let request = worktree.request(
        SelectionSide::Stage,
        "latin1.txt",
        PatchContext::Lines(3),
        vec![hunk(0, vec![0])],
    );

    let error = worktree.apply(&request).unwrap_err();

    assert!(
        matches!(&error, SelectionError::WholeFileOnly(reason) if reason.contains("UTF-8")),
        "{error}"
    );
    assert_eq!(worktree.index_bytes("latin1.txt"), b"caf\xe9 one\n");
    assert_eq!(worktree.status("latin1.txt"), " M");
}

#[test]
fn a_staged_rename_is_whole_file_only_for_unstaging() {
    let worktree = Worktree::with_file("old.txt", "same\n");
    worktree.git(&["mv", "old.txt", "new.txt"]);
    let request = worktree.request(
        SelectionSide::Unstage,
        "new.txt",
        PatchContext::Lines(3),
        vec![hunk(0, vec![0])],
    );

    let error = worktree.apply(&request).unwrap_err();

    assert!(
        matches!(&error, SelectionError::WholeFileOnly(reason) if reason.contains("renamed")),
        "{error}"
    );
    assert_eq!(worktree.status("old.txt"), "D ");
    assert_eq!(worktree.status("new.txt"), "A ");
}

#[test]
fn apply_whitespace_fix_does_not_rewrite_the_lines() {
    let worktree = Worktree::with_file("ws.txt", "keep\n");
    worktree.git(&["config", "apply.whitespace", "fix"]);
    worktree.write("ws.txt", "keep\nnew   \n");
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Stage, "ws.txt", context);
    assert!(text.text.contains("+new   \n"), "{}", text.text);
    let request = worktree.request(
        SelectionSide::Stage,
        "ws.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Addition, "new   ")],
        )],
    );

    worktree.applied(&request);

    // The trailing spaces are in the index exactly as they are in the file.
    assert_eq!(worktree.index_bytes("ws.txt"), b"keep\nnew   \n");
    assert_eq!(worktree.status("ws.txt"), "M ");
}

#[test]
fn repeated_lines_are_told_apart_by_their_position() {
    let worktree = Worktree::with_file("rep.txt", "a\nx\nb\nx\nc\n");
    worktree.write("rep.txt", "a\ny\nb\ny\nc\n");
    let context = PatchContext::Lines(3);
    // Two removed lines that read the same and two added ones; the second of
    // each is selected.
    let text = worktree.view_patch(SelectionSide::Stage, "rep.txt", context);
    let removed = lines_of(&text.text, 0, DiffLineKind::Deletion, "x");
    let added = lines_of(&text.text, 0, DiffLineKind::Addition, "y");
    assert_eq!((removed.len(), added.len()), (2, 2));
    let request = worktree.request(
        SelectionSide::Stage,
        "rep.txt",
        context,
        vec![hunk(0, vec![removed[1], added[1]])],
    );

    worktree.applied(&request);

    assert_eq!(worktree.index_bytes("rep.txt"), b"a\nx\nb\ny\nc\n");
    assert_eq!(worktree.worktree_bytes("rep.txt"), b"a\ny\nb\ny\nc\n");

    // The first of each is the other half.
    let text = worktree.view_patch(SelectionSide::Stage, "rep.txt", context);
    let removed = lines_of(&text.text, 0, DiffLineKind::Deletion, "x");
    let added = lines_of(&text.text, 0, DiffLineKind::Addition, "y");
    let request = worktree.request(
        SelectionSide::Stage,
        "rep.txt",
        context,
        vec![hunk(0, vec![removed[0], added[0]])],
    );
    worktree.applied(&request);
    assert_eq!(worktree.index_bytes("rep.txt"), b"a\ny\nb\ny\nc\n");
    assert_eq!(worktree.status("rep.txt"), "M ");
}

#[test]
fn a_patch_without_context_applies_with_unidiff_zero() {
    let worktree = three_changes();
    let context = PatchContext::Lines(0);
    let text = worktree.view_patch(SelectionSide::Stage, "f.txt", context);
    assert!(text.text.contains("\n-l10\n+L10\n"), "{}", text.text);
    let request = worktree.request(
        SelectionSide::Stage,
        "f.txt",
        context,
        vec![hunk(
            1,
            vec![line_of(&text.text, 1, DiffLineKind::Deletion, "l10")],
        )],
    );

    assert_eq!(worktree.applied(&request).message, "Staged 1 line of f.txt");

    assert_eq!(
        worktree.index_bytes("f.txt"),
        twenty_lines().replace("l10\n", "").as_bytes()
    );
}

#[test]
fn a_whole_file_patch_applies() {
    let worktree = three_changes();
    let context = PatchContext::WholeFile;
    let text = worktree.view_patch(SelectionSide::Stage, "f.txt", context);
    assert_eq!(text.text.matches("@@ -").count(), 1, "{}", text.text);
    let request = worktree.request(
        SelectionSide::Stage,
        "f.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Deletion, "l10"),
                line_of(&text.text, 0, DiffLineKind::Addition, "L10"),
            ],
        )],
    );

    assert_eq!(
        worktree.applied(&request).message,
        "Staged 2 lines of f.txt"
    );

    assert_eq!(
        worktree.index_bytes("f.txt"),
        twenty_lines().replace("l10\n", "L10\n").as_bytes()
    );
}

#[test]
fn an_empty_selection_is_refused_before_git_runs() {
    let worktree = three_changes();
    let request = worktree.request(
        SelectionSide::Stage,
        "f.txt",
        PatchContext::Lines(3),
        vec![],
    );

    let error = worktree.apply(&request).unwrap_err();

    assert!(matches!(error, SelectionError::Empty), "{error}");
    assert_eq!(worktree.index_bytes("f.txt"), twenty_lines().as_bytes());
}

#[test]
fn a_context_line_cannot_be_selected() {
    let worktree = three_changes();
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Stage, "f.txt", context);
    let request = worktree.request(
        SelectionSide::Stage,
        "f.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Context, "l1")],
        )],
    );

    let error = worktree.apply(&request).unwrap_err();

    assert!(
        matches!(&error, SelectionError::NotMappable(reason) if reason.contains("context line")),
        "{error}"
    );
    assert_eq!(worktree.index_bytes("f.txt"), twenty_lines().as_bytes());
}

#[test]
fn an_unborn_head_unstages_lines_of_a_staged_new_file() {
    let worktree = Worktree::new();
    worktree.write("f.txt", "one\ntwo\nthree\n");
    worktree.git(&["add", "f.txt"]);
    let context = PatchContext::Lines(3);
    // Before the first commit the view shows the Staged section against the
    // empty tree, as a patch that creates the file.
    let text = worktree.view_patch(SelectionSide::Unstage, "f.txt", context);
    assert!(text.text.contains("new file mode 100644"), "{}", text.text);
    let request = worktree.request(
        SelectionSide::Unstage,
        "f.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Addition, "two")],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.message, "Unstaged 1 line of f.txt");
    // The index keeps the other two lines, and the working tree is not touched.
    assert_eq!(worktree.index_bytes("f.txt"), b"one\nthree\n");
    assert_eq!(worktree.worktree_bytes("f.txt"), b"one\ntwo\nthree\n");
    assert_eq!(worktree.status("f.txt"), "AM");
    // What the index holds is what Git shows of it against the empty tree, which
    // is the patch the view reads again, byte for byte.
    let path = GitPath::from("f.txt");
    let options = PatchOptions {
        context,
        ignore_space: false,
    };
    let regenerated = patch(
        &worktree.repo,
        &DiffEnd::EmptyTree,
        &DiffEnd::Index,
        &path,
        &options,
    )
    .unwrap();
    assert_eq!(
        without_index(&regenerated.text),
        "diff --git a/f.txt b/f.txt\nnew file mode 100644\n--- /dev/null\n+++ b/f.txt\n@@ -0,0 +1,2 \
         @@\n+one\n+three\n"
    );
    assert_eq!(
        worktree
            .view_patch(SelectionSide::Unstage, "f.txt", context)
            .text,
        regenerated.text
    );
    // And it is what Git itself prints of the index before the first commit,
    // which is a diff against the empty tree.
    assert_eq!(
        worktree.cached_diff("f.txt"),
        without_index(&regenerated.text)
    );
}

#[test]
fn a_subset_of_a_staged_new_file_is_unstaged_from_the_index() {
    let worktree = Worktree::with_file("keep.txt", "kept\n");
    worktree.write("new.txt", "alpha\nbeta\ngamma\n");
    worktree.git(&["add", "new.txt"]);
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Unstage, "new.txt", context);
    assert!(text.text.contains("new file mode 100644"), "{}", text.text);
    let request = worktree.request(
        SelectionSide::Unstage,
        "new.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Addition, "beta")],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.message, "Unstaged 1 line of new.txt");
    assert_eq!(report.lines, 1);
    assert_eq!(report.hunks, 1);
    assert_eq!(report.backup, None);
    // The index holds the other two lines, at their positions, and the working
    // tree still holds all three.
    assert_eq!(worktree.index_bytes("new.txt"), b"alpha\ngamma\n");
    assert_eq!(worktree.worktree_bytes("new.txt"), b"alpha\nbeta\ngamma\n");
    assert_eq!(worktree.status("new.txt"), "AM");
    assert_eq!(
        worktree.cached_diff("new.txt"),
        "diff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ \
         -0,0 +1,2 @@\n+alpha\n+gamma\n"
    );
    assert_eq!(
        worktree.worktree_diff("new.txt"),
        "diff --git a/new.txt b/new.txt\n--- a/new.txt\n+++ b/new.txt\n@@ -1,2 +1,3 @@\n alpha\n\
         +beta\n gamma\n"
    );
}

#[test]
fn unstaging_every_line_of_a_staged_new_file_takes_it_out_of_the_index() {
    let worktree = Worktree::with_file("keep.txt", "kept\n");
    worktree.write("new.txt", "alpha\nbeta\ngamma\n");
    worktree.git(&["add", "new.txt"]);
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Unstage, "new.txt", context);
    let request = worktree.request(
        SelectionSide::Unstage,
        "new.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Addition, "alpha"),
                line_of(&text.text, 0, DiffLineKind::Addition, "beta"),
                line_of(&text.text, 0, DiffLineKind::Addition, "gamma"),
            ],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.message, "Unstaged 3 lines of new.txt");
    // The file is out of the index altogether and untracked again; the working
    // tree is not touched.
    assert_eq!(worktree.git(&["ls-files", "--", "new.txt"]), "");
    assert_eq!(worktree.status("new.txt"), "??");
    assert_eq!(worktree.worktree_bytes("new.txt"), b"alpha\nbeta\ngamma\n");
    assert_eq!(worktree.cached_diff("new.txt"), "");
}

#[test]
fn a_subset_of_an_untracked_file_is_discarded_from_the_working_tree() {
    let worktree = Worktree::with_file("keep.txt", "kept\n");
    let before = b"alpha\nbeta\ngamma\n";
    worktree.write("new.txt", before);
    let context = PatchContext::Lines(3);
    // An untracked file is shown as a patch that creates it, which is what the
    // discard is made of: the reverse of such a patch would be refused by Git
    // whenever lines remain.
    let text = worktree.view_patch(SelectionSide::Discard, "new.txt", context);
    assert!(text.text.contains("new file mode 100644"), "{}", text.text);
    let request = worktree.request(
        SelectionSide::Discard,
        "new.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Addition, "beta")],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.message, "Discarded 1 line of new.txt");
    assert_eq!(worktree.worktree_bytes("new.txt"), b"alpha\ngamma\n");
    assert_eq!(worktree.status("new.txt"), "??");
    assert_eq!(worktree.git(&["ls-files", "--", "new.txt"]), "");

    // The backup is the patch that was applied, and it describes the discard on
    // its own: applied forward to a copy of the file as it was, outside any
    // repository, it makes the file as it is now.
    let backup = report.backup.expect("a discard keeps a backup");
    let backup = backup.to_string_lossy().to_string();
    assert_eq!(
        without_index(&fs::read_to_string(&backup).unwrap()),
        "diff --git a/new.txt b/new.txt\n--- a/new.txt\n+++ b/new.txt\n@@ -1,3 +1,2 @@\n alpha\n\
         -beta\n gamma\n"
    );
    let copy = worktree.fixture.path().join("copy");
    fs::create_dir(&copy).unwrap();
    fs::write(copy.join("new.txt"), before).unwrap();
    let output = worktree
        .fixture
        .command(&copy)
        .args(["apply", "--whitespace=nowarn", backup.as_str()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git apply failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(copy.join("new.txt")).unwrap(), b"alpha\ngamma\n");
    // In reverse it brings the line back where it was.
    worktree.git(&["apply", "-R", backup.as_str()]);
    assert_eq!(worktree.worktree_bytes("new.txt"), before);
}

#[test]
fn a_subset_of_a_staged_deletion_is_unstaged_back_into_the_index() {
    let worktree = Worktree::with_file("gone.txt", "one\ntwo\nthree\n");
    fs::remove_file(worktree.repo.join("gone.txt")).unwrap();
    worktree.git(&["add", "--", "gone.txt"]);
    assert_eq!(worktree.status("gone.txt"), "D ");
    let context = PatchContext::Lines(3);
    // The index holds nothing of the file, so the patch that unstages lines of
    // its deletion is one that creates it anew out of the selected lines.
    let text = worktree.view_patch(SelectionSide::Unstage, "gone.txt", context);
    assert!(
        text.text.contains("deleted file mode 100644"),
        "{}",
        text.text
    );
    let request = worktree.request(
        SelectionSide::Unstage,
        "gone.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Deletion, "two")],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.message, "Unstaged 1 line of gone.txt");
    // The index holds that one line, which is a modification of the file `HEAD`
    // holds; the working tree still has no file.
    assert_eq!(worktree.index_bytes("gone.txt"), b"two\n");
    assert!(!worktree.repo.join("gone.txt").exists());
    assert_eq!(worktree.status("gone.txt"), "MD");
    assert_eq!(
        worktree.cached_diff("gone.txt"),
        "diff --git a/gone.txt b/gone.txt\n--- a/gone.txt\n+++ b/gone.txt\n@@ -1,3 +1 @@\n-one\n \
         two\n-three\n"
    );

    // What is left of the deletion is a modification now; unstaging every line of
    // it puts the whole file back into the index, which is the deletion undone.
    let text = worktree.view_patch(SelectionSide::Unstage, "gone.txt", context);
    assert_eq!(text.text.matches("@@ -").count(), 1, "{}", text.text);
    let request = worktree.request(
        SelectionSide::Unstage,
        "gone.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Deletion, "one"),
                line_of(&text.text, 0, DiffLineKind::Deletion, "three"),
            ],
        )],
    );
    assert_eq!(
        worktree.applied(&request).message,
        "Unstaged 2 lines of gone.txt"
    );
    assert_eq!(worktree.index_bytes("gone.txt"), b"one\ntwo\nthree\n");
    assert_eq!(worktree.cached_diff("gone.txt"), "");
    // Nothing is staged any more; the deletion is the working tree's alone.
    assert_eq!(worktree.status("gone.txt"), " D");
}

#[test]
fn unstaging_one_of_two_added_lines_keeps_the_other_staged_where_it_is() {
    let worktree = Worktree::with_file("f.txt", "l1\nl2\nl3\nl4\nl5\n");
    worktree.write("f.txt", "l1\nINS1\nl2\nINS2\nl3\nl4\nl5\n");
    worktree.git(&["add", "f.txt"]);
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Unstage, "f.txt", context);
    assert_eq!(text.text.matches("@@ -").count(), 1, "{}", text.text);
    assert!(text.text.contains("\n+INS1\n"), "{}", text.text);
    assert!(text.text.contains("\n+INS2\n"), "{}", text.text);
    // Only the second addition is unstaged; the first one stays staged, at the
    // position it has in the file, which a reverse of the staging patch would
    // have lost.
    let request = worktree.request(
        SelectionSide::Unstage,
        "f.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Addition, "INS2")],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.message, "Unstaged 1 line of f.txt");
    assert_eq!(worktree.index_bytes("f.txt"), b"l1\nINS1\nl2\nl3\nl4\nl5\n");
    assert_eq!(
        worktree.worktree_bytes("f.txt"),
        b"l1\nINS1\nl2\nINS2\nl3\nl4\nl5\n"
    );
    assert_eq!(worktree.status("f.txt"), "MM");
    assert_eq!(
        worktree.cached_diff("f.txt"),
        "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1,4 +1,5 @@\n l1\n+INS1\n l2\n \
         l3\n l4\n"
    );
    assert_eq!(
        worktree.worktree_diff("f.txt"),
        "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1,6 +1,7 @@\n l1\n INS1\n \
         l2\n+INS2\n l3\n l4\n l5\n"
    );
}

#[test]
fn discarding_only_the_removed_line_of_a_replacement_brings_it_back() {
    let worktree = Worktree::with_file("f.txt", "l1\nl2\nl3\n");
    worktree.write("f.txt", "l1\nL2\nl3\n");
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Discard, "f.txt", context);
    assert!(
        text.text.contains("\n l1\n-l2\n+L2\n l3\n"),
        "{}",
        text.text
    );
    // The hunk has a removed line and the one added in its place; only the
    // removal is discarded, so the removed line comes back and the added one
    // stays.
    let request = worktree.request(
        SelectionSide::Discard,
        "f.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Deletion, "l2")],
        )],
    );

    let report = worktree.applied(&request);

    assert_eq!(report.message, "Discarded 1 line of f.txt");
    assert_eq!(worktree.worktree_bytes("f.txt"), b"l1\nl2\nL2\nl3\n");
    assert_eq!(worktree.index_bytes("f.txt"), b"l1\nl2\nl3\n");
    assert_eq!(worktree.status("f.txt"), " M");
    assert_eq!(
        worktree.worktree_diff("f.txt"),
        "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n@@ -1,3 +1,4 @@\n l1\n l2\n+L2\n \
         l3\n"
    );
    // The backup, applied in reverse, takes the line out again.
    let backup = report.backup.expect("a discard keeps a backup");
    worktree.git(&["apply", "-R", backup.to_string_lossy().as_ref()]);
    assert_eq!(worktree.worktree_bytes("f.txt"), b"l1\nL2\nl3\n");
}

#[test]
fn a_patch_without_context_unstages_and_discards_with_unidiff_zero() {
    let context = PatchContext::Lines(0);
    let worktree = three_changes();
    worktree.git(&["add", "f.txt"]);
    // A replacement printed without context: the hunk the unstage applies holds
    // the two lines the other way round, at the same position.
    let text = worktree.view_patch(SelectionSide::Unstage, "f.txt", context);
    assert!(text.text.contains("\n-l2\n+L2\n"), "{}", text.text);
    let request = worktree.request(
        SelectionSide::Unstage,
        "f.txt",
        context,
        vec![hunk(
            0,
            vec![
                line_of(&text.text, 0, DiffLineKind::Deletion, "l2"),
                line_of(&text.text, 0, DiffLineKind::Addition, "L2"),
            ],
        )],
    );
    assert_eq!(
        worktree.applied(&request).message,
        "Unstaged 2 lines of f.txt"
    );
    assert_eq!(
        worktree.index_bytes("f.txt"),
        twenty_lines()
            .replace("l10\n", "L10\n")
            .replace("l18\n", "L18\n")
            .as_bytes()
    );

    // A removal printed without context has nothing on its new side, so the
    // hunk that discards it names the line the restored one goes after.
    let worktree = Worktree::with_file("f.txt", "l1\nl2\nl3\nl4\n");
    worktree.write("f.txt", "l1\nl3\nl4\n");
    let text = worktree.view_patch(SelectionSide::Discard, "f.txt", context);
    assert!(
        text.text.contains("@@ -2 +1,0 @@") && text.text.contains("\n-l2\n"),
        "{}",
        text.text
    );
    let request = worktree.request(
        SelectionSide::Discard,
        "f.txt",
        context,
        vec![hunk(
            0,
            vec![line_of(&text.text, 0, DiffLineKind::Deletion, "l2")],
        )],
    );
    assert_eq!(
        worktree.applied(&request).message,
        "Discarded 1 line of f.txt"
    );
    assert_eq!(worktree.worktree_bytes("f.txt"), b"l1\nl2\nl3\nl4\n");
    assert_eq!(worktree.status("f.txt"), "");
}

#[test]
fn a_path_outside_the_worktree_is_refused_before_git_runs() {
    let worktree = three_changes();
    let request = SelectionRequest {
        side: SelectionSide::Stage,
        path: GitPath::from("../f.txt"),
        selection: LineSelection {
            hunks: vec![hunk(0, vec![0])],
        },
        context: PatchContext::Lines(3),
        fingerprint: 0,
    };

    let error = worktree.apply(&request).unwrap_err();

    assert!(matches!(error, SelectionError::Git(_)), "{error}");
    assert_eq!(worktree.index_bytes("f.txt"), twenty_lines().as_bytes());
}

#[cfg(unix)]
#[test]
fn a_discard_git_cannot_write_is_refused_with_the_backup_kept() {
    use std::os::unix::fs::PermissionsExt;
    let worktree = three_changes();
    let context = PatchContext::Lines(3);
    let text = worktree.view_patch(SelectionSide::Discard, "f.txt", context);
    let request = worktree.request(
        SelectionSide::Discard,
        "f.txt",
        context,
        vec![hunk(
            1,
            vec![
                line_of(&text.text, 1, DiffLineKind::Deletion, "l10"),
                line_of(&text.text, 1, DiffLineKind::Addition, "L10"),
            ],
        )],
    );
    // Git writes a file by replacing it, so a directory it cannot write in is
    // what makes the apply fail where its check passed.
    fs::set_permissions(&worktree.repo, fs::Permissions::from_mode(0o555)).unwrap();

    let result = worktree.apply(&request);

    fs::set_permissions(&worktree.repo, fs::Permissions::from_mode(0o755)).unwrap();
    let error = result.unwrap_err();
    assert!(
        matches!(&error, SelectionError::Refused(stderr) if !stderr.trim().is_empty()),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .starts_with("git apply refused the patch: "),
        "{error}"
    );
    // Nothing was applied, and the backup is there to show what would have been.
    assert_eq!(
        worktree.worktree_bytes("f.txt"),
        twenty_lines_changed().as_bytes()
    );
    let backups: Vec<PathBuf> = fs::read_dir(worktree.backup_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
}
