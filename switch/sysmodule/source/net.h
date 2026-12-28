#pragma once
#include <switch.h>

#include "nxb_tls.h"

// TCP for connections, and UDP for computers that look for the console.
#define NET_PORT 28771

// One connection at a time, from any address.
typedef struct {
    int fd;
    u32 addr;
    u64 deadline;
    u64 last_active;
    // Seconds without data after which the connection is given up. While it is
    // 0, deadline is not extended.
    u64 idle_limit;
    // Which net_reset it came after.
    unsigned resets;
    // For the log.
    u64 sent, sends, send_waits, send_ticks, wait_ticks, recv_ticks;
} NetConnection;

// Seconds since the console was started.
u64 now_seconds(void);
// Called often, also while waiting for the network.
void on_tick(void);

// Prepares the network. May be called again if it fails.
bool net_init(void);
// Makes net_accept start listening anew, as sleep mode ends all connections.
void net_reset(void);
// Waits for a connection, for a few seconds at most. Until it is trusted, others
// may replace it by the rules in nxb_gate.h.
bool net_accept(NetConnection *c, u64 login_limit);
// Call once the peer is known to be paired.
void net_trust(NetConnection *c, u64 idle_limit);
void net_close(NetConnection *c);
NxbSocket net_socket(NetConnection *c);
