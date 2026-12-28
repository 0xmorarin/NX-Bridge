#pragma once
// The parts of the real libnx that build and read messages, to run the system
// modules on a computer. test_ipc.c and test_sd.c stand in for the system.
#include <stdalign.h>
#include <string.h>

void *fake_tls(void);
// The only instruction of the console's processor in these headers.
#define __asm__(...) ret = fake_tls()
#include <switch/arm/tls.h>
#undef __asm__

#include <switch/types.h>
#include <switch/result.h>
#include <switch/kernel/svc.h>
#include <switch/sf/service.h>
#include <switch/sf/tipc.h>
#include <switch/services/fs.h>
#include <switch/services/pm.h>
#include <switch/services/sm.h>
#include <switch/services/spl.h>
#include <switch/crypto/sha256.h>
#include <switch/runtime/hosversion.h>

enum { AppletType_None = -2 };
u64 armGetSystemTick(void);
static inline u64 armTicksToNs(u64 ticks) { return ticks; }
u64 randomGet64(void);
