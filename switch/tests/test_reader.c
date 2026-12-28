// Checks which saves can be read, and when. To be run with sanitizers.
#include <assert.h>
#include <stdio.h>
#include <string.h>

#include "reader.h"

#define GAME 0x0100000000010000
#define OTHER 0x0100000000012000

static uint64_t g_random = 1;

static uint32_t rnd(uint32_t limit)
{
    g_random ^= g_random << 13;
    g_random ^= g_random >> 7;
    g_random ^= g_random << 17;
    return (uint32_t)(g_random >> 32) % limit;
}

static uint64_t g_now;
static NxbEnvironment g_environment;
static NxbRunning g_game, g_other;
static bool g_open, g_listing;
static uint64_t g_revision;
static NxbSavesResult g_next_failure;
static unsigned g_calls;
// The game starts during the call with this number.
static unsigned g_start_at;
static NxbSaveId g_opened;

static const NxbSaveId ACCOUNT = {.title = GAME, .user = {1}, .kind = NxbSaveKind_Account};
static const NxbSaveId SAVES[] = {
    {.title = GAME, .user = {1}, .kind = NxbSaveKind_Account},
    {.title = 0x0100000000001000, .user = {1}, .kind = NxbSaveKind_Account}, // Part of the system.
    {.title = 0, .kind = 0},                                               // A save of the system.
    {.title = GAME, .kind = NxbSaveKind_Device},
    {.title = GAME, .kind = 6}, // Unknown.
    {.title = OTHER, .kind = NxbSaveKind_Bcat},
    {.title = OTHER, .kind = NxbSaveKind_Cache, .index = 3},
    {.title = OTHER, .kind = NxbSaveKind_CacheOnSd, .index = 3},
};
#define SAVE_COUNT (sizeof(SAVES) / sizeof(SAVES[0]))

static void step(void)
{
    if (++g_calls == g_start_at)
        g_game = NxbRunning_Yes;
}

static NxbSavesResult failure(void)
{
    step();
    NxbSavesResult r = g_next_failure;
    g_next_failure = NxbSaves_Ok;
    return r;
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
    step();
    return title == GAME ? g_game : g_other;
}

static NxbSavesResult save_at(void *ctx, uint32_t position, NxbSaveId *id, uint64_t *size)
{
    (void)ctx;
    NxbSavesResult r = failure();
    if (r != NxbSaves_Ok)
        return r;
    if (position >= SAVE_COUNT)
        return NxbSaves_NotFound;
    *id = SAVES[position];
    *size = 1000 + position;
    return NxbSaves_Ok;
}

static NxbSavesResult open_save(void *ctx, const NxbSaveId *id)
{
    (void)ctx;
    assert(!g_open);
    // Nothing but the known kinds ever gets here, and only for titles.
    assert(id->kind >= 1 && id->kind <= 5 && id->title >= GAME);
    NxbSavesResult r = failure();
    if (r != NxbSaves_Ok)
        return r;
    for (size_t i = 0; i < SAVE_COUNT; i++) {
        if (memcmp(id, &SAVES[i], sizeof(*id)) == 0) {
            g_open = true;
            g_opened = *id;
            return NxbSaves_Ok;
        }
    }
    return NxbSaves_NotFound;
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
    *out = g_revision;
    return failure();
}

static void check_path(const char *path)
{
    size_t n = strlen(path);
    assert(g_open && path[0] == '/' && n <= NXB_PATH_MAX);
    assert(strstr(path, "//") == NULL && strstr(path, "/../") == NULL && strstr(path, "/./") == NULL);
    assert(n < 3 || strcmp(path + n - 3, "/..") != 0);
    assert(strpbrk(path, "\\:\n") == NULL);
}

static NxbSavesResult entry_at(void *ctx, const char *path, uint32_t position, NxbSaveEntry *out)
{
    (void)ctx;
    check_path(path);
    g_listing = true;
    NxbSavesResult r = failure();
    if (r != NxbSaves_Ok)
        return r;
    if (strcmp(path, "/missing") == 0)
        return NxbSaves_NotFound;
    uint32_t count = strcmp(path, "/empty") == 0 ? 0 : strcmp(path, "/endless") == 0 ? UINT32_MAX : 200;
    memset(out, 0xAA, sizeof(*out));
    out->name[0] = '\0';
    if (position < count) {
        // Long names, so that several pages are needed.
        memset(out->name, 'n', 600);
        snprintf(out->name + 600, sizeof(out->name) - 600, "%u", position);
        out->is_dir = position % 2;
        out->len = position;
    }
    return NxbSaves_Ok;
}

static void entries_end(void *ctx)
{
    (void)ctx;
    g_listing = false;
}

static NxbSavesResult read_file(void *ctx, const char *path, uint64_t offset, void *buf, size_t len, size_t *got)
{
    (void)ctx;
    check_path(path);
    assert(len <= NXB_SAVES_MAX_DATA && offset <= INT64_MAX);
    NxbSavesResult r = failure();
    if (r != NxbSaves_Ok)
        return r;
    *got = offset >= 100000 ? 0 : 100000 - offset < len ? (size_t)(100000 - offset) : len;
    memset(buf, 7, *got);
    return NxbSaves_Ok;
}

static const NxbSavesBackend BACKEND = {
    .now_ms = now_ms,
    .environment = environment,
    .running = running,
    .save_at = save_at,
    .open = open_save,
    .close = close_save,
    .revision = revision,
    .entry_at = entry_at,
    .entries_end = entries_end,
    .read = read_file,
};

static NxbSaveReader g_reader;
static uint8_t g_data[NXB_SAVES_MAX_DATA];
static NxbSavesReply g_reply;

static NxbSavesRequest request(NxbSavesOp op, const char *path)
{
    NxbSavesRequest q = {.version = NXB_SAVES_VERSION, .op = op, .len = 1000, .save = ACCOUNT};
    snprintf(q.path, sizeof(q.path), "%s", path);
    return q;
}

static NxbSavesResult ask(const NxbSavesRequest *q)
{
    nxb_reader_call(&g_reader, q, sizeof(*q), g_data, sizeof(g_data), &g_reply);
    assert(!g_listing);
    assert(g_reply.len <= sizeof(g_data));
    // A refusal gives nothing away.
    assert(g_reply.result == NxbSaves_Ok || (g_reply.len == 0 && g_reply.next == 0 && g_reply.revision == 0));
    return g_reply.result;
}

static NxbSavesResult ask_for(NxbSavesOp op, const char *path)
{
    NxbSavesRequest q = request(op, path);
    return ask(&q);
}

static void reset(void)
{
    if (g_reader.backend != NULL)
        nxb_reader_end(&g_reader);
    assert(!g_open);
    g_now = 1000;
    g_environment = NxbEnvironment_SysMmc;
    g_game = g_other = NxbRunning_No;
    g_revision = 5;
    g_next_failure = NxbSaves_Ok;
    g_calls = g_start_at = 0;
    nxb_reader_init(&g_reader, &BACKEND);
}

static uint64_t get(const uint8_t *p, size_t n)
{
    uint64_t v = 0;
    for (size_t i = 0; i < n; i++)
        v |= (uint64_t)p[i] << (8 * i);
    return v;
}

static void test_reading(void)
{
    reset();
    assert(ask_for(NxbSavesOp_Info, "") == NxbSaves_Ok && g_reply.environment == NxbEnvironment_SysMmc);
    assert(ask_for(NxbSavesOp_Read, "/a") == NxbSaves_Closed);
    assert(ask_for(NxbSavesOp_Dir, "/") == NxbSaves_Closed);
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok && g_reply.revision == 5 && g_open);

    NxbSavesRequest q = request(NxbSavesOp_Dir, "/");
    unsigned count = 0, pages = 0;
    do {
        assert(ask(&q) == NxbSaves_Ok);
        for (size_t at = 0; at < g_reply.len; count++) {
            assert(g_data[at] == count % 2);
            assert(get(g_data + at + 1, 8) == (count % 2 ? 0 : count));
            at += 11 + (size_t)get(g_data + at + 9, 2);
            assert(at <= g_reply.len);
        }
        assert(g_reply.next == 0 || g_reply.next > q.first);
        q.first = g_reply.next;
        pages++;
    } while (q.first != 0);
    assert(count == 200 && pages > 2);
    assert(ask_for(NxbSavesOp_Dir, "/empty") == NxbSaves_Ok && g_reply.len == 0);
    assert(ask_for(NxbSavesOp_Dir, "/missing") == NxbSaves_NotFound);

    q = request(NxbSavesOp_Read, "/a/b");
    q.offset = 99990;
    assert(ask(&q) == NxbSaves_Ok && g_reply.len == 10 && g_reply.revision == 5);
    g_revision = 6;
    assert(ask(&q) == NxbSaves_Ok && g_reply.revision == 6);
    assert(ask_for(NxbSavesOp_Close, "") == NxbSaves_Ok && !g_open);
    assert(ask_for(NxbSavesOp_Close, "") == NxbSaves_Ok);
}

// The last position cannot be continued from. Nothing may stay open there either.
static void test_last_position(void)
{
    reset();
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok);
    NxbSavesRequest q = request(NxbSavesOp_Dir, "/endless");
    for (uint32_t before = 0; before < 3; before++) {
        q.first = UINT32_MAX - before;
        assert(ask(&q) == NxbSaves_Refused && !g_listing && g_reply.len == 0);
    }
    assert(ask_for(NxbSavesOp_Dir, "/folder") == NxbSaves_Ok && g_reply.len != 0);
}

static void test_list(void)
{
    reset();
    assert(ask_for(NxbSavesOp_List, "") == NxbSaves_Ok);
    static const uint8_t KINDS[] = {1, 3, 2, 4, 5};
    assert(g_reply.len == 5 * 35 && g_reply.next == 0);
    for (size_t i = 0; i < 5; i++)
        assert(g_data[i * 35 + 24] == KINDS[i]);
    // Pages that hold one save each.
    NxbSavesRequest q = request(NxbSavesOp_List, "");
    unsigned count = 0;
    do {
        nxb_reader_call(&g_reader, &q, sizeof(q), g_data, 40, &g_reply);
        assert(g_reply.result == NxbSaves_Ok && g_reply.len == 35);
        q.first = g_reply.next;
        count++;
    } while (q.first != 0);
    assert(count == 5);
    // It would never end otherwise.
    q.first = 0;
    nxb_reader_call(&g_reader, &q, sizeof(q), g_data, 34, &g_reply);
    assert(g_reply.result == NxbSaves_Refused);
    // A list that is cut short is no list.
    g_next_failure = NxbSaves_Failed;
    assert(ask(&q) == NxbSaves_Failed);
    // Listing works while the game runs.
    g_game = NxbRunning_Yes;
    assert(ask(&q) == NxbSaves_Ok);
}

static void test_refusals(void)
{
    NxbSaveId bad[] = {
        {.title = GAME, .user = {1}, .kind = 0},
        {.title = GAME, .kind = 6},
        {.title = GAME, .kind = 255},
        {.title = GAME, .kind = NxbSaveKind_Account},              // No user.
        {.title = GAME, .user = {1}, .kind = NxbSaveKind_Device},   // A user.
        {.title = GAME, .user = {1}, .kind = NxbSaveKind_Account, .index = 1},
        {.title = GAME, .user = {1}, .kind = NxbSaveKind_Account, .zero = {1}},
        {.title = 0, .user = {1}, .kind = NxbSaveKind_Account},
        {.title = GAME - 1, .user = {1}, .kind = NxbSaveKind_Account},
        {.title = 0x8000000000000050, .user = {1}, .kind = NxbSaveKind_Account},
    };
    reset();
    for (size_t i = 0; i < sizeof(bad) / sizeof(bad[0]); i++) {
        NxbSavesRequest q = request(NxbSavesOp_Open, "");
        q.save = bad[i];
        assert(ask(&q) == NxbSaves_Refused && !g_open);
    }
    NxbSavesRequest q = request(NxbSavesOp_Open, "");
    q.save.title = OTHER;
    assert(ask(&q) == NxbSaves_NotFound);

    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok);
    static const char *const PATHS[] = {"",      "a",    "//",      "/a/",   "/a//b", "/.",     "/..",
                                        "/../a", "/a/.", "/a/../b", "/a\\b", "/a:b",  "/a\nb", "save:/a"};
    for (size_t i = 0; i < sizeof(PATHS) / sizeof(PATHS[0]); i++) {
        assert(ask_for(NxbSavesOp_Dir, PATHS[i]) == NxbSaves_Refused);
        assert(ask_for(NxbSavesOp_Read, PATHS[i]) == NxbSaves_Refused);
    }
    q = request(NxbSavesOp_Read, "/a");
    memset(q.path + 1, 'a', sizeof(q.path) - 1); // Not terminated.
    assert(ask(&q) == NxbSaves_Refused);
    q.path[NXB_PATH_MAX + 1] = '\0'; // Too long.
    assert(ask(&q) == NxbSaves_Refused);
    q = request(NxbSavesOp_Read, "/a");
    q.len = NXB_SAVES_MAX_DATA + 1;
    assert(ask(&q) == NxbSaves_Refused);
    q.len = 1;
    q.offset = UINT64_MAX;
    assert(ask(&q) == NxbSaves_Refused);
    q = request((NxbSavesOp)7, "/a");
    assert(ask(&q) == NxbSaves_Refused);
    q = request(NxbSavesOp_Read, "/a");
    q.version++;
    assert(ask(&q) == NxbSaves_Refused);
    q.version--;
    nxb_reader_call(&g_reader, &q, sizeof(q) - 1, g_data, sizeof(g_data), &g_reply);
    assert(g_reply.result == NxbSaves_Refused);
    nxb_reader_call(&g_reader, NULL, 0, NULL, 0, &g_reply);
    assert(g_reply.result == NxbSaves_Refused);
    nxb_reader_call(&g_reader, &q, sizeof(q), NULL, 10, &g_reply);
    assert(g_reply.result == NxbSaves_Refused);
    nxb_reader_call(&g_reader, &q, sizeof(q), g_data, 10, &g_reply); // Less room than asked for.
    assert(g_reply.result == NxbSaves_Refused);
    assert(ask(&q) == NxbSaves_Ok);

    // Saves are not offered if nobody knows whose they are.
    reset();
    g_environment = NxbEnvironment_Unknown;
    assert(ask_for(NxbSavesOp_List, "") == NxbSaves_Unknown);
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Unknown && !g_open);
}

static void test_running(void)
{
    // Listing reads no save, so it is possible whatever runs, and if a game starts
    // during it.
    static const NxbRunning STATES[] = {NxbRunning_No, NxbRunning_Yes, NxbRunning_Unknown};
    uint32_t len = 0;
    for (int i = 0; i < 3; i++) {
        reset();
        g_game = g_other = STATES[i];
        g_start_at = i == 0 ? 3 : 0;
        assert(ask_for(NxbSavesOp_List, "") == NxbSaves_Ok && !g_open);
        assert(g_reply.len != 0 && (i == 0 || g_reply.len == len));
        len = g_reply.len;
    }
    // It does not keep an open save from being closed.
    reset();
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok);
    g_game = NxbRunning_Yes;
    g_now += NXB_READER_LOOK_MS;
    assert(ask_for(NxbSavesOp_List, "") == NxbSaves_Ok && !g_open);
    // Only the title of the save counts.
    reset();
    g_other = NxbRunning_Yes;
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok && ask_for(NxbSavesOp_Read, "/a") == NxbSaves_Ok);
    reset();
    g_game = NxbRunning_Yes;
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Busy && !g_open);
    g_game = NxbRunning_Unknown;
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Unknown && !g_open);
    g_game = NxbRunning_No;
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok);
    // It is noticed without any request.
    g_game = NxbRunning_Unknown;
    g_now += NXB_READER_LOOK_MS;
    nxb_reader_look(&g_reader);
    assert(!g_open && ask_for(NxbSavesOp_Read, "/a") == NxbSaves_Closed);

    // Whenever the game starts, the save is closed right after that request, and
    // the answer to it gives nothing.
    static const NxbSavesOp OPS[] = {NxbSavesOp_Open, NxbSavesOp_Dir, NxbSavesOp_Read};
    for (int i = 0; i < 3; i++) {
        for (unsigned at = 1;; at++) {
            reset();
            assert(i == 0 || ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok);
            g_calls = 0;
            g_start_at = at;
            NxbSavesResult r = ask_for(OPS[i], "/a");
            if (g_calls < at) {
                assert(r == NxbSaves_Ok && at > 2);
                break;
            }
            assert((r == NxbSaves_Busy || r == NxbSaves_Closed) && !g_open);
        }
    }
}

static void test_closing(void)
{
    // Nobody asks any more.
    reset();
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok);
    for (int i = 0; i < 100; i++) {
        g_now += NXB_READER_LOOK_MS;
        nxb_reader_look(&g_reader);
        assert(g_open);
    }
    g_now += NXB_READER_LOOK_MS;
    nxb_reader_look(&g_reader);
    assert(!g_open);
    // The console slept.
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok);
    g_now += 4000;
    assert(ask_for(NxbSavesOp_Read, "/a") == NxbSaves_Closed && !g_open);
    // The other side is gone.
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok);
    nxb_reader_end(&g_reader);
    assert(!g_open);
    // Opening another save closes the first one, even if it fails.
    assert(ask_for(NxbSavesOp_Open, "") == NxbSaves_Ok);
    NxbSavesRequest q = request(NxbSavesOp_Open, "");
    q.save = SAVES[6];
    assert(ask(&q) == NxbSaves_Ok && g_opened.title == OTHER);
    q.save.kind = 0;
    assert(ask(&q) == NxbSaves_Refused && !g_open);
    // Without a revision there is no reading.
    q = request(NxbSavesOp_Open, "");
    for (unsigned at = 0; at < 2; at++) {
        g_next_failure = NxbSaves_Failed;
        assert(ask(&q) == NxbSaves_Failed && !g_open);
    }
    assert(ask(&q) == NxbSaves_Ok);
    g_next_failure = NxbSaves_Failed;
    assert(ask_for(NxbSavesOp_Read, "/a") == NxbSaves_Failed);
}

static void test_random(void)
{
    unsigned answers = 0;
    reset();
    for (int i = 0; i < 200000; i++) {
        static const char *const PATHS[] = {"/", "/a", "/a/b", "/empty", "/missing", "/..", "a", ""};
        NxbSavesRequest q = request((NxbSavesOp)rnd(8), PATHS[rnd(8)]);
        q.first = rnd(3) ? 0 : rnd(5) ? rnd(300) : UINT32_MAX - rnd(3);
        q.len = rnd(5) ? rnd(70000) : UINT32_MAX - rnd(3);
        q.offset = rnd(5) ? rnd(110000) : UINT64_MAX - rnd(3);
        q.save = SAVES[rnd(SAVE_COUNT)];
        if (rnd(4) == 0)
            ((uint8_t *)&q)[rnd(sizeof(q))] = (uint8_t)rnd(256);
        g_next_failure = rnd(10) ? NxbSaves_Ok : (NxbSavesResult)(1 + rnd(3));
        g_game = rnd(20) ? NxbRunning_No : (NxbRunning)(1 + rnd(2));
        g_now += rnd(50) ? rnd(200) : rnd(20000);
        size_t room = rnd(4) ? sizeof(g_data) : rnd(sizeof(g_data));
        nxb_reader_call(&g_reader, &q, rnd(50) ? sizeof(q) : rnd(sizeof(q)), g_data, room, &g_reply);
        assert(g_reply.len <= room && !g_listing);
        assert(!g_open || g_opened.title != GAME || g_game == NxbRunning_No);
        answers += g_reply.result == NxbSaves_Ok;
        if (rnd(100) == 0)
            nxb_reader_end(&g_reader);
        if (rnd(10) == 0)
            nxb_reader_look(&g_reader);
    }
    assert(answers > 20000);
}

static uint64_t emummc_id(const char *text)
{
    uint64_t id = 99;
    return nxb_emummc_id(text, strlen(text), &id) ? id : 0;
}

static void test_emummc_id(void)
{
    // Systems in different places are different ones, even with the same id.
    static const char *const DIFFERENT[] = {
        "[emummc]\nenabled=1\nsector=0x2\nid=0x0000\n",
        "[emummc]\nenabled=1\nsector=0x8000\nid=0x0000\n",
        "[emummc]\nenabled=1\npath=emuMMC/SD00\nid=0x0000\n",
        "[emummc]\nenabled=1\npath=emuMMC/SD01\nid=0x0000\n",
        "[emummc]\nenabled=1\npath=2\n",
    };
    // The same system written in several ways.
    static const char *const SAME[][2] = {
        {"[emummc]\nenabled=1\nsector=0x8000\nid=0x0000\n", "[emummc]\r\n id = 0x5AfE\r\nsector = 8000\r\nenabled = 1"},
        {"[emummc]\nenabled=1\npath=emuMMC/SD00\n", "[emummc]\nnintendo_path=x\npath=/emummc/sd00/\nenabled=1\n"},
        {"[emummc]\nenabled=1\nsector=0x8000\n", "[emummc]\nenabled=1\nsector=0x8000\npath=emuMMC/SD00\n"},
        {"[emummc]\nenabled=1\npath=a\n", "[emummc]\nenabled=1\nsector=0x0\npath=a\n"},
        {"[emummc]\nenabled=1\npath=a\n", "[other]\npath=b\n[emummc]\nenabled=1\npath=a\n[third]\npath=c\nenabled=0"},
    };
    static const char *const UNKNOWN[] = {
        "[emummc]\nenabled=0\nsector=0x2\n",
        "[emummc]\nsector=0x2\n",
        "[other]\nenabled=1\nsector=0x2\n",
        "[emummc]\nenabled=1\nid=0x1\n",
        "[emummc]\nenabled=1\nsector=\npath=a\n",
        "[emummc]\nenabled=1\nsector=0x123456789\n",
        "[emummc]\nenabled=1\nsector=xyz\n",
        "[emummc]\nenabled=1\npath=/\n",
        "",
        "=\n[\n]\n\n",
    };
    size_t count = sizeof(DIFFERENT) / sizeof(DIFFERENT[0]);
    for (size_t i = 0; i < count; i++) {
        assert(emummc_id(DIFFERENT[i]) != 0);
        for (size_t j = 0; j < i; j++)
            assert(emummc_id(DIFFERENT[i]) != emummc_id(DIFFERENT[j]));
    }
    for (size_t i = 0; i < sizeof(SAME) / sizeof(SAME[0]); i++)
        assert(emummc_id(SAME[i][0]) != 0 && emummc_id(SAME[i][0]) == emummc_id(SAME[i][1]));
    for (size_t i = 0; i < sizeof(UNKNOWN) / sizeof(UNKNOWN[0]); i++)
        assert(emummc_id(UNKNOWN[i]) == 0);
}

int main(void)
{
    test_reading();
    test_last_position();
    test_list();
    test_refusals();
    test_running();
    test_closing();
    test_random();
    test_emummc_id();
    printf("reader: ok\n");
    return 0;
}
