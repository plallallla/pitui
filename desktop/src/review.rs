//! A commit in a window of its own: the details pane with more room, for
//! reading a long message or a file list beside the history. It asks Git
//! itself and keeps a short way back through the parents it followed.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, FocusHandle, Focusable,
    Render, TitlebarOptions, Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use pitui_core::CommitHash;
use pitui_git::GitFailure;
use pitui_git::desktop::Details;

use crate::details;
use crate::git_io;
use crate::keys::{GoBack, GoForward};
use crate::state::{self, Copied};
use crate::theme;

const WINDOW_TITLE: &str = "pitui Review";

/// Opens a review window over `oid` of the repository at `root`, diffed
/// against parent `parent`.
pub(crate) fn open_review_window(root: PathBuf, oid: CommitHash, parent: usize, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(760.0), px(620.0)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(WINDOW_TITLE.into()),
                ..Default::default()
            }),
            window_min_size: Some(size(px(480.0), px(360.0))),
            app_id: Some("pitui-desktop".into()),
            focus: true,
            show: true,
            ..Default::default()
        },
        move |window, cx| {
            let view = cx.new(|cx| ReviewView::new(root.clone(), oid.clone(), parent, cx));
            let handle = Focusable::focus_handle(view.read(cx), cx);
            window.focus(&handle, cx);
            view
        },
    )
    .detach_and_log_err(cx);
}

struct ReviewView {
    focus_handle: FocusHandle,
    root: PathBuf,
    oid: CommitHash,
    /// The parent the file list is diffed against.
    parent: usize,
    /// Commits shown before this one, newest last.
    back: Vec<CommitHash>,
    forward: Vec<CommitHash>,
    details: Option<Details>,
    failure: Option<String>,
    /// A request for the commit on screen is in flight.
    pending: bool,
    copied: Option<Copied>,
    title: String,
}

impl ReviewView {
    fn new(root: PathBuf, oid: CommitHash, parent: usize, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            focus_handle: cx.focus_handle(),
            root,
            oid,
            parent,
            back: Vec::new(),
            forward: Vec::new(),
            details: None,
            failure: None,
            pending: false,
            copied: None,
            title: String::new(),
        };
        view.load(cx);
        view
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let task = cx.background_spawn(git_io::load_details(
            self.root.clone(),
            self.oid.clone(),
            self.parent,
        ));
        self.pending = true;
        self.failure = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            _ = this.update(cx, |view, cx| view.accept(outcome, cx));
        })
        .detach();
    }

    fn accept(&mut self, outcome: Result<Details, GitFailure>, cx: &mut Context<Self>) {
        self.pending = false;
        match outcome {
            Ok(details) => self.details = Some(details),
            Err(failure) => {
                self.details = None;
                self.failure = Some(state::sanitize_failure(&failure.stderr));
            }
        }
        cx.notify();
    }

    /// Shows another commit, remembering the way back.
    fn show(&mut self, oid: &CommitHash, cx: &mut Context<Self>) {
        if *oid == self.oid {
            return;
        }
        self.back.push(self.oid.clone());
        self.forward.clear();
        self.oid = oid.clone();
        self.parent = 0;
        self.details = None;
        self.load(cx);
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if let Some(oid) = self.back.pop() {
            self.forward.push(self.oid.clone());
            self.oid = oid;
            self.parent = 0;
            self.details = None;
            self.load(cx);
        }
    }

    fn go_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(oid) = self.forward.pop() {
            self.back.push(self.oid.clone());
            self.oid = oid;
            self.parent = 0;
            self.details = None;
            self.load(cx);
        }
    }

    fn set_parent(&mut self, parent: usize, cx: &mut Context<Self>) {
        if parent != self.parent {
            self.parent = parent;
            self.details = None;
            self.load(cx);
        }
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        self.details = None;
        self.load(cx);
    }

    fn copy(&mut self, text: String, what: Copied, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(what);
        cx.notify();
    }

    /// The native title names the commit so several windows stay apart.
    fn sync_title(&mut self, window: &mut Window) {
        let title = format!("{} · {WINDOW_TITLE}", self.oid.short());
        if self.title != title {
            self.title = title.clone();
            window.set_window_title(&title);
        }
    }
}

impl Render for ReviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_title(window);
        let can_forward = !self.forward.is_empty();
        let copied = self.copied;
        let header = div()
            .flex_none()
            .h(px(32.0))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .border_b_1()
            .border_color(theme::border())
            .child(theme::caption("COMMIT"))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme::text_muted())
                    .child(self.oid.short().to_string()),
            )
            .children(copied.map(|what| {
                div()
                    .text_size(px(10.5))
                    .text_color(theme::success())
                    .child(format!("Copied {}", what.label()))
            }))
            .child(div().flex_1().min_w(px(0.0)))
            .child(theme::button(
                "review-back",
                "← Back",
                false,
                cx.listener(|view, _, _, cx| view.go_back(cx)),
            ))
            .when(can_forward, |this| {
                this.child(theme::button(
                    "review-forward",
                    "Forward →",
                    false,
                    cx.listener(|view, _, _, cx| view.go_forward(cx)),
                ))
            })
            .child(theme::button(
                "review-copy-oid",
                "Copy SHA",
                false,
                cx.listener(|view, _, _, cx| {
                    let oid = view.oid.0.clone();
                    view.copy(oid, Copied::Oid, cx)
                }),
            ))
            .child(theme::button(
                "review-copy-message",
                "Copy Message",
                false,
                cx.listener(|view, _, _, cx| {
                    let message = view
                        .details
                        .as_ref()
                        .map(|details| details.message.clone())
                        .unwrap_or_default();
                    view.copy(message, Copied::Message, cx)
                }),
            ))
            .child(theme::button(
                "review-close",
                "Close",
                false,
                |_, window, _cx| window.remove_window(),
            ));
        let body: AnyElement = match (&self.details, &self.failure) {
            (Some(details), _) => {
                let links = details::parents_cell(
                    &details.parents,
                    self.parent,
                    &cx.entity(),
                    ReviewView::show,
                    ReviewView::set_parent,
                );
                let own = false;
                let body = div()
                    .id("review-details")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(details::message_section(&details.message))
                    .child(details::people_section(details, own))
                    .child(details::meta_section(&details.oid, &[], links))
                    .child(details::files_section(&details.files, "review", None));
                body.into_any_element()
            }
            (None, Some(failure)) => div()
                .id("review-details")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme::danger())
                        .child(failure.clone()),
                )
                .child(theme::button(
                    "review-retry",
                    "Try Again",
                    false,
                    cx.listener(|view, _, _, cx| view.retry(cx)),
                ))
                .into_any_element(),
            (None, None) => div()
                .flex_1()
                .px_3()
                .py_2()
                .child(theme::hint("Loading commit…"))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::surface())
            .text_size(px(12.0))
            .line_height(px(17.0))
            .text_color(theme::text())
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|view, _: &GoBack, _, cx| view.go_back(cx)))
            .on_action(cx.listener(|view, _: &GoForward, _, cx| view.go_forward(cx)))
            .child(header)
            .child(body)
    }
}

impl Focusable for ReviewView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
