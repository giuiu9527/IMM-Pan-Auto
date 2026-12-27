"""Upgrade actual V3 releases in disposable installations, never the user's copy."""
import argparse
from contextlib import contextmanager
from functools import partial
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import time
import urllib.request
import zipfile

import psutil

from smoke import ROOT, user, window
from update_smoke import FILES, confirm, release_bytes


@contextmanager
def source(temp, package, online):
    version = (ROOT.parent / "VERSION").read_text().strip()
    if online:
        base = "https://1836258598.cdn.123clouddisk.com/1836258598/IMM-%E8%BD%AF%E4%BB%B6/IMM-Pan-Auto/"
        with urllib.request.urlopen(base + "update.json", timeout=20) as r:
            manifest = json.load(r)
        assert manifest["version"] == version and not manifest.get("force")
        assert manifest["archive_url"] == base + package.name
        assert manifest["checksum_url"] == base + package.name + ".sha256"
        with urllib.request.urlopen(manifest["checksum_url"], timeout=20) as r:
            assert r.read().split()[0].decode() == hashlib.sha256(package.read_bytes()).hexdigest()
        # No override: rely on the actual URL embedded in the previous release.
        yield None
        return
    web = temp / "web"
    web.mkdir()
    handler = partial(SimpleHTTPRequestHandler, directory=str(web))
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        base = f"http://127.0.0.1:{server.server_port}/"
        (web / package.name).write_bytes(package.read_bytes())
        checksum = package.name + ".sha256"
        (web / checksum).write_bytes(Path(str(package) + ".sha256").read_bytes())
        (web / "update.json").write_text(json.dumps(dict(
            version=version, archive_url=base + package.name, checksum_url=base + checksum,
            notes="隔离升级测试",
        )), encoding="utf-8")
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield base
        finally:
            server.shutdown()


def upgrade(temp, old, package, base):
    expected = release_bytes(package)
    digest = Path(str(old) + ".sha256").read_text(encoding="utf-8-sig").split()[0]
    assert hashlib.sha256(old.read_bytes()).hexdigest() == digest
    target = temp / "升级 测试"
    with zipfile.ZipFile(old) as archive:
        archive.extractall(target)
    if (target / old.stem).is_dir():
        target = target / old.stem
    native = (target / FILES[1]).exists()
    assert (target / FILES[0]).is_file() and (target / FILES[3]).is_file()
    profile = temp / "profile"
    profile.mkdir()
    env = dict(os.environ, APPDATA=str(profile), TEMP=str(temp), TMP=str(temp),
               LOGNAME=f"imm-upgrade-test-{os.getpid()}", IMM_NATIVE_NO_TRAY="1",
               IMM_PAN_AUTO_DISABLE_UPDATE="1")
    for k in ("IMM_NATIVE_DATA", "IMM_NATIVE_IMPORT", "IMM_PAN_AUTO_UPDATE_BASE", "PAN_AUTO_UPDATE_BASE"):
        env.pop(k, None)
    if base:
        env["IMM_PAN_AUTO_UPDATE_BASE"] = base
    data = profile / "IMM-Pan-Auto"
    legacy = data / "imm_pan_auto.db"
    current = data / "Native/native.db"

    def processes():
        return [p for p in psutil.process_iter(["exe", "name"], ad_value="")
                if p.info["name"] in (*FILES, "installer.exe") and p.info["exe"]
                and Path(p.info["exe"]).is_relative_to(target)]

    def api(cmd):
        return json.loads(subprocess.check_output(
            [target / FILES[1], "--api", cmd], env=env, input=b"{}", timeout=15))["data"]

    try:
        # Use V3 to create the real schema. The account has no credentials and
        # the task is not due for a day, even if the updater takes a long time.
        app = subprocess.Popen([target / FILES[0]], cwd=target, env=env)
        path = current if native else legacy
        for _ in range(200):
            if path.exists() and path.stat().st_size > 0:
                with sqlite3.connect(path) as db:
                    ready = db.execute("SELECT 1 FROM sqlite_master WHERE name='transferred'").fetchone()
                db.close()
                if ready:
                    break
            assert app.poll() is None
            time.sleep(.1)
        else:
            raise TimeoutError("V3 database creation")
        with sqlite3.connect(path) as db:
            db.execute("INSERT INTO accounts(id,provider,username,cookies,is_active) VALUES(1,'baidu','测试',?,1)",
                       (b"offline" if native else "{}",))
            db.execute("INSERT INTO tasks(id,account_id,kind,interval,target_dir,enabled,last_run) "
                       "VALUES (9,1,'share','daily','/测试',1,?)", (int(time.time()),))
            db.execute("INSERT INTO transferred(task_id,fs_key,name,ts) VALUES(9,'a_1','fixture',1)")
        db.close()
        updater = subprocess.Popen([target / FILES[3], *([] if native else ["--auto"])],
                                   cwd=target, env=env)
        if native:
            confirm(updater)
        # V3 hands off to cmd /c. Its batch file can terminate the original
        # executables; check the actual installed files and the restarted UI.
        update_exit = updater.wait(150)
        gui_exit = app.wait(30)
        print(f"Previous updater exit={update_exit:#x}, GUI exit={gui_exit:#x}", flush=True)
        if native:
            assert update_exit == gui_exit == 0
        for _ in range(250):
            active = {p.name(): p for p in processes()}
            if (current.is_file() and set(active) == set(FILES[:2])
                    and not list(target.glob(".native-update-*"))):
                break
            time.sleep(.15)
        else:
            if (target / "update.log").exists():
                print((target / "update.log").read_text(encoding="utf-8", errors="replace")[-1200:])
            raise TimeoutError("Waiting for V4 to restart")
        for name, content in expected.items():
            assert (target / name).read_bytes() == content, name
        hwnd = window(active[FILES[0]])
        state = api("status")
        assert state["pid"] == active[FILES[1]].pid and not state["legacy"]
        assert len(state["accounts"]) == len(state["tasks"]) == state["stats"]["saved"] == 1
        assert state["tasks"][0]["enabled"] == int(native)
        assert state["tasks"][0]["target_dir"] == "/测试"
        if not native:
            assert state["imported"] and (target / "update.log").is_file()
            with sqlite3.connect(legacy.as_uri() + "?mode=ro", uri=True) as db:
                assert db.execute("SELECT enabled FROM tasks WHERE id=9").fetchone() == (1,)
            db.close()
        user.PostMessageW(hwnd, 0x10, 0, 0)
        active[FILES[0]].wait(10)
        assert api("quit")
        active[FILES[1]].wait(10)
        print(f"PASS {old.name} -> {package.name}: four files, restart, "
              f"account, task, deduplication, enabled={int(native)}")
    finally:
        leftovers = processes()
        for p in leftovers:
            if p.is_running():
                p.terminate()
        psutil.wait_procs(leftovers, timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("previous", type=Path)
    parser.add_argument("package", type=Path)
    parser.add_argument("--online", action="store_true")
    args = parser.parse_args()
    scratch = Path(tempfile.gettempdir()) / "opencode"
    with tempfile.TemporaryDirectory(dir=scratch if scratch.is_dir() else None) as folder:
        root = Path(folder)
        with source(root, args.package, args.online) as url:
            upgrade(root, args.previous, args.package, url)
