#include <stdio.h>
#include <stdlib.h>

static int square(int x)
{
    int y = x * x;
    return y;
}

static int total(int n)
{
    int sum = 0;
    for (int i = 1; i <= n; i++)
        sum += square(i);
    return sum;
}

int main(int argc, char **argv)
{
    int n = argc > 1 ? atoi(argv[1]) : 4;
    printf("total %d\n", total(n));
    return 0;
}
