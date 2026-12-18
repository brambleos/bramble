/* Group membership on a datagram socket, both families. What is listened to is delivered, what
   is not listened to is not, a socket on the same port that joined nothing hears nothing, and a
   group stops being listened to when the last socket holding it lets go. A send to a group is
   also read back by the sockets of this machine that listen to it, which is how it is all
   measured with nothing else on the network. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <stdlib.h>
#include <unistd.h>

#define PORT 5357
#define G4 "239.12.34.56"
#define G6 "ff1e::1234"

static int failed, checks;

static void check(int ok, const char *what, long got) {
    checks++;
    if (!ok) {
        failed++;
        printf("FAIL %s: %ld (errno %d)\n", what, got, errno);
    }
}

static void nap(long ms) {
    struct timespec ts = {ms / 1000, ms % 1000 * 1000000};
    nanosleep(&ts, NULL);
}

static void v4_at(struct sockaddr_in *a, const char *ip, int port) {
    memset(a, 0, sizeof *a);
    a->sin_family = AF_INET;
    a->sin_port = htons(port);
    inet_pton(AF_INET, ip, &a->sin_addr);
}

static void v6_at(struct sockaddr_in6 *a, const char *ip, int port) {
    memset(a, 0, sizeof *a);
    a->sin6_family = AF_INET6;
    a->sin6_port = htons(port);
    inet_pton(AF_INET6, ip, &a->sin6_addr);
}

/* The address of the interface this machine reaches the world by, which is what an `ip_mreq`
   names and what the groups here are joined and sent through. */
static const char *out_addr(void) {
    static char text[64];
    int l = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in far;
    v4_at(&far, "10.0.2.2", 9);
    if (l < 0 || connect(l, (void *)&far, sizeof far) < 0)
        return NULL;
    struct sockaddr_in mine;
    socklen_t n = sizeof mine;
    if (getsockname(l, (void *)&mine, &n) < 0)
        return NULL;
    close(l);
    return inet_ntop(AF_INET, &mine.sin_addr, text, sizeof text) == NULL ? NULL : text;
}

static int add4(int fd, const char *group, const char *iface) {
    struct ip_mreq m;
    memset(&m, 0, sizeof m);
    inet_pton(AF_INET, group, &m.imr_multiaddr);
    if (iface)
        inet_pton(AF_INET, iface, &m.imr_interface);
    return setsockopt(fd, IPPROTO_IP, IP_ADD_MEMBERSHIP, &m, sizeof m);
}

static int drop4(int fd, const char *group, const char *iface) {
    struct ip_mreq m;
    memset(&m, 0, sizeof m);
    inet_pton(AF_INET, group, &m.imr_multiaddr);
    if (iface)
        inet_pton(AF_INET, iface, &m.imr_interface);
    return setsockopt(fd, IPPROTO_IP, IP_DROP_MEMBERSHIP, &m, sizeof m);
}

/* The twelve-byte form of a join, which carries the interface by number at bytes 8..12 and by
   address at 4..8, the number winning over the address (ip(7), struct ip_mreqn). */
static int add4n(int fd, const char *group, const char *iface, int index) {
    struct ip_mreqn m;
    memset(&m, 0, sizeof m);
    inet_pton(AF_INET, group, &m.imr_multiaddr);
    if (iface)
        inet_pton(AF_INET, iface, &m.imr_address);
    m.imr_ifindex = index;
    return setsockopt(fd, IPPROTO_IP, IP_ADD_MEMBERSHIP, &m, sizeof m);
}

static int drop4n(int fd, const char *group, const char *iface, int index) {
    struct ip_mreqn m;
    memset(&m, 0, sizeof m);
    inet_pton(AF_INET, group, &m.imr_multiaddr);
    if (iface)
        inet_pton(AF_INET, iface, &m.imr_address);
    m.imr_ifindex = index;
    return setsockopt(fd, IPPROTO_IP, IP_DROP_MEMBERSHIP, &m, sizeof m);
}

/* The number of the interface this machine reaches the world by, found by joining something on
   each number in turn: the socket call that names an interface by number is the only way there is
   to ask, since an interface number is not readable back any other way here. */
static int out_index(void) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    int index = 0;
    for (int i = 1; i <= 4 && index == 0; i++)
        if (add4n(fd, "239.31.31.31", NULL, i) == 0) {
            drop4n(fd, "239.31.31.31", NULL, i);
            index = i;
        }
    close(fd);
    return index;
}

static int add6(int fd, const char *group, unsigned index) {
    struct ipv6_mreq m;
    memset(&m, 0, sizeof m);
    inet_pton(AF_INET6, group, &m.ipv6mr_multiaddr);
    m.ipv6mr_interface = index;
    return setsockopt(fd, IPPROTO_IPV6, IPV6_JOIN_GROUP, &m, sizeof m);
}

static int drop6(int fd, const char *group, unsigned index) {
    struct ipv6_mreq m;
    memset(&m, 0, sizeof m);
    inet_pton(AF_INET6, group, &m.ipv6mr_multiaddr);
    m.ipv6mr_interface = index;
    return setsockopt(fd, IPPROTO_IPV6, IPV6_LEAVE_GROUP, &m, sizeof m);
}

/* A socket bound to the group's port, able to share it with the others that listen there. */
static int listener(int family) {
    int fd = socket(family, SOCK_DGRAM, 0), one = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
    if (family == AF_INET) {
        struct sockaddr_in a;
        v4_at(&a, "0.0.0.0", PORT);
        return bind(fd, (void *)&a, sizeof a) < 0 ? -1 : fd;
    }
    struct sockaddr_in6 a;
    v6_at(&a, "::", PORT);
    return bind(fd, (void *)&a, sizeof a) < 0 ? -1 : fd;
}

/* One datagram, or nothing at all when the socket has none waiting. */
static int came(int fd, char *buf, int size) {
    struct pollfd p = {(unsigned)fd, POLLIN, 0};
    if (poll(&p, 1, 800) <= 0)
        return -1;
    int n = recv(fd, buf, size, MSG_DONTWAIT);
    return n < 0 ? -1 : n;
}

/* What a socket that listens to the group is owed: one datagram, and nothing after it. */
static void heard(int fd, const char *what) {
    char buf[32];
    int n = came(fd, buf, sizeof buf);
    check(n == 2 && buf[0] == 'm' && buf[1] == 'c', what, n);
    while (came(fd, buf, sizeof buf) > 0) {
    }
}

/* What a socket that does not listen to the group is owed: nothing. */
static void silent(int fd, const char *what) {
    char buf[32];
    check(came(fd, buf, sizeof buf) < 0, what, 0);
}

static void four(const char *iface, int index) {
    struct sockaddr_in to;
    const char *other = "239.30.30.30";
    int r;
    struct ip_mreqn m;
    v4_at(&to, G4, PORT);
    int s = listener(AF_INET), t = listener(AF_INET), u = listener(AF_INET);
    int sender = socket(AF_INET, SOCK_DGRAM, 0);
    int v = -1;
    socklen_t n = sizeof v;

    check(s > 0 && t > 0 && u > 0, "three sockets on the group's port", t);
    check(getsockopt(sender, IPPROTO_IP, IP_MULTICAST_TTL, &v, &n) == 0 && v == 1, "IP_MULTICAST_TTL is one at first", v);
    check(getsockopt(sender, IPPROTO_IP, IP_MULTICAST_LOOP, &v, &n) == 0 && v == 1, "IP_MULTICAST_LOOP is on at first", v);
    check(add4(sender, G4, iface) == 0, "joined the group", 0);
    check(add4(sender, G4, iface) == 0, "and the second time as well", 0);
    errno = 0;
    check(add4(sender, "192.168.5.7", iface) < 0 && errno == EINVAL, "an address that is not a group", 0);
    /* The groups every host is in may be asked for, because programs ask, and are never reported:
       nothing about them is news to the link (RFC 1112 §3.2.1, RFC 2236 §6, RFC 2710 §5,
       RFC 3810 §6). */
    r = add4(sender, "224.0.0.1", iface);
    check(r == 0, "the all-systems group, which a host is in without asking", r);
    r = add4(sender, "224.0.0.3", iface);
    check(r == 0, "an all-hosts-group-of-the-router kind, left like any other group", r);
    errno = 0;
    r = add4(sender, "239.9.9.9", "192.0.2.7");
    check(r < 0 && errno == EADDRNOTAVAIL, "an interface that is not ours", r);
    errno = 0;
    r = drop4(sender, "239.7.7.7", iface);
    check(r < 0 && errno == EADDRNOTAVAIL, "leaving a group it never joined", r);
    check(add4(sender, "239.9.9.9", iface) == 0, "a second group", 0);
    check(add4(sender, "239.9.9.10", iface) == 0, "and a third", 0);
    v = 3;
    check(setsockopt(sender, IPPROTO_IP, IP_MULTICAST_TTL, &v, sizeof v) == 0, "IP_MULTICAST_TTL", 0);
    v = -1;
    n = sizeof v;
    check(getsockopt(sender, IPPROTO_IP, IP_MULTICAST_TTL, &v, &n) == 0 && v == 3, "and it is given back", v);

    /* A socket that joined nothing may still send to a group, and the sockets of this machine
       that listen to it read what it sent. */
    int out = socket(AF_INET, SOCK_DGRAM, 0);
    check(sendto(out, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent to the group by a socket that joined nothing", 0);
    silent(s, "a listener before anybody joined");
    close(out);

    check(add4(s, G4, iface) == 0, "the listener joined", 0);
    check(add4(u, G4, iface) == 0, "a second socket joined the same group", 0);
    out = socket(AF_INET, SOCK_DGRAM, 0);
    check(sendto(out, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent again", 0);
    heard(s, "the socket that joined the group");
    heard(u, "and the other one that joined it");
    silent(t, "a socket on the same port that joined nothing");
    close(out);

    /* The copy back is the sending socket's to refuse. */
    v = 0;
    check(setsockopt(s, IPPROTO_IP, IP_MULTICAST_LOOP, &v, sizeof v) == 0, "IP_MULTICAST_LOOP off", 0);
    n = sizeof v;
    check(getsockopt(s, IPPROTO_IP, IP_MULTICAST_LOOP, &v, &n) == 0 && v == 0, "and it is given back", v);
    check(sendto(s, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent by the listener with the copy off", 0);
    silent(s, "nothing read back by its own sender");
    silent(u, "and nothing for the other listener of the same group either, what the switch of RFC 3493 §5.3 refuses being the copy of the send and not somebody else's reading of it");
    v = 1;
    check(setsockopt(s, IPPROTO_IP, IP_MULTICAST_LOOP, &v, sizeof v) == 0, "IP_MULTICAST_LOOP on again", 0);
    check(sendto(s, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent with the copy on", 0);
    heard(s, "read back by the sender itself");
    heard(u, "and by the other listener too");

    /* A datagram to the mDNS group, out of the interface named by number, with the hop limit a
       multicast question carries. It is sent by a socket that joined nothing, which is how a
       question is asked, and the frame is what the capture looks at for the Ethernet address. */
    struct sockaddr_in mdns;
    v4_at(&mdns, "224.0.0.251", 5353);
    out = socket(AF_INET, SOCK_DGRAM, 0);
    v = 255;
    check(setsockopt(out, IPPROTO_IP, IP_MULTICAST_TTL, &v, sizeof v) == 0, "IP_MULTICAST_TTL 255 for a question", 0);
    memset(&m, 0, sizeof m);
    m.imr_ifindex = index;
    check(setsockopt(out, IPPROTO_IP, IP_MULTICAST_IF, &m, sizeof m) == 0, "IP_MULTICAST_IF by number for a question", 0);
    check(sendto(out, "?", 1, 0, (void *)&mdns, sizeof mdns) == 1, "sent to 224.0.0.251", 0);
    close(out);

    /* Two sockets holding one group is one listener on the network, said once. */
    check(sendto(t, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent by a socket that is not in the group", 0);
    heard(s, "one copy for the first holder");
    heard(u, "one copy for the second, no more");

    /* The group is listened to while any socket holds it, and not after the last one lets go. */
    check(drop4(u, G4, iface) == 0, "one socket left", 0);
    check(sendto(t, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent again", 0);
    heard(s, "still listened to while one socket holds it");
    check(drop4(s, G4, iface) == 0, "the last socket left", 0);
    check(sendto(t, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent once more", 0);
    silent(s, "not listened to after the last one left");
    check(add4(s, G4, iface) == 0, "joined again", 0);
    check(sendto(t, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent after joining again", 0);
    heard(s, "listened to again");

    /* The usual order for a program that answers on a well-known port: the join first, on a
       socket with no port yet, and the bind afterwards. The join is checked and kept with the
       socket then, and is in force from the moment the port arrives (ip(7), the old behaviour of
       Linux), so a socket that binds 5353 after joining reads what comes to the group. */
    int e = socket(AF_INET, SOCK_DGRAM, 0), one = 1;
    setsockopt(e, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(e, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
    check(add4(e, G4, iface) == 0, "joined before there was a port to join on", 0);
    check(add4n(e, other, NULL, index) == 0, "joined by interface number before the bind", 0);
    errno = 0;
    r = add4n(e, other, NULL, 99);
    check(r < 0 && errno == ENODEV, "joined by a number that is no interface", r);
    check(add4n(e, "239.21.21.21", "192.0.2.7", index) == 0, "the number wins over an address that is not ours", 0);
    errno = 0;
    r = add4(e, "224.0.0.2", iface);
    check(r == 0, "the all-routers group, which a host may ask to listen to", r);
    struct sockaddr_in a4;
    v4_at(&a4, "0.0.0.0", PORT);
    check(bind(e, (void *)&a4, sizeof a4) == 0, "the bind that follows the join", 0);
    out = socket(AF_INET, SOCK_DGRAM, 0);
    check(sendto(out, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent to the group", 0);
    heard(e, "read by the socket that joined before it bound");
    close(out);
    close(e);
    check(sendto(t, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent after that socket closed", 0);
    heard(s, "the group the closing socket held alone is gone with it");

    /* The interface a send leaves by, named before there is a port, and the copy back turned off
       after the bind, which is where a socket that keeps its options in one place only gets right. */
    int f2 = socket(AF_INET, SOCK_DGRAM, 0);
    setsockopt(f2, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    setsockopt(f2, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
    check(add4(f2, G4, iface) == 0, "a socket holds the group", 0);
    memset(&m, 0, sizeof m);
    inet_pton(AF_INET, G4, &m.imr_multiaddr);
    m.imr_ifindex = index;
    check(setsockopt(f2, IPPROTO_IP, IP_MULTICAST_IF, &m, sizeof m) == 0, "IP_MULTICAST_IF by number, before the bind", 0);
    v4_at(&a4, "0.0.0.0", PORT);
    check(bind(f2, (void *)&a4, sizeof a4) == 0, "bound after the interface was named, on the group's port", 0);
    v = 0;
    check(setsockopt(f2, IPPROTO_IP, IP_MULTICAST_LOOP, &v, sizeof v) == 0, "IP_MULTICAST_LOOP off, after the bind", 0);
    check(sendto(f2, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent by the socket with the copy off", 0);
    silent(f2, "nothing read back by it, the switch having taken effect after the bind");
    silent(s, "and nothing for the other listener of the group, the send having gone out and nowhere in");
    v = 1;
    check(setsockopt(f2, IPPROTO_IP, IP_MULTICAST_LOOP, &v, sizeof v) == 0, "IP_MULTICAST_LOOP on, after the bind", 0);
    check(sendto(f2, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent again", 0);
    heard(f2, "read back now");
    close(f2);

    /* How many groups one socket may hold is fixed, and the join that has no room left says so
       without disturbing what the socket already holds. */
    int w = socket(AF_INET, SOCK_DGRAM, 0), full = 0;
    char group[32];
    for (int i = 0; i < 24; i++) {
        snprintf(group, sizeof group, "239.20.%d.7", i);
        errno = 0;
        if (add4(w, group, iface) < 0) {
            check(errno == ENOMEM, "the list of a socket has an end", i);
            full = i;
            break;
        }
    }
    check(full >= 20, "and it is not a small number", full);
    check(drop4(w, "239.20.0.7", iface) == 0, "one left from a full list", 0);
    check(add4(w, "239.20.0.7", iface) == 0, "the room it left is used again", 0);
    check(add4n(w, "239.20.0.7", NULL, index) == 0, "the same group again, named by number, holds as well", 0);
    check(drop4n(w, "239.20.0.7", NULL, index) == 0, "and left by number", 0);
    check(sendto(t, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent while another socket is full", 0);
    heard(s, "the first group is still listened to");

    /* A closing socket takes its groups with it. */
    int k = socket(AF_INET, SOCK_DGRAM, 0);
    check(add4(k, G4, iface) == 0, "a closing socket holds the group", 0);
    close(k);
    check(sendto(t, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent after it closed", 0);
    heard(s, "which the other holder still listens to");
    close(s), close(t), close(u), close(w), close(sender);
}

static void six(int if_index6_) {
    struct sockaddr_in6 to;
    v6_at(&to, G6, PORT);
    int s = listener(AF_INET6), t = listener(AF_INET6);
    int sender = socket(AF_INET6, SOCK_DGRAM, 0);
    int r, v = -1, out6;
    socklen_t n = sizeof v;

    check(s > 0 && t > 0, "two sockets on the group's port", s);
    if (add6(sender, G6, 0) < 0) {
        checks++;
        printf("cmulticast: ipv6 joined nothing (errno %d), the family is not in use here\n", errno);
        close(s), close(t), close(sender);
        return;
    }
    /* The address to send from may still be coming up: a link-local one waits for the duplicate
       check of the other machines on the link. A datagram is asked for until the family has one,
       and if none ever arrives the family has nothing to be measured here. */
    int sent = -1;
    for (int i = 0; i < 40; i++) {
        errno = 0;
        sent = sendto(sender, "mc", 2, 0, (void *)&to, sizeof to);
        if (sent == 2)
            break;
        nap(250);
    }
    if (sent != 2) {
        checks++;
        printf("cmulticast: ipv6 sent nothing (errno %d), the family has no address here\n", errno);
        close(s), close(t), close(sender);
        return;
    }
    check(getsockopt(sender, IPPROTO_IPV6, IPV6_MULTICAST_HOPS, &v, &n) == 0 && v == 1, "IPV6_MULTICAST_HOPS is one at first", v);
    check(getsockopt(sender, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, &v, &n) == 0 && v == 1, "IPV6_MULTICAST_LOOP is on at first", v);
    errno = 0;
    r = add6(sender, "::1", 0);
    check(r < 0 && errno == EINVAL, "an address that is not a group", r);
    errno = 0;
    r = add6(sender, "ff12::9", 63);
    check(r < 0 && errno == ENODEV, "an interface number that is not one", r);
    errno = 0;
    r = drop6(sender, "ff1e::9999", 0);
    check(r < 0 && errno == EADDRNOTAVAIL, "leaving a group it never joined", r);
    v = 4;
    check(setsockopt(sender, IPPROTO_IPV6, IPV6_MULTICAST_HOPS, &v, sizeof v) == 0, "IPV6_MULTICAST_HOPS", 0);
    v = -1;
    n = sizeof v;
    check(getsockopt(sender, IPPROTO_IPV6, IPV6_MULTICAST_HOPS, &v, &n) == 0 && v == 4, "and it is given back", v);

    /* The order socket, join, bind, which is what a program that answers on 5353 does. */
    int e = socket(AF_INET6, SOCK_DGRAM, 0), one6 = 1;
    setsockopt(e, SOL_SOCKET, SO_REUSEADDR, &one6, sizeof one6);
    setsockopt(e, SOL_SOCKET, SO_REUSEPORT, &one6, sizeof one6);
    if (add6(e, G6, 0) == 0) {
        struct sockaddr_in6 a6;
        v6_at(&a6, "::", PORT);
        check(bind(e, (void *)&a6, sizeof a6) == 0, "the IPv6 bind that follows a join", 0);
        v = 0;
        check(setsockopt(e, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, &v, sizeof v) == 0, "IPV6_MULTICAST_LOOP off before any send", 0);
        check(sendto(e, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent by the socket that joined before it bound", 0);
        silent(e, "not read back by itself, the switch having been kept through the bind");
        v = 1;
        check(setsockopt(e, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, &v, sizeof v) == 0, "IPV6_MULTICAST_LOOP on", 0);
        check(sendto(e, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent again", 0);
        heard(e, "read back by the socket that joined before it bound");
    } else {
        checks++;
        printf("cmulticast: ipv6 joined nothing before binding (errno %d)\n", errno);
    }
    close(e);
    r = add6(sender, "ff02::1", 0);
    check(r == 0, "the all-nodes group, which a node is in without asking", r);
    r = add6(sender, "ff01::2", 0);
    check(r == 0, "a group of the interface-local scope", r);
    r = add6(sender, "ff02::2", 0);
    check(r == 0, "the all-routers group of the other family", r);
    /* The same question of the other family, to ff02::fb with the hop limit of one that stops it
       on this link and none of the routing in front of it (RFC 4541 §2.1.2). */
    struct sockaddr_in6 mdns6;
    v6_at(&mdns6, "ff02::fb", 5353);
    v = 255;
    out6 = socket(AF_INET6, SOCK_DGRAM, 0);
    check(setsockopt(out6, IPPROTO_IPV6, IPV6_MULTICAST_HOPS, &v, sizeof v) == 0, "IPV6_MULTICAST_HOPS 255 for a question", 0);
    v = if_index6_;
    check(setsockopt(out6, IPPROTO_IPV6, IPV6_MULTICAST_IF, &v, sizeof v) == 0, "IPV6_MULTICAST_IF before the send", 0);
    check(sendto(out6, "?", 1, 0, (void *)&mdns6, sizeof mdns6) == 1, "sent to ff02::fb", 0);
    close(out6);

    check(add6(s, G6, 0) == 0, "the listener joined", 0);
    check(sendto(sender, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent to the group", 0);
    heard(s, "the socket that joined the group");
    silent(t, "a socket on the same port that joined nothing");

    v = 0;
    check(setsockopt(s, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, &v, sizeof v) == 0, "IPV6_MULTICAST_LOOP off", 0);
    check(sendto(s, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent by the listener with the copy off", 0);
    silent(s, "nothing read back by its own sender");
    v = 1;
    check(setsockopt(s, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, &v, sizeof v) == 0, "IPV6_MULTICAST_LOOP on again", 0);
    check(sendto(s, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent with the copy on", 0);
    heard(s, "read back by the sender itself");

    check(add6(t, G6, 0) == 0, "a second socket joined the same group", 0);
    check(sendto(sender, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent again", 0);
    heard(t, "and it reads it too");
    check(drop6(t, G6, 0) == 0, "the second socket left", 0);
    check(sendto(sender, "mc", 2, 0, (void *)&to, sizeof to) == 2, "sent again", 0);
    silent(t, "not listened to after leaving");
    check(drop6(s, G6, 0) == 0, "the first socket left", 0);
    check(add6(s, "ff1e::1234", 0) == 0, "joined once more", 0);
    check(drop6(s, G6, 0) == 0, "and left for the last time", 0);
    close(s), close(t), close(sender);
}

/* Hold a group of each family for a while, answering whatever the network asks and saying the
   goodbyes on the way out, which is the part a capture has to be waiting for. */
static int hold(const char *iface, int index, int seconds) {
    /* A membership is only put in force once the socket has a port for the datagrams to come in
       on, so the hold binds first and joins after (RFC 3678 §4.1, §5.1). A socket that joined and
       never bound would hold the group to itself and say nothing on the link, which is not a thing
       a capture can be waited on for. */
    int v4 = listener(AF_INET), v6 = listener(AF_INET6);
    struct sockaddr_in6 to6;
    v6_at(&to6, G6, PORT);
    if (v4 < 0 || v6 < 0) {
        printf("cmulticast: nothing bound to hold (errno %d)\n", errno);
        return 1;
    }
    if (add4n(v4, G4, NULL, index) < 0 || add4(v4, "239.77.77.77", NULL) < 0 || add6(v6, G6, 0) < 0) {
        printf("cmulticast: nothing joined to hold (errno %d)\n", errno);
        return 1;
    }
    /* A second socket of ours takes the same group on the same interface, so that the link can be
       watched while one of the two lets go: the group is listened to while either holds it, and no
       goodbye is worth sending for a membership the machine still has (RFC 3376 §8.1, §8.2,
       RFC 3678 §5.1). The socket that binds the group's address and its port is already there; this
       is the second of the two, and it binds the same pair with SO_REUSEADDR. */
    int v4b = listener(AF_INET);
    if (v4b < 0 || add4n(v4b, G4, NULL, index) < 0) {
        printf("cmulticast: nothing to let go of (errno %d)\n", errno);
        return 1;
    }
    printf("cmulticast: holding %s and %s for %d s\n", G4, G6, seconds);
    for (int i = 0; i < seconds * 2; i++) {
        nap(500);
        sendto(v6, "mc", 2, 0, (void *)&to6, sizeof to6);
        struct sockaddr_in to4;
        v4_at(&to4, G4, PORT);
        sendto(v4, "mc", 2, 0, (void *)&to4, sizeof to4);
        if (i == 20 && v4b >= 0) {
            /* One of the two sockets lets go of the group half way through. The machine keeps
               listening, because the other socket still holds it, and the link hears nothing at
               all: not a Leave, not a Report, because nothing about the membership changed
               (RFC 3376 §8.1, RFC 3678 §5.1, and RFC 2236 §3, which sends a Leave when the host
               stops listening and it has not). */
            close(v4b), v4b = -1;
            printf("cmulticast: one socket let go\n");
        }
    }
    if (v4b >= 0) {
        close(v4b);
    }
    printf("cmulticast: released\n");
    close(v4), close(v6);
    return failed != 0;
}

int main(int argc, char **argv) {
    /* The interface address may be named on the command line, which is how the capture test drives
       a machine of its own with no router in it; with nothing named it is the address a datagram to
       the world would come from. */
    const char *iface = argc > 1 ? argv[1] : out_addr();
    int index = out_index();
    if (iface == NULL) {
        printf("cmulticast: no interface to work with\n");
        return 1;
    }
    if (argc > 2 && strcmp(argv[2], "hold") == 0)
        return hold(iface, index, argc > 3 ? atoi(argv[3]) : 20);
    printf("cmulticast: over %s\n", iface);
    check(index > 0, "an interface has a number", index);
    four(iface, index);
    six(index);
    nap(300);
    printf("cmulticast: %d checks, %d failed\n", checks, failed);
    return failed != 0;
}
