use crate::error::{HedgehogError, Result};
use crate::git_cmd::GitExecProfile;
use crate::git_exec::GitEngine;
use crate::models::{RepoState, ResetMode};
use crate::txn::HeadSnapshot;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const MAX_UNDO_HISTORY: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UndoActionKind {
    Checkout {
        from_ref: String,
        to_ref: String,
        #[serde(default)]
        from_oid: Option<String>,
        #[serde(default)]
        to_oid: Option<String>,
    },
    Commit {
        prev_oid: String,
        commit_oid: String,
        branch: Option<String>,
        message: String,
    },
    DeleteBranch {
        branch_name: String,
        branch_oid: String,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        config_entries: Vec<(String, String)>,
    },
    Reset {
        prev_oid: String,
        target_oid: String,
        branch: Option<String>,
        mode: ResetMode,
        /// Captured via `git write-tree` before a `Mixed` reset so Undo restores staged changes verbatim.
        #[serde(default)]
        prev_index_tree: Option<String>,
    },
    DiscardUntracked {
        file_path: String,
        recovery_id: String,
        blob: String,
    },
    DiscardPatch {
        file_path: String,
        patch: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        head_oid: Option<String>,
    },
}

const MAX_UNDO_TOTAL_BYTES: usize = 32 * 1024 * 1024;
static NEXT_UNDO_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoEntry {
    #[serde(default)]
    pub id: u64,
    pub label: String,
    pub action: UndoActionKind,
    pub timestamp: i64,
}

impl UndoActionKind {
    fn approx_bytes(&self) -> usize {
        match self {
            Self::DiscardPatch { patch, .. } => patch.len(),
            _ => 256,
        }
    }
}

/// Bounded Undo / Redo manager (capped at 50 entries and 32 MiB stored patches).
#[derive(Debug, Default)]
pub struct UndoManager {
    undo_stack: VecDeque<UndoEntry>,
    redo_stack: VecDeque<UndoEntry>,
}

impl UndoManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, label: impl Into<String>, action: UndoActionKind) {
        self.redo_stack.clear();
        let id = NEXT_UNDO_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.undo_stack.push_back(UndoEntry {
            id,
            label: label.into(),
            action,
            timestamp: chrono::Utc::now().timestamp(),
        });
        let mut total_bytes: usize = self.undo_stack.iter().map(|e| e.action.approx_bytes()).sum();
        while self.undo_stack.len() > MAX_UNDO_HISTORY
            || (self.undo_stack.len() > 1 && total_bytes > MAX_UNDO_TOTAL_BYTES)
        {
            if let Some(evicted) = self.undo_stack.pop_front() {
                total_bytes = total_bytes.saturating_sub(evicted.action.approx_bytes());
            } else {
                break;
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn next_undo_label(&self) -> Option<&str> {
        self.undo_stack.back().map(|e| e.label.as_str())
    }

    pub fn next_redo_label(&self) -> Option<&str> {
        self.redo_stack.back().map(|e| e.label.as_str())
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub fn clear_redo(&mut self) {
        self.redo_stack.clear();
    }

    pub fn discard_top(&mut self, redo: bool) -> bool {
        if redo {
            self.redo_stack.pop_back().is_some()
        } else {
            self.undo_stack.pop_back().is_some()
        }
    }

    pub fn peek(&self, redo: bool) -> Option<UndoEntry> {
        if redo {
            self.redo_stack.back().cloned()
        } else {
            self.undo_stack.back().cloned()
        }
    }

    pub fn commit_replayed(&mut self, redo: bool, expected_id: u64) -> Option<String> {
        let (source, destination, verb) = if redo {
            (&mut self.redo_stack, &mut self.undo_stack, "Redone")
        } else {
            (&mut self.undo_stack, &mut self.redo_stack, "Undone")
        };
        if source.back().is_some_and(|e| e.id == expected_id) {
            let entry = source.pop_back().expect("entry checked above");
            let report = format!("{verb}: {}", entry.label);
            destination.push_back(entry);
            Some(report)
        } else {
            None
        }
    }

    pub fn undo(&mut self, engine: &GitEngine) -> Result<String> {
        self.replay(engine, false)
    }

    pub fn redo(&mut self, engine: &GitEngine) -> Result<String> {
        self.replay(engine, true)
    }

    fn replay(&mut self, engine: &GitEngine, redo: bool) -> Result<String> {
        let (source, destination, empty, verb) = if redo {
            (
                &mut self.redo_stack,
                &mut self.undo_stack,
                HedgehogError::NothingToRedo,
                "Redone",
            )
        } else {
            (
                &mut self.undo_stack,
                &mut self.redo_stack,
                HedgehogError::NothingToUndo,
                "Undone",
            )
        };
        // Do not consume the user's recovery history if Git rejects this operation.
        source.back().ok_or(empty)?.action.replay(engine, redo)?;
        let entry = source.pop_back().expect("entry checked above");
        let report = format!("{verb}: {}", entry.label);
        destination.push_back(entry);
        Ok(report)
    }
}

fn current_branch(engine: &GitEngine) -> Result<Option<String>> {
    engine.current_branch_name()
}

fn verify_head(engine: &GitEngine, oid: &str, branch: &Option<String>) -> Result<()> {
    HeadSnapshot::from_parts(branch.clone(), Some(oid.to_string()))
        .verify_unchanged(engine, "HEAD or the current branch changed since this operation")
}

fn verify_index(engine: &GitEngine, oid: &str) -> Result<()> {
    engine
        .run_git(&[
            "diff",
            "--cached",
            "--no-ext-diff",
            "--quiet",
            "--ignore-submodules=none",
            oid,
            "--",
        ])
        .map_err(|_| {
            HedgehogError::InvalidOperation("Staged files no longer match the recorded state".into())
        })?;
    Ok(())
}

fn checkout(
    engine: &GitEngine,
    expected: &str,
    expected_oid: Option<&str>,
    target: &str,
    target_oid: Option<&str>,
) -> Result<()> {
    let is_branch = |name: &str| {
        engine
            .run_git(&["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")])
            .is_ok()
    };
    let resolve = |name: &str| {
        engine.run_git(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ])
    };
    let matches = match current_branch(engine)? {
        Some(branch) => branch == expected,
        None => {
            let head_oid = resolve("HEAD")?;
            if let Some(exp_oid) = expected_oid {
                head_oid.trim() == exp_oid.trim()
            } else {
                !is_branch(expected) && head_oid == resolve(expected)?
            }
        }
    };
    if !matches {
        return Err(HedgehogError::InvalidOperation(
            "Checkout target has changed".into(),
        ));
    }
    // Unlike checkout, switch cannot restore a similarly named working file
    // if the recorded branch was deleted outside the app. Guard untracked/ignored
    // local files before switching so Undo Checkout never silently overwrites them.
    if is_branch(target) {
        engine.check_ignored_file_conflicts(&format!("refs/heads/{target}"))?;
        engine.run_git(&["switch", "--no-guess", "--", target])?;
    } else if let Some(oid) = target_oid {
        let trimmed = oid.trim();
        engine.check_ignored_file_conflicts(trimmed)?;
        engine.run_git(&["switch", "--detach", "--", trimmed])?;
    } else {
        let resolved = resolve(target)?;
        let trimmed = resolved.trim();
        engine.check_ignored_file_conflicts(trimmed)?;
        engine.run_git(&["switch", "--detach", "--", trimmed])?;
    }
    Ok(())
}

impl GitEngine {
    /// Check the exact branch and tip the user saw before applying a reset.
    /// For `ResetMode::Mixed`, snapshots the pre-reset index tree via `git write-tree`
    /// so Undo can restore previously staged changes losslessly.
    pub fn reset_from(
        &self,
        expected_oid: &str,
        branch: &Option<String>,
        target: &str,
        mode: ResetMode,
    ) -> Result<Option<String>> {
        verify_head(self, expected_oid, branch)?;
        let prev_index_tree = if mode == ResetMode::Mixed {
            Some(self.run_git(&["write-tree"])?.trim().to_string())
        } else {
            None
        };
        self.reset(target, mode)?;
        Ok(prev_index_tree)
    }
}

impl UndoActionKind {
    pub fn replay(&self, engine: &GitEngine, redo: bool) -> Result<()> {
        if engine.detect_repo_state() != RepoState::Clean {
            return Err(HedgehogError::InvalidOperation(
                "Finish the current Git operation first".into(),
            ));
        }
        match self {
            Self::Checkout {
                from_ref,
                to_ref,
                from_oid,
                to_oid,
            } => {
                if redo {
                    checkout(engine, from_ref, from_oid.as_deref(), to_ref, to_oid.as_deref())?;
                } else {
                    checkout(engine, to_ref, to_oid.as_deref(), from_ref, from_oid.as_deref())?;
                }
            }
            Self::Commit {
                prev_oid,
                commit_oid,
                branch,
                ..
            } => {
                let (expected, target) = if redo {
                    (prev_oid, commit_oid)
                } else {
                    (commit_oid, prev_oid)
                };
                verify_head(engine, expected, branch)?;
                // A stale pre-commit summary must never skip unrelated commits.
                if engine
                    .run_git(&[
                        "rev-parse",
                        "--verify",
                        "--end-of-options",
                        &format!("{commit_oid}^1"),
                    ])?
                    .trim()
                    != prev_oid
                {
                    return Err(HedgehogError::InvalidOperation(
                        "The recorded commit parent changed".into(),
                    ));
                }
                if redo {
                    verify_index(engine, commit_oid)?;
                }
                // Restore the original object, including its signature, author,
                // timestamps and parents, without creating another commit.
                engine.reset(target, ResetMode::Soft)?;
            }
            Self::DeleteBranch {
                branch_name,
                branch_oid,
                force,
                config_entries,
            } => {
                if redo {
                    let tip = engine.run_git(&[
                        "show-ref",
                        "--verify",
                        "--hash",
                        &format!("refs/heads/{branch_name}"),
                    ])?;
                    if tip.trim() != branch_oid {
                        return Err(HedgehogError::InvalidOperation(
                            "The restored branch has moved".into(),
                        ));
                    }
                    let flag = if *force { "-D" } else { "-d" };
                    engine.run_git(&["branch", flag, "--", branch_name])?;
                } else {
                    engine.run_git(&["branch", "--", branch_name, branch_oid])?;
                    engine.restore_branch_config(branch_name, config_entries)?;
                }
            }
            Self::Reset {
                prev_oid,
                target_oid,
                branch,
                mode,
                prev_index_tree,
            } => {
                let (expected, target) = if redo {
                    (prev_oid, target_oid)
                } else {
                    (target_oid, prev_oid)
                };
                verify_head(engine, expected, branch)?;
                match mode {
                    ResetMode::Hard => {
                        return Err(HedgehogError::InvalidOperation(
                            "Cannot replay a hard reset".into(),
                        ));
                    }
                    ResetMode::Mixed => {
                        if redo {
                            if let Some(tree) = prev_index_tree {
                                let cur_tree = engine.run_git(&["write-tree"])?;
                                if cur_tree.trim() != tree.trim() {
                                    return Err(HedgehogError::InvalidOperation(
                                        "Staged files no longer match the recorded state".into(),
                                    ));
                                }
                            } else {
                                verify_index(engine, prev_oid)?;
                            }
                            engine.reset(target_oid, ResetMode::Mixed)?;
                        } else {
                            verify_index(engine, target_oid)?;
                            if let Some(tree) = prev_index_tree {
                                let tree_oid = tree.trim();
                                // Verify the unreferenced index tree snapshot STILL exists before
                                // moving HEAD so a pruned object never desynchronizes HEAD & index.
                                engine
                                    .run_git(&["cat-file", "-e", &format!("{tree_oid}^{{tree}}")])
                                    .map_err(|_| {
                                        HedgehogError::InvalidOperation(
                                            "Previous staged index snapshot is no longer available in the Git object store.".into(),
                                        )
                                    })?;
                                engine.reset(prev_oid, ResetMode::Soft)?;
                                if let Err(e) = engine.run_git(&["read-tree", tree_oid]) {
                                    // Roll HEAD back to `target_oid` so HEAD and index never stay
                                    // permanently desynchronized if `read-tree` fails.
                                    if let Err(rb_err) = engine.reset(target_oid, ResetMode::Soft) {
                                        return Err(HedgehogError::InvalidOperation(format!(
                                            "Failed to restore previous staged index ({e}) and could not roll back HEAD ({rb_err})"
                                        )));
                                    }
                                    return Err(e);
                                }
                            } else {
                                engine.reset(prev_oid, ResetMode::Mixed)?;
                            }
                        }
                    }
                    ResetMode::Soft => {
                        engine.reset(target, ResetMode::Soft)?;
                    }
                }
            }
            Self::DiscardUntracked {
                file_path,
                recovery_id,
                blob,
            } => {
                engine.replay_untracked(file_path, recovery_id, blob, redo)?;
            }
            Self::DiscardPatch {
                patch,
                branch,
                head_oid,
                ..
            } => {
                if let Some(expected_oid) = head_oid.as_deref() {
                    verify_head(engine, expected_oid, branch)?;
                }
                // Never use --3way (writes the index) or checkout (discards
                // subsequent edits). Pass explicit `-p1` matching canonical `a/`/`b/`
                // headers so patches never target another file. Git fails atomically on
                // conflicting hunks.
                let mut cmd = engine.git_cmd().profile(GitExecProfile::PatchApply).args([
                    "apply",
                    "-p1",
                    "--whitespace=nowarn",
                ]);
                if redo {
                    cmd = cmd.arg("--reverse");
                }
                cmd.run_with_stdin(patch)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> GitEngine {
        let path = std::env::temp_dir().join(format!("hedgehog_undo_{}", uuid::Uuid::new_v4()));
        let engine = GitEngine::init_repo(path, "main").unwrap();
        for (key, value) in [
            ("user.name", "Hedgehog CI"),
            ("user.email", "ci@git-hedgehog.app"),
            ("commit.gpgSign", "false"),
            ("core.autocrlf", "false"),
        ] {
            engine.run_git(&["config", key, value]).unwrap();
        }
        std::fs::write(engine.repo_path.join("file"), "first\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();
        engine
    }

    fn oid(engine: &GitEngine, name: &str) -> String {
        engine
            .run_git(&["rev-parse", "--verify", name])
            .unwrap()
            .trim()
            .to_owned()
    }

    fn commit(engine: &GitEngine) -> String {
        engine.write_working_file("file", "second\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("second", false, false).unwrap();
        oid(engine, "HEAD")
    }

    #[test]
    fn commit_replay_checks_branch_head_and_index_and_retains_failed_entries() {
        let engine = repo();
        let prev_oid = oid(&engine, "HEAD");
        let commit_oid = commit(&engine);
        let mut history = UndoManager::new();
        history.push(
            "commit",
            UndoActionKind::Commit {
                prev_oid: prev_oid.clone(),
                commit_oid: commit_oid.clone(),
                branch: Some("main".into()),
                message: "must not create another commit".into(),
            },
        );
        engine.create_branch("other", None, true).unwrap();
        assert!(history.undo(&engine).is_err());
        assert_eq!(history.next_undo_label(), Some("commit"));
        engine.checkout("main").unwrap();
        engine
            .run_git(&["commit", "--allow-empty", "-m", "external"])
            .unwrap();
        assert!(history.undo(&engine).is_err());
        assert_eq!(oid(&engine, "HEAD^"), commit_oid);
        engine.reset(&commit_oid, ResetMode::Soft).unwrap();
        history.undo(&engine).unwrap();
        assert_eq!(oid(&engine, "HEAD"), prev_oid);

        engine.unstage_all().unwrap();
        assert!(history.redo(&engine).is_err());
        assert_eq!(history.next_redo_label(), Some("commit"));
        assert_eq!(oid(&engine, "HEAD"), prev_oid);
        engine.stage_all().unwrap();
        history.redo(&engine).unwrap();
        assert_eq!(oid(&engine, "HEAD"), commit_oid);
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn reset_checks_the_original_branch_and_tip() {
        let engine = repo();
        let old = oid(&engine, "HEAD");
        let new = commit(&engine);
        let branch = Some("main".to_string());
        assert!(engine.reset_from(&old, &branch, &old, ResetMode::Soft).is_err());
        assert_eq!(oid(&engine, "HEAD"), new);
        engine.create_branch("other", None, true).unwrap();
        std::fs::write(engine.repo_path.join("file"), "protected").unwrap();
        assert!(engine.reset_from(&new, &branch, &old, ResetMode::Hard).is_err());
        assert_eq!(
            std::fs::read(engine.repo_path.join("file")).unwrap(),
            b"protected"
        );
        engine
            .reset_from(&new, &Some("other".into()), &old, ResetMode::Soft)
            .unwrap();
        assert_eq!(oid(&engine, "HEAD"), old);
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn mixed_reset_replay_preserves_new_staged_changes() {
        let engine = repo();
        let target_oid = oid(&engine, "HEAD");
        let prev_oid = commit(&engine);
        let mut history = UndoManager::new();
        let mode = ResetMode::Mixed;
        engine.reset(&target_oid, mode).unwrap();
        history.push(
            "reset",
            UndoActionKind::Reset {
                prev_oid: prev_oid.clone(),
                target_oid: target_oid.clone(),
                branch: Some("main".into()),
                mode,
                prev_index_tree: None,
            },
        );
        engine.stage_all().unwrap();
        assert!(history.undo(&engine).is_err());
        assert_eq!(oid(&engine, "HEAD"), target_oid);
        assert_eq!(oid(&engine, ":file"), oid(&engine, &format!("{prev_oid}:file")));
        engine.unstage_all().unwrap();
        history.undo(&engine).unwrap();
        assert_eq!(oid(&engine, "HEAD"), prev_oid);
        history.redo(&engine).unwrap();
        assert_eq!(oid(&engine, "HEAD"), target_oid);
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn mixed_reset_undo_restores_previous_staged_index_and_redoes() {
        let engine = repo();
        let target_oid = oid(&engine, "HEAD");
        let prev_oid = commit(&engine);

        // Stage a brand-new edit on top of `prev_oid` BEFORE running Mixed Reset.
        engine
            .write_working_file("file", "staged-before-reset\n")
            .unwrap();
        engine.stage_file("file").unwrap();
        let staged_blob_before = oid(&engine, ":file");
        assert_ne!(staged_blob_before, oid(&engine, &format!("{prev_oid}:file")));

        let branch = Some("main".to_string());
        let prev_index_tree = engine
            .reset_from(&prev_oid, &branch, &target_oid, ResetMode::Mixed)
            .unwrap();
        assert!(prev_index_tree.is_some());
        assert_eq!(oid(&engine, "HEAD"), target_oid);
        assert_eq!(oid(&engine, ":file"), oid(&engine, &format!("{target_oid}:file")));

        let mut history = UndoManager::new();
        history.push(
            "mixed reset",
            UndoActionKind::Reset {
                prev_oid: prev_oid.clone(),
                target_oid: target_oid.clone(),
                branch,
                mode: ResetMode::Mixed,
                prev_index_tree,
            },
        );

        // Undo must restore BOTH HEAD=prev_oid AND the exact staged blob from before the reset.
        history.undo(&engine).unwrap();
        assert_eq!(oid(&engine, "HEAD"), prev_oid);
        assert_eq!(oid(&engine, ":file"), staged_blob_before);
        assert_eq!(engine.read_working_file("file").unwrap(), "staged-before-reset\n");

        // Redo must verify that restored index matches and return to target_oid.
        history.redo(&engine).unwrap();
        assert_eq!(oid(&engine, "HEAD"), target_oid);
        assert_eq!(oid(&engine, ":file"), oid(&engine, &format!("{target_oid}:file")));
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn redo_refuses_to_delete_a_restored_branch_that_has_moved() {
        let engine = repo();
        let branch_oid = oid(&engine, "HEAD");
        let next = commit(&engine);
        let mut history = UndoManager::new();
        history.push(
            "delete",
            UndoActionKind::DeleteBranch {
                branch_name: "restored".into(),
                branch_oid,
                force: false,
                config_entries: Vec::new(),
            },
        );
        history.undo(&engine).unwrap();
        history.redo(&engine).unwrap();
        history.undo(&engine).unwrap();
        engine.run_git(&["branch", "-f", "restored", &next]).unwrap();
        assert!(history.redo(&engine).is_err());
        assert_eq!(oid(&engine, "restored"), next);
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn discard_replay_preserves_the_index_and_unrelated_edits() {
        let engine = repo();
        let base = "staged\n1\n2\n3\n4\n5\n6\n7\n8\n";
        let modified = base.replace("staged", "unstaged");
        engine.write_working_file("file", base).unwrap();
        engine.stage_all().unwrap();
        engine.write_working_file("file", &modified).unwrap();
        let patch = engine
            .run_git(&["diff", "--binary", "--no-color", "--", "file"])
            .unwrap();
        engine.discard_file("file", false).unwrap();
        let mut history = UndoManager::new();
        history.push(
            "discard",
            UndoActionKind::DiscardPatch {
                file_path: "file".into(),
                patch,
                branch: None,
                head_oid: None,
            },
        );
        history.undo(&engine).unwrap();
        assert_eq!(engine.run_git(&["show", ":file"]).unwrap(), base);
        assert_eq!(engine.read_working_file("file").unwrap(), modified);
        engine
            .write_working_file("file", &modified.replace('8', "later"))
            .unwrap();
        history.redo(&engine).unwrap();
        assert_eq!(
            engine.read_working_file("file").unwrap(),
            base.replace('8', "later")
        );
        assert_eq!(engine.run_git(&["show", ":file"]).unwrap(), base);
        engine.write_working_file("file", "conflict\n").unwrap();
        assert!(history.undo(&engine).is_err());
        assert_eq!(engine.read_working_file("file").unwrap(), "conflict\n");
        assert!(history.can_undo());
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn delete_branch_undo_restores_upstream_and_branch_config() {
        let engine = repo();
        engine.create_branch("feat/upstream", None, false).unwrap();
        engine
            .run_git(&["config", "--local", "branch.feat/upstream.remote", "origin"])
            .unwrap();
        engine
            .run_git(&[
                "config",
                "--local",
                "branch.feat/upstream.merge",
                "refs/heads/feat/upstream",
            ])
            .unwrap();
        engine
            .run_git(&["config", "--local", "branch.feat/upstream.rebase", "true"])
            .unwrap();

        let deleted = engine
            .delete_branch_with_metadata("feat/upstream", false)
            .unwrap();
        assert!(deleted.config_entries.len() >= 3);
        assert!(
            engine
                .run_git(&["config", "--local", "--get", "branch.feat/upstream.remote"])
                .is_err()
        );

        let mut history = UndoManager::new();
        history.push(
            "delete feat/upstream",
            UndoActionKind::DeleteBranch {
                branch_name: "feat/upstream".into(),
                branch_oid: deleted.oid,
                force: false,
                config_entries: deleted.config_entries,
            },
        );
        history.undo(&engine).unwrap();
        assert_eq!(
            engine
                .run_git(&["config", "--local", "--get", "branch.feat/upstream.remote"])
                .unwrap()
                .trim(),
            "origin"
        );
        assert_eq!(
            engine
                .run_git(&["config", "--local", "--get", "branch.feat/upstream.merge"])
                .unwrap()
                .trim(),
            "refs/heads/feat/upstream"
        );
        assert_eq!(
            engine
                .run_git(&["config", "--local", "--get", "branch.feat/upstream.rebase"])
                .unwrap()
                .trim(),
            "true"
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn delete_branch_undo_never_modifies_dotted_sibling_branch_config() {
        let engine = repo();
        engine.create_branch("feature", None, false).unwrap();
        engine.create_branch("feature.2", None, false).unwrap();
        engine
            .run_git(&["config", "--local", "branch.feature.remote", "origin"])
            .unwrap();
        engine
            .run_git(&["config", "--local", "branch.feature.merge", "refs/heads/feature"])
            .unwrap();
        engine
            .run_git(&["config", "--local", "branch.feature.2.remote", "upstream"])
            .unwrap();
        engine
            .run_git(&[
                "config",
                "--local",
                "branch.feature.2.merge",
                "refs/heads/feature.2",
            ])
            .unwrap();

        let deleted = engine.delete_branch_with_metadata("feature", false).unwrap();
        assert!(
            deleted
                .config_entries
                .iter()
                .all(|(k, _)| !k.starts_with("branch.feature.2.")),
            "deleting `feature` must never capture `branch.feature.2.*` keys: {:?}",
            deleted.config_entries
        );

        // Change `feature.2`'s remote AFTER deleting `feature`, then Undo `feature` delete.
        engine
            .run_git(&["config", "--local", "branch.feature.2.remote", "fork"])
            .unwrap();
        let mut history = UndoManager::new();
        history.push(
            "delete feature",
            UndoActionKind::DeleteBranch {
                branch_name: "feature".into(),
                branch_oid: deleted.oid,
                force: false,
                config_entries: deleted.config_entries,
            },
        );
        history.undo(&engine).unwrap();

        // `feature.2` must keep ONLY `"fork"` (not duplicated or overwritten with `"upstream"`!).
        let sibling_remotes = engine
            .run_git(&["config", "--local", "--get-all", "branch.feature.2.remote"])
            .unwrap();
        assert_eq!(sibling_remotes.lines().collect::<Vec<_>>(), vec!["fork"]);
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn checkout_undo_refuses_to_overwrite_ignored_local_file() {
        let engine = repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "secret.env\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("add gitignore", false, false).unwrap();

        // Branch `with-secret` tracks `secret.env`, `main` does not.
        engine.create_branch("with-secret", None, true).unwrap();
        std::fs::write(engine.repo_path.join("secret.env"), "TRACKED_SECRET\n").unwrap();
        engine.run_git(&["add", "-f", "secret.env"]).unwrap();
        engine.commit("track secret.env", false, false).unwrap();
        let from_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // Checkout `main`, then create an ignored local `secret.env`.
        engine.checkout("main").unwrap();
        let to_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        std::fs::write(engine.repo_path.join("secret.env"), "MY_LOCAL_SECRET\n").unwrap();

        let mut history = UndoManager::new();
        history.push(
            "checkout main",
            UndoActionKind::Checkout {
                from_ref: "with-secret".into(),
                to_ref: "main".into(),
                from_oid: Some(from_oid),
                to_oid: Some(to_oid),
            },
        );
        let err = history
            .undo(&engine)
            .expect_err("Undo Checkout must refuse to overwrite ignored local file");
        assert!(err.to_string().contains("secret.env"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
            "MY_LOCAL_SECRET\n"
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn discard_patch_undo_and_redo_succeed_when_diff_context_is_zero() {
        let engine = repo();
        engine
            .write_working_file("file", "line1\nline2\nline3\nline4\nline5\n")
            .unwrap();
        engine.stage_all().unwrap();
        engine.commit("multiline base", false, false).unwrap();

        // Force `diff.context=0`: `discard_patch` MUST still capture `-U3` context so Undo works.
        engine.run_git(&["config", "diff.context", "0"]).unwrap();
        engine
            .write_working_file("file", "line1\nline2\nEDITED\nline4\nline5\n")
            .unwrap();

        let patch = engine.discard_patch("file").unwrap();
        assert!(
            patch.contains(" line1\n"),
            "discard_patch must override diff.context=0 with explicit -U3 context: {patch:?}"
        );
        let (branch, head_oid) = engine.head_snapshot();
        engine.discard_file("file", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("file")).unwrap(),
            "line1\nline2\nline3\nline4\nline5\n"
        );

        let mut history = UndoManager::new();
        history.push(
            "discard file",
            UndoActionKind::DiscardPatch {
                file_path: "file".into(),
                patch,
                branch,
                head_oid,
            },
        );
        history.undo(&engine).unwrap();
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("file")).unwrap(),
            "line1\nline2\nEDITED\nline4\nline5\n"
        );
        history.redo(&engine).unwrap();
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("file")).unwrap(),
            "line1\nline2\nline3\nline4\nline5\n"
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }
}
