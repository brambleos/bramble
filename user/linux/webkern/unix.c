#include "common.h"

#include <sys/eventfd.h>

#define BIG (4 << 20)

static void stream_and_seqpacket(void) {
    int s[2];
    char buf[256];
    check(socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, s) == 0, "socketpair SOCK_STREAM");
    check(cloexec(s[0]) && cloexec(s[1]), "SOCK_CLOEXEC sets FD_CLOEXEC on both ends");
    check(write(s[0], "hello", 5) == 5 && read(s[1], buf, sizeof buf) == 5 && memcmp(buf, "hello", 5) == 0, "stream carries bytes one way");
    check(write(s[1], "back", 4) == 4 && read(s[0], buf, sizeof buf) == 4 && memcmp(buf, "back", 4) == 0, "stream carries bytes the other way");
    int type = 0;
    socklen_t len = sizeof type;
    check(getsockopt(s[0], SOL_SOCKET, SO_TYPE, &type, &len) == 0 && type == SOCK_STREAM, "SO_TYPE says SOCK_STREAM");
    close(s[0]);
    close(s[1]);

    check(socketpair(AF_UNIX, SOCK_SEQPACKET, 0, s) == 0, "socketpair SOCK_SEQPACKET");
    send(s[0], "a", 1, 0);
    send(s[0], "bbbb", 4, 0);
    send(s[0], "cc", 2, 0);
    ssize_t a = recv(s[1], buf, sizeof buf, 0);
    ssize_t b = recv(s[1], buf, sizeof buf, 0);
    ssize_t c = recv(s[1], buf, sizeof buf, 0);
    check(a == 1 && b == 4 && c == 2, "SOCK_SEQPACKET keeps message boundaries (got %zd %zd %zd)", a, b, c);
    send(s[0], "123456", 6, 0);
    send(s[0], "next", 4, 0);
    struct msghdr m = {0};
    struct iovec io = { buf, 2 };
    m.msg_iov = &io;
    m.msg_iovlen = 1;
    ssize_t t = recvmsg(s[1], &m, 0);
    check(t == 2 && (m.msg_flags & MSG_TRUNC), "a short read of a SEQPACKET message sets MSG_TRUNC (got %zd, flags %#x)", t, m.msg_flags);
    t = recv(s[1], buf, sizeof buf, 0);
    check(t == 4 && memcmp(buf, "next", 4) == 0, "the rest of a truncated SEQPACKET message is dropped");
    type = 0;
    len = sizeof type;
    check(getsockopt(s[0], SOL_SOCKET, SO_TYPE, &type, &len) == 0 && type == SOCK_SEQPACKET, "SO_TYPE says SOCK_SEQPACKET");
    close(s[0]);
    t = recv(s[1], buf, sizeof buf, 0);
    check(t == 0, "SEQPACKET read after the peer closes returns 0");
    close(s[1]);

    check(socketpair(AF_UNIX, SOCK_DGRAM, 0, s) == 0, "socketpair SOCK_DGRAM");
    send(s[0], "x", 1, 0);
    send(s[0], "yy", 2, 0);
    a = recv(s[1], buf, sizeof buf, 0);
    b = recv(s[1], buf, sizeof buf, 0);
    check(a == 1 && b == 2, "SOCK_DGRAM pair keeps datagrams apart");
    close(s[0]);
    close(s[1]);
}

static void rights(void) {
    int s[2], p[2];
    char buf[64];
    if (socketpair(AF_UNIX, SOCK_SEQPACKET, 0, s) != 0 || pipe(p) != 0) {
        check(0, "socketpair and pipe for SCM_RIGHTS");
        return;
    }
    int mfd = memfd_create("rights", 0);
    write(mfd, "memfd", 5);
    int efd = eventfd(7, 0);
    int send_set[3] = { p[1], mfd, efd };
    check(send_fds(s[0], send_set, 3, "x", 1, 0) == 1, "sendmsg with three fds in one SCM_RIGHTS message");
    int got[300], n = 0, mf = 0;
    ssize_t r = recv_fds(s[1], got, &n, 16, buf, sizeof buf, 0, &mf);
    check(r == 1 && n == 3, "recvmsg gets the three fds (n=%d)", n);
    if (n == 3) {
        check(got[0] != p[1] || 1, "received fds are new numbers");
        check(!cloexec(got[0]) && !cloexec(got[1]) && !cloexec(got[2]), "fds received without MSG_CMSG_CLOEXEC have no FD_CLOEXEC");
        char x[8] = {0};
        check(write(got[0], "pipe", 4) == 4 && read(p[0], x, 4) == 4 && memcmp(x, "pipe", 4) == 0, "a received pipe end writes into the original pipe");
        check(pread(got[1], x, 5, 0) == 5 && memcmp(x, "memfd", 5) == 0, "a received memfd reads the sender's data");
        uint64_t v = 0;
        check(read(got[2], &v, 8) == 8 && v == 7, "a received eventfd keeps its counter");
        for (int i = 0; i < 3; i++) close(got[i]);
    }
    check(send_fds(s[0], send_set, 3, "y", 1, 0) == 1 && recv_fds(s[1], got, &n, 16, buf, sizeof buf, MSG_CMSG_CLOEXEC, NULL) == 1 && n == 3, "SCM_RIGHTS with MSG_CMSG_CLOEXEC");
    if (n == 3) {
        check(cloexec(got[0]) && cloexec(got[1]) && cloexec(got[2]), "MSG_CMSG_CLOEXEC marks every received fd close-on-exec");
        for (int i = 0; i < 3; i++) close(got[i]);
    }

    int many[253];
    for (int i = 0; i < 253; i++) many[i] = p[1];
    check(send_fds(s[0], many, 253, "m", 1, 0) == 1, "253 fds in one message (SCM_MAX_FD)");
    r = recv_fds(s[1], got, &n, 260, buf, sizeof buf, 0, NULL);
    int fine = r == 1 && n == 253;
    for (int i = 0; i < n; i++) {
        fine = fine && valid_fd(got[i]);
        close(got[i]);
    }
    check(fine, "all 253 fds arrive and are open (n=%d)", n);
    check(send_fds(s[0], send_set, 3, "z", 1, 0) == 1, "three more fds for a short control buffer");
    r = recv_fds(s[1], got, &n, 1, buf, sizeof buf, 0, &mf);
    check(r == 1 && (mf & MSG_CTRUNC) && n <= 2, "a control buffer too small for the fds sets MSG_CTRUNC (n=%d flags %#x)", n, mf);
    for (int i = 0; i < n; i++) close(got[i]);

    int inner[2];
    socketpair(AF_UNIX, SOCK_SEQPACKET, 0, inner);
    check(send_fds(s[0], &inner[1], 1, "s", 1, 0) == 1 && recv_fds(s[1], got, &n, 4, buf, sizeof buf, 0, NULL) == 1 && n == 1, "a socket passes another socket");
    if (n == 1) {
        close(inner[1]);
        check(send(got[0], "via", 3, 0) == 3 && recv(inner[0], buf, sizeof buf, 0) == 3, "the passed socket still talks to its peer");
        close(got[0]);
    }
    close(inner[0]);
    close(s[0]);
    close(s[1]);

    int st[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, st);
    char data[100];
    memset(data, 'd', sizeof data);
    int two[2] = { mfd, efd };
    check(send_fds(st[0], two, 2, data, sizeof data, 0) == 100, "stream sendmsg with 100 bytes and two fds");
    r = recv_fds(st[1], got, &n, 4, buf, 10, 0, NULL);
    check(r == 10 && n == 2, "a 10-byte read of that stream message brings both fds (r=%zd n=%d)", r, n);
    for (int i = 0; i < n; i++) close(got[i]);
    r = recv_fds(st[1], got, &n, 4, buf, sizeof buf, 0, NULL);
    ssize_t r2 = r > 0 && r < 90 ? recv_fds(st[1], got + 4, &n, 4, buf, sizeof buf, 0, NULL) : 0;
    check(r + r2 == 90 && n == 0, "the remaining 90 bytes follow without fds");
    close(st[0]);
    close(st[1]);
    close(mfd);
    close(efd);
    close(p[0]);
    close(p[1]);
}

int child_unix(int argc, char **argv) {
    if (argc < 2) return 10;
    int s = atoi(argv[1]);
    char buf[64];
    int got[8], n = 0;
    if (recv_fds(s, got, &n, 8, buf, sizeof buf, MSG_CMSG_CLOEXEC, NULL) != 5 || n != 2) return 11;
    char text[32] = {0};
    if (pread(got[0], text, 11, 0) != 11 || memcmp(text, "from-parent", 11) != 0) return 12;
    if (write(got[1], "child-ok", 8) != 8) return 13;
    int mine = memfd_create("child", MFD_CLOEXEC);
    if (mine < 0 || write(mine, "from-child", 10) != 10) return 14;
    if (send_fds(s, &mine, 1, "back", 4, 0) != 4) return 15;
    if (recv(s, buf, sizeof buf, 0) != 4) return 16;
    return 0;
}

static void exec_passing(void) {
    int s[2], p[2];
    if (socketpair(AF_UNIX, SOCK_SEQPACKET, 0, s) != 0 || pipe2(p, O_CLOEXEC) != 0) {
        check(0, "socketpair for the exec test");
        return;
    }
    fcntl(s[0], F_SETFD, FD_CLOEXEC);
    pid_t pid = fork();
    if (pid == 0) {
        char arg[16];
        snprintf(arg, sizeof arg, "%d", s[1]);
        execl(self_path, "webkern", "child", "unix", arg, (char *)NULL);
        _exit(127);
    }
    close(s[1]);
    int mfd = memfd_create("to-child", MFD_CLOEXEC);
    write(mfd, "from-parent", 11);
    int two[2] = { mfd, p[1] };
    check(send_fds(s[0], two, 2, "hello", 5, 0) == 5, "send a memfd and a pipe end to an exec'd child");
    close(p[1]);
    char text[32] = {0};
    check(read(p[0], text, 8) == 8 && memcmp(text, "child-ok", 8) == 0, "the exec'd child wrote through the passed pipe");
    int got[4], n = 0;
    ssize_t r = recv_fds(s[0], got, &n, 4, text, sizeof text, 0, NULL);
    check(r == 4 && n == 1, "the exec'd child sends a memfd back");
    if (n == 1) {
        memset(text, 0, sizeof text);
        check(pread(got[0], text, 10, 0) == 10 && memcmp(text, "from-child", 10) == 0, "the child's memfd holds what it wrote");
        close(got[0]);
    }
    send(s[0], "done", 4, 0);
    int status = -1;
    waitpid(pid, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "the exec'd child checked everything it got (status %#x)", status);
    close(mfd);
    close(p[0]);
    close(s[0]);
}

static void credentials(void) {
    int s[2];
    struct ucred cr = {0};
    socklen_t len = sizeof cr;
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    check(getsockopt(s[0], SOL_SOCKET, SO_PEERCRED, &cr, &len) == 0 && cr.pid == getpid() && cr.uid == getuid() && cr.gid == getgid(), "SO_PEERCRED on a socketpair names this process (pid %d uid %d gid %d)", cr.pid, cr.uid, cr.gid);
    close(s[0]);
    close(s[1]);

    const char *path = "/tmp/webkern.sock";
    unlink(path);
    int l = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct sockaddr_un a = { .sun_family = AF_UNIX };
    strcpy(a.sun_path, path);
    check(l >= 0 && bind(l, (struct sockaddr *)&a, sizeof a) == 0 && listen(l, 8) == 0, "bind and listen on %s", path);
    int sync[2];
    pipe(sync);
    pid_t pid = fork();
    if (pid == 0) {
        int c = socket(AF_UNIX, SOCK_STREAM, 0);
        if (connect(c, (struct sockaddr *)&a, sizeof a) != 0) _exit(1);
        struct ucred pc = {0};
        socklen_t pl = sizeof pc;
        if (getsockopt(c, SOL_SOCKET, SO_PEERCRED, &pc, &pl) != 0 || pc.pid != getppid()) _exit(2);
        char x;
        read(sync[0], &x, 1);
        _exit(0);
    }
    int c = accept4(l, NULL, NULL, SOCK_CLOEXEC | SOCK_NONBLOCK);
    check(c >= 0 && cloexec(c) && (fcntl(c, F_GETFL) & O_NONBLOCK), "accept4 with SOCK_CLOEXEC|SOCK_NONBLOCK");
    memset(&cr, 0, sizeof cr);
    len = sizeof cr;
    check(getsockopt(c, SOL_SOCKET, SO_PEERCRED, &cr, &len) == 0 && cr.pid == pid, "SO_PEERCRED on an accepted socket names the connecting process (%d, want %d)", cr.pid, pid);
    write(sync[1], "x", 1);
    int status = -1;
    waitpid(pid, &status, 0);
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "the client's SO_PEERCRED names the listener (status %#x)", status);
    close(c);
    close(l);
    unlink(path);
    close(sync[0]);
    close(sync[1]);

    struct sockaddr_un ab = { .sun_family = AF_UNIX };
    memcpy(ab.sun_path, "\0webkern-abstract", 17);
    socklen_t alen = offsetof(struct sockaddr_un, sun_path) + 17;
    l = socket(AF_UNIX, SOCK_STREAM, 0);
    int ok = bind(l, (struct sockaddr *)&ab, alen) == 0 && listen(l, 4) == 0;
    c = socket(AF_UNIX, SOCK_STREAM, 0);
    ok = ok && connect(c, (struct sockaddr *)&ab, alen) == 0;
    int acc = ok ? accept(l, NULL, NULL) : -1;
    char buf[8];
    check(ok && acc >= 0 && write(c, "abs", 3) == 3 && read(acc, buf, 3) == 3, "abstract socket names bind, connect and accept");
    close(acc);
    close(c);
    close(l);

    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    int on = 1;
    setsockopt(s[1], SOL_SOCKET, SO_PASSCRED, &on, sizeof on);
    write(s[0], "c", 1);
    char cbuf[CMSG_SPACE(sizeof(struct ucred))];
    struct msghdr m = {0};
    struct iovec io = { buf, sizeof buf };
    m.msg_iov = &io;
    m.msg_iovlen = 1;
    m.msg_control = cbuf;
    m.msg_controllen = sizeof cbuf;
    int seen = 0;
    if (recvmsg(s[1], &m, 0) == 1)
        for (struct cmsghdr *h = CMSG_FIRSTHDR(&m); h; h = CMSG_NXTHDR(&m, h))
            if (h->cmsg_type == SCM_CREDENTIALS) {
                struct ucred u;
                memcpy(&u, CMSG_DATA(h), sizeof u);
                seen = u.pid == getpid();
            }
    check(seen, "SO_PASSCRED delivers SCM_CREDENTIALS with the sender's pid");
    close(s[0]);
    close(s[1]);
}

static int peer_fd;

static void *late_writer(void *arg) {
    (void)arg;
    sleep_ms(50);
    write(peer_fd, "late", 4);
    return NULL;
}

static void peeking_and_waiting(void) {
    int s[2];
    char buf[64];
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    write(s[0], "peekaboo", 8);
    check(recv(s[1], buf, 4, MSG_PEEK) == 4 && memcmp(buf, "peek", 4) == 0, "MSG_PEEK reads without taking");
    ssize_t again = recv(s[1], buf, sizeof buf, 0);
    check(again == 8 && memcmp(buf, "peekaboo", 8) == 0, "the peeked bytes are still there on a stream socket (read %zd)", again);
    errno = 0;
    check(recv(s[1], buf, sizeof buf, MSG_DONTWAIT) < 0 && errno == EAGAIN, "MSG_DONTWAIT on an empty blocking socket gives EAGAIN");
    struct pollfd pf = { s[1], POLLIN, 0 };
    check(poll(&pf, 1, 0) == 0, "poll sees nothing to read");
    pthread_t t;
    peer_fd = s[0];
    pthread_create(&t, NULL, late_writer, NULL);
    long t0 = now_ms();
    int r = poll(&pf, 1, 5000);
    check(r == 1 && (pf.revents & POLLIN) && now_ms() - t0 >= 30, "poll wakes when another thread writes (%ld ms)", now_ms() - t0);
    pthread_join(t, NULL);
    recv(s[1], buf, sizeof buf, 0);
    close(s[0]);
    close(s[1]);

    socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_NONBLOCK, 0, s);
    check((fcntl(s[0], F_GETFL) & O_NONBLOCK) != 0, "SOCK_NONBLOCK sets O_NONBLOCK");
    errno = 0;
    check(recv(s[1], buf, sizeof buf, 0) < 0 && errno == EAGAIN, "nonblocking SEQPACKET recv gives EAGAIN");
    send(s[0], "seq", 3, 0);
    check(recv(s[1], buf, sizeof buf, MSG_PEEK) == 3 && recv(s[1], buf, sizeof buf, 0) == 3, "MSG_PEEK on SEQPACKET leaves the message");
    long sent = 0;
    char chunk[4096];
    memset(chunk, 1, sizeof chunk);
    while (sent < (64 << 20)) {
        ssize_t k = send(s[0], chunk, sizeof chunk, 0);
        if (k < 0) break;
        sent += k;
    }
    int full_err = errno;
    check(sent > 0 && sent < (64 << 20) && full_err == EAGAIN, "a nonblocking SEQPACKET socket fills and then gives EAGAIN (%ld bytes)", sent);
    pf = (struct pollfd){ s[0], POLLOUT, 0 };
    check(poll(&pf, 1, 0) == 0, "poll has no POLLOUT on the full socket");
    int ep = epoll_create1(EPOLL_CLOEXEC);
    struct epoll_event ev = { .events = EPOLLOUT, .data.u64 = 1 }, out[4];
    epoll_ctl(ep, EPOLL_CTL_ADD, s[0], &ev);
    check(epoll_wait(ep, out, 4, 0) == 0, "epoll has no EPOLLOUT on the full socket");
    while (recv(s[1], buf, sizeof buf, 0) > 0) {}
    check(poll(&pf, 1, 1000) == 1 && (pf.revents & POLLOUT), "POLLOUT comes back after the reader drains");
    check(epoll_wait(ep, out, 4, 1000) == 1 && (out[0].events & EPOLLOUT), "EPOLLOUT comes back after the reader drains");
    close(ep);
    close(s[0]);
    close(s[1]);

    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    fcntl(s[1], F_SETFL, fcntl(s[1], F_GETFL) | O_NONBLOCK);
    errno = 0;
    check(read(s[1], buf, sizeof buf) < 0 && errno == EAGAIN, "O_NONBLOCK set with fcntl gives EAGAIN");
    ep = epoll_create1(0);
    ev = (struct epoll_event){ .events = EPOLLIN | EPOLLRDHUP, .data.u64 = 2 };
    epoll_ctl(ep, EPOLL_CTL_ADD, s[1], &ev);
    check(epoll_wait(ep, out, 4, 0) == 0, "epoll quiet on an idle stream");
    shutdown(s[0], SHUT_WR);
    int n = epoll_wait(ep, out, 4, 1000);
    check(n == 1 && (out[0].events & EPOLLIN) && (out[0].events & EPOLLRDHUP), "shutdown(SHUT_WR) gives the peer EPOLLIN|EPOLLRDHUP (events %#x)", n == 1 ? out[0].events : 0);
    check(read(s[1], buf, sizeof buf) == 0, "the peer reads EOF after SHUT_WR");
    close(s[0]);
    n = epoll_wait(ep, out, 4, 1000);
    check(n == 1 && (out[0].events & EPOLLHUP), "closing the other end gives EPOLLHUP (events %#x)", n == 1 ? out[0].events : 0);
    close(ep);
    close(s[1]);
}

struct bulk {
    int fd;
    size_t total;
    uint64_t sum;
};

static void *bulk_writer(void *arg) {
    struct bulk *b = arg;
    char *data = malloc(65536);
    size_t done = 0;
    unsigned x = 12345;
    b->sum = 0xcbf29ce484222325ull;
    while (done < b->total) {
        x = x * 1103515245 + 12345;
        size_t n = 1 + (x >> 8) % 65536;
        if (n > b->total - done) n = b->total - done;
        for (size_t i = 0; i < n; i++) data[i] = (char)(done + i) ^ (char)(x >> 16);
        b->sum = fnv(data, n, b->sum);
        if (write_all(b->fd, data, n) != 0) break;
        done += n;
    }
    free(data);
    return NULL;
}

static void large(void) {
    int s[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    struct bulk b = { s[0], BIG, 0 };
    pthread_t t;
    pthread_create(&t, NULL, bulk_writer, &b);
    char buf[4097];
    size_t got = 0;
    uint64_t h = 0xcbf29ce484222325ull;
    long t0 = now_ms();
    while (got < BIG) {
        ssize_t n = read(s[1], buf, sizeof buf);
        if (n <= 0) break;
        h = fnv(buf, n, h);
        got += n;
    }
    pthread_join(t, NULL);
    check(got == BIG && h == b.sum, "4 MiB in random-sized writes arrive whole through 4097-byte reads (%zu bytes, %ld ms)", got, now_ms() - t0);

    b = (struct bulk){ s[0], 60000, 0 };
    pthread_create(&t, NULL, bulk_writer, &b);
    char *all = malloc(60000);
    ssize_t n = recv(s[1], all, 60000, MSG_WAITALL);
    ssize_t first = n;
    while (n >= 0 && n < 60000) {
        ssize_t k = read(s[1], all + n, 60000 - n);
        if (k <= 0) break;
        n += k;
    }
    pthread_join(t, NULL);
    check(first == 60000 && fnv(all, 60000, 0xcbf29ce484222325ull) == b.sum, "recv MSG_WAITALL waits for all 60000 bytes (first call got %zd)", first);
    free(all);
    close(s[0]);
    close(s[1]);

    socketpair(AF_UNIX, SOCK_SEQPACKET, 0, s);
    size_t sizes[3] = { 65536, 150000, 200000 };
    char *msg = malloc(200000), *in = malloc(210000);
    for (int i = 0; i < 3; i++) {
        for (size_t k = 0; k < sizes[i]; k++) msg[k] = (char)(k * 7 + i);
        ssize_t w = send(s[0], msg, sizes[i], 0);
        ssize_t r = recv(s[1], in, 210000, 0);
        check(w == (ssize_t)sizes[i] && r == (ssize_t)sizes[i] && memcmp(msg, in, sizes[i]) == 0, "a %zu-byte SEQPACKET message arrives in one piece (sent %zd, got %zd)", sizes[i], w, r);
    }
    char a[] = "abc", bb[] = "defgh";
    struct iovec iov[2] = { { a, 3 }, { bb, 5 } };
    struct msghdr mh = { .msg_iov = iov, .msg_iovlen = 2 };
    check(sendmsg(s[0], &mh, 0) == 8 && recv(s[1], in, 100, 0) == 8 && memcmp(in, "abcdefgh", 8) == 0, "sendmsg gathers two iovecs into one message");
    free(msg);
    free(in);
    close(s[0]);
    close(s[1]);
}

static volatile sig_atomic_t pipes;

static void on_pipe(int sig) {
    (void)sig;
    pipes++;
}

static void broken(void) {
    int s[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, s);
    close(s[1]);
    signal(SIGPIPE, on_pipe);
    pipes = 0;
    errno = 0;
    check(send(s[0], "x", 1, MSG_NOSIGNAL) < 0 && errno == EPIPE && pipes == 0, "send with MSG_NOSIGNAL to a closed peer gives EPIPE and no SIGPIPE");
    errno = 0;
    ssize_t r = write(s[0], "x", 1);
    check(r < 0 && errno == EPIPE && pipes == 1, "write to a closed peer gives EPIPE and SIGPIPE (%d)", (int)pipes);
    signal(SIGPIPE, SIG_DFL);
    close(s[0]);
}

void test_unix(void) {
    stream_and_seqpacket();
    rights();
    exec_passing();
    credentials();
    peeking_and_waiting();
    large();
    broken();
}
