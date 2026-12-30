use crate::error::{HedgehogError, Result};
use crate::git_exec::{GitEngine, base_command};
use crate::models::{RebaseAction, RebaseTodoItem, RepoState};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;

/// Returns the currently checked-out symbolic branch (or `None` if detached) and HEAD OID.
pub fn current_head_ref_and_oid(engine: &GitEngine) -> Result<(Option<String>, String)> {
    let branch = engine.current_branch_name()?;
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

fn validate_plan(engine: &GitEngine, onto: &str, items: &[RebaseTodoItem]) -> Result<Vec<String>> {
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
    Ok(current.into_iter().map(|item| item.oid).collect())
}

// Git invokes these fixed shell commands using its own shell on all platforms,
// including Git for Windows. User text is never interpolated into a command.
// Store compact filenames (`hm/i`, `hm/<n>`, `hc`) inside Git's per-worktree rebase
// directory — shorter than Git's own `git-rebase-todo` — so long Windows repository
// paths never trip MAX_PATH (260-char) limits while still surviving edit/conflict stops.
// Also verifies HEAD symbolic ref and OID BEFORE Git detaches HEAD or rewrites any branch
// so concurrent branch switches during rebase preparation can never alter another branch.
const SEQUENCE_EDITOR: &str = r#"sh -c '
set -eu
cur_ref=$(git symbolic-ref --quiet HEAD 2>/dev/null || true)
cur_head=$(git rev-parse --verify HEAD)
if [ "$cur_ref" != "${HEDGEHOG_EXPECTED_REF:-}" ] || [ "$cur_head" != "${HEDGEHOG_EXPECTED_HEAD:-}" ]; then
    echo "Current branch or HEAD changed before rebase started." >&2
    exit 1
fi
dir=$(dirname "$1")
rm -rf "$dir/hm"
cp -R "$HEDGEHOG_PLAN/hm" "$dir/hm"
if [ -f "$HEDGEHOG_PLAN/hc" ]; then
    cp "$HEDGEHOG_PLAN/hc" "$dir/hc"
fi
cp "$HEDGEHOG_PLAN/t" "$1"
' --"#;

// Only reword actions get a replacement message. Squash and conflict commits
// must keep the message prepared by Git, independent of the number of rewords.
const MESSAGE_EDITOR: &str = r#"sh -c '
set -eu
dir=$(git rev-parse --git-path rebase-merge)
test -f "$dir/hm/i" || exit 0
tail -n 1 "$dir/done" | while read -r action oid rest
do
    test "$action" = reword || exit 0
    case "$oid" in ""|*[!0-9a-f]*) exit 1 ;; esac
    idx=""
    while read -r moid midx
    do
        if [ "$moid" = "$oid" ]; then
            idx="$midx"
            break
        fi
    done < "$dir/hm/i"
    test -n "$idx" || exit 1
    cp "$dir/hm/$idx" "$1"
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
    let original_oids = validate_plan(engine, onto, items)?;
    // Guard untracked/ignored local files BEFORE starting `git rebase -i`, including when
    // folder-move commits are Dropped or reordered (triggering forward or reverse directory renames).
    engine.check_interactive_rebase_plan_ignored_file_conflicts(onto, &original_oids, items)?;
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..12];
    let path = std::env::temp_dir().join(format!("hhr_{short_id}"));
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
    let messages = plan.0.join("hm");
    std::fs::create_dir(&messages)?;
    let mut todo = String::new();
    let mut msg_index = String::new();
    let mut reword_count: usize = 0;
    let mut protected_messages: Vec<String> = Vec::new();

    // Fetch all commit bodies & full messages in ONE single `git log -z` invocation using NUL
    // delimiters (`%x00`), which Git forbids in commit objects, so bodies containing `\x1e`,
    // `\x1f`, `\r`, `#`, or arbitrary punctuation are never truncated or mis-split.
    let mut commit_msgs: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    {
        let range = format!("{onto}..HEAD");
        let raw = engine.run_git(&[
            "log",
            "-z",
            "--no-show-signature",
            "--no-notes",
            "--format=%H%x00%b%x00%B",
            "--end-of-options",
            &range,
            "--",
        ])?;
        let mut fields = raw.split('\0');
        while let (Some(oid), Some(body), Some(full)) = (fields.next(), fields.next(), fields.next()) {
            let oid = oid.trim();
            if !oid.is_empty() {
                commit_msgs.insert(oid.to_string(), (body.to_string(), full.to_string()));
            }
        }
    }

    for item in items {
        // A validated OID and a fixed keyword suffice. Commit text does not
        // belong in executable rebase instructions.
        todo.push_str(&format!("{} {}\n", item.action.keyword(), item.oid));
        if item.action == RebaseAction::Reword {
            let subject = item.new_message.as_deref().unwrap_or_default().trim();
            let body = commit_msgs.get(&item.oid).map(|(b, _)| b.as_str()).unwrap_or("");
            let content = if body.trim().is_empty() {
                format!("{subject}\n")
            } else {
                format!("{subject}\n\n{body}")
            };
            let idx = reword_count;
            reword_count += 1;
            std::fs::write(messages.join(idx.to_string()), &content)?;
            msg_index.push_str(&format!("{} {idx}\n", item.oid));
            protected_messages.push(content);
        } else if item.action != RebaseAction::Drop
            && let Some((_, full_msg)) = commit_msgs.get(&item.oid)
        {
            // Protect subjects/bodies of all kept commits (Pick/Edit/Squash/Fixup) so neither
            // squash cleanup nor conflict-continue strips `#`-prefixed lines.
            protected_messages.push(full_msg.clone());
        }
    }
    std::fs::write(messages.join("i"), &msg_index)?;
    // Always override `core.commentChar` explicitly with a character guaranteed NOT to start any
    // reword or squashed commit line, so `#` subjects or a user's custom `core.commentChar`
    // (e.g. `;` or `auto`) never strip commit text while Git template comments are still cleaned.
    let safe_comment_char = pick_safe_comment_char(&protected_messages);
    std::fs::write(plan.0.join("hc"), safe_comment_char.to_string())?;
    std::fs::write(plan.0.join("t"), todo)?;

    // Re-verify live HEAD branch & OID right before spawning `git rebase -i` to close the TOCTOU
    // window across pre-checks and plan preparation, and pass the expected ref/OID into
    // `SEQUENCE_EDITOR` so Git aborts cleanly before detaching HEAD if a switch happens mid-launch.
    let (pre_launch_branch, pre_launch_head_oid) = current_head_ref_and_oid(engine)?;
    if &pre_launch_branch != expected_branch || pre_launch_head_oid != expected_head_oid.trim() {
        return Err(HedgehogError::InvalidOperation(
            "Current branch or HEAD changed while preparing the rebase. Reopen the rebase plan.".into(),
        ));
    }
    let expected_full_ref = expected_branch
        .as_deref()
        .map(|b| format!("refs/heads/{b}"))
        .unwrap_or_default();

    let mut cmd = base_command(engine.git_binary());
    cmd.env("HEDGEHOG_PLAN", &plan.0)
        .env("HEDGEHOG_EXPECTED_REF", &expected_full_ref)
        .env("HEDGEHOG_EXPECTED_HEAD", expected_head_oid.trim())
        .env("GIT_SEQUENCE_EDITOR", SEQUENCE_EDITOR)
        .args(["-c", &format!("core.commentChar={safe_comment_char}")]);
    #[cfg(target_os = "windows")]
    cmd.args(["-c", "core.longpaths=true"]);
    cmd.args([
        "-c",
        "rebase.autoStash=false",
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

fn pick_safe_comment_char(messages: &[String]) -> char {
    let preferred = [
        '#', ';', '@', '!', '$', '%', '^', '&', '|', ':', '~', '+', '=', '?', '*', '`', ',', '.', '(', ')',
        '[', ']', '{', '}', '<', '>', '/', '\\', '\'', '"', '_', '-',
    ];
    let is_unused = |candidate: char| {
        !messages
            .iter()
            .any(|msg| msg.lines().any(|line| line.starts_with(candidate)))
    };
    preferred
        .into_iter()
        .find(|&c| is_unused(c))
        .or_else(|| (0x21u8..=0x7Eu8).map(char::from).find(|&c| is_unused(c)))
        .unwrap_or('#')
}

fn saved_comment_char(engine: &GitEngine) -> Option<char> {
    let raw = engine
        .run_git(&["rev-parse", "--git-path", "rebase-merge/hc"])
        .ok()
        .and_then(|rel| {
            let p = engine.repo_path.join(rel.trim());
            read_text_long_path(&p).ok()
        })
        .or_else(|| read_text_long_path(&engine.git_dir().join("rebase-merge").join("hc")).ok())
        .or_else(|| {
            read_text_long_path(
                &engine
                    .git_dir()
                    .join("rebase-merge")
                    .join("hedgehog-comment-char"),
            )
            .ok()
        })?;
    let ch = raw.trim().chars().next()?;
    if raw.trim().chars().count() == 1 && !ch.is_control() && !ch.is_whitespace() {
        Some(ch)
    } else {
        None
    }
}

fn read_text_long_path(path: &std::path::Path) -> std::io::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(s),
        #[cfg(target_os = "windows")]
        Err(_) => {
            let s = path.to_string_lossy();
            if !s.starts_with(r"\\?\") && path.is_absolute() {
                std::fs::read_to_string(format!(r"\\?\{s}"))
            } else {
                std::fs::read_to_string(path)
            }
        }
        #[cfg(not(target_os = "windows"))]
        Err(e) => Err(e),
    }
}

fn run_rebase(engine: &GitEngine, mut cmd: Command) -> Result<String> {
    let output = cmd
        .current_dir(&engine.repo_path)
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

fn git_path_in_repo(engine: &GitEngine, rel: &str) -> PathBuf {
    if let Ok(out) = engine.run_git(&["rev-parse", "--git-path", rel]) {
        let trimmed = out.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            return if p.is_absolute() {
                p
            } else {
                engine.repo_path.join(p)
            };
        }
    }
    engine.git_dir().join(rel)
}

fn active_rebase_comment_char(engine: &GitEngine) -> char {
    saved_comment_char(engine)
        .or_else(|| {
            engine
                .run_git(&["config", "--get", "core.commentChar"])
                .ok()
                .and_then(|raw| {
                    let t = raw.trim();
                    if t.chars().count() == 1 {
                        t.chars().next()
                    } else {
                        None
                    }
                })
        })
        .unwrap_or('#')
}

/// Parses remaining executable commits (and any `reset` targets) from `rebase-merge/git-rebase-todo`,
/// or remaining patch target paths from legacy `rebase-apply/0001..NNNN`.
fn collect_pending_rebase_steps(engine: &GitEngine, is_skip: bool) -> (Vec<String>, Vec<String>) {
    let mut oids = Vec::new();
    let mut extra_paths = Vec::new();

    let merge_todo = git_path_in_repo(engine, "rebase-merge/git-rebase-todo");
    if let Ok(content) = read_text_long_path(&merge_todo) {
        let comment_char = active_rebase_comment_char(engine);
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(comment_char) || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(cmd) = parts.next() else {
                continue;
            };
            match cmd {
                "pick" | "p" | "reword" | "r" | "edit" | "e" | "squash" | "s" | "fixup" | "f" => {
                    // `fixup` may carry `-C` or `-c` before the commit OID.
                    let mut token = parts.next();
                    while let Some(arg) = token {
                        if arg.starts_with('-') {
                            token = parts.next();
                        } else {
                            break;
                        }
                    }
                    if let Some(rev) = token
                        && let Ok(resolved) = engine.run_git(&[
                            "rev-parse",
                            "--verify",
                            "--quiet",
                            "--end-of-options",
                            &format!("{rev}^{{commit}}"),
                        ])
                    {
                        let trimmed = resolved.trim();
                        if !trimmed.is_empty() {
                            oids.push(trimmed.to_string());
                        }
                    }
                }
                "reset" | "t" => {
                    if let Some(target) = parts.next()
                        && let Ok(diff) = engine.run_git(&[
                            "diff",
                            "--name-only",
                            "--diff-filter=ACMRT",
                            "-z",
                            "HEAD",
                            target,
                            "--",
                        ])
                    {
                        extra_paths.extend(diff.split('\0').filter(|p| !p.is_empty()).map(str::to_string));
                    }
                }
                _ => {}
            }
        }
        return (oids, extra_paths);
    }

    // Legacy `git rebase --apply` queue fallback (`rebase-apply/next..last`).
    let apply_next = git_path_in_repo(engine, "rebase-apply/next");
    let apply_last = git_path_in_repo(engine, "rebase-apply/last");
    if let (Ok(next_s), Ok(last_s)) = (read_text_long_path(&apply_next), read_text_long_path(&apply_last))
        && let (Ok(next), Ok(last)) = (next_s.trim().parse::<usize>(), last_s.trim().parse::<usize>())
    {
        let start = if is_skip { next.saturating_add(1) } else { next };
        for i in start..=last {
            let patch_path = git_path_in_repo(engine, &format!("rebase-apply/{i:04}"));
            if let Ok(patch) = read_text_long_path(&patch_path) {
                for line in patch.lines() {
                    if let Some(p) = line
                        .strip_prefix("+++ b/")
                        .or_else(|| line.strip_prefix("rename to "))
                        .or_else(|| line.strip_prefix("copy to "))
                    {
                        let p = p.trim();
                        if !p.is_empty() && p != "/dev/null" {
                            extra_paths.push(p.to_string());
                        }
                    }
                }
            }
        }
    }

    (oids, extra_paths)
}

pub fn rebase_continue(engine: &GitEngine) -> Result<String> {
    let (remaining_oids, extra_paths) = collect_pending_rebase_steps(engine, false);
    engine.check_rebase_resume_ignored_file_conflicts(&remaining_oids, &extra_paths, false)?;
    let mut cmd = base_command(engine.git_binary());
    if let Some(ch) = saved_comment_char(engine) {
        cmd.args(["-c", &format!("core.commentChar={ch}")]);
    }
    #[cfg(target_os = "windows")]
    cmd.args(["-c", "core.longpaths=true"]);
    cmd.args(["rebase", "--continue"]);
    run_rebase(engine, cmd)
}

pub fn rebase_skip(engine: &GitEngine) -> Result<String> {
    let (remaining_oids, extra_paths) = collect_pending_rebase_steps(engine, true);
    engine.check_rebase_resume_ignored_file_conflicts(&remaining_oids, &extra_paths, true)?;
    let mut cmd = base_command(engine.git_binary());
    if let Some(ch) = saved_comment_char(engine) {
        cmd.args(["-c", &format!("core.commentChar={ch}")]);
    }
    #[cfg(target_os = "windows")]
    cmd.args(["-c", "core.longpaths=true"]);
    cmd.args(["rebase", "--skip"]);
    run_rebase(engine, cmd)
}

pub fn rebase_abort(engine: &GitEngine) -> Result<String> {
    let orig_head = read_text_long_path(&git_path_in_repo(engine, "rebase-merge/orig-head"))
        .or_else(|_| read_text_long_path(&git_path_in_repo(engine, "rebase-apply/orig-head")))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref orig) = orig_head {
        engine.check_rebase_abort_ignored_file_conflicts(orig)?;
    }
    #[cfg(target_os = "windows")]
    return engine.run_git(&["-c", "core.longpaths=true", "rebase", "--abort"]);
    #[cfg(not(target_os = "windows"))]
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

    #[test]
    fn reword_preserves_custom_comment_char_and_succeeds_in_long_repo_path() {
        // Build a nested repository path (~210+ chars) so `<repo>/.git/rebase-merge/hedgehog-messages/<40-sha>`
        // would have exceeded Windows MAX_PATH (260 chars), verifying compact rebase files work cleanly.
        let base = std::env::temp_dir().join(format!(
            "hhr_lp_{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let mut deep = base.clone();
        while deep.to_string_lossy().len() < 195 {
            deep.push("nested_segment_for_long_path");
        }
        std::fs::create_dir_all(&deep).unwrap();
        let engine = GitEngine::init_repo(&deep, "main").unwrap();
        for (key, value) in [
            ("user.name", "Hedgehog CI"),
            ("user.email", "ci@git-hedgehog.app"),
            ("commit.gpgSign", "false"),
            ("core.commentChar", ";"),
        ] {
            engine.run_git(&["config", key, value]).unwrap();
        }
        for i in 1..=3 {
            std::fs::write(engine.repo_path.join(format!("f{i}.txt")), format!("v{i}\n")).unwrap();
            engine.stage_all().unwrap();
            engine.commit(&format!("commit {i}"), false, false).unwrap();
        }

        let mut items = plan_interactive_rebase(&engine, "HEAD~2").unwrap();
        items[0].action = RebaseAction::Reword;
        // Subject starts with the user's custom `core.commentChar` (`;`)!
        items[0].new_message = Some("; keep semicolon subject".into());
        execute_interactive_rebase(&engine, "HEAD~2", &items).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        let subj = engine
            .run_git(&["log", "-1", "--format=%s", "HEAD~1"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(subj, "; keep semicolon subject");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn squash_without_reword_preserves_hash_prefixed_commit_subjects() {
        let engine = repo();
        std::fs::write(engine.repo_path.join("h1.txt"), "h1\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("#123 first hash subject", false, false).unwrap();
        std::fs::write(engine.repo_path.join("h2.txt"), "h2\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("#456 second hash subject", false, false).unwrap();

        let mut items = plan_interactive_rebase(&engine, "HEAD~2").unwrap();
        items[0].action = RebaseAction::Pick;
        items[1].action = RebaseAction::Squash;
        execute_interactive_rebase(&engine, "HEAD~2", &items).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);

        let msg = engine.run_git(&["log", "-1", "--format=%B", "HEAD"]).unwrap();
        assert!(
            msg.contains("#123 first hash subject") && msg.contains("#456 second hash subject"),
            "Squash must preserve `#`-prefixed commit subjects: {msg:?}"
        );
        assert!(
            !msg.contains("This is a combination"),
            "Git template comments must still be stripped: {msg:?}"
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn interactive_rebase_squash_refuses_to_delete_ignored_local_file() {
        let engine = repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "local.secret\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("ignore local.secret", false, false).unwrap();

        // Commit 1 adds `local.secret`; Commit 2 deletes `local.secret`.
        std::fs::write(engine.repo_path.join("local.secret"), "tracked\n").unwrap();
        engine.run_git(&["add", "-f", "local.secret"]).unwrap();
        engine.commit("c1 add local.secret", false, false).unwrap();

        std::fs::remove_file(engine.repo_path.join("local.secret")).unwrap();
        engine.stage_all().unwrap();
        engine.commit("c2 remove local.secret", false, false).unwrap();

        // User now has an ignored local `local.secret` on disk.
        std::fs::write(engine.repo_path.join("local.secret"), "USER_DATA\n").unwrap();
        let mut items = plan_interactive_rebase(&engine, "HEAD~2").unwrap();
        items[0].action = RebaseAction::Pick;
        items[1].action = RebaseAction::Squash;

        let err = execute_interactive_rebase(&engine, "HEAD~2", &items)
            .expect_err("interactive rebase must refuse before overwriting/deleting ignored local file");
        assert!(err.to_string().contains("local.secret"), "got: {err}");
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("local.secret")).unwrap(),
            "USER_DATA\n"
        );
        std::fs::remove_dir_all(engine.repo_path).unwrap();
    }

    #[test]
    fn reword_preserves_bodies_with_control_delimiters_and_many_punctuation_prefixes() {
        let engine = repo();
        std::fs::write(engine.repo_path.join("special.txt"), "special\n").unwrap();
        engine.stage_all().unwrap();
        let body = concat!(
            "line with \x1e record-sep and \x1f unit-sep\n",
            "# hash\n; semi\n@ at\n! bang\n$ dollar\n% pct\n^ caret\n& amp\n",
            "| pipe\n: colon\n~ tilde\n+ plus\n= eq\n? q\n* star\n` tick\n, comma\n. dot\n",
        );
        engine
            .commit(&format!("original subject\n\n{body}"), false, false)
            .unwrap();

        let mut items = plan_interactive_rebase(&engine, "HEAD~1").unwrap();
        items[0].action = RebaseAction::Reword;
        items[0].new_message = Some("reworded subject".into());
        execute_interactive_rebase(&engine, "HEAD~1", &items).unwrap();

        let full = engine.run_git(&["log", "-1", "--format=%B", "HEAD"]).unwrap();
        assert!(full.starts_with("reworded subject\n\n"), "got: {full:?}");
        assert!(
            full.contains("line with \x1e record-sep and \x1f unit-sep"),
            "control chars lost from reworded body: {full:?}"
        );
        for expected in ["# hash", "; semi", ". dot", "` tick"] {
            assert!(
                full.contains(expected),
                "punctuation-prefixed line '{expected}' stripped during reword: {full:?}"
            );
        }
        let _ = std::fs::remove_dir_all(engine.repo_path);
    }

    #[test]
    fn sequence_editor_aborts_cleanly_if_branch_or_head_changes_mid_launch() {
        let engine = repo();
        let head_before = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();
        let onto = engine
            .run_git(&["rev-parse", "HEAD~2"])
            .unwrap()
            .trim()
            .to_string();
        let plan_dir = std::env::temp_dir().join(format!("hhr_seq_toctou_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(plan_dir.join("hm")).unwrap();
        std::fs::write(plan_dir.join("hm").join("i"), "").unwrap();
        std::fs::write(plan_dir.join("t"), format!("drop {head_before}\n")).unwrap();

        // Switch to `other` while `HEDGEHOG_EXPECTED_REF` still points to `refs/heads/main`.
        engine.create_branch("other", None, true).unwrap();
        let other_before = engine
            .run_git(&["rev-parse", "refs/heads/other"])
            .unwrap()
            .trim()
            .to_string();

        let mut cmd = base_command(engine.git_binary());
        cmd.env("HEDGEHOG_PLAN", &plan_dir)
            .env("HEDGEHOG_EXPECTED_REF", "refs/heads/main")
            .env("HEDGEHOG_EXPECTED_HEAD", &head_before)
            .env("GIT_SEQUENCE_EDITOR", SEQUENCE_EDITOR)
            .args(["rebase", "-i", "--no-autosquash", &onto]);
        let err = run_rebase(&engine, cmd)
            .expect_err("SEQUENCE_EDITOR must abort rebase before detaching HEAD when branch changed");
        assert!(
            err.to_string().contains("Current branch or HEAD changed"),
            "got: {err}"
        );
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        assert_eq!(engine.current_branch_name().unwrap().as_deref(), Some("other"));
        assert_eq!(
            engine.run_git(&["rev-parse", "refs/heads/other"]).unwrap().trim(),
            other_before
        );
        assert!(!engine.git_dir().join("rebase-merge").exists());

        let _ = std::fs::remove_dir_all(&plan_dir);
        let _ = std::fs::remove_dir_all(engine.repo_path);
    }

    #[test]
    fn ignored_file_created_during_rebase_edit_is_protected_by_continue_skip_and_abort() {
        let engine = repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
        std::fs::create_dir_all(engine.repo_path.join("old_dir")).unwrap();
        std::fs::write(engine.repo_path.join("old_dir/keep.txt"), "keep\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base edit guard", false, false).unwrap();
        let base_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // C1: edit pause commit
        std::fs::write(engine.repo_path.join("step1.txt"), "step1\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("c1 edit stop", false, false).unwrap();

        // C2: adds tracked `secret.env` AND `old_dir/relocated.env`
        std::fs::write(engine.repo_path.join("secret.env"), "FROM_C2\n").unwrap();
        std::fs::write(engine.repo_path.join("old_dir/relocated.env"), "FROM_C2_OLD\n").unwrap();
        engine
            .run_git(&["add", "-f", "secret.env", "old_dir/relocated.env"])
            .unwrap();
        engine.commit("c2 add secret files", false, false).unwrap();

        let mut plan = plan_interactive_rebase(&engine, &base_oid).unwrap();
        assert_eq!(plan.len(), 2);
        plan[0].action = RebaseAction::Edit;
        execute_interactive_rebase(&engine, &base_oid, &plan).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);
        assert!(!engine.repo_path.join("secret.env").exists());

        // While paused at Edit (C1), user creates ignored `secret.env` on disk.
        std::fs::write(engine.repo_path.join("secret.env"), "EDIT_LOCAL_KEEP\n").unwrap();

        let legacy = engine.clone().with_legacy_merge_guard_for_test();
        for (label, eng) in [("default", &engine), ("legacy-2.34", &legacy)] {
            let err_cont =
                rebase_continue(eng).expect_err(&format!("{label}: rebase_continue must protect secret.env"));
            assert!(
                err_cont.to_string().contains("secret.env"),
                "{label} cont: {err_cont}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
                "EDIT_LOCAL_KEEP\n"
            );

            let err_skip =
                rebase_skip(eng).expect_err(&format!("{label}: rebase_skip must protect secret.env"));
            assert!(
                err_skip.to_string().contains("secret.env"),
                "{label} skip: {err_skip}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
                "EDIT_LOCAL_KEEP\n"
            );

            let err_abort =
                rebase_abort(eng).expect_err(&format!("{label}: rebase_abort must protect secret.env"));
            assert!(
                err_abort.to_string().contains("secret.env"),
                "{label} abort: {err_abort}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
                "EDIT_LOCAL_KEEP\n"
            );
        }

        // Also test directory-rename relocation during Edit: user moves `old_dir -> new_dir` in the
        // index during Edit, removes `secret.env`, creates ignored `new_dir/relocated.env`, and
        // tries `rebase_continue` -> C2's `old_dir/relocated.env` would relocate to `new_dir/relocated.env`!
        std::fs::remove_file(engine.repo_path.join("secret.env")).unwrap();
        engine.run_git(&["mv", "old_dir", "new_dir"]).unwrap();
        std::fs::write(
            engine.repo_path.join("new_dir/relocated.env"),
            "EDIT_RENAMED_KEEP\n",
        )
        .unwrap();
        for (label, eng) in [("default", &engine), ("legacy-2.34", &legacy)] {
            let err_cont = rebase_continue(eng).expect_err(&format!(
                "{label}: rebase_continue must protect dir-rename-relocated new_dir/relocated.env"
            ));
            assert!(
                err_cont.to_string().contains("new_dir/relocated.env"),
                "{label} dir-rename cont: {err_cont}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("new_dir/relocated.env")).unwrap(),
                "EDIT_RENAMED_KEEP\n"
            );
        }

        // Verify real `.git/index` was NOT corrupted by `rebase_continue`'s TempObjDir index commit!
        let fsck = engine.run_git(&["fsck", "--full"]).unwrap();
        assert!(!fsck.contains("invalid sha1 pointer"), "fsck: {fsck}");

        // Once the ignored file is moved out of the way, abort succeeds cleanly.
        std::fs::remove_file(engine.repo_path.join("new_dir/relocated.env")).unwrap();
        rebase_abort(&engine).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        let _ = std::fs::remove_dir_all(engine.repo_path);
    }
}
