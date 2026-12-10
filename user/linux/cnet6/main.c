#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/ip_icmp.h>
#include <netinet/icmp6.h>
#include <stdint.h>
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

static const char *text(const struct sockaddr *sa, char *buf, size_t len) {
    const void *at = sa->sa_family == AF_INET6 ? (const void *)&((const struct sockaddr_in6 *)sa)->sin6_addr : (const void *)&((const struct sockaddr_in *)sa)->sin_addr;
    return inet_ntop(sa->sa_family, at, buf, len) ? buf : "?";
}

static struct addrinfo *find(const char *host, const char *port, int family, int type) {
    struct addrinfo hints, *ai = NULL;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = family;
    hints.ai_socktype = type;
    int e = getaddrinfo(host, port, &hints, &ai);
    if (e) {
        printf("cnet6: %s: %s\n", host, gai_strerror(e));
        return NULL;
    }
    return ai;
}

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static uint16_t sum(const unsigned char *p, size_t n) {
    uint32_t acc = 0;
    for (size_t i = 0; i + 1 < n; i += 2) acc += (p[i] << 8) | p[i + 1];
    if (n & 1) acc += p[n - 1] << 8;
    while (acc >> 16) acc = (acc & 0xffff) + (acc >> 16);
    return ~acc;
}

static int ping(int argc, char **argv) {
    int raw = 0, family = AF_UNSPEC, count = 3, opt;
    optind = 2;
    while ((opt = getopt(argc, argv, "r46c:")) != -1) {
        if (opt == 'r') raw = 1;
        else if (opt == '4') family = AF_INET;
        else if (opt == '6') family = AF_INET6;
        else if (opt == 'c') count = atoi(optarg);
        else return 2;
    }
    if (optind >= argc) return 2;
    struct addrinfo *ai = find(argv[optind], NULL, family, SOCK_DGRAM);
    if (!ai) return 2;
    int v6 = ai->ai_family == AF_INET6;
    int fd = socket(ai->ai_family, raw ? SOCK_RAW : SOCK_DGRAM, v6 ? IPPROTO_ICMPV6 : IPPROTO_ICMP);
    if (fd < 0) {
        printf("cnet6: socket: %s\n", strerror(errno));
        return 2;
    }
    int on = 1;
    setsockopt(fd, v6 ? IPPROTO_IPV6 : IPPROTO_IP, v6 ? IPV6_RECVHOPLIMIT : IP_RECVTTL, &on, sizeof on);
    char where[64];
    printf("PING %s (%s) with a %s socket\n", argv[optind], text(ai->ai_addr, where, sizeof where), raw ? "raw" : "ping");
    uint16_t ident = getpid() & 0xffff;
    int got = 0;
    for (int seq = 1; seq <= count; seq++) {
        unsigned char out[64] = {0};
        out[0] = v6 ? ICMP6_ECHO_REQUEST : ICMP_ECHO;
        out[4] = ident >> 8;
        out[5] = ident;
        out[6] = seq >> 8;
        out[7] = seq;
        for (int i = 8; i < 64; i++) out[i] = i;
        if (raw && !v6) {
            uint16_t c = sum(out, sizeof out);
            out[2] = c >> 8;
            out[3] = c;
        }
        long sent = now_ms();
        if (sendto(fd, out, sizeof out, 0, ai->ai_addr, ai->ai_addrlen) < 0) {
            printf("cnet6: sendto: %s\n", strerror(errno));
            continue;
        }
        while (now_ms() - sent < 2000) {
            struct timeval tv = {0, 200000};
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
            unsigned char in[1500], control[64];
            struct sockaddr_storage from;
            struct iovec iov = {in, sizeof in};
            struct msghdr m = {.msg_name = &from, .msg_namelen = sizeof from, .msg_iov = &iov, .msg_iovlen = 1, .msg_control = control, .msg_controllen = sizeof control};
            ssize_t n = recvmsg(fd, &m, 0);
            if (n < 0) continue;
            unsigned char *icmp = in;
            if (raw && !v6) {
                int ihl = (in[0] & 15) * 4;
                icmp += ihl;
                n -= ihl;
            }
            int reply = v6 ? ICMP6_ECHO_REPLY : ICMP_ECHOREPLY;
            if (n < 8 || icmp[0] != reply || ((icmp[6] << 8) | icmp[7]) != seq) continue;
            if (raw && ((icmp[4] << 8) | icmp[5]) != ident) continue;
            int ttl = -1;
            for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
                if ((c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_TTL) || (c->cmsg_level == IPPROTO_IPV6 && c->cmsg_type == IPV6_HOPLIMIT)) memcpy(&ttl, CMSG_DATA(c), sizeof ttl);
            }
            printf("%zd bytes from %s: icmp_seq=%d ttl=%d time=%ld ms\n", n, text((struct sockaddr *)&from, where, sizeof where), seq, ttl, now_ms() - sent);
            got++;
            break;
        }
    }
    printf("%d packets transmitted, %d received\n", count, got);
    return got == count ? 0 : 1;
}

static int dial(const struct sockaddr *sa, socklen_t len, int v6only) {
    int fd = socket(AF_INET6, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    if (v6only >= 0) setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &v6only, sizeof v6only);
    if (connect(fd, sa, len) != 0) {
        int e = errno;
        close(fd);
        errno = e;
        return -1;
    }
    return fd;
}

static int echo_line(int fd, const char *line, const char *want) {
    if (write(fd, line, strlen(line)) != (ssize_t)strlen(line)) return 0;
    shutdown(fd, SHUT_WR);
    char buf[256] = {0};
    size_t n = 0;
    ssize_t r;
    while (n < sizeof buf - 1 && (r = read(fd, buf + n, sizeof buf - 1 - n)) > 0) n += r;
    return strcmp(buf, want) == 0;
}

static int tcp(const char *host, const char *port) {
    struct addrinfo *ai = find(host, port, AF_INET6, SOCK_STREAM);
    if (!ai) return 2;
    int fd = dial(ai->ai_addr, ai->ai_addrlen, -1);
    check(fd >= 0, "TCP connect over IPv6");
    if (fd < 0) return 1;
    struct sockaddr_in6 me, peer;
    socklen_t ml = sizeof me, pl = sizeof peer;
    char a[64], b[64];
    getsockname(fd, (struct sockaddr *)&me, &ml);
    getpeername(fd, (struct sockaddr *)&peer, &pl);
    printf("tcp6 %s port %d to %s port %d\n", text((struct sockaddr *)&me, a, sizeof a), ntohs(me.sin6_port), text((struct sockaddr *)&peer, b, sizeof b), ntohs(peer.sin6_port));
    check(me.sin6_family == AF_INET6 && ml == sizeof me && peer.sin6_family == AF_INET6 && ntohs(peer.sin6_port) == atoi(port), "IPv6 getsockname and getpeername");
    check(echo_line(fd, "echo hello over six\n", "HELLO OVER SIX\n"), "TCP reply over IPv6");
    close(fd);
    return failures != 0;
}

static int udp(const char *host, const char *port) {
    struct addrinfo *ai = find(host, port, AF_INET6, SOCK_DGRAM);
    if (!ai) return 2;
    int fd = socket(AF_INET6, SOCK_DGRAM, 0);
    struct timeval tv = {3, 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    check(sendto(fd, "ping", 4, 0, ai->ai_addr, ai->ai_addrlen) == 4, "UDP sendto over IPv6");
    char buf[16] = {0};
    struct sockaddr_in6 from;
    socklen_t fl = sizeof from;
    ssize_t n = recvfrom(fd, buf, sizeof buf, 0, (struct sockaddr *)&from, &fl);
    check(n == 4 && memcmp(buf, "pong", 4) == 0 && from.sin6_family == AF_INET6 && memcmp(&from.sin6_addr, &((struct sockaddr_in6 *)ai->ai_addr)->sin6_addr, 16) == 0, "UDP reply over IPv6");
    check(connect(fd, ai->ai_addr, ai->ai_addrlen) == 0 && send(fd, "ping", 4, 0) == 4 && recv(fd, buf, sizeof buf, 0) == 4, "connected UDP over IPv6");
    close(fd);
    return failures != 0;
}

static int mapped(const char *v4, const char *tport, const char *uport) {
    char name[64];
    snprintf(name, sizeof name, "::ffff:%s", v4);
    struct sockaddr_in6 a;
    memset(&a, 0, sizeof a);
    a.sin6_family = AF_INET6;
    a.sin6_port = htons(atoi(tport));
    inet_pton(AF_INET6, name, &a.sin6_addr);
    int probe = socket(AF_INET6, SOCK_STREAM, 0), only = -1;
    socklen_t ol = sizeof only;
    check(getsockopt(probe, IPPROTO_IPV6, IPV6_V6ONLY, &only, &ol) == 0 && only == 0, "IPV6_V6ONLY is off by default");
    close(probe);
    int fd = dial((struct sockaddr *)&a, sizeof a, -1);
    check(fd >= 0, "TCP connect to a v4-mapped address");
    if (fd >= 0) {
        struct sockaddr_in6 peer;
        socklen_t pl = sizeof peer;
        char b[64];
        getpeername(fd, (struct sockaddr *)&peer, &pl);
        check(strcmp(text((struct sockaddr *)&peer, b, sizeof b), name) == 0, "getpeername gives the v4-mapped address");
        check(echo_line(fd, "echo mapped\n", "MAPPED\n"), "TCP reply over a v4-mapped address");
        close(fd);
    }
    errno = 0;
    fd = dial((struct sockaddr *)&a, sizeof a, 1);
    check(fd < 0 && errno == ENETUNREACH, "IPV6_V6ONLY refuses a v4-mapped address");
    if (fd >= 0) close(fd);
    int u = socket(AF_INET6, SOCK_DGRAM, 0);
    struct timeval tv = {3, 0};
    setsockopt(u, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    a.sin6_port = htons(atoi(uport));
    sendto(u, "ping", 4, 0, (struct sockaddr *)&a, sizeof a);
    char buf[16] = {0}, b[64];
    struct sockaddr_in6 from;
    socklen_t fl = sizeof from;
    ssize_t n = recvfrom(u, buf, sizeof buf, 0, (struct sockaddr *)&from, &fl);
    check(n == 4 && memcmp(buf, "pong", 4) == 0 && strcmp(text((struct sockaddr *)&from, b, sizeof b), name) == 0, "UDP over a v4-mapped address");
    close(u);
    return failures != 0;
}

static int resolve(const char *host) {
    struct addrinfo *ai = find(host, NULL, AF_INET6, SOCK_STREAM);
    if (!ai) return 1;
    char b[64];
    for (struct addrinfo *p = ai; p; p = p->ai_next) printf("AAAA %s\n", text(p->ai_addr, b, sizeof b));
    freeaddrinfo(ai);
    ai = find(host, NULL, AF_UNSPEC, SOCK_STREAM);
    if (!ai) return 1;
    for (struct addrinfo *p = ai; p; p = p->ai_next) printf("any %s\n", text(p->ai_addr, b, sizeof b));
    freeaddrinfo(ai);
    return 0;
}

static int serve(const char *port) {
    int fd = socket(AF_INET6, SOCK_STREAM, 0), one = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in6 a;
    memset(&a, 0, sizeof a);
    a.sin6_family = AF_INET6;
    a.sin6_port = htons(atoi(port));
    a.sin6_addr = in6addr_any;
    check(bind(fd, (struct sockaddr *)&a, sizeof a) == 0 && listen(fd, 4) == 0, "dual-stack bind and listen");
    printf("cnet6: listening on %s\n", port);
    fflush(stdout);
    struct sockaddr_in6 peer;
    socklen_t pl = sizeof peer;
    int c = accept(fd, (struct sockaddr *)&peer, &pl);
    char b[64];
    check(c >= 0 && peer.sin6_family == AF_INET6 && strncmp(text((struct sockaddr *)&peer, b, sizeof b), "::ffff:", 7) == 0, "IPv4 client on an IPv6 listener");
    printf("accepted %s\n", b);
    if (c >= 0) {
        char buf[64] = {0};
        ssize_t n = read(c, buf, sizeof buf - 1);
        for (ssize_t i = 0; i < n; i++) buf[i] = buf[i] >= 'a' && buf[i] <= 'z' ? buf[i] - 32 : buf[i];
        if (n > 0) write(c, buf, n);
        close(c);
    }
    close(fd);
    return failures != 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    int r = 2;
    if (argc >= 3 && strcmp(argv[1], "ping") == 0) r = ping(argc, argv);
    else if (argc == 4 && strcmp(argv[1], "tcp") == 0) r = tcp(argv[2], argv[3]);
    else if (argc == 4 && strcmp(argv[1], "udp") == 0) r = udp(argv[2], argv[3]);
    else if (argc == 5 && strcmp(argv[1], "mapped") == 0) r = mapped(argv[2], argv[3], argv[4]);
    else if (argc == 3 && strcmp(argv[1], "resolve") == 0) r = resolve(argv[2]);
    else if (argc == 3 && strcmp(argv[1], "serve") == 0) r = serve(argv[2]);
    else printf("usage: cnet6 ping [-r] [-4|-6] [-c N] HOST | tcp HOST PORT | udp HOST PORT | mapped IPV4 TCPPORT UDPPORT | resolve NAME | serve PORT\n");
    if (r == 0) printf("cnet6 ok\n");
    return r;
}
