#include <stdio.h>
#include <string.h>

int scale(int x);
int scale_at(int *p);

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "crash") == 0) {
        printf("about to crash in a library\n");
        fflush(stdout);
        return scale_at(0);
    }
    printf("scaled %d\n", scale(14));
    return 0;
}
