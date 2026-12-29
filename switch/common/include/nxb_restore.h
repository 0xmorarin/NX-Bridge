#pragma once
#include "nxb_saves.h"

// What the module with the network connection asks of the one that changes saves.
// It understands NxbSavesOp_Info, Dir, Read and Close too. Dir and Read see the
// save with its changes. Close drops them.
//
// Not part of any release. The protocol only reaches it if built with NXB_RESTORE.

#define NXB_RESTORE_SERVICE "nxb:rest"

typedef enum {
    // Opens a save for changes, if its revision is still that in offset. Data:
    // NxbRestoreRoom.
    NxbRestoreOp_Begin = 16,
    // Removes the file or empty folder at path.
    NxbRestoreOp_Remove = 17,
    NxbRestoreOp_MakeFolder = 18,
    // Makes a file with the length in offset. All of it has to be written next.
    NxbRestoreOp_MakeFile = 19,
    // The request is followed by len bytes, which go to that file at offset, each
    // part right after the one before.
    NxbRestoreOp_Write = 20,
    // Keeps all changes at once. The save is closed then, whatever the result. Only
    // reading it again tells what happened.
    NxbRestoreOp_Commit = 21,
} NxbRestoreOp;

// In addition to NxbSavesResult.
enum {
    // The save is not as it was expected.
    NxbRestore_Changed = 16,
    // The changes do not fit into one step.
    NxbRestore_NoSpace = 17,
    // It has not been shown that the console does what restoring needs. The reply
    // has the NxbRestoreNeeds in question in next.
    NxbRestore_Unproven = 18,
};

// What must be true of the console, or a save could be damaged. The documentation
// says too little about these, so each has to be shown on a console.
enum {
    // Changes that were not committed are gone once the save is closed, also if
    // that is because the console lost its power.
    NxbRestoreNeeds_CloseDrops = 1,
    // After a commit that was interrupted, the save is either as before or has all
    // changes.
    NxbRestoreNeeds_CommitIsWhole = 2,
    // Changes that do not fit into one step fail, at the latest when they are
    // committed, and none of them is kept then.
    NxbRestoreNeeds_FullFails = 4,
    // The changes do not take more than is counted here.
    NxbRestoreNeeds_Counted = 8,
    // The title cannot use the save meanwhile. If it is started, neither it nor the
    // save is damaged.
    NxbRestoreNeeds_Exclusive = 16,
    // Each commit gives the save another revision.
    NxbRestoreNeeds_NewRevision = 32,
    NxbRestoreNeeds_All = 63,
};

typedef struct {
    uint64_t total; // Content of the whole save.
    uint64_t step;  // Changes in one step.
    uint64_t block; // Everything takes a multiple of this.
} NxbRestoreRoom;

// How the protocol reaches it.
typedef struct {
    void *ctx;
    // As in NxbSavesPort. len bytes at in come with the request, and must not be
    // used after returning. data is NULL for changes, which give none. Never asks
    // twice, as nobody can tell whether a request without an answer was carried out.
    bool (*call)(void *ctx, const NxbSavesRequest *request, const void *in, size_t len, void *data,
                 NxbSavesReply *reply);
    // Ends the use, which drops changes that were not committed.
    void (*close)(void *ctx);
} NxbRestorePort;
