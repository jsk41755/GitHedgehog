use crate::diff::{build_hunk_patch, build_hunk_patch_for_unstage, build_line_patch, parse_unified_diff};
use crate::error::{HedgehogError, Result};
use crate::graph::compute_commit_graph_layout;
use crate::models::{
    BlameLine, CommitNode, FileChange, FileChangeKind, FileDiff, GitFlowConfig, GitRef, HookInfo,
    LfsFileInfo, PullMode, RefKind, RemoteInfo, RepoState, RepoSummary, ResetMode, StashEntry, SubmoduleInfo,
    WorkingTreeStatus, WorktreeInfo,
};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

static LFS_INSTALLED: OnceLock<bool> = OnceLock::new();

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Combined working-tree status + live HEAD snapshot returned by a single
/// `git status --porcelain=v2 --branch -z -uall` invocation (avoids spawning
/// separate `symbolic-ref` and `rev-parse` processes after every Stage/Unstage).
#[derive(Debug, Clone, Default)]
pub struct WorkingTreeAndHead {
    pub status: WorkingTreeStatus,
    pub head_branch: Option<String>,
    pub head_oid: Option<String>,
    pub ahead: usize,
    pub behind: usize,
}

/// Snapshot of repository Git config values read in a single `git config --list` call.
#[derive(Debug, Clone, Default)]
pub struct RepoConfigSnapshot {
    pub gitflow_initialized: bool,
    pub gitflow_config: GitFlowConfig,
    pub user_name: String,
    pub user_email: String,
    pub signing_enabled: bool,
    pub signing_format: String,
}

/// Captured live tip and per-branch local config (`branch.<name>.*`) saved
/// right before deleting a branch so Undo can restore upstream tracking cleanly.
#[derive(Debug, Clone)]
pub struct DeletedBranchInfo {
    pub oid: String,
    pub config_entries: Vec<(String, String)>,
}

/// Core Git executable engine.
/// Runs native `git` commands with zero console flash on Windows and
/// machine-readable plumbing/porcelain flags (authenticating remotes via native SSH / GCM).
#[derive(Debug, Clone)]
pub struct GitEngine {
    pub repo_path: PathBuf,
    git_dir: PathBuf,
    git_common_dir: PathBuf,
    git_binary: PathBuf,
    #[cfg(test)]
    force_legacy_merge_guard: bool,
    #[cfg(test)]
    fail_stash_ref_rename_for_test: bool,
}

impl GitEngine {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let git_binary = detect_git_binary()?;
        let raw = path.as_ref().to_path_buf();
        let mut cmd = base_command(&git_binary);
        cmd.current_dir(&raw).args([
            "rev-parse",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
        ]);
        // Only ordinary non-repositories may offer Init. Propagate bare repos,
        // dubious ownership, damaged metadata and I/O failures to the caller.
        let toplevel = match exec_checked(cmd, "git rev-parse --show-toplevel") {
            Err(HedgehogError::GitCommandFailed { stderr, .. })
                if stderr.starts_with("fatal: not a git repository")
                    && raw
                        .join(".git")
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Err(HedgehogError::NotARepository(raw.display().to_string()));
            }
            result => result?,
        };
        let mut lines = toplevel.lines();
        let root = PathBuf::from(lines.next().unwrap_or("").trim_end_matches('\r'));
        let git_dir = lines
            .next()
            .map(|s| PathBuf::from(s.trim_end_matches('\r')))
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| root.join(".git"));
        let git_common_dir = lines
            .next()
            .map(|s| {
                let p = PathBuf::from(s.trim_end_matches('\r'));
                if p.is_absolute() {
                    p
                } else {
                    let joined = raw.join(&p);
                    if std::fs::canonicalize(&joined).ok() == std::fs::canonicalize(&git_dir).ok() {
                        git_dir.clone()
                    } else {
                        joined
                    }
                }
            })
            .unwrap_or_else(|| git_dir.clone());
        Ok(Self {
            repo_path: root,
            git_dir,
            git_common_dir,
            git_binary,
            #[cfg(test)]
            force_legacy_merge_guard: false,
            #[cfg(test)]
            fail_stash_ref_rename_for_test: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_legacy_merge_guard_for_test(mut self) -> Self {
        self.force_legacy_merge_guard = true;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_failing_stash_ref_rename_for_test(mut self) -> Self {
        self.fail_stash_ref_rename_for_test = true;
        self
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub fn git_common_dir(&self) -> &Path {
        &self.git_common_dir
    }

    pub(crate) fn git_binary(&self) -> &Path {
        &self.git_binary
    }

    pub fn init_repo<P: AsRef<Path>>(path: P, default_branch: &str) -> Result<Self> {
        let git_binary = detect_git_binary()?;
        std::fs::create_dir_all(path.as_ref())?;
        let mut cmd = base_command(&git_binary);
        cmd.current_dir(path.as_ref())
            .args(["init", "-b", default_branch]);
        exec_checked(cmd, "git init")?;
        Self::open(path)
    }

    /// Clones a public or private Git repository using the system's native Git
    /// authentication (SSH keys or Git Credential Manager).
    pub fn clone_repo<P: AsRef<Path>>(url: &str, dest: P) -> Result<Self> {
        let git_binary = detect_git_binary()?;
        if let Some(parent) = dest.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut cmd = base_command(&git_binary);
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .args(["clone", "--progress", "--", url])
            .arg(dest.as_ref());
        exec_checked(cmd, "git clone")?;
        Self::open(dest)
    }

    /// Runs a git command in `self.repo_path` and returns UTF-8 stdout.
    pub fn run_git(&self, args: &[&str]) -> Result<String> {
        let mut cmd = base_command(&self.git_binary);
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args);
        exec_checked(cmd, &format!("git {}", args.join(" ")))
    }

    pub fn run_git_network(&self, args: &[&str]) -> Result<String> {
        self.run_git(args)
    }

    fn run_git_noninteractive_editor(&self, args: &[&str]) -> Result<String> {
        let mut cmd = base_command(&self.git_binary);
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true")
            .args(["-c", "core.editor=true"])
            .args(args);
        exec_checked(cmd, &format!("git {}", args.join(" ")))
    }

    pub fn run_git_with_stdin(&self, args: &[&str], stdin_data: &str) -> Result<String> {
        self.run_git_with_stdin_bytes(args, stdin_data.as_bytes())
    }

    pub fn run_git_with_stdin_bytes(&self, args: &[&str], stdin_data: &[u8]) -> Result<String> {
        let mut cmd = base_command(&self.git_binary);
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        let stdin_pipe = child.stdin.take();
        let data = stdin_data;
        // Write stdin concurrently while wait_with_output() drains stdout/stderr to prevent pipe deadlocks
        // and preserve Git's real stderr even when Git exits early (BrokenPipe).
        let (write_res, output_res) = std::thread::scope(|s| {
            let writer = s.spawn(move || {
                if let Some(mut stdin) = stdin_pipe {
                    stdin.write_all(data)
                } else {
                    Ok(())
                }
            });
            let output_res = child.wait_with_output();
            let write_res = writer
                .join()
                .unwrap_or_else(|_| Err(std::io::Error::other("stdin writer thread panicked")));
            (write_res, output_res)
        });
        let output = output_res?;
        if !output.status.success() {
            return Err(HedgehogError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        if let Err(e) = write_res
            && e.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(e.into());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Returns the canonical checked-out branch name (e.g. `v1`, never Git's disambiguated
    /// `heads/v1` when a tag shares the same name), or `Ok(None)` when `HEAD` is detached.
    pub fn current_branch_name(&self) -> Result<Option<String>> {
        match self.run_git(&["symbolic-ref", "--quiet", "HEAD"]) {
            Ok(raw) => Ok(raw
                .trim()
                .strip_prefix("refs/heads/")
                .filter(|s| !s.is_empty())
                .map(str::to_owned)),
            Err(HedgehogError::GitCommandFailed { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Lightweight live snapshot of `(current_branch_name, head_oid)` used to detect
    /// external `HEAD` / branch switches without reloading full commit history.
    pub fn head_snapshot(&self) -> (Option<String>, Option<String>) {
        let branch = self.current_branch_name().ok().flatten();
        let oid = self
            .run_git(&["rev-parse", "--verify", "--quiet", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        (branch, oid)
    }

    /// Reads repository config values (`user.*`, `gitflow.*`, `commit.gpgsign`, `gpg.format`)
    /// in a single `git config --list` invocation so callers can run it in parallel with
    /// [`Self::working_tree_status_with_head`] instead of spawning 4 sequential Git processes.
    pub fn read_repo_config(&self) -> RepoConfigSnapshot {
        let mut cfg = RepoConfigSnapshot {
            signing_format: "openpgp".to_string(),
            ..RepoConfigSnapshot::default()
        };
        if let Ok(cfg_out) = self.run_git(&["config", "--list"]) {
            for line in cfg_out.lines() {
                if let Some((key, val)) = line.split_once('=') {
                    let v = val.trim();
                    match key {
                        "gitflow.branch.master" if !v.is_empty() => {
                            cfg.gitflow_initialized = true;
                            cfg.gitflow_config.master_branch = v.to_string();
                        }
                        "gitflow.branch.develop" if !v.is_empty() => {
                            cfg.gitflow_config.develop_branch = v.to_string();
                        }
                        "gitflow.prefix.feature" => cfg.gitflow_config.feature_prefix = v.to_string(),
                        "gitflow.prefix.release" => cfg.gitflow_config.release_prefix = v.to_string(),
                        "gitflow.prefix.hotfix" => cfg.gitflow_config.hotfix_prefix = v.to_string(),
                        "gitflow.prefix.versiontag" => cfg.gitflow_config.version_tag_prefix = v.to_string(),
                        "user.name" => cfg.user_name = v.to_string(),
                        "user.email" => cfg.user_email = v.to_string(),
                        "commit.gpgsign" => {
                            cfg.signing_enabled =
                                matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1");
                        }
                        "gpg.format" if !v.is_empty() => {
                            cfg.signing_format = v.to_string();
                        }
                        _ => {}
                    }
                }
            }
        }
        cfg
    }

    /// Assembles a [`RepoSummary`] from a [`WorkingTreeAndHead`] status snapshot,
    /// [`RepoConfigSnapshot`], and optional preloaded `refs` without spawning additional
    /// `rev-parse` / `symbolic-ref` / `rev-list` commands.
    pub fn build_summary(
        &self,
        head: &WorkingTreeAndHead,
        cfg: RepoConfigSnapshot,
        refs: Option<&[GitRef]>,
    ) -> RepoSummary {
        let name = self
            .repo_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("repository")
            .to_string();
        let is_detached = head.head_branch.is_none() && head.head_oid.is_some();
        let state = self.detect_repo_state();
        let lfs_installed = is_git_lfs_installed(&self.git_binary);
        let (ahead, behind) = if head.head_branch.is_some() {
            refs.and_then(|rs| {
                rs.iter()
                    .find(|r| r.kind == RefKind::LocalBranch && r.is_current)
                    .map(|r| (r.ahead, r.behind))
            })
            .unwrap_or((head.ahead, head.behind))
        } else {
            (0, 0)
        };

        RepoSummary {
            path: self.repo_path.clone(),
            name,
            head_branch: head.head_branch.clone(),
            head_oid: head.head_oid.clone(),
            is_detached,
            state,
            ahead,
            behind,
            gitflow_initialized: cfg.gitflow_initialized,
            gitflow_config: cfg.gitflow_config,
            lfs_installed,
            user_name: cfg.user_name,
            user_email: cfg.user_email,
            signing_enabled: cfg.signing_enabled,
            signing_format: cfg.signing_format,
        }
    }

    /// Reads repository summary (HEAD, branch, ahead/behind, state, GitFlow/LFS/signing config).
    pub fn summary(&self) -> Result<RepoSummary> {
        let name = self
            .repo_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("repository")
            .to_string();

        let head_oid = self
            .run_git(&["rev-parse", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let sym_branch = self.current_branch_name().ok().flatten();

        let is_detached = sym_branch.is_none() && head_oid.is_some();

        let (ahead, behind) = if sym_branch.is_some() {
            self.head_ahead_behind().unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        let state = self.detect_repo_state();
        let cfg = self.read_repo_config();
        let lfs_installed = is_git_lfs_installed(&self.git_binary);

        Ok(RepoSummary {
            path: self.repo_path.clone(),
            name,
            head_branch: sym_branch,
            head_oid,
            is_detached,
            state,
            ahead,
            behind,
            gitflow_initialized: cfg.gitflow_initialized,
            gitflow_config: cfg.gitflow_config,
            lfs_installed,
            user_name: cfg.user_name,
            user_email: cfg.user_email,
            signing_enabled: cfg.signing_enabled,
            signing_format: cfg.signing_format,
        })
    }

    fn head_ahead_behind(&self) -> Result<(usize, usize)> {
        let out = self.run_git(&["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])?;
        let mut parts = out.split_whitespace();
        let ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        Ok((ahead, behind))
    }

    pub fn detect_repo_state(&self) -> RepoState {
        let git_dir = &self.git_dir;

        if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
            RepoState::Rebasing
        } else if git_dir.join("MERGE_HEAD").exists() {
            RepoState::Merging
        } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
            RepoState::CherryPicking
        } else if git_dir.join("REVERT_HEAD").exists() {
            RepoState::Reverting
        } else if git_dir.join("BISECT_LOG").exists() {
            RepoState::Bisecting
        } else {
            RepoState::Clean
        }
    }

    /// Lists all local branches, remote branches, and tags with ahead/behind info.
    /// Annotated tags are peeled via `%(*objectname)` so `oid` always points to the target commit.
    pub fn list_refs(&self) -> Result<Vec<GitRef>> {
        let fmt = "%(refname)\x1f%(refname:short)\x1f%(objectname)\x1f%(HEAD)\x1f%(upstream:short)\x1f%(upstream:track)\x1f%(*objectname)\x1f%(push:remotename)\x1f%(push:remoteref)\x1f%(upstream:remotename)\x1f%(upstream:remoteref)";
        let out = self.run_git(&[
            "for-each-ref",
            &format!("--format={fmt}"),
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ])?;
        let mut refs = Vec::new();
        for line in out.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 6 {
                continue;
            }
            let full_name = parts[0].to_string();
            let short_name = parts[1];
            let ref_oid = parts[2].trim().to_string();
            let peeled = parts.get(6).map(|s| s.trim()).unwrap_or("");
            let oid = if !peeled.is_empty() {
                peeled.to_string()
            } else {
                ref_oid.clone()
            };
            let is_current = parts[3].trim() == "*";
            let upstream = if parts[4].is_empty() {
                None
            } else {
                Some(parts[4].to_string())
            };
            let (ahead, behind) = parse_track_counts(parts[5]);

            // Derive canonical names from `full_name` instead of `%(refname:short)`.
            // When a branch and a tag share the same name (e.g. `v0.0.0-test`), Git's
            // `%(refname:short)` prepends `heads/` or `tags/`, which would corrupt
            // downstream ref paths like `refs/tags/tags/v0.0.0-test`.
            let (kind, name) = if let Some(local) = full_name.strip_prefix("refs/heads/") {
                (RefKind::LocalBranch, local.to_string())
            } else if let Some(remote_br) = full_name.strip_prefix("refs/remotes/") {
                // Skip symbolic remote HEAD pointers (`refs/remotes/<remote>/HEAD`):
                // Git shortens their `%(refname:short)` to bare `<remote>` (e.g. `"origin"`),
                // which is the remote server alias, not an actual remote-tracking branch.
                if full_name.ends_with("/HEAD") || !remote_br.contains('/') || !short_name.contains('/') {
                    continue;
                }
                (RefKind::RemoteBranch, remote_br.to_string())
            } else if let Some(tag) = full_name.strip_prefix("refs/tags/") {
                (RefKind::Tag, tag.to_string())
            } else {
                continue;
            };

            let field = |i: usize| parts.get(i).copied().filter(|v| !v.is_empty());
            let push_remote = field(7).or_else(|| field(9));
            let push_branch = field(8)
                .or_else(|| if push_remote == field(9) { field(10) } else { None })
                .and_then(|r| r.strip_prefix("refs/heads/"));
            refs.push(GitRef {
                push_remote: push_remote.map(str::to_owned),
                push_branch: push_branch.map(str::to_owned),
                name,
                full_name,
                kind,
                oid,
                ref_oid,
                is_current,
                upstream,
                ahead,
                behind,
            });
        }
        Ok(refs)
    }

    pub fn list_remotes(&self) -> Result<Vec<RemoteInfo>> {
        let out = self.run_git(&["remote", "-v"])?;
        let mut map: HashMap<String, RemoteInfo> = HashMap::new();
        for line in out.lines() {
            // Only the tab and final direction marker are delimiters. A
            // local remote's path can contain spaces and parentheses.
            let Some((name, rest)) = line.split_once('\t') else {
                continue;
            };
            let Some((url, dir)) = rest.rsplit_once(" (") else {
                continue;
            };
            let name = name.to_owned();
            let url = url.to_owned();
            let entry = map.entry(name.clone()).or_insert(RemoteInfo {
                name,
                fetch_url: url.clone(),
                push_url: url.clone(),
            });
            if dir.contains("fetch") {
                entry.fetch_url = url;
            } else if dir.contains("push") {
                entry.push_url = url;
            }
        }
        let mut list: Vec<_> = map.into_values().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(list)
    }

    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        validate_remote_inputs(name, url)?;
        self.run_git(&["remote", "add", "--", name, url])?;
        Ok(())
    }

    pub fn set_remote_url(&self, name: &str, url: &str) -> Result<()> {
        validate_remote_inputs(name, url)?;
        if !self.list_remotes()?.iter().any(|r| r.name == name) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Remote '{name}' does not exist"
            )));
        }
        self.run_git(&["remote", "set-url", "--", name, url])?;
        Ok(())
    }

    pub fn remove_remote(&self, expected: &RemoteInfo) -> Result<()> {
        if !self.list_remotes()?.contains(expected) {
            return Err(HedgehogError::InvalidOperation(
                "Remote changed. Refresh before removing it.".into(),
            ));
        }
        self.run_git(&["remote", "remove", "--", &expected.name])?;
        Ok(())
    }

    /// Loads paginated commits (default 500 per page for low memory footprint)
    /// and computes straight-line swimlane DAG graph layout.
    pub fn load_commit_graph(
        &self,
        limit: usize,
        skip: usize,
        search_query: Option<&str>,
    ) -> Result<Vec<CommitNode>> {
        self.load_commit_graph_with_refs(limit, skip, search_query, None)
    }

    /// Variant of [`Self::load_commit_graph`] that reuses an already-loaded ref list
    /// instead of spawning a redundant `git for-each-ref`, and skips bulk `%G?` GPG
    /// verification (which would otherwise spawn `gpg --verify` up to `limit` times).
    pub fn load_commit_graph_with_refs(
        &self,
        limit: usize,
        skip: usize,
        search_query: Option<&str>,
        preloaded_refs: Option<&[GitRef]>,
    ) -> Result<Vec<CommitNode>> {
        let mut commits = self.load_commit_page_with_refs(limit, skip, search_query, preloaded_refs)?;
        compute_commit_graph_layout(&mut commits);
        Ok(commits)
    }

    /// Loads one raw commit page without running full graph layout, for feeding directly
    /// into [`crate::graph::PagedCommitHistory`] for incremental layout.
    pub fn load_commit_page_with_refs(
        &self,
        limit: usize,
        skip: usize,
        search_query: Option<&str>,
        preloaded_refs: Option<&[GitRef]>,
    ) -> Result<Vec<CommitNode>> {
        let owned_refs;
        let all_refs: &[GitRef] = match preloaded_refs {
            Some(r) => r,
            None => {
                owned_refs = self.list_refs().unwrap_or_default();
                &owned_refs
            }
        };
        let mut refs_by_oid: HashMap<&str, Vec<GitRef>> = HashMap::new();
        for r in all_refs {
            refs_by_oid.entry(r.oid.as_str()).or_default().push(r.clone());
        }

        // Format fields separated by Unit Separator (\x1f) and records by Record Separator (\x1e).
        // Deliberately omit `%G?` and pass `--no-show-signature` to prevent N synchronous
        // GPG/SSH signature verifications on every history load; inspect single commits lazily.
        let format_arg = "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%s%x1f%b%x1e";
        let limit_str = limit.to_string();
        let skip_str = skip.to_string();

        let mut args = vec![
            "log",
            "--all",
            "--topo-order",
            "--no-show-signature",
            "--encoding=UTF-8",
            "-n",
            &limit_str,
            "--skip",
            &skip_str,
            format_arg,
        ];
        let filter;
        let revision;
        if let Some(q) = search_query.map(str::trim).filter(|s| !s.is_empty()) {
            if (7..=64).contains(&q.len())
                && q.bytes().all(|c| c.is_ascii_hexdigit())
                && let Ok(oid) =
                    self.run_git(&["rev-parse", "--verify", "--quiet", &format!("{q}^{{commit}}")])
            {
                revision = oid.trim().to_string();
                args.retain(|a| *a != "--all");
                args.extend(["--no-walk", &revision, "--"]);
            } else {
                filter = if let Some(name) = q.strip_prefix("author:") {
                    format!("--author={}", name.trim())
                } else {
                    format!("--grep={q}")
                };
                args.extend(["--fixed-strings", "--regexp-ignore-case", &filter]);
            }
        }

        let raw = match self.run_git(&args) {
            Ok(s) => s,
            Err(HedgehogError::GitCommandFailed { ref stderr, .. })
                if stderr.contains("does not have any commits yet") =>
            {
                return Ok(Vec::new());
            }
            Err(e) => return Err(e),
        };

        let mut commits = Vec::new();
        for record in raw.split('\x1e') {
            let trimmed = record.trim_start_matches(['\n', '\r']);
            if trimmed.is_empty() {
                continue;
            }
            let fields: Vec<&str> = trimmed.split('\x1f').collect();
            if fields.len() < 8 {
                continue;
            }
            let oid = fields[0].trim().to_string();
            let short_oid = fields[1].trim().to_string();
            let parents: Vec<String> = fields[2].split_whitespace().map(|s| s.to_string()).collect();
            let author_name = fields[3].to_string();
            let author_email = fields[4].to_string();
            let timestamp = fields[5].trim().parse::<i64>().unwrap_or(0);
            let subject = fields[6].to_string();
            let body = fields[7].trim().to_string();

            let refs = refs_by_oid.remove(oid.as_str()).unwrap_or_default();

            commits.push(CommitNode {
                oid,
                short_oid,
                parents,
                author_name,
                author_email,
                timestamp,
                subject,
                body,
                refs,
                is_signed: false,
                lane: 0,
                color_idx: 0,
                incoming_edges: Vec::new(),
                outgoing_edges: Vec::new(),
                max_lanes: 1,
            });
        }

        Ok(commits)
    }

    /// Loads up to `limit` commits starting from a specific revision (e.g. a branch/tag OID
    /// older than the first 5,000 commits in `--all` history) with ref decorations attached.
    pub fn load_commit_page_from_rev(
        &self,
        rev: &str,
        limit: usize,
        skip: usize,
        preloaded_refs: Option<&[GitRef]>,
    ) -> Result<Vec<CommitNode>> {
        validate_non_flag(rev, "revision")?;
        let owned_refs;
        let all_refs: &[GitRef] = match preloaded_refs {
            Some(r) => r,
            None => {
                owned_refs = self.list_refs().unwrap_or_default();
                &owned_refs
            }
        };
        let mut refs_by_oid: HashMap<&str, Vec<GitRef>> = HashMap::new();
        for r in all_refs {
            refs_by_oid.entry(r.oid.as_str()).or_default().push(r.clone());
        }
        let format_arg = "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%s%x1f%b%x1e";
        let limit_str = limit.to_string();
        let skip_arg = format!("--skip={skip}");
        let mut args = vec![
            "log",
            "--topo-order",
            "--no-show-signature",
            "--encoding=UTF-8",
            "-n",
            &limit_str,
        ];
        if skip > 0 {
            args.push(&skip_arg);
        }
        args.extend([format_arg, "--end-of-options", rev, "--"]);
        let raw = self.run_git(&args)?;
        let mut commits = Vec::new();
        for record in raw.split('\x1e') {
            let trimmed = record.trim_start_matches(['\n', '\r']);
            if trimmed.is_empty() {
                continue;
            }
            let fields: Vec<&str> = trimmed.split('\x1f').collect();
            if fields.len() < 8 {
                continue;
            }
            let oid = fields[0].trim().to_string();
            let short_oid = fields[1].trim().to_string();
            let parents: Vec<String> = fields[2].split_whitespace().map(|s| s.to_string()).collect();
            let author_name = fields[3].to_string();
            let author_email = fields[4].to_string();
            let timestamp = fields[5].trim().parse::<i64>().unwrap_or(0);
            let subject = fields[6].to_string();
            let body = fields[7].trim().to_string();
            let refs = refs_by_oid.remove(oid.as_str()).unwrap_or_default();
            commits.push(CommitNode {
                oid,
                short_oid,
                parents,
                author_name,
                author_email,
                timestamp,
                subject,
                body,
                refs,
                is_signed: false,
                lane: 0,
                color_idx: 0,
                incoming_edges: Vec::new(),
                outgoing_edges: Vec::new(),
                max_lanes: 1,
            });
        }
        Ok(commits)
    }

    /// Reads the exact `(subject, body)` of `HEAD` directly from Git so Amend never reads
    /// a filtered search result when `HEAD` is absent from the current graph page.
    pub fn head_commit_message(&self) -> Result<Option<(String, String)>> {
        if self
            .run_git(&["rev-parse", "--verify", "--quiet", "HEAD"])
            .is_err()
        {
            return Ok(None);
        }
        let raw = self.run_git(&[
            "log",
            "-n",
            "1",
            "--no-show-signature",
            "--encoding=UTF-8",
            "--format=%s%x1f%b",
            "HEAD",
        ])?;
        let mut parts = raw.splitn(2, '\x1f');
        let subject = parts
            .next()
            .unwrap_or_default()
            .trim_end_matches(['\r', '\n'])
            .to_string();
        let body = parts.next().unwrap_or_default().trim().to_string();
        Ok(Some((subject, body)))
    }

    /// Lazily verifies whether a single commit has a valid trusted cryptographic signature (`%G? == G`).
    /// Rejects bad (`B`), unknown-validity (`U`), expired (`X`/`Y`), and revoked (`R`) signatures.
    pub fn check_commit_signed(&self, oid: &str) -> bool {
        if validate_non_flag(oid, "commit OID").is_err() {
            return false;
        }
        self.run_git(&["log", "-n", "1", "--encoding=UTF-8", "--format=%G?", oid, "--"])
            .map(|s| s.trim() == "G")
            .unwrap_or(false)
    }

    /// File paths from status must never be reconstructed from lossy UTF-8
    /// or interpreted as wildcard pathspecs by a subsequent Git command.
    fn file_command(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut cmd = base_command(&self.git_binary);
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .arg("--literal-pathspecs")
            .args(args);
        exec_checked_bytes(cmd, &format!("git {}", args.join(" ")))
    }

    /// Streams Git stdout with a strict byte ceiling, killing the child immediately on overflow
    /// so huge diffs or binary files never exhaust memory.
    fn run_git_bytes_limited(&self, args: &[&str], max_bytes: u64, limit_msg: &str) -> Result<Vec<u8>> {
        let mut cmd = base_command(&self.git_binary);
        let mut child = cmd
            .current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .arg("--literal-pathspecs")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        std::thread::scope(|scope| {
            let errors = scope.spawn(move || {
                let mut prefix = Vec::new();
                let _ = stderr.by_ref().take(8192).read_to_end(&mut prefix);
                let _ = std::io::copy(&mut stderr, &mut std::io::sink());
                prefix
            });
            let mut bytes = Vec::new();
            let read_res = stdout.take(max_bytes + 1).read_to_end(&mut bytes);
            let overflow = read_res.is_ok() && bytes.len() as u64 > max_bytes;
            if read_res.is_err() || overflow {
                let _ = child.kill();
            }
            let status = child.wait()?;
            read_res?;
            if overflow {
                return Err(HedgehogError::InvalidOperation(limit_msg.to_string()));
            }
            if !status.success() {
                return Err(HedgehogError::GitCommandFailed {
                    command: format!("git {}", args.join(" ")),
                    stderr: String::from_utf8_lossy(&errors.join().expect("stderr reader"))
                        .trim()
                        .to_owned(),
                });
            }
            Ok(bytes)
        })
    }

    /// Bound stdout before parsing. Returning a partial patch would make
    /// line and hunk staging unsafe, so fail the whole preview on overflow.
    fn preview_command(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut cmd = base_command(&self.git_binary);
        let mut child = cmd
            .current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .arg("--literal-pathspecs")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        // Drain stderr concurrently, but retain only the first 8 KiB.
        std::thread::scope(|scope| {
            let errors = scope.spawn(move || {
                let mut prefix = Vec::new();
                let _ = stderr.by_ref().take(8192).read_to_end(&mut prefix);
                let _ = std::io::copy(&mut stderr, &mut std::io::sink());
                prefix
            });
            let output = read_preview(stdout);
            if output.is_err() {
                let _ = child.kill();
            }
            let status = child.wait()?;
            let bytes = output?;
            if !status.success() {
                return Err(HedgehogError::GitCommandFailed {
                    command: format!("git {}", args.join(" ")),
                    stderr: String::from_utf8_lossy(&errors.join().expect("stderr reader"))
                        .trim()
                        .to_owned(),
                });
            }
            Ok(bytes)
        })
    }

    /// NUL-separated paths are unquoted and preserve whitespace. Git emits
    /// the destination first and the source in a second field for renames.
    pub fn working_tree_status(&self) -> Result<WorkingTreeStatus> {
        self.working_tree_status_with_head().map(|res| res.status)
    }

    /// Reads working-tree file status AND live `HEAD` branch/OID/ahead/behind in ONE single
    /// `git status --porcelain=v2 --branch -z -uall` invocation (cutting Stage refresh latency
    /// nearly in half compared to running status + symbolic-ref + rev-parse separately).
    pub fn working_tree_status_with_head(&self) -> Result<WorkingTreeAndHead> {
        self.status_v2_with_untracked("-uall")
    }

    fn status_v2_with_untracked(&self, untracked: &str) -> Result<WorkingTreeAndHead> {
        // Pass `--no-ahead-behind` so repositories tens of thousands of commits ahead of
        // upstream avoid an expensive commit-graph walk (~191ms -> ~49ms); full refreshes
        // read ahead/behind from `list_refs()` once instead of computing it twice.
        let bytes = self.file_command(&[
            "--no-optional-locks",
            "status",
            "--porcelain=v2",
            "--branch",
            "--no-ahead-behind",
            "-z",
            untracked,
        ])?;
        let out = std::str::from_utf8(&bytes)
            .map_err(|_| HedgehogError::Parse("Git status contains a non-UTF-8 path".into()))?;
        let mut res = WorkingTreeAndHead::default();
        let mut fields = out.split_terminator('\0');
        while let Some(line) = fields.next() {
            if let Some(oid) = line.strip_prefix("# branch.oid ") {
                let trimmed = oid.trim();
                if !trimmed.is_empty() && trimmed != "(initial)" {
                    res.head_oid = Some(trimmed.to_owned());
                }
                continue;
            }
            if let Some(head) = line.strip_prefix("# branch.head ") {
                let trimmed = head.trim();
                if !trimmed.is_empty() && trimmed != "(detached)" {
                    res.head_branch = Some(trimmed.to_owned());
                }
                continue;
            }
            if let Some(ab) = line.strip_prefix("# branch.ab ") {
                let mut parts = ab.split_whitespace();
                if let Some(a) = parts.next().and_then(|s| s.strip_prefix('+')) {
                    res.ahead = a.parse().unwrap_or(0);
                }
                if let Some(b) = parts.next().and_then(|s| s.strip_prefix('-')) {
                    res.behind = b.parse().unwrap_or(0);
                }
                continue;
            }
            if line.starts_with("# ") || line.starts_with("! ") {
                continue;
            }
            if let Some(path) = line.strip_prefix("? ") {
                res.status.unstaged.push(FileChange {
                    path: path.to_owned(),
                    old_path: None,
                    kind: FileChangeKind::Untracked,
                    staged: false,
                });
                continue;
            }
            if line.starts_with("u ") {
                let mut parts = line.splitn(11, ' ');
                let Some(path) = parts.nth(10) else {
                    return Err(HedgehogError::Parse("Invalid Git unmerged status entry".into()));
                };
                res.status.conflicted.push(FileChange {
                    path: path.to_owned(),
                    old_path: None,
                    kind: FileChangeKind::Unmerged,
                    staged: false,
                });
                continue;
            }
            if line.starts_with("1 ") {
                let mut parts = line.splitn(9, ' ');
                let _ = parts.next();
                let Some(xy) = parts.next() else {
                    return Err(HedgehogError::Parse("Invalid Git ordinary status entry".into()));
                };
                let Some(path) = parts.nth(6) else {
                    return Err(HedgehogError::Parse("Invalid Git ordinary status path".into()));
                };
                let xy_bytes = xy.as_bytes();
                if xy_bytes.len() != 2 {
                    return Err(HedgehogError::Parse("Invalid Git status XY code".into()));
                }
                let (x, y) = (xy_bytes[0] as char, xy_bytes[1] as char);
                if x != '.' {
                    res.status.staged.push(FileChange {
                        path: path.to_owned(),
                        old_path: None,
                        kind: char_to_change_kind(x),
                        staged: true,
                    });
                }
                if y != '.' {
                    res.status.unstaged.push(FileChange {
                        path: path.to_owned(),
                        old_path: None,
                        kind: char_to_change_kind(y),
                        staged: false,
                    });
                }
                continue;
            }
            if line.starts_with("2 ") {
                let mut parts = line.splitn(10, ' ');
                let _ = parts.next();
                let Some(xy) = parts.next() else {
                    return Err(HedgehogError::Parse("Invalid Git rename status entry".into()));
                };
                let Some(path) = parts.nth(7) else {
                    return Err(HedgehogError::Parse("Invalid Git rename status path".into()));
                };
                let orig_path = fields
                    .next()
                    .ok_or_else(|| HedgehogError::Parse("Missing rename source".into()))?
                    .to_owned();
                let xy_bytes = xy.as_bytes();
                if xy_bytes.len() != 2 {
                    return Err(HedgehogError::Parse("Invalid Git rename XY code".into()));
                }
                let (x, y) = (xy_bytes[0] as char, xy_bytes[1] as char);
                if x != '.' {
                    res.status.staged.push(FileChange {
                        path: path.to_owned(),
                        old_path: Some(orig_path.clone()),
                        kind: char_to_change_kind(x),
                        staged: true,
                    });
                }
                if y != '.' {
                    res.status.unstaged.push(FileChange {
                        path: path.to_owned(),
                        old_path: if matches!(y, 'R' | 'C') {
                            Some(orig_path)
                        } else {
                            None
                        },
                        kind: char_to_change_kind(y),
                        staged: false,
                    });
                }
                continue;
            }
            return Err(HedgehogError::Parse("Invalid Git status entry".into()));
        }

        Ok(res)
    }

    // --- Staging & Diff ---

    pub fn stage_file(&self, path: &str) -> Result<()> {
        let conflicted = self.conflicted_paths()?;
        if !conflicted.is_empty() {
            let case_insensitive = self.is_case_insensitive_fs();
            let idx = ConflictPathIndex::new(conflicted.iter().map(String::as_str), case_insensitive);
            // Staging the exact conflicted file path marks it resolved, which must remain allowed;
            // staging a strict ancestor or descendant (e.g. file `dir` while `dir/sub.txt` is
            // unmerged, or `item/child.txt` while `item` is unmerged) would silently wipe the
            // unmerged conflict stages (1/2/3) from `.git/index` and must be refused!
            if idx.collides_strict_ancestor_or_descendant(path) {
                return Err(HedgehogError::InvalidOperation(format!(
                    "Cannot stage '{path}' because a parent or child path has unresolved merge conflicts. Resolve the conflicting path first."
                )));
            }
        }
        let abs = self.repo_path.join(path);
        let is_missing_or_dir = match std::fs::symlink_metadata(&abs) {
            Ok(m) => m.is_dir(),
            Err(_) => true,
        };
        if is_missing_or_dir {
            // If a tracked regular file/symlink was deleted and replaced by a directory with the
            // same name, `git add -- <path>` would recursively add files inside that directory.
            // Check exact index entry metadata (`-z` avoids C-quoting):
            // - Submodule gitlink (mode 160000): stage pointer update via `git add -- <path>`.
            // - Tracked non-submodule entry: remove strictly that index entry via `update-index`.
            // - Already absent from index (e.g., repeated Stage clicks): no-op; NEVER fall through
            //   to `git add -- <dir>` on a directory!
            let ls = self
                .file_command(&[
                    "-c",
                    "core.quotePath=false",
                    "ls-files",
                    "--stage",
                    "-z",
                    "--",
                    path,
                ])
                .unwrap_or_default();
            let mut is_tracked_entry = false;
            let mut is_submodule = false;
            for entry in ls.split(|&b| b == 0).filter(|e| !e.is_empty()) {
                let s = String::from_utf8_lossy(entry);
                if let Some((meta, entry_path)) = s.split_once('\t')
                    && entry_path == path
                {
                    is_tracked_entry = true;
                    if meta.starts_with("160000 ") {
                        is_submodule = true;
                    }
                }
            }
            if is_submodule {
                self.file_command(&["add", "--", path])?;
                return Ok(());
            }
            if is_tracked_entry {
                self.file_command(&["update-index", "--force-remove", "--", path])?;
            }
            return Ok(());
        }
        self.file_command(&["add", "--", path])?;
        Ok(())
    }

    pub(crate) fn conflicted_paths(&self) -> Result<Vec<String>> {
        let raw = self.file_command(&["ls-files", "--unmerged", "-z"])?;
        let text = String::from_utf8_lossy(&raw);
        let mut seen = std::collections::HashSet::new();
        let mut paths = Vec::new();
        for entry in text.split('\0').filter(|e| !e.is_empty()) {
            if let Some((_, path)) = entry.split_once('\t')
                && !path.is_empty()
                && seen.insert(path.to_string())
            {
                paths.push(path.to_string());
            }
        }
        Ok(paths)
    }

    /// Runs a file-scoped Git command (`add -A`, `reset`, etc.) on an explicit list of literal
    /// paths (never `.` or `:(exclude)` magic, which has version-dependent edge cases such as
    /// Git 2.56 staging unmerged paths). Automatically switches to `--pathspec-from-file=-
    /// --pathspec-file-nul` when the path list is large so Windows command-line limits are never hit.
    fn run_file_command_for_paths(&self, base_args: &[&str], paths: &[String]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let approx_bytes: usize = paths.iter().map(|s| s.len() + 3).sum();
        if approx_bytes <= 16_000 {
            let mut args: Vec<&str> = Vec::with_capacity(base_args.len() + 1 + paths.len());
            args.extend_from_slice(base_args);
            args.push("--");
            args.extend(paths.iter().map(String::as_str));
            self.file_command(&args)?;
        } else {
            let mut payload = Vec::with_capacity(approx_bytes);
            for p in paths {
                payload.extend_from_slice(p.as_bytes());
                payload.push(0);
            }
            let mut args: Vec<&str> = Vec::with_capacity(base_args.len() + 3);
            args.push("--literal-pathspecs");
            args.extend_from_slice(base_args);
            args.push("--pathspec-from-file=-");
            args.push("--pathspec-file-nul");
            self.run_git_with_stdin_bytes(&args, &payload)?;
        }
        Ok(())
    }

    pub fn stage_all(&self) -> Result<()> {
        let conflicted = self.conflicted_paths()?;
        if conflicted.is_empty() {
            self.run_git(&["add", "-A"])?;
            return Ok(());
        }
        // When unresolved conflicts exist, stage strictly the explicit non-conflicted unstaged
        // paths instead of `git add -A -- . :(exclude)...` so no Git version (including Git 2.56+)
        // can ever stage unmerged files with raw `<<<<<<<` markers intact.
        // Also skip any path that has a file/directory ancestor-or-descendant collision with an
        // unmerged path (e.g. untracked file `dir` when `dir/sub.txt` is unmerged, or `item/child`
        // when `item` is unmerged), because `git add` on a colliding file silently wipes all
        // unmerged stages (1/2/3) of the conflicting entry from `.git/index`.
        let status = self.working_tree_status()?;
        let case_insensitive = self.is_case_insensitive_fs();
        let conflict_index = ConflictPathIndex::new(
            conflicted
                .iter()
                .map(String::as_str)
                .chain(status.conflicted.iter().map(|c| c.path.as_str())),
            case_insensitive,
        );
        let mut seen = std::collections::HashSet::with_capacity(status.unstaged.len());
        let mut to_stage = Vec::with_capacity(status.unstaged.len());
        let mut deleted_replaced_by_dir: Vec<String> = Vec::new();
        for entry in &status.unstaged {
            let p = entry.path.as_str();
            if conflict_index.collides_any(p) {
                continue;
            }
            // Guard against a deleted tracked file replaced by a directory on disk:
            // collect all such paths and classify/remove them in batched Git calls instead of
            // spawning per-file `stage_file` processes.
            let is_dir_on_disk = self
                .repo_path
                .join(p)
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir());
            if entry.kind == FileChangeKind::Deleted && is_dir_on_disk {
                if seen.insert(p) {
                    deleted_replaced_by_dir.push(entry.path.clone());
                }
                continue;
            }
            if seen.insert(p) {
                to_stage.push(entry.path.clone());
            }
        }
        if !deleted_replaced_by_dir.is_empty() {
            let mut tracked_modes: HashMap<String, bool> =
                HashMap::with_capacity(deleted_replaced_by_dir.len());
            // Query index stages in bounded chunks (1 call for <= ~200 paths; never hits Windows 32 KiB limit).
            let mut chunk_start = 0;
            while chunk_start < deleted_replaced_by_dir.len() {
                let mut chunk_end = chunk_start;
                let mut chunk_bytes = 0usize;
                while chunk_end < deleted_replaced_by_dir.len() {
                    let add_len = deleted_replaced_by_dir[chunk_end].len() + 3;
                    if chunk_end > chunk_start
                        && (chunk_bytes + add_len > 16_000 || chunk_end - chunk_start >= 256)
                    {
                        break;
                    }
                    chunk_bytes += add_len;
                    chunk_end += 1;
                }
                let slice = &deleted_replaced_by_dir[chunk_start..chunk_end];
                let mut args = Vec::with_capacity(6 + slice.len());
                args.extend(["-c", "core.quotePath=false", "ls-files", "--stage", "-z", "--"]);
                args.extend(slice.iter().map(String::as_str));
                let ls = self.file_command(&args)?;
                for entry in ls.split(|&b| b == 0).filter(|e| !e.is_empty()) {
                    let s = String::from_utf8_lossy(entry);
                    if let Some((meta, entry_path)) = s.split_once('\t') {
                        let is_submodule = meta.starts_with("160000 ");
                        tracked_modes
                            .entry(entry_path.to_string())
                            .and_modify(|sub| *sub |= is_submodule)
                            .or_insert(is_submodule);
                    }
                }
                chunk_start = chunk_end;
            }
            let mut remove_from_index: Vec<String> = Vec::new();
            for p in deleted_replaced_by_dir {
                match tracked_modes.get(&p).copied() {
                    Some(true) => to_stage.push(p),
                    Some(false) => remove_from_index.push(p),
                    None => {}
                }
            }
            if !remove_from_index.is_empty() {
                let approx: usize = remove_from_index.iter().map(|s| s.len() + 1).sum();
                let mut payload = Vec::with_capacity(approx);
                for p in &remove_from_index {
                    payload.extend_from_slice(p.as_bytes());
                    payload.push(0);
                }
                self.run_git_with_stdin_bytes(
                    &["update-index", "--force-remove", "-z", "--stdin"],
                    &payload,
                )?;
            }
        }
        self.run_file_command_for_paths(&["add", "-A"], &to_stage)
    }

    /// Returns the original path if `path` is currently the destination of a staged rename
    /// (`R`) in the index relative to `HEAD`, using a single index-only diff (never stats worktree).
    fn staged_rename_source(&self, path: &str) -> Option<String> {
        let raw = self
            .file_command(&[
                "-c",
                "core.quotePath=false",
                "diff",
                "--cached",
                "--name-status",
                "-M",
                "-z",
                "HEAD",
            ])
            .ok()?;
        let mut parts = raw.split(|&b| b == 0);
        while let Some(status_bytes) = parts.next() {
            if status_bytes.is_empty() {
                continue;
            }
            let status = String::from_utf8_lossy(status_bytes);
            if status.starts_with('R') {
                let old_p = parts.next().map(|b| String::from_utf8_lossy(b).into_owned());
                let new_p = parts.next().map(|b| String::from_utf8_lossy(b).into_owned());
                if new_p.as_deref() == Some(path) {
                    return old_p;
                }
            } else if status.starts_with('C') {
                let _ = parts.next();
                let _ = parts.next();
            } else {
                let _ = parts.next();
            }
        }
        None
    }

    pub fn unstage_file(&self, path: &str) -> Result<()> {
        // Reset both sides of a staged rename using an index-only diff (never stats the working tree).
        // Copies leave the source intact.
        let source = self.staged_rename_source(path);
        let conflicted = self.conflicted_paths()?;
        if !conflicted.is_empty() {
            let case_insensitive = self.is_case_insensitive_fs();
            let idx = ConflictPathIndex::new(conflicted.iter().map(String::as_str), case_insensitive);
            // `git reset -- <dir>` recursively resets all entries under `<dir>/`, wiping unmerged
            // conflict stages (1/2/3). Refuse unstaging any path (or rename source) that equals,
            // is an ancestor of, or is a descendant of an unresolved conflict.
            if idx.collides_any(path) || source.as_deref().is_some_and(|src| idx.collides_any(src)) {
                return Err(HedgehogError::InvalidOperation(format!(
                    "Cannot unstage '{path}' because it or a nested/parent path has unresolved merge conflicts. Resolve the conflicting path first."
                )));
            }
        }
        let mut args = vec!["reset", "--", path];
        if let Some(ref src) = source {
            args.push(src.as_str());
        }
        self.file_command(&args)?;
        Ok(())
    }

    pub fn unstage_all(&self) -> Result<()> {
        let conflicted = self.conflicted_paths()?;
        if conflicted.is_empty() {
            // Omitting HEAD works on unborn branches too.
            self.file_command(&["reset", "--", "."])?;
            return Ok(());
        }
        // Preserve unresolved conflict stages (1/2/3) in `.git/index` by resetting strictly the
        // explicit non-conflicted staged paths (also skipping any file/directory ancestor or
        // descendant of an unmerged path using O((M + C) * depth) prefix-set matching).
        // Use `-uno` because unstaging only inspects staged & unmerged entries, never untracked files.
        let status = self.status_v2_with_untracked("-uno")?.status;
        let case_insensitive = self.is_case_insensitive_fs();
        let conflict_index = ConflictPathIndex::new(
            conflicted
                .iter()
                .map(String::as_str)
                .chain(status.conflicted.iter().map(|c| c.path.as_str())),
            case_insensitive,
        );
        let mut seen = std::collections::HashSet::with_capacity(status.staged.len());
        let mut to_unstage = Vec::with_capacity(status.staged.len());
        for entry in &status.staged {
            if !conflict_index.collides_any(entry.path.as_str()) && seen.insert(entry.path.as_str()) {
                to_unstage.push(entry.path.clone());
            }
            if let Some(ref old_p) = entry.old_path
                && !conflict_index.collides_any(old_p.as_str())
                && seen.insert(old_p.as_str())
            {
                to_unstage.push(old_p.clone());
            }
        }
        self.run_file_command_for_paths(&["reset"], &to_unstage)
    }

    fn check_discard_target(&self, path: &str, is_untracked: bool) -> Result<()> {
        // When restoring a tracked file (e.g. a deleted `dir/sub.txt`), `git checkout -- dir/sub.txt`
        // silently unlinks any untracked/ignored regular file or symlink at an ancestor path (`dir`)
        // in order to recreate the parent directory. Refuse before touching disk.
        if !is_untracked {
            let mut prefix = String::new();
            let parts: Vec<&str> = path.split('/').collect();
            for part in &parts[..parts.len().saturating_sub(1)] {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                if let Ok(meta) = self.repo_path.join(&prefix).symlink_metadata()
                    && !meta.is_dir()
                {
                    return Err(HedgehogError::InvalidOperation(format!(
                        "Cannot discard '{path}' because parent path '{prefix}' exists as a file or symlink on disk and would be deleted. Move or back it up first."
                    )));
                }
            }
        }
        let mut args = vec!["ls-files", "-z"];
        if is_untracked {
            args.extend(["--others", "--exclude-standard"]);
        }
        args.extend(["--", path]);
        let is_dir_on_disk = self
            .repo_path
            .join(path)
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir());
        if is_dir_on_disk || self.file_command(&args)? != format!("{path}\0").as_bytes() {
            return Err(HedgehogError::InvalidOperation(format!(
                "File status changed or path is not a single file: {path}"
            )));
        }
        Ok(())
    }

    fn recovery_root(&self) -> Result<PathBuf> {
        let root = self.git_dir.join("hedgehog-trash");
        if !root.try_exists()? {
            std::fs::create_dir(&root)?;
        }
        if !root.symlink_metadata()?.is_dir() {
            return Err(HedgehogError::InvalidOperation(
                "Invalid recovery directory".into(),
            ));
        }
        Ok(root)
    }

    /// Generates a bounded binary-safe unified diff of an unstaged tracked file
    /// with canonical `a/`/`b/` prefixes and explicit `-U3` context so Undo (`DiscardPatch`)
    /// works regardless of user diff config (including `diff.context=0`, `diff.srcPrefix`,
    /// `diff.dstPrefix`, `diff.noprefix`, `diff.mnemonicPrefix`, `diff.relative`, and
    /// `diff.suppressBlankEmpty`) without buffering arbitrarily large binary files in RAM.
    pub fn discard_patch(&self, path: &str) -> Result<String> {
        let bytes = self.run_git_bytes_limited(
            &[
                "-c",
                "diff.noprefix=false",
                "-c",
                "diff.mnemonicPrefix=false",
                "-c",
                "diff.srcPrefix=a/",
                "-c",
                "diff.dstPrefix=b/",
                "-c",
                "diff.relative=false",
                "-c",
                "diff.suppressBlankEmpty=false",
                "diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "-U3",
                "--binary",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--",
                path,
            ],
            MAX_PREVIEW_BYTES,
            "Undo patch exceeds 16 MiB limit.",
        )?;
        String::from_utf8(bytes).map_err(|_| {
            HedgehogError::InvalidOperation("Cannot capture undo patch for non-UTF-8 diff".into())
        })
    }

    // Hash the exact working bytes without writing them to the Git object store.
    fn untracked_blob(&self, path: &str) -> Result<String> {
        Ok(self
            .run_git(&["hash-object", "--no-filters", "--", path])?
            .trim()
            .to_owned())
    }

    /// Keep discarded untracked files outside the index, even on unborn branches.
    /// Each operation gets a private directory. An unsupported move fails closed.
    pub fn discard_file(&self, path: &str, is_untracked: bool) -> Result<Option<(String, String)>> {
        self.check_discard_target(path, is_untracked)?;
        if !is_untracked {
            self.file_command(&["checkout", "--", path])?;
            return Ok(None);
        }
        let source = self.working_file_path(path)?;
        let blob = self.untracked_blob(path)?;
        let id = uuid::Uuid::new_v4().to_string();
        let dir = self.recovery_root()?.join(&id);
        std::fs::create_dir(&dir)?;
        let backup = dir.join(path);
        if let Some(parent) = backup.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(source, backup) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e.into());
        }
        Ok(Some((id, blob)))
    }

    pub(crate) fn replay_untracked(&self, path: &str, id: &str, blob: &str, redo: bool) -> Result<()> {
        let id = uuid::Uuid::parse_str(id)
            .map_err(|_| HedgehogError::InvalidOperation("Invalid recovery ID".into()))?;
        let root = self.recovery_root()?;
        let saved = format!("{id}/{path}");
        let (from, to) = if redo {
            self.check_discard_target(path, true)?;
            let file = self.working_file_path(path)?;
            if self.untracked_blob(path)? != blob {
                return Err(HedgehogError::InvalidOperation(
                    "Restored file has been edited".into(),
                ));
            }
            (file, root.join(&saved))
        } else {
            if !self.file_command(&["ls-files", "-z", "--", path])?.is_empty() {
                return Err(HedgehogError::InvalidOperation("File is now tracked".into()));
            }
            (
                checked_working_file_path(&root, &saved)?,
                self.repo_path.join(path),
            )
        };
        let dest_root = if redo { &root } else { &self.repo_path };
        let rel_dest = if redo { saved.as_str() } else { path };
        ensure_safe_destination_parent(dest_root, rel_dest)?;
        let parent = to
            .parent()
            .ok_or_else(|| HedgehogError::InvalidOperation("Missing directory".into()))?;
        let canon_dest = dest_root.canonicalize()?;
        let canon_parent = parent.canonicalize()?;
        let Ok(canon_rel) = canon_parent.strip_prefix(&canon_dest) else {
            return Err(HedgehogError::InvalidOperation(
                "Invalid recovery destination".into(),
            ));
        };
        for comp in canon_rel.components() {
            if let std::path::Component::Normal(name) = comp
                && is_git_dir_component(name)
            {
                return Err(HedgehogError::InvalidOperation(
                    "Invalid recovery destination".into(),
                ));
            }
        }
        // Prefer atomic hard_link (refuses existing destinations including dangling symlinks);
        // fall back to exclusive-create copy on filesystems/mounts that forbid hard links (FAT32/SMB/EXDEV).
        match std::fs::hard_link(&from, &to) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e.into()),
            Err(_) => {
                let mut src = std::fs::File::open(&from)?;
                let mut dst = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&to)?;
                if let Err(copy_err) = std::io::copy(&mut src, &mut dst).and_then(|_| dst.sync_all()) {
                    drop(dst);
                    let _ = std::fs::remove_file(&to);
                    return Err(copy_err.into());
                }
                if let Ok(meta) = std::fs::metadata(&from) {
                    let _ = dst.set_permissions(meta.permissions());
                }
            }
        }
        if let Err(e) = std::fs::remove_file(&from) {
            // Windows rejects remove_file on read-only files; temporarily clear readonly to finish move.
            #[cfg(target_os = "windows")]
            #[allow(clippy::permissions_set_readonly_false)]
            if e.kind() == std::io::ErrorKind::PermissionDenied
                && let Ok(meta) = std::fs::metadata(&from)
            {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    if std::fs::set_permissions(&from, perms).is_ok() && std::fs::remove_file(&from).is_ok() {
                        if let Ok(mut to_perms) = std::fs::metadata(&to).map(|m| m.permissions()) {
                            to_perms.set_readonly(true);
                            let _ = std::fs::set_permissions(&to, to_perms);
                        }
                        if !redo {
                            cleanup_empty_parents(from.parent(), &root);
                        }
                        return Ok(());
                    }
                }
            }
            #[cfg(target_os = "windows")]
            #[allow(clippy::permissions_set_readonly_false)]
            if let Ok(mut to_perms) = std::fs::metadata(&to).map(|m| m.permissions())
                && to_perms.readonly()
            {
                to_perms.set_readonly(false);
                let _ = std::fs::set_permissions(&to, to_perms);
            }
            let _ = std::fs::remove_file(&to);
            return Err(e.into());
        }
        if !redo {
            cleanup_empty_parents(from.parent(), &root);
        }
        Ok(())
    }

    /// Returns the diff of a single working tree file (staged or unstaged).
    pub fn file_diff(&self, path: &str, staged: bool, is_untracked: bool) -> Result<FileDiff> {
        self.file_diff_with_old_path(path, None, staged, is_untracked)
    }

    /// Loads the unified diff for a working-tree or staged file.
    /// Passing `old_path` from `WorkingTreeStatus` avoids extra rename-detection Git processes
    /// on staged renames; when `old_path` is omitted, normal modified/deleted staged files still
    /// run only a single `git diff --cached` subprocess (querying renames only for newly added paths).
    pub fn file_diff_with_old_path(
        &self,
        path: &str,
        old_path: Option<&str>,
        staged: bool,
        is_untracked: bool,
    ) -> Result<FileDiff> {
        if is_untracked {
            let bytes = read_preview(std::fs::File::open(self.working_file_path(path)?)?)?;
            let content = std::str::from_utf8(&bytes).ok().filter(|s| !s.contains('\0'));
            let mut lines: Vec<_> = content
                .unwrap_or_default()
                .split_terminator('\n')
                .enumerate()
                .map(|(i, l)| crate::models::DiffLine {
                    kind: crate::models::DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(i + 1),
                    content: l.to_string(),
                    no_newline: false,
                })
                .collect();
            if let Some(last) = lines.last_mut() {
                last.no_newline = !bytes.ends_with(b"\n");
            }
            let additions = lines.len();
            let hunks = if content.is_some() && additions > 0 {
                vec![crate::models::DiffHunk {
                    index: 0,
                    header: format!("@@ -0,0 +1,{additions} @@"),
                    old_start: 0,
                    old_count: 0,
                    new_start: 1,
                    new_count: additions,
                    lines,
                }]
            } else {
                Vec::new()
            };
            return Ok(FileDiff {
                path: path.to_string(),
                old_path: None,
                header_lines: vec![
                    format!("diff --git a/{path} b/{path}"),
                    "new file mode 100644".to_string(),
                    "--- /dev/null".to_string(),
                    format!("+++ b/{path}"),
                ],
                is_binary: content.is_none(),
                hunks,
                additions,
                deletions: 0,
            });
        }

        let run_diff = |rename_src: Option<&str>| -> Result<FileDiff> {
            let mut args = vec![
                "-c",
                "diff.noprefix=false",
                "-c",
                "diff.mnemonicPrefix=false",
                "-c",
                "diff.srcPrefix=a/",
                "-c",
                "diff.dstPrefix=b/",
                "-c",
                "diff.relative=false",
                "-c",
                "diff.suppressBlankEmpty=false",
                "-c",
                "diff.renames=true",
                "diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "-U3",
            ];
            if staged {
                args.push("--cached");
                if rename_src.is_some() {
                    args.push("-M");
                }
            }
            args.push("--");
            if let Some(src) = rename_src {
                args.push(src);
            }
            args.push(path);
            let bytes = self.preview_command(&args)?;
            // A lossy conversion could stage replacement characters into an
            // otherwise valid patch. Treat non-UTF-8 as binary instead.
            let raw = std::str::from_utf8(&bytes).ok().filter(|s| !s.contains('\0'));
            let mut parsed = raw.map(parse_unified_diff).unwrap_or_default();
            let mut diff = if let Some(src) = rename_src {
                parsed
                    .iter()
                    .position(|d| d.path == path && d.old_path.as_deref() == Some(src))
                    .or_else(|| parsed.iter().position(|d| d.path == path))
                    .map(|idx| parsed.swap_remove(idx))
                    .unwrap_or(FileDiff {
                        path: path.to_owned(),
                        old_path: Some(src.to_owned()),
                        header_lines: Vec::new(),
                        is_binary: raw.is_none(),
                        hunks: Vec::new(),
                        additions: 0,
                        deletions: 0,
                    })
            } else {
                if parsed.len() > 1 {
                    return Err(HedgehogError::InvalidOperation(format!(
                        "Expected one file: {path}"
                    )));
                }
                parsed.pop().unwrap_or(FileDiff {
                    path: String::new(),
                    old_path: None,
                    header_lines: Vec::new(),
                    is_binary: raw.is_none(),
                    hunks: Vec::new(),
                    additions: 0,
                    deletions: 0,
                })
            };
            // The machine-readable status path is authoritative, even if Git
            // quoted the patch header or appended a tab to a path with spaces.
            diff.path = path.to_owned();
            Ok(diff)
        };

        if staged && let Some(src) = old_path {
            return run_diff(Some(src));
        }

        let diff = run_diff(None)?;
        if staged
            && old_path.is_none()
            && diff
                .header_lines
                .iter()
                .any(|h| h == "--- /dev/null" || h.starts_with("new file mode "))
            && let Some(src) = self.staged_rename_source(path)
        {
            return run_diff(Some(&src));
        }
        Ok(diff)
    }

    pub fn stage_hunk(&self, file: &FileDiff, hunk_index: usize) -> Result<()> {
        let patch = build_hunk_patch(file, hunk_index)?;
        self.run_git_with_stdin(
            &[
                "-c",
                "apply.ignoreWhitespace=no",
                "apply",
                "-p1",
                "--cached",
                "--unidiff-zero",
                "--whitespace=nowarn",
            ],
            &patch,
        )?;
        Ok(())
    }

    pub fn unstage_hunk(&self, file: &FileDiff, hunk_index: usize) -> Result<()> {
        if file.header_lines.iter().any(|h| h == "--- /dev/null")
            && self.staged_rename_source(&file.path).is_some()
        {
            return Err(HedgehogError::InvalidOperation(
                "Cannot unstage a stale new-file hunk for a renamed file; reload the diff or unstage the whole file."
                    .into(),
            ));
        }
        let patch = build_hunk_patch_for_unstage(file, hunk_index)?;
        self.run_git_with_stdin(
            &[
                "-c",
                "apply.ignoreWhitespace=no",
                "apply",
                "-p1",
                "--cached",
                "-R",
                "--unidiff-zero",
                "--whitespace=nowarn",
            ],
            &patch,
        )?;
        Ok(())
    }

    pub fn discard_hunk(&self, file: &FileDiff, hunk_index: usize) -> Result<()> {
        let expected_hunk = file
            .hunks
            .get(hunk_index)
            .ok_or_else(|| HedgehogError::InvalidOperation(format!("Hunk {hunk_index} out of range")))?;
        // Re-verify the live unstaged diff right before reverting so external edits that shifted
        // line numbers or duplicated context can never cause `git apply -R` to revert a different
        // region of the file.
        let live = self.file_diff(&file.path, false, false)?;
        let live_hunk = live.hunks.get(hunk_index);
        if live.is_binary || live_hunk != Some(expected_hunk) {
            return Err(HedgehogError::InvalidOperation(format!(
                "Cannot discard hunk because '{}' changed on disk since this diff was loaded. Refresh and try again.",
                file.path
            )));
        }
        let patch = build_hunk_patch(&live, hunk_index)?;
        let has_context = expected_hunk
            .lines
            .iter()
            .any(|l| l.kind == crate::models::DiffLineKind::Context);
        let mut args = vec![
            "-c",
            "apply.ignoreWhitespace=no",
            "apply",
            "-p1",
            "-R",
            "--whitespace=nowarn",
        ];
        if !has_context {
            args.push("--unidiff-zero");
        }
        self.run_git_with_stdin(&args, &patch)?;
        Ok(())
    }

    pub fn stage_lines(&self, file: &FileDiff, hunk_index: usize, line_indices: &[usize]) -> Result<()> {
        let patch = build_line_patch(file, hunk_index, line_indices, false)?;
        self.run_git_with_stdin(
            &[
                "-c",
                "apply.ignoreWhitespace=no",
                "apply",
                "-p1",
                "--cached",
                "--unidiff-zero",
                "--whitespace=nowarn",
            ],
            &patch,
        )?;
        Ok(())
    }

    pub fn unstage_lines(&self, file: &FileDiff, hunk_index: usize, line_indices: &[usize]) -> Result<()> {
        if file.header_lines.iter().any(|h| h == "--- /dev/null")
            && self.staged_rename_source(&file.path).is_some()
        {
            return Err(HedgehogError::InvalidOperation(
                "Cannot unstage lines from a stale new-file diff for a renamed file; reload the diff or unstage the whole file."
                    .into(),
            ));
        }
        let patch = build_line_patch(file, hunk_index, line_indices, true)?;
        self.run_git_with_stdin(
            &[
                "-c",
                "apply.ignoreWhitespace=no",
                "apply",
                "-p1",
                "--cached",
                "-R",
                "--unidiff-zero",
                "--whitespace=nowarn",
            ],
            &patch,
        )?;
        Ok(())
    }

    /// Loads diff files for a specific commit (lazy-loaded only when selected).
    /// Includes `-m --first-parent` so merge commits show their real changes against the mainline parent.
    pub fn commit_diff(&self, oid: &str) -> Result<Vec<FileDiff>> {
        validate_non_flag(oid, "commit OID")?;
        let raw = self.preview_command(&[
            "-c",
            "core.quotePath=false",
            "-c",
            "diff.noprefix=false",
            "-c",
            "diff.mnemonicPrefix=false",
            "-c",
            "diff.srcPrefix=a/",
            "-c",
            "diff.dstPrefix=b/",
            "-c",
            "diff.relative=false",
            "-c",
            "diff.suppressBlankEmpty=false",
            "show",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-m",
            "--first-parent",
            "--format=",
            "--no-ext-diff",
            "--no-textconv",
            "--no-show-signature",
            "--no-color",
            "-U3",
            oid,
            "--",
        ])?;
        Ok(parse_unified_diff(&String::from_utf8_lossy(&raw)))
    }

    /// Loads diff files for a specific stash entry (for sidebar Stash preview).
    pub fn stash_diff(&self, index: usize) -> Result<Vec<FileDiff>> {
        let oid = self.resolve_stash_oid(index)?;
        self.stash_diff_by_oid(&oid)
    }

    fn stash_diff_by_oid(&self, stash_oid: &str) -> Result<Vec<FileDiff>> {
        let raw = self.preview_command(&[
            "-c",
            "core.quotePath=false",
            "-c",
            "diff.noprefix=false",
            "-c",
            "diff.mnemonicPrefix=false",
            "-c",
            "diff.srcPrefix=a/",
            "-c",
            "diff.dstPrefix=b/",
            "-c",
            "diff.relative=false",
            "-c",
            "diff.suppressBlankEmpty=false",
            "stash",
            "show",
            "-p",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--include-untracked",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "-U3",
            stash_oid,
        ])?;
        Ok(parse_unified_diff(&String::from_utf8_lossy(&raw)))
    }

    /// Loads diff files for a stash entry only if `stash@{index}` still points to `expected_oid`,
    /// reading the verified immutable commit OID so concurrent stash pushes from other worktrees
    /// can never substitute a different stash.
    pub fn stash_diff_checked(&self, index: usize, expected_oid: &str) -> Result<Vec<FileDiff>> {
        let oid = self.verify_stash_oid(index, expected_oid)?;
        self.stash_diff_by_oid(&oid)
    }

    /// Creates a bounded, encoding-preserving patch of current working-tree changes for Saved Patches.
    /// - Streams Git output with a strict 4 MiB ceiling (kills Git immediately on overflow).
    /// - Preserves pure UTF-8 diffs as readable text and encodes non-UTF-8/NUL diffs losslessly in
    ///   `HEDGEHOG-RAW-PATCH-BASE64-V1` so CP949/EUC-KR/Shift-JIS/Latin-1 files never get corrupted.
    pub fn export_wip_patch(&self) -> Result<String> {
        const LIMIT_MSG: &str =
            "Patch exceeds the 4 MiB limit for Saved Patches. Commit or split large changes first.";
        let base_args = [
            "-c",
            "diff.noprefix=false",
            "-c",
            "diff.mnemonicPrefix=false",
            "-c",
            "diff.srcPrefix=a/",
            "-c",
            "diff.dstPrefix=b/",
            "-c",
            "diff.relative=false",
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--binary",
        ];
        let has_head = self
            .run_git(&["rev-parse", "--verify", "--quiet", "HEAD"])
            .is_ok();
        let raw = if has_head {
            let mut head_args = base_args.to_vec();
            head_args.push("HEAD");
            self.run_git_bytes_limited(&head_args, MAX_CLOUD_PATCH_BYTES, LIMIT_MSG)?
        } else {
            // Before the first commit (unborn HEAD), diff the working tree of all indexed files
            // against the repository's empty tree (works for both SHA-1 and SHA-256 repos) so
            // staging multiple files and re-editing one never drops the other staged files.
            let empty_tree = self
                .run_git_with_stdin_bytes(&["hash-object", "-t", "tree", "--stdin"], b"")?
                .trim()
                .to_string();
            let mut root_args = base_args.to_vec();
            root_args.push(&empty_tree);
            self.run_git_bytes_limited(&root_args, MAX_CLOUD_PATCH_BYTES, LIMIT_MSG)?
        };
        if raw.iter().all(u8::is_ascii_whitespace) {
            return Ok(String::new());
        }
        if !raw.contains(&0)
            && let Ok(text) = String::from_utf8(raw.clone())
        {
            return Ok(text);
        }
        Ok(format!("{RAW_PATCH_BASE64_HEADER}{}", encode_base64(&raw)))
    }

    pub fn apply_patch(&self, patch_content: &str) -> Result<()> {
        let apply_args = [
            "-c",
            "apply.ignoreWhitespace=no",
            "apply",
            "-p1",
            "--3way",
            "--whitespace=nowarn",
        ];
        if let Some(encoded) = patch_content.strip_prefix(RAW_PATCH_BASE64_HEADER) {
            let raw = decode_base64(encoded)?;
            self.run_git_with_stdin_bytes(&apply_args, &raw)?;
        } else {
            self.run_git_with_stdin_bytes(&apply_args, patch_content.as_bytes())?;
        }
        Ok(())
    }

    /// Applies `patch_content` only if the live checked-out branch and `HEAD` commit OID still
    /// match what was active when the user initiated the apply action (prevents applying a
    /// downloaded patch onto a different branch after a mid-download checkout).
    pub fn apply_patch_for_head(
        &self,
        patch_content: &str,
        expected_branch: Option<&str>,
        expected_head_oid: Option<&str>,
    ) -> Result<()> {
        let (live_branch, live_oid) = self.head_snapshot();
        if live_branch.as_deref() != expected_branch || live_oid.as_deref() != expected_head_oid {
            return Err(HedgehogError::InvalidOperation(
                "The checked-out branch or HEAD commit changed before the patch could be applied. Switch back or apply again on the current branch."
                    .into(),
            ));
        }
        self.apply_patch(patch_content)
    }

    // --- Commits, Branches, Tags, Remotes ---

    pub fn commit(&self, message: &str, amend: bool, sign: bool) -> Result<String> {
        // `--cleanup=verbatim` prevents user `commit.cleanup=strip` from stripping `#`-prefixed lines.
        // Force `i18n.commitEncoding=UTF-8` and pass the UTF-8 message via `-F -` stdin so repos
        // configured with legacy encodings (e.g. `i18n.commitEncoding=cp949`) never mislabel raw
        // UTF-8 bytes as CP949 and corrupt non-ASCII subjects/bodies on commit or Amend.
        let mut args = vec![
            "-c",
            "i18n.commitEncoding=UTF-8",
            "commit",
            "--cleanup=verbatim",
            "-F",
            "-",
        ];
        if amend {
            args.push("--amend");
        }
        if sign {
            args.push("-S");
        } else {
            args.push("--no-gpg-sign");
        }
        self.run_git_with_stdin(&args, message)
    }

    /// Commits staged changes, and when amending verifies that live `HEAD` branch and commit OID
    /// still match the commit active when Amend was toggled ON (prevents amending the wrong commit
    /// after switching branches or receiving external commits).
    pub fn commit_with_amend_guard(
        &self,
        message: &str,
        amend_expected_head: Option<(Option<&str>, &str)>,
        sign: bool,
    ) -> Result<String> {
        if let Some((expected_branch, expected_oid)) = amend_expected_head {
            let live_oid = self
                .run_git(&["rev-parse", "--verify", "--quiet", "HEAD"])
                .map_err(|_| HedgehogError::InvalidOperation("No HEAD commit to amend.".into()))?
                .trim()
                .to_string();
            let live_branch = self.current_branch_name()?;
            if live_oid != expected_oid.trim() || live_branch.as_deref() != expected_branch {
                return Err(HedgehogError::InvalidOperation(
                    "HEAD changed since Amend was enabled. Re-enable Amend to edit the new HEAD commit."
                        .into(),
                ));
            }
            return self.commit(message, true, sign);
        }
        self.commit(message, false, sign)
    }

    pub fn checkout(&self, target: &str) -> Result<()> {
        validate_non_flag(target, "checkout target")?;
        // When checking out a local branch by short name, use `git switch --no-guess` so a
        // same-named tag (`refs/tags/<target>`) or working file can never hijack or detach HEAD.
        if !target.starts_with("refs/") {
            let local_ref = format!("refs/heads/{target}");
            if self
                .run_git(&["show-ref", "--verify", "--quiet", &local_ref])
                .is_ok()
            {
                self.check_ignored_file_conflicts(&local_ref)?;
                self.run_git(&["switch", "--no-guess", "--", target])?;
                return Ok(());
            }
        }
        let target_resolves = self
            .run_git(&[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{target}^{{commit}}"),
            ])
            .is_ok();
        if target_resolves {
            self.check_ignored_file_conflicts(target)?;
            // Without `--no-guess` and `--`, Git may DWIM-create a remote branch or restore a file.
            self.run_git(&["checkout", "--no-guess", target, "--"])?;
            return Ok(());
        }
        // Short remote branch DWIM (e.g. `checkout("feature-env")` when only `origin/feature-env`
        // exists): resolve the exact remote-tracking ref that Git would guess and guard ignored
        // local files BEFORE letting `git checkout` run.
        if !target.starts_with("refs/")
            && let Some(dwim_ref) = self.resolve_dwim_remote_branch(target)
        {
            self.check_ignored_file_conflicts(&dwim_ref)?;
            self.run_git(&["checkout", target, "--"])?;
            return Ok(());
        }
        self.run_git(&["checkout", "--no-guess", target, "--"])?;
        Ok(())
    }

    fn resolve_dwim_remote_branch(&self, short_name: &str) -> Option<String> {
        if let Ok(default_remote) = self.run_git(&["config", "--get", "checkout.defaultRemote"]) {
            let remote = default_remote.trim();
            if !remote.is_empty() {
                let candidate = format!("refs/remotes/{remote}/{short_name}");
                if self
                    .run_git(&["show-ref", "--verify", "--quiet", &candidate])
                    .is_ok()
                {
                    return Some(candidate);
                }
            }
        }
        let pattern = format!("refs/remotes/*/{short_name}");
        let matches: Vec<String> = self
            .run_git(&["for-each-ref", "--format=%(refname)", "--", &pattern])
            .ok()?
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.ends_with("/HEAD"))
            .map(str::to_string)
            .collect();
        if matches.len() == 1 {
            matches.into_iter().next()
        } else {
            None
        }
    }

    pub fn create_branch(&self, name: &str, start_point: Option<&str>, checkout: bool) -> Result<()> {
        validate_non_flag(name, "branch name")?;
        if let Some(sp) = start_point {
            validate_non_flag(sp, "start point")?;
        }
        if checkout {
            if let Some(sp) = start_point {
                self.check_ignored_file_conflicts(sp)?;
                self.run_git(&["checkout", "-b", name, sp, "--"])?;
            } else {
                self.run_git(&["checkout", "-b", name])?;
            }
        } else if let Some(sp) = start_point {
            self.run_git(&["branch", "--", name, sp])?;
        } else {
            self.run_git(&["branch", "--", name])?;
        }
        Ok(())
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        self.delete_branch_with_metadata(name, force).map(|_| ())
    }

    /// Resolves the live branch tip OID immediately before deletion so Undo always restores
    /// the exact commit that was deleted (even if the branch advanced after the UI snapshot).
    pub fn delete_branch_returning_oid(&self, name: &str, force: bool) -> Result<String> {
        self.delete_branch_with_metadata(name, force).map(|info| info.oid)
    }

    /// Deletes a local branch and returns both its live tip OID and all local `branch.<name>.*`
    /// configuration entries (upstream remote, merge target, pushRemote, rebase, description)
    /// so Undo can restore the branch completely.
    pub fn delete_branch_with_metadata(&self, name: &str, force: bool) -> Result<DeletedBranchInfo> {
        validate_non_flag(name, "branch name")?;
        let live_oid = self
            .run_git(&["show-ref", "--verify", "--hash", &format!("refs/heads/{name}")])?
            .trim()
            .to_string();
        let config_entries = self.read_local_branch_config(name);
        let flag = if force { "-D" } else { "-d" };
        self.run_git(&["branch", flag, "--", name])?;
        Ok(DeletedBranchInfo {
            oid: live_oid,
            config_entries,
        })
    }

    fn read_local_branch_config(&self, branch_name: &str) -> Vec<(String, String)> {
        let escaped = escape_git_config_regex(branch_name);
        // Anchor the variable segment (`[^.]+$`) AND filter exact case-sensitive prefix in Rust
        // so deleting `feature` NEVER captures dotted sibling branches like `feature.2` or `Feature`.
        let pattern = format!("^branch\\.{escaped}\\.[^.]+$");
        let mut cmd = base_command(&self.git_binary);
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["config", "--local", "--null", "--get-regexp", &pattern]);
        let Ok(output) = cmd.output() else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        let Ok(raw) = std::str::from_utf8(&output.stdout) else {
            return Vec::new();
        };
        let exact_prefix = format!("branch.{branch_name}.");
        let mut entries = Vec::new();
        for record in raw.split('\0').filter(|s| !s.is_empty()) {
            if let Some((key, val)) = record.split_once('\n')
                && let Some(var_name) = key.strip_prefix(&exact_prefix)
                && !var_name.is_empty()
                && !var_name.contains('.')
            {
                entries.push((key.to_owned(), val.to_owned()));
            }
        }
        entries
    }

    /// Restores previously captured local `branch.<name>.*` configuration entries (used by Undo),
    /// strictly scoped to `branch_name` so sibling branches (e.g. `feature.2`) are never modified.
    pub fn restore_branch_config(&self, branch_name: &str, entries: &[(String, String)]) -> Result<()> {
        let exact_prefix = format!("branch.{branch_name}.");
        for (key, value) in entries {
            let Some(var_name) = key.strip_prefix(&exact_prefix) else {
                continue;
            };
            if var_name.is_empty() || var_name.contains('.') || key.contains(['\0', '\r', '\n']) {
                continue;
            }
            self.run_git(&["config", "--local", "--add", "--", key, value])?;
        }
        Ok(())
    }

    pub fn rename_branch(&self, old_name: &str, new_name: &str) -> Result<()> {
        validate_non_flag(old_name, "branch name")?;
        validate_non_flag(new_name, "new branch name")?;
        self.run_git(&["branch", "-m", "--", old_name, new_name])?;
        Ok(())
    }

    pub fn create_tag(&self, name: &str, target_oid: &str, message: Option<&str>) -> Result<()> {
        validate_non_flag(name, "tag name")?;
        validate_non_flag(target_oid, "target commit")?;
        if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
            self.run_git(&["tag", "-a", "-m", msg, "--", name, target_oid])?;
        } else {
            self.run_git(&["tag", "--", name, target_oid])?;
        }
        Ok(())
    }

    pub fn delete_tag(&self, name: &str) -> Result<()> {
        validate_non_flag(name, "tag name")?;
        self.run_git(&["tag", "-d", "--", name])?;
        Ok(())
    }

    pub fn merge(&self, branch: &str, no_ff: bool) -> Result<String> {
        validate_non_flag(branch, "merge branch")?;
        // Git resolves ambiguous bare names to `refs/tags/<name>` BEFORE `refs/heads/<name>`.
        // Always disambiguate to an explicit branch ref when a local/remote branch exists.
        let resolved = if branch.starts_with("refs/") {
            branch.to_string()
        } else {
            let local_ref = format!("refs/heads/{branch}");
            let remote_ref = format!("refs/remotes/{branch}");
            if self
                .run_git(&["show-ref", "--verify", "--quiet", &local_ref])
                .is_ok()
            {
                local_ref
            } else if self
                .run_git(&["show-ref", "--verify", "--quiet", &remote_ref])
                .is_ok()
            {
                remote_ref
            } else {
                branch.to_string()
            }
        };
        self.check_ignored_file_conflicts(&resolved)?;
        self.check_merge_tree_ignored_file_conflicts(None, &resolved)?;
        // Pass `--ff` explicitly when `!no_ff` so global `merge.ff=only` never breaks Merge.
        let mut args = vec!["merge", "--no-edit", "--commit", "--no-squash"];
        if no_ff {
            args.push("--no-ff");
        } else {
            args.push("--ff");
        }
        args.push(&resolved);
        self.run_git(&args)
    }

    pub fn merge_abort(&self) -> Result<()> {
        self.run_git(&["merge", "--abort"])?;
        Ok(())
    }

    pub fn merge_continue(&self) -> Result<String> {
        self.run_git_noninteractive_editor(&["merge", "--continue"])
    }

    pub fn cherry_pick(&self, oid: &str) -> Result<String> {
        validate_non_flag(oid, "commit OID")?;
        self.check_commit_delta_ignored_file_conflicts(oid, false)?;
        if let Ok(parent) = self.run_git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{oid}^1^{{commit}}"),
        ]) {
            self.check_merge_tree_ignored_file_conflicts(Some(parent.trim()), oid)?;
        }
        self.run_git(&["cherry-pick", oid])
    }

    pub fn cherry_pick_abort(&self) -> Result<()> {
        self.run_git(&["cherry-pick", "--abort"])?;
        Ok(())
    }

    pub fn cherry_pick_continue(&self) -> Result<String> {
        self.run_git_noninteractive_editor(&["cherry-pick", "--continue"])
    }

    pub fn revert_commit(&self, oid: &str) -> Result<String> {
        validate_non_flag(oid, "commit OID")?;
        // Reverting a commit that deleted a file restores that path; guard deleted paths too.
        self.check_commit_delta_ignored_file_conflicts(oid, true)?;
        if let Ok(parent) = self.run_git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{oid}^1^{{commit}}"),
        ]) {
            self.check_merge_tree_ignored_file_conflicts(Some(oid), parent.trim())?;
        }
        self.run_git(&["revert", "--no-edit", oid])
    }

    pub fn revert_abort(&self) -> Result<()> {
        self.run_git(&["revert", "--abort"])?;
        Ok(())
    }

    pub fn revert_continue(&self) -> Result<String> {
        self.run_git_noninteractive_editor(&["revert", "--continue"])
    }

    pub fn reset(&self, oid: &str, mode: ResetMode) -> Result<()> {
        validate_non_flag(oid, "reset target")?;
        self.run_git(&["reset", mode.flag(), oid, "--"])?;
        Ok(())
    }

    pub fn fetch_all(&self) -> Result<String> {
        self.run_git_network(&["fetch", "--all", "--prune", "--tags"])
    }

    pub fn pull(&self, mode: PullMode) -> Result<String> {
        let Some(branch) = self.current_branch_name()? else {
            return Err(HedgehogError::InvalidOperation(
                "You are not currently on a branch. Check out a branch before pulling.".into(),
            ));
        };
        let tracking_remote = self
            .run_git(&["config", "--get", &format!("branch.{branch}.remote")])
            .ok()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .ok_or_else(|| {
                HedgehogError::InvalidOperation(format!(
                    "There is no tracking information for branch '{branch}'. Configure an upstream branch first."
                ))
            })?;
        let merge_ref = self
            .run_git(&["config", "--get", &format!("branch.{branch}.merge")])
            .ok()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .ok_or_else(|| {
                HedgehogError::InvalidOperation(format!(
                    "Branch '{branch}' has remote '{tracking_remote}' but no upstream merge branch configured."
                ))
            })?;

        // Snapshot tracking ref & pre-fetch tip BEFORE fetching so PullMode::Rebase can honor
        // Git's `--fork-point` semantics if the remote branch was force-pushed / retracted.
        let upstream_ref_name = self
            .run_git(&[
                "rev-parse",
                "--verify",
                "--quiet",
                "--symbolic-full-name",
                "@{upstream}",
            ])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let pre_fetch_upstream_oid = upstream_ref_name
            .as_deref()
            .and_then(|u| {
                self.run_git(&["rev-parse", "--verify", "--quiet", &format!("{u}^{{commit}}")])
                    .ok()
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        // Fetch the EXACT configured upstream ref (`branch.<name>.merge`). If the remote branch
        // was deleted on the server, this fails immediately instead of fast-forwarding to a
        // stale local `refs/remotes/...` commit, while still opportunistically updating the
        // remote-tracking ref and its reflog when the branch exists.
        self.run_git_network(&["fetch", "--", &tracking_remote, &merge_ref])?;
        let target_oid = self
            .run_git(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?
            .trim()
            .to_string();

        // Use the tracking ref name for idiomatic merge messages ONLY when it points to the
        // exact commit just fetched; otherwise target `FETCH_HEAD` directly.
        let merge_target = upstream_ref_name
            .as_deref()
            .filter(|u| {
                self.run_git(&["rev-parse", "--verify", "--quiet", &format!("{u}^{{commit}}")])
                    .ok()
                    .map(|s| s.trim() == target_oid)
                    .unwrap_or(false)
            })
            .unwrap_or("FETCH_HEAD")
            .to_string();

        match mode {
            // Explicitly pass `--ff --no-squash --commit` so `merge.ff=only` and
            // `branch.<name>.mergeoptions` (`--squash` / `--no-commit`) never override Merge.
            PullMode::Merge => {
                self.check_ignored_file_conflicts(&target_oid)?;
                self.check_merge_tree_ignored_file_conflicts(None, &target_oid)?;
                self.run_git(&[
                    "merge",
                    "--ff",
                    "--no-edit",
                    "--commit",
                    "--no-squash",
                    &merge_target,
                ])
            }
            PullMode::FastForwardOnly => {
                self.check_ignored_file_conflicts(&target_oid)?;
                self.run_git(&[
                    "merge",
                    "--ff-only",
                    "--no-edit",
                    "--commit",
                    "--no-squash",
                    &merge_target,
                ])
            }
            PullMode::Rebase => {
                // Match `git pull --rebase` fork-point detection so commits retracted/rewritten
                // on the remote (including force-pushing back to an earlier ancestor of HEAD)
                // are dropped rather than treated as "Already up to date." or resurrected.
                // Only use `--onto target_oid fork_oid` when:
                //   1) `fork_oid` is NOT an ancestor of `target_oid` (remote actually rewrote/retracted it), AND
                //   2) every `merge-base --all target_oid HEAD` is an ancestor of `fork_oid`
                // so `fork_oid..HEAD` can NEVER replay commits already in `target_oid` (such as a
                // commit that was subsequently reverted on the remote).
                let fork_point = upstream_ref_name
                    .as_deref()
                    .and_then(|u| {
                        self.run_git(&["merge-base", "--fork-point", u, "HEAD"])
                            .ok()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    })
                    .or_else(|| {
                        pre_fetch_upstream_oid.filter(|old| {
                            self.run_git(&["merge-base", "--is-ancestor", old, "HEAD"])
                                .is_ok()
                        })
                    })
                    .filter(|fork_oid| {
                        if self
                            .run_git(&["merge-base", "--is-ancestor", fork_oid, &target_oid])
                            .is_ok()
                        {
                            return false;
                        }
                        let merge_bases = self
                            .run_git(&["merge-base", "--all", &target_oid, "HEAD"])
                            .unwrap_or_default();
                        merge_bases
                            .lines()
                            .map(str::trim)
                            .filter(|mb| !mb.is_empty())
                            .all(|mb| {
                                self.run_git(&["merge-base", "--is-ancestor", mb, fork_oid])
                                    .is_ok()
                            })
                    });

                if let Some(fork_oid) = fork_point {
                    self.check_rebase_onto_ignored_file_conflicts(&target_oid, Some(&fork_oid), false)?;
                    self.run_git(&[
                        "-c",
                        "rebase.autoStash=false",
                        "-c",
                        "rebase.rebaseMerges=false",
                        "-c",
                        "rebase.autoSquash=false",
                        "-c",
                        "rebase.updateRefs=false",
                        "-c",
                        "rebase.backend=merge",
                        "rebase",
                        "--onto",
                        &target_oid,
                        &fork_oid,
                    ])
                } else {
                    // Only short-circuit as up-to-date when no retracted fork-point exists AND
                    // `target_oid` is already an ancestor of `HEAD`.
                    if self.is_ancestor_checked(&target_oid, "HEAD")? {
                        return Ok("Already up to date.".into());
                    }
                    self.check_rebase_onto_ignored_file_conflicts(&target_oid, None, true)?;
                    self.run_git(&[
                        "-c",
                        "rebase.autoStash=false",
                        "-c",
                        "rebase.rebaseMerges=false",
                        "-c",
                        "rebase.autoSquash=false",
                        "-c",
                        "rebase.updateRefs=false",
                        "-c",
                        "rebase.backend=merge",
                        "rebase",
                        &target_oid,
                    ])
                }
            }
        }
    }

    fn is_case_insensitive_fs(&self) -> bool {
        // Windows filesystems (NTFS/FAT) are case-insensitive regardless of whether a repository
        // manually overrides `core.ignorecase=false`; avoiding an extra `git config` spawn also
        // cuts Stage/Unstage latency.
        if cfg!(target_os = "windows") {
            return true;
        }
        self.run_git(&["config", "--type=bool", "--get", "core.ignorecase"])
            .ok()
            .map(|s| s.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    }

    /// Runs `git merge-base --is-ancestor <ancestor> <descendant>`, returning `Ok(true)` on
    /// exit 0, `Ok(false)` on exit 1 with empty stderr, and failing closed (`Err`) on real Git
    /// or I/O errors so rebase guards are never silently bypassed on query failure.
    fn is_ancestor_checked(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        let mut cmd = base_command(self.git_binary());
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["merge-base", "--is-ancestor", ancestor, descendant]);
        let output = cmd.output()?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) if output.stderr.is_empty() => Ok(false),
            _ => Err(HedgehogError::GitCommandFailed {
                command: format!("git merge-base --is-ancestor {ancestor} {descendant}"),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }),
        }
    }

    /// Runs `git merge-base <a_rev> <b_rev>`, returning `Ok(Some(oid))` on exit 0, `Ok(None)` on
    /// exit 1 with empty stderr (unrelated histories), and failing closed (`Err`) on real errors.
    fn merge_base_checked(&self, a_rev: &str, b_rev: &str) -> Result<Option<String>> {
        let mut cmd = base_command(self.git_binary());
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["merge-base", a_rev, b_rev]);
        let output = cmd.output()?;
        match output.status.code() {
            Some(0) => {
                let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
                Ok((!s.is_empty()).then_some(s))
            }
            Some(1) if output.stderr.is_empty() => Ok(None),
            _ => Err(HedgehogError::GitCommandFailed {
                command: format!("git merge-base {a_rev} {b_rev}"),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }),
        }
    }

    /// Checks whether `HEAD` points to an existing commit, distinguishing unborn repositories
    /// (`Ok(None)`) from real Git execution or repository errors (`Err`).
    fn resolve_head_oid_checked(&self) -> Result<Option<String>> {
        let mut cmd = base_command(self.git_binary());
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["rev-parse", "--verify", "HEAD^{commit}"]);
        let output = cmd.output()?;
        if output.status.success() {
            let oid = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Ok((!oid.is_empty()).then_some(oid));
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.contains("Needed a single revision") {
            return Ok(None);
        }
        Err(HedgehogError::GitCommandFailed {
            command: "git rev-parse --verify HEAD^{commit}".into(),
            stderr,
        })
    }

    /// Checks whether switching `HEAD` to `target_rev` would silently overwrite any untracked
    /// (ignored OR unignored) local file or an untracked file inside a colliding directory.
    /// Compares colliding disk paths against a single `git ls-files --cached -z` index load
    /// (case-insensitively when `core.ignorecase` is true), making it both ~25x faster on
    /// large diffs and immune to case-mismatch bypasses (`SECRET.env` vs `secret.env`) or
    /// branch-specific `.gitignore` changes.
    pub(crate) fn check_ignored_file_conflicts(&self, target_rev: &str) -> Result<()> {
        // Resolve `target_rev` to an unambiguous commit OID first, matching `git checkout`'s
        // branch-over-tag precedence for unqualified names; if it is not a valid commit ref
        // (e.g. a deleted branch), let Git itself return the standard ref-not-found error.
        let resolved_oid = if !target_rev.starts_with("refs/") {
            self.run_git(&[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("refs/heads/{target_rev}^{{commit}}"),
            ])
            .ok()
        } else {
            None
        }
        .or_else(|| {
            self.run_git(&[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{target_rev}^{{commit}}"),
            ])
            .ok()
        });
        let Some(target_oid_raw) = resolved_oid else {
            return Ok(());
        };
        let target_oid = target_oid_raw.trim();
        let has_head = self
            .run_git(&["rev-parse", "--verify", "--quiet", "HEAD"])
            .is_ok();
        let raw_paths = if has_head {
            self.run_git(&[
                "-c",
                "diff.ignoreSubmodules=none",
                "-c",
                "diff.relative=false",
                "diff",
                "--name-only",
                "--diff-filter=ACMRT",
                "-z",
                "HEAD",
                target_oid,
                "--",
            ])?
        } else {
            self.run_git(&["ls-tree", "-r", "--name-only", "-z", target_oid, "--"])?
        };
        self.check_untracked_conflicts_for_paths(raw_paths.split('\0').filter(|p| !p.is_empty()))
    }

    /// Creates an isolated temporary `GIT_OBJECT_DIRECTORY` layered over `self.git_common_dir/objects`
    /// so in-memory simulations (`merge-tree`, `write-tree`, `commit-tree`) never write loose objects
    /// into the real repository.
    fn make_temp_obj_dir(&self) -> Result<(TempObjDir, String)> {
        let sim_dir = std::env::temp_dir().join(format!("hh_sim_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&sim_dir)?;
        let real_objects = self.git_common_dir.join("objects");
        let alt_sep = if cfg!(target_os = "windows") { ';' } else { ':' };
        let alt_objects_str = real_objects.to_string_lossy();
        let alt_env_val = if alt_objects_str.contains(alt_sep) {
            format!("\"{alt_objects_str}\"")
        } else {
            alt_objects_str.into_owned()
        };
        Ok((TempObjDir(sim_dir), alt_env_val))
    }

    /// Writes the current index into an ephemeral tree + commit inside `sim_dir` using a
    /// **copied** `GIT_INDEX_FILE` so real `.git/index` is never modified and never receives a
    /// dangling cache-tree OID pointing into the deleted temporary object directory.
    fn write_index_commit_in_temp_obj_dir(
        &self,
        sim_dir: &Path,
        alt_env_val: &str,
    ) -> Result<(String, String)> {
        let rel = self.run_git(&["rev-parse", "--git-path", "index"])?;
        let p = PathBuf::from(rel.trim());
        let live_index = if p.is_absolute() {
            p
        } else {
            self.repo_path.join(p)
        };
        let sim_index = sim_dir.join("index");
        if live_index.is_file() {
            std::fs::copy(&live_index, &sim_index)?;
        }
        let mut wt_cmd = base_command(self.git_binary());
        wt_cmd
            .current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OBJECT_DIRECTORY", sim_dir)
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", alt_env_val)
            .env("GIT_INDEX_FILE", &sim_index)
            .arg("write-tree");
        let idx_tree = exec_checked(wt_cmd, "git write-tree")?.trim().to_string();
        let head_oid = self.resolve_head_oid_checked()?;
        let mut ct_cmd = base_command(self.git_binary());
        ct_cmd
            .current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OBJECT_DIRECTORY", sim_dir)
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", alt_env_val)
            .args([
                "-c",
                "commit.gpgSign=false",
                "-c",
                "i18n.commitEncoding=UTF-8",
                "-c",
                "user.name=GitHedgehog",
                "-c",
                "user.email=sim@local",
                "commit-tree",
                &idx_tree,
            ]);
        if let Some(ref h) = head_oid {
            ct_cmd.args(["-p", h]);
        }
        ct_cmd.args(["-m", "sim-index"]);
        let idx_commit = exec_checked(ct_cmd, "git commit-tree")?.trim().to_string();
        Ok((idx_tree, idx_commit))
    }

    /// Reads the repository's effective merge rename settings in one single `git config --null`
    /// call, matching Git `merge-ort`'s exact rules:
    /// - `diff.renames=false` NEVER disables rename detection in merges/rebases/stashes.
    /// - `merge.renameLimit` overrides `diff.renameLimit` (including unit suffixes `k`/`m`/`g`,
    ///   hex/octal, and `<= 0` meaning unlimited `0`), defaulting to `7000`.
    /// - Valueless `[merge] directoryRenames` means `true`; `conflict` keeps directory renames
    ///   enabled; only explicit `false`/`no`/`off`/`0`/empty-string disables it.
    /// - Fails closed on real `git config` errors (exit code > 1 or non-empty stderr).
    fn effective_merge_rename_config(&self) -> Result<MergeRenameConfig> {
        let mut merge_limit: Option<u32> = None;
        let mut diff_limit: Option<u32> = None;
        let mut dir_renames_enabled = true;

        let mut cmd = base_command(self.git_binary());
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "config",
                "--null",
                "--get-regexp",
                "^(merge|diff)\\.(renamelimit|directoryrenames)$",
            ]);
        let output = cmd.output()?;
        match output.status.code() {
            Some(0) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                for record in stdout.split('\0').filter(|r| !r.is_empty()) {
                    let (key, val_opt) = match record.split_once('\n') {
                        Some((k, v)) => (k, Some(v.trim())),
                        None => (record, None),
                    };
                    match key.to_ascii_lowercase().as_str() {
                        "merge.renamelimit" => {
                            if let Some(v) = val_opt {
                                if let Some(n) = parse_git_config_int(v) {
                                    merge_limit =
                                        Some(if n <= 0 { 0 } else { n.min(u32::MAX as i64) as u32 });
                                } else {
                                    merge_limit = Some(0);
                                }
                            }
                        }
                        "diff.renamelimit" => {
                            if let Some(v) = val_opt {
                                if let Some(n) = parse_git_config_int(v) {
                                    diff_limit = Some(if n <= 0 { 0 } else { n.min(u32::MAX as i64) as u32 });
                                } else {
                                    diff_limit = Some(0);
                                }
                            }
                        }
                        "merge.directoryrenames" => {
                            dir_renames_enabled = match val_opt {
                                None => true,
                                Some(v) => !matches!(
                                    v.to_ascii_lowercase().as_str(),
                                    "false" | "no" | "off" | "0" | ""
                                ),
                            };
                        }
                        _ => {}
                    }
                }
            }
            // Exit code 1 with empty stderr means no matching config keys are set (use Git defaults).
            Some(1) if output.stderr.is_empty() => {}
            _ => {
                return Err(HedgehogError::GitCommandFailed {
                    command: "git config --null --get-regexp ^(merge|diff)\\.(renamelimit|directoryrenames)$"
                        .into(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
        }

        Ok(MergeRenameConfig {
            dir_renames_enabled,
            rename_limit: merge_limit.or(diff_limit).unwrap_or(7000),
        })
    }

    /// Resolves any number of Git commit revisions (abbreviated SHAs, full OIDs, refs) in ONE
    /// single `git cat-file --batch-check` call via stdin — zero per-commit subprocesses and
    /// immune to Windows 32 KiB command-line length limits even for thousands of commits.
    /// Fails closed on `git cat-file` errors so rebase safety guards are never bypassed.
    pub(crate) fn resolve_commit_oids_batch(&self, revs: &[&str]) -> Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        if revs.is_empty() {
            return Ok(out);
        }
        let mut payload = String::with_capacity(revs.len() * 24);
        for rev in revs {
            payload.push_str(rev);
            payload.push_str("^{commit}\n");
        }
        let raw = self.run_git_with_stdin_bytes(
            &["cat-file", "--batch-check=%(objecttype) %(objectname)"],
            payload.as_bytes(),
        )?;
        for (rev, line) in revs.iter().zip(raw.lines()) {
            if let Some(oid) = line.strip_prefix("commit ") {
                let oid = oid.trim();
                if (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                    out.insert((*rev).to_string(), oid.to_string());
                }
            }
        }
        Ok(out)
    }

    /// Guards `git rebase --abort` against overwriting ignored/untracked local files (including
    /// files created while paused during an interactive rebase `Edit` stop OR overwritten by
    /// `rebase-merge/autostash` / `rebase-apply/autostash` restored at abort completion).
    pub(crate) fn check_rebase_abort_ignored_file_conflicts(
        &self,
        orig_head: &str,
        autostash_oid: Option<&str>,
    ) -> Result<()> {
        let trimmed = orig_head.trim();
        if !trimmed.is_empty() {
            let resolved_orig = self
                .run_git(&[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{trimmed}^{{commit}}"),
                ])?
                .trim()
                .to_string();
            self.check_ignored_file_conflicts(&resolved_orig)?;
            let idx_diff = self.run_git(&[
                "-c",
                "diff.ignoreSubmodules=none",
                "-c",
                "diff.relative=false",
                "diff",
                "--cached",
                "-R",
                "--name-only",
                "--diff-filter=ACMRT",
                "-z",
                &resolved_orig,
                "--",
            ])?;
            self.check_untracked_conflicts_for_paths(idx_diff.split('\0').filter(|p| !p.is_empty()))?;
        }
        if let Some(stash_oid) = autostash_oid.map(str::trim).filter(|s| !s.is_empty()) {
            self.check_stash_ignored_file_conflicts(stash_oid)?;
            if !trimmed.is_empty() {
                self.check_autostash_against_target(stash_oid, trimmed, None)?;
            }
        }
        Ok(())
    }

    /// Guards applying a rebase `autostash` commit onto a target commit (`final_commit` at end of
    /// rebase continue/skip, or `orig_head` on abort), catching both direct file overwrites and
    /// directory-rename relocations between `autostash^1` and `target_commit`.
    fn check_autostash_against_target(
        &self,
        stash_oid: &str,
        target_commit: &str,
        sim_env: Option<(&Path, &str)>,
    ) -> Result<()> {
        let base_ref = format!("{stash_oid}^1");
        let mut candidates: std::collections::HashSet<String> = std::collections::HashSet::new();

        let direct = self.run_git(&[
            "-c",
            "diff.ignoreSubmodules=none",
            "-c",
            "diff.relative=false",
            "diff",
            "--name-only",
            "--diff-filter=ACMRT",
            "-z",
            &base_ref,
            stash_oid,
            "--",
        ])?;
        candidates.extend(direct.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
        let untracked_parent = format!("{stash_oid}^3");
        if self
            .run_git(&["rev-parse", "--verify", "--quiet", &untracked_parent])
            .is_ok()
        {
            let untracked = self.run_git(&["ls-tree", "-r", "--name-only", "-z", &untracked_parent, "--"])?;
            candidates.extend(
                untracked
                    .split('\0')
                    .filter(|p| !p.is_empty())
                    .map(str::to_string),
            );
        }

        #[cfg(test)]
        let skip_merge_tree = self.force_legacy_merge_guard;
        #[cfg(not(test))]
        let skip_merge_tree = false;

        if !skip_merge_tree {
            let owned_sim;
            let (sim_dir, alt_env_val) = if let Some((d, a)) = sim_env {
                (d, a)
            } else {
                owned_sim = self.make_temp_obj_dir()?;
                (owned_sim.0.0.as_path(), owned_sim.1.as_str())
            };
            let mut mt_cmd = base_command(self.git_binary());
            mt_cmd
                .current_dir(&self.repo_path)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_OBJECT_DIRECTORY", sim_dir)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", alt_env_val)
                .args([
                    "merge-tree",
                    "--write-tree",
                    "--no-messages",
                    &format!("--merge-base={base_ref}"),
                    target_commit,
                    stash_oid,
                ]);
            let output = mt_cmd.output()?;
            let code = output.status.code().unwrap_or(2);
            if code <= 1 {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let Some(merged_tree) = stdout.lines().next().map(str::trim) else {
                    return Err(HedgehogError::Parse(
                        "Unexpected empty output from git merge-tree --write-tree".into(),
                    ));
                };
                if !(merged_tree.len() == 40 || merged_tree.len() == 64)
                    || !merged_tree.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(HedgehogError::Parse(format!(
                        "Invalid tree OID from git merge-tree --write-tree: {merged_tree}"
                    )));
                }
                let mut dt_cmd = base_command(self.git_binary());
                dt_cmd
                    .current_dir(&self.repo_path)
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env("GIT_OBJECT_DIRECTORY", sim_dir)
                    .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", alt_env_val)
                    .args([
                        "-c",
                        "diff.ignoreSubmodules=none",
                        "-c",
                        "diff.relative=false",
                        "diff-tree",
                        "-r",
                        "--no-commit-id",
                        "--name-only",
                        "--diff-filter=ACMRT",
                        "-z",
                        target_commit,
                        merged_tree,
                        "--",
                    ]);
                let delta = exec_checked(dt_cmd, "git diff-tree")?;
                candidates.extend(delta.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
                return self.check_untracked_conflicts_for_paths(candidates.iter().map(String::as_str));
            } else if !is_merge_tree_unsupported(&output) {
                return Err(HedgehogError::GitCommandFailed {
                    command: "git merge-tree --write-tree".into(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
        }

        // Legacy fallback when `merge-tree --write-tree` is unavailable on Git < 2.38.
        let rename_cfg = self.effective_merge_rename_config()?;
        if rename_cfg.dir_renames_enabled && sim_env.is_none() {
            let stash_ns_raw = self.run_git_with_rename_config(
                &rename_cfg,
                &["diff", "--name-status", "-M", "-z", &base_ref, stash_oid, "--"],
            )?;
            let stash_parsed = parse_name_status_z(&stash_ns_raw);
            let target_ns_raw = self.run_git_with_rename_config(
                &rename_cfg,
                &[
                    "diff",
                    "--name-status",
                    "-M",
                    "-z",
                    &base_ref,
                    target_commit,
                    "--",
                ],
            )?;
            let target_parsed = parse_name_status_z(&target_ns_raw);
            let target_dir_renames =
                self.resolve_dir_renames(&target_parsed.dir_move_counts, DestTreeSpec::Rev(target_commit))?;
            let stash_dir_renames =
                self.resolve_dir_renames(&stash_parsed.dir_move_counts, DestTreeSpec::Rev(stash_oid))?;
            project_paths_through_dir_renames(
                &stash_parsed.added_paths,
                &target_dir_renames,
                &mut candidates,
            );
            project_paths_through_dir_renames(
                &target_parsed.added_paths,
                &stash_dir_renames,
                &mut candidates,
            );
        }

        self.check_untracked_conflicts_for_paths(candidates.iter().map(String::as_str))
    }

    /// Guards `git rebase --continue` and `git rebase --skip` against overwriting ignored or
    /// untracked local files created while paused (including externally started rebases using
    /// `--rebase-merges` `label`/`reset`/`merge`, `--autostash`, or `--apply` queues).
    ///
    /// Performance & scalability:
    /// - Pipes commit OIDs via `--stdin` to ONE `git log --no-walk=unsorted --format=...%H%x1f%P%x00`
    ///   call (no Windows 32 KiB CLI overflow even at 800+ commits, and fetches all parent OIDs in
    ///   the same subprocess).
    /// - Reads `HEAD`, conflict status, and staged-index status in ONE `git status -uno` call.
    /// - Fast-paths out of the `merge-tree` loop completely on linear contiguous chains whenever
    ///   neither `diff(first_parent -> start_state)` nor any remaining commit has directory moves
    ///   or cross-directory delete+add pairs.
    pub(crate) fn check_rebase_resume_ignored_file_conflicts(
        &self,
        plan: &PendingRebasePlan,
        is_skip: bool,
    ) -> Result<()> {
        let mut candidates: std::collections::HashSet<String> = plan.extra_paths.iter().cloned().collect();

        // `git rebase --skip` first resets index/worktree to `HEAD`, which would restore any
        // path removed from the index during the pause.
        if is_skip {
            let idx_diff = self.run_git(&[
                "-c",
                "diff.ignoreSubmodules=none",
                "-c",
                "diff.relative=false",
                "diff",
                "--cached",
                "-R",
                "--name-only",
                "--diff-filter=ACMRT",
                "-z",
                "HEAD",
                "--",
            ])?;
            candidates.extend(idx_diff.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
        }

        let mut remaining_oids: Vec<&str> = Vec::new();
        let mut has_graph_steps = false;
        for step in &plan.steps {
            match step {
                RebaseResumeStep::ApplyCommit(oid) => remaining_oids.push(oid.as_str()),
                RebaseResumeStep::Label(_) | RebaseResumeStep::Reset(_) | RebaseResumeStep::Merge(_) => {
                    has_graph_steps = true;
                }
            }
        }

        if remaining_oids.is_empty() && !has_graph_steps {
            self.check_untracked_conflicts_for_paths(candidates.iter().map(String::as_str))?;
            if let Some(ref stash_oid) = plan.autostash_oid {
                self.check_stash_ignored_file_conflicts(stash_oid)?;
            }
            return Ok(());
        }

        let rename_cfg = self.effective_merge_rename_config()?;

        // Fetch per-commit name-status AND first-parent OIDs for ALL remaining commits in ONE
        // single `git log --stdin` call (immune to Windows 32 KiB argv limits at 800+ commits!).
        let (per_commit, first_parent_map) = if !remaining_oids.is_empty() {
            let mut stdin_buf = String::with_capacity(remaining_oids.len() * 42);
            let mut seen_stdin = std::collections::HashSet::with_capacity(remaining_oids.len());
            for &oid in &remaining_oids {
                if seen_stdin.insert(oid) {
                    stdin_buf.push_str(oid);
                    stdin_buf.push('\n');
                }
            }
            let per_commit_raw = self.run_git_with_rename_config_stdin(
                &rename_cfg,
                &[
                    "log",
                    "--no-walk=unsorted",
                    "--root",
                    "--no-show-signature",
                    "--no-notes",
                    "--encoding=UTF-8",
                    "--format=HEDGEHOG_COMMIT:%H%x1f%P%x00",
                    "--name-status",
                    "-M",
                    "-z",
                    "--stdin",
                ],
                stdin_buf.as_bytes(),
            )?;
            parse_per_commit_name_status_with_parents_z(&per_commit_raw)
        } else {
            (HashMap::new(), HashMap::new())
        };

        for &oid in &remaining_oids {
            if let Some(ns) = per_commit.get(oid) {
                candidates.extend(ns.touched_paths.iter().cloned());
            }
        }

        // For any `Reset`/`Merge` targets already resolvable to real commits in `initial_labels`
        // or direct OIDs, also add their direct `HEAD -> target` diff paths up front.
        if has_graph_steps {
            let mut direct_targets = std::collections::HashSet::new();
            for step in &plan.steps {
                match step {
                    RebaseResumeStep::Reset(t) if t != "[head]" => {
                        let resolved = plan
                            .initial_labels
                            .get(t)
                            .map(String::as_str)
                            .unwrap_or(t.as_str());
                        if (resolved.len() == 40 || resolved.len() == 64)
                            && resolved.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            direct_targets.insert(resolved);
                        }
                    }
                    RebaseResumeStep::Merge(parents) => {
                        for p in parents {
                            let resolved = plan
                                .initial_labels
                                .get(p)
                                .map(String::as_str)
                                .unwrap_or(p.as_str());
                            if (resolved.len() == 40 || resolved.len() == 64)
                                && resolved.bytes().all(|b| b.is_ascii_hexdigit())
                            {
                                direct_targets.insert(resolved);
                            }
                        }
                    }
                    _ => {}
                }
            }
            for target_oid in direct_targets {
                let diff_raw = self.run_git(&[
                    "-c",
                    "diff.ignoreSubmodules=none",
                    "-c",
                    "diff.relative=false",
                    "diff",
                    "--name-only",
                    "--diff-filter=ACMRT",
                    "-z",
                    "HEAD",
                    target_oid,
                    "--",
                ])?;
                candidates.extend(diff_raw.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
            }
        }

        self.check_untracked_conflicts_for_paths(candidates.iter().map(String::as_str))?;

        // Read HEAD OID, conflict presence, and staged index status in ONE `status -uno` call
        // instead of 3 separate `rev-parse` + `ls-files --unmerged` + `diff --cached --quiet` spawns.
        let status_head = self.status_v2_with_untracked("-uno")?;
        let Some(head_oid) = status_head.head_oid else {
            if let Some(ref stash_oid) = plan.autostash_oid {
                self.check_stash_ignored_file_conflicts(stash_oid)?;
            }
            return Ok(());
        };
        let use_index_base =
            !is_skip && status_head.status.conflicted.is_empty() && !status_head.status.staged.is_empty();

        // Fast path for linear contiguous commit chains when NO directory rename or cross-dir
        // delete+add exists in EITHER `diff(first_parent -> start_state)` OR any remaining commit.
        // Eliminates the 3*N `merge-tree` simulation loop on normal 30+ / 800+ commit rebases!
        let mut first_base_parsed: Option<(String, ParsedNameStatus)> = None;
        if !has_graph_steps && !remaining_oids.is_empty() {
            if !rename_cfg.dir_renames_enabled {
                if let Some(ref stash_oid) = plan.autostash_oid {
                    self.check_stash_ignored_file_conflicts(stash_oid)?;
                }
                return Ok(());
            }
            let first_oid = remaining_oids[0];
            let first_parent = first_parent_map.get(first_oid).cloned();
            let is_contiguous_chain = first_parent.is_some()
                && remaining_oids
                    .windows(2)
                    .all(|w| first_parent_map.get(w[1]).map(String::as_str) == Some(w[0]));

            if is_contiguous_chain && let Some(ref fp) = first_parent {
                let base_ns = if use_index_base {
                    let raw = self.run_git_with_rename_config(
                        &rename_cfg,
                        &["diff", "--cached", "--name-status", "-M", "-z", fp, "--"],
                    )?;
                    parse_name_status_z(&raw)
                } else if fp == &head_oid {
                    ParsedNameStatus::default()
                } else {
                    let raw = self.run_git_with_rename_config(
                        &rename_cfg,
                        &["diff", "--name-status", "-M", "-z", fp, "HEAD", "--"],
                    )?;
                    parse_name_status_z(&raw)
                };

                let mut any_dir_move = !base_ns.dir_move_counts.is_empty()
                    || per_commit.values().any(|ns| !ns.dir_move_counts.is_empty());
                let mut all_deleted_dirs: std::collections::HashSet<&str> =
                    base_ns.deleted_dirs.iter().map(String::as_str).collect();
                let mut all_added_dirs: std::collections::HashSet<&str> =
                    base_ns.added_dirs.iter().map(String::as_str).collect();
                for ns in per_commit.values() {
                    all_deleted_dirs.extend(ns.deleted_dirs.iter().map(String::as_str));
                    all_added_dirs.extend(ns.added_dirs.iter().map(String::as_str));
                }

                // Also check autostash dir-rename potential if an autostash exists.
                if let Some(ref stash_oid) = plan.autostash_oid {
                    let stash_base = format!("{stash_oid}^1");
                    let raw = self.run_git_with_rename_config(
                        &rename_cfg,
                        &["diff", "--name-status", "-M", "-z", &stash_base, stash_oid, "--"],
                    )?;
                    let sns = parse_name_status_z(&raw);
                    if !sns.dir_move_counts.is_empty() {
                        any_dir_move = true;
                    }
                    if (!sns.deleted_dirs.is_empty() || !sns.added_dirs.is_empty())
                        && (!base_ns.deleted_dirs.is_empty()
                            || !base_ns.added_dirs.is_empty()
                            || per_commit.values().any(|n| !n.deleted_dirs.is_empty()))
                    {
                        any_dir_move = true;
                    }
                }

                if !any_dir_move && !has_cross_dir_delete_add(&all_deleted_dirs, &all_added_dirs) {
                    if let Some(ref stash_oid) = plan.autostash_oid {
                        self.check_stash_ignored_file_conflicts(stash_oid)?;
                    }
                    return Ok(());
                }
                first_base_parsed = Some((fp.clone(), base_ns));
            }
        }

        if !has_graph_steps && !rename_cfg.dir_renames_enabled {
            if let Some(ref stash_oid) = plan.autostash_oid {
                self.check_stash_ignored_file_conflicts(stash_oid)?;
            }
            return Ok(());
        }

        #[cfg(test)]
        let skip_merge_tree = self.force_legacy_merge_guard;
        #[cfg(not(test))]
        let skip_merge_tree = false;

        // 1. Exact Git 2.38+ simulation in isolated `TempObjDir` (using copied `GIT_INDEX_FILE`
        //    when `continue` commits staged changes first). Handles `ApplyCommit`, `Label`,
        //    `Reset`, `Merge`, AND `autostash` applied onto the final simulated tree!
        //    Fails closed on real Git/object errors; falls back to Git 2.20+ projection ONLY when
        //    `git merge-tree --write-tree` is unsupported (Git < 2.38) or in legacy-guard tests.
        if !skip_merge_tree {
            let (sim_dir, alt_env_val) = self.make_temp_obj_dir()?;
            let start_commit = if use_index_base {
                self.write_index_commit_in_temp_obj_dir(&sim_dir.0, &alt_env_val)?
                    .1
            } else {
                head_oid.clone()
            };
            let mut cur_commit = start_commit.clone();
            let mut seg_start = start_commit.clone();
            let mut labels: HashMap<String, String> = plan.initial_labels.clone();
            let mut sim_touched: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut merge_tree_unsupported = false;

            let flush_segment =
                |from: &str, to: &str, out: &mut std::collections::HashSet<String>| -> Result<()> {
                    if from == to {
                        return Ok(());
                    }
                    let mut log_cmd = base_command(self.git_binary());
                    log_cmd
                        .current_dir(&self.repo_path)
                        .env("GIT_TERMINAL_PROMPT", "0")
                        .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                        .args([
                            "-c",
                            "diff.ignoreSubmodules=none",
                            "-c",
                            "diff.relative=false",
                            "log",
                            "--root",
                            "--no-show-signature",
                            "--no-notes",
                            "--encoding=UTF-8",
                            "--format=",
                            "--name-only",
                            "--diff-filter=ACMRT",
                            "-z",
                            &format!("{from}..{to}"),
                            "--",
                        ]);
                    let delta = exec_checked(log_cmd, "git log")?;
                    out.extend(delta.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
                    Ok(())
                };

            let diff_commits_in_sim =
                |from: &str, to: &str, out: &mut std::collections::HashSet<String>| -> Result<()> {
                    if from == to {
                        return Ok(());
                    }
                    let mut dt_cmd = base_command(self.git_binary());
                    dt_cmd
                        .current_dir(&self.repo_path)
                        .env("GIT_TERMINAL_PROMPT", "0")
                        .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                        .args([
                            "-c",
                            "diff.ignoreSubmodules=none",
                            "-c",
                            "diff.relative=false",
                            "diff-tree",
                            "-r",
                            "--no-commit-id",
                            "--name-only",
                            "--diff-filter=ACMRT",
                            "-z",
                            from,
                            to,
                            "--",
                        ]);
                    let delta = exec_checked(dt_cmd, "git diff-tree")?;
                    out.extend(delta.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
                    Ok(())
                };

            for step in &plan.steps {
                match step {
                    RebaseResumeStep::Label(name) => {
                        labels.insert(name.clone(), cur_commit.clone());
                    }
                    RebaseResumeStep::Reset(target) => {
                        let resolved = if target == "[head]" {
                            cur_commit.clone()
                        } else if let Some(lbl_oid) = labels.get(target) {
                            lbl_oid.clone()
                        } else {
                            target.clone()
                        };
                        if !(resolved.len() == 40 || resolved.len() == 64)
                            || !resolved.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            return Err(HedgehogError::InvalidOperation(format!(
                                "Cannot verify rebase safety: unresolved reset target '{target}' in todo."
                            )));
                        }
                        flush_segment(&seg_start, &cur_commit, &mut sim_touched)?;
                        diff_commits_in_sim(&cur_commit, &resolved, &mut sim_touched)?;
                        diff_commits_in_sim(&start_commit, &resolved, &mut sim_touched)?;
                        cur_commit = resolved.clone();
                        seg_start = resolved;
                    }
                    RebaseResumeStep::Merge(parents) => {
                        flush_segment(&seg_start, &cur_commit, &mut sim_touched)?;
                        for p in parents {
                            let resolved = labels.get(p).cloned().unwrap_or_else(|| p.clone());
                            if !(resolved.len() == 40 || resolved.len() == 64)
                                || !resolved.bytes().all(|b| b.is_ascii_hexdigit())
                            {
                                return Err(HedgehogError::InvalidOperation(format!(
                                    "Cannot verify rebase safety: unresolved merge parent '{p}' in todo."
                                )));
                            }
                            let mut cmd = base_command(self.git_binary());
                            cmd.current_dir(&self.repo_path)
                                .env("GIT_TERMINAL_PROMPT", "0")
                                .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                                .args([
                                    "merge-tree",
                                    "--write-tree",
                                    "--no-messages",
                                    &cur_commit,
                                    &resolved,
                                ]);
                            let output = cmd.output()?;
                            if output.status.code().unwrap_or(2) > 1 {
                                if is_merge_tree_unsupported(&output) {
                                    merge_tree_unsupported = true;
                                    break;
                                }
                                return Err(HedgehogError::GitCommandFailed {
                                    command: "git merge-tree --write-tree".into(),
                                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                                });
                            }
                            let stdout = String::from_utf8_lossy(&output.stdout);
                            let Some(next_tree) = stdout.lines().next().map(str::trim) else {
                                return Err(HedgehogError::Parse(
                                    "Unexpected empty output from git merge-tree --write-tree".into(),
                                ));
                            };
                            if !(next_tree.len() == 40 || next_tree.len() == 64)
                                || !next_tree.bytes().all(|b| b.is_ascii_hexdigit())
                            {
                                return Err(HedgehogError::Parse(format!(
                                    "Invalid tree OID from git merge-tree --write-tree: {next_tree}"
                                )));
                            }
                            diff_commits_in_sim(&cur_commit, next_tree, &mut sim_touched)?;
                            let mut ct_cmd = base_command(self.git_binary());
                            ct_cmd
                                .current_dir(&self.repo_path)
                                .env("GIT_TERMINAL_PROMPT", "0")
                                .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                                .args([
                                    "-c",
                                    "commit.gpgSign=false",
                                    "-c",
                                    "i18n.commitEncoding=UTF-8",
                                    "-c",
                                    "user.name=GitHedgehog",
                                    "-c",
                                    "user.email=sim@local",
                                    "commit-tree",
                                    next_tree,
                                    "-p",
                                    &cur_commit,
                                    "-p",
                                    &resolved,
                                    "-m",
                                    "sim-merge",
                                ]);
                            let next_commit = exec_checked(ct_cmd, "git commit-tree")?;
                            cur_commit = next_commit.trim().to_string();
                        }
                        if merge_tree_unsupported {
                            break;
                        }
                        seg_start = cur_commit.clone();
                    }
                    RebaseResumeStep::ApplyCommit(commit_oid) => {
                        let Some(parent_oid) = first_parent_map.get(commit_oid.as_str()) else {
                            // Root commit has no parent; its added files were already collected
                            // directly via `per_commit` above.
                            continue;
                        };
                        let mut cmd = base_command(self.git_binary());
                        cmd.current_dir(&self.repo_path)
                            .env("GIT_TERMINAL_PROMPT", "0")
                            .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                            .args([
                                "merge-tree",
                                "--write-tree",
                                "--no-messages",
                                &format!("--merge-base={parent_oid}"),
                                &cur_commit,
                                commit_oid,
                            ]);
                        let output = cmd.output()?;
                        if output.status.code().unwrap_or(2) > 1 {
                            if is_merge_tree_unsupported(&output) {
                                merge_tree_unsupported = true;
                                break;
                            }
                            return Err(HedgehogError::GitCommandFailed {
                                command: "git merge-tree --write-tree".into(),
                                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                            });
                        }
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        let Some(next_tree) = stdout.lines().next().map(str::trim) else {
                            return Err(HedgehogError::Parse(
                                "Unexpected empty output from git merge-tree --write-tree".into(),
                            ));
                        };
                        if !(next_tree.len() == 40 || next_tree.len() == 64)
                            || !next_tree.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            return Err(HedgehogError::Parse(format!(
                                "Invalid tree OID from git merge-tree --write-tree: {next_tree}"
                            )));
                        }
                        let mut ct_cmd = base_command(self.git_binary());
                        ct_cmd
                            .current_dir(&self.repo_path)
                            .env("GIT_TERMINAL_PROMPT", "0")
                            .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                            .args([
                                "-c",
                                "commit.gpgSign=false",
                                "-c",
                                "i18n.commitEncoding=UTF-8",
                                "-c",
                                "user.name=GitHedgehog",
                                "-c",
                                "user.email=sim@local",
                                "commit-tree",
                                next_tree,
                                "-p",
                                &cur_commit,
                                "-m",
                                "sim-resume",
                            ]);
                        let next_commit = exec_checked(ct_cmd, "git commit-tree")?;
                        cur_commit = next_commit.trim().to_string();
                    }
                }
            }

            if !merge_tree_unsupported {
                flush_segment(&seg_start, &cur_commit, &mut sim_touched)?;
                if !sim_touched.is_empty() {
                    self.check_untracked_conflicts_for_paths(sim_touched.iter().map(String::as_str))?;
                }
                if let Some(ref stash_oid) = plan.autostash_oid {
                    self.check_autostash_against_target(
                        stash_oid,
                        &cur_commit,
                        Some((&sim_dir.0, &alt_env_val)),
                    )?;
                }
                return Ok(());
            }
        }

        // 2. Universal Git 2.20+ fallback for resume: compose `K^1 -> start_state` (index on
        //    continue, HEAD on skip) with forward dir renames of preceding remaining todo commits,
        //    plus `Reset`/`Merge`/`autostash` checks.
        let mut base_rev_cache: HashMap<String, HashMap<String, String>> = HashMap::new();
        if let Some((fp, base_ns)) = first_base_parsed {
            let dest_spec = if use_index_base {
                DestTreeSpec::Index
            } else {
                DestTreeSpec::Rev("HEAD")
            };
            let resolved = self.resolve_dir_renames(&base_ns.dir_move_counts, dest_spec)?;
            base_rev_cache.insert(fp, resolved);
        }
        let mut fwd_cache: HashMap<&str, HashMap<String, String>> = HashMap::new();
        let mut projected = std::collections::HashSet::new();

        for (idx, &k_oid) in remaining_oids.iter().enumerate() {
            let Some(k_ns) = per_commit.get(k_oid) else {
                continue;
            };
            if k_ns.added_paths.is_empty() {
                continue;
            }
            let k_parent = first_parent_map.get(k_oid).cloned();

            let mut composed: HashMap<String, String> = if let Some(ref kp) = k_parent {
                if !base_rev_cache.contains_key(kp) {
                    let (diff_raw, dest_spec) = if use_index_base {
                        (
                            self.run_git_with_rename_config(
                                &rename_cfg,
                                &["diff", "--cached", "--name-status", "-M", "-z", kp, "--"],
                            )?,
                            DestTreeSpec::Index,
                        )
                    } else if kp == &head_oid {
                        (String::new(), DestTreeSpec::Rev("HEAD"))
                    } else {
                        (
                            self.run_git_with_rename_config(
                                &rename_cfg,
                                &["diff", "--name-status", "-M", "-z", kp, "HEAD", "--"],
                            )?,
                            DestTreeSpec::Rev("HEAD"),
                        )
                    };
                    let parsed = parse_name_status_z(&diff_raw);
                    let resolved = self.resolve_dir_renames(&parsed.dir_move_counts, dest_spec)?;
                    base_rev_cache.insert(kp.clone(), resolved);
                }
                base_rev_cache.get(kp).cloned().unwrap_or_default()
            } else {
                HashMap::new()
            };

            for &prev_oid in &remaining_oids[..idx] {
                let Some(prev_ns) = per_commit.get(prev_oid) else {
                    continue;
                };
                if prev_ns.dir_move_counts.is_empty() {
                    continue;
                }
                if !fwd_cache.contains_key(prev_oid) {
                    let resolved =
                        self.resolve_dir_renames(&prev_ns.dir_move_counts, DestTreeSpec::Rev(prev_oid))?;
                    fwd_cache.insert(prev_oid, resolved);
                }
                if let Some(step_map) = fwd_cache.get(prev_oid) {
                    compose_dir_rename_step(&mut composed, step_map);
                }
            }

            project_paths_through_dir_renames(&k_ns.added_paths, &composed, &mut projected);
        }

        // Legacy 3-way dir-rename check for `Merge` parent refs resolvable directly in the repo.
        if has_graph_steps {
            for step in &plan.steps {
                if let RebaseResumeStep::Merge(parents) = step {
                    for p in parents {
                        let resolved = plan
                            .initial_labels
                            .get(p)
                            .map(String::as_str)
                            .unwrap_or(p.as_str());
                        if (resolved.len() == 40 || resolved.len() == 64)
                            && resolved.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            self.check_3way_dir_rename_fallback(None, resolved)?;
                        }
                    }
                }
            }
        }

        if !projected.is_empty() {
            self.check_untracked_conflicts_for_paths(projected.iter().map(String::as_str))?;
        }
        if let Some(ref stash_oid) = plan.autostash_oid {
            self.check_stash_ignored_file_conflicts(stash_oid)?;
            // Also project autostash's added paths through forward dir renames of remaining commits.
            let stash_base = format!("{stash_oid}^1");
            let raw = self.run_git_with_rename_config(
                &rename_cfg,
                &["diff", "--name-status", "-M", "-z", &stash_base, stash_oid, "--"],
            )?;
            let stash_parsed = parse_name_status_z(&raw);
            if !stash_parsed.added_paths.is_empty() {
                let base_diff_args: Vec<&str> = if use_index_base {
                    vec!["diff", "--cached", "--name-status", "-M", "-z", &stash_base, "--"]
                } else {
                    vec!["diff", "--name-status", "-M", "-z", &stash_base, "HEAD", "--"]
                };
                let base_diff = self.run_git_with_rename_config(&rename_cfg, &base_diff_args)?;
                let parsed = parse_name_status_z(&base_diff);
                let dest = if use_index_base {
                    DestTreeSpec::Index
                } else {
                    DestTreeSpec::Rev("HEAD")
                };
                let mut composed = self.resolve_dir_renames(&parsed.dir_move_counts, dest)?;
                for &prev_oid in &remaining_oids {
                    if let Some(prev_ns) = per_commit.get(prev_oid)
                        && !prev_ns.dir_move_counts.is_empty()
                    {
                        if !fwd_cache.contains_key(prev_oid) {
                            let res = self
                                .resolve_dir_renames(&prev_ns.dir_move_counts, DestTreeSpec::Rev(prev_oid))?;
                            fwd_cache.insert(prev_oid, res);
                        }
                        if let Some(step_map) = fwd_cache.get(prev_oid) {
                            compose_dir_rename_step(&mut composed, step_map);
                        }
                    }
                }
                let mut stash_proj = std::collections::HashSet::new();
                project_paths_through_dir_renames(&stash_parsed.added_paths, &composed, &mut stash_proj);
                if !stash_proj.is_empty() {
                    self.check_untracked_conflicts_for_paths(stash_proj.iter().map(String::as_str))?;
                }
            }
        }
        Ok(())
    }

    /// Guards an interactive rebase plan (`onto`, `original_oids`, `items`) against overwriting
    /// or deleting untracked/ignored local files — including when folder-move commits are
    /// `Drop`ped or reordered (triggering forward OR reverse directory-rename placement during
    /// replay).
    ///
    /// Fast paths avoid unnecessary Git spawns:
    /// - Skips unchanged leading `Pick` commits (`ff_prefix_len`) that Git fast-forwards over.
    /// - Ignores `touched_paths` of `Drop`ped commits so safe rebases are never falsely blocked.
    /// - Skips `merge-tree` simulation completely when no directory rename or cross-directory
    ///   delete+add exists in the replayed tail.
    /// - Uses a single `rev-list --parents` + single end-of-chain `log` in `TempObjDir` on Git
    ///   2.38+, and exact group-composed `diff(K^1 -> effective_start)` + forward kept commits on
    ///   older Git (< 2.38) so multi-commit Drops are handled accurately.
    pub(crate) fn check_interactive_rebase_plan_ignored_file_conflicts(
        &self,
        onto_rev: &str,
        original_oids: &[String],
        items: &[crate::models::RebaseTodoItem],
    ) -> Result<()> {
        let onto_oid_raw = self.run_git(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{onto_rev}^{{commit}}"),
        ])?;
        let onto_oid = onto_oid_raw.trim();
        let head_oid_raw = self.run_git(&["rev-parse", "--verify", "HEAD^{commit}"])?;
        let head_oid = head_oid_raw.trim();

        let is_onto_ancestor = self.is_ancestor_checked(onto_oid, "HEAD")?;

        // Git `rebase -i` fast-forwards over leading unchanged `Pick` commits when `onto` is an
        // ancestor of `HEAD` without checking out `onto` or replaying those commits.
        let ff_prefix_len = if is_onto_ancestor {
            original_oids
                .iter()
                .zip(items.iter())
                .take_while(|(orig_oid, item)| {
                    item.action == crate::models::RebaseAction::Pick && item.oid == **orig_oid
                })
                .count()
        } else {
            0
        };
        let effective_start = if ff_prefix_len > 0 {
            original_oids[ff_prefix_len - 1].as_str()
        } else {
            onto_oid
        };

        let mut candidates = std::collections::HashSet::new();
        if effective_start != head_oid {
            let jump_raw = self.run_git(&[
                "-c",
                "diff.ignoreSubmodules=none",
                "-c",
                "diff.relative=false",
                "diff",
                "--name-only",
                "--diff-filter=ACMRT",
                "-z",
                "HEAD",
                effective_start,
                "--",
            ])?;
            candidates.extend(jump_raw.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
        }

        let tail_orig = &original_oids[ff_prefix_len..];
        let tail_items = &items[ff_prefix_len..];
        let kept_after_ff: Vec<&str> = tail_items
            .iter()
            .filter(|item| item.action != crate::models::RebaseAction::Drop)
            .map(|item| item.oid.as_str())
            .collect();

        // E.g. dropping only the last commit(s) of a 30-commit branch: Git simply resets HEAD to
        // `effective_start` without replaying any commit.
        if kept_after_ff.is_empty() {
            return self.check_untracked_conflicts_for_paths(candidates.iter().map(String::as_str));
        }

        let tail_has_drop = tail_items
            .iter()
            .any(|item| item.action == crate::models::RebaseAction::Drop);
        let tail_reordered = tail_orig
            .iter()
            .map(String::as_str)
            .ne(tail_items.iter().map(|item| item.oid.as_str()));

        let rename_cfg = self.effective_merge_rename_config()?;
        let range = format!("{effective_start}..HEAD");
        let per_commit_raw = self.run_git_with_rename_config(
            &rename_cfg,
            &[
                "log",
                "--root",
                "--no-show-signature",
                "--no-notes",
                "--encoding=UTF-8",
                "--format=HEDGEHOG_COMMIT:%H%x00",
                "--name-status",
                "-M",
                "-z",
                &range,
                "--",
            ],
        )?;
        let per_commit = parse_per_commit_name_status_z(&per_commit_raw);

        // Add `touched_paths` ONLY for KEPT commits in `kept_after_ff` (never `Drop`ped commits)
        // so excluded commits touching an ignored file never cause false blocks.
        for &k_oid in &kept_after_ff {
            if let Some(ns) = per_commit.get(k_oid) {
                candidates.extend(ns.touched_paths.iter().cloned());
            }
        }

        // Check `merge-base..onto` only when `onto` is not an ancestor of `HEAD`.
        let mut diverged_base_and_onto: Option<(String, ParsedNameStatus)> = None;
        if !is_onto_ancestor
            && let Some(mb) = self.merge_base_checked("HEAD", onto_oid)?
            && mb != onto_oid
        {
            let onto_raw_ns = self.run_git_with_rename_config(
                &rename_cfg,
                &["diff", "--name-status", "-M", "-z", &mb, onto_oid, "--"],
            )?;
            diverged_base_and_onto = Some((mb, parse_name_status_z(&onto_raw_ns)));
        }

        self.check_untracked_conflicts_for_paths(candidates.iter().map(String::as_str))?;

        // Directory-rename synthesis can ONLY happen if:
        //   - directory renames are enabled, AND
        //   - commits are actually replayed onto a different base (`!is_onto_ancestor`, `tail_has_drop`,
        //     or `tail_reordered`), AND
        //   - at least one explicit directory rename OR cross-directory delete+add exists in scope.
        if !rename_cfg.dir_renames_enabled || (is_onto_ancestor && !tail_has_drop && !tail_reordered) {
            return Ok(());
        }

        let mut any_dir_move = per_commit.values().any(|ns| !ns.dir_move_counts.is_empty());
        let mut all_deleted_dirs: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut all_added_dirs: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for ns in per_commit.values() {
            all_deleted_dirs.extend(ns.deleted_dirs.iter().map(String::as_str));
            all_added_dirs.extend(ns.added_dirs.iter().map(String::as_str));
        }
        if let Some((_, ref onto_ns)) = diverged_base_and_onto {
            if !onto_ns.dir_move_counts.is_empty() {
                any_dir_move = true;
            }
            all_deleted_dirs.extend(onto_ns.deleted_dirs.iter().map(String::as_str));
            all_added_dirs.extend(onto_ns.added_dirs.iter().map(String::as_str));
        }

        if !any_dir_move && !has_cross_dir_delete_add(&all_deleted_dirs, &all_added_dirs) {
            return Ok(());
        }

        // Fetch first-parent OIDs for all commits in `effective_start..HEAD` in ONE subprocess.
        let mut first_parent_map: HashMap<String, String> = HashMap::new();
        let parents_raw = self.run_git(&["rev-list", "--parents", &range])?;
        for line in parents_raw.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(oid), Some(p1)) = (parts.next(), parts.next()) {
                first_parent_map.insert(oid.to_string(), p1.to_string());
            }
        }

        #[cfg(test)]
        let skip_merge_tree = self.force_legacy_merge_guard;
        #[cfg(not(test))]
        let skip_merge_tree = false;

        // 1. Exact step-by-step in-memory simulation via `git merge-tree --write-tree` (Git 2.38+)
        //    using an isolated temporary `GIT_OBJECT_DIRECTORY` so real `.git/objects` stays
        //    100% untouched. Collects ALL touched paths across the entire simulated chain in ONE
        //    `git log` call at the end instead of N per-step `diff-tree` spawns.
        if !skip_merge_tree {
            let (sim_dir, alt_env_val) = self.make_temp_obj_dir()?;
            let mut cur_commit = effective_start.to_string();
            let mut merge_tree_unsupported = false;

            for &commit_oid in &kept_after_ff {
                let parent_oid = if let Some(p) = first_parent_map.get(commit_oid) {
                    p.clone()
                } else {
                    self.run_git(&[
                        "rev-parse",
                        "--verify",
                        "--end-of-options",
                        &format!("{commit_oid}^1^{{commit}}"),
                    ])?
                    .trim()
                    .to_string()
                };

                let mut cmd = base_command(self.git_binary());
                cmd.current_dir(&self.repo_path)
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                    .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                    .args([
                        "merge-tree",
                        "--write-tree",
                        "--no-messages",
                        &format!("--merge-base={parent_oid}"),
                        &cur_commit,
                        commit_oid,
                    ]);
                let output = cmd.output()?;
                let code = output.status.code().unwrap_or(2);
                if code > 1 {
                    if is_merge_tree_unsupported(&output) {
                        merge_tree_unsupported = true;
                        break;
                    }
                    return Err(HedgehogError::GitCommandFailed {
                        command: "git merge-tree --write-tree".into(),
                        stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                    });
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                let Some(next_tree) = stdout.lines().next().map(str::trim) else {
                    return Err(HedgehogError::Parse(
                        "Unexpected empty output from git merge-tree --write-tree".into(),
                    ));
                };
                if !(next_tree.len() == 40 || next_tree.len() == 64)
                    || !next_tree.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(HedgehogError::Parse(format!(
                        "Invalid tree OID from git merge-tree --write-tree: {next_tree}"
                    )));
                }

                // Wrap `next_tree` in an ephemeral commit inside `sim_dir` so all intermediate
                // steps form a single chain `effective_start..cur_commit`.
                let mut ct_cmd = base_command(self.git_binary());
                ct_cmd
                    .current_dir(&self.repo_path)
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                    .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                    .args([
                        "-c",
                        "commit.gpgSign=false",
                        "-c",
                        "i18n.commitEncoding=UTF-8",
                        "-c",
                        "user.name=GitHedgehog",
                        "-c",
                        "user.email=sim@local",
                        "commit-tree",
                        next_tree,
                        "-p",
                        &cur_commit,
                        "-m",
                        "sim",
                    ]);
                let next_commit = exec_checked(ct_cmd, "git commit-tree")?;
                cur_commit = next_commit.trim().to_string();
            }

            if !merge_tree_unsupported {
                if cur_commit != effective_start {
                    let mut log_cmd = base_command(self.git_binary());
                    log_cmd
                        .current_dir(&self.repo_path)
                        .env("GIT_TERMINAL_PROMPT", "0")
                        .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                        .args([
                            "-c",
                            "diff.ignoreSubmodules=none",
                            "-c",
                            "diff.relative=false",
                            "log",
                            "--root",
                            "--no-show-signature",
                            "--no-notes",
                            "--encoding=UTF-8",
                            "--format=",
                            "--name-only",
                            "--diff-filter=ACMRT",
                            "-z",
                            &format!("{effective_start}..{cur_commit}"),
                            "--",
                        ]);
                    let delta = exec_checked(log_cmd, "git log")?;
                    let sim_paths: std::collections::HashSet<&str> =
                        delta.split('\0').filter(|p| !p.is_empty()).collect();
                    if !sim_paths.is_empty() {
                        self.check_untracked_conflicts_for_paths(sim_paths.into_iter())?;
                    }
                }
                return Ok(());
            }
        }

        // 2. Universal Git 2.20+ fallback when `merge-tree --write-tree` is unsupported (e.g. Git 2.34.1):
        //    For each kept commit `K` in `kept_after_ff`, the directory transformation from `K^1` to
        //    the simulated replay base (`effective_start + kept_before_K`) is the sequential composition:
        //      kept_before_K ∘ [base..onto] ∘ diff(K^1 -> base_for_rev)
        //    Comparing `K^1` directly against `effective_start` (or `merge_base` when diverged)
        //    accurately captures multi-commit Drops (e.g. Drop C1 adding `new/extra.txt` + Drop C2
        //    moving `old -> new` + Pick C3 adding `new/secret.env`) AND split delete+add drops!
        let rev_target = diverged_base_and_onto
            .as_ref()
            .map(|(mb, _)| mb.as_str())
            .unwrap_or(effective_start);
        let onto_dir_renames = if let Some((_, ref onto_ns)) = diverged_base_and_onto {
            self.resolve_dir_renames(&onto_ns.dir_move_counts, DestTreeSpec::Rev(onto_oid))?
        } else {
            HashMap::new()
        };

        let mut rev_from_parent_cache: HashMap<String, HashMap<String, String>> = HashMap::new();
        let mut fwd_commit_cache: HashMap<&str, HashMap<String, String>> = HashMap::new();
        let mut projected = std::collections::HashSet::new();

        for (k_new_idx, &k_oid) in kept_after_ff.iter().enumerate() {
            let Some(k_ns) = per_commit.get(k_oid) else {
                continue;
            };
            if k_ns.added_paths.is_empty() {
                continue;
            }
            let k_parent = first_parent_map.get(k_oid).cloned().or_else(|| {
                self.run_git(&[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &format!("{k_oid}^1^{{commit}}"),
                ])
                .ok()
                .map(|s| s.trim().to_string())
            });

            // Start with `K^1 -> rev_target` (captures ALL dropped/reordered commits before K at once).
            let mut composed: HashMap<String, String> = if let Some(ref kp) = k_parent
                && kp != rev_target
            {
                if !rev_from_parent_cache.contains_key(kp) {
                    let diff_raw = self.run_git_with_rename_config(
                        &rename_cfg,
                        &["diff", "--name-status", "-M", "-z", kp, rev_target, "--"],
                    )?;
                    let parsed = parse_name_status_z(&diff_raw);
                    let resolved =
                        self.resolve_dir_renames(&parsed.dir_move_counts, DestTreeSpec::Rev(rev_target))?;
                    rev_from_parent_cache.insert(kp.clone(), resolved);
                }
                rev_from_parent_cache.get(kp).cloned().unwrap_or_default()
            } else {
                HashMap::new()
            };

            // Compose `base..onto` if rebasing onto a diverged commit.
            compose_dir_rename_step(&mut composed, &onto_dir_renames);

            // Compose forward dir renames of every kept commit placed BEFORE `K` in replay order.
            for &prev_oid in &kept_after_ff[..k_new_idx] {
                let Some(prev_ns) = per_commit.get(prev_oid) else {
                    continue;
                };
                if prev_ns.dir_move_counts.is_empty() {
                    continue;
                }
                if !fwd_commit_cache.contains_key(prev_oid) {
                    let resolved =
                        self.resolve_dir_renames(&prev_ns.dir_move_counts, DestTreeSpec::Rev(prev_oid))?;
                    fwd_commit_cache.insert(prev_oid, resolved);
                }
                if let Some(step_map) = fwd_commit_cache.get(prev_oid) {
                    compose_dir_rename_step(&mut composed, step_map);
                }
            }

            project_paths_through_dir_renames(&k_ns.added_paths, &composed, &mut projected);
        }

        // Also handle diverged `onto` adding files relocated by kept commits moving directories.
        if let Some((_, ref onto_ns)) = diverged_base_and_onto
            && !onto_ns.added_paths.is_empty()
        {
            let mut kept_fwd: HashMap<String, String> = HashMap::new();
            for &k_oid in &kept_after_ff {
                let Some(k_ns) = per_commit.get(k_oid) else {
                    continue;
                };
                if k_ns.dir_move_counts.is_empty() {
                    continue;
                }
                if !fwd_commit_cache.contains_key(k_oid) {
                    let resolved =
                        self.resolve_dir_renames(&k_ns.dir_move_counts, DestTreeSpec::Rev(k_oid))?;
                    fwd_commit_cache.insert(k_oid, resolved);
                }
                if let Some(step_map) = fwd_commit_cache.get(k_oid) {
                    compose_dir_rename_step(&mut kept_fwd, step_map);
                }
            }
            project_paths_through_dir_renames(&onto_ns.added_paths, &kept_fwd, &mut projected);
        }

        if !projected.is_empty() {
            self.check_untracked_conflicts_for_paths(projected.iter().map(String::as_str))?;
        }
        Ok(())
    }

    /// Guards `git rebase` (both non-interactive Pull Rebase and Interactive Rebase) against
    /// overwriting or deleting untracked/ignored local files when moving `HEAD` onto `onto_rev`,
    /// replaying every commit in `<range_base>..HEAD`, or synthesizing paths via directory-rename
    /// detection during replay (on both Git 2.38+ and older Git such as 2.34.1).
    pub(crate) fn check_rebase_onto_ignored_file_conflicts(
        &self,
        onto_rev: &str,
        upstream_base: Option<&str>,
        skip_if_ancestor: bool,
    ) -> Result<()> {
        self.check_rebase_onto_ignored_file_conflicts_ex(onto_rev, upstream_base, skip_if_ancestor, false)
    }

    pub(crate) fn check_rebase_onto_ignored_file_conflicts_ex(
        &self,
        onto_rev: &str,
        upstream_base: Option<&str>,
        skip_if_ancestor: bool,
        commits_reordered: bool,
    ) -> Result<()> {
        let onto_oid_raw = self.run_git(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{onto_rev}^{{commit}}"),
        ])?;
        let onto_oid = onto_oid_raw.trim();
        let has_head = self.resolve_head_oid_checked()?.is_some();
        let onto_raw = if has_head {
            self.run_git(&[
                "-c",
                "diff.ignoreSubmodules=none",
                "-c",
                "diff.relative=false",
                "diff",
                "--name-only",
                "--diff-filter=ACMRT",
                "-z",
                "HEAD",
                onto_oid,
                "--",
            ])?
        } else {
            self.run_git(&["ls-tree", "-r", "--name-only", "-z", onto_oid, "--"])?
        };
        let mut candidates: std::collections::HashSet<String> = onto_raw
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();

        let mut effective_base: Option<String> = None;
        let mut will_replay = false;
        if has_head {
            let skip_range =
                skip_if_ancestor && upstream_base.is_none() && self.is_ancestor_checked(onto_oid, "HEAD")?;
            if !skip_range {
                will_replay = true;
                let range_base = upstream_base.unwrap_or(onto_oid);
                let range = format!("{range_base}..HEAD");
                let log_raw = self.run_git_with_full_renames(&[
                    "log",
                    "--root",
                    "--no-show-signature",
                    "--no-notes",
                    "--encoding=UTF-8",
                    "--format=",
                    "--name-status",
                    "-M",
                    "-z",
                    &range,
                    "--",
                ])?;
                let local_ns = parse_name_status_z(&log_raw);
                candidates.extend(local_ns.touched_paths.iter().cloned());

                effective_base = if let Some(ub) = upstream_base {
                    let s = self.run_git(&[
                        "rev-parse",
                        "--verify",
                        "--end-of-options",
                        &format!("{ub}^{{commit}}"),
                    ])?;
                    let trimmed = s.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                } else {
                    self.merge_base_checked("HEAD", onto_oid)?
                };

                // Only project local commits through local directory renames when an interactive
                // rebase actually reorders commits; non-reordering rebases replay in original order.
                if commits_reordered && !local_ns.dir_move_counts.is_empty() {
                    let local_dir_renames =
                        self.resolve_dir_renames(&local_ns.dir_move_counts, DestTreeSpec::Rev("HEAD"))?;
                    project_paths_through_dir_renames(
                        &local_ns.added_paths,
                        &local_dir_renames,
                        &mut candidates,
                    );
                }

                if let Some(ref base_oid) = effective_base
                    && base_oid != onto_oid
                {
                    let onto_raw_ns = self.run_git_with_full_renames(&[
                        "diff",
                        "--name-status",
                        "-M",
                        "-z",
                        base_oid,
                        onto_oid,
                        "--",
                    ])?;
                    let onto_parsed = parse_name_status_z(&onto_raw_ns);
                    let onto_dir_renames =
                        self.resolve_dir_renames(&onto_parsed.dir_move_counts, DestTreeSpec::Rev(onto_oid))?;
                    project_paths_through_dir_renames(
                        &local_ns.added_paths,
                        &onto_dir_renames,
                        &mut candidates,
                    );
                    if !local_ns.dir_move_counts.is_empty() {
                        let local_dir_renames =
                            self.resolve_dir_renames(&local_ns.dir_move_counts, DestTreeSpec::Rev("HEAD"))?;
                        project_paths_through_dir_renames(
                            &onto_parsed.added_paths,
                            &local_dir_renames,
                            &mut candidates,
                        );
                    }
                }
            }
        }
        self.check_untracked_conflicts_for_paths(candidates.iter().map(String::as_str))?;
        if will_replay {
            self.check_merge_tree_ignored_file_conflicts(effective_base.as_deref(), onto_oid)?;
        }
        Ok(())
    }

    /// Guards `cherry-pick` and `revert` against silently overwriting ignored/untracked local files.
    fn check_commit_delta_ignored_file_conflicts(&self, rev: &str, include_deleted: bool) -> Result<()> {
        let Ok(oid_raw) = self.run_git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ]) else {
            return Ok(());
        };
        let oid = oid_raw.trim();
        let filter = if include_deleted {
            "--diff-filter=ACMRTD"
        } else {
            "--diff-filter=ACMRT"
        };
        let raw = self.run_git(&[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "--root",
            filter,
            "-z",
            oid,
            "--",
        ])?;
        self.check_untracked_conflicts_for_paths(raw.split('\0').filter(|p| !p.is_empty()))
    }

    /// Simulates a 3-way merge in memory via `git merge-tree --write-tree` (Git 2.38+) to catch
    /// paths synthesized by Git's directory-rename detection (e.g., `old_dir/` moved to
    /// `new_dir/` on `HEAD` while the incoming commit adds `old_dir/secret.env`, which Git
    /// writes to `new_dir/secret.env`). Never touches the working tree or index.
    ///
    /// When `git merge-tree --write-tree` is unavailable or exits with an error (> 1, e.g.,
    /// Ubuntu 22.04's Git 2.34.1), automatically falls back to a Git 2.20+-compatible 3-way
    /// directory-rename projection using `git diff --name-status -M -z` (fail-closed on errors).
    fn check_merge_tree_ignored_file_conflicts(
        &self,
        merge_base: Option<&str>,
        other_rev: &str,
    ) -> Result<()> {
        if self
            .run_git(&["rev-parse", "--verify", "--quiet", "HEAD"])
            .is_err()
        {
            return Ok(());
        }
        let Ok(other_oid_raw) = self.run_git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{other_rev}^{{commit}}"),
        ]) else {
            return Ok(());
        };
        let other_oid = other_oid_raw.trim();

        #[cfg(test)]
        let skip_merge_tree = self.force_legacy_merge_guard;
        #[cfg(not(test))]
        let skip_merge_tree = false;

        if !skip_merge_tree {
            let (sim_dir, alt_env_val) = self.make_temp_obj_dir()?;
            let mut cmd = base_command(self.git_binary());
            cmd.current_dir(&self.repo_path)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                .args(["merge-tree", "--write-tree", "--no-messages"]);
            if let Some(base) = merge_base {
                cmd.arg(format!("--merge-base={base}"));
            }
            cmd.args(["HEAD", other_oid]);
            let output = cmd.output()?;
            // `git merge-tree --write-tree` exits 0 on clean merge and 1 on conflict while
            // printing the merged tree OID on line 1. Exit 129 (`unknown option` on Git < 2.38)
            // falls through to the universal 3-way fallback below; real errors fail closed.
            let code = output.status.code().unwrap_or(2);
            if code <= 1 {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let Some(tree_oid) = stdout.lines().next().map(str::trim) else {
                    return Err(HedgehogError::Parse(
                        "Unexpected empty output from git merge-tree --write-tree".into(),
                    ));
                };
                if !(tree_oid.len() == 40 || tree_oid.len() == 64)
                    || !tree_oid.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(HedgehogError::Parse(format!(
                        "Invalid tree OID from git merge-tree --write-tree: {tree_oid}"
                    )));
                }
                let mut dt_cmd = base_command(self.git_binary());
                dt_cmd
                    .current_dir(&self.repo_path)
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                    .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                    .args([
                        "-c",
                        "diff.ignoreSubmodules=none",
                        "-c",
                        "diff.relative=false",
                        "diff-tree",
                        "-r",
                        "--no-commit-id",
                        "--name-only",
                        "--diff-filter=ACMRT",
                        "-z",
                        "HEAD",
                        tree_oid,
                        "--",
                    ]);
                let raw = exec_checked(dt_cmd, "git diff-tree")?;
                return self.check_untracked_conflicts_for_paths(raw.split('\0').filter(|p| !p.is_empty()));
            } else if !is_merge_tree_unsupported(&output) {
                return Err(HedgehogError::GitCommandFailed {
                    command: "git merge-tree --write-tree".into(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
        }

        self.check_3way_dir_rename_fallback(merge_base, other_oid)
    }

    /// Universal Git 2.20+-compatible 3-way directory-rename conflict check used whenever
    /// `git merge-tree --write-tree` is unsupported (such as Ubuntu 22.04's Git 2.34.1).
    fn check_3way_dir_rename_fallback(&self, merge_base: Option<&str>, other_oid: &str) -> Result<()> {
        let base_oid = if let Some(base) = merge_base {
            self.run_git(&[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{base}^{{commit}}"),
            ])?
            .trim()
            .to_string()
        } else {
            let Some(mb) = self.merge_base_checked("HEAD", other_oid)? else {
                return Ok(());
            };
            mb
        };

        let rename_cfg = self.effective_merge_rename_config()?;
        if !rename_cfg.dir_renames_enabled {
            return Ok(());
        }
        let head_ns = self.run_git_with_rename_config(
            &rename_cfg,
            &["diff", "--name-status", "-M", "-z", &base_oid, "HEAD", "--"],
        )?;
        let other_ns = self.run_git_with_rename_config(
            &rename_cfg,
            &["diff", "--name-status", "-M", "-z", &base_oid, other_oid, "--"],
        )?;
        let head_parsed = parse_name_status_z(&head_ns);
        let other_parsed = parse_name_status_z(&other_ns);

        let head_dir_renames =
            self.resolve_dir_renames(&head_parsed.dir_move_counts, DestTreeSpec::Rev("HEAD"))?;
        let other_dir_renames =
            self.resolve_dir_renames(&other_parsed.dir_move_counts, DestTreeSpec::Rev(other_oid))?;

        let mut projected = std::collections::HashSet::new();
        project_paths_through_dir_renames(&other_parsed.added_paths, &head_dir_renames, &mut projected);
        project_paths_through_dir_renames(&head_parsed.added_paths, &other_dir_renames, &mut projected);
        if projected.is_empty() {
            return Ok(());
        }
        self.check_untracked_conflicts_for_paths(projected.iter().map(String::as_str))
    }

    /// Runs `git diff` / `git log` matching the repository's effective merge rename config
    /// (`merge.renameLimit` -> `diff.renameLimit` -> `7000`, with `diff.renames=true` always
    /// forced ON because `diff.renames=false` never disables rename detection in Git merges).
    /// Honors explicit rename limits while retrying with a higher limit only when unlimited (`0`)
    /// still hits Git's 32,767 cap.
    fn run_git_with_full_renames(&self, args: &[&str]) -> Result<String> {
        let cfg = self.effective_merge_rename_config()?;
        self.run_git_with_rename_config(&cfg, args)
    }

    fn run_git_with_rename_config(&self, cfg: &MergeRenameConfig, args: &[&str]) -> Result<String> {
        let mut cmd = base_command(self.git_binary());
        cmd.current_dir(&self.repo_path).env("GIT_TERMINAL_PROMPT", "0");
        let limit_cfg = format!("diff.renameLimit={}", cfg.rename_limit);
        cmd.args([
            "-c",
            "diff.renames=true",
            "-c",
            "diff.ignoreSubmodules=none",
            "-c",
            "diff.relative=false",
            "-c",
            &limit_cfg,
        ])
        .args(args);
        let output = cmd.output()?;
        if !output.status.success() {
            return Err(HedgehogError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if cfg.rename_limit == 0 && stderr.contains("rename detection was skipped") {
            let mut retry = base_command(self.git_binary());
            retry
                .current_dir(&self.repo_path)
                .env("GIT_TERMINAL_PROMPT", "0")
                .args([
                    "-c",
                    "diff.renames=true",
                    "-c",
                    "diff.ignoreSubmodules=none",
                    "-c",
                    "diff.relative=false",
                    "-c",
                    "diff.renameLimit=1000000",
                ])
                .args(args);
            return exec_checked(retry, &format!("git {}", args.join(" ")));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn run_git_with_rename_config_stdin(
        &self,
        cfg: &MergeRenameConfig,
        args: &[&str],
        stdin_data: &[u8],
    ) -> Result<String> {
        let limit_cfg = format!("diff.renameLimit={}", cfg.rename_limit);
        let run_once = |limit: &str| -> Result<(String, String)> {
            let mut cmd = base_command(self.git_binary());
            cmd.current_dir(&self.repo_path)
                .env("GIT_TERMINAL_PROMPT", "0")
                .args([
                    "-c",
                    "diff.renames=true",
                    "-c",
                    "diff.ignoreSubmodules=none",
                    "-c",
                    "diff.relative=false",
                    "-c",
                    limit,
                ])
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn()?;
            let stdin_pipe = child.stdin.take();
            let (write_res, output_res) = std::thread::scope(|s| {
                let writer = s.spawn(move || {
                    if let Some(mut stdin) = stdin_pipe {
                        stdin.write_all(stdin_data)
                    } else {
                        Ok(())
                    }
                });
                let output_res = child.wait_with_output();
                let write_res = writer
                    .join()
                    .unwrap_or_else(|_| Err(std::io::Error::other("stdin writer thread panicked")));
                (write_res, output_res)
            });
            let output = output_res?;
            if !output.status.success() {
                return Err(HedgehogError::GitCommandFailed {
                    command: format!("git {}", args.join(" ")),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
            if let Err(e) = write_res
                && e.kind() != std::io::ErrorKind::BrokenPipe
            {
                return Err(e.into());
            }
            Ok((
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ))
        };
        let (stdout, stderr) = run_once(&limit_cfg)?;
        if cfg.rename_limit == 0 && stderr.contains("rename detection was skipped") {
            let (retry_out, _) = run_once("diff.renameLimit=1000000")?;
            return Ok(retry_out);
        }
        Ok(stdout)
    }

    /// Validates raw directory move counts against Git `ort`'s exact plurality + emptied-source
    /// heuristic: a directory `old_dir` is mapped to `best_new_dir` iff:
    ///   1. `best_new_dir` has a strict unique plurality among moved destinations
    ///      (`best_count > second_best_count` — matching split moves like 2->d1, 1->d2, 1->d3
    ///      while rejecting ties such as 1->d1, 1->d2 or 320 files moved to 320 distinct dirs), AND
    ///   2. `old_dir` no longer has any tracked files remaining in `dest` (for repo root `""`,
    ///      no tracked files remain outside `best_new_dir/`).
    fn resolve_dir_renames(
        &self,
        dir_move_counts: &HashMap<String, HashMap<String, usize>>,
        dest: DestTreeSpec<'_>,
    ) -> Result<HashMap<String, String>> {
        let mut candidates: HashMap<&str, &str> = HashMap::new();
        for (old_dir, targets) in dir_move_counts {
            let mut best_new: Option<&str> = None;
            let mut best_count: usize = 0;
            let mut second_best: usize = 0;
            for (dst, &count) in targets {
                if count > best_count {
                    second_best = best_count;
                    best_count = count;
                    best_new = Some(dst.as_str());
                } else if count > second_best {
                    second_best = count;
                }
            }
            if let Some(winner) = best_new
                && best_count > second_best
            {
                candidates.insert(old_dir.as_str(), winner);
            }
        }
        if candidates.is_empty() {
            return Ok(HashMap::new());
        }

        let need_full_tree = candidates.contains_key("") || candidates.len() > 16;
        let raw_tree = match dest {
            DestTreeSpec::Rev(rev) => {
                let mut args = vec!["ls-tree", "-r", "--name-only", "-z", rev, "--"];
                if !need_full_tree {
                    args.extend(candidates.keys().copied());
                }
                self.run_git(&args)?
            }
            DestTreeSpec::Index => {
                let mut args = vec!["ls-files", "--cached", "-z", "--"];
                if !need_full_tree {
                    args.extend(candidates.keys().copied());
                }
                self.run_git(&args)?
            }
        };

        let mut still_present: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let root_winner = candidates.get("").copied();
        for file in raw_tree.split('\0').filter(|p| !p.is_empty()) {
            if let Some(rw) = root_winner {
                let under_winner = !rw.is_empty()
                    && (file == rw || (file.starts_with(rw) && file.as_bytes().get(rw.len()) == Some(&b'/')));
                if !under_winner {
                    still_present.insert("");
                }
            }
            let mut split_pos = file.rfind('/');
            while let Some(pos) = split_pos {
                let dir = &file[..pos];
                if let Some((&k, _)) = candidates.get_key_value(dir) {
                    still_present.insert(k);
                }
                split_pos = dir.rfind('/');
            }
        }

        let mut resolved = HashMap::with_capacity(candidates.len());
        for (old_dir, winner) in candidates {
            if !still_present.contains(old_dir) {
                resolved.insert(old_dir.to_string(), winner.to_string());
            }
        }
        Ok(resolved)
    }

    /// Guards `stash apply` and `stash pop` against silently overwriting ignored/untracked local
    /// files from the stashed tracked tree (`stash^1..stash`), stashed untracked tree (`stash^3`),
    /// AND 3-way directory-rename projections against the live index.
    ///
    /// On Git 2.38+, runs Git's own `merge-tree --write-tree` against an ephemeral index commit
    /// inside an isolated `TempObjDir` (zero writes to `.git/objects`), matching the exact repo
    /// `merge.renameLimit` / `diff.renameLimit` / split-move / double-move semantics of `git stash
    /// apply`. On older Git (< 2.38), falls back to `run_git_with_rename_config` + `resolve_dir_renames`
    /// + `compose_dir_renames` honoring the same effective merge rename limit.
    fn check_stash_ignored_file_conflicts(&self, stash_ref: &str) -> Result<()> {
        let Ok(stash_oid_raw) = self.run_git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{stash_ref}^{{commit}}"),
        ]) else {
            return Ok(());
        };
        let stash_oid = stash_oid_raw.trim();
        let base_ref = format!("{stash_oid}^1");
        let mut candidates = std::collections::HashSet::new();

        let untracked_parent = format!("{stash_oid}^3");
        if self
            .run_git(&["rev-parse", "--verify", "--quiet", &untracked_parent])
            .is_ok()
        {
            let untracked = self.run_git(&["ls-tree", "-r", "--name-only", "-z", &untracked_parent, "--"])?;
            candidates.extend(
                untracked
                    .split('\0')
                    .filter(|p| !p.is_empty())
                    .map(str::to_string),
            );
        }

        #[cfg(test)]
        let skip_merge_tree = self.force_legacy_merge_guard;
        #[cfg(not(test))]
        let skip_merge_tree = false;

        // 1. Exact Git 2.38+ simulation against the LIVE INDEX in an isolated `TempObjDir`
        //    using a COPIED `GIT_INDEX_FILE` so real `.git/index` cache-tree is never polluted
        //    with dangling temporary tree OIDs.
        if !skip_merge_tree {
            let (sim_dir, alt_env_val) = self.make_temp_obj_dir()?;
            let (idx_tree, idx_commit) = self.write_index_commit_in_temp_obj_dir(&sim_dir.0, &alt_env_val)?;
            let mut mt_cmd = base_command(self.git_binary());
            mt_cmd
                .current_dir(&self.repo_path)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                .args([
                    "merge-tree",
                    "--write-tree",
                    "--no-messages",
                    &format!("--merge-base={base_ref}"),
                    &idx_commit,
                    stash_oid,
                ]);
            let output = mt_cmd.output()?;
            if output.status.code().unwrap_or(2) <= 1 {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let Some(merged_tree) = stdout.lines().next().map(str::trim) else {
                    return Err(HedgehogError::Parse(
                        "Unexpected empty output from git merge-tree --write-tree".into(),
                    ));
                };
                if !(merged_tree.len() == 40 || merged_tree.len() == 64)
                    || !merged_tree.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(HedgehogError::Parse(format!(
                        "Invalid tree OID from git merge-tree --write-tree: {merged_tree}"
                    )));
                }
                let mut dt_cmd = base_command(self.git_binary());
                dt_cmd
                    .current_dir(&self.repo_path)
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env("GIT_OBJECT_DIRECTORY", &sim_dir.0)
                    .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alt_env_val)
                    .args([
                        "-c",
                        "diff.ignoreSubmodules=none",
                        "-c",
                        "diff.relative=false",
                        "diff-tree",
                        "-r",
                        "--no-commit-id",
                        "--name-only",
                        "--diff-filter=ACMRT",
                        "-z",
                        &idx_tree,
                        merged_tree,
                        "--",
                    ]);
                let delta = exec_checked(dt_cmd, "git diff-tree")?;
                candidates.extend(delta.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
                // Also guard direct paths in `stash^1..stash` in case the working
                // tree has untracked files colliding with modified/added paths.
                let direct = self.run_git(&[
                    "-c",
                    "diff.ignoreSubmodules=none",
                    "-c",
                    "diff.relative=false",
                    "diff",
                    "--name-only",
                    "--diff-filter=ACMRT",
                    "-z",
                    &base_ref,
                    stash_oid,
                    "--",
                ])?;
                candidates.extend(direct.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
                return self.check_untracked_conflicts_for_paths(candidates.iter().map(String::as_str));
            } else if !is_merge_tree_unsupported(&output) {
                return Err(HedgehogError::GitCommandFailed {
                    command: "git merge-tree --write-tree".into(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
        }

        // 2. Universal Git 2.20+ fallback honoring the repository's effective merge rename config.
        let rename_cfg = self.effective_merge_rename_config()?;
        let tracked = self.run_git_with_rename_config(
            &rename_cfg,
            &["diff", "--name-status", "-M", "-z", &base_ref, stash_oid, "--"],
        )?;
        let stash_parsed = parse_name_status_z(&tracked);
        candidates.extend(stash_parsed.touched_paths.iter().cloned());

        if rename_cfg.dir_renames_enabled {
            let stash_dir_renames =
                self.resolve_dir_renames(&stash_parsed.dir_move_counts, DestTreeSpec::Rev(stash_oid))?;
            let index_vs_base_raw = self.run_git_with_rename_config(
                &rename_cfg,
                &["diff", "--cached", "--name-status", "-M", "-z", &base_ref, "--"],
            )?;
            let index_parsed = parse_name_status_z(&index_vs_base_raw);
            let mut index_dir_renames =
                self.resolve_dir_renames(&index_parsed.dir_move_counts, DestTreeSpec::Index)?;

            if self
                .run_git(&["rev-parse", "--verify", "--quiet", "HEAD"])
                .is_ok()
            {
                let head_vs_base_raw = self.run_git_with_rename_config(
                    &rename_cfg,
                    &["diff", "--name-status", "-M", "-z", &base_ref, "HEAD", "--"],
                )?;
                let staged_vs_head_raw = self.run_git_with_rename_config(
                    &rename_cfg,
                    &["diff", "--cached", "--name-status", "-M", "-z", "HEAD", "--"],
                )?;
                let head_parsed = parse_name_status_z(&head_vs_base_raw);
                let staged_parsed = parse_name_status_z(&staged_vs_head_raw);
                if !head_parsed.dir_move_counts.is_empty() && !staged_parsed.dir_move_counts.is_empty() {
                    let head_dir_renames =
                        self.resolve_dir_renames(&head_parsed.dir_move_counts, DestTreeSpec::Rev("HEAD"))?;
                    let staged_dir_renames =
                        self.resolve_dir_renames(&staged_parsed.dir_move_counts, DestTreeSpec::Index)?;
                    for (old_dir, final_dir) in compose_dir_renames(&head_dir_renames, &staged_dir_renames) {
                        index_dir_renames.entry(old_dir).or_insert(final_dir);
                    }
                }
            }

            project_paths_through_dir_renames(&stash_parsed.added_paths, &index_dir_renames, &mut candidates);
            project_paths_through_dir_renames(&index_parsed.added_paths, &stash_dir_renames, &mut candidates);
        }

        self.check_untracked_conflicts_for_paths(candidates.iter().map(String::as_str))?;
        self.check_merge_tree_ignored_file_conflicts(Some(&base_ref), stash_oid)
    }

    fn check_untracked_conflicts_for_paths<'a>(&self, paths: impl Iterator<Item = &'a str>) -> Result<()> {
        // Track ancestor-file checks and exact target-path checks separately so visiting
        // `foo/bar.txt` (where `foo` is currently a directory on disk) never poisons `seen`
        // and skips a subsequent exact target `foo` (from file->directory history during rebase).
        let mut seen_ancestors = std::collections::HashSet::new();
        let mut seen_targets = std::collections::HashSet::new();
        let mut seen_files = std::collections::HashSet::new();
        let mut file_candidates: Vec<String> = Vec::new();
        let mut dir_candidates: Vec<String> = Vec::new();

        for rel in paths {
            // Check ancestor file-vs-directory collisions (e.g. ignored file `a` when target adds `a/b.txt`).
            let mut prefix = String::new();
            let parts: Vec<&str> = rel.split('/').collect();
            for part in &parts[..parts.len().saturating_sub(1)] {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                if seen_ancestors.insert(prefix.clone())
                    && let Ok(meta) = self.repo_path.join(&prefix).symlink_metadata()
                    && !meta.is_dir()
                    && seen_files.insert(prefix.clone())
                {
                    file_candidates.push(prefix.clone());
                }
            }

            if seen_targets.insert(rel.to_string())
                && let Ok(meta) = self.repo_path.join(rel).symlink_metadata()
            {
                if meta.is_dir() {
                    dir_candidates.push(rel.to_string());
                } else if seen_files.insert(rel.to_string()) {
                    file_candidates.push(rel.to_string());
                }
            }
        }

        if file_candidates.is_empty() && dir_candidates.is_empty() {
            return Ok(());
        }

        // On case-sensitive filesystems with a small number of file-only candidates, query ONLY
        // those paths in the index so huge monorepos don't dump 300k index entries on a 1-file switch.
        // Otherwise load the Git index ONCE (~10-20ms) and compare lowercased when `core.ignorecase`
        // is true so `SECRET.env` vs `secret.env` can never slip past the guard.
        let case_insensitive = self.is_case_insensitive_fs();
        let cached_bytes = if !case_insensitive && dir_candidates.is_empty() && file_candidates.len() <= 32 {
            let mut args = Vec::with_capacity(4 + file_candidates.len());
            args.extend(["ls-files", "--cached", "-z", "--"]);
            args.extend(file_candidates.iter().map(String::as_str));
            self.file_command(&args)?
        } else {
            self.file_command(&["ls-files", "--cached", "-z"])?
        };
        let cached_raw = String::from_utf8_lossy(&cached_bytes);
        let tracked: std::collections::HashSet<String> = cached_raw
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(|p| {
                if case_insensitive {
                    p.to_lowercase()
                } else {
                    p.to_string()
                }
            })
            .collect();
        let is_tracked = |rel: &str| -> bool {
            if case_insensitive {
                tracked.contains(&rel.to_lowercase())
            } else {
                tracked.contains(rel)
            }
        };

        let mut conflicts: Vec<String> = Vec::new();
        for candidate in file_candidates {
            if !is_tracked(&candidate) {
                conflicts.push(candidate);
            }
        }

        for dir_rel in dir_candidates {
            // Tracked gitlink/submodule directories exist in `--cached` directly.
            if is_tracked(&dir_rel) {
                continue;
            }
            let mut stack = vec![(self.repo_path.join(&dir_rel), dir_rel)];
            while let Some((abs_dir, rel_dir)) = stack.pop() {
                if conflicts.len() >= 16 {
                    break;
                }
                let Ok(entries) = std::fs::read_dir(&abs_dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name == ".git" {
                        continue;
                    }
                    let name_str = name.to_string_lossy();
                    let child_rel = format!("{rel_dir}/{name_str}");
                    let child_abs = entry.path();
                    let Ok(meta) = child_abs.symlink_metadata() else {
                        continue;
                    };
                    if meta.is_dir() {
                        if !is_tracked(&child_rel) {
                            stack.push((child_abs, child_rel));
                        }
                    } else if !is_tracked(&child_rel) {
                        conflicts.push(child_rel);
                        if conflicts.len() >= 16 {
                            break;
                        }
                    }
                }
            }
        }

        if !conflicts.is_empty() {
            conflicts.sort();
            conflicts.dedup();
            let shown: Vec<&str> = conflicts.iter().take(5).map(String::as_str).collect();
            let suffix = if conflicts.len() > 5 {
                format!(" (+{} more)", conflicts.len() - 5)
            } else {
                String::new()
            };
            return Err(HedgehogError::InvalidOperation(format!(
                "Cannot switch because untracked/ignored local file(s) would be overwritten: {}{suffix}. Move or back them up first.",
                shown.join(", ")
            )));
        }
        Ok(())
    }

    /// Fetches a Pull Request head directly via `refs/pull/<pr_number>/head` on `remote`
    /// and checks it out onto a dedicated `pr/<pr_number>` branch without ever running
    /// `checkout -B` or `reset --hard`, so local commits and ignored files are never overwritten.
    pub fn checkout_pull_request(&self, remote: &str, pr_number: u64) -> Result<String> {
        validate_non_flag(remote, "remote name")?;
        if pr_number == 0 {
            return Err(HedgehogError::InvalidOperation(
                "Invalid pull request number".into(),
            ));
        }
        if !self.run_git(&["remote"])?.lines().any(|name| name == remote) {
            return Err(HedgehogError::InvalidOperation(
                "Remote not found. Refresh and try again.".into(),
            ));
        }
        let remote_ref = format!("refs/pull/{pr_number}/head");
        self.run_git_network(&["fetch", "--", remote, &remote_ref])?;
        let fetched_oid = self
            .run_git(&["rev-parse", "--verify", "FETCH_HEAD"])?
            .trim()
            .to_string();
        let local_branch = format!("pr/{pr_number}");
        let local_full_ref = format!("refs/heads/{local_branch}");
        let existing_oid = self
            .run_git(&["show-ref", "--verify", "--hash", &local_full_ref])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        match existing_oid {
            None => {
                self.check_ignored_file_conflicts(&fetched_oid)?;
                // Brand-new PR branch: use safe `-b` (never `-B` or `--force`).
                self.run_git(&["checkout", "-b", &local_branch, &fetched_oid])?;
            }
            Some(old_oid) => {
                let current_head = self
                    .run_git(&["symbolic-ref", "--quiet", "HEAD"])
                    .ok()
                    .map(|s| s.trim().to_string());
                if old_oid == fetched_oid {
                    if current_head.as_deref() != Some(local_full_ref.as_str()) {
                        self.check_ignored_file_conflicts(&local_full_ref)?;
                        self.run_git(&["checkout", &local_branch, "--"])?;
                    }
                } else if self
                    .run_git(&["merge-base", "--is-ancestor", &old_oid, &fetched_oid])
                    .is_ok()
                {
                    // Guard ignored files against BOTH the target PR commit and the intermediate
                    // branch switch before modifying HEAD or the working tree.
                    if current_head.as_deref() != Some(local_full_ref.as_str()) {
                        self.check_ignored_file_conflicts(&local_full_ref)?;
                    }
                    self.check_ignored_file_conflicts(&fetched_oid)?;
                    if current_head.as_deref() != Some(local_full_ref.as_str()) {
                        self.run_git(&["switch", "--no-guess", "--", &local_branch])?;
                        // Re-verify right before fast-forwarding in case `.gitignore` or working tree changed.
                        self.check_ignored_file_conflicts(&fetched_oid)?;
                    }
                    // Explicitly override `branch.<name>.mergeoptions` (`--squash` / `--no-commit`)
                    // and verify HEAD actually advanced to `fetched_oid`.
                    self.run_git(&["merge", "--ff-only", "--no-squash", "--commit", &fetched_oid])?;
                    let live_head = self
                        .run_git(&["rev-parse", "--verify", "HEAD"])?
                        .trim()
                        .to_string();
                    if live_head != fetched_oid || self.detect_repo_state() != RepoState::Clean {
                        return Err(HedgehogError::InvalidOperation(format!(
                            "Failed to advance '{local_branch}' to PR #{pr_number} ({fetched_oid}). Check branch merge options and working tree state."
                        )));
                    }
                } else {
                    return Err(HedgehogError::InvalidOperation(format!(
                        "Local branch '{local_branch}' has diverged from PR #{pr_number} (may contain local commits or the PR was force-pushed). Rename or delete '{local_branch}' before checking out the updated PR."
                    )));
                }
            }
        }
        Ok(local_branch)
    }

    /// Publish only the explicitly chosen branch. A new tracking relationship
    /// is opt-in and must not replace one configured while the dialog was open.
    pub fn push_branch(&self, remote: &str, source: &str, target: &str, track: bool) -> Result<String> {
        self.push_branch_with_options(remote, source, target, track, false, None)
    }

    /// Publishes `source` to `remote:refs/heads/<target>`.
    /// When `force_with_lease` is enabled, pins an explicit `--force-with-lease=refs/heads/<target>:<oid>`
    /// (or empty expect `refs/heads/<target>:` if `expected_remote_oid` is `None`) captured when the
    /// Push dialog opened so background fetches or concurrent pushes cannot be overwritten.
    pub fn push_branch_with_options(
        &self,
        remote: &str,
        source: &str,
        target: &str,
        track: bool,
        force_with_lease: bool,
        expected_remote_oid: Option<&str>,
    ) -> Result<String> {
        let head = self.run_git(&["symbolic-ref", "HEAD"])?;
        if head.trim() != format!("refs/heads/{source}")
            || remote.starts_with('-')
            || !self.run_git(&["remote"])?.lines().any(|name| name == remote)
        {
            return Err(HedgehogError::InvalidOperation(
                "Branch or remote changed. Reopen Push.".into(),
            ));
        }
        let destination = format!("refs/heads/{target}");
        self.run_git(&["check-ref-format", &destination])?;
        let spec = format!("refs/heads/{source}:{destination}");
        let lease_arg;
        let mut args = vec!["push", "--no-follow-tags"];
        if force_with_lease {
            let expect = match expected_remote_oid {
                Some(oid) => {
                    let trimmed = oid.trim();
                    if !(7..=64).contains(&trimmed.len()) || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(HedgehogError::InvalidOperation(
                            "Invalid expected remote commit OID for force-with-lease.".into(),
                        ));
                    }
                    trimmed
                }
                None => "",
            };
            lease_arg = format!("--force-with-lease={destination}:{expect}");
            args.push(&lease_arg);
        }
        if track {
            if self
                .run_git(&["config", "--get", &format!("branch.{source}.merge")])
                .is_ok()
            {
                return Err(HedgehogError::InvalidOperation(
                    "Upstream already configured".into(),
                ));
            }
            args.push("--set-upstream");
        }
        args.extend(["--", remote, &spec]);
        self.run_git_network(&args)
    }

    pub fn push(
        &self,
        force_with_lease: bool,
        set_upstream: bool,
        remote: &str,
        branch: Option<&str>,
    ) -> Result<String> {
        validate_non_flag(remote, "remote name")?;
        if let Some(b) = branch {
            validate_non_flag(b, "branch name")?;
            if b.trim().trim_start_matches('+').starts_with(':') {
                return Err(HedgehogError::InvalidOperation(
                    "Deletion refspecs are not permitted here".into(),
                ));
            }
        }
        let mut args = vec!["push", "--no-follow-tags"];
        if force_with_lease {
            args.push("--force-with-lease");
        }
        if set_upstream {
            args.push("-u");
        }
        args.push("--");
        args.push(remote);
        if let Some(b) = branch {
            args.push(b);
        }
        self.run_git_network(&args)
    }

    /// Explicitly push a single local tag to a chosen remote. Normal branch pushes always pass
    /// `--no-follow-tags`, so publishing a release tag requires an intentional tag push.
    pub fn push_tag(&self, remote: &str, tag_ref_or_name: &str) -> Result<String> {
        let full_ref = normalize_tag_full_ref(tag_ref_or_name)?;
        let expected_ref_oid = self
            .run_git(&["rev-parse", "--verify", "--quiet", &full_ref])
            .map_err(|_| {
                HedgehogError::InvalidOperation(format!(
                    "Tag '{}' not found.",
                    full_ref.trim_start_matches("refs/tags/")
                ))
            })?
            .trim()
            .to_string();
        self.push_tag_checked(remote, &full_ref, &expected_ref_oid)
    }

    /// Explicitly push a single local tag only if its direct ref OID still equals `expected_ref_oid`,
    /// pushing `<expected_ref_oid>:refs/tags/<name>` atomically so a re-tagged target can never
    /// be pushed by mistake even when a branch shares the same name.
    pub fn push_tag_checked(
        &self,
        remote: &str,
        tag_ref_or_name: &str,
        expected_ref_oid: &str,
    ) -> Result<String> {
        validate_non_flag(remote, "remote name")?;
        let full_ref = normalize_tag_full_ref(tag_ref_or_name)?;
        let expected = expected_ref_oid.trim();
        if !(7..=64).contains(&expected.len()) || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(HedgehogError::InvalidOperation(
                "Invalid expected tag OID.".into(),
            ));
        }
        if !self.run_git(&["remote"])?.lines().any(|name| name == remote) {
            return Err(HedgehogError::InvalidOperation(
                "Remote not found. Refresh and try again.".into(),
            ));
        }
        self.run_git(&["check-ref-format", &full_ref])?;
        let actual = self
            .run_git(&["rev-parse", "--verify", "--quiet", &full_ref])
            .map_err(|_| {
                HedgehogError::InvalidOperation(format!(
                    "Tag '{}' not found.",
                    full_ref.trim_start_matches("refs/tags/")
                ))
            })?
            .trim()
            .to_string();
        if actual != expected {
            return Err(HedgehogError::InvalidOperation(
                "Tag target changed since opening Push Tag. Refresh and try again.".into(),
            ));
        }
        // Push the verified object OID directly to `refs/tags/<name>` so concurrent local tag
        // updates between check and push can never substitute another commit/tag object.
        let spec = format!("{expected}:{full_ref}");
        self.run_git_network(&["push", "--no-follow-tags", "--", remote, &spec])
    }

    // --- Stashes ---

    pub fn list_stashes(&self) -> Result<Vec<StashEntry>> {
        let out = self.run_git(&[
            "-c",
            "i18n.logOutputEncoding=UTF-8",
            "stash",
            "list",
            "--no-show-signature",
            "--format=%gd%x1f%H%x1f%ct%x1f%gs",
        ])?;
        let mut list = Vec::new();
        for (idx, line) in out.lines().enumerate() {
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 4 {
                continue;
            }
            list.push(StashEntry {
                index: idx,
                ref_name: parts[0].to_string(),
                oid: parts[1].to_string(),
                timestamp: parts[2].parse().unwrap_or(0),
                message: parts[3].to_string(),
            });
        }
        Ok(list)
    }

    /// Serializes stash mutations across GitHedgehog tabs/worktrees sharing the same
    /// `git_common_dir` via an exclusive advisory lock file.
    fn acquire_stash_lock(&self) -> Result<StashLockGuard> {
        let lock_path = self.git_common_dir.join("hedgehog-stash.lock");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(_) => return Ok(StashLockGuard(lock_path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(meta) = std::fs::metadata(&lock_path)
                        && let Ok(modified) = meta.modified()
                        && modified.elapsed().unwrap_or_default() > std::time::Duration::from_secs(60)
                    {
                        let _ = std::fs::remove_file(&lock_path);
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(HedgehogError::InvalidOperation(
                            "Another stash operation is currently in progress. Please try again.".into(),
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    pub fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<String> {
        let _lock = self.acquire_stash_lock()?;
        let mut args = vec!["stash", "push"];
        if include_untracked {
            args.push("-u");
        }
        if let Some(m) = message.filter(|s| !s.trim().is_empty()) {
            args.push("-m");
            args.push(m);
        }
        self.run_git(&args)
    }

    fn resolve_stash_oid(&self, index: usize) -> Result<String> {
        let r = format!("stash@{{{index}}}");
        Ok(self
            .run_git(&["rev-parse", "--verify", "--end-of-options", &r])?
            .trim()
            .to_string())
    }

    fn verify_stash_oid(&self, index: usize, expected_oid: &str) -> Result<String> {
        let r = format!("stash@{{{index}}}");
        let actual = self
            .run_git(&["rev-parse", "--verify", "--end-of-options", &r])
            .map_err(|_| {
                HedgehogError::InvalidOperation(
                    "Stash list changed since it was selected. Refresh and try again.".into(),
                )
            })?;
        let trimmed = actual.trim();
        if trimmed != expected_oid.trim() {
            return Err(HedgehogError::InvalidOperation(
                "Stash list changed since it was selected. Refresh and try again.".into(),
            ));
        }
        Ok(trimmed.to_string())
    }

    fn list_stash_oid_msg_entries(&self) -> Vec<(String, String)> {
        let list_out = self
            .run_git(&[
                "-c",
                "i18n.logOutputEncoding=UTF-8",
                "stash",
                "list",
                "--no-show-signature",
                "--format=%H%x1f%gs",
            ])
            .unwrap_or_default();
        list_out
            .lines()
            .filter_map(|line| {
                let (oid, msg) = line.split_once('\x1f')?;
                let oid = oid.trim();
                if oid.is_empty() {
                    None
                } else {
                    Some((oid.to_string(), msg.to_string()))
                }
            })
            .collect()
    }

    fn restore_single_stash_entry(&self, oid: &str, known_msg: Option<&str>) -> Result<()> {
        let fallback_msg = if known_msg.is_none_or(str::is_empty) {
            self.run_git(&[
                "log",
                "-1",
                "--no-show-signature",
                "--encoding=UTF-8",
                "--format=%s",
                oid,
            ])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        } else {
            None
        };
        let effective_msg = known_msg.filter(|m| !m.is_empty()).or(fallback_msg.as_deref());
        for attempt in 0..10 {
            let msg_arg;
            let res = if let Some(msg) = effective_msg {
                msg_arg = format!("--message={msg}");
                self.run_git(&["stash", "store", &msg_arg, oid])
            } else {
                self.run_git(&["stash", "store", oid])
            };
            if res.is_ok() {
                return Ok(());
            }
            if attempt + 1 < 10 {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        Err(HedgehogError::InvalidOperation(format!(
            "Failed to restore shifted stash entry {oid} after concurrent stash mutation."
        )))
    }

    /// Atomically drops a single stash entry in Git's standard `files` ref backend by acquiring
    /// Git's own native `.git/refs/stash.lock` (`O_CREAT | O_EXCL`) BEFORE reading
    /// `.git/logs/refs/stash`, matching `git reflog delete --updateref --rewrite` byte-for-byte.
    ///
    /// Because `.git/refs/stash.lock` is held across read + rewrite, NO concurrent `git stash push`
    /// / `store` / `drop` in another worktree can ever interleave between inspecting the reflog and
    /// removing the target OID: zero unselected stashes can be dropped, zero order changes can
    /// occur, non-UTF-8 (e.g. CP949) stash messages are preserved verbatim, and dropping 1 of N
    /// stashes completes in ~1ms with 0 Git subprocesses.
    ///
    /// Returns `Ok(None)` when the repository does not use the `files` reflog layout (e.g.
    /// `reftable` ref storage or reflog absent) so the caller falls back cleanly.
    fn try_drop_stash_in_files_backend(
        &self,
        selector: FilesStashSelector<'_>,
    ) -> Result<Option<FilesStashDropOutcome>> {
        if self.git_common_dir.join("reftable").exists() {
            return Ok(None);
        }
        let log_path = self.git_common_dir.join("logs").join("refs").join("stash");
        if !log_path.is_file() {
            return Ok(None);
        }
        let refs_dir = self.git_common_dir.join("refs");
        let ref_path = refs_dir.join("stash");
        let ref_lock_path = refs_dir.join("stash.lock");

        // Acquire Git's native `refs/stash.lock` with bounded retries for transient concurrent pushes.
        let mut ref_lock_file = None;
        for attempt in 0..40 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&ref_lock_path)
            {
                Ok(f) => {
                    ref_lock_file = Some(f);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if attempt + 1 < 40 {
                        std::thread::sleep(std::time::Duration::from_millis(15));
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        let Some(mut ref_lock_file) = ref_lock_file else {
            return Err(HedgehogError::InvalidOperation(
                "Could not acquire refs/stash.lock because another Git operation is modifying stashes."
                    .into(),
            ));
        };
        let mut ref_lock_guard = FileLockGuard::new(ref_lock_path.clone());

        // Re-read `logs/refs/stash` WHILE holding `refs/stash.lock`.
        let raw_log = match std::fs::read(&log_path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                drop(ref_lock_file);
                drop(ref_lock_guard);
                return Ok(None);
            }
            Err(e) => {
                drop(ref_lock_file);
                drop(ref_lock_guard);
                return Err(e.into());
            }
        };

        // Parse oldest-first reflog lines as raw bytes: `<old_oid> <new_oid> <rest>\n`.
        let mut lines: Vec<(&[u8], &[u8], &[u8])> = Vec::new();
        for raw_line in raw_log.split_inclusive(|&b| b == b'\n') {
            if raw_line.iter().all(|b| b.is_ascii_whitespace()) {
                continue;
            }
            let Some(sp1) = raw_line.iter().position(|&b| b == b' ') else {
                drop(ref_lock_file);
                drop(ref_lock_guard);
                return Ok(None);
            };
            let after_old = &raw_line[sp1 + 1..];
            let Some(sp2) = after_old.iter().position(|&b| b == b' ') else {
                drop(ref_lock_file);
                drop(ref_lock_guard);
                return Ok(None);
            };
            let old_oid = &raw_line[..sp1];
            let new_oid = &after_old[..sp2];
            let rest = &after_old[sp2..]; // starts with b' ' and includes trailing b'\n'
            let valid_oid =
                |o: &[u8]| (o.len() == 40 || o.len() == 64) && o.iter().all(u8::is_ascii_hexdigit);
            if !valid_oid(old_oid) || !valid_oid(new_oid) {
                drop(ref_lock_file);
                drop(ref_lock_guard);
                return Ok(None);
            }
            lines.push((old_oid, new_oid, rest));
        }

        if lines.is_empty() {
            drop(ref_lock_file);
            drop(ref_lock_guard);
            return Ok(None);
        }

        // Verify loose `refs/stash` (when present) matches the top reflog entry before rewriting
        // so we never mutate an already-desynchronized reflog/ref pair.
        if ref_path.is_file() {
            match std::fs::read(&ref_path) {
                Ok(ref_bytes) => {
                    let trimmed = ref_bytes
                        .iter()
                        .copied()
                        .filter(|b| !b.is_ascii_whitespace())
                        .collect::<Vec<u8>>();
                    if trimmed.as_slice() != lines.last().unwrap().1 {
                        drop(ref_lock_file);
                        drop(ref_lock_guard);
                        return Ok(None);
                    }
                }
                Err(e) => {
                    drop(ref_lock_file);
                    drop(ref_lock_guard);
                    return Err(e.into());
                }
            }
        }

        // Convert between oldest-first `line_idx` and newest-first `stash@{stash_idx}`.
        let total = lines.len();
        let (remove_idx, live_stash_idx, target_oid_str) = match selector {
            FilesStashSelector::ByIndex(idx) => {
                if idx >= total {
                    drop(ref_lock_file);
                    drop(ref_lock_guard);
                    return Err(HedgehogError::InvalidOperation(format!(
                        "Stash entry stash@{{{idx}}} not found"
                    )));
                }
                let line_idx = total - 1 - idx;
                let oid = String::from_utf8_lossy(lines[line_idx].1).into_owned();
                (line_idx, idx, oid)
            }
            FilesStashSelector::CheckedIndex { index, expected_oid } => {
                let expected = expected_oid.trim().as_bytes();
                if index >= total || lines[total - 1 - index].1 != expected {
                    drop(ref_lock_file);
                    drop(ref_lock_guard);
                    return Err(HedgehogError::InvalidOperation(
                        "Stash list changed since it was selected. Refresh and try again.".into(),
                    ));
                }
                let line_idx = total - 1 - index;
                (line_idx, index, expected_oid.trim().to_string())
            }
            FilesStashSelector::ByOid {
                target_oid,
                min_index,
            } => {
                let target = target_oid.trim().as_bytes();
                let found_stash_idx = (min_index..total)
                    .find(|&si| lines[total - 1 - si].1 == target)
                    .or_else(|| (0..total).find(|&si| lines[total - 1 - si].1 == target));
                let Some(si) = found_stash_idx else {
                    drop(ref_lock_file);
                    drop(ref_lock_guard);
                    return Ok(Some(FilesStashDropOutcome::AlreadyGone));
                };
                (total - 1 - si, si, target_oid.trim().to_string())
            }
        };

        // Sole remaining stash: release `refs/stash.lock` and let Git's atomic CAS
        // `git update-ref -d refs/stash <oid>` clean loose ref, packed-refs, and reflog together.
        // If a concurrent push lands before CAS, CAS fails harmlessly and the caller retries into
        // the `total > 1` branch above, preserving both the new push and exact order!
        if total == 1 {
            drop(ref_lock_file);
            drop(ref_lock_guard);
            return Ok(Some(FilesStashDropOutcome::SoleEntry(target_oid_str)));
        }

        // Acquire `logs/refs/stash.lock` while still holding `refs/stash.lock`.
        let log_lock_path = self.git_common_dir.join("logs").join("refs").join("stash.lock");
        let mut log_lock_file = None;
        for attempt in 0..20 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&log_lock_path)
            {
                Ok(f) => {
                    log_lock_file = Some(f);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if attempt + 1 < 20 {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
                Err(e) => {
                    drop(ref_lock_file);
                    drop(ref_lock_guard);
                    return Err(e.into());
                }
            }
        }
        let Some(mut log_lock_file) = log_lock_file else {
            drop(ref_lock_file);
            drop(ref_lock_guard);
            return Err(HedgehogError::InvalidOperation(
                "Could not acquire logs/refs/stash.lock during stash drop.".into(),
            ));
        };
        let mut log_lock_guard = FileLockGuard::new(log_lock_path.clone());

        // Build rewritten reflog bytes omitting `remove_idx` and patching the next line's
        // `old_oid` to `lines[remove_idx].0` (matching `git reflog delete --rewrite`).
        let mut rewritten = Vec::with_capacity(raw_log.len());
        let removed_old_oid = lines[remove_idx].0;
        for (i, &(old_oid, new_oid, rest)) in lines.iter().enumerate() {
            if i == remove_idx {
                continue;
            }
            if i == remove_idx + 1 {
                rewritten.extend_from_slice(removed_old_oid);
            } else {
                rewritten.extend_from_slice(old_oid);
            }
            rewritten.push(b' ');
            rewritten.extend_from_slice(new_oid);
            rewritten.extend_from_slice(rest);
            if !rest.ends_with(b"\n") {
                rewritten.push(b'\n');
            }
        }

        if let Err(e) = log_lock_file
            .write_all(&rewritten)
            .and_then(|()| log_lock_file.sync_all())
        {
            drop(log_lock_file);
            drop(log_lock_guard);
            drop(ref_lock_file);
            drop(ref_lock_guard);
            return Err(e.into());
        }
        // Close handle before rename (required on Windows).
        drop(log_lock_file);

        // When dropping the top stash (`stash@{0}`), prepare and flush `refs/stash.lock` FIRST
        // (before touching `logs/refs/stash`), then commit both files. If renaming `refs/stash.lock`
        // over `refs/stash` fails (e.g. read-only or locked `refs/stash`), immediately roll back
        // `logs/refs/stash` to `raw_log` while STILL holding `refs/stash.lock` so `git stash list`
        // and `refs/stash` can NEVER end up out of sync.
        let dropping_top = remove_idx + 1 == total;
        if dropping_top {
            let new_top_oid = lines[remove_idx - 1].1;
            let write_res = ref_lock_file
                .write_all(new_top_oid)
                .and_then(|()| ref_lock_file.write_all(b"\n"))
                .and_then(|()| ref_lock_file.sync_all());
            drop(ref_lock_file);
            if let Err(e) = write_res {
                drop(log_lock_guard);
                drop(ref_lock_guard);
                return Err(e.into());
            }
            if let Err(e) = rename_with_retry(&log_lock_path, &log_path) {
                drop(log_lock_guard);
                drop(ref_lock_guard);
                return Err(e.into());
            }
            log_lock_guard.disarm();
            let ref_rename_res = {
                #[cfg(test)]
                let simulated = if self.fail_stash_ref_rename_for_test {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "simulated refs/stash rename failure",
                    ))
                } else {
                    rename_with_retry(&ref_lock_path, &ref_path)
                };
                #[cfg(not(test))]
                let simulated = rename_with_retry(&ref_lock_path, &ref_path);
                simulated
            };
            if let Err(e) = ref_rename_res {
                // Roll back `logs/refs/stash` atomically while `refs/stash.lock` is still exclusively held.
                if let Ok(mut rb_file) = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&log_lock_path)
                {
                    let mut rb_guard = FileLockGuard::new(log_lock_path.clone());
                    let rb_ok = rb_file
                        .write_all(&raw_log)
                        .and_then(|()| rb_file.sync_all())
                        .is_ok();
                    drop(rb_file);
                    if rb_ok && rename_with_retry(&log_lock_path, &log_path).is_ok() {
                        rb_guard.disarm();
                    }
                }
                drop(ref_lock_guard);
                return Err(e.into());
            }
            ref_lock_guard.disarm();
        } else {
            if let Err(e) = rename_with_retry(&log_lock_path, &log_path) {
                drop(log_lock_guard);
                drop(ref_lock_file);
                drop(ref_lock_guard);
                return Err(e.into());
            }
            log_lock_guard.disarm();
            drop(ref_lock_file);
            drop(ref_lock_guard);
        }

        Ok(Some(FilesStashDropOutcome::Dropped(format!(
            "Dropped stash@{{{live_stash_idx}}} ({target_oid_str})"
        ))))
    }

    /// Drops strictly the single stash entry matching `stash_oid` safely and atomically:
    /// - On standard `files` ref storage (default Git 2.42 & 2.56): acquires Git's native
    ///   `.git/refs/stash.lock` across read + reflog rewrite so concurrent external worktree
    ///   pushes can NEVER drop an unselected stash, lose stashes, or reorder the stash stack.
    /// - When only 1 stash remains: uses atomic CAS `git update-ref -d refs/stash <stash_oid>`,
    ///   retrying seamlessly if a concurrent push arrives first.
    /// - On non-`files` ref backends (e.g. `reftable`): falls back to `git stash drop` with
    ///   single-entry recovery.
    pub(crate) fn drop_stash_by_oid(&self, stash_oid: &str, min_index: usize) -> Result<String> {
        self.drop_stash_by_oid_with_snapshot(stash_oid, min_index, None)
    }

    fn drop_stash_by_oid_with_snapshot(
        &self,
        stash_oid: &str,
        min_index: usize,
        mut initial_entries: Option<Vec<(String, String)>>,
    ) -> Result<String> {
        let target_oid = stash_oid.trim();
        for _ in 0..16 {
            if let Some(outcome) = self.try_drop_stash_in_files_backend(FilesStashSelector::ByOid {
                target_oid,
                min_index,
            })? {
                match outcome {
                    FilesStashDropOutcome::Dropped(msg) => return Ok(msg),
                    FilesStashDropOutcome::AlreadyGone => return Ok(String::new()),
                    FilesStashDropOutcome::SoleEntry(oid) => {
                        if self.run_git(&["update-ref", "-d", "refs/stash", &oid]).is_ok() {
                            return Ok(format!("Dropped stash@{{0}} ({oid})"));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(15));
                        continue;
                    }
                }
            }

            // Fallback path for non-files ref storage (e.g. `reftable`) or reflog-less stash.
            let entries = initial_entries
                .take()
                .unwrap_or_else(|| self.list_stash_oid_msg_entries());
            let found = entries
                .iter()
                .enumerate()
                .skip(min_index)
                .find(|(_, (oid, _))| oid == target_oid)
                .or_else(|| entries.iter().enumerate().find(|(_, (oid, _))| oid == target_oid))
                .map(|(idx, _)| idx);
            let Some(live_idx) = found else {
                // Already dropped concurrently elsewhere; never drop a different stash.
                return Ok(String::new());
            };
            if entries.len() == 1 && live_idx == 0 {
                if self
                    .run_git(&["update-ref", "-d", "refs/stash", target_oid])
                    .is_ok()
                {
                    return Ok(format!("Dropped stash@{{0}} ({target_oid})"));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            let stash_ref = format!("stash@{{{live_idx}}}");
            let drop_out = match self.run_git(&["stash", "drop", &stash_ref]) {
                Ok(out) => out,
                Err(_) => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                }
            };
            match parse_dropped_stash_oid(&drop_out) {
                Some(dropped_oid) if dropped_oid == target_oid => {
                    return Ok(drop_out.trim().to_string());
                }
                Some(wrong_oid) => {
                    let known_msg = entries
                        .iter()
                        .find(|(o, _)| o == wrong_oid)
                        .map(|(_, m)| m.as_str());
                    self.restore_single_stash_entry(wrong_oid, known_msg)?;
                    continue;
                }
                None => {
                    let after = self.list_stash_oid_msg_entries();
                    if !after.iter().any(|(o, _)| o == target_oid) {
                        return Ok(drop_out.trim().to_string());
                    }
                    initial_entries = Some(after);
                }
            }
        }
        Err(HedgehogError::InvalidOperation(
            "Stash list changed concurrently while dropping stash. Refresh and check your stash list.".into(),
        ))
    }

    pub fn stash_pop(&self, index: usize) -> Result<String> {
        let _lock = self.acquire_stash_lock()?;
        let stash_oid = self.resolve_stash_oid(index)?;
        self.check_stash_ignored_file_conflicts(&stash_oid)?;
        let out = self.run_git(&["stash", "apply", &stash_oid])?;
        self.drop_stash_by_oid(&stash_oid, index)?;
        Ok(out)
    }

    pub fn stash_pop_checked(&self, index: usize, expected_oid: &str) -> Result<String> {
        let _lock = self.acquire_stash_lock()?;
        let stash_oid = self.verify_stash_oid(index, expected_oid)?;
        self.check_stash_ignored_file_conflicts(&stash_oid)?;
        let out = self.run_git(&["stash", "apply", &stash_oid])?;
        self.drop_stash_by_oid(&stash_oid, index)?;
        Ok(out)
    }

    pub fn stash_apply(&self, index: usize) -> Result<String> {
        let _lock = self.acquire_stash_lock()?;
        let stash_oid = self.resolve_stash_oid(index)?;
        self.check_stash_ignored_file_conflicts(&stash_oid)?;
        self.run_git(&["stash", "apply", &stash_oid])
    }

    pub fn stash_apply_checked(&self, index: usize, expected_oid: &str) -> Result<String> {
        let _lock = self.acquire_stash_lock()?;
        let stash_oid = self.verify_stash_oid(index, expected_oid)?;
        self.check_stash_ignored_file_conflicts(&stash_oid)?;
        self.run_git(&["stash", "apply", &stash_oid])
    }

    pub fn stash_drop(&self, index: usize) -> Result<String> {
        let _lock = self.acquire_stash_lock()?;
        if let Some(outcome) = self.try_drop_stash_in_files_backend(FilesStashSelector::ByIndex(index))? {
            return match outcome {
                FilesStashDropOutcome::Dropped(msg) => Ok(msg),
                FilesStashDropOutcome::AlreadyGone => Ok(String::new()),
                FilesStashDropOutcome::SoleEntry(oid) => self.drop_stash_by_oid(&oid, index),
            };
        }
        let entries = self.list_stash_oid_msg_entries();
        let stash_oid = entries.get(index).map(|(o, _)| o.clone()).ok_or_else(|| {
            HedgehogError::InvalidOperation(format!("Stash entry stash@{{{index}}} not found"))
        })?;
        self.drop_stash_by_oid_with_snapshot(&stash_oid, index, Some(entries))
    }

    pub fn stash_drop_checked(&self, index: usize, expected_oid: &str) -> Result<String> {
        let _lock = self.acquire_stash_lock()?;
        let expected = expected_oid.trim();
        if let Some(outcome) = self.try_drop_stash_in_files_backend(FilesStashSelector::CheckedIndex {
            index,
            expected_oid: expected,
        })? {
            return match outcome {
                FilesStashDropOutcome::Dropped(msg) => Ok(msg),
                FilesStashDropOutcome::AlreadyGone => Ok(String::new()),
                FilesStashDropOutcome::SoleEntry(oid) => self.drop_stash_by_oid(&oid, index),
            };
        }
        let entries = self.list_stash_oid_msg_entries();
        let actual = entries.get(index).map(|(o, _)| o.as_str());
        if actual != Some(expected) {
            return Err(HedgehogError::InvalidOperation(
                "Stash list changed since it was selected. Refresh and try again.".into(),
            ));
        }
        self.drop_stash_by_oid_with_snapshot(expected, index, Some(entries))
    }

    // --- Submodules, Worktrees, LFS, Hooks, Blame ---

    pub(crate) fn has_submodule_markers(&self) -> bool {
        if self.repo_path.join(".gitmodules").is_file()
            || self.git_common_dir.join("modules").is_dir()
            || self.git_dir.join("modules").is_dir()
        {
            return true;
        }
        std::fs::read_to_string(self.git_common_dir.join("config"))
            .is_ok_and(|cfg| cfg.contains("[submodule "))
    }

    pub fn list_submodules(&self) -> Result<Vec<SubmoduleInfo>> {
        // Avoid spawning slow `git submodule status` (~500ms on Windows) in repos with no submodules.
        if !self.has_submodule_markers() {
            return Ok(Vec::new());
        }
        let out = self.run_git(&["submodule", "status"]).unwrap_or_default();
        // Parse `.gitmodules` in one pass (mapping path -> url) instead of N sequential git spawns.
        let mut path_to_url: HashMap<String, String> = HashMap::new();
        if let Ok(cfg) = self.run_git(&["config", "--file", ".gitmodules", "--list"]) {
            let mut name_to_path: HashMap<String, String> = HashMap::new();
            let mut name_to_url: HashMap<String, String> = HashMap::new();
            for line in cfg.lines() {
                if let Some((k, v)) = line.split_once('=')
                    && let Some(rest) = k.strip_prefix("submodule.")
                {
                    if let Some(name) = rest.strip_suffix(".path") {
                        name_to_path.insert(name.to_string(), v.trim().to_string());
                    } else if let Some(name) = rest.strip_suffix(".url") {
                        name_to_url.insert(name.to_string(), v.trim().to_string());
                    }
                }
            }
            for (name, path) in name_to_path {
                if let Some(url) = name_to_url.get(&name) {
                    path_to_url.insert(path, url.clone());
                }
            }
        }

        let mut res = Vec::new();
        for line in out.lines() {
            if line.len() < 42 {
                continue;
            }
            let status_char = line.chars().next().unwrap_or(' ');
            let rest = &line[1..];
            let Some((oid, after_oid)) = rest.split_once(' ') else {
                continue;
            };
            // Preserve submodule paths containing spaces; strip optional trailing " (describe)" suffix.
            let path = match after_oid.rsplit_once(" (") {
                Some((p, desc)) if desc.ends_with(')') => p.trim(),
                _ => after_oid.trim(),
            }
            .to_string();
            let url = path_to_url.get(&path).cloned();
            res.push(SubmoduleInfo {
                name: path.clone(),
                path,
                oid: oid.to_string(),
                status_char,
                url,
            });
        }
        Ok(res)
    }

    pub fn submodule_update_init(&self) -> Result<String> {
        self.run_git_network(&["submodule", "update", "--init", "--recursive"])
    }

    pub fn list_worktrees(&self) -> Result<Vec<WorktreeInfo>> {
        let out = self.run_git(&["worktree", "list", "--porcelain"])?;
        let mut worktrees = Vec::new();
        let mut path = PathBuf::new();
        let mut head_oid = String::new();
        let mut branch: Option<String> = None;
        let mut is_bare = false;
        let mut is_detached = false;
        let mut is_locked = false;

        for line in out.lines().chain(std::iter::once("")) {
            if line.is_empty() {
                if !path.as_os_str().is_empty() {
                    let is_main = worktrees.is_empty();
                    worktrees.push(WorktreeInfo {
                        path: std::mem::take(&mut path),
                        head_oid: std::mem::take(&mut head_oid),
                        branch: branch.take(),
                        is_bare,
                        is_detached,
                        is_locked,
                        is_main,
                    });
                    is_bare = false;
                    is_detached = false;
                    is_locked = false;
                }
            } else if let Some(p) = line.strip_prefix("worktree ") {
                path = PathBuf::from(p);
            } else if let Some(h) = line.strip_prefix("HEAD ") {
                head_oid = h.to_string();
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if line == "bare" {
                is_bare = true;
            } else if line == "detached" {
                is_detached = true;
            } else if line.starts_with("locked") {
                is_locked = true;
            }
        }
        Ok(worktrees)
    }

    pub fn add_worktree(&self, path: &Path, branch: &str, create_branch: bool) -> Result<String> {
        validate_non_flag(branch, "branch name")?;
        let p = path.to_string_lossy().to_string();
        validate_non_flag(&p, "worktree path")?;
        if create_branch {
            self.run_git(&["worktree", "add", "-b", branch, "--", &p])
        } else {
            self.run_git(&["worktree", "add", "--", &p, branch])
        }
    }

    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<String> {
        let p = path.to_string_lossy().to_string();
        if force {
            self.run_git(&["worktree", "remove", "--force", "--", &p])
        } else {
            // Resolve relative paths against `self.repo_path` (matching `git worktree remove`
            // semantics) and fail CLOSED if inspecting ignored files fails.
            let resolved = if path.is_absolute() {
                path.to_path_buf()
            } else {
                self.repo_path.join(path)
            };
            if resolved.is_dir() {
                let mut cmd = base_command(&self.git_binary);
                cmd.current_dir(&resolved).env("GIT_TERMINAL_PROMPT", "0").args([
                    "ls-files",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                    "-z",
                ]);
                let output = cmd.output().map_err(|e| {
                    HedgehogError::InvalidOperation(format!(
                        "Cannot verify ignored local files in worktree before removing: {e}. Use --force to remove anyway."
                    ))
                })?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    return Err(HedgehogError::InvalidOperation(format!(
                        "Cannot verify ignored local files in worktree before removing ({stderr}). Use --force to remove anyway."
                    )));
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                let ignored: Vec<&str> = stdout.split('\0').filter(|s| !s.is_empty()).collect();
                if !ignored.is_empty() {
                    let shown: Vec<&str> = ignored.iter().copied().take(5).collect();
                    let suffix = if ignored.len() > 5 {
                        format!(" (+{} more)", ignored.len() - 5)
                    } else {
                        String::new()
                    };
                    return Err(HedgehogError::InvalidOperation(format!(
                        "Worktree contains ignored local file(s) that would be permanently deleted: {}{suffix}. Back them up or use --force to remove anyway.",
                        shown.join(", ")
                    )));
                }
            }
            self.run_git(&["worktree", "remove", "--", &p])
        }
    }

    pub(crate) fn has_lfs_markers(&self) -> bool {
        if self.git_common_dir.join("lfs").is_dir()
            || self.git_dir.join("lfs").is_dir()
            || self.repo_path.join(".lfsconfig").is_file()
        {
            return true;
        }
        for attr_path in [
            self.repo_path.join(".gitattributes"),
            self.git_common_dir.join("info").join("attributes"),
        ] {
            if std::fs::read_to_string(&attr_path).is_ok_and(|s| s.contains("filter=lfs")) {
                return true;
            }
        }
        if std::fs::read_to_string(self.git_common_dir.join("config"))
            .is_ok_and(|cfg| cfg.contains("[lfs") || cfg.contains("[filter \"lfs\"]"))
        {
            return true;
        }
        for hook in ["pre-push", "post-checkout", "post-merge"] {
            if std::fs::read_to_string(self.git_common_dir.join("hooks").join(hook))
                .is_ok_and(|s| s.contains("git-lfs"))
            {
                return true;
            }
        }
        // Check tracked subdirectory `.gitattributes` via index-only `ls-files --cached` (~5ms,
        // never walks the worktree). Use `run_git` (not `file_command`) so `:(glob)` is honored.
        if let Ok(out) = self.run_git(&["ls-files", "--cached", "-z", "--", ":(glob)**/.gitattributes"]) {
            for rel in out
                .split('\0')
                .filter(|s| !s.is_empty() && *s != ".gitattributes")
            {
                if std::fs::read_to_string(self.repo_path.join(rel)).is_ok_and(|s| s.contains("filter=lfs")) {
                    return true;
                }
            }
        }
        false
    }

    pub fn list_lfs_files(&self) -> Result<Vec<LfsFileInfo>> {
        // Avoid spawning slow `git lfs ls-files` (~450ms on Windows) when LFS is not installed or used.
        if !is_git_lfs_installed(&self.git_binary) || !self.has_lfs_markers() {
            return Ok(Vec::new());
        }
        let out = self.run_git(&["lfs", "ls-files"]).unwrap_or_default();
        let mut files = Vec::new();
        for line in out.lines() {
            // Format: "<short_oid> * <path>" or "<short_oid> - <path>"
            let parts: Vec<&str> = line.splitn(3, ' ').collect();
            if parts.len() == 3 {
                files.push(LfsFileInfo {
                    oid: parts[0].to_string(),
                    downloaded: parts[1] == "*",
                    path: parts[2].to_string(),
                });
            }
        }
        Ok(files)
    }

    pub fn lfs_pull(&self) -> Result<String> {
        self.run_git_network(&["lfs", "pull"])
    }

    pub fn lfs_track(&self, pattern: &str) -> Result<String> {
        validate_non_flag(pattern, "LFS pattern")?;
        self.run_git(&["lfs", "track", "--", pattern])
    }

    pub fn list_hooks(&self) -> Result<Vec<HookInfo>> {
        // Resolve hooks path through Git so linked worktrees, submodules, and `core.hooksPath` work.
        let hooks_dir = self
            .run_git(&["rev-parse", "--git-path", "hooks"])
            .map(|s| {
                let p = PathBuf::from(s.trim_end_matches(['\r', '\n']));
                if p.is_absolute() {
                    p
                } else {
                    self.repo_path.join(p)
                }
            })
            .unwrap_or_else(|_| self.repo_path.join(".git").join("hooks"));
        let mut hooks = Vec::new();
        if let Ok(entries) = std::fs::read_dir(hooks_dir) {
            for entry in entries.flatten() {
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                #[cfg(unix)]
                let enabled = {
                    use std::os::unix::fs::PermissionsExt;
                    !name.ends_with(".sample") && (meta.permissions().mode() & 0o111 != 0)
                };
                #[cfg(not(unix))]
                let enabled = !name.ends_with(".sample");
                hooks.push(HookInfo {
                    name,
                    enabled,
                    path: entry.path(),
                });
            }
        }
        hooks.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(hooks)
    }

    pub fn blame_file(&self, path: &str) -> Result<Vec<BlameLine>> {
        // Porcelain emits 4–12 metadata lines per unique commit, so bound by actual source lines
        // (250k) and 32 MiB stdout rather than letting porcelain headers hit the line ceiling early.
        let bytes = self.run_git_bytes_limited(
            &["blame", "--porcelain", "--", path],
            MAX_PREVIEW_BYTES * 2,
            "Blame output exceeds 32 MiB limit. Use Git in the terminal to inspect it.",
        )?;
        let out = String::from_utf8_lossy(&bytes);
        let mut authors = HashMap::<String, (String, i64)>::new();
        let mut result = Vec::new();
        let mut oid = String::new();
        let mut author = String::new();
        let mut timestamp = 0i64;
        let mut line_no = 0usize;

        for line in out.lines() {
            if let Some(content) = line.strip_prefix('\t') {
                if result.len() >= MAX_PREVIEW_LINES {
                    return Err(HedgehogError::InvalidOperation(
                        "Blame exceeds 250,000 source lines. Use Git in the terminal to inspect it.".into(),
                    ));
                }
                if !authors.contains_key(&oid) {
                    authors.insert(oid.clone(), (author.clone(), timestamp));
                }
                result.push(BlameLine {
                    short_oid: oid.chars().take(7).collect(),
                    oid: oid.clone(),
                    author: author.clone(),
                    timestamp,
                    line_no,
                    content: content.to_string(),
                });
            } else if let Some(a) = line.strip_prefix("author ") {
                author = a.to_string();
            } else if let Some(t) = line.strip_prefix("author-time ") {
                timestamp = t.parse().unwrap_or(0);
            } else if line.len() >= 40 && line.as_bytes()[..40].iter().all(|b| b.is_ascii_hexdigit()) {
                let mut parts = line.split_whitespace();
                oid = parts.next().unwrap_or("").to_string();
                (author, timestamp) = authors.get(&oid).cloned().unwrap_or_default();
                let _orig_ln = parts.next();
                line_no = parts
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(result.len() + 1);
            }
        }
        Ok(result)
    }

    /// Accept only existing, regular files within this worktree. Never follow
    /// a symlink (even an intermediate directory) into another location.
    pub fn working_file_path(&self, rel_path: &str) -> Result<PathBuf> {
        checked_working_file_path(&self.repo_path, rel_path)
    }

    pub fn read_working_file(&self, rel_path: &str) -> Result<String> {
        let bytes = read_preview(std::fs::File::open(self.working_file_path(rel_path)?)?)?;
        let content = String::from_utf8(bytes)
            .map_err(|_| HedgehogError::InvalidOperation("File is not UTF-8".into()))?;
        if content.contains('\0') {
            return Err(HedgehogError::InvalidOperation("Binary file".into()));
        }
        Ok(content)
    }

    /// Atomically verifies that `rel_path` on disk still exactly matches `expected_original`
    /// and writes `content` while holding an exclusive handle/lock so concurrent external edits
    /// can never be silently clobbered (eliminating the read -> sync -> rename TOCTOU race).
    /// Returns `Ok(true)` if written, `Ok(false)` if the file changed, is binary/non-UTF-8,
    /// or is exclusively locked by another process.
    pub fn save_working_file_if_unchanged(
        &self,
        rel_path: &str,
        expected_original: &str,
        content: &str,
    ) -> Result<bool> {
        if content.contains('\0') {
            return Err(HedgehogError::InvalidOperation("Binary content".into()));
        }
        let target = self.working_file_path(rel_path)?;
        let initial_meta = std::fs::symlink_metadata(&target)?;
        if initial_meta.file_type().is_symlink() || !initial_meta.is_file() {
            return Err(HedgehogError::InvalidOperation(
                "Only regular files can be edited".into(),
            ));
        }
        if initial_meta.permissions().readonly() {
            return Err(HedgehogError::InvalidOperation("The file is read-only".into()));
        }

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let mut file = match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&target)
            {
                Ok(f) => f,
                Err(e)
                    if e.kind() == std::io::ErrorKind::PermissionDenied
                        || matches!(e.raw_os_error(), Some(32) | Some(33)) =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            };
            if file.metadata()?.permissions().readonly() {
                return Err(HedgehogError::InvalidOperation("The file is read-only".into()));
            }
            let bytes = match read_preview(&mut file) {
                Ok(b) => b,
                Err(_) => return Ok(false),
            };
            let Ok(existing) = String::from_utf8(bytes) else {
                return Ok(false);
            };
            if existing.contains('\0') || existing != expected_original {
                return Ok(false);
            }
            file.seek(SeekFrom::Start(0))?;
            file.write_all(content.as_bytes())?;
            file.set_len(content.len() as u64)?;
            file.sync_all()?;
            Ok(true)
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mut file = std::fs::OpenOptions::new().read(true).write(true).open(&target)?;
            file.lock()?;
            let fd_meta = file.metadata()?;
            if fd_meta.permissions().readonly() {
                return Err(HedgehogError::InvalidOperation("The file is read-only".into()));
            }
            let path_meta = std::fs::symlink_metadata(&target)?;
            if path_meta.file_type().is_symlink()
                || path_meta.dev() != fd_meta.dev()
                || path_meta.ino() != fd_meta.ino()
            {
                return Ok(false);
            }
            let bytes = match read_preview(&mut file) {
                Ok(b) => b,
                Err(_) => return Ok(false),
            };
            let Ok(existing) = String::from_utf8(bytes) else {
                return Ok(false);
            };
            if existing.contains('\0') || existing != expected_original {
                return Ok(false);
            }
            let path_meta2 = std::fs::symlink_metadata(&target)?;
            if path_meta2.file_type().is_symlink()
                || path_meta2.dev() != fd_meta.dev()
                || path_meta2.ino() != fd_meta.ino()
            {
                return Ok(false);
            }
            file.seek(SeekFrom::Start(0))?;
            file.write_all(content.as_bytes())?;
            file.set_len(content.len() as u64)?;
            file.sync_all()?;
            Ok(true)
        }
    }

    pub fn write_working_file(&self, rel_path: &str, content: &str) -> Result<()> {
        let existing = self.read_working_file(rel_path)?;
        if !self.save_working_file_if_unchanged(rel_path, &existing, content)? {
            return Err(HedgehogError::InvalidOperation(
                "File changed or locked by another program while writing".into(),
            ));
        }
        Ok(())
    }

    /// Set the commit identity for this repository only.
    pub fn configure_identity(&self, name: &str, email: &str) -> Result<()> {
        let name = name.trim();
        let email = email.trim();
        if [name, email]
            .iter()
            .any(|s| s.is_empty() || s.contains(['<', '>']) || s.chars().any(char::is_control))
            || email.chars().any(char::is_whitespace)
            || !email.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty() && !domain.is_empty() && !domain.contains('@')
            })
        {
            return Err(HedgehogError::InvalidOperation(
                "Enter a name and email address".into(),
            ));
        }
        let previous = self.run_git(&["config", "--local", "--get", "user.name"]).ok();
        self.run_git(&["config", "--local", "user.name", name])?;
        if let Err(e) = self.run_git(&["config", "--local", "user.email", email]) {
            // Git may reject a multi-valued key. Roll back only our own value.
            let rollback = if let Some(old) = previous {
                self.run_git(&[
                    "config",
                    "--local",
                    "--fixed-value",
                    "user.name",
                    old.trim_end_matches(['\r', '\n']),
                    name,
                ])
            } else {
                self.run_git(&["config", "--local", "--fixed-value", "--unset", "user.name", name])
            };
            if rollback.is_err() {
                return Err(HedgehogError::InvalidOperation(format!(
                    "Could not restore user.name after email update failed: {e}"
                )));
            }
            return Err(e);
        }
        Ok(())
    }

    pub fn configure_signing(&self, enable: bool, format: &str, key: Option<&str>) -> Result<()> {
        let fmt = format.trim().to_ascii_lowercase();
        if !matches!(fmt.as_str(), "openpgp" | "ssh" | "x509") {
            return Err(HedgehogError::InvalidOperation(
                "Signing format must be openpgp, ssh, or x509".into(),
            ));
        }
        if let Some(k) = key.filter(|s| !s.trim().is_empty())
            && k.chars().any(char::is_control)
        {
            return Err(HedgehogError::InvalidOperation("Invalid signing key".into()));
        }
        self.run_git(&[
            "config",
            "--local",
            "commit.gpgsign",
            if enable { "true" } else { "false" },
        ])?;
        self.run_git(&["config", "--local", "gpg.format", &fmt])?;
        if let Some(k) = key.map(str::trim).filter(|s| !s.is_empty()) {
            self.run_git(&["config", "--local", "user.signingkey", k])?;
        }
        Ok(())
    }
}

const MAX_PREVIEW_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PREVIEW_LINES: usize = 250_000;
const MAX_CLOUD_PATCH_BYTES: u64 = 4 * 1024 * 1024;
const RAW_PATCH_BASE64_HEADER: &str = "HEDGEHOG-RAW-PATCH-BASE64-V1\n";

/// Lightweight O(1) metadata for rendering Cloud Patch cards without decoding Base64 payloads
/// or scanning lines on every paint frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloudPatchSummary {
    pub approx_bytes: usize,
    pub was_raw_encoded: bool,
}

/// Decoded on-demand preview for a single expanded Cloud Patch card.
#[derive(Debug, Clone, Default)]
pub struct CloudPatchPreview {
    pub lines: std::sync::Arc<[String]>,
    pub total_lines: usize,
    pub was_raw_encoded: bool,
    pub truncated: bool,
}

/// Computes O(1) Cloud Patch card metadata without decoding Base64 or counting lines.
pub fn summarize_cloud_patch(patch: &str) -> CloudPatchSummary {
    if let Some(encoded) = patch.strip_prefix(RAW_PATCH_BASE64_HEADER) {
        let b64_len = encoded.trim_end().len();
        CloudPatchSummary {
            approx_bytes: (b64_len / 4) * 3,
            was_raw_encoded: true,
        }
    } else {
        CloudPatchSummary {
            approx_bytes: patch.len(),
            was_raw_encoded: false,
        }
    }
}

/// Cap each preview line and total preview payload so a 4 MiB minified single-line patch
/// never duplicates megabytes of text into memory or stalls UI text shaping.
const MAX_CLOUD_PATCH_PREVIEW_LINE_BYTES: usize = 512;
const MAX_CLOUD_PATCH_PREVIEW_TOTAL_BYTES: usize = 64 * 1024;

fn truncate_preview_line(line: &str, max_bytes: usize) -> (String, bool) {
    if line.len() <= max_bytes {
        return (line.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + 20);
    out.push_str(&line[..end]);
    out.push_str(" ... (truncated)");
    (out, true)
}

/// Decodes a single Cloud Patch lazily (intended for a background worker thread when expanded).
/// Truncates oversized single lines and bounds total preview bytes so multi-megabyte minified
/// patches never clone or shape the entire string.
pub fn build_cloud_patch_preview(patch: &str, max_lines: usize) -> CloudPatchPreview {
    let (decoded, was_raw_encoded) = decode_patch_for_preview(patch);
    let mut lines = Vec::with_capacity(max_lines.min(256));
    let mut total_lines = 0usize;
    let mut total_bytes = 0usize;
    let mut truncated = false;
    for line in decoded.lines() {
        total_lines += 1;
        if lines.len() < max_lines && total_bytes < MAX_CLOUD_PATCH_PREVIEW_TOTAL_BYTES {
            let remaining = MAX_CLOUD_PATCH_PREVIEW_TOTAL_BYTES - total_bytes;
            let limit = MAX_CLOUD_PATCH_PREVIEW_LINE_BYTES.min(remaining.max(64));
            let (snippet, line_cut) = truncate_preview_line(line, limit);
            total_bytes = total_bytes.saturating_add(snippet.len());
            if line_cut {
                truncated = true;
            }
            lines.push(snippet);
        } else {
            truncated = true;
        }
    }
    CloudPatchPreview {
        truncated,
        lines: lines.into(),
        total_lines,
        was_raw_encoded,
    }
}

fn normalize_tag_full_ref(tag_ref_or_name: &str) -> Result<String> {
    validate_non_flag(tag_ref_or_name, "tag name")?;
    let trimmed = tag_ref_or_name.trim();
    if let Some(rest) = trimmed.strip_prefix("refs/tags/") {
        if rest.is_empty() {
            return Err(HedgehogError::InvalidOperation("Invalid tag reference".into()));
        }
        Ok(trimmed.to_string())
    } else if trimmed.starts_with("refs/") {
        Err(HedgehogError::InvalidOperation(
            "Expected a tag reference under refs/tags/".into(),
        ))
    } else {
        Ok(format!("refs/tags/{trimmed}"))
    }
}

/// Decodes a stored patch for human-readable UI preview (returns `(preview_text, was_raw_encoded)`).
pub fn decode_patch_for_preview(patch: &str) -> (std::borrow::Cow<'_, str>, bool) {
    if let Some(encoded) = patch.strip_prefix(RAW_PATCH_BASE64_HEADER)
        && let Ok(raw) = decode_base64(encoded)
    {
        return (
            std::borrow::Cow::Owned(String::from_utf8_lossy(&raw).into_owned()),
            true,
        );
    }
    (std::borrow::Cow::Borrowed(patch), false)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let mut vals = Vec::with_capacity(input.len());
    let mut pad = 0usize;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            pad += 1;
            vals.push(0u8);
            continue;
        }
        if pad > 0 {
            return Err(HedgehogError::Parse("Invalid base64 patch padding".into()));
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(HedgehogError::Parse("Invalid base64 patch character".into())),
        };
        vals.push(v);
    }
    if !vals.len().is_multiple_of(4) || pad > 2 {
        return Err(HedgehogError::Parse("Invalid base64 patch length".into()));
    }
    let mut out = Vec::with_capacity((vals.len() / 4) * 3);
    let (chunks, _) = vals.as_chunks::<4>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        let n = ((chunk[0] as u32) << 18)
            | ((chunk[1] as u32) << 12)
            | ((chunk[2] as u32) << 6)
            | (chunk[3] as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        if !is_last || pad < 2 {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if !is_last || pad == 0 {
            out.push((n & 0xFF) as u8);
        }
    }
    Ok(out)
}

pub(crate) fn read_preview(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(MAX_PREVIEW_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PREVIEW_BYTES
        || bytes
            .split_inclusive(|b| *b == b'\n')
            .nth(MAX_PREVIEW_LINES)
            .is_some()
    {
        return Err(HedgehogError::InvalidOperation(
            "Preview exceeds 16 MiB or 250,000 lines of output. Use Git in the terminal to inspect it."
                .into(),
        ));
    }
    Ok(bytes)
}

fn is_git_dir_component(name: &std::ffi::OsStr) -> bool {
    let s = name.to_string_lossy();
    // Guard both `.git` and Windows NTFS trailing dots/spaces (e.g. `.git.`)
    let trimmed = s.trim_end_matches(['.', ' ']);
    trimmed.eq_ignore_ascii_case(".git")
}

fn validate_remote_inputs(name: &str, url: &str) -> Result<()> {
    let embedded_credentials = url.split_once("://").is_some_and(|(scheme, rest)| {
        let host = rest.split('/').next().unwrap_or_default();
        host.split_once('@').is_some_and(|(user, _)| {
            user.contains(':') || scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
        })
    });
    if [name, url]
        .iter()
        .any(|v| v.is_empty() || v.starts_with('-') || v.chars().any(char::is_control))
        || name == "."
        || embedded_credentials
    {
        return Err(HedgehogError::InvalidOperation(
            "Enter a remote name and a URL without embedded credentials".into(),
        ));
    }
    Ok(())
}

fn escape_git_config_regex(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        if matches!(
            ch,
            '\\' | '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn validate_non_flag(value: &str, label: &str) -> Result<()> {
    if value.contains(['\0', '\r', '\n']) {
        return Err(HedgehogError::InvalidOperation(format!("Invalid {label}")));
    }
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err(HedgehogError::InvalidOperation(format!("Invalid {label}")));
    }
    Ok(())
}

fn is_git_lfs_installed(git_binary: &Path) -> bool {
    *LFS_INSTALLED.get_or_init(|| {
        let mut cmd = base_command(git_binary);
        cmd.args(["lfs", "version"]);
        cmd.output().map(|o| o.status.success()).unwrap_or(false)
    })
}

fn ensure_safe_destination_parent(root: &Path, rel_path: &str) -> Result<()> {
    let invalid = || HedgehogError::InvalidOperation(format!("Invalid recovery destination: {rel_path}"));
    let components: Vec<_> = Path::new(rel_path).components().collect();
    if components.is_empty() {
        return Err(invalid());
    }
    let mut cur = root.to_path_buf();
    for (idx, component) in components.iter().enumerate() {
        let std::path::Component::Normal(name) = component else {
            return Err(invalid());
        };
        if is_git_dir_component(name) {
            return Err(invalid());
        }
        cur.push(name);
        let is_last = idx + 1 == components.len();
        if !is_last {
            if cur.symlink_metadata().is_ok() {
                let meta = cur.symlink_metadata()?;
                if meta.is_symlink() || !meta.is_dir() {
                    return Err(invalid());
                }
            } else {
                std::fs::create_dir(&cur)?;
            }
        }
    }
    Ok(())
}

fn cleanup_empty_parents(mut dir: Option<&Path>, stop_at: &Path) {
    while let Some(d) = dir {
        if d == stop_at || !d.starts_with(stop_at) {
            break;
        }
        if std::fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

pub(crate) fn checked_working_file_path(root: &Path, rel_path: &str) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    let invalid = || HedgehogError::InvalidOperation(format!("Unsafe worktree file: {rel_path}"));
    for component in Path::new(rel_path).components() {
        let std::path::Component::Normal(name) = component else {
            return Err(invalid());
        };
        if is_git_dir_component(name) {
            return Err(invalid());
        }
        path.push(name);
        if path.symlink_metadata()?.is_symlink() {
            return Err(invalid());
        }
    }
    let canon_root = root.canonicalize()?;
    let canon_path = path.canonicalize()?;
    let Ok(canon_rel) = canon_path.strip_prefix(&canon_root) else {
        return Err(invalid());
    };
    // Also reject any canonicalized component named `.git` (blocks Windows 8.3 short names & trailing dots)
    for comp in canon_rel.components() {
        if let std::path::Component::Normal(name) = comp
            && is_git_dir_component(name)
        {
            return Err(invalid());
        }
    }
    if !path.is_file() {
        return Err(invalid());
    }
    Ok(path)
}

pub(crate) fn base_command(git_binary: &Path) -> Command {
    let mut cmd = Command::new(git_binary);
    // Strip inherited Git repository-override variables so an outer shell/IDE/hook with
    // `GIT_DIR` or `GIT_INDEX_FILE` set can never redirect Git commands to another repository.
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_PREFIX",
        "GIT_SUPER_PREFIX",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_ICASE_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_LITERAL_PATHSPECS",
    ] {
        cmd.env_remove(var);
    }
    // Keep Git's messages in English across all OS locales without forcing `LC_CTYPE=C`
    // (which would break UTF-8 hooks, GPG/pinentry, and Unicode `--regexp-ignore-case` search).
    cmd.env_remove("LC_ALL")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C");
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn exec_checked(cmd: Command, label: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&exec_checked_bytes(cmd, label)?).into_owned())
}

fn exec_checked_bytes(mut cmd: Command, label: &str) -> Result<Vec<u8>> {
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(HedgehogError::GitCommandFailed {
            command: label.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(output.stdout)
}

pub fn detect_git_binary() -> Result<PathBuf> {
    let candidate = PathBuf::from("git");
    let mut cmd = base_command(&candidate);
    cmd.arg("--version");
    if cmd.output().map(|o| o.status.success()).unwrap_or(false) {
        return Ok(candidate);
    }
    Err(HedgehogError::GitNotFound)
}

fn parse_track_counts(track: &str) -> (usize, usize) {
    let mut ahead = 0;
    let mut behind = 0;
    let inner = track.trim().trim_matches(|c| c == '[' || c == ']');
    for part in inner.split(',') {
        let p = part.trim();
        if let Some(n) = p.strip_prefix("ahead ") {
            ahead = n.trim().parse().unwrap_or(0);
        } else if let Some(n) = p.strip_prefix("behind ") {
            behind = n.trim().parse().unwrap_or(0);
        }
    }
    (ahead, behind)
}

fn char_to_change_kind(c: char) -> FileChangeKind {
    match c {
        'A' => FileChangeKind::Added,
        'M' => FileChangeKind::Modified,
        'D' => FileChangeKind::Deleted,
        'R' => FileChangeKind::Renamed,
        'C' => FileChangeKind::Copied,
        'T' => FileChangeKind::TypeChanged,
        'U' => FileChangeKind::Unmerged,
        _ => FileChangeKind::Modified,
    }
}

struct TempObjDir(PathBuf);

impl Drop for TempObjDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct StashLockGuard(PathBuf);

impl Drop for StashLockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct FileLockGuard {
    path: PathBuf,
    armed: bool,
}

impl FileLockGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

enum FilesStashSelector<'a> {
    ByIndex(usize),
    CheckedIndex { index: usize, expected_oid: &'a str },
    ByOid { target_oid: &'a str, min_index: usize },
}

enum FilesStashDropOutcome {
    Dropped(String),
    AlreadyGone,
    SoleEntry(String),
}

/// Atomically renames `from` over `to`, retrying briefly on Windows sharing violations when a
/// concurrent reader (e.g. `git stash list`) temporarily holds the destination open.
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    for attempt in 0..10 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e)
                if cfg!(target_os = "windows")
                    && (e.kind() == std::io::ErrorKind::PermissionDenied
                        || matches!(e.raw_os_error(), Some(5) | Some(32) | Some(33)))
                    && attempt + 1 < 10 =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
    std::fs::rename(from, to)
}

#[derive(Clone, Copy)]
struct MergeRenameConfig {
    dir_renames_enabled: bool,
    rename_limit: u32,
}

/// Returns `true` strictly when `git merge-tree --write-tree` is unsupported by the installed
/// Git version (exit code 129 / usage error on Git < 2.38 such as Ubuntu 22.04's Git 2.34.1),
/// distinguishing missing CLI support from real repository or I/O errors (which must fail closed).
fn is_merge_tree_unsupported(output: &std::process::Output) -> bool {
    if output.status.code() == Some(129) {
        return true;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.contains("unknown option") || stderr.contains("usage: git merge-tree")
}

/// Parses Git integer configuration values including optional sign, hex (`0x`), octal (`0`),
/// and unit suffixes (`k`/`m`/`g`, case-insensitive), matching Git's `git_parse_signed`.
fn parse_git_config_int(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let (digits, mult): (&str, i128) = match rest.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&rest[..rest.len() - 1], 1024),
        Some(b'm' | b'M') => (&rest[..rest.len() - 1], 1024 * 1024),
        Some(b'g' | b'G') => (&rest[..rest.len() - 1], 1024 * 1024 * 1024),
        _ => (rest, 1),
    };
    if digits.is_empty() {
        return None;
    }
    let base_val: i128 = if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        i128::from_str_radix(hex, 16).ok()?
    } else if digits.len() > 1 && digits.starts_with('0') {
        i128::from_str_radix(&digits[1..], 8).ok()?
    } else {
        digits.parse::<i128>().ok()?
    };
    let scaled = base_val.saturating_mul(mult);
    let signed = if neg { -scaled } else { scaled };
    Some(signed.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

#[derive(Debug, Clone)]
pub(crate) enum RebaseResumeStep {
    ApplyCommit(String),
    Label(String),
    Reset(String),
    Merge(Vec<String>),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PendingRebasePlan {
    pub(crate) steps: Vec<RebaseResumeStep>,
    pub(crate) extra_paths: Vec<String>,
    pub(crate) initial_labels: HashMap<String, String>,
    pub(crate) autostash_oid: Option<String>,
}

/// O((M + C) * depth) prefix-set index for detecting exact, ancestor, and descendant path
/// collisions against unresolved merge conflicts (replaces O(M * C) pairwise scanning which took
/// ~4s on 5,000 staged x 5,000 conflicted paths; now completes in ~2ms with zero per-lookup
/// heap allocations for ASCII lowercase paths).
struct ConflictPathIndex {
    exact: std::collections::HashSet<String>,
    ancestors: std::collections::HashSet<String>,
    case_insensitive: bool,
}

impl ConflictPathIndex {
    fn normalize<'a>(path: &'a str, case_insensitive: bool) -> std::borrow::Cow<'a, str> {
        let trimmed = path.trim_end_matches('/');
        if !case_insensitive {
            std::borrow::Cow::Borrowed(trimmed)
        } else if trimmed.is_ascii() {
            if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
                std::borrow::Cow::Owned(trimmed.to_ascii_lowercase())
            } else {
                std::borrow::Cow::Borrowed(trimmed)
            }
        } else {
            std::borrow::Cow::Owned(trimmed.to_lowercase())
        }
    }

    fn new<'a>(paths: impl IntoIterator<Item = &'a str>, case_insensitive: bool) -> Self {
        let mut exact = std::collections::HashSet::new();
        let mut ancestors = std::collections::HashSet::new();
        for raw in paths {
            let norm = Self::normalize(raw, case_insensitive);
            if norm.is_empty() || exact.contains(norm.as_ref()) {
                continue;
            }
            let mut pos = norm.rfind('/');
            while let Some(idx) = pos {
                let prefix = &norm[..idx];
                if !ancestors.insert(prefix.to_string()) {
                    break;
                }
                pos = prefix.rfind('/');
            }
            exact.insert(norm.into_owned());
        }
        Self {
            exact,
            ancestors,
            case_insensitive,
        }
    }

    /// Returns `true` if `candidate` equals, is an ancestor of, OR is a descendant of any
    /// conflicted path.
    fn collides_any(&self, candidate: &str) -> bool {
        let norm = Self::normalize(candidate, self.case_insensitive);
        if norm.is_empty() {
            return false;
        }
        let s: &str = norm.as_ref();
        if self.exact.contains(s) || self.ancestors.contains(s) {
            return true;
        }
        let mut pos = s.rfind('/');
        while let Some(idx) = pos {
            let prefix = &s[..idx];
            if self.exact.contains(prefix) {
                return true;
            }
            pos = prefix.rfind('/');
        }
        false
    }

    /// Returns `true` if `candidate` is a STRICT ancestor OR STRICT descendant of any conflicted
    /// path (excluding exact equality so explicitly staging a resolved conflict remains allowed).
    fn collides_strict_ancestor_or_descendant(&self, candidate: &str) -> bool {
        let norm = Self::normalize(candidate, self.case_insensitive);
        if norm.is_empty() {
            return false;
        }
        let s: &str = norm.as_ref();
        if self.ancestors.contains(s) {
            return true;
        }
        let mut pos = s.rfind('/');
        while let Some(idx) = pos {
            let prefix = &s[..idx];
            if self.exact.contains(prefix) {
                return true;
            }
            pos = prefix.rfind('/');
        }
        false
    }
}

/// Extracts the dropped commit OID from `git stash drop` stdout (`Dropped stash@{k} (<oid>)`).
fn parse_dropped_stash_oid(stdout: &str) -> Option<&str> {
    for line in stdout.lines() {
        if let Some(open) = line.rfind('(')
            && let Some(close) = line[open + 1..].find(')')
        {
            let oid = line[open + 1..open + 1 + close].trim();
            if (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(oid);
            }
        }
    }
    None
}

/// Parses `git log --format=HEDGEHOG_COMMIT:%H%x1f%P%x00 --name-status -M -z` into BOTH
/// per-commit `ParsedNameStatus` AND `oid -> first_parent_oid` in a single pass.
fn parse_per_commit_name_status_with_parents_z(
    raw: &str,
) -> (HashMap<String, ParsedNameStatus>, HashMap<String, String>) {
    let mut out: HashMap<String, ParsedNameStatus> = HashMap::new();
    let mut first_parents: HashMap<String, String> = HashMap::new();
    let mut current_oid: Option<String> = None;
    let mut iter = raw.split('\0');
    while let Some(token) = iter.next() {
        let trimmed = token.trim_start_matches(['\n', '\r']);
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("HEDGEHOG_COMMIT:") {
            let (oid_part, parents_part) = rest.split_once('\x1f').unwrap_or((rest, ""));
            let oid = oid_part.trim().to_string();
            if let Some(p1) = parents_part.split_whitespace().next()
                && !p1.is_empty()
            {
                first_parents.insert(oid.clone(), p1.to_string());
            }
            out.entry(oid.clone()).or_default();
            current_oid = Some(oid);
            continue;
        }
        let Some(ref oid) = current_oid else {
            continue;
        };
        let parsed = out.entry(oid.clone()).or_default();
        let first = trimmed.as_bytes()[0];
        if first == b'R' || first == b'C' {
            let Some(old_p) = iter.next() else {
                break;
            };
            let Some(new_p) = iter.next() else {
                break;
            };
            if first == b'R' && !old_p.is_empty() && !new_p.is_empty() {
                record_dir_rename_counts(old_p, new_p, &mut parsed.dir_move_counts);
                parsed.deleted_dirs.insert(parent_dir_of(old_p).to_string());
            }
            if !new_p.is_empty() {
                parsed.added_dirs.insert(parent_dir_of(new_p).to_string());
                let s = new_p.to_string();
                parsed.added_paths.insert(s.clone());
                parsed.touched_paths.insert(s);
            }
        } else {
            let Some(p) = iter.next() else {
                break;
            };
            if first == b'A' && !p.is_empty() {
                parsed.added_dirs.insert(parent_dir_of(p).to_string());
                let s = p.to_string();
                parsed.added_paths.insert(s.clone());
                parsed.touched_paths.insert(s);
            } else if first == b'D' && !p.is_empty() {
                parsed.deleted_dirs.insert(parent_dir_of(p).to_string());
            } else if matches!(first, b'M' | b'T') && !p.is_empty() {
                parsed.touched_paths.insert(p.to_string());
            }
        }
    }
    (out, first_parents)
}

#[derive(Clone, Copy)]
enum DestTreeSpec<'a> {
    Rev(&'a str),
    Index,
}

#[derive(Default)]
struct ParsedNameStatus {
    dir_move_counts: HashMap<String, HashMap<String, usize>>,
    touched_paths: std::collections::HashSet<String>,
    /// Paths newly placed into their destination directory (`A`, `C` dest, `R` dest) — the only
    /// paths Git's directory-rename detection ever relocates (never existing modified `M` files).
    added_paths: std::collections::HashSet<String>,
    deleted_dirs: std::collections::HashSet<String>,
    added_dirs: std::collections::HashSet<String>,
}

fn parent_dir_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn has_cross_dir_delete_add(
    deleted_dirs: &std::collections::HashSet<&str>,
    added_dirs: &std::collections::HashSet<&str>,
) -> bool {
    if deleted_dirs.is_empty() || added_dirs.is_empty() {
        return false;
    }
    if added_dirs.len() >= 2 {
        return true;
    }
    if let Some(&only_added) = added_dirs.iter().next() {
        return deleted_dirs.iter().any(|&d| d != only_added);
    }
    false
}

/// Tallies directory rename votes implied by moving `old_path` -> `new_path`, peeling matching
/// trailing directory components (e.g. `old_dir/sub/f` -> `new_dir/sub/f` votes for both
/// `old_dir/sub -> new_dir/sub` and `old_dir -> new_dir`).
fn record_dir_rename_counts(
    old_path: &str,
    new_path: &str,
    out: &mut HashMap<String, HashMap<String, usize>>,
) {
    let mut old_dir = old_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let mut new_dir = new_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    while old_dir != new_dir {
        *out.entry(old_dir.to_string())
            .or_default()
            .entry(new_dir.to_string())
            .or_insert(0) += 1;
        match (old_dir.rsplit_once('/'), new_dir.rsplit_once('/')) {
            (Some((old_parent, old_leaf)), Some((new_parent, new_leaf))) if old_leaf == new_leaf => {
                old_dir = old_parent;
                new_dir = new_parent;
            }
            (Some((old_parent, old_leaf)), None) if old_leaf == new_dir && !new_dir.is_empty() => {
                *out.entry(old_parent.to_string())
                    .or_default()
                    .entry(String::new())
                    .or_insert(0) += 1;
                break;
            }
            (None, Some((new_parent, new_leaf))) if new_leaf == old_dir && !old_dir.is_empty() => {
                *out.entry(String::new())
                    .or_default()
                    .entry(new_parent.to_string())
                    .or_insert(0) += 1;
                break;
            }
            _ => break,
        }
    }
}

/// Parses NUL-delimited output of `git diff --name-status -M -z` or
/// `git log --format= --name-status -M -z` into directory move votes, all touched paths,
/// and newly placed (`A`/`C`/`R` dest) paths.
fn parse_name_status_z(raw: &str) -> ParsedNameStatus {
    let mut parsed = ParsedNameStatus::default();
    let mut iter = raw.split('\0');
    while let Some(token) = iter.next() {
        let status = token.trim_start_matches(['\n', '\r']);
        if status.is_empty() {
            continue;
        }
        let first = status.as_bytes()[0];
        if first == b'R' || first == b'C' {
            let Some(old_p) = iter.next() else {
                break;
            };
            let Some(new_p) = iter.next() else {
                break;
            };
            if first == b'R' && !old_p.is_empty() && !new_p.is_empty() {
                record_dir_rename_counts(old_p, new_p, &mut parsed.dir_move_counts);
                parsed.deleted_dirs.insert(parent_dir_of(old_p).to_string());
            }
            if !new_p.is_empty() {
                parsed.added_dirs.insert(parent_dir_of(new_p).to_string());
                let s = new_p.to_string();
                parsed.added_paths.insert(s.clone());
                parsed.touched_paths.insert(s);
            }
        } else {
            let Some(p) = iter.next() else {
                break;
            };
            if first == b'A' && !p.is_empty() {
                parsed.added_dirs.insert(parent_dir_of(p).to_string());
                let s = p.to_string();
                parsed.added_paths.insert(s.clone());
                parsed.touched_paths.insert(s);
            } else if first == b'D' && !p.is_empty() {
                parsed.deleted_dirs.insert(parent_dir_of(p).to_string());
            } else if matches!(first, b'M' | b'T') && !p.is_empty() {
                parsed.touched_paths.insert(p.to_string());
            }
        }
    }
    parsed
}

/// Parses `git log --format=HEDGEHOG_COMMIT:%H%x00 --name-status -M -z` into per-commit
/// directory move tallies and added paths (single subprocess for legacy-Git rebase fallback).
fn parse_per_commit_name_status_z(raw: &str) -> HashMap<String, ParsedNameStatus> {
    let mut out: HashMap<String, ParsedNameStatus> = HashMap::new();
    let mut current_oid: Option<String> = None;
    let mut iter = raw.split('\0');
    while let Some(token) = iter.next() {
        let trimmed = token.trim_start_matches(['\n', '\r']);
        if trimmed.is_empty() {
            continue;
        }
        if let Some(oid) = trimmed.strip_prefix("HEDGEHOG_COMMIT:") {
            let oid = oid.trim().to_string();
            out.entry(oid.clone()).or_default();
            current_oid = Some(oid);
            continue;
        }
        let Some(ref oid) = current_oid else {
            continue;
        };
        let parsed = out.entry(oid.clone()).or_default();
        let first = trimmed.as_bytes()[0];
        if first == b'R' || first == b'C' {
            let Some(old_p) = iter.next() else {
                break;
            };
            let Some(new_p) = iter.next() else {
                break;
            };
            if first == b'R' && !old_p.is_empty() && !new_p.is_empty() {
                record_dir_rename_counts(old_p, new_p, &mut parsed.dir_move_counts);
                parsed.deleted_dirs.insert(parent_dir_of(old_p).to_string());
            }
            if !new_p.is_empty() {
                parsed.added_dirs.insert(parent_dir_of(new_p).to_string());
                let s = new_p.to_string();
                parsed.added_paths.insert(s.clone());
                parsed.touched_paths.insert(s);
            }
        } else {
            let Some(p) = iter.next() else {
                break;
            };
            if first == b'A' && !p.is_empty() {
                parsed.added_dirs.insert(parent_dir_of(p).to_string());
                let s = p.to_string();
                parsed.added_paths.insert(s.clone());
                parsed.touched_paths.insert(s);
            } else if first == b'D' && !p.is_empty() {
                parsed.deleted_dirs.insert(parent_dir_of(p).to_string());
            } else if matches!(first, b'M' | b'T') && !p.is_empty() {
                parsed.touched_paths.insert(p.to_string());
            }
        }
    }
    out
}

/// Composes an accumulated directory-rename map `acc` with a subsequent step `step`
/// (`step ∘ acc`): existing mappings `a -> b` advance to `a -> step(b)` (removing entries that
/// cancel back to identity `a -> a`), and new entries `b -> c` in `step` are inserted unless `b`
/// is already mapped in `acc`.
fn compose_dir_rename_step(acc: &mut HashMap<String, String>, step: &HashMap<String, String>) {
    if step.is_empty() {
        return;
    }
    let map_dir = |dir: &str| -> Option<String> {
        if let Some(mapped) = step.get(dir) {
            return Some(mapped.clone());
        }
        let mut split_pos = dir.rfind('/');
        while let Some(pos) = split_pos {
            let parent = &dir[..pos];
            if let Some(mapped_parent) = step.get(parent) {
                let tail = &dir[pos + 1..];
                return Some(if mapped_parent.is_empty() {
                    tail.to_string()
                } else {
                    format!("{mapped_parent}/{tail}")
                });
            }
            split_pos = parent.rfind('/');
        }
        if let Some(root_mapped) = step.get("")
            && !root_mapped.is_empty()
            && !dir.is_empty()
        {
            return Some(format!("{root_mapped}/{dir}"));
        }
        None
    };

    let keys: Vec<String> = acc.keys().cloned().collect();
    for k in keys {
        if let Some(cur_dst) = acc.get(&k).cloned()
            && let Some(next_dst) = map_dir(&cur_dst)
        {
            if next_dst == k {
                acc.remove(&k);
            } else {
                acc.insert(k, next_dst);
            }
        }
    }
    for (src, dst) in step {
        if src != dst && !acc.contains_key(src) {
            acc.insert(src.clone(), dst.clone());
        }
    }
}

/// Composes two sequential directory rename maps (`a -> b` followed by `b -> c` or `b/sub -> ...`),
/// capturing chained moves such as `dir_a -> dir_b` committed + `dir_b -> dir_c` staged.
fn compose_dir_renames(
    first: &HashMap<String, String>,
    second: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut composed = HashMap::new();
    for (old_dir, mid_dir) in first {
        if let Some(final_dir) = second.get(mid_dir) {
            if final_dir != old_dir {
                composed.insert(old_dir.clone(), final_dir.clone());
            }
            continue;
        }
        // Also handle moving a parent of `mid_dir` in the second step (e.g. `a -> p/b`, then `p -> q`).
        let mut split_pos = mid_dir.rfind('/');
        while let Some(pos) = split_pos {
            let parent = &mid_dir[..pos];
            if let Some(mapped_parent) = second.get(parent) {
                let tail = &mid_dir[pos + 1..];
                let final_dir = if mapped_parent.is_empty() {
                    tail.to_string()
                } else {
                    format!("{mapped_parent}/{tail}")
                };
                if &final_dir != old_dir {
                    composed.insert(old_dir.clone(), final_dir);
                }
                break;
            }
            split_pos = parent.rfind('/');
        }
    }
    composed
}

/// Projects `paths` through validated `old_dir -> new_dir` directory renames in O(|paths| * depth)
/// time (strictly linear in file count, never quadratic O(N^2)), following chained multi-step
/// directory moves (`dir_a -> dir_b -> dir_c`) up to a bounded hop count.
fn project_paths_through_dir_renames(
    paths: &std::collections::HashSet<String>,
    dir_renames: &HashMap<String, String>,
    out: &mut std::collections::HashSet<String>,
) {
    if dir_renames.is_empty() {
        return;
    }
    let project_once = |p: &str| -> Option<String> {
        let mut split_pos = p.rfind('/');
        while let Some(pos) = split_pos {
            let dir = &p[..pos];
            if let Some(new_dir) = dir_renames.get(dir) {
                let suffix = &p[pos + 1..];
                return Some(if new_dir.is_empty() {
                    suffix.to_string()
                } else {
                    format!("{new_dir}/{suffix}")
                });
            }
            split_pos = dir.rfind('/');
        }
        if let Some(new_dir) = dir_renames.get("")
            && !new_dir.is_empty()
            && p != new_dir
            && !p.starts_with(&format!("{new_dir}/"))
        {
            return Some(format!("{new_dir}/{p}"));
        }
        None
    };

    for p in paths {
        let mut cur = p.as_str().to_string();
        for _ in 0..8 {
            let Some(next) = project_once(&cur) else {
                break;
            };
            if next == cur || !out.insert(next.clone()) {
                break;
            }
            cur = next;
        }
    }
}
