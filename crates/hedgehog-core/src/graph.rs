use crate::models::{CommitNode, EdgeKind, GraphEdge};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Number of distinct lane accent colors in the GitHedgehog palette.
pub const LANE_COLOR_COUNT: usize = 8;

/// Computed swimlane layout for a single commit row, stored independently from immutable
/// `Arc<CommitNode>` payload data so pagination never clones commit text/metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitGraphRow {
    pub lane: usize,
    pub color_idx: usize,
    pub incoming_edges: Vec<GraphEdge>,
    pub outgoing_edges: Vec<GraphEdge>,
    pub max_lanes: usize,
}

impl Default for CommitGraphRow {
    fn default() -> Self {
        Self {
            lane: 0,
            color_idx: 0,
            incoming_edges: Vec::new(),
            outgoing_edges: Vec::new(),
            max_lanes: 1,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct GraphLaneState {
    active_lanes: Vec<Option<(String, usize)>>,
    next_color: usize,
}

fn step_commit_layout(
    state: &mut GraphLaneState,
    oid: &str,
    parents_slice: &[String],
    visible: &mut HashSet<&str>,
) -> CommitGraphRow {
    visible.remove(oid);
    let mut seen_parents = HashSet::new();
    let mut parents = parents_slice
        .iter()
        .filter(|p| visible.contains(p.as_str()) && seen_parents.insert(p.as_str()));

    // 1. Find all lanes currently pointing to this commit's OID
    let matching_lanes: Vec<usize> = state
        .active_lanes
        .iter()
        .enumerate()
        .filter_map(|(lane_i, slot)| {
            slot.as_ref()
                .filter(|(slot_oid, _)| slot_oid == oid)
                .map(|_| lane_i)
        })
        .collect();

    // Incoming edges from the previous row into this row.
    // Duplicate lanes converging on this commit emit ONLY a smooth MergeIn curve
    // into `first_lane` (never an extra straight stub terminating in mid-air).
    let first_match = matching_lanes.first().copied();
    let mut incoming_edges: Vec<GraphEdge> = Vec::new();
    for (lane_i, slot) in state.active_lanes.iter().enumerate() {
        let Some((slot_oid, color_idx)) = slot else {
            continue;
        };
        if let Some(target_lane) = first_match
            && lane_i != target_lane
            && slot_oid == oid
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
        let color = state.active_lanes[first_lane]
            .as_ref()
            .map(|(_, c)| *c)
            .unwrap_or(0);
        // Release duplicate lanes that converged into `first_lane` above
        for &dup_lane in matching_lanes.iter().skip(1) {
            state.active_lanes[dup_lane] = None;
        }
        (first_lane, color)
    } else {
        // Allocate the first free lane, or append a new lane
        let color = state.next_color % LANE_COLOR_COUNT;
        state.next_color = state.next_color.wrapping_add(1);
        if let Some(free_lane) = state.active_lanes.iter().position(|s| s.is_none()) {
            state.active_lanes[free_lane] = Some((oid.to_string(), color));
            (free_lane, color)
        } else {
            let lane_idx = state.active_lanes.len();
            state.active_lanes.push(Some((oid.to_string(), color)));
            (lane_idx, color)
        }
    };

    // 2. Compute outgoing edges toward parents in the next row
    let mut outgoing_edges: Vec<GraphEdge> = Vec::new();

    // Keep unrelated active lanes going straight down
    for (lane_i, slot) in state.active_lanes.iter().enumerate() {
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
        if let Some(existing_lane) = state.active_lanes.iter().enumerate().find_map(|(i, s)| {
            if i < commit_lane {
                s.as_ref().filter(|(p_oid, _)| p_oid == first_parent).map(|_| i)
            } else {
                None
            }
        }) {
            // First parent is already tracked in a leftmost lane: merge cleanly leftward into it
            state.active_lanes[commit_lane] = None;
            outgoing_edges.push(GraphEdge {
                from_lane: commit_lane,
                to_lane: existing_lane,
                color_idx: commit_color,
                kind: EdgeKind::BranchOut,
            });
        } else {
            state.active_lanes[commit_lane] = Some((first_parent.clone(), commit_color));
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
                state.active_lanes.iter().enumerate().find_map(|(i, s)| {
                    s.as_ref()
                        .filter(|(p_oid, _)| p_oid == extra_parent)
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
                let color = state.next_color % LANE_COLOR_COUNT;
                state.next_color = state.next_color.wrapping_add(1);
                let target_lane = if let Some(free) = state.active_lanes.iter().position(|s| s.is_none()) {
                    state.active_lanes[free] = Some((extra_parent.clone(), color));
                    free
                } else {
                    let lane_idx = state.active_lanes.len();
                    state.active_lanes.push(Some((extra_parent.clone(), color)));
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
        state.active_lanes[commit_lane] = None;
    }

    // Trim trailing empty slots to keep width compact
    while state.active_lanes.last().is_some_and(|s| s.is_none()) {
        state.active_lanes.pop();
    }

    let max_lanes = state
        .active_lanes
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

    CommitGraphRow {
        lane: commit_lane,
        color_idx: commit_color,
        incoming_edges,
        outgoing_edges,
        max_lanes,
    }
}

/// Assigns straight-line swimlanes and per-row edge segments
/// to a topologically ordered list of commits in O(N * active_lanes) time.
pub fn compute_commit_graph_layout(commits: &mut [CommitNode]) {
    let mut state = GraphLaneState {
        active_lanes: Vec::with_capacity(16),
        next_color: 0,
    };
    // A filtered or paged history can omit parents. Never leave a lane waiting
    // for a row we won't render. Keep original parents for commit details.
    let owned_oids: Vec<String> = commits.iter().map(|c| c.oid.clone()).collect();
    let mut visible: HashSet<&str> = owned_oids.iter().map(String::as_str).collect();
    for commit in commits {
        let row = step_commit_layout(&mut state, &commit.oid, &commit.parents, &mut visible);
        commit.lane = row.lane;
        commit.color_idx = row.color_idx;
        commit.incoming_edges = row.incoming_edges;
        commit.outgoing_edges = row.outgoing_edges;
        commit.max_lanes = row.max_lanes;
    }
}

/// Fast 64-bit hash for commit OIDs (works for both SHA hex strings and short test OIDs).
#[inline]
fn fast_oid_hash(oid: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in oid.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // SplitMix64 finalizer so 4 independent 13-bit Bloom indices are uniformly distributed.
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// Immutable per-page OID index pairing a 1 KiB (8,192-bit, 4-hash) Bloom filter (~0.22% FP rate
/// at 500 commits/page) with an exact `HashMap<String, usize>`.
/// Shared via `Arc` so cloning 200k-commit history stays O(num_pages) (~0.005ms) while
/// `contains_oid` / `append_page` skip >99.7% of pages in ~1ns per page.
#[derive(Debug)]
struct PageOidIndex {
    bloom: [u64; 128],
    map: HashMap<String, usize>,
}

impl PageOidIndex {
    fn from_map(map: HashMap<String, usize>) -> Self {
        let mut bloom = [0u64; 128];
        for oid in map.keys() {
            let h = fast_oid_hash(oid);
            for shift in [0u32, 13, 26, 39] {
                let bit = ((h >> shift) & 8191) as usize;
                bloom[bit >> 6] |= 1u64 << (bit & 63);
            }
        }
        Self { bloom, map }
    }

    #[inline]
    fn might_contain(&self, hash: u64) -> bool {
        let b0 = (hash & 8191) as usize;
        let b1 = ((hash >> 13) & 8191) as usize;
        let b2 = ((hash >> 26) & 8191) as usize;
        let b3 = ((hash >> 39) & 8191) as usize;
        ((self.bloom[b0 >> 6] >> (b0 & 63))
            & (self.bloom[b1 >> 6] >> (b1 & 63))
            & (self.bloom[b2 >> 6] >> (b2 & 63))
            & (self.bloom[b3 >> 6] >> (b3 & 63))
            & 1)
            != 0
    }
}

/// Page-oriented, `Arc`-shared commit history with incremental checkpointed graph layout.
/// - Cloning the handle on the UI thread copies only O(num_pages) `Arc` pointers (~100 pointers
///   at 50,000 commits, ~400 at 200,000 commits) with ZERO per-commit `String`/`HashMap` cloning.
/// - Appending a new page recomputes layout strictly from the earliest page whose previously
///   unloaded parent just became visible (typically only the previous boundary page + new page).
#[derive(Debug, Clone, Default)]
pub struct PagedCommitHistory {
    pages: Vec<Arc<[Arc<CommitNode>]>>,
    /// Per-page `Arc`-shared Bloom + exact OID -> local index maps.
    oid_pages: Vec<Arc<PageOidIndex>>,
    layout_pages: Vec<Arc<[CommitGraphRow]>>,
    page_max_lanes: Vec<usize>,
    page_offsets: Vec<usize>,
    checkpoints: Vec<Arc<GraphLaneState>>,
    end_checkpoint: GraphLaneState,
    /// Maps each parent OID not yet loaded when referenced -> earliest page index needing relayout.
    unresolved_parents: HashMap<String, usize>,
    total_len: usize,
    max_lanes: usize,
}

impl PagedCommitHistory {
    pub fn from_page(commits: Vec<CommitNode>) -> Self {
        let mut history = Self::default();
        history.append_page(commits);
        history
    }

    pub fn len(&self) -> usize {
        self.total_len
    }

    pub fn is_empty(&self) -> bool {
        self.total_len == 0
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn max_lanes(&self) -> usize {
        self.max_lanes.max(1)
    }

    pub fn contains_oid(&self, oid: &str) -> bool {
        let h = fast_oid_hash(oid);
        self.oid_pages
            .iter()
            .rev()
            .any(|idx| idx.might_contain(h) && idx.map.contains_key(oid))
    }

    pub fn get(&self, idx: usize) -> Option<(&Arc<CommitNode>, &CommitGraphRow)> {
        if idx >= self.total_len {
            return None;
        }
        let page_idx = self
            .page_offsets
            .partition_point(|&start| start <= idx)
            .checked_sub(1)?;
        let local = idx - self.page_offsets[page_idx];
        Some((
            self.pages.get(page_idx)?.get(local)?,
            self.layout_pages.get(page_idx)?.get(local)?,
        ))
    }

    pub fn get_commit(&self, idx: usize) -> Option<&Arc<CommitNode>> {
        self.get(idx).map(|(commit, _)| commit)
    }

    pub fn first(&self) -> Option<&Arc<CommitNode>> {
        self.get_commit(0)
    }

    pub fn position_by_oid(&self, oid: &str) -> Option<usize> {
        let h = fast_oid_hash(oid);
        for (page_idx, idx) in self.oid_pages.iter().enumerate() {
            if idx.might_contain(h)
                && let Some(&local) = idx.map.get(oid)
            {
                return Some(self.page_offsets[page_idx] + local);
            }
        }
        None
    }

    pub fn find_by_oid(&self, oid: &str) -> Option<&Arc<CommitNode>> {
        self.position_by_oid(oid).and_then(|idx| self.get_commit(idx))
    }

    pub fn iter_commits(&self) -> impl Iterator<Item = &Arc<CommitNode>> {
        self.pages.iter().flat_map(|page| page.iter())
    }

    /// Appends one freshly loaded page and incrementally updates graph layout starting from the
    /// earliest page whose previously-unresolved parent appeared in `commits`.
    pub fn append_page(&mut self, commits: Vec<CommitNode>) {
        let mut new_commits: Vec<Arc<CommitNode>> = Vec::with_capacity(commits.len());
        let mut new_oids: HashMap<String, usize> = HashMap::with_capacity(commits.len());
        let base_offset = self.total_len;
        for c in commits {
            if !self.contains_oid(&c.oid) && !new_oids.contains_key(&c.oid) {
                let local_idx = new_commits.len();
                new_oids.insert(c.oid.clone(), local_idx);
                new_commits.push(Arc::new(c));
            }
        }
        if new_commits.is_empty() {
            return;
        }

        let new_page_idx = self.pages.len();
        let page_len = new_commits.len();
        self.page_offsets.push(base_offset);
        self.total_len += page_len;
        self.pages.push(new_commits.into());
        self.oid_pages.push(Arc::new(PageOidIndex::from_map(new_oids)));

        let mut dirty_page = new_page_idx;
        if let Some(last_oids) = self.oid_pages.last() {
            for oid in last_oids.map.keys() {
                if let Some(earliest) = self.unresolved_parents.remove(oid.as_str()) {
                    dirty_page = dirty_page.min(earliest);
                }
            }
        }

        self.layout_from_page(dirty_page);
    }

    fn layout_from_page(&mut self, start_page: usize) {
        let mut state = if start_page < self.checkpoints.len() {
            (*self.checkpoints[start_page]).clone()
        } else {
            self.end_checkpoint.clone()
        };

        let mut visible: HashSet<&str> = self.oid_pages[start_page..]
            .iter()
            .flat_map(|idx| idx.map.keys().map(String::as_str))
            .collect();

        for page_idx in start_page..self.pages.len() {
            let ckpt = Arc::new(state.clone());
            if page_idx < self.checkpoints.len() {
                self.checkpoints[page_idx] = ckpt;
            } else {
                self.checkpoints.push(ckpt);
            }

            let page = &self.pages[page_idx];
            let mut rows = Vec::with_capacity(page.len());
            let mut page_max = 1usize;

            for commit in page.iter() {
                let row = step_commit_layout(&mut state, &commit.oid, &commit.parents, &mut visible);
                for parent in &commit.parents {
                    if !visible.contains(parent.as_str()) && !self.contains_oid(parent) {
                        self.unresolved_parents
                            .entry(parent.clone())
                            .and_modify(|earliest| *earliest = (*earliest).min(page_idx))
                            .or_insert(page_idx);
                    }
                }
                page_max = page_max.max(row.max_lanes);
                rows.push(row);
            }

            let rows_arc: Arc<[CommitGraphRow]> = rows.into();
            if page_idx < self.layout_pages.len() {
                self.layout_pages[page_idx] = rows_arc;
                self.page_max_lanes[page_idx] = page_max;
            } else {
                self.layout_pages.push(rows_arc);
                self.page_max_lanes.push(page_max);
            }
        }

        self.end_checkpoint = state;
        self.max_lanes = self.page_max_lanes.iter().copied().max().unwrap_or(1);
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

    #[test]
    fn paged_incremental_layout_matches_full_layout_and_shares_arcs() {
        // Build a 3-page history with merges spanning across page boundaries + an untouched early page.
        let all = vec![
            stub_commit("c0", &["c1"]),
            stub_commit("c1", &["c2"]),
            stub_commit("c2", &["c3"]),
            // page 1 boundary
            stub_commit("c3", &["c4", "feat1"]),
            stub_commit("feat1", &["c6"]),
            stub_commit("c4", &["c5"]),
            // page 2 boundary
            stub_commit("c5", &["c6"]),
            stub_commit("c6", &["c7"]),
            stub_commit("c7", &[]),
        ];
        let mut expected = all.clone();
        compute_commit_graph_layout(&mut expected);

        let mut paged = PagedCommitHistory::from_page(all[0..3].to_vec());
        let page0_before = Arc::clone(&paged.pages[0]);
        paged.append_page(all[3..6].to_vec());
        let layout0_after_page1 = Arc::clone(&paged.layout_pages[0]);
        // Page 2 only resolves parents from page 1 (`c4 -> c5`, `feat1 -> c6`), so page 0's
        // commit page and layout page must both remain untouched via Arc sharing.
        paged.append_page(all[6..9].to_vec());
        assert!(Arc::ptr_eq(&page0_before, &paged.pages[0]));
        assert!(Arc::ptr_eq(&layout0_after_page1, &paged.layout_pages[0]));

        assert_eq!(paged.len(), expected.len());
        for (i, exp) in expected.iter().enumerate() {
            let (commit, row) = paged.get(i).unwrap();
            assert_eq!(commit.oid, exp.oid);
            assert_eq!(row.lane, exp.lane, "lane mismatch at {i}");
            assert_eq!(row.color_idx, exp.color_idx, "color mismatch at {i}");
            assert_eq!(row.incoming_edges, exp.incoming_edges, "incoming mismatch at {i}");
            assert_eq!(row.outgoing_edges, exp.outgoing_edges, "outgoing mismatch at {i}");
            assert_eq!(row.max_lanes, exp.max_lanes, "max_lanes mismatch at {i}");
        }
        assert_eq!(paged.position_by_oid("feat1"), Some(4));
        assert_eq!(paged.find_by_oid("c7").map(|c| c.oid.as_str()), Some("c7"));
    }
}
