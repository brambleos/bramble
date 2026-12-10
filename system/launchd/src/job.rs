use std::io::PipeReader;
use std::time::Instant;

use launchd::clock::Calendar;
use launchd::plist::Value;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Domain {
    System,
    User(u32),
}

impl Domain {
    pub fn name(&self) -> String {
        match self {
            Domain::System => String::from("system"),
            Domain::User(uid) => format!("gui/{uid}"),
        }
    }

    pub fn uid(&self) -> Option<u32> {
        match self {
            Domain::System => None,
            Domain::User(uid) => Some(*uid),
        }
    }

    pub fn parse(text: &str) -> Option<(Domain, Option<String>)> {
        let mut parts = text.splitn(3, '/');
        let (domain, label) = match parts.next()? {
            "system" => {
                let label = parts.next().map(String::from);
                if parts.next().is_some() {
                    return None;
                }
                (Domain::System, label)
            }
            "gui" | "user" => {
                let uid = parts.next()?.parse().ok()?;
                (Domain::User(uid), parts.next().map(String::from))
            }
            _ => return None,
        };
        Some((domain, label.filter(|l| !l.is_empty())))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum KeepAlive {
    Never,
    Always,
    When { successful: Option<bool>, crashed: Option<bool> },
}

#[derive(Clone, Debug)]
pub struct Spec {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    pub run_at_load: bool,
    pub keep_alive: KeepAlive,
    pub interval: Option<u64>,
    pub calendar: Vec<Calendar>,
    pub stdin: Option<String>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub dir: Option<String>,
    pub env: Vec<(String, String)>,
    pub user: Option<String>,
    pub group: Option<String>,
    pub disabled: bool,
    pub throttle: u64,
    pub restart_limit: Option<u64>,
    pub exit_timeout: u64,
    pub umask: Option<u32>,
    pub depends: Vec<String>,
    pub sessions: Vec<String>,
}

impl Spec {
    pub fn desktop_only(&self) -> bool {
        !self.sessions.is_empty() && self.sessions.iter().all(|s| s == "Aqua")
    }

    pub fn starts_at_load(&self) -> bool {
        self.run_at_load || self.keep_alive == KeepAlive::Always || matches!(self.keep_alive, KeepAlive::When { successful: Some(_), .. })
    }

    pub fn from_plist(v: &Value) -> Result<Spec, String> {
        if !matches!(v, Value::Dict(_)) {
            return Err(String::from("the property list is not a dictionary"));
        }
        let text = |key: &str| -> Result<Option<String>, String> {
            match v.get(key) {
                None => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(other) => Err(format!("{key} must be a string, not {}", other.kind())),
            }
        };
        let flag = |key: &str| -> Result<bool, String> {
            match v.get(key) {
                None => Ok(false),
                Some(Value::Bool(b)) => Ok(*b),
                Some(other) => Err(format!("{key} must be a boolean, not {}", other.kind())),
            }
        };
        let number = |key: &str| -> Result<Option<u64>, String> {
            match v.get(key) {
                None => Ok(None),
                Some(n) => match n.as_int() {
                    Some(n) if n >= 0 => Ok(Some(n as u64)),
                    _ => Err(format!("{key} must be a positive integer")),
                },
            }
        };
        let label = text("Label")?.filter(|l| !l.is_empty()).ok_or("Label is missing")?;
        if label.contains('/') || label.chars().any(char::is_whitespace) {
            return Err(format!("Label '{label}' may not contain '/' or spaces"));
        }
        let args = match v.get("ProgramArguments") {
            None => Vec::new(),
            Some(Value::Array(items)) => items.iter().map(|i| i.as_str().map(String::from).ok_or("ProgramArguments must hold strings")).collect::<Result<Vec<_>, _>>()?,
            Some(other) => return Err(format!("ProgramArguments must be an array, not {}", other.kind())),
        };
        let program = match text("Program")? {
            Some(p) => p,
            None => args.first().cloned().ok_or("Program or ProgramArguments is needed")?,
        };
        let args = if args.is_empty() { vec![program.clone()] } else { args };
        let keep_alive = match v.get("KeepAlive") {
            None | Some(Value::Bool(false)) => KeepAlive::Never,
            Some(Value::Bool(true)) => KeepAlive::Always,
            Some(d @ Value::Dict(_)) => {
                let pick = |k: &str| d.get(k).and_then(Value::as_bool);
                KeepAlive::When { successful: pick("SuccessfulExit"), crashed: pick("Crashed") }
            }
            Some(other) => return Err(format!("KeepAlive must be a boolean or a dictionary, not {}", other.kind())),
        };
        let calendar = match v.get("StartCalendarInterval") {
            None => Vec::new(),
            Some(d @ Value::Dict(_)) => vec![calendar(d)?],
            Some(Value::Array(items)) => items.iter().map(calendar).collect::<Result<Vec<_>, _>>()?,
            Some(other) => return Err(format!("StartCalendarInterval must be a dictionary or an array, not {}", other.kind())),
        };
        let env = match v.get("EnvironmentVariables") {
            None => Vec::new(),
            Some(Value::Dict(items)) => items.iter().map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())).ok_or("EnvironmentVariables must hold strings")).collect::<Result<Vec<_>, _>>()?,
            Some(other) => return Err(format!("EnvironmentVariables must be a dictionary, not {}", other.kind())),
        };
        let interval = number("StartInterval")?.filter(|&n| n > 0);
        let labels = |key: &str, item: Option<&Value>| -> Result<Vec<String>, String> {
            match item {
                None => Ok(Vec::new()),
                Some(Value::String(s)) => Ok(vec![s.clone()]),
                Some(Value::Array(items)) => items.iter().map(|i| i.as_str().map(String::from).ok_or_else(|| format!("{key} must hold strings"))).collect(),
                Some(other) => Err(format!("{key} must be a string or an array, not {}", other.kind())),
            }
        };
        let mut depends = labels("DependsOn", v.get("DependsOn"))?;
        if let Some(Value::Dict(items)) = v.get("KeepAlive").and_then(|k| k.get("OtherJobEnabled")) {
            depends.extend(items.iter().filter(|(_, on)| on.as_bool() == Some(true)).map(|(k, _)| k.clone()));
        }
        let sessions = labels("LimitLoadToSessionType", v.get("LimitLoadToSessionType"))?;
        let umask = match v.get("Umask") {
            None => None,
            Some(Value::String(s)) => Some(u32::from_str_radix(s.trim_start_matches('0'), 8).unwrap_or(0)),
            Some(n) => n.as_int().map(|n| n as u32),
        };
        Ok(Spec {
            label,
            program,
            args,
            run_at_load: flag("RunAtLoad")?,
            keep_alive,
            interval,
            calendar,
            stdin: text("StandardInPath")?,
            stdout: text("StandardOutPath")?,
            stderr: text("StandardErrorPath")?,
            dir: text("WorkingDirectory")?,
            env,
            user: text("UserName")?,
            group: text("GroupName")?,
            disabled: flag("Disabled")?,
            throttle: number("ThrottleInterval")?.unwrap_or(10),
            restart_limit: number("RestartLimit")?.filter(|&n| n > 0),
            exit_timeout: number("ExitTimeOut")?.unwrap_or(20),
            umask,
            depends,
            sessions,
        })
    }
}

fn calendar(v: &Value) -> Result<Calendar, String> {
    let Value::Dict(items) = v else { return Err(String::from("StartCalendarInterval entries must be dictionaries")) };
    let mut c = Calendar::default();
    for (k, value) in items {
        let n = value.as_int().filter(|n| *n >= 0).ok_or_else(|| format!("StartCalendarInterval {k} must be a number"))? as u32;
        let (slot, max) = match k.as_str() {
            "Minute" => (&mut c.minute, 59),
            "Hour" => (&mut c.hour, 23),
            "Day" => (&mut c.day, 31),
            "Weekday" => (&mut c.weekday, 7),
            "Month" => (&mut c.month, 12),
            _ => return Err(format!("StartCalendarInterval has an unknown key {k}")),
        };
        if n > max || (n == 0 && matches!(k.as_str(), "Day" | "Month")) {
            return Err(format!("StartCalendarInterval {k} {n} is out of range"));
        }
        *slot = Some(n);
    }
    Ok(c)
}

pub struct Capture {
    pub label: String,
    pub pid: i32,
    pub reader: PipeReader,
    pub partial: Vec<u8>,
}

pub struct Job {
    pub spec: Spec,
    pub domain: Domain,
    pub path: String,
    pub pid: Option<i32>,
    pub runs: u32,
    pub last_exit: Option<i32>,
    pub started: Option<Instant>,
    pub failures: Vec<Instant>,
    pub respawn_at: Option<Instant>,
    pub next_interval: Option<Instant>,
    pub next_calendar: Option<i64>,
    pub kill_at: Option<Instant>,
    pub unload: bool,
    pub restart: bool,
    pub forced: bool,
    pub window: bool,
    pub stopping: bool,
}

impl Job {
    pub fn new(spec: Spec, domain: Domain, path: &str, forced: bool) -> Job {
        Job {
            spec,
            domain,
            path: path.to_string(),
            pid: None,
            runs: 0,
            last_exit: None,
            started: None,
            failures: Vec::new(),
            respawn_at: None,
            next_interval: None,
            next_calendar: None,
            kill_at: None,
            unload: false,
            restart: false,
            forced,
            window: false,
            stopping: false,
        }
    }

    pub fn status(&self) -> i32 {
        match self.last_exit {
            None => 0,
            Some(s) if s & 0x7f == 0 => (s >> 8) & 0xff,
            Some(s) => -(s & 0x7f),
        }
    }

    pub fn wants_restart(&self, status: i32) -> bool {
        let signal = status & 0x7f;
        let code = (status >> 8) & 0xff;
        let clean = signal == 0 && code == 0;
        let crashed = matches!(signal, 4 | 5 | 6 | 7 | 8 | 11);
        match &self.spec.keep_alive {
            KeepAlive::Never => false,
            KeepAlive::Always => true,
            KeepAlive::When { successful, crashed: c } => successful.is_some_and(|s| s == clean) || c.is_some_and(|c| c == crashed),
        }
    }
}
