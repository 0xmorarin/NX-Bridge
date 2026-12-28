#!/usr/bin/env python3
"""Write the program's texts that the installer needs as messages of Inno Setup.

Usage: installer_texts.py <output>
"""
import pathlib
import sys

KEYS = ("autostart", "install_winfsp", "delete_settings", "still_running", "winfsp_refused", "winfsp_failed",
        "winfsp_missing")


def main():
    folder = pathlib.Path(__file__).parent.parent / "nxbridge" / "lang"
    lines = ["[CustomMessages]"]
    for path in sorted(folder.glob("*.txt")):
        texts = dict(line.split(" = ", 1) for line in path.read_text("utf-8").splitlines())
        # Names of languages have no hyphens there, and % starts a placeholder.
        name = path.stem.replace("-", "")
        lines += [f"{name}.{key}={texts[key].replace('%', '%%').replace('{}', '%1')}" for key in KEYS]
    pathlib.Path(sys.argv[1]).write_text("\n".join(lines) + "\n", "utf-8-sig")


if __name__ == "__main__":
    main()
