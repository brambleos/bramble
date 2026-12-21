use alloc::borrow::Cow;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{Poll, Want};
use super::commands::{Ctx, Out};
use crate::accounts::{self, Saved};
use crate::{crypt, print, println, timer};

const WRONG_DELAY_US: u64 = 2_000_000;

/// Where a command that asks for passwords gets them: the terminal, or lines it was given.
pub(super) struct Input<'a> {
    piped: Option<Cow<'a, [u8]>>,
    at: usize,
}

impl Drop for Input<'_> {
    fn drop(&mut self) {
        if let Some(Cow::Owned(b)) = self.piped.take() {
            wipe_bytes(b);
        }
    }
}

impl<'a> Input<'a> {
    /// What the small shell's own pipe holds, if the command stands behind one.
    pub(super) fn new(input: Option<&'a [u8]>) -> Self {
        Self { piped: input.map(Cow::Borrowed), at: 0 }
    }

    /// The part that no password was taken from, for the command that sudo runs.
    fn rest(&self) -> Option<&[u8]> {
        self.piped.as_ref().map(|b| &b[self.at..])
    }

    /// The same for a command with no other use for its input: a pipe or a file that another shell gives it holds the
    /// answers too (`printf 'a\na\n' | adduser ann` in zsh). None when the user ended the wait for them.
    fn answers(ctx: &mut Ctx, input: Option<&'a [u8]>) -> Option<Self> {
        let piped = match (input, super::app::piped_stdin(ctx.pid)) {
            (Some(b), _) => Some(Cow::Borrowed(b)),
            (None, Some(desc)) => Some(Cow::Owned(super::commands::read_piped(ctx, &desc)?)),
            (None, None) => None,
        };
        Some(Self { piped, at: 0 })
    }

    pub(super) fn secret(&mut self, ctx: &mut Ctx, prompt: &str) -> Option<String> {
        if let Some(data) = &self.piped {
            let data = &data[self.at..];
            if data.is_empty() {
                return None;
            }
            let end = data.iter().position(|b| *b == b'\n').unwrap_or(data.len());
            self.at += (end + 1).min(data.len());
            let line = &data[..end];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            return Some(String::from_utf8_lossy(line).into_owned());
        }
        if super::app::piped_stdin(ctx.pid).is_some() {
            // No key press ever arrives through a pipe: waiting for one would not end.
            println!("{prompt}\nA password is typed at a terminal, and this command's input is a pipe or a file.");
            return None;
        }
        print!("{prompt}");
        let mut text = String::new();
        loop {
            let until = timer::now() + timer::us_to_ticks(1_000_000);
            match (ctx.tick)(Some(until), Want::Byte) {
                Poll::Idle => {}
                Poll::Interrupt | Poll::Hangup => {
                    ctx.interrupt();
                    wipe(text);
                    return None;
                }
                Poll::Byte(b'\r' | b'\n') => {
                    println!();
                    return Some(text);
                }
                Poll::Byte(0x04) if text.is_empty() => {
                    println!();
                    return None;
                }
                Poll::Byte(0x7F | 0x08) => {
                    text.pop();
                }
                Poll::Byte(0x15) => wipe(core::mem::take(&mut text)),
                Poll::Byte(b) if (0x20..0x7F).contains(&b) && text.len() < crypt::MAX_PASSWORD => text.push(b as char),
                Poll::Byte(_) => {}
            }
        }
    }

    fn new_password(&mut self, ctx: &mut Ctx, cmd: &str, first: &str) -> Option<String> {
        let a = self.secret(ctx, first)?;
        if let Err(e) = accounts::check_password(a.as_bytes()) {
            println!("{cmd}: {e}");
            wipe(a);
            return None;
        }
        let b = self.secret(ctx, "Type it again: ")?;
        if a != b {
            println!("{cmd}: the passwords differ, so nothing was changed");
            wipe(a);
            wipe(b);
            return None;
        }
        wipe(b);
        Some(a)
    }
}

pub(super) fn wipe(s: String) {
    wipe_bytes(s.into_bytes());
}

pub(super) fn wipe_bytes(mut bytes: Vec<u8>) {
    for b in bytes.iter_mut() {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
}

fn hash(cmd: &str, password: String) -> Option<String> {
    let result = accounts::new_hash(password.as_bytes());
    wipe(password);
    match result {
        Ok(h) => Some(h),
        Err(e) => {
            println!("{cmd}: {e}");
            None
        }
    }
}

fn saved(cmd: &str, what: &str, how: Result<Saved, String>) -> i32 {
    match how {
        Ok(Saved::Card) => {
            println!("{cmd}: {what}");
            0
        }
        Ok(Saved::Memory) => {
            if cfg!(feature = "wyse") {
                println!("{cmd}: {what} (there is no disk, so this lasts until the next restart)");
            } else {
                println!("{cmd}: {what} (there is no SD card, so this lasts until the next restart)");
            }
            0
        }
        Err(e) => {
            println!("{cmd}: {e}");
            1
        }
    }
}

fn admin(ctx: &Ctx, cmd: &str) -> bool {
    if ctx.user.is_admin() {
        return true;
    }
    println!("{cmd}: only root can do this");
    false
}

pub fn passwd(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, _: &mut Out) -> i32 {
    if a.len() > 1 {
        println!("usage: passwd [USER]");
        return 2;
    }
    let target = a.first().map(String::as_str).unwrap_or(ctx.user.name);
    let Some(account) = accounts::find(target) else {
        println!("passwd: there is no user {target}");
        return 1;
    };
    let own = account.name == ctx.user.name;
    if !own && !admin(ctx, "passwd") {
        return 1;
    }
    let Some(mut input) = Input::answers(ctx, input) else { return ctx.end(1) };
    if own {
        println!("Changing the password for {}.", account.name);
        let Some(current) = input.secret(ctx, "Current password: ") else { return ctx.end(1) };
        let ok = accounts::login(account.name, current.as_bytes()).is_some();
        wipe(current);
        if !ok {
            ctx.sleep_until(timer::now() + timer::us_to_ticks(WRONG_DELAY_US));
            println!("passwd: that is not the current password, so nothing was changed");
            return ctx.end(1);
        }
    } else {
        println!("Setting a new password for {}.", account.name);
    }
    let Some(new) = input.new_password(ctx, "passwd", "New password: ") else { return ctx.end(1) };
    let Some(h) = hash("passwd", new) else { return 1 };
    let name = account.name;
    saved("passwd", &format!("the password for {name} was changed"), accounts::change(|| accounts::set_hash(name, h)))
}

pub fn vncpasswd(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, _: &mut Out) -> i32 {
    if !a.is_empty() {
        println!("usage: vncpasswd");
        return 2;
    }
    if !admin(ctx, "vncpasswd") {
        return 1;
    }
    let Some(mut input) = Input::answers(ctx, input) else { return ctx.end(1) };
    println!("Setting the password for Screen Sharing: at least 8 characters, of which the first 8 count.");
    let Some(new) = input.new_password(ctx, "vncpasswd", "New password: ") else { return ctx.end(1) };
    let done = super::vnc::set_password(&new);
    wipe(new);
    match done {
        Ok(()) => println!("vncpasswd: the password was changed; the next viewer needs the new one"),
        Err(e) => {
            println!("vncpasswd: {e}");
            return 1;
        }
    }
    0
}

pub fn chsh(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, _: &mut Out) -> i32 {
    let (shell, rest) = match a {
        [flag, shell, rest @ ..] if flag == "-s" => (Some(shell.as_str()), rest),
        rest => (None, rest),
    };
    if rest.len() > 1 || rest.iter().any(|r| r.starts_with('-')) {
        println!("usage: chsh [-s SHELL] [USER]");
        return 2;
    }
    let target = rest.first().map(String::as_str).unwrap_or(ctx.user.name);
    let Some(account) = accounts::find(target) else {
        println!("chsh: there is no user {target}");
        return 1;
    };
    let own = account.name == ctx.user.name;
    if !own && !admin(ctx, "chsh") {
        return 1;
    }
    let listed = shells();
    let Some(shell) = shell else {
        println!("The login shell for {} is {}.", account.name, accounts::shell(account.uid));
        println!("Change it with chsh -s SHELL, using one of: {}", listed.join(" "));
        return 0;
    };
    if !listed.iter().any(|s| s == shell) {
        println!("chsh: {shell} is not listed in /etc/shells; use one of: {}", listed.join(" "));
        return 1;
    }
    if !ctx.user.is_admin() {
        let Some(mut input) = Input::answers(ctx, input) else { return ctx.end(1) };
        println!("Changing the login shell for {}.", account.name);
        let Some(current) = input.secret(ctx, &format!("Password for {}: ", account.name)) else { return ctx.end(1) };
        let ok = accounts::login(account.name, current.as_bytes()).is_some();
        wipe(current);
        if !ok {
            ctx.sleep_until(timer::now() + timer::us_to_ticks(WRONG_DELAY_US));
            println!("chsh: that is not the password, so nothing was changed");
            return ctx.end(1);
        }
    }
    let name = account.name;
    saved("chsh", &format!("the login shell for {name} is now {shell}"), accounts::change(|| accounts::set_shell(name, shell)))
}

fn shells() -> Vec<String> {
    let text = crate::vfs::with(|fs| fs.resolve(crate::vfs::ROOT, "/etc/shells").and_then(|id| fs.read(id))).and_then(Result::ok).unwrap_or_default();
    String::from_utf8_lossy(&text).lines().map(str::trim).filter(|l| l.starts_with('/')).map(String::from).collect()
}

pub fn adduser(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, _: &mut Out) -> i32 {
    let [name] = a else {
        println!("usage: adduser NAME");
        return 2;
    };
    if !admin(ctx, "adduser") {
        return 1;
    }
    if !accounts::valid_name(name) {
        println!("adduser: {name} is not a valid user name: use lower-case letters, digits, - and _, starting with a letter");
        return 1;
    }
    if accounts::find(name).is_some() {
        println!("adduser: {name} already exists");
        return 1;
    }
    let Some(mut input) = Input::answers(ctx, input) else { return ctx.end(1) };
    let Some(new) = input.new_password(ctx, "adduser", &format!("Password for {name}: ")) else { return ctx.end(1) };
    let Some(h) = hash("adduser", new) else { return 1 };
    let mut made = None;
    let result = accounts::change(|| {
        made = Some(accounts::add(name, h)?);
        Ok(())
    });
    let what = match made {
        Some(acc) => format!("added {} (uid {}) with the home folder {}", acc.name, acc.uid, acc.home),
        None => String::new(),
    };
    saved("adduser", &what, result)
}

pub fn deluser(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let [name] = a else {
        println!("usage: deluser NAME");
        return 2;
    };
    if !admin(ctx, "deluser") {
        return 1;
    }
    if name == ctx.user.name {
        println!("deluser: you cannot delete the account you are logged in as");
        return 1;
    }
    let result = accounts::change(|| accounts::remove(name).map(|_| ()));
    if result.is_ok() && accounts::listed_sudoer(name) {
        let _ = accounts::set_sudoer(name, false);
    }
    saved("deluser", &format!("deleted {name}; their home folder is kept"), result)
}

const SUDO_GRACE_US: u64 = 5 * 60 * 1_000_000;
const SUDO_TRIES: usize = 3;
static GRANTS: crate::sync::SpinLock<Vec<(u32, &'static str, u64)>> = crate::sync::SpinLock::new(Vec::new());

fn granted(pid: u32, name: &str) -> bool {
    let now = timer::now();
    let mut g = GRANTS.lock();
    g.retain(|e| e.2 > now);
    g.iter().any(|e| e.0 == pid && e.1 == name)
}

fn grant(pid: u32, name: &'static str) {
    let until = timer::now() + timer::us_to_ticks(SUDO_GRACE_US);
    let mut g = GRANTS.lock();
    g.retain(|e| !(e.0 == pid && e.1 == name));
    g.push((pid, name, until));
}

fn forget(pid: u32, name: &str) {
    GRANTS.lock().retain(|e| !(e.0 == pid && e.1 == name));
}

pub fn sudo(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    const USAGE: &str = "usage: sudo [-u USER] [-k] COMMAND [ARG]...\n       sudo -v | -l | -k";
    let (mut target, mut validate, mut list, mut kill, mut i) = ("root", false, false, false, 0);
    while let Some(w) = a.get(i).filter(|w| w.starts_with('-') && w.len() > 1) {
        match w.as_str() {
            "--" => {
                i += 1;
                break;
            }
            "-u" => {
                i += 1;
                let Some(u) = a.get(i) else {
                    println!("{USAGE}");
                    return 1;
                };
                target = u.as_str();
            }
            "-v" => validate = true,
            "-l" => list = true,
            "-k" | "-K" => kill = true,
            w if w.starts_with("-u") => target = &w[2..],
            _ => {
                println!("sudo: unknown option {w}\n{USAGE}");
                return 1;
            }
        }
        i += 1;
    }
    let cmd = &a[i..];
    let me = ctx.user;
    if kill {
        forget(ctx.pid, me.name);
        if cmd.is_empty() && !validate && !list {
            return 0;
        }
    }
    if list {
        if accounts::may_sudo(&me) {
            println!("User {} may run the following commands on bramble:\n    (ALL) ALL", me.name);
            return 0;
        }
        println!("User {} is not allowed to run sudo on bramble.", me.name);
        return 1;
    }
    if cmd.is_empty() && !validate {
        println!("{USAGE}");
        return 1;
    }
    if !accounts::may_sudo(&me) {
        println!("{} is not in the sudoers file; root can add them with usermod -aG admin {}.", me.name, me.name);
        return 1;
    }
    let Some(as_user) = accounts::find(target) else {
        println!("sudo: unknown user {target}");
        return 1;
    };
    let mut piped = Input::new(input);
    if me.uid != 0 && !granted(ctx.pid, me.name) {
        let mut ok = false;
        for attempt in 0..SUDO_TRIES {
            let Some(pw) = piped.secret(ctx, &format!("[sudo] password for {}: ", me.name)) else { return ctx.end(1) };
            ok = accounts::login(me.name, pw.as_bytes()).is_some();
            wipe(pw);
            if ok {
                break;
            }
            ctx.sleep_until(timer::now() + timer::us_to_ticks(WRONG_DELAY_US));
            if attempt + 1 < SUDO_TRIES {
                println!("Sorry, try again.");
            }
        }
        if !ok {
            println!("sudo: {SUDO_TRIES} incorrect password attempts");
            return ctx.end(1);
        }
    }
    grant(ctx.pid, me.name);
    if cmd.is_empty() {
        return 0;
    }
    let names = ["USER", "LOGNAME", "HOME", "SUDO_USER", "SUDO_UID", "SUDO_GID"];
    let saved_env: Vec<Option<String>> = names.iter().map(|n| ctx.env.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone())).collect();
    for (k, v) in [("USER", as_user.name.into()), ("LOGNAME", as_user.name.into()), ("HOME", as_user.home.into()), ("SUDO_USER", me.name.into()), ("SUDO_UID", format!("{}", me.uid)), ("SUDO_GID", format!("{}", me.gid))] {
        super::commands::set_env(ctx.env, k, &v);
    }
    ctx.user = as_user;
    let status = super::commands::dispatch(ctx, cmd, piped.rest(), out);
    ctx.user = me;
    for (n, old) in names.iter().zip(saved_env) {
        match old {
            Some(v) => super::commands::set_env(ctx.env, n, &v),
            None => ctx.env.retain(|(k, _)| k != n),
        }
    }
    status
}

pub fn usermod(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    const USAGE: &str = "usage: usermod -aG admin NAME   (let NAME use sudo)\n       usermod -rG admin NAME   (stop NAME using sudo)";
    let (on, group, name) = match a {
        [flag, group, name] if flag == "-aG" || flag == "-Ga" => (true, group, name),
        [flag, group, name] if flag == "-rG" || flag == "-Gr" => (false, group, name),
        [f1, f2, group, name] if f1 == "-a" && f2 == "-G" => (true, group, name),
        [f1, f2, group, name] if f1 == "-r" && f2 == "-G" => (false, group, name),
        _ => {
            println!("{USAGE}");
            return 2;
        }
    };
    if !["admin", "sudo", "wheel"].contains(&group.as_str()) {
        println!("usermod: only the admin group (also called sudo or wheel) is supported");
        return 1;
    }
    if !admin(ctx, "usermod") {
        return 1;
    }
    if accounts::find(name).is_some_and(|u| u.uid == 0) {
        println!("usermod: root can always use sudo");
        return 1;
    }
    let what = if on { format!("{name} can now use sudo") } else { format!("{name} can no longer use sudo") };
    saved("usermod", &what, accounts::set_sudoer(name, on))
}

pub fn users(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if !a.is_empty() {
        println!("usage: users");
        return 2;
    }
    let list = accounts::list();
    let width = list.iter().map(|a| a.name.len()).max().unwrap_or(4).max(4);
    let mut text = format!("{:width$}  {:>5}  {:13}  HOME\n", "NAME", "UID", "KIND");
    for acc in &list {
        let kind = if acc.is_admin() { "administrator" } else { "standard" };
        text.push_str(&format!("{:width$}  {:>5}  {kind:13}  {}\n", acc.name, acc.uid, acc.home));
    }
    let lines: Vec<u8> = text.into_bytes();
    if ctx.emit(out, &lines) { 0 } else { 1 }
}
