use std::io::Write;

use launchd::client;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "help" | "-h" | "--help") {
        match client::request(&[String::from("help")]) {
            Ok(r) => print!("{}", r.text),
            Err(_) => println!("Usage: launchctl <subcommand> ... (launchd is not running)"),
        }
        std::process::exit(if args.is_empty() { 64 } else { 0 });
    }
    let paths_from = match args[0].as_str() {
        "load" | "unload" => 1,
        "bootstrap" | "bootout" => 2,
        _ => usize::MAX,
    };
    let mut skip = false;
    for a in args.iter_mut().skip(paths_from) {
        if skip {
            skip = false;
            continue;
        }
        if matches!(a.as_str(), "-D" | "-S") {
            skip = true;
            continue;
        }
        if !a.starts_with('-') && (a.contains('/') || a.ends_with(".plist")) {
            *a = client::absolute(a);
        }
    }
    match client::request(&args) {
        Ok(r) => {
            if r.status == 0 {
                print!("{}", r.text);
                let _ = std::io::stdout().flush();
            } else {
                eprint!("{}", r.text);
            }
            std::process::exit(r.status);
        }
        Err(e) => {
            eprintln!("launchctl: {e}");
            std::process::exit(1);
        }
    }
}
