// Feeds the server damaged and random requests, to be run with sanitizers.
// What it does with proper ones is tested together with the Windows code.
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "nxb_server.h"

#define MAX_TEMP (256 * 1024)
#define ROUNDS 2000

static uint64_t g_random = 1;

static uint32_t rnd(uint32_t limit)
{
    g_random ^= g_random << 13;
    g_random ^= g_random >> 7;
    g_random ^= g_random << 17;
    return (uint32_t)(g_random >> 32) % limit;
}

// A small storage that checks how it is used.
static bool g_dir_open;
static int g_dir_left;
static bool g_temp;
static uint64_t g_temp_len;
static uint8_t g_temp_data[MAX_TEMP];
static unsigned g_commits, g_reads, g_pages, g_moves, g_purges, g_trash_entries, g_tickets;

static void check_path(const char *path)
{
    assert(nxb_path_check(path, strlen(path)) == NxbPath_Ok);
    assert(!nxb_path_is_internal(path, strlen(path)));
}

// Paths of the server's own files, which no request can name.
static bool is_own(const char *path)
{
    assert(nxb_path_check(path, strlen(path)) == NxbPath_Ok);
    return strcmp(path, NXB_INTERNAL_DIR) == 0 || strncmp(path, NXB_TRASH_DIR, strlen(NXB_TRASH_DIR)) == 0 ||
           strcmp(path, NXB_REPLACING_PATH) == 0;
}

static NxbFsResult maybe_fail(void)
{
    return rnd(50) == 0 ? (NxbFsResult)(1 + rnd(NxbFs_Failed)) : NxbFs_Ok;
}

static NxbFsResult fs_stat(void *ctx, const char *path, NxbFileInfo *out)
{
    (void)ctx;
    if (is_own(path))
        return rnd(2) ? NxbFs_NotFound : maybe_fail();
    check_path(path);
    if (strncmp(path, "/new", 4) == 0)
        return NxbFs_NotFound;
    out->is_dir = path[1] == '\0' || path[1] == 'd';
    out->len = 100;
    out->version = 7;
    return maybe_fail();
}

static NxbFsResult fs_volume(void *ctx, uint64_t *total, uint64_t *free)
{
    (void)ctx;
    *total = *free = 1;
    return maybe_fail();
}

static uint8_t g_saved[NXB_DIGEST_LEN + 9 + NXB_PATH_MAX];
static size_t g_saved_len;

static NxbFsResult fs_read(void *ctx, const char *path, uint64_t offset, void *buf, size_t len, size_t *got)
{
    (void)ctx;
    (void)offset;
    assert(len <= NXB_MAX_DATA);
    if (is_own(path)) {
        // What was stored last, sometimes damaged.
        if (rnd(3) != 0 && g_saved_len <= len) {
            memcpy(buf, g_saved, g_saved_len);
            *got = g_saved_len;
            if (rnd(4) == 0 && *got != 0)
                ((uint8_t *)buf)[rnd((uint32_t)*got)] ^= 1;
            return maybe_fail();
        }
        // Or anything of any length.
        *got = rnd((uint32_t)len + 1);
        for (size_t i = 0; i < *got; i++)
            ((uint8_t *)buf)[i] = (uint8_t)(rnd(4) == 0 ? rnd(256) : i == 1 ? '/' : 'a');
        return rnd(4) == 0 ? NxbFs_NotFound : maybe_fail();
    }
    check_path(path);
    memset(buf, 1, len); // Sanitizers notice if it does not fit.
    *got = len;
    g_reads++;
    return maybe_fail();
}

static NxbFsResult fs_dir_open(void *ctx, const char *path)
{
    (void)ctx;
    if (strcmp(path, NXB_TRASH_DIR) != 0)
        check_path(path);
    assert(!g_dir_open);
    NxbFsResult r = maybe_fail();
    g_dir_open = r == NxbFs_Ok;
    g_dir_left = 200 + (int)rnd(3); // Folders may change while being listed.
    return r;
}

static NxbFsResult fs_dir_next(void *ctx, char name[NXB_NAME_MAX + 1], bool *is_dir)
{
    (void)ctx;
    assert(g_dir_open);
    if (g_dir_left-- <= 0)
        return NxbFs_NotFound;
    // Includes names of any length, bad UTF-8, and the internal directory.
    size_t n = rnd(4) == 0 ? NXB_NAME_MAX : 1 + rnd(NXB_NAME_MAX);
    memset(name, 'a', n);
    name[n] = '\0';
    if (rnd(8) == 0)
        name[rnd((uint32_t)n)] = (char)(1 + rnd(255));
    if (rnd(8) == 0)
        strcpy(name, NXB_INTERNAL_NAME);
    if (rnd(4) == 0)
        strcpy(name, "0123456789abcdef");
    *is_dir = rnd(2);
    return rnd(100000) == 0 ? NxbFs_Failed : NxbFs_Ok;
}

static void fs_dir_close(void *ctx)
{
    (void)ctx;
    assert(g_dir_open);
    g_dir_open = false;
}

static bool g_in_place;

static NxbFsResult temp_create(void *ctx, uint64_t len)
{
    (void)ctx;
    if (len > MAX_TEMP)
        return NxbFs_NoSpace;
    NxbFsResult r = maybe_fail();
    g_temp = r == NxbFs_Ok;
    g_temp_len = len;
    return r;
}

static NxbFsResult temp_write(void *ctx, uint64_t offset, const void *data, size_t len)
{
    (void)ctx;
    assert(g_temp && offset <= g_temp_len && len <= g_temp_len - offset);
    memcpy(g_temp_data + offset, data, len);
    return maybe_fail();
}

static NxbFsResult temp_flush(void *ctx)
{
    (void)ctx;
    assert(g_temp);
    return maybe_fail();
}

static NxbFsResult temp_read(void *ctx, uint64_t offset, void *buf, size_t len)
{
    (void)ctx;
    assert(g_temp && offset <= g_temp_len && len <= g_temp_len - offset);
    memcpy(buf, g_temp_data + offset, len);
    return maybe_fail();
}

static NxbFsResult temp_commit(void *ctx, const char *path)
{
    (void)ctx;
    assert(g_temp);
    check_path(path);
    NxbFsResult r = maybe_fail();
    if (r == NxbFs_Ok) {
        g_temp = false;
        g_in_place = true;
        g_commits++;
    }
    return r;
}

static void temp_discard(void *ctx)
{
    (void)ctx;
    g_temp = false;
}

static NxbFsResult create_dir(void *ctx, const char *path)
{
    (void)ctx;
    if (!is_own(path))
        check_path(path);
    return rnd(4) == 0 ? NxbFs_AlreadyExists : maybe_fail();
}

static NxbFsResult fs_rename(void *ctx, const char *from, const char *to)
{
    (void)ctx;
    // Things go into the trash or out of it, but not around in it, except for
    // what is about to be deleted.
    if (is_own(from) && is_own(to)) {
        size_t n = strlen(from) - 5;
        assert(strlen(to) == n + 5 && memcmp(from, to, n) == 0);
        assert(strcmp(from + n, "/item") == 0 && strcmp(to + n, "/gone") == 0);
        return maybe_fail();
    }
    if (!is_own(to))
        assert(!nxb_path_is_system(to, strlen(to)));
    if (!is_own(from))
        assert(!nxb_path_is_system(from, strlen(from)) && !nxb_path_is_startup(from, strlen(from)));
    if (!is_own(from))
        check_path(from);
    if (!is_own(to))
        check_path(to);
    g_moves++;
    NxbFsResult r = maybe_fail();
    // Out of the way, or into the place.
    g_in_place = r == NxbFs_Ok && !is_own(from) && !is_own(to);
    return r;
}

static NxbFsResult save(void *ctx, const char *path, const void *data, size_t len)
{
    (void)ctx;
    assert(is_own(path) && len <= sizeof(g_saved));
    memcpy(g_saved, data, len);
    g_saved_len = len;
    return maybe_fail();
}

static NxbFsResult fs_remove(void *ctx, const char *path)
{
    (void)ctx;
    // Only the server's own files are ever deleted, and a file that was replaced
    // after the new one was moved to its place.
    assert(is_own(path) && strcmp(path, NXB_INTERNAL_DIR) != 0 && strcmp(path, NXB_TRASH_DIR) != 0);
    assert(strstr(path, "/item") == NULL || g_in_place);
    return maybe_fail();
}

static NxbFsResult remove_tree(void *ctx, const char *path)
{
    (void)ctx;
    assert(is_own(path) && strcmp(path + strlen(path) - 5, "/gone") == 0);
    g_purges++;
    return maybe_fail();
}

// Not SHA-256, but enough to accept intact data.
static uint8_t g_sum;

static void hash_begin(void *ctx)
{
    (void)ctx;
    g_sum = 0;
}

static void hash_update(void *ctx, const void *data, size_t len)
{
    (void)ctx;
    for (size_t i = 0; i < len; i++)
        g_sum = (uint8_t)(g_sum + ((const uint8_t *)data)[i]);
}

static void hash_end(void *ctx, uint8_t out[NXB_DIGEST_LEN])
{
    (void)ctx;
    memset(out, g_sum, NXB_DIGEST_LEN);
}

static const NxbPlatform PLATFORM = {
    .stat = fs_stat,
    .volume = fs_volume,
    .read = fs_read,
    .dir_open = fs_dir_open,
    .dir_next = fs_dir_next,
    .dir_close = fs_dir_close,
    .temp_create = temp_create,
    .temp_write = temp_write,
    .temp_flush = temp_flush,
    .temp_read = temp_read,
    .temp_commit = temp_commit,
    .temp_discard = temp_discard,
    .create_dir = create_dir,
    .rename = fs_rename,
    .save = save,
    .remove = fs_remove,
    .remove_tree = remove_tree,
    .hash_begin = hash_begin,
    .hash_update = hash_update,
    .hash_end = hash_end,
};

// Makes up requests as they are asked for, mostly sensible ones.
typedef struct {
    uint8_t data[NXB_HEADER_LEN + NXB_MAX_PAYLOAD];
    size_t len;
    size_t pos;
    int left;
    bool greeted;
    bool answered;
    uint32_t next_first;
    uint64_t id;
    uint64_t stored;
    uint64_t upload_len;
    bool checked;
    size_t appended;
    uint64_t ticket;
    bool ticket_used;
} Peer;

static void put(Peer *p, uint64_t v, size_t n)
{
    for (size_t i = 0; i < n; i++)
        p->data[p->len++] = (uint8_t)(v >> (8 * i));
}

static void put_path(Peer *p)
{
    static const char *const PATHS[] = {
        "/", "/d", "/file", "/d/x", "/new", "/new2", "/newd/x", "/nxbridge", "/NXBRIDGE/incoming.tmp", "/../x", "x", "", "/a//b",
    };
    const char *path = PATHS[rnd(sizeof(PATHS) / sizeof(PATHS[0]))];
    size_t n = strlen(path);
    memcpy(p->data + p->len, path, n);
    p->len += n;
    if (rnd(8) == 0) {
        // The longest path there is.
        p->len -= n;
        for (int i = 0; i < NXB_PATH_MAX; i++)
            p->data[p->len++] = i % (NXB_NAME_MAX_UTF16 + 1) == 0 ? '/' : 'd';
        return;
    }
    if (rnd(20) == 0) {
        n = rnd(2000);
        memset(p->data + p->len, 'b', n);
        p->len += n;
    }
}

// Answers about saves with anything, as if the other side were broken.
static unsigned g_save_answers;

static bool saves_call(void *ctx, const NxbSavesRequest *q, void *data, NxbSavesReply *reply)
{
    (void)ctx;
    assert(q->version == NXB_SAVES_VERSION && memchr(q->path, '\0', sizeof(q->path)) != NULL);
    if (rnd(20) == 0)
        return false;
    uint32_t len = q->op == NxbSavesOp_Read ? q->len : rnd(NXB_SAVES_MAX_DATA + 1);
    memset(data, 3, NXB_SAVES_MAX_DATA);
    reply->result = rnd(3) ? NxbSaves_Ok : rnd(12);
    reply->len = rnd(10) ? len : len + rnd(UINT32_MAX);
    reply->next = rnd(100);
    reply->environment = rnd(4);
    reply->revision = 7;
    return true;
}

static void saves_close(void *ctx)
{
    (void)ctx;
}

static bool needs_ticket(unsigned kind)
{
    return (kind >= 13 && kind <= 15) || kind == 18 || kind == 19;
}

static void make_request(Peer *p)
{
    unsigned kind = p->greeted ? 2 + rnd(26) : 1;
    // Mostly each has a ticket of its own.
    if (needs_ticket(kind) && p->ticket_used && rnd(4))
        kind = 27;
    // Random requests alone would hardly ever complete a file.
    bool goes_on = p->greeted && p->id != 0 && rnd(3) == 0;
    if (goes_on)
        kind = p->stored < p->upload_len ? 9 : p->checked ? 11 : 10;
    p->len = NXB_HEADER_LEN;
    p->pos = 0;
    uint64_t id = rnd(20) == 0 ? rnd(5) : p->id;
    if (needs_ticket(kind))
        put(p, rnd(20) == 0 ? rnd(5) : p->ticket, 8);
    switch (kind) {
    case 1:
        put(p, 0x5242584E, 4);
        put(p, rnd(50) == 0 ? 2 : 1, 2);
        break;
    case 3:
        put_path(p);
        break;
    case 4:
        put(p, rnd(5) == 0 ? 8 : 7, 8);
        put(p, rnd(1000), 8);
        put(p, rnd(10) == 0 ? 0xFFFFFFFF : rnd(100000), 4);
        put_path(p);
        break;
    case 20:
        put(p, rnd(5) == 0 ? 8 : 7, 8);
        put(p, rnd(10) == 0 ? UINT64_MAX - rnd(100) : rnd(1000), 8);
        put(p, rnd(10) == 0 ? 0xFFFFFFFF : rnd(100000), 4);
        put_path(p);
        break;
    case 5:
        put(p, rnd(4) == 0 ? rnd(400) : p->next_first, 4);
        put_path(p);
        break;
    case 7:
        put(p, rnd(20) == 0 ? UINT64_MAX : rnd(3) * 1000, 8);
        put(p, 0, 8);
        put_path(p);
        break;
    case 9: {
        size_t n = rnd(20) == 0 ? rnd(NXB_MAX_DATA + 1) : 1000;
        p->appended = n;
        put(p, id, 8);
        put(p, rnd(20) == 0 ? UINT64_MAX - rnd(2000) : p->stored, 8);
        for (int i = 0; i < NXB_DIGEST_LEN; i++)
            put(p, (uint8_t)n, 1);
        memset(p->data + p->len, 1, n);
        p->len += n;
        break;
    }
    case 10:
        put(p, id, 8);
        if (goes_on) {
            put(p, 0, 8);
            put(p, p->stored, 4);
            break;
        }
        put(p, rnd(10) == 0 ? UINT64_MAX - rnd(100) : rnd(1000), 8);
        put(p, rnd(10) == 0 ? 0xFFFFFFFF : rnd(1500), 4);
        break;
    case 13:
        put_path(p);
        break;
    case 15:
        put(p, rnd(2), 1);
        put(p, rnd(5) == 0 ? 8 : 7, 8);
        put_path(p);
        break;
    case 14: {
        put(p, rnd(rnd(4) ? 8 : 256), 1);
        put(p, rnd(5) == 0 ? 8 : 7, 8);
        put(p, rnd(5) == 0 ? 8 : 7, 8);
        size_t at = p->len;
        put(p, 0, 2);
        put_path(p);
        size_t n = rnd(20) == 0 ? rnd(65536) : p->len - at - 2;
        p->data[at] = (uint8_t)n;
        p->data[at + 1] = (uint8_t)(n >> 8);
        put_path(p);
        break;
    }
    case 16:
        put(p, rnd(3) * 1000, 8);
        put(p, 0, 8);
        put(p, rnd(5) == 0 ? 8 : 7, 8);
        put_path(p);
        break;
    case 17:
        put(p, rnd(3) == 0 ? rnd(400) : 0, 4);
        break;
    case 18:
        put(p, rnd(100), 8);
        put_path(p);
        break;
    case 19:
        put(p, rnd(100), 8);
        break;
    case 22:
        put(p, rnd(10), 4);
        break;
    case 23:
        for (int i = 0; i < 27; i++)
            put(p, rnd(256), 1);
        break;
    case 24:
        put(p, rnd(10), 4);
        put_path(p);
        break;
    case 25:
        put(p, rnd(5) == 0 ? 8 : 7, 8);
        put(p, rnd(1000), 8);
        put(p, rnd(10) == 0 ? 0xFFFFFFFF : rnd(100000), 4);
        put_path(p);
        break;
    case 8:
    case 11:
    case 12:
        put(p, id, 8);
        break;
    default:
        break;
    }
    size_t len = p->len;
    p->len = 0;
    put(p, len - NXB_HEADER_LEN, 4);
    put(p, rnd(1000), 4);
    put(p, kind, 1);
    put(p, 0, 3);
    p->len = len;
    if (rnd(40) == 0)
        p->data[rnd((uint32_t)(len < 100 ? len : 100))] = (uint8_t)rnd(256);
}

static bool peer_recv(void *ctx, void *buf, size_t len)
{
    Peer *p = ctx;
    if (p->answered) {
        p->answered = false;
        if (p->left-- == 0)
            return false;
        make_request(p);
    }
    // A damaged length asks for more than there is.
    if (len > p->len - p->pos)
        return false;
    memcpy(buf, p->data + p->pos, len);
    p->pos += len;
    return true;
}

static uint64_t get(const uint8_t *p, size_t n)
{
    uint64_t v = 0;
    for (size_t i = 0; i < n; i++)
        v |= (uint64_t)p[i] << (8 * i);
    return v;
}

static bool peer_send(void *ctx, const void *buf, size_t len)
{
    Peer *p = ctx;
    const uint8_t *f = buf;
    assert(len >= NXB_HEADER_LEN + 2 && len <= NXB_HEADER_LEN + NXB_MAX_PAYLOAD);
    assert(get(f, 4) == len - NXB_HEADER_LEN);
    assert(f[9] == 1);
    assert(memcmp(f + 4, p->data + 4, 5) == 0); // Same id and kind.
    p->answered = true;
    p->greeted = true;
    if (needs_ticket(f[8]))
        p->ticket_used = true;
    if (get(f + 12, 2) != 0)
        return true;
    if (f[8] == 27) {
        p->ticket = get(f + 14, 8);
        p->ticket_used = false;
        g_tickets++;
    } else if (f[8] == 7 || f[8] == 16) {
        p->id = get(f + 14, 8);
        p->stored = 0;
        p->upload_len = get(p->data + NXB_HEADER_LEN, 8);
        p->checked = false;
    } else if (f[8] == 9) {
        p->stored += p->appended;
    } else if (f[8] == 10) {
        p->checked = true;
    } else if (f[8] == 11) {
        p->id = 0;
    } else if (f[8] == 8) {
        p->stored = get(f + 14, 8);
    } else if (f[8] == 5) {
        // Entries must fill the reply exactly.
        uint32_t entries = 0;
        size_t at = 18;
        while (at < len) {
            assert(at + 27 <= len);
            at += 27 + (size_t)get(f + at + 25, 2);
            entries++;
        }
        assert(at == len);
        p->next_first = entries;
        g_pages++;
    } else if (f[8] > 20 && f[8] < 27) {
        g_save_answers++;
    } else if (f[8] == 17) {
        size_t at = 26;
        while (at < len) {
            assert(at + 28 <= len);
            at += 28 + (size_t)get(f + at + 26, 2);
            g_trash_entries++;
        }
        assert(at == len);
    }
    return rnd(200) != 0;
}

int main(void)
{
    static NxbServer server;
    static Peer peer;
    const NxbStream stream = {&peer, peer_recv, peer_send};

    static const NxbSavesPort SAVES = {.call = saves_call, .close = saves_close, .emummc_id_known = true};
    nxb_server_init(&server, &PLATFORM, 0);
    for (int i = 0; i < ROUNDS; i++) {
        peer.len = peer.pos = 0;
        peer.left = 1 + (int)rnd(60);
        peer.greeted = false;
        peer.answered = true;
        server.saves = rnd(5) ? &SAVES : NULL;
        nxb_server_run(&server, &stream);
        assert(!g_dir_open);
    }
    // Otherwise the requests were too damaged to test much.
    assert(g_commits > 50 && g_reads > 100 && g_pages > 100 && g_moves > 100 && g_purges > 100 && g_trash_entries > 1000 && g_save_answers > 1000 && g_tickets > 100);
    printf("server: ok (%u stored, %u reads, %u pages)\n", g_commits, g_reads, g_pages);
    return 0;
}
