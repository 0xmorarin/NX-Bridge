#include "writer.h"

// With what is private there, so that the module that only reads stays as it is.
#include "../../savereader/source/reader.c"

static bool is_known(const NxbRestoreRoom *room)
{
    return room->block >= 512 && room->block <= (1 << 24) && (room->block & (room->block - 1)) == 0 &&
           room->step >= room->block && room->total >= room->block;
}

// Counts what something of this length takes, with its description.
static NxbSavesResult take_room(NxbSaveWriter *w, uint64_t len)
{
    uint64_t left = w->room.step - w->used, block = w->room.block;

    // As a number of blocks, as the length could be anything.
    if (len / block + (len % block != 0) + 1 > left / block)
        return (NxbSavesResult)NxbRestore_NoSpace;
    w->used += (len / block + (len % block != 0) + 1) * block;
    return NxbSaves_Ok;
}

static bool is_writing(const NxbSaveWriter *w)
{
    return w->file_done < w->file_len;
}

static NxbSavesResult do_begin(NxbSaveWriter *w, void *data, size_t size, NxbSavesReply *reply)
{
    NxbSaveReader *r = &w->reader;
    const NxbSavesBackend *b = r->backend;
    uint64_t expected = r->request.offset;

    close_save(r);
    w->used = w->file_len = w->file_done = 0;
    memset(&w->room, 0, sizeof(w->room));
    if (size < sizeof(w->room))
        return NxbSaves_Refused;
    uint32_t unproven = NxbRestoreNeeds_All & ~w->changes->proven;
    if (unproven != 0) {
        reply->next = unproven;
        return (NxbSavesResult)NxbRestore_Unproven;
    }
    // One on the SD card cannot be told from its copies.
    if (reply->environment != NxbEnvironment_SysMmc)
        return NxbSaves_Unknown;
    if (r->request.save.kind != NxbSaveKind_Account && r->request.save.kind != NxbSaveKind_Device)
        return NxbSaves_Refused;
    NxbSavesResult result = do_open(r, reply);
    if (result != NxbSaves_Ok)
        return result;
    if (reply->revision != expected)
        return (NxbSavesResult)NxbRestore_Changed;
    w->revision = expected;
    result = w->changes->room(b->ctx, &w->room);
    if (result != NxbSaves_Ok)
        return result;
    if (!is_known(&w->room))
        return NxbSaves_Unknown;
    memcpy(data, &w->room, sizeof(w->room));
    reply->len = sizeof(w->room);
    return NxbSaves_Ok;
}

static NxbSavesResult do_write(NxbSaveWriter *w, const uint8_t *data, size_t len)
{
    const NxbSavesRequest *q = &w->reader.request;

    // Only what belongs next to the file that was made last.
    if (!is_writing(w) || strcmp(q->path, w->file) != 0 || q->offset != w->file_done || len == 0 ||
        len != q->len || len > w->file_len - w->file_done)
        return NxbSaves_Refused;
    w->file_done += len;
    return w->changes->write(w->reader.backend->ctx, q->path, q->offset, data, len);
}

static NxbSavesResult do_commit(NxbSaveWriter *w)
{
    NxbSaveReader *r = &w->reader;
    const NxbSavesBackend *b = r->backend;
    uint64_t revision;

    if (is_writing(w))
        return NxbSaves_Refused;
    NxbSavesResult result = b->revision(b->ctx, &revision);
    if (result != NxbSaves_Ok)
        return result;
    if (revision != w->revision)
        return (NxbSavesResult)NxbRestore_Changed;
    // As late as possible.
    result = check_title(r, r->save.title);
    if (result == NxbSaves_Ok)
        result = w->changes->commit(b->ctx);
    return result;
}

static NxbSavesResult change(NxbSaveWriter *w, const uint8_t *data, size_t len)
{
    NxbSaveReader *r = &w->reader;
    const NxbSavesRequest *q = &r->request;
    void *ctx = r->backend->ctx;

    if (!r->is_open)
        return NxbSaves_Closed;
    NxbSavesResult result = check_title(r, r->save.title);
    if (result != NxbSaves_Ok)
        return result;
    if (q->op == NxbRestoreOp_Commit)
        return len == 0 ? do_commit(w) : NxbSaves_Refused;
    if (strlen(q->path) > NXB_PATH_MAX || !is_path(q->path) || q->path[1] == '\0')
        return NxbSaves_Refused;
    if (q->op == NxbRestoreOp_Write)
        return do_write(w, data, len);
    if (len != 0 || is_writing(w))
        return NxbSaves_Refused;
    result = take_room(w, q->op == NxbRestoreOp_MakeFile ? q->offset : 0);
    if (result != NxbSaves_Ok)
        return result;
    switch (q->op) {
    case NxbRestoreOp_Remove:
        return w->changes->remove(ctx, q->path);
    case NxbRestoreOp_MakeFolder:
        return w->changes->make_folder(ctx, q->path);
    default:
        memcpy(w->file, q->path, sizeof(w->file));
        w->file_len = q->offset;
        w->file_done = 0;
        return w->changes->make_file(ctx, q->path, q->offset);
    }
}

void nxb_writer_init(NxbSaveWriter *w, const NxbSavesBackend *backend, const NxbSavesChanges *changes)
{
    memset(w, 0, sizeof(*w));
    nxb_reader_init(&w->reader, backend);
    w->changes = changes;
}

void nxb_writer_call(NxbSaveWriter *w, const void *request, size_t request_len, void *data, size_t data_len,
                     NxbSavesReply *reply)
{
    NxbSaveReader *r = &w->reader;
    const NxbSavesBackend *b = r->backend;
    NxbSavesResult result = NxbSaves_Refused;
    uint32_t op = 0;

    memset(reply, 0, sizeof(*reply));
    if (request != NULL && request_len >= sizeof(r->request) &&
        request_len - sizeof(r->request) <= NXB_SAVES_MAX_DATA && (data != NULL || data_len == 0)) {
        // Checked and used from here, where the sender cannot change it any more.
        memcpy(&r->request, request, sizeof(r->request));
        op = r->request.op;
    }
    // These are the same for both. The other module lists and opens the rest.
    if (op == NxbSavesOp_Info || op == NxbSavesOp_Dir || op == NxbSavesOp_Read || op == NxbSavesOp_Close) {
        NxbSavesRequest same = r->request;
        nxb_reader_call(r, &same, request_len, data, data_len, reply);
        return;
    }
    if (is_overdue(r))
        nxb_reader_look(r);
    if (op >= NxbRestoreOp_Begin && op <= NxbRestoreOp_Commit && r->request.version == NXB_SAVES_VERSION &&
        memchr(r->request.path, '\0', sizeof(r->request.path)) != NULL) {
        size_t len = request_len - sizeof(r->request);
        reply->environment = b->environment(b->ctx);
        if (op != NxbRestoreOp_Begin)
            result = change(w, (const uint8_t *)request + sizeof(r->request), len);
        else if (len == 0)
            result = do_begin(w, data, data_len, reply);
    }
    // The title may have been started meanwhile.
    if (r->is_open) {
        NxbSavesResult still = check_title(r, r->save.title);
        if (still != NxbSaves_Ok)
            result = still;
    }
    if (result != NxbSaves_Ok || op == NxbRestoreOp_Commit)
        close_save(r);
    if (result != NxbSaves_Ok) {
        uint32_t unproven = result == (NxbSavesResult)NxbRestore_Unproven ? reply->next : 0;
        NxbSavesReply empty = {.result = result, .next = unproven, .environment = reply->environment};
        *reply = empty;
    }
    r->last_use = b->now_ms(b->ctx);
}
