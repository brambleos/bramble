#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv)
{
	const char *base = strrchr(argv[0], '/');
	char **args = calloc((size_t)argc + 2, sizeof *args);
	int n = 0;

	base = base ? base + 1 : argv[0];
	if (!args)
		return 127;
	args[n++] = "git";
	if (strncmp(base, "git-", 4) == 0)
		args[n++] = (char *)base + 4;
	for (int i = 1; i < argc; i++)
		args[n++] = argv[i];
	args[n] = NULL;
	execv("/usr/bin/git", args);
	perror("/usr/bin/git");
	return 127;
}
