#pragma once
#include <stddef.h>

typedef struct {
    void *ctx;
    int (*recv)(void *ctx, void *buf, size_t len);
    int (*send)(void *ctx, const void *buf, size_t len);
} NxbSocket;
