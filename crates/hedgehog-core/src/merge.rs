use crate::error::Result;
use crate::models::{ConflictChoice, ConflictFile, ConflictHunk, ConflictSegment};
use std::path::Path;

/// Parses a file with Git conflict markers (`<<<<<<<`, optional `|||||||`, `=======`, `>>>>>>>`)
/// into structured 3-way conflict segments for the Merge Conflict Editor.
pub fn parse_conflict_file(path: &str, content: &str) -> ConflictFile {
    let mut segments = Vec::new();
    let mut clean_buf: Vec<String> = Vec::new();
    let mut lines = content.lines().peekable();
    let mut conflict_id = 0usize;

    while let Some(line) = lines.next() {
        if let Some(curr_label) = line.strip_prefix("<<<<<<<") {
            if !clean_buf.is_empty() {
                segments.push(ConflictSegment::Clean(std::mem::take(&mut clean_buf)));
            }
            let current_label = curr_label.trim().to_string();
            let mut current_lines = Vec::new();
            let mut base_lines: Option<Vec<String>> = None;
            let mut incoming_lines = Vec::new();
            let mut incoming_label = String::new();

            enum Section {
                Current,
                Base,
                Incoming,
            }
            let mut section = Section::Current;

            for cline in lines.by_ref() {
                if cline.starts_with("|||||||") {
                    section = Section::Base;
                    base_lines = Some(Vec::new());
                } else if cline.starts_with("=======") {
                    section = Section::Incoming;
                } else if let Some(inc_label) = cline.strip_prefix(">>>>>>>") {
                    incoming_label = inc_label.trim().to_string();
                    break;
                } else {
                    match section {
                        Section::Current => current_lines.push(cline.to_string()),
                        Section::Base => {
                            if let Some(b) = base_lines.as_mut() {
                                b.push(cline.to_string());
                            }
                        }
                        Section::Incoming => incoming_lines.push(cline.to_string()),
                    }
                }
            }

            segments.push(ConflictSegment::Conflict(ConflictHunk {
                id: conflict_id,
                current_label,
                incoming_label,
                current_lines,
                base_lines,
                incoming_lines,
                choice: ConflictChoice::Unresolved,
                custom_text: None,
            }));
            conflict_id += 1;
        } else {
            clean_buf.push(line.to_string());
        }
    }

    if !clean_buf.is_empty() {
        segments.push(ConflictSegment::Clean(clean_buf));
    }

    ConflictFile {
        path: path.to_string(),
        segments,
    }
}

pub fn load_conflict_file(repo_root: &Path, rel_path: &str) -> Result<ConflictFile> {
    let full = repo_root.join(rel_path);
    let content = std::fs::read_to_string(&full)?;
    Ok(parse_conflict_file(rel_path, &content))
}

impl ConflictFile {
    pub fn unresolved_count(&self) -> usize {
        self.segments
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    ConflictSegment::Conflict(h) if h.choice == ConflictChoice::Unresolved
                )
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

    /// Renders the live output preview of the 3-way merge result.
    pub fn render_output(&self) -> String {
        let mut out = Vec::new();
        for seg in &self.segments {
            match seg {
                ConflictSegment::Clean(lines) => out.extend(lines.iter().cloned()),
                ConflictSegment::Conflict(h) => match h.choice {
                    ConflictChoice::Unresolved => {
                        out.push(format!("<<<<<<< {}", h.current_label));
                        out.extend(h.current_lines.iter().cloned());
                        out.push("=======".to_string());
                        out.extend(h.incoming_lines.iter().cloned());
                        out.push(format!(">>>>>>> {}", h.incoming_label));
                    }
                    ConflictChoice::Current => out.extend(h.current_lines.iter().cloned()),
                    ConflictChoice::Incoming => out.extend(h.incoming_lines.iter().cloned()),
                    ConflictChoice::BothCurrentFirst => {
                        out.extend(h.current_lines.iter().cloned());
                        out.extend(h.incoming_lines.iter().cloned());
                    }
                    ConflictChoice::BothIncomingFirst => {
                        out.extend(h.incoming_lines.iter().cloned());
                        out.extend(h.current_lines.iter().cloned());
                    }
                    ConflictChoice::Custom => {
                        if let Some(txt) = &h.custom_text {
                            out.extend(txt.lines().map(|l| l.to_string()));
                        }
                    }
                },
            }
        }
        let mut joined = out.join("\n");
        if !joined.is_empty() {
            joined.push('\n');
        }
        joined
    }

    pub fn save_to_disk(&self, repo_root: &Path) -> Result<()> {
        let full = repo_root.join(&self.path);
        std::fs::write(full, self.render_output())?;
        Ok(())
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
}
