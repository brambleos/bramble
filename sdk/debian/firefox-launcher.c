#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#define FIREFOX "/usr/compat/debian/usr/lib/firefox-esr/firefox-esr"
#define PIXBUF_QUERY "/usr/compat/debian/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/gdk-pixbuf-query-loaders"
#define MIME_DB "/usr/compat/debian/usr/bin/update-mime-database"
/* The Debian tree's datadir and libdir, in the guest. The desktop's own
   XDG_DATA_DIRS points at the Bramble system, not this tree, so Firefox
   would look for its pixbuf loaders and mime database in the wrong place.
   The libdir is in the list because gdk-pixbuf-query-loaders resolves
   <XDG_DATA_DIR>/gdk-pixbuf-2.0/2.10.0/loaders, which is where the Debian
   package puts the loader modules (under the libdir, not the datadir). */
#define DEBIAN_SHARE "/usr/compat/debian/usr/share:/usr/compat/debian/usr/local/share:/usr/compat/debian/usr/lib/x86_64-linux-gnu"

static const char *prefs[] = {
    "browser.shell.checkDefaultBrowser", "false",
    "browser.startup.homepage_override.mstone", "\"ignore\"",
    "browser.aboutwelcome.enabled", "false",
    "browser.newtabpage.enabled", "false",
    // Restore the previous session on launch: with this, a hard kill (kill -9)
    // followed by a relaunch brings the old tab back, which is how the
    // session-persistence step proves the session actually survives.
    "browser.sessionstore.resume_from_crash", "true",
    "toolkit.telemetry.enabled", "false",
    "toolkit.telemetry.reportingpolicy.firstRun", "false",
    "datareporting.policy.dataSubmissionEnabled", "false",
    "datareporting.healthreport.uploadEnabled", "false",
    "app.update.enabled", "false",
    "app.normandy.enabled", "false",
    "extensions.update.enabled", "false",
    "extensions.getAddons.cache.enabled", "false",
    "extensions.systemAddon.update.enabled", "false",
    "extensions.webextensions.remote", "false",
    "browser.search.update", "false",
    "browser.region.update.enabled", "false",
    "browser.region.network.url", "\"\"",
    "browser.safebrowsing.update.enabled", "false",
    "browser.safebrowsing.malware.enabled", "false",
    "browser.safebrowsing.phishing.enabled", "false",
    "browser.safebrowsing.downloads.enabled", "false",
    "network.captive-portal-service.enabled", "false",
    "network.connectivity-service.enabled", "false",
    "network.http.http3.enable", "false",
    "network.predictor.enabled", "false",
    "dom.ipc.forkserver.enable", "false",
    "dom.ipc.processCount", "1",
    "dom.ipc.processPrelaunch.enabled", "false",
    "fission.autostart", "false",
    "gfx.webrender.software", "true",
    "layers.acceleration.disabled", "true",
    "media.hardware-video-decoding.enabled", "false",
    // The autoplay default is left at its stock value (0): a page may only
    // play sound after a user gesture, which is exactly what the click test
    // supplies. (We no longer force it open.)
    // With it a Web Audio page never gets its stream; the content sandbox is off as well.
    "media.cubeb.sandbox", "false",
    "browser.cache.disk.enable", "false",
    "browser.cache.memory.enable", "true",
    "browser.cache.memory.capacity", "65536",
    "browser.sessionstore.interval", "600000",
    "toolkit.cosmeticAnimations.enabled", "false",
    "general.smoothScroll", "false",
    "security.remote_settings.intermediates.enabled", "false",
    "security.remote_settings.crlite_filters.enabled", "false",
    "browser.translations.enable", "false",
    "browser.ml.enable", "false",
    "browser.ml.chat.enabled", "false",
    "messaging-system.rsexperimentloader.enabled", "false",
    "app.shield.optoutstudies.enabled", "false",
    "browser.urlbar.quicksuggest.enabled", "false",
    "extensions.pocket.enabled", "false",
    "toolkit.telemetry.unified", "false",
    "toolkit.telemetry.archive.enabled", "false",
    "toolkit.telemetry.shutdownPingSender.enabled", "false",
    "toolkit.telemetry.newProfilePing.enabled", "false",
    "toolkit.telemetry.firstShutdownPing.enabled", "false",
    "toolkit.telemetry.updatePing.enabled", "false",
    "toolkit.telemetry.bhrPing.enabled", "false",
    "browser.crashReports.unsubmittedCheck.autoSubmit2", "false",
    "browser.tabs.crashReporting.sendReport", "false",
    "browser.discovery.enabled", "false",
    "browser.tabs.remote.separatePrivilegedContentProcess", "false",
    "network.process.enabled", "false",
    "network.prefetch-next", "false",
    "network.dns.disablePrefetch", "true",
    "network.http.speculative-parallel-limit", "0",
    "browser.places.speculativeConnect.enabled", "false",
    "browser.urlbar.speculativeConnect.enabled", "false",
    "dom.push.enabled", "false",
    "dom.push.connection.enabled", "false",
    "accessibility.force_disabled", "1",
    0,
};

static int write_prefs(const char *path) {
    char tmp[4200];
    snprintf(tmp, sizeof tmp, "%s.new", path);
    FILE *f = fopen(tmp, "w");
    if (!f)
        return 0;
    for (int i = 0; prefs[i]; i += 2)
        fprintf(f, "user_pref(\"%s\", %s);\n", prefs[i], prefs[i + 1]);
    if (fclose(f) != 0)
        return 0;
    return rename(tmp, path) == 0;
}

/* mkdir -p in plain syscalls, private to the user (the profile holds cookies
   and saved logins). The bramble console shell restricts its own
   mkdir builtin ("permission denied"), so nothing here goes through a shell. */
static int mkdir_p(const char *path) {
    char tmp[4096];
    snprintf(tmp, sizeof tmp, "%s", path);
    for (char *p = tmp + 1; *p; p++)
        if (*p == '/') {
            *p = 0;
            if (mkdir(tmp, 0700) != 0 && errno != EEXIST)
                return 0;
            *p = '/';
        }
    return mkdir(tmp, 0700) == 0 || errno == EEXIST;
}

/* Copy a regular file with open/read/write (the shell's cp is as restricted
   as its mkdir).  Returns 1 on success. */
static int copy_file(const char *src, const char *dst) {
    int in = open(src, O_RDONLY);
    if (in < 0)
        return 0;
    int out = open(dst, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (out < 0) {
        close(in);
        return 0;
    }
    char buf[65536];
    long n;
    while ((n = read(in, buf, sizeof buf)) > 0)
        if (write(out, buf, n) != n) {
            close(in);
            close(out);
            return 0;
        }
    close(in);
    close(out);
    return 1;
}

/* Run an external tool, sending its stdout to a file ("/dev/null" for
   discard) and stderr to /dev/null, and wait for it.  arg may be NULL.
   Returns 1 when the tool ran and exited with 0. */
static int run_to_file(const char *tool, const char *arg, const char *outfile) {
    int out = open(outfile, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (out < 0)
        return 0;
    int dn = open("/dev/null", O_WRONLY);
    pid_t pid = fork();
    if (pid == 0) {
        dup2(out, 1);
        if (dn >= 0)
            dup2(dn, 2);
        close(out);
        if (dn >= 0)
            close(dn);
        char *a1 = arg ? strdup(arg) : 0;
        char *argv[] = { (char *)tool, a1, 0 };
        execv(tool, argv);
        _exit(127);
    }
    close(out);
    if (dn >= 0)
        close(dn);
    int st;
    if (pid < 0 || waitpid(pid, &st, 0) != pid)
        return 0;
    return WIFEXITED(st) && WEXITSTATUS(st) == 0;
}

/* The Debian package ships the loader .so files and the mime .xml but not
   the two compiled caches GTK builds at install time.  Without the gdk-pixbuf
   loader cache (PNG, SVG, ...) GTK cannot decode a single icon and aborts the
   process before a window opens.  Build both into the user's writable XDG
   locations, once, without any shell (see run_to_file). */
static void gen_caches(const char *home) {
    char lc[4096];
    snprintf(lc, sizeof lc, "%s/.cache/bramble-gtk/loaders.cache", home);
    struct stat st;
    if (stat(lc, &st) == 0 && st.st_size > 0)
        return;
    char dir[4096];
    snprintf(dir, sizeof dir, "%s/.cache/bramble-gtk", home);
    mkdir_p(dir);
    /* Written beside and renamed into place, so a run that was cut short
       never leaves a partial cache that the size check above would trust. */
    char tmp[4200];
    snprintf(tmp, sizeof tmp, "%s.new", lc);
    if (run_to_file(PIXBUF_QUERY, 0, tmp) && stat(tmp, &st) == 0 && st.st_size > 0)
        rename(tmp, lc);
    else
        unlink(tmp);
    char mp[4096], pkgdir[4096], pkgfile[4096];
    snprintf(mp, sizeof mp, "%s/.local/share/mime", home);
    snprintf(pkgdir, sizeof pkgdir, "%s/packages", mp);
    mkdir_p(pkgdir);
    snprintf(pkgfile, sizeof pkgfile, "%s/freedesktop.org.xml", pkgdir);
    copy_file("/usr/compat/debian/usr/share/mime/packages/freedesktop.org.xml", pkgfile);
    run_to_file(MIME_DB, mp, "/dev/null");
}

int main(int argc, char **argv) {
    const char *home = getenv("HOME");
    if (!home || !*home)
        home = "/tmp";
    char dir[4096], path[4096];
    // Build the whole profile tree recursively so a per-instance HOME that does
    // not exist yet (used by the multi-window memory test) works, not just one
    // whose parent already does.
    mkdir_p(home);
    snprintf(dir, sizeof dir, "%s/.mozilla", home);
    mkdir_p(dir);
    snprintf(dir, sizeof dir, "%s/.mozilla/firefox", home);
    mkdir_p(dir);
    snprintf(dir, sizeof dir, "%s/.mozilla/firefox/bramble", home);
    mkdir_p(dir);
    if (access(dir, 0) != 0) {
        fprintf(stderr, "firefox: cannot make the profile folder %s: %s\n", dir, strerror(errno));
        return 1;
    }
    snprintf(path, sizeof path, "%s/user.js", dir);
    if (!write_prefs(path))
        fprintf(stderr, "firefox: cannot write %s: %s\n", path, strerror(errno));
    setenv("MOZ_ENABLE_WAYLAND", "1", 1);
    setenv("GDK_BACKEND", "wayland", 1);
    setenv("NO_AT_BRIDGE", "1", 1);
    setenv("GSETTINGS_BACKEND", "memory", 1);
    setenv("MOZ_CRASHREPORTER_DISABLE", "1", 1);
    if (!getenv("XDG_RUNTIME_DIR") || !getenv("WAYLAND_DISPLAY"))
        fprintf(stderr, "firefox: XDG_RUNTIME_DIR or WAYLAND_DISPLAY is not set; log in on the desktop first\n");
    /* Point GTK at the Debian tree's datadir (the desktop's XDG_DATA_DIRS
       points at the Bramble system) and generate the missing caches. */
    char xdg[8192];
    const char *dirs = getenv("XDG_DATA_DIRS");
    if (dirs && *dirs)
        snprintf(xdg, sizeof xdg, "%s:%s", DEBIAN_SHARE, dirs);
    else
        snprintf(xdg, sizeof xdg, "%s", DEBIAN_SHARE);
    setenv("XDG_DATA_DIRS", xdg, 1);
    snprintf(xdg, sizeof xdg, "%s/.local/share", home);
    setenv("XDG_DATA_HOME", xdg, 1);
    snprintf(xdg, sizeof xdg, "%s/.cache", home);
    setenv("XDG_CACHE_HOME", xdg, 1);
    snprintf(xdg, sizeof xdg, "%s/.cache/bramble-gtk/loaders.cache", home);
    setenv("GDK_PIXBUF_MODULE_FILE", xdg, 1);
    gen_caches(home);
    char **args = calloc(argc + 4, sizeof *args);
    if (!args)
        return 1;
    int n = 0;
    args[n++] = "firefox-esr";
    args[n++] = "--profile";
    args[n++] = dir;
    for (int i = 1; i < argc; i++)
        args[n++] = argv[i];
    args[n] = 0;
    /* Exec directly: the launcher becomes the browser. The Dock and launchd
       follow the process they started, so a launcher that forked and left at
       once would look like a program that ended. This one stays the browser.
       (For a keyboard-free rig the app is started from a second login or via
       launchctl, not as the console's foreground job.) */
    execv(FIREFOX, args);
    fprintf(stderr, "firefox: cannot start %s: %s; install debian-firefox\n", FIREFOX, strerror(errno));
    return 127;
}
