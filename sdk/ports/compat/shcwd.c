#include <limits.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static char bramble_dir[PATH_MAX];
static char bramble_line[65536];
static char bramble_probe[PATH_MAX];
static char *bramble_argv[256];
static size_t bramble_used;

static int bramble_add(const char *s, size_t n)
{
    if (bramble_used + n + 1 > sizeof bramble_line)
        return 0;
    memcpy(bramble_line + bramble_used, s, n);
    bramble_used += n;
    bramble_line[bramble_used] = 0;
    return 1;
}

static int bramble_quoted(const char *s)
{
    if (!bramble_add("'", 1))
        return 0;
    for (; *s; s++)
        if (!(*s == '\'' ? bramble_add("'\\''", 4) : bramble_add(s, 1)))
            return 0;
    return bramble_add("'", 1);
}

static int bramble_exists(const char *dir, const char *name, const char *suffix)
{
    struct stat st;
    size_t a = strlen(dir), b = strlen(name), c = strlen(suffix);
    if (a + b + c + 1 > sizeof bramble_probe)
        return 1;
    memcpy(bramble_probe, dir, a);
    memcpy(bramble_probe + a, name, b);
    memcpy(bramble_probe + a + b, suffix, c + 1);
    return stat(bramble_probe, &st) == 0;
}

static int bramble_builtin(const char *path)
{
    const char *name = path + 5;
    if (strncmp(path, "/bin/", 5) || !*name || strchr(name, '/') || !strcmp(name, "sh"))
        return 0;
    return !bramble_exists("/usr/bin/", name, "") && !bramble_exists("/Packages/", name, ".app")
        && !bramble_exists("/Applications/", name, ".app");
}

int execve(const char *path, char *const argv[], char *const envp[])
{
    size_t count = 0, i;
    int builtin, shell;
    if (!path || !argv || !argv[0])
        return syscall(SYS_execve, path, argv, envp);
    shell = !strcmp(path, "/bin/sh") && argv[1] && !strcmp(argv[1], "-c") && argv[2];
    builtin = !shell && bramble_builtin(path);
    if ((!shell && !builtin) || !getcwd(bramble_dir, sizeof bramble_dir))
        return syscall(SYS_execve, path, argv, envp);
    while (argv[count])
        count++;
    bramble_used = 0;
    if (count >= sizeof bramble_argv / sizeof *bramble_argv || !bramble_add("cd ", 3) || !bramble_quoted(bramble_dir)
        || !bramble_add(" && ", 4))
        return syscall(SYS_execve, path, argv, envp);
    if (builtin) {
        if (!bramble_add(path + 5, strlen(path + 5)))
            return syscall(SYS_execve, path, argv, envp);
        for (i = 1; i < count; i++)
            if (!bramble_add(" ", 1) || !bramble_quoted(argv[i]))
                return syscall(SYS_execve, path, argv, envp);
        bramble_argv[0] = "sh";
        bramble_argv[1] = "-c";
        bramble_argv[2] = bramble_line;
        bramble_argv[3] = 0;
        return syscall(SYS_execve, "/bin/sh", bramble_argv, envp);
    }
    if (!bramble_add(argv[2], strlen(argv[2])))
        return syscall(SYS_execve, path, argv, envp);
    for (i = 0; i < count; i++)
        bramble_argv[i] = argv[i];
    bramble_argv[2] = bramble_line;
    bramble_argv[count] = 0;
    return syscall(SYS_execve, path, bramble_argv, envp);
}
