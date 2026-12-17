/* The same six-line launcher as python3-launcher.c, for the amd64 tree, built
 * on the Mac with zig (no Docker, no Python.h): Py_BytesMain's prototype is
 * declared here and the link is made against a stub library with the real
 * soname, so the program asks for Debian's libpython3.13.so.1.0 at run time. */
int Py_BytesMain(int argc, char **argv);

int main(int argc, char **argv)
{
    return Py_BytesMain(argc, argv);
}
