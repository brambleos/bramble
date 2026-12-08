CFLAGS ?= -O2 -Wall

portdemo: main.o libstats.a
	$(CC) $(CFLAGS) -o $@ main.o libstats.a

libstats.a: stats.o
	$(AR) rcs $@ stats.o

%.o: %.c stats.h
	$(CC) $(CFLAGS) -c $< -o $@

clean:
	rm -f portdemo *.o libstats.a portdemo.app
