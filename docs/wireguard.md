# WireGuard

One VPN tunnel, carried in userspace. `pkg install wireguard` puts the four programs in `/usr/bin` and brings the
window with it, in a package of its own named `wireguard-app` — the desktop only lists applications out of
`/Packages` and the application folders, so the repository installs it there. Say Utilities → WireGuard to find it.
Nothing is in the kernel, and no part of the Linux implementation is on the card. The tunnel moves
packets through the cryptography of the `boringtun` crate, which follows the public WireGuard specification, and
the manual pages and this file say plainly that WireGuard is a registered trademark of Jason A. Donenfeld and that
this is not his app.

```
sudo pkg install wireguard
```

## A configuration in, and the tunnel on

The app is where this lives day to day. Open **Utilities → WireGuard**: an empty window asks you to import a
`.conf` file or add a tunnel of your own.

**Import a `.conf`.** File → Import… (⌘I) lists the `.conf` files you can reach — one from a provider, one copied
off another machine, the example the package installed at `/etc/wireguard/wg0.conf`. Pick it and say what the tunnel should be called: the file
name's stem is suggested, and the tunnel becomes `/etc/wireguard/NAME.conf`. The window asks for the administrator's
password, because writing a configuration and turning a tunnel on are root's work; the app itself does neither. What
it runs is `wireguardctl import FILE NAME`, and that program reads the file, checks that it is a configuration it
can use, and only then writes it 0600 and owned by root. A file that fails the check leaves the tunnel it would have
replaced exactly as it was.

**Switch it on.** Select the tunnel and press **Connect** (⌘⌾), or the switch in the row. The daemon for that tunnel
starts, is handed the keys over its socket in `/var/run/wireguard`, gives the machine the address from the file, and
the row says `Active` with the time of the last handshake. Until a peer has answered, the handshake line says
`never` and the tunnel carries nothing: keys alone are not a connection. `wg show wg0` says the same thing in a
terminal, and `log show --process wireguardd` or `/var/log/wireguard.wg0.log` says what the daemon thought while it
was coming up.

Turning a tunnel on or off says nothing about the next boot; turning it off puts the resolver and the routes back the way they were.

**Full tunnel.** A peer's `AllowedIPs` are the routes the tunnel installs, so a configuration whose peer allows
`0.0.0.0/0` carries everything, and one that allows `10.8.0.0/24` carries only that net. A tunnel that takes every
address still has to get its own encrypted packets *out* of the machine, so the daemon adds a host route through the
physical gateway for each peer's endpoint and keeps it while the default route belongs to the tunnel. `DNS` servers
are then asked through the tunnel — except one that is itself an address the tunnel carries, which is asked the
direct way, since its answer would otherwise have to arrive over the tunnel that is not up yet.

**Start at boot.** The box in the row, or `wireguardctl boot wg0 on`, writes
`/Library/LaunchDaemons/com.wireguard.wg0.plist` and tells `launchd` to enable and bootstrap it, so the tunnel is up
before anyone logs in, and stays up across a restart. The job the *package* installs is written off
(`<key>Disabled</key>`): a configuration with no real peer in it cannot come up, and a job that tries at every boot
writes its failure into the log for nothing. Switching the box on is what turns it on, and `boot wg0 off` takes the
job away and disables the name, so the package's own off copy is still off after a restart.

Everything but reading the status needs an administrator. Keys never travel in an argument, a log line or a process
name: they are read from files the helper itself made 0600, and passed over the daemon's socket.

## What is not here

| | |
|---|---|
| An IPv6 endpoint | A peer must be reached over IPv4. An `Endpoint` written as an IPv6 address, or naming a host with only an AAAA record, is refused when the file is read, and a running tunnel keeps the endpoint it had. The tunnel's own address may still be IPv6, and traffic inside it may be IPv6: what is missing is the outer address the encrypted packets go to. |
| More than eight tunnels | Eight are what the network stack's tunnel device takes; a ninth is refused, and the app says so. |
| A kernel module | There is no `wg` in the kernel and no `WG_GENERIC` to build. Everything is one process per tunnel, which is also what `wireguardd`'s `--once` is for. |
| The Linux tools' whole grammar | `wg-quick` reads `PrivateKey`, `Address`, `DNS`, `ListenPort`, `MTU`, `FwMark` and, per peer, `PublicKey`, `PresharedKey`, `Endpoint`, `AllowedIPs` and `PersistentKeepalive`. `Table`, `PreUp`, `PostUp`, `PreDown` and `PostDown` are not acted on: no hook from a configuration file runs as root on this machine. A file written for another system is read for the parts that mean something here, and the rest is left alone. |
| Split DNS by domain | `DNS` takes addresses, three at the most. Search domains and per-domain routing are not looked at. |
| Its mark | The icon is a hexagon with a keyhole, drawn for this. The app is not the official WireGuard app, says so in its About sheet, and does not carry Donenfeld's mark. |

## The four programs

| | |
|---|---|
| `wireguardd` | one tunnel: keys in, packets out, the device made. See `wireguardd(8)`. |
| `wg` | status and keys, the same grammar as elsewhere: `wg`, `wg show wg0`, `wg genkey`, `wg pubkey`, `wg set`, `wg setconf`. See `wg(8)`. |
| `wg-quick` | `up`, `down` and `save` for one file. See `wg-quick(8)`. |
| `wireguardctl` | what the app asks root to do, one command at a time, writing `/var/run/wireguard/ui` as it goes. See `wireguardctl(8)`. |

`make wireguard-pkg BOARD=pi5` (or `wyse`) builds `build/wireguard-ARCH.pkg` from those, the app,
the off boot job, the example configuration, and the licence texts of every crate linked into the daemon
under `/usr/share/licenses/wireguard/` — the BSD-3-Clause notice of `boringtun` among them, since a BSD notice has
to travel with the binary. `docs/third-party-crates.txt` carries the same texts grouped by licence, and
`scripts/crate-notices.py` writes both.

## Taking it away

`sudo pkg remove wireguard` takes the programs, the licence texts and the boot jobs it installed. The manual
pages stay: they belong to the system.
It leaves `/etc/wireguard` alone: the configurations are yours, and they outlive the package. Install the package
again and the tunnels are where you left them — the example comes back into `/usr/etc/wireguard`, your
`/etc/wireguard` keeps its own files, and `wireguardctl status` reads the ones in `/etc`. The logs under `/var/log`
stay too, which is deliberate: a tunnel that stopped working at boot is worth reading about after it is gone. Your configurations stay in `/etc/wireguard` (the folder is `/private/etc/wireguard`), and a later install finds them there.
