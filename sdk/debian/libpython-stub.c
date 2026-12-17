/* Link-time stand-in for Debian's libpython3.13.so.1.0 (the amd64 launcher). */
int Py_BytesMain(int argc, char **argv)
{
    (void)argc;
    (void)argv;
    return 0;
}
