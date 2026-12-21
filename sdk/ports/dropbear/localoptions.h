#define DSS_PRIV_FILENAME "/root/.dropbear/dropbear_dss_host_key"
#define RSA_PRIV_FILENAME "/root/.dropbear/dropbear_rsa_host_key"
#define ECDSA_PRIV_FILENAME "/root/.dropbear/dropbear_ecdsa_host_key"
#define ED25519_PRIV_FILENAME "/root/.dropbear/dropbear_ed25519_host_key"
#define DROPBEAR_PIDFILE "/root/.dropbear/dropbear.pid"
#define DROPBEAR_REEXEC 0
#define DROPBEAR_SFTPSERVER 1
#define SFTPSERVER_PATH "/usr/libexec/sftp-server"
#define DEFAULT_PATH "/usr/bin:/bin:/Packages:/Applications"
#define DEFAULT_ROOT_PATH "/usr/bin:/bin:/Packages:/Applications"
#define DROPBEAR_PATH_SSH_PROGRAM "/Applications/dbclient.app"

/* Logins that are open but have not finished proving who they are. Dropbear's own
 * defaults are 5 from one address and 30 in all, which is exactly the number of
 * terminals a person keeps open: the sixth is refused, and a refusal during the
 * version exchange looks to ssh like a reset connection. Ten is the least that
 * normal use needs, so one address may have 32 and the machine 64; the parent
 * holds one fd and one address string per one, and the arrays it scans when a
 * connection arrives grow with the total (two arrays of 64 slots, scanned once
 * per accepted connection, never per packet). */
#define MAX_UNAUTH_PER_IP 32
#define MAX_UNAUTH_CLIENTS 64
