#include "reader.h"

#include <string.h>

// So much time without a look means that the console slept.
#define GAP_MS 3000
#define ITEM_LEN 35
#define ENTRY_FIXED_LEN 11
// Titles have ids in this range. Those of the system are below.
#define FIRST_TITLE 0x0100000000010000
#define LAST_TITLE 0x01FFFFFFFFFFFFFF

static void put_le(uint8_t *p, uint64_t v, size_t n)
{
    for (size_t i = 0; i < n; i++)
        p[i] = (uint8_t)(v >> (8 * i));
}

static void close_save(NxbSaveReader *r)
{
    if (r->is_open)
        r->backend->close(r->backend->ctx);
    r->is_open = false;
}

// Whether the save is one that may be read at all.
static bool is_allowed(const NxbSaveId *id)
{
    static const uint8_t ZERO[sizeof(id->user)] = {0};
    bool has_user = memcmp(id->user, ZERO, sizeof(ZERO)) != 0;
    bool is_cache = id->kind == NxbSaveKind_Cache || id->kind == NxbSaveKind_CacheOnSd;

    if (id->title < FIRST_TITLE || id->title > LAST_TITLE || memcmp(id->zero, ZERO, sizeof(id->zero)) != 0)
        return false;
    if (id->index != 0 && !is_cache)
        return false;
    switch (id->kind) {
    case NxbSaveKind_Account:
        return has_user;
    case NxbSaveKind_Bcat:
    case NxbSaveKind_Device:
    case NxbSaveKind_Cache:
    case NxbSaveKind_CacheOnSd:
        return !has_user;
    default:
        return false;
    }
}

// Accepts "/" and "/a/b" in this one form only.
static bool is_path(const char *path)
{
    if (path[0] != '/')
        return false;
    if (path[1] == '\0')
        return true;
    while (*path != '\0') {
        const char *name = path + 1;
        size_t n = strcspn(name, "/");
        if (n == 0 || (n == 1 && name[0] == '.') || (n == 2 && name[0] == '.' && name[1] == '.'))
            return false;
        for (size_t i = 0; i < n; i++)
            if ((unsigned char)name[i] < 0x20 || name[i] == '\\' || name[i] == ':')
                return false;
        path = name + n;
    }
    return true;
}

static bool is_overdue(const NxbSaveReader *r)
{
    return r->is_open && r->backend->now_ms(r->backend->ctx) - r->last_look >= NXB_READER_LOOK_MS;
}

// Closes the save and tells why, unless its title is certainly not running.
static NxbSavesResult check_title(NxbSaveReader *r, uint64_t title)
{
    NxbRunning running = r->backend->running(r->backend->ctx, title);
    if (running == NxbRunning_No)
        return NxbSaves_Ok;
    close_save(r);
    return running == NxbRunning_Yes ? NxbSaves_Busy : NxbSaves_Unknown;
}

static NxbSavesResult do_list(NxbSaveReader *r, uint8_t *data, size_t size, NxbSavesReply *reply)
{
    const NxbSavesBackend *b = r->backend;
    NxbSaveId id;
    uint64_t len;

    for (uint32_t at = r->request.first;; at++) {
        if (at == UINT32_MAX)
            return NxbSaves_Refused;
        memset(&id, 0, sizeof(id));
        NxbSavesResult result = b->save_at(b->ctx, at, &id, &len);
        if (result == NxbSaves_NotFound)
            return NxbSaves_Ok;
        if (result != NxbSaves_Ok)
            return result;
        if (!is_allowed(&id))
            continue;
        if (reply->len + ITEM_LEN > size) {
            reply->next = at;
            return reply->len != 0 ? NxbSaves_Ok : NxbSaves_Refused;
        }
        uint8_t *p = data + reply->len;
        put_le(p, id.title, 8);
        memcpy(p + 8, id.user, 16);
        p[24] = id.kind;
        put_le(p + 25, id.index, 2);
        put_le(p + 27, len, 8);
        reply->len += ITEM_LEN;
    }
}

static NxbSavesResult do_open(NxbSaveReader *r, NxbSavesReply *reply)
{
    const NxbSavesBackend *b = r->backend;

    close_save(r);
    if (!is_allowed(&r->request.save))
        return NxbSaves_Refused;
    r->save = r->request.save;
    NxbSavesResult result = check_title(r, r->save.title);
    if (result != NxbSaves_Ok)
        return result;
    result = b->open(b->ctx, &r->save);
    if (result != NxbSaves_Ok)
        return result;
    r->is_open = true;
    r->last_look = b->now_ms(b->ctx);
    result = b->revision(b->ctx, &reply->revision);
    // Without a revision, changes could go unnoticed.
    if (result != NxbSaves_Ok)
        close_save(r);
    return result;
}

static NxbSavesResult do_dir(NxbSaveReader *r, uint8_t *data, size_t size, NxbSavesReply *reply)
{
    const NxbSavesBackend *b = r->backend;
    NxbSavesResult result;

    for (uint32_t at = r->request.first;; at++) {
        // The last position cannot be continued from.
        result = at == UINT32_MAX ? NxbSaves_Refused : b->entry_at(b->ctx, r->request.path, at, &r->entry);
        if (result != NxbSaves_Ok || r->entry.name[0] == '\0')
            break;
        const char *end = memchr(r->entry.name, '\0', sizeof(r->entry.name));
        // An entry that cannot be read must not be missing without a word.
        if (end == NULL) {
            result = NxbSaves_Failed;
            break;
        }
        size_t n = (size_t)(end - r->entry.name);
        if (reply->len + ENTRY_FIXED_LEN + n > size) {
            reply->next = at;
            result = reply->len != 0 ? NxbSaves_Ok : NxbSaves_Refused;
            break;
        }
        uint8_t *p = data + reply->len;
        p[0] = r->entry.is_dir;
        put_le(p + 1, r->entry.is_dir ? 0 : r->entry.len, 8);
        put_le(p + 9, n, 2);
        memcpy(p + ENTRY_FIXED_LEN, r->entry.name, n);
        reply->len += (uint32_t)(ENTRY_FIXED_LEN + n);
    }
    b->entries_end(b->ctx);
    return result;
}

static NxbSavesResult do_read(NxbSaveReader *r, uint8_t *data, size_t size, NxbSavesReply *reply)
{
    const NxbSavesBackend *b = r->backend;
    size_t len = r->request.len, got = 0;

    if (len > size || r->request.offset > INT64_MAX)
        return NxbSaves_Refused;
    NxbSavesResult result = b->read(b->ctx, r->request.path, r->request.offset, data, len, &got);
    if (result != NxbSaves_Ok)
        return result;
    if (got > len)
        return NxbSaves_Failed;
    reply->len = (uint32_t)got;
    return b->revision(b->ctx, &reply->revision);
}

static NxbSavesResult answer(NxbSaveReader *r, uint8_t *data, size_t size, NxbSavesReply *reply)
{
    const NxbSavesBackend *b = r->backend;
    const NxbSavesRequest *q = &r->request;

    if (q->version != NXB_SAVES_VERSION || memchr(q->path, '\0', sizeof(q->path)) == NULL)
        return NxbSaves_Refused;
    if (size > NXB_SAVES_MAX_DATA)
        size = NXB_SAVES_MAX_DATA;

    reply->environment = b->environment(b->ctx);
    NxbSavesResult result;
    switch (q->op) {
    case NxbSavesOp_Info:
        return NxbSaves_Ok;
    case NxbSavesOp_Close:
        close_save(r);
        return NxbSaves_Ok;
    case NxbSavesOp_List:
    case NxbSavesOp_Open:
        // Saves of an unknown environment could be mistaken for those of another.
        if (reply->environment != NxbEnvironment_SysMmc && reply->environment != NxbEnvironment_EmuMmc)
            return NxbSaves_Unknown;
        if (q->op == NxbSavesOp_List)
            return do_list(r, data, size, reply);
        result = do_open(r, reply);
        break;
    case NxbSavesOp_Dir:
    case NxbSavesOp_Read:
        if (strlen(q->path) > NXB_PATH_MAX || !is_path(q->path))
            return NxbSaves_Refused;
        if (!r->is_open)
            return NxbSaves_Closed;
        result = q->op == NxbSavesOp_Dir ? do_dir(r, data, size, reply) : do_read(r, data, size, reply);
        break;
    default:
        return NxbSaves_Refused;
    }
    return result;
}

void nxb_reader_init(NxbSaveReader *r, const NxbSavesBackend *backend)
{
    memset(r, 0, sizeof(*r));
    r->backend = backend;
}

void nxb_reader_call(NxbSaveReader *r, const void *request, size_t request_len, void *data, size_t data_len,
                     NxbSavesReply *reply)
{
    memset(reply, 0, sizeof(*reply));
    // Requests can follow each other so closely that there is no other time.
    if (is_overdue(r))
        nxb_reader_look(r);
    NxbSavesResult result = NxbSaves_Refused;
    if (request != NULL && request_len == sizeof(r->request) && (data != NULL || data_len == 0)) {
        // Checked and used from here, where the sender cannot change it any more.
        memcpy(&r->request, request, sizeof(r->request));
        result = answer(r, data, data_len, reply);
    }
    // The title may have been started meanwhile. Then nothing of the save is given
    // away. What is listed is not read from any save.
    if (r->is_open) {
        NxbSavesResult still = check_title(r, r->save.title);
        if (still != NxbSaves_Ok && r->request.op != NxbSavesOp_Info && r->request.op != NxbSavesOp_List)
            result = still;
    }
    if (result != NxbSaves_Ok) {
        NxbSavesReply empty = {.result = result, .environment = reply->environment};
        *reply = empty;
    }
    r->last_use = r->backend->now_ms(r->backend->ctx);
}

void nxb_reader_look(NxbSaveReader *r)
{
    const NxbSavesBackend *b = r->backend;

    if (!r->is_open)
        return;
    uint64_t now = b->now_ms(b->ctx);
    if (now - r->last_look > GAP_MS || now - r->last_use > NXB_READER_IDLE_MS)
        close_save(r);
    else
        check_title(r, r->save.title);
    r->last_look = now;
}

void nxb_reader_end(NxbSaveReader *r)
{
    close_save(r);
}
