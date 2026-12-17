/*
 * Where the fast clock path goes wrong, one line at a time. Every step flushes
 * before it runs, so the last line printed names the access that faulted, and a
 * line that is wrong names the value that is wrong. Used to debug the x86
 * image; the aarch64 one is the same file.
 */
#include <stdio.h>
#include <stdint.h>
#include <time.h>
#include <errno.h>
#include <sys/auxv.h>
#include <sys/syscall.h>
#include <unistd.h>

#define OFF_SEQ 8
#define OFF_MODE 16
#define OFF_SHIFT 20
#define OFF_MULT 24
#define OFF_CNTVCT 80
#define OFF_CNTVCT 56

static uint32_t rd32(unsigned long base, long off) { return *(volatile uint32_t *)(base + off); }
static uint64_t rd64(unsigned long base, long off) { return *(volatile uint64_t *)(base + off); }

int main(void) {
    unsigned long ehdr = getauxval(AT_SYSINFO_EHDR);
    printf("probe: step1 auxv_sysinfo_ehdr %lu\n", ehdr);
    fflush(stdout);
    if (!ehdr)
        return 0;
    printf("probe: step2 code_magic %08x\n", rd32(ehdr, 0));
    fflush(stdout);
    printf("probe: step3 data_magic %08x mode %u seq %u mult %llu shift %u cntvct_delta %lld\n",
           rd32(ehdr + 0x1000, OFF_MODE - 8), rd32(ehdr + 0x1000, OFF_MODE), rd32(ehdr + 0x1000, OFF_SEQ) & 1u,
           (unsigned long long)rd64(ehdr + 0x1000, OFF_MULT), (unsigned long long)rd32(ehdr + 0x1000, OFF_SHIFT),
           (long long)rd64(ehdr + 0x1000, OFF_CNTVCT));
    fflush(stdout);
    struct timespec a, b;
    int rc = clock_gettime(CLOCK_MONOTONIC, &a);
    printf("probe: step4 clock_gettime rc %d tv %ld.%09ld errno %d\n", rc, (long)a.tv_sec, a.tv_nsec, rc ? errno : 0);
    fflush(stdout);
    int sr = syscall(SYS_clock_gettime, CLOCK_MONOTONIC, &b);
    long drift = (a.tv_sec - b.tv_sec) * 1000000000L + (a.tv_nsec - b.tv_nsec);
    printf("probe: step5 syscall rc %d drift %ld\n", sr, drift);
    fflush(stdout);
    return 0;
}
