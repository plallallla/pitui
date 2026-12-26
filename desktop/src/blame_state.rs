//! The blame of one file as plain data: the request in flight with the flag
//! that stops its Git, the lines Git answered with the commit behind each,
//! the line selected, the commits told apart, and the trail of files blamed
//! before, so the page can go back and forward the way a browser does.
//!
//! Nothing here draws, runs Git or reads a clock. [`BlameState::begin`]
//! hands out the request the view routes through `git_io`; the answer lands
//! only while it is the request still in flight. "Blame older" is two steps:
//! the selected line either names the commit and path before it, or the view
//! has to ask the line's commit for its parent first
//! ([`Older::Parent`]) and hand the answer back
//! ([`BlameState::apply_parent`]).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::blame_ops::{self, Blame, BlameCommit, BlameLine};

use crate::state::Generation;

/// The file blamed, at a commit or at `HEAD`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameSubject {
    pub path: GitPath,
    pub at: Option<CommitHash>,
}

impl BlameSubject {
    /// The page's title.
    pub fn title(&self) -> String {
        match &self.at {
            Some(at) => format!("Blame of {} at {}", self.path.as_str(), at.short()),
            None => format!("Blame of {} (HEAD)", self.path.as_str()),
        }
    }
}

/// One page asked for; the answer is applied only while this is the request
/// in flight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameRequest {
    pub generation: Generation,
    pub sequence: u64,
    pub subject: BlameSubject,
    pub ignore_whitespace: bool,
    pub detect_movement: bool,
    pub ignore: Vec<CommitHash>,
}

impl BlameRequest {
    /// The request in the terms of `blame_ops`.
    pub fn call(&self) -> blame_ops::BlameRequest {
        blame_ops::BlameRequest {
            path: self.subject.path.clone(),
            at: self.subject.at.clone(),
            ignore_whitespace: self.ignore_whitespace,
            detect_movement: self.detect_movement,
            ignore: self.ignore.clone(),
        }
    }
}

/// A request on its way to Git, with the flag that stops it.
#[derive(Clone, Debug)]
pub struct BlameJob {
    pub request: BlameRequest,
    pub cancel: Arc<AtomicBool>,
}

/// Where "blame older" leads from the selected line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Older {
    /// No line is selected.
    Nothing,
    /// The line's commit is the root, or a boundary Git did not cross:
    /// nothing is older.
    Root,
    /// The line names the file as it was in the commit before.
    Previous { path: GitPath, at: CommitHash },
    /// The line's commit has to be asked for its parent first.
    Parent(CommitHash),
}

/// The blame of one file: the subject, the request in flight, the lines or
/// the failure, the line selected, the options, and the trail of subjects.
#[derive(Clone, Debug, Default)]
pub struct BlameState {
    subject: Option<BlameSubject>,
    sequence: u64,
    running: Option<(BlameRequest, Arc<AtomicBool>)>,
    blame: Option<Blame>,
    failure: Option<String>,
    notice: Option<String>,
    selected: Option<usize>,
    ignore_whitespace: bool,
    detect_movement: bool,
    ignore: Vec<CommitHash>,
    back: Vec<BlameSubject>,
    forward: Vec<BlameSubject>,
}

impl BlameState {
    /// The subject of the page on screen; `None` while the page is closed.
    pub fn subject(&self) -> Option<&BlameSubject> {
        self.subject.as_ref()
    }

    /// The page's title; `None` while the page is closed.
    pub fn title(&self) -> Option<String> {
        self.subject().map(BlameSubject::title)
    }

    pub fn blame(&self) -> Option<&Blame> {
        self.blame.as_ref()
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Why "blame older" went nowhere, in Git's or the page's words.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn running(&self) -> Option<&BlameRequest> {
        self.running.as_ref().map(|(request, _)| request)
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn ignore_whitespace(&self) -> bool {
        self.ignore_whitespace
    }

    pub fn detect_movement(&self) -> bool {
        self.detect_movement
    }

    /// The commits left out of the blame, in the order they were added.
    pub fn ignored(&self) -> &[CommitHash] {
        &self.ignore
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// The line at `index` with the commit behind it.
    pub fn line(&self, index: usize) -> Option<(&BlameLine, Option<&BlameCommit>)> {
        let blame = self.blame.as_ref()?;
        let line = blame.lines.get(index)?;
        Some((
            line,
            line.commit.and_then(|commit| blame.commits.get(commit)),
        ))
    }

    pub fn selected_line(&self) -> Option<(&BlameLine, Option<&BlameCommit>)> {
        self.line(self.selected?)
    }

    /// The commit behind the selected line.
    pub fn selected_commit(&self) -> Option<&BlameCommit> {
        self.selected_line()?.1
    }

    /// The blame's commits, newest first by Git's own order.
    pub fn commits(&self) -> &[BlameCommit] {
        self.blame.as_ref().map_or(&[], |blame| &blame.commits)
    }

    /// Selects the first line of the commit at `index` of the commit list.
    pub fn select_commit(&mut self, index: usize) -> bool {
        let Some(commit) = self
            .blame
            .as_ref()
            .and_then(|blame| blame.commits.get(index))
        else {
            return false;
        };
        let oid = commit.oid.clone();
        let line = self.blame.as_ref().and_then(|blame| {
            blame.lines.iter().position(|line| {
                line.commit
                    .and_then(|commit| blame.commits.get(commit))
                    .is_some_and(|commit| commit.oid == oid)
            })
        });
        self.select(line)
    }

    /// Blames `subject`: the page before joins the trail, the trail ahead
    /// goes, the commits ignored are forgotten, and the Git of a request in
    /// flight is stopped. The view follows with [`Self::begin`].
    pub fn open(&mut self, subject: BlameSubject) {
        self.cancel();
        if let Some(current) = self.subject.take()
            && current != subject
        {
            self.back.push(current);
            self.forward.clear();
        }
        self.subject = Some(subject);
        self.blame = None;
        self.failure = None;
        self.notice = None;
        self.selected = None;
        self.ignore.clear();
    }

    /// Closes the page and its trail.
    pub fn close(&mut self) {
        self.cancel();
        self.subject = None;
        self.blame = None;
        self.failure = None;
        self.notice = None;
        self.selected = None;
        self.ignore.clear();
        self.back.clear();
        self.forward.clear();
    }

    /// Steps back along the trail.
    pub fn go_back(&mut self) -> bool {
        let Some(previous) = self.back.pop() else {
            return false;
        };
        if let Some(current) = self.subject.clone() {
            self.forward.push(current);
        }
        self.navigate(previous);
        true
    }

    /// Steps forward along the trail.
    pub fn go_forward(&mut self) -> bool {
        let Some(next) = self.forward.pop() else {
            return false;
        };
        if let Some(current) = self.subject.clone() {
            self.back.push(current);
        }
        self.navigate(next);
        true
    }

    fn navigate(&mut self, subject: BlameSubject) {
        self.cancel();
        self.subject = Some(subject);
        self.blame = None;
        self.failure = None;
        self.notice = None;
        self.selected = None;
        self.ignore.clear();
    }

    /// Describes the page to read; `None` while the page is closed or the
    /// same request is already in flight.
    pub fn begin(&mut self, generation: Generation) -> Option<BlameJob> {
        let subject = self.subject.clone()?;
        let request = BlameRequest {
            generation,
            sequence: self.sequence + 1,
            subject,
            ignore_whitespace: self.ignore_whitespace,
            detect_movement: self.detect_movement,
            ignore: self.ignore.clone(),
        };
        if let Some((running, _)) = &self.running
            && running.subject == request.subject
            && running.ignore_whitespace == request.ignore_whitespace
            && running.detect_movement == request.detect_movement
            && running.ignore == request.ignore
        {
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.sequence += 1;
        self.running = Some((request.clone(), cancel.clone()));
        self.failure = None;
        Some(BlameJob { request, cancel })
    }

    /// Forgets the lines landed, so the page is read again; the subject, the
    /// trail and the options stay.
    pub fn invalidate(&mut self) {
        self.cancel();
        self.blame = None;
        self.failure = None;
        self.notice = None;
        self.selected = None;
    }

    /// Stops the Git of the request in flight and forgets it; `false` when
    /// none was. The lines on screen stay.
    pub fn cancel(&mut self) -> bool {
        let Some((_, cancel)) = self.running.take() else {
            return false;
        };
        cancel.store(true, Ordering::SeqCst);
        true
    }

    /// Applies Git's answer to `request`: the lines, or the failure in Git's
    /// words. `false` when the request is no longer the one in flight.
    pub fn apply(&mut self, request: &BlameRequest, answer: Result<Blame, String>) -> bool {
        if self.running.as_ref().map(|(running, _)| running) != Some(request) {
            return false;
        }
        self.running = None;
        self.selected = None;
        self.notice = None;
        match answer {
            Ok(blame) => {
                let first = (!blame.lines.is_empty()).then_some(0);
                self.blame = Some(blame);
                self.failure = None;
                self.selected = first;
            }
            Err(failure) => {
                self.blame = None;
                self.failure = Some(failure);
            }
        }
        true
    }

    /// Selects the line at `index`, or nothing with `None`; `false` when
    /// that is the selection already.
    pub fn select(&mut self, index: Option<usize>) -> bool {
        let clamped = match index {
            Some(index) if self.line(index).is_some() => Some(index),
            _ => None,
        };
        if clamped == self.selected {
            return false;
        }
        self.selected = clamped;
        self.notice = None;
        true
    }

    /// Moves the selection by `delta` lines, stopping at the ends; `false`
    /// when nothing moved.
    pub fn move_selection(&mut self, delta: i32) -> bool {
        let len = match self.blame.as_ref() {
            Some(blame) if !blame.lines.is_empty() => blame.lines.len(),
            _ => return false,
        };
        let current = match self.selected {
            Some(index) => index,
            None => return self.select(Some(0)),
        };
        let next = (current as i64 + i64::from(delta)).clamp(0, len as i64 - 1) as usize;
        self.select(Some(next))
    }

    /// Jumps to the first line of the next (`1`) or previous (`-1`) stretch
    /// of lines from a different commit; `false` when there is none.
    pub fn jump_block(&mut self, delta: i32) -> bool {
        let Some(blame) = &self.blame else {
            return false;
        };
        let current = match self.selected {
            Some(index) => index,
            None => return self.select(Some(0)),
        };
        let owners: Vec<Option<usize>> = blame.lines.iter().map(|line| line.commit).collect();
        let step = if delta >= 0 { 1_i64 } else { -1_i64 };
        let mut index = current as i64;
        loop {
            index += step;
            if index < 0 {
                break;
            }
            let next = index as usize;
            if next >= owners.len() {
                break;
            }
            if owners[next] != owners[current] {
                return self.select(Some(next));
            }
        }
        false
    }

    /// Forgets the blame on screen so the view asks for it again; the
    /// options and the commits ignored are the request's.
    fn rerun(&mut self, changed: bool) -> bool {
        if !changed {
            return false;
        }
        self.cancel();
        true
    }

    /// Leaves whitespace out of what counts as a change.
    pub fn set_ignore_whitespace(&mut self, on: bool) -> bool {
        let changed = self.ignore_whitespace != on;
        self.ignore_whitespace = on;
        self.rerun(changed)
    }

    /// Lets Git follow lines that moved or were copied from another file.
    pub fn set_detect_movement(&mut self, on: bool) -> bool {
        let changed = self.detect_movement != on;
        self.detect_movement = on;
        self.rerun(changed)
    }

    /// Adds the selected line's commit to the commits left out of the
    /// blame, or takes it out when it is already there.
    pub fn toggle_ignore_selected(&mut self) -> bool {
        let Some(commit) = self.selected_commit() else {
            return false;
        };
        let oid = commit.oid.clone();
        if let Some(at) = self.ignore.iter().position(|ignored| *ignored == oid) {
            self.ignore.remove(at);
        } else {
            self.ignore.push(oid);
        }
        self.cancel();
        true
    }

    /// Where "blame older" leads from the selected line; where it leads nowhere
    /// the page says so.
    pub fn older(&mut self) -> Older {
        let step = self.step();
        match &step {
            Older::Nothing => {
                self.notice = Some("No line is selected.".to_string());
            }
            Older::Root => {
                self.notice = Some("This is the root commit; nothing is older.".to_string());
            }
            Older::Previous { .. } | Older::Parent(_) => {}
        }
        step
    }

    fn step(&self) -> Older {
        let Some((line, commit)) = self.selected_line() else {
            return Older::Nothing;
        };
        if let Some((at, path)) = &line.previous {
            return Older::Previous {
                path: GitPath::from(path.clone()),
                at: at.clone(),
            };
        }
        match commit {
            Some(commit) if commit.boundary || line.boundary => Older::Root,
            Some(commit) => Older::Parent(commit.oid.clone()),
            None => Older::Root,
        }
    }

    /// Takes Git's parent of `oid` for [`Older::Parent`]: the file as it was
    /// at the parent is blamed, or the page says the commit is the root.
    /// `false` when the selection moved on or the step is not pending.
    pub fn apply_parent(
        &mut self,
        oid: &CommitHash,
        answer: Result<Option<CommitHash>, String>,
    ) -> bool {
        if self.step() != Older::Parent(oid.clone()) {
            return false;
        }
        match answer {
            Ok(Some(parent)) => {
                let path = self.subject.as_ref().map(|subject| subject.path.clone());
                if let Some(path) = path {
                    self.open(BlameSubject {
                        path,
                        at: Some(parent),
                    });
                }
            }
            Ok(None) => {
                self.notice = Some("This is the root commit; nothing is older.".to_string())
            }
            Err(failure) => self.notice = Some(failure),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject(path: &str, at: Option<&str>) -> BlameSubject {
        BlameSubject {
            path: GitPath::from(path.to_string()),
            at: at.map(|oid| CommitHash(oid.to_string())),
        }
    }

    fn commit(oid: &str, boundary: bool) -> BlameCommit {
        BlameCommit {
            oid: CommitHash(oid.to_string()),
            short: oid[..8].to_string(),
            subject: format!("commit {oid}"),
            author: "Ada".to_string(),
            author_email: "ada@example.invalid".to_string(),
            time: "2026-12-26T13:18:26+08:00".to_string(),
            boundary,
            lines: 2,
        }
    }

    fn line(number: u32, commit: Option<usize>, previous: Option<(&str, &str)>) -> BlameLine {
        BlameLine {
            number,
            text: format!("line {number}"),
            commit,
            boundary: false,
            previous: previous.map(|(oid, path)| (CommitHash(oid.to_string()), path.to_string())),
        }
    }

    fn blame() -> Blame {
        Blame {
            path: "src/a.rs".to_string(),
            lines: vec![
                line(1, Some(0), None),
                line(2, Some(0), None),
                line(3, Some(1), Some(("7777777777777777", "src/old.rs"))),
                line(4, Some(2), None),
            ],
            commits: vec![
                commit("1111111111111111", false),
                commit("2222222222222222", false),
                commit("3333333333333333", true),
            ],
        }
    }

    fn loaded() -> BlameState {
        let mut state = BlameState::default();
        state.open(subject("src/a.rs", None));
        let job = state.begin(Generation::first()).unwrap();
        assert!(state.apply(&job.request, Ok(blame())));
        state
    }

    #[test]
    fn a_title_names_the_file_and_the_commit_or_head() {
        assert_eq!(
            subject("src/a.rs", None).title(),
            "Blame of src/a.rs (HEAD)"
        );
        assert_eq!(
            subject("src/a.rs", Some("1234567890abcdef1111")).title(),
            "Blame of src/a.rs at 12345678"
        );
    }

    #[test]
    fn a_request_carries_the_options_and_the_same_one_is_left_alone() {
        let mut state = BlameState::default();
        assert!(state.begin(Generation::first()).is_none(), "closed");
        state.open(subject("src/a.rs", Some("abcdefabcdefabcdef12")));
        state.set_detect_movement(true);
        state
            .ignore
            .push(CommitHash("9999999999999999".to_string()));
        let job = state.begin(Generation::first()).unwrap();
        assert_eq!(job.request.generation, Generation::first());
        assert_eq!(job.request.sequence, 1);
        let call = job.request.call();
        assert_eq!(
            call.at,
            Some(CommitHash("abcdefabcdefabcdef12".to_string()))
        );
        assert!(call.detect_movement);
        assert!(!call.ignore_whitespace);
        assert_eq!(call.ignore, [CommitHash("9999999999999999".to_string())]);
        assert!(!job.cancel.load(Ordering::SeqCst));
        assert!(state.begin(Generation::first()).is_none());
        assert!(state.cancel());
        assert!(job.cancel.load(Ordering::SeqCst));
        assert!(!state.apply(&job.request, Ok(blame())));
        assert!(state.blame().is_none());
    }

    #[test]
    fn an_answer_becomes_lines_with_the_first_one_selected() {
        let state = loaded();
        assert_eq!(state.selected(), Some(0));
        assert_eq!(state.selected_line().map(|(line, _)| line.number), Some(1));
        assert_eq!(
            state.selected_commit().map(|commit| commit.oid.0.as_str()),
            Some("1111111111111111")
        );
        assert_eq!(state.commits().len(), 3);
        assert_eq!(state.line(3).map(|(line, _)| line.number), Some(4));
        assert!(state.line(4).is_none());
        assert!(state.failure().is_none());
    }

    #[test]
    fn a_failure_clears_the_lines_and_says_why() {
        let mut state = BlameState::default();
        state.open(subject("src/a.rs", None));
        let job = state.begin(Generation::first()).unwrap();
        assert!(state.apply(
            &job.request,
            Err("fatal: no such path 'src/a.rs' in HEAD".to_string())
        ));
        assert!(state.blame().is_none());
        assert_eq!(
            state.failure(),
            Some("fatal: no such path 'src/a.rs' in HEAD")
        );
        assert_eq!(state.selected(), None);
        assert_eq!(state.older(), Older::Nothing);
    }

    #[test]
    fn a_stale_answer_is_dropped() {
        let mut state = loaded();
        let landed = BlameRequest {
            generation: Generation::first(),
            sequence: 1,
            subject: subject("src/a.rs", None),
            ignore_whitespace: false,
            detect_movement: false,
            ignore: Vec::new(),
        };
        assert!(!state.apply(&landed, Ok(blame())), "already landed");
        state.open(subject("src/a.rs", Some("abcdefabcdefabcdef12")));
        let newer = state.begin(Generation::first()).unwrap();
        assert_ne!(newer.request.sequence, 1);
        assert!(!state.apply(&landed, Err("late".to_string())));
        assert!(state.apply(&newer.request, Ok(blame())));
    }

    #[test]
    fn selection_moves_and_jumps_between_commits() {
        let mut state = loaded();
        assert!(state.move_selection(2));
        assert_eq!(state.selected(), Some(2));
        assert!(state.jump_block(1));
        assert_eq!(
            state.selected(),
            Some(3),
            "the next stretch of another commit"
        );
        assert!(!state.jump_block(1), "past the last stretch");
        assert!(state.jump_block(-1));
        assert_eq!(state.selected(), Some(2));
        assert!(state.jump_block(-1));
        assert_eq!(
            state.selected(),
            Some(1),
            "the last line of the stretch before"
        );
        assert!(!state.jump_block(-1), "before the first stretch");
        assert!(state.move_selection(9));
        assert_eq!(state.selected(), Some(3));
        assert!(state.move_selection(-9));
        assert_eq!(state.selected(), Some(0));
        assert!(!state.select(Some(0)));
        assert!(state.select(Some(9)), "out of range selects nothing");
        assert_eq!(state.selected(), None);
        assert!(!state.select(None));
        assert!(state.move_selection(1));
        assert_eq!(state.selected(), Some(0), "from nothing, the first line");
        assert!(state.select_commit(1));
        assert_eq!(state.selected(), Some(2));
        assert!(!state.select_commit(9));
    }

    #[test]
    fn options_change_the_request_and_ignored_commits_follow_the_selection() {
        let mut state = loaded();
        assert!(state.set_ignore_whitespace(true));
        assert!(!state.set_ignore_whitespace(true));
        assert!(state.set_detect_movement(true));
        let job = state.begin(Generation::first()).unwrap();
        assert!(job.request.call().ignore_whitespace);
        assert!(job.request.call().detect_movement);
        assert!(state.apply(&job.request, Ok(blame())));
        assert!(state.toggle_ignore_selected());
        assert_eq!(
            state.ignored(),
            [CommitHash("1111111111111111".to_string())]
        );
        assert!(state.toggle_ignore_selected());
        assert!(state.ignored().is_empty());
        assert!(state.move_selection(2));
        assert!(state.toggle_ignore_selected());
        let job = state.begin(Generation::first()).unwrap();
        assert_eq!(
            job.request.call().ignore,
            [CommitHash("2222222222222222".to_string())]
        );
        assert!(state.apply(&job.request, Ok(blame())));
        state.select(None);
        assert!(!state.toggle_ignore_selected(), "nothing selected");
    }

    #[test]
    fn older_follows_the_previous_file_a_parent_or_stops_at_the_root() {
        let mut state = loaded();
        assert_eq!(
            state.older(),
            Older::Parent(CommitHash("1111111111111111".to_string()))
        );
        assert!(
            !state.apply_parent(&CommitHash("3333333333333333".to_string()), Ok(None)),
            "another commit"
        );
        assert!(state.apply_parent(
            &CommitHash("1111111111111111".to_string()),
            Ok(Some(CommitHash("abcdabcdabcdabcd12".to_string())))
        ));
        assert_eq!(
            state.subject(),
            Some(&subject("src/a.rs", Some("abcdabcdabcdabcd12")))
        );
        assert!(state.blame().is_none(), "the view asks again");
        assert!(state.can_go_back());
        assert_eq!(state.notice(), None);

        assert!(state.go_back());
        assert_eq!(state.subject(), Some(&subject("src/a.rs", None)));
        assert!(state.can_go_forward());
        let job = state.begin(Generation::first()).unwrap();
        assert!(state.apply(&job.request, Ok(blame())));
        assert!(state.ignored().is_empty(), "forgotten with the page");

        state.select(Some(2));
        assert_eq!(
            state.older(),
            Older::Previous {
                path: GitPath::from("src/old.rs".to_string()),
                at: CommitHash("7777777777777777".to_string()),
            }
        );
        state.select(Some(3));
        assert_eq!(state.older(), Older::Root);
        assert!(!state.apply_parent(&CommitHash("3333333333333333".to_string()), Ok(None)));
        state.select(Some(0));
        assert!(state.apply_parent(&CommitHash("1111111111111111".to_string()), Ok(None)));
        assert_eq!(
            state.notice(),
            Some("This is the root commit; nothing is older.")
        );
        assert!(state.apply_parent(
            &CommitHash("1111111111111111".to_string()),
            Err("fatal: bad revision".to_string())
        ));
        assert_eq!(state.notice(), Some("fatal: bad revision"));
        assert!(state.select(Some(1)));
        assert_eq!(state.notice(), None, "a new selection clears the notice");
    }

    #[test]
    fn the_trail_goes_back_and_forward_and_a_new_page_cuts_the_ahead() {
        let mut state = loaded();
        assert!(!state.go_back());
        state.open(subject("src/b.rs", None));
        state.open(subject("src/a.rs", Some("abcdabcdabcdabcd12")));
        assert_eq!(state.back.len(), 2);
        assert!(state.go_back());
        assert!(state.go_back());
        assert_eq!(state.subject(), Some(&subject("src/a.rs", None)));
        assert!(!state.go_back());
        assert!(state.go_forward());
        assert_eq!(state.subject(), Some(&subject("src/b.rs", None)));
        state.open(subject("src/c.rs", None));
        assert!(!state.can_go_forward());
        assert_eq!(state.back.len(), 2);
        state.close();
        assert!(state.subject().is_none());
        assert!(!state.can_go_back());
        assert!(state.begin(Generation::first()).is_none());
        state.open(subject("src/a.rs", None));
        assert!(state.back.is_empty(), "a closed page leaves no trail");
    }

    #[test]
    fn opening_the_same_page_again_keeps_the_trail_short() {
        let mut state = loaded();
        state.open(subject("src/a.rs", None));
        assert!(state.back.is_empty());
    }

    #[test]
    fn invalidating_forgets_the_lines_and_the_page_is_read_again() {
        let mut state = loaded();
        assert!(state.select(Some(2)));
        state.invalidate();
        assert!(state.blame().is_none());
        assert_eq!(state.failure(), None);
        assert_eq!(state.selected(), None);
        assert!(state.title().is_some(), "the subject stays");
        let job = state.begin(Generation::first()).unwrap();
        assert!(state.apply(&job.request, Ok(blame())));
        state.open(subject("src/b.rs", None));
        assert!(state.go_back());
        assert!(state.can_go_forward());
        state.invalidate();
        assert!(state.can_go_forward(), "the trail stays");
        assert!(
            state.begin(Generation::first()).is_some(),
            "the page is read again"
        );
    }
}
