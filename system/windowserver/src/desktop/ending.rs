use super::{Cmd, Desktop, Mode};
use crate::shell::Action;

impl Desktop {
    pub(super) fn power_key(&mut self) {
        if self.kiosk.is_some() {
            crate::println!("kiosk: power key; shutting down");
            self.action = Some(Action::PowerOff);
        } else if matches!(self.mode, Mode::Desktop) {
            crate::println!("desktop: power key; asking to shut down");
            self.command(Cmd::ShutDown);
        } else {
            crate::println!("desktop: power key at the login screen; shutting down");
            self.action = Some(Action::PowerOff);
        }
    }
}
