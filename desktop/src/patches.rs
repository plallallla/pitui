//! Patches as files and clipboard text: what the Patch menu exports, the name
//! a saved patch is offered under, and the patch offered for import with what
//! Git said it would do. No Git runs here — `git_io` does — and no patch is
//! ever built out of the text the viewer drew: each export names what Git is
//! asked for, and Git writes it.

use std::path::Path;

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::patch_io::{ImportMode, MAX_PATCH_IO_BYTES, PatchPreview};
use pitui_git::desktop::select::LineSelection;
use pitui_git::desktop::{PatchOptions, Stash};

use crate::diff_state::DiffTarget;

/// What the Patch menu exports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExportRequest {
    /// The patch of one file between two ends, as the viewer shows it.
    File {
        target: DiffTarget,
        options: PatchOptions,
    },
    /// The change lines chosen in the viewer, as a patch of their own: the
    /// unselected deletions stay as context and the unselected additions are
    /// left out. `fingerprint` names the patch they were chosen on, so a file
    /// that changed under them is refused rather than exported wrong.
    Selection {
        target: DiffTarget,
        options: PatchOptions,
        selection: LineSelection,
        fingerprint: u64,
    },
    /// Everything the working tree holds against `HEAD` — the staged and the
    /// unstaged changes and the untracked files, binary changes included.
    WorkingTree,
    /// One commit as `git format-patch` writes it, message included.
    Commit { oid: CommitHash, subject: String },
    /// The commits after `base` up to `tip`, as `git format-patch` writes them.
    Range { base: CommitHash, tip: CommitHash },
    /// What a stash entry holds against the commit it was saved on, binary
    /// changes included and the untracked files it took along when it has
    /// any; a plain diff, since the entry is no commit of any branch.
    Stash { stash: Stash, untracked: bool },
}

/// Where an exported patch goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Destination {
    Clipboard,
    File,
}

/// A patch offered for import: where it came from, its bytes and — once Git
/// answered — what applying it would do. `in_flight` while Git is asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatchImport {
    pub source: String,
    pub bytes: Vec<u8>,
    pub preview: Option<Result<PatchPreview, String>>,
    pub in_flight: bool,
}

impl PatchImport {
    pub fn new(source: String, bytes: Vec<u8>) -> Self {
        Self {
            source,
            bytes,
            preview: None,
            in_flight: true,
        }
    }

    /// Whether `mode` may run: Git answered, said the patch applies — or, for
    /// a commit, commits cleanly — and nothing is in flight.
    pub fn ready(&self, mode: ImportMode) -> bool {
        !self.in_flight
            && self.preview.as_ref().is_some_and(|preview| {
                preview.as_ref().is_ok_and(|preview| match mode {
                    ImportMode::Apply => preview.applies.is_ok(),
                    ImportMode::Commit => preview.commits_cleanly.is_ok(),
                })
            })
    }
}

/// The most a patch may hold that comes from a file, the clipboard or a drop:
/// what Git output is cut at too.
pub const MAX_PATCH_BYTES: usize = MAX_PATCH_IO_BYTES;

/// Whether `text` might be a patch: `git apply` takes a `diff --git` block or
/// a bare unified diff, `git am` a mailbox with either inside. The answer only
/// decides whether the import dialog opens — Git reads the bytes, and the
/// dialog says when they are no patch.
pub fn looks_like_patch(text: &str) -> bool {
    let mut after_old = false;
    for line in text.lines() {
        if line.starts_with("diff --git ") || (line.starts_with("+++ ") && after_old) {
            return true;
        }
        after_old = line.starts_with("--- ");
    }
    false
}

/// Whether a dropped file is a patch by its name: the extensions patches and
/// mailboxes travel under.
pub fn is_patch_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("patch")
                || extension.eq_ignore_ascii_case("diff")
                || extension.eq_ignore_ascii_case("mbox")
        })
}

/// Reads the patch at `path`, refusing one over the cap before reading it.
pub fn read_patch_file(path: &Path) -> Result<Vec<u8>, String> {
    read_up_to(path, MAX_PATCH_BYTES)
}

fn read_up_to(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let too_large = || {
        format!(
            "{} is larger than the {} MiB a patch may hold.",
            path.display(),
            max / (1024 * 1024)
        )
    };
    let size = std::fs::metadata(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    if size > max as u64 {
        return Err(too_large());
    }
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > max {
        return Err(too_large());
    }
    Ok(bytes)
}

/// The name a saved patch is offered under, after what `git format-patch`
/// would call it: a commit by its subject, a range by its two ends, a file by
/// its name, the working tree by the repository's.
pub fn suggested_name(request: &ExportRequest, root: &Path) -> String {
    match request {
        ExportRequest::File { target, .. } => format!("{}.patch", file_name(&target.entry.path)),
        ExportRequest::Selection { target, .. } => {
            format!("{}-selected.patch", file_name(&target.entry.path))
        }
        ExportRequest::WorkingTree => {
            format!("{}-working-tree.patch", slug(&repo_name(root)))
        }
        ExportRequest::Commit { subject, .. } => format!("0001-{}.patch", slug(subject)),
        ExportRequest::Range { base, tip } => format!("{}-{}.patch", base.short(), tip.short()),
        ExportRequest::Stash { stash, .. } => {
            format!(
                "stash-{}-{}.patch",
                stash.oid.short(),
                slug(first_line(&stash.subject))
            )
        }
    }
}

/// The first line of `text`, trimmed; a stash subject is one line of the
/// reflog, whatever the message beneath it says.
fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

/// The last segment of a repository path.
fn file_name(path: &GitPath) -> &str {
    path.as_str().rsplit('/').next().unwrap_or(path.as_str())
}

/// The name of the repository at `root`, or `repository` where the root has
/// no name of its own.
fn repo_name(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "repository".to_string())
}

/// `subject` as a file name: letters and digits kept, every other run a dash,
/// cut at 52 characters as `git format-patch` cuts it, and no dash at either
/// end; a subject with nothing to keep names the file `patch`.
pub fn slug(subject: &str) -> String {
    let mut slug = String::new();
    let mut kept = 0;
    let mut dash = false;
    for character in subject.chars() {
        if kept == 52 {
            break;
        }
        if character.is_alphanumeric() {
            if dash && !slug.is_empty() {
                slug.push('-');
            }
            dash = false;
            slug.push(character);
            kept += 1;
        } else {
            dash = true;
        }
    }
    if slug.is_empty() {
        "patch".to_string()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_core::GitPath;
    use pitui_git::desktop::{ChangeKind, DiffEnd};

    fn target(path: &str) -> DiffTarget {
        DiffTarget {
            base: DiffEnd::Index,
            target: DiffEnd::Worktree,
            entry: crate::file_tree::FileEntry {
                path: GitPath::from(path),
                old_path: None,
                kind: ChangeKind::Modified,
            },
        }
    }

    fn oid(hex: &str) -> CommitHash {
        CommitHash(hex.to_string())
    }

    #[test]
    fn a_git_diff_a_unified_diff_and_a_mailbox_look_like_patches() {
        assert!(looks_like_patch(
            "diff --git a/a b/a\nindex 1111111..2222222 100644\n--- a/a\n+++ b/a\n"
        ));
        assert!(looks_like_patch(
            "--- a/a\t2020-01-01\n+++ b/a\t2020-01-01\n@@ -1 +1 @@\n"
        ));
        assert!(looks_like_patch(
            "From 1234567890abcdef Mon Sep 17 00:00:00 2001\nFrom: A <a@b.c>\nSubject: [PATCH] x\n\nx\n\n---\n a | 1 +\n1 file changed\n\n--- a/a\n+++ b/a\n"
        ));
    }

    #[test]
    fn text_without_a_diff_header_is_no_patch() {
        assert!(!looks_like_patch(""));
        assert!(!looks_like_patch("hello\nworld\n"));
        // The two halves of a unified header must be neighbours.
        assert!(!looks_like_patch("--- a/a\nsome text\n+++ b/a\n"));
        assert!(!looks_like_patch("+++ b/a\n"));
        assert!(!looks_like_patch("--- a/a\n"));
        // A `diff` line that is not Git's is not enough either.
        assert!(!looks_like_patch("diff -u a b\n"));
    }

    #[test]
    fn patches_are_named_by_their_extension() {
        assert!(is_patch_path(Path::new("/tmp/0001-x.patch")));
        assert!(is_patch_path(Path::new("/tmp/x.PATCH")));
        assert!(is_patch_path(Path::new("/tmp/changes.diff")));
        assert!(is_patch_path(Path::new("inbox.mbox")));
        assert!(!is_patch_path(Path::new("/tmp/notes.txt")));
        assert!(!is_patch_path(Path::new("/tmp/patch")));
        assert!(!is_patch_path(Path::new("/tmp/")));
    }

    #[test]
    fn a_file_over_the_cap_is_refused_before_it_is_read() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("x.patch");
        std::fs::write(&path, b"diff --git a/a b/a\n").expect("a patch file");
        assert_eq!(
            read_patch_file(&path).as_deref(),
            Ok(b"diff --git a/a b/a\n".as_slice())
        );
        assert!(read_up_to(&path, 4).unwrap_err().contains("x.patch"));
        let missing = directory.path().join("missing.patch");
        assert!(
            read_patch_file(&missing)
                .unwrap_err()
                .contains("missing.patch")
        );
    }

    #[test]
    fn the_name_follows_what_is_exported() {
        let root = Path::new("/tmp/repo");
        assert_eq!(
            suggested_name(
                &ExportRequest::File {
                    target: target("src/main.rs"),
                    options: PatchOptions::default(),
                },
                root
            ),
            "main.rs.patch"
        );
        assert_eq!(
            suggested_name(
                &ExportRequest::Selection {
                    target: target("src/main.rs"),
                    options: PatchOptions::default(),
                    selection: LineSelection::default(),
                    fingerprint: 7,
                },
                root
            ),
            "main.rs-selected.patch"
        );
        assert_eq!(
            suggested_name(&ExportRequest::WorkingTree, root),
            "repo-working-tree.patch"
        );
        assert_eq!(
            suggested_name(&ExportRequest::WorkingTree, Path::new("/")),
            "repository-working-tree.patch"
        );
        assert_eq!(
            suggested_name(
                &ExportRequest::Commit {
                    oid: oid("0123456789abcdef0123456789abcdef01234567"),
                    subject: "Fix: the thing (again)!".to_string(),
                },
                root
            ),
            "0001-Fix-the-thing-again.patch"
        );
        assert_eq!(
            suggested_name(
                &ExportRequest::Range {
                    base: oid("0123456789abcdef0123456789abcdef01234567"),
                    tip: oid("89abcdef0123456789abcdef0123456789abcdef"),
                },
                root
            ),
            "01234567-89abcdef.patch"
        );
        let stash = Stash {
            oid: oid("0123456789abcdef0123456789abcdef01234567"),
            index: 0,
            selector: "stash@{0}".to_string(),
            subject: "On main: lexer: fix EOF\n\nand the body".to_string(),
            when: "2026-12-20 10:00:00 +0000".to_string(),
            base: oid("89abcdef0123456789abcdef0123456789abcdef"),
            index_commit: None,
            untracked_commit: None,
        };
        assert_eq!(
            suggested_name(
                &ExportRequest::Stash {
                    stash,
                    untracked: false
                },
                root
            ),
            "stash-01234567-On-main-lexer-fix-EOF.patch"
        );
    }

    #[test]
    fn the_slug_keeps_letters_and_digits_and_cuts_at_fifty_two() {
        assert_eq!(slug("  a   b  "), "a-b");
        assert_eq!(slug("---"), "patch");
        assert_eq!(slug(""), "patch");
        assert_eq!(slug("über café"), "über-café");
        let long = "a".repeat(60);
        assert_eq!(slug(&long).len(), 52);
        let cut = format!("{} -{}{}", "b".repeat(50), "c".repeat(3), "-".repeat(3));
        assert_eq!(slug(&cut).len(), 53);
    }

    #[test]
    fn nothing_runs_before_git_answered_or_after_it_refused() {
        let mut import = PatchImport::new("Clipboard".to_string(), b"diff --git".to_vec());
        assert!(!import.ready(ImportMode::Apply));
        import.in_flight = false;
        assert!(!import.ready(ImportMode::Apply), "no answer yet");
        import.preview = Some(Err("not a patch".to_string()));
        assert!(!import.ready(ImportMode::Apply));
        let clean = PatchPreview {
            paths: Vec::new(),
            additions: 1,
            deletions: 0,
            subjects: Vec::new(),
            binary: false,
            applies: Ok(()),
            commits_cleanly: Err("not a mailbox".to_string()),
        };
        import.preview = Some(Ok(clean));
        assert!(import.ready(ImportMode::Apply));
        assert!(!import.ready(ImportMode::Commit));
        import.in_flight = true;
        assert!(!import.ready(ImportMode::Apply));
    }
}
