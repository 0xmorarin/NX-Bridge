// NX Bridge system module.
//
// Runs in the background and records a small lifecycle log on the SD card.
// It opens no network ports and changes no other files.
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <switch.h>

#define INNER_HEAP_SIZE 0x8000
#define LOG_DIR_PARENT "/config"
#define LOG_DIR "/config/nx-bridge"
#define LOG_PATH "/config/nx-bridge/lifecycle.log"
#define LOG_MAX_BYTES (256 * 1024)
#define POLL_SECONDS 5
#define HEARTBEAT_SECONDS 600
// A poll that takes this much longer than requested is logged as a gap.
#define GAP_SECONDS 5

u32 __nx_applet_type = AppletType_None;
u32 __nx_fs_num_sessions = 1;

static bool g_fs_ready;

void __libnx_initheap(void)
{
    static u8 inner_heap[INNER_HEAP_SIZE];
    extern void *fake_heap_start;
    extern void *fake_heap_end;
    fake_heap_start = inner_heap;
    fake_heap_end = inner_heap + sizeof(inner_heap);
}

// Failures here leave the module idle instead of aborting: an abort in a boot
// module would stop the console from starting.
void __appInit(void)
{
    if (R_FAILED(smInitialize()))
        return;
    if (R_SUCCEEDED(setsysInitialize())) {
        SetSysFirmwareVersion fw;
        if (R_SUCCEEDED(setsysGetFirmwareVersion(&fw)))
            hosversionSet(MAKEHOSVERSION(fw.major, fw.minor, fw.micro));
        setsysExit();
    }
    g_fs_ready = R_SUCCEEDED(fsInitialize());
    smExit();
}

void __appExit(void)
{
    if (g_fs_ready)
        fsExit();
}

static Result log_append(const char *text, size_t len)
{
    FsFileSystem sd;
    FsFile file;
    s64 size = 0;

    Result rc = fsOpenSdCardFileSystem(&sd);
    if (R_FAILED(rc))
        return rc;

    // These fail harmlessly when the entry already exists.
    fsFsCreateDirectory(&sd, LOG_DIR_PARENT);
    fsFsCreateDirectory(&sd, LOG_DIR);
    fsFsCreateFile(&sd, LOG_PATH, 0, 0);

    rc = fsFsOpenFile(&sd, LOG_PATH, FsOpenMode_Write | FsOpenMode_Append, &file);
    if (R_SUCCEEDED(rc)) {
        rc = fsFileGetSize(&file, &size);
        if (R_SUCCEEDED(rc) && size + (s64)len <= LOG_MAX_BYTES)
            rc = fsFileWrite(&file, size, text, len, FsWriteOption_Flush);
        fsFileClose(&file);
    }
    fsFsClose(&sd);
    return rc;
}

static u64 process_info(InfoType type)
{
    u64 value = 0;
    if (R_FAILED(svcGetInfo(&value, type, CUR_PROCESS_HANDLE, 0)))
        return 0;
    return value;
}

static u32 g_log_failures;

static void log_event(const char *event, u64 uptime_s, u64 value)
{
    char line[192];
    u32 hos = hosversionGet();
    int n = snprintf(line, sizeof(line),
                     "event=%s uptime_s=%lu value=%lu mem_used=%lu mem_total=%lu hos=%u.%u.%u log_failures=%u\n",
                     event, uptime_s, value,
                     process_info(InfoType_UsedMemorySize), process_info(InfoType_TotalMemorySize),
                     HOSVER_MAJOR(hos), HOSVER_MINOR(hos), HOSVER_MICRO(hos), g_log_failures);
    if (n <= 0 || (size_t)n >= sizeof(line) || R_FAILED(log_append(line, (size_t)n)))
        g_log_failures++;
}

static u64 now_seconds(void)
{
    return armTicksToNs(armGetSystemTick()) / 1000000000UL;
}

int main(int argc, char *argv[])
{
    (void)argc;
    (void)argv;
    if (!g_fs_ready)
        return 0;

    u64 start = now_seconds();
    u64 previous = start;
    u64 heartbeat = start;
    log_event("start", 0, 0);

    for (;;) {
        svcSleepThread(POLL_SECONDS * 1000000000LL);
        u64 now = now_seconds();
        u64 elapsed = now - previous;
        previous = now;
        if (elapsed >= POLL_SECONDS + GAP_SECONDS)
            log_event("gap", now - start, elapsed);
        if (now - heartbeat >= HEARTBEAT_SECONDS) {
            heartbeat = now;
            log_event("heartbeat", now - start, 0);
        }
    }
}
