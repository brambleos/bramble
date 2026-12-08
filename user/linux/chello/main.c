#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    printf("Hello from C on Bramble, pi is about %.4f\n", 3.14159265);
    for (int i = 0; i < argc; i++) {
        printf("argv[%d] %s\n", i, argv[i]);
    }
    const char *home = getenv("HOME");
    printf("HOME %s\n", home ? home : "unset");
    size_t size = 10u << 20;
    unsigned char *block = malloc(size);
    if (!block) {
        printf("malloc of %zu bytes failed\n", size);
        return 1;
    }
    memset(block, 0x5A, size);
    unsigned long sum = 0;
    for (size_t i = 0; i < size; i += 4096) {
        sum += block[i];
    }
    free(block);
    printf("malloc of %zu bytes, checksum %lu\n", size, sum);
    char line[256];
    if (fgets(line, sizeof line, stdin)) {
        line[strcspn(line, "\r\n")] = 0;
        printf("read %zu bytes\n", strlen(line));
    } else {
        printf("read nothing\n");
    }
    return 5;
}
