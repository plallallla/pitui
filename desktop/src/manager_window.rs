//! The repository manager: a window of its own over the repository book,
//! with the list on the left — search, Recent, the groups and what is in no
//! group — and the selected repository on the right, with its summary and
//! the actions on it. Every Git call runs off the UI thread through
//! [`crate::git_io`]; the book itself is [`crate::manager::Manager`], which
//! lives in [`AppState`] so that it remembers every repository any window
//! opens, whether or not this window is on screen.
//!
//! The model owns its dialogs — the removal, the new repository, the new
//! group, the import — through [`Manager::pending`]; the ones it knows nothing
//! about, an alias, a move to a group, a group's renaming or deletion and the
//! folders to scan, are [`Dialog`] here. Either way at most one is open, and
//! Escape closes it before it touches anything else.

mod detail;
mod dialogs;
mod sidebar;

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Div, Entity, ExternalPaths, FocusHandle,
    Focusable, KeyDownEvent, Keystroke, PathPromptOptions, Render, ScrollHandle, Window, div,
    prelude::*, px,
};
use pitui_git::desktop::ScanLimits;

use crate::activity::{ActivityId, ActivityState, sanitize};
use crate::activity_jobs::PROGRESS_POLL;
use crate::app_state::{AppState, OpenHow};
use crate::git_io;
use crate::keys::{CloseTab, CycleFocus, CycleFocusBack, Escape, SelectNext, SelectPrev};
use crate::manager::{Manager, Notice, Pending, Row, now};
use crate::remote_dialogs::{test_failure, test_summary};
use crate::state;
use crate::tabs::WindowId;
use crate::text_input::{self, Key, Outcome, TextInput};
use crate::theme;

use dialogs::{Dialog, Fields};

pub(crate) struct ManagerWindow {
    pub(crate) app: Entity<AppState>,
    pub(crate) manager: Entity<Manager>,
    pub(crate) focus_handle: FocusHandle,
    /// The search field over the list; its text is the model's filter.
    search: TextInput,
    search_focus: FocusHandle,
    /// The list itself, so Tab has somewhere to go and the arrows have
    /// somewhere to come back to.
    list_focus: FocusHandle,
    /// Scrolls the selected row into view under the arrows.
    list_scroll: ScrollHandle,
    /// The summary on its way back, identified the way the model identifies it.
    in_flight: Option<(PathBuf, u64)>,
    /// The dialogs the model does not own.
    dialog: Option<Dialog>,
    /// The fields of the init and new-group dialogs, whose drafts the model
    /// keeps as plain strings.
    fields: Option<Fields>,
    alias_focus: FocusHandle,
    rename_focus: FocusHandle,
    /// The main window that asked for the clone dialog, where the clone opens
    /// once it landed; `None` when the manager itself asked.
    clone_open_in: Option<WindowId>,
    /// The clone activity whose progress the dialog shows, while it runs.
    clone_watched: Option<ActivityId>,
    /// The cancel flag of the connection test the clone dialog runs, if any.
    clone_test_cancel: Option<Arc<AtomicBool>>,
    /// Why the last folder picker failed, for a banner of this window.
    failure: Option<String>,
}

impl ManagerWindow {
    pub(crate) fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let manager = app.read(cx).manager();
        // The main windows record into the same book; the list follows them.
        cx.observe(&manager, |_, _, cx| cx.notify()).detach();
        Self {
            manager,
            app,
            focus_handle: cx.focus_handle(),
            search: TextInput::default(),
            search_focus: cx.focus_handle(),
            list_focus: cx.focus_handle(),
            list_scroll: ScrollHandle::new(),
            in_flight: None,
            dialog: None,
            fields: None,
            alias_focus: cx.focus_handle(),
            rename_focus: cx.focus_handle(),
            clone_open_in: None,
            clone_watched: None,
            clone_test_cancel: None,
            failure: None,
        }
    }

    pub(crate) fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    /// Whether a dialog is open over the list, of either owner.
    fn dialog_open(&self, cx: &App) -> bool {
        self.dialog.is_some() || self.manager.read(cx).pending().is_some()
    }
}

// The list.
impl ManagerWindow {
    /// Moves the selection by `delta` rows and scrolls the row into view.
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let moved = self
            .manager
            .update(cx, |manager, _| manager.move_selection(delta));
        if moved {
            self.scroll_to_selected(cx);
        }
        cx.notify();
    }

    /// Scrolls the list so the selected row is visible.
    fn scroll_to_selected(&self, cx: &App) {
        let manager = self.manager.read(cx);
        let Some(index) = manager.selected() else {
            return;
        };
        let child = sidebar::child_index(manager.rows(), index, sidebar::filtered(manager));
        self.list_scroll.scroll_to_item(child);
    }

    /// A click on row `index`: it becomes the selection, a group header opens
    /// or closes instead, and a double click opens the repository.
    fn row_clicked(
        &mut self,
        index: usize,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.list_focus.focus(window, cx);
        let group = match self.manager.read(cx).rows().get(index) {
            Some(Row::Group { path, .. }) => Some(path.clone()),
            _ => None,
        };
        if let Some(path) = group {
            self.manager.update(cx, |manager, _| {
                manager.select(index);
                manager.toggle_group(&path);
            });
            return;
        }
        self.manager.update(cx, |manager, _| manager.select(index));
        if count >= 2 {
            self.open_selected(OpenHow::FocusedWindow, cx);
        }
    }
}

// Opening, closing and the focus.
impl ManagerWindow {
    /// Opens the selected repository in a main window, the way `how` says.
    fn open_selected(&mut self, how: OpenHow, cx: &mut Context<Self>) {
        let request = self
            .manager
            .update(cx, |manager, _| manager.open_selected(now()));
        if let Some(request) = request {
            self.app
                .update(cx, |app, cx| app.open_from_manager(request.path, how, cx));
        }
    }

    /// Folders dropped on the window: the first opens as if it was double
    /// clicked.
    fn dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let request = self
            .manager
            .update(cx, |manager, _| manager.dropped(paths.0.to_vec(), now()));
        if let Some(request) = request {
            self.app.update(cx, |app, cx| {
                app.open_from_manager(request.path, OpenHow::FocusedWindow, cx)
            });
        }
    }

    /// Closes the window; the app forgets it so the next shortcut opens a
    /// fresh one.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.app.update(cx, |app, cx| app.manager_closed(cx));
        window.remove_window();
    }

    /// Tab: from the search field to the list and back; inside a dialog with
    /// fields, between them. A dialog without fields keeps the focus where it
    /// is.
    fn cycle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(fields) = &self.fields {
            match self.manager.read(cx).pending() {
                Some(Pending::Init(_)) => {
                    let to = if fields.init_name_focus.is_focused(window) {
                        fields.init_branch_focus.clone()
                    } else {
                        fields.init_name_focus.clone()
                    };
                    to.focus(window, cx);
                    return;
                }
                Some(Pending::NewGroup { .. }) => {
                    fields.group_name_focus.focus(window, cx);
                    return;
                }
                Some(Pending::Clone(_)) => {
                    let to = if fields.clone_url_focus.is_focused(window) {
                        fields.clone_name_focus.clone()
                    } else {
                        fields.clone_url_focus.clone()
                    };
                    to.focus(window, cx);
                    return;
                }
                _ => {}
            }
        }
        if self.dialog_open(cx) {
            return;
        }
        if self.search_focus.is_focused(window) {
            self.list_focus.focus(window, cx);
        } else {
            self.search_focus.focus(window, cx);
        }
    }
}

// The Git work.
impl ManagerWindow {
    /// Starts the summary the model is waiting for, one at a time; the answer
    /// lands in [`Manager::apply_summary`], which drops it unless it is still
    /// the one being waited for.
    fn pump(&mut self, cx: &mut Context<Self>) {
        if self.in_flight.is_some() {
            return;
        }
        let Some((path, generation)) = self.manager.read(cx).summary_request() else {
            return;
        };
        self.in_flight = Some((path.clone(), generation));
        let task = cx.background_spawn(git_io::summary(path.clone()));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            _ = this.update(cx, |view, cx| {
                view.in_flight = None;
                view.manager.update(cx, |manager, _| {
                    manager.apply_summary(path, generation, result)
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// The folders the picker returns, or a banner when it could not be read.
    fn pick_folders(
        &mut self,
        multiple: bool,
        prompt: &str,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Vec<PathBuf>, &mut Context<Self>) + 'static,
    ) {
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = match answer.await {
                Ok(Ok(picked)) => picked,
                Ok(Err(error)) => {
                    Self::picker_failed(&this, cx, &error.to_string());
                    return;
                }
                Err(error) => {
                    Self::picker_failed(&this, cx, &error.to_string());
                    return;
                }
            };
            let Some(picked) = picked else {
                return;
            };
            _ = this.update(cx, |view, cx| then(view, picked, cx));
        })
        .detach();
    }

    fn picker_failed(this: &gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp, error: &str) {
        let message = error.to_owned();
        _ = this.update(cx, |view, cx| {
            view.failure = Some(format!("Could not read the folder picker: {message}"));
            cx.notify();
        });
    }

    /// Add…: every folder picked is asked whether it is a repository, one
    /// discovery at a time, and the import dialog lists the answers.
    fn add(&mut self, cx: &mut Context<Self>) {
        self.pick_folders(true, "Add repositories", cx, |view, paths, cx| {
            let manager = view.manager.clone();
            cx.spawn(async move |this, cx| {
                let mut results = Vec::with_capacity(paths.len());
                for path in paths {
                    let verdict = cx
                        .background_spawn(git_io::discover(path.clone()))
                        .await
                        .map(|_| ())
                        .map_err(|failure| state::sanitize_failure(&failure.stderr));
                    results.push((path, verdict));
                }
                _ = this.update(cx, |_, cx| {
                    manager.update(cx, |manager, _| manager.start_add(results));
                    cx.notify();
                });
            })
            .detach();
        });
    }

    /// Locate…: points a repository that moved at the folder the user finds.
    fn locate(&mut self, old: PathBuf, cx: &mut Context<Self>) {
        self.pick_folders(
            false,
            "Locate the repository",
            cx,
            move |view, mut paths, cx| {
                if let Some(new) = paths.pop() {
                    view.manager.update(cx, |manager, _| {
                        manager.relocate(&old, new);
                    });
                }
            },
        );
    }

    /// Init…: the dialog, with the selected repository's folder as the place
    /// to create in when there is one.
    fn start_init(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self
            .manager
            .read(cx)
            .selected_path()
            .and_then(std::path::Path::parent)
            .map(PathBuf::from);
        self.manager
            .update(cx, |manager, _| manager.start_init(parent));
        let fields = Fields::new(cx);
        fields.init_name_focus.focus(window, cx);
        self.fields = Some(fields);
        cx.notify();
    }

    /// The folder to create the repository in, from the picker.
    fn choose_init_parent(&mut self, cx: &mut Context<Self>) {
        self.pick_folders(false, "Choose a folder", cx, |view, mut paths, cx| {
            let parent = paths.pop();
            view.manager
                .update(cx, |manager, _| manager.set_init_parent(parent));
        });
    }

    /// Create: `git init` on a background thread; the answer goes to
    /// [`Manager::finish_init`], which closes the dialog or keeps it open with
    /// Git's words in place.
    fn create_init(&mut self, cx: &mut Context<Self>) {
        let request = {
            let manager = self.manager.read(cx);
            if manager.init_in_flight() {
                None
            } else {
                Some(manager.init_request())
            }
        };
        let Some(Ok((path, options))) = request else {
            return;
        };
        self.manager
            .update(cx, |manager, _| manager.set_init_in_flight(true));
        let task = cx.background_spawn(git_io::init(path, options));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            _ = this.update(cx, |view, cx| {
                view.manager
                    .update(cx, |manager, _| manager.finish_init(result.as_ref(), now()));
                cx.notify();
            });
        })
        .detach();
    }

    /// Clone…: the dialog, over the directory the settings offer for clones.
    /// `open_in` is the main window that asked, where the clone opens once it
    /// landed; the manager itself passes `None`.
    pub(crate) fn start_clone(
        &mut self,
        open_in: Option<WindowId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let parent = self.app.read(cx).settings().clone_target();
        self.clone_open_in = open_in;
        self.manager
            .update(cx, |manager, _| manager.start_clone(Some(parent)));
        let fields = Fields::new(cx);
        fields.clone_url_focus.focus(window, cx);
        self.fields = Some(fields);
        cx.notify();
    }

    /// The folder to clone into, from the picker; the next clone offers the
    /// same folder.
    fn choose_clone_parent(&mut self, cx: &mut Context<Self>) {
        self.pick_folders(
            false,
            "Choose a folder to clone into",
            cx,
            |view, mut paths, cx| {
                let parent = paths.pop();
                view.app
                    .update(cx, |app, cx| app.set_clone_directory(parent.clone(), cx));
                view.manager
                    .update(cx, |manager, _| manager.set_clone_parent(parent));
            },
        );
    }

    /// Test: `ls-remote` on a background thread against the URL as typed, from
    /// the folder the clone would go into; the verdict lands in
    /// [`Manager::finish_clone_test`], in place, and the process is killed at
    /// the timeout or when the dialog is closed.
    fn test_clone(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self
            .manager
            .update(cx, |manager, _| manager.clone_test_request())
        else {
            return;
        };
        let cwd = self
            .manager
            .read(cx)
            .clone_draft()
            .and_then(|draft| draft.parent.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let cancel = Arc::new(AtomicBool::new(false));
        self.clone_test_cancel = Some(cancel.clone());
        let task = cx.background_spawn(git_io::test_url(cwd, url, cancel));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            _ = this.update(cx, |view, cx| {
                view.clone_test_cancel = None;
                let verdict = result.map_or_else(
                    |error| Err(test_failure(&error)),
                    |report| Ok(test_summary(&report)),
                );
                view.manager
                    .update(cx, |manager, _| manager.finish_clone_test(verdict));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Clone: the job is the app's — see [`AppState::clone_repo`] — so it
    /// outlives this window; the app brings its answer back to the model,
    /// which closes the dialog or keeps it open with Git's words. The draft
    /// shows the job's progress while it runs.
    fn create_clone(&mut self, cx: &mut Context<Self>) {
        let (url, target, cwd) = {
            let manager = self.manager.read(cx);
            if manager.clone_activity().is_some() {
                return;
            }
            let Ok((url, target)) = manager.clone_request() else {
                return;
            };
            let cwd = manager
                .clone_draft()
                .and_then(|draft| draft.parent.clone())
                .unwrap_or_else(|| PathBuf::from("."));
            (url, target, cwd)
        };
        // A test still running is no reason to wait: its verdict is dropped.
        self.stop_clone_test();
        let open_in = self.clone_open_in;
        let id = self
            .app
            .update(cx, |app, cx| app.clone_repo(cwd, url, target, open_in, cx));
        self.manager
            .update(cx, |manager, _| manager.set_clone_activity(Some(id)));
        cx.notify();
    }

    /// Kills the connection test of the clone dialog, if one runs; its answer
    /// is no longer wanted.
    fn stop_clone_test(&mut self) {
        if let Some(flag) = self.clone_test_cancel.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }

    /// Follows the clone activity the dialog waits for, so its progress line
    /// reaches the draft; one loop per activity, and none once it ended.
    fn watch_clone(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.manager.read(cx).clone_activity() else {
            self.clone_watched = None;
            return;
        };
        if self.clone_watched == Some(id) {
            return;
        }
        self.clone_watched = Some(id);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_POLL).await;
                if !this
                    .update(cx, |view, cx| view.clone_tick(cx))
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// One look at the clone activity: its last progress line into the draft,
    /// `false` once it ended — the app has told the model by then.
    fn clone_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.manager.read(cx).clone_activity() else {
            return false;
        };
        let Some(activity) = self.app.read(cx).activity().get(id) else {
            return false;
        };
        if activity.state.is_terminal() {
            return false;
        }
        let line = if activity.state == ActivityState::Queued {
            Some("Queued; waiting for a free slot…".to_owned())
        } else {
            activity.progress.as_ref().map(|progress| {
                let mut line = progress.phase.clone();
                if let Some(percent) = progress.percent {
                    line.push_str(&format!(" {percent}%"));
                }
                if let Some(detail) = &progress.detail {
                    line.push(' ');
                    line.push_str(detail);
                }
                sanitize(&line)
            })
        };
        self.manager
            .update(cx, |manager, _| manager.clone_progress(line));
        true
    }

    /// Scan: walks the chosen root on a background thread; the outcome lands
    /// in the import dialog that [`Manager::start_scan`] opened.
    fn start_scan(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Scan {
            selected: Some(root),
        }) = &self.dialog
        else {
            return;
        };
        let root = root.clone();
        self.dialog = None;
        let generation = self
            .manager
            .update(cx, |manager, _| manager.start_scan(root.clone()));
        let task = cx.background_spawn(git_io::scan(root, ScanLimits::default()));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            _ = this.update(cx, |view, cx| {
                view.manager
                    .update(cx, |manager, _| manager.apply_scan(generation, result));
                cx.notify();
            });
        })
        .detach();
    }
}

// The dialogs.
impl ManagerWindow {
    /// Escape, layer by layer: a dialog of this view, then one of the model,
    /// then the filter — and nothing while Git is creating a repository, since
    /// cancelling then would leave the folder on disk and out of the book.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.take().is_some() {
            self.list_focus.focus(window, cx);
            cx.notify();
            return;
        }
        let (in_flight, pending) = {
            let manager = self.manager.read(cx);
            (manager.init_in_flight(), manager.pending().is_some())
        };
        if in_flight {
            return;
        }
        if pending {
            // A clone in flight is stopped, not closed: the dialog stays until
            // the app says how it ended, and a second Escape changes nothing.
            if self.stop_clone(cx) {
                return;
            }
            self.stop_clone_test();
            self.manager
                .update(cx, |manager, _| manager.cancel_pending());
            self.fields = None;
            self.list_focus.focus(window, cx);
            cx.notify();
            return;
        }
        if !self.search.text().is_empty() {
            self.search.clear();
            self.manager.update(cx, |manager, _| manager.set_filter(""));
            cx.notify();
        }
    }

    /// Asks the clone of the open dialog to stop, when one runs: the activity
    /// gets the cancel, and the draft says so until the answer lands. `false`
    /// when no clone was running — or one was already asked to stop — so the
    /// dialog may close instead.
    fn stop_clone(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.manager.read(cx).clone_activity() else {
            return false;
        };
        // A stop already asked for is not asked for again; the dialog stays.
        if !self
            .manager
            .update(cx, |manager, _| manager.request_clone_cancel())
        {
            return true;
        }
        self.stop_clone_test();
        self.app.update(cx, |app, cx| app.cancel_activity(id, cx));
        cx.notify();
        true
    }

    /// Enter: the primary action of whatever is open, or the selected
    /// repository when nothing is.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        match self.dialog.as_ref() {
            Some(Dialog::Alias { .. }) => return self.save_alias(cx),
            Some(Dialog::RenameGroup { .. }) => return self.rename_group(cx),
            Some(Dialog::DeleteGroup { path, .. }) => {
                let path = path.clone();
                return self.delete_group(&path, cx);
            }
            Some(Dialog::Scan { .. }) => return self.start_scan(cx),
            // A group is chosen by clicking it; Enter picks none.
            Some(Dialog::MoveGroup) => return,
            None => {}
        }
        match self.manager.read(cx).pending() {
            Some(Pending::Remove { .. }) => self.confirm_model_dialog(cx),
            Some(Pending::NewGroup { .. }) => self.confirm_group(cx),
            Some(Pending::Init(_)) => self.create_init(cx),
            Some(Pending::Import(_)) => self.import(cx),
            Some(Pending::Clone(_)) => self.create_clone(cx),
            None => self.open_selected(OpenHow::FocusedWindow, cx),
        }
    }

    /// Performs the model's own dialog: the removal. The init and import
    /// dialogs have their own ways, so this is not called for them.
    fn confirm_model_dialog(&mut self, cx: &mut Context<Self>) {
        self.manager.update(cx, |manager, _| {
            manager.confirm_pending();
        });
        cx.notify();
    }

    /// The primary action of the new-group dialog: the model's own confirm,
    /// for a name that is not blank.
    fn confirm_group(&mut self, cx: &mut Context<Self>) {
        let named = matches!(
            self.manager.read(cx).pending(),
            Some(Pending::NewGroup { name, .. }) if !name.trim().is_empty()
        );
        if named {
            self.confirm_model_dialog(cx);
            self.fields = None;
        }
    }

    /// Import: adds every checked item; the model closes the dialog.
    fn import(&mut self, cx: &mut Context<Self>) {
        self.manager.update(cx, |manager, _| {
            manager.import_checked(now());
        });
        cx.notify();
    }

    /// Alias…: a field over the current alias; blank removes it.
    fn ask_alias(
        &mut self,
        path: PathBuf,
        alias: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut input = TextInput::default();
        if let Some(alias) = alias {
            input.set_text(&alias);
        }
        self.dialog = Some(Dialog::Alias { path, input });
        self.alias_focus.focus(window, cx);
        cx.notify();
    }

    fn save_alias(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Alias { path, input }) = &self.dialog else {
            return;
        };
        let alias = (!input.text().trim().is_empty()).then(|| input.text().trim().to_owned());
        let path = path.clone();
        self.manager.update(cx, |manager, _| {
            manager.set_alias(&path, alias);
        });
        self.dialog = None;
        cx.notify();
    }

    /// Move to Group…: every group by path, and no group at all.
    fn ask_move_group(&mut self, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::MoveGroup);
        cx.notify();
    }

    fn move_to_group(&mut self, group: Option<Vec<String>>, cx: &mut Context<Self>) {
        self.manager.update(cx, |manager, _| {
            manager.move_selected_to_group(group);
        });
        self.dialog = None;
        cx.notify();
    }

    /// New Group: under the selected group, or under the group the selected
    /// repository is in, or at the top level.
    fn ask_new_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = {
            let manager = self.manager.read(cx);
            match manager
                .selected()
                .and_then(|index| manager.rows().get(index))
            {
                Some(Row::Group { path, .. }) => Some(path.clone()),
                _ => manager.selected_entry().map(|entry| entry.group().to_vec()),
            }
        };
        self.manager
            .update(cx, |manager, _| manager.ask_new_group(parent));
        let fields = Fields::new(cx);
        fields.group_name_focus.focus(window, cx);
        self.fields = Some(fields);
        cx.notify();
    }

    /// Rename: the model refuses a blank name and a sibling's name; the
    /// dialog stays open and says why.
    fn rename_group(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::RenameGroup { path, name, error }) = &mut self.dialog else {
            return;
        };
        let (path, new_name) = (path.clone(), name.text().trim().to_owned());
        let renamed = self
            .manager
            .update(cx, |manager, _| manager.rename_group(&path, &new_name));
        if renamed {
            self.dialog = None;
        } else {
            *error = Some(rename_failure(&new_name));
        }
        cx.notify();
    }

    fn ask_rename_group(
        &mut self,
        path: Vec<String>,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut input = TextInput::default();
        input.set_text(name);
        self.dialog = Some(Dialog::RenameGroup {
            path,
            name: input,
            error: None,
        });
        self.rename_focus.focus(window, cx);
        cx.notify();
    }

    fn ask_delete_group(&mut self, path: Vec<String>, name: String, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::DeleteGroup { path, name });
        cx.notify();
    }

    /// The Rename button of the header at row `index`.
    fn rename_group_row(
        &mut self,
        path: Vec<String>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Row::Group { name, .. }) = self.manager.read(cx).rows().get(index) else {
            return;
        };
        let name = name.clone();
        self.ask_rename_group(path, &name, window, cx);
    }

    /// The Delete button of the header at row `index`.
    fn delete_group_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Row::Group { path, name, .. }) = self.manager.read(cx).rows().get(index) else {
            return;
        };
        let (path, name) = (path.clone(), name.clone());
        self.ask_delete_group(path, name, cx);
    }

    fn delete_group(&mut self, path: &[String], cx: &mut Context<Self>) {
        self.manager.update(cx, |manager, _| {
            manager.delete_group(path);
        });
        self.dialog = None;
        cx.notify();
    }

    /// Scan…: the folders to walk, the first of them highlighted.
    fn open_scan(&mut self, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::Scan {
            selected: self.manager.read(cx).book().source_roots().first().cloned(),
        });
        cx.notify();
    }

    fn select_root(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if let Some(Dialog::Scan { selected }) = &mut self.dialog {
            *selected = Some(root);
        }
        cx.notify();
    }

    fn remove_root(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.manager
            .update(cx, |manager, _| manager.remove_source_root(&root));
        if let Some(Dialog::Scan { selected }) = &mut self.dialog
            && selected.as_deref() == Some(root.as_path())
        {
            *selected = None;
        }
        cx.notify();
    }

    fn add_root(&mut self, cx: &mut Context<Self>) {
        self.pick_folders(
            false,
            "Choose a folder to scan",
            cx,
            |view, mut paths, cx| {
                let Some(path) = paths.pop() else {
                    return;
                };
                view.manager
                    .update(cx, |manager, _| manager.add_source_root(path.clone()));
                if let Some(Dialog::Scan { selected }) = &mut view.dialog {
                    *selected = Some(path);
                }
                cx.notify();
            },
        );
    }

    /// Closes the dialog of this view.
    fn close_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        cx.notify();
    }

    fn dismiss_failure(&mut self, cx: &mut Context<Self>) {
        self.failure = None;
        cx.notify();
    }

    /// Forgets the model dialogs' fields once no dialog needs them, so the
    /// next one starts empty.
    fn sync_fields(&mut self, cx: &mut Context<Self>) {
        let wanted = matches!(
            self.manager.read(cx).pending(),
            Some(Pending::Init(_)) | Some(Pending::NewGroup { .. }) | Some(Pending::Clone(_))
        );
        if !wanted {
            self.fields = None;
        } else if self.fields.is_none() {
            self.fields = Some(Fields::new(cx));
        }
    }
}

// The keys of the fields.
impl ManagerWindow {
    /// A key typed while the search field has the focus: every edit narrows
    /// the list, Enter opens the selection, Escape clears the filter, and the
    /// vertical arrows leave the field for the list.
    fn search_key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Some((key, outcome)) = edit(&mut self.search, keystroke, cx) else {
            return;
        };
        match outcome {
            Outcome::Ignored => {
                let delta = match key {
                    Key::Up => -1,
                    Key::Down => 1,
                    _ => return,
                };
                self.list_focus.focus(window, cx);
                self.step(delta, cx);
                cx.stop_propagation();
            }
            Outcome::Changed => {
                let text = self.search.text().to_owned();
                self.manager
                    .update(cx, |manager, _| manager.set_filter(&text));
                cx.notify();
                cx.stop_propagation();
            }
            Outcome::Submitted { .. } => {
                self.open_selected(OpenHow::FocusedWindow, cx);
                cx.stop_propagation();
            }
            Outcome::Escape => {
                self.search.clear();
                self.manager.update(cx, |manager, _| manager.set_filter(""));
                cx.notify();
                cx.stop_propagation();
            }
            Outcome::Copied(text) => {
                copy(cx, text);
                cx.notify();
                cx.stop_propagation();
            }
        }
    }

    /// A key typed while the alias field has the focus.
    fn alias_key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Alias { input, .. }) = &mut self.dialog else {
            return;
        };
        let Some((_, outcome)) = edit(input, keystroke, cx) else {
            return;
        };
        self.field_outcome(outcome, window, cx, Self::save_alias);
    }

    /// A key typed while the rename field has the focus.
    fn rename_key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::RenameGroup { name, .. }) = &mut self.dialog else {
            return;
        };
        let Some((_, outcome)) = edit(name, keystroke, cx) else {
            return;
        };
        self.field_outcome(outcome, window, cx, Self::rename_group);
    }

    /// A key typed while the name field of the init dialog has the focus.
    fn init_name_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((text, outcome)) = self.edit_init_field(InitField::Name, keystroke, cx) else {
            return;
        };
        if let Some(text) = &text {
            self.manager
                .update(cx, |manager, _| manager.set_init_name(text));
        }
        self.field_outcome(outcome, window, cx, Self::create_init);
    }

    /// A key typed while the branch field of the init dialog has the focus.
    fn init_branch_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((text, outcome)) = self.edit_init_field(InitField::Branch, keystroke, cx) else {
            return;
        };
        if let Some(text) = &text {
            self.manager
                .update(cx, |manager, _| manager.set_init_branch(text));
        }
        self.field_outcome(outcome, window, cx, Self::create_init);
    }

    /// A key typed while the name field of the new-group dialog has the focus.
    fn group_name_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((text, outcome)) = self.edit_init_field(InitField::Group, keystroke, cx) else {
            return;
        };
        if let Some(text) = &text {
            self.manager
                .update(cx, |manager, _| manager.set_group_name(text));
        }
        self.field_outcome(outcome, window, cx, Self::confirm_group);
    }

    /// A key typed while the URL field of the clone dialog has the focus.
    fn clone_url_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((text, outcome)) = self.edit_init_field(InitField::CloneUrl, keystroke, cx) else {
            return;
        };
        if let Some(text) = &text {
            self.manager
                .update(cx, |manager, _| manager.set_clone_url(text));
        }
        self.field_outcome(outcome, window, cx, Self::create_clone);
    }

    /// A key typed while the name field of the clone dialog has the focus.
    fn clone_name_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((text, outcome)) = self.edit_init_field(InitField::CloneName, keystroke, cx)
        else {
            return;
        };
        if let Some(text) = &text {
            self.manager
                .update(cx, |manager, _| manager.set_clone_name(text));
        }
        self.field_outcome(outcome, window, cx, Self::create_clone);
    }

    /// Applies `keystroke` to one field of the model's dialogs; the text comes
    /// back when the field changed, so the model gets it.
    fn edit_init_field(
        &mut self,
        field: InitField,
        keystroke: &Keystroke,
        cx: &App,
    ) -> Option<(Option<String>, Outcome)> {
        let input = self.fields.as_mut()?.input(field);
        let (_, outcome) = edit(input, keystroke, cx)?;
        let text = matches!(outcome, Outcome::Changed).then(|| input.text().to_owned());
        Some((text, outcome))
    }

    /// What a dialog's field does with an outcome: re-render, copy, run the
    /// dialog's primary action, or close the dialog on Escape.
    fn field_outcome(
        &mut self,
        outcome: Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
        submit: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        match outcome {
            Outcome::Ignored => return,
            Outcome::Submitted { .. } => submit(self, cx),
            Outcome::Escape => self.escape(window, cx),
            Outcome::Copied(text) => copy(cx, text),
            Outcome::Changed => {}
        }
        cx.notify();
        cx.stop_propagation();
    }
}

/// The fields of the model's dialogs, whose text lives in the model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InitField {
    Name,
    Branch,
    Group,
    CloneUrl,
    CloneName,
}

/// Applies `keystroke` to `input`; `None` for a key the field does not claim,
/// so the keystroke stays free for the window. The paste shortcut reads the
/// clipboard here and arrives as text.
fn edit(input: &mut TextInput, keystroke: &Keystroke, cx: &App) -> Option<(Key, Outcome)> {
    let key = if text_input::is_paste(keystroke) {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|text| !text.is_empty())
            .map(Key::Paste)?
    } else {
        match text_input::key_from_keystroke(keystroke) {
            Key::Unknown => return None,
            key => key,
        }
    };
    let outcome = input.key(key.clone());
    Some((key, outcome))
}

/// Puts the text a field copied on the clipboard.
fn copy(cx: &mut App, text: Option<String>) {
    if let Some(text) = text {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}

/// Why a group could not be renamed, in one sentence.
fn rename_failure(name: &str) -> String {
    if name.trim().is_empty() {
        "The name is blank.".to_owned()
    } else {
        "A group with that name already exists here.".to_owned()
    }
}

fn is_enter(keystroke: &Keystroke) -> bool {
    keystroke.key == "enter"
        && !(keystroke.modifiers.platform
            || keystroke.modifiers.control
            || keystroke.modifiers.shift)
}

impl Render for ManagerWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.pump(cx);
        self.sync_fields(cx);
        self.watch_clone(cx);
        let banners = banners(self, cx);
        let manager = self.manager.read(cx);
        let modal = dialogs::render(self, manager, window, cx);
        let over = self.dialog.is_some() || manager.pending().is_some();
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme::surface())
            .text_size(px(12.0))
            .line_height(px(17.0))
            .text_color(theme::text())
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(move |view, _: &SelectPrev, _, cx| {
                if !over {
                    view.step(-1, cx)
                }
            }))
            .on_action(cx.listener(move |view, _: &SelectNext, _, cx| {
                if !over {
                    view.step(1, cx)
                }
            }))
            .on_action(cx.listener(|view, _: &Escape, window, cx| view.escape(window, cx)))
            .on_action(cx.listener(|view, _: &CycleFocus, window, cx| view.cycle_focus(window, cx)))
            .on_action(
                cx.listener(|view, _: &CycleFocusBack, window, cx| view.cycle_focus(window, cx)),
            )
            .on_action(cx.listener(|view, _: &CloseTab, window, cx| view.close(window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if is_enter(&event.keystroke) {
                    view.confirm(cx);
                    cx.stop_propagation();
                }
            }))
            .on_drop(cx.listener(|view, paths: &ExternalPaths, _, cx| view.dropped(paths, cx)))
            .children(banners)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .child(sidebar::render(self, manager, window, cx))
                    .child(detail::render(manager, cx)),
            )
            .children(modal)
    }
}

impl Focusable for ManagerWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// What loading the book found, as one sentence per notice.
fn notice_text(notice: &Notice) -> String {
    match notice {
        Notice::Corrupt { kept: Some(kept) } => format!(
            "The repository list could not be read; its bytes were kept at {}",
            state::display_path(kept)
        ),
        Notice::Corrupt { kept: None } => "The repository list could not be read.".to_owned(),
        Notice::TooNew { found, supported } => format!(
            "The repository list was written by a newer pitui ({found}); this version reads {supported}. Nothing will be saved."
        ),
        Notice::ReadOnly => {
            "The repository list is read-only on this machine: changes last until pitui quits."
                .to_owned()
        }
        Notice::Repaired { skipped: 1 } => {
            "1 invalid entry was dropped from the repository list".to_owned()
        }
        Notice::Repaired { skipped } => {
            format!("{skipped} invalid entries were dropped from the repository list")
        }
    }
}

/// The banners over the body: what loading the book found, then why the last
/// save failed, then why the folder picker did.
fn banners(view: &ManagerWindow, cx: &mut Context<ManagerWindow>) -> Vec<AnyElement> {
    let manager = view.manager.read(cx);
    let mut banners = Vec::new();
    if let Some(notice) = manager.notice() {
        banners.push(
            banner(
                "manager-banner-notice",
                "REPOSITORY LIST",
                notice_text(notice),
                false,
                cx.listener(|view, _, _, cx| {
                    view.manager
                        .update(cx, |manager, _| manager.dismiss_notice());
                    cx.notify();
                }),
            )
            .into_any_element(),
        );
    }
    if let Some(failure) = manager.save_failure() {
        banners.push(
            banner(
                "manager-banner-save",
                "COULD NOT SAVE",
                failure.to_owned(),
                true,
                cx.listener(|view, _, _, cx| {
                    view.manager
                        .update(cx, |manager, _| manager.dismiss_save_failure());
                    cx.notify();
                }),
            )
            .into_any_element(),
        );
    }
    if let Some(failure) = view.failure.clone() {
        banners.push(
            banner(
                "manager-banner-picker",
                "COULD NOT OPEN",
                failure,
                true,
                cx.listener(|view, _, _, cx| view.dismiss_failure(cx)),
            )
            .into_any_element(),
        );
    }
    banners
}

/// One line of news over the body, with its Dismiss.
fn banner(
    id: &'static str,
    label: &'static str,
    message: String,
    danger: bool,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_3()
        .py_1()
        .border_b_1()
        .map(|this| {
            if danger {
                this.bg(theme::danger_soft())
                    .border_color(theme::danger().opacity(0.2))
            } else {
                this.bg(theme::notice_soft()).border_color(theme::border())
            }
        })
        .child(theme::caption(label).text_color(if danger {
            theme::danger()
        } else {
            theme::accent()
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(if danger {
                    theme::danger()
                } else {
                    theme::text()
                })
                .child(message),
        )
        .child(theme::button(id, "Dismiss", false, on_dismiss))
}

#[cfg(test)]
mod tests {
    use super::{is_enter, notice_text, rename_failure};
    use crate::manager::Notice;
    use gpui::Keystroke;

    #[test]
    fn a_plain_enter_confirms_and_a_modified_one_does_not() {
        assert!(is_enter(&Keystroke::parse("enter").expect("a keystroke")));
        for modified in ["cmd-enter", "ctrl-enter", "shift-enter"] {
            assert!(!is_enter(&Keystroke::parse(modified).expect("a keystroke")));
        }
    }

    #[test]
    fn every_notice_reads_as_one_sentence() {
        assert_eq!(
            notice_text(&Notice::Corrupt {
                kept: Some("/tmp/book.json".into())
            }),
            "The repository list could not be read; its bytes were kept at /tmp/book.json"
        );
        assert_eq!(
            notice_text(&Notice::Corrupt { kept: None }),
            "The repository list could not be read."
        );
        assert_eq!(
            notice_text(&Notice::TooNew {
                found: 3,
                supported: 2
            }),
            "The repository list was written by a newer pitui (3); this version reads 2. Nothing will be saved."
        );
        assert_eq!(
            notice_text(&Notice::ReadOnly),
            "The repository list is read-only on this machine: changes last until pitui quits."
        );
        assert_eq!(
            notice_text(&Notice::Repaired { skipped: 1 }),
            "1 invalid entry was dropped from the repository list"
        );
        assert_eq!(
            notice_text(&Notice::Repaired { skipped: 4 }),
            "4 invalid entries were dropped from the repository list"
        );
    }

    #[test]
    fn a_blank_rename_name_says_so() {
        assert_eq!(rename_failure("  "), "The name is blank.");
        assert_eq!(
            rename_failure("Core"),
            "A group with that name already exists here."
        );
    }
}
