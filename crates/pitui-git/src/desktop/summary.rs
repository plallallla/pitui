//! What the repository manager shows about one repository: [`summary`] gathers
//! the state of one repository in a dozen read-only Git calls — the branch it is
//! on, how it stands against its upstream, what changed, how big it is, where it
//! started, and the branches and tags a sidebar lists.
//!
//! It is synchronous and the client runs it on a background thread, one per
//! selected repository. Nothing here writes (every call runs without optional
//! locks, so even the index is left as it is) and nothing here touches the
//! network: there is no fetch and no `ls-remote`, the upstream numbers describe
//! the remote-tracking refs the repository already holds and therefore the last
//! fetch, not the remote itself.
//!
//! [`discovery`] resolves the repository first, so every value below comes from
//! a repository Git itself confirmed, and every value a worktree cannot have —
//! the changes, the README — is `None` for a bare one. The manager's statistics
//! page is deliberately not part of this module: it walks the whole history,
//! which is not something a listing does for every repository it shows.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use pitui_core::{BranchName, CommitHash};

use crate::GitFailure;

use super::{
    discovery::{self, Head},
    full_oid, lossy, optional, run, run_git, strip_newline,
};

/// How many branches a summary lists, the newest first. A repository with more
/// than this many branches gets the ones that were committed to most recently.
pub const MAX_BRANCHES: usize = 200;

/// How many tags a summary lists, the newest first.
pub const MAX_TAGS: usize = 200;

/// How much of a README is read. A longer file is cut off and reported as
/// [`Readme::truncated`].
pub const MAX_README_BYTES: usize = 64 * 1024;

/// The files a worktree root is read for a README, in the order they are
/// preferred. Matched case-insensitively, so `readme.md` and `Readme.MD` are
/// found by the first entry alone.
const README_NAMES: [&str; 7] = [
    "README.md",
    "README.rst",
    "README.txt",
    "README",
    "readme.md",
    "Readme.md",
    "README.markdown",
];

/// A commit as [`SummaryCommit`] reads it: the full OID, the subject, the author
/// name and the committer date, one record per commit and a NUL between fields.
const COMMIT_SUMMARY_FORMAT: &str = "--format=%H%x00%s%x00%an%x00%ct%x00%cI";

/// A branch as [`SummaryBranch`] reads it. The full reference is asked for next to
/// the short one, because a remote's `HEAD` and a branch can share a short name.
const BRANCH_SUMMARY_FORMAT: &str = "--format=%(refname:short)%00%(refname)%00%(objectname)%00%(HEAD)%00%(contents:subject)%00%(authorname)%00%(committerdate:unix)%00%(committerdate:iso-strict)";

/// A tag as [`SummaryTag`] reads it, the object it points at abbreviated the way
/// the sidebar spells it.
const TAG_SUMMARY_FORMAT: &str = "--format=%(refname:short)%00%(objectname:short)%00%(creatordate:unix)%00%(creatordate:iso-strict)";

/// The state of one repository as the repository manager lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepoSummary {
    /// The path that was given, as it was given.
    pub root: PathBuf,
    /// The repository has no working tree: it is a `--bare` repository, so every
    /// value below that needs files on disk is `None`.
    pub is_bare: bool,
    /// The branch `HEAD` points at; `None` while `HEAD` is detached.
    pub branch: Option<BranchName>,
    /// The commit `HEAD` holds directly; `Some` only while detached.
    pub detached: Option<CommitHash>,
    /// `HEAD` points at a branch that has no commit yet.
    pub unborn: bool,
    /// Where the current branch publishes to and how far it moved from there;
    /// `None` with no branch, no upstream configured, or an upstream the
    /// repository never fetched.
    pub upstream: Option<Upstream>,
    /// The remote the repository publishes to: `origin`, or the only remote
    /// there is when there is no `origin`.
    pub remote: Option<RemoteSummary>,
    /// Entries `git status` reports: staged, unstaged and untracked alike, one
    /// per change — a rename is one entry. `None` for a bare repository.
    pub changed: Option<u32>,
    /// Commits reachable from `HEAD`; `None` while the branch is unborn.
    pub commit_count: Option<u64>,
    /// Bytes of the object store alone: loose objects and packs, as
    /// `git count-objects -v` reports them. The working tree, the index, the
    /// reflogs and the rest of the git-dir are not in it, so this is not the
    /// size of the directory. `None` when Git named neither field.
    pub size_bytes: Option<u64>,
    /// The commit `HEAD` points at.
    pub latest_commit: Option<SummaryCommit>,
    /// The oldest commit reachable from `HEAD`. In a repository with several
    /// root commits it is the oldest of them; in a shallow clone it is where the
    /// history was cut.
    pub first_commit: Option<SummaryCommit>,
    /// Local and remote-tracking branches, the most recently committed to first,
    /// at most [`MAX_BRANCHES`] of them. A remote's own `HEAD` is not listed: it
    /// names the branch a clone checked out, not a branch of its own.
    pub branches: Vec<SummaryBranch>,
    /// Tags, the most recently created first, at most [`MAX_TAGS`] of them.
    pub tags: Vec<SummaryTag>,
    /// The README of the working tree, read from disk and cut at
    /// [`MAX_README_BYTES`]. `None` for a bare repository, when there is none, or
    /// when its bytes are not UTF-8.
    pub readme: Option<Readme>,
}

/// How the current branch stands against the branch it publishes to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Upstream {
    /// The remote the branch publishes to, as configured; `.` for an upstream
    /// that is a local branch.
    pub remote: String,
    /// The upstream branch's short name, so the two read `origin/main` together.
    pub branch: String,
    /// Commits on the current branch that the upstream does not have.
    pub ahead: u32,
    /// Commits the upstream has that the current branch does not.
    pub behind: u32,
}

/// The remote a repository publishes to, and what its URL says about it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteSummary {
    /// The remote's name: `origin`, or the only remote there is.
    pub name: String,
    /// `remote.<name>.url`, exactly as configured.
    pub url: String,
    /// Which forge that URL points at, as far as it says.
    pub kind: RemoteKind,
    /// The host the URL names; `None` for a local path.
    pub host: Option<String>,
    /// `owner/repo` as the URL names it, without a trailing `.git`; `None` when
    /// the URL names no owner.
    pub path: Option<String>,
}

/// Which forge a remote URL points at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteKind {
    /// `github.com`.
    GitHub,
    /// `gitlab.com`, or a self-hosted host under `gitlab.*`.
    GitLab,
    /// `bitbucket.org`.
    Bitbucket,
    /// A self-hosted host under `bitbucket.*`.
    BitbucketServer,
    /// Anything else, a local path included.
    Other,
}

/// One commit as a listing shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SummaryCommit {
    /// The full OID of the commit.
    pub oid: CommitHash,
    /// The first line of the message.
    pub subject: String,
    /// Author name, without the email.
    pub author: String,
    /// Committer date, in seconds since the Unix epoch.
    pub date: u64,
    /// The same date as Git wrote it, `2026-12-20T10:00:00+08:00`: what a
    /// listing shows, with the offset the commit was made in.
    pub date_iso: String,
}

/// One branch as a listing shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SummaryBranch {
    /// The short name: `main`, or `origin/main` for a remote-tracking branch.
    pub name: String,
    /// `HEAD` points at this branch.
    pub is_current: bool,
    /// A remote-tracking branch under `refs/remotes/`.
    pub is_remote: bool,
    /// The subject of the commit the branch points at.
    pub last_subject: String,
    /// The author of that commit.
    pub last_author: String,
    /// The committer date of that commit, in seconds since the Unix epoch.
    pub last_date: u64,
    /// The same date in strict ISO 8601, with its offset.
    pub last_date_iso: String,
}

/// One tag as a listing shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SummaryTag {
    /// The short name, `v1.0.0` rather than `refs/tags/v1.0.0`.
    pub name: String,
    /// The object the tag points at, as Git abbreviates it: the tag object
    /// itself for an annotated tag, the commit for a lightweight one.
    pub target: String,
    /// When the tag was created: the tagger date of an annotated tag, the commit
    /// date of a lightweight one.
    pub date: u64,
    /// The same date in strict ISO 8601, with its offset.
    pub date_iso: String,
}

/// A README read from the working tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Readme {
    /// The file that was read, for example `README.md`.
    pub file_name: String,
    /// Its text, at most [`MAX_README_BYTES`] of it.
    pub text: String,
    /// The file is larger than that.
    pub truncated: bool,
}

/// Gathers everything the repository manager shows about the repository at
/// `root`, in one pass of read-only Git calls.
///
/// A directory outside any repository is an error and nothing is initialized or
/// repaired; a repository that cannot answer one of these questions is an error
/// too, because a listing with a value missing in the middle of it reads as a
/// value. The expensive page — statistics over the whole history — is not
/// computed here.
pub fn summary(root: &Path) -> Result<RepoSummary, GitFailure> {
    let repository = discovery::discover(root)?;
    let unborn = matches!(repository.head, Head::Unborn { .. });
    let has_commits = !unborn;
    let branch = branch_of(&repository.head);
    let upstream = match &branch {
        Some(branch) if has_commits => upstream(root, &branch.0)?,
        _ => None,
    };
    let changed = if repository.is_bare() {
        None
    } else {
        Some(changed(root)?)
    };
    Ok(RepoSummary {
        root: root.to_path_buf(),
        is_bare: repository.is_bare(),
        branch,
        detached: match &repository.head {
            Head::Detached(oid) => Some(oid.clone()),
            _ => None,
        },
        unborn,
        upstream,
        remote: remote(root)?,
        changed,
        commit_count: if has_commits {
            Some(commit_count(root)?)
        } else {
            None
        },
        size_bytes: object_store_bytes(&run(root, ["count-objects", "-v"])?.stdout),
        latest_commit: if has_commits {
            Some(latest_commit(root)?)
        } else {
            None
        },
        first_commit: if has_commits {
            first_commit(root)?
        } else {
            None
        },
        branches: summary_branches(
            &run(
                root,
                [
                    "for-each-ref",
                    "--sort=-committerdate",
                    BRANCH_SUMMARY_FORMAT,
                    "refs/heads",
                    "refs/remotes",
                ],
            )?
            .stdout,
        ),
        tags: summary_tags(
            &run(
                root,
                [
                    "for-each-ref",
                    "--sort=-creatordate",
                    TAG_SUMMARY_FORMAT,
                    "refs/tags",
                ],
            )?
            .stdout,
        ),
        readme: repository.root.as_deref().and_then(readme),
    })
}

/// The branch `HEAD` points at, spelled as the sidebar spells it: `refs/heads/`
/// dropped. A `HEAD` that points somewhere else keeps its full reference, so no
/// name is invented for it.
fn branch_of(head: &Head) -> Option<BranchName> {
    match head {
        Head::Attached { reference, .. } | Head::Unborn { reference } => {
            Some(BranchName(short_ref(reference)))
        }
        Head::Detached(_) => None,
    }
}

fn short_ref(reference: &str) -> String {
    reference
        .strip_prefix("refs/heads/")
        .unwrap_or(reference)
        .to_string()
}

/// Where the current branch publishes to and how far it moved from there.
///
/// The configuration is read first, so a branch without an upstream costs two
/// cheap calls and no error to interpret; the counts then come from one call on
/// the refs the repository already holds.
fn upstream(root: &Path, branch: &str) -> Result<Option<Upstream>, GitFailure> {
    let key = format!("branch.{branch}.remote");
    let Some(remote) = optional(root, ["config", "--get", key.as_str()])? else {
        return Ok(None);
    };
    let key = format!("branch.{branch}.merge");
    let Some(merge) = optional(root, ["config", "--get", key.as_str()])? else {
        return Ok(None);
    };
    // `None` when Git cannot resolve `@{upstream}`: a merge ref the repository
    // configures but never fetched is no upstream yet, not a reason to refuse
    // the whole summary.
    let Some((ahead, behind)) = ahead_behind(root)? else {
        return Ok(None);
    };
    Ok(Some(Upstream {
        remote,
        branch: short_ref(&merge),
        ahead,
        behind,
    }))
}

fn ahead_behind(root: &Path) -> Result<Option<(u32, u32)>, GitFailure> {
    let output = run_git(
        root,
        ["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
        &(0..=255).collect::<Vec<_>>(),
        &[],
    )?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(left_right_counts(&output.stdout))
}

/// The two numbers of `git rev-list --left-right --count`: commits only on the
/// left, then commits only on the right.
fn left_right_counts(bytes: &[u8]) -> Option<(u32, u32)> {
    let counts = lossy(bytes);
    let mut fields = counts.split_whitespace();
    let left = fields.next()?.parse().ok()?;
    let right = fields.next()?.parse().ok()?;
    (fields.next().is_none()).then_some((left, right))
}

fn commit_count(root: &Path) -> Result<u64, GitFailure> {
    let shown = "git rev-list --count HEAD";
    let count = lossy(strip_newline(
        &run(root, ["rev-list", "--count", "HEAD"])?.stdout,
    ));
    count
        .trim()
        .parse()
        .map_err(|_| GitFailure::new(shown, format!("Git reported {count:?} commits")))
}

/// Entries `git status` reports, untracked files included, each one on a line of
/// its own: a rename prints both paths on that one line.
fn changed(root: &Path) -> Result<u32, GitFailure> {
    let output = run(
        root,
        [
            // Reading status must not refresh the index it reads.
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
        ],
    )?;
    Ok(status_entries(&output.stdout))
}

fn status_entries(bytes: &[u8]) -> u32 {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| !line.is_empty())
        .count() as u32
}

fn latest_commit(root: &Path) -> Result<SummaryCommit, GitFailure> {
    let output = run(
        root,
        [
            "log",
            "-1",
            // Notes and a signature would be printed above the record; a
            // repository's `log.decorate` cannot change these fields.
            "--no-notes",
            "--no-show-signature",
            "--no-color",
            COMMIT_SUMMARY_FORMAT,
            "HEAD",
        ],
    )?;
    summary_commit(
        "git log -1 --format=<id, subject, author, date> HEAD",
        &output.stdout,
    )
}

/// The oldest commit reachable from `HEAD`: the root commits `git rev-list`
/// reports, newest first, so the last line is the oldest of them.
fn first_commit(root: &Path) -> Result<Option<SummaryCommit>, GitFailure> {
    let shown = "git rev-list --max-parents=0 HEAD";
    let roots = lossy(&run(root, ["rev-list", "--max-parents=0", "HEAD"])?.stdout);
    let Some(oldest) = roots.lines().map(str::trim).rfind(|line| !line.is_empty()) else {
        return Ok(None);
    };
    let oldest = full_oid(shown, oldest)?;
    let shown = "git show --no-patch --format=<id, subject, author, date> <root commit>";
    let revision = format!("{}^{{commit}}", oldest.0);
    let output = run(
        root,
        [
            "show",
            "--no-patch",
            "--no-notes",
            "--no-show-signature",
            "--no-color",
            COMMIT_SUMMARY_FORMAT,
            // The `^{commit}` suffix keeps a tag or a tree id from being read as
            // file contents instead of a commit.
            &revision,
        ],
    )?;
    summary_commit(shown, &output.stdout).map(Some)
}

/// The record of [`COMMIT_SUMMARY_FORMAT`]: id, subject, author, the committer
/// date in seconds and the same date in ISO 8601, NUL-separated, with the
/// newline Git ends the record with on the last field.
fn summary_commit(command: &str, bytes: &[u8]) -> Result<SummaryCommit, GitFailure> {
    let fields: Vec<&[u8]> = bytes.splitn(5, |byte| *byte == 0).collect();
    let Some([oid, subject, author, date, date_iso]) = fields.first_chunk::<5>() else {
        return Err(GitFailure::new(
            command,
            "Git commit output held fewer fields than expected",
        ));
    };
    let date = lossy(strip_newline(date));
    let date = date.trim().parse().map_err(|_| {
        GitFailure::new(
            command,
            format!("Git reported {date:?} as a committer date"),
        )
    })?;
    Ok(SummaryCommit {
        oid: full_oid(command, &lossy(oid))?,
        subject: lossy(subject),
        author: lossy(author),
        date,
        date_iso: lossy(strip_newline(date_iso)),
    })
}

/// The remote a repository publishes to: `origin` when there is one, otherwise
/// the only remote there is. Two remotes and no `origin` is not the client's to
/// choose between.
fn remote(root: &Path) -> Result<Option<RemoteSummary>, GitFailure> {
    let mut name = String::from("origin");
    let mut url = optional(root, ["config", "--get", "remote.origin.url"])?;
    if url.is_none() {
        let listed = lossy(&run(root, ["remote"])?.stdout);
        let names: Vec<&str> = listed
            .lines()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        let [only] = names.as_slice() else {
            return Ok(None);
        };
        name = (*only).to_string();
        let key = format!("remote.{only}.url");
        url = optional(root, ["config", "--get", key.as_str()])?;
    }
    let Some(url) = url.filter(|url| !url.trim().is_empty()) else {
        return Ok(None);
    };
    let (host, path) = split_remote(&url);
    Ok(Some(RemoteSummary {
        name,
        kind: remote_kind(host.as_deref()),
        host,
        path,
        url,
    }))
}

/// Host and repository path of a remote URL, or `None` for either when the URL
/// does not name it. Understood: `https://user@host:port/owner/repo.git`,
/// `ssh://` and `git://` in the same shape, and the scp-like
/// `user@host:owner/repo.git`; a local path and a `file://` URL name neither.
fn split_remote(url: &str) -> (Option<String>, Option<String>) {
    let url = url.trim();
    if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return (None, None);
        }
        let (authority, path) = match rest.find('/') {
            Some(slash) => (&rest[..slash], &rest[slash..]),
            None => (rest, ""),
        };
        let host = authority.rsplit('@').next().filter(|host| !host.is_empty());
        return (
            host.map(|host| without_port(host).to_string()),
            repository_path(path),
        );
    }
    // scp-like: a colon before any slash, as in `git@github.com:owner/repo.git`.
    if let Some((authority, path)) = url.split_once(':')
        && !authority.contains('/')
    {
        // A drive letter before a colon is a Windows path, not a host.
        if authority.len() == 1 && authority.as_bytes()[0].is_ascii_alphabetic() {
            return (None, None);
        }
        let host = authority.rsplit('@').next().filter(|host| !host.is_empty());
        return (
            host.map(|host| without_port(host).to_string()),
            repository_path(path),
        );
    }
    (None, None)
}

/// The host of a URL authority without its port, so `github.com:443` and
/// `github.com` name the same host. An IPv6 literal keeps its brackets off.
fn without_port(host: &str) -> &str {
    if let Some(bracketed) = host.strip_prefix('[') {
        return bracketed
            .split_once(']')
            .map_or(bracketed, |(inside, _)| inside);
    }
    match host.rsplit_once(':') {
        Some((name, port))
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            name
        }
        _ => host,
    }
}

/// The `owner/repo` path of what follows the host: no leading or trailing slash,
/// no trailing `.git`. `None` when there is no owner, when a component is empty,
/// or when the path is not Unicode.
fn repository_path(path: &str) -> Option<String> {
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let path = path.trim_matches('/');
    if path.is_empty() {
        return None;
    }
    let components: Vec<&str> = path.split('/').collect();
    (components.len() >= 2 && components.iter().all(|component| !component.is_empty()))
        .then(|| path.to_string())
}

fn remote_kind(host: Option<&str>) -> RemoteKind {
    let Some(host) = host else {
        return RemoteKind::Other;
    };
    let host = host.to_ascii_lowercase();
    if host == "github.com" {
        RemoteKind::GitHub
    } else if host == "gitlab.com" || host.starts_with("gitlab.") {
        RemoteKind::GitLab
    } else if host == "bitbucket.org" {
        RemoteKind::Bitbucket
    } else if host.starts_with("bitbucket.") {
        RemoteKind::BitbucketServer
    } else {
        RemoteKind::Other
    }
}

/// The README at the root of `worktree`, read from disk: the first of
/// [`README_NAMES`] the directory holds, at most [`MAX_README_BYTES`] of it.
/// Nothing is read from anywhere else — not from a remote and not from below the
/// root — and a file whose bytes are not UTF-8 is not offered at all.
fn readme(worktree: &Path) -> Option<Readme> {
    let names = fs::read_dir(worktree).ok()?;
    let mut names: Vec<String> = names
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    let file_name = pick_readme(&names)?;
    let path = worktree.join(&file_name);
    let file = fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let mut bytes = Vec::new();
    file.take(MAX_README_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let truncated = size > MAX_README_BYTES as u64;
    let text = readme_text(bytes, truncated)?;
    Some(Readme {
        file_name,
        text,
        truncated,
    })
}

/// The README to read: the first of [`README_NAMES`] that is there, spelled
/// exactly as listed, and failing that the first that matches ignoring case. So
/// `README.md` is preferred over a `readme.md` that was listed first, while a
/// `Readme.MD` is still found.
fn pick_readme(names: &[String]) -> Option<String> {
    for wanted in README_NAMES {
        if let Some(found) = names.iter().find(|name| name.as_str() == wanted) {
            return Some(found.clone());
        }
    }
    for wanted in README_NAMES {
        if let Some(found) = names.iter().find(|name| name.eq_ignore_ascii_case(wanted)) {
            return Some(found.clone());
        }
    }
    None
}

/// The text of a README, or `None` when its bytes are not UTF-8. A file cut at
/// the byte limit may have lost the tail of one multi-byte character, which is
/// dropped rather than refused.
fn readme_text(bytes: Vec<u8>, truncated: bool) -> Option<String> {
    if truncated {
        return String::from_utf8(without_partial_character(&bytes).to_vec()).ok();
    }
    String::from_utf8(bytes).ok()
}

/// `bytes` without a trailing incomplete multi-byte character, which a cut at
/// [`MAX_README_BYTES`] can leave behind.
fn without_partial_character(bytes: &[u8]) -> &[u8] {
    let Some(index) = bytes.iter().rposition(|byte| byte & 0xC0 != 0x80) else {
        return bytes;
    };
    let expected = match bytes[index] {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        // A continuation byte on its own, or a lead byte UTF-8 does not use:
        // not this function's to judge.
        _ => return bytes,
    };
    if bytes.len() - index < expected {
        &bytes[..index]
    } else {
        bytes
    }
}

/// Splits the branch listing into [`SummaryBranch`] rows, the order Git gave
/// them. A line without all eight fields is skipped instead of shifting every
/// later row onto the wrong fields, and so is a remote's own `HEAD`
/// (`refs/remotes/origin/HEAD`), which is the ref Git points at the branch a
/// clone checked out rather than a branch of its own.
fn summary_branches(bytes: &[u8]) -> Vec<SummaryBranch> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let fields = line.split('\0').collect::<Vec<_>>();
            let [name, refname, _, head, subject, author, date, date_iso] = fields.as_slice()
            else {
                return None;
            };
            let is_remote = refname.starts_with("refs/remotes/");
            if is_remote && refname.ends_with("/HEAD") {
                return None;
            }
            Some(SummaryBranch {
                name: (*name).to_string(),
                is_current: *head == "*",
                is_remote,
                last_subject: (*subject).to_string(),
                last_author: (*author).to_string(),
                last_date: date.trim().parse().unwrap_or(0),
                last_date_iso: (*date_iso).to_string(),
            })
        })
        .take(MAX_BRANCHES)
        .collect()
}

/// Splits the tag listing into [`SummaryTag`] rows, the order Git gave them.
fn summary_tags(bytes: &[u8]) -> Vec<SummaryTag> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let fields = line.split('\0').collect::<Vec<_>>();
            let [name, target, date, date_iso] = fields.as_slice() else {
                return None;
            };
            Some(SummaryTag {
                name: (*name).to_string(),
                target: (*target).to_string(),
                date: date.trim().parse().unwrap_or(0),
                date_iso: (*date_iso).to_string(),
            })
        })
        .take(MAX_TAGS)
        .collect()
}

/// The object store in bytes, from the `size` and `size-pack` fields of
/// `git count-objects -v`, which Git reports in KiB. `None` when Git named
/// neither, so a listing shows no size rather than a wrong one.
fn object_store_bytes(bytes: &[u8]) -> Option<u64> {
    let report = String::from_utf8_lossy(bytes);
    let loose = kilobytes(&report, "size");
    let packed = kilobytes(&report, "size-pack");
    (loose.is_some() || packed.is_some()).then(|| (loose.unwrap_or(0) + packed.unwrap_or(0)) * 1024)
}

/// One field of `git count-objects -v` in KiB, by its exact name — `size` alone,
/// not `size-pack` or `size-garbage`.
fn kilobytes(report: &str, name: &str) -> Option<u64> {
    report
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(field, _)| field.trim() == name)
        .and_then(|(_, value)| value.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_head_names_its_branch_or_its_commit() {
        let oid = CommitHash("a".repeat(40));
        assert_eq!(
            branch_of(&Head::Attached {
                reference: "refs/heads/main".into(),
                oid: oid.clone(),
            }),
            Some(BranchName("main".into()))
        );
        // An unborn branch is still the branch HEAD points at.
        assert_eq!(
            branch_of(&Head::Unborn {
                reference: "refs/heads/main".into()
            }),
            Some(BranchName("main".into()))
        );
        assert_eq!(branch_of(&Head::Detached(oid)), None);
        // A reference somewhere else keeps its full name rather than being
        // shortened into something it is not.
        assert_eq!(
            short_ref("refs/remotes/origin/main"),
            "refs/remotes/origin/main"
        );
    }

    #[test]
    fn an_https_url_names_its_host_and_path_with_port_and_user() {
        let (host, path) = split_remote("https://github.com/owner/repo.git");
        assert_eq!(
            (host.as_deref(), path.as_deref()),
            (Some("github.com"), Some("owner/repo"))
        );

        let (host, path) = split_remote("https://user@github.com:443/owner/repo.git");
        assert_eq!(
            (host.as_deref(), path.as_deref()),
            (Some("github.com"), Some("owner/repo"))
        );

        let (host, path) = split_remote("https://gitlab.com/group/sub/repo");
        assert_eq!(
            (host.as_deref(), path.as_deref()),
            (Some("gitlab.com"), Some("group/sub/repo"))
        );

        let (host, path) = split_remote("  https://bitbucket.org/owner/repo.git/  ");
        assert_eq!(
            (host.as_deref(), path.as_deref()),
            (Some("bitbucket.org"), Some("owner/repo"))
        );
    }

    #[test]
    fn an_scp_like_url_names_its_host_and_a_path_with_dots() {
        let (host, path) = split_remote("git@github.com:owner.name/repo.name.git");
        assert_eq!(
            (host.as_deref(), path.as_deref()),
            (Some("github.com"), Some("owner.name/repo.name"))
        );
        let (host, path) = split_remote("git@bitbucket.example.com:owner/repo.git");
        assert_eq!(
            (host.as_deref(), path.as_deref()),
            (Some("bitbucket.example.com"), Some("owner/repo"))
        );
        // Without a user, and without the `.git`.
        let (host, path) = split_remote("gitlab.com:owner/repo");
        assert_eq!(
            (host.as_deref(), path.as_deref()),
            (Some("gitlab.com"), Some("owner/repo"))
        );
    }

    #[test]
    fn ssh_and_git_urls_name_the_same_thing() {
        for url in [
            "ssh://git@github.com/owner/repo.git",
            "ssh://github.com:22/owner/repo.git",
            "git://github.com/owner/repo.git",
        ] {
            let (host, path) = split_remote(url);
            assert_eq!(
                (host.as_deref(), path.as_deref()),
                (Some("github.com"), Some("owner/repo")),
                "{url}"
            );
        }
        // A port and an IPv6 literal.
        let (host, _) = split_remote("ssh://git@[2001:db8::1]:2222/owner/repo.git");
        assert_eq!(host.as_deref(), Some("2001:db8::1"));
    }

    #[test]
    fn a_url_that_names_no_owner_is_not_parsed() {
        for url in [
            "",
            "   ",
            "/tmp/local/repo",
            "../neighbour/repo",
            "file:///tmp/local/repo",
            "https://github.com",
            "https://github.com/",
            "https://github.com/repo.git",
            "https://github.com//repo.git",
            "owner/repo",
        ] {
            let (_, path) = split_remote(url);
            assert_eq!(path, None, "{url:?}");
        }
        // The host of a URL with a path that is not a repository is still read.
        let (host, path) = split_remote("https://github.com/repo.git");
        assert_eq!(
            (host.as_deref(), path.as_deref()),
            (Some("github.com"), None)
        );
        // A local path with a drive letter is not read as an scp-like URL.
        assert_eq!(split_remote("C:\\source\\repo"), (None, None));
        assert_eq!(split_remote("../a:b/c"), (None, None));
    }

    #[test]
    fn a_host_names_the_forge_it_belongs_to() {
        for (host, kind) in [
            ("github.com", RemoteKind::GitHub),
            ("GITHUB.COM", RemoteKind::GitHub),
            ("gitlab.com", RemoteKind::GitLab),
            ("gitlab.example.com", RemoteKind::GitLab),
            ("bitbucket.org", RemoteKind::Bitbucket),
            ("bitbucket.example.com", RemoteKind::BitbucketServer),
            ("git.example.com", RemoteKind::Other),
            ("github.example.com", RemoteKind::Other),
        ] {
            assert_eq!(remote_kind(Some(host)), kind, "{host}");
        }
        assert_eq!(remote_kind(None), RemoteKind::Other);
    }

    #[test]
    fn a_port_is_dropped_from_the_host() {
        assert_eq!(without_port("github.com:443"), "github.com");
        assert_eq!(without_port("github.com"), "github.com");
        assert_eq!(without_port("[2001:db8::1]:22"), "2001:db8::1");
        assert_eq!(without_port("[2001:db8::1]"), "2001:db8::1");
        // A colon that is not a port is left alone.
        assert_eq!(without_port("host:ssh"), "host:ssh");
        assert_eq!(without_port("host:"), "host:");
    }

    #[test]
    fn a_status_listing_counts_one_entry_per_line() {
        assert_eq!(status_entries(b""), 0);
        assert_eq!(status_entries(b"\n"), 0);
        assert_eq!(status_entries(b" M a.txt\n"), 1);
        // A rename prints both paths on one line, so it is one change.
        let listing = b" M a.txt\nA  b.txt\n?? c.txt\nR  old.txt -> new.txt\nUU d.txt\n";
        assert_eq!(status_entries(listing), 5);
    }

    #[test]
    fn left_and_right_counts_come_from_two_numbers() {
        assert_eq!(left_right_counts(b"1\t2\n"), Some((1, 2)));
        assert_eq!(left_right_counts(b"0\t0"), Some((0, 0)));
        assert_eq!(left_right_counts(b"12   34\n"), Some((12, 34)));
        assert_eq!(left_right_counts(b""), None);
        assert_eq!(left_right_counts(b"1\n"), None);
        assert_eq!(left_right_counts(b"1 2 3\n"), None);
        assert_eq!(left_right_counts(b"many\tfew\n"), None);
    }

    #[test]
    fn a_commit_record_is_split_into_its_five_fields() {
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let record = format!(
            "{oid}\0Add a file\0Ada Lovelace\0{}\02023-11-14T22:13:20+01:00\n",
            1_700_000_000_u64
        );
        let commit = summary_commit("git log -1", record.as_bytes()).unwrap();
        assert_eq!(commit.oid.0, oid);
        assert_eq!(commit.subject, "Add a file");
        assert_eq!(commit.author, "Ada Lovelace");
        assert_eq!(commit.date, 1_700_000_000);
        assert_eq!(commit.date_iso, "2023-11-14T22:13:20+01:00");

        // Fewer fields, a short id and a date that is not one are all errors.
        assert!(summary_commit("git log -1", b"only one field\n").is_err());
        let short = format!("abc\0Add a file\0Ada\0{}\0+01:00\n", 1_700_000_000_u64);
        assert!(summary_commit("git log -1", short.as_bytes()).is_err());
        let dated = format!("{oid}\0Add a file\0Ada\n");
        assert!(summary_commit("git log -1", dated.as_bytes()).is_err());
    }

    #[test]
    fn a_branch_listing_is_split_into_rows() {
        let oid = "e99a96ba9722e98c590bdd583cebed67a944ca83";
        let listing = format!(
            "main\0refs/heads/main\0{oid}\0*\0one\0Pitui Test\0{}\02026-12-20T10:00:00+08:00\n\
             origin/main\0refs/remotes/origin/main\0{oid}\0 \0one\0Pitui Test\0{}\02026-12-20T10:00:00+08:00\n\
             broken line\n",
            1_798_093_808_u64, 1_798_093_808_u64
        );
        let branches = summary_branches(listing.as_bytes());
        assert_eq!(branches.len(), 2);
        assert_eq!(
            branches[0],
            SummaryBranch {
                name: "main".into(),
                is_current: true,
                is_remote: false,
                last_subject: "one".into(),
                last_author: "Pitui Test".into(),
                last_date: 1_798_093_808,
                last_date_iso: "2026-12-20T10:00:00+08:00".into(),
            }
        );
        assert_eq!(branches[1].name, "origin/main");
        assert!(branches[1].is_remote);
        assert!(!branches[1].is_current);
        assert!(summary_branches(b"").is_empty());
    }

    #[test]
    fn a_remotes_own_head_is_not_a_branch() {
        let oid = "e99a96ba9722e98c590bdd583cebed67a944ca83";
        let date = 1_798_093_808_u64;
        let listing = format!(
            "origin\0refs/remotes/origin/HEAD\0{oid}\0 \0one\0Pitui Test\0{date}\0+00:00\n\
             origin/main\0refs/remotes/origin/main\0{oid}\0 \0one\0Pitui Test\0{date}\0+00:00\n\
             heads/HEAD\0refs/heads/HEAD\0{oid}\0 \0one\0Pitui Test\0{date}\0+00:00\n"
        );
        let names: Vec<String> = summary_branches(listing.as_bytes())
            .into_iter()
            .map(|branch| branch.name)
            .collect();
        // Only the remote's own `HEAD` is dropped; a local branch of that name
        // stays.
        assert_eq!(names, ["origin/main", "heads/HEAD"]);
    }

    #[test]
    fn a_tag_listing_is_split_into_rows() {
        let listing = format!(
            "v1\0d0cef25\0{}\02026-12-20T10:00:00+08:00\nlight\0fc59969\0{}\02026-12-20T10:00:00+08:00\n",
            1_798_093_831_u64, 1_798_093_829_u64
        );
        assert_eq!(
            summary_tags(listing.as_bytes()),
            [
                SummaryTag {
                    name: "v1".into(),
                    target: "d0cef25".into(),
                    date: 1_798_093_831,
                    date_iso: "2026-12-20T10:00:00+08:00".into(),
                },
                SummaryTag {
                    name: "light".into(),
                    target: "fc59969".into(),
                    date: 1_798_093_829,
                    date_iso: "2026-12-20T10:00:00+08:00".into(),
                },
            ]
        );
        assert!(summary_tags(b"v1\n").is_empty());
    }

    #[test]
    fn listings_are_capped() {
        let date = 1_700_000_000_u64;
        let branches: String = (0..300)
            .map(|index| {
                format!("b{index}\0refs/heads/b{index}\0oid\0 \0subject\0author\0{date}\0+00:00\n")
            })
            .collect();
        assert_eq!(summary_branches(branches.as_bytes()).len(), MAX_BRANCHES);
        let tags: String = (0..300)
            .map(|index| format!("t{index}\0abc1234\0{date}\0+00:00\n"))
            .collect();
        assert_eq!(summary_tags(tags.as_bytes()).len(), MAX_TAGS);
    }

    #[test]
    fn count_objects_names_the_object_store_in_kibibytes() {
        let report = b"count: 2\nsize: 8\nin-pack: 0\npacks: 0\nsize-pack: 0\n\
                      prune-packable: 0\ngarbage: 0\nsize-garbage: 4\n";
        assert_eq!(object_store_bytes(report), Some(8 * 1024));
        let packed = b"count: 0\nsize: 0\nin-pack: 1000\npacks: 1\nsize-pack: 2048\n";
        assert_eq!(object_store_bytes(packed), Some(2048 * 1024));
        let both = b"size: 4\nsize-pack: 8\n";
        assert_eq!(object_store_bytes(both), Some(12 * 1024));
        // `size-garbage` and `size-pack` are not the loose `size`.
        assert_eq!(
            object_store_bytes(b"size-garbage: 64\nsize-pack: 2\n"),
            Some(2 * 1024)
        );
        assert_eq!(object_store_bytes(b""), None);
        assert_eq!(object_store_bytes(b"count: 2\n"), None);
    }

    #[test]
    fn the_readme_is_picked_by_preference_and_ignoring_case() {
        let names = |names: &[&str]| -> Vec<String> {
            names.iter().map(|name| (*name).to_string()).collect()
        };
        // The preferred name wins, whatever order the listing came in.
        assert_eq!(
            pick_readme(&names(&["readme.md", "README.rst", "README.md"])),
            Some("README.md".into())
        );
        assert_eq!(
            pick_readme(&names(&["README.rst", "README.txt"])),
            Some("README.rst".into())
        );
        assert_eq!(
            pick_readme(&names(&["README.txt", "Readme.md"])),
            Some("README.txt".into())
        );
        assert_eq!(pick_readme(&names(&["README"])), Some("README".into()));
        assert_eq!(
            pick_readme(&names(&["README.markdown", "readme.md"])),
            Some("readme.md".into())
        );
        // Only case variants there are, or nothing at all.
        assert_eq!(
            pick_readme(&names(&["Readme.MD", "readme.RST"])),
            Some("Readme.MD".into())
        );
        assert_eq!(
            pick_readme(&names(&["README.MARKDOWN"])),
            Some("README.MARKDOWN".into())
        );
        assert_eq!(
            pick_readme(&names(&["LICENSE", "readme.txt.bak", "readme.mdown"])),
            None
        );
        assert_eq!(pick_readme(&[]), None);
    }

    #[test]
    fn a_readme_is_text_or_nothing() {
        assert_eq!(
            readme_text(b"# Title\n".to_vec(), false),
            Some("# Title\n".into())
        );
        // A file that is not UTF-8 is not offered.
        assert_eq!(readme_text(vec![0xff, 0xfe, 0x00, 0x41], false), None);
        // A cut inside a multi-byte character drops that character alone.
        let mut cut = "# 中文".as_bytes().to_vec();
        cut.truncate(cut.len() - 1);
        let text = readme_text(cut, true).unwrap();
        assert_eq!(text, "# 中");
        assert_eq!(
            without_partial_character("中文".as_bytes()),
            "中文".as_bytes()
        );
        assert_eq!(
            readme_text("中文".as_bytes().to_vec(), true),
            Some("中文".into())
        );
    }
}
