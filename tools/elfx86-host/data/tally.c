extern const char *const words[3];
long tally(void) {
    long n = 0;
    for (int i = 0; i < 3; i++)
        for (const char *s = words[i]; *s; s++) n += (unsigned char) *s;
    return n;
}
