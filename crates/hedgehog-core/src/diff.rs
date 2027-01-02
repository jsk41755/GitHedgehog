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
            if let Some(p) = parse_file_header_path(line, "+++ ", "b/") {
                file.path = p;
                if file.old_path.as_deref() == Some(file.path.as_str()) {
                    file.old_path = None;
                }
            } else if let Some(p) = parse_file_header_path(line, "--- ", "a/")
                && p != file.path
            {
                file.old_path = Some(p);
            } else if let Some(p) = line
                .strip_prefix("rename from ")
                .or_else(|| line.strip_prefix("copy from "))
            {
                file.old_path = Some(unescape_git_c_quoted(p.trim_end_matches('\r')));
            } else if let Some(p) = line
                .strip_prefix("rename to ")
                .or_else(|| line.strip_prefix("copy to "))
            {
                file.path = unescape_git_c_quoted(p.trim_end_matches('\r'));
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

/// Extracts all target file paths touched by a raw unified/git patch (such as
/// `rebase-apply/0001..NNNN`), including binary files, empty new files (`diff --git`
/// without `+++`), C-quoted non-ASCII/space paths, renames/copies, and patches produced
/// under custom `diff.noprefix` / `diff.srcPrefix` / `diff.dstPrefix` settings.
pub(crate) fn extract_patch_target_paths(raw: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push_path = |p: String| {
        if !p.is_empty() && p != "/dev/null" && seen.insert(p.clone()) {
            paths.push(p);
        }
    };

    let mut current_old_from_diff: Option<String> = None;
    let mut current_new_from_diff: Option<String> = None;
    let mut current_is_deleted = false;
    let mut current_saw_plus_or_dest = false;

    let flush_pending = |old_p: &mut Option<String>,
                         new_p: &mut Option<String>,
                         is_del: &mut bool,
                         saw_dest: &mut bool,
                         push: &mut dyn FnMut(String)| {
        if !*is_del && !*saw_dest {
            if let Some(p) = new_p.take() {
                push(p);
            } else if let Some(p) = old_p.take() {
                push(p);
            }
        }
        *old_p = None;
        *new_p = None;
        *is_del = false;
        *saw_dest = false;
    };

    for line in raw.split_terminator('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with("diff --git ") {
            flush_pending(
                &mut current_old_from_diff,
                &mut current_new_from_diff,
                &mut current_is_deleted,
                &mut current_saw_plus_or_dest,
                &mut push_path,
            );
            let (old_p, new_p) = parse_diff_git_header(line);
            current_old_from_diff = (!old_p.is_empty()).then_some(old_p);
            current_new_from_diff = (!new_p.is_empty()).then_some(new_p);
            continue;
        }
        if line.starts_with("deleted file mode ") {
            current_is_deleted = true;
            continue;
        }
        if let Some(p) = line
            .strip_prefix("rename to ")
            .or_else(|| line.strip_prefix("copy to "))
        {
            current_saw_plus_or_dest = true;
            push_path(unescape_git_c_quoted(p));
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            let trimmed = rest.trim_end_matches('\t');
            if trimmed == "/dev/null" {
                current_is_deleted = true;
                current_saw_plus_or_dest = true;
                continue;
            }
            current_saw_plus_or_dest = true;
            let unescaped = unescape_git_c_quoted(trimmed);
            if let Some(stripped) = unescaped.strip_prefix("b/") {
                push_path(stripped.to_string());
            } else {
                // Handle custom `diff.dstPrefix` / `diff.mnemonicPrefix` / `diff.noprefix`:
                // include both the raw path (noprefix) and the path after stripping the first
                // prefix component (`p1`) so neither variant can slip past the guard.
                push_path(unescaped.clone());
                if let Some((_, after_slash)) = unescaped.split_once('/')
                    && !after_slash.is_empty()
                {
                    push_path(after_slash.to_string());
                }
            }
        }
    }

    flush_pending(
        &mut current_old_from_diff,
        &mut current_new_from_diff,
        &mut current_is_deleted,
        &mut current_saw_plus_or_dest,
        &mut push_path,
    );
    paths
}

fn unescape_git_c_quoted(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return s.to_string();
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] == b'\\' && i + 1 < inner.len() {
            let next = inner[i + 1];
            match next {
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                }
                b'"' => {
                    out.push(b'"');
                    i += 2;
                }
                b't' => {
                    out.push(b'\t');
                    i += 2;
                }
                b'n' => {
                    out.push(b'\n');
                    i += 2;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 2;
                }
                b'a' => {
                    out.push(0x07);
                    i += 2;
                }
                b'b' => {
                    out.push(0x08);
                    i += 2;
                }
                b'f' => {
                    out.push(0x0c);
                    i += 2;
                }
                b'v' => {
                    out.push(0x0b);
                    i += 2;
                }
                b'0'..=b'7' if i + 3 < inner.len() => {
                    let b1 = inner[i + 1] - b'0';
                    let b2 = inner[i + 2].wrapping_sub(b'0');
                    let b3 = inner[i + 3].wrapping_sub(b'0');
                    if b2 < 8 && b3 < 8 {
                        let val = (b1 as u16) * 64 + (b2 as u16) * 8 + (b3 as u16);
                        out.push((val & 0xff) as u8);
                        i += 4;
                    } else {
                        out.push(next);
                        i += 2;
                    }
                }
                _ => {
                    out.push(next);
                    i += 2;
                }
            }
        } else {
            out.push(inner[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_file_header_path(line: &str, marker: &str, prefix: &str) -> Option<String> {
    let rest = line.strip_prefix(marker)?.trim_end_matches('\r');
    let without_tab = rest.trim_end_matches('\t');
    let unescaped = unescape_git_c_quoted(without_tab);
    unescaped.strip_prefix(prefix).map(str::to_owned)
}

fn split_quoted_header_token(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    if bytes.first().copied() != Some(b'"') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some((&s[..=i], &s[i + 1..]));
        }
        i += 1;
    }
    None
}

fn parse_diff_git_header(line: &str) -> (String, String) {
    let rest = line
        .strip_prefix("diff --git ")
        .unwrap_or(line)
        .trim_end_matches('\r');
    if let Some((a_tok, after_a)) = split_quoted_header_token(rest) {
        let b_tok = after_a.trim_start();
        let a = unescape_git_c_quoted(a_tok);
        let b = unescape_git_c_quoted(b_tok);
        let a_clean = a.strip_prefix("a/").unwrap_or(&a).to_string();
        let b_clean = b.strip_prefix("b/").unwrap_or(&b).to_string();
        return (a_clean, b_clean);
    }
    if let Some(pos) = rest.rfind(" \"b/") {
        let a = rest[..pos].strip_prefix("a/").unwrap_or(&rest[..pos]);
        let b = unescape_git_c_quoted(&rest[pos + 1..]);
        let b_clean = b.strip_prefix("b/").unwrap_or(&b).to_string();
        return (a.to_string(), b_clean);
    }
    // Exact identical-path check (`a/<X> b/<X>`) handles unquoted filenames containing `" b/"`
    // (e.g. `notes b/secret.env`) without splitting at the wrong `" b/"` occurrence.
    if let Some(after_a) = rest.strip_prefix("a/")
        && after_a.len() >= 3
        && (after_a.len() - 3).is_multiple_of(2)
    {
        let half = (after_a.len() - 3) / 2;
        if after_a.is_char_boundary(half)
            && after_a.as_bytes()[half..half + 3] == *b" b/"
            && after_a[..half] == after_a[half + 3..]
        {
            let p = after_a[..half].to_string();
            return (p.clone(), p);
        }
    }
    if let Some(pos) = rest.rfind(" b/") {
        let a = rest[..pos].strip_prefix("a/").unwrap_or(&rest[..pos]);
        let b = &rest[pos + 3..];
        (a.to_string(), b.to_string())
    } else {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        let a_raw = parts.first().copied().unwrap_or("");
        let a = a_raw.strip_prefix("a/").unwrap_or(a_raw);
        let b_raw = parts.get(1).copied().unwrap_or(a);
        let b = b_raw.strip_prefix("b/").unwrap_or(b_raw);
        (a.to_string(), b.to_string())
    }
}

fn swap_diff_header_prefix(
    line: &str,
    from_marker: &str,
    from_prefix: &str,
    to_marker: &str,
    to_prefix: &str,
) -> Option<String> {
    let rest = line.strip_prefix(from_marker)?;
    if let Some(quoted_rest) = rest.strip_prefix('"') {
        let inner = quoted_rest.strip_prefix(from_prefix)?;
        Some(format!("{to_marker}\"{to_prefix}{inner}"))
    } else {
        let inner = rest.strip_prefix(from_prefix)?;
        Some(format!("{to_marker}{to_prefix}{inner}"))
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

fn rename_target_headers(file: &FileDiff) -> (String, String, String) {
    let plus_line = file
        .header_lines
        .iter()
        .find(|h| h.starts_with("+++ "))
        .cloned()
        .unwrap_or_else(|| format!("+++ b/{}", file.path));
    let minus_line = swap_diff_header_prefix(&plus_line, "+++ ", "b/", "--- ", "a/")
        .unwrap_or_else(|| format!("--- a/{}", file.path));
    let a_tok = minus_line
        .strip_prefix("--- ")
        .unwrap_or("")
        .trim_end_matches('\t');
    let b_tok = plus_line
        .strip_prefix("+++ ")
        .unwrap_or("")
        .trim_end_matches('\t');
    (format!("diff --git {a_tok} {b_tok}"), minus_line, plus_line)
}

fn build_hunk_patch_inner(file: &FileDiff, hunk_index: usize, target_only_rename: bool) -> Result<String> {
    let hunk = file
        .hunks
        .get(hunk_index)
        .ok_or_else(|| HedgehogError::InvalidOperation(format!("Hunk {hunk_index} out of range")))?;

    let mut patch = String::new();
    if target_only_rename && file.old_path.is_some() {
        let (diff_hdr, minus_hdr, plus_hdr) = rename_target_headers(file);
        patch.push_str(&diff_hdr);
        patch.push('\n');
        patch.push_str(&minus_hdr);
        patch.push('\n');
        patch.push_str(&plus_hdr);
        patch.push('\n');
    } else {
        let omit_mode_change = file.hunks.len() > 1;
        for h in &file.header_lines {
            if omit_mode_change && (h.starts_with("old mode ") || h.starts_with("new mode ")) {
                continue;
            }
            patch.push_str(h);
            patch.push('\n');
        }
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

/// Builds a valid unified diff patch containing ONLY the specified hunk,
/// suitable for `git apply --cached` (staging) or `git apply -R` (discarding).
pub fn build_hunk_patch(file: &FileDiff, hunk_index: usize) -> Result<String> {
    build_hunk_patch_inner(file, hunk_index, false)
}

/// Builds a single-hunk patch suitable for `git apply --cached -R` (unstaging).
/// For staged renames (`old_path -> path`), rewrites headers to target `path` in-place
/// so unstaging a hunk reverts only the content edit without deleting `path` or leaving
/// an orphan deletion of `old_path` staged in the index.
pub fn build_hunk_patch_for_unstage(file: &FileDiff, hunk_index: usize) -> Result<String> {
    build_hunk_patch_inner(file, hunk_index, true)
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

    let selected_set: std::collections::HashSet<usize> = selected_line_indices.iter().copied().collect();
    let mut out_lines = Vec::with_capacity(hunk.lines.len());
    let mut old_count = 0usize;
    let mut new_count = 0usize;
    let mut has_changes = false;

    for (idx, line) in hunk.lines.iter().enumerate() {
        let is_selected = selected_set.contains(&idx);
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
                    has_changes = true;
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
                    has_changes = true;
                } else if !reverse {
                    // Keep as context when staging other lines
                    out_lines.push((' ', line));
                    old_count += 1;
                    new_count += 1;
                }
            }
        }
    }
    if !has_changes {
        return Err(HedgehogError::InvalidOperation(
            "No changed lines selected for partial patch.".into(),
        ));
    }

    let mut patch = String::new();
    let is_partial_new_file =
        reverse && old_count > 0 && file.header_lines.iter().any(|h| h == "--- /dev/null");
    let is_partial_deleted_file =
        !reverse && new_count > 0 && file.header_lines.iter().any(|h| h == "+++ /dev/null");
    let derived_old_header = is_partial_new_file.then(|| {
        file.header_lines
            .iter()
            .find_map(|h| swap_diff_header_prefix(h, "+++ ", "b/", "--- ", "a/"))
            .unwrap_or_else(|| format!("--- a/{}", file.path))
    });
    let derived_new_header = is_partial_deleted_file.then(|| {
        file.header_lines
            .iter()
            .find_map(|h| swap_diff_header_prefix(h, "--- ", "a/", "+++ ", "b/"))
            .unwrap_or_else(|| format!("+++ b/{}", file.path))
    });

    if reverse && file.old_path.is_some() {
        let (diff_hdr, minus_hdr, plus_hdr) = rename_target_headers(file);
        patch.push_str(&diff_hdr);
        patch.push('\n');
        patch.push_str(&minus_hdr);
        patch.push('\n');
        patch.push_str(&plus_hdr);
        patch.push('\n');
    } else {
        for h in &file.header_lines {
            if h.starts_with("old mode ") || h.starts_with("new mode ") {
                continue;
            }
            if is_partial_new_file && (h.starts_with("new file mode ") || h == "--- /dev/null") {
                if h == "--- /dev/null"
                    && let Some(ref hdr) = derived_old_header
                {
                    patch.push_str(hdr);
                    patch.push('\n');
                }
                continue;
            }
            if is_partial_deleted_file && (h.starts_with("deleted file mode ") || h == "+++ /dev/null") {
                if h == "+++ /dev/null"
                    && let Some(ref hdr) = derived_new_header
                {
                    patch.push_str(hdr);
                    patch.push('\n');
                }
                continue;
            }
            patch.push_str(h);
            patch.push('\n');
        }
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
        // When a converted context line ends without a trailing newline on ONLY ONE side
        // (e.g., staging a `+` line appended after a no-newline file's last line),
        // emitting it as `' '` breaks `git apply` because context implies matching EOF newlines.
        // Emit `-` + `+` with the marker on whichever side actually terminates at `pos`.
        if prefix == ' ' && line.no_newline {
            let ends_old = last_old_idx == Some(pos);
            let ends_new = last_new_idx == Some(pos);
            if ends_old != ends_new {
                patch.push('-');
                patch.push_str(&line.content);
                patch.push('\n');
                if ends_old {
                    patch.push_str("\\ No newline at end of file\n");
                }
                patch.push('+');
                patch.push_str(&line.content);
                patch.push('\n');
                if ends_new {
                    patch.push_str("\\ No newline at end of file\n");
                }
                continue;
            }
        }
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

    #[test]
    fn parses_c_quoted_paths_and_splits_no_newline_context() {
        let quoted = "\
diff --git \"a/\\355\\225\\234\\352\\270\\200.txt\" \"b/\\355\\225\\234\\352\\270\\200.txt\"
--- \"a/\\355\\225\\234\\352\\270\\200.txt\"
+++ \"b/\\355\\225\\234\\352\\270\\200.txt\"
@@ -1 +1,2 @@
-old
\\ No newline at end of file
+old
+added
";
        let diffs = parse_unified_diff(quoted);
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].path, "한글.txt");
        // Stage only `+added` (index 2) while `-old` had no trailing newline.
        let patch = build_line_patch(&diffs[0], 0, &[2], false).unwrap();
        assert!(patch.contains("-old\n\\ No newline at end of file\n+old\n+added\n"));
    }

    #[test]
    fn parses_unquoted_paths_containing_space_b_slash() {
        let diff_with_b_slash = "\
diff --git a/notes b/secret.env b/notes b/secret.env
deleted file mode 100644
--- a/notes b/secret.env
+++ /dev/null
@@ -1 +0,0 @@
-top-secret
";
        let diffs = parse_unified_diff(diff_with_b_slash);
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].path, "notes b/secret.env");
        assert_eq!(diffs[0].old_path, None);

        let empty_new = "\
diff --git a/notes b/empty.env b/notes b/empty.env
new file mode 100644
";
        let paths = extract_patch_target_paths(empty_new);
        assert_eq!(paths, vec!["notes b/empty.env".to_string()]);
    }
}
