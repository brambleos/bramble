/* ctun: one /dev/net/tun interface, answered by this program.
 *
 * It attaches a tunnel, sets it up with the iocts the tunnel offers, and lives
 * inside the tunnel itself: it answers every ICMP echo request it is handed and
 * serves one small HTTP page on one TCP port. The tunnel can be tested against
 * it with no other machine at all: the peer is the test.
 *
 * usage: ctun NAME ADDR/PREFIX [ROUTE/PREFIX ...] [--seconds N] [--tcp PORT]
 *             [--nonblock] [--no-ping] [--addr6 A/P] [--route6 P/LEN]
 */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

#define IFNAMSIZ 16
#define IFF_TUN 0x0001u
#define IFF_NO_PI 0x1000u
#define TUNSETIFF 0x400454cau
#define TUNGETIFF 0x800454d2u
#define TUNSETCONF 0x400854e0u

struct ifreq_t {
    char name[IFNAMSIZ];
    uint16_t flags;
    char rest[22];
};

static uint16_t cksum(const void *data, size_t len, uint32_t acc)
{
    const uint8_t *p = data;
    while (len > 1) {
        acc += ((uint32_t)p[0] << 8) | p[1];
        p += 2;
        len -= 2;
    }
    if (len)
        acc += (uint32_t)p[0] << 8;
    acc = (acc >> 16) + (acc & 0xffff);
    acc += acc >> 16;
    return (uint16_t)~acc;
}

static int conf(int fd, const char *line)
{
    if (ioctl(fd, TUNSETCONF, (unsigned long)line) != 0) {
        fprintf(stderr, "ctun: %s: %s\n", line, strerror(errno));
        return -1;
    }
    return 0;
}

/* The page served from inside the tunnel: head and body in one write. */
static const char PAGE[] = "HTTP/1.1 200 OK\r\nContent-Length: 18\r\nConnection: close\r\n"
                           "Content-Type: text/plain\r\n\r\nhello through tun\n";

struct tcp_peer {
    uint8_t ip[4];
    uint16_t port;
    uint32_t rnxt;
    uint32_t snxt;
    int sent;
    int live;
};

/* One answer to one segment: SYN becomes SYN|ACK, a request becomes the page,
 * anything else carrying data we have not acknowledged becomes a plain ACK.
 * Returns the length written to `out`, or 0 for silence. */
static int tcp_answer(const uint8_t *pkt, int total, uint8_t *out, int cap, struct tcp_peer *peer, const char *page, int page_len)
{
    int ihl = (pkt[0] & 0x0f) * 4;
    if (ihl < 20 || total < ihl + 20 || pkt[9] != 6)
        return 0;
    const uint8_t *t = pkt + ihl;
    int tlen = total - ihl;
    int doff = (t[12] >> 4) * 4;
    if (doff < 20 || tlen < doff)
        return 0;
    int dlen = tlen - doff;
    uint16_t sport = (uint16_t)((t[0] << 8) | t[1]);
    uint16_t dport = (uint16_t)((t[2] << 8) | t[3]);
    uint8_t flags = t[13];
    uint32_t seq = ((uint32_t)t[4] << 24) | ((uint32_t)t[5] << 16) | ((uint32_t)t[6] << 8) | t[7];
    uint32_t ack = ((uint32_t)t[8] << 24) | ((uint32_t)t[9] << 16) | ((uint32_t)t[10] << 8) | t[11];
    (void)ack;

    if (flags & 0x02) {
        memcpy(peer->ip, pkt + 12, 4);
        peer->port = sport;
        peer->rnxt = seq + 1;
        peer->snxt = 1000u + sport;
        peer->sent = 0;
        peer->live = 1;
    } else if (!peer->live || memcmp(peer->ip, pkt + 12, 4) != 0 || sport != peer->port) {
        return 0;
    }

    int want_payload = dlen > 0 && !peer->sent;
    uint8_t oflags = (flags & 0x02) ? 0x12 : (want_payload ? 0x18 : 0x10);
    if (!(flags & (0x02 | 0x10 | 0x01)))
        return 0;
    if (!want_payload && !(flags & 0x02) && dlen == 0 && (flags & 0x10))
        return 0;
    int body = 0;
    if (want_payload) {
        body = page_len;
        if (20 + body > cap - 20)
            return 0;
        peer->sent = 1;
        peer->rnxt = seq + (uint32_t)dlen;
    }
    uint32_t oseq = peer->snxt;
    uint32_t oack = peer->rnxt;

    memcpy(out, pkt, 20);
    memcpy(out + 12, pkt + 16, 4);
    memcpy(out + 16, pkt + 12, 4);
    out[8] = 64;
    out[9] = 6;
    out[2] = (uint8_t)((40 + body) >> 8);
    out[3] = (uint8_t)((40 + body) & 0xff);
    out[4] = 0;
    out[5] = 0;
    out[6] = 0x40;
    out[7] = 0;
    out[10] = 0;
    out[11] = 0;
    uint16_t c = cksum(out, 20, 0);
    out[10] = (uint8_t)(c >> 8);
    out[11] = (uint8_t)(c & 0xff);

    uint8_t *tt = out + 20;
    memset(tt, 0, 20 + (size_t)body);
    tt[0] = (uint8_t)(dport >> 8);
    tt[1] = (uint8_t)(dport & 0xff);
    tt[2] = (uint8_t)(peer->port >> 8);
    tt[3] = (uint8_t)(peer->port & 0xff);
    tt[4] = (uint8_t)(oseq >> 24);
    tt[5] = (uint8_t)(oseq >> 16);
    tt[6] = (uint8_t)(oseq >> 8);
    tt[7] = (uint8_t)oseq;
    tt[8] = (uint8_t)(oack >> 24);
    tt[9] = (uint8_t)(oack >> 16);
    tt[10] = (uint8_t)(oack >> 8);
    tt[11] = (uint8_t)oack;
    tt[12] = 0x50;
    tt[13] = oflags;
    tt[14] = 0xff;
    tt[15] = 0xff;
    if (body)
        memcpy(tt + 20, page, (size_t)body);
    peer->snxt = oseq + (uint32_t)body + ((oflags & 0x02) ? 1 : 0);
    uint32_t sum = 0;
    sum += ((uint32_t)out[12] << 8) | out[13];
    sum += ((uint32_t)out[14] << 8) | out[15];
    sum += ((uint32_t)out[16] << 8) | out[17];
    sum += ((uint32_t)out[18] << 8) | out[19];
    sum += 6u + (uint32_t)(20 + body);
    sum = cksum(tt, (size_t)(20 + body), sum);
    tt[16] = (uint8_t)(sum >> 8);
    tt[17] = (uint8_t)(sum & 0xff);
    return 40 + body;
}

int main(int argc, char **argv)
{
    const char *name = NULL;
    const char *addr = NULL;
    int seconds = 20, tcp_port = 0, nonblock = 0, no_ping = 0, drop = -1, oversize = 0;
    const char *touch = NULL;
    char *routes[16];
    int nroutes = 0;
    const char *addr6 = NULL;
    const char *routes6[4];
    int nroutes6 = 0;
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--seconds") && i + 1 < argc)
            seconds = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--tcp") && i + 1 < argc)
            tcp_port = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--nonblock"))
            nonblock = 1;
        else if (!strcmp(argv[i], "--no-ping"))
            no_ping = 1;
        else if (!strcmp(argv[i], "--touch") && i + 1 < argc)
            touch = argv[++i];
        else if (!strcmp(argv[i], "--addr6") && i + 1 < argc)
            addr6 = argv[++i];
        else if (!strcmp(argv[i], "--route6") && i + 1 < argc && nroutes6 < 4)
            routes6[nroutes6++] = argv[++i];
        else if (!strcmp(argv[i], "--oversize"))
            oversize = 1;
        else if (!strcmp(argv[i], "--drop") && i + 1 < argc)
            drop = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--down-first")) {
            name = ""; /* answered below: only the refusal is of interest */
        } else if (!name) {
            name = argv[i];
        } else if (!addr) {
            addr = argv[i];
        } else if (nroutes < 16) {
            routes[nroutes++] = argv[i];
        }
    }
    if (touch) {
        /* the sandbox question, asked of one path: may this program put a file
         * here at all. The answer is printed and nothing else is touched. */
        int f = open(touch, O_CREAT | O_WRONLY, 0600);
        if (f < 0) {
            fprintf(stderr, "ctun: %s: %s\n", touch, strerror(errno));
            return 1;
        }
        if (write(f, "x", 1) != 1) {
            fprintf(stderr, "ctun: %s: %s\n", touch, strerror(errno));
            close(f);
            return 1;
        }
        close(f);
        unlink(touch);
        printf("ctun: wrote %s\n", touch);
        return 0;
    }
    if (!name || !*name || !addr) {
        fprintf(stderr, "usage: ctun NAME ADDR/PREFIX [ROUTE/PREFIX ...] [--seconds N] [--tcp PORT]\n");
        return 2;
    }

    if (drop >= 0 && setuid((uid_t)drop) != 0) {
        fprintf(stderr, "ctun: setuid %d: %s\n", drop, strerror(errno));
        return 1;
    }
    int fd = open("/dev/net/tun", O_RDWR);
    if (fd < 0) {
        fprintf(stderr, "ctun: /dev/net/tun: %s\n", strerror(errno));
        return 1;
    }
    struct ifreq_t iff;
    memset(&iff, 0, sizeof(iff));
    snprintf(iff.name, sizeof(iff.name), "%s", name);
    iff.flags = IFF_TUN | IFF_NO_PI;
    if (ioctl(fd, TUNSETIFF, (unsigned long)&iff) != 0) {
        fprintf(stderr, "ctun: TUNSETIFF %s: %s\n", name, strerror(errno));
        return 1;
    }
    char line[64];
    snprintf(line, sizeof(line), "mtu 1420");
    if (conf(fd, line))
        return 1;
    snprintf(line, sizeof(line), "addr %s", addr);
    if (conf(fd, line))
        return 1;
    for (int i = 0; i < nroutes; i++) {
        snprintf(line, sizeof(line), "route %s", routes[i]);
        if (conf(fd, line))
            return 1;
    }
    if (addr6) {
        snprintf(line, sizeof(line), "addr6 %s", addr6);
        if (conf(fd, line))
            return 1;
    }
    for (int i = 0; i < nroutes6; i++) {
        snprintf(line, sizeof(line), "route6 %s", routes6[i]);
        if (conf(fd, line))
            return 1;
    }
    if (conf(fd, "up"))
        return 1;
    struct ifreq_t got;
    memset(&got, 0, sizeof(got));
    if (ioctl(fd, TUNGETIFF, (unsigned long)&got) == 0)
        printf("ctun: %s attached, flags 0x%x\n", got.name, got.flags);
    if (oversize) {
        /* one packet past the MTU: the write must come back EMSGSIZE, and
         * the tunnel must still be there to be answered afterwards. */
        unsigned long packet[400];
        memset(packet, 0, sizeof(packet));
        packet[0] = 0x45000000u + (400 * 8);
        ((unsigned char *)packet)[0] = 0x45;
        ssize_t w = write(fd, packet, sizeof(packet));
        if (w < 0 && errno == EMSGSIZE)
            printf("ctun: oversize write refused, EMSGSIZE\n");
        else {
            fprintf(stderr, "ctun: oversize write answered %zd: %s\n", w, strerror(errno));
            return 1;
        }
    }
    if (nonblock) {
        int fl = fcntl(fd, F_GETFL);
        if (fl < 0 || fcntl(fd, F_SETFL, fl | O_NONBLOCK) < 0)
            fprintf(stderr, "ctun: O_NONBLOCK refused\n");
    }

    static uint8_t pkt[65535];
    static uint8_t out[65535];
    struct tcp_peer peer;
    memset(&peer, 0, sizeof(peer));
    uint64_t rx = 0, tx = 0;
    time_t end = time(NULL) + seconds;
    while (time(NULL) < end) {
        struct pollfd pf = { .fd = fd, .events = POLLIN, .revents = 0 };
        int pr = poll(&pf, 1, 500);
        if (pr <= 0)
            continue;
        ssize_t n = read(fd, pkt, sizeof(pkt));
        if (n < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK)
                continue;
            printf("ctun: read: %s\n", strerror(errno));
            break;
        }
        if (n < 20)
            continue;
        rx++;
        int ihl = (pkt[0] & 0x0f) * 4;
        if (ihl < 20 || n < ihl)
            continue;
        if (pkt[9] == 1 && !no_ping) {
            uint16_t plen = (uint16_t)((pkt[2] << 8) | pkt[3]);
            if (plen > n || plen > (int)sizeof(out) || n < ihl + 8 || pkt[ihl] != 8)
                continue;
            memcpy(out, pkt, plen);
            memcpy(out + 12, pkt + 16, 4);
            memcpy(out + 16, pkt + 12, 4);
            out[8] = 64;
            out[ihl] = 0;
            out[ihl + 2] = 0;
            out[ihl + 3] = 0;
            out[10] = 0;
            out[11] = 0;
            uint16_t c = cksum(out + ihl, (size_t)plen - (size_t)ihl, 0);
            out[ihl + 2] = (uint8_t)(c >> 8);
            out[ihl + 3] = (uint8_t)(c & 0xff);
            c = cksum(out, (size_t)ihl, 0);
            out[10] = (uint8_t)(c >> 8);
            out[11] = (uint8_t)(c & 0xff);
            if (write(fd, out, plen) == plen)
                tx++;
        } else if (pkt[9] == 6 && tcp_port) {
            uint16_t dport = (uint16_t)((pkt[ihl + 2] << 8) | pkt[ihl + 3]);
            if (dport != (uint16_t)tcp_port)
                continue;
            int on = tcp_answer(pkt, (int)n, out, (int)sizeof(out), &peer, PAGE, (int)sizeof(PAGE) - 1);
            if (on > 0 && write(fd, out, (size_t)on) == on)
                tx++;
        }
    }
    printf("ctun: rx %llu tx %llu\n", (unsigned long long)rx, (unsigned long long)tx);
    if (conf(fd, "down"))
        return 1;
    close(fd);
    return 0;
}
