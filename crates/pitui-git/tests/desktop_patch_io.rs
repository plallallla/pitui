//! Integration tests for moving patches across the repository boundary: a
//! working tree, a file, a selection of lines or a range of commits exported as
//! the bytes Git prints, and a patch imported into a throwaway repository —
//! applied or committed — with every refusal that comes before Git writes.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    rc::Rc,
};

use pitui_core::{CommitHash, DiffLineKind, GitPath, parse_file_patch};
use pitui_git::desktop::{
    DiffEnd,
    patch::{PatchContext, PatchOptions, PatchText, patch, untracked, untracked_patch},
    patch_io::{
        ChosenLines, CommitRange, ImportMode, ImportReport, MAX_PATCH_IO_BYTES, PatchError,
        PatchPath, PatchStatus, export_commits, export_file, export_selection, export_worktree,
        import, inspect,
    },
    select::{HunkSelection, LineSelection, SelectionError, SelectionSide},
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

    /// A Git command of the fixture run in `directory` with `input` on its
    /// stdin: Git's own answer, for the imports the tests make without the
    /// module.
    fn with_stdin(&self, directory: &Path, args: &[&str], input: &[u8]) -> Output {
        let mut command = self.command(directory);
        command.args(args).stdin(Stdio::piped());
        let mut child = command.spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }
}

/// A repository of a fixture, with a configuration of its own.
struct Worktree {
    fixture: Rc<Fixture>,
    repo: PathBuf,
}

impl Worktree {
    /// A repository on `main` at `<temp>/repo`, without any commit.
    fn new(fixture: Rc<Fixture>) -> Self {
        Self::at(fixture, "repo")
    }

    /// A repository on `main` at `<temp>/<name>`, without any commit.
    fn at(fixture: Rc<Fixture>, name: &str) -> Self {
        let repo = fixture.path().join(name);
        fs::create_dir(&repo).unwrap();
        fixture.text_in(&repo, &["init", "--quiet", "-b", "main"]);
        Self::configure(&fixture, &repo);
        Self { fixture, repo }
    }

    /// A clone of `source` at `<temp>/<name>`, at the commit `source` has made
    /// and clean.
    fn clone_of(source: &Worktree, name: &str) -> Self {
        let fixture = Rc::clone(&source.fixture);
        let repo = fixture.path().join(name);
        let (from, to) = (
            source.repo.to_string_lossy().to_string(),
            repo.to_string_lossy().to_string(),
        );
        fixture.text_in(fixture.path(), &["clone", "--quiet", &from, &to]);
        Self::configure(&fixture, &repo);
        Self { fixture, repo }
    }

    /// A repository on `main` whose first commit holds `name` with `contents`.
    fn with_file(fixture: Rc<Fixture>, name: &str, contents: impl AsRef<[u8]>) -> Self {
        let worktree = Self::new(fixture);
        worktree.write(name, contents);
        worktree.commit("initial");
        worktree
    }

    /// The files a test writes are the same bytes everywhere, nothing the host
    /// ignores is hidden from Git, and commits carry an identity of their own.
    fn configure(fixture: &Fixture, repo: &Path) {
        fixture.text_in(repo, &["config", "core.autocrlf", "false"]);
        fixture.text_in(repo, &["config", "user.name", AUTHOR]);
        fixture.text_in(repo, &["config", "user.email", EMAIL]);
        let ignores = fixture.ignores.to_string_lossy().to_string();
        fixture.text_in(repo, &["config", "core.excludesFile", ignores.as_str()]);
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
        self.commit_as(AUTHOR, message, false)
    }

    /// Stages everything and commits it as `author`, whose mail address is the
    /// repository's, empty when `empty` is set.
    fn commit_as(&self, author: &str, message: &str, empty: bool) -> String {
        self.git(&["add", "--all"]);
        let author = format!("{author} <{EMAIL}>");
        let mut command = self.fixture.command(&self.repo);
        command.args(["commit", "--quiet", "-m", message, "--author", &author]);
        if empty {
            command.arg("--allow-empty");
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

    /// The commits of `range`, oldest first.
    fn commits(&self, range: &str) -> Vec<String> {
        self.git(&["rev-list", "--reverse", range])
            .lines()
            .map(String::from)
            .collect()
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

    /// Every line of `git status --porcelain --untracked-files=all`.
    fn status_all(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.git_bytes(&[
            "status",
            "--porcelain",
            "--untracked-files=all",
        ]))
        .lines()
        .map(String::from)
        .collect()
    }

    /// `git format-patch --stdout` of `range`, the mailbox Git makes.
    fn mailbox(&self, range: &str) -> Vec<u8> {
        self.git_bytes(&["format-patch", "--stdout", range])
    }

    /// `git apply` of `patch` on the working tree, run by the fixture rather
    /// than the module: what a copy of the repository receives.
    fn apply_patch(&self, patch: &[u8]) -> Output {
        self.fixture
            .with_stdin(&self.repo, &["apply", "--whitespace=nowarn", "-"], patch)
    }

    /// Whether `git am` left a session directory behind.
    fn has_am_session(&self) -> bool {
        self.repo.join(".git").join("rebase-apply").exists()
    }

    /// The ends the view shows `name` on `side` between, as the desktop
    /// session works them out: the index against the working tree for a
    /// tracked path, the empty tree against the working tree for an untracked
    /// one, and `HEAD` (or the empty tree before the first commit) against
    /// the index for the Staged section.
    fn ends(&self, side: SelectionSide, name: &str) -> (DiffEnd, DiffEnd) {
        match side {
            SelectionSide::Stage | SelectionSide::Discard if self.status(name) == "??" => {
                (DiffEnd::EmptyTree, DiffEnd::Worktree)
            }
            SelectionSide::Stage | SelectionSide::Discard => (DiffEnd::Index, DiffEnd::Worktree),
            SelectionSide::Unstage => {
                let base = self
                    .fixture
                    .text_if(&self.repo, &["rev-parse", "--verify", "--quiet", "HEAD"])
                    .map(|head| DiffEnd::Commit(CommitHash(head)))
                    .unwrap_or(DiffEnd::EmptyTree);
                (base, DiffEnd::Index)
            }
        }
    }

    /// The patch the view shows for `name` on `side`, read the way the view
    /// reads it, with the lines the view numbers.
    fn view_patch(&self, side: SelectionSide, name: &str, context: PatchContext) -> PatchText {
        let (base, target) = self.ends(side, name);
        let path = GitPath::from(name);
        if matches!((&base, &target), (DiffEnd::EmptyTree, DiffEnd::Worktree)) {
            return untracked(&self.repo, &path).unwrap();
        }
        patch(
            &self.repo,
            &base,
            &target,
            &path,
            &PatchOptions {
                context,
                ignore_space: false,
            },
        )
        .unwrap()
    }

    /// What the view asks for: `hunks` selected on the patch it showed.
    fn chosen(
        &self,
        side: SelectionSide,
        name: &str,
        context: PatchContext,
        hunks: Vec<HunkSelection>,
    ) -> ChosenLines {
        let text = self.view_patch(side, name, context);
        let (base, target) = self.ends(side, name);
        ChosenLines {
            base,
            target,
            path: GitPath::from(name),
            options: PatchOptions {
                context,
                ignore_space: false,
            },
            selection: LineSelection { hunks },
            fingerprint: text.fingerprint(),
        }
    }
}

/// The patch options of the view at three lines of context.
fn options() -> PatchOptions {
    PatchOptions {
        context: PatchContext::Lines(3),
        ignore_space: false,
    }
}

/// A `PatchPath` as the tests spell them.
fn touched(path: &str, status: PatchStatus) -> PatchPath {
    PatchPath {
        path: GitPath::from(path),
        status,
    }
}

/// Whether `bytes` holds `needle` as it is, bytes that are not UTF-8 included.
fn has(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|window| window == needle)
}

/// The status with the index column left out: a change that was staged in the
/// source shows as unstaged in a copy that `git apply` made, since applying
/// leaves the index alone, and every other line is the same.
fn worktree_side(status: Vec<String>) -> Vec<String> {
    status
        .into_iter()
        .map(|line| match line.strip_prefix("M ") {
            Some(rest) => format!(" M{rest}"),
            None => line,
        })
        .collect()
}

/// A directory of the fixture holding `name` with `contents` and nothing else:
/// the old side of a patch, outside any repository.
fn plain_copy(fixture: &Fixture, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
    let directory = fixture.path().join("plain");
    let path = directory.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, contents).unwrap();
    directory
}

/// `git apply` of `patch` in `directory`, outside any repository.
fn apply_in(fixture: &Fixture, directory: &Path, patch: &[u8]) {
    let output = fixture.with_stdin(directory, &["apply", "--whitespace=nowarn", "-"], patch);
    assert!(
        output.status.success(),
        "git apply failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A selection of `lines` in hunk `hunk`.
fn hunk(hunk: usize, lines: Vec<usize>) -> HunkSelection {
    HunkSelection { hunk, lines }
}

/// The numbers the view gives the change lines of `text` in hunk `hunk` whose
/// kind is `kind` and whose content reads `wanted`, in the order the hunk prints
/// them; the numbers count the body lines of the hunk, which is what
/// `parse_file_patch` numbers.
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
fn three_changes(fixture: Rc<Fixture>) -> Worktree {
    let worktree = Worktree::with_file(fixture, "f.txt", twenty_lines());
    worktree.write("f.txt", twenty_lines_changed());
    worktree
}

/// A source repository of four commits — `base`, then `commit 1` to `commit 3`
/// by three authors — whose mailbox the import tests replay: `f.txt` gains a
/// line, changes one, then `a.txt` is added.
fn mailbox_source(fixture: Rc<Fixture>) -> Worktree {
    let source = Worktree::new(fixture);
    source.write("f.txt", "l1\n");
    let base = source.commit("base");
    source.write("f.txt", "l1\nl2\n");
    source.commit_as("One Author", "commit 1", false);
    source.write("f.txt", "l1\nL2\n");
    source.commit_as("Two Author", "commit 2", false);
    source.write("a.txt", "a\n");
    source.commit_as("Three Author", "commit 3", false);
    assert_eq!(source.commits(&format!("{base}..HEAD")).len(), 3);
    source
}

#[test]
fn exporting_the_worktree_replays_every_change_into_a_copy() {
    let fixture = Rc::new(Fixture::empty());
    let source = Worktree::new(Rc::clone(&fixture));
    for (name, contents) in [
        ("tracked.txt", "one\n"),
        ("staged.txt", "s\n"),
        ("gone.txt", "bye\n"),
    ] {
        source.write(name, contents);
    }
    source.commit("initial");
    // One change on each side of the index, a deletion, and two new files of
    // which one is binary and far from UTF-8.
    source.write("tracked.txt", "one\ntwo\n");
    source.write("staged.txt", "staged\n");
    source.git(&["add", "staged.txt"]);
    fs::remove_file(source.repo.join("gone.txt")).unwrap();
    source.write("nested/dir/new.txt", "brand new\n");
    let blob: Vec<u8> = vec![0, 1, 2, 0, b'b', 255, 254, 0];
    source.write("nested/dir/blob.bin", &blob);

    let exported = export_worktree(&source.repo).unwrap();
    assert_eq!(exported.commits, 0);
    assert_eq!(
        exported.paths,
        vec![
            touched("gone.txt", PatchStatus::Deleted),
            touched("staged.txt", PatchStatus::Modified),
            touched("tracked.txt", PatchStatus::Modified),
            touched("nested/dir/blob.bin", PatchStatus::Added),
            touched("nested/dir/new.txt", PatchStatus::Added),
        ]
    );
    let text = String::from_utf8_lossy(&exported.bytes);
    assert!(text.contains("GIT binary patch"), "{text}");
    assert!(text.contains("+++ b/nested/dir/new.txt"), "{text}");

    let copy = Worktree::clone_of(&source, "copy");
    let output = copy.apply_patch(&exported.bytes);
    assert!(
        output.status.success(),
        "git apply failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for name in [
        "tracked.txt",
        "staged.txt",
        "nested/dir/new.txt",
        "nested/dir/blob.bin",
    ] {
        assert_eq!(
            copy.worktree_bytes(name),
            source.worktree_bytes(name),
            "{name}"
        );
    }
    assert!(!copy.repo.join("gone.txt").exists());
    // Applying leaves the index alone: it holds what the commit holds.
    assert_eq!(copy.index_bytes("staged.txt"), b"s\n");
    assert_eq!(copy.index_bytes("tracked.txt"), b"one\n");
    assert_eq!(
        worktree_side(copy.status_all()),
        worktree_side(source.status_all())
    );
}

#[test]
fn exporting_the_worktree_of_an_unborn_branch_applies_to_an_empty_repository() {
    let fixture = Rc::new(Fixture::empty());
    let source = Worktree::new(Rc::clone(&fixture));
    source.write("a.txt", "a\n");
    source.git(&["add", "a.txt"]);
    source.write("dir/b.txt", "b\n");

    let exported = export_worktree(&source.repo).unwrap();
    assert_eq!(
        exported.paths,
        vec![
            touched("a.txt", PatchStatus::Added),
            touched("dir/b.txt", PatchStatus::Added)
        ]
    );

    let target = Worktree::at(Rc::clone(&fixture), "target");
    let output = target.apply_patch(&exported.bytes);
    assert!(
        output.status.success(),
        "git apply failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(target.worktree_bytes("a.txt"), b"a\n");
    assert_eq!(target.worktree_bytes("dir/b.txt"), b"b\n");
    assert_eq!(target.status_all(), vec!["?? a.txt", "?? dir/b.txt"]);
}

#[test]
fn exporting_a_clean_worktree_is_nothing_to_export() {
    let fixture = Rc::new(Fixture::empty());
    let worktree = Worktree::with_file(fixture, "f.txt", "x\n");
    let error = export_worktree(&worktree.repo).unwrap_err();
    assert!(matches!(error, PatchError::NothingToExport), "{error}");
    assert_eq!(
        error.command(),
        "git diff --binary --no-color --no-ext-diff --no-textconv <base> --"
    );
    assert_eq!(
        error.to_string(),
        "Nothing differs, so there is no patch to export"
    );
    assert_eq!(error.message(), error.to_string());
}

#[test]
fn exporting_one_file_is_what_git_diff_prints() {
    let fixture = Rc::new(Fixture::empty());
    let worktree = Worktree::with_file(Rc::clone(&fixture), "f.txt", "a\nb\nc\n");
    worktree.write("f.txt", "a\nB\nc\n");
    let head = || DiffEnd::Commit(CommitHash(worktree.head()));
    let path = GitPath::from("f.txt");

    let modified = export_file(
        &worktree.repo,
        &head(),
        &DiffEnd::Worktree,
        &path,
        &options(),
    )
    .unwrap();
    assert_eq!(modified.commits, 0);
    assert_eq!(
        modified.paths,
        vec![touched("f.txt", PatchStatus::Modified)]
    );
    assert_eq!(
        modified.bytes,
        worktree.git_bytes(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "HEAD",
            "--",
            "f.txt"
        ]),
        "{}",
        String::from_utf8_lossy(&modified.bytes)
    );
    // One line of context is one line of context.
    let narrow = PatchOptions {
        context: PatchContext::Lines(1),
        ignore_space: false,
    };
    let narrowed =
        export_file(&worktree.repo, &head(), &DiffEnd::Worktree, &path, &narrow).unwrap();
    assert_eq!(
        narrowed.bytes,
        worktree.git_bytes(&[
            "diff",
            "-U1",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "HEAD",
            "--",
            "f.txt"
        ])
    );

    // An untracked file is read from the working tree, as the view reads it.
    worktree.write("new.txt", "n\n");
    let added = export_file(
        &worktree.repo,
        &DiffEnd::EmptyTree,
        &DiffEnd::Worktree,
        &GitPath::from("new.txt"),
        &options(),
    )
    .unwrap();
    assert_eq!(added.paths, vec![touched("new.txt", PatchStatus::Added)]);
    assert_eq!(
        added.bytes,
        untracked_patch(
            &worktree.repo,
            &GitPath::from("new.txt"),
            MAX_PATCH_IO_BYTES
        )
        .unwrap()
        .text
        .into_bytes()
    );
    // It applies to a copy that lacks the file.
    let copy = Worktree::clone_of(&worktree, "copy");
    assert_eq!(inspect(&copy.repo, &added.bytes).unwrap().applies, Ok(()));

    // An unchanged file has nothing to export.
    let error = export_file(
        &worktree.repo,
        &head(),
        &DiffEnd::Worktree,
        &GitPath::from("other.txt"),
        &options(),
    )
    .unwrap_err();
    assert!(matches!(error, PatchError::NothingToExport), "{error}");
}

#[test]
fn exporting_an_untracked_binary_file_or_one_with_an_odd_name_keeps_git_as_its_author() {
    let fixture = Rc::new(Fixture::empty());
    let source = Worktree::with_file(Rc::clone(&fixture), "f.txt", "x\n");
    let blob: Vec<u8> = vec![0, 1, 2, 0, b'b', 255, 254, 0];
    source.write("blob.bin", &blob);
    source.write("with space.txt", "space\n");
    source.write("latin1.txt", b"caf\xe9\n");
    let exported = |name: &str| {
        export_file(
            &source.repo,
            &DiffEnd::EmptyTree,
            &DiffEnd::Worktree,
            &GitPath::from(name),
            &options(),
        )
        .unwrap()
    };

    // Binary content: Git's own `GIT binary patch`, which carries the bytes.
    let binary = exported("blob.bin");
    assert!(
        binary
            .bytes
            .starts_with(b"diff --git a/blob.bin b/blob.bin\n")
    );
    assert!(String::from_utf8_lossy(&binary.bytes).contains("GIT binary patch"));
    assert_eq!(binary.paths, vec![touched("blob.bin", PatchStatus::Added)]);

    // A name with a space gets the TAB Git ends such a header with.
    let spacey = exported("with space.txt");
    assert!(
        has(&spacey.bytes, b"+++ b/with space.txt\t\n"),
        "{}",
        String::from_utf8_lossy(&spacey.bytes)
    );
    assert_eq!(
        spacey.paths,
        vec![touched("with space.txt", PatchStatus::Added)]
    );

    // Bytes that are not UTF-8 are not replaced.
    let latin = exported("latin1.txt");
    assert!(has(&latin.bytes, b"+++ b/latin1.txt\n"));
    assert!(has(&latin.bytes, b"caf\xe9"));

    // Everything arrives in a copy byte for byte.
    let target = Worktree::clone_of(&source, "target");
    let whole = export_worktree(&source.repo).unwrap();
    assert_eq!(
        whole.paths,
        vec![
            touched("blob.bin", PatchStatus::Added),
            touched("latin1.txt", PatchStatus::Added),
            touched("with space.txt", PatchStatus::Added),
        ]
    );
    let preview = inspect(&target.repo, &whole.bytes).unwrap();
    assert_eq!(preview.paths, whole.paths);
    assert!(preview.binary);
    assert!(preview.applies.is_ok(), "{:?}", preview.applies);
    let report = import(&target.repo, &whole.bytes, ImportMode::Apply).unwrap();
    assert_eq!(report.paths, 3);
    assert_eq!(target.worktree_bytes("blob.bin"), blob);
    assert_eq!(target.worktree_bytes("with space.txt"), b"space\n");
    assert_eq!(target.worktree_bytes("latin1.txt"), b"caf\xe9\n");

    // A name that starts with a dash is fine in a patch read from the file.
    source.write("-dash.txt", "d\n");
    let dashed = export_file(
        &source.repo,
        &DiffEnd::EmptyTree,
        &DiffEnd::Worktree,
        &GitPath::from("-dash.txt"),
        &options(),
    )
    .unwrap();
    assert_eq!(dashed.paths, vec![touched("-dash.txt", PatchStatus::Added)]);

    // A binary one needs Git's diff, whose positions the name cannot be given
    // in: refused before Git runs.
    source.write("-dash.bin", b"\0dash\0");
    let error = export_file(
        &source.repo,
        &DiffEnd::EmptyTree,
        &DiffEnd::Worktree,
        &GitPath::from("-dash.bin"),
        &options(),
    )
    .unwrap_err();
    let PatchError::Git(failure) = &error else {
        panic!("expected a Git failure, got {error}")
    };
    assert_eq!(
        failure.command,
        "git diff --binary --no-color --no-ext-diff --no-textconv --no-index /dev/null <path>"
    );
    assert!(error.message().contains("starts with a dash"), "{error}");
    assert!(!failure.stderr.is_empty());
    // And the whole working tree cannot be exported while that file is in it.
    assert!(matches!(
        export_worktree(&source.repo).unwrap_err(),
        PatchError::Git(_)
    ));
}

#[test]
fn exporting_a_file_larger_than_the_limit_is_truncated_or_too_large() {
    let fixture = Rc::new(Fixture::empty());
    let worktree = Worktree::new(fixture);
    // 200,000 lines of 59 bytes: changed on every line, the diff is twice
    // the size, past the limit the reader stops at.
    let big: String = (0..200_000)
        .map(|number| format!("l{number:06} {}\n", "x".repeat(50)))
        .collect();
    worktree.write("big.txt", &big);
    worktree.commit("big");
    worktree.write("big.txt", big.replace("l", "L"));
    let head = DiffEnd::Commit(CommitHash(worktree.head()));

    let error = export_file(
        &worktree.repo,
        &head,
        &DiffEnd::Worktree,
        &GitPath::from("big.txt"),
        &options(),
    )
    .unwrap_err();
    assert!(matches!(error, PatchError::Truncated), "{error}");
    assert_eq!(
        error.command(),
        "git diff --binary --no-color --no-ext-diff --no-textconv <base> --"
    );
    assert!(error.message().contains("nothing was exported"), "{error}");

    // The whole-tree diff is read by one Git whose answer is capped at the
    // same limit; its failure names the command as it ran, `HEAD` by its id.
    let PatchError::Git(failure) = export_worktree(&worktree.repo).unwrap_err() else {
        panic!("expected a Git failure")
    };
    let head = worktree.head();
    assert!(
        failure.command.ends_with(&format!("--no-color {head} --")),
        "{}",
        failure.command
    );
    assert!(failure.stderr.contains("exceeded"), "{}", failure.stderr);
}

#[test]
fn exporting_a_selection_is_the_forward_patch_of_the_chosen_lines() {
    let fixture = Rc::new(Fixture::empty());
    let worktree = three_changes(Rc::clone(&fixture));
    let context = PatchContext::Lines(3);

    // Staging the change of the second hunk: applied to the file as the index
    // holds it, it makes the file with that change and no other.
    let text = worktree.view_patch(SelectionSide::Stage, "f.txt", context);
    let request = worktree.chosen(
        SelectionSide::Stage,
        "f.txt",
        context,
        vec![hunk(
            1,
            vec![
                lines_of(&text.text, 1, DiffLineKind::Deletion, "l10")[0],
                lines_of(&text.text, 1, DiffLineKind::Addition, "L10")[0],
            ],
        )],
    );
    let exported = export_selection(&worktree.repo, &request).unwrap();
    assert_eq!(exported.commits, 0);
    assert_eq!(
        exported.paths,
        vec![touched("f.txt", PatchStatus::Modified)]
    );
    let directory = plain_copy(&fixture, "f.txt", worktree.index_bytes("f.txt"));
    apply_in(&fixture, &directory, &exported.bytes);
    assert_eq!(
        fs::read(directory.join("f.txt")).unwrap(),
        twenty_lines().replace("l10\n", "L10\n").as_bytes()
    );

    // Unstaging the change of the third hunk, once everything is staged: the
    // same forward patch of the HEAD-to-index diff the view showed.
    worktree.git(&["add", "f.txt"]);
    let text = worktree.view_patch(SelectionSide::Unstage, "f.txt", context);
    let request = worktree.chosen(
        SelectionSide::Unstage,
        "f.txt",
        context,
        vec![hunk(
            2,
            vec![
                lines_of(&text.text, 2, DiffLineKind::Deletion, "l18")[0],
                lines_of(&text.text, 2, DiffLineKind::Addition, "L18")[0],
            ],
        )],
    );
    let exported = export_selection(&worktree.repo, &request).unwrap();
    let directory = plain_copy(&fixture, "f.txt", twenty_lines());
    apply_in(&fixture, &directory, &exported.bytes);
    assert_eq!(
        fs::read(directory.join("f.txt")).unwrap(),
        twenty_lines().replace("l18\n", "L18\n").as_bytes()
    );

    // A selection on an untracked file is an addition of the chosen lines.
    worktree.write("u.txt", twenty_lines());
    let text = worktree.view_patch(SelectionSide::Stage, "u.txt", context);
    let request = worktree.chosen(
        SelectionSide::Stage,
        "u.txt",
        context,
        vec![hunk(
            0,
            lines_of(&text.text, 0, DiffLineKind::Addition, "l10"),
        )],
    );
    let exported = export_selection(&worktree.repo, &request).unwrap();
    assert_eq!(exported.paths, vec![touched("u.txt", PatchStatus::Added)]);
    let directory = plain_copy(&fixture, "keep", "");
    apply_in(&fixture, &directory, &exported.bytes);
    assert_eq!(fs::read(directory.join("u.txt")).unwrap(), b"l10\n");

    // A selection made on a patch that changed since is stale.
    let mut stale = worktree.chosen(
        SelectionSide::Stage,
        "u.txt",
        context,
        vec![hunk(0, vec![0])],
    );
    stale.fingerprint ^= 1;
    let error = export_selection(&worktree.repo, &stale).unwrap_err();
    assert!(
        matches!(error, PatchError::Selection(SelectionError::Stale)),
        "{error}"
    );
    assert_eq!(
        error.command(),
        "git diff --unified=<context> <base> <target> -- <path>"
    );

    // A path Git cannot read is reported with the command that could not; the
    // request is made by hand since the view would have had no patch to show.
    let missing = ChosenLines {
        base: DiffEnd::EmptyTree,
        target: DiffEnd::Worktree,
        path: GitPath::from("missing.txt"),
        options: PatchOptions {
            context,
            ignore_space: false,
        },
        selection: LineSelection { hunks: vec![] },
        fingerprint: 0,
    };
    let error = export_selection(&worktree.repo, &missing).unwrap_err();
    let PatchError::Selection(SelectionError::Git(failure)) = &error else {
        panic!("expected a Git failure, got {error}")
    };
    assert_eq!(error.command(), failure.command);
    assert_eq!(failure.command, "read missing.txt");

    // A patch that is empty has nothing to export: `f.txt` was staged above,
    // so the index holds what the working tree does.
    let unchanged = ChosenLines {
        base: DiffEnd::Index,
        target: DiffEnd::Worktree,
        path: GitPath::from("f.txt"),
        ..missing.clone()
    };
    let error = export_selection(&worktree.repo, &unchanged).unwrap_err();
    assert!(matches!(error, PatchError::NothingToExport), "{error}");
}

#[test]
fn exporting_commits_writes_a_mailbox() {
    let fixture = Rc::new(Fixture::empty());
    let source = mailbox_source(fixture);
    let [base, first, second, third] = source.commits("HEAD").try_into().unwrap();
    let range = CommitRange::Since {
        base: CommitHash(base.clone()),
        tip: CommitHash(third.clone()),
    };

    let all = export_commits(&source.repo, &range).unwrap();
    let text = String::from_utf8_lossy(&all.bytes).to_string();
    assert_eq!(text.matches("Mon Sep 17 00:00:00 2001").count(), 3);
    assert_eq!(all.commits, 3);
    assert_eq!(
        inspect(&source.repo, &all.bytes).unwrap().subjects,
        ["commit 1", "commit 2", "commit 3"]
    );
    assert_eq!(
        all.paths,
        vec![
            touched("f.txt", PatchStatus::Modified),
            touched("a.txt", PatchStatus::Added)
        ]
    );
    assert!(text.contains("From: One Author <"), "{text}");
    assert!(text.contains(&format!("From {third} ")), "{text}");
    assert_eq!(all.bytes, source.mailbox(&format!("{base}..{third}")));

    // One commit is one entry, and it is the same entry.
    let one = export_commits(&source.repo, &CommitRange::One(CommitHash(third.clone()))).unwrap();
    assert_eq!(one.commits, 1);
    assert!(one.bytes.starts_with(format!("From {third} ").as_bytes()));
    assert_eq!(one.paths, vec![touched("a.txt", PatchStatus::Added)]);
    assert_eq!(
        inspect(&source.repo, &one.bytes).unwrap().subjects,
        ["commit 3"]
    );

    // A base that is not an ancestor of the tip, and one that is the tip.
    let error = export_commits(
        &source.repo,
        &CommitRange::Since {
            base: CommitHash(third.clone()),
            tip: CommitHash(first.clone()),
        },
    )
    .unwrap_err();
    assert!(matches!(error, PatchError::NotAncestor(_)), "{error}");
    assert_eq!(
        error.message(),
        format!("{third} is not an ancestor of {first}")
    );
    assert_eq!(error.command(), "git merge-base --is-ancestor <base> <tip>");
    let error = export_commits(
        &source.repo,
        &CommitRange::Since {
            base: CommitHash(second.clone()),
            tip: CommitHash(second.clone()),
        },
    )
    .unwrap_err();
    assert!(matches!(error, PatchError::NotAncestor(_)), "{error}");
    assert!(error.message().contains("same commit"), "{error}");

    // A short id is refused before Git runs, in the name of the command.
    let short = CommitHash(first.chars().take(7).collect());
    let error = export_commits(&source.repo, &CommitRange::One(short)).unwrap_err();
    assert!(matches!(error, PatchError::Git(_)), "{error}");
    assert_eq!(error.command(), "git format-patch --stdout");
    assert!(error.message().contains("full 40 or 64 digit"), "{error}");
}

#[test]
fn inspecting_a_mailbox_reads_it_and_asks_git_whether_it_applies() {
    let fixture = Rc::new(Fixture::empty());
    let source = mailbox_source(Rc::clone(&fixture));
    let base = CommitHash(source.commits("HEAD")[0].clone());
    let tip = CommitHash(source.head());
    let mailbox = export_commits(
        &source.repo,
        &CommitRange::Since {
            base: base.clone(),
            tip: tip.clone(),
        },
    )
    .unwrap();

    // A copy at the base commit takes the whole mailbox; one at the tip
    // already holds what it adds.
    let at_base = Worktree::clone_of(&source, "at_base");
    at_base.git(&["checkout", "--quiet", &base.0]);
    let preview = inspect(&at_base.repo, &mailbox.bytes).unwrap();
    assert_eq!(
        preview.paths,
        vec![
            touched("f.txt", PatchStatus::Modified),
            touched("a.txt", PatchStatus::Added)
        ]
    );
    assert_eq!(preview.subjects, ["commit 1", "commit 2", "commit 3"]);
    // `l2` and `a` added, `l2` removed, `L2` added.
    assert_eq!((preview.additions, preview.deletions), (3, 1));
    assert!(!preview.binary);
    assert_eq!(preview.applies, Ok(()));
    assert_eq!(preview.commits_cleanly, Ok(()));
    assert_eq!(preview, inspect(&at_base.repo, &mailbox.bytes).unwrap());

    let at_tip = Worktree::clone_of(&source, "at_tip");
    let preview = inspect(&at_tip.repo, &mailbox.bytes).unwrap();
    let Err(refused) = &preview.applies else {
        panic!("expected a refusal")
    };
    assert!(refused.contains("already exists"), "{refused}");
    let Err(refused) = &preview.commits_cleanly else {
        panic!("expected a refusal")
    };
    assert!(refused.contains("already exists"), "{refused}");
}

#[test]
fn inspecting_a_diff_reads_the_paths_of_every_kind() {
    let fixture = Rc::new(Fixture::empty());
    let worktree = Worktree::new(Rc::clone(&fixture));
    for (name, contents) in [
        ("old.txt", "same\n"),
        ("crlf.txt", "a\r\nb\r\nc\r\n"),
        ("blob.bin", "\0\x01old\0"),
        ("mode.txt", "m\n"),
        ("gone.txt", "bye\n"),
    ] {
        worktree.write(name, contents);
    }
    worktree.commit("initial");
    worktree.git(&["mv", "old.txt", "new.txt"]);
    worktree.write("crlf.txt", "a\r\nB\r\nc\r\n");
    worktree.write("blob.bin", b"\0\x01new\xff\xfe\0");
    worktree.git(&["rm", "--quiet", "gone.txt"]);
    worktree.write("empty.txt", "");
    worktree.write("with space.txt", "space\n");
    worktree.write("caf\u{e9}.txt", "unicode\n");
    worktree.git(&["add", "--all"]);
    // After the add, which would stage the file's own mode again.
    worktree.git(&["update-index", "--chmod=+x", "mode.txt"]);
    let patch = worktree.git_bytes(&["diff", "--cached", "--binary", "--no-color", "HEAD"]);
    let text = String::from_utf8_lossy(&patch).to_string();
    assert!(text.contains("rename from old.txt"), "{text}");
    assert!(text.contains("+++ b/with space.txt\t"), "{text}");
    assert!(text.contains("\"b/caf\\303\\251.txt\""), "{text}");

    let preview = inspect(&worktree.repo, &patch).unwrap();
    assert_eq!(
        preview.paths,
        vec![
            touched("blob.bin", PatchStatus::Modified),
            touched("caf\u{e9}.txt", PatchStatus::Added),
            touched("crlf.txt", PatchStatus::Modified),
            touched("empty.txt", PatchStatus::Added),
            touched("gone.txt", PatchStatus::Deleted),
            touched("mode.txt", PatchStatus::Modified),
            touched("new.txt", PatchStatus::Renamed),
            touched("with space.txt", PatchStatus::Added),
        ]
    );
    assert!(preview.binary);
    // `B`, `space` and `unicode` added, `b` and `bye` removed; a rename
    // without a change, a mode change, an empty file and a binary file add no
    // line.
    assert_eq!((preview.additions, preview.deletions), (3, 2));
    assert!(preview.subjects.is_empty());
    // The patch of what is staged does not apply to the index that holds it.
    let Err(refused) = &preview.commits_cleanly else {
        panic!("expected a refusal")
    };
    assert!(refused.contains("already exists"), "{refused}");

    // Headers that end with CRLF, a hunk whose lines read as headers, and a
    // mailbox whose commits touch one file twice.
    let crlf_headers = b"diff --git a/crlf.txt b/crlf.txt\r\nindex 1111111..2222222 100644\r\n--- a/crlf.txt\r\n+++ b/crlf.txt\r\n@@ -1,3 +1,3 @@\r\n a\r\n-b\r\n+B\r\n c\r\n";
    let preview = inspect(&worktree.repo, crlf_headers).unwrap();
    assert_eq!(
        preview.paths,
        vec![touched("crlf.txt", PatchStatus::Modified)]
    );
    assert_eq!((preview.additions, preview.deletions), (1, 1));
    let tricky = concat!(
        "diff --git a/list.txt b/list.txt\n",
        "new file mode 100644\n",
        "index 0000000..1111111\n",
        "--- /dev/null\n",
        "+++ b/list.txt\n",
        "@@ -0,0 +1,4 @@\n",
        "+diff --git a/fake.txt b/fake.txt\n",
        "+--- a/fake.txt\n",
        "+++++ b/fake.txt\n",
        "+@@ -1 +1 @@\n",
    );
    let preview = inspect(&worktree.repo, tricky.as_bytes()).unwrap();
    assert_eq!(preview.paths, vec![touched("list.txt", PatchStatus::Added)]);
    assert_eq!((preview.additions, preview.deletions), (4, 0));
    assert_eq!(preview.applies, Ok(()));
}

#[test]
fn inspecting_what_is_not_a_patch_or_too_large_fails_before_git_runs() {
    let fixture = Rc::new(Fixture::empty());
    let worktree = Worktree::with_file(fixture, "f.txt", "x\n");

    let error = inspect(&worktree.repo, b"not a patch at all\njust text\n").unwrap_err();
    assert!(matches!(error, PatchError::NotAPatch), "{error}");
    assert_eq!(error.command(), "git apply --check --whitespace=nowarn -");
    assert_eq!(
        error.to_string(),
        "The input holds no diff, so there is nothing to apply"
    );
    assert!(matches!(
        inspect(&worktree.repo, b"").unwrap_err(),
        PatchError::NotAPatch
    ));

    // A mailbox of commits that change nothing is no patch either.
    let empty = worktree.commit_as(AUTHOR, "nothing changed", true);
    let mailbox = worktree.mailbox(&format!("{empty}~1..{empty}"));
    assert!(mailbox.starts_with(b"From "));
    assert!(matches!(
        inspect(&worktree.repo, &mailbox).unwrap_err(),
        PatchError::NotAPatch
    ));

    let huge = vec![0u8; MAX_PATCH_IO_BYTES + 1];
    let error = inspect(&worktree.repo, &huge).unwrap_err();
    assert!(
        matches!(error, PatchError::TooLarge(size) if size == MAX_PATCH_IO_BYTES + 1),
        "{error}"
    );
    assert!(error.message().contains("16777217 bytes"), "{error}");
    assert_eq!(error.command(), "git apply --check --whitespace=nowarn -");
    assert!(matches!(
        import(&worktree.repo, &huge, ImportMode::Apply).unwrap_err(),
        PatchError::TooLarge(_)
    ));
    // Importing reads the patch before it decides what mode it is in.
    assert!(matches!(
        import(&worktree.repo, b"no patch here", ImportMode::Commit).unwrap_err(),
        PatchError::NotAPatch
    ));
}

#[test]
fn applying_a_patch_changes_the_files_and_leaves_the_index_alone() {
    let fixture = Rc::new(Fixture::empty());
    let source = Worktree::with_file(Rc::clone(&fixture), "f.txt", "a\nb\nc\n");
    source.write("f.txt", "a\nB\nc\n");
    source.write("new.txt", "n\n");
    let exported = export_worktree(&source.repo).unwrap();
    let target = Worktree::clone_of(&source, "target");
    assert_eq!(target.status_all(), Vec::<String>::new());

    let report = import(&target.repo, &exported.bytes, ImportMode::Apply).unwrap();
    assert_eq!(
        report,
        ImportReport {
            paths: 2,
            commits: Vec::new(),
            message: "Applied the patch to 2 files.".to_string(),
        }
    );
    assert_eq!(target.worktree_bytes("f.txt"), b"a\nB\nc\n");
    assert_eq!(target.worktree_bytes("new.txt"), b"n\n");
    assert_eq!(target.index_bytes("f.txt"), b"a\nb\nc\n");
    assert_eq!(target.status("f.txt"), " M");
    assert_eq!(target.status("new.txt"), "??");
    assert_eq!(target.head(), source.head());
    assert!(!target.has_am_session());
}

/// A copy of `source` with `main` moved back to `base`: where a mailbox of the
/// commits after it is replayed, and where `git am` advances `main` again.
fn at_base(source: &Worktree, base: &str) -> Worktree {
    let target = Worktree::clone_of(source, "at_base");
    target.git(&["reset", "--quiet", "--hard", base]);
    target
}

#[test]
fn committing_a_mailbox_keeps_the_author_and_the_message() {
    let fixture = Rc::new(Fixture::empty());
    let source = mailbox_source(Rc::clone(&fixture));
    let base = source.commits("HEAD")[0].clone();
    let tip = source.head();
    let mailbox = source.mailbox(&format!("{base}..{tip}"));
    let target = at_base(&source, &base);

    let report = import(&target.repo, &mailbox, ImportMode::Commit).unwrap();
    assert_eq!(report.paths, 2);
    let created: Vec<String> = report.commits.iter().map(|hash| hash.0.clone()).collect();
    assert_eq!(created, target.commits(&format!("{base}..HEAD")));
    assert!(
        created
            .iter()
            .all(|oid| oid.len() == 40 && oid.starts_with(|c: char| c.is_ascii_hexdigit()))
    );
    // Newest first, as `git log` prints them; the committer is the target's.
    assert_eq!(
        target.git(&["log", "--format=%an:%s", &format!("{base}..HEAD")]),
        "Three Author:commit 3\nTwo Author:commit 2\nOne Author:commit 1"
    );
    assert_eq!(target.git(&["log", "--format=%cn", "-1"]), AUTHOR);
    assert_eq!(target.worktree_bytes("f.txt"), b"l1\nL2\n");
    assert_eq!(target.worktree_bytes("a.txt"), b"a\n");
    assert_eq!(target.status_all(), Vec::<String>::new());
    assert!(!target.has_am_session());
}

#[test]
fn committing_a_diff_that_is_not_a_mailbox_is_refused_before_git_runs() {
    let fixture = Rc::new(Fixture::empty());
    let source = Worktree::with_file(Rc::clone(&fixture), "f.txt", "a\n");
    source.write("f.txt", "b\n");
    let diff = source.git_bytes(&["diff", "HEAD"]);
    assert!(diff.starts_with(b"diff --git"));
    let target = Worktree::clone_of(&source, "target");

    let error = import(&target.repo, &diff, ImportMode::Commit).unwrap_err();
    assert!(matches!(error, PatchError::NotAMailbox), "{error}");
    assert_eq!(error.command(), "git apply --check --whitespace=nowarn -");
    assert!(error.message().contains("not a mailbox"), "{error}");
    assert_eq!(target.head(), source.head());
    assert_eq!(target.status_all(), Vec::<String>::new());
    assert!(!target.has_am_session());

    // The same bytes are a patch for the working tree.
    let report = import(&target.repo, &diff, ImportMode::Apply).unwrap();
    assert_eq!(report.paths, 1);
    assert_eq!(target.worktree_bytes("f.txt"), b"b\n");
}

#[test]
fn importing_a_patch_that_does_not_apply_is_refused_and_changes_nothing() {
    let fixture = Rc::new(Fixture::empty());
    let source = Worktree::with_file(Rc::clone(&fixture), "f.txt", "a\nb\nc\n");
    source.write("f.txt", "a\nB\nc\n");
    let exported = export_worktree(&source.repo).unwrap();
    let target = Worktree::clone_of(&source, "target");
    target.write("f.txt", "something else\n");
    let (head, index) = (target.head(), target.index_bytes("f.txt"));

    let error = import(&target.repo, &exported.bytes, ImportMode::Apply).unwrap_err();
    let PatchError::Refused(stderr) = &error else {
        panic!("expected a refusal, got {error}")
    };
    assert!(stderr.contains("does not apply"), "{stderr}");
    assert_eq!(error.command(), "git apply --check --whitespace=nowarn -");
    assert!(
        error.message().starts_with("git apply refused the patch: "),
        "{error}"
    );
    assert_eq!(target.worktree_bytes("f.txt"), b"something else\n");
    assert_eq!(target.index_bytes("f.txt"), index);
    assert_eq!(target.head(), head);
    assert!(!target.has_am_session());

    // A mailbox whose second commit conflicts is refused the same way before
    // `git am` runs: the check reads a mailbox as a whole, entry after entry.
    let fixture = Rc::new(Fixture::empty());
    let source = mailbox_source(Rc::clone(&fixture));
    let base = source.commits("HEAD")[0].clone();
    let mailbox = source.mailbox(&format!("{base}..HEAD"));
    let target = at_base(&source, &base);
    // `commit 1` adds a line after `l1`; `commit 2` then changes a `l2` that
    // is no longer next to it.
    target.write("f.txt", "l1\nX2\n");
    target.git(&["add", "f.txt"]);
    let head = target.head();
    let error = import(&target.repo, &mailbox, ImportMode::Commit).unwrap_err();
    let PatchError::Refused(stderr) = &error else {
        panic!("expected a refusal, got {error}")
    };
    assert!(stderr.contains("does not apply"), "{stderr}");
    assert_eq!(target.head(), head);
    assert_eq!(target.worktree_bytes("f.txt"), b"l1\nX2\n");
    assert!(!target.repo.join("a.txt").exists());
    assert!(!target.has_am_session());
}

#[test]
fn a_mailbox_that_git_am_stops_on_is_aborted_and_the_repository_is_as_it_was() {
    // An empty commit in the middle of the mailbox: both checks pass, `git am`
    // commits the first entry and stops at the second.
    let fixture = Rc::new(Fixture::empty());
    let source = Worktree::new(Rc::clone(&fixture));
    source.write("f.txt", "l1\n");
    let base = source.commit("base");
    source.write("a.txt", "one\n");
    source.commit("commit 1");
    source.commit_as(AUTHOR, "commit 2 empty", true);
    source.write("a.txt", "one\ntwo\n");
    source.commit("commit 3");
    let mailbox = source.mailbox(&format!("{base}..HEAD"));
    let target = at_base(&source, &base);
    let (head, index) = (target.head(), target.index_bytes("f.txt"));
    assert_eq!(
        inspect(&target.repo, &mailbox).unwrap().commits_cleanly,
        Ok(())
    );

    let error = import(&target.repo, &mailbox, ImportMode::Commit).unwrap_err();
    let PatchError::Aborted(reason) = &error else {
        panic!("expected an abort, got {error}")
    };
    assert!(reason.contains("Applying: commit 1"), "{reason}");
    assert!(reason.contains("Patch is empty"), "{reason}");
    // The hints tell the user to continue a session that no longer exists.
    assert!(!reason.contains("hint:"), "{reason}");
    assert_eq!(error.command(), "git am --whitespace=nowarn");
    assert!(
        error
            .to_string()
            .starts_with("git am stopped and was aborted, so the repository is as it was: "),
        "{error}"
    );
    assert_eq!(target.head(), head);
    assert_eq!(target.index_bytes("f.txt"), index);
    assert!(!target.repo.join("a.txt").exists());
    assert_eq!(target.status_all(), Vec::<String>::new());
    assert!(!target.has_am_session());
}

#[test]
fn a_mailbox_on_a_dirty_index_is_aborted_and_the_index_stays_as_it_was() {
    // The check reads the index, where the preimage is; `git am` refuses a
    // dirty index before it starts, and leaves the session directory behind.
    let fixture = Rc::new(Fixture::empty());
    let source = Worktree::new(Rc::clone(&fixture));
    source.write("f.txt", "l1\nl2\n");
    let base = source.commit("base");
    source.write("f.txt", "l1\nL2\n");
    source.commit("commit 1");
    let mailbox = source.mailbox(&format!("{base}..HEAD"));
    let target = Worktree::clone_of(&source, "target");
    target.write("f.txt", "x\n");
    target.commit("changed");
    target.write("f.txt", "l1\nl2\n");
    target.git(&["add", "f.txt"]);
    let head = target.head();
    assert_eq!(target.status("f.txt"), "M ");

    let error = import(&target.repo, &mailbox, ImportMode::Commit).unwrap_err();
    let PatchError::Aborted(reason) = &error else {
        panic!("expected an abort, got {error}")
    };
    assert!(reason.contains("Dirty index"), "{reason}");
    assert_eq!(error.command(), "git am --whitespace=nowarn");
    assert_eq!(target.head(), head);
    assert_eq!(target.status("f.txt"), "M ");
    assert_eq!(target.index_bytes("f.txt"), b"l1\nl2\n");
    assert_eq!(target.worktree_bytes("f.txt"), b"l1\nl2\n");
    assert!(!target.has_am_session());
}

#[test]
fn a_path_outside_the_repository_is_refused_by_git_and_nothing_changes() {
    let fixture = Rc::new(Fixture::empty());
    let worktree = Worktree::with_file(Rc::clone(&fixture), "f.txt", "x\n");
    let escape = b"diff --git a/../escape.txt b/../escape.txt\nnew file mode 100644\nindex 0000000..e69de29\n--- /dev/null\n+++ b/../escape.txt\n@@ -0,0 +1 @@\n+escaped\n";
    let preview = inspect(&worktree.repo, escape).unwrap();
    let Err(refused) = &preview.applies else {
        panic!("expected a refusal")
    };
    assert!(refused.contains("invalid path"), "{refused}");

    let error = import(&worktree.repo, escape, ImportMode::Apply).unwrap_err();
    assert!(matches!(error, PatchError::Refused(_)), "{error}");
    assert!(!worktree.repo.join("escape.txt").exists());
    assert!(!fixture.path().join("escape.txt").exists());
    assert_eq!(worktree.status_all(), Vec::<String>::new());
}
