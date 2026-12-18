//! The `thermal` command: the package thermal path on demand.
//!
//! `thermal` prints the same line `/proc/bramble/speed` carries (the sensor
//! present or absent, the limits in force, the cap state, the interrupt
//! count). `thermal limits` reads the firmware's `_PSV` and `_CRT` through the
//! AML interpreter - in thread context, when the user asks, never at boot and
//! never in the handler - adopts them when they are sane (passive below
//! critical, both below Tjmax plus five) and re-arms the package threshold;
//! otherwise the Tjmax fallback stays in force.
//!
//! Cost: `thermal` is one status MSR read (the speed line); `thermal limits`
//! loads the namespace and evaluates the two methods (tens of milliseconds,
//! on the calling thread, timed and reported). Nothing runs per pass.

use alloc::format;
use alloc::string::String;

use super::commands::{Ctx, Out};
use crate::println;

pub fn thermal(ctx: &mut Ctx, args: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    match args.first().map(|s| s.as_str()) {
        None | Some("status") => {
            let Some(line) = crate::thermal::speed_line() else {
                ctx.emit(out, b"thermal: this board has no package thermal path\n");
                return 0;
            };
            let text = format!("{line}\n");
            ctx.emit(out, text.as_bytes());
            0
        }
        Some("limits") => limits(ctx, out),
        Some(h) => {
            println!("thermal: unknown subcommand {h}");
            println!("usage: thermal [status] | limits");
            1
        }
    }
}

/// Read `_PSV`/`_CRT` now, in thread context, and adopt them when sane.
fn limits(ctx: &mut Ctx, out: &mut Out) -> i32 {
    if ctx.user.uid != 0 {
        println!("thermal: must be root");
        return 1;
    }
    let t0 = crate::clock::now_ns() / 1000;
    let read = crate::shell::read_thermal_limits();
    let us = crate::clock::now_ns() / 1000 - t0;
    let text = match read {
        Some(l) => {
            if crate::thermal::adopt(&l) {
                format!(
                    "thermal: firmware limits adopted: passive {} C (_PSV), critical {} C (_CRT); thresholds re-armed (AML read in {us} us)\n",
                    l.passive, l.critical,
                )
            } else {
                format!(
                    "thermal: firmware limits passive {} C, critical {} C rejected (not sane against Tjmax); the fallback stays (AML read in {us} us)\n",
                    l.passive, l.critical,
                )
            }
        }
        None => format!(
            "thermal: no _PSV/_CRT from the firmware; the Tjmax fallback stays (AML read in {us} us)\n"
        ),
    };
    ctx.emit(out, text.as_bytes());
    0
}
