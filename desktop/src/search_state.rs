//! Commit search as plain data: the form, the request in flight, the hits.
//!
//! Nothing here draws, runs Git or reads a clock. [`SearchState`] owns the five
//! fields and the result list; the view draws them, hands keystrokes to
//! [`SearchState::field_key`] and routes the request [`SearchState::begin_search`]
//! hands out through `git_io`, the way the history pane routes a page or a
//! patch. An answer is applied only while it is the request still in flight:
//! the search the user stopped, or one begun before a repository switch, is
//! dropped, so a slow search never overwrites a newer one.
//!
//! The text the user typed is never anything but text. [`SearchTerms::to_git_query`]
//! fills the query `pitui_git` checks itself, and the refusal of an object id
//! that is not a hex prefix happens here as well, so the form can say which
//! field is wrong before Git is asked anything.

use pitui_git::desktop::search::{MIN_OID_PREFIX, SearchHit, SearchOutcome, SearchQuery};

use crate::state::Generation;
use crate::text_input::{Key, Outcome, TextInput};

/// How many hits one search asks for; the list says when Git had more.
pub const SEARCH_LIMIT: usize = 200;

/// How many past searches the Recent menu lists.
const RECENT_LIMIT: usize = 10;

/// The five text fields of the form, in tab order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SearchField {
    #[default]
    Message,
    Author,
    Sha,
    Path,
    Diff,
}

impl SearchField {
    /// The fields in tab order.
    pub const ALL: [SearchField; 5] = [
        SearchField::Message,
        SearchField::Author,
        SearchField::Sha,
        SearchField::Path,
        SearchField::Diff,
    ];

    /// The placeholder the field shows while empty.
    pub fn placeholder(self) -> &'static str {
        match self {
            SearchField::Message => "Message",
            SearchField::Author => "Author",
            SearchField::Sha => "SHA",
            SearchField::Path => "Path",
            SearchField::Diff => "Diff",
        }
    }

    /// The field Tab moves to, wrapping round; shift-tab walks the other way.
    pub fn step(self, backward: bool) -> SearchField {
        let all = Self::ALL;
        let at = all.iter().position(|field| *field == self).unwrap_or(0) as i64;
        let turn = if backward { -1 } else { 1 };
        all[(at + turn).rem_euclid(all.len() as i64) as usize]
    }
}

/// The form: one field per [`SearchField`] and the scope the search walks.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SearchForm {
    pub message: TextInput,
    pub author: TextInput,
    pub sha: TextInput,
    pub path: TextInput,
    pub diff: TextInput,
    /// `false` searches the history of HEAD only; `true` every branch.
    pub all_branches: bool,
}

impl SearchForm {
    pub fn input(&self, field: SearchField) -> &TextInput {
        match field {
            SearchField::Message => &self.message,
            SearchField::Author => &self.author,
            SearchField::Sha => &self.sha,
            SearchField::Path => &self.path,
            SearchField::Diff => &self.diff,
        }
    }

    pub fn input_mut(&mut self, field: SearchField) -> &mut TextInput {
        match field {
            SearchField::Message => &mut self.message,
            SearchField::Author => &mut self.author,
            SearchField::Sha => &mut self.sha,
            SearchField::Path => &mut self.path,
            SearchField::Diff => &mut self.diff,
        }
    }

    /// The text of every field, trimmed, with the scope.
    pub fn terms(&self) -> SearchTerms {
        SearchTerms {
            message: self.message.text().trim().to_string(),
            author: self.author.text().trim().to_string(),
            oid: self.sha.text().trim().to_string(),
            path: self.path.text().trim().to_string(),
            diff: self.diff.text().trim().to_string(),
            all_branches: self.all_branches,
        }
    }

    /// Fills the fields from `terms`, as a recent search reused does; the
    /// caret lands at the end of every field.
    pub fn set_terms(&mut self, terms: &SearchTerms) {
        self.message.set_text(&terms.message);
        self.author.set_text(&terms.author);
        self.sha.set_text(&terms.oid);
        self.path.set_text(&terms.path);
        self.diff.set_text(&terms.diff);
        self.all_branches = terms.all_branches;
    }
}

/// What one search asks Git for: every field trimmed, plus the scope.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SearchTerms {
    pub message: String,
    pub author: String,
    pub oid: String,
    pub path: String,
    pub diff: String,
    pub all_branches: bool,
}

impl SearchTerms {
    /// Whether every text field is empty: nothing to search for.
    pub fn is_blank(&self) -> bool {
        self.message.is_empty()
            && self.author.is_empty()
            && self.oid.is_empty()
            && self.path.is_empty()
            && self.diff.is_empty()
    }

    /// The query `pitui_git::desktop::search` takes, asking for at most
    /// `limit` hits. The text is copied as it is: no field is a revision, a
    /// range, an option or a pathspec, and the search crate treats none of
    /// them as one.
    pub fn to_git_query(&self, limit: usize) -> SearchQuery {
        SearchQuery {
            message: self.message.clone(),
            author: self.author.clone(),
            oid: self.oid.clone(),
            path: self.path.clone(),
            diff: self.diff.clone(),
            all_branches: self.all_branches,
            limit,
        }
    }

    /// The fields with text, for the line that says what found nothing:
    /// `message: kit, author: Ada, all branches`.
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = [
            ("message", &self.message),
            ("author", &self.author),
            ("sha", &self.oid),
            ("path", &self.path),
            ("diff", &self.diff),
        ]
        .into_iter()
        .filter(|(_, text)| !text.is_empty())
        .map(|(field, text)| format!("{field}: {text}"))
        .collect();
        if self.all_branches {
            parts.push("all branches".to_string());
        }
        parts.join(", ")
    }
}

/// Whether `value` can be an object id prefix: [`MIN_OID_PREFIX`] to 64 ASCII
/// hex digits and nothing else, so it can never be read as a revision.
pub fn is_oid_prefix(value: &str) -> bool {
    (MIN_OID_PREFIX..=64).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// One search on its way to Git, naming the repository generation it belongs
/// to and its turn in the session, so only its own answer is applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchRequest {
    pub generation: Generation,
    pub sequence: u64,
    pub terms: SearchTerms,
}

/// What a key did to the focused field, for the view to react to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchEdit {
    /// Nothing changed and nothing is asked of the view.
    None,
    /// Text moved; the view re-renders.
    Changed,
    /// Enter or shift-enter in any field: the view starts the search.
    Submitted,
    /// Escape in a field that was already empty; the view leaves the form.
    Escaped,
}

/// The search pane: the form, the request in flight, the hits and the ones
/// removed from the list, the selection and the past searches.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SearchState {
    form: SearchForm,
    focus: SearchField,
    /// The search Git is running; its answer is the only one applied.
    running: Option<SearchRequest>,
    /// Counts the searches begun, so a restarted one is a new request.
    sequence: u64,
    hits: Vec<SearchHit>,
    /// Ids of the hits removed from the list, until the next search replaces
    /// the hits.
    hidden: Vec<String>,
    /// Position in [`SearchState::visible`].
    selected: usize,
    failure: Option<String>,
    truncated: bool,
    /// The terms of the last search that answered; what the list describes.
    last_terms: Option<SearchTerms>,
    /// Past searches, newest first, each once.
    recent: Vec<SearchTerms>,
}

impl SearchState {
    pub fn form(&self) -> &SearchForm {
        &self.form
    }

    /// The field the keystrokes go to.
    pub fn focus(&self) -> SearchField {
        self.focus
    }

    /// Moves the field focus the way Tab does, or shift-tab with `backward`.
    pub fn move_focus(&mut self, backward: bool) {
        self.focus = self.focus.step(backward);
    }

    /// Moves the field focus to `field`, as a click on it does; the keystrokes
    /// go to the field the platform focused.
    pub fn focus_field(&mut self, field: SearchField) {
        self.focus = field;
    }

    /// The search Git is running, if any.
    pub fn running(&self) -> Option<&SearchRequest> {
        self.running.as_ref()
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// The terms of the last search that answered.
    pub fn last_terms(&self) -> Option<&SearchTerms> {
        self.last_terms.as_ref()
    }

    /// The hits not removed from the list, in Git's order: newest first.
    pub fn visible(&self) -> Vec<&SearchHit> {
        self.hits
            .iter()
            .filter(|hit| !self.hidden.contains(&hit.oid))
            .collect()
    }

    pub fn selected_hit(&self) -> Option<&SearchHit> {
        self.visible().get(self.selected).copied()
    }

    /// The row of the list under the selection, for the view that keeps it on
    /// screen; 0 when the list is empty.
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    /// The id of the hit under the selection, as the details and the graph
    /// want it.
    pub fn selected_oid(&self) -> Option<&str> {
        self.selected_hit().map(|hit| hit.oid.as_str())
    }

    /// Moves the selection `delta` rows, stopping at both ends.
    pub fn select(&mut self, delta: i32) -> bool {
        let last = self.visible().len().saturating_sub(1);
        let next = (self.selected as i64 + i64::from(delta)).clamp(0, last as i64) as usize;
        let moved = next != self.selected;
        self.selected = next;
        moved
    }

    /// Selects the row at `index`, or the last row past the end.
    pub fn select_index(&mut self, index: usize) -> bool {
        let last = self.visible().len().saturating_sub(1);
        let next = index.min(last);
        let moved = next != self.selected;
        self.selected = next;
        moved
    }

    /// Removes the selected hit from the list and moves the selection to the
    /// row that takes its place, or the one above at the end. `false` when
    /// nothing was selected.
    pub fn remove_selected(&mut self) -> bool {
        let Some(hit) = self.selected_hit() else {
            return false;
        };
        let oid = hit.oid.clone();
        let before = self.visible().len();
        if !self.hidden.contains(&oid) {
            self.hidden.push(oid);
        }
        self.selected = self.selected.min(before.saturating_sub(2));
        true
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Whether Git had more hits than the limit reported.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Past searches, newest first.
    pub fn recent(&self) -> &[SearchTerms] {
        &self.recent
    }

    /// Puts a past search back into the form; the user runs it again, edits it
    /// or changes the scope.
    pub fn use_recent(&mut self, terms: &SearchTerms) {
        self.form.set_terms(terms);
    }

    /// Whether the search walks every branch.
    pub fn all_branches(&self) -> bool {
        self.form.all_branches
    }

    pub fn set_all_branches(&mut self, all_branches: bool) {
        self.form.all_branches = all_branches;
    }

    /// Validates the form and starts a search: `Some` request for the view to
    /// run, `None` with `failure` set when there is nothing to search for or
    /// the SHA field is not an object id. A search for the same terms already
    /// running is left alone, so Enter twice starts one search.
    pub fn begin_search(&mut self, generation: Generation) -> Option<SearchRequest> {
        let terms = self.form.terms();
        if terms.is_blank() {
            self.failure = Some("Type something to search for.".to_string());
            return None;
        }
        if !terms.oid.is_empty() && !is_oid_prefix(&terms.oid) {
            self.failure = Some(format!(
                "\"{}\" is not an object id: 4 to 64 hex digits.",
                terms.oid
            ));
            return None;
        }
        if self
            .running
            .as_ref()
            .is_some_and(|running| running.terms == terms)
        {
            return None;
        }
        self.recent.retain(|past| past != &terms);
        self.recent.insert(0, terms.clone());
        self.recent.truncate(RECENT_LIMIT);
        self.sequence += 1;
        let request = SearchRequest {
            generation,
            sequence: self.sequence,
            terms,
        };
        self.running = Some(request.clone());
        self.failure = None;
        Some(request)
    }

    /// Forgets the search in flight; its answer is dropped when it comes.
    pub fn cancel_search(&mut self) {
        self.running = None;
    }

    /// Applies the answer to `request`: the hits, or the failure in Git's
    /// words. `false` when the request is no longer the one in flight —
    /// stopped, or replaced by a newer search — and nothing changes then.
    pub fn apply_search(
        &mut self,
        request: &SearchRequest,
        outcome: Result<SearchOutcome, String>,
    ) -> bool {
        if self.running.as_ref() != Some(request) {
            return false;
        }
        self.running = None;
        self.hidden.clear();
        self.selected = 0;
        match outcome {
            Ok(outcome) => {
                self.hits = outcome.hits;
                self.truncated = outcome.truncated;
                self.failure = None;
                self.last_terms = Some(request.terms.clone());
            }
            Err(failure) => {
                self.hits.clear();
                self.truncated = false;
                self.failure = Some(failure);
            }
        }
        true
    }

    /// One key for the focused field. Enter submits from any field, Escape
    /// empties a field that has text and leaves the form from one that has
    /// none; everything else edits the field.
    pub fn field_key(&mut self, key: Key) -> SearchEdit {
        let field = self.focus;
        let input = self.form.input_mut(field);
        match input.key(key) {
            Outcome::Submitted { .. } => SearchEdit::Submitted,
            Outcome::Escape if input.text().is_empty() => SearchEdit::Escaped,
            Outcome::Escape => {
                input.clear();
                SearchEdit::Changed
            }
            Outcome::Changed => SearchEdit::Changed,
            Outcome::Ignored | Outcome::Copied(_) => SearchEdit::None,
        }
    }
}

/// The spans of `needle` in `text`, ignoring case, as `(start, end)` offsets
/// in characters — never bytes — so the view splits the string by them and
/// every span holds whole characters. Every occurrence is one span; an empty
/// needle colours nothing.
pub fn highlight(text: &str, needle: &str) -> Vec<(usize, usize)> {
    let needle: Vec<char> = needle.trim().chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    // One lowered character can come from a character that lowercases to
    // several; each of them points at the index of the original one.
    let haystack: Vec<(char, usize)> = text
        .chars()
        .enumerate()
        .flat_map(|(index, original)| original.to_lowercase().map(move |lowered| (lowered, index)))
        .collect();
    let mut ranges = Vec::new();
    let mut at = 0;
    while let Some(start) = haystack[at..]
        .windows(needle.len())
        .position(|window| window.iter().map(|(ch, _)| *ch).eq(needle.iter().copied()))
    {
        let first = haystack[at + start].1;
        let last = haystack[at + start + needle.len() - 1].1;
        ranges.push((first, last + 1));
        at += start + needle.len();
    }
    ranges
}

/// `text` cut at the character offsets `ranges`, as the pieces a row draws:
/// `true` for a piece inside a range, to colour in the accent. Ranges that
/// overlap, come unsorted or run past the end are ordered, skipped or cut,
/// so no highlight can ever split a character or panic.
pub fn pieces(text: &str, ranges: &[(usize, usize)]) -> Vec<(String, bool)> {
    let chars: Vec<char> = text.chars().collect();
    let mut spans: Vec<(usize, usize)> = ranges
        .iter()
        .map(|&(start, end)| (start.min(chars.len()), end.min(chars.len())))
        .collect();
    spans.sort_unstable();
    let mut pieces: Vec<(String, bool)> = Vec::new();
    let mut plain = String::new();
    let mut cursor = 0;
    for (start, end) in spans {
        if end <= start || start < cursor {
            continue;
        }
        plain.extend(&chars[cursor..start]);
        if !plain.is_empty() {
            pieces.push((std::mem::take(&mut plain), false));
        }
        pieces.push((chars[start..end].iter().collect(), true));
        cursor = end;
    }
    plain.extend(&chars[cursor..]);
    if !plain.is_empty() {
        pieces.push((plain, false));
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(state: &mut SearchState, field: SearchField, text: &str) {
        state.form.input_mut(field).set_text(text);
    }

    fn hit(oid: &str, subject: &str) -> SearchHit {
        SearchHit {
            oid: oid.to_string(),
            parents: Vec::new(),
            subject: subject.to_string(),
            author: "Ada Lovelace".to_string(),
            author_email: "ada@example.com".to_string(),
            date_iso: "2026-12-20T10:00:00+00:00".to_string(),
            refs: Vec::new(),
        }
    }

    fn outcome(oids: &[&str], truncated: bool) -> SearchOutcome {
        SearchOutcome {
            hits: oids.iter().map(|oid| hit(oid, "subject")).collect(),
            truncated,
        }
    }

    fn search(state: &mut SearchState, field: SearchField, text: &str) -> SearchRequest {
        typed(state, field, text);
        state
            .begin_search(Generation::first())
            .expect("a request for text in a field")
    }

    fn answered(state: &mut SearchState, request: &SearchRequest, oids: &[&str]) {
        assert!(state.apply_search(request, Ok(outcome(oids, false))));
    }

    fn three(state: &mut SearchState) {
        let request = search(state, SearchField::Message, "kit");
        answered(state, &request, &["a", "b", "c"]);
    }

    // --- the form ---

    #[test]
    fn tab_walks_the_fields_and_wraps_round() {
        let fields = SearchField::ALL;
        for (index, field) in fields.iter().enumerate() {
            assert_eq!(field.step(false), fields[(index + 1) % fields.len()]);
            let previous = (index + fields.len() - 1) % fields.len();
            assert_eq!(field.step(true), fields[previous]);
        }
        let mut state = SearchState::default();
        state.move_focus(true);
        assert_eq!(
            state.focus(),
            SearchField::Diff,
            "shift-tab from the first field wraps"
        );
    }

    #[test]
    fn the_terms_are_trimmed_and_keep_the_scope() {
        let mut state = SearchState::default();
        typed(&mut state, SearchField::Message, "  kit  ");
        typed(&mut state, SearchField::Author, "Ada\n");
        typed(&mut state, SearchField::Sha, " a1b2 ");
        typed(&mut state, SearchField::Path, "src/");
        typed(&mut state, SearchField::Diff, "+engine");
        state.set_all_branches(true);
        let terms = state.form().terms();
        assert_eq!(terms.message, "kit");
        assert_eq!(terms.author, "Ada");
        assert_eq!(terms.oid, "a1b2");
        assert_eq!(terms.path, "src/");
        assert_eq!(terms.diff, "+engine");
        assert!(terms.all_branches);
        assert_eq!(
            terms.describe(),
            "message: kit, author: Ada, sha: a1b2, path: src/, diff: +engine, all branches"
        );
        assert!(!terms.is_blank());
        assert!(SearchTerms::default().is_blank());
    }

    #[test]
    fn to_git_query_copies_the_text_and_the_limit() {
        let mut state = SearchState::default();
        typed(&mut state, SearchField::Message, "HEAD~2");
        typed(&mut state, SearchField::Diff, "a[b].txt");
        let query = state.form().terms().to_git_query(SEARCH_LIMIT);
        assert_eq!(query.message, "HEAD~2");
        assert_eq!(query.diff, "a[b].txt");
        assert_eq!(query.limit, SEARCH_LIMIT);
        assert!(!query.all_branches);
        // The text stays text: nothing is resolved, escaped or rewritten here.
        assert!(query.oid.is_empty() && query.author.is_empty() && query.path.is_empty());
    }

    #[test]
    fn a_recent_search_fills_the_form_back() {
        let mut state = SearchState::default();
        let terms = SearchTerms {
            message: "kit".into(),
            all_branches: true,
            ..SearchTerms::default()
        };
        state.use_recent(&terms);
        assert_eq!(state.form().terms(), terms);
        assert_eq!(state.form().input(SearchField::Message).cursor(), 3);
        assert!(state.all_branches());
    }

    #[test]
    fn the_scope_toggle_round_trips() {
        let mut state = SearchState::default();
        assert!(!state.all_branches());
        state.set_all_branches(true);
        assert!(state.all_branches());
        state.set_all_branches(false);
        assert!(!state.all_branches());
    }

    // --- starting a search ---

    #[test]
    fn a_blank_form_is_refused_with_a_hint() {
        let mut state = SearchState::default();
        typed(&mut state, SearchField::Message, "   ");
        assert!(state.begin_search(Generation::first()).is_none());
        assert_eq!(state.failure(), Some("Type something to search for."));
        assert!(!state.is_running());
        assert!(state.recent().is_empty());
    }

    #[test]
    fn a_sha_that_is_not_an_object_id_is_refused_by_name() {
        let mut state = SearchState::default();
        let too_long = "1".repeat(65);
        for bad in ["abc", "HEAD~2", "z123", too_long.as_str()] {
            typed(&mut state, SearchField::Sha, bad);
            assert!(state.begin_search(Generation::first()).is_none(), "{bad}");
            assert_eq!(
                state.failure(),
                Some(format!("\"{bad}\" is not an object id: 4 to 64 hex digits.").as_str())
            );
            assert!(
                state.recent().is_empty(),
                "a refused search is not a recent one"
            );
        }
        typed(&mut state, SearchField::Sha, &"a".repeat(64));
        assert!(
            state.begin_search(Generation::first()).is_some(),
            "a full id is a prefix too"
        );
        assert_eq!(state.failure(), None);
    }

    #[test]
    fn a_search_records_its_terms_and_runs() {
        let mut state = SearchState::default();
        let request = search(&mut state, SearchField::Message, "kit");
        assert_eq!(request.generation, Generation::first());
        assert_eq!(request.sequence, 1);
        assert_eq!(request.terms.message, "kit");
        assert_eq!(state.running(), Some(&request));
        assert_eq!(state.failure(), None);
        assert_eq!(state.recent(), std::slice::from_ref(&request.terms));
    }

    #[test]
    fn the_same_search_already_running_is_not_started_again() {
        let mut state = SearchState::default();
        let first = search(&mut state, SearchField::Message, "kit");
        typed(&mut state, SearchField::Message, " kit ");
        assert!(state.begin_search(Generation::first()).is_none());
        assert_eq!(state.running(), Some(&first));
        assert_eq!(state.recent().len(), 1);
        // Other terms do start a search; the newer one is the one in flight.
        let second = search(&mut state, SearchField::Message, "engine");
        assert_eq!(second.sequence, 2);
        assert_eq!(state.running(), Some(&second));
    }

    #[test]
    fn a_scope_change_makes_the_same_text_a_new_search() {
        let mut state = SearchState::default();
        let first = search(&mut state, SearchField::Message, "kit");
        state.set_all_branches(true);
        let second = search(&mut state, SearchField::Message, "kit");
        assert_ne!(first, second);
        assert!(second.terms.all_branches);
        assert_eq!(state.recent().len(), 2);
    }

    #[test]
    fn cancel_drops_the_answer_that_comes() {
        let mut state = SearchState::default();
        let request = search(&mut state, SearchField::Message, "kit");
        state.cancel_search();
        assert!(!state.is_running());
        assert!(!state.apply_search(&request, Ok(outcome(&["a"], false))));
        assert!(state.visible().is_empty());
    }

    // --- the answer ---

    #[test]
    fn an_answer_lists_the_hits_and_selects_the_first() {
        let mut state = SearchState::default();
        let request = search(&mut state, SearchField::Message, "kit");
        state.select(3);
        answered(&mut state, &request, &["a", "b", "c"]);
        assert!(!state.is_running());
        assert_eq!(state.selected_oid(), Some("a"));
        assert_eq!(state.visible().len(), 3);
        assert_eq!(state.last_terms(), Some(&request.terms));
        assert!(!state.truncated());
    }

    #[test]
    fn a_stale_answer_is_dropped() {
        let mut state = SearchState::default();
        let first = search(&mut state, SearchField::Message, "kit");
        let second = search(&mut state, SearchField::Message, "engine");
        assert!(!state.apply_search(&first, Ok(outcome(&["a"], false))));
        assert!(state.visible().is_empty());
        assert!(state.is_running());
        answered(&mut state, &second, &["b"]);
        assert_eq!(state.selected_oid(), Some("b"));
    }

    #[test]
    fn a_failure_replaces_the_hits_with_a_banner() {
        let mut state = SearchState::default();
        let request = search(&mut state, SearchField::Message, "kit");
        answered(&mut state, &request, &["a"]);
        assert!(state.failure().is_none());
        let request = search(&mut state, SearchField::Message, "engine");
        assert!(state.apply_search(&request, Err("fatal: not a git repository".into())));
        assert!(!state.is_running());
        assert!(state.visible().is_empty());
        assert_eq!(state.failure(), Some("fatal: not a git repository"));
    }

    #[test]
    fn a_truncated_answer_says_so_and_the_next_answer_clears_it() {
        let mut state = SearchState::default();
        let request = search(&mut state, SearchField::Message, "kit");
        assert!(state.apply_search(&request, Ok(outcome(&["a", "b"], true))));
        assert!(state.truncated());
        let request = search(&mut state, SearchField::Message, "engine");
        assert!(state.apply_search(&request, Ok(outcome(&["c"], false))));
        assert!(!state.truncated());
    }

    // --- the list ---

    #[test]
    fn the_selection_moves_and_stops_at_the_ends() {
        let mut state = SearchState::default();
        three(&mut state);
        assert!(!state.select(-1));
        assert_eq!(state.selected_oid(), Some("a"));
        assert!(state.select(1));
        assert_eq!(state.selected_oid(), Some("b"));
        assert!(state.select(5));
        assert_eq!(state.selected_oid(), Some("c"));
        assert!(!state.select(1));
        assert!(state.select_index(0));
        assert_eq!(state.selected_oid(), Some("a"));
        // Past the end lands on the last row, and moves nothing once there.
        assert!(state.select_index(99));
        assert_eq!(state.selected_oid(), Some("c"));
        assert!(!state.select_index(99));
    }

    #[test]
    fn an_empty_list_keeps_the_selection_at_zero() {
        let mut state = SearchState::default();
        let request = search(&mut state, SearchField::Message, "kit");
        assert!(state.apply_search(&request, Ok(outcome(&[], false))));
        assert!(state.selected_hit().is_none());
        assert!(!state.select(1));
        assert!(!state.select_index(3));
        assert!(!state.remove_selected());
    }

    #[test]
    fn a_removed_hit_leaves_the_list_and_the_selection_takes_the_next_row() {
        let mut state = SearchState::default();
        three(&mut state);
        state.select(1);
        assert!(state.remove_selected());
        let oids: Vec<&str> = state.visible().iter().map(|hit| hit.oid.as_str()).collect();
        assert_eq!(oids, ["a", "c"]);
        assert_eq!(
            state.selected_oid(),
            Some("c"),
            "the row below takes its place"
        );
        assert!(state.remove_selected());
        assert_eq!(state.selected_oid(), Some("a"), "at the end the row above");
        assert!(state.remove_selected());
        assert!(state.visible().is_empty());
        assert!(!state.remove_selected());
    }

    #[test]
    fn a_new_answer_brings_the_removed_hits_back() {
        let mut state = SearchState::default();
        three(&mut state);
        state.remove_selected();
        assert_eq!(state.visible().len(), 2);
        // The same search run again is a new request, and its answer is whole.
        let request = search(&mut state, SearchField::Message, "kit");
        assert_eq!(request.sequence, 2);
        answered(&mut state, &request, &["a", "b", "c"]);
        assert_eq!(state.visible().len(), 3);
        assert_eq!(state.selected_oid(), Some("a"));
    }

    // --- the recent list ---

    #[test]
    fn recent_searches_are_newest_first_once_each_and_at_most_ten() {
        let mut state = SearchState::default();
        for text in ["a", "b", "c", "a"] {
            search(&mut state, SearchField::Message, text);
            state.cancel_search();
        }
        let texts: Vec<&str> = state
            .recent()
            .iter()
            .map(|terms| terms.message.as_str())
            .collect();
        assert_eq!(texts, ["a", "c", "b"]);
        for index in 0..12 {
            search(&mut state, SearchField::Author, &format!("u{index}"));
            state.cancel_search();
        }
        assert_eq!(state.recent().len(), 10);
        assert_eq!(state.recent()[0].author, "u11");
        assert_eq!(state.recent()[9].author, "u2");
    }

    // --- keys ---

    #[test]
    fn enter_submits_from_any_field_and_escape_empties_a_field_first() {
        let mut state = SearchState::default();
        assert_eq!(state.focus(), SearchField::Message);
        typed(&mut state, SearchField::Message, "kit");
        assert_eq!(state.field_key(Key::Enter), SearchEdit::Submitted);
        assert_eq!(
            state.field_key(Key::Submit { backward: true }),
            SearchEdit::Submitted
        );
        assert_eq!(state.field_key(Key::Escape), SearchEdit::Changed);
        assert_eq!(state.form().input(SearchField::Message).text(), "");
        assert_eq!(state.field_key(Key::Escape), SearchEdit::Escaped);
        // The key reaches the focused field only.
        state.move_focus(false);
        assert_eq!(state.focus(), SearchField::Author);
        assert_eq!(state.field_key(Key::Escape), SearchEdit::Escaped);
        assert_eq!(state.field_key(Key::Char('x')), SearchEdit::Changed);
        assert_eq!(state.form().input(SearchField::Author).text(), "x");
        assert_eq!(state.form().input(SearchField::Message).text(), "");
        state.move_focus(true);
        assert_eq!(state.focus(), SearchField::Message);
    }

    #[test]
    fn a_key_that_edits_nothing_is_none_and_paste_inserts() {
        let mut state = SearchState::default();
        assert_eq!(state.field_key(Key::Up), SearchEdit::None);
        assert_eq!(state.field_key(Key::Unknown), SearchEdit::None);
        assert_eq!(state.field_key(Key::Copy), SearchEdit::None);
        // The paste shortcut arrives as the clipboard's text.
        assert_eq!(
            state.field_key(Key::Paste("a b".to_owned())),
            SearchEdit::Changed
        );
        assert_eq!(state.form().input(SearchField::Message).text(), "a b");
    }

    // --- highlighting ---

    #[test]
    fn highlight_finds_every_occurrence_ignoring_case() {
        assert_eq!(highlight("kit and Kit", "kit"), [(0, 3), (8, 11)]);
        assert_eq!(highlight("abc", ""), []);
        assert_eq!(highlight("abc", "  "), []);
        assert_eq!(highlight("abc", "z"), []);
        assert_eq!(highlight("", "a"), []);
        assert_eq!(highlight("ab", "abc"), []);
    }

    #[test]
    fn highlight_offsets_count_characters_not_bytes() {
        assert_eq!(highlight("仓库kit", "库k"), [(1, 3)]);
        assert_eq!(highlight("Résumé", "SUM"), [(2, 5)]);
        // Overlapping occurrences are not reported twice.
        assert_eq!(highlight("aaaa", "aa"), [(0, 2), (2, 4)]);
    }

    #[test]
    fn pieces_split_the_text_on_the_ranges() {
        assert_eq!(
            pieces("New Tab", &[(0, 1), (4, 7)]),
            [
                ("N".to_owned(), true),
                ("ew ".to_owned(), false),
                ("Tab".to_owned(), true)
            ]
        );
        assert_eq!(pieces("New Tab", &[]), [("New Tab".to_owned(), false)]);
        assert!(pieces("", &[(0, 1)]).is_empty());
        // Character offsets, never bytes: 仓库 is two characters.
        assert_eq!(
            pieces("仓库 kit", &[(0, 2)]),
            [("仓库".to_owned(), true), (" kit".to_owned(), false)]
        );
    }

    #[test]
    fn pieces_cut_or_skip_ranges_that_do_not_fit() {
        assert_eq!(
            pieces("kit", &[(1, 99)]),
            [("k".to_owned(), false), ("it".to_owned(), true)]
        );
        assert_eq!(pieces("kit", &[(2, 2)]), [("kit".to_owned(), false)]);
        // Overlapping ranges: the second is skipped, the first kept.
        assert_eq!(
            pieces("abcd", &[(0, 3), (1, 2)]),
            [("abc".to_owned(), true), ("d".to_owned(), false)]
        );
    }

    #[test]
    fn the_field_focus_follows_a_click_on_a_field() {
        let mut state = SearchState::default();
        state.focus_field(SearchField::Diff);
        assert_eq!(state.focus(), SearchField::Diff);
        typed(&mut state, SearchField::Diff, "fn");
        assert_eq!(state.form().input(SearchField::Diff).text(), "fn");
        // Tab steps on from the field that was clicked.
        state.move_focus(false);
        assert_eq!(state.focus(), SearchField::Message);
    }
}
