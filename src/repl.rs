//! Interactive SQL REPL with persistent history, timing, and pure-termios line editing.
use anyhow::Result;
use std::{
    env, fs,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::PathBuf,
};

const MAX_HISTORY: usize = 500;

pub struct HistoryStore {
    path: Option<PathBuf>,
    entries: Vec<String>,
}

impl HistoryStore {
    pub fn load() -> Self {
        let path = history_path();
        let mut entries = Vec::new();
        if let Some(p) = &path
            && let Ok(content) = fs::read_to_string(p)
        {
            for line in content.lines() {
                let decoded = decode_entry(line);
                if !decoded.trim().is_empty() {
                    entries.push(decoded);
                }
            }
            if entries.len() > MAX_HISTORY {
                let drop_n = entries.len() - MAX_HISTORY;
                entries.drain(..drop_n);
            }
        }
        Self { path, entries }
    }

    pub fn push(&mut self, entry: &str) {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.entries.last().map(String::as_str) == Some(trimmed) {
            return;
        }
        self.entries.push(trimmed.to_owned());
        if self.entries.len() > MAX_HISTORY {
            let drop_n = self.entries.len() - MAX_HISTORY;
            self.entries.drain(..drop_n);
        }
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    pub fn save(&self) {
        let Some(p) = &self.path else {
            return;
        };
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&encode_entry(entry));
            out.push('\n');
        }
        let _ = fs::write(p, out);
    }
}

fn history_path() -> Option<PathBuf> {
    if let Ok(val) = env::var("ASKGIT_HISTORY") {
        return (!val.is_empty()).then(|| PathBuf::from(val));
    }
    env::var_os("HOME").map(|home| PathBuf::from(home).join(".askgit_history"))
}

fn encode_entry(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', "\\n")
}

fn decode_entry(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub enum ReadOutcome {
    Line(String),
    Interrupted,
    Eof,
}

#[derive(Default)]
struct LineBuffer {
    buf: String,
    cursor: usize,
    history_idx: Option<usize>,
    draft: String,
}

impl LineBuffer {
    fn insert_char(&mut self, c: char) {
        self.buf.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev = self.buf[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        self.buf.drain(prev..self.cursor);
        self.cursor = prev;
    }

    fn delete_char(&mut self) {
        if self.cursor >= self.buf.len() {
            return;
        }
        let next = self.buf[self.cursor..]
            .chars()
            .next()
            .map_or(self.cursor, |c| self.cursor + c.len_utf8());
        self.buf.drain(self.cursor..next);
    }

    fn move_left(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.cursor = self.buf[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
    }

    fn move_right(&mut self) {
        if self.cursor >= self.buf.len() {
            return;
        }
        if let Some(c) = self.buf[self.cursor..].chars().next() {
            self.cursor += c.len_utf8();
        }
    }

    fn move_home(&mut self) {
        self.cursor = 0;
    }

    fn move_end(&mut self) {
        self.cursor = self.buf.len();
    }

    fn kill_to_end(&mut self) {
        self.buf.truncate(self.cursor);
    }

    fn clear(&mut self) {
        self.buf.clear();
        self.cursor = 0;
    }

    fn delete_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let mut idx = self.cursor;
        while idx > 0 {
            let prev = self.buf[..idx]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i);
            if !self.buf[prev..idx].chars().all(char::is_whitespace) {
                break;
            }
            idx = prev;
        }
        while idx > 0 {
            let prev = self.buf[..idx]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i);
            if self.buf[prev..idx].chars().all(char::is_whitespace) {
                break;
            }
            idx = prev;
        }
        self.buf.drain(idx..self.cursor);
        self.cursor = idx;
    }

    fn history_up(&mut self, history: &[String]) {
        if history.is_empty() {
            return;
        }
        let next_idx = match self.history_idx {
            None => {
                self.draft = self.buf.clone();
                history.len() - 1
            }
            Some(0) => return,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next_idx);
        self.buf = history[next_idx].replace('\n', " ");
        self.cursor = self.buf.len();
    }

    fn history_down(&mut self, history: &[String]) {
        let Some(idx) = self.history_idx else {
            return;
        };
        if idx + 1 >= history.len() {
            self.history_idx = None;
            self.buf = std::mem::take(&mut self.draft);
        } else {
            self.history_idx = Some(idx + 1);
            self.buf = history[idx + 1].replace('\n', " ");
        }
        self.cursor = self.buf.len();
    }
}

pub fn read_line(prompt: &str, history: &[String], out: &mut impl Write) -> Result<ReadOutcome> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        let mut line = String::new();
        let n = io::stdin().lock().read_line(&mut line)?;
        if n == 0 {
            return Ok(ReadOutcome::Eof);
        }
        return Ok(ReadOutcome::Line(line));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        if let Some(guard) = raw::enter() {
            let res = read_line_raw(prompt, history, out);
            drop(guard);
            return res;
        }
    }

    write!(out, "{prompt}")?;
    out.flush()?;
    let mut line = String::new();
    let n = io::stdin().lock().read_line(&mut line)?;
    if n == 0 {
        return Ok(ReadOutcome::Eof);
    }
    Ok(ReadOutcome::Line(line))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn redraw(prompt: &str, lb: &LineBuffer, out: &mut impl Write) -> Result<()> {
    write!(out, "\r{prompt}{}\x1b[K", lb.buf)?;
    let tail_chars = lb.buf[lb.cursor..].chars().count();
    if tail_chars > 0 {
        write!(out, "\x1b[{tail_chars}D")?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read_utf8_char(first: u8, stdin: &mut impl Read) -> io::Result<Option<char>> {
    let width = if first < 0x80 {
        1
    } else if first & 0xE0 == 0xC0 {
        2
    } else if first & 0xF0 == 0xE0 {
        3
    } else if first & 0xF8 == 0xF0 {
        4
    } else {
        return Ok(None);
    };
    let mut bytes = [0u8; 4];
    bytes[0] = first;
    if width > 1 {
        stdin.read_exact(&mut bytes[1..width])?;
    }
    Ok(std::str::from_utf8(&bytes[..width])
        .ok()
        .and_then(|s| s.chars().next()))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read_line_raw(prompt: &str, history: &[String], out: &mut impl Write) -> Result<ReadOutcome> {
    let mut stdin = io::stdin().lock();
    let mut lb = LineBuffer::default();
    redraw(prompt, &lb, out)?;
    let mut byte = [0u8; 1];
    loop {
        if stdin.read(&mut byte)? == 0 {
            write!(out, "\r\n")?;
            out.flush()?;
            return Ok(ReadOutcome::Eof);
        }
        match byte[0] {
            b'\r' | b'\n' => {
                write!(out, "\r\n")?;
                out.flush()?;
                lb.buf.push('\n');
                return Ok(ReadOutcome::Line(lb.buf));
            }
            3 => {
                // Ctrl-C
                write!(out, "^C\r\n")?;
                out.flush()?;
                return Ok(ReadOutcome::Interrupted);
            }
            4 => {
                // Ctrl-D
                if lb.buf.is_empty() {
                    write!(out, "\r\n")?;
                    out.flush()?;
                    return Ok(ReadOutcome::Eof);
                }
                lb.delete_char();
            }
            1 => lb.move_home(),    // Ctrl-A
            5 => lb.move_end(),     // Ctrl-E
            2 => lb.move_left(),    // Ctrl-B
            6 => lb.move_right(),   // Ctrl-F
            11 => lb.kill_to_end(), // Ctrl-K
            21 => lb.clear(),       // Ctrl-U
            23 => lb.delete_word(), // Ctrl-W
            12 => {
                // Ctrl-L
                write!(out, "\x1b[2J\x1b[H")?;
            }
            16 => lb.history_up(history),   // Ctrl-P
            14 => lb.history_down(history), // Ctrl-N
            8 | 127 => lb.backspace(),
            0x1b => {
                let mut seq = [0u8; 2];
                if stdin.read(&mut seq[..1])? == 0 {
                    continue;
                }
                if seq[0] == b'[' {
                    if stdin.read(&mut seq[1..2])? == 0 {
                        continue;
                    }
                    match seq[1] {
                        b'A' => lb.history_up(history),
                        b'B' => lb.history_down(history),
                        b'C' => lb.move_right(),
                        b'D' => lb.move_left(),
                        b'H' => lb.move_home(),
                        b'F' => lb.move_end(),
                        b'3' => {
                            let mut tilde = [0u8; 1];
                            let _ = stdin.read(&mut tilde);
                            if tilde[0] == b'~' {
                                lb.delete_char();
                            }
                        }
                        _ => {}
                    }
                }
            }
            b if b >= 0x20 => {
                if let Some(ch) = read_utf8_char(b, &mut stdin)? {
                    lb.insert_char(ch);
                }
            }
            _ => {}
        }
        redraw(prompt, &lb, out)?;
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod raw {
    #[cfg(target_os = "macos")]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Termios {
        c_iflag: u64,
        c_oflag: u64,
        c_cflag: u64,
        c_lflag: u64,
        c_cc: [u8; 20],
        c_ispeed: u64,
        c_ospeed: u64,
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Termios {
        c_iflag: u32,
        c_oflag: u32,
        c_cflag: u32,
        c_lflag: u32,
        c_line: u8,
        c_cc: [u8; 32],
        c_ispeed: u32,
        c_ospeed: u32,
    }

    #[cfg(target_os = "macos")]
    const ICANON: u64 = 0x0100;
    #[cfg(target_os = "macos")]
    const ECHO: u64 = 0x0008;
    #[cfg(target_os = "macos")]
    const ISIG: u64 = 0x0080;
    #[cfg(target_os = "macos")]
    const IEXTEN: u64 = 0x0400;
    #[cfg(target_os = "macos")]
    const ICRNL: u64 = 0x0100;
    #[cfg(target_os = "macos")]
    const IXON: u64 = 0x0200;
    #[cfg(target_os = "macos")]
    const VMIN: usize = 16;
    #[cfg(target_os = "macos")]
    const VTIME: usize = 17;

    #[cfg(target_os = "linux")]
    const ICANON: u32 = 0x0002;
    #[cfg(target_os = "linux")]
    const ECHO: u32 = 0x0008;
    #[cfg(target_os = "linux")]
    const ISIG: u32 = 0x0001;
    #[cfg(target_os = "linux")]
    const IEXTEN: u32 = 0x8000;
    #[cfg(target_os = "linux")]
    const ICRNL: u32 = 0x0100;
    #[cfg(target_os = "linux")]
    const IXON: u32 = 0x0400;
    #[cfg(target_os = "linux")]
    const VMIN: usize = 6;
    #[cfg(target_os = "linux")]
    const VTIME: usize = 5;

    const TCSANOW: i32 = 0;

    unsafe extern "C" {
        fn tcgetattr(fd: i32, termios: *mut Termios) -> i32;
        fn tcsetattr(fd: i32, actions: i32, termios: *const Termios) -> i32;
    }

    pub struct RawGuard {
        orig: Termios,
    }

    impl Drop for RawGuard {
        fn drop(&mut self) {
            unsafe {
                tcsetattr(0, TCSANOW, &self.orig);
            }
        }
    }

    pub fn enter() -> Option<RawGuard> {
        let mut orig = std::mem::MaybeUninit::<Termios>::uninit();
        let rc = unsafe { tcgetattr(0, orig.as_mut_ptr()) };
        if rc != 0 {
            return None;
        }
        let orig = unsafe { orig.assume_init() };
        let mut raw = orig;
        raw.c_iflag &= !(ICRNL | IXON);
        raw.c_lflag &= !(ICANON | ECHO | ISIG | IEXTEN);
        raw.c_cc[VMIN] = 1;
        raw.c_cc[VTIME] = 0;
        let rc = unsafe { tcsetattr(0, TCSANOW, &raw) };
        if rc != 0 {
            return None;
        }
        Some(RawGuard { orig })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_buffer_edits_utf8_and_navigates_history() {
        let mut lb = LineBuffer::default();
        for c in "select 🦀 from commits".chars() {
            lb.insert_char(c);
        }
        lb.move_home();
        lb.move_right();
        lb.delete_char();
        lb.insert_char('E');
        assert_eq!(lb.buf, "sElect 🦀 from commits");

        lb.move_end();
        lb.delete_word();
        assert_eq!(lb.buf, "sElect 🦀 from ");
        lb.backspace();
        assert_eq!(lb.buf, "sElect 🦀 from");

        let history = vec![
            "SELECT 1;".to_owned(),
            "SELECT count(*)\nFROM commits;".to_owned(),
        ];
        lb.history_up(&history);
        assert_eq!(lb.buf, "SELECT count(*) FROM commits;");
        lb.history_up(&history);
        assert_eq!(lb.buf, "SELECT 1;");
        lb.history_down(&history);
        assert_eq!(lb.buf, "SELECT count(*) FROM commits;");
        lb.history_down(&history);
        assert_eq!(lb.buf, "sElect 🦀 from");
    }

    #[test]
    fn history_round_trips_multiline_entries() {
        let orig = "SELECT *\nFROM commits\\test;";
        let enc = encode_entry(orig);
        assert!(!enc.contains('\n'));
        assert_eq!(decode_entry(&enc), orig);
    }
}
