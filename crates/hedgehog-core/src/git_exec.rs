use crate::diff::{build_hunk_patch, build_line_patch, parse_unified_diff};
use crate::error::{HedgehogError, Result};
use crate::graph::compute_commit_graph_layout;
use crate::models::{
    BlameLine, CommitNode, FileChange, FileChangeKind, FileDiff, GitRef, HookInfo, LfsFileInfo, PullMode,
    RefKind, RemoteInfo, RepoState, RepoSummary, ResetMode, StashEntry, SubmoduleInfo, WorkingTreeStatus,
    WorktreeInfo,
};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Core Git executable engine.
/// Runs native `git` commands with zero console flash on Windows,
/// machine-readable plumbing/porcelain flags, and optional ephemeral OAuth credentials.
#[derive(Debug, Clone)]
pub struct GitEngine {
    pub repo_path: PathBuf,
    git_binary: PathBuf,
    auth_token: Option<String>,
    auth_username: Option<String>,
}

impl GitEngine {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let git_binary = detect_git_binary()?;
        let raw = path.as_ref().to_path_buf();
        let mut cmd = base_command(&git_binary);
        cmd.current_dir(&raw)
            .env("LC_ALL", "C")
            .args(["rev-parse", "--show-toplevel"]);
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
        let root = PathBuf::from(toplevel.trim_end_matches(['\r', '\n']));
        Ok(Self {
            repo_path: root,
            git_binary,
            auth_token: None,
            auth_username: None,
        })
    }

    pub fn with_github_token(mut self, username: impl Into<String>, token: impl Into<String>) -> Self {
        self.auth_username = Some(username.into());
        self.auth_token = Some(token.into());
        self
    }

    pub fn set_github_token(&mut self, username: Option<String>, token: Option<String>) {
        self.auth_username = username;
        self.auth_token = token;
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

    /// Clones a public or private Git repository (supports GitHub OAuth token injection
    /// via a GitHub HTTPS credential helper without ever storing secrets in `.git/config`).
    pub fn clone_repo<P: AsRef<Path>>(url: &str, dest: P, github_token: Option<&str>) -> Result<Self> {
        let git_binary = detect_git_binary()?;
        if let Some(parent) = dest.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut cmd = base_command(&git_binary);
        if let Some(token) = github_token {
            crate::credentials::configure_github(&mut cmd, "x-access-token", token);
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .args(["clone", "--progress", "--", url])
            .arg(dest.as_ref());
        exec_checked(cmd, "git clone")?;
        Self::open(dest)
    }

    /// Runs a git command in `self.repo_path` and returns UTF-8 stdout.
    pub fn run_git(&self, args: &[&str]) -> Result<String> {
        self.run_git_with_auth(args, false)
    }

    pub fn run_git_network(&self, args: &[&str]) -> Result<String> {
        self.run_git_with_auth(args, true)
    }

    fn run_git_with_auth(&self, args: &[&str], use_auth: bool) -> Result<String> {
        let mut cmd = base_command(&self.git_binary);
        if use_auth && let Some(token) = &self.auth_token {
            let user = self.auth_username.as_deref().unwrap_or("x-access-token");
            crate::credentials::configure_github(&mut cmd, user, token);
        }
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args);
        exec_checked(cmd, &format!("git {}", args.join(" ")))
    }

    pub fn run_git_with_stdin(&self, args: &[&str], stdin_data: &str) -> Result<String> {
        let mut cmd = base_command(&self.git_binary);
        cmd.current_dir(&self.repo_path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_data.as_bytes())?;
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(HedgehogError::GitCommandFailed {
                command: format!("git {}", args.join(" ")),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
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

        let sym_branch = self
            .run_git(&["symbolic-ref", "--short", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let is_detached = sym_branch.is_none() && head_oid.is_some();

        let (ahead, behind) = self.head_ahead_behind().unwrap_or((0, 0));
        let state = self.detect_repo_state();

        let gitflow_initialized = self
            .run_git(&["config", "--get", "gitflow.branch.master"])
            .is_ok();
        let lfs_installed = self.run_git(&["lfs", "version"]).is_ok();

        let user_name = self
            .run_git(&["config", "user.name"])
            .unwrap_or_default()
            .trim()
            .to_string();
        let user_email = self
            .run_git(&["config", "user.email"])
            .unwrap_or_default()
            .trim()
            .to_string();
        let signing_enabled = self
            .run_git(&["config", "--bool", "commit.gpgsign"])
            .map(|s| s.trim() == "true")
            .unwrap_or(false);
        let signing_format = self
            .run_git(&["config", "gpg.format"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "openpgp".to_string());

        Ok(RepoSummary {
            path: self.repo_path.clone(),
            name,
            head_branch: sym_branch,
            head_oid,
            is_detached,
            state,
            ahead,
            behind,
            gitflow_initialized,
            lfs_installed,
            user_name,
            user_email,
            signing_enabled,
            signing_format,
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
        let git_dir = self
            .run_git(&["rev-parse", "--git-dir"])
            .map(|s| {
                let p = PathBuf::from(s.trim());
                if p.is_absolute() {
                    p
                } else {
                    self.repo_path.join(p)
                }
            })
            .unwrap_or_else(|_| self.repo_path.join(".git"));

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
            let name = parts[1].to_string();
            let peeled = parts.get(6).map(|s| s.trim()).unwrap_or("");
            let oid = if !peeled.is_empty() {
                peeled.to_string()
            } else {
                parts[2].trim().to_string()
            };
            let is_current = parts[3].trim() == "*";
            let upstream = if parts[4].is_empty() {
                None
            } else {
                Some(parts[4].to_string())
            };
            let (ahead, behind) = parse_track_counts(parts[5]);

            let kind = if full_name.starts_with("refs/heads/") {
                RefKind::LocalBranch
            } else if full_name.starts_with("refs/remotes/") {
                // Skip symbolic remote HEAD pointers (`refs/remotes/<remote>/HEAD`):
                // Git shortens their `%(refname:short)` to bare `<remote>` (e.g. `"origin"`),
                // which is the remote server alias, not an actual remote-tracking branch.
                if full_name.ends_with("/HEAD") || !name.contains('/') {
                    continue;
                }
                RefKind::RemoteBranch
            } else if full_name.starts_with("refs/tags/") {
                RefKind::Tag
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
        let embedded_credentials = url.split_once("://").is_some_and(|(scheme, rest)| {
            let host = rest.split('/').next().unwrap_or_default();
            host.split_once('@').is_some_and(|(user, _)| {
                user.contains(':')
                    || scheme.eq_ignore_ascii_case("https")
                    || scheme.eq_ignore_ascii_case("http")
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
        self.run_git(&["remote", "add", "--", name, url])?;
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
        let all_refs = self.list_refs().unwrap_or_default();
        let mut refs_by_oid: HashMap<String, Vec<GitRef>> = HashMap::new();
        for r in all_refs {
            refs_by_oid.entry(r.oid.clone()).or_default().push(r);
        }

        // Format fields separated by Unit Separator (\x1f) and records by Record Separator (\x1e)
        let format_arg = "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%s%x1f%b%x1f%G?%x1e";
        let limit_str = limit.to_string();
        let skip_str = skip.to_string();

        let mut args = vec![
            "log",
            "--all",
            "--topo-order",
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
            if fields.len() < 9 {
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
            let sig_status = fields[8].trim();
            let is_signed = matches!(sig_status, "G" | "U" | "X" | "Y" | "R");

            let refs = refs_by_oid.remove(&oid).unwrap_or_default();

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
                is_signed,
                lane: 0,
                color_idx: 0,
                incoming_edges: Vec::new(),
                outgoing_edges: Vec::new(),
                max_lanes: 1,
            });
        }

        compute_commit_graph_layout(&mut commits);
        Ok(commits)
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
        self.status_with_untracked("-uall")
    }

    fn status_with_untracked(&self, untracked: &str) -> Result<WorkingTreeStatus> {
        let bytes =
            self.file_command(&["--no-optional-locks", "status", "--porcelain=v1", "-z", untracked])?;
        let out = std::str::from_utf8(&bytes)
            .map_err(|_| HedgehogError::Parse("Git status contains a non-UTF-8 path".into()))?;
        let mut status = WorkingTreeStatus::default();
        let mut fields = out.split_terminator('\0');
        while let Some(line) = fields.next() {
            let [x, y, b' ', ..] = line.as_bytes() else {
                return Err(HedgehogError::Parse("Invalid Git status entry".into()));
            };
            let (x, y) = (*x as char, *y as char);
            let path = line[3..].to_owned();
            let old_path = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
                let source = fields
                    .next()
                    .ok_or_else(|| HedgehogError::Parse("Missing rename source".into()))?;
                Some(source.to_owned())
            } else {
                None
            };

            // Conflict combinations: DD, AU, UD, UA, DU, AA, UU
            if matches!(
                (x, y),
                ('D', 'D') | ('A', 'U') | ('U', 'D') | ('U', 'A') | ('D', 'U') | ('A', 'A') | ('U', 'U')
            ) {
                status.conflicted.push(FileChange {
                    path,
                    old_path,
                    kind: FileChangeKind::Unmerged,
                    staged: false,
                });
                continue;
            }

            if x == '?' && y == '?' {
                status.unstaged.push(FileChange {
                    path,
                    old_path: None,
                    kind: FileChangeKind::Untracked,
                    staged: false,
                });
                continue;
            }

            if x != ' ' && x != '?' {
                status.staged.push(FileChange {
                    path: path.clone(),
                    old_path: old_path.clone(),
                    kind: char_to_change_kind(x),
                    staged: true,
                });
            }

            if y != ' ' && y != '?' {
                status.unstaged.push(FileChange {
                    path,
                    old_path,
                    kind: char_to_change_kind(y),
                    staged: false,
                });
            }
        }

        Ok(status)
    }

    // --- Staging & Diff ---

    pub fn stage_file(&self, path: &str) -> Result<()> {
        self.file_command(&["add", "--", path])?;
        Ok(())
    }

    pub fn stage_all(&self) -> Result<()> {
        self.run_git(&["add", "-A"])?;
        Ok(())
    }

    pub fn unstage_file(&self, path: &str) -> Result<()> {
        // Reset both sides of a rename. Copies leave the source intact.
        let status = self.status_with_untracked("-uno")?;
        let source = status
            .staged
            .iter()
            .find(|f| f.path == path && f.kind == FileChangeKind::Renamed)
            .and_then(|f| f.old_path.as_deref());
        let mut args = vec!["reset", "--", path];
        if let Some(source) = source {
            args.push(source);
        }
        self.file_command(&args)?;
        Ok(())
    }

    pub fn unstage_all(&self) -> Result<()> {
        // Omitting HEAD works on unborn branches too.
        self.file_command(&["reset", "--", "."])?;
        Ok(())
    }

    fn check_discard_target(&self, path: &str, is_untracked: bool) -> Result<()> {
        let mut args = vec!["ls-files", "-z"];
        if is_untracked {
            args.extend(["--others", "--exclude-standard"]);
        }
        args.extend(["--", path]);
        if self.repo_path.join(path).is_dir() || self.file_command(&args)? != format!("{path}\0").as_bytes() {
            return Err(HedgehogError::InvalidOperation(format!(
                "File status changed or path is not a single file: {path}"
            )));
        }
        Ok(())
    }

    fn recovery_root(&self) -> Result<PathBuf> {
        let git_dir = self.run_git(&["rev-parse", "--absolute-git-dir"])?;
        let root = PathBuf::from(git_dir.trim_end_matches(['\n', '\r'])).join("hedgehog-trash");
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
        if let Some(parent) = backup.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(source, backup)?;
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
        let parent = to
            .parent()
            .ok_or_else(|| HedgehogError::InvalidOperation("Missing directory".into()))?;
        if !parent.canonicalize()?.starts_with(dest_root.canonicalize()?) {
            return Err(HedgehogError::InvalidOperation(
                "Invalid recovery destination".into(),
            ));
        }
        // hard_link refuses an existing destination, including a dangling symlink.
        std::fs::hard_link(&from, to)?;
        std::fs::remove_file(from)?;
        Ok(())
    }

    /// Returns the diff of a single working tree file (staged or unstaged).
    pub fn file_diff(&self, path: &str, staged: bool, is_untracked: bool) -> Result<FileDiff> {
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
                hunks: vec![crate::models::DiffHunk {
                    index: 0,
                    header: format!("@@ -0,0 +1,{additions} @@"),
                    old_start: 0,
                    old_count: 0,
                    new_start: 1,
                    new_count: additions,
                    lines,
                }],
                additions,
                deletions: 0,
            });
        }

        let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color", "-U3"];
        if staged {
            args.push("--cached");
        }
        args.extend(["--", path]);
        let bytes = self.preview_command(&args)?;
        // A lossy conversion could stage replacement characters into an
        // otherwise valid patch. Treat non-UTF-8 as binary instead.
        let raw = std::str::from_utf8(&bytes).ok().filter(|s| !s.contains('\0'));
        let mut parsed = raw.map(parse_unified_diff).unwrap_or_default();
        if parsed.len() > 1 {
            return Err(HedgehogError::InvalidOperation(format!(
                "Expected one file: {path}"
            )));
        }
        let mut diff = parsed.pop().unwrap_or(FileDiff {
            path: String::new(),
            old_path: None,
            header_lines: Vec::new(),
            is_binary: raw.is_none(),
            hunks: Vec::new(),
            additions: 0,
            deletions: 0,
        });
        // The machine-readable status path is authoritative, even if Git
        // quoted the patch header or appended a tab to a path with spaces.
        diff.path = path.to_owned();
        Ok(diff)
    }

    pub fn stage_hunk(&self, file: &FileDiff, hunk_index: usize) -> Result<()> {
        let patch = build_hunk_patch(file, hunk_index)?;
        self.run_git_with_stdin(&["apply", "--cached", "--unidiff-zero"], &patch)?;
        Ok(())
    }

    pub fn unstage_hunk(&self, file: &FileDiff, hunk_index: usize) -> Result<()> {
        let patch = build_hunk_patch(file, hunk_index)?;
        self.run_git_with_stdin(&["apply", "--cached", "-R", "--unidiff-zero"], &patch)?;
        Ok(())
    }

    pub fn discard_hunk(&self, file: &FileDiff, hunk_index: usize) -> Result<()> {
        let patch = build_hunk_patch(file, hunk_index)?;
        self.run_git_with_stdin(&["apply", "-R", "--unidiff-zero"], &patch)?;
        Ok(())
    }

    pub fn stage_lines(&self, file: &FileDiff, hunk_index: usize, line_indices: &[usize]) -> Result<()> {
        let patch = build_line_patch(file, hunk_index, line_indices, false)?;
        self.run_git_with_stdin(&["apply", "--cached", "--unidiff-zero"], &patch)?;
        Ok(())
    }

    pub fn unstage_lines(&self, file: &FileDiff, hunk_index: usize, line_indices: &[usize]) -> Result<()> {
        let patch = build_line_patch(file, hunk_index, line_indices, true)?;
        self.run_git_with_stdin(&["apply", "--cached", "-R", "--unidiff-zero"], &patch)?;
        Ok(())
    }

    /// Loads diff files for a specific commit (lazy-loaded only when selected).
    pub fn commit_diff(&self, oid: &str) -> Result<Vec<FileDiff>> {
        let raw = self.preview_command(&[
            "-c",
            "core.quotePath=false",
            "show",
            "--format=",
            "--no-ext-diff",
            "--no-textconv",
            "--no-show-signature",
            "--no-color",
            "-U3",
            oid,
        ])?;
        Ok(parse_unified_diff(&String::from_utf8_lossy(&raw)))
    }

    /// Creates a raw unified patch of all current working changes (for Cloud Patches / Undo).
    pub fn export_wip_patch(&self) -> Result<String> {
        let mut patch = self.run_git(&["diff", "HEAD", "--no-color"])?;
        if patch.trim().is_empty() {
            patch = self.run_git(&["diff", "--no-color"])?;
        }
        Ok(patch)
    }

    pub fn apply_patch(&self, patch_content: &str) -> Result<()> {
        self.run_git_with_stdin(&["apply", "--3way"], patch_content)?;
        Ok(())
    }

    // --- Commits, Branches, Tags, Remotes ---

    pub fn commit(&self, message: &str, amend: bool, sign: bool) -> Result<String> {
        let mut args = vec!["commit", "-m", message];
        if amend {
            args.push("--amend");
        }
        if sign {
            args.push("-S");
        }
        self.run_git(&args)
    }

    pub fn checkout(&self, target: &str) -> Result<()> {
        if target.is_empty() || target.starts_with('-') {
            return Err(HedgehogError::InvalidOperation("Invalid checkout target".into()));
        }
        // Without the final separator Git may restore a same-named working
        // file if a branch disappeared after the sidebar was populated.
        self.run_git(&["checkout", target, "--"])?;
        Ok(())
    }

    pub fn create_branch(&self, name: &str, start_point: Option<&str>, checkout: bool) -> Result<()> {
        if checkout {
            if let Some(sp) = start_point {
                self.run_git(&["checkout", "-b", name, sp])?;
            } else {
                self.run_git(&["checkout", "-b", name])?;
            }
        } else if let Some(sp) = start_point {
            self.run_git(&["branch", name, sp])?;
        } else {
            self.run_git(&["branch", name])?;
        }
        Ok(())
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        let flag = if force { "-D" } else { "-d" };
        self.run_git(&["branch", flag, name])?;
        Ok(())
    }

    pub fn rename_branch(&self, old_name: &str, new_name: &str) -> Result<()> {
        self.run_git(&["branch", "-m", old_name, new_name])?;
        Ok(())
    }

    pub fn create_tag(&self, name: &str, target_oid: &str, message: Option<&str>) -> Result<()> {
        if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
            self.run_git(&["tag", "-a", name, target_oid, "-m", msg])?;
        } else {
            self.run_git(&["tag", name, target_oid])?;
        }
        Ok(())
    }

    pub fn delete_tag(&self, name: &str) -> Result<()> {
        self.run_git(&["tag", "-d", name])?;
        Ok(())
    }

    pub fn merge(&self, branch: &str, no_ff: bool) -> Result<String> {
        let mut args = vec!["merge"];
        if no_ff {
            args.push("--no-ff");
        }
        args.push(branch);
        self.run_git(&args)
    }

    pub fn merge_abort(&self) -> Result<()> {
        self.run_git(&["merge", "--abort"])?;
        Ok(())
    }

    pub fn cherry_pick(&self, oid: &str) -> Result<String> {
        self.run_git(&["cherry-pick", oid])
    }

    pub fn revert_commit(&self, oid: &str) -> Result<String> {
        self.run_git(&["revert", "--no-edit", oid])
    }

    pub fn reset(&self, oid: &str, mode: ResetMode) -> Result<()> {
        self.run_git(&["reset", mode.flag(), oid])?;
        Ok(())
    }

    pub fn fetch_all(&self) -> Result<String> {
        self.run_git_network(&["fetch", "--all", "--prune", "--tags"])
    }

    pub fn pull(&self, mode: PullMode) -> Result<String> {
        match mode {
            PullMode::Merge => self.run_git_network(&["pull"]),
            PullMode::Rebase => self.run_git_network(&["pull", "--rebase"]),
            PullMode::FastForwardOnly => self.run_git_network(&["pull", "--ff-only"]),
        }
    }

    /// Publish only the explicitly chosen branch. A new tracking relationship
    /// is opt-in and must not replace one configured while the dialog was open.
    pub fn push_branch(&self, remote: &str, source: &str, target: &str, track: bool) -> Result<String> {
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
        let mut args = vec!["push"];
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
        let mut args = vec!["push"];
        if force_with_lease {
            args.push("--force-with-lease");
        }
        if set_upstream {
            args.push("-u");
        }
        args.push(remote);
        if let Some(b) = branch {
            args.push(b);
        }
        self.run_git_network(&args)
    }

    // --- Stashes ---

    pub fn list_stashes(&self) -> Result<Vec<StashEntry>> {
        let out = self.run_git(&["stash", "list", "--format=%gd%x1f%H%x1f%ct%x1f%gs"])?;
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

    pub fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<String> {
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

    pub fn stash_pop(&self, index: usize) -> Result<String> {
        let r = format!("stash@{{{index}}}");
        self.run_git(&["stash", "pop", &r])
    }

    pub fn stash_apply(&self, index: usize) -> Result<String> {
        let r = format!("stash@{{{index}}}");
        self.run_git(&["stash", "apply", &r])
    }

    pub fn stash_drop(&self, index: usize) -> Result<String> {
        let r = format!("stash@{{{index}}}");
        self.run_git(&["stash", "drop", &r])
    }

    // --- Submodules, Worktrees, LFS, Hooks, Blame ---

    pub fn list_submodules(&self) -> Result<Vec<SubmoduleInfo>> {
        let out = self.run_git(&["submodule", "status"]).unwrap_or_default();
        let mut res = Vec::new();
        for line in out.lines() {
            if line.len() < 42 {
                continue;
            }
            let status_char = line.chars().next().unwrap_or(' ');
            let rest = &line[1..];
            let mut parts = rest.split_whitespace();
            let oid = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let url = self
                .run_git(&[
                    "config",
                    "--file",
                    ".gitmodules",
                    &format!("submodule.{path}.url"),
                ])
                .ok()
                .map(|s| s.trim().to_string());
            res.push(SubmoduleInfo {
                name: path.clone(),
                path,
                oid,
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
                branch = Some(b.trim_start_matches("refs/heads/").to_string());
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
        let p = path.to_string_lossy().to_string();
        if create_branch {
            self.run_git(&["worktree", "add", "-b", branch, &p])
        } else {
            self.run_git(&["worktree", "add", &p, branch])
        }
    }

    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<String> {
        let p = path.to_string_lossy().to_string();
        if force {
            self.run_git(&["worktree", "remove", "--force", &p])
        } else {
            self.run_git(&["worktree", "remove", &p])
        }
    }

    pub fn list_lfs_files(&self) -> Result<Vec<LfsFileInfo>> {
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
        self.run_git(&["lfs", "track", pattern])
    }

    pub fn list_hooks(&self) -> Result<Vec<HookInfo>> {
        let hooks_dir = self.repo_path.join(".git").join("hooks");
        let mut hooks = Vec::new();
        if let Ok(entries) = std::fs::read_dir(hooks_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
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
        // Porcelain sends author metadata just once per commit, even if
        // its lines reappear after another commit in the same file.
        let bytes = self.preview_command(&["blame", "--porcelain", "--", path])?;
        let out = String::from_utf8_lossy(&bytes);
        let mut authors = HashMap::<String, (String, i64)>::new();
        let mut result = Vec::new();
        let mut oid = String::new();
        let mut author = String::new();
        let mut timestamp = 0i64;
        let mut line_no = 0usize;

        for line in out.lines() {
            if let Some(content) = line.strip_prefix('\t') {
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

    pub fn write_working_file(&self, rel_path: &str, content: &str) -> Result<()> {
        self.read_working_file(rel_path)?;
        std::fs::write(self.working_file_path(rel_path)?, content)?;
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
        self.run_git(&["config", "commit.gpgsign", if enable { "true" } else { "false" }])?;
        self.run_git(&["config", "gpg.format", format])?;
        if let Some(k) = key.filter(|s| !s.trim().is_empty()) {
            self.run_git(&["config", "user.signingkey", k])?;
        }
        Ok(())
    }
}

const MAX_PREVIEW_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PREVIEW_LINES: usize = 250_000;

fn read_preview(reader: impl Read) -> Result<Vec<u8>> {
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

pub(crate) fn checked_working_file_path(root: &Path, rel_path: &str) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    let invalid = || HedgehogError::InvalidOperation(format!("Unsafe worktree file: {rel_path}"));
    for component in Path::new(rel_path).components() {
        let std::path::Component::Normal(name) = component else {
            return Err(invalid());
        };
        if name.eq_ignore_ascii_case(".git") {
            return Err(invalid());
        }
        path.push(name);
        if path.symlink_metadata()?.is_symlink() {
            return Err(invalid());
        }
    }
    if !path.is_file() || !path.canonicalize()?.starts_with(root.canonicalize()?) {
        return Err(invalid());
    }
    Ok(path)
}

fn base_command(git_binary: &Path) -> Command {
    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new(git_binary);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        Command::new(git_binary)
    }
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
