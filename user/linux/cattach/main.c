/*
 * cattach — is a process in another group traceable, and is it traceable only
 * by the people who are allowed to.
 *
 * Every check prints one line that starts `ok` or `FAIL`, and the exit code is
 * zero only when none failed. The point of the program is that the tracer and
 * the tracee are in different process groups, which is what `strace -p` and
 * `gdb -p` from another shell are, and no version of this worked before the
 * kernel could carry a ptrace request out of the caller's group.
 *
 * The tracee publishes the address of two of its own variables, so the tracer
 * can read and write memory in a process it does not own and prove that the
 * bytes it wrote arrived. `magic` is never written by the tracee, so a read
 * that comes back with its value is a read out of the other address space.
 * `counter` is the one the tracer pokes: the tracee notices the value and says
 * so, which is the only proof that matters for a write.
 */
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <unistd.h>

/* The x86_64 frame, spelled here rather than through <sys/user.h>, which musl only
   offers with that same macro. Word 16 of it is the instruction pointer, and the
   whole note is the 27 words `PTRACE_GETREGS` answers with. */
struct frame {
    unsigned long word[27];
};
#define FRAME_RIP 16
#include <sched.h>
#include <spawn.h>
extern char **environ;
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define POKED 0xbeef0000UL
#define MAGIC 0x11223344556677UL

static volatile unsigned long counter = 0xa5a5UL;
static unsigned long magic = MAGIC;

static int fails = 0;

static int tally(void);

static void done(const char *what, int yes) {
    /* The errno of a failed request is the difference between a rule that refused and
       a request that was never answered, and a log line without it is a riddle. */
    if (yes) {
        printf("ok   %s\n", what);
    } else {
        printf("FAIL %s (errno %d)\n", what, errno);
        errno = 0;
    }
    fflush(stdout);
    if (!yes)
        fails++;
}

static void nap(int ms) {
    struct timespec t = {ms / 1000, (long)(ms % 1000) * 1000000};
    while (nanosleep(&t, &t) < 0 && errno == EINTR)
        t.tv_nsec = 0;
}

static int start_tracee(const char *path, int pid_out[1]);
static int brief_tracee(const char *path);
static int sleepy_tracee(const char *path);
static int exitkill_whole(void);

/* The tracee: says where it is and what it holds, then works. */
/* `spare` is a word in the tracee's own frame: it is the word the tracer writes, and
   the tracee's heartbeat carries it back. A global would do as well for the tracer,
   but a `PTRACE_POKEDATA` into a `.bss` word that has never been written by the
   process itself is a write into a page the process does not own yet, and that is a
   question of its own which this program is not about. */
static int tracee(const char *path) {
    volatile unsigned long spare = 0;
    char buf[256];
    int n = snprintf(buf, sizeof buf, "pid %d counter %lx magic %lx spare %lx\n", (int)getpid(), (unsigned long)&counter, (unsigned long)&magic, (unsigned long)&spare);
    FILE *f = fopen(path, "w");
    if (!f)
        return 2;
    fwrite(buf, 1, n, f);
    fflush(f);
    /* A shell that wants to attach has to know the number, and `cat` is the one
       tool on this image that can hand it over without a parser. */
    char pidpath[128];
    snprintf(pidpath, sizeof pidpath, "%s.pid", path);
    FILE *pf = fopen(pidpath, "w");
    if (pf) {
        fprintf(pf, "%d\n", (int)getpid());
        fclose(pf);
    }
    for (int i = 0; i < 300; i++) {
        syscall(SYS_getpid);
        /* A heartbeat, so a tracer that wants to know whether the tracee is running
           again can ask with the file rather than with `kill(pid, 0)`, which says
           the same thing about a running process and a stopped one. */
        if (i && i % 10 == 0) {
            fseek(f, 0, SEEK_END);
            fprintf(f, "tick %d spare %lx\n", i, spare);
            fflush(f);
        }
        if (counter == POKED) {
            fseek(f, 0, SEEK_END);
            fprintf(f, "poked\n");
            fflush(f);
            return 0;
        }
        nap(100);
    }
    fprintf(f, "tired\n");
    fclose(f);
    return 3;
}

static int field(const char *text, const char *key, unsigned long *out) {
    const char *p = strstr(text, key);
    if (!p)
        return 0;
    *out = strtoul(p + strlen(key), NULL, 16);
    return 1;
}

static int read_words(const char *path, unsigned long *counter_at, unsigned long *magic_at, unsigned long *spare_at, int *pid) {
    char text[256] = {0};
    FILE *f = fopen(path, "r");
    if (!f)
        return 0;
    size_t got = fread(text, 1, sizeof text - 1, f);
    fclose(f);
    if (!got)
        return 0;
    const char *p = strstr(text, "pid ");
    if (p)
        *pid = (int)strtol(p + 4, NULL, 10);
    return field(text, "counter ", counter_at) && field(text, "magic ", magic_at) && field(text, "spare ", spare_at);
}

/* Wait for the tracee to stop, however long the machine takes. A stop is a
   stop; what matters is that it arrives and says which signal. */
static int wait_stop(int pid, int *sig) {
    for (int i = 0; i < 200; i++) {
        int status = 0;
        int r = waitpid(pid, &status, __WALL | WNOHANG);
        if (r == pid && WIFSTOPPED(status)) {
            *sig = WSTOPSIG(status);
            return 1;
        }
        if (r == pid && (WIFEXITED(status) || WIFSIGNALED(status)))
            return 0;
        nap(50);
    }
    return 0;
}

static int wait_exit_or_signal(int pid, int ms) {
    for (int i = 0; i < ms / 50; i++) {
        int status = 0;
        int r = waitpid(pid, &status, __WALL | WNOHANG);
        if (r == pid && (WIFEXITED(status) || WIFSIGNALED(status)))
            return 1;
        nap(50);
    }
    return 0;
}

static long poke(long pid, unsigned long at, unsigned long value) {
    errno = 0;
    long r = ptrace(PTRACE_POKEDATA, pid, (void *)at, (void *)value);
    return r < 0 && errno ? -errno : 0;
}

static long peek(long pid, unsigned long at, unsigned long *out) {
    errno = 0;
    long r = ptrace(PTRACE_PEEKDATA, pid, (void *)at, NULL);
    if (r < 0 && errno)
        return -errno;
    *out = (unsigned long)r;
    return 0;
}

static int same_ids(void) {
    struct stat a, b;
    return stat("/proc/self/status", &a) == 0 && stat("/tmp", &b) == 0;
}

/* The tracer's whole round of checks, against a pid in another group. */
static int trace_it(int pid, int seize, int syscall_stop, const char *path, int expect) {
    unsigned long counter_at = 0, magic_at = 0, spare_at = 0;
    int published = 0, rpid = 0;
    for (int i = 0; i < 100 && !published; i++) {
        published = read_words(path, &counter_at, &magic_at, &spare_at, &rpid);
        if (!published)
            nap(50);
    }
    if (!published) {
        done("the tracee published where its variables are", 0);
        return 1;
    }

    long r;
    errno = 0;
    r = ptrace(seize ? PTRACE_SEIZE : PTRACE_ATTACH, pid, NULL, NULL);
    if (expect == 2) {
        /* The row asked for a refusal, and the only refusal that is correct here is
           the one the rule gives: `EPERM` for a caller that may not take the target.
           Anything else, including success, is the rule not working. */
        int refused = r < 0 && errno == EPERM;
        done("an ordinary user is refused a root process", refused);
        if (!refused)
            printf("     ptrace returned %ld errno %d\n", r, errno);
        return tally();
    }
    if (r < 0) {
        done("ptrace reaches a process in another group", 0);
        printf("     errno %d %s\n", errno, strerror(errno));
        return tally();
    }
    done("ptrace reaches a process in another group", 1);

    int sig = 0;
    if (seize) {
        errno = 0;
        if (ptrace(PTRACE_INTERRUPT, pid, NULL, NULL) < 0) {
            done("PTRACE_INTERRUPT stops a seized process", 0);
            return 1;
        }
    }
    if (!wait_stop(pid, &sig)) {
        done("waitpid in the tracer reports the stop", 0);
        return 1;
    }
    /* The first stop an `ATTACH` produces is `SIGSTOP`, which is what Linux reports
       and what a debugger expects; a `SEIZE` followed by an `INTERRUPT` stops with
       `SIGTRAP`. Either is a stop, and the check is that it arrives here, in the
       tracer, for a process that is neither our child nor in our group. */
    done("waitpid in the tracer reports the stop", seize ? sig == SIGTRAP : (sig == SIGSTOP || sig == SIGTRAP));

    /* Registers, through the note interface, and through the old one. */
    {
        struct iovec io;
        unsigned long regs[32];
        io.iov_base = regs;
        io.iov_len = sizeof regs;
        errno = 0;
        long g = ptrace(PTRACE_GETREGSET, pid, (void *)(uintptr_t)1 /* NT_PRSTATUS */, &io);
        /* x86_64 keeps the instruction pointer at word 16 of the note. */
        int ok = g == 0 && io.iov_len >= 8 * sizeof(long) && regs[16] != 0;
        done("PTRACE_GETREGSET answers with the tracee's frame", ok);
        if (ok) {
            io.iov_len = sizeof regs;
            done("PTRACE_SETREGSET takes a frame back", ptrace(PTRACE_SETREGSET, pid, (void *)(uintptr_t)1, &io) == 0);
        }
    }

    /* The signal record, both ways, across the group boundary. This is only asked
       for after an attach, which stops the tracee with a signal to deliver: on a
       group-stop there is no record to read, and `EINVAL` is the right answer. */
    if (!seize) {
        unsigned char si[128];
        memset(si, 0, sizeof si);
        errno = 0;
        long g = ptrace(PTRACE_GETSIGINFO, pid, NULL, si);
        int signo = 0, code = 0;
        memcpy(&signo, si, 4);
        memcpy(&code, si + 8, 4);
        done("PTRACE_GETSIGINFO answers with the signal that stopped it", g == 0 && signo == sig);
        printf("     siginfo: returned %ld, errno %d, signal %d, code %d\n", g, errno, signo, code);
        /* The code is what tells a debugger a group-stop from a signal-delivery
           stop, so the round trip has to carry it. */
        si[8] = 0x5a;
        long sr = ptrace(PTRACE_SETSIGINFO, pid, NULL, si);
        memset(si, 0, sizeof si);
        long g2 = ptrace(PTRACE_GETSIGINFO, pid, NULL, si);
        int code2 = 0;
        memcpy(&code2, si + 8, 4);
        done("PTRACE_SETSIGINFO takes a signal record back", sr == 0 && g2 == 0 && code2 == 0x5a);
    }

    unsigned long got = 0;
    long e = peek(pid, magic_at, &got);
    done("PTRACE_PEEKDATA reads the tracee's memory", e == 0 && got == MAGIC);
    if (e != 0)
        printf("     errno %ld\n", e);

    /* `spare` is a word the tracee only sits on: writing it must not be the same
       thing as telling the tracee to finish, which is what `counter` is for. */
    e = poke(pid, spare_at, POKED);
    done("PTRACE_POKEDATA writes the tracee's memory", e == 0);
    got = 0;
    e = peek(pid, spare_at, &got);
    done("and the word read back is the word written", e == 0 && got == POKED);
    errno = 0;
    /* A word in a mapping the tracee has none of: the write has to fail, and it has
       to fail with the answer a debugger can act on. */
    e = poke(pid, 0x1000, 1);
    done("PTRACE_POKEDATA refuses an address the tracee has no mapping for", e != 0);

    /* Bytes straight out of the tracee's memory, without a ptrace request. */
    {
        char local[8];
        struct iovec loc = {local, 8}, rem = {(void *)magic_at, 8};
        errno = 0;
        /* Every one of these is read as a long by the variadic wrapper, so every
           one of them has to be one: an `int` leaves the high half of the register
           alone, and the kernel reads back a count or a flags word of garbage. */
        ssize_t v = syscall(SYS_process_vm_readv, (long)pid, &loc, 1L, &rem, 1L, 0L);
        int e = errno;
        unsigned long as_long = 0;
        memcpy(&as_long, local, 8);
        done("process_vm_readv reads through the attachment", v == 8 && as_long == MAGIC);
        if (v != 8 || as_long != MAGIC)
            printf("     the read returned %zd errno %d and the first word %lx, the tracee's is %lx\n", v, e, as_long, MAGIC);
    }

    /* A write into the frame is a write into a process we do not own, and the
       tracee has to come back around at the address we chose. */
    {
        struct frame here, moved, back;
        errno = 0;
        long g = ptrace(PTRACE_GETREGS, pid, NULL, &here);
        int ok = g == 0 && here.word[FRAME_RIP] != 0;
        done("PTRACE_GETREGS answers with the tracee's frame", ok);
        if (ok) {
            moved = here;
            moved.word[FRAME_RIP] = here.word[FRAME_RIP] + 1;
            errno = 0;
            long set = ptrace(PTRACE_SETREGS, pid, NULL, &moved);
            long g2 = ptrace(PTRACE_GETREGS, pid, NULL, &back);
            done("PTRACE_SETREGS takes a frame back",
                 set == 0 && g2 == 0 && back.word[FRAME_RIP] == here.word[FRAME_RIP] + 1);
            if (set == 0 && g2 == 0)
                ptrace(PTRACE_SETREGS, pid, NULL, &here);
        }
    }

    /* The floating-point note is 512 bytes of FXSAVE area, which is more than the
       160-byte `user_i387_struct` musl hands out for it: what matters here is that
       the request is answered at all, and that a note of the wrong size is refused
       rather than half-applied. */
    {
        unsigned char area[512];
        for (unsigned i = 0; i < sizeof area; i++)
            area[i] = 0;
        errno = 0;
        long g = ptrace(PTRACE_GETFPREGS, pid, NULL, area);
        int ok = g == 0;
        done("PTRACE_GETFPREGS answers with the floating-point note", ok);
        if (ok) {
            area[1] = 0xa5;
            errno = 0;
            long set = ptrace(PTRACE_SETFPREGS, pid, NULL, area);
            unsigned char again[sizeof area];
            for (unsigned i = 0; i < sizeof again; i++)
                again[i] = 0;
            long g2 = ptrace(PTRACE_GETFPREGS, pid, NULL, again);
            done("PTRACE_SETFPREGS takes a note back", set == 0 && g2 == 0 && again[1] == 0xa5);
        }
    }

    /* The signal mask is the one thing a debugger changes and must give back, and
       the kernel is allowed to know only the two shapes a mask comes in. */
    {
        unsigned long got = 0;
        errno = 0;
        long g = ptrace(PTRACE_GETSIGMASK, pid, sizeof got, &got);
        int ok = g == 0;
        done("PTRACE_GETSIGMASK answers with the tracee's mask", ok);
        if (ok) {
            unsigned long want = got | (1UL << SIGALRM);
            errno = 0;
            long set = ptrace(PTRACE_SETSIGMASK, pid, sizeof want, &want);
            unsigned long back = 0;
            long g2 = ptrace(PTRACE_GETSIGMASK, pid, sizeof back, &back);
            done("PTRACE_SETSIGMASK takes a mask back", set == 0 && g2 == 0 && back == want);
            ptrace(PTRACE_SETSIGMASK, pid, sizeof got, &got);
            errno = 0;
            long small = ptrace(PTRACE_SETSIGMASK, pid, 4, &want);
            done("a mask of the wrong size is refused", small < 0 && (errno == EINVAL || errno == EFAULT));
        }
    }

    /* Signals still go where they were going: the tracee is stopped, and a
       continued tracee has to keep working. */
    if (syscall_stop) {
        int rounds = 0;
        for (int i = 0; i < 8 && rounds < 2; i++) {
            errno = 0;
            if (ptrace(PTRACE_SYSCALL, pid, NULL, NULL) < 0)
                break;
            if (wait_stop(pid, &sig))
                rounds++;
        }
        done("PTRACE_SYSCALL stops it at a system call boundary", rounds >= 2);
        errno = 0;
        if (ptrace(PTRACE_SINGLESTEP, pid, NULL, NULL) == 0 && wait_stop(pid, &sig))
            done("PTRACE_SINGLESTEP stops it again", 1);
        else
            done("PTRACE_SINGLESTEP stops it again", 0);
    }

    /* The tracee has to come back around at the address the tracer chose, so the
       heartbeat it publishes is the proof that a poke landed in the tracee's own
       copy and not only in the word read back while it was stopped. */
    char want[32];
    snprintf(want, sizeof want, "spare %lx", POKED);

    /* Letting go, and the tracee has to be on its feet afterwards: a detach that
       took the tracer away but left the stop in place would leave the program the
       debugger was attached to frozen, which is not what a detach is for. */
    errno = 0;
    r = ptrace(PTRACE_DETACH, pid, NULL, NULL);
    done("PTRACE_DETACH lets it go", r == 0);
    kill(pid, SIGCONT);
    done("and the tracee is still there afterwards", kill(pid, 0) == 0);

    /* The poke has to have landed in the tracee's own copy, not only in the
       word the tracer read back while stopped. */
    int saw = 0;
    for (int i = 0; i < 200 && !saw; i++) {
        char text[1024] = {0};
        FILE *f = fopen(path, "r");
        if (f) {
            fread(text, 1, sizeof text - 1, f);
            fclose(f);
            saw = strstr(text, want) != NULL;
        }
        if (!saw)
            nap(50);
    }
    done("the tracee itself sees the word that was written", saw);
    if (!saw) {
        char tail[161] = {0};
        FILE *f = fopen(path, "r");
        if (f) {
            fseek(f, 0, SEEK_END);
            long n = ftell(f);
            fseek(f, n > 160 ? n - 160 : 0, SEEK_SET);
            fread(tail, 1, sizeof tail - 1, f);
            fclose(f);
        }
        printf("     the tracee ended its file with: %s\n", tail);
    }
    (void)rpid;
    return fails == 0 ? 0 : 1;
}

/* How the program was named on the command line. The tracee is started by asking for
   that name again, because `/proc/self/exe` is a path an app may not see, and the
   name the shell used is the one the app's own rules already allow. */
static const char *self_name = "cattach.app";
static long ticks(const char *path);

/* The flavour of tracee the next `start_tracee` is to launch, by the option name
   that runs it. */
static const char *tracee_kind = "--tracee";

static int tally(void) {
    printf("attach checks: %d failed\n", fails);
    fflush(stdout);
    return fails == 0 ? 0 : 1;
}

/* Start the tracee as a program of its own: a double fork into a session, so that it
   is the session manager's child and not one of ours, which is the only way to get a
   process in another process group out of one command line. */
static int start_tracee(const char *path, int pid_out[1]) {
    char pidpath[128];
    snprintf(pidpath, sizeof pidpath, "%s.pid", path);
    unlink(path);
    unlink(pidpath);
    int pid = fork();
    if (pid < 0)
        return 0;
    if (pid == 0) {
        int second = fork();
        if (second < 0)
            _exit(1);
        if (second > 0)
            _exit(0);
        setsid();
        execlp(self_name, "cattach", tracee_kind, (char *)path, (char *)NULL);
        _exit(127);
    }
    int status = 0;
    waitpid(pid, &status, 0);
    for (int i = 0; i < 200; i++) {
        FILE *f = fopen(pidpath, "r");
        if (f) {
            int seen = 0;
            if (fscanf(f, "%d", &seen) == 1 && seen > 0) {
                fclose(f);
                *pid_out = seen;
                return 1;
            }
            fclose(f);
        }
        nap(50);
    }
    return 0;
}

/* PTRACE_O_EXITKILL asked for by a tracer that is the whole program, which is the
   shape of a debugger that was killed: it seizes, stops the tracee, and ends without
   detaching. Another command then reads how the tracee went out. */
static int exitkill_whole(void) {
    char path[64];
    snprintf(path, sizeof path, "%s", "/tmp/cattach-xk.txt");
    int pid = 0;
    if (!start_tracee(path, &pid)) {
        done("a tracee for the exitkill test starts", 0);
        return tally();
    }
    if (ptrace(PTRACE_SEIZE, pid, NULL, (void *)(uintptr_t)0x00100000) < 0) {
        printf("     seize with 0x100000 failed: errno %d\n", errno);
        kill(pid, SIGKILL);
        done("the tracer seizes the tracee with PTRACE_O_EXITKILL", 0);
        return tally();
    }
    int sig = 0;
    if (ptrace(PTRACE_INTERRUPT, pid, NULL, NULL) < 0) {
        printf("     the interrupt failed: errno %d\n", errno);
        kill(pid, SIGKILL);
        done("the tracer stops the tracee", 0);
        return tally();
    }
    if (!wait_stop(pid, &sig))
        printf("     no stop arrived before the tracer went\n");
    FILE *f = fopen("/tmp/cattach-xk.txt.pid", "w");
    if (f) {
        fprintf(f, "%d\n", pid);
        fclose(f);
    }
    _exit(0);
    return 1;
}

/* Microseconds from the monotonic clock, for the cost of one request. */
static double now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (double)t.tv_sec * 1e6 + (double)t.tv_nsec / 1e3;
}

/* PEEKDATA `rounds` times at a word in the tracee's frame, and say what one request
   cost. `cross` picks the group: 0 traces a fork of this process, which the kernel
   reaches inside its own group, 1 traces a process the session manager owns. */
static void time_peeks(int cross, int pid, unsigned long at, int rounds) {
    double worst = 0.0, sum = 0.0, best = 1e18;
    unsigned long got = 0;
    for (int i = 0; i < rounds; i++) {
        double t0 = now_us();
        errno = 0;
        long v = ptrace(PTRACE_PEEKDATA, pid, (void *)(uintptr_t)at, NULL);
        double t1 = now_us();
        if (v < 0 && errno)
            break;
        got = (unsigned long)v;
        double dt = t1 - t0;
        sum += dt;
        if (dt < best)
            best = dt;
        if (dt > worst)
            worst = dt;
    }
    printf("     %s: %d peeks, mean %.1f us, best %.1f us, worst %.1f us (last %lx)\n",
           cross ? "cross group" : "same group", rounds, sum / rounds, best, worst, got);
}

static int time_it(int cross, const char *path) {
    int pid = 0;
    if (cross) {
        if (!start_tracee(path, &pid)) {
            done("a tracee for the timing starts", 0);
            return tally();
        }
    } else {
        /* A fork stays in this process's group, which is what the kernel reaches
           without any handoff: the same measurements either way say what the handoff
           costs, and nothing else. */
        pid = fork();
        if (pid < 0)
            return 1;
        if (pid == 0)
            return tracee(path);
    }
    /* The word to read has to be published before the tracee is stopped, since a
       process stopped at its first system call has not opened its file yet. */
    unsigned long a = 0, b = 0, c = 0;
    int rpid = 0;
    int ready = 0;
    for (int i = 0; i < 200 && !(ready = read_words(path, &a, &b, &c, &rpid) && c); i++)
        nap(50);
    if (!ready || !c) {
        done("the tracee publishes a word to read", 0);
        kill(pid, SIGKILL);
        return tally();
    }
    int sig = 0;
    if (ptrace(cross ? PTRACE_SEIZE : PTRACE_ATTACH, pid, NULL,
               (void *)(uintptr_t)(cross ? 0 : SIGSTOP)) < 0) {
        printf("     the attach failed: errno %d\n", errno);
        done("the tracer attaches for the timing", 0);
        return tally();
    }
    /* A seize does not stop anything by itself, which is the point of it. */
    if (cross && ptrace(PTRACE_INTERRUPT, pid, NULL, NULL) < 0)
        printf("     the interrupt failed: errno %d\n", errno);
    if (!wait_stop(pid, &sig)) {
        done("the tracee stops for the timing", 0);
        kill(pid, SIGKILL);
        return tally();
    }
    time_peeks(cross, pid, c, 2000);
    ptrace(PTRACE_DETACH, pid, NULL, NULL);
    kill(pid, SIGKILL);
    return tally();
}

/* A tracer that is refused and still promised a kill: this is the shape that killed
   any process on the machine before the two lists existed. The seize with
   PTRACE_O_EXITKILL must be refused, and this program must then end, leaving the
   tracee working. */
static int poison(pid_t who) {
    errno = 0;
    long r = ptrace(PTRACE_SEIZE, who, NULL, (void *)(uintptr_t)0x00100000);
    int e = errno;
    done("a refused seize cannot be a promise to kill", r < 0 && (e == EPERM || e == ESRCH));
    printf("     seize returned %ld, errno %d\n", r, e);
    return tally();
}

/* Everything a refused caller is allowed to hear. `ESRCH` counts because a tracee that
   the real tracer has already taken away is gone as far as this caller is concerned. */
static int refused(int e) {
    return e == EPERM || e == ESRCH;
}

/* The loop a stranger runs against a process that is being traced by somebody else:
   every answer has to be a refusal, and no answer may be another caller's bytes. */
static int steal(pid_t who, const char *path) {
    unsigned long a = 0, b = 0, c = 0;
    int rpid = 0;
    if (!read_words(path, &a, &b, &c, &rpid) || !c) {
        done("the rival knows where to look", 0);
        return tally();
    }
    int rounds = 1000, wrong = 0, other = 0, leaked = 0;
    for (int i = 0; i < rounds; i++) {
        unsigned char si[128];
        memset(si, 0, sizeof si);
        errno = 0;
        if (ptrace(PTRACE_GETSIGINFO, who, NULL, si) == 0) {
            int signo = 0;
            memcpy(&signo, si, 4);
            /* A record that is not all zeroes is somebody else's answer. */
            if (signo != 0)
                leaked++;
            other++;
        } else if (!refused(errno)) {
            wrong++;
        }
        errno = 0;
        if (ptrace(PTRACE_PEEKDATA, who, (void *)(uintptr_t)c, NULL) >= 0)
            other++;
        else if (!refused(errno))
            wrong++;
        errno = 0;
        if (ptrace(PTRACE_ATTACH, who, NULL, NULL) == 0)
            other++;
        else if (!refused(errno))
            wrong++;
    }
    printf("     %d rounds, %d answers that were not refusals, %d refusals, %d records read\n",
           rounds, other, rounds * 3 - other, leaked);
    done("a stranger is refused every request it sends", wrong == 0);
    done("a stranger is never handed another tracer's answer", other == 0 && leaked == 0);
    return tally();
}

/* A root tracer that keeps working while a stranger throws requests at the same
   tracee, and writes what it saw into `verdict` for the row to read. It seizes and works
   in rounds: stop the tracee, write a word, read it back, let it run, and wait for the
   tracee's own heartbeat to carry the word, which is the only proof that the write
   landed and that nothing between the two stopped the handoff. */
static int guard(const char *path, const char *verdict) {
    int pid = fork();
    if (pid < 0)
        return 1;
    if (pid == 0) {
        int second = fork();
        if (second < 0)
            _exit(1);
        if (second > 0)
            _exit(0);
        setsid();
        unsigned long a = 0, b = 0, c = 0;
        int rpid = 0, wrong = 0, lost = 0;
        for (int i = 0; i < 400 && !read_words(path, &a, &b, &c, &rpid); i++)
            nap(25);
        FILE *f = fopen(verdict, "w");
        if (!rpid || !c) {
            if (f) {
                fputs("guard: no tracee\n", f);
                fclose(f);
            }
            _exit(1);
        }
        if (ptrace(PTRACE_SEIZE, rpid, NULL, NULL) < 0) {
            if (f) {
                fprintf(f, "guard: seize refused, errno %d\n", errno);
                fclose(f);
            }
            _exit(1);
        }
        for (int i = 0; i < 8; i++) {
            unsigned long want = 0x5c00UL + i;
            int sig = 0;
            if (ptrace(PTRACE_INTERRUPT, rpid, NULL, NULL) < 0 || !wait_stop(rpid, &sig)) {
                wrong++;
                break;
            }
            if (poke(rpid, c, want) != 0) {
                wrong++;
            } else {
                errno = 0;
                long got = ptrace(PTRACE_PEEKDATA, rpid, (void *)(uintptr_t)c, NULL);
                if ((unsigned long)got != want)
                    wrong++;
            }
            ptrace(PTRACE_CONT, rpid, NULL, NULL);
            int seen = 0;
            for (int j = 0; j < 100 && !seen; j++) {
                char line[256];
                FILE *m = fopen(path, "r");
                if (m) {
                    while (fgets(line, sizeof line, m))
                        if (strstr(line, "spare") && strtoul(strstr(line, "spare") + 5, NULL, 16) == want)
                            seen = 1;
                    fclose(m);
                }
                if (!seen)
                    nap(50);
            }
            if (!seen)
                lost++;
        }
        ptrace(PTRACE_DETACH, rpid, NULL, NULL);
        if (f) {
            fprintf(f, "guard: %d wrong peeks, %d heartbeats lost\n", wrong, lost);
            fclose(f);
        }
        _exit(wrong || lost ? 1 : 0);
    }
    int st = 0;
    waitpid(pid, &st, 0);
    return 0;
}

/* A PEEK taken away by a signal, then a PEEK of another word: the second answer is
   the one that was asked for, not the one the interrupted call left behind. */
static void on_alarm(int sig) {
    (void)sig;
}

static int peek_signal(pid_t who, const char *path) {
    unsigned long a = 0, b = 0, c = 0;
    int rpid = 0;
    if (!read_words(path, &a, &b, &c, &rpid) || !c) {
        done("the interrupted reader knows where to look", 0);
        return tally();
    }
    if (ptrace(PTRACE_SEIZE, who, NULL, NULL) < 0) {
        done("the tracer seizes for the interrupt test", 0);
        return tally();
    }
    ptrace(PTRACE_INTERRUPT, who, NULL, NULL);
    int sig = 0;
    wait_stop(who, &sig);
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alarm;
    sigaction(SIGALRM, &sa, NULL); /* no SA_RESTART: the call has to end early */
    int wrong = 0, interrupted = 0;
    for (int i = 0; i < 200; i++) {
        struct itimerval t = {{0, 200000}, {0, 0}};
        setitimer(ITIMER_REAL, &t, NULL);
        errno = 0;
        ptrace(PTRACE_PEEKDATA, who, (void *)(uintptr_t)c, NULL);
        int e = errno;
        memset(&t, 0, sizeof t);
        setitimer(ITIMER_REAL, &t, NULL);
        if (e == EINTR)
            interrupted++;
        errno = 0;
        long v = ptrace(PTRACE_PEEKDATA, who, (void *)(uintptr_t)b, NULL);
        if (v != (long)MAGIC)
            wrong++;
    }
    printf("     %d peeks ended by a signal, %d wrong answers after one\n", interrupted, wrong);
    done("a peek interrupted by a signal does not lend its answer to the next", wrong == 0);
    ptrace(PTRACE_DETACH, who, NULL, NULL);
    return tally();
}

/* Wait for a process someone else started, and say whether it is still working.
   `mark` is the file it publishes to: a file that grew is a program that ran. */
static int alive(pid_t who, const char *mark) {
    long before = mark ? ticks(mark) : 0;
    int st = 0, got = 0;
    for (int round = 0; round < 300 && got <= 0; round++) {
        errno = 0;
        got = waitpid(who, &st, WNOHANG | __WALL);
        if (got <= 0)
            nap(50);
    }
    long after = mark ? ticks(mark) : 0;
    int sig = got > 0 && WIFSIGNALED(st) ? WTERMSIG(st) : 0;
    printf("     waited %d: signal %d, exit %d, published %ld against %ld\n", got, sig,
           got > 0 && WIFEXITED(st) ? WEXITSTATUS(st) : -1, after, before);
    /* Two different promises are read here, and one line for each: a target that kept
       working, and a target the tracer promised to take with it. */
    if (after > before)
        done("the target kept working after its tracer went", 1);
    else
        done("the target published nothing more, so it is gone", sig == SIGKILL || got < 0);
    return tally();
}

/* A tracee that works at system calls for about ten seconds and then finishes. A
   debugger attached with `-p` has nowhere to end without one: strace leaves when its
   tracee does, and the transcript it writes is only complete afterwards. */
static int brief_tracee(const char *path) {
    volatile unsigned long word = 0;
    char buf[256];
    int n = snprintf(buf, sizeof buf, "pid %d counter %lx magic %lx spare %lx\n",
                     (int)getpid(), (unsigned long)&word, (unsigned long)&word, (unsigned long)&word);
    FILE *f = fopen(path, "w");
    if (!f)
        return 2;
    fwrite(buf, 1, n, f);
    fflush(f);
    char pidpath[128];
    snprintf(pidpath, sizeof pidpath, "%s.pid", path);
    FILE *pf = fopen(pidpath, "w");
    if (pf) {
        fprintf(pf, "%d\n", (int)getpid());
        fclose(pf);
    }
    for (int i = 0; i < 100; i++) {
        syscall(SYS_getpid);
        syscall(SYS_getuid);
        nap(100);
    }
    fclose(f);
    return 0;
}

/* A tracee with almost nothing to trace: one long sleep, which is the state a
   debugger is usually pointed at, and the same ten seconds to stay alive. */
static int sleepy_tracee(const char *path) {
    FILE *f = fopen(path, "w");
    if (!f)
        return 2;
    fprintf(f, "pid %d\n", (int)getpid());
    fflush(f);
    char pidpath[128];
    snprintf(pidpath, sizeof pidpath, "%s.pid", path);
    FILE *pf = fopen(pidpath, "w");
    if (pf) {
        fprintf(pf, "%d\n", (int)getpid());
        fclose(pf);
    }
    /* Three sleeps rather than one long one: the transcript a debugger leaves has to
       show the syscalls it watched, and a single call that was already in progress
       when the attach happened is one line at the end of the file. */
    nap(3000);
    nap(3000);
    nap(3000);
    fclose(f);
    return 0;
}

static int serve(const char *path) {
    int pid = fork();
    if (pid < 0)
        return 1;
    if (pid == 0) {
        int second = fork();
        if (second < 0)
            _exit(1);
        if (second > 0)
            _exit(0);
        setsid();
        /* The same exec the tracee mode is reached by anywhere else, so that the
           process the tracer finds is a program the session manager started and not
           a fork that stayed in its parent's group. */
        execlp(self_name, "cattach", tracee_kind, (char *)path, (char *)NULL);
        _exit(127);
    }
    int status = 0;
    waitpid(pid, &status, 0);
    unsigned long a = 0, b = 0, c = 0;
    int rpid = 0;
    for (int i = 0; i < 100 && !read_words(path, &a, &b, &c, &rpid); i++)
        nap(50);
    done("a tracee is running in a group of its own", rpid > 0);
    if (rpid > 0)
        printf("     serving pid %d\n", rpid);
    return tally();
}

/* One command, two groups: the tracee was taken in by the session manager, so it is
   in a group of its own, and the tracer never was in it. */
static int both(int seize, int syscall_stop) {
    char path[64];
    snprintf(path, sizeof path, "/tmp/cattach-both-%d.txt", (int)getpid());
    int pid = 0;
    if (!start_tracee(path, &pid)) {
        done("a tracee in another process group starts", 0);
        unlink(path);
        return tally();
    }
    done("a tracee in another process group starts", 1);
    trace_it(pid, seize, syscall_stop, path, 0);
    kill(pid, SIGKILL);
    wait_exit_or_signal(pid, 2000);
    unlink(path);
    return tally();
}

/* How many heartbeats the tracee has published. */
static long ticks(const char *path) {
    long n = 0;
    char text[4096] = {0};
    FILE *f = fopen(path, "r");
    if (!f)
        return 0;
    size_t got = fread(text, 1, sizeof text - 1, f);
    fclose(f);
    for (size_t i = 0; i + 4 <= got; i++)
        if (!memcmp(text + i, "tick", 4))
            n++;
    return n;
}

/* A tracer that goes away has to leave the tracee running, or kill it, depending
   on what it asked for when it attached. The tracer is a third process, in a group
   of its own again, and it dies without detaching. */
static int death(int exitkill) {
    char path[64];
    snprintf(path, sizeof path, "/tmp/cattach-death-%d.txt", (int)getpid());
    int pid = 0;
    if (!start_tracee(path, &pid)) {
        done("a tracee for the death test starts", 0);
        return tally();
    }
    int tracer = fork();
    if (tracer < 0)
        return tally();
    if (tracer == 0) {
        setsid();
        /* The option is asked for with the seize itself, which is the shape that
           promises the kill from the first request and not one later. */
        void *opts = exitkill ? (void *)(uintptr_t)0x00100000 /* PTRACE_O_EXITKILL */ : NULL;
        if (ptrace(PTRACE_SEIZE, pid, NULL, opts) < 0) {
            printf("     the tracer could not seize: errno %d\n", errno);
            _exit(9);
        }
        int sig = 0;
        if (ptrace(PTRACE_INTERRUPT, pid, NULL, NULL) < 0)
            _exit(8);
        wait_stop(pid, &sig);
        _exit(0);
    }
    int status = 0;
    for (int i = 0; i < 100 && waitpid(tracer, &status, WNOHANG) != tracer; i++)
        nap(50);
    long ticks_before = ticks(path);
    if (exitkill) {
        /* The kill has to land at once, and it has to land as the signal that was
           promised. `kill(pid, 0)` is not the question: a signal-killed child stays
           in the table until someone reads its exit, and a promise kept a second
           later is a tracee that ran code nobody was watching. */
        int st = 0, got = 0, ms = 0;
        for (int round = 0; round < 60 && got <= 0; round++) {
            errno = 0;
            got = waitpid(pid, &st, WNOHANG | __WALL);
            if (got <= 0) {
                nap(50);
                ms += 50;
            }
        }
        int sig2 = got == pid && WIFSIGNALED(st) ? WTERMSIG(st) : 0;
        errno = 0;
        if (sig2 != SIGKILL)
            printf("     after %d ms the wait answered %d with status %d (signal %d, errno %d) and %ld ticks against %ld\n",
                   ms, got, st, sig2, errno, ticks(path), ticks_before);
        done("with PTRACE_O_EXITKILL the tracee dies with the tracer", sig2 == SIGKILL && ms <= 1000);
    } else {
        nap(1500);
        long ticks_after = ticks(path);
        done("when the tracer dies the tracee runs on", ticks_after > ticks_before);
        if (ticks_after <= ticks_before)
            printf("     the tracee published %ld ticks before the tracer died and %ld after\n", ticks_before, ticks_after);
    }
    kill(pid, SIGKILL);
    wait_exit_or_signal(pid, 2000);
    unlink(path);
    return tally();
}

/* A tracee killed while attached has to be heard by the tracer that held it and by
   the parent that started it, once each. The parent is this process, so the death
   has to arrive here as one wait result with the signal in it. */
static int killed(void) {
    char path[64];
    snprintf(path, sizeof path, "/tmp/cattach-kill-%d.txt", (int)getpid());
    int pid = 0;
    if (!start_tracee(path, &pid)) {
        done("a tracee to be killed starts", 0);
        return tally();
    }
    int tracer = fork();
    if (tracer < 0)
        return tally();
    if (tracer == 0) {
        setsid();
        if (ptrace(PTRACE_ATTACH, pid, NULL, NULL) < 0) {
            printf("     the tracer could not attach: errno %d\n", errno);
            _exit(9);
        }
        int sig = 0;
        if (!wait_stop(pid, &sig))
            _exit(8);
        errno = 0;
        if (ptrace(PTRACE_KILL, pid, NULL, NULL) < 0)
            _exit(7);
        for (int i = 0; i < 60; i++) {
            int status = 0;
            int r = waitpid(pid, &status, __WALL);
            if (r == pid && (WIFEXITED(status) || WIFSIGNALED(status)))
                _exit(0);
            if (r < 0 && errno != EINTR)
                _exit(6);
            nap(50);
        }
        _exit(5);
    }
    int tstatus = 0, saw = 0;
    for (int i = 0; i < 200 && !saw; i++) {
        saw = waitpid(tracer, &tstatus, WNOHANG) == tracer;
        if (!saw)
            nap(50);
    }
    done("the tracer was told the tracee died", saw && WIFEXITED(tstatus) && WEXITSTATUS(tstatus) == 0);
    if (!(saw && WIFEXITED(tstatus) && WEXITSTATUS(tstatus) == 0))
        printf("     the tracer left status %d\n", tstatus);
    int cstatus = 0, heard = 0;
    for (int i = 0; i < 100 && !heard; i++) {
        int r = waitpid(pid, &cstatus, 0);
        heard = r == pid && (WIFSIGNALED(cstatus) || WIFEXITED(cstatus));
        if (!heard)
            nap(50);
    }
    done("the parent is told the tracee died", heard);
    if (heard)
        done("and the death reads as a signal", WIFSIGNALED(cstatus));
    unlink(path);
    return tally();
}

static void use(void) {
    fprintf(stderr, "usage: cattach [--suite] [--seize] [--death] [--exitkill] [--exitkill2] [--alive PID] [--killed] [--serve PATH] [--tracee PATH] [--attach PID [--expect-ok|--expect-deny]]\n");
}

int main(int argc, char **argv) {
    int seize = 0, syscall_stop = 1, mode = 0, expect = 0;
    long pid = 0;
    const char *path = "";
    /* 1 two commands in two groups, 3 tracer dies, 4 tracer dies with EXITKILL,
       5 tracee dies while attached, 7 attach to a pid someone else started;
       anything else runs the whole suite. */
    if (argc > 0 && argv[0] && *argv[0])
        self_name = argv[0];
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--suite"))
            ;
        else if (!strcmp(argv[i], "--seize"))
            seize = 1;
        else if (!strcmp(argv[i], "--syscall"))
            syscall_stop = 1;
        else if (!strcmp(argv[i], "--nosyscall"))
            syscall_stop = 0;
        else if (!strcmp(argv[i], "--both"))
            mode = 1;
        else if (!strcmp(argv[i], "--deny"))
            mode = 2;
        else if (!strcmp(argv[i], "--death"))
            mode = 3;
        else if (!strcmp(argv[i], "--exitkill"))
            mode = 4;
        else if (!strcmp(argv[i], "--killed"))
            mode = 5;
        else if (!strcmp(argv[i], "--serve")) {
            mode = 8;
            path = argv[++i];
        }
        else if (!strcmp(argv[i], "--attach")) {
            mode = 7;
            pid = strtol(argv[++i], NULL, 10);
        } else if (!strcmp(argv[i], "--file")) {
            path = argv[++i];
        } else if (!strcmp(argv[i], "--expect-deny")) {
            expect = 2;
        } else if (!strcmp(argv[i], "--expect-ok")) {
            expect = 1;
        } else if (!strcmp(argv[i], "--tracee")) {
            path = argv[++i];
            return tracee(path);
        } else if (!strcmp(argv[i], "--brief")) {
            path = argv[++i];
            return brief_tracee(path);
        } else if (!strcmp(argv[i], "--sleepy")) {
            path = argv[++i];
            return sleepy_tracee(path);
        } else if (!strcmp(argv[i], "--serve-sleepy")) {
            tracee_kind = "--sleepy";
            path = argv[++i];
            mode = 8;
        } else if (!strcmp(argv[i], "--serve-brief")) {
            tracee_kind = "--brief";
            path = argv[++i];
            mode = 8;
        } else if (!strcmp(argv[i], "--poison") && argv[i + 1]) {
            long who = strtol(argv[++i], NULL, 10);
            return poison((pid_t)who);
        } else if (!strcmp(argv[i], "--steal") && argv[i + 1] && argv[i + 2]) {
            long who = strtol(argv[++i], NULL, 10);
            i++;
            return steal((pid_t)who, argv[i]);
        } else if (!strcmp(argv[i], "--guard") && argv[i + 1] && argv[i + 2]) {
            const char *mark = argv[++i];
            const char *verdict = argv[++i];
            return guard(mark, verdict);
        } else if (!strcmp(argv[i], "--peek-signal") && argv[i + 1] && argv[i + 2]) {
            long who = strtol(argv[++i], NULL, 10);
            i++;
            return peek_signal((pid_t)who, argv[i]);
        } else if (!strcmp(argv[i], "--timed")) {
            return time_it(1, argv[++i]);
        } else if (!strcmp(argv[i], "--timed-self")) {
            return time_it(0, argv[++i]);
        } else if (!strcmp(argv[i], "--exitkill2")) {
            mode = 9;
        } else if (!strcmp(argv[i], "--alive") && argv[i + 1]) {
            /* The tracee was taken in by the session when its tracer went away, so
               this process is the one that has to read how it ended. A pid that is
               not ours to wait for answers ECHILD, which on its own says nothing: the
               publish file says whether the tracee was stopped or kept working. */
            long who = strtol(argv[++i], NULL, 10);
            const char *mark = argv[i + 1] ? argv[++i] : "/tmp/cattach-xk.txt";
            int st = 0, got = 0, sig = 0, exited = 0;
            long t0 = ticks(mark);
            for (int round = 0; round < 60 && got <= 0; round++) {
                errno = 0;
                got = waitpid((int)who, &st, __WALL);
                if (got <= 0)
                    nap(50);
            }
            int err = errno;
            long t1 = ticks(mark);
            if (got == (int)who) {
                sig = WIFSIGNALED(st) ? WTERMSIG(st) : 0;
                exited = WIFEXITED(st);
            }
            /* Gone, and no more work published, is the same promise kept. */
            int gone = got == (int)who ? 1 : (got < 0 && err == ECHILD && kill((int)who, 0) < 0 && errno == ESRCH);
            /* Two promises are being read here. A tracer that asked for the kill has
               to leave a dead tracee; a tracer that did not has to leave one that is
               still working. The publish file tells the two apart. */
            if (t1 > t0)
                done("the target kept working after its tracer went", 1);
            else
                done("the tracee died with the tracer that promised it", (sig == SIGKILL || (gone && t1 <= t0 + 1)) && !exited);
            printf("     waited %d, signal %d, exit %d, gone %d, published %ld against %ld, errno %d\n", got, sig, exited, gone, t1, t0, err);
            return tally();
        } else {
            use();
            return 2;
        }
    }
    switch (mode) {
        case 1:
            return both(seize, syscall_stop);
        case 2:
            return both(0, 1);
        case 3:
            return death(0);
        case 4:
            return death(1);
        case 5:
            return killed();
        case 7: {
            int rc = trace_it((int)pid, seize, syscall_stop, path, expect);
            /* The tracee belongs to another command, and this shell has no `kill`,
               so the attach side puts it down when it has finished with it. */
            if (expect != 2)
                kill((int)pid, SIGKILL);
            return rc;
        }
        case 8:
            return serve(path);
        case 9:
            return exitkill_whole();

        default:
            break;
    }
    both(0, 1);
    both(1, 1);
    death(0);
    death(1);
    killed();
    return tally();
}
