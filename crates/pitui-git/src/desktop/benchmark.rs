//! Benchmark of what the client reads: [`build`] makes a repository of a fixed
//! shape, [`run`] times the queries a repository window runs on it, and
//! [`markdown`] and [`json`] write the numbers down so two runs can be compared.
//!
//! The fixture is deterministic, or two runs would not measure the same work.
//! Every file, every commit subject, every identity and every date comes out of
//! index arithmetic over the fixed word list [`WORDS`]: a fixture built twice —
//! on this machine or on another — ends at the same commit and holds the same
//! bytes. Nothing is read from the machine, nothing is random, and nothing is
//! needed beyond Git itself.
//!
//! Nothing here can move a ref. The only writes are the ones [`build`] makes
//! into a directory that was empty a moment ago; [`run`] then asks the reads the
//! client makes — [`super::refs`], [`super::history`], [`super::details`],
//! [`super::compare`], [`super::patch`], [`super::status`],
//! [`super::search::search`] and [`super::reflog_ops::reflog`] — and times them
//! behind the same boundary the client uses, with the same scrubbed environment.
//! The first call of every query is a warm-up that is not recorded: it pays for
//! the caches of the operating system and of Git, and a benchmark that recorded
//! it would measure the machine's cold state instead of the query.
//!
//! A report holds counts, timings and the environment it ran in and nothing
//! else: no path, no file name, no byte of a file and no commit subject of the
//! repository reaches [`Report`], [`markdown`] or [`json`], so a report can be
//! pasted into an issue, a log or a review without carrying the repository along.

use std::{
    ffi::OsString,
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use pitui_core::CommitHash;

use crate::GitFailure;

use super::{
    DiffEnd, PatchOptions, compare, details, full_oid, history,
    init::{InitOptions, init},
    optional, patch,
    reflog_ops::reflog,
    refs, run_git, run_git_with_env_any,
    search::{SearchError, SearchQuery, search},
    status,
};

/// Iterations one query is timed at the very most: a benchmark that runs for an
/// hour measures the patience of whoever started it, not the client.
pub const MAX_ITERATIONS: usize = 100;

/// The branch the fixture starts on, named here so no configuration of the
/// machine can choose another.
const BRANCH: &str = "main";

/// The identity of every commit of the fixture: a person who exists nowhere.
const AUTHOR: &str = "Pitui Benchmark";
const EMAIL: &str = "benchmark@example.invalid";

/// The date of the first commit, 2026-01-01T00:00:00Z, in the raw form Git's
/// `GIT_AUTHOR_DATE` takes; every later commit is one second after it.
const FIRST_COMMIT_TIME: u64 = 1_767_225_600;

/// Words on one line of a fixture file.
const WORDS_PER_LINE: usize = 4;

/// The words a fixture file is made of: the NATO alphabet — fixed, ASCII, and
/// nobody's content.
const WORDS: [&str; 26] = [
    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet",
    "kilo", "lima", "mike", "november", "oscar", "papa", "quebec", "romeo", "sierra", "tango",
    "uniform", "victor", "whiskey", "xray", "yankee", "zulu",
];

/// Rows one history page of the benchmark asks for: the page a repository
/// window starts with.
const HISTORY_LIMIT: usize = 500;

/// Reflog entries one reading of the benchmark asks for.
const REFLOG_LIMIT: usize = 500;

/// The word the search of the benchmark looks for in commit subjects: the first
/// of [`WORDS`], which [`subject`] puts into every 26th commit, so the search
/// has hits to find and still has to walk the whole history.
const SEARCH_WORD: &str = WORDS[0];

/// How a failure while the fixture is made names itself: the shape of the call
/// and none of its paths, which belong to the machine and not in a report.
const BUILD_COMMAND: &str = "git init -b main <empty directory>";
const COMMIT_COMMAND: &str = "git commit --quiet -m <subject> -- <files of this commit>";
const HEAD_COMMAND: &str = "git rev-parse --verify --quiet HEAD";
const COMPARE_COMMAND: &str = "git diff --name-status <HEAD~1> <HEAD>";
const SEARCH_COMMAND: &str = "git log --grep=<subject word> --max-count=<limit + 1> HEAD";

/// The repository a benchmark runs on: deterministic, so two runs measure the
/// same work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Fixture {
    /// Commits on the branch, the seed commit that adds every file included.
    pub commits: usize,
    /// Files the repository holds, every one of them added by the seed commit.
    pub files: usize,
    /// Files each later commit rewrites, chosen by index arithmetic: commit `c`
    /// rewrites the files `(c * edits_per_commit + k) % files` for `k` in
    /// `0..edits_per_commit`, so no file is left alone for long and no file is
    /// rewritten twice in one commit. Never above `files`, never below one.
    pub edits_per_commit: usize,
    /// The size a file is written to reach, in bytes. A file holds whole lines,
    /// so it is the first line count whose size reaches this number, and never
    /// less than one line.
    pub bytes_per_file: usize,
}

impl Default for Fixture {
    /// The fixture the numbers of this client are quoted for: 2000 commits over
    /// 300 files of about 2 KiB, a repository a person might really have.
    fn default() -> Self {
        Self {
            commits: 2_000,
            files: 300,
            edits_per_commit: 3,
            bytes_per_file: 2_048,
        }
    }
}

/// What [`build`] made, as counts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Built {
    /// Commits on the branch, the seed commit included.
    pub commits: usize,
    /// Files the last commit holds.
    pub files: usize,
    /// Bytes those files hold together at the last commit.
    pub bytes: u64,
}

/// The environment a report names: the Git that answered, what this client was
/// built for, the processors the machine offers, and the shape of the fixture.
/// The operating system and the architecture are what this client was compiled
/// for rather than what the machine reports, so no host name and no user name
/// can reach a report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Environment {
    /// The first line of `git --version`, Git's own words.
    pub git: String,
    pub os: String,
    pub arch: String,
    /// Logical processors, as [`thread::available_parallelism`] counts them.
    pub cpus: usize,
    /// The counts of the fixture the repository was built from.
    pub commits: usize,
    pub files: usize,
    /// The version of this crate, so a report says which client was measured.
    pub pitui_git: &'static str,
}

/// One query timed [`measure`] times.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sample {
    /// What was timed, in the words of this module: a query and never a path.
    pub name: String,
    /// Runs that were recorded; the warm-up is not among them.
    pub iterations: usize,
    /// Every recorded run together.
    pub total: Duration,
    pub fastest: Duration,
    /// The middle recorded run — the higher of the two middles for an even
    /// count, which is why it needs no averaging.
    pub median: Duration,
    pub slowest: Duration,
    /// The bytes of Git's answer to the last recorded run, where the query
    /// exposes them — the patch of a file — and `0` where the boundary parses
    /// the answer into rows and keeps no stdout.
    pub bytes: usize,
}

/// What one [`run`] measured: the environment it ran in, one [`Sample`] per
/// query in the order they were timed, and the time every recorded run took
/// together.
///
/// A report holds counts and timings and nothing else. No path, no file name
/// and no byte of a file of the repository is in it, so it can be shared as it
/// is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Report {
    pub environment: Environment,
    pub samples: Vec<Sample>,
    /// The recorded runs of every sample together, warm-ups left out.
    pub total: Duration,
}

/// Creates the fixture repository in `dir`, which must be empty or not exist
/// yet, and reports what it holds.
///
/// The refusals come first and before anything is written: a fixture with no
/// commit has no `HEAD` to read, one with no file has nothing to commit, and one
/// that rewrites no file asks for a commit Git will not make. A directory that
/// already holds something is refused the way the client refuses it, and nothing
/// is ever removed to make room.
///
/// Every file is then written once, the seed commit adds them all, and each
/// later commit rewrites the files [`Fixture::edits_per_commit`] names. The
/// identity and both dates of every commit come from the environment of the Git
/// process, where they override every configuration, and the repository
/// configures what a host could otherwise decide — line endings, signing,
/// garbage collection, hooks ([`configure`]). Every Git run is the module's own
/// boundary: argv only, no shell.
pub fn build(dir: &Path, fixture: &Fixture) -> Result<Built, GitFailure> {
    refuse(fixture)?;
    // The client's own `init`: it refuses a directory that holds anything, dot
    // entries included, so a fixture never overwrites what was there.
    let options = InitOptions {
        branch: Some(BRANCH.to_string()),
        gitignore: None,
    };
    let root = init(dir, &options)
        .map_err(|failure| GitFailure::new(BUILD_COMMAND, failure.to_string()))?
        .root;
    configure(&root)?;

    let edits = fixture.edits_per_commit.min(fixture.files);
    let mut versions = vec![0usize; fixture.files];
    let mut lengths = vec![0usize; fixture.files];
    for index in 0..fixture.files {
        lengths[index] = write(&root, index, versions[index], fixture.bytes_per_file)?;
    }
    run_git(&root, ["add", "--", "."], &[0], &[])?;
    commit(&root, 0, &subject(0), &[])?;

    for step in 1..fixture.commits {
        let mut paths = Vec::with_capacity(edits);
        for k in 0..edits {
            let index = (step * edits + k) % fixture.files;
            versions[index] += 1;
            lengths[index] = write(&root, index, versions[index], fixture.bytes_per_file)?;
            paths.push(relative(index));
        }
        commit(&root, step, &subject(step), &paths)?;
    }

    Ok(Built {
        commits: fixture.commits,
        files: fixture.files,
        bytes: lengths
            .iter()
            .map(|length| u64::try_from(*length).unwrap_or(u64::MAX))
            .sum(),
    })
}

/// Times the queries a repository window runs on the fixture at `root`, each
/// `iterations` times, and reports what the runs took.
///
/// `fixture` is the fixture that repository was built from: its counts are what
/// the report names. The queries are the reads the client makes, in this order —
/// [`refs`], the first page of the history of `HEAD`, the details of `HEAD`, the
/// comparison of `HEAD~1` with `HEAD` (against the empty tree for a repository of
/// one commit), the patch of the first file that comparison lists, the status of
/// the clean tree, a search for [`SEARCH_WORD`] in commit subjects, and the
/// newest [`REFLOG_LIMIT`] reflog entries. Every one of them is a read: nothing
/// here can move a ref, and nothing is written to the repository.
pub fn run(root: &Path, fixture: &Fixture, iterations: usize) -> Result<Report, GitFailure> {
    let iterations = iterations.clamp(1, MAX_ITERATIONS);
    let environment = environment(root, fixture)?;
    let head = revision(root, "HEAD")?.ok_or_else(|| {
        GitFailure::new(
            HEAD_COMMAND,
            "The repository holds no commit: HEAD names nothing to read",
        )
    })?;
    let base = revision(root, "HEAD~1")?
        .map(DiffEnd::Commit)
        .unwrap_or(DiffEnd::EmptyTree);
    let target = DiffEnd::Commit(head.clone());
    let comparison = compare(root, &base, &target)?;
    let Some(changed) = comparison.files.first() else {
        return Err(GitFailure::new(
            COMPARE_COMMAND,
            "The last commit of the repository changed no file, so there is no patch to time",
        ));
    };
    let path = changed.path.clone();
    let tips = [head.0.clone()];
    let query = SearchQuery {
        message: SEARCH_WORD.to_string(),
        limit: HISTORY_LIMIT,
        ..SearchQuery::default()
    };

    let samples = vec![
        measure("refs", iterations, || refs(root).map(|_| 0))?,
        measure("history first page", iterations, || {
            history(root, &tips, false, 0, HISTORY_LIMIT).map(|_| 0)
        })?,
        measure("details of HEAD", iterations, || {
            details(root, &head, 0).map(|_| 0)
        })?,
        measure("compare HEAD~1..HEAD", iterations, || {
            compare(root, &base, &target).map(|_| 0)
        })?,
        measure("patch of one file", iterations, || {
            patch(root, &base, &target, &path, &PatchOptions::default()).map(|text| text.text.len())
        })?,
        measure("status", iterations, || status(root).map(|_| 0))?,
        measure("search by subject", iterations, || searched(root, &query))?,
        measure("reflog", iterations, || {
            reflog(root, REFLOG_LIMIT).map(|_| 0)
        })?,
    ];

    Ok(Report {
        environment,
        total: samples.iter().map(|sample| sample.total).sum(),
        samples,
    })
}

/// Times `query` `iterations` times and reports what the runs took.
///
/// The first call is a warm-up and is not recorded: it fills the caches of the
/// operating system and of Git, and a benchmark that recorded it would measure
/// the cold state of the machine instead of the query. `iterations` is never
/// below one and never above [`MAX_ITERATIONS`]. `query` hands back the bytes
/// Git printed for its answer where the call it makes exposes them, and `0`
/// where the boundary parses the answer into rows; the last recorded run is the
/// one [`Sample::bytes`] holds.
pub fn measure(
    name: &str,
    iterations: usize,
    mut query: impl FnMut() -> Result<usize, GitFailure>,
) -> Result<Sample, GitFailure> {
    let iterations = iterations.clamp(1, MAX_ITERATIONS);
    query()?;
    let mut spans = Vec::with_capacity(iterations);
    let mut bytes = 0;
    for _ in 0..iterations {
        let start = Instant::now();
        bytes = query()?;
        spans.push(start.elapsed());
    }
    // Sorted, so the middle span is the median and needs no averaging.
    spans.sort_unstable();
    Ok(Sample {
        name: name.to_string(),
        iterations: spans.len(),
        total: spans.iter().sum(),
        fastest: spans.first().copied().unwrap_or_default(),
        median: spans.get(spans.len() / 2).copied().unwrap_or_default(),
        slowest: spans.last().copied().unwrap_or_default(),
        bytes,
    })
}

/// The report as a Markdown document: the environment on one line, then one row
/// per query with its samples and its median, fastest and slowest run in
/// milliseconds with one decimal.
///
/// Nothing of the repository is in it — no path, no file name, no content — only
/// what was timed, how often, and the environment it ran in. A query name is a
/// word of this module and the version line is Git's first line, so neither can
/// break the table.
pub fn markdown(report: &Report) -> String {
    let environment = &report.environment;
    let mut text = String::from("# Pitui Git benchmark\n\n");
    text.push_str(&format!(
        "{} | os {} | arch {} | cpus {} | commits {} | files {} | pitui-git {}\n\n",
        environment.git,
        environment.os,
        environment.arch,
        environment.cpus,
        environment.commits,
        environment.files,
        environment.pitui_git
    ));
    text.push_str("| query | samples | median (ms) | fastest (ms) | slowest (ms) |\n");
    text.push_str("| --- | ---: | ---: | ---: | ---: |\n");
    for sample in &report.samples {
        text.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            sample.name,
            sample.iterations,
            millis(sample.median),
            millis(sample.fastest),
            millis(sample.slowest)
        ));
    }
    text
}

/// The report as one JSON object, written by hand: `environment`, `samples` and
/// `total_ms`, with every duration a number of milliseconds with one decimal —
/// truncating the microseconds below that — and every count an integer.
///
/// Nothing of the repository is in it — no path, no file name, no content — only
/// what was timed, how often, and the environment it ran in.
pub fn json(report: &Report) -> String {
    let environment = &report.environment;
    let environment = object(&[
        ("git", quoted(&environment.git)),
        ("os", quoted(&environment.os)),
        ("arch", quoted(&environment.arch)),
        ("cpus", environment.cpus.to_string()),
        ("commits", environment.commits.to_string()),
        ("files", environment.files.to_string()),
        ("pitui_git", quoted(environment.pitui_git)),
    ]);
    let samples = report
        .samples
        .iter()
        .map(|sample| {
            object(&[
                ("name", quoted(&sample.name)),
                ("iterations", sample.iterations.to_string()),
                ("total_ms", millis(sample.total)),
                ("median_ms", millis(sample.median)),
                ("fastest_ms", millis(sample.fastest)),
                ("slowest_ms", millis(sample.slowest)),
                ("bytes", sample.bytes.to_string()),
            ])
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"environment\":{environment},\"samples\":[{samples}],\"total_ms\":{}}}",
        millis(report.total)
    )
}

/// Refuses a fixture that cannot be built before anything is written.
fn refuse(fixture: &Fixture) -> Result<(), GitFailure> {
    if fixture.commits == 0 {
        return Err(GitFailure::new(
            BUILD_COMMAND,
            "A fixture needs at least one commit; nothing was written",
        ));
    }
    if fixture.files == 0 {
        return Err(GitFailure::new(
            BUILD_COMMAND,
            "A fixture needs at least one file; nothing was written",
        ));
    }
    if fixture.edits_per_commit == 0 {
        return Err(GitFailure::new(
            BUILD_COMMAND,
            "A fixture rewrites at least one file in every commit after the first; nothing was \
             written",
        ));
    }
    Ok(())
}

/// Writes into the repository the configuration the fixture depends on, where it
/// overrides whatever the machine's own configuration says: line endings that
/// would make other blobs, signing that would make no commit at all, and the
/// identity. Two settings keep Git from working in the background while the
/// fixture is built and the queries are timed, which matters twice over: a
/// process Git starts takes the machine's time away from the timings, and the
/// maintenance `git commit` starts once enough loose objects pile up packs them
/// and removes the directories they lay in — a commit made at that moment fails
/// to write its own object. `gc.auto 0` is the older of the two switches and
/// `maintenance.auto false` is the one that stops `git maintenance run --auto`.
/// A repository that was just made holds no hook, but a `core.hooksPath` of the
/// caller's configuration can name a directory that holds one, and a hook that
/// rewrote a message would break the determinism: the setting points at a
/// directory this module made and kept empty.
fn configure(root: &Path) -> Result<(), GitFailure> {
    for (name, value) in [
        ("core.autocrlf", "false"),
        ("commit.gpgsign", "false"),
        ("gc.auto", "0"),
        ("maintenance.auto", "false"),
        ("user.name", AUTHOR),
        ("user.email", EMAIL),
    ] {
        run_git(root, ["config", name, value], &[0], &[])?;
    }
    let no_hooks = root.join(".git").join("no-hooks");
    fs::create_dir_all(&no_hooks).map_err(|error| {
        GitFailure::new(
            BUILD_COMMAND,
            format!("The hooks directory of the fixture could not be made: {error}"),
        )
    })?;
    run_git(
        root,
        [
            OsString::from("config"),
            OsString::from("core.hooksPath"),
            OsString::from(no_hooks),
        ],
        &[0],
        &[],
    )
    .map(|_| ())
}

/// Makes commit `step` of the fixture with the subject `subject`: the paths
/// named are the only ones it holds, so a file written for a later commit stays
/// what it was. The identity and both dates come from the environment of the Git
/// process, where they override every configuration.
fn commit(root: &Path, step: usize, subject: &str, paths: &[OsString]) -> Result<(), GitFailure> {
    let mut args = vec![
        OsString::from("commit"),
        OsString::from("--quiet"),
        OsString::from("-m"),
        OsString::from(subject),
    ];
    if !paths.is_empty() {
        args.push(OsString::from("--"));
        args.extend_from_slice(paths);
    }
    let date = OsString::from(format!(
        "{} +0000",
        FIRST_COMMIT_TIME.saturating_add(u64::try_from(step).unwrap_or(u64::MAX))
    ));
    let name = OsString::from(AUTHOR);
    let email = OsString::from(EMAIL);
    // The one boundary call that takes an environment accepts any exit status,
    // because Git builds disagree on what a failure that is an outcome exits
    // with; a commit has no such outcome, so its status is read here.
    let output = run_git_with_env_any(
        root,
        args,
        &[],
        &[
            ("GIT_AUTHOR_NAME", &name),
            ("GIT_AUTHOR_EMAIL", &email),
            ("GIT_COMMITTER_NAME", &name),
            ("GIT_COMMITTER_EMAIL", &email),
            ("GIT_AUTHOR_DATE", &date),
            ("GIT_COMMITTER_DATE", &date),
        ],
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(GitFailure::new(
            COMMIT_COMMAND,
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ))
    }
}

/// Writes file `index` of the fixture at its `version` and returns how many
/// bytes it holds now.
fn write(
    root: &Path,
    index: usize,
    version: usize,
    bytes_per_file: usize,
) -> Result<usize, GitFailure> {
    let contents = contents(index, version, bytes_per_file);
    fs::write(root.join(relative(index)), &contents).map_err(|error| {
        GitFailure::new(
            BUILD_COMMAND,
            format!("A file of the fixture could not be written: {error}"),
        )
    })?;
    Ok(contents.len())
}

/// The path of file `index` of the fixture, relative to the root: what `git
/// commit` is given, and a name no report ever holds.
fn relative(index: usize) -> OsString {
    OsString::from(format!("file-{index:04}.txt"))
}

/// The subject of commit `commit` of the fixture: a word of [`WORDS`] and the
/// number of the commit, so the history reads as commits and a search for
/// [`SEARCH_WORD`] finds every 26th of them.
fn subject(commit: usize) -> String {
    format!("{} edit {commit}", WORDS[commit % WORDS.len()])
}

/// The contents of file `index` at its `version`: whole lines of
/// [`WORDS_PER_LINE`] words, every word chosen by [`word`] from the file, the
/// version, the line and the column, until `bytes` is reached — and never less
/// than one line, so a file is never empty.
fn contents(index: usize, version: usize, bytes: usize) -> String {
    let mut text = String::new();
    let mut line = 0;
    while line == 0 || text.len() < bytes {
        for column in 0..WORDS_PER_LINE {
            if column > 0 {
                text.push(' ');
            }
            text.push_str(word(seed(index, version, line, column)));
        }
        text.push('\n');
        line += 1;
    }
    text
}

/// One number for four: each of them multiplied by a prime of its own before
/// they are folded together, so no two combinations meet as the same seed.
fn seed(index: usize, version: usize, line: usize, column: usize) -> u64 {
    u64::try_from(index)
        .unwrap_or(u64::MAX)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::try_from(version)
            .unwrap_or(u64::MAX)
            .wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ u64::try_from(line)
            .unwrap_or(u64::MAX)
            .wrapping_mul(0x1656_670B_19E0_6D3F)
        ^ u64::try_from(column).unwrap_or(u64::MAX)
}

/// A word of [`WORDS`] chosen by `seed`: a multiply-xor mixer over the whole
/// `u64`, so seeds that are next to each other get words that are not.
fn word(seed: u64) -> &'static str {
    let mut mixed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    mixed ^= mixed >> 29;
    mixed = mixed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    mixed ^= mixed >> 32;
    let index = mixed % WORDS.len() as u64;
    WORDS[index as usize]
}

/// The environment a report names, read through the same boundary as everything
/// else: `git --version` is the only thing asked of Git here.
fn environment(root: &Path, fixture: &Fixture) -> Result<Environment, GitFailure> {
    let output = run_git(root, ["--version"], &[0], &[])?;
    Ok(Environment {
        git: String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpus: thread::available_parallelism().map_or(1, usize::from),
        commits: fixture.commits,
        files: fixture.files,
        pitui_git: env!("CARGO_PKG_VERSION"),
    })
}

/// The commit `name` names, `None` while it names nothing: `HEAD~1` in a
/// repository of one commit, which is compared against the empty tree instead.
fn revision(root: &Path, name: &str) -> Result<Option<CommitHash>, GitFailure> {
    optional(root, ["rev-parse", "--verify", "--quiet", name])?
        .map(|oid| full_oid(HEAD_COMMAND, &oid))
        .transpose()
}

/// One search of the fixture, the way the search box of the client runs it. The
/// query is this module's own, so a refusal of it is a failure of the benchmark
/// and never an answer.
fn searched(root: &Path, query: &SearchQuery) -> Result<usize, GitFailure> {
    search(root, query).map(|_| 0).map_err(|error| match error {
        SearchError::Git(failure) => failure,
        other => GitFailure::new(SEARCH_COMMAND, other.to_string()),
    })
}

/// `duration` in milliseconds with one decimal, written from whole
/// microseconds: no float is rounded, so a digit can never move on its own.
fn millis(duration: Duration) -> String {
    let tenths = duration.as_micros() / 100;
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// A JSON object of `members`, every value already written as JSON.
fn object(members: &[(&str, String)]) -> String {
    let members = members
        .iter()
        .map(|(name, value)| format!("{}:{value}", quoted(name)))
        .collect::<Vec<_>>()
        .join(",");
    format!("{{{members}}}")
}

/// `value` as a JSON string: `"` and `\` escaped, and a control character —
/// which nothing here can hold, but a Git's version line is not this module's to
/// vouch for — as its `\u` escape.
fn quoted(value: &str) -> String {
    let mut text = String::from("\"");
    for character in value.chars() {
        match character {
            '"' => text.push_str("\\\""),
            '\\' => text.push_str("\\\\"),
            control if control.is_control() => {
                text.push_str(&format!("\\u{:04x}", u32::from(control)))
            }
            other => text.push(other),
        }
    }
    text.push('"');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_deterministic_and_reaches_its_target() {
        let first = contents(3, 7, 2_048);
        // The same file at the same version is the same bytes, which is what
        // makes two builds end at the same commit.
        assert_eq!(first, contents(3, 7, 2_048));
        assert_ne!(first, contents(4, 7, 2_048));
        assert_ne!(first, contents(3, 8, 2_048));
        assert!(first.len() >= 2_048);
        // A file is whole lines.
        assert!(first.ends_with('\n'));
        assert!(!first.contains("\n\n"));
        // Only words of the list are in it: nothing of the machine is.
        for word in first.split_whitespace() {
            assert!(WORDS.contains(&word), "{word}");
        }
        // A target of nothing still writes one whole line.
        assert_eq!(contents(0, 0, 0).lines().count(), 1);
    }

    #[test]
    fn every_word_is_reached_by_the_mixer() {
        let mut seen = std::collections::HashSet::new();
        for seed in 0..2_000u64 {
            seen.insert(word(seed));
        }
        assert_eq!(seen.len(), WORDS.len());
        assert_eq!(word(0), word(0));
    }

    #[test]
    fn the_subjects_are_one_word_and_a_number() {
        assert_eq!(subject(0), "alpha edit 0");
        assert_eq!(subject(1), "bravo edit 1");
        // The list starts again after its last word.
        assert_eq!(subject(WORDS.len()), "alpha edit 26");
        assert_eq!(SEARCH_WORD, "alpha");
    }

    #[test]
    fn a_duration_is_milliseconds_with_one_decimal() {
        assert_eq!(millis(Duration::ZERO), "0.0");
        assert_eq!(millis(Duration::from_millis(12)), "12.0");
        assert_eq!(millis(Duration::from_micros(12_345)), "12.3");
        assert_eq!(millis(Duration::from_secs(2)), "2000.0");
    }

    #[test]
    fn a_string_is_escaped_for_json() {
        assert_eq!(quoted("plain"), "\"plain\"");
        assert_eq!(quoted("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(quoted("two\nlines"), "\"two\\u000alines\"");
        assert_eq!(object(&[("a", "1".into())]), "{\"a\":1}");
    }

    #[test]
    fn a_report_is_written_as_markdown_and_as_json() {
        let report = Report {
            environment: Environment {
                git: "git version 2.54.0".into(),
                os: "macos".into(),
                arch: "aarch64".into(),
                cpus: 10,
                commits: 2_000,
                files: 300,
                pitui_git: "0.1.0",
            },
            samples: vec![Sample {
                name: "refs".into(),
                iterations: 2,
                total: Duration::from_micros(3_500),
                fastest: Duration::from_micros(1_000),
                median: Duration::from_micros(1_500),
                slowest: Duration::from_micros(2_000),
                bytes: 0,
            }],
            total: Duration::from_micros(3_500),
        };
        let markdown = markdown(&report);
        assert!(
            markdown.contains("git version 2.54.0 | os macos | arch aarch64 | cpus 10"),
            "{markdown}"
        );
        assert!(markdown.contains("| refs | 2 | 1.5 | 1.0 | 2.0 |"));
        // Not even a path separator: nothing of a repository can be in it.
        assert!(!markdown.contains('/'));
        assert_eq!(
            json(&report),
            concat!(
                "{\"environment\":{\"git\":\"git version 2.54.0\",\"os\":\"macos\",\"arch\":\"aarch64\",",
                "\"cpus\":10,\"commits\":2000,\"files\":300,\"pitui_git\":\"0.1.0\"},",
                "\"samples\":[{\"name\":\"refs\",\"iterations\":2,\"total_ms\":3.5,\"median_ms\":1.5,",
                "\"fastest_ms\":1.0,\"slowest_ms\":2.0,\"bytes\":0}],\"total_ms\":3.5}"
            )
        );
    }

    #[test]
    fn a_fixture_that_cannot_be_built_is_refused_before_anything_is_written() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("repo");
        let empty = Fixture {
            commits: 0,
            files: 3,
            edits_per_commit: 1,
            bytes_per_file: 64,
        };
        let found = build(&dir, &empty).unwrap_err();
        assert_eq!(
            found.to_string(),
            format!("{BUILD_COMMAND}: A fixture needs at least one commit; nothing was written")
        );
        let bare = Fixture {
            commits: 1,
            files: 0,
            edits_per_commit: 1,
            bytes_per_file: 64,
        };
        let found = build(&dir, &bare).unwrap_err();
        assert_eq!(
            found.to_string(),
            format!("{BUILD_COMMAND}: A fixture needs at least one file; nothing was written")
        );
        let still = Fixture {
            commits: 2,
            files: 3,
            edits_per_commit: 0,
            bytes_per_file: 64,
        };
        let found = build(&dir, &still).unwrap_err();
        assert!(
            found.to_string().contains("rewrites at least one file"),
            "{}",
            found.to_string()
        );
        // Nothing was made for any of them.
        assert!(!dir.exists());
    }

    #[test]
    fn a_directory_that_holds_something_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("repo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("kept.txt"), "kept\n").unwrap();
        let found = build(&dir, &Fixture::default()).unwrap_err();
        assert!(
            found.to_string().contains("already holds something"),
            "{}",
            found.to_string()
        );
        // Nothing was removed to make room.
        assert_eq!(fs::read_to_string(dir.join("kept.txt")).unwrap(), "kept\n");
    }

    #[test]
    fn the_iteration_count_is_clamped() {
        assert_eq!(0usize.clamp(1, MAX_ITERATIONS), 1);
        assert_eq!(usize::MAX.clamp(1, MAX_ITERATIONS), MAX_ITERATIONS);
        assert_eq!(MAX_ITERATIONS, 100);
    }
}
