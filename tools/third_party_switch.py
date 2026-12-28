"""Prints the licence texts of everything that is part of a Switch module.

Usage: python tools/third_party_switch.py <link map>... > THIRD-PARTY.txt
Fails if a module contains a library that is not listed here.
"""
import re
import sys
from pathlib import Path

SWITCH = Path(__file__).resolve().parent.parent / "switch"
MBEDTLS = SWITCH / "mbedtls/mbedtls-4.1.2"
# Name, where it comes from, licence, and its text.
PARTS = [
    ("libnx", "https://github.com/switchbrew/libnx", "ISC", SWITCH / "licenses/libnx.txt"),
    ("newlib", "https://github.com/devkitPro/newlib", "BSD and others", SWITCH / "licenses/newlib.txt"),
    ("libgloss", "https://github.com/devkitPro/newlib", "BSD and others", SWITCH / "licenses/libgloss.txt"),
    ("Mbed TLS", "https://github.com/Mbed-TLS/mbedtls", "Apache-2.0", MBEDTLS / "LICENSE"),
]
LIBRARIES = {
    "libnx.a": "libnx",
    "libc.a": "newlib",
    "libg.a": "newlib",
    "libm.a": "newlib",
    "libsysbase.a": "libgloss",
    # The compiler's own. Its licence has an exception for what it compiles.
    "libgcc.a": None,
}


def main():
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    used = {"Mbed TLS"}
    for path in sys.argv[1:]:
        found = set(re.findall(r"([^\s/\\]+\.a)\(", Path(path).read_text(encoding="utf-8")))
        unknown = found - LIBRARIES.keys()
        if unknown or "libnx.a" not in found:
            sys.exit(f"{path}: unexpected libraries: {sorted(unknown) or 'libnx is missing'}")
        used |= {LIBRARIES[name] for name in found}
    print("The NX Bridge module for Nintendo Switch contains the following software.")
    for name, home, licence, text in PARTS:
        if name in used:
            print(f"\n\n{'=' * 80}\n{name} - {home}\nLicence: {licence}\n{'=' * 80}\n")
            print(text.read_text(encoding="utf-8").strip())


main()
