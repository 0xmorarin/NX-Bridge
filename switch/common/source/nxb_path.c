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

bool nxb_path_is_internal(const char *path, size_t len)
{
    static const char internal[] = ".nxbridge";
    size_t i = 1;

    for (size_t k = 0; k < sizeof(internal) - 1; k++) {
        if (i >= len)
            return false;
        unsigned char c = (unsigned char)path[i];
        // U+0131 upper-cases to 'I', so the file system may treat it as 'i'.
        if (internal[k] == 'i' && c == 0xC4 && i + 1 < len && (unsigned char)path[i + 1] == 0xB1) {
            i += 2;
            continue;
        }
        if (c >= 'A' && c <= 'Z')
            c = (unsigned char)(c - 'A' + 'a');
        if (c != (unsigned char)internal[k])
            return false;
        i++;
    }
    return i == len || path[i] == '/';
}
