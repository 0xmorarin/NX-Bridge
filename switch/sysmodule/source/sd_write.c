#ifdef NXB_SD_WRITE
#include "sd_write.h"

// The largest file of FAT32.
#define FAT32_MAX 0xFFFFFFFFUL

// The file that is being received. It stays open until something fails, as the
// system forgets open files when the card is taken out.
static FsFile g_temp;
static bool g_temp_open;

static void temp_close(void)
{
    if (g_temp_open)
        fsFileClose(&g_temp);
    g_temp_open = false;
}

static Result temp_open(FsFileSystem *sd)
{
    if (g_temp_open)
        return 0;
    Result rc = fsFsOpenFile(sd, NXB_TEMP_PATH, FsOpenMode_Read | FsOpenMode_Write, &g_temp);
    g_temp_open = R_SUCCEEDED(rc);
    return rc;
}

static NxbFsResult temp_result(Result rc)
{
    if (R_FAILED(rc))
        temp_close();
    return sd_result(rc);
}

// Whether something is at path. The system refuses to replace it as well, but
// nothing may depend on that alone.
static NxbFsResult check_free(FsFileSystem *sd, const char *path)
{
    FsDirEntryType type;
    NxbFsResult r = sd_result(fsFsGetEntryType(sd, path, &type));
    if (r == NxbFs_Ok)
        return NxbFs_AlreadyExists;
    return r == NxbFs_NotFound ? NxbFs_Ok : r;
}

NxbFsResult sd_temp_create(void *ctx, uint64_t len)
{
    FsFileSystem *sd = sd_get();
    if (sd == NULL)
        return NxbFs_Failed;
    sd_temp_discard(ctx);
    NxbFsResult r = sd_create_dir(ctx, NXB_INTERNAL_DIR);
    if (r != NxbFs_Ok && r != NxbFs_AlreadyExists)
        return r;
    if (len > INT64_MAX)
        return NxbFs_TooLarge;
    r = sd_result(fsFsCreateFile(sd, NXB_TEMP_PATH, (s64)len, 0));
    // Larger ones are possible with exFAT.
    if (r == NxbFs_Failed && len > FAT32_MAX)
        r = NxbFs_TooLarge;
    if (r == NxbFs_Ok)
        r = temp_result(temp_open(sd));
    if (r != NxbFs_Ok)
        sd_temp_discard(ctx);
    return r;
}

NxbFsResult sd_temp_write(void *ctx, uint64_t offset, const void *data, size_t len)
{
    (void)ctx;
    FsFileSystem *sd = sd_get();
    if (sd == NULL)
        return NxbFs_Failed;
    Result rc = temp_open(sd);
    if (R_SUCCEEDED(rc))
        rc = fsFileWrite(&g_temp, (s64)offset, data, len, FsWriteOption_None);
    return temp_result(rc);
}

NxbFsResult sd_temp_flush(void *ctx)
{
    (void)ctx;
    FsFileSystem *sd = sd_get();
    if (sd == NULL)
        return NxbFs_Failed;
    Result rc = temp_open(sd);
    if (R_SUCCEEDED(rc))
        rc = fsFileFlush(&g_temp);
    return temp_result(rc);
}

NxbFsResult sd_temp_read(void *ctx, uint64_t offset, void *buf, size_t len)
{
    (void)ctx;
    u64 got = 0;
    FsFileSystem *sd = sd_get();
    if (sd == NULL)
        return NxbFs_Failed;
    Result rc = temp_open(sd);
    if (R_SUCCEEDED(rc))
        rc = fsFileRead(&g_temp, (s64)offset, buf, len, FsReadOption_None, &got);
    NxbFsResult r = temp_result(rc);
    return r == NxbFs_Ok && got != len ? NxbFs_Failed : r;
}

NxbFsResult sd_temp_commit(void *ctx, const char *path)
{
    (void)ctx;
    FsFileSystem *sd = sd_get();
    if (sd == NULL)
        return NxbFs_Failed;
    // An open file cannot be moved.
    temp_close();
    NxbFsResult r = check_free(sd, path);
    return r == NxbFs_Ok ? sd_result(fsFsRenameFile(sd, NXB_TEMP_PATH, path)) : r;
}

void sd_temp_discard(void *ctx)
{
    (void)ctx;
    temp_close();
    FsFileSystem *sd = sd_get();
    if (sd != NULL)
        fsFsDeleteFile(sd, NXB_TEMP_PATH);
}

NxbFsResult sd_create_dir(void *ctx, const char *path)
{
    (void)ctx;
    FsFileSystem *sd = sd_get();
    return sd == NULL ? NxbFs_Failed : sd_result(fsFsCreateDirectory(sd, path));
}

NxbFsResult sd_rename(void *ctx, const char *from, const char *to)
{
    (void)ctx;
    FsDirEntryType type;
    FsFileSystem *sd = sd_get();
    if (sd == NULL)
        return NxbFs_Failed;
    NxbFsResult r = sd_result(fsFsGetEntryType(sd, from, &type));
    if (r == NxbFs_Ok)
        r = check_free(sd, to);
    if (r != NxbFs_Ok)
        return r;
    return sd_result(type == FsDirEntryType_Dir ? fsFsRenameDirectory(sd, from, to) : fsFsRenameFile(sd, from, to));
}

NxbFsResult sd_save(void *ctx, const char *path, const void *data, size_t len)
{
    (void)ctx;
    FsFile file;
    FsFileSystem *sd = sd_get();
    if (sd == NULL)
        return NxbFs_Failed;
    // What is only stored in part is noticed by its checksum.
    NxbFsResult r = sd_result(fsFsDeleteFile(sd, path));
    if (r != NxbFs_Ok && r != NxbFs_NotFound)
        return r;
    Result rc = fsFsCreateFile(sd, path, (s64)len, 0);
    if (R_SUCCEEDED(rc))
        rc = fsFsOpenFile(sd, path, FsOpenMode_Write, &file);
    if (R_FAILED(rc))
        return sd_result(rc);
    rc = fsFileWrite(&file, 0, data, len, FsWriteOption_Flush);
    fsFileClose(&file);
    return sd_result(rc);
}

NxbFsResult sd_remove(void *ctx, const char *path)
{
    (void)ctx;
    FsDirEntryType type;
    FsFileSystem *sd = sd_get();
    if (sd == NULL)
        return NxbFs_Failed;
    Result rc = fsFsGetEntryType(sd, path, &type);
    if (R_SUCCEEDED(rc))
        rc = type == FsDirEntryType_Dir ? fsFsDeleteDirectory(sd, path) : fsFsDeleteFile(sd, path);
    return sd_result(rc);
}

NxbFsResult sd_remove_tree(void *ctx, const char *path)
{
    (void)ctx;
    FsDirEntryType type;
    FsFileSystem *sd = sd_get();
    if (sd == NULL)
        return NxbFs_Failed;
    Result rc = fsFsGetEntryType(sd, path, &type);
    if (R_SUCCEEDED(rc))
        rc = type == FsDirEntryType_Dir ? fsFsDeleteDirectoryRecursively(sd, path) : fsFsDeleteFile(sd, path);
    return sd_result(rc);
}
#endif
