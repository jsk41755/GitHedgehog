use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

/// Bounded scrollback buffer per terminal session to keep memory usage strictly low.
const MAX_SCROLLBACK_LINES: usize = 2000;

pub struct TerminalSession {
    pub id: String,
    pub title: String,
    pub cwd: PathBuf,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    buffer: Arc<Mutex<TerminalBuffer>>,
}

struct TerminalBuffer {
    lines: VecDeque<String>,
    current_line: String,
}

impl TerminalBuffer {
    fn new() -> Self {
        Self {
            lines: VecDeque::with_capacity(256),
            current_line: String::new(),
        }
    }

    fn push_raw_bytes(&mut self, bytes: &[u8]) {
        let clean = strip_ansi_sequences(&String::from_utf8_lossy(bytes));
        for ch in clean.chars() {
            match ch {
                '\r' => {
                    // Carriage return overwrites current line if next char isn't '\n'
                }
                '\n' => {
                    let completed = std::mem::take(&mut self.current_line);
                    if self.lines.len() >= MAX_SCROLLBACK_LINES {
                        self.lines.pop_front();
                    }
                    self.lines.push_back(completed);
                }
                '\u{0008}' => {
                    self.current_line.pop();
                }
                c if c.is_control() && c != '\t' => {}
                c => self.current_line.push(c),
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

        let _child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        let buffer = Arc::new(Mutex::new(TerminalBuffer::new()));
        let bg_buf = Arc::clone(&buffer);

        thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = bg_buf.lock() {
                            guard.push_raw_bytes(&chunk[..n]);
                        }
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
            buffer,
        })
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
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
        CommandBuilder::new(shell)
    }
}

/// Strips ANSI CSI/OSC escape sequences so PTY output renders cleanly.
fn strip_ansi_sequences(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for nc in chars.by_ref() {
                        if ('@'..='~').contains(&nc) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(nc) = chars.next() {
                        if nc == '\x07' || (nc == '\x1b' && chars.peek() == Some(&'\\')) {
                            if nc == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}
