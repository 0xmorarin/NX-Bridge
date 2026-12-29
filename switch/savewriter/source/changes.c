#include "changes.h"

// Finds, lists and reads saves in the same way, but opens them for changes.
#define OPEN_SAVE fsOpenSaveDataFileSystem
#include "../../savereader/source/system.c"

// What is known of the size of blocks.
#define BLOCK 0x4000

static NxbSavesResult changes_room(void *ctx, NxbRestoreRoom *out)
{
    static FsSaveDataExtraData extra;

    (void)ctx;
    Result rc = fsReadSaveDataFileSystemExtraDataBySaveDataSpaceId(&extra, sizeof(extra), g_save_space, g_save_id);
    if (R_FAILED(rc) || !is_same_save(&extra.attr) || extra.data_size < 0 || extra.journal_size < 0)
        return NxbSaves_Failed;
    out->total = (u64)extra.data_size;
    // The system needs some of it for its own notes. How much is not known, so this
    // is a guess until it was measured.
    out->step = (u64)extra.journal_size / 4 * 3;
    out->block = BLOCK;
    return NxbSaves_Ok;
}

static NxbSavesResult changes_remove(void *ctx, const char *path)
{
    FsDirEntryType type;

    (void)ctx;
    Result rc = fsFsGetEntryType(&g_save, path, &type);
    if (R_SUCCEEDED(rc))
        rc = type == FsDirEntryType_Dir ? fsFsDeleteDirectory(&g_save, path) : fsFsDeleteFile(&g_save, path);
    return to_result(rc);
}

static NxbSavesResult changes_make_folder(void *ctx, const char *path)
{
    (void)ctx;
    return to_result(fsFsCreateDirectory(&g_save, path));
}

static NxbSavesResult changes_make_file(void *ctx, const char *path, uint64_t len)
{
    (void)ctx;
    if (len > INT64_MAX)
        return NxbSaves_Refused;
    return to_result(fsFsCreateFile(&g_save, path, (s64)len, 0));
}

static NxbSavesResult changes_write(void *ctx, const char *path, uint64_t offset, const void *data, size_t len)
{
    (void)ctx;
    FsFile file;

    // Without the right to make it longer.
    Result rc = fsFsOpenFile(&g_save, path, FsOpenMode_Write, &file);
    if (R_FAILED(rc))
        return to_result(rc);
    rc = fsFileWrite(&file, (s64)offset, data, len, FsWriteOption_Flush);
    fsFileClose(&file);
    return to_result(rc);
}

static NxbSavesResult changes_commit(void *ctx)
{
    (void)ctx;
    return to_result(fsFsCommit(&g_save));
}

const NxbSavesChanges SYSTEM_CHANGES = {
    // Nothing was shown on a console yet, so every request to begin is refused.
    .proven = 0,
    .room = changes_room,
    .remove = changes_remove,
    .make_folder = changes_make_folder,
    .make_file = changes_make_file,
    .write = changes_write,
    .commit = changes_commit,
};
