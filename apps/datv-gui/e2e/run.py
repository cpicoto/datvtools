#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 cpicoto
"""Uses the built application as a person would, with the fake receiver. Linux only.

    xvfb-run dbus-run-session python3 e2e/run.py <datv-gui> <datv-fake-rx>

Needs WebKitWebDriver (Ubuntu: webkitgtk-webdriver, before 26.04 webkit2gtk-driver).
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
    program, fake = (str(pathlib.Path(p).resolve(strict=True)) for p in sys.argv[1:3])
    with tempfile.TemporaryDirectory() as folder:
        # a folder of its own: other receivers may lie beside the fake one
        tool = shutil.copy(fake, folder)
        env = os.environ | {
            "DATVTOOLS_DIR": folder,
            "XDG_CONFIG_HOME": folder,
            "TAURI_AUTOMATION": "true",
            "TAURI_WEBVIEW_AUTOMATION": "true",
        }

        def running():
            found = subprocess.run(["pgrep", "-f", f"^{tool} "], stdout=subprocess.PIPE)
            return len(found.stdout.split())

        driver = subprocess.Popen(["WebKitWebDriver", "--port=4444"], env=env)
        try:
            wait("the driver", driver_ready)
            app = Window(program)
            use(app, running)
            call("DELETE", app.path)
            wait("the receivers stop with the application", lambda: running() == 0)
        finally:
            driver.kill()
            driver.wait()


if __name__ == "__main__":
    main()
