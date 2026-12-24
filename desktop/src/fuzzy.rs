//! Fuzzy matching for the quick launcher: the score that orders a list and the
//! ranges the view colours.
//!
//! Two rules carry the module. Every offset is a byte offset in the candidate
//! as it was handed in and falls on a char boundary, so the view slices
//! `&label[start..end]` and gets whole characters — `Résumé`, `仓库` and an
//! emoji cost nothing extra. And a candidate that holds the whole query as one
//! run always outranks one where the query's characters are scattered, whatever
//! else either has going for it: the run is worth `CONTIGUOUS` points and a
//! scattered match is capped one point below it.
//!
//! # The score
//!
//! Both sides are compared after `char::to_lowercase` on each character, so an
//! accented label matches a plain query and the other way round. One character
//! can lowercase to several — `İ` is an `i` plus a combining dot — and each of
//! them points at the bytes of the character it came from. The score is the sum
//! of:
//!
//! - `CONTIGUOUS` when the whole query is one run in the candidate, taken at
//!   the first place it fits;
//! - `WORD_START` per matched character that starts a word: position 0, or
//!   right after one of `/ - _ . :` or a space, which is what puts `kit` on the
//!   last component of `src/team/kit`;
//! - `ADJACENT` per matched character directly following the one before it, so
//!   a tight fit beats a loose one;
//! - `EARLY` less `LATE` per character ahead of the first match, so an early
//!   match beats a late one;
//! - `SHORT` less one per character of the candidate, so a short label beats a
//!   long one when nothing else separates them;
//! - less `GAP` per character the match stepped over.
//!
//! The bonuses never go below zero and the penalties never take the score below
//! zero. A scattered match takes the earliest occurrence of each query
//! character, so its ranges point at the first place the query fits. Equal
//! scores are not broken here: `quick_launch`, which ranks its items by this
//! score, keeps the order the items came in.

/// Where in a candidate the query's characters landed, as byte offsets that
/// fall on char boundaries, for the view to colour.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Match {
    pub score: u32,
    pub ranges: Vec<(usize, usize)>,
}

/// What a whole-query run is worth; no scattered match can reach it.
const CONTIGUOUS: u32 = 1_000_000;
/// A matched character at the start of a word.
const WORD_START: u32 = 8;
/// A matched character directly after the previous one.
const ADJACENT: u32 = 4;
/// The bonus a match at position 0 starts with.
const EARLY: u32 = 64;
/// What each character ahead of the first match costs.
const LATE: u32 = 2;
/// The bonus the shortest candidate starts with.
const SHORT: u32 = 64;
/// What each character the match steps over costs.
const GAP: u32 = 1;

/// The characters a word starts after.
const SEPARATORS: &[char] = &['/', '-', '_', '.', ':', ' '];

/// One lowered character of a candidate, with the bytes of the original
/// character it came from.
#[derive(Clone, Copy)]
struct Ch {
    ch: char,
    /// Byte offset of the original character, on a char boundary.
    start: usize,
    /// The byte offset just past it.
    end: usize,
    /// Whether the original character starts a word.
    word_start: bool,
}

/// Case-insensitive subsequence match: every query character (lowercased) must
/// appear in the candidate in order, else `None`. An empty or whitespace-only
/// query matches everything with score 0 and no ranges.
pub fn matches(query: &str, candidate: &str) -> Option<Match> {
    // A blank query is no filter: everything matches and nothing is coloured.
    if query.trim().is_empty() {
        return Some(Match {
            score: 0,
            ranges: Vec::new(),
        });
    }
    let haystack = lower(candidate);
    let needles: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    // One whole run beats every scattered fit, so it is looked for first.
    let (positions, whole) = match run(&haystack, &needles) {
        Some(positions) => (positions, true),
        None => (scattered(&haystack, &needles)?, false),
    };
    Some(Match {
        score: score(&haystack, &positions, whole),
        ranges: ranges(&haystack, &positions),
    })
}

/// `text` lowered for matching. One character can lowercase to several; each
/// of them carries the bytes of the character it came from.
fn lower(text: &str) -> Vec<Ch> {
    let mut lowered = Vec::with_capacity(text.len());
    let mut previous = None;
    for (start, original) in text.char_indices() {
        let end = start + original.len_utf8();
        for ch in original.to_lowercase() {
            lowered.push(Ch {
                ch,
                start,
                end,
                word_start: starts_word(previous),
            });
        }
        previous = Some(original);
    }
    lowered
}

/// Whether a character with `previous` before it starts a word: nothing before
/// it does, or one of the separators does.
fn starts_word(previous: Option<char>) -> bool {
    previous.is_none_or(|ch| SEPARATORS.contains(&ch))
}

/// The first place the whole query lies as one run, as positions in the
/// lowered candidate.
fn run(haystack: &[Ch], needles: &[char]) -> Option<Vec<usize>> {
    if needles.is_empty() || haystack.len() < needles.len() {
        return None;
    }
    (0..=haystack.len() - needles.len())
        .find(|&start| {
            haystack[start..start + needles.len()]
                .iter()
                .map(|held| held.ch)
                .eq(needles.iter().copied())
        })
        .map(|start| (start..start + needles.len()).collect())
}

/// The earliest place each query character appears in order: a scattered match
/// points at the first fit, not at the best one.
fn scattered(haystack: &[Ch], needles: &[char]) -> Option<Vec<usize>> {
    let mut positions = Vec::with_capacity(needles.len());
    let mut next = 0;
    for &needle in needles {
        let at = haystack[next..].iter().position(|held| held.ch == needle)? + next;
        positions.push(at);
        next = at + 1;
    }
    Some(positions)
}

/// The score of one alignment; `whole` says whether it is one run.
fn score(haystack: &[Ch], positions: &[usize], whole: bool) -> u32 {
    let mut score = if whole { CONTIGUOUS } else { 0 };
    let mut skipped = 0usize;
    for (nth, &at) in positions.iter().enumerate() {
        if haystack[at].word_start {
            score += WORD_START;
        }
        if let Some(before) = nth.checked_sub(1).map(|index| positions[index]) {
            if at == before + 1 {
                score += ADJACENT;
            } else {
                skipped += at - before - 1;
            }
        }
    }
    score += EARLY.saturating_sub((positions[0] as u32).saturating_mul(LATE));
    score += SHORT.saturating_sub(haystack.len() as u32);
    score = score.saturating_sub((skipped as u32).saturating_mul(GAP));
    // The cap that keeps the module's second rule true at any length.
    if whole {
        score
    } else {
        score.min(CONTIGUOUS - 1)
    }
}

/// The matched characters as spans: neighbours, and the several characters one
/// original character lowercases to, are coloured as one.
fn ranges(haystack: &[Ch], positions: &[usize]) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(positions.len());
    for &at in positions {
        let Ch { start, end, .. } = haystack[at];
        match ranges.last_mut() {
            Some(last) if last.1 >= start => last.1 = last.1.max(end),
            _ => ranges.push((start, end)),
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use std::cmp::Reverse;

    use super::*;

    /// The candidates `query` matches, best first, ties in the order given —
    /// the order the launcher draws them in.
    fn labels(query: &str, candidates: &[&str]) -> Vec<usize> {
        let mut ranked: Vec<(usize, u32)> = candidates
            .iter()
            .enumerate()
            .filter_map(|(index, candidate)| {
                matches(query, candidate).map(|matched| (index, matched.score))
            })
            .collect();
        ranked.sort_by_key(|(_, score)| Reverse(*score));
        ranked.into_iter().map(|(index, _)| index).collect()
    }

    // --- the score ---

    #[test]
    fn a_scattered_query_ranks_the_tightest_fit_first() {
        // "Commit" holds the `t` four characters after the `c`, "Checkout" six;
        // "Changes" has no `t` at all, so it is no match.
        assert_eq!(labels("ct", &["Checkout", "Changes", "Commit"]), [2, 0]);
        assert_eq!(matches("ct", "Changes"), None);
        // Neither "Changes" nor "Checkout" has an `m`: the query is dropped
        // from both, not stretched to fit.
        assert_eq!(labels("cm", &["Changes", "Checkout", "Commit"]), [2]);
    }

    #[test]
    fn a_contiguous_match_outranks_a_scattered_one() {
        // "Checkout" only scatters, "Commit" holds the query as it is typed.
        assert_eq!(labels("co", &["Changes", "Checkout", "Commit"]), [2, 1]);
        let scattered = matches("co", "Checkout").expect("a scattered match");
        let whole = matches("co", "commit message").expect("a whole run");
        assert!(scattered.score < CONTIGUOUS);
        assert!(whole.score >= CONTIGUOUS);
    }

    #[test]
    fn a_word_start_beats_a_mid_word_match_at_the_same_position() {
        // Both candidates are three characters, both matches start at 0 and
        // step over one character; only the `b` after the separator starts a
        // word.
        assert_eq!(matches("ab", "a-b").expect("a match").score, 140);
        assert_eq!(matches("ab", "axb").expect("a match").score, 132);
        assert_eq!(labels("ab", &["axb", "a-b"]), [1, 0]);
        // Every separator makes the character after it a word start; a letter
        // before it does not.
        for separator in ['/', '-', '_', '.', ':', ' '] {
            let after = matches("k", &format!("{separator}kit")).expect("a match");
            let inside = matches("k", "xkit").expect("a match");
            assert!(after.score > inside.score, "{separator:?}");
        }
    }

    #[test]
    fn an_early_match_beats_a_late_one() {
        // Same length, same word start, same run: only the place differs.
        assert_eq!(labels("ab", &["x-ab", "ab-x"]), [1, 0]);
    }

    #[test]
    fn a_short_candidate_beats_a_long_one() {
        assert_eq!(labels("sa", &["save all", "save"]), [1, 0]);
        assert_eq!(labels("save", &["save all", "save"]), [1, 0]);
    }

    #[test]
    fn equal_scores_keep_the_input_order() {
        // "stage" and "stash" score alike for "sta", whichever way round they
        // come, and `rank` never reorders them.
        assert_eq!(labels("sta", &["stage", "stash"]), [0, 1]);
        assert_eq!(labels("sta", &["stash", "stage"]), [0, 1]);
    }

    #[test]
    fn a_query_the_candidate_lacks_is_no_match() {
        assert_eq!(matches("zz", "Changes"), None);
        // One `c` is all "Changes" has, and the query asks for two.
        assert_eq!(matches("cc", "Changes"), None);
        assert_eq!(matches("a", ""), None);
        assert!(labels("zz", &["Changes", "Stage"]).is_empty());
    }

    #[test]
    fn a_blank_query_matches_everything_with_nothing_to_colour() {
        let expected = Match {
            score: 0,
            ranges: Vec::new(),
        };
        assert_eq!(matches("", "Changes"), Some(expected.clone()));
        assert_eq!(matches("   ", "Changes"), Some(expected.clone()));
        assert_eq!(matches("", ""), Some(expected));
        // No query, no ranking: the order given is the order returned.
        assert_eq!(labels("", &["Changes", "Commit", "Stage"]), [0, 1, 2]);
        assert_eq!(labels(" \t", &["Changes", "Commit", "Stage"]), [0, 1, 2]);
    }

    // --- the ranges ---

    #[test]
    fn the_ranges_of_a_run_cover_it_once() {
        // The `k` after the separator starts a word, and the run is one span
        // the view colours without joining pieces.
        let matched = matches("kit", "src/team/kit").expect("a match");
        assert_eq!(matched.ranges, [(9, 12)]);
        assert_eq!(&"src/team/kit"[9..12], "kit");
    }

    #[test]
    fn the_ranges_of_a_scattered_match_are_one_span_per_piece() {
        let matched = matches("sk", "src/team/kit").expect("a match");
        assert_eq!(matched.ranges, [(0, 1), (9, 10)]);
        let candidate = "src/team/kit";
        assert_eq!(&candidate[0..1], "s");
        assert_eq!(&candidate[9..10], "k");
    }

    #[test]
    fn ranges_land_on_char_boundaries_in_an_accented_word() {
        let candidate = "Résumé";
        let matched = matches("ré", candidate).expect("a match");
        assert_eq!(matched.ranges, [(0, 3)]);
        for (start, end) in matched.ranges {
            assert!(candidate.is_char_boundary(start) && candidate.is_char_boundary(end));
            assert_eq!(&candidate[start..end], "Ré");
            assert_eq!(&candidate[start..end].to_lowercase(), "ré");
        }
        // The accents may be on either side of the match.
        assert_eq!(matches("SUM", candidate).expect("a match").ranges, [(3, 6)]);
    }

    #[test]
    fn ranges_land_on_char_boundaries_in_cjk() {
        let candidate = "仓库/kit";
        assert_eq!(
            matches("kt", candidate).expect("a match").ranges,
            [(7, 8), (9, 10)]
        );
        let matched = matches("库k", candidate).expect("a match");
        assert_eq!(matched.ranges, [(3, 6), (7, 8)]);
        for (start, end) in matched.ranges {
            assert!(candidate.is_char_boundary(start) && candidate.is_char_boundary(end));
        }
        assert_eq!(&candidate[3..6], "库");
        assert_eq!(&candidate[7..8], "k");
        assert_eq!(
            matches("仓库", candidate).expect("a match").ranges,
            [(0, 6)]
        );
    }

    #[test]
    fn a_character_that_lowercases_to_two_keeps_its_own_bytes() {
        // `İ` is an `i` plus a combining dot: both point at the same two
        // bytes, so the span they make is one.
        let candidate = "İstanbul";
        assert_eq!(matches("i", candidate).expect("a match").ranges, [(0, 2)]);
        assert_eq!(matches("İ", candidate).expect("a match").ranges, [(0, 2)]);
        let matched = matches("istan", candidate).expect("a match");
        assert_eq!(matched.ranges, [(0, 6)]);
        assert_eq!(&candidate[0..6], "İstan");
    }
}
