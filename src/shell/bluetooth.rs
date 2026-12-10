use alloc::format;
use alloc::string::String;

use super::commands::{Ctx, Out, usage_error};
use crate::bluetooth::{self, Ask};
use crate::{println, timer};

const POLL_US: u64 = 100_000;
const SCAN_US: u64 = 10_500_000;
const CONNECT_US: u64 = 65_000_000;

pub fn bluetooth(ctx: &mut Ctx, args: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let uid = ctx.user.uid;
    let result = match (args.first().map(String::as_str), args.len()) {
        (None | Some("status"), 0 | 1) => status(ctx, out),
        (Some("on"), 1) => bluetooth::set_power(true).map(|_| 0),
        (Some("off"), 1) => bluetooth::set_power(false).map(|_| 0),
        (Some("scan"), 1) => scan(ctx, out),
        (Some("devices"), 1) => list(ctx, out, false),
        (Some("connect" | "pair"), 2) => connect(ctx, &args[1], out),
        (Some("disconnect"), 2) => bluetooth::disconnect(&args[1]).map(|_| 0),
        (Some("forget"), 2) => bluetooth::forget(&args[1], uid).map(|_| 0),
        (Some("confirm"), 2) => bluetooth::answer(&args[1], uid).map(|_| 0),
        (Some("passkey"), 2) => bluetooth::answer(&args[1], uid).map(|_| 0),
        _ => {
            usage_error("bluetooth", "expected status, on, off, scan, devices, connect ADDRESS, disconnect ADDRESS, forget ADDRESS, confirm yes|no or passkey NUMBER");
            return 2;
        }
    };
    match result {
        Ok(status) => ctx.end(status),
        Err(e) => {
            println!("bluetooth: {e}");
            ctx.end(1)
        }
    }
}

fn question(ask: &Ask) -> String {
    match ask {
        Ask::Type(_, name, code) => format!("type {code} on {name}, then press Return"),
        Ask::Enter(addr, name) => format!("{name} shows a passkey; enter it with: bluetooth passkey NUMBER (for {addr})"),
        Ask::Compare(_, name, v) => format!("does {name} show {v:06}? answer with: bluetooth confirm yes (or no)"),
    }
}

fn status(ctx: &mut Ctx, out: &mut Out) -> Result<i32, String> {
    let i = bluetooth::info(ctx.user.uid)?;
    let mut text = format!("bluetooth: {}{}\ncontroller {}", i.state, if i.discovering { ", searching" } else { "" }, i.controller);
    if !i.address.is_empty() {
        text.push_str(&format!(", address {}", i.address));
    }
    text.push('\n');
    if let Some(a) = &i.ask {
        text.push_str(&format!("waiting: {}\n", question(a)));
    }
    if let Some(m) = &i.message {
        text.push_str(&format!("last problem: {m}\n"));
    }
    ctx.emit(out, text.as_bytes());
    list(ctx, out, true)
}

fn list(ctx: &mut Ctx, out: &mut Out, paired_only: bool) -> Result<i32, String> {
    let devices = bluetooth::devices(ctx.user.uid)?;
    let mut text = String::new();
    for d in devices.iter().filter(|d| d.paired || !paired_only) {
        let state = match (d.paired, d.connected, d.busy) {
            (_, true, _) => "connected",
            (_, _, true) => "connecting",
            (true, ..) => "paired",
            _ => "nearby",
        };
        let signal = d.rssi.map(|r| format!("{r} dBm")).unwrap_or_default();
        let name = if d.name.is_empty() { "(no name)" } else { d.name.as_str() };
        text.push_str(&format!("{}  {:<4}  {:<14}  {:<10}  {:>7}  {name}\n", d.addr, if d.le { "LE" } else { "BR" }, d.kind, state, signal));
    }
    if text.is_empty() {
        text = String::from(if paired_only { "no paired devices\n" } else { "no devices found\n" });
    }
    ctx.emit(out, text.as_bytes());
    Ok(0)
}

fn scan(ctx: &mut Ctx, out: &mut Out) -> Result<i32, String> {
    bluetooth::discover()?;
    ctx.emit(out, b"searching for 10 seconds; put the device in pairing mode\n");
    ctx.sleep_until(timer::deadline_us(SCAN_US));
    if ctx.interrupted {
        return Ok(130);
    }
    list(ctx, out, false)
}

fn connect(ctx: &mut Ctx, addr: &str, out: &mut Out) -> Result<i32, String> {
    let uid = ctx.user.uid;
    bluetooth::connect(addr, uid)?;
    let deadline = timer::deadline_us(CONNECT_US);
    let mut shown = String::new();
    loop {
        ctx.sleep_until(timer::deadline_us(POLL_US));
        if ctx.interrupted {
            let _ = bluetooth::disconnect(addr);
            return Ok(130);
        }
        let i = bluetooth::info(uid)?;
        if let Some(a) = &i.ask {
            let q = question(a);
            if q != shown {
                ctx.emit(out, format!("{q}\n").as_bytes());
                shown = q;
            }
            if !matches!(a, Ask::Type(..)) {
                return Ok(0);
            }
        }
        let d = bluetooth::devices(uid)?.into_iter().find(|d| d.addr.eq_ignore_ascii_case(addr));
        match d {
            Some(d) if d.connected => {
                ctx.emit(out, format!("connected to {}\n", if d.name.is_empty() { addr } else { &d.name }).as_bytes());
                return Ok(0);
            }
            Some(d) if d.busy => {}
            _ => return Err(i.message.unwrap_or_else(|| format!("could not connect to {addr}"))),
        }
        if timer::now() > deadline {
            return Err(format!("{addr} did not finish connecting"));
        }
    }
}
