#ifndef BRAMBLE_BSD_READPASSPHRASE_H
#define BRAMBLE_BSD_READPASSPHRASE_H
#include <stddef.h>
#define RPP_ECHO_OFF 0x00
#define RPP_REQUIRE_TTY 0x02
char *readpassphrase(const char *prompt, char *buf, size_t bufsiz, int flags);
#endif
