#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>
int main(void)
{
    size_t big = 1 << 20;
    char *a = malloc(big), *b = malloc(big);
    memset(a, 'a', big); memset(b, 'b', big);
    int fd = open("/tmp/w1", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    ssize_t n = write(fd, a, big);
    printf("write 1 MiB -> %ld errno=%d\n", (long)n, errno);
    struct iovec v[2] = { { a, big }, { b, big } };
    n = writev(fd, v, 2);
    printf("writev 2 MiB -> %ld errno=%d\n", (long)n, errno);
    n = pwrite(fd, b, big, 5 << 20);
    printf("pwrite 1 MiB at 5 MiB -> %ld errno=%d\n", (long)n, errno);
    struct stat st; fstat(fd, &st);
    printf("size %ld (want %d)\n", (long)st.st_size, 6 << 20);
    close(fd);
    fd = open("/tmp/w1", O_RDONLY);
    char *c = malloc(7 << 20);
    n = read(fd, c, 7 << 20);
    printf("read back %ld\n", (long)n);
    return 0;
}
