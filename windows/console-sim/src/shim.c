// Spares the Rust side from repeating the layout of the larger structures.
#include <stdlib.h>
#include <string.h>

#include "nxb_tls.h"
#include "writer.h"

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

// Takes the place of the connection between the two modules.
void sim_facts(void *host, uint64_t *run_id, bool *emummc_id_known, uint64_t *emummc_id);

typedef struct {
    NxbSavesPort port;
    NxbSaveReader reader;
    NxbRestorePort restore_port;
    NxbSaveWriter writer;
    struct {
        NxbSavesRequest request;
        uint8_t data[NXB_SAVES_MAX_DATA];
    } message;
} SimSaves;

static bool saves_call(void *ctx, const NxbSavesRequest *request, void *data, NxbSavesReply *reply)
{
    SimSaves *saves = ctx;
    sim_facts(saves->reader.backend->ctx, &saves->port.run_id, &saves->port.emummc_id_known, &saves->port.emummc_id);
    nxb_reader_call(&saves->reader, request, sizeof(*request), data, NXB_SAVES_MAX_DATA, reply);
    return true;
}

static void saves_close(void *ctx)
{
    SimSaves *saves = ctx;
    nxb_reader_end(&saves->reader);
}

static bool restore_call(void *ctx, const NxbSavesRequest *request, const void *in, size_t len, void *data,
                         NxbSavesReply *reply)
{
    SimSaves *saves = ctx;
    if (len > NXB_SAVES_MAX_DATA)
        abort();
    saves->message.request = *request;
    if (len > 0)
        memcpy(saves->message.data, in, len);
    nxb_writer_call(&saves->writer, &saves->message, sizeof(*request) + len, data,
                    data != NULL ? NXB_SAVES_MAX_DATA : 0, reply);
    return true;
}

static void restore_close(void *ctx)
{
    SimSaves *saves = ctx;
    nxb_reader_end(&saves->writer.reader);
}

// Without a backend, the console does not offer saves.
NxbServer *sim_server_new(const NxbPlatform *platform, uint64_t first_id, const NxbSavesBackend *backend,
                          const NxbSavesBackend *restore_backend, const NxbSavesChanges *changes)
{
    NxbServer *s = malloc(sizeof(*s));
    if (s == NULL)
        return NULL;
    nxb_server_init(s, platform, first_id);
    if (backend != NULL) {
        SimSaves *saves = malloc(sizeof(*saves));
        if (saves == NULL)
            abort();
        nxb_reader_init(&saves->reader, backend);
        saves->port = (NxbSavesPort){.ctx = saves, .call = saves_call, .close = saves_close};
        s->saves = &saves->port;
        nxb_writer_init(&saves->writer, restore_backend, changes);
        saves->restore_port = (NxbRestorePort){.ctx = saves, .call = restore_call, .close = restore_close};
        s->restore = &saves->restore_port;
    }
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
