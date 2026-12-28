#pragma once
// Just enough of libnx to run net.c on a computer.
#include <stdbool.h>
#include <stdint.h>
#include <time.h>

typedef uint32_t u32;
typedef uint64_t u64;
typedef u32 Result;
#define R_FAILED(rc) ((rc) != 0)
#define R_SUCCEEDED(rc) ((rc) == 0)

enum { BsdServiceType_User };
typedef struct {
    u32 tcp_tx_buf_size, tcp_rx_buf_size, tcp_tx_buf_max_size, tcp_rx_buf_max_size;
    u32 udp_tx_buf_size, udp_rx_buf_size, sb_efficiency, num_bsd_sessions, bsd_service_type;
} SocketInitConfig;

static inline Result smInitialize(void) { return 0; }
static inline void smExit(void) {}
static inline Result socketInitialize(const SocketInitConfig *config) { (void)config; return 0; }
static inline u64 armGetSystemTick(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (u64)t.tv_sec * 1000000000 + (u64)t.tv_nsec;
}
static inline u64 armTicksToNs(u64 ticks) { return ticks; }
static inline void svcSleepThread(int64_t ns)
{
    struct timespec t = {ns / 1000000000, ns % 1000000000};
    nanosleep(&t, NULL);
}
