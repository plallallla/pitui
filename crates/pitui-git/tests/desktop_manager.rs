//! Integration tests for the repository manager's Git boundary: the summary of
//! one repository, creating a repository where none is, and finding repositories
//! under a source root — each against a throwaway directory.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use pitui_core::{BranchName, CommitHash};
use pitui_git::desktop::{
    discovery::{self, Head},
    init::{InitError, InitOptions, init},
    scan::{ScanError, ScanHit, ScanHitKind, ScanLimits, ScanOutcome, scan},
    summary::{MAX_README_BYTES, RemoteKind, RepoSummary, summary},
};
use tempfile::TempDir;

const AUTHOR: &str = "Pitui Test";
const EMAIL: &str = "pitui@example.invalid";

/// Where the bare repository of a fixture lives, below its directory.
const BARE: &str = "bare.git";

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

    /// A bare repository in `<temp>/bare.git`.
    fn bare() -> Self {
        let fixture = Self::empty();
        let path = fixture.bare_path();
        fixture.git_in(
            fixture.path(),
            &["init", "--quiet", "--bare", "-b", "main", BARE],
        );
        fixture.configure(&path);
        fixture
    }

    /// The files a test writes are the same bytes everywhere, and nothing the
    /// host ignores is hidden from status.
    fn configure(&self, path: &Path) {
        self.git_in(path, &["config", "core.autocrlf", "false"]);
        self.git_in(path, &["config", "user.name", AUTHOR]);
        self.git_in(path, &["config", "user.email", EMAIL]);
        let ignores = self.ignores.to_string_lossy().to_string();
        let ignores = ignores.as_str();
        self.git_in(path, &["config", "core.excludesFile", ignores]);
    }

    /// The directory everything of this fixture lives in.
    fn path(&self) -> &Path {
        self.temp.path()
    }

    fn bare_path(&self) -> PathBuf {
        self.path().join(BARE)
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
/// summary reads.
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

    /// Writes a file with the bytes it is given, stages it and commits it.
    fn commit_file(&self, name: &str, contents: &str, message: &str) -> CommitHash {
        let path = self.repo.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, contents).unwrap();
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "-m", message]);
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    fn summary(&self) -> RepoSummary {
        summary(&self.repo).unwrap()
    }
}

/// A directory that looks like a worktree: a `.git` directory is all the scan
/// needs, so no Git process runs for it.
fn worktree_at(path: &Path) {
    fs::create_dir_all(path.join(".git")).unwrap();
}

/// A directory laid out like a bare repository.
fn bare_at(path: &Path) {
    fs::create_dir_all(path.join("objects")).unwrap();
    fs::create_dir_all(path.join("refs")).unwrap();
    fs::write(path.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

fn hit_paths(outcome: &ScanOutcome) -> Vec<PathBuf> {
    outcome.hits.iter().map(|hit| hit.path.clone()).collect()
}

fn names(summary: &RepoSummary) -> Vec<String> {
    let mut names: Vec<String> = summary
        .branches
        .iter()
        .map(|branch| branch.name.clone())
        .collect();
    names.sort();
    names
}

#[test]
fn an_empty_repository_reports_an_unborn_head() {
    let worktree = Worktree::new();
    let summary = worktree.summary();
    assert_eq!(summary.root, worktree.repo);
    assert!(!summary.is_bare);
    assert!(summary.unborn);
    assert_eq!(summary.branch, Some(BranchName("main".into())));
    assert_eq!(summary.detached, None);
    assert_eq!(summary.upstream, None);
    assert_eq!(summary.remote, None);
    assert_eq!(summary.changed, Some(0));
    assert_eq!(summary.commit_count, None);
    assert!(summary.size_bytes.is_some());
    assert_eq!(summary.latest_commit, None);
    assert_eq!(summary.first_commit, None);
    assert!(summary.branches.is_empty());
    assert!(summary.tags.is_empty());
    assert_eq!(summary.readme, None);
}

#[test]
fn changes_are_counted_with_the_untracked_files_and_the_first_commit_twice() {
    let worktree = Worktree::new();
    worktree.commit_file("tracked.txt", "one\n", "Add tracked.txt");
    fs::write(worktree.repo.join("tracked.txt"), "two\n").unwrap();
    fs::write(worktree.repo.join("untracked_notes.md"), "not added\n").unwrap();

    let summary = worktree.summary();
    assert_eq!(summary.changed, Some(2));
    assert_eq!(summary.commit_count, Some(1));
    assert!(!summary.unborn);
    let head = worktree.head();
    let latest = summary.latest_commit.as_ref().unwrap();
    let first = summary.first_commit.as_ref().unwrap();
    assert_eq!(latest.oid, head);
    assert_eq!(first.oid, head);
    assert_eq!(latest.subject, "Add tracked.txt");
    assert_eq!(latest.author, AUTHOR);
    assert!(latest.date > 0);

    assert_eq!(summary.branches.len(), 1);
    assert!(summary.branches[0].is_current);
    assert!(!summary.branches[0].is_remote);
    assert_eq!(summary.branches[0].name, "main");
    assert_eq!(summary.branches[0].last_subject, "Add tracked.txt");
    assert_eq!(summary.branches[0].last_author, AUTHOR);
    assert!(summary.branches[0].last_date > 0);
}

#[test]
fn the_first_commit_is_the_oldest_one() {
    let worktree = Worktree::new();
    let oldest = worktree.commit_file("a.txt", "a\n", "First commit");
    let newest = worktree.commit_file("b.txt", "b\n", "Second commit");

    let summary = worktree.summary();
    assert_eq!(summary.commit_count, Some(2));
    assert_eq!(summary.latest_commit.as_ref().unwrap().oid, newest);
    assert_eq!(
        summary.latest_commit.as_ref().unwrap().subject,
        "Second commit"
    );
    assert_eq!(summary.first_commit.as_ref().unwrap().oid, oldest);
    assert_eq!(
        summary.first_commit.as_ref().unwrap().subject,
        "First commit"
    );
    assert!(
        summary.first_commit.as_ref().unwrap().date <= summary.latest_commit.as_ref().unwrap().date
    );
}

#[test]
fn tags_are_listed_with_a_short_target() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "First commit");
    worktree.git(&["tag", "--annotate", "v1.0.0", "--message", "first tag"]);
    worktree.git(&["tag", "light"]);

    let summary = worktree.summary();
    let mut names: Vec<&str> = summary.tags.iter().map(|tag| tag.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["light", "v1.0.0"]);
    for tag in &summary.tags {
        assert!(tag.target.len() >= 7, "{}", tag.target);
        assert!(tag.target.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(tag.date > 0);
    }
}

#[test]
fn the_origin_remote_is_parsed_without_touching_the_network() {
    let worktree = Worktree::new();
    worktree.commit_file("a.txt", "a\n", "First commit");
    worktree.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/owner/repo.git",
    ]);

    let summary = worktree.summary();
    let remote = summary.remote.unwrap();
    assert_eq!(remote.name, "origin");
    assert_eq!(remote.url, "https://github.com/owner/repo.git");
    assert_eq!(remote.kind, RemoteKind::GitHub);
    assert_eq!(remote.host.as_deref(), Some("github.com"));
    assert_eq!(remote.path.as_deref(), Some("owner/repo"));
    // A remote alone is no upstream: nothing was configured for the branch.
    assert_eq!(summary.upstream, None);
}

#[test]
fn a_remote_that_is_not_origin_is_reported_when_it_is_the_only_one() {
    let worktree = Worktree::new();
    worktree.git(&[
        "remote",
        "add",
        "upstream",
        "git@gitlab.com:group/sub/repo.git",
    ]);

    let remote = worktree.summary().remote.unwrap();
    assert_eq!(remote.name, "upstream");
    assert_eq!(remote.kind, RemoteKind::GitLab);
    assert_eq!(remote.host.as_deref(), Some("gitlab.com"));
    assert_eq!(remote.path.as_deref(), Some("group/sub/repo"));
}

#[test]
fn a_detached_head_reports_its_commit_and_no_branch() {
    let worktree = Worktree::new();
    let head = worktree.commit_file("a.txt", "a\n", "First commit");
    worktree.git(&["checkout", "--quiet", "--detach"]);

    let summary = worktree.summary();
    assert_eq!(summary.branch, None);
    assert_eq!(summary.detached, Some(head));
    assert!(!summary.unborn);
    assert_eq!(summary.commit_count, Some(1));
    assert!(summary.branches.iter().all(|branch| !branch.is_current));
}

#[test]
fn a_bare_repository_reports_no_worktree_values() {
    let fixture = Fixture::bare();
    let summary = summary(&fixture.bare_path()).unwrap();
    assert_eq!(summary.root, fixture.bare_path());
    assert!(summary.is_bare);
    assert!(summary.unborn);
    assert_eq!(summary.branch, Some(BranchName("main".into())));
    assert_eq!(summary.changed, None);
    assert_eq!(summary.commit_count, None);
    assert_eq!(summary.latest_commit, None);
    assert_eq!(summary.first_commit, None);
    assert_eq!(summary.readme, None);
}

#[test]
fn a_readme_is_read_from_the_worktree_root() {
    let worktree = Worktree::new();
    fs::write(worktree.repo.join("readme.rst"), "second choice\n").unwrap();
    fs::create_dir(worktree.repo.join("docs")).unwrap();
    fs::write(worktree.repo.join("docs/README.md"), "below the root\n").unwrap();
    fs::write(
        worktree.repo.join("README.md"),
        "# Pitui\n\nA repository.\n",
    )
    .unwrap();

    let readme = worktree.summary().readme.unwrap();
    assert_eq!(readme.file_name, "README.md");
    assert_eq!(readme.text, "# Pitui\n\nA repository.\n");
    assert!(!readme.truncated);
}

#[test]
fn a_readme_that_is_not_utf8_is_not_offered() {
    let worktree = Worktree::new();
    fs::write(
        worktree.repo.join("README.md"),
        [0x23, 0x20, 0xff, 0xfe, 0x0a],
    )
    .unwrap();
    assert_eq!(worktree.summary().readme, None);
}

#[test]
fn a_readme_is_cut_at_sixty_four_kibibytes() {
    let worktree = Worktree::new();
    let text = "README\n".repeat(70 * 1024 / 7);
    fs::write(worktree.repo.join("README.md"), &text).unwrap();

    let readme = worktree.summary().readme.unwrap();
    assert!(readme.truncated);
    assert_eq!(readme.text.len(), MAX_README_BYTES);
    assert!(readme.text.starts_with("README\n"));
}

#[test]
fn a_local_clone_reports_how_far_it_moved_from_its_upstream() {
    let fixture = Fixture::repo();
    let origin = fixture.path().join("repo");
    fixture.git_in(
        &origin,
        &["commit", "--quiet", "--allow-empty", "-m", "First commit"],
    );
    let clone = fixture.path().join("clone");
    let from = origin.to_string_lossy().into_owned();
    let to = clone.to_string_lossy().into_owned();
    fixture.git_in(
        fixture.path(),
        &["clone", "--quiet", from.as_str(), to.as_str()],
    );
    fixture.configure(&clone);
    fixture.git_in(
        &clone,
        &["commit", "--quiet", "--allow-empty", "-m", "Local commit"],
    );

    let summary = summary(&clone).unwrap();
    let upstream = summary.upstream.clone().unwrap();
    assert_eq!(upstream.remote, "origin");
    assert_eq!(upstream.branch, "main");
    assert_eq!(upstream.ahead, 1);
    assert_eq!(upstream.behind, 0);
    assert_eq!(summary.commit_count, Some(2));
    // The remote is a local path, which names neither a host nor a repository.
    let remote = summary.remote.clone().unwrap();
    assert_eq!(remote.name, "origin");
    assert_eq!(remote.kind, RemoteKind::Other);
    assert_eq!(remote.host, None);
    assert_eq!(remote.path, None);
    // Both the local and the remote-tracking branch are listed.
    assert_eq!(names(&summary), ["main", "origin/main"]);
    assert!(summary.branches.iter().any(|branch| branch.is_remote));
}

#[test]
fn init_creates_a_nested_repository_with_an_unborn_head() {
    let fixture = Fixture::empty();
    let target = fixture.path().join("one/two/repo");

    let report = init(&target, &InitOptions::default()).unwrap();
    assert_eq!(report.root, target);
    assert!(target.join(".git").is_dir());
    assert_eq!(report.gitignore, None);

    // Without a branch the name is whatever Git chose, and it is that branch
    // `HEAD` points at.
    let branch = report.branch.unwrap();
    assert_eq!(
        branch,
        fixture.git_in(&target, &["symbolic-ref", "--short", "HEAD"])
    );
    let repository = discovery::discover(&target).unwrap();
    assert!(matches!(repository.head, Head::Unborn { .. }));
    // Git reports the root it resolved: the link-free spelling on macOS, and
    // on Windows the long spelling of a temp directory named by its short
    // one, so both sides are compared after canonicalizing.
    let root = repository.root.unwrap();
    assert_eq!(
        fs::canonicalize(&root).unwrap(),
        fs::canonicalize(&target).unwrap(),
        "report root: {}",
        report.root.display()
    );
}

#[test]
fn init_names_the_branch_that_was_asked_for() {
    let fixture = Fixture::empty();
    let target = fixture.path().join("with-branch");
    let options = InitOptions {
        branch: Some("feature/auth".into()),
        gitignore: None,
    };

    let report = init(&target, &options).unwrap();
    assert_eq!(report.branch.as_deref(), Some("feature/auth"));
    assert_eq!(
        fixture.git_in(&target, &["symbolic-ref", "--short", "HEAD"]),
        "feature/auth"
    );
}

#[test]
fn init_uses_an_empty_directory_that_is_there_already() {
    let fixture = Fixture::empty();
    let target = fixture.path().join("empty-already");
    fs::create_dir(&target).unwrap();

    let report = init(&target, &InitOptions::default()).unwrap();
    assert_eq!(report.root, target);
    assert!(target.join(".git").is_dir());
}

#[test]
fn init_refuses_a_branch_name_git_could_not_create_and_makes_no_directory() {
    let fixture = Fixture::empty();
    for name in ["", "-main", "main ", "a..b", "feature.lock", "@", "main."] {
        let target = fixture.path().join("refused");
        let options = InitOptions {
            branch: Some(name.to_string()),
            gitignore: None,
        };
        let error = init(&target, &options).unwrap_err();
        assert!(
            matches!(&error, InitError::BadBranchName(refused) if refused == name),
            "{name:?}: {error}"
        );
        assert!(!target.exists(), "{name:?} left a directory behind");
    }
}

#[test]
fn init_refuses_a_directory_that_holds_anything_and_leaves_it_alone() {
    let fixture = Fixture::empty();
    let target = fixture.path().join("occupied");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("note.txt"), "keep me\n").unwrap();

    let error = init(&target, &InitOptions::default()).unwrap_err();
    assert!(matches!(&error, InitError::NotEmpty(path) if path == &target));
    let mut entries: Vec<OsString> = fs::read_dir(&target)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, [OsString::from("note.txt")]);
    assert_eq!(
        fs::read_to_string(target.join("note.txt")).unwrap(),
        "keep me\n"
    );
    assert!(!target.join(".git").exists());

    // A dot entry is an entry.
    let hidden = fixture.path().join("hidden-only");
    fs::create_dir(&hidden).unwrap();
    fs::write(hidden.join(".DS_Store"), "").unwrap();
    assert!(matches!(
        init(&hidden, &InitOptions::default()).unwrap_err(),
        InitError::NotEmpty(path) if path == hidden
    ));
}

#[test]
fn init_refuses_a_path_that_is_a_file_or_nothing_at_all() {
    let fixture = Fixture::empty();
    let file = fixture.path().join("a-file");
    fs::write(&file, "not a directory\n").unwrap();
    assert!(matches!(
        init(&file, &InitOptions::default()).unwrap_err(),
        InitError::NotADirectory(path) if path == file
    ));
    assert_eq!(fs::read_to_string(&file).unwrap(), "not a directory\n");

    assert!(matches!(
        init(Path::new(""), &InitOptions::default()).unwrap_err(),
        InitError::EmptyPath
    ));
}

#[test]
fn init_writes_the_gitignore_bytes_exactly_and_nothing_else() {
    let fixture = Fixture::empty();
    let target = fixture.path().join("with-ignore");
    let rules = "/target\nnode_modules/\n.DS_Store";
    let options = InitOptions {
        branch: Some("main".into()),
        gitignore: Some(rules.to_string()),
    };

    let report = init(&target, &options).unwrap();
    assert_eq!(report.gitignore, Some(target.join(".gitignore")));
    assert_eq!(
        fs::read(target.join(".gitignore")).unwrap(),
        rules.as_bytes()
    );

    // The rules are in force: a build output directory is not a change, and the
    // file itself is the one entry status reports.
    fs::create_dir(target.join("target")).unwrap();
    fs::write(target.join("target/debug.bin"), "output").unwrap();
    fs::write(target.join(".DS_Store"), "").unwrap();
    assert_eq!(summary(&target).unwrap().changed, Some(1));

    // Text that says nothing writes no file.
    let quiet = fixture.path().join("quiet");
    let options = InitOptions {
        branch: None,
        gitignore: Some("   \n".to_string()),
    };
    let report = init(&quiet, &options).unwrap();
    assert_eq!(report.gitignore, None);
    assert!(!quiet.join(".gitignore").exists());
}

#[test]
fn scan_finds_nested_repositories_ordered_by_path() {
    let fixture = Fixture::empty();
    let root = fixture.path().join("source");
    worktree_at(&root.join("c/deep/repo"));
    worktree_at(&root.join("a/z-repo"));
    worktree_at(&root.join("b/a-repo"));

    let outcome = scan(&root, &ScanLimits::default()).unwrap();
    assert_eq!(
        hit_paths(&outcome),
        [
            root.join("a/z-repo"),
            root.join("b/a-repo"),
            root.join("c/deep/repo"),
        ]
    );
    assert!(
        outcome
            .hits
            .iter()
            .all(|hit| hit.kind == ScanHitKind::Worktree)
    );
    assert!(!outcome.truncated);
    assert_eq!(outcome.skipped, 0);
}

#[test]
fn scan_recognises_a_linked_worktree_and_a_bare_repository() {
    let fixture = Fixture::empty();
    let root = fixture.path().join("source");
    // A linked worktree holds a file naming its git-dir instead of a directory.
    fs::create_dir_all(root.join("linked")).unwrap();
    fs::write(
        root.join("linked/.git"),
        "gitdir: /elsewhere/.git/worktrees/x\n",
    )
    .unwrap();
    bare_at(&root.join("mirror.git"));

    let outcome = scan(&root, &ScanLimits::default()).unwrap();
    assert_eq!(
        outcome.hits,
        [
            ScanHit {
                path: root.join("linked"),
                kind: ScanHitKind::Worktree,
            },
            ScanHit {
                path: root.join("mirror.git"),
                kind: ScanHitKind::Bare,
            },
        ]
    );
}

#[test]
fn scan_passes_over_hidden_and_dependency_directories() {
    let fixture = Fixture::empty();
    let root = fixture.path().join("source");
    worktree_at(&root.join(".config/repo"));
    worktree_at(&root.join(".venv/lib/repo"));
    worktree_at(&root.join("node_modules/package/repo"));
    worktree_at(&root.join("target/debug/repo"));
    worktree_at(&root.join("project/vendor/repo"));
    worktree_at(&root.join("project"));

    let outcome = scan(&root, &ScanLimits::default()).unwrap();
    assert_eq!(hit_paths(&outcome), [root.join("project")]);
    assert_eq!(outcome.skipped, 0);
}

#[test]
fn scan_stops_at_the_depth_limit() {
    let fixture = Fixture::empty();
    let root = fixture.path().join("source");
    worktree_at(&root.join("a/b/c/repo"));

    // The repository sits at depth 4, one below what this walk reaches.
    let shallow = ScanLimits {
        max_depth: 3,
        max_entries: 50_000,
    };
    assert!(scan(&root, &shallow).unwrap().hits.is_empty());

    let deeper = ScanLimits {
        max_depth: 4,
        max_entries: 50_000,
    };
    assert_eq!(
        hit_paths(&scan(&root, &deeper).unwrap()),
        [root.join("a/b/c/repo")]
    );
}

#[test]
fn scan_stops_at_the_entry_limit() {
    let fixture = Fixture::empty();
    let root = fixture.path().join("source");
    for name in ["a", "b", "c"] {
        worktree_at(&root.join(name));
    }

    let small = ScanLimits {
        max_depth: 6,
        max_entries: 2,
    };
    let outcome = scan(&root, &small).unwrap();
    assert!(outcome.truncated);
    // The root and `a` were inspected; `b` and `c` were not.
    assert_eq!(hit_paths(&outcome), [root.join("a")]);

    // A limit that is not reached does not report a truncation.
    let enough = ScanLimits {
        max_depth: 6,
        max_entries: 50_000,
    };
    let outcome = scan(&root, &enough).unwrap();
    assert!(!outcome.truncated);
    assert_eq!(outcome.hits.len(), 3);
}

#[test]
fn scan_does_not_descend_into_a_repository() {
    let fixture = Fixture::empty();
    let root = fixture.path().join("source");
    worktree_at(&root.join("outer"));
    worktree_at(&root.join("outer/inner"));

    let outcome = scan(&root, &ScanLimits::default()).unwrap();
    assert_eq!(hit_paths(&outcome), [root.join("outer")]);
}

#[test]
fn scan_reports_the_root_itself_when_it_is_a_repository() {
    let fixture = Fixture::empty();
    let root = fixture.path().join("source");
    worktree_at(&root);
    worktree_at(&root.join("nested"));

    let outcome = scan(&root, &ScanLimits::default()).unwrap();
    assert_eq!(hit_paths(&outcome), [root.as_path()]);
    assert_eq!(outcome.hits[0].kind, ScanHitKind::Worktree);
}

#[test]
fn scan_refuses_a_root_that_is_missing_or_not_a_directory() {
    let fixture = Fixture::empty();
    let missing = fixture.path().join("nowhere");
    assert!(matches!(
        scan(&missing, &ScanLimits::default()).unwrap_err(),
        ScanError::NotADirectory(path) if path == missing
    ));

    let file = fixture.path().join("a-file");
    fs::write(&file, "not a directory\n").unwrap();
    assert!(matches!(
        scan(&file, &ScanLimits::default()).unwrap_err(),
        ScanError::NotADirectory(path) if path == file
    ));
}

#[cfg(unix)]
#[test]
fn scan_neither_follows_nor_counts_a_link() {
    let fixture = Fixture::empty();
    let root = fixture.path().join("source");
    let elsewhere = fixture.path().join("elsewhere");
    worktree_at(&elsewhere);
    fs::create_dir_all(root.join("project")).unwrap();
    worktree_at(&root.join("project"));
    std::os::unix::fs::symlink(&elsewhere, root.join("linked-repo")).unwrap();

    let outcome = scan(&root, &ScanLimits::default()).unwrap();
    assert_eq!(hit_paths(&outcome), [root.join("project")]);
}

#[cfg(unix)]
#[test]
fn scan_terminates_in_a_circle_of_links() {
    let fixture = Fixture::empty();
    let root = fixture.path().join("source");
    worktree_at(&root.join("project"));
    fs::create_dir_all(root.join("loop")).unwrap();
    std::os::unix::fs::symlink(root.as_path(), root.join("loop/back")).unwrap();
    std::os::unix::fs::symlink(root.join("loop"), root.join("loop/again")).unwrap();

    let outcome = scan(&root, &ScanLimits::default()).unwrap();
    assert_eq!(hit_paths(&outcome), [root.join("project")]);
    assert!(!outcome.truncated);
    assert_eq!(outcome.skipped, 0);
}
