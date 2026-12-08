use std::env;
use std::io::Write;

const SCROLLBACK: usize = 2000;
const OUTPUT_MAX: usize = 4 << 20;
const LINE_MAX: usize = 4096;
const HISTORY: usize = 200;
const TABS_MAX: usize = 9;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Plain,
    Bold,
    Dim,
    Error,
    Prompt,
}

struct Line {
    text: String,
    style: Style,
}

impl Line {
    fn new(text: impl Into<String>, style: Style) -> Self {
        Self { text: text.into(), style }
    }
}

struct Terminal {
    lines: Vec<Line>,
    typed: String,
    cursor: usize,
    history: Vec<String>,
    browse: Option<usize>,
    scroll: usize,
    cwd: String,
    last_status: i32,
}

impl Terminal {
    fn new(cwd: String) -> Self {
        Self {
            lines: Vec::new(),
            typed: String::new(),
            cursor: 0,
            history: Vec::new(),
            browse: None,
            scroll: 0,
            cwd,
            last_status: 0,
        }
    }

    fn push(&mut self, line: Line) {
        self.lines.push(line);
        if self.lines.len() > SCROLLBACK {
            let drop = self.lines.len() - SCROLLBACK;
            self.lines.drain(..drop);
        }
        if self.scroll > 0 {
            self.scroll = (self.scroll + 1).min(self.lines.len());
        }
    }

    fn push_text(&mut self, text: &str, style: Style) {
        for line in text.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            self.push(Line::new(expand_tabs(line), style));
        }
    }

    fn insert(&mut self, c: char) {
        if self.typed.len() >= LINE_MAX {
            return;
        }
        self.typed.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let at = self.typed[..self.cursor].chars().last().map_or(0, |c| c.len_utf8());
        self.cursor -= at;
        self.typed.remove(self.cursor);
    }

    fn delete(&mut self) {
        if self.cursor >= self.typed.len() {
            return;
        }
        self.typed.remove(self.cursor);
    }

    fn left(&mut self) {
        if self.cursor > 0 {
            self.cursor -= self.typed[..self.cursor].chars().last().map_or(0, |c| c.len_utf8());
        }
    }

    fn right(&mut self) {
        if self.cursor < self.typed.len() {
            self.cursor += self.typed[self.cursor..].chars().next().map_or(0, |c| c.len_utf8());
        }
    }

    fn word_left(&mut self) {
        while self.cursor > 0 && self.typed[..self.cursor].ends_with(' ') {
            self.left();
        }
        while self.cursor > 0 && !self.typed[..self.cursor].ends_with(' ') {
            self.left();
        }
    }

    fn word_right(&mut self) {
        while self.cursor < self.typed.len() && !self.typed[self.cursor..].starts_with(' ') {
            self.right();
        }
        while self.cursor < self.typed.len() && self.typed[self.cursor..].starts_with(' ') {
            self.right();
        }
    }

    fn recall(&mut self, older: bool) {
        if self.history.is_empty() {
            return;
        }
        let at = match (self.browse, older) {
            (None, true) => self.history.len() - 1,
            (None, false) => return,
            (Some(i), true) => i.saturating_sub(1),
            (Some(i), false) => {
                if i + 1 >= self.history.len() {
                    self.browse = None;
                    self.typed.clear();
                    self.cursor = 0;
                    return;
                }
                i + 1
            }
        };
        self.browse = Some(at);
        self.typed = self.history[at].clone();
        self.cursor = self.typed.len();
    }

    fn remember(&mut self) {
        let text = self.typed.trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.history.last().map(|l| l == &text).unwrap_or(false) {
            return;
        }
        if self.history.len() == HISTORY {
            self.history.remove(0);
        }
        self.history.push(text);
    }

    fn run(&mut self, command: &str) {
        self.push(Line::new(format!("{} {}", prompt(&self.cwd), command), Style::Prompt));
        let (status, out) = match bramble_gui::sys::run_command(command, OUTPUT_MAX) {
            Ok(done) => done,
            Err(e) => {
                self.push(Line::new(format!("bterm: the command could not be run (error {e})"), Style::Error));
                self.last_status = 127;
                return;
            }
        };
        self.last_status = status;
        self.push_text(&String::from_utf8_lossy(&out), Style::Plain);
        if out.len() >= OUTPUT_MAX {
            self.push(Line::new(format!("bterm: output over {} MiB was cut short", OUTPUT_MAX >> 20), Style::Error));
        }
        self.scroll = 0;
    }
}

fn expand_tabs(line: &str) -> String {
    if !line.contains('\t') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut col = 0;
    for c in line.chars() {
        if c == '\t' {
            let next = (col / 8 + 1) * 8;
            for _ in col..next {
                out.push(' ');
            }
            col = next;
        } else {
            out.push(c);
            col += 1;
        }
    }
    out
}

fn prompt(cwd: &str) -> String {
    let user = env::var("USER").unwrap_or_else(|_| String::from("root"));
    let home = env::var("HOME").unwrap_or_default();
    let shown = if cwd == home {
        String::from("~")
    } else if let Some(rest) = cwd.strip_prefix(&format!("{home}/")) {
        format!("~/{rest}")
    } else {
        cwd.to_string()
    };
    format!("{user}@{shown} $")
}

fn tab_title(cwd: &str) -> String {
    let home = env::var("HOME").unwrap_or_default();
    if cwd == home {
        return String::from("~");
    }
    cwd.rsplit('/').find(|p| !p.is_empty()).unwrap_or("/").to_string()
}

fn fit(text: &str, width: usize) -> String {
    let n = text.chars().count();
    if n <= width {
        return format!("{text}{}", " ".repeat(width - n));
    }
    if width == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(width - 1).collect();
    out.push('…');
    out
}

struct Tabs {
    tabs: Vec<Terminal>,
    active: usize,
}

impl Tabs {
    fn term(&mut self) -> &mut Terminal {
        &mut self.tabs[self.active]
    }

    fn open(&mut self) {
        if self.tabs.len() >= TABS_MAX {
            self.term().push(Line::new(format!("bterm: at most {TABS_MAX} tabs"), Style::Error));
            return;
        }
        let cwd = self.tabs[self.active].cwd.clone();
        let mut t = Terminal::new(cwd);
        t.push(Line::new(format!("tab {}", self.tabs.len() + 1), Style::Dim));
        self.tabs.insert(self.active + 1, t);
        self.select(self.active + 1);
    }

    fn close(&mut self) -> bool {
        self.tabs.remove(self.active);
        if self.tabs.is_empty() {
            return false;
        }
        let at = self.active.min(self.tabs.len() - 1);
        self.select(at);
        true
    }

    fn select(&mut self, at: usize) {
        if at >= self.tabs.len() {
            return;
        }
        self.active = at;
        let cwd = self.tabs[at].cwd.clone();
        if env::set_current_dir(&cwd).is_err() {
            let t = self.term();
            t.push(Line::new(format!("bterm: {cwd} is gone; this tab now starts in /"), Style::Error));
            t.cwd = String::from("/");
            let _ = env::set_current_dir("/");
        }
    }

    fn step(&mut self, forward: bool) {
        let n = self.tabs.len();
        let at = if forward { (self.active + 1) % n } else { (self.active + n - 1) % n };
        self.select(at);
    }
}

fn tab_bar(tabs: &Tabs, cols: usize) -> String {
    let n = tabs.tabs.len();
    let width = (cols / n).max(4);
    let mut out = String::new();
    let mut used = 0;
    for (i, t) in tabs.tabs.iter().enumerate() {
        let w = if i + 1 == n { cols.saturating_sub(used) } else { width.min(cols.saturating_sub(used)) };
        if w == 0 {
            break;
        }
        let label = fit(&format!(" {} {}", i + 1, tab_title(&t.cwd)), w);
        out.push_str(if i == tabs.active { "\x1b[0;1;7m" } else { "\x1b[0;2;7m" });
        out.push_str(&label);
        used += w;
    }
    out.push_str("\x1b[0m\x1b[K\r\n");
    out
}

fn status_line(tabs: &Tabs, cols: usize) -> String {
    let t = &tabs.tabs[tabs.active];
    let state = if t.scroll > 0 { format!("scrollback -{}", t.scroll) } else { String::from("live") };
    let tab = if tabs.tabs.len() > 1 { format!("tab {}/{}  ", tabs.active + 1, tabs.tabs.len()) } else { String::new() };
    let left = format!(" bterm  {tab}{}  {} lines  exit {} ", t.cwd, t.lines.len(), t.last_status);
    let right = format!(" {state}  Ctrl-T new tab  Ctrl-D close ");
    let gap = cols.saturating_sub(left.chars().count() + right.chars().count());
    fit(&format!("{left}{}{right}", " ".repeat(gap)), cols)
}

fn draw(tabs: &Tabs, cols: usize, rows: usize) {
    let t = &tabs.tabs[tabs.active];
    let bar = tabs.tabs.len() > 1;
    let body = rows.saturating_sub(if bar { 3 } else { 2 });
    let end = t.lines.len().saturating_sub(t.scroll);
    let start = end.saturating_sub(body);
    let mut out = String::with_capacity(cols * rows * 2);
    out.push_str("\x1b[H");
    if bar {
        out.push_str(&tab_bar(tabs, cols));
    }
    for i in 0..body {
        let line = t.lines.get(start + i);
        let (text, style) = match line {
            Some(l) => (l.text.as_str(), l.style),
            None => ("", Style::Plain),
        };
        let shown: String = text.chars().take(cols).collect();
        out.push_str(match style {
            Style::Prompt => "\x1b[0;1;36m",
            Style::Error => "\x1b[0;31m",
            Style::Dim => "\x1b[0;2m",
            Style::Bold => "\x1b[0;1m",
            Style::Plain => "\x1b[0m",
        });
        out.push_str(&shown);
        let used = shown.chars().count();
        out.push_str("\x1b[0m");
        for _ in used..cols {
            out.push(' ');
        }
        out.push_str("\x1b[K\r\n");
    }
    out.push_str("\x1b[0m");
    let p = prompt(&t.cwd);
    let room = cols.saturating_sub(p.chars().count() + 2);
    let before = t.typed[..t.cursor].chars().count();
    let skip = before.saturating_sub(room);
    let typed: String = t.typed.chars().skip(skip).take(room).collect();
    out.push_str(&p);
    out.push(' ');
    out.push_str(&typed);
    let used = p.chars().count() + 1 + typed.chars().count();
    for _ in used..cols {
        out.push(' ');
    }
    out.push_str("\x1b[K\r\n");
    out.push_str("\x1b[0;7m");
    out.push_str(&status_line(tabs, cols));
    out.push_str("\x1b[0m");
    let col = (p.chars().count() + 1 + before - skip).min(cols - 1);
    out.push_str(&format!("\x1b[{};{}H", rows - 1, col + 1));
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.flush();
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let cwd = match args.first() {
        Some(dir) => dir.clone(),
        None => env::current_dir().map(|p| p.display().to_string()).unwrap_or_else(|_| String::from("/")),
    };
    let cwd = match std::fs::canonicalize(&cwd) {
        Ok(p) if p.is_dir() && env::set_current_dir(&p).is_ok() => p.display().to_string(),
        _ => {
            let mut stderr = std::io::stderr();
            let _ = writeln!(stderr, "bterm: {cwd}: not a folder");
            return std::process::ExitCode::from(1);
        }
    };
    let mut first = Terminal::new(cwd);
    first.push(Line::new("Bramble Terminal", Style::Bold));
    first.push(Line::new("Type a command and press Return. Up and Down recall earlier commands,", Style::Dim));
    first.push(Line::new("PageUp and PageDown scroll. Ctrl-T opens a tab, Ctrl-PageUp/PageDown", Style::Dim));
    first.push(Line::new("or Alt-1 to Alt-9 switch tabs, Ctrl-D on an empty line closes one.", Style::Dim));
    first.push(Line::new("", Style::Plain));
    let mut tabs = Tabs { tabs: vec![first], active: 0 };

    let saved = bramble_gui::term::raw();
    bramble_gui::term::enter_alt_screen();
    bramble_gui::term::clear_screen();
    let mut keys = bramble_gui::Keys::new();
    let mut shown = None;
    loop {
        let (cols, rows) = bramble_gui::term::size();
        let (cols, rows) = (cols.max(20), rows.max(4));
        if shown != Some((cols, rows)) {
            draw(&tabs, cols, rows);
            shown = Some((cols, rows));
        }
        let Some(key) = keys.read(200_000) else { continue };
        shown = None;
        let body = rows.saturating_sub(if tabs.tabs.len() > 1 { 3 } else { 2 });
        match key {
            bramble_gui::Key::Ctrl('t') => {
                tabs.open();
                continue;
            }
            bramble_gui::Key::CtrlPageDown | bramble_gui::Key::AltRight => {
                tabs.step(true);
                continue;
            }
            bramble_gui::Key::CtrlPageUp | bramble_gui::Key::AltLeft => {
                tabs.step(false);
                continue;
            }
            bramble_gui::Key::Alt(c @ '1'..='9') => {
                tabs.select(c as usize - '1' as usize);
                continue;
            }
            _ => {}
        }
        let term = tabs.term();
        match key {
            bramble_gui::Key::Ctrl('c') => {
                term.typed.clear();
                term.cursor = 0;
                term.push(Line::new("^C", Style::Dim));
            }
            bramble_gui::Key::Ctrl('d') if term.typed.is_empty() => {
                if !tabs.close() {
                    break;
                }
            }
            bramble_gui::Key::Ctrl('l') => term.lines.clear(),
            bramble_gui::Key::Ctrl('a') => term.cursor = 0,
            bramble_gui::Key::Ctrl('e') => term.cursor = term.typed.len(),
            bramble_gui::Key::Ctrl('k') => term.typed.truncate(term.cursor),
            bramble_gui::Key::Ctrl('u') => {
                term.typed.drain(..term.cursor);
                term.cursor = 0;
            }
            bramble_gui::Key::Ctrl('w') => {
                let start = {
                    let mut at = term.cursor;
                    let before = &term.typed[..at];
                    let trimmed = before.trim_end();
                    at = trimmed.len();
                    while at > 0 && !trimmed[..at].ends_with(' ') {
                        at -= trimmed[..at].chars().last().map_or(0, |c| c.len_utf8());
                    }
                    at
                };
                term.typed.drain(start..term.cursor);
                term.cursor = start;
            }
            bramble_gui::Key::Enter => {
                let command = term.typed.trim().to_string();
                term.typed.clear();
                term.cursor = 0;
                term.browse = None;
                if command == "cd" || command.starts_with("cd ") {
                    let target = command.strip_prefix("cd").unwrap_or("").trim();
                    let target = if target.is_empty() {
                        env::var("HOME").unwrap_or_else(|_| String::from("/"))
                    } else {
                        target.to_string()
                    };
                    let path = if target.starts_with('/') { std::path::PathBuf::from(&target) } else { std::path::Path::new(&term.cwd).join(&target) };
                    term.push(Line::new(format!("{} cd {}", prompt(&term.cwd), target), Style::Prompt));
                    let moved = std::fs::canonicalize(&path).and_then(|p| {
                        if !p.is_dir() {
                            return Err(std::io::Error::other("Not a directory"));
                        }
                        env::set_current_dir(&p)?;
                        Ok(p)
                    });
                    match moved {
                        Ok(p) => {
                            term.cwd = p.display().to_string();
                            term.last_status = 0;
                        }
                        Err(e) => {
                            term.push(Line::new(format!("cd: {target}: {e}"), Style::Error));
                            term.last_status = 1;
                        }
                    }
                    continue;
                }
                if command == "exit" {
                    if !tabs.close() {
                        break;
                    }
                    continue;
                }
                if command == "clear" {
                    term.lines.clear();
                    term.last_status = 0;
                    continue;
                }
                if command.is_empty() {
                    term.push(Line::new(prompt(&term.cwd), Style::Prompt));
                    continue;
                }
                term.remember();
                term.run(&command);
            }
            bramble_gui::Key::Backspace => term.backspace(),
            bramble_gui::Key::Delete => term.delete(),
            bramble_gui::Key::Left => term.left(),
            bramble_gui::Key::Right => term.right(),
            bramble_gui::Key::Home => term.cursor = 0,
            bramble_gui::Key::End => term.cursor = term.typed.len(),
            bramble_gui::Key::Up => term.recall(true),
            bramble_gui::Key::Down => term.recall(false),
            bramble_gui::Key::Alt('b') => term.word_left(),
            bramble_gui::Key::Alt('f') => term.word_right(),
            bramble_gui::Key::PageUp => term.scroll = (term.scroll + body).min(term.lines.len().saturating_sub(1)),
            bramble_gui::Key::PageDown => term.scroll = term.scroll.saturating_sub(body),
            bramble_gui::Key::Tab => {
                let start = term.typed[..term.cursor].rfind(' ').map_or(0, |i| i + 1);
                let word = term.typed[start..term.cursor].to_string();
                let (dir, prefix) = match word.rfind('/') {
                    Some(i) => (&word[..=i], &word[i + 1..]),
                    None => ("", word.as_str()),
                };
                let base = if dir.starts_with('/') {
                    std::path::PathBuf::from(dir)
                } else {
                    std::path::Path::new(&term.cwd).join(dir)
                };
                let mut names: Vec<String> = match std::fs::read_dir(&base) {
                    Ok(entries) => entries
                        .filter_map(|e| e.ok())
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .filter(|n| n.starts_with(prefix))
                        .collect(),
                    Err(_) => Vec::new(),
                };
                names.sort();
                match names.len() {
                    0 => {}
                    1 => {
                        let mut name = names[0].clone();
                        if base.join(&name).is_dir() {
                            name.push('/');
                        }
                        term.typed.replace_range(start..term.cursor, &format!("{dir}{name}"));
                        term.cursor = start + dir.len() + name.len();
                    }
                    _ => {
                        let common = names.iter().skip(1).fold(names[0].clone(), |acc, n| {
                            acc.chars().zip(n.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a).collect()
                        });
                        if common.len() > prefix.len() {
                            term.typed.replace_range(start..term.cursor, &format!("{dir}{common}"));
                            term.cursor = start + dir.len() + common.len();
                        } else {
                            term.push(Line::new(names.join("  "), Style::Dim));
                        }
                    }
                }
            }
            bramble_gui::Key::Char(c) => term.insert(c),
            _ => {}
        }
    }
    bramble_gui::term::leave_alt_screen();
    if let Some(saved) = saved {
        bramble_gui::term::restore(&saved);
    }
    std::process::ExitCode::SUCCESS
}
