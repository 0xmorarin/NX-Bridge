#include "system.h"

#include <string.h>

// The module that changes saves includes this file, and opens them for that.
#ifndef OPEN_SAVE
#define OPEN_SAVE fsOpenReadOnlySaveDataFileSystem
#endif

// Atmosphere's own items.
#define CONFIG_EMUMMC_TYPE 65007
#define PM_GET_PROCESS_ID 65000
// A title can consist of several programs, whose ids are that of the title plus
// the number of the program. The system has 8 bits for it.
#define MAX_PROGRAMS 256

static NxbEnvironment g_environment;

static FsSaveDataInfoReader g_infos;
static bool g_infos_open;
static unsigned g_space;
static uint32_t g_next_info;

static FsFileSystem g_save;
static FsSaveDataSpaceId g_save_space;
static u64 g_save_id;
static NxbSaveId g_opened;

static FsDir g_dir;
static bool g_dir_open;
static uint32_t g_next_entry;
static FsDirectoryEntry g_entry;

static const FsSaveDataSpaceId SPACES[] = {FsSaveDataSpaceId_User, FsSaveDataSpaceId_SdUser};

void system_init(bool spl_ready)
{
    u64 type;

    if (spl_ready && R_SUCCEEDED(splGetConfig((SplConfigItem)CONFIG_EMUMMC_TYPE, &type)))
        g_environment = type == 0 ? NxbEnvironment_SysMmc : NxbEnvironment_EmuMmc;
}

static NxbSavesResult to_result(Result rc)
{
    if (R_SUCCEEDED(rc))
        return NxbSaves_Ok;
    if (R_MODULE(rc) == 2) {
        // The path or the save does not exist.
        if (R_DESCRIPTION(rc) == 1 || R_DESCRIPTION(rc) == 1002)
            return NxbSaves_NotFound;
        // Something else has it open.
        if (R_DESCRIPTION(rc) == 7)
            return NxbSaves_Busy;
    }
    return NxbSaves_Failed;
}

static uint64_t system_now_ms(void *ctx)
{
    (void)ctx;
    return armTicksToNs(armGetSystemTick()) / 1000000;
}

static NxbEnvironment system_environment(void *ctx)
{
    (void)ctx;
    return g_environment;
}

static NxbRunning system_running(void *ctx, uint64_t title)
{
    (void)ctx;
    for (unsigned i = 0; i < MAX_PROGRAMS; i++) {
        u64 program = (title & ~(u64)(MAX_PROGRAMS - 1)) + i, pid;
        Result rc = serviceDispatchInOut(pminfoGetServiceSession(), PM_GET_PROCESS_ID, program, pid);
        if (R_SUCCEEDED(rc))
            return NxbRunning_Yes;
        // 2015-0001: there is no such process. Anything else proves nothing.
        if (rc != MAKERESULT(15, 1))
            return NxbRunning_Unknown;
    }
    return NxbRunning_No;
}

static void infos_close(void)
{
    if (g_infos_open)
        fsSaveDataInfoReaderClose(&g_infos);
    g_infos_open = false;
}

static uint8_t to_kind(const FsSaveDataInfo *info)
{
    // What belongs to the system has an id of its own.
    if (info->system_save_data_id != 0 || info->save_data_rank != FsSaveDataRank_Primary)
        return 0;
    if (info->save_data_space_id == FsSaveDataSpaceId_SdUser)
        return info->save_data_type == FsSaveDataType_Cache ? NxbSaveKind_CacheOnSd : 0;
    if (info->save_data_space_id != FsSaveDataSpaceId_User)
        return 0;
    switch (info->save_data_type) {
    case FsSaveDataType_Account:
        return NxbSaveKind_Account;
    case FsSaveDataType_Bcat:
        return NxbSaveKind_Bcat;
    case FsSaveDataType_Device:
        return NxbSaveKind_Device;
    case FsSaveDataType_Cache:
        return NxbSaveKind_Cache;
    default:
        return 0;
    }
}

// Gives the next save of all spaces, and NotFound after the last one.
static NxbSavesResult next_info(FsSaveDataInfo *info)
{
    for (;;) {
        s64 count = 0;
        if (!g_infos_open) {
            if (g_space == sizeof(SPACES) / sizeof(SPACES[0]))
                return NxbSaves_NotFound;
            Result rc = fsOpenSaveDataInfoReader(&g_infos, SPACES[g_space]);
            if (R_FAILED(rc))
                return NxbSaves_Failed;
            g_infos_open = true;
        }
        if (R_FAILED(fsSaveDataInfoReaderRead(&g_infos, info, 1, &count)))
            return NxbSaves_Failed;
        if (count == 1) {
            g_next_info++;
            return NxbSaves_Ok;
        }
        infos_close();
        g_space++;
    }
}

static NxbSavesResult info_at(uint32_t position, FsSaveDataInfo *info)
{
    if (position != g_next_info || position == 0) {
        infos_close();
        g_space = 0;
        g_next_info = 0;
    }
    NxbSavesResult r;
    do
        r = next_info(info);
    while (r == NxbSaves_Ok && g_next_info <= position);
    if (r != NxbSaves_Ok) {
        infos_close();
        g_space = 0;
        g_next_info = 0;
    }
    return r;
}

static void to_id(const FsSaveDataInfo *info, NxbSaveId *id)
{
    memset(id, 0, sizeof(*id));
    id->title = info->application_id;
    memcpy(id->user, &info->uid, sizeof(id->user));
    id->index = info->save_data_index;
    id->kind = to_kind(info);
}

static NxbSavesResult system_save_at(void *ctx, uint32_t position, NxbSaveId *id, uint64_t *size)
{
    (void)ctx;
    FsSaveDataInfo info;
    NxbSavesResult r = info_at(position, &info);
    if (r != NxbSaves_Ok)
        return r;
    to_id(&info, id);
    *size = info.size;
    return NxbSaves_Ok;
}

static FsSaveDataType to_type(uint8_t kind)
{
    switch (kind) {
    case NxbSaveKind_Account:
        return FsSaveDataType_Account;
    case NxbSaveKind_Bcat:
        return FsSaveDataType_Bcat;
    case NxbSaveKind_Device:
        return FsSaveDataType_Device;
    default:
        return FsSaveDataType_Cache;
    }
}

static bool is_same_save(const FsSaveDataAttribute *attr)
{
    return attr->application_id == g_opened.title && attr->system_save_data_id == 0 &&
           attr->save_data_type == to_type(g_opened.kind) && attr->save_data_index == g_opened.index &&
           memcmp(&attr->uid, g_opened.user, sizeof(g_opened.user)) == 0;
}

static NxbSavesResult system_open(void *ctx, const NxbSaveId *id)
{
    (void)ctx;
    FsSaveDataInfo info;
    NxbSaveId found;
    NxbSavesResult r;

    // Only what the system lists can be opened.
    uint32_t at = 0;
    do {
        r = info_at(at++, &info);
        if (r != NxbSaves_Ok)
            return r;
        to_id(&info, &found);
    } while (memcmp(&found, id, sizeof(found)) != 0);
    infos_close();
    g_space = 0;
    g_next_info = 0;
    g_opened = *id;
    g_save_id = info.save_data_id;
    g_save_space = (FsSaveDataSpaceId)info.save_data_space_id;
    FsSaveDataAttribute attr = {
        .application_id = id->title,
        .uid = info.uid,
        .save_data_type = to_type(id->kind),
        .save_data_index = id->index,
    };
    return to_result(OPEN_SAVE(&g_save, g_save_space, &attr));
}

static void entries_end(void *ctx)
{
    (void)ctx;
    if (g_dir_open)
        fsDirClose(&g_dir);
    g_dir_open = false;
}

static void system_close(void *ctx)
{
    entries_end(ctx);
    fsFsClose(&g_save);
}

static NxbSavesResult system_revision(void *ctx, uint64_t *out)
{
    (void)ctx;
    static FsSaveDataExtraData extra;

    Result rc = fsReadSaveDataFileSystemExtraDataBySaveDataSpaceId(&extra, sizeof(extra), g_save_space, g_save_id);
    if (R_FAILED(rc) || !is_same_save(&extra.attr))
        return NxbSaves_Failed;
    *out = extra.commit_id;
    return NxbSaves_Ok;
}

static NxbSavesResult system_entry_at(void *ctx, const char *path, uint32_t position, NxbSaveEntry *out)
{
    s64 count;

    if (!g_dir_open) {
        Result rc = fsFsOpenDirectory(&g_save, path, FsDirOpenMode_ReadDirs | FsDirOpenMode_ReadFiles, &g_dir);
        if (R_FAILED(rc))
            return to_result(rc);
        g_dir_open = true;
        g_next_entry = 0;
    }
    do {
        if (R_FAILED(fsDirRead(&g_dir, &count, 1, &g_entry)))
            return NxbSaves_Failed;
        if (count == 0) {
            out->name[0] = '\0';
            return NxbSaves_Ok;
        }
    } while (g_next_entry++ < position);
    size_t n = strnlen(g_entry.name, sizeof(g_entry.name));
    if (n == 0 || n >= sizeof(out->name) || g_entry.file_size < 0)
        return NxbSaves_Failed;
    memcpy(out->name, g_entry.name, n);
    out->name[n] = '\0';
    out->is_dir = g_entry.type == FsDirEntryType_Dir;
    out->len = (u64)g_entry.file_size;
    (void)ctx;
    return NxbSaves_Ok;
}

static NxbSavesResult system_read(void *ctx, const char *path, uint64_t offset, void *buf, size_t len, size_t *got)
{
    (void)ctx;
    FsFile file;
    s64 size = 0;
    u64 done = 0;

    *got = 0;
    Result rc = fsFsOpenFile(&g_save, path, FsOpenMode_Read, &file);
    if (R_FAILED(rc))
        return to_result(rc);
    rc = fsFileGetSize(&file, &size);
    // Reading past the end is an error to the system.
    if (R_SUCCEEDED(rc) && len > 0 && offset < (u64)size)
        rc = fsFileRead(&file, (s64)offset, buf, len, FsReadOption_None, &done);
    fsFileClose(&file);
    *got = done;
    return to_result(rc);
}

const NxbSavesBackend SYSTEM_BACKEND = {
    .now_ms = system_now_ms,
    .environment = system_environment,
    .running = system_running,
    .save_at = system_save_at,
    .open = system_open,
    .close = system_close,
    .revision = system_revision,
    .entry_at = system_entry_at,
    .entries_end = entries_end,
    .read = system_read,
};
