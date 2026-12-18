/* Socket options: what is taken is given back and acted on, and the rest is refused by
   setsockopt(2) as by getsockopt(2). Everything runs over the loopback address. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

static int failed, checks;

static void check(int ok, const char *what, long got) {
    checks++;
    if (!ok) {
        failed++;
        printf("FAIL %s: %ld (errno %d)\n", what, got, errno);
    }
}

static long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void nap(long ms) {
    struct timespec ts = {ms / 1000, ms % 1000 * 1000000};
    nanosleep(&ts, NULL);
}

static struct sockaddr_in at(const char *ip, int port) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, ip, &a.sin_addr);
    return a;
}

/* A connected pair over TCP. */
static int tcp_pair(int out[2]) {
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = at("127.0.0.1", 0);
    socklen_t n = sizeof a;
    if (bind(l, (void *)&a, sizeof a) < 0 || listen(l, 4) < 0 || getsockname(l, (void *)&a, &n) < 0)
        return -1;
    out[0] = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(out[0], (void *)&a, sizeof a) < 0)
        return -1;
    out[1] = accept(l, NULL, NULL);
    close(l);
    return out[1] < 0 ? -1 : 0;
}

static void kept(int fd, int level, int name, int value, const char *what) {
    int got = -1;
    socklen_t n = sizeof got;
    check(setsockopt(fd, level, name, &value, sizeof value) == 0, what, value);
    check(getsockopt(fd, level, name, &got, &n) == 0 && got == value && n == 4, what, got);
}

static void refused(int fd, int level, int name, const char *what) {
    int v = 1;
    socklen_t n = sizeof v;
    errno = 0;
    check(setsockopt(fd, level, name, &v, sizeof v) < 0 && errno == ENOPROTOOPT, what, 0);
    errno = 0;
    check(getsockopt(fd, level, name, &v, &n) < 0 && errno == ENOPROTOOPT, what, 1);
}

static void values(void) {
    int t = socket(AF_INET, SOCK_STREAM, 0), u = socket(AF_INET, SOCK_DGRAM, 0), s = socket(AF_INET6, SOCK_DGRAM, 0);
    int v = 0;
    socklen_t n = sizeof v;
    check(getsockopt(t, IPPROTO_TCP, TCP_NODELAY, &v, &n) == 0 && v == 0, "TCP_NODELAY is off at first", v);
    kept(t, IPPROTO_TCP, TCP_NODELAY, 1, "TCP_NODELAY");
    kept(t, SOL_SOCKET, SO_KEEPALIVE, 1, "SO_KEEPALIVE");
    kept(t, IPPROTO_TCP, TCP_KEEPIDLE, 33, "TCP_KEEPIDLE");
    kept(t, IPPROTO_TCP, TCP_KEEPINTVL, 7, "TCP_KEEPINTVL");
    kept(t, IPPROTO_TCP, TCP_KEEPCNT, 4, "TCP_KEEPCNT");
    kept(t, IPPROTO_TCP, TCP_USER_TIMEOUT, 12345, "TCP_USER_TIMEOUT");
    kept(u, SOL_SOCKET, SO_BROADCAST, 1, "SO_BROADCAST");
    kept(t, IPPROTO_IP, IP_TOS, 0x10, "IP_TOS");
    kept(t, IPPROTO_IP, IP_TTL, 17, "IP_TTL");
    kept(u, IPPROTO_IP, IP_PKTINFO, 1, "IP_PKTINFO");
    kept(s, IPPROTO_IPV6, IPV6_RECVPKTINFO, 1, "IPV6_RECVPKTINFO");
    // What the GNU name resolver and the QUIC libraries will not go without.
    kept(u, IPPROTO_IP, 11, 1, "IP_RECVERR");
    kept(s, IPPROTO_IPV6, 25, 1, "IPV6_RECVERR");
    kept(u, IPPROTO_IP, IP_RECVTOS, 1, "IP_RECVTOS");
    kept(s, IPPROTO_IPV6, 66, 1, "IPV6_RECVTCLASS");
    kept(s, IPPROTO_IPV6, IPV6_UNICAST_HOPS, 9, "IPV6_UNICAST_HOPS");
    kept(s, IPPROTO_IPV6, IPV6_MULTICAST_HOPS, 255, "IPV6_MULTICAST_HOPS");
    n = sizeof v;
    check(getsockopt(u, IPPROTO_IP, IP_MULTICAST_TTL, &v, &n) == 0 && v == 1, "IP_MULTICAST_TTL is 1 at first", v);
    unsigned char byte = 255;
    check(setsockopt(u, IPPROTO_IP, IP_MULTICAST_TTL, &byte, 1) == 0, "IP_MULTICAST_TTL as a byte", 0);
    n = sizeof v;
    check(getsockopt(u, IPPROTO_IP, IP_MULTICAST_TTL, &v, &n) == 0 && v == 255, "and back", v);
    v = 1 << 20;
    check(setsockopt(t, SOL_SOCKET, SO_RCVBUF, &v, sizeof v) == 0, "SO_RCVBUF is a wish", 0);
    n = sizeof v;
    check(getsockopt(t, SOL_SOCKET, SO_RCVBUF, &v, &n) == 0 && v >= 4096, "and has a size", v);

    struct linger l = {1, 9}, got = {0, 0};
    n = sizeof got;
    check(setsockopt(t, SOL_SOCKET, SO_LINGER, &l, sizeof l) == 0, "SO_LINGER", 0);
    check(getsockopt(t, SOL_SOCKET, SO_LINGER, &got, &n) == 0 && n == 8 && got.l_onoff == 1 && got.l_linger == 9, "SO_LINGER back", got.l_linger);
    struct timeval tv = {3, 250000}, back = {0, 0};
    n = sizeof back;
    check(setsockopt(t, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv) == 0, "SO_SNDTIMEO", 0);
    check(getsockopt(t, SOL_SOCKET, SO_SNDTIMEO, &back, &n) == 0 && back.tv_sec == 3 && back.tv_usec == 250000, "SO_SNDTIMEO back", back.tv_sec);
    n = sizeof back;
    check(getsockopt(t, SOL_SOCKET, SO_RCVTIMEO, &back, &n) == 0 && back.tv_sec == 0 && back.tv_usec == 0, "SO_RCVTIMEO is its own", back.tv_sec);

    refused(t, SOL_SOCKET, 46, "SO_BUSY_POLL");
    refused(t, SOL_SOCKET, 36, "SO_MARK");
    refused(t, IPPROTO_IP, 10, "IP_MTU_DISCOVER");
    refused(s, IPPROTO_IPV6, 23, "IPV6_MTU_DISCOVER");
    refused(t, IPPROTO_TCP, 13, "TCP_CONGESTION");
    refused(t, IPPROTO_TCP, 23, "TCP_FASTOPEN");
    refused(u, IPPROTO_TCP, TCP_NODELAY, "TCP_NODELAY on UDP");
    struct ip_mreq m = {{0}, {0}};
    inet_pton(AF_INET, "239.1.2.3", &m.imr_multiaddr);
    check(setsockopt(u, IPPROTO_IP, IP_ADD_MEMBERSHIP, &m, sizeof m) == 0, "a group to listen to", 0);
    check(setsockopt(u, IPPROTO_IP, IP_DROP_MEMBERSHIP, &m, sizeof m) == 0, "and left again", 0);
    inet_pton(AF_INET, "224.0.0.251", &m.imr_multiaddr);
    check(setsockopt(u, IPPROTO_IP, IP_ADD_MEMBERSHIP, &m, sizeof m) == 0, "the mDNS group", 0);
    inet_pton(AF_INET, "192.168.5.7", &m.imr_multiaddr);
    errno = 0;
    check(setsockopt(u, IPPROTO_IP, IP_ADD_MEMBERSHIP, &m, sizeof m) < 0 && errno == EINVAL, "an address that is not a group", 0);

    errno = 0;
    check(setsockopt(t, SOL_SOCKET, SO_KEEPALIVE, &v, 2) < 0 && errno == EINVAL, "two bytes for an int", 0);
    v = 0;
    check(setsockopt(t, IPPROTO_TCP, TCP_KEEPCNT, &v, 4) < 0 && errno == EINVAL, "no probes at all", 0);
    v = 300;
    check(setsockopt(t, IPPROTO_TCP, TCP_KEEPCNT, &v, 4) < 0 && errno == EINVAL, "too many probes", 0);
    check(setsockopt(t, IPPROTO_TCP, TCP_KEEPIDLE, (void *)8, 4) < 0 && errno == EFAULT, "a bad address", 0);
    tv.tv_usec = 1000000;
    check(setsockopt(t, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv) < 0 && errno == EDOM, "a second of microseconds", 0);
    char small[8] = "zzzzzzz";
    n = 2;
    check(getsockopt(t, IPPROTO_TCP, TCP_KEEPIDLE, small, &n) == 0 && n == 2 && small[0] == 33 && small[2] == 'z', "no more than there is room for", small[2]);
    close(t), close(u), close(s);
}

static void inherited(void) {
    int l = socket(AF_INET, SOCK_STREAM, 0), one = 1, idle = 44, v = 0;
    struct sockaddr_in a = at("127.0.0.1", 0);
    socklen_t n = sizeof a;
    setsockopt(l, SOL_SOCKET, SO_KEEPALIVE, &one, sizeof one);
    setsockopt(l, IPPROTO_TCP, TCP_KEEPIDLE, &idle, sizeof idle);
    bind(l, (void *)&a, sizeof a), listen(l, 2), getsockname(l, (void *)&a, &n);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    connect(c, (void *)&a, sizeof a);
    int s = accept(l, NULL, NULL);
    n = sizeof v;
    check(getsockopt(s, IPPROTO_TCP, TCP_KEEPIDLE, &v, &n) == 0 && v == 44, "accept passes TCP_KEEPIDLE on", v);
    n = sizeof v;
    check(getsockopt(s, SOL_SOCKET, SO_KEEPALIVE, &v, &n) == 0 && v == 1, "and SO_KEEPALIVE", v);
    n = sizeof v;
    check(getsockopt(c, IPPROTO_TCP, TCP_MAXSEG, &v, &n) == 0 && v > 500, "TCP_MAXSEG", v);
    close(l), close(c), close(s);
}

static long fill(int fd) {
    static char big[65536];
    long n, all = 0;
    while ((n = send(fd, big, sizeof big, MSG_DONTWAIT)) > 0)
        all += n;
    return all;
}

static long drain(int fd, int *error) {
    static char big[65536];
    long n, all = 0;
    while ((n = recv(fd, big, sizeof big, 0)) > 0)
        all += n;
    *error = n < 0 ? errno : 0;
    return all;
}

static void timeouts(void) {
    struct timeval tv = {0, 200000};
    char c = 0;
    int p[2];
    for (int unixs = 0; unixs < 2; unixs++) {
        if (unixs ? socketpair(AF_UNIX, SOCK_STREAM, 0, p) : tcp_pair(p)) {
            check(0, "a pair", unixs);
            return;
        }
        setsockopt(p[0], SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
        setsockopt(p[0], SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
        long t = now_ms();
        errno = 0;
        check(recv(p[0], &c, 1, 0) < 0 && errno == EAGAIN, "recv gives up", unixs);
        t = now_ms() - t;
        check(t >= 190 && t < 600, "in its time", t);
        fill(p[0]);
        t = now_ms();
        errno = 0;
        check(send(p[0], &c, 1, 0) < 0 && errno == EAGAIN, "send gives up", unixs);
        t = now_ms() - t;
        check(t >= 190 && t < 600, "in its time too", t);
        close(p[0]), close(p[1]);
    }
}

struct late {
    int fd;
    long after, got;
    int error;
};

static void *late_reader(void *p) {
    struct late *l = p;
    nap(l->after);
    l->got = drain(l->fd, &l->error);
    return NULL;
}

static void lingers(void) {
    int p[2], error;
    struct linger l = {1, 0};
    char c = 0;
    if (tcp_pair(p))
        return;
    send(p[0], "bye", 3, 0);
    setsockopt(p[0], SOL_SOCKET, SO_LINGER, &l, sizeof l);
    close(p[0]);
    nap(50);
    drain(p[1], &error);
    check(error == ECONNRESET, "no time to linger is a reset", error);
    close(p[1]);

    // A copy of the descriptor is open still: nothing is closed yet.
    tcp_pair(p);
    setsockopt(p[0], SOL_SOCKET, SO_LINGER, &l, sizeof l);
    int copy = dup(p[0]);
    close(p[0]);
    check(send(copy, "x", 1, 0) == 1 && recv(p[1], &c, 1, 0) == 1 && c == 'x', "a copy keeps the connection", c);
    close(copy), close(p[1]);

    // The peer reads after 300 ms: that is how long close takes.
    l.l_linger = 5;
    tcp_pair(p);
    setsockopt(p[0], SOL_SOCKET, SO_LINGER, &l, sizeof l);
    long sent = fill(p[0]);
    struct late r = {p[1], 300, 0, 0};
    pthread_t th;
    pthread_create(&th, NULL, late_reader, &r);
    copy = dup(p[0]);
    long t = now_ms();
    close(copy);
    check(now_ms() - t < 100, "closing a copy does not wait", now_ms() - t);
    t = now_ms();
    check(close(p[0]) == 0, "close", 0);
    t = now_ms() - t;
    check(t >= 250 && t < 2000, "close waits for the reader", t);
    pthread_join(th, NULL);
    check(r.got == sent && r.error == 0, "and everything arrives", r.got - sent);
    close(p[1]);

    // The peer does not read in time: close returns, and the rest goes on by itself.
    l.l_linger = 1;
    tcp_pair(p);
    setsockopt(p[0], SOL_SOCKET, SO_LINGER, &l, sizeof l);
    sent = fill(p[0]);
    t = now_ms();
    close(p[0]);
    t = now_ms() - t;
    check(t >= 900 && t < 2500, "close gives up after its second", t);
    long got = drain(p[1], &error);
    check(got == sent && error == 0, "nothing is lost for it", got - sent);
    close(p[1]);

    // A peer that has gone does not hold close up.
    l.l_linger = 5;
    tcp_pair(p);
    setsockopt(p[0], SOL_SOCKET, SO_LINGER, &l, sizeof l);
    fill(p[0]);
    close(p[1]);
    t = now_ms();
    close(p[0]);
    check(now_ms() - t < 1000, "a peer that is gone is not waited for", now_ms() - t);
}

/* Receive one packet with its control messages; the address it was sent to. */
static int came_to(int fd, struct sockaddr_in *from, struct in_pktinfo *info) {
    char data[16], room[128];
    struct iovec v = {data, sizeof data};
    struct msghdr m = {.msg_name = from, .msg_namelen = sizeof *from, .msg_iov = &v, .msg_iovlen = 1, .msg_control = room, .msg_controllen = sizeof room};
    if (recvmsg(fd, &m, 0) < 0)
        return -1;
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c))
        if (c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_PKTINFO) {
            memcpy(info, CMSG_DATA(c), sizeof *info);
            return 0;
        }
    return 1;
}

static long send_as(int fd, struct sockaddr_in to, const char *from) {
    union {
        struct cmsghdr h;
        char room[CMSG_SPACE(sizeof(struct in_pktinfo))];
    } u;
    memset(&u, 0, sizeof u);
    struct iovec v = {"hi", 2};
    struct msghdr m = {.msg_name = &to, .msg_namelen = sizeof to, .msg_iov = &v, .msg_iovlen = 1, .msg_control = &u, .msg_controllen = sizeof u.room};
    struct cmsghdr *c = CMSG_FIRSTHDR(&m);
    struct in_pktinfo info = {0};
    inet_pton(AF_INET, from, &info.ipi_spec_dst);
    c->cmsg_level = IPPROTO_IP;
    c->cmsg_type = IP_PKTINFO;
    c->cmsg_len = CMSG_LEN(sizeof info);
    memcpy(CMSG_DATA(c), &info, sizeof info);
    return sendmsg(fd, &m, 0);
}

static void addresses(void) {
    int s = socket(AF_INET, SOCK_DGRAM, 0), c = socket(AF_INET, SOCK_DGRAM, 0), one = 1;
    struct sockaddr_in a = at("0.0.0.0", 0), from;
    struct timeval tv = {2, 0};
    struct in_pktinfo info;
    socklen_t n = sizeof a;
    bind(s, (void *)&a, sizeof a), getsockname(s, (void *)&a, &n);
    int port = ntohs(a.sin_port);
    setsockopt(s, IPPROTO_IP, IP_PKTINFO, &one, sizeof one);
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    setsockopt(c, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    const char *ips[] = {"127.0.0.1", "127.0.0.7"};
    for (int i = 0; i < 2; i++) {
        struct sockaddr_in to = at(ips[i], port);
        sendto(c, "q", 1, 0, (void *)&to, sizeof to);
        int r = came_to(s, &from, &info);
        check(r == 0 && info.ipi_addr.s_addr == to.sin_addr.s_addr, "the address it was sent to", r);
        check(send_as(s, from, ips[i]) == 2, "an answer from that address", 0);
        struct sockaddr_in back;
        char d[4];
        n = sizeof back;
        check(recvfrom(c, d, sizeof d, 0, (void *)&back, &n) == 2 && back.sin_addr.s_addr == to.sin_addr.s_addr, "comes from there", ntohl(back.sin_addr.s_addr));
    }
    char none[4];
    errno = 0;
    check(recv(c, none, sizeof none, MSG_ERRQUEUE) < 0 && errno == EAGAIN, "nothing in the error queue", 0);
    errno = 0;
    check(send_as(s, from, "192.0.2.1") < 0 && errno == EINVAL, "not from an address of somebody else", 0);
    struct sockaddr_in all = at("255.255.255.255", 9);
    errno = 0;
    check(sendto(c, "q", 1, 0, (void *)&all, sizeof all) < 0 && errno == EACCES, "a broadcast wants SO_BROADCAST", 0);
    close(s), close(c);
}

int main(void) {
    values();
    inherited();
    timeouts();
    lingers();
    addresses();
    printf("socket options: %d checks, %d failed\n", checks, failed);
    return failed != 0;
}
