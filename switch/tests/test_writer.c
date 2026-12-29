// Checks what can be changed in a save, and that it is all or nothing. The save here
// behaves as NxbRestoreNeeds says. Whether a console does is not shown by this. To be
// run with sanitizers.
#include <assert.h>
#include <stdio.h>
#include <string.h>

#include "writer.h"

#define GAME 0x0100000000010000
#define BLOCK 0x4000
#define COUNT 8

typedef struct {
    char path[64]; // Empty if there is nothing.
    bool is_dir;
    uint64_t len;
    uint8_t data[64];
} Item;

typedef struct {
    Item items[COUNT];
} Content;

static const NxbSaveId SAVE = {.title = GAME, .user = {1}, .kind = NxbSaveKind_Account};

// What is kept, and what the open save has.
static Content g_kept, g_seen;
static uint64_t g_now, g_revision;
static NxbEnvironment g_environment;
static NxbRunning g_running;
static NxbRestoreRoom g_room;
static bool g_open;
static unsigned g_calls, g_commits;
// In the call with this number, something happens.
static unsigned g_event_at;
static enum { FAIL, START, SAVES } g_event;

static NxbSavesResult step(void)
{
    if (++g_calls != g_event_at)
        return NxbSaves_Ok;
    if (g_event == START)
        g_running = NxbRunning_Yes;
    if (g_event == SAVES)
        g_revision++;
    return g_event == FAIL ? NxbSaves_Failed : NxbSaves_Ok;
}

static uint64_t now_ms(void *ctx)
{
    (void)ctx;
    return g_now;
}

static NxbEnvironment environment(void *ctx)
{
    (void)ctx;
    return g_environment;
}

static NxbRunning running(void *ctx, uint64_t title)
{
    (void)ctx;
    assert(title == GAME);
    step();
    return g_running;
}

static NxbSavesResult save_at(void *ctx, uint32_t position, NxbSaveId *id, uint64_t *size)
{
    (void)ctx, (void)position, (void)id, (void)size;
    assert(!"the other module lists");
    return NxbSaves_Failed;
}

static NxbSavesResult open_save(void *ctx, const NxbSaveId *id)
{
    (void)ctx;
    assert(!g_open && g_environment == NxbEnvironment_SysMmc);
    assert(id->kind == NxbSaveKind_Account || id->kind == NxbSaveKind_Device);
    NxbSavesResult r = step();
    g_open = r == NxbSaves_Ok;
    g_seen = g_kept;
    return r;
}

static void close_save(void *ctx)
{
    (void)ctx;
    assert(g_open);
    g_open = false;
}

static NxbSavesResult revision(void *ctx, uint64_t *out)
{
    (void)ctx;
    assert(g_open);
    NxbSavesResult r = step();
    *out = g_revision;
    return r;
}

static Item *find(const char *path)
{
    for (int i = 0; i < COUNT; i++)
        if (strcmp(g_seen.items[i].path, path) == 0)
            return &g_seen.items[i];
    return NULL;
}

static NxbSavesResult entry_at(void *ctx, const char *path, uint32_t position, NxbSaveEntry *out)
{
    (void)ctx;
    assert(g_open && strcmp(path, "/") == 0);
    memset(out, 0, sizeof(*out));
    for (int i = 0; i < COUNT; i++)
        if (g_seen.items[i].path[0] != '\0' && position-- == 0) {
            strcpy(out->name, g_seen.items[i].path + 1);
            out->is_dir = g_seen.items[i].is_dir;
            out->len = g_seen.items[i].len;
            break;
        }
    return NxbSaves_Ok;
}

static void entries_end(void *ctx)
{
    (void)ctx;
}

static NxbSavesResult read_file(void *ctx, const char *path, uint64_t offset, void *buf, size_t len, size_t *got)
{
    (void)ctx;
    assert(g_open);
    const Item *item = find(path);
    if (item == NULL || item->is_dir)
        return NxbSaves_NotFound;
    *got = offset >= item->len ? 0 : len < item->len - offset ? len : (size_t)(item->len - offset);
    memcpy(buf, item->data + offset, *got);
    return NxbSaves_Ok;
}

static NxbSavesResult room(void *ctx, NxbRestoreRoom *out)
{
    (void)ctx;
    assert(g_open);
    *out = g_room;
    return step();
}

static NxbSavesResult remove_item(void *ctx, const char *path)
{
    (void)ctx;
    assert(g_open && strcmp(path, "/") != 0);
    NxbSavesResult r = step();
    Item *item = find(path);
    if (r == NxbSaves_Ok && item == NULL)
        return NxbSaves_NotFound;
    if (r == NxbSaves_Ok)
        memset(item, 0, sizeof(*item));
    return r;
}

static NxbSavesResult make(const char *path, bool is_dir, uint64_t len)
{
    assert(g_open && path[0] == '/' && path[1] != '\0');
    NxbSavesResult r = step();
    if (r != NxbSaves_Ok)
        return r;
    Item *item = find("");
    if (find(path) != NULL || item == NULL || len > sizeof(item->data))
        return NxbSaves_Failed;
    strcpy(item->path, path);
    item->is_dir = is_dir;
    item->len = len;
    return NxbSaves_Ok;
}

static NxbSavesResult make_folder(void *ctx, const char *path)
{
    (void)ctx;
    return make(path, true, 0);
}

static NxbSavesResult make_file(void *ctx, const char *path, uint64_t len)
{
    (void)ctx;
    return make(path, false, len);
}

static NxbSavesResult write_file(void *ctx, const char *path, uint64_t offset, const void *data, size_t len)
{
    (void)ctx;
    assert(g_open);
    Item *item = find(path);
    assert(item != NULL && !item->is_dir && offset + len <= item->len);
    // Something may be written before it fails.
    memcpy(item->data + offset, data, len);
    return step();
}

static NxbSavesResult commit(void *ctx)
{
    (void)ctx;
    // Not one that is known to be used.
    assert(g_open && g_running == NxbRunning_No);
    NxbSavesResult r = step();
    if (r == NxbSaves_Ok) {
        g_kept = g_seen;
        g_revision++;
        g_commits++;
    }
    return r;
}

static const NxbSavesBackend BACKEND = {
    NULL, now_ms, environment, running, save_at, open_save, close_save, revision, entry_at, entries_end, read_file,
};
static NxbSavesChanges g_changes = {
    NxbRestoreNeeds_All, room, remove_item, make_folder, make_file, write_file, commit,
};

static NxbSaveWriter g_writer;
static uint8_t g_data[NXB_SAVES_MAX_DATA];
static NxbSavesReply g_reply;

static void put(Content *c, int at, const char *path, const char *text)
{
    strcpy(c->items[at].path, path);
    c->items[at].len = strlen(text);
    memcpy(c->items[at].data, text, strlen(text));
}

static void setup(void)
{
    if (g_open)
        nxb_reader_end(&g_writer.reader);
    memset(&g_kept, 0, sizeof(g_kept));
    put(&g_kept, 0, "/a", "present");
    put(&g_kept, 1, "/b", "stays");
    g_now = 1000;
    g_revision = 7;
    g_environment = NxbEnvironment_SysMmc;
    g_running = NxbRunning_No;
    g_room = (NxbRestoreRoom){.total = 64 * BLOCK, .step = 16 * BLOCK, .block = BLOCK};
    g_changes.proven = NxbRestoreNeeds_All;
    g_calls = g_commits = g_event_at = 0;
    nxb_writer_init(&g_writer, &BACKEND, &g_changes);
}

static uint32_t call(uint32_t op, const char *path, uint64_t offset, const char *data)
{
    static struct {
        NxbSavesRequest q;
        uint8_t data[64];
    } m;
    size_t len = data != NULL ? strlen(data) : 0;

    memset(&m, 0, sizeof(m));
    m.q.version = NXB_SAVES_VERSION;
    m.q.op = op;
    m.q.offset = offset;
    m.q.save = SAVE;
    m.q.len = op == NxbSavesOp_Read ? 64 : (uint32_t)len;
    strcpy(m.q.path, path);
    if (len != 0)
        memcpy(m.data, data, len);
    nxb_writer_call(&g_writer, &m, sizeof(m.q) + len, g_data, sizeof(g_data), &g_reply);
    // Never open without its being known.
    assert(g_open == g_writer.reader.is_open);
    return g_reply.result;
}

static uint32_t begin(void)
{
    return call(NxbRestoreOp_Begin, "", g_revision, NULL);
}

// All steps, until one fails.
static uint32_t restore(void)
{
    uint32_t r = begin();
    if (r == 0)
        r = call(NxbRestoreOp_Remove, "/a", 0, NULL);
    if (r == 0)
        r = call(NxbRestoreOp_MakeFile, "/a", 6, NULL);
    if (r == 0)
        r = call(NxbRestoreOp_Write, "/a", 0, "for");
    if (r == 0)
        r = call(NxbRestoreOp_Write, "/a", 3, "mer");
    if (r == 0)
        r = call(NxbRestoreOp_MakeFolder, "/d", 0, NULL);
    if (r == 0)
        r = call(NxbRestoreOp_MakeFile, "/d/empty", 0, NULL);
    if (r == 0)
        r = call(NxbSavesOp_Read, "/a", 0, NULL);
    if (r == 0)
        assert(g_reply.len == 6 && memcmp(g_data, "former", 6) == 0);
    if (r == 0)
        r = call(NxbRestoreOp_Commit, "", 0, NULL);
    return r;
}

static void test_restore(void)
{
    setup();
    assert(begin() == 0 && g_reply.revision == 7 && g_reply.len == sizeof(NxbRestoreRoom));
    assert(memcmp(g_data, &g_room, sizeof(g_room)) == 0);
    assert(restore() == 0 && !g_open && g_commits == 1);
    g_seen = g_kept;
    assert(find("/a")->len == 6 && find("/b") != NULL && find("/d")->is_dir && find("/d/empty")->len == 0);
    // Not a second time.
    assert(call(NxbRestoreOp_Commit, "", 0, NULL) == NxbSaves_Closed && g_commits == 1);
}

// Whatever happens at whatever time: nothing or everything is kept.
static void test_all_or_nothing(void)
{
    setup();
    Content before = g_kept;
    assert(restore() == 0);
    Content after = g_kept;
    unsigned calls = g_calls, kept = 0, same = 0;
    for (g_event = FAIL; g_event <= SAVES; g_event++) {
        for (unsigned at = 1; at <= calls; at++) {
            setup();
            g_event_at = at;
            uint32_t r = restore();
            // Only reading may fail without closing it. Then whoever asked is gone.
            assert(!g_open || (r != 0 && g_writer.reader.request.op == NxbSavesOp_Read));
            nxb_reader_end(&g_writer.reader);
            assert(!g_open);
            bool is_kept = memcmp(&g_kept, &after, sizeof(after)) == 0;
            assert(is_kept || memcmp(&g_kept, &before, sizeof(before)) == 0);
            assert(is_kept || r != 0);
            assert(is_kept == (g_commits == 1));
            kept += is_kept;
            same += !is_kept;
        }
    }
    assert(kept > 0 && same > 20);
}

static void test_needs(void)
{
    for (uint32_t need = 1; need < NxbRestoreNeeds_All; need *= 2) {
        setup();
        g_changes.proven = NxbRestoreNeeds_All & ~need;
        assert(begin() == NxbRestore_Unproven && g_reply.next == need && !g_open && g_calls == 0);
    }
    setup();
    g_changes.proven = 0;
    assert(restore() == NxbRestore_Unproven && g_reply.next == NxbRestoreNeeds_All);
}

static void test_begin(void)
{
    setup();
    assert(call(NxbRestoreOp_Begin, "", 6, NULL) == NxbRestore_Changed && !g_open);
    g_environment = NxbEnvironment_EmuMmc;
    assert(begin() == NxbSaves_Unknown && !g_open);
    g_environment = NxbEnvironment_Unknown;
    assert(begin() == NxbSaves_Unknown && !g_open);
    setup();
    g_running = NxbRunning_Yes;
    assert(begin() == NxbSaves_Busy && !g_open);
    g_running = NxbRunning_Unknown;
    assert(begin() == NxbSaves_Unknown && !g_open);

    const NxbRestoreRoom rooms[] = {
        {0, 0, 0}, {1 << 20, 1 << 20, 0}, {1 << 20, 1 << 20, 1000}, {1 << 20, 1 << 20, 256}, {1 << 20, 100, 512},
    };
    for (size_t i = 0; i < sizeof(rooms) / sizeof(rooms[0]); i++) {
        setup();
        g_room = rooms[i];
        assert(begin() == NxbSaves_Unknown && !g_open);
    }

    // Other kinds, and saves of the system.
    for (int kind = 0; kind < 8; kind++) {
        setup();
        NxbSavesRequest q = {.version = NXB_SAVES_VERSION, .op = NxbRestoreOp_Begin, .offset = 7, .save = SAVE};
        q.save.kind = (uint8_t)kind;
        if (kind != NxbSaveKind_Account)
            memset(q.save.user, 0, sizeof(q.save.user));
        nxb_writer_call(&g_writer, &q, sizeof(q), g_data, sizeof(g_data), &g_reply);
        assert((g_reply.result == 0) == (kind == NxbSaveKind_Account || kind == NxbSaveKind_Device));
        q.save.title = 0x0100000000001000;
        nxb_writer_call(&g_writer, &q, sizeof(q), g_data, sizeof(g_data), &g_reply);
        assert(g_reply.result == NxbSaves_Refused && !g_open);
    }
    // Neither of the other module's requests is taken.
    setup();
    assert(call(NxbSavesOp_Open, "", 0, NULL) == NxbSaves_Refused);
    assert(call(NxbSavesOp_List, "", 0, NULL) == NxbSaves_Refused);
}

// Each closes the save, so that what came before is not kept either.
static void test_refused(void)
{
    static const struct {
        uint32_t op;
        const char *path;
        uint64_t offset;
        const char *data;
    } BAD[] = {
        {NxbRestoreOp_Remove, "/", 0, NULL},
        {NxbRestoreOp_Remove, "", 0, NULL},
        {NxbRestoreOp_Remove, "/a/", 0, NULL},
        {NxbRestoreOp_Remove, "/../a", 0, NULL},
        {NxbRestoreOp_Remove, "/a:b", 0, NULL},
        {NxbRestoreOp_Remove, "/missing", 0, NULL},
        {NxbRestoreOp_Remove, "/a", 0, "data"},
        {NxbRestoreOp_MakeFile, "/a", 3, NULL}, // It is there.
        {NxbRestoreOp_MakeFolder, "/a", 0, NULL},
        {NxbRestoreOp_Write, "/a", 0, "data"}, // It was not made.
        {NxbRestoreOp_MakeFile, "/big", 16 * BLOCK, NULL},
        {NxbRestoreOp_MakeFile, "/big", UINT64_MAX, NULL},
        {NxbRestoreOp_Commit, "", 0, "data"},
        {22, "/a", 0, NULL},
        {0, "", 0, NULL},
    };
    for (size_t i = 0; i < sizeof(BAD) / sizeof(BAD[0]); i++) {
        setup();
        assert(begin() == 0 && call(NxbRestoreOp_Remove, "/b", 0, NULL) == 0);
        assert(call(BAD[i].op, BAD[i].path, BAD[i].offset, BAD[i].data) != 0 && !g_open);
        assert(call(NxbRestoreOp_Commit, "", 0, NULL) == NxbSaves_Closed && g_commits == 0);
    }

    // While a file is written, nothing but its next part.
    static const struct {
        uint32_t op;
        const char *path;
        uint64_t offset;
        const char *data;
    } NOT_NEXT[] = {
        {NxbRestoreOp_Write, "/c", 0, "ab"},   {NxbRestoreOp_Write, "/c", 3, "c"},
        {NxbRestoreOp_Write, "/c", 2, "cde"},  {NxbRestoreOp_Write, "/c", 2, NULL},
        {NxbRestoreOp_Write, "/b", 2, "cd"},   {NxbRestoreOp_Remove, "/b", 0, NULL},
        {NxbRestoreOp_MakeFile, "/e", 0, NULL}, {NxbRestoreOp_Commit, "", 0, NULL},
    };
    for (size_t i = 0; i < sizeof(NOT_NEXT) / sizeof(NOT_NEXT[0]); i++) {
        setup();
        assert(begin() == 0 && call(NxbRestoreOp_MakeFile, "/c", 4, NULL) == 0);
        assert(call(NxbRestoreOp_Write, "/c", 0, "ab") == 0);
        assert(call(NOT_NEXT[i].op, NOT_NEXT[i].path, NOT_NEXT[i].offset, NOT_NEXT[i].data) == NxbSaves_Refused);
        assert(!g_open && g_commits == 0);
    }
}

// Every change takes a block for its description, and its content whole blocks.
static void test_room(void)
{
    for (int fits = 0; fits < 2; fits++) {
        setup();
        g_room.step = (5 + (uint64_t)fits) * BLOCK;
        assert(begin() == 0 && call(NxbRestoreOp_Remove, "/a", 0, NULL) == 0);
        assert(call(NxbRestoreOp_MakeFolder, "/d", 0, NULL) == 0);
        assert(call(NxbRestoreOp_MakeFile, "/c", 1, NULL) == 0);
        assert(call(NxbRestoreOp_Write, "/c", 0, "x") == 0);
        assert(call(NxbRestoreOp_MakeFile, "/e", 1, NULL) == (fits ? 0 : NxbRestore_NoSpace));
        assert(g_open == fits);
        // It starts anew.
        assert(begin() == 0 && g_writer.used == 0 && call(NxbRestoreOp_Remove, "/a", 0, NULL) == 0);
    }
}

// Changes are dropped if nobody goes on, and by anything that cannot be a request.
static void test_dropped(void)
{
    setup();
    assert(begin() == 0 && call(NxbRestoreOp_Remove, "/a", 0, NULL) == 0);
    assert(call(NxbSavesOp_Close, "", 0, NULL) == 0 && !g_open);
    assert(begin() == 0);
    g_now += NXB_READER_LOOK_MS;
    g_running = NxbRunning_Yes;
    nxb_reader_look(&g_writer.reader);
    assert(!g_open);
    g_running = NxbRunning_No;
    // The console slept.
    assert(begin() == 0);
    g_now += 5000;
    assert(call(NxbRestoreOp_Commit, "", 0, NULL) == NxbSaves_Closed && g_commits == 0);

    // Something else changed it.
    setup();
    assert(begin() == 0 && call(NxbRestoreOp_Remove, "/a", 0, NULL) == 0);
    g_revision++;
    assert(call(NxbRestoreOp_Commit, "", 0, NULL) == NxbRestore_Changed && !g_open && g_commits == 0);

    const Content before = g_kept;
    static uint8_t noise[sizeof(NxbSavesRequest) + 100];
    uint64_t x = 1;
    for (int i = 0; i < 20000; i++) {
        for (size_t j = 0; j < sizeof(noise); j += 8) {
            x ^= x << 13, x ^= x >> 7, x ^= x << 17;
            memcpy(noise + j, &x, j + 8 <= sizeof(noise) ? 8 : sizeof(noise) - j);
        }
        NxbSavesRequest q;
        memcpy(&q, noise, sizeof(q));
        q.version = NXB_SAVES_VERSION;
        q.op = NxbRestoreOp_Begin + q.op % 7;
        if (i % 2 == 0)
            memcpy(noise, &q, 8);
        assert(begin() == 0);
        nxb_writer_call(&g_writer, noise, x % (sizeof(noise) + 1), g_data, sizeof(g_data), &g_reply);
        // Of these, only that to commit needs nothing else to be right.
        assert(g_reply.result != 0 || g_writer.reader.request.op == NxbRestoreOp_Commit);
        assert(memcmp(&g_kept, &before, sizeof(before)) == 0);
    }
    nxb_writer_call(&g_writer, NULL, 0, NULL, 0, &g_reply);
    assert(g_reply.result == NxbSaves_Refused && !g_open);
}

int main(void)
{
    test_restore();
    test_all_or_nothing();
    test_needs();
    test_begin();
    test_refused();
    test_room();
    test_dropped();
    puts("writer: ok");
    return 0;
}
