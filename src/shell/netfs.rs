use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::{Ctx, Out, opts, usage_error};
use super::users::{Input, wipe};
use super::{Poll, Want};
use crate::netfs::{self, Kind, Options, Owner, Proto, Url, keychain};
use crate::{print, println, timer, vfs};

fn wait(ctx: &mut Ctx, until: u64) -> bool {
    if ctx.poll() {
        return true;
    }
    ctx.sleep_until(until);
    ctx.poll()
}

fn say(ctx: &mut Ctx, out: &mut Out, s: &str) {
    if !ctx.emit(out, s.as_bytes()) {
        print!("{s}");
    }
}

fn ask_yes(ctx: &mut Ctx, prompt: &str) -> bool {
    print!("{prompt}");
    let mut answer = String::new();
    loop {
        let until = timer::now() + timer::us_to_ticks(1_000_000);
        match (ctx.tick)(Some(until), Want::Byte) {
            Poll::Idle => {}
            Poll::Interrupt | Poll::Hangup => {
                ctx.interrupt();
                return false;
            }
            Poll::Byte(b'\r' | b'\n') => {
                println!();
                return matches!(answer.trim(), "y" | "Y" | "yes" | "Yes");
            }
            Poll::Byte(0x7F | 0x08) => {
                if answer.pop().is_some() {
                    print!("\x08 \x08");
                }
            }
            Poll::Byte(b) if (0x20..0x7F).contains(&b) && answer.len() < 8 => {
                answer.push(b as char);
                print!("{}", b as char);
            }
            Poll::Byte(_) => {}
        }
    }
}

fn point_arg(a: Option<&String>) -> Result<Option<String>, String> {
    let Some(p) = a else { return Ok(None) };
    let p = p.trim_end_matches('/');
    match p.strip_prefix("/Volumes/") {
        Some(name) if !name.is_empty() && !name.contains('/') => Ok(Some(name.to_string())),
        _ => Err(String::from("the mount point must be a new folder in /Volumes, such as /Volumes/Share")),
    }
}

struct Plan<'a> {
    cmd: &'a str,
    url: Url,
    opts: Options,
    prompt: bool,
    remember: Option<bool>,
    show: bool,
}

fn attach(ctx: &mut Ctx, mut p: Plan, input: Option<&[u8]>) -> i32 {
    let owner = Owner::of(&ctx.user);
    let mut piped = Input { piped: input };
    let mut typed = false;
    loop {
        let remember = p.remember.unwrap_or(false);
        let r = {
            let mut w = |t| wait(ctx, t);
            netfs::connect_with(&p.url, &p.opts, &owner, remember, &mut w)
        };
        match r {
            Ok(point) => {
                if let Some(pw) = p.url.password.take() {
                    wipe(pw);
                }
                if p.show {
                    println!("{point}");
                }
                return 0;
            }
            Err(e) if p.prompt && !typed && (e.kind == Kind::NeedPassword || (e.kind == Kind::Auth && p.url.password.is_none())) => {
                let who = p.url.user.clone().unwrap_or_default();
                let Some(pw) = piped.secret(ctx, &format!("Password for {who} on {}: ", p.url.host)) else { return ctx.end(1) };
                p.url.password = Some(pw);
                typed = true;
                if p.remember.is_none() && input.is_none() {
                    p.remember = Some(ask_yes(ctx, "Remember this password in your keychain? [y/N] "));
                }
            }
            Err(e) => {
                if let Some(pw) = p.url.password.take() {
                    wipe(pw);
                }
                println!("{}: {}: {}", p.cmd, p.url.text(), e.text);
                return ctx.end(if e.kind == Kind::BadUrl { 64 } else { 1 });
            }
        }
    }
}

fn parse(cmd: &str, text: &str, want: Proto) -> Option<Url> {
    match netfs::parse_url(text) {
        Ok(u) if u.proto == want => Some(u),
        Ok(_) => {
            usage_error(cmd, if want == Proto::Smb { "expected //[user[:password]@]server[:port]/share" } else { "expected server:/path" });
            None
        }
        Err(e) => {
            usage_error(cmd, &e.text);
            None
        }
    }
}

fn options(cmd: &str, o: &super::commands::Opts) -> Option<Options> {
    let mut opts = Options::default();
    for (c, v) in &o.flags {
        if *c == 'o'
            && let Err(e) = opts.apply(v)
        {
            usage_error(cmd, &e.text);
            return None;
        }
    }
    Some(opts)
}

pub fn mount_smbfs(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("mount_smbfs", a, "Nk", "o") else { return 64 };
    let (Some(src), 1..=2) = (o.ops.first(), o.ops.len()) else {
        usage_error("mount_smbfs", "expected //[user[:password]@]server[:port]/share [/Volumes/NAME]");
        return 64;
    };
    let Some(url) = parse("mount_smbfs", src, Proto::Smb) else { return 64 };
    let Some(mut opts) = options("mount_smbfs", &o) else { return 64 };
    match point_arg(o.ops.get(1)) {
        Ok(p) => opts.point = p,
        Err(e) => {
            usage_error("mount_smbfs", &e);
            return 64;
        }
    }
    attach(ctx, Plan { cmd: "mount_smbfs", url, opts, prompt: !o.has('N'), remember: Some(o.has('k')), show: false }, input)
}

pub fn mount_nfs(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("mount_nfs", a, "", "o") else { return 64 };
    let (Some(src), 1..=2) = (o.ops.first(), o.ops.len()) else {
        usage_error("mount_nfs", "expected server:/path [/Volumes/NAME]");
        return 64;
    };
    let Some(url) = parse("mount_nfs", src, Proto::Nfs) else { return 64 };
    let Some(mut opts) = options("mount_nfs", &o) else { return 64 };
    match point_arg(o.ops.get(1)) {
        Ok(p) => opts.point = p,
        Err(e) => {
            usage_error("mount_nfs", &e);
            return 64;
        }
    }
    attach(ctx, Plan { cmd: "mount_nfs", url, opts, prompt: false, remember: Some(false), show: false }, input)
}

pub fn open(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("open", a, "", "") else { return 64 };
    let [target] = o.ops.as_slice() else {
        usage_error("open", "expected one smb:// or nfs:// address");
        return 64;
    };
    let lower = target.to_ascii_lowercase();
    if !(lower.starts_with("smb://") || lower.starts_with("cifs://") || lower.starts_with("nfs://")) {
        println!("open: {target}: only smb:// and nfs:// addresses can be opened from the shell");
        return 1;
    }
    let url = match netfs::parse_url(target) {
        Ok(u) => u,
        Err(e) => {
            println!("open: {target}: {}", e.text);
            return 64;
        }
    };
    if url.proto == Proto::Smb && url.share().is_empty() {
        return view_shares(ctx, url, false, input, &mut Out::Console);
    }
    let prompt = url.proto == Proto::Smb;
    attach(ctx, Plan { cmd: "open", url, opts: Options::default(), prompt, remember: None, show: true }, input)
}

fn view_shares(ctx: &mut Ctx, mut url: Url, all: bool, input: Option<&[u8]>, out: &mut Out) -> i32 {
    let owner = Owner::of(&ctx.user);
    let mut piped = Input { piped: input };
    let mut typed = false;
    loop {
        let r = {
            let mut w = |t| wait(ctx, t);
            netfs::shares_with(&url, &owner, &mut w)
        };
        match r {
            Ok(list) => {
                if let Some(pw) = url.password.take() {
                    wipe(pw);
                }
                let list: Vec<_> = list.into_iter().filter(|s| all || (s.disk() && !s.hidden())).collect();
                let mut text = format!("{:<32} {:<8} {}\n", "Share", "Type", "Comments");
                text.push_str("-------------------------------\n");
                for s in &list {
                    text.push_str(&format!("{:<32} {:<8} {}\n", s.name, s.kind_name(), s.comment));
                }
                text.push_str(&format!("\n{} share{} listed\n", list.len(), if list.len() == 1 { "" } else { "s" }));
                say(ctx, out, &text);
                return 0;
            }
            Err(e) if !typed && url.user.is_some() && (e.kind == Kind::NeedPassword || (e.kind == Kind::Auth && url.password.is_none())) => {
                let who = url.user.clone().unwrap_or_default();
                let Some(pw) = piped.secret(ctx, &format!("Password for {who} on {}: ", url.host)) else { return ctx.end(1) };
                url.password = Some(pw);
                typed = true;
            }
            Err(e) => {
                if let Some(pw) = url.password.take() {
                    wipe(pw);
                }
                println!("smbutil: {}: {}", url.server(), e.text);
                return ctx.end(1);
            }
        }
    }
}

pub fn smbutil(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    match a.first().map(String::as_str) {
        Some("view") => {
            let Some(o) = opts("smbutil", &a[1..], "NAg", "") else { return 64 };
            let [target] = o.ops.as_slice() else {
                usage_error("smbutil", "expected view //[user[:password]@]server[:port]");
                return 64;
            };
            let Some(mut url) = parse("smbutil", target, Proto::Smb) else { return 64 };
            if o.has('g') || o.has('A') {
                url.user = None;
            }
            view_shares(ctx, url, true, if o.has('N') { Some(b"") } else { input }, out)
        }
        Some("statshares") => {
            let mut text = format!("{:<24} {:<8} {:<9} {:<10} {}\n", "Mounted on", "Kind", "State", "Login", "Server and session");
            for m in netfs::mounts() {
                let kind = if m.proto == Proto::Smb { "smbfs" } else { "nfs" };
                let login = if m.user.is_empty() { "guest" } else { &m.user };
                text.push_str(&format!("{:<24} {kind:<8} {:<9} {login:<10} {} ({})\n", m.point, if m.online { "online" } else { "offline" }, m.url, m.detail));
            }
            say(ctx, out, &text);
            0
        }
        Some("lookup") => {
            let [_, name] = a else {
                usage_error("smbutil", "expected lookup NAME");
                return 64;
            };
            let r = {
                let mut w = |t| wait(ctx, t);
                netfs::resolve(name, &mut w)
            };
            match r {
                Ok(ip) => {
                    say(ctx, out, &format!("IP address of {name}: {}\n", crate::net::show(ip)));
                    0
                }
                Err(e) => {
                    println!("smbutil: {}", e.text);
                    ctx.end(1)
                }
            }
        }
        _ => {
            usage_error("smbutil", "expected view, statshares -a or lookup");
            64
        }
    }
}

pub fn showmount(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("showmount", a, "e", "o") else { return 64 };
    let ([host], true) = (o.ops.as_slice(), o.has('e')) else {
        usage_error("showmount", "expected -e SERVER[:RPCBIND-PORT]");
        return 64;
    };
    let r = {
        let mut w = |t| wait(ctx, t);
        netfs::exports(host, None, &mut w)
    };
    match r {
        Ok(list) => {
            let mut text = format!("Exports list on {host}:\n");
            for (dir, groups) in list {
                let who = if groups.is_empty() { String::from("Everyone") } else { groups.join(" ") };
                text.push_str(&format!("{dir:<32} {who}\n"));
            }
            say(ctx, out, &text);
            0
        }
        Err(e) => {
            println!("showmount: {host}: {}", e.text);
            ctx.end(1)
        }
    }
}

pub fn mount(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("mount", a, "", "to") else { return 64 };
    if !o.ops.is_empty() {
        let kind = o.get('t').map(str::to_ascii_lowercase);
        let src = &o.ops[0];
        let nfs = match kind.as_deref() {
            Some("smbfs" | "smb" | "cifs") => false,
            Some("nfs") => true,
            Some(k) => {
                println!("mount: {k}: only smbfs and nfs can be mounted by hand; disks mount themselves");
                return 1;
            }
            None => !(src.starts_with("//") || src.to_ascii_lowercase().starts_with("smb://")),
        };
        let mut args: Vec<String> = Vec::new();
        if let Some(v) = o.get('o') {
            args.push(String::from("-o"));
            args.push(v.to_string());
        }
        args.extend(o.ops.iter().cloned());
        return if nfs { mount_nfs(ctx, &args, input, out) } else { mount_smbfs(ctx, &args, input, out) };
    }
    let nets = netfs::mounts();
    let Some(vols) = vfs::with(|fs| fs.volumes()) else { return 1 };
    let mut text = String::from("ramfs on / (ramfs, local)\n");
    for v in vols {
        match nets.iter().find(|m| m.point == v.path) {
            Some(m) => {
                let kind = if m.proto == Proto::Smb { "smbfs" } else { "nfs" };
                let who = crate::accounts::list().into_iter().find(|x| x.uid == m.owner).map_or_else(|| m.owner.to_string(), |x| x.name.to_string());
                text.push_str(&format!(
                    "{} on {} ({kind}, nodev, nosuid{}, mounted by {who}{})\n",
                    m.url,
                    v.path,
                    if v.read_only { ", read-only" } else { "" },
                    if m.online { "" } else { ", server connection interrupted" }
                ));
            }
            None => {
                let dev = if v.device.is_empty() { String::from("none") } else { format!("/dev/{}", v.device) };
                text.push_str(&format!("{dev} on {} ({}, local{})\n", v.path, v.kind.to_ascii_lowercase(), if v.read_only { ", read-only" } else { "" }));
            }
        }
    }
    say(ctx, out, &text);
    0
}

pub fn umount(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("umount", a, "f", "") else { return 64 };
    if o.ops.is_empty() {
        usage_error("umount", "expected a mount point such as /Volumes/Share");
        return 64;
    }
    let mut status = 0;
    for target in &o.ops {
        let t = target.trim_end_matches('/');
        if netfs::mounts().iter().any(|m| m.point == t || m.url == t) {
            if let Err(e) = netfs::unmount(t, ctx.user.uid) {
                println!("umount: {}", e.text);
                status = 1;
            }
            continue;
        }
        if ctx.user.uid != 0 {
            println!("umount: {t}: only root can unmount disks from the shell; use Eject in Files");
            status = 1;
            continue;
        }
        let r = vfs::with(|fs| {
            let id = fs.resolve(vfs::ROOT, t)?;
            match fs.volume_of(id) {
                Some(root) if root == id => fs.eject(id),
                _ => Err(vfs::Error::NotFound),
            }
        });
        match r {
            Some(Ok(_)) => {}
            Some(Err(vfs::Error::NotFound)) => {
                println!("umount: {t}: not a mounted volume");
                status = 1;
            }
            Some(Err(e)) => {
                println!("umount: {t}: {}", e.text());
                status = 1;
            }
            None => {
                println!("umount: {t}: the file system is busy");
                status = 1;
            }
        }
    }
    ctx.end(status)
}

pub fn keychain(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let owner = Owner::of(&ctx.user);
    match a.first().map(String::as_str) {
        None | Some("list") => match keychain::list(&owner) {
            Ok(list) => {
                let mut text = String::new();
                for (server, user) in list {
                    text.push_str(&format!("{server}\t{user}\n"));
                }
                say(ctx, out, &text);
                0
            }
            Err(e) => {
                println!("keychain: {e}");
                1
            }
        },
        Some("forget") if (2..=3).contains(&a.len()) => {
            let server = match netfs::parse_url(&a[1]) {
                Ok(u) => u.server(),
                Err(e) => {
                    println!("keychain: {}", e.text);
                    return 64;
                }
            };
            match keychain::forget(&owner, &server, a.get(2).map(String::as_str)) {
                Ok(0) => {
                    println!("keychain: nothing saved for {server}");
                    1
                }
                Ok(_) => 0,
                Err(e) => {
                    println!("keychain: {e}");
                    1
                }
            }
        }
        _ => {
            usage_error("keychain", "expected list or forget smb://SERVER [USER]");
            64
        }
    }
}
