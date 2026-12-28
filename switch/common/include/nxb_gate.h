#pragma once
#include <stdbool.h>
#include <stdint.h>

// Decides who may try to log in when several want to.
//
// Anyone in the network can open a connection, but only a paired computer gets
// past the login. Nobody can end the connection of one that has logged in, so
// this is only about the time before: a stranger should not keep a paired
// computer out by occupying the login. An address proves nothing about who is
// there. It only decides who tries first.

#define NXB_GATE_KNOWN 8
// How long a login keeps its turn when somebody else is waiting.
#define NXB_GATE_TURN_SECONDS 3

// IPv4 addresses that a paired computer has logged in from. All 0 at first.
typedef struct {
    uint32_t known[NXB_GATE_KNOWN];
    unsigned next;
} NxbGate;

// Remembers the address of a computer that has logged in.
void nxb_gate_trust(NxbGate *g, uint32_t addr);

// Whether a new connection from addr may log in instead of the one from
// current, which has been trying for some seconds.
bool nxb_gate_replaces(const NxbGate *g, uint32_t current, uint64_t seconds, uint32_t addr);
