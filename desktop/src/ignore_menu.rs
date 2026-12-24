//! The Ignore menu of the Local Changes pane: a pattern field over the rules
//! `.gitignore` can take for the selected file, then the rules most
//! repositories want. Choosing one queues a write, so the menu only picks the
//! [`IgnoreKind`] — the words it puts in the file are the state layer's.
//!
//! The menu is an overlay, not a window: it draws over the top right of the
//! viewer and closes on a press anywhere outside itself, save for its own
//! button, which toggles it.

use std::rc::Rc;

use gpui::{AnyElement, Context, Div, MouseDownEvent, Stateful, Window, div, prelude::*, px};
use pitui_git::desktop::IGNORE_TEMPLATES;

use crate::state::{IgnoreKind, Session};
use crate::text_input;
use crate::theme;
use crate::workspace::Workspace;

pub(crate) fn render_ignore_menu(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let focus = view.ignore_focus();
    let field = text_input::render_input(
        session.ignore_draft(),
        "Pattern, e.g. *.tmp",
        &focus,
        window,
        cx,
        |view: &mut Workspace,
         keystroke: &gpui::Keystroke,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            view.ignore_key(keystroke, window, cx);
        },
    );
    // No file selected — nothing to derive a rule from — leaves the templates.
    let path = session
        .selected_entry()
        .map_or("", |(_, entry)| entry.path.as_str());
    let rules = rules(path);
    let own = rules.len() - IGNORE_TEMPLATES.len();
    let mut children: Vec<AnyElement> = Vec::with_capacity(rules.len() + 2);
    children.push(field.into_any_element());
    for (index, rule) in rules.iter().enumerate() {
        if index == own {
            // The templates are suggestions, not rules for this file.
            children.push(divider().into_any_element());
        }
        let kind = Rc::new(rule.kind.clone());
        children.push(
            div()
                .id(("ignore-rule", index))
                .h(px(22.0))
                .px_2()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .flex_none()
                .rounded(px(4.0))
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.choose_ignore((*kind).clone(), window, cx)
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(theme::text())
                        .child(rule.label.clone()),
                )
                // The pattern a row queues, muted: the label says what it is
                // for, the pattern what it writes.
                .children(rule.detail.as_ref().map(|detail| {
                    div()
                        .flex_none()
                        .max_w(px(90.0))
                        .truncate()
                        .text_size(px(10.5))
                        .text_color(theme::text_faint())
                        .child(detail.clone())
                }))
                .into_any_element(),
        );
    }
    div()
        .id("ignore-menu")
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(6.0))
        .shadow_md()
        .p_1()
        .gap_0p5()
        .on_mouse_down_out(cx.listener(|view, event: &MouseDownEvent, window, cx| {
            // The button the menu opened from toggles it; it sits outside
            // these bounds, so its press is left alone.
            let inside = view
                .ignore_button_bounds()
                .is_some_and(|bounds| bounds.contains(&event.position));
            if !inside {
                view.close_ignore_menu(window, cx);
            }
        }))
        .children(children)
}

/// The line between the rules for the selected file and the templates.
fn divider() -> Div {
    div()
        .flex_none()
        .h(px(1.0))
        .w_full()
        .my(px(2.0))
        .bg(theme::border())
}

/// One row of the menu: what it says and the rule it queues.
struct Rule {
    label: String,
    kind: IgnoreKind,
    /// The pattern a row names, drawn muted behind the label.
    detail: Option<String>,
}

/// The rules the menu offers for the file at `path`: itself, the folder holding
/// it, every file of its extension, then the templates. A top-level file has no
/// folder to offer and a dotfile no extension; an empty `path` — no file
/// selected — offers the templates alone.
fn rules(path: &str) -> Vec<Rule> {
    let mut rules = Vec::new();
    if !path.is_empty() {
        rules.push(Rule {
            label: "Ignore this file".to_string(),
            kind: IgnoreKind::File,
            detail: None,
        });
        if path.contains('/') {
            rules.push(Rule {
                label: "Ignore this folder".to_string(),
                kind: IgnoreKind::Directory,
                detail: None,
            });
        }
        if let Some(extension) = extension_of(path) {
            rules.push(Rule {
                label: format!("Ignore *.{extension}"),
                kind: IgnoreKind::Extension,
                detail: None,
            });
        }
    }
    for template in IGNORE_TEMPLATES {
        rules.push(Rule {
            label: template.label.to_string(),
            kind: IgnoreKind::Pattern(template.pattern.to_string()),
            detail: Some(template.pattern.to_string()),
        });
    }
    rules
}

/// The extension of a file name: what follows its last dot, `None` for a
/// dotfile (`.gitignore` is a name, not an extension), a trailing dot or a name
/// without one — the rule the state layer writes the pattern by.
fn extension_of(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.starts_with('.') {
        return None;
    }
    let (_, extension) = name.rsplit_once('.')?;
    (!extension.is_empty()).then_some(extension)
}

#[cfg(test)]
mod tests {
    use super::{extension_of, rules};
    use crate::state::IgnoreKind;
    use pitui_git::desktop::IGNORE_TEMPLATES;

    #[test]
    fn a_nested_file_offers_itself_its_folder_and_its_extension() {
        let rules = rules("src/git/main.rs");
        let labels: Vec<&str> = rules.iter().map(|rule| rule.label.as_str()).collect();
        assert_eq!(
            &labels[..3],
            ["Ignore this file", "Ignore this folder", "Ignore *.rs"]
        );
        assert_eq!(rules[0].kind, IgnoreKind::File);
        assert_eq!(rules[1].kind, IgnoreKind::Directory);
        assert_eq!(rules[2].kind, IgnoreKind::Extension);
    }

    #[test]
    fn a_top_level_file_has_no_folder_to_offer() {
        let rules = rules("notes.txt");
        assert_eq!(rules[0].label, "Ignore this file");
        assert_eq!(rules[1].label, "Ignore *.txt");
        assert!(!rules.iter().any(|rule| rule.kind == IgnoreKind::Directory));
    }

    #[test]
    fn a_dotfile_is_a_name_not_an_extension() {
        let rules = rules(".gitignore");
        assert_eq!(rules.len(), 1 + IGNORE_TEMPLATES.len());
        assert!(!rules.iter().any(|rule| rule.kind == IgnoreKind::Extension));
        assert_eq!(extension_of("src/.env"), None);
        assert_eq!(extension_of("src/notes."), None);
    }

    #[test]
    fn the_extension_follows_the_last_dot() {
        assert_eq!(rules("dist/archive.tar.gz")[2].label, "Ignore *.gz");
    }

    #[test]
    fn the_templates_come_last_and_are_patterns() {
        let rules = rules("src/main.rs");
        let templates = &rules[rules.len() - IGNORE_TEMPLATES.len()..];
        assert_eq!(templates.len(), IGNORE_TEMPLATES.len());
        for (rule, template) in templates.iter().zip(IGNORE_TEMPLATES) {
            assert_eq!(rule.label, template.label);
            assert_eq!(rule.kind, IgnoreKind::Pattern(template.pattern.to_string()));
            assert_eq!(rule.detail.as_deref(), Some(template.pattern));
        }
    }

    #[test]
    fn no_file_selected_leaves_the_templates() {
        assert_eq!(rules("").len(), IGNORE_TEMPLATES.len());
    }
}
