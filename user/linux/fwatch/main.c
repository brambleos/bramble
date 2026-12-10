#define _GNU_SOURCE
#include <errno.h>
#include <limits.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <time.h>
#include <unistd.h>

static const struct {
    unsigned mask;
    const char *name;
} NAMES[] = {
    {IN_ACCESS, "ACCESS"}, {IN_MODIFY, "MODIFY"}, {IN_ATTRIB, "ATTRIB"}, {IN_CLOSE_WRITE, "CLOSE_WRITE"},
    {IN_CLOSE_NOWRITE, "CLOSE_NOWRITE"}, {IN_OPEN, "OPEN"}, {IN_MOVED_FROM, "MOVED_FROM"}, {IN_MOVED_TO, "MOVED_TO"},
    {IN_CREATE, "CREATE"}, {IN_DELETE, "DELETE"}, {IN_DELETE_SELF, "DELETE_SELF"}, {IN_MOVE_SELF, "MOVE_SELF"},
    {IN_UNMOUNT, "UNMOUNT"}, {IN_Q_OVERFLOW, "Q_OVERFLOW"}, {IN_IGNORED, "IGNORED"}, {IN_ISDIR, "ISDIR"},
};

static unsigned parse_events(char *list) {
    unsigned mask = 0;
    for (char *word = strtok(list, ","); word; word = strtok(NULL, ",")) {
        unsigned found = 0;
        for (size_t i = 0; i < sizeof NAMES / sizeof *NAMES; i++)
            if (strcasecmp(word, NAMES[i].name) == 0) found = NAMES[i].mask;
        if (strcasecmp(word, "close") == 0) found = IN_CLOSE;
        if (strcasecmp(word, "move") == 0) found = IN_MOVE;
        if (strcasecmp(word, "all") == 0) found = IN_ALL_EVENTS;
        if (!found) {
            fprintf(stderr, "fwatch: unknown event %s\n", word);
            exit(1);
        }
        mask |= found;
    }
    return mask;
}

static void describe(unsigned mask, char *out, size_t len) {
    out[0] = 0;
    for (size_t i = 0; i < sizeof NAMES / sizeof *NAMES; i++) {
        if (!(mask & NAMES[i].mask)) continue;
        if (out[0]) strncat(out, ",", len - strlen(out) - 1);
        strncat(out, NAMES[i].name, len - strlen(out) - 1);
    }
}

static long ms_now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

int main(int argc, char **argv) {
    int monitor = 0, cookies = 0, quiet = 0, opt;
    long timeout = -1, count = -1;
    unsigned mask = IN_ALL_EVENTS;
    while ((opt = getopt(argc, argv, "mkqt:c:e:")) != -1) {
        switch (opt) {
        case 'm': monitor = 1; break;
        case 'k': cookies = 1; break;
        case 'q': quiet = 1; break;
        case 't': timeout = atol(optarg); break;
        case 'c': count = atol(optarg); break;
        case 'e': mask = parse_events(optarg); break;
        default:
            fprintf(stderr, "usage: fwatch [-m] [-k] [-q] [-t seconds] [-c count] [-e event,...] path...\n");
            return 1;
        }
    }
    if (optind >= argc) {
        fprintf(stderr, "usage: fwatch [-m] [-k] [-q] [-t seconds] [-c count] [-e event,...] path...\n");
        return 1;
    }
    int fd = inotify_init1(IN_CLOEXEC);
    if (fd < 0) {
        fprintf(stderr, "fwatch: inotify_init1: %s\n", strerror(errno));
        return 1;
    }
    int paths = argc - optind;
    int *wds = calloc(paths, sizeof *wds);
    for (int i = 0; i < paths; i++) {
        wds[i] = inotify_add_watch(fd, argv[optind + i], mask);
        if (wds[i] < 0) {
            fprintf(stderr, "fwatch: %s: %s\n", argv[optind + i], strerror(errno));
            return 1;
        }
    }
    if (!quiet) fprintf(stderr, "Watches established.\n");
    static char buf[64 * 1024] __attribute__((aligned(__alignof__(struct inotify_event))));
    long seen = 0, last = ms_now();
    int live = paths;
    for (;;) {
        int wait = -1;
        if (timeout >= 0) {
            long left = timeout * 1000 - (ms_now() - last);
            if (left <= 0) return 2;
            wait = left > INT_MAX ? INT_MAX : (int)left;
        }
        struct pollfd p = {.fd = fd, .events = POLLIN};
        int r = poll(&p, 1, wait);
        if (r < 0 && errno == EINTR) continue;
        if (r < 0) {
            fprintf(stderr, "fwatch: poll: %s\n", strerror(errno));
            return 1;
        }
        if (r == 0) return 2;
        ssize_t n = read(fd, buf, sizeof buf);
        if (n < 0 && (errno == EINTR || errno == EAGAIN)) continue;
        if (n <= 0) {
            fprintf(stderr, "fwatch: read: %s\n", n < 0 ? strerror(errno) : "end of file");
            return 1;
        }
        last = ms_now();
        for (char *at = buf; at < buf + n;) {
            struct inotify_event *e = (struct inotify_event *)at;
            const char *where = "?";
            for (int i = 0; i < paths; i++)
                if (wds[i] == e->wd) where = argv[optind + i];
            char what[256];
            describe(e->mask, what, sizeof what);
            if (cookies)
                printf("%s %s %s %u\n", where, what, e->len ? e->name : "", e->cookie);
            else
                printf("%s %s %s\n", where, what, e->len ? e->name : "");
            fflush(stdout);
            at += sizeof *e + e->len;
            seen++;
            if (e->mask & IN_IGNORED) live--;
            if ((!monitor && count < 0) || (count > 0 && seen >= count) || live <= 0) return 0;
        }
    }
}
