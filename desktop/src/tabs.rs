//! Tabs and windows as plain data.
//!
//! A tab binds a discovered worktree to its own [`Session`]. Tab ids come from
//! one counter and are never reused, so a response that arrives after its tab
//! closed, or after the same worktree was reopened, can never land in another
//! tab. Windows are independent: switching, closing and reopening in one
//! leaves the others untouched. Moving a tab between windows keeps its id and
//! session, so responses already in flight still apply.

use std::path::PathBuf;

use pitui_git::GitFailure;
use pitui_git::desktop::{
    Comparison, Details, HistoryPage, Snapshot,
    discovery::{RepoId, Repository, WorktreeId},
};

use crate::state::{
    self, ComparisonRequest, DetailsRequest, Generation, Outcome, PageRequest, Pane, Session,
};

/// Closed tabs kept per window for reopening; older ones are forgotten.
const MAX_CLOSED: usize = 20;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TabId(u64);

impl TabId {
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WindowId(u64);

/// `<parent directory>/<name>` of `root`, the first disambiguation step when
/// two tabs show directories with the same name.
fn with_parent(root: &std::path::Path) -> String {
    let parent = root
        .parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        "{parent}{}{}",
        std::path::MAIN_SEPARATOR,
        state::repository_name(root)
    )
}

/// The worktree a tab shows: the identity Git resolved plus the root later
/// Git calls run in. Two keys are the same worktree when Git resolved the
/// same directories, however the roots are spelled.
#[derive(Clone, Debug)]
pub struct WorktreeKey {
    pub repo: RepoId,
    pub worktree: WorktreeId,
    pub root: PathBuf,
}

impl PartialEq for WorktreeKey {
    fn eq(&self, other: &Self) -> bool {
        self.repo == other.repo && self.worktree == other.worktree
    }
}

impl Eq for WorktreeKey {}

impl std::hash::Hash for WorktreeKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.repo.hash(state);
        self.worktree.hash(state);
    }
}

impl WorktreeKey {
    /// `None` for a bare repository, which has no worktree to show.
    pub fn from_repository(repository: &Repository) -> Option<Self> {
        Some(Self {
            repo: repository.repo_id(),
            worktree: repository.worktree_id(),
            root: repository.root.clone()?,
        })
    }

    /// Directory name of the worktree root, the default tab title.
    pub fn name(&self) -> String {
        state::repository_name(&self.root)
    }
}

#[derive(Clone, Debug)]
pub struct Tab {
    pub id: TabId,
    pub worktree: WorktreeKey,
    pub session: Session,
    /// Replaces the directory name in the strip once the user renames the tab.
    pub custom_title: Option<String>,
}

impl Tab {
    /// True while the loaded snapshot lists any working-tree change.
    pub fn is_dirty(&self) -> bool {
        self.session
            .snapshot()
            .is_some_and(|snapshot| !snapshot.changes.is_empty())
    }
}

/// Enough of a closed tab to reopen it later as a new tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClosedTab {
    pub worktree: WorktreeKey,
    pub custom_title: Option<String>,
    pub pane: Pane,
}

/// The tab strip of one window.
#[derive(Clone, Debug)]
pub struct TabbedWindow {
    id: WindowId,
    tabs: Vec<Tab>,
    active: Option<TabId>,
    /// Inactive tabs, most recently used first.
    recent: Vec<TabId>,
    /// Newest last.
    closed: Vec<ClosedTab>,
}

impl TabbedWindow {
    pub fn id(&self) -> WindowId {
        self.id
    }

    /// Tabs in strip order.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn active_id(&self) -> Option<TabId> {
        self.active
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tab(self.active?)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tab_mut(self.active?)
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    pub fn position(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// Makes `id` active and records the tab that was active as most recently
    /// used. Returns false for an unknown tab or one that is already active.
    pub fn activate(&mut self, id: TabId) -> bool {
        if self.active == Some(id) {
            return false;
        }
        if self.tab(id).is_none() {
            return false;
        }
        self.recent.retain(|recent| *recent != id);
        if let Some(current) = self.active {
            self.recent.insert(0, current);
        }
        self.active = Some(id);
        true
    }

    /// Switches to the most recently used tab when there is one.
    #[allow(dead_code)] // most-recently-used cycling joins once the strip has more than two tabs' worth of shortcuts
    pub fn activate_previous(&mut self) -> Option<TabId> {
        let previous = self.recent.first().copied()?;
        self.activate(previous).then_some(previous)
    }

    /// Moves a tab to `index` in the strip, clamped to the ends.
    /// Activates the tab `delta` positions away in the strip, wrapping around.
    pub fn activate_offset(&mut self, delta: isize) -> Option<TabId> {
        let len = self.tabs.len();
        if len == 0 {
            return None;
        }
        let current = self.active.and_then(|id| self.position(id)).unwrap_or(0) as isize;
        let id = self.tabs[(current + delta).rem_euclid(len as isize) as usize].id;
        self.activate(id);
        Some(id)
    }

    #[allow(dead_code)] // tab dragging arrives with the strip interactions
    pub fn move_tab_to(&mut self, id: TabId, index: usize) -> bool {
        let Some(from) = self.position(id) else {
            return false;
        };
        let tab = self.tabs.remove(from);
        let index = index.min(self.tabs.len());
        self.tabs.insert(index, tab);
        true
    }

    /// Replaces the directory name with `title`; `None` restores the default.
    #[allow(dead_code)] // inline renaming arrives with the strip interactions
    pub fn rename(&mut self, id: TabId, title: Option<String>) -> bool {
        let Some(tab) = self.tab_mut(id) else {
            return false;
        };
        tab.custom_title = title.filter(|title| !title.trim().is_empty());
        true
    }

    /// Title shown in the strip. Tabs that share a directory name with another
    /// tab are told apart by the parent directory, then by the full path.
    /// Custom titles are shown as given.
    pub fn title(&self, id: TabId) -> Option<String> {
        let tab = self.tab(id)?;
        if let Some(custom) = &tab.custom_title {
            return Some(custom.clone());
        }
        let base = tab.worktree.name();
        let others: Vec<&Tab> = self
            .tabs
            .iter()
            .filter(|other| other.id != id && other.custom_title.is_none())
            .collect();
        if !others.iter().any(|other| other.worktree.name() == base) {
            return Some(base);
        }
        let qualified = with_parent(&tab.worktree.root);
        if others
            .iter()
            .any(|other| with_parent(&other.worktree.root) == qualified)
        {
            return Some(state::display_path(&tab.worktree.root));
        }
        Some(qualified)
    }

    /// Closes a tab and remembers it for reopening. The tab to the right
    /// becomes active, else the last remaining tab.
    pub fn close(&mut self, id: TabId) -> Option<ClosedTab> {
        let tab = self.detach(id)?;
        let closed = ClosedTab {
            worktree: tab.worktree,
            custom_title: tab.custom_title,
            pane: tab.session.pane,
        };
        self.push_closed(closed.clone());
        Some(closed)
    }

    fn empty(id: WindowId) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            active: None,
            recent: Vec::new(),
            closed: Vec::new(),
        }
    }

    /// Appends a tab and makes it active.
    fn push(&mut self, tab: Tab) {
        let id = tab.id;
        self.tabs.push(tab);
        self.activate(id);
    }

    /// Removes a tab from the strip. If it was active, the tab that took its
    /// place becomes active, else the last tab.
    fn detach(&mut self, id: TabId) -> Option<Tab> {
        let index = self.position(id)?;
        let was_active = self.active == Some(id);
        let tab = self.tabs.remove(index);
        self.recent.retain(|recent| *recent != id);
        if was_active {
            self.active = None;
            if let Some(neighbour) = self.tabs.get(index).or_else(|| self.tabs.last()) {
                let neighbour = neighbour.id;
                self.activate(neighbour);
            }
        }
        Some(tab)
    }

    fn pop_closed(&mut self) -> Option<ClosedTab> {
        self.closed.pop()
    }

    fn push_closed(&mut self, closed: ClosedTab) {
        self.closed.push(closed);
        if self.closed.len() > MAX_CLOSED {
            self.closed.remove(0);
        }
    }
}

/// Every open window and the single source of tab and window ids.
#[derive(Clone, Debug)]
pub struct OpenWindows {
    windows: Vec<TabbedWindow>,
    focused: Option<WindowId>,
    next_id: u64,
}

impl OpenWindows {
    /// No window at all; the first one arrives through [`Self::open_window`]
    /// or [`Self::open_empty_window`].
    pub fn empty() -> Self {
        Self {
            windows: Vec::new(),
            focused: None,
            next_id: 0,
        }
    }

    /// Every window, in the order they were opened.
    pub fn ids(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.windows.iter().map(TabbedWindow::id)
    }

    /// The window that had the focus last, if any.
    pub fn focused_id(&self) -> Option<WindowId> {
        self.focused
    }

    #[cfg(test)]
    pub fn focused(&self) -> Option<&TabbedWindow> {
        self.window(self.focused?)
    }

    #[cfg(test)]
    pub fn focused_mut(&mut self) -> Option<&mut TabbedWindow> {
        let focused = self.focused?;
        self.window_mut(focused)
    }

    pub fn window(&self, id: WindowId) -> Option<&TabbedWindow> {
        self.windows.iter().find(|window| window.id == id)
    }

    pub fn window_mut(&mut self, id: WindowId) -> Option<&mut TabbedWindow> {
        self.windows.iter_mut().find(|window| window.id == id)
    }

    /// Brings `id` to the front; its active tab stays as it was.
    pub fn focus(&mut self, id: WindowId) -> bool {
        if self.window(id).is_none() {
            return false;
        }
        self.focused = Some(id);
        true
    }

    /// The window holding `tab`.
    pub fn find(&self, tab: TabId) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|window| window.tab(tab).is_some())
            .map(TabbedWindow::id)
    }

    pub fn tab(&self, tab: TabId) -> Option<&Tab> {
        self.window(self.find(tab)?)
            .and_then(|window| window.tab(tab))
    }

    pub fn tab_mut(&mut self, tab: TabId) -> Option<&mut Tab> {
        let window = self.find(tab)?;
        self.window_mut(window)
            .and_then(|window| window.tab_mut(tab))
    }

    /// Activates `tab` in whichever window holds it; see [`TabbedWindow::activate`].
    pub fn activate(&mut self, tab: TabId) -> bool {
        let Some(window) = self.find(tab) else {
            return false;
        };
        let Some(window) = self.window_mut(window) else {
            return false;
        };
        window.activate(tab)
    }

    /// Shows `worktree` in the focused window. A tab for it that is already
    /// open in any window is brought to the front instead of opening another.
    pub fn open(&mut self, worktree: WorktreeKey) -> Option<TabId> {
        let existing = self.windows.iter().find_map(|window| {
            window
                .tabs()
                .iter()
                .find(|tab| tab.worktree == worktree)
                .map(|tab| (window.id(), tab.id))
        });
        if let Some((window, tab)) = existing {
            self.focused = Some(window);
            self.window_mut(window)?.activate(tab);
            return Some(tab);
        }
        self.open_another(worktree)
    }

    /// Opens a second view of `worktree` in the focused window.
    pub fn open_another(&mut self, worktree: WorktreeKey) -> Option<TabId> {
        let window = self.focused?;
        self.insert(window, worktree, None)
    }

    /// Reopens the most recently closed tab of the focused window as a new
    /// tab with a new id.
    pub fn reopen_closed(&mut self) -> Option<TabId> {
        let window = self.focused?;
        let closed = self.window_mut(window)?.pop_closed()?;
        self.insert(window, closed.worktree.clone(), Some(&closed))
    }

    /// Closes a tab in whichever window holds it.
    pub fn close(&mut self, tab: TabId) -> Option<ClosedTab> {
        self.window_mut(self.find(tab)?)?.close(tab)
    }

    /// Applies a snapshot response to `tab` in whichever window holds it; a
    /// response for a tab that no longer exists is stale.
    pub fn apply_snapshot(
        &mut self,
        tab: TabId,
        generation: Generation,
        outcome: Result<Snapshot, GitFailure>,
    ) -> Outcome {
        match self.tab_mut(tab) {
            Some(tab) => tab.session.apply_snapshot(generation, outcome),
            None => Outcome::Stale,
        }
    }

    /// Applies a history page to `tab`; see [`Self::apply_snapshot`].
    pub fn apply_page(
        &mut self,
        tab: TabId,
        request: &PageRequest,
        outcome: Result<HistoryPage, GitFailure>,
    ) -> Outcome {
        match self.tab_mut(tab) {
            Some(tab) => tab.session.apply_page(request, outcome),
            None => Outcome::Stale,
        }
    }

    /// Applies a details response to `tab`; see [`Self::apply_snapshot`].
    pub fn apply_details(
        &mut self,
        tab: TabId,
        request: &DetailsRequest,
        outcome: Result<Details, GitFailure>,
    ) -> bool {
        self.tab_mut(tab)
            .is_some_and(|tab| tab.session.apply_details(request, outcome))
    }

    /// Applies a comparison response to `tab`; see [`Self::apply_snapshot`].
    pub fn apply_comparison(
        &mut self,
        tab: TabId,
        request: &ComparisonRequest,
        outcome: Result<Comparison, GitFailure>,
    ) -> bool {
        self.tab_mut(tab)
            .is_some_and(|tab| tab.session.apply_comparison(request, outcome))
    }

    /// Moves a tab to the end of another window and focuses that window. The
    /// tab keeps its id and session.
    #[allow(dead_code)] // tab dragging arrives with the strip interactions
    pub fn move_tab(&mut self, tab: TabId, to: WindowId) -> bool {
        let Some(from) = self.find(tab) else {
            return false;
        };
        if from == to {
            return false;
        }
        let Some(tab) = self.window_mut(from).and_then(|window| window.detach(tab)) else {
            return false;
        };
        let Some(destination) = self.window_mut(to) else {
            return false;
        };
        destination.push(tab);
        self.focused = Some(to);
        true
    }

    /// A new window with no tab, focused; the first repository opened lands in
    /// it.
    pub fn open_empty_window(&mut self) -> WindowId {
        self.next_id += 1;
        let id = WindowId(self.next_id);
        self.windows.push(TabbedWindow::empty(id));
        self.focused = Some(id);
        id
    }

    /// Removes a window whose native window closed. Its tabs become reopenable
    /// in the window that takes focus, the active one last so it reopens
    /// first; its own closed tabs go before those. Returns whether the window
    /// existed.
    pub fn window_closed(&mut self, id: WindowId) -> bool {
        let Some(index) = self.windows.iter().position(|window| window.id == id) else {
            return false;
        };
        let count = self.windows.len();
        if count == 1 {
            self.windows.clear();
            self.focused = None;
            return true;
        }
        let TabbedWindow {
            mut tabs,
            mut closed,
            active,
            ..
        } = self.windows.remove(index);
        // The window after the closed one, else the one before.
        let successor = index.min(count - 2);
        tabs.sort_by_key(|tab| active == Some(tab.id));
        closed.extend(tabs.into_iter().map(|tab| ClosedTab {
            worktree: tab.worktree,
            custom_title: tab.custom_title,
            pane: tab.session.pane,
        }));
        for tab in closed {
            self.windows[successor].push_closed(tab);
        }
        if self.focused == Some(id) {
            self.focused = Some(self.windows[successor].id);
        }
        true
    }

    fn new_tab(&mut self, worktree: WorktreeKey, closed: Option<&ClosedTab>) -> Tab {
        self.next_id += 1;
        let mut session = Session::initial(worktree.root.clone());
        session.show_pane(closed.map_or(Pane::History, |closed| closed.pane));
        Tab {
            id: TabId(self.next_id),
            worktree,
            session,
            custom_title: closed.and_then(|closed| closed.custom_title.clone()),
        }
    }

    fn insert(
        &mut self,
        window: WindowId,
        worktree: WorktreeKey,
        closed: Option<&ClosedTab>,
    ) -> Option<TabId> {
        self.window(window)?;
        let tab = self.new_tab(worktree, closed);
        let id = tab.id;
        self.window_mut(window)?.push(tab);
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_core::{CommitHash, GitPath, WorkingTreeChange};
    use pitui_git::desktop::{HistoryRow, discovery};

    fn window_with(worktree: WorktreeKey) -> OpenWindows {
        let mut windows = OpenWindows::empty();
        windows.open_empty_window();
        windows.open(worktree);
        windows
    }

    fn worktree(root: &str) -> WorktreeKey {
        let root = PathBuf::from(root);
        WorktreeKey {
            repo: RepoId::from_path(root.join(".git")),
            worktree: WorktreeId::from_path(root.join(".git")),
            root,
        }
    }

    fn row(oid: &str, parents: &[&str]) -> HistoryRow {
        HistoryRow {
            oid: CommitHash(oid.to_string()),
            parents: parents
                .iter()
                .map(|parent| CommitHash((*parent).to_string()))
                .collect(),
            author: "Ada Lovelace".into(),
            author_email: "ada@example.com".into(),
            date: "2026-12-20T10:00:00+00:00".into(),
            committer: "Ada Lovelace".into(),
            committer_email: "ada@example.com".into(),
            committer_date: "2026-12-20T10:00:00+00:00".into(),
            subject: "Add the analysis engine".into(),
            body: String::new(),
            decorations: String::new(),
        }
    }

    fn snapshot(root: &str, history: Vec<HistoryRow>, changes: Vec<WorkingTreeChange>) -> Snapshot {
        Snapshot {
            root: PathBuf::from(root),
            branch: Some("main".to_string()),
            head: history.first().map(|first| first.oid.clone()),
            branches: Vec::new(),
            tags: Vec::new(),
            history,
            tips: Vec::new(),
            changes,
            has_more: false,
            user_email: None,
            upstreams: Vec::new(),
        }
    }

    fn one_commit(root: &str, oid: &str) -> Result<Snapshot, GitFailure> {
        Ok(snapshot(root, vec![row(oid, &[])], Vec::new()))
    }

    fn change(index: char, worktree: char, path: &str) -> WorkingTreeChange {
        WorkingTreeChange {
            index_status: index,
            worktree_status: worktree,
            path: GitPath::from(path),
            old_path: None,
        }
    }

    fn details_with(message: &str) -> Details {
        Details {
            oid: CommitHash("a".into()),
            message: message.to_string(),
            author: "Ada Lovelace".into(),
            author_email: "ada@example.com".into(),
            author_date: "2026-12-20T10:00:00+00:00".into(),
            committer: "Ada Lovelace".into(),
            committer_email: "ada@example.com".into(),
            committer_date: "2026-12-20T10:00:00+00:00".into(),
            parents: Vec::new(),
            files: Vec::new(),
            parent: 0,
        }
    }

    fn active_id(windows: &OpenWindows) -> TabId {
        windows.focused().unwrap().active_id().unwrap()
    }

    fn order(window: &TabbedWindow) -> Vec<TabId> {
        window.tabs().iter().map(|tab| tab.id).collect()
    }

    #[test]
    fn opening_focuses_an_existing_tab_and_open_another_adds_one() {
        let a = worktree("/a");
        let mut windows = window_with(a.clone());
        let window = windows.focused_id().unwrap();
        let a_id = active_id(&windows);

        let b_id = windows.open(worktree("/b")).unwrap();
        assert_ne!(a_id, b_id);
        assert_eq!(active_id(&windows), b_id);

        assert_eq!(windows.open(a.clone()), Some(a_id));
        assert_eq!(active_id(&windows), a_id);
        assert_eq!(windows.focused().unwrap().tabs().len(), 2);

        let second_a = windows.open_another(a).unwrap();
        assert_ne!(second_a, a_id);
        assert_eq!(active_id(&windows), second_a);
        assert_eq!(windows.focused().unwrap().tabs().len(), 3);
        assert_eq!(windows.focused_id(), Some(window));
    }

    #[test]
    fn a_worktree_is_one_tab_however_its_root_is_spelled() {
        let mut windows = window_with(worktree("/pitui-test/repo"));
        let mut alias = worktree("/pitui-test/repo");
        alias.root = PathBuf::from("/pitui-test/repo/./");
        assert_eq!(windows.open(alias).unwrap(), active_id(&windows));
        assert_eq!(windows.focused().unwrap().tabs().len(), 1);
    }

    #[test]
    fn ids_are_never_reused() {
        let mut windows = window_with(worktree("/a"));
        let b = windows.open(worktree("/b")).unwrap();
        assert!(windows.close(b).is_some());

        let reopened = windows.reopen_closed().unwrap();
        assert_ne!(reopened, b);
        assert_eq!(windows.focused().unwrap().closed.len(), 0);
        assert!(windows.close(b).is_none(), "the old id stays invalid");
    }

    #[test]
    fn activation_history_goes_back_to_the_previous_tab() {
        let mut windows = window_with(worktree("/a"));
        let a = active_id(&windows);
        let b = windows.open(worktree("/b")).unwrap();
        let c = windows.open(worktree("/c")).unwrap();
        let window = windows.focused_mut().unwrap();
        assert!(!window.activate(c), "already active");
        assert!(!window.activate(TabId(u64::MAX)), "unknown tab");
        assert_eq!(window.activate_previous(), Some(b));
        assert_eq!(window.activate_previous(), Some(c));
        assert_eq!(window.activate_previous(), Some(b));
        assert!(window.activate(a));
        assert_eq!(window.activate_previous(), Some(b));
        assert_eq!(
            window.activate_previous(),
            Some(a),
            "a is the most recent before b"
        );
    }

    #[test]
    fn cycling_steps_through_the_strip_and_wraps_around() {
        let mut windows = window_with(worktree("/a"));
        let a = active_id(&windows);
        let b = windows.open(worktree("/b")).unwrap();
        let c = windows.open(worktree("/c")).unwrap();
        assert_eq!(order(windows.focused().unwrap()), vec![a, b, c]);

        assert_eq!(windows.focused_mut().unwrap().activate_offset(1), Some(a));
        assert_eq!(windows.focused_mut().unwrap().activate_offset(1), Some(b));
        assert_eq!(windows.focused_mut().unwrap().activate_offset(-1), Some(a));
        assert_eq!(windows.focused_mut().unwrap().activate_offset(-1), Some(c));
        assert_eq!(windows.focused_mut().unwrap().activate_offset(4), Some(a));

        windows.close(a);
        windows.close(b);
        windows.close(c);
        assert_eq!(windows.focused_mut().unwrap().activate_offset(1), None);
    }

    #[test]
    fn closing_prefers_the_right_neighbour_then_the_last_tab() {
        let mut windows = window_with(worktree("/a"));
        let a = active_id(&windows);
        let b = windows.open(worktree("/b")).unwrap();
        let c = windows.open(worktree("/c")).unwrap();
        let d = windows.open(worktree("/d")).unwrap();
        windows.focused_mut().unwrap().activate(b);

        windows.close(b);
        assert_eq!(active_id(&windows), c);
        windows.close(c);
        assert_eq!(active_id(&windows), d);
        windows.close(d);
        assert_eq!(active_id(&windows), a);
        windows.close(a);
        assert_eq!(windows.focused().unwrap().active_id(), None);
        assert!(windows.close(a).is_none());
        assert_eq!(windows.reopen_closed().unwrap(), active_id(&windows));
    }

    #[test]
    fn reordering_tabs_keeps_the_active_tab() {
        let mut windows = window_with(worktree("/a"));
        let a = active_id(&windows);
        let b = windows.open(worktree("/b")).unwrap();
        let c = windows.open(worktree("/c")).unwrap();
        let window = windows.focused_mut().unwrap();
        assert!(window.activate(b));

        assert!(window.move_tab_to(c, 0));
        assert_eq!(order(window), vec![c, a, b]);
        assert!(window.move_tab_to(a, usize::MAX));
        assert_eq!(order(window), vec![c, b, a]);
        assert_eq!(window.active_id(), Some(b));
        assert!(!window.move_tab_to(TabId(u64::MAX), 0));
        assert_eq!(order(window), vec![c, b, a]);
    }

    #[test]
    fn reopening_restores_the_pane_and_the_custom_title() {
        let mut windows = window_with(worktree("/a"));
        let b = windows.open(worktree("/b")).unwrap();
        {
            let window = windows.focused_mut().unwrap();
            assert!(window.rename(b, Some("   ".into())));
            assert_eq!(
                window.tab(b).unwrap().custom_title,
                None,
                "blank restores the default"
            );
            assert!(window.rename(b, Some("wip".into())));
            window.tab_mut(b).unwrap().session.show_pane(Pane::Changes);
        }
        windows.close(b);
        let reopened = windows.reopen_closed().unwrap();
        let window = windows.focused().unwrap();
        assert_eq!(window.title(reopened).as_deref(), Some("wip"));
        assert_eq!(window.tab(reopened).unwrap().session.pane, Pane::Changes);
    }

    #[test]
    fn same_named_worktrees_are_told_apart_by_parent_then_full_path() {
        let sep = std::path::MAIN_SEPARATOR;
        let a_root = PathBuf::from("/pitui-test/one/pitui");
        let a = worktree("/pitui-test/one/pitui");
        let mut windows = window_with(a.clone());
        let a_id = active_id(&windows);
        assert_eq!(
            windows.focused().unwrap().title(a_id).as_deref(),
            Some("pitui")
        );

        let b_id = windows.open(worktree("/pitui-test/two/pitui")).unwrap();
        let window = windows.focused().unwrap();
        assert_eq!(window.title(a_id), Some(format!("one{sep}pitui")));
        assert_eq!(window.title(b_id), Some(format!("two{sep}pitui")));

        let a2 = windows.open_another(a).unwrap();
        let window = windows.focused().unwrap();
        assert_eq!(window.title(a_id), Some(state::display_path(&a_root)));
        assert_eq!(window.title(a2), Some(state::display_path(&a_root)));
        assert_eq!(window.title(b_id), Some(format!("two{sep}pitui")));

        windows
            .focused_mut()
            .unwrap()
            .rename(a_id, Some("pitui".into()));
        assert_eq!(
            windows.focused().unwrap().title(a_id).as_deref(),
            Some("pitui"),
            "custom titles are shown as given"
        );
    }

    #[test]
    fn a_late_response_for_a_closed_tab_never_lands_in_its_replacement() {
        let a = worktree("/a");
        let mut windows = window_with(a.clone());
        let a_id = active_id(&windows);
        let a_load = windows
            .tab_mut(a_id)
            .unwrap()
            .session
            .begin_load(a.root.clone());
        windows.close(a_id);

        let b_id = windows.open(worktree("/b")).unwrap();
        let b_root = windows.tab(b_id).unwrap().worktree.root.clone();
        let b_load = windows
            .tab_mut(b_id)
            .unwrap()
            .session
            .begin_load(b_root.clone());

        assert_eq!(
            windows.apply_snapshot(a_id, a_load.generation, one_commit("/a", "a1")),
            Outcome::Stale
        );
        assert!(windows.tab(b_id).unwrap().session.snapshot().is_none());
        assert!(windows.tab(b_id).unwrap().session.is_loading());

        let a2 = windows.open_another(a.clone()).unwrap();
        let a2_load = windows
            .tab_mut(a2)
            .unwrap()
            .session
            .begin_load(a.root.clone());
        assert_eq!(a_load, a2_load, "generations of different tabs coincide");
        assert_eq!(
            windows.apply_snapshot(a_id, a_load.generation, one_commit("/a", "a1")),
            Outcome::Stale
        );
        assert!(windows.tab(a2).unwrap().session.snapshot().is_none());

        assert_eq!(
            windows.apply_snapshot(b_id, b_load.generation, one_commit("/b", "b1")),
            Outcome::Applied { replaced: true }
        );
        assert_eq!(
            windows.apply_snapshot(a2, a2_load.generation, one_commit("/a", "a1")),
            Outcome::Applied { replaced: true }
        );
        let selected =
            |windows: &OpenWindows, tab| windows.tab(tab).unwrap().session.selected_oid().cloned();
        assert_eq!(selected(&windows, b_id), Some(CommitHash("b1".into())));
        assert_eq!(selected(&windows, a2), Some(CommitHash("a1".into())));
    }

    #[test]
    fn a_details_response_for_a_closed_tab_is_dropped() {
        let mut windows = window_with(worktree("/a"));
        let a_id = active_id(&windows);
        let load = windows
            .tab_mut(a_id)
            .unwrap()
            .session
            .begin_load(PathBuf::from("/a"));
        windows.apply_snapshot(a_id, load.generation, one_commit("/a", "a1"));
        let request = windows
            .tab_mut(a_id)
            .unwrap()
            .session
            .begin_details(CommitHash("a1".into()));

        windows.close(a_id);
        assert!(!windows.apply_details(a_id, &request, Ok(details_with("a1"))));
        let reopened = windows.reopen_closed().unwrap();
        assert!(!windows.apply_details(reopened, &request, Ok(details_with("a1"))));
    }

    #[test]
    fn moving_a_tab_keeps_its_session_and_in_flight_responses() {
        let a = worktree("/a");
        let mut windows = window_with(a.clone());
        let first = windows.focused_id().unwrap();
        let a_id = active_id(&windows);
        let load = windows
            .tab_mut(a_id)
            .unwrap()
            .session
            .begin_load(a.root.clone());
        windows.apply_snapshot(
            a_id,
            load.generation,
            Ok(snapshot(
                "/a",
                vec![row("a1", &[]), row("a2", &["a1"])],
                Vec::new(),
            )),
        );
        windows.tab_mut(a_id).unwrap().session.select(Some(1));
        let request = windows
            .tab_mut(a_id)
            .unwrap()
            .session
            .begin_details(CommitHash("a2".into()));

        let second = windows.open_empty_window();
        windows.open(worktree("/b")).unwrap();
        assert!(!windows.move_tab(a_id, first), "already there");
        assert!(windows.move_tab(a_id, second));
        assert_eq!(windows.find(a_id), Some(second));
        assert_eq!(windows.window(first).unwrap().tabs().len(), 0);
        assert_eq!(windows.focused_id(), Some(second));
        assert_eq!(windows.window(second).unwrap().active_id(), Some(a_id));
        assert!(windows.apply_details(a_id, &request, Ok(details_with("a2"))));

        let refresh = windows
            .tab_mut(a_id)
            .unwrap()
            .session
            .begin_load(a.root.clone());
        assert!(windows.move_tab(a_id, first));
        assert_eq!(windows.find(a_id), Some(first));
        assert_eq!(windows.focused_id(), Some(first));
        assert_eq!(
            windows.window(second).unwrap().tabs().len(),
            1,
            "the tab it was opened with stays"
        );
        assert_eq!(
            windows.apply_snapshot(
                a_id,
                refresh.generation,
                Ok(snapshot(
                    "/a",
                    vec![row("a3", &["a2"]), row("a2", &["a1"]), row("a1", &[])],
                    Vec::new(),
                ))
            ),
            Outcome::Applied { replaced: false }
        );
        let session = &windows.tab(a_id).unwrap().session;
        assert_eq!(session.selected_oid(), Some(&CommitHash("a2".into())));
        assert_eq!(
            session.snapshot().unwrap().history[0].oid,
            CommitHash("a3".into())
        );
    }

    #[test]
    fn windows_do_not_affect_each_other() {
        let mut windows = window_with(worktree("/a"));
        let first = windows.focused_id().unwrap();
        let a = active_id(&windows);
        let second = windows.open_empty_window();
        let b = windows.open(worktree("/b")).unwrap();
        let c = windows.open(worktree("/c")).unwrap();
        assert_eq!(windows.window(first).unwrap().active_id(), Some(a));

        windows.close(c);
        assert_eq!(windows.window(first).unwrap().closed.len(), 0);
        assert_eq!(windows.window(second).unwrap().closed.len(), 1);

        assert!(windows.focus(first));
        assert_eq!(windows.reopen_closed(), None, "acts on the focused window");
        assert!(windows.focus(second));
        let reopened = windows.reopen_closed().unwrap();
        assert_eq!(windows.find(reopened), Some(second));
        assert_eq!(order(windows.window(second).unwrap()), vec![b, reopened]);
        assert_eq!(order(windows.window(first).unwrap()), vec![a]);
        assert!(!windows.focus(WindowId(u64::MAX)));
        assert_eq!(windows.ids().count(), 2);
    }

    #[test]
    fn closing_a_window_makes_its_tabs_reopenable_in_the_next_window() {
        let mut windows = window_with(worktree("/a"));
        let first = windows.focused_id().unwrap();
        let b = windows.open(worktree("/b")).unwrap();
        windows
            .focused_mut()
            .unwrap()
            .rename(b, Some("kept".into()));
        let second = windows.open_empty_window();
        windows.open(worktree("/c")).unwrap();
        let d = windows.open_another(worktree("/d")).unwrap();
        assert_eq!(windows.focused_id(), Some(second));
        assert_eq!(active_id(&windows), d);

        assert!(!windows.window_closed(WindowId(u64::MAX)));
        assert!(windows.window_closed(second));
        assert_eq!(windows.ids().count(), 1);
        assert_eq!(windows.focused_id(), Some(first));
        assert_eq!(windows.window(first).unwrap().closed.len(), 2);

        assert!(windows.tab(b).is_some(), "b is still open");
        assert_eq!(active_id(&windows), b);
        assert_eq!(order(windows.window(first).unwrap()).len(), 2);
        windows.close(b);
        assert_eq!(windows.window(first).unwrap().closed.len(), 3);

        let reopened_b = windows.reopen_closed().unwrap();
        assert_eq!(
            windows.focused().unwrap().title(reopened_b).as_deref(),
            Some("kept")
        );
        let reopened_d = windows.reopen_closed().unwrap();
        assert_eq!(windows.tab(reopened_d).unwrap().worktree, worktree("/d"));
        let reopened_c = windows.reopen_closed().unwrap();
        assert_eq!(windows.tab(reopened_c).unwrap().worktree, worktree("/c"));
        assert_eq!(windows.reopen_closed(), None);

        assert!(
            windows.window_closed(first),
            "the last window goes with its window"
        );
        assert_eq!(windows.ids().count(), 0);
        assert_eq!(windows.focused_id(), None);
        assert_eq!(windows.reopen_closed(), None);
    }

    #[test]
    fn an_empty_window_takes_the_first_repository_and_its_close_is_final() {
        let mut windows = OpenWindows::empty();
        assert_eq!(windows.ids().count(), 0);
        assert_eq!(windows.focused_id(), None);
        assert_eq!(windows.open(worktree("/a")), None);

        let first = windows.open_empty_window();
        assert_eq!(windows.focused_id(), Some(first));
        assert_eq!(windows.window(first).unwrap().tabs().len(), 0);
        assert_eq!(windows.window(first).unwrap().active_id(), None);
        assert_eq!(windows.reopen_closed(), None);

        let a = windows.open(worktree("/a")).unwrap();
        assert_eq!(windows.find(a), Some(first));
        assert_eq!(windows.window(first).unwrap().tabs().len(), 1);
        windows.close(a);
        assert_eq!(windows.window(first).unwrap().tabs().len(), 0);

        let second = windows.open_empty_window();
        assert_eq!(windows.focused_id(), Some(second));
        let b = windows.open(worktree("/b")).unwrap();
        assert_eq!(windows.find(b), Some(second));

        assert!(!windows.activate(a), "a closed tab is not activated");
        windows.open(worktree("/other")).unwrap();
        assert!(windows.activate(b), "b sits in the second window");
        assert_eq!(
            windows.focused_id(),
            Some(second),
            "activation keeps the focused window"
        );
        assert_eq!(windows.window(first).unwrap().active_id(), None);
        assert!(windows.window_closed(first));
        assert_eq!(windows.ids().count(), 1);
        assert_eq!(windows.focused_id(), Some(second));
    }

    #[test]
    fn closed_tabs_are_bounded_and_the_oldest_are_forgotten() {
        let mut windows = window_with(worktree("/0"));
        for index in 0..=25 {
            let id = windows.open(worktree(&format!("/{index}"))).unwrap();
            windows.close(id);
        }
        assert_eq!(windows.focused().unwrap().closed.len(), MAX_CLOSED);

        let mut roots = Vec::new();
        while let Some(id) = windows.reopen_closed() {
            roots.push(windows.tab(id).unwrap().worktree.root.clone());
        }
        assert_eq!(roots.len(), MAX_CLOSED);
        assert_eq!(roots[0], PathBuf::from("/25"));
        assert_eq!(roots[MAX_CLOSED - 1], PathBuf::from("/6"));
        assert_eq!(windows.reopen_closed(), None);
    }

    #[test]
    fn a_tab_is_dirty_while_its_snapshot_lists_changes() {
        let mut windows = window_with(worktree("/a"));
        let a = active_id(&windows);
        assert!(!windows.tab(a).unwrap().is_dirty());

        let load = windows
            .tab_mut(a)
            .unwrap()
            .session
            .begin_load(PathBuf::from("/a"));
        windows.apply_snapshot(
            a,
            load.generation,
            Ok(snapshot(
                "/a",
                vec![row("a1", &[])],
                vec![change('M', ' ', "src/main.rs")],
            )),
        );
        assert!(windows.tab(a).unwrap().is_dirty());

        let load = windows
            .tab_mut(a)
            .unwrap()
            .session
            .begin_load(PathBuf::from("/a"));
        windows.apply_snapshot(a, load.generation, one_commit("/a", "a1"));
        assert!(!windows.tab(a).unwrap().is_dirty());
    }

    #[test]
    fn a_bare_repository_has_no_worktree_to_show() {
        let bare = Repository {
            root: None,
            git_dir: PathBuf::from("/pitui-test/bare.git"),
            common_dir: PathBuf::from("/pitui-test/bare.git"),
            object_format: discovery::ObjectFormat::Sha1,
            head: discovery::Head::Detached(CommitHash("a1".into())),
        };
        assert!(WorktreeKey::from_repository(&bare).is_none());

        let checkout = Repository {
            root: Some(PathBuf::from("/pitui-test/repo")),
            git_dir: PathBuf::from("/pitui-test/repo/.git"),
            common_dir: PathBuf::from("/pitui-test/repo/.git"),
            ..bare
        };
        let key = WorktreeKey::from_repository(&checkout).unwrap();
        assert_eq!(key, worktree("/pitui-test/repo"));
        assert_eq!(key.name(), "repo");
    }
}
