#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 cpicoto
"""Uses the built application as a person would, with the fake receiver. Linux and Windows.

    xvfb-run dbus-run-session python3 e2e/run.py <datv-gui> <datv-fake-rx>
    python e2e/run.py <datv-gui.exe> <datv-fake-rx.exe>

Both are copied into one folder, as in a release package: the application finds the receivers beside
itself. Linux needs WebKitWebDriver (Ubuntu: webkitgtk-webdriver, before 26.04 webkit2gtk-driver);
Windows msedgedriver of the version of its WebView2, in the folder EDGEWEBDRIVER names or the PATH.
"""

import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

WINDOWS = os.name == "nt"
ADDRESS = "http://127.0.0.1:4444"
CARD = "//li[@class='card'][h2='datv-fake-rx']"
FIRST = "(//li[@class='row'])[1]"
# the driver is on this machine: no proxy
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def call(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(ADDRESS + path, data, method=method)
    try:
        with OPENER.open(request, timeout=30) as answer:
            return json.load(answer)["value"]
    except urllib.error.HTTPError as e:
        raise AssertionError(f"{method} {path}: {e.read().decode()}") from e


def wait(what, check, seconds=20):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if check():
            print("ok:", what, flush=True)
            return
        time.sleep(0.2)
    raise AssertionError(f"not in time: {what}")


class Window:
    """The application, through the driver."""

    def __init__(self, program):
        if WINDOWS:
            edge = {"binary": program, "args": [], "webviewOptions": {}}
            options = {"browserName": "webview2", "ms:edgeOptions": edge}
        else:
            options = {"webkitgtk:browserOptions": {"binary": program, "args": []}}
        answer = call("POST", "/session", {"capabilities": {"alwaysMatch": options}})
        self.path = "/session/" + answer["sessionId"]

    def run(self, script):
        return call("POST", self.path + "/execute/sync", {"script": script, "args": []})

    def shows(self, text):
        return text in self.run("return document.body.innerText")

    def element(self, xpath):
        found = call("POST", self.path + "/element", {"using": "xpath", "value": xpath})
        return f"{self.path}/element/{next(iter(found.values()))}"

    def click(self, xpath):
        call("POST", self.element(xpath) + "/click", {})

    def type(self, xpath, text):
        call("POST", self.element(xpath) + "/value", {"text": text})

    def handles(self):
        return call("GET", self.path + "/window/handles")

    def switch(self, handle):
        call("POST", self.path + "/window", {"handle": handle})


def start_driver(env):
    if WINDOWS:
        name = "msedgedriver.exe"
        folder = os.environ.get("EDGEWEBDRIVER")
        name = os.path.join(folder, name) if folder else name
    else:
        name = "WebKitWebDriver"
    return subprocess.Popen([name, "--port=4444"], env=env)


def count(program):
    """How many processes of a program are running."""
    if WINDOWS:
        command = ["tasklist", "/nh", "/fo", "csv", "/fi", f"imagename eq {program.name}"]
        listed = subprocess.run(command, stdout=subprocess.PIPE, text=True).stdout
        return listed.count(f'"{program.name}"')
    found = subprocess.run(["pgrep", "-f", f"^{program} "], stdout=subprocess.PIPE)
    return len(found.stdout.split())


def driver_ready():
    try:
        call("GET", "/status")
        return True
    except OSError:
        return False


def use(app, running):
    """`running` gives how many fake receivers are running."""
    wait("both radios", lambda: app.run("return document.querySelectorAll('option').length") == 3)
    app.type(CARD + "//input", "--freq 1262.5 --status-ms 200 --lock-after 0.5")
    app.click(CARD + "//button[.='Start']")
    wait("a receiver locks", lambda: app.shows("Locked") and app.shows("1262.5 MHz"))

    app.type(CARD + "//input", " --fail-after 1")
    app.click(CARD + "//button[.='Start']")
    wait("another one fails", lambda: app.shows("the fake radio was lost"))
    assert app.shows("Locked"), "the first one goes on"
    assert running() == 1

    main = app.handles()[0]
    app.click(FIRST + "//button[.='Log']")
    wait("its log opens", lambda: len(app.handles()) == 2)
    log = next(h for h in app.handles() if h != main)
    app.switch(log)
    wait("the log has the command line", lambda: app.shows("--json --stdin-watch"))
    app.switch(main)

    app.click(FIRST + "//button[.='Stop']")
    wait("it stops", lambda: app.shows("Stopped") and running() == 0)
    app.switch(log)
    wait("the log says so", lambda: app.shows("Stopped."))
    app.switch(main)
    app.click(FIRST + "//button[.='Start again']")
    wait("it starts again", lambda: running() == 1)


def main():
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        program, fake = (pathlib.Path(shutil.copy(p, folder)) for p in sys.argv[1:3])
        env = os.environ | {
            "XDG_CONFIG_HOME": folder,
            "TAURI_AUTOMATION": "true",
            "TAURI_WEBVIEW_AUTOMATION": "true",
        }
        env.pop("DATVTOOLS_DIR", None)
        driver = start_driver(env)
        try:
            wait("the driver", driver_ready)
            app = Window(str(program))
            use(app, lambda: count(fake))
            call("DELETE", app.path)
            wait("the receivers stop with the application", lambda: count(fake) == 0)
        finally:
            driver.kill()
            driver.wait()


if __name__ == "__main__":
    main()
