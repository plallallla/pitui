//! The bytes of one file on one end of a comparison, for content a patch says
//! nothing about.
//!
//! An image, a font or any other file Git calls binary has no hunks to show, so
//! the view needs the file itself on both ends of the comparison. [`read`]
//! returns what `path` holds on one end — the working tree, the index, a
//! commit, a stash entry or the empty tree — and never more than `limit` bytes
//! of it, nor more than [`MAX_BLOB_BYTES`]: a larger file is reported by its
//! size and nothing of it is read, so a two-gigabyte file costs one `stat`, or
//! one small Git call that answers with a number.
//!
//! Each end is read the way [`super::patch::file_sizes`] reads the size of a
//! file there, so both modules agree on what a path names: straight from the
//! file system for the working tree, from the index listing for the staged
//! state and from a tree listing for everything a revision names. The path
//! reaches Git as `:(literal)<path>` behind a `--`, so a file called `a[b].png`
//! or `-x.png` is the file that is read and not a pattern or an option, and no
//! shell, no repository configuration and no program the configuration names
//! takes part in it.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::Path,
};

use pitui_core::GitPath;

use crate::{GitFailure, display_command};

use super::{
    DiffEnd, is_full_oid, lossy,
    patch::{
        blob_size, pathspec, read_up_to, records, refuse_outside_worktree, split_record, tree_of,
    },
    run,
};

/// The most this module reads of one file; a larger one is reported, not read.
pub const MAX_BLOB_BYTES: usize = 16 * 1024 * 1024;

/// What one end holds at a path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BlobRead {
    /// The file's bytes, never more than `limit` of them; `size` is how large
    /// the file is on that end.
    Present { bytes: Vec<u8>, size: u64 },
    /// The end has no regular file there: absent, a directory, a symlink or a
    /// submodule.
    Missing,
    /// The file is larger than `limit`; nothing of it was read.
    TooLarge { size: u64 },
}

/// Reads the file `path` on `end` inside `root`, cut at `limit` bytes.
///
/// A limit above [`MAX_BLOB_BYTES`] reads as that constant: this module never
/// holds more of one file, and the answer of a Git call is capped there too, so
/// a larger limit could only turn a file that is reported into a failure. A
/// path that names nothing on that end is [`BlobRead::Missing`] rather than a
/// failure, because the file list of a comparison names paths one end may well
/// lack — an addition, a deletion, or the old name of a rename. Every failure
/// names the command that could not be answered, as it would be typed.
pub fn read(
    root: &Path,
    end: &DiffEnd,
    path: &GitPath,
    limit: usize,
) -> Result<BlobRead, GitFailure> {
    let limit = limit.min(MAX_BLOB_BYTES);
    // The three ways of naming a file, in the order `file_sizes` tries them: a
    // tree a revision names, the index, and the file system.
    if let Some(revision) = tree_of(root, end)? {
        return tree_blob(root, &revision, path, limit);
    }
    if *end == DiffEnd::Index {
        index_blob(root, path, limit)
    } else {
        worktree_blob(root, path, limit)
    }
}

/// The bytes of the file on disk, which no Git process is needed for. That is
/// also why this end alone checks the path first: Git resolves every other path
/// inside the repository, while this one is joined onto the root as it is.
///
/// A path nothing holds, a directory and a symlink are all missing rather than
/// failures — a symlink's own file is the path it names, which is not
/// something to decode, and following it could read a file outside the
/// worktree.
pub(super) fn worktree_blob(
    root: &Path,
    path: &GitPath,
    limit: usize,
) -> Result<BlobRead, GitFailure> {
    let shown = format!("read {path}");
    refuse_outside_worktree(&shown, path)?;
    let file = root.join(path.to_os_string());
    let metadata = match fs::symlink_metadata(&file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BlobRead::Missing),
        // A directory that may not be listed, for example, is not a missing
        // file but a reason to report.
        Err(error) => return Err(GitFailure::new(shown, error.to_string())),
    };
    // `symlink_metadata` describes the link itself, so a symlink is seen for
    // what it is instead of being followed to what it points at.
    if !metadata.file_type().is_file() {
        return Ok(BlobRead::Missing);
    }
    let size = metadata.len();
    if size > limit as u64 {
        return Ok(BlobRead::TooLarge { size });
    }
    let mut opened =
        fs::File::open(&file).map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
    // One byte past the limit is asked for, because the file may have grown
    // since it was measured; one byte tells that it has, without reading on.
    let (bytes, exceeded) = read_up_to(&mut opened, limit)
        .map_err(|error| GitFailure::new(shown, error.to_string()))?;
    if exceeded {
        return Ok(BlobRead::TooLarge {
            size: size.max(bytes.len() as u64),
        });
    }
    // The read reached the end of the file, so what came back is how large the
    // file is now; the size measured first may describe a file that has grown
    // or shrunk in between, and it is never larger than what was read.
    let size = bytes.len() as u64;
    Ok(BlobRead::Present { bytes, size })
}

/// The bytes of the path as the index holds them, from the listing that names
/// the blob of every stage: stage `0` while the path is not conflicted, and
/// otherwise one stage per version the merge left. The lowest stage wins, so a
/// conflicted path reads as the base it came from where there is one, and as
/// this side's file when there is not — never as a mix of both.
fn index_blob(root: &Path, path: &GitPath, limit: usize) -> Result<BlobRead, GitFailure> {
    let mut args = vec![
        OsString::from("ls-files"),
        OsString::from("-z"),
        OsString::from("-s"),
    ];
    args.push(OsString::from("--"));
    args.push(pathspec(path));
    let shown = display_command(&args);
    let output = run(root, args)?;
    let mut chosen: Option<(&[u8], &[u8], u32)> = None;
    for record in records(&output.stdout) {
        let Some((head, name)) = split_record(record) else {
            continue;
        };
        // The pathspec matches everything below a directory too, and a
        // conflicted path is listed once per stage.
        if name != path.as_bytes() {
            continue;
        }
        let fields: Vec<&[u8]> = head
            .split(|byte| *byte == b' ')
            .filter(|field| !field.is_empty())
            .collect();
        let [mode, oid, stage] = fields.as_slice() else {
            continue;
        };
        let Ok(stage) = lossy(stage).parse::<u32>() else {
            continue;
        };
        if chosen.is_none_or(|(_, _, lowest)| stage < lowest) {
            chosen = Some((*mode, *oid, stage));
        }
    }
    let Some((mode, oid, _stage)) = chosen else {
        return Ok(BlobRead::Missing);
    };
    // A gitlink names a commit that lives in another repository and a symlink's
    // blob holds the path it names; neither is a file to show.
    if mode == b"160000" || mode == b"120000" {
        return Ok(BlobRead::Missing);
    }
    let oid = lossy(oid);
    if !is_full_oid(&oid) {
        return Err(GitFailure::new(
            shown,
            format!("Expected a full 40 or 64 digit object id, got {oid:?}"),
        ));
    }
    object_blob(root, &oid, limit)
}

/// The bytes of the path in the tree `revision` names, from the listing that
/// gives the mode, the kind of entry, the object id and the size of one path:
/// everything needed to know whether there is a file to read at all, and how
/// large it is, before a single byte of it is asked for.
fn tree_blob(
    root: &Path,
    revision: &OsStr,
    path: &GitPath,
    limit: usize,
) -> Result<BlobRead, GitFailure> {
    let mut args = vec![
        OsString::from("ls-tree"),
        OsString::from("-z"),
        OsString::from("-l"),
        revision.to_os_string(),
    ];
    args.push(OsString::from("--"));
    args.push(pathspec(path));
    let shown = display_command(&args);
    let output = run(root, args)?;
    for record in records(&output.stdout) {
        let Some((head, name)) = split_record(record) else {
            continue;
        };
        if name != path.as_bytes() {
            continue;
        }
        // `<mode> <kind> <oid> <size>`, with the size right-aligned by Git, so
        // the spaces it is padded with are dropped here.
        let fields: Vec<&[u8]> = head
            .split(|byte| *byte == b' ')
            .filter(|field| !field.is_empty())
            .collect();
        let [mode, kind, oid, size] = fields.as_slice() else {
            continue;
        };
        // A directory and a submodule have no size to print, a submodule is
        // also the `commit` kind of entry, and the blob of a symlink holds the
        // path it names rather than anything there is to show.
        if *size == b"-" || *kind == b"commit" || *mode == b"120000" {
            return Ok(BlobRead::Missing);
        }
        let oid = lossy(oid);
        if !is_full_oid(&oid) {
            return Err(GitFailure::new(
                shown,
                format!("Expected a full 40 or 64 digit object id, got {oid:?}"),
            ));
        }
        let reported = lossy(size);
        let size = reported.parse::<u64>().map_err(|_| {
            GitFailure::new(
                shown,
                format!("Git returned something other than a size, got {reported:?}"),
            )
        })?;
        if size > limit as u64 {
            return Ok(BlobRead::TooLarge { size });
        }
        return object_blob(root, &oid, limit);
    }
    Ok(BlobRead::Missing)
}

/// The bytes of the blob `oid` names, which only a complete object id makes Git
/// read. The size is asked for first, so a file past the limit costs one short
/// answer instead of the whole blob, and it is what the answer is checked
/// against: bytes of another length than Git reported belong to some other
/// object, and handing them out as this file's would show the wrong image.
pub(super) fn object_blob(root: &Path, oid: &str, limit: usize) -> Result<BlobRead, GitFailure> {
    let size = blob_size(root, oid)?;
    if size > limit as u64 {
        return Ok(BlobRead::TooLarge { size });
    }
    let args = [
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(oid),
    ];
    let shown = display_command(&args);
    let output = run(root, args)?;
    let read = output.stdout.len() as u64;
    if read != size {
        return Err(GitFailure::new(
            shown,
            format!("Git returned {read} bytes for a blob it reported as {size} bytes"),
        ));
    }
    Ok(BlobRead::Present {
        bytes: output.stdout,
        size,
    })
}
