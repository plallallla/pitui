use super::{CommitHash, GitPath, HunkSummary};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiffLineKind {
    Context,
    Addition,
    Deletion,
    Metadata,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffLine {
    pub old_line_no: Option<u32>,
    pub new_line_no: Option<u32>,
    pub kind: DiffLineKind,
    /// Text without the leading unified-diff marker.
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffHunk {
    pub header: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<DiffLine>,
}

impl DiffHunk {
    pub fn summary(&self) -> HunkSummary {
        HunkSummary {
            header: self.header.clone(),
            additions: self
                .lines
                .iter()
                .filter(|line| line.kind == DiffLineKind::Addition)
                .count(),
            deletions: self
                .lines
                .iter()
                .filter(|line| line.kind == DiffLineKind::Deletion)
                .count(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileDiff {
    pub commit: CommitHash,
    pub path: GitPath,
    pub old_path: Option<GitPath>,
    pub header: Vec<String>,
    pub hunks: Vec<DiffHunk>,
    pub is_binary: bool,
}

impl FileDiff {
    pub fn empty(commit: CommitHash, path: GitPath, old_path: Option<GitPath>) -> Self {
        Self {
            commit,
            path,
            old_path,
            header: Vec::new(),
            hunks: Vec::new(),
            is_binary: false,
        }
    }

    pub fn summaries(&self) -> Vec<HunkSummary> {
        self.hunks.iter().map(DiffHunk::summary).collect()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiffCellKind {
    Empty,
    Context,
    Added,
    Deleted,
    Modified,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SideBySideRow {
    pub left_line_no: Option<u32>,
    pub left_text: Option<String>,
    pub left_kind: DiffCellKind,
    /// Index into [`DiffHunk::lines`] of the line the left side shows; `None`
    /// when that side is empty.
    pub left_index: Option<usize>,
    pub right_line_no: Option<u32>,
    pub right_text: Option<String>,
    pub right_kind: DiffCellKind,
    /// Index into [`DiffHunk::lines`] of the line the right side shows; `None`
    /// when that side is empty.
    pub right_index: Option<usize>,
}

impl SideBySideRow {
    fn context(line: &DiffLine, index: usize) -> Self {
        Self {
            left_line_no: line.old_line_no,
            left_text: Some(line.text.clone()),
            left_kind: DiffCellKind::Context,
            left_index: Some(index),
            right_line_no: line.new_line_no,
            right_text: Some(line.text.clone()),
            right_kind: DiffCellKind::Context,
            right_index: Some(index),
        }
    }

    /// `deleted` and `added` are the lines of the two sides with their index
    /// into the hunk, which is what a line-level selection names.
    fn pair(deleted: Option<(usize, &DiffLine)>, added: Option<(usize, &DiffLine)>) -> Self {
        let modified = deleted.is_some() && added.is_some();
        Self {
            left_line_no: deleted.and_then(|(_, line)| line.old_line_no),
            left_text: deleted.map(|(_, line)| line.text.clone()),
            left_kind: match (deleted.is_some(), modified) {
                (false, _) => DiffCellKind::Empty,
                (true, true) => DiffCellKind::Modified,
                (true, false) => DiffCellKind::Deleted,
            },
            left_index: deleted.map(|(index, _)| index),
            right_line_no: added.and_then(|(_, line)| line.new_line_no),
            right_text: added.map(|(_, line)| line.text.clone()),
            right_kind: match (added.is_some(), modified) {
                (false, _) => DiffCellKind::Empty,
                (true, true) => DiffCellKind::Modified,
                (true, false) => DiffCellKind::Added,
            },
            right_index: added.map(|(index, _)| index),
        }
    }
}

/// Converts a parsed hunk to aligned rows. Consecutive deletion/addition runs
/// are paired by position, which is considerably more useful than pairing only
/// one adjacent `-`/`+` line.
pub fn side_by_side_rows(hunk: &DiffHunk) -> Vec<SideBySideRow> {
    let mut rows = Vec::new();
    let mut index = 0;

    while index < hunk.lines.len() {
        match hunk.lines[index].kind {
            DiffLineKind::Context => {
                rows.push(SideBySideRow::context(&hunk.lines[index], index));
                index += 1;
            }
            DiffLineKind::Metadata => {
                let line = &hunk.lines[index];
                rows.push(SideBySideRow {
                    left_line_no: None,
                    left_text: Some(line.text.clone()),
                    left_kind: DiffCellKind::Context,
                    left_index: Some(index),
                    right_line_no: None,
                    right_text: Some(line.text.clone()),
                    right_kind: DiffCellKind::Context,
                    right_index: Some(index),
                });
                index += 1;
            }
            DiffLineKind::Deletion => {
                let delete_start = index;
                while index < hunk.lines.len() && hunk.lines[index].kind == DiffLineKind::Deletion {
                    index += 1;
                }
                let add_start = index;
                while index < hunk.lines.len() && hunk.lines[index].kind == DiffLineKind::Addition {
                    index += 1;
                }

                let deletes = &hunk.lines[delete_start..add_start];
                let adds = &hunk.lines[add_start..index];
                for pair_index in 0..deletes.len().max(adds.len()) {
                    rows.push(SideBySideRow::pair(
                        deletes
                            .get(pair_index)
                            .map(|line| (delete_start + pair_index, line)),
                        adds.get(pair_index)
                            .map(|line| (add_start + pair_index, line)),
                    ));
                }
            }
            DiffLineKind::Addition => {
                rows.push(SideBySideRow::pair(None, Some((index, &hunk.lines[index]))));
                index += 1;
            }
        }
    }

    rows
}

/// The lines of one file's patch before the first hunk, decoded.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct PatchHeader {
    /// Path on the old side, without the `a/` prefix; `None` for a new file.
    pub old_path: Option<String>,
    /// Path on the new side, without the `b/` prefix; equals old_path unless renamed.
    pub new_path: String,
    /// Mode before the change, e.g. `0o100644`, `0o120000` (symlink) or
    /// `0o160000` (gitlink); `None` for a new file.
    pub old_mode: Option<u32>,
    /// Mode after the change; `None` for a deleted file.
    pub new_mode: Option<u32>,
    /// Rename/copy similarity from `similarity index 92%`.
    pub similarity: Option<u8>,
    /// The whole patch is binary: sizes/metadata only, no hunks.
    pub binary: bool,
    /// Header lines as Git wrote them (without the trailing newline), for display.
    pub lines: Vec<String>,
}

/// Which sides of a patch end without a trailing newline.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct NoNewline {
    pub old: bool,
    pub new: bool,
}

/// One file's unified diff: header, hunks, and the end-of-file markers.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct FilePatch {
    pub header: PatchHeader,
    pub hunks: Vec<DiffHunk>,
    pub no_newline: NoNewline,
}

/// Parses the unified diff of one file as `git diff --no-color` prints it.
/// `None` when `text` has no `diff --git` line (nothing changed for the path).
pub fn parse_file_patch(text: &str) -> Option<FilePatch> {
    let lines = split_lines(text);
    let start = lines
        .iter()
        .position(|line| line.starts_with("diff --git "))?;

    let mut patch = FilePatch::default();
    // A mode-only change prints no `---`/`+++`, so the names start out coming
    // from the `diff --git` line and are overridden when those lines exist.
    if let Some((old_path, new_path)) = diff_git_paths(lines[start]) {
        patch.header.old_path = Some(old_path);
        patch.header.new_path = new_path;
    }
    patch.header.lines.push(lines[start].to_string());

    let mut hunk: Option<DiffHunk> = None;
    let mut old_line = 0u32;
    let mut new_line = 0u32;
    let mut last_kind: Option<DiffLineKind> = None;

    for line in &lines[start + 1..] {
        let line: &str = line;
        if line.starts_with("diff --git ") {
            break;
        }

        if let Some((old_start, old_count, new_start, new_count)) = parse_hunk_header(line) {
            if let Some(finished) = hunk.take() {
                patch.hunks.push(finished);
            }
            old_line = old_start;
            new_line = new_start;
            last_kind = None;
            hunk = Some(DiffHunk {
                header: line.to_string(),
                old_start,
                old_count,
                new_start,
                new_count,
                lines: Vec::new(),
            });
            continue;
        }

        let Some(current) = hunk.as_mut() else {
            if !apply_header_line(&mut patch.header, line) {
                break;
            }
            continue;
        };

        if line.starts_with('\\') {
            // The marker follows the line it belongs to; a context line sits on
            // both sides, so neither side ended with a newline.
            if matches!(
                last_kind,
                Some(DiffLineKind::Context | DiffLineKind::Deletion)
            ) {
                patch.no_newline.old = true;
            }
            if matches!(
                last_kind,
                Some(DiffLineKind::Context | DiffLineKind::Addition)
            ) {
                patch.no_newline.new = true;
            }
            continue;
        }

        // Git writes an empty context line as a single space, but a truncated
        // patch may carry a bare empty line instead.
        let (kind, text): (DiffLineKind, &str) = match line.as_bytes().first() {
            None => (DiffLineKind::Context, ""),
            Some(b' ') => (DiffLineKind::Context, &line[1..]),
            Some(b'-') => (DiffLineKind::Deletion, &line[1..]),
            Some(b'+') => (DiffLineKind::Addition, &line[1..]),
            Some(_) => break,
        };

        let (old_line_no, new_line_no) = match kind {
            DiffLineKind::Deletion => {
                let number = old_line;
                old_line = old_line.saturating_add(1);
                (Some(number), None)
            }
            DiffLineKind::Addition => {
                let number = new_line;
                new_line = new_line.saturating_add(1);
                (None, Some(number))
            }
            _ => {
                let numbers = (old_line, new_line);
                old_line = old_line.saturating_add(1);
                new_line = new_line.saturating_add(1);
                (Some(numbers.0), Some(numbers.1))
            }
        };
        current.lines.push(DiffLine {
            old_line_no,
            new_line_no,
            kind,
            text: text.to_string(),
        });
        last_kind = Some(kind);
    }

    if let Some(finished) = hunk.take() {
        patch.hunks.push(finished);
    }
    Some(patch)
}

/// Splits on `\n`, keeping `\r` so CRLF content survives, and dropping only the
/// empty segment that a trailing newline leaves behind.
fn split_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

/// Reads one line of the header into `header`; returns `false` when the rest
/// of the text no longer belongs to this file (binary payload, next patch).
fn apply_header_line(header: &mut PatchHeader, line: &str) -> bool {
    header.lines.push(line.to_string());

    if let Some(raw) = line.strip_prefix("--- ") {
        header.old_path = header_path(raw, "a/");
    } else if let Some(raw) = line.strip_prefix("+++ ") {
        match header_path(raw, "b/") {
            Some(path) => header.new_path = path,
            // `+++ /dev/null`: the file is gone, so it keeps its old name.
            None => {
                header.new_path = header.old_path.clone().unwrap_or_default();
                header.new_mode = None;
            }
        }
    } else if let Some(mode) = line.strip_prefix("old mode ") {
        header.old_mode = parse_mode(mode);
    } else if let Some(mode) = line.strip_prefix("new mode ") {
        header.new_mode = parse_mode(mode);
    } else if let Some(mode) = line.strip_prefix("new file mode ") {
        header.new_mode = parse_mode(mode);
        header.old_mode = None;
        header.old_path = None;
    } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
        header.old_mode = parse_mode(mode);
        header.new_mode = None;
    } else if let Some(index) = line.strip_prefix("similarity index ") {
        header.similarity = index.strip_suffix('%').and_then(|value| value.parse().ok());
    } else if let Some(path) = line.strip_prefix("rename from ") {
        header.old_path = Some(unquote_path(path));
    } else if let Some(path) = line.strip_prefix("rename to ") {
        header.new_path = unquote_path(path);
    } else if let Some(path) = line.strip_prefix("copy from ") {
        header.old_path = Some(unquote_path(path));
    } else if let Some(path) = line.strip_prefix("copy to ") {
        header.new_path = unquote_path(path);
    }

    if line.starts_with("Binary files ") || line == "GIT binary patch" {
        header.binary = true;
        return false;
    }
    true
}

/// Reads `@@ -1,3 +1,4 @@`; a missing count means a single line.
fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    if !line.starts_with("@@ ") {
        return None;
    }
    let mut fields = line.split_whitespace();
    fields.next()?;
    let (old_start, old_count) = parse_range(fields.next()?, '-')?;
    let (new_start, new_count) = parse_range(fields.next()?, '+')?;
    Some((old_start, old_count, new_start, new_count))
}

fn parse_range(token: &str, marker: char) -> Option<(u32, u32)> {
    let token = token.strip_prefix(marker)?;
    let (start, count) = token
        .split_once(',')
        .map_or((token, "1"), |(start, count)| (start, count));
    Some((start.parse().ok()?, count.parse().ok()?))
}

fn parse_mode(value: &str) -> Option<u32> {
    u32::from_str_radix(value.trim(), 8).ok()
}

/// Splits the two paths of a `diff --git` line. Paths may contain spaces, so
/// the split is searched from the end; only used for patches that print no
/// `---`/`+++` lines.
fn diff_git_paths(line: &str) -> Option<(String, String)> {
    let value = line.strip_prefix("diff --git ")?;
    let split = value.rfind(" \"b/").or_else(|| value.rfind(" b/"))?;
    let old = unquote_path(value[..split].trim());
    let new = unquote_path(value[split + 1..].trim());
    Some((strip_present(old, "a/"), strip_present(new, "b/")))
}

/// Decodes one path of a `---`/`+++` line; `None` for `/dev/null`.
fn header_path(raw: &str, prefix: &str) -> Option<String> {
    if raw == "/dev/null" {
        return None;
    }
    Some(strip_present(unquote_path(raw), prefix))
}

fn strip_present(path: String, prefix: &str) -> String {
    let stripped = path.strip_prefix(prefix).map(str::to_string);
    stripped.unwrap_or(path)
}

/// Removes the quotes of a C-style quoted path and decodes its escapes; the
/// octal escapes hold raw bytes, so they are joined before decoding as UTF-8.
pub fn unquote_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    if !(bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"') {
        return raw.to_string();
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut decoded = Vec::with_capacity(inner.len());
    let mut index = 0;
    while index < inner.len() {
        if inner[index] != b'\\' {
            decoded.push(inner[index]);
            index += 1;
            continue;
        }
        index += 1;
        if index >= inner.len() {
            break;
        }
        match inner[index] {
            b'a' => decoded.push(0x07),
            b'b' => decoded.push(0x08),
            b't' => decoded.push(b'\t'),
            b'n' => decoded.push(b'\n'),
            b'v' => decoded.push(0x0b),
            b'f' => decoded.push(0x0c),
            b'r' => decoded.push(b'\r'),
            digit @ b'0'..=b'7' => {
                let mut value = u32::from(digit - b'0');
                let mut consumed = 1;
                while consumed < 3
                    && inner
                        .get(index + consumed)
                        .is_some_and(|byte| (b'0'..=b'7').contains(byte))
                {
                    value = value * 8 + u32::from(inner[index + consumed] - b'0');
                    consumed += 1;
                }
                decoded.push(value as u8);
                index += consumed - 1;
            }
            other => decoded.push(other),
        }
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Longest token run `inline_changes` diffs; longer lines are highlighted as a
/// whole by the caller instead.
pub const MAX_INLINE_TOKENS: usize = 400;

/// Byte ranges (start, end) of the parts of `old`/`new` that differ, on char boundaries.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct InlineChanges {
    pub old: Vec<(usize, usize)>,
    pub new: Vec<(usize, usize)>,
}

/// Word-level difference between a deleted and an added line, for inline
/// highlighting. Runs longer than `MAX_INLINE_TOKENS` on either side yield no
/// ranges (the whole line is highlighted by the caller). CJK characters are
/// one token each; other word characters form tokens; whitespace and
/// punctuation are separate tokens.
pub fn inline_changes(old: &str, new: &str) -> InlineChanges {
    let old_tokens = tokenize(old);
    let new_tokens = tokenize(new);
    if old_tokens.len() > MAX_INLINE_TOKENS || new_tokens.len() > MAX_INLINE_TOKENS {
        return InlineChanges::default();
    }
    let (old_changed, new_changed) = changed_tokens(&old_tokens, &new_tokens);
    InlineChanges {
        old: changed_ranges(&old_tokens, &old_changed),
        new: changed_ranges(&new_tokens, &new_changed),
    }
}

fn changed_tokens(old: &[&str], new: &[&str]) -> (Vec<bool>, Vec<bool>) {
    let (old_len, new_len) = (old.len(), new.len());
    let width = new_len + 1;
    // Longest common suffix lengths, counting tokens; a run never exceeds
    // `MAX_INLINE_TOKENS`, so `u16` is plenty.
    let mut table = vec![0u16; (old_len + 1) * width];
    for old_index in (0..old_len).rev() {
        for new_index in (0..new_len).rev() {
            table[old_index * width + new_index] = if old[old_index] == new[new_index] {
                1 + table[(old_index + 1) * width + new_index + 1]
            } else {
                table[(old_index + 1) * width + new_index]
                    .max(table[old_index * width + new_index + 1])
            };
        }
    }

    let mut old_changed = vec![false; old_len];
    let mut new_changed = vec![false; new_len];
    let (mut old_index, mut new_index) = (0, 0);
    while old_index < old_len && new_index < new_len {
        if old[old_index] == new[new_index] {
            old_index += 1;
            new_index += 1;
        } else if table[(old_index + 1) * width + new_index]
            >= table[old_index * width + new_index + 1]
        {
            old_changed[old_index] = true;
            old_index += 1;
        } else {
            new_changed[new_index] = true;
            new_index += 1;
        }
    }
    old_changed[old_index..].fill(true);
    new_changed[new_index..].fill(true);
    (old_changed, new_changed)
}

/// Merges neighbouring changed tokens into whole-token byte ranges.
fn changed_ranges(tokens: &[&str], changed: &[bool]) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut offset = 0;
    for (token, is_changed) in tokens.iter().zip(changed) {
        let (start, end) = (offset, offset + token.len());
        offset = end;
        if *is_changed {
            match ranges.last_mut() {
                Some(last) if last.1 == start => last.1 = end,
                _ => ranges.push((start, end)),
            }
        }
    }
    ranges
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x3FFFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TokenKind {
    Word,
    Space,
    Single,
}

impl TokenKind {
    fn of(character: char) -> Self {
        if is_cjk(character) {
            Self::Single
        } else if character.is_alphanumeric() || character == '_' {
            Self::Word
        } else if character.is_whitespace() {
            Self::Space
        } else {
            Self::Single
        }
    }

    /// Only words and whitespace runs grow; every other token is one character.
    fn joins(self, next: Self) -> bool {
        self == next && matches!(self, Self::Word | Self::Space)
    }
}

fn tokenize(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut previous = TokenKind::Single;
    for (index, character) in text.char_indices() {
        let kind = TokenKind::of(character);
        if index > 0 && !previous.joins(kind) {
            tokens.push(&text[start..index]);
            start = index;
        }
        previous = kind;
    }
    if start < text.len() {
        tokens.push(&text[start..]);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_delete_and_add_runs() {
        let hunk = DiffHunk {
            header: "@@ -1,2 +1,3 @@".into(),
            old_start: 1,
            old_count: 2,
            new_start: 1,
            new_count: 3,
            lines: vec![
                DiffLine {
                    old_line_no: Some(1),
                    new_line_no: None,
                    kind: DiffLineKind::Deletion,
                    text: "old one".into(),
                },
                DiffLine {
                    old_line_no: Some(2),
                    new_line_no: None,
                    kind: DiffLineKind::Deletion,
                    text: "old two".into(),
                },
                DiffLine {
                    old_line_no: None,
                    new_line_no: Some(1),
                    kind: DiffLineKind::Addition,
                    text: "new one".into(),
                },
                DiffLine {
                    old_line_no: None,
                    new_line_no: Some(2),
                    kind: DiffLineKind::Addition,
                    text: "new two".into(),
                },
                DiffLine {
                    old_line_no: None,
                    new_line_no: Some(3),
                    kind: DiffLineKind::Addition,
                    text: "new three".into(),
                },
            ],
        };

        let rows = side_by_side_rows(&hunk);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].left_kind, DiffCellKind::Modified);
        assert_eq!(rows[1].right_kind, DiffCellKind::Modified);
        assert_eq!(rows[2].left_kind, DiffCellKind::Empty);
        assert_eq!(rows[2].right_kind, DiffCellKind::Added);
        // Each side names the line of the hunk it shows, so a selection can
        // hand an index back; an empty side names none.
        assert_eq!(
            rows.iter()
                .map(|row| (row.left_index, row.right_index))
                .collect::<Vec<_>>(),
            [(Some(0), Some(2)), (Some(1), Some(3)), (None, Some(4))]
        );
    }

    /// Joins patch lines the way Git prints them: newline separated, with a
    /// trailing newline.
    fn patch(lines: &[&str]) -> String {
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }

    #[test]
    fn parses_a_modification() {
        let text = patch(&[
            "diff --git a/src/main.rs b/src/main.rs",
            "index 1234567..89abcde 100644",
            "--- a/src/main.rs",
            "+++ b/src/main.rs",
            "@@ -1,5 +1,5 @@ fn main()",
            " fn main() {",
            "     let x = 1;",
            "-    let y = 2;",
            "+    let y = 3;",
            " }",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.header.old_path.as_deref(), Some("src/main.rs"));
        assert_eq!(parsed.header.new_path, "src/main.rs");
        assert_eq!(
            parsed.header.lines,
            vec![
                "diff --git a/src/main.rs b/src/main.rs",
                "index 1234567..89abcde 100644",
                "--- a/src/main.rs",
                "+++ b/src/main.rs",
            ]
        );
        assert!(!parsed.header.binary);
        assert_eq!(parsed, parsed.clone());

        let hunk = &parsed.hunks[0];
        assert_eq!(hunk.header, "@@ -1,5 +1,5 @@ fn main()");
        assert_eq!(
            (
                hunk.old_start,
                hunk.old_count,
                hunk.new_start,
                hunk.new_count
            ),
            (1, 5, 1, 5)
        );
        let numbers: Vec<(Option<u32>, Option<u32>)> = hunk
            .lines
            .iter()
            .map(|line| (line.old_line_no, line.new_line_no))
            .collect();
        assert_eq!(
            numbers,
            vec![
                (Some(1), Some(1)),
                (Some(2), Some(2)),
                (Some(3), None),
                (None, Some(3)),
                (Some(4), Some(4)),
            ]
        );
        assert_eq!(hunk.lines[2].text, "    let y = 2;");
        assert_eq!(hunk.lines[2].kind, DiffLineKind::Deletion);
        assert_eq!(hunk.lines[3].kind, DiffLineKind::Addition);
    }

    #[test]
    fn parses_a_new_file() {
        let text = patch(&[
            "diff --git a/new.txt b/new.txt",
            "new file mode 100644",
            "index 0000000..e69de29",
            "--- /dev/null",
            "+++ b/new.txt",
            "@@ -0,0 +1,2 @@",
            "+hello",
            "+world",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.header.old_path, None);
        assert_eq!(parsed.header.old_mode, None);
        assert_eq!(parsed.header.new_mode, Some(0o100644));
        assert_eq!(parsed.header.new_path, "new.txt");
        assert_eq!(parsed.header.lines[1], "new file mode 100644");

        let hunk = &parsed.hunks[0];
        assert_eq!((hunk.old_start, hunk.old_count), (0, 0));
        assert!(
            hunk.lines
                .iter()
                .all(|line| line.kind == DiffLineKind::Addition)
        );
        assert_eq!(
            hunk.lines
                .iter()
                .map(|line| (line.old_line_no, line.new_line_no))
                .collect::<Vec<_>>(),
            vec![(None, Some(1)), (None, Some(2))]
        );
    }

    #[test]
    fn parses_a_deleted_file() {
        let text = patch(&[
            "diff --git a/old.txt b/old.txt",
            "deleted file mode 100644",
            "index e69de29..0000000",
            "--- a/old.txt",
            "+++ /dev/null",
            "@@ -1 +0,0 @@",
            "-bye",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.header.old_path.as_deref(), Some("old.txt"));
        assert_eq!(parsed.header.old_mode, Some(0o100644));
        // `+++ /dev/null` still names the file after the old side.
        assert_eq!(parsed.header.new_path, "old.txt");
        assert_eq!(parsed.header.new_mode, None);

        let hunk = &parsed.hunks[0];
        assert_eq!(
            (
                hunk.old_start,
                hunk.old_count,
                hunk.new_start,
                hunk.new_count
            ),
            (1, 1, 0, 0)
        );
        assert_eq!(hunk.lines.len(), 1);
        assert_eq!(hunk.lines[0].kind, DiffLineKind::Deletion);
        assert_eq!(hunk.lines[0].old_line_no, Some(1));
        assert_eq!(hunk.lines[0].new_line_no, None);
    }

    #[test]
    fn parses_a_pure_rename() {
        let text = patch(&[
            "diff --git a/from.txt b/to.txt",
            "similarity index 90%",
            "rename from from.txt",
            "rename to to.txt",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.header.old_path.as_deref(), Some("from.txt"));
        assert_eq!(parsed.header.new_path, "to.txt");
        assert_eq!(parsed.header.similarity, Some(90));
        assert!(parsed.hunks.is_empty());
    }

    #[test]
    fn parses_a_rename_to_a_path_with_spaces() {
        let text = patch(&[
            "diff --git a/from.txt b/to day.txt",
            "similarity index 100%",
            "rename from from.txt",
            "rename to to day.txt",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.header.old_path.as_deref(), Some("from.txt"));
        assert_eq!(parsed.header.new_path, "to day.txt");
        assert!(parsed.hunks.is_empty());
    }

    #[test]
    fn parses_a_mode_change_without_hunks() {
        let text = patch(&[
            "diff --git a/run.sh b/run.sh",
            "old mode 100644",
            "new mode 100755",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.header.old_mode, Some(0o100644));
        assert_eq!(parsed.header.new_mode, Some(0o100755));
        assert_eq!(parsed.header.new_path, "run.sh");
        assert!(parsed.hunks.is_empty());
        assert_eq!(parsed.header.lines.len(), 3);
    }

    #[test]
    fn parses_mode_lines_alongside_a_content_change() {
        let text = patch(&[
            "diff --git a/a.txt b/a.txt",
            "old mode 100644",
            "new mode 100755",
            "index 4cb29ea..ddc897f",
            "--- a/a.txt",
            "+++ b/a.txt",
            "@@ -1,3 +1,3 @@",
            " one",
            "-two",
            "+TWO",
            " three",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.header.old_mode, Some(0o100644));
        assert_eq!(parsed.header.new_mode, Some(0o100755));
        assert_eq!(parsed.header.new_path, "a.txt");
        assert_eq!(parsed.hunks.len(), 1);
        assert_eq!(parsed.hunks[0].lines.len(), 4);
        // diff --git, old mode, new mode, index, ---, +++
        assert_eq!(parsed.header.lines.len(), 6);
    }

    #[test]
    fn parses_a_binary_file() {
        let text = patch(&[
            "diff --git a/logo.png b/logo.png",
            "index 1234567..89abcde 100644",
            "Binary files a/logo.png and b/logo.png differ",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert!(parsed.header.binary);
        assert!(parsed.hunks.is_empty());
        assert_eq!(parsed.header.new_path, "logo.png");
    }

    #[test]
    fn skips_the_payload_of_a_git_binary_patch() {
        let text = patch(&[
            "diff --git a/logo.png b/logo.png",
            "index 1234567..89abcde 100644",
            "GIT binary patch",
            "literal 12",
            "zcmZovkKXmzPrQ",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert!(parsed.header.binary);
        assert!(parsed.hunks.is_empty());
        assert_eq!(parsed.header.lines.len(), 3);
    }

    #[test]
    fn no_newline_after_an_addition() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -0,0 +1 @@",
            "+text",
            "\\ No newline at end of file",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(
            parsed.no_newline,
            NoNewline {
                old: false,
                new: true
            }
        );
        // The marker is reported through `no_newline`, not as a line.
        assert_eq!(parsed.hunks[0].lines.len(), 1);
    }

    #[test]
    fn no_newline_after_a_deletion() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1 +0,0 @@",
            "-text",
            "\\ No newline at end of file",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(
            parsed.no_newline,
            NoNewline {
                old: true,
                new: false
            }
        );
    }

    #[test]
    fn no_newline_after_a_context_line() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1 +1 @@",
            " text",
            "\\ No newline at end of file",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(
            parsed.no_newline,
            NoNewline {
                old: true,
                new: true
            }
        );
    }

    #[test]
    fn no_newline_marker_after_a_changed_last_line() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1 +1 @@",
            "-old",
            "\\ No newline at end of file",
            "+new",
            "\\ No newline at end of file",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(
            parsed.no_newline,
            NoNewline {
                old: true,
                new: true
            }
        );
    }

    #[test]
    fn parses_several_hunks_with_their_own_numbers() {
        let text = patch(&[
            "diff --git a/x.rs b/x.rs",
            "--- a/x.rs",
            "+++ b/x.rs",
            "@@ -1,3 +1,3 @@",
            " a",
            "-b",
            "+B",
            " c",
            "@@ -10 +10 @@",
            "-d",
            "+D",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.hunks.len(), 2);
        assert_eq!(
            (parsed.hunks[0].old_start, parsed.hunks[0].new_start,),
            (1, 1)
        );
        assert_eq!(parsed.hunks[0].lines[1].old_line_no, Some(2));
        // A count may be omitted, which means a single line.
        assert_eq!(
            (
                parsed.hunks[1].header.as_str(),
                parsed.hunks[1].old_start,
                parsed.hunks[1].old_count,
                parsed.hunks[1].new_start,
                parsed.hunks[1].new_count,
            ),
            ("@@ -10 +10 @@", 10, 1, 10, 1)
        );
        assert_eq!(parsed.hunks[1].lines[0].old_line_no, Some(10));
        assert_eq!(parsed.hunks[1].lines[1].new_line_no, Some(10));
    }

    #[test]
    fn keeps_carriage_returns_and_tabs() {
        let text = concat!(
            "diff --git a/crlf.txt b/crlf.txt\n",
            "--- a/crlf.txt\n",
            "+++ b/crlf.txt\n",
            "@@ -1,3 +1,3 @@\n",
            " \tkeep\r\n",
            "-old\r\n",
            "+new\r\n",
        );

        let parsed = parse_file_patch(text).expect("a patch");
        let texts: Vec<&str> = parsed.hunks[0]
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(texts, vec!["\tkeep\r", "old\r", "new\r"]);
    }

    #[test]
    fn parses_empty_context_lines() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1,4 +1,4 @@",
            " one",
            " ",
            "",
            " two",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        let lines = &parsed.hunks[0].lines;
        assert_eq!(lines.len(), 4);
        assert_eq!(
            (lines[1].kind, lines[1].text.as_str(),),
            (DiffLineKind::Context, "")
        );
        assert_eq!(
            (lines[1].old_line_no, lines[1].new_line_no),
            (Some(2), Some(2))
        );
        // A bare empty line stands in for a context line in truncated patches.
        assert_eq!(
            (lines[2].kind, lines[2].text.as_str(),),
            (DiffLineKind::Context, "")
        );
        assert_eq!(
            (lines[2].old_line_no, lines[2].new_line_no),
            (Some(3), Some(3))
        );
        assert_eq!(lines[3].text, "two");
    }

    #[test]
    fn decodes_quoted_paths() {
        let text = r#"diff --git "a/caf\303\251.txt" "b/caf\303\251.txt"
index 1234567..89abcde 100644
--- "a/caf\303\251.txt"
+++ "b/caf\303\251.txt"
@@ -1 +1 @@
-x
+y
"#;

        let parsed = parse_file_patch(text).expect("a patch");
        assert_eq!(parsed.header.old_path.as_deref(), Some("café.txt"));
        assert_eq!(parsed.header.new_path, "café.txt");
    }

    #[test]
    fn keeps_spaces_in_paths() {
        let text = patch(&[
            "diff --git a/a b.txt b/a b.txt",
            "--- a/a b.txt",
            "+++ b/a b.txt",
            "@@ -1 +1 @@",
            "-x",
            "+y",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.header.old_path.as_deref(), Some("a b.txt"));
        assert_eq!(parsed.header.new_path, "a b.txt");
    }

    #[test]
    fn returns_none_without_a_diff_line() {
        assert_eq!(parse_file_patch(""), None);
        assert_eq!(parse_file_patch("@@ -1 +1 @@\n-x\n+y\n"), None);
    }

    #[test]
    fn stops_at_the_next_file() {
        let text = patch(&[
            "diff --git a/one.txt b/one.txt",
            "--- a/one.txt",
            "+++ b/one.txt",
            "@@ -1 +1 @@",
            "-x",
            "+y",
            "diff --git a/two.txt b/two.txt",
            "--- a/two.txt",
            "+++ b/two.txt",
            "@@ -1 +1 @@",
            "-p",
            "+q",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.header.new_path, "one.txt");
        assert_eq!(parsed.hunks.len(), 1);
        assert_eq!(parsed.hunks[0].lines.len(), 2);
        assert_eq!(parsed.header.lines.len(), 3);
    }

    #[test]
    fn stops_at_an_unrecognized_line() {
        let text = patch(&[
            "diff --git a/one.txt b/one.txt",
            "--- a/one.txt",
            "+++ b/one.txt",
            "@@ -1 +1 @@",
            " x",
            "only in drafts: leftover",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        assert_eq!(parsed.hunks[0].lines.len(), 1);
    }

    #[test]
    fn inline_changes_marks_the_differing_token() {
        let changes = inline_changes("let x = 1;", "let x = 2;");
        assert_eq!(changes.old, vec![(8, 9)]);
        assert_eq!(changes.new, vec![(8, 9)]);
        assert_eq!(&"let x = 1;"[changes.old[0].0..changes.old[0].1], "1");
        assert_eq!(&"let x = 2;"[changes.new[0].0..changes.new[0].1], "2");
    }

    #[test]
    fn inline_changes_are_empty_for_identical_lines() {
        assert_eq!(inline_changes("same", "same"), InlineChanges::default());
        assert_eq!(inline_changes("", ""), InlineChanges::default());
    }

    #[test]
    fn inline_changes_treat_cjk_characters_as_tokens() {
        let changes = inline_changes("新增文件", "新增档案");
        assert_eq!(changes.old, vec![(6, 12)]);
        assert_eq!(changes.new, vec![(6, 12)]);
        assert_eq!(&"新增文件"[6..12], "文件");
        assert_eq!(&"新增档案"[6..12], "档案");
    }

    #[test]
    fn inline_changes_cover_wholly_different_lines() {
        let changes = inline_changes("a", "b");
        assert_eq!(changes.old, vec![(0, 1)]);
        assert_eq!(changes.new, vec![(0, 1)]);

        let added = inline_changes("", "new text");
        assert_eq!(added.old, Vec::new());
        assert_eq!(added.new, vec![(0, 8)]);
    }

    #[test]
    fn inline_changes_give_up_on_long_lines() {
        let long = "word ".repeat(MAX_INLINE_TOKENS);
        let changes = inline_changes(&long, &(long.clone() + "tail"));
        assert_eq!(changes, InlineChanges::default());
    }

    #[test]
    fn parsed_hunks_feed_side_by_side_rows() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1,3 +1,3 @@",
            " one",
            "-old",
            "+new",
            " two",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        let rows = side_by_side_rows(&parsed.hunks[0]);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].left_kind, DiffCellKind::Modified);
        assert_eq!(rows[1].right_kind, DiffCellKind::Modified);
        assert_eq!(rows[1].left_line_no, Some(2));
        assert_eq!(rows[1].right_line_no, Some(2));
        assert_eq!(rows[1].left_text.as_deref(), Some("old"));
        assert_eq!(rows[1].right_text.as_deref(), Some("new"));
    }

    #[test]
    fn rows_name_the_line_each_side_shows() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1,5 +1,5 @@",
            " one",
            "-two",
            "+TWO",
            " three",
            "+four",
        ]);

        let parsed = parse_file_patch(&text).expect("a patch");
        let rows = side_by_side_rows(&parsed.hunks[0]);
        let indices: Vec<(Option<usize>, Option<usize>)> = rows
            .iter()
            .map(|row| (row.left_index, row.right_index))
            .collect();
        assert_eq!(
            indices,
            [
                // A context line is the same line on both sides.
                (Some(0), Some(0)),
                // The pair of the change: the deletion and the addition.
                (Some(1), Some(2)),
                (Some(3), Some(3)),
                // An addition without a deletion leaves the left side empty.
                (None, Some(4)),
            ]
        );
        // The index is into the hunk's body lines, markers left out.
        assert_eq!(parsed.hunks[0].lines[1].text, "two");
        assert_eq!(parsed.hunks[0].lines[2].text, "TWO");
        assert_eq!(parsed.hunks[0].lines[4].text, "four");
    }
}
