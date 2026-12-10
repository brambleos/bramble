use std::sync::Mutex;

use crate::art::{self, Glyph};
use crate::gfx::{Face, Rect, Surface, font, rgb, rgba, with_alpha};
use crate::ui::{self, Key, wrap};
use crate::vfs::ctl;
use crate::{M, theme, timer};

pub const NET: &str = "network:";
const PREFS: &str = "Library/Preferences/Files.conf";
const RECENT_MAX: usize = 8;
const REFRESH_US: u64 = 3_000_000;
const TEXT_MAX: usize = 512;
const RED: u32 = rgb(215, 58, 50);

pub fn wipe(s: &mut String) {
    unsafe {
        for b in s.as_bytes_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    s.clear();
}

#[derive(Clone, Default)]
pub struct Creds {
    pub user: Option<String>,
    pub password: String,
    pub guest: bool,
}

impl Drop for Creds {
    fn drop(&mut self) {
        wipe(&mut self.password);
    }
}

impl Creds {
    pub fn who(&self) -> String {
        match &self.user {
            Some(u) if !self.guest => u.clone(),
            _ => String::from("Guest"),
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Address {
    pub smb: bool,
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: String,
}

impl Address {
    pub fn host_text(&self) -> String {
        match self.port {
            Some(p) => format!("{}:{p}", self.host),
            None => self.host.clone(),
        }
    }

    pub fn share(&self) -> &str {
        if self.smb { self.path.trim_matches('/').split('/').next().unwrap_or("") } else { self.path.as_str() }
    }

    pub fn has_share(&self) -> bool {
        if self.smb { !self.share().is_empty() } else { !self.path.is_empty() && self.path != "/" }
    }

    fn query_text(&self) -> String {
        if self.query.is_empty() { String::new() } else { format!("?{}", self.query) }
    }

    pub fn server(&self) -> String {
        format!("{}://{}", if self.smb { "smb" } else { "nfs" }, self.host_text())
    }

    pub fn server_url(&self) -> String {
        let who = self.user.as_ref().filter(|_| self.smb).map(|u| format!("{u}@")).unwrap_or_default();
        format!("{}://{who}{}{}", if self.smb { "smb" } else { "nfs" }, self.host_text(), self.query_text())
    }

    pub fn url(&self) -> String {
        if self.smb {
            let who = self.user.as_ref().map(|u| format!("{u}@")).unwrap_or_default();
            format!("smb://{who}{}/{}", self.host_text(), self.share())
        } else {
            format!("nfs://{}{}{}", self.host_text(), self.path, self.query_text())
        }
    }

    pub fn with_share(&self, share: &str) -> Address {
        let mut a = self.clone();
        a.path = if self.smb { share.trim_matches('/').to_string() } else { share.to_string() };
        a
    }

    pub fn with_user(&self, user: Option<&str>) -> Address {
        let mut a = self.clone();
        a.user = user.filter(|u| !u.is_empty()).map(str::to_string);
        a
    }
}

pub fn parse(text: &str) -> Result<(Address, Option<String>), String> {
    let t = text.trim();
    if t.is_empty() {
        return Err(String::from("Type the address of a server, such as smb://server/share or nfs://server/export."));
    }
    let lower = t.to_ascii_lowercase();
    let (smb, rest) = if let Some(r) = lower.strip_prefix("smb://").or_else(|| lower.strip_prefix("cifs://")) {
        (true, &t[t.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("nfs://") {
        (false, &t[t.len() - r.len()..])
    } else if let Some(r) = t.strip_prefix("//") {
        (true, r)
    } else if let Some((scheme, _)) = lower.split_once("://") {
        return Err(format!("Files connects to smb:// and nfs:// servers; “{scheme}://” is not one of them."));
    } else if let Some((h, p)) = t.split_once(":/") {
        let (host, port) = host_port(h)?;
        return Ok((Address { smb: false, user: None, host, port, path: format!("/{}", p.trim_end_matches('/')), query: String::new() }, None));
    } else {
        (true, t)
    };
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (auth, hostpath) = match rest.rfind('@') {
        Some(i) if !rest[..i].contains('/') => (Some(&rest[..i]), &rest[i + 1..]),
        _ => (None, rest),
    };
    let (hp, path) = match hostpath.find('/') {
        Some(i) => (&hostpath[..i], &hostpath[i..]),
        None => (hostpath, ""),
    };
    let (host, port) = host_port(hp)?;
    let (user, password) = match auth {
        Some(a) => {
            let (u, p) = a.split_once(':').map_or((a, None), |(u, p)| (u, Some(p.to_string())));
            ((!u.is_empty()).then(|| u.to_string()), p)
        }
        None => (None, None),
    };
    let path = path.trim_end_matches('/');
    let path = if smb { path.trim_start_matches('/').split('/').next().unwrap_or("").to_string() } else if path.is_empty() { String::from("/") } else { path.to_string() };
    Ok((Address { smb, user: if smb { user } else { None }, host, port, path, query: query.to_string() }, password))
}

fn host_port(s: &str) -> Result<(String, Option<u16>), String> {
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()) => match p.parse::<u16>() {
            Ok(n) if n > 0 => (h, Some(n)),
            _ => return Err(String::from("The port must be a number from 1 to 65535.")),
        },
        _ => (s, None),
    };
    if host.is_empty() {
        return Err(String::from("Type the name or IP address of the server."));
    }
    if host.len() > 253 || !host.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-' || c == b'_') {
        return Err(format!("“{host}” is not a server name or IP address."));
    }
    Ok((host.to_ascii_lowercase(), port))
}

pub fn explain(kind: &str, text: &str, addr: &Address) -> (String, String) {
    let host = addr.host_text();
    let share = addr.share().to_string();
    let said = {
        let mut c = text.chars();
        c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default()
    };
    match kind {
        "NotFound" => (format!("The server “{host}” can't be found."), String::from("Check the server name or IP address, and then try again.")),
        "Unreachable" => (
            format!("There was a problem connecting to the server “{host}”."),
            String::from("The server may not exist or it is unavailable at this time. Check the server name or IP address and your network connection, and then try again."),
        ),
        "NoShare" if share.is_empty() => (format!("Choose a share on “{host}”."), String::from("Add the name of a shared folder to the address, such as smb://server/share.")),
        "NoShare" => (format!("The share “{share}” does not exist on “{host}”."), String::from("Check the name of the shared folder, or leave it out to choose from a list.")),
        "Denied" => (format!("You don't have permission to use “{share}” on “{host}”."), String::from("Ask the server's owner for access, or connect as someone who has it.")),
        "Auth" => (String::from("Your name or password is not correct."), String::from("Check them, and then try again.")),
        "NeedPassword" => (format!("“{host}” needs a name and password."), String::from("Connect again and type them when asked.")),
        "BadUrl" => (String::from("The server address is not valid."), format!("{said}.")),
        "Io" => (format!("The connection to “{host}” was lost."), String::from("The server stopped answering. Try again in a moment.")),
        "Protocol" => (format!("“{host}” answered in a way Files doesn't understand."), format!("{said}.")),
        "Busy" => (String::from("The share couldn't be connected."), format!("{said}.")),
        "Empty" => (format!("There are no shared folders on “{host}” that you can use."), String::from("Connect as another user to see more.")),
        _ => (String::from("The share couldn't be connected."), if said.is_empty() { String::from("Try again in a moment.") } else { format!("{said}.") }),
    }
}

pub enum Reply {
    Pending,
    Done(String),
    Failed(String, String),
}

fn reply(text: &str) -> Reply {
    if text == "pending" {
        return Reply::Pending;
    }
    if let Some(rest) = text.strip_prefix("ok") {
        return Reply::Done(rest.trim_start_matches(['\t', '\n']).to_string());
    }
    let mut f = text.splitn(3, '\t').skip(1);
    let kind = f.next().unwrap_or("Io").trim().to_string();
    let why = f.next().unwrap_or("").trim().to_string();
    Reply::Failed(if kind.is_empty() { String::from("Io") } else { kind }, why)
}

fn start(verb: &str, target: &str, creds: &Creds, remember: bool) -> Result<u64, (String, String)> {
    let mut flags = Vec::new();
    if creds.guest {
        flags.push("guest");
    }
    if remember && !creds.guest && !creds.password.is_empty() {
        flags.push("remember");
    }
    let user = if creds.guest { "" } else { creds.user.as_deref().unwrap_or("") };
    let pass = if creds.guest { "" } else { creds.password.as_str() };
    let mut req = format!("files {verb} {target}\n{user}\n{pass}\n{}", flags.join(","));
    let answer = ctl(&req);
    wipe(&mut req);
    match answer.split_once('\t') {
        Some(("job", id)) => id.trim().parse().map_err(|_| (String::from("Io"), String::new())),
        _ => match reply(&answer) {
            Reply::Failed(k, t) => Err((k, t)),
            _ => Err((String::from("Io"), String::from("Files couldn't ask the system to connect"))),
        },
    }
}

pub fn start_shares(addr: &Address, creds: &Creds) -> Result<u64, (String, String)> {
    start("shares", &addr.server_url(), creds, false)
}

pub fn poll(id: u64) -> Reply {
    reply(&ctl(&format!("files job {id}")))
}

pub fn cancel(id: u64) {
    ctl(&format!("files cancel {id}"));
}

pub fn saved_users(addr: &Address) -> Vec<String> {
    ctl(&format!("files saved {}", addr.server())).lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

pub fn forget(addr: &Address, user: &str) -> bool {
    ctl(&format!("files forget {}\n{user}", addr.server())).starts_with("ok")
}

pub fn shares_of(body: &str) -> Vec<(String, String)> {
    body.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 5 && f[0] == "share" && f[4] != "1").then(|| (f[1].to_string(), f[3].to_string()))
        })
        .collect()
}

#[derive(Clone, Default)]
pub struct MountInfo {
    pub url: String,
    pub smb: bool,
    pub user: String,
    pub owner: String,
    pub online: bool,
    pub protocol: String,
    pub signed: bool,
    pub encrypted: bool,
    pub guest: bool,
    pub detail: String,
}

pub fn mount_info(point: &str) -> Option<MountInfo> {
    let text = ctl(&format!("files mount {point}"));
    let mut m = MountInfo::default();
    for l in text.lines() {
        let Some((k, v)) = l.split_once('\t') else { continue };
        match k {
            "url" => m.url = v.to_string(),
            "proto" => m.smb = v == "smb",
            "user" => m.user = v.to_string(),
            "owner" => m.owner = v.to_string(),
            "online" => m.online = v == "1",
            "protocol" => m.protocol = v.to_string(),
            "signed" => m.signed = v == "1",
            "encrypted" => m.encrypted = v == "1",
            "guest" => m.guest = v == "1",
            "detail" => m.detail = v.to_string(),
            _ => {}
        }
    }
    (!m.url.is_empty()).then_some(m)
}

#[derive(Clone, PartialEq, Debug)]
pub struct Server {
    pub name: String,
    pub host: String,
    pub addr: String,
    pub port: u16,
    pub services: Vec<(String, u16)>,
    pub model: String,
}

impl Server {
    pub fn address(&self) -> Address {
        let host = if self.host.is_empty() || self.host == "-" { self.addr.clone() } else { self.host.trim_end_matches('.').to_string() };
        let port = |k: &str| self.services.iter().find(|(s, _)| s == k).map(|(_, p)| *p);
        match (port("smb"), port("nfs")) {
            (None, Some(p)) => Address { smb: false, user: None, host, port: Some(p).filter(|p| *p != 2049 && *p != 0), path: String::from("/"), query: String::new() },
            (p, _) => Address { smb: true, user: None, host, port: p.or(Some(self.port)).filter(|p| *p != 445 && *p != 0), path: String::new(), query: String::new() },
        }
    }

    pub fn place(&self) -> String {
        format!("{NET}{}", self.name)
    }
}

struct Cache {
    at: u64,
    list: Vec<Server>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache { at: 0, list: Vec::new() });

fn read_servers() -> Vec<Server> {
    let mut out: Vec<Server> = ctl("files network")
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 5 && !f[0].is_empty()).then(|| Server {
                name: f[0].to_string(),
                host: f[1].to_string(),
                addr: f[2].to_string(),
                port: f[3].parse().unwrap_or(0),
                services: f[4].split(',').filter_map(|s| s.split_once(':')).map(|(k, p)| (k.to_string(), p.parse().unwrap_or(0))).collect(),
                model: f.get(5).map(|s| s.to_string()).unwrap_or_default(),
            })
        })
        .filter(|s| s.services.iter().any(|(k, _)| k == "smb" || k == "nfs"))
        .collect();
    out.sort_by_key(|s| s.name.to_lowercase());
    out
}

pub fn refresh(now: u64) -> bool {
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if now < c.at {
        return false;
    }
    c.at = now + timer::us_to_ticks(REFRESH_US);
    let list = read_servers();
    if list == c.list {
        return false;
    }
    let names: Vec<&str> = list.iter().map(|s| s.name.as_str()).collect();
    println!("files: network servers: {}", if names.is_empty() { String::from("none") } else { names.join(", ") });
    c.list = list;
    true
}

pub fn servers() -> Vec<Server> {
    CACHE.lock().map(|c| c.list.clone()).unwrap_or_default()
}

pub fn server_named(name: &str) -> Option<Server> {
    servers().into_iter().find(|s| s.name == name)
}

#[derive(Default)]
struct Saved {
    favourites: Vec<String>,
    recents: Vec<String>,
}

fn prefs_path() -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| String::from("/"));
    format!("{}/{PREFS}", home.trim_end_matches('/'))
}

impl Saved {
    fn load() -> Saved {
        let mut s = Saved::default();
        for line in std::fs::read_to_string(prefs_path()).unwrap_or_default().lines() {
            match line.split_once('\t') {
                Some(("favourite", u)) if !u.is_empty() => s.favourites.push(u.to_string()),
                Some(("recent", u)) if !u.is_empty() => s.recents.push(u.to_string()),
                _ => {}
            }
        }
        s
    }

    fn save(&self) {
        let path = prefs_path();
        if let Some((dir, _)) = path.rsplit_once('/') {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut text = String::new();
        for f in &self.favourites {
            text.push_str(&format!("favourite\t{f}\n"));
        }
        for r in &self.recents {
            text.push_str(&format!("recent\t{r}\n"));
        }
        if let Err(e) = std::fs::write(&path, text) {
            eprintln!("files: could not save the servers list: {e}");
        }
    }
}

pub fn remember_recent(url: &str) {
    let mut s = Saved::load();
    s.recents.retain(|r| r != url);
    s.recents.insert(0, url.to_string());
    s.recents.truncate(RECENT_MAX);
    s.save();
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Panel {
    Connect,
    Auth,
    Choose,
    Progress,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Field {
    Address,
    Name,
    Password,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Field(Field),
    Plus,
    Fav(usize),
    Recent(usize),
    Remove,
    Browse,
    Cancel,
    Go,
    Guest,
    Registered,
    Remember,
    Share(usize),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Mount,
    Login,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    Connect,
    List,
}

pub struct Login {
    pub addr: Address,
    pub creds: Creds,
    pub shares: Vec<(String, String)>,
}

pub enum Outcome {
    None,
    Redraw,
    Close,
    Mounted(Vec<String>),
    Browse,
    Login(Login),
}

pub struct Sheet {
    panel: Panel,
    back: Option<Panel>,
    mode: Mode,
    address: String,
    saved: Saved,
    pick: Option<Hit>,
    error: Option<(String, String)>,
    addr: Option<Address>,
    creds: Creds,
    remember: bool,
    guest: bool,
    name: String,
    password: String,
    focus: Field,
    whole: bool,
    auth_error: Option<String>,
    asked: bool,
    shares: Vec<(String, String)>,
    chosen: Vec<bool>,
    queue: Vec<String>,
    mounted: Vec<String>,
    job: Option<(u64, Step)>,
    started: u64,
    hits: Vec<(Rect, Hit)>,
    logged: String,
    me: String,
}

impl Drop for Sheet {
    fn drop(&mut self) {
        wipe(&mut self.password);
        if let Some((id, _)) = self.job.take() {
            cancel(id);
        }
    }
}

fn local_name() -> String {
    std::env::var("USER").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        home.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string()
    })
}

impl Sheet {
    fn blank(panel: Panel, mode: Mode) -> Sheet {
        Sheet {
            panel,
            back: None,
            mode,
            address: String::new(),
            saved: Saved::load(),
            pick: None,
            error: None,
            addr: None,
            creds: Creds::default(),
            remember: false,
            guest: false,
            name: String::new(),
            password: String::new(),
            focus: Field::Address,
            whole: true,
            auth_error: None,
            asked: false,
            shares: Vec::new(),
            chosen: Vec::new(),
            queue: Vec::new(),
            mounted: Vec::new(),
            job: None,
            started: timer::now(),
            hits: Vec::new(),
            logged: String::new(),
            me: local_name(),
        }
    }

    pub fn connect(prefill: Option<String>) -> Sheet {
        let mut s = Sheet::blank(Panel::Connect, Mode::Mount);
        s.address = prefill.or_else(|| s.saved.recents.first().cloned()).unwrap_or_default();
        println!("files: sheet connect to server ({} favourites, {} recent)", s.saved.favourites.len(), s.saved.recents.len());
        s
    }

    pub fn open(addr: Address, creds: Creds) -> (Sheet, Outcome) {
        let mut s = Sheet::blank(Panel::Progress, Mode::Mount);
        s.creds = creds;
        let o = s.begin(addr);
        (s, o)
    }

    pub fn login(addr: Address, creds: Creds) -> Sheet {
        let mut s = Sheet::blank(Panel::Auth, Mode::Login);
        s.creds = creds;
        s.addr = Some(addr);
        s.ask();
        s
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn host(&self) -> String {
        self.addr.as_ref().map(|a| a.host_text()).unwrap_or_default()
    }

    fn begin(&mut self, addr: Address) -> Outcome {
        if addr.smb && !self.creds.guest && self.creds.user.is_none() {
            self.creds.user = addr.user.clone().or_else(|| saved_users(&addr).into_iter().next());
        }
        let step = if addr.has_share() && self.mode == Mode::Mount { Step::Connect } else { Step::List };
        self.addr = Some(addr);
        self.launch(step)
    }

    fn launch(&mut self, step: Step) -> Outcome {
        let Some(addr) = self.addr.clone() else { return Outcome::Close };
        let target = addr.with_user(self.creds.user.as_deref().filter(|_| !self.creds.guest));
        let started = match step {
            Step::Connect => start("connect", &target.url(), &self.creds, self.remember && self.asked),
            Step::List => start("shares", &target.server_url(), &self.creds, false),
        };
        match started {
            Ok(id) => {
                self.job = Some((id, step));
                self.panel = Panel::Progress;
                self.started = timer::now();
                let what = if step == Step::Connect { target.url() } else { target.server_url() };
                println!("files: {} {what} as {}", if step == Step::Connect { "connecting to" } else { "listing shares on" }, self.creds.who());
                Outcome::Redraw
            }
            Err((k, t)) => self.fail(&k, &t),
        }
    }

    pub fn tick(&mut self) -> Outcome {
        let Some((id, step)) = self.job else { return Outcome::None };
        match poll(id) {
            Reply::Pending => Outcome::Redraw,
            Reply::Done(body) => {
                self.job = None;
                self.done(step, &body)
            }
            Reply::Failed(kind, text) => {
                self.job = None;
                self.failed(&kind, &text)
            }
        }
    }

    fn done(&mut self, step: Step, body: &str) -> Outcome {
        let Some(addr) = self.addr.clone() else { return Outcome::Close };
        let user = self.creds.user.clone().filter(|_| !self.creds.guest);
        match step {
            Step::Connect => {
                let point = body.trim().to_string();
                let url = addr.with_user(user.as_deref()).url();
                println!("files: connected {url} at {point}");
                remember_recent(&url);
                if self.asked && !self.remember && let Some(u) = &user && forget(&addr, u) {
                    println!("files: forgot the saved password for {u} on {}", addr.host_text());
                }
                self.mounted.push(point);
                if !self.queue.is_empty() {
                    let next = self.queue.remove(0);
                    self.addr = Some(addr.with_share(&next));
                    return self.launch(Step::Connect);
                }
                wipe(&mut self.creds.password);
                Outcome::Mounted(std::mem::take(&mut self.mounted))
            }
            Step::List => {
                let shares = shares_of(body);
                println!("files: {} lists {} share(s): {}", addr.host_text(), shares.len(), shares.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(", "));
                if self.mode == Mode::Login {
                    return Outcome::Login(Login { addr, creds: self.creds.clone(), shares });
                }
                if shares.is_empty() {
                    return self.fail("Empty", "");
                }
                remember_recent(&addr.with_user(user.as_deref()).server_url());
                self.chosen = (0..shares.len()).map(|i| i == 0).collect();
                self.shares = shares;
                self.panel = Panel::Choose;
                println!("files: sheet choose shares on {}", addr.host_text());
                Outcome::Redraw
            }
        }
    }

    fn failed(&mut self, kind: &str, text: &str) -> Outcome {
        let Some(addr) = self.addr.clone() else { return Outcome::Close };
        let nobody = self.creds.guest || self.creds.user.is_none();
        let ask = addr.smb && (kind == "NeedPassword" || kind == "Auth" || (kind == "Denied" && nobody));
        if ask {
            if self.asked && kind == "Auth" {
                self.auth_error = Some(String::from("Your name or password is not correct."));
            } else if self.asked && kind == "Denied" {
                self.auth_error = Some(String::from("A guest can't use this share. Connect as a registered user."));
            }
            println!("files: {} refused {} ({kind})", addr.host_text(), self.creds.who());
            return self.ask();
        }
        if kind == "Interrupted" {
            return self.stop();
        }
        self.fail(kind, text)
    }

    fn ask(&mut self) -> Outcome {
        let prefilled = self.creds.user.clone();
        self.panel = Panel::Auth;
        self.guest = false;
        self.name = prefilled.clone().unwrap_or_else(|| self.me.clone());
        wipe(&mut self.password);
        self.focus = if prefilled.is_some() { Field::Password } else { Field::Name };
        self.whole = true;
        println!("files: sheet asks for a name and password for {} (name {})", self.host(), self.name);
        Outcome::Redraw
    }

    fn fail(&mut self, kind: &str, text: &str) -> Outcome {
        let addr = self.addr.clone().unwrap_or(Address { smb: true, user: None, host: String::new(), port: None, path: String::new(), query: String::new() });
        let (title, message) = explain(kind, text, &addr);
        println!("files: could not connect to {}: {kind}{}{text}", addr.url(), if text.is_empty() { "" } else { ": " });
        self.error = Some((title, message));
        self.panel = if self.back == Some(Panel::Connect) { Panel::Connect } else { Panel::Failed };
        wipe(&mut self.creds.password);
        Outcome::Redraw
    }

    fn stop(&mut self) -> Outcome {
        if let Some((id, _)) = self.job.take() {
            cancel(id);
        }
        wipe(&mut self.password);
        wipe(&mut self.creds.password);
        if self.back == Some(Panel::Connect) {
            self.panel = Panel::Connect;
            self.focus = Field::Address;
            self.whole = true;
            self.queue.clear();
            println!("files: sheet connect to server");
            return Outcome::Redraw;
        }
        if !self.mounted.is_empty() {
            return Outcome::Mounted(std::mem::take(&mut self.mounted));
        }
        println!("files: sheet closed");
        Outcome::Close
    }

    fn submit_address(&mut self) -> Outcome {
        match parse(&self.address) {
            Err(why) => {
                println!("files: the address is not valid: {why}");
                self.error = Some((String::from("The server address is not valid."), why));
                Outcome::Redraw
            }
            Ok((addr, password)) => {
                self.error = None;
                self.back = Some(Panel::Connect);
                self.asked = false;
                self.creds = Creds { user: addr.user.clone(), password: password.unwrap_or_default(), guest: false };
                self.mounted.clear();
                self.queue.clear();
                println!("files: connect to {}", if addr.has_share() { addr.url() } else { addr.server_url() });
                self.begin(addr)
            }
        }
    }

    fn submit_auth(&mut self) -> Outcome {
        self.auth_error = None;
        self.asked = true;
        if self.guest {
            wipe(&mut self.creds.password);
            self.creds = Creds { user: None, password: String::new(), guest: true };
        } else {
            let name = self.name.trim().to_string();
            if name.is_empty() {
                self.auth_error = Some(String::from("Type your name on the server."));
                return Outcome::Redraw;
            }
            wipe(&mut self.creds.password);
            self.creds = Creds { user: Some(name), password: std::mem::take(&mut self.password), guest: false };
        }
        let step = match &self.addr {
            Some(a) if a.has_share() && self.mode == Mode::Mount => Step::Connect,
            _ => Step::List,
        };
        self.launch(step)
    }

    fn submit_choice(&mut self) -> Outcome {
        let picked: Vec<String> = self.shares.iter().zip(&self.chosen).filter(|(_, c)| **c).map(|(s, _)| s.0.clone()).collect();
        let Some(addr) = self.addr.clone() else { return Outcome::Close };
        let Some((first, rest)) = picked.split_first() else { return Outcome::None };
        self.queue = rest.to_vec();
        self.addr = Some(addr.with_share(first));
        self.launch(Step::Connect)
    }

    fn rows(&self) -> Vec<String> {
        self.saved.favourites.iter().chain(&self.saved.recents).cloned().collect()
    }

    fn pick_row(&mut self, h: Hit) {
        let text = match h {
            Hit::Fav(i) => self.saved.favourites.get(i).cloned(),
            Hit::Recent(i) => self.saved.recents.get(i).cloned(),
            _ => None,
        };
        if let Some(t) = text {
            self.address = t;
            self.whole = true;
            self.focus = Field::Address;
            self.pick = Some(h);
            self.error = None;
        }
    }

    fn add_favourite(&mut self) {
        match parse(&self.address) {
            Ok((addr, _)) => {
                let url = if addr.has_share() { addr.url() } else { addr.server_url() };
                if !self.saved.favourites.contains(&url) {
                    self.saved.favourites.push(url.clone());
                    self.saved.save();
                    println!("files: favourite server added: {url}");
                }
                self.pick = self.saved.favourites.iter().position(|f| *f == url).map(Hit::Fav);
                self.error = None;
            }
            Err(why) => self.error = Some((String::from("The server address is not valid."), why)),
        }
    }

    fn remove_row(&mut self) {
        match self.pick.take() {
            Some(Hit::Fav(i)) if i < self.saved.favourites.len() => {
                let gone = self.saved.favourites.remove(i);
                println!("files: favourite server removed: {gone}");
            }
            Some(Hit::Recent(i)) if i < self.saved.recents.len() => {
                self.saved.recents.remove(i);
            }
            _ => return,
        }
        self.saved.save();
    }

    fn text_mut(&mut self) -> Option<&mut String> {
        match (self.panel, self.focus) {
            (Panel::Connect, _) => Some(&mut self.address),
            (Panel::Auth, Field::Name) if !self.guest => Some(&mut self.name),
            (Panel::Auth, Field::Password) if !self.guest => Some(&mut self.password),
            _ => None,
        }
    }

    pub fn paste(&mut self, text: &str) -> Outcome {
        let whole = self.whole;
        let secret = self.panel == Panel::Auth && self.focus == Field::Password;
        let Some(t) = self.text_mut() else { return Outcome::None };
        if whole {
            if secret { wipe(t) } else { t.clear() }
        }
        for c in text.chars().filter(|c| !c.is_control()) {
            if t.len() < TEXT_MAX {
                t.push(c);
            }
        }
        self.whole = false;
        Outcome::Redraw
    }

    pub fn key(&mut self, k: Key) -> Outcome {
        match (self.panel, k) {
            (Panel::Progress, Key::Esc) => return self.stop(),
            (Panel::Progress, _) => return Outcome::None,
            (Panel::Failed, Key::Esc | Key::Enter) => return self.stop(),
            (Panel::Failed, _) => return Outcome::None,
            (Panel::Connect, Key::Esc) => {
                println!("files: sheet closed");
                return Outcome::Close;
            }
            (Panel::Connect, Key::Enter) => return self.submit_address(),
            (Panel::Connect, Key::Up | Key::Down) => {
                let n = self.rows().len();
                if n == 0 {
                    return Outcome::None;
                }
                let at = match self.pick {
                    Some(Hit::Fav(i)) => i as i32,
                    Some(Hit::Recent(i)) => (self.saved.favourites.len() + i) as i32,
                    _ => -1,
                };
                let next = (if k == Key::Up { (at - 1).max(0) } else { (at + 1).min(n as i32 - 1) }) as usize;
                let h = if next < self.saved.favourites.len() { Hit::Fav(next) } else { Hit::Recent(next - self.saved.favourites.len()) };
                self.pick_row(h);
                return Outcome::Redraw;
            }
            (Panel::Auth | Panel::Choose, Key::Esc) => return self.stop(),
            (Panel::Auth, Key::Enter) => return self.submit_auth(),
            (Panel::Auth, Key::Tab) => {
                if !self.guest {
                    self.focus = if self.focus == Field::Name { Field::Password } else { Field::Name };
                    self.whole = true;
                }
                return Outcome::Redraw;
            }
            (Panel::Choose, Key::Enter) => return self.submit_choice(),
            (Panel::Choose, Key::Up | Key::Down) => {
                let n = self.chosen.len();
                let at = self.chosen.iter().position(|c| *c).unwrap_or(0);
                let next = if k == Key::Up { at.saturating_sub(1) } else { (at + 1).min(n.saturating_sub(1)) };
                self.chosen = (0..n).map(|i| i == next).collect();
                return Outcome::Redraw;
            }
            (Panel::Choose, Key::Char(' ')) => {
                if let Some(i) = self.chosen.iter().position(|c| *c) {
                    self.chosen[i] = !self.chosen[i];
                }
                return Outcome::Redraw;
            }
            _ => {}
        }
        let whole = self.whole;
        let secret = self.panel == Panel::Auth && self.focus == Field::Password;
        let Some(t) = self.text_mut() else { return Outcome::None };
        match k {
            Key::Back | Key::Delete if whole => {
                if secret { wipe(t) } else { t.clear() }
            }
            Key::Back => {
                t.pop();
            }
            Key::Char(c) if !c.is_control() => {
                if whole {
                    if secret { wipe(t) } else { t.clear() }
                }
                if t.len() < TEXT_MAX {
                    t.push(c);
                }
            }
            Key::Left | Key::Right | Key::Home | Key::End => {}
            _ => return Outcome::None,
        }
        self.whole = false;
        if self.panel == Panel::Connect {
            self.pick = None;
            self.error = None;
        }
        Outcome::Redraw
    }

    pub fn click(&mut self, x: i32, y: i32, double: bool) -> Outcome {
        let Some(&(_, h)) = self.hits.iter().find(|(r, _)| r.contains(x, y)) else { return Outcome::None };
        match h {
            Hit::Field(f) => {
                if self.focus != f || !self.whole {
                    self.focus = f;
                    self.whole = true;
                }
                Outcome::Redraw
            }
            Hit::Plus => {
                self.add_favourite();
                Outcome::Redraw
            }
            Hit::Fav(_) | Hit::Recent(_) => {
                self.pick_row(h);
                if double { self.submit_address() } else { Outcome::Redraw }
            }
            Hit::Remove => {
                self.remove_row();
                Outcome::Redraw
            }
            Hit::Browse => {
                println!("files: sheet browse the network");
                Outcome::Browse
            }
            Hit::Cancel => {
                if self.panel == Panel::Connect {
                    println!("files: sheet closed");
                    Outcome::Close
                } else {
                    self.stop()
                }
            }
            Hit::Go => match self.panel {
                Panel::Connect => self.submit_address(),
                Panel::Auth => self.submit_auth(),
                Panel::Choose => self.submit_choice(),
                _ => self.stop(),
            },
            Hit::Guest | Hit::Registered => {
                self.guest = h == Hit::Guest;
                self.auth_error = None;
                if !self.guest {
                    self.focus = Field::Name;
                    self.whole = true;
                }
                Outcome::Redraw
            }
            Hit::Remember => {
                if !self.guest {
                    self.remember = !self.remember;
                    println!("files: remember this password {}", if self.remember { "on" } else { "off" });
                }
                Outcome::Redraw
            }
            Hit::Share(i) => {
                if let Some(c) = self.chosen.get_mut(i) {
                    *c = !*c || double;
                }
                if double {
                    return self.submit_choice();
                }
                Outcome::Redraw
            }
        }
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M, top: i32) {
        let t = theme::get();
        let b = s.bounds();
        s.blend_fill(Rect::new(0, top, b.w, b.h - top), rgba(0, 0, 0, if t.dark { 70 } else { 36 }));
        let w = m.p(match self.panel {
            Panel::Connect => 500.0,
            Panel::Auth => 480.0,
            Panel::Choose => 420.0,
            _ => 400.0,
        })
        .min(b.w - m.p(24.0));
        let h = self.height(m, w).min(b.h - top - m.p(8.0));
        let r = Rect::new((b.w - w) / 2, top, w, h);
        for k in (1..=6).rev() {
            let g = m.p(k as f32 * 2.0);
            s.rounded(Rect::new(r.x - g, r.y, r.w + 2 * g, r.h + g + m.p(4.0)), m.f(10.0) + g as f32, rgba(0, 0, 0, if t.dark { 16 } else { 7 }));
        }
        s.rounded(r.grow(1), m.f(10.0), t.line);
        s.rounded(r, m.f(10.0), t.window);
        s.fill(Rect::new(r.x - 1, r.y, r.w + 2, m.p(12.0)), t.window);
        s.fill(Rect::new(r.x - 1, r.y, 1, m.p(12.0)), t.line);
        s.fill(Rect::new(r.right(), r.y, 1, m.p(12.0)), t.line);
        self.hits.clear();
        match self.panel {
            Panel::Connect => self.draw_connect(s, m, r),
            Panel::Auth => self.draw_auth(s, m, r),
            Panel::Choose => self.draw_choose(s, m, r),
            Panel::Progress => self.draw_progress(s, m, r),
            Panel::Failed => self.draw_failed(s, m, r),
        }
        let mut sig = format!("files: sheet {:?} at {} {} {} {}", self.panel, r.x, r.y, r.w, r.h).to_lowercase();
        for (hr, hit) in &self.hits {
            sig.push_str(&format!(" {} {} {}", hit_name(*hit), hr.x + hr.w / 2, hr.y + hr.h / 2));
        }
        if sig != self.logged {
            println!("{sig}");
            self.logged = sig;
        }
    }

    fn height(&self, m: &M, w: i32) -> i32 {
        let err = self.error.as_ref().map_or(0, |(a, b)| (wrap(a, Face::Bold, m.small, w - m.p(40.0)).len() + wrap(b, Face::Regular, m.small, w - m.p(40.0)).len()) as i32 * m.p(15.0) + m.p(10.0));
        match self.panel {
            Panel::Connect => m.p(20.0 + 22.0 + 12.0 + 26.0 + 16.0 + 18.0 + 5.0 * 22.0 + 4.0 + 12.0 + 18.0 + 4.0 * 22.0 + 4.0 + 16.0 + 28.0 + 18.0) + err,
            Panel::Auth => m.p(20.0 + 52.0 + 14.0 + 26.0 * 3.0 + 10.0 + 24.0 + 22.0 + 16.0 + 28.0 + 18.0),
            Panel::Choose => m.p(20.0 + 40.0 + 8.0 + (self.shares.len().clamp(3, 8) as f32) * 24.0 + 4.0 + 16.0 + 28.0 + 18.0),
            Panel::Progress => m.p(20.0 + 48.0 + 18.0 + 28.0 + 18.0),
            Panel::Failed => m.p(20.0 + 48.0 + 16.0 + 28.0 + 18.0) + err,
        }
    }

    fn buttons(&mut self, s: &mut Surface, m: &M, r: Rect, labels: &[(&str, Hit, bool)]) {
        let bh = m.p(26.0);
        let y = r.bottom() - m.p(18.0) - bh;
        let mut x = r.right() - m.p(20.0);
        for (label, hit, primary) in labels.iter().rev() {
            let bw = (font::measure(Face::Regular, m.font, label) + m.p(28.0)).max(m.p(84.0));
            x -= bw;
            let br = Rect::new(x, y, bw, bh);
            let enabled = !(*hit == Hit::Go && self.panel == Panel::Choose && !self.chosen.iter().any(|c| *c));
            if enabled {
                ui::button(s, m, br, label, *primary);
                self.hits.push((br, *hit));
            } else {
                ui::button(s, m, br, label, false);
                s.blend_fill(br, with_alpha(theme::get().window, 120));
            }
            x -= m.p(10.0);
        }
    }

    fn field(&mut self, s: &mut Surface, m: &M, r: Rect, which: Field, enabled: bool, placeholder: &str) {
        let t = theme::get();
        let focused = enabled && self.focus == which;
        let text = match which {
            Field::Address => self.address.clone(),
            Field::Name => self.name.clone(),
            Field::Password => String::new(),
        };
        s.rounded(r, m.f(5.0), if enabled { t.field } else { t.control });
        if focused {
            s.rounded_border(r.grow(m.p(2.0)), m.f(7.0), m.f(2.5), with_alpha(theme::accent(), 110));
        }
        s.rounded_border(r, m.f(5.0), 1.0, t.button_border);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let base = r.y + (r.h + asc - desc) / 2;
        let mut x = (r.x + m.p(8.0)) as f32;
        let ink = if enabled { t.text } else { t.dim };
        if which == Field::Password {
            let step = m.f(8.0);
            let fits = ((r.w as f32 - m.f(24.0)) / step) as usize;
            let n = self.password.chars().count().min(fits);
            if focused && self.whole && n > 0 {
                s.rounded(Rect::new(r.x + m.p(5.0), r.y + m.p(4.0), (n as f32 * step) as i32 + m.p(6.0), r.h - m.p(8.0)), m.f(3.0), with_alpha(theme::accent(), 70));
            }
            for _ in 0..n {
                s.circle(x + step / 2.0, (r.y + r.h / 2) as f32, m.f(3.0), ink);
                x += step;
            }
        } else if text.is_empty() {
            font::draw(s, x, base, Face::Regular, m.font, placeholder, t.faint, r);
        } else {
            let shown = tail_fit(&text, m.font, r.w - m.p(20.0));
            let tw = font::measure(Face::Regular, m.font, &shown);
            if focused && self.whole {
                s.rounded(Rect::new(r.x + m.p(5.0), r.y + m.p(4.0), tw + m.p(6.0), r.h - m.p(8.0)), m.f(3.0), with_alpha(theme::accent(), 70));
            }
            font::draw(s, x, base, Face::Regular, m.font, &shown, ink, r);
            x += tw as f32;
        }
        if focused && !self.whole {
            s.fill(Rect::new((x + m.f(1.5)) as i32, r.y + m.p(4.0), m.p(1.0).max(1), r.h - m.p(8.0)), theme::accent());
        }
        if enabled {
            self.hits.push((r, Hit::Field(which)));
        }
    }

    fn error_lines(&self, s: &mut Surface, m: &M, x: i32, mut y: i32, w: i32) -> i32 {
        let Some((title, message)) = &self.error else { return y };
        let t = theme::get();
        let clip = s.bounds();
        y += m.p(4.0);
        for l in wrap(title, Face::Bold, m.small, w) {
            font::draw(s, x as f32, y + m.p(11.0), Face::Bold, m.small, &l, RED, clip);
            y += m.p(15.0);
        }
        for l in wrap(message, Face::Regular, m.small, w) {
            font::draw(s, x as f32, y + m.p(11.0), Face::Regular, m.small, &l, t.dim, clip);
            y += m.p(15.0);
        }
        y + m.p(6.0)
    }

    fn list_box(&mut self, s: &mut Surface, m: &M, r: Rect, fav: bool, rows: usize, empty: &str) {
        let items = if fav { self.saved.favourites.clone() } else { self.saved.recents.clone() };
        let t = theme::get();
        let clip = s.bounds();
        s.rounded(r, m.f(6.0), t.content);
        s.rounded_border(r, m.f(6.0), 1.0, t.card_border);
        let row = m.p(22.0);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        if items.is_empty() {
            let (a2, d2) = font::metrics(Face::Regular, m.small);
            font::draw(s, (r.x + m.p(12.0)) as f32, r.y + (row + a2 - d2) / 2 + m.p(2.0), Face::Regular, m.small, empty, t.dim, clip);
        }
        for (k, item) in items.iter().enumerate().take(rows) {
            let rr = Rect::new(r.x + m.p(3.0), r.y + m.p(2.0) + k as i32 * row, r.w - m.p(6.0), row);
            let hit = if fav { Hit::Fav(k) } else { Hit::Recent(k) };
            let on = self.pick == Some(hit);
            if on {
                s.rounded(rr, m.f(4.0), theme::accent());
            }
            let ink = if on { rgb(255, 255, 255) } else { t.text };
            let bg = if on { theme::accent() } else { t.content };
            art::glyph(s, if fav { Glyph::NetDrive } else { Glyph::Clock }, (rr.x + m.p(13.0)) as f32, (rr.y + rr.h / 2) as f32, m.f(12.0), if on { ink } else { theme::accent() }, bg);
            let label = ui::ellipsize(Face::Regular, m.font, item, rr.w - m.p(36.0));
            font::draw(s, (rr.x + m.p(28.0)) as f32, rr.y + (row + asc - desc) / 2, Face::Regular, m.font, &label, ink, clip);
            self.hits.push((rr, hit));
        }
    }

    fn draw_connect(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let pad = m.p(20.0);
        let iw = r.w - 2 * pad;
        let mut y = r.y + m.p(20.0);
        font::draw(s, (r.x + pad) as f32, y + m.p(14.0), Face::Bold, m.font, "Connect to Server", t.text, clip);
        y += m.p(22.0 + 12.0);
        let plus = Rect::new(r.right() - pad - m.p(30.0), y, m.p(30.0), m.p(26.0));
        let field = Rect::new(r.x + pad, y, plus.x - m.p(8.0) - (r.x + pad), m.p(26.0));
        self.field(s, m, field, Field::Address, true, "smb://server/share or nfs://server/export");
        ui::button(s, m, plus, "+", false);
        self.hits.push((plus, Hit::Plus));
        y += m.p(26.0);
        y = self.error_lines(s, m, r.x + pad, y, iw);
        y += m.p(16.0);
        font::draw(s, (r.x + pad) as f32, y + m.p(12.0), Face::Bold, m.small, "Favourite Servers", t.dim, clip);
        y += m.p(18.0);
        let fav_box = Rect::new(r.x + pad, y, iw, m.p(5.0 * 22.0 + 4.0));
        self.list_box(s, m, fav_box, true, 5, "Type an address above and click + to keep it here.");
        y = fav_box.bottom() + m.p(12.0);
        font::draw(s, (r.x + pad) as f32, y + m.p(12.0), Face::Bold, m.small, "Recent Servers", t.dim, clip);
        y += m.p(18.0);
        let rec_box = Rect::new(r.x + pad, y, iw, m.p(4.0 * 22.0 + 4.0));
        self.list_box(s, m, rec_box, false, 4, "Servers you connect to appear here.");
        let bh = m.p(26.0);
        let by = r.bottom() - m.p(18.0) - bh;
        let minus = Rect::new(r.x + pad, by, m.p(30.0), bh);
        ui::button(s, m, minus, "−", false);
        if self.pick.is_some() {
            self.hits.push((minus, Hit::Remove));
        } else {
            s.blend_fill(minus, with_alpha(t.window, 120));
        }
        self.buttons(s, m, r, &[("Browse…", Hit::Browse, false), ("Cancel", Hit::Cancel, false), ("Connect", Hit::Go, true)]);
    }

    fn draw_auth(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let pad = m.p(20.0);
        let icon = m.p(48.0);
        let pic = art::server_icon(icon);
        s.blit(&pic, r.x + pad, r.y + m.p(18.0), clip);
        let tx = r.x + pad + icon + m.p(14.0);
        let tw = r.right() - pad - tx;
        let title = format!("Enter your name and password for the server “{}”.", self.host());
        let mut y = r.y + m.p(22.0);
        for l in wrap(&title, Face::Bold, m.font, tw).iter().take(3) {
            font::draw(s, tx as f32, y + m.p(13.0), Face::Bold, m.font, l, t.text, clip);
            y += m.p(18.0);
        }
        y = (r.y + m.p(20.0 + 52.0 + 14.0)).max(y + m.p(8.0));
        let lx = tx + m.p(92.0);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let label = |s: &mut Surface, y: i32, text: &str, on: bool| {
            let w = font::measure(Face::Regular, m.font, text);
            font::draw(s, (lx - m.p(8.0) - w) as f32, y + (m.p(24.0) + asc - desc) / 2, Face::Regular, m.font, text, if on { t.text } else { t.dim }, clip);
        };
        label(s, y, "Connect As:", true);
        let mut x = lx;
        for (text, hit, on) in [("Guest", Hit::Guest, self.guest), ("Registered User", Hit::Registered, !self.guest)] {
            let cy = (y + m.p(12.0)) as f32;
            let cx = x as f32 + m.f(8.0);
            s.circle(cx, cy, m.f(7.5), if on { theme::accent() } else { t.button_border });
            s.circle(cx, cy, m.f(6.5), if on { theme::accent() } else { t.field });
            if on {
                s.circle(cx, cy, m.f(2.8), rgb(255, 255, 255));
            }
            let end = font::draw(s, cx + m.f(13.0), y + (m.p(24.0) + asc - desc) / 2, Face::Regular, m.font, text, t.text, clip);
            let hr = Rect::new(x - m.p(4.0), y, end as i32 - x + m.p(8.0), m.p(24.0));
            self.hits.push((hr, hit));
            x = end as i32 + m.p(18.0);
        }
        y += m.p(26.0) + m.p(6.0);
        let fw = r.right() - pad - lx;
        let on = !self.guest;
        label(s, y, "Name:", on);
        self.field(s, m, Rect::new(lx, y, fw, m.p(24.0)), Field::Name, on, "");
        y += m.p(26.0) + m.p(6.0);
        label(s, y, "Password:", on);
        self.field(s, m, Rect::new(lx, y, fw, m.p(24.0)), Field::Password, on, "");
        y += m.p(26.0) + m.p(10.0);
        let bx = Rect::new(lx, y + m.p(4.0), m.p(16.0), m.p(16.0));
        let ticked = self.remember && on;
        s.rounded(bx, m.f(4.0), if ticked { theme::accent() } else if on { t.field } else { t.control });
        if !ticked {
            s.rounded_border(bx, m.f(4.0), 1.0, t.button_border);
        } else {
            let (x0, y0) = (bx.x as f32, bx.y as f32);
            let k = bx.w as f32;
            s.line(x0 + k * 0.24, y0 + k * 0.52, x0 + k * 0.43, y0 + k * 0.72, m.f(2.0), rgb(255, 255, 255));
            s.line(x0 + k * 0.43, y0 + k * 0.72, x0 + k * 0.78, y0 + k * 0.3, m.f(2.0), rgb(255, 255, 255));
        }
        let end = font::draw(s, (bx.right() + m.p(8.0)) as f32, y + (m.p(24.0) + asc - desc) / 2, Face::Regular, m.font, "Remember this password in my keychain", if on { t.text } else { t.dim }, clip);
        if on {
            self.hits.push((Rect::new(bx.x - m.p(4.0), y, end as i32 - bx.x + m.p(8.0), m.p(24.0)), Hit::Remember));
        }
        y += m.p(24.0);
        if let Some(e) = &self.auth_error {
            font::draw(s, lx as f32, y + m.p(14.0), Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, e, r.right() - pad - lx), RED, clip);
        }
        self.buttons(s, m, r, &[("Cancel", Hit::Cancel, false), ("Connect", Hit::Go, true)]);
    }

    fn draw_choose(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let pad = m.p(20.0);
        let title = format!("Select the volumes you want to mount on “{}”:", self.host());
        let mut y = r.y + m.p(20.0);
        for l in wrap(&title, Face::Bold, m.font, r.w - 2 * pad).iter().take(2) {
            font::draw(s, (r.x + pad) as f32, y + m.p(13.0), Face::Bold, m.font, l, t.text, clip);
            y += m.p(18.0);
        }
        y = (r.y + m.p(20.0 + 40.0 + 8.0)).max(y + m.p(6.0));
        let row = m.p(24.0);
        let rows = self.shares.len().clamp(3, 8);
        let lb = Rect::new(r.x + pad, y, r.w - 2 * pad, rows as i32 * row + m.p(4.0));
        s.rounded(lb, m.f(6.0), t.content);
        s.rounded_border(lb, m.f(6.0), 1.0, t.card_border);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        for (k, (name, comment)) in self.shares.clone().iter().enumerate().take(8) {
            let rr = Rect::new(lb.x + m.p(3.0), lb.y + m.p(2.0) + k as i32 * row, lb.w - m.p(6.0), row);
            let on = self.chosen.get(k).copied().unwrap_or(false);
            if on {
                s.rounded(rr, m.f(4.0), theme::accent());
            }
            let ink = if on { rgb(255, 255, 255) } else { t.text };
            let folder = art::folder_icon(m.p(18.0));
            s.blit(&folder, rr.x + m.p(6.0), rr.y + (rr.h - folder.h) / 2, clip);
            let end = font::draw(s, (rr.x + m.p(30.0)) as f32, rr.y + (row + asc - desc) / 2, Face::Regular, m.font, name, ink, clip);
            if !comment.is_empty() {
                let room = rr.right() - m.p(10.0) - (end as i32 + m.p(12.0));
                let c = ui::ellipsize(Face::Regular, m.small, comment, room);
                font::draw(s, end + m.f(12.0), rr.y + (row + asc - desc) / 2, Face::Regular, m.small, &c, if on { rgba(255, 255, 255, 200) } else { t.dim }, clip);
            }
            self.hits.push((rr, Hit::Share(k)));
        }
        self.buttons(s, m, r, &[("Cancel", Hit::Cancel, false), ("OK", Hit::Go, true)]);
    }

    fn draw_progress(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let pad = m.p(20.0);
        let icon = art::network_drive_icon(m.p(44.0));
        s.blit(&icon, r.x + pad, r.y + m.p(18.0), clip);
        let tx = r.x + pad + icon.w + m.p(14.0);
        let tw = r.right() - pad - tx;
        let what = match &self.addr {
            Some(a) if self.job.is_some_and(|j| j.1 == Step::Connect) => format!("Connecting to “{}” on “{}”…", a.share(), a.host_text()),
            Some(a) => format!("Connecting to server “{}”…", a.host_text()),
            None => String::from("Connecting…"),
        };
        font::draw(s, tx as f32, r.y + m.p(36.0), Face::Bold, m.font, &ui::ellipsize(Face::Bold, m.font, &what, tw), t.text, clip);
        let bar = Rect::new(tx, r.y + m.p(52.0), tw, m.p(6.0));
        s.rounded(bar, m.f(3.0), t.track);
        let phase = (timer::now().saturating_sub(self.started) % 1_400_000) as f32 / 1_400_000.0;
        let seg = bar.w / 3;
        let x0 = bar.x - seg + ((bar.w + seg) as f32 * phase) as i32;
        let lit = Rect::new(x0.max(bar.x), bar.y, (x0 + seg).min(bar.right()) - x0.max(bar.x), bar.h);
        if lit.w > 0 {
            s.rounded(lit, m.f(3.0), theme::accent());
        }
        self.buttons(s, m, r, &[("Cancel", Hit::Cancel, false)]);
    }

    fn draw_failed(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let clip = s.bounds();
        let pad = m.p(20.0);
        let icon = art::network_drive_icon(m.p(44.0));
        s.blit(&icon, r.x + pad, r.y + m.p(18.0), clip);
        let tx = r.x + pad + icon.w + m.p(14.0);
        self.error_lines(s, m, tx, r.y + m.p(16.0), r.right() - pad - tx);
        let _ = clip;
        self.buttons(s, m, r, &[("OK", Hit::Cancel, true)]);
    }
}

fn hit_name(h: Hit) -> String {
    match h {
        Hit::Field(f) => format!("{f:?}").to_lowercase(),
        Hit::Fav(i) => format!("fav{i}"),
        Hit::Recent(i) => format!("recent{i}"),
        Hit::Share(i) => format!("share{i}"),
        Hit::Go => String::from("ok"),
        other => format!("{other:?}").to_lowercase(),
    }
}

fn tail_fit(text: &str, size: f32, width: i32) -> String {
    if font::measure(Face::Regular, size, text) <= width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut start = 0;
    while start < chars.len() && font::measure(Face::Regular, size, &format!("…{}", chars[start..].iter().collect::<String>())) > width {
        start += 1;
    }
    format!("…{}", chars[start..].iter().collect::<String>())
}
