"""Puts together the files of a release from what CI has built.

Usage: python tools/package_release.py <folder with the artifacts> <new folder>
       python tools/package_release.py --version

Fails if anything is missing, changed, or not meant to be released.
"""
import hashlib
import re
import shutil
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MODULE = "atmosphere/contents/42004E5842524700"
SWITCH = {f"{MODULE}/exefs.nsp", f"{MODULE}/flags/boot2.flag", "LICENSE", "THIRD-PARTY.txt"}


def version():
    """All packages have the same."""
    found = {
        re.search(r'^version = "([^"]+)"', path.read_text(encoding="utf-8"), re.M)[1]
        for path in (ROOT / "windows").glob("*/Cargo.toml")
    }
    if len(found) != 1:
        sys.exit(f"different versions: {sorted(found)}")
    return found.pop()


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check(folder, wanted):
    """Compares a folder with the list of hashes that was made when it was built."""
    files = {p.relative_to(folder).as_posix() for p in folder.rglob("*") if p.is_file()}
    if files != wanted | {"SHA256SUMS"}:
        sys.exit(f"{folder}: unexpected files: {sorted(files ^ (wanted | {'SHA256SUMS'}))}")
    sums = {}
    for line in (folder / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        value, name = re.fullmatch(r"([0-9a-f]{64}) [ *](?:\./)?(.+)", line).groups()
        sums[name] = value
    if sums != {name: sha256(folder / name) for name in wanted}:
        sys.exit(f"{folder}: not what was built")


def main():
    if sys.argv[1:] == ["--version"]:
        print(version())
        return
    built, out = map(Path, sys.argv[1:])
    if {p.name for p in built.iterdir()} != {"nx-bridge-switch", "nx-bridge-windows", "nx-bridge-setup"}:
        sys.exit("unexpected artifacts")
    out.mkdir()

    check(built / "nx-bridge-switch", SWITCH)
    with zipfile.ZipFile(out / "nx-bridge-switch.zip", "w", zipfile.ZIP_DEFLATED) as archive:
        for file in sorted(SWITCH):
            # The same files give the same archive.
            info = zipfile.ZipInfo(file, (2020, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            archive.writestr(info, (built / "nx-bridge-switch" / file).read_bytes())

    setup = built / "nx-bridge-setup"
    if [p.name for p in setup.iterdir()] != ["nx-bridge-setup.exe"]:
        sys.exit(f"{setup}: unexpected files")
    shutil.copyfile(setup / "nx-bridge-setup.exe", out / "nx-bridge-setup.exe")

    lines = [f"{sha256(p)}  {p.name}\n" for p in sorted(out.iterdir())]
    (out / "SHA256SUMS").write_text("".join(lines), encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
