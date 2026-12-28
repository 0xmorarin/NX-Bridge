CC ?= cc
CFLAGS := -std=c11 -g -O1 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-sanitize-recover=all -I../common/include

.PHONY: test clean
test: build/test_path build/test_server build/test_reader build/test_net
	./build/test_path
	./build/test_server
	./build/test_reader
	./build/test_net

build/test_path: test_path.c ../common/source/nxb_path.c ../common/include/nxb_path.h
	mkdir -p build
	$(CC) $(CFLAGS) test_path.c ../common/source/nxb_path.c -o $@

build/test_server: test_server.c $(wildcard ../common/source/*.c ../common/include/*.h)
	mkdir -p build
	$(CC) $(CFLAGS) test_server.c ../common/source/nxb_path.c ../common/source/nxb_server.c -o $@

build/test_reader: test_reader.c $(wildcard ../savereader/source/reader.*) ../common/source/nxb_emummc.c $(wildcard ../common/include/*.h)
	mkdir -p build
	$(CC) $(CFLAGS) -I../savereader/source test_reader.c ../savereader/source/reader.c ../common/source/nxb_emummc.c -o $@

# The network code of the system module, with stand-ins for the system's headers.
# _FORTIFY_SOURCE would call other functions than those that are wrapped.
build/test_net: test_net.c $(wildcard fake/*.h ../sysmodule/source/net.*) ../common/source/nxb_gate.c ../common/include/nxb_gate.h
	mkdir -p build
	$(CC) $(CFLAGS) -U_FORTIFY_SOURCE -D_GNU_SOURCE -Ifake -I../sysmodule/source test_net.c ../sysmodule/source/net.c ../common/source/nxb_gate.c -lpthread \
		-Wl,--wrap=accept,--wrap=poll,--wrap=send,--wrap=setsockopt -o $@

clean:
	rm -rf build
