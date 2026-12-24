//! Commit search: [`search`] lists the commits that match the text the user
//! typed — in the message, in the author line, in the object id itself, in the
//! paths a commit changed, or in its patch.
//!
//! One search is one `git log`, with the read-only calls that resolve an object
//! id in front of it when the query names one. Nothing is written, nothing is
//! fetched and the working tree is not touched: these are the calls
//! [`super::history`] makes, with the same scrubbed environment, the same byte
//! cap and the same `-z` record parsing.
//!
//! Every field is plain text and never a revision, a range or a pathspec of its
//! own. The message and the author are matched as fixed strings, the patch text
//! is escaped into the regular expression `-G` wants, the path into the glob a
//! pathspec wants, and an object id is resolved to complete ids before Git sees
//! it as a starting point. Text that would be Git syntax therefore searches for
//! itself: `a[b].txt` finds the file of that name and `HEAD~2` finds nothing,
//! because neither can name a commit the search did not ask for.
//!
//! The fields combine with AND, and every text field ignores case, the way a
//! search box is expected to. Hits come back newest first — Git's own order for
//! a walk, commit date descending for the handful of commits an object id
//! names — and [`SearchOutcome::truncated`] says whether the limit cut into
//! them.

use std::{ffi::OsString, fmt, path::Path};

use crate::GitFailure;

use super::{full_oid, is_full_oid, lossy, optional, run, run_git};

/// How many hits one search reports at the very most. A search that asks for
/// more is refused before Git runs.
pub const MAX_HITS: usize = 1000;

/// How short an object id prefix may be. Git resolves a shorter one, but it
/// names too many objects in a repository of any size to be a search.
pub const MIN_OID_PREFIX: usize = 4;

/// Object ids one search resolves at the very most. A prefix this short in a
/// large repository names many objects, and each of them costs a Git process
/// before the walk even starts.
const MAX_OID_CANDIDATES: usize = 1000;

/// One hit as [`SearchHit`] reads it: id, parents, author name, author email,
/// author date, subject and decorations, seven NUL-terminated fields. With `-z`
/// Git ends the record with a NUL of its own, so the output of a search is
/// exactly the records, one after the other.
const SEARCH_FORMAT: &str = "--format=%H%x00%P%x00%aN%x00%aE%x00%aI%x00%s%x00%D";

/// Fields per record in [`SEARCH_FORMAT`].
const SEARCH_FIELDS: usize = 7;

/// What a search asks for, as the search box typed it. Every field is trimmed
/// first and an empty field does not filter; the fields combine with AND.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SearchQuery {
    /// Text that must appear in the subject or body (`--grep --fixed-strings -i`).
    pub message: String,
    /// Text that must appear in the author name or email (`--author --fixed-strings -i`).
    pub author: String,
    /// A hex prefix of a commit OID, 4..=64 hex digits. Never a rev: it is
    /// resolved with `git rev-parse --disambiguate=<prefix>`, filtered to
    /// commits, and (for the HEAD scope) to ancestors of HEAD; the other
    /// fields still apply to the result.
    pub oid: String,
    /// Substring of a changed path, case-insensitive, at any depth.
    pub path: String,
    /// Text that must appear in the patch of the commit (`-G`, regex-escaped).
    pub diff: String,
    /// `false`: only commits reachable from HEAD; `true`: `--all`.
    pub all_branches: bool,
    /// At most this many hits; 1..=1000. `truncated` says whether more existed.
    pub limit: usize,
}

/// Why a search did not run.
///
/// Every variant but [`SearchError::Git`] is a refusal that came before Git ran.
#[derive(Debug)]
pub enum SearchError {
    /// Every text field is empty: refused before Git runs.
    Empty,
    /// The oid field is not 4..=64 hex digits; the text is what was typed.
    Oid(String),
    /// `limit` is 0 or above [`MAX_HITS`].
    Limit(usize),
    /// Git ran and refused, in its own words.
    Git(GitFailure),
}

impl fmt::Display for SearchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(
                formatter,
                "A search needs text in at least one field; no Git command was run"
            ),
            Self::Oid(prefix) => write!(
                formatter,
                "{prefix:?} is not an object id prefix of {MIN_OID_PREFIX} to 64 hex digits; \
                 no Git command was run"
            ),
            Self::Limit(limit) => write!(
                formatter,
                "A search reports at most {MAX_HITS} commits, not {limit}; no Git command was run"
            ),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for SearchError {}

impl From<GitFailure> for SearchError {
    /// A Git that could not be run at all, or that refused the search it was
    /// asked for, is reported as what it said.
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// One commit a search found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchHit {
    pub oid: String,
    /// Empty for a root commit, in Git's parent order.
    pub parents: Vec<String>,
    pub subject: String,
    pub author: String,
    pub author_email: String,
    /// Strict ISO 8601 (`%aI`).
    pub date_iso: String,
    /// `--decorate=short` names (`%D`), split on `, `, empty when none.
    pub refs: Vec<String>,
}

/// What a search found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SearchOutcome {
    /// The commits that matched, newest first, at most the limit asked for.
    pub hits: Vec<SearchHit>,
    /// More commits matched than the limit reported.
    pub truncated: bool,
}

/// Lists the commits of the worktree at `root` that match `query`.
///
/// The refusals come first and in this order: a limit Git would not be asked
/// for, an object id that is not a hex prefix, and a query with no text in any
/// field. None of them runs Git.
///
/// The walk then starts where the query says: at `HEAD`, at every ref
/// (`--all`), or at the commits an object id resolved to. A branch that holds no
/// commit yet has nothing to search, so that case is reported as no hits rather
/// than as the failure `git log HEAD` would be; a directory outside every
/// repository is still an error, in Git's own words.
pub fn search(root: &Path, query: &SearchQuery) -> Result<SearchOutcome, SearchError> {
    let text = Text::new(query)?;
    let scope = if query.all_branches {
        Scope::All
    } else {
        Scope::Head
    };
    if scope == Scope::Head
        && optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?.is_none()
    {
        return Ok(SearchOutcome::default());
    }

    let starting = if text.oid.is_empty() {
        match scope {
            Scope::Head => Starting::Head,
            Scope::All => Starting::All,
        }
    } else {
        let commits = commits_with_prefix(root, &text.oid, scope)?;
        if commits.is_empty() {
            return Ok(SearchOutcome::default());
        }
        Starting::Commits(commits)
    };

    let (args, input) = log_command(starting, &text, query.limit);
    let output = run_git(root, args, &[0], &input)?;
    let mut hits = parse_hits(SHOWN_LOG, &output.stdout)?;
    let truncated = hits.len() > query.limit;
    hits.truncate(query.limit);
    Ok(SearchOutcome { hits, truncated })
}

/// The `git log` a failure of the walk is reported under: the shape of the call
/// and none of the text that was searched for.
const SHOWN_LOG: &str = "git log --max-count=<limit + 1> --format=<id, parents, author, date, subject, refs> <starting point> -- <paths>";

/// Which commits a search may report.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Scope {
    /// Reachable from `HEAD`.
    Head,
    /// Reachable from any ref.
    All,
}

/// Where the walk of one search starts.
enum Starting {
    Head,
    /// Every ref: branches, remote-tracking refs, tags and the stash.
    All,
    /// The commits an object id resolved to, and nothing below them.
    Commits(Vec<String>),
}

/// The text fields of a query, trimmed and judged.
#[derive(Debug)]
struct Text {
    message: String,
    author: String,
    oid: String,
    path: String,
    diff: String,
}

impl Text {
    /// Trims every field and refuses what Git must never be given: a limit out
    /// of range, an object id that is not a hex prefix, and a query that asks
    /// for nothing at all.
    fn new(query: &SearchQuery) -> Result<Self, SearchError> {
        if query.limit == 0 || query.limit > MAX_HITS {
            return Err(SearchError::Limit(query.limit));
        }
        let text = Self {
            message: query.message.trim().to_string(),
            author: query.author.trim().to_string(),
            oid: query.oid.trim().to_string(),
            path: query.path.trim().to_string(),
            diff: query.diff.trim().to_string(),
        };
        if !text.oid.is_empty() && !is_oid_prefix(&text.oid) {
            return Err(SearchError::Oid(text.oid.clone()));
        }
        if text.is_empty() {
            return Err(SearchError::Empty);
        }
        Ok(text)
    }

    /// Whether every field is blank.
    fn is_empty(&self) -> bool {
        self.message.is_empty()
            && self.author.is_empty()
            && self.oid.is_empty()
            && self.path.is_empty()
            && self.diff.is_empty()
    }
}

/// Whether `value` can be an object id prefix: 4 to 64 ASCII hex digits and
/// nothing else, so it can never be read as a revision, a range or an option.
fn is_oid_prefix(value: &str) -> bool {
    (MIN_OID_PREFIX..=64).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The commits whose object id starts with `prefix`: every object Git reports
/// for that prefix, kept when it is a commit and — for a search of `HEAD` — when
/// `HEAD` can reach it. Nothing else is a starting point of the search.
///
/// An empty list means the prefix names no commit there is a point in walking,
/// which is no hits rather than an error: a prefix that names only a blob is a
/// search that found nothing.
fn commits_with_prefix(root: &Path, prefix: &str, scope: Scope) -> Result<Vec<String>, GitFailure> {
    let argument = format!("--disambiguate={prefix}");
    let listed = run(root, ["rev-parse", argument.as_str()])?;
    let listed = lossy(&listed.stdout);
    let candidates = listed
        .lines()
        .map(str::trim)
        .filter(|line| is_full_oid(line))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    // One call for every candidate: Git answers a line per id, naming its type.
    let mut input = Vec::new();
    for candidate in &candidates {
        input.extend_from_slice(candidate.as_bytes());
        input.push(b'\n');
    }
    let types = run_git(
        root,
        ["cat-file", "--batch-check=%(objectname) %(objecttype)"],
        &[0],
        &input,
    )?;
    let commits = lossy(&types.stdout)
        .lines()
        .filter_map(|line| {
            let (oid, kind) = line.split_once(' ')?;
            (kind == "commit" && is_full_oid(oid)).then(|| oid.to_string())
        })
        .take(MAX_OID_CANDIDATES)
        .collect::<Vec<_>>();
    if scope == Scope::All {
        return Ok(commits);
    }

    // An ancestor of `HEAD` is what this scope may show. Exit status 1 says the
    // commit is not one; anything else is a failure, and `HEAD` was verified
    // before any of this ran.
    let mut reachable = Vec::new();
    for commit in &commits {
        let output = run_git(
            root,
            ["merge-base", "--is-ancestor", commit.as_str(), "HEAD"],
            &[0, 1],
            &[],
        )?;
        if output.status.success() {
            reachable.push(commit.clone());
        }
    }
    Ok(reachable)
}

/// The `git log` of one search — its argv, and what goes to its stdin when the
/// starting points are object ids.
fn log_command(starting: Starting, text: &Text, limit: usize) -> (Vec<OsString>, Vec<u8>) {
    let mut args: Vec<OsString> = vec![OsString::from("log")];
    // One row more than the limit is asked for, to learn whether the search had
    // more to show. It comes before the starting points, and it has to: Git
    // clears `--no-walk` as it reads `--max-count`, so an object id search that
    // asked for the count afterwards would walk every ancestor after all.
    args.push(OsString::from(format!("--max-count={}", limit + 1)));
    let mut input = Vec::new();
    match starting {
        Starting::Head => args.push(OsString::from("HEAD")),
        Starting::All => args.push(OsString::from("--all")),
        Starting::Commits(commits) => {
            args.push(OsString::from("--stdin"));
            // No ancestors of these commits: the ids are the answer and the rest
            // of the query only filters them. Git prints them by commit date,
            // newest first, which is the order a search lists its hits in.
            args.push(OsString::from("--no-walk=sorted"));
            for commit in commits {
                input.extend_from_slice(commit.as_bytes());
                input.push(b'\n');
            }
        }
    }

    let mut patterns = 0;
    if !text.message.is_empty() {
        args.push(OsString::from(format!("--grep={}", text.message)));
        patterns += 1;
    }
    if !text.author.is_empty() {
        args.push(OsString::from(format!("--author={}", text.author)));
        patterns += 1;
    }
    if patterns > 0 {
        // The text is what must appear, not a regular expression of it.
        args.push(OsString::from("--fixed-strings"));
    }
    if patterns > 1 {
        // Several patterns are alternatives unless Git is told otherwise, and
        // the fields of one query are requirements.
        args.push(OsString::from("--all-match"));
    }
    if patterns > 0 || !text.diff.is_empty() {
        args.push(OsString::from("--regexp-ignore-case"));
    }
    if !text.diff.is_empty() {
        args.push(OsString::from(format!("-G{}", escape_regex(&text.diff))));
    }

    args.extend([
        // Explicit values keep `log.decorate`, `notes.displayRef` and
        // `log.showSignature` in the repository config from changing the output.
        OsString::from("--no-color"),
        OsString::from("--decorate=short"),
        OsString::from("--no-notes"),
        OsString::from("--no-show-signature"),
        OsString::from("-z"),
        OsString::from(SEARCH_FORMAT),
    ]);

    if !text.path.is_empty() {
        args.push(OsString::from("--"));
        for pathspec in pathspecs(&text.path) {
            args.push(OsString::from(pathspec));
        }
    }
    (args, input)
}

/// `text` as a regular expression that matches exactly itself: every ASCII
/// character that is not a letter or a digit is prefixed with a backslash. So
/// `foo.rs` cannot match `fooXrs`, and `(a|b)` is the text it looks like rather
/// than an alternative that matches half the repository.
fn escape_regex(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_ascii() && !character.is_ascii_alphanumeric() {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// `text` as a `(glob)` pathspec that matches exactly itself: `*`, `?`, `[`,
/// `]` and `\` are the metacharacters such a pathspec reads, and each becomes
/// the bracket expression that holds only it. A backslash would escape them
/// too, but Git reads a backslash in a pathspec as a directory separator on
/// Windows, so no spec carries one.
fn escape_glob(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '*' => escaped.push_str("[*]"),
            '?' => escaped.push_str("[?]"),
            '[' => escaped.push_str("[[]"),
            ']' => escaped.push_str("[]]"),
            '\\' => escaped.push_str("[\\]"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// The pathspecs a path query becomes: the text at any depth, as the whole name
/// of a file or directory, as the front of one, and inside a directory a changed
/// file lies in. `**/` matches no directory at all, which is why the last two
/// specs repeat the first two from the root.
fn pathspecs(path: &str) -> [String; 4] {
    let path = escape_glob(path);
    [
        format!(":(glob,icase)**/{path}**"),
        format!(":(glob,icase)**/{path}/**"),
        format!(":(glob,icase){path}**"),
        format!(":(glob,icase){path}/**"),
    ]
}

/// Splits `-z` log output into fixed seven-field records, the way
/// [`super::history`] does: NUL never occurs inside a field, so no byte of a
/// subject can break a record, and any structural surprise is an error instead
/// of a silently missing commit.
fn parse_hits(command: &str, bytes: &[u8]) -> Result<Vec<SearchHit>, GitFailure> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = bytes.strip_suffix(b"\0") else {
        return Err(GitFailure::new(
            command,
            "Git search output did not end with a NUL terminator",
        ));
    };
    let fields = body.split(|byte| *byte == 0).collect::<Vec<_>>();
    if !fields.len().is_multiple_of(SEARCH_FIELDS) {
        return Err(GitFailure::new(
            command,
            format!(
                "Git search output held {} fields instead of a multiple of {SEARCH_FIELDS}",
                fields.len()
            ),
        ));
    }
    fields
        .as_chunks::<SEARCH_FIELDS>()
        .0
        .iter()
        .map(|fields| hit(command, fields))
        .collect()
}

fn hit(command: &str, fields: &[&[u8]; SEARCH_FIELDS]) -> Result<SearchHit, GitFailure> {
    let mut parents = Vec::new();
    for parent in fields[1]
        .split(|byte| *byte == b' ')
        .filter(|parent| !parent.is_empty())
    {
        parents.push(full_oid(command, &lossy(parent))?.0);
    }
    Ok(SearchHit {
        oid: full_oid(command, &lossy(fields[0]))?.0,
        parents,
        author: lossy(fields[2]),
        author_email: lossy(fields[3]),
        date_iso: lossy(fields[4]),
        subject: lossy(fields[5]),
        // `%D` names every ref that points at the commit, comma separated.
        refs: lossy(fields[6])
            .split(", ")
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query() -> SearchQuery {
        SearchQuery {
            limit: 50,
            ..SearchQuery::default()
        }
    }

    #[test]
    fn a_query_is_trimmed_and_judged_before_git_runs() {
        let text = Text::new(&SearchQuery {
            message: "  parser  ".into(),
            ..query()
        })
        .unwrap();
        assert_eq!(text.message, "parser");
        // A field that is blank after trimming filters nothing.
        assert_eq!(text.author, "");

        for limit in [0, MAX_HITS + 1, usize::MAX] {
            let refused = Text::new(&SearchQuery {
                limit,
                message: "parser".into(),
                ..query()
            })
            .unwrap_err();
            assert!(
                matches!(&refused, SearchError::Limit(given) if *given == limit),
                "{refused}"
            );
        }
        assert!(matches!(
            Text::new(&query()).unwrap_err(),
            SearchError::Empty
        ));
        assert!(matches!(
            Text::new(&SearchQuery {
                message: " \t ".into(),
                ..query()
            })
            .unwrap_err(),
            SearchError::Empty
        ));
        assert!(
            Text::new(&SearchQuery {
                message: "parser".into(),
                limit: MAX_HITS,
                ..query()
            })
            .is_ok()
        );
    }

    #[test]
    fn an_oid_field_must_be_a_hex_prefix_of_four_to_sixty_four_digits() {
        for value in ["abcd", "1234567", "ABCDEF01", &"a".repeat(64)] {
            assert!(is_oid_prefix(value), "{value}");
        }
        for value in [
            "abc",
            "",
            "zzzz",
            "123g",
            "HEAD",
            "1234..5678",
            &"a".repeat(65),
            "1234 {",
        ] {
            assert!(!is_oid_prefix(value), "{value:?}");
        }
        // The refusal names the text that was typed, trimmed, and it comes
        // before Git runs: no repository was asked for here at all.
        for (oid, refused) in [
            ("abc", "abc"),
            (" head~2 ", "head~2"),
            ("1234..5678", "1234..5678"),
        ] {
            let error = search(
                Path::new("."),
                &SearchQuery {
                    oid: oid.into(),
                    ..query()
                },
            )
            .unwrap_err();
            assert!(
                matches!(&error, SearchError::Oid(given) if given == refused),
                "{oid:?}: {error}"
            );
        }
    }

    #[test]
    fn a_refusal_names_what_was_wrong() {
        assert_eq!(
            SearchError::Empty.to_string(),
            "A search needs text in at least one field; no Git command was run"
        );
        assert_eq!(
            SearchError::Limit(0).to_string(),
            "A search reports at most 1000 commits, not 0; no Git command was run"
        );
        let oid = SearchError::Oid("abc".into()).to_string();
        assert!(
            oid.starts_with("\"abc\" is not an object id prefix"),
            "{oid}"
        );
        assert!(oid.contains("4 to 64 hex digits"), "{oid}");
        // A Git failure reads as the failure it is.
        let failure = GitFailure::new("git log", "fatal: not a git repository");
        assert_eq!(
            SearchError::from(failure).to_string(),
            "git log: fatal: not a git repository"
        );
    }

    #[test]
    fn patch_text_is_a_literal_regular_expression() {
        assert_eq!(escape_regex("foo.rs"), "foo\\.rs");
        assert_eq!(escape_regex("(a|b)"), "\\(a\\|b\\)");
        // Neither a digit nor a letter is touched, and a space is escaped too,
        // because a bare one is a delimiter rather than a metacharacter.
        assert_eq!(escape_regex("a b"), "a\\ b");
        assert_eq!(escape_regex("plain"), "plain");
        assert_eq!(escape_regex(""), "");
        // Text outside ASCII is left alone: it is a literal already.
        assert_eq!(escape_regex("中文.rs"), "中文\\.rs");
    }

    #[test]
    fn a_path_query_is_four_glob_pathspecs() {
        assert_eq!(
            pathspecs("foo"),
            [
                ":(glob,icase)**/foo**",
                ":(glob,icase)**/foo/**",
                ":(glob,icase)foo**",
                ":(glob,icase)foo/**",
            ]
        );
        // The metacharacters of a glob become bracket expressions of one
        // character, so a name is a name on every platform.
        assert_eq!(escape_glob("a[b].txt"), "a[[]b[]].txt");
        assert_eq!(escape_glob("we*rd?.txt"), "we[*]rd[?].txt");
        assert_eq!(escape_glob("a\\b"), "a[\\]b");
        assert_eq!(pathspecs("a[b].txt")[0], ":(glob,icase)**/a[[]b[]].txt**");
        assert_eq!(pathspecs("team/foo")[3], ":(glob,icase)team/foo/**");
        assert_eq!(escape_glob("plain-hyphen.txt"), "plain-hyphen.txt");
    }

    #[test]
    fn a_record_is_split_into_seven_fields() {
        let oid = "695b221e862d59438c00f1b44caa93404dd9b8e8";
        let parent = "2925a0b6626a87eda2fa8296962bb5ecb7b46518";
        let record = format!(
            "{oid}\0{parent} 0984ab6a8fa03d5d313f84929e12ec8725598065\0Ada Lovelace\0\
             ada@example.invalid\02026-12-24T19:02:56+08:00\0Add a file\0HEAD -> main, tag: v1\0"
        );
        let hits = parse_hits("git log", record.as_bytes()).unwrap();
        assert_eq!(
            hits,
            [SearchHit {
                oid: oid.into(),
                parents: vec![
                    parent.to_string(),
                    "0984ab6a8fa03d5d313f84929e12ec8725598065".to_string()
                ],
                subject: "Add a file".into(),
                author: "Ada Lovelace".into(),
                author_email: "ada@example.invalid".into(),
                date_iso: "2026-12-24T19:02:56+08:00".into(),
                refs: vec!["HEAD -> main".to_string(), "tag: v1".to_string()],
            }]
        );

        // A root commit has no parent and an undecorated one has no ref.
        let root = format!("{oid}\0\0Ada\0ada\0+08:00\0Root\0\0");
        let hits = parse_hits("git log", root.as_bytes()).unwrap();
        assert_eq!(hits[0].parents, Vec::<String>::new());
        assert_eq!(hits[0].refs, Vec::<String>::new());
        assert!(parse_hits("git log", b"").unwrap().is_empty());

        // A record that lost its terminator or a field is an error, not a
        // commit that silently goes missing.
        assert!(parse_hits("git log", record.trim_end_matches('\0').as_bytes()).is_err());
        assert!(parse_hits("git log", b"one\0two\0").is_err());
        assert!(parse_hits("git log", b"not-an-id\0\0a\0b\0c\0d\0\0").is_err());
    }

    #[test]
    fn the_log_of_a_search_carries_the_fields_it_was_asked_for() {
        let text = Text {
            message: "parser (slow)".into(),
            author: "Ada".into(),
            oid: String::new(),
            path: "a[b].txt".into(),
            diff: "foo.rs".into(),
        };
        let (args, input) = log_command(Starting::Head, &text, 10);
        assert!(input.is_empty());
        let args: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "log",
                "--max-count=11",
                "HEAD",
                "--grep=parser (slow)",
                "--author=Ada",
                "--fixed-strings",
                "--all-match",
                "--regexp-ignore-case",
                "-Gfoo\\.rs",
                "--no-color",
                "--decorate=short",
                "--no-notes",
                "--no-show-signature",
                "-z",
                SEARCH_FORMAT,
                "--",
                ":(glob,icase)**/a[[]b[]].txt**",
                ":(glob,icase)**/a[[]b[]].txt/**",
                ":(glob,icase)a[[]b[]].txt**",
                ":(glob,icase)a[[]b[]].txt/**",
            ]
        );

        // One pattern alone is not an alternative, so `--all-match` stays away.
        let text = Text {
            message: "parser".into(),
            author: String::new(),
            oid: String::new(),
            path: String::new(),
            diff: String::new(),
        };
        let args: Vec<String> = log_command(Starting::All, &text, 1)
            .0
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args[..4],
            ["log", "--max-count=2", "--all", "--grep=parser"]
        );
        assert!(args.contains(&"--fixed-strings".to_string()));
        assert!(!args.contains(&"--all-match".to_string()));
        assert!(!args.contains(&"--".to_string()));

        // The ids of an object id search reach Git on stdin, and the count comes
        // before them: read afterwards, it would make Git walk their ancestors.
        let text = Text::new(&SearchQuery {
            oid: "abcd".into(),
            ..query()
        })
        .unwrap();
        let (args, input) = log_command(
            Starting::Commits(vec!["c".repeat(40), "a".repeat(40)]),
            &text,
            5,
        );
        let args: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args[..4],
            ["log", "--max-count=6", "--stdin", "--no-walk=sorted"]
        );
        assert_eq!(
            input,
            format!("{}\n{}\n", "c".repeat(40), "a".repeat(40)).as_bytes()
        );
    }
}
