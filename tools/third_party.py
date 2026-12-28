"""Prints the licence texts of everything that is part of the Windows programs.

Usage: python tools/third_party.py > THIRD-PARTY.txt
Fails if a licence is not known to be compatible, or a text is missing.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ALLOWED = {"MIT", "MIT-0", "Apache-2.0", "ISC", "BSD-3-Clause", "Unicode-3.0", "Unlicense"}
TEXT_NAME = re.compile(r"(licen[cs]e|copying|notice|copyright|unlicense)", re.IGNORECASE)


def shipped_packages(meta):
    """What the programs depend on, without what only builds or tests them."""
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    packages = {p["id"]: p for p in meta["packages"]}
    todo = [i for i, p in packages.items() if p["name"] == "nxbridge"]
    found = set()
    while todo:
        i = todo.pop()
        if i not in found:
            found.add(i)
            todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    return sorted((packages[i] for i in found if packages[i]["source"]), key=lambda p: (p["name"], p["version"]))


def texts_of(package):
    folder = Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir() if f.is_file() and TEXT_NAME.match(f.name))
    return [f.read_text("utf-8", "replace").strip() for f in files]


def main():
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    command = ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", "x86_64-pc-windows-msvc"]
    meta = json.loads(subprocess.run(command, cwd=ROOT / "windows", stdout=subprocess.PIPE, check=True).stdout)
    packages = shipped_packages(meta)
    # Some packages leave the text to another one from the same repository.
    by_repository = {p["repository"]: texts_of(p) for p in packages if p["repository"] and texts_of(p)}
    problems = []
    for p in packages:
        licence = p["license"] or ""
        names = set(re.findall(r"[\w.-]+", licence)) - {"AND", "OR"}
        texts = texts_of(p) or by_repository.get(p["repository"], [])
        if not names or not names <= ALLOWED:
            problems.append(f"{p['name']}: check the licence {licence!r}")
        if not texts:
            problems.append(f"{p['name']}: no licence text")
        print("=" * 78, f"{p['name']} {p['version']} ({licence})", p["repository"] or "", "", sep="\n")
        print("\n\n".join(texts), end="\n\n")
    if problems:
        sys.exit("\n".join(problems))


if __name__ == "__main__":
    main()
