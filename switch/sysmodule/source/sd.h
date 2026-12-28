#pragma once
#include <switch.h>

#include "nxb_server.h"

// The SD card, opened when first needed. Returns NULL while it is unavailable.
FsFileSystem *sd_get(void);

// Reads a whole file of at most size bytes. Returns its length, or 0 if it is
// missing, empty, too large or not readable.
size_t sd_load(const char *path, void *buf, size_t size);

// Read-only access for the protocol.
extern const NxbPlatform SD_PLATFORM;

// Ticks spent on the SD card and on checksums, for the log.
typedef struct {
    u64 read, stat, hash;
} SdTimes;
extern SdTimes g_sd_times;
