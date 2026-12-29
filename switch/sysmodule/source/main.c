// NX Bridge system module.
//
// Runs in the background, lets paired computers read the SD card, and records a
// small lifecycle log there. It changes no other files. Without pairing data it
// opens no network port. It has no right to read saves, and asks another module
// for them if that is installed.
#include <malloc.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <stdio.h>
#include <string.h>
#include <switch.h>
#include <sys/socket.h>

#include "net.h"
#include "saves.h"
#include "sd.h"

// About 0x4D000 of this is shared with the network service, and a connection
// needs up to 0x8000.
#define INNER_HEAP_SIZE 0x68000
// Files in the internal directory cannot be read over the network.
#define CERT_PATH NXB_INTERNAL_DIR "/console.crt"
#define KEY_PATH NXB_INTERNAL_DIR "/console.key"
#define PEERS_PATH NXB_INTERNAL_DIR "/paired.bin"
#define MAX_PEERS 8
#define LOGIN_SECONDS 20
#define IDLE_SECONDS 60
#define LOG_DIR_PARENT "/config"
#define LOG_DIR "/config/nx-bridge"
#define LOG_PATH "/config/nx-bridge/lifecycle.log"
#define LOG_MAX_BYTES (256 * 1024)
#define POLL_SECONDS 5
#define HEARTBEAT_SECONDS 600
// Connections that sent this much are logged with the time spent on each part.
#define LOG_TRANSFER_BYTES (20 * 1024 * 1024)
#define LOG_TRANSFERS 20
// The same for saves, at most this often.
#define LOG_SAVES_SECONDS 60
#define LOG_SAVES 100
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
    FsFileSystem *sd = sd_get();
    FsFile file;
    s64 size = 0;

    if (sd == NULL)
        return MAKERESULT(Module_Libnx, LibnxError_NotInitialized);

    // These fail harmlessly when the entry already exists.
    fsFsCreateDirectory(sd, LOG_DIR_PARENT);
    fsFsCreateDirectory(sd, LOG_DIR);
    fsFsCreateFile(sd, LOG_PATH, 0, 0);

    Result rc = fsFsOpenFile(sd, LOG_PATH, FsOpenMode_Write | FsOpenMode_Append, &file);
    if (R_SUCCEEDED(rc)) {
        rc = fsFileGetSize(&file, &size);
        if (R_SUCCEEDED(rc) && size + (s64)len <= LOG_MAX_BYTES)
            rc = fsFileWrite(&file, size, text, len, FsWriteOption_Flush);
        fsFileClose(&file);
    }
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

static void log_line(const char *line, int n, size_t size)
{
    if (n <= 0 || (size_t)n >= size || R_FAILED(log_append(line, (size_t)n)))
        g_log_failures++;
}

static void log_event(const char *event, u64 uptime_s, u64 value)
{
    char line[320];
    struct mallinfo heap = mallinfo();
    u32 hos = hosversionGet();
    int n = snprintf(line, sizeof(line),
                     "event=%s uptime_s=%lu value=%lu mem_used=%lu mem_total=%lu heap_used=%lu heap_peak=%lu hos=%u.%u.%u log_failures=%u version=" NXB_VERSION "\n",
                     event, uptime_s, value,
                     process_info(InfoType_UsedMemorySize), process_info(InfoType_TotalMemorySize),
                     (u64)heap.uordblks, (u64)heap.arena,
                     HOSVER_MAJOR(hos), HOSVER_MINOR(hos), HOSVER_MICRO(hos), g_log_failures);
    log_line(line, n, sizeof(line));
}

static u64 to_ms(u64 ticks)
{
    return armTicksToNs(ticks) / 1000000;
}

// Shows what limits the speed. The rest of busy_ms is mostly encryption. If
// wait_ms is most of send_ms, it is the network. No more than the smallest of
// cwnd, window and sndbuf can be on the way during each rtt_us.
static void log_transfer(const NetConnection *c, u64 ticks)
{
    static unsigned count;
    char line[384];
    struct tcp_info info = {0};
    socklen_t info_len = sizeof(info);
    int sndbuf = 0;
    socklen_t sndbuf_len = sizeof(sndbuf);

    if (c->sent < LOG_TRANSFER_BYTES || count++ >= LOG_TRANSFERS)
        return;
    // They stay 0 if the system does not tell.
    getsockopt(c->fd, IPPROTO_TCP, TCP_INFO, &info, &info_len);
    getsockopt(c->fd, SOL_SOCKET, SO_SNDBUF, &sndbuf, &sndbuf_len);
    int n = snprintf(line, sizeof(line),
                     "event=transfer sent=%lu busy_ms=%lu read_ms=%lu stat_ms=%lu hash_ms=%lu send_ms=%lu sends=%lu send_waits=%lu "
                     "wait_ms=%lu rtt_us=%u cwnd=%u window=%u resent=%u sndbuf=%d\n",
                     c->sent, to_ms(ticks - c->recv_ticks), to_ms(g_sd_times.read), to_ms(g_sd_times.stat),
                     to_ms(g_sd_times.hash), to_ms(c->send_ticks), c->sends, c->send_waits, to_ms(c->wait_ticks),
                     (unsigned)info.tcpi_rtt, (unsigned)info.tcpi_snd_cwnd, (unsigned)info.tcpi_snd_wnd,
                     (unsigned)info.tcpi_snd_rexmitpack, sndbuf);
    log_line(line, n, sizeof(line));
}

static void log_saves(u64 uptime_s)
{
    static unsigned count;
    static u64 last;
    char line[256];
    SavesTimes t = g_saves_times;

    if (t.opens + t.others + t.failures == 0 || uptime_s - last < LOG_SAVES_SECONDS || count >= LOG_SAVES)
        return;
    count++;
    last = uptime_s;
    g_saves_times = (SavesTimes){0};
    int n = snprintf(line, sizeof(line),
                     "event=saves uptime_s=%lu opens=%lu open_ms=%lu longest_open_ms=%lu others=%lu other_ms=%lu "
                     "longest_other_ms=%lu failures=%lu\n",
                     uptime_s, t.opens, to_ms(t.open), to_ms(t.longest_open), t.others, to_ms(t.other),
                     to_ms(t.longest_other), t.failures);
    log_line(line, n, sizeof(line));
}

u64 now_seconds(void)
{
    return armTicksToNs(armGetSystemTick()) / 1000000000UL;
}

static u64 g_start;
static u64 g_previous;
static u64 g_heartbeat;
static u64 g_connections;

void on_tick(void)
{
    u64 now = now_seconds();
    u64 elapsed = now - g_previous;
    g_previous = now;
    if (elapsed >= POLL_SECONDS + GAP_SECONDS) {
        log_event("gap", now - g_start, elapsed);
        net_reset();
    }
    if (now - g_heartbeat >= HEARTBEAT_SECONDS) {
        g_heartbeat = now;
        log_event("heartbeat", now - g_start, g_connections);
    }
    log_saves(now - g_start);
}

bool nxb_random(void *buf, size_t len)
{
    randomGet(buf, len);
    return true;
}

static void idle(void)
{
    svcSleepThread(POLL_SECONDS * 1000000000LL);
    on_tick();
}

// Loads what was stored when the console was paired. Returns false if it is not
// paired or the files are damaged.
static bool load_pairing(NxbTls *tls)
{
    static uint8_t peers[MAX_PEERS][NXB_DIGEST_LEN];
    static uint8_t cert[1024];
    static uint8_t key[512];

    size_t cert_len = sd_load(CERT_PATH, cert, sizeof(cert));
    size_t key_len = sd_load(KEY_PATH, key, sizeof(key));
    size_t peers_len = sd_load(PEERS_PATH, peers, sizeof(peers));
    bool ok = cert_len != 0 && key_len != 0 && peers_len != 0 && peers_len % NXB_DIGEST_LEN == 0 &&
              nxb_tls_init(tls, cert, cert_len, key, key_len, (const uint8_t (*)[NXB_DIGEST_LEN])peers,
                           peers_len / NXB_DIGEST_LEN);
    explicit_bzero(key, sizeof(key));
    return ok;
}

static void serve(NxbTls *tls, NxbServer *server)
{
    NetConnection connection;
    NxbStream stream;

    if (!net_accept(&connection, LOGIN_SECONDS))
        return;
    NxbSocket socket = net_socket(&connection);
    if (nxb_tls_accept(tls, &socket, &stream)) {
        net_trust(&connection, IDLE_SECONDS);
        // Only the first few, so that the log is not filled up.
        if (g_connections++ < 5)
            log_event("connected", now_seconds() - g_start, g_connections);
        g_sd_times = (SdTimes){0};
        connection.recv_ticks = connection.send_ticks = connection.wait_ticks = 0;
        u64 start = armGetSystemTick();
        nxb_server_run(server, &stream);
        log_transfer(&connection, armGetSystemTick() - start);
    }
    nxb_tls_close(tls);
    net_close(&connection);
}

int main(int argc, char *argv[])
{
    static NxbServer server;
    static NxbTls tls;

    (void)argc;
    (void)argv;
    if (!g_fs_ready)
        return 0;

    g_start = g_previous = g_heartbeat = now_seconds();
    log_event("start", 0, 0);

    if (!load_pairing(&tls)) {
        log_event("not_paired", now_seconds() - g_start, 0);
        for (;;)
            idle();
    }
    while (!net_init())
        idle();
#ifdef NXB_SD_WRITE
    static NxbPlatform platform;
    platform = SD_PLATFORM;
    // The server refuses every change without this.
    if (!sd_may_change())
        platform.temp_create = NULL;
    log_event("changes", now_seconds() - g_start, platform.temp_create != NULL);
    nxb_server_init(&server, &platform, randomGet64());
#else
    nxb_server_init(&server, &SD_PLATFORM, randomGet64());
#endif
    saves_init();
    server.saves = &SAVES_PORT;
#ifdef NXB_RESTORE
    server.restore = &RESTORE_PORT;
#endif
    log_event("ready", now_seconds() - g_start, NET_PORT);
    for (;;) {
        serve(&tls, &server);
        on_tick();
    }
}
