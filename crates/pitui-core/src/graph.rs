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
}
