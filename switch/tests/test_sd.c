// The system module's file functions, including those that change the SD card and
// are not part of any build yet. The console's file system is replaced by one
// that keeps to the rules known of the real one: names differ by more than case,
// nothing is ever replaced, and open files can neither be moved nor deleted.
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>

#include "sd.h"

#define MAX_ENTRIES 64
#define NOT_FOUND MAKERESULT(2, 1)
#define EXISTS MAKERESULT(2, 2)
#define LOCKED MAKERESULT(2, 7)
#define NOT_EMPTY MAKERESULT(2, 8)
#define NO_SPACE MAKERESULT(2, 39)
#define FAULT MAKERESULT(2, 2000)

typedef struct {
    char path[NXB_PATH_MAX + 1];
    bool is_dir;
    uint8_t *data;
    s64 len;
    int open;
    u32 mode;
    unsigned generation;
} Entry;

static Entry g_entries[MAX_ENTRIES];
static s64 g_space = 1 << 20;
static unsigned g_generation, g_opens, g_flushes, g_changes;
// Fails the call after this many, once. Below 0: never.
static int g_fault = -1;
static bool g_is_fat32 = true;

static bool fault(void) { return g_fault >= 0 && g_fault-- == 0; }

static Entry *find(const char *path)
{
    for (int i = 0; i < MAX_ENTRIES; i++)
        if (g_entries[i].path[0] && strcasecmp(g_entries[i].path, path) == 0)
            return &g_entries[i];
    return NULL;
}

static bool is_below(const char *path, const char *dir)
{
    size_t n = strlen(dir);
    return strncasecmp(path, dir, n) == 0 && path[n] == '/';
}

static bool has_parent(const char *path)
{
    char parent[NXB_PATH_MAX + 1];
    strcpy(parent, path);
    *strrchr(parent, '/') = '\0';
    Entry *e = parent[0] ? find(parent) : NULL;
    return !parent[0] || (e != NULL && e->is_dir);
}

static Result add(const char *path, bool is_dir, s64 len)
{
    if (!has_parent(path))
        return NOT_FOUND;
    if (find(path) != NULL)
        return EXISTS;
    if (len > 0xFFFFFFFF && g_is_fat32)
        return FAULT;
    if (len > g_space)
        return NO_SPACE;
    for (int i = 0; i < MAX_ENTRIES; i++) {
        Entry *e = &g_entries[i];
        if (e->path[0])
            continue;
        *e = (Entry){.is_dir = is_dir, .len = len, .data = calloc(1, (size_t)len + 1)};
        strcpy(e->path, path);
        g_space -= len;
        g_changes++;
        return 0;
    }
    abort();
}

static void erase(Entry *e)
{
    g_space += e->len;
    free(e->data);
    memset(e, 0, sizeof(*e));
    g_changes++;
}

Result fsOpenSdCardFileSystem(FsFileSystem *out)
{
    memset(out, 0, sizeof(*out));
    return 0;
}

Result fsFsGetEntryType(FsFileSystem *fs, const char *path, FsDirEntryType *out)
{
    (void)fs;
    if (fault())
        return FAULT;
    Entry *e = find(path);
    if (e == NULL)
        return NOT_FOUND;
    *out = e->is_dir ? FsDirEntryType_Dir : FsDirEntryType_File;
    return 0;
}

Result fsFsCreateFile(FsFileSystem *fs, const char *path, s64 size, u32 option)
{
    (void)fs;
    // Split files would be folders to a computer.
    assert(option == 0 && size >= 0);
    return fault() ? FAULT : add(path, false, size);
}

Result fsFsCreateDirectory(FsFileSystem *fs, const char *path)
{
    (void)fs;
    return fault() ? FAULT : add(path, true, 0);
}

Result fsFsDeleteFile(FsFileSystem *fs, const char *path)
{
    (void)fs;
    if (fault())
        return FAULT;
    Entry *e = find(path);
    if (e == NULL || e->is_dir)
        return NOT_FOUND;
    if (e->open)
        return LOCKED;
    erase(e);
    return 0;
}

Result fsFsDeleteDirectory(FsFileSystem *fs, const char *path)
{
    (void)fs;
    if (fault())
        return FAULT;
    Entry *e = find(path);
    if (e == NULL || !e->is_dir)
        return NOT_FOUND;
    for (int i = 0; i < MAX_ENTRIES; i++)
        if (g_entries[i].path[0] && is_below(g_entries[i].path, path))
            return NOT_EMPTY;
    erase(e);
    return 0;
}

Result fsFsDeleteDirectoryRecursively(FsFileSystem *fs, const char *path)
{
    (void)fs;
    Entry *e = find(path);
    if (e == NULL || !e->is_dir)
        return NOT_FOUND;
    for (int i = 0; i < MAX_ENTRIES; i++) {
        if (!g_entries[i].path[0] || !is_below(g_entries[i].path, path))
            continue;
        if (fault())
            return FAULT;
        erase(&g_entries[i]);
    }
    erase(e);
    return 0;
}

static Result move(const char *from, const char *to, bool is_dir)
{
    if (fault())
        return FAULT;
    Entry *e = find(from);
    if (e == NULL || e->is_dir != is_dir || !has_parent(to))
        return NOT_FOUND;
    // The caller has to have looked before.
    assert(find(to) == NULL);
    for (int i = 0; i < MAX_ENTRIES; i++)
        if (g_entries[i].open && (&g_entries[i] == e || is_below(g_entries[i].path, from)))
            return LOCKED;
    size_t n = strlen(from);
    for (int i = 0; i < MAX_ENTRIES; i++) {
        char path[2 * NXB_PATH_MAX + 2];
        if (&g_entries[i] != e && !(g_entries[i].path[0] && is_below(g_entries[i].path, from)))
            continue;
        snprintf(path, sizeof(path), "%s%s", to, g_entries[i].path + n);
        assert(strlen(path) <= NXB_PATH_MAX);
        strcpy(g_entries[i].path, path);
    }
    g_changes++;
    return 0;
}

Result fsFsRenameFile(FsFileSystem *fs, const char *from, const char *to) { (void)fs; return move(from, to, false); }
Result fsFsRenameDirectory(FsFileSystem *fs, const char *from, const char *to) { (void)fs; return move(from, to, true); }

Result fsFsOpenFile(FsFileSystem *fs, const char *path, u32 mode, FsFile *out)
{
    (void)fs;
    if (fault())
        return FAULT;
    Entry *e = find(path);
    if (e == NULL || e->is_dir)
        return NOT_FOUND;
    if (e->open && ((e->mode | mode) & FsOpenMode_Write))
        return LOCKED;
    e->open++;
    e->mode = mode;
    e->generation = g_generation;
    g_opens++;
    out->s.session = (Handle)(e - g_entries) + 1;
    return 0;
}

static Entry *opened(FsFile *f)
{
    assert(f->s.session != 0 && f->s.session <= MAX_ENTRIES);
    Entry *e = &g_entries[f->s.session - 1];
    assert(e->open);
    return e;
}

void fsFileClose(FsFile *f)
{
    opened(f)->open--;
    g_opens--;
    f->s.session = 0;
}

Result fsFileRead(FsFile *f, s64 off, void *buf, u64 len, u32 option, u64 *got)
{
    (void)option;
    Entry *e = opened(f);
    if (e->generation != g_generation || fault() || off > e->len)
        return FAULT;
    *got = len < (u64)(e->len - off) ? len : (u64)(e->len - off);
    memcpy(buf, e->data + off, *got);
    return 0;
}

Result fsFileWrite(FsFile *f, s64 off, const void *buf, u64 len, u32 option)
{
    Entry *e = opened(f);
    // Files have their size from the start, so that no space is missing later.
    assert((e->mode & FsOpenMode_Write) && off >= 0 && off + (s64)len <= e->len);
    if (e->generation != g_generation || fault())
        return FAULT;
    memcpy(e->data + off, buf, len);
    g_flushes += option == FsWriteOption_Flush;
    g_changes++;
    return 0;
}

Result fsFileFlush(FsFile *f)
{
    if (opened(f)->generation != g_generation || fault())
        return FAULT;
    g_flushes++;
    return 0;
}

Result fsFileGetSize(FsFile *f, s64 *out) { *out = opened(f)->len; return 0; }

Result fsFsGetFileTimeStampRaw(FsFileSystem *fs, const char *path, FsTimeStampRaw *out)
{
    (void)fs, (void)path;
    memset(out, 0, sizeof(*out));
    return 0;
}

static s64 g_total = 1 << 20;
Result fsFsGetTotalSpace(FsFileSystem *fs, const char *path, s64 *out) { (void)fs, (void)path; *out = g_total; return g_total < 0 ? FAULT : 0; }
Result fsFsGetFreeSpace(FsFileSystem *fs, const char *path, s64 *out) { (void)fs, (void)path; *out = g_space; return 0; }

// Folders are only listed by code that has run on the console.
Result fsFsOpenDirectory(FsFileSystem *fs, const char *path, u32 mode, FsDir *out) { (void)fs, (void)path, (void)mode, (void)out; abort(); }
Result fsDirRead(FsDir *d, s64 *total, size_t max, FsDirectoryEntry *buf) { (void)d, (void)total, (void)max, (void)buf; abort(); }
void fsDirClose(FsDir *d) { (void)d; abort(); }
void sha256ContextCreate(Sha256Context *c) { (void)c; abort(); }
void sha256ContextUpdate(Sha256Context *c, const void *data, size_t len) { (void)c, (void)data, (void)len; abort(); }
void sha256ContextGetHash(Sha256Context *c, void *out) { (void)c, (void)out; abort(); }
u64 armGetSystemTick(void) { return 0; }
u64 randomGet64(void) { return 0; }
void *fake_tls(void) { abort(); }

static const NxbPlatform *const P = &SD_PLATFORM;

static void reset(void)
{
    P->temp_discard(NULL);
    assert(g_opens == 0);
    for (int i = 0; i < MAX_ENTRIES; i++)
        if (g_entries[i].path[0])
            erase(&g_entries[i]);
    assert(g_space == 1 << 20);
    g_fault = -1;
    g_is_fat32 = true;
}

static bool holds(const char *path, const char *text)
{
    Entry *e = find(path);
    return e != NULL && !e->is_dir && e->len == (s64)strlen(text) && memcmp(e->data, text, strlen(text)) == 0;
}

static void put(const char *path, const char *text)
{
    assert(add(path, false, (s64)strlen(text)) == 0);
    memcpy(find(path)->data, text, strlen(text));
}

static void receive(const char *text)
{
    assert(P->temp_create(NULL, strlen(text)) == NxbFs_Ok);
    assert(P->temp_write(NULL, 0, text, strlen(text)) == NxbFs_Ok);
    assert(P->temp_flush(NULL) == NxbFs_Ok);
}

static void test_receiving(void)
{
    char back[8];
    reset();
    receive("first");
    receive("second"); // Takes the place of the first.
    assert(P->temp_read(NULL, 1, back, 5) == NxbFs_Ok && memcmp(back, "econd", 5) == 0);
    assert(P->temp_read(NULL, 1, back, 6) == NxbFs_Failed);
    assert(P->temp_commit(NULL, "/a") == NxbFs_Ok);
    assert(holds("/a", "second") && find(NXB_TEMP_PATH) == NULL && g_opens == 0);

    receive("");
    assert(P->temp_commit(NULL, "/empty") == NxbFs_Ok && holds("/empty", ""));
}

static void test_nothing_is_replaced(void)
{
    reset();
    put("/File", "old");
    receive("new");
    // Also if the name differs only by case, and also a folder.
    assert(P->temp_commit(NULL, "/file") == NxbFs_AlreadyExists);
    assert(P->create_dir(NULL, "/file") == NxbFs_AlreadyExists);
    assert(P->create_dir(NULL, "/dir") == NxbFs_Ok);
    assert(P->temp_commit(NULL, "/dir") == NxbFs_AlreadyExists);
    assert(P->rename(NULL, "/dir", "/FILE") == NxbFs_AlreadyExists);
    assert(P->rename(NULL, "/File", "/dir") == NxbFs_AlreadyExists);
    // If it cannot be told, nothing is moved.
    unsigned changes = g_changes;
    g_fault = 0;
    assert(P->temp_commit(NULL, "/other") == NxbFs_Failed);
    g_fault = 1;
    assert(P->rename(NULL, "/File", "/other") == NxbFs_Failed);
    assert(holds("/File", "old") && changes == g_changes);
    // What was received can still be used.
    assert(P->temp_commit(NULL, "/other") == NxbFs_Ok && holds("/other", "new"));
}

static void test_only_noted_cards(void)
{
    const char *path = NXB_INTERNAL_DIR "/fat32";
    reset();
    g_total = 63831015424;
    assert(!sd_may_change());
    assert(P->create_dir(NULL, NXB_INTERNAL_DIR) == NxbFs_Ok);
    // Those of another card, and nothing that merely starts well.
    const char *others[] = {"", "63831015425", "6383101542", "63831015424\n", " 63831015424", "638310154240", "-1", "x",
                            "18446744137540567040"};
    for (size_t i = 0; i < sizeof(others) / sizeof(others[0]); i++) {
        put(path, others[i]);
        assert(!sd_may_change());
        erase(find(path));
    }
    put(path, "63831015424");
    assert(sd_may_change());
    g_total = 0;
    assert(!sd_may_change());
    g_total = -1; // The system does not answer.
    assert(!sd_may_change());
}

static void test_lost_card(void)
{
    char back[4];
    reset();
    receive("data");
    // The open file is of no more use, but a new one is.
    g_generation++;
    assert(P->temp_write(NULL, 0, "DATA", 4) == NxbFs_Failed);
    assert(P->temp_write(NULL, 0, "DATA", 4) == NxbFs_Ok);
    g_generation++;
    assert(P->temp_flush(NULL) == NxbFs_Failed && P->temp_flush(NULL) == NxbFs_Ok);
    g_generation++;
    assert(P->temp_read(NULL, 0, back, 4) == NxbFs_Failed && P->temp_read(NULL, 0, back, 4) == NxbFs_Ok);
    g_generation++;
    assert(P->temp_commit(NULL, "/a") == NxbFs_Ok && holds("/a", "DATA"));
}

static void test_space(void)
{
    reset();
    assert(P->temp_create(NULL, 2 << 20) == NxbFs_NoSpace);
    assert(P->temp_create(NULL, 1UL << 32) == NxbFs_TooLarge);
    g_is_fat32 = false;
    assert(P->temp_create(NULL, 1UL << 32) == NxbFs_NoSpace);
    assert(P->temp_create(NULL, UINT64_MAX) == NxbFs_TooLarge);
    assert(find(NXB_TEMP_PATH) == NULL && g_opens == 0);
}

static void test_moving(void)
{
    reset();
    assert(P->rename(NULL, "/none", "/x") == NxbFs_NotFound);
    assert(P->create_dir(NULL, "/none/x") == NxbFs_NotFound);
    assert(P->create_dir(NULL, "/d") == NxbFs_Ok);
    put("/d/a", "content");
    assert(P->rename(NULL, "/d", "/e") == NxbFs_Ok && holds("/e/a", "content"));
    assert(P->rename(NULL, "/e/a", "/b") == NxbFs_Ok && holds("/b", "content"));
    // A game that has it open keeps it.
    FsFile file;
    assert(fsFsOpenFile(sd_get(), "/b", FsOpenMode_Read, &file) == 0);
    assert(P->rename(NULL, "/b", "/c") == NxbFs_Failed && holds("/b", "content"));
    assert(P->remove_tree(NULL, "/b") == NxbFs_Failed && holds("/b", "content"));
    fsFileClose(&file);
}

static void test_saving(void)
{
    reset();
    unsigned flushes = g_flushes;
    assert(P->save(NULL, "/r", "a longer one", 12) == NxbFs_Ok);
    assert(P->save(NULL, "/r", "short", 5) == NxbFs_Ok);
    assert(holds("/r", "short") && g_flushes == flushes + 2 && g_opens == 0);
    // It never tells that it is stored if it is not.
    for (int i = 0; i < 4; i++) {
        g_fault = i;
        assert(P->save(NULL, "/r", "third", 5) == NxbFs_Failed && g_opens == 0);
    }
    assert(P->save(NULL, "/r", "third", 5) == NxbFs_Ok && holds("/r", "third"));
}

static void test_deleting(void)
{
    reset();
    assert(P->create_dir(NULL, "/d") == NxbFs_Ok);
    put("/d/a", "1");
    put("/d2", "2");
    assert(P->remove(NULL, "/d") == NxbFs_Failed && holds("/d/a", "1"));
    assert(P->remove_tree(NULL, "/d") == NxbFs_Ok);
    assert(find("/d") == NULL && find("/d/a") == NULL && holds("/d2", "2"));
    assert(P->remove_tree(NULL, "/d2") == NxbFs_Ok && P->remove_tree(NULL, "/d2") == NxbFs_NotFound);
    assert(P->create_dir(NULL, "/d") == NxbFs_Ok && P->remove(NULL, "/d") == NxbFs_Ok);
    assert(P->remove(NULL, "/d") == NxbFs_NotFound);
}

int main(void)
{
    test_receiving();
    test_nothing_is_replaced();
    test_only_noted_cards();
    test_lost_card();
    test_space();
    test_moving();
    test_saving();
    test_deleting();
    reset();
    puts("sd ok");
    return 0;
}
