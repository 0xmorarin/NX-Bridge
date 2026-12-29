#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "nxb_path.h"
#include "nxb_saves.h"
#ifdef NXB_RESTORE
#include "nxb_restore.h"
#endif

// The console's side of the protocol. It knows nothing about the network or
// the system: both are reached through the functions below, so the same code
// runs on the console and in tests.

#define NXB_PROTOCOL_VERSION 1
#define NXB_HEADER_LEN 12
#define NXB_MAX_DATA (64 * 1024)
#define NXB_MAX_PAYLOAD (NXB_MAX_DATA + 64)
#define NXB_DIGEST_LEN 32
// Most data read back by one check, so that it is answered quickly.
#define NXB_MAX_CHECK (1024 * 1024)
// Longest name in UTF-8.
#define NXB_NAME_MAX (NXB_NAME_MAX_UTF16 * 3)

// Where platforms keep a file that is still being received.
#define NXB_TEMP_PATH NXB_INTERNAL_DIR "/incoming.tmp"

// Files and folders that were deleted, and old versions of files while they are
// being replaced, which stay until the other side has compared the new ones. Each has a
// folder named after its id, with "item" and "info", which holds 'D' or 'R' and
// the path where the item was.
#define NXB_TRASH_DIR NXB_INTERNAL_DIR "/trash"
// Exists while a file is being replaced, and holds the id of the old version,
// after a checksum of it.
#define NXB_REPLACING_PATH NXB_INTERNAL_DIR "/replacing"

typedef enum {
    NxbFs_Ok = 0,
    NxbFs_NotFound,
    NxbFs_AlreadyExists,
    NxbFs_NoSpace,
    NxbFs_TooLarge,
    NxbFs_Failed,
} NxbFsResult;

typedef struct {
    bool is_dir;
    uint64_t len;
    // Differs whenever the content does, as far as the platform can tell.
    uint64_t version;
    // Seconds since 1970, or 0 if unknown.
    uint64_t modified;
} NxbFileInfo;

// All paths given to these have passed nxb_path_check.
typedef struct {
    void *ctx;

    NxbFsResult (*stat)(void *ctx, const char *path, NxbFileInfo *out);
    NxbFsResult (*volume)(void *ctx, uint64_t *total, uint64_t *free);
    // Reads up to len bytes, fewer only at the end of the file and none past it,
    // however large the offset is.
    NxbFsResult (*read)(void *ctx, const char *path, uint64_t offset, void *buf, size_t len, size_t *got);

    // One folder is open at a time. dir_next writes a terminated name and gives
    // NxbFs_NotFound after the last entry.
    NxbFsResult (*dir_open)(void *ctx, const char *path);
    NxbFsResult (*dir_next)(void *ctx, char name[NXB_NAME_MAX + 1], bool *is_dir);
    void (*dir_close)(void *ctx);

    // The rest of the file functions may all be NULL, which makes the console
    // read-only. One file is received at a time, at NXB_TEMP_PATH.
    // temp_create replaces an earlier one and reserves len bytes.
    NxbFsResult (*temp_create)(void *ctx, uint64_t len);
    NxbFsResult (*temp_write)(void *ctx, uint64_t offset, const void *data, size_t len);
    NxbFsResult (*temp_flush)(void *ctx);
    // Reads exactly len bytes back from the storage.
    NxbFsResult (*temp_read)(void *ctx, uint64_t offset, void *buf, size_t len);
    // Moves the file to path. Must fail if anything exists there. After a
    // failure the received file is still usable.
    NxbFsResult (*temp_commit)(void *ctx, const char *path);
    // Deletes the received file, if there is one.
    void (*temp_discard)(void *ctx);

    // These are available whenever temp_create is.
    // Fails with NxbFs_AlreadyExists if anything exists there.
    NxbFsResult (*create_dir)(void *ctx, const char *path);
    // Moves a file or a folder with all it contains. Must fail if anything
    // exists at to.
    NxbFsResult (*rename)(void *ctx, const char *from, const char *to);
    // Writes a small file and makes sure that it is stored.
    NxbFsResult (*save)(void *ctx, const char *path, const void *data, size_t len);
    // Deletes a file or an empty folder. Used only on the server's own ones.
    NxbFsResult (*remove)(void *ctx, const char *path);
    // Deletes a file, or a folder with all it contains. Used only on items in
    // the trash, after they were renamed.
    NxbFsResult (*remove_tree)(void *ctx, const char *path);

    // SHA-256, one calculation at a time.
    void (*hash_begin)(void *ctx);
    void (*hash_update)(void *ctx, const void *data, size_t len);
    void (*hash_end)(void *ctx, uint8_t out[NXB_DIGEST_LEN]);
} NxbPlatform;

// An authenticated connection. Both functions transfer exactly len bytes, or
// return false once the connection is of no more use.
typedef struct {
    void *ctx;
    bool (*recv)(void *ctx, void *buf, size_t len);
    bool (*send)(void *ctx, const void *buf, size_t len);
} NxbStream;

// A request that is carried out at most once. Its answer is kept, as the computer
// asks again if it did not arrive.
#define NXB_TICKET_LEN 8
#define NXB_TICKETS 8
typedef struct {
    uint64_t id;
    // Of the request that it was used for, or 0.
    unsigned kind;
    size_t len;
    uint8_t reply[72];
} NxbTicket;

typedef struct {
    const NxbPlatform *platform;
    // NULL if this console does not offer saves.
    const NxbSavesPort *saves;
    NxbSavesRequest saves_request;
#ifdef NXB_RESTORE
    // NULL if this console does not let saves be changed.
    const NxbRestorePort *restore;
    // Whether a save is open there. Then none is open for reading.
    bool is_changing;
#endif

    // The folder being listed.
    bool dir_open;
    uint32_t dir_pos;
    uint32_t dir_total;
    char dir_path[NXB_PATH_MAX + 1];

    // The file being received; id 0 if there is none.
    uint64_t upload_id;
    uint64_t next_id;
    uint64_t upload_len;
    uint64_t upload_stored;
    bool upload_dirty;
    // Whether it takes the place of the file with this version.
    bool upload_replaces;
    uint64_t upload_old_version;
    // Up to where the received file was read back, and the old one compared.
    uint64_t upload_checked;
    uint64_t upload_compared;
    // The last file that was stored completely, or 0, and what it was then.
    uint64_t committed_id;
    bool committed_known;
    uint64_t committed_old; // The replaced file in the trash, or 0.
    NxbFileInfo committed;
    char upload_path[NXB_PATH_MAX + 1];

    // NXB_REPLACING_PATH may exist.
    bool replacing;
    // Differs whenever something in the trash does.
    uint64_t trash_changes;

    NxbTicket tickets[NXB_TICKETS];
    unsigned next_ticket;

    char path[NXB_PATH_MAX + 1];
    char child[NXB_PATH_MAX + 1];
    char name[NXB_NAME_MAX + 1];
    // Content of an "info" file: checksum of the rest, id, reason, path.
    uint8_t record[NXB_DIGEST_LEN + 8 + 1 + NXB_PATH_MAX + 1];

    // Holds a request, then its reply.
    size_t len;
    uint8_t frame[NXB_HEADER_LEN + NXB_MAX_PAYLOAD];
} NxbServer;

// Also deletes what an interrupted upload left behind, and puts back a file
// whose replacement was interrupted. first_id must be random,
// so that ids from before a restart are not taken for new ones.
// To offer saves, set s->saves afterwards.
void nxb_server_init(NxbServer *s, const NxbPlatform *platform, uint64_t first_id);

// Serves one connection until it ends. An unfinished upload is kept, so that a
// later connection can continue it.
void nxb_server_run(NxbServer *s, const NxbStream *stream);
