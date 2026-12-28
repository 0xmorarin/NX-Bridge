#include "nxb_gate.h"

static bool is_known(const NxbGate *g, uint32_t addr)
{
    for (unsigned i = 0; i < NXB_GATE_KNOWN; i++)
        if (addr != 0 && g->known[i] == addr)
            return true;
    return false;
}

void nxb_gate_trust(NxbGate *g, uint32_t addr)
{
    if (is_known(g, addr))
        return;
    g->known[g->next] = addr;
    g->next = (g->next + 1) % NXB_GATE_KNOWN;
}

bool nxb_gate_replaces(const NxbGate *g, uint32_t current, bool logged_in, uint64_t silence, uint32_t addr)
{
    if (logged_in)
        return addr == current && silence >= NXB_GATE_SILENCE_SECONDS;
    if (is_known(g, addr) != is_known(g, current))
        return is_known(g, addr);
    return silence >= NXB_GATE_SILENCE_SECONDS;
}
