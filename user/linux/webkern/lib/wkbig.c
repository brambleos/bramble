#include <stddef.h>

__thread long wk_tls_counter = 5;
__thread char wk_tls_block[65536] = { 1 };
static __thread char wk_tls_zero[16384];

extern const char wk_blob[];
extern const char wk_blob_end[];

__asm__(".section .rodata.wkblob,\"a\"\n"
        ".global wk_blob\n"
        "wk_blob:\n"
        ".fill 62914560,1,0x5a\n"
        ".global wk_blob_end\n"
        "wk_blob_end:\n"
        ".byte 0x7e\n"
#if defined(__aarch64__)
        ".text\n"
        ".p2align 2\n"
        ".fill 2097152,4,0xd503201f\n"
        ".global wk_far\n"
        ".type wk_far, %function\n"
        "wk_far:\n"
        "  mov x0, #77\n"
        "  ret\n");
#else
        ".text\n"
        ".p2align 2\n"
        ".fill 2097152,1,0xC3\n"
        ".global wk_far\n"
        ".type wk_far, %function\n"
        "wk_far:\n"
        "  mov $0x4d, %eax\n"
        "  ret\n");
#endif

long wk_tls_bump(void) {
    wk_tls_zero[0]++;
    return ++wk_tls_counter + wk_tls_zero[1];
}

char *wk_tls_addr(void) {
    return wk_tls_block;
}

long wk_blob_sum(size_t step) {
    long s = 0;
    for (size_t i = 0; i < 62914560; i += step) s += wk_blob[i];
    return s + wk_blob_end[0];
}
