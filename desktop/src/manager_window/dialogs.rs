//! The dialogs of the manager, each a card over a dimmed window: the ones the
//! model owns — removing a repository, creating one, creating a group,
//! importing what a scan or the picker found — and the ones it does not, kept
//! in [`Dialog`]: an alias, a move to a group, a group's renaming or deletion,
//! and the folders to scan. Cancel and Escape close any of them; Enter runs
//! its primary action, which [`ManagerWindow::confirm`] picks.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, FontWeight, SharedString, Stateful,
    Window, div, prelude::*, px,
};

use crate::config::Group;
use crate::manager::{INIT_TEMPLATES, ImportDraft, ImportVerdict, InitDraft, Manager, Pending};
use crate::remote_dialogs::{CloneDraft, ClonePhase};
use crate::state::{display_path, repository_name};
use crate::text_input::TextInput;
use crate::theme;

use super::{InitField, ManagerWindow};

/// A dialog the model knows nothing about; at most one is open.
pub(super) enum Dialog {
    /// The alias of the repository at `path`; a blank field removes it.
    Alias { path: PathBuf, input: TextInput },
    /// Where to move the selected repository, listed from the book.
    MoveGroup,
    /// A new name for the group at `path`, and why the last one was refused.
    RenameGroup {
        path: Vec<String>,
        name: TextInput,
        error: Option<String>,
    },
    /// "Delete this group?" — nothing leaves the disk.
    DeleteGroup { path: Vec<String>, name: String },
    /// The source roots to scan, one of them highlighted.
    Scan { selected: Option<PathBuf> },
}

/// The fields of the init and new-group dialogs: the model keeps their text
/// as plain strings, so the editing state lives here and the text goes over
/// with every change.
pub(super) struct Fields {
    pub(super) init_name: TextInput,
    pub(super) init_name_focus: gpui::FocusHandle,
    pub(super) init_branch: TextInput,
    pub(super) init_branch_focus: gpui::FocusHandle,
    pub(super) group_name: TextInput,
    pub(super) group_name_focus: gpui::FocusHandle,
    pub(super) clone_url: TextInput,
    pub(super) clone_url_focus: gpui::FocusHandle,
    pub(super) clone_name: TextInput,
    pub(super) clone_name_focus: gpui::FocusHandle,
}

impl Fields {
    pub(super) fn new(cx: &mut Context<ManagerWindow>) -> Self {
        Self {
            init_name: TextInput::default(),
            init_name_focus: cx.focus_handle(),
            init_branch: TextInput::default(),
            init_branch_focus: cx.focus_handle(),
            group_name: TextInput::default(),
            group_name_focus: cx.focus_handle(),
            clone_url: TextInput::default(),
            clone_url_focus: cx.focus_handle(),
            clone_name: TextInput::default(),
            clone_name_focus: cx.focus_handle(),
        }
    }

    /// The field a keystroke is for.
    pub(super) fn input(&mut self, field: InitField) -> &mut TextInput {
        match field {
            InitField::Name => &mut self.init_name,
            InitField::Branch => &mut self.init_branch,
            InitField::Group => &mut self.group_name,
            InitField::CloneUrl => &mut self.clone_url,
            InitField::CloneName => &mut self.clone_name,
        }
    }
}

/// The open dialog, over a dimmed window; `None` when none is.
pub(super) fn render(
    view: &ManagerWindow,
    manager: &Manager,
    window: &Window,
    cx: &Context<ManagerWindow>,
) -> Option<AnyElement> {
    let card = match &view.dialog {
        Some(Dialog::Alias { path, input }) => alias_card(view, manager, path, input, window, cx),
        Some(Dialog::MoveGroup) => move_group_card(manager, cx),
        Some(Dialog::RenameGroup { path, name, error }) => {
            rename_group_card(view, path, name, error, window, cx)
        }
        Some(Dialog::DeleteGroup { path, name }) => delete_group_card(path, name, cx),
        Some(Dialog::Scan { selected }) => scan_card(manager, selected, cx),
        None => match manager.pending() {
            Some(Pending::Remove { name, .. }) => remove_card(name, cx),
            Some(Pending::Init(draft)) => init_card(view, manager, draft, window, cx),
            Some(Pending::NewGroup { parent, name }) => {
                new_group_card(view, parent, name, window, cx)
            }
            Some(Pending::Import(draft)) => import_card(draft, cx),
            Some(Pending::Clone(draft)) => clone_card(view, manager, draft, window, cx),
            None => return None,
        },
    };
    Some(overlay(card))
}

/// The dimmed window with the card in the middle of it.
fn overlay(card: Stateful<Div>) -> AnyElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::black().opacity(0.25))
        .child(card)
        .into_any_element()
}

/// A card with a title; everything else is the dialog's.
fn card(title: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id("manager-modal")
        .flex()
        .flex_col()
        .gap_2()
        .p_4()
        .w(px(460.0))
        .max_h(px(520.0))
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(8.0))
        .shadow_lg()
        .child(
            div()
                .flex_none()
                .text_size(px(14.0))
                .line_height(px(18.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(title.into()),
        )
}

/// A sentence in a card.
fn text(value: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(theme::text())
        .child(value.into())
}

/// What Git or the model refused, in the danger color.
fn danger_text(value: &str) -> Div {
    div()
        .flex_none()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(theme::danger())
        .child(value.to_owned())
}

/// A label over a field.
fn labeled(label: &'static str, field: impl IntoElement) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(theme::caption(label))
        .child(field)
}

/// The buttons at the bottom of a card, right-aligned.
fn buttons(buttons: Vec<AnyElement>) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap_2()
        .children(buttons)
}

/// Cancel: what Escape would close, with the focus going back to the list.
fn cancel(cx: &Context<ManagerWindow>) -> AnyElement {
    theme::button(
        "manager-dialog-cancel",
        "Cancel",
        false,
        cx.listener(|view, _, window, cx| view.escape(window, cx)),
    )
    .into_any_element()
}

/// A button that destroys — the removal and the deletion — in the danger
/// color, so it never reads as the safe way out.
fn danger_button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    theme::button(id, label, false, on_click)
        .text_color(theme::danger())
        .border_color(theme::danger().opacity(0.4))
        .hover(|style| style.bg(theme::danger_soft()))
        .into_any_element()
}

/// The primary or secondary button of a card, or its disabled look: drawn
/// without a click, since there is nothing it could do.
fn action_button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    if enabled {
        return theme::button(id, label, primary, on_click).into_any_element();
    }
    div()
        .flex_none()
        .h(px(26.0))
        .px_2()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .border_1()
        .border_color(theme::border())
        .text_size(px(11.5))
        .line_height(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text_faint())
        .child(label)
        .into_any_element()
}

/// A small text button, for the rows of the list and its captions.
pub(super) fn tiny_button(
    id: impl Into<ElementId>,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(18.0))
        .px(px(6.0))
        .flex()
        .items_center()
        .rounded(px(3.0))
        .text_size(px(10.5))
        .line_height(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text_muted())
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_click(on_click)
        .child(label)
}

/// A checkbox row that toggles on click: an import item, or a `.gitignore`
/// template.
fn checkbox(
    id: impl Into<ElementId>,
    label: String,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(20.0))
        .px(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .rounded(px(3.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(theme::text())
        .on_click(on_click)
        .child(if on { "\u{2611}" } else { "\u{2610}" })
        .child(div().flex_1().min_w(px(0.0)).truncate().child(label))
}

/// Remove from List…: "Remove {name} from the list? The repository on disk is
/// not touched."
fn remove_card(name: &str, cx: &Context<ManagerWindow>) -> Stateful<Div> {
    card("Remove from List")
        .child(text(format!(
            "Remove {name} from the list? The repository on disk is not touched."
        )))
        .child(buttons(vec![
            cancel(cx),
            danger_button(
                "manager-remove-confirm",
                "Remove from List",
                cx.listener(|view, _, _, cx| view.confirm_model_dialog(cx)),
            ),
        ]))
}

/// Alias…: a field over the current alias; blank removes it.
fn alias_card(
    view: &ManagerWindow,
    manager: &Manager,
    path: &Path,
    input: &TextInput,
    window: &Window,
    cx: &Context<ManagerWindow>,
) -> Stateful<Div> {
    let name = manager
        .book()
        .get(path)
        .and_then(crate::config::Entry::alias)
        .map(str::to_owned)
        .unwrap_or_else(|| repository_name(path));
    let field = super::sidebar::field(
        "manager-alias-field",
        input,
        "Alias",
        &view.alias_focus,
        window,
        cx,
        |view, keystroke, window, cx| view.alias_key(keystroke, window, cx),
    );
    card(format!("Alias for {name}"))
        .child(theme::hint(
            "The alias replaces the folder's name in the list. Leave it blank to remove it.",
        ))
        .child(field)
        .child(buttons(vec![
            cancel(cx),
            theme::button(
                "manager-alias-save",
                "Save",
                true,
                cx.listener(|view, _, _, cx| view.save_alias(cx)),
            )
            .into_any_element(),
        ]))
}

/// Move to Group…: no group, then every group by path.
fn move_group_card(manager: &Manager, cx: &Context<ManagerWindow>) -> Stateful<Div> {
    let current = manager.selected_entry().map(|entry| entry.group().to_vec());
    let mut groups = vec![
        group_row(
            ElementId::from("manager-move-none"),
            "No group",
            0,
            current.as_deref().is_some_and(<[String]>::is_empty),
            cx.listener(|view, _, _, cx| view.move_to_group(None, cx)),
        )
        .into_any_element(),
    ];
    groups.extend(
        group_paths(manager.book().groups())
            .into_iter()
            .map(|(path, depth)| {
                let is_current = current.as_deref() == Some(path.as_slice());
                let id = ElementId::from(format!("manager-move-{}", path.join("/")));
                let name = path
                    .last()
                    .map(String::as_str)
                    .unwrap_or_default()
                    .to_owned();
                group_row(
                    id,
                    &name,
                    depth,
                    is_current,
                    cx.listener(move |view, _, _, cx| view.move_to_group(Some(path.clone()), cx)),
                )
                .into_any_element()
            }),
    );
    card("Move to Group")
        .child(theme::hint(
            "Moving changes the list only; the repository stays where it is.",
        ))
        .child(
            div()
                .id("manager-move-groups")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_0p5()
                .children(groups),
        )
        .child(buttons(vec![cancel(cx)]))
}

/// One group to choose, indented by its depth; the one the repository is in
/// already is marked, since moving there changes nothing.
fn group_row(
    id: impl Into<ElementId>,
    name: &str,
    depth: usize,
    current: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(24.0))
        .pl(px(8.0 + 14.0 * depth as f32))
        .pr_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(theme::text())
        .on_click(on_click)
        .child(name.to_owned())
        .when(current, |this| {
            this.child(theme::badge("current", theme::text_muted(), theme::chip()))
        })
}

/// Every group by path, in the order the list shows them, with its depth.
pub(super) fn group_paths(groups: &[Group]) -> Vec<(Vec<String>, usize)> {
    let mut paths = Vec::new();
    walk_groups(groups, &mut Vec::new(), &mut paths);
    paths
}

fn walk_groups(groups: &[Group], prefix: &mut Vec<String>, out: &mut Vec<(Vec<String>, usize)>) {
    for group in groups {
        prefix.push(group.name().to_owned());
        out.push((prefix.clone(), prefix.len() - 1));
        walk_groups(group.children(), prefix, out);
        prefix.pop();
    }
}

/// Rename: the group's name prefilled; the model refuses a blank or a
/// sibling's name and the card says so.
fn rename_group_card(
    view: &ManagerWindow,
    path: &[String],
    name: &TextInput,
    error: &Option<String>,
    window: &Window,
    cx: &Context<ManagerWindow>,
) -> Stateful<Div> {
    let ready = !name.text().trim().is_empty();
    let field = super::sidebar::field(
        "manager-rename",
        name,
        "Group name",
        &view.rename_focus,
        window,
        cx,
        |view, keystroke, window, cx| view.rename_key(keystroke, window, cx),
    );
    card("Rename Group")
        .child(theme::hint(format!("in {}", parent_label(path))))
        .child(field)
        .children(error.as_deref().map(danger_text))
        .child(buttons(vec![
            cancel(cx),
            action_button(
                "manager-rename-confirm",
                "Rename",
                true,
                ready,
                cx.listener(|view, _, _, cx| view.rename_group(cx)),
            ),
        ]))
}

/// Delete: "Delete group {name}? Its repositories move up one level; nothing
/// leaves the disk."
fn delete_group_card(path: &[String], name: &str, cx: &Context<ManagerWindow>) -> Stateful<Div> {
    let path = path.to_vec();
    card("Delete Group")
        .child(text(format!(
            "Delete group {name}? Its repositories move up one level; nothing leaves the disk."
        )))
        .child(buttons(vec![
            cancel(cx),
            danger_button(
                "manager-delete-confirm",
                "Delete",
                cx.listener(move |view, _, _, cx| view.delete_group(&path, cx)),
            ),
        ]))
}

/// Scan…: the source roots, one highlighted, each with its ×; a root that is
/// gone from disk says so.
fn scan_card(
    manager: &Manager,
    selected: &Option<PathBuf>,
    cx: &Context<ManagerWindow>,
) -> Stateful<Div> {
    let roots = manager.book().source_roots();
    let mut list = div()
        .id("manager-scan-roots")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_0p5();
    if roots.is_empty() {
        list = list.child(theme::hint(
            "No folders to scan yet. Add Folder… picks one; every repository under it is listed to be added.",
        ));
    }
    for (index, root) in roots.iter().enumerate() {
        let chosen = selected.as_deref() == Some(root.as_path());
        let gone = !root.exists();
        let clicked = root.clone();
        let removed = root.clone();
        list = list.child(
            div()
                .id(ElementId::from(format!("manager-scan-root-{index}")))
                .flex_none()
                .h(px(24.0))
                .pl_2()
                .pr_1()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .rounded(px(4.0))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .when(chosen, |this| this.bg(theme::selection()))
                .on_click(cx.listener(move |view, _, _, cx| view.select_root(clicked.clone(), cx)))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(if gone { theme::danger() } else { theme::text() })
                        .child(display_path(root)),
                )
                .when(gone, |this| this.child(theme::caption("not found")))
                .child(theme::tab_button(
                    ("manager-scan-remove", index),
                    "\u{00d7}",
                    cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.remove_root(removed.clone(), cx)
                    }),
                )),
        );
    }
    card("Scan for repositories")
        .child(theme::hint(
            "Every repository under the chosen folder is listed to be added; duplicates and folders that are no repository are marked.",
        ))
        .child(list)
        .child(buttons(vec![
            theme::button(
                "manager-scan-add",
                "Add Folder…",
                false,
                cx.listener(|view, _, _, cx| view.add_root(cx)),
            )
            .into_any_element(),
            div().flex_1().min_w(px(0.0)).into_any_element(),
            theme::button(
                "manager-scan-close",
                "Close",
                false,
                cx.listener(|view, _, _, cx| view.close_dialog(cx)),
            )
            .into_any_element(),
            action_button(
                "manager-scan-start",
                "Scan",
                true,
                selected.is_some(),
                cx.listener(|view, _, _, cx| view.start_scan(cx)),
            ),
        ]))
}

/// The new repository: where, what to call it, the first branch and the
/// `.gitignore` to start with. The target is previewed before anything is
/// made, and what is wrong says so under the fields — Git's words when Git
/// refused, the model's once there is a name to judge.
fn init_card(
    view: &ManagerWindow,
    manager: &Manager,
    draft: &InitDraft,
    window: &Window,
    cx: &Context<ManagerWindow>,
) -> Stateful<Div> {
    let Some(fields) = &view.fields else {
        return card("New Repository");
    };
    let request = manager.init_request();
    let in_flight = manager.init_in_flight();
    let named = !draft.name.trim().is_empty();
    let mut templates = div().flex_none().flex().flex_row().flex_wrap().gap_1();
    for (index, (label, _)) in INIT_TEMPLATES.iter().enumerate() {
        templates = templates.child(checkbox(
            ("manager-template", index),
            (*label).to_owned(),
            draft.template == index,
            cx.listener(move |view, _, _, cx| {
                view.manager
                    .update(cx, |manager, _| manager.set_init_template(index));
                cx.notify();
            }),
        ));
    }
    let folder = match &draft.parent {
        Some(parent) => display_path(parent),
        None => "No folder chosen".to_owned(),
    };
    card("New Repository")
        .child(labeled(
            "FOLDER",
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(if draft.parent.is_some() {
                            theme::text()
                        } else {
                            theme::text_faint()
                        })
                        .child(folder),
                )
                .child(theme::button(
                    "manager-init-choose",
                    "Choose…",
                    false,
                    cx.listener(|view, _, _, cx| view.choose_init_parent(cx)),
                )),
        ))
        .child(labeled(
            "NAME",
            super::sidebar::field(
                "manager-init-name",
                &fields.init_name,
                "repository",
                &fields.init_name_focus,
                window,
                cx,
                |view, keystroke, window, cx| view.init_name_key(keystroke, window, cx),
            ),
        ))
        .child(labeled(
            "INITIAL BRANCH",
            super::sidebar::field(
                "manager-init-branch",
                &fields.init_branch,
                "main (Git's default)",
                &fields.init_branch_focus,
                window,
                cx,
                |view, keystroke, window, cx| view.init_branch_key(keystroke, window, cx),
            ),
        ))
        .child(labeled("GITIGNORE", templates))
        .children(
            manager
                .init_target()
                .map(|target| theme::hint(format!("Creates {}", display_path(&target)))),
        )
        .children(draft.error.as_deref().map(danger_text))
        .children(match (&request, named) {
            (Err(error), true) => Some(danger_text(error)),
            _ => None,
        })
        .child(buttons(vec![
            action_button(
                "manager-init-cancel",
                "Cancel",
                false,
                !in_flight,
                cx.listener(|view, _, window, cx| view.escape(window, cx)),
            ),
            action_button(
                "manager-init-create",
                if in_flight { "Creating…" } else { "Create" },
                true,
                request.is_ok() && !in_flight,
                cx.listener(|view, _, _, cx| view.create_init(cx)),
            ),
        ]))
}

/// Clone: the address, the folder to clone into and the name of the directory
/// it creates, with the target previewed before anything is fetched. A
/// connection test is optional and never gates the clone; its verdict, like
/// every refusal, stays under the fields so the form stays as typed. While the
/// clone runs the card is its progress and its one button asks to stop.
fn clone_card(
    view: &ManagerWindow,
    manager: &Manager,
    draft: &CloneDraft,
    window: &Window,
    cx: &Context<ManagerWindow>,
) -> Stateful<Div> {
    let Some(fields) = &view.fields else {
        return card("Clone Repository");
    };
    let request = manager.clone_request();
    let running = draft.phase != ClonePhase::Idle;
    let folder = match &draft.parent {
        Some(parent) => display_path(parent),
        None => "No folder chosen".to_owned(),
    };
    let derived = draft.derived_name(crate::git_io::clone_name);
    let name_placeholder = derived.clone().unwrap_or_else(|| "repository".to_owned());
    let verdict = match (&draft.test, draft.testing) {
        (_, true) => Some(text("Testing the connection…")),
        (Some(Ok(summary)), false) => Some(text(summary.to_string())),
        (Some(Err(message)), false) => Some(danger_text(message)),
        (None, false) => None,
    };
    let progress = match draft.phase {
        ClonePhase::Cloning => Some(text(
            draft
                .progress
                .clone()
                .unwrap_or_else(|| "Starting…".to_owned()),
        )),
        ClonePhase::Cancelled => Some(text("Stopping; waiting for Git…")),
        _ => None,
    };
    card("Clone Repository")
        .child(labeled(
            "URL",
            super::sidebar::field(
                "manager-clone-url",
                &fields.clone_url,
                "https://github.com/user/repository.git or git@github.com:user/repository.git",
                &fields.clone_url_focus,
                window,
                cx,
                |view, keystroke, window, cx| view.clone_url_key(keystroke, window, cx),
            ),
        ))
        .child(labeled(
            "FOLDER",
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(if draft.parent.is_some() {
                            theme::text()
                        } else {
                            theme::text_faint()
                        })
                        .child(folder),
                )
                .child(theme::button(
                    "manager-clone-choose",
                    "Choose…",
                    false,
                    cx.listener(|view, _, _, cx| view.choose_clone_parent(cx)),
                )),
        ))
        .child(labeled(
            "NAME",
            super::sidebar::field(
                "manager-clone-name",
                &fields.clone_name,
                &name_placeholder,
                &fields.clone_name_focus,
                window,
                cx,
                |view, keystroke, window, cx| view.clone_name_key(keystroke, window, cx),
            ),
        ))
        .children(
            manager
                .clone_target()
                .map(|target| theme::hint(format!("Clones into {}", display_path(&target)))),
        )
        .children(verdict)
        .children(progress)
        .children(draft.error.as_deref().map(danger_text))
        .children(match (&request, running) {
            (Err(error), false) if draft.error.is_none() => Some(danger_text(error)),
            _ => None,
        })
        .child(buttons(vec![
            action_button(
                "manager-clone-cancel",
                if running { "Stop" } else { "Cancel" },
                false,
                draft.phase != ClonePhase::Cancelled,
                cx.listener(|view, _, window, cx| view.escape(window, cx)),
            ),
            action_button(
                "manager-clone-test",
                "Test",
                false,
                draft.can_test(),
                cx.listener(|view, _, _, cx| view.test_clone(cx)),
            ),
            action_button(
                "manager-clone-create",
                match draft.phase {
                    ClonePhase::Cloning => "Cloning…",
                    ClonePhase::Cancelled => "Cancelling…",
                    _ => "Clone",
                },
                true,
                request.is_ok() && !running && !draft.testing,
                cx.listener(|view, _, _, cx| view.create_clone(cx)),
            ),
        ]))
}

/// New Group: the parent it goes under, and a name.
fn new_group_card(
    view: &ManagerWindow,
    parent: &Option<Vec<String>>,
    name: &str,
    window: &Window,
    cx: &Context<ManagerWindow>,
) -> Stateful<Div> {
    let Some(fields) = &view.fields else {
        return card("New Group");
    };
    let where_ = match parent {
        Some(parent) => format!("in {}", parent.join(" / ")),
        None => "at the top level".to_owned(),
    };
    let field = super::sidebar::field(
        "manager-group-name",
        &fields.group_name,
        "Group name",
        &fields.group_name_focus,
        window,
        cx,
        |view, keystroke, window, cx| view.group_name_key(keystroke, window, cx),
    );
    card("New Group")
        .child(theme::hint(where_))
        .child(labeled("NAME", field))
        .child(buttons(vec![
            cancel(cx),
            action_button(
                "manager-group-create",
                "Create",
                true,
                !name.trim().is_empty(),
                cx.listener(|view, _, _, cx| view.confirm_group(cx)),
            ),
        ]))
}

/// The import: what a scan or the picker found, each to be added, already
/// there or no repository at all; the checked ones are added.
fn import_card(draft: &ImportDraft, cx: &Context<ManagerWindow>) -> Stateful<Div> {
    let checked = draft.items.iter().filter(|item| item.checked).count();
    let addable = draft
        .items
        .iter()
        .filter(|item| matches!(item.verdict, ImportVerdict::New))
        .count();
    let mut list = div()
        .id("manager-import-list")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_0p5();
    for (index, item) in draft.items.iter().enumerate() {
        let path = display_path(&item.path);
        list = list.child(match &item.verdict {
            ImportVerdict::New => checkbox(
                ("manager-import-item", index),
                path,
                item.checked,
                cx.listener(move |view, _, _, cx| {
                    view.manager
                        .update(cx, |manager, _| manager.toggle_item(index));
                    cx.notify();
                }),
            )
            .into_any_element(),
            ImportVerdict::Duplicate => verdict_row(&path, "already in the list", false),
            ImportVerdict::Invalid { reason } => verdict_row(&path, reason, true),
        });
    }
    card(draft.title.clone())
        .when(draft.scanning, |this| this.child(theme::hint("Scanning…")))
        .children(draft.error.as_deref().map(danger_text))
        .when(
            !draft.scanning && draft.items.is_empty() && draft.error.is_none(),
            |this| this.child(theme::hint("Nothing found.")),
        )
        .when(!draft.items.is_empty(), |this| this.child(list))
        .when(draft.truncated, |this| {
            this.child(theme::hint(
                "The scan stopped early; add more specific folders.",
            ))
        })
        .child(buttons(vec![
            theme::button(
                "manager-import-all",
                "All",
                false,
                cx.listener(|view, _, _, cx| {
                    view.manager.update(cx, |manager, _| manager.check_all());
                    cx.notify();
                }),
            )
            .into_any_element(),
            theme::button(
                "manager-import-none",
                "None",
                false,
                cx.listener(|view, _, _, cx| {
                    view.manager.update(cx, |manager, _| manager.uncheck_all());
                    cx.notify();
                }),
            )
            .into_any_element(),
            div().flex_1().min_w(px(0.0)).into_any_element(),
            theme::hint(format!("{checked} of {addable} selected")).into_any_element(),
            cancel(cx),
            action_button(
                "manager-import-confirm",
                "Add selected",
                true,
                !draft.scanning && checked > 0,
                cx.listener(|view, _, _, cx| view.import(cx)),
            ),
        ]))
}

/// An item that cannot be chosen: a duplicate or an invalid folder, with why.
fn verdict_row(path: &str, note: &str, invalid: bool) -> AnyElement {
    div()
        .flex_none()
        .h(px(20.0))
        .px(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(theme::text_faint())
        .child("\u{2610}")
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .child(path.to_owned()),
        )
        .child(
            div()
                .flex_none()
                .max_w(px(160.0))
                .truncate()
                .text_color(if invalid {
                    theme::danger()
                } else {
                    theme::text_faint()
                })
                .child(note.to_owned()),
        )
        .into_any_element()
}

/// Where a group sits: the groups above it, or the top level.
fn parent_label(path: &[String]) -> String {
    match path.split_last() {
        Some((_, parents)) if !parents.is_empty() => parents.join(" / "),
        _ => "the top level".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{group_paths, parent_label};
    use crate::config::Book;

    #[test]
    fn every_group_is_listed_by_path_with_its_depth() {
        let mut book = Book::default();
        book.create_group(&["Team".to_owned()]);
        book.create_group(&["Team".to_owned(), "Core".to_owned()]);
        book.create_group(&["Personal".to_owned()]);
        book.create_group(&["Team".to_owned(), "Core".to_owned(), "Deep".to_owned()]);
        book.open("/src/kit", 1);
        book.move_to_group(
            Path::new("/src/kit"),
            Some(vec!["Team".to_owned(), "Core".to_owned()]),
        );
        let paths = group_paths(book.groups());
        assert_eq!(
            paths,
            [
                (vec!["Team".to_owned()], 0),
                (vec!["Team".to_owned(), "Core".to_owned()], 1),
                (
                    vec!["Team".to_owned(), "Core".to_owned(), "Deep".to_owned()],
                    2
                ),
                (vec!["Personal".to_owned()], 0),
            ]
        );
    }

    #[test]
    fn a_top_level_group_sits_at_the_top_level() {
        assert_eq!(parent_label(&["Team".to_owned()]), "the top level");
        assert_eq!(
            parent_label(&["Team".to_owned(), "Core".to_owned()]),
            "Team"
        );
        assert_eq!(parent_label(&[]), "the top level");
    }
}
