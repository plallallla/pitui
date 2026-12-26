//! Integration tests for the statistics of the desktop client, all against
//! throwaway repositories on disk: an unborn branch is an empty statistic;
//! authors, weekdays, hours and months follow each author's own clock; a time
//! range and a limit bound the count; the scope is the branch, one commit or
//! every ref; a directory counts a commit once however many files changed in
//! it, and a rename touches both places; a merge counts as a commit without
//! files; a binary file is a file but no lines; and the refusals and the
//! cancel flag stop Git before it runs.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

use pitui_core::CommitHash;
use pitui_git::desktop::stats_ops::{
    AuthorCount, DirectoryHeat, MonthCount, Stats, StatsError, StatsRequest, StatsScope, stats,
};
use tempfile::TempDir;

const ADA: &str = "Ada";
const ADA_MAIL: &str = "ada@example.invalid";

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
const INHERITED_IDENTITY_ENV: [&str; 6] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_DATE",
];

/// A throwaway repository in `<temp>/repo` on an unborn branch `main`: the
/// tests commit what they need, as whom and when they need. The Git of the
/// fixture runs with an empty configuration of its own; the boundary under
/// test runs with this process's, so the repository configures what a host
/// could otherwise decide — line endings, signing, identity.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    path: PathBuf,
}

impl Repo {
    fn init() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let path = temp.path().join("repo");
        fs::create_dir_all(&path).unwrap();
        let repository = Self {
            _temp: temp,
            config,
            path,
        };
        repository.git(&["init", "--quiet", "-b", "main"]);
        // The files a test writes are the same bytes everywhere, so a fixture
        // reads back identically on macOS and on Windows.
        repository.git(&["config", "core.autocrlf", "false"]);
        repository.git(&["config", "user.name", "Pitui Test"]);
        repository.git(&["config", "user.email", "pitui@example.invalid"]);
        repository.git(&["config", "commit.gpgsign", "false"]);
        repository
    }

    /// The Git process of the fixture: an empty configuration of its own, and
    /// neither a repository nor an identity of the caller's environment.
    fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", ":");
        for name in INHERITED_REPO_ENV {
            command.env_remove(name);
        }
        for name in INHERITED_IDENTITY_ENV {
            command.env_remove(name);
        }
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self
            .command(&self.path)
            .args(args)
            .output()
            .expect("git executable to run");
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn stage(&self, paths: &[&str]) {
        let mut add = vec!["add", "--"];
        add.extend_from_slice(paths);
        self.git(&add);
    }

    /// A commit of the files named by `name` <`mail`> at the instant `when`,
    /// in that author's offset. Author and committer agree, so Git's
    /// `--since` and `--until`, which read the committer's clock, and `%aI`,
    /// which reads the author's, tell the same time.
    fn commit_as(
        &self,
        message: &str,
        paths: &[&str],
        name: &str,
        mail: &str,
        when: &str,
    ) -> CommitHash {
        self.stage(paths);
        let output = self
            .command(&self.path)
            .args(["commit", "--quiet", "-m", message])
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", mail)
            .env("GIT_COMMITTER_NAME", name)
            .env("GIT_COMMITTER_EMAIL", mail)
            .env("GIT_AUTHOR_DATE", when)
            .env("GIT_COMMITTER_DATE", when)
            .output()
            .expect("git executable to run");
        assert!(
            output.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.head()
    }

    /// A commit by Ada at an instant no test ranges over.
    fn commit(&self, message: &str, paths: &[&str]) -> CommitHash {
        self.commit_as(message, paths, ADA, ADA_MAIL, "2026-06-01T10:00:00+00:00")
    }

    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    fn short(&self, oid: &CommitHash) -> String {
        self.git(&["rev-parse", "--short", &oid.0])
    }
}

/// A request over `scope` without a time range, reading up to a hundred
/// commits.
fn request(scope: StatsScope) -> StatsRequest {
    StatsRequest {
        scope,
        since: None,
        until: None,
        limit: 100,
    }
}

fn count(repo: &Repo, request: &StatsRequest) -> Stats {
    stats(&repo.path, request, &AtomicBool::new(false)).unwrap()
}

/// The heat of `path`, which the statistic lists.
fn heat<'a>(stats: &'a Stats, path: &str) -> &'a DirectoryHeat {
    stats
        .directories
        .iter()
        .find(|heat| heat.path == path)
        .unwrap_or_else(|| panic!("{path:?} missing from {:?}", stats.directories))
}

fn author(name: &str, mail: &str, commits: u32) -> AuthorCount {
    AuthorCount {
        name: name.to_string(),
        email: mail.to_string(),
        commits,
    }
}

fn month(year: i32, month: u8, commits: u32) -> MonthCount {
    MonthCount {
        year,
        month,
        commits,
    }
}

/// Three commits on `main`, each by its own author at a chosen instant: Ada
/// on a Friday morning, Bob on a Saturday afternoon in +08:00, Ada again on
/// New Year's Day 2027 in -05:00. They are committed in that order, so the
/// walk reads them newest first.
fn dated() -> Repo {
    let repo = Repo::init();
    repo.write("a.txt", "a\n");
    repo.commit_as(
        "first",
        &["a.txt"],
        ADA,
        ADA_MAIL,
        "2026-12-25T09:00:00+00:00",
    );
    repo.write("b.txt", "b\n");
    repo.commit_as(
        "second",
        &["b.txt"],
        "Bob",
        "bob@example.invalid",
        "2026-12-26T13:30:00+08:00",
    );
    repo.write("c.txt", "c\n");
    repo.commit_as(
        "third",
        &["c.txt"],
        ADA,
        ADA_MAIL,
        "2027-01-01T23:00:00-05:00",
    );
    repo
}

#[test]
fn an_unborn_branch_is_an_empty_statistic() {
    let repo = Repo::init();
    for scope in [StatsScope::Head, StatsScope::All] {
        let stats = count(&repo, &request(scope));
        assert_eq!(stats.commits, 0);
        assert_eq!(stats.merges, 0);
        assert!(!stats.truncated);
        assert_eq!(stats.first, None);
        assert_eq!(stats.last, None);
        assert!(stats.by_author.is_empty());
        assert_eq!(stats.by_weekday, [0; 7]);
        assert_eq!(stats.by_hour, [0; 24]);
        assert!(stats.by_month.is_empty());
        assert!(stats.directories.is_empty());
        assert!(!stats.directories_truncated);
        assert_eq!(stats.lines_added, 0);
        assert_eq!(stats.lines_removed, 0);
    }
}

#[test]
fn authors_weekdays_hours_and_months_follow_the_author_s_clock() {
    let repo = dated();
    let stats = count(&repo, &request(StatsScope::Head));
    assert_eq!(stats.commits, 3);
    assert_eq!(stats.merges, 0);
    assert!(!stats.truncated);
    assert_eq!(
        stats.first.as_deref(),
        Some("2026-12-25T09:00:00Z"),
        "Git writes UTC as Z"
    );
    assert_eq!(stats.last.as_deref(), Some("2027-01-01T23:00:00-05:00"));
    assert_eq!(
        stats.by_author,
        [
            author(ADA, ADA_MAIL, 2),
            author("Bob", "bob@example.invalid", 1)
        ]
    );
    assert_eq!(
        stats.by_weekday,
        [0, 0, 0, 0, 2, 1, 0],
        "two Fridays, a Saturday"
    );
    assert_eq!(stats.by_hour[9], 1);
    assert_eq!(stats.by_hour[13], 1);
    assert_eq!(stats.by_hour[23], 1);
    assert_eq!(stats.by_hour.iter().sum::<u32>(), 3);
    assert_eq!(stats.by_month, [month(2026, 12, 2), month(2027, 1, 1)]);
    assert_eq!(stats.lines_added, 3);
    assert_eq!(stats.lines_removed, 0);
    let root = heat(&stats, "");
    assert_eq!((root.commits, root.files, root.own_commits), (3, 3, 3));
    assert_eq!(stats.directories.len(), 1, "every file is at the root");
}

#[test]
fn a_time_range_and_a_limit_bound_the_count() {
    let repo = dated();
    let since = StatsRequest {
        since: Some("2026-12-26T00:00:00+00:00".to_string()),
        ..request(StatsScope::Head)
    };
    let stats = count(&repo, &since);
    assert_eq!(stats.commits, 2);
    assert_eq!(stats.by_author.len(), 2);
    assert_eq!(stats.first.as_deref(), Some("2026-12-26T13:30:00+08:00"));
    let until = StatsRequest {
        until: Some("2026-12-26T00:00:00+00:00".to_string()),
        ..request(StatsScope::Head)
    };
    let stats = count(&repo, &until);
    assert_eq!(stats.commits, 1);
    assert_eq!(stats.last.as_deref(), Some("2026-12-25T09:00:00Z"));
    let both = StatsRequest {
        since: Some("2026-12-26T00:00:00+00:00".to_string()),
        until: Some("2026-12-27T00:00:00+00:00".to_string()),
        ..request(StatsScope::Head)
    };
    let stats = count(&repo, &both);
    assert_eq!(stats.commits, 1);
    assert_eq!(stats.by_author, [author("Bob", "bob@example.invalid", 1)]);
    let stats = count(
        &repo,
        &StatsRequest {
            limit: 2,
            ..request(StatsScope::Head)
        },
    );
    assert_eq!(stats.commits, 2);
    assert!(stats.truncated);
    assert_eq!(stats.first.as_deref(), Some("2026-12-26T13:30:00+08:00"));
    let stats = count(
        &repo,
        &StatsRequest {
            limit: 0,
            ..request(StatsScope::Head)
        },
    );
    assert_eq!(stats.commits, 1, "a limit of nothing is a limit of one");
    assert!(stats.truncated);
}

#[test]
fn a_scope_is_the_branch_one_commit_or_every_ref() {
    let repo = Repo::init();
    repo.write("a.txt", "a\n");
    let first = repo.commit("first", &["a.txt"]);
    repo.write("b.txt", "b\n");
    let second = repo.commit_as(
        "second",
        &["b.txt"],
        "Bob",
        "bob@example.invalid",
        "2026-06-01T11:00:00+00:00",
    );
    repo.git(&["checkout", "--quiet", "-b", "side", &first.0]);
    repo.write("s.txt", "s\n");
    let side = repo.commit_as(
        "side work",
        &["s.txt"],
        "Cyr",
        "cyr@example.invalid",
        "2026-06-02T10:00:00+00:00",
    );
    repo.git(&["checkout", "--quiet", "main"]);

    let branch = count(&repo, &request(StatsScope::Head));
    assert_eq!(branch.commits, 2);
    assert_eq!(branch.by_author.len(), 2);
    assert!(!branch.truncated);

    let one = count(&repo, &request(StatsScope::Commit(first.clone())));
    assert_eq!(one.commits, 1);
    assert_eq!(one.by_author, [author(ADA, ADA_MAIL, 1)]);

    let from_side = count(&repo, &request(StatsScope::Commit(side.clone())));
    assert_eq!(from_side.commits, 2);
    assert_eq!(from_side.by_author.len(), 2);

    let every = count(&repo, &request(StatsScope::All));
    assert_eq!(every.commits, 3);
    assert_eq!(every.by_author.len(), 3);
    assert_eq!(heat(&every, "").files, 3);

    let refused = |text: &str| {
        let outcome = stats(
            &repo.path,
            &request(StatsScope::Commit(CommitHash(text.to_string()))),
            &AtomicBool::new(false),
        );
        assert!(
            matches!(outcome, Err(StatsError::Refused(_))),
            "{text:?}: {outcome:?}"
        );
    };
    refused("HEAD");
    refused(&repo.short(&second));
    refused("");
    refused("--all");
}

#[test]
fn a_directory_counts_a_commit_once_and_a_rename_in_both_places() {
    let repo = Repo::init();
    repo.write("src/a.rs", "1\n2\n3\n");
    repo.write("src/b.rs", "b\n");
    repo.write("docs/x.md", "# hi\n");
    repo.commit("add", &["src/a.rs", "src/b.rs", "docs/x.md"]);
    repo.write("src/b.rs", "b\nb2\n");
    repo.stage(&["src/b.rs"]);
    fs::create_dir_all(repo.path.join("lib")).unwrap();
    repo.git(&["mv", "src/a.rs", "lib/a.rs"]);
    repo.commit("move", &["src/b.rs", "lib/a.rs"]);

    let stats = count(&repo, &request(StatsScope::Head));
    assert_eq!(stats.commits, 2);
    assert_eq!(stats.lines_added, 6, "the rename itself adds nothing");
    assert_eq!(stats.lines_removed, 0);
    assert_eq!(
        stats
            .directories
            .iter()
            .map(|heat| heat.path.as_str())
            .collect::<Vec<_>>(),
        ["", "src", "docs", "lib"],
        "most commits first, then by path"
    );
    let root = heat(&stats, "");
    assert_eq!((root.commits, root.files, root.own_commits), (2, 4, 0));
    let src = heat(&stats, "src");
    assert_eq!(
        (src.commits, src.files, src.own_commits),
        (2, 2, 2),
        "two files in one commit count once; the renamed file stays counted here"
    );
    let docs = heat(&stats, "docs");
    assert_eq!((docs.commits, docs.files, docs.own_commits), (1, 1, 1));
    let lib = heat(&stats, "lib");
    assert_eq!((lib.commits, lib.files, lib.own_commits), (1, 1, 1));
    assert!(!stats.directories_truncated);
}

#[test]
fn a_merge_is_a_commit_without_files() {
    let repo = Repo::init();
    repo.write("a.txt", "a\n");
    repo.commit("first", &["a.txt"]);
    repo.git(&["checkout", "--quiet", "-b", "side"]);
    repo.write("s.txt", "s\n");
    repo.commit("side", &["s.txt"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("m.txt", "m\n");
    repo.commit("main", &["m.txt"]);
    repo.git(&["merge", "--quiet", "--no-ff", "-m", "merge side", "side"]);

    let stats = count(&repo, &request(StatsScope::Head));
    assert_eq!(stats.commits, 4);
    assert_eq!(stats.merges, 1);
    assert_eq!(
        stats.by_author,
        [
            author(ADA, ADA_MAIL, 3),
            author("Pitui Test", "pitui@example.invalid", 1),
        ],
        "the merge commit carries the configured identity"
    );
    let root = heat(&stats, "");
    assert_eq!(
        (root.commits, root.files, root.own_commits),
        (3, 3, 3),
        "the merge lists no files, so it heats no directory"
    );
}

#[test]
fn a_binary_file_is_a_file_but_no_lines() {
    let repo = Repo::init();
    repo.write("t.txt", "t\n");
    fs::write(repo.path.join("bin.dat"), [0x00, 0xff, 0xfe, 0x00, 0x0a]).unwrap();
    repo.commit("bits", &["t.txt", "bin.dat"]);
    let stats = count(&repo, &request(StatsScope::Head));
    assert_eq!(stats.lines_added, 1);
    assert_eq!(stats.lines_removed, 0);
    assert_eq!(heat(&stats, "").files, 2);
}

#[test]
fn a_cancel_flag_set_beforehand_stops_before_git_runs() {
    let repo = dated();
    let cancel = AtomicBool::new(true);
    for scope in [StatsScope::Head, StatsScope::All] {
        assert!(matches!(
            stats(&repo.path, &request(scope), &cancel),
            Err(StatsError::Cancelled)
        ));
    }
    let repo = Repo::init();
    assert!(matches!(
        stats(&repo.path, &request(StatsScope::Head), &cancel),
        Err(StatsError::Cancelled)
    ));
}

#[test]
fn a_date_that_is_not_a_date_is_refused_before_git_runs() {
    let repo = dated();
    for bad in ["yesterday", "2026-13-01", "-1 week", "2026-12-26\nx"] {
        let request = StatsRequest {
            since: Some(bad.to_string()),
            ..request(StatsScope::Head)
        };
        let outcome = stats(&repo.path, &request, &AtomicBool::new(false));
        assert!(
            matches!(outcome, Err(StatsError::Refused(_))),
            "{bad:?}: {outcome:?}"
        );
    }
    let request = StatsRequest {
        since: Some("2027-01-01".to_string()),
        ..request(StatsScope::Head)
    };
    assert_eq!(count(&repo, &request).commits, 1, "a day is a date");
}

#[test]
fn a_directory_that_is_not_a_repository_is_a_git_failure() {
    let temp = tempfile::tempdir().unwrap();
    for scope in [StatsScope::Head, StatsScope::All] {
        assert!(matches!(
            stats(temp.path(), &request(scope), &AtomicBool::new(false)),
            Err(StatsError::Git(_))
        ));
    }
}

#[test]
fn nothing_here_leaves_the_repository_changed() {
    let repo = dated();
    let before = repo.git(&["for-each-ref"]);
    let head = repo.head();
    let status = repo.git(&["status", "--porcelain"]);
    count(&repo, &request(StatsScope::All));
    assert_eq!(repo.git(&["for-each-ref"]), before);
    assert_eq!(repo.head(), head);
    assert_eq!(repo.git(&["status", "--porcelain"]), status);
    assert!(!repo.path.join(".git").join("index.lock").exists());
}
