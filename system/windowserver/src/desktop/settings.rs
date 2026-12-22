use crate::{net, wifi};

pub const PANES: [&str; 15] =
    ["Wi-Fi", "Network", "About", "Storage", "Date & Time", "Appearance", "Desktop & Dock", "Displays", "Wallpaper", "Keyboard", "Mouse", "Users & Groups", "Sound", "Bluetooth", "General"];
pub const PANE_KEYS: [&str; 15] = ["wifi", "network", "about", "storage", "time", "appearance", "dock", "displays", "wallpaper", "keyboard", "mouse", "users", "sound", "bluetooth", "general"];
pub const PANE_NETWORK: usize = 1;
pub const PANE_BLUETOOTH: usize = 13;
pub const PANE_SOUND: usize = 12;
pub const PANE_WALLPAPER: usize = 8;

fn signal(rssi: i32) -> u32 {
    match rssi {
        r if r >= -60 => 3,
        r if r >= -72 => 2,
        _ => 1,
    }
}

pub fn wifi_bars() -> (u32, bool) {
    match wifi::status() {
        Ok(s) => (if s.network.is_some() { s.rssi.map_or(3, signal) } else { 0 }, true),
        Err(_) => (if net::interfaces().iter().any(|i| i.up && i.addr.is_some()) { 3 } else { 0 }, false),
    }
}
