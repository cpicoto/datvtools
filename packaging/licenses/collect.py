#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Collects the licence texts of everything compiled into the released programs.

    python3 packaging/licenses/collect.py [--gui] <output folder> <program>...

Writes crates.txt (each crates.io crate the programs link on a released target, with its licence
texts) and rust-standard-library.html (the Rust project's own notices). With --gui also gui.txt: the
crates and npm packages in the desktop application (needs `npm ci` in apps/datv-gui). Run it from the
repository root. It fails if a crate has no licence text, so a release cannot go out without one.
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
# The application is only in the Windows packages.
GUI = pathlib.Path("apps/datv-gui")
GUI_TARGETS = ["x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"]
LICENCE_FILE = re.compile(r"^(licen[sc]e|copying|copyright|notice|unlicense)", re.I)

# Crates published without a licence file that are from the same source as another one with it.
SAME_AS = {"alloc-stdlib": "alloc-no-stdlib", "selectors": "cssparser"}
# Crates published without one, whose source has one: in texts/. Microsoft's WebView2 loader is
# linked from webview2-com-sys and has its own.
TEXTS = pathlib.Path("packaging/licenses/texts")
IN_TEXTS = {
    "webview2-com": ["webview2-rs.txt"],
    "webview2-com-macros": ["webview2-rs.txt"],
    "webview2-com-sys": ["webview2-rs.txt", "webview2-sdk.txt"],
}
# Crates published without one. They all declare MIT (dispatch2: MIT as one choice).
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


def linked(programs, manifest="Cargo.toml", targets=TARGETS):
    """(name, version) of every crate in the programs; build-time-only crates are left out."""
    found = set()
    for program in programs:
        for target in targets:
            tree = run("cargo", "tree", "--locked", "--manifest-path", str(manifest), "-p", program, "-e", "normal",
                       "--target", target, "--prefix", "none", "-f", "{p}")
            for line in tree.splitlines():
                if line.strip():
                    name, version = line.split()[:2]
                    found.add((name, version.lstrip("v")))
    return found


def texts(package, packages):
    name = package["name"]
    if name in SAME_AS:
        # there has to be one: a text from another source would be wrong
        package = next(p for p in packages if p["name"] == SAME_AS[name])
    if name in IN_TEXTS:
        return [(f, (TEXTS / f).read_text(encoding="utf-8").strip()) for f in IN_TEXTS[name]]
    folder = pathlib.Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir() if f.is_file() and LICENCE_FILE.match(f.name))
    found = [(f.name, f.read_text(encoding="utf-8").strip()) for f in files]
    found = [(name, text) for name, text in found if text]
    if found:
        return found
    if package["name"] in NO_FILE and re.search(r"\bMIT\b", package["license"] or ""):
        return [("MIT", MIT.format(authors=", ".join(package["authors"])))]
    sys.exit(f"{package['name']} {package['version']} has no licence text: add its text here")


def crates(programs, manifest="Cargo.toml", targets=TARGETS):
    """(line for the list, name, texts) of every third-party crate in the programs."""
    wanted = linked(programs, manifest, targets)
    metadata = json.loads(run("cargo", "metadata", "--locked", "--manifest-path", str(manifest),
                              "--format-version", "1"))
    # A package with no source is one of ours.
    packages = sorted((p for p in metadata["packages"]
                       if p["source"] and (p["name"], p["version"]) in wanted),
                      key=lambda p: (p["name"], p["version"]))
    if not packages:
        sys.exit("no third-party crates found")
    return [(f"{p['name']} {p['version']}: {p['license']}; "
             f"{p['repository'] or 'https://crates.io/crates/' + p['name']}",
             f"{p['name']} {p['version']}", texts(p, metadata["packages"])) for p in packages]


def npm_packages():
    """The same for the npm packages that end up in the application."""
    lock = json.loads((GUI / "package-lock.json").read_text(encoding="utf-8"))
    found = []
    for path, p in lock["packages"].items():
        if not path or p.get("dev"):
            continue
        name = path.split("node_modules/")[-1]
        files = sorted(f for f in (GUI / path).glob("*") if LICENCE_FILE.match(f.name))
        if not files:
            sys.exit(f"{name} {p['version']} has no licence text (was `npm ci` run?)")
        found.append((f"{name} {p['version']}: {p['license']}; https://www.npmjs.com/package/{name}",
                      f"{name} {p['version']}",
                      [(f.name, f.read_text(encoding="utf-8").strip()) for f in files]))
    return found


def write(file, title, packages):
    bodies = {}  # licence text -> the packages and files it comes from
    for _, name, found in packages:
        for file_name, text in found:
            bodies.setdefault(text, []).append(f"{name} ({file_name})")
    rule = "=" * 80
    parts = [f"{title}, and their licences.\n"
             "Not every program or system uses all of them. A text shared by several of them\n"
             "appears once, under their names.\n",
             "\n".join(line for line, _, _ in packages) + "\n"]
    for text, users in bodies.items():
        parts.append(f"{rule}\n" + "\n".join(users) + f"\n{rule}\n\n{text}\n")
    file.write_text("\n".join(parts), encoding="utf-8", newline="\n")
    print(f"{file.name}: {len(packages)} packages, {len(bodies)} texts")


def main():
    arguments = sys.argv[1:]
    gui = "--gui" in arguments
    if gui:
        arguments.remove("--gui")
    if len(arguments) < 2:
        sys.exit(__doc__)
    out = pathlib.Path(arguments[0])
    out.mkdir(parents=True, exist_ok=True)
    write(out / "crates.txt", "Third-party crates in the datvtools programs", crates(arguments[1:]))
    if gui:
        manifest = GUI / "src-tauri/Cargo.toml"
        write(out / "gui.txt", "Third-party code in the desktop application, datv-gui",
              crates(["datv-gui"], manifest, GUI_TARGETS) + npm_packages())
    sysroot = pathlib.Path(run("rustc", "--print", "sysroot").strip())
    shutil.copyfile(sysroot / "share/doc/rust/COPYRIGHT-library.html",
                    out / "rust-standard-library.html")


main()
