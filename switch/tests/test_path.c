#include "nxb_path.h"

#include <stdint.h>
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
    CHECK(nxb_path_is_system("/Nintendo", 9));
    CHECK(nxb_path_is_system("/nintendo/Contents/x", 20));
    CHECK(nxb_path_is_system("/emuMMC/RAW1", 12));
    CHECK(!nxb_path_is_system("/", 1));
    CHECK(nxb_path_is_system("/config/nx-bridge", 17));
    CHECK(nxb_path_is_system("/Config/NX-Bridge/lifecycle.log", 31));
    CHECK(nxb_path_is_system("/config/NX-BRI~1/x", 18));
    CHECK(!nxb_path_is_system("/config", 7));
    CHECK(!nxb_path_is_system("/config/other/nx-bridge", 23));
    CHECK(!nxb_path_is_system("/a/nx-bridge", 12));
    CHECK(nxb_path_is_startup("/config", 7));
    CHECK(!nxb_path_is_startup("/config/other", 13));
    CHECK(!nxb_path_is_system("/a/Nintendo", 11));
    CHECK(!nxb_path_is_system("/Nintendo2", 10));
    CHECK(nxb_path_is_startup("/Atmosphere", 11));
    CHECK(nxb_path_is_startup("/ATMOSP~1", 9));
    static const char *const needed[] = {
        "/atmosphere/package3", "/Atmosphere/PACKAGE3", "/atmosphere/stratosphere.romfs", "/ATMOSP~1/STRATO~1.ROM",
        "/atmosphere/reboot_payload.bin", "/atmosphere/REBOOT~1.BIN", "/bootloader", "/bootloader/hekate_ipl.ini",
        "/BOOTLO~1/sys", "/payload.bin", "/boot.dat", "/boot.ini", "/exosphere.ini", "/EXOSPH~1.INI",
        "/atmosphere/contents/42004E5842524700", "/atmosphere/contents/42004e5842524700/exefs.nsp",
        "/atmosph\xC3\xA9re/package3", "/atmosphere/p\xC4\x81" "ckage3", "/\xEF\xBD\x82oot.dat",
    };
    for (size_t i = 0; i < sizeof(needed) / sizeof(needed[0]); i++)
        CHECK(nxb_path_is_system(needed[i], strlen(needed[i])));
    static const char *const free_to_change[] = {
        "/atmosphere", "/atmosphere/package3.bak", "/atmosphere/contents", "/atmosphere/contents/0100000000001000",
        "/atmosphere/config/system_settings.ini", "/atmosphere/hosts/default.txt", "/a/package3", "/package3",
        "/boot", "/switch/boot.dat", "/contents/42004e5842524700",
    };
    for (size_t i = 0; i < sizeof(free_to_change) / sizeof(free_to_change[0]); i++)
        CHECK(!nxb_path_is_system(free_to_change[i], strlen(free_to_change[i])));
    CHECK(nxb_path_is_startup("/atmosphere/Contents", 20));
    CHECK(!nxb_path_is_startup("/atmosphere/contents/0100000000001000", 37));
    CHECK(!nxb_path_is_startup("/atmosphere/hosts", 17));
    CHECK(!nxb_path_is_startup("/", 1));
    CHECK(internal(NXB_INTERNAL_DIR));
    CHECK(internal("/NXBridge/trash/x"));
    CHECK(internal("/nxbr\xC4\xB1" "dge/x"));
    CHECK(internal("/NXBR\xC4\xB0" "DGE"));
    CHECK(internal("/\xEF\xBC\xAE\xEF\xBC\xB8" "bridge"));
    CHECK(internal("/NXBRID~1"));
    CHECK(internal("/nx1a2b~1/x"));
    CHECK(internal("/nxbridge~1"));
    CHECK(internal("/nx\xEF\xBD\x9E" "1"));
    CHECK(!internal("/nxbridge2"));
    CHECK(!internal("/nxbridge.txt"));
    CHECK(!internal("/nxbridg"));
    CHECK(!internal("/nx"));
    CHECK(!internal("/n"));
    CHECK(!internal("/FOO~1"));
    CHECK(!internal("/a/nxbridge"));
    CHECK(!internal("/config/nx-bridge/lifecycle.log"));
    CHECK(!internal("/"));

    CHECK(internal("/nxbridg\xC3\xA9"));
    CHECK(internal("/\xC5\x84xbridge"));
    CHECK(internal("/nx\xCB\x9C" "1"));
    CHECK(!internal("/\xE3\x82\xBB\xE3\x83\xBC\xE3\x83\x96"));
    CHECK(!internal("/\xD0\x94\xD0\xBE\xD0\xBA\xD1\x83\xD0\xBC\xD0\xB5\xD0\xBD\xD1\x82"));
    CHECK(!internal("/nx\xE3\x83\xA1\xE3\x83\xA2"));

    // Replace each letter with every other character in turn. ASCII matches
    // only as the letter itself; everything else must be treated as a match.
    static const char plain[] = NXB_INTERNAL_DIR;
    for (size_t at = 1; at < sizeof(plain) - 1; at++) {
        int matches = 0;
        for (uint32_t cp = 0x20; cp <= 0xFFFF; cp++) {
            char v[16];
            size_t n = at;
            memcpy(v, plain, at);
            if (cp < 0x80) {
                v[n++] = (char)cp;
            } else if (cp < 0x800) {
                v[n++] = (char)(0xC0 | cp >> 6);
                v[n++] = (char)(0x80 | (cp & 0x3F));
            } else {
                v[n++] = (char)(0xE0 | cp >> 12);
                v[n++] = (char)(0x80 | (cp >> 6 & 0x3F));
                v[n++] = (char)(0x80 | (cp & 0x3F));
            }
            memcpy(v + n, plain + at + 1, sizeof(plain) - 2 - at);
            n += sizeof(plain) - 2 - at;
            if (nxb_path_check(v, n) != NxbPath_Ok || cp == '~')
                continue;
            if (cp >= 0x80)
                CHECK(nxb_path_is_internal(v, n));
            else if (nxb_path_is_internal(v, n))
                matches++;
        }
        CHECK(matches == 2);
    }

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
