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
    Kind_Ticket = 27,
#ifdef NXB_RESTORE
    Kind_SaveBegin = 28,
    Kind_SaveChange = 29,
    Kind_Last = Kind_SaveChange,
#else
    Kind_Last = Kind_Ticket,
#endif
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
    // The console does not know this ticket, for example after a restart. If the
    // request was sent before, nobody can tell whether it was carried out.
    Status_Unknown = 10,
    // Something in the trash is deleted in part.
    Status_Partial = 11,
    Status_NotEmpty = 12,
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
    uint64_t first = get_le(payload(s) + 8, 8);
    uint64_t offset = first;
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
    // A file is only replaced after all of it was compared.
    if (s->upload_id != 0 && s->upload_replaces && version == s->upload_old_version &&
        strcmp(s->path, s->upload_path) == 0 && first <= s->upload_compared && offset > s->upload_compared)
        s->upload_compared = offset;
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
    s->trash_changes++;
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

    s->trash_changes++;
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

// Finishes or undoes a replacement that was interrupted: if there is nothing at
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
        } else if (reason == 'R' && !is_internal(path) && !nxb_path_is_system(path, len)) {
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

// Whether what the request is about is still there: a folder, or the file with
// this version. Something else that has its path since is not touched.
static bool is_same(NxbServer *s, const char *path, bool is_dir, uint64_t version)
{
    NxbFileInfo info = {0};
    NxbFsResult r = s->platform->stat(s->platform->ctx, path, &info);
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    if (info.is_dir != is_dir || (!is_dir && info.version != version))
        return fail(s, Status_Changed, "");
    return true;
}

// Moves what is at old out of the way, and then something else to its place: the
// received file if from is NULL, or else what is at from. If that is old itself,
// it only gets the new spelling. At any moment, what was at old is either
// there or found by recover, which also puts it back if the second step fails.
//
// A file that was replaced stays in the trash, with the id that is put in kept.
// Only its content tells whether the new one is still what it was, and comparing
// that takes too long for one request. So the other side does, and then deletes
// the old one. The versions are those of the file at old, and of the one at from.
static bool swap(NxbServer *s, const char *old, uint64_t old_version, const char *from, uint64_t version,
                 const char *to, uint64_t *kept)
{
    const NxbPlatform *p = s->platform;
    uint8_t raw[NXB_DIGEST_LEN + 8];
    uint64_t id = 0;
    bool is_changed = false, is_seen = false;

    NxbFsResult r = trash_prepare(s, old, 'R', &id);
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    TrashPath item = trash_path(id, "/item");
    put_le(raw + NXB_DIGEST_LEN, id, 8);
    hash(s, raw + NXB_DIGEST_LEN, 8, raw);
    s->replacing = true;
    r = p->save(p->ctx, NXB_REPLACING_PATH, raw, sizeof(raw));
    if (r == NxbFs_Ok)
        r = p->rename(p->ctx, old, item.text);
    else
        trash_forget(s, id);
    NxbFileInfo info = {0};
    if (r == NxbFs_Ok && from != old) {
        // Nobody can write to it any more. This finds what was written since the
        // request was checked.
        r = p->stat(p->ctx, item.text, &info);
        is_changed = r == NxbFs_Ok && (info.is_dir || info.version != old_version);
    }
    if (r == NxbFs_Ok && !is_changed) {
        r = from == NULL ? p->temp_commit(p->ctx, to) : p->rename(p->ctx, from == old ? item.text : from, to);
        is_seen = r == NxbFs_Ok && from != old && p->stat(p->ctx, to, &info) == NxbFs_Ok && !info.is_dir &&
                  (from == NULL ? info.len == s->upload_len : info.version == version);
    }
    if (is_seen)
        s->replacing = p->remove(p->ctx, NXB_REPLACING_PATH) != NxbFs_Ok;
    else
        recover(s);
    *kept = from == old ? 0 : id;
    if (is_changed)
        return fail(s, Status_Changed, "");
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    // What was uploaded is known well enough to be looked for by the one who sent it.
    // The other status for this would mean that nothing was done.
    return is_seen || from == NULL || from == old ||
           fail(s, Status_Failed, "the file was moved, but then it was not there as it should be");
}

static bool tell_id(NxbServer *s, uint64_t id)
{
    put_le(body(s), id, 8);
    return ok(s, 8);
}

#define MOVE_IS_DIR 1
// A file at the destination, with the second version, is replaced.
#define MOVE_REPLACES 2
// Both paths mean the same to the storage, which would not allow the move.
#define MOVE_RESPELLS 4
#define MOVE_FIXED_LEN 19

// Flags, version of the file, version of the replaced file, length of the first
// path, first path, second path. Answers with the id that a replaced file has in
// the trash, or 0.
static bool handle_move(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    unsigned flags = payload(s)[0];
    uint64_t version = get_le(payload(s) + 1, 8);
    uint64_t old_version = get_le(payload(s) + 9, 8);
    size_t from_len = (size_t)get_le(payload(s) + 17, 2);
    bool is_dir = flags & MOVE_IS_DIR;
    uint64_t kept = 0;

    if (from_len > s->len - MOVE_FIXED_LEN)
        return fail(s, Status_Refused, "the console does not accept this path");
    if (!take_changeable_path(s, MOVE_FIXED_LEN + from_len))
        return false;
    memcpy(s->child, s->path, sizeof(s->child));
    s->len = MOVE_FIXED_LEN + from_len;
    if (!take_removable_path(s, MOVE_FIXED_LEN))
        return false;
    // Where the case of a name does not matter, the storage has to notice.
    if (strncmp(s->child, s->path, from_len) == 0 && s->child[from_len] == '/')
        return fail(s, Status_Refused, "a folder cannot be moved into itself");
    if (!is_same(s, s->path, is_dir, version))
        return false;
    if (flags & MOVE_RESPELLS)
        return swap(s, s->path, version, s->path, version, s->child, &kept) && tell_id(s, kept);
    if (flags & MOVE_REPLACES) {
        if (is_dir)
            return fail(s, Status_Refused, "a folder cannot replace anything");
        if (!is_same(s, s->child, false, old_version))
            return false;
        return swap(s, s->child, old_version, s->path, version, s->child, &kept) && tell_id(s, kept);
    }
    NxbFsResult r = p->rename(p->ctx, s->path, s->child);
    return r == NxbFs_Ok ? tell_id(s, 0) : fail_fs(s, r);
}

// Whether it is a folder, version of the file, path. A folder must be empty: what
// got into it since someone looked is not deleted with it.
static bool handle_trash(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    bool is_dir = payload(s)[0] != 0;
    uint64_t version = get_le(payload(s) + 1, 8);
    uint64_t id = 0;
    NxbFsResult r;

    if (!take_removable_path(s, 9) || !is_same(s, s->path, is_dir, version))
        return false;
    if (is_dir) {
        bool any;
        r = p->dir_open(p->ctx, s->path);
        if (r != NxbFs_Ok)
            return fail_fs(s, r);
        r = p->dir_next(p->ctx, s->name, &any);
        p->dir_close(p->ctx);
        if (r == NxbFs_Ok)
            return fail(s, Status_NotEmpty, "");
        if (r != NxbFs_NotFound)
            return fail_fs(s, r);
    }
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
// The storage failed to tell all about it.
#define TRASH_IS_UNCLEAR 4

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

    NxbFsResult r = p->stat(p->ctx, trash_path(id, "/item").text, &item);
    if (r == NxbFs_NotFound) {
        r = p->stat(p->ctx, trash_path(id, "/gone").text, &item);
        if (r == NxbFs_NotFound)
            return 0;
        flags = TRASH_IS_PARTIAL;
    }
    // It must not seem to be absent only because the storage failed.
    if (r != NxbFs_Ok) {
        flags = TRASH_IS_UNCLEAR;
        memset(&item, 0, sizeof(item));
    }
    if (item.is_dir)
        flags |= TRASH_IS_DIR;
    r = p->stat(p->ctx, trash_path(id, "/info").text, &info);
    if (r != NxbFs_Ok)
        info.modified = 0;
    if (r != NxbFs_Ok && r != NxbFs_NotFound)
        flags |= TRASH_IS_UNCLEAR;
    if (trash_load(s, id, &reason, &len) != NxbFs_Ok) {
        reason = 0;
        len = 0;
        flags |= TRASH_IS_UNCLEAR;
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
// at the end, and a number that differs if the trash changed in between, as
// something could be missing between two parts then.
static bool handle_trash_list(NxbServer *s)
{
    const NxbPlatform *p = s->platform;
    uint32_t first = (uint32_t)get_le(payload(s), 4);
    uint32_t pos = 0;
    size_t used = 12;
    uint64_t id;
    bool is_dir;

    dir_end(s);
    put_le(body(s) + 4, s->trash_changes, 8);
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
        return fail(s, Status_Partial, "");
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    trash_forget(s, id);
    return ok(s, 0);
}

// Takes an id. This is the only request that destroys what was deleted. The item gets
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
        return fail(s, Status_Partial, "");
    NxbFsResult r = p->rename(p->ctx, trash_path(id, "/item").text, gone.text);
    if (r == NxbFs_Ok) {
        s->trash_changes++;
        if (p->remove_tree(p->ctx, gone.text) != NxbFs_Ok)
            return fail(s, Status_Partial, "");
    } else if (r == NxbFs_NotFound)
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
    s->upload_checked = 0;
    s->upload_compared = 0;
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
    uint64_t first = get_le(payload(s) + 8, 8);
    uint64_t offset = first;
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
    if (first <= s->upload_checked && offset > s->upload_checked)
        s->upload_checked = offset;
    return ok(s, NXB_DIGEST_LEN);
}

static bool tell_committed(NxbServer *s)
{
    put_le(body(s), s->committed_old, 8);
    if (!s->committed_known)
        return ok(s, 8);
    put_info(body(s) + 8, &s->committed);
    return ok(s, 32);
}

// Answers with the id that the replaced file has in the trash, or 0, and with what
// is known of the file at its path, unless that could not be told any more.
static bool handle_commit(NxbServer *s)
{
    const NxbPlatform *p = s->platform;

    // Committing twice is fine: the first reply may have been lost.
    if (s->committed_id != 0 && get_le(payload(s), 8) == s->committed_id)
        return tell_committed(s);
    if (!find_upload(s))
        return false;
    if (s->upload_stored != s->upload_len)
        return fail(s, Status_Refused, "the file is not complete");
    if (s->upload_checked != s->upload_len)
        return fail(s, Status_Refused, "the file has not been checked");
    dir_end(s);
    // An unfinished replacement needs its record, of which there is only one.
    recover(s);
    if (s->replacing)
        return fail_fs(s, NxbFs_Failed);
    uint64_t kept = 0;
    NxbFsResult r = upload_flush(s);
    if (r == NxbFs_Ok && s->upload_replaces) {
        NxbFileInfo info = {0};
        r = p->stat(p->ctx, s->upload_path, &info);
        if (r == NxbFs_Ok && (info.is_dir || info.version != s->upload_old_version))
            return fail(s, Status_Changed, "");
        if (r == NxbFs_Ok && s->upload_compared != info.len)
            return fail(s, Status_Refused, "the old file has not been compared");
        if (r == NxbFs_Ok && !swap(s, s->upload_path, s->upload_old_version, NULL, 0, s->upload_path, &kept))
            return false;
    } else if (r == NxbFs_Ok) {
        r = p->temp_commit(p->ctx, s->upload_path);
    }
    if (r != NxbFs_Ok)
        return fail_fs(s, r);
    s->committed_id = s->upload_id;
    s->committed_old = kept;
    s->upload_id = 0;
    s->committed_known = p->stat(p->ctx, s->upload_path, &s->committed) == NxbFs_Ok &&
                         !s->committed.is_dir && s->committed.len == s->upload_len;
    return tell_committed(s);
}

static bool handle_abort(NxbServer *s)
{
    // Aborting twice is fine: the first reply may have been lost.
    if (s->upload_id != 0 && get_le(payload(s), 8) == s->upload_id)
        upload_drop(s);
    return ok(s, 0);
}

// The saves are apart from the SD card: other requests, other functions, and
// none that changes anything unless built with NXB_RESTORE.

_Static_assert(NXB_SAVES_MAX_DATA + NXB_DIGEST_LEN <= MAX_BODY, "room for all that is answered");

#ifdef NXB_RESTORE
static void drop_changes(NxbServer *s)
{
    if (s->is_changing)
        s->restore->close(s->restore->ctx);
    s->is_changing = false;
}
#endif

static bool call_saves(NxbServer *s, uint8_t *data, NxbSavesReply *out)
{
#ifdef NXB_RESTORE
    uint32_t op = s->saves_request.op;
    // What is read while a save is changed has the changes.
    if (s->is_changing && (op == NxbSavesOp_Dir || op == NxbSavesOp_Read))
        return s->restore->call(s->restore->ctx, &s->saves_request, NULL, 0, data, out);
    if (op == NxbSavesOp_Open)
        drop_changes(s);
#endif
    return s->saves != NULL && s->saves->call(s->saves->ctx, &s->saves_request, data, out);
}

static bool check_saves(NxbServer *s, const NxbSavesReply *out);

// Sends s->saves_request, whose data goes to data. Sets the reply and returns
// false if it fails.
static bool ask_saves(NxbServer *s, uint32_t op, uint8_t *data, NxbSavesReply *out)
{
    memset(out, 0, sizeof(*out));
    s->saves_request.version = NXB_SAVES_VERSION;
    s->saves_request.op = op;
    if (!call_saves(s, data, out))
        return fail(s, Status_NoSaves, "");
    return check_saves(s, out);
}

static bool check_saves(NxbServer *s, const NxbSavesReply *out)
{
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
#ifdef NXB_RESTORE
    case NxbRestore_Changed:
        return fail(s, Status_Changed, "");
    case NxbRestore_NoSpace:
        return fail(s, Status_NoSpace, "");
    case NxbRestore_Unproven:
        return fail(s, Status_Refused, "it has not been shown that this console can restore saves safely");
#endif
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

#define SAVE_ID_LEN 27

static void take_save_id(NxbSaveId *id, const uint8_t *req)
{
    id->title = get_le(req, 8);
    memcpy(id->user, req + 8, 16);
    id->kind = req[24];
    id->index = (uint16_t)get_le(req + 25, 2);
}

static bool handle_save_open(NxbServer *s)
{
    NxbSavesReply r;

    memset(&s->saves_request, 0, sizeof(s->saves_request));
    take_save_id(&s->saves_request.save, payload(s));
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

#ifdef NXB_RESTORE
    if (s->is_changing) {
        drop_changes(s);
        return ok(s, 0);
    }
#endif
    memset(&s->saves_request, 0, sizeof(s->saves_request));
    return ask_saves(s, NxbSavesOp_Close, body(s), &r) && ok(s, 0);
}

#ifdef NXB_RESTORE
#define CHANGE_FIXED_LEN 11
_Static_assert(CHANGE_FIXED_LEN + NXB_PATH_MAX + NXB_SAVES_MAX_DATA <= NXB_MAX_PAYLOAD, "room for all that is written");

// Payload: revision, save.
static bool handle_save_begin(NxbServer *s)
{
    NxbSavesReply r = {0};
    NxbRestoreRoom room;

    if (s->saves == NULL || s->restore == NULL)
        return fail(s, Status_NoSaves, "");
    memset(&s->saves_request, 0, sizeof(s->saves_request));
    s->saves_request.version = NXB_SAVES_VERSION;
    s->saves_request.op = NxbRestoreOp_Begin;
    s->saves_request.offset = get_le(payload(s), 8);
    take_save_id(&s->saves_request.save, payload(s) + 8);
    // The system lets only one of them use a save at a time.
    drop_changes(s);
    s->saves->close(s->saves->ctx);
    s->is_changing = true;
    bool is_there = s->restore->call(s->restore->ctx, &s->saves_request, NULL, 0, body(s), &r);
    if (is_there && r.result == NxbSaves_Ok && r.len == sizeof(room)) {
        memcpy(&room, body(s), sizeof(room));
        put_le(body(s), room.total, 8);
        put_le(body(s) + 8, room.step, 8);
        put_le(body(s) + 16, room.block, 8);
        return ok(s, 24);
    }
    drop_changes(s);
    if (!is_there)
        return fail(s, Status_NoSaves, "");
    return check_saves(s, &r) && fail_fs(s, NxbFs_Failed);
}

// Payload: what to do (1 to remove, 2 for a folder, 3 for a file, 4 to write, 5 to
// commit), length or offset, length of the path in 2 bytes, path, data.
static bool handle_save_change(NxbServer *s)
{
    const uint8_t *req = payload(s);
    size_t path_len = (size_t)get_le(req + 9, 2), data_len = s->len - CHANGE_FIXED_LEN;
    NxbSavesReply r = {0};

    // Without the changes before it, it must not be carried out.
    if (!s->is_changing)
        return fail(s, Status_Changed, "");
    if (req[0] == 0 || req[0] > NxbRestoreOp_Commit - NxbRestoreOp_Begin || path_len > data_len ||
        path_len > NXB_PATH_MAX || data_len - path_len > NXB_SAVES_MAX_DATA ||
        memchr(req + CHANGE_FIXED_LEN, '\0', path_len) != NULL) {
        drop_changes(s);
        return fail(s, Status_Refused, "the console does not accept this request");
    }
    data_len -= path_len;
    memset(&s->saves_request, 0, sizeof(s->saves_request));
    s->saves_request.version = NXB_SAVES_VERSION;
    s->saves_request.op = NxbRestoreOp_Begin + req[0];
    s->saves_request.offset = get_le(req + 1, 8);
    s->saves_request.len = (uint32_t)data_len;
    memcpy(s->saves_request.path, req + CHANGE_FIXED_LEN, path_len);
    bool is_there = s->restore->call(s->restore->ctx, &s->saves_request, req + CHANGE_FIXED_LEN + path_len, data_len,
                                     NULL, &r);
    // After any failure nothing may be kept.
    if (!is_there || r.result != NxbSaves_Ok || s->saves_request.op == NxbRestoreOp_Commit)
        drop_changes(s);
    if (!is_there)
        return fail(s, Status_NoSaves, "");
    return check_saves(s, &r) && ok(s, 0);
}
#endif

// Requests that must not be carried out twice start with a ticket. It is good for
// one of them.
static bool handle_ticket(NxbServer *s)
{
    if (s->platform->temp_create == NULL)
        return fail(s, Status_Refused, "changing files is turned off on the console");
    NxbTicket *t = &s->tickets[s->next_ticket++ % NXB_TICKETS];
    t->id = take_id(s);
    t->kind = 0;
    put_le(body(s), t->id, 8);
    return ok(s, 8);
}

// Carries out the request, or answers as before if it already was.
static bool handle_once(NxbServer *s, unsigned kind, bool (*handle)(NxbServer *s))
{
    uint64_t id = get_le(payload(s), NXB_TICKET_LEN);
    NxbTicket *t = NULL;

    for (size_t i = 0; i < NXB_TICKETS; i++) {
        if (id != 0 && s->tickets[i].id == id)
            t = &s->tickets[i];
    }
    if (t == NULL)
        return fail(s, Status_Unknown, "");
    if (t->kind != 0 && t->kind != kind)
        return fail(s, Status_Refused, "the ticket was used for something else");
    if (t->kind == 0) {
        s->len -= NXB_TICKET_LEN;
        memmove(payload(s), payload(s) + NXB_TICKET_LEN, s->len);
        handle(s);
        t->kind = kind;
        t->len = s->len < sizeof(t->reply) ? s->len : sizeof(t->reply);
        memcpy(t->reply, payload(s), t->len);
    }
    memcpy(payload(s), t->reply, t->len);
    s->len = t->len;
    return get_le(payload(s), STATUS_LEN) == Status_Ok;
}

static const struct {
    bool (*handle)(NxbServer *s);
    uint32_t min_len;
    uint32_t max_len;
    bool needs_ticket;
} HANDLERS[] = {
    [Kind_Ping] = {NULL, 0, 0, false},
    [Kind_Stat] = {handle_stat, 0, NXB_MAX_PAYLOAD, false},
    [Kind_Read] = {handle_read, 20, NXB_MAX_PAYLOAD, false},
    [Kind_List] = {handle_list, 4, NXB_MAX_PAYLOAD, false},
    [Kind_Volume] = {handle_volume, 0, 0, false},
    [Kind_Begin] = {handle_begin, 16, NXB_MAX_PAYLOAD, false},
    [Kind_Stored] = {handle_stored, 8, 8, false},
    [Kind_Append] = {handle_append, 48, 48 + NXB_MAX_DATA, false},
    [Kind_Check] = {handle_check, 20, 20, false},
    [Kind_Commit] = {handle_commit, 8, 8, false},
    [Kind_Abort] = {handle_abort, 8, 8, false},
    [Kind_CreateDir] = {handle_create_dir, NXB_TICKET_LEN, NXB_MAX_PAYLOAD, true},
    [Kind_Move] = {handle_move, NXB_TICKET_LEN + MOVE_FIXED_LEN, NXB_MAX_PAYLOAD, true},
    [Kind_Trash] = {handle_trash, NXB_TICKET_LEN + 9, NXB_MAX_PAYLOAD, true},
    [Kind_Replace] = {handle_replace, 24, NXB_MAX_PAYLOAD, false},
    [Kind_TrashList] = {handle_trash_list, 4, 4, false},
    [Kind_Restore] = {handle_restore, NXB_TICKET_LEN + 8, NXB_MAX_PAYLOAD, true},
    [Kind_Purge] = {handle_purge, NXB_TICKET_LEN + 8, NXB_TICKET_LEN + 8, true},
    [Kind_Digest] = {handle_digest, 20, NXB_MAX_PAYLOAD, false},
    [Kind_SaveInfo] = {handle_save_info, 0, 0, false},
    [Kind_SaveList] = {handle_save_list, 4, 4, false},
    [Kind_SaveOpen] = {handle_save_open, SAVE_ID_LEN, SAVE_ID_LEN, false},
    [Kind_SaveDir] = {handle_save_dir, 4, NXB_MAX_PAYLOAD, false},
    [Kind_SaveRead] = {handle_save_read, 20, NXB_MAX_PAYLOAD, false},
    [Kind_SaveClose] = {handle_save_close, 0, 0, false},
    [Kind_Ticket] = {handle_ticket, 0, 0, false},
#ifdef NXB_RESTORE
    [Kind_SaveBegin] = {handle_save_begin, 8 + SAVE_ID_LEN, 8 + SAVE_ID_LEN, false},
    [Kind_SaveChange] = {handle_save_change, CHANGE_FIXED_LEN, NXB_MAX_PAYLOAD, false},
#endif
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
    s->trash_changes = first_id;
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
            if (HANDLERS[kind].needs_ticket)
                handle_once(s, kind, HANDLERS[kind].handle);
            else if (HANDLERS[kind].handle != NULL)
                HANDLERS[kind].handle(s);
            else
                ok(s, 0);
            if (!reply(s, stream))
                break;
        }
    }
    dir_end(s);
#ifdef NXB_RESTORE
    drop_changes(s);
#endif
    if (s->saves != NULL)
        s->saves->close(s->saves->ctx);
}
