// The raw-ptrace self-test (user/linux/cdebug/check.c) as its own stage 3
// program: one entry in the gate, one honest line. The include pulls in the
// whole file, so the x86 branches (#if defined(__aarch64__) ... #else) that
// check.c already carries are what runs on the Wyse.
#include "../cdebug/check.c"
