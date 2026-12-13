//! Archive Utility — Bramble's answer to the macOS Archive Utility.
//!
//! Double-click a ZIP, tar or gzip file in Files and it opens here: the archive is
//! unpacked into a folder of its own beside the original (or, for a single squeezed
//! file, next to it), and the window shows what the extractor is doing as it works.
//! Launched from the Launchpad it lists the archives in your home folders instead.
//!
//! The heavy lifting belongs to the archive tools published with `pkg` — bsdunzip or
//! unzip for ZIP, bsdtar or tar for tar and the formats libarchive reads, gzip for a
//! single file — so no format is reimplemented here. A folder that already exists is
//! never touched: extraction refuses rather than merging or overwriting.
//!
//! ```text
//! archive.app                     lists the archives in your home folders
//! archive.app ARCHIVE             extracts ARCHIVE (what a double-click in Files does)
//! archive.app --extract A [DEST]  extracts without a window, for scripts and tests
//! ```
//!
//! Permissions: home, drives, window.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bramble_gui::sys::syscall;
use bramble_gui::ui::{self, Fonts, Rect, rounded};
use bramble_gui::window::{self, CMD, Event, Key, Window};
use bramble_gui::{Screen, rgb};

const WINDOW_W: i32 = 470;
const WINDOW_H: i32 = 352;
const LOG_MAX: usize = 500;
const ROW_H: f32 = 46.0;
const GREEN: u32 = rgb(48, 164, 80);
const RED: u32 = rgb(226, 62, 52);
const PANEL: u32 = rgb(26, 28, 32);
const PANEL_TEXT: u32 = rgb(222, 224, 228);
const DESK_OPEN: u64 = 1038;
const PACKAGES: &str = "/System/Applications/packages.app";
const POLL: Duration = Duration::from_secs(1);

/// The extensions Files offers this app for; they must match the manifest's `opens`.
const OPEN: [&str; 12] = ["zip", "tar", "gz", "tgz", "tz", "cpio", "7z", "iso", "rar", "cab", "lha", "warc"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Zip,
    /// Anything bsdtar or tar reads: tar, tar.gz, cpio, 7z, ISO, RAR and the rest.
    Archive,
    /// One file squeezed with gzip — which could still turn out to be a squeezed tar.
    Gz,
}

fn ext(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

fn kind_of(path: &Path) -> Option<Kind> {
    match ext(path).as_str() {
        "zip" => Some(Kind::Zip),
        "gz" => Some(Kind::Gz),
        "tar" | "tgz" | "tz" | "cpio" | "7z" | "iso" | "rar" | "cab" | "lha" | "warc" => Some(Kind::Archive),
        _ => None,
    }
}

fn kind_name(path: &Path) -> String {
    match ext(path).as_str() {
        "zip" => String::from("ZIP archive"),
        "tar" => String::from("tar archive"),
        "tgz" | "tz" => String::from("compressed tar archive"),
        "gz" => String::from("gzip file"),
        "cpio" => String::from("cpio archive"),
        "7z" => String::from("7-Zip archive"),
        "iso" => String::from("ISO 9660 image"),
        "rar" => String::from("RAR archive"),
        "cab" => String::from("Cabinet archive"),
        "lha" => String::from("LHA archive"),
        "warc" => String::from("WARC archive"),
        _ => String::from("archive"),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

fn human(n: u64) -> String {
    match n {
        0..1000 => format!("{n} bytes"),
        1000..1_000_000 => format!("{:.0} KB", n as f64 / 1000.0),
        _ => format!("{:.1} MB", n as f64 / 1_000_000.0),
    }
}

/// The tools live where pkg puts them: /Packages first (that is what `pkg install`
/// writes and what pkg verifies), then /Applications.
fn tool(name: &str) -> Option<PathBuf> {
    ["/Packages", "/Applications"].iter().map(|dir| Path::new(dir).join(format!("{name}.app"))).find(|p| p.is_file())
}

struct Failure {
    text: String,
    need: Option<&'static str>,
}

impl From<String> for Failure {
    fn from(text: String) -> Self {
        Self { text, need: None }
    }
}

fn zip_tool() -> Result<(&'static str, PathBuf), Failure> {
    tool("bsdunzip").map(|p| ("bsdunzip", p)).or_else(|| tool("unzip").map(|p| ("unzip", p))).ok_or_else(|| Failure {
        text: String::from(if tool("zip").is_some() {
            "zip only makes archives; opening one needs bsdunzip — in Terminal run: pkg install bsdunzip"
        } else {
            "no ZIP extractor is installed — in Terminal run: pkg install bsdunzip"
        }),
        need: Some("bsdunzip"),
    })
}

fn tar_tool(path: &Path) -> Result<(&'static str, PathBuf), Failure> {
    if let Some(p) = tool("bsdtar") {
        return Ok(("bsdtar", p));
    }
    // GNU tar cannot decompress (tar -z needs a shell that never runs the compressor),
    // so it is only a fallback for a plain .tar.
    if ext(path) == "tar" && let Some(p) = tool("tar") {
        return Ok(("tar", p));
    }
    Err(Failure { text: String::from("bsdtar is not installed — in Terminal run: pkg install bsdtar (it reads tar, tar.gz, cpio, 7-Zip, ISO, RAR and the rest)"), need: Some("bsdtar") })
}

/// The name a ZIP or tar lands in: the file's name without its archive suffix.
fn stem(path: &Path) -> String {
    let name = file_name(path);
    let lower = name.to_ascii_lowercase();
    let keep = if lower.ends_with(".tar.gz") {
        name.len() - 7
    } else {
        name.rsplit_once('.').map(|(head, _)| head.len()).unwrap_or(name.len())
    };
    let stem = &name[..keep];
    if stem.is_empty() { name } else { stem.to_string() }
}

fn abs(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|dir| dir.join(path)).unwrap_or_else(|_| path.to_path_buf())
    }
}

struct Plan {
    tool: PathBuf,
    name: &'static str,
    args: Vec<String>,
    /// The fresh folder the extractor runs in and fills; None for a single gzip file.
    work: Option<PathBuf>,
    /// The single output file of a gzip member; None otherwise.
    out: Option<PathBuf>,
    what: String,
}

fn plan_for(path: &Path, dest: Option<&Path>) -> Result<Plan, Failure> {
    let kind = kind_of(path).ok_or_else(|| format!("{} is not an archive this utility knows ({} )", path.display(), OPEN.join(", ")))?;
    let file = abs(path);
    if !file.is_file() {
        return Err(format!("{} does not exist", path.display()).into());
    }
    let shown = file.to_string_lossy().into_owned();
    match kind {
        Kind::Zip => {
            let (name, tool) = zip_tool()?;
            let work = dest.map(Path::to_path_buf).unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).join(stem(path)));
            Ok(Plan { tool, name, args: vec!["-o".into(), shown], work: Some(work), out: None, what: kind_name(path) })
        }
        Kind::Archive => {
            let (name, tool) = tar_tool(path)?;
            let work = dest.map(Path::to_path_buf).unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).join(stem(path)));
            Ok(Plan { tool, name, args: vec!["-x".into(), "-v".into(), "-f".into(), shown], work: Some(work), out: None, what: kind_name(path) })
        }
        Kind::Gz => {
            // A .gz is either a squeezed tar or a squeezed single file. gzip can tell
            // them apart; without gzip, bsdtar still reads the tar one.
            let tarball = match tool("gzip") {
                Some(gzip) => sniff_tarball(&gzip, &file)?,
                None => false,
            };
            if tarball || tool("gzip").is_none() {
                let (name, tool) = tar_tool(path)?;
                let work = dest.map(Path::to_path_buf).unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).join(stem(path)));
                let what = if ext(path) == "gz" { String::from("compressed tar archive") } else { kind_name(path) };
                return Ok(Plan { tool, name, args: vec!["-x".into(), "-v".into(), "-f".into(), shown], work: Some(work), out: None, what });
            }
            let gzip = tool("gzip").expect("gzip was just found");
            let out = match dest {
                Some(d) if d.is_dir() => d.join(stem(path)),
                Some(d) => d.to_path_buf(),
                None => path.parent().unwrap_or(Path::new(".")).join(stem(path)),
            };
            Ok(Plan { tool: gzip, name: "gzip", args: vec!["-d".into(), "-c".into(), shown], work: None, out: Some(out), what: String::from("gzip file") })
        }
    }
}

/// Read a little of a .gz through gzip and look for the tar magic at offset 257.
fn sniff_tarball(gzip: &Path, file: &Path) -> Result<bool, String> {
    let mut child = Command::new(gzip)
        .args(["-d", "-c", &file.to_string_lossy()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run gzip: {e}"))?;
    let mut head = [0u8; 512];
    let mut got = 0;
    if let Some(mut out) = child.stdout.take() {
        while got < head.len() {
            match out.read(&mut head[got..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => got += n,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Ok(got >= 262 && &head[257..262] == b"ustar")
}

enum Msg {
    Line(String),
    Bytes(u64),
    Eof,
}

/// Create the destination, start the extractor and stream its output. The child is
/// handed back so the caller can kill it; the worker threads only ever send messages.
fn start(plan: &Plan, tx: &Sender<Msg>) -> Result<Arc<Mutex<Option<Child>>>, String> {
    if let Some(work) = &plan.work {
        fs::create_dir(work).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!("{} already exists — move it away or delete it first, then try again", work.display())
            } else {
                format!("cannot create {}: {e}", work.display())
            }
        })?;
    }
    if let Some(out) = &plan.out
        && out.exists()
    {
        return Err(format!("{} already exists — move it away or delete it first, then try again", out.display()));
    }
    let cwd = plan.work.clone().or_else(|| plan.out.as_ref().and_then(|o| o.parent().map(Path::to_path_buf)));
    // The extractors write relative to their working directory, so run them from the
    // destination whatever the spawn path decides about current_dir.
    let saved = std::env::current_dir().ok();
    if let Some(dir) = &cwd {
        let _ = std::env::set_current_dir(dir);
    }
    let mut cmd = Command::new(&plan.tool);
    cmd.args(&plan.args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = &cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().map_err(|e| format!("cannot run {}: {e}", plan.tool.display()))?;
    if let Some(dir) = saved {
        let _ = std::env::set_current_dir(dir);
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child = Arc::new(Mutex::new(Some(child)));

    let mut workers = Vec::new();
    if let Some(stderr) = stderr {
        let tx = tx.clone();
        workers.push(thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = line.trim_end().to_string();
                        if !line.is_empty() {
                            let _ = tx.send(Msg::Line(line));
                        }
                    }
                }
            }
        }));
    }
    if let Some(mut stdout) = stdout {
        let tx = tx.clone();
        let out = plan.out.clone();
        workers.push(thread::spawn(move || {
            match out {
                None => {
                    let mut reader = std::io::BufReader::new(stdout);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let line = line.trim_end().to_string();
                                if !line.is_empty() {
                                    let _ = tx.send(Msg::Line(line));
                                }
                            }
                        }
                    }
                }
                Some(path) => {
                    let mut file = match fs::File::create(&path) {
                        Ok(f) => f,
                        Err(e) => {
                            let _ = tx.send(Msg::Line(format!("cannot write {}: {e}", path.display())));
                            return;
                        }
                    };
                    let mut buf = [0u8; 16384];
                    let mut total = 0u64;
                    let mut seen = Instant::now();
                    loop {
                        match stdout.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                total += n as u64;
                                if file.write_all(&buf[..n]).is_err() {
                                    let _ = tx.send(Msg::Line(format!("cannot write to {}", path.display())));
                                    return;
                                }
                                if seen.elapsed() >= Duration::from_millis(150) {
                                    let _ = tx.send(Msg::Bytes(total));
                                    seen = Instant::now();
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let _ = tx.send(Msg::Bytes(total));
                    let _ = file.flush();
                }
            }
        }));
    }
    let tx = tx.clone();
    thread::spawn(move || {
        for worker in workers {
            let _ = worker.join();
        }
        let _ = tx.send(Msg::Eof);
    });
    Ok(child)
}

fn usage() {
    println!("usage: archive.app [ARCHIVE]");
    println!("       archive.app --extract ARCHIVE [DEST]");
    println!("extracts ZIP, tar, gzip and the formats bsdtar reads, using the tools pkg installs");
}

fn extract_headless(args: &[String]) -> std::process::ExitCode {
    let Some(file) = args.first() else {
        usage();
        return std::process::ExitCode::from(2);
    };
    let dest: Option<&Path> = args.get(1).map(|s| s.as_str()).map(Path::new);
    let path = Path::new(file);
    let plan = match plan_for(path, dest) {
        Ok(plan) => plan,
        Err(e) => {
            println!("archive: {}", e.text);
            return std::process::ExitCode::from(1);
        }
    };
    println!("archive: extracting {} with {}", path.display(), plan.name);
    let (tx, rx) = mpsc::channel();
    let child = match start(&plan, &tx) {
        Ok(child) => child,
        Err(e) => {
            println!("archive: {e}");
            return std::process::ExitCode::from(1);
        }
    };
    let code = loop {
        match rx.recv() {
            Ok(Msg::Line(line)) => println!("archive: {line}"),
            Ok(Msg::Bytes(_)) => {}
            Ok(Msg::Eof) => {
                let mut guard = child.lock().unwrap_or_else(|e| e.into_inner());
                break guard.take().and_then(|mut c| c.wait().ok()).map(|s| if s.success() { 0 } else { 1 });
            }
            Err(_) => break Some(1),
        }
    };
    match code {
        Some(0) => {
            println!("archive: done");
            std::process::ExitCode::SUCCESS
        }
        Some(c) => {
            println!("archive: the extractor ended with {c}");
            std::process::ExitCode::from(1)
        }
        None => std::process::ExitCode::from(1),
    }
}

#[derive(PartialEq)]
enum State {
    Running,
    Done,
    Failed,
    Cancelled,
}

struct Job {
    path: PathBuf,
    what: String,
    state: State,
    error: String,
    via: String,
    dest: PathBuf,
    single: bool,
    child: Arc<Mutex<Option<Child>>>,
    rx: Receiver<Msg>,
    cancel_asked: bool,
    lost: bool,
    bytes: u64,
    started: Instant,
    log: Vec<String>,
    need: Option<&'static str>,
}

impl Job {
    fn failed(path: &Path, what: String, error: String) -> Self {
        let (_tx, rx) = mpsc::channel();
        Self {
            path: path.to_path_buf(),
            what,
            state: State::Failed,
            error: error.clone(),
            via: String::new(),
            dest: PathBuf::new(),
            single: false,
            child: Arc::new(Mutex::new(None)),
            rx,
            cancel_asked: false,
            lost: false,
            bytes: 0,
            started: Instant::now(),
            log: vec![error],
            need: None,
        }
    }

    fn running(path: &Path, plan: Plan, child: Arc<Mutex<Option<Child>>>, rx: Receiver<Msg>) -> Self {
        Self {
            path: path.to_path_buf(),
            what: plan.what,
            state: State::Running,
            error: String::new(),
            via: plan.name.to_string(),
            dest: plan.work.clone().or_else(|| plan.out.clone()).unwrap_or_default(),
            single: plan.out.is_some(),
            child,
            rx,
            cancel_asked: false,
            lost: false,
            bytes: 0,
            started: Instant::now(),
            log: Vec::new(),
            need: None,
        }
    }
}

fn label(path: &Path) -> String {
    if ext(path) == "zip" {
        return String::from("ZIP");
    }
    let name = file_name(path);
    let suffix = name.strip_prefix(stem(path).as_str()).unwrap_or("").trim_start_matches('.');
    if suffix.is_empty() { ext(path) } else { suffix.to_string() }
}

fn new_job(path: &Path) -> Job {
    match plan_for(path, None) {
        Err(Failure { need: Some(need), .. }) => {
            println!("archive: {} needs {need}", path.display());
            let mut job = Job { need: Some(need), ..Job::failed(path, kind_name(path), format!("Archive Utility needs {need} to open {} files", label(path))) };
            job.log = vec![format!("Waiting for {need}: open Packages and click Install.")];
            job
        }
        Err(e) => Job::failed(path, kind_name(path), e.text),
        Ok(plan) => {
            let (tx, rx) = mpsc::channel();
            match start(&plan, &tx) {
                Ok(child) => Job::running(path, plan, child, rx),
                Err(e) => Job::failed(path, plan.what, e),
            }
        }
    }
}

fn cancel(job: &mut Job) {
    job.cancel_asked = true;
    let mut guard = job.child.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(child) = guard.as_mut() {
        let _ = child.kill();
    }
}

fn open_packages(job: &mut Job) {
    let Some(need) = job.need else { return };
    let url = format!("open:--show={need}\t{PACKAGES}");
    if syscall(DESK_OPEN, url.as_ptr() as u64, url.len() as u64, 0, 0) == 0 {
        println!("archive: asked Packages to show {need}");
    } else {
        push_log(&mut job.log, String::from("Packages could not be opened from here. Open it from Launchpad."));
    }
}

fn arrived(app: &mut App) {
    let Some(job) = app.job.as_ref().filter(|j| j.state == State::Failed) else { return };
    let Some(need) = job.need else { return };
    let ready = if need == "bsdunzip" { zip_tool().is_ok() } else { tar_tool(&job.path).is_ok() };
    if ready {
        println!("archive: {need} is installed now; opening {}", job.path.display());
        let path = job.path.clone();
        app.log_scroll = 0;
        app.job = Some(new_job(&path));
    }
}

fn push_log(log: &mut Vec<String>, line: String) {
    log.push(line);
    if log.len() > LOG_MAX {
        let drop = log.len() - LOG_MAX;
        log.drain(0..drop);
    }
}

struct Entry {
    path: PathBuf,
    name: String,
    what: String,
    where_: String,
    size: u64,
}

fn home_archives() -> Vec<Entry> {
    let Some(home) = std::env::var_os("HOME") else { return Vec::new() };
    let home = PathBuf::from(home);
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for dir in ["Desktop", "Downloads", "Documents", ""] {
        let root = if dir.is_empty() { home.clone() } else { home.join(dir) };
        let Ok(entries) = fs::read_dir(&root) else { continue };
        let mut rows: Vec<Entry> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file() && kind_of(p).is_some() && seen.insert(p.clone()))
            .map(|p| Entry {
                name: file_name(&p),
                what: kind_name(&p),
                where_: p.parent().map(|d| d.display().to_string()).unwrap_or_default(),
                size: fs::metadata(&p).map(|m| m.len()).unwrap_or(0),
                path: p,
            })
            .collect();
        rows.sort_by_key(|a| a.name.to_lowercase());
        items.extend(rows);
    }
    items
}

struct App {
    queue: VecDeque<PathBuf>,
    job: Option<Job>,
    browse: Vec<Entry>,
    browse_scroll: i32,
    log_scroll: i32,
    hover: Option<(i32, i32)>,
    last_code: i32,
    polled: Instant,
}

impl App {
    fn start_queued(&mut self) {
        if self.job.as_ref().is_some_and(|j| j.state == State::Running) {
            return;
        }
        if let Some(next) = self.queue.pop_front() {
            self.log_scroll = 0;
            self.job = Some(new_job(&next));
        }
    }
}

fn drain(app: &mut App) {
    let Some(job) = app.job.as_mut() else { return };
    if job.state != State::Running {
        return;
    }
    let mut eof = false;
    loop {
        match job.rx.try_recv() {
            Ok(Msg::Line(line)) => push_log(&mut job.log, line),
            Ok(Msg::Bytes(n)) => job.bytes = n,
            Ok(Msg::Eof) => {
                eof = true;
                break;
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                job.lost = true;
                eof = true;
                break;
            }
        }
    }
    if eof {
        let code = {
            let mut guard = job.child.lock().unwrap_or_else(|e| e.into_inner());
            guard.take().and_then(|mut c| c.wait().ok()).map(|s| if s.success() { 0 } else { 1 })
        };
        job.state = if code == Some(0) {
            State::Done
        } else if job.cancel_asked {
            State::Cancelled
        } else {
            State::Failed
        };
        app.last_code = if job.state == State::Done || job.state == State::Cancelled { 0 } else { 1 };
        if job.state == State::Failed {
            job.error = match code {
                Some(c) => format!("the extractor ({}) ended with code {c}", job.via),
                None if job.lost => String::from("the extractor stopped unexpectedly"),
                None => String::from("the extractor could not be waited for"),
            };
            push_log(&mut job.log, job.error.clone());
        }
    }
    if job.state != State::Running && !app.queue.is_empty() {
        let next = app.queue.pop_front().expect("the queue was just checked");
        app.log_scroll = 0;
        app.job = Some(new_job(&next));
    }
}

fn button_rect(win: &Window, app: &App) -> Option<Rect> {
    let running = app.job.as_ref().is_some_and(|j| j.state == State::Running);
    if app.job.is_none() && !running {
        return None;
    }
    let (w, h) = (win.px(84.0), win.px(28.0));
    Some(Rect::new(win.screen.w - w - win.px(16.0), win.screen.h - h - win.px(14.0), w, h))
}

fn packages_rect(win: &Window, app: &App) -> Option<Rect> {
    if !app.job.as_ref().is_some_and(|j| j.state == State::Failed && j.need.is_some()) {
        return None;
    }
    let btn = button_rect(win, app)?;
    let w = win.px(120.0);
    Some(Rect::new(btn.x - w - win.px(8.0), btn.y, w, btn.h))
}

fn handle(app: &mut App, win: &mut Window, e: Event) -> bool {
    match e {
        Event::Close => return false,
        Event::Open => {
            while let Some(p) = window::opened() {
                app.queue.push_back(PathBuf::from(p));
            }
            app.start_queued();
        }
        Event::Key { key, mods } => {
            let cmd = mods & CMD != 0;
            match key {
                Key::Char('w') if cmd => return false,
                Key::Char('q') if cmd => return false,
                Key::Esc => {
                    if let Some(job) = app.job.as_mut().filter(|j| j.state == State::Running) {
                        cancel(job);
                    } else {
                        return false;
                    }
                }
                Key::Enter if app.job.as_ref().is_some_and(|j| j.state == State::Failed && j.need.is_some()) => {
                    if let Some(job) = app.job.as_mut() {
                        open_packages(job);
                    }
                }
                Key::Enter | Key::Char(' ') if app.job.as_ref().is_some_and(|j| j.state != State::Running) => return false,
                _ => {}
            }
        }
        Event::Down { x, y, .. } => {
            if packages_rect(win, app).is_some_and(|r| r.contains(x, y)) {
                if let Some(job) = app.job.as_mut() {
                    open_packages(job);
                }
                return true;
            }
            if let Some(btn) = button_rect(win, app)
                && btn.contains(x, y)
            {
                if app.job.as_ref().is_some_and(|j| j.state == State::Running) {
                    if let Some(job) = app.job.as_mut() {
                        cancel(job);
                    }
                } else if app.job.is_some() {
                    return false;
                }
                return true;
            }
            if app.job.is_none() && app.queue.is_empty() {
                let top = win.px(76.0);
                let row = win.px(ROW_H);
                if y >= top {
                    let i = (y - top + app.browse_scroll) / row;
                    if i >= 0 && (i as usize) < app.browse.len() {
                        let path = app.browse[i as usize].path.clone();
                        app.browse_scroll = 0;
                        app.job = Some(new_job(&path));
                    }
                }
            }
        }
        Event::Move { x, y, .. } => app.hover = Some((x, y)),
        Event::Wheel { dy, .. } => {
            if app.job.is_some() {
                let max = job_log_max(app, win);
                app.log_scroll = (app.log_scroll - dy * 3).clamp(0, max);
            } else {
                let content = app.browse.len() as i32 * win.px(ROW_H);
                let max = (content - (win.screen.h - win.px(76.0))).max(0);
                app.browse_scroll = (app.browse_scroll - dy * win.px(30.0)).clamp(0, max);
            }
        }
        Event::Resize { .. } => {}
        _ => {}
    }
    true
}

fn job_log_max(app: &App, win: &Window) -> i32 {
    let lines = app.job.as_ref().map_or(0, |j| j.log.len()) as i32;
    let visible = (win.screen.h - win.px(122.0) - win.px(52.0) - win.px(16.0)) / win.px(14.0);
    (lines - visible).max(0)
}

/// The little parcel-with-a-zipper mark, drawn rather than embedded.
fn draw_mark(s: &mut Screen, x: i32, y: i32, size: i32) {
    let u = size as f32 / 40.0;
    rounded(s, Rect::new(x, y, size, size), 9.0 * u, rgb(212, 212, 220));
    rounded(s, Rect::new(x + 1, y + 1, size - 2, size - 2), 9.0 * u - 1.0, rgb(252, 252, 254));
    let seam = (1.5 * u).max(1.0) as i32;
    s.fill(x + size / 8, y + size * 38 / 100, size - size / 4, seam, rgb(222, 222, 228));
    let tw = (size / 6).max(3);
    let tx = x + (size - tw) / 2;
    s.fill(tx, y + size / 8, tw, size - size / 4, rgb(70, 110, 220));
    let mut ty = y + size / 5;
    let mut i = 0;
    while ty < y + size - size / 4 {
        s.fill(tx - tw / 3 + (i % 2) * (tw * 2 / 3), ty, (tw * 2 / 3).max(2), (size / 14).max(2), rgb(240, 244, 255));
        ty += size / 7;
        i += 1;
    }
    rounded(s, Rect::new(x + size / 2 - size / 8, y + size - size / 3, size / 4, size / 4), 2.0 * u, rgb(40, 70, 170));
}

fn status_of(job: &Job, t: &ui::Theme) -> (String, u32, String) {
    let name = file_name(&job.path);
    match job.state {
        State::Running => (
            format!("Opening \u{201C}{name}\u{201D}\u{2026}"),
            t.text,
            if job.single { format!("decompressing with {} — {}", job.via, human(job.bytes)) } else { format!("with {}", job.via) },
        ),
        State::Done => (
            format!("Done — {} {}", if job.single { "wrote" } else { "unpacked into" }, job.dest.display()),
            GREEN,
            format!("{} — {}", job.what, human(fs::metadata(&job.path).map(|m| m.len()).unwrap_or(0))),
        ),
        State::Failed if job.need.is_some() => (job.error.clone(), t.text, String::from("Install it with Packages and the archive opens here straight away.")),
        State::Failed => (format!("Could not open \u{201C}{name}\u{201D}"), RED, job.error.clone()),
        State::Cancelled => (format!("Cancelled \u{201C}{name}\u{201D}"), t.dim, String::new()),
    }
}

fn draw(win: &mut Window, fonts: &mut Fonts, app: &App) {
    let t = ui::theme();
    let btn = button_rect(win, app);
    let packages = packages_rect(win, app);
    let (sw, sh) = (win.screen.w, win.screen.h);
    let u = win.scale;
    let px = |p: f32| (p * u + 0.5) as i32;
    let s = &mut win.screen;
    s.fill(0, 0, sw, sh, t.window);

    draw_mark(s, px(14.0), px(12.0), px(40.0));
    s.text(&mut fonts.bold, px(66.0), px(30.0), 13.5, "Archive Utility", t.text);
    let subtitle = match &app.job {
        Some(job) => format!("{} — {}", file_name(&job.path), job.what),
        None if app.browse.is_empty() => String::from("nothing to open yet"),
        None => format!("{} in your home folders", if app.browse.len() == 1 { "an archive" } else { "archives" }),
    };
    s.text(&mut fonts.regular, px(66.0), px(48.0), 10.5, &subtitle, t.dim);
    s.fill(0, px(64.0), sw, 1, t.line);

    if let Some(job) = &app.job {
        let (status, color, detail) = status_of(job, t);
        let status = ui::wrap(&fonts.bold, 12.0, &status, sw - px(32.0)).into_iter().next().unwrap_or_default();
        s.text(&mut fonts.bold, px(16.0), px(86.0), 12.0, &status, color);
        let detail = ui::wrap(&fonts.regular, 10.5, &detail, sw - px(32.0)).into_iter().next().unwrap_or_default();
        s.text(&mut fonts.regular, px(16.0), px(103.0), 10.5, &detail, t.dim);

        // The bar: a shimmer while the extractor works, full when it is done.
        let bar = Rect::new(px(16.0), px(112.0), sw - px(32.0), px(6.0));
        rounded(s, bar, bar.h as f32 / 2.0, t.line);
        if job.state == State::Running {
            let span = bar.w + px(60.0);
            let head = ((job.started.elapsed().as_millis() * span as u128 / 1600) as i32) % span - px(60.0);
            let x0 = (bar.x + head).max(bar.x);
            let x1 = (bar.x + head + px(60.0)).min(bar.x + bar.w);
            if x1 > x0 {
                rounded(s, Rect::new(x0, bar.y, x1 - x0, bar.h), bar.h as f32 / 2.0, t.accent);
            }
        } else if job.state == State::Done {
            rounded(s, bar, bar.h as f32 / 2.0, GREEN);
        }

        // The log: what the extractor said, newest at the bottom.
        let panel = Rect::new(px(16.0), px(128.0), sw - px(32.0), sh - px(128.0) - px(52.0));
        rounded(s, panel, 6.0, PANEL);
        let line_h = px(14.0);
        let visible = (panel.h - px(16.0)) / line_h;
        let start = job.log.len().saturating_sub(visible as usize + app.log_scroll as usize);
        let mut y = panel.y + px(8.0) + line_h - px(3.0);
        for line in job.log.iter().skip(start).take(visible as usize) {
            let line = ui::wrap(&fonts.mono, 10.0, line, panel.w - px(16.0)).into_iter().next().unwrap_or_default();
            s.text(&mut fonts.mono, panel.x + px(8.0), y, 10.0, &line, PANEL_TEXT);
            y += line_h;
        }

        if let Some(btn) = btn {
            let label = if job.state == State::Running { "Cancel" } else { "Close" };
            rounded(s, btn, 6.0, t.line);
            ui::button(s, fonts, btn.inset(1), label, 11.5, t.button, t.text, 5.0);
        }
        if let Some(r) = packages {
            ui::button(s, fonts, r, "Open Packages", 11.5, t.accent, t.accent_text, 6.0);
        }
        return;
    }

    if !app.browse.is_empty() {
        let top = px(76.0);
        let row = px(ROW_H);
        let start = (app.browse_scroll / row).max(0) as usize;
        let rows = (sh - top) / row + 2;
        for (i, entry) in app.browse.iter().skip(start).take(rows as usize).enumerate() {
            let i = start + i;
            let y = top + i as i32 * row - app.browse_scroll;
            if y + row < top || y > sh {
                continue;
            }
            let rect = Rect::new(px(12.0), y, sw - px(24.0), row - px(6.0));
            if app.hover.is_some_and(|(hx, hy)| rect.contains(hx, hy)) {
                rounded(s, rect, 6.0, t.button_hi);
            }
            s.text(&mut fonts.regular, rect.x + px(10.0), y + px(19.0), 12.0, &entry.name, t.text);
            let detail = format!("{} — {} — {}", entry.what, entry.where_, human(entry.size));
            let detail = ui::wrap(&fonts.regular, 10.0, &detail, rect.w - px(20.0)).into_iter().next().unwrap_or_default();
            s.text(&mut fonts.regular, rect.x + px(10.0), y + px(35.0), 10.0, &detail, t.dim);
        }
        return;
    }

    let hint = String::from(
        "No archives in your home folders yet.\n\nOpen one from Files — double-click a .zip, .tar, .gz \u{2026} and it opens here — or from Terminal:\n\n    archive.app FILE"
    );
    let mut y = px(96.0);
    for line in hint.split('\n') {
        if line.is_empty() {
            y += px(8.0);
            continue;
        }
        for part in ui::wrap(&fonts.regular, 11.5, line, sw - px(48.0)) {
            s.text(&mut fonts.regular, px(24.0), y, 11.5, &part, if line.starts_with("    ") { t.dim } else { t.text });
            y += px(17.0);
        }
    }
}

fn gui(start: Option<PathBuf>) -> std::process::ExitCode {
    let mut app = App { queue: VecDeque::new(), job: None, browse: Vec::new(), browse_scroll: 0, log_scroll: 0, hover: None, last_code: 0, polled: Instant::now() };
    let fallback = start.clone();
    match start {
        Some(path) => app.queue.push_back(path),
        None => app.browse = home_archives(),
    }
    app.start_queued();
    let mut win = match Window::open("Archive Utility", WINDOW_W, WINDOW_H) {
        Ok(win) => win,
        Err(e) => {
            // No desktop to show a window to (a headless boot, a bare serial line):
            // an archive given on the command line is still worth extracting.
            if let Some(path) = fallback {
                eprintln!("archive: cannot open a window ({e}); extracting without one");
                return extract_headless(&[path.to_string_lossy().into_owned()]);
            }
            eprintln!("archive: cannot open a window ({e}); run it from the desktop");
            return std::process::ExitCode::from(1);
        }
    };
    let Some(mut fonts) = Fonts::system() else {
        eprintln!("archive: cannot load the system fonts");
        return std::process::ExitCode::from(1);
    };
    ui::sync_appearance();
    draw(&mut win, &mut fonts, &app);
    win.present();
    while win.open {
        let busy = app.job.as_ref().is_some_and(|j| j.state == State::Running);
        let event = win.next(if busy { 40 } else { 1000 });
        let mut dirty = busy || event.is_some();
        if let Some(e) = event
            && !handle(&mut app, &mut win, e)
        {
            break;
        }
        if app.polled.elapsed() >= POLL {
            app.polled = Instant::now();
            dirty |= ui::sync_appearance();
            arrived(&mut app);
        }
        drain(&mut app);
        if dirty && !win.more() {
            draw(&mut win, &mut fonts, &app);
            win.present();
        }
    }
    if let Some(job) = app.job.as_mut().filter(|j| j.state == State::Running) {
        cancel(job);
    }
    std::process::ExitCode::from(if app.last_code == 0 { 0 } else { 1 })
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--extract") => return extract_headless(&args[1..]),
        Some("--help") | Some("-h") => {
            usage();
            return std::process::ExitCode::SUCCESS;
        }
        Some(other) if other.starts_with("--") => {
            eprintln!("archive: unknown option {other}");
            usage();
            return std::process::ExitCode::from(2);
        }
        _ => {}
    }
    gui(args.first().map(PathBuf::from))
}