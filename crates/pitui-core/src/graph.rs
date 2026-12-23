//! Commit graph layout: lanes, parent edges and the frontier between pages.
//!
//! Rows arrive in `git log --topo-order`, children before parents. A lane is
//! a slot holding the commit it is waiting for; a row claims the first slot
//! waiting for it (or opens one), its first parent continues in that slot and
//! every other parent joins a slot already waiting for it or opens a new one
//! at the end. Gaps close only between rows, and every line that moves columns
//! is reported as an edge. Colours follow [`TrackId`], which stays with a line
//! across rows and column shifts; it is not the column number.
//!
//! A parent that never arrives (shallow clone, replaced commit, or one already
//! drawn further up) simply keeps its slot open, so it is never drawn as a
//! root; it stays visible in the frontier.
//!
//! Folding a merge is a separate question from lane layout: [`visible_rows`]
//! picks the rows that stay on screen, and a fold only ever removes the side
//! lines its merge is responsible for — never a commit that another visible
//! path, or a ref, still reaches.

use std::collections::{HashMap, HashSet};

use crate::CommitHash;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TrackId(u32);

impl TrackId {
    pub fn as_u32(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EdgeKind {
    /// From the top of the row into the commit dot.
    Into,
    /// From the commit dot to the bottom of the row.
    OutOf,
    /// From the top to the bottom of the row without touching the dot.
    Through,
}

/// One line drawn within a row. Columns are relative to the row: `from` is a
/// column above the row, `to` a column below it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Edge {
    pub kind: EdgeKind,
    pub track: TrackId,
    pub from: usize,
    pub to: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphRow {
    /// Column of the commit dot in both the upper and the lower column system.
    pub lane: usize,
    pub track: TrackId,
    pub lanes_above: usize,
    pub lanes_below: usize,
    pub edges: Vec<Edge>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Track {
    id: TrackId,
    awaiting: CommitHash,
}

/// Lanes still open after the last row; carry it from one page to the next so
/// edges that cross the page boundary continue.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Frontier {
    tracks: Vec<Track>,
    next_track: u32,
}

impl Frontier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lays out rows in order and returns their drawing data.
    pub fn extend<'a>(
        &mut self,
        rows: impl IntoIterator<Item = (&'a CommitHash, &'a [CommitHash])>,
    ) -> Vec<GraphRow> {
        rows.into_iter()
            .map(|(oid, parents)| self.row(oid, parents))
            .collect()
    }

    /// Number of open lanes.
    pub fn lane_count(&self) -> usize {
        self.tracks.len()
    }

    /// Open lanes with the commit each is still waiting for.
    pub fn awaiting(&self) -> impl Iterator<Item = (TrackId, &CommitHash)> {
        self.tracks.iter().map(|track| (track.id, &track.awaiting))
    }

    fn allocate(&mut self) -> TrackId {
        let id = TrackId(self.next_track);
        self.next_track += 1;
        id
    }

    fn row(&mut self, oid: &CommitHash, parents: &[CommitHash]) -> GraphRow {
        let mut slots: Vec<Option<Track>> = self.tracks.iter().cloned().map(Some).collect();
        let lanes_above = slots.len();
        let mut edges = Vec::new();

        let lane = match slot_awaiting(&slots, oid) {
            Some(lane) => {
                edges.push(edge(EdgeKind::Into, track_at(&slots, lane), lane, lane));
                lane
            }
            None => {
                slots.push(Some(Track {
                    id: self.allocate(),
                    awaiting: oid.clone(),
                }));
                slots.len() - 1
            }
        };
        let dot = track_at(&slots, lane);
        for index in lane + 1..slots.len() {
            if slots[index]
                .as_ref()
                .is_some_and(|track| &track.awaiting == oid)
            {
                edges.push(edge(EdgeKind::Into, track_at(&slots, index), index, lane));
                slots[index] = None;
            }
        }

        // The dot's line ends here unless its first parent continues it.
        slots[lane] = None;
        let mut outgoing = Vec::with_capacity(parents.len());
        for (position, parent) in parents.iter().enumerate() {
            let (column, track) = match slot_awaiting(&slots, parent) {
                Some(column) => (column, track_at(&slots, column)),
                None if position == 0 => {
                    slots[lane] = Some(Track {
                        id: dot,
                        awaiting: parent.clone(),
                    });
                    (lane, dot)
                }
                None => {
                    let id = self.allocate();
                    slots.push(Some(Track {
                        id,
                        awaiting: parent.clone(),
                    }));
                    (slots.len() - 1, id)
                }
            };
            outgoing.push((column, track));
        }

        // Close gaps between rows and report every line that moves.
        let mut shifted = vec![None; slots.len()];
        let mut compacted = Vec::new();
        for (index, slot) in slots.into_iter().enumerate() {
            if let Some(track) = slot {
                shifted[index] = Some(compacted.len());
                compacted.push(track);
            }
        }
        for (index, track) in self.tracks.iter().enumerate() {
            if index != lane && &track.awaiting != oid {
                edges.push(edge(
                    EdgeKind::Through,
                    track.id,
                    index,
                    shifted[index].expect("a waiting lane stays open"),
                ));
            }
        }
        for (column, track) in outgoing {
            edges.push(Edge {
                kind: EdgeKind::OutOf,
                track,
                from: lane,
                to: shifted[column].expect("a parent's lane stays open"),
            });
        }
        self.tracks = compacted;

        GraphRow {
            lane,
            track: dot,
            lanes_above,
            lanes_below: self.tracks.len(),
            edges,
        }
    }
}

/// Lays out a whole history at once; pages should use [`Frontier::extend`].
pub fn layout<'a>(
    rows: impl IntoIterator<Item = (&'a CommitHash, &'a [CommitHash])>,
) -> Vec<GraphRow> {
    Frontier::new().extend(rows)
}

/// History rows that stay on screen once the merges in `collapsed` are folded.
/// `rows` is the loaded history in topo order (children first), `tips` the
/// commits a ref points at. Returns indices into `rows`, ascending.
pub fn visible_rows<'a, I>(
    rows: I,
    tips: &[CommitHash],
    collapsed: &HashSet<CommitHash>,
) -> Vec<usize>
where
    I: IntoIterator<Item = (&'a CommitHash, &'a [CommitHash])>,
{
    let rows: Vec<(&CommitHash, &[CommitHash])> = rows.into_iter().collect();
    let index: HashMap<&CommitHash, usize> = rows
        .iter()
        .enumerate()
        .map(|(position, (oid, _))| (*oid, position))
        .collect();

    // A folded merge keeps its first parent and loses the rest. A parent that
    // is not in `index` lies beyond the loaded page: its edge leads nowhere,
    // so folding it cannot hide anything.
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
    let mut is_parent = vec![false; rows.len()];
    for (position, &(oid, parents)) in rows.iter().enumerate() {
        let folded = collapsed.contains(oid);
        for (side, parent) in parents.iter().enumerate() {
            let Some(&to) = index.get(parent) else {
                continue;
            };
            // A dropped edge still counts as a reference: a folded side commit
            // is not a chain tip and must not restart the walk.
            is_parent[to] = true;
            if side == 0 || !folded {
                edges[position].push(to);
            }
        }
    }

    let mut visible = vec![false; rows.len()];
    let mut pending: Vec<usize> = (0..rows.len())
        .filter(|&position| !is_parent[position])
        .collect();
    for tip in tips {
        // A ref keeps its commit on screen even when every path to it runs
        // through a folded side.
        if let Some(&position) = index.get(tip) {
            pending.push(position);
        }
    }
    while let Some(position) = pending.pop() {
        if !visible[position] {
            visible[position] = true;
            pending.extend_from_slice(&edges[position]);
        }
    }

    (0..rows.len())
        .filter(|&position| visible[position])
        .collect()
}

/// Position of history row `index` among the visible rows, `None` when folded away.
pub fn visible_position(visible: &[usize], index: usize) -> Option<usize> {
    visible.binary_search(&index).ok()
}

fn slot_awaiting(slots: &[Option<Track>], oid: &CommitHash) -> Option<usize> {
    slots
        .iter()
        .position(|slot| slot.as_ref().is_some_and(|track| &track.awaiting == oid))
}

fn track_at(slots: &[Option<Track>], index: usize) -> TrackId {
    slots[index].as_ref().expect("occupied").id
}

fn edge(kind: EdgeKind, track: TrackId, from: usize, to: usize) -> Edge {
    Edge {
        kind,
        track,
        from,
        to,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(name: &str) -> CommitHash {
        CommitHash(name.to_string())
    }

    fn row(name: &str, parents: &[&str]) -> (CommitHash, Vec<CommitHash>) {
        (
            oid(name),
            parents.iter().map(|parent| oid(parent)).collect(),
        )
    }

    fn refs(rows: &[(CommitHash, Vec<CommitHash>)]) -> Vec<(&CommitHash, &[CommitHash])> {
        rows.iter()
            .map(|(oid, parents)| (oid, parents.as_slice()))
            .collect()
    }

    fn into(kind: EdgeKind, track: u32, from: usize, to: usize) -> Edge {
        Edge {
            kind,
            track: TrackId(track),
            from,
            to,
        }
    }

    fn out_of(track: u32, from: usize, to: usize) -> Edge {
        into(EdgeKind::OutOf, track, from, to)
    }

    fn through(track: u32, from: usize, to: usize) -> Edge {
        into(EdgeKind::Through, track, from, to)
    }

    fn shape(row: &GraphRow) -> (usize, usize, usize) {
        (row.lane, row.lanes_above, row.lanes_below)
    }

    #[test]
    fn linear_history_stays_in_one_lane() {
        let rows = vec![row("c", &["b"]), row("b", &["a"]), row("a", &[])];
        let laid_out = layout(refs(&rows));

        assert_eq!(
            laid_out.iter().map(shape).collect::<Vec<_>>(),
            vec![(0, 0, 1), (0, 1, 1), (0, 1, 0)]
        );
        assert_eq!(laid_out[0].edges, vec![into(EdgeKind::OutOf, 0, 0, 0)]);
        assert_eq!(
            laid_out[1].edges,
            vec![into(EdgeKind::Into, 0, 0, 0), out_of(0, 0, 0)]
        );
        assert_eq!(laid_out[2].edges, vec![into(EdgeKind::Into, 0, 0, 0)]);
        assert!(laid_out.iter().all(|row| row.track == TrackId(0)));
    }

    #[test]
    fn diamond_opens_a_second_lane_and_closes_it_after_the_merge() {
        let rows = vec![
            row("a", &["b", "c"]),
            row("b", &["d"]),
            row("c", &["d"]),
            row("d", &[]),
        ];
        let laid_out = layout(refs(&rows));

        assert_eq!(
            laid_out.iter().map(shape).collect::<Vec<_>>(),
            vec![(0, 0, 2), (0, 2, 2), (1, 2, 1), (0, 1, 0)]
        );
        assert_eq!(laid_out[0].edges, vec![out_of(0, 0, 0), out_of(1, 0, 1)]);
        assert_eq!(
            laid_out[1].edges,
            vec![
                into(EdgeKind::Into, 0, 0, 0),
                through(1, 1, 1),
                out_of(0, 0, 0)
            ]
        );
        assert_eq!(
            laid_out[2].edges,
            vec![
                into(EdgeKind::Into, 1, 1, 1),
                through(0, 0, 0),
                out_of(0, 1, 0)
            ]
        );
        assert_eq!(laid_out[3].edges, vec![into(EdgeKind::Into, 0, 0, 0)]);
    }

    #[test]
    fn octopus_merge_fans_out_and_folds_back_lane_by_lane() {
        let rows = vec![
            row("m", &["p1", "p2", "p3"]),
            row("p1", &["r"]),
            row("p2", &["r"]),
            row("p3", &["r"]),
            row("r", &[]),
        ];
        let laid_out = layout(refs(&rows));

        assert_eq!(
            laid_out.iter().map(shape).collect::<Vec<_>>(),
            vec![(0, 0, 3), (0, 3, 3), (1, 3, 2), (1, 2, 1), (0, 1, 0)]
        );
        assert_eq!(
            laid_out[0].edges,
            vec![out_of(0, 0, 0), out_of(1, 0, 1), out_of(2, 0, 2)]
        );
        assert_eq!(
            laid_out[1].edges,
            vec![
                into(EdgeKind::Into, 0, 0, 0),
                through(1, 1, 1),
                through(2, 2, 2),
                out_of(0, 0, 0)
            ]
        );
        assert_eq!(
            laid_out[2].edges,
            vec![
                into(EdgeKind::Into, 1, 1, 1),
                through(0, 0, 0),
                through(2, 2, 1),
                out_of(0, 1, 0)
            ]
        );
        assert_eq!(
            laid_out[3].edges,
            vec![
                into(EdgeKind::Into, 2, 1, 1),
                through(0, 0, 0),
                out_of(0, 1, 0)
            ]
        );
        assert_eq!(laid_out[4].edges, vec![into(EdgeKind::Into, 0, 0, 0)]);
    }

    #[test]
    fn two_roots_are_drawn_one_after_the_other_in_the_same_lane() {
        let rows = vec![row("m", &["a", "x"]), row("a", &[]), row("x", &[])];
        let laid_out = layout(refs(&rows));

        assert_eq!(
            laid_out.iter().map(shape).collect::<Vec<_>>(),
            vec![(0, 0, 2), (0, 2, 1), (0, 1, 0)]
        );
        assert_eq!(
            laid_out[1].edges,
            vec![into(EdgeKind::Into, 0, 0, 0), through(1, 1, 0)]
        );
        assert_eq!(laid_out[2].edges, vec![into(EdgeKind::Into, 1, 0, 0)]);
        assert_eq!(
            laid_out[2].track,
            TrackId(1),
            "the second root keeps its own colour"
        );
    }

    #[test]
    fn a_tip_that_is_nobody_s_parent_joins_from_a_new_lane() {
        let rows = vec![row("t1", &["r"]), row("t2", &["r"]), row("r", &[])];
        let laid_out = layout(refs(&rows));

        assert_eq!(
            laid_out.iter().map(shape).collect::<Vec<_>>(),
            vec![(0, 0, 1), (1, 1, 1), (0, 1, 0)]
        );
        assert_eq!(laid_out[0].edges, vec![out_of(0, 0, 0)]);
        assert_eq!(
            laid_out[1].edges,
            vec![through(0, 0, 0), out_of(0, 1, 0)],
            "no line leads into a tip; its dot joins the waiting lane"
        );
        assert_eq!(laid_out[2].edges, vec![into(EdgeKind::Into, 0, 0, 0)]);
    }

    #[test]
    fn a_missing_parent_keeps_its_lane_open_instead_of_ending_as_a_root() {
        let mut frontier = Frontier::new();
        let rows = vec![row("a", &["b", "c"]), row("b", &[])];
        let laid_out = frontier.extend(refs(&rows));

        assert_eq!(
            laid_out.iter().map(shape).collect::<Vec<_>>(),
            vec![(0, 0, 2), (0, 2, 1)]
        );
        assert_eq!(frontier.lane_count(), 1);
        assert_eq!(
            frontier.awaiting().collect::<Vec<_>>(),
            vec![(TrackId(1), &oid("c"))]
        );
    }

    #[test]
    fn chunked_pages_match_the_whole_layout() {
        let rows = vec![
            row("m1", &["a", "b"]),
            row("a", &["base"]),
            row("b", &["c", "x"]),
            row("c", &["base"]),
            row("t", &["x"]),
            row("x", &["deep"]),
            row("base", &["deep"]),
            row("deep", &[]),
            row("orphan", &[]),
        ];
        let whole = layout(refs(&rows));
        assert!(whole.iter().any(|row| row.lanes_below >= 3));

        for size in [1, 2, 3, 200] {
            let mut frontier = Frontier::new();
            let mut paged = Vec::new();
            for chunk in rows.chunks(size) {
                paged.extend(frontier.extend(refs(chunk)));
            }
            assert_eq!(paged, whole, "page size {size}");
            assert_eq!(frontier.lane_count(), 0, "page size {size}");
        }
    }

    #[test]
    fn a_merge_across_a_page_boundary_keeps_both_edges() {
        let rows = vec![
            row("m", &["a", "b"]),
            row("a", &["base"]),
            row("b", &["base"]),
            row("base", &[]),
        ];
        let whole = layout(refs(&rows));
        let mut frontier = Frontier::new();
        let first = frontier.extend(refs(&rows[..2]));
        assert_eq!(
            frontier.awaiting().collect::<Vec<_>>(),
            vec![(TrackId(0), &oid("base")), (TrackId(1), &oid("b"))]
        );
        let second = frontier.extend(refs(&rows[2..]));
        assert_eq!([first, second].concat(), whole);
        assert_eq!(
            whole[2].edges,
            vec![
                into(EdgeKind::Into, 1, 1, 1),
                through(0, 0, 0),
                out_of(0, 1, 0)
            ]
        );
    }

    #[test]
    fn a_parent_already_drawn_above_keeps_its_lane_open() {
        let rows = vec![
            row("m", &["a", "b"]),
            row("a", &["base"]),
            row("base", &[]),
            row("b", &["base"]),
        ];
        let mut frontier = Frontier::new();
        let laid_out = frontier.extend(refs(&rows));

        assert_eq!(laid_out[3].lane, 0, "the lane closed above it");
        assert_eq!(
            laid_out[3].edges,
            vec![into(EdgeKind::Into, 1, 0, 0), out_of(1, 0, 0)]
        );
        assert_eq!(
            frontier.awaiting().collect::<Vec<_>>(),
            vec![(TrackId(1), &oid("base"))]
        );
    }

    #[test]
    fn empty_history_leaves_no_lanes() {
        let mut frontier = Frontier::new();
        assert!(frontier.extend([]).is_empty());
        assert_eq!(frontier.lane_count(), 0);
    }

    fn folded(names: &[&str]) -> HashSet<CommitHash> {
        names.iter().map(|name| oid(name)).collect()
    }

    /// Names of the rows a visibility check kept, in row order.
    fn names<'a>(rows: &'a [(CommitHash, Vec<CommitHash>)], visible: &[usize]) -> Vec<&'a str> {
        visible
            .iter()
            .map(|&index| rows[index].0.0.as_str())
            .collect()
    }

    #[test]
    fn folding_a_diamond_hides_the_side_line_and_keeps_the_fork_point() {
        let rows = vec![
            row("m", &["b", "c"]),
            row("b", &["base"]),
            row("c", &["base"]),
            row("base", &[]),
        ];
        let tips = [oid("m")];

        assert_eq!(
            names(&rows, &visible_rows(refs(&rows), &tips, &folded(&[]))),
            vec!["m", "b", "c", "base"]
        );
        // Only `c` is a side line of `m`; the first parent carries the main
        // line, so the walk still reaches the fork point.
        assert_eq!(
            names(&rows, &visible_rows(refs(&rows), &tips, &folded(&["m"]))),
            vec!["m", "b", "base"]
        );
    }

    #[test]
    fn a_side_commit_another_merge_reaches_survives_one_fold_but_not_both() {
        let rows = vec![
            row("m1", &["a", "s"]),
            row("m2", &["z", "s"]),
            row("a", &["r"]),
            row("s", &["r"]),
            row("z", &["r"]),
            row("r", &[]),
        ];

        assert_eq!(
            names(&rows, &visible_rows(refs(&rows), &[], &folded(&["m1"]))),
            vec!["m1", "m2", "a", "s", "z", "r"],
            "`m2` still reaches `s`, so folding `m1` cannot hide it"
        );
        assert_eq!(
            names(
                &rows,
                &visible_rows(refs(&rows), &[], &folded(&["m1", "m2"]))
            ),
            vec!["m1", "m2", "a", "z", "r"]
        );
    }

    #[test]
    fn a_ref_keeps_a_folded_side_commit_and_its_ancestors_visible() {
        let rows = vec![
            row("m", &["a", "s"]),
            row("a", &["base"]),
            row("s", &["x"]),
            row("x", &["base"]),
            row("base", &[]),
        ];

        assert_eq!(
            names(
                &rows,
                &visible_rows(refs(&rows), &[oid("m")], &folded(&["m"]))
            ),
            vec!["m", "a", "base"]
        );
        assert_eq!(
            names(
                &rows,
                &visible_rows(refs(&rows), &[oid("m"), oid("x")], &folded(&["m"]))
            ),
            vec!["m", "a", "x", "base"],
            "the ref on `x` restarts the walk below the fold"
        );
    }

    #[test]
    fn folding_the_outer_merge_hides_the_inner_merge_and_its_side() {
        let rows = vec![
            row("outer", &["m", "inner"]),
            row("inner", &["b", "s"]),
            row("b", &["m"]),
            row("s", &["m"]),
            row("m", &["base"]),
            row("base", &[]),
        ];

        assert_eq!(
            names(&rows, &visible_rows(refs(&rows), &[], &folded(&["outer"]))),
            vec!["outer", "m", "base"]
        );
        assert_eq!(
            names(&rows, &visible_rows(refs(&rows), &[], &folded(&["inner"]))),
            vec!["outer", "inner", "b", "m", "base"],
            "the inner fold hides its side only; `outer` still shows `inner`"
        );
    }

    #[test]
    fn an_orphan_root_stays_visible_next_to_a_fold() {
        let rows = vec![
            row("m", &["a", "s"]),
            row("a", &[]),
            row("s", &[]),
            row("orphan", &[]),
        ];

        assert_eq!(
            names(&rows, &visible_rows(refs(&rows), &[], &folded(&["m"]))),
            vec!["m", "a", "orphan"]
        );
    }

    #[test]
    fn a_side_parent_beyond_the_page_hides_nothing_extra() {
        let rows = vec![row("m", &["a", "beyond"]), row("a", &[])];

        assert_eq!(
            names(&rows, &visible_rows(refs(&rows), &[], &folded(&["m"]))),
            vec!["m", "a"]
        );
    }

    #[test]
    fn first_parent_rows_never_change_under_folding() {
        let rows = vec![row("c", &["b"]), row("b", &["a"]), row("a", &[])];
        let visible = visible_rows(refs(&rows), &[oid("c")], &folded(&["c", "b"]));

        assert_eq!(names(&rows, &visible), vec!["c", "b", "a"]);
    }

    #[test]
    fn a_folded_oid_that_is_no_loaded_merge_is_ignored() {
        let rows = vec![row("m", &["a", "s"]), row("a", &[]), row("s", &[])];
        let visible = visible_rows(refs(&rows), &[], &folded(&["missing", "a"]));

        assert_eq!(names(&rows, &visible), vec!["m", "a", "s"]);
        assert!(visible_rows([], &[], &folded(&["m"])).is_empty());
    }

    #[test]
    fn visible_position_maps_visible_rows_and_reports_folded_ones() {
        let visible = [0, 1, 3, 4];

        assert_eq!(visible_position(&visible, 0), Some(0));
        assert_eq!(visible_position(&visible, 3), Some(2));
        assert_eq!(visible_position(&visible, 4), Some(3));
        assert_eq!(visible_position(&visible, 2), None);
        assert_eq!(visible_position(&visible, 9), None);
        assert_eq!(visible_position(&[], 0), None);
    }

    #[test]
    fn visible_rows_follow_the_input_order() {
        let rows = vec![
            row("m1", &["a", "s1"]),
            row("s1", &[]),
            row("a", &[]),
            row("m2", &["b", "s2"]),
            row("s2", &[]),
            row("b", &[]),
        ];
        let visible = visible_rows(refs(&rows), &[], &folded(&["m1", "m2"]));

        assert_eq!(visible, vec![0, 2, 3, 5]);
        assert_eq!(names(&rows, &visible), vec!["m1", "a", "m2", "b"]);
        assert_eq!(
            visible_rows(refs(&rows), &[], &folded(&[])),
            (0..rows.len()).collect::<Vec<_>>(),
            "an empty fold keeps every row"
        );
    }
}
