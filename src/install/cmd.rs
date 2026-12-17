//! The words of an `install` command, read without a disk or a driver, so that
//! `tools/install-host` can test it.

use alloc::format;
use alloc::string::{String, ToString};

/// What an `install` command asks for.
#[derive(Default, Clone, PartialEq)]
pub struct Cmd {
    pub list: bool,
    pub run: bool,
    pub erase: bool,
    pub yes: bool,
    pub help: bool,
    pub disk: Option<u32>,
    pub confirm: Option<String>,
    pub format: Option<String>,
    pub name: Option<String>,
    pub verb: Option<String>,
}

/// Read a command's words into a [`Cmd`]. `copied` names the payload files the
/// install copies; a word matching one is a mistaken disk name, reported as
/// such rather than tried as a number.
///
/// The value options carry their value either glued on, `-nNAME`, or as the
/// word that follows, `-n NAME` - the second is what the usage line shows. A
/// word consumed that way is not read again as a disk, so
/// `-e 2 -y CONFIRM -n NAME` takes every value exactly once. The second result
/// is a reason the words are not a command at all.
pub fn parse_cmd(args: &[String], copied: &[&str]) -> (Cmd, Option<String>) {
    let mut cmd = Cmd::default();
    let mut bad: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let w = args[i].as_str();
        if let Some(f) = w.strip_prefix("--") {
            match f {
                "list" => cmd.list = true,
                "run" => cmd.run = true,
                "erase" => cmd.erase = true,
                "yes" => cmd.yes = true,
                "help" => cmd.help = true,
                // The first mistake is kept: it is the one the user will go to
                // fix, and the rest of the words may be wrong only because of it.
                _ => if bad.is_none() {
                    bad = Some(format!("install: unknown option --{f}"));
                },
            }
            i += 1;
            continue;
        }
        if w == "-h" || w == "--help" {
            cmd.help = true;
            i += 1;
            continue;
        }
        if w.starts_with('-') && w.len() > 1 {
            let rest = &w[1..];
            let c = rest.chars().next().unwrap();
            let glued = &rest[1..];
            // What `-y`, `-f` and `-n` are given: the value glued on, or, when
            // the option stood alone, the following word.
            let value = |i: &mut usize| -> Option<String> {
                if !glued.is_empty() {
                    Some(glued.to_string())
                } else {
                    // Another option is not a value.
                    let next = args.get(*i + 1).filter(|w| !w.starts_with('-')).cloned();
                    *i += usize::from(next.is_some());
                    next
                }
            };
            match c {
                'y' => {
                    cmd.yes = true;
                    cmd.confirm = value(&mut i);
                }
                'f' => cmd.format = value(&mut i),
                'n' => cmd.name = value(&mut i),
                // The disk comes glued on, `-e2`, or as a plain word.
                'r' | 'e' => {
                    cmd.run |= c == 'r';
                    cmd.erase |= c == 'e';
                    cmd.disk = glued.trim().parse().ok().or(cmd.disk);
                }
                // Plain flags may be combined, as before.
                _ => {
                    for c in rest.chars() {
                        match c {
                            'l' => cmd.list = true,
                            'h' => {
                                cmd.help = true;
                                break;
                            }
                            _ => {
                                if bad.is_none() {
                                    bad = Some(format!("install: unknown option -{c}"));
                                }
                                break;
                            }
                        }
                    }
                }
            }
            i += 1;
            continue;
        }
        if let Ok(id) = w.parse::<u32>() {
            cmd.disk = Some(id);
        } else if w.len() >= 8 && w.chars().all(|c| c.is_ascii_hexdigit()) && (cmd.run || cmd.erase || cmd.confirm.is_some()) {
            // The confirmation from `install DISK`. Only a word of its shape,
            // and only where a run or erase was asked for, so a mistyped disk
            // name is still reported as one.
            cmd.confirm = Some(w.to_string());
        } else if matches!(w, "status" | "cancel" | "help") {
            cmd.verb = Some(w.to_string());
        } else if copied.iter().any(|p| p.rsplit('/').next() == Some(w)) {
            if bad.is_none() {
                bad = Some(format!("install: {w} is part of the system being copied, not a disk; name a disk by its id, as install -l shows"));
            }
        } else if bad.is_none() {
            bad = Some(format!("install: {w} is not a disk"));
        }
        i += 1;
    }
    (cmd, bad)
}
