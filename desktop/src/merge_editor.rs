//! The conflict editor's model: the conflict markers Git leaves in a file,
//! read as conflicts, so the client can show both sides beside the result,
//! settle one conflict with a click and let the person edit the rest by hand.
//! The text is the only state: every question — what is left, where the sides
//! are, what a click does — is answered by reading the text again, so a
//! manual edit and a click never disagree about the file.
//!
//! Lines are counted as the editor counts them, split at `\n`, so a text
//! that ends in a newline has an empty last line. Git writes `<<<<<<< ` and
//! `>>>>>>> ` with seven marker characters and a space, `=======` alone, and
//! `||||||| ` before the common ancestor's lines when the conflict style is
//! diff3 or zdiff3; marker-like text inside a side is content, since the
//! first `=======` after `<<<<<<< ` ends our side and the first `>>>>>>> `
//! after that ends the conflict, which is also how Git reads its own output
//! back. A region that never ends is reported and nothing is guessed about
//! the lines after it.

use std::ops::Range;

/// What a click settles a conflict with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Our lines alone.
    Ours,
    /// Their lines alone.
    Theirs,
    /// Our lines, then theirs.
    Both,
    /// The common ancestor's lines, when Git wrote them.
    Base,
}

/// One conflict: the lines of the result from `<<<<<<< ` to `>>>>>>> `, both
/// included, and where the three versions sit inside them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// The `<<<<<<< ` line through the `>>>>>>> ` line, inclusive.
    pub lines: Range<usize>,
    /// The lines after `<<<<<<< ` and before `||||||| ` or `=======`.
    pub ours: Range<usize>,
    /// The lines after `=======` and before `>>>>>>> `.
    pub theirs: Range<usize>,
    /// The lines between `||||||| ` and `=======`, when Git wrote them.
    pub base: Option<Range<usize>>,
    /// What follows `<<<<<<< ` on its line: the name of our side.
    pub ours_label: String,
    /// What follows `>>>>>>> ` on its line: the name of their side.
    pub theirs_label: String,
}

/// The conflicts of one text, and the line a region starts at that never
/// ends: such a file was edited by hand or cut short, and nothing is guessed
/// about the lines after it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Markers {
    pub hunks: Vec<Hunk>,
    pub unclosed: Option<usize>,
}

const OURS_START: &str = "<<<<<<< ";
const BASE_START: &str = "||||||| ";
const SEPARATOR: &str = "=======";
const THEIRS_END: &str = ">>>>>>> ";

/// The lines of `text` as the editor counts them: split at `\n`, so a text
/// ending in a newline has an empty last line.
pub fn lines(text: &str) -> Vec<&str> {
    text.split('\n').collect()
}

/// The line without the `\r` a file with Windows line endings puts before
/// its newline; Git writes the markers with the file's own line endings.
fn bare(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// Reads the conflicts of `text`. A `<<<<<<< ` line that no `>>>>>>> ` line
/// closes is `unclosed`, and neither it nor what follows is a conflict.
pub fn parse(text: &str) -> Markers {
    let lines = lines(text);
    let mut markers = Markers::default();
    let mut index = 0;
    while index < lines.len() {
        if !bare(lines[index]).starts_with(OURS_START) {
            index += 1;
            continue;
        }
        let start = index;
        let ours_label = bare(lines[start])[OURS_START.len()..].trim().to_string();
        let mut cursor = start + 1;
        let mut base_start = None;
        let (mut separator, mut end) = (None, None);
        while cursor < lines.len() && end.is_none() {
            let line = bare(lines[cursor]);
            if separator.is_none() && line == SEPARATOR {
                separator = Some(cursor);
            } else if separator.is_none() && line.starts_with(BASE_START) {
                base_start = Some(cursor);
            } else if separator.is_some() && line.starts_with(THEIRS_END) {
                end = Some(cursor);
            }
            cursor += 1;
        }
        let (Some(separator), Some(end)) = (separator, end) else {
            markers.unclosed = Some(start);
            break;
        };
        let theirs_label = bare(lines[end])[THEIRS_END.len()..].trim().to_string();
        markers.hunks.push(Hunk {
            lines: start..end + 1,
            ours: start + 1..base_start.unwrap_or(separator),
            theirs: separator + 1..end,
            base: base_start.map(|marker| marker + 1..separator),
            ours_label,
            theirs_label,
        });
        index = end + 1;
    }
    markers
}

/// Whether the text still holds conflict markers: a conflict, or a region
/// that never ends.
pub fn has_markers(text: &str) -> bool {
    let markers = parse(text);
    !markers.hunks.is_empty() || markers.unclosed.is_some()
}

/// The bytes of hunk `hunk` in `text`: from the start of its `<<<<<<< ` line
/// through the end of its `>>>>>>> ` line, the newline of that line included
/// when it has one.
pub fn hunk_range(text: &str, hunk: usize) -> Option<Range<usize>> {
    let hunk = parse(text).hunks.into_iter().nth(hunk)?;
    let starts = line_starts(text);
    Some(starts[hunk.lines.start]..starts.get(hunk.lines.end).copied().unwrap_or(text.len()))
}

/// Where each line of `text` starts, in bytes; the entry past the last line
/// is the length of the text, so a line has a newline when its start is
/// below the length.
pub fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = Vec::with_capacity(text.matches('\n').count() + 2);
    starts.push(0);
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

/// The lines a choice settles a conflict with, each followed by a newline
/// except, like the conflict itself, when the last one ends the text without
/// one. `None` for a base Git did not write.
pub fn settled_lines<'a>(text: &'a str, hunk: &Hunk, with: Choice) -> Option<Vec<&'a str>> {
    let lines = lines(text);
    let picked: Vec<&str> = match with {
        Choice::Ours => lines[hunk.ours.clone()].to_vec(),
        Choice::Theirs => lines[hunk.theirs.clone()].to_vec(),
        Choice::Both => {
            let mut both = lines[hunk.ours.clone()].to_vec();
            both.extend(lines[hunk.theirs.clone()].iter().copied());
            both
        }
        Choice::Base => lines[hunk.base.clone()?].to_vec(),
    };
    Some(picked)
}

/// `text` with conflict `hunk` settled as `with`: `None` when there is no
/// such conflict, or when the base was not written. The lines of a side are
/// kept as they are, so a `\r` before the newline survives like any other
/// character.
pub fn choose(text: &str, hunk: usize, with: Choice) -> Option<String> {
    let markers = parse(text);
    let found = markers.hunks.get(hunk)?;
    let range = hunk_range(text, hunk)?;
    let picked = settled_lines(text, found, with)?;
    let mut result = String::with_capacity(text.len());
    result.push_str(&text[..range.start]);
    for line in &picked {
        result.push_str(line);
        result.push('\n');
    }
    // The conflict's last line carried the newline of the line after it, or
    // ended the text without one; the settled lines end the same way.
    if range.end == text.len() && !text.ends_with('\n') {
        result.pop();
    }
    result.push_str(&text[range.end..]);
    Some(result)
}

/// `text` with every conflict settled as `with`, for a choice the text can
/// settle every conflict with; `None` when one of them cannot, such as a
/// base that was not written. Nothing is settled when the text holds a
/// region that never ends.
pub fn choose_all(text: &str, with: Choice) -> Option<String> {
    let markers = parse(text);
    if markers.unclosed.is_some() {
        return None;
    }
    let mut result = text.to_string();
    for hunk in (0..markers.hunks.len()).rev() {
        result = choose(&result, hunk, with)?;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIMPLE: &str =
        "shared\n<<<<<<< HEAD\nours one\nours two\n=======\ntheirs one\n>>>>>>> topic\ntail\n";
    const DIFF3: &str =
        "<<<<<<< HEAD\nours\n||||||| base\nancestor\n=======\ntheirs\n>>>>>>> topic\n";

    #[test]
    fn a_conflict_is_its_lines_and_its_sides_with_their_labels() {
        let markers = parse(SIMPLE);
        assert_eq!(markers.unclosed, None);
        assert_eq!(markers.hunks.len(), 1);
        let hunk = &markers.hunks[0];
        assert_eq!(hunk.lines, 1..7);
        assert_eq!(hunk.ours, 2..4);
        assert_eq!(hunk.theirs, 5..6);
        assert_eq!(hunk.base, None);
        assert_eq!(
            (hunk.ours_label.as_str(), hunk.theirs_label.as_str()),
            ("HEAD", "topic")
        );
    }

    #[test]
    fn the_base_section_sits_between_the_sides() {
        let markers = parse(DIFF3);
        let hunk = &markers.hunks[0];
        assert_eq!(hunk.ours, 1..2);
        assert_eq!(hunk.base, Some(3..4));
        assert_eq!(hunk.theirs, 5..6);
        assert_eq!(hunk.lines, 0..7);
    }

    #[test]
    fn marker_like_text_inside_a_side_is_content() {
        // An end marker before the separator and a second separator after it
        // are both content: only the first `=======` and the first `>>>>>>> `
        // after it are the conflict's own.
        let text = "<<<<<<< HEAD\n>>>>>>> fake\n=======\ntheirs\n=======\nmore\n>>>>>>> topic\n";
        let markers = parse(text);
        assert_eq!(markers.unclosed, None);
        assert_eq!(markers.hunks.len(), 1);
        assert_eq!(markers.hunks[0].ours, 1..2);
        assert_eq!(markers.hunks[0].theirs, 3..6);
        assert_eq!(markers.hunks[0].theirs_label, "topic");
    }

    #[test]
    fn a_region_that_never_ends_is_reported_and_nothing_is_guessed() {
        let text = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n";
        let markers = parse(text);
        assert_eq!(markers.unclosed, Some(1));
        assert!(markers.hunks.is_empty());
        assert!(has_markers(text));
    }

    #[test]
    fn seven_characters_and_a_space_are_the_markers_no_more_no_less() {
        assert!(
            parse("<<<<<<<< HEAD\n=======\n>>>>>>> x\n")
                .hunks
                .is_empty()
        );
        assert_eq!(
            parse("<<<<<<< HEAD\n========\n>>>>>>> x\n").unclosed,
            Some(0)
        );
        assert!(
            parse("<<<<<<< HEAD\n=======\n>>>>>>>> x\n")
                .unclosed
                .is_some()
        );
        assert!(
            parse("   <<<<<<< HEAD\n=======\n>>>>>>> x\n")
                .hunks
                .is_empty()
        );
    }

    #[test]
    fn every_choice_settles_one_conflict_and_leaves_the_rest() {
        let ours = choose(SIMPLE, 0, Choice::Ours).unwrap();
        assert_eq!(ours, "shared\nours one\nours two\ntail\n");
        let theirs = choose(SIMPLE, 0, Choice::Theirs).unwrap();
        assert_eq!(theirs, "shared\ntheirs one\ntail\n");
        let both = choose(SIMPLE, 0, Choice::Both).unwrap();
        assert_eq!(both, "shared\nours one\nours two\ntheirs one\ntail\n");
        assert_eq!(choose(SIMPLE, 0, Choice::Base), None);
        assert_eq!(choose(DIFF3, 0, Choice::Base).unwrap(), "ancestor\n");
        assert_eq!(choose(SIMPLE, 1, Choice::Ours), None);
    }

    #[test]
    fn settling_the_last_conflict_of_a_text_without_a_newline_keeps_it_so() {
        let text = "a\n<<<<<<< HEAD\no\n=======\nt\n>>>>>>> x";
        assert_eq!(choose(text, 0, Choice::Ours).unwrap(), "a\no");
        assert_eq!(choose(text, 0, Choice::Both).unwrap(), "a\no\nt");
    }

    #[test]
    fn a_choice_keeps_carriage_returns_and_the_hunk_range_covers_the_newline() {
        let text = "a\r\n<<<<<<< HEAD\r\no\r\n=======\r\nt\r\n>>>>>>> x\r\nb\r\n";
        assert_eq!(choose(text, 0, Choice::Theirs).unwrap(), "a\r\nt\r\nb\r\n");
        assert_eq!(hunk_range(text, 0), Some(3..43));
        assert_eq!(hunk_range("no conflict", 0), None);
    }

    #[test]
    fn several_conflicts_settle_from_the_end() {
        let text =
            "<<<<<<< a\n1\n=======\n2\n>>>>>>> b\nmid\n<<<<<<< a\n3\n=======\n4\n>>>>>>> b\nend\n";
        assert_eq!(
            choose_all(text, Choice::Theirs).unwrap(),
            "2\nmid\n4\nend\n"
        );
        assert_eq!(choose_all(text, Choice::Ours).unwrap(), "1\nmid\n3\nend\n");
        assert_eq!(choose_all(text, Choice::Base), None);
        assert_eq!(
            choose_all(
                "<<<<<<< a\n1\n=======\n2\n>>>>>>> b\n<<<<<<< a\nx\n",
                Choice::Ours
            ),
            None
        );
        assert!(!has_markers(&choose_all(text, Choice::Both).unwrap()));
    }
}
