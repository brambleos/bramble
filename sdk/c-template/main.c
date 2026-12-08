#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv) {
    printf("Hello from {{name}} on Bramble\n");
    const char *home = getenv("HOME");
    printf("HOME %s\n", home ? home : "unset");
    for (int i = 1; i < argc; i++) {
        printf("argument %s\n", argv[i]);
    }
    return 0;
}
