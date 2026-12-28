#pragma once
#include <stdbool.h>
#include <stdint.h>

// Decides which connection is served when there is room for only one.
//
// Anyone in the network can open a connection, but only a paired computer gets
// past the login. The rules keep a stranger from ending the connection of a
// paired computer, and from keeping a paired computer out by occupying the
// login. Addresses prove nothing; they only decide who may try first.

#define NXB_GATE_KNOWN 8
// A computer that lost its connection may replace it after this much silence.
#define NXB_GATE_SILENCE_SECONDS 3

// IPv4 addresses that a paired computer has logged in from. All 0 at first.
typedef struct {
    uint32_t known[NXB_GATE_KNOWN];
    unsigned next;
} NxbGate;

// Remembers the address of a computer that has logged in.
void nxb_gate_trust(NxbGate *g, uint32_t addr);

// Whether a new connection from addr takes the place of the current one, which
// is from current. silence is the time since the current one was last heard of,
// or since it was opened if it has not logged in.
bool nxb_gate_replaces(const NxbGate *g, uint32_t current, bool logged_in, uint64_t silence, uint32_t addr);
