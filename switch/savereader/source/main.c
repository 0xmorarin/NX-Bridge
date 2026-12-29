// The part of NX Bridge that reads saves.
//
// It is apart from the one with the network connection, as the right to read
// saves is also the right to change them. This one has no network, and neither
// writes nor deletes anything.
#include <string.h>
#include <switch.h>

#include "system.h"

// The only program that is meant to connect.
#define CLIENT_PROGRAM 0x42004E5842524700
#define MODULE 380
// How long a session may be without a request, before and after the other side has
// said who it is. Nobody else can connect meanwhile. The other side comes back when
// it needs something.
#define GREETING_NS 1000000000ULL
#define IDLE_NS (NXB_READER_IDLE_MS * 1000000ULL)
#define RESULT_REFUSED MAKERESULT(MODULE, 1)

u32 __nx_applet_type = AppletType_None;
u32 __nx_fs_num_sessions = 1;

static bool g_ready;
static Handle g_port;
static Handle g_session;
static bool g_greeted;
// When the session was accepted, or had its last request.
static u64 g_last_use;
// The module that changes saves includes this file, with others of these.
#ifndef SERVICE_NAME
#define SERVICE_NAME NXB_SAVES_SERVICE
#define INIT_READER() nxb_reader_init(&g_reader, &SYSTEM_BACKEND)
#define CALL_READER(...) nxb_reader_call(&g_reader, __VA_ARGS__)
static NxbSaveReader g_reader;
#endif

void __libnx_initheap(void)
{
    static u8 inner_heap[0x1000];
    extern void *fake_heap_start;
    extern void *fake_heap_end;
    fake_heap_start = inner_heap;
    fake_heap_end = inner_heap + sizeof(inner_heap);
}

// Failures here leave the module idle instead of aborting: an abort in a boot
// module would stop the console from starting.
void __appInit(void)
{
    u64 version;

    if (R_FAILED(smInitialize()))
        return;
    bool spl_ready = R_SUCCEEDED(splInitialize());
    // Atmosphere's own item, whose low half is the version of the system.
    if (spl_ready && R_SUCCEEDED(splGetConfig((SplConfigItem)65000, &version)))
        hosversionSet(MAKEHOSVERSION((version >> 24) & 0xFF, (version >> 16) & 0xFF, (version >> 8) & 0xFF));
    system_init(spl_ready);
    if (spl_ready)
        splExit();
    g_ready = hosversionGet() != 0 && R_SUCCEEDED(pminfoInitialize()) && R_SUCCEEDED(fsInitialize()) &&
              R_SUCCEEDED(smRegisterService(&g_port, smEncodeName(SERVICE_NAME), false, 8));
    // One is used at a time. Those that ended here count until the other side
    // closes them too.
    // The connection to sm stays, as closing it would remove the service.
}

void __appExit(void)
{
}

// Otherwise the system would show an error and stop everything. Without this
// module, only the saves are missing. It does not help if the module gives up
// itself, which only libnx could do here.
void __libnx_exception_handler(ThreadExceptionDump *ctx)
{
    (void)ctx;
    svcExitProcess();
}

// How much longer the session may stay without a request.
static u64 session_time_left(void)
{
    u64 limit = g_greeted ? IDLE_NS : GREETING_NS;
    u64 since = armTicksToNs(armGetSystemTick() - g_last_use);
    return since < limit ? limit - since : 0;
}

static void end_session(void)
{
    nxb_reader_end(&g_reader);
    svcCloseHandle(g_session);
    g_session = INVALID_HANDLE;
    g_greeted = false;
}

// The system lets only programs connect that may use the service, but some may
// use all. This keeps those away that are here by mistake. It is no proof, as the
// id can be forged by a program with enough rights.
static bool is_client(u64 pid)
{
    u64 program = 0;
    return R_SUCCEEDED(pminfoGetProgramId(&program, pid)) && program == CLIENT_PROGRAM;
}

// Handles the message in the thread's buffer and puts the answer there. Returns
// false if the session has to end.
static bool handle_message(void)
{
    void *base = armGetTls();
    Result rc = RESULT_REFUSED;
    NxbSavesReply reply = {0};

    // All that is needed is taken out first, as every call to the system uses the
    // same buffer.
    HipcParsedRequest message = hipcParseRequest(base);
    HipcMetadata meta = message.meta;
    u64 pid = message.pid;
    CmifInHeader header = {0};
    HipcBufferDescriptor in = {0}, out = {0};
    // The header is aligned to 16 bytes within the data.
    if (meta.num_data_words * sizeof(u32) >= 0x10 + sizeof(header))
        memcpy(&header, cmifGetAlignedDataStart(message.data.data_words, base), sizeof(header));
    bool has_buffers = meta.num_send_buffers == 1 && meta.num_recv_buffers == 1 && meta.num_exch_buffers == 0;
    if (has_buffers) {
        in = message.data.send_buffers[0];
        out = message.data.recv_buffers[0];
    }
    if (meta.type != CmifCommandType_Request || meta.num_copy_handles != 0 || meta.num_move_handles != 0) {
        // Handles that nobody asked for must not pile up.
        for (u32 i = 0; i < meta.num_copy_handles; i++)
            svcCloseHandle(message.data.copy_handles[i]);
        for (u32 i = 0; i < meta.num_move_handles; i++)
            svcCloseHandle(message.data.move_handles[i]);
        return false;
    }

    if (!g_greeted)
        g_greeted = meta.send_pid && is_client(pid);
    if (!g_greeted)
        return false;
    if (has_buffers && header.magic == CMIF_IN_HEADER_MAGIC && header.command_id == 0) {
        CALL_READER(hipcGetBufferAddress(&in), hipcGetBufferSize(&in), hipcGetBufferAddress(&out),
                    hipcGetBufferSize(&out), &reply);
        rc = 0;
    }

    HipcRequest answer = hipcMakeRequestInline(
        base, .type = CmifCommandType_Invalid,
        .num_data_words = (0x10 + sizeof(CmifOutHeader) + sizeof(reply)) / sizeof(u32));
    CmifOutHeader *out_header = cmifGetAlignedDataStart(answer.data_words, base);
    *out_header = (CmifOutHeader){.magic = CMIF_OUT_HEADER_MAGIC, .result = rc};
    memcpy(out_header + 1, &reply, sizeof(reply));
    return true;
}

int main(int argc, char *argv[])
{
    (void)argc;
    (void)argv;
    INIT_READER();
    while (!g_ready)
        svcSleepThread(1000000000000);

    Handle reply_to = INVALID_HANDLE;
    for (;;) {
        // The session comes first, so that its end is noticed before the next one is
        // accepted.
        bool has_session = g_session != INVALID_HANDLE;
        Handle handles[2] = {has_session ? g_session : g_port, g_port};
        s32 index = -1;
        u64 timeout = has_session ? session_time_left() : UINT64_MAX;
        if (g_reader.is_open && timeout > NXB_READER_LOOK_MS * 1000000ULL)
            timeout = NXB_READER_LOOK_MS * 1000000ULL;
        // An empty message, as the thread's buffer may hold the last answer.
        if (reply_to == INVALID_HANDLE)
            hipcMakeRequestInline(armGetTls(), .type = 0);
        Result rc = svcReplyAndReceive(&index, handles, has_session ? 2 : 1, reply_to, timeout);
        reply_to = INVALID_HANDLE;
        // Nothing may come before this, as the message is still in the buffer.
        if (R_SUCCEEDED(rc) && has_session && index == 0) {
            if (handle_message())
                reply_to = g_session;
            else
                end_session();
            g_last_use = armGetSystemTick();
            continue;
        }
        nxb_reader_look(&g_reader);
        bool is_expired = g_session != INVALID_HANDLE && session_time_left() == 0;
        if (is_expired)
            end_session();
        if (R_SUCCEEDED(rc)) {
            Handle session;
            if (R_FAILED(svcAcceptSession(&session, g_port)))
                continue;
            // One at a time.
            if (g_session != INVALID_HANDLE) {
                svcCloseHandle(session);
            } else {
                g_session = session;
                g_last_use = armGetSystemTick();
            }
        } else if (rc != KERNELRESULT(TimedOut) && g_session != INVALID_HANDLE) {
            // The other side is gone, or did not take the answer.
            end_session();
        } else if (rc != KERNELRESULT(TimedOut) && !is_expired) {
            svcSleepThread(100000000);
        }
    }
}
