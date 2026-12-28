#pragma once
#include <stdbool.h>
#include <stddef.h>

// Longest accepted path in bytes, without the terminator (FS_MAX_PATH - 1).
#define NXB_PATH_MAX 0x300
// Longest accepted name in UTF-16 units (FAT32 and exFAT limit).
#define NXB_NAME_MAX_UTF16 255

typedef enum {
    NxbPath_Ok = 0,
    NxbPath_Empty,
    NxbPath_TooLong,
    NxbPath_NotAbsolute,
    NxbPath_EmptyName,
    NxbPath_DotName,
    NxbPath_NameTooLong,
    NxbPath_BadCharacter,
    NxbPath_BadTrailing,
    NxbPath_BadUtf8,
} NxbPathResult;

// Checks a path received from a peer. The path is len bytes and need not be
// terminated. It is accepted only in one canonical form, "/" or "/a/b", so it
// never needs rewriting before use.
NxbPathResult nxb_path_check(const char *path, size_t len);

// True for "/" itself. The path must already have passed nxb_path_check.
bool nxb_path_is_root(const char *path, size_t len);

// True for NX Bridge's own working directory and everything in it. The path
// must already have passed nxb_path_check.
bool nxb_path_is_internal(const char *path, size_t len);
