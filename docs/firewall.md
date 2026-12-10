# Firewall

Bramble has a stateful packet filter in its network stack, modelled on macOS's pf, for IPv4 and IPv6. It is off by default, as macOS ships. There are three ways to drive it:

- **System Settings → Network → Firewall**, as on macOS: a Firewall switch; when on, *Block all incoming connections*, a switch per allowed service (Remote Login (SSH) at first), and *Enable stealth mode*. Only an administrator can change them.
- **`socketfilterfw`**, the same settings from the shell (`--setglobalstate on`, `--setblockall`, `--setstealthmode`, `--add 8080/tcp`, `--listapps` ...). See `man socketfilterfw`.
- **`pfctl`**, root only: `-e` and `-d` turn the filter on and off, `-f FILE` loads rules in a pf.conf subset (`-n` only checks them), `-s rules|states|info|timeouts|memory|Anchors|all` shows them (`-sr`, `-ss`, `-si`, with `-v` for counters), `-F` flushes, `-z` clears counters and `-a ANCHOR` works on an anchor. See `man pfctl` and `man pf.conf`.

The firewall settings and pfctl drive one filter: the settings become the rules of the anchor `com.bramble.firewall`, which the default `/etc/pf.conf` calls, and turning either on or off turns the filter on or off.

```
set skip on lo0
set block-policy return
anchor "com.bramble.firewall"
pass out all keep state
```

With the firewall on, the anchor holds `block return in all` (`block drop in all` in stealth mode), then quick passes for Bonjour (UDP 5353), ping (unless stealth mode is on) and each allowed service (none with *Block all incoming connections*). The SSH service follows the port in `/root/.dropbear/port`: the anchor is remade whenever a program starts listening on a TCP port, so a port changed in System Settings → Network → Remote Login or with `sshd enable PORT`, or carried over at boot, is let in as soon as the server listens on it. Remote Login asks the filter, without counting, whether an incoming connection to its port would pass, and says so next to its switch when it would not.

## What always gets through

Whatever the rules say:

- DHCP (UDP 67 and 68) and DHCPv6 (UDP 547 and 546), both ways;
- ICMPv6 router solicitations and advertisements, neighbour solicitations and advertisements, redirects and multicast listener queries and reports (types 130–137 and 143);
- ARP, and the neighbour discovery and MLD messages the stack sends itself (they do not go through the filter);
- packets of a connection the filter tracks (the state table is read before any rule), and ICMP errors about them;
- interfaces named in `set skip` (`lo0` by default);
- the console and local sockets (AF_UNIX), which never reach the network stack.

When the filter is turned on, open TCP connections are added to the state table as established, so an SSH session that turns the firewall on keeps working. Reloading rules keeps states.

## Stealth mode and replies

A blocked packet is dropped, or with `block return` (the firewall's choice without stealth mode) answered: TCP with a reset, UDP with ICMP port unreachable (type 3 code 3) or ICMPv6 port unreachable (type 1 code 4). Replies are never sent to multicast or broadcast destinations and are limited to 100 a second. In stealth mode nothing blocked gets a reply, echo requests are dropped, and TCP and UDP packets that the rules pass but that no socket would take (a closed port, even an allowed one) are dropped instead of answered.

## Rules and states

The pf.conf subset covers macros, `set block-policy`, `set skip on`, `set timeout`, `set limit states`, `set loginterface`, `pass`/`block` (`drop`, `return`, `return-rst`, `return-icmp`, `return-icmp6`), `in`/`out`, `log`/`log (all)`, `quick`, `on [!] IFACE`, `inet`/`inet6`, `proto`, `from`/`to` with addresses, prefixes, `any`, `self` and `!`, ports with `= != < <= > >=`, `a:b`, `a >< b` and `a <> b`, `flags`, `icmp-type`/`icmp6-type` with `code`, `keep state` with `max`, `max-src-states` and `max-src-conn-rate`, `no state`, `label`, lists in braces and one level of named anchors. Last match wins unless a `quick` rule matches. `pass` keeps state and TCP keep-state rules match `flags S/SA` by default, as in pf. Tables, nat/rdr/binat, scrub, match, queues, user/group, route options, OS fingerprints, nested or wildcard anchors and if-bound states are refused with an error naming the line.

States are floating (not tied to an interface). TCP states follow pf's peer states (SYN_SENT, ESTABLISHED, CLOSING, FIN_WAIT_2, TIME_WAIT ...) and timeouts; sequence numbers are not checked. UDP states go SINGLE then MULTIPLE; ICMP echo states are keyed on the echo id; other protocols get address-only states. A UDP query sent to a multicast group (such as mDNS) takes unicast replies from any address on the same ports. The state table holds 4096 states unless `set limit states` says otherwise (at most 65536); a new state beyond a limit is dropped and counted (`state-limit`, `src-limit` in `pfctl -si`).

`log` rules write `pf: rule N/0(match): pass in on eth0: 10.0.2.2.51034 > 10.0.2.15.2424: tcp S` lines to the kernel log (`dmesg`, and from there `/var/log/system.log`), at most 20 a second.

## Where it lives

- `src/net/pf/rules.rs`: the rule language: parser, printer (`pfctl -sr` form) and tables of protocols, services and ICMP names.
- `src/net/pf/state.rs`: the filter: rule evaluation, anchors, the state table, limits, counters and the `-ss`/`-si` text.
- `src/net/pf/settings.rs`: the firewall settings, their file and the anchor they make.
- `src/net/pf/mod.rs`: the kernel side: the global filter, packet decoding, the hooks, replies, stealth mode, logging and saving, and `blocks_tcp_in`, the check Remote Login uses.
- Hooks: `ip_input` and `send_ip`/`send_multicast` in `src/net/mod.rs`, `ip6_input` and `send6` in `src/net/ipv6.rs`; two helpers in `src/net/tcp.rs` (the open connections, and whether a segment would be taken).
- `src/shell/pfctl.rs`: `pfctl` and `socketfilterfw`; `src/shell/ctl.rs`: the `firewall` and `fwset` requests System Settings sends.

Packets are checked after the IP header is validated and the destination found to be this computer, and after routing on the way out, so the interface is known both ways. With the filter off the hooks cost one atomic load.

## Saving

`/etc/pf.conf` is loaded at every start. `pfctl -f /etc/pf.conf` saves the file to the card as `bramble/pf.conf`, which becomes `/etc/pf.conf` at the next start (editing `/etc/pf.conf` without loading it keeps the change only until the restart). The firewall settings and whether the filter is on are in `bramble/firewall.conf`. Without a card (the virt board) everything works but lasts until the restart.

## Tests

`make test-fw BOARD=virt` runs:

1. the host tests in `tools/fw-host` (parser, printer, evaluation, quick and last match, TCP/UDP/ICMP states and expiry, related ICMP errors, multicast replies, the always-pass list, limits, logging, adopted connections, the settings file and anchor);
2. on the virt board, through QEMU user networking with IPv4 host forwards: off by default, socketfilterfw on, stealth mode, block all and off, allowed and blocked ports (open, reset, silent), UDP, outgoing TCP, UDP and ping state over IPv4 and IPv6 (`pfctl -ss`), and DHCP, router advertisements and neighbour discovery after the link drops in block-all stealth mode;
3. `pfctl` with its own rules: `-nf`, `-e -f`, `-sr`, `-vsr`, port ranges, `quick`, `return` and `drop`, `max-src-conn-rate`, `log` in `dmesg`, `no state` against `keep state`, a bad file refused with its line, root only, `-F states`, `-z`, `-d`;
4. IPv6 and IPv4 packets from a raw peer on a QEMU datagram socket, since QEMU's host forwards take only IPv4 host addresses: a router advertisement and a neighbour solicitation in block-all stealth mode, then for each setting a SYN to an allowed, a blocked and a closed port, echo requests and UDP, checking for SYN-ACK, reset (with the right ack), ICMP and ICMPv6 port unreachable or silence, with checksums checked;
5. on the Pi 3B machine with the GPU-simulating desktop, a card image and a USB network adapter: the Firewall and stealth switches clicked in System Settings, a rule added to `/etc/pf.conf` and loaded, a service added; after poweroff the card is read on the Mac; after a restart the filter is on from the start, DHCP gets through, the rules, stealth mode and service are back, and the Firewall switch turns it all off, saved too.

## Boards

The filter is board-independent code in the IP layer, so it covers every interface: the virtio card (virt), the USB network adapter (simulator), LAN9514/LAN7515 Ethernet on the Pi 3B/3B+, RP1 Ethernet on the Pi 5 and Wi-Fi on the Pi 3B and Pi 5. Only QEMU's virt and raspi3b machines are tested; none of it has run on hardware. The Pi 4 has no network driver yet (GENET is not written, and it has no Wi-Fi driver), so nothing reaches the filter there.

To check on hardware, with another computer on the same network (`nc` and `nmap` on a Mac or Linux):

1. Without the firewall, `nc -vz BRAMBLE 22` connects (with `sshd start`) and `nc -vz BRAMBLE 2323` is refused.
2. Turn on System Settings → Network → Firewall. Port 22 still connects; 2323 is refused at once. `ping BRAMBLE` answers. `pfctl -ss` on Bramble lists the connections, `pfctl -si` counts blocked packets.
3. Turn on stealth mode: `ping` gets no answer, `nc -vz -w 3 BRAMBLE 2323` times out, `nmap -Pn -p 22,2323 BRAMBLE` shows 22 open and 2323 filtered.
4. Turn on *Block all incoming connections*: port 22 times out too. Unplug and plug the cable (or leave and join Wi-Fi): the address comes back by DHCP, and IPv6 by router advertisement.
5. Restart: `dmesg | grep pf:` shows `pf: enabled ...`, and the settings are as they were. Turn the firewall off: everything answers as in step 1.
6. With the firewall on, open an SSH session and run `socketfilterfw --setglobalstate off; socketfilterfw --setglobalstate on`: the session stays up.
