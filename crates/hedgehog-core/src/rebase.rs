use crate::error::{HedgehogError, Result};
use crate::git_exec::GitEngine;
use crate::models::{RebaseAction, RebaseTodoItem, RepoState};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

/// Returns the currently checked-out symbolic branch (or `None` if detached) and HEAD OID.
pub fn current_head_ref_and_oid(engine: &GitEngine) -> Result<(Option<String>, String)> {
    let branch = match engine.run_git(&["symbolic-ref", "--short", "HEAD"]) {
        Ok(name) => {
            let trimmed = name.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Err(HedgehogError::GitCommandFailed { .. }) => None,
        Err(e) => return Err(e),
    };
    let head_oid = engine
        .run_git(&["rev-parse", "--verify", "HEAD"])?
        .trim()
        .to_string();
    Ok((branch, head_oid))
}

/// The GUI represents a linear todo, not Git's merge/label/reset instructions.
pub fn plan_interactive_rebase(engine: &GitEngine, onto_ref: &str) -> Result<Vec<RebaseTodoItem>> {
    let range = format!("{onto_ref}..HEAD");
    let out = engine.run_git(&[
        "log",
        "--reverse",
        "--topo-order",
        "--no-show-signature",
        "--no-notes",
        "--format=%H%x1f%h%x1f%P%x1f%s",
        "--end-of-options",
        &range,
        "--",
    ])?;
    let mut items = Vec::new();
    for line in out.lines() {
        let parts: Vec<&str> = line.splitn(4, '\x1f').collect();
        if parts.len() != 4 {
            return Err(HedgehogError::Parse("Invalid rebase plan".into()));
        }
        if parts[2].split_ascii_whitespace().count() > 1 {
            return Err(HedgehogError::InvalidOperation(
                "This range contains a merge commit. Choose a base after the merge.".into(),
            ));
        }
        items.push(RebaseTodoItem {
            action: RebaseAction::Pick,
            oid: parts[0].to_string(),
            short_oid: parts[1].to_string(),
            subject: parts[3].to_string(),
            new_message: None,
        });
    }
    Ok(items)
}

fn validate_plan(engine: &GitEngine, onto: &str, items: &[RebaseTodoItem]) -> Result<()> {
    if engine.detect_repo_state() != RepoState::Clean {
        return Err(HedgehogError::InvalidOperation(
            "Finish the current Git operation first".into(),
        ));
    }
    let current = plan_interactive_rebase(engine, onto)?;
    let mut pending = current
        .iter()
        .map(|item| item.oid.as_str())
        .collect::<HashSet<_>>();
    if items.len() != pending.len() || items.iter().any(|item| !pending.remove(item.oid.as_str())) {
        return Err(HedgehogError::InvalidOperation(
            "History changed. Reopen the rebase plan.".into(),
        ));
    }
    let mut has_previous = false;
    for item in items {
        match item.action {
            RebaseAction::Drop => continue,
            RebaseAction::Squash | RebaseAction::Fixup if !has_previous => {
                return Err(HedgehogError::InvalidOperation(
                    "Squash and fixup require an earlier commit".into(),
                ));
            }
            RebaseAction::Reword => {
                let subject = item.new_message.as_deref().unwrap_or_default();
                if subject.trim().is_empty() || subject.contains(['\n', '\r', '\0']) {
                    return Err(HedgehogError::InvalidOperation(format!(
                        "Enter a new subject for {}",
                        item.short_oid
                    )));
                }
            }
            _ => {}
        }
        has_previous = true;
    }
    if !has_previous {
        return Err(HedgehogError::InvalidOperation("Keep at least one commit".into()));
    }
    Ok(())
}

// Git invokes these fixed shell commands using its own shell on all platforms,
// including Git for Windows. User text is never interpolated into a command.
// Keep the messages in Git's per-worktree rebase directory, which survives
// edit/conflict stops and is cleaned by Git on completion or abort.
const SEQUENCE_EDITOR: &str = r#"sh -c '
set -eu
dir=$(dirname "$1")
cp -R "$HEDGEHOG_PLAN/messages" "$dir/hedgehog-messages"
if [ -f "$HEDGEHOG_PLAN/comment_char" ]; then
    cp "$HEDGEHOG_PLAN/comment_char" "$dir/hedgehog-comment-char"
fi
cp "$HEDGEHOG_PLAN/todo" "$1"
' --"#;

// Only reword actions get a replacement message. Squash and conflict commits
// must keep the message prepared by Git, independent of the number of rewords.
const MESSAGE_EDITOR: &str = r#"sh -c '
set -eu
dir=$(git rev-parse --git-path rebase-merge)
test -d "$dir/hedgehog-messages" || exit 0
tail -n 1 "$dir/done" | while read -r action oid rest
do
    test "$action" = reword || exit 0
    case "$oid" in ""|*[!0-9a-f]*) exit 1 ;; esac
    cp "$dir/hedgehog-messages/$oid" "$1"
done
' --"#;

struct PlanDir(PathBuf);

impl Drop for PlanDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn execute_interactive_rebase(
    engine: &GitEngine,
    onto_ref: &str,
    items: &[RebaseTodoItem],
) -> Result<String> {
    let (branch, head_oid) = current_head_ref_and_oid(engine)?;
    execute_interactive_rebase_for_head(engine, onto_ref, &branch, &head_oid, items)
}

/// Executes an interactive rebase only if the currently checked-out branch AND HEAD OID still
/// match the branch and tip that were open when the rebase plan was created.
pub fn execute_interactive_rebase_for_head(
    engine: &GitEngine,
    onto_ref: &str,
    expected_branch: &Option<String>,
    expected_head_oid: &str,
    items: &[RebaseTodoItem],
) -> Result<String> {
    let (cur_branch, cur_head_oid) = current_head_ref_and_oid(engine)?;
    if &cur_branch != expected_branch || cur_head_oid != expected_head_oid.trim() {
        return Err(HedgehogError::InvalidOperation(
            "Current branch or HEAD changed since the rebase plan was opened. Reopen the rebase plan.".into(),
        ));
    }
    let base = engine.run_git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{onto_ref}^{{commit}}"),
    ])?;
    let onto = base.trim();
    validate_plan(engine, onto, items)?;
    let path = std::env::temp_dir().join(format!("hedgehog_rebase_{}", uuid::Uuid::new_v4()));
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    builder.create(&path)?;
    let plan = PlanDir(path);
    let messages = plan.0.join("messages");
    std::fs::create_dir(&messages)?;
    let mut todo = String::new();
    let mut reword_contents: Vec<(String, String)> = Vec::new();
    for item in items {
        // A validated OID and a fixed keyword suffice. Commit text does not
        // belong in executable rebase instructions.
        todo.push_str(&format!("{} {}\n", item.action.keyword(), item.oid));
        if item.action == RebaseAction::Reword {
            let subject = item.new_message.as_deref().unwrap_or_default().trim();
            let body = engine.run_git(&[
                "show",
                "-s",
                "--no-show-signature",
                "--no-notes",
                "--format=format:%b",
                &item.oid,
            ])?;
            let content = if body.trim().is_empty() {
                format!("{subject}\n")
            } else {
                format!("{subject}\n\n{body}")
            };
            std::fs::write(messages.join(&item.oid), &content)?;
            reword_contents.push((item.oid.clone(), content));
        }
    }
    // Keep Git's default comment stripping (so squash/conflict `#` templates are cleaned up),
    // and pick an alternate `core.commentChar` only when a reword message starts with `#`.
    let custom_comment_char = pick_safe_comment_char(&reword_contents);
    if let Some(ch) = custom_comment_char {
        std::fs::write(plan.0.join("comment_char"), ch.to_string())?;
    }
    std::fs::write(plan.0.join("todo"), todo)?;
    let mut cmd = Command::new(engine.git_binary());
    cmd.env("HEDGEHOG_PLAN", &plan.0)
        .env("GIT_SEQUENCE_EDITOR", SEQUENCE_EDITOR);
    if let Some(ch) = custom_comment_char {
        cmd.args(["-c", &format!("core.commentChar={ch}")]);
    }
    cmd.args([
        "-c",
        "rebase.abbreviateCommands=false",
        "-c",
        "rebase.updateRefs=false",
        "-c",
        "rebase.rebaseMerges=false",
        "rebase",
        "-i",
        "--no-autosquash",
        onto,
    ]);
    run_rebase(engine, cmd)
}

fn pick_safe_comment_char(messages: &[(String, String)]) -> Option<char> {
    let needs_override = messages
        .iter()
        .any(|(_, msg)| msg.lines().any(|line| line.starts_with('#')));
    if !needs_override {
        return None;
    }
    [';', '@', '!', '$', '%', '^', '&', '|', ':']
        .into_iter()
        .find(|&candidate| {
            !messages
                .iter()
                .any(|(_, msg)| msg.lines().any(|line| line.starts_with(candidate)))
        })
}

fn saved_comment_char(engine: &GitEngine) -> Option<char> {
    let raw = std::fs::read_to_string(
        engine
            .git_dir()
            .join("rebase-merge")
            .join("hedgehog-comment-char"),
    )
    .ok()?;
    let ch = raw.trim().chars().next()?;
    if raw.trim().chars().count() == 1 && !ch.is_control() && !ch.is_whitespace() {
        Some(ch)
    } else {
        None
    }
}

fn run_rebase(engine: &GitEngine, mut cmd: Command) -> Result<String> {
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);
    let output = cmd
        .current_dir(&engine.repo_path)
        .env_remove("LC_ALL")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", MESSAGE_EDITOR)
        .output()?;
    if !output.status.success() {
        return Err(HedgehogError::GitCommandFailed {
            command: "git rebase".into(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn rebase_continue(engine: &GitEngine) -> Result<String> {
    let mut cmd = Command::new(engine.git_binary());
    if let Some(ch) = saved_comment_char(engine) {
        cmd.args(["-c", &format!("core.commentChar={ch}")]);
    }
    cmd.args(["rebase", "--continue"]);
    run_rebase(engine, cmd)
}

pub fn rebase_skip(engine: &GitEngine) -> Result<String> {
    let mut cmd = Command::new(engine.git_binary());
    if let Some(ch) = saved_comment_char(engine) {
        cmd.args(["-c", &format!("core.commentChar={ch}")]);
    }
    cmd.args(["rebase", "--skip"]);
    run_rebase(engine, cmd)
}

pub fn rebase_abort(engine: &GitEngine) -> Result<String> {
    engine.run_git(&["rebase", "--abort"])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> GitEngine {
        let path = std::env::temp_dir().join(format!("hedgehog rebase {}", uuid::Uuid::new_v4()));
        let engine = GitEngine::init_repo(path, "main").unwrap();
        for (key, value) in [
            ("user.name", "Hedgehog CI"),
            ("user.email", "ci@git-hedgehog.app"),
            ("commit.gpgSign", "false"),
        ] {
            engine.run_git(&["config", key, value]).unwrap();
        }
        for name in ["base", "one", "two", "three"] {
            std::fs::write(engine.repo_path.join(name), name).unwrap();
            engine.stage_all().unwrap();
            engine
                .commit(&format!("{name}\n\nbody {name}"), false, false)
                .unwrap();
        }
        engine
    }

    #[test]
    fn reword_subjects_remain_distinct_across_an_edit_stop() {
        let engine = repo();
        let mut items = plan_interactive_rebase(&engine, "HEAD~3").unwrap();
        items[0].action = RebaseAction::Reword;
        items[0].new_message = Some("새 제목 'one' $HOME".into());
        items[1].action = RebaseAction::Edit;
        items[2].action = RebaseAction::Reword;
        items[2].new_message = Some("new three".into());
        execute_interactive_rebase(&engine, "HEAD~3", &items).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);
        rebase_continue(&engine).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        let messages = engine
            .run_git(&["log", "--reverse", "--format=%s%x1f%b", "HEAD~3..HEAD"])
            .unwrap();
        assert_eq!(
            messages.lines().filter(|s| !s.is_empty()).collect::<Vec<_>>(),
            [
                "새 제목 'one' $HOME\x1fbody one",
                "two\x1fbody two",
                "new three\x1fbody three",
            ]
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn reject_incomplete_stale_and_merge_plans_before_rewriting() {
        let engine = repo();
        let head = engine.run_git(&["rev-parse", "HEAD"]).unwrap();
        let mut items = plan_interactive_rebase(&engine, "HEAD~2").unwrap();
        items[0].action = RebaseAction::Reword;
        assert!(execute_interactive_rebase(&engine, "HEAD~2", &items).is_err());
        items[0].action = RebaseAction::Squash;
        assert!(execute_interactive_rebase(&engine, "HEAD~2", &items).is_err());
        items[0].action = RebaseAction::Pick;
        items[1] = items[0].clone();
        assert!(execute_interactive_rebase(&engine, "HEAD~2", &items).is_err());
        assert_eq!(engine.run_git(&["rev-parse", "HEAD"]).unwrap(), head);
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        engine.create_branch("side", Some("HEAD~1"), true).unwrap();
        std::fs::write(engine.repo_path.join("side"), "side").unwrap();
        engine.stage_all().unwrap();
        engine.commit("side", false, false).unwrap();
        engine.checkout("main").unwrap();
        engine
            .run_git(&["merge", "--no-ff", "--no-edit", "side"])
            .unwrap();
        assert!(plan_interactive_rebase(&engine, "HEAD~2").is_err());
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn rejects_rebase_if_checked_out_branch_changed_at_same_commit() {
        let engine = repo();
        let (planned_branch, planned_head) = current_head_ref_and_oid(&engine).unwrap();
        assert_eq!(planned_branch.as_deref(), Some("main"));
        let mut items = plan_interactive_rebase(&engine, "HEAD~2").unwrap();
        items[0].action = RebaseAction::Reword;
        items[0].new_message = Some("rewritten".into());

        // Switch to a sibling branch pointing at the exact same commit!
        engine.create_branch("other-branch", None, true).unwrap();
        let err =
            execute_interactive_rebase_for_head(&engine, "HEAD~2", &planned_branch, &planned_head, &items)
                .unwrap_err();
        assert!(err.to_string().contains("branch or HEAD changed"), "got: {err}");
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        assert_eq!(
            engine.run_git(&["rev-parse", "other-branch"]).unwrap().trim(),
            planned_head
        );
        assert_eq!(
            engine.run_git(&["rev-parse", "main"]).unwrap().trim(),
            planned_head
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn squash_strips_git_comments_and_hash_reword_preserves_subject() {
        let engine = repo();
        let mut items = plan_interactive_rebase(&engine, "HEAD~3").unwrap();
        items[0].action = RebaseAction::Reword;
        items[0].new_message = Some("#42 keep hash subject".into());
        items[1].action = RebaseAction::Squash;
        execute_interactive_rebase(&engine, "HEAD~3", &items).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        let msg = engine.run_git(&["log", "-1", "--format=%B", "HEAD~1"]).unwrap();
        assert!(msg.starts_with("#42 keep hash subject"), "got: {msg:?}");
        assert!(
            !msg.contains("This is a combination") && !msg.contains("Please enter the commit message"),
            "Git template comments leaked into squashed commit: {msg:?}"
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }
}
