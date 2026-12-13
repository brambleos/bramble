/* A .data pointer table: the words array is built from addresses, so the
   loader has to fix it up with R_X86_64_RELATIVE before main runs. */
#include <stdio.h>

extern const char *const words[3];
long tally(void);

const char *const words[3] = {"alpha", "bravo", "charlie"};

int main(int argc, char **argv) {
    volatile int pick = argc & 2;
    printf("%ld %s\n", tally(), words[pick]);
    return argv == (void *)0;
}
