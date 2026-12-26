//! The conflict editor's state: one unmerged file, the result as Git wrote
//! it into the working tree and as the person edits it, the three versions the
//! index holds, and the conflict selected in the result. The result is the
//! only state that counts: what is left, where the sides are and what a click
//! does are all read from the text again by [`crate::merge_editor`], so a
//! manual edit and a click never disagree about the file.
//!
//! Nothing here runs Git. The file is read by [`crate::git_io::read_merge_file`]
//! with the unmerged path's [`Conflict`] — the kind and the three versions the
//! index holds — kept here so the file can be read again after an external tool
//! had it, and it lands through [`Self::loaded`]; the save is a
//! [`RefJob::SaveResolution`] carrying the bytes the file held when it was
//! read, so a file that changed on disk in the meantime is not overwritten
//! without the person seeing it.

use pitui_core::GitPath;
use pitui_git::desktop::merge_ops::FileRead;
use pitui_git::desktop::{Conflict, ConflictKind};

use crate::commit_editor::Editor;
use crate::merge_editor::{self, Choice, Hunk, Markers};
use crate::ref_actions::RefJob;

/// One side of the file as the index holds it: the text for the column beside
/// the result, or why there is none.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum VersionText {
    /// That side has no version of the file: it deleted it, or the file was
    /// added by the other side alone.
    #[default]
    Missing,
    /// Past what the editor reads; the columns say the size.
    TooLarge {
        size: u64,
    },
    Text(String),
}

impl VersionText {
    fn from_read(read: &FileRead) -> Self {
        match read {
            FileRead::Missing => Self::Missing,
            FileRead::TooLarge { size } => Self::TooLarge { size: *size },
            FileRead::Present(file) => {
                Self::Text(String::from_utf8_lossy(&file.bytes).into_owned())
            }
        }
    }
}

/// The conflict editor over one file.
#[derive(Clone, Debug, PartialEq)]
pub struct ConflictEditor {
    /// The unmerged path as the last load listed it: its kind, whether a side
    /// is binary, and the three versions the index holds.
    pub conflict: Conflict,
    /// The file as Git wrote it, edited by hand and by clicks since.
    pub editor: Editor,
    /// The file's bytes when it was read, or when it was read again after it
    /// changed; [`Self::save_job`] carries them and Git's write is refused
    /// while the file on disk differs.
    pub expected: Vec<u8>,
    pub ours: VersionText,
    pub theirs: VersionText,
    pub base: VersionText,
    /// How the sides are named: `HEAD` and the branch merged in, or the two
    /// sides of a rebase.
    pub ours_label: String,
    pub theirs_label: String,
    /// Both sides beside the result rather than the result alone.
    pub three_column: bool,
    /// The conflict the buttons settle, counted over the conflicts of the
    /// text now.
    pub selected: usize,
    /// `None` while the file is being read; `Some(Err)` when it cannot be
    /// edited here, with the sentence saying why.
    pub read: Option<Result<(), String>>,
    /// Why the last save did not go through, when it did not.
    pub failure: Option<String>,
    /// The file changed on disk since it was read; a save would overwrite
    /// what changed, so the person reads it again first.
    pub changed: bool,
    /// A save is on its way to Git.
    pub saving: bool,
}

impl ConflictEditor {
    /// The path the editor shows.
    pub fn path(&self) -> &GitPath {
        &self.conflict.path
    }

    /// How the versions of the file relate.
    pub fn kind(&self) -> ConflictKind {
        self.conflict.kind
    }

    /// A file Git reports as binary: no text to edit, a side to take or an
    /// external tool.
    pub fn binary(&self) -> bool {
        self.conflict.binary
    }

    /// The editor as it opens, before Git's read lands.
    pub fn opening(conflict: Conflict, ours_label: String, theirs_label: String) -> Self {
        Self {
            conflict,
            editor: Editor::new(""),
            expected: Vec::new(),
            ours: VersionText::Missing,
            theirs: VersionText::Missing,
            base: VersionText::Missing,
            ours_label,
            theirs_label,
            three_column: true,
            selected: 0,
            read: None,
            failure: None,
            changed: false,
            saving: false,
        }
    }

    /// What Git's read brought: the result, the bytes it was read as and the
    /// three versions. A file that is not text, or past the limit, opens as
    /// not editable here with the sentence saying so; a missing result — the
    /// file was deleted on both sides — opens empty, as Git left it.
    pub fn loaded(&mut self, read: &crate::git_io::MergeFileRead) {
        self.ours = VersionText::from_read(&read.ours);
        self.theirs = VersionText::from_read(&read.theirs);
        self.base = VersionText::from_read(&read.base);
        self.changed = false;
        self.failure = None;
        self.read = Some(match &read.result {
            FileRead::Missing => {
                self.editor.set_text("");
                self.expected.clear();
                Ok(())
            }
            FileRead::TooLarge { size } => Err(format!(
                "The file is {size} bytes, past what the editor shows here; take a side or open \\
                 it in an external tool."
            )),
            FileRead::Present(file) if self.binary() => Err(
                "This is a binary file: take a side or open it in an external tool.".to_string(),
            ),
            FileRead::Present(file) => match String::from_utf8(file.bytes.clone()) {
                Ok(text) => {
                    self.editor.set_text(&text);
                    self.expected = file.bytes.clone();
                    self.selected = 0;
                    Ok(())
                }
                Err(_) => Err(
                    "The file is not UTF-8 text, which the editor does not edit; open it in an \\
                     external tool or take a side."
                        .to_string(),
                ),
            },
        });
    }

    /// The result as it reads now.
    pub fn text(&self) -> &str {
        self.editor.text()
    }

    /// The conflicts of the result now.
    pub fn markers(&self) -> Markers {
        merge_editor::parse(self.text())
    }

    /// The conflicts of the result now.
    pub fn hunks(&self) -> Vec<Hunk> {
        self.markers().hunks
    }

    /// Whether the result still holds markers: a conflict, or a region that
    /// never ends.
    pub fn has_markers(&self) -> bool {
        merge_editor::has_markers(self.text())
    }

    /// Whether the file is ready to edit: read, text, and within the limit.
    pub fn editable(&self) -> bool {
        matches!(self.read, Some(Ok(()))) && !self.binary()
    }

    /// The selected conflict, clamped to the ones there are.
    pub fn selected_hunk(&self) -> Option<Hunk> {
        let hunks = self.hunks();
        hunks
            .get(self.selected.min(hunks.len().saturating_sub(1)))
            .cloned()
    }

    /// Moves the selection to the previous or the next conflict, wrapping
    /// around; `false` when there is none.
    pub fn move_selection(&mut self, forward: bool) -> bool {
        let count = self.hunks().len();
        if count == 0 {
            self.selected = 0;
            return false;
        }
        self.selected = if forward {
            (self.selected + 1) % count
        } else {
            (self.selected + count - 1) % count
        };
        true
    }

    /// The conflict at `line` of the result, selected when there is one.
    pub fn select_line(&mut self, line: usize) -> bool {
        let Some(index) = self
            .hunks()
            .iter()
            .position(|hunk| hunk.lines.contains(&line))
        else {
            return false;
        };
        self.selected = index;
        true
    }

    /// The first line of the selected conflict, for the view to scroll to.
    pub fn selected_line(&self) -> Option<usize> {
        self.selected_hunk().map(|hunk| hunk.lines.start)
    }

    /// Settles the selected conflict with `with`, keeping the caret after
    /// what it became; `false` when there is no such conflict or the choice
    /// cannot settle it, such as a base Git did not write.
    pub fn choose(&mut self, with: Choice) -> bool {
        let Some(range) = merge_editor::hunk_range(self.text(), self.selected) else {
            return false;
        };
        let Some(hunk) = self.hunks().into_iter().nth(self.selected) else {
            return false;
        };
        let Some(lines) = merge_editor::settled_lines(self.text(), &hunk, with) else {
            return false;
        };
        // The conflict's last line carried the newline of the line after it,
        // or ended the text without one; the settled lines end the same way.
        let text = self.text();
        let ends_text = range.end == text.len() && !text.ends_with('\n');
        let mut replacement = lines.join("\n");
        if !lines.is_empty() && !ends_text {
            replacement.push('\n');
        }
        self.editor.replace_range(range, &replacement);
        let count = self.hunks().len();
        self.selected = self.selected.min(count.saturating_sub(1));
        true
    }

    /// Settles every conflict with `with`; `false` when the text cannot, in
    /// which case nothing is settled.
    pub fn choose_all(&mut self, with: Choice) -> bool {
        let Some(text) = merge_editor::choose_all(self.text(), with) else {
            return false;
        };
        self.editor.set_text(&text);
        self.selected = 0;
        true
    }

    /// Whether the result differs from the file as it was read.
    pub fn dirty(&self) -> bool {
        self.editor.text().as_bytes() != self.expected.as_slice()
    }

    /// Whether the result can be saved: read as text, no marker left, and no
    /// save on its way.
    pub fn can_save(&self) -> bool {
        self.editable() && !self.has_markers() && !self.saving
    }

    /// The job that writes the result and stages it; `None` while it cannot
    /// be saved.
    pub fn save_job(&self) -> Option<RefJob> {
        if !self.can_save() {
            return None;
        }
        Some(RefJob::SaveResolution {
            path: self.conflict.path.clone(),
            bytes: self.editor.text().as_bytes().to_vec(),
            expected: self.expected.clone(),
        })
    }

    /// Why the last save did not go through.
    pub fn failed(&mut self, sentence: String) {
        self.saving = false;
        self.failure = Some(sentence);
    }

    /// The file changed on disk since it was read: nothing was written, and
    /// the sentence says so until the file is read again.
    pub fn disk_changed(&mut self) {
        self.saving = false;
        self.changed = true;
        self.failure = Some(
            "The file changed on disk since it was read; nothing was written. Your edit is \\
             kept here \u{2014} read the file again to compare, or keep the edit and save to \\
             overwrite the file."
                .to_string(),
        );
    }

    /// What reading the file again brought after it changed: `expected` is
    /// the file on disk now, so the next save overwrites it; the edit is kept
    /// with `keep_edit`, or replaced by the file.
    pub fn reread(&mut self, read: &crate::git_io::MergeFileRead, keep_edit: bool) {
        let edited = self.editor.text().to_string();
        let selected = self.selected;
        self.loaded(read);
        if keep_edit && self.editable() {
            self.editor.set_text(&edited);
            self.selected = selected;
            self.failure = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_git::desktop::merge_ops::ConflictFile;
    use pitui_git::desktop::{ConflictKind, Version};

    const CONFLICT: &str = "shared\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\ntail\n";

    fn read(result: &str) -> crate::git_io::MergeFileRead {
        let present = |text: &str| {
            FileRead::Present(ConflictFile {
                bytes: text.as_bytes().to_vec(),
                size: text.len() as u64,
            })
        };
        crate::git_io::MergeFileRead {
            result: present(result),
            ours: present("shared\nours\ntail\n"),
            theirs: present("shared\ntheirs\ntail\n"),
            base: FileRead::Missing,
        }
    }

    /// An unmerged path whose sides both have the file.
    fn conflict() -> Conflict {
        Conflict {
            path: GitPath::from("a.txt"),
            kind: ConflictKind::BothModified,
            binary: false,
            base: None,
            ours: Some(Version {
                oid: pitui_core::CommitHash("1".repeat(40)),
                mode: "100644".to_string(),
            }),
            theirs: Some(Version {
                oid: pitui_core::CommitHash("2".repeat(40)),
                mode: "100644".to_string(),
            }),
            extra_stages: 0,
        }
    }

    fn editor() -> ConflictEditor {
        let mut editor =
            ConflictEditor::opening(conflict(), "HEAD".to_string(), "topic".to_string());
        assert_eq!(editor.read, None);
        assert!(!editor.editable());
        editor.loaded(&read(CONFLICT));
        assert_eq!(editor.read, Some(Ok(())));
        editor
    }

    #[test]
    fn the_loaded_file_is_the_result_with_its_sides_and_its_bytes() {
        let editor = editor();
        assert_eq!(editor.text(), CONFLICT);
        assert_eq!(editor.expected, CONFLICT.as_bytes());
        assert_eq!(
            editor.ours,
            VersionText::Text("shared\nours\ntail\n".to_string())
        );
        assert_eq!(editor.base, VersionText::Missing);
        assert!(editor.three_column);
        assert!(!editor.dirty());
        assert_eq!(editor.selected_line(), Some(1));
    }

    #[test]
    fn a_choice_settles_the_selected_conflict_and_keeps_the_caret_after_it() {
        let mut editor = editor();
        editor
            .editor
            .move_cursor(crate::commit_editor::Movement::LineStart, false);
        assert!(editor.choose(Choice::Theirs));
        assert_eq!(editor.text(), "shared\ntheirs\ntail\n");
        assert_eq!(editor.editor.cursor(), "shared\ntheirs\n".len());
        assert!(editor.dirty());
        assert!(!editor.has_markers());
        assert!(editor.can_save());
        assert!(!editor.choose(Choice::Ours));
        editor.selected = 3;
        assert_eq!(editor.selected_hunk(), None);
    }

    #[test]
    fn a_conflict_ending_the_file_keeps_the_files_last_newline_or_lack_of_it() {
        let mut editor = editor();
        editor.loaded(&read(CONFLICT));
        editor.editor.select_all();
        editor
            .editor
            .replace_range(0..editor.editor.text().len(), CONFLICT.trim_end());
        assert!(editor.choose(Choice::Both));
        assert_eq!(editor.text(), "shared\nours\ntheirs\ntail");
        editor.loaded(&read("a\n<<<<<<< HEAD\no\n=======\nt\n>>>>>>> x\n"));
        assert!(editor.choose(Choice::Ours));
        assert_eq!(editor.text(), "a\no\n");
    }

    #[test]
    fn every_conflict_is_settled_at_once_or_none_is() {
        let mut editor = editor();
        assert!(editor.choose_all(Choice::Both));
        assert_eq!(editor.text(), "shared\nours\ntheirs\ntail\n");
        editor.loaded(&read(CONFLICT));
        assert!(!editor.choose_all(Choice::Base));
        assert_eq!(editor.text(), CONFLICT);
        assert!(editor.save_job().is_none(), "no save while markers remain");
        assert!(editor.choose_all(Choice::Both));
        let Some(RefJob::SaveResolution {
            path,
            bytes,
            expected,
        }) = editor.save_job()
        else {
            panic!("expected a save once the markers are gone")
        };
        assert_eq!(path, GitPath::from("a.txt"));
        assert_eq!(editor.path(), &GitPath::from("a.txt"));
        assert_eq!(bytes, "shared\nours\ntheirs\ntail\n".as_bytes());
        assert_eq!(expected, CONFLICT.as_bytes());
    }

    #[test]
    fn the_selection_moves_and_wraps() {
        let mut editor = editor();
        // One conflict: moving wraps to it again.
        assert!(editor.move_selection(true));
        assert_eq!(editor.selected, 0);
        assert!(editor.choose(Choice::Ours));
        assert!(!editor.move_selection(true));
        assert_eq!(editor.selected, 0);
        let two = "<<<<<<< a\n1\n=======\n2\n>>>>>>> b\nmid\n<<<<<<< a\n3\n=======\n4\n>>>>>>> b\n";
        editor.loaded(&read(two));
        assert!(editor.move_selection(true));
        assert_eq!(editor.selected_line(), Some(6));
        assert!(editor.move_selection(true));
        assert_eq!(editor.selected, 0);
        assert!(editor.select_line(6));
        assert_eq!(editor.selected, 1);
        // The end marker still belongs to its conflict; the line between the
        // two conflicts belongs to neither.
        assert!(editor.select_line(4));
        assert_eq!(editor.selected, 0);
        assert!(!editor.select_line(5));
        assert_eq!(editor.selected, 0);
    }

    #[test]
    fn a_file_that_cannot_be_edited_here_says_why_and_offers_no_save() {
        let mut editor = editor();
        editor.loaded(&read(CONFLICT));
        editor.conflict.binary = true;
        editor.loaded(&read(CONFLICT));
        assert_eq!(editor.kind(), ConflictKind::BothModified);
        assert_eq!(
            editor.read,
            Some(Err(
                "This is a binary file: take a side or open it in an external tool.".to_string()
            ))
        );
        assert!(!editor.editable());
        assert_eq!(editor.save_job(), None);
        editor.conflict.binary = false;
        editor.loaded(&crate::git_io::MergeFileRead {
            result: FileRead::TooLarge { size: 4096 },
            ..read(CONFLICT)
        });
        assert!(
            editor
                .read
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("4096 bytes")
        );
        editor.loaded(&crate::git_io::MergeFileRead {
            result: FileRead::Present(ConflictFile {
                bytes: vec![0xff, 0xfe, b'a'],
                size: 3,
            }),
            ..read(CONFLICT)
        });
        assert!(
            editor
                .read
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("UTF-8")
        );
        editor.loaded(&crate::git_io::MergeFileRead {
            result: FileRead::Missing,
            ..read(CONFLICT)
        });
        assert_eq!(editor.read, Some(Ok(())));
        assert_eq!(editor.text(), "");
        assert!(editor.expected.is_empty());
    }

    #[test]
    fn a_changed_file_keeps_the_edit_until_it_is_read_again() {
        let mut editor = editor();
        assert!(editor.choose(Choice::Ours));
        editor.saving = true;
        editor.disk_changed();
        assert!(!editor.saving);
        assert!(editor.changed);
        assert!(
            editor
                .failure
                .as_deref()
                .unwrap()
                .contains("changed on disk")
        );
        assert_eq!(editor.text(), "shared\nours\ntail\n");
        let mut disk = read("other\n<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> topic\n");
        disk.ours = FileRead::Missing;
        editor.reread(&disk, true);
        assert_eq!(editor.text(), "shared\nours\ntail\n");
        assert_eq!(editor.expected, disk.result_text().as_bytes());
        assert!(!editor.changed);
        assert!(editor.failure.is_none());
        assert_eq!(editor.ours, VersionText::Missing);
        editor.reread(&disk, false);
        assert_eq!(editor.text(), disk.result_text());
    }

    impl crate::git_io::MergeFileRead {
        fn result_text(&self) -> String {
            let FileRead::Present(file) = &self.result else {
                panic!("expected the file on disk")
            };
            String::from_utf8(file.bytes.clone()).unwrap()
        }
    }
}
