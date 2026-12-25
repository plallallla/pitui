//! The network operations of the desktop client: [`remotes`] lists the
//! configured remotes, and [`add_remote`], [`rename_remote`], [`set_remote_url`]
//! and [`remove_remote`] edit them; [`test_url`] asks an address for its refs;
//! [`fetch`] and [`clone`] run Git with progress events while it works and stop
//! the process when the user cancels or a timeout passes.
//!
//! Nothing here prompts. Git runs with `GIT_TERMINAL_PROMPT=0`,
//! `SSH_ASKPASS_REQUIRE=never`, `credential.interactive=never` and without
//! `GIT_ASKPASS` or `SSH_ASKPASS`, so a credential the system helper does not
//! have ends the job with an authentication failure ([`FailureKind::Auth`])
//! instead of a window nobody is watching. A host key is never accepted here:
//! an unknown or changed key fails as [`FailureKind::HostKey`], for the person
//! to verify in a terminal. Dropping a future is not cancelling either: the
//! cancel flag kills Git, which is waited for before the job reports.
//!
//! What a job reports carries no secret: a URL loses its user info and its
//! query in [`scrub`], the command a failure names stands in `<url>` and
//! `<dir>` for the address and the target, and [`redact`] removes a token the
//! dialogs know about from what Git said. Every pipe is drained, stdout to at
//! most 16 MiB and stderr to its last 64 KiB, and progress beyond
//! [`MAX_NOTES`] lines is dropped, not kept.
//!
//! A remote removed here is a line of this repository's configuration: nothing
//! talks to the hosting service, and the project there is untouched.

use std::{
    ffi::OsString,
    fmt, fs,
    io::{self, BufReader, Read},
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use crate::GitFailure;

use super::{MAX_OUTPUT_BYTES, MAX_STDERR_BYTES, git_command, read_capped, run_git};

const REMOTES_COMMAND: &str = "git remote -v";
const ADD_COMMAND: &str = "git remote add <name> <url>";
const REMOVE_COMMAND: &str = "git remote remove <name>";
const RENAME_COMMAND: &str = "git remote rename <old> <new>";
const SET_URL_COMMAND: &str = "git remote set-url [--push] <name> <url>";
const FETCH_COMMAND: &str = "git fetch [--prune] [--all | -- <remote>]";
const LS_REMOTE_COMMAND: &str = "git ls-remote -- <url>";
const CLONE_COMMAND: &str = "git clone --progress -- <url> <dir>";
const HEAD_COMMAND: &str = "git rev-parse --verify --quiet HEAD";

/// How often a running Git is asked whether it exited, and the cancel flag and
/// the clock are read.
const POLL: Duration = Duration::from_millis(20);

/// How long after Git exited its pipes are still read: a transport helper it
/// started may hold one open a moment longer.
const DRAIN: Duration = Duration::from_secs(2);

/// How often, and how far apart, the directory a stopped clone made is
/// removed again before it is left in place.
const CLEAN_UP_ATTEMPTS: usize = 10;
const CLEAN_UP_PAUSE: Duration = Duration::from_millis(50);

/// The most progress and note lines one job reports; the rest is still drained.
pub const MAX_NOTES: usize = 400;

/// Characters a directory name cannot hold on every platform the client runs on.
const FORBIDDEN_IN_NAME: &str = "<>:\"/\\|?*";

/// One configured remote as `git remote -v` lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Remote {
    /// The name the repository knows the remote by, e.g. `origin`.
    pub name: String,
    /// What is fetched from.
    pub fetch_url: String,
    /// What is pushed to, when that differs from the fetch URL.
    pub push_url: Option<String>,
}

/// Why a remote was not configured.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteError {
    /// A name or an address Git was never given.
    Invalid {
        /// The field of the dialog the reason belongs to.
        field: &'static str,
        /// The sentence the field shows.
        reason: String,
    },
    /// A remote with that name already exists.
    Exists(String),
    /// No remote with that name is configured.
    Missing(String),
    /// What Git said.
    Git(GitFailure),
}

impl fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid { reason, .. } => write!(formatter, "{reason}"),
            Self::Exists(name) => write!(formatter, "A remote named '{name}' already exists."),
            Self::Missing(name) => write!(formatter, "There is no remote named '{name}'."),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for RemoteError {}

/// Why a network job failed, in the terms the activity list shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FailureKind {
    /// Git had no credential, or the one it had was refused.
    Auth,
    /// The SSH host key is unknown or has changed; nothing was trusted.
    HostKey,
    /// The remote could not be reached.
    Network,
    /// The job was stopped at its timeout.
    Timeout,
    /// The address names no repository.
    NotFound,
    /// Anything else Git said.
    Other,
}

impl FailureKind {
    /// The kind of a failure from what Git printed on stderr.
    pub fn classify(text: &str) -> Self {
        let text = text.to_lowercase();
        const HOST_KEY: [&str; 6] = [
            "host key verification failed",
            "remote host identification has changed",
            "offending ",
            "authenticity of host",
            "host key is known",
            "host key for ",
        ];
        const AUTH: [&str; 9] = [
            "authentication failed",
            "could not read username",
            "could not read password",
            "terminal prompts disabled",
            "permission denied (publickey)",
            "permission denied (password)",
            "invalid username or password",
            "returned error: 401",
            "returned error: 403",
        ];
        const NOT_FOUND: [&str; 5] = [
            "repository not found",
            "does not appear to be a git repository",
            "does not exist",
            "returned error: 404",
            "no such file or directory",
        ];
        const TIMEOUT: [&str; 3] = ["operation timed out", "connection timed out", "timed out"];
        const NETWORK: [&str; 15] = [
            "could not resolve host",
            "connection refused",
            "network is unreachable",
            "no route to host",
            "failed to connect",
            "unable to access",
            "recv failure",
            "connection reset",
            "connection closed",
            "early eof",
            "unexpected disconnect",
            "hung up unexpectedly",
            "tls",
            "ssl",
            "temporary failure in name resolution",
        ];
        let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
        if has(&HOST_KEY) {
            Self::HostKey
        } else if has(&AUTH) {
            Self::Auth
        } else if has(&NOT_FOUND) {
            Self::NotFound
        } else if has(&TIMEOUT) {
            Self::Timeout
        } else if has(&NETWORK) {
            Self::Network
        } else {
            Self::Other
        }
    }

    /// What the person can do about the kind.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Auth => {
                "Check the account in the system credential helper, or the SSH key the address uses."
            }
            Self::HostKey => {
                "The host key is not trusted. Verify it once in a terminal with ssh, then retry."
            }
            Self::Network => "Check the connection and the address, then retry.",
            Self::Timeout => "The remote did not answer in time; retry later.",
            Self::NotFound => "The address names no repository; check it, and your access to it.",
            Self::Other => "Git refused; its message says why.",
        }
    }
}

/// Removes what a URL must not share: the user info after `scheme://` and
/// everything from a `?` or `#` on. The host and path stay, since they are
/// what the person needs to recognise the remote.
pub fn scrub(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        out.push_str(before);
        let end = after
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '\'' | '"' | '<' | '>' | '`')
            })
            .unwrap_or(after.len());
        let (url, tail) = after.split_at(end);
        out.push_str(scrub_url(url));
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn scrub_url(url: &str) -> &str {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let url = &url[..end];
    match url.rfind('@') {
        Some(at) if url[..at].contains('/') => url,
        Some(at) => &url[at + 1..],
        None => url,
    }
}

/// Replaces every occurrence of `secret` with `<redacted>`: a token the dialogs
/// hold and Git may repeat.
pub fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "<redacted>")
    }
}

/// The phase a progress line of Git belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressPhase {
    Counting,
    Compressing,
    Receiving,
    Resolving,
    CheckingOut,
}

impl ProgressPhase {
    /// The title Git gives the phase.
    pub fn label(self) -> &'static str {
        match self {
            Self::Counting => "Counting objects",
            Self::Compressing => "Compressing objects",
            Self::Receiving => "Receiving objects",
            Self::Resolving => "Resolving deltas",
            Self::CheckingOut => "Checking out files",
        }
    }

    fn parse(title: &str) -> Option<Self> {
        match title {
            "Counting objects" => Some(Self::Counting),
            "Compressing objects" => Some(Self::Compressing),
            "Receiving objects" | "Writing objects" => Some(Self::Receiving),
            "Resolving deltas" => Some(Self::Resolving),
            "Checking out files" | "Updating files" => Some(Self::CheckingOut),
            _ => None,
        }
    }
}

/// One progress line: how far a phase is, and Git's own detail of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Progress {
    pub phase: ProgressPhase,
    pub percent: Option<u8>,
    /// What Git put after the count, e.g. `12 KiB | 4.3 MiB/s`.
    pub detail: Option<String>,
}

/// One line of Git's ref summary after a fetch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefUpdate {
    /// Git's flag: ` ` for a fast-forward, `*` new, `+` forced, `!` rejected,
    /// `-` deleted, `=` up to date, `x` pruned.
    pub flag: char,
    /// Git's words, e.g. `new branch`, or `fast-forward` for a plain range.
    pub status: String,
    /// The abbreviated ids of a range, when Git printed one.
    pub from: Option<String>,
    pub to: Option<String>,
    /// The ref on the remote, e.g. `main`, or `(none)` for a deletion.
    pub source: String,
    /// The tracking ref, e.g. `origin/main`.
    pub reference: String,
    /// What Git added in parentheses, e.g. `forced update`.
    pub note: Option<String>,
}

/// What a running job reports, in the order Git printed it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FetchEvent {
    Progress(Progress),
    Update(RefUpdate),
    Note(String),
}

/// What a fetch did, without the progress.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FetchReport {
    pub updates: Vec<RefUpdate>,
    /// The scrubbed lines Git printed that were neither progress nor ref
    /// updates, at most [`MAX_NOTES`].
    pub notes: Vec<String>,
}

/// Why a fetch did not finish.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FetchError {
    Git(GitFailure),
    Cancelled,
    Timeout,
}

impl FetchError {
    pub fn kind(&self) -> FailureKind {
        match self {
            Self::Git(failure) => FailureKind::classify(&failure.stderr),
            Self::Cancelled => FailureKind::Other,
            Self::Timeout => FailureKind::Timeout,
        }
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Cancelled => write!(formatter, "cancelled"),
            Self::Timeout => write!(formatter, "Git did not finish in time."),
        }
    }
}

impl std::error::Error for FetchError {}

/// What a connection test found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TestReport {
    /// The id the remote's `HEAD` points at, `None` for an empty repository.
    pub head: Option<String>,
    /// How many refs the remote listed, `HEAD` included.
    pub refs: usize,
}

/// Why a connection test failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TestError {
    Invalid(RemoteError),
    Git(GitFailure),
    Cancelled,
    Timeout,
}

impl TestError {
    pub fn kind(&self) -> FailureKind {
        match self {
            Self::Invalid(_) | Self::Cancelled => FailureKind::Other,
            Self::Git(failure) => FailureKind::classify(&failure.stderr),
            Self::Timeout => FailureKind::Timeout,
        }
    }
}

impl fmt::Display for TestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) => write!(formatter, "{error}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Cancelled => write!(formatter, "cancelled"),
            Self::Timeout => write!(formatter, "Git did not finish in time."),
        }
    }
}

impl std::error::Error for TestError {}

/// Where a clone ends: the directory made, and what it has checked out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CloneReport {
    pub path: PathBuf,
    /// `None` for an empty repository.
    pub head: Option<String>,
}

/// Why a clone did not finish. The `bool` says whether the directory the clone
/// had made was removed again; a directory that existed before is never
/// touched, so it stays, empty or not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CloneError {
    Invalid(RemoteError),
    /// The target exists and holds something; nothing in it was touched.
    TargetNotEmpty(PathBuf),
    Git(GitFailure, bool),
    Cancelled(bool),
    Timeout(bool),
}

impl CloneError {
    /// Whether the directory the clone made is gone again.
    pub fn cleaned_up(&self) -> bool {
        match self {
            Self::Git(_, cleaned) | Self::Cancelled(cleaned) | Self::Timeout(cleaned) => *cleaned,
            Self::Invalid(_) | Self::TargetNotEmpty(_) => false,
        }
    }

    pub fn kind(&self) -> FailureKind {
        match self {
            Self::Invalid(_) | Self::TargetNotEmpty(_) | Self::Cancelled(_) => FailureKind::Other,
            Self::Git(failure, _) => FailureKind::classify(&failure.stderr),
            Self::Timeout(_) => FailureKind::Timeout,
        }
    }
}

impl fmt::Display for CloneError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) => write!(formatter, "{error}"),
            Self::TargetNotEmpty(_) => {
                write!(formatter, "The target directory exists and is not empty.")
            }
            Self::Git(failure, _) => write!(formatter, "{failure}"),
            Self::Cancelled(_) => write!(formatter, "cancelled"),
            Self::Timeout(_) => write!(formatter, "Git did not finish in time."),
        }
    }
}

impl std::error::Error for CloneError {}

/// The remotes of the repository at `root`, in Git's order.
pub fn remotes(root: &Path) -> Result<Vec<Remote>, RemoteError> {
    let output = run_git(root, ["remote", "-v"], &[0], &[]).map_err(RemoteError::Git)?;
    parse_remotes(&output.stdout)
}

fn parse_remotes(bytes: &[u8]) -> Result<Vec<Remote>, RemoteError> {
    let malformed = || RemoteError::Git(GitFailure::new(REMOTES_COMMAND, "unexpected output"));
    let mut remotes: Vec<Remote> = Vec::new();
    for record in bytes.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            continue;
        }
        let record = String::from_utf8_lossy(record);
        let record = record.trim_end_matches('\r');
        let (name, rest) = record.split_once('\t').ok_or_else(malformed)?;
        let (url, kind) = rest.rsplit_once(" (").ok_or_else(malformed)?;
        let kind = kind.strip_suffix(')').ok_or_else(malformed)?;
        let push = match kind {
            "fetch" => false,
            "push" => true,
            _ => return Err(malformed()),
        };
        let remote = match remotes.iter_mut().find(|remote| remote.name == name) {
            Some(remote) => remote,
            None => {
                remotes.push(Remote {
                    name: name.to_string(),
                    fetch_url: String::new(),
                    push_url: None,
                });
                remotes.last_mut().expect("just pushed")
            }
        };
        if push {
            remote.push_url = Some(url.to_string());
        } else {
            remote.fetch_url = url.to_string();
        }
    }
    // Git lists a push URL even when it is the fetch URL; the dialog shows
    // one address unless there really are two.
    for remote in &mut remotes {
        if remote.push_url.as_deref() == Some(remote.fetch_url.as_str()) {
            remote.push_url = None;
        }
    }
    Ok(remotes)
}

/// Judges a remote's name before Git sees it: letters, digits, dots, dashes,
/// underscores and single slashes, so it can never pass for an option, a ref
/// range, a path or an address.
pub fn check_remote_name(name: &str) -> Result<(), RemoteError> {
    let invalid = |reason: &str| RemoteError::Invalid {
        field: "name",
        reason: reason.to_string(),
    };
    if name.trim().is_empty() {
        return Err(invalid("A remote needs a name."));
    }
    if name.starts_with('-') {
        return Err(invalid("The name cannot start with a dash."));
    }
    if name
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(invalid(
            "The name cannot contain spaces or control characters.",
        ));
    }
    if name.contains("://") || (name.contains('@') && name.contains(':')) {
        return Err(invalid(
            "That is an address; the name is what this repository calls the remote.",
        ));
    }
    let plain = name
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || "-_./".contains(character));
    let slashes = !name.starts_with('/') && !name.ends_with('/') && !name.contains("//");
    let dots = !name.contains("..") && !name.ends_with(".lock") && !name.starts_with('.');
    if !(plain && slashes && dots) {
        return Err(invalid(
            "The name can only use letters, digits, dots, dashes, underscores and single slashes.",
        ));
    }
    Ok(())
}

/// Judges an address before Git sees it: a `scheme://` URL, an `scp`-style
/// `user@host:path`, or a local path, with nothing that could pass for an
/// option or end the address early.
pub fn check_url(url: &str) -> Result<(), RemoteError> {
    let invalid = |reason: &str| RemoteError::Invalid {
        field: "address",
        reason: reason.to_string(),
    };
    if url.is_empty() {
        return Err(invalid("A remote needs an address."));
    }
    if url != url.trim() {
        return Err(invalid("The address cannot start or end with a space."));
    }
    if url.starts_with('-') {
        return Err(invalid("The address cannot start with a dash."));
    }
    if url
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(invalid(
            "The address cannot contain spaces or control characters.",
        ));
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = !scheme.is_empty()
            && !rest.is_empty()
            && scheme
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character))
            && !scheme.starts_with(|character: char| character.is_ascii_digit());
        if !scheme {
            return Err(invalid("The URL has no scheme before its `://`."));
        }
        return Ok(());
    }
    let scp = url.split_once(':').is_some_and(|(host, path)| {
        !host.contains('/')
            && !host.is_empty()
            && !path.is_empty()
            && host
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "-_.@".contains(character))
    });
    let local = url.starts_with('/')
        || url.starts_with("./")
        || url.starts_with("../")
        || url.starts_with("~/")
        || Path::new(url).is_absolute();
    if !(scp || local) {
        return Err(invalid(
            "The address is not a URL, an SSH address or a path.",
        ));
    }
    Ok(())
}

/// The directory a clone of `url` gets by convention: the last segment without
/// `.git`, when that is a name every platform accepts.
pub fn default_clone_name(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    if let Some((_, rest)) = url.split_once("://")
        && !rest.contains('/')
    {
        return None;
    }
    let name = url.rsplit(['/', ':', '\\']).next()?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    let name = name.split(['?', '#']).next().unwrap_or("");
    if is_directory_name(name) {
        Some(name.to_string())
    } else {
        None
    }
}

/// The SSH form of an HTTPS URL and back, where both exist and the host is the
/// same: `git@host:path` for `https://host/path`. Other schemes and paths
/// have no other form.
pub fn toggle_url(url: &str) -> Option<String> {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("https://") {
        let (host, path) = rest.split_once('/')?;
        if host.is_empty() || host.contains('@') || path.is_empty() {
            return None;
        }
        return Some(format!("git@{host}:{path}"));
    }
    if let Some(rest) = url.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/')?;
        let user_host = authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host);
        let (user, host) = user_host.rsplit_once('@')?;
        if user.is_empty() || host.is_empty() || path.is_empty() {
            return None;
        }
        return Some(format!("https://{host}/{path}"));
    }
    if let Some((user_host, path)) = url.split_once(':')
        && let Some((user, host)) = user_host.rsplit_once('@')
        && !user.is_empty()
        && !host.is_empty()
        && !host.contains('/')
        && !path.is_empty()
    {
        return Some(format!("https://{host}/{path}"));
    }
    None
}

fn is_directory_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.trim() == name
        && !name
            .chars()
            .any(|character| character.is_control() || FORBIDDEN_IN_NAME.contains(character))
}

/// Adds a remote to the repository at `root`; the name and the address are
/// judged first, and a name that exists is refused.
pub fn add_remote(root: &Path, name: &str, url: &str) -> Result<Remote, RemoteError> {
    check_remote_name(name)?;
    check_url(url)?;
    if exists(root, name)? {
        return Err(RemoteError::Exists(name.to_string()));
    }
    run_remote(root, ["remote", "add", "--", name, url], ADD_COMMAND)?;
    Ok(Remote {
        name: name.to_string(),
        fetch_url: url.to_string(),
        push_url: None,
    })
}

/// Removes a remote from the repository's configuration; the project on the
/// hosting service is not touched.
pub fn remove_remote(root: &Path, name: &str) -> Result<(), RemoteError> {
    check_remote_name(name)?;
    if !exists(root, name)? {
        return Err(RemoteError::Missing(name.to_string()));
    }
    run_remote(root, ["remote", "remove", "--", name], REMOVE_COMMAND)?;
    Ok(())
}

/// Renames a remote, and with it the tracking refs `refs/remotes/<old>/*` and
/// the upstream configuration that named them.
pub fn rename_remote(root: &Path, old: &str, new: &str) -> Result<(), RemoteError> {
    check_remote_name(old)?;
    check_remote_name(new)?;
    if old == new {
        return Ok(());
    }
    if !exists(root, old)? {
        return Err(RemoteError::Missing(old.to_string()));
    }
    if exists(root, new)? {
        return Err(RemoteError::Exists(new.to_string()));
    }
    run_remote(root, ["remote", "rename", "--", old, new], RENAME_COMMAND)?;
    Ok(())
}

/// Sets what a remote is fetched from, or pushed to when `push`.
pub fn set_remote_url(root: &Path, name: &str, url: &str, push: bool) -> Result<(), RemoteError> {
    check_remote_name(name)?;
    check_url(url)?;
    if !exists(root, name)? {
        return Err(RemoteError::Missing(name.to_string()));
    }
    let mut args = vec!["remote", "set-url"];
    if push {
        args.push("--push");
    }
    args.extend(["--", name, url]);
    run_remote(root, args, SET_URL_COMMAND)?;
    Ok(())
}

fn exists(root: &Path, name: &str) -> Result<bool, RemoteError> {
    Ok(remotes(root)?.iter().any(|remote| remote.name == name))
}

fn run_remote<I, S>(root: &Path, args: I, shown: &str) -> Result<(), RemoteError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    run_git(root, args, &[0], &[]).map_err(|failure| {
        RemoteError::Git(GitFailure::new(shown, scrub(failure.stderr.trim())))
    })?;
    Ok(())
}

/// Asks `url` for its refs with `ls-remote`, run from `cwd`; the process is
/// killed when `cancel` is set or `timeout` has passed. `cwd` is where Git
/// resolves a relative path and finds its credential helpers, so a dialog
/// passes the repository's root, or the directory a clone would go into.
pub fn test_url(
    cwd: &Path,
    url: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<TestReport, TestError> {
    check_url(url).map_err(TestError::Invalid)?;
    let args: [OsString; 5] = [
        "-c".into(),
        "credential.interactive=never".into(),
        "ls-remote".into(),
        "--".into(),
        url.into(),
    ];
    let stdout = run_streaming(
        cwd,
        &args,
        LS_REMOTE_COMMAND,
        &[0],
        cancel,
        Some(timeout),
        &mut |_: &str| {},
    )
    .map_err(StreamExit::into_test)?
    .stdout;
    parse_ls_remote(&stdout).map_err(TestError::Git)
}

fn parse_ls_remote(stdout: &[u8]) -> Result<TestReport, GitFailure> {
    let malformed = || GitFailure::new(LS_REMOTE_COMMAND, "unexpected output");
    let mut report = TestReport {
        head: None,
        refs: 0,
    };
    for record in stdout.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            continue;
        }
        let at = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(malformed)?;
        let oid = String::from_utf8_lossy(&record[..at]).into_owned();
        if !is_oid(&oid) {
            return Err(malformed());
        }
        report.refs += 1;
        if &record[at + 1..] == b"HEAD" {
            report.head = Some(oid);
        }
    }
    Ok(report)
}

fn is_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Fetches `remote`, or every remote when `None`, pruning the tracking refs
/// that are gone when `prune`; Git's stderr is reported while it runs, and the
/// process is killed when `cancel` is set or `timeout` has passed.
pub fn fetch(
    root: &Path,
    remote: Option<&str>,
    prune: bool,
    cancel: &AtomicBool,
    timeout: Option<Duration>,
    on_event: &mut dyn FnMut(FetchEvent),
) -> Result<FetchReport, FetchError> {
    let mut args: Vec<OsString> = vec![
        "-c".into(),
        "credential.interactive=never".into(),
        "fetch".into(),
        "--progress".into(),
    ];
    match remote {
        Some(name) => {
            check_remote_name(name).map_err(|error| {
                FetchError::Git(GitFailure::new(FETCH_COMMAND, error.to_string()))
            })?;
            if prune {
                args.push("--prune".into());
            }
            args.extend(["--".into(), name.into()]);
        }
        None => {
            args.push("--prune".into());
            args.push("--all".into());
        }
    }
    let mut parser = FetchParser::new(on_event);
    run_streaming(
        root,
        &args,
        FETCH_COMMAND,
        &[0],
        cancel,
        timeout,
        &mut |line| parser.line(line),
    )
    .map_err(StreamExit::into_fetch)?;
    Ok(parser.finish())
}

/// Clones `url` into `target`, run from `cwd`; a relative target is under
/// `cwd`. An existing target must be an empty directory, and is left in place
/// whatever happens; a directory the clone made itself is removed again when
/// the clone fails, is cancelled or times out.
pub fn clone(
    cwd: &Path,
    url: &str,
    target: &Path,
    cancel: &AtomicBool,
    timeout: Option<Duration>,
    on_event: &mut dyn FnMut(FetchEvent),
) -> Result<CloneReport, CloneError> {
    check_url(url).map_err(CloneError::Invalid)?;
    if cancel.load(Ordering::SeqCst) {
        return Err(CloneError::Cancelled(false));
    }
    let target = resolve_target(cwd, target).map_err(CloneError::Invalid)?;
    let created = match fs::symlink_metadata(&target) {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return Err(CloneError::Invalid(RemoteError::Invalid {
                    field: "target",
                    reason: "A file with that name is in the way.".to_string(),
                }));
            }
            let empty = fs::read_dir(&target)
                .map_err(|error| {
                    CloneError::Git(GitFailure::new(CLONE_COMMAND, error.to_string()), false)
                })?
                .next()
                .is_none();
            if !empty {
                return Err(CloneError::TargetNotEmpty(target));
            }
            false
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => {
            return Err(CloneError::Git(
                GitFailure::new(CLONE_COMMAND, error.to_string()),
                false,
            ));
        }
    };
    let args: [OsString; 6] = [
        "-c".into(),
        "credential.interactive=never".into(),
        "clone".into(),
        "--progress".into(),
        url.into(),
        target.as_os_str().to_os_string(),
    ];
    let shown_target = target.to_string_lossy().into_owned();
    let mut parser = FetchParser::new(on_event);
    let outcome = run_streaming(
        cwd,
        &args,
        CLONE_COMMAND,
        &[0],
        cancel,
        timeout,
        &mut |line| {
            // Git names the directory it clones into; the detail shows its name,
            // not where it is.
            parser.line(&line.replace(&shown_target, "<dir>"))
        },
    );
    match outcome {
        Ok(_) => {
            let head = read_head(&target).map_err(|failure| CloneError::Git(failure, false))?;
            Ok(CloneReport { path: target, head })
        }
        Err(StreamExit::Cancelled) => Err(CloneError::Cancelled(clean_up(created, &target))),
        Err(StreamExit::Timeout) => Err(CloneError::Timeout(clean_up(created, &target))),
        Err(StreamExit::Git(failure)) => Err(CloneError::Git(failure, clean_up(created, &target))),
    }
}

fn resolve_target(cwd: &Path, target: &Path) -> Result<PathBuf, RemoteError> {
    let invalid = |reason: &str| RemoteError::Invalid {
        field: "target",
        reason: reason.to_string(),
    };
    if !target
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_directory_name)
    {
        return Err(invalid("The directory needs a name files can have."));
    }
    if target
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(invalid(
            "The directory cannot be above the one it starts in.",
        ));
    }
    // A drive without its root (`C:tools`, and `a:b` on Windows) is not a
    // name under the working directory but wherever that drive was last left.
    if !target.is_absolute()
        && target
            .components()
            .any(|part| matches!(part, Component::Prefix(_)))
    {
        return Err(invalid("The directory needs a name files can have."));
    }
    Ok(if target.is_absolute() {
        target.to_path_buf()
    } else {
        cwd.join(target)
    })
}

fn clean_up(created: bool, target: &Path) -> bool {
    if !created {
        return false;
    }
    // Git's own children — the index-pack still receiving the pack — may
    // write into the directory for a moment after Git itself was killed, so
    // a removal that races with them is tried again.
    for attempt in 0..CLEAN_UP_ATTEMPTS {
        match fs::remove_dir_all(target) {
            Ok(()) => return true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
            Err(_) if attempt + 1 < CLEAN_UP_ATTEMPTS => thread::sleep(CLEAN_UP_PAUSE),
            Err(_) => return false,
        }
    }
    false
}

fn read_head(target: &Path) -> Result<Option<String>, GitFailure> {
    let output = run_git(
        target,
        ["rev-parse", "--verify", "--quiet", "HEAD"],
        &[0, 1],
        &[],
    )?;
    let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if head.is_empty() {
        return Ok(None);
    }
    if !is_oid(&head) {
        return Err(GitFailure::new(HEAD_COMMAND, "unexpected output"));
    }
    Ok(Some(head))
}

/// Reads Git's stderr line by line, splitting on `\r` too since progress
/// updates come separated by carriage returns, and reports what it means.
struct FetchParser<'a> {
    event: &'a mut dyn FnMut(FetchEvent),
    source: String,
    updates: Vec<RefUpdate>,
    notes: Vec<String>,
    dropped: usize,
}

impl<'a> FetchParser<'a> {
    fn new(event: &'a mut dyn FnMut(FetchEvent)) -> Self {
        Self {
            event,
            source: String::new(),
            updates: Vec::new(),
            notes: Vec::new(),
            dropped: 0,
        }
    }

    fn line(&mut self, line: &str) {
        let line = line.trim_end();
        if line.is_empty() {
            return;
        }
        if let Some(progress) = progress_line(line) {
            (self.event)(FetchEvent::Progress(progress));
            return;
        }
        if let Some(source) = line.strip_prefix("From ") {
            self.source = scrub(source.trim()).trim_end_matches(':').to_string();
            let line = format!("From {}", self.source);
            self.note(line);
            return;
        }
        if let Some(update) = update_line(line) {
            self.updates.push(update.clone());
            (self.event)(FetchEvent::Update(update));
            return;
        }
        self.note(line.to_string());
    }

    fn note(&mut self, text: String) {
        if self.notes.len() >= MAX_NOTES {
            self.dropped += 1;
            return;
        }
        let text = scrub(text.trim());
        if text.is_empty() {
            return;
        }
        self.notes.push(text.clone());
        (self.event)(FetchEvent::Note(text));
    }

    fn finish(mut self) -> FetchReport {
        if self.dropped > 0 {
            self.notes
                .push(format!("… and {} more lines", self.dropped));
        }
        FetchReport {
            updates: self.updates,
            notes: self.notes,
        }
    }
}

pub(super) fn progress_line(line: &str) -> Option<Progress> {
    let line = line
        .strip_prefix("remote: ")
        .map(str::trim_start)
        .unwrap_or(line);
    let (title, rest) = line.split_once(": ")?;
    let phase = ProgressPhase::parse(title)?;
    let (count, detail) = rest.trim_start().split_once("% ")?;
    let percent = count.parse::<u8>().ok().filter(|percent| *percent <= 100);
    let detail = detail.trim();
    let detail = detail.strip_suffix(", done.").unwrap_or(detail);
    // Git counts in parentheses, `2/5`; the detail reads better without them.
    let detail = match detail.strip_prefix('(') {
        Some(count) => count.replacen(')', "", 1),
        None => detail.to_string(),
    };
    let detail = (!detail.is_empty()).then_some(detail);
    Some(Progress {
        phase,
        percent,
        detail,
    })
}

/// Git's ref summary line: a leading space, a flag, a status or a range, the
/// remote's ref, an arrow, the tracking ref, and optionally a note in
/// parentheses.
fn update_line(line: &str) -> Option<RefUpdate> {
    let mut characters = line.chars();
    if characters.next() != Some(' ') {
        return None;
    }
    let flag = characters.next()?;
    if characters.next() != Some(' ') || !matches!(flag, ' ' | '*' | '+' | '!' | '-' | '=' | 'x') {
        return None;
    }
    let rest = characters.as_str();
    let (left, right) = rest.split_once("-> ")?;
    let right = right.trim_end();
    let (reference, note) = match right.rfind(" (").filter(|_| right.ends_with(')')) {
        Some(at) => (
            right[..at].trim_end(),
            Some(right[at + 2..right.len() - 1].to_string()),
        ),
        None => (right, None),
    };
    let left = left.trim_end();
    let (summary, source) = left.rsplit_once(char::is_whitespace)?;
    let summary = summary.trim_end();
    let (status, from, to) = if let Some(status) = summary
        .strip_prefix('[')
        .and_then(|status| status.strip_suffix(']'))
    {
        (status.to_string(), None, None)
    } else {
        let (from, to) = summary.split_once("..")?;
        let to = to.strip_prefix('.').unwrap_or(to);
        let status = if summary.contains("...") {
            "forced update"
        } else {
            "fast-forward"
        };
        (
            status.to_string(),
            Some(from.to_string()),
            Some(to.to_string()),
        )
    };
    Some(RefUpdate {
        flag,
        status,
        from,
        to,
        source: source.to_string(),
        reference: reference.to_string(),
        note,
    })
}

/// Why a Git that was streamed ended early.
pub(super) enum StreamExit {
    Cancelled,
    Timeout,
    Git(GitFailure),
}

/// What a Git that streamed its output left: its stdout and its exit status,
/// which is 0 or one of the codes the caller accepted.
pub(super) struct Streamed {
    pub(super) stdout: Vec<u8>,
    pub(super) code: i32,
}

impl StreamExit {
    fn into_fetch(self) -> FetchError {
        match self {
            Self::Cancelled => FetchError::Cancelled,
            Self::Timeout => FetchError::Timeout,
            Self::Git(failure) => FetchError::Git(failure),
        }
    }

    fn into_test(self) -> TestError {
        match self {
            Self::Cancelled => TestError::Cancelled,
            Self::Timeout => TestError::Timeout,
            Self::Git(failure) => TestError::Git(failure),
        }
    }
}

/// Runs Git with the boundary of this module and nothing that could prompt,
/// reporting every stderr line to `on_line` as it arrives and checking the
/// cancel flag and the timeout while Git runs. On cancel or timeout the process
/// is killed and waited for; the reader threads are left to finish on their
/// own, so nothing blocks on a transport helper that holds a pipe open. An
/// exit status in `accepted` counts as success beside 0, for a caller that
/// reads what Git reported on stdout before deciding what the status meant.
pub(super) fn run_streaming(
    cwd: &Path,
    args: &[OsString],
    shown: &str,
    accepted: &[i32],
    cancel: &AtomicBool,
    timeout: Option<Duration>,
    on_line: &mut dyn FnMut(&str),
) -> Result<Streamed, StreamExit> {
    if cancel.load(Ordering::SeqCst) {
        return Err(StreamExit::Cancelled);
    }
    let started = Instant::now();
    let mut command = git_command(cwd, args);
    command
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .stdin(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| StreamExit::Git(GitFailure::new(shown, error.to_string())))?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let (out_sender, out_receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = out_sender.send(read_capped(&mut stdout, MAX_OUTPUT_BYTES));
    });
    let (line_sender, line_receiver) = mpsc::channel::<String>();
    let (tail_sender, tail_receiver) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let _ = tail_sender.send(read_stderr(stderr, &line_sender));
    });
    let status = loop {
        drain(&line_receiver, on_line);
        // A cancel that came with one of the lines read just now counts, even
        // when Git finished in the same breath: whoever asked to stop is told
        // the operation was stopped.
        if cancel.load(Ordering::SeqCst) {
            super::stop_git(&mut child);
            return Err(StreamExit::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                super::stop_git(&mut child);
                return Err(StreamExit::Git(GitFailure::new(shown, error.to_string())));
            }
        }
        if timeout.is_some_and(|limit| started.elapsed() >= limit) {
            super::stop_git(&mut child);
            return Err(StreamExit::Timeout);
        }
        thread::sleep(POLL);
    };
    // Git exited; a helper may still hold stderr open, so the rest is read
    // only as long as it keeps coming.
    let deadline = Instant::now() + DRAIN;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match line_receiver.recv_timeout(left) {
            Ok(line) => on_line(&line),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
        }
    }
    let tail = tail_receiver.recv_timeout(DRAIN).unwrap_or_default();
    let (stdout, exceeded) = match out_receiver.recv_timeout(DRAIN) {
        Ok(Ok(read)) => read,
        Ok(Err(error)) => {
            return Err(StreamExit::Git(GitFailure::new(shown, error.to_string())));
        }
        Err(_) => {
            return Err(StreamExit::Git(GitFailure::new(
                shown,
                "Git output was not read in time",
            )));
        }
    };
    if exceeded {
        return Err(StreamExit::Git(GitFailure::new(
            shown,
            format!("Git response exceeded {MAX_OUTPUT_BYTES} bytes"),
        )));
    }
    // The last lines may have been read only now, after Git exited.
    if cancel.load(Ordering::SeqCst) {
        return Err(StreamExit::Cancelled);
    }
    let code = status.code();
    if status.success() || code.is_some_and(|code| code != 0 && accepted.contains(&code)) {
        return Ok(Streamed {
            stdout,
            code: code.unwrap_or(0),
        });
    }
    let stderr = String::from_utf8_lossy(&tail).trim().to_string();
    Err(StreamExit::Git(GitFailure::new(shown, scrub(&stderr))))
}

fn drain(receiver: &mpsc::Receiver<String>, on_line: &mut dyn FnMut(&str)) {
    while let Ok(line) = receiver.try_recv() {
        on_line(&line);
    }
}

/// Reads stderr to its end, sending every line as it arrives, and returns the
/// last [`MAX_STDERR_BYTES`] of it without the progress lines, which a failure
/// message has no use for.
fn read_stderr(stderr: impl Read, lines: &mpsc::Sender<String>) -> Vec<u8> {
    let mut reader = BufReader::new(stderr);
    let mut carry: Vec<u8> = Vec::new();
    let mut tail: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 4096];
    let emit = |part: &[u8], tail: &mut Vec<u8>| {
        if part.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(part);
        let text = text.trim_end();
        if text.is_empty() {
            return;
        }
        if progress_line(text).is_none() {
            tail.extend_from_slice(text.as_bytes());
            tail.push(b'\n');
            if tail.len() > MAX_STDERR_BYTES {
                let cut = tail.len() - MAX_STDERR_BYTES;
                let cut = (cut..tail.len())
                    .find(|index| tail[*index] & 0b1100_0000 != 0b1000_0000)
                    .unwrap_or(cut);
                tail.drain(..cut);
            }
        }
        let _ = lines.send(text.to_string());
    };
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        carry.extend_from_slice(&buffer[..read]);
        let mut start = 0;
        while let Some(at) = carry[start..]
            .iter()
            .position(|byte| *byte == b'\r' || *byte == b'\n')
        {
            let at = start + at;
            emit(&carry[start..at], &mut tail);
            start = at + 1;
        }
        carry.drain(..start);
    }
    emit(&carry, &mut tail);
    tail
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_progress_line_is_split_into_phase_percent_and_detail() {
        assert_eq!(
            progress_line("Receiving objects:  40% (2/5)\r"),
            Some(Progress {
                phase: ProgressPhase::Receiving,
                percent: Some(40),
                detail: Some("2/5".to_string()),
            })
        );
        assert_eq!(
            progress_line("Receiving objects: 100% (5/5), 1.2 KiB | 3.4 MiB/s, done."),
            Some(Progress {
                phase: ProgressPhase::Receiving,
                percent: Some(100),
                detail: Some("5/5, 1.2 KiB | 3.4 MiB/s".to_string()),
            })
        );
        assert_eq!(
            progress_line("remote: Counting objects: 100% (5/5), done."),
            Some(Progress {
                phase: ProgressPhase::Counting,
                percent: Some(100),
                detail: Some("5/5".to_string()),
            })
        );
        assert_eq!(
            progress_line("Checking out files: 100% (3/3), done.").map(|progress| progress.phase),
            Some(ProgressPhase::CheckingOut)
        );
        assert_eq!(
            progress_line("Resolving deltas:   0% (0/2)"),
            Some(Progress {
                phase: ProgressPhase::Resolving,
                percent: Some(0),
                detail: Some("0/2".to_string()),
            })
        );
        assert_eq!(progress_line("remote: Enumerating objects: 5, done."), None);
        assert_eq!(progress_line("From https://github.com/o/r"), None);
    }

    #[test]
    fn a_ref_update_line_keeps_what_git_said() {
        let new_branch = update_line(" * [new branch]      main       -> origin/main").unwrap();
        assert_eq!(new_branch.flag, '*');
        assert_eq!(new_branch.status, "new branch");
        assert_eq!(new_branch.source, "main");
        assert_eq!(new_branch.reference, "origin/main");
        assert_eq!(
            (new_branch.from, new_branch.to, new_branch.note),
            (None, None, None)
        );

        let forced =
            update_line(" + 1a2b3c4d...5e6f7a8b main       -> origin/main  (forced update)")
                .unwrap();
        assert_eq!(forced.flag, '+');
        assert_eq!(forced.status, "forced update");
        assert_eq!(forced.from.as_deref(), Some("1a2b3c4d"));
        assert_eq!(forced.to.as_deref(), Some("5e6f7a8b"));
        assert_eq!(forced.note.as_deref(), Some("forced update"));
        assert_eq!(forced.reference, "origin/main");

        let fast = update_line("   1a2b3c4d..5e6f7a8b main       -> origin/main").unwrap();
        assert_eq!(fast.flag, ' ');
        assert_eq!(fast.status, "fast-forward");
        assert_eq!(fast.source, "main");
        assert_eq!(fast.note, None);

        let deleted = update_line(" - [deleted]         (none)     -> origin/gone").unwrap();
        assert_eq!(deleted.flag, '-');
        assert_eq!(deleted.status, "deleted");
        assert_eq!(deleted.source, "(none)");
        assert_eq!(deleted.reference, "origin/gone");

        let rejected =
            update_line(" ! [rejected]        main       -> origin/main  (non-fast-forward)")
                .unwrap();
        assert_eq!(rejected.flag, '!');
        assert_eq!(rejected.note.as_deref(), Some("non-fast-forward"));

        let tag = update_line(" * [new tag]         v1         -> v1").unwrap();
        assert_eq!((tag.source.as_str(), tag.reference.as_str()), ("v1", "v1"));

        assert_eq!(update_line("From /tmp/bare"), None);
        assert_eq!(update_line("done."), None);
        assert_eq!(
            update_line(" z [odd]            main       -> origin/main"),
            None
        );
    }

    #[test]
    fn a_url_loses_its_user_info_and_query() {
        assert_eq!(
            scrub("https://user:tok@github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
        assert_eq!(
            scrub("fatal: unable to access 'https://user:tok@h/x.git/?y=1': failed"),
            "fatal: unable to access 'https://h/x.git/': failed"
        );
        assert_eq!(scrub("git@github.com:o/r.git"), "git@github.com:o/r.git");
        assert_eq!(
            scrub("ssh://git@host:2222/o/r.git#frag"),
            "ssh://host:2222/o/r.git"
        );
        assert_eq!(scrub("no url here"), "no url here");
        assert_eq!(redact("a tok b", "tok"), "a <redacted> b");
        assert_eq!(redact("a tok b", ""), "a tok b");
    }

    #[test]
    fn failures_are_classified_from_git_stderr() {
        assert_eq!(
            FailureKind::classify("fatal: Authentication failed for 'https://github.com/'"),
            FailureKind::Auth
        );
        assert_eq!(
            FailureKind::classify("git@github.com: Permission denied (publickey)."),
            FailureKind::Auth
        );
        assert_eq!(
            FailureKind::classify("Host key verification failed."),
            FailureKind::HostKey
        );
        assert_eq!(
            FailureKind::classify("fatal: Could not read from remote repository."),
            FailureKind::Other
        );
        assert_eq!(
            FailureKind::classify("ERROR: Repository not found."),
            FailureKind::NotFound
        );
        assert_eq!(
            FailureKind::classify(
                "fatal: unable to access 'https://h/x/': Could not resolve host: h"
            ),
            FailureKind::Network
        );
        assert_eq!(
            FailureKind::classify("fatal: Connection timed out"),
            FailureKind::Timeout
        );
        assert_eq!(
            FailureKind::classify("fatal: bad object"),
            FailureKind::Other
        );
    }

    #[test]
    fn addresses_toggle_between_https_and_ssh() {
        assert_eq!(
            toggle_url("https://github.com/o/r.git").as_deref(),
            Some("git@github.com:o/r.git")
        );
        assert_eq!(
            toggle_url("git@github.com:o/r.git").as_deref(),
            Some("https://github.com/o/r.git")
        );
        assert_eq!(
            toggle_url("ssh://git@github.com:2222/o/r.git").as_deref(),
            Some("https://github.com/o/r.git")
        );
        assert_eq!(toggle_url("/local/repo.git"), None);
        assert_eq!(toggle_url("https://github.com"), None);
        assert_eq!(toggle_url("file:///tmp/x/r.git"), None);
    }

    #[test]
    fn a_url_names_its_directory() {
        assert_eq!(
            default_clone_name("https://github.com/o/Repo.git/").as_deref(),
            Some("Repo")
        );
        assert_eq!(
            default_clone_name("git@github.com:o/r.git").as_deref(),
            Some("r")
        );
        assert_eq!(default_clone_name("/tmp/x/r.git").as_deref(), Some("r"));
        assert_eq!(default_clone_name("https://github.com").as_deref(), None);
        assert_eq!(
            default_clone_name("/tmp/x/r?token=1.git").as_deref(),
            Some("r")
        );
        assert_eq!(default_clone_name("/tmp/x/a*b").as_deref(), None);
    }

    #[test]
    fn names_and_addresses_are_judged_before_git_sees_them() {
        for name in ["origin", "upstream", "vendor/lib", "a-b_c.d"] {
            check_remote_name(name).unwrap();
        }
        for name in [
            "",
            "  ",
            "-origin",
            "two words",
            "a..b",
            "a//b",
            "/a",
            "a/",
            ".a",
            "x.lock",
            "https://h/r",
            "git@h:r",
            "a~b",
        ] {
            assert!(
                matches!(
                    check_remote_name(name),
                    Err(RemoteError::Invalid { field: "name", .. })
                ),
                "{name}"
            );
        }
        for url in [
            "https://github.com/o/r.git",
            "ssh://git@github.com:2222/o/r.git",
            "git@github.com:o/r.git",
            "file:///tmp/r.git",
            "/tmp/r.git",
            "./r",
            "../r",
            "~/r",
        ] {
            check_url(url).unwrap();
        }
        for url in [
            "",
            " https://h",
            "-x",
            "has space",
            "justaword",
            "1abc://h/r",
            "https://",
        ] {
            assert!(
                matches!(
                    check_url(url),
                    Err(RemoteError::Invalid {
                        field: "address",
                        ..
                    })
                ),
                "{url}"
            );
        }
    }

    #[test]
    fn the_remote_listing_collapses_a_push_url_equal_to_the_fetch_url() {
        let listing = b"origin\t/ tmp/a.git (fetch)\norigin\t/ tmp/a.git (push)\nmirror\tssh://h/x (fetch)\nmirror\tssh://h/y (push)\n";
        assert_eq!(
            parse_remotes(listing).unwrap(),
            vec![
                Remote {
                    name: "origin".to_string(),
                    fetch_url: "/ tmp/a.git".to_string(),
                    push_url: None,
                },
                Remote {
                    name: "mirror".to_string(),
                    fetch_url: "ssh://h/x".to_string(),
                    push_url: Some("ssh://h/y".to_string()),
                },
            ]
        );
        assert!(parse_remotes(b"garbage").is_err());
        assert!(parse_remotes(b"origin\turl (other)\n").is_err());
    }
}
