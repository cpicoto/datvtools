#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Collects the licence texts of everything compiled into the released programs.

    python3 packaging/licenses/collect.py <output folder> <program>...

Writes crates.txt (each crates.io crate the programs link on a released target, with its licence
texts) and rust-standard-library.html (the Rust project's own notices). Run it from the repository
root. It fails if a crate has no licence text, so a release cannot go out without one.
"""
import json
import pathlib
import re
import shutil
import subprocess
import sys

# The targets in .github/workflows/release.yml.
TARGETS = [
    "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin", "x86_64-apple-darwin",
]
LICENCE_FILE = re.compile(r"^(licen[sc]e|copying|copyright|notice|unlicense)", re.I)

# Crates published without a licence file. They all declare MIT (dispatch2: MIT as one choice).
NO_FILE = {"block2", "dispatch2", "objc2", "objc2-encode"}
MIT = """MIT License

Copyright (c) {authors}
(The published crate has no licence file. The names are the authors in its Cargo.toml and the
text is the standard one of the MIT licence it declares.)

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT
OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def run(*args):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE, encoding="utf-8").stdout


def linked(programs):
    """(name, version) of every crate in the programs; build-time-only crates are left out."""
    found = set()
    for program in programs:
        for target in TARGETS:
            tree = run("cargo", "tree", "--locked", "-p", program, "-e", "normal",
                       "--target", target, "--prefix", "none", "-f", "{p}")
            for line in tree.splitlines():
                if line.strip():
                    name, version = line.split()[:2]
                    found.add((name, version.lstrip("v")))
    return found


def texts(package):
    folder = pathlib.Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir() if f.is_file() and LICENCE_FILE.match(f.name))
    found = [(f.name, f.read_text(encoding="utf-8").strip()) for f in files]
    found = [(name, text) for name, text in found if text]
    if found:
        return found
    if package["name"] in NO_FILE and re.search(r"\bMIT\b", package["license"] or ""):
        return [("MIT", MIT.format(authors=", ".join(package["authors"])))]
    sys.exit(f"{package['name']} {package['version']} has no licence text: add its text here")


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    out = pathlib.Path(sys.argv[1])
    wanted = linked(sys.argv[2:])
    metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1"))
    # A package with no source is one of ours.
    packages = sorted((p for p in metadata["packages"]
                       if p["source"] and (p["name"], p["version"]) in wanted),
                      key=lambda p: (p["name"], p["version"]))
    if not packages:
        sys.exit("no third-party crates found")

    bodies = {}  # licence text -> the crates and files it comes from
    listing = []
    for p in packages:
        listing.append(f"{p['name']} {p['version']}: {p['license']}; "
                       f"{p['repository'] or 'https://crates.io/crates/' + p['name']}")
        for name, text in texts(p):
            bodies.setdefault(text, []).append(f"{p['name']} {p['version']} ({name})")

    rule = "=" * 80
    parts = ["Third-party crates in the datvtools programs, and their licences.\n"
             "Not every program or system uses all of them. A text shared by several crates\n"
             "appears once, under their names.\n", "\n".join(listing) + "\n"]
    for text, users in bodies.items():
        parts.append(f"{rule}\n" + "\n".join(users) + f"\n{rule}\n\n{text}\n")

    out.mkdir(parents=True, exist_ok=True)
    (out / "crates.txt").write_text("\n".join(parts), encoding="utf-8", newline="\n")
    sysroot = pathlib.Path(run("rustc", "--print", "sysroot").strip())
    shutil.copyfile(sysroot / "share/doc/rust/COPYRIGHT-library.html",
                    out / "rust-standard-library.html")
    print(f"{len(packages)} crates, {len(bodies)} texts")


main()
