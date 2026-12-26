//! The first write boundary of the desktop client: staging and unstaging whole
//! files, untracking a file while keeping it on disk, adding rules to
//! `.gitignore`, and the status options the client toggles. [`write`] is the one
//! entry point the client calls; [`status_with`] reads the working tree the way
//! the client asks.
//!
//! Every path is checked before anything runs ([`check_paths`]): not empty, no
//! NUL byte, not absolute (no leading `/` or `\`, no Windows drive prefix), no
//! `..` component, and no leading `:`, which Git reads as pathspec magic. One
//! bad path refuses the whole request, and a request without any path is refused
//! too, so Git never runs half a request or a request that would do nothing.
//!
//! Paths reach Git as the raw bytes it reported itself, NUL-separated on stdin,
//! never as a shell string: `git --literal-pathspecs <command>
//! --pathspec-from-file=- --pathspec-file-nul`. The global option keeps `*`,
//! `?`, `[` and `]` of a file name literal, so staging `a[b].txt` never touches
//! `ab.txt`. Unstaging resets the index entries to `HEAD`, or removes them from
//! the index while `HEAD` is unborn because there is no tree to reset to.
//! `.gitignore` is the one file this module writes itself; a rule that names a
//! file escapes every character Git would read as a pattern, and the location of
//! that file never comes from a path's display string.
//!
//! `--pathspec-from-file` needs Git 2.25 or newer.

use std::{collections::HashSet, ffi::OsString, fs, io::ErrorKind, path::Path};

use pitui_core::{GitPath, WorkingTreeChange};

use crate::{GitFailure, display_command, parser};

use super::{line, optional, run, run_git};

/// The command the path pre-check refuses on behalf of: the pathspec never
/// reaches Git, so the display names the shape of the command alone.
const PATHSPEC_COMMAND: &str =
    "git --literal-pathspecs <command> --pathspec-from-file=- --pathspec-file-nul";

/// What a working-tree listing shows beyond the changes to tracked files.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StatusOptions {
    /// How much of the untracked files is listed.
    pub untracked: UntrackedMode,
    /// Ignored files are listed as `!!` entries. Git lists ignored files only
    /// together with untracked ones, so this with [`UntrackedMode::None`] is
    /// refused before Git runs.
    pub ignored: bool,
}

impl Default for StatusOptions {
    fn default() -> Self {
        Self {
            untracked: UntrackedMode::All,
            ignored: false,
        }
    }
}

/// The `--untracked-files` modes Git offers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UntrackedMode {
    /// Every untracked file, also the ones inside untracked directories.
    All,
    /// One entry per untracked file and directory.
    Normal,
    /// No untracked files at all.
    None,
}

impl UntrackedMode {
    /// The `--untracked-files=` value that asks for this mode.
    fn flag(self) -> &'static str {
        match self {
            Self::All => "--untracked-files=all",
            Self::Normal => "--untracked-files=normal",
            Self::None => "--untracked-files=no",
        }
    }
}

/// Lists the working-tree changes of the worktree at `root` the way `options`
/// asks. [`status`](super::status) is this with the default options; both read
/// on the same boundary.
pub fn status_with(
    root: &Path,
    options: &StatusOptions,
) -> Result<Vec<WorkingTreeChange>, GitFailure> {
    if options.ignored && options.untracked == UntrackedMode::None {
        return Err(GitFailure::new(
            "git status --porcelain=v1 -z --untracked-files=<mode>",
            "Ignored files can only be listed together with untracked files; no Git command was run",
        ));
    }
    let mut args = vec![
        // `--no-optional-locks` keeps Git from refreshing the index while
        // reading it, so a read never writes to the repository it watches.
        OsString::from("--no-optional-locks"),
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("-z"),
        OsString::from(options.untracked.flag()),
    ];
    if options.ignored {
        // `matching` lists the files and directories an ignore rule names, not
        // everything below an ignored directory.
        args.push(OsString::from("--ignored=matching"));
    }
    let output = run(root, args)?;
    Ok(parser::parse_worktree_changes(&output.stdout))
}

/// One rule to add to `.gitignore`; [`ignore_rule`] is the line it becomes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IgnoreRule {
    /// A single file by its path; every pattern character in the name is
    /// escaped, so the rule matches that file and nothing else.
    File(GitPath),
    /// A directory and everything below it, written with a trailing `/`.
    Directory(GitPath),
    /// Text the user typed, kept as the pattern it is.
    Pattern(String),
}

/// What the client asks for; [`write`] runs exactly one of these.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WriteRequest {
    /// Stage the whole files: additions, modifications and deletions alike.
    Stage(Vec<GitPath>),
    /// Take the whole files back out of the index; the working tree stays.
    Unstage(Vec<GitPath>),
    /// Remove the files from the index and keep them on disk.
    Untrack(Vec<GitPath>),
    /// Append rules to `.gitignore`, each once.
    Ignore(Vec<IgnoreRule>),
}

/// What [`write`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriteReport {
    /// The request that ran, as it was given.
    pub request: WriteRequest,
    /// Paths the request named, or rules appended to `.gitignore`.
    pub paths: usize,
    /// A sentence for a notice, for example `Staged 3 paths`.
    pub message: String,
}

/// Runs one write request against the worktree at `root` and reports what it
/// did.
///
/// Every path of the request passes [`check_paths`] first; one bad path refuses
/// the whole request before Git runs, and so does a request without any path.
/// Git then receives the paths as NUL-separated raw bytes on stdin, under
/// `--literal-pathspecs`, so no file name can act as a pattern or an option.
/// A failure reports the Git command that ran and what it said.
pub fn write(root: &Path, request: &WriteRequest) -> Result<WriteReport, GitFailure> {
    match request {
        WriteRequest::Stage(paths) => stage(root, paths),
        WriteRequest::Unstage(paths) => unstage(root, paths),
        WriteRequest::Untrack(paths) => untrack(root, paths),
        WriteRequest::Ignore(rules) => ignore(root, rules),
    }
}

/// Refuses every path that must not reach Git: an empty one, one with a NUL
/// byte, an absolute one (a leading `/` or `\`, or a Windows drive prefix such
/// as `C:`), one with a `..` component, and one starting with `:`, which Git
/// reads as pathspec magic. Windows spellings are refused on every platform, so
/// a request is judged the same wherever it was built. The first bad path fails
/// the whole check; an empty list has nothing to refuse, which is left to the
/// request it belongs to.
pub fn check_paths(paths: &[GitPath]) -> Result<(), GitFailure> {
    refuse_paths(PATHSPEC_COMMAND, paths)
}

/// The line [`write`] appends to `.gitignore` for `rule`: a file or directory
/// path with every pattern character escaped ([`escape_ignore_literal`]), a
/// directory with a trailing `/`, or the user's pattern with only its edges
/// escaped. This is text in a file, so a path's display string is fine here.
pub fn ignore_rule(rule: &IgnoreRule) -> String {
    match rule {
        IgnoreRule::File(path) => escape_ignore_literal(path.as_str()),
        IgnoreRule::Directory(path) => {
            format!(
                "{}/",
                escape_ignore_literal(path.as_str()).trim_end_matches('/')
            )
        }
        IgnoreRule::Pattern(pattern) => escape(pattern, false),
    }
}

/// Escapes `text` so `.gitignore` matches it as one literal path: a leading
/// `#` or `!` would be a comment or a negation, `\` escapes, `*`, `?`, `[` and
/// `]` are glob metacharacters, and trailing spaces are not part of a pattern.
pub fn escape_ignore_literal(text: &str) -> String {
    escape(text, true)
}

/// A common ignore rule the client offers in a menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IgnoreTemplate {
    /// The exact text [`ignore_rule`] writes for [`IgnoreRule::Pattern`].
    pub pattern: &'static str,
    /// What the rule is for, as the menu shows it.
    pub label: &'static str,
}

/// Rules most repositories want, each one meant for [`IgnoreRule::Pattern`].
pub const IGNORE_TEMPLATES: &[IgnoreTemplate] = &[
    IgnoreTemplate {
        pattern: ".DS_Store",
        label: "macOS Finder metadata",
    },
    IgnoreTemplate {
        pattern: "Thumbs.db",
        label: "Windows thumbnail cache",
    },
    IgnoreTemplate {
        pattern: "*.log",
        label: "Log files",
    },
    IgnoreTemplate {
        pattern: "*.swp",
        label: "Vim swap files",
    },
    IgnoreTemplate {
        pattern: "node_modules/",
        label: "Node.js dependencies",
    },
    IgnoreTemplate {
        pattern: "target/",
        label: "Rust build output",
    },
    IgnoreTemplate {
        pattern: "build/",
        label: "Build output",
    },
    IgnoreTemplate {
        pattern: "dist/",
        label: "Distribution output",
    },
    IgnoreTemplate {
        pattern: "__pycache__/",
        label: "Python bytecode",
    },
    IgnoreTemplate {
        pattern: ".idea/",
        label: "JetBrains IDE settings",
    },
];

fn stage(root: &Path, paths: &[GitPath]) -> Result<WriteReport, GitFailure> {
    // `--all` stages a deletion of a listed file as well as its content, so
    // the whole file is staged whatever changed.
    let args = pathspec_args("add", &["--all"]);
    let input = pathspec_input(&display_command(&args), paths)?;
    run_git(root, args, &[0], &input)?;
    Ok(path_report(
        WriteRequest::Stage(paths.to_vec()),
        paths.len(),
        "Staged",
    ))
}

fn unstage(root: &Path, paths: &[GitPath]) -> Result<WriteReport, GitFailure> {
    let mut args = pathspec_args("reset", &["-q", "HEAD"]);
    let input = pathspec_input(&display_command(&args), paths)?;
    // An unborn `HEAD` names no tree to reset the index entries to; removing
    // them from the index reaches the same state for a file on disk.
    if optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?.is_none() {
        args = pathspec_args("rm", &["--cached", "-q"]);
    }
    run_git(root, args, &[0], &input)?;
    Ok(path_report(
        WriteRequest::Unstage(paths.to_vec()),
        paths.len(),
        "Unstaged",
    ))
}

fn untrack(root: &Path, paths: &[GitPath]) -> Result<WriteReport, GitFailure> {
    // `--cached` takes the file out of the index alone; Git refuses a file
    // whose staged content is in neither `HEAD` nor the working tree, which
    // keeps the one copy of that content from being dropped.
    let args = pathspec_args("rm", &["--cached", "-q"]);
    let input = pathspec_input(&display_command(&args), paths)?;
    run_git(root, args, &[0], &input)?;
    Ok(path_report(
        WriteRequest::Untrack(paths.to_vec()),
        paths.len(),
        "Untracked",
    ))
}

/// Appends the rules `.gitignore` does not hold yet, each on a line of its own,
/// and leaves the file alone when it holds them all.
fn ignore(root: &Path, rules: &[IgnoreRule]) -> Result<WriteReport, GitFailure> {
    let shown = "write .gitignore";
    if rules.is_empty() {
        return Err(GitFailure::new(
            shown,
            "No rule was selected for ignoring; nothing was written",
        ));
    }
    // The path of a rule is judged like any path the client hands over, even
    // though it ends up as text in a file rather than in a pathspec.
    let paths: Vec<GitPath> = rules
        .iter()
        .filter_map(|rule| match rule {
            IgnoreRule::File(path) | IgnoreRule::Directory(path) => Some(path.clone()),
            IgnoreRule::Pattern(_) => None,
        })
        .collect();
    refuse_paths(shown, &paths)?;
    // Nothing is written into a directory that is not a worktree.
    if line(&run(root, ["rev-parse", "--is-inside-work-tree"])?.stdout) != "true" {
        return Err(GitFailure::new(
            shown,
            "The directory is not a Git worktree; nothing was written",
        ));
    }
    let file = root.join(".gitignore");
    let existing = read_gitignore(&file, shown)?;
    let appended = appended_rules(&existing, rules);
    if !appended.is_empty() {
        fs::write(&file, merged_content(&existing, &appended))
            .map_err(|error| GitFailure::new(shown, error.to_string()))?;
    }
    Ok(WriteReport {
        message: ignore_message(rules.len(), &appended),
        paths: appended.len(),
        request: WriteRequest::Ignore(rules.to_vec()),
    })
}

/// The arguments of a pathspec command: literal pathspecs, the subcommand with
/// its own flags, and the pathspecs read from stdin as NUL-separated bytes.
pub(super) fn pathspec_args(command: &str, flags: &[&str]) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--literal-pathspecs"),
        OsString::from(command),
    ];
    args.extend(flags.iter().map(OsString::from));
    args.extend([
        OsString::from("--pathspec-from-file=-"),
        OsString::from("--pathspec-file-nul"),
    ]);
    args
}

/// The pre-check, then the raw bytes of `paths` for Git to read as pathspecs:
/// one NUL-terminated entry each, exactly as Git reported them.
pub(super) fn pathspec_input(command: &str, paths: &[GitPath]) -> Result<Vec<u8>, GitFailure> {
    if paths.is_empty() {
        return Err(GitFailure::new(
            command,
            "No path was selected; no Git command was run",
        ));
    }
    refuse_paths(command, paths)?;
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    Ok(input)
}

fn refuse_paths(command: &str, paths: &[GitPath]) -> Result<(), GitFailure> {
    for path in paths {
        if let Some(reason) = refusal(path.as_bytes()) {
            return Err(GitFailure::new(
                command,
                format!("{:?} {reason}; no Git command was run", path.as_str()),
            ));
        }
    }
    Ok(())
}

/// Why `bytes` cannot be a pathspec, or `None` when they can. Judged by bytes
/// so a display string can never hide a character.
fn refusal(bytes: &[u8]) -> Option<&'static str> {
    if bytes.is_empty() {
        return Some("is an empty path");
    }
    if bytes.contains(&0) {
        return Some("contains a NUL byte");
    }
    if matches!(bytes[0], b'/' | b'\\') {
        return Some("is an absolute path");
    }
    if bytes[0] == b':' {
        return Some("starts with `:`, which Git reads as pathspec magic");
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some("is an absolute Windows path");
    }
    if bytes
        .split(|byte| *byte == b'/' || *byte == b'\\')
        .any(|component| component == b"..")
    {
        return Some("contains a `..` component");
    }
    None
}

/// The content of `.gitignore` as it is, or empty when there is none yet.
fn read_gitignore(file: &Path, shown: &str) -> Result<Vec<u8>, GitFailure> {
    match fs::read(file) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(GitFailure::new(shown, error.to_string())),
    }
}

/// The rules of `rules` that `.gitignore` does not hold as an exact line yet,
/// in request order and each once. A carriage return before the newline is not
/// part of the line, as Git reads it.
fn appended_rules(existing: &[u8], rules: &[IgnoreRule]) -> Vec<String> {
    let present: HashSet<&[u8]> = existing
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .collect();
    let mut appended: Vec<String> = Vec::new();
    for rule in rules {
        let line = ignore_rule(rule);
        if present.contains(line.as_bytes()) || appended.contains(&line) {
            continue;
        }
        appended.push(line);
    }
    appended
}

/// The new content of `.gitignore`: the existing bytes, a newline when they do
/// not end with one and a rule follows, then each appended rule on a line of
/// its own. Nothing to append leaves the content as it is.
fn merged_content(existing: &[u8], appended: &[String]) -> Vec<u8> {
    let mut content = existing.to_vec();
    if !appended.is_empty() && !content.is_empty() && !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    for line in appended {
        content.extend_from_slice(line.as_bytes());
        content.push(b'\n');
    }
    content
}

fn ignore_message(requested: usize, appended: &[String]) -> String {
    let written = appended.len();
    if written == 0 {
        return format!(
            "{requested} rule{} already in .gitignore; nothing was written",
            plural(requested)
        );
    }
    let already = requested - written;
    if already > 0 {
        return format!(
            "Ignoring {written} of {requested} rules in .gitignore; {already} rule{} already there",
            plural(already)
        );
    }
    format!("Ignoring {written} rule{} in .gitignore", plural(written))
}

fn path_report(request: WriteRequest, paths: usize, verb: &str) -> WriteReport {
    WriteReport {
        message: format!("{verb} {paths} path{}", plural(paths)),
        paths,
        request,
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// Escapes the edges of `text` so a `.gitignore` line keeps its meaning: a
/// leading `#` or `!` and trailing spaces. With `literal` set, every character
/// Git would read as a pattern is escaped as well.
fn escape(text: &str, literal: bool) -> String {
    // Where the trailing spaces start, which is past the end when there are none.
    let trailing_from = text.trim_end_matches(' ').len();
    let mut escaped = String::with_capacity(text.len());
    for (index, character) in text.char_indices() {
        let leading_sign = index == 0 && matches!(character, '#' | '!');
        let metacharacter = literal && matches!(character, '\\' | '*' | '?' | '[' | ']');
        let trailing_space = character == ' ' && index >= trailing_from;
        if leading_sign || metacharacter || trailing_space {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> GitPath {
        GitPath::from(text)
    }

    #[test]
    fn check_paths_refuses_what_must_not_reach_git() {
        for invalid in [
            "",
            "/abs.txt",
            "\\rooted.txt",
            "\\\\server\\share\\file.txt",
            "C:\\x.txt",
            "C:/x.txt",
            "D:x.txt",
            "a/../b.txt",
            "../a.txt",
            "a\\..\\b.txt",
            ":x.txt",
            ":(glob)*.txt",
        ] {
            let failure = check_paths(&[path(invalid)]).unwrap_err();
            assert!(
                failure.stderr.ends_with("no Git command was run"),
                "{invalid:?}: {}",
                failure.stderr
            );
            assert_eq!(failure.command, PATHSPEC_COMMAND);
        }

        let nul = GitPath::from_bytes(b"a\0b.txt".to_vec());
        assert!(check_paths(&[nul]).is_err());

        // One bad path fails the whole list, and an empty list has nothing to
        // refuse.
        assert!(check_paths(&[path("fine.txt"), path("../bad.txt")]).is_err());
        assert!(check_paths(&[]).is_ok());
    }

    #[test]
    fn check_paths_names_the_bad_path() {
        let failure = check_paths(&[path("fine.txt"), path("../bad.txt")]).unwrap_err();
        assert!(
            failure
                .stderr
                .starts_with("\"../bad.txt\" contains a `..` component"),
            "{}",
            failure.stderr
        );
        assert!(!failure.stderr.contains("fine.txt"));
    }

    #[test]
    fn check_paths_accepts_names_git_must_read_literally() {
        check_paths(&[
            path("with space.txt"),
            path("#hash.txt"),
            path("!bang.txt"),
            path("*star*.txt"),
            path("[br]acket.txt"),
            path("-dash.txt"),
            path("sub/dir/file.txt"),
            path("build/"),
        ])
        .unwrap();
    }

    #[test]
    fn escape_ignore_literal_escapes_every_pattern_character() {
        assert_eq!(escape_ignore_literal("plain.txt"), "plain.txt");
        assert_eq!(escape_ignore_literal("with space.txt"), "with space.txt");
        assert_eq!(
            escape_ignore_literal("sub/dir/file.txt"),
            "sub/dir/file.txt"
        );
        assert_eq!(escape_ignore_literal("#hash.txt"), "\\#hash.txt");
        assert_eq!(escape_ignore_literal("!bang.txt"), "\\!bang.txt");
        // Only the first character of a line is a comment or a negation.
        assert_eq!(escape_ignore_literal("a#b!c.txt"), "a#b!c.txt");
        assert_eq!(escape_ignore_literal("*star*.txt"), "\\*star\\*.txt");
        assert_eq!(escape_ignore_literal("a?b.txt"), "a\\?b.txt");
        assert_eq!(escape_ignore_literal("[br]acket.txt"), "\\[br\\]acket.txt");
        assert_eq!(escape_ignore_literal("back\\slash"), "back\\\\slash");
        assert_eq!(escape_ignore_literal("trailing  "), "trailing\\ \\ ");
        assert_eq!(escape_ignore_literal(" spaced out "), " spaced out\\ ");
        assert_eq!(escape_ignore_literal(""), "");
    }

    #[test]
    fn ignore_rule_writes_each_kind_of_rule() {
        assert_eq!(
            ignore_rule(&IgnoreRule::File(path("#hash.txt"))),
            "\\#hash.txt"
        );
        assert_eq!(
            ignore_rule(&IgnoreRule::File(path("*star*.txt"))),
            "\\*star\\*.txt"
        );
        assert_eq!(
            ignore_rule(&IgnoreRule::Directory(path("node_modules"))),
            "node_modules/"
        );
        // Git never reports a directory with a trailing slash; a second one is
        // not written either way.
        assert_eq!(
            ignore_rule(&IgnoreRule::Directory(path("build/"))),
            "build/"
        );
        assert_eq!(
            ignore_rule(&IgnoreRule::Directory(path("#build"))),
            "\\#build/"
        );
        assert_eq!(ignore_rule(&IgnoreRule::Pattern("*.log".into())), "*.log");
        assert_eq!(
            ignore_rule(&IgnoreRule::Pattern("a?b*[].log".into())),
            "a?b*[].log"
        );
        assert_eq!(
            ignore_rule(&IgnoreRule::Pattern("!keep.log".into())),
            "\\!keep.log"
        );
        assert_eq!(
            ignore_rule(&IgnoreRule::Pattern("# notes".into())),
            "\\# notes"
        );
        assert_eq!(
            ignore_rule(&IgnoreRule::Pattern("build  ".into())),
            "build\\ \\ "
        );
    }

    #[test]
    fn ignore_templates_are_rules_that_write_exactly_their_pattern() {
        assert_eq!(IGNORE_TEMPLATES.len(), 10);
        let mut seen = HashSet::new();
        for template in IGNORE_TEMPLATES {
            assert!(!template.pattern.is_empty());
            assert!(!template.pattern.contains('\n'));
            assert!(!template.label.is_empty());
            assert!(seen.insert(template.pattern), "{}", template.pattern);
            assert_eq!(
                ignore_rule(&IgnoreRule::Pattern(template.pattern.to_string())),
                template.pattern
            );
        }
    }

    #[test]
    fn status_options_default_to_every_untracked_file_and_no_ignored_ones() {
        assert_eq!(
            StatusOptions::default(),
            StatusOptions {
                untracked: UntrackedMode::All,
                ignored: false
            }
        );
        assert_eq!(UntrackedMode::All.flag(), "--untracked-files=all");
        assert_eq!(UntrackedMode::Normal.flag(), "--untracked-files=normal");
        assert_eq!(UntrackedMode::None.flag(), "--untracked-files=no");
    }

    #[test]
    fn status_with_refuses_ignored_files_without_untracked_ones_before_git_runs() {
        let options = StatusOptions {
            untracked: UntrackedMode::None,
            ignored: true,
        };
        let failure = status_with(Path::new("."), &options).unwrap_err();
        assert_eq!(
            failure.stderr,
            "Ignored files can only be listed together with untracked files; no Git command was run"
        );
    }

    #[test]
    fn pathspec_args_put_literal_pathspecs_before_the_subcommand_and_stdin_after() {
        assert_eq!(
            pathspec_args("add", &["--all"]),
            [
                "--literal-pathspecs",
                "add",
                "--all",
                "--pathspec-from-file=-",
                "--pathspec-file-nul"
            ]
            .map(OsString::from)
        );
    }

    #[test]
    fn pathspec_input_is_nul_terminated_raw_bytes_after_the_pre_check() {
        let input = pathspec_input(
            PATHSPEC_COMMAND,
            &[path("a b.txt"), GitPath::from_bytes(b"c\xe9.txt".to_vec())],
        )
        .unwrap();
        assert_eq!(input, b"a b.txt\0c\xe9.txt\0");

        let failure = pathspec_input(PATHSPEC_COMMAND, &[]).unwrap_err();
        assert!(failure.stderr.contains("No path was selected"));
        assert!(pathspec_input(PATHSPEC_COMMAND, &[path("../b.txt")]).is_err());
    }

    #[test]
    fn appended_rules_skip_what_is_there_and_repeat_nothing() {
        let existing = b"*.log\nnode_modules/\r\n# notes";
        let rules = [
            IgnoreRule::Pattern("*.log".into()),
            IgnoreRule::Directory(path("node_modules")),
            IgnoreRule::Directory(path("build")),
            IgnoreRule::Directory(path("build")),
            IgnoreRule::File(path("x.log")),
        ];
        assert_eq!(appended_rules(existing, &rules), ["build/", "x.log"]);
        assert_eq!(
            appended_rules(existing, &[IgnoreRule::Pattern("*.log".into())]),
            Vec::<String>::new()
        );
        assert_eq!(
            appended_rules(b"", &rules),
            ["*.log", "node_modules/", "build/", "x.log"]
        );
    }

    #[test]
    fn merged_content_ends_the_old_file_with_a_newline_before_the_rules() {
        assert_eq!(
            merged_content(b"*.log", &["build/".into(), "x.log".into()]),
            b"*.log\nbuild/\nx.log\n"
        );
        assert_eq!(
            merged_content(b"*.log\n", &["build/".into()]),
            b"*.log\nbuild/\n"
        );
        assert_eq!(merged_content(b"", &["build/".into()]), b"build/\n");
        assert_eq!(merged_content(b"*.log", &[]), b"*.log");
    }

    #[test]
    fn messages_count_paths_and_rules() {
        assert_eq!(
            path_report(WriteRequest::Stage(vec![path("a.txt")]), 1, "Staged").message,
            "Staged 1 path"
        );
        assert_eq!(
            path_report(WriteRequest::Unstage(Vec::new()), 3, "Unstaged").message,
            "Unstaged 3 paths"
        );
        assert_eq!(
            ignore_message(2, &["a".into(), "b".into()]),
            "Ignoring 2 rules in .gitignore"
        );
        assert_eq!(
            ignore_message(1, &["a".into()]),
            "Ignoring 1 rule in .gitignore"
        );
        assert_eq!(
            ignore_message(3, &["a".into(), "b".into()]),
            "Ignoring 2 of 3 rules in .gitignore; 1 rule already there"
        );
        assert_eq!(
            ignore_message(4, &["a".into(), "b".into()]),
            "Ignoring 2 of 4 rules in .gitignore; 2 rules already there"
        );
        assert_eq!(
            ignore_message(1, &[]),
            "1 rule already in .gitignore; nothing was written"
        );
        assert_eq!(
            ignore_message(2, &[]),
            "2 rules already in .gitignore; nothing was written"
        );
    }
}
