// The module that changes saves, up to where it would decide about a request.
#include "nxb_restore.h"
#include "reader.h"

#define SERVICE_NAME NXB_RESTORE_SERVICE
#define INIT_READER() nxb_reader_init(&g_reader, &SYSTEM_BACKEND)
#define CALL_READER(...) take_request(__VA_ARGS__)
static NxbSaveReader g_reader;
void take_request(const void *request, size_t request_len, void *data, size_t data_len, NxbSavesReply *reply);

#include "../savereader/source/main.c"
