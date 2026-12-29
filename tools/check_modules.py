"""Checks the finished modules: check_modules.py <nm> <folder with the modules>

The right to read saves is also the right to change them. So this makes sure that
only the modules for that have it, that these have nothing else, and that they
contain only the functions listed here. This finds mistakes. It cannot prove that a
module could not be made to do something else.
"""
import re
import struct
import subprocess
import sys

SD_CARD = 1 << 21
SAVES = 1 << 5

READING = {
    "fsDirClose", "fsDirRead", "fsExit", "fsFileClose", "fsFileGetSize", "fsFileRead", "fsFsClose",
    "fsFsOpenDirectory", "fsFsOpenFile", "fsInitialize",
    "fsOpenSaveDataInfoReader", "fsReadSaveDataFileSystemExtraDataBySaveDataSpaceId",
    "fsSaveDataInfoReaderClose", "fsSaveDataInfoReaderRead",
    "pminfoExit", "pminfoGetProgramId", "pminfoGetServiceSession", "pminfoInitialize",
    "splExit", "splGetConfig", "splInitialize",
}
MODULES = {
    "sysmodule/nx-bridge": {
        "program": 0x42004E5842524700,
        "rights": SD_CARD,
        "uses": {"bsd:u", "fsp-srv", "nxb:save", "set:sys"},
        "offers": set(),
        "functions": None,
    },
    "savereader/nx-bridge-saves": {
        "program": 0x42004E5842524701,
        "rights": SAVES,
        "uses": {"fsp-srv", "pm:info", "spl:"},
        "offers": {"nxb:save"},
        "functions": READING | {"fsOpenReadOnlySaveDataFileSystem"},
    },
    # Not part of any release.
    "savewriter/nx-bridge-restore": {
        "program": 0x42004E5842524702,
        "rights": SAVES,
        "uses": {"fsp-srv", "pm:info", "spl:"},
        "offers": {"nxb:rest"},
        "functions": READING | {
            "fsOpenSaveDataFileSystem", "fsFsGetEntryType", "fsFsDeleteFile", "fsFsDeleteDirectory",
            "fsFsCreateDirectory", "fsFsCreateFile", "fsFileWrite", "fsFsCommit",
        },
    },
}
# Functions of the system's services. Those of sm and svc are checked by the
# lists of services and system calls.
SERVICES = re.compile(r"^(fs|pm|spl|ns|ncm|acc|bpc|bsd|socket|nifm|ssl|usb|ldr|ro|set|i2c|gpio|psc|es|lr)[a-z]*[A-Z]")

# What changes the SD card, apart from the module's own log, or passes changes of
# saves on. It stays out until it has been checked on a console.
CHANGES = re.compile(r"^(handle_save_(begin|change)|sd_(temp|create|rename|save|remove)|fsFs(Rename|DeleteDirectory|CleanDirectory))")


def read_npdm(data):
    """Returns program id, rights to files, used services and offered services."""
    assert data[:4] == b"META"
    aci, _ = struct.unpack_from("<II", data, 0x70)
    assert data[aci:aci + 4] == b"ACI0"
    program, = struct.unpack_from("<Q", data, aci + 0x10)
    files, _, services, services_len = struct.unpack_from("<IIII", data, aci + 0x20)
    rights, = struct.unpack_from("<Q", data, aci + files + 4)
    uses, offers = set(), set()
    at, end = aci + services, aci + services + services_len
    while at < end:
        n = (data[at] & 7) + 1
        (offers if data[at] & 0x80 else uses).add(data[at + 1:at + 1 + n].decode())
        at += 1 + n
    return program, rights, uses, offers


def main():
    nm, folder = sys.argv[1:]
    errors = []
    for path, wanted in MODULES.items():
        with open(f"{folder}/{path}.npdm", "rb") as f:
            found = read_npdm(f.read())
        expected = (wanted["program"], wanted["rights"], wanted["uses"], wanted["offers"])
        for name, a, b in zip(["program id", "rights", "services", "own services"], found, expected):
            if a != b:
                errors.append(f"{path}: {name}: {a} instead of {b}")
        lines = subprocess.run([nm, f"{folder}/{path}.elf"], capture_output=True, text=True, check=True).stdout.split("\n")
        # Copies made by the compiler have a suffix.
        names = {line.split()[-1].split(".")[0] for line in lines if line.strip()}
        if len(names) < 100:
            errors.append(f"{path}: too few names to tell anything")
        if wanted["functions"] is None:
            bad = {n for n in names if "SaveData" in n or CHANGES.match(n)}
        else:
            bad = {n for n in names if SERVICES.match(n)} - wanted["functions"]
        if bad:
            errors.append(f"{path}: contains {', '.join(sorted(bad))}")
    print("\n".join(errors) or "ok: rights, services and functions are as intended")
    sys.exit(bool(errors))


main()
