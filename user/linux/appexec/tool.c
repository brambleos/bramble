/* appexec-tool: the little program the appexec cases run. `fdprobe` reads file descriptor 3 (the
   one given without CLOEXEC) and 4 (the one given with it) and reports what it got; `uid`
   reports its own user ids; `readout PATH` reports the errno of trying to open a file. Packed
   without the window bit, so a windowed program may fork it. */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
  if (argc > 1 && !strcmp(argv[1], "fdprobe")) {
    char buf[16] = {0};
    int n = (int)read(3, buf, sizeof buf - 1);
    int e3 = n < 0 ? errno : 0;
    char buf2[16] = {0};
    int n2 = (int)read(4, buf2, sizeof buf2 - 1);
    int e4 = n2 < 0 ? errno : 0;
    printf("fd3=%s fd4_errno=%d fd4_read=%d\n", n >= 0 ? buf : "none", e4, n2);
    (void)e3;
    return n >= 0 && n2 < 0 ? 0 : 1;
  }
  if (argc > 1 && !strcmp(argv[1], "uid")) {
    printf("uid=%u euid=%u\n", getuid(), geteuid());
    return 0;
  }
  if (argc > 2 && !strcmp(argv[1], "readout")) {
    int fd = open(argv[2], O_RDONLY);
    if (fd < 0)
      printf("readout errno=%d\n", errno);
    else
      printf("readout ok\n");
    return 0;
  }
  printf("appexec-tool ok\n");
  return 0;
}
