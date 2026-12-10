#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#define REQ(nr, size) _IOC(_IOC_READ | _IOC_WRITE, 'd', (nr), (size))
#define GEM_CLOSE _IOC(_IOC_WRITE, 'd', 0x09, 8)
#define SUBMIT_CL REQ(0x40, 176)
#define WAIT_SEQNO REQ(0x41, 16)
#define CREATE_BO REQ(0x43, 16)
#define MMAP_BO REQ(0x44, 16)
#define CREATE_SHADER_BO REQ(0x45, 24)
#define GET_PARAM REQ(0x47, 16)
#define GET_TILING REQ(0x49, 16)

static int bad;

static void check(int ok, const char *what)
{
    printf("%s %s\n", ok ? "ok" : "BAD", what);
    bad += !ok;
}

static void put32(unsigned char *b, int at, uint32_t v)
{
    memcpy(b + at, &v, 4);
}

static void put64(unsigned char *b, int at, uint64_t v)
{
    memcpy(b + at, &v, 8);
}

static uint32_t get32(const unsigned char *b, int at)
{
    uint32_t v;
    memcpy(&v, b + at, 4);
    return v;
}

static uint64_t get64(const unsigned char *b, int at)
{
    uint64_t v;
    memcpy(&v, b + at, 8);
    return v;
}

static int call(int fd, unsigned long req, void *arg)
{
    return ioctl(fd, req, arg) == 0 ? 0 : -errno;
}

static uint32_t create_bo(int fd, uint32_t size)
{
    unsigned char a[16] = {0};
    put32(a, 0, size);
    return call(fd, CREATE_BO, a) == 0 ? get32(a, 8) : 0;
}

static int map_offset(int fd, uint32_t handle, uint64_t *offset)
{
    unsigned char a[16] = {0};
    int r;
    put32(a, 0, handle);
    r = call(fd, MMAP_BO, a);
    *offset = get64(a, 8);
    return r;
}

static int shader(int fd, const uint64_t *code, uint32_t size, uint32_t *handle)
{
    unsigned char a[24] = {0};
    int r;
    put32(a, 0, size);
    put64(a, 8, (uintptr_t)code);
    r = call(fd, CREATE_SHADER_BO, a);
    *handle = get32(a, 16);
    return r;
}

static int submit(int fd, uint32_t *handles, uint32_t count, uint32_t flags, uint32_t bin_size, int colour, uint64_t *seqno)
{
    int r;
    static unsigned char bin[64];
    unsigned char a[176] = {0};
    put64(a, 0, (uintptr_t)bin);
    put64(a, 24, (uintptr_t)handles);
    put32(a, 32, bin_size);
    put32(a, 48, count);
    put32(a, 52, 32 | 32 << 16);
    put32(a, 60, ~0u);
    if (colour) {
        put32(a, 72, 0);
        put32(a, 80, 1 << 2);
        put32(a, 132, 0xff0000ff);
        put32(a, 136, 0xff0000ff);
        flags |= 1;
    } else {
        put32(a, 72, ~0u);
    }
    put32(a, 84, ~0u);
    put32(a, 96, ~0u);
    put32(a, 108, ~0u);
    put32(a, 120, ~0u);
    put32(a, 148, flags);
    r = call(fd, SUBMIT_CL, a);
    *seqno = get64(a, 152);
    return r;
}

int main(int argc, char **argv)
{
    int pixels = !(argc > 1 && strcmp(argv[1], "--no-pixels") == 0);
    static const uint64_t good[] = {0x300009e7009e7000ull, 0x100009e7009e7000ull, 0x100009e7009e7000ull};
    static const uint64_t loop[] = {0x100009e7009e7000ull, 0x100009e7009e7000ull};
    unsigned char p[16] = {0};
    int fd = open("/dev/dri/card0", O_RDWR | O_CLOEXEC), other;
    uint32_t bo, sh = 0, stranger;
    uint64_t off = 0, sh_off = 0;
    volatile uint32_t *map;
    check(fd >= 0, "open /dev/dri/card0");
    if (fd < 0) {
        puts("v3d test: FAILED");
        return 1;
    }
    check(call(fd, GET_PARAM, p) == 0 && get64(p, 8) == 0x02443356, "GET_PARAM reads IDENT0");
    put32(p, 0, 99);
    check(call(fd, GET_PARAM, p) == -EINVAL, "an unknown parameter is refused");
    check(call(fd, _IOC(_IOC_READ | _IOC_WRITE, 'd', 0x43, 24), p) == -EINVAL, "a request with the wrong size is refused");
    check(ioctl(fd, TIOCGWINSZ, p) != 0, "a terminal request is refused");
    bo = create_bo(fd, 5000);
    check(bo != 0, "CREATE_BO");
    check(create_bo(fd, 0) == 0 && create_bo(fd, 1u << 30) == 0, "empty and 1 GiB buffers are refused");
    check(map_offset(fd, bo, &off) == 0, "MMAP_BO");
    map = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, fd, off);
    check(map != MAP_FAILED, "mmap of the buffer");
    if (map != MAP_FAILED) {
        check(map[0] == 0 && map[2047] == 0, "a new buffer is zeroed");
        map[0] = 0x12345678;
        map[2047] = 0x9abcdef0;
        check(map[0] == 0x12345678 && map[2047] == 0x9abcdef0, "writes through the mapping read back");
    }
    check(mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, off) == MAP_FAILED, "a private mapping is refused");
    check(mmap(NULL, 4096, PROT_READ | PROT_EXEC, MAP_SHARED, fd, off) == MAP_FAILED, "an executable mapping is refused");
    check(mmap(NULL, 16384, PROT_READ, MAP_SHARED, fd, off) == MAP_FAILED, "a mapping longer than the buffer is refused");
    check(mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, off + 4096) == MAP_FAILED, "a mapping at an offset into the buffer is refused");
    check(mmap(NULL, 4096, PROT_READ, MAP_SHARED, fd, (uint64_t)4242 << 32) == MAP_FAILED, "a made-up offset is refused");
    check(shader(fd, loop, sizeof loop, &sh) == -EINVAL, "a shader without an end is refused");
    check(shader(fd, good, 20, &sh) == -EINVAL, "a shader of a size that is not whole instructions is refused");
    check(shader(fd, good, sizeof good, &sh) == 0 && sh != 0, "a valid shader is accepted");
    check(map_offset(fd, sh, &sh_off) == -EINVAL, "a shader cannot be mapped");
    other = open("/dev/dri/card0", O_RDWR | O_CLOEXEC);
    check(other >= 0, "a second client opens the device");
    check(map_offset(other, bo, &sh_off) == -EINVAL, "another client cannot use the first client's handle");
    check(mmap(NULL, 4096, PROT_READ, MAP_SHARED, other, off) == MAP_FAILED, "another client cannot map the first client's buffer");
    create_bo(other, 4096);
    create_bo(other, 4096);
    stranger = create_bo(other, 4096);
    {
        unsigned char c[8] = {0};
        uint64_t mine = 0, theirs = 0;
        put32(c, 0, stranger);
        check(stranger == 3 && call(fd, GEM_CLOSE, c) == -EINVAL, "a client cannot close another client's handle");
        check(map_offset(fd, 1, &mine) == 0 && map_offset(other, 1, &theirs) == 0 && mine != theirs, "each client has its own handle numbers");
    }
    {
        uint32_t handles[2] = {bo, 77};
        uint64_t seqno = 0;
        unsigned char w[16] = {0};
        check(submit(fd, handles, 2, 0, 0, 1, &seqno) == -EINVAL, "a job naming an unknown handle is refused");
        check(submit(fd, handles, 1, 0x80, 0, 1, &seqno) == -EINVAL, "a job with unknown flags is refused");
        check(submit(fd, handles, 1, 0, 1u << 30, 1, &seqno) == -EINVAL, "a job with a 1 GiB binning list is refused");
        check(submit(fd, handles, 1, 0, 8, 1, &seqno) == -EINVAL, "a binning list of zeros is refused");
        check(submit(fd, handles, 1, 0, 0, 0, &seqno) == -EINVAL, "a job that writes nothing is refused");
        check(submit(fd, handles, 1, 0, 0, 1, &seqno) == 0 && seqno > 0, "a job that clears a 32x32 buffer is accepted");
        put64(w, 0, seqno);
        put64(w, 8, 1000000000);
        check(call(fd, WAIT_SEQNO, w) == 0, "WAIT_SEQNO sees it finish");
        if (map != MAP_FAILED && pixels)
            check(map[0] == 0xff0000ff && map[1023] == 0xff0000ff && map[2047] == 0x9abcdef0, "the GPU cleared the buffer and nothing past it");
        put64(w, 0, 1ull << 40);
        check(call(fd, WAIT_SEQNO, w) == -EINVAL, "waiting for a job that was never submitted is refused");
        put32(p, 0, 12345);
        check(call(fd, GET_TILING, p) == -ENOENT, "GET_TILING of a missing handle gives ENOENT");
    }
    {
        unsigned char c[8] = {0};
        put32(c, 0, bo);
        check(call(fd, GEM_CLOSE, c) == 0, "GEM_CLOSE");
        check(call(fd, GEM_CLOSE, c) == -EINVAL, "closing it twice is refused");
        if (map != MAP_FAILED)
            check(map[0] == 0x12345678, "the mapping keeps the buffer after its handle is closed");
    }
    if (map != MAP_FAILED)
        munmap((void *)map, 8192);
    close(other);
    close(fd);
    puts(bad ? "v3d test: FAILED" : "v3d test: all ok");
    return bad != 0;
}
