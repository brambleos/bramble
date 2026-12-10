# Network shares

Bramble connects to SMB and NFS file servers and mounts their shares under `/Volumes`, the same way macOS does. A mounted share appears wherever volumes are listed: `vfs::Vfs::volumes`, `/proc/mounts`, `df` and `mount`. Eject unmounts it.

The code is in `src/netfs`. It is written from the published specifications ([MS-SMB2], [MS-NLMP], [MS-SRVS], RFC 1813, RFC 1833, RFC 1057, RFC 6762 and RFC 6763), with no outside crates.

## What is supported

- **SMB 2.1, 3.0, 3.0.2 and 3.1.1.** 3.1.1 uses the pre-authentication integrity hash (SHA-512).
- **Logins.**
  - Users sign in with NTLMv2, carried by NTLMSSP inside SPNEGO.
  - Guest and anonymous logins also work. If a server turns a guest down, Bramble tries anonymous.
- **Signing.** HMAC-SHA256 for 2.x and AES-CMAC for 3.x. Bramble signs when the server requires it, and then rejects unsigned replies.
- **Encryption.**
  - AES-128-GCM or AES-128-CCM, for any share or server that requires it.
  - Bramble offers both ciphers and uses the one the server picks.
- **SMB operations.**
  - Open, read, write, list folders, get details, rename, delete, truncate and set times.
  - An echo every 60 s keeps the session alive.
  - Reads and writes go up to 1 MiB per request, using large-MTU credits.
- **Share lists.** `NetShareEnumAll` (level 1) over DCE/RPC on the `srvsvc` pipe of `IPC$`.
- **NFS 3 over TCP.**
  - Uses the portmapper (rpcbind v2) and MOUNT v3.
  - Requests carry AUTH_SYS with the uid and gid of the user who mounted the share. Root squashing is left to the server.
  - Operations: LOOKUP, GETATTR, SETATTR, READ, WRITE (FILE_SYNC), CREATE, REMOVE, RENAME, MKDIR, RMDIR, SYMLINK, READLINK, LINK, READDIRPLUS (READDIR if the server lacks it), FSINFO and FSSTAT.
  - Export lists use MOUNT EXPORT.
  - NFSv4 is not supported.
- **Discovery.**
  - mDNS / DNS-SD browsing for `_smb._tcp`, `_nfs._tcp` and `_device-info._tcp` on 224.0.0.251:5353.
  - `.local` names are resolved by multicast.

## Shell

```
mount_smbfs [-N] [-k] [-o ro,guest,vers=3.0,filemode=600,dirmode=700] //[domain;][user[:password]@]host[:port]/share [/Volumes/name]
mount_nfs [-o ro,resvport,rpcport=N,mountport=N] host[:port]:/export [/Volumes/name]
mount                                   list volumes; with -t smbfs|nfs SOURCE it mounts
umount [-f] /Volumes/name | URL ...     disconnect a share (or, as root, eject a disk)
smbutil view [-N] [-g] //[user@]host[:port]
smbutil statshares -a                   mounted shares: dialect, guest, signing, encryption, online or not
smbutil lookup name.local
showmount -e host[:rpcbind-port]
open smb://[user@]host/share | smb://host | nfs://host/export
keychain [list | forget smb://host [user]]
cat /proc/bramble/network
```

- **Default login.** With no user name, SMB signs in as guest.
- **Passwords.**
  - With a user name and no password, Bramble looks in the keychain.
  - If the keychain has none, it asks (`-N` turns the question off).
  - `mount_smbfs -k` saves a password that works. `open` asks whether to save one.
- **Mount points.**
  - With no mount point, the share's name is used: `/Volumes/<share>`, or the last part of the NFS export.
  - If the name is taken, a number is added (`/Volumes/share 1`).
  - Mounting the same address again for the same user returns the existing mount point.
- **`open smb://host`** with no share lists the disk shares, without hidden `$` shares. `smbutil view` lists them all.
- **Options in URLs.** A URL can carry the same options after `?`, for example `nfs://host/srv/nfs?rpcport=10111`.
- **Who can use a share.**
  - SMB files show as owned by the user who mounted the share, with modes 0600/0700 (change them with `filemode` and `dirmode`). Other users get "Permission denied", as on macOS.
  - NFS shows the server's owners and modes.
- **`/proc/bramble/network`** has one line per server: `name<TAB>host<TAB>address<TAB>port<TAB>services`. For example:

  ```
  Test NAS	testnas.local	192.168.77.10	445	smb:445,nfs:2049
  ```

  The first read browses for about 1.5 s. Later reads, for five minutes, return what has been heard since, and queries keep going out in the background (1 s, 3 s, 9 s … up to 60 s apart). After five minutes with no reads, the socket closes and nothing more is sent.

## Kernel API (`crate::netfs`)

```rust
pub fn connect(url: &str, user: Option<&str>, password: Option<&str>, remember: bool, owner: &Owner) -> Result<String, Error>
pub fn connect_with(url: &Url, opts: &Options, owner: &Owner, remember: bool, w: Wait) -> Result<String, Error>
pub fn shares(url: &str, user: Option<&str>, password: Option<&str>, owner: &Owner) -> Result<Vec<Share>, Error>
pub fn shares_with(url: &Url, owner: &Owner, w: Wait) -> Result<Vec<Share>, Error>
pub fn exports(host: &str, rpc_port: Option<u16>, w: Wait) -> Result<Vec<(String, Vec<String>)>, Error>
pub fn browse() -> Vec<Server>
pub fn network_text(servers: &[Server]) -> String
pub fn mounts() -> Vec<Mounted>
pub fn unmount(point_or_url: &str, uid: u32) -> Result<String, Error>
pub fn parse_url(s: &str) -> Result<Url, Error>
pub fn resolve(host: &str, w: Wait) -> Result<Ip, Error>
pub mod keychain { find, save, forget, list, unlock }
```

- **`connect`** returns the mount point, such as `/Volumes/public`.
  - `owner` is `Owner::of(&account)`. It sets the AUTH_SYS ids, who owns the SMB files, and whose keychain is used.
  - `remember` saves a user password in that keychain after a successful login.
- **Errors.** An `Error` has a `kind` the caller can branch on: `BadUrl`, `NotFound`, `Unreachable`, `NeedPassword`, `Auth`, `NoShare`, `Denied`, `Busy`, `Protocol`, `Interrupted` or `Io`. It also has a plain-English `text`.
  - A file manager should ask for a password on `NeedPassword` or `Auth`, then call `connect` again.
- **Blocking and waits.**
  - The `*_with` forms take a `Wait` (`&mut dyn FnMut(deadline) -> bool`). It is called while the call blocks and returns `true` to cancel.
  - The plain forms block with `netfs::quiet`, which keeps USB, the network stack and the watchdog running.
- **`Share`** has `name`, `kind_name()` ("Disk", "Pipe", "Printer", "Device"), `comment`, `hidden()` (names ending in `$`) and `disk()`.
- **`Server`** has `name`, `host`, `addr`, `port`, `services` (`[("smb", 445), ("nfs", 2049)]`), `model` (from `_device-info`) and `path` (from the NFS TXT record).
- **`Mounted`** has `point`, `url`, `proto`, `user`, `owner`, `online` and `detail` (for example "SMB 3.1.1, signed, encrypted").
- **Volumes.** A mounted share is an ordinary VFS volume with `kind` "smbfs" or "nfs" and `device` set to the URL.
  - `health()` is `Some("Server connection interrupted; reconnecting")` while the server is away.
  - `checked()` gives the URL and session details.
  - `Vfs::eject` disconnects it, after logging off or unmounting on the server.

## Caching and dropped connections

- **Caching.**
  - Details and folder listings are cached for 3 s and free space for 30 s.
  - Reads smaller than the I/O size go through a four-block read-ahead cache, with blocks of 1 MiB (SMB) or the server's `rtmax` (NFS). The cache is dropped when a file's size or mtime changes.
  - Reads of 1 MiB or more, which `cp` uses, go straight to the server, so big files stream.
  - Writes go straight through.
  - SMB keeps up to 8 open handles, closed after 5 s idle.
  - NFS caches file handles by path. On a stale handle it looks them up again, then mounts again.
- **When the connection drops** (a TCP reset or close, a time-out, or a bad signature):
  - The failed call reconnects once straight away.
  - If that fails, the volume goes offline: it logs `server connection interrupted`, `health()` reports it, and calls return an I/O error.
  - `background()` then reconnects without blocking: a TCP connect is started at 1, 2, 4 … 15 s intervals, and the session is set up again when it lands.
  - When it comes back, the log says `reconnected` and the caches are cleared.

## Stored passwords (the keychain)

- **Where they are.** `~/Library/Keychains/network-shares` holds `server, user, password` entries.
- **Encryption.**
  - The file is sealed with AES-128-GCM.
  - The key comes from the user's login password: PBKDF2-HMAC-SHA256, 10,000 rounds, salted with the user name. Then HMAC-SHA256 with a random 16-byte salt per file.
  - A fresh random nonce is used on every write.
  - `accounts::login` unlocks the keychain whenever a password is checked: at the console, at the desktop login, for `sudo` and so on. The derived secret stays in kernel memory until the system restarts.
- **Ownership.**
  - The file is written by the kernel as root:root with mode 0600, so `cat`, apps and other users cannot read it.
  - The folders are created mode 0700, owned by the user.
- **Defences against tricks in the user's folders.**
  - The kernel refuses to use a `Library` or `Keychains` that is a symbolic link.
  - It reads only a regular file with a single link.
  - It writes a new file and renames it into place, so a link the user plants is replaced, not written through.
- **What this does not protect against.**
  - **FAT home folders.** A home folder on FAT cannot hold an owner or mode, so there the file belongs to the user. Only the encryption protects it.
  - **Root and the running kernel.** Root, or anyone who can change the kernel, can read passwords while the user's keychain is unlocked.
  - **Password guessing.** Someone who copies the file can try login passwords offline. Each guess costs 10,000 rounds.
  - **Password changes.** After a login password change, the old file can no longer be opened. Bramble then asks for share passwords again and saves them under the new password; old entries are dropped on the next save.
  - **Logins without a password.** If no password was typed this boot (for example an automatic login), the keychain stays locked. Bramble asks for the share password and cannot save it.
- **Passwords in memory and URLs.**
  - Typed passwords are wiped after use.
  - Passwords written into a URL on the command line (`//user:pass@host/share`) end up in the shell history, as on any Unix.

## Testing

`make test-netfs BOARD=virt` runs `scripts/netfs-test.py`. It needs Docker; set `NETFS_DOCKER_CONTEXT` to pick the context (the default is `colima-bramble`).

- **Servers.** The script builds two small images from `scripts/netfs/`: Samba on Alpine, and `unfs3` with `rpcbind`. It starts three containers, published on 127.0.0.1 only:
  - Samba with default signing on 1445;
  - Samba with mandatory signing on 1446;
  - NFS with rpcbind on 10111, nfsd on 2049 and mountd on 20048.

  The guest reaches them at 10.0.2.2 through QEMU user networking. The containers are removed at the end.
- **What it checks.**
  - **SMB:**
    - share listing;
    - a guest share, a user share, and a 20 MB copy in and out with SHA-256 compared on both sides;
    - rename, mkdir, rmdir and delete, as seen on the server;
    - a wrong password;
    - a signing-required server and an encryption-required share;
    - the keychain;
    - a second local user being refused;
    - the server stopped and started again (offline, then back).
  - **NFS:**
    - the export list and the same 20 MB round trip;
    - root squashed to 65534;
    - a second user writing as uid 1000;
    - the server stopped and started.
  - **mDNS:**
    - A second QEMU run is wired to a fake LAN in Python (`-netdev socket`), so no multicast reaches a real network.
    - The fake LAN answers the guest's queries with name-compressed responses.
    - The test checks `/proc/bramble/network`, a `.local` lookup, and that the guest's queries go to 224.0.0.251 / 01:00:5e:00:00:fb with TTL 255.
  - **Parts.** `NETFS_ONLY=smb|nfs|mdns` runs one part.
- **Host tests.** `tools/netfs-host` builds the protocol files for the Mac. `netfs-host unit` checks the crypto and NTLM against published test vectors, and checks that the kernel's TCP takes an ACK for data sent before a retransmission timeout. `netfs-host smb|seq|nfs …` runs the same clients against the containers without QEMU.
