use crate::error::{HedgehogError, Result};
use crate::git_exec::GitEngine;
use crate::models::{RebaseAction, RebaseTodoItem};
use std::process::Command;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

/// Lists commits between `onto` (exclusive) and `HEAD` (inclusive) in oldest-first order,
/// ready for GUI Interactive Rebase editing.
pub fn plan_interactive_rebase(engine: &GitEngine, onto_ref: &str) -> Result<Vec<RebaseTodoItem>> {
    let range = format!("{onto_ref}..HEAD");
    let out = engine.run_git(&["log", "--reverse", "--format=%H%x1f%h%x1f%s", &range])?;
    let mut items = Vec::new();
    for line in out.lines() {
        let parts: Vec<&str> = line.split('\x1f').collect();
        if parts.len() < 3 {
            continue;
        }
        items.push(RebaseTodoItem {
            action: RebaseAction::Pick,
            oid: parts[0].to_string(),
            short_oid: parts[1].to_string(),
            subject: parts[2].to_string(),
            new_message: None,
        });
    }
    Ok(items)
}

/// Executes an automated non-interactive `git rebase -i <onto_ref>` using the user's
/// edited GUI todo list (supports reorder, pick, reword, edit, squash, fixup, drop).
pub fn execute_interactive_rebase(
    engine: &GitEngine,
    onto_ref: &str,
    items: &[RebaseTodoItem],
) -> Result<String> {
    if items.is_empty() {
        return Err(HedgehogError::InvalidOperation(
            "Rebase todo list is empty".into(),
        ));
    }

    let id = uuid::Uuid::new_v4();
    let temp = std::env::temp_dir();
    let todo_file = temp.join(format!("hedgehog_rebase_todo_{id}.txt"));

    let mut todo_body = String::new();
    for item in items {
        todo_body.push_str(&format!(
            "{} {} {}\n",
            item.action.keyword(),
            item.oid,
            item.subject
        ));
    }
    std::fs::write(&todo_file, &todo_body)?;

    // Build a cross-platform sequence editor script that overwrites Git's todo file
    #[cfg(target_os = "windows")]
    let seq_editor_path = {
        let p = temp.join(format!("hedgehog_seq_ed_{id}.cmd"));
        let script = format!(
            "@echo off\r\ncopy /Y \"{}\" \"%~1\" >nul\r\n",
            todo_file.display()
        );
        std::fs::write(&p, script)?;
        p
    };

    #[cfg(not(target_os = "windows"))]
    let seq_editor_path = {
        use std::os::unix::fs::PermissionsExt;
        let p = temp.join(format!("hedgehog_seq_ed_{id}.sh"));
        let script = format!("#!/bin/sh\ncp '{}' \"$1\"\n", todo_file.display());
        std::fs::write(&p, script)?;
        let mut perms = std::fs::metadata(&p)?.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(&p, perms)?;
        p
    };

    // Optional reword message handling if first reword item has a custom message
    let reword_msg = items
        .iter()
        .find(|i| i.action == RebaseAction::Reword && i.new_message.is_some())
        .and_then(|i| i.new_message.clone());

    let msg_editor_path = if let Some(ref msg) = reword_msg {
        let msg_file = temp.join(format!("hedgehog_reword_msg_{id}.txt"));
        std::fs::write(&msg_file, msg)?;
        #[cfg(target_os = "windows")]
        let p = {
            let p = temp.join(format!("hedgehog_msg_ed_{id}.cmd"));
            std::fs::write(
                &p,
                format!("@echo off\r\ncopy /Y \"{}\" \"%~1\" >nul\r\n", msg_file.display()),
            )?;
            p
        };
        #[cfg(not(target_os = "windows"))]
        let p = {
            use std::os::unix::fs::PermissionsExt;
            let p = temp.join(format!("hedgehog_msg_ed_{id}.sh"));
            std::fs::write(&p, format!("#!/bin/sh\ncp '{}' \"$1\"\n", msg_file.display()))?;
            let mut perms = std::fs::metadata(&p)?.permissions();
            perms.set_mode(0o700);
            std::fs::set_permissions(&p, perms)?;
            p
        };
        Some((p, msg_file))
    } else {
        None
    };

    let mut cmd = Command::new("git");
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);
    cmd.current_dir(&engine.repo_path)
        .env("GIT_SEQUENCE_EDITOR", &seq_editor_path)
        .env("GIT_TERMINAL_PROMPT", "0");

    if let Some((ref mp, _)) = msg_editor_path {
        cmd.env("GIT_EDITOR", mp);
    } else {
        cmd.env("GIT_EDITOR", "true");
    }

    cmd.args(["rebase", "-i", onto_ref]);
    let output = cmd.output()?;

    let _ = std::fs::remove_file(&todo_file);
    let _ = std::fs::remove_file(&seq_editor_path);
    if let Some((mp, mf)) = msg_editor_path {
        let _ = std::fs::remove_file(mp);
        let _ = std::fs::remove_file(mf);
    }

    if !output.status.success() {
        return Err(HedgehogError::GitCommandFailed {
            command: format!("git rebase -i {onto_ref}"),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn rebase_continue(engine: &GitEngine) -> Result<String> {
    engine.run_git(&["-c", "core.editor=true", "rebase", "--continue"])
}

pub fn rebase_skip(engine: &GitEngine) -> Result<String> {
    engine.run_git(&["rebase", "--skip"])
}

pub fn rebase_abort(engine: &GitEngine) -> Result<String> {
    engine.run_git(&["rebase", "--abort"])
}
