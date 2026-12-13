use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::{Ctx, Out};
use crate::kiosk::{self, Config};
use crate::{accounts, println};

const USAGE: &str = "usage: kioskctl [status] | apps | on | off | app NAME | args [ARG...] | user NAME | screen on | screen off [SECONDS]";

fn quoted(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\'', '"']) { String::from(a) } else { format!("'{}'", a.replace('\'', "'\\''")) }
}

fn status_text() -> String {
    let c = kiosk::get();
    let text = kiosk::status(None);
    let value = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('\t'))).unwrap_or("").to_string();
    let mut t = format!("Kiosk mode: {}\n", if c.on { "on" } else { "off" });
    let now = if value("active") == "1" {
        String::from("running")
    } else if !value("escaped").is_empty() {
        format!("left for this session by {}", value("escaped"))
    } else if !value("why").is_empty() {
        format!("not running ({})", value("why"))
    } else {
        String::from("not running")
    };
    t.push_str(&format!("This start: {now}\n"));
    let title = value("title");
    let through = if value("wayland") == "1" { ", a Wayland client shown through the Wayland bridge" } else { "" };
    t.push_str(&format!("App: {}\n", if c.app.is_empty() { String::from("none") } else { format!("{title} ({}){through}", c.app) }));
    t.push_str(&format!("Arguments: {}\n", if c.args.is_empty() { String::from("none") } else { c.args.iter().map(|a| quoted(a)).collect::<Vec<_>>().join(" ") }));
    t.push_str(&format!("User: {}\n", if c.user.is_empty() { "none" } else { &c.user }));
    t.push_str(&format!("Screen: {}\n", if c.screen_on { String::from("kept on") } else { format!("picture off after {} s without input", c.sleep) }));
    if value("pending") == "1" {
        t.push_str("Changes take effect at the next start.\n");
    }
    t
}

fn apply(f: impl FnOnce(&mut Config) -> Result<(), String>) -> i32 {
    let mut c = kiosk::get();
    if let Err(e) = f(&mut c) {
        println!("kioskctl: {e}");
        return 1;
    }
    match kiosk::change(c, "root") {
        Ok(m) => {
            println!("{m}");
            0
        }
        Err(e) => {
            println!("kioskctl: {e}");
            1
        }
    }
}

pub fn kioskctl(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let words: Vec<&str> = a.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["status"] => {
            ctx.emit(out, status_text().as_bytes());
            ctx.end(0)
        }
        ["apps"] => {
            let list: String = kiosk::apps().into_iter().map(|(p, t)| format!("{t}\t{p}\n")).collect();
            ctx.emit(out, list.as_bytes());
            ctx.end(0)
        }
        ["on" | "off" | "app" | "args" | "user" | "screen", ..] if ctx.user.uid != 0 => {
            println!("kioskctl: only root can change kiosk mode; try sudo kioskctl");
            1
        }
        ["on"] => apply(|c| {
            c.on = true;
            Ok(())
        }),
        ["off"] => apply(|c| {
            c.on = false;
            Ok(())
        }),
        ["app", name @ ..] if !name.is_empty() => {
            let name = name.join(" ");
            apply(|c| {
                c.app = kiosk::find_app(&name).ok_or_else(|| format!("{name} is not an installed app; kioskctl apps lists them, or give the app's full path"))?;
                Ok(())
            })
        }
        ["args", rest @ ..] => apply(|c| {
            c.args = rest.iter().map(|s| String::from(*s)).collect();
            Ok(())
        }),
        ["user", name] => apply(|c| {
            accounts::find(name).ok_or_else(|| format!("there is no user {name}"))?;
            c.user = String::from(*name);
            Ok(())
        }),
        ["screen", "on"] => apply(|c| {
            c.screen_on = true;
            Ok(())
        }),
        ["screen", "off", rest @ ..] if rest.len() <= 1 => {
            let secs = match rest.first() {
                None => None,
                Some(s) => match s.parse::<u32>() {
                    Ok(n) if (kiosk::SLEEP_MIN..=kiosk::SLEEP_MAX).contains(&n) => Some(n),
                    _ => {
                        println!("kioskctl: the time is in seconds, from {} to {}", kiosk::SLEEP_MIN, kiosk::SLEEP_MAX);
                        return 1;
                    }
                },
            };
            apply(|c| {
                c.screen_on = false;
                if let Some(n) = secs {
                    c.sleep = n;
                }
                Ok(())
            })
        }
        _ => {
            println!("{USAGE}");
            1
        }
    }
}
