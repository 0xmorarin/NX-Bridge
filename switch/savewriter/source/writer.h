#pragma once
#include "nxb_restore.h"
#include "reader.h"

// Decides what may be changed in a save, and when. As with reader.h, the system is
// reached through functions, and whoever sends the requests is not trusted.
//
// Any request for a change that fails closes the save, which drops all changes. So
// what is committed is always all that was asked for.

// These work on the save that NxbSavesBackend has opened, which has to be for
// writing. Paths were checked.
typedef struct {
    // The NxbRestoreNeeds that are known to be true of this console.
    uint32_t proven;
    NxbSavesResult (*room)(void *ctx, NxbRestoreRoom *out);
    // Removes a file or an empty folder. Anything else fails.
    NxbSavesResult (*remove)(void *ctx, const char *path);
    // Both fail if something is there already.
    NxbSavesResult (*make_folder)(void *ctx, const char *path);
    NxbSavesResult (*make_file)(void *ctx, const char *path, uint64_t len);
    NxbSavesResult (*write)(void *ctx, const char *path, uint64_t offset, const void *data, size_t len);
    NxbSavesResult (*commit)(void *ctx);
} NxbSavesChanges;

typedef struct {
    // Has the open save, and closes it if its title is started, after sleep, or if
    // nobody asks for it.
    NxbSaveReader reader;
    const NxbSavesChanges *changes;
    uint64_t revision;
    NxbRestoreRoom room;
    // What the changes take so far.
    uint64_t used;
    // The file that is being written, unless it is complete.
    char file[NXB_PATH_MAX + 8];
    uint64_t file_len;
    uint64_t file_done;
} NxbSaveWriter;

// The context of the first backend is used for both.
void nxb_writer_init(NxbSaveWriter *w, const NxbSavesBackend *backend, const NxbSavesChanges *changes);

// Answers a request, which may be anything of any length.
void nxb_writer_call(NxbSaveWriter *w, const void *request, size_t request_len, void *data, size_t data_len,
                     NxbSavesReply *reply);
