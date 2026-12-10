#ifndef BRAMBLE_BSD_STDLIB_H
#define BRAMBLE_BSD_STDLIB_H
#include <stdlib.h>
#include <stdint.h>
long long strtonum(const char *nptr, long long minval, long long maxval, const char **errstr);
uint32_t arc4random_uniform(uint32_t upper_bound);
#endif
