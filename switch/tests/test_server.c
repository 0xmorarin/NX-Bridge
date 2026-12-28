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
static unsigned g_commits, g_reads, g_pages;

static void check_path(const char *path)
{
    assert(nxb_path_check(path, strlen(path)) == NxbPath_Ok);
    assert(!nxb_path_is_internal(path, strlen(path)));
}

static NxbFsResult maybe_fail(void)
{
    return rnd(50) == 0 ? (NxbFsResult)(1 + rnd(NxbFs_Failed)) : NxbFs_Ok;
}

static NxbFsResult fs_stat(void *ctx, const char *path, NxbFileInfo *out)
{
    (void)ctx;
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

static NxbFsResult fs_read(void *ctx, const char *path, uint64_t offset, void *buf, size_t len, size_t *got)
{
    (void)ctx;
    (void)offset;
    check_path(path);
    assert(len <= NXB_MAX_DATA);
    memset(buf, 1, len); // Sanitizers notice if it does not fit.
    *got = len;
    g_reads++;
    return maybe_fail();
}

static NxbFsResult fs_dir_open(void *ctx, const char *path)
{
    (void)ctx;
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
    *is_dir = rnd(2);
    return rnd(100000) == 0 ? NxbFs_Failed : NxbFs_Ok;
}

static void fs_dir_close(void *ctx)
{
    (void)ctx;
    assert(g_dir_open);
    g_dir_open = false;
}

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
        g_commits++;
    }
    return r;
}

static void temp_discard(void *ctx)
{
    (void)ctx;
    g_temp = false;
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
    NULL,        fs_stat,     fs_volume,    fs_read,    fs_dir_open, fs_dir_next, fs_dir_close, temp_create,
    temp_write,  temp_flush,  temp_read,    temp_commit, temp_discard, hash_begin, hash_update,  hash_end,
};

// Makes up requests as they are asked for, mostly sensible ones.
typedef struct {
    uint8_t data[NXB_HEADER_LEN + NXB_MAX_PAYLOAD];
    size_t len;
    size_t pos;
    int left;
    bool greeted;
    uint32_t next_first;
    uint64_t id;
    uint64_t stored;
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
    if (rnd(20) == 0) {
        n = rnd(2000);
        memset(p->data + p->len, 'b', n);
        p->len += n;
    }
}

static void make_request(Peer *p)
{
    unsigned kind = p->greeted ? 2 + rnd(11) : 1;
    p->len = NXB_HEADER_LEN;
    p->pos = 0;
    uint64_t id = rnd(20) == 0 ? rnd(5) : p->id;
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
        put(p, rnd(10) == 0 ? UINT64_MAX - rnd(100) : rnd(1000), 8);
        put(p, rnd(10) == 0 ? 0xFFFFFFFF : rnd(1500), 4);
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
    if (p->pos == p->len) {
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
    p->pos = p->len;
    p->greeted = true;
    if (get(f + 12, 2) != 0)
        return true;
    if (f[8] == 7) {
        p->id = get(f + 14, 8);
        p->stored = 0;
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
    }
    return rnd(200) != 0;
}

int main(void)
{
    static NxbServer server;
    static Peer peer;
    const NxbStream stream = {&peer, peer_recv, peer_send};

    nxb_server_init(&server, &PLATFORM, 0);
    for (int i = 0; i < ROUNDS; i++) {
        peer.len = peer.pos = 0;
        peer.left = 1 + (int)rnd(60);
        peer.greeted = false;
        nxb_server_run(&server, &stream);
        assert(!g_dir_open);
    }
    // Otherwise the requests were too damaged to test much.
    assert(g_commits > 50 && g_reads > 100 && g_pages > 100);
    printf("server: ok (%u stored, %u reads, %u pages)\n", g_commits, g_reads, g_pages);
    return 0;
}
