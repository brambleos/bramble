use alloc::format;
use alloc::string::String;

use super::commands::{Ctx, Out, usage_error};
use crate::{println, timer, wifi};

const POLL_US: u64 = 50_000;

pub fn wifi(ctx: &mut Ctx, args: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let result = match (args.first().map(String::as_str), args.len()) {
        (None | Some("status"), 0 | 1) => status(ctx, out),
        (Some("scan"), 1) => scan(ctx, out),
        (Some("connect"), 2 | 3) => admin(ctx).and_then(|()| connect(ctx, &args[1], args.get(2).map(String::as_str), out)),
        (Some("disconnect"), 1) => admin(ctx).and_then(|()| wifi::disconnect().map(|_| 0)),
        (Some("known"), 1) => {
            let list = wifi::known();
            let text = if list.is_empty() { String::from("no remembered networks\n") } else { list.join("\n") + "\n" };
            ctx.emit(out, text.as_bytes());
            Ok(0)
        }
        (Some("tune"), 1..=3) => admin(ctx).and_then(|()| {
            let words: alloc::vec::Vec<&str> = args[1..].iter().map(String::as_str).collect();
            let text = wifi::tune(&words)?;
            ctx.emit(out, format!("{text}\n").as_bytes());
            Ok(0)
        }),
        (Some("forget"), 2) => admin(ctx).and_then(|()| match wifi::forget(&args[1]) {
            Ok(true) => Ok(0),
            Ok(false) => Err(format!("{} is not a remembered network", args[1])),
            Err(e) => Err(e),
        }),
        _ => {
            usage_error("wifi", "expected status, scan, connect SSID [PASSWORD], disconnect, known, forget SSID, or tune [dma on|off | guess on|off | reset | log]");
            return 2;
        }
    };
    match result {
        Ok(status) => ctx.end(status),
        Err(e) => {
            println!("wifi: {e}");
            ctx.end(1)
        }
    }
}

fn admin(ctx: &Ctx) -> Result<(), String> {
    if ctx.user.is_admin() { Ok(()) } else { Err(String::from("only an administrator can change network settings")) }
}

fn status(ctx: &mut Ctx, out: &mut Out) -> Result<i32, String> {
    let s = wifi::status()?;
    let signal = s.rssi.map(|r| format!(", signal {r} dBm")).unwrap_or_default();
    let text = format!(
        "wlan0: {}{signal}\nchip {}, MAC {}\nfirmware {}\n",
        s.state,
        s.chip,
        wifi::format_mac(s.mac),
        s.firmware
    );
    ctx.emit(out, text.as_bytes());
    if let Some(t) = wifi::traffic() {
        ctx.emit(out, format!("{t}\n").as_bytes());
    }
    Ok(0)
}

fn scan(ctx: &mut Ctx, out: &mut Out) -> Result<i32, String> {
    wifi::scan_start()?;
    let list = loop {
        if let Some(r) = wifi::scan_poll() {
            break r?;
        }
        ctx.sleep_until(timer::deadline_us(POLL_US));
        if ctx.interrupted {
            return Ok(130);
        }
    };
    let mut text = format!("{:<32}  {:>8}  {:>3}  SECURITY\n", "SSID", "SIGNAL", "CH");
    for b in &list {
        text.push_str(&format!("{:<32}  {:>4} dBm  {:>3}  {}\n", b.ssid, b.rssi, b.channel, b.security.name()));
    }
    if list.is_empty() {
        text.push_str("no networks found\n");
    }
    ctx.emit(out, text.as_bytes());
    Ok(0)
}

fn connect(ctx: &mut Ctx, ssid: &str, password: Option<&str>, out: &mut Out) -> Result<i32, String> {
    wifi::connect(ssid, password)?;
    loop {
        if let Some(r) = wifi::join_poll() {
            r.map_err(|e| format!("could not connect to {ssid}: {e}"))?;
            ctx.emit(out, format!("connected to {ssid}\n").as_bytes());
            return Ok(0);
        }
        ctx.sleep_until(timer::deadline_us(POLL_US));
        if ctx.interrupted {
            let _ = wifi::disconnect();
            return Ok(130);
        }
    }
}
