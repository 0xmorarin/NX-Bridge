#include "saves.h"

#include <switch.h>

#include "sd.h"

// Atmosphere's own request.
#define SM_HAS_SERVICE 65100

static Service g_service;

// Asking for a service that does not exist would wait until it does.
static bool has_service(SmServiceName name)
{
    u8 has = 0;
    return R_SUCCEEDED(tipcDispatchInOut(smGetServiceSessionTipc(), SM_HAS_SERVICE, name, has)) && (has & 1);
}

static bool open_service(void)
{
    SmServiceName name = smEncodeName(NXB_SAVES_SERVICE);
    Handle handle;

    if (serviceIsActive(&g_service))
        return true;
    if (R_FAILED(smInitialize()))
        return false;
    bool ok = has_service(name) && R_SUCCEEDED(smGetServiceOriginal(&handle, name));
    smExit();
    if (ok)
        g_service = (Service){.session = handle, .own_handle = 1};
    return ok;
}

static void saves_close(void *ctx)
{
    (void)ctx;
    if (serviceIsActive(&g_service))
        svcCloseHandle(g_service.session);
    g_service = (Service){0};
}

static bool saves_call(void *ctx, const NxbSavesRequest *request, void *data, NxbSavesReply *reply)
{
    if (!open_service())
        return false;
    Result rc = serviceDispatchOut(&g_service, 0, *reply,
        .buffer_attrs = {
            SfBufferAttr_HipcMapAlias | SfBufferAttr_In,
            SfBufferAttr_HipcMapAlias | SfBufferAttr_Out,
        },
        .buffers = {
            { request, sizeof(*request) },
            { data, NXB_SAVES_MAX_DATA },
        },
        .in_send_pid = true,
    );
    // The next request tries again with a new session.
    if (R_FAILED(rc))
        saves_close(ctx);
    return R_SUCCEEDED(rc);
}

NxbSavesPort SAVES_PORT = {.call = saves_call, .close = saves_close};

void saves_init(void)
{
    static char text[1024];
    size_t len = sd_load("/emuMMC/emummc.ini", text, sizeof(text));
    SAVES_PORT.emummc_id_known = nxb_emummc_id(text, len, &SAVES_PORT.emummc_id);
}
