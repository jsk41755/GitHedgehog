use crate::error::{HedgehogError, Result};
use crate::models::{DiffHunk, DiffLine, DiffLineKind, FileDiff};

/// Parses unified diff output from `git diff`, `git diff --cached`, or `git show`.
pub fn parse_unified_diff(raw: &str) -> Vec<FileDiff> {
    let mut files = Vec::new();
    let mut current_file: Option<FileDiff> = None;
    let mut current_hunk: Option<DiffHunk> = None;
    let mut old_ln: usize = 0;
    let mut new_ln: usize = 0;

    // Unlike str::lines(), keep CR bytes in CRLF file contents for git apply.
    for line in raw.split_terminator('\n') {
        if line.starts_with("diff --git ") {
            if let Some(mut f) = current_file.take() {
                if let Some(h) = current_hunk.take() {
                    f.hunks.push(h);
                }
                files.push(f);
            }
            let (old_p, new_p) = parse_diff_git_header(line);
            current_file = Some(FileDiff {
                path: new_p.clone(),
                old_path: if old_p != new_p { Some(old_p) } else { None },
                header_lines: vec![line.to_string()],
                is_binary: false,
                hunks: Vec::new(),
                additions: 0,
                deletions: 0,
            });
            continue;
        }

        let Some(file) = current_file.as_mut() else {
            continue;
        };

        if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            file.is_binary = true;
            file.header_lines.push(line.to_string());
            continue;
        }

        if line.starts_with("@@ ") {
            if let Some(h) = current_hunk.take() {
                file.hunks.push(h);
            }
            let (os, oc, ns, nc) = parse_hunk_header(line);
            old_ln = os;
            new_ln = ns;
            let idx = file.hunks.len();
            current_hunk = Some(DiffHunk {
                index: idx,
                header: line.to_string(),
                old_start: os,
                old_count: oc,
                new_start: ns,
                new_count: nc,
                lines: Vec::new(),
            });
            continue;
        }

        if let Some(hunk) = current_hunk.as_mut() {
            if let Some(rest) = line.strip_prefix('+') {
                file.additions += 1;
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(new_ln),
                    content: rest.to_string(),
                    no_newline: false,
                });
                new_ln += 1;
            } else if let Some(rest) = line.strip_prefix('-') {
                file.deletions += 1;
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    old_line: Some(old_ln),
                    new_line: None,
                    content: rest.to_string(),
                    no_newline: false,
                });
                old_ln += 1;
            } else if let Some(rest) = line.strip_prefix(' ') {
                hunk.lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(old_ln),
                    new_line: Some(new_ln),
                    content: rest.to_string(),
                    no_newline: false,
                });
                old_ln += 1;
                new_ln += 1;
            } else if line.starts_with("\\ ")
                && let Some(last) = hunk.lines.last_mut()
            {
                // The message after the backslash is localized by Git.
                last.no_newline = true;
            }
        } else {
            if let Some(p) = line.strip_prefix("+++ b/") {
                file.path = p.trim_end_matches('\t').to_string();
            } else if let Some(p) = line.strip_prefix("--- a/")
                && p.trim_end_matches('\t') != file.path
            {
                file.old_path = Some(p.trim_end_matches('\t').to_string());
            }
            file.header_lines.push(line.to_string());
        }
    }

    if let Some(mut f) = current_file.take() {
        if let Some(h) = current_hunk.take() {
            f.hunks.push(h);
        }
        files.push(f);
    }

    files
}

fn parse_diff_git_header(line: &str) -> (String, String) {
    let rest = line.strip_prefix("diff --git ").unwrap_or(line);
    if let Some(pos) = rest.rfind(" b/") {
        let a = rest[..pos].strip_prefix("a/").unwrap_or(&rest[..pos]);
        let b = &rest[pos + 3..];
        (a.trim_matches('"').to_string(), b.trim_matches('"').to_string())
    } else {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        let a_raw = parts.first().copied().unwrap_or("");
        let a = a_raw.strip_prefix("a/").unwrap_or(a_raw);
        let b_raw = parts.get(1).copied().unwrap_or(a);
        let b = b_raw.strip_prefix("b/").unwrap_or(b_raw);
        (a.to_string(), b.to_string())
    }
}

fn parse_hunk_header(line: &str) -> (usize, usize, usize, usize) {
    // Example: @@ -12,7 +14,9 @@ fn main()
    let trimmed = line.trim_start_matches("@@ ");
    let range_part = trimmed.split(" @@").next().unwrap_or("");
    let mut parts = range_part.split_whitespace();
    let old_part = parts.next().unwrap_or("-1,0").trim_start_matches('-');
    let new_part = parts.next().unwrap_or("+1,0").trim_start_matches('+');
    let (os, oc) = parse_range(old_part);
    let (ns, nc) = parse_range(new_part);
    (os, oc, ns, nc)
}

fn parse_range(s: &str) -> (usize, usize) {
    if let Some((start, count)) = s.split_once(',') {
        (start.parse().unwrap_or(1), count.parse().unwrap_or(1))
    } else {
        (s.parse().unwrap_or(1), 1)
    }
}

fn append_patch_line(patch: &mut String, prefix: char, line: &DiffLine) {
    patch.push(prefix);
    patch.push_str(&line.content);
    patch.push('\n');
    if line.no_newline {
        patch.push_str("\\ No newline at end of file\n");
    }
}

/// Builds a valid unified diff patch containing ONLY the specified hunk,
/// suitable for `git apply --cached` (staging) or `git apply -R` (unstaging/discarding).
pub fn build_hunk_patch(file: &FileDiff, hunk_index: usize) -> Result<String> {
    let hunk = file
        .hunks
        .get(hunk_index)
        .ok_or_else(|| HedgehogError::InvalidOperation(format!("Hunk {hunk_index} out of range")))?;

    let mut patch = String::new();
    for h in &file.header_lines {
        patch.push_str(h);
        patch.push('\n');
    }
    patch.push_str(&hunk.header);
    patch.push('\n');
    for line in &hunk.lines {
        let prefix = match line.kind {
            DiffLineKind::Context => ' ',
            DiffLineKind::Added => '+',
            DiffLineKind::Removed => '-',
        };
        append_patch_line(&mut patch, prefix, line);
    }
    Ok(patch)
}

/// Builds a valid single-line patch from a hunk so individual lines can be
/// staged, unstaged, or discarded independently.
///
/// When `reverse` is false (staging an unstaged change):
/// - Unselected Added lines are omitted.
/// - Unselected Removed lines become Context lines.
///
/// When `reverse` is true (unstaging a staged change):
/// - Unselected Removed lines are omitted.
/// - Unselected Added lines become Context lines.
pub fn build_line_patch(
    file: &FileDiff,
    hunk_index: usize,
    selected_line_indices: &[usize],
    reverse: bool,
) -> Result<String> {
    let hunk = file
        .hunks
        .get(hunk_index)
        .ok_or_else(|| HedgehogError::InvalidOperation(format!("Hunk {hunk_index} out of range")))?;

    let mut out_lines = Vec::with_capacity(hunk.lines.len());
    let mut old_count = 0usize;
    let mut new_count = 0usize;

    for (idx, line) in hunk.lines.iter().enumerate() {
        let is_selected = selected_line_indices.contains(&idx);
        match line.kind {
            DiffLineKind::Context => {
                out_lines.push((' ', line));
                old_count += 1;
                new_count += 1;
            }
            DiffLineKind::Added => {
                if is_selected {
                    out_lines.push(('+', line));
                    new_count += 1;
                } else if reverse {
                    // Keep as context when unstaging other lines
                    out_lines.push((' ', line));
                    old_count += 1;
                    new_count += 1;
                }
            }
            DiffLineKind::Removed => {
                if is_selected {
                    out_lines.push(('-', line));
                    old_count += 1;
                } else if !reverse {
                    // Keep as context when staging other lines
                    out_lines.push((' ', line));
                    old_count += 1;
                    new_count += 1;
                }
            }
        }
    }

    let mut patch = String::new();
    let is_partial_new_file =
        reverse && old_count > 0 && file.header_lines.iter().any(|h| h == "--- /dev/null");
    let is_partial_deleted_file =
        !reverse && new_count > 0 && file.header_lines.iter().any(|h| h == "+++ /dev/null");

    for h in &file.header_lines {
        if is_partial_new_file && (h.starts_with("new file mode ") || h == "--- /dev/null") {
            if h == "--- /dev/null" {
                patch.push_str(&format!("--- a/{}\n", file.path));
            }
            continue;
        }
        if is_partial_deleted_file && (h.starts_with("deleted file mode ") || h == "+++ /dev/null") {
            if h == "+++ /dev/null" {
                patch.push_str(&format!("+++ b/{}\n", file.path));
            }
            continue;
        }
        patch.push_str(h);
        patch.push('\n');
    }
    let old_start = if old_count > 0 && hunk.old_start == 0 {
        1
    } else {
        hunk.old_start
    };
    let new_start = if new_count > 0 && hunk.new_start == 0 {
        1
    } else {
        hunk.new_start
    };
    patch.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        old_start, old_count, new_start, new_count
    ));
    let last_old_idx = out_lines.iter().rposition(|(p, _)| *p == ' ' || *p == '-');
    let last_new_idx = out_lines.iter().rposition(|(p, _)| *p == ' ' || *p == '+');
    for (pos, (prefix, line)) in out_lines.into_iter().enumerate() {
        patch.push(prefix);
        patch.push_str(&line.content);
        patch.push('\n');
        // Emit `\ No newline at end of file` only if this line is actually the final line of its side.
        let can_emit_no_nl = match prefix {
            ' ' => last_old_idx == Some(pos) && last_new_idx == Some(pos),
            '-' => last_old_idx == Some(pos),
            '+' => last_new_idx == Some(pos),
            _ => false,
        };
        if line.no_newline && can_emit_no_nl {
            patch.push_str("\\ No newline at end of file\n");
        }
    }

    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 fn a() {}
-fn old() {}
+fn new1() {}
+fn new2() {}
 fn b() {}
";

    #[test]
    fn parses_hunks_and_builds_line_patch() {
        let diffs = parse_unified_diff(SAMPLE);
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].additions, 2);
        assert_eq!(diffs[0].deletions, 1);

        let patch = build_line_patch(&diffs[0], 0, &[2], false).unwrap();
        assert!(patch.contains("+fn new1() {}"));
        assert!(!patch.contains("+fn new2() {}"));
        assert!(patch.contains(" fn old() {}"));
    }
}
