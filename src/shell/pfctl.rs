use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::{Ctx, Out, read_file, usage_error};
use crate::net::pf::{self, Firewall};
use crate::println;

const SHOW: [&str; 7] = ["rules", "states", "info", "timeouts", "memory", "Anchors", "all"];
const FLUSH: [&str; 4] = ["rules", "states", "info", "all"];

fn pick(kind: &str, word: &str, names: &[&'static str]) -> Option<&'static str> {
    let found: Vec<&&str> = names.iter().filter(|n| n.starts_with(word)).collect();
    match found.as_slice() {
        [one] if !word.is_empty() => Some(one),
        _ => {
            println!("pfctl: unknown {kind} modifier '{word}'");
            None
        }
    }
}

fn lines(ctx: &mut Ctx, out: &mut Out, v: &[String]) {
    let mut text = String::new();
    for l in v {
        text += l;
        text.push('\n');
    }
    ctx.emit(out, text.as_bytes());
}

#[derive(Default)]
struct Args {
    enable: bool,
    disable: bool,
    check: bool,
    zero: bool,
    verbose: u8,
    anchor: Option<String>,
    file: Option<String>,
    show: Vec<&'static str>,
    flush: Vec<&'static str>,
}

fn args(a: &[String]) -> Option<Args> {
    let mut o = Args::default();
    let mut i = 0;
    while i < a.len() {
        let word = &a[i];
        i += 1;
        let Some(body) = word.strip_prefix('-').filter(|b| !b.is_empty()) else {
            usage_error("pfctl", &format!("unexpected argument '{word}'"));
            return None;
        };
        for (j, c) in body.char_indices() {
            if "aFfs".contains(c) {
                let rest = &body[j + 1..];
                let value = if !rest.is_empty() {
                    rest.to_string()
                } else if i < a.len() {
                    i += 1;
                    a[i - 1].clone()
                } else {
                    usage_error("pfctl", &format!("option requires an argument -- '{c}'"));
                    return None;
                };
                match c {
                    'a' => o.anchor = Some(value),
                    'f' => o.file = Some(value),
                    's' => o.show.push(pick("show", &value, &SHOW)?),
                    _ => o.flush.push(pick("flush", &value, &FLUSH)?),
                }
                break;
            }
            match c {
                'e' => o.enable = true,
                'd' => o.disable = true,
                'n' => o.check = true,
                'z' => o.zero = true,
                'v' => o.verbose += 1,
                'q' => {}
                _ => {
                    usage_error("pfctl", &format!("invalid option -- '{c}'"));
                    return None;
                }
            }
        }
    }
    Some(o)
}

pub fn pfctl(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = args(a) else { return 1 };
    if a.is_empty() {
        usage_error("pfctl", "give -e, -d, -f FILE, -s rules|states|info|timeouts|memory|all, -F rules|states|info|all or -z");
        return 1;
    }
    if ctx.user.uid != 0 {
        println!("pfctl: must be root");
        return 1;
    }
    if o.enable && o.disable {
        usage_error("pfctl", "-e and -d cannot be used together");
        return 1;
    }
    let anchor = o.anchor.as_deref().filter(|a| !a.is_empty() && *a != "/");
    let mut status = 0;
    for f in &o.flush {
        let mut said = Vec::new();
        if matches!(*f, "rules" | "all") && !o.check {
            pf::flush_rules(anchor);
            said.push("rules cleared".to_string());
        }
        if matches!(*f, "states" | "all") && !o.check {
            said.push(format!("{} states cleared", pf::flush_states()));
        }
        if matches!(*f, "info" | "all") && !o.check {
            pf::zero();
            said.push("pf: statistics cleared".to_string());
        }
        lines(ctx, out, &said);
    }
    if let Some(path) = &o.file {
        let data = if path == "-" {
            Ok(input.unwrap_or_default().to_vec())
        } else {
            read_file(ctx, path)
        };
        let text = match data {
            Ok(d) => String::from_utf8_lossy(&d).into_owned(),
            Err(e) => {
                println!("pfctl: {path}: {}", e.text());
                return 1;
            }
        };
        let result = if o.check { pf::check_rules(&text) } else { pf::load_rules(&text, anchor) };
        match result {
            Ok(n) => {
                if o.verbose > 0 {
                    out_rules(ctx, out, &text);
                }
                if !o.check && anchor.is_none() && is_boot_file(ctx, path) && !pf::keep_boot_rules(&text) && pf::can_save() {
                    if cfg!(feature = "wyse") {
                        println!("pfctl: the rules are loaded, but could not be saved to the disk");
                    } else {
                        println!("pfctl: the rules are loaded, but could not be saved to the SD card");
                    }
                }
                if o.check && o.verbose == 0 && n == 0 {
                    println!("pfctl: {path} has no rules");
                }
            }
            Err(e) => {
                println!("{}:{}: {}", if path == "-" { "stdin" } else { path }, e.line, e.text);
                println!("pfctl: Syntax error in config file: pf rules not loaded");
                return 1;
            }
        }
    }
    if o.enable && !o.check {
        if pf::enable() {
            ctx.emit(out, b"pf enabled\n");
        } else {
            println!("pfctl: pf already enabled");
            status = 1;
        }
    }
    if o.disable && !o.check {
        if pf::disable() {
            ctx.emit(out, b"pf disabled\n");
        } else {
            println!("pfctl: pf not enabled");
            status = 1;
        }
    }
    if o.zero && !o.check {
        pf::zero();
        ctx.emit(out, b"pf: statistics cleared\n");
    }
    for s in &o.show {
        if !show(ctx, out, s, o.verbose, anchor) {
            status = 1;
        }
    }
    ctx.end(status)
}

fn out_rules(ctx: &mut Ctx, out: &mut Out, text: &str) {
    if let Ok(set) = crate::net::pf::rules::parse(text) {
        let mut v = crate::net::pf::rules::options_text(&set.options);
        v.extend(set.rules.iter().map(crate::net::pf::rules::rule_text));
        lines(ctx, out, &v);
    }
}

fn is_boot_file(ctx: &Ctx, path: &str) -> bool {
    let full = if path.starts_with('/') { path.to_string() } else { format!("{}/{}", ctx.cwd.trim_end_matches('/'), path) };
    full == pf::ETC_CONF
}

fn show(ctx: &mut Ctx, out: &mut Out, what: &str, verbose: u8, anchor: Option<&str>) -> bool {
    match what {
        "rules" => match pf::rules_text(verbose, anchor) {
            Some(v) => lines(ctx, out, &v),
            None => {
                println!("pfctl: anchor '{}' does not exist", anchor.unwrap_or_default());
                return false;
            }
        },
        "states" => lines(ctx, out, &pf::states_text(verbose > 0)),
        "info" => lines(ctx, out, &pf::info_text()),
        "timeouts" => lines(ctx, out, &pf::timeouts_text()),
        "memory" => lines(ctx, out, &[format!("{:<14}hard limit {:>8}", "states", pf::state_limit())]),
        "Anchors" => lines(ctx, out, &pf::anchors()),
        _ => {
            for (title, part) in [("FILTER RULES:", "rules"), ("STATES:", "states"), ("INFO:", "info"), ("TIMEOUTS:", "timeouts"), ("LIMITS:", "memory")] {
                if part != "rules" {
                    ctx.emit(out, b"\n");
                }
                ctx.emit(out, format!("{title}\n").as_bytes());
                show(ctx, out, part, verbose, anchor);
            }
            ctx.emit(out, b"\nOPTIONS:\n");
            lines(ctx, out, &pf::options_text());
        }
    }
    true
}

fn state_word(on: bool) -> &'static str {
    if on { "enabled" } else { "disabled" }
}

fn global(ctx: &mut Ctx, out: &mut Out, fw: &Firewall) {
    let on = fw.enabled && pf::enabled();
    ctx.emit(out, format!("Firewall is {}. (State = {})\n", state_word(on), u8::from(on)).as_bytes());
}

fn on_off(cmd: &str, v: Option<&String>) -> Option<bool> {
    match v.map(String::as_str) {
        Some("on" | "enable" | "1") => Some(true),
        Some("off" | "disable" | "0") => Some(false),
        _ => {
            usage_error(cmd, "give on or off");
            None
        }
    }
}

pub fn socketfilterfw(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    const CMD: &str = "socketfilterfw";
    let Some(op) = a.first() else {
        usage_error(CMD, "give --getglobalstate, --setglobalstate on|off, --getblockall, --setblockall on|off, --getstealthmode, --setstealthmode on|off, --listapps, --add, --remove, --blockapp or --unblockapp SERVICE");
        return 1;
    };
    let mut fw = pf::firewall();
    let reading = matches!(op.as_str(), "--getglobalstate" | "--getblockall" | "--getstealthmode" | "--listapps" | "--getappblocked");
    if !reading && ctx.user.uid != 0 {
        println!("{CMD}: must be root to change the firewall");
        return 1;
    }
    let value = a.get(1);
    let changed = |fw: &Firewall| {
        if !pf::set_firewall(fw.clone()) && pf::can_save() {
            if cfg!(feature = "wyse") {
                println!("{CMD}: the setting is in use, but could not be saved to the disk");
            } else {
                println!("{CMD}: the setting is in use, but could not be saved to the SD card");
            }
        }
    };
    match op.as_str() {
        "--getglobalstate" => global(ctx, out, &fw),
        "--setglobalstate" => {
            let Some(on) = on_off(CMD, value) else { return 1 };
            fw.enabled = on;
            changed(&fw);
            global(ctx, out, &fw);
        }
        "--getblockall" | "--setblockall" => {
            if op == "--setblockall" {
                let Some(on) = on_off(CMD, value) else { return 1 };
                fw.block_all = on;
                changed(&fw);
            }
            ctx.emit(out, format!("Firewall has block all state set to {}.\n", state_word(fw.block_all)).as_bytes());
        }
        "--getstealthmode" | "--setstealthmode" => {
            if op == "--setstealthmode" {
                let Some(on) = on_off(CMD, value) else { return 1 };
                fw.stealth = on;
                changed(&fw);
            }
            ctx.emit(out, format!("Firewall stealth mode is {}\n", if fw.stealth { "on" } else { "off" }).as_bytes());
        }
        "--listapps" => {
            let port = pf::sshd_port();
            let mut text = format!("Services listed in the firewall: {}\n", fw.services.len());
            for (k, s) in fw.services.iter().enumerate() {
                text += &format!(
                    "\n{} : {} ({}, {})\n \t ( {} incoming connections )\n",
                    k + 1,
                    s.name(),
                    s.spec(),
                    s.port_text(port),
                    if s.allow && !fw.block_all { "Allow" } else { "Block" }
                );
            }
            ctx.emit(out, text.as_bytes());
        }
        "--add" | "--remove" | "--blockapp" | "--unblockapp" | "--getappblocked" => {
            let Some(spec) = value else {
                usage_error(CMD, &format!("{op} needs a service: sshd, or a port such as 8080/tcp"));
                return 1;
            };
            let result = match op.as_str() {
                "--add" => fw.add(spec).map(|_| format!("{spec} added to the firewall")),
                "--remove" => fw.remove(spec).map(|_| format!("{spec} removed from the firewall")),
                "--blockapp" => fw.set_allow(spec, false).map(|_| format!("Incoming connections to {spec} are blocked")),
                "--unblockapp" => fw.set_allow(spec, true).map(|_| format!("Incoming connections to {spec} are permitted")),
                _ => match fw.find(spec) {
                    Some(k) => Ok(format!("Incoming connections to {spec} are {}", if fw.services[k].allow && !fw.block_all { "permitted" } else { "blocked" })),
                    None => Err(format!("{spec} is not in the list")),
                },
            };
            match result {
                Ok(text) => {
                    if op != "--getappblocked" {
                        changed(&fw);
                    }
                    ctx.emit(out, format!("{text}\n").as_bytes());
                }
                Err(e) => {
                    println!("{CMD}: {e}");
                    return 1;
                }
            }
        }
        _ => {
            usage_error(CMD, &format!("unknown option '{op}'"));
            return 1;
        }
    }
    ctx.end(0)
}
