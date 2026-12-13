#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define CHUNK (1 << 20)

static uint64_t words[CHUNK / 8];

static uint64_t word_at(uint64_t i, uint64_t seed) {
    uint64_t x = (i + 1) * 0x9E3779B97F4A7C15ull ^ seed * 0xD1B54A32D192ED03ull;
    x ^= x >> 31;
    x *= 0xBF58476D1CE4E5B9ull;
    return x ^ (x >> 29);
}

static uint64_t mix(uint64_t sum, uint64_t w) {
    return (sum ^ w) * 0x100000001B3ull;
}

static int put(const char *path, uint64_t mb, uint64_t seed) {
    int fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0) return perror(path), 1;
    uint64_t sum = 0xCBF29CE484222325ull;
    for (uint64_t c = 0; c < mb; c++) {
        for (uint64_t i = 0; i < CHUNK / 8; i++) {
            words[i] = word_at(c * (CHUNK / 8) + i, seed);
            sum = mix(sum, words[i]);
        }
        for (size_t at = 0; at < CHUNK;) {
            ssize_t w = write(fd, (char *)words + at, CHUNK - at);
            if (w <= 0) return perror("write"), 1;
            at += (size_t)w;
        }
    }
    if (fsync(fd) != 0 || close(fd) != 0) return perror("fsync"), 1;
    printf("wrote %s %llu MiB sum %016llx\n", path, (unsigned long long)mb, (unsigned long long)sum);
    return 0;
}

static int sum(const char *path, uint64_t mb, uint64_t seed) {
    int fd = open(path, O_RDONLY);
    struct stat st;
    if (fd < 0 || fstat(fd, &st) != 0) return printf("missing %s\n", path), 1;
    if ((uint64_t)st.st_size != mb * CHUNK) return printf("differs %s: %lld bytes\n", path, (long long)st.st_size), 1;
    uint64_t s = 0xCBF29CE484222325ull;
    for (uint64_t c = 0; c < mb; c++) {
        for (size_t at = 0; at < CHUNK;) {
            ssize_t r = read(fd, (char *)words + at, CHUNK - at);
            if (r <= 0) return printf("short read in %s at %llu\n", path, (unsigned long long)(c * CHUNK + at)), 1;
            at += (size_t)r;
        }
        for (uint64_t i = 0; i < CHUNK / 8; i++) {
            if (words[i] != word_at(c * (CHUNK / 8) + i, seed)) return printf("differs %s at byte %llu\n", path, (unsigned long long)(c * CHUNK + i * 8)), 1;
            s = mix(s, words[i]);
        }
    }
    close(fd);
    printf("same %s %llu MiB sum %016llx\n", path, (unsigned long long)mb, (unsigned long long)s);
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, 0, _IOLBF, 0);
    if (argc != 5 || (strcmp(argv[1], "write") != 0 && strcmp(argv[1], "sum") != 0)) {
        fprintf(stderr, "usage: cgrow write|sum FILE MIB SEED\n");
        return 2;
    }
    uint64_t mb = strtoull(argv[3], 0, 0), seed = strtoull(argv[4], 0, 0);
    return strcmp(argv[1], "write") == 0 ? put(argv[2], mb, seed) : sum(argv[2], mb, seed);
}
