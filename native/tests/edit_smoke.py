"""Exercise the real Slint editor on one paused, offline legacy task."""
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

from smoke import ImageGrab, ROOT, click, user, window


def run(tmp, directory, screens):
    old = tmp / "fixture.db"
    db = sqlite3.connect(old)
    db.executescript("""
        CREATE TABLE accounts(id,provider,username,cookies,is_active);
        INSERT INTO accounts VALUES(1,'baidu','演示账号','{}',1);
        CREATE TABLE tasks(id,account_id,kind,interval,enabled,target_dir,link,note,ad_skip);
        INSERT INTO tasks VALUES(1,1,'share','1m',1,'/示例','https://pan.baidu.com/s/1fixture','测试旧版频率',0);
        CREATE TABLE transferred(task_id,fs_key,name,ts);
        INSERT INTO transferred VALUES(1,'a_1','sample',123);
    """)
    db.close()
    name = f"native-offline-editor-{os.getpid()}"
    kernel = ct.windll.kernel32
    kernel.CreateMutexW.restype = w.HANDLE
    kernel.CloseHandle.argtypes = [w.HANDLE]
    lock = kernel.CreateMutexW(None, 0, f"Local\\IMM-Pan-Auto-GUI-Mutex-{name}")
    assert lock
    env = dict(os.environ, IMM_NATIVE_DATA=str(tmp / "profile"), IMM_NATIVE_NO_TRAY="1",
               IMM_NATIVE_IMPORT=str(old), LOGNAME=name)
    exe = directory / "IMM-Core.exe"

    def api(cmd):
        result = subprocess.run([exe, "--api", cmd], input=b'{"id":1}', env=env, timeout=12, capture_output=True)
        return json.loads(result.stdout)

    core = subprocess.Popen([exe], env=env)
    gui = None
    try:
        state = api("status")["data"]
        assert state["legacy"] and not state["tasks"][0]["enabled"]
        assert not api("run")["ok"] and not api("toggle")["ok"]
        gui = subprocess.Popen([directory / "IMM-Pan-Auto.exe"], env=env)
        hwnd = window(gui)
        time.sleep(.7)
        rect = w.RECT()
        user.GetClientRect(hwnd, ct.byref(rect))
        scale = user.GetDpiForWindow(hwnd) / 96
        width, height = rect.right / scale, rect.bottom / scale
        click(hwnd, width - 197, 225)  # Edit first task.
        time.sleep(.4)
        if screens:
            screens.mkdir(parents=True, exist_ok=True)
            shot = ImageGrab.grab(window=hwnd)
            shot.thumbnail((1000, 680))
            shot.save(screens / "edit.png")
        click(hwnd, 368, 365)  # Enable advertising filter.
        click(hwnd, width - 94, height - 98)
        time.sleep(.5)
        task = api("task")["data"]
        assert task["interval"] == "1m" and task["enabled"] == 0
        assert task["ad_skip"] == 1 and task["note"] == "测试旧版频率"
        assert api("status")["data"]["stats"]["saved"] == 1
        print("PASS: legacy guard, editor save, old interval and deduplication retained")
    finally:
        if gui is not None and gui.poll() is None:
            user.PostMessageW(window(gui), 0x10, 0, 0)
            gui.wait(8)
        if core.poll() is None:
            api("quit")
            core.wait(8)
        kernel.CloseHandle(lock)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--directory", type=Path, default=ROOT / "target/release")
    parser.add_argument("--screens", type=Path)
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        run(Path(folder), options.directory, options.screens)
