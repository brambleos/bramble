use bramble_gui::window::{Event, Window};

const GREEN: u32 = 0xFF14_A05A;
const BLUE: u32 = 0xFF1E_50C8;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    println!("kiosktest: started with {} arguments: {}", args.len(), args.iter().map(|a| format!("[{a}]")).collect::<Vec<_>>().join(" "));
    let crash = args.iter().find_map(|a| a.strip_prefix("crash-file=")).map(String::from);
    if let Some(path) = &crash
        && std::path::Path::new(path).exists()
    {
        println!("kiosktest: {path} exists; crashing");
        std::process::exit(3);
    }
    let mut win = match Window::open("Kiosk Test", 640, 400) {
        Ok(w) => w,
        Err(e) => {
            println!("kiosktest: no window ({e})");
            std::process::exit(2);
        }
    };
    let mut color = GREEN;
    let mut drawn = (0, 0);
    loop {
        let Some(e) = win.next(500) else { continue };
        match e {
            Event::Resize { .. } => {}
            Event::Close => {
                println!("kiosktest: asked to close");
                break;
            }
            Event::Down { x, y, button, .. } => {
                println!("kiosktest: click {button} at {x} {y}");
                color = if color == GREEN { BLUE } else { GREEN };
                drawn = (0, 0);
            }
            Event::Key { key, .. } => println!("kiosktest: key {key:?}"),
            _ => {}
        }
        let (w, h) = (win.screen.w, win.screen.h);
        if (w, h) != drawn && w > 1 && h > 1 {
            win.screen.px.fill(color);
            if win.present() {
                drawn = (w, h);
                println!("kiosktest: drew {w}x{h} {}", if color == GREEN { "green" } else { "blue" });
            }
        }
    }
}
