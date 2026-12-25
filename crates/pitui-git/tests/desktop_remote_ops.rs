//! Integration tests for the network operations of the desktop client, all
//! against throwaway repositories whose remote is a bare repository on disk:
//! listing and editing remotes, testing an address, fetching with the updates
//! and progress Git reports, cloning with progress, and the boundaries around
//! cancelling, a timeout and a failure — Git is really stopped, a directory the
//! clone made is removed again while one that existed before is left alone, and
//! an address or a name Git was never given never reaches Git.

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

use pitui_git::desktop::remote_ops::{
    CloneError, CloneReport, FailureKind, FetchError, FetchEvent, ProgressPhase, RefUpdate, Remote,
    RemoteError, TestError, add_remote, clone, default_clone_name, fetch, remotes, remove_remote,
    rename_remote, set_remote_url, test_url, toggle_url,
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

/// What a failure names instead of the arguments Git was given.
const FETCH_COMMAND: &str = "git fetch [--prune] [--all | -- <remote>]";
const LS_REMOTE_COMMAND: &str = "git ls-remote -- <url>";
const CLONE_COMMAND: &str = "git clone --progress -- <url> <dir>";

/// Long enough for every local Git here; a hang shows as a failure, not a wait.
const LOCAL_TIMEOUT: Duration = Duration::from_secs(120);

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
/// `<temp>/origin.git`, reached over `file://`: fetches and clones stay on disk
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
        // The files a test writes are the same bytes everywhere, so a fixture
        // reads back identically on macOS and on Windows.
        repository.git(&["config", "core.autocrlf", "false"]);
        repository.git(&["config", "user.name", AUTHOR]);
        repository.git(&["config", "user.email", EMAIL]);
        // The boundary under test signs nothing, but it runs Git with the
        // host's configuration, where `tag.gpgsign` would ask for a key.
        repository.git(&["config", "tag.gpgsign", "false"]);
        repository.git(&["config", "commit.gpgsign", "false"]);
        repository
    }

    /// [`Repo::unborn`] with a bare `origin` as its remote and one commit on
    /// `main`, pushed and set up as the upstream of `main`.
    fn cloned() -> Self {
        let repository = Self::unborn();
        // The bare repository is made next to the clone and named to Git,
        // since it is Git that creates the directory.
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
    /// through a fetch.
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

    /// A commit of `count` files of a few kilobytes under `directory`: more
    /// than Git transfers or checks out without reporting progress.
    fn bulk_commit(&self, directory: &Path, count: usize) -> String {
        let mut names = Vec::with_capacity(count);
        for n in 0..count {
            // Distinct contents, so every file is an object of its own.
            let contents = format!("file {n}\n{}\n", "x".repeat(3 * 1024));
            let name = format!("bulk/file-{n:04}.txt");
            self.write_in(directory, &name, &contents);
            names.push(name);
        }
        let paths: Vec<&str> = names.iter().map(String::as_str).collect();
        self.commit_in(directory, "bulk", &paths)
    }

    /// The full object id of `HEAD`.
    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// The commit a ref points at.
    fn oid_of(&self, r#ref: &str) -> String {
        self.git(&["rev-parse", r#ref])
    }

    /// A branch `side` on the origin only, at `main`: the repository under
    /// test has no tracking ref for it until it fetches.
    fn side_on_origin(&self) {
        self.git_in(&self.origin, &["branch", "side", "main"]);
    }
}

/// The names of the remotes of the repository, in Git's order.
fn remote_names(repo: &Repo) -> Vec<String> {
    remotes(&repo.path)
        .unwrap()
        .into_iter()
        .map(|remote| remote.name)
        .collect()
}

/// Fetches from `remote`, or every remote when `None`, collecting the events
/// Git reported while it ran.
fn fetch_events(
    repo: &Repo,
    remote: Option<&str>,
    prune: bool,
) -> (Result<Vec<RefUpdate>, FetchError>, Vec<FetchEvent>) {
    let cancel = AtomicBool::new(false);
    let mut events = Vec::new();
    let outcome = fetch(&repo.path, remote, prune, &cancel, None, &mut |event| {
        events.push(event.clone());
    });
    (outcome.map(|report| report.updates), events)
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
fn a_repository_without_remotes_lists_none() {
    let repo = Repo::unborn();
    assert!(remotes(&repo.path).unwrap().is_empty());
}

#[test]
fn a_remote_is_added_listed_renamed_and_removed() {
    let repo = Repo::cloned();
    let url = file_url(&repo._temp.path().join("other.git"));
    let added = add_remote(&repo.path, "upstream", &url).unwrap();
    assert_eq!(
        added,
        Remote {
            name: "upstream".to_string(),
            fetch_url: url.clone(),
            push_url: None,
        }
    );
    assert_eq!(remote_names(&repo), ["origin", "upstream"]);

    // A push address of its own is listed; the same as the fetch address is not.
    let push = file_url(&repo._temp.path().join("push.git"));
    set_remote_url(&repo.path, "upstream", &push, true).unwrap();
    assert_eq!(
        remotes(&repo.path).unwrap()[1].push_url.as_deref(),
        Some(push.as_str())
    );
    set_remote_url(&repo.path, "upstream", &url, true).unwrap();
    assert!(remotes(&repo.path).unwrap()[1].push_url.is_none());
    set_remote_url(&repo.path, "upstream", &push, false).unwrap();
    assert_eq!(remotes(&repo.path).unwrap()[1].fetch_url, push);

    rename_remote(&repo.path, "upstream", "review").unwrap();
    assert_eq!(remote_names(&repo), ["origin", "review"]);
    assert!(matches!(
        rename_remote(&repo.path, "review", "origin"),
        Err(RemoteError::Exists(name)) if name == "origin"
    ));
    assert!(matches!(
        rename_remote(&repo.path, "nope", "x"),
        Err(RemoteError::Missing(name)) if name == "nope"
    ));
    assert!(matches!(
        add_remote(&repo.path, "review", &url),
        Err(RemoteError::Exists(name)) if name == "review"
    ));
    // The refused add left the address alone.
    assert_eq!(remotes(&repo.path).unwrap()[1].fetch_url, push);
    assert!(matches!(
        remove_remote(&repo.path, "nope"),
        Err(RemoteError::Missing(name)) if name == "nope"
    ));

    remove_remote(&repo.path, "review").unwrap();
    assert_eq!(remote_names(&repo), ["origin"]);
}

#[test]
fn a_name_or_an_address_git_was_never_given_never_reaches_git() {
    let repo = Repo::cloned();
    let url = repo.origin_url();
    assert!(matches!(
        add_remote(&repo.path, "bad name", &url),
        Err(RemoteError::Invalid { field: "name", .. })
    ));
    assert!(matches!(
        add_remote(&repo.path, "bad", "no address"),
        Err(RemoteError::Invalid {
            field: "address",
            ..
        })
    ));
    add_remote(&repo.path, "bad", &url).unwrap();
    // Git lists remotes by name.
    assert_eq!(remote_names(&repo), ["bad", "origin"]);
    assert_eq!(default_clone_name(&url).as_deref(), Some("origin"));
    assert_eq!(
        default_clone_name("https://example.com/o").as_deref(),
        Some("o")
    );
    assert_eq!(default_clone_name("https://example.com").as_deref(), None);
    assert_eq!(
        toggle_url("https://example.com/o").as_deref(),
        Some("git@example.com:o")
    );
    assert_eq!(
        toggle_url("https://example.com/o/r.git").as_deref(),
        Some("git@example.com:o/r.git")
    );
    assert_eq!(
        toggle_url("ssh://git@example.com:2222/o/r.git").as_deref(),
        Some("https://example.com/o/r.git")
    );
    assert_eq!(toggle_url(&url), None);
}

#[test]
fn removing_a_remote_leaves_the_hosted_project_alone() {
    let repo = Repo::cloned();
    let head = repo.head();
    assert!(repo.has_ref("refs/remotes/origin/main"));
    remove_remote(&repo.path, "origin").unwrap();
    assert!(remotes(&repo.path).unwrap().is_empty());
    assert!(!repo.has_ref("refs/remotes/origin/main"));
    assert!(repo.path.join("a.txt").is_file());
    // The project on the remote is untouched: only the local line is gone.
    assert_eq!(repo.git_in(&repo.origin, &["rev-parse", "HEAD"]), head);
}

#[test]
fn renaming_a_remote_moves_the_tracking_refs() {
    let repo = Repo::cloned();
    rename_remote(&repo.path, "origin", "upstream").unwrap();
    assert_eq!(remote_names(&repo), ["upstream"]);
    assert!(repo.has_ref("refs/remotes/upstream/main"));
    assert!(!repo.has_ref("refs/remotes/origin/main"));
    assert_eq!(repo.git(&["config", "branch.main.remote"]), "upstream");
    // The renamed remote still fetches.
    let (outcome, _) = fetch_events(&repo, Some("upstream"), false);
    assert!(outcome.unwrap().is_empty());
}

#[test]
fn fetch_reports_a_new_branch_and_its_tracking_ref() {
    let repo = Repo::cloned();
    repo.side_on_origin();
    let (outcome, events) = fetch_events(&repo, Some("origin"), false);
    let updates = outcome.unwrap();
    assert_eq!(updates.len(), 1);
    let update = &updates[0];
    assert_eq!(update.flag, '*');
    assert_eq!(update.status, "new branch");
    assert_eq!(update.source, "side");
    assert_eq!(update.reference, "origin/side");
    assert_eq!((update.from.as_deref(), update.to.as_deref()), (None, None));
    assert!(repo.has_ref("refs/remotes/origin/side"));
    assert_eq!(repo.oid_of("refs/remotes/origin/side"), repo.head());
    assert!(events.iter().any(|event| matches!(
        event,
        FetchEvent::Update(update) if update.reference == "origin/side"
    )));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, FetchEvent::Note(note) if note.starts_with("From ")))
    );
}

#[test]
fn fetch_prunes_a_deleted_branch_only_when_asked() {
    let repo = Repo::cloned();
    repo.side_on_origin();
    let (outcome, _) = fetch_events(&repo, Some("origin"), false);
    outcome.unwrap();
    assert!(repo.has_ref("refs/remotes/origin/side"));
    repo.git_in(&repo.origin, &["update-ref", "-d", "refs/heads/side"]);

    // Without pruning, the tracking ref of the deleted branch stays.
    let (outcome, _) = fetch_events(&repo, Some("origin"), false);
    assert!(outcome.unwrap().is_empty());
    assert!(repo.has_ref("refs/remotes/origin/side"));

    let (outcome, events) = fetch_events(&repo, Some("origin"), true);
    let updates = outcome.unwrap();
    assert_eq!(updates.len(), 1);
    let update = &updates[0];
    assert_eq!(
        (update.flag, update.status.as_str(), update.source.as_str()),
        ('-', "deleted", "(none)")
    );
    assert_eq!(update.reference, "origin/side");
    assert!(update.from.is_none() && update.to.is_none());
    assert!(!repo.has_ref("refs/remotes/origin/side"));
    assert!(events.iter().any(|event| matches!(
        event,
        FetchEvent::Update(update) if update.reference == "origin/side"
    )));
}

#[test]
fn a_fetch_with_nothing_to_do_reports_nothing() {
    let repo = Repo::cloned();
    let (outcome, events) = fetch_events(&repo, Some("origin"), false);
    assert!(outcome.unwrap().is_empty());
    assert!(
        events
            .iter()
            .all(|event| matches!(event, FetchEvent::Note(_)))
    );

    // Every remote at once: nothing to report either.
    let (outcome, events) = fetch_events(&repo, None, true);
    assert!(outcome.unwrap().is_empty());
    assert!(
        events
            .iter()
            .all(|event| matches!(event, FetchEvent::Note(_)))
    );
}

#[test]
fn fetch_reports_progress_and_the_range_without_merging() {
    let repo = Repo::cloned();
    let before = repo.head();
    let other = repo.other_clone("other");
    let pushed = repo.bulk_commit(&other, 150);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);

    let (outcome, events) = fetch_events(&repo, Some("origin"), false);
    let updates = outcome.unwrap();
    let update = updates
        .iter()
        .find(|update| update.reference == "origin/main")
        .expect("main to be updated");
    assert_eq!(update.flag, ' ');
    assert_eq!(update.status, "fast-forward");
    // Git abbreviates the ids on this line.
    assert!(
        update
            .from
            .as_deref()
            .is_some_and(|from| before.starts_with(from))
    );
    assert!(
        update
            .to
            .as_deref()
            .is_some_and(|to| pushed.starts_with(to))
    );
    assert_eq!(repo.oid_of("refs/remotes/origin/main"), pushed);
    assert!(events.iter().any(|event| matches!(
        event,
        FetchEvent::Progress(progress) if progress.phase == ProgressPhase::Receiving
    )));
    // A fetch moves the tracking ref, never the branch.
    assert_eq!(repo.head(), before);
}

#[test]
fn a_failed_fetch_reports_what_git_said_under_the_command_shown() {
    let repo = Repo::cloned();
    let missing = repo._temp.path().join("missing.git");
    repo.git(&["remote", "set-url", "origin", &file_url(&missing)]);
    let cancel = AtomicBool::new(false);
    let error = fetch(
        &repo.path,
        Some("origin"),
        false,
        &cancel,
        None,
        &mut |_| {},
    )
    .unwrap_err();
    let FetchError::Git(failure) = &error else {
        panic!("a Git failure, got {error:?}");
    };
    assert_eq!(failure.command, FETCH_COMMAND);
    assert_eq!(error.kind(), FailureKind::NotFound);
    assert!(
        failure
            .stderr
            .contains("does not appear to be a git repository")
    );
}

#[test]
fn an_unknown_remote_fails_and_an_invalid_name_never_reaches_git() {
    let repo = Repo::cloned();
    let cancel = AtomicBool::new(false);
    let error = fetch(&repo.path, Some("nope"), false, &cancel, None, &mut |_| {}).unwrap_err();
    assert_eq!(error.kind(), FailureKind::NotFound);
    let FetchError::Git(failure) = &error else {
        panic!("a Git failure, got {error:?}");
    };
    assert_eq!(failure.command, FETCH_COMMAND);
    assert!(failure.stderr.contains("nope"));

    for name in ["--prune", "bad name", ""] {
        let error = fetch(&repo.path, Some(name), false, &cancel, None, &mut |_| {}).unwrap_err();
        let FetchError::Git(failure) = &error else {
            panic!("a Git failure for {name:?}, got {error:?}");
        };
        assert_eq!(failure.command, FETCH_COMMAND);
        assert!(!failure.stderr.is_empty());
        assert_eq!(error.kind(), FailureKind::Other);
    }
}

#[test]
fn a_cancelled_fetch_stops_git_and_reports_it_at_once() {
    let repo = Repo::cloned();
    let server = HangingServer::start();
    repo.git(&["remote", "add", "slow", &server.url]);
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(SOON);
            cancel.store(true, Ordering::SeqCst);
        });
        fetch(&repo.path, Some("slow"), false, &cancel, None, &mut |_| {}).unwrap_err()
    });
    assert_eq!(error, FetchError::Cancelled);
    assert!(started.elapsed() < STOPPED_WITHIN);
    assert!(!repo.has_ref("refs/remotes/origin/side"));
}

#[test]
fn a_fetch_past_its_timeout_is_stopped() {
    let repo = Repo::cloned();
    let server = HangingServer::start();
    repo.git(&["remote", "add", "slow", &server.url]);
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let error = fetch(
        &repo.path,
        Some("slow"),
        false,
        &cancel,
        Some(SOON),
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(error, FetchError::Timeout);
    assert_eq!(error.kind(), FailureKind::Timeout);
    assert!(started.elapsed() < STOPPED_WITHIN);
}

#[test]
fn a_preset_cancel_never_fetches() {
    let repo = Repo::cloned();
    repo.side_on_origin();
    let error = fetch(
        &repo.path,
        Some("origin"),
        false,
        &AtomicBool::new(true),
        None,
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(error, FetchError::Cancelled);
    assert!(!repo.has_ref("refs/remotes/origin/side"));
}

#[test]
fn testing_an_address_reports_the_head_and_the_refs() {
    let repo = Repo::cloned();
    repo.side_on_origin();
    let report = test_url(
        &repo.path,
        &repo.origin_url(),
        LOCAL_TIMEOUT,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(report.head.as_deref(), Some(repo.head().as_str()));
    assert_eq!(report.refs, 3);
}

#[test]
fn testing_an_invalid_address_never_runs_git_and_a_missing_one_is_not_found() {
    let repo = Repo::cloned();
    let cancel = AtomicBool::new(false);
    let error = test_url(&repo.path, "", LOCAL_TIMEOUT, &cancel).unwrap_err();
    assert!(matches!(
        error,
        TestError::Invalid(RemoteError::Invalid {
            field: "address",
            ..
        })
    ));
    assert_eq!(error.kind(), FailureKind::Other);

    let missing = repo._temp.path().join("missing.git");
    let error = test_url(&repo.path, &file_url(&missing), LOCAL_TIMEOUT, &cancel).unwrap_err();
    let TestError::Git(failure) = &error else {
        panic!("a Git failure, got {error:?}");
    };
    assert_eq!(failure.command, LS_REMOTE_COMMAND);
    assert_eq!(error.kind(), FailureKind::NotFound);
}

#[test]
fn testing_a_hanging_address_is_cancelled_and_times_out() {
    let repo = Repo::cloned();
    let server = HangingServer::start();
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(SOON);
            cancel.store(true, Ordering::SeqCst);
        });
        test_url(&repo.path, &server.url, LOCAL_TIMEOUT, &cancel).unwrap_err()
    });
    assert_eq!(error, TestError::Cancelled);
    assert!(started.elapsed() < STOPPED_WITHIN);

    let started = Instant::now();
    let error = test_url(&repo.path, &server.url, SOON, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(error, TestError::Timeout);
    assert!(started.elapsed() < STOPPED_WITHIN);
}

#[test]
fn cloning_copies_the_repository_and_reports_progress() {
    let repo = Repo::cloned();
    let target = repo._temp.path().join("clone");
    let cancel = AtomicBool::new(false);
    let mut events = Vec::new();
    let report = clone(
        repo._temp.path(),
        &repo.origin_url(),
        &target,
        &cancel,
        None,
        &mut |event| events.push(event.clone()),
    )
    .unwrap();
    assert_eq!(
        report,
        CloneReport {
            path: target.clone(),
            head: Some(repo.head()),
        }
    );
    // The clone's line endings follow the host's configuration — a Windows
    // host often checks out with `\r\n` — so only the text is compared.
    let contents = fs::read_to_string(target.join("a.txt")).unwrap();
    assert_eq!(contents.replace("\r\n", "\n"), "a\n");
    assert_eq!(repo.git_in(&target, &["rev-parse", "HEAD"]), repo.head());
    assert_eq!(
        repo.git_in(&target, &["config", "remote.origin.url"]),
        repo.origin_url()
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, FetchEvent::Progress(_)))
    );
    // Git names the directory it clones into; the detail shows its name, not
    // where it is.
    assert!(events.iter().any(|event| matches!(
        event,
        FetchEvent::Note(note) if note.starts_with("Cloning into '<dir>'")
    )));
    let shown = target.to_string_lossy().into_owned();
    assert!(!events.iter().any(|event| matches!(
        event,
        FetchEvent::Note(note) if note.contains(&shown)
    )));
}

#[test]
fn cloning_into_an_existing_empty_directory_works() {
    let repo = Repo::cloned();
    let target = repo._temp.path().join("clone");
    fs::create_dir(&target).unwrap();
    let cancel = AtomicBool::new(false);
    clone(
        repo._temp.path(),
        &repo.origin_url(),
        &target,
        &cancel,
        None,
        &mut |_| {},
    )
    .unwrap();
    assert!(target.join("a.txt").is_file());
}

#[test]
fn a_failed_clone_removes_only_what_it_made() {
    let repo = Repo::cloned();
    let missing = file_url(&repo._temp.path().join("missing.git"));
    let cancel = AtomicBool::new(false);

    let made = repo._temp.path().join("made");
    let error = clone(
        repo._temp.path(),
        &missing,
        &made,
        &cancel,
        None,
        &mut |_| {},
    )
    .unwrap_err();
    let CloneError::Git(failure, cleaned) = &error else {
        panic!("a Git failure, got {error:?}");
    };
    assert!(cleaned);
    assert_eq!(failure.command, CLONE_COMMAND);
    assert_eq!(error.kind(), FailureKind::NotFound);
    assert!(error.cleaned_up());
    assert!(!made.exists());

    let kept = repo._temp.path().join("kept");
    fs::create_dir(&kept).unwrap();
    let error = clone(
        repo._temp.path(),
        &missing,
        &kept,
        &cancel,
        None,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(error, CloneError::Git(_, false)));
    assert!(!error.cleaned_up());
    assert!(kept.is_dir());
    assert!(fs::read_dir(&kept).unwrap().next().is_none());
}

#[test]
fn cloning_into_a_directory_that_holds_something_is_refused() {
    let repo = Repo::cloned();
    let url = repo.origin_url();
    let cancel = AtomicBool::new(false);

    let full = repo._temp.path().join("full");
    fs::create_dir(&full).unwrap();
    fs::write(full.join("keep.txt"), "keep\n").unwrap();
    let error = clone(repo._temp.path(), &url, &full, &cancel, None, &mut |_| {}).unwrap_err();
    assert_eq!(error, CloneError::TargetNotEmpty(full.clone()));
    assert!(!error.cleaned_up());
    assert_eq!(fs::read_to_string(full.join("keep.txt")).unwrap(), "keep\n");

    let file = repo._temp.path().join("file");
    fs::write(&file, "in the way\n").unwrap();
    let error = clone(repo._temp.path(), &url, &file, &cancel, None, &mut |_| {}).unwrap_err();
    assert!(matches!(
        error,
        CloneError::Invalid(RemoteError::Invalid {
            field: "target",
            ..
        })
    ));
    assert_eq!(fs::read_to_string(&file).unwrap(), "in the way\n");
}

#[test]
fn a_clone_target_is_checked_before_git_runs() {
    let repo = Repo::cloned();
    let url = repo.origin_url();
    let cancel = AtomicBool::new(false);
    for target in ["..", "a/../b", "", "a:b"] {
        let error = clone(
            repo._temp.path(),
            &url,
            Path::new(target),
            &cancel,
            None,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                CloneError::Invalid(RemoteError::Invalid {
                    field: "target",
                    ..
                })
            ),
            "{target:?} is not a target"
        );
    }
    assert!(!repo._temp.path().join("a").exists());
}

#[test]
fn a_clone_cancelled_while_it_runs_is_stopped_and_its_directory_removed() {
    let repo = Repo::cloned();
    let other = repo.other_clone("other");
    repo.bulk_commit(&other, 150);
    repo.git_in(&other, &["push", "--quiet", "origin", "main"]);

    let target = repo._temp.path().join("clone");
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let error = clone(
        repo._temp.path(),
        &repo.origin_url(),
        &target,
        &cancel,
        None,
        &mut |event| {
            if matches!(
                event,
                FetchEvent::Progress(progress)
                    if matches!(
                        progress.phase,
                        ProgressPhase::Receiving | ProgressPhase::Resolving | ProgressPhase::CheckingOut
                    )
            ) {
                cancel.store(true, Ordering::SeqCst);
            }
        },
    )
    .unwrap_err();
    assert!(matches!(error, CloneError::Cancelled(true)), "{error:?}");
    assert!(error.cleaned_up());
    assert!(!target.exists());
    assert!(started.elapsed() < STOPPED_WITHIN);
}

#[test]
fn a_clone_of_a_hanging_address_is_cancelled_and_times_out() {
    let repo = Repo::cloned();
    let server = HangingServer::start();
    let target = repo._temp.path().join("none");
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(SOON);
            cancel.store(true, Ordering::SeqCst);
        });
        clone(
            repo._temp.path(),
            &server.url,
            &target,
            &cancel,
            None,
            &mut |_| {},
        )
        .unwrap_err()
    });
    assert_eq!(error, CloneError::Cancelled(true));
    assert!(!target.exists());
    assert!(started.elapsed() < STOPPED_WITHIN);

    let started = Instant::now();
    let error = clone(
        repo._temp.path(),
        &server.url,
        &target,
        &AtomicBool::new(false),
        Some(SOON),
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(error, CloneError::Timeout(true));
    assert_eq!(error.kind(), FailureKind::Timeout);
    assert!(!target.exists());
    assert!(started.elapsed() < STOPPED_WITHIN);
}

#[test]
fn a_clone_with_a_preset_cancel_never_runs_git() {
    let repo = Repo::cloned();
    let target = repo._temp.path().join("clone");
    let error = clone(
        repo._temp.path(),
        &repo.origin_url(),
        &target,
        &AtomicBool::new(true),
        None,
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(error, CloneError::Cancelled(false));
    assert!(!target.exists());
}
