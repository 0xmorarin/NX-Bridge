#pragma once
#include "sd.h"

// Changes to the SD card. Only built with NXB_SD_WRITE, which nothing sets: what
// they do on a real console has not been checked yet, so the module is read-only.

NxbFsResult sd_temp_create(void *ctx, uint64_t len);
NxbFsResult sd_temp_write(void *ctx, uint64_t offset, const void *data, size_t len);
NxbFsResult sd_temp_flush(void *ctx);
NxbFsResult sd_temp_read(void *ctx, uint64_t offset, void *buf, size_t len);
NxbFsResult sd_temp_commit(void *ctx, const char *path);
void sd_temp_discard(void *ctx);
NxbFsResult sd_create_dir(void *ctx, const char *path);
NxbFsResult sd_rename(void *ctx, const char *from, const char *to);
NxbFsResult sd_save(void *ctx, const char *path, const void *data, size_t len);
NxbFsResult sd_remove(void *ctx, const char *path);
NxbFsResult sd_remove_tree(void *ctx, const char *path);
