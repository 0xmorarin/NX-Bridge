#include "sd.h"

#include <string.h>

#ifdef NXB_SD_WRITE
#include "sd_write.h"
#endif

#define DIR_BATCH 4

static FsFileSystem g_sd;
static bool g_sd_open;

static FsDir g_dir;
static FsDirectoryEntry g_entries[DIR_BATCH];
static s64 g_entry_count;
static s64 g_entry_next;

static Sha256Context g_hash;
SdTimes g_sd_times;

FsFileSystem *sd_get(void)
{
    if (!g_sd_open)
        g_sd_open = R_SUCCEEDED(fsOpenSdCardFileSystem(&g_sd));
    return g_sd_open ? &g_sd : NULL;
}

NxbFsResult sd_result(Result rc)
{
    if (R_SUCCEEDED(rc))
        return NxbFs_Ok;
    // Those of the file system.
    if (R_MODULE(rc) != 2)
        return NxbFs_Failed;
    u32 why = R_DESCRIPTION(rc);
    if (why == 1)
        return NxbFs_NotFound;
    if (why == 2)
        return NxbFs_AlreadyExists;
    return why >= 30 && why < 46 ? NxbFs_NoSpace : NxbFs_Failed;
}

// Reads up to len bytes at offset, fewer only at the end of the file.
static Result read_at(const char *path, u64 offset, void *buf, size_t len, size_t *got)
{
    FsFile file;
    s64 size = 0;
    u64 done = 0;

    *got = 0;
    Result rc = fsFsOpenFile(&g_sd, path, FsOpenMode_Read, &file);
    if (R_FAILED(rc))
        return rc;
    rc = fsFileGetSize(&file, &size);
    // Reading past the end is an error to the system.
    if (R_SUCCEEDED(rc) && offset < (u64)size)
        rc = fsFileRead(&file, (s64)offset, buf, len, FsReadOption_None, &done);
    fsFileClose(&file);
    if (R_SUCCEEDED(rc))
        *got = done;
    return rc;
}

size_t sd_load(const char *path, void *buf, size_t size)
{
    size_t got = 0;
    u8 extra;
    size_t more = 0;

    if (sd_get() == NULL || R_FAILED(read_at(path, 0, buf, size, &got)))
        return 0;
    if (got == size && (R_FAILED(read_at(path, size, &extra, 1, &more)) || more != 0))
        return 0;
    return got;
}

static NxbFsResult do_stat(void *ctx, const char *path, NxbFileInfo *out)
{
    (void)ctx;
    FsDirEntryType type;
    FsFile file;
    FsTimeStampRaw time = {0};
    s64 size = 0;

    if (sd_get() == NULL)
        return NxbFs_Failed;
    Result rc = fsFsGetEntryType(&g_sd, path, &type);
    if (R_FAILED(rc))
        return sd_result(rc);
    memset(out, 0, sizeof(*out));
    out->is_dir = type == FsDirEntryType_Dir;
    if (out->is_dir)
        return NxbFs_Ok;

    rc = fsFsOpenFile(&g_sd, path, FsOpenMode_Read, &file);
    if (R_FAILED(rc))
        return sd_result(rc);
    rc = fsFileGetSize(&file, &size);
    fsFileClose(&file);
    if (R_FAILED(rc))
        return sd_result(rc);
    if (R_SUCCEEDED(fsFsGetFileTimeStampRaw(&g_sd, path, &time)) && time.is_valid)
        out->modified = time.modified;
    out->len = (u64)size;
    // Any odd factor spreads the time so that the length cannot cancel it out.
    out->version = out->modified * 0x9E3779B97F4A7C15UL + out->len;
    return NxbFs_Ok;
}

static NxbFsResult sd_stat(void *ctx, const char *path, NxbFileInfo *out)
{
    u64 start = armGetSystemTick();
    NxbFsResult r = do_stat(ctx, path, out);
    g_sd_times.stat += armGetSystemTick() - start;
    return r;
}

static NxbFsResult sd_volume(void *ctx, uint64_t *total, uint64_t *free)
{
    (void)ctx;
    s64 total_size = 0, free_size = 0;

    if (sd_get() == NULL)
        return NxbFs_Failed;
    Result rc = fsFsGetTotalSpace(&g_sd, "/", &total_size);
    if (R_SUCCEEDED(rc))
        rc = fsFsGetFreeSpace(&g_sd, "/", &free_size);
    *total = (u64)total_size;
    *free = (u64)free_size;
    return sd_result(rc);
}

static NxbFsResult sd_read(void *ctx, const char *path, uint64_t offset, void *buf, size_t len, size_t *got)
{
    (void)ctx;
    if (sd_get() == NULL)
        return NxbFs_Failed;
    u64 start = armGetSystemTick();
    Result rc = read_at(path, offset, buf, len, got);
    g_sd_times.read += armGetSystemTick() - start;
    return sd_result(rc);
}

static NxbFsResult sd_dir_open(void *ctx, const char *path)
{
    (void)ctx;
    if (sd_get() == NULL)
        return NxbFs_Failed;
    g_entry_count = g_entry_next = 0;
    return sd_result(fsFsOpenDirectory(
        &g_sd, path, FsDirOpenMode_ReadDirs | FsDirOpenMode_ReadFiles | FsDirOpenMode_NoFileSize, &g_dir));
}

static NxbFsResult sd_dir_next(void *ctx, char name[NXB_NAME_MAX + 1], bool *is_dir)
{
    (void)ctx;
    for (;;) {
        if (g_entry_next == g_entry_count) {
            g_entry_count = g_entry_next = 0;
            Result rc = fsDirRead(&g_dir, &g_entry_count, DIR_BATCH, g_entries);
            if (R_FAILED(rc))
                return NxbFs_Failed;
            if (g_entry_count == 0)
                return NxbFs_NotFound;
        }
        const FsDirectoryEntry *e = &g_entries[g_entry_next++];
        size_t len = strnlen(e->name, sizeof(e->name));
        // Longer names than the file systems allow would be refused anyway.
        if (len > NXB_NAME_MAX)
            continue;
        memcpy(name, e->name, len);
        name[len] = '\0';
        *is_dir = e->type == FsDirEntryType_Dir;
        return NxbFs_Ok;
    }
}

static void sd_dir_close(void *ctx)
{
    (void)ctx;
    fsDirClose(&g_dir);
}

static void sd_hash_begin(void *ctx)
{
    (void)ctx;
    sha256ContextCreate(&g_hash);
}

static void sd_hash_update(void *ctx, const void *data, size_t len)
{
    (void)ctx;
    u64 start = armGetSystemTick();
    sha256ContextUpdate(&g_hash, data, len);
    g_sd_times.hash += armGetSystemTick() - start;
}

static void sd_hash_end(void *ctx, uint8_t out[NXB_DIGEST_LEN])
{
    (void)ctx;
    sha256ContextGetHash(&g_hash, out);
}

#ifdef NXB_SD_WRITE
// Whether the computer noted that this card has FAT32, which is all that changes
// have been tried with. The system does not tell. The size shows whether the note
// is about the card as it is now.
bool sd_may_change(void)
{
    char text[24];
    u64 noted = 0;
    s64 total = 0;
    size_t len = sd_load(NXB_INTERNAL_DIR "/fat32", text, sizeof(text));

    if (len == 0 || len > 19)
        return false;
    for (size_t i = 0; i < len; i++) {
        if (text[i] < '0' || text[i] > '9')
            return false;
        noted = noted * 10 + (u64)(text[i] - '0');
    }
    return R_SUCCEEDED(fsFsGetTotalSpace(&g_sd, "/", &total)) && total > 0 && (u64)total == noted;
}
#endif

const NxbPlatform SD_PLATFORM = {
    .stat = sd_stat,
    .volume = sd_volume,
    .read = sd_read,
    .dir_open = sd_dir_open,
    .dir_next = sd_dir_next,
    .dir_close = sd_dir_close,
#ifdef NXB_SD_WRITE
    .temp_create = sd_temp_create,
    .temp_write = sd_temp_write,
    .temp_flush = sd_temp_flush,
    .temp_read = sd_temp_read,
    .temp_commit = sd_temp_commit,
    .temp_discard = sd_temp_discard,
    .create_dir = sd_create_dir,
    .rename = sd_rename,
    .save = sd_save,
    .remove = sd_remove,
    .remove_tree = sd_remove_tree,
#endif
    .hash_begin = sd_hash_begin,
    .hash_update = sd_hash_update,
    .hash_end = sd_hash_end,
};
