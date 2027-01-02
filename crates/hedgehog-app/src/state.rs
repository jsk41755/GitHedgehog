use crate::theme::HedgehogPalette;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;
use hedgehog_auth::{CloudPatchRecord, LOCAL_USER_ID, LocalStore, PatchPageCursor, WorkspaceRecord};
use hedgehog_core::merge::load_conflict_file;
use hedgehog_core::rebase::{
    RebaseDirtySnapshot, current_head_ref_and_oid, execute_interactive_rebase_for_head,
    plan_interactive_rebase, rebase_abort_with_confirmed_snapshot, rebase_continue,
    rebase_skip_with_confirmed_snapshot, unrelated_rebase_dirty_snapshot,
};
use hedgehog_core::{
    BlameLine, CommitNode, ConflictChoice, ConflictFile, FileDiff, GitEngine, GitFlow, GitFlowConfig, GitRef,
    HedgehogError, HookInfo, LfsFileInfo, PullMode, RebaseTodoItem, RemoteInfo, RepoSummary, RepoWatcher,
    ResetMode, StashEntry, SubmoduleInfo, UndoActionKind, UndoManager, WorkingTreeStatus, WorktreeInfo,
};
use hedgehog_terminal::TerminalSession;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

pub const COMMIT_PAGE_SIZE: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainTab {
    Repository,
    Workspaces,
    CloudPatches,
    Settings,
}

/// Primary Repository Workspace views
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceView {
    /// History view: Top Commit Graph + Bottom Split Details & Diff
    History,
    /// File Status view: Left Staged/Unstaged + Right Live Diff/Editor + Bottom Commit Box
    FileStatus,
    /// 3-Way Merge Conflict Editor
    MergeConflict,
    /// Interactive Rebase Planner
    InteractiveRebase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffViewMode {
    Inline,
    Split,
    Editor,
    Blame,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestructiveAction {
    RemoveRemote(RemoteInfo),
    Discard {
        path: String,
        untracked: bool,
    },
    ReloadEditorFile {
        path: String,
    },
    ReloadConflictFile {
        path: String,
    },
    Hunk {
        path: String,
        index: usize,
        request: uuid::Uuid,
        diff: Box<FileDiff>,
    },
    HardReset {
        oid: String,
        prev_oid: String,
        branch: Option<String>,
    },
    MixedReset {
        oid: String,
        prev_oid: String,
        branch: Option<String>,
    },
    DeleteBranch {
        name: String,
        force: bool,
    },
    DeleteTag {
        name: String,
    },
    DropStash {
        index: usize,
        oid: String,
        message: String,
    },
    RemoveWorktree {
        path: PathBuf,
        force: bool,
    },
    CloseTabWithUnsavedEdits {
        name: String,
        count: usize,
    },
    CloseWindowWithUnsavedEdits {
        repo_count: usize,
        file_count: usize,
    },
    RebaseSkip {
        snapshot: RebaseDirtySnapshot,
    },
    RebaseAbort {
        snapshot: RebaseDirtySnapshot,
    },
    InitGitFlow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalKind {
    None,
    CloneRepo,
    EditIdentity {
        root: PathBuf,
    },
    AddRemote {
        root: PathBuf,
    },
    EditRemoteUrl {
        root: PathBuf,
        name: String,
    },
    RenameBranch {
        root: PathBuf,
        old_name: String,
    },
    LfsTrack {
        root: PathBuf,
    },
    ConfigureSigning {
        root: PathBuf,
        enabled: bool,
        format: String,
    },
    EditConflictHunk {
        hunk_id: usize,
    },
    StashPreview,
    EditWorkspace {
        id: String,
    },
    Reword {
        index: usize,
    },
    Push {
        root: PathBuf,
        branch: String,
        remote: Option<String>,
        track: bool,
        force_with_lease: bool,
        /// Arc-shared snapshot of remote branch tips `(remote, branch) -> oid` captured when
        /// opening Push so `--force-with-lease=refs/heads/<target>:<oid>` never accepts commits
        /// fetched later and per-frame modal cloning stays O(1).
        remote_oids: Arc<std::collections::BTreeMap<(String, String), String>>,
    },
    PushTag {
        root: PathBuf,
        selected_idx: Option<usize>,
        tag_full_ref: Option<String>,
        tag_name: Option<String>,
        tag_oid: Option<String>,
        /// Arc-shared snapshot of tags captured when opening Push Tag so cloning `ModalKind`
        /// per frame is O(1) even with tens of thousands of tags.
        tags: Arc<[PushTagEntry]>,
        remote: Option<String>,
    },
    CreateBranch {
        from_ref: Option<String>,
    },
    MergeBranchPicker,
    CreateTag {
        target_oid: String,
    },
    CreateStash,
    GitFlowMenu,
    AddWorktree,
    AddWorktreePath {
        origin_root: PathBuf,
        branch: String,
    },
    OpenRepoPath,
    InitRepoPath,
    CloneDestinationPath {
        url: String,
    },
    CreateCloudPatch,
    CreateWorkspace,
    CommandPalette,
    DropNonGitFolder(PathBuf),
    Confirm {
        root: PathBuf,
        action: DestructiveAction,
    },
    ConfirmCloudDelete {
        is_workspace: bool,
        id: String,
        title: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushTagEntry {
    pub full_ref: String,
    pub full_ref_lower: String,
    pub name: String,
    pub name_lower: String,
    pub oid: String,
    pub short_oid: String,
}

impl PushTagEntry {
    pub fn new(full_ref: String, name: String, oid: String) -> Self {
        let full_ref_lower = full_ref.to_lowercase();
        let name_lower = name.to_lowercase();
        let short_oid = oid[..oid.len().min(7)].to_string();
        Self {
            full_ref,
            full_ref_lower,
            name,
            name_lower,
            oid,
            short_oid,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub struct ToastMessage {
    pub kind: ToastKind,
    pub text: String,
}

#[derive(Clone)]
pub struct StashPreviewState {
    pub index: usize,
    pub oid: String,
    pub message: String,
    pub loading: bool,
    pub files: Arc<[Arc<FileDiff>]>,
    pub file_indices: Arc<[crate::views::diff_viewer::DiffRowIndex]>,
    pub selected_file_idx: usize,
    pub error: Option<String>,
    pub scroll_handle: UniformListScrollHandle,
}

#[derive(Debug, Clone)]
pub struct CommitContextMenu {
    pub commit_oid: String,
    pub short_oid: String,
    pub subject: String,
    pub body: String,
    pub position: Point<Pixels>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarSectionKind {
    Branches,
    Tags,
    Remotes,
    Stashes,
    Worktrees,
    Submodules,
    LfsHooks,
}

/// Lightweight index-only virtualized row for the left repository sidebar.
/// Holding only indices into `OpenRepoTab`'s slices avoids cloning branch/tag/remote vectors per frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarRow {
    SectionHeader(SidebarSectionKind),
    LocalBranch(usize),
    Tag(usize),
    AddRemoteButton,
    RemoteHeader {
        remote_idx: Option<usize>,
        fallback_branch_ref_idx: usize,
    },
    RemoteBranch(usize),
    Stash(usize),
    AddWorktreeButton,
    Worktree(usize),
    SubmoduleUpdateButton,
    Submodule(usize),
    LfsStatusRow,
    LfsFile(usize),
    HooksHeaderRow,
    Hook(usize),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SidebarCounts {
    pub local_branches: usize,
    pub remote_branches: usize,
    pub tags: usize,
    pub stashes: usize,
    pub worktrees: usize,
    pub submodules: usize,
    pub lfs_hooks: usize,
    pub enabled_hooks: usize,
}

#[derive(Debug, Clone)]
pub struct SidebarSections {
    pub branches: bool,
    pub tags: bool,
    pub remotes: bool,
    pub stashes: bool,
    pub worktrees: bool,
    pub submodules: bool,
    pub lfs_hooks: bool,
}

impl Default for SidebarSections {
    fn default() -> Self {
        Self {
            branches: true,
            tags: true,
            remotes: true,
            stashes: true,
            worktrees: true,
            submodules: false,
            lfs_hooks: false,
        }
    }
}

// A draft belongs to one path in one tab. Keep the disk snapshot independent
// of the textarea so an external edit can never be mistaken for our draft.
struct EditorDraft {
    original: String,
    preserve_crlf: bool,
    crlf_count: usize,
    edit_version: u64,
    saved_version: u64,
    cached_dirty: std::cell::Cell<Option<(u64, bool)>>,
    input: Entity<TextareaState>,
    _subscription: Subscription,
}

impl EditorDraft {
    fn is_dirty(&self, cx: &App) -> bool {
        if self.edit_version == self.saved_version {
            return false;
        }
        if let Some((ver, dirty)) = self.cached_dirty.get()
            && ver == self.edit_version
        {
            return dirty;
        }
        // Zero-copy streaming comparison against the textarea's Rope chunks (avoids copying the
        // entire file into a fresh String on every single keystroke).
        let rope = self.input.read(cx).text();
        let dirty = !edited_matches_original_chunks(
            &self.original,
            self.preserve_crlf,
            self.crlf_count,
            rope.len(),
            rope.chunks(),
        );
        self.cached_dirty.set(Some((self.edit_version, dirty)));
        dirty
    }
}

fn analyze_crlf(s: &str) -> (bool, usize) {
    let bytes = s.as_bytes();
    let mut crlf_count = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            if i > 0 && bytes[i - 1] == b'\r' {
                crlf_count += 1;
            } else {
                return (false, 0);
            }
        }
    }
    (crlf_count > 0, crlf_count)
}

/// Zero-allocation streaming check comparing chunked edited text (e.g. `ropey::Rope::chunks()`)
/// against `original` under pure-CRLF normalization, handling `\r\n` split across chunk boundaries.
fn edited_matches_original_chunks<'a>(
    original: &str,
    preserve_crlf: bool,
    crlf_count: usize,
    edited_len: usize,
    chunks: impl Iterator<Item = &'a str>,
) -> bool {
    let orig_bytes = original.as_bytes();
    if !preserve_crlf {
        if edited_len != orig_bytes.len() {
            return false;
        }
        let mut oi = 0usize;
        for chunk in chunks {
            let cb = chunk.as_bytes();
            if oi + cb.len() > orig_bytes.len() || &orig_bytes[oi..oi + cb.len()] != cb {
                return false;
            }
            oi += cb.len();
        }
        return oi == orig_bytes.len();
    }
    if edited_len > orig_bytes.len() || edited_len.saturating_add(crlf_count) < orig_bytes.len() {
        return false;
    }
    let mut oi = 0usize;
    let mut pending_cr = false;
    for chunk in chunks {
        for &eb in chunk.as_bytes() {
            if pending_cr {
                pending_cr = false;
                if eb == b'\n' {
                    if oi + 1 >= orig_bytes.len() || orig_bytes[oi] != b'\r' || orig_bytes[oi + 1] != b'\n' {
                        return false;
                    }
                    oi += 2;
                    continue;
                }
                if oi >= orig_bytes.len() || orig_bytes[oi] != b'\r' {
                    return false;
                }
                oi += 1;
            }
            if eb == b'\r' {
                pending_cr = true;
            } else if eb == b'\n' {
                if oi + 1 >= orig_bytes.len() || orig_bytes[oi] != b'\r' || orig_bytes[oi + 1] != b'\n' {
                    return false;
                }
                oi += 2;
            } else {
                if oi >= orig_bytes.len() || orig_bytes[oi] != eb {
                    return false;
                }
                oi += 1;
            }
        }
    }
    if pending_cr {
        if oi >= orig_bytes.len() || orig_bytes[oi] != b'\r' {
            return false;
        }
        oi += 1;
    }
    oi == orig_bytes.len()
}

/// Zero-allocation check comparing `edited` against `original` under pure-CRLF normalization.
#[cfg(test)]
fn edited_matches_original(original: &str, preserve_crlf: bool, crlf_count: usize, edited: &str) -> bool {
    edited_matches_original_chunks(
        original,
        preserve_crlf,
        crlf_count,
        edited.len(),
        std::iter::once(edited),
    )
}

fn normalize_to_crlf(edited: &str) -> String {
    let bytes = edited.as_bytes();
    let extra = bytes
        .iter()
        .enumerate()
        .filter(|&(i, &b)| b == b'\n' && (i == 0 || bytes[i - 1] != b'\r'))
        .count();
    let mut out = String::with_capacity(edited.len() + extra);
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' && (i == 0 || bytes[i - 1] != b'\r') {
            out.push_str(&edited[start..i]);
            out.push_str("\r\n");
            start = i + 1;
        }
    }
    out.push_str(&edited[start..]);
    out
}

fn editor_content(original: &str, disk: &str, edited: &str) -> Option<String> {
    if disk != original || disk.contains('\0') || edited.contains('\0') {
        return None;
    }
    if analyze_crlf(original).0 {
        return Some(normalize_to_crlf(edited));
    }
    Some(edited.to_owned())
}

pub struct OpenRepoTab {
    pub engine: GitEngine,
    pub summary: RepoSummary,
    pub refs: Vec<GitRef>,
    pub cached_push_tags: Arc<[PushTagEntry]>,
    pub remotes: Vec<RemoteInfo>,
    pub commits: hedgehog_core::PagedCommitHistory,
    pub verified_signed_oids: std::collections::HashSet<String>,
    pub history_fingerprint: Option<u64>,
    pub cached_max_lanes: usize,
    pub commit_limit: usize,
    pub history_query: String,
    /// Exact search query that produced the currently displayed `commits` list.
    applied_history_query: String,
    pub history_anchor_rev: Option<String>,
    pub loading_history: bool,
    pending_search_request: Option<uuid::Uuid>,
    history_request: uuid::Uuid,
    refresh_request: uuid::Uuid,
    status_request: uuid::Uuid,
    pub status: WorkingTreeStatus,
    pub stashes: Vec<StashEntry>,
    pub submodules: Vec<SubmoduleInfo>,
    pub worktrees: Vec<WorktreeInfo>,
    pub lfs_files: Vec<LfsFileInfo>,
    pub hooks: Vec<HookInfo>,
    pub undo: UndoManager,
    pub watcher: Option<RepoWatcher>,

    // Workspace View & Selection State
    pub workspace_view: WorkspaceView,
    pub selected_commit_idx: Option<usize>,
    pub selected_commit_file_idx: usize,
    pub commit_preview: CommitPreview,
    pub is_loading_diff: bool,

    pub diff_mode: DiffViewMode,
    pub active_file_diff: Option<FileDiff>,
    pub active_diff_index: crate::views::diff_viewer::DiffRowIndex,
    pub working_diff_scroll_handle: UniformListScrollHandle,
    pub history_diff_scroll_handle: UniformListScrollHandle,
    pub active_diff_staged: bool,
    pub active_diff_untracked: bool,
    drafts: std::collections::HashMap<String, EditorDraft>,
    saving_editor_paths: std::collections::HashSet<String>,
    pub active_blame: Vec<BlameLine>,
    pub active_blame_widest: Option<usize>,
    pub loading_blame: bool,
    pub loading_file: bool,
    file_request: uuid::Uuid,
    editor_load_request: uuid::Uuid,
    blame_request: uuid::Uuid,
    diff_request: uuid::Uuid,

    pub active_conflict: Option<ConflictFile>,
    conflict_drafts: std::collections::HashMap<String, ConflictFile>,
    saving_conflict_paths: std::collections::HashSet<String>,
    conflict_request: uuid::Uuid,
    pub conflict_output_lines: Arc<Vec<String>>,
    pub conflict_output_widest: Option<usize>,
    pub conflict_output_scroll_handle: UniformListScrollHandle,
    pub rebase_onto: String,
    pub rebase_branch: Option<String>,
    pub rebase_head_oid: String,
    pub rebase_items: Vec<RebaseTodoItem>,
    rebase_request: uuid::Uuid,

    // Virtualized reference-based sidebar cache (rebuilt only on repo/section mutation, never per frame)
    pub sidebar_scroll_handle: UniformListScrollHandle,
    pub sidebar_rows: Arc<[SidebarRow]>,
    pub sidebar_counts: SidebarCounts,

    // Worktree-aware embedded terminals (synchronous slot list so pending worktree spawns
    // immediately own focus and queue early commands instead of misrouting to another worktree).
    pub terminals: Vec<TerminalTab>,
    pub active_terminal_idx: usize,
    pub terminal_scroll_handle: UniformListScrollHandle,
    pub last_terminal_version: u64,
    pub last_terminal_size: Arc<AtomicU32>,

    // Commit options & per-tab draft message
    pub amend_commit: bool,
    /// Pinned `(head_branch, head_oid)` active when Amend was toggled ON.
    pub amend_target: Option<(Option<String>, String)>,
    pub sign_commit: bool,
    pub draft_commit_summary: String,
    pub draft_commit_body: String,
    pub scroll_handle: UniformListScrollHandle,
}

#[derive(Clone, Default)]
pub struct CommitPreview {
    pub oid: Option<String>,
    pub files: Arc<[FileDiff]>,
    pub file_indices: Arc<[crate::views::diff_viewer::DiffRowIndex]>,
    pub is_signed: bool,
    pub error: Option<String>,
}

impl CommitPreview {
    fn load(engine: &GitEngine, oid: &str) -> Self {
        let is_signed = engine.check_commit_signed(oid);
        match engine.commit_diff(oid) {
            Ok(files) => {
                let file_indices: Vec<_> = files
                    .iter()
                    .map(|f| crate::views::diff_viewer::index_diff_hunks(&f.hunks))
                    .collect();
                Self {
                    oid: Some(oid.to_string()),
                    files: files.into(),
                    file_indices: file_indices.into(),
                    is_signed,
                    error: None,
                }
            }
            Err(e) => Self {
                oid: Some(oid.to_string()),
                ..Self::failed(e)
            },
        }
    }

    fn failed(error: impl std::fmt::Display) -> Self {
        Self {
            error: Some(error.to_string()),
            ..Self::default()
        }
    }
}

fn refs_history_fingerprint(
    summary: Option<&RepoSummary>,
    refs: Option<&[GitRef]>,
    stashes: Option<&[StashEntry]>,
) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let s = summary?;
    let r = refs?;
    let st = stashes?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.head_branch.hash(&mut h);
    s.head_oid.hash(&mut h);
    r.len().hash(&mut h);
    for rf in r {
        rf.full_name.hash(&mut h);
        rf.target_ref_oid().hash(&mut h);
        rf.oid.hash(&mut h);
    }
    st.len().hash(&mut h);
    for entry in st {
        entry.oid.hash(&mut h);
    }
    Some(h.finish())
}

fn drop_history_in_background(rt: &Arc<tokio::runtime::Runtime>, old: hedgehog_core::PagedCommitHistory) {
    if !old.is_empty() {
        rt.spawn_blocking(move || drop(old));
    }
}

fn conflict_has_unsaved_edits(cf: &ConflictFile) -> bool {
    cf.segments.iter().any(|seg| {
        matches!(
            seg,
            hedgehog_core::ConflictSegment::Conflict(h)
                if h.choice != hedgehog_core::ConflictChoice::Unresolved
        )
    })
}

/// Reconciles a previously saved conflict draft with the live file read from disk when reopening
/// a conflict file, returning `(chosen_conflict, disk_changed_while_preserving_draft)`.
/// Never silently discards unsaved conflict resolutions when an external edit modified the file
/// on disk (or removed its conflict markers).
fn reconcile_reopened_conflict_draft(
    saved_draft: Option<ConflictFile>,
    fresh_res: hedgehog_core::Result<ConflictFile>,
) -> hedgehog_core::Result<(ConflictFile, bool)> {
    match (saved_draft, fresh_res) {
        (Some(draft), Ok(fresh)) => {
            if draft.original_content() == fresh.original_content() {
                Ok((draft, false))
            } else if conflict_has_unsaved_edits(&draft) {
                Ok((draft, true))
            } else {
                Ok((fresh, false))
            }
        }
        (Some(draft), Err(_)) if conflict_has_unsaved_edits(&draft) => Ok((draft, true)),
        (_, fresh_res) => fresh_res.map(|cf| (cf, false)),
    }
}

/// Prunes clean/unmodified conflict state when a background refresh reports no active conflicts,
/// returning `true` if `active_conflict` was cleared. Preserves all unsaved conflict drafts.
fn prune_clean_conflict_state(
    is_clean: bool,
    has_conflicts: bool,
    active_conflict: &mut Option<ConflictFile>,
    conflict_drafts: &mut std::collections::HashMap<String, ConflictFile>,
) -> bool {
    if !is_clean || has_conflicts {
        return false;
    }
    conflict_drafts.retain(|_, cf| conflict_has_unsaved_edits(cf));
    if active_conflict
        .as_ref()
        .is_some_and(|cf| !conflict_has_unsaved_edits(cf))
    {
        *active_conflict = None;
        true
    } else {
        false
    }
}

struct ApplyRefreshOutcome {
    old_commits: Option<hedgehog_core::PagedCommitHistory>,
    reload_selected_diff: bool,
}

fn build_push_tag_entries(refs: &[GitRef]) -> Arc<[PushTagEntry]> {
    refs.iter()
        .filter(|r| r.kind == hedgehog_core::RefKind::Tag)
        .map(|r| {
            PushTagEntry::new(
                r.full_name.clone(),
                r.canonical_name().to_string(),
                r.target_ref_oid().to_string(),
            )
        })
        .collect()
}

#[derive(Clone)]
pub struct TerminalTab {
    pub id: String,
    pub title: String,
    pub cwd: PathBuf,
    pub spawn_gen: u64,
    pub session: Option<Arc<TerminalSession>>,
    pub pending_commands: Vec<String>,
}

impl TerminalTab {
    pub fn is_starting(&self) -> bool {
        self.session.is_none()
    }

    pub fn has_exited(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.has_exited())
    }
}

/// Send-safe repository snapshot loaded on a background thread so opening a repo
/// never blocks the UI thread or freezes loading animations.
pub struct LoadedRepoData {
    engine: GitEngine,
    summary: RepoSummary,
    refs: Vec<GitRef>,
    cached_push_tags: Arc<[PushTagEntry]>,
    remotes: Vec<RemoteInfo>,
    commits: hedgehog_core::PagedCommitHistory,
    status: WorkingTreeStatus,
    stashes: Vec<StashEntry>,
    submodules: Vec<SubmoduleInfo>,
    worktrees: Vec<WorktreeInfo>,
    lfs_files: Vec<LfsFileInfo>,
    hooks: Vec<HookInfo>,
    watcher: Option<RepoWatcher>,
    sign_commit: bool,
    terminals: Vec<TerminalTab>,
    selected_commit_idx: Option<usize>,
    commit_preview: CommitPreview,
    workspace_view: WorkspaceView,
}

/// Send-safe snapshot produced by background parallel refresh queries.
pub struct RefreshSnapshot {
    repo_path: PathBuf,
    summary: Option<RepoSummary>,
    refs: Option<Vec<GitRef>>,
    cached_push_tags: Option<Arc<[PushTagEntry]>>,
    remotes: Option<Vec<RemoteInfo>>,
    commits: Option<hedgehog_core::PagedCommitHistory>,
    history_fingerprint: Option<u64>,
    status: WorkingTreeStatus,
    stashes: Option<Vec<StashEntry>>,
    submodules: Option<Vec<SubmoduleInfo>>,
    worktrees: Option<Vec<WorktreeInfo>>,
    lfs_files: Option<Vec<LfsFileInfo>>,
    hooks: Option<Vec<HookInfo>>,
    selected_idx: Option<usize>,
    commit_preview: Option<CommitPreview>,
}

impl OpenRepoTab {
    pub fn load_data_blocking(engine: GitEngine) -> anyhow::Result<LoadedRepoData> {
        // Execute independent native git queries concurrently to slash repo open latency.
        // Combine status + HEAD/branch/ahead/behind in one `status --porcelain=v2 --branch` spawn
        // while reading config in parallel, and pass `list_refs()` into commit graph loading.
        let (cfg_snap, wt_head, refs, remotes, commits, stashes, submodules, worktrees, lfs_files, hooks) =
            std::thread::scope(|s| {
                let eng = &engine;
                let t_cfg = s.spawn(|| eng.read_repo_config());
                let t_wt_head = s.spawn(|| eng.working_tree_status_with_head());
                let t_remotes = s.spawn(|| eng.list_remotes().unwrap_or_default());
                let t_stashes = s.spawn(|| eng.list_stashes().unwrap_or_default());
                let t_submodules = s.spawn(|| eng.list_submodules().unwrap_or_default());
                let t_worktrees = s.spawn(|| eng.list_worktrees().unwrap_or_default());
                let t_lfs = s.spawn(|| eng.list_lfs_files().unwrap_or_default());
                let t_hooks = s.spawn(|| eng.list_hooks().unwrap_or_default());

                let refs = eng.list_refs().unwrap_or_default();
                let commits_raw = eng
                    .load_commit_page_with_refs(COMMIT_PAGE_SIZE, 0, None, Some(&refs))
                    .unwrap_or_default();
                let commits = hedgehog_core::PagedCommitHistory::from_page(commits_raw);

                (
                    t_cfg.join().unwrap(),
                    t_wt_head.join().unwrap(),
                    refs,
                    t_remotes.join().unwrap(),
                    commits,
                    t_stashes.join().unwrap(),
                    t_submodules.join().unwrap(),
                    t_worktrees.join().unwrap(),
                    t_lfs.join().unwrap(),
                    t_hooks.join().unwrap(),
                )
            });
        let wt_head = wt_head?;
        let summary = engine.build_summary(&wt_head, cfg_snap, Some(&refs));
        let status = wt_head.status;
        let watcher = RepoWatcher::watch_repo(
            &engine.repo_path,
            Some(engine.git_dir()),
            Some(engine.git_common_dir()),
        )
        .ok();
        let sign_commit = summary.signing_enabled;

        // Defer spawning the embedded shell PTY until the user opens the Terminal panel
        // (saves ~400ms startup latency and ~25MB RAM per tab).
        let terminals = Vec::new();

        let (selected_commit_idx, commit_preview) = if let Some(first) = commits.first() {
            let diffs = CommitPreview::load(&engine, &first.oid);
            (Some(0), diffs)
        } else {
            (None, CommitPreview::default())
        };

        let workspace_view = if commits.is_empty() && status.total_changes() > 0 {
            WorkspaceView::FileStatus
        } else {
            WorkspaceView::History
        };

        let cached_push_tags = build_push_tag_entries(&refs);

        Ok(LoadedRepoData {
            engine,
            summary,
            refs,
            cached_push_tags,
            remotes,
            commits,
            status,
            stashes,
            submodules,
            worktrees,
            lfs_files,
            hooks,
            watcher,
            sign_commit,
            terminals,
            selected_commit_idx,
            commit_preview,
            workspace_view,
        })
    }

    pub fn from_loaded(data: LoadedRepoData) -> Self {
        let cached_max_lanes = data.commits.max_lanes().clamp(2, 10);
        let mut verified_signed_oids = std::collections::HashSet::new();
        if data.commit_preview.is_signed
            && let Some(idx) = data.selected_commit_idx
            && let Some(commit) = data.commits.get_commit(idx)
        {
            verified_signed_oids.insert(commit.oid.clone());
        }
        let history_fingerprint =
            refs_history_fingerprint(Some(&data.summary), Some(&data.refs), Some(&data.stashes));
        Self {
            engine: data.engine,
            summary: data.summary,
            refs: data.refs,
            cached_push_tags: data.cached_push_tags,
            remotes: data.remotes,
            commits: data.commits,
            verified_signed_oids,
            history_fingerprint,
            cached_max_lanes,
            commit_limit: COMMIT_PAGE_SIZE,
            history_query: String::new(),
            applied_history_query: String::new(),
            history_anchor_rev: None,
            loading_history: false,
            pending_search_request: None,
            history_request: uuid::Uuid::nil(),
            refresh_request: uuid::Uuid::nil(),
            status_request: uuid::Uuid::nil(),
            status: data.status,
            stashes: data.stashes,
            submodules: data.submodules,
            worktrees: data.worktrees,
            lfs_files: data.lfs_files,
            hooks: data.hooks,
            undo: UndoManager::new(),
            watcher: data.watcher,
            workspace_view: data.workspace_view,
            selected_commit_idx: data.selected_commit_idx,
            selected_commit_file_idx: 0,
            commit_preview: data.commit_preview,
            is_loading_diff: false,
            diff_mode: DiffViewMode::Inline,
            active_file_diff: None,
            active_diff_index: Default::default(),
            working_diff_scroll_handle: UniformListScrollHandle::new(),
            history_diff_scroll_handle: UniformListScrollHandle::new(),
            active_diff_staged: false,
            active_diff_untracked: false,
            drafts: Default::default(),
            saving_editor_paths: std::collections::HashSet::new(),
            active_blame: Vec::new(),
            active_blame_widest: None,
            loading_blame: false,
            loading_file: false,
            file_request: uuid::Uuid::nil(),
            editor_load_request: uuid::Uuid::nil(),
            blame_request: uuid::Uuid::nil(),
            diff_request: uuid::Uuid::nil(),
            active_conflict: None,
            conflict_drafts: std::collections::HashMap::new(),
            saving_conflict_paths: std::collections::HashSet::new(),
            conflict_request: uuid::Uuid::nil(),
            conflict_output_lines: Arc::new(Vec::new()),
            conflict_output_widest: None,
            conflict_output_scroll_handle: UniformListScrollHandle::new(),
            rebase_onto: String::new(),
            rebase_branch: None,
            rebase_head_oid: String::new(),
            rebase_items: Vec::new(),
            rebase_request: uuid::Uuid::nil(),
            sidebar_scroll_handle: UniformListScrollHandle::new(),
            sidebar_rows: Arc::from([]),
            sidebar_counts: SidebarCounts::default(),
            terminals: data.terminals,
            active_terminal_idx: 0,
            terminal_scroll_handle: UniformListScrollHandle::new(),
            last_terminal_version: 0,
            last_terminal_size: Arc::new(AtomicU32::new(0)),
            amend_commit: false,
            amend_target: None,
            sign_commit: data.sign_commit,
            draft_commit_summary: String::new(),
            draft_commit_body: String::new(),
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    /// Runs all repository refresh git queries concurrently on a background thread so
    /// refreshing NEVER blocks the GPUI UI thread.
    /// When `skip_history_if_fp` matches the fresh ref/`HEAD` fingerprint, skips reloading
    /// all commits and rebuilding the commit graph (keeping working-tree auto-refreshes fast).
    pub fn load_refresh_snapshot_blocking(
        engine: GitEngine,
        commit_limit: usize,
        search_query: Option<String>,
        target_oid: Option<String>,
        cached: Option<(String, CommitPreview)>,
        skip_history_if_fp: Option<u64>,
    ) -> hedgehog_core::Result<RefreshSnapshot> {
        let q = search_query.as_deref();
        let (cfg_snap, wt_head, refs, remotes, stashes, submodules, worktrees, lfs_files, hooks) =
            std::thread::scope(|s| {
                let eng = &engine;
                let t_cfg = s.spawn(|| eng.read_repo_config());
                let t_wt_head = s.spawn(|| eng.working_tree_status_with_head());
                let t_refs = s.spawn(|| eng.list_refs().ok());
                let t_remotes = s.spawn(|| eng.list_remotes().ok());
                let t_stashes = s.spawn(|| eng.list_stashes().ok());
                let t_submodules = s.spawn(|| eng.list_submodules().ok());
                let t_worktrees = s.spawn(|| eng.list_worktrees().ok());
                let t_lfs = s.spawn(|| eng.list_lfs_files().ok());
                let t_hooks = s.spawn(|| eng.list_hooks().ok());

                (
                    t_cfg.join().unwrap_or_default(),
                    t_wt_head.join().expect("status worker"),
                    t_refs.join().ok().flatten(),
                    t_remotes.join().ok().flatten(),
                    t_stashes.join().ok().flatten(),
                    t_submodules.join().ok().flatten(),
                    t_worktrees.join().ok().flatten(),
                    t_lfs.join().ok().flatten(),
                    t_hooks.join().ok().flatten(),
                )
            });

        let wt_head = wt_head?;
        let summary = Some(engine.build_summary(&wt_head, cfg_snap, refs.as_deref()));
        let status = wt_head.status;

        let history_fingerprint =
            refs_history_fingerprint(summary.as_ref(), refs.as_deref(), stashes.as_deref());
        let skip_history = skip_history_if_fp.is_some() && skip_history_if_fp == history_fingerprint;

        // Precompute Push Tag entries in parallel with commit history loading whenever refs/stashes changed.
        let (cached_push_tags, commits) = if skip_history {
            (None, None)
        } else {
            let refs_slice = refs.as_deref();
            std::thread::scope(|s| {
                let t_tags = s.spawn(|| refs_slice.map(build_push_tag_entries));
                let commits = engine
                    .load_commit_page_with_refs(commit_limit, 0, q, refs_slice)
                    .ok()
                    .map(hedgehog_core::PagedCommitHistory::from_page);
                (t_tags.join().ok().flatten(), commits)
            })
        };

        let selected_idx = commits.as_ref().and_then(|list| {
            if let Some(ref oid) = target_oid
                && let Some(pos) = list.position_by_oid(oid)
            {
                return Some(pos);
            }
            if list.is_empty() { None } else { Some(0) }
        });

        let commit_preview = commits
            .as_ref()
            .and_then(|list| selected_idx.and_then(|i| list.get_commit(i)))
            .map(|c| match cached {
                Some((oid, preview)) if oid == c.oid && preview.oid.as_deref() == Some(c.oid.as_str()) => {
                    preview
                }
                _ => CommitPreview::load(&engine, &c.oid),
            });

        Ok(RefreshSnapshot {
            repo_path: engine.repo_path,
            summary,
            refs,
            cached_push_tags,
            remotes,
            commits,
            history_fingerprint,
            status,
            stashes,
            submodules,
            worktrees,
            lfs_files,
            hooks,
            selected_idx,
            commit_preview,
        })
    }

    pub fn recompute_max_lanes(&mut self) {
        self.cached_max_lanes = self.commits.max_lanes().clamp(2, 10);
    }

    pub fn is_commit_signed(&self, commit: &CommitNode) -> bool {
        commit.is_signed || self.verified_signed_oids.contains(&commit.oid)
    }

    fn is_search_debounce_active(&self) -> bool {
        self.pending_search_request == Some(self.history_request)
    }

    pub fn unsaved_editor_count(&self, cx: &App) -> usize {
        let dirty_drafts = self
            .drafts
            .iter()
            .filter(|(path, draft)| draft.is_dirty(cx) || self.saving_editor_paths.contains(*path))
            .count();
        let mut dirty_conflicts: std::collections::HashSet<&str> = self
            .conflict_drafts
            .iter()
            .filter(|(p, cf)| conflict_has_unsaved_edits(cf) || self.saving_conflict_paths.contains(*p))
            .map(|(p, _)| p.as_str())
            .collect();
        for p in &self.saving_conflict_paths {
            dirty_conflicts.insert(p.as_str());
        }
        if let Some(cf) = self
            .active_conflict
            .as_ref()
            .filter(|cf| conflict_has_unsaved_edits(cf))
        {
            dirty_conflicts.insert(cf.path.as_str());
        }
        dirty_drafts + dirty_conflicts.len()
    }

    pub fn is_saving_active_conflict(&self) -> bool {
        self.active_conflict
            .as_ref()
            .is_some_and(|cf| self.saving_conflict_paths.contains(&cf.path))
    }

    pub fn is_path_dirty_draft(&self, path: &str, cx: &App) -> bool {
        self.saving_editor_paths.contains(path) || self.drafts.get(path).is_some_and(|d| d.is_dirty(cx))
    }

    /// Returns dirty/saving editor draft paths that are no longer listed in `git status`
    /// (e.g. externally committed/reverted while the user had another file selected), ensuring
    /// unsaved drafts are always reachable from File Status and never become "ghost" blockers.
    pub fn orphaned_dirty_draft_paths(&self, cx: &App) -> Vec<String> {
        let mut out: Vec<String> = self
            .drafts
            .iter()
            .filter(|(path, draft)| draft.is_dirty(cx) || self.saving_editor_paths.contains(*path))
            .filter(|(path, _)| {
                !self.status.unstaged.iter().any(|f| &f.path == *path)
                    && !self.status.staged.iter().any(|f| &f.path == *path)
            })
            .map(|(path, _)| path.clone())
            .collect();
        out.sort();
        out
    }

    /// Returns dirty/saving 3-way merge-conflict draft paths that are no longer listed in
    /// `status.conflicted` (e.g. after rebase/merge completion, abort, or external resolution),
    /// keeping preserved conflict resolutions reachable from File Status.
    pub fn orphaned_dirty_conflict_paths(&self) -> Vec<String> {
        let mut paths = std::collections::BTreeSet::new();
        for (path, cf) in &self.conflict_drafts {
            if conflict_has_unsaved_edits(cf) || self.saving_conflict_paths.contains(path) {
                paths.insert(path.clone());
            }
        }
        if let Some(cf) = self.active_conflict.as_ref()
            && (conflict_has_unsaved_edits(cf) || self.saving_conflict_paths.contains(&cf.path))
        {
            paths.insert(cf.path.clone());
        }
        paths
            .into_iter()
            .filter(|path| !self.status.conflicted.iter().any(|f| &f.path == path))
            .collect()
    }

    pub fn set_active_file_diff(&mut self, diff: Option<FileDiff>) {
        self.active_diff_index = diff
            .as_ref()
            .map(|d| crate::views::diff_viewer::index_diff_hunks(&d.hunks))
            .unwrap_or_default();
        self.active_file_diff = diff;
        self.working_diff_scroll_handle
            .scroll_to_item(0, ScrollStrategy::Top);
    }

    pub fn set_active_blame(&mut self, lines: Vec<BlameLine>) {
        self.active_blame_widest = lines
            .iter()
            .enumerate()
            .max_by_key(|(_, b)| b.content.len())
            .map(|(i, _)| i);
        self.active_blame = lines;
    }

    pub fn invalidate_blame(&mut self) {
        self.blame_request = uuid::Uuid::new_v4();
        self.loading_blame = false;
        self.active_blame.clear();
        self.active_blame_widest = None;
    }

    /// Rebuilds the flat index-only sidebar row model without cloning any `GitRef`/`String` data.
    pub fn rebuild_sidebar_rows(&mut self, sec: &SidebarSections) {
        use hedgehog_core::RefKind;
        let mut counts = SidebarCounts::default();
        let mut local_indices = Vec::new();
        let mut tag_indices = Vec::new();
        let mut remote_branch_indices = Vec::new();
        for (i, r) in self.refs.iter().enumerate() {
            match r.kind {
                RefKind::LocalBranch => {
                    counts.local_branches += 1;
                    if sec.branches {
                        local_indices.push(i);
                    }
                }
                RefKind::Tag => {
                    counts.tags += 1;
                    if sec.tags {
                        tag_indices.push(i);
                    }
                }
                RefKind::RemoteBranch => {
                    counts.remote_branches += 1;
                    if sec.remotes {
                        remote_branch_indices.push(i);
                    }
                }
                _ => {}
            }
        }
        counts.stashes = self.stashes.len();
        counts.worktrees = self.worktrees.len();
        counts.submodules = self.submodules.len();
        counts.enabled_hooks = self.hooks.iter().filter(|h| h.enabled).count();
        counts.lfs_hooks = self.lfs_files.len() + counts.enabled_hooks;

        let mut rows = Vec::with_capacity(
            16 + local_indices.len()
                + tag_indices.len()
                + remote_branch_indices.len()
                + self.remotes.len()
                + self.stashes.len(),
        );

        rows.push(SidebarRow::SectionHeader(SidebarSectionKind::Branches));
        if sec.branches {
            rows.extend(local_indices.into_iter().map(SidebarRow::LocalBranch));
        }

        rows.push(SidebarRow::SectionHeader(SidebarSectionKind::Tags));
        if sec.tags {
            rows.extend(tag_indices.into_iter().map(SidebarRow::Tag));
        }

        rows.push(SidebarRow::SectionHeader(SidebarSectionKind::Remotes));
        if sec.remotes {
            rows.push(SidebarRow::AddRemoteButton);
            let mut groups: Vec<(Option<usize>, &str, usize, Vec<usize>)> = self
                .remotes
                .iter()
                .enumerate()
                .map(|(idx, r)| (Some(idx), r.name.as_str(), 0, Vec::new()))
                .collect();
            for br_idx in remote_branch_indices {
                let remote_name = self.refs[br_idx]
                    .name
                    .split_once('/')
                    .map(|(r, _)| r)
                    .unwrap_or("origin");
                if let Some(g) = groups.iter_mut().find(|g| g.1 == remote_name) {
                    g.3.push(br_idx);
                } else {
                    groups.push((None, remote_name, br_idx, vec![br_idx]));
                }
            }
            for (remote_idx, _, fallback_branch_ref_idx, branches) in groups {
                rows.push(SidebarRow::RemoteHeader {
                    remote_idx,
                    fallback_branch_ref_idx,
                });
                rows.extend(branches.into_iter().map(SidebarRow::RemoteBranch));
            }
        }

        rows.push(SidebarRow::SectionHeader(SidebarSectionKind::Stashes));
        if sec.stashes {
            rows.extend((0..self.stashes.len()).map(SidebarRow::Stash));
        }

        rows.push(SidebarRow::SectionHeader(SidebarSectionKind::Worktrees));
        if sec.worktrees {
            rows.push(SidebarRow::AddWorktreeButton);
            rows.extend((0..self.worktrees.len()).map(SidebarRow::Worktree));
        }

        rows.push(SidebarRow::SectionHeader(SidebarSectionKind::Submodules));
        if sec.submodules {
            rows.push(SidebarRow::SubmoduleUpdateButton);
            rows.extend((0..self.submodules.len()).map(SidebarRow::Submodule));
        }

        rows.push(SidebarRow::SectionHeader(SidebarSectionKind::LfsHooks));
        if sec.lfs_hooks {
            rows.push(SidebarRow::LfsStatusRow);
            rows.extend((0..self.lfs_files.len()).map(SidebarRow::LfsFile));
            rows.push(SidebarRow::HooksHeaderRow);
            rows.extend((0..self.hooks.len()).map(SidebarRow::Hook));
        }

        self.sidebar_counts = counts;
        self.sidebar_rows = rows.into();
    }

    pub fn rebuild_conflict_preview(&mut self) {
        let lines: Vec<String> = self
            .active_conflict
            .as_ref()
            .map(|cf| cf.render_output().lines().map(str::to_string).collect())
            .unwrap_or_default();
        self.conflict_output_widest = lines
            .iter()
            .enumerate()
            .max_by_key(|(_, line)| crate::views::diff_viewer::display_width_cols(line))
            .map(|(i, _)| i);
        self.conflict_output_lines = Arc::new(lines);
    }

    pub fn clear_conflict_preview(&mut self) {
        self.conflict_output_lines = Arc::new(Vec::new());
        self.conflict_output_widest = None;
        self.conflict_output_scroll_handle
            .scroll_to_item(0, ScrollStrategy::Top);
    }

    /// Prunes clean/unmodified conflict editor state after a background refresh reports no active
    /// repository conflicts, while preserving any unsaved conflict resolution drafts so external
    /// filesystem/Git changes never silently discard in-progress manual conflict resolutions.
    fn prune_clean_conflicts_after_refresh(&mut self) {
        if prune_clean_conflict_state(
            self.summary.state == hedgehog_core::RepoState::Clean,
            self.status.has_conflicts(),
            &mut self.active_conflict,
            &mut self.conflict_drafts,
        ) {
            self.clear_conflict_preview();
            if self.workspace_view == WorkspaceView::MergeConflict {
                self.workspace_view = WorkspaceView::FileStatus;
            }
        }
    }

    /// Prunes clean/unmodified conflict state after an operation finishes cleanly (rebase
    /// completion/abort, merge/cherry-pick/revert abort, hard reset) while preserving any
    /// unsaved 3-way conflict drafts. Returns `true` if any unsaved conflict draft remains.
    fn finish_conflict_operation_preserving_unsaved(&mut self) -> bool {
        if prune_clean_conflict_state(true, false, &mut self.active_conflict, &mut self.conflict_drafts) {
            self.clear_conflict_preview();
        }
        self.active_conflict
            .as_ref()
            .is_some_and(conflict_has_unsaved_edits)
            || self.conflict_drafts.values().any(conflict_has_unsaved_edits)
    }

    fn apply_refresh_snapshot(
        &mut self,
        snap: RefreshSnapshot,
        preserve_diff_selection: bool,
        apply_status: bool,
    ) -> ApplyRefreshOutcome {
        if let Some(s) = snap.summary {
            // Sync the commit-signing checkbox whenever repository config actually changes
            // (e.g. via Settings -> Configure Commit Signing or external `git config`),
            // while preserving manual per-commit overrides during normal refreshes.
            if s.signing_enabled != self.summary.signing_enabled {
                self.sign_commit = s.signing_enabled;
            }
            self.summary = s;
        }
        if let Some(r) = snap.refs {
            self.refs = r;
        }
        if let Some(pt) = snap.cached_push_tags {
            self.cached_push_tags = pt;
        }
        if let Some(rm) = snap.remotes {
            self.remotes = rm;
        }
        if snap.history_fingerprint.is_some() {
            self.history_fingerprint = snap.history_fingerprint;
        }
        // Automatically disarm Amend if HEAD branch or commit OID moved externally or via checkout.
        if self.amend_commit
            && let Some((ref expected_branch, ref expected_oid)) = self.amend_target
            && (self.summary.head_branch.as_deref() != expected_branch.as_deref()
                || self.summary.head_oid.as_deref() != Some(expected_oid.as_str()))
        {
            self.amend_commit = false;
            self.amend_target = None;
        }

        if apply_status {
            self.status = snap.status;
        }
        if let Some(sh) = snap.stashes {
            self.stashes = sh;
        }
        if let Some(sm) = snap.submodules {
            self.submodules = sm;
        }
        if let Some(wt) = snap.worktrees {
            self.worktrees = wt;
        }
        if let Some(lfs) = snap.lfs_files {
            self.lfs_files = lfs;
        }
        if let Some(hk) = snap.hooks {
            self.hooks = hk;
        }
        self.prune_clean_conflicts_after_refresh();
        let mut old_commits = None;
        let mut reload_selected_diff = false;
        if let Some(c) = snap.commits {
            self.history_anchor_rev = None;
            if preserve_diff_selection {
                // Keep the user's newer commit click / in-flight diff load intact by relocating by OID.
                let selected_oid = self.selected_commit().map(|cur| cur.oid.clone());
                old_commits = Some(std::mem::replace(&mut self.commits, c));
                self.recompute_max_lanes();
                if let Some(ref oid) = selected_oid
                    && let Some(pos) = self.commits.position_by_oid(oid)
                {
                    self.selected_commit_idx = Some(pos);
                    if !self.is_loading_diff
                        && self.commit_preview.is_signed
                        && self.commit_preview.oid.as_deref() == Some(oid.as_str())
                    {
                        self.verified_signed_oids.insert(oid.clone());
                    }
                } else {
                    // Rotate `diff_request` so an in-flight diff for the missing OID cannot overwrite
                    // commit 0's diff or signature status.
                    self.diff_request = uuid::Uuid::new_v4();
                    self.selected_commit_idx = (!self.commits.is_empty()).then_some(0);
                    self.commit_preview = CommitPreview::default();
                    self.is_loading_diff = false;
                    reload_selected_diff = self.selected_commit_idx.is_some();
                }
            } else {
                old_commits = Some(std::mem::replace(&mut self.commits, c));
                self.recompute_max_lanes();
                self.diff_request = uuid::Uuid::new_v4();
                self.selected_commit_idx = snap.selected_idx;
                let preview = snap.commit_preview.unwrap_or_default();
                if let Some(idx) = self.selected_commit_idx
                    && let Some(commit) = self.commits.get_commit(idx)
                    && preview.oid.as_deref() == Some(commit.oid.as_str())
                {
                    if preview.is_signed {
                        self.verified_signed_oids.insert(commit.oid.clone());
                    }
                    self.commit_preview = preview;
                } else {
                    self.commit_preview = CommitPreview::default();
                    reload_selected_diff = self.selected_commit_idx.is_some();
                }
                if self.selected_commit_file_idx >= self.commit_preview.files.len() {
                    self.selected_commit_file_idx = 0;
                }
                self.is_loading_diff = false;
            }
        }
        ApplyRefreshOutcome {
            old_commits,
            reload_selected_diff,
        }
    }

    fn clear_file_selection(&mut self) {
        self.file_request = uuid::Uuid::new_v4();
        self.editor_load_request = uuid::Uuid::new_v4();
        self.loading_file = false;
        self.invalidate_blame();
        self.set_active_file_diff(None);
    }

    pub fn editor_input(&self) -> Option<&Entity<TextareaState>> {
        let diff = self.active_file_diff.as_ref().filter(|d| !d.is_binary)?;
        Some(&self.drafts.get(&diff.path)?.input)
    }

    /// Returns `(path, is_dirty, is_saving)` for the currently active code editor buffer.
    pub fn active_editor_status(&self, cx: &App) -> Option<(String, bool, bool)> {
        let diff = self.active_file_diff.as_ref().filter(|d| !d.is_binary)?;
        let draft = self.drafts.get(&diff.path)?;
        let is_dirty = draft.is_dirty(cx);
        let is_saving = self.saving_editor_paths.contains(&diff.path);
        Some((diff.path.clone(), is_dirty, is_saving))
    }

    fn retain_unsaved_drafts(&mut self, cx: &App) {
        let saving = &self.saving_editor_paths;
        self.drafts
            .retain(|path, draft| draft.is_dirty(cx) || saving.contains(path));
    }

    pub fn selected_commit(&self) -> Option<&Arc<CommitNode>> {
        self.selected_commit_idx
            .and_then(|idx| self.commits.get_commit(idx))
    }
}

#[derive(Clone, Default)]
pub struct CloudPatchPreviewState {
    pub patch_id: String,
    pub loading: bool,
    pub lines: Arc<[SharedString]>,
    pub total_lines: usize,
    pub truncated: bool,
}

pub struct GitHedgehogApp {
    pub runtime: Arc<tokio::runtime::Runtime>,
    pub local_store: LocalStore,
    pub workspaces: Vec<WorkspaceRecord>,
    pub cloud_patches: Vec<CloudPatchRecord>,
    pub cloud_patches_cursor: Option<PatchPageCursor>,
    pub cloud_patches_has_more: bool,
    pub loading_more_patches: bool,
    deleted_workspace_ids: std::collections::HashSet<String>,
    deleted_patch_ids: std::collections::HashSet<String>,
    pub expanded_patch_id: Option<String>,
    pub expanded_patch_preview: Option<CloudPatchPreviewState>,
    patch_preview_request: uuid::Uuid,

    pub palette: HedgehogPalette,
    pub language: crate::i18n::AppLanguage,
    pub active_main_tab: MainTab,
    pub sidebar_sections: SidebarSections,
    pub open_repos: Vec<OpenRepoTab>,
    pub active_repo_idx: usize,
    pub show_new_tab: bool,
    pub show_terminal: bool,
    pub allow_window_close: bool,
    pub modal: ModalKind,
    /// Stashed modal (e.g. `ModalKind::EditConflictHunk`) restored if the user cancels a
    /// close-confirmation dialog instead of discarding unsaved edits.
    pub suspended_modal: Option<ModalKind>,
    pub push_tag_scroll_handle: UniformListScrollHandle,
    pub push_tag_filter_query: String,
    pub push_tag_filtered_indices: Option<Arc<[usize]>>,
    pub stash_preview: Option<StashPreviewState>,
    pub command_palette_selected_idx: usize,
    pub commit_context_menu: Option<CommitContextMenu>,
    pub toast: Option<ToastMessage>,
    toast_seq: u64,
    pub is_busy: bool,
    pub busy_count: usize,
    pub busy_label: String,
    overlay_loading_seq: u64,
    overlay_loading_stack: Vec<(u64, String)>,
    refresh_in_flight: usize,
    pub show_startup_splash: bool,
    pub startup_status: String,
    pending_restore_before: Vec<PathBuf>,
    pending_restore_after: Vec<PathBuf>,
    pub status_spinner: Entity<crate::app_shell::ArcSpinnerView>,
    pub overlay_spinner: Entity<crate::app_shell::ArcSpinnerView>,
    pub diff_spinner: Entity<crate::app_shell::ArcSpinnerView>,
    pub splash_progress: Entity<crate::app_shell::SplashProgressView>,
    pub focus_handle: FocusHandle,

    // Shared GPUI Kit Input / Textarea states
    pub search_input: Entity<InputState>,
    pub displayed_search: String,
    pub commit_summary_input: Entity<InputState>,
    pub commit_body_input: Entity<TextareaState>,
    pub terminal_input: Entity<InputState>,
    pub modal_primary_input: Entity<InputState>,
    pub modal_secondary_input: Entity<InputState>,
    pub conflict_custom_input: Entity<TextareaState>,
    pub command_palette_input: Entity<InputState>,

    pub _subscriptions: Vec<Subscription>,
}

impl GitHedgehogApp {
    pub fn new(initial_repo_path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .expect("Failed to create Tokio runtime"),
        );

        let local_store = LocalStore::new();
        let startup_prefs = crate::i18n::StartupPreferences::load();
        let initial_lang = startup_prefs.language;
        let initial_dark = startup_prefs.dark_mode;
        let saved_repo_paths = startup_prefs.open_repo_paths;
        let saved_active_idx = startup_prefs.active_repo_idx;
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(
                initial_lang.t("Message, SHA or author:name", "커밋 메시지, SHA 또는 author:이름"),
            )
        });
        let commit_summary_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(initial_lang.t("Commit message summary...", "커밋 제목 요약..."))
        });
        let commit_body_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(initial_lang.t(
                    "Extended commit description (optional)...",
                    "상세 커밋 설명 (선택 사항)...",
                ))
                .rows(2)
        });
        let terminal_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(initial_lang.t(
                "Enter git or shell command and press Enter...",
                "git 또는 셸 명령어를 입력하고 Enter를 누르세요...",
            ))
        });
        let modal_primary_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://github.com/owner/repo.git"));
        let modal_secondary_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(initial_lang.t("Optional details...", "추가 정보 (선택 사항)..."))
        });
        let conflict_custom_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(initial_lang.t(
                    "Edit merged result for this conflict block...",
                    "이 충돌 구간에 적용할 최종 코드를 직접 편집하세요...",
                ))
                .rows(14)
        });
        let command_palette_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(initial_lang.t(
                "Type command (fetch, pull, push, branch, stash, terminal, theme)...",
                "명령어 입력 (fetch, pull, push, branch, stash, terminal, theme)...",
            ))
        });

        let mut subscriptions = Vec::new();

        subscriptions.push(cx.subscribe_in(
            &terminal_input,
            window,
            |this, state, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let cmd = state.read(cx).value().to_string();
                    if !cmd.trim().is_empty() {
                        this.send_terminal_command(&cmd, cx);
                        state.update(cx, |s, cx| s.set_value("", window, cx));
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &search_input,
            window,
            |this, state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Change) {
                    let query = state.read(cx).value().to_string();
                    if matches!(event, InputEvent::Change) && query == this.displayed_search {
                        return;
                    }
                    this.displayed_search.clone_from(&query);
                    this.request_history(query, false, matches!(event, InputEvent::Change), cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &modal_primary_input,
            window,
            |this, _state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if matches!(this.modal, ModalKind::PushTag { .. }) {
                        this.sync_push_tag_filter(cx);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.submit_active_modal(window, cx);
                }
                _ => {}
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &modal_secondary_input,
            window,
            |this, _state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.submit_active_modal(window, cx);
                }
                _ => {}
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &command_palette_input,
            window,
            |this, _state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.command_palette_selected_idx = 0;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.execute_top_command_palette_item(window, cx);
                }
                _ => {}
            },
        ));

        // Window-wide keystroke observer so global shortcuts (Esc, Ctrl/Cmd+K, Ctrl/Cmd+`,
        // Ctrl/Cmd+Enter, Ctrl/Cmd+Z/Y, Command Palette Up/Down) fire even when focus is unset.
        subscriptions.push(cx.observe_keystrokes(|this, ev: &KeystrokeEvent, window, cx| {
            this.handle_global_keystroke(ev, window, cx);
        }));

        let initial_startup_status = initial_lang
            .t("Loading workspace...", "작업 공간을 불러오는 중...")
            .to_string();

        // Two-phase startup restoration:
        // Phase 1 loads ONLY the active tab (CLI argument if provided, else the saved active tab,
        // else CWD) and dismisses the startup splash immediately so inactive tabs never delay
        // first paint or interaction.
        // Phase 2 loads remaining inactive tabs in the background, inserting them in their saved
        // order without stealing focus or dropping them if the user exits early.
        let rt_cwd = Arc::clone(&runtime);
        cx.spawn_in(window, async move |this, cx| {
            let had_saved_state = saved_repo_paths.is_some();
            let rt_phase1 = Arc::clone(&rt_cwd);
            let restored = rt_phase1
                .spawn_blocking(move || {
                    restore_primary_tab(saved_repo_paths, saved_active_idx, initial_repo_path)
                })
                .await;

            let deferred_plan = this.update_in(cx, |app, window, cx| {
                app.show_startup_splash = false;
                let result = match restored {
                    Ok(Ok(data)) => data,
                    Ok(Err(HedgehogError::GitNotFound)) => {
                        app.notify_toast(ToastKind::Error, app.language.t(
                            "Git is unavailable. Install Git, add it to PATH, and restart GitHedgehog.",
                            "Git을 실행할 수 없습니다. Git 설치와 PATH 설정을 확인한 뒤 앱을 다시 시작하세요.",
                        ), cx);
                        return None;
                    }
                    Ok(Err(e)) => {
                        app.notify_toast(ToastKind::Error, e.to_string(), cx);
                        return None;
                    }
                    Err(e) => {
                        app.notify_toast(ToastKind::Error, e.to_string(), cx);
                        return None;
                    }
                };
                let user_already_opened_tab = !app.open_repos.is_empty();
                let mut primary_root = None;
                if let Some(data) = result.primary {
                    let root = data.engine.repo_path.clone();
                    primary_root = Some(root.clone());
                    if !app.open_repos.iter().any(|r| r.engine.repo_path == root) {
                        app.add_loaded_tab(data);
                    }
                }
                if let Some(ref cli_root) = result.cli_focus_root
                    && let Some(idx) = app.open_repos.iter().position(|r| &r.engine.repo_path == cli_root)
                {
                    app.active_repo_idx = idx;
                    app.show_new_tab = false;
                    app.active_main_tab = MainTab::Repository;
                    app.restore_active_tab_inputs(window, cx);
                } else if !app.open_repos.is_empty() && !user_already_opened_tab {
                    app.active_repo_idx = app
                        .open_repos
                        .iter()
                        .position(|r| Some(&r.engine.repo_path) == primary_root.as_ref())
                        .unwrap_or(0);
                    app.restore_active_tab_inputs(window, cx);
                } else if app.open_repos.is_empty() {
                    app.active_repo_idx = 0;
                }
                if let Some(non_git) = result.cli_non_git_dir {
                    if is_unsafe_init_directory(&non_git) {
                        app.notify_toast(
                            ToastKind::Error,
                            app.language.t(
                                "Cannot open or initialize your home directory or filesystem root as a Git repository.",
                                "홈 디렉터리나 루트 디렉터리는 Git 저장소로 열거나 초기화할 수 없습니다.",
                            ),
                            cx,
                        );
                    } else {
                        app.modal = ModalKind::DropNonGitFolder(non_git);
                    }
                }
                let had_primary_failure = result.failure.is_some();
                if let Some(err) = result.failure {
                    app.notify_toast(ToastKind::Error, format!("Repository restore failed: {err}"), cx);
                }
                if let Some(cli_err) = result.cli_error {
                    app.notify_toast(ToastKind::Error, cli_err, cx);
                }

                let has_deferred =
                    !result.deferred_before.is_empty() || !result.deferred_after.is_empty();
                if has_deferred {
                    app.pending_restore_before = result.deferred_before.clone();
                    app.pending_restore_after = result.deferred_after.clone();
                    cx.notify();
                    Some((
                        result.deferred_before,
                        result.deferred_after,
                        primary_root,
                        had_primary_failure,
                        result.cli_focus_root.is_some(),
                    ))
                } else {
                    // A missing Git installation or temporary drive failure must not erase saved tabs.
                    if !had_primary_failure && (!had_saved_state || result.cli_focus_root.is_some()) {
                        app.save_open_repos();
                    }
                    cx.notify();
                    None
                }
            });

            let Ok(Some((
                deferred_before,
                deferred_after,
                primary_root,
                had_primary_failure,
                cli_focused,
            ))) = deferred_plan
            else {
                return;
            };

            let mut before_insert_pos = 0usize;
            let mut deferred_failure: Option<String> = None;
            let work: Vec<(bool, Vec<PathBuf>)> = deferred_before
                .chunks(2)
                .map(|c| (true, c.to_vec()))
                .chain(deferred_after.chunks(2).map(|c| (false, c.to_vec())))
                .collect();

            for (is_before, batch) in work {
                let skip_root = primary_root.clone();
                let batch_for_run = batch.clone();
                let batch_res = rt_cwd
                    .spawn_blocking(move || {
                        load_deferred_tab_batch(&batch_for_run, skip_root.as_deref(), had_saved_state)
                    })
                    .await;
                let Ok((loaded_batch, batch_err)) = batch_res else {
                    continue;
                };
                if let Some(err) = batch_err {
                    deferred_failure.get_or_insert(err);
                }
                let updated = this.update_in(cx, |app, window, cx| {
                    let pending = if is_before {
                        &mut app.pending_restore_before
                    } else {
                        &mut app.pending_restore_after
                    };
                    pending.retain(|p| !batch.contains(p));

                    let was_empty = app.open_repos.is_empty();
                    for data in loaded_batch {
                        let root = data.engine.repo_path.clone();
                        if app.open_repos.iter().any(|r| r.engine.repo_path == root) {
                            continue;
                        }
                        let mut tab = OpenRepoTab::from_loaded(data);
                        tab.rebuild_sidebar_rows(&app.sidebar_sections);
                        if is_before {
                            let pos = before_insert_pos.min(app.open_repos.len());
                            app.open_repos.insert(pos, tab);
                            before_insert_pos = pos + 1;
                            if !was_empty && pos <= app.active_repo_idx {
                                app.active_repo_idx += 1;
                            }
                        } else {
                            app.open_repos.push(tab);
                        }
                    }
                    if was_empty && !app.open_repos.is_empty() && !app.show_new_tab {
                        app.active_repo_idx = 0;
                        app.restore_active_tab_inputs(window, cx);
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }

            let _ = this.update_in(cx, |app, _window, cx| {
                app.pending_restore_before.clear();
                app.pending_restore_after.clear();
                if let Some(err) = deferred_failure {
                    if !had_primary_failure {
                        app.notify_toast(
                            ToastKind::Error,
                            format!("Repository restore failed: {err}"),
                            cx,
                        );
                    }
                } else if !had_primary_failure && (!had_saved_state || cli_focused) {
                    app.save_open_repos();
                }
                cx.notify();
            });
        })
        .detach();

        // Responsive terminal output poll (100ms while terminal is visible) paired with a
        // low-frequency ~900ms filesystem watcher poll. Zero extra idle wakeups when terminal is hidden.
        cx.spawn(async move |this, cx| {
            let mut watcher_ticks: u8 = 0;
            loop {
                let fast_terminal_poll = this
                    .update(cx, |app, _| {
                        app.show_terminal
                            && app.active_main_tab == MainTab::Repository
                            && app.active_repo().is_some_and(|r| !r.terminals.is_empty())
                    })
                    .unwrap_or(false);
                let sleep_ms = if fast_terminal_poll { 100 } else { 900 };
                cx.background_executor()
                    .timer(Duration::from_millis(sleep_ms))
                    .await;
                watcher_ticks = if fast_terminal_poll {
                    watcher_ticks.saturating_add(1)
                } else {
                    9
                };
                let check_watcher = watcher_ticks >= 9;
                if check_watcher {
                    watcher_ticks = 0;
                }
                let keep_going = this.update(cx, |app, cx| {
                    // Only re-render and auto-scroll terminal when PTY output actually changed.
                    if app.show_terminal
                        && app.active_main_tab == MainTab::Repository
                        && let Some(repo) = app.active_repo_mut()
                        && let Some(term) = repo
                            .terminals
                            .get(repo.active_terminal_idx)
                            .and_then(|t| t.session.as_ref())
                    {
                        let ver = term.output_version();
                        if ver != repo.last_terminal_version {
                            repo.last_terminal_version = ver;
                            let len = term.line_count();
                            if len > 0 {
                                repo.terminal_scroll_handle
                                    .scroll_to_item(len - 1, ScrollStrategy::Bottom);
                            }
                            cx.notify();
                        }
                    }
                    if !check_watcher
                        || app.refresh_in_flight > 0
                        || app.is_busy
                        || app.current_overlay_loading().is_some()
                        || app.show_startup_splash
                        || app.active_repo().is_some_and(|r| r.loading_history)
                    {
                        return;
                    }
                    let changed = app
                        .active_repo()
                        .and_then(|r| r.watcher.as_ref())
                        .is_some_and(|w| w.poll_changed());
                    if changed {
                        app.refresh_active_repo_inner(false, None, false, false, cx);
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Load locally saved Workspaces and Saved Patches metadata off the UI thread.
        let rt_boot = Arc::clone(&runtime);
        let store_boot = local_store.clone();
        cx.spawn(async move |this, cx| {
            let loaded = rt_boot
                .spawn_blocking(move || {
                    let ws_res = store_boot.load_workspaces();
                    let patches_res = store_boot.list_patches_after(None, 50);
                    (ws_res, patches_res)
                })
                .await;

            if let Ok((ws_res, patches_res)) = loaded {
                let _ = this.update(cx, |app, cx| {
                    let mut load_err: Option<String> = None;
                    // Merge boot-loaded records by ID rather than discarding them if the user
                    // already saved/deleted an entry before boot I/O finished.
                    match ws_res {
                        Ok(ws) => {
                            let existing_ids: std::collections::HashSet<String> =
                                app.workspaces.iter().map(|w| w.id.clone()).collect();
                            for item in ws {
                                if !existing_ids.contains(&item.id)
                                    && !app.deleted_workspace_ids.contains(&item.id)
                                {
                                    app.workspaces.push(item);
                                }
                            }
                            app.workspaces.sort_by(|a, b| {
                                b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id))
                            });
                        }
                        Err(e) => load_err = Some(e.to_string()),
                    }
                    match patches_res {
                        Ok((patches, has_more_patches)) => {
                            let boot_cursor = patches.last().map(PatchPageCursor::from_record);
                            let existing_ids: std::collections::HashSet<String> =
                                app.cloud_patches.iter().map(|p| p.id.clone()).collect();
                            for patch in patches {
                                if !existing_ids.contains(&patch.id)
                                    && !app.deleted_patch_ids.contains(&patch.id)
                                {
                                    app.cloud_patches.push(patch);
                                }
                            }
                            app.cloud_patches.sort_by(|a, b| {
                                b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id))
                            });
                            if app.cloud_patches_cursor.is_none() {
                                app.cloud_patches_cursor = boot_cursor;
                            }
                            app.cloud_patches_has_more = has_more_patches;
                            app.loading_more_patches = false;
                        }
                        Err(e) => {
                            if load_err.is_none() {
                                load_err = Some(e.to_string());
                            }
                        }
                    }
                    if let Some(err) = load_err {
                        app.notify_toast(
                            ToastKind::Error,
                            format!(
                                "{}: {err}",
                                app.language.t(
                                    "Failed to load local workspaces/patches",
                                    "로컬 워크스페이스/패치 불러오기 실패"
                                )
                            ),
                            cx,
                        );
                    }
                    cx.notify();
                });
            }
        })
        .detach();

        if initial_dark {
            Theme::change(ThemeMode::Dark, Some(window), cx);
        }
        crate::theme::apply_tooltip_theme_colors(initial_dark, cx);

        let anim_epoch = std::time::Instant::now();
        let status_spinner = cx.new(|_| crate::app_shell::ArcSpinnerView::new(13.0, 2.0, anim_epoch));
        let overlay_spinner = cx.new(|_| crate::app_shell::ArcSpinnerView::new(26.0, 3.0, anim_epoch));
        let diff_spinner = cx.new(|_| crate::app_shell::ArcSpinnerView::new(22.0, 2.5, anim_epoch));
        let splash_progress = cx.new(|_| crate::app_shell::SplashProgressView::new(188.0, 64.0, anim_epoch));

        Self {
            runtime,
            local_store,
            workspaces: Vec::new(),
            cloud_patches: Vec::new(),
            cloud_patches_cursor: None,
            cloud_patches_has_more: false,
            loading_more_patches: false,
            deleted_workspace_ids: std::collections::HashSet::new(),
            deleted_patch_ids: std::collections::HashSet::new(),
            expanded_patch_id: None,
            expanded_patch_preview: None,
            patch_preview_request: uuid::Uuid::nil(),
            palette: if initial_dark {
                HedgehogPalette::dark()
            } else {
                HedgehogPalette::light()
            },
            language: initial_lang,
            active_main_tab: MainTab::Repository,
            sidebar_sections: SidebarSections::default(),
            open_repos: Vec::new(),
            active_repo_idx: 0,
            show_new_tab: false,
            show_terminal: false,
            allow_window_close: false,
            modal: ModalKind::None,
            suspended_modal: None,
            push_tag_scroll_handle: UniformListScrollHandle::new(),
            push_tag_filter_query: String::new(),
            push_tag_filtered_indices: None,
            stash_preview: None,
            command_palette_selected_idx: 0,
            commit_context_menu: None,
            toast: None,
            toast_seq: 0,
            is_busy: false,
            busy_count: 0,
            busy_label: String::new(),
            overlay_loading_seq: 0,
            overlay_loading_stack: Vec::new(),
            refresh_in_flight: 0,
            show_startup_splash: true,
            startup_status: initial_startup_status,
            pending_restore_before: Vec::new(),
            pending_restore_after: Vec::new(),
            status_spinner,
            overlay_spinner,
            diff_spinner,
            splash_progress,
            focus_handle: cx.focus_handle(),
            search_input,
            displayed_search: String::new(),
            commit_summary_input,
            commit_body_input,
            terminal_input,
            modal_primary_input,
            modal_secondary_input,
            conflict_custom_input,
            command_palette_input,
            _subscriptions: subscriptions,
        }
    }

    pub fn active_repo(&self) -> Option<&OpenRepoTab> {
        if self.show_new_tab {
            None
        } else {
            self.open_repos.get(self.active_repo_idx)
        }
    }

    pub fn active_repo_mut(&mut self) -> Option<&mut OpenRepoTab> {
        if self.show_new_tab {
            None
        } else {
            self.open_repos.get_mut(self.active_repo_idx)
        }
    }

    /// Immediately highlights the selected commit row and loads its diff asynchronously
    /// on a background thread so clicking commits never stalls the UI.
    pub fn select_commit(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(root) = self.active_repo().map(|r| r.engine.repo_path.clone()) else {
            return;
        };
        self.select_commit_for_repo(&root, idx, cx);
    }

    fn select_commit_for_repo(&mut self, root: &std::path::Path, idx: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.open_repos.iter_mut().find(|r| r.engine.repo_path == root) else {
            return;
        };
        let Some(oid) = repo.commits.get_commit(idx).map(|c| c.oid.clone()) else {
            return;
        };
        let repo_path = repo.engine.repo_path.clone();
        let engine = repo.engine.clone();
        repo.selected_commit_idx = Some(idx);
        repo.selected_commit_file_idx = 0;
        repo.is_loading_diff = true;
        repo.commit_preview = CommitPreview::default();

        let req_id = uuid::Uuid::new_v4();
        repo.diff_request = req_id;
        cx.notify();

        let loaded_oid = oid.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let diffs = rt
                .spawn_blocking(move || CommitPreview::load(&engine, &oid))
                .await
                .unwrap_or_else(CommitPreview::failed);

            let _ = this.update(cx, |app, cx| {
                if let Some(repo) = app
                    .open_repos
                    .iter_mut()
                    .find(|r| r.engine.repo_path == repo_path && r.diff_request == req_id)
                {
                    // Guard against concurrent auto-refresh shifting selection to another commit OID.
                    if repo.selected_commit().is_some_and(|c| c.oid == loaded_oid) {
                        if diffs.is_signed {
                            if repo.verified_signed_oids.len() >= 4096 {
                                repo.verified_signed_oids.clear();
                            }
                            repo.verified_signed_oids.insert(loaded_oid);
                        }
                        repo.commit_preview = diffs;
                        repo.selected_commit_file_idx = 0;
                        repo.history_diff_scroll_handle
                            .scroll_to_item(0, ScrollStrategy::Top);
                    }
                    repo.is_loading_diff = false;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Jumps to and highlights a commit in the History/Description table by its OID
    /// (used when clicking a Branch, Tag, or Remote in the left sidebar).
    /// If the target commit is older than the currently loaded page, automatically expands
    /// the loaded history asynchronously with a rotating loading indicator.
    pub fn focus_commit_by_oid(
        &mut self,
        oid: &str,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_oid = oid.trim().to_string();
        if target_oid.is_empty() {
            return;
        }
        self.active_main_tab = MainTab::Repository;
        self.show_new_tab = false;

        let (found_idx, repo_path, engine, current_limit, req_id, sync_search_to) = {
            let Some(repo) = self.active_repo_mut() else {
                return;
            };
            repo.workspace_view = WorkspaceView::History;
            let idx = repo.commits.position_by_oid(&target_oid).or_else(|| {
                repo.commits
                    .iter_commits()
                    .position(|c| c.oid.starts_with(&target_oid))
            });
            let mut sync_query: Option<String> = None;
            let req = if idx.is_none() {
                let r = uuid::Uuid::new_v4();
                repo.history_request = r;
                repo.pending_search_request = None;
                r
            } else {
                // Cancel any pending or in-flight search whose query does not match the
                // currently displayed commits so refreshing/Load More never mixes results.
                if repo.is_search_debounce_active() || repo.history_query != repo.applied_history_query {
                    repo.history_request = uuid::Uuid::new_v4();
                    repo.pending_search_request = None;
                    repo.loading_history = false;
                    repo.history_query.clone_from(&repo.applied_history_query);
                    sync_query = Some(repo.applied_history_query.clone());
                }
                uuid::Uuid::nil()
            };
            (
                idx,
                repo.engine.repo_path.clone(),
                repo.engine.clone(),
                repo.commit_limit,
                req,
                sync_query,
            )
        };

        if let Some(sync_q) = sync_search_to
            && self.displayed_search != sync_q
        {
            self.displayed_search = sync_q.clone();
            self.search_input
                .update(cx, |s, cx| s.set_value(sync_q, window, cx));
        }

        if let Some(idx) = found_idx {
            if let Some(repo) = self.active_repo() {
                repo.scroll_handle
                    .scroll_to_item_strict(idx, ScrollStrategy::Center);
            }
            self.select_commit(idx, cx);
            return;
        }

        // Target commit is outside the loaded page (or hidden by an active filter):
        // load a wider history window on a background thread with a smooth loading spinner.
        let load_msg = match self.language {
            crate::i18n::AppLanguage::En => format!("Locating {label}..."),
            crate::i18n::AppLanguage::Ko => format!("{label} 커밋 위치로 이동하는 중..."),
        };
        let label_owned = label.to_string();
        let overlay_tok = self.push_overlay_loading(load_msg.clone());
        self.begin_busy(load_msg, cx);

        let expanded_limit = (current_limit + COMMIT_PAGE_SIZE * 4).clamp(2000, 5000);
        let oid_search = target_oid.clone();
        let rt = Arc::clone(&self.runtime);

        cx.spawn_in(window, async move |this, cx| {
            let loaded = rt
                .spawn_blocking(move || {
                    let raw = engine
                        .load_commit_page_with_refs(expanded_limit, 0, None, None)
                        .unwrap_or_default();
                    let commits = hedgehog_core::PagedCommitHistory::from_page(raw);
                    let found = commits.position_by_oid(&oid_search).or_else(|| {
                        commits
                            .iter_commits()
                            .position(|c| c.oid.starts_with(&oid_search))
                    });
                    // For refs older than the 5,000-commit window, load a commit page anchored
                    // directly at the target OID so sidebar navigation works at any history depth.
                    let (commits, found, anchor_rev) = if found.is_some() {
                        (commits, found, None)
                    } else {
                        let anchored_raw = engine
                            .load_commit_page_from_rev(&oid_search, COMMIT_PAGE_SIZE, 0, None)
                            .unwrap_or_default();
                        let anchored = hedgehog_core::PagedCommitHistory::from_page(anchored_raw);
                        let anchored_found = anchored.position_by_oid(&oid_search).or_else(|| {
                            anchored
                                .iter_commits()
                                .position(|c| c.oid.starts_with(&oid_search))
                        });
                        if anchored_found.is_some() {
                            (anchored, anchored_found, Some(oid_search.clone()))
                        } else {
                            (commits, None, None)
                        }
                    };
                    let diffs = found
                        .and_then(|i| commits.get_commit(i))
                        .map(|c| CommitPreview::load(&engine, &c.oid))
                        .unwrap_or_default();
                    (commits, found, anchor_rev, diffs)
                })
                .await;

            let _ = this.update_in(cx, |app, window, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);

                let mut sync_search_value: Option<String> = None;
                if let Ok((commits, found, anchor_rev, diffs)) = loaded
                    && let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == repo_path && r.history_request == req_id)
                {
                    if let Some(idx) = found {
                        if !repo.history_query.is_empty() || !repo.applied_history_query.is_empty() {
                            repo.history_query.clear();
                            repo.applied_history_query.clear();
                            sync_search_value = Some(String::new());
                        }
                        repo.loading_history = false;
                        repo.diff_request = uuid::Uuid::new_v4();
                        repo.history_anchor_rev = anchor_rev;
                        repo.commit_limit = if repo.history_anchor_rev.is_some() {
                            COMMIT_PAGE_SIZE
                        } else {
                            expanded_limit
                        };
                        if diffs.is_signed
                            && let Some(c) = commits.get_commit(idx)
                        {
                            repo.verified_signed_oids.insert(c.oid.clone());
                        }
                        let old_commits = std::mem::replace(&mut repo.commits, commits);
                        drop_history_in_background(&app.runtime, old_commits);
                        repo.recompute_max_lanes();
                        repo.selected_commit_idx = Some(idx);
                        repo.selected_commit_file_idx = 0;
                        repo.commit_preview = diffs;
                        repo.is_loading_diff = false;
                        repo.scroll_handle
                            .scroll_to_item_strict(idx, ScrollStrategy::Center);
                    } else {
                        repo.loading_history = false;
                        if repo.history_query != repo.applied_history_query {
                            repo.history_query.clone_from(&repo.applied_history_query);
                            sync_search_value = Some(repo.applied_history_query.clone());
                        }
                        let msg = match app.language {
                            crate::i18n::AppLanguage::En => {
                                format!("Commit for '{label_owned}' not found in recent history")
                            }
                            crate::i18n::AppLanguage::Ko => {
                                format!("'{label_owned}'에 해당하는 커밋을 히스토리에서 찾지 못했습니다")
                            }
                        };
                        app.notify_toast(ToastKind::Info, msg, cx);
                    }
                }
                if let Some(next_q) = sync_search_value
                    && app.active_repo().is_some_and(|r| r.engine.repo_path == repo_path)
                    && app.displayed_search != next_q
                {
                    app.displayed_search = next_q.clone();
                    app.search_input
                        .update(cx, |s, cx| s.set_value(next_q, window, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn push_overlay_loading(&mut self, label: impl Into<String>) -> u64 {
        self.overlay_loading_seq = self.overlay_loading_seq.wrapping_add(1);
        let token = self.overlay_loading_seq;
        self.overlay_loading_stack.push((token, label.into()));
        token
    }

    pub fn pop_overlay_loading(&mut self, token: u64) {
        self.overlay_loading_stack.retain(|(t, _)| *t != token);
    }

    pub fn current_overlay_loading(&self) -> Option<&str> {
        self.overlay_loading_stack.last().map(|(_, s)| s.as_str())
    }

    pub fn begin_busy(&mut self, label: impl Into<String>, cx: &mut Context<Self>) {
        self.busy_count = self.busy_count.saturating_add(1);
        self.is_busy = true;
        self.busy_label = label.into();
        cx.notify();
    }

    pub fn end_busy(&mut self) {
        self.busy_count = self.busy_count.saturating_sub(1);
        self.is_busy = self.busy_count > 0;
        if !self.is_busy {
            self.busy_label.clear();
        }
    }

    pub fn sync_active_tab_drafts(&mut self, cx: &App) {
        if self.show_new_tab || self.active_repo_idx >= self.open_repos.len() {
            return;
        }
        let summary = self.commit_summary_input.read(cx).value().to_string();
        let body = self.commit_body_input.read(cx).value().to_string();
        self.open_repos[self.active_repo_idx].draft_commit_summary = summary;
        self.open_repos[self.active_repo_idx].draft_commit_body = body;
    }

    pub fn restore_active_tab_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (next_summary, next_body, query) = if let Some(repo) = self.active_repo() {
            (
                repo.draft_commit_summary.clone(),
                repo.draft_commit_body.clone(),
                repo.history_query.clone(),
            )
        } else {
            (String::new(), String::new(), String::new())
        };
        self.commit_summary_input
            .update(cx, |input, cx| input.set_value(next_summary, window, cx));
        self.commit_body_input
            .update(cx, |input, cx| input.set_value(next_body, window, cx));
        if self.displayed_search != query {
            self.displayed_search = query.clone();
            self.search_input
                .update(cx, |input, cx| input.set_value(query, window, cx));
        }
    }

    pub fn select_repo_tab(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if idx >= self.open_repos.len() {
            return;
        }
        let prev_idx = self.active_repo_idx;
        let was_new_tab = self.show_new_tab;
        if !was_new_tab && prev_idx != idx {
            self.sync_active_tab_drafts(cx);
        }

        if matches!(self.modal, ModalKind::Push { .. } | ModalKind::PushTag { .. }) {
            self.close_active_modal(cx);
        }
        self.show_new_tab = false;
        self.active_repo_idx = idx;
        self.active_main_tab = MainTab::Repository;

        if was_new_tab || prev_idx != idx {
            self.restore_active_tab_inputs(window, cx);
        }
        self.save_open_repos();
        self.ensure_active_terminal_if_visible(cx);
        cx.notify();
    }

    pub fn open_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_new_tab {
            self.sync_active_tab_drafts(cx);
        }
        self.show_new_tab = true;
        self.active_main_tab = MainTab::Repository;
        self.restore_active_tab_inputs(window, cx);
        cx.notify();
    }

    pub fn close_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_new_tab {
            self.show_new_tab = false;
            self.restore_active_tab_inputs(window, cx);
        }
        cx.notify();
    }

    fn repo_unsaved_editor_count(&self, idx: usize, cx: &App) -> usize {
        let Some(repo) = self.open_repos.get(idx) else {
            return 0;
        };
        let mut count = repo.unsaved_editor_count(cx);
        let editing_conflict = is_editing_conflict_modal(&self.modal, self.suspended_modal.as_ref());
        let active_idx = (!self.show_new_tab).then_some(self.active_repo_idx);
        if count == 0 && editing_conflict && active_idx == Some(idx) {
            count = 1;
        }
        count
    }

    pub fn total_unsaved_editor_count(&self, cx: &App) -> (usize, usize) {
        let mut total_files = 0usize;
        let mut affected_repos = 0usize;
        for idx in 0..self.open_repos.len() {
            let count = self.repo_unsaved_editor_count(idx, cx);
            if count > 0 {
                total_files += count;
                affected_repos += 1;
            }
        }
        (total_files, affected_repos)
    }

    /// Invoked by app-quit (`QuitApp` / macOS Cmd+Q) and OS window-close hooks
    /// (`on_window_should_close` and Linux TitleBar close button).
    /// Returns `true` to allow closing immediately, or `false` after opening a confirmation modal
    /// when any open repository tab has unsaved editor or merge-conflict edits.
    /// Preserves any currently open modal (such as `EditConflictHunk`) in `suspended_modal` so
    /// cancelling the close dialog restores the user's in-progress conflict draft intact.
    pub fn request_close(&mut self, cx: &mut Context<Self>) -> bool {
        let (unsaved_files, affected_repos) = self.total_unsaved_editor_count(cx);
        if !should_block_window_close(self.allow_window_close, unsaved_files) {
            return true;
        }
        let target_root = (0..self.open_repos.len())
            .find(|&i| {
                !self.show_new_tab && i == self.active_repo_idx && self.repo_unsaved_editor_count(i, cx) > 0
            })
            .or_else(|| (0..self.open_repos.len()).find(|&i| self.repo_unsaved_editor_count(i, cx) > 0))
            .and_then(|i| self.open_repos.get(i))
            .or_else(|| self.active_repo())
            .map(|r| r.engine.repo_path.clone())
            .unwrap_or_default();
        self.commit_context_menu = None;
        suspend_modal_for_confirm(
            &mut self.modal,
            &mut self.suspended_modal,
            ModalKind::Confirm {
                root: target_root,
                action: DestructiveAction::CloseWindowWithUnsavedEdits {
                    repo_count: affected_repos,
                    file_count: unsaved_files,
                },
            },
        );
        cx.notify();
        false
    }

    pub fn request_window_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.request_close(cx)
    }

    pub fn close_repo_tab(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.open_repos.get(idx) else {
            return;
        };
        let unsaved = self.repo_unsaved_editor_count(idx, cx);
        if unsaved > 0 {
            let root = repo.engine.repo_path.clone();
            let name = repo.summary.name.clone();
            suspend_modal_for_confirm(
                &mut self.modal,
                &mut self.suspended_modal,
                ModalKind::Confirm {
                    root,
                    action: DestructiveAction::CloseTabWithUnsavedEdits { name, count: unsaved },
                },
            );
            cx.notify();
            return;
        }
        self.force_close_repo_tab(idx, window, cx);
    }

    fn force_close_repo_tab(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if idx >= self.open_repos.len() {
            return;
        }
        let closing_slot = idx == self.active_repo_idx;
        let closing_active = !self.show_new_tab && closing_slot;
        if !closing_active && !self.show_new_tab {
            self.sync_active_tab_drafts(cx);
        }
        if matches!(self.modal, ModalKind::Push { .. } | ModalKind::PushTag { .. }) {
            self.close_active_modal(cx);
        }
        let removed = self.open_repos.remove(idx);
        let old_commits = removed.commits;
        let old_terminals = removed.terminals;
        let old_watcher = removed.watcher;
        self.runtime
            .spawn_blocking(move || drop((old_commits, old_terminals, old_watcher)));
        if self.open_repos.is_empty() {
            self.active_repo_idx = 0;
            self.show_new_tab = false;
        } else if idx < self.active_repo_idx {
            self.active_repo_idx -= 1;
        } else if self.active_repo_idx >= self.open_repos.len() {
            self.active_repo_idx = self.open_repos.len() - 1;
        }
        if closing_slot || self.open_repos.is_empty() {
            self.restore_active_tab_inputs(window, cx);
        }
        self.save_open_repos();
        cx.notify();
    }

    pub fn close_active_modal(&mut self, cx: &mut Context<Self>) {
        dismiss_modal_or_restore_suspended(&mut self.modal, &mut self.suspended_modal);
        self.clear_push_tag_filter_cache();
        self.stash_preview = None;
        self.command_palette_selected_idx = 0;
        cx.notify();
    }

    pub fn notify_toast(&mut self, kind: ToastKind, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        self.toast = Some(ToastMessage {
            kind,
            text: msg.into(),
        });
        // Auto-dismiss transient Info/Success toasts after 4.5s; keep Errors visible until dismissed.
        if matches!(kind, ToastKind::Info | ToastKind::Success) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(4500)).await;
                let _ = this.update(cx, |app, cx| {
                    if app.toast_seq == seq {
                        app.toast = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_dark {
            self.palette = HedgehogPalette::light();
            Theme::change(ThemeMode::Light, Some(window), cx);
            crate::theme::apply_tooltip_theme_colors(false, cx);
        } else {
            self.palette = HedgehogPalette::dark();
            Theme::change(ThemeMode::Dark, Some(window), cx);
            crate::theme::apply_tooltip_theme_colors(true, cx);
        }
        crate::i18n::AppLanguage::save_dark_mode(self.palette.is_dark);
        cx.notify();
    }

    pub fn set_language(
        &mut self,
        lang: crate::i18n::AppLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.language = lang;
        lang.save();
        self.refresh_input_placeholders(window, cx);
        self.notify_toast(
            ToastKind::Info,
            lang.t("Language switched to English", "언어가 한국어로 변경되었습니다"),
            cx,
        );
    }

    pub fn refresh_input_placeholders(&self, window: &mut Window, cx: &mut Context<Self>) {
        let l = self.language;
        self.search_input.update(cx, |s, cx| {
            s.set_placeholder(
                l.t("Message, SHA or author:name", "커밋 메시지, SHA 또는 author:이름"),
                window,
                cx,
            );
        });
        self.commit_summary_input.update(cx, |s, cx| {
            s.set_placeholder(l.t("Commit message summary...", "커밋 제목 요약..."), window, cx);
        });
        self.commit_body_input.update(cx, |s, cx| {
            s.set_placeholder(
                l.t(
                    "Extended commit description (optional)...",
                    "상세 커밋 설명 (선택 사항)...",
                ),
                window,
                cx,
            );
        });
        self.terminal_input.update(cx, |s, cx| {
            s.set_placeholder(
                l.t(
                    "Enter git or shell command and press Enter...",
                    "git 또는 셸 명령어를 입력하고 Enter를 누르세요...",
                ),
                window,
                cx,
            );
        });
        self.conflict_custom_input.update(cx, |s, cx| {
            s.set_placeholder(
                l.t(
                    "Edit merged result for this conflict block...",
                    "이 충돌 구간에 적용할 최종 코드를 직접 편집하세요...",
                ),
                window,
                cx,
            );
        });
        self.command_palette_input.update(cx, |s, cx| {
            s.set_placeholder(
                l.t(
                    "Type command (fetch, pull, push, branch, stash, terminal, theme)...",
                    "명령어 입력 (fetch, pull, push, branch, stash, terminal, theme)...",
                ),
                window,
                cx,
            );
        });
    }

    pub fn open_input_modal(
        &mut self,
        modal: ModalKind,
        primary_val: &str,
        secondary_val: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let l = self.language;
        let (p1, p2) = match &modal {
            ModalKind::CloneRepo => (
                l.t(
                    "https://github.com/owner/repo.git",
                    "https://github.com/owner/repo.git",
                ),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::Push { .. } => (
                l.t("Destination branch name", "대상 브랜치 이름"),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::PushTag { .. } => (
                l.t("Filter tags...", "태그 검색..."),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::CreateBranch { .. } => (
                l.t("feature/my-branch", "feature/my-branch"),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::CreateTag { .. } => (
                l.t("v1.0.0", "v1.0.0"),
                l.t(
                    "Release notes or annotation (optional)",
                    "릴리즈 노트 또는 주석 (선택 사항)",
                ),
            ),
            ModalKind::CreateStash => (
                l.t(
                    "WIP: describe stashed changes (optional)",
                    "작업 중인 변경 사항 메모 (선택 사항)",
                ),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::AddWorktree => (
                l.t("worktree-branch-name", "작업 트리용 새 브랜치 이름"),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::AddWorktreePath { .. }
            | ModalKind::OpenRepoPath
            | ModalKind::InitRepoPath
            | ModalKind::CloneDestinationPath { .. } => (
                l.t("/path/to/folder", "/폴더/경로"),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::AddRemote { .. } => (
                l.t("origin", "origin"),
                l.t(
                    "https://github.com/owner/repo.git",
                    "https://github.com/owner/repo.git",
                ),
            ),
            ModalKind::EditRemoteUrl { .. } => (
                l.t(
                    "https://github.com/owner/repo.git",
                    "https://github.com/owner/repo.git",
                ),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::RenameBranch { .. } => (
                l.t("new-branch-name", "새 브랜치 이름"),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::LfsTrack { .. } => (
                l.t("*.psd or assets/**/*.png", "*.psd 또는 assets/**/*.png"),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::ConfigureSigning { .. } => (
                l.t(
                    "Signing key ID or SSH public key path (optional)",
                    "서명 키 ID 또는 SSH 공개키 경로 (선택 사항)",
                ),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::EditWorkspace { .. } => (
                l.t(
                    "Workspace name (e.g. Core Services)",
                    "워크스페이스 이름 (예: Core Services)",
                ),
                l.t("Description (optional)", "설명 (선택 사항)"),
            ),
            ModalKind::EditIdentity { .. } => (
                l.t("Your Name", "작성자 이름"),
                l.t("you@example.com", "you@example.com"),
            ),
            ModalKind::Reword { .. } => (
                l.t("New commit subject", "새 커밋 제목"),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            ModalKind::CreateCloudPatch => (
                l.t("Patch title", "패치 제목"),
                l.t("Description (optional)", "설명 (선택 사항)"),
            ),
            ModalKind::CreateWorkspace => (
                l.t(
                    "Workspace name (e.g. Core Services)",
                    "워크스페이스 이름 (예: Core Services)",
                ),
                l.t("Description (optional)", "설명 (선택 사항)"),
            ),
            ModalKind::GitFlowMenu => (
                l.t("login-ui or 1.2.0", "login-ui 또는 1.2.0"),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
            _ => (
                l.t("Enter value...", "값을 입력하세요..."),
                l.t("Optional details...", "추가 정보 (선택 사항)..."),
            ),
        };
        let v1 = primary_val.to_string();
        let v2 = secondary_val.to_string();
        self.modal_primary_input.update(cx, |s, cx| {
            s.set_placeholder(p1, window, cx);
            s.set_value(v1, window, cx);
            s.focus(window, cx);
        });
        self.modal_secondary_input.update(cx, |s, cx| {
            s.set_placeholder(p2, window, cx);
            s.set_value(v2, window, cx);
        });
        self.modal = modal;
        cx.notify();
    }

    pub fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_context_menu = None;
        self.command_palette_selected_idx = 0;
        self.command_palette_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.modal = ModalKind::CommandPalette;
        self.command_palette_input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    pub fn filtered_command_palette_entries(&self, cx: &App) -> Vec<(&'static str, &'static str, bool)> {
        let l = self.language;
        let query = self.command_palette_input.read(cx).value().trim().to_lowercase();
        let commands: [(&'static str, &'static str, bool); 21] = [
            (
                "fetch",
                l.t("Git: Fetch All Remotes", "Git: 모든 원격 Fetch"),
                true,
            ),
            ("pull", l.t("Git: Pull (Merge)", "Git: Pull (병합)"), true),
            (
                "pull-rebase",
                l.t("Git: Pull (Rebase)", "Git: Pull (리베이스)"),
                true,
            ),
            (
                "push",
                l.t("Git: Push Current Branch", "Git: 현재 브랜치 Push"),
                true,
            ),
            (
                "push-tag",
                l.t("Git: Push Tag to Remote", "Git: 원격 저장소에 태그 Push"),
                true,
            ),
            (
                "branch",
                l.t(
                    "Git: Create & Checkout New Branch",
                    "Git: 새 브랜치 생성 및 체크아웃",
                ),
                true,
            ),
            (
                "rename-branch",
                l.t("Git: Rename Current Branch", "Git: 현재 브랜치 이름 변경"),
                true,
            ),
            (
                "merge",
                l.t("Git: Merge Branch into HEAD", "Git: HEAD로 브랜치 병합"),
                true,
            ),
            (
                "stash",
                l.t("Git: Stash Working Changes", "Git: 작업 중인 변경 사항 스태시"),
                true,
            ),
            (
                "lfs-track",
                l.t("Git LFS: Track File Pattern", "Git LFS: 파일 패턴 추적 추가"),
                true,
            ),
            (
                "signing",
                l.t("Git: Configure Commit Signing", "Git: 커밋 서명 설정"),
                true,
            ),
            (
                "undo",
                l.t("Git: Undo Last Action", "Git: 마지막 작업 실행 취소"),
                true,
            ),
            (
                "redo",
                l.t("Git: Redo Last Action", "Git: 마지막 작업 다시 실행"),
                true,
            ),
            (
                "terminal",
                l.t("View: Toggle Embedded Terminal", "보기: 내장 터미널 전환"),
                true,
            ),
            (
                "open-folder",
                l.t(
                    "Repo: Open Folder in File Manager",
                    "저장소: 파일 탐색기에서 폴더 열기",
                ),
                true,
            ),
            (
                "open",
                l.t("Repo: Open Local Repository", "저장소: 로컬 저장소 열기"),
                false,
            ),
            (
                "clone",
                l.t(
                    "Repo: Clone Public / Private Repository",
                    "저장소: 공개 / 비공개 저장소 클론",
                ),
                false,
            ),
            (
                "workspaces",
                l.t(
                    "Navigate: Multi-Repo Workspaces",
                    "이동: 멀티 저장소 워크스페이스",
                ),
                false,
            ),
            (
                "patches",
                l.t("Navigate: Saved Patches", "이동: 저장된 패치"),
                false,
            ),
            ("settings", l.t("Navigate: Settings", "이동: 설정"), false),
            (
                "theme",
                l.t(
                    "Appearance: Toggle Light / Dark Theme",
                    "화면: 라이트 / 다크 테마 전환",
                ),
                false,
            ),
        ];
        commands
            .into_iter()
            .filter(|(k, label, _)| {
                query.is_empty() || k.contains(&query) || label.to_lowercase().contains(&query)
            })
            .collect()
    }

    pub fn execute_command_palette_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let has_repo = self.active_repo().is_some();
        let requires_repo = matches!(
            key,
            "fetch"
                | "pull"
                | "pull-rebase"
                | "push"
                | "push-tag"
                | "branch"
                | "rename-branch"
                | "merge"
                | "stash"
                | "lfs-track"
                | "signing"
                | "undo"
                | "redo"
                | "terminal"
                | "open-folder"
        );
        if requires_repo && !has_repo {
            self.notify_toast(
                ToastKind::Info,
                self.language
                    .t("Open a repository first", "먼저 저장소를 열어 주세요"),
                cx,
            );
            return;
        }
        self.modal = ModalKind::None;
        match key {
            "fetch" => self.fetch_all(cx),
            "pull" => self.pull_current(PullMode::Merge, cx),
            "pull-rebase" => self.pull_current(PullMode::Rebase, cx),
            "push" => self.open_push(window, cx),
            "push-tag" => self.open_push_tag(None, window, cx),
            "branch" => {
                self.open_input_modal(ModalKind::CreateBranch { from_ref: None }, "", "", window, cx);
                return;
            }
            "rename-branch" => {
                if let Some((root, cur)) = self.active_repo().and_then(|r| {
                    r.summary
                        .head_branch
                        .clone()
                        .map(|b| (r.engine.repo_path.clone(), b))
                }) {
                    self.open_input_modal(
                        ModalKind::RenameBranch {
                            root,
                            old_name: cur.clone(),
                        },
                        &cur,
                        "",
                        window,
                        cx,
                    );
                    return;
                }
                self.notify_toast(
                    ToastKind::Error,
                    self.language.t(
                        "Cannot rename while HEAD is detached",
                        "분리된 HEAD 상태에서는 브랜치 이름을 변경할 수 없습니다",
                    ),
                    cx,
                );
            }
            "merge" => self.modal = ModalKind::MergeBranchPicker,
            "stash" => {
                self.open_input_modal(ModalKind::CreateStash, "", "", window, cx);
                return;
            }
            "lfs-track" => {
                if let Some(root) = self.active_repo().map(|r| r.engine.repo_path.clone()) {
                    self.open_input_modal(ModalKind::LfsTrack { root }, "", "", window, cx);
                    return;
                }
            }
            "signing" => {
                if let Some((root, enabled, format)) = self.active_repo().map(|r| {
                    (
                        r.engine.repo_path.clone(),
                        r.summary.signing_enabled,
                        r.summary.signing_format.clone(),
                    )
                }) {
                    self.open_input_modal(
                        ModalKind::ConfigureSigning {
                            root,
                            enabled,
                            format,
                        },
                        "",
                        "",
                        window,
                        cx,
                    );
                    return;
                }
            }
            "undo" => self.undo_last(cx),
            "redo" => self.redo_last(cx),
            "terminal" => self.toggle_terminal(cx),
            "open-folder" => {
                if let Some(path) = self.active_repo().map(|r| r.engine.repo_path.clone()) {
                    let _ = open::that(&path);
                }
            }
            "open" => self.open_repo_dialog(window, cx),
            "clone" => self.open_clone_modal(window, cx),
            "workspaces" => self.active_main_tab = MainTab::Workspaces,
            "patches" => self.active_main_tab = MainTab::CloudPatches,
            "settings" => self.active_main_tab = MainTab::Settings,
            "theme" => self.toggle_theme(window, cx),
            _ => {}
        }
        cx.notify();
    }

    pub fn execute_top_command_palette_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal != ModalKind::CommandPalette {
            return;
        }
        let has_repo = self.active_repo().is_some();
        let enabled: Vec<&'static str> = self
            .filtered_command_palette_entries(cx)
            .into_iter()
            .filter(|(_, _, req)| !req || has_repo)
            .map(|(k, _, _)| k)
            .collect();
        if !enabled.is_empty() {
            let idx = self.command_palette_selected_idx.min(enabled.len() - 1);
            self.execute_command_palette_key(enabled[idx], window, cx);
        }
    }

    pub fn apply_reword(&mut self, index: usize, value: &str, cx: &mut Context<Self>) {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language
                    .t("Please enter a commit subject", "커밋 제목을 입력해 주세요"),
                cx,
            );
            return;
        }
        if let Some(item) = self
            .active_repo_mut()
            .and_then(|repo| repo.rebase_items.get_mut(index))
        {
            item.new_message = Some(trimmed.to_owned());
            self.modal = ModalKind::None;
        }
        cx.notify();
    }

    pub fn submit_active_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let v1 = self.modal_primary_input.read(cx).value().to_string();
        let v2 = self.modal_secondary_input.read(cx).value().to_string();
        match self.modal.clone() {
            ModalKind::CloneRepo => {
                let trimmed = v1.trim().to_string();
                if trimmed.contains("://") || trimmed.starts_with("git@") {
                    self.clone_repository(trimmed, window, cx);
                } else {
                    cx.notify();
                }
            }
            ModalKind::Push { .. } => self.push_current(cx),
            ModalKind::PushTag { .. } => self.handle_push_tag_search_enter(cx),
            ModalKind::CreateBranch { from_ref } => {
                self.create_branch(&v1, from_ref.as_deref(), cx);
            }
            ModalKind::CreateTag { target_oid } => {
                let m = if v2.trim().is_empty() { None } else { Some(v2) };
                self.create_tag(&v1, &target_oid, m.as_deref(), cx);
            }
            ModalKind::CreateStash => {
                let m = if v1.trim().is_empty() { None } else { Some(v1) };
                self.stash_push(m.as_deref(), cx);
            }
            ModalKind::AddWorktree => self.add_worktree(&v1, window, cx),
            ModalKind::AddWorktreePath { origin_root, branch } => {
                self.create_worktree_from_input(origin_root, branch, &v1, cx)
            }
            ModalKind::OpenRepoPath => self.open_repo_from_input(&v1, window, cx),
            ModalKind::InitRepoPath => self.init_repo_from_input(&v1, window, cx),
            ModalKind::CloneDestinationPath { url } => {
                self.clone_repository_from_input(url, &v1, window, cx);
            }
            ModalKind::AddRemote { root } => self.update_repo_config(
                &root,
                self.language.t("Remote added", "원격 저장소를 추가했습니다"),
                move |engine| engine.add_remote(v1.trim(), v2.trim()),
                cx,
            ),
            ModalKind::EditRemoteUrl { root, name } => self.update_repo_config(
                &root,
                self.language
                    .t("Remote URL updated", "원격 저장소 URL을 변경했습니다"),
                move |engine| engine.set_remote_url(&name, v1.trim()),
                cx,
            ),
            ModalKind::RenameBranch { root, old_name } => {
                self.rename_branch(&root, &old_name, &v1, cx);
            }
            ModalKind::LfsTrack { root } => self.lfs_track(&root, &v1, cx),
            ModalKind::ConfigureSigning { .. } => self.save_signing_config(cx),
            ModalKind::EditWorkspace { id } => self.update_workspace(id, v1, v2, false, cx),
            ModalKind::EditIdentity { root } => self.update_repo_config(
                &root,
                self.language
                    .t("Commit identity updated", "커밋 작성자를 변경했습니다"),
                move |engine| engine.configure_identity(&v1, &v2),
                cx,
            ),
            ModalKind::Reword { index } => self.apply_reword(index, &v1, cx),
            ModalKind::CreateCloudPatch => self.publish_cloud_patch(v1, v2, cx),
            ModalKind::CreateWorkspace => self.create_workspace(v1, v2, cx),
            ModalKind::CommandPalette => self.execute_top_command_palette_item(window, cx),
            _ => {}
        }
    }

    fn any_text_input_focused(&self, window: &Window, cx: &App) -> bool {
        let shared = self.search_input.focus_handle(cx).is_focused(window)
            || self.commit_summary_input.focus_handle(cx).is_focused(window)
            || self.commit_body_input.focus_handle(cx).is_focused(window)
            || self.terminal_input.focus_handle(cx).is_focused(window)
            || self.modal_primary_input.focus_handle(cx).is_focused(window)
            || self.modal_secondary_input.focus_handle(cx).is_focused(window)
            || self.conflict_custom_input.focus_handle(cx).is_focused(window)
            || self.command_palette_input.focus_handle(cx).is_focused(window);
        if shared {
            return true;
        }
        self.active_repo().is_some_and(|repo| {
            repo.drafts
                .values()
                .any(|d| d.input.focus_handle(cx).is_focused(window))
        })
    }

    pub fn handle_global_keystroke(
        &mut self,
        ev: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.show_startup_splash || self.current_overlay_loading().is_some() {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;

        if key == "escape" {
            if self.commit_context_menu.is_some() {
                self.commit_context_menu = None;
                cx.notify();
                return;
            }
            if self.modal != ModalKind::None {
                self.close_active_modal(cx);
                return;
            }
            return;
        }

        if self.modal == ModalKind::CommandPalette
            && !mods.secondary(cx)
            && !mods.alt
            && matches!(key, "up" | "down")
        {
            let has_repo = self.active_repo().is_some();
            let count = self
                .filtered_command_palette_entries(cx)
                .into_iter()
                .filter(|(_, _, req)| !req || has_repo)
                .count();
            if count > 0 {
                let cur = self.command_palette_selected_idx.min(count - 1);
                self.command_palette_selected_idx = if key == "down" {
                    (cur + 1) % count
                } else {
                    (cur + count - 1) % count
                };
                cx.notify();
            }
            return;
        }

        if !mods.secondary(cx) || mods.alt || self.commit_context_menu.is_some() {
            return;
        }

        match key {
            "k" if !mods.shift => {
                if self.modal == ModalKind::CommandPalette {
                    self.close_active_modal(cx);
                } else if self.modal == ModalKind::None {
                    self.open_command_palette(window, cx);
                }
            }
            "s" if !mods.shift
                && self.modal == ModalKind::None
                && self.active_main_tab == MainTab::Repository =>
            {
                if self.active_repo().is_some_and(|r| {
                    r.workspace_view == WorkspaceView::FileStatus
                        && r.diff_mode == DiffViewMode::Editor
                        && r.active_editor_status(cx)
                            .is_some_and(|(_, is_dirty, is_saving)| is_dirty && !is_saving)
                }) {
                    self.save_editor_file(cx);
                } else if self.active_repo().is_some_and(|r| {
                    r.workspace_view == WorkspaceView::MergeConflict
                        && !r.is_saving_active_conflict()
                        && r.active_conflict
                            .as_ref()
                            .is_some_and(|cf| cf.unresolved_count() == 0)
                }) {
                    self.save_and_mark_resolved(cx);
                }
            }
            "`" if !mods.shift
                && self.modal == ModalKind::None
                && self.active_main_tab == MainTab::Repository
                && self.active_repo().is_some() =>
            {
                self.toggle_terminal(cx);
            }
            "enter"
                if !mods.shift
                    && self.modal == ModalKind::None
                    && self.active_main_tab == MainTab::Repository
                    && !self.terminal_input.focus_handle(cx).is_focused(window)
                    && self.active_repo().is_some_and(|r| {
                        r.workspace_view == WorkspaceView::FileStatus
                            && r.diff_mode != DiffViewMode::Editor
                            && (!r.status.staged.is_empty() || r.amend_commit)
                            && !r.status.has_conflicts()
                    }) =>
            {
                self.commit_changes(window, cx);
            }
            "z" if !mods.shift
                && self.modal == ModalKind::None
                && self.active_main_tab == MainTab::Repository
                && self.active_repo().is_some()
                && !self.any_text_input_focused(window, cx) =>
            {
                self.undo_last(cx);
            }
            "z" if mods.shift
                && self.modal == ModalKind::None
                && self.active_main_tab == MainTab::Repository
                && self.active_repo().is_some()
                && !self.any_text_input_focused(window, cx) =>
            {
                self.redo_last(cx);
            }
            "y" if !mods.shift
                && self.modal == ModalKind::None
                && self.active_main_tab == MainTab::Repository
                && self.active_repo().is_some()
                && !self.any_text_input_focused(window, cx) =>
            {
                self.redo_last(cx);
            }
            _ => {}
        }
    }

    // --- Repository Opening / Cloning / Refreshing ---

    pub fn open_clone_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_input_modal(ModalKind::CloneRepo, "", "", window, cx);
    }

    pub fn save_open_repos(&self) {
        let mut paths: Vec<PathBuf> = Vec::with_capacity(
            self.pending_restore_before.len() + self.open_repos.len() + self.pending_restore_after.len(),
        );
        let mut before_count = 0usize;
        for p in &self.pending_restore_before {
            if !paths.contains(p) && !self.open_repos.iter().any(|r| &r.engine.repo_path == p) {
                paths.push(p.clone());
                before_count += 1;
            }
        }
        for r in &self.open_repos {
            if !paths.contains(&r.engine.repo_path) {
                paths.push(r.engine.repo_path.clone());
            }
        }
        for p in &self.pending_restore_after {
            if !paths.contains(p) {
                paths.push(p.clone());
            }
        }
        let active_idx = if self.open_repos.is_empty() {
            0
        } else {
            before_count + self.active_repo_idx
        };
        crate::i18n::AppLanguage::save_open_repos(&paths, active_idx);
    }

    fn add_loaded_tab(&mut self, data: LoadedRepoData) {
        let mut tab = OpenRepoTab::from_loaded(data);
        tab.rebuild_sidebar_rows(&self.sidebar_sections);
        self.open_repos.push(tab);
    }

    pub fn toggle_sidebar_section(&mut self, kind: SidebarSectionKind, cx: &mut Context<Self>) {
        match kind {
            SidebarSectionKind::Branches => self.sidebar_sections.branches = !self.sidebar_sections.branches,
            SidebarSectionKind::Tags => self.sidebar_sections.tags = !self.sidebar_sections.tags,
            SidebarSectionKind::Remotes => self.sidebar_sections.remotes = !self.sidebar_sections.remotes,
            SidebarSectionKind::Stashes => self.sidebar_sections.stashes = !self.sidebar_sections.stashes,
            SidebarSectionKind::Worktrees => {
                self.sidebar_sections.worktrees = !self.sidebar_sections.worktrees
            }
            SidebarSectionKind::Submodules => {
                self.sidebar_sections.submodules = !self.sidebar_sections.submodules
            }
            SidebarSectionKind::LfsHooks => {
                self.sidebar_sections.lfs_hooks = !self.sidebar_sections.lfs_hooks
            }
        }
        let sec = self.sidebar_sections.clone();
        for repo in &mut self.open_repos {
            repo.rebuild_sidebar_rows(&sec);
        }
        cx.notify();
    }

    pub fn open_repo_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // Fast path if the exact path is already open in a tab
        if let Some(idx) = self.open_repos.iter().position(|r| r.engine.repo_path == path) {
            self.select_repo_tab(idx, window, cx);
            return;
        }

        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let load_label = match self.language {
            crate::i18n::AppLanguage::En => format!("Opening {display_name}..."),
            crate::i18n::AppLanguage::Ko => format!("{display_name} 프로젝트를 불러오는 중..."),
        };

        let overlay_tok = self.push_overlay_loading(load_label.clone());
        self.begin_busy(load_label, cx);

        let rt = Arc::clone(&self.runtime);
        let original_path = path.clone();

        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn_blocking(move || -> anyhow::Result<Option<LoadedRepoData>> {
                    resolve_repository(&path)?
                        .map(OpenRepoTab::load_data_blocking)
                        .transpose()
                })
                .await;

            let _ = this.update_in(cx, |app, window, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);

                match res {
                    Ok(Ok(Some(loaded))) => {
                        let root = loaded.engine.repo_path.clone();
                        if let Some(idx) = app.open_repos.iter().position(|r| r.engine.repo_path == root) {
                            app.select_repo_tab(idx, window, cx);
                            return;
                        }
                        if matches!(app.modal, ModalKind::Push { .. } | ModalKind::PushTag { .. }) {
                            app.close_active_modal(cx);
                        }
                        let name = loaded.summary.name.clone();
                        app.sync_active_tab_drafts(cx);
                        app.add_loaded_tab(loaded);
                        let new_idx = app.open_repos.len() - 1;
                        app.active_repo_idx = new_idx;
                        app.show_new_tab = false;
                        app.active_main_tab = MainTab::Repository;
                        app.restore_active_tab_inputs(window, cx);
                        app.save_open_repos();
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => format!("Opened repository: {name}"),
                                crate::i18n::AppLanguage::Ko => format!("저장소를 열었습니다: {name}"),
                            },
                            cx,
                        );
                    }
                    Ok(Ok(None)) => {
                        if original_path.is_dir() && !is_unsafe_init_directory(&original_path) {
                            app.modal = ModalKind::DropNonGitFolder(original_path);
                            cx.notify();
                        } else if original_path.is_dir() {
                            app.notify_toast(
                                ToastKind::Error,
                                app.language.t(
                                    "Cannot open or initialize your home directory or filesystem root as a Git repository.",
                                    "홈 디렉터리나 루트 디렉터리는 Git 저장소로 열거나 초기화할 수 없습니다.",
                                ),
                                cx,
                            );
                        } else {
                            app.notify_toast(
                                ToastKind::Error,
                                format!(
                                    "Cannot open repo: Not a Git repository ({})",
                                    original_path.display()
                                ),
                                cx,
                            );
                        }
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Cannot open repo: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn open_repo_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.language.t("Open Git Repository", "Git 저장소 열기").into();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt),
        });
        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(Some(mut paths))) => {
                if let Some(folder) = paths.pop() {
                    let _ = this.update_in(cx, |app, window, cx| {
                        app.open_repo_path(folder, window, cx);
                    });
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(_)) | Err(_) => {
                // Fallback for minimal Linux desktops without xdg-desktop-portal: open a manual path modal.
                let _ = this.update_in(cx, |app, window, cx| {
                    let default_dir = default_folder_hint();
                    app.open_input_modal(ModalKind::OpenRepoPath, &default_dir, "", window, cx);
                    app.notify_toast(
                        ToastKind::Info,
                        app.language.t(
                            "System folder picker is unavailable. Enter the repository path manually.",
                            "시스템 폴더 선택기를 사용할 수 없습니다. 저장소 경로를 직접 입력해 주세요.",
                        ),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub fn open_repo_from_input(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = expand_user_path(raw) else {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter an absolute repository folder path (or ~/...)",
                    "저장소 폴더의 절대 경로(또는 ~/...)를 입력해 주세요",
                ),
                cx,
            );
            return;
        };
        if !path.is_dir() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "The specified directory does not exist.",
                    "입력한 폴더 경로가 존재하지 않습니다.",
                ),
                cx,
            );
            return;
        }
        self.modal = ModalKind::None;
        self.open_repo_path(path, window, cx);
    }

    pub fn init_repo_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self
            .language
            .t("Initialize New Git Repository", "새 Git 저장소 초기화")
            .into();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt),
        });
        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(Some(mut paths))) => {
                if let Some(folder) = paths.pop() {
                    let _ = this.update_in(cx, |app, window, cx| {
                        app.init_and_open_path(folder, window, cx);
                    });
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(_)) | Err(_) => {
                let _ = this.update_in(cx, |app, window, cx| {
                    // Never pre-fill the user's home directory so pressing Enter can never run `git init ~`.
                    app.open_input_modal(ModalKind::InitRepoPath, "", "", window, cx);
                    app.notify_toast(
                        ToastKind::Info,
                        app.language.t(
                            "System folder picker is unavailable. Enter a project subfolder path manually.",
                            "시스템 폴더 선택기를 사용할 수 없습니다. 초기화할 프로젝트 하위 폴더 경로를 직접 입력해 주세요.",
                        ),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub fn init_repo_from_input(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = expand_user_path(raw) else {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter an absolute folder path (or ~/...)",
                    "초기화할 폴더의 절대 경로(또는 ~/...)를 입력해 주세요",
                ),
                cx,
            );
            return;
        };
        if is_unsafe_init_directory(&path) {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Cannot initialize your home directory or filesystem root as a Git repository. Choose a project subfolder.",
                    "홈 디렉터리나 루트 디렉터리는 Git 저장소로 초기화할 수 없습니다. 하위 프로젝트 폴더를 지정해 주세요.",
                ),
                cx,
            );
            return;
        }
        if !path.is_dir() && !path.parent().is_some_and(|p| p.is_dir()) {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "The parent directory does not exist. Check the path and try again.",
                    "상위 폴더가 존재하지 않습니다. 경로를 확인한 뒤 다시 입력해 주세요.",
                ),
                cx,
            );
            return;
        }
        self.init_and_open_path(path, window, cx);
    }

    pub fn init_and_open_path(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if is_unsafe_init_directory(&folder) {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Cannot initialize your home directory or filesystem root as a Git repository. Choose a project subfolder.",
                    "홈 디렉터리나 루트 디렉터리는 Git 저장소로 초기화할 수 없습니다. 하위 프로젝트 폴더를 지정해 주세요.",
                ),
                cx,
            );
            return;
        }
        self.modal = ModalKind::None;
        let display_name = folder
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| folder.display().to_string());
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Initializing {display_name}..."),
            crate::i18n::AppLanguage::Ko => format!("{display_name} Git 저장소 초기화 중..."),
        };
        let overlay_tok = self.push_overlay_loading(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let folder_init = folder.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn_blocking(move || GitEngine::init_repo(&folder_init, "main"))
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);
                match res {
                    Ok(Ok(_)) => app.open_repo_path(folder, window, cx),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("git init failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    /// Handles OS file/folder Drag & Drop onto the GitHedgehog window.
    /// - Single or multiple Git repositories (or files inside them) open asynchronously in tabs.
    /// - A non-Git project folder offers one-click `git init` or Clone.
    pub fn handle_dropped_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }

        let label = match self.language {
            crate::i18n::AppLanguage::En => "Loading dropped project...".to_string(),
            crate::i18n::AppLanguage::Ko => "드롭한 프로젝트를 불러오는 중...".to_string(),
        };
        let overlay_tok = self.push_overlay_loading(label.clone());
        self.begin_busy(label, cx);

        let owned_paths: Vec<PathBuf> = paths.to_vec();
        let rt = Arc::clone(&self.runtime);

        cx.spawn_in(window, async move |this, cx| {
            let result = rt
                .spawn_blocking(move || {
                    let mut failure = None;
                    let mut loaded_tabs: Vec<LoadedRepoData> = Vec::new();
                    let mut first_non_git_dir: Option<PathBuf> = None;
                    let mut seen_roots: Vec<PathBuf> = Vec::new();

                    for raw in owned_paths {
                        let candidate = if raw.is_file() {
                            raw.parent().map(PathBuf::from)
                        } else if raw.is_dir() {
                            Some(raw)
                        } else {
                            None
                        };
                        let Some(dir) = candidate else { continue };

                        match resolve_repository(&dir) {
                            Ok(Some(engine)) => {
                                if !seen_roots.contains(&engine.repo_path) {
                                    seen_roots.push(engine.repo_path.clone());
                                    match OpenRepoTab::load_data_blocking(engine) {
                                        Ok(data) => loaded_tabs.push(data),
                                        Err(e) => {
                                            failure.get_or_insert_with(|| e.to_string());
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                failure.get_or_insert_with(|| e.to_string());
                            }
                            Ok(None) => {
                                if first_non_git_dir.is_none() {
                                    first_non_git_dir = Some(dir);
                                }
                            }
                        }
                    }

                    (loaded_tabs, first_non_git_dir, failure)
                })
                .await;

            let _ = this.update_in(cx, |app, window, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);

                let Ok((loaded_tabs, first_non_git_dir, failure)) = result else {
                    app.notify_toast(ToastKind::Error, "Could not load dropped folders", cx);
                    return;
                };

                let mut opened_count = 0usize;
                let mut last_name = String::new();
                let mut target_idx = app.active_repo_idx;
                if !loaded_tabs.is_empty() {
                    app.sync_active_tab_drafts(cx);
                }
                for data in loaded_tabs {
                    let root = data.engine.repo_path.clone();
                    last_name = data.summary.name.clone();
                    if let Some(idx) = app.open_repos.iter().position(|r| r.engine.repo_path == root) {
                        target_idx = idx;
                    } else {
                        app.add_loaded_tab(data);
                        target_idx = app.open_repos.len() - 1;
                    }
                    opened_count += 1;
                }

                if opened_count > 0 {
                    app.commit_context_menu = None;
                    // Never switch active tab out from under a pending confirmation dialog.
                    if !matches!(app.modal, ModalKind::Confirm { .. }) {
                        app.modal = ModalKind::None;
                        app.suspended_modal = None;
                        app.active_repo_idx = target_idx;
                        app.show_new_tab = false;
                        app.active_main_tab = MainTab::Repository;
                        app.restore_active_tab_inputs(window, cx);
                    }
                    app.save_open_repos();
                    let msg = if opened_count > 1 {
                        match app.language {
                            crate::i18n::AppLanguage::En => {
                                format!("Opened {opened_count} repositories via Drag & Drop")
                            }
                            crate::i18n::AppLanguage::Ko => {
                                format!("드래그 앤 드롭으로 저장소 {opened_count}개를 열었습니다")
                            }
                        }
                    } else {
                        match app.language {
                            crate::i18n::AppLanguage::En => format!("Opened repository: {last_name}"),
                            crate::i18n::AppLanguage::Ko => format!("저장소를 열었습니다: {last_name}"),
                        }
                    };
                    app.notify_toast(ToastKind::Success, msg, cx);
                } else if failure.is_none()
                    && let Some(dir) = first_non_git_dir
                {
                    if is_unsafe_init_directory(&dir) {
                        app.notify_toast(
                            ToastKind::Error,
                            app.language.t(
                                "Cannot initialize your home directory or filesystem root as a Git repository. Drop a project subfolder instead.",
                                "홈 디렉터리나 루트 디렉터리는 Git 저장소로 초기화할 수 없습니다. 하위 프로젝트 폴더를 드롭해 주세요.",
                            ),
                            cx,
                        );
                    } else if app.modal == ModalKind::None {
                        app.modal = ModalKind::DropNonGitFolder(dir);
                        cx.notify();
                    }
                }
                if let Some(e) = failure {
                    app.notify_toast(ToastKind::Error, format!("Cannot open repo: {e}"), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn clone_repository(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let url = url.trim().to_string();
        if url.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language
                    .t("Repository URL is required", "저장소 URL을 입력해 주세요"),
                cx,
            );
            return;
        }
        let prompt = self
            .language
            .t("Choose Destination Folder for Clone", "클론할 대상 폴더 선택")
            .into();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt),
        });

        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(Some(mut paths))) => {
                if let Some(parent) = paths.pop() {
                    let _ = this.update_in(cx, |app, window, cx| {
                        app.clone_repository_into_parent(url, parent, window, cx);
                    });
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(_)) | Err(_) => {
                let _ = this.update_in(cx, |app, window, cx| {
                    let default_dir = default_folder_hint();
                    app.open_input_modal(
                        ModalKind::CloneDestinationPath { url },
                        &default_dir,
                        "",
                        window,
                        cx,
                    );
                    app.notify_toast(
                        ToastKind::Info,
                        app.language.t(
                            "System folder picker is unavailable. Enter the parent folder path manually.",
                            "시스템 폴더 선택기를 사용할 수 없습니다. 클론할 상위 폴더 경로를 직접 입력해 주세요.",
                        ),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub fn clone_repository_from_input(
        &mut self,
        url: String,
        raw_parent: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(parent) = expand_user_path(raw_parent) else {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter an absolute destination folder path (or ~/...)",
                    "대상 폴더의 절대 경로(또는 ~/...)를 입력해 주세요",
                ),
                cx,
            );
            return;
        };
        if !parent.is_dir() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "The destination parent directory does not exist.",
                    "대상 상위 폴더가 존재하지 않습니다.",
                ),
                cx,
            );
            return;
        }
        self.clone_repository_into_parent(url, parent, window, cx);
    }

    fn clone_repository_into_parent(
        &mut self,
        url: String,
        parent: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Handle both HTTPS (`.../org/repo.git`) and SCP SSH (`git@host:org/repo.git` or `git@host:repo.git`).
        let raw_name = url
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\', ':'])
            .next()
            .unwrap_or("cloned-repo")
            .trim_end_matches(".git");
        let sanitized: String = raw_name
            .chars()
            .filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control())
            .collect();
        let repo_name = if sanitized.trim_matches('.').is_empty() {
            "cloned-repo".to_string()
        } else {
            sanitized
        };
        let dest = parent.join(&repo_name);
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Cloning {repo_name}..."),
            crate::i18n::AppLanguage::Ko => format!("{repo_name} 저장소를 클론하는 중..."),
        };
        let overlay_tok = self.push_overlay_loading(label.clone());
        self.modal = ModalKind::None;
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let dest_c = dest.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn_blocking(move || GitEngine::clone_repo(&url, &dest_c))
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);
                match res {
                    Ok(Ok(_)) => app.open_repo_path(dest, window, cx),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Clone failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn refresh_active_repo(&mut self, cx: &mut Context<Self>) {
        self.refresh_active_repo_inner(true, None, false, true, cx);
    }

    /// Fast working-tree-only refresh for Stage/Unstage/Discard/Save operations.
    /// Uses a single `git status --porcelain=v2 --branch -z -uall` invocation plus
    /// filesystem-only `detect_repo_state()` (~34ms) without spawning extra HEAD queries
    /// or reloading commit history unless an external HEAD/branch switch is detected.
    pub fn refresh_working_tree_by_path(&mut self, root: &std::path::Path, cx: &mut Context<Self>) {
        let Some(repo) = self.open_repos.iter_mut().find(|r| r.engine.repo_path == root) else {
            return;
        };
        let status_req = uuid::Uuid::new_v4();
        repo.status_request = status_req;
        let watched_seq = repo.watcher.as_ref().map(|w| w.current_seq());
        let engine = repo.engine.clone();
        let root_owned = root.to_path_buf();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    let wt_head = engine.working_tree_status_with_head()?;
                    let state = engine.detect_repo_state();
                    hedgehog_core::Result::Ok((wt_head, state))
                })
                .await;
            if let Ok(Ok((wt_head, state))) = res {
                let _ = this.update(cx, |app, cx| {
                    let mut applied = false;
                    let mut head_changed = false;
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == root_owned && r.status_request == status_req)
                    {
                        repo.status = wt_head.status;
                        repo.summary.state = state;
                        // Keep existing ahead/behind from the last full refresh because status uses
                        // `--no-ahead-behind` for speed and Stage/Unstage never changes commit counts;
                        // if HEAD moved externally, `head_changed` triggers a full refresh below.
                        if repo.summary.head_branch != wt_head.head_branch
                            || repo.summary.head_oid != wt_head.head_oid
                        {
                            repo.summary.head_branch = wt_head.head_branch;
                            repo.summary.head_oid = wt_head.head_oid;
                            repo.summary.is_detached =
                                repo.summary.head_branch.is_none() && repo.summary.head_oid.is_some();
                            head_changed = true;
                            if repo.amend_commit
                                && let Some((ref expected_branch, ref expected_oid)) = repo.amend_target
                                && (repo.summary.head_branch.as_deref() != expected_branch.as_deref()
                                    || repo.summary.head_oid.as_deref() != Some(expected_oid.as_str()))
                            {
                                repo.amend_commit = false;
                                repo.amend_target = None;
                            }
                        }
                        repo.prune_clean_conflicts_after_refresh();
                        if !head_changed
                            && let Some(ref w) = repo.watcher
                            && let Some(seq) = watched_seq
                        {
                            w.clear_worktree_up_to(seq);
                        }
                        applied = true;
                    }
                    if applied {
                        if head_changed {
                            // External branch switch or commit occurred before/during Stage:
                            // immediately synchronize refs, sidebar, and commit history.
                            app.refresh_repo_by_path(&root_owned, cx);
                        }
                        app.reconcile_open_working_diff_for(&root_owned, cx);
                        cx.notify();
                    }
                });
            } else {
                // Transient working-tree status refresh failure (e.g. `.git/index.lock` held by an
                // external Git process): schedule an automatic watcher retry instead of staying stale.
                let _ = this.update(cx, |app, _| {
                    if let Some(repo) = app
                        .open_repos
                        .iter()
                        .find(|r| r.engine.repo_path == root_owned && r.status_request == status_req)
                        && let Some(ref w) = repo.watcher
                    {
                        w.mark_refresh_failed();
                    }
                });
            }
        })
        .detach();
    }

    /// Refreshes a specific open repository tab by path (even if the user switched tabs
    /// while a background Git operation was running).
    pub fn refresh_repo_by_path(&mut self, root: &std::path::Path, cx: &mut Context<Self>) {
        if self.active_repo().is_some_and(|r| r.engine.repo_path == root) {
            self.refresh_active_repo_inner(true, None, false, false, cx);
            return;
        }
        let Some(repo) = self.open_repos.iter_mut().find(|r| r.engine.repo_path == root) else {
            return;
        };
        let request = uuid::Uuid::new_v4();
        repo.refresh_request = request;
        repo.status_request = request;
        if !repo.is_search_debounce_active() {
            repo.history_request = request;
            repo.pending_search_request = None;
            repo.loading_history = false;
        }
        let watched_seq = repo.watcher.as_ref().map(|w| w.current_seq());
        let diff_request = repo.diff_request;
        let engine = repo.engine.clone();
        let commit_limit = repo.commit_limit;
        let current_oid = repo.selected_commit().map(|c| c.oid.clone());
        let cached = repo
            .selected_commit()
            .filter(|_| !repo.is_loading_diff && repo.commit_preview.error.is_none())
            .map(|c| (c.oid.clone(), repo.commit_preview.clone()));
        let query_for_refresh = if repo.is_search_debounce_active() {
            repo.applied_history_query.clone()
        } else {
            repo.history_query.clone()
        };
        let query_changed = query_for_refresh != repo.applied_history_query;
        let query_applied = query_for_refresh.clone();
        let search_query = Some(query_for_refresh);
        let skip_history_if_fp = (!query_changed && !repo.commits.is_empty())
            .then_some(repo.history_fingerprint)
            .flatten();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let snap = rt
                .spawn_blocking(move || {
                    OpenRepoTab::load_refresh_snapshot_blocking(
                        engine,
                        commit_limit,
                        search_query,
                        current_oid,
                        cached,
                        skip_history_if_fp,
                    )
                })
                .await;
            if let Ok(Ok(mut snap)) = snap {
                let _ = this.update(cx, |app, cx| {
                    let repo_path = snap.repo_path.clone();
                    let sec = app.sidebar_sections.clone();
                    let mut reload_diff = false;
                    let mut applied = false;
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == repo_path && r.refresh_request == request)
                    {
                        if repo.history_request != request {
                            snap.commits = None;
                        } else if snap.commits.is_some() {
                            repo.applied_history_query = query_applied;
                        }
                        let preserve_diff = repo.diff_request != diff_request;
                        let apply_status = repo.status_request == request;
                        let outcome = repo.apply_refresh_snapshot(snap, preserve_diff, apply_status);
                        if let Some(old) = outcome.old_commits {
                            drop_history_in_background(&app.runtime, old);
                        }
                        reload_diff = outcome.reload_selected_diff;
                        repo.rebuild_sidebar_rows(&sec);
                        if let Some(ref w) = repo.watcher
                            && let Some(seq) = watched_seq
                        {
                            w.clear_up_to(seq);
                        }
                        applied = true;
                    }
                    if applied {
                        if reload_diff {
                            app.select_commit_for_repo(&repo_path, 0, cx);
                        }
                        app.reconcile_open_working_diff_for(&repo_path, cx);
                        cx.notify();
                    }
                });
            } else {
                let _ = this.update(cx, |app, _| {
                    if let Some(repo) = app.open_repos.iter().find(|r| r.refresh_request == request)
                        && let Some(ref w) = repo.watcher
                    {
                        w.mark_refresh_failed();
                    }
                });
            }
        })
        .detach();
    }

    fn refresh_active_repo_inner(
        &mut self,
        show_status_spinner: bool,
        focus_oid: Option<String>,
        show_overlay: bool,
        force_history: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let request = uuid::Uuid::new_v4();
        repo.refresh_request = request;
        repo.status_request = request;
        if !repo.is_search_debounce_active() {
            repo.history_request = request;
            repo.pending_search_request = None;
            repo.loading_history = false;
        }
        let watched_seq = repo.watcher.as_ref().map(|w| w.current_seq());
        let diff_request = repo.diff_request;
        let engine = repo.engine.clone();
        let commit_limit = repo.commit_limit;
        let current_oid = focus_oid
            .clone()
            .or_else(|| repo.selected_commit().map(|c| c.oid.clone()));
        // A worktree event doesn't change the selected commit's contents.
        let cached = repo
            .selected_commit()
            .filter(|_| !repo.is_loading_diff && repo.commit_preview.error.is_none())
            .map(|c| (c.oid.clone(), repo.commit_preview.clone()));
        let query_for_refresh = if repo.is_search_debounce_active() {
            repo.applied_history_query.clone()
        } else {
            repo.history_query.clone()
        };
        let query_changed = query_for_refresh != repo.applied_history_query;
        let query_applied = query_for_refresh.clone();
        let search_query = Some(query_for_refresh);
        // Reuse the commit graph whenever refs/HEAD and the search query are unchanged unless forced.
        let skip_history_if_fp =
            if !force_history && !query_changed && focus_oid.is_none() && !repo.commits.is_empty() {
                repo.history_fingerprint
            } else {
                None
            };

        self.refresh_in_flight = self.refresh_in_flight.saturating_add(1);
        let overlay_tok = if show_status_spinner {
            let label = match self.language {
                crate::i18n::AppLanguage::En => "Refreshing repository...".to_string(),
                crate::i18n::AppLanguage::Ko => "저장소 새로고침 중...".to_string(),
            };
            let tok = show_overlay.then(|| self.push_overlay_loading(label.clone()));
            self.begin_busy(label, cx);
            tok
        } else {
            cx.notify();
            None
        };

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let snap = rt
                .spawn_blocking(move || {
                    OpenRepoTab::load_refresh_snapshot_blocking(
                        engine,
                        commit_limit,
                        search_query,
                        current_oid,
                        cached,
                        skip_history_if_fp,
                    )
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                app.refresh_in_flight = app.refresh_in_flight.saturating_sub(1);
                if show_status_spinner {
                    app.end_busy();
                    if let Some(tok) = overlay_tok {
                        app.pop_overlay_loading(tok);
                    }
                }
                let result = match snap {
                    Ok(s) => s.map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                };
                if let Ok(mut snap) = result {
                    let repo_path = snap.repo_path.clone();
                    let scroll_to = if focus_oid.is_some() {
                        snap.selected_idx
                    } else {
                        None
                    };
                    let mut applied = false;
                    let mut reload_diff = false;
                    let sec = app.sidebar_sections.clone();
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == repo_path && r.refresh_request == request)
                    {
                        if repo.history_request != request {
                            snap.commits = None;
                        } else if snap.commits.is_some() {
                            repo.applied_history_query = query_applied;
                        }
                        let preserve_diff = repo.diff_request != diff_request;
                        let apply_status = repo.status_request == request;
                        let outcome = repo.apply_refresh_snapshot(snap, preserve_diff, apply_status);
                        if let Some(old) = outcome.old_commits {
                            drop_history_in_background(&app.runtime, old);
                        }
                        reload_diff = outcome.reload_selected_diff;
                        repo.rebuild_sidebar_rows(&sec);
                        if let Some(ref w) = repo.watcher
                            && let Some(seq) = watched_seq
                        {
                            w.clear_up_to(seq);
                        }
                        if let Some(idx) = scroll_to {
                            repo.scroll_handle
                                .scroll_to_item_strict(idx, ScrollStrategy::Center);
                        }
                        applied = true;
                    }
                    if applied {
                        if reload_diff {
                            app.select_commit_for_repo(&repo_path, 0, cx);
                        }
                        app.reconcile_open_working_diff_for(&repo_path, cx);
                    }
                } else if let Err(e) = result {
                    if let Some(repo) = app.open_repos.iter().find(|r| r.refresh_request == request)
                        && let Some(ref w) = repo.watcher
                    {
                        w.mark_refresh_failed();
                    }
                    if app.active_repo().is_some_and(|r| r.refresh_request == request) {
                        app.notify_toast(ToastKind::Error, format!("Refresh failed: {e}"), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reconcile_open_working_diff_for(&mut self, root: &std::path::Path, cx: &mut Context<Self>) {
        let Some(repo) = self.open_repos.iter_mut().find(|r| r.engine.repo_path == root) else {
            return;
        };
        let Some(path) = repo.active_file_diff.as_ref().map(|d| d.path.clone()) else {
            return;
        };
        let staged = repo.active_diff_staged;
        let (untracked_now, old_path) = if staged {
            match repo.status.staged.iter().find(|f| f.path == path) {
                Some(entry) => (
                    Some(false),
                    (entry.kind == hedgehog_core::FileChangeKind::Renamed)
                        .then(|| entry.old_path.clone())
                        .flatten(),
                ),
                None => (None, None),
            }
        } else {
            let u = repo
                .status
                .unstaged
                .iter()
                .find(|f| f.path == path)
                .map(|f| f.kind == hedgehog_core::FileChangeKind::Untracked);
            (u, None)
        };
        let Some(is_untracked) = untracked_now else {
            // Never close the built-in editor mid-typing when an external stage/revert clears
            // working-tree status while unsaved edits exist (prevents unreachable ghost drafts).
            if repo.diff_mode == DiffViewMode::Editor
                && repo.drafts.get(&path).is_some_and(|d| d.is_dirty(cx))
            {
                repo.invalidate_blame();
                return;
            }
            repo.clear_file_selection();
            return;
        };
        // Invalidate cached/in-flight Blame whenever the file is refreshed (prevents stale Blame
        // after external edits and prevents `loading_blame` from staying stuck when `file_request` rotates).
        repo.invalidate_blame();
        if repo.diff_mode == DiffViewMode::Editor {
            return;
        }
        let engine = repo.engine.clone();
        let root_owned = root.to_path_buf();
        let req = uuid::Uuid::new_v4();
        repo.file_request = req;
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    engine.file_diff_with_old_path(&path, old_path.as_deref(), staged, is_untracked)
                })
                .await;
            if let Ok(Ok(diff)) = res {
                let _ = this.update(cx, |app, cx| {
                    let mut should_reload_blame = false;
                    if let Some(r) = app.open_repos.iter_mut().find(|r| r.file_request == req) {
                        r.active_diff_staged = staged;
                        r.active_diff_untracked = is_untracked;
                        r.active_diff_index = crate::views::diff_viewer::index_diff_hunks(&diff.hunks);
                        r.active_file_diff = Some(diff);
                        should_reload_blame = r.diff_mode == DiffViewMode::Blame
                            && r.active_blame.is_empty()
                            && !r.loading_blame;
                    }
                    if should_reload_blame {
                        app.load_blame_for_repo(&root_owned, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn load_more_commits(&mut self, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo().filter(|r| !r.loading_history) {
            self.request_history(repo.applied_history_query.clone(), true, false, cx);
        }
    }

    // Search and pagination must not run status, submodule, LFS or config queries.
    fn request_history(&mut self, query: String, append: bool, debounce: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let request = uuid::Uuid::new_v4();
        repo.history_request = request;
        if !append {
            repo.history_query.clone_from(&query);
        }
        repo.pending_search_request = debounce.then_some(request);
        if !append {
            repo.history_anchor_rev = None;
        }
        let anchor_rev = if append {
            repo.history_anchor_rev.clone()
        } else {
            None
        };
        repo.loading_history = true;
        let engine = repo.engine.clone();
        let skip = if append { repo.commits.len() } else { 0 };
        let query_applied = query.clone();
        // Clones only O(num_pages) Arc pointers on the UI thread (zero CommitNode copying).
        let mut previous = if append {
            repo.commits.clone()
        } else {
            hedgehog_core::PagedCommitHistory::default()
        };
        let rt = Arc::clone(&self.runtime);
        cx.notify();
        cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                if !this
                    .update(cx, |app, _| {
                        if let Some(r) = app.open_repos.iter_mut().find(|r| r.history_request == request) {
                            if r.pending_search_request == Some(request) {
                                r.pending_search_request = None;
                            }
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let result = rt
                .spawn_blocking(move || {
                    let page = if let Some(ref anchor) = anchor_rev
                        && query.trim().is_empty()
                    {
                        engine.load_commit_page_from_rev(anchor, COMMIT_PAGE_SIZE, skip, None)?
                    } else {
                        engine.load_commit_page_with_refs(COMMIT_PAGE_SIZE, skip, Some(&query), None)?
                    };
                    if append {
                        previous.append_page(page);
                        return anyhow::Ok((previous, CommitPreview::default()));
                    }
                    let history = hedgehog_core::PagedCommitHistory::from_page(page);
                    let diffs = history
                        .first()
                        .map(|c| CommitPreview::load(&engine, &c.oid))
                        .unwrap_or_default();
                    Ok((history, diffs))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(repo) = app.open_repos.iter_mut().find(|r| r.history_request == request) else {
                    return;
                };
                repo.loading_history = false;
                match result {
                    Ok(Ok((commits, diffs))) => {
                        repo.commit_limit = skip + COMMIT_PAGE_SIZE;
                        let old_commits = std::mem::replace(&mut repo.commits, commits);
                        drop_history_in_background(&app.runtime, old_commits);
                        repo.recompute_max_lanes();
                        if !append {
                            repo.applied_history_query = query_applied;
                            repo.diff_request = uuid::Uuid::new_v4();
                            if diffs.is_signed
                                && let Some(first) = repo.commits.first()
                            {
                                repo.verified_signed_oids.insert(first.oid.clone());
                            }
                            repo.commit_preview = diffs;
                            repo.is_loading_diff = false;
                            repo.selected_commit_idx = (!repo.commits.is_empty()).then_some(0);
                            repo.selected_commit_file_idx = 0;
                            if repo.selected_commit_idx.is_some() {
                                repo.scroll_handle.scroll_to_item_strict(0, ScrollStrategy::Top);
                            }
                        }
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("History: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("History: {e}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // --- Staging, Diff, Blame, Built-in File Editor ---

    pub fn open_working_file_diff(
        &mut self,
        path: String,
        staged: bool,
        untracked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        repo.retain_unsaved_drafts(cx);
        repo.workspace_view = WorkspaceView::FileStatus;
        if repo.diff_mode != DiffViewMode::Split {
            repo.diff_mode = DiffViewMode::Inline;
        }
        repo.set_active_file_diff(None);
        repo.invalidate_blame();
        repo.loading_file = true;
        let request = uuid::Uuid::new_v4();
        repo.file_request = request;
        repo.editor_load_request = uuid::Uuid::new_v4();
        let old_path = if staged {
            repo.status
                .staged
                .iter()
                .find(|f| f.path == path && f.kind == hedgehog_core::FileChangeKind::Renamed)
                .and_then(|f| f.old_path.clone())
        } else {
            None
        };
        let engine = repo.engine.clone();
        cx.notify();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn_blocking(move || {
                    engine.file_diff_with_old_path(&path, old_path.as_deref(), staged, untracked)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(repo) = app.open_repos.iter_mut().find(|r| r.file_request == request) else {
                    return;
                };
                repo.loading_file = false;
                match result {
                    Ok(Ok(diff)) => {
                        repo.active_diff_staged = staged;
                        repo.active_diff_untracked = untracked;
                        repo.set_active_file_diff(Some(diff));
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Diff: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Diff: {e}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_blame(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.active_repo().map(|r| r.engine.repo_path.clone()) else {
            return;
        };
        self.load_blame_for_repo(&root, cx);
    }

    fn load_blame_for_repo(&mut self, root: &std::path::Path, cx: &mut Context<Self>) {
        let Some(repo) = self.open_repos.iter_mut().find(|r| r.engine.repo_path == root) else {
            return;
        };
        let Some(diff) = repo.active_file_diff.as_ref() else {
            return;
        };
        if diff.is_binary || repo.active_diff_untracked || repo.loading_blame || !repo.active_blame.is_empty()
        {
            return;
        }
        let file_req = repo.file_request;
        let blame_req = uuid::Uuid::new_v4();
        repo.blame_request = blame_req;
        let path = diff.path.clone();
        let engine = repo.engine.clone();
        repo.loading_blame = true;
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let result = rt.spawn_blocking(move || engine.blame_file(&path)).await;
            let _ = this.update(cx, |app, cx| {
                let Some(repo) = app
                    .open_repos
                    .iter_mut()
                    .find(|r| r.file_request == file_req && r.blame_request == blame_req)
                else {
                    return;
                };
                repo.loading_blame = false;
                match result {
                    Ok(Ok(lines)) => repo.set_active_blame(lines),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Blame: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Blame: {e}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn make_editor_draft(
        &self,
        root: &std::path::Path,
        path: &str,
        original: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EditorDraft {
        let (preserve_crlf, crlf_count) = analyze_crlf(&original);
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(22)
                .default_value(original.clone())
        });
        let sub_root = root.to_path_buf();
        let sub_path = path.to_string();
        let subscription = cx.subscribe(&input, move |app, _state, ev: &InputEvent, _cx| {
            if matches!(ev, InputEvent::Change)
                && let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == sub_root)
                && let Some(draft) = repo.drafts.get_mut(&sub_path)
            {
                draft.edit_version = draft.edit_version.wrapping_add(1);
                draft.cached_dirty.set(None);
            }
        });
        EditorDraft {
            original,
            preserve_crlf,
            crlf_count,
            edit_version: 0,
            saved_version: 0,
            cached_dirty: std::cell::Cell::new(Some((0, false))),
            input,
            _subscription: subscription,
        }
    }

    pub fn set_diff_mode(&mut self, target: DiffViewMode, window: &mut Window, cx: &mut Context<Self>) {
        let l = self.language;
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(diff) = &repo.active_file_diff else {
            return;
        };
        if target == DiffViewMode::Editor && !repo.drafts.contains_key(&diff.path) {
            if diff.is_binary {
                self.notify_toast(
                    ToastKind::Error,
                    l.t(
                        "Only readable UTF-8 text files can be edited.",
                        "읽을 수 있는 UTF-8 텍스트 파일만 편집할 수 있습니다.",
                    ),
                    cx,
                );
                return;
            }
            let req = uuid::Uuid::new_v4();
            repo.editor_load_request = req;
            let root = repo.engine.repo_path.clone();
            let engine = repo.engine.clone();
            let path = diff.path.clone();
            let path_read = path.clone();
            let rt = Arc::clone(&self.runtime);
            cx.spawn_in(window, async move |this, cx| {
                let res = rt
                    .spawn_blocking(move || engine.read_working_file(&path_read))
                    .await;
                let _ = this.update_in(cx, |app, window, cx| match res {
                    Ok(Ok(original)) => {
                        let needs_draft = app.open_repos.iter().find_map(|r| {
                            (r.engine.repo_path == root
                                && r.editor_load_request == req
                                && r.active_file_diff.as_ref().is_some_and(|d| d.path == path))
                            .then(|| !r.drafts.contains_key(&path))
                        });
                        let Some(should_create) = needs_draft else {
                            return;
                        };
                        let new_draft =
                            should_create.then(|| app.make_editor_draft(&root, &path, original, window, cx));
                        if let Some(repo) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == root && r.editor_load_request == req)
                        {
                            if let Some(draft) = new_draft {
                                repo.drafts.entry(path).or_insert(draft);
                            }
                            repo.diff_mode = DiffViewMode::Editor;
                        }
                        cx.notify();
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Editor: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Editor task error: {e}"), cx),
                });
            })
            .detach();
            return;
        }
        repo.editor_load_request = uuid::Uuid::new_v4();
        repo.diff_mode = target;
        if target == DiffViewMode::Blame {
            self.load_blame(cx);
        }
        cx.notify();
    }

    /// Reopens an existing in-memory dirty draft (including one whose file left `git status`)
    /// directly in the built-in Code Editor so the user can inspect, save, or discard it.
    pub fn open_editor_draft_path(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        if !repo.drafts.contains_key(&path) {
            return;
        }
        repo.workspace_view = WorkspaceView::FileStatus;
        repo.diff_mode = DiffViewMode::Editor;
        repo.file_request = uuid::Uuid::new_v4();
        repo.loading_file = false;
        repo.active_diff_staged = false;
        repo.active_diff_untracked = false;
        repo.invalidate_blame();
        repo.set_active_file_diff(Some(FileDiff {
            path,
            old_path: None,
            header_lines: Vec::new(),
            is_binary: false,
            hunks: Vec::new(),
            additions: 0,
            deletions: 0,
        }));
        cx.notify();
    }

    pub fn save_editor_file(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.as_ref().filter(|d| !d.is_binary) else {
            return;
        };
        let path = diff.path.clone();
        if repo.saving_editor_paths.contains(&path) {
            return;
        }
        let Some(draft) = repo.drafts.get(&path) else {
            return;
        };
        let original = draft.original.clone();
        let save_version = draft.edit_version;
        let edited = draft.input.read(cx).value().to_string();
        // Cancel any in-flight disk reload and guard against concurrent double-saves per path.
        repo.editor_load_request = uuid::Uuid::new_v4();
        repo.saving_editor_paths.insert(path.clone());
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let untracked = repo.active_diff_untracked;

        self.begin_busy(self.language.t("Saving file...", "파일 저장 중..."), cx);
        let rt = Arc::clone(&self.runtime);
        let path_run = path.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(
                    move || -> std::result::Result<(String, Option<FileDiff>), (bool, String)> {
                        let content = editor_content(&original, &original, &edited)
                            .ok_or_else(|| (true, String::new()))?;
                        let wrote = engine
                            .save_working_file_if_unchanged(&path_run, &original, &content)
                            .map_err(|e| (false, e.to_string()))?;
                        if !wrote {
                            return Err((true, String::new()));
                        }
                        // Disk edits are always unstaged working-tree changes.
                        let updated_diff = engine.file_diff(&path_run, false, untracked).ok();
                        Ok((content, updated_diff))
                    },
                )
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                    repo.saving_editor_paths.remove(&path);
                }
                let l = app.language;
                match res {
                    Ok(Ok((content, updated_diff))) => {
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            if let Some(draft) = repo.drafts.get_mut(&path) {
                                let (preserve_crlf, crlf_count) = analyze_crlf(&content);
                                draft.original = content;
                                draft.preserve_crlf = preserve_crlf;
                                draft.crlf_count = crlf_count;
                                draft.saved_version = save_version;
                                draft.cached_dirty.set(None);
                            }
                            if repo.active_file_diff.as_ref().is_some_and(|d| d.path == path) {
                                repo.file_request = uuid::Uuid::new_v4();
                                repo.loading_file = false;
                                repo.invalidate_blame();
                                if let Some(diff) = updated_diff
                                    && !repo.active_diff_staged
                                {
                                    repo.set_active_file_diff(Some(diff));
                                }
                            }
                        }
                        app.refresh_working_tree_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            format!("{} {path}", l.t("Saved", "저장 완료")),
                            cx,
                        );
                    }
                    Ok(Err((true, _))) => app.notify_toast(
                        ToastKind::Error,
                        l.t(
                            "File changed or unreadable. Copy your edits before reloading.",
                            "파일이 변경되었거나 읽을 수 없습니다. 편집 내용을 복사한 후 다시 불러오세요.",
                        ),
                        cx,
                    ),
                    Ok(Err((false, e))) => app.notify_toast(
                        ToastKind::Error,
                        format!("{} {e}", l.t("Save failed", "저장 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Save task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn reload_editor_file_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, is_dirty)) = self.active_repo().and_then(|repo| {
            let diff = repo.active_file_diff.as_ref().filter(|d| !d.is_binary)?;
            let is_dirty = repo.drafts.get(&diff.path).is_some_and(|d| d.is_dirty(cx));
            Some((diff.path.clone(), is_dirty))
        }) else {
            return;
        };
        if is_dirty {
            self.ask_confirmation(DestructiveAction::ReloadEditorFile { path }, cx);
            return;
        }
        self.execute_reload_editor_file_from_disk(window, cx);
    }

    fn execute_reload_editor_file_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.as_ref().filter(|d| !d.is_binary) else {
            return;
        };
        if repo.saving_editor_paths.contains(&diff.path) {
            return;
        }
        let req = uuid::Uuid::new_v4();
        repo.editor_load_request = req;
        let root = repo.engine.repo_path.clone();
        let engine = repo.engine.clone();
        let path = diff.path.clone();
        let before_version = repo.drafts.get(&path).map(|d| d.edit_version);
        let path_read = path.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.read_working_file(&path_read))
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                let l = app.language;
                match res {
                    Ok(Ok(disk)) => {
                        let check = app.open_repos.iter().find_map(|r| {
                            (r.engine.repo_path == root
                                && r.editor_load_request == req
                                && r.active_file_diff.as_ref().is_some_and(|d| d.path == path))
                            .then(|| r.drafts.get(&path).map(|d| d.edit_version))
                        });
                        let Some(current_version) = check else {
                            return;
                        };
                        // If the user typed new edits while the background disk read was in-flight,
                        // keep their edits intact instead of silently overwriting the buffer.
                        if current_version != before_version {
                            app.notify_toast(
                                ToastKind::Info,
                                l.t(
                                    "Reload skipped because you edited the file while loading.",
                                    "다시 불러오는 중 편집이 발생하여 현재 편집 내용을 유지했습니다.",
                                ),
                                cx,
                            );
                            return;
                        }
                        let new_draft = app.make_editor_draft(&root, &path, disk, window, cx);
                        if let Some(repo) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == root && r.editor_load_request == req)
                        {
                            repo.drafts.insert(path.clone(), new_draft);
                            repo.invalidate_blame();
                        }
                        app.notify_toast(
                            ToastKind::Info,
                            format!("{} {path}", l.t("Reloaded from disk:", "디스크에서 다시 불러옴:")),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", l.t("Reload failed", "다시 불러오기 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", l.t("Reload task error", "다시 불러오기 작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn stage_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let path_owned = path.to_string();
        let path_run = path_owned.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.stage_file(&path_run)).await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(())) => {
                    if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root)
                        && repo
                            .active_file_diff
                            .as_ref()
                            .is_some_and(|d| d.path == path_owned && !repo.active_diff_staged)
                    {
                        repo.clear_file_selection();
                    }
                    app.refresh_working_tree_by_path(&root, cx);
                }
                Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Stage failed: {e}"), cx),
                Err(e) => app.notify_toast(ToastKind::Error, format!("Stage task error: {e}"), cx),
            });
        })
        .detach();
    }

    pub fn unstage_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let path_owned = path.to_string();
        let path_run = path_owned.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.unstage_file(&path_run)).await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(())) => {
                    if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root)
                        && repo
                            .active_file_diff
                            .as_ref()
                            .is_some_and(|d| d.path == path_owned && repo.active_diff_staged)
                    {
                        repo.clear_file_selection();
                    }
                    app.refresh_working_tree_by_path(&root, cx);
                }
                Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Unstage failed: {e}"), cx),
                Err(e) => app.notify_toast(ToastKind::Error, format!("Unstage task error: {e}"), cx),
            });
        })
        .detach();
    }

    pub fn stage_all(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        self.begin_busy(
            self.language
                .t("Staging all changes...", "모든 변경 스테이징 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.stage_all()).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(())) => {
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root)
                            && !repo.active_diff_staged
                        {
                            repo.clear_file_selection();
                        }
                        app.refresh_working_tree_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Info,
                            app.language
                                .t("Staged all changes", "모든 변경 사항을 스테이징했습니다"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Stage all failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Stage all task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn unstage_all(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        self.begin_busy(
            self.language
                .t("Unstaging all changes...", "모든 스테이징 해제 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.unstage_all()).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(())) => {
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root)
                            && repo.active_diff_staged
                        {
                            repo.clear_file_selection();
                        }
                        app.refresh_working_tree_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Info,
                            app.language
                                .t("Unstaged all changes", "모든 스테이징을 해제했습니다"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Unstage all failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Unstage all task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    fn block_discard_if_dirty_draft(&mut self, path: &str, cx: &mut Context<Self>) -> bool {
        let is_dirty = self
            .active_repo()
            .is_some_and(|repo| repo.is_path_dirty_draft(path, cx));
        if !is_dirty {
            return false;
        }
        self.notify_toast(
            ToastKind::Error,
            match self.language {
                crate::i18n::AppLanguage::En => format!(
                    "'{path}' has unsaved editor changes. Save or reload the file in the editor before discarding."
                ),
                crate::i18n::AppLanguage::Ko => format!(
                    "'{path}' 파일에 저장하지 않은 편집 내용이 있습니다. 변경을 버리기 전에 편집기에서 저장하거나 다시 불러오세요."
                ),
            },
            cx,
        );
        true
    }

    pub fn discard_file(&mut self, path: &str, is_untracked: bool, cx: &mut Context<Self>) {
        if self.block_discard_if_dirty_draft(path, cx) {
            return;
        }
        self.ask_confirmation(
            DestructiveAction::Discard {
                path: path.into(),
                untracked: is_untracked,
            },
            cx,
        );
    }

    fn ask_confirmation(&mut self, action: DestructiveAction, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo() {
            self.modal = ModalKind::Confirm {
                root: repo.engine.repo_path.clone(),
                action,
            };
            cx.notify();
        }
    }

    pub fn confirm_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ModalKind::Confirm { root, action } = std::mem::replace(&mut self.modal, ModalKind::None) else {
            return;
        };
        self.suspended_modal = None;
        cx.notify();
        if let DestructiveAction::CloseWindowWithUnsavedEdits { .. } = action {
            self.allow_window_close = true;
            window.remove_window();
            return;
        }
        if let DestructiveAction::CloseTabWithUnsavedEdits { .. } = action {
            if let Some(idx) = self.open_repos.iter().position(|r| r.engine.repo_path == root) {
                self.force_close_repo_tab(idx, window, cx);
            }
            return;
        }
        let Some(repo) = self.active_repo().filter(|r| r.engine.repo_path == root) else {
            return;
        };
        match action {
            DestructiveAction::CloseTabWithUnsavedEdits { .. }
            | DestructiveAction::CloseWindowWithUnsavedEdits { .. } => unreachable!(),
            DestructiveAction::RemoveRemote(remote) => self.update_repo_config(
                &root,
                self.language
                    .t("Remote removed", "원격 저장소 연결을 삭제했습니다"),
                move |engine| engine.remove_remote(&remote),
                cx,
            ),
            DestructiveAction::HardReset {
                oid,
                prev_oid,
                branch,
            } => self.run_reset(&oid, ResetMode::Hard, prev_oid, branch, cx),
            DestructiveAction::MixedReset {
                oid,
                prev_oid,
                branch,
            } => self.run_reset(&oid, ResetMode::Mixed, prev_oid, branch, cx),
            DestructiveAction::DeleteBranch { name, force } => self.delete_branch(&name, force, cx),
            DestructiveAction::DeleteTag { name } => self.delete_tag(&name, cx),
            DestructiveAction::DropStash { index, oid, .. } => self.stash_action(index, &oid, "drop", cx),
            DestructiveAction::RemoveWorktree { path, force } => {
                self.run_remove_worktree(root, path, force, cx)
            }
            DestructiveAction::InitGitFlow => self.gitflow_init(cx),
            DestructiveAction::RebaseSkip { snapshot } => {
                let engine = repo.engine.clone();
                self.run_rebase(
                    move || rebase_skip_with_confirmed_snapshot(&engine, &snapshot),
                    cx,
                );
            }
            DestructiveAction::RebaseAbort { snapshot } => {
                let engine = repo.engine.clone();
                self.run_rebase(
                    move || rebase_abort_with_confirmed_snapshot(&engine, &snapshot),
                    cx,
                );
            }
            DestructiveAction::Discard { path, untracked } => self.run_discard(&path, untracked, cx),
            DestructiveAction::ReloadEditorFile { path } => {
                if repo.active_file_diff.as_ref().is_some_and(|d| d.path == path) {
                    self.execute_reload_editor_file_from_disk(window, cx);
                }
            }
            DestructiveAction::ReloadConflictFile { path } => {
                if repo.active_conflict.as_ref().is_some_and(|c| c.path == path) {
                    self.execute_reload_active_conflict_from_disk(cx);
                }
            }
            DestructiveAction::Hunk {
                path,
                index,
                request,
                diff,
            } => {
                if !repo.active_diff_staged && repo.active_file_diff.as_ref().is_some_and(|d| d.path == path)
                {
                    self.run_discard_hunk(*diff, index, request, cx);
                }
            }
        }
    }

    fn run_discard(&mut self, path: &str, is_untracked: bool, cx: &mut Context<Self>) {
        if self.block_discard_if_dirty_draft(path, cx) {
            return;
        }
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let path_owned = path.to_string();
        let path_run = path_owned.clone();
        self.begin_busy(
            self.language.t("Discarding changes...", "변경 사항 버리는 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    let patch = if is_untracked {
                        None
                    } else {
                        engine.discard_patch(&path_run).ok().filter(|p| {
                            !p.is_empty() && !p.contains('\u{fffd}') && p.len() <= 2 * 1024 * 1024
                        })
                    };
                    let recovery_id = engine.discard_file(&path_run, is_untracked)?;
                    hedgehog_core::Result::Ok((recovery_id, patch))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok((recovery_id, patch))) => {
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            if let Some((id, blob)) = recovery_id {
                                repo.undo.push(
                                    format!("Discard {path_owned}"),
                                    UndoActionKind::DiscardUntracked {
                                        file_path: path_owned.clone(),
                                        recovery_id: id,
                                        blob,
                                    },
                                );
                            } else if let Some(patch) = patch {
                                let branch = repo.summary.head_branch.clone();
                                let head_oid = repo.summary.head_oid.clone();
                                repo.undo.push(
                                    format!("Discard {path_owned}"),
                                    UndoActionKind::DiscardPatch {
                                        file_path: path_owned.clone(),
                                        patch,
                                        branch,
                                        head_oid,
                                    },
                                );
                            }
                            if !repo.is_path_dirty_draft(&path_owned, cx) {
                                repo.drafts.remove(&path_owned);
                            }
                            if repo
                                .active_file_diff
                                .as_ref()
                                .is_some_and(|d| d.path == path_owned)
                            {
                                repo.clear_file_selection();
                            }
                        }
                        app.refresh_working_tree_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Info,
                            format!("{} {path_owned}", app.language.t("Discarded", "변경 사항 버림")),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Discard failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Discard task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn stage_or_unstage_hunk(&mut self, hunk_idx: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.clone() else {
            return;
        };
        let staged = repo.active_diff_staged;
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let req = repo.file_request;
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    if staged {
                        engine.unstage_hunk(&diff, hunk_idx)?;
                    } else {
                        engine.stage_hunk(&diff, hunk_idx)?;
                    }
                    let updated = engine
                        .file_diff_with_old_path(&diff.path, diff.old_path.as_deref(), staged, false)
                        .ok();
                    hedgehog_core::Result::Ok(updated)
                })
                .await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(updated)) => {
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == root && r.file_request == req)
                        && let Some(u) = updated
                    {
                        repo.set_active_file_diff(Some(u));
                    }
                    app.refresh_working_tree_by_path(&root, cx);
                }
                Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Hunk action failed: {e}"), cx),
                Err(e) => app.notify_toast(ToastKind::Error, format!("Hunk task error: {e}"), cx),
            });
        })
        .detach();
    }

    pub fn discard_hunk(&mut self, hunk_idx: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else { return };
        let Some(diff) = repo.active_file_diff.clone() else {
            return;
        };
        let req = repo.file_request;
        if self.block_discard_if_dirty_draft(&diff.path, cx) {
            return;
        }
        self.ask_confirmation(
            DestructiveAction::Hunk {
                path: diff.path.clone(),
                index: hunk_idx,
                request: req,
                diff: Box::new(diff),
            },
            cx,
        );
    }

    fn run_discard_hunk(&mut self, diff: FileDiff, hunk_idx: usize, req: uuid::Uuid, cx: &mut Context<Self>) {
        if self.block_discard_if_dirty_draft(&diff.path, cx) {
            return;
        }
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    let patch = hedgehog_core::diff::build_hunk_patch(&diff, hunk_idx).ok();
                    engine.discard_hunk(&diff, hunk_idx)?;
                    let updated = engine.file_diff(&diff.path, false, false).ok();
                    hedgehog_core::Result::Ok((diff.path, patch, updated))
                })
                .await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok((file_path, patch, updated))) => {
                    if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                        if !repo.is_path_dirty_draft(&file_path, cx) {
                            repo.drafts.remove(&file_path);
                        }
                        if let Some(p) = patch {
                            let branch = repo.summary.head_branch.clone();
                            let head_oid = repo.summary.head_oid.clone();
                            repo.undo.push(
                                format!("Discard hunk {}", hunk_idx + 1),
                                UndoActionKind::DiscardPatch {
                                    file_path,
                                    patch: p,
                                    branch,
                                    head_oid,
                                },
                            );
                        }
                        repo.invalidate_blame();
                        if repo.file_request == req
                            && let Some(u) = updated
                        {
                            repo.set_active_file_diff(Some(u));
                        }
                    }
                    app.refresh_working_tree_by_path(&root, cx);
                    app.notify_toast(
                        ToastKind::Info,
                        match app.language {
                            crate::i18n::AppLanguage::En => format!("Discarded hunk #{}", hunk_idx + 1),
                            crate::i18n::AppLanguage::Ko => {
                                format!("구간 #{} 변경을 버렸습니다", hunk_idx + 1)
                            }
                        },
                        cx,
                    );
                }
                Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Discard hunk failed: {e}"), cx),
                Err(e) => app.notify_toast(ToastKind::Error, format!("Discard hunk task error: {e}"), cx),
            });
        })
        .detach();
    }

    pub fn stage_or_unstage_line(&mut self, hunk_idx: usize, line_idx: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.clone() else {
            return;
        };
        let staged = repo.active_diff_staged;
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let req = repo.file_request;
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    if staged {
                        engine.unstage_lines(&diff, hunk_idx, &[line_idx])?;
                    } else {
                        engine.stage_lines(&diff, hunk_idx, &[line_idx])?;
                    }
                    let updated = engine
                        .file_diff_with_old_path(&diff.path, diff.old_path.as_deref(), staged, false)
                        .ok();
                    hedgehog_core::Result::Ok(updated)
                })
                .await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(updated)) => {
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == root && r.file_request == req)
                        && let Some(u) = updated
                    {
                        repo.set_active_file_diff(Some(u));
                    }
                    app.refresh_working_tree_by_path(&root, cx);
                }
                Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Line action failed: {e}"), cx),
                Err(e) => app.notify_toast(ToastKind::Error, format!("Line task error: {e}"), cx),
            });
        })
        .detach();
    }

    // --- Commit & Undo/Redo ---

    pub fn toggle_amend_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut head_msg: Option<(String, String)> = None;
        let mut fetch_head: Option<(PathBuf, GitEngine)> = None;
        let mut unborn = false;
        if let Some(repo) = self.active_repo_mut() {
            if !repo.amend_commit && repo.summary.head_oid.is_none() {
                unborn = true;
            } else {
                repo.amend_commit = !repo.amend_commit;
                if repo.amend_commit {
                    if let Some(head_oid) = repo.summary.head_oid.clone() {
                        repo.amend_target = Some((repo.summary.head_branch.clone(), head_oid.clone()));
                        // Never fall back to `commits.first()` (which may be a filtered search hit).
                        if let Some(c) = repo.commits.find_by_oid(&head_oid) {
                            head_msg = Some((c.subject.clone(), c.body.clone()));
                        } else {
                            fetch_head = Some((repo.engine.repo_path.clone(), repo.engine.clone()));
                        }
                    } else {
                        repo.amend_commit = false;
                        repo.amend_target = None;
                        unborn = true;
                    }
                } else {
                    repo.amend_target = None;
                }
            }
        }
        if unborn {
            self.notify_toast(
                ToastKind::Info,
                self.language
                    .t("No commits yet to amend", "수정할 이전 커밋이 없습니다"),
                cx,
            );
            return;
        }
        if let Some((subject, body)) = head_msg {
            let cur_summary = self.commit_summary_input.read(cx).value().trim().to_string();
            let cur_body = self.commit_body_input.read(cx).value().trim().to_string();
            if cur_summary.is_empty() {
                self.commit_summary_input
                    .update(cx, |s, cx| s.set_value(subject, window, cx));
                if cur_body.is_empty() && !body.trim().is_empty() {
                    self.commit_body_input
                        .update(cx, |s, cx| s.set_value(body, window, cx));
                }
            }
        } else if let Some((root, engine)) = fetch_head {
            let rt = Arc::clone(&self.runtime);
            cx.spawn_in(window, async move |this, cx| {
                let res = rt.spawn_blocking(move || engine.head_commit_message()).await;
                if let Ok(Ok(Some((subject, body)))) = res {
                    let _ = this.update_in(cx, |app, window, cx| {
                        let still_active_amend = app
                            .active_repo()
                            .is_some_and(|r| r.engine.repo_path == root && r.amend_commit);
                        let cur_summary_empty = app.commit_summary_input.read(cx).value().trim().is_empty();
                        let cur_body_empty = app.commit_body_input.read(cx).value().trim().is_empty();
                        if still_active_amend && cur_summary_empty {
                            app.commit_summary_input
                                .update(cx, |s, cx| s.set_value(subject, window, cx));
                            if cur_body_empty && !body.trim().is_empty() {
                                app.commit_body_input
                                    .update(cx, |s, cx| s.set_value(body, window, cx));
                            }
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub fn commit_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw_summary = self.commit_summary_input.read(cx).value().to_string();
        let summary = raw_summary.trim().to_string();
        if summary.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language
                    .t("Please enter a commit message", "커밋 메시지를 입력해 주세요"),
                cx,
            );
            return;
        }
        let raw_body = self.commit_body_input.read(cx).value().to_string();
        let body = raw_body.trim().to_string();
        let full_msg = if body.is_empty() {
            summary.clone()
        } else {
            format!("{summary}\n\n{body}")
        };

        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let prev_oid = repo.summary.head_oid.clone().unwrap_or_default();
        let head_branch = repo.summary.head_branch.clone();
        let amend = repo.amend_commit;
        let amend_target = if amend {
            match repo.amend_target.clone() {
                Some(t) => Some(t),
                None if !prev_oid.is_empty() => Some((head_branch.clone(), prev_oid.clone())),
                None => {
                    self.notify_toast(
                        ToastKind::Error,
                        self.language
                            .t("No HEAD commit available to amend", "수정할 HEAD 커밋이 없습니다"),
                        cx,
                    );
                    return;
                }
            }
        } else {
            None
        };
        let expected_head_branch = head_branch.clone();
        let expected_head_oid = repo.summary.head_oid.clone();
        let sign = repo.sign_commit;

        self.begin_busy(self.language.t("Creating commit...", "커밋 생성 중..."), cx);
        let rt = Arc::clone(&self.runtime);
        let msg_for_git = full_msg.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    if !amend {
                        let (live_branch, live_oid) = engine.head_snapshot();
                        if live_branch != expected_head_branch || live_oid != expected_head_oid {
                            return Err(hedgehog_core::HedgehogError::InvalidOperation(
                                "HEAD or branch changed externally. Review the updated branch before committing."
                                    .into(),
                            ));
                        }
                    }
                    let expected = amend_target
                        .as_ref()
                        .map(|(br, oid)| (br.as_deref(), oid.as_str()));
                    engine.commit_with_amend_guard(&msg_for_git, expected, sign)?;
                    let new_oid = engine
                        .run_git(&["rev-parse", "HEAD"])
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    Ok::<String, hedgehog_core::HedgehogError>(new_oid)
                })
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(new_oid)) => {
                        let is_active_tab = app.active_repo().is_some_and(|r| r.engine.repo_path == root);
                        let (cur_summary, cur_body) = if is_active_tab {
                            (
                                Some(app.commit_summary_input.read(cx).value().to_string()),
                                Some(app.commit_body_input.read(cx).value().to_string()),
                            )
                        } else {
                            (None, None)
                        };
                        let mut clear_summary_input = false;
                        let mut clear_body_input = false;
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            if amend {
                                repo.undo.clear();
                            } else if !prev_oid.is_empty() {
                                repo.undo.push(
                                    format!("Commit '{summary}'"),
                                    UndoActionKind::Commit {
                                        branch: head_branch,
                                        prev_oid,
                                        commit_oid: new_oid,
                                        message: full_msg,
                                    },
                                );
                            }
                            repo.amend_commit = false;
                            repo.amend_target = None;
                            // Only clear each draft field if the user did not type a new message
                            // while Commit/Amend was executing in the background.
                            if let Some(ref cur) = cur_summary {
                                if cur == &raw_summary {
                                    repo.draft_commit_summary.clear();
                                    clear_summary_input = true;
                                } else {
                                    repo.draft_commit_summary.clone_from(cur);
                                }
                            } else if repo.draft_commit_summary == raw_summary {
                                repo.draft_commit_summary.clear();
                            }
                            if let Some(ref cur) = cur_body {
                                if cur == &raw_body {
                                    repo.draft_commit_body.clear();
                                    clear_body_input = true;
                                } else {
                                    repo.draft_commit_body.clone_from(cur);
                                }
                            } else if repo.draft_commit_body == raw_body {
                                repo.draft_commit_body.clear();
                            }
                            // Preserve unsaved editor drafts (committing reads the index, never overwriting worktree edits).
                            repo.retain_unsaved_drafts(cx);
                            repo.clear_file_selection();
                        }
                        if clear_summary_input {
                            app.commit_summary_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        if clear_body_input {
                            app.commit_body_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            format!("{}: {summary}", app.language.t("Committed", "커밋 완료")),
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(ToastKind::Error, format!("Commit failed: {e}"), cx);
                    }
                    Err(e) => {
                        app.notify_toast(ToastKind::Error, format!("Commit task error: {e}"), cx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn undo_last(&mut self, cx: &mut Context<Self>) {
        self.replay_undo_async(false, cx);
    }

    pub fn redo_last(&mut self, cx: &mut Context<Self>) {
        self.replay_undo_async(true, cx);
    }

    fn replay_undo_async(&mut self, redo: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let Some(entry) = repo.undo.peek(redo) else {
            let msg = if redo {
                self.language.t("Nothing to redo", "다시 실행할 작업이 없습니다")
            } else {
                self.language.t("Nothing to undo", "실행 취소할 작업이 없습니다")
            };
            self.notify_toast(ToastKind::Info, msg, cx);
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let entry_id = entry.id;
        let action = entry.action.clone();
        let label = if redo {
            self.language.t("Redoing...", "다시 실행 중...")
        } else {
            self.language.t("Undoing...", "실행 취소 중...")
        };
        self.begin_busy(label, cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || action.replay(&engine, redo)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(())) => {
                        let report = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == root)
                            .and_then(|r| {
                                r.retain_unsaved_drafts(cx);
                                r.undo.commit_replayed(redo, entry_id)
                            })
                            .unwrap_or_else(|| {
                                if redo {
                                    app.language.t("Redone", "다시 실행 완료").into()
                                } else {
                                    app.language.t("Undone", "실행 취소 완료").into()
                                }
                            });
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(ToastKind::Success, report, cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, e.to_string(), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Undo task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    // --- Branches, Merge, Rebase, Cherry-pick, Revert, Reset, Tags ---

    pub fn checkout_ref(&mut self, target: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let repo_path = repo.engine.repo_path.clone();
        let from_oid = repo.summary.head_oid.clone();
        let from_ref = repo
            .summary
            .head_branch
            .clone()
            .or_else(|| from_oid.clone())
            .unwrap_or_else(|| "HEAD".into());
        let target_owned = target.to_string();
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Checking out {target_owned}..."),
            crate::i18n::AppLanguage::Ko => format!("{target_owned} 체크아웃 중..."),
        };

        let overlay_tok = self.push_overlay_loading(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let t_run = target_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    engine.checkout(&t_run)?;
                    let to_oid = engine
                        .run_git(&["rev-parse", "HEAD"])
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    hedgehog_core::Result::Ok(to_oid)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);
                match res {
                    Ok(Ok(to_oid)) => {
                        if let Some(repo) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == repo_path)
                        {
                            repo.undo.push(
                                format!("Checkout {target_owned}"),
                                UndoActionKind::Checkout {
                                    from_ref,
                                    to_ref: target_owned.clone(),
                                    from_oid,
                                    to_oid,
                                },
                            );
                        }
                        app.refresh_repo_by_path(&repo_path, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => format!("Checked out {target_owned}"),
                                crate::i18n::AppLanguage::Ko => {
                                    format!("{target_owned} 체크아웃 완료")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Checkout failed", "체크아웃 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn create_branch(&mut self, name: &str, from_ref: Option<&str>, cx: &mut Context<Self>) {
        let name = name.trim().to_string();
        if name.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language
                    .t("Please enter a branch name", "브랜치 이름을 입력해 주세요"),
                cx,
            );
            return;
        }
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let from_owned = from_ref.map(str::to_string);
        self.modal = ModalKind::None;
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Creating branch '{name}'..."),
            crate::i18n::AppLanguage::Ko => format!("'{name}' 브랜치 생성 중..."),
        };
        let overlay_tok = self.push_overlay_loading(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let n_run = name.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.create_branch(&n_run, from_owned.as_deref(), true))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);
                match res {
                    Ok(Ok(_)) => {
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            repo.undo.clear();
                        }
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => {
                                    format!("Created & checked out '{name}'")
                                }
                                crate::i18n::AppLanguage::Ko => {
                                    format!("'{name}' 브랜치를 생성하고 체크아웃했습니다")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Branch failed", "브랜치 생성 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn rename_branch(
        &mut self,
        root: &std::path::Path,
        old_name: &str,
        new_name: &str,
        cx: &mut Context<Self>,
    ) {
        let new_trimmed = new_name.trim().to_string();
        if new_trimmed.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language
                    .t("Please enter a new branch name", "새 브랜치 이름을 입력해 주세요"),
                cx,
            );
            return;
        }
        if new_trimmed == old_name {
            self.modal = ModalKind::None;
            cx.notify();
            return;
        }
        let Some(engine) = self
            .open_repos
            .iter()
            .find(|r| r.engine.repo_path == root)
            .map(|r| r.engine.clone())
        else {
            return;
        };
        let repo_path = root.to_path_buf();
        let old_owned = old_name.to_string();
        self.modal = ModalKind::None;
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Renaming branch '{old_owned}'..."),
                crate::i18n::AppLanguage::Ko => format!("'{old_owned}' 브랜치 이름 변경 중..."),
            },
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        let old_run = old_owned.clone();
        let new_run = new_trimmed.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.rename_branch(&old_run, &new_run))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(())) => {
                        if let Some(repo) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == repo_path)
                        {
                            repo.undo.clear();
                        }
                        app.refresh_repo_by_path(&repo_path, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => {
                                    format!("Renamed branch '{old_owned}' → '{new_trimmed}'")
                                }
                                crate::i18n::AppLanguage::Ko => {
                                    format!("'{old_owned}' 브랜치 이름을 '{new_trimmed}'(으)로 변경했습니다")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!(
                            "{}: {e}",
                            app.language.t("Rename branch failed", "브랜치 이름 변경 실패")
                        ),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn delete_branch(&mut self, name: &str, force: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let repo_path = repo.engine.repo_path.clone();
        let name_owned = name.to_string();
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Deleting branch '{name_owned}'..."),
                crate::i18n::AppLanguage::Ko => format!("'{name_owned}' 브랜치 삭제 중..."),
            },
            cx,
        );

        let rt = Arc::clone(&self.runtime);
        let n_run = name_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.delete_branch_with_metadata(&n_run, force))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(deleted)) => {
                        if let Some(repo) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == repo_path)
                        {
                            repo.undo.push(
                                format!("Delete branch '{name_owned}'"),
                                UndoActionKind::DeleteBranch {
                                    branch_name: name_owned.clone(),
                                    branch_oid: deleted.oid,
                                    force,
                                    config_entries: deleted.config_entries,
                                },
                            );
                        }
                        app.refresh_repo_by_path(&repo_path, cx);
                        app.notify_toast(
                            ToastKind::Info,
                            match app.language {
                                crate::i18n::AppLanguage::En => {
                                    format!("Deleted branch '{name_owned}' (Undo available)")
                                }
                                crate::i18n::AppLanguage::Ko => {
                                    format!("'{name_owned}' 브랜치를 삭제했습니다 (실행 취소 가능)")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        let msg = e.to_string();
                        let lower = msg.to_ascii_lowercase();
                        // Offer an explicit 2nd confirmation to force-delete (`-D`) unmerged branches.
                        if !force && (lower.contains("not fully merged") || lower.contains("git branch -d")) {
                            app.modal = ModalKind::Confirm {
                                root: repo_path.clone(),
                                action: DestructiveAction::DeleteBranch {
                                    name: name_owned,
                                    force: true,
                                },
                            };
                            cx.notify();
                        } else {
                            app.notify_toast(
                                ToastKind::Error,
                                format!(
                                    "{}: {msg}",
                                    app.language.t("Delete branch failed", "브랜치 삭제 실패")
                                ),
                                cx,
                            );
                        }
                    }
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn merge_branch(&mut self, branch: &str, cx: &mut Context<Self>) {
        self.modal = ModalKind::None;
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let branch_ref = branch.to_string();
        let branch_display = branch_ref
            .strip_prefix("refs/heads/")
            .or_else(|| branch_ref.strip_prefix("refs/remotes/"))
            .unwrap_or(&branch_ref)
            .to_string();
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Merging '{branch_display}'..."),
            crate::i18n::AppLanguage::Ko => format!("'{branch_display}' 병합 중..."),
        };
        let overlay_tok = self.push_overlay_loading(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let b_run = branch_ref;
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.merge(&b_run, false)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);
                if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                    repo.undo.clear();
                }
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(
                        ToastKind::Success,
                        match app.language {
                            crate::i18n::AppLanguage::En => format!("Merged '{branch_display}'"),
                            crate::i18n::AppLanguage::Ko => {
                                format!("'{branch_display}' 병합을 완료했습니다")
                            }
                        },
                        cx,
                    ),
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        match app.language {
                            crate::i18n::AppLanguage::En => {
                                format!("Merge conflict or error ({branch_display}): {e}")
                            }
                            crate::i18n::AppLanguage::Ko => {
                                format!("병합 충돌 또는 오류 ({branch_display}): {e}")
                            }
                        },
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn cherry_pick_commit(&mut self, oid: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let oid_owned = oid.to_string();
        let short = oid_owned[..7.min(oid_owned.len())].to_string();
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Cherry-picking {short}..."),
            crate::i18n::AppLanguage::Ko => format!("{short} 체리픽 중..."),
        };
        let overlay_tok = self.push_overlay_loading(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.cherry_pick(&oid_owned)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);
                if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                    repo.undo.clear();
                }
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(
                        ToastKind::Success,
                        match app.language {
                            crate::i18n::AppLanguage::En => format!("Cherry-picked {short}"),
                            crate::i18n::AppLanguage::Ko => format!("{short} 체리픽 완료"),
                        },
                        cx,
                    ),
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Cherry-pick failed", "체리픽 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn revert_commit(&mut self, oid: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let oid_owned = oid.to_string();
        let short = oid_owned[..7.min(oid_owned.len())].to_string();
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Reverting {short}..."),
            crate::i18n::AppLanguage::Ko => format!("{short} 리버트 중..."),
        };
        let overlay_tok = self.push_overlay_loading(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.revert_commit(&oid_owned)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);
                if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                    repo.undo.clear();
                }
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(
                        ToastKind::Success,
                        match app.language {
                            crate::i18n::AppLanguage::En => format!("Reverted {short}"),
                            crate::i18n::AppLanguage::Ko => format!("{short} 리버트 완료"),
                        },
                        cx,
                    ),
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Revert failed", "리버트 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn continue_repo_operation(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let state = repo.summary.state;
        if state == hedgehog_core::RepoState::Rebasing {
            self.rebase_control("continue", cx);
            return;
        }
        if repo.status.has_conflicts() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Resolve and stage all conflicted files before continuing",
                    "계속하기 전에 모든 충돌 파일을 해결하고 스테이징해 주세요",
                ),
                cx,
            );
            return;
        }
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let label = match state {
            hedgehog_core::RepoState::Merging => self.language.t("Completing merge...", "병합 완료 중..."),
            hedgehog_core::RepoState::CherryPicking => self
                .language
                .t("Continuing cherry-pick...", "체리픽 계속 진행 중..."),
            hedgehog_core::RepoState::Reverting => {
                self.language.t("Continuing revert...", "리버트 계속 진행 중...")
            }
            _ => return,
        };
        self.begin_busy(label, cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || match state {
                    hedgehog_core::RepoState::Merging => engine.merge_continue(),
                    hedgehog_core::RepoState::CherryPicking => engine.cherry_pick_continue(),
                    hedgehog_core::RepoState::Reverting => engine.revert_continue(),
                    _ => Ok(String::new()),
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            repo.undo.clear();
                        }
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            app.language.t("Operation completed", "작업을 완료했습니다"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(ToastKind::Error, format!("Continue failed: {e}"), cx);
                    }
                    Err(e) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn abort_repo_operation(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let state = repo.summary.state;
        if state == hedgehog_core::RepoState::Rebasing {
            self.rebase_control("abort", cx);
            return;
        }
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let label = match state {
            hedgehog_core::RepoState::Merging => self.language.t("Aborting merge...", "병합 중단 중..."),
            hedgehog_core::RepoState::CherryPicking => {
                self.language.t("Aborting cherry-pick...", "체리픽 중단 중...")
            }
            hedgehog_core::RepoState::Reverting => self.language.t("Aborting revert...", "리버트 중단 중..."),
            _ => return,
        };
        self.begin_busy(label, cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || match state {
                    hedgehog_core::RepoState::Merging => engine.merge_abort(),
                    hedgehog_core::RepoState::CherryPicking => engine.cherry_pick_abort(),
                    hedgehog_core::RepoState::Reverting => engine.revert_abort(),
                    _ => Ok(()),
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        if let Some(r) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            r.conflict_request = uuid::Uuid::new_v4();
                            r.finish_conflict_operation_preserving_unsaved();
                            r.retain_unsaved_drafts(cx);
                            r.clear_file_selection();
                            if r.workspace_view == WorkspaceView::MergeConflict && r.active_conflict.is_none()
                            {
                                r.workspace_view = WorkspaceView::FileStatus;
                            }
                        }
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Info,
                            app.language
                                .t("Operation aborted cleanly", "작업을 안전하게 중단했습니다"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        // Preserve conflict resolution drafts when abort fails so user work is not lost.
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(ToastKind::Error, format!("Abort failed: {e}"), cx);
                    }
                    Err(e) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn reset_to_commit(&mut self, oid: &str, mode: ResetMode, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let Some(prev_oid) = repo.summary.head_oid.clone() else {
            self.notify_toast(ToastKind::Error, "Cannot reset without a known HEAD", cx);
            return;
        };
        let branch = repo.summary.head_branch.clone();
        match mode {
            ResetMode::Hard => self.ask_confirmation(
                DestructiveAction::HardReset {
                    oid: oid.into(),
                    prev_oid,
                    branch,
                },
                cx,
            ),
            ResetMode::Mixed => self.ask_confirmation(
                DestructiveAction::MixedReset {
                    oid: oid.into(),
                    prev_oid,
                    branch,
                },
                cx,
            ),
            ResetMode::Soft => self.run_reset(oid, mode, prev_oid, branch, cx),
        }
    }

    fn run_reset(
        &mut self,
        oid: &str,
        mode: ResetMode,
        prev_oid: String,
        branch: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let repo_path = repo.engine.repo_path.clone();
        let oid_owned = oid.to_string();
        let short = oid_owned[..7.min(oid_owned.len())].to_string();
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Resetting ({mode:?}) to {short}..."),
            crate::i18n::AppLanguage::Ko => format!("{short}로 리셋({mode:?}) 중..."),
        };
        let overlay_tok = self.push_overlay_loading(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let oid_run = oid_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    let prev_index_tree = engine.reset_from(&prev_oid, &branch, &oid_run, mode)?;
                    hedgehog_core::Result::Ok((prev_oid, branch, prev_index_tree))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.pop_overlay_loading(overlay_tok);
                match res {
                    Ok(Ok((prev_oid, branch, prev_index_tree))) => {
                        if mode == ResetMode::Hard {
                            if let Some(repo) = app
                                .open_repos
                                .iter_mut()
                                .find(|r| r.engine.repo_path == repo_path)
                            {
                                repo.undo = UndoManager::new();
                                repo.retain_unsaved_drafts(cx);
                                repo.finish_conflict_operation_preserving_unsaved();
                                if repo.workspace_view == WorkspaceView::MergeConflict
                                    && repo.active_conflict.is_none()
                                {
                                    repo.workspace_view = WorkspaceView::FileStatus;
                                }
                                repo.clear_file_selection();
                            }
                        } else if let Some(repo) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == repo_path)
                        {
                            repo.undo.push(
                                format!("Reset ({mode:?}) to {short}"),
                                UndoActionKind::Reset {
                                    branch,
                                    mode,
                                    prev_oid,
                                    target_oid: oid_owned,
                                    prev_index_tree,
                                },
                            );
                        }
                        app.refresh_repo_by_path(&repo_path, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => format!("Reset ({mode:?}) completed"),
                                crate::i18n::AppLanguage::Ko => format!("리셋({mode:?}) 완료"),
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Reset failed", "리셋 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn create_tag(&mut self, name: &str, oid: &str, msg: Option<&str>, cx: &mut Context<Self>) {
        let name_owned = name.trim().to_string();
        if name_owned.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language
                    .t("Please enter a tag name", "태그 이름을 입력해 주세요"),
                cx,
            );
            return;
        }
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let oid_owned = oid.to_string();
        let msg_owned = msg.map(str::to_string);
        self.modal = ModalKind::None;
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Creating tag '{name_owned}'..."),
                crate::i18n::AppLanguage::Ko => format!("'{name_owned}' 태그 생성 중..."),
            },
            cx,
        );

        let rt = Arc::clone(&self.runtime);
        let n_run = name_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.create_tag(&n_run, &oid_owned, msg_owned.as_deref()))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => format!("Created tag '{name_owned}'"),
                                crate::i18n::AppLanguage::Ko => {
                                    format!("'{name_owned}' 태그를 생성했습니다")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Tag failed", "태그 생성 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn delete_tag(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let name_owned = name.to_string();
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Deleting tag '{name_owned}'..."),
                crate::i18n::AppLanguage::Ko => format!("'{name_owned}' 태그 삭제 중..."),
            },
            cx,
        );

        let rt = Arc::clone(&self.runtime);
        let n_run = name_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.delete_tag(&n_run)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Info,
                            match app.language {
                                crate::i18n::AppLanguage::En => format!("Deleted tag '{name_owned}'"),
                                crate::i18n::AppLanguage::Ko => {
                                    format!("'{name_owned}' 태그를 삭제했습니다")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Delete tag failed", "태그 삭제 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    // --- Network: Fetch / Pull / Push ---

    pub fn fetch_all(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        self.begin_busy(
            self.language
                .t("Fetching all remotes...", "모든 원격 저장소 Fetch 중..."),
            cx,
        );

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.fetch_all()).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            app.language
                                .t("Fetched all remotes", "모든 원격 저장소를 Fetch했습니다"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Fetch failed", "Fetch 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Fetch task error", "Fetch 작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn pull_current(&mut self, mode: PullMode, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Pulling ({mode:?})..."),
                crate::i18n::AppLanguage::Ko => format!("Pull 진행 중 ({mode:?})..."),
            },
            cx,
        );

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.pull(mode)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                    repo.undo.clear();
                }
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(
                        ToastKind::Success,
                        app.language.t("Pull completed", "Pull 완료"),
                        cx,
                    ),
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Pull failed", "Pull 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Pull task error", "Pull 작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn update_repo_config(
        &mut self,
        root: &std::path::Path,
        success: &'static str,
        operation: impl FnOnce(&GitEngine) -> hedgehog_core::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo().filter(|r| r.engine.repo_path == root) else {
            return;
        };
        let engine = repo.engine.clone();
        let root_owned = root.to_path_buf();
        self.modal = ModalKind::None;
        let label = self
            .language
            .t("Updating repository settings...", "저장소 설정 변경 중...");
        self.begin_busy(label, cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || operation(&engine)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.refresh_repo_by_path(&root_owned, cx);
                match res {
                    Ok(Ok(())) => app.notify_toast(ToastKind::Success, success, cx),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, e.to_string(), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, e.to_string(), cx),
                }
            });
        })
        .detach();
    }

    pub fn open_add_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let name = if repo.remotes.is_empty() { "origin" } else { "" };
        let root = repo.engine.repo_path.clone();
        self.open_input_modal(ModalKind::AddRemote { root }, name, "", window, cx);
    }

    pub fn confirm_remove_remote(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(remote) = self
            .active_repo()
            .and_then(|r| r.remotes.iter().find(|remote| remote.name == name))
        {
            self.ask_confirmation(DestructiveAction::RemoveRemote(remote.clone()), cx);
        }
    }

    pub fn open_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else { return };
        let Some(head) = repo.refs.iter().find(|r| r.is_current) else {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Check out a branch with a commit first.",
                    "먼저 커밋이 있는 브랜치를 체크아웃하세요.",
                ),
                cx,
            );
            return;
        };
        if repo.remotes.is_empty() {
            self.open_add_remote(window, cx);
            return;
        }
        let branch = head.full_name.trim_start_matches("refs/heads/").to_owned();
        let target = head.push_branch.clone().unwrap_or_else(|| branch.clone());
        let remote = head
            .push_remote
            .clone()
            .filter(|name| repo.remotes.iter().any(|r| r.name == *name))
            .or_else(|| (repo.remotes.len() == 1).then(|| repo.remotes[0].name.clone()));
        let mut remote_oids = std::collections::BTreeMap::new();
        for r in &repo.refs {
            if r.kind == hedgehog_core::RefKind::RemoteBranch {
                for rem in &repo.remotes {
                    let prefix = format!("refs/remotes/{}/", rem.name);
                    if let Some(br_name) = r.full_name.strip_prefix(&prefix) {
                        remote_oids.insert(
                            (rem.name.clone(), br_name.to_string()),
                            r.target_ref_oid().to_string(),
                        );
                        break;
                    }
                }
            }
        }
        let modal = ModalKind::Push {
            root: repo.engine.repo_path.clone(),
            branch,
            remote,
            track: head.upstream.is_none(),
            force_with_lease: false,
            remote_oids: Arc::new(remote_oids),
        };
        self.open_input_modal(modal, &target, "", window, cx);
    }

    pub fn clear_push_tag_filter_cache(&mut self) {
        self.push_tag_filter_query.clear();
        self.push_tag_filtered_indices = None;
    }

    /// Recomputes cached filtered tag indices only when the Push Tag search query changes,
    /// avoiding O(N) tag cloning and lowercasing on every render frame.
    pub fn sync_push_tag_filter(&mut self, cx: &App) {
        let query = self.modal_primary_input.read(cx).value().trim().to_lowercase();
        if query == self.push_tag_filter_query {
            return;
        }
        self.push_tag_filter_query = query.clone();
        let ModalKind::PushTag { ref tags, .. } = self.modal else {
            self.push_tag_filtered_indices = None;
            return;
        };
        self.push_tag_filtered_indices = filter_push_tag_indices(tags, &query);
        self.push_tag_scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
    }

    pub fn is_selected_push_tag_visible(&self) -> bool {
        let ModalKind::PushTag {
            selected_idx,
            tag_full_ref: Some(ref selected_ref),
            ref tags,
            ..
        } = self.modal
        else {
            return false;
        };
        is_push_tag_index_visible(
            tags,
            self.push_tag_filtered_indices.as_deref(),
            selected_idx,
            selected_ref,
        )
    }

    /// Pressing Enter in the Push Tag search input never pushes immediately.
    /// Instead it updates the filter and selects an unambiguous matching tag so the user
    /// can verify the target and explicitly click Push Tag.
    pub fn handle_push_tag_search_enter(&mut self, cx: &mut Context<Self>) {
        self.sync_push_tag_filter(cx);
        let raw_query = self.modal_primary_input.read(cx).value().trim().to_string();
        let query = self.push_tag_filter_query.clone();
        let filtered = self.push_tag_filtered_indices.clone();
        if let ModalKind::PushTag {
            ref tags,
            ref mut selected_idx,
            ref mut tag_full_ref,
            ref mut tag_name,
            ref mut tag_oid,
            ..
        } = self.modal
            && let Some(idx) = resolve_push_tag_enter_selection(tags, filtered.as_deref(), &raw_query, &query)
            && let Some(entry) = tags.get(idx)
        {
            *selected_idx = Some(idx);
            *tag_full_ref = Some(entry.full_ref.clone());
            *tag_name = Some(entry.name.clone());
            *tag_oid = Some(entry.oid.clone());
        }
        cx.notify();
    }

    pub fn open_push_tag(
        &mut self,
        tag_full_ref: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo() else { return };
        if repo.remotes.is_empty() {
            self.open_add_remote(window, cx);
            return;
        }
        let remote = repo
            .refs
            .iter()
            .find(|r| r.is_current)
            .and_then(|head| head.push_remote.clone())
            .filter(|name| repo.remotes.iter().any(|r| r.name == *name))
            .or_else(|| {
                repo.remotes
                    .iter()
                    .find(|r| r.name == "origin")
                    .map(|r| r.name.clone())
            })
            .or_else(|| (repo.remotes.len() == 1).then(|| repo.remotes[0].name.clone()));
        // Reuse background-precomputed PushTagEntry Arc (O(1) on UI thread even with 50k+ tags).
        let tags = Arc::clone(&repo.cached_push_tags);
        let selected_idx = resolve_initial_push_tag_selection(&tags, tag_full_ref.as_deref());
        let (sel_full, sel_name, sel_oid) = match selected_idx.and_then(|i| tags.get(i)) {
            Some(entry) => (
                Some(entry.full_ref.clone()),
                Some(entry.name.clone()),
                Some(entry.oid.clone()),
            ),
            None => (None, None, None),
        };
        let modal = ModalKind::PushTag {
            root: repo.engine.repo_path.clone(),
            selected_idx,
            tag_full_ref: sel_full,
            tag_name: sel_name,
            tag_oid: sel_oid,
            tags,
            remote,
        };
        self.clear_push_tag_filter_cache();
        self.open_input_modal(modal, "", "", window, cx);
    }

    pub fn push_tag_confirm(&mut self, cx: &mut Context<Self>) {
        self.sync_push_tag_filter(cx);
        if !self.is_selected_push_tag_visible() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Select a visible tag from the filtered list before pushing.",
                    "검색 결과에 표시된 태그를 선택한 뒤 푸시해 주세요.",
                ),
                cx,
            );
            return;
        }
        let ModalKind::PushTag {
            root,
            tag_full_ref: Some(tag_full_ref),
            tag_name,
            tag_oid: Some(tag_oid),
            remote: Some(remote),
            ..
        } = self.modal.clone()
        else {
            return;
        };
        let Some(repo) = self.active_repo().filter(|r| r.engine.repo_path == root) else {
            return;
        };
        let display_name = tag_name.unwrap_or_else(|| {
            tag_full_ref
                .strip_prefix("refs/tags/")
                .unwrap_or(&tag_full_ref)
                .to_string()
        });
        let engine = repo.engine.clone();
        self.modal = ModalKind::None;
        self.clear_push_tag_filter_cache();
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Pushing tag {display_name} to {remote}..."),
                crate::i18n::AppLanguage::Ko => {
                    format!("태그 {display_name}을(를) {remote}(으)로 Push 중...")
                }
            },
            cx,
        );
        let full_run = tag_full_ref;
        let oid_run = tag_oid;
        let remote_run = remote.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.push_tag_checked(&remote_run, &full_run, &oid_run))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(
                        ToastKind::Success,
                        match app.language {
                            crate::i18n::AppLanguage::En => {
                                format!("Pushed tag {display_name} to {remote}")
                            }
                            crate::i18n::AppLanguage::Ko => {
                                format!("태그 {display_name}을(를) {remote}(으)로 푸시했습니다")
                            }
                        },
                        cx,
                    ),
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Tag push failed", "태그 푸시 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!(
                            "{}: {e}",
                            app.language.t("Tag push task error", "태그 푸시 작업 오류")
                        ),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn push_current(&mut self, cx: &mut Context<Self>) {
        let ModalKind::Push {
            root,
            branch,
            remote: Some(remote),
            track,
            force_with_lease,
            remote_oids,
        } = self.modal.clone()
        else {
            return;
        };
        let Some(repo) = self.active_repo().filter(|r| r.engine.repo_path == root) else {
            return;
        };
        let engine = repo.engine.clone();
        let target = self.modal_primary_input.read(cx).value().trim().to_owned();
        if target.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter a destination branch name",
                    "대상 브랜치 이름을 입력해 주세요",
                ),
                cx,
            );
            return;
        }
        let expected_remote_oid = remote_oids.get(&(remote.clone(), target.clone())).cloned();
        self.modal = ModalKind::None;
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Pushing to {remote}..."),
                crate::i18n::AppLanguage::Ko => format!("{remote}(으)로 Push 중..."),
            },
            cx,
        );

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    engine.push_branch_with_options(
                        &remote,
                        &branch,
                        &target,
                        track,
                        force_with_lease,
                        expected_remote_oid.as_deref(),
                    )
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(
                        ToastKind::Success,
                        if force_with_lease {
                            app.language.t(
                                "Force push (--force-with-lease) succeeded",
                                "강제 푸시(--force-with-lease) 완료",
                            )
                        } else {
                            app.language.t("Push succeeded", "Push 완료")
                        },
                        cx,
                    ),
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Push failed", "Push 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Push task error", "Push 작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn save_signing_config(&mut self, cx: &mut Context<Self>) {
        let ModalKind::ConfigureSigning {
            root,
            enabled,
            format,
        } = self.modal.clone()
        else {
            return;
        };
        let key_raw = self.modal_primary_input.read(cx).value().trim().to_string();
        let key = (!key_raw.is_empty()).then_some(key_raw);
        let msg = self
            .language
            .t("Commit signing settings updated", "커밋 서명 설정을 저장했습니다");
        let Some(repo) = self.active_repo().filter(|r| r.engine.repo_path == root) else {
            return;
        };
        let engine = repo.engine.clone();
        self.modal = ModalKind::None;
        let label = self
            .language
            .t("Updating repository settings...", "저장소 설정 변경 중...");
        self.begin_busy(label, cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.configure_signing(enabled, &format, key.as_deref()))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(())) => {
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            repo.sign_commit = enabled;
                        }
                        app.notify_toast(ToastKind::Success, msg, cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, e.to_string(), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, e.to_string(), cx),
                }
                app.refresh_repo_by_path(&root, cx);
            });
        })
        .detach();
    }

    // --- 3-Way Merge Conflict Editor ---

    pub fn open_merge_conflict(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        // Fast path: returning to the already-open conflict file preserves all unsaved edits.
        if repo.active_conflict.as_ref().is_some_and(|cf| cf.path == path) {
            repo.conflict_request = uuid::Uuid::new_v4();
            repo.workspace_view = WorkspaceView::MergeConflict;
            cx.notify();
            return;
        }
        // Preserve any unsaved resolutions on the previously active conflict file before switching.
        if let Some(prev) = repo.active_conflict.take()
            && conflict_has_unsaved_edits(&prev)
        {
            repo.conflict_drafts.insert(prev.path.clone(), prev);
        }
        // Clone saved draft instead of removing it prematurely so a failed disk read never drops it.
        let saved_draft = repo.conflict_drafts.get(path).cloned();
        let req_id = uuid::Uuid::new_v4();
        repo.conflict_request = req_id;
        let repo_root = repo.engine.repo_path.clone();
        let path_owned = path.to_string();
        let path_for_apply = path_owned.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let root_read = repo_root.clone();
            let res = rt
                .spawn_blocking(move || {
                    let fresh_res = load_conflict_file(&root_read, &path_owned);
                    reconcile_reopened_conflict_draft(saved_draft, fresh_res)
                })
                .await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok((cf, disk_changed))) => {
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == repo_root && r.conflict_request == req_id)
                    {
                        repo.conflict_drafts.remove(&path_for_apply);
                        repo.active_conflict = Some(cf);
                        repo.rebuild_conflict_preview();
                        repo.workspace_view = WorkspaceView::MergeConflict;
                    }
                    if disk_changed {
                        app.notify_toast(
                            ToastKind::Info,
                            app.language.t(
                                "File changed on disk; your unsaved conflict draft was preserved. Use Reload to discard draft and load disk changes.",
                                "디스크의 파일이 외부에서 변경되었지만 저장하지 않은 충돌 해결 초안을 유지했습니다. 디스크 내용으로 교체하려면 다시 불러오기를 누르세요.",
                            ),
                            cx,
                        );
                    }
                    cx.notify();
                }
                Ok(Err(e)) => {
                    if app
                        .open_repos
                        .iter()
                        .any(|r| r.engine.repo_path == repo_root && r.conflict_request == req_id)
                    {
                        app.notify_toast(ToastKind::Error, format!("Cannot open conflict file: {e}"), cx);
                    }
                }
                Err(e) => app.notify_toast(ToastKind::Error, format!("Conflict task error: {e}"), cx),
            });
        })
        .detach();
    }

    /// Explicitly discards any unsaved conflict resolution draft for the currently open conflict
    /// file and reloads it fresh from disk (or returns to File Status if conflict markers are gone).
    pub fn reload_active_conflict_from_disk(&mut self, cx: &mut Context<Self>) {
        let Some((path, has_edits)) = self.active_repo().and_then(|repo| {
            let cf = repo.active_conflict.as_ref()?;
            Some((cf.path.clone(), conflict_has_unsaved_edits(cf)))
        }) else {
            return;
        };
        if has_edits {
            self.ask_confirmation(DestructiveAction::ReloadConflictFile { path }, cx);
            return;
        }
        self.execute_reload_active_conflict_from_disk(cx);
    }

    fn execute_reload_active_conflict_from_disk(&mut self, cx: &mut Context<Self>) {
        let Some((repo_root, path, req_id)) = self.active_repo_mut().and_then(|repo| {
            let path = repo.active_conflict.as_ref()?.path.clone();
            let req_id = uuid::Uuid::new_v4();
            repo.conflict_request = req_id;
            Some((repo.engine.repo_path.clone(), path, req_id))
        }) else {
            return;
        };
        let path_for_apply = path.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let root_read = repo_root.clone();
            let res = rt
                .spawn_blocking(move || load_conflict_file(&root_read, &path))
                .await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(cf)) => {
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == repo_root && r.conflict_request == req_id)
                    {
                        repo.conflict_drafts.remove(&path_for_apply);
                        repo.active_conflict = Some(cf);
                        repo.rebuild_conflict_preview();
                    }
                    cx.notify();
                }
                Ok(Err(e)) => {
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == repo_root && r.conflict_request == req_id)
                    {
                        repo.conflict_drafts.remove(&path_for_apply);
                        repo.active_conflict = None;
                        repo.conflict_output_lines = Arc::new(Vec::new());
                        repo.workspace_view = WorkspaceView::FileStatus;
                    }
                    app.notify_toast(ToastKind::Info, format!("Conflict draft discarded: {e}"), cx);
                    cx.notify();
                }
                Err(e) => app.notify_toast(ToastKind::Error, format!("Conflict reload error: {e}"), cx),
            });
        })
        .detach();
    }

    pub fn set_conflict_choice(&mut self, hunk_id: usize, choice: ConflictChoice, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo_mut() {
            if let Some(cf) = repo.active_conflict.as_mut() {
                cf.set_choice(hunk_id, choice, None);
            }
            repo.rebuild_conflict_preview();
        }
        cx.notify();
    }

    pub fn open_custom_conflict_editor(
        &mut self,
        hunk_id: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = self
            .active_repo()
            .and_then(|r| r.active_conflict.as_ref())
            .and_then(|cf| {
                cf.segments.iter().find_map(|seg| match seg {
                    hedgehog_core::ConflictSegment::Conflict(h) if h.id == hunk_id => {
                        if let Some(ref custom) = h.custom_text {
                            Some(custom.clone())
                        } else {
                            let mut combined = h.current_lines.clone();
                            combined.extend(h.incoming_lines.iter().cloned());
                            Some(combined.join("\n"))
                        }
                    }
                    _ => None,
                })
            })
            .unwrap_or_default();
        self.conflict_custom_input.update(cx, |s, cx| {
            s.set_value(initial, window, cx);
            s.focus(window, cx);
        });
        self.modal = ModalKind::EditConflictHunk { hunk_id };
        cx.notify();
    }

    pub fn apply_custom_conflict_hunk(&mut self, hunk_id: usize, cx: &mut Context<Self>) {
        let custom_text = self.conflict_custom_input.read(cx).value().to_string();
        if let Some(repo) = self.active_repo_mut() {
            if let Some(cf) = repo.active_conflict.as_mut() {
                cf.set_choice(hunk_id, ConflictChoice::Custom, Some(custom_text));
            }
            repo.rebuild_conflict_preview();
        }
        self.modal = ModalKind::None;
        cx.notify();
    }

    pub fn resolve_all_conflicts(&mut self, choice: ConflictChoice, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo_mut() {
            if let Some(cf) = repo.active_conflict.as_mut() {
                let total = cf.total_conflicts();
                for id in 0..total {
                    cf.set_choice(id, choice, None);
                }
            }
            repo.rebuild_conflict_preview();
        }
        cx.notify();
    }

    pub fn save_and_mark_resolved(&mut self, cx: &mut Context<Self>) {
        let Some((unresolved, path, repo_root, engine, cf, saved_output)) =
            self.active_repo_mut().and_then(|repo| {
                let cf = repo.active_conflict.as_ref()?;
                if repo.saving_conflict_paths.contains(&cf.path) {
                    return None;
                }
                Some((
                    cf.unresolved_count(),
                    cf.path.clone(),
                    repo.engine.repo_path.clone(),
                    repo.engine.clone(),
                    cf.clone(),
                    cf.render_output(),
                ))
            })
        else {
            return;
        };
        if unresolved > 0 {
            self.notify_toast(
                ToastKind::Error,
                format!("{unresolved} conflict(s) still unresolved"),
                cx,
            );
            return;
        }
        if let Some(repo) = self.active_repo_mut() {
            repo.saving_conflict_paths.insert(path.clone());
        }
        self.begin_busy(
            self.language
                .t("Saving resolved file...", "충돌 해결 파일 저장 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        let path_run = path.clone();
        let root_run = repo_root.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    cf.save_to_disk(&root_run)?;
                    engine.stage_file(&path_run)?;
                    hedgehog_core::Result::Ok(())
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                if let Some(repo) = app
                    .open_repos
                    .iter_mut()
                    .find(|r| r.engine.repo_path == repo_root)
                {
                    repo.saving_conflict_paths.remove(&path);
                }
                match res {
                    Ok(Ok(())) => {
                        if let Some(repo) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == repo_root)
                        {
                            let unchanged = repo
                                .active_conflict
                                .as_ref()
                                .filter(|c| c.path == path)
                                .is_none_or(|c| c.render_output() == saved_output);
                            if unchanged {
                                repo.conflict_drafts.remove(&path);
                                if !repo.is_path_dirty_draft(&path, cx) {
                                    repo.drafts.remove(&path);
                                }
                                if repo.active_conflict.as_ref().is_some_and(|c| c.path == path) {
                                    repo.active_conflict = None;
                                    repo.clear_conflict_preview();
                                    repo.workspace_view = WorkspaceView::FileStatus;
                                }
                            }
                        }
                        app.refresh_working_tree_by_path(&repo_root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            format!("Marked '{path}' resolved & staged"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("Failed saving/staging resolved file: {e}"),
                        cx,
                    ),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Resolve task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    // --- Interactive Rebase ---

    pub fn open_interactive_rebase(&mut self, onto_oid: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let req_id = uuid::Uuid::new_v4();
        repo.rebase_request = req_id;
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let onto_owned = onto_oid.to_string();
        let onto_run = onto_owned.clone();
        self.begin_busy(
            self.language
                .t("Planning interactive rebase...", "인터랙티브 리베이스 준비 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    let (branch, head_oid) = current_head_ref_and_oid(&engine)?;
                    let items = plan_interactive_rebase(&engine, &onto_run)?;
                    hedgehog_core::Result::Ok((branch, head_oid, items))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                let is_current = app
                    .open_repos
                    .iter()
                    .any(|r| r.engine.repo_path == root && r.rebase_request == req_id);
                if !is_current {
                    return;
                }
                match res {
                    Ok(Ok((branch, head_oid, items))) if !items.is_empty() => {
                        if let Some(repo) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == root && r.rebase_request == req_id)
                        {
                            repo.rebase_onto = onto_owned;
                            repo.rebase_branch = branch;
                            repo.rebase_head_oid = head_oid;
                            repo.rebase_items = items;
                            repo.workspace_view = WorkspaceView::InteractiveRebase;
                        }
                        cx.notify();
                    }
                    Ok(Ok(_)) => app.notify_toast(
                        ToastKind::Info,
                        app.language.t(
                            "No commits between selected base and HEAD",
                            "선택한 기준 커밋과 HEAD 사이에 커밋이 없습니다",
                        ),
                        cx,
                    ),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Rebase plan failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Rebase plan task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn execute_rebase(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let onto = repo.rebase_onto.clone();
        let branch = repo.rebase_branch.clone();
        let head_oid = repo.rebase_head_oid.clone();
        let items = repo.rebase_items.clone();
        self.run_rebase(
            move || execute_interactive_rebase_for_head(&engine, &onto, &branch, &head_oid, &items),
            cx,
        );
    }

    pub fn rebase_control(&mut self, action: &'static str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else { return };
        let engine = repo.engine.clone();
        if action == "continue" {
            self.run_rebase(move || rebase_continue(&engine), cx);
            return;
        }
        // `git rebase --skip` and `git rebase --abort` execute a hard reset that can discard
        // unrelated uncommitted edits. Inspect dirty tracked files off the UI thread first and
        // always ask for explicit user confirmation before proceeding.
        let root = engine.repo_path.clone();
        let is_skip = action == "skip";
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let snapshot_res = rt
                .spawn_blocking(move || unrelated_rebase_dirty_snapshot(&engine))
                .await;
            let _ = this.update(cx, |app, cx| {
                let snapshot = match snapshot_res {
                    Ok(Ok(snap)) => snap,
                    Ok(Err(e)) => {
                        app.notify_toast(
                            ToastKind::Error,
                            format!("Cannot inspect working tree before rebase action: {e}"),
                            cx,
                        );
                        return;
                    }
                    Err(e) => {
                        app.notify_toast(ToastKind::Error, format!("Rebase pre-check task error: {e}"), cx);
                        return;
                    }
                };
                if app.active_repo().is_some_and(|r| r.engine.repo_path == root) {
                    let confirm_action = if is_skip {
                        DestructiveAction::RebaseSkip { snapshot }
                    } else {
                        DestructiveAction::RebaseAbort { snapshot }
                    };
                    app.ask_confirmation(confirm_action, cx);
                }
            });
        })
        .detach();
    }

    fn run_rebase(
        &mut self,
        action: impl FnOnce() -> hedgehog_core::Result<String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo() else { return };
        let engine = repo.engine.clone();
        let path = engine.repo_path.clone();
        let label = self.language.t("Rebasing...", "리베이스 중...").to_string();
        let overlay_tok = self.push_overlay_loading(label.clone());
        self.begin_busy(label, cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn_blocking(move || {
                    let head_before = engine.head_snapshot();
                    let result = action();
                    let head_after = engine.head_snapshot();
                    let state = engine.detect_repo_state();
                    (result, state, head_before, head_after)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.pop_overlay_loading(overlay_tok);
                app.end_busy();
                let l = app.language;
                if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == path)
                    && let Ok((res, state, head_before, head_after)) = &result
                {
                    if should_clear_undo_after_operation(res.is_ok(), *state, head_before, head_after) {
                        repo.undo.clear();
                    }
                    repo.summary.state = *state;
                    if *state == hedgehog_core::RepoState::Rebasing {
                        repo.workspace_view = WorkspaceView::InteractiveRebase;
                    } else if res.is_ok() {
                        repo.rebase_items.clear();
                        repo.rebase_onto.clear();
                        repo.rebase_branch = None;
                        repo.rebase_head_oid.clear();
                        repo.retain_unsaved_drafts(cx);
                        repo.finish_conflict_operation_preserving_unsaved();
                        if repo.workspace_view == WorkspaceView::MergeConflict
                            && repo.active_conflict.is_some()
                        {
                            // Keep the active 3-way conflict editor visible when it holds unsaved edits.
                        } else {
                            repo.workspace_view = WorkspaceView::History;
                        }
                    }
                }
                app.refresh_repo_by_path(&path, cx);
                match result {
                    Ok((Ok(_), hedgehog_core::RepoState::Rebasing, _, _)) => app.notify_toast(
                        ToastKind::Info,
                        l.t(
                            "Rebase paused. Edit the commit, then continue.",
                            "리베이스 일시 중지. 커밋을 수정한 후 계속하세요.",
                        ),
                        cx,
                    ),
                    Ok((Ok(_), _, _, _)) => app.notify_toast(
                        ToastKind::Success,
                        l.t("Rebase operation finished", "리베이스 작업이 끝났습니다"),
                        cx,
                    ),
                    Ok((Err(e), _, _, _)) => app.notify_toast(ToastKind::Error, format!("Rebase: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Rebase: {e}"), cx),
                }
            });
        })
        .detach();
    }

    // --- Stashes, GitFlow, Worktrees, Submodules, LFS ---

    pub fn stash_push(&mut self, message: Option<&str>, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let msg = message.map(str::to_string);
        self.modal = ModalKind::None;
        self.begin_busy(
            self.language.t("Stashing changes...", "변경 사항 스태시 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.stash_push(msg.as_deref(), true))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        if let Some(r) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            r.retain_unsaved_drafts(cx);
                            r.clear_file_selection();
                        }
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            app.language
                                .t("Stashed working changes", "작업 중인 변경 사항을 스태시했습니다"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Stash failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Stash task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn open_stash_preview(&mut self, index: usize, oid: String, message: String, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let oid_check = oid.clone();
        self.stash_preview = Some(StashPreviewState {
            index,
            oid: oid.clone(),
            message,
            loading: true,
            files: Arc::from([]),
            file_indices: Arc::from([]),
            selected_file_idx: 0,
            error: None,
            scroll_handle: UniformListScrollHandle::new(),
        });
        self.modal = ModalKind::StashPreview;
        cx.notify();

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.stash_diff_checked(index, &oid_check))
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(preview) = app.stash_preview.as_mut()
                    && preview.index == index
                    && preview.oid == oid
                {
                    preview.loading = false;
                    match res {
                        Ok(Ok(files)) => {
                            let indices: Vec<_> = files
                                .iter()
                                .map(|f| crate::views::diff_viewer::index_diff_hunks(&f.hunks))
                                .collect();
                            preview.files = files.into_iter().map(Arc::new).collect();
                            preview.file_indices = indices.into();
                            preview.selected_file_idx = 0;
                            preview.error = None;
                        }
                        Ok(Err(e)) => preview.error = Some(e.to_string()),
                        Err(e) => preview.error = Some(e.to_string()),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn stash_action(&mut self, index: usize, oid: &str, action: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let action_owned = action.to_string();
        let oid_owned = oid.to_string();
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Stash {action_owned}..."),
                crate::i18n::AppLanguage::Ko => format!("스태시 {action_owned} 중..."),
            },
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        let act = action_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || match act.as_str() {
                    "pop" => engine.stash_pop_checked(index, &oid_owned),
                    "apply" => engine.stash_apply_checked(index, &oid_owned),
                    "drop" => engine.stash_drop_checked(index, &oid_owned),
                    other => Err(hedgehog_core::HedgehogError::InvalidOperation(format!(
                        "Unknown stash action: {other}"
                    ))),
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => {
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => format!("Stash {action_owned} succeeded"),
                                crate::i18n::AppLanguage::Ko => {
                                    format!("스태시 {action_owned} 완료")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        match app.language {
                            crate::i18n::AppLanguage::En => format!("Stash {action_owned} failed: {e}"),
                            crate::i18n::AppLanguage::Ko => {
                                format!("스태시 {action_owned} 실패: {e}")
                            }
                        },
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn gitflow_init(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        self.begin_busy(
            self.language.t("Initializing GitFlow...", "GitFlow 초기화 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || GitFlow::init(&engine, &GitFlowConfig::default()))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            app.language.t(
                                "GitFlow initialized (main / develop)",
                                "GitFlow 초기화 완료 (main / develop)",
                            ),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("GitFlow init failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("GitFlow task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn gitflow_start(&mut self, kind: &str, name: &str, cx: &mut Context<Self>) {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter a branch or version name",
                    "브랜치 또는 버전 이름을 입력해 주세요",
                ),
                cx,
            );
            return;
        }
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let kind_owned = kind.to_string();
        self.modal = ModalKind::None;
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Starting GitFlow {kind_owned}..."),
                crate::i18n::AppLanguage::Ko => format!("GitFlow {kind_owned} 시작 중..."),
            },
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || match kind_owned.as_str() {
                    "feature" => GitFlow::start_feature(&engine, &trimmed),
                    "release" => GitFlow::start_release(&engine, &trimmed),
                    _ => GitFlow::start_hotfix(&engine, &trimmed),
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(branch)) => {
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            repo.undo.clear();
                        }
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => {
                                    format!("Started GitFlow branch '{branch}'")
                                }
                                crate::i18n::AppLanguage::Ko => {
                                    format!("GitFlow 브랜치 '{branch}'을(를) 시작했습니다")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!(
                            "{}: {e}",
                            app.language.t("GitFlow start failed", "GitFlow 시작 실패")
                        ),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn confirm_gitflow_init(&mut self, cx: &mut Context<Self>) {
        self.ask_confirmation(DestructiveAction::InitGitFlow, cx);
    }

    pub fn gitflow_finish(&mut self, kind: &str, name: &str, cx: &mut Context<Self>) {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter the branch or version name to finish",
                    "완료할 브랜치 또는 버전 이름을 입력해 주세요",
                ),
                cx,
            );
            return;
        }
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let kind_owned = kind.to_string();
        let name_for_msg = trimmed.clone();
        self.modal = ModalKind::None;
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Finishing GitFlow {kind_owned}..."),
                crate::i18n::AppLanguage::Ko => format!("GitFlow {kind_owned} 완료 중..."),
            },
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        let k_run = kind_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    let head_before = engine.head_snapshot();
                    let outcome = match k_run.as_str() {
                        "feature" => GitFlow::finish_feature(&engine, &trimmed, true),
                        "release" => GitFlow::finish_release(&engine, &trimmed),
                        _ => GitFlow::finish_hotfix(&engine, &trimmed),
                    };
                    let head_after = engine.head_snapshot();
                    let state = engine.detect_repo_state();
                    (outcome, state, head_before, head_after)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root)
                    && let Ok((outcome, state, head_before, head_after)) = &res
                    && should_clear_undo_after_operation(
                        outcome.is_ok(),
                        *state,
                        head_before,
                        head_after,
                    )
                {
                    repo.undo.clear();
                }
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok((Ok(outcome), _, _, _)) => {
                        if let Some(warn) = outcome.cleanup_warning {
                            app.notify_toast(
                                ToastKind::Info,
                                match app.language {
                                    crate::i18n::AppLanguage::En => format!(
                                        "GitFlow {kind_owned} '{name_for_msg}' merged, but branch '{}' cleanup failed: {warn}",
                                        outcome.branch
                                    ),
                                    crate::i18n::AppLanguage::Ko => format!(
                                        "GitFlow {kind_owned} '{name_for_msg}' 병합은 완료되었으나 '{}' 브랜치 삭제에 실패했습니다: {warn}",
                                        outcome.branch
                                    ),
                                },
                                cx,
                            );
                        } else {
                            app.notify_toast(
                                ToastKind::Success,
                                match app.language {
                                    crate::i18n::AppLanguage::En => {
                                        format!("Finished GitFlow {kind_owned} '{name_for_msg}'")
                                    }
                                    crate::i18n::AppLanguage::Ko => {
                                        format!("GitFlow {kind_owned} '{name_for_msg}'을(를) 완료했습니다")
                                    }
                                },
                                cx,
                            );
                        }
                    }
                    Ok((Err(e), _, _, _)) => app.notify_toast(
                        ToastKind::Error,
                        format!(
                            "{}: {e}",
                            app.language.t("GitFlow finish failed", "GitFlow 완료 실패")
                        ),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn add_worktree(&mut self, branch: &str, window: &mut Window, cx: &mut Context<Self>) {
        let branch = branch.trim().to_string();
        let sanitized_dir = sanitize_worktree_dir_name(&branch);
        if branch.is_empty() || branch.starts_with('-') || branch.contains("..") || sanitized_dir.is_none() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter a valid branch name",
                    "올바른 브랜치 이름을 입력해 주세요",
                ),
                cx,
            );
            return;
        }
        let Some(origin_root) = self.active_repo().map(|r| r.engine.repo_path.clone()) else {
            return;
        };
        let prompt = self
            .language
            .t(
                "Choose Directory for New Git Worktree",
                "새 Git 작업 트리를 만들 상위 폴더 선택",
            )
            .into();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt),
        });
        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(Some(mut paths))) => {
                if let Some(folder) = paths.pop() {
                    let _ = this.update(cx, |app, cx| {
                        app.create_worktree_in_folder(origin_root, branch, folder, cx);
                    });
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(_)) | Err(_) => {
                let _ = this.update_in(cx, |app, window, cx| {
                    let default_dir = origin_root
                        .parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(default_folder_hint);
                    app.open_input_modal(
                        ModalKind::AddWorktreePath {
                            origin_root,
                            branch,
                        },
                        &default_dir,
                        "",
                        window,
                        cx,
                    );
                    app.notify_toast(
                        ToastKind::Info,
                        app.language.t(
                            "System folder picker is unavailable. Enter the parent folder path manually.",
                            "시스템 폴더 선택기를 사용할 수 없습니다. 작업 트리를 만들 상위 폴더 경로를 직접 입력해 주세요.",
                        ),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub fn create_worktree_from_input(
        &mut self,
        origin_root: PathBuf,
        branch: String,
        raw_folder: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = expand_user_path(raw_folder) else {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter an absolute destination folder path (or ~/...)",
                    "대상 폴더의 절대 경로(또는 ~/...)를 입력해 주세요",
                ),
                cx,
            );
            return;
        };
        if !folder.is_dir() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "The destination parent directory does not exist.",
                    "대상 상위 폴더가 존재하지 않습니다.",
                ),
                cx,
            );
            return;
        }
        self.create_worktree_in_folder(origin_root, branch, folder, cx);
    }

    fn create_worktree_in_folder(
        &mut self,
        origin_root: PathBuf,
        branch: String,
        folder: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(dir_name) = sanitize_worktree_dir_name(&branch) else {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter a valid branch name",
                    "올바른 브랜치 이름을 입력해 주세요",
                ),
                cx,
            );
            return;
        };
        let wt_dir = folder.join(dir_name);
        let Some(engine) = self
            .open_repos
            .iter()
            .find(|r| r.engine.repo_path == origin_root)
            .map(|r| r.engine.clone())
        else {
            self.modal = ModalKind::None;
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "The source repository tab was closed before creating the worktree.",
                    "작업 트리를 생성하기 전에 원본 저장소 탭이 닫혔습니다.",
                ),
                cx,
            );
            return;
        };
        self.modal = ModalKind::None;
        self.begin_busy(
            self.language
                .t("Creating worktree...", "작업 트리를 생성하는 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        let wt_for_git = wt_dir.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.add_worktree(&wt_for_git, &branch, true))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&origin_root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            format!("Created worktree at {}", wt_dir.display()),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Worktree failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Worktree task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn confirm_delete_tag(&mut self, name: &str, cx: &mut Context<Self>) {
        self.ask_confirmation(
            DestructiveAction::DeleteTag {
                name: name.to_string(),
            },
            cx,
        );
    }

    pub fn confirm_stash_drop(&mut self, index: usize, oid: &str, message: &str, cx: &mut Context<Self>) {
        self.ask_confirmation(
            DestructiveAction::DropStash {
                index,
                oid: oid.to_string(),
                message: message.to_string(),
            },
            cx,
        );
    }

    pub fn confirm_remove_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.ask_confirmation(DestructiveAction::RemoveWorktree { path, force: false }, cx);
    }

    fn run_remove_worktree(&mut self, root: PathBuf, path: PathBuf, force: bool, cx: &mut Context<Self>) {
        let Some(engine) = self
            .open_repos
            .iter()
            .find(|r| r.engine.repo_path == root)
            .map(|r| r.engine.clone())
        else {
            return;
        };
        let label = self
            .language
            .t("Removing worktree...", "작업 트리를 삭제하는 중...")
            .to_string();
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let path_for_git = path.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.remove_worktree(&path_for_git, force))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Info,
                            app.language.t("Removed worktree", "작업 트리를 삭제했습니다"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        let msg = e.to_string();
                        let lower = msg.to_ascii_lowercase();
                        // If safe removal failed due to dirty/untracked files, prompt an explicit 2nd confirmation for `--force`.
                        if !force
                            && (lower.contains("modified or untracked")
                                || lower.contains("contains modified")
                                || lower.contains("use --force"))
                        {
                            app.modal = ModalKind::Confirm {
                                root: root.clone(),
                                action: DestructiveAction::RemoveWorktree {
                                    path: path.clone(),
                                    force: true,
                                },
                            };
                            cx.notify();
                        } else {
                            app.notify_toast(ToastKind::Error, format!("Remove worktree failed: {msg}"), cx);
                        }
                    }
                    Err(e) => {
                        app.notify_toast(ToastKind::Error, format!("Remove worktree task error: {e}"), cx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn submodule_update(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        self.begin_busy(
            self.language
                .t("Updating submodules...", "서브모듈 업데이트 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.submodule_update_init()).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            app.language.t(
                                "Updated submodules recursively",
                                "서브모듈을 재귀적으로 업데이트했습니다",
                            ),
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        app.notify_toast(ToastKind::Error, format!("Submodule update failed: {e}"), cx)
                    }
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Submodule task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn lfs_track(&mut self, root: &std::path::Path, pattern: &str, cx: &mut Context<Self>) {
        let pat = pattern.trim().to_string();
        if pat.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter a file pattern (e.g. *.psd)",
                    "추적할 파일 패턴을 입력해 주세요 (예: *.psd)",
                ),
                cx,
            );
            return;
        }
        let Some(engine) = self
            .open_repos
            .iter()
            .find(|r| r.engine.repo_path == root)
            .map(|r| r.engine.clone())
        else {
            return;
        };
        let repo_path = root.to_path_buf();
        self.modal = ModalKind::None;
        self.begin_busy(
            self.language
                .t("Tracking Git LFS pattern...", "Git LFS 패턴 추적 설정 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        let pat_run = pat.clone();
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.lfs_track(&pat_run)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&repo_path, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => {
                                    format!("Tracking '{pat}' with Git LFS (.gitattributes updated)")
                                }
                                crate::i18n::AppLanguage::Ko => {
                                    format!("'{pat}' 패턴을 Git LFS에 추가했습니다 (.gitattributes 갱신됨)")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!(
                            "{}: {e}",
                            app.language.t("Git LFS track failed", "Git LFS 추적 실패")
                        ),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn lfs_pull(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        self.begin_busy(
            self.language
                .t("Pulling Git LFS objects...", "Git LFS 객체 받는 중..."),
            cx,
        );
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.lfs_pull()).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            app.language.t("Git LFS pull completed", "Git LFS pull 완료"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Git LFS pull failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("LFS task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    // --- Embedded Terminal ---

    pub fn ensure_active_terminal_if_visible(&mut self, cx: &mut Context<Self>) {
        if !self.show_terminal {
            return;
        }
        let Some(repo) = self.active_repo() else {
            return;
        };
        if !repo.terminals.is_empty() {
            return;
        }
        let cwd = repo.engine.repo_path.clone();
        self.spawn_terminal_session("main".into(), cwd, cx);
    }

    pub fn toggle_terminal(&mut self, cx: &mut Context<Self>) {
        self.show_terminal = !self.show_terminal;
        if self.show_terminal {
            self.ensure_active_terminal_if_visible(cx);
        }
        cx.notify();
    }

    pub fn close_terminal_session(&mut self, idx: usize, cx: &mut Context<Self>) {
        let mut hide_panel = false;
        if let Some(repo) = self.active_repo_mut()
            && idx < repo.terminals.len()
        {
            // Dropping TerminalSession kills and reaps the child process asynchronously.
            repo.terminals.remove(idx);
            let remaining = repo.terminals.len();
            repo.active_terminal_idx =
                next_active_terminal_after_close(repo.active_terminal_idx, idx, remaining);
            if remaining == 0 {
                hide_panel = true;
            }
            repo.last_terminal_version = 0;
            repo.last_terminal_size.store(0, Ordering::Relaxed);
        }
        if hide_panel {
            self.show_terminal = false;
        }
        cx.notify();
    }

    pub fn spawn_terminal_session(&mut self, title: String, cwd: PathBuf, cx: &mut Context<Self>) {
        self.spawn_terminal_session_with_initial_command(title, cwd, None, cx);
    }

    fn spawn_terminal_session_with_initial_command(
        &mut self,
        title: String,
        cwd: PathBuf,
        initial_cmd: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let repo_root = repo.engine.repo_path.clone();
        let id = uuid::Uuid::new_v4().to_string();
        let spawn_gen = 1u64;
        // Reserve and focus the terminal tab synchronously BEFORE spawning the PTY on the
        // background thread so commands submitted while the shell initializes queue into THIS
        // exact worktree tab instead of executing in `main` or another worktree tab.
        repo.terminals.push(TerminalTab {
            id: id.clone(),
            title: title.clone(),
            cwd: cwd.clone(),
            spawn_gen,
            session: None,
            pending_commands: initial_cmd.into_iter().collect(),
        });
        repo.active_terminal_idx = repo.terminals.len() - 1;
        repo.last_terminal_version = 0;
        repo.last_terminal_size.store(0, Ordering::Relaxed);
        self.show_terminal = true;
        cx.notify();

        self.launch_terminal_slot_spawn(repo_root, id, spawn_gen, title, cwd, false, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_terminal_slot_spawn(
        &self,
        repo_root: PathBuf,
        slot_id: String,
        expected_gen: u64,
        title: String,
        cwd: PathBuf,
        is_restart: bool,
        cx: &mut Context<Self>,
    ) {
        let rt = Arc::clone(&self.runtime);
        let spawn_id = slot_id.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || TerminalSession::spawn(spawn_id, title, cwd))
                .await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(session)) => {
                    let mut queued_to_run: Option<(Arc<TerminalSession>, Vec<String>)> = None;
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == repo_root)
                    {
                        let slot_keys: Vec<(String, u64)> = repo
                            .terminals
                            .iter()
                            .map(|t| (t.id.clone(), t.spawn_gen))
                            .collect();
                        if let Some(pos) = resolve_terminal_attach_index(&slot_keys, &slot_id, expected_gen) {
                            let session_arc = Arc::new(session);
                            let tab = &mut repo.terminals[pos];
                            tab.session = Some(Arc::clone(&session_arc));
                            let pending = std::mem::take(&mut tab.pending_commands);
                            if !pending.is_empty() {
                                queued_to_run = Some((session_arc, pending));
                            }
                            // Never overwrite `repo.active_terminal_idx` on async completion so
                            // switching worktree tabs while a shell starts/restarts is never hijacked.
                            if repo.active_terminal_idx == pos {
                                repo.last_terminal_version = 0;
                                repo.last_terminal_size.store(0, Ordering::Relaxed);
                            }
                        } else {
                            // Slot was closed or superseded by a newer restart; drop cleanly.
                            drop(session);
                            return;
                        }
                    } else {
                        drop(session);
                        return;
                    }
                    if let Some((term, commands)) = queued_to_run {
                        app.dispatch_commands_to_terminal(term, commands, cx);
                    }
                    cx.notify();
                }
                Ok(Err(e)) => {
                    app.remove_failed_pending_terminal(&repo_root, &slot_id, expected_gen);
                    let label = if is_restart {
                        app.language.t("Failed to restart shell", "셸 재시작 실패")
                    } else {
                        app.language.t("Failed to spawn shell", "셸 실행 실패")
                    };
                    app.notify_toast(ToastKind::Error, format!("{label}: {e}"), cx);
                }
                Err(e) => {
                    app.remove_failed_pending_terminal(&repo_root, &slot_id, expected_gen);
                    app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    fn remove_failed_pending_terminal(
        &mut self,
        repo_root: &std::path::Path,
        slot_id: &str,
        expected_gen: u64,
    ) {
        let mut hide_panel = false;
        if let Some(repo) = self
            .open_repos
            .iter_mut()
            .find(|r| r.engine.repo_path == repo_root)
        {
            let slot_keys: Vec<(String, u64)> = repo
                .terminals
                .iter()
                .map(|t| (t.id.clone(), t.spawn_gen))
                .collect();
            if let Some(pos) = resolve_terminal_attach_index(&slot_keys, slot_id, expected_gen)
                && repo.terminals[pos].session.is_none()
            {
                repo.terminals.remove(pos);
                let remaining = repo.terminals.len();
                repo.active_terminal_idx =
                    next_active_terminal_after_close(repo.active_terminal_idx, pos, remaining);
                repo.last_terminal_version = 0;
                repo.last_terminal_size.store(0, Ordering::Relaxed);
                if remaining == 0
                    && self
                        .active_repo()
                        .is_some_and(|r| r.engine.repo_path == repo_root)
                {
                    hide_panel = true;
                }
            }
        }
        if hide_panel {
            self.show_terminal = false;
        }
    }

    fn dispatch_commands_to_terminal(
        &self,
        term: Arc<TerminalSession>,
        commands: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    for cmd in commands {
                        term.send_command(&cmd)?;
                    }
                    anyhow::Ok(())
                })
                .await;
            if let Ok(Err(e)) = res {
                let _ = this.update(cx, |app, cx| {
                    app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Terminal error", "터미널 오류")),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub fn interrupt_active_terminal(&mut self, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo()
            && let Some(term) = repo
                .terminals
                .get(repo.active_terminal_idx)
                .and_then(|t| t.session.clone())
        {
            let rt = Arc::clone(&self.runtime);
            cx.spawn(async move |this, cx| {
                let res = rt.spawn_blocking(move || term.write_raw("\x03")).await;
                if let Ok(Err(e)) = res {
                    let _ = this.update(cx, |app, cx| {
                        app.notify_toast(
                            ToastKind::Error,
                            format!("{}: {e}", app.language.t("Terminal error", "터미널 오류")),
                            cx,
                        );
                    });
                }
            })
            .detach();
        }
    }

    pub fn restart_active_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let repo_root = repo.engine.repo_path.clone();
        if repo.terminals.is_empty() {
            self.spawn_terminal_session("main".into(), repo_root, cx);
            return;
        }
        let idx = repo.active_terminal_idx.min(repo.terminals.len() - 1);
        let tab = &mut repo.terminals[idx];
        let cwd = resolve_restart_terminal_cwd(&tab.cwd, &repo_root);
        tab.cwd = cwd.clone();
        tab.spawn_gen = tab.spawn_gen.saturating_add(1);
        tab.session = None;
        let slot_id = tab.id.clone();
        let spawn_gen = tab.spawn_gen;
        let title = tab.title.clone();
        repo.last_terminal_version = 0;
        repo.last_terminal_size.store(0, Ordering::Relaxed);
        cx.notify();

        self.launch_terminal_slot_spawn(repo_root, slot_id, spawn_gen, title, cwd, true, cx);
    }

    pub fn send_terminal_command(&mut self, cmd: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        if repo.terminals.is_empty() {
            let cwd = repo.engine.repo_path.clone();
            self.spawn_terminal_session_with_initial_command("main".into(), cwd, Some(cmd.to_string()), cx);
            return;
        }
        let idx = repo.active_terminal_idx.min(repo.terminals.len() - 1);
        let tab = &mut repo.terminals[idx];
        if let Some(term) = tab.session.clone() {
            self.dispatch_commands_to_terminal(term, vec![cmd.to_string()], cx);
        } else {
            // Terminal tab is still starting/restarting; queue the command on THIS tab so it runs
            // in the selected worktree once ready instead of leaking to `main` or another tab.
            tab.pending_commands.push(cmd.to_string());
        }
        cx.notify();
    }

    // --- Local Workspaces & Saved Patches ---

    pub fn create_workspace(&mut self, name: String, desc: String, cx: &mut Context<Self>) {
        let name = name.trim().to_string();
        if name.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter a workspace name",
                    "워크스페이스 이름을 입력해 주세요",
                ),
                cx,
            );
            return;
        }
        let repo_paths: Vec<String> = self
            .open_repos
            .iter()
            .map(|r| r.engine.repo_path.to_string_lossy().to_string())
            .collect();
        let ws = WorkspaceRecord {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: LOCAL_USER_ID.to_string(),
            name: name.clone(),
            description: desc,
            repo_paths,
            updated_at: chrono::Utc::now().timestamp(),
        };
        self.modal = ModalKind::None;
        let store = self.local_store.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    store.save_workspace(ws.clone())?;
                    anyhow::Ok(ws)
                })
                .await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(saved)) => {
                    app.deleted_workspace_ids.remove(&saved.id);
                    app.workspaces.insert(0, saved);
                    app.notify_toast(
                        ToastKind::Success,
                        app.language
                            .t("Workspace saved locally", "이 기기에 워크스페이스를 저장했습니다"),
                        cx,
                    );
                }
                Ok(Err(e)) => app.notify_toast(
                    ToastKind::Error,
                    format!("{}: {e}", app.language.t("Save error", "저장 오류")),
                    cx,
                ),
                Err(e) => app.notify_toast(
                    ToastKind::Error,
                    format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                    cx,
                ),
            });
        })
        .detach();
    }

    pub fn update_workspace(
        &mut self,
        id: String,
        name: String,
        desc: String,
        sync_open_tabs: bool,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim().to_string();
        if name.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language.t(
                    "Please enter a workspace name",
                    "워크스페이스 이름을 입력해 주세요",
                ),
                cx,
            );
            return;
        }
        let Some(mut ws) = self.workspaces.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        ws.name = name;
        ws.description = desc;
        if sync_open_tabs {
            ws.repo_paths = self
                .open_repos
                .iter()
                .map(|r| r.engine.repo_path.to_string_lossy().to_string())
                .collect();
        }
        ws.updated_at = chrono::Utc::now().timestamp();
        self.modal = ModalKind::None;
        let store = self.local_store.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    store.save_workspace(ws.clone())?;
                    anyhow::Ok(ws)
                })
                .await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(saved)) => {
                    if let Some(existing) = app.workspaces.iter_mut().find(|w| w.id == saved.id) {
                        *existing = saved;
                    }
                    app.notify_toast(
                        ToastKind::Success,
                        app.language.t("Workspace updated", "워크스페이스를 수정했습니다"),
                        cx,
                    );
                }
                Ok(Err(e)) => app.notify_toast(
                    ToastKind::Error,
                    format!("{}: {e}", app.language.t("Save error", "저장 오류")),
                    cx,
                ),
                Err(e) => app.notify_toast(
                    ToastKind::Error,
                    format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                    cx,
                ),
            });
        })
        .detach();
    }

    pub fn batch_fetch_workspace(&mut self, ws_idx: usize, cx: &mut Context<Self>) {
        let Some(ws) = self.workspaces.get(ws_idx) else {
            return;
        };
        let paths = ws.repo_paths.clone();
        let paths_for_refresh = paths.clone();
        self.begin_busy(
            match self.language {
                crate::i18n::AppLanguage::En => format!("Batch fetching {} repos...", paths.len()),
                crate::i18n::AppLanguage::Ko => {
                    format!("저장소 {}개 일괄 Fetch 중...", paths.len())
                }
            },
            cx,
        );

        let total = paths.len();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let outcome = rt
                .spawn_blocking(move || {
                    let mut ok = 0usize;
                    let mut failed = 0usize;
                    let mut first_err: Option<String> = None;
                    for p in paths {
                        match GitEngine::open(&p).and_then(|eng| eng.fetch_all()) {
                            Ok(_) => ok += 1,
                            Err(e) => {
                                failed += 1;
                                if first_err.is_none() {
                                    first_err = Some(format!("{p}: {e}"));
                                }
                            }
                        }
                    }
                    (ok, failed, first_err)
                })
                .await
                .unwrap_or_else(|e| (0, total, Some(e.to_string())));
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                let (ok, failed, first_err) = outcome;
                if ok > 0 {
                    let mut refreshed_any = false;
                    for p in &paths_for_refresh {
                        let root = PathBuf::from(p);
                        if app.open_repos.iter().any(|r| r.engine.repo_path == root) {
                            app.refresh_repo_by_path(&root, cx);
                            refreshed_any = true;
                        }
                    }
                    if !refreshed_any {
                        app.refresh_active_repo(cx);
                    }
                }
                let (kind, message) =
                    format_batch_fetch_outcome(ok, failed, total, first_err.as_deref(), app.language);
                app.notify_toast(kind, message, cx);
            });
        })
        .detach();
    }

    pub fn publish_cloud_patch(&mut self, title: String, desc: String, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            self.notify_toast(
                ToastKind::Error,
                self.language
                    .t("Open a repository first", "먼저 저장소를 열어 주세요"),
                cx,
            );
            return;
        };
        let engine = repo.engine.clone();
        let repo_name = repo.summary.name.clone();
        let base_branch = repo.summary.head_branch.clone().unwrap_or_else(|| "HEAD".into());

        let id = uuid::Uuid::new_v4().to_string();
        let share_code = format!("HEDGE-{}", id[..8].to_uppercase());
        let store = self.local_store.clone();

        self.modal = ModalKind::None;
        self.begin_busy(self.language.t("Saving patch...", "패치를 저장하는 중..."), cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    let patch_content = engine.export_wip_patch()?;
                    if patch_content.trim().is_empty() {
                        anyhow::bail!("No working-tree diff to save as a patch");
                    }
                    let mut record = CloudPatchRecord {
                        id,
                        share_code,
                        title: if title.trim().is_empty() {
                            "WIP Patch".into()
                        } else {
                            title.trim().to_string()
                        },
                        description: desc,
                        repo_name,
                        base_branch,
                        author_id: LOCAL_USER_ID.to_string(),
                        author_email: "local@git-hedgehog.app".into(),
                        patch_content,
                        created_at: chrono::Utc::now().timestamp(),
                    };
                    store.save_patch(record.clone())?;
                    // Keep list state metadata-only so large patch bodies are not pinned in RAM.
                    record.patch_content.clear();
                    anyhow::Ok(record)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(saved)) => {
                        app.deleted_patch_ids.remove(&saved.id);
                        app.cloud_patches.insert(0, saved);
                        app.notify_toast(
                            ToastKind::Success,
                            app.language
                                .t("Patch saved locally", "이 기기에 패치를 저장했습니다"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Save error", "저장 오류")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn apply_cloud_patch(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(patch) = self.cloud_patches.get(idx).cloned() else {
            return;
        };
        let Some(repo) = self.active_repo() else {
            self.notify_toast(
                ToastKind::Error,
                self.language
                    .t("Open target repository first", "먼저 대상 저장소를 열어 주세요"),
                cx,
            );
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let expected_branch = repo.summary.head_branch.clone();
        let expected_head_oid = repo.summary.head_oid.clone();
        let patch_id = patch.id.clone();
        let cached_content = patch.patch_content;
        let title = patch.title;
        let code = patch.share_code;
        let store = self.local_store.clone();
        self.begin_busy(self.language.t("Applying patch...", "패치 적용 중..."), cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    let content = if !cached_content.is_empty() {
                        cached_content
                    } else {
                        store.read_patch_body(&patch_id)?
                    };
                    engine.apply_patch_for_head(
                        &content,
                        expected_branch.as_deref(),
                        expected_head_oid.as_deref(),
                    )?;
                    anyhow::Ok(())
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(())) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            match app.language {
                                crate::i18n::AppLanguage::En => {
                                    format!("Applied patch '{title}' ({code})")
                                }
                                crate::i18n::AppLanguage::Ko => {
                                    format!("패치 '{title}' ({code}) 적용 완료")
                                }
                            },
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Error,
                            format!("{}: {e}", app.language.t("Apply patch failed", "패치 적용 실패")),
                            cx,
                        );
                    }
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub fn confirm_delete_workspace(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(ws) = self.workspaces.get(idx) {
            self.modal = ModalKind::ConfirmCloudDelete {
                is_workspace: true,
                id: ws.id.clone(),
                title: ws.name.clone(),
            };
            cx.notify();
        }
    }

    pub fn toggle_cloud_patch_preview(&mut self, patch_id: String, cx: &mut Context<Self>) {
        if self.expanded_patch_id.as_deref() == Some(patch_id.as_str()) {
            self.expanded_patch_id = None;
            self.expanded_patch_preview = None;
            self.patch_preview_request = uuid::Uuid::new_v4();
            cx.notify();
            return;
        }
        let Some(cached_content) = self
            .cloud_patches
            .iter()
            .find(|p| p.id == patch_id)
            .map(|p| p.patch_content.clone())
        else {
            return;
        };
        let req = uuid::Uuid::new_v4();
        self.patch_preview_request = req;
        self.expanded_patch_id = Some(patch_id.clone());
        self.expanded_patch_preview = Some(CloudPatchPreviewState {
            patch_id: patch_id.clone(),
            loading: true,
            ..Default::default()
        });
        cx.notify();

        let store = self.local_store.clone();
        let patch_id_fetch = patch_id.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    let content = if !cached_content.is_empty() {
                        cached_content
                    } else {
                        store.read_patch_body(&patch_id_fetch)?
                    };
                    anyhow::Ok(hedgehog_core::git_exec::build_cloud_patch_preview(&content, 200))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.patch_preview_request != req
                    || app.expanded_patch_id.as_deref() != Some(patch_id.as_str())
                {
                    return;
                }
                match res {
                    Ok(Ok(p)) => {
                        let shared_lines: Arc<[SharedString]> =
                            p.lines.iter().cloned().map(SharedString::from).collect();
                        app.expanded_patch_preview = Some(CloudPatchPreviewState {
                            patch_id,
                            loading: false,
                            lines: shared_lines,
                            total_lines: p.total_lines,
                            truncated: p.truncated,
                        });
                    }
                    Ok(Err(e)) => {
                        app.expanded_patch_id = None;
                        app.expanded_patch_preview = None;
                        app.notify_toast(
                            ToastKind::Error,
                            format!(
                                "{}: {e}",
                                app.language
                                    .t("Failed to load patch preview", "패치 미리보기 불러오기 실패")
                            ),
                            cx,
                        );
                    }
                    Err(e) => {
                        app.expanded_patch_id = None;
                        app.expanded_patch_preview = None;
                        app.notify_toast(ToastKind::Error, format!("Patch preview task error: {e}"), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_more_cloud_patches(&mut self, cx: &mut Context<Self>) {
        if self.loading_more_patches || !self.cloud_patches_has_more {
            return;
        }
        let store = self.local_store.clone();
        let cursor = self
            .cloud_patches_cursor
            .clone()
            .or_else(|| self.cloud_patches.last().map(PatchPageCursor::from_record));
        self.loading_more_patches = true;
        cx.notify();

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || store.list_patches_after(cursor.as_ref(), 50))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.loading_more_patches = false;
                match res {
                    Ok(Ok((page, has_more))) => {
                        if let Some(last) = page.last() {
                            app.cloud_patches_cursor = Some(PatchPageCursor::from_record(last));
                        }
                        let existing_ids: std::collections::HashSet<String> =
                            app.cloud_patches.iter().map(|p| p.id.clone()).collect();
                        for patch in page {
                            if !existing_ids.contains(&patch.id) {
                                app.cloud_patches.push(patch);
                            }
                        }
                        app.cloud_patches_has_more = has_more;
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!(
                            "{}: {e}",
                            app.language
                                .t("Failed to load more patches", "추가 패치 불러오기 실패")
                        ),
                        cx,
                    ),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn confirm_delete_cloud_patch(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(cp) = self.cloud_patches.get(idx) {
            self.modal = ModalKind::ConfirmCloudDelete {
                is_workspace: false,
                id: cp.id.clone(),
                title: cp.title.clone(),
            };
            cx.notify();
        }
    }

    pub fn confirm_cloud_delete(&mut self, is_workspace: bool, id: String, cx: &mut Context<Self>) {
        self.modal = ModalKind::None;
        let store = self.local_store.clone();
        let id_del = id.clone();
        self.begin_busy(self.language.t("Deleting...", "삭제 중..."), cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    if is_workspace {
                        store.delete_workspace(&id_del)?;
                    } else {
                        store.delete_patch(&id_del)?;
                    }
                    anyhow::Ok(())
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(())) => {
                        if is_workspace {
                            app.deleted_workspace_ids.insert(id.clone());
                            app.workspaces.retain(|w| w.id != id);
                            app.notify_toast(
                                ToastKind::Info,
                                app.language.t("Workspace deleted", "워크스페이스를 삭제했습니다"),
                                cx,
                            );
                        } else {
                            app.deleted_patch_ids.insert(id.clone());
                            app.cloud_patches.retain(|p| p.id != id);
                            if app.expanded_patch_id.as_deref() == Some(id.as_str()) {
                                app.expanded_patch_id = None;
                                app.expanded_patch_preview = None;
                                app.patch_preview_request = uuid::Uuid::new_v4();
                            }
                            app.notify_toast(
                                ToastKind::Info,
                                app.language.t("Patch deleted", "패치를 삭제했습니다"),
                                cx,
                            );
                        }
                    }
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Delete failed", "삭제 실패")),
                        cx,
                    ),
                    Err(e) => app.notify_toast(
                        ToastKind::Error,
                        format!("{}: {e}", app.language.t("Task error", "작업 오류")),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }
}

struct StartupPrimaryOutcome {
    primary: Option<LoadedRepoData>,
    deferred_before: Vec<PathBuf>,
    deferred_after: Vec<PathBuf>,
    failure: Option<String>,
    cli_focus_root: Option<PathBuf>,
    cli_non_git_dir: Option<PathBuf>,
    cli_error: Option<String>,
}

fn load_deferred_tab_batch(
    paths: &[PathBuf],
    skip_root: Option<&std::path::Path>,
    had_saved_state: bool,
) -> (Vec<LoadedRepoData>, Option<String>) {
    let mut loaded = Vec::new();
    let mut failure = None;
    let filtered: Vec<&PathBuf> = paths.iter().filter(|p| skip_root != Some(p.as_path())).collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = filtered
            .into_iter()
            .map(|path| {
                s.spawn(move || -> anyhow::Result<Option<LoadedRepoData>> {
                    let engine = GitEngine::open(path)?;
                    if skip_root == Some(engine.repo_path.as_path()) {
                        return Ok(None);
                    }
                    Ok(Some(OpenRepoTab::load_data_blocking(engine)?))
                })
            })
            .collect();
        for handle in handles {
            match handle.join().expect("repo restore worker") {
                Ok(Some(data)) => loaded.push(data),
                Ok(None) => {}
                Err(e) => {
                    let plain = matches!(
                        e.downcast_ref::<HedgehogError>(),
                        Some(HedgehogError::NotARepository(_))
                    );
                    if had_saved_state || !plain {
                        failure.get_or_insert_with(|| e.to_string());
                    }
                }
            }
        }
    });
    (loaded, failure)
}

/// Phase 1 of startup restoration: opens ONLY the active repository tab (CLI target if given,
/// otherwise the persisted active tab or CWD) so the startup splash dismisses immediately while
/// inactive tabs are deferred to Phase 2 in the background.
fn restore_primary_tab(
    saved_repo_paths: Option<Vec<PathBuf>>,
    saved_active_idx: usize,
    initial_repo_path: Option<PathBuf>,
) -> hedgehog_core::Result<StartupPrimaryOutcome> {
    hedgehog_core::git_exec::detect_git_binary()?;
    let had_saved_state = saved_repo_paths.is_some();
    // If the user explicitly launched with a CLI repo path and has no saved session yet,
    // do not also auto-open the process's current working directory.
    let saved_list = match saved_repo_paths {
        Some(saved) => saved,
        None if initial_repo_path.is_some() => Vec::new(),
        None => std::env::current_dir().into_iter().collect(),
    };

    let mut primary = None;
    let mut deferred_before = Vec::new();
    let mut deferred_after = Vec::new();
    let mut failure = None;
    let mut cli_focus_root = None;
    let mut cli_non_git_dir = None;
    let mut cli_error = None;

    if let Some(cli_path) = initial_repo_path {
        match resolve_repository(&cli_path) {
            Ok(Some(engine)) => {
                let root = engine.repo_path.clone();
                match OpenRepoTab::load_data_blocking(engine) {
                    Ok(data) => {
                        primary = Some(data);
                        cli_focus_root = Some(root.clone());
                        if let Some(pos) = saved_list.iter().position(|p| p == &root) {
                            deferred_before = saved_list[..pos]
                                .iter()
                                .filter(|p| *p != &root)
                                .cloned()
                                .collect();
                            deferred_after = saved_list[pos + 1..]
                                .iter()
                                .filter(|p| *p != &root)
                                .cloned()
                                .collect();
                        } else {
                            // Keep saved tabs ahead of a newly opened CLI tab, matching previous order.
                            deferred_before = saved_list.iter().filter(|p| *p != &root).cloned().collect();
                        }
                        return Ok(StartupPrimaryOutcome {
                            primary,
                            deferred_before,
                            deferred_after,
                            failure,
                            cli_focus_root,
                            cli_non_git_dir,
                            cli_error,
                        });
                    }
                    Err(e) => cli_error = Some(format!("Cannot open repo: {e}")),
                }
            }
            Ok(None) => {
                if cli_path.is_dir() {
                    cli_non_git_dir = Some(cli_path);
                } else {
                    cli_error = Some(format!(
                        "Cannot open repo: Not a Git repository ({})",
                        cli_path.display()
                    ));
                }
            }
            Err(e) => cli_error = Some(format!("Cannot open repo: {e}")),
        }
    }

    if !saved_list.is_empty() {
        let active_idx = saved_active_idx.min(saved_list.len() - 1);
        let active_path = &saved_list[active_idx];
        deferred_before = saved_list[..active_idx].to_vec();
        deferred_after = saved_list[active_idx + 1..].to_vec();
        match GitEngine::open(active_path) {
            Ok(engine) => match OpenRepoTab::load_data_blocking(engine) {
                Ok(data) => primary = Some(data),
                Err(e) => {
                    let plain = matches!(
                        e.downcast_ref::<HedgehogError>(),
                        Some(HedgehogError::NotARepository(_))
                    );
                    if had_saved_state || !plain {
                        failure = Some(e.to_string());
                    }
                }
            },
            Err(e) => {
                let plain = matches!(e, HedgehogError::NotARepository(_));
                if had_saved_state || !plain {
                    failure = Some(e.to_string());
                }
            }
        }
    }

    Ok(StartupPrimaryOutcome {
        primary,
        deferred_before,
        deferred_after,
        failure,
        cli_focus_root,
        cli_non_git_dir,
        cli_error,
    })
}

#[cfg(test)]
struct StartupRestoreOutcome {
    loaded: Vec<LoadedRepoData>,
    failure: Option<String>,
    cli_focus_root: Option<PathBuf>,
    cli_error: Option<String>,
}

#[cfg(test)]
fn restore_tabs(
    saved_repo_paths: Option<Vec<PathBuf>>,
    initial_repo_path: Option<PathBuf>,
) -> hedgehog_core::Result<StartupRestoreOutcome> {
    let had_saved_state = saved_repo_paths.is_some();
    let phase1 = restore_primary_tab(saved_repo_paths, 0, initial_repo_path)?;
    let primary_root = phase1.primary.as_ref().map(|d| d.engine.repo_path.clone());
    let mut failure = phase1.failure;
    let mut out = Vec::new();
    for group in phase1.deferred_before.chunks(2) {
        let (batch, err) = load_deferred_tab_batch(group, primary_root.as_deref(), had_saved_state);
        if let Some(e) = err {
            failure.get_or_insert(e);
        }
        for data in batch {
            if !out
                .iter()
                .any(|d: &LoadedRepoData| d.engine.repo_path == data.engine.repo_path)
            {
                out.push(data);
            }
        }
    }
    if let Some(primary) = phase1.primary
        && !out.iter().any(|d| d.engine.repo_path == primary.engine.repo_path)
    {
        out.push(primary);
    }
    for group in phase1.deferred_after.chunks(2) {
        let (batch, err) = load_deferred_tab_batch(group, primary_root.as_deref(), had_saved_state);
        if let Some(e) = err {
            failure.get_or_insert(e);
        }
        for data in batch {
            if !out.iter().any(|d| d.engine.repo_path == data.engine.repo_path) {
                out.push(data);
            }
        }
    }
    Ok(StartupRestoreOutcome {
        loaded: out,
        failure,
        cli_focus_root: phase1.cli_focus_root,
        cli_error: phase1.cli_error,
    })
}

/// Also accept an archive wrapper directory with one nested repository.
fn resolve_repository(dir: &std::path::Path) -> hedgehog_core::Result<Option<GitEngine>> {
    let open = |path: &std::path::Path| match GitEngine::open(path) {
        Ok(engine) => Ok(Some(engine)),
        Err(HedgehogError::NotARepository(_)) => Ok(None),
        Err(e) => Err(e),
    };
    if let Some(engine) = open(dir)? {
        return Ok(Some(engine));
    }
    let mut subdirs = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.file_name().is_none_or(|n| n != "__MACOSX"));
    match (subdirs.next(), subdirs.next()) {
        (Some(first), None) => open(&first),
        _ => Ok(None),
    }
}

fn user_home_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
}

fn default_folder_hint() -> String {
    user_home_dir()
        .or_else(|| std::env::current_dir().ok())
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

fn is_unsafe_init_directory(path: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let p_norm = norm(path);
    if path.parent().is_none() || p_norm.parent().is_none() {
        return true;
    }
    let Some(home) = user_home_dir() else {
        return false;
    };
    let h_norm = norm(&home);
    #[cfg(target_os = "windows")]
    {
        p_norm
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(h_norm.to_string_lossy().trim_end_matches(['\\', '/']))
    }
    #[cfg(not(target_os = "windows"))]
    {
        p_norm == h_norm
    }
}

fn format_batch_fetch_outcome(
    ok: usize,
    failed: usize,
    total: usize,
    first_err: Option<&str>,
    lang: crate::i18n::AppLanguage,
) -> (ToastKind, String) {
    if total == 0 {
        return (
            ToastKind::Info,
            lang.t(
                "Workspace has no repositories to fetch.",
                "워크스페이스에 Fetch할 저장소가 없습니다.",
            )
            .to_string(),
        );
    }
    if ok == 0 {
        let detail = first_err.map(|e| format!(" ({e})")).unwrap_or_default();
        return (
            ToastKind::Error,
            match lang {
                crate::i18n::AppLanguage::En => {
                    format!("Batch fetch failed for all {failed} repositories{detail}")
                }
                crate::i18n::AppLanguage::Ko => {
                    format!("저장소 {failed}개 일괄 Fetch 모두 실패{detail}")
                }
            },
        );
    }
    if failed > 0 {
        return (
            ToastKind::Error,
            match lang {
                crate::i18n::AppLanguage::En => {
                    format!("Batch fetched {ok}/{total} repositories ({failed} failed)")
                }
                crate::i18n::AppLanguage::Ko => {
                    format!("저장소 {ok}/{total}개 Fetch 완료 ({failed}개 실패)")
                }
            },
        );
    }
    (
        ToastKind::Success,
        match lang {
            crate::i18n::AppLanguage::En => format!("Batch fetched {ok} repositories"),
            crate::i18n::AppLanguage::Ko => format!("저장소 {ok}개 일괄 Fetch 완료"),
        },
    )
}

fn sanitize_worktree_dir_name(branch: &str) -> Option<String> {
    let safe: String = branch
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ => c,
        })
        .collect();
    let trimmed = safe.trim_matches(['.', ' ']);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn expand_user_path(raw: &str) -> Option<PathBuf> {
    let mut trimmed = raw.trim();
    if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        trimmed = trimmed[1..trimmed.len() - 1].trim();
    }
    if trimmed.is_empty() {
        return None;
    }
    let expanded = if trimmed == "~" {
        user_home_dir()?
    } else if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        let home = user_home_dir()?;
        // Strip repeated leading separators so `~//repo` or `~\\repo` never drops `home` to `/`!
        let rel = rest.trim_start_matches(['/', '\\']);
        if rel.is_empty() {
            home
        } else {
            let rel_path = PathBuf::from(rel);
            if rel_path.is_absolute() {
                return None;
            }
            home.join(rel_path)
        }
    } else {
        PathBuf::from(trimmed)
    };
    expanded.is_absolute().then_some(expanded)
}

/// Selects the terminal slot matching `(slot_id, expected_gen)` when an async PTY spawn
/// completes, ensuring closed or superseded tabs never overwrite or hijack another worktree tab.
fn resolve_terminal_attach_index(slots: &[(String, u64)], slot_id: &str, expected_gen: u64) -> Option<usize> {
    slots
        .iter()
        .position(|(id, slot_gen)| id == slot_id && *slot_gen == expected_gen)
}

/// Returns `true` when closing the application window must be intercepted with an unsaved-edits
/// confirmation prompt.
fn should_block_window_close(allow_window_close: bool, unsaved_files: usize) -> bool {
    !allow_window_close && unsaved_files > 0
}

fn is_editing_conflict_modal(modal: &ModalKind, suspended: Option<&ModalKind>) -> bool {
    matches!(modal, ModalKind::EditConflictHunk { .. })
        || matches!(suspended, Some(ModalKind::EditConflictHunk { .. }))
}

fn suspend_modal_for_confirm(modal: &mut ModalKind, suspended: &mut Option<ModalKind>, confirm: ModalKind) {
    if !matches!(modal, ModalKind::None | ModalKind::Confirm { .. }) && suspended.is_none() {
        *suspended = Some(std::mem::replace(modal, confirm));
    } else {
        *modal = confirm;
    }
}

fn dismiss_modal_or_restore_suspended(modal: &mut ModalKind, suspended: &mut Option<ModalKind>) {
    if matches!(modal, ModalKind::Confirm { .. })
        && let Some(prev) = suspended.take()
    {
        *modal = prev;
    } else {
        *modal = ModalKind::None;
        *suspended = None;
    }
}

fn next_active_terminal_after_close(active: usize, closed: usize, remaining_len: usize) -> usize {
    if remaining_len == 0 {
        0
    } else if closed < active {
        active - 1
    } else if active >= remaining_len {
        remaining_len - 1
    } else {
        active
    }
}

fn resolve_initial_push_tag_selection(tags: &[PushTagEntry], requested: Option<&str>) -> Option<usize> {
    if let Some(req) = requested {
        // Always check exact `full_ref` first so a tag literally named `refs/tags/v1`
        // (`refs/tags/refs/tags/v1`) can never hijack selecting `refs/tags/v1`.
        if let Some(idx) = tags.iter().position(|t| t.full_ref == req) {
            return Some(idx);
        }
        if !req.starts_with("refs/tags/") {
            let mut by_name = tags
                .iter()
                .enumerate()
                .filter_map(|(i, t)| (t.name == req).then_some(i));
            if let (Some(idx), None) = (by_name.next(), by_name.next()) {
                return Some(idx);
            }
        }
        return None;
    }
    (tags.len() == 1).then_some(0)
}

fn resolve_restart_terminal_cwd(saved_cwd: &std::path::Path, repo_root: &std::path::Path) -> PathBuf {
    if saved_cwd.is_dir() {
        saved_cwd.to_path_buf()
    } else {
        repo_root.to_path_buf()
    }
}

fn filter_push_tag_indices(tags: &[PushTagEntry], query_lower: &str) -> Option<Arc<[usize]>> {
    if query_lower.is_empty() {
        return None;
    }
    let match_full_ref = query_lower.starts_with("refs/tags/");
    let match_oid = query_lower.len() >= 4 && query_lower.bytes().all(|b| b.is_ascii_hexdigit());
    let indices: Arc<[usize]> = tags
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry.name_lower.contains(query_lower)
                || (match_full_ref && entry.full_ref_lower.contains(query_lower))
                || (match_oid
                    && entry.oid.len() >= query_lower.len()
                    && entry.oid[..query_lower.len()].eq_ignore_ascii_case(query_lower))
        })
        .map(|(i, _)| i)
        .collect();
    Some(indices)
}

fn is_push_tag_index_visible(
    tags: &[PushTagEntry],
    filtered: Option<&[usize]>,
    selected_idx: Option<usize>,
    selected_ref: &str,
) -> bool {
    let Some(idx) = selected_idx else {
        return false;
    };
    if !tags.get(idx).is_some_and(|t| t.full_ref == selected_ref) {
        return false;
    }
    match filtered {
        None => true,
        Some(indices) => indices.binary_search(&idx).is_ok(),
    }
}

fn resolve_push_tag_enter_selection(
    tags: &[PushTagEntry],
    filtered: Option<&[usize]>,
    raw_query: &str,
    query_lower: &str,
) -> Option<usize> {
    match filtered {
        Some([only]) => Some(*only),
        Some(indices) => {
            if query_lower.is_empty() {
                return None;
            }
            // Prefer exact case-sensitive `full_ref`, then case-insensitive `full_ref`,
            // then exact case-sensitive `name`, then case-insensitive `name`.
            let mut exact_ref = indices
                .iter()
                .copied()
                .filter(|&i| tags.get(i).is_some_and(|t| t.full_ref == raw_query));
            if let (Some(idx), None) = (exact_ref.next(), exact_ref.next()) {
                return Some(idx);
            }
            let mut exact_ref_lower = indices
                .iter()
                .copied()
                .filter(|&i| tags.get(i).is_some_and(|t| t.full_ref_lower == query_lower));
            if let (Some(idx), None) = (exact_ref_lower.next(), exact_ref_lower.next()) {
                return Some(idx);
            }
            let mut exact_case = indices
                .iter()
                .copied()
                .filter(|&i| tags.get(i).is_some_and(|t| t.name == raw_query));
            if let (Some(idx), None) = (exact_case.next(), exact_case.next()) {
                return Some(idx);
            }
            let mut exact_lower = indices
                .iter()
                .copied()
                .filter(|&i| tags.get(i).is_some_and(|t| t.name_lower == query_lower));
            match (exact_lower.next(), exact_lower.next()) {
                (Some(idx), None) => Some(idx),
                _ => None,
            }
        }
        None => (tags.len() == 1).then_some(0),
    }
}

/// Returns `true` iff a rebase or GitFlow finish actually mutated repository state (succeeded,
/// entered an in-progress merge/rebase state, or moved `HEAD`), so rejected pre-checks never
/// wipe the user's Undo history.
pub(crate) fn should_clear_undo_after_operation(
    succeeded: bool,
    state_after: hedgehog_core::RepoState,
    head_before: &(Option<String>, Option<String>),
    head_after: &(Option<String>, Option<String>),
) -> bool {
    succeeded || state_after != hedgehog_core::RepoState::Clean || head_before != head_after
}

#[cfg(test)]
mod tests {
    use super::{
        PushTagEntry, editor_content, filter_push_tag_indices, is_push_tag_index_visible,
        next_active_terminal_after_close, resolve_initial_push_tag_selection,
        resolve_push_tag_enter_selection, resolve_restart_terminal_cwd,
    };

    #[test]
    fn restart_terminal_preserves_existing_worktree_cwd_and_falls_back_when_removed() {
        let base = std::env::temp_dir().join(format!("hedgehog_wt_cwd_{}", uuid::Uuid::new_v4()));
        let wt = base.join("wt-feature");
        std::fs::create_dir_all(&wt).unwrap();
        assert_eq!(resolve_restart_terminal_cwd(&wt, &base), wt);
        std::fs::remove_dir_all(&wt).unwrap();
        assert_eq!(resolve_restart_terminal_cwd(&wt, &base), base);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn editor_rejects_changed_or_binary_files_and_preserves_crlf() {
        assert_eq!(editor_content("old", "external", "edit"), None);
        assert_eq!(editor_content("\0", "\0", ""), None);
        assert_eq!(
            editor_content("one\r\n", "one\r\n", "two\n").as_deref(),
            Some("two\r\n")
        );
        assert_eq!(editor_content("one", "one", "two").as_deref(), Some("two"));
    }

    #[test]
    fn push_tag_filter_guards_hidden_selection_and_resolves_enter_safely() {
        let tags = vec![
            PushTagEntry::new("refs/tags/v1.0.0".into(), "v1.0.0".into(), "aaaa1111".into()),
            PushTagEntry::new("refs/tags/v2.0.0".into(), "v2.0.0".into(), "bbbb2222".into()),
            PushTagEntry::new(
                "refs/tags/v2.0.0-rc.1".into(),
                "v2.0.0-rc.1".into(),
                "cccc3333".into(),
            ),
        ];

        // Initially unfiltered, index 0 (v1.0.0) is visible.
        assert!(is_push_tag_index_visible(
            &tags,
            None,
            Some(0),
            "refs/tags/v1.0.0"
        ));

        // Filtering for "v2" hides v1.0.0 so a stale previous selection cannot be pushed.
        let v2_filtered = filter_push_tag_indices(&tags, "v2").unwrap();
        assert_eq!(&*v2_filtered, &[1, 2]);
        assert!(!is_push_tag_index_visible(
            &tags,
            Some(&v2_filtered),
            Some(0),
            "refs/tags/v1.0.0"
        ));
        // Multiple matches ("v2") do not auto-select anything on Enter.
        assert_eq!(
            resolve_push_tag_enter_selection(&tags, Some(&v2_filtered), "v2", "v2"),
            None
        );

        // Exact query "v2.0.0" disambiguates to index 1 (without pushing).
        let exact_filtered = filter_push_tag_indices(&tags, "v2.0.0").unwrap();
        assert_eq!(&*exact_filtered, &[1, 2]);
        assert_eq!(
            resolve_push_tag_enter_selection(&tags, Some(&exact_filtered), "v2.0.0", "v2.0.0"),
            Some(1)
        );

        // Unique match ("rc.1") resolves directly to index 2.
        let unique_filtered = filter_push_tag_indices(&tags, "rc.1").unwrap();
        assert_eq!(&*unique_filtered, &[2]);
        assert_eq!(
            resolve_push_tag_enter_selection(&tags, Some(&unique_filtered), "rc.1", "rc.1"),
            Some(2)
        );
        assert!(is_push_tag_index_visible(
            &tags,
            Some(&unique_filtered),
            Some(2),
            "refs/tags/v2.0.0-rc.1"
        ));

        // Overlapping tag names (`refs/tags/refs/tags/v1` before `refs/tags/v1`) and cased tags (`v1` vs `V1`).
        let tricky = vec![
            PushTagEntry::new(
                "refs/tags/refs/tags/v1".into(),
                "refs/tags/v1".into(),
                "11111111".into(),
            ),
            PushTagEntry::new("refs/tags/v1".into(), "v1".into(), "22222222".into()),
            PushTagEntry::new("refs/tags/V1".into(), "V1".into(), "33333333".into()),
        ];
        assert_eq!(
            resolve_initial_push_tag_selection(&tricky, Some("refs/tags/v1")),
            Some(1),
            "exact full_ref match must never be hijacked by a tag whose short name is `refs/tags/v1`"
        );
        assert_eq!(
            resolve_initial_push_tag_selection(&tricky, Some("refs/tags/refs/tags/v1")),
            Some(0)
        );
        let f_v1 = filter_push_tag_indices(&tricky, "v1").unwrap();
        assert_eq!(
            resolve_push_tag_enter_selection(&tricky, Some(&f_v1), "V1", "v1"),
            Some(2)
        );
        assert_eq!(
            resolve_push_tag_enter_selection(&tricky, Some(&f_v1), "v1", "v1"),
            Some(1)
        );
        // Searching full ref `refs/tags/v1` MUST include `refs/tags/v1` and select index 1,
        // NOT hijack onto index 0 (`refs/tags/refs/tags/v1`).
        let f_full = filter_push_tag_indices(&tricky, "refs/tags/v1").unwrap();
        assert!(f_full.contains(&1));
        assert_eq!(
            resolve_push_tag_enter_selection(&tricky, Some(&f_full), "refs/tags/v1", "refs/tags/v1"),
            Some(1)
        );
        assert_eq!(
            resolve_push_tag_enter_selection(&tricky, Some(&f_full), "refs/tags/V1", "refs/tags/v1"),
            Some(2)
        );
        // Short 1-3 char hex queries must NOT falsely match unrelated tags by commit OID prefix.
        let oid_tricky = vec![
            PushTagEntry::new("refs/tags/release".into(), "release".into(), "abcdef12".into()),
            PushTagEntry::new("refs/tags/stable".into(), "stable".into(), "99999999".into()),
        ];
        let f_short_hex = filter_push_tag_indices(&oid_tricky, "abc").unwrap();
        assert!(f_short_hex.is_empty());
        let f_oid4 = filter_push_tag_indices(&oid_tricky, "abcd").unwrap();
        assert_eq!(&*f_oid4, &[0]);
    }

    #[test]
    fn closing_earlier_terminal_tab_preserves_active_terminal() {
        // Tabs [T0, T1, T2]: active=T2 (idx 2), close T0 (idx 0) -> remaining=2, active becomes 1 (still T2!).
        assert_eq!(next_active_terminal_after_close(2, 0, 2), 1);
        // Active=T1 (idx 1), close T0 (idx 0) -> remaining=2, active becomes 0 (still T1!).
        assert_eq!(next_active_terminal_after_close(1, 0, 2), 0);
        // Active=T1 (idx 1), close T2 (idx 2) -> remaining=2, active stays 1 (still T1!).
        assert_eq!(next_active_terminal_after_close(1, 2, 2), 1);
        // Active=T2 (idx 2), close T2 (idx 2) -> remaining=2, clamps to 1.
        assert_eq!(next_active_terminal_after_close(2, 2, 2), 1);
        // Closing last tab -> 0.
        assert_eq!(next_active_terminal_after_close(0, 0, 0), 0);
    }

    #[test]
    fn refs_history_fingerprint_invalidates_when_stashes_change() {
        use super::refs_history_fingerprint;
        use hedgehog_core::{GitRef, RepoSummary, StashEntry};
        use std::path::PathBuf;

        let summary = RepoSummary {
            path: PathBuf::from("."),
            name: "demo".into(),
            head_branch: Some("main".into()),
            head_oid: Some("1111111111111111111111111111111111111111".into()),
            is_detached: false,
            state: hedgehog_core::RepoState::Clean,
            ahead: 0,
            behind: 0,
            gitflow_initialized: false,
            gitflow_config: Default::default(),
            lfs_installed: false,
            user_name: String::new(),
            user_email: String::new(),
            signing_enabled: false,
            signing_format: "openpgp".into(),
        };
        let refs: Vec<GitRef> = Vec::new();
        let fp_empty = refs_history_fingerprint(Some(&summary), Some(&refs), Some(&[]));
        let stash_a = vec![StashEntry {
            index: 0,
            oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            message: "WIP on main".into(),
            ref_name: "stash@{0}".into(),
            timestamp: 1,
        }];
        let fp_with_stash = refs_history_fingerprint(Some(&summary), Some(&refs), Some(&stash_a));
        assert_ne!(
            fp_empty, fp_with_stash,
            "creating a stash must invalidate history_fingerprint so the commit graph refreshes"
        );
    }

    #[test]
    fn restore_tabs_coordinates_saved_tabs_and_cli_repo_without_race() {
        use super::restore_tabs;
        use hedgehog_core::GitEngine;

        let dir_saved = std::env::temp_dir().join(format!("hedgehog_s1_{}", uuid::Uuid::new_v4()));
        let dir_cli = std::env::temp_dir().join(format!("hedgehog_s2_{}", uuid::Uuid::new_v4()));
        let e1 = GitEngine::init_repo(&dir_saved, "main").unwrap();
        let e2 = GitEngine::init_repo(&dir_cli, "main").unwrap();

        let res = restore_tabs(Some(vec![e1.repo_path.clone()]), Some(e2.repo_path.clone())).unwrap();
        assert_eq!(res.loaded.len(), 2);
        assert_eq!(res.cli_focus_root.as_ref(), Some(&e2.repo_path));
        assert!(res.failure.is_none());
        assert!(res.cli_error.is_none());

        // Passing a CLI path that is already in saved tabs must NOT create duplicates.
        let dedup = restore_tabs(Some(vec![e1.repo_path.clone()]), Some(e1.repo_path.clone())).unwrap();
        assert_eq!(dedup.loaded.len(), 1);
        assert_eq!(dedup.cli_focus_root.as_ref(), Some(&e1.repo_path));

        let _ = std::fs::remove_dir_all(&dir_saved);
        let _ = std::fs::remove_dir_all(&dir_cli);
    }

    #[test]
    fn expand_user_path_handles_double_slashes_quotes_and_rejects_relative_paths() {
        use super::{expand_user_path, sanitize_worktree_dir_name, user_home_dir};

        assert!(expand_user_path("").is_none());
        assert!(expand_user_path("   ").is_none());
        assert!(expand_user_path("\"   \"").is_none());
        assert!(expand_user_path("'   '").is_none());
        assert!(expand_user_path("relative/path").is_none());
        assert!(expand_user_path(".").is_none());

        if let Some(home) = user_home_dir() {
            assert_eq!(expand_user_path("~"), Some(home.clone()));
            assert_eq!(expand_user_path("~//my-repo"), Some(home.join("my-repo")));
            assert_eq!(expand_user_path("'~/quoted'"), Some(home.join("quoted")));
            assert_eq!(expand_user_path("\"  ~/spaced  \""), Some(home.join("spaced")));
        }

        assert_eq!(sanitize_worktree_dir_name("."), None);
        assert_eq!(sanitize_worktree_dir_name("..."), None);
        assert_eq!(
            sanitize_worktree_dir_name("feat/login"),
            Some("feat-login".into())
        );
    }

    #[test]
    fn unsafe_init_directory_blocks_home_and_root_and_batch_fetch_reports_failures() {
        use super::{
            ToastKind, analyze_crlf, edited_matches_original, format_batch_fetch_outcome,
            is_unsafe_init_directory, user_home_dir,
        };
        use crate::i18n::AppLanguage;

        if let Some(home) = user_home_dir() {
            assert!(is_unsafe_init_directory(&home));
            assert!(!is_unsafe_init_directory(&home.join("projects").join("demo")));
        }
        #[cfg(target_os = "windows")]
        assert!(is_unsafe_init_directory(std::path::Path::new("C:\\")));
        #[cfg(not(target_os = "windows"))]
        assert!(is_unsafe_init_directory(std::path::Path::new("/")));

        let (k_empty, _) = format_batch_fetch_outcome(0, 0, 0, None, AppLanguage::En);
        assert_eq!(k_empty, ToastKind::Info);
        let (k_all_fail, msg_fail) = format_batch_fetch_outcome(0, 3, 3, Some("net error"), AppLanguage::En);
        assert_eq!(k_all_fail, ToastKind::Error);
        assert!(msg_fail.contains("3"));
        let (k_partial, msg_part) = format_batch_fetch_outcome(1, 2, 3, Some("err"), AppLanguage::En);
        assert_eq!(k_partial, ToastKind::Error);
        assert!(msg_part.contains("1/3"));
        let (k_ok, _) = format_batch_fetch_outcome(2, 0, 2, None, AppLanguage::En);
        assert_eq!(k_ok, ToastKind::Success);

        // Zero-allocation CRLF matching check.
        let crlf = "line1\r\nline2\r\nline3\r\n";
        let (is_crlf, cnt) = analyze_crlf(crlf);
        assert!(is_crlf);
        assert_eq!(cnt, 3);
        assert!(edited_matches_original(
            crlf,
            is_crlf,
            cnt,
            "line1\nline2\nline3\n"
        ));
        assert!(edited_matches_original(crlf, is_crlf, cnt, crlf));
        assert!(!edited_matches_original(
            crlf,
            is_crlf,
            cnt,
            "line1\nlineX\nline3\n"
        ));
        assert!(!edited_matches_original(crlf, is_crlf, cnt, "line1\nline2\n"));
    }

    #[test]
    fn terminal_slot_attach_and_window_close_guard_rules() {
        use super::{resolve_terminal_attach_index, should_block_window_close};

        let slots = vec![
            ("main".to_string(), 1),
            ("wt-a".to_string(), 2),
            ("wt-b".to_string(), 1),
        ];
        // Matches exact (slot_id, spawn_gen) so async spawn attaches strictly to its own worktree tab.
        assert_eq!(resolve_terminal_attach_index(&slots, "wt-a", 2), Some(1));
        assert_eq!(resolve_terminal_attach_index(&slots, "wt-b", 1), Some(2));
        // Stale generation from an older spawn/restart is rejected cleanly.
        assert_eq!(resolve_terminal_attach_index(&slots, "wt-a", 1), None);
        // Closed worktree tab returns None so its replacement session is dropped instead of clobbering another tab.
        assert_eq!(resolve_terminal_attach_index(&slots, "wt-closed", 1), None);

        // Window close guard blocks closing when unsaved drafts exist and confirmation has not been granted.
        assert!(should_block_window_close(false, 1));
        assert!(should_block_window_close(false, 3));
        assert!(!should_block_window_close(false, 0));
        assert!(!should_block_window_close(true, 3));

        // Cancelling a close confirmation opened while editing a conflict hunk MUST restore EditConflictHunk.
        use super::{
            DestructiveAction, ModalKind, dismiss_modal_or_restore_suspended, is_editing_conflict_modal,
            suspend_modal_for_confirm,
        };
        let mut modal = ModalKind::EditConflictHunk { hunk_id: 2 };
        let mut suspended = None;
        assert!(is_editing_conflict_modal(&modal, suspended.as_ref()));

        let confirm = ModalKind::Confirm {
            root: std::path::PathBuf::from("/repo"),
            action: DestructiveAction::CloseWindowWithUnsavedEdits {
                repo_count: 1,
                file_count: 1,
            },
        };
        suspend_modal_for_confirm(&mut modal, &mut suspended, confirm.clone());
        assert_eq!(modal, confirm);
        assert_eq!(suspended, Some(ModalKind::EditConflictHunk { hunk_id: 2 }));
        // Clicking close a second time while Confirm is open must STILL detect the suspended conflict edit!
        assert!(is_editing_conflict_modal(&modal, suspended.as_ref()));
        suspend_modal_for_confirm(&mut modal, &mut suspended, confirm.clone());
        assert_eq!(suspended, Some(ModalKind::EditConflictHunk { hunk_id: 2 }));

        // Cancelling (or pressing Escape) restores EditConflictHunk intact without discarding the draft!
        dismiss_modal_or_restore_suspended(&mut modal, &mut suspended);
        assert_eq!(modal, ModalKind::EditConflictHunk { hunk_id: 2 });
        assert_eq!(suspended, None);

        // Dismissing EditConflictHunk itself closes normally to None.
        dismiss_modal_or_restore_suspended(&mut modal, &mut suspended);
        assert_eq!(modal, ModalKind::None);
        assert_eq!(suspended, None);

        // Undo stack must survive rejected rebase / GitFlow pre-checks and clear only on real mutation.
        use super::should_clear_undo_after_operation;
        let same_head = (Some("main".to_string()), Some("aaaa1111".to_string()));
        let moved_head = (Some("main".to_string()), Some("bbbb2222".to_string()));
        assert!(!should_clear_undo_after_operation(
            false,
            hedgehog_core::RepoState::Clean,
            &same_head,
            &same_head,
        ));
        assert!(should_clear_undo_after_operation(
            true,
            hedgehog_core::RepoState::Clean,
            &same_head,
            &same_head,
        ));
        assert!(should_clear_undo_after_operation(
            false,
            hedgehog_core::RepoState::Rebasing,
            &same_head,
            &same_head,
        ));
        assert!(should_clear_undo_after_operation(
            false,
            hedgehog_core::RepoState::Clean,
            &same_head,
            &moved_head,
        ));
    }

    #[test]
    fn unsaved_conflict_drafts_survive_external_disk_changes_and_clean_refreshes() {
        use super::{prune_clean_conflict_state, reconcile_reopened_conflict_draft};
        use hedgehog_core::merge::parse_conflict_file;
        use hedgehog_core::{ConflictChoice, HedgehogError};

        let conflict_src = "head\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feat\ntail\n";
        let changed_src = "head-edited\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feat\ntail\n";

        let mut draft = parse_conflict_file("a.txt", conflict_src);
        draft.set_choice(0, ConflictChoice::Custom, Some("my manual resolution".into()));
        let untouched = parse_conflict_file("b.txt", conflict_src);

        // 1. Background clean refresh MUST preserve unsaved active conflict & background drafts,
        //    while pruning unmodified conflict entries.
        let mut active = Some(draft.clone());
        let mut drafts = std::collections::HashMap::new();
        drafts.insert("a.txt".into(), draft.clone());
        drafts.insert("b.txt".into(), untouched.clone());

        assert!(!prune_clean_conflict_state(true, false, &mut active, &mut drafts));
        assert!(active.is_some(), "unsaved active conflict must be preserved");
        assert!(
            drafts.contains_key("a.txt"),
            "unsaved background draft must be preserved"
        );
        assert!(!drafts.contains_key("b.txt"), "unmodified draft should be pruned");

        let mut untouched_active = Some(untouched);
        assert!(prune_clean_conflict_state(
            true,
            false,
            &mut untouched_active,
            &mut drafts
        ));
        assert!(untouched_active.is_none());

        // 2. Reopening a conflict file whose disk content changed externally MUST keep the unsaved
        //    draft and report `disk_changed = true`.
        let fresh_changed = parse_conflict_file("a.txt", changed_src);
        let (chosen, disk_changed) =
            reconcile_reopened_conflict_draft(Some(draft.clone()), Ok(fresh_changed)).unwrap();
        assert!(disk_changed);
        assert_eq!(chosen.render_output(), "head\nmy manual resolution\ntail\n");

        // 3. Even if an external tool removed all conflict markers (`load_conflict_file` returns Err),
        //    the unsaved draft MUST still be preserved.
        let (chosen_err, disk_changed_err) =
            reconcile_reopened_conflict_draft(Some(draft), Err(HedgehogError::Conflict("no markers".into())))
                .unwrap();
        assert!(disk_changed_err);
        assert_eq!(chosen_err.render_output(), "head\nmy manual resolution\ntail\n");
    }

    #[test]
    fn restore_primary_tab_loads_only_active_tab_first_and_defers_inactive_tabs() {
        use super::{load_deferred_tab_batch, restore_primary_tab};
        use hedgehog_core::GitEngine;

        let base = std::env::temp_dir().join(format!("hedgehog_startup_{}", uuid::Uuid::new_v4()));
        let e0 = GitEngine::init_repo(base.join("r0"), "main").unwrap();
        let e1 = GitEngine::init_repo(base.join("r1"), "main").unwrap();
        let e2 = GitEngine::init_repo(base.join("r2"), "main").unwrap();
        let e_cli = GitEngine::init_repo(base.join("cli"), "main").unwrap();
        let sub = e0.repo_path.join("subdir");
        std::fs::create_dir_all(&sub).unwrap();

        // 1. Saved session with active tab in the middle: Phase 1 loads ONLY `e1`, deferring `e0`
        //    before and `e2` after so the splash screen dismisses immediately without waiting for
        //    inactive tabs.
        let phase1 = restore_primary_tab(
            Some(vec![
                e0.repo_path.clone(),
                e1.repo_path.clone(),
                e2.repo_path.clone(),
            ]),
            1,
            None,
        )
        .unwrap();
        assert_eq!(
            phase1.primary.as_ref().map(|d| &d.engine.repo_path),
            Some(&e1.repo_path)
        );
        assert_eq!(phase1.deferred_before, vec![e0.repo_path.clone()]);
        assert_eq!(phase1.deferred_after, vec![e2.repo_path.clone()]);
        assert!(phase1.failure.is_none());

        // 2. CLI repo not in saved tabs: Phase 1 loads ONLY `e_cli`, deferring `[e0, e1]` before it.
        let cli_phase1 = restore_primary_tab(
            Some(vec![e0.repo_path.clone(), e1.repo_path.clone()]),
            0,
            Some(e_cli.repo_path.clone()),
        )
        .unwrap();
        assert_eq!(
            cli_phase1.primary.as_ref().map(|d| &d.engine.repo_path),
            Some(&e_cli.repo_path)
        );
        assert_eq!(cli_phase1.cli_focus_root.as_ref(), Some(&e_cli.repo_path));
        assert_eq!(
            cli_phase1.deferred_before,
            vec![e0.repo_path.clone(), e1.repo_path.clone()]
        );
        assert!(cli_phase1.deferred_after.is_empty());

        // 3. CLI pointing to a subdirectory of saved repo `e0`: Phase 1 resolves & loads `e0`, and
        //    Phase 2 deduplicates `e0` cleanly while loading `e1`.
        let sub_phase1 = restore_primary_tab(
            Some(vec![e0.repo_path.clone(), e1.repo_path.clone()]),
            1,
            Some(sub),
        )
        .unwrap();
        let primary_root = sub_phase1.primary.as_ref().unwrap().engine.repo_path.clone();
        assert_eq!(primary_root, e0.repo_path);
        assert!(sub_phase1.deferred_before.is_empty());
        assert_eq!(sub_phase1.deferred_after, vec![e1.repo_path.clone()]);
        let (batch, err) =
            load_deferred_tab_batch(&sub_phase1.deferred_after, Some(primary_root.as_path()), true);
        assert!(err.is_none());
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].engine.repo_path, e1.repo_path);

        let _ = std::fs::remove_dir_all(&base);
    }
}
