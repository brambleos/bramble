use alloc::format;
use alloc::string::String;

#[cfg(not(feature = "wyse"))]
use crate::{bluetooth, net, sound, vfs, wifi};
#[cfg(feature = "wyse")]
use crate::{net, vfs};

pub const TAKE_NOTICE: u64 = 1;
pub const TAKE_PULLED: u64 = 2;

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c == '\n' || c == '\r' { ' ' } else { c }).collect()
}

fn opt(s: &Option<String>) -> String {
    s.as_deref().map_or(String::from("-"), clean)
}

pub fn text(uid: Option<u32>, take: u64) -> String {
    if take != 0 {
        return taken(take);
    }
    let mut out = String::new();
    #[cfg(not(feature = "wyse"))]
    {
        let st = sound::settings();
        out += &format!("volume\t{}\t{}\n", st.volume, u8::from(st.muted));
        let (outputs, active) = sound::outputs();
        for o in &outputs {
            out += &format!("output\t{}\t{}\t{}\t{}\n", o.id, clean(&o.key), clean(&o.name), u8::from(Some(o.id) == active));
        }
    }
    #[cfg(feature = "wyse")]
    {
        // No driver for a Wi-Fi or Bluetooth radio here: "-" is a radio that is
        // absent, where "0" would be one that is switched off and keep its icon.
        out += "wifi\t0\n";
        out += "bt\t-\n";
    }
    #[cfg(not(feature = "wyse"))]
    match wifi::status() {
        Ok(w) => out += &format!("wifi\t1\t{}\t{}\t{}\n", opt(&w.network), opt(&w.joining), w.rssi.map_or(String::from("-"), |r| format!("{r}"))),
        Err(_) => out += "wifi\t0\n",
    }
    let wired = net::interfaces().iter().any(|i| i.up && i.addr.is_some());
    out += &format!("net\t{}\n", u8::from(wired));
    #[cfg(not(feature = "wyse"))]
    {
        out += &format!("bt\t{}\n", bluetooth::indicator().map_or("-", |on| if on { "1" } else { "0" }));
        if let Some(uid) = uid {
            for d in bluetooth::devices(uid).unwrap_or_default() {
                out += &format!("btdev\t{}\t{}\t{}\t{}\t{}\n", clean(&d.addr), clean(&d.name), u8::from(d.paired), u8::from(d.connected), u8::from(d.busy));
            }
        }
    }
    let _ = uid;
    #[cfg(feature = "pi5")]
    if let Some((temp, level)) = crate::fan::status() {
        out += &format!("fan\t{}\t{level}\n", temp.map_or(String::from("-"), |t| format!("{t}")));
    }
    out += &format!("volgen\t{}\n", vfs::generation());
    for v in vfs::with(|fs| fs.volumes()).unwrap_or_default() {
        out += &format!("vol\t{}\t{}\t{}\t{}\t{}\n", v.id, clean(&v.name), clean(&v.path), v.kind, u8::from(v.system));
    }
    out
}

fn taken(take: u64) -> String {
    let mut out = String::new();
    if take & TAKE_NOTICE != 0
        && let Some((title, text)) = crate::health::take_notice()
    {
        out += &format!("notice\t{}\t{}\n", clean(&title), clean(&text));
    }
    if take & TAKE_PULLED != 0 {
        for name in vfs::take_pulled() {
            out += &format!("pulled\t{}\n", clean(&name));
        }
    }
    out
}

fn eject_why(e: vfs::Error) -> String {
    match e {
        vfs::Error::Busy => String::from("it is in use"),
        vfs::Error::NotFound | vfs::Error::Gone => String::from("it is no longer there"),
        other => String::from(other.text()),
    }
}

pub fn act(uid: Option<u32>, verb: &str) -> Result<(), String> {
    #[cfg(feature = "wyse")]
    let _ = uid;
    let (what, arg) = verb.split_once(' ').unwrap_or((verb, ""));
    match what {
        #[cfg(not(feature = "wyse"))]
        "volume" => {
            sound::set_volume(arg.parse().map_err(|_| String::from("not a volume"))?);
            Ok(())
        }
        #[cfg(not(feature = "wyse"))]
        "mute" => {
            sound::set_muted(arg == "1");
            Ok(())
        }
        #[cfg(not(feature = "wyse"))]
        "alert" => {
            sound::alert(None);
            Ok(())
        }
        #[cfg(not(feature = "wyse"))]
        "output" => {
            sound::set_output(arg);
            Ok(())
        }
        #[cfg(not(feature = "wyse"))]
        "wifi" if arg == "off" => wifi::disconnect(),
        #[cfg(not(feature = "wyse"))]
        "bluetooth" => bluetooth::set_power(arg == "1"),
        #[cfg(not(feature = "wyse"))]
        "connect" => bluetooth::connect(arg, uid.ok_or_else(|| String::from("nobody is logged in"))?),
        #[cfg(not(feature = "wyse"))]
        "disconnect" => bluetooth::disconnect(arg),
        #[cfg(feature = "wyse")]
        // HD Audio arrives in stage 5 (see src/hda); until then this board
        // answers honestly that it has no sound hardware.
        "volume" | "mute" | "alert" | "output" | "wifi" | "bluetooth" | "connect" | "disconnect" => Err(String::from("this machine has no sound, Wi-Fi or Bluetooth")),
        "eject" => {
            let id: vfs::Id = arg.parse().map_err(|_| String::from("not a disk"))?;
            match vfs::with(|fs| fs.eject(id)) {
                Some(Ok(_)) => Ok(()),
                Some(Err(e)) => Err(eject_why(e)),
                None => Err(String::from("it is busy")),
            }
        }
        _ => Err(String::from("unknown request")),
    }
}
