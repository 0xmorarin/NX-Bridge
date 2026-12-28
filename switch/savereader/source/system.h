#pragma once
#include <switch.h>

#include "reader.h"

// Reaches the saves through the system. Only functions that read are used.
extern const NxbSavesBackend SYSTEM_BACKEND;

// Asks once which system runs. Without this, no saves are offered.
void system_init(bool spl_ready);
