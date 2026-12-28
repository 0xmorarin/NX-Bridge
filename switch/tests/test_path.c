#include "nxb_path.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures;

#define CHECK(cond)                                              \
    do {                                                         \
        if (!(cond)) {                                           \
            printf("FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); \
            failures++;                                          \
        }                                                        \
    } while (0)

// Copies into an exact-size heap block so ASan catches any overread.
static NxbPathResult check_n(const char *s, size_t len)
{
    char *copy = malloc(len ? len : 1);
    memcpy(copy, s, len);
    NxbPathResult r = nxb_path_check(copy, len);
    if (r == NxbPath_Ok) {
        nxb_path_is_root(copy, len);
        nxb_path_is_internal(copy, len);
    }
    free(copy);
    return r;
}

static NxbPathResult check(const char *s) { return check_n(s, strlen(s)); }
static bool internal(const char *s) { return nxb_path_is_internal(s, strlen(s)); }

int main(void)
{
    CHECK(check("/") == NxbPath_Ok);
    CHECK(check("/switch/app.nro") == NxbPath_Ok);
    CHECK(check("/セーブ/データ 1.bin") == NxbPath_Ok);
    CHECK(check("/a..b/...c") == NxbPath_Ok);

    CHECK(check("") == NxbPath_Empty);
    CHECK(check("switch") == NxbPath_NotAbsolute);
    CHECK(check("sdmc:/switch") == NxbPath_NotAbsolute);
    CHECK(check("//a") == NxbPath_EmptyName);
    CHECK(check("/a/") == NxbPath_EmptyName);
    CHECK(check("/..") == NxbPath_DotName);
    CHECK(check("/a/../b") == NxbPath_DotName);
    CHECK(check("/a/./b") == NxbPath_DotName);
    CHECK(check("/a\\..\\b") == NxbPath_BadCharacter);
    CHECK(check("/a:b") == NxbPath_BadCharacter);
    CHECK(check("/a\nb") == NxbPath_BadCharacter);
    CHECK(check_n("/a\0b", 4) == NxbPath_BadCharacter);
    CHECK(check("/a.") == NxbPath_BadTrailing);
    CHECK(check("/a /b") == NxbPath_BadTrailing);

    CHECK(check("/\xC0\xAE\xC0\xAE") == NxbPath_BadUtf8);
    CHECK(check("/\xED\xA0\x80") == NxbPath_BadUtf8);
    CHECK(check("/\xF4\x90\x80\x80") == NxbPath_BadUtf8);
    CHECK(check("/a\xE3\x81") == NxbPath_BadUtf8);
    CHECK(check("/\x80") == NxbPath_BadUtf8);

    char buf[NXB_PATH_MAX + 2];
    memset(buf, 'a', sizeof(buf));
    buf[0] = '/';
    CHECK(check_n(buf, 256) == NxbPath_Ok);
    CHECK(check_n(buf, 257) == NxbPath_NameTooLong);
    for (size_t i = 0; i < sizeof(buf); i += 200)
        buf[i] = '/';
    CHECK(check_n(buf, NXB_PATH_MAX) == NxbPath_Ok);
    CHECK(check_n(buf, NXB_PATH_MAX + 1) == NxbPath_TooLong);

    CHECK(nxb_path_is_root("/", 1));
    CHECK(!nxb_path_is_root("/a", 2));
    CHECK(internal("/.nxbridge"));
    CHECK(internal("/.NXBridge/trash/x"));
    CHECK(internal("/.nxbr\xC4\xB1" "dge/x"));
    CHECK(!internal("/.nxbridge2"));
    CHECK(!internal("/.nxbridg"));
    CHECK(!internal("/a/.nxbridge"));
    CHECK(!internal("/"));

    // Random input must never crash, and accepted paths must hold no traversal.
    srand(1);
    static const char alphabet[] = "/.\\ab: \xE3\x81\x82\xC4\xB1";
    for (int n = 0; n < 500000; n++) {
        char r[24];
        size_t len = (size_t)rand() % sizeof(r);
        for (size_t i = 0; i < len; i++)
            r[i] = rand() % 8 ? alphabet[(size_t)rand() % (sizeof(alphabet) - 1)] : (char)rand();
        if (check_n(r, len) == NxbPath_Ok) {
            char z[26];
            memcpy(z, r, len);
            z[len] = '/';
            z[len + 1] = 0;
            CHECK(strlen(z) == len + 1);
            CHECK(strstr(z, "/../") == NULL && strstr(z, "/./") == NULL);
        }
    }

    if (failures == 0)
        printf("all path tests passed\n");
    return failures ? 1 : 0;
}
