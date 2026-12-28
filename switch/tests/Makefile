CC ?= cc
CFLAGS := -std=c11 -g -O1 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-sanitize-recover=all -I../common/include

.PHONY: test clean
test: build/test_path build/test_server
	./build/test_path
	./build/test_server

build/test_path: test_path.c ../common/source/nxb_path.c ../common/include/nxb_path.h
	mkdir -p build
	$(CC) $(CFLAGS) test_path.c ../common/source/nxb_path.c -o $@

build/test_server: test_server.c $(wildcard ../common/source/*.c ../common/include/*.h)
	mkdir -p build
	$(CC) $(CFLAGS) test_server.c ../common/source/nxb_path.c ../common/source/nxb_server.c -o $@

clean:
	rm -rf build
