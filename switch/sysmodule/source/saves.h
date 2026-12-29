#pragma once
#include "nxb_saves.h"
#ifdef NXB_RESTORE
#include "nxb_restore.h"

// Asks the module that changes saves. Nothing sets NXB_RESTORE for a release, and
// the module would need the right to use the service as well.
extern const NxbRestorePort RESTORE_PORT;
#endif

// How long the answers took, in ticks. Opening is mostly the look whether the
// title runs.
typedef struct {
    uint64_t opens, open, longest_open;
    uint64_t others, other, longest_other;
    uint64_t failures;
} SavesTimes;
extern SavesTimes g_saves_times;

// Asks the module that reads saves. Everything else works without it.
extern NxbSavesPort SAVES_PORT;

// Finds out which emulated system the console was started with.
void saves_init(void);
