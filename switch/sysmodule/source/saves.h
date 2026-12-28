#pragma once
#include "nxb_saves.h"

// Asks the module that reads saves. Everything else works without it.
extern NxbSavesPort SAVES_PORT;

// Finds out which emulated system the console was started with.
void saves_init(void);
