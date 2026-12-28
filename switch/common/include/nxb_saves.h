#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "nxb_path.h"

// What the module with the network connection asks of the one that reads saves.
// There is nothing here that changes a save.

#define NXB_SAVES_SERVICE "nxb:save"
#define NXB_SAVES_VERSION 1
// Most data in one answer, and enough room for any of them.
#define NXB_SAVES_MAX_DATA (64 * 1024)

typedef enum {
    NxbSaveKind_Account = 1,
    NxbSaveKind_Bcat = 2,
    NxbSaveKind_Device = 3,
    NxbSaveKind_Cache = 4,
    // The same, but on the SD card.
    NxbSaveKind_CacheOnSd = 5,
} NxbSaveKind;

// Tells a save apart from all others of the running system.
typedef struct {
    uint64_t title;
    uint8_t user[16]; // All zero unless it belongs to one user.
    uint16_t index;   // 0 except for caches.
    uint8_t kind;     // NxbSaveKind
    uint8_t zero[5];
} NxbSaveId;

typedef enum {
    // Gives the environment. No data.
    NxbSavesOp_Info = 1,
    // Data: for each save its id (title, user, kind, index) and its size.
    NxbSavesOp_List = 2,
    // Opens a save in place of the one that was open, and gives its revision.
    NxbSavesOp_Open = 3,
    // Data: for each entry of the folder at path whether it is a folder, its
    // length, the length of its name in 2 bytes, and the name.
    NxbSavesOp_Dir = 4,
    // Data: up to len bytes of the file at path, fewer only at its end. Gives
    // the revision after reading.
    NxbSavesOp_Read = 5,
    NxbSavesOp_Close = 6,
} NxbSavesOp;

typedef struct {
    uint32_t version;
    uint32_t op;
    uint32_t first; // List and Dir: where to go on, 0 at the start.
    uint32_t len;
    uint64_t offset;
    NxbSaveId save;
    char path[NXB_PATH_MAX + 8]; // Terminated.
} NxbSavesRequest;

typedef enum {
    NxbSaves_Ok = 0,
    NxbSaves_NotFound,
    // The title of the save is running or suspended, or something uses the save.
    NxbSaves_Busy,
    // It is not certain that the title is not running.
    NxbSaves_Unknown,
    // No save is open. It is closed after a while, after sleep, and if its title
    // is started.
    NxbSaves_Closed,
    NxbSaves_Refused,
    NxbSaves_Failed,
} NxbSavesResult;

typedef enum {
    NxbEnvironment_Unknown = 0,
    NxbEnvironment_SysMmc = 1,
    NxbEnvironment_EmuMmc = 2,
} NxbEnvironment;

typedef struct {
    uint32_t result; // NxbSavesResult
    uint32_t len;    // Bytes of data.
    uint32_t next;   // List and Dir: where to go on, or 0 after the last one.
    uint32_t environment;
    uint64_t revision;
} NxbSavesReply;

// How the protocol reaches the saves.
typedef struct {
    void *ctx;
    // Returns false if there is no answer. data must have NXB_SAVES_MAX_DATA bytes.
    bool (*call)(void *ctx, const NxbSavesRequest *request, void *data, NxbSavesReply *reply);
    // Ends the use, which closes the open save.
    void (*close)(void *ctx);
    // The id of the emulated system, if this console uses one and it is known.
    bool emummc_id_known;
    uint32_t emummc_id;
} NxbSavesPort;

// Finds the id in the content of emummc.ini. Returns false if the file does not
// describe an enabled emulated system.
bool nxb_emummc_id(const char *text, size_t len, uint32_t *id);
