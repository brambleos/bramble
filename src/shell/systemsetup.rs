use alloc::format;
use alloc::string::String;

use super::commands::{Ctx, Out};
use crate::println;

const USAGE: &str = "usage: systemsetup -gettimezone | -settimezone TIMEZONE | -listtimezones";
const NOT_ROOT: &str = "You need administrator access to run this tool... exiting!";

pub fn systemsetup(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let words: alloc::vec::Vec<&str> = a.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["-gettimezone"] => {
            ctx.emit(out, format!("Time Zone: {}\n", crate::tz::name()).as_bytes());
            0
        }
        ["-settimezone" | "-listtimezones", ..] if ctx.user.uid != 0 => {
            println!("{NOT_ROOT}");
            1
        }
        ["-settimezone", zone] => match crate::tz::set(zone) {
            Ok(name) => {
                ctx.emit(out, format!("Set TimeZone: {name}\n").as_bytes());
                0
            }
            Err(_) => {
                println!("{zone} is not a time zone; systemsetup -listtimezones lists them");
                1
            }
        },
        ["-listtimezones"] => {
            let mut text = String::from("Time Zones:\n");
            for n in crate::tz::names() {
                text.push(' ');
                text.push_str(&n);
                text.push('\n');
            }
            ctx.emit(out, text.as_bytes());
            ctx.end(0)
        }
        _ => {
            println!("{USAGE}");
            1
        }
    }
}
