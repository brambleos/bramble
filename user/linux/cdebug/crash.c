#include <stdio.h>

static int *nowhere;

static void deeper(int n)
{
    if (n == 0)
        *nowhere = 42;
    else
        deeper(n - 1);
}

int main(void)
{
    printf("about to crash\n");
    fflush(stdout);
    deeper(3);
    return 0;
}
