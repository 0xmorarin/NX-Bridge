#!/usr/bin/env python3
"""Check tracked files for things that must not be published by accident.

Looks for credentials, console keys and game files, private document links,
and personal paths. Prints only where a match is, never the matching text.
"""
import re
import subprocess
import sys

NAMES = re.compile(r"\.(env|keys|pem|pfx|p12|xci|nsp|nca|nsz|sav)$", re.I)
TEXT = re.compile(
    rb"(?:docs|drive)\.google\.com/"
    rb"|BEGIN [A-Z ]*PRIVATE KEY"
    rb"|gh[pousr]_[A-Za-z0-9]{20}"
    rb"|github_pat_[A-Za-z0-9_]{20}"
    rb"|[A-Za-z]:[\\/]+Users[\\/]+\w"
)


def main():
    files = subprocess.run(["git", "ls-files", "-z"], check=True, capture_output=True).stdout
    bad = 0
    for name in filter(None, files.decode().split("\0")):
        if NAMES.search(name):
            print(f"{name}: file type must not be published")
            bad += 1
        with open(name, "rb") as f:
            for number, line in enumerate(f, 1):
                if TEXT.search(line):
                    print(f"{name}:{number}: private content")
                    bad += 1
    print("ok" if not bad else f"{bad} problem(s)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
