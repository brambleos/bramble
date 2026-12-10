#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <termios.h>
#include <unistd.h>
#include <sys/random.h>
#include "bsd/stdlib.h"
#include "bsd/readpassphrase.h"

long long strtonum(const char *nptr, long long minval, long long maxval, const char **errstr)
{
	char *end;
	long long v;

	if (minval > maxval) {
		errno = EINVAL;
		*errstr = "invalid";
		return 0;
	}
	errno = 0;
	v = strtoll(nptr, &end, 10);
	if (end == nptr || *end != '\0') {
		errno = EINVAL;
		*errstr = "invalid";
		return 0;
	}
	if ((v == LLONG_MIN && errno == ERANGE) || v < minval) {
		errno = ERANGE;
		*errstr = "too small";
		return 0;
	}
	if ((v == LLONG_MAX && errno == ERANGE) || v > maxval) {
		errno = ERANGE;
		*errstr = "too large";
		return 0;
	}
	*errstr = NULL;
	return v;
}

uint32_t arc4random_uniform(uint32_t upper_bound)
{
	uint32_t r, min;

	if (upper_bound < 2)
		return 0;
	min = -upper_bound % upper_bound;
	for (;;) {
		if (getrandom(&r, sizeof(r), 0) != sizeof(r))
			continue;
		if (r >= min)
			return r % upper_bound;
	}
}

char *readpassphrase(const char *prompt, char *buf, size_t bufsiz, int flags)
{
	struct termios old, quiet;
	int fd, restore = 0;
	size_t n = 0;
	char c;

	if (bufsiz == 0) {
		errno = EINVAL;
		return NULL;
	}
	fd = open("/dev/tty", O_RDWR);
	if (fd < 0) {
		if (flags & RPP_REQUIRE_TTY) {
			errno = ENOTTY;
			return NULL;
		}
		fd = STDIN_FILENO;
	}
	(void)write(fd == STDIN_FILENO ? STDERR_FILENO : fd, prompt, strlen(prompt));
	if (tcgetattr(fd, &old) == 0) {
		quiet = old;
		quiet.c_lflag &= ~(ECHO | ECHONL);
		restore = tcsetattr(fd, TCSAFLUSH, &quiet) == 0;
	}
	while (read(fd, &c, 1) == 1 && c != '\n' && c != '\r') {
		if (n + 1 < bufsiz)
			buf[n++] = c;
	}
	buf[n] = '\0';
	if (restore)
		tcsetattr(fd, TCSAFLUSH, &old);
	(void)write(fd == STDIN_FILENO ? STDERR_FILENO : fd, "\n", 1);
	if (fd != STDIN_FILENO)
		close(fd);
	return buf;
}

static const char b64[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

int b64_ntop(const unsigned char *src, size_t srclength, char *target, size_t targsize)
{
	size_t out = 0;

	while (srclength > 0) {
		unsigned char in[3] = {0, 0, 0};
		size_t take = srclength < 3 ? srclength : 3, i;

		for (i = 0; i < take; i++)
			in[i] = src[i];
		src += take;
		srclength -= take;
		if (out + 4 >= targsize)
			return -1;
		target[out++] = b64[in[0] >> 2];
		target[out++] = b64[((in[0] & 0x03) << 4) | (in[1] >> 4)];
		target[out++] = take > 1 ? b64[((in[1] & 0x0f) << 2) | (in[2] >> 6)] : '=';
		target[out++] = take > 2 ? b64[in[2] & 0x3f] : '=';
	}
	if (out >= targsize)
		return -1;
	target[out] = '\0';
	return (int)out;
}
