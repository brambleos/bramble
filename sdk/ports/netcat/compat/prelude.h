#ifndef BRAMBLE_NETCAT_PRELUDE_H
#define BRAMBLE_NETCAT_PRELUDE_H
#include <stddef.h>
int b64_ntop(const unsigned char *src, size_t srclength, char *target, size_t targsize);
#define IPTOS_DSCP_VA 0xb0
#endif
