use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepoState {
    Clean,
    Merging,
    Rebasing,
    CherryPicking,
    Reverting,
    Bisecting,
}

impl RepoState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Clean => "Clean",
            Self::Merging => "MERGING",
            Self::Rebasing => "REBASING",
            Self::CherryPicking => "CHERRY-PICKING",
            Self::Reverting => "REVERTING",
            Self::Bisecting => "BISECTING",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoSummary {
    pub path: PathBuf,
    pub name: String,
    pub head_branch: Option<String>,
    pub head_oid: Option<String>,
    pub is_detached: bool,
    pub state: RepoState,
    pub ahead: usize,
    pub behind: usize,
    pub gitflow_initialized: bool,
    #[serde(default)]
    pub gitflow_config: GitFlowConfig,
    pub lfs_installed: bool,
    pub user_name: String,
    pub user_email: String,
    pub signing_enabled: bool,
    pub signing_format: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefKind {
    LocalBranch,
    RemoteBranch,
    Tag,
    Head,
    Stash,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitRef {
    pub name: String,
    pub full_name: String,
    pub kind: RefKind,
    /// Target commit OID (peeled for annotated tags so commit graph highlighting matches).
    pub oid: String,
    /// Direct object OID stored in the ref itself (tag object OID for annotated tags,
    /// or commit OID for lightweight tags and branches).
    #[serde(default)]
    pub ref_oid: String,
    pub is_current: bool,
    pub upstream: Option<String>,
    #[serde(default)]
    pub push_remote: Option<String>,
    #[serde(default)]
    pub push_branch: Option<String>,
    pub ahead: usize,
    pub behind: usize,
}

impl GitRef {
    /// Returns the canonical namespace-local name (never prefixed with Git's
    /// disambiguation prefixes like `heads/` or `tags/`).
    pub fn canonical_name(&self) -> &str {
        match self.kind {
            RefKind::LocalBranch => self.full_name.strip_prefix("refs/heads/").unwrap_or(&self.name),
            RefKind::RemoteBranch => self.full_name.strip_prefix("refs/remotes/").unwrap_or(&self.name),
            RefKind::Tag => self.full_name.strip_prefix("refs/tags/").unwrap_or(&self.name),
            _ => &self.name,
        }
    }

    /// Returns the exact unpeeled object OID stored by this ref (falls back to `oid`
    /// if deserialized from an older snapshot lacking `ref_oid`).
    pub fn target_ref_oid(&self) -> &str {
        if self.ref_oid.is_empty() {
            &self.oid
        } else {
            &self.ref_oid
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteInfo {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeKind {
    Straight,
    MergeIn,
    BranchOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from_lane: usize,
    pub to_lane: usize,
    pub color_idx: usize,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitNode {
    pub oid: String,
    pub short_oid: String,
    pub parents: Vec<String>,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub subject: String,
    pub body: String,
    pub refs: Vec<GitRef>,
    pub is_signed: bool,
    pub lane: usize,
    pub color_idx: usize,
    pub incoming_edges: Vec<GraphEdge>,
    pub outgoing_edges: Vec<GraphEdge>,
    pub max_lanes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Unmerged,
    Untracked,
}

impl FileChangeKind {
    pub fn short_badge(&self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::TypeChanged => "T",
            Self::Unmerged => "!",
            Self::Untracked => "?",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub old_path: Option<String>,
    pub kind: FileChangeKind,
    pub staged: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkingTreeStatus {
    pub staged: Vec<FileChange>,
    pub unstaged: Vec<FileChange>,
    pub conflicted: Vec<FileChange>,
}

impl WorkingTreeStatus {
    pub fn total_changes(&self) -> usize {
        self.staged.len() + self.unstaged.len() + self.conflicted.len()
    }
    pub fn has_conflicts(&self) -> bool {
        !self.conflicted.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub content: String,
    /// Git's missing-final-newline marker belongs to the preceding line.
    #[serde(default)]
    pub no_newline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub index: usize,
    pub header: String,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub header_lines: Vec<String>,
    pub is_binary: bool,
    pub hunks: Vec<DiffHunk>,
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictChoice {
    Unresolved,
    Current,
    Incoming,
    BothCurrentFirst,
    BothIncomingFirst,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictHunk {
    pub id: usize,
    pub current_label: String,
    pub incoming_label: String,
    pub current_lines: Vec<String>,
    pub base_lines: Option<Vec<String>>,
    pub incoming_lines: Vec<String>,
    pub choice: ConflictChoice,
    pub custom_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConflictSegment {
    Clean(Vec<String>),
    Conflict(ConflictHunk),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictFile {
    pub path: String,
    pub segments: Vec<ConflictSegment>,
    #[serde(skip)]
    pub(crate) original: std::sync::Arc<str>,
}

impl ConflictFile {
    pub fn original_content(&self) -> &str {
        &self.original
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebaseAction {
    Pick,
    Reword,
    Edit,
    Squash,
    Fixup,
    Drop,
}

impl RebaseAction {
    pub fn keyword(&self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Reword => "reword",
            Self::Edit => "edit",
            Self::Squash => "squash",
            Self::Fixup => "fixup",
            Self::Drop => "drop",
        }
    }

    pub fn next(&self) -> Self {
        match self {
            Self::Pick => Self::Reword,
            Self::Reword => Self::Squash,
            Self::Squash => Self::Fixup,
            Self::Fixup => Self::Edit,
            Self::Edit => Self::Drop,
            Self::Drop => Self::Pick,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebaseTodoItem {
    pub action: RebaseAction,
    pub oid: String,
    pub short_oid: String,
    pub subject: String,
    pub new_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StashEntry {
    pub index: usize,
    pub oid: String,
    pub ref_name: String,
    pub message: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmoduleInfo {
    pub name: String,
    pub path: String,
    pub oid: String,
    pub status_char: char,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub head_oid: String,
    pub branch: Option<String>,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub is_main: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LfsFileInfo {
    pub oid: String,
    pub path: String,
    pub downloaded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookInfo {
    pub name: String,
    pub enabled: bool,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlameLine {
    pub oid: String,
    pub short_oid: String,
    pub author: String,
    pub timestamp: i64,
    pub line_no: usize,
    pub content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

impl ResetMode {
    pub fn flag(&self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Hard => "--hard",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PullMode {
    Merge,
    Rebase,
    FastForwardOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitFlowConfig {
    pub master_branch: String,
    pub develop_branch: String,
    pub feature_prefix: String,
    pub release_prefix: String,
    pub hotfix_prefix: String,
    pub version_tag_prefix: String,
}

impl Default for GitFlowConfig {
    fn default() -> Self {
        Self {
            master_branch: "main".into(),
            develop_branch: "develop".into(),
            feature_prefix: "feature/".into(),
            release_prefix: "release/".into(),
            hotfix_prefix: "hotfix/".into(),
            version_tag_prefix: "v".into(),
        }
    }
}
