use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

/// Bounded scrollback buffer per terminal session to keep memory usage strictly low.
const MAX_SCROLLBACK_LINES: usize = 2000;
/// Cap single line length so carriage-return progress output or huge single-line dumps cannot OOM.
const MAX_LINE_BYTES: usize = 8192;

pub struct TerminalSession {
    pub id: String,
    pub title: String,
    pub cwd: PathBuf,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    child: Arc<Mutex<Option<Box<dyn Child + Send + Sync>>>>,
    buffer: Arc<Mutex<TerminalBuffer>>,
    version: Arc<AtomicU64>,
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        // Kill and reap the child process on a short background thread so closing a terminal
        // or repo tab never leaks OS shells, PTY pairs, or `<defunct>` zombies and never blocks UI.
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = thread::Builder::new().name("pty-reaper".into()).spawn(move || {
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}

#[derive(Default)]
enum AnsiState {
    #[default]
    Normal,
    Esc,
    Csi,
    Osc,
    OscEsc,
    Charset,
    StringSeq,
    StringEsc,
}

struct TerminalBuffer {
    lines: VecDeque<String>,
    current_line: String,
    pending_cr: bool,
    pending_utf8: Vec<u8>,
    ansi: AnsiState,
}

impl TerminalBuffer {
    fn new() -> Self {
        Self {
            lines: VecDeque::with_capacity(256),
            current_line: String::new(),
            pending_cr: false,
            pending_utf8: Vec::new(),
            ansi: AnsiState::Normal,
        }
    }

    fn push_raw_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut combined;
        let slice = if self.pending_utf8.is_empty() {
            bytes
        } else {
            combined = std::mem::take(&mut self.pending_utf8);
            combined.extend_from_slice(bytes);
            combined.as_slice()
        };

        let mut offset = 0;
        while offset < slice.len() {
            match std::str::from_utf8(&slice[offset..]) {
                Ok(valid) => {
                    self.feed_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0 {
                        let valid = &slice[offset..offset + valid_len];
                        if let Ok(s) = std::str::from_utf8(valid) {
                            self.feed_str(s);
                        }
                        offset += valid_len;
                    }
                    if let Some(err_len) = err.error_len() {
                        self.push_plain_char('\u{FFFD}');
                        offset += err_len;
                    } else {
                        // Incomplete multi-byte UTF-8 codepoint at end of chunk: carry over to next read.
                        self.pending_utf8.extend_from_slice(&slice[offset..]);
                        break;
                    }
                }
            }
        }
    }

    fn feed_str(&mut self, s: &str) {
        for ch in s.chars() {
            match self.ansi {
                AnsiState::Normal => {
                    if ch == '\x1b' {
                        self.ansi = AnsiState::Esc;
                    } else {
                        self.push_plain_char(ch);
                    }
                }
                AnsiState::Esc => match ch {
                    '[' => self.ansi = AnsiState::Csi,
                    ']' => self.ansi = AnsiState::Osc,
                    '(' | ')' | '*' | '+' => self.ansi = AnsiState::Charset,
                    'P' | '_' | '^' => self.ansi = AnsiState::StringSeq,
                    _ => self.ansi = AnsiState::Normal,
                },
                AnsiState::Csi => {
                    if ('@'..='~').contains(&ch) {
                        self.ansi = AnsiState::Normal;
                    }
                }
                AnsiState::Osc => {
                    if ch == '\x07' {
                        self.ansi = AnsiState::Normal;
                    } else if ch == '\x1b' {
                        self.ansi = AnsiState::OscEsc;
                    }
                }
                AnsiState::OscEsc => {
                    if ch == '\\' {
                        self.ansi = AnsiState::Normal;
                    } else if ch != '\x1b' {
                        self.ansi = AnsiState::Osc;
                    }
                }
                AnsiState::Charset => {
                    self.ansi = AnsiState::Normal;
                }
                AnsiState::StringSeq => {
                    if ch == '\x1b' {
                        self.ansi = AnsiState::StringEsc;
                    }
                }
                AnsiState::StringEsc => {
                    if ch == '\\' {
                        self.ansi = AnsiState::Normal;
                    } else if ch != '\x1b' {
                        self.ansi = AnsiState::StringSeq;
                    }
                }
            }
        }
    }

    fn push_plain_char(&mut self, ch: char) {
        match ch {
            '\r' => {
                self.pending_cr = true;
            }
            '\n' => {
                self.pending_cr = false;
                let completed = std::mem::take(&mut self.current_line);
                if self.lines.len() >= MAX_SCROLLBACK_LINES {
                    self.lines.pop_front();
                }
                self.lines.push_back(completed);
            }
            '\u{0008}' => {
                self.pending_cr = false;
                self.current_line.pop();
            }
            c if c.is_control() && c != '\t' => {}
            c => {
                if self.pending_cr {
                    // Bare `\r` followed by new text overwrites the current progress line cleanly.
                    self.current_line.clear();
                    self.pending_cr = false;
                }
                if self.current_line.len() + c.len_utf8() <= MAX_LINE_BYTES {
                    self.current_line.push(c);
                }
            }
        }
    }

    fn snapshot(&self) -> Vec<String> {
        let mut out: Vec<String> = self.lines.iter().cloned().collect();
        if !self.current_line.is_empty() {
            out.push(self.current_line.clone());
        }
        out
    }

    fn clear(&mut self) {
        self.lines.clear();
        self.current_line.clear();
        self.pending_cr = false;
    }
}

impl TerminalSession {
    pub fn spawn(id: impl Into<String>, title: impl Into<String>, cwd: PathBuf) -> anyhow::Result<Self> {
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(PtySize {
            rows: 24,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        let mut cmd = default_shell_command();
        cmd.cwd(&cwd);

        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        let buffer = Arc::new(Mutex::new(TerminalBuffer::new()));
        let bg_buf = Arc::clone(&buffer);
        let version = Arc::new(AtomicU64::new(1));
        let bg_ver = Arc::clone(&version);

        thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = bg_buf.lock() {
                            guard.push_raw_bytes(&chunk[..n]);
                        }
                        bg_ver.fetch_add(1, Ordering::Release);
                    }
                }
            }
        });

        Ok(Self {
            id: id.into(),
            title: title.into(),
            cwd,
            writer: Arc::new(Mutex::new(writer)),
            master: Arc::new(Mutex::new(pair.master)),
            child: Arc::new(Mutex::new(Some(child))),
            buffer,
            version,
        })
    }

    pub fn output_version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn send_command(&self, command: &str) -> anyhow::Result<()> {
        let mut w = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("PTY lock poisoned"))?;
        #[cfg(target_os = "windows")]
        write!(w, "{command}\r\n")?;
        #[cfg(not(target_os = "windows"))]
        writeln!(w, "{command}")?;
        w.flush()?;
        Ok(())
    }

    pub fn write_raw(&self, input: &str) -> anyhow::Result<()> {
        let mut w = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("PTY lock poisoned"))?;
        w.write_all(input.as_bytes())?;
        w.flush()?;
        Ok(())
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        if let Ok(m) = self.master.lock() {
            let _ = m.resize(PtySize {
                rows: rows.max(4),
                cols: cols.max(20),
                pixel_width: 0,
                pixel_height: 0,
            });
        }
    }

    pub fn lines(&self) -> Vec<String> {
        self.buffer.lock().map(|b| b.snapshot()).unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut b) = self.buffer.lock() {
            b.clear();
            self.version.fetch_add(1, Ordering::Release);
        }
    }
}

fn default_shell_command() -> CommandBuilder {
    #[cfg(target_os = "windows")]
    {
        let mut cmd = CommandBuilder::new("powershell.exe");
        cmd.arg("-NoLogo");
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/bash".into());
        CommandBuilder::new(shell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_multibyte_utf8_across_chunk_boundaries() {
        let mut buf = TerminalBuffer::new();
        let text = "안녕하세요 GitHedgehog 🦔\n";
        let bytes = text.as_bytes();
        // Split right through the middle of a 3-byte Korean UTF-8 character and 4-byte emoji
        buf.push_raw_bytes(&bytes[..4]);
        buf.push_raw_bytes(&bytes[4..bytes.len() - 3]);
        buf.push_raw_bytes(&bytes[bytes.len() - 3..]);
        assert_eq!(buf.snapshot(), vec!["안녕하세요 GitHedgehog 🦔"]);
    }

    #[test]
    fn strips_split_ansi_sequences_across_chunks() {
        let mut buf = TerminalBuffer::new();
        buf.push_raw_bytes(b"\x1b[32");
        buf.push_raw_bytes(b"mgreen\x1b[0m \x1b]0;Window");
        buf.push_raw_bytes(b" Title\x07\x1b(Bok\n");
        assert_eq!(buf.snapshot(), vec!["green ok"]);
    }

    #[test]
    fn handles_carriage_return_overwrite_and_bounds_line_length() {
        let mut buf = TerminalBuffer::new();
        buf.push_raw_bytes(b"Receiving objects: 10%\rReceiving objects: 100%\r\n");
        assert_eq!(buf.snapshot(), vec!["Receiving objects: 100%"]);

        let huge = vec![b'x'; MAX_LINE_BYTES + 4096];
        buf.push_raw_bytes(&huge);
        assert_eq!(buf.current_line.len(), MAX_LINE_BYTES);
    }
}
