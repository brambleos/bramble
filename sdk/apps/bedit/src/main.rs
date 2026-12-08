use std::env;
use std::fs;
use std::io::{self, Read, Write};

const MAX_BYTES: usize = 8 << 20;
const UNDO_STEPS: usize = 200;
const UNDO_BYTES: usize = 32 << 20;
const PROMPT_MAX: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Find,
    GoTo,
    SaveAs,
    Open,
    ConfirmQuit,
    ConfirmDiscard,
    ConfirmReplace,
}

enum After {
    Open(String),
    New,
}

struct Loaded {
    lines: Vec<String>,
    crlf: bool,
    final_newline: bool,
    exact: bool,
}

enum LoadError {
    Missing,
    Other(String),
}

struct Editor {
    path: Option<String>,
    lines: Vec<String>,
    row: usize,
    col: usize,
    top: usize,
    left: usize,
    dirty: bool,
    crlf: bool,
    final_newline: bool,
    read_only: bool,
    undo: Vec<(Vec<String>, usize, usize, usize)>,
    undo_bytes: usize,
    after: Option<After>,
    replace: Option<String>,
    clipboard: Vec<String>,
    mode: Mode,
    prompt: String,
    message: String,
    search: String,
    quit: bool,
}

impl Editor {
    fn new(path: Option<String>) -> Self {
        let mut e = Self {
            path: None,
            lines: vec![String::new()],
            row: 0,
            col: 0,
            top: 0,
            left: 0,
            dirty: false,
            crlf: false,
            final_newline: true,
            read_only: false,
            undo: Vec::new(),
            undo_bytes: 0,
            after: None,
            replace: None,
            clipboard: Vec::new(),
            mode: Mode::Normal,
            prompt: String::new(),
            message: String::from("[new file]"),
            search: String::new(),
            quit: false,
        };
        if let Some(p) = path {
            e.open(p);
        }
        e
    }

    fn open(&mut self, p: String) {
        let clipboard = core::mem::take(&mut self.clipboard);
        let search = core::mem::take(&mut self.search);
        *self = Self::new(None);
        self.clipboard = clipboard;
        self.search = search;
        match load(&p) {
            Ok(l) => {
                self.lines = l.lines;
                self.crlf = l.crlf;
                self.final_newline = l.final_newline;
                self.read_only = !l.exact;
                self.message = if l.exact { p.clone() } else { String::from("open read-only: not UTF-8 text, or mixed line endings") };
                self.path = Some(p);
            }
            Err(LoadError::Missing) => {
                self.message = format!("{p} (new file)");
                self.path = Some(p);
            }
            Err(LoadError::Other(why)) => self.message = format!("{p}: {why}"),
        }
    }

    fn snapshot(&mut self) {
        let size: usize = self.lines.iter().map(|l| l.len() + 24).sum();
        self.undo.push((self.lines.clone(), self.row, self.col, size));
        self.undo_bytes += size;
        while self.undo.len() > UNDO_STEPS || (self.undo_bytes > UNDO_BYTES && self.undo.len() > 1) {
            let (_, _, _, dropped) = self.undo.remove(0);
            self.undo_bytes -= dropped;
        }
    }

    fn undo(&mut self) {
        match self.undo.pop() {
            Some((lines, row, col, size)) => {
                self.undo_bytes -= size;
                self.lines = lines;
                self.row = row.min(self.lines.len().saturating_sub(1));
                self.col = col;
                self.dirty = true;
                self.message = String::from("undone");
            }
            None => self.message = String::from("nothing to undo"),
        }
    }

    fn line(&self) -> &str {
        self.lines.get(self.row).map(String::as_str).unwrap_or("")
    }

    fn clamp_col(&mut self) {
        let len = self.line().chars().count();
        self.col = self.col.min(len);
    }

    fn insert_char(&mut self, c: char) {
        self.snapshot();
        let row = self.row.min(self.lines.len() - 1);
        let mut chars: Vec<char> = self.lines[row].chars().collect();
        let at = self.col.min(chars.len());
        chars.insert(at, c);
        self.lines[row] = chars.into_iter().collect();
        self.col = at + 1;
        self.dirty = true;
    }

    fn newline(&mut self) {
        self.snapshot();
        let row = self.row;
        let chars: Vec<char> = self.lines[row].chars().collect();
        let at = self.col.min(chars.len());
        let head: String = chars[..at].iter().collect();
        let tail: String = chars[at..].iter().collect();
        self.lines[row] = head;
        self.lines.insert(row + 1, tail);
        self.row = row + 1;
        self.col = 0;
        self.dirty = true;
    }

    fn backspace(&mut self) {
        if self.col > 0 {
            self.snapshot();
            let row = self.row;
            let mut chars: Vec<char> = self.lines[row].chars().collect();
            chars.remove(self.col - 1);
            self.lines[row] = chars.into_iter().collect();
            self.col -= 1;
            self.dirty = true;
        } else if self.row > 0 {
            self.snapshot();
            let row = self.row;
            let above_len = self.lines[row - 1].chars().count();
            let tail = self.lines.remove(row);
            self.lines[row - 1].push_str(&tail);
            self.row = row - 1;
            self.col = above_len;
            self.dirty = true;
        }
    }

    fn delete(&mut self) {
        let row = self.row;
        let len = self.lines[row].chars().count();
        if self.col < len {
            self.snapshot();
            let mut chars: Vec<char> = self.lines[row].chars().collect();
            chars.remove(self.col);
            self.lines[row] = chars.into_iter().collect();
            self.dirty = true;
        } else if row + 1 < self.lines.len() {
            self.snapshot();
            let next = self.lines.remove(row + 1);
            self.lines[row].push_str(&next);
            self.dirty = true;
        }
    }

    fn cut_line(&mut self) {
        self.snapshot();
        self.clipboard = vec![self.lines.remove(self.row)];
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.row = self.row.min(self.lines.len() - 1);
        self.col = 0;
        self.dirty = true;
        self.message = String::from("line cut (Ctrl-U pastes it back)");
    }

    fn paste(&mut self) {
        if self.clipboard.is_empty() {
            self.message = String::from("nothing to paste");
            return;
        }
        self.snapshot();
        for (i, line) in self.clipboard.clone().iter().enumerate() {
            self.lines.insert(self.row + i, line.clone());
        }
        self.dirty = true;
        self.message = String::from("pasted");
    }

    fn save(&mut self) {
        let Some(path) = self.path.clone() else {
            self.mode = Mode::SaveAs;
            self.prompt = String::new();
            return;
        };
        if self.read_only {
            self.message = String::from("this file is open read-only; Ctrl-T saves a copy under another name");
            return;
        }
        let nl = if self.crlf { "\r\n" } else { "\n" };
        let mut text = self.lines.join(nl);
        if self.final_newline {
            text.push_str(nl);
        }
        match write_safely(&path, text.as_bytes()) {
            Ok(()) => {
                self.dirty = false;
                self.message = format!("saved {path} ({} lines)", self.lines.len());
            }
            Err(e) => self.message = format!("{path}: not saved: {e}"),
        }
    }

    fn save_as(&mut self, p: String) {
        if self.read_only && self.path.as_deref() == Some(p.as_str()) {
            self.message = String::from("saving here would change the bytes that are not text; choose another name");
            return;
        }
        self.path = Some(p);
        self.read_only = false;
        self.save();
    }

    fn after(&mut self, next: After) {
        match next {
            After::Open(p) => self.open(p),
            After::New => {
                let clipboard = core::mem::take(&mut self.clipboard);
                *self = Self::new(None);
                self.clipboard = clipboard;
            }
        }
    }

    fn leave_for(&mut self, next: After) {
        if self.dirty {
            self.after = Some(next);
            self.mode = Mode::ConfirmDiscard;
        } else {
            self.after(next);
        }
    }

    fn find(&mut self) {
        if self.search.is_empty() {
            return;
        }
        let start = if self.col + 1 < self.line().chars().count() { self.row } else { self.row + 1 };
        for offset in 0..self.lines.len() {
            let row = (start + offset) % self.lines.len();
            if let Some(at) = self.lines[row].find(&self.search) {
                self.row = row;
                self.col = self.lines[row][..at].chars().count();
                self.message = format!("found '{}' at line {}", self.search, row + 1);
                return;
            }
        }
        self.message = format!("'{}' not found", self.search);
    }

    fn goto(&mut self, line: usize) {
        self.row = line.min(self.lines.len() - 1);
        self.col = 0;
        self.clamp_col();
    }

    fn move_vertical(&mut self, down: bool) {
        if down {
            if self.row + 1 < self.lines.len() {
                self.row += 1;
            }
        } else if self.row > 0 {
            self.row -= 1;
        }
        self.clamp_col();
    }
}

fn load(path: &str) -> Result<Loaded, LoadError> {
    let file = fs::File::open(path).map_err(|e| if e.kind() == io::ErrorKind::NotFound { LoadError::Missing } else { LoadError::Other(e.to_string()) })?;
    if file.metadata().map(|m| m.is_dir()).unwrap_or(false) {
        return Err(LoadError::Other(String::from("is a folder")));
    }
    let mut data = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut data).map_err(|e| LoadError::Other(e.to_string()))?;
    if data.len() > MAX_BYTES {
        return Err(LoadError::Other(format!("over {} MiB, not opened", MAX_BYTES >> 20)));
    }
    let (text, utf8) = match String::from_utf8(data) {
        Ok(t) => (t, true),
        Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), false),
    };
    let breaks = text.matches('\n').count();
    let crlf_breaks = text.matches("\r\n").count();
    let crlf = breaks > 0 && crlf_breaks == breaks;
    let mixed = crlf_breaks > 0 && crlf_breaks != breaks;
    let final_newline = text.is_empty() || text.ends_with('\n');
    let body = text.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(&text);
    let mut lines: Vec<String> = if crlf { body.split("\r\n").map(String::from).collect() } else { body.split('\n').map(String::from).collect() };
    if lines.is_empty() {
        lines.push(String::new());
    }
    let exact = utf8 && !mixed;
    Ok(Loaded { lines, crlf, final_newline, exact })
}

fn write_safely(path: &str, data: &[u8]) -> io::Result<()> {
    let target = std::path::Path::new(path);
    let name = target.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a file name"))?;
    let dir = target.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let tmp = dir.join(format!(".{}.bedit-save", name.to_string_lossy()));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn prompt_line(e: &Editor) -> String {
    match e.mode {
        Mode::Find => format!("Find: {}", e.prompt),
        Mode::GoTo => format!("Go to line: {}", e.prompt),
        Mode::SaveAs => format!("Save as: {}", e.prompt),
        Mode::Open => format!("Open: {}", e.prompt),
        Mode::ConfirmQuit => String::from("Unsaved changes. Ctrl-S saves, Ctrl-Q quits without saving, Esc cancels"),
        Mode::ConfirmDiscard => String::from("Unsaved changes. Y throws them away, any other key keeps them"),
        Mode::ConfirmReplace => format!("{} already exists. Enter replaces it, Esc cancels", e.replace.as_deref().unwrap_or("")),
        Mode::Normal => e.message.clone(),
    }
}

fn shown(c: char) -> char {
    if c == '\t' {
        ' '
    } else if c.is_control() {
        '?'
    } else {
        c
    }
}

fn draw(e: &mut Editor, cols: usize, rows: usize) {
    let body = rows.saturating_sub(2);
    let mut out = String::with_capacity(cols * rows * 2);
    out.push_str("\x1b[H");
    let top = if e.row < e.top { e.row } else if e.row >= e.top + body { e.row + 1 - body } else { e.top };
    let gutter = format!("{}", e.lines.len()).len().max(3);
    let width = cols.saturating_sub(gutter + 2);
    let left = if e.col < e.left { e.col } else if e.col >= e.left + width { e.col + 1 - width } else { e.left };
    for i in 0..body {
        let row = top + i;
        match e.lines.get(row) {
            Some(line) => {
                let chars: Vec<char> = line.chars().skip(left).take(width).map(shown).collect();
                let text: String = chars.iter().collect();
                let used = text.chars().count();
                out.push_str(&format!("\x1b[0;90m{:>w$}\x1b[0m ", row + 1, w = gutter));
                out.push_str(&text);
                for _ in used..width {
                    out.push(' ');
                }
                out.push_str("\x1b[K\r\n");
            }
            None => {
                out.push_str(&format!("\x1b[0;90m{:>w$}\x1b[0m ~", row + 1, w = gutter));
                out.push_str("\x1b[K\r\n");
            }
        }
    }
    let name = e.path.as_deref().unwrap_or("[No Name]");
    let mark = if e.dirty { "*" } else { "" };
    let position = format!("{}:{}", e.row + 1, e.col + 1);
    let left_text = format!(" {name}{mark}  {position}  {} lines ", e.lines.len());
    let right_text = if e.read_only { " read-only  Ctrl-T save as  Ctrl-Q quit " } else { " Ctrl-S save  Ctrl-T save as  Ctrl-Q quit " };
    let gap = cols.saturating_sub(left_text.chars().count() + right_text.chars().count());
    out.push_str("\x1b[0;7m");
    out.push_str(&left_text);
    out.push_str(&" ".repeat(gap));
    out.push_str(right_text);
    out.push_str("\x1b[0m\r\n");
    let prompt = prompt_line(e);
    let prompt: String = prompt.chars().take(cols).collect();
    out.push_str(if e.mode == Mode::Normal { "\x1b[0;90m" } else { "\x1b[0;1;33m" });
    out.push_str(&prompt);
    out.push_str("\x1b[0m");
    out.push_str("\x1b[K");
    e.top = top;
    e.left = left;
    let col = gutter + 2 + (e.col - left).min(width);
    let line_row = (e.row - top) + 1;
    out.push_str(&format!("\x1b[{};{}H", line_row, col + 1));
    let mut stdout = io::stdout();
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.flush();
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let path = args.first().cloned();
    if let Some(p) = &path {
        if fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false) {
            let mut stderr = io::stderr();
            let _ = writeln!(stderr, "bedit: {p}: is a directory");
            return std::process::ExitCode::from(1);
        }
    }
    let mut e = Editor::new(path);
    let saved = bramble_gui::term::raw();
    let mut shown_size = None;
    bramble_gui::term::enter_alt_screen();
    bramble_gui::term::clear_screen();
    let mut keys = bramble_gui::Keys::new();
    loop {
        let (cols, rows) = bramble_gui::term::size();
        let (cols, rows) = (cols.max(20), rows.max(4));
        e.top = e.top.min(e.lines.len());
        if shown_size != Some((cols, rows)) {
            draw(&mut e, cols, rows);
            shown_size = Some((cols, rows));
        }
        let Some(key) = keys.read(200_000) else { continue };
        shown_size = None;
        match e.mode {
            Mode::Normal => match key {
                bramble_gui::Key::Ctrl('q') => {
                    if e.dirty {
                        e.mode = Mode::ConfirmQuit;
                    } else {
                        e.quit = true;
                    }
                }
                bramble_gui::Key::Ctrl('s') => e.save(),
                bramble_gui::Key::Ctrl('o') => {
                    e.mode = Mode::Open;
                    e.prompt = String::new();
                }
                bramble_gui::Key::Ctrl('t') => {
                    e.mode = Mode::SaveAs;
                    e.prompt = e.path.clone().unwrap_or_default();
                }
                bramble_gui::Key::Ctrl('n') => e.leave_for(After::New),
                bramble_gui::Key::Ctrl('f') => {
                    e.mode = Mode::Find;
                    e.prompt = e.search.clone();
                }
                bramble_gui::Key::Ctrl('g') => {
                    e.mode = Mode::GoTo;
                    e.prompt = String::new();
                }
                bramble_gui::Key::Ctrl('k') => e.cut_line(),
                bramble_gui::Key::Ctrl('u') => e.paste(),
                bramble_gui::Key::Ctrl('z') => e.undo(),
                bramble_gui::Key::Ctrl('a') => e.col = 0,
                bramble_gui::Key::Ctrl('e') => e.col = e.line().chars().count(),
                bramble_gui::Key::Ctrl('c') => e.message = String::from("^C: nothing was running"),
                bramble_gui::Key::Enter => e.newline(),
                bramble_gui::Key::Tab => {
                    for _ in 0..4 {
                        e.insert_char(' ');
                    }
                }
                bramble_gui::Key::Backspace => e.backspace(),
                bramble_gui::Key::Delete => e.delete(),
                bramble_gui::Key::Left => {
                    if e.col > 0 {
                        e.col -= 1;
                    } else if e.row > 0 {
                        e.row -= 1;
                        e.col = e.line().chars().count();
                    }
                }
                bramble_gui::Key::Right => {
                    if e.col < e.line().chars().count() {
                        e.col += 1;
                    } else if e.row + 1 < e.lines.len() {
                        e.row += 1;
                        e.col = 0;
                    }
                }
                bramble_gui::Key::Up => e.move_vertical(false),
                bramble_gui::Key::Down => e.move_vertical(true),
                bramble_gui::Key::Home => e.col = 0,
                bramble_gui::Key::End => e.col = e.line().chars().count(),
                bramble_gui::Key::PageUp => {
                    let step = rows.saturating_sub(4);
                    e.row = e.row.saturating_sub(step);
                    e.clamp_col();
                }
                bramble_gui::Key::PageDown => {
                    let step = rows.saturating_sub(4);
                    e.row = (e.row + step).min(e.lines.len() - 1);
                    e.clamp_col();
                }
                bramble_gui::Key::Char(c) => e.insert_char(c),
                _ => {}
            },
            Mode::Find | Mode::GoTo | Mode::SaveAs | Mode::Open => match key {
                bramble_gui::Key::Escape => {
                    e.mode = Mode::Normal;
                    e.message.clear();
                }
                bramble_gui::Key::Enter => {
                    let text = e.prompt.clone();
                    let mode = e.mode;
                    e.mode = Mode::Normal;
                    match mode {
                        Mode::Find => {
                            e.search = text;
                            e.find();
                        }
                        Mode::GoTo => match text.trim().parse::<usize>() {
                            Ok(n) if n >= 1 => e.goto(n - 1),
                            _ => e.message = format!("'{text}' is not a line number"),
                        },
                        Mode::SaveAs => {
                            let p = text.trim().to_string();
                            if p.is_empty() {
                                e.message = String::from("no path given");
                            } else if e.path.as_deref() != Some(p.as_str()) && fs::metadata(&p).is_ok() {
                                e.replace = Some(p);
                                e.mode = Mode::ConfirmReplace;
                            } else {
                                e.save_as(p);
                            }
                        }
                        Mode::Open => {
                            let p = text.trim().to_string();
                            if p.is_empty() {
                                e.message = String::from("no path given");
                            } else {
                                e.leave_for(After::Open(p));
                            }
                        }
                        _ => {}
                    }
                }
                bramble_gui::Key::Backspace => {
                    e.prompt.pop();
                }
                bramble_gui::Key::Ctrl('c') => {
                    e.mode = Mode::Normal;
                    e.message.clear();
                }
                bramble_gui::Key::Char(c) if e.prompt.chars().count() < PROMPT_MAX => e.prompt.push(c),
                _ => {}
            },
            Mode::ConfirmQuit => match key {
                bramble_gui::Key::Ctrl('q') => e.quit = true,
                bramble_gui::Key::Ctrl('s') => {
                    e.mode = Mode::Normal;
                    e.save();
                }
                bramble_gui::Key::Escape => e.mode = Mode::Normal,
                _ => {}
            },
            Mode::ConfirmDiscard => {
                e.mode = Mode::Normal;
                let next = e.after.take();
                match (key, next) {
                    (bramble_gui::Key::Char('y' | 'Y'), Some(next)) => e.after(next),
                    _ => e.message = String::from("kept your changes"),
                }
            }
            Mode::ConfirmReplace => {
                e.mode = Mode::Normal;
                let target = e.replace.take();
                match (key, target) {
                    (bramble_gui::Key::Enter, Some(p)) => e.save_as(p),
                    _ => e.message = String::from("not saved"),
                }
            }
        }
        if e.quit {
            break;
        }
    }
    bramble_gui::term::leave_alt_screen();
    if let Some(saved) = saved {
        bramble_gui::term::restore(&saved);
    }
    std::process::ExitCode::SUCCESS
}
