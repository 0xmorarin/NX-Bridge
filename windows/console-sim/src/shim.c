#include <stdlib.h>

#include "nxb_server.h"

// Spares the Rust side from repeating the layout of NxbServer.
NxbServer *sim_server_new(const NxbPlatform *platform, uint64_t first_id)
{
    NxbServer *s = malloc(sizeof(*s));
    if (s != NULL)
        nxb_server_init(s, platform, first_id);
    return s;
}

void sim_server_free(NxbServer *s)
{
    free(s);
}
