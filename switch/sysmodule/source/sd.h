#pragma once
#include <switch.h>

#include "nxb_server.h"

// The SD card, opened when first needed. Returns NULL while it is unavailable.
FsFileSystem *sd_get(void);

NxbFsResult sd_result(Result rc);

// Reads a whole file of at most size bytes. Returns its length, or 0 if it is
// missing, empty, too large or not readable.
size_t sd_load(const char *path, void *buf, size_t size);

// Access for the protocol, read-only unless built with NXB_SD_WRITE.
extern const NxbPlatform SD_PLATFORM;
#ifdef NXB_SD_WRITE
// Whether this card may be changed. If not, SD_PLATFORM must not be used for it.
bool sd_may_change(void);
#endif

// Ticks spent on the SD card and on checksums, for the log.
typedef struct {
    u64 read, stat, hash;
} SdTimes;
extern SdTimes g_sd_times;
