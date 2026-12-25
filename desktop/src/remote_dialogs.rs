//! The answers the clone and remotes dialogs hold so far: the fields being
//! typed, the connection test and what it said, and the job the buttons
//! describe.
//!
//! Nothing here runs Git, touches the file system or reads a clock. Every
//! Git-side question comes in as a closure — whether a URL is one, whether a
//! remote name is one, what folder a URL suggests, the HTTPS<->SSH toggle —
//! and what Git said about a test, a clone or a write lands through the
//! `finish_*` methods, in place, so a refusal never costs what was typed.

use std::fmt;
use std::path::PathBuf;

use pitui_git::desktop::remote_ops::{TestError, TestReport};

const CHOOSE_DIRECTORY: &str = "Choose a directory";
const ENTER_A_NAME: &str = "Enter a name";
const PLAIN_FOLDER_NAME: &str = "Use a plain folder name";
const ENTER_A_URL: &str = "Enter a URL";
const NOTHING_TO_SAVE: &str = "Nothing to save";
const SAME_NAME: &str = "That is its name already.";

/// What a connection test said: the remote answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestSummary {
    /// The short or full object id the remote advertised for `HEAD`; `None`
    /// when it advertised none, as an empty repository does not.
    pub head: Option<String>,
    /// How many refs the remote advertised.
    pub refs: usize,
}

impl fmt::Display for TestSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Connected")?;
        if let Some(head) = &self.head {
            // Seven characters name a commit everywhere else in the client.
            let short: String = head.chars().take(7).collect();
            write!(f, " \u{b7} HEAD {short}")?;
        } else if self.refs == 0 {
            f.write_str(" \u{b7} empty repository")?;
        }
        if self.refs > 0 {
            let plural = if self.refs == 1 { "" } else { "s" };
            write!(f, " \u{b7} {} ref{plural}", self.refs)?;
        }
        Ok(())
    }
}

/// What a dialog shows of a connection test that went through: Git's report
/// as it is, the refs counted.
pub(crate) fn test_summary(report: &TestReport) -> TestSummary {
    TestSummary {
        head: report.head.clone(),
        refs: report.refs,
    }
}

/// What a dialog shows of a connection test that failed: Git's words with
/// every address redacted, or a sentence of its own when Git said nothing —
/// a test that was stopped, or one that ran out of time.
pub(crate) fn test_failure(error: &TestError) -> String {
    match error {
        TestError::Invalid(remote) => remote.to_string(),
        TestError::Git(failure) => crate::state::sanitize_failure(&failure.stderr),
        TestError::Cancelled => "The test was stopped before Git answered.".to_string(),
        TestError::Timeout => "Git did not answer in time.".to_string(),
    }
}

/// Where the clone job is. A connection test is not a phase: it runs while the
/// phase is [`ClonePhase::Idle`] and is told by [`CloneDraft::testing`], so
/// `Idle` alone does not say the form is free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClonePhase {
    /// No job ran, or the last one was refused: the form is the dialog.
    Idle,
    /// The clone is running; [`CloneDraft::progress`] is Git's last line.
    Cloning,
    /// The user asked to stop and Git's answer is still on its way.
    Cancelled,
    /// The clone went through; the repository is where the target said.
    Done,
}

/// The clone dialog: the fields so far, the connection test and what it said,
/// and the clone job. Validation is [`CloneDraft::validate`], which runs
/// nothing, and what Git said about a test or a clone lands in `test` and
/// `error` without closing the dialog or clearing what was typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloneDraft {
    /// The directory to clone into; `None` until the user chose one.
    pub parent: Option<PathBuf>,
    /// The URL exactly as typed; nothing here trims it.
    pub url: String,
    /// The folder to create; empty means [`CloneDraft::derived_name`] asks the
    /// URL instead.
    pub name: String,
    /// The user typed a name, so a URL change no longer re-derives it.
    pub name_edited: bool,
    /// What the last test said, kept until the URL changes.
    pub test: Option<Result<TestSummary, String>>,
    /// A test is running; the buttons wait.
    pub testing: bool,
    pub phase: ClonePhase,
    /// Git's last line while cloning, `Receiving objects 45%`; it goes with
    /// the job.
    pub progress: Option<String>,
    /// Why the test, the validation or Git refused, in place.
    pub error: Option<String>,
}

impl CloneDraft {
    /// The dialog with `parent` as the directory to clone into and everything
    /// else empty, idle and without an error.
    pub fn new(parent: Option<PathBuf>) -> Self {
        Self {
            parent,
            url: String::new(),
            name: String::new(),
            name_edited: false,
            test: None,
            testing: false,
            phase: ClonePhase::Idle,
            progress: None,
            error: None,
        }
    }

    /// Takes the URL as typed and forgets what the last test and the last
    /// refusal said, since both were about the previous URL. Nothing else
    /// moves: the name is re-derived by the view only while
    /// [`CloneDraft::name_edited`] is clear.
    pub fn edit_url(&mut self, url: String) {
        self.url = url;
        self.test = None;
        self.error = None;
    }

    /// Takes the name as typed and marks it the user's, so a URL change no
    /// longer re-derives it. The last refusal stays: it was about the name
    /// before this one, and the next [`CloneDraft::validate`] replaces it.
    pub fn edit_name(&mut self, name: String) {
        self.name = name;
        self.name_edited = true;
    }

    /// The folder the clone will create: the typed name without the spaces
    /// around it, else what `derive` makes of the URL. `Some` only for a name
    /// that is not blank.
    pub fn derived_name(&self, derive: impl Fn(&str) -> Option<String>) -> Option<String> {
        let typed = self.name.trim();
        if !typed.is_empty() {
            return Some(typed.to_string());
        }
        derive(self.url.trim())
            .map(|derived| derived.trim().to_string())
            .filter(|derived| !derived.is_empty())
    }

    /// The directory the clone creates: the parent joined with
    /// [`CloneDraft::derived_name`]. `None` without a parent or without a name.
    pub fn target(&self, derive: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
        Some(self.parent.as_ref()?.join(self.derived_name(derive)?))
    }

    /// Whether "Test connection" has something to ask: a URL that is not
    /// blank, no job and no other test running. The outcome of an earlier
    /// test never stands in the way of a new one.
    pub fn can_test(&self) -> bool {
        !self.url.trim().is_empty() && self.phase == ClonePhase::Idle && !self.testing
    }

    /// What `git clone` should be asked for, checked without running
    /// anything: the directory to create. `Err` names the first field that is
    /// wrong, in a sentence the dialog shows as it is. The URL is `check_url`'s
    /// to judge, an empty one included; it is handed over without the spaces
    /// around it, like the name.
    pub fn validate(
        &self,
        check_url: impl Fn(&str) -> Result<(), String>,
        derive: impl Fn(&str) -> Option<String>,
    ) -> Result<PathBuf, String> {
        let url = self.url.trim();
        if url.is_empty() {
            return Err(ENTER_A_URL.to_string());
        }
        check_url(url)?;
        let parent = self
            .parent
            .as_deref()
            .ok_or_else(|| CHOOSE_DIRECTORY.to_string())?;
        let name = self
            .derived_name(derive)
            .ok_or_else(|| ENTER_A_NAME.to_string())?;
        // A name with a separator would create folders under the chosen one,
        // and `.`/`..` would not create a folder at all.
        if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
            return Err(PLAIN_FOLDER_NAME.to_string());
        }
        Ok(parent.join(name))
    }

    /// Marks the test as running and forgets the previous verdict and the
    /// previous refusal. The phase stays what it was.
    pub fn begin_test(&mut self) {
        self.testing = true;
        self.test = None;
        self.error = None;
    }

    /// Lands the test: no test is running any more, `result` is the verdict
    /// the dialog shows, and a refusal is also its error line.
    pub fn finish_test(&mut self, result: Result<TestSummary, String>) {
        self.testing = false;
        self.error = result.as_ref().err().cloned();
        self.test = Some(result);
    }

    /// Starts the clone job: no progress line and no refusal yet.
    pub fn begin_clone(&mut self) {
        self.phase = ClonePhase::Cloning;
        self.progress = None;
        self.error = None;
    }

    /// Records Git's line while the clone runs; ignored in every other phase.
    pub fn progress(&mut self, text: String) {
        if self.phase == ClonePhase::Cloning {
            self.progress = Some(text);
        }
    }

    /// Asks to stop what is running: a clone becomes [`ClonePhase::Cancelled`]
    /// and waits for Git's answer; a test is simply forgotten, since its
    /// answer is no longer wanted. `false` when there was nothing to stop.
    pub fn request_cancel(&mut self) -> bool {
        match self.phase {
            ClonePhase::Cloning => {
                self.phase = ClonePhase::Cancelled;
                true
            }
            ClonePhase::Idle if self.testing => {
                self.testing = false;
                self.test = None;
                self.error = None;
                self.phase = ClonePhase::Idle;
                true
            }
            _ => false,
        }
    }

    /// Lands the clone, whatever the phase was: `Ok` means the repository is
    /// there and the phase is [`ClonePhase::Done`], with no error; `Err`
    /// returns the form to the user with Git's words in
    /// [`CloneDraft::error`]. The progress line goes with the job either way.
    /// `true` only when the clone went through.
    pub fn finish_clone(&mut self, result: Result<(), String>) -> bool {
        self.progress = None;
        match result {
            Ok(()) => {
                self.phase = ClonePhase::Done;
                self.error = None;
                true
            }
            Err(error) => {
                self.phase = ClonePhase::Idle;
                self.error = Some(error);
                false
            }
        }
    }
}

/// One remote as the dialog lists it, read from the repository's configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRow {
    pub name: String,
    pub fetch_url: String,
    /// The push URL when it differs from the fetch URL; `None` when Git pushes
    /// where it fetches.
    pub push_url: Option<String>,
}

/// Which page the remotes dialog is on. Each form carries the name of the
/// remote it is about, so the list below it stays the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteStep {
    /// The rows, with Add, Edit, Rename and Remove below them.
    List,
    /// A remote to add: `name` and `url` are its fields.
    Add,
    /// The URL of the remote called `original`.
    Edit { original: String },
    /// A new name for the remote called `original`.
    Rename { original: String },
}

/// What a write to the repository's remote configuration asks for; built only
/// after [`RemotesDraft::validate`] said yes. Git checks every name again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteRequest {
    /// `git remote add name url`.
    Add { name: String, url: String },
    /// `git remote set-url name url`.
    SetUrl { name: String, url: String },
    /// `git remote rename old new`.
    Rename { old: String, new: String },
}

/// The remotes dialog of one repository: the list as Git last gave it, the
/// form being filled, the connection test, and the write in flight. What Git
/// said about a test or a write lands in `test` and `error` in place; the
/// fields stay as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemotesDraft {
    pub step: RemoteStep,
    /// The rows as last read; stale once [`RemotesDraft::dirty`] is set, until
    /// [`RemotesDraft::accept_remotes`] replaces them.
    pub remotes: Vec<RemoteRow>,
    /// The row the buttons act on; always a valid index or `None`.
    pub selected: Option<usize>,
    /// The Add and Rename form's name.
    pub name: String,
    /// The Add and Edit form's URL.
    pub url: String,
    /// What the last test said, kept until the URL changes.
    pub test: Option<Result<TestSummary, String>>,
    /// A test is running.
    pub testing: bool,
    /// A write is running; the buttons wait.
    pub busy: bool,
    /// Why the validation, the test or Git refused, in place.
    pub error: Option<String>,
    /// A write landed; the list is stale until [`RemotesDraft::accept_remotes`].
    pub dirty: bool,
}

impl RemotesDraft {
    /// The sentence the remove button explains itself with: removing a remote
    /// edits this repository's configuration and nothing else.
    pub const REMOVE_NOTE: &str =
        "Only this repository's configuration goes; nothing on the host changes.";

    /// The dialog over `remotes`, on the list, with the first row selected
    /// when there is one and nothing in flight.
    pub fn new(remotes: Vec<RemoteRow>) -> Self {
        Self {
            step: RemoteStep::List,
            selected: (!remotes.is_empty()).then_some(0),
            remotes,
            name: String::new(),
            url: String::new(),
            test: None,
            testing: false,
            busy: false,
            error: None,
            dirty: false,
        }
    }

    /// The rows as last read.
    pub fn rows(&self) -> &[RemoteRow] {
        &self.remotes
    }

    /// Selects the row at `index`; an index past the end selects nothing.
    pub fn select(&mut self, index: usize) {
        self.selected = (index < self.remotes.len()).then_some(index);
    }

    /// The selected row, when there is one.
    pub fn selected_row(&self) -> Option<&RemoteRow> {
        self.selected.and_then(|index| self.remotes.get(index))
    }

    /// The dialog's title: `Remotes`, `Add remote`, `Edit remote origin` or
    /// `Rename origin`.
    pub fn title(&self) -> String {
        match &self.step {
            RemoteStep::List => "Remotes".to_string(),
            RemoteStep::Add => "Add remote".to_string(),
            RemoteStep::Edit { original } => format!("Edit remote {original}"),
            RemoteStep::Rename { original } => format!("Rename {original}"),
        }
    }

    /// Whether the list has anything to show.
    pub fn has_remotes(&self) -> bool {
        !self.remotes.is_empty()
    }

    /// Whether the row buttons (Edit, Rename, Remove) have a row to act on and
    /// no write to wait for.
    pub fn can_edit(&self) -> bool {
        self.selected_row().is_some() && !self.busy
    }

    /// Opens the Add form: empty name and URL, no verdict and no refusal. The
    /// selection stays for when the form closes.
    pub fn begin_add(&mut self) {
        self.step = RemoteStep::Add;
        self.name = String::new();
        self.url = String::new();
        self.test = None;
        self.error = None;
    }

    /// Opens the Add form only while the list has no remote yet, which is
    /// the one state that offers nothing but the first remote. `false` from
    /// a form or once a remote exists; nothing moves then.
    pub fn begin_add_or_nothing(&mut self) -> bool {
        if self.step != RemoteStep::List || self.has_remotes() || self.busy {
            return false;
        }
        self.begin_add();
        true
    }

    /// Opens the Edit form for the selected row, with its name and its fetch
    /// URL as the fields. `false` when not on the list or when
    /// [`RemotesDraft::can_edit`] says no; nothing moves then.
    pub fn begin_edit(&mut self) -> bool {
        if self.step != RemoteStep::List {
            return false;
        }
        let Some((name, url)) = self.selected_copy() else {
            return false;
        };
        self.step = RemoteStep::Edit {
            original: name.clone(),
        };
        self.name = name;
        self.url = url;
        self.test = None;
        self.error = None;
        true
    }

    /// Opens the Rename form for the selected row, with its name as the field.
    /// `false` when not on the list or when [`RemotesDraft::can_edit`] says
    /// no; nothing moves then.
    pub fn begin_rename(&mut self) -> bool {
        if self.step != RemoteStep::List {
            return false;
        }
        let Some((name, _)) = self.selected_copy() else {
            return false;
        };
        self.step = RemoteStep::Rename {
            original: name.clone(),
        };
        self.name = name;
        self.test = None;
        self.error = None;
        true
    }

    /// Closes the form and forgets its verdict, its refusal and a test still
    /// running. The fields stay as typed and the selection stays where it was.
    pub fn back(&mut self) {
        self.step = RemoteStep::List;
        self.test = None;
        self.testing = false;
        self.error = None;
    }

    /// Takes the name as typed and forgets the refusal, which was about the
    /// name before it.
    pub fn edit_name(&mut self, name: String) {
        self.name = name;
        self.error = None;
    }

    /// Takes the URL as typed and forgets the verdict and the refusal, which
    /// were about the URL before it.
    pub fn edit_url(&mut self, url: String) {
        self.url = url;
        self.test = None;
        self.error = None;
    }

    /// Switches the URL between HTTPS and SSH with `toggle`, on the Add and
    /// Edit forms only: the helper's answer replaces the URL, and the verdict
    /// and the refusal go with the old one. `false` — and nothing changes —
    /// on another form, when the helper has no answer, or when its answer is
    /// the URL itself.
    pub fn toggle_url(&mut self, toggle: impl Fn(&str) -> Option<String>) -> bool {
        if !matches!(self.step, RemoteStep::Add | RemoteStep::Edit { .. }) {
            return false;
        }
        let Some(toggled) = toggle(&self.url) else {
            return false;
        };
        if toggled == self.url {
            return false;
        }
        self.url = toggled;
        self.test = None;
        self.error = None;
        true
    }

    /// Whether "Test connection" has something to ask on the Add and Edit
    /// forms: a URL that is not blank, no test and no write running.
    pub fn can_test(&self) -> bool {
        matches!(self.step, RemoteStep::Add | RemoteStep::Edit { .. })
            && !self.url.trim().is_empty()
            && !self.testing
            && !self.busy
    }

    /// Marks the test as running and forgets the previous verdict and refusal;
    /// `false`, changing nothing, when [`RemotesDraft::can_test`] says no.
    pub fn begin_test(&mut self) -> bool {
        if !self.can_test() {
            return false;
        }
        self.testing = true;
        self.test = None;
        self.error = None;
        true
    }

    /// Lands the test: no test is running any more, `result` is the verdict
    /// the dialog shows, and a refusal is also its error line.
    pub fn finish_test(&mut self, result: Result<TestSummary, String>) {
        self.testing = false;
        self.error = result.as_ref().err().cloned();
        self.test = Some(result);
    }

    /// What is wrong with the form, in a sentence the dialog shows as it is;
    /// `Ok(())` when the write may go ahead. Names and URLs are handed to the
    /// checks without the spaces around them. Add wants a name `check_name`
    /// accepts and the list does not have yet, and a URL `check_url` accepts;
    /// Edit wants the URL checks only; Rename wants a name that is another
    /// name than the remote's own, that `check_name` accepts and that no
    /// other row has; the list has nothing to save.
    pub fn validate(
        &self,
        check_name: impl Fn(&str) -> Result<(), String>,
        check_url: impl Fn(&str) -> Result<(), String>,
        existing: impl Fn(&str) -> bool,
    ) -> Result<(), String> {
        let name = self.name.trim();
        let url = self.url.trim();
        let url_ok = || {
            if url.is_empty() {
                return Err(ENTER_A_URL.to_string());
            }
            check_url(url)
        };
        match &self.step {
            RemoteStep::List => Err(NOTHING_TO_SAVE.to_string()),
            RemoteStep::Add => {
                if name.is_empty() {
                    return Err(ENTER_A_NAME.to_string());
                }
                check_name(name)?;
                if existing(name) {
                    return Err(format!("A remote named {name} already exists"));
                }
                url_ok()
            }
            RemoteStep::Edit { .. } => url_ok(),
            RemoteStep::Rename { original } => {
                if name.is_empty() {
                    return Err(ENTER_A_NAME.to_string());
                }
                // Git would refuse the rename as "already exists"; say it as
                // it is before a write is spent.
                if name == original {
                    return Err(SAME_NAME.to_string());
                }
                check_name(name)?;
                if existing(name) {
                    return Err(format!("A remote named {name} already exists"));
                }
                Ok(())
            }
        }
    }

    /// The write the form's fields describe, without the spaces around them;
    /// `None` on the list or with a field still empty. It does not check
    /// anything: [`RemotesDraft::validate`] goes first.
    pub fn request(&self) -> Option<RemoteRequest> {
        let name = self.name.trim();
        let url = self.url.trim();
        match &self.step {
            RemoteStep::List => None,
            RemoteStep::Add => (!name.is_empty() && !url.is_empty()).then(|| RemoteRequest::Add {
                name: name.to_string(),
                url: url.to_string(),
            }),
            RemoteStep::Edit { original } => (!url.is_empty()).then(|| RemoteRequest::SetUrl {
                name: original.clone(),
                url: url.to_string(),
            }),
            RemoteStep::Rename { original } => (!name.is_empty()).then(|| RemoteRequest::Rename {
                old: original.clone(),
                new: name.to_string(),
            }),
        }
    }

    /// Marks the write as running and forgets the previous refusal; `false`,
    /// changing nothing, when a write is already running or on the list.
    pub fn begin_write(&mut self) -> bool {
        if self.busy || self.step == RemoteStep::List {
            return false;
        }
        self.busy = true;
        self.error = None;
        true
    }

    /// Lands the write: no write is running any more. `Ok` closes the form
    /// back to the list and marks it stale — `true`; `Err` keeps the form and
    /// the fields with Git's words in [`RemotesDraft::error`] — `false`.
    pub fn finish_write(&mut self, result: Result<(), String>) -> bool {
        self.busy = false;
        match result {
            Ok(()) => {
                self.step = RemoteStep::List;
                self.dirty = true;
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }

    /// Takes the list as Git gives it now: the stale mark goes, and the
    /// selection follows the selected remote by name — the first row when
    /// that one is gone, nothing when the list is empty.
    pub fn accept_remotes(&mut self, remotes: Vec<RemoteRow>) {
        let keep = self.selected_row().map(|row| row.name.clone());
        self.remotes = remotes;
        self.selected = keep
            .and_then(|name| self.remotes.iter().position(|row| row.name == name))
            .or_else(|| (!self.remotes.is_empty()).then_some(0));
        self.dirty = false;
    }

    /// The remote the Remove button would remove: the selected row's name, on
    /// the list and only when [`RemotesDraft::can_edit`] says yes.
    pub fn remove_request(&self) -> Option<String> {
        if self.step != RemoteStep::List || !self.can_edit() {
            return None;
        }
        self.selected_row().map(|row| row.name.clone())
    }

    /// Marks the removal of the selected remote as running and forgets the
    /// previous refusal; `None` — changing nothing — unless
    /// [`RemotesDraft::remove_request`] names one. The name comes back for
    /// the job; [`RemotesDraft::finish_write`] lands it like any other write.
    pub fn begin_remove(&mut self) -> Option<String> {
        let name = self.remove_request()?;
        self.busy = true;
        self.error = None;
        Some(name)
    }

    /// The selected row's name and fetch URL, copied so the form can be
    /// filled from them; `None` unless [`RemotesDraft::can_edit`] says yes.
    fn selected_copy(&self) -> Option<(String, String)> {
        let row = self.selected_row()?;
        (!self.busy).then(|| (row.name.clone(), row.fetch_url.clone()))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const OID: &str = "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d";

    fn parent() -> PathBuf {
        PathBuf::from("/repos")
    }

    /// Stands in for the Git-side helper: the last path segment, `.git` off.
    fn derive(url: &str) -> Option<String> {
        let last = url.trim_end_matches('/').rsplit('/').next()?;
        let name = last.trim_end_matches(".git");
        (!name.is_empty()).then(|| name.to_string())
    }

    fn ok() -> Result<(), String> {
        Ok(())
    }

    fn refuses(message: &str) -> Result<(), String> {
        Err(message.to_string())
    }

    fn summary(head: Option<&str>, refs: usize) -> TestSummary {
        TestSummary {
            head: head.map(str::to_string),
            refs,
        }
    }

    fn row(name: &str, fetch_url: &str) -> RemoteRow {
        RemoteRow {
            name: name.to_string(),
            fetch_url: fetch_url.to_string(),
            push_url: None,
        }
    }

    fn rows() -> Vec<RemoteRow> {
        vec![
            row("origin", "https://github.com/pnghfng/pitui.git"),
            row("upstream", "git@github.com:acme/pitui.git"),
        ]
    }

    fn connected() -> TestSummary {
        summary(Some(OID), 12)
    }

    // `git@host:path` <-> `https://host/path`, as the Git-side toggle does.
    fn to_ssh(url: &str) -> Option<String> {
        let rest = url.strip_prefix("https://github.com/")?;
        Some(format!("git@github.com:{rest}"))
    }

    #[test]
    fn a_test_summary_reads_as_the_dialog_does() {
        assert_eq!(
            summary(Some(OID), 12).to_string(),
            "Connected \u{b7} HEAD 1a2b3c4 \u{b7} 12 refs"
        );
        // A short id is already short enough.
        assert_eq!(
            summary(Some("abc1234"), 2).to_string(),
            "Connected \u{b7} HEAD abc1234 \u{b7} 2 refs"
        );
        assert_eq!(
            summary(Some(OID), 1).to_string(),
            "Connected \u{b7} HEAD 1a2b3c4 \u{b7} 1 ref"
        );
        // A remote whose HEAD branch does not exist yet advertises refs only.
        assert_eq!(summary(None, 3).to_string(), "Connected \u{b7} 3 refs");
        assert_eq!(
            summary(None, 0).to_string(),
            "Connected \u{b7} empty repository"
        );
        // A HEAD without refs is not an empty repository, whatever the count.
        assert_eq!(
            summary(Some(OID), 0).to_string(),
            "Connected \u{b7} HEAD 1a2b3c4"
        );
    }

    #[test]
    fn a_new_clone_draft_is_empty_and_offers_nothing() {
        let draft = CloneDraft::new(Some(parent()));
        assert_eq!(draft.parent, Some(parent()));
        assert_eq!(draft.url, "");
        assert_eq!(draft.name, "");
        assert!(!draft.name_edited);
        assert_eq!(draft.test, None);
        assert!(!draft.testing);
        assert_eq!(draft.phase, ClonePhase::Idle);
        assert_eq!(draft.progress, None);
        assert_eq!(draft.error, None);
        assert!(!draft.can_test());
        assert_eq!(draft.target(derive), None);
        assert_eq!(CloneDraft::new(None).parent, None);
    }

    #[test]
    fn a_url_change_keeps_what_was_typed_and_forgets_the_verdict() {
        let mut draft = CloneDraft::new(Some(parent()));
        draft.edit_url("  https://github.com/pnghfng/pitui.git\n".to_string());
        // Nothing is trimmed: what the user sees is what is kept.
        assert_eq!(draft.url, "  https://github.com/pnghfng/pitui.git\n");
        assert!(draft.can_test());
        draft.begin_test();
        draft.finish_test(Err("Could not resolve host.".to_string()));
        assert_eq!(draft.error.as_deref(), Some("Could not resolve host."));
        draft.edit_name("mine".to_string());
        draft.edit_url("https://github.com/pnghfng/pitui".to_string());
        assert_eq!(draft.test, None);
        assert_eq!(draft.error, None);
        // The typed name and its mark stay; only the verdicts go.
        assert_eq!(draft.name, "mine");
        assert!(draft.name_edited);
    }

    #[test]
    fn a_typed_name_wins_and_an_edited_name_stays_edited() {
        let mut draft = CloneDraft::new(Some(parent()));
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        assert_eq!(draft.derived_name(derive).as_deref(), Some("pitui"));
        assert!(!draft.name_edited);
        // Editing the URL leaves the name to be derived again.
        draft.edit_url("https://github.com/pnghfng/other.git".to_string());
        assert_eq!(draft.derived_name(derive).as_deref(), Some("other"));
        assert!(!draft.name_edited);
        draft.edit_name("  my fork  ".to_string());
        assert!(draft.name_edited);
        assert_eq!(draft.derived_name(derive).as_deref(), Some("my fork"));
        draft.edit_url("https://github.com/pnghfng/third.git".to_string());
        // The model keeps the typed name; the mark tells the view not to
        // re-derive it.
        assert_eq!(draft.derived_name(derive).as_deref(), Some("my fork"));
        assert!(draft.name_edited);
        // Clearing the name falls back to the URL, blank counted as empty.
        draft.edit_name("   ".to_string());
        assert_eq!(draft.derived_name(derive).as_deref(), Some("third"));
        assert!(draft.name_edited);
        draft.edit_url("https://github.com/pnghfng/.git".to_string());
        assert_eq!(draft.derived_name(derive), None);
        assert_eq!(draft.derived_name(|_| None), None);
        // A helper's blank answer is no name.
        assert_eq!(
            CloneDraft::new(None)
                .derived_name(|_| Some("  ".to_string()))
                .map(|name| name.is_empty()),
            None
        );
    }

    #[test]
    fn the_target_is_the_parent_joined_with_the_name() {
        let mut draft = CloneDraft::new(None);
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        assert_eq!(draft.target(derive), None);
        draft.parent = Some(parent());
        assert_eq!(draft.target(derive), Some(parent().join("pitui")));
        draft.edit_name("mine".to_string());
        assert_eq!(draft.target(derive), Some(parent().join("mine")));
        draft.edit_name(String::new());
        assert_eq!(draft.target(|_| None), None);
    }

    #[test]
    fn a_test_needs_a_url_and_an_idle_dialog() {
        let mut draft = CloneDraft::new(Some(parent()));
        assert!(!draft.can_test());
        draft.edit_url("   ".to_string());
        assert!(!draft.can_test());
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        assert!(draft.can_test());
        draft.begin_test();
        assert!(draft.testing);
        assert!(!draft.can_test());
        assert_eq!(draft.phase, ClonePhase::Idle);
        draft.finish_test(Ok(connected()));
        assert!(!draft.testing);
        assert!(draft.can_test());
        draft.begin_clone();
        assert!(!draft.can_test());
        draft.finish_clone(Ok(()));
        assert!(!draft.can_test());
        assert!(!draft.can_test());
    }

    #[test]
    fn a_clone_needs_a_url_a_directory_and_a_name() {
        let mut draft = CloneDraft::new(None);
        let ready = |draft: &CloneDraft, derive: fn(&str) -> Option<String>| {
            draft.validate(|_| Ok(()), derive)
        };
        assert_eq!(ready(&draft, derive), Err(ENTER_A_URL.to_string()));
        draft.parent = Some(parent());
        assert!(ready(&draft, derive).is_err());
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        // The name comes from the URL when nothing is typed.
        assert_eq!(ready(&draft, derive), Ok(parent().join("pitui")));
        assert_eq!(ready(&draft, |_| None), Err(ENTER_A_NAME.to_string()));
        draft.edit_name("mine".to_string());
        assert_eq!(ready(&draft, |_| None), Ok(parent().join("mine")));
        // A test in flight keeps the form waiting; its outcome does not.
        draft.begin_test();
        assert!(draft.testing);
        draft.finish_test(Err("timed out".to_string()));
        assert!(!draft.testing);
        assert!(ready(&draft, derive).is_ok());
        assert_eq!(
            draft.error.as_deref(),
            Some("timed out"),
            "a refused test must still leave the clone clickable"
        );
        draft.begin_clone();
        assert!(draft.request_cancel());
        assert_eq!(draft.phase, ClonePhase::Cancelled);
        assert!(draft.finish_clone(Ok(())));
        assert_eq!(draft.phase, ClonePhase::Done);
        assert!(!draft.can_test());
    }

    #[test]
    fn a_clone_is_validated_field_by_field() {
        let mut draft = CloneDraft::new(None);
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        // The URL check speaks first, in its own words.
        assert_eq!(
            draft.validate(|_| refuses("Not a URL."), derive),
            Err("Not a URL.".to_string())
        );
        assert_eq!(
            draft.validate(|_| ok(), derive),
            Err("Choose a directory".to_string())
        );
        draft.parent = Some(parent());
        assert_eq!(
            draft.validate(|_| ok(), |_| None),
            Err("Enter a name".to_string())
        );
        draft.edit_name("pitui".to_string());
        assert_eq!(draft.validate(|_| ok(), derive), Ok(parent().join("pitui")));
        for name in ["a/b", "a\\b", ".", ".."] {
            draft.edit_name(name.to_string());
            assert_eq!(
                draft.validate(|_| ok(), derive),
                Err("Use a plain folder name".to_string()),
                "{name:?}"
            );
        }
        // Spaces around a name are not part of it; a dot inside is fine.
        draft.edit_name("  v1.2  ".to_string());
        assert_eq!(draft.validate(|_| ok(), derive), Ok(parent().join("v1.2")));
        // The check sees the URL without the spaces around it.
        let seen = RefCell::new(Vec::new());
        draft.edit_url("  https://x.test/repo  ".to_string());
        let check = |url: &str| {
            seen.borrow_mut().push(url.to_string());
            Ok(())
        };
        assert_eq!(draft.validate(check, derive), Ok(parent().join("v1.2")));
        assert_eq!(seen.into_inner(), ["https://x.test/repo"]);
    }

    #[test]
    fn a_test_lands_its_verdict_in_place() {
        let mut draft = CloneDraft::new(Some(parent()));
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        draft.error = Some("old".to_string());
        draft.begin_test();
        assert!(draft.testing);
        assert_eq!(draft.test, None);
        assert_eq!(draft.error, None);
        draft.finish_test(Err("authentication failed".to_string()));
        assert!(!draft.testing);
        assert_eq!(draft.test, Some(Err("authentication failed".to_string())));
        assert_eq!(draft.error.as_deref(), Some("authentication failed"));
        draft.begin_test();
        assert_eq!(draft.test, None);
        assert_eq!(draft.error, None);
        draft.finish_test(Ok(connected()));
        assert_eq!(draft.test, Some(Ok(connected())));
        assert_eq!(draft.error, None);
        assert_eq!(draft.phase, ClonePhase::Idle);
    }

    #[test]
    fn progress_arrives_only_while_cloning() {
        let mut draft = CloneDraft::new(Some(parent()));
        draft.progress("Receiving objects 10%".to_string());
        assert_eq!(draft.progress, None);
        draft.error = Some("old".to_string());
        draft.begin_clone();
        assert_eq!(draft.phase, ClonePhase::Cloning);
        assert_eq!(draft.progress, None);
        assert_eq!(draft.error, None);
        draft.progress("Receiving objects 45%".to_string());
        assert_eq!(draft.progress.as_deref(), Some("Receiving objects 45%"));
        draft.progress("Resolving deltas 100%".to_string());
        assert_eq!(draft.progress.as_deref(), Some("Resolving deltas 100%"));
        draft.finish_clone(Ok(()));
        assert_eq!(draft.progress, None);
        draft.progress("late line".to_string());
        assert_eq!(draft.progress, None);
    }

    #[test]
    fn cancel_stops_a_clone_and_only_waits_for_git() {
        let mut draft = CloneDraft::new(Some(parent()));
        assert!(!draft.request_cancel());
        assert_eq!(draft.phase, ClonePhase::Idle);
        draft.begin_clone();
        draft.progress("Receiving objects 45%".to_string());
        assert!(draft.request_cancel());
        assert_eq!(draft.phase, ClonePhase::Cancelled);
        // Asking again changes nothing: Git's answer is what is pending.
        assert!(!draft.request_cancel());
        assert_eq!(draft.phase, ClonePhase::Cancelled);
        draft.finish_clone(Ok(()));
        assert!(!draft.request_cancel());
        assert_eq!(draft.phase, ClonePhase::Done);
    }

    #[test]
    fn cancel_forgets_a_test_and_stays_idle() {
        let mut draft = CloneDraft::new(Some(parent()));
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        draft.begin_test();
        assert!(draft.request_cancel());
        assert!(!draft.testing);
        assert_eq!(draft.test, None);
        assert_eq!(draft.error, None);
        assert_eq!(draft.phase, ClonePhase::Idle);
        assert!(!draft.request_cancel());
        // A late answer still lands; the wiring drops it by generation.
        draft.finish_test(Ok(connected()));
        assert_eq!(draft.test, Some(Ok(connected())));
    }

    #[test]
    fn a_clone_lands_done_or_back_to_the_form() {
        let mut draft = CloneDraft::new(Some(parent()));
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        draft.edit_name("pitui".to_string());
        draft.begin_clone();
        draft.progress("Receiving objects 45%".to_string());
        assert!(!draft.finish_clone(Err(
            "fatal: destination path 'pitui' already exists".to_string()
        )));
        assert_eq!(draft.phase, ClonePhase::Idle);
        assert_eq!(
            draft.error.as_deref(),
            Some("fatal: destination path 'pitui' already exists")
        );
        assert_eq!(draft.progress, None);
        // What was typed survives the refusal, so the user can change one
        // thing and try again.
        assert_eq!(draft.url, "https://github.com/pnghfng/pitui.git");
        assert_eq!(draft.name, "pitui");
        assert!(draft.validate(|_| Ok(()), derive).is_ok());
        draft.begin_clone();
        assert_eq!(draft.error, None);
        assert!(draft.finish_clone(Ok(())));
        assert_eq!(draft.phase, ClonePhase::Done);
        assert_eq!(draft.error, None);
    }

    #[test]
    fn a_cancelled_clone_lands_whatever_git_really_did() {
        let mut draft = CloneDraft::new(Some(parent()));
        draft.begin_clone();
        assert!(draft.request_cancel());
        assert_eq!(draft.phase, ClonePhase::Cancelled);
        // Git finished before the cancel reached it: the truth is Done.
        assert!(draft.finish_clone(Ok(())));
        assert_eq!(draft.phase, ClonePhase::Done);

        let mut draft = CloneDraft::new(Some(parent()));
        draft.begin_clone();
        assert!(draft.request_cancel());
        assert!(!draft.finish_clone(Err("cancelled by user".to_string())));
        assert_eq!(draft.phase, ClonePhase::Idle);
        assert_eq!(draft.error.as_deref(), Some("cancelled by user"));
    }

    #[test]
    fn a_new_remotes_draft_selects_the_first_row() {
        let draft = RemotesDraft::new(rows());
        assert_eq!(draft.step, RemoteStep::List);
        assert_eq!(draft.selected, Some(0));
        assert_eq!(draft.rows(), rows().as_slice());
        assert!(draft.has_remotes());
        assert!(draft.can_edit());
        assert_eq!(draft.title(), "Remotes");
        assert_eq!(draft.name, "");
        assert_eq!(draft.url, "");
        assert_eq!(draft.test, None);
        assert!(!draft.testing);
        assert!(!draft.busy);
        assert_eq!(draft.error, None);
        assert!(!draft.dirty);
        assert!(!draft.can_test());
        assert_eq!(
            RemotesDraft::REMOVE_NOTE,
            "Only this repository's configuration goes; nothing on the host changes."
        );

        let empty = RemotesDraft::new(Vec::new());
        assert_eq!(empty.selected, None);
        assert!(!empty.has_remotes());
        assert!(!empty.can_edit());
        assert_eq!(empty.rows(), Vec::<RemoteRow>::new().as_slice());
    }

    #[test]
    fn a_selection_out_of_range_is_no_selection() {
        let mut draft = RemotesDraft::new(rows());
        draft.select(1);
        assert_eq!(draft.selected, Some(1));
        assert_eq!(
            draft.selected_row().map(|row| row.name.as_str()),
            Some("upstream")
        );
        draft.select(2);
        assert_eq!(draft.selected, None);
        assert_eq!(draft.selected_row(), None);
        assert!(!draft.can_edit());
        draft.select(0);
        assert_eq!(
            draft.selected_row().map(|row| row.name.as_str()),
            Some("origin")
        );
    }

    #[test]
    fn titles_name_the_step() {
        let mut draft = RemotesDraft::new(rows());
        assert_eq!(draft.title(), "Remotes");
        draft.begin_add();
        assert_eq!(draft.title(), "Add remote");
        draft.back();
        assert!(draft.begin_edit());
        assert_eq!(draft.title(), "Edit remote origin");
        draft.back();
        draft.select(1);
        assert!(draft.begin_rename());
        assert_eq!(draft.title(), "Rename upstream");
    }

    #[test]
    fn add_edit_and_rename_start_from_the_list() {
        let mut draft = RemotesDraft::new(rows());
        draft.select(1);
        assert!(draft.begin_edit());
        assert_eq!(
            draft.step,
            RemoteStep::Edit {
                original: "upstream".to_string()
            }
        );
        assert_eq!(draft.name, "upstream");
        assert_eq!(draft.url, "git@github.com:acme/pitui.git");
        // The selection stays under the form, for when it closes.
        assert_eq!(draft.selected, Some(1));
        // Not from a form: the buttons are not there.
        assert!(!draft.begin_edit());
        assert!(!draft.begin_rename());
        assert!(!draft.begin_add_or_nothing());
        draft.edit_url("https://github.com/acme/pitui.git".to_string());
        draft.begin_test();
        draft.finish_test(Err("no".to_string()));
        draft.back();
        assert_eq!(draft.step, RemoteStep::List);
        assert_eq!(draft.test, None);
        assert_eq!(draft.error, None);
        assert!(!draft.testing);
        assert_eq!(draft.selected, Some(1));
        // The fields stay as typed; the next form resets what it uses.
        assert_eq!(draft.url, "https://github.com/acme/pitui.git");

        assert!(draft.begin_rename());
        assert_eq!(
            draft.step,
            RemoteStep::Rename {
                original: "upstream".to_string()
            }
        );
        assert_eq!(draft.name, "upstream");
        draft.back();

        draft.begin_add();
        assert_eq!(draft.step, RemoteStep::Add);
        assert_eq!(draft.name, "");
        assert_eq!(draft.url, "");
        assert_eq!(draft.test, None);
        assert_eq!(draft.error, None);
        assert_eq!(draft.selected, Some(1));
    }

    #[test]
    fn the_row_buttons_wait_for_a_write_and_a_row() {
        let mut draft = RemotesDraft::new(Vec::new());
        assert!(!draft.begin_edit());
        assert!(!draft.begin_rename());
        assert_eq!(draft.step, RemoteStep::List);
        assert_eq!(draft.remove_request(), None);

        let mut draft = RemotesDraft::new(rows());
        draft.begin_add();
        draft.edit_name("fork".to_string());
        draft.edit_url("https://github.com/me/pitui.git".to_string());
        assert!(draft.begin_write());
        assert!(draft.busy);
        assert!(!draft.can_edit());
        draft.back();
        assert!(!draft.begin_edit());
        assert!(!draft.begin_rename());
        assert_eq!(draft.step, RemoteStep::List);
        assert_eq!(draft.remove_request(), None);
        assert!(!draft.begin_write(), "a second write waits for the first");
        assert!(!draft.finish_write(Err("boom".to_string())));
        assert!(!draft.busy);
        assert!(draft.begin_edit());
    }

    #[test]
    fn typing_clears_what_the_last_answer_said() {
        let mut draft = RemotesDraft::new(rows());
        draft.begin_add();
        draft.edit_name("fork".to_string());
        draft.error = Some("A remote named fork already exists".to_string());
        draft.edit_name("fork2".to_string());
        assert_eq!(draft.name, "fork2");
        assert_eq!(draft.error, None);
        draft.edit_url("https://github.com/me/pitui.git".to_string());
        draft.begin_test();
        draft.finish_test(Ok(connected()));
        draft.error = Some("x".to_string());
        draft.edit_url("https://github.com/me/other.git".to_string());
        assert_eq!(draft.url, "https://github.com/me/other.git");
        assert_eq!(draft.test, None);
        assert_eq!(draft.error, None);
    }

    #[test]
    fn the_url_toggles_between_https_and_ssh() {
        let mut draft = RemotesDraft::new(rows());
        assert!(!draft.toggle_url(to_ssh), "nothing to toggle on the list");
        draft.begin_edit();
        assert_eq!(draft.url, "https://github.com/pnghfng/pitui.git");
        draft.begin_test();
        draft.finish_test(Ok(connected()));
        assert!(draft.toggle_url(to_ssh));
        assert_eq!(draft.url, "git@github.com:pnghfng/pitui.git");
        // The verdict was about the other URL.
        assert_eq!(draft.test, None);
        assert!(!draft.testing);
        // The helper has no answer for an SSH URL: nothing changes.
        assert!(!draft.toggle_url(to_ssh));
        assert_eq!(draft.url, "git@github.com:pnghfng/pitui.git");
        // An answer equal to the URL is no change either, and keeps a verdict.
        draft.finish_test(Ok(connected()));
        assert!(!draft.toggle_url(|url| Some(url.to_string())));
        assert_eq!(draft.test, Some(Ok(connected())));
        assert!(draft.toggle_url(|_| Some("https://github.com/pnghfng/pitui".to_string())));
        assert_eq!(draft.url, "https://github.com/pnghfng/pitui");
        assert_eq!(draft.test, None);
        assert_eq!(draft.error, None);
        // The Add form toggles too; the Rename form has no URL.
        draft.back();
        draft.begin_add();
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        assert!(draft.toggle_url(to_ssh));
        assert_eq!(draft.url, "git@github.com:pnghfng/pitui.git");
        draft.back();
        assert!(draft.begin_rename());
        assert!(!draft.toggle_url(to_ssh));
    }

    #[test]
    fn a_test_needs_a_form_a_url_and_nothing_running() {
        let mut draft = RemotesDraft::new(rows());
        assert!(!draft.can_test());
        assert!(!draft.begin_test());
        draft.begin_add();
        assert!(!draft.can_test());
        draft.edit_url("   ".to_string());
        assert!(!draft.can_test());
        assert!(!draft.begin_test());
        draft.edit_url("https://github.com/me/pitui.git".to_string());
        assert!(draft.can_test());
        assert!(draft.begin_test());
        assert!(draft.testing);
        assert!(!draft.can_test());
        assert!(!draft.begin_test(), "one test at a time");
        draft.finish_test(Ok(connected()));
        assert!(!draft.testing);
        assert_eq!(draft.test, Some(Ok(connected())));
        assert_eq!(draft.error, None);
        // A write in flight waits, even on the Edit form.
        assert!(draft.begin_write());
        assert!(!draft.can_test());
        assert!(!draft.begin_test());
        draft.finish_write(Err("no".to_string()));
        assert!(draft.can_test());
        draft.begin_test();
        draft.finish_test(Err("Could not resolve host.".to_string()));
        assert_eq!(draft.test, Some(Err("Could not resolve host.".to_string())));
        assert_eq!(draft.error.as_deref(), Some("Could not resolve host."));
        assert_eq!(draft.step, RemoteStep::Add);
    }

    #[test]
    fn an_add_is_validated_field_by_field() {
        let mut draft = RemotesDraft::new(rows());
        draft.begin_add();
        assert_eq!(
            draft.validate(|_| ok(), |_| ok(), |_| false),
            Err("Enter a name".to_string())
        );
        draft.edit_name("fork".to_string());
        assert_eq!(
            draft.validate(|name| refuses(&format!("{name}?")), |_| ok(), |_| false),
            Err("fork?".to_string())
        );
        assert_eq!(
            draft.validate(|_| ok(), |_| ok(), |name| name == "fork"),
            Err("A remote named fork already exists".to_string())
        );
        assert_eq!(
            draft.validate(|_| ok(), |_| ok(), |_| false),
            Err("Enter a URL".to_string())
        );
        draft.edit_url("https://github.com/me/pitui.git".to_string());
        assert_eq!(
            draft.validate(
                |_| ok(),
                |_| refuses("Unsupported URL protocol."),
                |_| false
            ),
            Err("Unsupported URL protocol.".to_string())
        );
        assert_eq!(draft.validate(|_| ok(), |_| ok(), |_| false), Ok(()));
        // The checks see the fields without the spaces around them.
        draft.edit_name(" fork ".to_string());
        draft.edit_url(" https://github.com/me/pitui.git ".to_string());
        let seen = RefCell::new(Vec::new());
        let check_name = |name: &str| {
            seen.borrow_mut().push(name.to_string());
            Ok(())
        };
        assert_eq!(draft.validate(check_name, |_| ok(), |_| false), Ok(()));
        assert_eq!(seen.into_inner(), ["fork"]);
        assert_eq!(
            draft.request(),
            Some(RemoteRequest::Add {
                name: "fork".to_string(),
                url: "https://github.com/me/pitui.git".to_string()
            })
        );
    }

    #[test]
    fn an_edit_checks_the_url_only() {
        let mut draft = RemotesDraft::new(rows());
        assert!(draft.begin_edit());
        assert_eq!(
            draft.step,
            RemoteStep::Edit {
                original: "origin".to_string()
            }
        );
        // The name is the remote's; only the URL can be wrong.
        assert_eq!(
            draft.validate(|name| refuses(&format!("{name}?")), |_| ok(), |_| true),
            Ok(())
        );
        draft.edit_url(String::new());
        assert_eq!(
            draft.validate(|_| ok(), |_| ok(), |_| true),
            Err("Enter a URL".to_string())
        );
        draft.edit_url("https://github.com/pnghfng/pitui.git".to_string());
        assert_eq!(
            draft.validate(|_| ok(), |_| refuses("Unsupported URL protocol."), |_| true),
            Err("Unsupported URL protocol.".to_string())
        );
        assert_eq!(
            draft.request(),
            Some(RemoteRequest::SetUrl {
                name: "origin".to_string(),
                url: "https://github.com/pnghfng/pitui.git".to_string()
            })
        );
        draft.edit_url("  ".to_string());
        assert_eq!(draft.request(), None);
    }

    #[test]
    fn a_rename_wants_another_name_that_is_free() {
        let mut draft = RemotesDraft::new(rows());
        assert!(draft.begin_rename());
        assert_eq!(
            draft.step,
            RemoteStep::Rename {
                original: "origin".to_string()
            }
        );
        assert_eq!(draft.name, "origin");
        // The remote's own name is no rename.
        assert_eq!(
            draft.validate(|_| ok(), |_| ok(), |_| true),
            Err("That is its name already.".to_string())
        );
        draft.edit_name("  ".to_string());
        assert_eq!(
            draft.validate(|_| ok(), |_| ok(), |_| true),
            Err("Enter a name".to_string())
        );
        draft.edit_name("up stream".to_string());
        assert_eq!(
            draft.validate(|name| refuses(&format!("{name}?")), |_| ok(), |_| false),
            Err("up stream?".to_string())
        );
        // The other row has that name.
        draft.edit_name("upstream".to_string());
        assert_eq!(
            draft.validate(
                |_| ok(),
                |_| ok(),
                |name| rows().iter().any(|row| row.name == name)
            ),
            Err("A remote named upstream already exists".to_string())
        );
        draft.edit_name("fork".to_string());
        assert_eq!(
            draft.validate(
                |_| ok(),
                |_| ok(),
                |name| rows().iter().any(|row| row.name == name)
            ),
            Ok(())
        );
        assert_eq!(
            draft.request(),
            Some(RemoteRequest::Rename {
                old: "origin".to_string(),
                new: "fork".to_string()
            })
        );
        draft.edit_name(String::new());
        assert_eq!(draft.request(), None);
    }

    #[test]
    fn the_list_has_nothing_to_save() {
        let mut draft = RemotesDraft::new(rows());
        assert_eq!(
            draft.validate(|_| ok(), |_| ok(), |_| true),
            Err("Nothing to save".to_string())
        );
        assert_eq!(draft.request(), None);
        assert!(!draft.begin_write());
        assert!(!draft.busy);
    }

    #[test]
    fn a_write_lands_on_the_list_or_stays_on_the_form() {
        let mut draft = RemotesDraft::new(rows());
        draft.begin_add();
        draft.edit_name("fork".to_string());
        draft.edit_url("https://github.com/me/pitui.git".to_string());
        draft.error = Some("old".to_string());
        assert!(draft.begin_write());
        assert!(draft.busy);
        assert_eq!(draft.error, None);
        assert!(!draft.begin_write());
        assert!(!draft.finish_write(Err("fatal: remote fork already exists".to_string())));
        assert!(!draft.busy);
        assert_eq!(draft.step, RemoteStep::Add);
        assert_eq!(
            draft.error.as_deref(),
            Some("fatal: remote fork already exists")
        );
        // The fields stay for the user to change one thing.
        assert_eq!(draft.name, "fork");
        assert_eq!(draft.url, "https://github.com/me/pitui.git");
        assert!(!draft.dirty);

        assert!(draft.begin_write());
        assert!(draft.finish_write(Ok(())));
        assert!(!draft.busy);
        assert_eq!(draft.step, RemoteStep::List);
        assert!(draft.dirty);
        assert_eq!(draft.error, None);
        assert_eq!(draft.title(), "Remotes");
        // A settled dialog has no second write to land.
        assert!(!draft.begin_write());
        assert!(!draft.finish_write(Err("late".to_string())));
        assert_eq!(draft.error.as_deref(), Some("late"));
        assert_eq!(draft.step, RemoteStep::List);
    }

    #[test]
    fn the_list_is_stale_until_it_is_replaced() {
        let mut draft = RemotesDraft::new(rows());
        draft.select(1);
        assert!(draft.begin_rename());
        draft.edit_name("acme".to_string());
        assert!(draft.begin_write());
        assert!(draft.finish_write(Ok(())));
        // The stale list still says upstream; the selection still points at
        // it by index.
        assert!(draft.dirty);
        assert_eq!(
            draft.selected_row().map(|row| row.name.as_str()),
            Some("upstream")
        );

        // A fresh list that kept the selected remote, elsewhere: follow it.
        let fresh = [
            row("acme", "git@github.com:acme/pitui.git"),
            row("origin", "https://github.com/pnghfng/pitui.git"),
        ];
        draft.accept_remotes(vec![fresh[1].clone(), fresh[0].clone()]);
        assert!(!draft.dirty);
        assert_eq!(
            draft.rows(),
            [fresh[1].clone(), fresh[0].clone()].as_slice()
        );
        // upstream is gone by name, so the first row takes the selection.
        assert_eq!(draft.selected, Some(0));

        // Renaming shows once the list is read again: the row is found by name.
        let mut draft = RemotesDraft::new(rows());
        draft.select(1);
        draft.accept_remotes(vec![
            fresh[1].clone(),
            fresh[0].clone(),
            row("upstream", "u"),
        ]);
        assert_eq!(draft.selected, Some(2));
        draft.accept_remotes(Vec::new());
        assert_eq!(draft.selected, None);
        assert!(!draft.dirty);
    }

    #[test]
    fn remove_names_the_selected_row_from_the_list_only() {
        let mut draft = RemotesDraft::new(rows());
        assert_eq!(draft.remove_request().as_deref(), Some("origin"));
        draft.select(1);
        assert_eq!(draft.remove_request().as_deref(), Some("upstream"));
        draft.select(9);
        assert_eq!(draft.remove_request(), None);
        draft.select(0);
        draft.begin_add();
        assert_eq!(draft.remove_request(), None);
        draft.back();
        assert!(!draft.begin_write());
        assert_eq!(draft.remove_request().as_deref(), Some("origin"));
        assert_eq!(RemotesDraft::new(Vec::new()).remove_request(), None);
    }
}
