# nginx

nginx 1.30.9, the current stable release, is a repository package (`pkg install nginx`). It runs as a launch
daemon, `com.bramble.nginx`, which is off until switched on, like Remote Login.

```
sudo pkg install nginx
sudo launchctl enable system/com.bramble.nginx
sudo launchctl kickstart system/com.bramble.nginx
```

After `enable` it also starts at every boot (on a card; see [Paths](#paths) for the virt board). Open
`http://ADDRESS/` for the welcome page.

## Build

`make nginxpkg` builds `build/repo-ports/nginx.pkg` from `sdk/ports/nginx/build.sh`. It needs `make libs` first
(the target depends on it), which now also builds PCRE2 10.49 (`sdk/ports/pcre2`, BSD-3-Clause with the PCRE2
exception, 8-bit library only, no JIT; called with the four `make libs` arguments it builds the static library,
with one argument it is the browser's shared build in Docker as before). The nginx tarball is checked against a
pinned SHA-256 (its PGP signature by Roman Arutyunyan, 43387825DDB1BB97EC36BA5D007C8D7C15D87369, was checked once
when the hash was pinned).

nginx is linked statically against the libraries from `make libs`: OpenSSL 3.5, PCRE2 10.49 and zlib. The binary
is a single static aarch64 program, packed with the permissions `home,drives,network,accounts,shell`
(`accounts` lets the master switch its workers to `_www`).

Modules built in:

| | |
|---|---|
| HTTP | the core modules nginx builds by default (static files, index, autoindex, gzip, proxy, FastCGI, uwsgi, SCGI, gRPC, memcached, rewrite with PCRE2, access, auth_basic, limit_req, limit_conn, map, geo, split_clients, referer, upstream hashing and keep-alive, mirror, empty_gif, browser, userid, SSI, charset) |
| added | `http_ssl`, `http_v2`, `http_realip`, `http_stub_status`, `http_gzip_static`, `http_auth_request` |
| stream | `stream` with `stream_ssl`, `stream_realip`, `stream_ssl_preread` and the default stream modules |
| events | `poll` (used by default, see below), `epoll`, `select` |

Left out: HTTP/3 and QUIC, threads and `aio`, `mail`, `image_filter` (libgd), `xslt` (libxslt), `geoip`, `perl`,
and dynamic modules. Nothing else in the configure list needs a library Bramble lacks.

nginx's `configure` runs about twenty small test programs to learn about the target, which a Mac cannot run.
`sdk/ports/nginx/bramble.patch` adds `auto/cross`: when `NGX_CROSS_ANSWERS` names a file, each run test takes its
answer from it instead (`sdk/ports/nginx/cross-answers`: the type sizes, byte order, and which of epoll, sendfile,
prctl, the two shared `mmap` forms, System V shared memory and POSIX semaphores work on Bramble). The patch
touches `auto/feature`, `auto/types/sizeof` and `auto/endianness` only when that variable is set.

## Paths

| | |
|---|---|
| program | `/usr/bin/nginx` (on every shell's `PATH`) |
| configuration | `/etc/nginx/nginx.conf`, with `mime.types`, `fastcgi_params`, `fastcgi.conf`, `scgi_params`, `uwsgi_params`, `koi-utf`, `koi-win`, `win-utf` |
| your sites | `/etc/nginx/conf.d/*.conf` (create the folder), included inside `http` |
| welcome page | `/usr/share/nginx/html` (`index.html`, `50x.html`) |
| logs | `/var/log/nginx/access.log`, `/var/log/nginx/error.log` |
| temporary files | `/var/lib/nginx/{body,proxy,fastcgi,uwsgi,scgi}` |
| pid | `/run/nginx.pid` |
| manual | `man nginx` |
| licences | `/usr/share/licenses/nginx` (nginx, PCRE2, OpenSSL, zlib, and `COMPONENTS`) |

A file package may only hold files under `usr/`, and Bramble rebuilds `/usr` and `/etc` in memory at every
start, so a config placed in `/etc` by a package would be lost, and one rewritten by `pkg upgrade` would lose the
user's edits. pkg has no post-install scripts. What it does instead (`src/shell/pkgetc.rs`, called after every
`pkg` command and at every start after the packages are put back):

- a package ships its default configuration under `/usr/etc` (nginx: `/usr/etc/nginx/`);
- each file there that is missing from `/private/etc` is copied there (mode 644). Existing files are never
  touched, so `pkg upgrade` and `pkg install` keep your edits; the new defaults stay readable in `/usr/etc/nginx`
  to compare with;
- `/etc/nginx` is made a link to `/private/etc/nginx` (unless `/etc/nginx` already exists);
- `/private` is on the card (BrambleFS), so `/private/etc/nginx` lasts across restarts and the link is made again
  at each start;
- `pkg remove nginx` takes the link away and keeps `/private/etc/nginx`, like a package manager's "remove" without
  "purge"; delete that folder to forget the configuration. A file you delete from `/etc/nginx` comes back from the
  defaults at the next `pkg` command or start, so empty it instead;
- a package may also list folders in `/usr/lib/tmpfiles.d/NAME.conf` as `d PATH MODE USER GROUP -` lines (only
  under `/var` and `/run`); missing ones are made at install and at every start. nginx lists `/var/log/nginx` and
  `/var/lib/nginx`.

The workers run as the system account `_www` (uid and gid 70, home `/var/empty`, no login), added to
`/etc/passwd` and `/etc/group` by `src/sysusers.rs` unless an account already uses that name or number. nginx
starts as root, binds its ports, opens its logs and creates its temporary folders (owned by `_www`), then the
workers call `setgid`, `initgroups` and `setuid`. `ps` still shows the workers as root (see below).

Keep your own pages out of `/usr/share/nginx/html`: `/usr` belongs to packages and is rebuilt at every start.
Use a folder on the card, such as `/Library/WebServer/Documents`, readable by `_www`:

```
sudo mkdir -p /etc/nginx/conf.d /Library/WebServer/Documents
sudo nano /etc/nginx/conf.d/site.conf     # server { listen 8080; root /Library/WebServer/Documents; }
sudo nginx -t && sudo nginx -s reload
```

On the virt board there is no card, so everything (the configuration, the logs, `enable`) lasts only until the
restart.

## launchd

`/System/Library/LaunchDaemons/com.bramble.nginx.plist` runs `/usr/bin/nginx -g "daemon off;"` with `Disabled`
true, `RunAtLoad` true, `KeepAlive` `{SuccessfulExit false}` (restarted if it fails, not after a clean stop),
`ThrottleInterval` 10 and `ExitTimeOut` 10. The plist is part of the system; it does nothing until the package is
installed and the daemon enabled.

| | |
|---|---|
| start now and at every boot | `sudo launchctl enable system/com.bramble.nginx`, then `sudo launchctl kickstart system/com.bramble.nginx` |
| status | `sudo launchctl print system/com.bramble.nginx` |
| check the configuration | `sudo nginx -t` |
| reload it | `sudo nginx -s reload` |
| reopen the logs | `sudo nginx -s reopen` (or `kill -USR1 $(cat /run/nginx.pid)` from zsh) |
| stop now | `sudo launchctl bootout system/com.bramble.nginx` (SIGTERM to nginx's process group) |
| not at boot any more | `sudo launchctl disable system/com.bramble.nginx` |

`enable` and `disable` are kept in root's `Library/Preferences/com.bramble.launchd/disabled.plist`, so on a card
they last across restarts. launchd skips disabled daemons when it reads its folders at boot, so `enable` alone
does not load one; `kickstart` now does (`system/launchd/src/enabled.rs`): a system daemon that was disabled at
boot and has been enabled since is loaded from its folder, then started. `launchctl bootstrap system
/System/Library/LaunchDaemons/com.bramble.nginx.plist` after `enable` works too. nginx's own messages go to
`/var/log/nginx/error.log`; launchd's lines about the job go to `/var/log/system.log`.

`sudo nginx` from a shell also works: nginx puts itself in the background and keeps running after the command
ends. launchd is the supported way, since it restarts nginx after a failure and stops it at shutdown.

There is no "Web Server" switch in System Settings: Remote Login's pane has one for sshd, but nginx is a package
that may not be installed, and the pane would need to know about it. The launchctl lines above do the same.

## Default configuration

`/etc/nginx/nginx.conf` as installed: `user _www`, `worker_processes auto` (one worker per core: 4 on the Pi 3B,
Pi 4, Pi 5 and the virt board), `events { use poll; worker_connections 512; }`, `sendfile on` with
`tcp_nopush on`, `keepalive_timeout 65`, gzip on for text types over 256 bytes with `Vary`, the access log in the
combined format, `include /etc/nginx/conf.d/*.conf`, and one server on port 80 (IPv4 and IPv6) serving
`/usr/share/nginx/html`, with `stub_status` at `/nginx_status` for 127.0.0.1 and ::1 only.

## Kernel gaps and workarounds

| gap | how it is handled |
|---|---|
| the TCP stack held at most 16 connections in all (`SLOTS` in `src/net/tcp.rs`), and a listener's backlog was clamped to it | raised to 1024 (the table still grows only as used); 220 keep-alive connections at once now work. When the table is full, a new connection takes the slot of the oldest closed connection waiting out `TIME_WAIT` |
| `close()` of a TCP socket whose peer had not closed yet sent a reset and threw away data still queued to send, so a response nginx had handed to the kernel lost its last few tens of KiB when nginx closed first (`Connection: close`, HTTP/1.0, a graceful worker exit) | `release` in `src/net/tcp.rs` now closes gracefully (FIN after the queued data; the kernel keeps the connection until it is done) unless unread data is waiting, as Linux does |
| `recv(..., MSG_PEEK)` on a TCP socket consumed the data; nginx peeks at the first byte of every connection on an `ssl` listener, so OpenSSL then saw a broken ClientHello (`wrong version number`) and every HTTPS handshake failed | `Table::peek` in `src/net/tcp.rs`, `Tcp::try_peek` in `src/net/mod.rs`, and a one-line choice in `recv_bytes` (`src/shell/sock.rs`) |
| `mkdir -p` stopped at a link to a folder (`mkdir: cannot create directory '/etc/nginx/conf.d': File exists`) | the shell's `mkdir -p` follows a link that leads to a folder |
| no unprivileged account to run workers as | `_www` (uid 70), `src/sysusers.rs` with a two-line hook in `ramfs::write_accounts` |
| no place for a package's config that survives upgrades and restarts | `src/shell/pkgetc.rs` (above), hooked after `pkg` commands and at start |
| `ioctl(FIOASYNC)` on a socket gives `ENOTTY` and `fcntl(F_SETOWN)` gives `EINVAL`; upstream nginx treats both as fatal when it starts a worker | `bramble.patch` lets those two errors through in `ngx_spawn_process` (`SIGIO` on the master's channel is not needed); listed for the webkern work in `browser-needs.md` |
| `EPOLLET` acts as level-triggered on today's kernel (fixed in the webkern work, not merged) | the default config says `use poll;`; try `use epoll;` once that lands |
| `ps` and `/proc/PID/status` show the uid a process started with, so the workers show as root | cosmetic; a root-only file gives 403, which shows they run as `_www` |
| configure cannot run its test programs on the Mac | `auto/cross` and the answers file (above) |

Checked and fine as they are: `sendfile` (from files in memory; from the card it is not tested), `TCP_NODELAY`, `TCP_NOPUSH`/
`TCP_CORK` and `SO_REUSEADDR` (accepted), `setrlimit(RLIMIT_NOFILE)` (1024 soft, 65536 hard; nginx logs
`getrlimit(RLIMIT_NOFILE): 1024:65536`), binding port 80 as root, `setuid` from root to an account that only
exists in `/etc/passwd`, shared anonymous memory across `fork` for nginx's counters and zones, `socketpair`
channels and `SCM_RIGHTS`.

## Tests

`make test-nginx BOARD=virt` builds the package, makes a signed local mirror with it and boots the virt test
kernel with QEMU user networking forwarding host ports to guest ports 80, 443, 8080 and 8022. It runs the whole
session in an interactive zsh on the console (the test kernel stops 90 s after the shell prompt goes idle), and:

- checks the package on the host: exactly the expected 19 files, licences for nginx, PCRE2, OpenSSL and zlib, none
  GPL, and the `Servers` line in `sdk/package-info.txt`;
- installs nginx with `pkg install` from the mirror, and checks `pkg info` (licence line), `/Packages/nginx.list`,
  the `/etc/nginx` link, the log and temporary folders, `_www`, `nginx -V` and `nginx -t`;
- checks the daemon is disabled and not loaded, then `launchctl enable` and `kickstart` start nginx; the welcome
  page comes back to the host on port 80 and four workers run;
- puts in an edited `nginx.conf` (with a `stream` block) and a `conf.d` site, reloads, starts a second nginx as a
  backend on 127.0.0.1:8081, and from the host checks: a 12 MiB random file byte for byte; gzip (with `Vary`, and
  plain without `Accept-Encoding`); HTTPS verified against the test certificate; HTTP/2 over ALPN `h2` (a raw
  HTTP/2 exchange); the reverse proxy (path, `Host` and `X-Forwarded-For` as the backend saw them); the stream
  proxy; `auth_basic` (401, 401, 200); `stub_status`; and a root-only file giving 403;
- opens 220 keep-alive connections at once to the `conf.d` site (its `keepalive_timeout` is 600 s, so the slow
  pi3 run does not lose the first ones while it opens the rest), has each answer a second request, and reads
  `stub_status`;
- measures requests per second (below). QEMU's user network sometimes resets a connect that arrives while others
  are being set up; the test retries those and counts them. A kept connection that breaks in the middle of the
  run is counted as dropped and printed; more than two fail the test (one was seen in about ten runs, cause not
  found);
- runs `nginx -s reload` with a changed header while a slow 12 MiB download, a stream of new requests and 40 idle
  keep-alive connections are open: the download finishes intact, every request is answered, the idle connections
  are closed cleanly, the master stays and the workers are new;
- moves `access.log` and sends `USR1`: the next request goes to a new `access.log`;
- kills a worker with `kill -9`: the master logs it and starts another;
- publishes `nginx 1.30.9.1` (the same build with a changed default `keepalive_timeout`) and runs `pkg upgrade`:
  `/usr/etc/nginx/nginx.conf` changes, `/etc/nginx/nginx.conf` keeps the edit, nginx keeps serving;
- checks the error log has no `[emerg]` or `[crit]` lines, stops nginx with `launchctl bootout` (master and
  workers gone, pid file removed, port 80 closed) and records `launchctl disable`;
- `pkg remove nginx` takes `/usr/bin/nginx` and the link away and keeps `/private/etc/nginx`; installing again
  finds the edited configuration.

`make test-nginx BOARD=pi3` runs the same on QEMU's raspi3b with a USB network adapter (CDC Ethernet). QEMU's
emulated USB there moves about 18 KiB/s, so the large file and the slow download during the reload are 256 KiB
instead of 12 MiB, and the whole run takes about 11 minutes. The 64-frame transmit queue of the USB network
driver overflows on that link (about 1100 of 31000 frames dropped in a run, shown by `/proc/net/dev` at the end),
so now and then a new connection gets no answer within 30 s and TCP's backed-off retransmission is too late; the
test retries those, prints each one as a note, and on pi3 lets up to three requests during the reload be lost
that way. Every check passes on pi3 otherwise. Whether a real Pi 3B's Ethernet, which also sits on USB, drops
frames under the same load is not known.

Measured on QEMU virt (4 cores of an emulated Cortex-A72 on an Apple silicon Mac, from the host through QEMU user
networking, which is most of the cost; other QEMU runs were sharing the Mac, so the spread between runs is wide):

| | last full run | range in earlier runs |
|---|---|---|
| welcome page (1.8 KB), 8 keep-alive clients | 942 requests/s | 706 to 1084 |
| welcome page, a new connection per request | 344 requests/s | 308 to 440 |
| 12 MiB file, one connection (sendfile) | 18.9 MiB/s | 9 to 35 |

The client is a Python script on the host, so these say more about QEMU's user network than about nginx. On the
pi3 board the same run gives 5 requests/s kept alive, 8 with a new connection each, and 18 KiB/s for a file: the
emulated USB link, not nginx. Real numbers need the hardware steps below.

## Hardware test steps (Pi 3B, Pi 4, Pi 5)

Untested on hardware. With a card and Ethernet or Wi-Fi up:

1. `sudo pkg install nginx`, then `sudo launchctl enable system/com.bramble.nginx` and
   `sudo launchctl kickstart -p system/com.bramble.nginx`; expect `service spawned with pid: N`.
2. From another computer, `curl -i http://PI/`: 200 and the Bramble welcome page. `curl --compressed -I http://PI/`
   shows `Content-Encoding: gzip`.
3. `sudo nano /etc/nginx/nginx.conf`, change `keepalive_timeout`, then `sudo nginx -t && sudo nginx -s reload`.
4. Restart the Pi (`sudo reboot`). Without logging in, `curl http://PI/` from the other computer answers, and
   `/etc/nginx/nginx.conf` still has the change.
5. For HTTPS, make a key and certificate (`openssl req -x509 -newkey rsa:2048 -nodes -keyout
   /private/etc/nginx/key.pem -out /private/etc/nginx/cert.pem -days 30 -subj /CN=PI`), add a
   `listen 443 ssl; http2 on;` server in `/etc/nginx/conf.d/tls.conf`, reload, and
   `curl -k --http2 -I https://PI/` shows `HTTP/2 200`.
6. `ab -n 2000 -c 50 http://PI/` or `wrk -c 200 -d 10 http://PI/` from the other computer; note the requests per
   second and check `/var/log/nginx/error.log` has no `[alert]` lines.
7. `sudo launchctl bootout system/com.bramble.nginx`: port 80 closes, `ps -ef` shows no nginx.
8. `sudo pkg upgrade` after a newer nginx is published: `/etc/nginx/nginx.conf` keeps the change.

## Not tested

- Real hardware (any Pi), Wi-Fi and wired Ethernet under load, and the BrambleFS card path: `/private/etc/nginx`
  surviving a restart and the daemon starting at boot after `enable` are reasoned from the card layout
  (`/private` and `/root` are on the card), not run.
- `use epoll;` beyond a short run with four idle keep-alive connections.
- FastCGI, uwsgi, SCGI, gRPC and memcached upstreams (built, not exercised), `gzip_static`, `auth_request`,
  `realip` and SSL in the stream module.
- nginx's binary upgrade on the fly (`USR2`/`WINCH`/`QUIT`), which also needs `execve` of the new binary from the
  master.
- Large uploads to `client_body_temp_path`, and caches (`proxy_cache_path` with its cache manager and loader
  processes).
- The master dying with `kill -9`: launchd starts a new master after 10 s, but the old workers still hold port 80
  (nginx's own behaviour on any system), so the new one fails until they are stopped.
