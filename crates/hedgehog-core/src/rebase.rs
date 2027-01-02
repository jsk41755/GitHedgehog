use crate::error::{HedgehogError, Result};
use crate::git_exec::{GitEngine, base_command};
use crate::models::{RebaseAction, RebaseTodoItem, RepoState};
use std::collections::{HashMap, HashSet};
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
        "--encoding=UTF-8",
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
            "--encoding=UTF-8",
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
        .args([
            "-c",
            "i18n.commitEncoding=UTF-8",
            "-c",
            &format!("core.commentChar={safe_comment_char}"),
        ]);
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
    let raw = read_text_lossy_long_path(&engine.git_dir().join("rebase-merge").join("hc"))
        .or_else(|_| {
            read_text_lossy_long_path(
                &engine
                    .git_dir()
                    .join("rebase-merge")
                    .join("hedgehog-comment-char"),
            )
        })
        .ok()?;
    let ch = raw.trim().chars().next()?;
    if raw.trim().chars().count() == 1 && !ch.is_control() && !ch.is_whitespace() {
        Some(ch)
    } else {
        None
    }
}

fn read_bytes_long_path(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(b) => Ok(b),
        #[cfg(target_os = "windows")]
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            let s = path.to_string_lossy();
            if !s.starts_with(r"\\?\") && path.is_absolute() {
                std::fs::read(format!(r"\\?\{s}"))
            } else {
                Err(e)
            }
        }
        #[cfg(target_os = "windows")]
        Err(e) => {
            let s = path.to_string_lossy();
            if !s.starts_with(r"\\?\") && path.is_absolute() && s.len() >= 240 {
                std::fs::read(format!(r"\\?\{s}"))
            } else {
                Err(e)
            }
        }
        #[cfg(not(target_os = "windows"))]
        Err(e) => Err(e),
    }
}

/// Lossy UTF-8 reader for Git rebase control/patch files (`git-rebase-todo`, `rebase-apply/0001..`).
/// Never fails with `InvalidData` when external commits or patch contents contain CP949/EUC-KR/
/// Shift-JIS/Latin-1 bytes: all Git structural keywords, hex OIDs, and C-quoted paths are ASCII.
fn read_text_lossy_long_path(path: &std::path::Path) -> std::io::Result<String> {
    read_bytes_long_path(path).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Reads an optional rebase metadata file, returning `Ok(None)` strictly on `NotFound` and
/// failing closed (`Err`) on permission or I/O errors so guards are never silently bypassed.
fn read_optional_rebase_file(path: &std::path::Path) -> Result<Option<String>> {
    match read_text_lossy_long_path(path) {
        Ok(content) => Ok(Some(content)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(HedgehogError::InvalidOperation(format!(
            "Failed to read rebase metadata file '{}': {e}",
            path.display()
        ))),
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
    // `engine.git_dir()` is already resolved via `git rev-parse --absolute-git-dir` (pointing to
    // `.git` in normal repos and `.git/worktrees/<name>` in linked worktrees, where per-worktree
    // `rebase-merge/` and `rebase-apply/` state lives), avoiding extra Git subprocess spawns.
    engine.git_dir().join(rel)
}

/// Detects the comment prefix used inside `git-rebase-todo` from Git's own footer lines
/// (e.g. `<prefix> Rebase <from>..<to> onto <onto>` or `<prefix> Commands:`) so external rebases
/// launched with one-off `-c core.commentChar=...` or `core.commentChar=auto` are still parsed
/// accurately.
fn detect_comment_prefix_from_todo(todo_content: &str) -> Option<String> {
    for raw_line in todo_content.trim_start_matches('\u{feff}').lines() {
        let line = raw_line.trim();
        for marker in [" Rebase ", " Commands:"] {
            if let Some(idx) = line.find(marker) {
                let prefix = &line[..idx];
                if !prefix.is_empty() && prefix.chars().all(|c| !c.is_alphanumeric() && !c.is_whitespace()) {
                    return Some(prefix.to_string());
                }
            }
        }
    }
    None
}

fn active_rebase_comment_prefix(engine: &GitEngine, todo_content: &str) -> Result<String> {
    if let Some(ch) = saved_comment_char(engine) {
        return Ok(ch.to_string());
    }
    // Check both `core.commentString` (Git 2.45+, takes precedence) and `core.commentChar`
    // in one single config query, failing closed on real config errors.
    let mut comment_string: Option<String> = None;
    let mut comment_char: Option<String> = None;
    let mut cmd = base_command(engine.git_binary());
    cmd.current_dir(&engine.repo_path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "config",
            "--null",
            "--get-regexp",
            "^core\\.comment(string|char)$",
        ]);
    let output = cmd.output()?;
    match output.status.code() {
        Some(0) => {
            let raw = String::from_utf8_lossy(&output.stdout);
            for record in raw.split('\0').filter(|r| !r.is_empty()) {
                let Some((key, val)) = record.split_once('\n') else {
                    continue;
                };
                let v = val.trim();
                if v.is_empty() {
                    continue;
                }
                match key.to_ascii_lowercase().as_str() {
                    "core.commentstring" => comment_string = Some(v.to_string()),
                    "core.commentchar" => comment_char = Some(v.to_string()),
                    _ => {}
                }
            }
        }
        Some(1) if output.stderr.is_empty() => {}
        _ => {
            return Err(HedgehogError::GitCommandFailed {
                command: "git config --null --get-regexp ^core\\.comment(string|char)$".into(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
    }
    if let Some(detected) = detect_comment_prefix_from_todo(todo_content) {
        return Ok(detected);
    }
    if let Some(cs) = comment_string
        && !cs.eq_ignore_ascii_case("auto")
    {
        return Ok(cs);
    }
    if let Some(cc) = comment_char
        && !cc.eq_ignore_ascii_case("auto")
    {
        return Ok(cc);
    }
    Ok("#".to_string())
}

fn extract_mbox_commit_oid(patch: &str) -> Option<String> {
    let first_line = patch.lines().next()?.trim();
    let rest = first_line.strip_prefix("From ")?;
    let oid = rest.split_whitespace().next()?;
    if (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(oid.to_string())
    } else {
        None
    }
}

/// Parses remaining executable steps from `rebase-merge/git-rebase-todo` (including
/// `--rebase-merges` `label`/`reset`/`merge` instructions and `autostash`), or remaining patches
/// from `rebase-apply/0001..NNNN` (including binary/empty/quoted/CP949 patches and `autostash`).
/// Resolves all commit revisions in ONE batched `git cat-file --batch-check` invocation via stdin
/// so large rebases (800+ commits) never spawn per-commit subprocesses or exceed Windows CLI limits.
/// Fails closed if an existing rebase metadata or patch file cannot be read.
fn collect_pending_rebase_plan(engine: &GitEngine) -> Result<crate::git_exec::PendingRebasePlan> {
    use crate::git_exec::{PendingRebasePlan, RebaseResumeStep};

    let mut plan = PendingRebasePlan::default();

    let merge_todo = git_path_in_repo(engine, "rebase-merge/git-rebase-todo");
    if let Some(content) = read_optional_rebase_file(&merge_todo)? {
        plan.autostash_oid = read_optional_rebase_file(&git_path_in_repo(engine, "rebase-merge/autostash"))?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let comment_prefix = active_rebase_comment_prefix(engine, &content)?;
        enum RawStep {
            Commit(String),
            Label(String),
            Reset(String),
            Merge(Vec<String>),
        }

        let mut raw_steps: Vec<RawStep> = Vec::new();
        let mut defined_labels: HashSet<String> = HashSet::new();
        let mut has_graph_cmd = false;
        let mut revs_to_resolve: Vec<String> = Vec::new();
        let mut seen_revs: HashSet<String> = HashSet::new();
        let mut queue_rev = |rev: &str| {
            if !rev.is_empty() && seen_revs.insert(rev.to_string()) {
                revs_to_resolve.push(rev.to_string());
            }
        };

        for raw_line in content.trim_start_matches('\u{feff}').lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(&comment_prefix) || line.starts_with('#') {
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
                    if let Some(rev) = token {
                        queue_rev(rev);
                        raw_steps.push(RawStep::Commit(rev.to_string()));
                    }
                }
                "label" | "l" => {
                    if let Some(name) = parts.next()
                        && !name.starts_with(&comment_prefix)
                        && !name.starts_with('#')
                    {
                        has_graph_cmd = true;
                        defined_labels.insert(name.to_string());
                        raw_steps.push(RawStep::Label(name.to_string()));
                    }
                }
                "reset" | "t" => {
                    if let Some(target) = parts.next()
                        && !target.starts_with(&comment_prefix)
                        && !target.starts_with('#')
                    {
                        has_graph_cmd = true;
                        if target != "[head]" {
                            queue_rev(target);
                        }
                        raw_steps.push(RawStep::Reset(target.to_string()));
                    }
                }
                "merge" | "m" => {
                    // Syntax: `merge [-C <commit> | -c <commit>] <label>... [# <oneline>]`
                    has_graph_cmd = true;
                    let mut parents: Vec<String> = Vec::new();
                    let mut skip_next = false;
                    for tok in parts {
                        if skip_next {
                            skip_next = false;
                            continue;
                        }
                        if tok.starts_with(&comment_prefix) || tok.starts_with('#') {
                            break;
                        }
                        if tok == "-C" || tok == "-c" {
                            skip_next = true;
                            continue;
                        }
                        if tok.starts_with("-C") || tok.starts_with("-c") {
                            continue;
                        }
                        if tok.starts_with('-') {
                            continue;
                        }
                        queue_rev(tok);
                        parents.push(tok.to_string());
                    }
                    if !parents.is_empty() {
                        raw_steps.push(RawStep::Merge(parents));
                    }
                }
                _ => {}
            }
        }

        if has_graph_cmd {
            // Seed pre-existing `refs/rewritten/*` labels (and `onto` from `rebase-merge/onto`)
            // in ONE `for-each-ref` call only when `--rebase-merges` instructions exist.
            let refs_raw = engine.run_git(&[
                "for-each-ref",
                "--format=%(refname:strip=2)%00%(objectname)",
                "refs/rewritten",
            ])?;
            for line in refs_raw.lines() {
                if let Some((name, oid)) = line.split_once('\0') {
                    let name = name.trim();
                    let oid = oid.trim();
                    if !name.is_empty() && !oid.is_empty() {
                        plan.initial_labels.insert(name.to_string(), oid.to_string());
                    }
                }
            }
            if !plan.initial_labels.contains_key("onto")
                && let Some(onto_oid) =
                    read_optional_rebase_file(&git_path_in_repo(engine, "rebase-merge/onto"))?
            {
                let trimmed = onto_oid.trim();
                if !trimmed.is_empty() {
                    plan.initial_labels
                        .insert("onto".to_string(), trimmed.to_string());
                }
            }
        }

        let rev_refs: Vec<&str> = revs_to_resolve.iter().map(String::as_str).collect();
        let resolved_map = engine.resolve_commit_oids_batch(&rev_refs)?;

        for step in raw_steps {
            match step {
                RawStep::Commit(rev) => {
                    let Some(oid) = resolved_map.get(&rev) else {
                        return Err(HedgehogError::InvalidOperation(format!(
                            "Cannot verify rebase safety: failed to resolve pending commit '{rev}' in git-rebase-todo."
                        )));
                    };
                    plan.steps.push(RebaseResumeStep::ApplyCommit(oid.clone()));
                }
                RawStep::Label(name) => {
                    plan.steps.push(RebaseResumeStep::Label(name));
                }
                RawStep::Reset(target) => {
                    let is_label = plan.initial_labels.contains_key(&target)
                        || defined_labels.contains(&target)
                        || target == "[head]";
                    let resolved = if is_label {
                        target
                    } else {
                        resolved_map.get(&target).cloned().unwrap_or(target)
                    };
                    plan.steps.push(RebaseResumeStep::Reset(resolved));
                }
                RawStep::Merge(parents) => {
                    let mapped: Vec<String> = parents
                        .into_iter()
                        .map(|p| {
                            if plan.initial_labels.contains_key(&p) || defined_labels.contains(&p) {
                                p
                            } else {
                                resolved_map.get(&p).cloned().unwrap_or(p)
                            }
                        })
                        .collect();
                    plan.steps.push(RebaseResumeStep::Merge(mapped));
                }
            }
        }
        return Ok(plan);
    }

    // Legacy `git rebase --apply` queue (`rebase-apply/next..last`) + `autostash`.
    // When paused on conflict at `next`, both `--continue` (commits current index as `next`)
    // and `--skip` (resets to HEAD) proceed by applying patches `(next + 1)..=last`.
    let apply_next = git_path_in_repo(engine, "rebase-apply/next");
    let apply_last = git_path_in_repo(engine, "rebase-apply/last");
    if let (Some(next_s), Some(last_s)) = (
        read_optional_rebase_file(&apply_next)?,
        read_optional_rebase_file(&apply_last)?,
    ) && let (Ok(next), Ok(last)) = (next_s.trim().parse::<usize>(), last_s.trim().parse::<usize>())
    {
        plan.autostash_oid = read_optional_rebase_file(&git_path_in_repo(engine, "rebase-apply/autostash"))?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let start = next.saturating_add(1);
        let mut patches: Vec<(Option<String>, String)> = Vec::new();
        let mut candidate_oids: Vec<String> = Vec::new();
        let mut seen_oids: HashSet<String> = HashSet::new();
        for i in start..=last {
            let patch_path = git_path_in_repo(engine, &format!("rebase-apply/{i:04}"));
            if let Some(patch) = read_optional_rebase_file(&patch_path)? {
                let maybe_oid = extract_mbox_commit_oid(&patch);
                if let Some(ref oid) = maybe_oid
                    && seen_oids.insert(oid.clone())
                {
                    candidate_oids.push(oid.clone());
                }
                patches.push((maybe_oid, patch));
            }
        }
        let oid_refs: Vec<&str> = candidate_oids.iter().map(String::as_str).collect();
        let verified = engine.resolve_commit_oids_batch(&oid_refs)?;
        for (maybe_oid, patch) in patches {
            if let Some(oid) = maybe_oid.and_then(|o| verified.get(&o).cloned()) {
                plan.steps.push(RebaseResumeStep::ApplyCommit(oid));
            } else {
                // External mailbox patch (`git am`) whose commit is not in the local object store:
                // parse ALL target paths including binary, empty, C-quoted, CP949, and custom-prefix diffs.
                plan.extra_paths
                    .extend(crate::diff::extract_patch_target_paths(&patch));
            }
        }
    }

    Ok(plan)
}

/// Identifies tracked working-tree or staged edits that are UNRELATED to the currently paused
/// rebase stop and would be silently discarded by `git rebase --skip` / `git rebase --abort`
/// (`git reset --hard`):
/// - On an `Edit` stop (or any clean pause without conflicts), Git paused with a clean index and
///   worktree, so ANY tracked staged or unstaged modification is a user edit.
/// - On a conflict stop, any unstaged modification to a non-conflicted tracked file is always a
///   user edit, and any staged file whose path (and staged blob) does not originate from the
///   paused commit (`REBASE_HEAD` / `stopped-sha` / `rebase-apply/original-commit` / `patch`) is
///   likewise an unrelated user edit.
pub fn unrelated_rebase_dirty_files(engine: &GitEngine) -> Result<Vec<String>> {
    use crate::models::FileChangeKind;

    let status = engine.working_tree_status()?;
    let conflicted_set: HashSet<&str> = status.conflicted.iter().map(|c| c.path.as_str()).collect();

    let is_edit_stop = git_path_in_repo(engine, "rebase-merge/amend").is_file();
    let stopped_oid = if is_edit_stop {
        None
    } else {
        read_optional_rebase_file(&git_path_in_repo(engine, "rebase-merge/stopped-sha"))
            .ok()
            .flatten()
            .or_else(|| {
                read_optional_rebase_file(&git_path_in_repo(engine, "rebase-apply/original-commit"))
                    .ok()
                    .flatten()
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                engine
                    .run_git(&["rev-parse", "--verify", "--quiet", "REBASE_HEAD"])
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
    };

    let mut paused_paths: HashSet<String> = conflicted_set.iter().map(|s| (*s).to_string()).collect();
    let mut paused_blobs: HashSet<String> = HashSet::new();

    if !is_edit_stop {
        if let Some(ref oid) = stopped_oid {
            if let Ok(raw) = engine.run_git(&[
                "-c",
                "diff.ignoreSubmodules=none",
                "-c",
                "diff.relative=false",
                "diff-tree",
                "--no-commit-id",
                "-r",
                "--root",
                "--raw",
                "-z",
                oid,
                "--",
            ]) {
                let mut iter = raw.split('\0');
                while let Some(meta) = iter.next() {
                    if meta.is_empty() {
                        continue;
                    }
                    let Some(path) = iter.next() else {
                        break;
                    };
                    if !path.is_empty() {
                        paused_paths.insert(path.to_string());
                    }
                    // Raw format: `:old_mode new_mode old_oid new_oid status`
                    let mut parts = meta.split_whitespace();
                    let _old_mode = parts.next();
                    let _new_mode = parts.next();
                    let _old_oid = parts.next();
                    if let Some(new_oid) = parts.next()
                        && !new_oid.bytes().all(|b| b == b'0')
                    {
                        paused_blobs.insert(new_oid.to_string());
                    }
                }
            }
        } else if let Ok(Some(patch)) =
            read_optional_rebase_file(&git_path_in_repo(engine, "rebase-apply/patch"))
        {
            for p in crate::diff::extract_patch_target_paths(&patch) {
                paused_paths.insert(p);
            }
        }
    }

    let mut dirty: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut record = |p: &str| {
        if seen.insert(p.to_string()) {
            dirty.push(p.to_string());
        }
    };

    // Any unstaged modification to a tracked non-conflicted file is ALWAYS a user edit.
    for entry in &status.unstaged {
        if entry.kind == FileChangeKind::Untracked {
            continue;
        }
        if !conflicted_set.contains(entry.path.as_str()) {
            record(&entry.path);
        }
    }

    // Staged changes: on an `Edit` stop (or when no paused conflict commit exists), every staged
    // file is a user edit; on a conflict stop, any staged file not belonging to the paused commit
    // (by path or relocated blob OID) is an unrelated user edit.
    let mut candidates_to_check_blob: Vec<&str> = Vec::new();
    for entry in &status.staged {
        if is_edit_stop || (stopped_oid.is_none() && paused_paths.is_empty()) {
            record(&entry.path);
            continue;
        }
        let matches_path = paused_paths.contains(entry.path.as_str())
            || entry
                .old_path
                .as_deref()
                .is_some_and(|old| paused_paths.contains(old));
        if matches_path {
            continue;
        }
        if !paused_blobs.is_empty() && entry.kind != FileChangeKind::Deleted {
            candidates_to_check_blob.push(entry.path.as_str());
        } else {
            record(&entry.path);
        }
    }

    if !candidates_to_check_blob.is_empty() {
        let mut args = vec!["ls-files", "--stage", "-z", "--"];
        args.extend(candidates_to_check_blob.iter().copied());
        let mut path_to_blob: HashMap<String, String> = HashMap::new();
        if let Ok(raw) = engine.run_git(&args) {
            for rec in raw.split('\0').filter(|r| !r.is_empty()) {
                if let Some((meta, p)) = rec.split_once('\t')
                    && let Some(oid) = meta.split_whitespace().nth(1)
                {
                    path_to_blob.insert(p.to_string(), oid.to_string());
                }
            }
        }
        for p in candidates_to_check_blob {
            let from_paused_blob = path_to_blob.get(p).is_some_and(|oid| paused_blobs.contains(oid));
            if !from_paused_blob {
                record(p);
            }
        }
    }

    dirty.sort();
    Ok(dirty)
}

/// Exact fingerprint of a single unrelated dirty file captured when opening a destructive
/// rebase Skip/Abort confirmation dialog so edits made *after* confirmation opened are never
/// silently discarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseDirtyFileSnapshot {
    pub path: String,
    pub worktree_state: Option<String>,
    pub index_blob: Option<String>,
}

/// Snapshot of all unrelated uncommitted tracked edits present when the user opened the
/// rebase Skip/Abort confirmation dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RebaseDirtySnapshot {
    pub files: Vec<RebaseDirtyFileSnapshot>,
}

impl RebaseDirtySnapshot {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn paths(&self) -> Vec<String> {
        self.files.iter().map(|f| f.path.clone()).collect()
    }
}

/// Captures both the list of unrelated dirty tracked files AND their exact live index +
/// working-tree content fingerprints in at most 2 batched Git calls.
pub fn unrelated_rebase_dirty_snapshot(engine: &GitEngine) -> Result<RebaseDirtySnapshot> {
    let dirty = unrelated_rebase_dirty_files(engine)?;
    if dirty.is_empty() {
        return Ok(RebaseDirtySnapshot::default());
    }

    // 1. Capture live index blob OIDs in batched chunks.
    let mut index_blobs: HashMap<String, String> = HashMap::with_capacity(dirty.len());
    let mut chunk_start = 0;
    while chunk_start < dirty.len() {
        let mut chunk_end = chunk_start;
        let mut chunk_bytes = 0usize;
        while chunk_end < dirty.len() {
            let add_len = dirty[chunk_end].len() + 3;
            if chunk_end > chunk_start && (chunk_bytes + add_len > 16_000 || chunk_end - chunk_start >= 256) {
                break;
            }
            chunk_bytes += add_len;
            chunk_end += 1;
        }
        let slice = &dirty[chunk_start..chunk_end];
        let mut args = Vec::with_capacity(6 + slice.len());
        args.extend(["-c", "core.quotePath=false", "ls-files", "--stage", "-z", "--"]);
        args.extend(slice.iter().map(String::as_str));
        let raw = engine.run_git(&args)?;
        for rec in raw.split('\0').filter(|r| !r.is_empty()) {
            if let Some((meta, p)) = rec.split_once('\t') {
                // Keep mode + blob OID so executable-bit changes are captured too.
                index_blobs.insert(p.to_string(), meta.to_string());
            }
        }
        chunk_start = chunk_end;
    }

    // 2. Capture live working-tree fingerprints for regular files (via one batched `git hash-object`),
    //    symlinks (link target bytes), directories, or missing/deleted entries.
    let mut wt_states: HashMap<String, Option<String>> = HashMap::with_capacity(dirty.len());
    let mut regular_files: Vec<String> = Vec::new();
    for p in &dirty {
        let abs = engine.repo_path.join(p);
        match std::fs::symlink_metadata(&abs) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&abs)
                    .map(|t| t.to_string_lossy().into_owned())
                    .unwrap_or_default();
                wt_states.insert(p.clone(), Some(format!("symlink:{target}")));
            }
            Ok(meta) if meta.is_dir() => {
                wt_states.insert(p.clone(), Some("dir".to_string()));
            }
            Ok(_) => {
                regular_files.push(p.clone());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                wt_states.insert(p.clone(), None);
            }
            Err(e) => return Err(e.into()),
        }
    }

    if !regular_files.is_empty() {
        // Use individual `--no-filters -- <path>` only if a path contains a newline; otherwise
        // batch all regular files in ONE single `git hash-object --no-filters --stdin-paths` call!
        let has_newline = regular_files.iter().any(|p| p.contains(['\n', '\r']));
        if has_newline {
            for p in &regular_files {
                let oid = engine
                    .run_git(&["hash-object", "--no-filters", "--", p])?
                    .trim()
                    .to_string();
                wt_states.insert(p.clone(), Some(format!("file:{oid}")));
            }
        } else {
            let mut stdin_buf = String::with_capacity(regular_files.len() * 32);
            for p in &regular_files {
                stdin_buf.push_str(p);
                stdin_buf.push('\n');
            }
            let out =
                engine.run_git_with_stdin(&["hash-object", "--no-filters", "--stdin-paths"], &stdin_buf)?;
            let oids: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            if oids.len() != regular_files.len() {
                return Err(HedgehogError::Parse(
                    "Unexpected output count from git hash-object --stdin-paths".into(),
                ));
            }
            for (p, oid) in regular_files.into_iter().zip(oids) {
                wt_states.insert(p, Some(format!("file:{oid}")));
            }
        }
    }

    let files = dirty
        .into_iter()
        .map(|path| RebaseDirtyFileSnapshot {
            worktree_state: wt_states.remove(&path).flatten(),
            index_blob: index_blobs.remove(&path),
            path,
        })
        .collect();
    Ok(RebaseDirtySnapshot { files })
}

fn verify_confirmed_rebase_dirty_snapshot(
    engine: &GitEngine,
    confirmed: &RebaseDirtySnapshot,
    action: &str,
) -> Result<()> {
    let live = unrelated_rebase_dirty_snapshot(engine)?;
    if live.is_empty() {
        return Ok(());
    }
    let confirmed_map: HashMap<&str, &RebaseDirtyFileSnapshot> =
        confirmed.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut changed: Vec<&str> = Vec::new();
    for entry in &live.files {
        match confirmed_map.get(entry.path.as_str()) {
            Some(prev)
                if prev.worktree_state == entry.worktree_state && prev.index_blob == entry.index_blob => {}
            _ => changed.push(entry.path.as_str()),
        }
    }
    if changed.is_empty() {
        return Ok(());
    }
    let shown: Vec<&str> = changed.iter().copied().take(5).collect();
    let suffix = if changed.len() > 5 {
        format!(" (+{} more)", changed.len() - 5)
    } else {
        String::new()
    };
    Err(HedgehogError::InvalidOperation(format!(
        "Refusing to {action} rebase because uncommitted edits changed after the confirmation dialog opened: {}{suffix}. Review your changes and try again.",
        shown.join(", ")
    )))
}

fn check_no_unrelated_rebase_edits(engine: &GitEngine, action: &str) -> Result<()> {
    let dirty = unrelated_rebase_dirty_files(engine)?;
    if dirty.is_empty() {
        return Ok(());
    }
    let shown: Vec<&str> = dirty.iter().map(String::as_str).take(5).collect();
    let suffix = if dirty.len() > 5 {
        format!(" (+{} more)", dirty.len() - 5)
    } else {
        String::new()
    };
    Err(HedgehogError::InvalidOperation(format!(
        "Refusing to {action} rebase because uncommitted edits in unrelated tracked file(s) would be permanently discarded: {}{suffix}. Commit, stash, or explicitly confirm discarding them first.",
        shown.join(", ")
    )))
}

pub fn rebase_continue(engine: &GitEngine) -> Result<String> {
    let plan = collect_pending_rebase_plan(engine)?;
    engine.check_rebase_resume_ignored_file_conflicts(&plan, false)?;
    let mut cmd = base_command(engine.git_binary());
    if git_path_in_repo(engine, "rebase-merge/hm/i").is_file() {
        cmd.args(["-c", "i18n.commitEncoding=UTF-8"]);
    }
    if let Some(ch) = saved_comment_char(engine) {
        cmd.args(["-c", &format!("core.commentChar={ch}")]);
    }
    #[cfg(target_os = "windows")]
    cmd.args(["-c", "core.longpaths=true"]);
    cmd.args(["rebase", "--continue"]);
    run_rebase(engine, cmd)
}

pub fn rebase_skip(engine: &GitEngine) -> Result<String> {
    check_no_unrelated_rebase_edits(engine, "skip")?;
    rebase_skip_discarding_edits(engine)
}

/// Runs `git rebase --skip` only if the live unrelated dirty tracked files still match the exact
/// file set and content hashes captured when the confirmation dialog was displayed.
pub fn rebase_skip_with_confirmed_snapshot(
    engine: &GitEngine,
    confirmed: &RebaseDirtySnapshot,
) -> Result<String> {
    verify_confirmed_rebase_dirty_snapshot(engine, confirmed, "skip")?;
    rebase_skip_discarding_edits(engine)
}

/// Runs `git rebase --skip` after the user explicitly confirmed discarding uncommitted edits,
/// while still enforcing all untracked/ignored local file and autostash protection guards.
pub fn rebase_skip_discarding_edits(engine: &GitEngine) -> Result<String> {
    let plan = collect_pending_rebase_plan(engine)?;
    engine.check_rebase_resume_ignored_file_conflicts(&plan, true)?;
    let mut cmd = base_command(engine.git_binary());
    if git_path_in_repo(engine, "rebase-merge/hm/i").is_file() {
        cmd.args(["-c", "i18n.commitEncoding=UTF-8"]);
    }
    if let Some(ch) = saved_comment_char(engine) {
        cmd.args(["-c", &format!("core.commentChar={ch}")]);
    }
    #[cfg(target_os = "windows")]
    cmd.args(["-c", "core.longpaths=true"]);
    cmd.args(["rebase", "--skip"]);
    run_rebase(engine, cmd)
}

pub fn rebase_abort(engine: &GitEngine) -> Result<String> {
    check_no_unrelated_rebase_edits(engine, "abort")?;
    rebase_abort_discarding_edits(engine)
}

/// Runs `git rebase --abort` only if the live unrelated dirty tracked files still match the exact
/// file set and content hashes captured when the confirmation dialog was displayed.
pub fn rebase_abort_with_confirmed_snapshot(
    engine: &GitEngine,
    confirmed: &RebaseDirtySnapshot,
) -> Result<String> {
    verify_confirmed_rebase_dirty_snapshot(engine, confirmed, "abort")?;
    rebase_abort_discarding_edits(engine)
}

/// Runs `git rebase --abort` after the user explicitly confirmed discarding uncommitted edits,
/// while still enforcing all untracked/ignored local file and autostash protection guards.
pub fn rebase_abort_discarding_edits(engine: &GitEngine) -> Result<String> {
    let orig_head = read_optional_rebase_file(&git_path_in_repo(engine, "rebase-merge/orig-head"))?
        .or(read_optional_rebase_file(&git_path_in_repo(
            engine,
            "rebase-apply/orig-head",
        ))?)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let autostash = read_optional_rebase_file(&git_path_in_repo(engine, "rebase-merge/autostash"))?
        .or(read_optional_rebase_file(&git_path_in_repo(
            engine,
            "rebase-apply/autostash",
        ))?)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if orig_head.is_some() || autostash.is_some() {
        engine.check_rebase_abort_ignored_file_conflicts(
            orig_head.as_deref().unwrap_or(""),
            autostash.as_deref(),
        )?;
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

        // Once the ignored file is moved out of the way, `rebase_abort` still protects the
        // staged `old_dir -> new_dir` edit made during Edit until explicitly confirmed!
        std::fs::remove_file(engine.repo_path.join("new_dir/relocated.env")).unwrap();
        let err_dirty = rebase_abort(&engine)
            .expect_err("rebase_abort must refuse to silently discard staged edits made during Edit");
        assert!(
            err_dirty.to_string().contains("new_dir/keep.txt"),
            "got: {err_dirty}"
        );
        rebase_abort_discarding_edits(&engine).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        let _ = std::fs::remove_dir_all(engine.repo_path);
    }

    #[test]
    fn external_rebase_merges_autostash_and_apply_protect_ignored_files() {
        // 1. External `git rebase -r` (`--rebase-merges` with `merge -C <orig> <label>`)
        {
            let engine = repo();
            std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "base\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("base rm", false, false).unwrap();

            engine.create_branch("topic", None, true).unwrap();
            std::fs::write(engine.repo_path.join("secret.env"), "FROM_TOPIC\n").unwrap();
            engine.run_git(&["add", "-f", "secret.env"]).unwrap();
            engine.commit("topic adds secret", false, false).unwrap();

            engine.checkout("main").unwrap();
            engine.create_branch("feat", None, true).unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "feat-c\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("feat edits c", false, false).unwrap();
            engine
                .run_git(&["merge", "--no-ff", "topic", "-m", "Merge topic"])
                .unwrap();

            engine.checkout("main").unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "main-c\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("main edits c", false, false).unwrap();

            engine.checkout("feat").unwrap();
            // Start external `git rebase -r main` -> pauses on conflict in `feat edits c`
            // with `merge -C <oid> Merge-topic # Merge topic` remaining in git-rebase-todo!
            let _ = engine.run_git(&["rebase", "-r", "main"]);
            assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);

            std::fs::write(engine.repo_path.join("c.txt"), "resolved\n").unwrap();
            engine.stage_file("c.txt").unwrap();
            std::fs::write(engine.repo_path.join("secret.env"), "LOCAL_RM_KEEP\n").unwrap();

            let legacy = engine.clone().with_legacy_merge_guard_for_test();
            for (label, eng) in [("default", &engine), ("legacy", &legacy)] {
                let err = rebase_continue(eng).expect_err(&format!(
                    "{label}: external rebase -r continue must protect secret.env from merge step"
                ));
                assert!(err.to_string().contains("secret.env"), "{label}: {err}");
                assert_eq!(
                    std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
                    "LOCAL_RM_KEEP\n"
                );
            }
            std::fs::remove_file(engine.repo_path.join("secret.env")).unwrap();
            rebase_abort(&engine).unwrap();
            let _ = std::fs::remove_dir_all(&engine.repo_path);
        }

        // 2. External `git rebase --autostash` -> ignored file colliding with autostash MUST be
        //    protected across continue, skip, AND abort!
        {
            let engine = repo();
            std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "base\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("base as", false, false).unwrap();

            engine.create_branch("feat", None, true).unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "feat-c\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("feat edits c", false, false).unwrap();

            engine.checkout("main").unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "main-c\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("main edits c", false, false).unwrap();

            engine.checkout("feat").unwrap();
            // Stage `secret.env` so `git rebase --autostash` captures it in `rebase-merge/autostash`
            // and removes it from disk during rebase.
            std::fs::write(engine.repo_path.join("secret.env"), "FROM_AUTOSTASH\n").unwrap();
            engine.run_git(&["add", "-f", "secret.env"]).unwrap();
            let _ = engine.run_git(&["rebase", "--autostash", "main"]);
            assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);
            assert!(engine.git_dir().join("rebase-merge/autostash").is_file());
            assert!(!engine.repo_path.join("secret.env").exists());

            // Resolve conflict and create local ignored `secret.env`.
            std::fs::write(engine.repo_path.join("c.txt"), "resolved\n").unwrap();
            engine.stage_file("c.txt").unwrap();
            std::fs::write(engine.repo_path.join("secret.env"), "LOCAL_AS_KEEP\n").unwrap();

            let legacy = engine.clone().with_legacy_merge_guard_for_test();
            for (label, eng) in [("default", &engine), ("legacy", &legacy)] {
                let err_c = rebase_continue(eng).expect_err(&format!(
                    "{label}: autostash rebase_continue must protect secret.env"
                ));
                assert!(err_c.to_string().contains("secret.env"), "{label} c: {err_c}");
                let err_s = rebase_skip(eng)
                    .expect_err(&format!("{label}: autostash rebase_skip must protect secret.env"));
                assert!(err_s.to_string().contains("secret.env"), "{label} s: {err_s}");
                let err_a = rebase_abort(eng).expect_err(&format!(
                    "{label}: autostash rebase_abort must protect secret.env"
                ));
                assert!(err_a.to_string().contains("secret.env"), "{label} a: {err_a}");
                assert_eq!(
                    std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
                    "LOCAL_AS_KEEP\n"
                );
            }
            std::fs::remove_file(engine.repo_path.join("secret.env")).unwrap();
            rebase_abort(&engine).unwrap();
            let _ = std::fs::remove_dir_all(&engine.repo_path);
        }

        // 3. External `git rebase --apply` where remaining patches add a BINARY ignored file
        //    and an EMPTY ignored file (neither has a `+++ b/...` line!).
        {
            let engine = repo();
            std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "base\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("base apply", false, false).unwrap();

            engine.create_branch("feat", None, true).unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "feat-c\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("feat conflict", false, false).unwrap();

            std::fs::write(engine.repo_path.join("bin.env"), [0u8, 1, 2, 255]).unwrap();
            engine.run_git(&["add", "-f", "bin.env"]).unwrap();
            engine.commit("feat bin", false, false).unwrap();

            std::fs::write(engine.repo_path.join("empty.env"), b"").unwrap();
            engine.run_git(&["add", "-f", "empty.env"]).unwrap();
            engine.commit("feat empty", false, false).unwrap();

            engine.checkout("main").unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "main-c\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("main conflict", false, false).unwrap();

            engine.checkout("feat").unwrap();
            let _ = engine.run_git(&["rebase", "--apply", "main"]);
            assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);

            std::fs::write(engine.repo_path.join("c.txt"), "resolved\n").unwrap();
            engine.stage_file("c.txt").unwrap();
            std::fs::write(engine.repo_path.join("bin.env"), "USER_BIN\n").unwrap();
            std::fs::write(engine.repo_path.join("empty.env"), "USER_EMPTY\n").unwrap();

            let err_bin =
                rebase_continue(&engine).expect_err("rebase --apply continue must protect bin.env/empty.env");
            assert!(
                err_bin.to_string().contains("bin.env") || err_bin.to_string().contains("empty.env"),
                "got: {err_bin}"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("bin.env")).unwrap(),
                "USER_BIN\n"
            );
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("empty.env")).unwrap(),
                "USER_EMPTY\n"
            );

            // Also verify fallback patch parser when `From <oid>` is absent (external `git am`).
            let p2 = engine.git_dir().join("rebase-apply/0002");
            let raw_p2 = std::fs::read_to_string(&p2).unwrap();
            let stripped_p2 = raw_p2.lines().skip(1).collect::<Vec<_>>().join("\n") + "\n";
            std::fs::write(&p2, stripped_p2).unwrap();
            std::fs::remove_file(engine.repo_path.join("empty.env")).unwrap();
            let err_fallback = rebase_continue(&engine)
                .expect_err("rebase --apply patch fallback must protect binary bin.env without +++ line");
            assert!(
                err_fallback.to_string().contains("bin.env"),
                "got: {err_fallback}"
            );

            std::fs::remove_file(engine.repo_path.join("bin.env")).unwrap();
            rebase_abort(&engine).unwrap();
            let _ = std::fs::remove_dir_all(&engine.repo_path);
        }
    }

    #[test]
    fn large_800_commit_rebase_resume_avoids_windows_cli_limit_and_detects_tail_conflict() {
        let engine = repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base 800", false, false).unwrap();
        let base_oid = engine.run_git(&["rev-parse", "HEAD"]).unwrap().trim().to_string();

        // Generate 800 commits cleanly in ~0.2s via `git fast-import` (commit #800 adds `secret.env`).
        let mut fi = String::with_capacity(800 * 180);
        for i in 1..=800usize {
            let file = if i == 800 {
                "secret.env".to_string()
            } else {
                format!("f_{i:04}.txt")
            };
            let body = format!("commit-{i}\n");
            fi.push_str("commit refs/heads/bulk800\n");
            fi.push_str(&format!("mark :{i}\n"));
            fi.push_str(&format!("committer Test <t@t> {} +0000\n", 1_700_000_000 + i));
            fi.push_str(&format!("data {}\ncommit {i}\n", format!("commit {i}\n").len()));
            if i == 1 {
                fi.push_str(&format!("from {base_oid}\n"));
            } else {
                fi.push_str(&format!("from :{}\n", i - 1));
            }
            fi.push_str(&format!("M 100644 inline {file}\n"));
            fi.push_str(&format!("data {}\n{body}", body.len()));
        }
        engine
            .run_git_with_stdin(&["fast-import", "--quiet"], &fi)
            .unwrap();

        let oids_raw = engine
            .run_git(&["rev-list", "--reverse", &format!("{base_oid}..bulk800")])
            .unwrap();
        let oids: Vec<&str> = oids_raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(oids.len(), 800);

        // Synthesize an in-progress `rebase-merge/git-rebase-todo` with all 800 commits (short SHAs)
        // exceeding 32 KiB if passed on Windows argv!
        let rm_dir = engine.git_dir().join("rebase-merge");
        std::fs::create_dir_all(&rm_dir).unwrap();
        let mut todo = String::with_capacity(800 * 24);
        for oid in &oids {
            todo.push_str("pick ");
            todo.push_str(&oid[..12]);
            todo.push_str(" msg\n");
        }
        std::fs::write(rm_dir.join("git-rebase-todo"), &todo).unwrap();
        std::fs::write(rm_dir.join("onto"), format!("{base_oid}\n")).unwrap();
        std::fs::write(rm_dir.join("orig-head"), format!("{}\n", oids[799])).unwrap();

        // 1. With local ignored `secret.env` present, check MUST NOT overflow CLI and MUST catch #800!
        std::fs::write(engine.repo_path.join("secret.env"), "KEEP_800\n").unwrap();
        let plan = collect_pending_rebase_plan(&engine).unwrap();
        assert_eq!(plan.steps.len(), 800);
        let err = engine
            .check_rebase_resume_ignored_file_conflicts(&plan, false)
            .expect_err("800-commit resume pre-check must catch secret.env in commit 800");
        assert!(err.to_string().contains("secret.env"), "got: {err}");

        // 2. Without conflicting ignored file, 800-commit resume pre-check succeeds quickly with fast path!
        std::fs::remove_file(engine.repo_path.join("secret.env")).unwrap();
        engine
            .check_rebase_resume_ignored_file_conflicts(&plan, false)
            .expect("800-commit resume pre-check must succeed cleanly without CLI overflow");

        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn cp949_korean_external_rebase_continue_and_skip_protect_ignored_files() {
        // Raw CP949 bytes for "한글 커밋" (invalid UTF-8!).
        let cp949_subject: &[u8] = &[0xc7, 0xd1, 0xb1, 0xdb, b' ', 0xc4, 0xbf, 0xb9, 0xd4, b'\n'];
        let cp949_body: &[u8] = &[0xc7, 0xd1, 0xb1, 0xdb, b' ', 0xb3, 0xbb, 0xbf, 0xeb, b'\n'];

        for use_apply in [false, true] {
            let engine = repo();
            // Match real CP949 environments (`i18n.commitEncoding=cp949` +
            // `i18n.logOutputEncoding=cp949`) so Git writes raw non-UTF-8 CP949 bytes directly
            // into `rebase-merge/git-rebase-todo` and `rebase-apply/0002`.
            engine
                .run_git(&["config", "i18n.commitEncoding", "cp949"])
                .unwrap();
            engine
                .run_git(&["config", "i18n.logOutputEncoding", "cp949"])
                .unwrap();
            std::fs::write(engine.repo_path.join(".gitignore"), "*.env\n").unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "base\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("base", false, false).unwrap();

            engine.create_branch("feat", None, true).unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "feat-c\n").unwrap();
            engine.stage_all().unwrap();
            let msg_path = engine.repo_path.join(".git/cp949_msg.txt");
            std::fs::write(&msg_path, cp949_subject).unwrap();
            engine
                .run_git(&["commit", "-F", msg_path.to_str().unwrap()])
                .unwrap();

            std::fs::write(engine.repo_path.join("korean.txt"), cp949_body).unwrap();
            std::fs::write(engine.repo_path.join("secret.env"), "FROM_CP949_COMMIT\n").unwrap();
            engine
                .run_git(&["add", "-f", "korean.txt", "secret.env"])
                .unwrap();
            engine
                .run_git(&["commit", "-F", msg_path.to_str().unwrap()])
                .unwrap();

            engine.checkout("main").unwrap();
            std::fs::write(engine.repo_path.join("c.txt"), "main-c\n").unwrap();
            engine.stage_all().unwrap();
            engine.commit("main-c", false, false).unwrap();

            engine.checkout("feat").unwrap();
            let _ = if use_apply {
                engine.run_git(&["rebase", "--apply", "main"])
            } else {
                engine.run_git(&["rebase", "main"])
            };
            assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);

            // Confirm the rebase metadata/patch file actually contains raw non-UTF-8 CP949 bytes!
            // - For `rebase --apply`, Git writes the raw CP949 bytes of `korean.txt` directly into
            //   `rebase-apply/0002`!
            // - For `rebase-merge`, append raw CP949 subject bytes to `git-rebase-todo` (as written
            //   by a CP949 editor or `i18n.commitEncoding=cp949` interactive session) so non-UTF-8
            //   handling is verified directly on `git-rebase-todo` as well.
            let raw_file = if use_apply {
                engine.git_dir().join("rebase-apply/0002")
            } else {
                let todo_path = engine.git_dir().join("rebase-merge/git-rebase-todo");
                let mut bytes = std::fs::read(&todo_path).unwrap();
                if let Some(nl) = bytes.iter().position(|&b| b == b'\n') {
                    let mut patched = Vec::with_capacity(bytes.len() + cp949_subject.len());
                    patched.extend_from_slice(&bytes[..nl]);
                    patched.push(b' ');
                    patched.extend_from_slice(&cp949_subject[..cp949_subject.len() - 1]);
                    patched.extend_from_slice(&bytes[nl..]);
                    bytes = patched;
                }
                std::fs::write(&todo_path, &bytes).unwrap();
                todo_path
            };
            let raw_bytes = std::fs::read(&raw_file).unwrap();
            assert!(
                std::str::from_utf8(&raw_bytes).is_err(),
                "test setup must produce non-UTF-8 CP949 bytes in {}",
                raw_file.display()
            );

            // Resolve conflict and create local ignored `secret.env`.
            std::fs::write(engine.repo_path.join("c.txt"), "resolved\n").unwrap();
            engine.stage_file("c.txt").unwrap();
            std::fs::write(engine.repo_path.join("secret.env"), "LOCAL_CP949_KEEP\n").unwrap();

            let err_c =
                rebase_continue(&engine).expect_err("CP949 external rebase_continue must protect secret.env");
            assert!(err_c.to_string().contains("secret.env"), "got: {err_c}");
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
                "LOCAL_CP949_KEEP\n"
            );

            let err_s = rebase_skip(&engine).expect_err("CP949 external rebase_skip must protect secret.env");
            assert!(err_s.to_string().contains("secret.env"), "got: {err_s}");
            assert_eq!(
                std::fs::read_to_string(engine.repo_path.join("secret.env")).unwrap(),
                "LOCAL_CP949_KEEP\n"
            );

            std::fs::remove_file(engine.repo_path.join("secret.env")).unwrap();
            rebase_abort(&engine).unwrap();
            let _ = std::fs::remove_dir_all(&engine.repo_path);
        }
    }

    #[test]
    fn rebase_skip_and_abort_protect_unrelated_tracked_edits_until_confirmed() {
        let engine = repo();
        std::fs::write(engine.repo_path.join("c.txt"), "base\n").unwrap();
        std::fs::write(engine.repo_path.join("unrelated.txt"), "orig\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("base", false, false).unwrap();

        engine.create_branch("feat", None, true).unwrap();
        std::fs::write(engine.repo_path.join("c.txt"), "feat-c\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("feat-c", false, false).unwrap();

        engine.checkout("main").unwrap();
        std::fs::write(engine.repo_path.join("c.txt"), "main-c\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("main-c", false, false).unwrap();

        // Pause on conflict in `c.txt`.
        engine.checkout("feat").unwrap();
        let _ = engine.run_git(&["rebase", "main"]);
        assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);

        // No unrelated edits yet: `unrelated_rebase_dirty_files` must be empty.
        assert!(unrelated_rebase_dirty_files(&engine).unwrap().is_empty());

        // User edits `unrelated.txt` (unstaged) during conflict pause -> BOTH skip & abort MUST refuse!
        std::fs::write(engine.repo_path.join("unrelated.txt"), "IMPORTANT_EDIT\n").unwrap();
        let err_skip =
            rebase_skip(&engine).expect_err("rebase_skip must not silently discard unrelated edit");
        assert!(err_skip.to_string().contains("unrelated.txt"), "got: {err_skip}");
        let err_abort =
            rebase_abort(&engine).expect_err("rebase_abort must not silently discard unrelated edit");
        assert!(
            err_abort.to_string().contains("unrelated.txt"),
            "got: {err_abort}"
        );
        assert_eq!(
            std::fs::read_to_string(engine.repo_path.join("unrelated.txt")).unwrap(),
            "IMPORTANT_EDIT\n"
        );

        // Even if staged, `unrelated.txt` is NOT part of the paused commit -> still protected!
        engine.stage_file("unrelated.txt").unwrap();
        let err_staged_skip =
            rebase_skip(&engine).expect_err("rebase_skip must protect staged unrelated edit");
        assert!(
            err_staged_skip.to_string().contains("unrelated.txt"),
            "got: {err_staged_skip}"
        );
        let err_staged_abort =
            rebase_abort(&engine).expect_err("rebase_abort must protect staged unrelated edit");
        assert!(
            err_staged_abort.to_string().contains("unrelated.txt"),
            "got: {err_staged_abort}"
        );

        // Explicitly confirmed `rebase_abort_discarding_edits` succeeds cleanly.
        rebase_abort_discarding_edits(&engine).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn cp949_repo_reword_preserves_korean_subject_and_body() {
        let engine = repo();
        engine
            .run_git(&["config", "i18n.commitEncoding", "cp949"])
            .unwrap();
        engine
            .run_git(&["config", "i18n.logOutputEncoding", "cp949"])
            .unwrap();

        // Create two commits encoded in CP949 with Korean subjects & bodies.
        // 한=C7D1 글=B1DB 원=BFF8 본=BABB 일=C0CF 이=C0CC
        let msg1: Vec<u8> = vec![
            0xC7, 0xD1, 0xB1, 0xDB, b'1', b'\n', b'\n', 0xBF, 0xF8, 0xBA, 0xBB, b'1', b'\n',
        ];
        let msg2: Vec<u8> = vec![
            0xC7, 0xD1, 0xB1, 0xDB, b'2', b'\n', b'\n', 0xBF, 0xF8, 0xBA, 0xBB, b'2', b'\n',
        ];
        std::fs::write(engine.repo_path.join("k1.txt"), "1\n").unwrap();
        engine.stage_all().unwrap();
        let m1_path = engine.git_dir().join("m1_cp949.bin");
        std::fs::write(&m1_path, &msg1).unwrap();
        engine
            .run_git(&["commit", "-F", &m1_path.to_string_lossy()])
            .unwrap();

        std::fs::write(engine.repo_path.join("k2.txt"), "2\n").unwrap();
        engine.stage_all().unwrap();
        let m2_path = engine.git_dir().join("m2_cp949.bin");
        std::fs::write(&m2_path, &msg2).unwrap();
        engine
            .run_git(&["commit", "-F", &m2_path.to_string_lossy()])
            .unwrap();

        let mut items = plan_interactive_rebase(&engine, "HEAD~2").unwrap();
        assert_eq!(items[0].subject, "한글1");
        assert_eq!(items[1].subject, "한글2");
        items[0].action = RebaseAction::Edit;
        items[1].action = RebaseAction::Reword;
        items[1].new_message = Some("바뀐 한글 제목2".into());

        execute_interactive_rebase(&engine, "HEAD~2", &items).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);
        rebase_continue(&engine).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);

        let log = engine
            .run_git(&[
                "log",
                "--reverse",
                "--encoding=UTF-8",
                "--format=%s%x1f%b",
                "HEAD~2..HEAD",
            ])
            .unwrap();
        let records: Vec<&str> = log.lines().filter(|s| !s.is_empty()).collect();
        assert_eq!(records, vec!["한글1\x1f원본1", "바뀐 한글 제목2\x1f원본2"]);
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn rebase_skip_and_abort_refuse_edits_added_after_confirmation_snapshot() {
        let engine = repo();
        std::fs::write(engine.repo_path.join("extra1.txt"), "base1\n").unwrap();
        std::fs::write(engine.repo_path.join("extra2.txt"), "base2\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("add extras", false, false).unwrap();

        std::fs::write(engine.repo_path.join("step1.txt"), "s1\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("step1", false, false).unwrap();

        std::fs::write(engine.repo_path.join("step2.txt"), "s2\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("step2", false, false).unwrap();

        let mut items = plan_interactive_rebase(&engine, "HEAD~2").unwrap();
        items[0].action = RebaseAction::Edit;
        execute_interactive_rebase(&engine, "HEAD~2", &items).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);

        // User edits `extra1.txt` before opening confirmation modal -> snapshot captures `extra1.txt`.
        std::fs::write(engine.repo_path.join("extra1.txt"), "before-modal\n").unwrap();
        let confirmed = unrelated_rebase_dirty_snapshot(&engine).unwrap();
        assert_eq!(confirmed.paths(), vec!["extra1.txt"]);

        // AFTER the confirmation dialog opened, user edits a NEW file `extra2.txt`.
        std::fs::write(engine.repo_path.join("extra2.txt"), "added-after-modal\n").unwrap();
        let err_skip = rebase_skip_with_confirmed_snapshot(&engine, &confirmed)
            .expect_err("skip must refuse newly dirtied file added after modal opened");
        assert!(err_skip.to_string().contains("extra2.txt"), "got: {err_skip}");
        let err_abort = rebase_abort_with_confirmed_snapshot(&engine, &confirmed)
            .expect_err("abort must refuse newly dirtied file added after modal opened");
        assert!(err_abort.to_string().contains("extra2.txt"), "got: {err_abort}");

        // Restore `extra2.txt`, then further modify `extra1.txt` itself -> STILL refused!
        std::fs::write(engine.repo_path.join("extra2.txt"), "base2\n").unwrap();
        std::fs::write(
            engine.repo_path.join("extra1.txt"),
            "modified-again-after-modal\n",
        )
        .unwrap();
        let err_changed = rebase_abort_with_confirmed_snapshot(&engine, &confirmed)
            .expect_err("abort must refuse file whose content changed after modal opened");
        assert!(
            err_changed.to_string().contains("extra1.txt"),
            "got: {err_changed}"
        );

        // Re-snapshot with the latest state -> confirmed abort now succeeds cleanly.
        let updated = unrelated_rebase_dirty_snapshot(&engine).unwrap();
        rebase_abort_with_confirmed_snapshot(&engine, &updated).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Clean);
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn rebase_continue_fails_closed_when_todo_commit_cannot_be_resolved() {
        let engine = repo();
        std::fs::write(engine.repo_path.join(".gitignore"), "secret.env\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("gitignore", false, false).unwrap();

        let mut items = plan_interactive_rebase(&engine, "HEAD~2").unwrap();
        items[0].action = RebaseAction::Edit;
        execute_interactive_rebase(&engine, "HEAD~2", &items).unwrap();
        assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);

        // Corrupt a commit hash in `git-rebase-todo` to simulate unresolved object lookup.
        let todo_path = engine.git_dir().join("rebase-merge").join("git-rebase-todo");
        let existing = std::fs::read_to_string(&todo_path).unwrap();
        std::fs::write(
            &todo_path,
            format!("pick deadbeefdeadbeefdeadbeefdeadbeefdeadbeef broken\n{existing}"),
        )
        .unwrap();

        let err = rebase_continue(&engine)
            .expect_err("rebase_continue must fail closed when a pending todo commit cannot resolve");
        assert!(err.to_string().contains("failed to resolve"), "got: {err}");
        assert_eq!(engine.detect_repo_state(), RepoState::Rebasing);

        rebase_abort(&engine).unwrap();
        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }
}
