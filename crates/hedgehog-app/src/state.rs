use crate::theme::HedgehogPalette;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;
use hedgehog_auth::{
    AppBackendConfig, AuthSession, CloudClient, CloudPatchRecord, GitHubClient, GitHubRepo, LaunchpadItem,
    ProviderKind, WorkspaceRecord, parse_github_owner_repo,
};
use hedgehog_core::merge::load_conflict_file;
use hedgehog_core::rebase::{
    execute_interactive_rebase, plan_interactive_rebase, rebase_abort, rebase_continue, rebase_skip,
};
use hedgehog_core::{
    BlameLine, CommitNode, ConflictChoice, ConflictFile, FileDiff, GitEngine, GitFlow, GitFlowConfig, GitRef,
    HedgehogError, HookInfo, LfsFileInfo, PullMode, RebaseTodoItem, RemoteInfo, RepoSummary, RepoWatcher,
    ResetMode, StashEntry, SubmoduleInfo, UndoActionKind, UndoManager, WorkingTreeStatus, WorktreeInfo,
};
use hedgehog_terminal::TerminalSession;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub const COMMIT_PAGE_SIZE: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainTab {
    Repository,
    Workspaces,
    Launchpad,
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
    Hunk {
        path: String,
        index: usize,
        request: uuid::Uuid,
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
    DeleteTag {
        name: String,
    },
    DropStash {
        index: usize,
        message: String,
    },
    RemoveWorktree {
        path: PathBuf,
        force: bool,
    },
    InitGitFlow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalKind {
    None,
    LoginGate,
    CloneRepo,
    EditIdentity {
        root: PathBuf,
    },
    AddRemote {
        root: PathBuf,
    },
    Reword {
        index: usize,
    },
    Push {
        root: PathBuf,
        branch: String,
        remote: Option<String>,
        track: bool,
    },
    CreateBranch {
        from_ref: Option<String>,
    },
    MergeBranchPicker,
    CreateTag {
        target_oid: String,
    },
    CreateStash,
    CreatePullRequest,
    GitFlowMenu,
    AddWorktree,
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

#[derive(Debug, Clone)]
pub struct CommitContextMenu {
    pub commit_oid: String,
    pub short_oid: String,
    pub subject: String,
    pub body: String,
    pub position: Point<Pixels>,
}

#[derive(Debug, Clone)]
pub struct SidebarSections {
    pub branches: bool,
    pub tags: bool,
    pub remotes: bool,
    pub stashes: bool,
    pub worktrees: bool,
    pub submodules: bool,
    pub pull_requests: bool,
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
            pull_requests: true,
            lfs_hooks: false,
        }
    }
}

// A draft belongs to one path in one tab. Keep the disk snapshot independent
// of the textarea so an external edit can never be mistaken for our draft.
struct EditorDraft {
    original: String,
    input: Entity<TextareaState>,
}

fn editor_content(original: &str, disk: &str, edited: &str) -> Option<String> {
    if disk != original || disk.contains('\0') || edited.contains('\0') {
        return None;
    }
    if original.contains("\r\n") && !original.replace("\r\n", "").contains('\n') {
        return Some(edited.replace("\r\n", "\n").replace('\n', "\r\n"));
    }
    Some(edited.to_owned())
}

pub struct OpenRepoTab {
    pub engine: GitEngine,
    pub summary: RepoSummary,
    pub refs: Vec<GitRef>,
    pub remotes: Vec<RemoteInfo>,
    pub commits: Vec<CommitNode>,
    pub commit_limit: usize,
    pub history_query: String,
    pub loading_history: bool,
    history_request: uuid::Uuid,
    refresh_request: uuid::Uuid,
    pub status: WorkingTreeStatus,
    pub stashes: Vec<StashEntry>,
    pub submodules: Vec<SubmoduleInfo>,
    pub worktrees: Vec<WorktreeInfo>,
    pub lfs_files: Vec<LfsFileInfo>,
    pub hooks: Vec<HookInfo>,
    pub repo_prs: Vec<LaunchpadItem>,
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
    pub active_diff_staged: bool,
    pub active_diff_untracked: bool,
    drafts: std::collections::HashMap<String, EditorDraft>,
    pub active_blame: Vec<BlameLine>,
    pub loading_blame: bool,
    pub loading_file: bool,
    file_request: uuid::Uuid,
    diff_request: uuid::Uuid,

    pub active_conflict: Option<ConflictFile>,
    pub rebase_onto: String,
    pub rebase_items: Vec<RebaseTodoItem>,

    // Worktree-aware embedded terminals
    pub terminals: Vec<TerminalSession>,
    pub active_terminal_idx: usize,
    pub terminal_scroll_handle: UniformListScrollHandle,
    pub last_terminal_version: u64,

    // Commit options & per-tab draft message
    pub amend_commit: bool,
    pub sign_commit: bool,
    pub draft_commit_summary: String,
    pub draft_commit_body: String,
    pub scroll_handle: UniformListScrollHandle,
}

#[derive(Clone, Default)]
pub struct CommitPreview {
    pub files: Arc<[FileDiff]>,
    pub error: Option<String>,
}

impl CommitPreview {
    fn load(engine: &GitEngine, oid: &str) -> Self {
        match engine.commit_diff(oid) {
            Ok(files) => Self {
                files: files.into(),
                error: None,
            },
            Err(e) => Self::failed(e),
        }
    }

    fn failed(error: impl std::fmt::Display) -> Self {
        Self {
            error: Some(error.to_string()),
            ..Self::default()
        }
    }
}

/// Send-safe repository snapshot loaded on a background thread so opening a repo
/// never blocks the UI thread or freezes loading animations.
pub struct LoadedRepoData {
    engine: GitEngine,
    summary: RepoSummary,
    refs: Vec<GitRef>,
    remotes: Vec<RemoteInfo>,
    commits: Vec<CommitNode>,
    status: WorkingTreeStatus,
    stashes: Vec<StashEntry>,
    submodules: Vec<SubmoduleInfo>,
    worktrees: Vec<WorktreeInfo>,
    lfs_files: Vec<LfsFileInfo>,
    hooks: Vec<HookInfo>,
    watcher: Option<RepoWatcher>,
    sign_commit: bool,
    terminals: Vec<TerminalSession>,
    selected_commit_idx: Option<usize>,
    commit_preview: CommitPreview,
    workspace_view: WorkspaceView,
}

/// Send-safe snapshot produced by background parallel refresh queries.
pub struct RefreshSnapshot {
    repo_path: PathBuf,
    summary: Option<RepoSummary>,
    refs: Option<Vec<GitRef>>,
    remotes: Option<Vec<RemoteInfo>>,
    commits: Option<Vec<CommitNode>>,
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
        // Execute independent native git queries concurrently to slash repo open latency
        let (summary, refs, remotes, commits, status, stashes, submodules, worktrees, lfs_files, hooks) =
            std::thread::scope(|s| {
                let eng = &engine;
                let t_summary = s.spawn(|| eng.summary());
                let t_refs = s.spawn(|| eng.list_refs().unwrap_or_default());
                let t_remotes = s.spawn(|| eng.list_remotes().unwrap_or_default());
                let t_commits = s.spawn(|| {
                    eng.load_commit_graph(COMMIT_PAGE_SIZE, 0, None)
                        .unwrap_or_default()
                });
                let t_status = s.spawn(|| eng.working_tree_status());
                let t_stashes = s.spawn(|| eng.list_stashes().unwrap_or_default());
                let t_submodules = s.spawn(|| eng.list_submodules().unwrap_or_default());
                let t_worktrees = s.spawn(|| eng.list_worktrees().unwrap_or_default());
                let t_lfs = s.spawn(|| eng.list_lfs_files().unwrap_or_default());
                let t_hooks = s.spawn(|| eng.list_hooks().unwrap_or_default());

                (
                    t_summary.join().unwrap(),
                    t_refs.join().unwrap(),
                    t_remotes.join().unwrap(),
                    t_commits.join().unwrap(),
                    t_status.join().unwrap(),
                    t_stashes.join().unwrap(),
                    t_submodules.join().unwrap(),
                    t_worktrees.join().unwrap(),
                    t_lfs.join().unwrap(),
                    t_hooks.join().unwrap(),
                )
            });
        let summary = summary?;
        let status = status?;
        let watcher = RepoWatcher::watch(&engine.repo_path).ok();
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

        Ok(LoadedRepoData {
            engine,
            summary,
            refs,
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
        Self {
            engine: data.engine,
            summary: data.summary,
            refs: data.refs,
            remotes: data.remotes,
            commits: data.commits,
            commit_limit: COMMIT_PAGE_SIZE,
            history_query: String::new(),
            loading_history: false,
            history_request: uuid::Uuid::nil(),
            refresh_request: uuid::Uuid::nil(),
            status: data.status,
            stashes: data.stashes,
            submodules: data.submodules,
            worktrees: data.worktrees,
            lfs_files: data.lfs_files,
            hooks: data.hooks,
            repo_prs: Vec::new(),
            undo: UndoManager::new(),
            watcher: data.watcher,
            workspace_view: data.workspace_view,
            selected_commit_idx: data.selected_commit_idx,
            selected_commit_file_idx: 0,
            commit_preview: data.commit_preview,
            is_loading_diff: false,
            diff_mode: DiffViewMode::Inline,
            active_file_diff: None,
            active_diff_staged: false,
            active_diff_untracked: false,
            drafts: Default::default(),
            active_blame: Vec::new(),
            loading_blame: false,
            loading_file: false,
            file_request: uuid::Uuid::nil(),
            diff_request: uuid::Uuid::nil(),
            active_conflict: None,
            rebase_onto: String::new(),
            rebase_items: Vec::new(),
            terminals: data.terminals,
            active_terminal_idx: 0,
            terminal_scroll_handle: UniformListScrollHandle::new(),
            last_terminal_version: 0,
            amend_commit: false,
            sign_commit: data.sign_commit,
            draft_commit_summary: String::new(),
            draft_commit_body: String::new(),
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    /// Runs all repository refresh git queries concurrently on a background thread so
    /// refreshing NEVER blocks the GPUI UI thread.
    pub fn load_refresh_snapshot_blocking(
        engine: GitEngine,
        commit_limit: usize,
        search_query: Option<String>,
        target_oid: Option<String>,
        cached: Option<(String, CommitPreview)>,
    ) -> hedgehog_core::Result<RefreshSnapshot> {
        let q = search_query.as_deref();
        let (summary, refs, remotes, commits, status, stashes, submodules, worktrees, lfs_files, hooks) =
            std::thread::scope(|s| {
                let eng = &engine;
                let t_summary = s.spawn(|| eng.summary().ok());
                let t_refs = s.spawn(|| eng.list_refs().ok());
                let t_remotes = s.spawn(|| eng.list_remotes().ok());
                let t_commits = s.spawn(|| eng.load_commit_graph(commit_limit, 0, q).ok());
                let t_status = s.spawn(|| eng.working_tree_status());
                let t_stashes = s.spawn(|| eng.list_stashes().ok());
                let t_submodules = s.spawn(|| eng.list_submodules().ok());
                let t_worktrees = s.spawn(|| eng.list_worktrees().ok());
                let t_lfs = s.spawn(|| eng.list_lfs_files().ok());
                let t_hooks = s.spawn(|| eng.list_hooks().ok());

                (
                    t_summary.join().ok().flatten(),
                    t_refs.join().ok().flatten(),
                    t_remotes.join().ok().flatten(),
                    t_commits.join().ok().flatten(),
                    t_status.join().expect("status worker"),
                    t_stashes.join().ok().flatten(),
                    t_submodules.join().ok().flatten(),
                    t_worktrees.join().ok().flatten(),
                    t_lfs.join().ok().flatten(),
                    t_hooks.join().ok().flatten(),
                )
            });

        let selected_idx = commits.as_ref().and_then(|list| {
            if let Some(ref oid) = target_oid
                && let Some(pos) = list.iter().position(|c| c.oid == *oid)
            {
                return Some(pos);
            }
            if list.is_empty() { None } else { Some(0) }
        });

        let commit_preview = commits
            .as_ref()
            .and_then(|list| selected_idx.and_then(|i| list.get(i)))
            .map(|c| match cached {
                Some((oid, preview)) if oid == c.oid => preview,
                _ => CommitPreview::load(&engine, &c.oid),
            });

        Ok(RefreshSnapshot {
            repo_path: engine.repo_path,
            summary,
            refs,
            remotes,
            commits,
            status: status?,
            stashes,
            submodules,
            worktrees,
            lfs_files,
            hooks,
            selected_idx,
            commit_preview,
        })
    }

    pub fn apply_refresh_snapshot(&mut self, snap: RefreshSnapshot) {
        if let Some(s) = snap.summary {
            self.summary = s;
        }
        if let Some(r) = snap.refs {
            self.refs = r;
        }
        if let Some(rm) = snap.remotes {
            self.remotes = rm;
        }

        self.status = snap.status;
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
        if let Some(c) = snap.commits {
            self.commits = c;
            self.diff_request = uuid::Uuid::new_v4();
            self.selected_commit_idx = snap.selected_idx;
            self.commit_preview = snap.commit_preview.unwrap_or_default();
            if self.selected_commit_file_idx >= self.commit_preview.files.len() {
                self.selected_commit_file_idx = 0;
            }
            self.is_loading_diff = false;
        }
    }

    fn clear_file_selection(&mut self) {
        self.file_request = uuid::Uuid::new_v4();
        self.loading_file = false;
        self.loading_blame = false;
        self.active_blame.clear();
        self.active_file_diff = None;
    }

    pub fn editor_input(&self) -> Option<&Entity<TextareaState>> {
        let diff = self.active_file_diff.as_ref().filter(|d| !d.is_binary)?;
        Some(&self.drafts.get(&diff.path)?.input)
    }

    fn retain_unsaved_drafts(&mut self, cx: &App) {
        self.drafts.retain(|_, draft| {
            let text = draft.input.read(cx).value();
            editor_content(&draft.original, &draft.original, &text).as_ref() != Some(&draft.original)
        });
    }

    pub fn github_owner_repo(&self) -> Option<(String, String)> {
        self.remotes
            .iter()
            .find_map(|r| parse_github_owner_repo(&r.fetch_url))
    }

    pub fn selected_commit(&self) -> Option<&CommitNode> {
        self.selected_commit_idx.and_then(|idx| self.commits.get(idx))
    }
}

pub struct GitHedgehogApp {
    pub runtime: Arc<tokio::runtime::Runtime>,
    /// Loaded purely from in-code configuration (`supabase_config.rs` / build env) — never edited in Settings UI.
    pub backend_config: AppBackendConfig,
    pub auth_session: Option<AuthSession>,
    pub github_token: Option<String>,
    pub github_username: Option<String>,
    pub github_repos: Vec<GitHubRepo>,
    pub workspaces: Vec<WorkspaceRecord>,
    pub cloud_patches: Vec<CloudPatchRecord>,
    pub expanded_patch_id: Option<String>,
    pub launchpad_items: Vec<LaunchpadItem>,
    pub launchpad_filter: Option<ProviderKind>,

    pub palette: HedgehogPalette,
    pub language: crate::i18n::AppLanguage,
    pub active_main_tab: MainTab,
    pub sidebar_sections: SidebarSections,
    pub open_repos: Vec<OpenRepoTab>,
    pub active_repo_idx: usize,
    pub show_new_tab: bool,
    pub show_terminal: bool,
    pub modal: ModalKind,
    pub commit_context_menu: Option<CommitContextMenu>,
    pub toast: Option<ToastMessage>,
    pub is_busy: bool,
    pub busy_count: usize,
    pub is_signing_in: bool,
    pub busy_label: String,
    pub loading_repo_label: Option<String>,
    pub is_refreshing: bool,
    pub show_startup_splash: bool,
    pub startup_status: String,
    pub status_spinner: Entity<crate::app_shell::ArcSpinnerView>,
    pub overlay_spinner: Entity<crate::app_shell::ArcSpinnerView>,
    pub auth_spinner: Entity<crate::app_shell::ArcSpinnerView>,
    pub diff_spinner: Entity<crate::app_shell::ArcSpinnerView>,
    pub splash_progress: Entity<crate::app_shell::SplashProgressView>,
    pub auth_attempt_id: u64,
    pub focus_handle: FocusHandle,

    // Shared GPUI Kit Input / Textarea states (NO credential input fields!)
    pub search_input: Entity<InputState>,
    pub displayed_search: String,
    pub commit_summary_input: Entity<InputState>,
    pub commit_body_input: Entity<TextareaState>,
    pub terminal_input: Entity<InputState>,
    pub modal_primary_input: Entity<InputState>,
    pub modal_secondary_input: Entity<InputState>,
    pub clone_search_input: Entity<InputState>,
    pub command_palette_input: Entity<InputState>,

    pub _subscriptions: Vec<Subscription>,
}

impl GitHedgehogApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .expect("Failed to create Tokio runtime"),
        );

        let backend_config = AppBackendConfig::load_from_code();
        // Synchronously read cached OS Keyring session before first frame so already-signed-in
        // users never see a startup flash of the Login modal.
        let cached_session = CloudClient::new(backend_config.clone())
            .load_persisted_session()
            .filter(|s| s.is_offline_local || s.provider == "github");
        let has_cached_session = cached_session.is_some();
        let github_token: Option<String> = cached_session
            .as_ref()
            .and_then(|s| s.github_provider_token.clone());
        let github_username: Option<String> = cached_session
            .as_ref()
            .filter(|s| !s.github_username.is_empty())
            .map(|s| s.github_username.clone());
        let initial_modal = if has_cached_session {
            ModalKind::None
        } else {
            ModalKind::LoginGate
        };

        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Message, SHA or author:name"));
        let commit_summary_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Commit message summary..."));
        let commit_body_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Extended commit description (optional)...")
                .rows(2)
        });
        let terminal_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Enter git or shell command and press Enter...")
        });
        let modal_primary_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://github.com/owner/repo.git"));
        let modal_secondary_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Optional details..."));
        let clone_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search your GitHub repositories (name, owner)...")
        });
        let command_palette_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Type command (fetch, pull, push, branch, stash, terminal, theme)...")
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
            &clone_search_input,
            window,
            |_this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                    cx.notify();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &modal_primary_input,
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
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.execute_top_command_palette_item(window, cx);
                }
                _ => {}
            },
        ));

        let initial_lang = crate::i18n::AppLanguage::load_or_detect();
        let initial_startup_status = initial_lang
            .t("Loading workspace...", "작업 공간을 불러오는 중...")
            .to_string();

        // Background initial repository restoration + coordinated splash screen dismissal so the first
        // painted frame is the Hedgehog logo splash (never a blank/stalled window).
        // Restores the exact tabs open in the previous session (never force-reopening closed repos).
        let (saved_repo_paths, saved_active_idx) = crate::i18n::AppLanguage::load_open_repos();
        let rt_cwd = Arc::clone(&runtime);
        cx.spawn(async move |this, cx| {
            let had_saved_state = saved_repo_paths.is_some();
            let active_root = saved_repo_paths.as_ref().and_then(|paths| paths.get(saved_active_idx)).cloned();
            let restored = rt_cwd.spawn_blocking(move || restore_tabs(saved_repo_paths)).await;

            let _ = this.update(cx, |app, cx| {
                app.show_startup_splash = false;
                let (loaded_repos, failure) = match restored {
                    Ok(Ok(data)) => data,
                    Ok(Err(HedgehogError::GitNotFound)) => {
                        app.notify_toast(ToastKind::Error, app.language.t(
                            "Git is unavailable. Install Git, add it to PATH, and restart GitHedgehog.",
                            "Git을 실행할 수 없습니다. Git 설치와 PATH 설정을 확인한 뒤 앱을 다시 시작하세요.",
                        ), cx);
                        return;
                    }
                    Ok(Err(e)) => { app.notify_toast(ToastKind::Error, e.to_string(), cx); return; }
                    Err(e) => { app.notify_toast(ToastKind::Error, e.to_string(), cx); return; }
                };
                for data in loaded_repos {
                    let root = data.engine.repo_path.clone();
                    if !app.open_repos.iter().any(|r| r.engine.repo_path == root) {
                        app.add_loaded_tab(data);
                    }
                }
                if !app.open_repos.is_empty() {
                    app.active_repo_idx = app.open_repos.iter().position(|r| Some(&r.engine.repo_path) == active_root.as_ref())
                        .unwrap_or_else(|| saved_active_idx.min(app.open_repos.len() - 1));
                    app.refresh_repo_github_prs(cx);
                } else {
                    app.active_repo_idx = 0;
                }
                // A missing Git installation or temporary drive failure must not erase saved tabs.
                if let Some(err) = failure {
                    app.notify_toast(ToastKind::Error, format!("Repository restore failed: {err}"), cx);
                } else if !had_saved_state {
                    app.save_open_repos();
                }
                cx.notify();
            });
        })
        .detach();

        // Low-frequency non-blocking filesystem watcher + terminal poll.
        // Never runs git commands synchronously on the UI thread and skips overlapping refreshes.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(900)).await;
                let keep_going = this.update(cx, |app, cx| {
                    // Only re-render and auto-scroll terminal when PTY output actually changed.
                    if app.show_terminal
                        && app.active_main_tab == MainTab::Repository
                        && let Some(repo) = app.active_repo_mut()
                        && let Some(term) = repo.terminals.get(repo.active_terminal_idx)
                    {
                        let ver = term.output_version();
                        if ver != repo.last_terminal_version {
                            repo.last_terminal_version = ver;
                            let len = term.lines().len();
                            if len > 0 {
                                repo.terminal_scroll_handle
                                    .scroll_to_item(len - 1, ScrollStrategy::Bottom);
                            }
                            cx.notify();
                        }
                    }
                    if app.is_refreshing
                        || app.is_busy
                        || app.loading_repo_label.is_some()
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
                        app.refresh_active_repo_inner(false, None, false, cx);
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Restore persisted unified GitHub OAuth session from OS Keyring
        let rt_boot = Arc::clone(&runtime);
        let cfg_boot = backend_config.clone();
        cx.spawn(async move |this, cx| {
            let restored = rt_boot
                .spawn(async move {
                    let cloud = CloudClient::new(cfg_boot);
                    let session = cloud.restore_session().await;
                    let (ws, patches, gh_repos) = if let Some(ref s) = session {
                        let w = cloud.list_workspaces(s).await.unwrap_or_default();
                        let p = cloud.list_cloud_patches(s).await.unwrap_or_default();
                        let repos = if let Some(ref tok) = s.github_provider_token {
                            GitHubClient::new()
                                .list_repositories(tok)
                                .await
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        (w, p, repos)
                    } else {
                        (Vec::new(), Vec::new(), Vec::new())
                    };
                    (session, ws, patches, gh_repos)
                })
                .await
                .ok();

            if let Some((session, ws, patches, gh_repos)) = restored {
                let _ = this.update(cx, |app, cx| {
                    if app.auth_attempt_id != 0 {
                        return;
                    }
                    if let Some(s) = session {
                        let gh_tok = s.github_provider_token.clone();
                        let gh_user = if s.github_username.is_empty() {
                            None
                        } else {
                            Some(s.github_username.clone())
                        };
                        app.github_token = gh_tok.clone();
                        app.github_username = gh_user.clone();
                        for r in &mut app.open_repos {
                            r.engine.set_github_token(gh_user.clone(), gh_tok.clone());
                        }
                        app.auth_session = Some(s);
                        app.workspaces = ws;
                        app.cloud_patches = patches;
                        app.github_repos = gh_repos;
                        if app.modal == ModalKind::LoginGate {
                            app.modal = ModalKind::None;
                        }
                        app.refresh_repo_github_prs(cx);
                    } else if has_cached_session
                        && app.auth_session.as_ref().is_some_and(|cur| !cur.is_offline_local)
                    {
                        // Persisted token expired and could not be refreshed; prompt sign-in.
                        app.clear_account();
                        app.modal = ModalKind::LoginGate;
                    }
                    cx.notify();
                });
            }
        })
        .detach();

        let initial_dark = crate::i18n::AppLanguage::load_dark_mode();
        if initial_dark {
            Theme::change(ThemeMode::Dark, Some(window), cx);
        }
        crate::theme::apply_tooltip_theme_colors(initial_dark, cx);

        let anim_epoch = std::time::Instant::now();
        let status_spinner = cx.new(|_| crate::app_shell::ArcSpinnerView::new(13.0, 2.0, anim_epoch));
        let overlay_spinner = cx.new(|_| crate::app_shell::ArcSpinnerView::new(26.0, 3.0, anim_epoch));
        let auth_spinner = cx.new(|_| crate::app_shell::ArcSpinnerView::new(28.0, 3.0, anim_epoch));
        let diff_spinner = cx.new(|_| crate::app_shell::ArcSpinnerView::new(22.0, 2.5, anim_epoch));
        let splash_progress = cx.new(|_| crate::app_shell::SplashProgressView::new(188.0, 64.0, anim_epoch));

        Self {
            runtime,
            backend_config,
            auth_session: cached_session,
            github_token,
            github_username,
            github_repos: Vec::new(),
            workspaces: Vec::new(),
            cloud_patches: Vec::new(),
            expanded_patch_id: None,
            launchpad_items: Vec::new(),
            launchpad_filter: None,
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
            modal: initial_modal,
            commit_context_menu: None,
            toast: None,
            is_busy: false,
            busy_count: 0,
            is_signing_in: false,
            busy_label: String::new(),
            loading_repo_label: None,
            is_refreshing: false,
            show_startup_splash: true,
            startup_status: initial_startup_status,
            status_spinner,
            overlay_spinner,
            auth_spinner,
            diff_spinner,
            splash_progress,
            auth_attempt_id: 0,
            focus_handle: cx.focus_handle(),
            search_input,
            displayed_search: String::new(),
            commit_summary_input,
            commit_body_input,
            terminal_input,
            modal_primary_input,
            modal_secondary_input,
            clone_search_input,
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
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(oid) = repo.commits.get(idx).map(|c| c.oid.clone()) else {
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
                    repo.commit_preview = diffs;
                    repo.selected_commit_file_idx = 0;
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
    pub fn focus_commit_by_oid(&mut self, oid: &str, label: &str, cx: &mut Context<Self>) {
        let target_oid = oid.trim().to_string();
        if target_oid.is_empty() {
            return;
        }
        self.active_main_tab = MainTab::Repository;
        self.show_new_tab = false;

        let (found_idx, repo_path, engine, current_limit) = {
            let Some(repo) = self.active_repo_mut() else {
                return;
            };
            repo.workspace_view = WorkspaceView::History;
            let idx = repo
                .commits
                .iter()
                .position(|c| c.oid == target_oid || c.oid.starts_with(&target_oid));
            (
                idx,
                repo.engine.repo_path.clone(),
                repo.engine.clone(),
                repo.commit_limit,
            )
        };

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
        self.loading_repo_label = Some(load_msg.clone());
        self.begin_busy(load_msg, cx);

        let expanded_limit = (current_limit + COMMIT_PAGE_SIZE * 4).clamp(2000, 5000);
        let oid_search = target_oid.clone();
        let rt = Arc::clone(&self.runtime);

        cx.spawn(async move |this, cx| {
            let loaded = rt
                .spawn_blocking(move || {
                    let commits = engine
                        .load_commit_graph(expanded_limit, 0, None)
                        .unwrap_or_default();
                    let found = commits
                        .iter()
                        .position(|c| c.oid == oid_search || c.oid.starts_with(&oid_search));
                    let diffs = found
                        .and_then(|i| commits.get(i))
                        .map(|c| CommitPreview::load(&engine, &c.oid))
                        .unwrap_or_default();
                    (commits, found, diffs)
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;

                if let Ok((commits, found, diffs)) = loaded
                    && let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == repo_path)
                {
                    if let Some(idx) = found {
                        repo.history_query.clear();
                        repo.loading_history = false;
                        repo.history_request = uuid::Uuid::new_v4();
                        repo.diff_request = uuid::Uuid::new_v4();
                        repo.commit_limit = expanded_limit;
                        repo.commits = commits;
                        repo.selected_commit_idx = Some(idx);
                        repo.selected_commit_file_idx = 0;
                        repo.commit_preview = diffs;
                        repo.is_loading_diff = false;
                        repo.scroll_handle
                            .scroll_to_item_strict(idx, ScrollStrategy::Center);
                    } else {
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
                cx.notify();
            });
        })
        .detach();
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

    pub fn select_repo_tab(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if idx >= self.open_repos.len() {
            return;
        }
        // Persist in-progress commit draft for the outgoing repository tab.
        let prev_idx = self.active_repo_idx;
        if prev_idx < self.open_repos.len() && prev_idx != idx {
            let summary = self.commit_summary_input.read(cx).value().to_string();
            let body = self.commit_body_input.read(cx).value().to_string();
            self.open_repos[prev_idx].draft_commit_summary = summary;
            self.open_repos[prev_idx].draft_commit_body = body;
        }

        self.show_new_tab = false;
        self.active_repo_idx = idx;
        self.active_main_tab = MainTab::Repository;

        // Restore per-tab commit draft & search query.
        if prev_idx != idx {
            let next_summary = self.open_repos[idx].draft_commit_summary.clone();
            let next_body = self.open_repos[idx].draft_commit_body.clone();
            self.commit_summary_input
                .update(cx, |input, cx| input.set_value(next_summary, window, cx));
            self.commit_body_input
                .update(cx, |input, cx| input.set_value(next_body, window, cx));
        }
        let query = self.open_repos[idx].history_query.clone();
        if self.displayed_search != query {
            self.displayed_search = query.clone();
            self.search_input
                .update(cx, |input, cx| input.set_value(query, window, cx));
        }
        self.save_open_repos();
        self.ensure_active_terminal_if_visible(cx);
        self.refresh_repo_github_prs(cx);
        cx.notify();
    }

    pub fn notify_toast(&mut self, kind: ToastKind, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.toast = Some(ToastMessage {
            kind,
            text: msg.into(),
        });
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

    pub fn set_language(&mut self, lang: crate::i18n::AppLanguage, cx: &mut Context<Self>) {
        self.language = lang;
        lang.save();
        self.notify_toast(
            ToastKind::Info,
            lang.t("Language switched to English", "언어가 한국어로 변경되었습니다"),
            cx,
        );
    }

    pub fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_context_menu = None;
        self.command_palette_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.modal = ModalKind::CommandPalette;
        self.command_palette_input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    pub fn filtered_command_palette_entries(&self, cx: &App) -> Vec<(&'static str, &'static str, bool)> {
        let l = self.language;
        let query = self.command_palette_input.read(cx).value().trim().to_lowercase();
        let commands: [(&'static str, &'static str, bool); 17] = [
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
                "branch",
                l.t(
                    "Git: Create & Checkout New Branch",
                    "Git: 새 브랜치 생성 및 체크아웃",
                ),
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
                "launchpad",
                l.t(
                    "Navigate: Launchpad (PRs & Issues)",
                    "이동: 런치패드 (PR 및 이슈)",
                ),
                false,
            ),
            (
                "patches",
                l.t("Navigate: Cloud Patches", "이동: 클라우드 패치"),
                false,
            ),
            (
                "settings",
                l.t("Navigate: Settings & Accounts", "이동: 설정 및 계정"),
                false,
            ),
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
                | "branch"
                | "merge"
                | "stash"
                | "undo"
                | "redo"
                | "terminal"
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
            "branch" => {
                self.modal_primary_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.modal = ModalKind::CreateBranch { from_ref: None };
                self.modal_primary_input.update(cx, |s, cx| s.focus(window, cx));
            }
            "merge" => self.modal = ModalKind::MergeBranchPicker,
            "stash" => {
                self.modal_primary_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.modal = ModalKind::CreateStash;
                self.modal_primary_input.update(cx, |s, cx| s.focus(window, cx));
            }
            "undo" => self.undo_last(cx),
            "redo" => self.redo_last(cx),
            "terminal" => self.toggle_terminal(cx),
            "open" => self.open_repo_dialog(cx),
            "clone" => self.open_clone_modal(window, cx),
            "workspaces" => self.active_main_tab = MainTab::Workspaces,
            "launchpad" => self.active_main_tab = MainTab::Launchpad,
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
        let top = self
            .filtered_command_palette_entries(cx)
            .into_iter()
            .find(|(_, _, req)| !req || has_repo)
            .map(|(k, _, _)| k);
        if let Some(key) = top {
            self.execute_command_palette_key(key, window, cx);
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
                    self.clone_repository(trimmed, cx);
                } else {
                    cx.notify();
                }
            }
            ModalKind::Push { .. } => self.push_current(cx),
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
            ModalKind::AddWorktree => self.add_worktree(&v1, cx),
            ModalKind::AddRemote { root } => self.update_repo_config(
                &root,
                self.language.t("Remote added", "원격 저장소를 추가했습니다"),
                move |engine| engine.add_remote(v1.trim(), v2.trim()),
                cx,
            ),
            ModalKind::EditIdentity { root } => self.update_repo_config(
                &root,
                self.language
                    .t("Commit identity updated", "커밋 작성자를 변경했습니다"),
                move |engine| engine.configure_identity(&v1, &v2),
                cx,
            ),
            ModalKind::Reword { index } => self.apply_reword(index, &v1, cx),
            ModalKind::CreatePullRequest => self.create_github_pr(v1, v2, cx),
            ModalKind::CreateCloudPatch => self.publish_cloud_patch(v1, v2, cx),
            ModalKind::CreateWorkspace => self.create_workspace(v1, v2, cx),
            ModalKind::GitFlowMenu => self.gitflow_start("feature", &v1, cx),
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
            || self.clone_search_input.focus_handle(cx).is_focused(window)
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

    pub fn handle_global_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_startup_splash || self.is_signing_in {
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
            if self.modal != ModalKind::None && self.modal != ModalKind::LoginGate {
                self.modal = ModalKind::None;
                cx.notify();
                return;
            }
            return;
        }

        if !mods.secondary(cx) || mods.alt {
            return;
        }

        match key {
            "k" if !mods.shift && self.modal != ModalKind::LoginGate => {
                self.open_command_palette(window, cx);
            }
            "`" if !mods.shift && self.modal == ModalKind::None && self.active_repo().is_some() => {
                self.toggle_terminal(cx);
            }
            "enter"
                if !mods.shift
                    && self.modal == ModalKind::None
                    && self.active_main_tab == MainTab::Repository
                    && self
                        .active_repo()
                        .is_some_and(|r| r.workspace_view == WorkspaceView::FileStatus) =>
            {
                self.commit_changes(window, cx);
            }
            "z" if !mods.shift
                && self.modal == ModalKind::None
                && self.active_repo().is_some()
                && !self.any_text_input_focused(window, cx) =>
            {
                self.undo_last(cx);
            }
            "z" if mods.shift
                && self.modal == ModalKind::None
                && self.active_repo().is_some()
                && !self.any_text_input_focused(window, cx) =>
            {
                self.redo_last(cx);
            }
            "y" if !mods.shift
                && self.modal == ModalKind::None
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
        self.modal_primary_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.clone_search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.modal = ModalKind::CloneRepo;
        self.modal_primary_input.update(cx, |s, cx| s.focus(window, cx));
        if self.github_token.is_some() && self.github_repos.is_empty() {
            self.refresh_github_repos(cx);
        }
        cx.notify();
    }

    pub fn refresh_github_repos(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self.github_token.clone() else {
            return;
        };
        let attempt_id = self.auth_attempt_id;
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { GitHubClient::new().list_repositories(&token).await })
                .await;
            if let Ok(Ok(repos)) = res {
                let _ = this.update(cx, |app, cx| {
                    if app.auth_attempt_id != attempt_id {
                        return;
                    }
                    app.github_repos = repos;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn save_open_repos(&self) {
        let paths: Vec<PathBuf> = self
            .open_repos
            .iter()
            .map(|r| r.engine.repo_path.clone())
            .collect();
        crate::i18n::AppLanguage::save_open_repos(&paths, self.active_repo_idx);
    }

    fn add_loaded_tab(&mut self, mut data: LoadedRepoData) {
        data.engine
            .set_github_token(self.github_username.clone(), self.github_token.clone());
        self.open_repos.push(OpenRepoTab::from_loaded(data));
    }

    pub fn open_repo_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        // Fast path if the exact path is already open in a tab
        if let Some(idx) = self.open_repos.iter().position(|r| r.engine.repo_path == path) {
            self.show_new_tab = false;
            self.active_repo_idx = idx;
            self.active_main_tab = MainTab::Repository;
            self.save_open_repos();
            cx.notify();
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

        self.loading_repo_label = Some(load_label.clone());
        self.begin_busy(load_label, cx);

        let rt = Arc::clone(&self.runtime);
        let original_path = path.clone();

        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || -> anyhow::Result<Option<LoadedRepoData>> {
                    resolve_repository(&path)?
                        .map(OpenRepoTab::load_data_blocking)
                        .transpose()
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;

                match res {
                    Ok(Ok(Some(loaded))) => {
                        let root = loaded.engine.repo_path.clone();
                        if let Some(idx) = app.open_repos.iter().position(|r| r.engine.repo_path == root) {
                            app.show_new_tab = false;
                            app.active_repo_idx = idx;
                            app.active_main_tab = MainTab::Repository;
                            app.save_open_repos();
                            cx.notify();
                            return;
                        }
                        let name = loaded.summary.name.clone();
                        app.add_loaded_tab(loaded);
                        app.active_repo_idx = app.open_repos.len() - 1;
                        app.show_new_tab = false;
                        app.active_main_tab = MainTab::Repository;
                        app.save_open_repos();
                        app.refresh_repo_github_prs(cx);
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
                        if original_path.is_dir() {
                            app.modal = ModalKind::DropNonGitFolder(original_path);
                            cx.notify();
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

    pub fn open_repo_dialog(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Git Repository".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(folder) = paths.pop()
            {
                let _ = this.update(cx, |app, cx| {
                    app.open_repo_path(folder, cx);
                });
            }
        })
        .detach();
    }

    pub fn init_repo_dialog(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Initialize New Git Repository".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(folder) = paths.pop()
            {
                let _ = this.update(cx, |app, cx| {
                    app.init_and_open_path(folder, cx);
                });
            }
        })
        .detach();
    }

    pub fn init_and_open_path(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.modal = ModalKind::None;
        let display_name = folder
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| folder.display().to_string());
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Initializing {display_name}..."),
            crate::i18n::AppLanguage::Ko => format!("{display_name} Git 저장소 초기화 중..."),
        };
        self.loading_repo_label = Some(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let folder_init = folder.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || GitEngine::init_repo(&folder_init, "main"))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;
                match res {
                    Ok(Ok(_)) => app.open_repo_path(folder, cx),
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
    pub fn handle_dropped_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }

        let label = match self.language {
            crate::i18n::AppLanguage::En => "Loading dropped project...".to_string(),
            crate::i18n::AppLanguage::Ko => "드롭한 프로젝트를 불러오는 중...".to_string(),
        };
        self.loading_repo_label = Some(label.clone());
        self.begin_busy(label, cx);

        let owned_paths: Vec<PathBuf> = paths.to_vec();
        let rt = Arc::clone(&self.runtime);

        cx.spawn(async move |this, cx| {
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

            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;

                let Ok((loaded_tabs, first_non_git_dir, failure)) = result else {
                    app.notify_toast(ToastKind::Error, "Could not load dropped folders", cx);
                    return;
                };

                let mut opened_count = 0usize;
                let mut last_name = String::new();
                for data in loaded_tabs {
                    let root = data.engine.repo_path.clone();
                    last_name = data.summary.name.clone();
                    if let Some(idx) = app.open_repos.iter().position(|r| r.engine.repo_path == root) {
                        app.active_repo_idx = idx;
                    } else {
                        app.add_loaded_tab(data);
                        app.active_repo_idx = app.open_repos.len() - 1;
                    }
                    opened_count += 1;
                }

                if opened_count > 0 {
                    app.show_new_tab = false;
                    app.active_main_tab = MainTab::Repository;
                    app.save_open_repos();
                    app.refresh_repo_github_prs(cx);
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
                    app.modal = ModalKind::DropNonGitFolder(dir);
                    cx.notify();
                }
                if let Some(e) = failure {
                    app.notify_toast(ToastKind::Error, format!("Cannot open repo: {e}"), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn clone_repository(&mut self, url: String, cx: &mut Context<Self>) {
        let url = url.trim().to_string();
        if url.is_empty() {
            self.notify_toast(ToastKind::Error, "Repository URL is required", cx);
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Destination Folder for Clone".into()),
        });

        let token = self.github_token.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else {
                return;
            };
            let Some(parent) = paths.pop() else {
                return;
            };

            let repo_name = url
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("cloned-repo")
                .trim_end_matches(".git")
                .to_string();
            let dest = parent.join(&repo_name);

            let _ = this.update(cx, |app, cx| {
                let label = match app.language {
                    crate::i18n::AppLanguage::En => format!("Cloning {repo_name}..."),
                    crate::i18n::AppLanguage::Ko => format!("{repo_name} 저장소를 클론하는 중..."),
                };
                app.loading_repo_label = Some(label.clone());
                app.modal = ModalKind::None;
                app.begin_busy(label, cx);
            });

            let dest_c = dest.clone();
            let res = rt
                .spawn_blocking(move || GitEngine::clone_repo(&url, &dest_c, token.as_deref()))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;
                match res {
                    Ok(Ok(_)) => app.open_repo_path(dest, cx),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Clone failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn refresh_active_repo(&mut self, cx: &mut Context<Self>) {
        self.refresh_active_repo_inner(true, None, false, cx);
    }

    /// Refreshes a specific open repository tab by path (even if the user switched tabs
    /// while a background Git operation was running).
    pub fn refresh_repo_by_path(&mut self, root: &std::path::Path, cx: &mut Context<Self>) {
        if self.active_repo().is_some_and(|r| r.engine.repo_path == root) {
            self.refresh_active_repo_inner(true, None, false, cx);
            return;
        }
        let Some(repo) = self.open_repos.iter_mut().find(|r| r.engine.repo_path == root) else {
            return;
        };
        let request = uuid::Uuid::new_v4();
        repo.refresh_request = request;
        repo.history_request = request;
        repo.loading_history = false;
        let engine = repo.engine.clone();
        let commit_limit = repo.commit_limit;
        let current_oid = repo.selected_commit().map(|c| c.oid.clone());
        let search_query = Some(repo.history_query.clone());
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let snap = rt
                .spawn_blocking(move || {
                    OpenRepoTab::load_refresh_snapshot_blocking(
                        engine,
                        commit_limit,
                        search_query,
                        current_oid,
                        None,
                    )
                })
                .await;
            if let Ok(Ok(snap)) = snap {
                let _ = this.update(cx, |app, cx| {
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == snap.repo_path && r.refresh_request == request)
                    {
                        repo.apply_refresh_snapshot(snap);
                        if let Some(ref w) = repo.watcher {
                            w.clear();
                        }
                        cx.notify();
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
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let request = uuid::Uuid::new_v4();
        repo.refresh_request = request;
        repo.history_request = request;
        repo.loading_history = false;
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
        let search_query = Some(repo.history_query.clone());

        self.is_refreshing = true;
        if show_status_spinner {
            let label = match self.language {
                crate::i18n::AppLanguage::En => "Refreshing repository...".to_string(),
                crate::i18n::AppLanguage::Ko => "저장소 새로고침 중...".to_string(),
            };
            if show_overlay {
                self.loading_repo_label = Some(label.clone());
            }
            self.begin_busy(label, cx);
        } else {
            cx.notify();
        }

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
                    )
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                app.is_refreshing = false;
                if show_status_spinner {
                    app.end_busy();
                    if show_overlay {
                        app.loading_repo_label = None;
                    }
                }
                let result = match snap {
                    Ok(s) => s.map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                };
                if let Ok(mut snap) = result {
                    let scroll_to = if focus_oid.is_some() {
                        snap.selected_idx
                    } else {
                        None
                    };
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == snap.repo_path && r.refresh_request == request)
                    {
                        if repo.history_request != request {
                            snap.commits = None;
                        } else if repo.diff_request != diff_request {
                            // User clicked a different commit while refreshing: keep new commit list
                            // but preserve their newer detail preview selection.
                            snap.selected_idx = repo.selected_commit_idx;
                            snap.commit_preview = None;
                        }
                        repo.apply_refresh_snapshot(snap);
                        if let Some(ref w) = repo.watcher {
                            w.clear();
                        }
                        if let Some(idx) = scroll_to {
                            repo.scroll_handle
                                .scroll_to_item_strict(idx, ScrollStrategy::Center);
                        }
                    }
                } else if let Err(e) = result
                    && app.active_repo().is_some_and(|r| r.refresh_request == request)
                {
                    app.notify_toast(ToastKind::Error, format!("Refresh failed: {e}"), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_more_commits(&mut self, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo().filter(|r| !r.loading_history) {
            self.request_history(repo.history_query.clone(), true, false, cx);
        }
    }

    // Search and pagination must not run status, submodule, LFS or config queries.
    fn request_history(&mut self, query: String, append: bool, debounce: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let request = uuid::Uuid::new_v4();
        repo.history_request = request;
        repo.history_query.clone_from(&query);
        repo.loading_history = true;
        let engine = repo.engine.clone();
        let skip = if append { repo.commits.len() } else { 0 };
        let mut previous = if append { repo.commits.clone() } else { Vec::new() };
        let rt = Arc::clone(&self.runtime);
        cx.notify();
        cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                if !this
                    .update(cx, |app, _| {
                        app.open_repos.iter().any(|r| r.history_request == request)
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let result = rt
                .spawn_blocking(move || {
                    let page = engine.load_commit_graph(COMMIT_PAGE_SIZE, skip, Some(&query))?;
                    if append {
                        let known: std::collections::HashSet<_> =
                            previous.iter().map(|c| c.oid.clone()).collect();
                        previous.extend(page.into_iter().filter(|c| !known.contains(&c.oid)));
                        hedgehog_core::graph::compute_commit_graph_layout(&mut previous);
                        return anyhow::Ok((previous, CommitPreview::default()));
                    }
                    let diffs = page
                        .first()
                        .map(|c| CommitPreview::load(&engine, &c.oid))
                        .unwrap_or_default();
                    Ok((page, diffs))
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
                        repo.commits = commits;
                        if !append {
                            repo.diff_request = uuid::Uuid::new_v4();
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
        repo.active_file_diff = None;
        repo.active_blame.clear();
        repo.loading_file = true;
        repo.loading_blame = false;
        let request = uuid::Uuid::new_v4();
        repo.file_request = request;
        let engine = repo.engine.clone();
        cx.notify();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn_blocking(move || engine.file_diff(&path, staged, untracked))
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(repo) = app.open_repos.iter_mut().find(|r| r.file_request == request) else {
                    return;
                };
                repo.loading_file = false;
                match result {
                    Ok(Ok(diff)) => {
                        repo.active_file_diff = Some(diff);
                        repo.active_diff_staged = staged;
                        repo.active_diff_untracked = untracked;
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
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.as_ref() else {
            return;
        };
        if diff.is_binary || repo.active_diff_untracked || repo.loading_blame || !repo.active_blame.is_empty()
        {
            return;
        }
        let request = repo.file_request;
        let path = diff.path.clone();
        let engine = repo.engine.clone();
        repo.loading_blame = true;
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let result = rt.spawn_blocking(move || engine.blame_file(&path)).await;
            let _ = this.update(cx, |app, cx| {
                let Some(repo) = app.open_repos.iter_mut().find(|r| r.file_request == request) else {
                    return;
                };
                repo.loading_blame = false;
                match result {
                    Ok(Ok(lines)) => repo.active_blame = lines,
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Blame: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Blame: {e}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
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
            let original = match repo.engine.read_working_file(&diff.path) {
                Ok(text) if !diff.is_binary => text,
                Err(e) => {
                    self.notify_toast(ToastKind::Error, format!("Editor: {e}"), cx);
                    return;
                }
                _ => {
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
            };
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(22)
                    .default_value(original.clone())
            });
            repo.drafts
                .insert(diff.path.clone(), EditorDraft { original, input });
        }
        repo.diff_mode = target;
        if target == DiffViewMode::Blame {
            self.load_blame(cx);
        }
        cx.notify();
    }

    pub fn save_editor_file(&mut self, cx: &mut Context<Self>) {
        let l = self.language;
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.as_ref().filter(|d| !d.is_binary) else {
            return;
        };
        let path = diff.path.clone();
        let Some(draft) = repo.drafts.get_mut(&path) else {
            return;
        };
        let edited = draft.input.read(cx).value();
        let Some(content) = repo
            .engine
            .read_working_file(&path)
            .ok()
            .and_then(|disk| editor_content(&draft.original, &disk, &edited))
        else {
            self.notify_toast(
                ToastKind::Error,
                l.t(
                    "File changed or unreadable. Copy your edits before reloading.",
                    "파일이 변경되었거나 읽을 수 없습니다. 편집 내용을 복사한 후 다시 불러오세요.",
                ),
                cx,
            );
            return;
        };
        if let Err(e) = repo.engine.write_working_file(&path, &content) {
            self.notify_toast(
                ToastKind::Error,
                format!("{} {e}", l.t("Save failed", "저장 실패")),
                cx,
            );
            return;
        }
        draft.original = content;
        repo.file_request = uuid::Uuid::new_v4();
        repo.loading_blame = false;
        repo.active_blame.clear();
        if let Ok(diff) = repo
            .engine
            .file_diff(&path, repo.active_diff_staged, repo.active_diff_untracked)
        {
            repo.active_file_diff = Some(diff);
        }
        self.refresh_active_repo(cx);
        self.notify_toast(
            ToastKind::Success,
            format!("{} {path}", l.t("Saved", "저장 완료")),
            cx,
        );
    }

    pub fn reload_editor_file_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let l = self.language;
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.as_ref().filter(|d| !d.is_binary) else {
            return;
        };
        let path = diff.path.clone();
        match repo.engine.read_working_file(&path) {
            Ok(disk) => {
                let input = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .rows(22)
                        .default_value(disk.clone())
                });
                repo.drafts.insert(
                    path.clone(),
                    EditorDraft {
                        original: disk,
                        input,
                    },
                );
                self.notify_toast(
                    ToastKind::Info,
                    format!("{} {path}", l.t("Reloaded from disk:", "디스크에서 다시 불러옴:")),
                    cx,
                );
            }
            Err(e) => {
                self.notify_toast(
                    ToastKind::Error,
                    format!("{}: {e}", l.t("Reload failed", "다시 불러오기 실패")),
                    cx,
                );
            }
        }
    }

    fn refresh_open_working_diff(&mut self, cx: &mut Context<Self>) {
        let Some((path, staged, untracked)) = self.active_repo().and_then(|r| {
            r.active_file_diff
                .as_ref()
                .map(|d| (d.path.clone(), r.active_diff_staged, r.active_diff_untracked))
        }) else {
            return;
        };
        let still_exists = self.active_repo().is_some_and(|r| {
            if staged {
                r.status.staged.iter().any(|f| f.path == path)
            } else {
                r.status.unstaged.iter().any(|f| f.path == path)
            }
        });
        if !still_exists {
            if let Some(r) = self.active_repo_mut() {
                r.active_file_diff = None;
            }
            cx.notify();
            return;
        }
        self.open_working_file_diff(path, staged, untracked, cx);
    }

    pub fn stage_file(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo_mut() {
            match repo.engine.stage_file(path) {
                Ok(_) => {
                    if repo
                        .active_file_diff
                        .as_ref()
                        .is_some_and(|d| d.path == path && !repo.active_diff_staged)
                    {
                        repo.active_file_diff = None;
                    }
                    self.refresh_active_repo(cx);
                }
                Err(e) => self.notify_toast(ToastKind::Error, format!("Stage failed: {e}"), cx),
            }
        }
    }

    pub fn unstage_file(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo_mut() {
            match repo.engine.unstage_file(path) {
                Ok(_) => {
                    if repo
                        .active_file_diff
                        .as_ref()
                        .is_some_and(|d| d.path == path && repo.active_diff_staged)
                    {
                        repo.active_file_diff = None;
                    }
                    self.refresh_active_repo(cx);
                }
                Err(e) => self.notify_toast(ToastKind::Error, format!("Unstage failed: {e}"), cx),
            }
        }
    }

    pub fn stage_all(&mut self, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo_mut() {
            match repo.engine.stage_all() {
                Ok(_) => {
                    if !repo.active_diff_staged {
                        repo.active_file_diff = None;
                    }
                    self.refresh_active_repo(cx);
                    self.notify_toast(
                        ToastKind::Info,
                        self.language
                            .t("Staged all changes", "모든 변경 사항을 스테이징했습니다"),
                        cx,
                    );
                }
                Err(e) => self.notify_toast(ToastKind::Error, format!("Stage all failed: {e}"), cx),
            }
        }
    }

    pub fn unstage_all(&mut self, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo_mut() {
            match repo.engine.unstage_all() {
                Ok(_) => {
                    if repo.active_diff_staged {
                        repo.active_file_diff = None;
                    }
                    self.refresh_active_repo(cx);
                    self.notify_toast(
                        ToastKind::Info,
                        self.language
                            .t("Unstaged all changes", "모든 스테이징을 해제했습니다"),
                        cx,
                    );
                }
                Err(e) => self.notify_toast(ToastKind::Error, format!("Unstage all failed: {e}"), cx),
            }
        }
    }

    pub fn discard_file(&mut self, path: &str, is_untracked: bool, cx: &mut Context<Self>) {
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

    pub fn confirm_action(&mut self, cx: &mut Context<Self>) {
        let ModalKind::Confirm { root, action } = std::mem::replace(&mut self.modal, ModalKind::None) else {
            return;
        };
        cx.notify();
        let Some(repo) = self.active_repo().filter(|r| r.engine.repo_path == root) else {
            return;
        };
        match action {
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
            DestructiveAction::DeleteTag { name } => self.delete_tag(&name, cx),
            DestructiveAction::DropStash { index, .. } => self.stash_action(index, "drop", cx),
            DestructiveAction::RemoveWorktree { path, force } => {
                self.run_remove_worktree(root, path, force, cx)
            }
            DestructiveAction::InitGitFlow => self.gitflow_init(cx),
            DestructiveAction::Discard { path, untracked } => self.run_discard(&path, untracked, cx),
            DestructiveAction::Hunk { path, index, request } => {
                if request == repo.file_request
                    && !repo.active_diff_staged
                    && repo.active_file_diff.as_ref().is_some_and(|d| d.path == path)
                {
                    self.run_discard_hunk(index, cx);
                }
            }
        }
    }

    fn run_discard(&mut self, path: &str, is_untracked: bool, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo_mut() {
            let patch = if is_untracked {
                None
            } else {
                repo.engine
                    .run_git(&[
                        "--literal-pathspecs",
                        "diff",
                        "--binary",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-color",
                        "--",
                        path,
                    ])
                    .ok()
                    .filter(|p| !p.is_empty() && !p.contains('\u{fffd}') && p.len() <= 2 * 1024 * 1024)
            };
            match repo.engine.discard_file(path, is_untracked) {
                Ok(recovery_id) => {
                    if let Some((id, blob)) = recovery_id {
                        repo.undo.push(
                            format!("Discard {path}"),
                            UndoActionKind::DiscardUntracked {
                                file_path: path.to_owned(),
                                recovery_id: id,
                                blob,
                            },
                        );
                    } else if let Some(patch) = patch {
                        repo.undo.push(
                            format!("Discard {path}"),
                            UndoActionKind::DiscardPatch {
                                file_path: path.to_owned(),
                                patch,
                            },
                        );
                    }
                    if repo.active_file_diff.as_ref().is_some_and(|d| d.path == path) {
                        repo.clear_file_selection();
                    }
                    self.refresh_active_repo(cx);
                    self.notify_toast(
                        ToastKind::Info,
                        format!("{} {path}", self.language.t("Discarded", "변경 사항 버림")),
                        cx,
                    );
                }
                Err(e) => self.notify_toast(ToastKind::Error, format!("Discard failed: {e}"), cx),
            }
        }
    }

    pub fn stage_or_unstage_hunk(&mut self, hunk_idx: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.clone() else {
            return;
        };
        let staged = repo.active_diff_staged;
        let res = if staged {
            repo.engine.unstage_hunk(&diff, hunk_idx)
        } else {
            repo.engine.stage_hunk(&diff, hunk_idx)
        };
        match res {
            Ok(_) => {
                if let Ok(updated) = repo.engine.file_diff(&diff.path, staged, false) {
                    repo.active_file_diff = Some(updated);
                }
                self.refresh_active_repo(cx);
            }
            Err(e) => self.notify_toast(ToastKind::Error, format!("Hunk action failed: {e}"), cx),
        }
    }

    pub fn discard_hunk(&mut self, hunk_idx: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else { return };
        let Some(diff) = repo.active_file_diff.as_ref() else {
            return;
        };
        self.ask_confirmation(
            DestructiveAction::Hunk {
                path: diff.path.clone(),
                index: hunk_idx,
                request: repo.file_request,
            },
            cx,
        );
    }

    fn run_discard_hunk(&mut self, hunk_idx: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.clone() else {
            return;
        };
        match repo.engine.discard_hunk(&diff, hunk_idx) {
            Ok(_) => {
                if let Ok(patch) = hedgehog_core::diff::build_hunk_patch(&diff, hunk_idx) {
                    repo.undo.push(
                        format!("Discard hunk {}", hunk_idx + 1),
                        UndoActionKind::DiscardPatch {
                            file_path: diff.path.clone(),
                            patch,
                        },
                    );
                }
                repo.active_blame.clear();
                repo.file_request = uuid::Uuid::new_v4();
                repo.loading_blame = false;
                if let Ok(updated) = repo.engine.file_diff(&diff.path, false, false) {
                    repo.active_file_diff = Some(updated);
                }
                self.refresh_active_repo(cx);
                self.notify_toast(ToastKind::Info, format!("Discarded hunk #{}", hunk_idx + 1), cx);
            }
            Err(e) => self.notify_toast(ToastKind::Error, format!("Discard hunk failed: {e}"), cx),
        }
    }

    pub fn stage_or_unstage_line(&mut self, hunk_idx: usize, line_idx: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        let Some(diff) = repo.active_file_diff.clone() else {
            return;
        };
        let staged = repo.active_diff_staged;
        let res = if staged {
            repo.engine.unstage_lines(&diff, hunk_idx, &[line_idx])
        } else {
            repo.engine.stage_lines(&diff, hunk_idx, &[line_idx])
        };
        match res {
            Ok(_) => {
                if let Ok(updated) = repo.engine.file_diff(&diff.path, staged, false) {
                    repo.active_file_diff = Some(updated);
                }
                self.refresh_active_repo(cx);
            }
            Err(e) => self.notify_toast(ToastKind::Error, format!("Line action failed: {e}"), cx),
        }
    }

    // --- Commit & Undo/Redo ---

    pub fn toggle_amend_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut head_msg: Option<(String, String)> = None;
        if let Some(repo) = self.active_repo_mut() {
            repo.amend_commit = !repo.amend_commit;
            if repo.amend_commit {
                let head = repo
                    .summary
                    .head_oid
                    .as_deref()
                    .and_then(|oid| repo.commits.iter().find(|c| c.oid == oid))
                    .or_else(|| repo.commits.first());
                if let Some(c) = head {
                    head_msg = Some((c.subject.clone(), c.body.clone()));
                }
            }
        }
        if let Some((subject, body)) = head_msg {
            let cur_summary = self.commit_summary_input.read(cx).value().trim().to_string();
            if cur_summary.is_empty() {
                self.commit_summary_input
                    .update(cx, |s, cx| s.set_value(subject, window, cx));
                if !body.trim().is_empty() {
                    self.commit_body_input
                        .update(cx, |s, cx| s.set_value(body, window, cx));
                }
            }
        }
        cx.notify();
    }

    pub fn commit_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let summary = self.commit_summary_input.read(cx).value().trim().to_string();
        if summary.is_empty() {
            self.notify_toast(
                ToastKind::Error,
                self.language
                    .t("Please enter a commit message", "커밋 메시지를 입력해 주세요"),
                cx,
            );
            return;
        }
        let body = self.commit_body_input.read(cx).value().trim().to_string();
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
        let sign = repo.sign_commit;

        self.begin_busy(self.language.t("Creating commit...", "커밋 생성 중..."), cx);
        let rt = Arc::clone(&self.runtime);
        let msg_for_git = full_msg.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    engine.commit(&msg_for_git, amend, sign)?;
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
                        if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                            if !prev_oid.is_empty() && !amend {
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
                            repo.draft_commit_summary.clear();
                            repo.draft_commit_body.clear();
                            repo.drafts.clear();
                            repo.clear_file_selection();
                        }
                        app.commit_summary_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        app.commit_body_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            format!("{}: {summary}", app.language.t("Committed", "커밋 완료")),
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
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
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        match repo.undo.undo(&repo.engine) {
            Ok(msg) => {
                repo.drafts.clear();
                self.refresh_active_repo(cx);
                self.refresh_open_working_diff(cx);
                self.notify_toast(ToastKind::Success, msg, cx);
            }
            Err(e) => self.notify_toast(ToastKind::Error, e.to_string(), cx),
        }
    }

    pub fn redo_last(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        match repo.undo.redo(&repo.engine) {
            Ok(msg) => {
                repo.drafts.clear();
                self.refresh_active_repo(cx);
                self.refresh_open_working_diff(cx);
                self.notify_toast(ToastKind::Success, msg, cx);
            }
            Err(e) => self.notify_toast(ToastKind::Error, e.to_string(), cx),
        }
    }

    // --- Branches, Merge, Rebase, Cherry-pick, Revert, Reset, Tags ---

    pub fn checkout_ref(&mut self, target: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let repo_path = repo.engine.repo_path.clone();
        let from_ref = repo
            .summary
            .head_branch
            .clone()
            .or_else(|| repo.summary.head_oid.clone())
            .unwrap_or_else(|| "HEAD".into());
        let target_owned = target.to_string();
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Checking out {target_owned}..."),
            crate::i18n::AppLanguage::Ko => format!("{target_owned} 체크아웃 중..."),
        };

        self.loading_repo_label = Some(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let t_run = target_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.checkout(&t_run)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;
                match res {
                    Ok(Ok(_)) => {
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
                                    from_oid: None,
                                    to_oid: None,
                                },
                            );
                        }
                        app.refresh_repo_by_path(&repo_path, cx);
                        app.notify_toast(ToastKind::Success, format!("Checked out {target_owned}"), cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Checkout failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
        self.loading_repo_label = Some(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let n_run = name.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.create_branch(&n_run, from_owned.as_deref(), true))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(ToastKind::Success, format!("Created & checked out '{name}'"), cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Branch failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn delete_branch(&mut self, name: &str, oid: &str, force: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let repo_path = repo.engine.repo_path.clone();
        let name_owned = name.to_string();
        let oid_owned = oid.to_string();
        self.begin_busy(format!("Deleting branch '{name_owned}'..."), cx);

        let rt = Arc::clone(&self.runtime);
        let n_run = name_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.delete_branch(&n_run, force))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        if let Some(repo) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == repo_path)
                        {
                            repo.undo.push(
                                format!("Delete branch '{name_owned}'"),
                                UndoActionKind::DeleteBranch {
                                    branch_name: name_owned.clone(),
                                    branch_oid: oid_owned,
                                    force,
                                },
                            );
                        }
                        app.refresh_repo_by_path(&repo_path, cx);
                        app.notify_toast(
                            ToastKind::Info,
                            format!("Deleted branch '{name_owned}' (Undo available)"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        app.notify_toast(ToastKind::Error, format!("Delete branch failed: {e}"), cx)
                    }
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
        let branch_owned = branch.to_string();
        let label = match self.language {
            crate::i18n::AppLanguage::En => format!("Merging '{branch_owned}'..."),
            crate::i18n::AppLanguage::Ko => format!("'{branch_owned}' 병합 중..."),
        };
        self.loading_repo_label = Some(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let b_run = branch_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.merge(&b_run, false)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(ToastKind::Success, format!("Merged '{branch_owned}'"), cx),
                    Ok(Err(e)) => app.notify_toast(
                        ToastKind::Error,
                        format!("Merge conflict or error ({branch_owned}): {e}"),
                        cx,
                    ),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
        self.loading_repo_label = Some(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.cherry_pick(&oid_owned)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(ToastKind::Success, format!("Cherry-picked {short}"), cx),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Cherry-pick failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
        self.loading_repo_label = Some(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.revert_commit(&oid_owned)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(ToastKind::Success, format!("Reverted {short}"), cx),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Revert failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(
                        ToastKind::Success,
                        app.language.t("Operation completed", "작업을 완료했습니다"),
                        cx,
                    ),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Continue failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
                if let Some(r) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == root) {
                    r.active_conflict = None;
                    r.drafts.clear();
                    r.clear_file_selection();
                    if r.workspace_view == WorkspaceView::MergeConflict {
                        r.workspace_view = WorkspaceView::FileStatus;
                    }
                }
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(
                        ToastKind::Info,
                        app.language
                            .t("Operation aborted cleanly", "작업을 안전하게 중단했습니다"),
                        cx,
                    ),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Abort failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
        self.loading_repo_label = Some(label.clone());
        self.begin_busy(label, cx);

        let rt = Arc::clone(&self.runtime);
        let oid_run = oid_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || {
                    engine.reset_from(&prev_oid, &branch, &oid_run, mode)?;
                    hedgehog_core::Result::Ok((prev_oid, branch))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.loading_repo_label = None;
                match res {
                    Ok(Ok((prev_oid, branch))) => {
                        if mode == ResetMode::Hard {
                            if let Some(repo) = app
                                .open_repos
                                .iter_mut()
                                .find(|r| r.engine.repo_path == repo_path)
                            {
                                repo.undo = UndoManager::new();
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
                                },
                            );
                        }
                        app.refresh_repo_by_path(&repo_path, cx);
                        app.notify_toast(ToastKind::Success, format!("Reset ({mode:?}) completed"), cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Reset failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
        self.begin_busy(format!("Creating tag '{name_owned}'..."), cx);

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
                        app.notify_toast(ToastKind::Success, format!("Created tag '{name_owned}'"), cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Tag failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
        self.begin_busy(format!("Deleting tag '{name_owned}'..."), cx);

        let rt = Arc::clone(&self.runtime);
        let n_run = name_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.delete_tag(&n_run)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(ToastKind::Info, format!("Deleted tag '{name_owned}'"), cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Delete tag failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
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
        self.begin_busy("Fetching all remotes...", cx);

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.fetch_all()).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(ToastKind::Success, "Fetched all remotes", cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Fetch failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Fetch task error: {e}"), cx),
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
        self.begin_busy(format!("Pulling ({mode:?})..."), cx);

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.pull(mode)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(ToastKind::Success, "Pull completed", cx),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Pull failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Pull task error: {e}"), cx),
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
        self.modal = ModalKind::AddRemote {
            root: repo.engine.repo_path.clone(),
        };
        self.modal_primary_input
            .update(cx, |s, cx| s.set_value(name, window, cx));
        self.modal_secondary_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.modal_primary_input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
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
        self.modal = ModalKind::Push {
            root: repo.engine.repo_path.clone(),
            branch,
            remote,
            track: head.upstream.is_none(),
        };
        self.modal_primary_input
            .update(cx, |s, cx| s.set_value(target, window, cx));
        self.modal_primary_input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    pub fn push_current(&mut self, cx: &mut Context<Self>) {
        let ModalKind::Push {
            root,
            branch,
            remote: Some(remote),
            track,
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
        self.modal = ModalKind::None;
        self.begin_busy(format!("Pushing to {remote}..."), cx);

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || engine.push_branch(&remote, &branch, &target, track))
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(_)) => app.notify_toast(ToastKind::Success, "Push succeeded", cx),
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Push failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Push task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    // --- 3-Way Merge Conflict Editor ---

    pub fn open_merge_conflict(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        match load_conflict_file(&repo.engine.repo_path, path) {
            Ok(cf) => {
                repo.active_conflict = Some(cf);
                repo.workspace_view = WorkspaceView::MergeConflict;
                cx.notify();
            }
            Err(e) => self.notify_toast(ToastKind::Error, format!("Cannot open conflict file: {e}"), cx),
        }
    }

    pub fn set_conflict_choice(&mut self, hunk_id: usize, choice: ConflictChoice, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo_mut()
            && let Some(cf) = repo.active_conflict.as_mut()
        {
            cf.set_choice(hunk_id, choice, None);
        }
        cx.notify();
    }

    pub fn resolve_all_conflicts(&mut self, choice: ConflictChoice, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo_mut()
            && let Some(cf) = repo.active_conflict.as_mut()
        {
            let total = cf.total_conflicts();
            for id in 0..total {
                cf.set_choice(id, choice, None);
            }
        }
        cx.notify();
    }

    pub fn save_and_mark_resolved(&mut self, cx: &mut Context<Self>) {
        let Some((unresolved, path, repo_root, cf)) = self.active_repo().and_then(|repo| {
            repo.active_conflict.as_ref().map(|cf| {
                (
                    cf.unresolved_count(),
                    cf.path.clone(),
                    repo.engine.repo_path.clone(),
                    cf.clone(),
                )
            })
        }) else {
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
        if let Err(e) = cf.save_to_disk(&repo_root) {
            self.notify_toast(ToastKind::Error, format!("Failed saving resolved file: {e}"), cx);
            return;
        }
        let stage_res = self.active_repo_mut().map(|repo| {
            let res = repo.engine.stage_file(&path);
            if res.is_ok() {
                repo.active_conflict = None;
                repo.workspace_view = WorkspaceView::FileStatus;
            }
            res
        });
        match stage_res {
            Some(Ok(_)) => {
                self.refresh_active_repo(cx);
                self.notify_toast(
                    ToastKind::Success,
                    format!("Marked '{path}' resolved & staged"),
                    cx,
                );
            }
            Some(Err(e)) => self.notify_toast(ToastKind::Error, format!("git add failed: {e}"), cx),
            None => {}
        }
    }

    // --- Interactive Rebase ---

    pub fn open_interactive_rebase(&mut self, onto_oid: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo_mut() else {
            return;
        };
        match plan_interactive_rebase(&repo.engine, onto_oid) {
            Ok(items) if !items.is_empty() => {
                repo.rebase_onto = onto_oid.to_string();
                repo.rebase_items = items;
                repo.workspace_view = WorkspaceView::InteractiveRebase;
                cx.notify();
            }
            Ok(_) => self.notify_toast(ToastKind::Info, "No commits between selected base and HEAD", cx),
            Err(e) => self.notify_toast(ToastKind::Error, format!("Rebase plan failed: {e}"), cx),
        }
    }

    pub fn execute_rebase(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let onto = repo.rebase_onto.clone();
        let items = repo.rebase_items.clone();
        self.run_rebase(move || execute_interactive_rebase(&engine, &onto, &items), cx);
    }

    pub fn rebase_control(&mut self, action: &'static str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else { return };
        let engine = repo.engine.clone();
        self.run_rebase(
            move || match action {
                "continue" => rebase_continue(&engine),
                "skip" => rebase_skip(&engine),
                _ => rebase_abort(&engine),
            },
            cx,
        );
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
        self.loading_repo_label = Some(label.clone());
        self.begin_busy(label, cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn_blocking(move || {
                    let result = action();
                    (result, engine.detect_repo_state())
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.loading_repo_label = None;
                app.end_busy();
                let l = app.language;
                if let Some(repo) = app.open_repos.iter_mut().find(|r| r.engine.repo_path == path)
                    && let Ok((res, state)) = &result
                {
                    repo.summary.state = *state;
                    if *state == hedgehog_core::RepoState::Rebasing {
                        repo.workspace_view = WorkspaceView::InteractiveRebase;
                    } else if res.is_ok() {
                        repo.workspace_view = WorkspaceView::History;
                        repo.rebase_items.clear();
                        repo.rebase_onto.clear();
                    }
                }
                app.refresh_repo_by_path(&path, cx);
                match result {
                    Ok((Ok(_), hedgehog_core::RepoState::Rebasing)) => app.notify_toast(
                        ToastKind::Info,
                        l.t(
                            "Rebase paused. Edit the commit, then continue.",
                            "리베이스 일시 중지. 커밋을 수정한 후 계속하세요.",
                        ),
                        cx,
                    ),
                    Ok((Ok(_), _)) => app.notify_toast(
                        ToastKind::Success,
                        l.t("Rebase operation finished", "리베이스 작업이 끝났습니다"),
                        cx,
                    ),
                    Ok((Err(e), _)) => app.notify_toast(ToastKind::Error, format!("Rebase: {e}"), cx),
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
                            r.drafts.clear();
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

    pub fn stash_action(&mut self, index: usize, action: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repo() else {
            return;
        };
        let engine = repo.engine.clone();
        let root = repo.engine.repo_path.clone();
        let action_owned = action.to_string();
        self.begin_busy(format!("Stash {action_owned}..."), cx);
        let rt = Arc::clone(&self.runtime);
        let act = action_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || match act.as_str() {
                    "pop" => engine.stash_pop(index),
                    "apply" => engine.stash_apply(index),
                    "drop" => engine.stash_drop(index),
                    other => Err(hedgehog_core::HedgehogError::InvalidOperation(format!(
                        "Unknown stash action: {other}"
                    ))),
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.refresh_open_working_diff(cx);
                        app.notify_toast(ToastKind::Success, format!("Stash {action_owned} succeeded"), cx);
                    }
                    Ok(Err(e)) => {
                        app.notify_toast(ToastKind::Error, format!("Stash {action_owned} failed: {e}"), cx)
                    }
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Stash task error: {e}"), cx),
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
        self.begin_busy(format!("Starting GitFlow {kind_owned}..."), cx);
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
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            format!("Started GitFlow branch '{branch}'"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => {
                        app.notify_toast(ToastKind::Error, format!("GitFlow start failed: {e}"), cx)
                    }
                    Err(e) => app.notify_toast(ToastKind::Error, format!("GitFlow task error: {e}"), cx),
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
        self.begin_busy(format!("Finishing GitFlow {kind_owned}..."), cx);
        let rt = Arc::clone(&self.runtime);
        let k_run = kind_owned.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || match k_run.as_str() {
                    "feature" => GitFlow::finish_feature(&engine, &trimmed, true),
                    "release" => GitFlow::finish_release(&engine, &trimmed),
                    _ => GitFlow::finish_hotfix(&engine, &trimmed),
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                app.refresh_repo_by_path(&root, cx);
                match res {
                    Ok(Ok(())) => app.notify_toast(
                        ToastKind::Success,
                        format!("Finished GitFlow {kind_owned} '{name_for_msg}'"),
                        cx,
                    ),
                    Ok(Err(e)) => {
                        app.notify_toast(ToastKind::Error, format!("GitFlow finish failed: {e}"), cx)
                    }
                    Err(e) => app.notify_toast(ToastKind::Error, format!("GitFlow task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn add_worktree(&mut self, branch: &str, cx: &mut Context<Self>) {
        let branch = branch.trim().to_string();
        if branch.is_empty() || branch.contains("..") {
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
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Directory for New Git Worktree".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else {
                return;
            };
            let Some(folder) = paths.pop() else {
                return;
            };
            let safe_dir_name: String = branch
                .chars()
                .map(|c| match c {
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
                    _ => c,
                })
                .collect();
            let wt_dir = folder.join(safe_dir_name.trim_matches('.'));
            let setup = this
                .update(cx, |app, cx| {
                    let engine = app
                        .open_repos
                        .iter()
                        .find(|r| r.engine.repo_path == origin_root)
                        .map(|r| r.engine.clone())?;
                    app.modal = ModalKind::None;
                    app.begin_busy(
                        app.language
                            .t("Creating worktree...", "작업 트리를 생성하는 중..."),
                        cx,
                    );
                    Some((engine, Arc::clone(&app.runtime)))
                })
                .ok()
                .flatten();
            let Some((engine, rt)) = setup else {
                return;
            };
            let wt_for_git = wt_dir.clone();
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

    pub fn confirm_stash_drop(&mut self, index: usize, message: &str, cx: &mut Context<Self>) {
        self.ask_confirmation(
            DestructiveAction::DropStash {
                index,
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
            if repo.terminals.is_empty() {
                repo.active_terminal_idx = 0;
                hide_panel = true;
            } else if repo.active_terminal_idx >= repo.terminals.len() {
                repo.active_terminal_idx = repo.terminals.len() - 1;
            }
            repo.last_terminal_version = 0;
        }
        if hide_panel {
            self.show_terminal = false;
        }
        cx.notify();
    }

    pub fn spawn_terminal_session(&mut self, title: String, cwd: PathBuf, cx: &mut Context<Self>) {
        let Some(repo_root) = self.active_repo().map(|r| r.engine.repo_path.clone()) else {
            return;
        };
        let id = uuid::Uuid::new_v4().to_string();
        self.show_terminal = true;
        cx.notify();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(move || TerminalSession::spawn(id, title, cwd))
                .await;
            let _ = this.update(cx, |app, cx| match res {
                Ok(Ok(session)) => {
                    if let Some(repo) = app
                        .open_repos
                        .iter_mut()
                        .find(|r| r.engine.repo_path == repo_root)
                    {
                        repo.terminals.push(session);
                        repo.active_terminal_idx = repo.terminals.len() - 1;
                        repo.last_terminal_version = 0;
                    }
                    cx.notify();
                }
                Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Failed to spawn shell: {e}"), cx),
                Err(e) => app.notify_toast(ToastKind::Error, format!("Shell spawn task error: {e}"), cx),
            });
        })
        .detach();
    }

    pub fn send_terminal_command(&mut self, cmd: &str, cx: &mut Context<Self>) {
        if let Some(repo) = self.active_repo()
            && repo.terminals.is_empty()
        {
            let cwd = repo.engine.repo_path.clone();
            let repo_root = cwd.clone();
            let cmd_owned = cmd.to_string();
            let rt = Arc::clone(&self.runtime);
            cx.spawn(async move |this, cx| {
                let res = rt
                    .spawn_blocking(move || {
                        let session = TerminalSession::spawn("main", "main", cwd)?;
                        session.send_command(&cmd_owned)?;
                        anyhow::Ok(session)
                    })
                    .await;
                let _ = this.update(cx, |app, cx| match res {
                    Ok(Ok(session)) => {
                        if let Some(r) = app
                            .open_repos
                            .iter_mut()
                            .find(|r| r.engine.repo_path == repo_root)
                        {
                            r.terminals.push(session);
                            r.active_terminal_idx = r.terminals.len() - 1;
                            r.last_terminal_version = 0;
                        }
                        cx.notify();
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Terminal error: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Terminal task error: {e}"), cx),
                });
            })
            .detach();
            return;
        }
        if let Some(repo) = self.active_repo_mut()
            && let Some(term) = repo.terminals.get(repo.active_terminal_idx)
            && let Err(e) = term.send_command(cmd)
        {
            self.notify_toast(ToastKind::Error, format!("Terminal error: {e}"), cx);
        }
        cx.notify();
    }

    // --- Unified GitHub OAuth Sign-In (App Auth + Cloud Sync + Private Repos) ---

    pub fn cancel_github_sign_in(&mut self, cx: &mut Context<Self>) {
        self.auth_attempt_id = self.auth_attempt_id.wrapping_add(1);
        self.is_signing_in = false;
        if !self.is_busy {
            self.busy_label.clear();
        }
        let rt_cancel = Arc::clone(&self.runtime);
        rt_cancel.spawn(async {
            CloudClient::cancel_active_oauth().await;
        });
        self.notify_toast(
            ToastKind::Info,
            self.language
                .t("GitHub sign-in cancelled", "GitHub 로그인이 취소되었습니다"),
            cx,
        );
    }

    pub fn sign_in_with_github(&mut self, cx: &mut Context<Self>) {
        if self.is_signing_in {
            return;
        }
        self.auth_attempt_id = self.auth_attempt_id.wrapping_add(1);
        let attempt_id = self.auth_attempt_id;
        let cfg = self.backend_config.clone();
        self.is_signing_in = true;
        self.toast = None;
        self.busy_label = self
            .language
            .t(
                "Waiting for GitHub sign-in in browser...",
                "브라우저에서 GitHub 로그인을 기다리는 중...",
            )
            .into();
        cx.notify();

        let rt = Arc::clone(&self.runtime);
        let ui_options = hedgehog_auth::OAuthCallbackUiOptions {
            is_dark: self.palette.is_dark,
            is_korean: self.language == crate::i18n::AppLanguage::Ko,
            logo_png_bytes: Some(crate::assets::HEDGEHOG_LOGO_PNG_BYTES),
            on_focus: Some(Arc::new(|| {
                crate::deeplink::focus_existing_app_window();
            })),
        };
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let cloud = CloudClient::new(cfg);
                    let session = cloud.sign_in_github_only_with_options(ui_options).await?;
                    let ws = cloud.list_workspaces(&session).await.unwrap_or_default();
                    let patches = cloud.list_cloud_patches(&session).await.unwrap_or_default();
                    let repos = if let Some(ref tok) = session.github_provider_token {
                        GitHubClient::new()
                            .list_repositories(tok)
                            .await
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    anyhow::Ok((session, ws, patches, repos))
                })
                .await;

            let should_focus = this
                .update(cx, |app, cx| {
                    // Ignore stale/superseded sign-in attempts cleanly
                    if app.auth_attempt_id != attempt_id {
                        return false;
                    }
                    app.is_signing_in = false;
                    app.busy_label.clear();
                    match res {
                        Ok(Ok((session, ws, patches, repos))) => {
                            let uname = session.github_username.clone();
                            let gh_tok = session.github_provider_token.clone();
                            let gh_user = if uname.is_empty() {
                                None
                            } else {
                                Some(uname.clone())
                            };
                            app.clear_account();
                            app.github_token = gh_tok.clone();
                            app.github_username = gh_user.clone();
                            for r in &mut app.open_repos {
                                r.engine.set_github_token(gh_user.clone(), gh_tok.clone());
                            }
                            app.auth_session = Some(session);
                            app.workspaces = ws;
                            app.cloud_patches = patches;
                            app.github_repos = repos;
                            app.modal = ModalKind::None;
                            app.refresh_repo_github_prs(cx);
                            app.notify_toast(
                                ToastKind::Success,
                                format!("Signed in with GitHub (@{uname})"),
                                cx,
                            );
                            true
                        }
                        Ok(Err(e)) => {
                            app.notify_toast(ToastKind::Error, format!("GitHub sign-in failed: {e:#}"), cx);
                            false
                        }
                        Err(e) => {
                            app.notify_toast(ToastKind::Error, format!("Auth task error: {e}"), cx);
                            false
                        }
                    }
                })
                .unwrap_or(false);

            // Surface the OS window AFTER dropping GPUI's mutable AppCell borrow so synchronous
            // Win32 WM_ACTIVATE / WM_SETFOCUS messages never cause a re-entrant RefCell panic.
            if should_focus {
                std::thread::spawn(|| {
                    crate::deeplink::focus_existing_app_window();
                });
            }
        })
        .detach();
    }

    fn clear_account(&mut self) {
        self.workspaces.clear();
        self.cloud_patches.clear();
        self.auth_session = None;
        self.github_token = None;
        self.github_username = None;
        self.github_repos.clear();
        self.launchpad_items.clear();
        for r in &mut self.open_repos {
            r.engine.set_github_token(None, None);
            r.repo_prs.clear();
        }
    }

    pub fn enter_offline_local_mode(&mut self, cx: &mut Context<Self>) {
        self.auth_attempt_id = self.auth_attempt_id.wrapping_add(1);
        self.is_signing_in = false;
        let rt_cancel = Arc::clone(&self.runtime);
        rt_cancel.spawn(async {
            CloudClient::cancel_active_oauth().await;
        });

        self.clear_account();
        let attempt_id = self.auth_attempt_id;
        let session = AuthSession::offline_local();
        let cfg = self.backend_config.clone();
        let s_clone = session.clone();
        self.auth_session = Some(session);
        self.modal = ModalKind::None;

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let loaded = rt
                .spawn(async move {
                    let cloud = CloudClient::new(cfg);
                    // Clear any leftover authenticated tokens from keyring when entering offline mode
                    let _ = cloud.persist_session(&s_clone);
                    let ws = cloud.list_workspaces(&s_clone).await.unwrap_or_default();
                    let patches = cloud.list_cloud_patches(&s_clone).await.unwrap_or_default();
                    (ws, patches)
                })
                .await
                .ok();
            if let Some((ws, patches)) = loaded {
                let _ = this.update(cx, |app, cx| {
                    if app.auth_attempt_id != attempt_id {
                        return;
                    }
                    app.workspaces = ws;
                    app.cloud_patches = patches;
                    app.notify_toast(ToastKind::Info, "Local offline mode active", cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.auth_attempt_id = self.auth_attempt_id.wrapping_add(1);
        self.is_signing_in = false;
        let cfg = self.backend_config.clone();
        let cloud = CloudClient::new(cfg.clone());
        // Resolve the latest token (which may have been rotated in OS Keyring) and clear
        // keyring synchronously BEFORE returning to LoginGate so an immediate re-login can never race.
        let token_to_revoke = cloud
            .load_persisted_session()
            .filter(|s| !s.is_offline_local && !s.access_token.is_empty())
            .map(|s| s.access_token)
            .or_else(|| {
                self.auth_session
                    .as_ref()
                    .filter(|s| !s.is_offline_local && !s.access_token.is_empty())
                    .map(|s| s.access_token.clone())
            });
        cloud.sign_out();

        let rt_out = Arc::clone(&self.runtime);
        rt_out.spawn(async move {
            CloudClient::cancel_active_oauth().await;
            CloudClient::new(cfg)
                .revoke_remote_session(token_to_revoke.as_deref())
                .await;
        });

        self.clear_account();
        self.modal = ModalKind::LoginGate;
        self.notify_toast(
            ToastKind::Info,
            self.language.t("Signed out", "로그아웃되었습니다"),
            cx,
        );
    }

    pub fn refresh_repo_github_prs(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self.github_token.clone() else {
            return;
        };
        let owner_repo = self.active_repo().and_then(|r| r.github_owner_repo());
        let Some((owner, repo_name)) = owner_repo else {
            return;
        };

        let attempt_id = self.auth_attempt_id;
        let rt = Arc::clone(&self.runtime);
        let full = format!("{owner}/{repo_name}");
        cx.spawn(async move |this, cx| {
            let fetched = rt
                .spawn(async move {
                    let gh = GitHubClient::new();
                    let prs = gh
                        .list_pull_requests(&token, &owner, &repo_name)
                        .await
                        .unwrap_or_default();
                    let issues = gh
                        .list_issues(&token, &owner, &repo_name)
                        .await
                        .unwrap_or_default();
                    (prs, issues)
                })
                .await
                .ok();

            if let Some((prs, issues)) = fetched {
                let _ = this.update(cx, |app, cx| {
                    if app.auth_attempt_id != attempt_id {
                        return;
                    }
                    let mut items = Vec::new();
                    let mut repo_prs = Vec::new();
                    for pr in prs {
                        let item = LaunchpadItem {
                            id: format!("gh-pr-{}", pr.number),
                            provider: ProviderKind::GitHub,
                            is_pr: true,
                            repo_full_name: full.clone(),
                            number: format!("#{}", pr.number),
                            title: pr.title,
                            author: pr.user.login,
                            status: if pr.draft.unwrap_or(false) {
                                "Draft".into()
                            } else {
                                pr.state
                            },
                            head_branch: Some(pr.head.branch_name),
                            base_branch: Some(pr.base.branch_name),
                            web_url: pr.html_url,
                            updated_at: pr.updated_at,
                        };
                        repo_prs.push(item.clone());
                        items.push(item);
                    }
                    for iss in issues {
                        items.push(LaunchpadItem {
                            id: format!("gh-issue-{}", iss.number),
                            provider: ProviderKind::GitHub,
                            is_pr: false,
                            repo_full_name: full.clone(),
                            number: format!("#{}", iss.number),
                            title: iss.title,
                            author: iss.user.login,
                            status: iss.state,
                            head_branch: None,
                            base_branch: None,
                            web_url: iss.html_url,
                            updated_at: iss.updated_at,
                        });
                    }
                    if let Some(r) = app.active_repo_mut()
                        && r.github_owner_repo()
                            .is_some_and(|(owner, name)| format!("{owner}/{name}") == full)
                    {
                        r.repo_prs = repo_prs;
                    }
                    app.launchpad_items = items;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn create_github_pr(&mut self, title: String, base: String, cx: &mut Context<Self>) {
        let Some(token) = self.github_token.clone() else {
            self.notify_toast(ToastKind::Error, "Connect GitHub first", cx);
            return;
        };
        let Some(repo) = self.active_repo() else {
            return;
        };
        let Some((owner, repo_name)) = repo.github_owner_repo() else {
            self.notify_toast(ToastKind::Error, "Current repository has no GitHub remote", cx);
            return;
        };
        let head = repo.summary.head_branch.clone().unwrap_or_else(|| "main".into());
        let base = if base.trim().is_empty() {
            "main".into()
        } else {
            base.trim().to_string()
        };

        self.modal = ModalKind::None;
        self.begin_busy("Creating GitHub Pull Request...", cx);

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move {
                    GitHubClient::new()
                        .create_pull_request(&token, &owner, &repo_name, &title, "", &head, &base)
                        .await
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(pr)) => {
                        app.refresh_repo_github_prs(cx);
                        app.notify_toast(
                            ToastKind::Success,
                            format!("Created PR #{}: {}", pr.number, pr.title),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("PR error: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    // --- Workspaces & Cloud Patches ---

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
        let session = self
            .auth_session
            .clone()
            .unwrap_or_else(AuthSession::offline_local);
        let repo_paths: Vec<String> = self
            .open_repos
            .iter()
            .map(|r| r.engine.repo_path.to_string_lossy().to_string())
            .collect();
        let ws = WorkspaceRecord {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: session.user_id.clone(),
            name: name.clone(),
            description: desc,
            repo_paths,
            updated_at: chrono::Utc::now().timestamp(),
        };
        self.modal = ModalKind::None;
        let attempt_id = self.auth_attempt_id;
        let local = session.is_offline_local;
        let cfg = self.backend_config.clone();
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let client = CloudClient::new(cfg);
                    let fresh = client.ensure_fresh_session(&session).await?;
                    client.save_workspace(&fresh, &ws).await?;
                    anyhow::Ok((ws, fresh))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.auth_attempt_id != attempt_id {
                    return;
                }
                match res {
                    Ok(Ok((saved, fresh))) => {
                        if !local {
                            app.auth_session = Some(fresh);
                        }
                        app.workspaces.insert(0, saved);
                        let msg = if local {
                            app.language
                                .t("Workspace saved locally", "이 기기에 워크스페이스를 저장했습니다")
                        } else {
                            app.language.t(
                                "Workspace saved to your account",
                                "계정에 워크스페이스를 저장했습니다",
                            )
                        };
                        app.notify_toast(ToastKind::Success, msg, cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Cloud sync error: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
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
        let gh_u = self.github_username.clone();
        let gh_t = self.github_token.clone();
        self.begin_busy(format!("Batch fetching {} repos...", paths.len()), cx);

        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let count = rt
                .spawn_blocking(move || {
                    let mut ok = 0usize;
                    for p in paths {
                        if let Ok(mut eng) = GitEngine::open(&p) {
                            eng.set_github_token(gh_u.clone(), gh_t.clone());
                            if eng.fetch_all().is_ok() {
                                ok += 1;
                            }
                        }
                    }
                    ok
                })
                .await
                .unwrap_or(0);
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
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
                app.notify_toast(
                    ToastKind::Success,
                    format!("Batch fetched {count} repositories"),
                    cx,
                );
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
        let session = self
            .auth_session
            .clone()
            .unwrap_or_else(AuthSession::offline_local);

        self.modal = ModalKind::None;
        let attempt_id = self.auth_attempt_id;
        let local = session.is_offline_local;
        let cfg = self.backend_config.clone();
        self.begin_busy(self.language.t("Saving patch...", "패치를 저장하는 중..."), cx);
        let rt = Arc::clone(&self.runtime);
        let rt_inner = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let patch_content = rt_inner
                        .spawn_blocking(move || engine.export_wip_patch())
                        .await
                        .map_err(|e| anyhow::anyhow!("Export task error: {e}"))??;
                    if patch_content.trim().is_empty() {
                        anyhow::bail!("No working-tree diff to package into a Cloud Patch");
                    }
                    let record = CloudPatchRecord {
                        id,
                        share_code,
                        title: if title.trim().is_empty() {
                            "WIP Cloud Patch".into()
                        } else {
                            title.trim().to_string()
                        },
                        description: desc,
                        repo_name,
                        base_branch,
                        author_id: session.user_id.clone(),
                        author_email: session.email.clone(),
                        patch_content,
                        created_at: chrono::Utc::now().timestamp(),
                    };
                    let client = CloudClient::new(cfg);
                    let fresh = client.ensure_fresh_session(&session).await?;
                    client.create_cloud_patch(&fresh, &record).await?;
                    anyhow::Ok((record, fresh))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                if app.auth_attempt_id != attempt_id {
                    return;
                }
                match res {
                    Ok(Ok((saved, fresh))) => {
                        if !local {
                            app.auth_session = Some(fresh);
                        }
                        app.cloud_patches.insert(0, saved);
                        let msg = if local {
                            app.language
                                .t("Patch saved locally", "이 기기에 패치를 저장했습니다")
                        } else {
                            app.language.t(
                                "Private patch saved to your account",
                                "계정에 비공개 패치를 저장했습니다",
                            )
                        };
                        app.notify_toast(ToastKind::Success, msg, cx);
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Cloud sync error: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn apply_cloud_patch(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(patch) = self
            .cloud_patches
            .get(idx)
            .filter(|p| {
                self.auth_session
                    .as_ref()
                    .is_some_and(|s| p.author_id == s.user_id)
            })
            .cloned()
        else {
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
        let content = patch.patch_content;
        let title = patch.title;
        let code = patch.share_code;
        self.begin_busy(self.language.t("Applying patch...", "패치 적용 중..."), cx);
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt.spawn_blocking(move || engine.apply_patch(&content)).await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                match res {
                    Ok(Ok(_)) => {
                        app.refresh_repo_by_path(&root, cx);
                        app.notify_toast(
                            ToastKind::Success,
                            format!("Applied Cloud Patch '{title}' ({code})"),
                            cx,
                        );
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Apply patch failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Apply patch task error: {e}"), cx),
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
        let session = self
            .auth_session
            .clone()
            .unwrap_or_else(AuthSession::offline_local);
        let cfg = self.backend_config.clone();
        let attempt_id = self.auth_attempt_id;
        let id_del = id.clone();
        self.begin_busy(self.language.t("Deleting...", "삭제 중..."), cx);
        let local = session.is_offline_local;
        let rt = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let client = CloudClient::new(cfg);
                    let fresh = client.ensure_fresh_session(&session).await?;
                    if is_workspace {
                        client.delete_workspace(&fresh, &id_del).await?;
                    } else {
                        client.delete_cloud_patch(&fresh, &id_del).await?;
                    }
                    anyhow::Ok(fresh)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.end_busy();
                if app.auth_attempt_id != attempt_id {
                    return;
                }
                match res {
                    Ok(Ok(fresh)) => {
                        if !local {
                            app.auth_session = Some(fresh);
                        }
                        if is_workspace {
                            app.workspaces.retain(|w| w.id != id);
                            app.notify_toast(
                                ToastKind::Info,
                                app.language.t("Workspace deleted", "워크스페이스를 삭제했습니다"),
                                cx,
                            );
                        } else {
                            app.cloud_patches.retain(|p| p.id != id);
                            if app.expanded_patch_id.as_deref() == Some(id.as_str()) {
                                app.expanded_patch_id = None;
                            }
                            app.notify_toast(
                                ToastKind::Info,
                                app.language.t("Patch deleted", "패치를 삭제했습니다"),
                                cx,
                            );
                        }
                    }
                    Ok(Err(e)) => app.notify_toast(ToastKind::Error, format!("Delete failed: {e}"), cx),
                    Err(e) => app.notify_toast(ToastKind::Error, format!("Task error: {e}"), cx),
                }
            });
        })
        .detach();
    }
}

fn restore_tabs(
    saved_repo_paths: Option<Vec<PathBuf>>,
) -> hedgehog_core::Result<(Vec<LoadedRepoData>, Option<String>)> {
    hedgehog_core::git_exec::detect_git_binary()?;
    let had_saved_state = saved_repo_paths.is_some();
    let paths = saved_repo_paths.unwrap_or_else(|| std::env::current_dir().into_iter().collect());
    let mut out = Vec::new();
    let mut failure = None;
    // Each tab already fans out into concurrent Git queries.
    for group in paths.chunks(2) {
        std::thread::scope(|s| {
            let handles: Vec<_> = group
                .iter()
                .map(|path| s.spawn(move || OpenRepoTab::load_data_blocking(GitEngine::open(path)?)))
                .collect();
            for handle in handles {
                match handle.join().expect("repo restore worker") {
                    Ok(data) => out.push(data),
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
    }
    Ok((out, failure))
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

#[cfg(test)]
mod tests {
    use super::editor_content;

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
}
