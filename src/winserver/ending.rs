use crate::framebuffer::Framebuffer;
use crate::println;
use crate::shutdown::Shutdown;
use crate::splash::Screen;

pub struct Ending {
    screen: Screen,
}

fn title(s: &Shutdown) -> &'static str {
    if s.reboot { "Restarting" } else { "Shutting Down" }
}

impl Ending {
    pub fn new(fb: Framebuffer, s: &Shutdown) -> Ending {
        let mut screen = Screen::new(fb, true);
        let bar = screen.bar();
        println!("desktop: shutdown screen bar at {} {} {}x{}", bar.x, bar.y, bar.w, bar.h);
        screen.show(title(s), s.status(), s.progress());
        Ending { screen }
    }

    pub fn update(&mut self, s: &Shutdown) {
        self.screen.show(title(s), s.status(), s.progress());
    }
}
