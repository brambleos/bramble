use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::{self, Ctx, Out};
use super::{app, files, pattern, script};
use crate::{console, println, vfs};

const MAX_WORDS: usize = 1024;

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Out,
    Append,
    In,
    Dup,
    Here,
}

#[derive(Clone, PartialEq)]
enum Tok {
    Word(String, bool),
    Pipe,
    Redir(usize, Op),
}

struct Redir {
    fd: usize,
    op: Op,
    target: String,
}

struct Command {
    args: Vec<String>,
    redirs: Vec<Redir>,
}

#[derive(Clone, PartialEq)]
enum Target {
    Console,
    Next,
    File(String),
}

const FD_REDIRS: usize = 10;
const OPEN_GROUP: &str = "missing closing )";
const OPEN_DOC: &str = "here-document not ended";

fn variable(name: &str, ctx: &Ctx) -> String {
    match name {
        "?" => ctx.status.to_string(),
        "$" => ctx.pid.max(1).to_string(),
        "#" => script::count(ctx.pid).to_string(),
        "@" | "*" => script::all(ctx.pid).join(" "),
        _ if name.bytes().all(|b| b.is_ascii_digit()) => script::param(ctx.pid, name.parse().unwrap_or(usize::MAX)).unwrap_or_else(|| if name == "0" { "sh".to_string() } else { String::new() }),
        _ => ctx.env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default(),
    }
}

fn braced(inner: &str, ctx: &mut Ctx) -> String {
    if let Some(name) = inner.strip_prefix('#').filter(|n| !n.is_empty()) {
        return variable(name, ctx).chars().count().to_string();
    }
    let end = inner.char_indices().find(|&(k, c)| !(c.is_ascii_alphanumeric() || c == '_' || (k == 0 && matches!(c, '?' | '$' | '#' | '@' | '*')))).map_or(inner.len(), |(k, _)| k);
    let (name, op) = inner.split_at(end);
    let value = variable(name, ctx);
    let set = !value.is_empty() || ctx.env.iter().any(|(k, _)| k == name) || name.parse::<usize>().is_ok_and(|n| script::param(ctx.pid, n).is_some());
    let (colon, rest) = op.strip_prefix(':').map_or((false, op), |r| (true, r));
    let Some(o) = rest.chars().next() else { return value };
    let empty = if colon { value.is_empty() } else { !set };
    match o {
        '-' if empty => expand_word(&rest[1..], ctx),
        '+' => if empty { String::new() } else { expand_word(&rest[1..], ctx) },
        '=' if empty => {
            let word = expand_word(&rest[1..], ctx);
            commands::set_env(ctx.env, name, &word);
            word
        }
        '#' | '%' if !colon => {
            let longest = rest[1..].starts_with(o);
            let pat = expand_word(&rest[if longest { 2 } else { 1 }..], ctx);
            let mut cuts: Vec<usize> = value.char_indices().map(|(k, _)| k).chain(core::iter::once(value.len())).collect();
            if (o == '#') == longest {
                cuts.reverse();
            }
            let hit = |k: usize| pattern::matches(pat.as_bytes(), if o == '#' { &value.as_bytes()[..k] } else { &value.as_bytes()[k..] }, false);
            match cuts.into_iter().find(|&k| hit(k)) {
                Some(k) if o == '#' => value[k..].to_string(),
                Some(k) => value[..k].to_string(),
                None => value,
            }
        }
        _ => value,
    }
}

fn expand_word(word: &str, ctx: &mut Ctx) -> String {
    let chars: Vec<char> = word.chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while let Some(&c) = chars.get(i) {
        i += 1;
        match c {
            '$' => read_variable(&chars, &mut i, ctx, &mut out),
            '\\' | '"' | '\'' if c != '\\' || i < chars.len() => {
                if c == '\\' {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn substitute(body: &str, ctx: &mut Ctx) -> String {
    let (cwd, env, logout) = (ctx.cwd.clone(), ctx.env.clone(), ctx.logout);
    script::begin_capture(ctx.pid);
    run_line(body, ctx);
    let out = script::end_capture(ctx.pid);
    (*ctx.cwd, *ctx.env, ctx.logout) = (cwd, env, logout);
    let mut text = String::from_utf8_lossy(&out).into_owned();
    while text.ends_with('\n') {
        text.pop();
    }
    text
}

fn substitution(chars: &[char], i: usize) -> Option<(usize, usize)> {
    match chars.get(i)? {
        '$' if chars.get(i + 1) == Some(&'(') && chars.get(i + 2) != Some(&'(') => Some((i + 2, closing(chars, i + 1)?)),
        '`' => Some((i + 1, i + 1 + chars[i + 1..].iter().position(|&c| c == '`')?)),
        _ => None,
    }
}

fn read_variable(chars: &[char], i: &mut usize, ctx: &mut Ctx, out: &mut String) {
    let start = *i;
    match chars.get(start) {
        Some('(') if chars.get(start + 1) == Some(&'(') => out.push('$'),
        Some('(') => {
            if let Some((from, end)) = substitution(chars, start - 1) {
                let body: String = chars[from..end].iter().collect();
                out.push_str(&substitute(&body, ctx));
                *i = end + 1;
            } else {
                out.push('$');
            }
        }
        Some('{') => {
            if let Some(end) = chars[start..].iter().position(|&c| c == '}') {
                let name: String = chars[start + 1..start + end].iter().collect();
                out.push_str(&braced(&name, ctx));
                *i = start + end + 1;
            } else {
                out.push('$');
            }
        }
        Some(&c) if c.is_ascii_digit() || matches!(c, '?' | '$' | '#' | '@' | '*') => {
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

fn tokenize(line: &str, ctx: &mut Ctx) -> Result<Vec<Tok>, &'static str> {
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
            '>' | '<' => toks.push(redirection(&chars, &mut i, if c == '>' { 1 } else { 0 })),
            '0'..='9' if matches!(chars.get(i + 1), Some('>' | '<')) => {
                let fd = c as usize - '0' as usize;
                i += 1;
                toks.push(redirection(&chars, &mut i, fd));
            }
            _ if words_of_all(&chars, i).is_some() => {
                i += words_of_all(&chars, i).unwrap_or(0);
                toks.extend(script::all(ctx.pid).into_iter().map(|a| Tok::Word(a, false)));
            }
            '$' if chars.get(i + 2) == Some(&'(') && chars.get(i + 1) == Some(&'(') => return Err("$(( )) arithmetic is not supported yet"),
            '\\' if chars.get(i + 1) == Some(&'\n') => i += 2,
            _ if substitution(&chars, i).is_some_and(|(_, end)| chars.get(end + 1).is_none_or(|c| matches!(c, ' ' | '\t' | ';' | '|' | '&' | '>' | '<'))) => {
                let Some((from, end)) = substitution(&chars, i) else { break };
                let body: String = chars[from..end].iter().collect();
                toks.extend(substitute(&body, ctx).split_ascii_whitespace().map(|w| Tok::Word(w.to_string(), false)));
                i = end + 1;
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
                            if let Some(&n) = chars.get(i + 1).filter(|&&n| n != '\n') {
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
                                    Some('`') if substitution(&chars, i).is_some() => {
                                        let Some((from, end)) = substitution(&chars, i) else { break };
                                        let body: String = chars[from..end].iter().collect();
                                        word.push_str(&substitute(&body, ctx));
                                        i = end + 1;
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
                        '`' if substitution(&chars, i).is_some() => {
                            let Some((from, end)) = substitution(&chars, i) else { break };
                            let body: String = chars[from..end].iter().collect();
                            word.push_str(&substitute(&body, ctx));
                            i = end + 1;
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

fn words_of_all(chars: &[char], i: usize) -> Option<usize> {
    let n = [&['"', '$', '@', '"'][..], &['$', '@'][..]].into_iter().find(|p| chars[i..].starts_with(p))?.len();
    chars.get(i + n).is_none_or(|c| matches!(c, ' ' | '\t' | ';' | '|' | '&' | '>' | '<')).then_some(n)
}

fn redirection(chars: &[char], i: &mut usize, fd: usize) -> Tok {
    let input = chars[*i] == '<';
    *i += 1;
    let op = match chars.get(*i) {
        Some('<') if input && chars.get(*i + 1) == Some(&'<') => {
            *i += 2;
            Op::Here
        }
        Some('&') => {
            *i += 1;
            Op::Dup
        }
        Some('>') if !input => {
            *i += 1;
            Op::Append
        }
        _ if input => Op::In,
        _ => Op::Out,
    };
    Tok::Redir(fd, op)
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
        let mut cmd = Command { args: Vec::new(), redirs: Vec::new() };
        let mut it = part.iter();
        while let Some(t) = it.next() {
            match t {
                Tok::Word(w, g) => expand(w.clone(), *g, cwd, &mut cmd.args),
                Tok::Redir(fd, op) => {
                    let Some(Tok::Word(target, _)) = it.next() else { return Err("syntax error: missing file name after redirection") };
                    if *op == Op::Dup && target != "-" && !target.parse::<usize>().is_ok_and(|n| n < FD_REDIRS) {
                        return Err("syntax error: bad file descriptor after >& or <&");
                    }
                    cmd.redirs.push(Redir { fd: *fd, op: *op, target: target.clone() });
                }
                Tok::Pipe => return Err("syntax error"),
            }
        }
        if cmd.args.is_empty() {
            return Err("syntax error near |");
        }
        pipeline.push(cmd);
    }
    Ok(pipeline)
}

fn exec(ctx: &mut Ctx, cmd: Command) -> i32 {
    let args = &cmd.args[1..];
    if args.is_empty() {
        let mut fds: files::Stdio = (0..3).map(|fd| Some(app::inherited(ctx.pid, fd))).collect();
        if redirect_fds(ctx, &cmd.redirs, &mut fds).is_err() {
            return 1;
        }
        app::relend(ctx.pid, fds);
        return 0;
    }
    let (words, env) = commands::with_assignments(ctx, args, |ctx, words| (words.to_vec(), ctx.env.clone()));
    let shell = words.first().is_some_and(|w| w == "sh" || w == "/bin/sh");
    let path = if shell { None } else { commands::app_path(ctx.cwd, args) };
    if !super::group::in_shell(ctx.pid) || !(shell || path.is_some()) {
        let status = run_pipeline(alloc::vec![Command { args: args.to_vec(), redirs: cmd.redirs }], ctx);
        ctx.logout = true;
        return status;
    }
    let mut fds = Vec::new();
    for r in &cmd.redirs {
        let fd = match r.op {
            Op::Dup if r.target == "-" => super::group::Fd::Close,
            Op::Dup => super::group::Fd::Dup(r.target.parse().unwrap_or(0)),
            Op::Here => super::group::Fd::Open(files::shared(files::Desc::Pipe(files::PipeEnd::filled(r.target.clone().into_bytes())))),
            op => match commands::open_redirect(ctx, &r.target, op != Op::In, op == Op::Append) {
                Ok(d) => super::group::Fd::Open(files::shared(d)),
                Err(e) => {
                    println!("sh: {}: {}", r.target, e.text());
                    return 1;
                }
            },
        };
        fds.push((r.fd, fd));
    }
    let image = match path {
        Some(path) => match commands::with_assignments(ctx, args, |ctx, args| app::load(ctx, &path, args)) {
            Ok(loaded) => super::group::Image::App(alloc::boxed::Box::new(loaded)),
            Err(status) => return status,
        },
        None => {
            let once = script::invocation(ctx.pid, &words);
            let terminal = !cmd.redirs.iter().any(|r| r.fd == 0) && matches!(&*app::inherited(ctx.pid, 0).borrow(), files::Desc::Terminal | files::Desc::Pty(_));
            let interactive = once.is_none() && (terminal || words.iter().any(|a| a == "-i"));
            super::group::Image::Shell { once, env, interactive }
        }
    };
    super::group::exec(ctx.pid, image, fds, ctx.cwd.clone());
    ctx.logout = true;
    0
}

fn group(text: &str, ctx: &mut Ctx) -> i32 {
    let chars: Vec<char> = text.chars().collect();
    let Some(end) = closing(&chars, 0) else { return 2 };
    let body: String = chars[1..end].iter().collect();
    let rest: String = chars[end + 1..].iter().collect();
    let toks = match tokenize(&rest, ctx) {
        Ok(t) => t,
        Err(e) => {
            println!("sh: {e}");
            return 2;
        }
    };
    let mut redirs = Vec::new();
    let mut it = toks.into_iter();
    while let Some(t) = it.next() {
        match (t, it.next()) {
            (Tok::Redir(fd, op), Some(Tok::Word(target, _))) => redirs.push(Redir { fd, op, target }),
            _ => {
                println!("sh: syntax error after )");
                return 2;
            }
        }
    }
    let saved: files::Stdio = (0..3).map(|fd| Some(app::inherited(ctx.pid, fd))).collect();
    let mut fds = saved.clone();
    if redirect_fds(ctx, &redirs, &mut fds).is_err() {
        return 1;
    }
    let to_file = redirs.iter().rev().find(|r| r.fd == 1 && matches!(r.op, Op::Out | Op::Append)).map(|r| r.target.clone());
    app::relend(ctx.pid, fds);
    let (cwd, env, logout) = (ctx.cwd.clone(), ctx.env.clone(), ctx.logout);
    let sink = to_file.as_ref().filter(|_| !console::capturing()).map(|_| console::capture());
    let mut status = run_line(&body, ctx);
    let captured = sink.map(console::end_capture).unwrap_or_default();
    (*ctx.cwd, *ctx.env, ctx.logout) = (cwd, env, logout);
    app::relend(ctx.pid, saved);
    if let Some(path) = to_file
        && !captured.is_empty()
        && let Err(e) = commands::write_file(ctx, &path, &captured, true)
    {
        println!("sh: {path}: {}", e.text());
        status = 1;
    }
    status
}

fn closing(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '\'' => i += chars[i + 1..].iter().position(|&x| x == '\'')? + 1,
            '"' => {
                i += 1;
                while chars.get(i)? != &'"' {
                    i += if chars[i] == '\\' { 2 } else { 1 };
                }
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

pub fn incomplete(line: &str) -> bool {
    (line.len() - line.trim_end_matches('\\').len()) & 1 == 1 || matches!(split_list(line), Err(e) if e == OPEN_GROUP || e == OPEN_DOC)
}

fn doc_start(chars: &[char], i: usize, docs: &mut Vec<(String, bool, bool, Option<String>)>) -> Result<(String, usize), &'static str> {
    let mut j = i + 2;
    let strip = chars.get(j) == Some(&'-');
    j += strip as usize;
    while chars.get(j).is_some_and(|c| matches!(c, ' ' | '\t')) {
        j += 1;
    }
    let start = j;
    while chars.get(j).is_some_and(|c| !matches!(c, ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')')) {
        j += 1;
    }
    let raw: String = chars[start..j].iter().collect();
    let word: String = raw.chars().filter(|c| !matches!(c, '\'' | '"' | '\\')).collect();
    if word.is_empty() {
        return Err("syntax error: missing word after <<");
    }
    let quoted = raw != word;
    docs.push((word, strip, quoted, None));
    Ok((format!("<<<\u{1}{}\u{1}", docs.len() - 1), j))
}

fn doc_bodies(chars: &[char], i: &mut usize, docs: &mut [(String, bool, bool, Option<String>)]) -> Result<(), &'static str> {
    for (word, strip, _, body) in docs.iter_mut().filter(|d| d.3.is_none()) {
        let mut text = String::new();
        loop {
            if *i >= chars.len() {
                return Err(OPEN_DOC);
            }
            let end = chars[*i..].iter().position(|&c| c == '\n').map_or(chars.len(), |p| *i + p);
            let line: String = chars[*i..end].iter().collect();
            let line = if *strip { line.trim_start_matches('\t') } else { &line };
            *i = end + 1;
            if line == word {
                break;
            }
            text.push_str(line);
            text.push('\n');
        }
        *body = Some(text);
    }
    Ok(())
}

fn doc_text(quoted: bool, body: &str) -> String {
    if quoted { format!("'{}'", body.replace('\'', "'\\''")) } else { format!("\"{}\"", body.replace('"', "\\\"")) }
}

fn run_pipeline(mut pipeline: Vec<Command>, ctx: &mut Ctx) -> i32 {
    if pipeline[0].args[0] == "!" {
        pipeline[0].args.remove(0);
        if pipeline[0].args.is_empty() {
            return 1;
        }
        return if run_pipeline(pipeline, ctx) == 0 { 1 } else { 0 };
    }
    if pipeline.len() == 1 && pipeline[0].args[0] == "exec" {
        return exec(ctx, pipeline.remove(0));
    }
    for cmd in pipeline.iter_mut().filter(|c| c.args.len() > 1 && c.args[0] == "exec") {
        cmd.args.remove(0);
    }
    let mut input: Option<Vec<u8>> = None;
    let mut status = 0;
    let count = pipeline.len();
    let keep = script::capturing(ctx.pid);
    let mut i = 0;
    while i < count {
        let apps = pipeline[i..].iter().take_while(|c| commands::app_path(ctx.cwd, &c.args).is_some()).count();
        if apps > 0 {
            let last = i + apps == count && !keep;
            let (s, data) = run_apps(ctx, &pipeline[i..i + apps], input.take(), last);
            status = s;
            input = (!last).then_some(data);
            i += apps;
        } else {
            status = run_builtin(ctx, &pipeline[i], &mut input, i + 1 == count && !keep);
            i += 1;
        }
        if ctx.interrupted || ctx.logout || ctx.action.is_some() {
            break;
        }
    }
    if keep && let Some(data) = input.take() {
        script::keep(ctx.pid, data);
    }
    if ctx.interrupted { 130 } else { status }
}

fn redirect_fds(ctx: &Ctx, redirs: &[Redir], fds: &mut files::Stdio) -> Result<(), ()> {
    for r in redirs {
        if fds.len() <= r.fd {
            fds.resize(r.fd + 1, None);
        }
        let desc = match r.op {
            Op::Dup if r.target == "-" => None,
            Op::Dup => {
                let from = r.target.parse::<usize>().unwrap_or(0);
                match fds.get(from).cloned().flatten() {
                    Some(d) => Some(d),
                    None => {
                        println!("sh: {}: Bad file descriptor", r.target);
                        return Err(());
                    }
                }
            }
            Op::Here => Some(files::shared(files::Desc::Pipe(files::PipeEnd::filled(r.target.clone().into_bytes())))),
            op => match commands::open_redirect(ctx, &r.target, op != Op::In, op == Op::Append) {
                Ok(d) => Some(files::shared(d)),
                Err(e) => {
                    println!("sh: {}: {}", r.target, e.text());
                    return Err(());
                }
            },
        };
        fds[r.fd] = desc;
    }
    Ok(())
}

fn run_apps(ctx: &mut Ctx, cmds: &[Command], input: Option<Vec<u8>>, last: bool) -> (i32, Vec<u8>) {
    let capture = (!last).then(files::PipeEnd::pair);
    let (reader, mut capture_end) = match capture {
        Some((r, w)) => (Some(files::shared(files::Desc::Pipe(r))), Some(w)),
        None => (None, None),
    };
    let mut prev = input.map(|d| files::shared(files::Desc::Pipe(files::PipeEnd::filled(d))));
    let mut specs = Vec::new();
    for (k, cmd) in cmds.iter().enumerate() {
        let stdin = prev.take().unwrap_or_else(|| app::inherited(ctx.pid, 0));
        let stdout = if k + 1 < cmds.len() {
            let (r, w) = files::PipeEnd::pair();
            prev = Some(files::shared(files::Desc::Pipe(r)));
            files::shared(files::Desc::Pipe(w))
        } else if let Some(w) = capture_end.take() {
            files::shared(files::Desc::Pipe(w))
        } else {
            app::inherited(ctx.pid, 1)
        };
        let mut fds: files::Stdio = alloc::vec![Some(stdin), Some(stdout), Some(app::inherited(ctx.pid, 2))];
        let ok = redirect_fds(ctx, &cmd.redirs, &mut fds).is_ok();
        specs.push(app::Spec { args: cmd.args.clone(), stdio: fds, ok });
    }
    app::launch(ctx, specs, reader)
}

fn run_builtin(ctx: &mut Ctx, cmd: &Command, input: &mut Option<Vec<u8>>, last: bool) -> i32 {
    let mut targets = [Target::Console, if last { Target::Console } else { Target::Next }, Target::Console];
    for r in &cmd.redirs {
        match r.op {
            Op::Here if r.fd == 0 => *input = Some(r.target.clone().into_bytes()),
            Op::In if r.fd == 0 => match commands::read_file(ctx, &r.target) {
                Ok(data) => *input = Some(data),
                Err(e) => {
                    println!("sh: {}: {}", r.target, e.text());
                    *input = None;
                    return 1;
                }
            },
            Op::Out | Op::Append => {
                if let Err(e) = commands::write_file(ctx, &r.target, &[], r.op == Op::Append) {
                    println!("sh: {}: {}", r.target, e.text());
                    *input = None;
                    return 1;
                }
                if (1..=2).contains(&r.fd) {
                    targets[r.fd] = Target::File(r.target.clone());
                }
            }
            Op::Dup if (1..=2).contains(&r.fd) => {
                if let Ok(from @ 1..=2) = r.target.parse::<usize>() {
                    targets[r.fd] = targets[from].clone();
                }
            }
            _ => {}
        }
    }
    let [_, stdout, stderr] = targets;
    let capture_err = stderr != Target::Console && !console::capturing();
    let mut out = if stdout == Target::Console && !capture_err { Out::Console } else { Out::Buffer(Vec::new()) };
    let sink = capture_err.then(console::capture);
    let status = commands::run(ctx, &cmd.args, input.as_deref(), &mut out);
    let err = sink.map(console::end_capture).unwrap_or_default();
    let data = match out {
        Out::Buffer(b) => b,
        Out::Console => Vec::new(),
    };
    let mut next = Vec::new();
    let mut status = status;
    for (target, bytes) in [(stdout, data), (stderr, err)] {
        match target {
            Target::Console => {
                if !bytes.is_empty() {
                    ctx.emit(&mut Out::Console, &bytes);
                }
            }
            Target::Next => next.extend_from_slice(&bytes),
            Target::File(path) => {
                if let Err(e) = commands::write_file(ctx, &path, &bytes, true) {
                    println!("sh: {path}: {}", e.text());
                    status = 1;
                }
            }
        }
    }
    *input = (!last).then_some(next);
    status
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
    let mut docs = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        let sep = match c {
            '<' if chars[i..].starts_with(&['<', '<', '<']) => {
                cur.push_str("<<<");
                i += 3;
                word_start = false;
                continue;
            }
            '<' if chars.get(i + 1) == Some(&'<') => {
                let (mark, next) = doc_start(&chars, i, &mut docs)?;
                cur.push_str(&mark);
                i = next;
                word_start = false;
                continue;
            }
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
                        Some('$' | '`') if substitution(&chars, j).is_some() => j = substitution(&chars, j).map_or(j, |(_, end)| end + 1),
                        Some('$') if chars.get(j + 1) == Some(&'(') && chars.get(j + 2) != Some(&'(') => return Err(OPEN_GROUP),
                        _ => j += 1,
                    }
                }
                cur.extend(&chars[i..=j]);
                i = j + 1;
                word_start = false;
                continue;
            }
            '$' | '`' if substitution(&chars, i).is_some() => {
                let end = substitution(&chars, i).map_or(i, |(_, end)| end);
                cur.extend(&chars[i..=end]);
                i = end + 1;
                word_start = false;
                continue;
            }
            '$' if chars.get(i + 1) == Some(&'(') && chars.get(i + 2) != Some(&'(') => return Err(OPEN_GROUP),
            '(' if cur.trim().is_empty() => {
                let end = closing(&chars, i).ok_or(OPEN_GROUP)?;
                cur.extend(&chars[i..=end]);
                i = end + 1;
                word_start = false;
                continue;
            }
            '#' if word_start => {
                i += chars[i..].iter().position(|&x| x == '\n').unwrap_or(chars.len() - i);
                continue;
            }
            ';' | '\n' => Some((Sep::Semi, 1)),
            '&' if chars.get(i + 1) == Some(&'&') => Some((Sep::And, 2)),
            '|' if chars.get(i + 1) == Some(&'|') => Some((Sep::Or, 2)),
            _ => None,
        };
        match sep {
            Some((sep, len)) => {
                parts.push((core::mem::take(&mut cur), Some(sep)));
                i += len;
                word_start = true;
                if c == '\n' {
                    doc_bodies(&chars, &mut i, &mut docs)?;
                }
            }
            None => {
                cur.push(c);
                word_start = matches!(c, ' ' | '\t' | '|' | '>' | '<');
                i += 1;
            }
        }
    }
    parts.push((cur, None));
    if docs.iter().any(|d| d.3.is_none()) {
        return Err(OPEN_DOC);
    }
    for (k, (_, _, quoted, body)) in docs.iter().enumerate() {
        let mark = format!("\u{1}{k}\u{1}");
        if let Some(part) = parts.iter_mut().find(|p| p.0.contains(&mark)) {
            part.0 = part.0.replace(&mark, &doc_text(*quoted, body.as_deref().unwrap_or("")));
        }
    }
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
        if !skip && text.trim_start().starts_with('(') {
            status = group(text.trim_start(), ctx);
            ctx.status = status;
        } else if !skip && !text.trim().is_empty() {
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
        if !skip && status != 0 && !text.trim().is_empty() && !text.trim_start().starts_with("! ") && !matches!(sep, Some(Sep::And | Sep::Or)) && script::errexit(ctx.pid) {
            ctx.logout = true;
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
