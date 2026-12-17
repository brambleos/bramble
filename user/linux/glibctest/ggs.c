#include <stdio.h>
#include <sys/auxv.h>
#ifdef __x86_64__
#include <asm/prctl.h>
#include <sys/syscall.h>
#include <unistd.h>
static unsigned long rdgs(void)
{
    unsigned long v;
    asm("rdgsbase %0" : "=r"(v));
    return v;
}
#endif
int main(int argc, char **argv)
{
#ifdef __x86_64__
    unsigned long base = 0x7f8400000000UL;
    if (argc > 1) { base = 0; }
    printf("gs before %lx\n", rdgs());
    if (argc > 2) {
        asm volatile("wrgsbase %0" :: "r"(base));
        printf("wrgsbase %lx done, gs now %lx\n", base, rdgs());
    } else {
        int rc = syscall(SYS_arch_prctl, ARCH_SET_GS, base);
        printf("arch_prctl(ARCH_SET_GS, %lx) rc %d\n", base, rc);
    }
    printf("gs now %lx; spinning so a ring-3 interrupt lands\n", rdgs());
    for (volatile long i = 0; i < 300000000L; i++) { }
    printf("ggs: survived\n");
#else
    (void)argv;
#endif
    return 0;
}
