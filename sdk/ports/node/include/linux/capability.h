#ifndef BRAMBLE_LINUX_CAPABILITY_H
#define BRAMBLE_LINUX_CAPABILITY_H
#include <stdint.h>
#define _LINUX_CAPABILITY_VERSION_3 0x20080522
#define _LINUX_CAPABILITY_U32S_3 2
typedef struct __user_cap_header_struct {
    uint32_t version;
    int pid;
} *cap_user_header_t;
typedef struct __user_cap_data_struct {
    uint32_t effective;
    uint32_t permitted;
    uint32_t inheritable;
} *cap_user_data_t;
#define CAP_NET_BIND_SERVICE 10
#define CAP_LAST_CAP 40
#define cap_valid(x) ((x) >= 0 && (x) <= CAP_LAST_CAP)
#define CAP_TO_INDEX(x) ((x) >> 5)
#define CAP_TO_MASK(x) (1U << ((x) & 31))
#endif
