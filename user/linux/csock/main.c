#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

static int failures;

static void check(int ok, const char *what) {
    if (ok) {
        printf("%s ok\n", what);
    } else {
        printf("%s FAILED (errno %d %s)\n", what, errno, strerror(errno));
        failures++;
    }
}

static struct sockaddr_in at(const char *ip, int port) {
    struct sockaddr_in a;
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_port = htons(port);
    inet_pton(AF_INET, ip, &a.sin_addr);
    return a;
}

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int dial(const char *ip, int port) {
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct sockaddr_in a = at(ip, port);
    if (fd < 0 || connect(fd, (struct sockaddr *)&a, sizeof a) != 0) {
        if (fd >= 0) close(fd);
        return -1;
    }
    return fd;
}

static ssize_t read_all(int fd, char *buf, size_t cap) {
    size_t n = 0;
    ssize_t got;
    while (n < cap && (got = read(fd, buf + n, cap - n)) > 0) n += got;
    return got < 0 ? -1 : (ssize_t)n;
}

static void tcp_test(const char *ip, int port) {
    int fd = dial(ip, port);
    check(fd >= 0, "TCP connect");
    if (fd < 0) return;
    int one = 1;
    check(setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one) == 0, "setsockopt TCP_NODELAY");
    struct sockaddr_in me, peer;
    socklen_t ml = sizeof me, pl = sizeof peer;
    getsockname(fd, (struct sockaddr *)&me, &ml);
    getpeername(fd, (struct sockaddr *)&peer, &pl);
    check(ntohs(me.sin_port) != 0 && ntohs(peer.sin_port) == port, "getsockname and getpeername");
    const char *line = "echo hello from bramble\n";
    check(send(fd, line, strlen(line), 0) == (ssize_t)strlen(line), "TCP send");
    shutdown(fd, SHUT_WR);
    char buf[256] = {0};
    ssize_t n = read_all(fd, buf, sizeof buf - 1);
    check(n > 0 && strcmp(buf, "HELLO FROM BRAMBLE\n") == 0, "TCP reply and end of stream");
    close(fd);
    fd = dial(ip, port);
    const char *bulk = "bulk 300000\n";
    write(fd, bulk, strlen(bulk));
    static char big[300000];
    n = read_all(fd, big, sizeof big);
    int same = n == 300000;
    for (long i = 0; same && i < n; i++) same = big[i] == (char)('a' + i % 26);
    check(same, "300 KB over TCP");
    close(fd);
    fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    struct sockaddr_in a = at(ip, port);
    int r = connect(fd, (struct sockaddr *)&a, sizeof a);
    int inprogress = r == -1 && errno == EINPROGRESS;
    struct pollfd p = {fd, POLLOUT, 0};
    int ready = poll(&p, 1, 5000);
    int err = -1;
    socklen_t el = sizeof err;
    getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &el);
    check(inprogress && ready == 1 && (p.revents & POLLOUT) && err == 0, "non-blocking connect");
    char c;
    check(read(fd, &c, 1) == -1 && errno == EAGAIN, "non-blocking read gives EAGAIN");
    close(fd);
    check(dial(ip, 1) == -1 && errno == ECONNREFUSED, "connection refused");
}

static void udp_test(const char *ip, int port) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in a = at(ip, port);
    check(sendto(fd, "ping", 4, 0, (struct sockaddr *)&a, sizeof a) == 4, "UDP sendto");
    char buf[64] = {0};
    struct sockaddr_in from;
    socklen_t fl = sizeof from;
    struct pollfd p = {fd, POLLIN, 0};
    int ready = poll(&p, 1, 5000);
    ssize_t n = ready == 1 ? recvfrom(fd, buf, sizeof buf - 1, 0, (struct sockaddr *)&from, &fl) : -1;
    check(n == 4 && memcmp(buf, "pong", 4) == 0 && ntohs(from.sin_port) == port, "UDP reply");
    struct timeval tv = {0, 100000};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    long start = now_ms();
    n = recv(fd, buf, sizeof buf, 0);
    long took = now_ms() - start;
    check(n == -1 && errno == EAGAIN && took >= 90, "SO_RCVTIMEO");
    p.revents = 0;
    check(poll(&p, 1, 50) == 0, "poll times out");
    close(fd);
}

static void server_test(int port) {
    int s = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    int one = 1;
    setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in a = at("0.0.0.0", port), me;
    socklen_t ml = sizeof me;
    int ok = bind(s, (struct sockaddr *)&a, sizeof a) == 0 && listen(s, 4) == 0;
    getsockname(s, (struct sockaddr *)&me, &ml);
    check(ok && ntohs(me.sin_port) == port, "bind and listen");
    check(accept(s, NULL, NULL) == -1 && errno == EAGAIN, "accept with nothing waiting gives EAGAIN");
    printf("csock: listening on %d\n", port);
    struct pollfd p = {s, POLLIN, 0};
    int ready = poll(&p, 1, 30000);
    struct sockaddr_in peer;
    socklen_t pl = sizeof peer;
    int c = ready == 1 ? accept4(s, (struct sockaddr *)&peer, &pl, SOCK_CLOEXEC) : -1;
    check(c >= 0 && peer.sin_family == AF_INET && ntohs(peer.sin_port) != 0, "TCP accept");
    if (c < 0) {
        close(s);
        return;
    }
    char buf[128] = {0};
    size_t n = 0;
    while (n < sizeof buf - 1 && read(c, buf + n, 1) == 1 && buf[n] != '\n') n++;
    for (size_t i = 0; i < n; i++) buf[i] = buf[i] >= 'a' && buf[i] <= 'z' ? buf[i] - 32 : buf[i];
    buf[n] = '\n';
    check(n > 0 && write(c, buf, n + 1) == (ssize_t)(n + 1), "served a connection");
    close(c);
    close(s);
}

static void names_test(void) {
    struct addrinfo hints, *res = NULL;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    int r = getaddrinfo("localhost", "80", &hints, &res);
    char text[32] = "";
    if (r == 0) inet_ntop(AF_INET, &((struct sockaddr_in *)res->ai_addr)->sin_addr, text, sizeof text);
    check(r == 0 && strcmp(text, "127.0.0.1") == 0, "getaddrinfo reads /etc/hosts");
    if (res) freeaddrinfo(res);
    FILE *f = fopen("/etc/resolv.conf", "r");
    char line[128] = "";
    if (f) {
        fgets(line, sizeof line, f);
        fclose(f);
    }
    check(strncmp(line, "nameserver ", 11) == 0, "resolv.conf lists a nameserver");
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc < 4) {
        printf("usage: csock.app HOST TCP-PORT UDP-PORT\n");
        return 2;
    }
    names_test();
    tcp_test(argv[1], atoi(argv[2]));
    udp_test(argv[1], atoi(argv[3]));
    if (argc > 4) server_test(atoi(argv[4]));
    if (failures) {
        printf("csock: %d failed\n", failures);
        return 1;
    }
    printf("csock ok\n");
    return 0;
}
