use super::Desktop;
use crate::accounts::Account;

pub const PATH: &str = "/System/Library/CoreServices/wayland.app";

impl Desktop {
    pub(super) fn start_wayland(&mut self, user: Account) {
        let installed = std::fs::metadata(PATH).is_ok();
        if installed && !self.procs.iter().any(|p| p.path == PATH && p.exited.is_none()) {
            self.launch(PATH, &[], user);
        }
    }
}
