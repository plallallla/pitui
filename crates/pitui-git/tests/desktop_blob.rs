//! Integration tests for reading the bytes of one file on one end of a
//! comparison: the working tree, the index, a commit, a stash entry and the
//! empty tree, each cut at a byte limit and each reporting a path it does not
//! hold as missing instead of failing.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::{
    DiffEnd,
    blob::{BlobRead, MAX_BLOB_BYTES, read},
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

/// A throwaway repository in `<temp>/repo`, with an empty Git configuration of
/// its own so nothing from the host (signing, hooks, line endings, ignore
/// files, identity) reaches a test, and with an identity it commits as.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    path: PathBuf,
}

impl Repo {
    /// A repository on `main`, without any commit.
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let ignores = temp.path().join("gitignore");
        fs::write(&ignores, "").unwrap();
        let path = temp.path().join("repo");
        fs::create_dir(&path).unwrap();
        let repository = Self {
            _temp: temp,
            config,
            path,
        };
        repository.git(&["init", "--quiet", "-b", "main"]);
        repository.git(&["config", "core.autocrlf", "false"]);
        repository.git(&["config", "user.name", AUTHOR]);
        repository.git(&["config", "user.email", EMAIL]);
        // Nothing the host ignores is hidden from Git, so a `*.png` the person
        // running the tests ignores still arrives in a commit.
        let ignores = ignores.to_string_lossy().to_string();
        repository.git(&["config", "core.excludesFile", ignores.as_str()]);
        repository
    }

    /// The Git process of the repository: an empty configuration of its own, and
    /// neither a repository nor an identity of the caller's environment.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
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

    /// What a Git command printed, reporting what it said when it failed.
    fn git_bytes(&self, args: &[&str]) -> Vec<u8> {
        let output = self.command(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn git(&self, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.git_bytes(args))
            .trim()
            .to_string()
    }

    /// A Git command's own answer, for the one command a test expects to fail:
    /// the merge that leaves a path conflicted.
    fn attempt(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Writes a file of the working tree with the bytes it is given.
    fn write(&self, name: &str, contents: impl AsRef<[u8]>) {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, contents).unwrap();
    }

    /// Stages `paths`, each one named for what it is, and commits them as the
    /// identity of the repository.
    fn commit(&self, message: &str, paths: &[&str]) -> CommitHash {
        let mut add = vec!["add", "--"];
        add.extend_from_slice(paths);
        self.git(&add);
        self.git(&["commit", "--quiet", "-m", message]);
        self.head()
    }

    /// The full object id of `HEAD`.
    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    /// The commit at `HEAD` as the end of a comparison.
    fn head_end(&self) -> DiffEnd {
        DiffEnd::Commit(self.head())
    }
}

/// What `end` holds at `name`, read at the limit the client names by default.
fn blob(root: &Path, end: &DiffEnd, name: &str) -> BlobRead {
    read(root, end, &GitPath::from(name), MAX_BLOB_BYTES).unwrap()
}

/// A file of exactly these bytes, which is what every end of an unchanged file
/// reads.
fn present(bytes: &[u8]) -> BlobRead {
    BlobRead::Present {
        bytes: bytes.to_vec(),
        size: bytes.len() as u64,
    }
}

/// A file of `size` bytes that was past the limit and therefore never read.
fn too_large(size: u64) -> BlobRead {
    BlobRead::TooLarge { size }
}

#[test]
fn each_end_reads_the_bytes_it_holds() {
    let repository = Repo::new();
    let committed: &[u8] = b"committed\n";
    let working: &[u8] = b"working\n";
    repository.write("pic.png", committed);
    repository.commit("initial", &["pic.png"]);
    repository.write("pic.png", working);

    // The working tree holds what is on disk, the commit what was committed,
    // and the index what was staged — nothing yet, so the committed bytes.
    assert_eq!(
        blob(&repository.path, &DiffEnd::Worktree, "pic.png"),
        present(working)
    );
    assert_eq!(
        blob(&repository.path, &repository.head_end(), "pic.png"),
        present(committed)
    );
    assert_eq!(
        blob(&repository.path, &DiffEnd::Index, "pic.png"),
        present(committed)
    );

    repository.git(&["add", "--", "pic.png"]);
    assert_eq!(
        blob(&repository.path, &DiffEnd::Index, "pic.png"),
        present(working)
    );

    // A stash entry is a tree of its own, holding the working tree as it was
    // pushed; the working tree itself is back at the commit afterwards.
    repository.write("pic.png", b"stashed\n");
    repository.git(&["stash", "push", "-m", "work in progress"]);
    assert_eq!(
        blob(&repository.path, &DiffEnd::Stash(0), "pic.png"),
        present(b"stashed\n")
    );
    assert_eq!(
        blob(&repository.path, &DiffEnd::Worktree, "pic.png"),
        present(committed)
    );

    // The tree a root commit is compared against holds nothing at all.
    assert_eq!(
        blob(&repository.path, &DiffEnd::EmptyTree, "pic.png"),
        BlobRead::Missing
    );
}

#[test]
fn a_renamed_path_is_read_on_the_end_that_holds_it() {
    let repository = Repo::new();
    let before: &[u8] = b"before the rename\n";
    repository.write("old.png", before);
    let head = repository.commit("initial", &["old.png"]);
    let head = DiffEnd::Commit(head);
    repository.git(&["mv", "old.png", "new.png"]);

    // The commit still holds the file under the name it had, and nothing under
    // the name the working tree gave it.
    assert_eq!(blob(&repository.path, &head, "old.png"), present(before));
    assert_eq!(blob(&repository.path, &head, "new.png"), BlobRead::Missing);
    // The working tree is the other way round, the rename being staged.
    assert_eq!(
        blob(&repository.path, &DiffEnd::Worktree, "new.png"),
        present(before)
    );
    assert_eq!(
        blob(&repository.path, &DiffEnd::Worktree, "old.png"),
        BlobRead::Missing
    );
    assert_eq!(
        blob(&repository.path, &DiffEnd::Index, "new.png"),
        present(before)
    );
    assert_eq!(
        blob(&repository.path, &DiffEnd::Index, "old.png"),
        BlobRead::Missing
    );
}

#[test]
fn a_file_past_the_limit_is_reported_rather_than_read() {
    let repository = Repo::new();
    let hundred: Vec<u8> = (0..100u8).collect();
    repository.write("pic.png", &hundred);
    let head = repository.commit("hundred bytes", &["pic.png"]);
    let ends = [DiffEnd::Worktree, DiffEnd::Index, DiffEnd::Commit(head)];

    for end in &ends {
        for limit in [0, 16, 99] {
            assert_eq!(
                read(&repository.path, end, &GitPath::from("pic.png"), limit).unwrap(),
                too_large(100),
                "{end:?} at {limit}"
            );
        }
        // A limit as large as the file reads all of it, byte for byte.
        assert_eq!(
            read(&repository.path, end, &GitPath::from("pic.png"), 100).unwrap(),
            present(&hundred),
            "{end:?}"
        );
    }

    // An empty file is within any limit, a limit of zero included.
    repository.write("empty.png", b"");
    assert_eq!(
        read(
            &repository.path,
            &DiffEnd::Worktree,
            &GitPath::from("empty.png"),
            0
        )
        .unwrap(),
        present(b"")
    );
}

#[test]
fn a_file_past_the_limit_of_the_module_is_reported_whatever_limit_is_named() {
    let repository = Repo::new();
    // A file of that size without writing it to disk, and nothing of it read:
    // the size alone answers.
    let size = MAX_BLOB_BYTES as u64 + 1;
    let file = fs::File::create(repository.path.join("huge.png")).unwrap();
    file.set_len(size).unwrap();
    drop(file);

    for limit in [MAX_BLOB_BYTES, usize::MAX] {
        assert_eq!(
            read(
                &repository.path,
                &DiffEnd::Worktree,
                &GitPath::from("huge.png"),
                limit
            )
            .unwrap(),
            too_large(size)
        );
    }
}

#[test]
fn a_path_no_end_holds_is_missing() {
    let repository = Repo::new();
    repository.write("pic.png", b"one\n");
    let head = repository.commit("initial", &["pic.png"]);

    for end in [
        DiffEnd::EmptyTree,
        DiffEnd::Commit(head),
        DiffEnd::Index,
        DiffEnd::Worktree,
    ] {
        assert_eq!(
            blob(&repository.path, &end, "absent.png"),
            BlobRead::Missing,
            "{end:?}"
        );
        // A path below one that does not exist is just as absent.
        assert_eq!(
            blob(&repository.path, &end, "absent/pic.png"),
            BlobRead::Missing,
            "{end:?}"
        );
    }
}

#[test]
fn a_directory_is_missing_on_every_end() {
    let repository = Repo::new();
    repository.write("nested/pic.png", b"one\n");
    let head = repository.commit("initial", &["nested/pic.png"]);

    // Git lists what lies below a directory for a pathspec naming the
    // directory, so the name has to be matched and not merely the pathspec.
    for end in [
        DiffEnd::EmptyTree,
        DiffEnd::Commit(head.clone()),
        DiffEnd::Index,
        DiffEnd::Worktree,
    ] {
        assert_eq!(
            blob(&repository.path, &end, "nested"),
            BlobRead::Missing,
            "{end:?}"
        );
    }
    // The file below it reads as itself on every end that holds it.
    for end in [DiffEnd::Commit(head), DiffEnd::Index, DiffEnd::Worktree] {
        assert_eq!(
            blob(&repository.path, &end, "nested/pic.png"),
            present(b"one\n"),
            "{end:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_symlink_is_missing_on_every_end() {
    let repository = Repo::new();
    let contents: &[u8] = b"the file behind the link\n";
    repository.write("pic.png", contents);
    std::os::unix::fs::symlink("pic.png", repository.path.join("link.png")).unwrap();
    let head = repository.commit("with a link", &["pic.png", "link.png"]);

    // The blob of a symlink holds the path it names, which is nothing an image
    // view could decode, so the link is not followed to the file behind it.
    for end in [DiffEnd::Commit(head), DiffEnd::Index, DiffEnd::Worktree] {
        assert_eq!(
            blob(&repository.path, &end, "link.png"),
            BlobRead::Missing,
            "{end:?}"
        );
        assert_eq!(
            blob(&repository.path, &end, "pic.png"),
            present(contents),
            "{end:?}"
        );
    }
}

#[test]
fn a_path_outside_the_worktree_is_refused() {
    let repository = Repo::new();
    repository.write("pic.png", b"one\n");
    repository.commit("initial", &["pic.png"]);
    let outside = repository.path.parent().unwrap().join("outside.png");
    fs::write(&outside, b"outside\n").unwrap();

    // The working tree is read from the file system, so a path that would leave
    // the worktree is refused before anything is opened.
    for path in [
        "../outside.png",
        "nested/../../outside.png",
        outside.to_str().unwrap(),
    ] {
        let failure = read(
            &repository.path,
            &DiffEnd::Worktree,
            &GitPath::from(path),
            MAX_BLOB_BYTES,
        )
        .unwrap_err();
        assert!(
            failure.stderr.contains("worktree"),
            "{path}: {}",
            failure.stderr
        );
        assert!(
            failure.command.contains("read "),
            "{path}: {}",
            failure.command
        );
    }

    // Every other end is resolved by Git inside the repository, which reports
    // such a path itself instead of reading anything.
    for end in [DiffEnd::Index, repository.head_end()] {
        assert!(
            read(
                &repository.path,
                &end,
                &GitPath::from("../outside.png"),
                MAX_BLOB_BYTES
            )
            .is_err(),
            "{end:?}"
        );
    }
}

#[test]
fn a_file_whose_name_looks_like_something_else_is_read_on_every_end() {
    let repository = Repo::new();
    let files: [(&str, &[u8]); 3] = [
        ("-x.png", b"leading dash\n"),
        ("a[b].png", b"star\n"),
        ("ab.png", b"no star\n"),
    ];
    for (name, contents) in files {
        repository.write(name, contents);
    }
    // `git add` is given each name behind a `--`, which is also how the module
    // hands a path to Git: `a[b].png` as a pattern would have staged `ab.png`.
    let head = repository.commit("odd names", &["-x.png", "a[b].png", "ab.png"]);

    for (name, contents) in files {
        for end in [
            DiffEnd::Commit(head.clone()),
            DiffEnd::Index,
            DiffEnd::Worktree,
        ] {
            assert_eq!(
                blob(&repository.path, &end, name),
                present(contents),
                "{name} on {end:?}"
            );
        }
    }

    // A change staged under such a name reaches the right file and leaves the
    // one the pattern would have matched alone.
    repository.write("a[b].png", b"star!\n");
    repository.git(&["add", "--", ":(literal)a[b].png"]);
    assert_eq!(
        blob(&repository.path, &DiffEnd::Index, "a[b].png"),
        present(b"star!\n")
    );
    assert_eq!(
        blob(&repository.path, &DiffEnd::Index, "ab.png"),
        present(b"no star\n")
    );
    assert_eq!(
        blob(&repository.path, &DiffEnd::Commit(head), "a[b].png"),
        present(b"star\n")
    );
}

#[test]
fn a_conflicted_path_reads_the_lowest_stage_of_the_index() {
    let repository = Repo::new();
    repository.write("keep.txt", b"keep\n");
    repository.commit("base", &["keep.txt"]);
    repository.git(&["checkout", "--quiet", "-b", "side"]);
    repository.write("pic.png", b"theirs\n");
    repository.commit("theirs", &["pic.png"]);
    repository.git(&["checkout", "--quiet", "main"]);
    repository.write("pic.png", b"ours\n");
    repository.commit("ours", &["pic.png"]);

    // Both branches added the file, so the merge has no base version of it:
    // Git records this side as stage 2 and the other as stage 3, and lists the
    // path once per stage.
    let merge = repository.attempt(&["merge", "--no-edit", "side"]);
    assert!(
        !merge.status.success(),
        "the merge should conflict: {}",
        String::from_utf8_lossy(&merge.stdout)
    );
    let stages = String::from_utf8_lossy(&repository.git_bytes(&[
        "ls-files",
        "-z",
        "-s",
        "--",
        ":(literal)pic.png",
    ]))
    .replace('\0', "\n");
    assert_eq!(stages.matches("pic.png").count(), 2, "{stages}");
    assert!(stages.contains(" 2\tpic.png"), "{stages}");
    assert!(stages.contains(" 3\tpic.png"), "{stages}");

    // The lowest stage there is wins, which without a base version is this
    // side's file; the working tree holds what Git merged, markers included.
    assert_eq!(
        blob(&repository.path, &DiffEnd::Index, "pic.png"),
        present(b"ours\n")
    );
    let merged = blob(&repository.path, &DiffEnd::Worktree, "pic.png");
    let BlobRead::Present { bytes, size } = &merged else {
        panic!("expected the merged file, got {merged:?}")
    };
    assert!(
        bytes.starts_with(b"<<<<<<<"),
        "{}",
        String::from_utf8_lossy(bytes)
    );
    assert_eq!(*size, bytes.len() as u64);
}
