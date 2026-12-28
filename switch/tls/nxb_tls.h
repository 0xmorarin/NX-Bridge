#pragma once
#include <mbedtls/pk.h>
#include <mbedtls/ssl.h>
#include <mbedtls/x509_crt.h>

#include "nxb_server.h"

// Encrypted connections from paired computers.
//
// Both sides show a self-signed certificate, and each knows the other's by its
// SHA-256 fingerprint, exchanged when they were paired. Certificate dates are
// ignored, as the console's clock may be wrong.

// A plain connection. Both functions wait, and return how many bytes were
// transferred, at least 1, or 0 or less once the connection is of no more use.
//
// Until nxb_tls_accept returns, the peer can be anyone. The functions must give
// up after a fixed time in total, or a stranger could occupy the console.
typedef struct {
    void *ctx;
    int (*recv)(void *ctx, void *buf, size_t len);
    int (*send)(void *ctx, const void *buf, size_t len);
} NxbSocket;

typedef struct {
    mbedtls_ssl_config config;
    mbedtls_x509_crt cert;
    mbedtls_pk_context key;
    const uint8_t (*peers)[NXB_DIGEST_LEN];
    size_t peer_count;
    // The current connection.
    mbedtls_ssl_context ssl;
    const NxbSocket *socket;
} NxbTls;

// Fills buf with random bytes that nobody can predict. Provided by the system
// this runs on. Returns false on failure.
bool nxb_random(void *buf, size_t len);

// Takes the console's certificate (DER) and its key (PKCS #8, DER), and the
// fingerprints of the computers that may connect. peers must stay valid, and
// must not change during nxb_tls_accept. Returns false on failure.
bool nxb_tls_init(NxbTls *t, const uint8_t *cert, size_t cert_len, const uint8_t *key, size_t key_len,
                  const uint8_t (*peers)[NXB_DIGEST_LEN], size_t peer_count);
void nxb_tls_exit(NxbTls *t);

// Returns true, and the encrypted connection in out, only if the peer has
// proved to be a paired computer. nxb_tls_close must follow in either case.
bool nxb_tls_accept(NxbTls *t, const NxbSocket *socket, NxbStream *out);
void nxb_tls_close(NxbTls *t);
