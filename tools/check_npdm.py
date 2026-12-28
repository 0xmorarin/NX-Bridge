#!/usr/bin/env python3
"""Check that a system module's NPDM grants exactly the syscalls its ELF uses.

usage: check_npdm.py <objdump> <elf> <npdm-json>
"""
import json
import re
import subprocess
import sys


def main(objdump, elf, npdm_json):
    asm = subprocess.run([objdump, "-d", elf], check=True, capture_output=True, text=True).stdout
    used = {int(n, 16) for n in re.findall(r"\tsvc\t#0x([0-9a-f]+)", asm)}
    with open(npdm_json, encoding="utf-8") as f:
        npdm = json.load(f)
    granted = {
        int(v, 16)
        for cap in npdm["kernel_capabilities"] if cap["type"] == "syscalls"
        for v in cap["value"].values()
    }
    errors = []
    if not used:
        errors.append("no syscalls found in the ELF; disassembly was not understood")
    if used - granted:
        errors.append("used but not granted: " + ", ".join(hex(n) for n in sorted(used - granted)))
    if granted - used:
        errors.append("granted but not used: " + ", ".join(hex(n) for n in sorted(granted - used)))
    for key in ("service_access", "service_host"):
        if any("*" in s for s in npdm[key]):
            errors.append(f"wildcard in {key}")
    if int(npdm["filesystem_access"]["permissions"], 16) >> 62:
        errors.append("filesystem access includes the debug or full-permission bit")
    for e in errors:
        print("error:", e)
    if not errors:
        print(f"ok: {len(used)} syscalls, all granted and all used")
    return 1 if errors else 0


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    sys.exit(main(*sys.argv[1:]))
