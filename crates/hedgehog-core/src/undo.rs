use crate::error::{HedgehogError, Result};
use crate::git_exec::GitEngine;
use crate::models::ResetMode;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const MAX_UNDO_HISTORY: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UndoActionKind {
    Checkout {
        from_ref: String,
        to_ref: String,
    },
    Commit {
        prev_oid: String,
        commit_oid: String,
        message: String,
    },
    DeleteBranch {
        branch_name: String,
        branch_oid: String,
    },
    Reset {
        prev_oid: String,
        target_oid: String,
    },
    DiscardPatch {
        file_path: String,
        patch: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoEntry {
    pub label: String,
    pub action: UndoActionKind,
    pub timestamp: i64,
}

/// Bounded Undo / Redo manager (capped at 50 entries for low memory).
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
        if self.undo_stack.len() >= MAX_UNDO_HISTORY {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(UndoEntry {
            label: label.into(),
            action,
            timestamp: chrono::Utc::now().timestamp(),
        });
        self.redo_stack.clear();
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

    pub fn undo(&mut self, engine: &GitEngine) -> Result<String> {
        let entry = self.undo_stack.pop_back().ok_or(HedgehogError::NothingToUndo)?;
        match &entry.action {
            UndoActionKind::Checkout { from_ref, .. } => {
                engine.checkout(from_ref)?;
            }
            UndoActionKind::Commit { prev_oid, .. } => {
                engine.reset(prev_oid, ResetMode::Soft)?;
            }
            UndoActionKind::DeleteBranch {
                branch_name,
                branch_oid,
            } => {
                engine.create_branch(branch_name, Some(branch_oid), false)?;
            }
            UndoActionKind::Reset { prev_oid, .. } => {
                engine.reset(prev_oid, ResetMode::Mixed)?;
            }
            UndoActionKind::DiscardPatch { patch, .. } => {
                if !patch.trim().is_empty() {
                    engine.apply_patch(patch)?;
                }
            }
        }
        let label = entry.label.clone();
        self.redo_stack.push_back(entry);
        Ok(format!("Undone: {label}"))
    }

    pub fn redo(&mut self, engine: &GitEngine) -> Result<String> {
        let entry = self.redo_stack.pop_back().ok_or(HedgehogError::NothingToRedo)?;
        match &entry.action {
            UndoActionKind::Checkout { to_ref, .. } => {
                engine.checkout(to_ref)?;
            }
            UndoActionKind::Commit { message, .. } => {
                engine.commit(message, false, false)?;
            }
            UndoActionKind::DeleteBranch { branch_name, .. } => {
                engine.delete_branch(branch_name, true)?;
            }
            UndoActionKind::Reset { target_oid, .. } => {
                engine.reset(target_oid, ResetMode::Mixed)?;
            }
            UndoActionKind::DiscardPatch { file_path, .. } => {
                engine.discard_file(file_path, false)?;
            }
        }
        let label = entry.label.clone();
        self.undo_stack.push_back(entry);
        Ok(format!("Redone: {label}"))
    }
}
