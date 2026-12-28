#include "nxb_server.h"

#include <string.h>

enum {
    Kind_Hello = 1,
    Kind_Ping = 2,
    Kind_Stat = 3,
    Kind_Read = 4,
    Kind_List = 5,
    Kind_Volume = 6,
    Kind_Begin = 7,
    Kind_Stored = 8,
    Kind_Append = 9,
    Kind_Check = 10,
    Kind_Commit = 11,
    Kind_Abort = 12,
};

typedef enum {
    Status_Ok = 0,
    Status_NotFound = 1,
    Status_Changed = 2,
    Status_AlreadyExists = 3,
    Status_NoSpace = 4,
    Status_Corrupt = 5,
    Status_Refused = 6,
    Status_Failed = 7,
} Status;

#define STATUS_LEN 2
#define MAX_BODY (NXB_MAX_PAYLOAD - STATUS_LEN)
#define ENTRY_FIXED_LEN 27

static const uint8_t MAGIC[4] = {'N', 'X', 'B', 'R'};

static uint64_t get_le(const uint8_t *p, size_t n)
{
    uint64_t v = 0;
    for (size_t i = 0; i < n; i++)
        v |= (uint64_t)p[i] << (8 * i);
    return v;
}

static void put_le(uint8_t *p, uint64_t v, size_t n)
{
    for (size_t i = 0; i < n; i++)
        p[i] = (uint8_t)(v >> (8 * i));
}

static uint8_t *payload(NxbServer *s)
{
    return s->frame + NXB_HEADER_LEN;
}

static uint8_t *body(NxbServer *s)
{
    return payload(s) + STATUS_LEN;
}

// Every handler ends with one of these three, which set the reply and return
// whether the request succeeded. The body of a successful reply must be in
// place already.
static bool ok(NxbServer *s, size_t body_len)
{
    put_le(payload(s), Status_Ok, STATUS_LEN);
    s->len = STATUS_LEN + body_len;
    return true;
}

static bool fail(NxbServer *s, Status status, const char *text)
{
    size_t n = strlen(text);
    put_le(payload(s), status, STATUS_LEN);
    memcpy(body(s), text, n);
    s->len = STATUS_LEN + n;
    return false;
}

static bool fail_fs(NxbServer *s, NxbFsResult r)
{
    switch (r) {
    case NxbFs_NotFound:
        return fail(s, Status_NotFound, "");
    case NxbFs_AlreadyExists:
        return fail(s, Status_AlreadyExists, "");
    case NxbFs_NoSpace:
        return fail(s, Status_NoSpace, "");
    case NxbFs_TooLarge:
        return fail(s, Status_Refused, "the file is too large for the console's storage");
    default:
        return fail(s, Status_Failed, "the console could not access its storage");
    }
}

// Takes the rest of the request, from at, as a path into s->path. Sets the
// reply and returns false if it is not acceptable.
static bool take_path(NxbServer *s, size_t at)
{
    const char *path = (const char *)payload(s) + at;
    size_t len = s->len - at;

    if (nxb_path_check(path, len) != NxbPath_Ok)
        return fail(s, Status_Refused, "the console does not accept this path");
    memcpy(s->path, path, len);
    s->path[len] = '\0';
    return true;
}

static bool is_internal(const char *path)
{
    return nxb_path_is_internal(path, strlen(path));
}

// Like take_path, but the internal directory seems not to exist.
static bool take_visible_path(NxbServer *s, size_t at)
{
    if (!take_path(s, at))
        return false;
    if (is_internal(s->path))
        return fail_fs(s, NxbFs_NotFound);
    return true;
}

static void hash(NxbServer *s, const void *data, size_t len, uint8_t *out)
{
    const NxbPlatform *p = s->platform;
    p->hash_begin(p->ctx);
    p->hash_update(p->ctx, data, len);
    p->hash_end(p->ctx, out);
}

static void put_info(uint8_t *out, const NxbFileInfo *info)
{
    put_le(out, info->len, 8);
    put_le(out + 8, info->version, 8);
    put_le(out + 16, info->modified, 8);
}

static bool handle_stat(NxbServer *s)
{
    NxbFileInfo info = {0};

    if (!take_visible_path(s, 0))
        return false;
    NxbFsResult r = s->platform->stat(s->platform->ctx, s->path, &info);
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    if (info.is_dir)
        return fail(s, Status_Refused, "this is a folder");
    put_info(body(s), &info);
    return ok(s, 24);
}

static bool handle_read(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    const uint8_t *req = payload(s);
    uint64_t version = get_le(req, 8);
    uint64_t offset = get_le(req + 8, 8);
    size_t want = (size_t)get_le(req + 16, 4);
    size_t got = 0;
    NxbFileInfo info = {0};

    if (!take_visible_path(s, 20))
        return false;
    if (want > NXB_MAX_DATA)
        want = NXB_MAX_DATA;
    uint8_t *data = body(s) + NXB_DIGEST_LEN;
    NxbFsResult r = p->read(p->ctx, s->path, offset, data, want, &got);
    // Asking afterwards shows that the data is not newer than expected.
    if (r == NxbFs_Ok)
        r = p->stat(p->ctx, s->path, &info);
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    if (got > want)
        return fail_fs(s, NxbFs_Failed);
    if (info.version != version)
        return fail(s, Status_Changed, "");
    hash(s, data, got, body(s));
    return ok(s, NXB_DIGEST_LEN + got);
}

static void dir_end(NxbServer *s)
{
    if (s->dir_open)
        s->platform->dir_close(s->platform->ctx);
    s->dir_open = false;
}

// Finds the next entry that can be shown, and puts its path in s->child and its
// name in s->name. Entries whose path the console would not accept are left
// out, as nothing could be done with them.
static NxbFsResult dir_next(NxbServer *s, bool *is_dir)
{
    size_t base = strlen(s->dir_path);

    if (base == 1) // The root already ends with a slash.
        base = 0;
    for (;;) {
        NxbFsResult r = s->platform->dir_next(s->platform->ctx, s->name, is_dir);
        if (r != NxbFs_Ok)
            return r;
        size_t n = strlen(s->name);
        if (base + 1 + n > NXB_PATH_MAX || memchr(s->name, '/', n) != NULL)
            continue;
        memcpy(s->child, s->dir_path, base);
        s->child[base] = '/';
        memcpy(s->child + base + 1, s->name, n + 1);
        if (nxb_path_check(s->child, base + 1 + n) == NxbPath_Ok && !is_internal(s->child))
            return NxbFs_Ok;
    }
}

static NxbFsResult dir_reopen(NxbServer *s)
{
    dir_end(s);
    s->dir_pos = 0;
    NxbFsResult r = s->platform->dir_open(s->platform->ctx, s->dir_path);
    s->dir_open = r == NxbFs_Ok;
    return r;
}

static NxbFsResult dir_start(NxbServer *s)
{
    uint32_t total = 0;
    bool is_dir;

    memcpy(s->dir_path, s->path, sizeof(s->dir_path));
    NxbFsResult r = dir_reopen(s);
    if (r != NxbFs_Ok)
        return r;
    while ((r = dir_next(s, &is_dir)) == NxbFs_Ok)
        total++;
    if (r != NxbFs_NotFound)
        return r;
    s->dir_total = total;
    return dir_reopen(s);
}

static bool handle_list(NxbServer *s)
{
    uint32_t first = (uint32_t)get_le(payload(s), 4);
    NxbFsResult r = NxbFs_Ok;
    bool is_dir;

    if (!take_visible_path(s, 4))
        return false;
    // Following pages continue where the previous one ended.
    if (!s->dir_open || first == 0 || first != s->dir_pos || strcmp(s->path, s->dir_path) != 0) {
        r = dir_start(s);
        while (r == NxbFs_Ok && s->dir_pos < first && s->dir_pos < s->dir_total) {
            r = dir_next(s, &is_dir);
            s->dir_pos++;
        }
        if (r != NxbFs_Ok) {
            dir_end(s);
            return fail_fs(s, r);
        }
    }

    uint8_t *out = body(s);
    size_t used = 4;
    put_le(out, s->dir_total, 4);
    while (s->dir_pos < s->dir_total && used + ENTRY_FIXED_LEN + NXB_NAME_MAX <= MAX_BODY) {
        NxbFileInfo info = {0};
        r = dir_next(s, &is_dir);
        if (r != NxbFs_Ok) {
            dir_end(s);
            // Entries have disappeared since they were counted.
            return r == NxbFs_NotFound ? fail(s, Status_Changed, "") : fail_fs(s, r);
        }
        // A file that disappears now is noticed when it is read.
        if (!is_dir && s->platform->stat(s->platform->ctx, s->child, &info) != NxbFs_Ok)
            memset(&info, 0, sizeof(info));
        size_t n = strlen(s->name);
        out[used] = is_dir;
        put_info(out + used + 1, &info);
        put_le(out + used + 25, n, 2);
        memcpy(out + used + ENTRY_FIXED_LEN, s->name, n);
        used += ENTRY_FIXED_LEN + n;
        s->dir_pos++;
    }
    if (s->dir_pos >= s->dir_total)
        dir_end(s);
    return ok(s, used);
}

static bool handle_volume(NxbServer *s)
{
    uint64_t total = 0, free = 0;
    NxbFsResult r = s->platform->volume(s->platform->ctx, &total, &free);
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    put_le(body(s), total, 8);
    put_le(body(s) + 8, free, 8);
    return ok(s, 16);
}

static void upload_drop(NxbServer *s)
{
    if (s->platform->temp_create != NULL)
        s->platform->temp_discard(s->platform->ctx);
    s->upload_id = 0;
}

static bool handle_begin(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint64_t len = get_le(payload(s), 8);
    NxbFileInfo info = {0};

    if (p->temp_create == NULL)
        return fail(s, Status_Refused, "storing files is turned off on the console");
    // The time of modification, at 8, cannot be set on the console.
    if (!take_path(s, 16))
        return false;
    size_t path_len = strlen(s->path);
    if (nxb_path_is_root(s->path, path_len) || is_internal(s->path))
        return fail(s, Status_Refused, "the console does not allow storing files here");

    NxbFsResult r = p->stat(p->ctx, s->path, &info);
    if (r != NxbFs_NotFound)
        return fail_fs(s, r == NxbFs_Ok ? NxbFs_AlreadyExists : r);
    size_t parent_len = (size_t)(strrchr(s->path, '/') - s->path);
    if (parent_len > 0) {
        memcpy(s->child, s->path, parent_len);
        s->child[parent_len] = '\0';
        r = p->stat(p->ctx, s->child, &info);
        if (r != NxbFs_Ok)
            return fail_fs(s, r);
        if (!info.is_dir)
            return fail_fs(s, NxbFs_NotFound);
    }

    upload_drop(s);
    r = p->temp_create(p->ctx, len);
    if (r != NxbFs_Ok) {
        upload_drop(s);
        return fail_fs(s, r);
    }
    if (s->next_id == 0)
        s->next_id++;
    s->upload_id = s->next_id++;
    s->upload_len = len;
    s->upload_stored = 0;
    s->upload_dirty = false;
    memcpy(s->upload_path, s->path, path_len + 1);
    put_le(body(s), s->upload_id, 8);
    return ok(s, 8);
}

// All requests about an upload start with its id.
static bool find_upload(NxbServer *s)
{
    if (s->upload_id != 0 && get_le(payload(s), 8) == s->upload_id)
        return true;
    return fail_fs(s, NxbFs_NotFound);
}

static bool handle_stored(NxbServer *s)
{
    if (!find_upload(s))
        return false;
    put_le(body(s), s->upload_stored, 8);
    return ok(s, 8);
}

static bool handle_append(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint64_t offset = get_le(payload(s) + 8, 8);
    const uint8_t *data = payload(s) + 48;
    size_t len = s->len - 48;
    uint8_t digest[NXB_DIGEST_LEN];

    if (!find_upload(s))
        return false;
    if (offset != s->upload_stored || len > s->upload_len - offset)
        return fail(s, Status_Refused, "the data does not belong here");
    hash(s, data, len, digest);
    if (memcmp(digest, payload(s) + 16, NXB_DIGEST_LEN) != 0)
        return fail(s, Status_Corrupt, "");
    s->upload_dirty = true;
    NxbFsResult r = p->temp_write(p->ctx, offset, data, len);
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    s->upload_stored += len;
    return ok(s, 0);
}

static NxbFsResult upload_flush(NxbServer *s)
{
    if (!s->upload_dirty)
        return NxbFs_Ok;
    NxbFsResult r = s->platform->temp_flush(s->platform->ctx);
    s->upload_dirty = r != NxbFs_Ok;
    return r;
}

static bool handle_check(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint64_t offset = get_le(payload(s) + 8, 8);
    uint64_t len = get_le(payload(s) + 16, 4);

    if (!find_upload(s))
        return false;
    if (len > NXB_MAX_CHECK || offset > s->upload_stored || len > s->upload_stored - offset)
        return fail(s, Status_Refused, "this part is not stored");
    NxbFsResult r = upload_flush(s);
    p->hash_begin(p->ctx);
    while (r == NxbFs_Ok && len > 0) {
        size_t n = len < NXB_MAX_DATA ? (size_t)len : NXB_MAX_DATA;
        r = p->temp_read(p->ctx, offset, body(s), n);
        if (r == NxbFs_Ok)
            p->hash_update(p->ctx, body(s), n);
        offset += n;
        len -= n;
    }
    p->hash_end(p->ctx, body(s));
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    return ok(s, NXB_DIGEST_LEN);
}

static bool handle_commit(NxbServer *s)
{
    const NxbPlatform *p = s->platform;

    if (!find_upload(s))
        return false;
    if (s->upload_stored != s->upload_len)
        return fail(s, Status_Refused, "the file is not complete");
    NxbFsResult r = upload_flush(s);
    if (r == NxbFs_Ok)
        r = p->temp_commit(p->ctx, s->upload_path);
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    s->upload_id = 0;
    return ok(s, 0);
}

static bool handle_abort(NxbServer *s)
{
    // Aborting twice is fine: the first reply may have been lost.
    if (s->upload_id != 0 && get_le(payload(s), 8) == s->upload_id)
        upload_drop(s);
    return ok(s, 0);
}

static const struct {
    bool (*handle)(NxbServer *s);
    uint32_t min_len;
    uint32_t max_len;
} HANDLERS[] = {
    [Kind_Ping] = {NULL, 0, 0},
    [Kind_Stat] = {handle_stat, 0, NXB_MAX_PAYLOAD},
    [Kind_Read] = {handle_read, 20, NXB_MAX_PAYLOAD},
    [Kind_List] = {handle_list, 4, NXB_MAX_PAYLOAD},
    [Kind_Volume] = {handle_volume, 0, 0},
    [Kind_Begin] = {handle_begin, 16, NXB_MAX_PAYLOAD},
    [Kind_Stored] = {handle_stored, 8, 8},
    [Kind_Append] = {handle_append, 48, 48 + NXB_MAX_DATA},
    [Kind_Check] = {handle_check, 20, 20},
    [Kind_Commit] = {handle_commit, 8, 8},
    [Kind_Abort] = {handle_abort, 8, 8},
};

// Receives a request. Returns its kind, or 0 if the connection must end.
static unsigned receive(NxbServer *s, const NxbStream *stream)
{
    uint8_t *h = s->frame;

    if (!stream->recv(stream->ctx, h, NXB_HEADER_LEN))
        return 0;
    uint64_t len = get_le(h, 4);
    unsigned kind = h[8];
    if (len > NXB_MAX_PAYLOAD || kind < Kind_Hello || kind > Kind_Abort || h[9] != 0 || h[10] != 0 || h[11] != 0)
        return 0;
    s->len = (size_t)len;
    if (len > 0 && !stream->recv(stream->ctx, payload(s), s->len))
        return 0;
    return kind;
}

// The header still holds the id and kind of the request.
static bool reply(NxbServer *s, const NxbStream *stream)
{
    put_le(s->frame, s->len, 4);
    s->frame[9] = 1;
    return stream->send(stream->ctx, s->frame, NXB_HEADER_LEN + s->len);
}

// Returns whether both sides speak the same version.
static bool greet(NxbServer *s, const NxbStream *stream)
{
    if (receive(s, stream) != Kind_Hello || s->len != 6 || memcmp(payload(s), MAGIC, 4) != 0)
        return false;
    bool same = get_le(payload(s) + 4, 2) == NXB_PROTOCOL_VERSION;
    memcpy(body(s), MAGIC, 4);
    put_le(body(s) + 4, NXB_PROTOCOL_VERSION, 2);
    ok(s, 6);
    return reply(s, stream) && same;
}

void nxb_server_init(NxbServer *s, const NxbPlatform *platform, uint64_t first_id)
{
    memset(s, 0, sizeof(*s));
    s->platform = platform;
    s->next_id = first_id;
    upload_drop(s);
}

void nxb_server_run(NxbServer *s, const NxbStream *stream)
{
    if (greet(s, stream)) {
        for (;;) {
            unsigned kind = receive(s, stream);
            if (kind <= Kind_Hello || s->len < HANDLERS[kind].min_len || s->len > HANDLERS[kind].max_len)
                break;
            if (HANDLERS[kind].handle != NULL)
                HANDLERS[kind].handle(s);
            else
                ok(s, 0);
            if (!reply(s, stream))
                break;
        }
    }
    dir_end(s);
}
