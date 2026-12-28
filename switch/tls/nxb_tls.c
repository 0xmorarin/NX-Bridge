#include "nxb_tls.h"

#include <limits.h>
#include <psa/crypto.h>
#include <string.h>

// Replaces the library's own random number generator.
psa_status_t mbedtls_psa_external_get_random(mbedtls_psa_external_random_context_t *context, uint8_t *output,
                                             size_t output_size, size_t *output_length)
{
    (void)context;
    if (!nxb_random(output, output_size))
        return PSA_ERROR_INSUFFICIENT_ENTROPY;
    *output_length = output_size;
    return PSA_SUCCESS;
}

static bool is_paired(const NxbTls *t, const mbedtls_x509_crt *cert)
{
    uint8_t digest[NXB_DIGEST_LEN];
    size_t len;

    if (psa_hash_compute(PSA_ALG_SHA_256, cert->raw.p, cert->raw.len, digest, sizeof(digest), &len) != PSA_SUCCESS)
        return false;
    for (size_t i = 0; i < t->peer_count; i++) {
        if (memcmp(digest, t->peers[i], sizeof(digest)) == 0)
            return true;
    }
    return false;
}

// Called for the certificate at depth 0, which the peer has the key of, and for
// any others it sent, which count for nothing.
static int verify(void *ctx, mbedtls_x509_crt *cert, int depth, uint32_t *flags)
{
    if (depth == 0 && is_paired(ctx, cert))
        *flags = 0;
    else
        *flags |= MBEDTLS_X509_BADCERT_NOT_TRUSTED;
    return 0;
}

static int raw_recv(void *ctx, unsigned char *buf, size_t len)
{
    const NxbSocket *s = ((NxbTls *)ctx)->socket;
    int n = s->recv(s->ctx, buf, len > INT_MAX ? INT_MAX : len);
    return n > 0 ? n : MBEDTLS_ERR_SSL_CONN_EOF;
}

static int raw_send(void *ctx, const unsigned char *buf, size_t len)
{
    const NxbSocket *s = ((NxbTls *)ctx)->socket;
    int n = s->send(s->ctx, buf, len > INT_MAX ? INT_MAX : len);
    return n > 0 ? n : MBEDTLS_ERR_SSL_CONN_EOF;
}

bool nxb_tls_init(NxbTls *t, const uint8_t *cert, size_t cert_len, const uint8_t *key, size_t key_len,
                  const uint8_t (*peers)[NXB_DIGEST_LEN], size_t peer_count)
{
    memset(t, 0, sizeof(*t));
    mbedtls_ssl_init(&t->ssl);
    mbedtls_ssl_config_init(&t->config);
    mbedtls_x509_crt_init(&t->cert);
    mbedtls_pk_init(&t->key);
    t->peers = peers;
    t->peer_count = peer_count;

    if (psa_crypto_init() != PSA_SUCCESS || mbedtls_x509_crt_parse_der(&t->cert, cert, cert_len) != 0 ||
        mbedtls_pk_parse_key(&t->key, key, key_len, NULL, 0) != 0 ||
        mbedtls_ssl_config_defaults(&t->config, MBEDTLS_SSL_IS_SERVER, MBEDTLS_SSL_TRANSPORT_STREAM,
                                    MBEDTLS_SSL_PRESET_DEFAULT) != 0 ||
        mbedtls_ssl_conf_own_cert(&t->config, &t->cert, &t->key) != 0) {
        nxb_tls_exit(t);
        return false;
    }
    mbedtls_ssl_conf_authmode(&t->config, MBEDTLS_SSL_VERIFY_REQUIRED);
    mbedtls_ssl_conf_verify(&t->config, verify, t);
    // The library refuses to verify anything without an authority. Being signed
    // by this one makes no difference, as verify decides.
    mbedtls_ssl_conf_ca_chain(&t->config, &t->cert, NULL);
    return true;
}

void nxb_tls_exit(NxbTls *t)
{
    mbedtls_ssl_free(&t->ssl);
    mbedtls_ssl_config_free(&t->config);
    mbedtls_x509_crt_free(&t->cert);
    mbedtls_pk_free(&t->key);
}

static bool stream_recv(void *ctx, void *buf, size_t len)
{
    NxbTls *t = ctx;
    for (size_t done = 0; done < len;) {
        int n = mbedtls_ssl_read(&t->ssl, (unsigned char *)buf + done, len - done);
        if (n <= 0)
            return false;
        done += (size_t)n;
    }
    return true;
}

static bool stream_send(void *ctx, const void *buf, size_t len)
{
    NxbTls *t = ctx;
    for (size_t done = 0; done < len;) {
        int n = mbedtls_ssl_write(&t->ssl, (const unsigned char *)buf + done, len - done);
        if (n <= 0)
            return false;
        done += (size_t)n;
    }
    return true;
}

bool nxb_tls_accept(NxbTls *t, const NxbSocket *socket, NxbStream *out)
{
    t->socket = socket;
    if (mbedtls_ssl_setup(&t->ssl, &t->config) != 0)
        return false;
    mbedtls_ssl_set_bio(&t->ssl, t, raw_send, raw_recv, NULL);
    if (mbedtls_ssl_handshake(&t->ssl) != 0)
        return false;
    // Already ensured by the settings above, but everything depends on it.
    const mbedtls_x509_crt *peer = mbedtls_ssl_get_peer_cert(&t->ssl);
    if (mbedtls_ssl_get_verify_result(&t->ssl) != 0 || peer == NULL || !is_paired(t, peer))
        return false;
    *out = (NxbStream){t, stream_recv, stream_send};
    return true;
}

void nxb_tls_close(NxbTls *t)
{
    mbedtls_ssl_free(&t->ssl);
    mbedtls_ssl_init(&t->ssl);
    t->socket = NULL;
}
