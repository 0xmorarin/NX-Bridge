// Runs both system modules against a stand-in for the system, with messages built
// and read by the real libnx. Each test has a process of its own, in which the
// modules are threads. To be run with sanitizers.
#include <assert.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include <switch.h>

#include "reader.h"
#include "saves.h"

// So much faster than the clock goes the time of the console.
#define SPEED 20
#define MS 1000000ULL
#define SECOND (1000 * MS)
#define GAME 0x0100000000010000
#define OTHER 0x0100000000012000
#define NETWORK_PROGRAM 0x42004E5842524700
#define READER_PROGRAM 0x42004E5842524701

int reader_main(int argc, char *argv[]);
void __appInit(void);
void __libnx_exception_handler(ThreadExceptionDump *ctx);
char *fake_heap_start, *fake_heap_end;

// ---- The system ----

typedef enum { Free, Port, Client, Server, Finished, SmSession, PmSession } Type;

typedef struct Request {
    struct Request *next;
    u8 *message;
    bool is_async;
    int event; // For async requests.
    bool is_done;
    Result result;
    u32 pid;
    // The other side works with these, as only their owner has the originals.
    void *in, *out;
    void *out_original;
    size_t out_size;
} Request;

typedef struct {
    Type type;
    u32 owner;
    int peer;
    bool peer_closed;
    bool signaled;
    Request *waiting, *current;
    int queue[8], queued;
    int sessions, max_sessions;
} Object;

static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_change;
static Object g_objects[256];
static u64 g_slept;
static _Thread_local u32 t_pid;
static _Thread_local u8 t_tls[0x200] __attribute__((aligned(16)));

static int g_service; // The port, or 0.
#ifdef NXB_RESTORE
#define SERVICE NXB_RESTORE_SERVICE
#else
#define SERVICE NXB_SAVES_SERVICE
#endif
static int g_sm[8];   // By process.
static Request *g_deferred;
static bool g_claims_service;
static bool g_is_blind;
// sm answers only when nobody waits any more.
static bool g_sm_is_late;
static pthread_mutex_t g_pm = PTHREAD_MUTEX_INITIALIZER;
static u64 g_running;
static int g_spl = 1;

void *fake_tls(void) { return t_tls; }

static u64 clock_ns(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (u64)t.tv_sec * SECOND + (u64)t.tv_nsec;
}

u64 armGetSystemTick(void) { return clock_ns() * SPEED + __atomic_load_n(&g_slept, __ATOMIC_SEQ_CST); }
u64 randomGet64(void) { return 0x1234567890; }

static void sleep_ns(u64 ns)
{
    ns /= SPEED;
    struct timespec t = {(time_t)(ns / SECOND), (long)(ns % SECOND)};
    nanosleep(&t, NULL);
}
void svcSleepThread(s64 ns) { sleep_ns((u64)ns); }

static void lock(void) { pthread_mutex_lock(&g_lock); }
static void unlock(void) { pthread_mutex_unlock(&g_lock); }
static void changed(void) { pthread_cond_broadcast(&g_change); }

// Returns false after the time. ns is relative to start.
static bool wait_change(u64 start, u64 ns)
{
    if (ns == UINT64_MAX) {
        pthread_cond_wait(&g_change, &g_lock);
        return true;
    }
    u64 end = start + ns / SPEED;
    struct timespec t = {(time_t)(end / SECOND), (long)(end % SECOND)};
    return clock_ns() < end && (pthread_cond_timedwait(&g_change, &g_lock, &t) == 0 || clock_ns() < end);
}

static int new_object(Type type)
{
    for (int i = 1; i < 256; i++)
        if (g_objects[i].type == Free) {
            g_objects[i] = (Object){.type = type, .owner = t_pid};
            return i;
        }
    abort();
}

static unsigned count_objects(u32 owner)
{
    unsigned n = 0;
    lock();
    for (int i = 1; i < 256; i++)
        n += g_objects[i].type != Free && g_objects[i].owner == owner;
    unlock();
    return n;
}

static void set_access(Request *r, int access)
{
    if (r->is_async)
        assert(mprotect(r->message, 0x1000, access) == 0);
    if (r->out_original != NULL && r->out_size >= 0x1000)
        assert(mprotect(r->out_original, r->out_size & ~0xFFFUL, access) == 0);
}

// Ends a request. reply is NULL if it failed.
static void finish(Request *r, const u8 *reply, Result rc)
{
    set_access(r, PROT_READ | PROT_WRITE);
    if (reply != NULL) {
        memcpy(r->message, reply, 0x100);
        if (r->out != NULL)
            memcpy(r->out_original, r->out, r->out_size);
    } else if (r->is_async) {
        // Only this much is written.
        memset(r->message, 0, 8);
        memcpy(r->message + 8, &rc, 4);
    }
    free(r->in);
    free(r->out);
    r->result = rc;
    r->is_done = true;
    if (r->is_async) {
        g_objects[r->event].signaled = true;
        free(r);
    }
    changed();
}

static void unregister(void)
{
    if (g_service != 0 && g_objects[g_service].owner == t_pid)
        g_service = 0;
}

static void close_object(int handle)
{
    Object *o = &g_objects[handle];
    if (o->type == SmSession) {
        // What a process offers ends with its connection, and so does what it
        // still waits for.
        unregister();
        g_sm[o->owner] = 0;
        for (Request **at = &g_deferred; *at != NULL;) {
            Request *r = *at;
            if (r->pid != o->owner) {
                at = &r->next;
                continue;
            }
            *at = r->next;
            finish(r, NULL, KERNELRESULT(ConnectionClosed));
        }
    }
    if (o->type == Client || o->type == Server) {
        if (!o->peer_closed) {
            g_objects[o->peer].peer_closed = true;
        }
        Object *server = o->type == Server ? o : &g_objects[o->peer];
        if (o->type == Server || !o->peer_closed) {
            while (server->waiting != NULL) {
                Request *r = server->waiting;
                server->waiting = r->next;
                finish(r, NULL, KERNELRESULT(ConnectionClosed));
            }
        }
        // One that is being handled ends with the other side.
        if (o->type == Server && o->current != NULL) {
            finish(o->current, NULL, KERNELRESULT(ConnectionClosed));
            o->current = NULL;
        }
        // It counts until both sides are closed.
        if (o->peer_closed && g_service != 0)
            g_objects[g_service].sessions--;
    }
    if (o->type == Port)
        for (int i = 0; i < o->queued; i++)
            close_object(o->queue[i]);
    *o = (Object){0};
    changed();
}

Result svcCloseHandle(Handle handle)
{
    lock();
    assert(handle < 256 && g_objects[handle].type != Free && g_objects[handle].owner == t_pid);
    close_object((int)handle);
    unlock();
    return 0;
}

static int connect_service(u32 pid)
{
    Object *port = &g_objects[g_service];
    if (port->sessions == port->max_sessions)
        return 0;
    int client = new_object(Client), server = new_object(Server);
    g_objects[client].peer = server;
    g_objects[client].owner = pid;
    g_objects[server].peer = client;
    g_objects[server].owner = port->owner;
    port->sessions++;
    port->queue[port->queued++] = server;
    changed();
    return client;
}

// Answers to GetServiceHandle, in reply.
static void answer_get(Request *r)
{
    u8 reply[0x100] = {0};
    int handle = connect_service(r->pid);
    HipcRequest h = hipcMakeRequestInline(reply, .num_data_words = 8, .num_move_handles = 1);
    CmifOutHeader *out = cmifGetAlignedDataStart(h.data_words, reply);
    *out = (CmifOutHeader){.magic = CMIF_OUT_HEADER_MAGIC, .result = handle != 0 ? 0 : MAKERESULT(21, 3)};
    h.move_handles[0] = (Handle)handle;
    finish(r, reply, 0);
}

static void answer_sm(Request *r)
{
    HipcParsedRequest m = hipcParseRequest(r->message);
    if (m.meta.type == 65100 + 16) {
        u8 reply[0x100] = {0};
        HipcRequest h = hipcMakeRequestInline(reply, .type = m.meta.type, .num_data_words = 2);
        h.data_words[0] = 0;
        h.data_words[1] = g_service != 0 || g_claims_service;
        finish(r, reply, 0);
        return;
    }
    CmifInHeader *in = cmifGetAlignedDataStart(m.data.data_words, r->message);
    SmServiceName wanted = smEncodeName(SERVICE);
    assert(m.meta.type == CmifCommandType_Request && in->magic == CMIF_IN_HEADER_MAGIC && in->command_id == 1);
    assert(memcmp(in + 1, &wanted, sizeof(wanted)) == 0);
    if (g_service != 0 && !g_sm_is_late) {
        answer_get(r);
    } else {
        // Waits until the service exists.
        r->next = g_deferred;
        g_deferred = r;
    }
}

static void answer_pm(Request *r)
{
    HipcParsedRequest m = hipcParseRequest(r->message);
    CmifInHeader *in = cmifGetAlignedDataStart(m.data.data_words, r->message);
    u8 reply[0x100] = {0};
    u64 program;
    assert(in->magic == CMIF_IN_HEADER_MAGIC && in->command_id == 65000);
    memcpy(&program, in + 1, 8);
    HipcRequest h = hipcMakeRequestInline(reply, .num_data_words = 10);
    CmifOutHeader *out = cmifGetAlignedDataStart(h.data_words, reply);
    Result rc = g_is_blind ? MAKERESULT(15, 9) : program == g_running ? 0 : MAKERESULT(15, 1);
    *out = (CmifOutHeader){.magic = CMIF_OUT_HEADER_MAGIC, .result = rc};
    finish(r, reply, 0);
}

static Result submit(Request *r, Handle session)
{
    Object *o = &g_objects[session];
    assert(session < 256 && o->owner == t_pid);
    r->pid = t_pid;
    if (o->type == SmSession) {
        answer_sm(r);
        return 0;
    }
    if (o->type == PmSession) {
        answer_pm(r);
        return 0;
    }
    assert(o->type == Client);
    if (o->peer_closed)
        return KERNELRESULT(ConnectionClosed);
    HipcParsedRequest m = hipcParseRequest(r->message);
    if (m.meta.num_send_buffers == 1) {
        size_t n = hipcGetBufferSize(&m.data.send_buffers[0]);
        r->in = malloc(n);
        memcpy(r->in, hipcGetBufferAddress(&m.data.send_buffers[0]), n);
    }
    if (m.meta.num_recv_buffers == 1) {
        r->out_size = hipcGetBufferSize(&m.data.recv_buffers[0]);
        r->out_original = hipcGetBufferAddress(&m.data.recv_buffers[0]);
        r->out = calloc(1, r->out_size);
    }
    Request **end = &g_objects[o->peer].waiting;
    while (*end != NULL)
        end = &(*end)->next;
    *end = r;
    changed();
    return 0;
}

Result svcSendSyncRequest(Handle session)
{
    Request r = {.message = t_tls};
    // Stands still while a test holds it.
    if (g_objects[session].type == PmSession) {
        pthread_mutex_lock(&g_pm);
        pthread_mutex_unlock(&g_pm);
    }
    lock();
    Result rc = submit(&r, session);
    while (rc == 0 && !r.is_done)
        wait_change(0, UINT64_MAX);
    unlock();
    return rc != 0 ? rc : r.result;
}

Result svcSendAsyncRequestWithUserBuffer(Handle *out, void *message, u64 size, Handle session)
{
    assert((uintptr_t)message % 0x1000 == 0 && size == 0x1000);
    lock();
    Request *r = calloc(1, sizeof(*r));
    int event = new_object(Finished);
    *r = (Request){.message = message, .is_async = true, .event = event};
    Object *o = &g_objects[session];
    Result rc = submit(r, session);
    if (rc != 0) {
        free(r);
        close_object(event);
    } else {
        // Until it is finished, touching these is a crash on the console too.
        *out = (Handle)event;
        if (!g_objects[event].signaled)
            set_access(r, PROT_NONE);
    }
    (void)o;
    unlock();
    return rc;
}

Result svcWaitSynchronization(s32 *index, const Handle *handles, s32 count, u64 timeout)
{
    u64 start = clock_ns();
    assert(count == 1 && g_objects[handles[0]].type == Finished && g_objects[handles[0]].owner == t_pid);
    lock();
    bool more = timeout != 0;
    while (!g_objects[handles[0]].signaled && more)
        more = wait_change(start, timeout);
    Result rc = g_objects[handles[0]].signaled ? 0 : KERNELRESULT(TimedOut);
    if (rc != 0 && timeout != 0 && g_sm_is_late && g_deferred != NULL) {
        Request *r = g_deferred;
        g_deferred = r->next;
        answer_get(r);
    }
    unlock();
    *index = 0;
    return rc;
}

Result svcReplyAndReceive(s32 *index, const Handle *handles, s32 count, Handle reply_to, u64 timeout)
{
    u64 start = clock_ns();
    bool more = true;
    lock();
    *index = -1;
    if (reply_to != INVALID_HANDLE) {
        Object *o = &g_objects[reply_to];
        assert(o->type == Server && o->current != NULL);
        Request *r = o->current;
        o->current = NULL;
        bool closed = o->peer_closed;
        finish(r, closed ? NULL : t_tls, closed ? KERNELRESULT(ConnectionClosed) : 0);
        if (closed) {
            unlock();
            return KERNELRESULT(ConnectionClosed);
        }
    }
    for (;;) {
        for (int i = 0; i < count; i++) {
            Object *o = &g_objects[handles[i]];
            assert(o->owner == t_pid);
            if (o->type == Port && o->queued > 0) {
                *index = i;
                unlock();
                return 0;
            }
            if (o->type != Server)
                continue;
            if (o->peer_closed) {
                *index = i;
                unlock();
                return KERNELRESULT(ConnectionClosed);
            }
            if (o->waiting != NULL) {
                Request *r = o->current = o->waiting;
                o->waiting = r->next;
                // The pages of the message cannot be read by their owner now.
                static u8 message[0x100];
                if (r->is_async)
                    assert(mprotect(r->message, 0x1000, PROT_READ) == 0);
                memcpy(message, r->message, sizeof(message));
                if (r->is_async)
                    assert(mprotect(r->message, 0x1000, PROT_NONE) == 0);
                memcpy(t_tls, message, sizeof(message));
                HipcParsedRequest m = hipcParseRequest(t_tls);
                if (m.meta.send_pid) {
                    u64 pid = r->pid;
                    memcpy(t_tls + 12, &pid, 8);
                }
                // The same as the client's descriptors, with other addresses.
                HipcBufferDescriptor *in = m.data.send_buffers, *out = m.data.recv_buffers;
                if (r->in != NULL)
                    *in = hipcMakeBuffer(r->in, hipcGetBufferSize(in), HipcBufferMode_Normal);
                if (r->out != NULL)
                    *out = hipcMakeBuffer(r->out, r->out_size, HipcBufferMode_Normal);
                *index = i;
                unlock();
                return 0;
            }
        }
        if (!more) {
            unlock();
            return KERNELRESULT(TimedOut);
        }
        more = wait_change(start, timeout);
    }
}

Result svcAcceptSession(Handle *session, Handle port)
{
    Result rc = KERNELRESULT(NotFound);
    lock();
    Object *o = &g_objects[port];
    if (o->queued > 0) {
        *session = (Handle)o->queue[0];
        memmove(o->queue, o->queue + 1, sizeof(o->queue) - sizeof(o->queue[0]));
        o->queued--;
        rc = 0;
    }
    unlock();
    return rc;
}

void svcExitProcess(void)
{
    lock();
    // Sessions first, as in connect_service.
    for (int i = 1; i < 256; i++)
        if (g_objects[i].type == Server && g_objects[i].owner == t_pid)
            close_object(i);
    unregister();
    for (int i = 1; i < 256; i++)
        if (g_objects[i].type != Free && g_objects[i].owner == t_pid)
            close_object(i);
    changed();
    unlock();
    pthread_exit(NULL);
}

// ---- Services ----

static Service g_sm_service[8], g_pm_service;

Result smInitialize(void)
{
    lock();
    if (g_sm[t_pid] == 0)
        g_sm[t_pid] = new_object(SmSession);
    g_sm_service[t_pid] = (Service){.session = (Handle)g_sm[t_pid], .own_handle = 1};
    unlock();
    return 0;
}

static bool is_deferred(u32 pid)
{
    for (const Request *r = g_deferred; r != NULL; r = r->next)
        if (r->pid == pid)
            return true;
    return false;
}

// Like serviceClose, it asks sm to close the session and waits for the answer,
// unless there is no session any more.
void smExit(void)
{
    lock();
    if (g_sm_service[t_pid].own_handle) {
        while (is_deferred(t_pid))
            wait_change(0, UINT64_MAX);
        close_object((int)g_sm_service[t_pid].session);
    }
    g_sm_service[t_pid] = (Service){0};
    unlock();
}

Service *smGetServiceSession(void) { return &g_sm_service[t_pid]; }
TipcService *smGetServiceSessionTipc(void) { return (TipcService *)&g_sm_service[t_pid]; }

Result smRegisterService(Handle *out, SmServiceName name, bool is_light, s32 max_sessions)
{
    SmServiceName wanted = smEncodeName(SERVICE);
    assert(!is_light && memcmp(&name, &wanted, sizeof(name)) == 0);
    lock();
    g_service = new_object(Port);
    g_objects[g_service].max_sessions = max_sessions;
    *out = (Handle)g_service;
    while (g_deferred != NULL) {
        Request *r = g_deferred;
        g_deferred = r->next;
        answer_get(r);
    }
    unlock();
    return 0;
}

static u32 g_hos;
u32 hosversionGet(void) { return g_hos; }
void hosversionSet(u32 version) { g_hos = version; }

Result splInitialize(void) { return 0; }
void splExit(void) {}
Result splGetConfig(SplConfigItem item, u64 *out)
{
    *out = item == 65000 ? 0x0100000017060000 : (u64)g_spl;
    return 0;
}

Result pminfoInitialize(void)
{
    lock();
    g_pm_service = (Service){.session = (Handle)new_object(PmSession), .own_handle = 1};
    unlock();
    return 0;
}
void pminfoExit(void) {}
Service *pminfoGetServiceSession(void) { return &g_pm_service; }
Result pminfoGetProgramId(u64 *out, u64 pid)
{
    // Process 3 is another one that the system takes for the first.
    *out = pid == 1 || pid == 3 ? NETWORK_PROGRAM : pid == 2 ? READER_PROGRAM : 0x0100000000001000;
    return 0;
}

// ---- The saves ----

// Folders with this many entries take several answers.
#define ENTRIES 700
static int g_open_saves, g_open_dirs, g_open_files, g_open_infos;
static pthread_mutex_t g_disk = PTHREAD_MUTEX_INITIALIZER;
static bool g_crash;

static const FsSaveDataInfo INFOS[] = {
    {.save_data_id = 1, .save_data_space_id = FsSaveDataSpaceId_User, .save_data_type = FsSaveDataType_Account,
     .uid = {{1, 2}}, .application_id = GAME, .size = 100},
    {.save_data_id = 2, .save_data_space_id = FsSaveDataSpaceId_User, .save_data_type = FsSaveDataType_System,
     .system_save_data_id = 0x8000000000000010, .size = 100},
    {.save_data_id = 3, .save_data_space_id = FsSaveDataSpaceId_User, .save_data_type = FsSaveDataType_Device,
     .application_id = OTHER, .size = 200},
};

Result fsInitialize(void) { return 0; }
void fsExit(void) {}

// Stands still while a test holds the disk.
static void use_disk(void)
{
    if (g_crash)
        __libnx_exception_handler(NULL);
    pthread_mutex_lock(&g_disk);
    pthread_mutex_unlock(&g_disk);
}

Result fsOpenSaveDataInfoReader(FsSaveDataInfoReader *r, FsSaveDataSpaceId space)
{
    g_open_infos++;
    r->s.session = space == FsSaveDataSpaceId_User ? 0 : 1000;
    return 0;
}
void fsSaveDataInfoReaderClose(FsSaveDataInfoReader *r) { (void)r, g_open_infos--; }
Result fsSaveDataInfoReaderRead(FsSaveDataInfoReader *r, FsSaveDataInfo *buf, size_t max, s64 *count)
{
    assert(max == 1);
    *count = r->s.session < sizeof(INFOS) / sizeof(INFOS[0]);
    if (*count != 0)
        *buf = INFOS[r->s.session++];
    return 0;
}

Result fsOpenReadOnlySaveDataFileSystem(FsFileSystem *out, FsSaveDataSpaceId space, const FsSaveDataAttribute *attr)
{
    use_disk();
    assert(space == FsSaveDataSpaceId_User && attr->system_save_data_id == 0);
    out->s.session = attr->application_id == GAME ? 1 : 3;
    __atomic_add_fetch(&g_open_saves, 1, __ATOMIC_SEQ_CST);
    return 0;
}
void fsFsClose(FsFileSystem *fs) { (void)fs, __atomic_sub_fetch(&g_open_saves, 1, __ATOMIC_SEQ_CST); }

Result fsReadSaveDataFileSystemExtraDataBySaveDataSpaceId(void *buf, size_t size, FsSaveDataSpaceId space, u64 id)
{
    FsSaveDataExtraData extra = {.commit_id = 77};
    (void)space;
    const FsSaveDataInfo *info = &INFOS[id - 1];
    extra.attr = (FsSaveDataAttribute){
        .application_id = info->application_id, .uid = info->uid, .save_data_type = info->save_data_type};
    assert(size == sizeof(extra));
    memcpy(buf, &extra, size);
    return 0;
}

// Three folders with different entries: "/", "/a" and "/b". The entry's names
// tell where they belong.
Result fsFsOpenDirectory(FsFileSystem *fs, const char *path, u32 mode, FsDir *out)
{
    (void)fs, (void)mode;
    use_disk();
    if (strcmp(path, "/") != 0 && strcmp(path, "/a") != 0 && strcmp(path, "/b") != 0)
        return MAKERESULT(2, 1);
    out->s.session = 0;
    out->s.object_id = path[1] == '\0' ? 'r' : (u32)path[1];
    g_open_dirs++;
    return 0;
}
void fsDirClose(FsDir *d) { (void)d, g_open_dirs--; }

static void entry_name(char *out, char folder, unsigned i)
{
    sprintf(out, "%c-%04u-%0100u", folder, i, i);
}

Result fsDirRead(FsDir *d, s64 *count, size_t max, FsDirectoryEntry *buf)
{
    assert(max == 1);
    unsigned total = d->s.object_id == 'r' ? 2 : ENTRIES;
    *count = d->s.session < total;
    if (*count == 0)
        return 0;
    memset(buf, 0, sizeof(*buf));
    if (d->s.object_id == 'r') {
        buf->name[0] = d->s.session == 0 ? 'a' : 'b';
        buf->type = FsDirEntryType_Dir;
    } else {
        entry_name(buf->name, (char)d->s.object_id, d->s.session);
        buf->type = FsDirEntryType_File;
        buf->file_size = d->s.session;
    }
    d->s.session++;
    return 0;
}

Result fsFsOpenFile(FsFileSystem *fs, const char *path, u32 mode, FsFile *out)
{
    (void)fs, (void)out;
    assert(mode == FsOpenMode_Read);
    use_disk();
    if (strcmp(path, "/file") != 0)
        return MAKERESULT(2, 1);
    g_open_files++;
    return 0;
}
void fsFileClose(FsFile *f) { (void)f, g_open_files--; }
Result fsFileGetSize(FsFile *f, s64 *out) { (void)f, *out = 100000; return 0; }
Result fsFileRead(FsFile *f, s64 off, void *buf, u64 size, u32 option, u64 *got)
{
    (void)f, (void)option;
    *got = size < (u64)(100000 - off) ? size : (u64)(100000 - off);
    for (u64 i = 0; i < *got; i++)
        ((u8 *)buf)[i] = (u8)((off + i) / 7);
    return 0;
}

size_t sd_load(const char *path, void *buf, size_t size)
{
    static const char TEXT[] = "[emummc]\nenabled=1\nsector=0x8000\n";
    assert(strcmp(path, "/emuMMC/emummc.ini") == 0 && size > sizeof(TEXT));
    memcpy(buf, TEXT, sizeof(TEXT) - 1);
    return sizeof(TEXT) - 1;
}

// ---- Tests ----

static pthread_t g_reader_thread;
static u8 g_data[NXB_SAVES_MAX_DATA];
static NxbSavesReply g_reply;

static void *run_reader(void *arg)
{
    (void)arg;
    t_pid = 2;
    __appInit();
    reader_main(0, NULL);
    return NULL;
}

static void start_reader(void)
{
    assert(pthread_create(&g_reader_thread, NULL, run_reader, NULL) == 0);
    for (int i = 0; i < 1000 && __atomic_load_n(&g_service, __ATOMIC_SEQ_CST) == 0; i++)
        sleep_ns(20 * MS);
    // Also that it stays there.
    sleep_ns(100 * MS);
    assert(g_service != 0);
}

#ifndef NXB_RESTORE
static NxbSavesResult ask(NxbSavesOp op, uint64_t title, const char *path, uint32_t first, uint32_t len)
{
    NxbSavesRequest q = {.version = NXB_SAVES_VERSION, .op = op, .first = first, .offset = first, .len = len};
    q.save = (NxbSaveId){.title = title, .kind = title == GAME ? NxbSaveKind_Account : NxbSaveKind_Device};
    if (title == GAME)
        q.save.user[0] = 1, q.save.user[8] = 2;
    strcpy(q.path, path);
    memset(g_data, 0xEE, sizeof(g_data));
    assert(SAVES_PORT.call(SAVES_PORT.ctx, &q, g_data, &g_reply));
    return g_reply.result;
}

static u64 now(void) { return armGetSystemTick(); }

static void close_all(void)
{
    SAVES_PORT.close(SAVES_PORT.ctx);
    sleep_ns(500 * MS);
    assert(count_objects(1) == 0);
    assert(g_open_saves == 0 && g_open_dirs == 0 && g_open_files == 0);
}

static void test_everything_is_answered(void)
{
    start_reader();
    saves_init();
    assert(SAVES_PORT.emummc_id_known && SAVES_PORT.run_id != 0);
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Ok && g_reply.environment == NxbEnvironment_EmuMmc);
    // Two of the three, as one belongs to the system.
    assert(ask(NxbSavesOp_List, GAME, "", 0, 0) == NxbSaves_Ok && g_reply.len == 70 && g_reply.next == 0);
    assert(ask(NxbSavesOp_Read, GAME, "/file", 0, 10) == NxbSaves_Closed);
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok && g_reply.revision == 77);
    assert(ask(NxbSavesOp_Read, GAME, "/file", 0, NXB_SAVES_MAX_DATA) == NxbSaves_Ok);
    assert(g_reply.len == NXB_SAVES_MAX_DATA && g_reply.revision == 77);
    for (u32 i = 0; i < g_reply.len; i++)
        assert(g_data[i] == (u8)(i / 7));
    assert(ask(NxbSavesOp_Read, GAME, "/none", 0, 10) == NxbSaves_NotFound);
    assert(ask(NxbSavesOp_Close, GAME, "", 0, 0) == NxbSaves_Ok && g_open_saves == 0);
    assert(g_saves_times.opens == 1 && g_saves_times.others == 6 && g_saves_times.failures == 0);
    assert(g_saves_times.longest_open == g_saves_times.open && g_saves_times.longest_other <= g_saves_times.other);
    close_all();
    // A later connection.
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Ok);
    close_all();
}

// Takes one page of a folder and checks that it has the right entries. Returns
// where the next page starts, or 0.
static uint32_t check_page(char folder, uint32_t first)
{
    char path[] = {'/', folder, '\0'}, name[200];
    assert(ask(NxbSavesOp_Dir, GAME, path, first, 0) == NxbSaves_Ok);
    uint32_t i = first;
    for (u32 at = 0; at < g_reply.len; i++) {
        unsigned n = g_data[at + 9] | (unsigned)g_data[at + 10] << 8;
        entry_name(name, folder, i);
        assert(g_data[at] == 0 && n == strlen(name) && memcmp(&g_data[at + 11], name, n) == 0);
        assert((g_data[at + 1] | (unsigned)g_data[at + 2] << 8) == i);
        at += 11 + n;
    }
    assert(g_reply.next == 0 ? i == ENTRIES : i == g_reply.next);
    assert(g_open_dirs == 0);
    return g_reply.next;
}

static void test_folders_are_never_mixed_up(void)
{
    start_reader();
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    // Pages of two folders in turn.
    uint32_t a = 0, b = 0;
    int pages = 0;
    do {
        a = check_page('a', a);
        b = check_page('b', b);
        assert(a == b);
        assert(ask(NxbSavesOp_Dir, GAME, "/", 0, 0) == NxbSaves_Ok && g_reply.len == 24);
        pages++;
    } while (a != 0);
    assert(pages > 2);
    // The same place in the other folder, and back to an earlier one.
    uint32_t second = check_page('a', 0);
    check_page('b', second);
    check_page('a', second);
    check_page('a', 3);
    assert(ask(NxbSavesOp_Dir, GAME, "/none", second, 0) == NxbSaves_NotFound);
    check_page('b', 0);
    // Without the old connection.
    SAVES_PORT.close(SAVES_PORT.ctx);
    assert(ask(NxbSavesOp_Dir, GAME, "/a", second, 0) == NxbSaves_Closed);
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    check_page('b', second);
    // After sleep.
    __atomic_add_fetch(&g_slept, 60 * SECOND, __ATOMIC_SEQ_CST);
    assert(ask(NxbSavesOp_Dir, GAME, "/b", second, 0) == NxbSaves_Closed);
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    check_page('a', second);
    // A save without a page of the last one.
    assert(ask(NxbSavesOp_Open, OTHER, "", 0, 0) == NxbSaves_Ok);
    check_page('b', second);
    close_all();
}

static void test_unused_sessions_end(void)
{
    start_reader();
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Ok);
    unsigned before = count_objects(2);
    sleep_ns(12 * SECOND);
    assert(count_objects(2) == before - 1);
    // Nobody notices.
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Ok);
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    sleep_ns(12 * SECOND);
    assert(g_open_saves == 0);
    assert(ask(NxbSavesOp_Read, GAME, "/file", 0, 10) == NxbSaves_Closed);
    close_all();
}

static bool g_greets;

static void *run_intruder(void *arg)
{
    (void)arg;
    t_pid = 3;
    lock();
    int session = connect_service(3);
    unlock();
    assert(session != 0);
    if (g_greets) {
        NxbSavesRequest q = {.version = NXB_SAVES_VERSION, .op = NxbSavesOp_Info};
        static u8 data[64];
        CmifRequest r = cmifMakeRequest(t_tls, (CmifRequestFormat){.num_in_buffers = 1, .num_out_buffers = 1, .send_pid = true});
        cmifRequestInBuffer(&r, &q, sizeof(q), HipcBufferMode_Normal);
        cmifRequestOutBuffer(&r, data, sizeof(data), HipcBufferMode_Normal);
        assert(svcSendSyncRequest((Handle)session) == 0);
    }
    // Keeps the session and never asks for anything.
    return NULL;
}

static void check_intruders(int count, bool greets, u64 limit)
{
    pthread_t thread;
    start_reader();
    g_greets = greets;
    for (int i = 0; i < count; i++)
        assert(pthread_create(&thread, NULL, run_intruder, NULL) == 0 && pthread_join(thread, NULL) == 0);
    u64 start = now();
    unsigned refused = 0;
    while (ask(NxbSavesOp_Info, GAME, "", 0, 0) != NxbSaves_Ok) {
        refused++;
        assert(now() - start < limit);
        sleep_ns(200 * MS);
    }
    assert(refused > 0);
    close_all();
}

static void test_nobody_can_occupy_it_in_silence(void) { check_intruders(1, false, 4 * SECOND); }
static void test_nobody_can_occupy_it_after_greeting(void) { check_intruders(1, true, 14 * SECOND); }
// Their sessions still count after they were ended.
static void test_a_few_can_be_there_by_mistake(void) { check_intruders(5, false, 4 * SECOND); }

static void test_a_new_session_follows_at_once(void)
{
    start_reader();
    for (int i = 0; i < 300; i++) {
        assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
        SAVES_PORT.close(SAVES_PORT.ctx);
    }
    close_all();
}

static void test_a_stuck_reader_is_given_up(void)
{
    start_reader();
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    pthread_mutex_lock(&g_disk);
    u64 start = now();
    assert(ask(NxbSavesOp_Read, GAME, "/file", 0, 1000) == NxbSaves_Failed);
    u64 took = now() - start;
    assert(took >= 3 * SECOND && took < 5 * SECOND);
    // Only the first request waits.
    start = now();
    for (int i = 0; i < 100; i++)
        assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Failed);
    assert(now() - start < SECOND);
    assert(g_saves_times.opens == 1 && g_saves_times.others == 0 && g_saves_times.failures == 101);
    SAVES_PORT.close(SAVES_PORT.ctx);
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Failed);
    pthread_mutex_unlock(&g_disk);
    sleep_ns(11 * SECOND);
    // It works again, without the save that was open.
    assert(ask(NxbSavesOp_Read, GAME, "/file", 0, 10) == NxbSaves_Closed);
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    assert(ask(NxbSavesOp_Read, GAME, "/file", 14, 7) == NxbSaves_Ok && g_reply.len == 7 && g_data[0] == 2);
    close_all();
}

// It hangs while there is no request.
static void test_a_reader_stuck_by_itself_is_given_up(void)
{
    start_reader();
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    pthread_mutex_lock(&g_pm);
    sleep_ns(SECOND);
    for (int round = 0; round < 3; round++) {
        u64 start = now();
        assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Failed && now() - start < 5 * SECOND);
        start = now();
        for (int i = 0; i < 100; i++)
            assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Failed);
        assert(now() - start < SECOND);
        sleep_ns(11 * SECOND);
    }
    pthread_mutex_unlock(&g_pm);
    sleep_ns(11 * SECOND);
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    close_all();
}

static void test_a_late_session_is_closed(void)
{
    start_reader();
    g_sm_is_late = true;
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Failed);
    g_sm_is_late = false;
    sleep_ns(11 * SECOND);
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Ok);
    close_all();
}

static bool offers_saves(void)
{
    NxbSavesRequest q = {.version = NXB_SAVES_VERSION, .op = NxbSavesOp_Info};
    return SAVES_PORT.call(SAVES_PORT.ctx, &q, g_data, &g_reply);
}

static void test_a_crash_only_ends_the_saves(void)
{
    start_reader();
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    g_crash = true;
    NxbSavesRequest q = {.version = NXB_SAVES_VERSION, .op = NxbSavesOp_Read, .len = 10, .path = "/file"};
    u64 start = now();
    assert(!SAVES_PORT.call(SAVES_PORT.ctx, &q, g_data, &g_reply));
    assert(!offers_saves() && now() - start < SECOND);
    assert(pthread_join(g_reader_thread, NULL) == 0);
    assert(count_objects(1) == 0 && count_objects(2) == 0);
}

static void test_without_the_module(void)
{
    u64 start = now();
    assert(!offers_saves() && now() - start < SECOND);
    // It disappears between the two questions to sm.
    g_claims_service = true;
    start = now();
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Failed);
    assert(now() - start < 5 * SECOND);
    start = now();
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Failed && now() - start < SECOND);
    // It is there after all.
    g_claims_service = false;
    start_reader();
    sleep_ns(11 * SECOND);
    assert(ask(NxbSavesOp_Info, GAME, "", 0, 0) == NxbSaves_Ok);
    close_all();
}

static void test_a_title_is_noticed(void)
{
    start_reader();
    // The last program that a title can have.
    g_running = GAME + 255;
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Busy && g_open_saves == 0);
    assert(ask(NxbSavesOp_List, GAME, "", 0, 0) == NxbSaves_Ok && g_reply.len == 70);
    // The other title does not matter.
    assert(ask(NxbSavesOp_Open, OTHER, "", 0, 0) == NxbSaves_Ok);
    assert(ask(NxbSavesOp_Read, OTHER, "/file", 0, 10) == NxbSaves_Ok);
    for (u64 near = OTHER - 1; near <= OTHER + 256; near += 257) {
        g_running = near;
        assert(ask(NxbSavesOp_Read, OTHER, "/file", 0, 10) == NxbSaves_Ok);
    }
    // Without any request.
    g_running = OTHER;
    sleep_ns(SECOND);
    assert(g_open_saves == 0);
    assert(ask(NxbSavesOp_Read, OTHER, "/file", 0, 10) == NxbSaves_Closed);
    g_running = 0;
    g_is_blind = true;
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Unknown && g_open_saves == 0);
    assert(ask(NxbSavesOp_List, GAME, "", 0, 0) == NxbSaves_Ok);
    g_is_blind = false;
    assert(ask(NxbSavesOp_Open, GAME, "", 0, 0) == NxbSaves_Ok);
    close_all();
}

#else

static u8 g_in[NXB_SAVES_MAX_DATA], g_taken[NXB_SAVES_MAX_DATA];
static NxbSavesRequest g_request;
static size_t g_taken_len;
static int g_requests;

void take_request(const void *request, size_t request_len, void *data, size_t data_len, NxbSavesReply *reply)
{
    assert(request_len >= sizeof(g_request) && request_len <= sizeof(g_request) + sizeof(g_taken));
    assert(data_len == NXB_SAVES_MAX_DATA);
    use_disk();
    memcpy(&g_request, request, sizeof(g_request));
    g_taken_len = request_len - sizeof(g_request);
    memcpy(g_taken, (const u8 *)request + sizeof(g_request), g_taken_len);
    g_requests++;
    *reply = (NxbSavesReply){.revision = g_request.offset};
    if (g_request.op == NxbRestoreOp_Begin) {
        reply->len = sizeof(NxbRestoreRoom);
        memset(data, 0x5A, reply->len);
    }
}

static uint32_t change(uint32_t op, const char *path, size_t len, bool has_data)
{
    NxbSavesRequest q = {.version = NXB_SAVES_VERSION, .op = op, .offset = 9, .len = (uint32_t)len};
    strcpy(q.path, path);
    memset(g_data, 0xEE, sizeof(g_data));
    assert(RESTORE_PORT.call(NULL, &q, g_in, len, has_data ? g_data : NULL, &g_reply));
    return g_reply.result;
}

static void test_changes_arrive_whole(void)
{
    start_reader();
    for (size_t i = 0; i < sizeof(g_in); i++)
        g_in[i] = (u8)(i / 5);
    // Nothing starts without the first request.
    assert(change(NxbRestoreOp_Commit, "", 0, false) == NxbSaves_Closed && g_requests == 0);
    assert(change(NxbRestoreOp_Begin, "", 0, true) == NxbSaves_Ok && g_reply.revision == 9);
    assert(g_reply.len == sizeof(NxbRestoreRoom) && g_data[23] == 0x5A && g_data[24] == 0xEE && g_taken_len == 0);
    for (size_t len = sizeof(g_in); len > 0; len /= 7) {
        assert(change(NxbRestoreOp_Write, "/x", len, false) == NxbSaves_Ok);
        assert(g_taken_len == len && memcmp(g_taken, g_in, len) == 0);
        assert(g_request.op == NxbRestoreOp_Write && g_request.len == len && strcmp(g_request.path, "/x") == 0);
    }
    RESTORE_PORT.close(NULL);
    int count = g_requests;
    assert(change(NxbRestoreOp_Write, "/x", 1, false) == NxbSaves_Closed && g_requests == count);
    sleep_ns(500 * MS);
    assert(count_objects(1) == 0);
}

// The changes before are lost, so none may follow in a new session.
static void test_a_session_that_ended_is_not_replaced(void)
{
    start_reader();
    assert(change(NxbRestoreOp_Begin, "", 0, true) == NxbSaves_Ok);
    sleep_ns((NXB_READER_IDLE_MS + 1000) * MS);
    assert(change(NxbRestoreOp_Remove, "/x", 0, false) == NxbSaves_Failed);
    assert(change(NxbRestoreOp_Commit, "", 0, false) == NxbSaves_Closed && g_requests == 1);
    assert(change(NxbRestoreOp_Begin, "", 0, true) == NxbSaves_Ok && g_requests == 2);
    RESTORE_PORT.close(NULL);
}

static void test_nothing_is_asked_twice(void)
{
    start_reader();
    assert(change(NxbRestoreOp_Begin, "", 0, true) == NxbSaves_Ok);
    pthread_mutex_lock(&g_disk);
    u64 start = armGetSystemTick();
    assert(change(NxbRestoreOp_Commit, "", 0, false) == NxbSaves_Failed);
    u64 took = armGetSystemTick() - start;
    assert(took >= 3 * SECOND && took < 5 * SECOND);
    assert(change(NxbRestoreOp_Commit, "", 0, false) == NxbSaves_Failed);
    assert(change(NxbRestoreOp_Begin, "", 0, true) == NxbSaves_Failed);
    pthread_mutex_unlock(&g_disk);
    sleep_ns(11 * SECOND);
    assert(g_requests == 2 && g_request.op == NxbRestoreOp_Commit);
    assert(change(NxbRestoreOp_Commit, "", 0, false) == NxbSaves_Closed);
    assert(change(NxbRestoreOp_Begin, "", 0, true) == NxbSaves_Ok && g_requests == 3);
    RESTORE_PORT.close(NULL);
}

static void test_without_the_module(void)
{
    NxbSavesRequest q = {.version = NXB_SAVES_VERSION, .op = NxbRestoreOp_Begin};
    assert(!RESTORE_PORT.call(NULL, &q, NULL, 0, g_data, &g_reply));
}
#endif

static void run(const char *name, void (*test)(void))
{
    int status;
    fflush(stdout);
    pid_t child = fork();
    if (child == 0) {
        pthread_condattr_t attr;
        pthread_condattr_init(&attr);
        pthread_condattr_setclock(&attr, CLOCK_MONOTONIC);
        pthread_cond_init(&g_change, &attr);
        t_pid = 1;
        alarm(60);
        test();
        _exit(0);
    }
    assert(waitpid(child, &status, 0) == child);
    if (status != 0) {
        printf("%s failed\n", name);
        exit(1);
    }
}

int main(void)
{
#define RUN(test) run(#test, test)
#ifdef NXB_RESTORE
    RUN(test_changes_arrive_whole);
    RUN(test_a_session_that_ended_is_not_replaced);
    RUN(test_nothing_is_asked_twice);
    RUN(test_without_the_module);
    puts("restore ipc ok");
    return 0;
#else
    RUN(test_everything_is_answered);
    RUN(test_folders_are_never_mixed_up);
    RUN(test_unused_sessions_end);
    RUN(test_nobody_can_occupy_it_in_silence);
    RUN(test_nobody_can_occupy_it_after_greeting);
    RUN(test_a_few_can_be_there_by_mistake);
    RUN(test_a_new_session_follows_at_once);
    RUN(test_a_stuck_reader_is_given_up);
    RUN(test_a_reader_stuck_by_itself_is_given_up);
    RUN(test_a_late_session_is_closed);
    RUN(test_a_crash_only_ends_the_saves);
    RUN(test_without_the_module);
    RUN(test_a_title_is_noticed);
    puts("ipc ok");
    return 0;
#endif
}
