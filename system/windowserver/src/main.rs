extern crate alloc;

macro_rules! println {
    ($($t:tt)*) => {
        $crate::sys::log(&format!($($t)*))
    };
}
pub(crate) use println;

mod desktop;
mod kernel;
mod pool;
mod sys;

pub use kernel::{accounts, app, bluetooth, clock, fan, gfx, health, input, net, power, shell, sound, status, sync, timer, vfs, wifi};

const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];

fn fonts() -> bool {
    let mut loaded: Vec<&'static [u8]> = Vec::new();
    for name in FONTS {
        match std::fs::read(format!("/System/Library/Fonts/{name}")) {
            Ok(data) => loaded.push(Box::leak(data.into_boxed_slice())),
            Err(e) => {
                println!("windowserver: font {name} is missing: {e}");
                return false;
            }
        }
    }
    bramble_draw::font::install(&loaded);
    bramble_draw::font::available()
}

fn idle() -> ! {
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

fn main() {
    let info = match sys::hello() {
        Ok(i) => i,
        Err(sys::EBUSY) => {
            eprintln!("windowserver: another desktop has the screen");
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("windowserver: the kernel refused to let this process serve windows ({e})");
            std::process::exit(78);
        }
    };
    let (w, h) = (info.num("width") as u32, info.num("height") as u32);
    if w == 0 || h == 0 {
        println!("windowserver: there is no screen");
        std::process::exit(0);
    }
    if info.get("presented") != "1" {
        // The text console keeps the screen and the keyboard until the user
        // asks for the desktop (`desktop` on the console). Park until then:
        // the kernel rings the bell on present, which wakes the wait early.
        println!("windowserver: the text console has the screen; run the desktop command to hand it over");
        loop {
            sys::wait_until(crate::timer::deadline_us(3_600_000_000));
            if sys::call(sys::WS_HELLO, [sys::H_PRESENT, 0, 0, 0, 0, 0]) == 1 {
                break;
            }
        }
    }
    if !fonts() {
        std::process::exit(1);
    }
    pool::start(info.num("cores") as usize);
    let action = desktop::run(desktop::SysInfo { width: w, height: h });
    if action != shell::Action::None {
        sys::power(action == shell::Action::Reboot);
    }
    idle();
}
