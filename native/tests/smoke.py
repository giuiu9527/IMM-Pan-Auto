"""Windows GUI and process lifecycle checks, isolated from the user's database and accounts."""
import argparse
import ctypes as ct
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time

import psutil
from PIL import ImageGrab

ROOT = Path(__file__).resolve().parents[1]
user = ct.windll.user32
user.SetProcessDPIAware()
user.FindWindowW.restype = w.HWND
user.FindWindowExW.restype = w.HWND


def matching_window(pid, title):
    hwnd = None
    while hwnd := user.FindWindowExW(None, hwnd, None, title):
        owner = w.DWORD()
        user.GetWindowThreadProcessId(hwnd, ct.byref(owner))
        if pid == owner.value:
            return hwnd
    return None


def window(process):
    for _ in range(120):
        hwnd = matching_window(process.pid, "IMM-Pan-Auto  ·  网盘自动转存")
        if hwnd:
            return hwnd
        if not psutil.pid_exists(process.pid):
            raise RuntimeError("GUI closed unexpectedly")
        time.sleep(.08)
    raise TimeoutError("GUI startup")


def memory(process):
    p = psutil.Process(process.pid)
    mem = p.memory_info()
    print(f"{process.pid} private={mem.private/1048576:.2f} MiB, "
          f"working set={mem.rss/1048576:.2f} MiB, handles={p.num_handles()}, threads={p.num_threads()}", flush=True)
    return mem.private, p.num_handles(), p.num_threads()


def idle_sample(process, seconds):
    p = psutil.Process(process.pid)
    start = time.monotonic()
    before = p.cpu_times()
    while time.monotonic() - start < seconds:
        time.sleep(max(0, min(30, seconds - (time.monotonic() - start))))
        assert p.is_running()
        memory(process)
    delta = time.monotonic() - start
    after = p.cpu_times()
    cpu = (after.user + after.system) - (before.user + before.system)
    print(f"Idle {delta:.1f} s, process CPU time {cpu:.4f} s, {100*cpu/delta:.3f}% of one CPU", flush=True)


def tray_reopen(core):
    hwnd = matching_window(core.pid, None)
    while hwnd:
        buf = ct.create_unicode_buffer(256)
        user.GetClassNameW(hwnd, buf, len(buf))
        if buf.value.startswith("IMM-Pan-Auto-Native-"):
            break
        while hwnd := user.FindWindowExW(None, hwnd, None, None):
            pid = w.DWORD()
            user.GetWindowThreadProcessId(hwnd, ct.byref(pid))
            if pid.value == core.pid:
                break
    assert hwnd, "Tray window not found"
    assert user.PostMessageW(hwnd, 0x8009, 1, 0x202)
    for _ in range(80):
        for child in psutil.Process(core.pid).children():
            if child.name() == "IMM-Pan-Auto.exe":
                try:
                    user.PostMessageW(window(child), 0x10, 0, 0)
                    assert child.wait(10) == 0
                    print("PASS: tray callback reopened the GUI", flush=True)
                    return
                finally:
                    if child.is_running():
                        child.terminate()
        time.sleep(.1)
    raise TimeoutError("Tray reopen failed")


def click(hwnd, x, y):
    factor = user.GetDpiForWindow(hwnd) / 96
    point = round(x * factor) | (round(y * factor) << 16)
    pos = w.POINT(round(x * factor), round(y * factor))
    old = w.POINT()
    user.GetCursorPos(ct.byref(old))
    user.ClientToScreen(hwnd, ct.byref(pos))
    try:
        user.SetCursorPos(pos.x, pos.y)
        for event, key in ((0x200, 0), (0x201, 1), (0x202, 0)):
            user.PostMessageW(hwnd, event, key, point)
            time.sleep(.055)
    finally:
        user.SetCursorPos(old.x, old.y)


def run(temp, options):
    # This profile is new and owns no network credentials. Never enable a real transfer.
    env = dict(os.environ, IMM_NATIVE_DATA=str(temp), IMM_NATIVE_IMPORT=str(temp / "missing.db"),
               LOGNAME=f"native-offline-fixture-{os.getpid()}")
    if options.no_tray:
        env["IMM_NATIVE_NO_TRAY"] = "1"
    directory = options.directory
    exe = directory / "IMM-Core.exe"
    gui = directory / "IMM-Pan-Auto.exe"

    def api(name, **args):
        proc = subprocess.run([exe, "--api", name], env=env, capture_output=True,
                              input=json.dumps(args).encode(), timeout=20)
        result = json.loads(proc.stdout)
        assert result["ok"], result.get("error", "request failed")
        assert proc.returncode == 0
        return result["data"]

    core = subprocess.Popen([exe], env=env)
    app = None
    try:
        assert api("status")["pid"] == core.pid
        assert subprocess.call([exe, "--headless"], env=env, timeout=10) == 0
        if options.fixture:
            with sqlite3.connect(temp / "native.db") as db:
                db.execute("INSERT INTO accounts VALUES(1, 'baidu', '测试账号', x'00', 1)")
                for i, name in enumerate(["每周课程", "资料归档", "群文件备份"]):
                    db.execute("INSERT INTO tasks(account_id,kind,note,link,target_dir,interval,enabled,last_run,fail_count) "
                               "VALUES(1,'share',?,'','/我的资源/同步','hourly',?,unixepoch()-600,?)",
                               (name, int(i != 1), int(i == 2)))
                db.execute("INSERT INTO logs(ts,task_id,level,message) VALUES(unixepoch(),1,'ok','同步完成，新增 3 项')")
            db.close()
        initial = memory(core)
        for i in range(options.cycles):
            app = subprocess.Popen([gui], env=env)
            hwnd = window(app)
            time.sleep(.75 if i == 0 else .25)
            if not i:
                if options.compact:
                    factor = user.GetDpiForWindow(hwnd) / 96
                    user.SetWindowPos(hwnd, 0, 0, 0, round(factor * 1080), round(factor * 680), 6)
                    time.sleep(.25)
                memory(app)
                assert subprocess.call([gui], env=env, timeout=8) == 0
                if options.screens:
                    options.screens.mkdir(exist_ok=True, parents=True)
                    for j, page in enumerate([0, 1, 3, 2, 8, 4, 5, 9, 6, 7]):
                        if j:
                            click(hwnd, 92, 106 + j * 48 + (28 if j >= 5 else 0))
                            time.sleep(.28)
                        shot = ImageGrab.grab(window=hwnd)
                        shot.thumbnail((1000, 680))
                        shot.save(options.screens / f"screen-{page}.png")
            user.PostMessageW(hwnd, 0x10, 0, 0)
            assert app.wait(10) == 0
            assert api("status")["pid"] == core.pid
        if not options.no_tray:
            tray_reopen(core)
            assert api("status")["pid"] == core.pid
        print(f"After {options.cycles} GUI cycles:", flush=True)
        memory(core)
        for i in range(1, options.reads + 1):
            assert api("status")["pid"] == core.pid
            if i % max(1, options.reads // 4) == 0:
                print(f"After {i} reads:", flush=True)
                memory(core)
        if options.fixture:
            # Queue a deliberately invalid, offline account with the UI gone. The
            # worker must record the failure, back off and release the run marker.
            assert api("run", id=2)
            for _ in range(60):
                task = api("task", id=2)
                if task["fail_count"] == 1:
                    break
                time.sleep(.05)
            assert task["fail_count"] == 1
            assert api("logs", query="#2")[0]["level"] == "error"
            assert api("reset", id=2)
            assert api("task", id=2)["fail_count"] == 0
            print("PASS: closed-window task execution and failure recovery", flush=True)
            # Reset leaves last_run=0; enabling this fixture must wake the
            # scheduler with the UI still closed, without a manual run request.
            assert api("toggle", id=2)
            for _ in range(60):
                task = api("task", id=2)
                if task["fail_count"] == 1:
                    break
                time.sleep(.05)
            assert task["fail_count"] == 1 and task["last_run"] > 0
            latest = api("logs", query="#2")
            assert latest[0]["run_id"] != latest[1]["run_id"]
            print("PASS: automatic execution with GUI closed", flush=True)
        if options.idle:
            idle_sample(core, options.idle)
        private, handles, threads = memory(core)
        assert handles < initial[1] + 25 and threads < initial[2] + 4
        assert private < initial[0] + 8 * 1024 ** 2
        assert api("quit")
        assert core.wait(12) == 0
        print("PASS", flush=True)
    finally:
        for p in (app, core):
            if p is not None and p.poll() is None:
                p.terminate()
                p.wait(10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--directory", type=Path, default=ROOT / "target/release")
    parser.add_argument("--fixture", action="store_true")
    parser.add_argument("--no-tray", action="store_true")
    parser.add_argument("--screens", type=Path)
    parser.add_argument("--compact", action="store_true")
    parser.add_argument("--idle", type=int, default=0)
    parser.add_argument("--cycles", type=int, default=1)
    parser.add_argument("--reads", type=int, default=5)
    with tempfile.TemporaryDirectory() as folder:
        run(Path(folder), parser.parse_args())
