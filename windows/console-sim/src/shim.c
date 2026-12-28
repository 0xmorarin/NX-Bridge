// Spares the Rust side from repeating the layout of the larger structures.
#include <stdlib.h>

#include "nxb_tls.h"

#ifdef _WIN32
#include <windows.h>

#include <bcrypt.h>

bool nxb_random(void *buf, size_t len)
{
    return BCryptGenRandom(NULL, buf, (ULONG)len, BCRYPT_USE_SYSTEM_PREFERRED_RNG) == 0;
}
#else
#include <sys/random.h>

bool nxb_random(void *buf, size_t len)
{
    return getrandom(buf, len, 0) == (ssize_t)len;
}
#endif

NxbServer *sim_server_new(const NxbPlatform *platform, uint64_t first_id)
{
    NxbServer *s = malloc(sizeof(*s));
    if (s != NULL)
        nxb_server_init(s, platform, first_id);
    return s;
}

NxbTls *sim_tls_new(const uint8_t *cert, size_t cert_len, const uint8_t *key, size_t key_len,
                    const uint8_t (*peers)[NXB_DIGEST_LEN], size_t peer_count)
{
    NxbTls *t = malloc(sizeof(*t));
    if (t != NULL && !nxb_tls_init(t, cert, cert_len, key, key_len, peers, peer_count)) {
        free(t);
        t = NULL;
    }
    return t;
}
