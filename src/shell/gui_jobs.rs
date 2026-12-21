use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::files::Table;
use crate::accounts::Account;
use crate::process::Kind;
use crate::syscall::{EAGAIN, EFAULT, EINVAL, ENOENT, EPERM};
use crate::task::Task;
use crate::{accounts, app, println, vfs};

const ENOEXEC: i64 = -8;
const PATH_MAX: u64 = 1024;
const ARGS_MAX: u64 = 16 << 10;
const ITEM: &str = "com.bramble.loginitem.";
const AGENTS: &str = "Library/LaunchAgents";
const ITEMS_MAX: usize = 32;

pub fn open(task: &Task, table: &Table, [path, path_len, args, args_len, uid]: [u64; 5]) -> i64 {
    if table.permissions & app::PERM_SHELL == 0 {
        return EPERM;
    }
    let uid = uid as u32;
    let caller = table.uid();
    if caller != 0 && caller != uid {
        return EPERM;
    }
    if path_len == 0 || path_len > PATH_MAX || args_len > ARGS_MAX {
        return EINVAL;
    }
    let Some(raw) = task.read(path, path_len) else { return EFAULT };
    let Ok(path) = core::str::from_utf8(&raw) else { return EINVAL };
    let args: Vec<String> = if args_len == 0 {
        Vec::new()
    } else {
        let Some(raw) = task.read(args, args_len) else { return EFAULT };
        String::from_utf8_lossy(&raw).split('\0').map(String::from).collect()
    };
    let Some(account) = accounts::by_uid(uid) else { return EINVAL };
    if !super::service::on_desktop(uid) {
        return EAGAIN;
    }
    let Some(full) = vfs::with(|fs| fs.resolve(vfs::ROOT, path).ok().map(|id| fs.path(id))).flatten() else { return ENOENT };
    let Some(head) = app::manifest_head(&full) else { return ENOENT };
    if !window_app(&head) {
        return ENOEXEC;
    }
    let name = full.rsplit('/').next().unwrap_or(&full);
    let pid = crate::process::start(1, uid, name, Kind::Window);
    crate::process::set_args(pid, &[name]);
    super::proc::request_as(pid, &full, &args, account);
    pid as i64
}

fn window_app(head: &[u8]) -> bool {
    app::manifest_value(head, "permissions").is_some_and(|p| p.split(',').any(|x| x.trim() == "window"))
}

fn agents_dir(me: &Account) -> String {
    format!("{}/{AGENTS}", me.home.trim_end_matches('/'))
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn program_of(text: &str) -> Option<String> {
    let at = text.find("<key>Program</key>")?;
    let rest = &text[at..];
    let open = rest.find("<string>")? + "<string>".len();
    let close = rest[open..].find("</string>")? + open;
    Some(unescape(rest[open..close].trim()))
}

fn items(me: &Account) -> Vec<(String, String)> {
    let dir = agents_dir(me);
    vfs::with(|fs| {
        let Ok(id) = fs.resolve(vfs::ROOT, &dir) else { return Vec::new() };
        let mut out = Vec::new();
        for kid in fs.children(id).unwrap_or_default() {
            let Some(node) = fs.node(kid) else { continue };
            if node.is_dir() || !node.name.starts_with(ITEM) || !node.name.ends_with(".plist") {
                continue;
            }
            let text = fs.read(kid).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            out.push((node.name.clone(), program_of(&text).unwrap_or_default()));
        }
        out.sort();
        out
    })
    .unwrap_or_default()
}

fn title_of(path: &str) -> String {
    app::manifest_head(path).map_or_else(|| app::display_name(&[], path), |h| app::display_name(&h, path))
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c }).collect()
}

pub fn list(me: &Account) -> String {
    let mut out = String::new();
    for (file, program) in items(me) {
        let title = if program.is_empty() { String::from(file.trim_start_matches(ITEM).trim_end_matches(".plist")) } else { title_of(&program) };
        out.push_str(&format!("item\t{}\t{}\n", clean(&program), clean(&title)));
    }
    for a in crate::winserver::assoc::apps(Some(me.home)).into_iter().filter(|a| a.window) {
        out.push_str(&format!("app\t{}\t{}\n", clean(&a.path), clean(&a.title)));
    }
    out
}

fn slug(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path).trim_end_matches(".app");
    let s: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' }).collect();
    if s.is_empty() { String::from("app") } else { s }
}

pub fn add(me: &Account, path: &str) -> Result<(), String> {
    let path = path.trim();
    let head = app::manifest_head(path).ok_or_else(|| format!("{path} is not there"))?;
    if !window_app(&head) {
        return Err(format!("{} is not an app with windows", title_of(path)));
    }
    // The loader's own refusal, said here where a person can still act on it
    // rather than at the login that never comes.
    if let Some(why) = app::packed_for(app::manifest_value(&head, "arch").as_deref()) {
        return Err(format!("{} cannot become a login item: {why}", title_of(path)));
    }
    let now = items(me);
    if now.iter().any(|(_, p)| p == path) {
        return Ok(());
    }
    if now.len() >= ITEMS_MAX {
        return Err(format!("there can be at most {ITEMS_MAX} login items"));
    }
    let base = slug(path);
    let mut label = format!("{ITEM}{base}");
    let mut n = 2;
    while now.iter().any(|(f, _)| f == &format!("{label}.plist")) {
        label = format!("{ITEM}{base}-{n}");
        n += 1;
    }
    let text = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{label}</string>\n\t<key>Program</key>\n\t<string>{}</string>\n\t<key>RunAtLoad</key>\n\t<true/>\n\t<key>LimitLoadToSessionType</key>\n\t<string>Aqua</string>\n</dict>\n</plist>\n",
        escape(path)
    );
    let dir = agents_dir(me);
    let name = format!("{label}.plist");
    vfs::with(|fs| {
        let parent = fs.mkdir_all(&dir, me.uid, me.gid).map_err(|e| format!("cannot make {dir}: {}", e.text()))?;
        let id = fs.create(parent, &name, false, me.uid, me.gid).map_err(|e| format!("cannot make {dir}/{name}: {}", e.text()))?;
        fs.write(id, text.as_bytes(), false).map_err(|e| format!("cannot write {dir}/{name}: {}", e.text()))?;
        let _ = fs.set_mode(id, 0o644);
        let _ = fs.set_owner(id, me.uid, me.gid);
        Ok::<(), String>(())
    })
    .ok_or_else(|| String::from("the file system is busy"))??;
    println!("login items: {} opens {path} at login ({dir}/{name})", me.name);
    Ok(())
}

pub fn remove(me: &Account, path: &str) -> Result<(), String> {
    let path = path.trim();
    let dir = agents_dir(me);
    let gone: Vec<String> = items(me).into_iter().filter(|(_, p)| p == path).map(|(f, _)| f).collect();
    if gone.is_empty() {
        return Err(format!("{} is not a login item", title_of(path)));
    }
    vfs::with(|fs| {
        for f in &gone {
            let file = format!("{dir}/{f}");
            if let Ok(id) = fs.resolve(vfs::ROOT, &file) {
                fs.remove(id, false).map_err(|e| format!("cannot remove {file}: {}", e.text()))?;
            }
        }
        Ok::<(), String>(())
    })
    .ok_or_else(|| String::from("the file system is busy"))??;
    println!("login items: {} no longer opens {path} at login", me.name);
    Ok(())
}
