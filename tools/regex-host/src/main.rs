//! Host harness: runs the product regex engine (src/shell/pattern.rs, the
//! same file that ships) against the recorded BSD grep/sed corpus
//! (corpus.tsv, recorded by gen_corpus.py on macOS BSD grep 2.6.0 / sed).
//!
//! The command glue below (flag parsing, per-line output rules) mirrors
//! the grep/sed builtins in src/shell/commands.rs so the same observable
//! behaviour is checked on both sides.
#![allow(dead_code, unused_variables)]

extern crate alloc;

#[path = "../../../src/shell/pattern.rs"]
mod pattern;

use pattern::{Mode, Regex};

/// Undo the corpus escapes: \\ \n \t \r.
fn unesc(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            match b[i + 1] {
                b'x' if i + 3 < b.len() => {
                    let hex = &s[i + 2..i + 4];
                    match u8::from_str_radix(hex, 16) {
                        Ok(v) => {
                            out.push(v);
                            i += 4;
                            continue;
                        }
                        Err(_) => out.push(b[i + 1]),
                    }
                }
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                _ => out.push(b[i + 1]),
            }
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Minimal mirror of commands.rs::opts for short options.
struct Opts {
    flags: Vec<(char, String)>,
    ops: Vec<String>,
}

impl Opts {
    fn has(&self, c: char) -> bool {
        self.flags.iter().any(|(f, _)| *f == c)
    }
    fn val(&self, c: char) -> Option<&str> {
        self.flags.iter().rev().find(|(f, _)| *f == c).map(|(_, v)| v.as_str())
    }
}

/// The options are read by the kernel's own parser, so that the check tests the
/// real one; `None` is what the shell answers with a usage line.
fn opts_parse(args: &[String], flags: &str, valued: &str) -> Option<Opts> {
    let long: &[(&str, &str)] = pattern::LONG_OPTS;
    let flat = match pattern::getopt(args, flags, valued, long) {
        Ok(o) => o,
        Err(_) => return None,
    };
    Some(Opts {
        flags: flat.flags.iter().map(|f| (f.0, f.1.clone())).collect(),
        ops: flat.ops.clone(),
    })
}


// ---------------------------------------------------------------------------
// grep
// ---------------------------------------------------------------------------

fn run_grep(argv: &[String], data: &str) -> (i32, String, String) {
    let Some(o) = opts_parse(argv, pattern::GREP_FLAGS, pattern::GREP_VALUED) else {
        return (2, String::new(), String::new());
    };
    let patterns: Vec<String> = if o.val('e').is_some() {
        let mut v = Vec::new();
        for f in o.flags.iter().filter(|(c, _)| *c == 'e') {
            v.push(f.1.clone());
        }
        v
    } else {
        let mut ops = o.ops.clone();
        ops.retain(|p| p != "-");
        if ops.is_empty() {
            return (2, String::new(), String::new());
        }
        vec![ops.remove(0)]
    };
    let fold = o.has('i') || o.has('y');
    // The last of -E / -F wins (BSD).
    let fixed = match o
        .flags
        .iter()
        .rev()
        .find(|(c, _)| *c == 'E' || *c == 'F')
        .map(|(c, _)| *c)
    {
        Some('F') => true,
        _ => false,
    };
    let mut res = Vec::new();
    for p in patterns.iter().flat_map(|p| p.split('\n')) {
        match Regex::new(p, fold, fixed, o.has('E')) {
            Ok(r) => res.push(r),
            Err(e) => return (2, String::new(), format!("grep: {e}\n")),
        }
    }
    let refs: Vec<&Regex> = res.iter().collect();
    let limit = match o.val('m') {
        Some(v) => match pattern::parse_max(v) {
            Ok(n) => Some(n),
            Err(m) => return (2, String::new(), format!("grep: {m}\n")),
        },
        None => None,
    };
    let recursive = o.has('r') || o.has('R');
    let prefix = if o.has('H') || recursive { "(standard input)" } else { "" };
    let gf = pattern::GrepFlags {
        invert: o.has('v'),
        only_match: o.has('o'),
        line_no: o.has('n'),
        whole: o.has('x'),
        word: o.has('w'),
        count: o.has('c'),
        quiet: o.has('q'),
        list: o.has('l'),
        no_match: o.has('L'),
        max: limit,
        prefix,
    };
    let gr = pattern::grep_input(&refs, &gf, data.as_bytes(), || false);
    let mut out = String::from_utf8_lossy(&gr.out).into_owned();
    if o.has('q') {
        return (if gr.matched { 0 } else { 1 }, String::new(), String::new());
    }
    if o.has('c') {
        out.push_str(&format!("{}\n", gr.count));
    } else if (o.has('l') && gr.count > 0) || (o.has('L') && gr.count == 0) {
        out.push_str("(standard input)\n");
    }
    (if gr.matched { 0 } else { 1 }, out, String::new())
}

// ---------------------------------------------------------------------------
// sed
// ---------------------------------------------------------------------------

/// Put the lines a `w` command collected into their files. The first writing of
/// a name makes the file and the ones after it add to it. A name that cannot be
/// opened ends the run the way the Mac's sed ends it: the message is said, the
/// status is 1, and the output not yet handed out is dropped.
fn write_wrote(
    wrote: &[(Vec<u8>, Vec<u8>)],
    out: &mut Vec<u8>,
    errtext: &mut String,
    status: &mut i32,
) -> bool {
    use std::io::Write;
    for (name, data) in wrote {
        let path = String::from_utf8_lossy(name).into_owned();
        // The file was opened, and emptied, when the script was read: all that
        // is left is to add what this run collected to the end of it.
        let r = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .write(true)
            .open(&path);
        match r {
            Ok(mut f) => {
                let _ = f.write_all(data);
            }
            Err(e) => {
                // The operating system's own words, without the number it adds.
                let text = e.to_string();
                let brief = text.split(" (os error").next().unwrap_or(&text);
                errtext.push_str(&format!("sed: {path}: {brief}\n"));
                out.clear();
                *status = 1;
                return false;
            }
        }
    }
    true
}

fn run_sed(argv: &[String], data: &str) -> (i32, String, String) {
    let Some(o) = opts_parse(argv, pattern::SED_FLAGS, pattern::SED_VALUED) else {
        return (2, String::new(), String::new());
    };
    let quiet = o.has('n');
    let mode = if o.has('E') { Mode::Ere } else { Mode::Bre };
    // The script is the -e arguments in order, or the first operand when there
    // is no -e or -f. Each is a piece of its own: the text of an `a` does not
    // reach into the next one.
    let mut pieces: Vec<String> = Vec::new();
    let mut given = false;
    let mut operands: Vec<String> = Vec::new();
    let mut seen_script = false;
    for f in o.flags.iter() {
        if f.0 == 'e' || f.0 == 'f' {
            given = true;
            pieces.push(f.1.clone());
        }
    }
    for p in o.ops.iter() {
        if p == "-" {
            continue;
        }
        if !given && !seen_script {
            seen_script = true;
            pieces.push(p.clone());
            continue;
        }
        operands.push(p.clone());
    }
    let all: Vec<pattern::SedPiece<'_>> = pieces.iter().map(|p| pattern::SedPiece::arg(p.as_str())).collect();
    let cmds = match pattern::parse_sed_scripts(&all, mode) {
        Ok(c) => c,
        Err(e) => return (1, String::new(), format!("{}\n", e.display())),
    };
    // Several files are one stream, so they are run through the same SedRun and
    // the line count goes on across them. The recorder wrote the inputs as the
    // parts of `data` split on \x1f: the first is stdin, the rest belong to the
    // `@` operands in order.
    let parts: Vec<&str> = data.split('\x1f').collect();
    let mut run = pattern::SedRun::new(&cmds);
    let mut got: Vec<u8> = Vec::new();
    let mut err: Option<pattern::SedErr> = None;
    // The recorder put stdin first, then one part per `@`, in order. With -e or
    // -f every operand is a file, and a file that is not there is reported and
    // walked past: the rest of the input is still edited.
    let mut files: Vec<&[u8]> = Vec::new();
    let mut missing = 0usize;
    if operands.is_empty() {
        files.push(parts.first().copied().unwrap_or("").as_bytes());
    } else {
        let mut next = 1usize;
        for a in operands.iter() {
            if a == "@" {
                files.push(parts.get(next).copied().unwrap_or("").as_bytes());
                next += 1;
            } else {
                missing += 1;
            }
        }
    }
    let mut status = if missing > 0 { 1 } else { 0 };
    let mut errtext = String::new();
    // The files a `w` names are opened before a line is read, in the order the
    // script gives them, and the first opening of a name empties the file. What
    // cannot be opened ends the run there, with nothing else said.
    let mut opened: Vec<Vec<u8>> = Vec::new();
    for name in pattern::sed_wfiles(&cmds) {
        if opened.contains(&name) {
            continue;
        }
        let path = String::from_utf8_lossy(&name).into_owned();
        match std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
        {
            Ok(_) => opened.push(name),
            Err(e) => {
                let brief = e.to_string();
                let brief = brief.split(" (os error").next().unwrap_or(&brief);
                return (1, String::new(), format!("sed: {path}: {brief}\n"));
            }
        }
    }
    for (i, body) in files.iter().enumerate() {
        let last_file = i + 1 == files.len();
        // The sink is built afresh for every file, so that the output collected
        // so far can be given back whole when a `w` file cannot be opened.
        let mut keep = |b: &[u8]| {
            got.extend_from_slice(b);
            true
        };
        let mut sink = pattern::Sink::new(&mut keep);
        let r = pattern::sed_run(&cmds, body, quiet, &mut run, last_file, &mut sink, || false);
        sink.flush();
        drop(sink);
        drop(keep);
        let broke_w = !write_wrote(&r.wrote, &mut got, &mut errtext, &mut status);
        if broke_w {
            break;
        }
        if let Some(e) = r.err {
            err = Some(e);
            break;
        }
        if r.quit || r.stopped {
            break;
        }
    }
    let out = String::from_utf8_lossy(&got).into_owned();
    for name in operands.iter().filter(|a| *a != "@") {
        errtext.push_str(&format!("sed: {name}: No such file or directory\n"));
    }
    if let Some(e) = err {
        errtext.push_str(&format!("{}\n", e.display()));
        status = 1;
    }
    (status, out, errtext)
}

// ---------------------------------------------------------------------------

fn cmd_limits() {
    use std::time::Instant;
    // How deep can nesting go before the parser runs out of stack, and what
    // does the user get? The kernel has a small stack, so this must be a
    // message, not a crash.
    for n in [10usize, 50, 100, 1000, 10_000, 100_000] {
        for ext in [false, true] {
            let open = if ext { "(" } else { "\\(" };
            let close = if ext { ")" } else { "\\)" };
            let pat = open.repeat(n) + "a" + &close.repeat(n);
            let t = Instant::now();
            let r = std::panic::catch_unwind(|| pattern::Regex::new(&pat, false, false, ext));
            let d = t.elapsed();
            match r {
                Ok(Ok(_)) => println!("depth {n:>6} {}: built in {:.1} ms", if ext {"ERE"} else {"BRE"}, d.as_secs_f64() * 1e3),
                Ok(Err(e)) => println!("depth {n:>6} {}: refused: {e}", if ext {"ERE"} else {"BRE"}),
                Err(_) => println!("depth {n:>6} {}: PANIC or crash", if ext {"ERE"} else {"BRE"}),
            }
        }
    }
    // The size of the machine a counted repetition would build.
    for pat in ["a{255}", "((a{255}){255}){255}", "(a|a){250}{250}", "([a-z]{20}){20}"] {
        let t = Instant::now();
        let r = std::panic::catch_unwind(|| pattern::Regex::new(pat, false, false, true));
        let d = t.elapsed();
        match r {
            Ok(Ok(_)) => println!("size {pat:<22} built in {:.1} ms", d.as_secs_f64() * 1e3),
            Ok(Err(e)) => println!("size {pat:<22} refused: {e}"),
            Err(_) => println!("size {pat:<22} PANIC"),
        }
    }
    // Time on a long line, for patterns with no back references: nothing here
    // may grow with the square of the line.
    for n in [10_000usize, 100_000] {
        let line = "a".repeat(n);
        for pat in ["(a*)*", "(a|a)*b", "(.*)(.*)(.*)(.*)x", "a*b", "aaaaaaaaaa"] {
            if std::env::var("ONLY").is_ok() && !pat.contains(&std::env::var("ONLY").unwrap()) {
                continue;
            }
            eprintln!("  trying {pat} on {n}");
            let Ok(re) = pattern::Regex::new(pat, false, false, true) else { continue };
            let t = Instant::now();
            let hit = re.matches_from(line.as_bytes(), 0);
            let d = t.elapsed();
            println!("time {pat:<18} line {n:>7} {:.1} ms -> {:?}", d.as_secs_f64() * 1e3, hit.map(|x| (x.0, (x.1 - x.0))));
        }
        // and the same with a back reference, where the matcher does backtrack
        let line2 = "a".repeat(n.min(10_000));
        for (pat, ext) in [
            ("(a*)*\\1b", true),
            ("(a|b)*\\1", true),
            ("(a|aa)*\\1b", true),
        ] {
            let Ok(re) = pattern::Regex::new(pat, false, false, ext) else { continue };
            let t = Instant::now();
            let hit = re.matches_from(line.as_bytes(), 0);
            let d = t.elapsed();
            println!(
                "time {pat:<18} line {n:>7} {:.1} ms -> {:?}{}",
                d.as_secs_f64() * 1e3,
                hit.map(|x| (x.0, x.1 - x.0)),
                if re.over() { " REFUSED (over budget)" } else { "" }
            );
        }
        let _ = &line2;
    }
}

fn cmd_dfuzz(seed: u64, rounds: usize) {
    let mut st = seed | 1;
    let mut rnd = move || {
        st ^= st << 13;
        st ^= st >> 7;
        st ^= st << 17;
        st
    };
    let chars = b"ab()|*+?{}[]^$\\.,12";
    let (mut compared, mut diff, mut skipped) = (0usize, 0usize, 0usize);
    for round in 0..rounds {
        let len = 1 + (rnd() as usize) % 9;
        let pat: String = (0..len)
            .map(|_| chars[(rnd() as usize) % chars.len()] as char)
            .collect();
        let line: String = (0..(rnd() as usize) % 20)
            .map(|_| if rnd() % 2 == 0 { 'a' } else { 'b' })
            .collect();
        for ext in [false, true] {
            let Ok(re) = pattern::Regex::new(&pat, false, false, ext) else {
                skipped += 1;
                continue;
            };
            let mine = re.matches_from(line.as_bytes(), 0).is_some();
            let mut cmd = std::process::Command::new("/usr/bin/grep");
            if ext {
                cmd.arg("-E");
            }
            let out = cmd
                .arg("-e")
                .arg(&pat)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            let Ok(mut child) = out else {
                skipped += 1;
                continue;
            };
            use std::io::Write;
            // The line goes over as a line, so an empty one is an empty
                // line and not the absence of input.
                let _ = child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(format!("{line}\n").as_bytes());
            let got = child.wait_with_output().ok();
            let Some(got) = got else {
                skipped += 1;
                continue;
            };
            if !matches!(got.status.code(), Some(0) | Some(1)) {
                // The Mac refused the pattern; nothing to compare.
                skipped += 1;
                continue;
            }
            compared += 1;
            let theirs = got.status.code() == Some(0);
            if theirs != mine {
                diff += 1;
                if diff < 8 {
                    println!(
                        "DIFF round {round} pattern {pat:?} line {line:?} ext {ext}: mac {theirs}, ours {mine}"
                    );
                }
            }
        }
    }
    println!(
        "dfuzz seed {seed}: {compared} compared with /usr/bin/grep, {diff} differences, {skipped} not comparable"
    );
}

fn cmd_fuzz(seed: u64, rounds: usize) {
    use std::time::Instant;
    // A tiny xorshift, so the run is reproducible from the seed alone.
    let mut st = seed | 1;
    let mut rnd = move || {
        st ^= st << 13;
        st ^= st >> 7;
        st ^= st << 17;
        st
    };
    let chars = b"ab()|*+?{}[]^$\\.,12";
    let mut built = 0;
    let mut slow = 0;
    let mut worst = 0f64;
    let mut worst_pat = String::new();
    for round in 0..rounds {
        let n = 1 + (rnd() as usize) % 24;
        let mut pat = String::new();
        for _ in 0..n {
            pat.push(chars[(rnd() as usize) % chars.len()] as char);
        }
        let ln = (rnd() as usize) % 40;
        let line: String = (0..ln).map(|_| if rnd() % 2 == 0 { 'a' } else { 'b' }).collect();
        for ext in [false, true] {
            let t = Instant::now();
            let r = std::panic::catch_unwind(|| {
                let Ok(re) = pattern::Regex::new(&pat, false, false, ext) else {
                    return None;
                };
                Some(re.matches_from(line.as_bytes(), 0))
            });
            let d = t.elapsed().as_secs_f64() * 1e3;
            match r {
                Err(_) => {
                    println!("PANIC seed {seed} round {round} pattern {pat:?} line {line:?} ext {ext}");
                    return;
                }
                Ok(None) => {}
                Ok(Some(_)) => built += 1,
            }
            if d > 50.0 {
                slow += 1;
                if slow < 4 {
                    println!("slow {d:.1} ms pattern {pat:?} line {line:?} ext {ext}");
                }
            }
            if d > worst {
                worst = d;
                worst_pat = format!("{pat:?} on {line:?} (ext {ext})");
            }
        }
    }
    println!("fuzz seed {seed} rounds {rounds}: {built} matches, {slow} over 50 ms, worst {worst:.2} ms [{worst_pat}]");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("limits") => {
            cmd_limits();
            return;
        }
        Some("match") => {
            // match PATTERN TEXT [ext|bre]  -- leftmost-longest span, or "none"
            let (pat, text) = (args[2].as_str(), args[3].as_str());
            let ext = args.get(4).map(|x| x == "ext").unwrap_or(false);
            let fold = args.iter().any(|x| x == "fold");
            let re = match pattern::Regex::new(pat, fold, false, ext) {
                Ok(r) => r,
                Err(e) => {
                    println!("error: {e}");
                    return;
                }
            };
            let hit = re.matches_from(text.as_bytes(), 0);
            println!(
                "{:?}{}",
                hit.map(|(s, e)| (s, e, text[s..e].to_string())),
                if re.over() { " (over budget)" } else { "" }
            );
            return;
        }
        Some("dfuzz") => {
            // dfuzz SEED ROUNDS: random patterns, and the Mac's own grep says
            // whether each line matches. Every round spends one process, so
            // this is the small cousin of `fuzz`, not a substitute for it.
            let seed = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(1);
            let rounds = args.get(3).map(|s| s.parse().unwrap()).unwrap_or(500);
            cmd_dfuzz(seed, rounds);
            return;
        }
        Some("fuzz") => {
            let seed = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(1);
            let rounds = args.get(3).map(|s| s.parse().unwrap()).unwrap_or(2000);
            cmd_fuzz(seed, rounds);
            return;
        }
        _ => {}
    }
    let path = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| "corpus.tsv".to_string());
    let text = std::fs::read_to_string(&path).expect("corpus");
    let mut pass = 0;
    let mut fail = 0;
    let mut fails: Vec<String> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 6 {
            continue;
        }
        let tool = parts[0];
        let argv: Vec<String> = parts[1].split('~').map(|s| unesc(s)).collect();
        let data = unesc(parts[2]);
        let want_rc: i32 = parts[3].parse().unwrap_or(0);
        let want_out = unesc(parts[4]);
        let want_err = unesc(parts[5]);
        let (rc, out, err) = if tool == "grep" {
            run_grep(&argv, &data)
        } else {
            run_sed(&argv, &data)
        };
        if rc == want_rc && out == want_out && err == want_err {
            pass += 1;
        } else {
            fail += 1;
            fails.push(format!(
                "case {} [{tool}] argv={:?}\n  data={:?}",
                n + 1,
                argv,
                data
            ));
            fails.push(format!(
                "  want rc={want_rc} out={want_out:?} err={want_err:?}"
            ));
            fails.push(format!("  got  rc={rc} out={out:?} err={err:?}"));
        }
    }
    println!("{pass} pass, {fail} fail (of {})", pass + fail);
    for f in &fails {
        eprintln!("{f}");
    }
    if fail > 0 {
        std::process::exit(1);
    }
}
