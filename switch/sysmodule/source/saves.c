#include "saves.h"

#include <string.h>
#include <switch.h>

#include "sd.h"

// Atmosphere's own request.
#define SM_HAS_SERVICE 65100
// The network and the SD card wait meanwhile, so an answer that takes longer is
// given up.
#define ANSWER_NS 3000000000ULL
// Nothing is asked for this long after that, so that they do not wait again and
// again.
#define PAUSE_NS 10000000000ULL
#define PAGE 0x1000

// The system keeps using these until a request is finished, even if nobody waits
// for it any more, and does not let this module touch the pages meanwhile. So
// nothing else may be in them.
static struct {
    alignas(PAGE) u8 message[PAGE];
    alignas(PAGE) u8 data[NXB_SAVES_MAX_DATA];
    alignas(PAGE) NxbSavesRequest request;
#ifdef NXB_RESTORE
    u8 in[NXB_SAVES_MAX_DATA]; // Right behind the request.
#endif
} g_shared;

static Handle g_session = INVALID_HANDLE;
// Signaled once the request that was given up is finished.
static Handle g_unfinished = INVALID_HANDLE;
// Until then nothing is asked.
static u64 g_pause_end;
SavesTimes g_saves_times;

static u64 now_ns(void)
{
    return armTicksToNs(armGetSystemTick());
}

// Empty if the other side is gone.
static bool has_answer(void)
{
    u32 start[2];
    memcpy(start, g_shared.message, sizeof(start));
    return start[0] != 0 || start[1] != 0;
}

static bool is_free(void)
{
    if (g_unfinished != INVALID_HANDLE) {
        if (R_FAILED(svcWaitSynchronizationSingle(g_unfinished, 0)))
            return false;
        svcCloseHandle(g_unfinished);
        g_unfinished = INVALID_HANDLE;
        // The answer that nobody waited for can contain a session.
        if (has_answer()) {
            HipcResponse late = hipcParseResponse(g_shared.message);
            for (u32 i = 0; i < late.num_move_handles; i++)
                svcCloseHandle(late.move_handles[i]);
        }
    }
    return now_ns() >= g_pause_end;
}

// To be called before a request is written to g_shared.message. If the request
// fails, only the first words are replaced, and what is behind them must not be
// taken for an answer.
static void clear_message(void)
{
    memset(g_shared.message, 0, 0x100);
}

// Sends g_shared.message, where the answer goes. Returns false without an answer.
static bool send(Handle session, u64 deadline)
{
    Handle done;
    u64 now = now_ns();

    if (now >= deadline || R_FAILED(svcSendAsyncRequestWithUserBuffer(&done, g_shared.message, PAGE, session)))
        return false;
    if (R_FAILED(svcWaitSynchronizationSingle(done, deadline - now))) {
        g_unfinished = done;
        g_pause_end = now_ns() + PAUSE_NS;
        return false;
    }
    svcCloseHandle(done);
    return has_answer();
}

static void saves_close(void *ctx)
{
    (void)ctx;
    if (g_session != INVALID_HANDLE)
        svcCloseHandle(g_session);
    g_session = INVALID_HANDLE;
}

// Asking for a service that does not exist would wait until it does.
static bool has_service(SmServiceName name)
{
    u8 has = 0;
    return R_SUCCEEDED(tipcDispatchInOut(smGetServiceSessionTipc(), SM_HAS_SERVICE, name, has)) && (has & 1);
}

// Sets *exists to whether there is something to connect to.
static bool open_session(Handle *session, const char *service, u64 deadline, bool *exists)
{
    SmServiceName name = smEncodeName(service);
    CmifResponse answer;

    *exists = false;
    if (R_FAILED(smInitialize()))
        return false;
    if (has_service(name)) {
        *exists = true;
        // The same as smGetServiceOriginal. It could disappear in this moment.
        clear_message();
        CmifRequest request = cmifMakeRequest(g_shared.message, (CmifRequestFormat){
            .request_id = 1,
            .data_size = sizeof(name),
        });
        memcpy(request.data, &name, sizeof(name));
        if (send(smGetServiceSession()->session, deadline) &&
            R_SUCCEEDED(cmifParseResponse(&answer, g_shared.message, false, 0)))
            *session = cmifResponseGetMoveHandle(&answer);
        if (g_unfinished != INVALID_HANDLE) {
            // smExit would send one more request and wait for its answer, which
            // does not come before that to this one. Closing ends both.
            svcCloseHandle(smGetServiceSession()->session);
            *smGetServiceSession() = (Service){0};
        }
    }
    smExit();
    return *session != INVALID_HANDLE;
}

// Sends g_shared.request and the in_len bytes behind it.
static bool ask(Handle session, size_t in_len, void *data, NxbSavesReply *reply, u64 deadline)
{
    CmifResponse answer;

    clear_message();
    CmifRequest request = cmifMakeRequest(g_shared.message, (CmifRequestFormat){
        .num_in_buffers = 1,
        .num_out_buffers = 1,
        .send_pid = true,
    });
    cmifRequestInBuffer(&request, &g_shared.request, sizeof(g_shared.request) + in_len, HipcBufferMode_Normal);
    cmifRequestOutBuffer(&request, g_shared.data, sizeof(g_shared.data), HipcBufferMode_Normal);
    if (!send(session, deadline) ||
        R_FAILED(cmifParseResponse(&answer, g_shared.message, false, sizeof(*reply))))
        return false;
    memcpy(reply, answer.data, sizeof(*reply));
    if (reply->len > sizeof(g_shared.data))
        return false;
    if (data != NULL)
        memcpy(data, g_shared.data, reply->len);
    return true;
}

static void add_time(const NxbSavesRequest *request, u64 ticks)
{
    SavesTimes *t = &g_saves_times;
    bool is_open = request->op == NxbSavesOp_Open;
    u64 *longest = is_open ? &t->longest_open : &t->longest_other;

    *(is_open ? &t->opens : &t->others) += 1;
    *(is_open ? &t->open : &t->other) += ticks;
    if (ticks > *longest)
        *longest = ticks;
}

static bool saves_call(void *ctx, const NxbSavesRequest *request, void *data, NxbSavesReply *reply)
{
    u64 deadline = now_ns() + ANSWER_NS;

    // The other side ends sessions that are not used, so the first may be over.
    // It can be asked twice, as nothing here changes a save.
    for (int i = 0; i < 2 && is_free(); i++) {
        bool exists = true;
        if (g_session == INVALID_HANDLE && !open_session(&g_session, NXB_SAVES_SERVICE, deadline, &exists)) {
            if (!exists)
                return false;
            continue;
        }
        g_shared.request = *request;
        u64 start = armGetSystemTick();
        if (ask(g_session, 0, data, reply, deadline)) {
            add_time(request, armGetSystemTick() - start);
            return true;
        }
        saves_close(ctx);
    }
    g_saves_times.failures++;
    *reply = (NxbSavesReply){.result = NxbSaves_Failed};
    return true;
}

NxbSavesPort SAVES_PORT = {.call = saves_call, .close = saves_close};

#ifdef NXB_RESTORE
_Static_assert(offsetof(typeof(g_shared), in) == offsetof(typeof(g_shared), request) + sizeof(NxbSavesRequest),
               "one message");

static Handle g_restore = INVALID_HANDLE;

static void restore_close(void *ctx)
{
    (void)ctx;
    if (g_restore != INVALID_HANDLE)
        svcCloseHandle(g_restore);
    g_restore = INVALID_HANDLE;
}

// Unlike above, nothing is asked twice, and a session that ended is not replaced:
// the changes before are lost with it.
static bool restore_call(void *ctx, const NxbSavesRequest *request, const void *in, size_t len, void *data,
                         NxbSavesReply *reply)
{
    u64 deadline = now_ns() + ANSWER_NS;
    bool is_begin = request->op == NxbRestoreOp_Begin, exists = true;

    *reply = (NxbSavesReply){.result = NxbSaves_Failed};
    if (is_begin)
        restore_close(ctx);
    if (len > sizeof(g_shared.in) || !is_free())
        return true;
    if (is_begin && !open_session(&g_restore, NXB_RESTORE_SERVICE, deadline, &exists))
        return exists;
    if (g_restore == INVALID_HANDLE) {
        reply->result = NxbSaves_Closed;
        return true;
    }
    g_shared.request = *request;
    if (len > 0)
        memcpy(g_shared.in, in, len);
    if (!ask(g_restore, len, data, reply, deadline) || (data == NULL && reply->len != 0)) {
        *reply = (NxbSavesReply){.result = NxbSaves_Failed};
        restore_close(ctx);
    }
    return true;
}

const NxbRestorePort RESTORE_PORT = {.call = restore_call, .close = restore_close};
#endif

void saves_init(void)
{
    static char text[1024];
    size_t len = sd_load("/emuMMC/emummc.ini", text, sizeof(text));
    SAVES_PORT.emummc_id_known = nxb_emummc_id(text, len, &SAVES_PORT.emummc_id);
    SAVES_PORT.run_id = randomGet64();
}
