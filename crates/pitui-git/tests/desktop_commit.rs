//! Integration tests for the commit boundary of the GPUI client: the message on
//! stdin, hooks that rewrite or reject it, the two refusals that come before Git
//! runs, and the state the commit editor reads before the user commits — each
//! against a throwaway repository with hooks of its own.

use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Output},
    time::{Duration, SystemTime},
};

use pitui_core::CommitHash;
use pitui_git::desktop::commit::{
    CommitBlock, CommitError, CommitFailure, CommitRequest, SigningConfig,
};
use pitui_git::desktop::{commit, commit_context};
use tempfile::TempDir;

const AUTHOR: &str = "Pitui Test";
const EMAIL: &str = "pitui@example.invalid";
const OTHER_AUTHOR: &str = "Other Dev";
const OTHER_EMAIL: &str = "other@example.invalid";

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

/// Identity the caller's environment may already carry. A repository that
/// configures none must stay one without an identity, or the refusal this suite
/// expects would depend on the machine the tests run on.
const INHERITED_IDENTITY_ENV: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// Marks the child process a test with an isolated configuration runs in, so it
/// does not start another one.
const ISOLATED_CONFIG: &str = "PITUI_TEST_ISOLATED_CONFIG";

/// A throwaway repository in `<temp>/repo`, with an empty Git config of its own
/// so nothing from the host (signing, hooks, line endings, identity) leaks into
/// the tests. Its identity comes from its own configuration, which is where a
/// real repository the client commits in has it too.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    path: PathBuf,
}

impl Repo {
    /// A repository whose configuration names the committer.
    fn worktree() -> Self {
        Self::init(true)
    }

    /// A repository without any identity. `user.useConfigOnly` keeps Git from
    /// guessing one out of the account and the host name, which a machine with a
    /// fully qualified name would otherwise accept.
    fn worktree_without_identity() -> Self {
        Self::init(false)
    }

    fn init(identity: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let path = temp.path().join("repo");
        fs::create_dir(&path).unwrap();
        let repository = Self {
            _temp: temp,
            config,
            path,
        };
        repository.git(&["init", "-q", "-b", "main"]);
        // The files a test writes are the same bytes everywhere, so a fixture
        // reads back identically on macOS and on Windows.
        repository.git(&["config", "core.autocrlf", "false"]);
        if identity {
            repository.git(&["config", "user.name", AUTHOR]);
            repository.git(&["config", "user.email", EMAIL]);
        } else {
            repository.git(&["config", "user.useConfigOnly", "true"]);
        }
        repository
    }

    /// The Git process of the fixture: this repository, an empty configuration
    /// of its own, and no repository or identity of the caller's environment.
    fn command(&self) -> Command {
        let mut command = Command::new("git");
        command
            .args(["-c", "commit.gpgsign=false"])
            .current_dir(&self.path)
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

    fn git(&self, args: &[&str]) -> String {
        let output = self.try_git(args);
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Runs Git where a failure is part of the fixture, for example a merge that
    /// is meant to conflict.
    fn try_git(&self, args: &[&str]) -> Output {
        let mut command = self.command();
        command.args(args);
        command.output().expect("git executable to run")
    }

    /// Runs Git as somebody else, for a commit the identity of the repository
    /// did not make.
    fn git_as(&self, name: &str, email: &str, args: &[&str]) -> String {
        let output = self
            .command()
            .args(args)
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_NAME", name)
            .env("GIT_COMMITTER_EMAIL", email)
            .output()
            .expect("git executable to run");
        assert!(
            output.status.success(),
            "git {} as {name} failed: {}",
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

    fn stage_all(&self) {
        self.git(&["add", "--all", "."]);
    }

    /// A fixture commit by Git itself, with the identity of the repository.
    fn commit_fixture(&self, message: &str) -> CommitHash {
        self.stage_all();
        self.git(&["commit", "-q", "-m", message]);
        self.head()
    }

    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    /// The whole message of `HEAD`, without the newline that ends it in Git's
    /// output.
    fn message_of_head(&self) -> String {
        self.git(&["log", "-1", "--format=%B"])
    }

    /// A hook Git runs on every platform: a `#!/bin/sh` script with LF line
    /// endings, which Git for Windows hands to its own shell, and executable
    /// where the file system has such a bit.
    fn hook(&self, name: &str, script: &str) {
        let path = self.path.join(".git").join("hooks").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut content = String::from("#!/bin/sh\n");
        content.push_str(script);
        fs::write(&path, content.replace("\r\n", "\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

/// Runs the test called `name` again in a child process of this test binary,
/// with a Git configuration of its own and without an identity in its
/// environment.
///
/// The commit boundary spawns Git with this process's environment, so a global
/// `commit.gpgsign`, a hook of the host or an identity the caller exports would
/// decide what a request does here.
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

fn request(message: &str) -> CommitRequest {
    CommitRequest {
        message: message.into(),
        amend: false,
        signoff: false,
    }
}

fn amend(message: &str) -> CommitRequest {
    CommitRequest {
        amend: true,
        ..request(message)
    }
}

fn signed(message: &str) -> CommitRequest {
    CommitRequest {
        signoff: true,
        ..request(message)
    }
}

/// The Git failure of a refused commit, or the test fails naming what came back.
fn git_failure(error: &CommitError) -> &CommitFailure {
    let CommitError::Git(failure) = error else {
        panic!("expected a Git failure, got {error:?}")
    };
    failure
}

#[test]
fn a_first_commit_counts_its_files_against_an_empty_tree_and_has_no_parent() {
    with_isolated_config(
        "a_first_commit_counts_its_files_against_an_empty_tree_and_has_no_parent",
        || {
            let repository = Repo::worktree();
            repository.write("one.txt", "one\n");
            repository.write("nested/two.txt", "two\n");
            repository.stage_all();

            let report =
                commit(&repository.path, &request("Add two files\n\nBoth are new.")).unwrap();

            assert_eq!(report.oid, repository.head());
            assert_eq!(report.subject, "Add two files");
            assert_eq!(report.parent_count, 0);
            // There is no parent to diff against, so the whole tree is the change.
            assert_eq!(report.files_changed, 2);
            assert_eq!(report.amended, None);
            // Neither Git nor a hook printed anything, so there is nothing to show.
            assert_eq!(report.output, "");

            let context = commit_context(&repository.path).unwrap();
            let head = context.head.expect("HEAD exists now");
            assert_eq!(head.oid, report.oid);
            assert_eq!(head.parents, 0);
            assert_eq!(head.message, "Add two files\n\nBoth are new.");
            assert_eq!(context.staged_paths, 0);
        },
    );
}

#[test]
fn a_message_keeps_its_own_lines_and_drops_its_comment_lines() {
    with_isolated_config(
        "a_message_keeps_its_own_lines_and_drops_its_comment_lines",
        || {
            let repository = Repo::worktree();
            repository.write("one.txt", "one\n");
            repository.stage_all();

            // A body line that starts like an option, one that starts like a
            // comment, and text outside ASCII.
            let message = "添加文件：naïve 处理 — 简化\n\nThis body line mentions --amend as a word.\n\
                           # a comment the cleanup drops\nLast line.\n";
            assert!(!message.contains('\r'));

            let report = commit(&repository.path, &request(message)).unwrap();

            assert_eq!(
                repository.message_of_head(),
                "添加文件：naïve 处理 — 简化\n\nThis body line mentions --amend as a word.\n\
                 Last line."
            );
            assert_eq!(report.subject, "添加文件：naïve 处理 — 简化");
            assert_eq!(report.files_changed, 1);
        },
    );
}

#[test]
fn an_amend_replaces_the_commit_and_names_the_one_it_replaced() {
    with_isolated_config(
        "an_amend_replaces_the_commit_and_names_the_one_it_replaced",
        || {
            let repository = Repo::worktree();
            repository.write("base.txt", "base\n");
            repository.commit_fixture("base");
            repository.write("first.txt", "first\n");
            repository.stage_all();
            let first = commit(&repository.path, &request("Add the first file")).unwrap();

            repository.write("first.txt", "edited\n");
            repository.write("second.txt", "second\n");
            repository.stage_all();
            let report = commit(
                &repository.path,
                &amend("Add both files\n\nReplaces the first commit."),
            )
            .unwrap();

            assert_eq!(report.amended, Some(first.oid.clone()));
            assert_ne!(report.oid, first.oid);
            // The branch still grows out of the same commit; only its tip is new.
            assert_eq!(report.parent_count, first.parent_count);
            assert_eq!(repository.git(&["rev-list", "HEAD"]).lines().count(), 2);
            assert_eq!(
                repository.message_of_head(),
                "Add both files\n\nReplaces the first commit."
            );
            assert_eq!(report.files_changed, 2);
            assert_eq!(report.subject, "Add both files");
        },
    );
}

#[test]
fn signoff_is_added_once_even_when_the_message_already_ends_with_it() {
    with_isolated_config(
        "signoff_is_added_once_even_when_the_message_already_ends_with_it",
        || {
            let repository = Repo::worktree();
            let signoff = "Signed-off-by: Pitui Test <pitui@example.invalid>";

            repository.write("one.txt", "one\n");
            repository.stage_all();
            commit(&repository.path, &signed("Add a file\n\nA body.\n")).unwrap();
            let message = repository.message_of_head();
            assert_eq!(message, format!("Add a file\n\nA body.\n\n{signoff}"));
            assert_eq!(message.matches("Signed-off-by:").count(), 1);

            repository.write("two.txt", "two\n");
            repository.stage_all();
            // Git recognizes the trailer that is already there and adds no second.
            commit(
                &repository.path,
                &signed(&format!("Add another file\n\n{signoff}\n")),
            )
            .unwrap();
            let message = repository.message_of_head();
            assert_eq!(message.matches("Signed-off-by:").count(), 1);
            assert_eq!(message, format!("Add another file\n\n{signoff}"));
        },
    );
}

#[test]
fn a_rejecting_pre_commit_hook_fails_the_commit_and_leaves_the_draft_as_it_was() {
    with_isolated_config(
        "a_rejecting_pre_commit_hook_fails_the_commit_and_leaves_the_draft_as_it_was",
        || {
            let repository = Repo::worktree();
            repository.write("one.txt", "one\n");
            repository.commit_fixture("initial");
            let head = repository.head();
            repository.hook(
                "pre-commit",
                "printf 'pre-commit says no\\n'\nprintf 'hook ran\\n' > hook-ran.txt\nexit 1\n",
            );
            repository.write("one.txt", "edited\n");
            repository.stage_all();

            let error = commit(&repository.path, &request("Edit the file")).unwrap_err();
            let failure = git_failure(&error);

            assert_eq!(failure.command, "git commit --quiet --cleanup=strip -F -");
            assert!(
                failure.message.contains("pre-commit says no"),
                "{}",
                failure.message
            );
            // The hook stopped Git before it wrote the message file, so there is
            // no rewritten draft: the one the user still has is the whole story.
            assert_eq!(failure.draft, None);
            assert!(repository.path.join("hook-ran.txt").exists());
            assert_eq!(repository.head(), head);
            // The change is still staged, ready for another attempt.
            assert_eq!(
                repository.git(&["diff", "--cached", "--name-only"]),
                "one.txt"
            );
            assert_eq!(
                error.to_string(),
                "git commit --quiet --cleanup=strip -F -: pre-commit says no"
            );
        },
    );
}

#[test]
fn a_hook_that_rewrites_the_message_decides_it_and_its_draft_survives_a_rejection() {
    with_isolated_config(
        "a_hook_that_rewrites_the_message_decides_it_and_its_draft_survives_a_rejection",
        || {
            let repository = Repo::worktree();
            repository.write("one.txt", "one\n");
            repository.stage_all();
            let rewrite = "printf 'The hook wrote this\\n\\nfrom the hook\\n' > \"$1\"\n";
            repository.hook("prepare-commit-msg", rewrite);

            // The hook's message is committed, not the one that was sent.
            let report = commit(&repository.path, &request("What the user wrote")).unwrap();
            assert_eq!(report.subject, "The hook wrote this");
            assert_eq!(
                repository.message_of_head(),
                "The hook wrote this\n\nfrom the hook"
            );

            // `commit-msg` is the hook that rejects after the message was
            // prepared; a rejecting `pre-commit` stops Git before any message
            // file is written at all.
            repository.hook("commit-msg", "echo 'commit-msg says no' >&2\nexit 1\n");
            repository.write("two.txt", "two\n");
            repository.stage_all();
            let error = commit(&repository.path, &request("What the user wrote")).unwrap_err();
            let failure = git_failure(&error);
            assert!(
                failure.message.contains("commit-msg says no"),
                "{}",
                failure.message
            );
            assert_eq!(
                failure.draft.as_deref(),
                Some("The hook wrote this\n\nfrom the hook")
            );
            assert_eq!(
                repository.git(&["log", "-1", "--format=%s"]),
                "The hook wrote this"
            );

            // The same bytes the file already held are still a rewrite: only the
            // modification time tells, so it is moved back to make this decide.
            let editmsg = repository.path.join(".git").join("COMMIT_EDITMSG");
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&editmsg)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(3600))
                .unwrap();
            let error = commit(&repository.path, &request("What the user wrote")).unwrap_err();
            assert_eq!(
                git_failure(&error).draft.as_deref(),
                Some("The hook wrote this\n\nfrom the hook")
            );

            // A different rewrite is a different draft.
            repository.hook(
                "prepare-commit-msg",
                "printf 'Written later\\n' > \"$1\"\nprintf 'hook ran\\n' >> hook-ran.txt\n",
            );
            let error = commit(&repository.path, &request("What the user wrote")).unwrap_err();
            assert_eq!(git_failure(&error).draft.as_deref(), Some("Written later"));
            assert_eq!(
                fs::read_to_string(repository.path.join("hook-ran.txt")).unwrap(),
                "hook ran\n"
            );
        },
    );
}

#[test]
fn what_a_post_commit_hook_prints_is_part_of_the_report() {
    with_isolated_config(
        "what_a_post_commit_hook_prints_is_part_of_the_report",
        || {
            let repository = Repo::worktree();
            repository.write("one.txt", "one\n");
            repository.stage_all();
            repository.hook(
                "post-commit",
                "printf 'post-commit spoke on stdout\\n'\nprintf 'post-commit spoke on stderr\\n' >&2\n",
            );

            let report = commit(&repository.path, &request("Add a file")).unwrap();

            assert_eq!(report.parent_count, 0);
            assert!(
                report.output.contains("post-commit spoke on stdout"),
                "{}",
                report.output
            );
            assert!(
                report.output.contains("post-commit spoke on stderr"),
                "{}",
                report.output
            );
            // Git's own summary stays out of it.
            assert!(!report.output.contains("file changed"), "{}", report.output);
        },
    );
}

#[test]
fn a_message_without_a_line_to_keep_is_refused_before_git_runs() {
    with_isolated_config(
        "a_message_without_a_line_to_keep_is_refused_before_git_runs",
        || {
            let repository = Repo::worktree();
            repository.write("one.txt", "one\n");
            repository.commit_fixture("initial");
            let head = repository.head();
            repository.hook("pre-commit", "printf 'hook ran\\n' > hook-ran.txt\n");

            for message in ["", "   \n\t\n", "# only a comment\n", "\n# one\n# two\n"] {
                let error = commit(&repository.path, &request(message)).unwrap_err();
                assert_eq!(
                    error,
                    CommitError::Block(CommitBlock::EmptyMessage),
                    "{message:?}"
                );
            }

            // Nothing ran at all: no hook, no new commit, no message kept.
            assert!(!repository.path.join("hook-ran.txt").exists());
            assert_eq!(repository.head(), head);
            assert_eq!(repository.message_of_head(), "initial");
        },
    );
}

#[test]
fn a_missing_identity_is_reported_before_any_hook_runs() {
    with_isolated_config(
        "a_missing_identity_is_reported_before_any_hook_runs",
        || {
            let repository = Repo::worktree_without_identity();
            repository.write("one.txt", "one\n");
            repository.stage_all();
            repository.hook("pre-commit", "printf 'hook ran\\n' > hook-ran.txt\n");

            // The editor sees the problem before the user asks for the commit.
            let missing = commit_context(&repository.path)
                .unwrap()
                .identity_missing
                .expect("there is no identity here");
            assert!(!missing.is_empty());

            let error = commit(&repository.path, &request("Add a file")).unwrap_err();
            let CommitError::Block(CommitBlock::IdentityMissing(text)) = &error else {
                panic!("expected the identity refusal, got {error:?}")
            };
            let words = text.to_ascii_lowercase();
            assert!(
                words.contains("email") || words.contains("identity"),
                "{text}"
            );
            // Git itself reports a missing identity only after the `pre-commit`
            // hook ran, so this refusal is what keeps the hook from running.
            assert!(!repository.path.join("hook-ran.txt").exists());
            assert!(
                !repository
                    .try_git(&["rev-parse", "--verify", "--quiet", "HEAD"])
                    .status
                    .success()
            );

            // The message is judged first, so a message of comments alone is
            // reported as that.
            assert_eq!(
                commit(&repository.path, &request("# nothing here\n")).unwrap_err(),
                CommitError::Block(CommitBlock::EmptyMessage)
            );
        },
    );
}

#[test]
fn commit_context_reads_the_editor_state_while_the_branch_is_unborn() {
    with_isolated_config(
        "commit_context_reads_the_editor_state_while_the_branch_is_unborn",
        || {
            let repository = Repo::worktree();

            let empty = commit_context(&repository.path).unwrap();
            assert_eq!(empty.head, None);
            assert!(!empty.amend_published);
            assert_eq!(empty.staged_paths, 0);
            assert_eq!(empty.unmerged_paths, 0);
            assert_eq!(empty.identity_missing, None);
            assert!(empty.recent_messages.is_empty());
            assert!(empty.recent_authors.is_empty());
            assert_eq!(empty.template, None);
            assert_eq!(
                empty.signing,
                SigningConfig {
                    enabled: false,
                    format: None,
                    key_configured: false,
                }
            );

            // A template is where a new message starts, and signing is decided
            // by three settings the editor shows separately.
            repository.write("one.txt", "one\n");
            repository.write("nested/two.txt", "two\n");
            repository.stage_all();
            repository.write(
                "template.txt",
                "Template line\n# a comment of the template\n",
            );
            repository.git(&["config", "commit.template", "template.txt"]);
            repository.git(&["config", "commit.gpgsign", "true"]);
            repository.git(&["config", "gpg.format", "ssh"]);
            repository.git(&["config", "user.signingkey", "/keys/id_ed25519.pub"]);

            let context = commit_context(&repository.path).unwrap();
            assert_eq!(context.head, None);
            // The index is the truth about what a commit would contain.
            assert_eq!(context.staged_paths, 2);
            assert_eq!(
                context.template.as_deref(),
                Some("Template line\n# a comment of the template\n")
            );
            assert_eq!(
                context.signing,
                SigningConfig {
                    enabled: true,
                    format: Some("ssh".into()),
                    key_configured: true,
                }
            );
        },
    );
}

#[test]
fn commit_context_reports_a_published_head_and_the_recent_messages_and_authors() {
    with_isolated_config(
        "commit_context_reports_a_published_head_and_the_recent_messages_and_authors",
        || {
            let repository = Repo::worktree();
            repository.write("one.txt", "one\n");
            repository.stage_all();
            commit(&repository.path, &request("first\n\nthe first body")).unwrap();
            repository.write("two.txt", "two\n");
            repository.stage_all();
            let newest = commit(&repository.path, &request("second")).unwrap();

            let context = commit_context(&repository.path).unwrap();
            assert!(!context.amend_published);
            let head = context.head.expect("HEAD exists now");
            assert_eq!(head.oid, newest.oid);
            assert_eq!(head.parents, 1);
            assert_eq!(head.subject, "second");
            assert_eq!(head.message, "second");
            assert_eq!(
                context.recent_messages,
                ["second", "first\n\nthe first body"]
            );
            // Author and committer are the same person, so they are one entry.
            assert_eq!(
                context.recent_authors,
                ["Pitui Test <pitui@example.invalid>"]
            );

            // A commit of somebody else's is one more entry, after whoever
            // commits here more often.
            repository.git_as(
                OTHER_AUTHOR,
                OTHER_EMAIL,
                &["commit", "-q", "--allow-empty", "-m", "by somebody else"],
            );
            let context = commit_context(&repository.path).unwrap();
            assert_eq!(context.recent_messages[0], "by somebody else");
            assert_eq!(
                context.recent_authors,
                [
                    "Pitui Test <pitui@example.invalid>",
                    "Other Dev <other@example.invalid>",
                ]
            );

            // A remote-tracking ref that holds HEAD makes an amend rewrite a
            // commit that may be on a remote already.
            repository.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
            assert!(commit_context(&repository.path).unwrap().amend_published);
        },
    );
}

#[test]
fn commit_context_counts_the_conflicted_paths_a_merge_left_behind() {
    with_isolated_config(
        "commit_context_counts_the_conflicted_paths_a_merge_left_behind",
        || {
            let repository = Repo::worktree();
            repository.write("shared.txt", "base\n");
            repository.commit_fixture("base");
            repository.git(&["checkout", "-q", "-b", "side"]);
            repository.write("shared.txt", "side\n");
            repository.commit_fixture("side");
            repository.git(&["checkout", "-q", "main"]);
            repository.write("shared.txt", "main\n");
            repository.commit_fixture("main");
            let head = repository.head();

            let merge = repository.try_git(&["merge", "side"]);
            assert!(
                !merge.status.success(),
                "the fixture was meant to conflict: {}",
                String::from_utf8_lossy(&merge.stdout)
            );

            let context = commit_context(&repository.path).unwrap();
            assert_eq!(context.unmerged_paths, 1);

            // Git refuses the commit itself and says why, and the branch is left
            // exactly as it was.
            let error = commit(&repository.path, &request("Merge side")).unwrap_err();
            let failure = git_failure(&error);
            assert!(
                failure.message.contains("unmerged files"),
                "{}",
                failure.message
            );
            assert_eq!(failure.draft, None);
            assert_eq!(repository.head(), head);
        },
    );
}

#[test]
fn commit_context_offers_the_message_a_squash_left() {
    with_isolated_config("commit_context_offers_the_message_a_squash_left", || {
        let repository = Repo::worktree();
        repository.write("a.txt", "base\n");
        repository.commit_fixture("base");
        repository.git(&["checkout", "-q", "-b", "side"]);
        repository.write("d.txt", "d\n");
        repository.commit_fixture("side adds d");
        repository.git(&["checkout", "-q", "main"]);
        assert_eq!(
            commit_context(&repository.path).unwrap().squash_message,
            None
        );

        // Git's own squash: the changes staged, HEAD where it was, and the
        // message it prepared in the git-dir.
        let squash = repository.try_git(&["merge", "--squash", "side"]);
        assert!(
            squash.status.success(),
            "the fixture's squash failed: {}",
            String::from_utf8_lossy(&squash.stderr)
        );
        let context = commit_context(&repository.path).unwrap();
        assert_eq!((context.unmerged_paths, context.staged_paths), (0, 1));
        let message = context
            .squash_message
            .unwrap_or_else(|| panic!("expected the message of the squash"));
        let side = repository.git(&["rev-parse", "--short", "side"]);
        assert!(
            message.contains("Squashed commit of the following:")
                && message.contains("side adds d")
                && message.contains(&side),
            "{message} | {side}"
        );
        assert!(message.ends_with('\n'), "{message}");

        // Committing the staged changes is what Git waits for; the message is
        // gone afterwards, and so it is after the squash is undone.
        repository.git(&["commit", "-q", "-m", "one commit for side"]);
        assert_eq!(
            commit_context(&repository.path).unwrap().squash_message,
            None
        );
        repository.git(&["reset", "-q", "--hard", "HEAD~1"]);
        repository.try_git(&["merge", "--squash", "side"]);
        assert!(
            commit_context(&repository.path)
                .unwrap()
                .squash_message
                .is_some()
        );
        repository.git(&["reset", "-q", "--hard"]);
        assert_eq!(
            commit_context(&repository.path).unwrap().squash_message,
            None
        );
    });
}

#[test]
fn an_amend_of_an_unborn_branch_is_gits_own_refusal() {
    with_isolated_config("an_amend_of_an_unborn_branch_is_gits_own_refusal", || {
        let repository = Repo::worktree();
        repository.write("one.txt", "one\n");
        repository.stage_all();

        let error = commit(&repository.path, &amend("Nothing to amend")).unwrap_err();
        let failure = git_failure(&error);
        assert_eq!(
            failure.command,
            "git commit --quiet --cleanup=strip -F - --amend"
        );
        assert!(
            failure.message.contains("nothing to amend"),
            "{}",
            failure.message
        );
        assert_eq!(failure.draft, None);
        assert!(
            !repository
                .try_git(&["rev-parse", "--verify", "--quiet", "HEAD"])
                .status
                .success()
        );
    });
}
