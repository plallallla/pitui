//! Statistics over a range of commits: who committed, when, and which
//! directories the work touched — the numbers behind the client's statistics
//! page and its directory heat map.
//!
//! One `git log --numstat -z` walk reads everything: the commit's parents, its
//! author and author date, and the files it changed, renames as two paths.
//! Nothing here is estimated from a sample; a history longer than the limit is
//! reported as truncated rather than counted as if it were whole. An empty
//! repository is an empty statistic, not a failure.
//!
//! Weekday and hour are read from the author's own clock — `%aI` names the
//! author's offset — because that is when the work was done for the person who
//! did it, whatever machine runs this.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::Path,
    sync::atomic::AtomicBool,
};

use pitui_core::CommitHash;

use crate::GitFailure;

use super::{is_full_oid, run_git_unless};

/// The most commits one statistic reads; a longer history is truncated.
pub const MAX_STATS_COMMITS: usize = 50_000;

/// The most directories the heat map lists; the rest are the cooler ones.
pub const MAX_DIRECTORIES: usize = 10_000;

/// Where the walk starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatsScope {
    /// The current branch, from `HEAD`.
    Head,
    /// One commit, which the client resolves from a branch or a tag it lists.
    Commit(CommitHash),
    /// Every ref: branches, tags, the stash and the remotes alike.
    All,
}

/// What to count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatsRequest {
    pub scope: StatsScope,
    /// Only commits committed at or after this instant (`--since=`); the
    /// client writes strict ISO 8601.
    pub since: Option<String>,
    /// Only commits committed before this instant (`--until=`).
    pub until: Option<String>,
    /// The most commits read; clamped to [`MAX_STATS_COMMITS`].
    pub limit: usize,
}

/// Commits by one author.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorCount {
    pub name: String,
    pub email: String,
    pub commits: u32,
}

/// Commits in one month, by the author's clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonthCount {
    pub year: i32,
    /// 1..=12.
    pub month: u8,
    pub commits: u32,
}

/// How much work happened under one directory; the root directory is the
/// empty path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryHeat {
    /// Path without a trailing slash; empty for the root.
    pub path: String,
    /// Commits that changed at least one file under it, subdirectories
    /// included.
    pub commits: u32,
    /// Distinct files changed under it, subdirectories included.
    pub files: u32,
    /// Commits that changed a file directly in it, subdirectories excluded.
    pub own_commits: u32,
}

/// The numbers of one range; the default is the statistic of nothing, which
/// an empty repository yields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Commits read, merges included.
    pub commits: usize,
    /// Commits with more than one parent.
    pub merges: usize,
    /// More commits matched than the limit allowed to read.
    pub truncated: bool,
    /// Author date of the oldest commit read, strict ISO 8601.
    pub first: Option<String>,
    /// Author date of the newest commit read.
    pub last: Option<String>,
    /// Authors by commit count, most first; ties by name.
    pub by_author: Vec<AuthorCount>,
    /// Monday first, Sunday last.
    pub by_weekday: [u32; 7],
    /// Midnight first.
    pub by_hour: [u32; 24],
    /// Every month from the first commit to the last, zero-filled, oldest
    /// first.
    pub by_month: Vec<MonthCount>,
    /// Directories by commit count, most first; ties by path.
    pub directories: Vec<DirectoryHeat>,
    /// More directories matched than were listed.
    pub directories_truncated: bool,
    /// Lines numstat attributed to text files; binary files count for nothing.
    pub lines_added: u64,
    pub lines_removed: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StatsError {
    /// The cancel flag was set; Git was stopped and nothing counts.
    Cancelled,
    Git(GitFailure),
    /// A date or an object id the request names that cannot be handed to Git
    /// as it stands.
    Refused(String),
}

impl std::fmt::Display for StatsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(formatter, "stopped"),
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Refused(reason) => write!(formatter, "{reason}"),
        }
    }
}

impl std::error::Error for StatsError {}

impl From<GitFailure> for StatsError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Fields of [`STATS_FORMAT`] before the numstat lines: id, parents, author
/// name, author mail, author date, each NUL-terminated.
const HEADER_FIELDS: usize = 5;

const STATS_FORMAT: &str = "--format=%x01%H%x00%P%x00%aN%x00%aE%x00%aI%x00";

/// Counts the commits of a range inside `root`.
///
/// A scope that names a commit takes a full object id only — the client
/// resolves names, so no typed text ever reaches Git as a revision — and the
/// dates must be dates without a line break in them. An unborn `HEAD` is an
/// empty statistic. Git is stopped the moment `cancel` is set.
pub fn stats(
    root: &Path,
    request: &StatsRequest,
    cancel: &AtomicBool,
) -> Result<Stats, StatsError> {
    let scope = match &request.scope {
        StatsScope::Head => None,
        StatsScope::Commit(oid) => {
            if !is_full_oid(&oid.0) {
                return Err(StatsError::Refused(format!(
                    "{oid:?} is not a full commit id"
                )));
            }
            Some(OsString::from(oid.0.clone()))
        }
        StatsScope::All => Some(OsString::from("--all")),
    };
    let since = date_arg("--since=", request.since.as_deref())?;
    let until = date_arg("--until=", request.until.as_deref())?;
    let limit = request.limit.clamp(1, MAX_STATS_COMMITS);
    if scope.is_none() {
        // `git log` fails on an unborn branch; there is nothing to count then.
        match run_git_unless(
            root,
            ["rev-parse", "--verify", "--quiet", "HEAD"],
            &[0, 1],
            cancel,
        )? {
            None => return Err(StatsError::Cancelled),
            Some(output) if output.status.code() == Some(1) => return Ok(Stats::default()),
            Some(_) => {}
        }
    }
    let mut args = vec![
        OsString::from("log"),
        OsString::from(STATS_FORMAT),
        OsString::from("--numstat"),
        OsString::from("-z"),
        OsString::from("-M"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(format!("--max-count={}", limit + 1)),
    ];
    args.extend(since);
    args.extend(until);
    args.extend(scope);
    let output = match run_git_unless(root, args, &[0], cancel)? {
        Some(output) => output,
        None => return Err(StatsError::Cancelled),
    };
    Ok(tally(&output.stdout, limit))
}

/// `--since=<date>` as one argument, or `None`. A date opens with a day the
/// calendar has — `2026-12-26`, or a full instant after it — so that nothing
/// typed could be taken for an option or carry a line; Git judges the rest.
fn date_arg(flag: &str, date: Option<&str>) -> Result<Option<OsString>, StatsError> {
    let Some(date) = date else {
        return Ok(None);
    };
    let refused = date.len() <= 64
        && !date.starts_with('-')
        && !date.chars().any(char::is_control)
        && calendar_day(date).is_some();
    if !refused {
        return Err(StatsError::Refused(format!(
            "{date:?} is not a date Git can read (2026-12-26, or a full instant such as 2026-12-26T00:00:00+08:00)"
        )));
    }
    Ok(Some(OsString::from(format!("{flag}{date}"))))
}

/// The `YYYY-MM-DD` a date opens with, when the calendar has that day.
fn calendar_day(text: &str) -> Option<(i32, u8, u8)> {
    let bytes = text.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let number = |from: usize, to: usize| {
        text.get(from..to)
            .filter(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|part| part.parse().ok())
    };
    let year = number(0, 4)?;
    let month = number(5, 7)?;
    let day = number(8, 10)?;
    let (month, day) = (u8::try_from(month).ok()?, u8::try_from(day).ok()?);
    ((1..=12).contains(&month) && (1..=31).contains(&day)).then_some((year, month, day))
}

/// One changed file of a commit, as numstat names it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Change {
    added: Option<u64>,
    removed: Option<u64>,
    path: String,
    /// The other name of a rename.
    previous: Option<String>,
}

/// One commit as the walk printed it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    /// Parent ids separated by spaces; empty for a root commit.
    parents: String,
    author: String,
    mail: String,
    date: String,
    changes: Vec<Change>,
}

/// Splits one `git log --numstat -z` run into its records, keeping at most
/// `limit` and reporting whether more followed.
///
/// With `-z` the record is `<oid> NUL <parents> NUL <name> NUL <mail> NUL
/// <date> NUL`, then a newline and the numstat lines, each NUL-terminated:
/// `<added> TAB <removed> TAB <path>` for a file, ` TAB NUL <old> NUL <new>`
/// after the counts for a rename, and `-` for both counts of a binary file. A
/// merge lists no lines at all. (Verified with 2.54 and 2.56.)
fn records(bytes: &[u8], limit: usize) -> (Vec<Record>, bool) {
    let text = String::from_utf8_lossy(bytes);
    let mut records = Vec::new();
    for chunk in text.split('\x01').filter(|chunk| !chunk.is_empty()) {
        if records.len() == limit {
            return (records, true);
        }
        let mut fields = chunk
            .split('\0')
            .map(|field| field.trim_start_matches('\n'));
        let mut header = fields.by_ref().take(HEADER_FIELDS);
        header.next();
        let record = Record {
            parents: header.next().unwrap_or("").to_string(),
            author: header.next().unwrap_or("").to_string(),
            mail: header.next().unwrap_or("").to_string(),
            date: header.next().unwrap_or("").to_string(),
            changes: Vec::new(),
        };
        let mut record = record;
        while let Some(field) = fields.next() {
            if field.is_empty() {
                continue;
            }
            let mut numbers = field.split('\t');
            let (added, removed) = match (numbers.next(), numbers.next()) {
                (Some(a), Some(r)) => (a.parse::<u64>().ok(), r.parse::<u64>().ok()),
                _ => (None, None),
            };
            let path = numbers.next().unwrap_or("");
            if path.is_empty() {
                let previous = fields.next().unwrap_or("");
                let path = fields.next().unwrap_or("");
                record.changes.push(Change {
                    added,
                    removed,
                    path: path.to_string(),
                    previous: Some(previous.to_string()),
                });
            } else {
                record.changes.push(Change {
                    added,
                    removed,
                    path: path.to_string(),
                    previous: None,
                });
            }
        }
        records.push(record);
    }
    (records, false)
}

#[derive(Default)]
struct Directory {
    commits: u32,
    files: HashSet<String>,
    own_commits: u32,
}

/// Folds the records into a [`Stats`].
fn tally(bytes: &[u8], limit: usize) -> Stats {
    let (records, truncated) = records(bytes, limit);
    let mut stats = Stats {
        truncated,
        ..Stats::default()
    };
    let mut authors: HashMap<(String, String), u32> = HashMap::new();
    let mut directories: HashMap<String, Directory> = HashMap::new();
    let mut months: HashMap<i32, u32> = HashMap::new();
    let (mut first, mut last): (Option<i64>, Option<i64>) = (None, None);
    for record in &records {
        stats.commits += 1;
        if record
            .parents
            .split(' ')
            .filter(|parent| !parent.is_empty())
            .count()
            > 1
        {
            stats.merges += 1;
        }
        // Git walks newest first by commit time; the author's clock may say
        // otherwise, so the ends of the range are compared as instants.
        if let Some(instant) = instant(&record.date) {
            if first.is_none_or(|seen| instant < seen) {
                first = Some(instant);
                stats.first = Some(record.date.clone());
            }
            if last.is_none_or(|seen| instant > seen) {
                last = Some(instant);
                stats.last = Some(record.date.clone());
            }
        }
        *authors
            .entry((record.author.clone(), record.mail.clone()))
            .or_default() += 1;
        if let Some((year, month, day, hour)) = local_parts(&record.date) {
            if hour <= 23 {
                stats.by_hour[usize::from(hour)] += 1;
            }
            if let Some(day) = weekday(year, month, day) {
                stats.by_weekday[day] += 1;
            }
            *months
                .entry(year * 12 + (i32::from(month) - 1))
                .or_default() += 1;
        }
        // A commit counts once for every directory it touched, however many
        // files it changed there.
        let mut touched: HashSet<String> = HashSet::new();
        let mut own: HashSet<String> = HashSet::new();
        for change in &record.changes {
            if let (Some(added), Some(removed)) = (change.added, change.removed) {
                stats.lines_added += added;
                stats.lines_removed += removed;
            }
            // A rename left one directory and arrived in another: both were
            // touched.
            for name in std::iter::once(change.path.as_str()).chain(change.previous.as_deref()) {
                for (index, directory) in ancestors(name).into_iter().enumerate() {
                    touched.insert(directory.clone());
                    if index == 0 {
                        own.insert(directory.clone());
                    }
                    directories
                        .entry(directory)
                        .or_default()
                        .files
                        .insert(name.to_string());
                }
            }
        }
        for directory in touched {
            directories.entry(directory).or_default().commits += 1;
        }
        for directory in own {
            directories.entry(directory).or_default().own_commits += 1;
        }
    }
    let mut by_author: Vec<AuthorCount> = authors
        .into_iter()
        .map(|((name, email), commits)| AuthorCount {
            name,
            email,
            commits,
        })
        .collect();
    by_author.sort_by(|a, b| b.commits.cmp(&a.commits).then_with(|| a.name.cmp(&b.name)));
    stats.by_author = by_author;
    stats.by_month = fill_months(&months);
    let mut heat: Vec<DirectoryHeat> = directories
        .into_iter()
        .map(|(path, directory)| DirectoryHeat {
            path,
            commits: directory.commits,
            files: directory.files.len() as u32,
            own_commits: directory.own_commits,
        })
        .collect();
    heat.sort_by(|a, b| b.commits.cmp(&a.commits).then_with(|| a.path.cmp(&b.path)));
    stats.directories_truncated = heat.len() > MAX_DIRECTORIES;
    heat.truncate(MAX_DIRECTORIES);
    stats.directories = heat;
    stats
}

/// Every directory a path is in, nearest first: `src/desktop/x.rs` is in
/// `src/desktop`, `src` and the root.
fn ancestors(path: &str) -> Vec<String> {
    let mut directories = vec![String::new()];
    let mut current = String::new();
    if let Some((_, parents)) = path.split('/').collect::<Vec<_>>().split_last() {
        for component in parents {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(component);
            directories.push(current.clone());
        }
    }
    directories.reverse();
    directories
}

/// The months between the first and the last commit with a count, zero-filled
/// and oldest first.
fn fill_months(months: &HashMap<i32, u32>) -> Vec<MonthCount> {
    let Some(first) = months.keys().copied().min() else {
        return Vec::new();
    };
    let last = months.keys().copied().max().unwrap_or(first);
    (first..=last)
        .map(|index| MonthCount {
            year: index.div_euclid(12),
            month: (index.rem_euclid(12)) as u8 + 1,
            commits: months.get(&index).copied().unwrap_or(0),
        })
        .collect()
}

/// The year, month, day and hour of a strict ISO 8601 instant as `%aI` writes
/// it: `2026-12-26T13:18:26+08:00`, in the author's offset.
fn local_parts(iso: &str) -> Option<(i32, u8, u8, u8)> {
    let bytes = iso.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || !matches!(bytes[19], b'Z' | b'+' | b'-')
    {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<u32> {
        let text = iso.get(from..to)?;
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse().ok())
            .flatten()
    };
    let year = i32::try_from(number(0, 4)?).ok()?;
    let month = u8::try_from(number(5, 7)?).ok()?;
    let day = u8::try_from(number(8, 10)?).ok()?;
    let hour = u8::try_from(number(11, 13)?).ok()?;
    (1..=12)
        .contains(&month)
        .then_some((year, month, day, hour))
}

/// The instant of a strict ISO 8601 time as `%aI` writes it, in seconds
/// since the epoch with its offset applied, so two of them compare as the
/// instants they are however their offsets differ.
fn instant(iso: &str) -> Option<i64> {
    let (year, month, day, hour) = local_parts(iso)?;
    let number =
        |from: usize, to: usize| iso.get(from..to).and_then(|part| part.parse::<i64>().ok());
    let minute = number(14, 16)?;
    let second = number(17, 19)?;
    let offset = match iso.as_bytes()[19] {
        b'Z' => 0,
        sign => {
            if iso.as_bytes().get(22) != Some(&b':') {
                return None;
            }
            let hours = number(20, 22)?;
            let minutes = number(23, 25)?;
            i64::from(if sign == b'+' { 1 } else { -1 }) * (hours * 3600 + minutes * 60)
        }
    };
    Some(
        (days_from_civil(year, month, day) * 24 + i64::from(hour)) * 3600 + minute * 60 + second
            - offset,
    )
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let year = i64::from(if month <= 2 { year - 1 } else { year });
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let day_of_era =
        i64::from(day) - 1 + (153 * shifted + 2) / 5 + 365 * year_of_era + year_of_era / 4
            - year_of_era / 100;
    era * 146_097 + day_of_era - 719_468
}

/// The day of the week of a proleptic Gregorian date, Monday first (Sakamoto's
/// method); `None` for a day no month has.
fn weekday(year: i32, month: u8, day: u8) -> Option<usize> {
    const OFFSETS: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    const DAYS: [u8; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let longest = if month == 2 && leap {
        29
    } else {
        *DAYS.get(usize::from(month).checked_sub(1)?)?
    };
    if day == 0 || day > longest {
        return None;
    }
    let year = if month < 3 { year - 1 } else { year };
    let sunday_first = (year + year.div_euclid(4) - year.div_euclid(100)
        + year.div_euclid(400)
        + OFFSETS[usize::from(month) - 1]
        + i32::from(day))
    .rem_euclid(7);
    Some((sunday_first as usize + 6) % 7)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";

    fn line(path: &str, added: u64, removed: u64) -> String {
        format!("{added}\t{removed}\t{path}\0")
    }

    #[test]
    fn a_record_splits_into_its_header_and_its_changes() {
        let bytes = format!(
            "\x01{A}\0{B}\0Ada\0<ada@x>\x002026-12-26T13:18:26+08:00\0\n{}\x01{B}\0\0Bob\0<bob@x>\x002026-12-25T09:00:00+00:00\0\n2\t0\t\0old.txt\0new.txt\0-\t-\tbin.dat\0",
            line("src/a.rs", 3, 1)
        );
        let (records, truncated) = records(bytes.as_bytes(), 10);
        assert!(!truncated);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].parents, B);
        assert_eq!(records[0].author, "Ada");
        assert_eq!(records[0].mail, "<ada@x>");
        assert_eq!(records[0].date, "2026-12-26T13:18:26+08:00");
        assert_eq!(records[0].changes.len(), 1);
        assert_eq!(records[0].changes[0].path, "src/a.rs");
        assert_eq!(records[0].changes[0].added, Some(3));
        assert_eq!(records[1].parents, "");
        assert_eq!(records[1].changes.len(), 2);
        assert_eq!(records[1].changes[0].path, "new.txt");
        assert_eq!(records[1].changes[0].previous.as_deref(), Some("old.txt"));
        assert_eq!(records[1].changes[1].added, None, "binary");
        assert_eq!(records[1].changes[1].path, "bin.dat");
    }

    #[test]
    fn a_merge_without_changes_and_an_empty_output_parse() {
        let (parsed, truncated) = records(
            format!("\x01{A}\0{B} {B}\0Ada\0<a@x>\x002026-01-01T00:00:00Z\0\n").as_bytes(),
            10,
        );
        assert!(!truncated);
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].changes.is_empty());
        assert_eq!(records(b"", 10), (Vec::new(), false));
    }

    #[test]
    fn the_limit_cuts_the_records_and_reports_more() {
        let mut bytes = String::new();
        for index in 0..5 {
            bytes.push_str(&format!(
                "\x01{index:040}\0\0Ada\0<a@x>\x002026-01-01T01:00:00+00:00\0\n"
            ));
            bytes.push_str(&line("f", 1, 0));
        }
        let (parsed, truncated) = records(bytes.as_bytes(), 3);
        assert_eq!(parsed.len(), 3);
        assert!(truncated);
        let (_, truncated) = records(bytes.as_bytes(), 5);
        assert!(!truncated);
    }

    #[test]
    fn a_directory_is_in_every_directory_above_it() {
        assert_eq!(ancestors("a.rs"), vec![""]);
        assert_eq!(
            ancestors("src/desktop/x.rs"),
            vec!["src/desktop", "src", ""]
        );
        assert_eq!(ancestors("src/"), vec!["src", ""]);
        assert_eq!(ancestors(""), vec![""]);
    }

    #[test]
    fn a_weekday_is_read_off_the_calendar() {
        // 2026-12-26 is a Saturday; 2024-02-29 a Thursday; 2000-01-01 a Saturday.
        assert_eq!(weekday(2026, 12, 26), Some(5));
        assert_eq!(weekday(2024, 2, 29), Some(3));
        assert_eq!(weekday(2000, 1, 1), Some(5));
        assert_eq!(weekday(2023, 2, 29), None);
        assert_eq!(weekday(2023, 4, 31), None);
        assert_eq!(weekday(2023, 0, 1), None);
        assert_eq!(weekday(2023, 13, 1), None);
    }

    #[test]
    fn an_iso_instant_yields_the_author_s_local_clock() {
        assert_eq!(
            local_parts("2026-12-26T13:18:26+08:00"),
            Some((2026, 12, 26, 13))
        );
        assert_eq!(local_parts("2026-12-26T01:00:00Z"), Some((2026, 12, 26, 1)));
        assert_eq!(local_parts("2026-12-26"), None);
        assert_eq!(local_parts("2026-13-26T01:00:00Z"), None);
        assert_eq!(local_parts("2026-12-26T1:00:00Z"), None);
        assert_eq!(local_parts("2026-12-26T01:00:00"), None);
    }

    #[test]
    fn instants_compare_across_offsets() {
        let epoch = instant("1970-01-01T00:00:00Z");
        assert_eq!(epoch, Some(0));
        assert_eq!(instant("1970-01-01T08:00:00+08:00"), epoch);
        assert_eq!(instant("1969-12-31T19:00:00-05:00"), epoch);
        assert_eq!(
            instant("2026-12-26T13:18:26+08:00"),
            instant("2026-12-26T05:18:26Z")
        );
        assert!(instant("2026-12-26T13:18:26+08:00") < instant("2026-12-26T05:18:27Z"));
        assert_eq!(
            instant("2026-12-26T13:18:26+0800"),
            None,
            "Git writes a colon"
        );
        assert_eq!(instant("2026-12-26"), None);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
    }

    #[test]
    fn months_are_zero_filled_between_the_first_and_the_last() {
        let months = HashMap::from([(2026 * 12 + 11, 3), (2026 * 12, 1)]);
        let filled = fill_months(&months);
        assert_eq!(filled.len(), 12);
        assert_eq!(
            filled[0],
            MonthCount {
                year: 2026,
                month: 1,
                commits: 1
            }
        );
        assert_eq!(filled[1].commits, 0);
        assert_eq!(
            filled[11],
            MonthCount {
                year: 2026,
                month: 12,
                commits: 3
            }
        );
        assert!(fill_months(&HashMap::new()).is_empty());
    }

    #[test]
    fn a_tally_counts_authors_hours_and_directories_once_per_commit() {
        let mut bytes = String::new();
        bytes.push_str("\x01{A}\0\0Ada\0<ada@x>\x002026-12-26T13:18:26+08:00\0\n");
        bytes.push_str(&line("src/a.rs", 3, 1));
        bytes.push_str(&line("src/b.rs", 1, 0));
        bytes.push_str("\x01{B}\0{A} 3333\0Bob\0<bob@x>\x002026-12-27T09:00:00+00:00\0\n");
        bytes.push_str("5\t2\t\0old.txt\0src-old/c.rs\0");
        let stats = tally(bytes.as_bytes(), 10);
        assert_eq!(stats.commits, 2);
        assert_eq!(stats.merges, 1);
        assert_eq!(stats.lines_added, 9);
        assert_eq!(stats.lines_removed, 3);
        assert_eq!(stats.by_author.len(), 2);
        assert_eq!(stats.by_author[0].name, "Ada");
        assert_eq!(stats.by_author[0].commits, 1);
        assert_eq!(
            stats.by_weekday,
            [0, 0, 0, 0, 0, 1, 1],
            "a Saturday and a Sunday"
        );
        assert_eq!(stats.by_hour[13], 1);
        assert_eq!(stats.by_hour[9], 1);
        assert_eq!(stats.by_month.len(), 1);
        let root = stats
            .directories
            .iter()
            .find(|heat| heat.path.is_empty())
            .unwrap();
        assert_eq!(root.commits, 2);
        assert_eq!(root.files, 4);
        assert_eq!(root.own_commits, 1, "the rename touched a file at the root");
        let src = stats
            .directories
            .iter()
            .find(|heat| heat.path == "src")
            .unwrap();
        assert_eq!(src.commits, 1, "two files in one commit count once");
        assert_eq!(src.files, 2);
        assert_eq!(src.own_commits, 1);
        let old = stats
            .directories
            .iter()
            .find(|heat| heat.path == "src-old")
            .unwrap();
        assert_eq!(old.files, 1);
        assert!(!stats.directories_truncated);
        assert_eq!(stats.first.as_deref(), Some("2026-12-26T13:18:26+08:00"));
        assert_eq!(stats.last.as_deref(), Some("2026-12-27T09:00:00+00:00"));
        // Written oldest first, as no walk of Git would: the ends still hold.
        let reversed = format!(
            "\x01{B}\0{A} 3333\0Bob\0<bob@x>\x002026-12-27T09:00:00+00:00\0\n5\t2\t\0old.txt\0src-old/c.rs\0\x01{A}\0\0Ada\0<ada@x>\x002026-12-26T13:18:26+08:00\0\n{}{}",
            line("src/a.rs", 3, 1),
            line("src/b.rs", 1, 0)
        );
        let stats = tally(reversed.as_bytes(), 10);
        assert_eq!(stats.first.as_deref(), Some("2026-12-26T13:18:26+08:00"));
        assert_eq!(stats.last.as_deref(), Some("2026-12-27T09:00:00+00:00"));
        assert_eq!(stats.commits, 2);
    }

    #[test]
    fn a_date_is_checked_before_git_sees_it() {
        assert!(date_arg("--since=", Some("2026-12-26")).unwrap().is_some());
        assert!(
            date_arg("--since=", Some("2026-12-26T00:00:00+08:00"))
                .unwrap()
                .is_some()
        );
        assert!(date_arg("--since=", None).unwrap().is_none());
        for bad in [
            "",
            "-1 day",
            "yesterday",
            "2026-13-01",
            "2026/12/26",
            "2026-12-26\n",
        ] {
            assert!(date_arg("--since=", Some(bad)).is_err(), "{bad:?}");
        }
    }
}
