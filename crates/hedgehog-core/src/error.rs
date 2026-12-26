use thiserror::Error;

#[derive(Debug, Error)]
pub enum HedgehogError {
    #[error("Git binary not found. Please install Git and ensure it is in PATH.")]
    GitNotFound,

    #[error("Not a Git repository: {0}")]
    NotARepository(String),

    #[error("Git command failed ({command}): {stderr}")]
    GitCommandFailed { command: String, stderr: String },

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Parse error: {0}")]
    Parse(String),

    #[error("Nothing to undo")]
    NothingToUndo,

    #[error("Nothing to redo")]
    NothingToRedo,

    #[error("Conflict error: {0}")]
    Conflict(String),

    #[error("Invalid operation: {0}")]
    InvalidOperation(String),
}

pub type Result<T> = std::result::Result<T, HedgehogError>;
