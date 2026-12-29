// The part of NX Bridge that writes a backup back to a save. Not part of any release.
//
// It is apart from the one that reads, which contains nothing that changes a save.
// Whoever only makes backups does not need this one.
#include "changes.h"

#define SERVICE_NAME NXB_RESTORE_SERVICE
#define g_reader g_writer.reader
#define INIT_READER() nxb_writer_init(&g_writer, &SYSTEM_BACKEND, &SYSTEM_CHANGES)
#define CALL_READER(...) nxb_writer_call(&g_writer, __VA_ARGS__)
static NxbSaveWriter g_writer;

// Sessions, messages and their time limits are the same.
#include "../../savereader/source/main.c"
