use crate::models::{CommitNode, EdgeKind, GraphEdge};
use std::collections::HashSet;

/// Number of distinct lane accent colors in the GitHedgehog palette.
pub const LANE_COLOR_COUNT: usize = 8;

/// Assigns straight-line swimlanes and per-row edge segments
/// to a topologically ordered list of commits in O(N * active_lanes) time.
pub fn compute_commit_graph_layout(commits: &mut [CommitNode]) {
    // Each slot represents an active branch lane expecting a specific parent OID.
    // Slot stores: Option<(expected_oid, color_idx)>
    let mut active_lanes: Vec<Option<(String, usize)>> = Vec::with_capacity(16);
    let mut next_color: usize = 0;

    // A filtered or paged history can omit parents. Never leave a lane waiting
    // for a row we won't render. Keep original parents for commit details.
    let mut visible: HashSet<_> = commits.iter().map(|commit| commit.oid.clone()).collect();
    for commit in commits {
        visible.remove(&commit.oid);
        let mut seen_parents = HashSet::new();
        let mut parents = commit
            .parents
            .iter()
            .filter(|oid| visible.contains(*oid) && seen_parents.insert(*oid));
        // 1. Find all lanes currently pointing to this commit's OID
        let matching_lanes: Vec<usize> = active_lanes
            .iter()
            .enumerate()
            .filter_map(|(lane_i, slot)| {
                slot.as_ref()
                    .filter(|(oid, _)| oid == &commit.oid)
                    .map(|_| lane_i)
            })
            .collect();

        // Incoming edges from the previous row into this row.
        // Duplicate lanes converging on this commit emit ONLY a smooth MergeIn curve
        // into `first_lane` (never an extra straight stub terminating in mid-air).
        let first_match = matching_lanes.first().copied();
        let mut incoming_edges: Vec<GraphEdge> = Vec::new();
        for (lane_i, slot) in active_lanes.iter().enumerate() {
            let Some((_, color_idx)) = slot else { continue };
            if let Some(target_lane) = first_match
                && lane_i != target_lane
                && matching_lanes.contains(&lane_i)
            {
                incoming_edges.push(GraphEdge {
                    from_lane: lane_i,
                    to_lane: target_lane,
                    color_idx: *color_idx,
                    kind: EdgeKind::MergeIn,
                });
            } else {
                incoming_edges.push(GraphEdge {
                    from_lane: lane_i,
                    to_lane: lane_i,
                    color_idx: *color_idx,
                    kind: EdgeKind::Straight,
                });
            }
        }

        // Determine primary lane and color for this commit
        let (commit_lane, commit_color) = if let Some(first_lane) = first_match {
            let color = active_lanes[first_lane].as_ref().map(|(_, c)| *c).unwrap_or(0);
            // Release duplicate lanes that converged into `first_lane` above
            for &dup_lane in matching_lanes.iter().skip(1) {
                active_lanes[dup_lane] = None;
            }
            (first_lane, color)
        } else {
            // Allocate the first free lane, or append a new lane
            let color = next_color % LANE_COLOR_COUNT;
            next_color = next_color.wrapping_add(1);
            if let Some(free_lane) = active_lanes.iter().position(|s| s.is_none()) {
                active_lanes[free_lane] = Some((commit.oid.clone(), color));
                (free_lane, color)
            } else {
                let lane_idx = active_lanes.len();
                active_lanes.push(Some((commit.oid.clone(), color)));
                (lane_idx, color)
            }
        };

        // 2. Compute outgoing edges toward parents in the next row
        let mut outgoing_edges: Vec<GraphEdge> = Vec::new();

        // Keep unrelated active lanes going straight down
        for (lane_i, slot) in active_lanes.iter().enumerate() {
            if lane_i == commit_lane {
                continue;
            }
            if let Some((_, color_idx)) = slot {
                outgoing_edges.push(GraphEdge {
                    from_lane: lane_i,
                    to_lane: lane_i,
                    color_idx: *color_idx,
                    kind: EdgeKind::Straight,
                });
            }
        }

        if let Some(first_parent) = parents.next() {
            // First parent continues straight down on `commit_lane` (keeps main/leftmost line straight!).
            // If an existing *left* lane (< commit_lane) already tracks first_parent, converge leftward into it.
            // If an existing *right* lane (> commit_lane) tracks first_parent, keep first_parent on `commit_lane`
            // so the mainline stays straight and the right lane converges when the parent row renders.
            if let Some(existing_lane) = active_lanes.iter().enumerate().find_map(|(i, s)| {
                if i < commit_lane {
                    s.as_ref().filter(|(oid, _)| oid == first_parent).map(|_| i)
                } else {
                    None
                }
            }) {
                // First parent is already tracked in a leftmost lane: merge cleanly leftward into it
                active_lanes[commit_lane] = None;
                outgoing_edges.push(GraphEdge {
                    from_lane: commit_lane,
                    to_lane: existing_lane,
                    color_idx: commit_color,
                    kind: EdgeKind::BranchOut,
                });
            } else {
                active_lanes[commit_lane] = Some((first_parent.clone(), commit_color));
                outgoing_edges.push(GraphEdge {
                    from_lane: commit_lane,
                    to_lane: commit_lane,
                    color_idx: commit_color,
                    kind: EdgeKind::Straight,
                });
            }

            // Additional parents (merge commits) fork out to existing or newly allocated lanes
            for extra_parent in parents {
                if let Some((existing_lane, existing_color)) =
                    active_lanes.iter().enumerate().find_map(|(i, s)| {
                        s.as_ref()
                            .filter(|(oid, _)| oid == extra_parent)
                            .map(|(_, c)| (i, *c))
                    })
                {
                    if existing_lane != commit_lane {
                        outgoing_edges.push(GraphEdge {
                            from_lane: commit_lane,
                            to_lane: existing_lane,
                            color_idx: existing_color,
                            kind: EdgeKind::BranchOut,
                        });
                    }
                } else {
                    let color = next_color % LANE_COLOR_COUNT;
                    next_color = next_color.wrapping_add(1);
                    let target_lane = if let Some(free) = active_lanes.iter().position(|s| s.is_none()) {
                        active_lanes[free] = Some((extra_parent.clone(), color));
                        free
                    } else {
                        let lane_idx = active_lanes.len();
                        active_lanes.push(Some((extra_parent.clone(), color)));
                        lane_idx
                    };
                    outgoing_edges.push(GraphEdge {
                        from_lane: commit_lane,
                        to_lane: target_lane,
                        color_idx: color,
                        kind: EdgeKind::BranchOut,
                    });
                }
            }
        } else {
            active_lanes[commit_lane] = None;
        }

        // Trim trailing empty slots to keep width compact
        while active_lanes.last().is_some_and(|s| s.is_none()) {
            active_lanes.pop();
        }

        let max_lanes = active_lanes
            .len()
            .max(commit_lane + 1)
            .max(
                incoming_edges
                    .iter()
                    .map(|e| e.from_lane.max(e.to_lane) + 1)
                    .max()
                    .unwrap_or(1),
            )
            .max(
                outgoing_edges
                    .iter()
                    .map(|e| e.from_lane.max(e.to_lane) + 1)
                    .max()
                    .unwrap_or(1),
            );

        commit.lane = commit_lane;
        commit.color_idx = commit_color;
        commit.incoming_edges = incoming_edges;
        commit.outgoing_edges = outgoing_edges;
        commit.max_lanes = max_lanes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stub_commit(oid: &str, parents: &[&str]) -> CommitNode {
        CommitNode {
            oid: oid.into(),
            short_oid: oid[..oid.len().min(7)].into(),
            parents: parents.iter().map(|s| (*s).into()).collect(),
            author_name: "Test".into(),
            author_email: "test@example.com".into(),
            timestamp: 0,
            subject: format!("commit {oid}"),
            body: String::new(),
            refs: Vec::new(),
            is_signed: false,
            lane: 0,
            color_idx: 0,
            incoming_edges: Vec::new(),
            outgoing_edges: Vec::new(),
            max_lanes: 1,
        }
    }

    #[test]
    fn sparse_search_does_not_accumulate_dangling_edges() {
        let mut commits: Vec<_> = (0..5000)
            .map(|i| stub_commit(&format!("hit{i}"), &[&format!("missing{i}")]))
            .collect();
        compute_commit_graph_layout(&mut commits);
        assert!(
            commits
                .iter()
                .all(|c| c.max_lanes == 1 && c.incoming_edges.is_empty() && c.outgoing_edges.is_empty())
        );
        assert_eq!(commits[0].parents, ["missing0"]);
    }

    #[test]
    fn hidden_first_parent_does_not_hide_a_visible_merge_parent() {
        let mut commits = [
            stub_commit("merge", &["missing", "present"]),
            stub_commit("present", &[]),
        ];
        compute_commit_graph_layout(&mut commits);
        assert_eq!(commits[0].outgoing_edges.len(), 1);
        assert_eq!(commits[1].incoming_edges.len(), 1);
    }

    #[test]
    fn linear_history_stays_on_lane_zero() {
        let mut commits = vec![
            stub_commit("c3", &["c2"]),
            stub_commit("c2", &["c1"]),
            stub_commit("c1", &[]),
        ];
        compute_commit_graph_layout(&mut commits);
        assert!(commits.iter().all(|c| c.lane == 0));
    }

    #[test]
    fn merge_commit_forks_and_converges_cleanly() {
        let mut commits = vec![
            stub_commit("m1", &["main1", "feat1"]),
            stub_commit("feat1", &["base"]),
            stub_commit("main1", &["base"]),
            stub_commit("base", &[]),
        ];
        compute_commit_graph_layout(&mut commits);
        assert_eq!(commits[0].lane, 0);
        assert_eq!(commits[1].lane, 1);
        assert_eq!(commits[2].lane, 0);
        assert_eq!(commits[3].lane, 0);

        // Converging duplicate lane 1 on `base` must ONLY emit MergeIn(1 -> 0) and ZERO straight stub on lane 1.
        let base = &commits[3];
        assert!(
            base.incoming_edges
                .iter()
                .any(|e| e.from_lane == 1 && e.to_lane == 0 && e.kind == EdgeKind::MergeIn)
        );
        assert!(
            !base
                .incoming_edges
                .iter()
                .any(|e| e.from_lane == 1 && e.to_lane == 1 && e.kind == EdgeKind::Straight),
            "stray vertical stub emitted on converging duplicate lane: {:?}",
            base.incoming_edges
        );
    }

    #[test]
    fn duplicate_and_already_visited_parents_do_not_leak_lanes() {
        let mut commits = vec![
            stub_commit("top", &["base", "base"]),
            stub_commit("base", &["top"]),
        ];
        compute_commit_graph_layout(&mut commits);
        assert_eq!(commits[0].outgoing_edges.len(), 1);
        assert!(commits[1].outgoing_edges.is_empty());
        assert_eq!(commits[1].max_lanes, 1);
    }
}
