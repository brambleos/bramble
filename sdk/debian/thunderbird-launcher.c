#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* The Launchpad's Thunderbird: makes the profile folder, sets what a GTK 3
   program from the Debian tree needs, and becomes thunderbird-bin. No child
   and no wait, so it costs one exec. The preferences are defaults in the
   package (thunderbird-prefs.js), so the user's own changes stay. */

#define TREE "/usr/compat/debian/usr"
#define HOME_OF_IT TREE "/lib/thunderbird"
#define PROGRAM HOME_OF_IT "/thunderbird-bin"

int main(int argc, char **argv) {
    const char *home = getenv("HOME");
    if (!home || !*home)
        home = "/tmp";
    char dir[4096], text[8192];
    /* Mail and passwords live here: for this user only. */
    snprintf(dir, sizeof dir, "%s/.thunderbird", home);
    if (mkdir(dir, 0700) != 0 && errno != EEXIST) {
        fprintf(stderr, "thunderbird: cannot make %s: %s\n", dir, strerror(errno));
        return 1;
    }
    snprintf(dir, sizeof dir, "%s/.thunderbird/bramble", home);
    if (mkdir(dir, 0700) != 0 && errno != EEXIST) {
        fprintf(stderr, "thunderbird: cannot make %s: %s\n", dir, strerror(errno));
        return 1;
    }
    setenv("MOZ_ENABLE_WAYLAND", "1", 1);
    setenv("GDK_BACKEND", "wayland", 1);
    setenv("NO_AT_BRIDGE", "1", 1);
    setenv("GSETTINGS_BACKEND", "memory", 1);
    setenv("MOZ_CRASHREPORTER_DISABLE", "1", 1);
    setenv("MOZ_APP_LAUNCHER", "thunderbird", 1);
    setenv("DICPATH", TREE "/share/hunspell", 1);
    /* The libraries Firefox has too are in the program's own folder, so that
       the two packages share no file (debroot.py apart). */
    setenv("LD_LIBRARY_PATH", HOME_OF_IT, 1);
    /* The desktop's XDG_DATA_DIRS points at the Bramble system; GTK's icons,
       schemas and MIME database are in the Debian tree. The first folder
       says that web links open in the Launchpad's Firefox. */
    const char *dirs = getenv("XDG_DATA_DIRS");
    snprintf(text, sizeof text, "%s%s%s", TREE "/share/thunderbird/xdg:" TREE "/share", dirs && *dirs ? ":" : "", dirs && *dirs ? dirs : "");
    setenv("XDG_DATA_DIRS", text, 1);
    if (!getenv("XDG_RUNTIME_DIR") || !getenv("WAYLAND_DISPLAY"))
        fprintf(stderr, "thunderbird: XDG_RUNTIME_DIR or WAYLAND_DISPLAY is not set; log in on the desktop first\n");
    char **args = calloc(argc + 4, sizeof *args);
    if (!args)
        return 1;
    int n = 0;
    args[n++] = PROGRAM;
    args[n++] = "--profile";
    args[n++] = dir;
    for (int i = 1; i < argc; i++)
        args[n++] = argv[i];
    execv(PROGRAM, args);
    fprintf(stderr, "thunderbird: cannot start %s: %s; install debian-thunderbird\n", PROGRAM, strerror(errno));
    return 127;
}
