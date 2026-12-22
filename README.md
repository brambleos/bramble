# Bramble

A Unix-compatible operating system for Raspberry Pi 3, 4 and 5 and the Dell Wyse 5070. The kernel is written new in Rust and implements the Linux system call interface, so unmodified Linux programs run on it; a few parts come from other projects under permissive licences ([THIRD-PARTY.md](THIRD-PARTY.md)). Website: [brambleos.org](https://brambleos.org). See [PLAN.md](PLAN.md).

## Build and run

Needs rustup (stable, installed by `rust-toolchain.toml`) and QEMU. [docs/building.md](docs/building.md) walks through building the Dell stick and a Pi image on a Mac from a fresh copy.

```sh
make                  # build/pi3/kernel8.img (BOARD=pi4 or BOARD=pi5 for the others)
make run              # boot the Pi 3 build in QEMU with a USB keyboard and mouse; Ctrl-C to quit
make run BOARD=virt   # the same on QEMU's virt machine, which has an xHCI USB controller and a network card
make test-all         # self-tests, keyboard, mouse, hot-plug, USB storage, desktop, Wi-Fi pane, network and app tests in QEMU, and a Pi 5 build
make test-image       # picture decoders on the host: PNG, JPEG, BMP and GIF against reference decoders, plus fuzzing
make test-decoders    # the same decoders without the fuzzing, and the animated GIF player frame by frame against GIFs built by hand
make test-gifplay BOARD=wyse  # animated GIFs in Preview on the Dell in QEMU: the picture moving, looping, and what it costs
make test-shown BOARD=wyse   # what a window costs when it is behind another one, and when nobody can see it
make test-fs          # FAT and exFAT drivers on the host against macOS-made images, fsck_msdos and fsck_exfat, power cuts, background checks and fuzzing (macOS only)
make test-ext4 BOARD=virt  # ext2/3/4 on the host against mke2fs images, e2fsck and debugfs, journal replay, power cuts and fuzzing, then USB sticks in QEMU (needs brew install e2fsprogs)
make test-v3d-host    # the Pi 3 GPU job validator on the host, plus fuzzing
make test-gl-v3d      # Mesa's vc4 driver against a simulated Pi 3 GPU in QEMU (see docs/gl.md)
make test-v3d45-host  # the Pi 4 and Pi 5 GPU driver on the host against a register model (see docs/gl.md)
make test-storegrow BOARD=pi3  # the card store growing onto a bigger card, with power cuts during the grow (see docs/store.md)
make test-browser BOARD=pi3 GPU=sim  # the web browser (Cog on WPE WebKit) from a test repository: a local page and one over HTTP (see docs/browser.md)
make clippy           # lint every board
make adduser NAME=me  # add or change an account (asks for the password)
make sdcard           # build/sdcard: one SD card that boots Pi 3, 4 and 5
make sim              # the Pi 3B simulator: desktop in a Mac window, network from the Mac, SD card in build/sim-sd.img
```

The Bramble Simulator app in `~/Applications` runs `make sim` for you: it shows a progress window while it builds, then opens the simulator. Shut Down in Bramble closes the window. Its log is in `~/Library/Logs/bramble-sim.log`. Files you put in `~/Bramble Shared` on the Mac show up in Bramble as the SHARED drive (`/Volumes/SHARED`, in the Files sidebar), which follows the folder while the simulator runs; files saved on that drive come back to the folder each time it refreshes and when the simulator closes.

The default login is `root` with password `root`, from `scripts/default-accounts`. `make adduser` writes your own accounts to `accounts` (not committed, `/etc/passwd` layout with SHA-512 crypt hashes), which replaces the default in SD card builds; QEMU builds always use the default.

QEMU has no Pi 5 model and its Pi 4 model has no PCIe, so USB on those boards is only tested on hardware. `BOARD=virt` is a test board that exercises the same xHCI driver the Pi 4 and 5 use. `make test-input` types keys, moves the mouse, and unplugs and re-plugs the keyboard through the QEMU monitor.

## Real hardware

1. Format an SD card as FAT32 with an MBR partition table (Raspberry Pi Imager's "Erase" option does this).
2. Run `make sdcard` and copy everything in `build/sdcard` to the card: the Raspberry Pi firmware (`bootcode.bin`, `start.elf`, `fixup.dat`, `start4.elf`, `fixup4.dat`, `LICENCE.broadcom`), `config.txt`, the kernels `bramble-pi3.img`, `bramble-pi4.img` and `bramble-pi5.img`, the initramfs `bramble-firmware.cpio` and the preinstalled packages `bramble-packages.cpio`. `bramble-devtools.cpio` (see Compilers) can go next to them.
3. Connect a monitor, a USB keyboard and a mouse, and power on. The screen shows the Bramble logo on black with a progress bar until the login window fades in; on a first start it also says "Installing packages" while the card's packages go in. The boot log and self-test still go to the serial console and the kernel log (`dmesg`, the Console app); "ready" in it means the self-test passed, and each USB device is listed as it is found (for example `usb0-1.2: 046d:c31c keyboard, low speed`). To watch the boot log on screen, press Esc or Cmd+V (Windows+V) once the keyboard is up, or put the word `verbose` in `cmdline.txt` on the card. A panic, or a window server that is missing or fails to start, puts the text console on screen with the log so far. See [docs/shutdown.md](docs/shutdown.md#starting-up).
4. Log in as `root` / `root` (the password shows as `*`), then type `help` for the commands. The built-in shell has the everyday GNU coreutils and friends: `ls cat cp mv rm ln readlink mkdir rmdir touch chmod stat du df find grep sort uniq head tail wc cut tr tee seq printf echo date sleep env sha512sum base64 ps top htop uptime free` and more, with pipes, `>`, `>>`, `<`, `;`, `&&`, `||`, `( )`, `exec`, `$VAR`, quotes, `*` `?` `[]` and `~`. Ctrl-C stops a command, and `cat > file` takes typed text until Ctrl-D. Every folder except `/tmp`, `/dev` and the system folders (`/System`, `/Applications`, `/bin`, `/etc`, `/Volumes`, `/Packages`) is kept on the SD card. That covers home folders, `/root` and anything made at the top level, such as `/projects`. It all lives in BrambleFS, a copy-on-write file system with checksums, inside one preallocated file, `bramble/system.bfs`, on the boot partition. Symbolic links (`ln -s`) work there and in the in-memory folders; hard links (`ln`) only in BrambleFS. The file takes half the free space, at most 4 GB, and grows at the next start when the card has more room, for example after its files are copied to a bigger card (see [docs/store.md](docs/store.md)). The card is never repartitioned. Changes reach the card within 2 seconds and at every `sync`, shutdown and restart, and a power cut always leaves the last commit intact. At the first start, the old `bramble/home` folders are copied in and the originals are left as they were. Without an SD card (QEMU virt, or QEMU with no `-drive if=sd`) folders live in memory. Bramble only ever writes inside the `bramble` folder of the boot partition, apart from the files `softwareupdate` looks after (see Software updates). When it is online it sets the clock from pool.ntp.org and checks again every 6 hours; until then it starts from the last time it saw, or the build time. Set the clock by hand with `date -s "2026-12-07 10:00"` or from a server with `timesync [SERVER[:PORT]]`. Tab completes commands and file names and the up arrow recalls earlier ones. Moving the mouse shows a pointer, which turns amber while a button is held. Keyboards and mice can be plugged in and out at any time.

Where the output appears:

- **Screen:** HDMI on the Pi 3; the HDMI port next to the power socket (HDMI0) on the Pi 4 and 5.
- **Serial, Pi 3 and 4:** GPIO 14 (TX) and 15 (RX), 115200 baud, 3.3 V. Typed characters echo back.
- **Serial, Pi 5:** the 3-pin debug connector between the HDMI ports, 115200 baud (for example with the Raspberry Pi Debug Probe).

## Desktop

With a screen attached, Bramble starts a graphical desktop: a login screen, a menu bar with the BrambleOS menu (About This Bramble, System Settings, Activity Monitor, Disk Utility, System Information, Restart, Shut Down, Log Out) and, on the right, the keyboard layout (US or GB), a Wi-Fi menu, a Bluetooth menu (when the board has a working controller), Spotlight (also Cmd+Space: finds apps, settings panes and files in your home folder), Control Centre (Wi-Fi, keyboard layout, Dark Mode, display, and on the Pi 5 the CPU temperature and fan) and the clock, a dock, and windows you can move, resize, zoom, minimise and close. After a wrong password the login screen waits 2 seconds; a password typed and entered meanwhile is checked when the wait ends, and five wrong ones in a row lock it for 30 seconds. The first login opens a Terminal window; each Terminal window runs its own shell with colour, 2,000 lines of scrollback, mouse selection, copy and paste. Files and Terminal windows take tabs (Cmd+T, Ctrl+Tab, Window → Merge All Windows or Move Tab to New Window).

**System Information** (the BrambleOS menu, or the button in the About window) says what this machine
is, in seven sections: Overview, Hardware, Memory, Displays, Storage, Network and Software. The chip,
cores, clock, stepping and instruction set; what memory there is and what Bramble spends it on, down to
the kernel heap, the DMA pool and the frame buffer; the display, its depth and what composites it; each
volume with its capacity, file system and health; each interface with its address, lease and counters;
and the software: Bramble's own version, the firmware, installed apps, accounts, uptime and the clock's
source. Uppercase and lowercase letters, or the arrow keys, move between sections. **Copy Report** puts
the whole thing on the clipboard as plain text and **Save…** writes it to `~/System Information.txt`;
the text comes from the same facts as the window, so the two cannot disagree. The window is one of the
nine things Spotlight finds by name, and Launchpad lists it under Utilities.


The desktop itself is a user program too: the window server (`system/windowserver`), which composites
the screen and draws the menu bar, Dock, Launchpad, Spotlight, desktop icons, window frames and the
login screen. launchd starts it as the daemon `com.bramble.windowserver`. The kernel keeps the display,
the pointer, the keyboard and mouse, password checks and the text console, and passes app windows to
the server. If the server crashes, launchd starts it again and it is back within about two seconds,
still logged in, with every window where it was; apps and SSH sessions carry on. After three failures
within a minute launchd stops trying and the text console takes the screen, showing the log so far;
`launchctl kickstart system/com.bramble.windowserver` brings the desktop back. `make test-winserver`
kills it in the middle of a window drag and checks all of this.

Every window belongs to an app running as its own process (`sdk/apps`). Besides the apps below there
are TextEdit (rich text and RTF, a format bar, ruler, page view, find and replace, tabs), Preview
(pictures and PDFs, animated GIFs played a frame at a time from one canvas without keeping the frames,
PDF pages drawn in the background at the size shown, the next page ahead; see
[docs/preview.md](docs/preview.md), `make test-preview` and `make test-gifplay`),
Sketch, Notes, Calculator, Mines, Glance (the time, date and weather forecast as a board for a window, a
wall screen or kiosk mode; Cmd+, or a long press opens its settings; weather from Open-Meteo), and in
Utilities: Activity Monitor, Console (the system log and other logs, live), Characters (every glyph the
fonts have, with search and a font browser), Grapher
(functions, polar, parametric and implicit curves), Clock (world clock, alarms, stopwatch and timers),
Disk Map (what fills a disk, as a map) and System Information.

The dock holds five apps:

- **Files:** browse folders as icons or a list (sortable by name, date, size or kind), with Back, Forward and a sidebar of favourites, the Bin and drives. Pictures show as thumbnails, made in the background for the icons on screen and kept for the last 192. Double-click opens folders, text files and pictures; Space previews the selected file and closes the preview again. Get Info (Cmd+I) shows kind, size (folders are counted in the background), location, modified date, picture dimensions, drive capacity and format, and owner, group and everyone permissions, which the owner can change by clicking them on disks that keep permissions. Drag items to move them, or to copy them when the target is another drive; rubber-band selection, rename, new folder, copy and paste, and type-to-select all work. Plugged-in drives appear in the sidebar and on the desktop, with an eject button. Network, under Locations as in Finder, lists the SMB and NFS servers found on the network and the shares already connected, with a bar that says what is being looked for and a Connect to Server button (also Cmd+K); when nothing has been found it says so rather than showing anything made up. Servers found on the network are also listed under Shared.
- **Bin:** at the end of the dock, full or empty. Cmd+Backspace moves items to `~/.Bin`, which remembers where each came from; in the Bin the same keys put them back. Option+Cmd+Backspace deletes at once and Shift+Cmd+Backspace empties the Bin, both after asking. Items on a drive are deleted (after asking) rather than moved.
- **Terminal:** System Settings → Terminal (or Cmd+, in Terminal) picks one of eight colour schemes, the font (DejaVu Sans Mono, JetBrains Mono, Fira Mono or Courier Prime), the size (9 to 24 pt) and the window opacity (30 to 100 %), with a preview. Changes apply to open windows at once. The tab bar and the settings window follow Light or Dark mode and the accent colour, switching within two seconds of a change in System Settings or Control Centre.
- **Calendar:** a month view starting on Monday, with today marked and the ISO week shown; it also opens when you click the clock in the menu bar.
- **Monitor:** CPU load and memory over the last minute.
- **System Settings:** Wi-Fi, Bluetooth (on and off, nearby and paired keyboards and mice, Connect, Disconnect, Forget and passkey prompts), Network (DHCP or a fixed address, Remote Login (SSH) with its port, and the Firewall), About, Storage (with Eject), Date & Time (24-hour clock, date in the menu bar, time zone, and setting the clock), Appearance (Light, Dark or Auto, which is dark from 7 pm to 7 am, and the accent colour), Desktop & Dock (size, magnification, open-app dots, drives on the desktop), Displays, Wallpaper (six Bramble wallpapers, plain colours, or any PNG, JPEG, BMP or GIF in Pictures, Desktop, Downloads or on a drive), Keyboard (repeat speed and delay, U.S., British (PC), British – Apple or Polish – Programmers layout, chosen in Settings > Keyboard), Mouse (tracking speed, natural scrolling, double-click speed), Users & Groups (administrators add and remove accounts and reset passwords; everyone can change their own) and Terminal.

Drag an app from the Launchpad, or an app, folder or document from Files or the desktop, onto the Dock to keep it there: the icons slide apart to make room. Drag a Dock icon along the Dock to move it, or up off the Dock to remove it. An open Launchpad folder blurs and darkens everything behind it. See [docs/dock.md](docs/dock.md); `make test-dock` tests both.

Right-click (or Ctrl+click) the desktop for New Files Window, New Terminal Window, Change Wallpaper… and System Settings…; right-click in Files for item, folder and drive menus. Settings are saved to `bramble/settings.txt` on the SD card a moment after each change and at Restart or Shut Down. It is plain text that you can edit on another computer; a damaged or half-written file is ignored in favour of the previous copy.

| Keys | Action |
|---|---|
| Cmd+N / Cmd+W | new / close window |
| Cmd+1 / Cmd+2 | Files as icons / as a list |
| Cmd+[ / Cmd+] / Cmd+Up | back / forward / enclosing folder in Files |
| Cmd+O, Return, Cmd+E, Cmd+I, Space | open, rename, eject, Get Info, preview in Files |
| Cmd+Backspace / Option+Cmd+Backspace / Shift+Cmd+Backspace | move to the Bin (put back in the Bin) / delete now / empty the Bin |
| Cmd+T, Ctrl+Tab, Ctrl+Shift+Tab | new tab, next tab, previous tab |
| Shift+Cmd+N, Shift+Cmd+H | new folder, home folder in Files |
| Cmd+C / Cmd+V / Cmd+A | copy / paste / select all (Terminal and Files) |
| Cmd+K | clear the scrollback |
| Cmd+plus / Cmd+minus / Cmd+0 | bigger / smaller / normal text |
| Cmd+M, Cmd+Tab, Cmd+Q | minimise, next window, quit the app |
| Cmd+, | System Settings (the Terminal pane from Terminal) |
| Shift+Cmd+Q | log out |

On a PC keyboard the Windows key is Cmd, and Ctrl+Shift+letter works too. The serial console keeps its own login alongside the desktop. The CPU draws each window into memory and recomposes only the parts of the screen that changed. On the Pi 3B and Pi 5 the display engine (the HVS) composites the rest itself: the pointer, the dock, the menu bar, menus, Spotlight, alerts and a window being dragged are separate hardware planes over the desktop, so moving them costs the CPU almost nothing. If the engine reports a problem the desktop goes back to CPU compositing by itself; as root, `gpu off` does the same, `gpu on` switches the engine back on, `gpu test` shows a test square for a few seconds (with the desktop on the CPU) and `gpu` shows the engine's state. At each start the desktop writes the engine's state and the boot log to `bramble/gpu.txt` on the SD card. The Pi 4 composites on the CPU. The look follows macOS, but the artwork is our own and the fonts are Inter, DejaVu Sans Mono and subsets of JetBrains Mono, Fira Mono and Courier Prime (licences in `assets/fonts`). `dmesg` shows the boot log.

Kiosk mode starts one app full screen at boot as a chosen user, with no login window, menu bar or Dock, restarts it if it quits or crashes, and keeps the screen on. The app can be a window app or a Wayland client such as the Browser with a web address. Turn it on in System Settings › Users & Groups › Kiosk Mode or with `kioskctl` over SSH; leave it with Control-Option-Command-K and an administrator's password, or skip it with `kiosk=off` in `cmdline.txt`. See [docs/kiosk.md](docs/kiosk.md); `make test-kiosk` tests it.

## Network

`ip addr`, `ip route`, `ifconfig`, `ping`, `host`, `wget` and `curl` (plain HTTP; the `curl` package below does HTTPS). Addresses come from DHCP. In QEMU the virt board has a virtio network card (`make test-net`), and the simulator a USB network adapter (CDC Ethernet) that reaches the internet through the Mac. Wired Ethernet is written for the Pi 3B (LAN9514), the Pi 3B+ (LAN7515) and the Pi 5 (RP1), untested on hardware; the Pi 4's GENET is not written. The port shows up as `eth0`, with its speed in `ifconfig`, System Information and Settings → Network. With both Ethernet and Wi-Fi up, new connections go over Ethernet; pull the cable and they go over Wi-Fi. See [docs/ethernet.md](docs/ethernet.md); `make test-eth` runs the drivers' host tests.

TCP keeps segments that arrive out of order and reports them to the sender with selective acknowledgements (SACK), scales its window to 256 KB, recovers several losses per round trip, and acknowledges every second full segment. Lost frames on Wi-Fi therefore cost a round trip, not a retransmission timeout. `make test-tcp` runs the stack on the Mac between two simulated ends with loss, delay and reordering.

A packet filter like macOS's pf guards IPv4 and IPv6, off until switched on in Settings → Network → Firewall, with `socketfilterfw --setglobalstate on` or with `pfctl -e`. When on it blocks incoming connections except to allowed services (SSH by default), with options to block all incoming connections and for stealth mode; DHCP, DHCPv6, neighbour discovery, router advertisements and replies to connections already made always get through. `pfctl` (root only) loads rules in a pf.conf subset, shows rules, states and counters; the rules are in `/etc/pf.conf`, kept on the SD card. See [docs/firewall.md](docs/firewall.md); `make test-fw` tests it.

More network tools come as packages, each installed in `/usr/bin` and run by its plain name from zsh: `traceroute` (toybox, 0BSD; root, so `sudo traceroute`), `netcat` (OpenBSD `nc`), `drill` (DNS lookups, from ldns), `iperf3` and `curl` with HTTPS (OpenSSL and Mozilla's CA list in `/usr/share/curl/cacert.pem`). The kernel shell's own `curl`, `wget`, `host` and `ping` stay as they were. For them the kernel now honours `IP_TTL` on UDP and raw sockets (it used to accept it and send 64), turns an ICMP port unreachable into `ECONNREFUSED` on a connected UDP socket (from `recv`, `send`, `SO_ERROR` and `poll`), takes `SO_BINDTODEVICE` from root (it records the interface; packets still leave by the routing table), and answers `TCP_INFO` with the connection's state, round-trip time, congestion window, windows and retransmissions, which iperf3 shows. `IP_RECVERR` and the error queue are not there, and `IPV6_UNICAST_HOPS` is still accepted and ignored. `tcpdump`, `arping` and `mtr` are not ported: the first two need `AF_PACKET` sockets with libpcap's memory-mapped ring, and mtr is GPL and needs more of the raw socket API. `make nettools` builds the packages into `build/repo-ports` and `make test-nettools BOARD=virt` installs them from a signed local mirror and uses each one, with traceroute going through two simulated routers.

The web server nginx 1.30.9 is a package too (`pkg install nginx`; BSD-2-Clause, linked with OpenSSL, PCRE2 and zlib), with HTTPS, HTTP/2, gzip, the reverse and stream proxies, `auth_basic`, `realip` and `stub_status`. It runs as the launch daemon `com.bramble.nginx`, off until `sudo launchctl enable system/com.bramble.nginx` and `kickstart`, and then at every boot; its workers run as the system account `_www`. Its configuration is installed once into `/private/etc/nginx` on the card, linked from `/etc/nginx`, so `pkg upgrade` never overwrites your edits. `make nginxpkg` builds it and `make test-nginx BOARD=virt` (or `BOARD=pi3`) installs it from a signed local mirror and serves the host over HTTP, HTTPS and HTTP/2 with 220 keep-alive connections, a reload, a log reopen and a killed worker. See [docs/nginx.md](docs/nginx.md).

On the Pi 5, Bramble runs the Active Cooler or case fan from the CPU temperature with the same steps as Raspberry Pi OS: off below 50 °C, then four speeds at 50, 60, 67.5 and 75 °C, each dropping back 5 °C lower. The boot log shows the temperature and fan speed. Without this the fan runs at full speed.

## SSH

Dropbear 2026.94 is on the card as `/Applications/dropbear.app`, with the client `dbclient.app` and `dropbearkey.app`. The server is the launch daemon `com.bramble.sshd`, off until switched on. On the desktop, an administrator switches it on and picks its port in System Settings → Network → Remote Login, as in macOS's Sharing; the pane shows the command to log in with as the signed-in user (such as `ssh root@192.0.2.20`, with `-p PORT` when the port is not 22), or why the server could not start, and says when the firewall would block the port. From a shell, `sshd start [PORT]` runs it in the background (port 22 unless given) while the console and the desktop carry on, and says it started only once the port takes connections, as the Settings switch does; `sshd enable [PORT]` also starts it at every boot, and restarts a running server on a new port; `sshd disable` stops that, `sshd stop` ends it, `sshd set on|off [PORT]` does what the Settings switch does, and `sshd status` (or plain `sshd`) says whether it is running. These are `launchctl load -F`, `enable`, `disable`, `kickstart -k` and `bootout` on `system/com.bramble.sshd`, which work too. Only root can start or stop it from a shell. A port that another program already listens on is refused. The port is kept in `/root/.dropbear/port`, and the firewall's SSH rule follows it as soon as the server listens there. Host keys are made at the first connection and kept in `/root/.dropbear` on the SD card. Log in with an account's password or with a key in `~/.ssh/authorized_keys` (the folder mode 700, the file 600). Each login gets Bramble's own shell, as on the console: an interactive session in a terminal (`ssh root@HOST`) or one command (`ssh root@HOST uname -a`) whose exit status comes back. A command that does not read its input leaves it to the next one, as in any shell, so `echo x | ssh root@HOST 'mkdir -p d; cat >> d/f'` and `ssh-copy-id` work, and `ssh HOST uname -a` does not wait for its input to close. Several sessions can be open at once. The server's log goes to `/var/log/system.log` (`log show --process com.bramble.sshd`). A password that arrives empty is logged as `Empty password attempt`, not as a bad password: OpenSSH sends an empty one when its password helper misses the prompt, which `sshpass` can do now and then, so use a key, or `SSH_ASKPASS` with `SSH_ASKPASS_REQUIRE=force`, for scripted logins. A wrong password does not hold up the right one, on the same connection or another. On the boards SSH needs Wi-Fi (Pi 3B and Pi 5). `make dropbear` builds the three apps from the signed release (`sdk/ports/dropbear`, checked against a pinned SHA-256) and `make test-ssh` logs in from the Mac to the virt board with a password and with a key. `make test-pi5fix` connects straight after each `sshd start`, tries wrong then right passwords, two clients at once and an empty password, pipes input past commands that do not read it and runs the Mac's `ssh-copy-id`. `make test-sshpane BOARD=pi3 GPU=sim` switches Remote Login on in System Settings on the simulated Pi 3 desktop, logs in from the Mac, changes the port and logs in again, checks the firewall warning and switches it off, then restarts with a setting carried over from an older version.

Screen Sharing shows the desktop in a VNC viewer on another computer, off until switched on in System Settings → Network: [docs/screen-sharing.md](docs/screen-sharing.md).

The `openssh` package adds the OpenSSH 10.6p2 tools: `ssh`, `scp`, `sftp`, `ssh-agent`, `ssh-add`, `ssh-keygen`, `ssh-keyscan` and `ssh-copy-id`, with keys, `known_hosts` and the agent's socket in `~/.ssh` and the defaults in `/etc/ssh/ssh_config`, and `sftp-server`, which Dropbear runs so `scp` and `sftp` from a Mac work. `rsync`, `autossh` and `sshpass` are packages too. See [sdk/ports/README.md](sdk/ports/README.md#openssh); `make test-openssh BOARD=virt` tests them.

## Launch daemons

`launchd` is the first program the kernel starts once the file systems are up, as on macOS. It runs the daemons in `/System/Library/LaunchDaemons` (built in) and `/Library/LaunchDaemons` (yours) as root or the job's `UserName`, starts the agents in `/System/Library/LaunchAgents`, `/Library/LaunchAgents` and `~/Library/LaunchAgents` at that user's first login of any kind (console, SSH or desktop), and stops them after the last logout. Agents that open windows (an app with windows as their `Program`, or `LimitLoadToSessionType` `Aqua`) wait for a desktop login and stop when the user leaves the desktop; an app opened this way is watched like any other job. Login Items in System Settings › Users & Groups are such agents, kept in `~/Library/LaunchAgents/com.bramble.loginitem.NAME.plist`. Jobs are XML or binary (`bplist00`) property lists with `Label`, `Program` or `ProgramArguments`, `RunAtLoad`, `KeepAlive` (true, or `SuccessfulExit`/`Crashed`), `StartInterval`, `StartCalendarInterval` (one dictionary or an array, in local time; this is cron), `StandardInPath`, `StandardOutPath`, `StandardErrorPath`, `WorkingDirectory`, `EnvironmentVariables`, `UserName`, `GroupName`, `Umask`, `Disabled`, `ThrottleInterval` (10 s unless set), `ExitTimeOut`, `DependsOn` and `LimitLoadToSessionType`. A job that ends early is started again no sooner than its throttle interval after its last start. An agent's file must belong to its user or root and not be writable by others. `plutil -lint`, `-convert xml1|binary1|json` and `-p` check, convert and print property lists.

Shutting down and restarting, from `poweroff`, `reboot`, the power key, the Apple menu or the login screen, go in order: launchd stops its jobs in reverse dependency order (agents before daemons, a job only after the jobs that name it in `DependsOn`), each with its own `ExitTimeOut`; then every other process gets SIGTERM and apps with windows are asked to quit; 5 s later what is left gets SIGKILL; then drives are unmounted, every file system is saved and every disk flushed. The desktop shows a progress bar meanwhile, and each step is logged as `shutdown:` on the serial console. See [docs/shutdown.md](docs/shutdown.md) for what was tested on hardware.

`launchctl list`, `print`, `print-disabled`, `bootstrap`, `bootout`, `load [-wF]`, `unload [-w]`, `enable`, `disable`, `kickstart [-kp]`, `start`, `stop` and `kill` take macOS's targets: `system`, `gui/UID` (or `user/UID`) and `DOMAIN/LABEL`. Changing the system domain needs root; a user may change their own `gui/UID`. `enable` and `disable` are kept in `~/Library/Preferences/com.bramble.launchd/disabled.plist` (root's for the system domain), so they last across restarts on the SD card. `kickstart` of a system daemon that was disabled when launchd read its folders and has been enabled since loads it first.

Job output with no path of its own, the kernel's messages (from boot on, each with its time since start as in `dmesg`; repeats are counted, not written again, and at most 200 lines go in per 10 s) and `syslog(3)` messages sent to `/dev/log` go to `/var/log/system.log`, turned over at 512 KiB into `system.log.0` to `.4`. Its lines are stamped in UTC; `log show [--last 10m] [--process NAME]` prints it and `log stream` follows it, both in local time, as Console does; `logger [-t TAG] [-p PRI] MESSAGE` writes to it. A job that is a `/bin/sh` command runs inside the kernel's shell, so keep long waits such as `sleep` out of it; use a program for anything that runs for long. `make test-launchd` checks it all in QEMU: the daemons and a binary property list on BOARD=virt, agents for an SSH-only login, then on a simulated Pi 3 desktop a Login Item, the power key, and a restart that signals a detached tmux and background processes whose SIGTERM handlers write files that are on the card afterwards.

## Time zones

Bramble uses the IANA time zone database (2026f, public domain), compiled on the Mac with its own `zic` in the slim format into `/usr/share/zoneinfo`: 348 files and 253 links, 248 KB (348 KB in the image's cpio, 78 KB gzipped). `sdk/ports/tzdata/build.sh` fetches `tzcode` and `tzdata` from data.iana.org, checks them against pinned SHA-256 sums and builds it as part of `make card-apps` (or `make zoneinfo`).

The zone is set in System Settings, Date & Time (search by city, country or region) or in the shell the macOS way: `systemsetup -gettimezone` (anyone), `systemsetup -settimezone Europe/London` and `systemsetup -listtimezones` (root). It is kept on the card in `bramble/timezone`, and `/etc/localtime` links to the zone file. Programs get `TZ` set to the zone name, so musl's `localtime` and `strftime` are right, and `TZ=Asia/Tokyo date` works for one command, for Bramble's `date` and for ported programs alike. The kernel reads the zone file itself for the menu bar clock, `date`, `ls -l`, `stat`, `cal`, `uptime` and `top`; Files and Get Info, Console, `log` and `launchd` (whose `StartCalendarInterval` times are local) read `/etc/localtime`. Summer time follows the file's transitions and, after the last one, its POSIX rule. `make test-tz` compares every zone with Python's `zoneinfo`, sets a zone and reboots, checks `date` and a C program across a summer time change, fires a launchd calendar job at local time and picks a zone in Settings.

## Compilers

GCC 16.2 (C and C++) and binutils 2.47 run on Bramble itself, with musl 1.2.6 as the C library. They come as one file, `bramble-devtools.cpio` (about 160 MB), at the top of the SD card's boot partition. At boot Bramble mounts it read-only under `/usr`, so `gcc`, `g++`, `cc`, `c++`, `cpp`, `as`, `ld`, `ar`, `nm`, `ranlib`, `objcopy`, `objdump`, `readelf`, `strip`, `size` and `strings` are on the shell's `PATH` (`/bin:/usr/bin`). A card without the file simply has no compilers.

`/usr` is then two layers. The archive is the lower one, and the same in-memory file system that holds `/usr` on a card without the tools sits above it. A name is looked up in the memory layer first and then in the archive, and a folder lists both, each name once. Programs run from either layer. New files and anything written go to the memory layer: the archive's folders are made there, empty, when the tools are mounted, and writing to one of the archive's files puts a copy in memory that hides it. Removing that copy shows the archive's file again, and removing one of the archive's own files or folders fails with "Read-only file system". This is where packages put their files (see the preinstall paragraph below), so a package can ship a file the tools also have, such as a header, and its copy is the one used while it is installed. `make test-usroverlay BOARD=pi3` checks this on a card with both the tools and every package.

Programs are linked as static PIE by default and run like any other program file, with the `home` permission only:

```sh
gcc -O2 hello.c -o hello && ./hello
g++ -O2 -std=c++20 shapes.cc -o shapes
gcc -O2 -pthread work.c -o work -lm
```

`gcc -dynamic` links against the shared musl instead, and `gcc -shared -fPIC` builds a shared library:

```sh
gcc -shared -fPIC foo.c -o libfoo.so
gcc -dynamic main.c -L. -lfoo -o main && LD_LIBRARY_PATH=. ./main
```

`make devtools` builds `build/bramble-devtools.cpio` in Docker from the GNU and musl release tarballs, checked against the SHA-256s pinned in `sdk/ports/gcc/sources` (see `sdk/ports/gcc/README.md` for the licences). `make test-cc` (BOARD=virt) then boots Bramble with the tools and compiles and runs, on Bramble: assembler and linker checks, hello world, a static library, libm, files, pthreads, C++20 with the standard library and exceptions, a shared library linked with `gcc -dynamic`, and a program that must fail to compile. Under QEMU hello world takes about 1 s to compile and link, and a small C++20 program about 27 s.

## Debugging

Programs can be traced with `ptrace` as on Linux: attaching and seizing, breakpoints, single steps, syscall stops, fork, clone and exec events, registers through `PTRACE_GETREGSET`, and `process_vm_readv`/`writev`. A user may trace their own processes and root may trace any, but a user cannot trace a process that has switched its user or group (as a login does) until it starts another program. `strace` (7.3) and `gdb` (17.2) are command-line ports, built with `make strace gdb` (see [sdk/ports/README.md](sdk/ports/README.md#debuggers)). A program that dies of a signal such as SIGSEGV leaves an ELF core in `/cores/core.PID`, as on macOS, once `ulimit -c unlimited` has been run in the shell; `gdb PROGRAM /cores/core.PID` shows where it stopped. gdb finds a dynamically linked program's libraries through the dynamic linker, live and in a core; `man core` describes the core file and `man ulimit` the limit. `make test-debug` (BOARD=virt) builds small C programs with `-g` and checks strace, gdb, attaching, shared libraries, core files and the permission rules.

## Archives

`zip` and `unzip` are Info-ZIP's (3.0 and 6.0), `tar` is GNU tar 1.35, `gzip` is GNU gzip 1.15 and
`bsdtar`, `bsdcpio` and `bsdunzip` are libarchive 3.8.11. All seven are named in
`sdk/packages.txt`, so the repository publishes them once they have been built and copied over with
`make publish-ports`; each is a static musl binary made from the release tarball by `make archivers`:

```sh
pkg update
pkg install zip unzip tar gzip bsdtar bsdcpio bsdunzip
zip -r notes.zip Notes          # Info-ZIP, the same tool as everywhere else
unzip -t notes.zip
gzip -f notes.txt             # tar -z needs a shell, and that path is broken; see below
bsdtar cf backup.tar.gz Notes  # libarchive picks gzip from the suffix and needs nobody
bsdtar tf backup.tar.gz        # libarchive reads what GNU tar wrote
bsdtar xf disc.iso -C somewhere
bsdunzip notes.zip
```

What does not work yet, all of it found by `make test-pkg` and recorded by it rather than hidden:

- **`tar -z` and friends.** GNU tar links no compression library; it forks `/bin/sh`, which is
  supposed to run `gzip`. The shell starts and the compressor never does, so `tar -z`, `-j` and `-J`
  end in a broken pipe. Either compress with `gzip -f` and then archive, or let `bsdtar` choose its
  filter from the suffix, which needs no shell because libarchive links its own gzip.
- **`tar tf /tmp/x.tar`.** `gzip -dc a.tar.gz > /tmp/x.tar` writes a file that `test -s` accepts, and
  GNU tar then reads that name and prints nothing — the same archive unpacked under `/root` lists
  correctly. Recorded by `make test-pkg`, not chased further; it is a VFS question, not an archive one.
- Nothing was tried on real hardware: the tests run the aarch64 binaries in QEMU.

`bsdtar` is the one that reads formats the others cannot: 7zip, ISO 9660, cab, LHA, warc, xar and RAR 4
and 5. RAR is read-only and encrypted archives are not read at all, which is a property of libarchive's
open readers rather than a Bramble limitation; `sdk/ports/libarchive/README.md` says what upstream does
and does not claim about them. Roshal's own `unrar` is deliberately not packaged: its licence forbids
putting it in a freely distributable program, which is what a package repository is.

`unzip` is a 2009 codebase without the patches distributions carry for it, so `bsdunzip` is the one to
point at an archive from elsewhere. `gunzip` and `zcat` are not separate apps here — Bramble looks up a
command by its file name, so use `gzip -d` and `gzip -dc`. `libz` is not an app: the `zlib` port builds
it as a static library for `gzip` and `libarchive` to link, which is also why it has no `pkg install`
line. Getting gzip and bsdtar to run quietly needed four system calls added to the kernel:
`utimensat` (which is also how `futimens` arrives, since this ABI has no separate number for it),
`statfs`, `fstatfs` and `utime`, and the twelve extended-attribute calls now answer `EOPNOTSUPP`
instead of printing that the number is unknown.

On top of these tools sits the **Archive Utility** (`pkg install archive`, source in `sdk/apps/archive`):
double-click an archive in Files and a window opens with a progress bar and the extractor's own log,
and the archive is extracted into a folder named after it, beside it; a folder that is already there
is never overwritten, only refused. Opened with nothing, it lists the archives in your home folders and
extracts whichever one you pick. It chooses the tool per format: `bsdunzip` for ZIP, the one that skips
a climbing entry, `bsdtar` for tar and everything libarchive reads, `gzip -d -c` for a lone `.gz` after
checking the file is not a compressed tar, and plain `tar` only for an uncompressed `.tar`.
`make test-archive` (BOARD=virt) checks the headless path and `make test-archive-gui` (BOARD=pi3)
drives the window: open, extract, close, then list and extract from the home folders.

The window needed a kernel change to exist at all. A windowed app is its own process with no shell
group around it, and `clone`, `execve`, `wait4` and `pipe2` — the four calls `posix_spawn` is made of —
answered `ENOSYS` inside one, so no app opened from the desktop could ever spawn a tool. Window apps
now get those four: a fork-style `clone` runs the child as a swapped-in slot with its own copy of the
file table, `execve` loads the new program into that slot, `wait4` blocks until the child's exit status
is in and keeps it in a zombie list until the parent reaps it, and `pipe2` gives the child the pipe the
C library synchronises on.

## Packages

`pkg` installs signed apps from a repository over HTTP into `/Packages`, which is kept on the SD card (`bramble/packages`) and searched before `/Applications`. The built-in repository is `http://pkg.brambleos.org/`.

```sh
pkg repo URL [KEY]   # set the repository (and its Ed25519 public key; the built-in key otherwise)
pkg update           # fetch and check the package list
pkg list | search WORD | info NAME | installed
pkg install NAME…    # also reinstalls a damaged package
pkg upgrade | remove NAME… | verify
```

Changing anything needs root. The list (`index`) is signed with Ed25519 and carries a serial number that may never go down, so a changed, re-signed or older list is refused; each app's size and SHA-512 are in the signed list and checked before it is written. Files are written next to the old one and swapped in, so a power cut leaves the old or the new version. An app in `/Packages` only runs if `pkg` installed it and its SHA-512 still matches, so a copied or changed file is refused. HTTPS is not supported yet; the signature is what makes plain HTTP safe.

**Two machines.** The Pis are aarch64 and the Wyse 5070 is x86_64, and one server folder holds both repositories: the aarch64 one at the root of the folder, exactly the layout and the exact lines every list has always had, and the x86_64 one in the `x86_64/` folder beside its `x86_64/pool/`, signed with the same key, its lists starting `bramble-repo-x86_64 1` (and `bramble-meta-x86_64 1`) so that a signed list from one machine can never stand in for the other's, the signature being good on both. The lines in both lists are the six fields they have always had, and both pool names are the `pool/NAME-VERSION.app` they have always been, because a list is one machine's and needs no machine in it. Each package names the machine it was packed for: `pack` writes `arch = x86_64` into the manifest of a package it packed for that machine and nothing for the aarch64 ones, where the key is absent — what every manifest has always had — and `pkgrepo.py build --arch x86_64` reads the key out of each package file and refuses one that does not name the repository's machine, so a recipe cannot claim a machine the package does not name. The kernel learns the folder from the machine it runs on, in the one place it builds the repository's address, and `pkg info` shows the machine beside the size. Where both machines have the same version of one package, the same `NAME-VERSION` name stands in both pools, and a package packed for the other machine is refused when it is pointed at for an install, the message naming both. `pkg install NAME-VERSION.app` takes a package file directly, so a copied or downloaded file installs without a repository.

The **Packages** app (`/System/Applications/Packages.app`, source in `sdk/apps/packages`) is the same thing with a window: Discover lists every package by category, Installed what is on this machine, and Updates the newer versions, with a count. The search field (Cmd+F) filters by name and description as you type. A package shows its version, description, size, licence, what it needs, the commands it adds and whether it is installed, with Install, Remove and Update buttons and a progress bar; it asks for your password through `sudo` when you are an admin but not root, and others can browse but not change anything. It reads the saved list, refreshes it when it opens (as root) and with Refresh, and keeps working from the saved list when the repository cannot be reached. The system's own apps show as part of the system and cannot be removed. It runs `pkg` in a terminal session through the kernel, like Settings › General does for `softwareupdate`, and reads the list and the download progress through `DESK_CTL` (`packages`, `pkgprogress`). `make test-pkgapp BOARD=pi3 GPU=sim` drives it against a signed local mirror.

Categories, licences, dependencies and commands come from a second signed file, `meta` (`bramble-meta 1`, with `meta.sig`), which `pkg update` fetches beside the index and keeps in `/Packages/.meta`; older versions of `pkg` never ask for it. `scripts/pkgrepo.py build ... --info sdk/package-info.txt` writes it: the category and licence of each package come from `sdk/package-info.txt`, and the kind, dependencies and commands from the package files themselves. `pkg info NAME` shows them. Without it the app groups packages by kind, guessed from their summaries. The x86_64 repository's details sit at `x86_64/meta` under `bramble-meta-x86_64 1`.

**Large packages.** A package may be up to 256 MiB, but kernels before 0.28.0 refuse the whole index if any entry is over 64 MiB, so `index` keeps only packages up to 64 MiB and stays byte for byte what older kernels read. `pkgrepo.py build` puts anything bigger in a second signed list, `pool/index-large` (`bramble-repo-large 1`, with `pool/index-large.sig`), with the index's serial and key, and writes `meta` to `pool/meta` as well as the top level, because the repository's nginx serves only `index`, `index.sig` and `pool/`. `pkg update` fetches `pool/index-large` after the index and keeps it in `/Packages/.index-large`: a 404 means there are no large packages, and a list whose signature or serial does not match the index is ignored with a note, so it cannot be mixed with another index. Its packages join the index, so `pkg search`, `info`, `install`, `upgrade`, `softwareupdate -l` and the Packages app see them like any other. The details come from `pool/meta`, then `/meta`. Older kernels never ask for the large list, and never see its packages. A large package needs room: the download is held in memory, and `pkg` keeps a copy in `/Packages` beside the files in `/usr`, so Node (98.5 MB, 1,931 files) takes about 200 MB on the card, or in memory storage (a quarter of free memory) about 1 GiB of RAM; with less, `pkg install` stops with "No space left on device" and installs nothing. `make test-bigpkg BOARD=virt` checks it all: a host test runs the 0.25.0 `parse_index` rules against a repository built with a 100 MiB package and shows the index still parses (and that the same index with the big entry in it would not), then QEMU fetches a repository served like the nginx one, with Node from `build/node/pkg` (or a generated 70 MiB package when Node is not built), installs it in memory on virt and onto a card image on raspi3b, runs it after a restart, upgrades a large package, and opens the Packages app on it.

Git is a package of its own now (`git`: `/usr/bin/git`, the helpers in `/usr/libexec/git-core`, the hook templates and the man pages), so it updates without a new card and there is only ever one copy; the card no longer carries `git.app`. `make gitpkg` builds it into `build/repo-ports`. A card built before the package is in the repository has no git until `pkg install git`.

`scripts/pkgrepo.py` builds a repository: `keygen KEYFILE`, then `build RECIPES REPO KEYFILE` for the aarch64 one at the root of the folder, or `build RECIPES REPO KEYFILE --arch x86_64` for the one in its `x86_64/` folder, where each recipe line is `NAME VERSION FILE SUMMARY` — nothing about the machine, which `pkgrepo.py` reads out of each package file and refuses when it is not the folder's. `scripts/build-repo.sh` builds the apps in `sdk/packages.txt` with the SDK and publishes them; the repository is built with it on the repository host and served by nginx as `pkg.brambleos.org` on port 80, without a redirect to HTTPS because `pkg` has none, and on port 8471 for versions before 0.160.2; the host's nginx configuration serves only the `index`, `index.sig` and `pool/` files (so `pool/index-large` and `pool/meta` are served, and the top-level `meta` is not) — the x86_64 half is served the same way out of `x86_64/`. `make test-pkg` (BOARD=virt) runs installs, upgrades and every refusal against a throwaway repository. `make test-archrepo` (BOARD=virt) builds `hello`, `bench` and `abi` twice, as aarch64 and as x86_64, publishes both halves of one folder under a throwaway key and boots a Pi guest against it: it sees and installs only the root half, a `pack --kind files` package lays down the file that names the machine that built it, the other machine's package is refused by name as if it did not exist, a package of the other machine pointed at by hand is refused naming both, and a list in format 1 is still read. `make test-archrepo-wyse` (BOARD=wyse) boots a Wyse stick over a user-mode NIC at the same folder and proves the mirror, including that the aarch64 index and signature served at the `x86_64/index` address are refused by the line that starts it.

`make sdcard` ships every package in the repository's index installed except `notes`, `vlc` and `vlc-bin` (`PREINSTALL=all`, the default; `PREINSTALL=none` for a lean card, or a list such as `PREINSTALL="python3 erlang"`, which brings what they need). `make preinstall` fetches the signed index and the packages into `build/preinstall/cache`, checks them as `pkg` does and packs them under `preinstall/` into `build/preinstall/bramble-packages.cpio`, which `make sdcard` copies next to the kernels. The packages used to be inside `bramble-firmware.cpio`, the initramfs the firmware copies to 0x20000000, which must stay under 232 MiB or it runs into the device tree (the build still stops above that); that file now holds only the firmware, the base system, the card apps and the documents: 62 MiB, down from 230 MiB with 51 packages inside. `bramble-packages.cpio` is read from the card once it is mounted, the way the developer tools are, so only FAT32's 4 GB file limit applies: all 57 packages, the Browser's six included, take 340 MiB. The boot log says `mount: mmc0: bramble-packages.cpio holds 57 packages (356.1 MB)`. A card without the file starts as before, without the packages, and says `mount: mmc0: no bramble-packages.cpio on the card, so it brings no packages to install`. At the first start with a writable card, Bramble installs them from the file as `pkg install` would: the apps and the kept packages go in `/Packages` on the card, each is recorded with its version and checksum, and the files of the library and tool packages go in `/usr`. On a writable card every later start mounts the library and tool packages from `bramble-packages.cpio`, or from the copy `pkg` keeps on the card for a version installed later, without reading their files (see Packages on the card below); without one, it reads them again and puts their files back in memory. Those files stay in memory, about 330 MiB with every package, 171 MiB of it the Browser's; on a 1 GB Pi 3B, `pkg remove browser cog wpewebkit webkit-libs icu web-fonts` gives that back from the next start. If the file is deleted after the first start, the installed packages are put back from the copies `pkg` keeps instead, but those count against the RAM file system's limit (a quarter of free memory, about 220 MB on a Pi 3B), so with every package installed the last few do not fit and the log names them. With `bramble-devtools.cpio` on the card the same happens in the memory layer above the developer tools (see Compilers): a package file the tools also have hides theirs, `pkg` does not count the tools' files as another package's or as a clash, and `pkg remove` takes away only what it placed, which shows the tools' file again. A package removed with `pkg remove` stays removed (`/Packages/.preinstalled` lists what came from the card image), a card image with a newer version upgrades what came from an older one, and `pkg list`, `pkg upgrade` and `pkg verify` treat the rest like any other install. `/usr/share/licenses/preinstalled-sources.txt` lists where the sources of the GPL and LGPL packages are. Every installed command runs by its plain name: apps through links in `/bin` (made again once the card's packages are back at each start, and removed with the package), tool packages from `/usr/bin`, in zsh, `/bin/sh`, the kernel shell (whose `which` and `type` know them), `env`, `execvp`, ssh sessions and launchd jobs; `make test-appfix` checks this from a fresh card through a restart and `pkg remove`. `make test-preinstall BOARD=pi3` (or `make test-preinst`) boots such a card in QEMU and checks the list, runs the packages and `cog --version`, removes and reinstalls one, starts a card without `bramble-packages.cpio`, and starts the first card again after deleting it. `make sim` stays lean. `make preinstall` also takes the repository's `pool/index-large` (packages from 64 to 256 MiB, such as Node), and packages built locally that the repository does not have: `PREINSTALL_LOCAL=DIR` names a repository made with `scripts/pkgrepo.py build` (for the Debian packages, `make debian-pkgs debian-firefox-pkgs debian-repo` makes `build/debian/repo`, signed with the local key `build/debian/repo.key`, or `PREINSTALL_LOCAL_KEY`), whose signed index, large index and package details are checked against that key, and every package in it goes into `bramble-packages.cpio` with what it needs; `PREINSTALL=none PREINSTALL_LOCAL=...` ships only those. With `PREINSTALL=all` and the Debian repository the file is 1.0 GiB (76 packages, Firefox and Node included), under FAT32's 4 GB limit, which `make preinstall` checks.

**Packages on the card.** On a writable card the files of a package are not copied into memory: each installed package is mounted read-only over `/usr` straight from its file in `/Packages` (or from `bramble-packages.cpio`), and a start mounts them without reading their data. They cost no RAM beyond the pages in use, the in-memory file system's quota no longer limits what can be installed, and `df` shows them as `packages` at `/usr`. Installs, upgrades and removals survive a power cut at any point. Without a writable card the files go into memory as before. See [docs/card-packages.md](docs/card-packages.md); `make test-cardpkg BOARD=pi3` tests it.

## Software updates

`softwareupdate` updates Bramble itself from the same repository and key as `pkg`, and Settings › General shows the same thing with Check for Updates, Update Now and Restart Now.

```sh
softwareupdate -l               # look for a newer system and for package upgrades
softwareupdate -i [-a]          # install it beside the running one (-a: and pkg upgrade)
softwareupdate --restart        # start it once with the firmware's tryboot
softwareupdate --status
```

Each board has its own signed index, `system/BOARD/index`, with the version and the size and SHA-512 of the kernel and the initramfs. A release goes into set A or B (`bramble-pi3-a.img` and `.cpio`, never the factory `bramble-pi3.img` or `bramble-firmware.cpio`), is checked again from the card, and is started once through `tryboot.txt`. After 20 healthy seconds Bramble points `config.txt` at it in one atomic step; if it does not start, the next power cycle comes back on the old set and the update is marked failed. Only `config.txt`, `tryboot.txt`, `bramble-update.txt` and the set files are touched, by exact name. `make system-release RELEASE_KEY=… RELEASE_VERSION=…` builds a release folder without publishing it, and `make test-update` (BOARD=pi3) tests it all in QEMU with the firmware's part simulated. [docs/update.md](docs/update.md) has the details and the steps for real hardware.

## Wi-Fi (Pi 3B and Pi 5)

The built-in Wi-Fi chip (CYW43438 on the Pi 3B, CYW43455 on the Pi 5) appears as `wlan0`. Join a network in Settings → Wi-Fi (click a network, type the password, Join), use the Wi-Fi menu in the menu bar, or use the shell:

```sh
wifi scan
wifi connect "My network" mypassword
wifi status
wifi disconnect
```

`wifi status` also shows the driver's traffic counters: frames read from the chip, the bus time each took, how many came in one read (on the Pi 5 the driver uses the length the chip announces for its next frame to read it in one transfer) and how many sequence numbers were skipped, frame sizes, combined frames (several frames the chip sends in one transfer, which the driver splits and checks part by part), frames dropped, read errors, waits for transmit credit, and on the Pi 5 the chip's interrupts. On the Pi 5 the chip's bus runs at 50 MHz (High Speed) when 8 KB written to the chip's RAM at that speed reads back intact, and at 25 MHz otherwise or after the chip has been restarted; the boot log says which, and why. It then moves data by DMA (ADMA2) once 8 KB written by DMA and 8 KB read by DMA both check out, and by programmed I/O otherwise, after a DMA error, or after a restart. `wifi tune` switches DMA and length guessing on and off and zeroes the counters, for comparing them in one session. The Pi 5 also finds the chip's interrupt line at start-up (from the firmware's device tree, or by probing), tests it, and then reads the chip when it signals rather than on every pass of the main loop; a check every 10 ms stays as a backstop, and the driver goes back to polling if interrupts stop arriving, keep firing with nothing to read, or the chip is restarted.

Open and WPA2 networks work (WPA2/WPA3 mixed networks join as WPA2); WEP, WPA3-only and enterprise networks are refused. A dropped connection is retried by itself. To join at start-up, create `wifi.conf` in this folder before `make sdcard`:

```
ssid=My network
psk=mypassword
```

It is git-ignored and goes into `bramble-firmware.cpio` on the card, so the password sits unencrypted on the SD card; it is not visible to users of the running system. The chip's firmware (Cypress licence, `boot/firmware/LICENCE.cypress`) is loaded by the Pi's boot firmware from the same file (`initramfs` in `config.txt`) and shows up read-only in `/lib/firmware`. Bramble lets the chip do the WPA2 handshake itself, which needs firmware built with the in-chip supplicant (`idsup` in the version string): for the CYW43455 that is Raspberry Pi's "minimal" build (7.45.241, `cyfmac43455-sdio-minimal.bin` in RPi-Distro/firmware-nonfree); their "standard" build leaves it out and refuses with "not supported by this Wi-Fi firmware". QEMU has no Wi-Fi chip; `make test-gui` uses a simulated one to test the Settings pane.

## Bluetooth (Pi 3B and Pi 5)

Bluetooth keyboards and mice, Classic and Low Energy, pair in Settings → Bluetooth, from the Bluetooth menu in the menu bar, or with the shell:

```sh
bluetooth scan
bluetooth connect AA:BB:CC:DD:EE:FF
bluetooth status
bluetooth forget AA:BB:CC:DD:EE:FF
```

Pairings are kept per user in `~/Library/Bluetooth/devices`. The controllers' patch files (`BCM43430A1.hcd`, `BCM4345C0.hcd`, Cypress licence) are loaded from `/lib/firmware`. The driver is untested on hardware; see [docs/bluetooth.md](docs/bluetooth.md) for the test steps and what is untested. `make test-bt-host` runs its host tests.

## USB

| Board | Controller | Notes |
|---|---|---|
| Pi 3 | DWC2 | Keyboards and mice sit behind the board's own high-speed hub, so they use split transactions. |
| Pi 4 | VIA VL805 xHCI over PCIe | The kernel starts PCIe itself and asks the firmware to load the VL805 firmware. |
| Pi 5 | Two xHCI controllers in RP1 | Needs `pciex4_reset=0` in `config.txt` (the SD card build sets it) so the firmware's PCIe set-up survives. |

Supported: USB sticks, disks and card readers (bulk-only mass storage; `lsblk` lists them), USB network adapters that use CDC Ethernet or a Microchip LAN95xx or LAN78xx chip, boot-protocol keyboards and mice (U.S., British (PC), British – Apple or Polish – Programmers layout, chosen in Settings > Keyboard; Option types the layout's characters, such as # on Option-3 in British, and never sends Esc; Shift, Ctrl, Caps Lock and Num Lock with LEDs, arrows and function keys as ANSI sequences, key repeat), USB 2.0 hubs up to five deep, and hot-plug. SuperSpeed hubs are left alone; their USB 2.0 half carries the keyboard and mouse. On the xHCI boards each root port's connections, drops, warm resets and over-current are logged with the port's PORTSC register; see [docs/usb.md](docs/usb.md).

Drives mount by themselves at `/Volumes/NAME` and appear on the desktop and in Files: FAT12, FAT16, FAT32, exFAT and ext2, ext3 and ext4 read and write, with MBR or GPT partition tables or none (NTFS is named and skipped). ext4 changes go through its journal, and a journal left by Linux is replayed when the drive is plugged in; a volume with features Bramble cannot write (quotas, encryption, bigalloc and a few others), or one Linux did not unmount cleanly, mounts read-only and says why. Eject a drive before unplugging it (the eject button in the Files sidebar, right-click → Eject, Cmd+E, or Settings → Storage); one pulled out while mounted is reported, and what was already written stays intact. A drive that was not ejected properly can still be used while it is checked in the background; space lost to the interruption comes back when the check finds nothing wrong, and a drive with real damage stays usable without freeing anything until Windows or macOS has repaired it.

If something fails, the reason is printed on screen and the rest of the system keeps running. After a kernel panic the message stays on screen for 10 seconds, then the board reboots.

## Apps

Programs run at EL0 from Bramble's own `.app` files. Type a path (`/Applications/hello.app`, `./hello.app`) or the name of an app in `/Applications` (`hello.app`). Its output goes to the shell, so pipes and `>` work, and Ctrl-C stops it (`$?` is 130). An app that faults is killed with one line, for example `null.app crashed: data abort reading 0x0 at pc 0x40000112e0`, and `$?` is 128 plus the signal number (139 for a bad access, 132 for an undefined instruction). A damaged file is refused with the reason, for example `hello.app: damaged (hash does not match)`, and `$?` is 126. Apps in the initrd's `apps/` folder appear read-only in `/Applications`.

```sh
make apps        # build user/ and tools/pack, then pack every test app into build/apps
make test-apps   # BOARD=virt or BOARD=pi3: run them all in QEMU, plus damaged files, Ctrl-C and 200 runs
```

**Format (version 1, little-endian).** A 96-byte header: magic `BRAMBLE\0`, version u16 = 1, flags u16 = 0, header size u32 = 96, file size u64, entry u64 (an offset into the image), image size u64 (a page multiple up to 64 MiB), stack size u32 (a page multiple from 16 KiB to 8 MiB), then u32 offset and length/count pairs for the manifest (at most 4 KiB), the segment table (at most 16 rows) and the relocation table (at most 1,000,000 entries), then u32 program-header count (1 to 64) and u64 program-header offset (an offset into the image), then zeros. Without the `home` permission an app cannot read or write the user's folder, without `drives` it cannot reach /Volumes, and anywhere else it may only read, and only under /Applications, /etc, /var/log and /var/run; every app may use /dev/null, /dev/zero, /dev/random, /dev/urandom, /dev/full, /dev/tty and pseudo-terminals. `accounts` lets an app running as root become another user and read /etc/shadow; `shell` lets it start Bramble's shell (`/bin/sh` and the commands in `/bin`). The manifest is UTF-8 `key = value` lines: `name` and `version` are required and `permissions` is an optional comma list of `home, drives, network, window, accounts, shell`. Each 32-byte segment row holds file offset u64, file size u32, flags u32 (1 read, 2 write, 4 execute), image offset u64 (page-aligned) and memory size u64; the rest of the memory size is zero-filled, segments may not overlap or share a page, and write with execute is refused. Each relocation is a u64 image offset, 8-aligned and outside execute segments, where the loader adds the load address to the u64 stored there. The last 64 bytes are the SHA-512 of everything before them. Every offset and count is checked before anything is allocated.

**SDK.** `sdk/` has a Rust and a C template plus `sdk/README.md`; `bramble-app new rust|c NAME` copies a template and `bramble-app build [--release]` builds it and packs `NAME.app` (see sdk/README.md for the flags it uses).

**pack.** `pack INPUT.elf OUTPUT.app --name NAME --version V [--permissions a,b] [--stack SIZE]` turns a static PIE (ET_DYN) aarch64 ELF into an `.app`: its PT_LOAD segments become segments, its lowest address becomes image offset 0, and its R_AARCH64_RELATIVE relocations become the relocation table. A thread-local block (PT_TLS) is allowed: as on Linux, the program sets up its own thread pointer from the program headers, which musl does. A dynamic PIE (one with an interpreter) is packed with no relocation table, since the dynamic linker relocates it. Anything else (other relocation types in a static program, text relocations, a writable and executable segment) is refused with the reason.

**Building an app.** Add a crate under `user/apps/` that depends on `user/rt` and add its name to `APPS` in the Makefile:

```rust
#![no_std]
#![no_main]

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    rt::println!("Hello from a Bramble app");
    0
}
```

`user/.cargo/config.toml` builds for aarch64-unknown-none with `-C relocation-model=pie` and links a static PIE with rust-lld (`-pie --no-dynamic-linker -z max-page-size=4096`). `rt` gives `_start`, `print!`, `println!`, `eprintln!`, a panic handler that prints the message and exits with 101, and the system calls under their Linux names.

**System calls** follow the Linux arm64 convention: `svc #0` with the number in x8, arguments in x0–x5 and the result in x0; every other register is kept, and errors come back as negative errno values. The table is in `src/syscall.rs`.

Linux arm64 programs built against musl (C with `zig cc -target aarch64-linux-musl`, Rust with `aarch64-unknown-linux-musl`) run unchanged once packed. Supported, by group:

- **Processes:** `clone` as fork and vfork (each child gets a copy of the memory), `execve` (the new program keeps at most the permissions of the old one, and windowed apps are refused), `wait4` with `WNOHANG`, `exit`, `exit_group`, `getpid`, `getppid`, `gettid`, `setpgid`, `getpgid`, `setsid`, `getsid`, `set_tid_address`. Children show in `ps`, `top` and `htop` and end with the program the shell started. An `execve` of `/bin/sh` or `/bin/COMMAND` runs Bramble's shell in that process (with the `shell` permission), so `system()`, `popen()` and `sh -c` work. A windowed app has no shell group around it and now gets `clone` as fork, `execve`, `wait4` and `pipe2` on its own, so a GUI app can spawn a tool and wait for it; such a child is not a group member and does not show in `ps`.
- **Users:** `getuid`, `geteuid`, `getgid`, `getegid`, `getresuid`, `getresgid`, `setuid`, `setgid`, `setreuid`, `setregid`, `setresuid`, `setresgid`, `setfsuid`, `setfsgid`, `getgroups`, `setgroups`. Becoming another user needs root and the `accounts` permission; the home folder an app may use follows its user. `/etc/passwd`, `/etc/group` and `/etc/shadow` (mode 600) are written from the accounts.
- **Threads:** `clone` with `CLONE_THREAD` (shared memory, files and signal handlers, `CLONE_SETTLS`, `CLONE_PARENT_SETTID`, `CLONE_CHILD_SETTID`, `CLONE_CHILD_CLEARTID`), so pthreads and Rust's `std::thread` work. `futex` WAIT, WAIT_BITSET (with timeouts on either clock), WAKE, WAKE_BITSET, REQUEUE and CMP_REQUEUE. Threads run on every core, the first one included, and the threads of one process run on several cores at once; `sched_setaffinity` (and `pthread_setaffinity_np`) pins a thread to cores, `sched_getcpu` says which core it last ran on, and `make test-smpthreads` (BOARD=virt or pi3) checks it. A signal sent to the process goes to a thread that does not block it.
- **Signals:** `rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn`, `kill`, `tkill`, `tgkill`. Handlers get a Linux signal frame (registers, FP/SIMD state and the old mask) and `SA_RESTART`, `SA_NODEFER`, `SA_RESETHAND` and `SA_RESTORER` work. Ctrl-C sends SIGINT to the foreground process group; a write to a pipe nobody reads raises SIGPIPE; a dead child raises SIGCHLD; a fault raises SIGSEGV, SIGBUS or SIGILL, which a handler may catch. `signalfd4` (with `SFD_NONBLOCK` and `SFD_CLOEXEC`) reads blocked signals as `signalfd_siginfo` records and works with `ppoll` and `epoll`. `rt_sigsuspend`, `ppoll`, `pselect6` and `epoll_pwait` wait with the signal mask they are given and return EINTR once a handler has run, even when the signal comes as the wait is being retried, so a shell waiting in `sigsuspend` cannot miss SIGCHLD; `make test-sigchld` (BOARD=virt or pi3) checks this with tens of thousands of short children from C programs, zsh and, on pi3, the Terminal.
- **Files and pipes:** `openat` (with `O_NOFOLLOW`, `O_CLOEXEC`, `O_NONBLOCK`), `read`, `write`, `readv`, `writev`, `pread64`, `pwrite64`, `lseek`, `close`, `dup`, `dup3`, `fcntl`, `pipe2` (64 KiB, writes up to 4 KiB are atomic), `ppoll` and `pselect6` on terminals, pipes, sockets and pseudo-terminals, `newfstatat`, `fstat`, `statx`, `getdents64`, `mkdirat`, `unlinkat`, `renameat`, `renameat2`, `symlinkat`, `linkat`, `readlinkat`, `faccessat`, `fchmod`, `fchmodat`, `fchown`, `fchownat`, `utimensat`, `statfs`, `fstatfs`, `ftruncate`, `fsync`, `getcwd`, `chdir`, `fchdir`, `umask`. Paths are checked against the app's permissions after every symbolic link is followed, so a link cannot reach outside them. `futimens(3)` arrives as `utimensat`, since this ABI has no separate call for it; access times are not stored, so the access half of a pair is accepted and ignored, and an archive extractor gets its modification time back. `statfs` and `fstatfs` report the volume a file is on in bytes and 4096-byte blocks, which is what `df(1)` and `statvfs(3)` want. The twelve extended-attribute calls are on the table and answer `EOPNOTSUPP`, because Bramble's filesystems store no attributes; that is a filesystem saying it has none rather than a kernel missing the call, which is the difference an archive tool notices.
- **Sockets** (apps with the `network` permission): IPv4 TCP and UDP through `socket`, `bind`, `listen`, `accept`, `accept4`, `connect` (blocking or non-blocking), `getsockname`, `getpeername`, `sendto`, `recvfrom`, `sendmsg`, `recvmsg`, `setsockopt`, `getsockopt` (`SO_ERROR`, `SO_RCVTIMEO`, `TCP_NODELAY`), `shutdown`, and `read`/`write` on them. Traffic to 127.0.0.0/8, `::1` and the machine's own addresses stays inside (`lo` in `ifconfig` and `ip addr`), with or without a network card. `socketpair` (AF_UNIX) works without the permission. `/etc/hosts` and `/etc/resolv.conf` (kept in step with DHCP) let musl's `getaddrinfo` resolve names.
- **Terminal and descriptors:** `ioctl` TCGETS/TCSETS (raw and cooked modes), TIOCGWINSZ, TIOCGPGRP, TIOCSPGRP, TIOCGSID, FIONBIO, FIONREAD, FIOCLEX and FIONCLEX.
- **Pseudo-terminals:** `/dev/ptmx` and `/dev/pts/N`, so `posix_openpt`, `grantpt`, `unlockpt`, `ptsname`, `openpty` and `ttyname` work, with a line discipline (line editing with erase, kill and word erase, echo, ICRNL and ONLCR, Ctrl-C, Ctrl-\ and Ctrl-Z as signals to the foreground group, VMIN and VTIME). `ioctl` TIOCSWINSZ (with SIGWINCH), TIOCSCTTY, TIOCNOTTY, TIOCGPTN, TIOCSPTLCK, TIOCGPTPEER, TCFLSH and TIOCOUTQ; `/dev/tty` is the controlling terminal. When the master closes, reads on it give EIO.
- **Memory and time:** `brk`, `mmap` (anonymous), `munmap`, `mremap`, `mprotect`, `madvise`, `nanosleep`, `clock_nanosleep`, `clock_gettime`, `getrandom`, `prlimit64`, `sysinfo`, `uname`, `sched_yield`, `sched_getaffinity`, `sched_setaffinity`, `getcpu`, `futex`, `prctl`.

A pointer the app may not read or write gives -EFAULT (-14). Any other number gives -ENOSYS (-38), and the shell prints `NAME.app: unknown system call N` the first time each number is used in a run. A blocked call (an empty pipe, socket or pseudo-terminal, `wait4` on a running child, a futex, `ppoll`, `pselect6`) parks only that thread; the others keep running, and long-running ones move to the other cores.

**Memory.** An app gets a 1 GiB window at 0x40_0000_0000 with its own level-2 table and level-3 pages from the kernel heap, zeroed before they are mapped and freed when it ends. The image starts at 0x40_0001_0000, so the first 64 KiB are unmapped and null pointers fault, and the stack ends at the top of the window with unmapped space below it. Code pages are read-only, data pages never executable, and kernel mappings are neither readable nor executable from EL0. Every pointer an app passes is checked against its own page tables.

**Dynamic linking.** musl's dynamic linker, `/lib/ld-musl-aarch64.so.1`, is part of the base system and is also `libc.so`. When a program names it in PT_INTERP, Bramble maps the program and the linker and starts the linker with AT_BASE, AT_PHDR, AT_PHENT, AT_PHNUM, AT_ENTRY, AT_EXECFN and AT_SECURE; the linker then maps the libraries the program needs with `mmap` and `mprotect`, and `dlopen`, `dlsym` and `dlclose` work. Static PIE programs are loaded exactly as before. A dynamic program, packed into an `.app` or not, gets the same permissions as a static one. Libraries load only from `/lib`, `/usr/lib` (and folders under them) and the folder holding the program: mapping any other file executable is refused with EACCES and a message naming the file. `$ORIGIN` works, since `/proc/self/exe` names the program. A program or library with text relocations is refused, because its code would have to be writable. A program whose file has the setuid or setgid bit, or that runs with differing real and effective IDs, gets AT_SECURE, so the linker ignores `LD_LIBRARY_PATH` and `LD_PRELOAD`. `ldd PROGRAM` lists what a program needs and where each library was found. The rule is about loading files: memory a program maps itself may still be made executable, as a JIT needs. A JIT writes code into memory mapped without execute, `mprotect`s it to read and execute (write and execute together is refused unless the program asks for JIT memory with the `jit` permission or an ELF note; see `docs/webkit-kernel.md`), and may clean the caches for it from EL0 with `__builtin___clear_cache` (`dc cvau` and `ic ivau`); the kernel also cleans the data cache and invalidates the instruction cache whenever a page becomes executable. `make test-dynlink` (BOARD=virt) builds dynamic programs, a library and a plugin with the SDK and checks all of this on Bramble.

**Linux glibc programs.** Unmodified arm64 Debian 13 programs built against glibc run from a compat tree in `/usr/compat/debian` (`pkg install debian-base`, and `debian-gtk` for GTK 3 apps through the Wayland bridge): bash, python3, perl, git, curl, GTK 3 and headless Firefox ESR. `make test-glibc` checks them on virt and pi3; see [docs/glibc.md](docs/glibc.md).

**Sandboxing.** `seccomp` (filters in classic BPF, strict mode, TSYNC, every action but user notification) and `prctl` `PR_SET_NO_NEW_PRIVS` work as on Linux, with `Seccomp:` and `NoNewPrivs:` in `/proc/PID/status`, so programs that sandbox themselves, Firefox's content processes among them, run with their sandbox on. `make test-seccomp` (BOARD=virt or pi3) checks it; see [docs/seccomp.md](docs/seccomp.md).

**Also there.** IPv6, AF_UNIX sockets with paths, System V and POSIX shared memory, and job control (stopping and resuming with Ctrl-Z).

## Licence

MIT, see [LICENSE](LICENSE). Firmware, fonts and a few files by others keep their own licences: [THIRD-PARTY.md](THIRD-PARTY.md).
