use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{Poll, Want};
use super::commands::{Ctx, Out};
use crate::accounts::{self, Saved};
use crate::{crypt, print, println, timer};

const WRONG_DELAY_US: u64 = 2_000_000;

struct Input<'a> {
    piped: Option<&'a [u8]>,
}

impl Input<'_> {
    fn secret(&mut self, ctx: &mut Ctx, prompt: &str) -> Option<String> {
        if let Some(data) = self.piped.as_mut() {
            if data.is_empty() {
                return None;
            }
            let end = data.iter().position(|b| *b == b'\n').unwrap_or(data.len());
            let line = &data[..end];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let text = String::from_utf8_lossy(line).into_owned();
            *data = &data[(end + 1).min(data.len())..];
            return Some(text);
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

fn wipe(s: String) {
    let mut bytes = s.into_bytes();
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
            println!("{cmd}: {what} (there is no SD card, so this lasts until the next restart)");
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
    let mut input = Input { piped: input };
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
    let mut input = Input { piped: input };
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
    saved("deluser", &format!("deleted {name}; their home folder is kept"), result)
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
