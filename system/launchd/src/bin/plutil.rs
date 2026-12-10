use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};

use launchd::plist::{self, Value};

const USAGE: &str = "Usage: plutil -lint [-s] file ...\n       plutil -convert xml1|binary1|json [-o path|-] [-e extension] [-s] file ...\n       plutil -p file ...\nA file named - is the standard input.\n";

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Xml,
    Binary,
    Json,
}

enum Action {
    Lint,
    Print,
    Convert(Format),
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run(&args));
}

fn run(args: &[String]) -> i32 {
    let mut action = None;
    let mut output: Option<String> = None;
    let mut extension: Option<String> = None;
    let mut silent = false;
    let mut files = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-help" | "-h" | "--help" => {
                print!("{USAGE}");
                return 0;
            }
            "-lint" => action = Some(Action::Lint),
            "-p" => action = Some(Action::Print),
            "-s" => silent = true,
            "-convert" => {
                let format = match it.next().map(String::as_str) {
                    Some("xml1") => Format::Xml,
                    Some("binary1") => Format::Binary,
                    Some("json") => Format::Json,
                    Some(other) => {
                        eprintln!("plutil: unknown format '{other}'; use xml1, binary1 or json");
                        return 1;
                    }
                    None => {
                        eprint!("plutil: -convert needs a format\n{USAGE}");
                        return 1;
                    }
                };
                action = Some(Action::Convert(format));
            }
            "-o" => match it.next() {
                Some(p) => output = Some(p.clone()),
                None => {
                    eprint!("plutil: -o needs a path\n{USAGE}");
                    return 1;
                }
            },
            "-e" => match it.next() {
                Some(e) => extension = Some(e.trim_start_matches('.').to_string()),
                None => {
                    eprint!("plutil: -e needs an extension\n{USAGE}");
                    return 1;
                }
            },
            "--" => {
                files.extend(it.by_ref().cloned());
                break;
            }
            f if f.starts_with('-') && f != "-" => {
                eprint!("plutil: unknown option {f}\n{USAGE}");
                return 1;
            }
            f => files.push(f.to_string()),
        }
    }
    let Some(action) = action.or_else(|| (!files.is_empty()).then_some(Action::Lint)) else {
        eprint!("{USAGE}");
        return 1;
    };
    if files.is_empty() {
        eprint!("plutil: no files given\n{USAGE}");
        return 1;
    }
    if output.is_some() && files.len() > 1 {
        eprintln!("plutil: -o works with one file only");
        return 1;
    }
    let mut status = 0;
    for file in &files {
        let value = match read(file) {
            Ok(v) => v,
            Err(e) => {
                if matches!(action, Action::Lint) && silent {
                    eprintln!("{file}: {e}");
                } else {
                    println!("{file}: {e}");
                }
                status = 1;
                continue;
            }
        };
        match action {
            Action::Lint => {
                if !silent {
                    println!("{file}: OK");
                }
            }
            Action::Print => print!("{}", pretty(&value)),
            Action::Convert(format) => {
                let bytes = match encode(&value, format) {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("{file}: {e}");
                        status = 1;
                        continue;
                    }
                };
                let target = match (&output, &extension) {
                    (Some(o), _) => o.clone(),
                    (None, Some(e)) => format!("{}.{e}", file.rsplit_once('.').filter(|(stem, _)| !stem.ends_with('/') && !stem.is_empty()).map_or(file.as_str(), |(stem, _)| stem)),
                    (None, None) => file.clone(),
                };
                if let Err(e) = save(&target, &bytes) {
                    eprintln!("{target}: {e}");
                    status = 1;
                }
            }
        }
    }
    status
}

fn read(file: &str) -> Result<Value, String> {
    let bytes = if file == "-" {
        let mut b = Vec::new();
        std::io::stdin().read_to_end(&mut b).map_err(|e| e.to_string())?;
        b
    } else {
        fs::read(file).map_err(|e| e.to_string())?
    };
    if bytes.is_empty() {
        return Err(String::from("the file is empty"));
    }
    plist::parse(&bytes)
}

fn save(target: &str, bytes: &[u8]) -> Result<(), String> {
    if target == "-" {
        let mut out = std::io::stdout();
        return out.write_all(bytes).and_then(|_| out.flush()).map_err(|e| e.to_string());
    }
    let tmp = format!("{target}.plutil-new");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    if let Ok(meta) = fs::metadata(target) {
        let _ = fs::set_permissions(&tmp, meta.permissions());
    }
    fs::rename(&tmp, target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

fn encode(value: &Value, format: Format) -> Result<Vec<u8>, String> {
    match format {
        Format::Xml => Ok(plist::write(value).into_bytes()),
        Format::Binary => plist::write_binary(value),
        Format::Json => {
            let mut out = String::new();
            json(&mut out, value)?;
            out.push('\n');
            Ok(out.into_bytes())
        }
    }
}

fn quote(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '/' => out.push_str("\\/"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json(out: &mut String, v: &Value) -> Result<(), String> {
    match v {
        Value::String(s) => quote(out, s),
        Value::Integer(n) => {
            let _ = write!(out, "{n}");
        }
        Value::Real(r) if r.is_finite() => {
            let _ = write!(out, "{r}");
        }
        Value::Real(_) => return Err(String::from("invalid object in plist for destination format: JSON has no infinity or NaN")),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Date(_) => return Err(String::from("invalid object in plist for destination format: JSON has no dates")),
        Value::Data(_) => return Err(String::from("invalid object in plist for destination format: JSON has no data")),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json(out, item)?;
            }
            out.push(']');
        }
        Value::Dict(items) => {
            out.push('{');
            for (i, (k, item)) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                quote(out, k);
                out.push(':');
                json(out, item)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn pretty(v: &Value) -> String {
    let mut out = String::new();
    show(&mut out, v, 0);
    out.push('\n');
    out
}

fn show(out: &mut String, v: &Value, depth: usize) {
    let pad = "  ".repeat(depth + 1);
    let end = "  ".repeat(depth);
    match v {
        Value::String(s) => {
            out.push('"');
            out.push_str(s);
            out.push('"');
        }
        Value::Integer(n) => {
            let _ = write!(out, "{n}");
        }
        Value::Real(r) => {
            let _ = write!(out, "{r}");
        }
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Date(d) => {
            let _ = write!(out, "{}", d.replace('T', " ").replace('Z', " +0000"));
        }
        Value::Data(bytes) => {
            let _ = write!(out, "{{length = {}, bytes = 0x", bytes.len());
            if bytes.len() <= 24 {
                for b in bytes {
                    let _ = write!(out, "{b:02x}");
                }
            } else {
                for b in &bytes[..8] {
                    let _ = write!(out, "{b:02x}");
                }
                out.push_str("... ");
                for b in &bytes[bytes.len() - 8..] {
                    let _ = write!(out, "{b:02x}");
                }
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                let _ = write!(out, "{pad}{i} => ");
                show(out, item, depth + 1);
                out.push('\n');
            }
            out.push_str(&end);
            out.push(']');
        }
        Value::Dict(items) => {
            out.push_str("{\n");
            let mut sorted: Vec<&(String, Value)> = items.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            for (k, item) in sorted {
                let _ = write!(out, "{pad}\"{k}\" => ");
                show(out, item, depth + 1);
                out.push('\n');
            }
            out.push_str(&end);
            out.push('}');
        }
    }
}
