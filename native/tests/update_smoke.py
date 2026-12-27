"""Run the packaged updater against a loopback manifest and a disposable installation."""
import argparse
import ctypes as ct
from ctypes import wintypes as w
from functools import partial
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import threading
import time
import zipfile

import psutil
from smoke import ROOT, user, window

FILES = ("IMM-Pan-Auto.exe", "IMM-Core.exe", "IMM-Login.exe", "update.exe")


def release_bytes(package):
    """The V3 installer requires one directory named after the ZIP."""
    assert Path(str(package) + ".sha256").read_bytes().strip() == (
        hashlib.sha256(package.read_bytes()).hexdigest() + "  " + package.name
    ).encode("ascii")
    with zipfile.ZipFile(package) as archive:
        paths = {p.replace("\\", "/"): p for p in archive.namelist()}
        assert len(archive.infolist()) == len(FILES)
        assert set(paths) == {f"{package.stem}/{name}" for name in FILES}
        return {name: archive.read(paths[f"{package.stem}/{name}"]) for name in FILES}


def confirm(updater, expect_rejection=False):
    """Only interact with this test updater's own modal windows."""
    user.FindWindowExW.restype = w.HWND
    user.GetDlgItem.restype = w.HWND
    accepted = False
    for _ in range(150):
        hwnd = None
        while hwnd := user.FindWindowExW(None, hwnd, "#32770", "IMM-Pan-Auto"):
            owner = w.DWORD()
            user.GetWindowThreadProcessId(hwnd, ct.byref(owner))
            if owner.value != updater.pid or not user.IsWindowVisible(hwnd):
                continue
            if user.GetDlgItem(hwnd, 6) and not accepted:
                user.PostMessageW(hwnd, 0x111, 6, 0)
                if not expect_rejection:
                    return
                accepted = True
                break
            if user.GetDlgItem(hwnd, 1) or (accepted and not user.GetDlgItem(hwnd, 6)):
                message = ct.create_unicode_buffer(2048)
                user.GetDlgItemTextW(hwnd, 0xffff, message, len(message))
                user.PostMessageW(hwnd, 0x10, 0, 0)
                if accepted and expect_rejection and "SHA-256" in message.value:
                    return
                raise AssertionError(f"Unexpected updater message: {message.value}")
        if updater.poll() is not None:
            raise RuntimeError("Updater exited without asking about the test release")
        time.sleep(.1)
    raise TimeoutError("Update dialog")


def run(temp, package):
    installed = temp / "安装目录"
    web = temp / "serve"
    web.mkdir()
    installed.mkdir()
    expected = release_bytes(package)
    for name in FILES:
        (installed / name).write_bytes(expected[name])
    shutil.copyfile(package, web / "portable.zip")
    shutil.copyfile(str(package) + ".sha256", web / "portable.zip.sha256")
    # Lower only the numeric VERSIONINFO in this disposable GUI. The entire
    # downloaded set must match the actual packaged version and checksum.
    gui = installed / FILES[0]
    content = bytearray(gui.read_bytes())
    signature = bytes.fromhex("bd04effe00000100")
    assert content.count(signature) == 1
    struct.pack_into("<II", content, content.index(signature) + 8, 1 << 16, 0)
    gui.write_bytes(content)
    handler = partial(SimpleHTTPRequestHandler, directory=str(web))
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    url = f"http://127.0.0.1:{server.server_port}/"
    manifest = dict(version=(ROOT.parent / "VERSION").read_text().strip(),
                    archive_url=url + "portable.zip", checksum_url=url + "portable.zip.sha256",
                    notes="仅限本机的隔离更新测试")
    (web / "update.json").write_text(json.dumps(manifest), encoding="utf-8")
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = dict(os.environ, IMM_NATIVE_DATA=str(temp / "test-profile"),
               IMM_NATIVE_IMPORT=str(temp / "absent.db"), IMM_NATIVE_NO_TRAY="1",
               IMM_PAN_AUTO_UPDATE_BASE=url)

    def installed_processes():
        for proc in psutil.process_iter(["exe", "name"], ad_value=""):
            if proc.info["name"] in (*FILES, "installer.exe") and proc.info["exe"]:
                if Path(proc.info["exe"]).is_relative_to(installed):
                    yield proc

    def api(cmd):
        result = json.loads(subprocess.check_output([installed / FILES[1], "--api", cmd],
                            input=b"{}", env=env, timeout=15))
        assert result["ok"], result
        return result["data"]

    try:
        app = subprocess.Popen([gui], env=env)
        window(app)
        original = api("status")["pid"]
        time.sleep(.5)
        digest = web / "portable.zip.sha256"
        good = digest.read_bytes()
        digest.write_text("0" * 64 + "  portable.zip\n", encoding="ascii")
        bad = subprocess.Popen([installed / "update.exe"], env=env)
        confirm(bad, expect_rejection=True)
        bad.wait(15)
        assert app.poll() is None and api("status")["pid"] == original
        assert gui.read_bytes() == content and not list(installed.glob(".native-update-*"))
        print("PASS: invalid checksum left GUI, worker and original installation intact")
        digest.write_bytes(good)
        updater = subprocess.Popen([installed / "update.exe"], env=env)
        confirm(updater)
        assert updater.wait(15) == 0
        assert app.wait(12) == 0
        for _ in range(180):
            processes = list(installed_processes())
            if {p.name() for p in processes} == set(FILES[:2]) and not list(installed.glob(".native-update-*")):
                break
            time.sleep(.15)
        else:
            raise TimeoutError("Waiting for restart and installer cleanup")
        current = api("status")
        assert current["pid"] != original and not current["accounts"]
        for name in FILES:
            assert (installed / name).read_bytes() == expected[name]
        for p in processes:
            if p.name() == FILES[0]:
                user.PostMessageW(window(p), 0x10, 0, 0)
                p.wait(10)
        assert api("quit")
        assert not psutil.wait_procs(processes, timeout=10)[1]
        print("PASS: validated ZIP, stopped GUI/core, replaced four files, restarted and cleaned up")
    finally:
        server.shutdown()
        server.server_close()
        leftovers = list(installed_processes())
        for p in leftovers:
            if p.is_running():
                p.terminate()
        psutil.wait_procs(leftovers, timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("zip", type=Path)
    with tempfile.TemporaryDirectory() as folder:
        run(Path(folder), parser.parse_args().zip)
