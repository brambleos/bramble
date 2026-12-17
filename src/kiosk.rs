use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::accounts::{self, Account};
use crate::sync::SpinLock;
use crate::{println, timer, vfs};

const FILE: &str = "kiosk.txt";
const ARGS_MAX: usize = 32;
const ARG_MAX: usize = 1024;
const ARGS_TOTAL: usize = 4000;
const PATH_MAX: usize = 1024;
pub const SLEEP_MIN: u32 = 5;
pub const SLEEP_MAX: u32 = 86_400;
pub const SLEEP_DEFAULT: u32 = 600;
const WAIT_US: u64 = 2_000_000;
const LOCKOUT_US: u64 = 30_000_000;
const LOCKOUT_AFTER: u32 = 5;
pub const SKIP: &str = "kiosk=off in cmdline.txt";

#[derive(Clone, PartialEq, Debug)]
pub struct Config {
    pub on: bool,
    pub app: String,
    pub args: Vec<String>,
    pub user: String,
    pub screen_on: bool,
    pub sleep: u32,
}

const OFF: Config = Config { on: false, app: String::new(), args: Vec::new(), user: String::new(), screen_on: true, sleep: SLEEP_DEFAULT };

struct State {
    config: Config,
    boot: Option<Config>,
    why: String,
    escaped: Option<String>,
    failures: u32,
    wait_until: u64,
}

static STATE: SpinLock<State> = SpinLock::new(State { config: OFF, boot: None, why: String::new(), escaped: None, failures: 0, wait_until: 0 });

fn on(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

pub fn to_text(c: &Config) -> String {
    let mut t = String::from("# Bramble kiosk mode. Bramble rewrites this file when the kiosk settings change.\n# Put kiosk=off in cmdline.txt to start one time without it.\n");
    t.push_str(&format!("kiosk = {}\n", on(c.on)));
    if !c.app.is_empty() {
        t.push_str(&format!("app = {}\n", clean(&c.app)));
    }
    for a in &c.args {
        t.push_str(&format!("argument = {}\n", clean(a)));
    }
    if !c.user.is_empty() {
        t.push_str(&format!("user = {}\n", clean(&c.user)));
    }
    t.push_str(&format!("keep screen on = {}\nscreen off after = {}\nend\n", on(c.screen_on), c.sleep));
    t
}

pub fn from_text(text: &str) -> Config {
    let mut c = OFF;
    let mut kv = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line == "end" {
            break;
        }
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        if k == "argument" {
            if c.args.len() < ARGS_MAX && v.len() <= ARG_MAX {
                c.args.push(String::from(v));
            }
            continue;
        }
        kv.insert(k, v);
    }
    let flag = |k: &str| kv.get(k).and_then(|v| match *v { "on" | "yes" | "true" | "1" => Some(true), "off" | "no" | "false" | "0" => Some(false), _ => None });
    c.on = flag("kiosk").unwrap_or(false);
    c.screen_on = flag("keep screen on").unwrap_or(true);
    if let Some(v) = kv.get("app").filter(|v| v.starts_with('/') && v.len() <= PATH_MAX) {
        c.app = String::from(*v);
    }
    if let Some(v) = kv.get("user").filter(|v| accounts::valid_name(v)) {
        c.user = String::from(*v);
    }
    if let Some(v) = kv.get("screen off after").and_then(|v| v.parse::<u32>().ok()) {
        c.sleep = v.clamp(SLEEP_MIN, SLEEP_MAX);
    }
    c
}

fn complete(data: &[u8]) -> bool {
    core::str::from_utf8(data).is_ok_and(|t| t.lines().any(|l| l.trim() == "end"))
}

pub fn skip_word(cmdline: &[u8]) -> bool {
    cmdline.split(|&c| c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' || c == 0).rfind(|w| w.starts_with(b"kiosk=")).is_some_and(|w| matches!(&w[6..], b"off" | b"0" | b"no"))
}

#[cfg(not(feature = "virt"))]
fn skipped() -> bool {
    let mut line = [0u8; 2048];
    #[cfg(not(feature = "wyse"))]
    return crate::mailbox::command_line(&mut line).is_some_and(|n| skip_word(&line[..n]));
    #[cfg(feature = "wyse")]
    {
        let _ = &mut line;
        false
    }
}

#[cfg(feature = "virt")]
fn skipped() -> bool {
    false
}

fn app_info(path: &str) -> Option<(String, bool)> {
    if !path.starts_with('/') || !path.ends_with(".app") {
        return None;
    }
    let head = crate::app::manifest_head(path)?;
    let perms = crate::app::manifest_value(&head, "permissions").unwrap_or_default();
    Some((crate::app::display_name(&head, path), perms.split(',').any(|p| p.trim() == "window")))
}

pub fn app_title(path: &str) -> Option<String> {
    app_info(path).map(|(title, _)| title)
}

pub fn wayland(path: &str) -> bool {
    app_info(path).is_some_and(|(_, window)| !window)
}

fn in_launchpad(path: &str) -> bool {
    crate::app::manifest_head(path).and_then(|h| crate::app::manifest_value(&h, "launchpad")).is_some_and(|v| v == "yes")
}

pub fn apps() -> Vec<(String, String)> {
    crate::winserver::assoc::installed_apps(None).into_iter().filter(|a| !a.path.starts_with("/System/Library/") && (a.window || in_launchpad(&a.path))).map(|a| (a.path, a.title)).collect()
}

pub fn find_app(name: &str) -> Option<String> {
    let name = name.trim();
    if name.starts_with('/') {
        return app_title(name).map(|_| String::from(name));
    }
    let want = name.trim_end_matches(".app").to_lowercase();
    apps().into_iter().find(|(path, title)| title.to_lowercase() == want || path.rsplit('/').next().is_some_and(|f| f.trim_end_matches(".app").to_lowercase() == want)).map(|(p, _)| p)
}

fn problem(c: &Config) -> Option<String> {
    if c.app.is_empty() {
        return Some(String::from("no app is chosen"));
    }
    if app_title(&c.app).is_none() {
        return Some(format!("{} is not an installed app", c.app));
    }
    if c.user.is_empty() {
        return Some(String::from("no user is chosen"));
    }
    if accounts::find(&c.user).is_none() {
        return Some(format!("there is no user {}", c.user));
    }
    None
}

pub fn init() {
    let data = vfs::with(|v| v.load_saved(FILE, complete)).flatten();
    let found = data.is_some();
    let config = data.map(|d| from_text(core::str::from_utf8(&d).unwrap_or(""))).unwrap_or(OFF);
    let skip = config.on && skipped();
    let broken = if config.on && !skip { problem(&config) } else { None };
    let title = app_title(&config.app).unwrap_or_else(|| config.app.clone());
    {
        let mut s = STATE.lock();
        s.config = config.clone();
        s.boot = None;
        s.why.clear();
        if skip {
            s.why = String::from(SKIP);
        } else if let Some(why) = &broken {
            s.why = why.clone();
        } else if config.on {
            s.boot = Some(config.clone());
        }
    }
    if !config.on {
        if found {
            println!("kiosk: off");
        }
    } else if skip {
        println!("kiosk: on, but skipped for this boot ({SKIP})");
    } else if let Some(why) = broken {
        println!("kiosk: on, but not started: {why}; the login window is shown instead");
    } else {
        let screen = if config.screen_on { String::from("the screen kept on") } else { format!("the picture off after {} s without input", config.sleep) };
        let through = if wayland(&config.app) { " through the Wayland bridge" } else { "" };
        println!("kiosk: starts {title} ({}){through} as {} with {screen}", config.app, config.user);
    }
}

pub fn get() -> Config {
    STATE.lock().config.clone()
}

pub fn active() -> bool {
    let s = STATE.lock();
    s.boot.is_some() && s.escaped.is_none()
}

pub fn boot_config() -> Option<Config> {
    let s = STATE.lock();
    s.boot.clone().filter(|_| s.escaped.is_none())
}

pub fn kiosk_user() -> Option<Account> {
    boot_config().and_then(|c| accounts::find(&c.user))
}

pub fn escape(name: &str) {
    STATE.lock().escaped = Some(String::from(name));
    println!("kiosk: {name} left kiosk mode until the next start");
}

pub fn boot_text() -> String {
    let Some(c) = boot_config() else {
        let s = STATE.lock();
        return format!("active\t0\nwhy\t{}\n", clean(&s.why));
    };
    let title = app_title(&c.app).unwrap_or_else(|| c.app.clone());
    let mut t = format!("active\t1\napp\t{}\ntitle\t{}\nwayland\t{}\nuser\t{}\nscreen\t{}\nsleep\t{}\n", clean(&c.app), clean(&title), u8::from(wayland(&c.app)), clean(&c.user), u8::from(c.screen_on), c.sleep);
    for a in &c.args {
        t.push_str(&format!("arg\t{}\n", clean(a)));
    }
    t
}

pub fn status(me: Option<&Account>) -> String {
    let (c, boot, why, escaped) = {
        let s = STATE.lock();
        (s.config.clone(), s.boot.clone(), s.why.clone(), s.escaped.clone())
    };
    let title = if c.app.is_empty() { String::new() } else { app_title(&c.app).unwrap_or_else(|| String::from("(not installed)")) };
    let pending = match &boot {
        Some(b) => *b != c,
        None => c.on && why != SKIP,
    };
    let mut t = format!(
        "on\t{}\napp\t{}\ntitle\t{}\nwayland\t{}\nuser\t{}\nscreen\t{}\nsleep\t{}\nactive\t{}\nescaped\t{}\nwhy\t{}\npending\t{}\ncard\t{}\nadmin\t{}\n",
        u8::from(c.on),
        clean(&c.app),
        clean(&title),
        u8::from(wayland(&c.app)),
        clean(&c.user),
        u8::from(c.screen_on),
        c.sleep,
        u8::from(boot.is_some() && escaped.is_none()),
        clean(escaped.as_deref().unwrap_or("")),
        clean(&why),
        u8::from(pending),
        u8::from(vfs::with(|v| v.can_save()).unwrap_or(false)),
        u8::from(me.is_some_and(accounts::may_sudo)),
    );
    for a in &c.args {
        t.push_str(&format!("arg\t{}\n", clean(a)));
    }
    t
}

pub fn apps_text() -> String {
    apps().into_iter().map(|(p, t)| format!("app\t{}\t{}\n", clean(&p), clean(&t))).collect()
}

fn save(c: &Config) -> Result<bool, String> {
    let text = to_text(c);
    match vfs::with(|v| if v.can_save() { v.save(FILE, text.as_bytes()).map(|_| true) } else { Ok(false) }) {
        Some(Ok(card)) => Ok(card),
        Some(Err(e)) if cfg!(feature = "wyse") => Err(format!("the disk could not be written ({})", e.text())),
        Some(Err(e)) => Err(format!("the SD card could not be written ({})", e.text())),
        None => Err(String::from(if cfg!(feature = "wyse") { "the disk is busy; try again" } else { "the card is busy; try again" })),
    }
}

pub fn change(next: Config, by: &str) -> Result<String, String> {
    if next.args.len() > ARGS_MAX || next.args.iter().map(|a| a.len() + 1).sum::<usize>() > ARGS_TOTAL || next.args.iter().any(|a| a.chars().any(char::is_control)) {
        return Err(format!("The arguments can't be used: at most {ARGS_MAX}, {ARGS_TOTAL} characters in all, with no line breaks."));
    }
    if next.on
        && let Some(why) = problem(&next)
    {
        return Err(format!("Kiosk mode can't be turned on: {why}."));
    }
    let before = get();
    let card = save(&next)?;
    STATE.lock().config = next.clone();
    let title = app_title(&next.app).unwrap_or_else(|| next.app.clone());
    if next != before {
        println!("kiosk: settings changed by {by}: {}, app {}, user {}, screen {}", on(next.on), if next.app.is_empty() { "none" } else { &title }, if next.user.is_empty() { "none" } else { &next.user }, if next.screen_on { String::from("kept on") } else { format!("off after {} s", next.sleep) });
    }
    let running = boot_config();
    let when = if running.as_ref() == next.on.then_some(&next) { "" } else { " It takes effect at the next start." };
    let kept = if card {
        ""
    } else if cfg!(feature = "wyse") {
        " There is no disk, so this lasts until the next restart."
    } else {
        " There is no SD card, so this lasts until the next restart."
    };
    Ok(if next.on { format!("Kiosk mode is on: {title} as {}.{when}{kept}", next.user) } else { format!("Kiosk mode is off.{when}{kept}") })
}

fn password_ok(me: &Account, password: &str) -> Result<(), String> {
    let now = timer::now();
    {
        let s = STATE.lock();
        if now < s.wait_until {
            return Err(String::from("retry\tWait a moment, then try again."));
        }
    }
    let ok = accounts::login(me.name, password.as_bytes()).is_some();
    let mut s = STATE.lock();
    if ok {
        s.failures = 0;
        return Ok(());
    }
    s.failures += 1;
    s.wait_until = timer::deadline_us(if s.failures >= LOCKOUT_AFTER { LOCKOUT_US } else { WAIT_US });
    Err(String::from("retry\tThat is not your password."))
}

pub fn ctl<'a>(me: &Account, rest: &str, lines: &mut impl Iterator<Item = &'a str>) -> String {
    match rest.trim() {
        "" => status(Some(me)),
        "apps" => apps_text(),
        "set" | "restart" if !accounts::may_sudo(me) => String::from("error\tOnly an administrator can change kiosk mode."),
        "set" => {
            let password = lines.next().unwrap_or("");
            if let Err(e) = password_ok(me, password) {
                return e;
            }
            let mut c = get();
            let mut args = Vec::new();
            for line in lines {
                let (k, v) = line.split_once(' ').unwrap_or((line, ""));
                match k {
                    "on" => c.on = v.trim() == "1",
                    "app" => c.app = String::from(v.trim()),
                    "user" => c.user = String::from(v.trim()),
                    "screen" => c.screen_on = v.trim() == "1",
                    "sleep" => c.sleep = v.trim().parse::<u32>().unwrap_or(SLEEP_DEFAULT).clamp(SLEEP_MIN, SLEEP_MAX),
                    "arg" if args.len() < ARGS_MAX && v.len() <= ARG_MAX => args.push(String::from(v)),
                    _ => {}
                }
            }
            c.args = args;
            match change(c, me.name) {
                Ok(m) => format!("ok\t{}", clean(&m)),
                Err(e) => format!("error\t{}", clean(&e)),
            }
        }
        "restart" => {
            println!("kiosk: {} restarts the computer from System Settings", me.name);
            crate::shell::request_action(&crate::shell::Action::Reboot);
            String::from("ok")
        }
        _ => String::from("error\tusage: kiosk [apps | set | restart]"),
    }
}
