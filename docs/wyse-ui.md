# Wyse 5070 user interface audit - plan stage 4.3

The Wyse 5070 build runs the same apps compiled for x86_64. It has no 3.5-inch GPIO screen, no
Pi display engine (HVS or planes), no built-in Wi-Fi or Bluetooth, and its sound outputs are
DisplayPort and the headphone socket, not HDMI and the Pi's PWM jack. The rule: Pi-only panes
and rows are hidden or reworded on the 5070, behind `cfg!(target_arch = "x86_64")` so the
aarch64 build renders byte-for-byte the same. There is no runtime cost: the check is resolved
at compile time.

## Audit

| Item | File:line | Decision |
|---|---|---|
| Wi-Fi pane, "Supported" list naming "Raspberry Pi 3 Model B" and "Raspberry Pi 5" as built-in Wi-Fi | sdk/apps/settings/src/main.rs:2243 | Hidden on x86_64; replaced with the note "This computer has no built-in Wi-Fi; plug in a USB adapter." (main.rs:2240) |
| Bluetooth pane, "Supported" list naming the same boards as built-in Bluetooth | sdk/apps/settings/src/main.rs:3023 | Hidden on x86_64; replaced with the note "This computer has no built-in Bluetooth; plug in a USB adapter." (main.rs:3020) |
| Sound output kinds: "hdmi" keys labelled "HDMI", no DisplayPort | sdk/apps/settings/src/main.rs:348 (output_kind) | Reworded: keys starting with "dp" are now labelled "DisplayPort" (main.rs:355). The output list itself comes from the kernel's audio control, so the Wyse kernel decides which outputs exist; "headphones" keeps "Headphone jack". No second runtime check needed. |
| Displays pane, "3.5-inch screen on the GPIO pins" row | sdk/apps/settings/src/main.rs:3374 | Already data-driven: shown only when `value(&self.hat, "supported") == "1"`, which the Wyse kernel never reports. Left unchanged. |
| Displays pane, native resolution choice | sdk/apps/settings/src/main.rs:3354 | Already data-driven: shown only when the kernel reports a native mode above 1920 × 1080. Left unchanged. |
| Settings About pane "Board" row | sdk/apps/settings/src/main.rs:3327 | Already data-driven: the value comes from the kernel's about control, which names the Wyse on the 5070. Left unchanged. |
| Software Update "Board" and "Starts from" rows | sdk/apps/settings/src/update.rs:261-272 | Already data-driven: board and slot strings come from the update status. Left unchanged. |
| Software Update note "Your files on the card are never touched." | sdk/apps/settings/src/update.rs:348 | Reworded on x86_64 to "Your files on the disk are never touched."; the Pi keeps the original wording. |
| Users pane notes about the SD card ("kept on the SD card", "There is no SD card") | sdk/apps/settings/src/main.rs:2570, 2572 | Reworded through the new `CARD` constant (main.rs:31): "disk" on x86_64, "SD card" on the Pi. |
| Removed-account note "home folder stays on the SD card" | sdk/apps/settings/src/main.rs:2540 | Same `CARD` constant. |
| Storage pane system volume name "SD card {model}" and the "did not find its SD card" note | sdk/apps/settings/src/main.rs:2658, 2681 | Renamed "Disk {model}" and reworded with `CARD` on x86_64; the model string still comes from the kernel. |
| Kiosk mode note "add kiosk=off to cmdline.txt on the SD card" | sdk/apps/settings/src/kiosk.rs:405 | Reworded with `CARD`; on the 5070 the file is on the disk. |
| About app "Board" and "Display" rows | sdk/apps/about/src/main.rs:89 | Already data-driven: both come from the kernel's facts. Left unchanged. |
| sysinfo board line "Version … · board" | sdk/apps/sysinfo/src/main.rs:350 | Already data-driven: the board string comes from the kernel. Left unchanged. |
| Glance `--hat` mode (3.5-inch screen present loop) | sdk/apps/glance/src/hat.rs:55 | Left unchanged: it only runs with the `--hat` argument, which nothing passes on the Wyse; the screen control is never reported there. |
| Window server desktop, display and planes | system/windowserver/src/desktop/display.rs, planes.rs | Report only, not edited (another agent owns the drawing code). No Pi-named user-facing strings found; the only hardware wording is the generic error "there is no display engine" (display.rs:90) and "the display engine stopped" (display.rs:97), which are Result strings, not Panes. The planes and HVS paths are chosen by the kernel, so the Wyse simply composites on the processor with no user-visible Pi option. |

## The CARD constant

`pub(crate) const CARD: &str` in sdk/apps/settings/src/main.rs:31 resolves at compile time to
"disk" on x86_64 and "SD card" on aarch64, so every reworded sentence stays byte-for-byte the
same on the Pi.

## Checks

```
make BOARD=wyse system-apps   -> Finished `release` profile [optimized] target(s)
make BOARD=pi5 system-apps    -> Finished `release` profile [optimized] target(s) in 11.41s
cargo clippy (settings crate, host) -> Finished `dev` profile [unoptimized + debuginfo] target(s)
```