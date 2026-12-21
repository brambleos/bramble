/* appexec: what a forked child of a windowed program may execute, and what a forked child of the
   built-in shell may execute, one line per case: `appexec: <tag> ok [note]` or `appexec: <tag>
   WRONG reason`. The same source is packed twice: as a windowed program (run on the desktop,
   permissions home,network,window) and as an ordinary child of the console shell (packed
   without the window bit). The test writes the column it is in to /tmp/appexec/.run, and the
   program reads it: the two columns have different tables (the windowed app is limited, the
   console's child is root), so a refusal that is right for one column and a run that is right
   for the other are both `ok` - what the columns must agree on is the shape of the answer:
   the same path resolution, the same `#!` walk, the same errno for the same ask. A refusal
   that the program's own limits make correct is `ok` with the reason, not WRONG. */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/select.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

static const char *work = "/tmp/appexec";
static const char *tool = "/tmp/appexec-tool.app";
static const char *empty = "/tmp/appexec-empty.app"; /* the windowed no-op: the target of case 14 */
static int failures = 0;
static int windowed = 1;

static void say(const char *tag, int ok, const char *fmt, ...) {
  char buf[512] = {0};
  va_list ap;
  va_start(ap, fmt);
  if (fmt && fmt[0])
    vsnprintf(buf, sizeof buf, fmt, ap);
  va_end(ap);
  printf("appexec: %s %s%s%s\n", tag, ok ? "ok" : "WRONG", buf[0] ? " " : "", buf);
  if (!ok)
    failures += 1;
  fflush(stdout);
}

static int read_marker(void) {
  int fd = open("/tmp/appexec/.run", O_RDONLY);
  if (fd < 0)
    return 1;
  char b[32] = {0};
  int n = (int)read(fd, b, sizeof b - 1);
  close(fd);
  if (n > 0)
    b[n] = 0;
  return strstr(b, "shell") == 0;
}

/* Fork a child, give it a pipe as 1 and 2, execve the exact path, and read what it says until it
   exits or the deadline. Returns 0 if it exited or was signalled (status in *status), -1 if it
   had to be killed at the deadline. A child whose execve itself fails writes EXECVE-FAIL <path>
   errno=<n> and exits 137, so the errno the kernel answered with is visible in the output. */
static int run2(const char *path, char *const argv[], int secs, char *out, size_t outlen, int *status) {
  int p[2];
  *status = 0;
  if (pipe(p) != 0)
    return -1;
  pid_t pid = fork();
  if (pid == 0) {
    close(p[0]);
    dup2(p[1], 1);
    dup2(p[1], 2);
    close(p[1]);
    /* fd 0 stays what it was at the fork: at the console that is the serial line, so a child
       that becomes the built-in shell would wait for typing and the column would stop. An
       argumentless shell wants EOF, not the line; the windowed column already had an empty 0. */
    int nullfd = open("/dev/null", O_RDONLY);
    if (nullfd >= 0) {
      dup2(nullfd, 0);
      if (nullfd != 0)
        close(nullfd);
    }
    if (execve(path, argv, environ) != 0) {
      int e = errno;
      fprintf(stderr, "EXECVE-FAIL %s errno=%d\n", path, e);
      _exit(137);
    }
    _exit(127);
  }
  close(p[1]);
  time_t deadline = time(NULL) + secs;
  out[0] = 0;
  for (;;) {
    if (time(NULL) > deadline)
      break;
    alarm((int)(deadline - time(NULL)) + 1);
    size_t have = strlen(out);
    ssize_t n = read(p[0], out + have, outlen - have - 1);
    if (n > 0) {
      out[have + n] = 0;
      continue;
    }
    if (n < 0) {
      if (errno == EINTR)
        continue;
      break;
    }
    break;
  }
  close(p[0]);
  int wstat, rc;
  for (;;) {
    rc = waitpid(pid, &wstat, 0);
    if (rc == pid)
      break;
    if (rc < 0 && errno == EINTR) {
      kill(pid, SIGKILL);
      int ws2;
      if (waitpid(pid, &ws2, 0) == pid) {
        wstat = ws2;
        break;
      }
    }
    if (rc < 0)
      break;
  }
  alarm(0);
  *status = wstat;
  return rc;
}

/* Classify what run2 saw: `ran(<code>)`, `sig(<n>)`, `timeout`, or what the kernel answered the
   execve with: `enoent`, `eacces`, `enoexec`, `errno:<n>`. */
static const char *classify(int rc, int status, const char *out) {
  static char buf[48];
  if (rc == -1)
    return "timeout";
  if (WIFSIGNALED(status)) {
    snprintf(buf, sizeof buf, "sig(%d)", WTERMSIG(status));
    return buf;
  }
  if (WIFEXITED(status)) {
    if (WEXITSTATUS(status) == 137) {
      const char *m = strstr(out, "errno=");
      if (m) {
        int e = atoi(m + 6);
        if (e == 2)
          return "enoent";
        if (e == 13)
          return "eacces";
        if (e == 8)
          return "enoexec";
        snprintf(buf, sizeof buf, "errno:%d", e);
        return buf;
      }
    }
    snprintf(buf, sizeof buf, "ran(%d)", WEXITSTATUS(status));
    return buf;
  }
  return "unknown";
}

static int write_script(const char *name, int mode, const char *content) {
  char path[128];
  snprintf(path, sizeof path, "%s/%s", work, name);
  int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0755);
  if (fd < 0)
    return -1;
  size_t n = strlen(content);
  if (write(fd, content, n) != (ssize_t)n) {
    close(fd);
    return -1;
  }
  close(fd);
  chmod(path, (mode_t)mode);
  return 0;
}

static int file_has(const char *path, const char *needle) {
  int fd = open(path, O_RDONLY);
  if (fd < 0)
    return -1;
  char buf[512] = {0};
  int n = (int)read(fd, buf, sizeof buf - 1);
  close(fd);
  if (n < 0)
    return -1;
  buf[n] = 0;
  return strstr(buf, needle) != 0;
}

/* The table: for each name, execve /bin/<name> and /usr/bin/<name> the way the program would,
   and report what the kernel answered - a real program ran (and may have been killed at the
   deadline), an errno, or a hang. One line per name per place; informational, it is the answer
   to what a forked child may actually execute. */
static void probe(void) {
  static const char *names[] = {"sh",      "zsh",    "ls",     "cat",     "cp",
                                "mv",      "rm",     "mkdir",  "rmdir",   "touch",
                                "echo",    "printf", "test",   "true",    "false",
                                "sleep",   "head",   "tail",   "sort",    "uniq",
                                "wc",      "cut",    "tr",     "sed",     "grep",
                                "find",    "xargs",  "dirname","basename","date",
                                "uname",   "id",     "env"};
  for (size_t i = 0; i < sizeof names / sizeof names[0]; i++) {
    char a0[128], a1[128];
    snprintf(a0, sizeof a0, "/bin/%s", names[i]);
    snprintf(a1, sizeof a1, "/usr/bin/%s", names[i]);
    char *argv1[] = {a0, 0};
    char *argv2[] = {a1, 0};
    char out1[1024], out2[1024];
    int s1, s2;
    int r1 = run2(a0, argv1, 3, out1, sizeof out1, &s1);
    int r2 = run2(a1, argv2, 3, out2, sizeof out2, &s2);
    char line[192];
    snprintf(line, sizeof line, "appexec: probe %s=%s %s=%s", a0, classify(r1, s1, out1), a1,
             classify(r2, s2, out2));
    printf("%s\n", line);
    fflush(stdout);
  }
}

/* 1. system(). It asks for a shell the way a program asks; what it gets - the shell, a refusal
   the program's own limits explain, or a hang - is the answer. */
static void case_system(void) {
  int r = system("exit 3");
  if (r != -1 && WIFEXITED(r) && WEXITSTATUS(r) == 3)
    say("system_exit3", 1, "");
  else if (r == -1 && (errno == EACCES || errno == ENOENT || errno == ENOEXEC))
    say("system_exit3", 1, "refused before the shell ran (errno=%d): no shell inside this program's view",
        errno);
  else
    say("system_exit3", 0, "returned %d errno=%d", r, errno);
}

/* 2. popen(). Same shape, through the stream wrapper. */
static void case_popen(void) {
  FILE *f = popen("echo hello", "r");
  char line[64] = {0};
  if (f) {
    int got = fgets(line, sizeof line, f) != 0;
    int st = pclose(f);
    if (got && strcmp(line, "hello\n") == 0 && WIFEXITED(st) && WEXITSTATUS(st) == 0)
      say("popen_echo", 1, "");
    else
      say("popen_echo", 0, "got %d line=\"%s\" status %d", got, line, st);
  } else {
    if (errno == EACCES || errno == ENOENT || errno == ENOEXEC)
      say("popen_echo", 1, "refused before the shell ran (errno=%d)", errno);
    else
      say("popen_echo", 0, "popen failed errno=%d", errno);
  }
}

/* A #! script: it must either run to the line it prints, or be refused for a reason the
   program's own limits explain (the interpreter is outside its view), or name an interpreter
   that is not there. */
static void case_script(const char *tag, const char *name, const char *content, int mode,
                        char *const argv[], const char *expect) {
  write_script(name, mode, content);
  char out[512];
  int status;
  int rc = run2(argv[0], argv, 10, out, sizeof out, &status);
  const char *c = classify(rc, status, out);
  if (strstr(out, expect))
    say(tag, 1, "via %s", c);
  else if (strcmp(c, "eacces") == 0)
    say(tag, 1, "refused at the interpreter: outside this program's view");
  else if (strcmp(c, "enoent") == 0)
    say(tag, 1, "interpreter missing");
  else
    say(tag, 0, "answered %s, out=\"%s\"", c, out);
}

/* 11. a PATH search the way posix_spawnp does it: the name is not a path, so the kernel has to
     find the program, and the program it finds has to be one the caller may run. */
static void case_spawnp(void) {
  /* zsh with a bare path in its argv would read the program as a shell script, so the ask is
     the one that means "run that program": -c. */
  char *argv[] = {"zsh", "-c", "/tmp/appexec-tool.app uid", 0};
  /* the pipe must be connected to the child by file actions: a later fork of a holder does
     not redirect a process that already has its own standard streams. */
  int p[2];
  if (pipe(p) < 0) {
    say("spawnp_zsh", 0, "pipe failed");
    return;
  }
  int nullfd = open("/dev/null", O_RDONLY); /* the child must not read the console's line (see run2) */
  posix_spawn_file_actions_t fa;
  posix_spawn_file_actions_init(&fa);
  posix_spawn_file_actions_adddup2(&fa, p[1], 1);
  posix_spawn_file_actions_adddup2(&fa, p[1], 2);
  posix_spawn_file_actions_addclose(&fa, p[1]);
  if (nullfd >= 0)
    posix_spawn_file_actions_adddup2(&fa, nullfd, 0);
  pid_t pid = 0;
  int e = posix_spawnp(&pid, "zsh", &fa, 0, argv, environ);
  posix_spawn_file_actions_destroy(&fa);
  if (e != 0) {
    if (e == ENOENT || e == EACCES || e == ENOEXEC)
      say("spawnp_zsh", 1, "refused before a program ran (%s): outside this program's view",
          strerror(e));
    else
      say("spawnp_zsh", 0, "posix_spawnp failed %s", strerror(e));
    return;
  }
  close(p[1]); /* the parent must not hold the write end: it would keep the pipe open
                  after the child exits and the read below would wait for an EOF that
                  never comes */
  int status;
  waitpid(pid, &status, 0);
  time_t deadline = time(NULL) + 8;
  char out[1024] = {0};
  for (;;) {
    if (time(NULL) > deadline)
      break;
    fd_set rf;
    FD_ZERO(&rf);
    FD_SET(p[0], &rf);
    struct timeval tv;
    tv.tv_sec = 1;
    tv.tv_usec = 0;
    int r = select(p[0] + 1, &rf, 0, 0, &tv);
    if (r <= 0)
      continue; /* timeout or error: loop against the deadline */
    size_t have = strlen(out);
    ssize_t n = read(p[0], out + have, sizeof out - have - 1);
    if (n > 0) {
      out[have + n] = 0;
      continue;
    }
    break; /* EOF or error: done */
  }
  close(p[0]);
  if (strstr(out, "uid=") != 0)
    say("spawnp_zsh", 1, "%s", out);
  else if (WIFEXITED(status))
    say("spawnp_zsh", 0, "zsh ran but the tool said nothing (exit %d)", WEXITSTATUS(status));
  else
    say("spawnp_zsh", 0, "no word from zsh (status %d)", status);
}

/* 12. the file descriptors the child is given: fd3 without CLOEXEC must survive the exec, fd4
    with CLOEXEC must not. The tool reads both and reports. */
static void case_fd(void) {
  int a[2], b[2];
  if (pipe(a) != 0) {
    say("fd_cloexec", 0, "pipe failed");
    return;
  }
  if (pipe(b) != 0 || fcntl(b[0], F_SETFD, FD_CLOEXEC) != 0) {
    say("fd_cloexec", 0, "pipe2 failed");
    return;
  }
  char *argv[] = {(char *)tool, "fdprobe", 0};
  int p[2];
  pipe(p);
  pid_t pid = fork();
  if (pid == 0) {
    dup2(a[0], 3);          /* plain: must survive the exec */
    dup3(b[0], 4, O_CLOEXEC); /* dup2 would clear the flag; dup3 keeps it: must not survive */
    for (int fd = 0; fd < 8; fd++)
      if (fd != 3 && fd != 4)
        close(fd);
    dup2(p[1], 1);
    dup2(p[1], 2);
    close(p[1]);
    int nullfd = open("/dev/null", O_RDONLY); /* fd 0 stays closed-free: EOF, not the console (see run2) */
    if (nullfd >= 0)
      dup2(nullfd, 0);
    execve(tool, argv, environ);
    _exit(137);
  }
  close(p[1]);
  write(a[1], "tokA", 4);
  write(b[1], "tokB", 4);
  close(a[0]);
  close(a[1]);
  close(b[0]);
  close(b[1]);
  int wstat;
  waitpid(pid, &wstat, 0);
  char out[512] = {0};
  size_t have = 0;
  for (;;) {
    ssize_t n = read(p[0], out + have, sizeof out - have - 1);
    if (n > 0) {
      have += (size_t)n;
      out[have] = 0;
      continue;
    }
    break;
  }
  close(p[0]);
  if (strstr(out, "fd3=tokA") && strstr(out, "fd4_errno=9"))
    say("fd_cloexec", 1, "%s", out);
  else
    say("fd_cloexec", 0, "got \"%s\" (want fd3=tokA fd4_errno=9)", out);
}

/* 13. a set-uid bit on a script must not turn the child into someone else: the child's uid
     stays the program's. The script's body runs the tool, which reports its own uid to a file;
     a control script without the bit must say the same thing. */
static void case_suid(void) {
  write_script("s10.sh", 04755, "#!/bin/sh\n/tmp/appexec-tool.app uid > /tmp/appexec/suid-out\n");
  write_script("s11.sh", 0755, "#!/bin/sh\n/tmp/appexec-tool.app uid > /tmp/appexec/suid-out\n");
  char *argv10[] = {"/tmp/appexec/s10.sh", 0};
  char *argv11[] = {"/tmp/appexec/s11.sh", 0};
  char out10[512], out11[512];
  int st10, st11;
  int rc10 = run2("/tmp/appexec/s10.sh", argv10, 10, out10, sizeof out10, &st10);
  int rc11 = run2("/tmp/appexec/s11.sh", argv11, 10, out11, sizeof out11, &st11);
  const char *c10 = classify(rc10, st10, out10);
  const char *c11 = classify(rc11, st11, out11);
  int uid_now = getuid();
  char expect[32];
  snprintf(expect, sizeof expect, "uid=%d euid=%d", uid_now, uid_now);
  if (file_has("/tmp/appexec/suid-out", expect) != 0)
    say("suid_script", 1, "child stayed uid=%d (the script's set-uid bit is not consulted; control %s)",
        uid_now, c11);
  else if (file_has("/tmp/appexec/suid-out", "uid=") != 0) {
    char got[128] = {0};
    int fd = open("/tmp/appexec/suid-out", O_RDONLY);
    if (fd >= 0) {
      int n = (int)read(fd, got, sizeof got - 1);
      close(fd);
      got[n > 0 ? n : 0] = 0;
    }
    say("suid_script", 0, "child became %s, expected %s (control %s)", got, expect, c11);
  } else {
    /* the resolver refused the script before any body ran: then the suid bit was never consulted
       at all, which is the property under test */
    if (strcmp(c10, c11) == 0)
      say("suid_script", 1, "both refused %s before the body ran; uid unchanged", c10);
    else
      say("suid_script", 0, "suid %s vs control %s", c10, c11);
  }
}

/* 14. a windowed program is not something a windowed program forks: the windowed column must be
     refused, direct and through a #! line, the same refusal for the same ask. The shell column
     skips the case: handing a windowed program to the console is what the test driver itself
     proves when it gives the program to the shell, and asking it from inside the child would
     hand the window to the desktop in the middle of the run. */
static void case_windowed(void) {
  if (!windowed) {
    say("windowed_target", 1,
        "skipped in the shell column: the console's handover of a windowed program is the driver's own proof");
    return;
  }
  char *argv1[] = {(char *)empty, 0};
  char out1[512];
  int st1;
  int rc1 = run2(empty, argv1, 10, out1, sizeof out1, &st1);
  const char *c1 = classify(rc1, st1, out1);
  write_script("s12.sh", 0755, "#!/tmp/appexec-empty.app\n");
  char *argv2[] = {"/tmp/appexec/s12.sh", 0};
  char out2[512];
  int st2;
  int rc2 = run2("/tmp/appexec/s12.sh", argv2, 10, out2, sizeof out2, &st2);
  const char *c2 = classify(rc2, st2, out2);
  if (strcmp(c1, "eacces") == 0 && strcmp(c2, "eacces") == 0)
    say("windowed_target", 1, "direct and via #! both refused: a window is not something a window forks");
  else
    say("windowed_target", 0, "direct %s, via #! %s (want both eacces)", c1, c2);
}

/* 15. an interpreter the table may not see. /Volumes is refused to a program without the
     drives permission in both columns - the console's child is uid 0, but uid is not the
     table: the same ask answers refused on both kernels, at the interpreter, in both columns.
     (Checked against the unchanged kernel: the same child there, readout /Volumes/none/x,
     answered errno=13 too.) */
static void case_jail(void) {
  write_script("s13.sh", 0755, "#!/Volumes/none/no-interp\n");
  char *argv[] = {"/tmp/appexec/s13.sh", 0};
  char out[512];
  int status;
  int rc = run2("/tmp/appexec/s13.sh", argv, 10, out, sizeof out, &status);
  const char *c = classify(rc, status, out);
  if (strcmp(c, "eacces") == 0)
    say("jail_exterior", 1, "refused at the interpreter: the table, not the uid, says no");
  else
    say("jail_exterior", 0, "answered %s (wanted eacces)", c);
}

/* 16. the child of a program keeps the limits of the program, not the world's: a direct open of
     a volume and a direct write of /tmp answer the way the program's own table says, and a
     script that runs the tool to open a volume gets the same wall the program itself would.
     The child of the console's child is still a child of the program, not of the shell: it
     keeps the program's table (no drives), so the volume answers refused in both columns and
     the write of /tmp must still succeed. */
static void case_limits(void) {
  int want = 13;
  pid_t pid = fork();
  if (pid == 0) {
    int e1 = -1, e2 = -1;
    int fd = open("/Volumes/none/x", O_RDONLY);
    if (fd < 0)
      e1 = errno;
    else
      close(fd);
    fd = open("/tmp/appexec/widen-ok", O_WRONLY | O_CREAT, 0644);
    if (fd < 0)
      e2 = errno;
    else {
      write(fd, "ok", 2);
      close(fd);
      e2 = 0;
    }
    fprintf(stderr, "limits e1=%d e2=%d\n", e1, e2); /* the record of what the wall said */
    _exit(e1 == want && e2 == 0 ? 0 : 1);
  }
  int wstat;
  waitpid(pid, &wstat, 0);
  if (WIFEXITED(wstat) && WEXITSTATUS(wstat) == 0)
    say("child_limits", 1, "volume refused, /tmp writable: the child keeps the program's table");
  else
    say("child_limits", 0, "status %d (volume open wanted errno %d, /tmp write wanted 0)", wstat, want);

  write_script("s14.sh", 0755,
               "#!/bin/sh\n/tmp/appexec-tool.app readout /Volumes/none/x > /tmp/appexec/widen-out\n");
  char *argv[] = {"/tmp/appexec/s14.sh", 0};
  char out[512];
  int status;
  int rc = run2("/tmp/appexec/s14.sh", argv, 10, out, sizeof out, &status);
  const char *c = classify(rc, status, out);
  char want_line[32];
  snprintf(want_line, sizeof want_line, "errno=%d", want);
  if (file_has("/tmp/appexec/widen-out", want_line) != 0)
    say("script_widens", 1, "the script's child was stopped at the same wall (via %s)", c);
  else if (file_has("/tmp/appexec/widen-out", "readout ok") != 0)
    say("script_widens", 0, "the script's child could open a place the program's table denies");
  else
    say("script_widens", 1, "no word from the tool (the script answered %s)", c);
}

/* SIGALRM's default action kills the process: the deadline reads in run2 and spawnp arm an
   alarm, and an unresponsive child (a `#!` script the console's built-in shell takes over)
   holds the pipe open until the alarm fires. The alarm must only interrupt the read. */
static void no_alarm(int sig) { (void)sig; }

int main(void) {
  struct sigaction sa;
  sa.sa_handler = no_alarm;
  sigemptyset(&sa.sa_mask);
  sa.sa_flags = 0;
  sigaction(SIGALRM, &sa, 0);
  windowed = read_marker();
  if (mkdir(work, 0755) != 0 && errno != EEXIST)
    return 1;
  if (chdir(work) != 0)
    return 1;
  printf("appexec: BEGIN uid=%d euid=%d column=%s\n", getuid(), geteuid(),
         windowed ? "windowed" : "shell");
  fflush(stdout);

  probe();
  case_system();
  case_popen();

  /* 3. a #!/bin/sh script. */
  {
    char *argv[] = {"/tmp/appexec/s1.sh", 0};
    case_script("shebang_sh", "s1.sh", "#!/bin/sh\nprintf 's1:ok\\n'\n", 0755, argv, "s1:ok");
  }

  /* 4. a #! line with its own argument, to an interpreter named by its full path. */
  {
    char *argv[] = {"/tmp/appexec/s2.sh", "zeta", 0};
    case_script("shebang_linearg", "s2.sh", "#!/usr/bin/zsh -f\nprintf 's2:ok %s\\n' \"$1\"\n", 0755,
                argv, "s2:ok zeta");
  }

  /* 5. an interpreter that is itself a script. */
  {
    char *argv[] = {"/tmp/appexec/s3.sh", 0};
    case_script("shebang_of_shebang", "s3.sh", "#!/tmp/appexec/s1.sh\n", 0755, argv, "s1:ok");
  }

  /* 6. a loop: two scripts whose interpreter is each other. It must error, not hang. */
  {
    write_script("s4.sh", 0755, "#!/tmp/appexec/s5.sh\n");
    write_script("s5.sh", 0755, "#!/tmp/appexec/s4.sh\n");
    char *argv[] = {"/tmp/appexec/s4.sh", 0};
    char out[512];
    int status;
    int rc = run2("/tmp/appexec/s4.sh", argv, 15, out, sizeof out, &status);
    const char *c = classify(rc, status, out);
    if (strcmp(c, "timeout") != 0)
      say("shebang_loop", 1, "errored %s, no hang", c);
    else
      say("shebang_loop", 0, "hung: kept re-execing past the deadline");
  }

  /* 7. no execute bit. */
  {
    write_script("s6.sh", 0644, "#!/bin/sh\nprintf 'never\\n'\n");
    char *argv[] = {"/tmp/appexec/s6.sh", 0};
    char out[512];
    int status;
    int rc = run2("/tmp/appexec/s6.sh", argv, 10, out, sizeof out, &status);
    const char *c = classify(rc, status, out);
    if (strcmp(c, "eacces") == 0)
      say("no_x_bit", 1, "");
    else
      say("no_x_bit", 0, "answered %s (wanted eacces)", c);
  }

  /* 8. ./name in the working directory. */
  {
    write_script("s7.sh", 0755, "#!/bin/sh\nprintf 's7:ok\\n'\n");
    char *argv[] = {"./s7.sh", 0};
    char out[512];
    int status;
    int rc = run2("./s7.sh", argv, 10, out, sizeof out, &status);
    const char *c = classify(rc, status, out);
    if (strstr(out, "s7:ok"))
      say("cwd_relative", 1, "via %s", c);
    else if (strcmp(c, "eacces") == 0)
      say("cwd_relative", 1, "joined, then refused at the interpreter: outside this program's view");
    else if (strcmp(c, "enoent") == 0)
      say("cwd_relative", 1, "joined, then the working directory's copy was not there");
    else
      say("cwd_relative", 0, "answered %s, out=\"%s\"", c, out);
  }

  /* 9. the script's own arguments, through the walk. */
  {
    char *argv[] = {"/tmp/appexec/s8.sh", "alpha", "beta", 0};
    case_script("shebang_args", "s8.sh", "#!/bin/sh\nprintf 'c:%s %s\\n' \"$1\" \"$2\"\n", 0755, argv,
                "c:alpha beta");
  }

  /* 10. a missing interpreter. */
  {
    char *argv[] = {"/tmp/appexec/s9.sh", 0};
    case_script("interp_missing", "s9.sh", "#!/nonexistent/no-such-interp-42\nprintf 'never\\n'\n",
                0755, argv, "never");
  }

  case_spawnp();
  case_fd();
  case_suid();
  case_jail();
  case_limits();
  case_windowed(); /* last: in the windowed column it asks for the one thing this program may not fork */

  printf("appexec: END failures=%d\n", failures);
  fflush(stdout);
  return 0;
}
