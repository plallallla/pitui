//! Creating a repository where none is: [`init`] runs `git init` in a directory
//! the user picked, writes the `.gitignore` the client offers, and reports where
//! the repository now is and which branch it starts on.
//!
//! Every refusal comes before Git runs, because `git init` does not fail
//! cleanly: asked for an initial branch it cannot create, it makes the directory
//! and the `.git` inside it first and reports the bad name only then. So the
//! branch name is judged here ([`validate_branch_name`]), a path that is already
//! something else is refused, and a directory that holds anything at all is
//! refused too, dot entries included. Nothing is ever deleted or cleaned to make
//! room — the user picks an empty or a new directory instead.
//!
//! The one file this module writes itself is `.gitignore`, and only into a
//! directory that was empty a moment ago: it is created, never overwritten, with
//! the bytes the client sent and no newline of its own.
//!
//! `-b` needs Git 2.28 or newer. Without a branch the name comes from
//! `init.defaultBranch`, or from Git's own default, and the report names whatever
//! Git chose.

use std::{
    ffi::OsString,
    fmt, fs, io,
    io::Write,
    path::{Path, PathBuf},
};

use crate::GitFailure;

use super::{optional, run};

/// The file [`init`] writes when the client sends ignore rules.
const GITIGNORE_FILE: &str = ".gitignore";

/// What the client asks [`init`] to do.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InitOptions {
    /// The initial branch. `None` leaves the choice to the repository's
    /// configuration and to Git; a name Git cannot create — the empty one
    /// included — is refused rather than ignored.
    pub branch: Option<String>,
    /// The exact bytes of the `.gitignore` to create. `None`, or text that is
    /// whitespace only, creates no file.
    pub gitignore: Option<String>,
}

/// What [`init`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InitReport {
    /// The repository root, absolute: the path that was given, with the current
    /// directory in front of it when it was relative.
    pub root: PathBuf,
    /// The branch `HEAD` points at now: the one that was asked for, or the one
    /// Git chose. `None` would mean a detached `HEAD`, which `git init` does not
    /// produce.
    pub branch: Option<String>,
    /// The `.gitignore` that was written, when one was.
    pub gitignore: Option<PathBuf>,
}

/// Why a repository was not created.
///
/// Every variant but [`InitError::Git`] and [`InitError::Io`] is a refusal that
/// came before Git ran, and none of them left anything behind.
#[derive(Debug)]
pub enum InitError {
    /// No directory was selected.
    EmptyPath,
    /// The path is there and is not a directory.
    NotADirectory(PathBuf),
    /// The directory holds at least one entry, a dot entry included. Nothing was
    /// removed to make it empty.
    NotEmpty(PathBuf),
    /// The initial branch name Git could not create; the text is the name, and
    /// the reason is [`validate_branch_name`]'s.
    BadBranchName(String),
    /// A directory could not be read, or the `.gitignore` could not be written.
    Io { path: PathBuf, error: io::Error },
    /// Git ran and refused, in its own words.
    Git(GitFailure),
}

impl fmt::Display for InitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPath => {
                write!(
                    formatter,
                    "No directory was selected; no Git command was run"
                )
            }
            Self::NotADirectory(path) => write!(
                formatter,
                "{} is not a directory; no Git command was run",
                path.display()
            ),
            Self::NotEmpty(path) => write!(
                formatter,
                "{} already holds something; pick an empty or a new directory. Nothing was removed and no Git command was run",
                path.display()
            ),
            Self::BadBranchName(name) => {
                let reason =
                    validate_branch_name(name).unwrap_or("it is not a name Git could create");
                write!(
                    formatter,
                    "{name:?} is not a branch name Git could create: {reason}; no Git command was run"
                )
            }
            Self::Io { path, error } => {
                write!(
                    formatter,
                    "{} could not be written or read: {error}",
                    path.display()
                )
            }
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for InitError {}

impl From<GitFailure> for InitError {
    /// A Git that could not be run at all, or that refused the repository it was
    /// asked for, is reported as what it said.
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Creates a repository at `path`, which may be a directory that is empty or one
/// that does not exist yet, and reports what is there now.
///
/// The refusals come first and in this order: an empty path, a path that is not
/// a directory, a directory that holds anything, a branch name Git could not
/// create. Nothing is deleted on any of them, and none of them runs Git. Git then
/// runs once, in the directory itself when it exists or in its nearest existing
/// ancestor when it has to be created, with the branch as an argument of its own
/// and the path behind a `--`. The `.gitignore` is written after Git succeeded,
/// so a repository that was refused gets no file either.
pub fn init(path: &Path, options: &InitOptions) -> Result<InitReport, InitError> {
    if path.as_os_str().is_empty() {
        return Err(InitError::EmptyPath);
    }
    let root = absolute_from(path, &current_dir(path)?);
    let exists = match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(InitError::Io {
                path: path.to_path_buf(),
                error,
            });
        }
    };
    if exists {
        // A link is judged by what it points at, so a directory the user reached
        // through a link behaves like that directory.
        let metadata = fs::metadata(path).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => InitError::NotADirectory(path.to_path_buf()),
            _ => InitError::Io {
                path: path.to_path_buf(),
                error,
            },
        })?;
        if !metadata.is_dir() {
            return Err(InitError::NotADirectory(path.to_path_buf()));
        }
        if holds_entry(path)? {
            return Err(InitError::NotEmpty(path.to_path_buf()));
        }
    }
    if let Some(name) = &options.branch
        && validate_branch_name(name).is_some()
    {
        return Err(InitError::BadBranchName(name.clone()));
    }

    let mut args = vec![OsString::from("init"), OsString::from("--quiet")];
    if let Some(name) = &options.branch {
        // The name is one argument of its own, and it cannot start with `-`.
        args.push(OsString::from("-b"));
        args.push(OsString::from(name));
    }
    let cwd = if exists {
        root.clone()
    } else {
        args.push(OsString::from("--"));
        args.push(OsString::from(&root));
        // Git makes the directories the path needs, but it has to run somewhere
        // that is there already.
        existing_ancestor(&root).ok_or_else(|| InitError::NotADirectory(root.clone()))?
    };
    run(&cwd, args)?;

    let branch = match &options.branch {
        Some(name) => Some(name.clone()),
        None => optional(&root, ["symbolic-ref", "--quiet", "--short", "HEAD"])?
            .filter(|name| !name.is_empty()),
    };
    let gitignore = match &options.gitignore {
        Some(text) if !text.trim().is_empty() => {
            let file = root.join(GITIGNORE_FILE);
            // Created, never written over: the directory was empty a moment ago,
            // so a file of that name appearing meanwhile is not this module's to
            // replace.
            let mut write = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&file)
                .map_err(|error| InitError::Io {
                    path: file.clone(),
                    error,
                })?;
            write
                .write_all(text.as_bytes())
                .map_err(|error| InitError::Io {
                    path: file.clone(),
                    error,
                })?;
            Some(file)
        }
        _ => None,
    };
    Ok(InitReport {
        root,
        branch,
        gitignore,
    })
}

/// Why `name` cannot be the initial branch of a new repository, or `None` when it
/// can.
///
/// The rules are the ones Git holds a ref name to, plus the two that keep the
/// name from being read as an option or as `HEAD`:
///
/// * empty, or starting with `-`;
/// * an ASCII control character, or ASCII whitespace anywhere — Git refuses a
///   space in the middle of a name as well, and only after it made the directory;
/// * `..`, `//`, a leading `/`, a trailing `/` or `.`, and a component that
///   starts with `.` or ends with `.lock`;
/// * any of `~`, `^`, `:`, `?`, `*`, `[` and `\`;
/// * `@{`, which Git reads as a reflog, and a lone `@`, which it reads as `HEAD`.
///
/// Anything else is left to Git, which takes names of any length and in any
/// script: `main`, `feature/auth`, `release-2.0` and `中文` all pass.
pub fn validate_branch_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("it is empty");
    }
    if name.starts_with('-') {
        return Some("it starts with `-`, which Git would read as an option");
    }
    if name.bytes().any(|byte| byte.is_ascii_control()) {
        return Some("it contains a control character");
    }
    if name.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Some("it contains whitespace, which Git forbids anywhere in a ref name");
    }
    if name.starts_with('/') {
        return Some("it starts with `/`");
    }
    if name.contains("..") {
        return Some("it contains `..`");
    }
    if name.contains("//") {
        return Some("it contains `//`");
    }
    if name.ends_with('/') {
        return Some("it ends with `/`");
    }
    if name.ends_with('.') {
        return Some("it ends with `.`");
    }
    if let Some(character) = name
        .chars()
        .find(|character| " ~^:?*[\\".contains(*character))
    {
        return Some(match character {
            ' ' => "it contains a space",
            _ => "it contains a character Git forbids in a ref name",
        });
    }
    if name.contains("@{") {
        return Some("it contains `@{`, which Git reads as a reflog");
    }
    if name == "@" {
        return Some("it is `@`, which Git reads as `HEAD`");
    }
    if name
        .split('/')
        .any(|component| component.starts_with('.') || component.ends_with(".lock"))
    {
        return Some("a component starts with `.` or ends with `.lock`");
    }
    None
}

/// `path` as an absolute path: itself when it already is absolute, joined onto
/// `current_dir` when it is relative.
fn absolute_from(path: &Path, current_dir: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        current_dir.join(path)
    }
}

fn current_dir(path: &Path) -> Result<PathBuf, InitError> {
    std::env::current_dir().map_err(|error| InitError::Io {
        path: path.to_path_buf(),
        error,
    })
}

/// Whether the directory holds anything at all, a dot entry included. Only the
/// first entry is asked for: one is enough to refuse.
fn holds_entry(path: &Path) -> Result<bool, InitError> {
    let entry = fs::read_dir(path)
        .map_err(|error| InitError::Io {
            path: path.to_path_buf(),
            error,
        })?
        .next()
        .transpose()
        .map_err(|error| InitError::Io {
            path: path.to_path_buf(),
            error,
        })?;
    Ok(entry.is_some())
}

/// The closest ancestor of `path` that is a directory already, where the Git
/// process runs when it has to create what lies below it.
fn existing_ancestor(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|ancestor| ancestor.is_dir())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_path_is_joined_onto_the_current_directory() {
        let current = Path::new("/home/peng/source");
        assert_eq!(
            absolute_from(Path::new("new/repo"), current),
            PathBuf::from("/home/peng/source/new/repo")
        );
        // An absolute path is its own root, whatever the current directory is.
        assert_eq!(
            absolute_from(Path::new("/tmp/repo"), current),
            PathBuf::from("/tmp/repo")
        );
    }

    #[test]
    fn a_name_git_can_create_passes() {
        for name in [
            "main",
            "master",
            "feature/auth",
            "release-2.0",
            "中文",
            "dependabot/npm_and_yarn/lodash-4.17.21",
            "user/patch.1",
            "a@b",
            "v1.0.0-rc.2",
        ] {
            assert_eq!(validate_branch_name(name), None, "{name}");
        }
    }

    #[test]
    fn a_name_git_refuses_is_refused_with_its_reason() {
        let cases = [
            ("", "it is empty"),
            (
                "-feature",
                "it starts with `-`, which Git would read as an option",
            ),
            ("feature\n", "it contains a control character"),
            (
                "main ",
                "it contains whitespace, which Git forbids anywhere in a ref name",
            ),
            (
                "ma in",
                "it contains whitespace, which Git forbids anywhere in a ref name",
            ),
            // A tab and a newline are control characters, which the rule before
            // already names.
            ("ma\tin", "it contains a control character"),
            ("main\u{0}", "it contains a control character"),
            ("/main", "it starts with `/`"),
            ("a..b", "it contains `..`"),
            ("a//b", "it contains `//`"),
            ("main/", "it ends with `/`"),
            ("main.", "it ends with `.`"),
            ("a~b", "it contains a character Git forbids in a ref name"),
            ("a^b", "it contains a character Git forbids in a ref name"),
            ("a:b", "it contains a character Git forbids in a ref name"),
            ("a?b", "it contains a character Git forbids in a ref name"),
            ("a*b", "it contains a character Git forbids in a ref name"),
            ("a[b", "it contains a character Git forbids in a ref name"),
            ("a\\b", "it contains a character Git forbids in a ref name"),
            (
                "feature@{1",
                "it contains `@{`, which Git reads as a reflog",
            ),
            ("@", "it is `@`, which Git reads as `HEAD`"),
            (
                "feature.lock",
                "a component starts with `.` or ends with `.lock`",
            ),
            (
                "a/b.lock/c",
                "a component starts with `.` or ends with `.lock`",
            ),
            (
                ".hidden",
                "a component starts with `.` or ends with `.lock`",
            ),
        ];
        for (name, reason) in cases {
            assert_eq!(validate_branch_name(name), Some(reason), "{name:?}");
        }
    }

    #[test]
    fn the_display_names_the_path_and_the_branch_that_were_refused() {
        assert_eq!(
            InitError::EmptyPath.to_string(),
            "No directory was selected; no Git command was run"
        );
        let not_empty = InitError::NotEmpty(PathBuf::from("/tmp/project"));
        assert_eq!(
            not_empty.to_string(),
            "/tmp/project already holds something; pick an empty or a new directory. \
             Nothing was removed and no Git command was run"
        );
        let bad = InitError::BadBranchName("main ".into()).to_string();
        assert!(
            bad.starts_with("\"main \" is not a branch name Git could create"),
            "{bad}"
        );
        assert!(bad.contains("whitespace"), "{bad}");
        assert!(bad.ends_with("no Git command was run"), "{bad}");
        // A name that is fine after all still reads as a refusal.
        assert!(
            InitError::BadBranchName("main".into())
                .to_string()
                .contains("it is not a name Git could create")
        );
        assert_eq!(
            InitError::NotADirectory(PathBuf::from("/tmp/file")).to_string(),
            "/tmp/file is not a directory; no Git command was run"
        );
    }

    #[test]
    fn options_default_to_no_branch_and_no_gitignore() {
        assert_eq!(
            InitOptions::default(),
            InitOptions {
                branch: None,
                gitignore: None,
            }
        );
    }
}
