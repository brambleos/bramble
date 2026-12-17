use alloc::format;
use alloc::string::String;

use super::commands::{Ctx, Out, usage_error};
use crate::{println, timer, vchiq};

const WAIT_US: u64 = 2_000_000;
const STEP_US: u64 = 5_000;

pub fn command(ctx: &mut Ctx, args: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if args.is_empty() {
        usage_error("vcgencmd", "expected a command, for example commands, get_config int or measure_clock pwm");
        return 2;
    }
    let port = match vchiq::gencmd_send(&args.join(" ")) {
        Ok(p) => p,
        Err(e) => {
            println!("vcgencmd: {e}");
            return 1;
        }
    };
    let deadline = timer::now().saturating_add(timer::us_to_ticks(WAIT_US));
    loop {
        match vchiq::gencmd_reply(port) {
            Some(Ok((code, text))) => {
                ctx.emit(out, format!("{text}\n").as_bytes());
                if code != 0 {
                    println!("vcgencmd: the firmware answered with error {code}");
                }
                return ctx.end(if code == 0 { 0 } else { 1 });
            }
            Some(Err(e)) => {
                println!("vcgencmd: {e}");
                return 1;
            }
            None => {}
        }
        if timer::now() >= deadline {
            println!("vcgencmd: no answer from the firmware");
            return 1;
        }
        ctx.sleep_until(timer::now().saturating_add(timer::us_to_ticks(STEP_US)));
        if ctx.interrupted {
            return 130;
        }
    }
}
