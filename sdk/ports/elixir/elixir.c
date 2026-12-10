#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define ROOT "/usr/lib/elixir"

static char **out;
static int n;

static void add(char *a)
{
    out[n++] = a;
}

static void split(char *s)
{
    char *t;
    if (!s)
        return;
    s = strdup(s);
    for (t = strtok(s, " \t\n"); t; t = strtok(NULL, " \t\n"))
        add(t);
}

int main(int argc, char **argv)
{
    char *name = strrchr(argv[0], '/');
    char **args = calloc((size_t)argc + 8, sizeof *args);
    char **pre = calloc((size_t)argc * 2 + 8, sizeof *pre);
    char **copy = calloc((size_t)argc + 8, sizeof *copy);
    char *erl = strdup("");
    int nargs = 0, npre = 0, ncopy = 0, iex = 0, i;

    name = name ? name + 1 : argv[0];
    if (!strcmp(name, "iex")) {
        args[nargs++] = "--no-halt";
        args[nargs++] = "--erl";
        args[nargs++] = "-user elixir";
        args[nargs++] = "+iex";
    } else if (!strcmp(name, "elixirc")) {
        args[nargs++] = "+elixirc";
    } else if (!strcmp(name, "mix")) {
        args[nargs++] = ROOT "/bin/mix";
        setenv("MIX_OS_CONCURRENCY_LOCK", "0", 0);
    }
    for (i = 1; i < argc; i++)
        args[nargs++] = argv[i];
    if (nargs == 1 && !strcmp(args[0], "--short-version")) {
        puts(VERSION);
        return 0;
    }
    for (i = 0; i < nargs; i++) {
        char *a = args[i];
        int copied = 0;
        if (!strcmp(a, "+elixirc") || !strcmp(a, "-v") || !strcmp(a, "--no-halt") || !strcmp(a, "--color") || !strcmp(a, "--no-color")) {
            copied = 1;
        } else if (!strcmp(a, "+iex")) {
            copied = 1;
            iex = 1;
        } else if (!strcmp(a, "-e") || !strcmp(a, "-r") || !strcmp(a, "-pr") || !strcmp(a, "-pa") || !strcmp(a, "-pz") || !strcmp(a, "--eval") || !strcmp(a, "--remsh") || !strcmp(a, "--dot-iex") || !strcmp(a, "--dbg")) {
            copied = 2;
        } else if (!strcmp(a, "--rpc-eval")) {
            copied = 3;
        } else if (!strcmp(a, "--hidden")) {
            pre[npre++] = "-hidden";
            continue;
        } else if ((!strcmp(a, "--logger-otp-reports") || !strcmp(a, "--logger-sasl-reports")) && i + 1 < nargs) {
            if (!strcmp(args[i + 1], "true") || !strcmp(args[i + 1], "false")) {
                pre[npre++] = "-logger";
                pre[npre++] = a[9] == 'o' ? "handle_otp_reports" : "handle_sasl_reports";
                pre[npre++] = args[i + 1];
            }
            i++;
            continue;
        } else if (!strcmp(a, "--erl") && i + 1 < nargs) {
            size_t len = strlen(erl) + strlen(args[i + 1]) + 2;
            char *joined = malloc(len);
            snprintf(joined, len, "%s %s", erl, args[i + 1]);
            erl = joined;
            i++;
            continue;
        } else if ((!strcmp(a, "--cookie") || !strcmp(a, "--sname") || !strcmp(a, "--name") || !strcmp(a, "--erl-config") || !strcmp(a, "--vm-args") || !strcmp(a, "--boot")) && i + 1 < nargs) {
            pre[npre++] = !strcmp(a, "--cookie") ? "-setcookie" : !strcmp(a, "--erl-config") ? "-config" : !strcmp(a, "--vm-args") ? "-args_file" : a + 1;
            pre[npre++] = args[++i];
            continue;
        } else if (!strcmp(a, "--boot-var") && i + 2 < nargs) {
            pre[npre++] = "-boot_var";
            pre[npre++] = args[++i];
            pre[npre++] = args[++i];
            continue;
        } else {
            while (i < nargs)
                copy[ncopy++] = args[i++];
            break;
        }
        while (copied-- > 0 && i < nargs)
            copy[ncopy++] = args[i++];
        i--;
    }
    out = calloc((size_t)(npre + ncopy + 64), sizeof *out);
    add("erl");
    add("-noshell");
    add("-elixir_root");
    add(ROOT "/lib");
    add("-pa");
    add(ROOT "/lib/elixir/ebin");
    split(getenv("ELIXIR_ERL_OPTIONS"));
    if (!iex) {
        add("-s");
        add("elixir");
        add("start_cli");
    }
    split(erl);
    for (i = 0; i < npre; i++)
        add(pre[i]);
    add("-extra");
    for (i = 0; i < ncopy; i++)
        add(copy[i]);
    out[n] = NULL;
    execv("/usr/bin/erl", out);
    perror("erl");
    return 127;
}
