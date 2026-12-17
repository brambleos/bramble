#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define FIREFOX "/usr/compat/debian/usr/lib/firefox-esr/firefox-esr"

static const char *prefs[] = {
    "browser.shell.checkDefaultBrowser", "false",
    "browser.startup.homepage_override.mstone", "\"ignore\"",
    "browser.aboutwelcome.enabled", "false",
    "browser.newtabpage.enabled", "false",
    "browser.sessionstore.resume_from_crash", "false",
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

static int made(const char *path) {
    return mkdir(path, 0700) == 0 || errno == EEXIST;
}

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

int main(int argc, char **argv) {
    const char *home = getenv("HOME");
    if (!home || !*home)
        home = "/tmp";
    char dir[4096], path[4096];
    snprintf(dir, sizeof dir, "%s/.mozilla", home);
    made(dir);
    snprintf(dir, sizeof dir, "%s/.mozilla/firefox", home);
    made(dir);
    snprintf(dir, sizeof dir, "%s/.mozilla/firefox/bramble", home);
    if (!made(dir)) {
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
    execv(FIREFOX, args);
    fprintf(stderr, "firefox: cannot start %s: %s; install debian-firefox\n", FIREFOX, strerror(errno));
    return 127;
}
