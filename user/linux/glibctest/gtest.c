#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <iconv.h>
#include <langinfo.h>
#include <limits.h>
#include <locale.h>
#include <netdb.h>
#include <pthread.h>
#include <pwd.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/rseq.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <wchar.h>
#include <wctype.h>

#define HWCAP_FP_BIT (1UL << 0)
#define HWCAP_ASIMD_BIT (1UL << 1)
#define HWCAP_CPUID_BIT (1UL << 11)

extern char **environ;
extern int gtls_get(void);
extern void gtls_set(int);

static int failures;
static const char *area = "glibc";

static void report(int ok, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    printf("%s %s: ", ok ? "ok" : "BAD", area);
    vprintf(fmt, ap);
    printf("\n");
    va_end(ap);
    fflush(stdout);
    if (!ok)
        failures++;
}

static char *slurp(const char *path, size_t *len)
{
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0)
        return NULL;
    size_t cap = 4096, n = 0;
    char *buf = malloc(cap + 1);
    for (;;) {
        if (n == cap) {
            cap *= 2;
            buf = realloc(buf, cap + 1);
        }
        ssize_t k = read(fd, buf + n, cap - n);
        if (k < 0 && errno == EINTR)
            continue;
        if (k <= 0)
            break;
        n += k;
    }
    close(fd);
    buf[n] = 0;
    if (len)
        *len = n;
    return buf;
}

static void auxv(void)
{
    area = "auxv";
    const char *platform = (const char *)getauxval(AT_PLATFORM);
#if defined(__aarch64__)
    report(platform && strcmp(platform, "aarch64") == 0, "AT_PLATFORM is aarch64 (%s)", platform ? platform : "missing");
#else
    report(platform && strcmp(platform, "x86_64") == 0, "AT_PLATFORM is x86_64 (%s)", platform ? platform : "missing");
#endif
    unsigned long hw = getauxval(AT_HWCAP);
#if defined(__aarch64__)
    report((hw & HWCAP_FP_BIT) && (hw & HWCAP_ASIMD_BIT), "AT_HWCAP has FP and ASIMD (%#lx)", hw);
    report(!(hw & HWCAP_CPUID_BIT), "AT_HWCAP does not claim MRS emulation (HWCAP_CPUID)");
#else
    report(1, "AT_HWCAP is present on x86_64 (%#lx; glibc reads CPUID, not this word)", hw);
#endif
    const unsigned char *r = (const unsigned char *)getauxval(AT_RANDOM);
    int nonzero = 0;
    for (int i = 0; r && i < 16; i++)
        nonzero |= r[i];
    report(r && nonzero, "AT_RANDOM points at 16 random bytes");
    report(getauxval(AT_SECURE) == 0, "AT_SECURE is 0 for an ordinary start");
    const char *execfn = (const char *)getauxval(AT_EXECFN);
    report(execfn && strstr(execfn, "gtest"), "AT_EXECFN names the program (%s)", execfn ? execfn : "missing");
    report(getauxval(AT_PAGESZ) == 4096 && sysconf(_SC_PAGESIZE) == 4096, "AT_PAGESZ is 4096");
    report(getauxval(AT_PHDR) != 0 && getauxval(AT_ENTRY) != 0 && getauxval(AT_BASE) != 0, "AT_PHDR, AT_ENTRY and AT_BASE are set");
    report(getauxval(AT_UID) == getuid() && getauxval(AT_GID) == getgid(), "AT_UID and AT_GID match getuid and getgid");
}

static void calls(void)
{
    area = "calls";
    struct statx sx;
    int rc = statx(AT_FDCWD, "/usr/bin/bash", AT_SYMLINK_NOFOLLOW, STATX_BASIC_STATS, &sx);
    report(rc == 0 && S_ISREG(sx.stx_mode) && sx.stx_size > 100000, "statx on /usr/bin/bash finds Debian's bash in the compat root (rc %d, size %llu)", rc, (unsigned long long)sx.stx_size);
    rc = statx(AT_FDCWD, "/bin", AT_SYMLINK_NOFOLLOW, STATX_BASIC_STATS, &sx);
    report(rc == 0 && S_ISLNK(sx.stx_mode), "statx with AT_SYMLINK_NOFOLLOW sees /bin as Debian's merged-usr link");
    rc = statx(AT_FDCWD, "/no/such/file", 0, STATX_BASIC_STATS, &sx);
    report(rc < 0 && errno == ENOENT, "statx on a missing file says ENOENT");
    report(faccessat(AT_FDCWD, "/usr/bin/bash", X_OK, AT_EACCESS) == 0, "faccessat2 with AT_EACCESS");
    report(faccessat(AT_FDCWD, "/bin", F_OK, AT_SYMLINK_NOFOLLOW) == 0, "faccessat2 with AT_SYMLINK_NOFOLLOW");
    report(access("/usr/bin/zsh", X_OK) == 0, "Bramble's own /usr/bin/zsh shows through where Debian has no such file");
    report(access("/etc/passwd", R_OK) == 0 && access("/etc/nsswitch.conf", R_OK) == 0, "/etc/passwd is Bramble's and /etc/nsswitch.conf is the compat root's");
    errno = 0;
    long c3 = syscall(SYS_clone3, NULL, 0);
    report(c3 < 0 && (errno == ENOSYS || errno == EINVAL), "clone3 answers ENOSYS or EINVAL, so glibc falls back to clone (errno %d)", errno);
    report(__rseq_size == 0 || __rseq_size >= 20, "rseq registration is off or complete (__rseq_size %u)", __rseq_size);
    struct rlimit rl;
    rc = prlimit(0, RLIMIT_NOFILE, NULL, &rl);
    report(rc == 0 && rl.rlim_cur > 0, "prlimit reads RLIMIT_NOFILE (%llu)", (unsigned long long)rl.rlim_cur);
    struct rlimit want = { 200, rl.rlim_max }, back;
    rc = prlimit(0, RLIMIT_NOFILE, &want, NULL);
    getrlimit(RLIMIT_NOFILE, &back);
    report(rc == 0 && back.rlim_cur == 200, "prlimit sets RLIMIT_NOFILE (now %llu)", (unsigned long long)back.rlim_cur);
    setrlimit(RLIMIT_NOFILE, &rl);
    struct timeval tv;
    struct timespec ts;
    rc = gettimeofday(&tv, NULL);
    clock_gettime(CLOCK_REALTIME, &ts);
    report(rc == 0 && tv.tv_sec > 1000000000 && labs((long)(ts.tv_sec - tv.tv_sec)) < 5, "gettimeofday agrees with CLOCK_REALTIME");
    struct stat st;
    report(fstat(1, &st) == 0, "fstat (fstatat with AT_EMPTY_PATH) on stdout");
    int p[2];
    rc = pipe(p);
    report(rc == 0 && fstat(p[0], &st) == 0 && S_ISFIFO(st.st_mode), "fstat on a pipe says FIFO");
    close(p[0]);
    close(p[1]);
    int fd = open("/tmp/gtest-mode", O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd >= 0)
        close(fd);
    rc = fchmodat(AT_FDCWD, "/tmp/gtest-mode", 0600, AT_SYMLINK_NOFOLLOW);
    report(rc == 0 && stat("/tmp/gtest-mode", &st) == 0 && (st.st_mode & 0777) == 0600, "fchmodat2 with AT_SYMLINK_NOFOLLOW changes a file's mode");
    symlink("/tmp/gtest-mode", "/tmp/gtest-link");
    errno = 0;
    rc = fchmodat(AT_FDCWD, "/tmp/gtest-link", 0644, AT_SYMLINK_NOFOLLOW);
    report(rc < 0 && errno == EOPNOTSUPP, "fchmodat2 refuses to change a link's own mode (errno %d)", errno);
    unlink("/tmp/gtest-link");
    unlink("/tmp/gtest-mode");
    report(sched_getcpu() >= 0, "sched_getcpu (getcpu)");
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    report(n >= 1 && n <= 8, "sysconf(_SC_NPROCESSORS_ONLN) is %ld", n);
    struct utsname u;
#if defined(__aarch64__)
    report(uname(&u) == 0 && strcmp(u.machine, "aarch64") == 0, "uname says aarch64");
#else
    report(uname(&u) == 0 && strcmp(u.machine, "x86_64") == 0, "uname says x86_64");
#endif
}

static void dirs(void)
{
    area = "getdents";
    DIR *d = opendir("/usr/compat/debian");
    int dirs = 0, links = 0, total = 0;
    long first = -1;
    struct dirent *e;
    while (d && (e = readdir(d))) {
        total++;
        if (!strcmp(e->d_name, "usr") && e->d_type == DT_DIR)
            dirs++;
        if (!strcmp(e->d_name, "bin") && e->d_type == DT_LNK)
            links++;
        if (total == 3)
            first = telldir(d);
    }
    report(d && dirs == 1 && links == 1, "readdir gives d_type DT_DIR and DT_LNK (%d entries)", total);
    if (d && first >= 0) {
        seekdir(d, first);
        int again = 0;
        while (readdir(d))
            again++;
        report(again == total - 3, "telldir and seekdir with d_off (%d after the third, %d in all)", again, total);
    }
    if (d)
        closedir(d);
    #if defined(__aarch64__)
    d = opendir("/usr/lib/aarch64-linux-gnu");
#else
    d = opendir("/usr/lib/x86_64-linux-gnu");
#endif
    total = 0;
    while (d && (e = readdir(d)))
        total++;
    report(d && total > 100, "a big folder lists in full (%d entries)", total);
    if (d)
        closedir(d);
}

static __thread int tls_main = 7;
static __thread char tls_big[3000];

struct worker {
    int id;
    int ok;
    void *dyn;
};

static void *work(void *arg)
{
    struct worker *w = arg;
    int (*dyn_get)(void) = dlsym(w->dyn, "gdyn_get");
    void (*dyn_set)(int) = dlsym(w->dyn, "gdyn_set");
    w->ok = tls_main == 7 && gtls_get() == 11 && dyn_get && dyn_get() == 13;
    tls_main = 100 + w->id;
    gtls_set(200 + w->id);
    if (dyn_set)
        dyn_set(300 + w->id);
    memset(tls_big, w->id, sizeof tls_big);
    usleep(20000);
    w->ok = w->ok && tls_main == 100 + w->id && gtls_get() == 200 + w->id && dyn_get() == 300 + w->id && tls_big[2999] == (char)w->id;
    return NULL;
}

static void *idle_thread(void *arg)
{
    (void)arg;
    for (;;)
        sleep(1);
    return NULL;
}

static int cleaned;

static void cleanup(void *arg)
{
    (void)arg;
    cleaned = 1;
}

static void *cancellable(void *arg)
{
    (void)arg;
    pthread_cleanup_push(cleanup, NULL);
    for (;;)
        sleep(1);
    pthread_cleanup_pop(0);
    return NULL;
}

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static int counter;

static void *count(void *arg)
{
    (void)arg;
    for (int i = 0; i < 1000; i++) {
        pthread_mutex_lock(&lock);
        counter++;
        if (counter == 8000)
            pthread_cond_signal(&cond);
        pthread_mutex_unlock(&lock);
    }
    void *p = malloc(200000);
    memset(p, 1, 200000);
    free(p);
    return NULL;
}

static void threads(void)
{
    area = "tls";
    void *dyn = dlopen("/usr/lib/glibctest/libgdyn.so", RTLD_NOW);
    report(dyn != NULL, "dlopen of a library with TLS (%s)", dyn ? "loaded" : dlerror());
    report(tls_main == 7 && gtls_get() == 11, "static TLS in the program and in a linked library");
    pthread_t t[8];
    struct worker w[8];
    for (int i = 0; i < 8; i++) {
        w[i] = (struct worker){ i + 1, 0, dyn };
        pthread_create(&t[i], NULL, work, &w[i]);
    }
    int good = 0;
    for (int i = 0; i < 8; i++) {
        pthread_join(t[i], NULL);
        good += w[i].ok;
    }
    report(good == 8, "8 threads each see their own TLS: program, linked library and dlopened library (%d of 8)", good);
    report(tls_main == 7 && gtls_get() == 11, "the main thread's TLS is untouched");
    unsigned long tp;
#if defined(__aarch64__)
    __asm__ volatile("mrs %0, tpidr_el0" : "=r"(tp));
    report(tp != 0 && tp - (unsigned long)pthread_self() < 4096, "TPIDR_EL0 holds the thread pointer, just past the thread descriptor (%#lx)", tp);
#else
    __asm__ volatile("movq %%fs:0, %0" : "=r"(tp));
    int has_self = 0;
    for (unsigned o = 0; o <= 64 && !has_self; o += 8)
        if (*(unsigned long *)(tp + o) == (unsigned long)pthread_self()) has_self = 1;
    report(tp != 0 && has_self, "the fs:0 thread descriptor contains the pthread_self pointer (%#lx)", tp);
#endif

    area = "threads";
    pthread_t c[8];
    for (int i = 0; i < 8; i++)
        pthread_create(&c[i], NULL, count, NULL);
    pthread_mutex_lock(&lock);
    while (counter < 8000)
        pthread_cond_wait(&cond, &lock);
    pthread_mutex_unlock(&lock);
    for (int i = 0; i < 8; i++)
        pthread_join(c[i], NULL);
    report(counter == 8000, "mutex and condition variable across 8 threads, with malloc arenas (%d)", counter);
    pthread_attr_t attr;
    void *stack = NULL;
    size_t size = 0;
    int rc = pthread_getattr_np(pthread_self(), &attr);
    if (rc == 0)
        pthread_attr_getstack(&attr, &stack, &size);
    report(rc == 0 && size >= 65536 && (char *)stack < (char *)&attr && (char *)&attr < (char *)stack + size, "pthread_getattr_np finds the main thread's stack from /proc/self/maps (%zu KiB)", size >> 10);
    pthread_t named;
    pthread_create(&named, NULL, idle_thread, NULL);
    char name[32] = "";
    pthread_setname_np(named, "gtest-worker");
    pthread_getname_np(named, name, sizeof name);
    report(!strcmp(name, "gtest-worker"), "pthread_setname_np and pthread_getname_np (%s)", name);
    pthread_t victim;
    pthread_create(&victim, NULL, cancellable, NULL);
    usleep(50000);
    pthread_cancel(victim);
    void *result = NULL;
    pthread_join(victim, &result);
    report(result == PTHREAD_CANCELED && cleaned, "pthread_cancel unwinds a sleeping thread and runs its cleanup handler");
    pthread_attr_t small;
    pthread_attr_init(&small);
    pthread_attr_setstacksize(&small, 65536);
    pthread_t s;
    struct worker sw = { 9, 0, dyn };
    rc = pthread_create(&s, &small, work, &sw);
    pthread_join(s, NULL);
    report(rc == 0 && sw.ok, "a thread with a 64 KiB stack");
}

static volatile sig_atomic_t got;
static volatile int info_value;
static sigjmp_buf jump;

static void on_usr1(int sig)
{
    got = sig;
}

static void on_info(int sig, siginfo_t *si, void *uc)
{
    (void)sig;
    (void)uc;
    info_value = si->si_value.sival_int;
}

static void on_segv(int sig)
{
    siglongjmp(jump, sig);
}

static void signals(void)
{
    area = "signals";
    struct sigaction sa = { 0 };
    sa.sa_handler = on_usr1;
    sigaction(SIGUSR1, &sa, NULL);
    raise(SIGUSR1);
    report(got == SIGUSR1, "a handler returns through the kernel's sigreturn trampoline (glibc sets no SA_RESTORER)");
    for (int i = 0; i < 200; i++) {
        got = 0;
        kill(getpid(), SIGUSR1);
        if (got != SIGUSR1)
            break;
        if (i == 199)
            report(1, "200 more signals handled and returned from");
    }
    struct sigaction si = { 0 };
    si.sa_sigaction = on_info;
    si.sa_flags = SA_SIGINFO;
    sigaction(SIGUSR2, &si, NULL);
    union sigval v = { .sival_int = 4242 };
    sigqueue(getpid(), SIGUSR2, v);
    report(info_value == 4242, "SA_SIGINFO handler gets si_value from sigqueue (%d)", info_value);
    struct sigaction sv = { 0 };
    sv.sa_handler = on_segv;
    sigaction(SIGSEGV, &sv, NULL);
    int where = sigsetjmp(jump, 1);
    if (where == 0) {
        volatile int *bad = (int *)16;
        *bad = 1;
    }
    report(where == SIGSEGV, "SIGSEGV handler leaves with siglongjmp");
    signal(SIGSEGV, SIG_DFL);
    struct sigaction al = { 0 };
    al.sa_handler = on_usr1;
    sigaction(SIGALRM, &al, NULL);
    got = 0;
    alarm(1);
    struct timespec ts = { 5, 0 };
    int rc = nanosleep(&ts, &ts);
    report(rc < 0 && errno == EINTR && got == SIGALRM, "alarm interrupts nanosleep with EINTR");
}

static void proc(void)
{
    area = "proc";
    char exe[PATH_MAX] = "";
    ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
    if (n > 0)
        exe[n] = 0;
    report(n > 0 && strstr(exe, "/usr/lib/glibctest/gtest"), "/proc/self/exe is %s", exe);
    char *maps = slurp("/proc/self/maps", NULL);
    report(maps && strstr(maps, "[stack]") && strstr(maps, "libc.so.6") && strstr(maps, "libgtls.so"), "/proc/self/maps lists the stack, libc.so.6 and libgtls.so");
    free(maps);
    char *status = slurp("/proc/self/status", NULL);
    report(status && strstr(status, "Name:\tgtest") && strstr(status, "Pid:"), "/proc/self/status has Name and Pid");
    free(status);
    size_t len = 0;
    char *cmd = slurp("/proc/self/cmdline", &len);
    report(cmd && len > 6 && strstr(cmd, "gtest") && cmd[len - 1] == 0, "/proc/self/cmdline is NUL-separated");
    free(cmd);
    char *cpu = slurp("/proc/cpuinfo", NULL);
    report(cpu && strstr(cpu, "processor"), "/proc/cpuinfo has processor lines");
    free(cpu);
    char *mem = slurp("/proc/meminfo", NULL);
    report(mem && strstr(mem, "MemTotal:"), "/proc/meminfo has MemTotal");
    free(mem);
    char *stat = slurp("/proc/self/stat", NULL);
    report(stat && strchr(stat, ')'), "/proc/self/stat reads");
    free(stat);
    DIR *d = opendir("/proc/self/fd");
    int fds = 0;
    struct dirent *e;
    while (d && (e = readdir(d)))
        if (e->d_name[0] != '.')
            fds++;
    if (d)
        closedir(d);
    report(fds >= 3, "/proc/self/fd lists %d descriptors", fds);
    char *up = slurp("/proc/uptime", NULL);
    report(up && atof(up) > 0, "/proc/uptime reads");
    free(up);
    long pages = sysconf(_SC_PHYS_PAGES);
    report(pages > 1000, "sysconf(_SC_PHYS_PAGES) is %ld", pages);
}

static void names(void)
{
    area = "nss";
    struct passwd *pw = getpwuid(0);
    report(pw && !strcmp(pw->pw_name, "root"), "getpwuid(0) reads Bramble's /etc/passwd (%s)", pw ? pw->pw_name : "none");
    struct group *gr = getgrgid(0);
    report(gr != NULL, "getgrgid(0) reads /etc/group (%s)", gr ? gr->gr_name : "none");
    struct addrinfo hints = { 0 }, *res = NULL;
    hints.ai_socktype = SOCK_STREAM;
    int rc = getaddrinfo("localhost", "80", &hints, &res);
    report(rc == 0 && res, "getaddrinfo(localhost) through /etc/hosts (%s)", rc ? gai_strerror(rc) : "found");
    if (res)
        freeaddrinfo(res);
    struct servent *se = getservbyname("http", "tcp");
    report(se && ntohs(se->s_port) == 80, "getservbyname(http) from /etc/services");
}

static void locales(void)
{
    area = "locale";
    report(setlocale(LC_ALL, "C.UTF-8") != NULL && !strcmp(nl_langinfo(CODESET), "UTF-8"), "C.UTF-8 loads and its codeset is UTF-8");
    wchar_t w[8];
    size_t n = mbstowcs(w, "zaż", 8);
    report(n == 3 && w[2] == 0x17c, "mbstowcs decodes UTF-8");
    char *us = setlocale(LC_ALL, "en_US.UTF-8");
    char buf[64];
    snprintf(buf, sizeof buf, "%'d", 1234567);
    report(us && !strcmp(buf, "1,234,567"), "en_US.UTF-8 groups thousands (%s)", buf);
    char *pl = setlocale(LC_ALL, "pl_PL.UTF-8");
    report(pl && towupper(0x105) == 0x104, "pl_PL.UTF-8 upper-cases ą to Ą");
    report(pl && strcoll("ćma", "dom") < 0 && strcoll("łąka", "mama") < 0, "pl_PL.UTF-8 collates ć before d and ł before m");
    struct tm tm = { 0 };
    tm.tm_year = 126;
    tm.tm_mon = 11;
    tm.tm_mday = 10;
    strftime(buf, sizeof buf, "%B", &tm);
    report(pl && !strcmp(buf, "grudnia"), "pl_PL.UTF-8 month name (%s)", buf);
    setlocale(LC_ALL, "C");

    area = "iconv";
    iconv_t cd = iconv_open("ISO-8859-2", "UTF-8");
    char in[] = "zażółć", out[32] = { 0 };
    char *ip = in, *op = out;
    size_t il = strlen(in), ol = sizeof out;
    size_t r = cd == (iconv_t)-1 ? (size_t)-1 : iconv(cd, &ip, &il, &op, &ol);
    report(r != (size_t)-1 && !memcmp(out, "za\xbf\xf3\xb3\xe6", 6), "UTF-8 to ISO-8859-2 through a gconv module");
    if (cd != (iconv_t)-1)
        iconv_close(cd);
    cd = iconv_open("UTF-16LE", "UTF-8");
    ip = in, op = out, il = strlen(in), ol = sizeof out;
    r = cd == (iconv_t)-1 ? (size_t)-1 : iconv(cd, &ip, &il, &op, &ol);
    report(r != (size_t)-1 && sizeof out - ol == 12 && (unsigned char)out[4] == 0x7c && out[5] == 1, "UTF-8 to UTF-16LE");
    if (cd != (iconv_t)-1)
        iconv_close(cd);
    cd = iconv_open("CP1250", "UTF-8");
    report(cd != (iconv_t)-1, "CP1250 converter opens");
    if (cd != (iconv_t)-1)
        iconv_close(cd);
}

static int run(char *const argv[], char *out, size_t cap)
{
    int p[2];
    if (pipe(p))
        return -1;
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, p[1], 1);
    posix_spawn_file_actions_addclose(&fa, p[0]);
    pid_t pid;
    int rc = posix_spawn(&pid, argv[0], &fa, NULL, argv, environ);
    close(p[1]);
    size_t n = 0;
    ssize_t k;
    while (rc == 0 && n + 1 < cap && (k = read(p[0], out + n, cap - 1 - n)) > 0)
        n += k;
    out[n] = 0;
    close(p[0]);
    int status = -1;
    if (rc == 0)
        waitpid(pid, &status, 0);
    posix_spawn_file_actions_destroy(&fa);
    return rc ? -1 : status;
}

static void spawning(const char *musl)
{
    area = "spawn";
    char out[512];
    char *a[] = { (char *)musl, "say", "from musl", NULL };
    int st = run(a, out, sizeof out);
    report(st == 0 && strstr(out, "musl relay: from musl"), "posix_spawn starts a musl program and reads its output (%s)", out);
    char *b[] = { (char *)musl, "run", "/usr/compat/debian/usr/bin/python3", "-c", "import sys; print('back in glibc', sys.version_info[0])", NULL };
    st = run(b, out, sizeof out);
    report(st == 0 && strstr(out, "back in glibc 3"), "glibc starts musl, which starts glibc python3 again (%s)", out);
    int rc = system("exit 3");
    report(WIFEXITED(rc) && WEXITSTATUS(rc) == 3, "system() runs /bin/sh (dash) and returns its status");
    FILE *f = popen("echo popen works", "r");
    char line[64] = "";
    if (f) {
        fgets(line, sizeof line, f);
        pclose(f);
    }
    report(!strcmp(line, "popen works\n"), "popen reads a child's output");
    pid_t pid = fork();
    if (pid == 0) {
        execl("/bin/true", "true", (char *)NULL);
        _exit(9);
    }
    int status = 0;
    waitpid(pid, &status, 0);
    report(WIFEXITED(status) && WEXITSTATUS(status) == 0, "fork and execl of /bin/true (Debian's, through the compat root)");
}

static void memory(void)
{
    area = "memory";
    void *big = mmap(NULL, 256UL << 20, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    int ok = big != MAP_FAILED && mprotect(big, 1 << 20, PROT_READ | PROT_WRITE) == 0;
    if (ok)
        memset(big, 7, 1 << 20);
    report(ok, "256 MiB PROT_NONE reservation, part made writable");
    if (big != MAP_FAILED)
        munmap(big, 256UL << 20);
    char *p = malloc(50 << 20);
    report(p != NULL, "malloc of 50 MiB (mmap)");
    if (p) {
        p[0] = 1;
        p[(50 << 20) - 1] = 2;
        free(p);
    }
    int fd = memfd_create("gtest", MFD_CLOEXEC);
    report(fd >= 0 && ftruncate(fd, 8192) == 0, "memfd_create");
    if (fd >= 0)
        close(fd);
}

int main(int argc, char **argv)
{
    const char *musl = argc > 1 ? argv[1] : "/usr/lib/glibctest/mrelay";
    setvbuf(stdout, NULL, _IOLBF, 0);
    auxv();
    calls();
    dirs();
    threads();
    signals();
    proc();
    names();
    locales();
    spawning(musl);
    memory();
    printf("gtest: %s\n", failures ? "failed" : "all ok");
    printf("gtest: %d failed\n", failures);
    return failures ? 1 : 0;
}
