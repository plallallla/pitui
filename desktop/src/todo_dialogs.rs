//! The model of the interactive rebase: the plan Git gave — the commits of a
//! branch after a base, oldest first — the steps as the user rearranges them
//! (which verb each gets, in what order), the subject lines for the steps Git
//! would open an editor for, what the review says will happen, and why the
//! Rebase button waits. The todo itself is written by `todo_ops::write_todo`,
//! so the order and the verbs are checked by the same rules Git will read them
//! by; this model only decides what the dialog shows and when it may ask.

use pitui_core::CommitHash;
use pitui_git::desktop::sync_ops::Autostash;
use pitui_git::desktop::todo_ops::{
    Base, CheckedGroup, InteractiveRebase, PlanRequest, RebaseOutcome, RebaseTodoReport, TodoCheck,
    TodoCommit, TodoPlan, TodoProblem, TodoStep, TodoVerb,
};

use crate::pick_dialogs::next_backup_name;
use crate::ref_actions::{RefOutcome, name_problem};
use crate::text_input::{Key, Outcome, TextInput};

/// An edit asked for from the history before the dialog opened — the quick
/// rewrites of the commit menu — applied to the steps once the plan is here;
/// the dialog then shows it among the rest, to be looked over before anything
/// runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TodoPreset {
    /// The plan as Git lists it.
    None,
    /// The chosen commits fold into the first of them — one commit alone
    /// into the one before it; `fixup` keeps that commit's message, a squash
    /// edits it.
    Squash { oids: Vec<CommitHash>, fixup: bool },
    /// One commit's subject is edited.
    Reword { oid: CommitHash },
    /// The chosen commits are dropped.
    Drop { oids: Vec<CommitHash> },
}

/// A step as the dialog lists it: the verb and the commit, in the order the
/// user put them.
pub type TodoRow = TodoStep;

/// Why the Rebase button waits; `None` when it can run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TodoBlock {
    /// Git has not listed the commits yet.
    Loading,
    /// The message editor is open; its subject is saved or dropped first.
    Editing,
    /// A reword or a squash has no subject yet: the index of the step.
    Message(usize),
    /// What `write_todo` refused.
    Problem(TodoProblem),
    /// The backup branch's name.
    BackupName(String),
}

/// What one key did in the message editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoEdit {
    Ignored,
    Changed,
    /// The subject was taken for its step; the editor closed.
    Saved,
    /// The editor closed; the step keeps what it had.
    Closed,
}

/// The switches under the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoOption {
    UpdateRefs,
    Autostash,
    Backup,
}

/// The dialog: a plan on its way or arrived, the steps in the user's order,
/// and the switches.
#[derive(Clone, Debug, PartialEq)]
pub struct TodoDraft {
    /// What to plan, as the dialog was opened with it.
    pub request: PlanRequest,
    /// The current branch, `None` while detached; what the title names.
    pub branch: Option<String>,
    /// The edit to apply once the plan is here.
    pub preset: TodoPreset,
    /// `None` until Git answered.
    pub plan: Option<Result<TodoPlan, String>>,
    /// Replay order as the user arranged it; empty until the plan is here.
    pub steps: Vec<TodoRow>,
    /// The selected step; a shift-click range ends at `range_end`.
    pub selected: Option<usize>,
    pub range_end: Option<usize>,
    /// Per step: the subject written for a reword or a squash, `None` until
    /// then; other steps never read theirs.
    pub subjects: Vec<Option<String>>,
    /// The step whose subject is being edited.
    pub editing: Option<usize>,
    /// The single-line editor for that subject; the commit's body is kept as
    /// it was, only the first line is edited here.
    pub message: TextInput,
    pub update_refs: bool,
    pub autostash: bool,
    pub backup: bool,
    pub backup_name: TextInput,
    /// Whether the review page is showing instead of the list.
    pub review: bool,
    /// Why Git refused the last answer, when it did.
    pub error: Option<String>,
}

impl TodoDraft {
    /// The dialog for `request`, opened from the current branch with
    /// `preset` to apply; `existing` names the branches that exist, so the
    /// backup's name is free.
    pub fn new(
        request: PlanRequest,
        branch: Option<String>,
        preset: TodoPreset,
        existing: &[String],
        tracked_changes: usize,
    ) -> Self {
        let mut draft = Self {
            request,
            branch,
            preset,
            plan: None,
            steps: Vec::new(),
            selected: None,
            range_end: None,
            subjects: Vec::new(),
            editing: None,
            message: TextInput::default(),
            update_refs: false,
            autostash: false,
            backup: true,
            backup_name: TextInput::default(),
            review: false,
            error: None,
        };
        draft
            .backup_name
            .set_text(&next_backup_name(draft.branch.as_deref(), existing));
        draft.autostash = tracked_changes > 0;
        draft
    }

    /// What the plan is for, as the loader keys its answer: the branch and
    /// the base. A draft whose request changed is another draft.
    pub fn request_key(&self) -> String {
        let base = match &self.request.base {
            Base::Upstream => "upstream".to_string(),
            Base::Commit(oid) => oid.0.clone(),
            Base::Root => "root".to_string(),
        };
        format!(
            "{} {base}",
            self.request.branch.as_deref().unwrap_or("HEAD")
        )
    }

    /// Takes Git's answer for the plan once; the steps start as Git lists
    /// them, every one a pick, and the preset is applied. `false` when the
    /// plan was already here.
    pub fn set_plan(&mut self, plan: Result<TodoPlan, String>) -> bool {
        if self.plan.is_some() {
            return false;
        }
        if let Ok(plan) = &plan {
            self.steps = plan
                .commits
                .iter()
                .map(|commit| TodoRow {
                    verb: TodoVerb::Pick,
                    oid: commit.oid.clone(),
                })
                .collect();
            self.subjects = vec![None; self.steps.len()];
            self.selected = (!self.steps.is_empty()).then_some(0);
            if let Err(sentence) = self.apply_preset() {
                self.error = Some(sentence);
            }
        }
        self.plan = Some(plan);
        true
    }

    /// The plan, when it came.
    pub fn plan(&self) -> Option<&TodoPlan> {
        self.plan.as_ref()?.as_ref().ok()
    }

    /// The commit of a step, by the plan.
    pub fn commit(&self, index: usize) -> Option<&TodoCommit> {
        let oid = &self.steps.get(index)?.oid;
        self.plan()?
            .commits
            .iter()
            .find(|commit| &commit.oid == oid)
    }

    /// The steps selected: the selected one, or the range from it to
    /// `range_end`.
    pub fn selected_rows(&self) -> Vec<usize> {
        let Some(selected) = self.selected else {
            return Vec::new();
        };
        let end = self.range_end.unwrap_or(selected);
        (selected.min(end)..=selected.max(end)).collect()
    }

    /// Selects a step; with `extend`, the range grows to it from the selected
    /// step, as a shift-click does.
    pub fn select(&mut self, index: Option<usize>, extend: bool) -> bool {
        let index = index.filter(|index| *index < self.steps.len());
        if extend {
            if self.selected.is_none() {
                self.selected = index;
            }
            if self.range_end == index && self.selected.is_some() {
                return false;
            }
            self.range_end = index;
            return true;
        }
        if self.selected == index && self.range_end.is_none() {
            return false;
        }
        self.selected = index;
        self.range_end = None;
        true
    }

    /// Moves the selection up or down by one step; a range is left behind.
    pub fn move_selection(&mut self, delta: i32) -> bool {
        let Some(selected) = self.selected else {
            return false;
        };
        let target = selected as i32 + delta;
        if target < 0 || target as usize >= self.steps.len() {
            return false;
        }
        self.selected = Some(target as usize);
        self.range_end = None;
        true
    }

    /// Moves the selected steps — one, or a range as a block — `delta`
    /// places up or down in the replay order; `false` when the block would
    /// pass either end, with nothing selected, or by nothing. The selection
    /// follows.
    pub fn move_selection_by(&mut self, delta: i32) -> bool {
        let rows = self.selected_rows();
        if rows.is_empty() || delta == 0 {
            return false;
        }
        let first = rows[0] as i32 + delta;
        let last = rows[rows.len() - 1] as i32 + delta;
        if first < 0 || last >= self.steps.len() as i32 {
            return false;
        }
        let block: Vec<TodoRow> = rows
            .iter()
            .map(|&index| self.steps[index].clone())
            .collect();
        let remaining: Vec<TodoRow> = self
            .steps
            .iter()
            .enumerate()
            .filter(|(index, _)| !rows.contains(index))
            .map(|(_, row)| row.clone())
            .collect();
        let at = (rows[0] as i32 + delta) as usize;
        let mut steps = remaining;
        steps.splice(at..at, block);
        self.steps = steps;
        self.selected = Some(at);
        self.range_end = Some(at + rows.len() - 1);
        true
    }

    /// Drags the step at `from` so that it stands at `to`: before the step
    /// there, or at the end when `to` is the length. `false` when that is
    /// where it already is.
    pub fn move_step(&mut self, from: usize, to: usize) -> bool {
        if from >= self.steps.len() || to > self.steps.len() {
            return false;
        }
        let lands = if to > from { to - 1 } else { to };
        if lands == from {
            return false;
        }
        let row = self.steps.remove(from);
        self.steps.insert(lands, row);
        self.selected = Some(lands);
        self.range_end = None;
        true
    }

    /// Gives the selected steps `verb`. A range given a folding verb keeps
    /// its first step as it was and folds the rest into it, which is what
    /// selecting commits to squash means.
    pub fn set_verb(&mut self, verb: TodoVerb) -> bool {
        let rows = self.selected_rows();
        if rows.is_empty() {
            return false;
        }
        let mut changed = false;
        for (position, &index) in rows.iter().enumerate() {
            if verb.folds() && position == 0 && rows.len() > 1 {
                continue;
            }
            if self.steps[index].verb != verb {
                self.steps[index].verb = verb;
                changed = true;
            }
            if !verb.asks_message() {
                self.subjects[index] = None;
            }
        }
        changed
    }

    /// Opens the subject editor for a reword or a squash step, with the
    /// subject it has now — the one written before, or the commit's own.
    pub fn begin_message(&mut self, index: usize) -> bool {
        let Some(step) = self.steps.get(index) else {
            return false;
        };
        if !step.verb.asks_message() {
            return false;
        }
        let text = self.subjects[index].clone().unwrap_or_else(|| {
            self.commit(index)
                .map(|commit| commit.subject.clone())
                .unwrap_or_default()
        });
        self.message.set_text(&text);
        self.editing = Some(index);
        true
    }

    /// A key in the subject editor: Enter takes it for its step, Escape
    /// closes the editor with the step keeping what it had.
    pub fn message_key(&mut self, key: Key) -> TodoEdit {
        if self.editing.is_none() {
            return TodoEdit::Ignored;
        }
        let escape = key == Key::Escape;
        match self.message.key(key) {
            Outcome::Ignored => TodoEdit::Ignored,
            Outcome::Submitted { .. } | Outcome::Escape => {
                let index = self.editing.take().expect("open as read above");
                if self.message.text().trim().is_empty() {
                    self.subjects[index] = None;
                    return if escape {
                        TodoEdit::Closed
                    } else {
                        TodoEdit::Saved
                    };
                }
                if escape {
                    TodoEdit::Closed
                } else {
                    self.subjects[index] = Some(self.message.text().trim().to_string());
                    TodoEdit::Saved
                }
            }
            Outcome::Changed | Outcome::Copied(_) => TodoEdit::Changed,
        }
    }

    /// Closes the subject editor taking the text as it stands.
    pub fn save_message(&mut self) -> bool {
        let Some(index) = self.editing.take() else {
            return false;
        };
        let text = self.message.text().trim().to_string();
        self.subjects[index] = (!text.is_empty()).then_some(text);
        true
    }

    /// Flips a switch; `false` for the backup when there is nothing to back
    /// up (no branch, nothing committed).
    pub fn toggle(&mut self, option: TodoOption) -> bool {
        match option {
            TodoOption::UpdateRefs => {
                self.update_refs = !self.update_refs;
            }
            TodoOption::Autostash => {
                self.autostash = !self.autostash;
            }
            TodoOption::Backup => {
                if self.plan().is_none_or(|plan| plan.tip.0.is_empty()) {
                    return false;
                }
                self.backup = !self.backup;
            }
        }
        true
    }

    /// The title: what is rebased onto what, or from where.
    pub fn title(&self) -> String {
        let branch = self.branch.as_deref().unwrap_or("HEAD");
        match self.plan() {
            Some(plan) if plan.base.is_none() => {
                format!("Rebase {branch} from the root commit")
            }
            Some(plan) => format!("Rebase {branch} onto {}", plan.onto_name),
            None => format!("Rebase {branch}"),
        }
    }

    /// How many steps stand as the dialog lists them, and how many of the
    /// commits were published, as the line over the list says.
    pub fn headline(&self) -> String {
        let Some(plan) = self.plan() else {
            return "Reading the commits\u{2026}".to_string();
        };
        let count = plan.commits.len();
        let mut text = match count {
            0 => "No commit to replay".to_string(),
            1 => "1 commit, oldest first".to_string(),
            count => format!("{count} commits, oldest first"),
        };
        let published = self.published_count();
        if published > 0 {
            text.push_str(&format!(" \u{b7} {published} published"));
        }
        text
    }

    /// The commits among the steps that a remote already has: rewriting them
    /// is what a force push is for, so the dialog asks first.
    pub fn published_count(&self) -> usize {
        self.steps
            .iter()
            .filter(|step| step.verb != TodoVerb::Drop)
            .filter_map(|step| {
                self.plan()?
                    .commits
                    .iter()
                    .find(|commit| commit.oid == step.oid)
            })
            .filter(|commit| commit.published)
            .count()
    }

    /// How many commits the steps make: drops gone, a squash or a fixup
    /// folded into the step above it.
    pub fn effective_count(&self) -> usize {
        let mut count = 0;
        let mut open = false;
        for step in &self.steps {
            match step.verb {
                TodoVerb::Drop => {}
                verb if verb.folds() && open => {}
                _ => {
                    count += 1;
                    open = true;
                }
            }
        }
        count
    }

    /// The dropped steps.
    pub fn dropped(&self) -> Vec<usize> {
        self.steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.verb == TodoVerb::Drop)
            .map(|(index, _)| index)
            .collect()
    }

    /// The branches `--update-refs` would move, as the plan listed them;
    /// shown only while the switch is on.
    pub fn dependents(&self) -> &[String] {
        self.plan().map_or(&[], |plan| plan.dependents.as_slice())
    }

    /// The lines of the review page: what the order does to the count, what
    /// is published, what is dropped, which branches move, what happens to
    /// the working tree and where the commits before are kept.
    pub fn review_lines(&self) -> Vec<String> {
        let Some(plan) = self.plan() else {
            return Vec::new();
        };
        let before = plan.commits.len();
        let after = self.effective_count();
        let mut lines = Vec::new();
        lines.push(match (before, after) {
            (before, after) if before == after => format!("{before} commits replayed"),
            (before, after) => format!("{before} commits become {after}"),
        });
        let dropped = self.dropped().len();
        if dropped > 0 {
            lines.push(format!(
                "{dropped} commit{} dropped",
                if dropped == 1 { "" } else { "s" }
            ));
        }
        let published = self.published_count();
        if published > 0 {
            lines.push(format!(
                "{published} published: {branch} will need a force push",
                branch = self.branch.as_deref().unwrap_or("HEAD")
            ));
        }
        if self.update_refs && !plan.dependents.is_empty() {
            lines.push(format!("Also moves {}", plan.dependents.join(", ")));
        }
        if self.autostash {
            lines.push("Local changes are stashed before and put back after".to_string());
        }
        if self.backup {
            lines.push(format!(
                "The commits before are kept on {} (committed history only)",
                self.backup_name.text()
            ));
        }
        lines
    }

    /// The subjects as the steps name them: the one written for a reword or
    /// a squash, else the commit's own.
    pub fn subjects(&self) -> Vec<String> {
        self.steps
            .iter()
            .enumerate()
            .map(|(index, _)| {
                self.subjects[index].clone().unwrap_or_else(|| {
                    self.commit(index)
                        .map(|commit| commit.subject.clone())
                        .unwrap_or_default()
                })
            })
            .collect()
    }

    /// The messages Git's editor helper serves, one per reword or squash
    /// step in replay order: the subject written over the body the commit
    /// had, since only the first line is edited here.
    pub fn messages(&self) -> Vec<String> {
        self.steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                if !step.verb.asks_message() {
                    return String::new();
                }
                let commit = self.commit(index);
                let subject = self.subjects[index].clone().unwrap_or_else(|| {
                    commit
                        .map(|commit| commit.subject.clone())
                        .unwrap_or_default()
                });
                match commit
                    .map(|commit| commit.body.trim())
                    .filter(|body| !body.is_empty())
                {
                    Some(body) => format!("{subject}\n\n{body}\n"),
                    None => format!("{subject}\n"),
                }
            })
            .collect()
    }

    /// Why the Rebase button waits; `None` when it can run.
    pub fn blocked(&self) -> Option<TodoBlock> {
        match &self.plan {
            None => return Some(TodoBlock::Loading),
            Some(Err(_)) => {
                return Some(TodoBlock::Problem(TodoProblem::Empty));
            }
            Some(Ok(_)) => {}
        }
        if self.editing.is_some() {
            return Some(TodoBlock::Editing);
        }
        if let Err(problem) = self.write_todo() {
            return Some(TodoBlock::Problem(problem));
        }
        if let Some(index) = self.unwritten_subject() {
            return Some(TodoBlock::Message(index));
        }
        if self.backup
            && let Some(problem) = name_problem(self.backup_name.text())
        {
            return Some(TodoBlock::BackupName(problem));
        }
        None
    }

    /// The first step that asks for a subject and has none written.
    pub fn unwritten_subject(&self) -> Option<usize> {
        (0..self.steps.len())
            .find(|&index| self.steps[index].verb.asks_message() && self.subjects[index].is_none())
    }

    /// The sentence naming the step `index` that waits for its subject.
    pub fn wants_subject_line(&self, index: usize) -> String {
        let short = self
            .commit(index)
            .map(|commit| commit.short.as_str())
            .unwrap_or("");
        let verb = self.steps[index].verb.label().to_lowercase();
        format!(
            "Step {} ({short}) is a {verb} and has no subject yet.",
            index + 1
        )
    }

    /// The todo as Git will read it, or what is wrong with it.
    pub fn write_todo(&self) -> Result<String, TodoProblem> {
        pitui_git::desktop::todo_ops::write_todo(&self.steps, &self.subjects(), &self.messages())
    }

    /// Whether the rebase asks before it runs: published commits are
    /// rewritten, which a force push has to carry.
    pub fn asks(&self) -> bool {
        self.published_count() > 0
    }

    /// The job for Git, or the sentence under the fields.
    pub fn job(&self) -> Result<InteractiveRebase, String> {
        let plan = match &self.plan {
            Some(Ok(plan)) => plan.clone(),
            Some(Err(sentence)) => return Err(sentence.clone()),
            None => return Err("The commits are still being read.".to_string()),
        };
        if self.editing.is_some() {
            return Err(
                "The subject is still being edited; save it or close the editor.".to_string(),
            );
        }
        if let Some(index) = self.unwritten_subject() {
            return Err(self.wants_subject_line(index));
        }
        self.write_todo().map_err(|problem| problem.to_string())?;
        Ok(InteractiveRebase {
            plan,
            onto: None,
            steps: self.steps.clone(),
            messages: self.messages(),
            update_refs: self.update_refs,
            autostash: self.autostash,
            backup: self
                .backup
                .then(|| self.backup_name.text().trim().to_string()),
        })
    }

    /// Remembers why Git refused, or clears it.
    pub fn set_error(&mut self, error: Option<String>) {
        self.error = error;
    }
}

impl TodoPreset {
    /// Applies the edit to the steps as Git listed them; `Err` says which
    /// commit is not among them, when the range moved since the menu was
    /// opened.
    pub fn apply(&self, steps: &mut [TodoRow]) -> Result<(), String> {
        fn position(steps: &[TodoRow], oid: &CommitHash) -> Result<usize, String> {
            steps
                .iter()
                .position(|step| &step.oid == oid)
                .ok_or_else(|| format!("{} is not among these commits", oid.short()))
        }
        let fold = |fixup: &bool| {
            if *fixup {
                TodoVerb::Fixup
            } else {
                TodoVerb::Squash
            }
        };
        match self {
            TodoPreset::None => {}
            TodoPreset::Squash { oids, fixup } => {
                // The commits are oldest first, as the history picks them; the
                // first keeps the message and each next one folds into it, so
                // they have to follow each other in the replay order.
                let first = position(steps, &oids[0])?;
                if oids.len() == 1 {
                    // One commit folds into the one before it, which the base
                    // keeps in range.
                    steps[first].verb = fold(fixup);
                    return Ok(());
                }
                for (offset, oid) in oids.iter().enumerate().skip(1) {
                    let at = position(steps, oid)?;
                    if at != first + offset {
                        return Err(
                            "Only commits next to each other can be squashed; move them together \
                             first."
                                .to_string(),
                        );
                    }
                    steps[at].verb = fold(fixup);
                }
            }
            TodoPreset::Reword { oid } => {
                let at = position(steps, oid)?;
                steps[at].verb = TodoVerb::Reword;
            }
            TodoPreset::Drop { oids } => {
                for oid in oids {
                    steps[position(steps, oid)?].verb = TodoVerb::Drop;
                }
            }
        }
        Ok(())
    }
}

impl TodoDraft {
    /// The preset over the steps as they stand.
    fn apply_preset(&mut self) -> Result<(), String> {
        self.preset.apply(&mut self.steps)
    }
}

/// What the rebase did, as the status bar says it; `check` is what
/// [`todo_ops::check`] read of the result when the rebase finished, and the
/// differences it found are said, not hidden.
pub fn todo_outcome(
    report: &RebaseTodoReport,
    branch: Option<&str>,
    check: Option<Result<&TodoCheck, &str>>,
) -> RefOutcome {
    let branch = branch.unwrap_or("HEAD");
    match &report.outcome {
        RebaseOutcome::Finished { rebuilt } => {
            let mut message = format!(
                "Rebased {branch}: {rebuilt} commit{} rebuilt ({} \u{2192} {}).",
                if *rebuilt == 1 { "" } else { "s" },
                report.from.short(),
                report.to.short()
            );
            if let Some(backup) = &report.backup {
                message.push_str(&format!(
                    " The commits before are kept on {backup}, which holds committed history only."
                ));
            }
            let mut warning = None;
            match report.autostash {
                Autostash::NotNeeded => {}
                Autostash::Applied => {
                    message.push_str(" The stashed changes are back in the working tree.");
                }
                Autostash::Conflict => {
                    warning = Some(
                        "The stashed changes could not be put back; the entry stays in the stash \
                         list."
                            .to_string(),
                    );
                }
                Autostash::Kept => message.push_str(
                    " Git keeps the stashed changes until the rebase is finished or aborted.",
                ),
            }
            if let Some(result) = check {
                let check = match result {
                    Ok(check) => check,
                    Err(sentence) => {
                        warning = Some(match warning {
                            Some(earlier) => format!(
                                "{earlier} The result could not be compared with the plan: \
                                 {sentence}"
                            ),
                            None => format!(
                                "The result could not be compared with the plan: {sentence}"
                            ),
                        });
                        return RefOutcome {
                            message,
                            warning,
                            deleted: None,
                        };
                    }
                };
                let differs: Vec<String> = check.groups.iter().filter_map(differing).collect();
                if !differs.is_empty() {
                    message.push_str(&format!(
                        " The trees of {} differ from their originals, as a reorder or a drop \
                         makes them: {}.",
                        if differs.len() == 1 {
                            "1 commit".to_string()
                        } else {
                            format!("{} commits", differs.len())
                        },
                        differs.join(", ")
                    ));
                }
                if !check.count_matches {
                    warning = Some(match warning {
                        Some(earlier) => format!(
                            "{earlier} Git made a different number of commits than the plan \
                             said; look at the history before pushing."
                        ),
                        None => "Git made a different number of commits than the plan said; look \
                                 at the history before pushing."
                            .to_string(),
                    });
                }
                let moved: Vec<String> = check
                    .dependents
                    .iter()
                    .filter_map(|dependent| match (&dependent.from, &dependent.to) {
                        (Some(from), Some(to)) if from != to => Some(format!(
                            "{} ({} \u{2192} {})",
                            dependent.name,
                            from.short(),
                            to.short()
                        )),
                        _ => None,
                    })
                    .collect();
                if !moved.is_empty() {
                    message.push_str(&format!(" Also moved {}.", moved.join(", ")));
                }
            }
            RefOutcome {
                message,
                warning,
                deleted: None,
            }
        }
        RebaseOutcome::Stopped {
            at,
            step,
            remaining,
            conflicts,
        } => {
            let total = step.saturating_add(*remaining).saturating_sub(1);
            let mut message = format!(
                "The rebase stopped at {} \u{2014} step {step} of {total}, {remaining} still \
                 queued after it.",
                at.short()
            );
            if conflicts.is_empty() {
                message.push_str(
                    " Make the changes the Edit asked for, then Continue from the operation \
                     strip.",
                );
            } else {
                message.push_str(&format!(
                    " Conflicts in {} \u{2014} resolve them from the operation strip, then \
                     Continue.",
                    conflicts.join(", ")
                ));
            }
            let mut said = crate::pick_dialogs::said_lines(std::slice::from_ref(&report.said));
            if matches!(report.autostash, Autostash::Kept) {
                said = Some(match said {
                    Some(lines) => format!(
                        "{lines} Git keeps the stashed changes until the rebase is finished or \
                         aborted."
                    ),
                    None => "Git keeps the stashed changes until the rebase is finished or \
                             aborted."
                        .to_string(),
                });
            }
            RefOutcome {
                message,
                warning: said,
                deleted: None,
            }
        }
    }
}

/// The commit of a checked group whose tree is not its original's, as
/// `<short> (<n> paths)`.
fn differing(group: &CheckedGroup) -> Option<String> {
    let actual = group.actual.as_ref()?;
    (!actual.same_tree_as_first).then(|| {
        format!(
            "{} ({} path{})",
            actual.short,
            actual.differing_paths.len(),
            if actual.differing_paths.len() == 1 {
                ""
            } else {
                "s"
            }
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(char: char) -> CommitHash {
        CommitHash(char.to_string().repeat(40))
    }

    fn commit(char: char, subject: &str, published: bool) -> TodoCommit {
        TodoCommit {
            oid: oid(char),
            short: char.to_string(),
            subject: subject.to_string(),
            body: String::new(),
            published,
            refs: Vec::new(),
        }
    }

    /// The steps by the first character of each commit's short id.
    fn shorts(draft: &TodoDraft) -> Vec<char> {
        let plan = draft
            .plan
            .as_ref()
            .and_then(|plan| plan.as_ref().ok())
            .expect("plan");
        draft
            .steps
            .iter()
            .map(|step| {
                plan.commits
                    .iter()
                    .find(|commit| commit.oid == step.oid)
                    .and_then(|commit| commit.short.chars().next())
                    .unwrap_or('?')
            })
            .collect()
    }

    fn plan(commits: Vec<TodoCommit>) -> TodoPlan {
        TodoPlan {
            branch: Some("main".to_string()),
            base: Some(oid('0')),
            onto: Some(oid('0')),
            onto_name: "origin/main".to_string(),
            tip: commits
                .last()
                .map(|commit| commit.oid.clone())
                .unwrap_or(oid('0')),
            commits,
            dependents: Vec::new(),
        }
    }

    fn draft(commits: Vec<TodoCommit>) -> TodoDraft {
        let mut draft = TodoDraft::new(
            PlanRequest {
                branch: Some("main".to_string()),
                base: Base::Upstream,
            },
            Some("main".to_string()),
            TodoPreset::None,
            &["main".to_string()],
            0,
        );
        assert_eq!(draft.title(), "Rebase main");
        assert!(draft.set_plan(Ok(plan(commits))));
        draft
    }

    #[test]
    fn the_plan_comes_once_and_starts_as_git_listed_it() {
        let mut draft = draft(vec![
            commit('a', "Add a", false),
            commit('b', "Add b", true),
        ]);
        assert_eq!(draft.title(), "Rebase main onto origin/main");
        assert_eq!(draft.request_key(), "main upstream");
        assert!(!draft.set_plan(Err("late".to_string())), "only once");
        let verbs: Vec<TodoVerb> = draft.steps.iter().map(|step| step.verb).collect();
        assert_eq!(verbs, [TodoVerb::Pick, TodoVerb::Pick]);
        assert_eq!(draft.selected, Some(0));
        assert_eq!(
            draft.headline(),
            "2 commits, oldest first \u{b7} 1 published"
        );
        assert_eq!(draft.effective_count(), 2);
        assert_eq!(draft.blocked(), None);
        assert!(
            draft.asks(),
            "a published commit is replayed: the remote needs a force push"
        );
    }

    #[test]
    fn a_range_moves_as_a_block_and_a_squash_folds_into_its_first() {
        let mut draft = draft(('a'..='e').map(|c| commit(c, "x", false)).collect());
        assert!(draft.select(Some(1), false));
        assert!(draft.select(Some(2), true));
        assert_eq!(draft.selected_rows(), [1, 2]);
        assert!(draft.move_selection_by(2), "c and d below e");
        let order: Vec<char> = shorts(&draft);
        assert_eq!(order, ['a', 'd', 'e', 'b', 'c']);
        assert_eq!(draft.selected_rows(), [3, 4], "the selection followed");
        assert!(!draft.move_selection_by(1), "the end of the list");
        assert!(
            !draft.move_selection_by(-10),
            "the block would pass the start"
        );

        assert!(draft.set_verb(TodoVerb::Squash));
        assert_eq!(
            draft.steps[3].verb,
            TodoVerb::Pick,
            "the first keeps its message"
        );
        assert_eq!(draft.steps[4].verb, TodoVerb::Squash);
        assert_eq!(draft.effective_count(), 4);
        assert!(matches!(draft.blocked(), Some(TodoBlock::Message(4))));
        assert!(draft.begin_message(4));
        assert_eq!(draft.message.text(), "x", "the commit's own subject");
        assert_eq!(draft.message_key(Key::Char('!')), TodoEdit::Changed);
        assert_eq!(draft.message_key(Key::Enter), TodoEdit::Saved);
        assert_eq!(draft.subjects[4].as_deref(), Some("x!"));
        assert_eq!(draft.blocked(), None);
        assert_eq!(
            draft.review_lines(),
            [
                "5 commits become 4",
                "The commits before are kept on backup/main-1 (committed history only)"
            ]
        );

        assert!(!draft.begin_message(0), "a pick edits no message");
        draft.set_verb(TodoVerb::Fixup);
        assert_eq!(draft.steps[3].verb, TodoVerb::Pick);
        assert_eq!(draft.steps[4].verb, TodoVerb::Fixup);
        assert_eq!(draft.subjects[4], None, "a fixup needs no message");
    }

    #[test]
    fn a_drag_lands_before_its_target_and_the_first_folding_step_waits() {
        let mut draft = draft(('a'..='e').map(|c| commit(c, "x", false)).collect());
        assert!(draft.move_step(3, 1));
        let order: Vec<char> = shorts(&draft);
        assert_eq!(order, ['a', 'd', 'b', 'c', 'e']);
        assert!(
            !draft.move_step(1, 1) && !draft.move_step(1, 2),
            "already there"
        );
        assert!(!draft.move_step(9, 0), "outside");
        assert!(draft.move_step(1, 5));
        let order: Vec<char> = shorts(&draft);
        assert_eq!(order, ['a', 'b', 'c', 'e', 'd']);

        assert!(draft.select(Some(0), false));
        assert!(draft.set_verb(TodoVerb::Squash));
        assert!(
            matches!(draft.blocked(), Some(TodoBlock::Problem(_))),
            "a squash first has nothing to fold into"
        );
        assert!(draft.set_verb(TodoVerb::Pick), "a pick again");
        assert_eq!(draft.blocked(), None);
        assert!(draft.toggle(TodoOption::Backup));
        assert!(draft.toggle(TodoOption::Backup));
        draft.backup_name.set_text("bad name");
        assert_eq!(
            draft.blocked(),
            Some(TodoBlock::BackupName(
                "A name cannot contain ' '.".to_string()
            ))
        );
    }

    #[test]
    fn a_preset_edits_the_steps_once_the_plan_is_here() {
        let commits = ('a'..='e').map(|c| commit(c, "x", false)).collect();
        let mut draft = TodoDraft::new(
            PlanRequest {
                branch: Some("main".to_string()),
                base: Base::Commit(oid('0')),
            },
            Some("main".to_string()),
            TodoPreset::Squash {
                oids: vec![oid('c'), oid('d')],
                fixup: false,
            },
            &[],
            3,
        );
        assert!(draft.autostash, "local changes are stashed by default");
        assert!(matches!(draft.blocked(), Some(TodoBlock::Loading)));
        assert_eq!(draft.title(), "Rebase main");
        assert!(draft.set_plan(Ok(plan(commits))));
        assert_eq!(draft.steps[2].verb, TodoVerb::Pick);
        assert_eq!(draft.steps[3].verb, TodoVerb::Squash);
        assert!(
            draft
                .review_lines()
                .iter()
                .any(|line| line.contains("stashed"))
        );

        let mut apart = TodoDraft::new(
            PlanRequest {
                branch: None,
                base: Base::Root,
            },
            None,
            TodoPreset::Squash {
                oids: vec![oid('a'), oid('d')],
                fixup: true,
            },
            &[],
            0,
        );
        assert_eq!(apart.request_key(), "HEAD root");
        let mut root = plan(('a'..='e').map(|c| commit(c, "x", false)).collect());
        root.base = None;
        root.onto = None;
        root.onto_name = String::new();
        assert!(apart.set_plan(Ok(root)));
        assert_eq!(
            apart.error.as_deref(),
            Some("Only commits next to each other can be squashed; move them together first.")
        );
        assert_eq!(apart.title(), "Rebase HEAD from the root commit");

        let mut moved = TodoDraft::new(
            PlanRequest {
                branch: Some("main".to_string()),
                base: Base::Upstream,
            },
            Some("main".to_string()),
            TodoPreset::Reword { oid: oid('z') },
            &[],
            0,
        );
        assert!(moved.set_plan(Ok(plan(
            ('a'..='e').map(|c| commit(c, "x", false)).collect()
        ))));
        assert_eq!(
            moved.error.as_deref(),
            Some("zzzzzzzz is not among these commits")
        );
    }

    #[test]
    fn the_message_keeps_the_body_and_the_published_asks() {
        let mut with_body = commit('a', "Add a", true);
        with_body.body = "Longer story.\n".to_string();
        let mut draft = draft(vec![with_body, commit('b', "Add b", false)]);
        assert_eq!(draft.selected, Some(0));
        assert!(draft.set_verb(TodoVerb::Reword));
        assert!(draft.begin_message(0));
        draft.message.set_text("Add the engine");
        assert_eq!(draft.message_key(Key::Enter), TodoEdit::Saved);
        assert_eq!(draft.messages(), ["Add the engine\n\nLonger story.\n", ""]);
        assert_eq!(draft.subjects(), ["Add the engine", "Add b"]);
        assert!(draft.asks(), "a published commit is rewritten");
        assert_eq!(
            draft.review_lines(),
            [
                "2 commits replayed",
                "1 published: main will need a force push",
                "The commits before are kept on backup/main-1 (committed history only)",
            ]
        );
        let job = draft.job().expect("a job");
        assert_eq!(job.messages, ["Add the engine\n\nLonger story.\n", ""]);
        assert_eq!(job.backup.as_deref(), Some("backup/main-1"));
        assert!(!job.update_refs && !job.autostash);

        assert!(draft.begin_message(0));
        draft.message.set_text("Discard me");
        assert_eq!(draft.message_key(Key::Escape), TodoEdit::Closed);
        assert_eq!(draft.subjects[0].as_deref(), Some("Add the engine"));
        assert!(draft.begin_message(0));
        draft.message.set_text("   ");
        assert_eq!(draft.message_key(Key::Enter), TodoEdit::Saved);
        assert!(
            matches!(draft.blocked(), Some(TodoBlock::Message(0))),
            "an empty subject is no subject"
        );
    }

    #[test]
    fn drops_leave_the_count_and_nothing_dropped_waits() {
        let mut draft = draft(('a'..='e').map(|c| commit(c, "x", false)).collect());
        assert!(draft.select(Some(4), false));
        assert!(draft.set_verb(TodoVerb::Drop));
        assert_eq!(draft.effective_count(), 4);
        assert_eq!(draft.dropped(), [4]);
        assert!(draft.select(Some(3), false));
        assert!(draft.set_verb(TodoVerb::Drop));
        assert!(draft.select(Some(2), false));
        assert!(draft.set_verb(TodoVerb::Drop));
        assert!(draft.select(Some(1), false));
        assert!(draft.set_verb(TodoVerb::Drop));
        assert!(draft.select(Some(0), false));
        assert!(draft.set_verb(TodoVerb::Drop));
        assert!(matches!(
            draft.blocked(),
            Some(TodoBlock::Problem(TodoProblem::AllDropped))
        ));
        assert_eq!(
            draft.job().unwrap_err(),
            TodoProblem::AllDropped.to_string()
        );
    }
}
