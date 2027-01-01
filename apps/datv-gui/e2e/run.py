#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 cpicoto
"""Uses the built application as a person would, with the fake receiver. Linux and Windows.

    xvfb-run dbus-run-session python3 e2e/run.py <datv-gui> <datv-fake-rx>
    python e2e/run.py <datv-gui.exe> <datv-fake-rx.exe>

Both are copied into one folder, as in a release package: the application finds the receivers beside
itself. Linux needs WebKitWebDriver (Ubuntu: webkitgtk-webdriver, before 26.04 webkit2gtk-driver);
on Windows the msedgedriver of the WebView2's own version is downloaded from Microsoft.
As an administrator, Windows also needs the registry value that .github/workflows/gui.yml sets.
"""

import ctypes
import io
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
import zipfile

WINDOWS = os.name == "nt"
DEBUG_PORT = 9333
DRIVERS = "https://msedgedriver.microsoft.com"
ADDRESS = "http://127.0.0.1:4444"
CARD = "//li[@class='card'][h2='datv-fake-rx']"
FIRST = "(//li[@class='row'])[1]"
# the driver is on this machine: no proxy
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def call(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(ADDRESS + path, data, method=method)
    try:
        with OPENER.open(request, timeout=90) as answer:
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

    process = None
    driver = None
    version = None

    def __init__(self, program, env):
        try:
            self.start(program, env)
        except BaseException:
            self.close()
            raise

    def start(self, program, env):
        if WINDOWS:
            # started here, and not by the driver, which waits without a word if something is wrong
            debug = {"WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS": f"--remote-debugging-port={DEBUG_PORT}"}
            self.process = subprocess.Popen([program], env=env | debug)
            wait("the application's WebView2", self.webview)
            # another version than the WebView2's refuses it, and the one installed beside Edge can be
            self.start_driver(fetch_driver(self.version, pathlib.Path(program).parent), env)
            edge = {"debuggerAddress": f"127.0.0.1:{DEBUG_PORT}"}
            options = {"browserName": "webview2", "ms:edgeOptions": edge}
        else:
            self.start_driver("WebKitWebDriver", env)
            options = {"webkitgtk:browserOptions": {"binary": program, "args": []}}
        answer = call("POST", "/session", {"capabilities": {"alwaysMatch": options}})
        self.path = "/session/" + answer["sessionId"]

    def start_driver(self, program, env):
        self.driver = subprocess.Popen([program, "--port=4444"], env=env)
        wait("the driver", driver_ready)

    def close(self):
        """Leaves nothing of it running, however far it came."""
        for process in (self.process, self.driver):
            if process:
                process.kill()
                process.wait()

    def webview(self):
        """Whether it shows the application's page. Notes its version, which the driver has to match."""
        assert self.process.poll() is None, f"it ended with {self.process.returncode}"
        address = f"http://127.0.0.1:{DEBUG_PORT}/json/"
        try:
            pages = json.load(OPENER.open(address + "list", timeout=5))
            version = json.load(OPENER.open(address + "version", timeout=5))
        except OSError:
            return False
        pages = [p["url"] for p in pages if p["type"] == "page" and p["url"] != "about:blank"]
        if pages:
            print(version["Browser"], pages)
            self.version = version["Browser"].partition("/")[2]
        return bool(pages)

    def end(self):
        """Ends the application: as the Task Manager does on Windows, by its driver on Linux."""
        if self.process:
            self.process.kill()
        else:
            call("DELETE", self.path)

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


def fetch_driver(version, folder):
    """Microsoft's msedgedriver of this version, for the x64 processor this test runs on."""
    with urllib.request.urlopen(f"{DRIVERS}/{version}/edgedriver_win64.zip", timeout=90) as answer:
        archive = zipfile.ZipFile(io.BytesIO(answer.read()))
    return archive.extract("msedgedriver.exe", folder)


def count(program):
    """How many processes of a program are running."""
    if WINDOWS:
        command = ["tasklist", "/nh", "/fo", "csv", "/fi", f"imagename eq {program.name}"]
        listed = subprocess.run(command, stdout=subprocess.PIPE, text=True).stdout
        return listed.count(f'"{program.name}"')
    found = subprocess.run(["pgrep", "-f", f"^{program} "], stdout=subprocess.PIPE)
    return len(found.stdout.split())


def windows(title):
    """Windows' handles of the top windows with this title."""
    find = ctypes.windll.user32.FindWindowExW
    find.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_wchar_p, ctypes.c_wchar_p]
    find.restype = ctypes.c_void_p
    found = []
    while handle := find(None, found[-1] if found else None, None, title):
        found.append(handle)
    return found


def close_twice():
    """Closing twice, as the taskbar can, asks once."""
    (window,) = windows("datvtools receivers")
    close = ctypes.windll.user32.PostMessageW
    close.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_size_t, ctypes.c_ssize_t]
    wm_close = 0x10
    close(window, wm_close, 0, 0)
    wait("it asks before it closes", lambda: windows("Stop the receivers?"))
    close(window, wm_close, 0, 0)
    time.sleep(2)
    assert len(windows("Stop the receivers?")) == 1, "it asks once"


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
        app = Window(str(program), env)
        try:
            use(app, lambda: count(fake))
            if WINDOWS:
                close_twice()
            app.end()
            wait("the receivers stop with the application", lambda: count(fake) == 0)
        finally:
            app.close()


if __name__ == "__main__":
    main()
