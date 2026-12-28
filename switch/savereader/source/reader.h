#pragma once
#include "nxb_saves.h"

// Decides what may be read. It knows nothing about the system, which is reached
// through the functions below, so the same code runs on the console and in tests.
// Whoever sends the requests is not trusted.

typedef enum {
    NxbRunning_No = 0,
    NxbRunning_Yes,
    NxbRunning_Unknown,
} NxbRunning;

typedef struct {
    char name[NXB_PATH_MAX + 1];
    bool is_dir;
    uint64_t len;
} NxbSaveEntry;

// Functions that can fail give NxbSaves_Ok, NotFound, Busy or Failed.
typedef struct {
    void *ctx;

    uint64_t (*now_ms)(void *ctx);
    NxbEnvironment (*environment)(void *ctx);
    // Whether any program of the title exists, suspended ones included.
    NxbRunning (*running)(void *ctx, uint64_t title);

    // Gives the save at a position among all of them, and NotFound after the last
    // one. kind is 0 for saves that are none of the known kinds.
    NxbSavesResult (*save_at)(void *ctx, uint32_t position, NxbSaveId *id, uint64_t *size);
    // Opens a save for reading only. One is open at a time.
    NxbSavesResult (*open)(void *ctx, const NxbSaveId *id);
    void (*close)(void *ctx);
    // The number of the last change to the open save.
    NxbSavesResult (*revision)(void *ctx, uint64_t *out);

    // Gives the entry at a position in a folder, and an empty name after the last
    // one. NotFound means that there is no such folder.
    // Positions are asked for one after the other, from any on.
    NxbSavesResult (*entry_at)(void *ctx, const char *path, uint32_t position, NxbSaveEntry *out);
    // Ends the listing of a folder.
    void (*entries_end)(void *ctx);
    // Reads up to len bytes, fewer only at the end of the file and none past it.
    NxbSavesResult (*read)(void *ctx, const char *path, uint64_t offset, void *buf, size_t len, size_t *got);
} NxbSavesBackend;

typedef struct {
    const NxbSavesBackend *backend;
    bool is_open;
    NxbSaveId save;
    uint64_t last_use;
    uint64_t last_look;
    NxbSavesRequest request;
    NxbSaveEntry entry;
} NxbSaveReader;

// How often nxb_reader_look has to be called while a save is open.
#define NXB_READER_LOOK_MS 100
// Without requests for this long, the save is closed.
#define NXB_READER_IDLE_MS 10000

void nxb_reader_init(NxbSaveReader *r, const NxbSavesBackend *backend);

// Answers a request, which may be anything of any length.
void nxb_reader_call(NxbSaveReader *r, const void *request, size_t request_len, void *data, size_t data_len,
                     NxbSavesReply *reply);

// Closes the open save if its title was started, nobody asks for it any more, or
// the console slept.
void nxb_reader_look(NxbSaveReader *r);

// Whoever sent the requests is gone.
void nxb_reader_end(NxbSaveReader *r);
