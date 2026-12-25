//! The activity list of the desktop client: every fetch, push, pull, clone and
//! connection test the app runs, with its progress, its cancel and its
//! outcome.
//!
//! The log is the model behind the activity panel and nothing else: it holds
//! what was heard about a job and never runs Git — the jobs run elsewhere and
//! report through these methods, which are all plain state changes that answer
//! whether they changed anything. Two rules carry the module. Nothing Git said
//! reaches the list as it was said: every line goes through [`sanitize`], which
//! replaces a URL — and the credentials inside it — with `<url>`. And the log
//! only ever grows at the front, so [`ActivityLog::items`] is newest first,
//! while [`ActivityLog::live`] and [`ActivityLog::active_for`] walk oldest
//! first, which is the order a queue and a list of rows each want.

use std::path::{Path, PathBuf};
use std::time::Instant;

/// The id of an activity in the log, counting up from the first one queued
/// into it. Ids are never reused, and a fresh log starts over.
pub type ActivityId = u64;

/// How many lines of detail one activity keeps; past it the oldest go.
pub const DETAIL_LINES: usize = 200;

/// How many finished activities [`ActivityLog::retain`] is meant to be called
/// with: the panel's history, live ones not counted.
pub const RETAINED: usize = 50;

/// What a sanitized line may be long, in characters, ellipsis included.
const LINE_CHARS: usize = 200;

/// What stands in for a URL in a sanitized line.
const URL: &str = "<url>";

/// What a job does. The fetch fields say which remotes it covers and whether
/// the app asked for it itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActivityKind {
    /// A fetch of one remote, or of every remote there is; `automatic` when
    /// the interval started it rather than the user.
    Fetch { all: bool, automatic: bool },
    /// A clone into the clone directory.
    Clone,
    /// A push to the remote [`Activity::remote`] names.
    Push,
    /// A pull of the current branch's upstream on the remote
    /// [`Activity::remote`] names.
    Pull,
}

/// Where a job is. The first three are live — the panel shows them as running
/// and the log counts them in [`ActivityLog::live`] — and the last three are
/// terminal: nothing changes them afterwards, except [`ActivityLog::finish`],
/// which reports what the job did regardless of what was asked of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityState {
    /// Waiting for its turn.
    Queued,
    /// Git is running.
    Running,
    /// Git is running, and was told to stop; the job has not ended yet.
    Cancelling,
    /// Ended as asked, with or without a summary.
    Succeeded,
    /// Ended with a failure.
    Failed,
    /// Ended before it could finish, by a cancel or a kill.
    Cancelled,
}

impl ActivityState {
    /// Whether nothing more happens to a job in this state: one of
    /// [`Succeeded`](Self::Succeeded), [`Failed`](Self::Failed) or
    /// [`Cancelled`](Self::Cancelled).
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// One progress line as Git reported it, kept whole and also turned into a
/// line of [`Activity::detail`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgressLine {
    /// What stage Git is in, as its own words name it: `Receiving objects`.
    pub phase: String,
    /// How far the stage is, 0 to 100; `None` when Git said no number.
    pub percent: Option<u8>,
    /// The rest of what Git said: counts, sizes, a rate.
    pub detail: Option<String>,
}

/// Why a job failed, in the panel's words and in Git's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The category the panel sorts by: `Authentication`, `Host key`,
    /// `Network`, `Timeout`, `Not found` or `Git`.
    pub kind: String,
    /// What Git said, as [`ActivityLog::finish`] keeps it: sanitized — no URL,
    /// no control character — and no longer than [`sanitize`] allows.
    pub message: String,
    /// One sentence saying what the user can do about it.
    pub hint: String,
}

/// One job and everything heard about it. Times are the caller's — every
/// method that moves an activity takes a `now` — so nothing here reads a clock
/// and a test can pass fixed ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    /// Its id in the log.
    pub id: ActivityId,
    /// What job it is.
    pub kind: ActivityKind,
    /// What the window calls the repository: `kit`, or `kit · feature` for a
    /// branch. Only ever shown, never parsed.
    pub repo_label: String,
    /// The repository's common dir, the key two activities of the same
    /// repository share; `None` for a clone or a test that belongs to no
    /// repository, which therefore never dedupes against anything.
    pub repo_key: Option<PathBuf>,
    /// The remote's name, the clone's target name, or the tested URL's host.
    pub remote: Option<String>,
    /// Where the job is.
    pub state: ActivityState,
    /// When it was queued.
    pub enqueued_at: Instant,
    /// When it started running; `None` while queued and for a job that ended
    /// without ever running.
    pub started_at: Option<Instant>,
    /// When it ended; `None` while it is live.
    pub finished_at: Option<Instant>,
    /// The last progress line heard, kept after the job ended.
    pub progress: Option<ProgressLine>,
    /// What was heard along the way, sanitized, newest last, at most
    /// [`DETAIL_LINES`] lines.
    pub detail: Vec<String>,
    /// Why it failed; `Some` only in [`Failed`](ActivityState::Failed).
    pub failure: Option<Failure>,
    /// What it achieved, in a few words (`2 updates`); `Some` only in
    /// [`Succeeded`](ActivityState::Succeeded), and only when there is
    /// something to say.
    pub summary: Option<String>,
}

/// Every activity the app ran, newest first, and the id the next one takes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityLog {
    /// Newest first, so the front is what was queued last.
    items: Vec<Activity>,
    next_id: ActivityId,
}

impl ActivityLog {
    /// Records a job as [`Queued`](ActivityState::Queued) and returns its id.
    /// It goes to the front of [`items`](Self::items), and its times are
    /// `enqueued_at: now` and nothing else.
    pub fn enqueue(
        &mut self,
        kind: ActivityKind,
        repo_label: impl Into<String>,
        repo_key: Option<PathBuf>,
        remote: Option<String>,
        now: Instant,
    ) -> ActivityId {
        let id = self.next_id;
        self.next_id += 1;
        self.items.insert(
            0,
            Activity {
                id,
                kind,
                repo_label: repo_label.into(),
                repo_key,
                remote,
                state: ActivityState::Queued,
                enqueued_at: now,
                started_at: None,
                finished_at: None,
                progress: None,
                detail: Vec::new(),
                failure: None,
                summary: None,
            },
        );
        id
    }

    /// Moves a queued job to [`Running`](ActivityState::Running) and records
    /// when. `false` — and nothing changed — for any other state or an id the
    /// log does not hold.
    pub fn start(&mut self, id: ActivityId, now: Instant) -> bool {
        let Some(activity) = self.get_mut(id) else {
            return false;
        };
        if activity.state != ActivityState::Queued {
            return false;
        }
        activity.state = ActivityState::Running;
        activity.started_at = Some(now);
        true
    }

    /// Keeps `line` as the job's progress and appends what it reads as to
    /// [`Activity::detail`]. Heard only while the job is
    /// [`Running`](ActivityState::Running) or
    /// [`Cancelling`](ActivityState::Cancelling): a queued job has no progress
    /// and an ended one is not rewritten.
    pub fn progress(&mut self, id: ActivityId, line: ProgressLine) {
        let Some(activity) = self.get_mut(id) else {
            return;
        };
        if !matches!(
            activity.state,
            ActivityState::Running | ActivityState::Cancelling
        ) {
            return;
        }
        let text = progress_text(&line);
        activity.progress = Some(line);
        activity.push_detail(text);
    }

    /// Appends `line`, sanitized, to [`Activity::detail`]. Heard while the job
    /// is live — queued, running or cancelling — and never after it ended.
    /// Past [`DETAIL_LINES`] lines the oldest go, and a line that sanitizes to
    /// nothing is not kept at all.
    pub fn note(&mut self, id: ActivityId, line: impl Into<String>) {
        let Some(activity) = self.get_mut(id) else {
            return;
        };
        if activity.state.is_terminal() {
            return;
        }
        let text = sanitize(&line.into());
        activity.push_detail(text);
    }

    /// Asks a job to stop. A queued one has nothing to stop, so it ends as
    /// [`Cancelled`](ActivityState::Cancelled) right here, `finished_at: now`;
    /// a running one becomes [`Cancelling`](ActivityState::Cancelling) and
    /// ends when the job reports. `false` for a job that is already
    /// cancelling or ended, and for an id the log does not hold.
    pub fn request_cancel(&mut self, id: ActivityId, now: Instant) -> bool {
        let Some(activity) = self.get_mut(id) else {
            return false;
        };
        match activity.state {
            ActivityState::Queued => {
                activity.state = ActivityState::Cancelled;
                activity.finished_at = Some(now);
                true
            }
            ActivityState::Running => {
                activity.state = ActivityState::Cancelling;
                true
            }
            _ => false,
        }
    }

    /// Records how a live job ended and when, and returns whether it did:
    /// `Ok(summary)` makes it [`Succeeded`](ActivityState::Succeeded),
    /// `Err(failure)` makes it [`Failed`](ActivityState::Failed) with the
    /// failure's message sanitized. A job that was asked to cancel and still
    /// succeeded says so — the log keeps what happened, not what was requested.
    /// `false` — and nothing changed — for a job that already ended or an id
    /// the log does not hold.
    pub fn finish(
        &mut self,
        id: ActivityId,
        result: Result<Option<String>, Failure>,
        now: Instant,
    ) -> bool {
        let Some(activity) = self.get_mut(id) else {
            return false;
        };
        if activity.state.is_terminal() {
            return false;
        }
        match result {
            Ok(summary) => {
                activity.state = ActivityState::Succeeded;
                activity.summary = summary;
                activity.failure = None;
            }
            Err(failure) => {
                activity.state = ActivityState::Failed;
                activity.failure = Some(Failure {
                    message: sanitize(&failure.message),
                    ..failure
                });
                activity.summary = None;
            }
        }
        activity.finished_at = Some(now);
        self.retain(RETAINED);
        true
    }

    /// Records that a running job's process was done away with: it ends as
    /// [`Cancelled`](ActivityState::Cancelled), `finished_at: now`. A queued
    /// job is not the process's to end — [`request_cancel`](Self::request_cancel)
    /// is — and a job that already ended stays as it is; both answer `false`,
    /// as does an id the log does not hold.
    pub fn cancelled(&mut self, id: ActivityId, now: Instant) -> bool {
        let Some(activity) = self.get_mut(id) else {
            return false;
        };
        match activity.state {
            ActivityState::Running | ActivityState::Cancelling => {
                activity.state = ActivityState::Cancelled;
                activity.finished_at = Some(now);
                true
            }
            _ => false,
        }
    }

    /// The activity with that id.
    pub fn get(&self, id: ActivityId) -> Option<&Activity> {
        self.items.iter().find(|activity| activity.id == id)
    }

    /// The oldest live activity of the repository whose common dir is
    /// `repo_key`, or `None` when it has none. A job queued while another ran
    /// is found by this, which is how the app keeps from fetching twice.
    pub fn active_for(&self, repo_key: &Path) -> Option<ActivityId> {
        self.items
            .iter()
            .rev()
            .find(|activity| {
                activity.repo_key.as_deref() == Some(repo_key) && !activity.state.is_terminal()
            })
            .map(|activity| activity.id)
    }

    /// Every activity that has not ended, oldest first: the order they were
    /// queued in, which is the order the app should start them in.
    pub fn live(&self) -> impl Iterator<Item = &Activity> {
        self.items
            .iter()
            .rev()
            .filter(|activity| !activity.state.is_terminal())
    }

    /// How many activities have not ended.
    pub fn live_count(&self) -> usize {
        self.live().count()
    }

    /// Every activity, newest first: the order the panel lists them in. A
    /// finished one stays here until [`clear_finished`](Self::clear_finished)
    /// or [`retain`](Self::retain) drops it.
    pub fn items(&self) -> &[Activity] {
        &self.items
    }

    /// Forgets every activity that ended; the live ones stay, in their order.
    pub fn clear_finished(&mut self) {
        self.items.retain(|activity| !activity.state.is_terminal());
    }

    /// Forgets the oldest of the finished activities past `cap` — `cap` of
    /// them stay, the newest — and keeps every live one, however many there
    /// are. [`RETAINED`] is the cap the panel is meant to pass.
    pub fn retain(&mut self, cap: usize) {
        let mut kept = 0_usize;
        self.items.retain(|activity| {
            if !activity.state.is_terminal() {
                return true;
            }
            kept = kept.saturating_add(1);
            kept <= cap
        });
    }

    /// What to run again after `id` ended badly: its kind and its remote, for
    /// a job that [`Failed`](ActivityState::Failed) or was
    /// [`Cancelled`](ActivityState::Cancelled). `None` for a job that
    /// succeeded, one still live, or an id the log does not hold.
    pub fn retry(&self, id: ActivityId) -> Option<(ActivityKind, Option<String>)> {
        let activity = self.get(id)?;
        matches!(
            activity.state,
            ActivityState::Failed | ActivityState::Cancelled
        )
        .then(|| (activity.kind, activity.remote.clone()))
    }

    /// What the panel calls the activity: `Fetch origin`, `Fetch all remotes`,
    /// `Fetch origin (auto)`, `Clone kit`, `Push origin`, `Pull origin`. A job
    /// of one remote it does not name reads the verb alone.
    pub fn label(&self, activity: &Activity) -> String {
        let automatic = matches!(
            activity.kind,
            ActivityKind::Fetch {
                automatic: true,
                ..
            }
        );
        let what = match activity.kind {
            ActivityKind::Fetch { all: true, .. } => "Fetch all remotes".to_owned(),
            ActivityKind::Fetch { all: false, .. } => match &activity.remote {
                Some(remote) => format!("Fetch {remote}"),
                None => "Fetch".to_owned(),
            },
            ActivityKind::Clone => format!("Clone {}", activity.repo_label),
            ActivityKind::Push => match &activity.remote {
                Some(remote) => format!("Push {remote}"),
                None => "Push".to_owned(),
            },
            ActivityKind::Pull => match &activity.remote {
                Some(remote) => format!("Pull {remote}"),
                None => "Pull".to_owned(),
            },
        };
        if automatic {
            format!("{what} (auto)")
        } else {
            what
        }
    }

    /// How the activity reads right now: `Queued`, `Running`, its progress
    /// (`Receiving objects 45%`), `Cancelling…`, `Succeeded · 2.3 s` once it
    /// ended — counted from when it started, or from when it was queued when
    /// it never did — `Failed · Authentication`, or `Cancelled`.
    pub fn status_text(&self, activity: &Activity) -> String {
        match activity.state {
            ActivityState::Queued => "Queued".to_owned(),
            ActivityState::Running => match &activity.progress {
                Some(line) => progress_head(line),
                None => "Running".to_owned(),
            },
            ActivityState::Cancelling => "Cancelling\u{2026}".to_owned(),
            ActivityState::Succeeded => {
                let start = activity.started_at.unwrap_or(activity.enqueued_at);
                let end = activity.finished_at.unwrap_or(start);
                format!("Succeeded \u{b7} {}", elapsed_text(start, end))
            }
            ActivityState::Failed => match &activity.failure {
                Some(failure) => format!("Failed \u{b7} {}", failure.kind),
                None => "Failed".to_owned(),
            },
            ActivityState::Cancelled => "Cancelled".to_owned(),
        }
    }

    /// The activity to change, or `None` when the log holds no such id.
    fn get_mut(&mut self, id: ActivityId) -> Option<&mut Activity> {
        self.items.iter_mut().find(|activity| activity.id == id)
    }
}

impl Activity {
    /// Appends a detail line, dropping the oldest past [`DETAIL_LINES`]. A
    /// line that reads as nothing is not kept: it would only take a row.
    fn push_detail(&mut self, line: String) {
        if line.is_empty() {
            return;
        }
        self.detail.push(line);
        let extra = self.detail.len().saturating_sub(DETAIL_LINES);
        if extra > 0 {
            self.detail.drain(..extra);
        }
    }
}

/// `line` made safe to show, and short enough to. Every `scheme://…` run — up
/// to the next whitespace, punctuation that closes a sentence (`.` `,` `;` `:`
/// `!` `?`) left out — becomes `<url>`, so the user, the password and the token
/// inside a remote's address never reach the panel; every control character
/// becomes a space, so Git's carriage returns cannot overwrite what came
/// before; the result is trimmed and cut to 200 characters, the last of them
/// `…` when something went.
pub fn sanitize(line: &str) -> String {
    let spaced: String = line
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let mut out = String::with_capacity(spaced.len());
    let mut rest = spaced.as_str();
    while let Some(at) = rest.find("://") {
        match scheme_start(&rest[..at]) {
            Some(from) => {
                out.push_str(&rest[..from]);
                let end = rest[at..]
                    .find(char::is_whitespace)
                    .map_or(rest.len(), |offset| at + offset);
                let closing = rest[at..end]
                    .chars()
                    .rev()
                    .take_while(|character| matches!(character, '.' | ',' | ';' | ':' | '!' | '?'))
                    .count();
                out.push_str(URL);
                rest = &rest[end - closing..];
            }
            // `://` with no scheme in front of it is a word, not an address.
            None => {
                out.push_str(&rest[..at + 3]);
                rest = &rest[at + 3..];
            }
        }
    }
    out.push_str(rest);
    cap(out.trim(), LINE_CHARS)
}

/// Where the scheme of an address ending at the end of `before` starts, or
/// `None` when what is in front of the `://` is not one: a scheme is a run of
/// ASCII letters, digits, `+`, `.` and `-` that starts with a letter.
fn scheme_start(before: &str) -> Option<usize> {
    let length = before
        .chars()
        .rev()
        .take_while(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '.' | '-')
        })
        .count();
    let start = before.len() - length;
    before[start..]
        .chars()
        .next()?
        .is_ascii_alphabetic()
        .then_some(start)
}

/// `text` cut to `limit` characters, the last of them `…` when something went.
/// Cuts on a character boundary, so a multibyte letter is never split.
fn cap(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut kept: String = text.chars().take(limit.saturating_sub(1)).collect();
    kept.push('\u{2026}');
    kept
}

/// A progress line as the status bar reads it: the phase and the percent, and
/// nothing else.
fn progress_head(line: &ProgressLine) -> String {
    let phase = line.phase.trim();
    match line.percent {
        Some(percent) => format!("{phase} {percent}%"),
        None => phase.to_owned(),
    }
}

/// A progress line as a line of detail: [`progress_head`], and what Git said
/// after it — each [`sanitize`]d on its own, so a control character at the edge
/// of either part cannot double a space between them.
fn progress_text(line: &ProgressLine) -> String {
    let head = sanitize(&progress_head(line));
    match line
        .detail
        .as_deref()
        .map(sanitize)
        .filter(|detail| !detail.is_empty())
    {
        Some(detail) => format!("{head} \u{2014} {detail}"),
        None => head,
    }
}

/// How long a job took, as the panel words it: `0.8 s` under ten seconds,
/// `12 s` under a minute, `1 min 12 s` under an hour, `2 h 03 min` past it —
/// minutes are zero-padded in the hours form only. An `end` before `start`
/// reads as no time at all rather than saying a negative one.
pub fn elapsed_text(start: Instant, end: Instant) -> String {
    let elapsed = end.saturating_duration_since(start);
    let seconds = elapsed.as_secs();
    if seconds < 10 {
        let tenths = elapsed.subsec_millis() / 100;
        format!("{seconds}.{tenths} s")
    } else if seconds < 60 {
        format!("{seconds} s")
    } else if seconds < 3600 {
        format!("{} min {} s", seconds / 60, seconds % 60)
    } else {
        format!("{} h {:02} min", seconds / 3600, seconds / 60 % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const KIT: &str = "/repo/kit";

    fn fetch(remote: Option<&str>) -> ActivityKind {
        ActivityKind::Fetch {
            all: remote.is_none(),
            automatic: false,
        }
    }

    /// A log holding one running fetch of `origin`, and the job's id.
    fn running_fetch() -> (ActivityLog, ActivityId, Instant) {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let id = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            Some(PathBuf::from(KIT)),
            Some("origin".to_owned()),
            now,
        );
        assert!(log.start(id, now));
        (log, id, now)
    }

    /// `start` moved `millis` ahead, the way a job's clock runs.
    fn millis_after(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    /// `start` moved `seconds` ahead.
    fn seconds_after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    /// How many characters of `text` there are, which is what the cap is in.
    fn chars(text: &str) -> usize {
        text.chars().count()
    }

    fn labels_of(log: &ActivityLog) -> Vec<String> {
        log.items().iter().map(|a| log.label(a)).collect()
    }

    fn states_of(log: &ActivityLog) -> Vec<ActivityState> {
        log.items().iter().map(|a| a.state).collect()
    }

    #[test]
    fn a_url_is_replaced_whole_credentials_included() {
        assert_eq!(
            sanitize("fetch https://me:secret@github.com/kit.git done"),
            "fetch <url> done"
        );
        assert_eq!(sanitize("https://me:secret@github.com/kit.git"), "<url>");
        // Whatever is not an address is left alone, scp syntax included.
        assert_eq!(
            sanitize("git@github.com:me/kit.git"),
            "git@github.com:me/kit.git"
        );
        assert_eq!(
            sanitize("fatal: could not read Username"),
            "fatal: could not read Username"
        );
    }

    #[test]
    fn every_address_of_a_line_is_replaced() {
        assert_eq!(
            sanitize("https://a.example/x then http://b.example/y"),
            "<url> then <url>"
        );
        assert_eq!(
            sanitize("from ssh://git@h:2222/p to https://h/p."),
            "from <url> to <url>."
        );
        // A token in a query string goes with the rest.
        assert_eq!(
            sanitize("GET https://h/p?access_token=abc&x=1 failed"),
            "GET <url> failed"
        );
    }

    #[test]
    fn a_scheme_needs_a_letter_in_front_of_the_colons() {
        assert_eq!(sanitize("://no-scheme"), "://no-scheme");
        assert_eq!(sanitize("1abc://x"), "1abc://x");
        assert_eq!(sanitize("+abc://x"), "+abc://x");
        assert_eq!(sanitize("a+b-c1://x"), "<url>");
        assert_eq!(sanitize("a://"), "<url>");
        // Several in a row, with a word between them, are each replaced.
        assert_eq!(sanitize("x://a b://c"), "<url> <url>");
    }

    #[test]
    fn control_characters_become_spaces_and_the_line_is_trimmed() {
        assert_eq!(
            sanitize("Receiving objects:  45%\r\n"),
            "Receiving objects:  45%"
        );
        assert_eq!(sanitize("\t\u{7}done\u{0}"), "done");
        // A return in the middle of an address ends it: the address is what
        // comes before, and only that is replaced.
        assert_eq!(sanitize("https://me:pw@h/p\rnext"), "<url> next");
    }

    #[test]
    fn a_long_line_is_cut_with_an_ellipsis() {
        let long = "x".repeat(300);
        let cut = sanitize(&long);
        assert_eq!(chars(&cut), 200);
        assert!(cut.ends_with('\u{2026}'));
        assert_eq!(cut.chars().filter(|&c| c == 'x').count(), 199);
        // A line exactly at the cap is left whole.
        assert_eq!(sanitize(&"y".repeat(200)), "y".repeat(200));
    }

    #[test]
    fn a_line_is_cut_on_a_character_boundary() {
        let cut = sanitize(&"\u{4e2d}".repeat(300));
        assert_eq!(chars(&cut), 200);
        assert!(cut.ends_with('\u{2026}'));
        assert_eq!(cut.chars().filter(|&c| c == '\u{4e2d}').count(), 199);
    }

    #[test]
    fn a_short_line_is_its_own() {
        assert_eq!(sanitize("plain"), "plain");
        assert_eq!(sanitize("  padded  "), "padded");
        assert_eq!(sanitize(""), "");
        assert_eq!(sanitize("   "), "");
    }

    #[test]
    fn under_ten_seconds_reads_with_one_decimal() {
        let start = Instant::now();
        assert_eq!(elapsed_text(start, start), "0.0 s");
        assert_eq!(elapsed_text(start, millis_after(start, 800)), "0.8 s");
        assert_eq!(elapsed_text(start, millis_after(start, 9_990)), "9.9 s");
        assert_eq!(elapsed_text(start, millis_after(start, 2_340)), "2.3 s");
    }

    #[test]
    fn a_minute_of_seconds_reads_whole() {
        let start = Instant::now();
        assert_eq!(elapsed_text(start, seconds_after(start, 10)), "10 s");
        assert_eq!(elapsed_text(start, seconds_after(start, 12)), "12 s");
        assert_eq!(elapsed_text(start, millis_after(start, 59_990)), "59 s");
    }

    #[test]
    fn minutes_read_with_their_seconds() {
        let start = Instant::now();
        assert_eq!(elapsed_text(start, seconds_after(start, 60)), "1 min 0 s");
        assert_eq!(elapsed_text(start, seconds_after(start, 72)), "1 min 12 s");
        assert_eq!(
            elapsed_text(start, seconds_after(start, 3_599)),
            "59 min 59 s"
        );
    }

    #[test]
    fn hours_pad_their_minutes() {
        let start = Instant::now();
        assert_eq!(
            elapsed_text(start, seconds_after(start, 3_600)),
            "1 h 00 min"
        );
        assert_eq!(
            elapsed_text(start, seconds_after(start, 7_380)),
            "2 h 03 min"
        );
        assert_eq!(
            elapsed_text(start, seconds_after(start, 86_400)),
            "24 h 00 min"
        );
    }

    #[test]
    fn a_clock_that_went_backwards_reads_as_no_time() {
        let start = Instant::now();
        assert_eq!(elapsed_text(seconds_after(start, 5), start), "0.0 s");
    }

    #[test]
    fn enqueue_queues_a_job_and_puts_it_in_front() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let first = log.enqueue(
            fetch(Some("origin")),
            "kit",
            Some(PathBuf::from(KIT)),
            Some("origin".to_owned()),
            now,
        );
        let second = log.enqueue(ActivityKind::Clone, "kit", None, None, now);
        assert_eq!((first, second), (0, 1));
        // Newest first.
        assert_eq!(
            log.items().iter().map(|a| a.id).collect::<Vec<_>>(),
            [second, first]
        );
        let activity = log.get(first).unwrap();
        assert_eq!(activity.kind, fetch(Some("origin")));
        assert_eq!(activity.repo_label, "kit");
        assert_eq!(activity.repo_key, Some(PathBuf::from(KIT)));
        assert_eq!(activity.remote, Some("origin".to_owned()));
        assert_eq!(activity.state, ActivityState::Queued);
        assert_eq!(activity.enqueued_at, now);
        assert_eq!(activity.started_at, None);
        assert_eq!(activity.finished_at, None);
        assert_eq!(activity.progress, None);
        assert_eq!(activity.detail, Vec::<String>::new());
        assert_eq!(activity.failure, None);
        assert_eq!(activity.summary, None);
        assert_eq!(log.live_count(), 2);
        assert_eq!(log.get(9), None);
        // A fresh log counts from the beginning again.
        assert_eq!(ActivityLog::default().items(), &[] as &[Activity]);
    }

    #[test]
    fn start_moves_a_queued_job_to_running_once() {
        let (mut log, id, now) = running_fetch();
        assert_eq!(log.get(id).unwrap().started_at, Some(now));
        assert_eq!(log.get(id).unwrap().state, ActivityState::Running);
        // Running is not queued any more, so a second start changes nothing.
        assert!(!log.start(id, millis_after(now, 1)));
        assert_eq!(log.get(id).unwrap().started_at, Some(now));
        assert!(!log.start(9, now));
    }

    #[test]
    fn progress_is_heard_only_while_a_job_runs() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let id = log.enqueue(fetch(Some("origin")), "kit", None, None, now);
        let line = ProgressLine {
            phase: "Receiving objects".to_owned(),
            percent: Some(45),
            detail: Some("456/1012".to_owned()),
        };
        // Queued: nothing to report yet.
        log.progress(id, line.clone());
        assert_eq!(log.get(id).unwrap().progress, None);
        assert!(log.get(id).unwrap().detail.is_empty());
        assert!(log.start(id, now));
        log.progress(id, line.clone());
        let activity = log.get(id).unwrap();
        assert_eq!(activity.progress, Some(line.clone()));
        assert_eq!(
            activity.detail,
            ["Receiving objects 45% \u{2014} 456/1012".to_owned()]
        );
        log.progress(
            id,
            ProgressLine {
                phase: "Resolving deltas".to_owned(),
                percent: None,
                detail: None,
            },
        );
        assert_eq!(
            log.get(id).unwrap().progress,
            Some(ProgressLine {
                phase: "Resolving deltas".to_owned(),
                percent: None,
                detail: None,
            })
        );
        // Cancelling still reports: the job is running, only asked to stop.
        assert!(log.request_cancel(id, now));
        log.progress(id, line.clone());
        assert_eq!(log.get(id).unwrap().progress, Some(line));
        assert_eq!(log.get(id).unwrap().detail.len(), 3);
        // Ended: the last line heard stays, and nothing is added.
        assert!(log.finish(id, Ok(None), now));
        log.progress(
            id,
            ProgressLine {
                phase: "Later".to_owned(),
                percent: Some(1),
                detail: None,
            },
        );
        assert_eq!(log.get(id).unwrap().detail.len(), 3);
        assert_ne!(
            log.get(id).unwrap().progress.as_ref().unwrap().phase,
            "Later"
        );
        assert_eq!(log.get(id).unwrap().state, ActivityState::Succeeded);
    }

    #[test]
    fn a_progress_line_is_sanitized_like_any_other() {
        let (mut log, id, _) = running_fetch();
        log.progress(
            id,
            ProgressLine {
                phase: "Fetching https://me:pw@h/kit.git".to_owned(),
                percent: None,
                detail: Some("\u{8}https://me:pw@h/x".to_owned()),
            },
        );
        assert_eq!(
            log.get(id).unwrap().detail,
            ["Fetching <url> \u{2014} <url>".to_owned()]
        );
    }

    #[test]
    fn a_progress_line_that_reads_as_nothing_is_not_kept() {
        let (mut log, id, _) = running_fetch();
        log.progress(
            id,
            ProgressLine {
                phase: "  ".to_owned(),
                percent: None,
                detail: None,
            },
        );
        assert!(log.get(id).unwrap().detail.is_empty());
        assert_eq!(log.get(id).unwrap().progress.as_ref().unwrap().phase, "  ");
    }

    #[test]
    fn notes_are_sanitized_and_end_with_the_job() {
        let (mut log, id, now) = running_fetch();
        log.note(id, "From https://github.com/me/kit\r");
        log.note(id, "   ");
        assert_eq!(log.get(id).unwrap().detail, ["From <url>".to_owned()]);
        assert!(log.finish(id, Ok(Some("2 updates".to_owned())), now));
        log.note(id, "after the end");
        assert_eq!(log.get(id).unwrap().detail, ["From <url>".to_owned()]);
        // A queued job hears notes too.
        let queued = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            None,
            None,
            now,
        );
        log.note(queued, "Connecting");
        assert_eq!(log.get(queued).unwrap().detail, ["Connecting".to_owned()]);
        log.note(9, "nobody");
    }

    #[test]
    fn detail_keeps_the_newest_lines_only() {
        let (mut log, id, _) = running_fetch();
        for number in 0..DETAIL_LINES + 5 {
            log.note(id, format!("line {number}"));
        }
        let detail = &log.get(id).unwrap().detail;
        assert_eq!(detail.len(), DETAIL_LINES);
        assert_eq!(detail.first().unwrap(), "line 5");
        assert_eq!(detail.last().unwrap(), "line 204");
    }

    #[test]
    fn progress_lines_count_against_the_detail_cap() {
        let (mut log, id, _) = running_fetch();
        for number in 0..DETAIL_LINES {
            log.note(id, format!("line {number}"));
        }
        log.progress(
            id,
            ProgressLine {
                phase: "Receiving objects".to_owned(),
                percent: Some(50),
                detail: None,
            },
        );
        let detail = &log.get(id).unwrap().detail;
        assert_eq!(detail.len(), DETAIL_LINES);
        assert_eq!(detail.first().unwrap(), "line 1");
        assert_eq!(detail.last().unwrap(), "Receiving objects 50%");
    }

    #[test]
    fn a_queued_job_cancelled_ends_at_once() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let id = log.enqueue(ActivityKind::Clone, "kit", None, None, now);
        assert!(log.request_cancel(id, millis_after(now, 5)));
        let activity = log.get(id).unwrap();
        assert_eq!(activity.state, ActivityState::Cancelled);
        assert_eq!(activity.finished_at, Some(millis_after(now, 5)));
        assert_eq!(activity.started_at, None);
        assert_eq!(log.live_count(), 0);
        // Asking again has nothing to cancel.
        assert!(!log.request_cancel(id, now));
        assert!(!log.cancelled(id, now));
        assert!(!log.finish(id, Ok(None), now));
        assert_eq!(log.retry(id), Some((ActivityKind::Clone, None)));
    }

    #[test]
    fn cancelling_a_running_job_asks_before_it_ends() {
        let (mut log, id, now) = running_fetch();
        assert!(log.request_cancel(id, now));
        assert_eq!(log.get(id).unwrap().state, ActivityState::Cancelling);
        assert_eq!(log.get(id).unwrap().finished_at, None);
        assert_eq!(log.status_text(log.get(id).unwrap()), "Cancelling\u{2026}");
        // Still live, and still the activity of its repository.
        assert_eq!(log.live_count(), 1);
        assert_eq!(log.active_for(Path::new(KIT)), Some(id));
        assert!(!log.request_cancel(id, now));
        assert_eq!(log.retry(id), None);
    }

    #[test]
    fn a_job_asked_to_cancel_that_succeeded_says_it_succeeded() {
        let (mut log, id, now) = running_fetch();
        assert!(log.request_cancel(id, now));
        let end = millis_after(now, 2_300);
        assert!(log.finish(id, Ok(Some("2 updates".to_owned())), end));
        let activity = log.get(id).unwrap();
        assert_eq!(activity.state, ActivityState::Succeeded);
        assert_eq!(activity.summary, Some("2 updates".to_owned()));
        assert_eq!(activity.failure, None);
        assert_eq!(activity.finished_at, Some(end));
        assert_eq!(log.status_text(activity), "Succeeded \u{b7} 2.3 s");
        assert_eq!(log.retry(id), None);
    }

    #[test]
    fn finish_records_a_failure_with_its_message_sanitized() {
        let (mut log, id, now) = running_fetch();
        let end = millis_after(now, 400);
        assert!(log.finish(
            id,
            Err(Failure {
                kind: "Authentication".to_owned(),
                message: "fatal: could not read from https://me:pw@h/kit.git".to_owned(),
                hint: "Check the credentials for this remote.".to_owned(),
            }),
            end,
        ));
        let activity = log.get(id).unwrap();
        assert_eq!(activity.state, ActivityState::Failed);
        assert_eq!(
            activity.failure,
            Some(Failure {
                kind: "Authentication".to_owned(),
                message: "fatal: could not read from <url>".to_owned(),
                hint: "Check the credentials for this remote.".to_owned(),
            })
        );
        assert_eq!(activity.summary, None);
        assert_eq!(activity.finished_at, Some(end));
        assert_eq!(log.status_text(activity), "Failed \u{b7} Authentication");
        assert_eq!(
            log.retry(id),
            Some((fetch(Some("origin")), Some("origin".to_owned())))
        );
        assert_eq!(log.live_count(), 0);
    }

    #[test]
    fn a_queued_job_can_end_without_ever_running() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let id = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            None,
            None,
            now,
        );
        let end = seconds_after(now, 12);
        assert!(log.finish(id, Ok(None), end));
        let activity = log.get(id).unwrap();
        assert_eq!(activity.state, ActivityState::Succeeded);
        assert_eq!(activity.started_at, None);
        // With no start to count from, the queue time is.
        assert_eq!(log.status_text(activity), "Succeeded \u{b7} 12 s");
        // And a queued job may fail too.
        let other = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            None,
            None,
            now,
        );
        assert!(log.finish(
            other,
            Err(Failure {
                kind: "Not found".to_owned(),
                message: "no such host".to_owned(),
                hint: "Check the address.".to_owned(),
            }),
            end
        ));
        assert_eq!(
            log.status_text(log.get(other).unwrap()),
            "Failed \u{b7} Not found"
        );
    }

    #[test]
    fn finish_and_cancel_do_nothing_to_an_ended_job() {
        let (mut log, id, now) = running_fetch();
        let end = millis_after(now, 100);
        assert!(log.cancelled(id, end));
        assert_eq!(log.get(id).unwrap().state, ActivityState::Cancelled);
        assert!(!log.cancelled(id, millis_after(now, 200)));
        assert!(!log.finish(id, Ok(None), millis_after(now, 300)));
        assert!(!log.request_cancel(id, millis_after(now, 400)));
        assert_eq!(log.get(id).unwrap().finished_at, Some(end));
        assert_eq!(log.status_text(log.get(id).unwrap()), "Cancelled");
        assert_eq!(
            log.retry(id),
            Some((fetch(Some("origin")), Some("origin".to_owned())))
        );
    }

    #[test]
    fn cancelled_ends_a_cancelling_job_as_cancelled() {
        let (mut log, id, now) = running_fetch();
        assert!(log.request_cancel(id, now));
        let end = millis_after(now, 50);
        assert!(log.cancelled(id, end));
        let activity = log.get(id).unwrap();
        assert_eq!(activity.state, ActivityState::Cancelled);
        assert_eq!(activity.finished_at, Some(end));
        assert_eq!(log.status_text(activity), "Cancelled");
    }

    #[test]
    fn an_unknown_id_changes_nothing() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        assert!(!log.start(0, now));
        assert!(!log.request_cancel(0, now));
        assert!(!log.cancelled(0, now));
        assert!(!log.finish(0, Ok(None), now));
        log.note(0, "nobody");
        log.progress(
            0,
            ProgressLine {
                phase: "Nowhere".to_owned(),
                percent: None,
                detail: None,
            },
        );
        assert_eq!(log.get(0), None);
        assert_eq!(log.retry(0), None);
        assert_eq!(log.items(), &[] as &[Activity]);
        assert_eq!(log.live_count(), 0);
    }

    #[test]
    fn active_for_finds_the_oldest_live_job_of_a_repository() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let other = Path::new("/repo/other");
        let clone = log.enqueue(ActivityKind::Clone, "kit", None, None, now);
        let first = log.enqueue(
            fetch(Some("origin")),
            "kit",
            Some(PathBuf::from(KIT)),
            Some("origin".to_owned()),
            now,
        );
        let second = log.enqueue(
            ActivityKind::Fetch {
                all: true,
                automatic: true,
            },
            "kit",
            Some(PathBuf::from(KIT)),
            None,
            now,
        );
        // Oldest first, and a job with no repository is nobody's.
        assert_eq!(log.active_for(Path::new(KIT)), Some(first));
        assert_eq!(log.active_for(other), None);
        assert!(log.start(first, now));
        assert_eq!(log.active_for(Path::new(KIT)), Some(first));
        // Once the oldest ends, the next one is what the repository is doing.
        assert!(log.finish(first, Ok(Some("2 updates".to_owned())), now));
        assert_eq!(log.active_for(Path::new(KIT)), Some(second));
        assert!(log.start(second, now));
        assert!(log.request_cancel(second, now));
        // Asked to stop, the process is still the repository's until it ended.
        assert_eq!(log.active_for(Path::new(KIT)), Some(second));
        assert!(log.cancelled(second, now));
        assert_eq!(log.active_for(Path::new(KIT)), None);
        // A queued job asked to cancel never runs, so it ends at once.
        let third = log.enqueue(fetch(None), "kit", Some(PathBuf::from(KIT)), None, now);
        assert!(log.request_cancel(third, now));
        assert_eq!(log.active_for(Path::new(KIT)), None);
        assert!(!log.cancelled(third, now));
        assert_eq!(clone, 0);
    }

    #[test]
    fn live_walks_oldest_first_and_skips_what_ended() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let one = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "a",
            None,
            None,
            now,
        );
        let two = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "b",
            None,
            None,
            now,
        );
        let three = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "c",
            None,
            None,
            now,
        );
        assert!(log.finish(two, Ok(None), now));
        assert_eq!(log.live().map(|a| a.id).collect::<Vec<_>>(), [one, three]);
        assert_eq!(log.live_count(), 2);
        // The list itself is newest first, ended ones in it.
        assert_eq!(
            log.items().iter().map(|a| a.id).collect::<Vec<_>>(),
            [three, two, one]
        );
    }

    #[test]
    fn clearing_the_finished_keeps_the_live_ones() {
        let (mut log, id, now) = running_fetch();
        let clone = log.enqueue(ActivityKind::Clone, "kit", None, None, now);
        assert!(log.finish(id, Ok(None), now));
        log.clear_finished();
        assert_eq!(
            log.items().iter().map(|a| a.id).collect::<Vec<_>>(),
            [clone]
        );
        assert_eq!(log.get(id), None);
        // The id of the job that went is not handed out again.
        assert_eq!(
            log.enqueue(
                ActivityKind::Fetch {
                    all: false,
                    automatic: false
                },
                "kit",
                None,
                None,
                now
            ),
            2
        );
    }

    #[test]
    fn retain_keeps_the_newest_finished_up_to_the_cap() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        for _ in 0..RETAINED + 10 {
            let id = log.enqueue(
                ActivityKind::Fetch {
                    all: false,
                    automatic: false,
                },
                "kit",
                None,
                None,
                now,
            );
            assert!(log.finish(id, Ok(None), now));
        }
        // The oldest finished ones go as jobs end, so the log stays bounded
        // without the panel asking.
        assert_eq!(log.items().len(), RETAINED);
        let live = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            None,
            None,
            now,
        );
        assert_eq!(log.items().len(), RETAINED + 1);
        log.retain(RETAINED);
        assert_eq!(log.items().len(), RETAINED + 1);
        // The newest of the finished ones stay, and the live one is not counted
        // against the cap.
        assert_eq!(log.items().iter().map(|a| a.id).collect::<Vec<_>>(), {
            let mut expected = vec![live];
            expected.extend((10..RETAINED + 10).rev().map(|n| n as ActivityId));
            expected
        });
        assert_eq!(log.live_count(), 1);
        // A cap of zero drops every finished one and still keeps the live one.
        log.retain(0);
        assert_eq!(log.items().iter().map(|a| a.id).collect::<Vec<_>>(), [live]);
    }

    #[test]
    fn retain_leaves_a_log_that_fits_alone() {
        let (mut log, id, now) = running_fetch();
        let ended = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            None,
            None,
            now,
        );
        assert!(log.finish(ended, Ok(None), now));
        let before = log.clone();
        log.retain(RETAINED);
        assert_eq!(log, before);
        assert_eq!(
            states_of(&log),
            [ActivityState::Succeeded, ActivityState::Running]
        );
        assert_eq!(id, 0);
    }

    #[test]
    fn retry_offers_only_what_did_not_succeed() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let failed = log.enqueue(
            fetch(Some("upstream")),
            "kit",
            Some(PathBuf::from(KIT)),
            Some("upstream".to_owned()),
            now,
        );
        let cancelled = log.enqueue(ActivityKind::Clone, "kit", None, None, now);
        let succeeded = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            None,
            Some("github.com".to_owned()),
            now,
        );
        assert!(log.finish(
            failed,
            Err(Failure {
                kind: "Network".to_owned(),
                message: "no route".to_owned(),
                hint: "Check the connection.".to_owned(),
            }),
            now
        ));
        assert!(log.request_cancel(cancelled, now));
        assert!(log.finish(succeeded, Ok(None), now));
        assert_eq!(
            log.retry(failed),
            Some((fetch(Some("upstream")), Some("upstream".to_owned())))
        );
        assert_eq!(log.retry(cancelled), Some((ActivityKind::Clone, None)));
        assert_eq!(log.retry(succeeded), None);
        // A job still queued is not one to run again.
        let queued = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            None,
            None,
            now,
        );
        assert_eq!(log.retry(queued), None);
    }

    #[test]
    fn labels_name_the_job_and_its_remote() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        for (kind, remote) in [
            (fetch(Some("origin")), Some("origin".to_owned())),
            (
                ActivityKind::Fetch {
                    all: true,
                    automatic: false,
                },
                None,
            ),
            (
                ActivityKind::Fetch {
                    all: false,
                    automatic: true,
                },
                Some("origin".to_owned()),
            ),
            (
                ActivityKind::Fetch {
                    all: true,
                    automatic: true,
                },
                None,
            ),
            (ActivityKind::Clone, Some("kit".to_owned())),
        ] {
            log.enqueue(kind, "kit", None, remote, now);
        }
        // Newest first.
        assert_eq!(
            labels_of(&log),
            [
                "Clone kit",
                "Fetch all remotes (auto)",
                "Fetch origin (auto)",
                "Fetch all remotes",
                "Fetch origin",
            ]
        );
    }

    #[test]
    fn a_label_without_a_remote_reads_the_kind_alone() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            None,
            None,
            now,
        );
        log.enqueue(
            ActivityKind::Fetch {
                all: true,
                automatic: false,
            },
            "kit",
            None,
            None,
            now,
        );
        assert_eq!(labels_of(&log), ["Fetch all remotes", "Fetch"]);
    }

    #[test]
    fn status_text_follows_the_state() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let queued = log.enqueue(fetch(Some("origin")), "kit", None, None, now);
        assert_eq!(log.status_text(log.get(queued).unwrap()), "Queued");
        assert!(log.start(queued, now));
        assert_eq!(log.status_text(log.get(queued).unwrap()), "Running");
        log.progress(
            queued,
            ProgressLine {
                phase: "Receiving objects".to_owned(),
                percent: Some(45),
                detail: Some("456/1012".to_owned()),
            },
        );
        // The bar reads the phase and the percent, never the detail.
        assert_eq!(
            log.status_text(log.get(queued).unwrap()),
            "Receiving objects 45%"
        );
        log.progress(
            queued,
            ProgressLine {
                phase: "Resolving deltas".to_owned(),
                percent: None,
                detail: None,
            },
        );
        assert_eq!(
            log.status_text(log.get(queued).unwrap()),
            "Resolving deltas"
        );
        assert!(log.request_cancel(queued, now));
        assert_eq!(
            log.status_text(log.get(queued).unwrap()),
            "Cancelling\u{2026}"
        );
        // A minute and a second read as the panel words them.
        assert!(log.cancelled(queued, seconds_after(now, 72)));
        assert_eq!(log.status_text(log.get(queued).unwrap()), "Cancelled");
        let quick = log.enqueue(ActivityKind::Clone, "kit", None, None, now);
        assert!(log.finish(quick, Ok(None), seconds_after(now, 72)));
        assert_eq!(
            log.status_text(log.get(quick).unwrap()),
            "Succeeded \u{b7} 1 min 12 s"
        );
    }

    #[test]
    fn a_failed_job_without_a_failure_reads_failed_alone() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        let id = log.enqueue(fetch(Some("origin")), "kit", None, None, now);
        log.items[0].state = ActivityState::Failed;
        assert_eq!(log.status_text(log.get(id).unwrap()), "Failed");
    }

    #[test]
    fn a_log_of_activities_compares_by_content() {
        let (log, _, _) = running_fetch();
        let copy = log.clone();
        assert_eq!(log, copy);
        let empty = ActivityLog::default();
        assert_ne!(log, empty);
    }
}
