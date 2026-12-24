//! Per-worktree commit message drafts, saved atomically.
//!
//! A draft is keyed by the worktree root it was typed in, so a linked
//! worktree keeps a message of its own. A save writes a temporary file in
//! the drafts directory and renames it over the draft: a crash or a pulled
//! power cord leaves the old draft or the new one, never half of either.

use std::ffi::OsString;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

/// The user's data directory on this machine: `~/Library/Application Support`
/// on macOS, `%LOCALAPPDATA%` on Windows, `$XDG_DATA_HOME` or `~/.local/share`
/// elsewhere. `None` when the variable it needs is unset.
pub fn data_local_dir() -> Option<PathBuf> {
    data_local_dir_from(|name| std::env::var_os(name))
}

/// [`data_local_dir`] over a lookup, so its rules are testable without
/// touching the process environment.
fn data_local_dir_from(lookup: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let dir = lookup("HOME").map(|home| {
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
    });
    #[cfg(target_os = "windows")]
    let dir = lookup("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let dir = lookup("XDG_DATA_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| lookup("HOME").map(|home| PathBuf::from(home).join(".local").join("share")));
    dir
}

/// The drafts of one directory: a file per worktree root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Drafts {
    dir: PathBuf,
}

impl Drafts {
    /// The app's drafts under [`data_local_dir`], the directory created on
    /// the way; an error when there is no data directory to put it under.
    pub fn open() -> io::Result<Self> {
        let base = data_local_dir().ok_or_else(|| {
            io::Error::other("no user data directory: HOME, LOCALAPPDATA and XDG_DATA_HOME unset")
        })?;
        Self::at(base.join("pitui").join("drafts"))
    }

    /// The drafts under `dir`, created recursively; tests point it at a
    /// temporary directory.
    pub fn at(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// The draft of the worktree at `root`; `None` when there is none, or
    /// when the file does not read as UTF-8.
    pub fn load(&self, root: &Path) -> Option<String> {
        fs::read_to_string(self.path_for(root)).ok()
    }

    /// Saves the draft of the worktree at `root`. Whitespace-only text
    /// removes the draft instead: an emptied editor means no draft, not an
    /// empty file.
    pub fn save(&self, root: &Path, text: &str) -> io::Result<()> {
        if text.trim().is_empty() {
            return self.clear(root);
        }
        let tmp = self.dir.join(format!(
            "{}.{pid}.tmp",
            stem(root),
            pid = std::process::id()
        ));
        write_then_rename(&tmp, &self.path_for(root), text.as_bytes())
    }

    /// Removes the draft of `root`; a missing file is fine.
    pub fn clear(&self, root: &Path) -> io::Result<()> {
        match fs::remove_file(self.path_for(root)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// The draft file of `root`: the FNV-1a hash of the path's bytes, as
    /// given (nothing is canonicalized, so the key is exactly what the
    /// caller opened), as 16 lowercase hex digits and `.msg`.
    pub fn path_for(&self, root: &Path) -> PathBuf {
        self.dir.join(format!("{}.msg", stem(root)))
    }
}

/// The file stem of a draft: the hash of `root` in 16 lowercase hex digits.
fn stem(root: &Path) -> String {
    format!("{:016x}", fnv1a(root.as_os_str().as_encoded_bytes()))
}

/// FNV-1a, 64 bits: the offset basis, then xor and multiply per byte. Only
/// has to tell roots apart and stay the same across runs, and it does both
/// without a dependency.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Writes `bytes` to `tmp`, flushed to the file, then renames it over
/// `target`. Whatever fails takes the temporary file along.
fn write_then_rename(tmp: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = (|| -> io::Result<()> {
        let mut writer = BufWriter::new(fs::File::create(tmp)?);
        writer.write_all(bytes)?;
        writer.flush()
    })();
    let renamed = written.and_then(|()| fs::rename(tmp, target));
    if let Err(error) = renamed {
        let _ = fs::remove_file(tmp);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_round_trips_and_a_new_one_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = Drafts::at(dir.path().join("pitui").join("drafts")).unwrap();
        let root = Path::new("/repo/one");
        assert_eq!(drafts.load(root), None);
        drafts.save(root, "Fix: 中文\n\nbody").unwrap();
        assert_eq!(drafts.load(root), Some("Fix: 中文\n\nbody".to_owned()));
        drafts.save(root, "Again").unwrap();
        assert_eq!(drafts.load(root), Some("Again".to_owned()));
    }

    #[test]
    fn two_roots_keep_independent_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = Drafts::at(dir.path()).unwrap();
        let one = Path::new("/repo/one");
        let two = Path::new("/repo/two");
        drafts.save(one, "one").unwrap();
        drafts.save(two, "two").unwrap();
        assert_eq!(drafts.load(one).as_deref(), Some("one"));
        assert_eq!(drafts.load(two).as_deref(), Some("two"));
        drafts.clear(one).unwrap();
        assert_eq!(drafts.load(one), None);
        assert_eq!(drafts.load(two).as_deref(), Some("two"));
    }

    #[test]
    fn whitespace_only_text_removes_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = Drafts::at(dir.path()).unwrap();
        let root = Path::new("/repo");
        drafts.save(root, "Fix").unwrap();
        drafts.save(root, " \n\t").unwrap();
        assert_eq!(drafts.load(root), None);
        assert!(!drafts.path_for(root).exists());
        // Nothing onto nothing is fine too.
        drafts.save(root, "").unwrap();
    }

    #[test]
    fn clearing_a_missing_draft_is_ok() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = Drafts::at(dir.path()).unwrap();
        drafts.clear(Path::new("/nowhere")).unwrap();
    }

    #[test]
    fn saving_leaves_no_temporary_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = Drafts::at(dir.path()).unwrap();
        let root = Path::new("/repo");
        for text in ["one", "two"] {
            drafts.save(root, text).unwrap();
            let entries: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            let expected = drafts.path_for(root).file_name().unwrap().to_owned();
            assert_eq!(entries, [expected]);
        }
    }

    #[test]
    fn the_file_name_is_stable_hex_per_root() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = Drafts::at(dir.path()).unwrap();
        let root = Path::new("/repo/one");
        let name = |root: &Path| {
            drafts
                .path_for(root)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
        };
        let one = name(root);
        assert_eq!(one, name(root));
        assert_eq!(one.len(), 20);
        assert!(one.ends_with(".msg"));
        assert!(
            one[..16]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
            "{one}"
        );
        assert_ne!(one, name(Path::new("/repo/two")));
        // The path is the key as given: a trailing separator is another root.
        assert_ne!(name(Path::new("/repo/one/")), one);
    }

    #[test]
    fn a_draft_that_is_not_utf8_loads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = Drafts::at(dir.path()).unwrap();
        let root = Path::new("/repo");
        std::fs::write(drafts.path_for(root), [0xff, 0xfe, 0xfd]).unwrap();
        assert_eq!(drafts.load(root), None);
    }

    #[test]
    fn the_hash_matches_the_fnv_reference_vectors() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_data_dir_is_under_the_home_directory() {
        let home = |name: &str| (name == "HOME").then(|| "/Users/me".into());
        assert_eq!(
            data_local_dir_from(home),
            Some(PathBuf::from("/Users/me/Library/Application Support"))
        );
        assert_eq!(data_local_dir_from(|_| None), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn the_data_dir_is_local_app_data() {
        let appdata =
            |name: &str| (name == "LOCALAPPDATA").then(|| "C:\\Users\\me\\AppData\\Local".into());
        assert_eq!(
            data_local_dir_from(appdata),
            Some(PathBuf::from("C:\\Users\\me\\AppData\\Local"))
        );
        assert_eq!(data_local_dir_from(|_| None), None);
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn the_data_dir_is_xdg_data_home_or_the_home_fallback() {
        let both = |name: &str| match name {
            "XDG_DATA_HOME" => Some("/xdg".into()),
            "HOME" => Some("/home/me".into()),
            _ => None,
        };
        assert_eq!(data_local_dir_from(both), Some(PathBuf::from("/xdg")));
        // An empty XDG variable counts as unset.
        let empty_xdg = |name: &str| match name {
            "XDG_DATA_HOME" => Some(String::new().into()),
            "HOME" => Some("/home/me".into()),
            _ => None,
        };
        assert_eq!(
            data_local_dir_from(empty_xdg),
            Some(PathBuf::from("/home/me/.local/share"))
        );
        let home = |name: &str| (name == "HOME").then(|| "/home/me".into());
        assert_eq!(
            data_local_dir_from(home),
            Some(PathBuf::from("/home/me/.local/share"))
        );
        assert_eq!(data_local_dir_from(|_| None), None);
    }
}
