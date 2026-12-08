use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::{self, Ctx, Out};
use super::pattern;
use crate::{println, vfs};

const MAX_WORDS: usize = 1024;

#[derive(Clone, PartialEq)]
enum Tok {
    Word(String, bool),
    Pipe,
    Out,
    Append,
    In,
}

struct Command {
    args: Vec<String>,
    input: Option<String>,
    output: Option<(String, bool)>,
}

fn variable(name: &str, ctx: &Ctx) -> String {
    match name {
        "?" => ctx.status.to_string(),
        "$" => "1".to_string(),
        "#" | "0" => if name == "#" { "0" } else { "sh" }.to_string(),
        _ => ctx.env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default(),
    }
}

fn read_variable(chars: &[char], i: &mut usize, ctx: &Ctx, out: &mut String) {
    let start = *i;
    match chars.get(start) {
        Some('{') => {
            if let Some(end) = chars[start..].iter().position(|&c| c == '}') {
                let name: String = chars[start + 1..start + end].iter().collect();
                out.push_str(&variable(&name, ctx));
                *i = start + end + 1;
            } else {
                out.push('$');
            }
        }
        Some(&c) if c == '?' || c == '$' || c == '#' || c == '0' => {
            out.push_str(&variable(&c.to_string(), ctx));
            *i += 1;
        }
        Some(&c) if c.is_ascii_alphabetic() || c == '_' => {
            let mut end = start;
            while chars.get(end).is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_') {
                end += 1;
            }
            let name: String = chars[start..end].iter().collect();
            out.push_str(&variable(&name, ctx));
            *i = end;
        }
        _ => out.push('$'),
    }
}

fn tokenize(line: &str, ctx: &Ctx) -> Result<Vec<Tok>, &'static str> {
    let chars: Vec<char> = line.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    let home = ctx.user.home;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' => i += 1,
            '#' => break,
            '|' => {
                toks.push(Tok::Pipe);
                i += 1;
            }
            '&' => return Err("running commands in the background is not supported yet"),
            '>' if chars.get(i + 1) == Some(&'>') => {
                toks.push(Tok::Append);
                i += 2;
            }
            '>' => {
                toks.push(Tok::Out);
                i += 1;
            }
            '<' => {
                toks.push(Tok::In);
                i += 1;
            }
            _ => {
                let mut word = String::new();
                let mut glob = false;
                if c == '~' && matches!(chars.get(i + 1), None | Some('/') | Some(' ')) {
                    word.push_str(home);
                    i += 1;
                }
                while i < chars.len() {
                    let c = chars[i];
                    match c {
                        ' ' | '\t' | '|' | '&' | ';' | '>' | '<' => break,
                        '\\' => {
                            if let Some(&n) = chars.get(i + 1) {
                                word.push(n);
                            }
                            i += 2;
                        }
                        '\'' => {
                            let end = chars[i + 1..].iter().position(|&c| c == '\'').ok_or("missing closing '")?;
                            word.extend(&chars[i + 1..i + 1 + end]);
                            i += end + 2;
                        }
                        '"' => {
                            i += 1;
                            loop {
                                match chars.get(i) {
                                    None => return Err("missing closing \""),
                                    Some('"') => {
                                        i += 1;
                                        break;
                                    }
                                    Some('\\') if matches!(chars.get(i + 1), Some('"' | '\\' | '$')) => {
                                        word.push(chars[i + 1]);
                                        i += 2;
                                    }
                                    Some('$') => {
                                        i += 1;
                                        read_variable(&chars, &mut i, ctx, &mut word);
                                    }
                                    Some(&c) => {
                                        word.push(c);
                                        i += 1;
                                    }
                                }
                            }
                        }
                        '$' => {
                            i += 1;
                            read_variable(&chars, &mut i, ctx, &mut word);
                        }
                        _ => {
                            if matches!(c, '*' | '?' | '[') {
                                glob = true;
                            }
                            word.push(c);
                            i += 1;
                        }
                    }
                }
                toks.push(Tok::Word(word, glob));
            }
        }
        if toks.len() > MAX_WORDS {
            return Err("line too long");
        }
    }
    Ok(toks)
}

fn expand(word: String, glob: bool, cwd: &str, out: &mut Vec<String>) {
    if !glob || !pattern::has_glob(&word) {
        out.push(word);
        return;
    }
    let absolute = word.starts_with('/');
    let parts: Vec<&str> = word.split('/').filter(|p| !p.is_empty()).collect();
    let mut found: Vec<String> = vfs::with(|fs| {
        let start = if absolute { vfs::ROOT } else { fs.resolve(vfs::ROOT, cwd).unwrap_or(vfs::ROOT) };
        let mut level: Vec<(usize, String)> = alloc::vec![(start, String::new())];
        for part in &parts {
            let mut next = Vec::new();
            for (dir, prefix) in &level {
                if pattern::has_glob(part) {
                    let Ok(children) = fs.children(*dir) else { continue };
                    for c in children {
                        if let Some(n) = fs.node(c).filter(|n| pattern::glob(part, &n.name)) {
                            next.push((c, alloc::format!("{prefix}{}{}", if prefix.is_empty() && !absolute { "" } else { "/" }, n.name)));
                        }
                    }
                } else if let Ok(c) = fs.lookup(*dir, part) {
                    next.push((c, alloc::format!("{prefix}{}{part}", if prefix.is_empty() && !absolute { "" } else { "/" })));
                }
            }
            level = next;
        }
        level.into_iter().map(|(_, p)| p).collect()
    })
    .unwrap_or_default();
    if found.is_empty() {
        out.push(word);
    } else {
        found.sort();
        out.extend(found);
    }
}

fn build(toks: &[Tok], cwd: &str) -> Result<Vec<Command>, &'static str> {
    let mut pipeline = Vec::new();
    for part in toks.split(|t| *t == Tok::Pipe) {
        let mut cmd = Command { args: Vec::new(), input: None, output: None };
        let mut it = part.iter();
        while let Some(t) = it.next() {
            match t {
                Tok::Word(w, g) => expand(w.clone(), *g, cwd, &mut cmd.args),
                Tok::Out | Tok::Append | Tok::In => {
                    let Some(Tok::Word(target, _)) = it.next() else { return Err("syntax error: missing file name after redirection") };
                    match t {
                        Tok::In => cmd.input = Some(target.clone()),
                        _ => cmd.output = Some((target.clone(), *t == Tok::Append)),
                    }
                }
                _ => return Err("syntax error"),
            }
        }
        if cmd.args.is_empty() {
            return Err("syntax error near |");
        }
        pipeline.push(cmd);
    }
    Ok(pipeline)
}

fn run_pipeline(pipeline: Vec<Command>, ctx: &mut Ctx) -> i32 {
    let mut input: Option<Vec<u8>> = None;
    let mut status = 0;
    let count = pipeline.len();
    for (i, cmd) in pipeline.into_iter().enumerate() {
        if let Some(path) = &cmd.input {
            match commands::read_file(ctx, path) {
                Ok(data) => input = Some(data),
                Err(e) => {
                    println!("sh: {path}: {}", e.text());
                    return 1;
                }
            }
        }
        let last = i + 1 == count;
        let mut out = if last && cmd.output.is_none() { Out::Console } else { Out::Buffer(Vec::new()) };
        status = commands::run(ctx, &cmd.args, input.as_deref(), &mut out);
        if let Some((path, append)) = &cmd.output {
            if let Out::Buffer(data) = &out
                && let Err(e) = commands::write_file(ctx, path, data, *append)
            {
                println!("sh: {path}: {}", e.text());
                status = 1;
            }
            out = Out::Buffer(Vec::new());
        }
        input = match out {
            Out::Buffer(b) => Some(b),
            Out::Console => None,
        };
        if ctx.interrupted || ctx.logout || ctx.action.is_some() {
            break;
        }
    }
    if ctx.interrupted { 130 } else { status }
}

#[derive(Clone, Copy, PartialEq)]
enum Sep {
    Semi,
    And,
    Or,
}

fn split_list(line: &str) -> Result<Vec<(String, Option<Sep>)>, &'static str> {
    let chars: Vec<char> = line.chars().collect();
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    let mut word_start = true;
    while i < chars.len() {
        let c = chars[i];
        let sep = match c {
            '\\' => {
                cur.extend(&chars[i..(i + 2).min(chars.len())]);
                i += 2;
                word_start = false;
                continue;
            }
            '\'' => {
                let end = chars[i + 1..].iter().position(|&x| x == '\'').ok_or("missing closing '")?;
                cur.extend(&chars[i..i + end + 2]);
                i += end + 2;
                word_start = false;
                continue;
            }
            '"' => {
                let mut j = i + 1;
                loop {
                    match chars.get(j) {
                        None => return Err("missing closing \""),
                        Some('\\') => j += 2,
                        Some('"') => break,
                        _ => j += 1,
                    }
                }
                cur.extend(&chars[i..=j]);
                i = j + 1;
                word_start = false;
                continue;
            }
            '#' if word_start => break,
            ';' => Some((Sep::Semi, 1)),
            '&' if chars.get(i + 1) == Some(&'&') => Some((Sep::And, 2)),
            '|' if chars.get(i + 1) == Some(&'|') => Some((Sep::Or, 2)),
            _ => None,
        };
        match sep {
            Some((sep, len)) => {
                parts.push((core::mem::take(&mut cur), Some(sep)));
                i += len;
                word_start = true;
            }
            None => {
                cur.push(c);
                word_start = matches!(c, ' ' | '\t' | '|' | '>' | '<');
                i += 1;
            }
        }
    }
    parts.push((cur, None));
    Ok(parts)
}

pub fn run_line(line: &str, ctx: &mut Ctx) -> i32 {
    let parts = match split_list(line) {
        Ok(p) => p,
        Err(e) => {
            println!("sh: {e}");
            return 2;
        }
    };
    for (k, (text, sep)) in parts.iter().enumerate() {
        let joins = |s: &Option<Sep>| s.is_some_and(|s| s != Sep::Semi);
        if text.trim().is_empty() && (joins(sep) || (k > 0 && joins(&parts[k - 1].1))) {
            println!("sh: syntax error near {}", if joins(sep) { "&& or ||" } else { "the end of the line" });
            return 2;
        }
    }
    let mut status = ctx.status;
    let mut skip = false;
    for (text, sep) in parts {
        if !skip && !text.trim().is_empty() {
            let toks = match tokenize(&text, ctx) {
                Ok(t) => t,
                Err(e) => {
                    println!("sh: {e}");
                    return 2;
                }
            };
            if !toks.is_empty() {
                match build(&toks, ctx.cwd) {
                    Ok(pipeline) => {
                        status = run_pipeline(pipeline, ctx);
                        ctx.status = status;
                    }
                    Err(e) => {
                        println!("sh: {e}");
                        return 2;
                    }
                }
            }
        }
        if ctx.interrupted || ctx.logout || ctx.action.is_some() {
            return status;
        }
        skip = match sep {
            Some(Sep::And) => status != 0,
            Some(Sep::Or) => status == 0,
            _ => false,
        };
    }
    status
}
