//! The quick launcher as plain data: the items, the query, the ranking, the
//! selection and the step the palette is on.
//!
//! Nothing here draws, runs Git or reads a clock. The view collects the items
//! ([`LaunchItem`]) from wherever they come from, hands keystrokes to
//! [`QuickLaunch::key`] and draws what [`QuickLaunch::ranked`],
//! [`QuickLaunch::matched`] and [`QuickLaunch::selected_item`] hand out.
//!
//! Five rules carry the module. The query ranks the items of the step on
//! screen, each item by its label, else its detail, else its category — so a
//! path fragment still finds a repository, whose label is only its name. A
//! blank query is no filter: every item is listed in the order given and
//! nothing is highlighted. Enter chooses, the arrows wrap, and Esc steps back —
//! out of a parameter step to the root, and out of the root to a closed
//! palette. Entering a parameter step clears the query, because the query that
//! named the action means nothing for its parameters, and leaving the step
//! clears it again, so the root list is whole when the user comes back to it.
//! And an empty ranking is an ordinary state, never a panic: the selection sits
//! at 0, the arrows do nothing and Enter is ignored.
//!
//! [`QuickLaunch::set_items`] replaces the root items only. While a parameter
//! step is on screen the parameter ranking stays exactly as it is; the new root
//! items appear when Esc brings the root back.

use std::cmp::Reverse;
use std::path::PathBuf;

use crate::fuzzy::{self, Match};
use crate::text_input::{Key, Outcome as EditOutcome, TextInput};

/// One line of the palette.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchItem {
    pub id: LaunchId,
    /// What is matched first and what the list shows.
    pub label: String,
    /// The scope or reason line: a path, "current window", …
    pub detail: String,
    /// "Action", "Repository", "Branch", …, shown as a badge.
    pub category: &'static str,
    /// "⌘T" / "Ctrl+T" for an action, `None` for everything else.
    pub shortcut: Option<String>,
}

/// What the chosen item stands for; the view acts on the variant and nothing
/// here does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchId {
    /// The name of a `keys.rs` action, e.g. "NewTab"; the view dispatches it.
    Action(&'static str),
    /// A repository root from the book; the view opens it.
    Repository(PathBuf),
    /// A full ref name such as "refs/heads/main", as the branch picker lists
    /// them; the view reveals its tip in the history.
    Branch(String),
}

/// Which list is on screen: the root, or one action's parameters.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Step {
    /// Every action and repository, as the palette opens.
    Root,
    /// The parameters an action asked for after it was chosen, with the
    /// `action` that asked and the `title` the view shows over them.
    Parameter { action: &'static str, title: String },
}

/// What one key did, telling the view what to do next.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// The query changed; the view re-renders the list.
    Changed,
    /// Nothing the view must react to.
    Ignored,
    /// Enter on the selected item.
    Chosen(LaunchItem),
    /// Esc at the root: the view closes the palette.
    Closed,
    /// Esc inside a parameter step: back at the root; the view restores the
    /// root items.
    Back,
}

/// The palette: a query over the items of one step, ranked, with a selection.
pub struct QuickLaunch {
    input: TextInput,
    /// The items of the step on screen: the root items, or a parameter's.
    items: Vec<LaunchItem>,
    /// The root items, parked while a parameter step is on screen.
    root: Vec<LaunchItem>,
    /// Rank order: for each position the index into `items`. [`Self::highlights`]
    /// holds that position's match, so the two are only ever written together.
    order: Vec<usize>,
    /// The match to highlight, per rank position.
    highlights: Vec<Match>,
    /// The selected position in `order`; 0 while the ranking is empty.
    selected: usize,
    step: Step,
}

impl QuickLaunch {
    /// Opens the palette over `items`, in the order given, the first selected.
    pub fn open(items: Vec<LaunchItem>) -> Self {
        let mut launch = Self {
            input: TextInput::default(),
            items,
            root: Vec::new(),
            order: Vec::new(),
            highlights: Vec::new(),
            selected: 0,
            step: Step::Root,
        };
        launch.rerank();
        launch
    }

    /// The root items changed — a repository was added, a tab switched. The
    /// query and the selection stay: typing is not thrown away because a
    /// repository appeared, and a selection that no longer exists lands on the
    /// last item instead. Inside a parameter step only the root items are
    /// replaced; the step on screen does not move.
    pub fn set_items(&mut self, items: Vec<LaunchItem>) {
        if matches!(self.step, Step::Parameter { .. }) {
            self.root = items;
            return;
        }
        self.items = items;
        self.rerank();
    }

    /// After [`Outcome::Chosen`] on an action that needs a parameter, with the
    /// parameter's items. The query is cleared — the one that named the action
    /// means nothing for its parameters — and the root items wait for Esc.
    pub fn show_parameter(&mut self, action: &'static str, title: String, items: Vec<LaunchItem>) {
        self.root = std::mem::replace(&mut self.items, items);
        self.step = Step::Parameter { action, title };
        self.input.clear();
        self.selected = 0;
        self.rerank();
    }

    pub fn step(&self) -> &Step {
        &self.step
    }

    pub fn query(&self) -> &str {
        self.input.text()
    }

    /// The query field, for the view to draw over it.
    pub fn input(&self) -> &TextInput {
        &self.input
    }

    /// Applies one key: Esc steps back, Enter chooses, the arrows move the
    /// selection, and everything else edits the query. A new query ranks the
    /// step again and selects the first hit; a caret that only moved re-renders
    /// and leaves the selection where it is.
    pub fn key(&mut self, key: Key) -> Outcome {
        match key {
            Key::Escape => self.step_back(),
            // Shift-enter chooses as well: the palette has no direction.
            Key::Enter | Key::Submit { .. } => self.choose(),
            Key::Up => self.shifted(-1),
            Key::Down => self.shifted(1),
            other => self.edited(other),
        }
    }

    /// Indices into [`Self::items`] in rank order; what the view draws.
    pub fn ranked(&self) -> &[usize] {
        &self.order
    }

    pub fn items(&self) -> &[LaunchItem] {
        &self.items
    }

    /// The [`Match`] of the item at rank position `pos`, for highlighting.
    /// `None` while the query is blank — nothing is coloured then — or past the
    /// end of the ranking.
    pub fn matched(&self, pos: usize) -> Option<Match> {
        if self.query().trim().is_empty() {
            return None;
        }
        self.highlights.get(pos).cloned()
    }

    /// The selected position in [`Self::ranked`]; 0 while the ranking is empty.
    pub fn selected(&self) -> usize {
        if self.order.is_empty() {
            0
        } else {
            self.selected.min(self.order.len() - 1)
        }
    }

    pub fn selected_item(&self) -> Option<&LaunchItem> {
        self.order
            .get(self.selected())
            .and_then(|index| self.items.get(*index))
    }

    /// Moves the selection `delta` positions down (negative to move up),
    /// wrapping at both ends. Nothing moves while the ranking is empty, and the
    /// selection stays at 0 there.
    pub fn move_selection(&mut self, delta: i32) {
        let len = self.order.len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let current = self.selected() as i64;
        self.selected = (current + i64::from(delta)).rem_euclid(len as i64) as usize;
    }

    /// Enter: the selected item, or nothing when the ranking is empty.
    fn choose(&self) -> Outcome {
        match self.selected_item() {
            Some(item) => Outcome::Chosen(item.clone()),
            None => Outcome::Ignored,
        }
    }

    /// Esc: out of a parameter step, with the root items and the ranking they
    /// had before it; out of the root, which the view answers by closing.
    fn step_back(&mut self) -> Outcome {
        if matches!(self.step, Step::Parameter { .. }) {
            self.step = Step::Root;
            self.items = std::mem::take(&mut self.root);
            self.input.clear();
            self.selected = 0;
            self.rerank();
            Outcome::Back
        } else {
            Outcome::Closed
        }
    }

    /// One arrow: `Changed` when the selection moved, `Ignored` when it had
    /// nowhere to go.
    fn shifted(&mut self, delta: i32) -> Outcome {
        let before = self.selected();
        self.move_selection(delta);
        if before == self.selected() {
            Outcome::Ignored
        } else {
            Outcome::Changed
        }
    }

    /// A key for the query: only new text gives the step something else to
    /// match. Copy and a keystroke the field does not edit are not the view's
    /// business.
    fn edited(&mut self, key: Key) -> Outcome {
        let before = self.query().to_owned();
        match self.input.key(key) {
            EditOutcome::Changed if self.query() != before => {
                self.rerank();
                self.selected = 0;
                Outcome::Changed
            }
            EditOutcome::Changed => Outcome::Changed,
            EditOutcome::Ignored | EditOutcome::Copied(_) => Outcome::Ignored,
            // Enter and Esc never reach the field: `key` takes them first.
            EditOutcome::Submitted { .. } | EditOutcome::Escape => Outcome::Ignored,
        }
    }

    /// Ranks the items of the step on screen by the query and keeps the
    /// selection inside the new ranking.
    fn rerank(&mut self) {
        let ranked = rank_items(self.input.text(), &self.items);
        self.order = ranked.iter().map(|(index, _)| *index).collect();
        self.highlights = ranked.into_iter().map(|(_, matched)| matched).collect();
        self.selected = self.selected();
    }
}

/// The items `query` matches, best first, with the match to highlight: the
/// label's when the label matches, else the detail's, else the category's. A
/// blank query is no filter and returns every item in the order given, with
/// nothing to highlight.
fn rank_items(query: &str, items: &[LaunchItem]) -> Vec<(usize, Match)> {
    let mut ranked: Vec<(usize, Match)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            // The label is what the user reads, so it wins; the detail finds a
            // repository by its path and the category by its badge.
            fuzzy::matches(query, &item.label)
                .or_else(|| fuzzy::matches(query, &item.detail))
                .or_else(|| fuzzy::matches(query, item.category))
                .map(|matched| (index, matched))
        })
        .collect();
    // Stable, so equal scores keep the order the items were given in.
    ranked.sort_by_key(|(_, matched)| Reverse(matched.score));
    ranked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(name: &'static str, label: &str, shortcut: Option<&str>) -> LaunchItem {
        LaunchItem {
            id: LaunchId::Action(name),
            label: label.to_owned(),
            detail: "current window".to_owned(),
            category: "Action",
            shortcut: shortcut.map(str::to_owned),
        }
    }

    fn repo(name: &str, path: &str) -> LaunchItem {
        LaunchItem {
            id: LaunchId::Repository(PathBuf::from(path)),
            label: name.to_owned(),
            detail: path.to_owned(),
            category: "Repository",
            shortcut: None,
        }
    }

    fn branch(name: &str) -> LaunchItem {
        LaunchItem {
            id: LaunchId::Branch(format!("refs/heads/{name}")),
            label: name.to_owned(),
            detail: String::new(),
            category: "Branch",
            shortcut: None,
        }
    }

    fn root_items() -> Vec<LaunchItem> {
        vec![
            action("NewTab", "New Tab", Some("⌘T")),
            action("OpenManager", "Open Repository Manager", Some("⌘O")),
            repo("pitui", "/Users/peng/repo/pitui"),
            repo("kit", "/Users/peng/repo/src/team/kit"),
        ]
    }

    fn typed(launch: &mut QuickLaunch, text: &str) -> Vec<Outcome> {
        text.chars().map(|ch| launch.key(Key::Char(ch))).collect()
    }

    // --- the list ---

    #[test]
    fn opening_lists_every_item_in_the_order_given_and_selects_the_first() {
        let launch = QuickLaunch::open(root_items());
        assert_eq!(launch.query(), "");
        assert_eq!(launch.step(), &Step::Root);
        assert_eq!(launch.ranked(), [0, 1, 2, 3]);
        assert_eq!(launch.items()[0].id, LaunchId::Action("NewTab"));
        assert_eq!(launch.selected(), 0);
        assert_eq!(
            launch.selected_item().map(|item| &item.id),
            Some(&LaunchId::Action("NewTab"))
        );
        // A blank query colours nothing.
        assert_eq!(launch.matched(0), None);
    }

    #[test]
    fn a_query_matches_the_label_then_the_detail_then_the_category() {
        // By detail: only the path holds "desk".
        let mut launch = QuickLaunch::open(vec![
            repo("repo", "/repo/desktop"),
            action("NewTab", "New Tab", None),
        ]);
        typed(&mut launch, "desk");
        assert_eq!(launch.ranked(), [0]);
        assert_eq!(launch.matched(0).expect("a highlight").ranges, [(6, 10)]);
        assert_eq!(&"/repo/desktop"[6..10], "desk");

        // By category: neither the label nor the empty detail holds "repos",
        // the badge does.
        let badge = LaunchItem {
            id: LaunchId::Repository(PathBuf::from("/repo")),
            label: "kit".to_owned(),
            detail: String::new(),
            category: "Repository",
            shortcut: None,
        };
        let mut launch = QuickLaunch::open(vec![action("NewTab", "New Tab", None), badge]);
        typed(&mut launch, "repos");
        assert_eq!(launch.ranked(), [1]);
        assert_eq!(launch.matched(0).expect("a highlight").ranges, [(0, 5)]);
    }

    #[test]
    fn the_label_match_is_preferred_over_the_detail_and_the_category() {
        let item = LaunchItem {
            id: LaunchId::Repository(PathBuf::from("/repo/desktop")),
            label: "Desktop".to_owned(),
            detail: "/repo/desktop".to_owned(),
            category: "Repository",
            shortcut: None,
        };
        let mut launch = QuickLaunch::open(vec![item]);
        typed(&mut launch, "desk");
        // The label's own bytes, not the path's.
        assert_eq!(launch.matched(0).expect("a highlight").ranges, [(0, 4)]);
    }

    #[test]
    fn a_query_that_matches_nothing_leaves_an_empty_list() {
        let mut launch = QuickLaunch::open(root_items());
        typed(&mut launch, "zzz");
        assert!(launch.ranked().is_empty());
        // The items are still all there, waiting for a query that finds them.
        assert_eq!(launch.items().len(), 4);
        assert_eq!(launch.selected(), 0);
        assert_eq!(launch.selected_item(), None);
        assert_eq!(launch.matched(0), None);
        assert_eq!(launch.key(Key::Enter), Outcome::Ignored);
        assert_eq!(launch.key(Key::Down), Outcome::Ignored);
        assert_eq!(launch.key(Key::Up), Outcome::Ignored);
        // Deleting the query brings the list back.
        assert_eq!(launch.key(Key::WordBackspace), Outcome::Changed);
        assert_eq!(launch.query(), "");
        assert_eq!(launch.ranked(), [0, 1, 2, 3]);
    }

    #[test]
    fn typing_narrows_the_list_to_what_the_query_reaches() {
        let mut launch = QuickLaunch::open(root_items());
        assert_eq!(
            typed(&mut launch, "kit"),
            [Outcome::Changed, Outcome::Changed, Outcome::Changed]
        );
        assert_eq!(launch.query(), "kit");
        // The action labels have no `k`; only the repository matches, by name.
        assert_eq!(launch.ranked(), [3]);
        assert_eq!(
            launch.selected_item().map(|item| item.label.as_str()),
            Some("kit")
        );
        assert_eq!(launch.matched(0).expect("a highlight").ranges, [(0, 3)]);
    }

    // --- the selection ---

    #[test]
    fn the_arrows_wrap_at_both_ends() {
        let mut launch = QuickLaunch::open(root_items());
        for expected in [1, 2, 3] {
            assert_eq!(launch.key(Key::Down), Outcome::Changed);
            assert_eq!(launch.selected(), expected);
        }
        // Off the bottom, back to the top.
        assert_eq!(launch.key(Key::Down), Outcome::Changed);
        assert_eq!(launch.selected(), 0);
        // Off the top, to the bottom.
        assert_eq!(launch.key(Key::Up), Outcome::Changed);
        assert_eq!(launch.selected(), 3);
        assert_eq!(launch.key(Key::Up), Outcome::Changed);
        assert_eq!(launch.selected(), 2);
    }

    #[test]
    fn a_single_item_has_nowhere_to_move_to() {
        let mut launch = QuickLaunch::open(vec![branch("main")]);
        assert_eq!(launch.key(Key::Down), Outcome::Ignored);
        assert_eq!(launch.key(Key::Up), Outcome::Ignored);
        assert_eq!(launch.selected(), 0);
        // A step bigger than the list still lands inside it.
        launch.move_selection(7);
        assert_eq!(launch.selected(), 0);
        launch.move_selection(i32::MIN);
        assert_eq!(launch.selected(), 0);
    }

    #[test]
    fn a_new_query_selects_the_first_hit_again() {
        let mut launch = QuickLaunch::open(root_items());
        typed(&mut launch, "e");
        assert_eq!(launch.ranked(), [0, 1, 2, 3]);
        assert_eq!(launch.key(Key::Down), Outcome::Changed);
        assert_eq!(launch.selected(), 1);
        assert_eq!(launch.key(Key::Char('k')), Outcome::Changed);
        assert_eq!(launch.query(), "ek");
        assert_eq!(launch.selected(), 0);
    }

    #[test]
    fn a_moved_caret_rerenders_and_leaves_the_selection_alone() {
        let mut launch = QuickLaunch::open(root_items());
        typed(&mut launch, "e");
        launch.key(Key::Down);
        launch.key(Key::Left);
        assert_eq!(launch.selected(), 1);
        assert_eq!(launch.ranked(), [0, 1, 2, 3]);
    }

    // --- the keys ---

    #[test]
    fn enter_returns_the_selected_item_and_shift_enter_too() {
        let mut launch = QuickLaunch::open(root_items());
        launch.key(Key::Down);
        let chosen = Outcome::Chosen(action("OpenManager", "Open Repository Manager", Some("⌘O")));
        assert_eq!(launch.key(Key::Enter), chosen.clone());
        // Choosing changes nothing: the view decides what happens next.
        assert_eq!(launch.selected(), 1);
        assert_eq!(launch.step(), &Step::Root);
        assert_eq!(launch.key(Key::Submit { backward: true }), chosen);
    }

    #[test]
    fn keys_that_edit_nothing_are_ignored() {
        let mut launch = QuickLaunch::open(root_items());
        assert_eq!(launch.key(Key::Unknown), Outcome::Ignored);
        // Copy is the field's business, and there is no selection to copy.
        assert_eq!(launch.key(Key::Copy), Outcome::Ignored);
        assert_eq!(launch.key(Key::Left), Outcome::Ignored);
        assert_eq!(launch.key(Key::Backspace), Outcome::Ignored);
        assert_eq!((launch.query(), launch.ranked()), ("", &[0, 1, 2, 3][..]));
        // The shifted arrows are the field's keys, not the list's.
        assert_eq!(launch.key(Key::SelectDown), Outcome::Ignored);
        assert_eq!(launch.selected(), 0);
    }

    #[test]
    fn a_paste_is_a_query_like_any_other() {
        let mut launch = QuickLaunch::open(root_items());
        assert_eq!(launch.key(Key::Paste("kit".to_owned())), Outcome::Changed);
        assert_eq!((launch.query(), launch.ranked()), ("kit", &[3][..]));
    }

    // --- the steps ---

    #[test]
    fn escape_at_the_root_closes_the_palette() {
        let mut launch = QuickLaunch::open(root_items());
        typed(&mut launch, "kit");
        assert_eq!(launch.key(Key::Escape), Outcome::Closed);
        assert_eq!(launch.step(), &Step::Root);
        // Closing is the view's doing; the model stays as it was.
        assert_eq!(launch.query(), "kit");
        assert_eq!(launch.ranked(), [3]);
    }

    #[test]
    fn show_parameter_replaces_the_list_and_clears_the_query() {
        let mut launch = QuickLaunch::open(root_items());
        typed(&mut launch, "mana");
        assert_eq!(launch.ranked(), [1]);
        launch.show_parameter(
            "Checkout",
            "Branch".to_owned(),
            vec![branch("main"), branch("kit")],
        );
        assert_eq!(
            launch.step(),
            &Step::Parameter {
                action: "Checkout",
                title: "Branch".to_owned(),
            }
        );
        // The query named the action; it means nothing for its parameters.
        assert_eq!(launch.query(), "");
        assert_eq!(launch.ranked(), [0, 1]);
        assert_eq!(launch.selected(), 0);
        assert_eq!(
            launch.items()[1].id,
            LaunchId::Branch("refs/heads/kit".to_owned())
        );
        // The new query ranks the parameters alone.
        typed(&mut launch, "ki");
        assert_eq!(launch.ranked(), [1]);
        assert_eq!(launch.key(Key::Enter), Outcome::Chosen(branch("kit")));
    }

    #[test]
    fn escape_inside_a_parameter_step_goes_back_to_the_root() {
        let mut launch = QuickLaunch::open(root_items());
        launch.show_parameter(
            "Checkout",
            "Branch".to_owned(),
            vec![branch("main"), branch("kit")],
        );
        typed(&mut launch, "ki");
        assert_eq!(launch.key(Key::Escape), Outcome::Back);
        assert_eq!(launch.step(), &Step::Root);
        assert_eq!(launch.ranked(), [0, 1, 2, 3]);
        assert_eq!(launch.items().len(), 4);
        // The parameter's query is gone with the step, so the root list is
        // whole.
        assert_eq!(launch.query(), "");
        assert_eq!(launch.selected(), 0);
        assert_eq!(
            launch.selected_item().map(|item| &item.id),
            Some(&LaunchId::Action("NewTab"))
        );
        // At the root again, Esc closes.
        assert_eq!(launch.key(Key::Escape), Outcome::Closed);
    }

    #[test]
    fn set_items_keeps_the_query_and_the_selection() {
        let mut launch = QuickLaunch::open(root_items());
        typed(&mut launch, "e");
        for _ in 0..3 {
            launch.key(Key::Down);
        }
        assert_eq!((launch.query(), launch.selected()), ("e", 3));
        launch.set_items(root_items());
        assert_eq!((launch.query(), launch.selected()), ("e", 3));
        assert_eq!(launch.ranked(), [0, 1, 2, 3]);
        // A list too short for the selection keeps the query and takes its
        // last item instead.
        launch.set_items(vec![
            repo("kit", "/repo/kit"),
            repo("kit-two", "/repo/kit-2"),
        ]);
        assert_eq!(
            (launch.query(), launch.selected(), launch.ranked()),
            ("e", 1, &[0, 1][..])
        );
        launch.set_items(vec![repo("kit", "/repo/kit")]);
        assert_eq!(
            (launch.query(), launch.selected(), launch.ranked()),
            ("e", 0, &[0][..])
        );
    }

    #[test]
    fn set_items_inside_a_parameter_step_waits_for_the_step_to_end() {
        let mut launch = QuickLaunch::open(root_items());
        launch.show_parameter("Checkout", "Branch".to_owned(), vec![branch("main")]);
        let fresh = vec![action("Refresh", "Refresh", Some("⌘R"))];
        launch.set_items(fresh.clone());
        // The parameter step is still on screen, ranking as it did.
        assert_eq!(launch.ranked(), [0]);
        assert_eq!(
            launch.items()[0].id,
            LaunchId::Branch("refs/heads/main".to_owned())
        );
        assert_eq!(
            launch.selected_item().map(|item| item.id.clone()),
            Some(LaunchId::Branch("refs/heads/main".to_owned()))
        );
        // Esc brings the root back, and the root is the new one.
        assert_eq!(launch.key(Key::Escape), Outcome::Back);
        assert_eq!(launch.items(), &fresh[..]);
        assert_eq!(launch.ranked(), [0]);
    }

    #[test]
    fn an_empty_palette_never_panics() {
        let mut launch = QuickLaunch::open(Vec::new());
        assert_eq!(launch.step(), &Step::Root);
        assert!(launch.ranked().is_empty());
        assert!(launch.items().is_empty());
        assert_eq!(launch.selected(), 0);
        assert_eq!(launch.selected_item(), None);
        assert_eq!(launch.matched(0), None);
        launch.move_selection(1);
        launch.move_selection(-1);
        assert_eq!(launch.selected(), 0);
        assert_eq!(launch.key(Key::Down), Outcome::Ignored);
        assert_eq!(launch.key(Key::Enter), Outcome::Ignored);
        assert_eq!(launch.key(Key::Escape), Outcome::Closed);
        // A parameter step over nothing is just as empty.
        launch.show_parameter("Checkout", "Branch".to_owned(), Vec::new());
        assert_eq!(launch.key(Key::Enter), Outcome::Ignored);
        assert_eq!(launch.key(Key::Escape), Outcome::Back);
        assert!(launch.ranked().is_empty());
    }
}
