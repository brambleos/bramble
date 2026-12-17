/* Auxv probe for the Wyse glibc port: prints the entries the glibc runtime
 * needs, then reads AT_EXECFN the way glibc does. Built twice: PIE and, with
 * -no-pie, as ET_EXEC, to show how Bramble's x86 exec treats each shape. */
#include <stdio.h>
#include <sys/auxv.h>

int main(void)
{
    printf("AT_HWCAP %lx\n", getauxval(AT_HWCAP));
    printf("AT_PLATFORM %s\n", (const char *)getauxval(AT_PLATFORM));
    printf("AT_PAGESZ %lx\n", getauxval(AT_PAGESZ));
    printf("AT_BASE %lx\n", getauxval(AT_BASE));
    printf("AT_PHDR %lx\n", getauxval(AT_PHDR));
    printf("AT_ENTRY %lx\n", getauxval(AT_ENTRY));
    printf("AT_SYSINFO_EHDR %lx\n", getauxval(AT_SYSINFO_EHDR));
    printf("AT_SECURE %lx\n", getauxval(AT_SECURE));
    printf("AT_UID %lx getuid would match\n", getauxval(AT_UID));
    unsigned long fn = getauxval(AT_EXECFN);
    printf("AT_EXECFN %lx\n", fn);
    if (fn) {
        const char *s = (const char *)fn;
        printf("AT_EXECFN reads as:");
        for (int i = 0; i < 80 && s[i]; i++)
            putchar(s[i] == '/' || (s[i] >= '0' && s[i] <= '9') || (s[i] >= 'a' && s[i] <= 'z') || (s[i] >= 'A' && s[i] <= 'Z') || s[i] == '.' || s[i] == '-' || s[i] == '_' ? s[i] : '?');
        printf("\n");
    }
    printf("gprobe: done\n");
    return 0;
}
