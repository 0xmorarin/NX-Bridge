#include "nxb_path.h"

#include <stdint.h>
#include <string.h>

// Decodes one code point. Returns its length in bytes, or 0 if invalid.
static size_t decode_utf8(const unsigned char *s, size_t len, uint32_t *out)
{
    static const uint32_t min_value[5] = {0, 0, 0x80, 0x800, 0x10000};
    size_t n;
    uint32_t cp;

    if (s[0] < 0x80) {
        *out = s[0];
        return 1;
    }
    if ((s[0] & 0xE0) == 0xC0) {
        n = 2;
        cp = s[0] & 0x1F;
    } else if ((s[0] & 0xF0) == 0xE0) {
        n = 3;
        cp = s[0] & 0x0F;
    } else if ((s[0] & 0xF8) == 0xF0) {
        n = 4;
        cp = s[0] & 0x07;
    } else {
        return 0;
    }
    if (n > len)
        return 0;
    for (size_t i = 1; i < n; i++) {
        if ((s[i] & 0xC0) != 0x80)
            return 0;
        cp = (cp << 6) | (s[i] & 0x3F);
    }
    if (cp < min_value[n] || cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF))
        return 0;
    *out = cp;
    return n;
}

static NxbPathResult check_name(const char *name, size_t len)
{
    size_t utf16 = 0;

    if (len == 0)
        return NxbPath_EmptyName;
    if ((len == 1 && name[0] == '.') || (len == 2 && name[0] == '.' && name[1] == '.'))
        return NxbPath_DotName;

    for (size_t i = 0; i < len;) {
        uint32_t cp;
        size_t n = decode_utf8((const unsigned char *)name + i, len - i, &cp);
        if (n == 0)
            return NxbPath_BadUtf8;
        if (cp < 0x20 || cp == 0x7F || (cp < 0x80 && strchr("\\:*?\"<>|", (int)cp) != NULL))
            return NxbPath_BadCharacter;
        utf16 += cp >= 0x10000 ? 2 : 1;
        i += n;
    }
    if (utf16 > NXB_NAME_MAX_UTF16)
        return NxbPath_NameTooLong;
    // Windows drops these, which would make two names refer to one file.
    if (name[len - 1] == '.' || name[len - 1] == ' ')
        return NxbPath_BadTrailing;
    return NxbPath_Ok;
}

NxbPathResult nxb_path_check(const char *path, size_t len)
{
    if (len == 0)
        return NxbPath_Empty;
    if (len > NXB_PATH_MAX)
        return NxbPath_TooLong;
    if (path[0] != '/')
        return NxbPath_NotAbsolute;
    if (len == 1)
        return NxbPath_Ok;

    size_t start = 1;
    for (size_t i = 1; i <= len; i++) {
        if (i == len || path[i] == '/') {
            NxbPathResult r = check_name(path + start, i - start);
            if (r != NxbPath_Ok)
                return r;
            start = i + 1;
        }
    }
    return NxbPath_Ok;
}

bool nxb_path_is_root(const char *path, size_t len)
{
    return len == 1 && path[0] == '/';
}

// Reduces a character to lower-case ASCII where that is unambiguous.
static uint32_t fold(uint32_t cp)
{
    if (cp >= 0xFF01 && cp <= 0xFF5E) // Full-width forms.
        cp -= 0xFEE0;
    if (cp == 0x2DC || cp == 0x303 || cp == 0x223C) // Other tildes.
        return '~';
    if (cp >= 'A' && cp <= 'Z')
        return cp - 'A' + 'a';
    return cp;
}

// Whether the first name in a path is name, which is in lower case, or anything
// the file system might treat as the same.
static bool starts_with(const char *path, size_t len, const char *name)
{
    const size_t name_len = strlen(name);
    size_t count = 0;
    size_t exact = 0;
    bool same = true;
    bool prefix = true;
    bool tilde = false;

    for (size_t i = 1; i < len && path[i] != '/'; count++) {
        uint32_t raw;
        size_t n = decode_utf8((const unsigned char *)path + i, len - i, &raw);
        if (n == 0)
            return true; // Not a checked path; assume the worst.
        i += n;
        uint32_t cp = fold(raw);
        if (cp == '~')
            tilde = true;
        if (count < name_len && cp == (uint32_t)name[count]) {
            exact++;
            continue;
        }
        if (count < 2)
            prefix = false;
        // Case mapping and code page conversion can turn an accented letter
        // into a plain one, and which ones do depends on the system. So any
        // other non-ASCII character counts as a possible match.
        if (raw < 0x80 || count >= name_len)
            same = false;
    }
    // Names mostly in another script are not lookalikes. Short names look
    // like "NXBRID~1" or "NX1A2B~1".
    return (same && count == name_len && exact >= name_len / 2) || (prefix && count > 2 && tilde);
}

bool nxb_path_is_internal(const char *path, size_t len)
{
    return starts_with(path, len, NXB_INTERNAL_NAME);
}

// Whether path is one of names, or in it. Names have no / in front.
static bool is_in(const char *path, size_t len, const char *const *names, size_t count)
{
    for (size_t i = 0; i < count; i++) {
        const char *at = path, *end = path + len, *name = names[i];
        while (at != NULL && at < end) {
            char part[32];
            size_t n = strcspn(name, "/");
            memcpy(part, name, n);
            part[n] = '\0';
            if (!starts_with(at, (size_t)(end - at), part))
                break;
            if (name[n] == '\0')
                return true;
            name += n + 1;
            at = memchr(at + 1, '/', (size_t)(end - at) - 1);
        }
    }
    return false;
}

bool nxb_path_is_system(const char *path, size_t len)
{
    // Names must be shorter than 32 bytes.
    static const char *const names[] = {
        "nintendo",
        "emummc",
        // What the console starts from. If power was lost while one of these is
        // replaced, NX Bridge would not start either, and could not undo it.
        "atmosphere/package3",
        "atmosphere/stratosphere.romfs",
        "atmosphere/reboot_payload.bin",
        "bootloader",
        "payload.bin",
        "boot.dat",
        "boot.ini",
        "exosphere.ini",
        // NX Bridge itself.
        "atmosphere/contents/42004e5842524700",
        "config/nx-bridge",
    };
    return is_in(path, len, names, sizeof(names) / sizeof(names[0]));
}

bool nxb_path_is_startup(const char *path, size_t len)
{
    static const char *const names[] = {"atmosphere", "atmosphere/contents", "config"};
    size_t depth = 0;
    for (size_t i = 0; i < len; i++)
        depth += path[i] == '/';
    return (depth == 1 && (is_in(path, len, &names[0], 1) || is_in(path, len, &names[2], 1))) ||
           (depth == 2 && is_in(path, len, &names[1], 1));
}
