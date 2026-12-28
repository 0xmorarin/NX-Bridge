#include <string.h>

#include "nxb_saves.h"

typedef struct {
    const char *p;
    size_t n;
} Text;

static Text trim(Text t)
{
    while (t.n > 0 && (*t.p == ' ' || *t.p == '\t'))
        t.p++, t.n--;
    while (t.n > 0 && (t.p[t.n - 1] == ' ' || t.p[t.n - 1] == '\t' || t.p[t.n - 1] == '\r'))
        t.n--;
    return t;
}

static bool is(Text t, const char *word)
{
    return t.n == strlen(word) && memcmp(t.p, word, t.n) == 0;
}

static bool parse_hex(Text t, uint32_t *out)
{
    if (t.n > 2 && t.p[0] == '0' && (t.p[1] == 'x' || t.p[1] == 'X'))
        t.p += 2, t.n -= 2;
    if (t.n == 0 || t.n > 8)
        return false;
    *out = 0;
    for (size_t i = 0; i < t.n; i++) {
        char c = t.p[i];
        uint32_t digit;
        if (c >= '0' && c <= '9')
            digit = (uint32_t)(c - '0');
        else if (c >= 'a' && c <= 'f')
            digit = (uint32_t)(c - 'a') + 10;
        else if (c >= 'A' && c <= 'F')
            digit = (uint32_t)(c - 'A') + 10;
        else
            return false;
        *out = *out << 4 | digit;
    }
    return true;
}

bool nxb_emummc_id(const char *text, size_t len, uint32_t *id)
{
    const char *end = text + len;
    bool in_section = false, enabled = false, valid = true;

    *id = 0; // What a missing id means.
    while (text < end) {
        const char *stop = memchr(text, '\n', (size_t)(end - text));
        if (stop == NULL)
            stop = end;
        Text line = trim((Text){text, (size_t)(stop - text)});
        text = stop == end ? end : stop + 1;
        if (line.n > 0 && line.p[0] == '[') {
            in_section = is(line, "[emummc]");
            continue;
        }
        const char *equals = line.n > 0 ? memchr(line.p, '=', line.n) : NULL;
        if (!in_section || equals == NULL)
            continue;
        Text key = trim((Text){line.p, (size_t)(equals - line.p)});
        Text value = trim((Text){equals + 1, line.n - (size_t)(equals - line.p) - 1});
        if (is(key, "enabled"))
            enabled = value.n > 0 && value.p[0] != '0';
        else if (is(key, "id"))
            valid = parse_hex(value, id);
    }
    return enabled && valid;
}
