CC ?= cc
CFLAGS := -std=c11 -g -O1 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-sanitize-recover=all -I../common/include

# The folder of libnx's headers, for test_ipc and test_sd.
LIBNX ?= /opt/devkitpro/libnx/include

.PHONY: test test_ipc clean
test: build/test_path build/test_server build/test_reader build/test_writer build/test_net
	./build/test_path
	./build/test_server
	./build/test_reader
	./build/test_writer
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

build/test_writer: test_writer.c $(wildcard ../savewriter/source/writer.* ../savereader/source/reader.*) $(wildcard ../common/include/*.h)
	mkdir -p build
	$(CC) $(CFLAGS) -I../savewriter/source -I../savereader/source test_writer.c ../savewriter/source/writer.c -o $@

# The network code of the system module, with stand-ins for the system's headers.
# _FORTIFY_SOURCE would call other functions than those that are wrapped.
build/test_net: test_net.c $(wildcard fake/*.h ../sysmodule/source/net.*) ../common/source/nxb_gate.c ../common/include/nxb_gate.h
	mkdir -p build
	$(CC) $(CFLAGS) -U_FORTIFY_SOURCE -D_GNU_SOURCE -Ifake -I../sysmodule/source test_net.c ../sysmodule/source/net.c ../common/source/nxb_gate.c -lpthread \
		-Wl,--wrap=accept,--wrap=poll,--wrap=send,--wrap=setsockopt -o $@

# Both modules with the real headers of libnx, which build and read the messages.
test_ipc: build/test_ipc build/test_restore_ipc build/test_sd build/test_changes
	./build/test_ipc
	./build/test_restore_ipc
	./build/test_sd
	./build/test_changes

# libnx reads the process id where the console allows it.
IPC_FLAGS := $(CFLAGS) -std=gnu11 -fno-sanitize=alignment -D_GNU_SOURCE -Ifake/ipc -isystem $(LIBNX) -I../savereader/source -I../sysmodule/source
build/test_ipc: test_ipc.c $(wildcard fake/ipc/*.h ../savereader/source/* ../sysmodule/source/saves.*) ../common/source/nxb_emummc.c $(wildcard ../common/include/*.h)
	mkdir -p build
	$(CC) $(IPC_FLAGS) -Dmain=reader_main -c ../savereader/source/main.c -o build/reader_main.o
	$(CC) $(IPC_FLAGS) test_ipc.c build/reader_main.o ../savereader/source/reader.c ../savereader/source/system.c \
		../sysmodule/source/saves.c ../common/source/nxb_emummc.c -lpthread -o $@

# The same system, with the module that changes saves in place of the other one.
build/test_restore_ipc: test_ipc.c stub_writer.c $(wildcard fake/ipc/*.h ../savereader/source/* ../sysmodule/source/saves.*) ../common/source/nxb_emummc.c $(wildcard ../common/include/*.h)
	mkdir -p build
	$(CC) $(IPC_FLAGS) -Dmain=reader_main -c stub_writer.c -o build/stub_writer.o
	$(CC) $(IPC_FLAGS) -Wno-unused-function -DNXB_RESTORE test_ipc.c build/stub_writer.o ../savereader/source/reader.c ../savereader/source/system.c \
		../sysmodule/source/saves.c ../common/source/nxb_emummc.c -lpthread -o $@

build/test_sd: test_sd.c $(wildcard fake/ipc/*.h ../sysmodule/source/sd*) $(wildcard ../common/include/*.h)
	mkdir -p build
	$(CC) $(IPC_FLAGS) -DNXB_SD_WRITE test_sd.c ../sysmodule/source/sd.c ../sysmodule/source/sd_write.c -o $@

build/test_changes: test_changes.c $(wildcard fake/ipc/*.h ../savewriter/source/* ../savereader/source/*) $(wildcard ../common/include/*.h)
	mkdir -p build
	$(CC) $(IPC_FLAGS) -I../savewriter/source test_changes.c ../savewriter/source/changes.c ../savewriter/source/writer.c -o $@

clean:
	rm -rf build
