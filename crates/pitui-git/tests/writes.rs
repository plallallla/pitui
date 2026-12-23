//! Integration tests for the write boundary of the GPUI client: whole-file
//! staging and unstaging, untracking, `.gitignore` rules, the status options
//! and the path pre-check, each against a throwaway repository.

use std::{
    collections::BTreeMap,
    env,
    ffi::OsStr,
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

use pitui_core::{CommitHash, GitPath, WorkingTreeChange};
use pitui_git::desktop::writes::{
    IgnoreRule, StatusOptions, UntrackedMode, WriteReport, WriteRequest, check_paths, status_with,
    write,
};
use pitui_git::desktop::{snapshot, snapshot_with, status};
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
        self.run_as(AUTHOR, EMAIL, args, None)
    }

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

    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }
}

/// Runs the test called `name` again in a child process of this test binary,
/// with a Git configuration of its own, and runs `body` there.
///
/// The write boundary spawns Git with this process's environment, and a global
/// ignore file or hook of the host would decide what a request does here.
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

/// Path → porcelain status code, so a whole working-tree state compares at once.
fn codes(changes: &[WorkingTreeChange]) -> BTreeMap<String, String> {
    changes
        .iter()
        .map(|change| (change.path.as_str().to_string(), change.status_code()))
        .collect()
}

/// The status codes a test expects, as `(code, path)` pairs.
fn expected(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(code, path)| ((*path).to_string(), (*code).to_string()))
        .collect()
}

fn paths(items: &[&str]) -> Vec<GitPath> {
    items.iter().map(|path| GitPath::from(*path)).collect()
}

#[test]
fn staging_takes_each_special_file_name_literally_and_leaves_the_others_alone() {
    with_isolated_config(
        "staging_takes_each_special_file_name_literally_and_leaves_the_others_alone",
        || {
            let repository = Repo::worktree();
            let names = [
                "with space.txt",
                "#hash.txt",
                "!bang.txt",
                "[br]acket.txt",
                "-dash.txt",
                "sub/dir/file.txt",
            ];
            for name in names {
                repository.write(name, "one\n");
            }
            // What `[br]acket.txt` would match if it were read as a pattern.
            repository.write("racket.txt", "decoy\n");

            let mut staged: Vec<&str> = Vec::new();
            for name in names {
                let request = WriteRequest::Stage(paths(&[name]));
                let report = write(&repository.path, &request).unwrap();
                assert_eq!(
                    report,
                    WriteReport {
                        request: request.clone(),
                        paths: 1,
                        message: "Staged 1 path".into(),
                    }
                );
                staged.push(name);
                let mut wanted: Vec<(&str, &str)> =
                    staged.iter().map(|staged| ("A ", *staged)).collect();
                wanted.push(("??", "racket.txt"));
                for other in names {
                    if !staged.contains(&other) {
                        wanted.push(("??", other));
                    }
                }
                assert_eq!(
                    codes(&status(&repository.path).unwrap()),
                    expected(&wanted),
                    "after staging {name}"
                );
            }

            // Every staged entry holds exactly what is on disk.
            assert_eq!(repository.git(&["diff", "--name-only"]), "");
            assert_eq!(
                repository
                    .git(&["diff", "--cached", "--name-only"])
                    .lines()
                    .count(),
                names.len()
            );
        },
    );
}

/// `*` is not a file name character on Windows.
#[cfg(unix)]
#[test]
fn staging_keeps_a_star_in_a_file_name_literally_and_stages_a_batch() {
    with_isolated_config(
        "staging_keeps_a_star_in_a_file_name_literally_and_stages_a_batch",
        || {
            let repository = Repo::worktree();
            repository.write("*star*.txt", "star\n");
            repository.write("star.txt", "no star\n");

            let report = write(
                &repository.path,
                &WriteRequest::Stage(paths(&["*star*.txt"])),
            )
            .unwrap();
            assert_eq!(report.message, "Staged 1 path");
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[("A ", "*star*.txt"), ("??", "star.txt")])
            );

            let report = write(
                &repository.path,
                &WriteRequest::Stage(paths(&["star.txt", "*star*.txt"])),
            )
            .unwrap();
            assert_eq!(report.message, "Staged 2 paths");
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[("A ", "*star*.txt"), ("A ", "star.txt")])
            );
        },
    );
}

#[test]
fn staging_one_file_leaves_every_other_uncommitted_change_as_it_was() {
    with_isolated_config(
        "staging_one_file_leaves_every_other_uncommitted_change_as_it_was",
        || {
            let repository = Repo::worktree();
            for name in ["busy.txt", "staged.txt", "target.txt"] {
                repository.write(name, "committed\n");
            }
            let head = repository.commit("initial");
            repository.write("busy.txt", "edited\n");
            repository.write("staged.txt", "staged\n");
            repository.git(&["add", "staged.txt"]);
            repository.write("target.txt", "target\n");
            let staged_entry = repository.git(&["ls-files", "-s", "staged.txt"]);
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[
                    (" M", "busy.txt"),
                    ("M ", "staged.txt"),
                    (" M", "target.txt")
                ])
            );

            let report = write(
                &repository.path,
                &WriteRequest::Stage(paths(&["target.txt"])),
            )
            .unwrap();
            assert_eq!(report.message, "Staged 1 path");

            // Only `target.txt` moved into the index; the unstaged edit and the
            // staged entry of the other two are the same as before.
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[
                    (" M", "busy.txt"),
                    ("M ", "staged.txt"),
                    ("M ", "target.txt")
                ])
            );
            assert_eq!(
                repository.git(&["ls-files", "-s", "staged.txt"]),
                staged_entry
            );
            assert_eq!(repository.git(&["diff", "--name-only"]), "busy.txt");
            assert_eq!(
                fs::read_to_string(repository.path.join("busy.txt")).unwrap(),
                "edited\n"
            );
            assert_eq!(repository.head(), head);
        },
    );
}

#[test]
fn unstaging_returns_added_modified_and_deleted_files_to_their_worktree_state() {
    with_isolated_config(
        "unstaging_returns_added_modified_and_deleted_files_to_their_worktree_state",
        || {
            let repository = Repo::worktree();
            for name in ["modified.txt", "deleted.txt"] {
                repository.write(name, "committed\n");
            }
            repository.commit("initial");
            repository.write("modified.txt", "staged\n");
            repository.write("added.txt", "new\n");
            repository.git(&["add", "modified.txt", "added.txt"]);
            fs::remove_file(repository.path.join("deleted.txt")).unwrap();
            // A file that is gone from disk is staged as a deletion.
            write(
                &repository.path,
                &WriteRequest::Stage(paths(&["deleted.txt"])),
            )
            .unwrap();
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[
                    ("A ", "added.txt"),
                    ("D ", "deleted.txt"),
                    ("M ", "modified.txt"),
                ])
            );

            let request =
                WriteRequest::Unstage(paths(&["added.txt", "deleted.txt", "modified.txt"]));
            let report = write(&repository.path, &request).unwrap();
            assert_eq!(
                report,
                WriteReport {
                    request,
                    paths: 3,
                    message: "Unstaged 3 paths".into(),
                }
            );
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[
                    ("??", "added.txt"),
                    (" D", "deleted.txt"),
                    (" M", "modified.txt"),
                ])
            );
            // The working tree was not touched: the edited file keeps its
            // bytes and the deleted one is not brought back.
            assert_eq!(
                fs::read_to_string(repository.path.join("modified.txt")).unwrap(),
                "staged\n"
            );
            assert!(!repository.path.join("deleted.txt").exists());
            assert_eq!(
                repository.git(&["show", "HEAD:deleted.txt"]).trim(),
                "committed"
            );
        },
    );
}

#[test]
fn unstaging_on_an_unborn_head_removes_the_paths_from_the_index() {
    with_isolated_config(
        "unstaging_on_an_unborn_head_removes_the_paths_from_the_index",
        || {
            let repository = Repo::worktree();
            repository.write("new.txt", "new\n");
            repository.write("other.txt", "other\n");
            repository.git(&["add", "new.txt", "other.txt"]);
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[("A ", "new.txt"), ("A ", "other.txt")])
            );

            let report = write(
                &repository.path,
                &WriteRequest::Unstage(paths(&["new.txt"])),
            )
            .unwrap();
            assert_eq!(report.message, "Unstaged 1 path");
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[("??", "new.txt"), ("A ", "other.txt")])
            );
            assert_eq!(
                fs::read_to_string(repository.path.join("new.txt")).unwrap(),
                "new\n"
            );
            assert_eq!(repository.git(&["ls-files"]), "other.txt");
        },
    );
}

#[test]
fn untracking_keeps_the_file_on_disk_and_the_commit_as_it_was() {
    with_isolated_config(
        "untracking_keeps_the_file_on_disk_and_the_commit_as_it_was",
        || {
            let repository = Repo::worktree();
            repository.write("keep.txt", "committed\n");
            repository.write("tracked.txt", "committed\n");
            let head = repository.commit("initial");
            repository.write("keep.txt", "edited\n");

            let request = WriteRequest::Untrack(paths(&["keep.txt"]));
            let report = write(&repository.path, &request).unwrap();
            assert_eq!(
                report,
                WriteReport {
                    request,
                    paths: 1,
                    message: "Untracked 1 path".into(),
                }
            );

            // The file stays as the user left it, Git no longer tracks it, and
            // the commit still holds it.
            assert_eq!(
                fs::read_to_string(repository.path.join("keep.txt")).unwrap(),
                "edited\n"
            );
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[("D ", "keep.txt"), ("??", "keep.txt")])
            );
            assert_eq!(repository.git(&["ls-files"]), "tracked.txt");
            assert_eq!(
                repository.git(&["show", "HEAD:keep.txt"]).trim(),
                "committed"
            );
            assert_eq!(repository.head(), head);
        },
    );
}

#[test]
fn untracking_leaves_staged_content_that_only_the_index_holds() {
    with_isolated_config(
        "untracking_leaves_staged_content_that_only_the_index_holds",
        || {
            let repository = Repo::worktree();
            repository.write("file.txt", "committed\n");
            repository.commit("initial");
            repository.write("file.txt", "staged\n");
            repository.git(&["add", "file.txt"]);
            repository.write("file.txt", "on disk\n");

            // Git refuses to drop the one copy of the staged bytes; the
            // refusal is reported as it is and nothing changes.
            let failure = write(
                &repository.path,
                &WriteRequest::Untrack(paths(&["file.txt"])),
            )
            .unwrap_err();
            assert!(
                failure
                    .command
                    .starts_with("git --literal-pathspecs rm --cached -q")
            );
            assert!(failure.stderr.contains("-f"), "{}", failure.stderr);
            assert_eq!(
                codes(&status(&repository.path).unwrap()),
                expected(&[("MM", "file.txt")])
            );
        },
    );
}

#[test]
fn status_with_hides_untracked_files_and_lists_ignored_ones() {
    with_isolated_config(
        "status_with_hides_untracked_files_and_lists_ignored_ones",
        || {
            let repository = Repo::worktree();
            repository.write(".gitignore", "*.log\n");
            repository.write("tracked.txt", "one\n");
            repository.commit("initial");
            repository.write("tracked.txt", "one\ntwo\n");
            repository.write("debug.log", "noise\n");
            repository.write("nested/new.txt", "new\n");
            repository.write("nested/other.txt", "other\n");

            let all = StatusOptions::default();
            assert_eq!(
                status_with(&repository.path, &all).unwrap(),
                status(&repository.path).unwrap()
            );
            assert_eq!(
                codes(&status_with(&repository.path, &all).unwrap()),
                expected(&[
                    (" M", "tracked.txt"),
                    ("??", "nested/new.txt"),
                    ("??", "nested/other.txt"),
                ])
            );

            let normal = StatusOptions {
                untracked: UntrackedMode::Normal,
                ignored: false,
            };
            assert_eq!(
                codes(&status_with(&repository.path, &normal).unwrap()),
                expected(&[(" M", "tracked.txt"), ("??", "nested/")])
            );

            let none = StatusOptions {
                untracked: UntrackedMode::None,
                ignored: false,
            };
            assert_eq!(
                codes(&status_with(&repository.path, &none).unwrap()),
                expected(&[(" M", "tracked.txt")])
            );

            let ignored = StatusOptions {
                untracked: UntrackedMode::All,
                ignored: true,
            };
            assert_eq!(
                codes(&status_with(&repository.path, &ignored).unwrap()),
                expected(&[
                    (" M", "tracked.txt"),
                    ("??", "nested/new.txt"),
                    ("??", "nested/other.txt"),
                    ("!!", "debug.log"),
                ])
            );
        },
    );
}

#[test]
fn snapshot_with_reads_the_changes_under_the_same_options() {
    with_isolated_config(
        "snapshot_with_reads_the_changes_under_the_same_options",
        || {
            let repository = Repo::worktree();
            repository.write("tracked.txt", "one\n");
            repository.commit("initial");
            repository.write("tracked.txt", "one\ntwo\n");
            repository.write("nested/new.txt", "new\n");

            let hidden = StatusOptions {
                untracked: UntrackedMode::None,
                ignored: false,
            };
            let hidden_snapshot = snapshot_with(&repository.path, true, 10, &hidden).unwrap();
            assert_eq!(
                codes(&hidden_snapshot.changes),
                expected(&[(" M", "tracked.txt")])
            );
            assert_eq!(hidden_snapshot.history.len(), 1);

            let whole = snapshot(&repository.path, true, 10).unwrap();
            assert_eq!(
                codes(&whole.changes),
                expected(&[(" M", "tracked.txt"), ("??", "nested/new.txt")])
            );
        },
    );
}

#[test]
fn ignoring_appends_each_rule_to_gitignore_once() {
    with_isolated_config("ignoring_appends_each_rule_to_gitignore_once", || {
        let repository = Repo::worktree();
        // No newline at the end, so a new rule must not land on the last line.
        repository.write(".gitignore", "*.log");
        repository.commit("initial");
        // A `#` that starts the name would open a comment in `.gitignore`.
        repository.write("#my notes.txt", "notes\n");
        repository.write("node_modules/pkg/index.js", "module\n");
        repository.write("scratch.tmp", "scratch\n");
        let rules = [
            IgnoreRule::File(GitPath::from("#my notes.txt")),
            IgnoreRule::Directory(GitPath::from("node_modules")),
            IgnoreRule::Pattern("*.tmp".into()),
        ];

        let request = WriteRequest::Ignore(rules.to_vec());
        let report = write(&repository.path, &request).unwrap();
        assert_eq!(
            report,
            WriteReport {
                request,
                paths: 3,
                message: "Ignoring 3 rules in .gitignore".into(),
            }
        );
        let gitignore = fs::read_to_string(repository.path.join(".gitignore")).unwrap();
        assert_eq!(gitignore, "*.log\n\\#my notes.txt\nnode_modules/\n*.tmp\n");

        // Git agrees: the file with a `#` and a space, the directory and the
        // pattern are all ignored now.
        let ignored = StatusOptions {
            untracked: UntrackedMode::All,
            ignored: true,
        };
        assert_eq!(
            codes(&status_with(&repository.path, &ignored).unwrap()),
            expected(&[
                (" M", ".gitignore"),
                ("!!", "#my notes.txt"),
                ("!!", "node_modules/"),
                ("!!", "scratch.tmp"),
            ])
        );
        let verdict = repository.git(&["check-ignore", "-v", "#my notes.txt"]);
        assert!(
            verdict.starts_with(".gitignore:2:\\#my notes.txt\t#my notes.txt"),
            "{verdict}"
        );

        // The same rules again add nothing and change nothing.
        let again = write(&repository.path, &WriteRequest::Ignore(rules.to_vec())).unwrap();
        assert_eq!(again.paths, 0);
        assert_eq!(
            again.message,
            "3 rules already in .gitignore; nothing was written"
        );
        assert_eq!(
            fs::read_to_string(repository.path.join(".gitignore")).unwrap(),
            gitignore
        );

        // A known rule among new ones: only the new ones are written.
        let mixed = write(
            &repository.path,
            &WriteRequest::Ignore(vec![
                rules[1].clone(),
                IgnoreRule::File(GitPath::from("#hash.txt")),
                IgnoreRule::Pattern("build/".into()),
            ]),
        )
        .unwrap();
        assert_eq!(mixed.paths, 2);
        assert_eq!(
            mixed.message,
            "Ignoring 2 of 3 rules in .gitignore; 1 rule already there"
        );
        assert_eq!(
            fs::read_to_string(repository.path.join(".gitignore")).unwrap(),
            "*.log\n\\#my notes.txt\nnode_modules/\n*.tmp\n\\#hash.txt\nbuild/\n"
        );
    });
}

#[test]
fn ignoring_creates_the_file_when_there_is_none() {
    with_isolated_config("ignoring_creates_the_file_when_there_is_none", || {
        let repository = Repo::worktree();
        repository.write("tracked.txt", "one\n");
        repository.commit("initial");

        let request = WriteRequest::Ignore(vec![IgnoreRule::File(GitPath::from("tracked.txt"))]);
        let report = write(&repository.path, &request).unwrap();
        assert_eq!(report.paths, 1);
        assert_eq!(report.message, "Ignoring 1 rule in .gitignore");
        assert_eq!(
            fs::read_to_string(repository.path.join(".gitignore")).unwrap(),
            "tracked.txt\n"
        );
        // An ignored file that is tracked is still tracked.
        assert_eq!(
            codes(&status(&repository.path).unwrap()),
            expected(&[("??", ".gitignore")])
        );
    });
}

#[test]
fn write_refuses_a_path_outside_the_worktree_before_anything_runs() {
    with_isolated_config(
        "write_refuses_a_path_outside_the_worktree_before_anything_runs",
        || {
            let repository = Repo::worktree();
            repository.write("fine.txt", "fine\n");
            repository.commit("initial");
            let before = status(&repository.path).unwrap();
            assert!(before.is_empty());

            for bad in [
                "../outside.txt",
                "sub/../../outside.txt",
                "/etc/passwd",
                ":fine.txt",
                "",
            ] {
                for request in [
                    WriteRequest::Stage(paths(&[bad])),
                    WriteRequest::Unstage(paths(&[bad])),
                    WriteRequest::Untrack(paths(&[bad])),
                    WriteRequest::Ignore(vec![IgnoreRule::File(GitPath::from(bad))]),
                ] {
                    let failure = write(&repository.path, &request).unwrap_err();
                    assert!(
                        failure.stderr.contains("no Git command was run"),
                        "{bad:?}: {}",
                        failure.stderr
                    );
                    assert!(
                        failure.stderr.contains(&format!("{bad:?}")),
                        "{}",
                        failure.stderr
                    );
                }
            }

            // One bad path among good ones refuses the whole request.
            let failure = write(
                &repository.path,
                &WriteRequest::Stage(paths(&["fine.txt", "../outside.txt"])),
            )
            .unwrap_err();
            assert!(failure.stderr.contains("../outside.txt"));
            assert_eq!(status(&repository.path).unwrap(), before);

            // A request without any path is refused the same way.
            for empty in [
                WriteRequest::Stage(Vec::new()),
                WriteRequest::Unstage(Vec::new()),
                WriteRequest::Untrack(Vec::new()),
                WriteRequest::Ignore(Vec::new()),
            ] {
                let failure = write(&repository.path, &empty).unwrap_err();
                assert!(!failure.stderr.is_empty());
            }
            assert_eq!(status(&repository.path).unwrap(), before);

            // What Git itself refuses names the command that ran.
            let missing = paths(&["missing.txt"]);
            let failure =
                write(&repository.path, &WriteRequest::Stage(missing.clone())).unwrap_err();
            assert_eq!(
                failure.command,
                "git --literal-pathspecs add --all --pathspec-from-file=- --pathspec-file-nul"
            );
            assert!(failure.stderr.contains("missing.txt"));
            let failure =
                write(&repository.path, &WriteRequest::Untrack(missing.clone())).unwrap_err();
            assert!(
                failure
                    .command
                    .starts_with("git --literal-pathspecs rm --cached -q")
            );
            assert!(!failure.stderr.is_empty());

            // Unstaging a path with nothing staged is Git's own no-op, and
            // the request names it through the reset that ran.
            let unstaged = write(&repository.path, &WriteRequest::Unstage(missing)).unwrap();
            assert_eq!(unstaged.message, "Unstaged 1 path");
            assert_eq!(status(&repository.path).unwrap(), before);
        },
    );
}

#[test]
fn ignoring_writes_nothing_into_a_directory_that_is_no_worktree() {
    let plain = tempfile::tempdir().unwrap();

    let failure = write(
        plain.path(),
        &WriteRequest::Ignore(vec![IgnoreRule::Pattern("*.log".into())]),
    )
    .unwrap_err();

    assert!(!plain.path().join(".gitignore").exists());
    assert!(!failure.stderr.is_empty());
}

#[test]
fn check_paths_stands_alone_for_the_client() {
    check_paths(&paths(&["with space.txt", "#hash.txt", "-dash.txt"])).unwrap();
    for bad in ["", "/abs", "C:\\x", "a/../b", ":x"] {
        let failure = check_paths(&[GitPath::from(bad)]).unwrap_err();
        assert!(failure.stderr.contains("no Git command was run"), "{bad:?}");
    }
}
