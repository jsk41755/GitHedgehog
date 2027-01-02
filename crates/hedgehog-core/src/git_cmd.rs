//! Unified Git command execution layer for `hedgehog-core`.
//!
//! Centralizes:
//! - **Environment scrubbing & locale isolation**: strips all inherited `GIT_DIR`, `GIT_INDEX_FILE`,
//!   `GIT_WORK_TREE`, `GIT_CONFIG_*`, and pathspec override variables, sets `LC_MESSAGES=C` /
//!   `LANGUAGE=C` / `GIT_TERMINAL_PROMPT=0`, and suppresses Windows console windows.
//! - **Encoding isolation**: enforces `-c i18n.logOutputEncoding=UTF-8` automatically on all
//!   non-`config` repository commands so legacy/UTF-16 log encodings never corrupt output parsers,
//!   and provides `GitExecProfile::Utf8Write` (`-c i18n.commitEncoding=UTF-8`) for all UTF-8
//!   message-writing commands.
//! - **Config isolation profiles**: eliminates ad-hoc `-c diff.*`, `-c apply.*`, `-c rebase.*`,
//!   and `--literal-pathspecs` duplication across `git_exec`, `rebase`, `undo`, and `watcher`.
//! - **Fail-closed exit classification**: typed helpers (`run_bool_exit0_or_1`,
//!   `run_optional_exit0_or_1`, `run_merge_tree`) separate expected empty/false/unsupported exit
//!   codes from real repository or I/O errors so guards never silently degrade to `Ok(())`.

use crate::error::{HedgehogError, Result};
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Inherited Git environment variables stripped from every child Git process so an outer shell,
/// IDE, or hook can never redirect Git operations to another repository or alter pathspec rules.
pub(crate) const SCRUBBED_GIT_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_SUPER_PREFIX",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_ICASE_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
];

/// Composable Git configuration isolation profiles applied before the subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GitExecProfile {
    /// Machine-readable diff/log/diff-tree guards: prevents `diff.ignoreSubmodules=all`,
    /// `diff.relative=true`, or `core.quotePath` from omitting or mangling paths.
    PlumbingDiff,
    /// Human/patch unified diff generation (`file_diff`, `commit_diff`, `stash_diff`,
    /// `discard_patch`, `export_wip_patch`): locks canonical `a/`/`b/` prefixes and disables
    /// blank-line suppression and path quoting.
    CanonicalUnifiedDiff,
    /// Patch application (`git apply`): prevents `apply.ignoreWhitespace` from mutating trailing
    /// spaces or silently shifting lines.
    PatchApply,
    /// Commands that write UTF-8 commit/tag/stash messages from Rust `&str`: ensures Git never
    /// mislabels UTF-8 bytes with a legacy repo `i18n.commitEncoding` (e.g. `cp949`).
    Utf8Write,
    /// Controlled non-interactive `git rebase` (used by Pull Rebase): locks out user
    /// `rebase.autoStash`, `rebase.rebaseMerges`, `rebase.autoSquash`, `rebase.updateRefs`,
    /// and legacy `rebase.backend=apply`.
    ControlledRebase,
    /// Treats every pathspec argument literally (`--literal-pathspecs`) so paths containing
    /// wildcards (`*`, `?`, `[`) or magic (`:(...)`) are never expanded.
    LiteralPathspecs,
    /// Opts out of automatic `-c i18n.logOutputEncoding=UTF-8` injection (e.g., when querying
    /// `git config` so the repository's true configured value is observed unaltered).
    RawConfig,
}

/// Fail-closed outcome of `git merge-tree --write-tree --no-messages`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MergeTreeOutcome {
    /// Clean merge (exit 0) or conflict merge (exit 1) returning a validated 40/64-char hex tree OID.
    Tree(String),
    /// Installed Git version does not support `merge-tree --write-tree` (exit 129 / Git < 2.38).
    Unsupported,
}

/// Builds a scrubbed `Command` for `git_binary` with locale and Windows console-window defaults.
pub(crate) fn base_command(git_binary: &Path) -> Command {
    let mut cmd = Command::new(git_binary);
    for var in SCRUBBED_GIT_ENV_VARS {
        cmd.env_remove(var);
    }
    // Keep Git's messages in English across all OS locales without forcing `LC_CTYPE=C`
    // (which would break UTF-8 hooks, GPG/pinentry, and Unicode `--regexp-ignore-case` search).
    cmd.env_remove("LC_ALL")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C");
    // macOS GUI apps launched from Finder/Dock/Spotlight inherit a minimal PATH
    // (`/usr/bin:/bin:/usr/sbin:/sbin`) that excludes Homebrew (`git`, `git-lfs`, `gpg`, `gh`).
    #[cfg(target_os = "macos")]
    {
        if let Some(enriched) = macos_enriched_path() {
            cmd.env("PATH", enriched);
        }
    }
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_enriched_path() -> Option<OsString> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(OsString, Option<OsString>)>> = Mutex::new(None);

    let current = std::env::var_os("PATH").unwrap_or_default();
    if let Ok(guard) = CACHE.lock()
        && let Some((ref cached_in, ref cached_out)) = *guard
        && *cached_in == current
    {
        return cached_out.clone();
    }

    let mut entries: Vec<PathBuf> = std::env::split_paths(&current)
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    let usr_bin_idx = entries.iter().position(|p| p == Path::new("/usr/bin"));
    let extras = ["/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin"];

    // Ensure every existing Homebrew/local directory sits AHEAD of `/usr/bin` (moving it if it
    // was placed after `/usr/bin`, while preserving custom user dirs like Nix/MacPorts/asdf that
    // are already placed ahead of `/usr/bin`).
    let mut to_insert: Vec<PathBuf> = Vec::new();
    for extra in extras {
        let p = PathBuf::from(extra);
        if !p.is_dir() {
            continue;
        }
        match (entries.iter().position(|e| e == &p), usr_bin_idx) {
            (Some(idx), Some(ub)) if idx < ub => {}
            (Some(_), None) => {}
            (Some(idx), Some(_)) => {
                entries.remove(idx);
                to_insert.push(p);
            }
            (None, _) => {
                to_insert.push(p);
            }
        }
    }

    let enriched = if to_insert.is_empty() {
        None
    } else {
        let insert_at = entries
            .iter()
            .position(|p| p == Path::new("/usr/bin"))
            .unwrap_or(entries.len());
        entries.splice(insert_at..insert_at, to_insert);
        std::env::join_paths(entries).ok()
    };

    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((current, enriched.clone()));
    }
    enriched
}

/// Returns `true` strictly when `git merge-tree --write-tree` is unsupported by the installed
/// Git version (exit code 129 / usage error on Git < 2.38 such as Ubuntu 22.04's Git 2.34.1),
/// distinguishing missing CLI support from real repository or I/O errors (which must fail closed).
pub(crate) fn is_merge_tree_unsupported(output: &Output) -> bool {
    if output.status.code() == Some(129) {
        return true;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.contains("unknown option") || stderr.contains("usage: git merge-tree")
}

/// Returns `true` when `stderr` is empty or contains only non-fatal Git `warning:` / `hint:`
/// lines (guaranteed English by `LC_MESSAGES=C` + `LANGUAGE=C`), e.g. Windows CRLF notices on
/// `git diff --quiet`. Any `error:` / `fatal:` / unknown stderr line returns `false` so exit-1
/// queries still fail closed.
fn stderr_has_only_warnings(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr);
    text.lines().all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed.starts_with("warning:") || trimmed.starts_with("hint:")
    })
}

/// Validates a 40-char (SHA-1) or 64-char (SHA-256) hexadecimal Git object ID.
pub(crate) fn is_valid_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Ergonomic, fail-closed builder for executing Git commands in a repository or standalone.
pub(crate) struct GitCmd<'a> {
    git_binary: &'a Path,
    repo_path: Option<&'a Path>,
    profiles: Vec<GitExecProfile>,
    extra_configs: Vec<String>,
    envs: Vec<(OsString, OsString)>,
    args: Vec<OsString>,
    noninteractive_editor: bool,
    temp_obj_env: Option<(PathBuf, String)>,
    index_file: Option<PathBuf>,
}

impl<'a> GitCmd<'a> {
    pub(crate) fn standalone(git_binary: &'a Path) -> Self {
        Self {
            git_binary,
            repo_path: None,
            profiles: Vec::new(),
            extra_configs: Vec::new(),
            envs: Vec::new(),
            args: Vec::new(),
            noninteractive_editor: false,
            temp_obj_env: None,
            index_file: None,
        }
    }

    pub(crate) fn in_repo(git_binary: &'a Path, repo_path: &'a Path) -> Self {
        Self {
            git_binary,
            repo_path: Some(repo_path),
            profiles: Vec::new(),
            extra_configs: Vec::new(),
            envs: Vec::new(),
            args: Vec::new(),
            noninteractive_editor: false,
            temp_obj_env: None,
            index_file: None,
        }
    }

    pub(crate) fn profile(mut self, profile: GitExecProfile) -> Self {
        if !self.profiles.contains(&profile) {
            self.profiles.push(profile);
        }
        self
    }

    pub(crate) fn config(mut self, kv: impl Into<String>) -> Self {
        self.extra_configs.push(kv.into());
        self
    }

    pub(crate) fn env(mut self, key: impl AsRef<OsStr>, val: impl AsRef<OsStr>) -> Self {
        self.envs
            .push((key.as_ref().to_os_string(), val.as_ref().to_os_string()));
        self
    }

    pub(crate) fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub(crate) fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|s| s.as_ref().to_os_string()));
        self
    }

    pub(crate) fn noninteractive_editor(mut self) -> Self {
        self.noninteractive_editor = true;
        self
    }

    pub(crate) fn in_temp_objects(mut self, sim_dir: &Path, alt_objects_val: &str) -> Self {
        self.temp_obj_env = Some((sim_dir.to_path_buf(), alt_objects_val.to_string()));
        self
    }

    pub(crate) fn with_index_file(mut self, index_path: &Path) -> Self {
        self.index_file = Some(index_path.to_path_buf());
        self
    }

    fn is_config_subcommand(&self) -> bool {
        // Walk past leading global options (including two-token forms) to inspect the subcommand.
        let mut iter = self.args.iter();
        while let Some(tok) = iter.next() {
            let Some(s) = tok.to_str() else {
                return false;
            };
            if matches!(
                s,
                "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
            ) {
                let _ = iter.next();
                continue;
            }
            if s.starts_with('-') {
                continue;
            }
            return s == "config";
        }
        false
    }

    fn label(&self) -> String {
        if self.args.is_empty() {
            "git".to_string()
        } else {
            let parts: Vec<_> = self.args.iter().map(|a| a.to_string_lossy()).collect();
            format!("git {}", parts.join(" "))
        }
    }

    pub(crate) fn build_command(&self) -> Command {
        let mut cmd = base_command(self.git_binary);
        if let Some(dir) = self.repo_path {
            cmd.current_dir(dir);
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0");

        if self.noninteractive_editor {
            cmd.env("GIT_EDITOR", "true").args(["-c", "core.editor=true"]);
        }
        if let Some((ref sim_dir, ref alt_val)) = self.temp_obj_env {
            cmd.env("GIT_OBJECT_DIRECTORY", sim_dir)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", alt_val);
        }
        if let Some(ref idx) = self.index_file {
            cmd.env("GIT_INDEX_FILE", idx);
        }
        for (k, v) in &self.envs {
            cmd.env(k, v);
        }

        // Enforce UTF-8 log output automatically on every non-`config` repo command unless
        // explicitly opted out via `GitExecProfile::RawConfig`.
        let skip_utf8_output = self.profiles.contains(&GitExecProfile::RawConfig)
            || self.repo_path.is_none()
            || self.is_config_subcommand();
        if !skip_utf8_output {
            cmd.args(["-c", "i18n.logOutputEncoding=UTF-8"]);
        }

        for profile in &self.profiles {
            match profile {
                GitExecProfile::PlumbingDiff => {
                    cmd.args([
                        "-c",
                        "core.quotePath=false",
                        "-c",
                        "diff.ignoreSubmodules=none",
                        "-c",
                        "diff.relative=false",
                    ]);
                }
                GitExecProfile::CanonicalUnifiedDiff => {
                    cmd.args([
                        "-c",
                        "core.quotePath=false",
                        "-c",
                        "diff.ignoreSubmodules=none",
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
                        "diff.submodule=short",
                    ]);
                }
                GitExecProfile::PatchApply => {
                    cmd.args(["-c", "apply.ignoreWhitespace=no"]);
                }
                GitExecProfile::Utf8Write => {
                    cmd.args(["-c", "i18n.commitEncoding=UTF-8"]);
                }
                GitExecProfile::ControlledRebase => {
                    cmd.args([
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
                    ]);
                }
                GitExecProfile::LiteralPathspecs => {
                    cmd.arg("--literal-pathspecs");
                }
                GitExecProfile::RawConfig => {}
            }
        }

        for kv in &self.extra_configs {
            cmd.args(["-c", kv]);
        }
        cmd.args(&self.args);
        cmd
    }

    pub(crate) fn output(&self) -> Result<Output> {
        Ok(self.build_command().output()?)
    }

    pub(crate) fn run_bytes(&self) -> Result<Vec<u8>> {
        let output = self.output()?;
        if !output.status.success() {
            return Err(HedgehogError::GitCommandFailed {
                command: self.label(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(output.stdout)
    }

    pub(crate) fn run_utf8(&self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run_bytes()?).into_owned())
    }

    /// Runs the command returning `(stdout, stderr)` on exit 0 and `Err` on any non-zero status.
    pub(crate) fn run_utf8_with_stderr(&self) -> Result<(String, String)> {
        let output = self.output()?;
        if !output.status.success() {
            return Err(HedgehogError::GitCommandFailed {
                command: self.label(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok((
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }

    /// Runs the command feeding `stdin_data` concurrently to avoid pipe deadlocks and preserve
    /// real Git stderr when Git exits early (`BrokenPipe`).
    pub(crate) fn run_with_stdin_bytes_and_stderr(&self, stdin_data: &[u8]) -> Result<(String, String)> {
        let mut cmd = self.build_command();
        cmd.stdin(Stdio::piped())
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
                command: self.label(),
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
    }

    pub(crate) fn run_with_stdin_bytes(&self, stdin_data: &[u8]) -> Result<String> {
        self.run_with_stdin_bytes_and_stderr(stdin_data)
            .map(|(stdout, _)| stdout)
    }

    pub(crate) fn run_with_stdin(&self, stdin_data: &str) -> Result<String> {
        self.run_with_stdin_bytes(stdin_data.as_bytes())
    }

    /// Streams Git stdout with a strict byte ceiling, killing the child immediately on overflow
    /// so huge diffs or binary files never exhaust memory.
    pub(crate) fn run_bytes_limited(&self, max_bytes: u64, limit_msg: &str) -> Result<Vec<u8>> {
        let mut cmd = self.build_command();
        let mut child = cmd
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
                    command: self.label(),
                    stderr: String::from_utf8_lossy(&errors.join().expect("stderr reader"))
                        .trim()
                        .to_owned(),
                });
            }
            Ok(bytes)
        })
    }

    /// Fail-closed predicate execution: exit 0 => `Ok(true)`, exit 1 with no error lines on
    /// stderr => `Ok(false)`, any other exit code or error stderr => `Err(GitCommandFailed)`.
    pub(crate) fn run_bool_exit0_or_1(&self) -> Result<bool> {
        let output = self.output()?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) if stderr_has_only_warnings(&output.stderr) => Ok(false),
            _ => Err(HedgehogError::GitCommandFailed {
                command: self.label(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }),
        }
    }

    /// Fail-closed optional query execution: exit 0 => `Ok(Some(stdout))`, exit 1 with no error
    /// lines on stderr => `Ok(None)`, any other exit code or error stderr =>
    /// `Err(GitCommandFailed)`.
    pub(crate) fn run_optional_exit0_or_1(&self) -> Result<Option<String>> {
        let output = self.output()?;
        match output.status.code() {
            Some(0) => Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned())),
            Some(1) if stderr_has_only_warnings(&output.stderr) => Ok(None),
            _ => Err(HedgehogError::GitCommandFailed {
                command: self.label(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }),
        }
    }

    /// Fail-closed execution of `git merge-tree --write-tree --no-messages ...`:
    /// - exit 0 or 1 with valid 40/64-char hex tree OID on line 1 => `Ok(MergeTreeOutcome::Tree)`
    /// - exit 129 / `unknown option` (Git < 2.38) => `Ok(MergeTreeOutcome::Unsupported)`
    /// - any other error or malformed output => `Err(...)`
    pub(crate) fn run_merge_tree(&self) -> Result<MergeTreeOutcome> {
        let output = self.output()?;
        if matches!(output.status.code(), Some(0 | 1)) {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let Some(tree_oid) = stdout.lines().next().map(str::trim) else {
                return Err(HedgehogError::Parse(
                    "Unexpected empty output from git merge-tree --write-tree".into(),
                ));
            };
            if !is_valid_oid(tree_oid) {
                return Err(HedgehogError::Parse(format!(
                    "Invalid tree OID from git merge-tree --write-tree: {tree_oid}"
                )));
            }
            Ok(MergeTreeOutcome::Tree(tree_oid.to_string()))
        } else if is_merge_tree_unsupported(&output) {
            Ok(MergeTreeOutcome::Unsupported)
        } else {
            Err(HedgehogError::GitCommandFailed {
                command: self.label(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }
}

/// Runs `f` over bounded path slices so Windows' 32 KiB command-line limit is never exceeded
/// without duplicating chunking loops across `stage_all`, `unrelated_rebase_dirty_snapshot`, etc.
pub(crate) fn for_each_path_chunk<T, F>(
    paths: &[T],
    max_bytes: usize,
    max_items: usize,
    mut f: F,
) -> Result<()>
where
    T: AsRef<str>,
    F: FnMut(&[T]) -> Result<()>,
{
    let mut start = 0;
    while start < paths.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < paths.len() {
            let add = paths[end].as_ref().len() + 3;
            if end > start && (bytes + add > max_bytes || end - start >= max_items) {
                break;
            }
            bytes += add;
            end += 1;
        }
        f(&paths[start..end])?;
        start = end;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_exec::GitEngine;
    use std::collections::HashMap;
    use std::ffi::OsStr;

    fn test_repo() -> GitEngine {
        let dir = std::env::temp_dir().join(format!("hedgehog_gitcmd_{}", uuid::Uuid::new_v4()));
        let engine = GitEngine::init_repo(&dir, "main").unwrap();
        for (k, v) in [
            ("user.name", "Hedgehog CI"),
            ("user.email", "ci@git-hedgehog.app"),
            ("commit.gpgSign", "false"),
        ] {
            engine.run_git(&["config", "--local", k, v]).unwrap();
        }
        std::fs::write(engine.repo_path.join("a.txt"), "initial\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("initial", false, false).unwrap();
        engine
    }

    #[test]
    fn git_cmd_scrubs_env_and_applies_utf8_output_except_on_config_and_raw_profile() {
        let bin = Path::new("git");
        let repo = Path::new(".");

        let log_cmd = GitCmd::in_repo(bin, repo)
            .profile(GitExecProfile::Utf8Write)
            .profile(GitExecProfile::ControlledRebase)
            .profile(GitExecProfile::LiteralPathspecs)
            .args(["log", "-1"])
            .build_command();
        let envs: HashMap<&OsStr, Option<&OsStr>> = log_cmd.get_envs().collect();
        for var in SCRUBBED_GIT_ENV_VARS {
            assert_eq!(
                envs.get(OsStr::new(var)),
                Some(&None),
                "must scrub inherited {var}"
            );
        }
        assert_eq!(envs.get(OsStr::new("LC_ALL")), Some(&None));
        assert_eq!(envs.get(OsStr::new("LC_MESSAGES")), Some(&Some(OsStr::new("C"))));
        assert_eq!(envs.get(OsStr::new("LANGUAGE")), Some(&Some(OsStr::new("C"))));
        assert_eq!(
            envs.get(OsStr::new("GIT_TERMINAL_PROMPT")),
            Some(&Some(OsStr::new("0")))
        );

        let args: Vec<String> = log_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "i18n.logOutputEncoding=UTF-8"));
        assert!(args.iter().any(|a| a == "i18n.commitEncoding=UTF-8"));
        assert!(args.iter().any(|a| a == "rebase.autoStash=false"));
        assert!(args.iter().any(|a| a == "rebase.rebaseMerges=false"));
        assert!(args.iter().any(|a| a == "rebase.autoSquash=false"));
        assert!(args.iter().any(|a| a == "rebase.updateRefs=false"));
        assert!(args.iter().any(|a| a == "rebase.backend=merge"));
        assert!(args.iter().any(|a| a == "--literal-pathspecs"));

        for cmd in [
            GitCmd::in_repo(bin, repo)
                .args(["config", "--get", "i18n.logOutputEncoding"])
                .build_command(),
            GitCmd::in_repo(bin, repo)
                .args(["-c", "color.ui=false", "config", "--get", "user.name"])
                .build_command(),
            GitCmd::in_repo(bin, repo)
                .profile(GitExecProfile::RawConfig)
                .args(["log", "-1"])
                .build_command(),
            GitCmd::standalone(bin).arg("--version").build_command(),
        ] {
            let cmd_args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert!(
                !cmd_args.iter().any(|a| a == "i18n.logOutputEncoding=UTF-8"),
                "must NOT override i18n.logOutputEncoding on config/raw/standalone: {cmd_args:?}"
            );
        }
    }

    #[test]
    fn fail_closed_exit_helpers_distinguish_false_none_unsupported_and_real_errors() {
        let engine = test_repo();

        // run_bool_exit0_or_1
        assert!(
            engine
                .git_cmd()
                .args(["diff", "--quiet"])
                .run_bool_exit0_or_1()
                .unwrap()
        );
        std::fs::write(engine.repo_path.join("a.txt"), "modified\n").unwrap();
        assert!(
            !engine
                .git_cmd()
                .args(["diff", "--quiet"])
                .run_bool_exit0_or_1()
                .unwrap()
        );
        assert!(
            engine
                .git_cmd()
                .args(["diff", "--quiet", "nonexistent-rev-xyz"])
                .run_bool_exit0_or_1()
                .is_err(),
            "bad revision must fail closed instead of returning Ok(false)"
        );

        // run_optional_exit0_or_1
        assert_eq!(
            engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--get", "user.name"])
                .run_optional_exit0_or_1()
                .unwrap()
                .as_deref()
                .map(str::trim),
            Some("Hedgehog CI")
        );
        assert_eq!(
            engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--get", "hedgehog.missing.key"])
                .run_optional_exit0_or_1()
                .unwrap(),
            None
        );
        assert!(
            engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--get", "invalid_key_without_section"])
                .run_optional_exit0_or_1()
                .is_err(),
            "exit 1 with error stderr must still fail closed"
        );
        assert!(
            engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--get", "--bogus-flag"])
                .run_optional_exit0_or_1()
                .is_err(),
            "invalid config flag must fail closed instead of returning Ok(None)"
        );

        // run_merge_tree
        std::fs::write(engine.repo_path.join("a.txt"), "initial\n").unwrap();
        engine.create_branch("side", None, true).unwrap();
        std::fs::write(engine.repo_path.join("side.txt"), "side\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("side commit", false, false).unwrap();
        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("main.txt"), "main\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("main commit", false, false).unwrap();

        let outcome = engine
            .git_cmd()
            .args(["merge-tree", "--write-tree", "--no-messages", "main", "side"])
            .run_merge_tree()
            .unwrap();
        match outcome {
            MergeTreeOutcome::Tree(oid) => {
                assert!(is_valid_oid(&oid), "must return valid hex OID: {oid}");
                // Corrupt/non-existent commit must fail closed, never return Unsupported.
                assert!(
                    engine
                        .git_cmd()
                        .args([
                            "merge-tree",
                            "--write-tree",
                            "--no-messages",
                            "0000000000000000000000000000000000000000",
                            "side",
                        ])
                        .run_merge_tree()
                        .is_err(),
                    "missing OID in merge-tree must fail closed"
                );
            }
            MergeTreeOutcome::Unsupported => {
                // Allowed only on Git < 2.38.
            }
        }

        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn for_each_path_chunk_respects_byte_and_item_caps_without_dropping_items() {
        let mut empty_calls = 0usize;
        for_each_path_chunk::<&str, _>(&[], 10, 2, |_| {
            empty_calls += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(empty_calls, 0);

        let items = vec![
            "a.rs",
            "b.rs",
            "c.rs",
            "very_long_single_filename_exceeding_cap.rs",
            "d.rs",
            "e.rs",
        ];
        let mut chunks: Vec<Vec<&str>> = Vec::new();
        for_each_path_chunk(&items, 16, 2, |slice| {
            chunks.push(slice.to_vec());
            Ok(())
        })
        .unwrap();
        assert!(chunks.iter().all(|c| c.len() <= 2));
        let flattened: Vec<&str> = chunks.into_iter().flatten().collect();
        assert_eq!(flattened, items);
    }
}
