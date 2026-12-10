GL ?= ../../../build/libs/root/usr
GCC ?= ../../../build/gcc/out/usr
OUT ?= gears

$(OUT): main.c
	$(CC) -O2 -Wall -s -I$(GL)/include main.c -o $(OUT) -L$(GL)/lib -lEGL -lGLESv2 $(GCC)/lib64/libstdc++.a $(GCC)/lib/gcc/aarch64-linux-musl/16.2.0/libgcc.a -lm -pthread
