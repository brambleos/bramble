use std::ffi::CString;
use std::io::BufRead;

use launchd::sys;

const USAGE: &str = "Usage: logger [-i] [-s] [-t tag] [-p facility.level] [message ...]\n";

fn level(text: &str) -> Option<i32> {
    let (facility, level) = match text.split_once('.') {
        Some((f, l)) => (f, l),
        None => ("user", text),
    };
    let f = match facility {
        "kern" => 0,
        "user" => 1,
        "mail" => 2,
        "daemon" => 3,
        "auth" => 4,
        "syslog" => 5,
        "lpr" => 6,
        "news" => 7,
        "cron" => 9,
        f if f.starts_with("local") => 16 + f[5..].parse::<i32>().ok().filter(|n| (0..8).contains(n))?,
        _ => return None,
    };
    let l = match level {
        "emerg" | "panic" => 0,
        "alert" => 1,
        "crit" => 2,
        "err" | "error" => 3,
        "warning" | "warn" => 4,
        "notice" => 5,
        "info" => 6,
        "debug" => 7,
        _ => return None,
    };
    Some(f << 3 | l)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut tag = std::env::var("USER").unwrap_or_else(|_| String::from("logger"));
    let mut priority = 1 << 3 | 5;
    let mut option = 0;
    let mut words = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-t" => tag = it.next().cloned().unwrap_or_default(),
            "-p" => match it.next().and_then(|p| level(p)) {
                Some(p) => priority = p,
                None => {
                    eprint!("logger: unknown priority\n{USAGE}");
                    std::process::exit(64);
                }
            },
            "-i" => option |= sys::LOG_PID,
            "-s" => option |= 32,
            "-h" | "--help" => {
                print!("{USAGE}");
                return;
            }
            "--" => {
                words.extend(it.by_ref().cloned());
            }
            w => words.push(w.to_string()),
        }
    }
    let ident = CString::new(tag).unwrap_or_default();
    unsafe { sys::openlog(ident.as_ptr(), option, sys::LOG_USER) };
    let send = |text: &str| {
        let text = CString::new(text.replace('\0', " ")).unwrap_or_default();
        unsafe { sys::syslog(priority, c"%s".as_ptr(), text.as_ptr()) };
    };
    if words.is_empty() {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            send(&line);
        }
    } else {
        send(&words.join(" "));
    }
    unsafe { sys::closelog() };
}
