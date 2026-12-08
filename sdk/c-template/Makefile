NAME := {{name}}
CC := zig cc
CFLAGS := -target aarch64-linux-musl -fPIE -pie -O2

$(NAME): main.c
	$(CC) $(CFLAGS) main.c -o $(NAME)

clean:
	rm -f $(NAME) $(NAME).app
