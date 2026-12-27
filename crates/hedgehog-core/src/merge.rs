use crate::error::{HedgehogError, Result};
use crate::git_exec::checked_working_file_path;
use crate::models::{ConflictChoice, ConflictFile, ConflictHunk, ConflictSegment};
use std::fs;
use std::io::Write;
use std::path::Path;

/// Keep a malformed file intact for preview. Only complete, well-ordered hunks can be saved.
pub fn parse_conflict_file(path: &str, content: &str) -> ConflictFile {
    ConflictFile {
        path: path.to_string(),
        segments: parse_segments(content).unwrap_or_else(|| {
            vec![ConflictSegment::Clean(
                content.lines().map(str::to_owned).collect(),
            )]
        }),
        original: content.into(),
    }
}

fn opening_marker_label(line: &str) -> Option<(usize, &str)> {
    let len = line.bytes().take_while(|&b| b == b'<').count();
    if len < 7 {
        return None;
    }
    let suffix = &line[len..];
    (suffix.is_empty() || suffix.starts_with([' ', '\t'])).then(|| (len, suffix.trim()))
}

fn marker_label_exact(line: &str, ch: u8, len: usize) -> Option<&str> {
    let actual = line.bytes().take_while(|&b| b == ch).count();
    if actual != len {
        return None;
    }
    let suffix = &line[len..];
    (suffix.is_empty() || suffix.starts_with([' ', '\t'])).then(|| suffix.trim())
}

fn is_any_outer_marker(line: &str) -> bool {
    for ch in *b"<|>" {
        let len = line.bytes().take_while(|&b| b == ch).count();
        if len >= 7 {
            let suffix = &line[len..];
            if suffix.is_empty() || suffix.starts_with([' ', '\t']) {
                return true;
            }
        }
    }
    false
}

fn is_any_inner_marker(line: &str, len: usize) -> bool {
    (line.len() == len && line.bytes().all(|b| b == b'=')) || is_any_outer_marker(line)
}

fn parse_segments(content: &str) -> Option<Vec<ConflictSegment>> {
    let mut segments = Vec::new();
    let mut clean_buf: Vec<String> = Vec::new();
    let mut lines = content.lines();
    let mut conflict_id = 0usize;

    while let Some(line) = lines.next() {
        if let Some((marker_len, curr_label)) = opening_marker_label(line) {
            if !clean_buf.is_empty() {
                segments.push(ConflictSegment::Clean(std::mem::take(&mut clean_buf)));
            }
            let mut current_lines = Vec::new();
            let mut base_lines: Option<Vec<String>> = None;
            let mut incoming_lines = Vec::new();
            let mut incoming = false;
            let incoming_label = loop {
                let cline = lines.next()?;
                if !incoming && base_lines.is_none() && marker_label_exact(cline, b'|', marker_len).is_some()
                {
                    base_lines = Some(Vec::new());
                } else if !incoming && cline.len() == marker_len && cline.bytes().all(|b| b == b'=') {
                    incoming = true;
                } else if incoming && let Some(label) = marker_label_exact(cline, b'>', marker_len) {
                    break label.to_string();
                } else if is_any_inner_marker(cline, marker_len) {
                    return None;
                } else if incoming {
                    incoming_lines.push(cline.to_string());
                } else if let Some(b) = base_lines.as_mut() {
                    b.push(cline.to_string());
                } else {
                    current_lines.push(cline.to_string());
                }
            };

            segments.push(ConflictSegment::Conflict(ConflictHunk {
                id: conflict_id,
                current_label: curr_label.to_string(),
                incoming_label,
                current_lines,
                base_lines,
                incoming_lines,
                choice: ConflictChoice::Unresolved,
                custom_text: None,
            }));
            conflict_id += 1;
        } else if is_any_outer_marker(line) {
            return None;
        } else {
            clean_buf.push(line.to_string());
        }
    }

    if !clean_buf.is_empty() {
        segments.push(ConflictSegment::Clean(clean_buf));
    }
    Some(segments)
}

pub fn load_conflict_file(repo_root: &Path, rel_path: &str) -> Result<ConflictFile> {
    let full = checked_working_file_path(repo_root, rel_path)?;
    let bytes = crate::git_exec::read_preview(fs::File::open(&full)?)?;
    let content = String::from_utf8(bytes).map_err(|_| {
        HedgehogError::Conflict("Conflict file is not valid UTF-8. Resolve it manually.".into())
    })?;
    let file = parse_conflict_file(rel_path, &content);
    if content.contains('\0') || file.total_conflicts() == 0 {
        return Err(HedgehogError::Conflict(
            "Expected a text file with complete conflict markers. Resolve this file manually.".into(),
        ));
    }
    Ok(file)
}

/// Borrow an exact range of source lines, including their original, possibly mixed endings.
fn take_lines<'a>(source: &mut &'a str, count: usize) -> &'a str {
    let len = source.split_inclusive('\n').take(count).map(str::len).sum();
    let (lines, rest) = source.split_at(len);
    *source = rest;
    lines
}

impl ConflictFile {
    pub fn unresolved_count(&self) -> usize {
        self.segments
            .iter()
            .filter(|s| {
                matches!(s, ConflictSegment::Conflict(h)
                    if h.choice == ConflictChoice::Unresolved ||
                       (h.choice == ConflictChoice::Custom && h.custom_text.is_none()))
            })
            .count()
    }

    pub fn total_conflicts(&self) -> usize {
        self.segments
            .iter()
            .filter(|s| matches!(s, ConflictSegment::Conflict(_)))
            .count()
    }

    pub fn set_choice(&mut self, hunk_id: usize, choice: ConflictChoice, custom: Option<String>) {
        for seg in &mut self.segments {
            if let ConflictSegment::Conflict(h) = seg
                && h.id == hunk_id
            {
                h.choice = choice;
                h.custom_text = custom;
                break;
            }
        }
    }

    /// Use the source ranges for output, keeping the UI's displayed lines free of CR/LF.
    pub fn render_output(&self) -> String {
        if self.original.is_empty() && !self.segments.is_empty() {
            let mut fallback = String::new();
            for seg in &self.segments {
                match seg {
                    ConflictSegment::Clean(lines) => {
                        for l in lines {
                            fallback.push_str(l);
                            fallback.push('\n');
                        }
                    }
                    ConflictSegment::Conflict(h) => {
                        let chosen: Vec<&str> = match h.choice {
                            ConflictChoice::Current => h.current_lines.iter().map(String::as_str).collect(),
                            ConflictChoice::Incoming => h.incoming_lines.iter().map(String::as_str).collect(),
                            ConflictChoice::BothCurrentFirst => h
                                .current_lines
                                .iter()
                                .chain(h.incoming_lines.iter())
                                .map(String::as_str)
                                .collect(),
                            ConflictChoice::BothIncomingFirst => h
                                .incoming_lines
                                .iter()
                                .chain(h.current_lines.iter())
                                .map(String::as_str)
                                .collect(),
                            ConflictChoice::Custom => {
                                h.custom_text.as_deref().unwrap_or_default().lines().collect()
                            }
                            ConflictChoice::Unresolved => Vec::new(),
                        };
                        for l in chosen {
                            fallback.push_str(l);
                            fallback.push('\n');
                        }
                    }
                }
            }
            return fallback;
        }
        let mut out = String::with_capacity(self.original.len());
        let mut source = self.original.as_ref();
        for seg in &self.segments {
            match seg {
                ConflictSegment::Clean(lines) => out.push_str(take_lines(&mut source, lines.len())),
                ConflictSegment::Conflict(h) => {
                    let start = source;
                    let opening = take_lines(&mut source, 1);
                    let ours = take_lines(&mut source, h.current_lines.len());
                    if let Some(base) = &h.base_lines {
                        take_lines(&mut source, 1 + base.len());
                    }
                    take_lines(&mut source, 1); // Separator
                    let theirs = take_lines(&mut source, h.incoming_lines.len());
                    let closing = take_lines(&mut source, 1);
                    let output_start = out.len();
                    match h.choice {
                        ConflictChoice::Unresolved => out.push_str(&start[..start.len() - source.len()]),
                        ConflictChoice::Current => out.push_str(ours),
                        ConflictChoice::Incoming => out.push_str(theirs),
                        ConflictChoice::BothCurrentFirst => {
                            out.push_str(ours);
                            out.push_str(theirs);
                        }
                        ConflictChoice::BothIncomingFirst => {
                            out.push_str(theirs);
                            out.push_str(ours);
                        }
                        ConflictChoice::Custom => {
                            let eol = if opening.ends_with("\r\n") { "\r\n" } else { "\n" };
                            for line in h.custom_text.as_deref().unwrap_or_default().lines() {
                                out.push_str(line);
                                out.push_str(eol);
                            }
                        }
                    }
                    if !closing.ends_with('\n') && out.len() > output_start && out.ends_with('\n') {
                        out.truncate(out.len() - if out.ends_with("\r\n") { 2 } else { 1 });
                    }
                }
            }
        }
        out
    }

    pub fn save_to_disk(&self, repo_root: &Path) -> Result<()> {
        if self.total_conflicts() == 0
            || self.unresolved_count() != 0
            || self.original.is_empty()
            || self.original.contains('\0')
        {
            return Err(HedgehogError::Conflict(
                "Resolve all valid text conflicts before saving.".into(),
            ));
        }

        let full = checked_working_file_path(repo_root, &self.path)?;
        let permissions = full.metadata()?.permissions();
        if permissions.readonly() {
            return Err(HedgehogError::Conflict("The file is read-only.".into()));
        }
        let output = self.render_output();
        let temp = full.with_file_name(format!(".hedgehog-merge-{}.tmp", uuid::Uuid::new_v4()));
        let mut file = fs::File::create_new(&temp)?;
        let result = (|| {
            file.set_permissions(permissions)?;
            file.write_all(output.as_bytes())?;
            file.sync_all()?;
            drop(file);
            let path = checked_working_file_path(repo_root, &self.path)?;
            if fs::read(&path)? != self.original.as_bytes() {
                return Err(HedgehogError::Conflict(
                    "This file changed on disk. Reopen the conflict before saving.".into(),
                ));
            }
            fs::rename(&temp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_resolves_3way_conflict() {
        let sample = "line1\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feature\nline2\n";
        let mut cf = parse_conflict_file("demo.txt", sample);
        assert_eq!(cf.total_conflicts(), 1);
        assert_eq!(cf.unresolved_count(), 1);
        cf.set_choice(0, ConflictChoice::BothCurrentFirst, None);
        assert_eq!(cf.unresolved_count(), 0);
        assert_eq!(cf.render_output(), "line1\nours\ntheirs\nline2\n");
    }

    #[test]
    fn supports_custom_conflict_marker_lengths() {
        let sample =
            "top\n<<<<<<<<< HEAD\nours\n||||||||| base\nbase\n=========\ntheirs\n>>>>>>>>> feat\nend\n";
        let mut cf = parse_conflict_file("doc.md", sample);
        assert_eq!(cf.total_conflicts(), 1);
        cf.set_choice(0, ConflictChoice::Custom, Some("merged line".into()));
        assert_eq!(cf.unresolved_count(), 0);
        assert_eq!(cf.render_output(), "top\nmerged line\nend\n");
    }

    #[test]
    fn saves_mixed_endings_and_preserves_final_newline() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        let path = root.join("demo.txt");
        for eof in ["", "\r\n"] {
            let sample = format!(
                "first\n<<<<<<< HEAD\r\nours\r\n||||||| base\r\nbase\r\n=======\r\ntheirs\r\n>>>>>>> branch\r\n\r\n<<<<<<< HEAD\r\nx\r\n=======\r\ny\r\n>>>>>>> branch{eof}"
            );
            fs::write(&path, &sample).unwrap();
            let mut file = load_conflict_file(&root, "demo.txt").unwrap();
            assert_eq!(file.render_output(), sample);
            file.set_choice(0, ConflictChoice::Current, None);
            file.set_choice(1, ConflictChoice::Incoming, None);
            file.save_to_disk(&root).unwrap();
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                format!("first\nours\r\n\r\ny{eof}")
            );
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn rejects_unresolved_stale_or_malformed_files_without_losing_data() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        let path = root.join("demo.txt");
        let sample = "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> branch\n";
        fs::write(&path, sample).unwrap();
        let mut file = load_conflict_file(&root, "demo.txt").unwrap();
        assert!(file.save_to_disk(&root).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), sample);
        file.set_choice(0, ConflictChoice::Incoming, None);
        fs::write(&path, "external edit").unwrap();
        assert!(file.save_to_disk(&root).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "external edit");

        for text in [
            "already resolved",
            "<<<<<<< HEAD\nours\n=======\ntheirs\n",
            "<<<<<<< HEAD\nours\n>>>>>>> branch\n",
            "<<<<<<< HEAD\nours\n=======\n=======\n>>>>>>> branch\n",
            "<<<<<<< HEAD\n<<<<<<< other\n=======\n>>>>>>> branch\n",
            "<<<<<<< HEAD\na\0b\n=======\ntheirs\n>>>>>>> branch\n",
        ] {
            fs::write(&path, text).unwrap();
            assert!(load_conflict_file(&root, "demo.txt").is_err());
            let mut invalid = parse_conflict_file("demo.txt", text);
            invalid.set_choice(0, ConflictChoice::Current, None);
            assert!(invalid.save_to_disk(&root).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
