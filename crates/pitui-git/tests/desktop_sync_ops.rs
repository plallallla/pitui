//! Integration tests for pushing, pulling and fast-forwarding through the
//! desktop boundary, all against throwaway repositories whose remote is a bare
//! repository on disk: a plan says what Git would do without doing it, a push
//! moves the remote refs and the tracking ref, a rejected ref is a report with
//! Git's reason, a lease lets a rewritten branch through and refuses a remote
//! that moved, an atomic push moves nothing when one ref is refused, a pull
//! reports what it did and a conflict it stopped on, and the boundaries around
//! cancelling, a timeout, a hook and a name Git was never given.

use std::{
    fs, io,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use pitui_core::CommitHash;
use pitui_git::desktop::remote_ops::RemoteError;
use pitui_git::desktop::sync_ops::{
    Autostash, FastForwardError, FastForwardOutcome, Lease, PullError, PullOptions, PullOutcome,
    PullReport, PullStrategy, PushError, PushOptions, PushOutcome, PushReport, PushTarget,
    PushUpdate, SyncEvent, fast_forward, pull, push, push_plan,
};
use pitui_git::desktop::{RefError, ref_ops};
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

/// What a failure names instead of the arguments Git was given.
const PUSH_COMMAND: &str = "git push [--dry-run] [--atomic] [--follow-tags] [--force-with-lease=<ref>:<oid>] -- <remote> <src>:<dst>…";

/// A cancel that comes while Git is still working.
const SOON: Duration = Duration::from_millis(300);

/// Well before a Git that was stopped could have got there on its own.
const STOPPED_WITHIN: Duration = Duration::from_secs(20);

/// The `file://` address of a repository on disk, as the dialogs take it.
fn file_url(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

/// A throwaway repository in `<temp>/repo` with a bare `origin` next to it in
/// `<temp>/origin.git`, reached over `file://`: pushes and pulls stay on disk
/// and transfer real packs. The Git of the fixture runs with an empty
/// configuration of its own; the boundary under test runs with this process's,
/// so the repository configures what a host could otherwise decide — line
/// endings, signing, identity.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    origin: PathBuf,
    path: PathBuf,
}

impl Repo {
    /// A repository on `main` without any commit and without a remote.
    fn unborn() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let origin = temp.path().join("origin.git");
        let path = temp.path().join("repo");
        fs::create_dir_all(&path).unwrap();
        let repository = Self {
            _temp: temp,
            config,
            origin,
            path,
        };
        repository.git(&["init", "--quiet", "-b", "main"]);
        repository.git(&["config", "core.autocrlf", "false"]);
        repository.git(&["config", "user.name", AUTHOR]);
        repository.git(&["config", "user.email", EMAIL]);
        repository.git(&["config", "tag.gpgsign", "false"]);
        repository.git(&["config", "commit.gpgsign", "false"]);
        repository
    }

    /// [`Repo::unborn`] with a bare `origin` as its remote and one commit on
    /// `main`, pushed and set up as the upstream of `main`.
    fn cloned() -> Self {
        let repository = Self::unborn();
        let base = repository._temp.path().to_path_buf();
        let origin = repository.origin.to_string_lossy().to_string();
        repository.git_in(&base, &["init", "--quiet", "--bare", "-b", "main", &origin]);
        let url = repository.origin_url();
        repository.git(&["remote", "add", "origin", &url]);
        repository.write("a.txt", "a\n");
        repository.commit("initial", &["a.txt"]);
        repository.git(&["push", "--quiet", "--set-upstream", "origin", "main"]);
        repository
    }

    /// The address of the bare origin.
    fn origin_url(&self) -> String {
        file_url(&self.origin)
    }

    /// A second clone of the origin at `<temp>/<name>` with the fixture's
    /// identity: what is pushed from it reaches the repository under test only
    /// through a fetch or a pull.
    fn other_clone(&self, name: &str) -> PathBuf {
        let path = self._temp.path().join(name);
        let location = path.to_string_lossy().to_string();
        let url = self.origin_url();
        self.git_in(self._temp.path(), &["clone", "--quiet", &url, &location]);
        self.git_in(&path, &["config", "user.name", AUTHOR]);
        self.git_in(&path, &["config", "user.email", EMAIL]);
        path
    }

    /// The Git process of the fixture: an empty configuration of its own, and
    /// neither a repository nor an identity of the caller's environment.
    fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new("git");
        command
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
        let output = self
            .command(directory)
            .args(args)
            .output()
            .expect("git executable to run");
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.path, args)
    }

    /// Runs Git where a failure is part of the fixture, for example reading a
    /// ref that is meant to be gone.
    fn attempt(&self, directory: &Path, args: &[&str]) -> Output {
        self.command(directory).args(args).output().unwrap()
    }

    /// Runs Git the way the library does, with the environment of this
    /// process: what Git read there when a report disagrees with the fixture.
    fn raw(&self, args: &[&str]) -> Output {
        let mut command = Command::new("git");
        command.current_dir(&self.path).args(args).output().unwrap()
    }

    /// Whether a ref exists in the repository at `directory`.
    fn has_ref_in(&self, directory: &Path, r#ref: &str) -> bool {
        self.attempt(directory, &["rev-parse", "--verify", "--quiet", r#ref])
            .status
            .success()
    }

    fn has_ref(&self, r#ref: &str) -> bool {
        self.has_ref_in(&self.path, r#ref)
    }

    fn write_in(&self, directory: &Path, name: &str, contents: &str) {
        let path = directory.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn write(&self, name: &str, contents: &str) {
        self.write_in(&self.path, name, contents);
    }

    /// A fixture commit of the files named under `directory`, with the
    /// identity of the repository; the new `HEAD`.
    fn commit_in(&self, directory: &Path, message: &str, paths: &[&str]) -> String {
        let mut add = vec!["add", "--"];
        add.extend_from_slice(paths);
        self.git_in(directory, &add);
        self.git_in(directory, &["commit", "--quiet", "-m", message]);
        self.git_in(directory, &["rev-parse", "HEAD"])
    }

    fn commit(&self, message: &str, paths: &[&str]) -> String {
        self.commit_in(&self.path, message, paths)
    }

    /// The full object id of `HEAD`.
    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// The commit a ref points at.
    fn oid_of(&self, r#ref: &str) -> String {
        self.git(&["rev-parse", r#ref])
    }

    /// The commit a ref points at on the origin.
    fn origin_oid(&self, r#ref: &str) -> String {
        self.git_in(&self.origin, &["rev-parse", r#ref])
    }

    /// Moves `origin/main` and the local `main` apart: the other clone pushes
    /// a commit of its own, the repository under test makes one and fetches.
    /// The other clone is returned for the test to push more from.
    fn diverge(&self) -> PathBuf {
        let other = self.other_clone("other");
        self.write_in(&other, "other.txt", "other\n");
        self.commit_in(&other, "upstream", &["other.txt"]);
        self.git_in(&other, &["push", "--quiet", "origin", "main"]);
        self.write("local.txt", "local\n");
        self.commit("local", &["local.txt"]);
        self.git(&["fetch", "--quiet", "origin"]);
        other
    }

    /// Both sides change the same line of `a.txt`, pushed and fetched.
    fn conflicting_sides(&self) -> PathBuf {
        let other = self.other_clone("other");
        self.write_in(&other, "a.txt", "theirs\n");
        self.commit_in(&other, "theirs", &["a.txt"]);
        self.git_in(&other, &["push", "--quiet", "origin", "main"]);
        self.write("a.txt", "ours\n");
        self.commit("ours", &["a.txt"]);
        self.git(&["fetch", "--quiet", "origin"]);
        other
    }

    /// A hook script at `path`.
    fn hook(&self, path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn status(&self) -> String {
        self.git(&["status", "--porcelain"])
    }

    /// How many parents the commit at `HEAD` has.
    fn parents(&self) -> usize {
        self.git(&["rev-list", "--parents", "-1", "HEAD"])
            .split_whitespace()
            .count()
            - 1
    }

    fn stash_list(&self) -> String {
        self.git(&["stash", "list"])
    }
}

fn branch(name: &str) -> PushTarget {
    PushTarget::Branch {
        name: name.to_string(),
        to: None,
    }
}

fn tag(name: &str) -> PushTarget {
    PushTarget::Tag(name.to_string())
}

/// Asks Git what pushing `targets` to the origin would do.
fn plan(
    repo: &Repo,
    targets: &[PushTarget],
    options: &PushOptions,
) -> Result<PushReport, PushError> {
    let cancel = AtomicBool::new(false);
    push_plan(&repo.path, "origin", targets, options, &cancel, None)
}

/// Pushes `targets` to the origin, collecting the events Git reported.
fn push_events(
    repo: &Repo,
    targets: &[PushTarget],
    options: &PushOptions,
) -> (Result<PushReport, PushError>, Vec<SyncEvent>) {
    let cancel = AtomicBool::new(false);
    let mut events = Vec::new();
    let outcome = push(
        &repo.path,
        "origin",
        targets,
        options,
        &cancel,
        None,
        &mut |event| events.push(event.clone()),
    );
    (outcome, events)
}

/// Pulls with `options`, collecting the events Git reported.
fn pull_events(
    repo: &Repo,
    options: &PullOptions,
) -> (Result<PullReport, PullError>, Vec<SyncEvent>) {
    let cancel = AtomicBool::new(false);
    let mut events = Vec::new();
    let outcome = pull(&repo.path, options, &cancel, None, &mut |event| {
        events.push(event.clone());
    });
    (outcome, events)
}

/// The row of the report that is about the remote ref `name`.
fn update<'a>(report: &'a PushReport, name: &str) -> &'a PushUpdate {
    report
        .updates
        .iter()
        .find(|update| update.name() == name)
        .unwrap_or_else(|| panic!("no update for {name}: {:?}", report.updates))
}

fn lease(reference: &str, expected: &str) -> Lease {
    Lease {
        reference: reference.to_string(),
        expected: CommitHash(expected.to_string()),
    }
}

fn pull_options(strategy: PullStrategy, autostash: bool) -> PullOptions {
    PullOptions {
        strategy,
        autostash,
    }
}

fn saw_progress(events: &[SyncEvent]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, SyncEvent::Progress(_)))
}

/// A server on 127.0.0.1 that accepts Git's `git://` connections and never
/// answers: a Git talking to it waits until something stops it.
struct HangingServer {
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl HangingServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let mut held: Vec<TcpStream> = Vec::new();
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => held.push(stream),
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
                drop(held);
            })
        };
        Self {
            url: format!("git://127.0.0.1:{port}/none.git"),
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for HangingServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

#[test]
fn a_plan_says_what_a_push_would_do_without_doing_it() {
    let repo = Repo::cloned();
    let before = repo.head();
    repo.write("local.txt", "local\n");
    let after = repo.commit("local", &["local.txt"]);
    repo.git(&["branch", "--quiet", "feature"]);
    repo.git(&["tag", "v1"]);

    let report = plan(
        &repo,
        &[branch("main"), branch("feature"), tag("v1")],
        &PushOptions::default(),
    )
    .unwrap();
    assert_eq!(report.remote, "origin");
    assert!(report.url.ends_with("origin.git"), "{}", report.url);
    assert_eq!(report.moved(), 3);
    assert_eq!(report.rejected(), 0);
    assert_eq!(update(&report, "main").outcome, PushOutcome::FastForward);
    let main = update(&report, "main");
    assert!(
        main.from
            .as_deref()
            .is_some_and(|from| before.starts_with(from))
            && main.to.as_deref().is_some_and(|to| after.starts_with(to))
    );
    assert_eq!(update(&report, "feature").outcome, PushOutcome::New);
    assert_eq!(update(&report, "v1").outcome, PushOutcome::New);
    assert_eq!(update(&report, "v1").reference, "refs/tags/v1");

    // Nothing moved on the origin, and no tracking ref was written.
    assert_eq!(repo.origin_oid("main"), before);
    assert!(!repo.has_ref_in(&repo.origin, "refs/heads/feature"));
    assert!(!repo.has_ref_in(&repo.origin, "refs/tags/v1"));
    assert!(!repo.has_ref("refs/remotes/origin/feature"));
}

#[test]
fn a_push_moves_the_remote_refs_and_the_tracking_refs() {
    let repo = Repo::cloned();
    repo.write("local.txt", "local\n");
    repo.commit("local", &["local.txt"]);
    repo.git(&["branch", "--quiet", "feature"]);
    repo.git(&["tag", "v1"]);

    let (outcome, events) = push_events(
        &repo,
        &[branch("main"), branch("feature"), tag("v1")],
        &PushOptions::default(),
    );
    let report = outcome.unwrap();
    assert_eq!(report.moved(), 3);
    assert!(saw_progress(&events), "{events:?}");
    assert_eq!(repo.origin_oid("main"), repo.head());
    assert_eq!(repo.oid_of("refs/remotes/origin/main"), repo.head());
    assert!(repo.has_ref_in(&repo.origin, "refs/heads/feature"));
    assert!(repo.has_ref_in(&repo.origin, "refs/tags/v1"));
    assert_eq!(
        repo.oid_of("refs/remotes/origin/feature"),
        repo.oid_of("feature")
    );

    let (again, _) = push_events(&repo, &[branch("main")], &PushOptions::default());
    let again = again.unwrap();
    assert_eq!(again.moved(), 0);
    assert_eq!(update(&again, "main").outcome, PushOutcome::UpToDate);
}

#[test]
fn a_branch_is_pushed_under_another_name_and_a_remote_branch_is_deleted() {
    let repo = Repo::cloned();
    let head = repo.head();
    let (outcome, _) = push_events(
        &repo,
        &[PushTarget::Branch {
            name: "main".to_string(),
            to: Some("renamed".to_string()),
        }],
        &PushOptions::default(),
    );
    let report = outcome.unwrap();
    let renamed = update(&report, "renamed");
    assert_eq!(renamed.outcome, PushOutcome::New);
    assert_eq!(renamed.source.as_deref(), Some("refs/heads/main"));
    assert_eq!(repo.origin_oid("refs/heads/renamed"), head);

    let (outcome, _) = push_events(
        &repo,
        &[PushTarget::Delete("refs/heads/renamed".to_string())],
        &PushOptions::default(),
    );
    let report = outcome.unwrap();
    assert_eq!(update(&report, "renamed").outcome, PushOutcome::Deleted);
    assert_eq!(update(&report, "renamed").source, None);
    assert_eq!(report.moved(), 1);
    assert!(!repo.has_ref_in(&repo.origin, "refs/heads/renamed"));

    // Git reports a branch that is not there as deleted as well.
    let (outcome, _) = push_events(
        &repo,
        &[PushTarget::Delete("refs/tags/never".to_string())],
        &PushOptions::default(),
    );
    assert_eq!(outcome.unwrap().updates[0].outcome, PushOutcome::Deleted);
}

#[test]
fn a_rejected_push_is_a_report_with_gits_reason_and_the_hints() {
    let repo = Repo::cloned();
    repo.diverge();
    let origin_main = repo.origin_oid("main");

    let report = plan(&repo, &[branch("main")], &PushOptions::default()).unwrap();
    assert_eq!(report.moved(), 0);
    assert_eq!(report.rejected(), 1);
    assert!(!report.partial());
    let refused = update(&report, "main");
    assert_eq!(
        refused.outcome,
        PushOutcome::Rejected {
            status: "rejected".to_string(),
            reason: Some("non-fast-forward".to_string()),
        }
    );
    assert!(report.needs_lease());
    let again = repo.raw(&[
        "push",
        "--dry-run",
        "--porcelain",
        "--",
        "origin",
        "refs/heads/main:refs/heads/main",
    ]);
    let config = repo.raw(&["config", "--list", "--show-origin"]);
    let version = repo.raw(&["--version"]);
    // One line: the CI report keeps only the two lines after a panic.
    let flat = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .trim()
            .replace(['\n', '\r'], " | ")
    };
    assert!(
        report.notes.iter().any(|note| note.contains("hint:")),
        "notes: {:?} | git: {} | dry run again, as this process runs Git: {} {} | config Git reads: {}",
        report.notes,
        flat(&version.stdout),
        flat(&again.stdout),
        flat(&again.stderr),
        flat(&config.stdout)
    );

    // The push itself is the same report, and nothing moved.
    let (outcome, _) = push_events(&repo, &[branch("main")], &PushOptions::default());
    assert_eq!(outcome.unwrap(), report);
    assert_eq!(repo.origin_oid("main"), origin_main);
}

#[test]
fn a_lease_lets_a_rewritten_branch_through_and_refuses_a_remote_that_moved() {
    let repo = Repo::cloned();
    let other = repo.diverge();
    let expected = repo.oid_of("origin/main");

    let options = PushOptions {
        leases: vec![lease("refs/heads/main", &expected)],
        ..PushOptions::default()
    };
    let report = plan(&repo, &[branch("main")], &options).unwrap();
    assert_eq!(update(&report, "main").outcome, PushOutcome::Forced);
    assert!(!report.needs_lease());

    let (outcome, _) = push_events(&repo, &[branch("main")], &options);
    let report = outcome.unwrap();
    assert_eq!(update(&report, "main").outcome, PushOutcome::Forced);
    assert_eq!(repo.origin_oid("main"), repo.head());
    assert_eq!(repo.oid_of("refs/remotes/origin/main"), repo.head());

    // The remote moves again: the commit the lease names is no longer there.
    let local = repo.head();
    repo.git_in(&other, &["fetch", "--quiet", "origin"]);
    repo.git_in(&other, &["reset", "--quiet", "--hard", "origin/main"]);
    repo.write_in(&other, "other.txt", "again\n");
    repo.commit_in(&other, "again", &["other.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);
    repo.git(&["fetch", "--quiet", "origin"]);
    let report = plan(&repo, &[branch("main")], &options).unwrap();
    assert_eq!(
        update(&report, "main").outcome,
        PushOutcome::Rejected {
            status: "rejected".to_string(),
            reason: Some("stale info".to_string()),
        }
    );
    assert!(!report.needs_lease());
    assert_ne!(repo.origin_oid("main"), local);
}

#[test]
fn an_atomic_push_moves_nothing_when_one_ref_is_refused() {
    let repo = Repo::cloned();
    repo.diverge();
    let origin_main = repo.origin_oid("main");
    repo.git(&["branch", "--quiet", "feature"]);
    let targets = [branch("main"), branch("feature")];

    let options = PushOptions {
        atomic: true,
        ..PushOptions::default()
    };
    let (outcome, _) = push_events(&repo, &targets, &options);
    let report = outcome.unwrap();
    assert_eq!(report.moved(), 0);
    assert_eq!(report.rejected(), 2);
    assert!(!report.partial());
    assert_eq!(
        update(&report, "feature").outcome,
        PushOutcome::Rejected {
            status: "rejected".to_string(),
            reason: Some("atomic push failed".to_string()),
        }
    );
    assert!(!repo.has_ref_in(&repo.origin, "refs/heads/feature"));
    assert_eq!(repo.origin_oid("main"), origin_main);

    // Without the atomic push the other ref goes through: a partial success.
    let (outcome, _) = push_events(&repo, &targets, &PushOptions::default());
    let report = outcome.unwrap();
    assert_eq!((report.moved(), report.rejected()), (1, 1));
    assert!(report.partial());
    assert!(report.needs_lease());
    assert!(repo.has_ref_in(&repo.origin, "refs/heads/feature"));
    assert_eq!(repo.origin_oid("main"), origin_main);
}

#[test]
fn follow_tags_takes_annotated_tags_along_and_leaves_the_others() {
    let repo = Repo::cloned();
    repo.write("local.txt", "local\n");
    repo.commit("local", &["local.txt"]);
    repo.git(&["tag", "v1"]);
    repo.git(&["tag", "--annotate", "--message", "release", "v2"]);

    let options = PushOptions {
        follow_tags: true,
        ..PushOptions::default()
    };
    let report = plan(&repo, &[branch("main")], &options).unwrap();
    assert_eq!(report.updates.len(), 2, "{:?}", report.updates);
    assert_eq!(update(&report, "v2").outcome, PushOutcome::New);
    assert!(!report.updates.iter().any(|update| update.name() == "v1"));

    let (outcome, _) = push_events(&repo, &[branch("main")], &options);
    assert_eq!(outcome.unwrap().moved(), 2);
    assert!(repo.has_ref_in(&repo.origin, "refs/tags/v2"));
    assert!(!repo.has_ref_in(&repo.origin, "refs/tags/v1"));
}

#[test]
fn a_remote_that_declines_the_push_is_reported_with_its_message() {
    let repo = Repo::cloned();
    repo.hook(
        &repo.origin.join("hooks").join("pre-receive"),
        "#!/bin/sh\necho \"policy: no direct pushes to main\" >&2\nexit 1\n",
    );
    repo.write("local.txt", "local\n");
    repo.commit("local", &["local.txt"]);
    let origin_main = repo.origin_oid("main");

    let (outcome, _) = push_events(&repo, &[branch("main")], &PushOptions::default());
    let report = outcome.unwrap();
    assert_eq!(report.moved(), 0);
    assert_eq!(
        update(&report, "main").outcome,
        PushOutcome::Rejected {
            status: "remote rejected".to_string(),
            reason: Some("pre-receive hook declined".to_string()),
        }
    );
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("policy: no direct pushes to main")),
        "{:?}",
        report.notes
    );
    assert_eq!(repo.origin_oid("main"), origin_main);
}

#[test]
fn a_local_hook_that_refuses_the_push_is_a_failure() {
    let repo = Repo::cloned();
    repo.hook(
        &repo.path.join(".git").join("hooks").join("pre-push"),
        "#!/bin/sh\necho \"local policy says no\" >&2\nexit 1\n",
    );
    repo.write("local.txt", "local\n");
    repo.commit("local", &["local.txt"]);
    let origin_main = repo.origin_oid("main");

    let (outcome, _) = push_events(&repo, &[branch("main")], &PushOptions::default());
    match outcome.unwrap_err() {
        PushError::Git(failure) => {
            assert_eq!(failure.command, PUSH_COMMAND);
            assert!(
                failure.stderr.contains("local policy says no"),
                "{}",
                failure.stderr
            );
        }
        other => panic!("expected a Git failure, got {other:?}"),
    }
    assert_eq!(repo.origin_oid("main"), origin_main);
}

#[test]
fn a_name_or_a_ref_git_was_never_given_never_reaches_git() {
    let repo = Repo::cloned();
    let cancel = AtomicBool::new(false);
    let nothing = |targets: &[PushTarget], options: &PushOptions| {
        push_plan(&repo.path, "origin", targets, options, &cancel, None)
    };

    match push_plan(
        &repo.path,
        "nope",
        &[branch("main")],
        &PushOptions::default(),
        &cancel,
        None,
    )
    .unwrap_err()
    {
        PushError::Remote(RemoteError::Missing(name)) => assert_eq!(name, "nope"),
        other => panic!("expected a missing remote, got {other:?}"),
    }
    match push_plan(
        &repo.path,
        "--upload-pack=x",
        &[branch("main")],
        &PushOptions::default(),
        &cancel,
        None,
    )
    .unwrap_err()
    {
        PushError::Remote(RemoteError::Invalid { field, .. }) => assert_eq!(field, "name"),
        other => panic!("expected an invalid remote, got {other:?}"),
    }
    assert!(matches!(
        nothing(&[], &PushOptions::default()).unwrap_err(),
        PushError::Ref(RefError::Invalid { reason, .. }) if reason == "Nothing to push."
    ));
    for (target, name) in [
        (branch("nothere"), "nothere".to_string()),
        (tag("nothere"), "nothere".to_string()),
        (branch("--force"), "--force".to_string()),
        (tag("bad..name"), "bad..name".to_string()),
        (branch("a:b"), "a:b".to_string()),
    ] {
        match nothing(&[target], &PushOptions::default()).unwrap_err() {
            PushError::Ref(RefError::Missing { name: found }) => assert_eq!(found, name),
            PushError::Ref(RefError::Invalid { name: found, .. }) if name != "nothere" => {
                assert_eq!(found, name)
            }
            other => panic!("expected {name:?} to be refused, got {other:?}"),
        }
    }
    assert!(matches!(
        nothing(
            &[PushTarget::Delete("refs/notes/commits".to_string())],
            &PushOptions::default()
        )
        .unwrap_err(),
        PushError::Ref(RefError::Invalid { .. })
    ));
    let short = PushOptions {
        leases: vec![lease("refs/heads/main", "abc123")],
        ..PushOptions::default()
    };
    assert!(matches!(
        nothing(&[branch("main")], &short).unwrap_err(),
        PushError::Ref(RefError::Invalid { .. })
    ));
    let odd = PushOptions {
        leases: vec![lease("--all", &"0".repeat(40))],
        ..PushOptions::default()
    };
    assert!(matches!(
        nothing(&[branch("main")], &odd).unwrap_err(),
        PushError::Ref(RefError::Invalid { .. })
    ));
    assert_eq!(repo.origin_oid("main"), repo.oid_of("origin/main"));
}

#[test]
fn a_cancelled_push_stops_git_and_a_preset_cancel_never_pushes() {
    let repo = Repo::cloned();
    let server = HangingServer::start();
    repo.git(&["remote", "add", "hanging", &server.url]);
    repo.write("local.txt", "local\n");
    repo.commit("local", &["local.txt"]);

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let cancel = Arc::clone(&cancel);
        thread::spawn(move || {
            thread::sleep(SOON);
            cancel.store(true, Ordering::SeqCst);
        });
    }
    let started = Instant::now();
    let outcome = push(
        &repo.path,
        "hanging",
        &[branch("main")],
        &PushOptions::default(),
        &cancel,
        None,
        &mut |_| {},
    );
    assert!(matches!(outcome.unwrap_err(), PushError::Cancelled));
    assert!(started.elapsed() < STOPPED_WITHIN);

    let cancel = AtomicBool::new(true);
    let started = Instant::now();
    let outcome = push(
        &repo.path,
        "hanging",
        &[branch("main")],
        &PushOptions::default(),
        &cancel,
        None,
        &mut |_| {},
    );
    assert!(matches!(outcome.unwrap_err(), PushError::Cancelled));
    assert!(started.elapsed() < STOPPED_WITHIN);
}

#[test]
fn a_push_past_its_timeout_is_stopped() {
    let repo = Repo::cloned();
    let server = HangingServer::start();
    repo.git(&["remote", "add", "hanging", &server.url]);
    repo.write("local.txt", "local\n");
    repo.commit("local", &["local.txt"]);

    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let outcome = push(
        &repo.path,
        "hanging",
        &[branch("main")],
        &PushOptions::default(),
        &cancel,
        Some(SOON),
        &mut |_| {},
    );
    assert!(matches!(outcome.unwrap_err(), PushError::Timeout));
    assert!(started.elapsed() < STOPPED_WITHIN);
    assert_eq!(repo.origin_oid("main"), repo.oid_of("origin/main"));
}

#[test]
fn a_pull_that_fast_forwards_reports_the_range() {
    let repo = Repo::cloned();
    let before = repo.head();
    let other = repo.other_clone("other");
    repo.write_in(&other, "other.txt", "other\n");
    let theirs = repo.commit_in(&other, "upstream", &["other.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);

    let (outcome, events) = pull_events(&repo, &PullOptions::default());
    let report = outcome.unwrap();
    assert_eq!(report.upstream, "origin/main");
    assert_eq!(
        report.outcome,
        PullOutcome::FastForward {
            from: Some(CommitHash(before.clone())),
            to: CommitHash(theirs.clone()),
        }
    );
    assert_eq!(report.autostash, Autostash::NotNeeded);
    assert!(saw_progress(&events), "{events:?}");
    assert_eq!(repo.head(), theirs);
    assert_eq!(repo.oid_of("refs/remotes/origin/main"), theirs);

    let (again, _) = pull_events(&repo, &PullOptions::default());
    assert_eq!(again.unwrap().outcome, PullOutcome::AlreadyUpToDate);
}

#[test]
fn a_pull_that_merges_reports_the_merge_commit() {
    let repo = Repo::cloned();
    repo.diverge();

    let (outcome, _) = pull_events(&repo, &PullOptions::default());
    let report = outcome.unwrap();
    assert_eq!(report.outcome, PullOutcome::Merged);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("Merge made by"))
    );
    assert_eq!(repo.parents(), 2);
}

#[test]
fn a_pull_that_rebases_reports_the_rebase() {
    let repo = Repo::cloned();
    repo.diverge();
    let local = repo.head();

    let (outcome, _) = pull_events(&repo, &pull_options(PullStrategy::Rebase, false));
    let report = outcome.unwrap();
    assert_eq!(report.outcome, PullOutcome::Rebased);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("Successfully rebased and updated"))
    );
    assert_eq!(repo.parents(), 1);
    assert_ne!(repo.head(), local);
    assert_eq!(repo.oid_of("HEAD~1"), repo.oid_of("origin/main"));
}

#[test]
fn a_fast_forward_only_pull_that_cannot_fast_forward_is_refused_and_nothing_changes() {
    let repo = Repo::cloned();
    repo.diverge();
    let before = repo.head();

    let (outcome, _) = pull_events(&repo, &pull_options(PullStrategy::FastForwardOnly, false));
    assert!(matches!(outcome.unwrap_err(), PullError::Diverged));
    assert_eq!(repo.head(), before);
    assert!(!repo.has_ref("MERGE_HEAD"));
    assert_eq!(repo.status(), "");
}

#[test]
fn a_pull_that_stops_on_a_conflict_is_a_report_and_leaves_the_merge() {
    let repo = Repo::cloned();
    repo.conflicting_sides();

    let (outcome, events) = pull_events(&repo, &PullOptions::default());
    let report = outcome.unwrap_or_else(|error| panic!("{error:?} events: {events:?}"));
    assert_eq!(report.outcome, PullOutcome::Conflict);
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("CONFLICT (content): Merge conflict in a.txt")),
        "{:?}",
        report.notes
    );
    assert!(repo.has_ref("MERGE_HEAD"));
    assert!(repo.status().starts_with("UU a.txt"), "{}", repo.status());

    // A rebase stops the same way, in its own directory.
    let repo = Repo::cloned();
    repo.conflicting_sides();
    let (outcome, _) = pull_events(&repo, &pull_options(PullStrategy::Rebase, false));
    assert_eq!(outcome.unwrap().outcome, PullOutcome::Conflict);
    assert!(repo.path.join(".git").join("rebase-merge").is_dir());
    assert!(repo.status().contains("a.txt"));
}

#[test]
fn an_autostash_is_applied_after_the_pull() {
    let repo = Repo::cloned();
    let other = repo.other_clone("other");
    repo.write_in(&other, "other.txt", "other\n");
    let theirs = repo.commit_in(&other, "upstream", &["other.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);
    repo.write("b.txt", "uncommitted\n");
    repo.git(&["add", "b.txt"]);

    let (outcome, _) = pull_events(&repo, &pull_options(PullStrategy::Merge, true));
    let report = outcome.unwrap();
    assert_eq!(report.autostash, Autostash::Applied);
    assert!(matches!(report.outcome, PullOutcome::FastForward { .. }));
    assert_eq!(repo.head(), theirs);
    assert_eq!(repo.status(), "A  b.txt", "{}", repo.status());
    assert_eq!(repo.stash_list(), "");
}

#[test]
fn an_autostash_that_conflicts_is_left_in_the_stash_and_the_paths_unmerged() {
    let repo = Repo::cloned();
    let other = repo.other_clone("other");
    repo.write_in(&other, "a.txt", "theirs\n");
    let theirs = repo.commit_in(&other, "theirs", &["a.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);
    repo.write("a.txt", "ours\n");

    let (outcome, events) = pull_events(&repo, &pull_options(PullStrategy::Merge, true));
    let report = outcome.unwrap();
    let held = repo.path.join(".git").join("MERGE_AUTOSTASH").is_file();
    assert_eq!(
        report.autostash,
        Autostash::Conflict,
        "notes: {:?}\nevents: {:?}\nstatus: {:?}\nstashes: {:?}\nheld: {}",
        report.notes,
        events,
        repo.status(),
        repo.stash_list(),
        held
    );
    assert!(matches!(report.outcome, PullOutcome::FastForward { .. }));
    assert_eq!(repo.head(), theirs);
    assert!(repo.status().starts_with("UU a.txt"), "{}", repo.status());
    assert_eq!(repo.stash_list().lines().count(), 1);
}

#[test]
fn an_autostash_is_kept_when_the_pull_stops_on_a_conflict() {
    let repo = Repo::cloned();
    repo.conflicting_sides();
    repo.write("b.txt", "uncommitted\n");
    repo.git(&["add", "b.txt"]);

    let (outcome, _) = pull_events(&repo, &pull_options(PullStrategy::Merge, true));
    let report = outcome.unwrap();
    assert_eq!(report.outcome, PullOutcome::Conflict);
    assert_eq!(report.autostash, Autostash::Kept);
    assert!(repo.has_ref("MERGE_HEAD"));
    // Git holds the stash itself until the merge is finished, not in the
    // stash list, so the stashed file is not in the working tree either.
    assert!(repo.path.join(".git").join("MERGE_AUTOSTASH").is_file());
    assert_eq!(repo.stash_list(), "");
}

#[test]
fn local_changes_in_the_way_stop_the_pull_before_anything_changes() {
    let repo = Repo::cloned();
    let other = repo.other_clone("other");
    repo.write_in(&other, "a.txt", "theirs\n");
    repo.commit_in(&other, "theirs", &["a.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);
    repo.write("a.txt", "ours\n");
    let before = repo.head();

    let (outcome, _) = pull_events(&repo, &PullOptions::default());
    match outcome.unwrap_err() {
        PullError::LocalChanges(line) => {
            assert!(line.starts_with("error: Your local changes"), "{line}");
        }
        other => panic!("expected local changes to be refused, got {other:?}"),
    }
    assert_eq!(repo.head(), before);
    assert!(repo.status().ends_with("M a.txt"), "{}", repo.status());
}

#[test]
fn a_detached_head_and_a_branch_without_an_upstream_are_refused_before_git() {
    let repo = Repo::unborn();
    repo.write("a.txt", "a\n");
    repo.commit("initial", &["a.txt"]);
    let cancel = AtomicBool::new(false);
    let error = pull(
        &repo.path,
        &PullOptions::default(),
        &cancel,
        None,
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(
        error,
        PullError::NoUpstream {
            branch: "main".to_string()
        }
    );
    assert!(error.to_string().contains("main has no upstream"));

    let repo = Repo::cloned();
    repo.git(&["checkout", "--quiet", "--detach"]);
    let error = pull(
        &repo.path,
        &PullOptions::default(),
        &cancel,
        None,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(error, PullError::Detached));

    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&["config", "branch.main.merge", "refs/tags/v1"]);
    let error = pull(
        &repo.path,
        &PullOptions::default(),
        &cancel,
        None,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(error, PullError::Invalid(reason) if reason.contains("refs/tags/v1")));
}

#[test]
fn a_cancelled_or_timed_out_pull_stops_git() {
    let repo = Repo::cloned();
    let server = HangingServer::start();
    repo.git(&["remote", "set-url", "origin", &server.url]);
    let before = repo.head();

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let cancel = Arc::clone(&cancel);
        thread::spawn(move || {
            thread::sleep(SOON);
            cancel.store(true, Ordering::SeqCst);
        });
    }
    let started = Instant::now();
    let outcome = pull(
        &repo.path,
        &PullOptions::default(),
        &cancel,
        None,
        &mut |_| {},
    );
    assert!(matches!(outcome.unwrap_err(), PullError::Cancelled));
    assert!(started.elapsed() < STOPPED_WITHIN);

    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let outcome = pull(
        &repo.path,
        &PullOptions::default(),
        &cancel,
        Some(SOON),
        &mut |_| {},
    );
    assert!(matches!(outcome.unwrap_err(), PullError::Timeout));
    assert!(started.elapsed() < STOPPED_WITHIN);
    assert_eq!(repo.head(), before);
    assert_eq!(repo.status(), "");
}

#[test]
fn the_current_branch_is_fast_forwarded_to_its_upstream() {
    let repo = Repo::cloned();
    let before = repo.head();
    let other = repo.other_clone("other");
    repo.write_in(&other, "other.txt", "other\n");
    let theirs = repo.commit_in(&other, "upstream", &["other.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);
    repo.git(&["fetch", "--quiet", "origin"]);

    let report = fast_forward(&repo.path, "main").unwrap();
    assert_eq!(report.branch, "main");
    assert_eq!(report.upstream, "origin/main");
    assert_eq!(report.from, CommitHash(before));
    assert_eq!(report.to, CommitHash(theirs.clone()));
    assert_eq!(report.outcome(), FastForwardOutcome::FastForwarded);
    assert_eq!(repo.head(), theirs);
    assert_eq!(repo.status(), "");
}

#[test]
fn another_branch_is_fast_forwarded_without_being_checked_out() {
    let repo = Repo::cloned();
    let before = repo.head();
    repo.git(&["branch", "--quiet", "side"]);
    repo.git(&["branch", "--quiet", "--set-upstream-to=origin/main", "side"]);
    let other = repo.other_clone("other");
    repo.write_in(&other, "other.txt", "other\n");
    let theirs = repo.commit_in(&other, "upstream", &["other.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);
    repo.git(&["fetch", "--quiet", "origin"]);
    let fetch_head = fs::read_to_string(repo.path.join(".git").join("FETCH_HEAD")).unwrap();

    let report = fast_forward(&repo.path, "side").unwrap();
    assert_eq!(report.outcome(), FastForwardOutcome::FastForwarded);
    assert_eq!(report.to, CommitHash(theirs.clone()));
    assert_eq!(repo.oid_of("side"), theirs);
    // The branch that is checked out is left alone, and so is what the last
    // fetch recorded.
    assert_eq!(repo.head(), before);
    assert_eq!(
        fs::read_to_string(repo.path.join(".git").join("FETCH_HEAD")).unwrap(),
        fetch_head
    );
}

#[test]
fn a_branch_that_is_up_to_date_or_ahead_is_left_alone() {
    let repo = Repo::cloned();
    let report = fast_forward(&repo.path, "main").unwrap();
    assert_eq!(report.outcome(), FastForwardOutcome::AlreadyUpToDate);
    assert_eq!(report.from, report.to);

    repo.write("local.txt", "local\n");
    let ahead = repo.commit("local", &["local.txt"]);
    let report = fast_forward(&repo.path, "main").unwrap();
    assert_eq!(report.outcome(), FastForwardOutcome::AlreadyUpToDate);
    assert_eq!(report.to, CommitHash(ahead.clone()));
    assert_eq!(repo.head(), ahead);
}

#[test]
fn a_branch_that_diverged_is_refused_with_the_counts() {
    let repo = Repo::cloned();
    repo.diverge();
    let before = repo.head();
    match fast_forward(&repo.path, "main").unwrap_err() {
        FastForwardError::Diverged {
            branch,
            upstream,
            ahead,
            behind,
        } => {
            assert_eq!(
                (branch.as_str(), upstream.as_str()),
                ("main", "origin/main")
            );
            assert_eq!((ahead, behind), (1, 1));
        }
        other => panic!("expected a divergence, got {other:?}"),
    }
    assert_eq!(repo.head(), before);
}

#[test]
fn a_branch_without_an_upstream_or_whose_upstream_is_gone_is_refused() {
    let repo = Repo::unborn();
    repo.write("a.txt", "a\n");
    repo.commit("initial", &["a.txt"]);
    assert!(matches!(
        fast_forward(&repo.path, "main").unwrap_err(),
        FastForwardError::NoUpstream { branch } if branch == "main"
    ));
    assert!(matches!(
        fast_forward(&repo.path, "nothere").unwrap_err(),
        FastForwardError::Ref(RefError::Missing { .. })
    ));
    assert!(matches!(
        fast_forward(&repo.path, "--force").unwrap_err(),
        FastForwardError::Ref(RefError::Invalid { .. })
    ));

    let repo = Repo::cloned();
    repo.git(&["config", "branch.main.merge", "refs/heads/gone"]);
    assert!(matches!(
        fast_forward(&repo.path, "main").unwrap_err(),
        FastForwardError::UpstreamGone { upstream } if upstream == "origin/gone"
    ));
    repo.git(&["config", "branch.main.merge", "refs/tags/v1"]);
    assert!(matches!(
        fast_forward(&repo.path, "main").unwrap_err(),
        FastForwardError::Invalid(_)
    ));
}

#[test]
fn a_branch_checked_out_in_another_worktree_is_refused() {
    let repo = Repo::cloned();
    let before = repo.head();
    let worktree = repo._temp.path().join("wt");
    let location = worktree.to_string_lossy().to_string();
    repo.git(&["worktree", "add", "--quiet", &location, "-b", "side"]);
    repo.git(&["branch", "--quiet", "--set-upstream-to=origin/main", "side"]);
    let other = repo.other_clone("other");
    repo.write_in(&other, "other.txt", "other\n");
    repo.commit_in(&other, "upstream", &["other.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);
    repo.git(&["fetch", "--quiet", "origin"]);

    match fast_forward(&repo.path, "side").unwrap_err() {
        FastForwardError::CheckedOutElsewhere { branch, path } => {
            assert_eq!(branch, "side");
            assert!(path.ends_with("wt"), "{}", path.display());
        }
        other => panic!("expected a worktree refusal, got {other:?}"),
    }
    assert_eq!(repo.oid_of("side"), before);
}

#[test]
fn local_changes_in_the_way_stop_the_fast_forward() {
    let repo = Repo::cloned();
    let before = repo.head();
    let other = repo.other_clone("other");
    repo.write_in(&other, "a.txt", "theirs\n");
    repo.commit_in(&other, "theirs", &["a.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);
    repo.git(&["fetch", "--quiet", "origin"]);
    repo.write("a.txt", "ours\n");

    match fast_forward(&repo.path, "main").unwrap_err() {
        FastForwardError::Git(failure) => {
            assert!(
                failure.stderr.contains("would be overwritten by merge"),
                "{}",
                failure.stderr
            );
        }
        other => panic!("expected Git's refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), before);
    assert!(repo.status().ends_with("M a.txt"), "{}", repo.status());
}

#[test]
fn a_fast_forward_of_a_local_upstream_reads_the_local_branch() {
    let repo = Repo::cloned();
    let base = repo.head();
    repo.git(&["branch", "--quiet", "topic"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("local.txt", "local\n");
    let ahead = repo.commit("local", &["local.txt"]);
    repo.git(&["branch", "--quiet", "--set-upstream-to=main", "topic"]);

    let report = fast_forward(&repo.path, "topic").unwrap();
    assert_eq!(report.upstream, "main");
    assert_eq!(report.outcome(), FastForwardOutcome::FastForwarded);
    assert_eq!(report.from, CommitHash(base));
    assert_eq!(report.to, CommitHash(ahead));
    assert_eq!(repo.oid_of("topic"), repo.head());
}

#[test]
fn branch_states_report_the_upstream_the_fast_forward_reads() {
    let repo = Repo::cloned();
    let other = repo.other_clone("other");
    repo.write_in(&other, "other.txt", "other\n");
    repo.commit_in(&other, "upstream", &["other.txt"]);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);
    repo.git(&["fetch", "--quiet", "origin"]);

    let states = ref_ops::branch_states(&repo.path).unwrap();
    let main = states.iter().find(|state| state.name == "main").unwrap();
    assert_eq!(main.upstream.as_deref(), Some("refs/remotes/origin/main"));
    assert!(matches!(main.track, ref_ops::Track::Behind(1)));
}
