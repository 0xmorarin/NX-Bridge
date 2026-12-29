// Runs what changes saves through the system against a stand-in for the system. It
// shows what is asked of the system, not that a console does it. To be run with
// sanitizers.
#include <assert.h>
#include <stdio.h>

#include <switch.h>

#include "changes.h"
#include "system.h"

#define GAME 0x0100000000010000
#define COUNT 8

static struct {
    char path[32];
    bool is_dir;
    u64 len;
    u8 data[64];
} g_items[COUNT];
// All that was asked for that could change something.
static char g_log[1000];
static int g_open_saves, g_open_dirs, g_open_files, g_open_infos;
static u64 g_type;
static s64 g_journal;
static Result g_failure;
static Service g_pm;
static u64 g_ticks;

static Result note(const char *what, const char *path)
{
    size_t n = strlen(g_log);
    snprintf(g_log + n, sizeof(g_log) - n, "%s%s;", what, path);
    return g_failure;
}

static int find(const char *path)
{
    for (int i = 0; i < COUNT; i++)
        if (strcmp(g_items[i].path, path) == 0)
            return i;
    return -1;
}

void *fake_tls(void)
{
    static u8 tls[0x200];
    return tls;
}
u64 armGetSystemTick(void) { return g_ticks++; }

Result splGetConfig(SplConfigItem item, u64 *out)
{
    assert(item == 65007);
    *out = g_type;
    return 0;
}
Service *pminfoGetServiceSession(void) { return &g_pm; }
// Asks whether a program runs. None does.
Result svcSendSyncRequest(Handle session)
{
    (void)session;
    HipcRequest answer = hipcMakeRequestInline(fake_tls(), .type = 0, .num_data_words = 12);
    CmifOutHeader *header = cmifGetAlignedDataStart(answer.data_words, fake_tls());
    *header = (CmifOutHeader){.magic = CMIF_OUT_HEADER_MAGIC, .result = MAKERESULT(15, 1)};
    return 0;
}
Result svcCloseHandle(Handle handle)
{
    (void)handle;
    return 0;
}

Result fsOpenSaveDataInfoReader(FsSaveDataInfoReader *r, FsSaveDataSpaceId space)
{
    g_open_infos++;
    r->s.session = space == FsSaveDataSpaceId_User ? 0 : 1;
    return 0;
}
void fsSaveDataInfoReaderClose(FsSaveDataInfoReader *r) { (void)r, g_open_infos--; }
Result fsSaveDataInfoReaderRead(FsSaveDataInfoReader *r, FsSaveDataInfo *buf, size_t max, s64 *count)
{
    assert(max == 1);
    *count = r->s.session++ == 0;
    *buf = (FsSaveDataInfo){.save_data_id = 5, .save_data_space_id = FsSaveDataSpaceId_User,
                            .save_data_type = FsSaveDataType_Account, .uid = {{1, 0}}, .application_id = GAME};
    return 0;
}
Result fsReadSaveDataFileSystemExtraDataBySaveDataSpaceId(void *buf, size_t size, FsSaveDataSpaceId space, u64 id)
{
    assert(size == sizeof(FsSaveDataExtraData) && space == FsSaveDataSpaceId_User && id == 5);
    FsSaveDataExtraData extra = {.commit_id = 7, .data_size = 0x100000, .journal_size = g_journal};
    extra.attr = (FsSaveDataAttribute){
        .application_id = GAME, .uid = {{1, 0}}, .save_data_type = FsSaveDataType_Account};
    memcpy(buf, &extra, size);
    return 0;
}

Result fsOpenSaveDataFileSystem(FsFileSystem *out, FsSaveDataSpaceId space, const FsSaveDataAttribute *attr)
{
    (void)out;
    assert(space == FsSaveDataSpaceId_User && attr->application_id == GAME && attr->system_save_data_id == 0);
    assert(g_open_saves == 0);
    g_open_saves++;
    return note("open", "");
}
void fsFsClose(FsFileSystem *fs)
{
    (void)fs;
    // Nothing may be open in it.
    assert(g_open_dirs == 0 && g_open_files == 0);
    g_open_saves--;
    note("close", "");
}
Result fsFsCommit(FsFileSystem *fs)
{
    (void)fs;
    assert(g_open_dirs == 0 && g_open_files == 0);
    return note("commit", "");
}
Result fsFsGetEntryType(FsFileSystem *fs, const char *path, FsDirEntryType *out)
{
    (void)fs;
    int i = find(path);
    if (i < 0)
        return MAKERESULT(2, 1);
    *out = g_items[i].is_dir ? FsDirEntryType_Dir : FsDirEntryType_File;
    return 0;
}

static Result delete(const char *path, bool is_dir)
{
    int i = find(path);
    assert(g_open_dirs == 0 && i >= 0 && g_items[i].is_dir == is_dir);
    memset(&g_items[i], 0, sizeof(g_items[i]));
    return note(is_dir ? "rmdir" : "rm", path);
}
Result fsFsDeleteFile(FsFileSystem *fs, const char *path) { return (void)fs, delete(path, false); }
Result fsFsDeleteDirectory(FsFileSystem *fs, const char *path) { return (void)fs, delete(path, true); }

static Result make(const char *path, bool is_dir, s64 len)
{
    int i = find("");
    assert(len >= 0 && len <= 64 && i >= 0);
    if (find(path) >= 0)
        return MAKERESULT(2, 2);
    strcpy(g_items[i].path, path);
    g_items[i].is_dir = is_dir;
    g_items[i].len = (u64)len;
    return note(is_dir ? "mkdir" : "make", path);
}
Result fsFsCreateFile(FsFileSystem *fs, const char *path, s64 size, u32 option)
{
    (void)fs;
    assert(option == 0);
    return make(path, false, size);
}
Result fsFsCreateDirectory(FsFileSystem *fs, const char *path) { return (void)fs, make(path, true, 0); }

Result fsFsOpenDirectory(FsFileSystem *fs, const char *path, u32 mode, FsDir *out)
{
    (void)fs, (void)path, (void)mode;
    out->s.session = 0;
    g_open_dirs++;
    return 0;
}
void fsDirClose(FsDir *d) { (void)d, g_open_dirs--; }
Result fsDirRead(FsDir *d, s64 *count, size_t max, FsDirectoryEntry *buf)
{
    (void)d, (void)max;
    // Always another one, so that a folder is still open after a full answer.
    *count = 1;
    memset(buf, 0, sizeof(*buf));
    memset(buf->name, 'n', 700);
    return 0;
}

Result fsFsOpenFile(FsFileSystem *fs, const char *path, u32 mode, FsFile *out)
{
    (void)fs;
    int i = find(path);
    if (i < 0)
        return MAKERESULT(2, 1);
    // Never one that could make it longer.
    assert(mode == FsOpenMode_Read || mode == FsOpenMode_Write);
    out->s.session = (Handle)i;
    out->s.object_id = mode;
    g_open_files++;
    return 0;
}
void fsFileClose(FsFile *f) { (void)f, g_open_files--; }
Result fsFileGetSize(FsFile *f, s64 *out)
{
    *out = (s64)g_items[f->s.session].len;
    return 0;
}
Result fsFileRead(FsFile *f, s64 off, void *buf, u64 size, u32 option, u64 *got)
{
    (void)option;
    u64 left = g_items[f->s.session].len - (u64)off;
    *got = size < left ? size : left;
    memcpy(buf, g_items[f->s.session].data + off, *got);
    return 0;
}
Result fsFileWrite(FsFile *f, s64 off, const void *buf, u64 size, u32 option)
{
    assert(f->s.object_id == FsOpenMode_Write && option == FsWriteOption_Flush);
    assert((u64)off + size <= g_items[f->s.session].len);
    memcpy(g_items[f->s.session].data + off, buf, size);
    return note("write", g_items[f->s.session].path);
}

// ---- Tests ----

static NxbSaveWriter g_writer;
static NxbSavesChanges g_changes;
static u8 g_data[NXB_SAVES_MAX_DATA];
static NxbSavesReply g_reply;

static uint32_t call(uint32_t op, const char *path, uint64_t offset, const char *data)
{
    static struct {
        NxbSavesRequest q;
        u8 data[64];
    } m;
    size_t len = data != NULL ? strlen(data) : 0;
    memset(&m, 0, sizeof(m));
    m.q = (NxbSavesRequest){.version = NXB_SAVES_VERSION, .op = op, .offset = offset, .len = (uint32_t)len};
    if (op == NxbSavesOp_Read)
        m.q.len = 64;
    m.q.save = (NxbSaveId){.title = GAME, .user = {1}, .kind = NxbSaveKind_Account};
    strcpy(m.q.path, path);
    if (len != 0)
        memcpy(m.data, data, len);
    nxb_writer_call(&g_writer, &m, sizeof(m.q) + len, g_data, sizeof(g_data), &g_reply);
    assert(g_open_files == 0 && g_open_infos == 0 && g_open_saves == g_writer.reader.is_open);
    return g_reply.result;
}

static void setup(uint32_t proven)
{
    memset(g_items, 0, sizeof(g_items));
    strcpy(g_items[0].path, "/a");
    g_items[0].len = 3;
    strcpy(g_items[1].path, "/d");
    g_items[1].is_dir = true;
    g_log[0] = '\0';
    g_failure = 0;
    g_journal = 0x100000;
    g_type = 0;
    system_init(true);
    g_changes = SYSTEM_CHANGES;
    g_changes.proven = proven;
    nxb_writer_init(&g_writer, &SYSTEM_BACKEND, &g_changes);
}

static void check_log(const char *expected)
{
    if (strcmp(g_log, expected) != 0)
        printf("%s\n", g_log);
    assert(strcmp(g_log, expected) == 0);
}

int main(void)
{
    // As it is built, it opens nothing.
    setup(SYSTEM_CHANGES.proven);
    assert(call(NxbRestoreOp_Begin, "", 7, NULL) == NxbRestore_Unproven);
    check_log("");

    setup(NxbRestoreNeeds_All);
    assert(call(NxbRestoreOp_Begin, "", 7, NULL) == 0 && g_reply.revision == 7);
    NxbRestoreRoom room;
    memcpy(&room, g_data, sizeof(room));
    assert(room.total == 0x100000 && room.step == 0xC0000 && room.block == 0x4000);
    // Folders are closed again after listing them.
    assert(call(NxbSavesOp_Dir, "/", 0, NULL) == 0);
    assert(call(NxbRestoreOp_Remove, "/a", 0, NULL) == 0);
    assert(call(NxbRestoreOp_Remove, "/d", 0, NULL) == 0);
    assert(call(NxbRestoreOp_MakeFolder, "/e", 0, NULL) == 0);
    assert(call(NxbRestoreOp_MakeFile, "/e/f", 5, NULL) == 0);
    assert(call(NxbRestoreOp_Write, "/e/f", 0, "abc") == 0);
    assert(call(NxbRestoreOp_Write, "/e/f", 3, "de") == 0);
    assert(call(NxbSavesOp_Read, "/e/f", 0, NULL) == 0 && g_reply.len == 5 && memcmp(g_data, "abcde", 5) == 0);
    assert(call(NxbRestoreOp_Commit, "", 0, NULL) == 0);
    check_log("open;rm/a;rmdir/d;mkdir/e;make/e/f;write/e/f;write/e/f;commit;close;");

    // What fails is never committed.
    setup(NxbRestoreNeeds_All);
    assert(call(NxbRestoreOp_Begin, "", 7, NULL) == 0);
    g_failure = MAKERESULT(2, 6811);
    assert(call(NxbRestoreOp_MakeFolder, "/e", 0, NULL) == NxbSaves_Failed);
    assert(call(NxbRestoreOp_Commit, "", 0, NULL) == NxbSaves_Closed);
    check_log("open;mkdir/e;close;");
    setup(NxbRestoreNeeds_All);
    assert(call(NxbRestoreOp_Begin, "", 7, NULL) == 0);
    g_failure = MAKERESULT(2, 1);
    assert(call(NxbRestoreOp_Commit, "", 0, NULL) != 0);
    check_log("open;commit;close;");

    // A size that makes no sense, and a system on the SD card.
    setup(NxbRestoreNeeds_All);
    g_journal = -1;
    assert(call(NxbRestoreOp_Begin, "", 7, NULL) == NxbSaves_Failed);
    g_journal = 0;
    assert(call(NxbRestoreOp_Begin, "", 7, NULL) == NxbSaves_Unknown);
    check_log("open;close;open;close;");
    setup(NxbRestoreNeeds_All);
    g_type = 1;
    system_init(true);
    assert(call(NxbRestoreOp_Begin, "", 7, NULL) == NxbSaves_Unknown);
    check_log("");
    puts("changes ok");
    return 0;
}
