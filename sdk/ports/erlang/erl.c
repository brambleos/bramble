#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#define ROOT "/usr/lib/erlang"
#define BIN ROOT "/erts-" ERTS "/bin"

int main(int argc, char **argv)
{
    (void)argc;
    setenv("ROOTDIR", ROOT, 1);
    setenv("BINDIR", BIN, 1);
    setenv("EMU", "beam", 1);
    setenv("PROGNAME", "erl", 1);
    argv[0] = BIN "/erlexec";
    execv(argv[0], argv);
    perror(argv[0]);
    return 127;
}
