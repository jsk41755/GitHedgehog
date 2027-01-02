use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

/// Bounded scrollback buffer per terminal session to keep memory usage strictly low.
const MAX_SCROLLBACK_LINES: usize = 2000;
/// Cap single line length so carriage-return progress output or huge single-line dumps cannot OOM.
const MAX_LINE_BYTES: usize = 8192;
/// Cap OSC/DCS/APC string sequences so an unterminated escape can never swallow all future output.
const MAX_ESCAPE_SEQ_LEN: usize = 4096;

pub struct TerminalSession {
    pub id: String,
    pub title: String,
    pub cwd: PathBuf,
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    child: Arc<Mutex<Option<Box<dyn Child + Send + Sync>>>>,
    #[cfg(unix)]
    child_pid: Option<u32>,
    #[cfg(target_os = "windows")]
    job_object: Option<WindowsJobObject>,
    buffer: Arc<Mutex<TerminalBuffer>>,
    version: Arc<AtomicU64>,
    exited: Arc<AtomicBool>,
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        // Take child handle BEFORE releasing `master`/`writer` so `pty-reader` waking on EOF
        // can never race to hold `child` across a blocking `wait()` while `Drop` waits for it.
        let child = self.child.lock().ok().and_then(|mut guard| guard.take());
        let writer = self.writer.lock().ok().and_then(|mut w| w.take());
        let master = self.master.lock().ok().and_then(|mut m| m.take());
        #[cfg(target_os = "windows")]
        let job_object = self.job_object.take();
        #[cfg(unix)]
        let child_pid = self.child_pid;
        #[cfg(unix)]
        let already_exited = self.exited.load(Ordering::Acquire);

        // Offload OS process termination, handle closing, and reaping onto a background reaper
        // thread so dropping a terminal session or closing a repo tab NEVER deadlocks or blocks
        // the GPUI foreground thread.
        let reap = move || {
            #[cfg(target_os = "windows")]
            drop(job_object);
            // Only signal `-pgid` while we STILL own the unreaped `child` handle (otherwise
            // `pty-reader` already waited on the process and the OS may have recycled its PID!).
            #[cfg(unix)]
            if child.is_some()
                && !already_exited
                && let Some(pid) = child_pid
                && let Ok(pgid) = i32::try_from(pid)
                && pgid > 1
            {
                // SAFETY: POSIX `kill(-pgid, SIGKILL)` terminates the child's own PTY session group.
                unsafe {
                    unix_kill(-pgid, 9);
                }
            }
            drop(writer);
            drop(master);
            if let Some(mut c) = child {
                let _ = c.kill();
                let _ = c.wait();
            }
        };
        if thread::Builder::new()
            .name("pty-reaper".into())
            .spawn(reap)
            .is_err()
        {
            // Extremely unlikely thread-creation failure: handles are already moved out cleanly.
        }
    }
}

#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "kill"]
    fn unix_kill(pid: i32, sig: i32) -> i32;
}

#[cfg(target_os = "windows")]
struct WindowsJobObject {
    handle: *mut std::ffi::c_void,
}

#[cfg(target_os = "windows")]
unsafe impl Send for WindowsJobObject {}
#[cfg(target_os = "windows")]
unsafe impl Sync for WindowsJobObject {}

#[cfg(target_os = "windows")]
impl Drop for WindowsJobObject {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                win_job::CloseHandle(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

#[cfg(target_os = "windows")]
mod win_job {
    use std::ffi::c_void;

    pub(super) const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    pub(super) const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    pub(super) const PROCESS_SET_QUOTA: u32 = 0x0100;
    pub(super) const PROCESS_TERMINATE: u32 = 0x0001;

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct JobObjectBasicLimitInformation {
        pub per_process_user_time_limit: i64,
        pub per_job_user_time_limit: i64,
        pub limit_flags: u32,
        pub minimum_working_set_size: usize,
        pub maximum_working_set_size: usize,
        pub active_process_limit: u32,
        pub affinity: usize,
        pub priority_class: u32,
        pub scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct IoCounters {
        pub read_operation_count: u64,
        pub write_operation_count: u64,
        pub other_operation_count: u64,
        pub read_transfer_count: u64,
        pub write_transfer_count: u64,
        pub other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    pub(super) struct JobObjectExtendedLimitInformation {
        pub basic_limit_information: JobObjectBasicLimitInformation,
        pub io_info: IoCounters,
        pub process_memory_limit: usize,
        pub job_memory_limit: usize,
        pub peak_process_memory_used: usize,
        pub peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub(super) fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> *mut c_void;
        pub(super) fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        pub(super) fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> *mut c_void;
        pub(super) fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        pub(super) fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub(super) fn create_kill_on_close_job() -> Option<super::WindowsJobObject> {
        // SAFETY: Valid Win32 Job Object creation and configuration with exact `#[repr(C)]` layout.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                (&raw const info).cast::<c_void>(),
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            );
            if ok == 0 {
                CloseHandle(job);
                return None;
            }
            Some(super::WindowsJobObject { handle: job })
        }
    }

    pub(super) fn assign_pid(job: &super::WindowsJobObject, pid: u32) -> bool {
        // SAFETY: Opens target PID with minimal quota/terminate rights, assigns to job, and closes handle.
        unsafe {
            let proc = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if proc.is_null() {
                return false;
            }
            let ok = AssignProcessToJobObject(job.handle, proc) != 0;
            CloseHandle(proc);
            ok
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
    csi_buf: String,
    seq_len: usize,
    last_row: Option<usize>,
    cached_snapshot: Option<(Arc<Vec<String>>, Option<usize>)>,
}

impl TerminalBuffer {
    fn new() -> Self {
        Self {
            lines: VecDeque::with_capacity(256),
            current_line: String::new(),
            pending_cr: false,
            pending_utf8: Vec::new(),
            ansi: AnsiState::Normal,
            csi_buf: String::with_capacity(32),
            seq_len: 0,
            last_row: None,
            cached_snapshot: None,
        }
    }

    fn invalidate(&mut self) {
        self.cached_snapshot = None;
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
                        // Route replacement char through `feed_str` so it respects active ANSI state.
                        self.feed_str("\u{FFFD}");
                        offset += err_len;
                    } else {
                        // Incomplete multi-byte UTF-8 codepoint at end of chunk: carry over to next read.
                        self.pending_utf8.extend_from_slice(&slice[offset..]);
                        break;
                    }
                }
            }
        }
        self.invalidate();
    }

    fn flush_current_line(&mut self) {
        self.pending_cr = false;
        let completed = std::mem::take(&mut self.current_line);
        if self.lines.len() >= MAX_SCROLLBACK_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(completed);
        if let Some(ref mut row) = self.last_row {
            *row = row.saturating_add(1);
        }
    }

    fn dispatch_csi(&mut self, final_ch: char) {
        let params = self.csi_buf.trim_start_matches(['?', '>', '!', '<', '=']);
        let first_param = || -> usize {
            params
                .split(';')
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0)
        };
        match final_ch {
            // Cursor Forward: Windows ConPTY encodes horizontal spacing as `ESC[nC`
            'C' => {
                let n = first_param().clamp(1, 200);
                if self.pending_cr {
                    self.current_line.clear();
                    self.pending_cr = false;
                }
                let avail = MAX_LINE_BYTES.saturating_sub(self.current_line.len());
                for _ in 0..n.min(avail) {
                    self.current_line.push(' ');
                }
            }
            // Erase in Line
            'K' => {
                let mode = first_param();
                if mode == 2 || self.pending_cr {
                    self.current_line.clear();
                    self.pending_cr = false;
                }
            }
            // Erase Display (`ESC[2J` / `ESC[3J` — e.g. `clear` / `cls`)
            'J' => {
                let mode = first_param();
                if mode == 2 || mode == 3 {
                    self.lines.clear();
                    self.current_line.clear();
                    self.pending_cr = false;
                    self.last_row = None;
                }
            }
            // Cursor Position (`ESC[row;colH` / `f`): emit newline when ConPTY advances rows
            'H' | 'f' => {
                let mut parts = params.split(';');
                let row = parts
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(1)
                    .max(1);
                let col = parts
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(1)
                    .max(1);
                if let Some(prev_row) = self.last_row {
                    if row != prev_row && !self.current_line.is_empty() {
                        self.flush_current_line();
                    } else if row == prev_row && col == 1 && !self.current_line.is_empty() {
                        self.pending_cr = true;
                    }
                }
                self.last_row = Some(row);
            }
            // Cursor Down / Next Line
            'B' | 'E' => {
                if !self.current_line.is_empty() {
                    self.flush_current_line();
                }
            }
            // Cursor Horizontal Absolute (`ESC[nG`)
            'G' => {
                let col = first_param().max(1);
                if col == 1 {
                    self.pending_cr = true;
                } else {
                    if self.pending_cr {
                        self.current_line.clear();
                        self.pending_cr = false;
                    }
                    let cur_chars = self.current_line.chars().count();
                    if col - 1 > cur_chars {
                        let pad = (col - 1 - cur_chars).min(200);
                        let avail = MAX_LINE_BYTES.saturating_sub(self.current_line.len());
                        for _ in 0..pad.min(avail) {
                            self.current_line.push(' ');
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn feed_str(&mut self, s: &str) {
        for ch in s.chars() {
            // CAN (0x18) / SUB (0x1A) abort any active ANSI control sequence immediately.
            if matches!(ch, '\x18' | '\x1a') && !matches!(self.ansi, AnsiState::Normal) {
                self.ansi = AnsiState::Normal;
                self.csi_buf.clear();
                self.seq_len = 0;
                continue;
            }
            match self.ansi {
                AnsiState::Normal => match ch {
                    '\x1b' => self.ansi = AnsiState::Esc,
                    '\u{009B}' => {
                        self.csi_buf.clear();
                        self.ansi = AnsiState::Csi;
                    }
                    '\u{009D}' => {
                        self.seq_len = 0;
                        self.ansi = AnsiState::Osc;
                    }
                    '\u{0090}' | '\u{0098}' | '\u{009E}' | '\u{009F}' => {
                        self.seq_len = 0;
                        self.ansi = AnsiState::StringSeq;
                    }
                    _ => self.push_plain_char(ch),
                },
                AnsiState::Esc => match ch {
                    '[' => {
                        self.csi_buf.clear();
                        self.ansi = AnsiState::Csi;
                    }
                    ']' => {
                        self.seq_len = 0;
                        self.ansi = AnsiState::Osc;
                    }
                    '(' | ')' | '*' | '+' | '#' | '%' | '-' | '.' | '/' => {
                        self.ansi = AnsiState::Charset;
                    }
                    'P' | '_' | '^' | 'X' => {
                        self.seq_len = 0;
                        self.ansi = AnsiState::StringSeq;
                    }
                    _ => self.ansi = AnsiState::Normal,
                },
                AnsiState::Csi => {
                    if ('@'..='~').contains(&ch) {
                        self.dispatch_csi(ch);
                        self.csi_buf.clear();
                        self.ansi = AnsiState::Normal;
                    } else if ch == '\x1b' {
                        self.csi_buf.clear();
                        self.ansi = AnsiState::Esc;
                    } else if (' '..='?').contains(&ch) && self.csi_buf.len() < 64 {
                        // ECMA-48 CSI parameter (`0x30..=0x3F`) and intermediate (`0x20..=0x2F`) bytes.
                        self.csi_buf.push(ch);
                    } else {
                        // Malformed/unterminated CSI sequence (or >64 params): abort back to
                        // normal mode and emit this character so output can never hang forever.
                        self.csi_buf.clear();
                        self.ansi = AnsiState::Normal;
                        self.push_plain_char(ch);
                    }
                }
                AnsiState::Osc => {
                    self.seq_len += 1;
                    if ch == '\x07' || ch == '\u{009C}' || self.seq_len > MAX_ESCAPE_SEQ_LEN {
                        self.ansi = AnsiState::Normal;
                        self.seq_len = 0;
                    } else if ch == '\x1b' {
                        self.ansi = AnsiState::OscEsc;
                    }
                }
                AnsiState::OscEsc => {
                    if ch == '\\' {
                        self.ansi = AnsiState::Normal;
                        self.seq_len = 0;
                    } else if ch != '\x1b' {
                        self.ansi = AnsiState::Osc;
                    }
                }
                AnsiState::Charset => {
                    self.ansi = AnsiState::Normal;
                }
                AnsiState::StringSeq => {
                    self.seq_len += 1;
                    if ch == '\u{009C}' || self.seq_len > MAX_ESCAPE_SEQ_LEN {
                        self.ansi = AnsiState::Normal;
                        self.seq_len = 0;
                    } else if ch == '\x1b' {
                        self.ansi = AnsiState::StringEsc;
                    }
                }
                AnsiState::StringEsc => {
                    if ch == '\\' {
                        self.ansi = AnsiState::Normal;
                        self.seq_len = 0;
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
                self.flush_current_line();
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

    fn line_count(&self) -> usize {
        self.lines.len() + usize::from(!self.current_line.is_empty())
    }

    fn snapshot_arc_with_widest(&mut self) -> (Arc<Vec<String>>, Option<usize>) {
        if let Some((ref cached, widest)) = self.cached_snapshot {
            return (Arc::clone(cached), widest);
        }
        let mut out: Vec<String> = Vec::with_capacity(self.line_count());
        out.extend(self.lines.iter().cloned());
        if !self.current_line.is_empty() {
            out.push(self.current_line.clone());
        }
        let widest = out
            .iter()
            .enumerate()
            .max_by_key(|(_, line)| display_cols_estimate(line))
            .map(|(i, _)| i);
        let arc = Arc::new(out);
        self.cached_snapshot = Some((Arc::clone(&arc), widest));
        (arc, widest)
    }

    #[cfg(test)]
    fn snapshot_arc(&mut self) -> Arc<Vec<String>> {
        self.snapshot_arc_with_widest().0
    }

    #[cfg(test)]
    fn snapshot(&mut self) -> Vec<String> {
        (*self.snapshot_arc()).clone()
    }

    fn clear(&mut self) {
        self.lines.clear();
        self.current_line.clear();
        self.pending_cr = false;
        self.pending_utf8.clear();
        self.ansi = AnsiState::Normal;
        self.csi_buf.clear();
        self.seq_len = 0;
        self.last_row = None;
        self.cached_snapshot = None;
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

        let child_pid_opt = child.process_id();
        #[cfg(target_os = "windows")]
        let job_object = child_pid_opt.and_then(|pid| {
            let job = win_job::create_kill_on_close_job()?;
            win_job::assign_pid(&job, pid).then_some(job)
        });

        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        let buffer = Arc::new(Mutex::new(TerminalBuffer::new()));
        let bg_buf = Arc::clone(&buffer);
        let version = Arc::new(AtomicU64::new(1));
        let bg_ver = Arc::clone(&version);
        let exited = Arc::new(AtomicBool::new(false));
        let bg_exited = Arc::clone(&exited);
        let child_arc = Arc::new(Mutex::new(Some(child)));
        let bg_child = Arc::clone(&child_arc);

        thread::Builder::new().name("pty-reader".into()).spawn(move || {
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
            bg_exited.store(true, Ordering::Release);
            bg_ver.fetch_add(1, Ordering::Release);
            // Release the `bg_child` mutex BEFORE calling blocking `wait()` so `Drop` can never
            // stall or deadlock waiting on this lock.
            let child_to_reap = bg_child.lock().ok().and_then(|mut guard| guard.take());
            if let Some(mut c) = child_to_reap {
                let _ = c.wait();
            }
        })?;

        Ok(Self {
            id: id.into(),
            title: title.into(),
            cwd,
            writer: Arc::new(Mutex::new(Some(writer))),
            master: Arc::new(Mutex::new(Some(pair.master))),
            child: child_arc,
            #[cfg(unix)]
            child_pid: child_pid_opt,
            #[cfg(target_os = "windows")]
            job_object,
            buffer,
            version,
            exited,
        })
    }

    pub fn output_version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn has_exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    pub fn send_command(&self, command: &str) -> anyhow::Result<()> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("PTY lock poisoned"))?;
        let w = guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Terminal session closed"))?;
        // Windows ConPTY treats `\r` as Enter; sending `\r\n` double-submits in PowerShell/PSReadLine.
        #[cfg(target_os = "windows")]
        write!(w, "{command}\r")?;
        #[cfg(not(target_os = "windows"))]
        writeln!(w, "{command}")?;
        w.flush()?;
        Ok(())
    }

    pub fn write_raw(&self, input: &str) -> anyhow::Result<()> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("PTY lock poisoned"))?;
        let w = guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Terminal session closed"))?;
        w.write_all(input.as_bytes())?;
        w.flush()?;
        Ok(())
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        if let Ok(guard) = self.master.lock()
            && let Some(m) = guard.as_ref()
        {
            let _ = m.resize(PtySize {
                rows: rows.max(4),
                cols: cols.max(20),
                pixel_width: 0,
                pixel_height: 0,
            });
        }
    }

    /// Returns a cached `(Arc<Vec<String>>, widest_line_idx)` snapshot (zero deep copies across
    /// repaints when terminal output has not changed).
    pub fn lines_arc_with_widest(&self) -> (Arc<Vec<String>>, Option<usize>) {
        self.buffer
            .lock()
            .map(|mut b| b.snapshot_arc_with_widest())
            .unwrap_or_else(|_| (Arc::new(Vec::new()), None))
    }

    /// Returns a cached `Arc<Vec<String>>` snapshot (zero deep copies across repaints
    /// when terminal output has not changed).
    pub fn lines_arc(&self) -> Arc<Vec<String>> {
        self.lines_arc_with_widest().0
    }

    /// O(1) line count without cloning scrollback buffers (use in polling timers).
    pub fn line_count(&self) -> usize {
        self.buffer.lock().map(|b| b.line_count()).unwrap_or(0)
    }

    pub fn lines(&self) -> Vec<String> {
        (*self.lines_arc()).clone()
    }

    pub fn clear(&self) {
        if let Ok(mut b) = self.buffer.lock() {
            b.clear();
            self.version.fetch_add(1, Ordering::Release);
        }
    }
}

#[cfg(target_os = "windows")]
fn resolve_windows_exe_in_paths<I, P>(exe: &str, dirs: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = P>,
    P: AsRef<std::path::Path>,
{
    for dir in dirs {
        let dir = dir.as_ref();
        // Ignore empty or relative PATH entries so a file inside the repo/cwd is never chosen.
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn resolve_windows_shell_path() -> (PathBuf, bool) {
    if let Some(paths) = std::env::var_os("PATH") {
        let dirs: Vec<PathBuf> = std::env::split_paths(&paths).collect();
        if let Some(pwsh) = resolve_windows_exe_in_paths("pwsh.exe", &dirs) {
            return (pwsh, true);
        }
        if let Some(ps) = resolve_windows_exe_in_paths("powershell.exe", &dirs) {
            return (ps, true);
        }
    }
    if let Some(sys_root) = std::env::var_os("SystemRoot") {
        let root = PathBuf::from(sys_root);
        if root.is_absolute() {
            let win_ps = root
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            if win_ps.is_file() {
                return (win_ps, true);
            }
            let win_cmd = root.join("System32").join("cmd.exe");
            if win_cmd.is_file() {
                return (win_cmd, false);
            }
        }
    }
    if let Some(comspec) = std::env::var_os("ComSpec") {
        let p = PathBuf::from(comspec);
        if p.is_absolute() && p.is_file() {
            let is_ps = p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.eq_ignore_ascii_case("pwsh.exe") || n.eq_ignore_ascii_case("powershell.exe")
            });
            return (p, is_ps);
        }
    }
    (PathBuf::from(r"C:\Windows\System32\cmd.exe"), false)
}

/// Git repository-override variables that must never bleed into the embedded terminal
/// from an outer shell, IDE, or Git hook.
const SCRUBBED_GIT_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_SUPER_PREFIX",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

fn default_shell_command() -> CommandBuilder {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        // Resolve the exact absolute executable path up front so `portable-pty` launches
        // the exact binary checked (avoiding directory/PATHEXT `.bat`/`.cmd` mismatches).
        let (shell, is_powershell) = resolve_windows_shell_path();
        let mut c = CommandBuilder::new(shell);
        if is_powershell {
            c.args([
                "-NoLogo",
                "-NoExit",
                "-Command",
                "[Console]::InputEncoding=[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new($false); $OutputEncoding=[Console]::OutputEncoding",
            ]);
        }
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let is_exec = |p: &std::path::Path| -> bool {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(p)
                .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
                .unwrap_or(false)
        };
        let fallback_shells: &[&str] = if cfg!(target_os = "macos") {
            &["/bin/zsh", "/bin/bash", "/bin/sh"]
        } else {
            &["/bin/bash", "/bin/zsh", "/bin/sh"]
        };
        let shell = std::env::var("SHELL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| {
                let p = std::path::Path::new(s);
                !s.is_empty() && p.is_absolute() && is_exec(p)
            })
            .or_else(|| {
                fallback_shells
                    .iter()
                    .find(|&&s| is_exec(std::path::Path::new(s)))
                    .map(|&s| s.to_string())
            })
            .unwrap_or_else(|| "/bin/sh".into());
        #[allow(unused_mut)]
        let mut c = CommandBuilder::new(&shell);
        // macOS GUI apps launched from Finder/Dock do not inherit login-shell PATH (`~/.zprofile`
        // / `brew shellenv`); start interactive shells as login shells and ensure Homebrew dirs
        // sit ahead of `/usr/bin` (even if already present after `/usr/bin`).
        #[cfg(target_os = "macos")]
        {
            let name = std::path::Path::new(&shell)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if matches!(name, "zsh" | "bash" | "fish" | "tcsh") {
                c.arg("-l");
            }
            let current = std::env::var_os("PATH").unwrap_or_default();
            let mut entries: Vec<std::path::PathBuf> = std::env::split_paths(&current)
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            let usr_bin_idx = entries.iter().position(|p| p == std::path::Path::new("/usr/bin"));
            let mut to_insert = Vec::new();
            for extra in ["/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin"] {
                let p = std::path::PathBuf::from(extra);
                if !p.is_dir() {
                    continue;
                }
                match (entries.iter().position(|e| e == &p), usr_bin_idx) {
                    (Some(idx), Some(ub)) if idx < ub => {}
                    (Some(_), None) => {}
                    (Some(idx), Some(_)) => {
                        entries.remove(idx);
                        to_insert.push(p);
                    }
                    (None, _) => to_insert.push(p),
                }
            }
            if !to_insert.is_empty() {
                let idx = entries
                    .iter()
                    .position(|p| p == std::path::Path::new("/usr/bin"))
                    .unwrap_or(entries.len());
                entries.splice(idx..idx, to_insert);
                if let Ok(joined) = std::env::join_paths(entries) {
                    c.env("PATH", joined);
                }
            }
        }
        c
    };
    for var in SCRUBBED_GIT_ENV_VARS {
        cmd.env_remove(var);
    }
    // Prevent interactive pagers (`less`/`more`) from hanging the scrollback view,
    // and standardize UTF-8 output.
    cmd.env("TERM", "xterm-256color");
    cmd.env("GIT_PAGER", "cat");
    cmd.env("PAGER", "cat");
    cmd.env("PYTHONUTF8", "1");
    cmd.env("NO_COLOR", "1");
    cmd
}

fn display_cols_estimate(line: &str) -> usize {
    line.chars()
        .map(|c| match c {
            '\t' => 4,
            c if c.is_ascii() => 1,
            _ => 2,
        })
        .sum()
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

    #[test]
    fn handles_conpty_csi_spacing_erase_clear_reset_and_arc_cache() {
        let mut buf = TerminalBuffer::new();
        // ConPTY cursor-forward spacing (`ESC[2C`), erase-line (`ESC[2K`), and row jump (`ESC[2;1H`)
        buf.push_raw_bytes(b"junk\x1b[2Khello\x1b[2Cworld\x1b[1;1H\x1b[2;1Hnext\n");
        let a1 = buf.snapshot_arc();
        let a2 = buf.snapshot_arc();
        assert!(Arc::ptr_eq(&a1, &a2), "snapshot_arc must reuse cached Arc");
        assert_eq!(*a1, vec!["hello  world", "next"]);
        assert_eq!(buf.line_count(), 2);

        // Unterminated OSC must reset cleanly on clear()
        buf.push_raw_bytes(b"\x1b]0;unterminated");
        buf.clear();
        buf.push_raw_bytes(b"after clear\n");
        assert_eq!(buf.snapshot(), vec!["after clear"]);
    }

    #[test]
    fn malformed_csi_recovers_without_swallowing_output_and_tracks_widest_and_rows() {
        let mut buf = TerminalBuffer::new();
        // Broken CSI (`\x1b[` followed by newline / non-ASCII Korean) must abort cleanly and keep text.
        buf.push_raw_bytes("\x1b[123\n안녕하세요\n".as_bytes());
        assert_eq!(buf.snapshot(), vec!["", "안녕하세요"]);

        // ConPTY redraw moving back to row 1 after `\n` lines must flush instead of concatenating.
        let mut buf2 = TerminalBuffer::new();
        buf2.push_raw_bytes(b"\x1b[2;1Hshort\nsecond line is much wider than row zero\x1b[1;1Htop\n");
        let (lines, widest) = buf2.snapshot_arc_with_widest();
        assert_eq!(
            *lines,
            vec!["short", "second line is much wider than row zero", "top"]
        );
        assert_eq!(widest, Some(1));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn creates_windows_kill_on_close_job_object() {
        let job = win_job::create_kill_on_close_job();
        assert!(job.is_some(), "Windows Job Object setup must succeed");
    }

    #[test]
    fn default_shell_command_scrubs_git_override_env_vars() {
        let cmd = default_shell_command();
        for var in SCRUBBED_GIT_ENV_VARS {
            assert!(
                cmd.get_env(var).is_none(),
                "terminal shell must not inherit {var}"
            );
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_shell_resolution_skips_dirs_and_relative_entries_and_resolves_full_path() {
        let base = std::env::temp_dir().join(format!("hedgehog_shell_res_{}", std::process::id()));
        let dir_trap = base.join("trap");
        let dir_real = base.join("real");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(dir_trap.join("pwsh.exe")).unwrap(); // directory trap!
        std::fs::create_dir_all(&dir_real).unwrap();
        let real_exe = dir_real.join("pwsh.exe");
        std::fs::write(&real_exe, b"fake").unwrap();

        let resolved = resolve_windows_exe_in_paths(
            "pwsh.exe",
            [PathBuf::from(""), PathBuf::from("."), dir_trap, dir_real],
        );
        assert_eq!(resolved, Some(real_exe));
        let _ = std::fs::remove_dir_all(&base);

        let (actual, _) = resolve_windows_shell_path();
        assert!(
            actual.is_absolute(),
            "resolved shell must be an absolute path: {actual:?}"
        );
        assert!(
            actual.is_file(),
            "resolved shell must be an existing file: {actual:?}"
        );
    }
}
