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
    Kind_CreateDir = 13,
    Kind_Move = 14,
    Kind_Trash = 15,
    Kind_Replace = 16,
    Kind_TrashList = 17,
    Kind_Restore = 18,
    Kind_Purge = 19,
    Kind_Digest = 20,
    Kind_SaveInfo = 21,
    Kind_SaveList = 22,
    Kind_SaveOpen = 23,
    Kind_SaveDir = 24,
    Kind_SaveRead = 25,
    Kind_SaveClose = 26,
    Kind_Last = Kind_SaveClose,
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
    // The title of a save is running or suspended.
    Status_Busy = 8,
    // This console does not offer saves.
    Status_NoSaves = 9,
} Status;

#define STATUS_LEN 2
#define MAX_BODY (NXB_MAX_PAYLOAD - STATUS_LEN)
#define ENTRY_FIXED_LEN 27
#define TRASH_ENTRY_FIXED_LEN 28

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

// Like handle_read, but answers with nothing but the checksum of the range, all
// of which must exist.
static bool handle_digest(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint64_t version = get_le(payload(s), 8);
    uint64_t offset = get_le(payload(s) + 8, 8);
    uint64_t len = get_le(payload(s) + 16, 4);
    NxbFileInfo info = {0};

    if (!take_visible_path(s, 20))
        return false;
    if (len > NXB_MAX_CHECK)
        return fail(s, Status_Refused, "too much at once");
    NxbFsResult r = NxbFs_Ok;
    bool complete = true;
    p->hash_begin(p->ctx);
    while (r == NxbFs_Ok && complete && len > 0) {
        size_t n = len < NXB_MAX_DATA ? (size_t)len : NXB_MAX_DATA;
        size_t got = 0;
        r = p->read(p->ctx, s->path, offset, body(s), n, &got);
        complete = got == n;
        if (r == NxbFs_Ok && complete)
            p->hash_update(p->ctx, body(s), n);
        offset += n;
        len -= n;
    }
    p->hash_end(p->ctx, body(s));
    // Asking afterwards shows that the content is not newer than expected.
    if (r == NxbFs_Ok)
        r = p->stat(p->ctx, s->path, &info);
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    if (!complete || info.version != version)
        return fail(s, Status_Changed, "");
    return ok(s, NXB_DIGEST_LEN);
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

#define RECORD_PATH (NXB_DIGEST_LEN + 8 + 1)
_Static_assert(sizeof(((NxbServer *)0)->record) == RECORD_PATH + sizeof(((NxbServer *)0)->path), "room for a path");

// The path of something in the trash.
typedef struct {
    char text[sizeof(NXB_TRASH_DIR "/0123456789abcdef/item")];
} TrashPath;

static TrashPath trash_path(uint64_t id, const char *name)
{
    TrashPath p;
    size_t n = sizeof(NXB_TRASH_DIR) - 1;

    memcpy(p.text, NXB_TRASH_DIR "/", n + 1);
    n++;
    for (int shift = 60; shift >= 0; shift -= 4)
        p.text[n++] = "0123456789abcdef"[(id >> shift) & 15];
    // name is "", "/item", "/info" or "/gone".
    memcpy(p.text + n, name, strlen(name) + 1);
    return p;
}

static uint64_t take_id(NxbServer *s)
{
    if (s->next_id == 0)
        s->next_id++;
    return s->next_id++;
}

// Removes an entry whose item is not there.
static void trash_forget(NxbServer *s, uint64_t id)
{
    const NxbPlatform *p = s->platform;
    p->remove(p->ctx, trash_path(id, "/info").text);
    p->remove(p->ctx, trash_path(id, "").text);
}

// Reads what trash_prepare stored about an entry. On success, reason is 'D' or
// 'R' and the path is at s->record + RECORD_PATH. If the record is damaged, or
// is that of another entry, reason is 0 and the path empty.
static NxbFsResult trash_load(NxbServer *s, uint64_t id, char *reason, size_t *path_len)
{
    const NxbPlatform *p = s->platform;
    uint8_t digest[NXB_DIGEST_LEN];
    size_t got = 0;

    *reason = 0;
    *path_len = 0;
    s->record[RECORD_PATH] = '\0';
    NxbFsResult r = p->read(p->ctx, trash_path(id, "/info").text, 0, s->record, sizeof(s->record) - 1, &got);
    if (r != NxbFs_Ok)
        return r == NxbFs_NotFound ? NxbFs_Ok : r;
    s->record[got] = '\0';
    if (got <= RECORD_PATH)
        return NxbFs_Ok;
    hash(s, s->record + NXB_DIGEST_LEN, got - NXB_DIGEST_LEN, digest);
    char why = (char)s->record[RECORD_PATH - 1];
    if (memcmp(digest, s->record, NXB_DIGEST_LEN) != 0 || get_le(s->record + NXB_DIGEST_LEN, 8) != id ||
        (why != 'D' && why != 'R') ||
        nxb_path_check((const char *)s->record + RECORD_PATH, got - RECORD_PATH) != NxbPath_Ok ||
        nxb_path_is_root((const char *)s->record + RECORD_PATH, got - RECORD_PATH)) {
        s->record[RECORD_PATH] = '\0';
        return NxbFs_Ok;
    }
    *reason = why;
    *path_len = got - RECORD_PATH;
    return NxbFs_Ok;
}

// Creates an entry for what is at path, without moving it yet. If power is lost
// before that, only the few bytes of the entry are left over.
static NxbFsResult trash_prepare(NxbServer *s, const char *path, char reason, uint64_t *id)
{
    const NxbPlatform *p = s->platform;
    size_t n = strlen(path);

    NxbFsResult r = p->create_dir(p->ctx, NXB_INTERNAL_DIR);
    if (r == NxbFs_Ok || r == NxbFs_AlreadyExists)
        r = p->create_dir(p->ctx, NXB_TRASH_DIR);
    if (r != NxbFs_Ok && r != NxbFs_AlreadyExists)
        return r;
    for (int tries = 0;; tries++) {
        *id = take_id(s);
        r = p->create_dir(p->ctx, trash_path(*id, "").text);
        if (r == NxbFs_Ok)
            break;
        if (r != NxbFs_AlreadyExists || tries == 8)
            return r == NxbFs_AlreadyExists ? NxbFs_Failed : r;
    }
    put_le(s->record + NXB_DIGEST_LEN, *id, 8);
    s->record[RECORD_PATH - 1] = (uint8_t)reason;
    memcpy(s->record + RECORD_PATH, path, n);
    hash(s, s->record + NXB_DIGEST_LEN, RECORD_PATH - NXB_DIGEST_LEN + n, s->record);
    r = p->save(p->ctx, trash_path(*id, "/info").text, s->record, RECORD_PATH + n);
    if (r != NxbFs_Ok)
        trash_forget(s, *id);
    return r;
}

// Finishes or undoes a replacement that was interrupted: if there is no file at
// the path, the old version goes back there. If any of the records cannot be
// trusted, the old version stays in the trash, from where it can be restored to
// a path of the user's choice. Does nothing without a replacement.
static void recover(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint8_t raw[NXB_DIGEST_LEN + 8];
    uint8_t digest[NXB_DIGEST_LEN];
    size_t got = 0;

    if (!s->replacing)
        return;
    NxbFsResult r = p->read(p->ctx, NXB_REPLACING_PATH, 0, raw, sizeof(raw), &got);
    if (r == NxbFs_NotFound) {
        s->replacing = false;
        return;
    }
    // Tried again later, as the old version must not be forgotten.
    if (r != NxbFs_Ok)
        return;
    hash(s, raw + NXB_DIGEST_LEN, 8, digest);
    // Not so if power was lost while it was written. Then nothing was moved yet.
    if (got == sizeof(raw) && memcmp(digest, raw, NXB_DIGEST_LEN) == 0) {
        uint64_t id = get_le(raw + NXB_DIGEST_LEN, 8);
        TrashPath item = trash_path(id, "/item");
        NxbFileInfo info = {0};
        const char *path = (const char *)s->record + RECORD_PATH;
        size_t len;
        char reason;

        r = p->stat(p->ctx, item.text, &info);
        if (r == NxbFs_NotFound) {
            trash_forget(s, id);
        } else if (r != NxbFs_Ok || trash_load(s, id, &reason, &len) != NxbFs_Ok) {
            return;
        } else if (reason == 'R' && !info.is_dir && !is_internal(path) &&
                   !nxb_path_is_system(path, len)) {
            r = p->rename(p->ctx, item.text, path);
            if (r == NxbFs_Ok)
                trash_forget(s, id);
            else if (r != NxbFs_AlreadyExists)
                return;
        }
    }
    s->replacing = p->remove(p->ctx, NXB_REPLACING_PATH) != NxbFs_Ok;
}

// Takes a path from the request that may be changed.
static bool take_changeable_path(NxbServer *s, size_t at)
{
    if (s->platform->temp_create == NULL)
        return fail(s, Status_Refused, "changing files is turned off on the console");
    // It would take a path that becomes free now for one to fill again.
    recover(s);
    if (s->replacing)
        return fail_fs(s, NxbFs_Failed);
    if (!take_path(s, at))
        return false;
    if (nxb_path_is_root(s->path, strlen(s->path)) || is_internal(s->path))
        return fail(s, Status_Refused, "the console does not allow changes here");
    if (nxb_path_is_system(s->path, strlen(s->path)))
        return fail(s, Status_Refused, "the console needs this");
    dir_end(s); // Not every storage can change while a folder is being read.
    return true;
}

// Like take_changeable_path, for something that would be gone from there.
static bool take_removable_path(NxbServer *s, size_t at)
{
    if (!take_changeable_path(s, at))
        return false;
    if (nxb_path_is_startup(s->path, strlen(s->path)))
        return fail(s, Status_Refused, "the console needs this folder");
    return true;
}

static bool handle_create_dir(NxbServer *s)
{
    if (!take_changeable_path(s, 0))
        return false;
    NxbFsResult r = s->platform->create_dir(s->platform->ctx, s->path);
    return r == NxbFs_Ok ? ok(s, 0) : fail_fs(s, r);
}

// Length of the first path, first path, second path.
static bool handle_move(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    size_t from_len = (size_t)get_le(payload(s), 2);

    if (from_len > s->len - 2)
        return fail(s, Status_Refused, "the console does not accept this path");
    if (!take_changeable_path(s, 2 + from_len))
        return false;
    memcpy(s->child, s->path, sizeof(s->child));
    s->len = 2 + from_len;
    if (!take_removable_path(s, 2))
        return false;
    // Where the case of a name does not matter, the storage has to notice.
    if (strncmp(s->child, s->path, from_len) == 0 && s->child[from_len] == '/')
        return fail(s, Status_Refused, "a folder cannot be moved into itself");
    NxbFsResult r = p->rename(p->ctx, s->path, s->child);
    return r == NxbFs_Ok ? ok(s, 0) : fail_fs(s, r);
}

static bool handle_trash(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    NxbFileInfo info = {0};
    uint64_t id = 0;

    if (!take_removable_path(s, 0))
        return false;
    NxbFsResult r = p->stat(p->ctx, s->path, &info);
    if (r == NxbFs_Ok)
        r = trash_prepare(s, s->path, 'D', &id);
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    r = p->rename(p->ctx, s->path, trash_path(id, "/item").text);
    if (r != NxbFs_Ok) {
        trash_forget(s, id);
        return fail_fs(s, r);
    }
    put_le(body(s), id, 8);
    return ok(s, 8);
}

static bool parse_trash_id(const char *name, uint64_t *id)
{
    *id = 0;
    for (size_t i = 0; i < 16; i++) {
        char c = name[i];
        if (c >= '0' && c <= '9')
            *id = *id << 4 | (uint64_t)(c - '0');
        else if (c >= 'a' && c <= 'f')
            *id = *id << 4 | (uint64_t)(c - 'a' + 10);
        else
            return false;
    }
    return name[16] == '\0';
}

#define TRASH_IS_DIR 1
// Deleting it for good has begun, but was interrupted.
#define TRASH_IS_PARTIAL 2

// Adds an entry to the reply: id, reason, flags, length, time of removal, length
// of the path where it was, that path. The reason is 0 and the path empty if
// they are not known any more. Returns the length used, or 0 if there is no
// item.
static size_t put_trash_entry(NxbServer *s, uint64_t id, uint8_t *out)
{
    const NxbPlatform *p = s->platform;
    NxbFileInfo item = {0}, info = {0};
    size_t len;
    char reason;
    unsigned flags = 0;

    if (p->stat(p->ctx, trash_path(id, "/item").text, &item) != NxbFs_Ok) {
        if (p->stat(p->ctx, trash_path(id, "/gone").text, &item) != NxbFs_Ok)
            return 0;
        flags = TRASH_IS_PARTIAL;
    }
    if (item.is_dir)
        flags |= TRASH_IS_DIR;
    if (p->stat(p->ctx, trash_path(id, "/info").text, &info) != NxbFs_Ok)
        info.modified = 0;
    if (trash_load(s, id, &reason, &len) != NxbFs_Ok) {
        reason = 0;
        len = 0;
    }
    put_le(out, id, 8);
    out[8] = (uint8_t)reason;
    out[9] = (uint8_t)flags;
    put_le(out + 10, item.is_dir ? 0 : item.len, 8);
    put_le(out + 18, info.modified, 8);
    put_le(out + 26, len, 2);
    memcpy(out + TRASH_ENTRY_FIXED_LEN, s->record + RECORD_PATH, len);
    return TRASH_ENTRY_FIXED_LEN + len;
}

// Takes where to start, 0 at first. The reply begins with where to go on, or 0
// at the end.
static bool handle_trash_list(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint32_t first = (uint32_t)get_le(payload(s), 4);
    uint32_t pos = 0;
    size_t used = 4;
    uint64_t id;
    bool is_dir;

    dir_end(s);
    NxbFsResult r = p->dir_open(p->ctx, NXB_TRASH_DIR);
    if (r == NxbFs_NotFound) {
        put_le(body(s), 0, 4);
        return ok(s, used);
    }
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    while (used + TRASH_ENTRY_FIXED_LEN + NXB_PATH_MAX <= MAX_BODY) {
        r = p->dir_next(p->ctx, s->name, &is_dir);
        if (r != NxbFs_Ok)
            break;
        if (pos++ >= first && parse_trash_id(s->name, &id))
            used += put_trash_entry(s, id, body(s) + used);
    }
    p->dir_close(p->ctx);
    if (r != NxbFs_Ok && r != NxbFs_NotFound)
        return fail_fs(s, r);
    put_le(body(s), r == NxbFs_Ok ? pos : 0, 4);
    return ok(s, used);
}

// Takes an id and the path to put the item at.
static bool handle_restore(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint64_t id = get_le(payload(s), 8);

    if (!take_changeable_path(s, 8))
        return false;
    NxbFileInfo info;
    NxbFsResult r = p->rename(p->ctx, trash_path(id, "/item").text, s->path);
    if (r == NxbFs_NotFound && p->stat(p->ctx, trash_path(id, "/gone").text, &info) == NxbFs_Ok)
        return fail(s, Status_Refused, "it has been deleted in part already");
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    trash_forget(s, id);
    return ok(s, 0);
}

// Takes an id. This is the only request that destroys anything. The item gets
// another name first, so that what is left of it after an interruption is not
// taken for something complete. Doing it again deletes the rest.
static bool handle_purge(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint64_t id = get_le(payload(s), 8);

    if (p->temp_create == NULL)
        return fail(s, Status_Refused, "changing files is turned off on the console");
    // It may need the item.
    recover(s);
    if (s->replacing)
        return fail_fs(s, NxbFs_Failed);
    dir_end(s);
    TrashPath gone = trash_path(id, "/gone");
    // First what an interrupted attempt has left, as its name is needed again.
    NxbFsResult rest = p->remove_tree(p->ctx, gone.text);
    if (rest != NxbFs_Ok && rest != NxbFs_NotFound)
        return fail_fs(s, rest);
    NxbFsResult r = p->rename(p->ctx, trash_path(id, "/item").text, gone.text);
    if (r == NxbFs_Ok)
        r = p->remove_tree(p->ctx, gone.text);
    else if (r == NxbFs_NotFound)
        r = rest;
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    trash_forget(s, id);
    return ok(s, 0);
}

static void upload_drop(NxbServer *s)
{
    if (s->platform->temp_create != NULL)
        s->platform->temp_discard(s->platform->ctx);
    s->upload_id = 0;
}

// Length, time of modification, and, if a file is to be replaced, its version.
static bool begin(NxbServer *s, bool replaces)
{
    const NxbPlatform *p = s->platform;
    uint64_t len = get_le(payload(s), 8);
    NxbFileInfo info = {0};

    uint64_t old_version = replaces ? get_le(payload(s) + 16, 8) : 0;
    // The time of modification cannot be set on the console.
    if (!take_changeable_path(s, replaces ? 24 : 16))
        return false;
    size_t path_len = strlen(s->path);

    NxbFsResult r = p->stat(p->ctx, s->path, &info);
    if (replaces) {
        if (r != NxbFs_Ok)
            return fail_fs(s, r);
        if (info.is_dir)
            return fail(s, Status_Refused, "this is a folder");
        if (info.version != old_version)
            return fail(s, Status_Changed, "");
    } else if (r != NxbFs_NotFound) {
        return fail_fs(s, r == NxbFs_Ok ? NxbFs_AlreadyExists : r);
    }
    size_t parent_len = (size_t)(strrchr(s->path, '/') - s->path);
    if (!replaces && parent_len > 0) {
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
    s->upload_id = take_id(s);
    s->upload_replaces = replaces;
    s->upload_old_version = old_version;
    s->upload_len = len;
    s->upload_stored = 0;
    s->upload_dirty = false;
    memcpy(s->upload_path, s->path, path_len + 1);
    put_le(body(s), s->upload_id, 8);
    return ok(s, 8);
}

static bool handle_begin(NxbServer *s)
{
    return begin(s, false);
}

static bool handle_replace(NxbServer *s)
{
    return begin(s, true);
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

// Moves the old version to the trash and the received file to its place. At any
// moment, at least one of them is at the path or found by recover.
static NxbFsResult swap(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint8_t raw[NXB_DIGEST_LEN + 8];
    uint64_t id = 0;

    NxbFsResult r = trash_prepare(s, s->upload_path, 'R', &id);
    if (r != NxbFs_Ok)
        return r;
    put_le(raw + NXB_DIGEST_LEN, id, 8);
    hash(s, raw + NXB_DIGEST_LEN, 8, raw);
    s->replacing = true;
    r = p->save(p->ctx, NXB_REPLACING_PATH, raw, sizeof(raw));
    if (r == NxbFs_Ok)
        r = p->rename(p->ctx, s->upload_path, trash_path(id, "/item").text);
    else
        trash_forget(s, id);
    if (r == NxbFs_Ok)
        r = p->temp_commit(p->ctx, s->upload_path);
    recover(s);
    return r;
}

static bool handle_commit(NxbServer *s)
{
    const NxbPlatform *p = s->platform;

    // Committing twice is fine: the first reply may have been lost.
    if (s->committed_id != 0 && get_le(payload(s), 8) == s->committed_id)
        return ok(s, 0);
    if (!find_upload(s))
        return false;
    if (s->upload_stored != s->upload_len)
        return fail(s, Status_Refused, "the file is not complete");
    dir_end(s);
    // An unfinished replacement needs its record, of which there is only one.
    recover(s);
    if (s->replacing)
        return fail_fs(s, NxbFs_Failed);
    NxbFsResult r = upload_flush(s);
    if (r == NxbFs_Ok && s->upload_replaces) {
        NxbFileInfo info = {0};
        r = p->stat(p->ctx, s->upload_path, &info);
        if (r == NxbFs_Ok && (info.is_dir || info.version != s->upload_old_version))
            return fail(s, Status_Changed, "");
        if (r == NxbFs_Ok)
            r = swap(s);
    } else if (r == NxbFs_Ok) {
        r = p->temp_commit(p->ctx, s->upload_path);
    }
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    s->committed_id = s->upload_id;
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

// The saves are apart from the SD card: other requests, other functions, and
// none that changes anything.

_Static_assert(NXB_SAVES_MAX_DATA + NXB_DIGEST_LEN <= MAX_BODY, "room for all that is answered");

// Sends s->saves_request, whose data goes to data. Sets the reply and returns
// false if it fails.
static bool ask_saves(NxbServer *s, uint32_t op, uint8_t *data, NxbSavesReply *out)
{
    memset(out, 0, sizeof(*out));
    s->saves_request.version = NXB_SAVES_VERSION;
    s->saves_request.op = op;
    if (s->saves == NULL || !s->saves->call(s->saves->ctx, &s->saves_request, data, out))
        return fail(s, Status_NoSaves, "");
    switch (out->result) {
    case NxbSaves_Ok:
        if (out->len > NXB_SAVES_MAX_DATA)
            return fail_fs(s, NxbFs_Failed);
        return true;
    case NxbSaves_NotFound:
        return fail(s, Status_NotFound, "");
    case NxbSaves_Busy:
        return fail(s, Status_Busy, "");
    case NxbSaves_Closed:
        return fail(s, Status_Changed, "");
    case NxbSaves_Unknown:
        return fail(s, Status_Refused, "the console could not tell whether the title is running, or which system it runs");
    case NxbSaves_Refused:
        return fail(s, Status_Refused, "the console does not accept this request");
    default:
        return fail(s, Status_Failed, "the console could not read the save");
    }
}

// Takes the rest of the request, from at, as a path in the save. Its form is
// checked by the one who reads saves.
static bool take_save_path(NxbServer *s, size_t at)
{
    size_t n = s->len - at;
    char *path = s->saves_request.path;

    if (n > NXB_PATH_MAX || memchr(payload(s) + at, '\0', n) != NULL)
        return fail(s, Status_Refused, "the console does not accept this path");
    memcpy(path, payload(s) + at, n);
    path[n] = '\0';
    return true;
}

static bool handle_save_info(NxbServer *s)
{
    NxbSavesReply r;

    memset(&s->saves_request, 0, sizeof(s->saves_request));
    if (!ask_saves(s, NxbSavesOp_Info, body(s), &r))
        return false;
    bool known = r.environment == NxbEnvironment_EmuMmc && s->saves->emummc_id_known;
    body(s)[0] = (uint8_t)r.environment;
    body(s)[1] = known;
    put_le(body(s) + 2, known ? s->saves->emummc_id : 0, 8);
    put_le(body(s) + 10, s->saves->run_id, 8);
    return ok(s, 18);
}

static bool handle_save_list(NxbServer *s)
{
    NxbSavesReply r;

    memset(&s->saves_request, 0, sizeof(s->saves_request));
    s->saves_request.first = (uint32_t)get_le(payload(s), 4);
    if (!ask_saves(s, NxbSavesOp_List, body(s) + 4, &r))
        return false;
    put_le(body(s), r.next, 4);
    return ok(s, 4 + r.len);
}

static bool handle_save_open(NxbServer *s)
{
    const uint8_t *req = payload(s);
    NxbSavesReply r;

    memset(&s->saves_request, 0, sizeof(s->saves_request));
    NxbSaveId *id = &s->saves_request.save;
    id->title = get_le(req, 8);
    memcpy(id->user, req + 8, 16);
    id->kind = req[24];
    id->index = (uint16_t)get_le(req + 25, 2);
    if (!ask_saves(s, NxbSavesOp_Open, body(s), &r))
        return false;
    put_le(body(s), r.revision, 8);
    return ok(s, 8);
}

static bool handle_save_dir(NxbServer *s)
{
    NxbSavesReply r;

    memset(&s->saves_request, 0, sizeof(s->saves_request));
    s->saves_request.first = (uint32_t)get_le(payload(s), 4);
    if (!take_save_path(s, 4) || !ask_saves(s, NxbSavesOp_Dir, body(s) + 4, &r))
        return false;
    put_le(body(s), r.next, 4);
    return ok(s, 4 + r.len);
}

static bool handle_save_read(NxbServer *s)
{
    uint64_t revision = get_le(payload(s), 8);
    uint64_t offset = get_le(payload(s) + 8, 8);
    uint32_t want = (uint32_t)get_le(payload(s) + 16, 4), got = 0;
    uint8_t *data = body(s) + NXB_DIGEST_LEN;
    NxbSavesReply r;

    if (want > NXB_MAX_DATA)
        want = NXB_MAX_DATA;
    memset(&s->saves_request, 0, sizeof(s->saves_request));
    // The path is taken first, as the data goes to the same place.
    if (!take_save_path(s, 20))
        return false;
    for (;;) {
        uint32_t part = want - got < NXB_SAVES_MAX_DATA ? want - got : NXB_SAVES_MAX_DATA;
        s->saves_request.offset = offset + got;
        s->saves_request.len = part;
        if (offset > UINT64_MAX - got)
            return fail(s, Status_Refused, "the console does not accept this request");
        if (!ask_saves(s, NxbSavesOp_Read, data + got, &r))
            return false;
        if (r.len > part)
            return fail_fs(s, NxbFs_Failed);
        if (r.revision != revision)
            return fail(s, Status_Changed, "");
        got += r.len;
        if (got == want || r.len < part)
            break;
    }
    hash(s, data, got, body(s));
    return ok(s, NXB_DIGEST_LEN + got);
}

static bool handle_save_close(NxbServer *s)
{
    NxbSavesReply r;

    memset(&s->saves_request, 0, sizeof(s->saves_request));
    return ask_saves(s, NxbSavesOp_Close, body(s), &r) && ok(s, 0);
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
    [Kind_CreateDir] = {handle_create_dir, 0, NXB_MAX_PAYLOAD},
    [Kind_Move] = {handle_move, 2, NXB_MAX_PAYLOAD},
    [Kind_Trash] = {handle_trash, 0, NXB_MAX_PAYLOAD},
    [Kind_Replace] = {handle_replace, 24, NXB_MAX_PAYLOAD},
    [Kind_TrashList] = {handle_trash_list, 4, 4},
    [Kind_Restore] = {handle_restore, 8, NXB_MAX_PAYLOAD},
    [Kind_Purge] = {handle_purge, 8, 8},
    [Kind_Digest] = {handle_digest, 20, NXB_MAX_PAYLOAD},
    [Kind_SaveInfo] = {handle_save_info, 0, 0},
    [Kind_SaveList] = {handle_save_list, 4, 4},
    [Kind_SaveOpen] = {handle_save_open, 27, 27},
    [Kind_SaveDir] = {handle_save_dir, 4, NXB_MAX_PAYLOAD},
    [Kind_SaveRead] = {handle_save_read, 20, NXB_MAX_PAYLOAD},
    [Kind_SaveClose] = {handle_save_close, 0, 0},
};

// Receives a request. Returns its kind, or 0 if the connection must end.
static unsigned receive(NxbServer *s, const NxbStream *stream)
{
    uint8_t *h = s->frame;

    if (!stream->recv(stream->ctx, h, NXB_HEADER_LEN))
        return 0;
    uint64_t len = get_le(h, 4);
    unsigned kind = h[8];
    if (len > NXB_MAX_PAYLOAD || kind < Kind_Hello || kind > Kind_Last || h[9] != 0 || h[10] != 0 || h[11] != 0)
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
    s->replacing = platform->temp_create != NULL;
    recover(s);
}

void nxb_server_run(NxbServer *s, const NxbStream *stream)
{
    recover(s);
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
    if (s->saves != NULL)
        s->saves->close(s->saves->ctx);
}
