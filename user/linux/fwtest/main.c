#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define MAX_SOCKETS 16
#define LIFETIME 180

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int open_socket(int type, int port) {
    int fd = socket(AF_INET6, type, 0);
    if (fd < 0) return -1;
    int off = 0, on = 1;
    setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &off, sizeof off);
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof on);
    struct sockaddr_in6 a;
    memset(&a, 0, sizeof a);
    a.sin6_family = AF_INET6;
    a.sin6_port = htons(port);
    a.sin6_addr = in6addr_any;
    if (bind(fd, (struct sockaddr *)&a, sizeof a) != 0 || (type == SOCK_STREAM && listen(fd, 8) != 0)) {
        close(fd);
        return -1;
    }
    return fd;
}

static int serve(int argc, char **argv) {
    struct pollfd fds[MAX_SOCKETS];
    int ports[MAX_SOCKETS], stream[MAX_SOCKETS], n = 0, udp = 0;
    char said[256] = "";
    for (int i = 2; i < argc && n < MAX_SOCKETS; i++) {
        if (strcmp(argv[i], "-u") == 0) {
            udp = 1;
            strcat(said, " udp");
            continue;
        }
        if (strcmp(argv[i], "-t") == 0) {
            udp = 0;
            strcat(said, " tcp");
            continue;
        }
        int port = atoi(argv[i]);
        int fd = open_socket(udp ? SOCK_DGRAM : SOCK_STREAM, port);
        if (fd < 0) {
            printf("fwtest: port %d: %s\n", port, strerror(errno));
            return 1;
        }
        fds[n] = (struct pollfd){fd, POLLIN, 0};
        ports[n] = port;
        stream[n] = !udp;
        n++;
        snprintf(said + strlen(said), sizeof said - strlen(said), " %d", port);
    }
    if (n == 0) return 2;
    int ready[2];
    if (pipe(ready) != 0) return 1;
    pid_t pid = fork();
    if (pid < 0) {
        printf("fwtest: fork: %s\n", strerror(errno));
        return 1;
    }
    if (pid > 0) {
        close(ready[1]);
        char c = 0;
        if (read(ready[0], &c, 1) != 1) return 1;
        printf("fwtest: serving%s\n", said);
        return 0;
    }
    close(ready[0]);
    setsid();
    signal(SIGPIPE, SIG_IGN);
    int null = open("/dev/null", O_RDWR);
    if (null >= 0) {
        dup2(null, 0);
        dup2(null, 1);
        dup2(null, 2);
    }
    write(ready[1], "r", 1);
    close(ready[1]);
    long end = now_ms() + LIFETIME * 1000L;
    while (now_ms() < end) {
        if (poll(fds, n, 1000) <= 0) continue;
        for (int i = 0; i < n; i++) {
            if (!(fds[i].revents & POLLIN)) continue;
            char line[64];
            int len = snprintf(line, sizeof line, "fwtest %d\n", ports[i]);
            if (stream[i]) {
                int c = accept(fds[i].fd, NULL, NULL);
                if (c >= 0) {
                    write(c, line, len);
                    close(c);
                }
            } else {
                char buf[512];
                struct sockaddr_in6 from;
                socklen_t fl = sizeof from;
                if (recvfrom(fds[i].fd, buf, sizeof buf, 0, (struct sockaddr *)&from, &fl) >= 0) sendto(fds[i].fd, line, len, 0, (struct sockaddr *)&from, fl);
            }
        }
    }
    return 0;
}

static struct addrinfo *find(const char *host, const char *port, int type) {
    struct addrinfo hints, *ai = NULL;
    memset(&hints, 0, sizeof hints);
    hints.ai_socktype = type;
    hints.ai_flags = AI_NUMERICHOST;
    int e = getaddrinfo(host, port, &hints, &ai);
    if (e) {
        printf("fwtest: %s: %s\n", host, gai_strerror(e));
        return NULL;
    }
    return ai;
}

static int wait_for(int fd, short what, int ms) {
    struct pollfd p = {fd, what, 0};
    long end = now_ms() + ms;
    while (now_ms() < end) {
        int r = poll(&p, 1, (int)(end - now_ms()));
        if (r > 0) return p.revents;
        if (r < 0 && errno != EINTR) return -1;
    }
    return 0;
}

static int dial(int argc, char **argv) {
    if (argc < 4) return 4;
    int ms = argc > 4 ? atoi(argv[4]) : 2000;
    struct addrinfo *ai = find(argv[2], argv[3], SOCK_STREAM);
    if (!ai) return 4;
    int fd = socket(ai->ai_family, SOCK_STREAM, 0);
    fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
    int e = 0;
    if (connect(fd, ai->ai_addr, ai->ai_addrlen) != 0) {
        e = errno;
        if (e == EINPROGRESS) {
            int r = wait_for(fd, POLLOUT, ms);
            if (r == 0) {
                printf("fwtest: %s port %s timed out\n", argv[2], argv[3]);
                return 2;
            }
            socklen_t len = sizeof e;
            getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &len);
        }
    }
    if (e == ECONNREFUSED || e == ECONNRESET) {
        printf("fwtest: %s port %s refused\n", argv[2], argv[3]);
        return 1;
    }
    if (e) {
        printf("fwtest: %s port %s failed: %s\n", argv[2], argv[3], strerror(e));
        return 3;
    }
    char buf[128] = {0};
    ssize_t got = 0;
    if (wait_for(fd, POLLIN, 1000) > 0) got = read(fd, buf, sizeof buf - 1);
    buf[got > 0 ? got : 0] = 0;
    char *nl = strchr(buf, '\n');
    if (nl) *nl = 0;
    printf("fwtest: %s port %s open%s%s\n", argv[2], argv[3], got > 0 ? ": " : "", buf);
    close(fd);
    return 0;
}

static int datagram(int argc, char **argv) {
    if (argc < 4) return 4;
    int ms = argc > 4 ? atoi(argv[4]) : 2000;
    struct addrinfo *ai = find(argv[2], argv[3], SOCK_DGRAM);
    if (!ai) return 4;
    int fd = socket(ai->ai_family, SOCK_DGRAM, 0);
    if (connect(fd, ai->ai_addr, ai->ai_addrlen) != 0 || send(fd, "ping\n", 5, 0) != 5) {
        printf("fwtest: %s port %s failed: %s\n", argv[2], argv[3], strerror(errno));
        return 3;
    }
    char buf[128] = {0};
    int r = wait_for(fd, POLLIN, ms);
    ssize_t got = r > 0 ? recv(fd, buf, sizeof buf - 1, 0) : -1;
    if (got < 0 && errno == ECONNREFUSED) {
        printf("fwtest: %s udp port %s refused\n", argv[2], argv[3]);
        return 1;
    }
    if (got <= 0) {
        printf("fwtest: %s udp port %s no reply\n", argv[2], argv[3]);
        return 2;
    }
    buf[got] = 0;
    char *nl = strchr(buf, '\n');
    if (nl) *nl = 0;
    printf("fwtest: %s udp port %s reply: %s\n", argv[2], argv[3], buf);
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc >= 3 && strcmp(argv[1], "serve") == 0) return serve(argc, argv);
    if (argc >= 4 && strcmp(argv[1], "connect") == 0) return dial(argc, argv);
    if (argc >= 4 && strcmp(argv[1], "udp") == 0) return datagram(argc, argv);
    printf("usage: fwtest serve PORT... [-u PORT...] | connect HOST PORT [MS] | udp HOST PORT [MS]\n");
    return 4;
}
