"""Opt-in read-only checks against a real legacy database. Prints aggregate counts only."""
import argparse
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

import psutil


def run(profile, directory, legacy, verify):
    assert legacy.is_file()
    env = dict(os.environ, IMM_NATIVE_DATA=str(profile), IMM_NATIVE_IMPORT=str(legacy),
               IMM_NATIVE_NO_TRAY="1")

    def request(cmd, **args):
        assert cmd in {"status", "inspect_source", "list_dir", "list_groups", "list_friends", "quit"}
        r = subprocess.run([directory / "IMM-Core.exe", "--api", cmd], input=json.dumps(args).encode(),
                           env=env, capture_output=True, timeout=150)
        data = json.loads(r.stdout)
        if not data["ok"]:
            raise RuntimeError(f"{cmd} failed; details withheld to protect personal information")
        return data["data"]

    p = None
    try:
        status = request("status")
        p = psutil.Process(status["pid"])
        assert status["imported"] and not any(t["enabled"] for t in status["tasks"])
        assert all(t["phase"] is None for t in status["tasks"])
        with sqlite3.connect((profile / "native.db").as_uri() + "?mode=ro", uri=True) as db:
            marks = db.execute("select count(*) from transferred").fetchone()[0]
            assert db.execute("select count(*) from accounts where typeof(cookies) != 'blob'").fetchone()[0] == 0
        db.close()
        print(f"Imported {len(status['accounts'])} accounts, {len(status['tasks'])} tasks "
              f"(0 enabled), {marks} deduplication markers; legacy running={status['legacy']}")
        if verify:
            for t in status["tasks"]:
                if t["kind"] == "share" and t["provider"] == "baidu":
                    print("Baidu share root page:", request("inspect_source", id=t["id"])["count"])
            for a in status["accounts"]:
                if a["provider"] == "baidu":
                    for cmd in ("list_dir", "list_groups", "list_friends"):
                        print(cmd, len(request(cmd, account_id=a["id"])))
            mem = p.memory_info()
            print(f"After network operations: private={mem.private/1048576:.2f} MiB, "
                  f"working set={mem.rss/1048576:.2f} MiB")
    finally:
        if p is not None and p.is_running():
            assert request("quit")
            p.wait(15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--directory", type=Path, default=Path(__file__).resolve().parents[1] / "target/release")
    parser.add_argument("--legacy", type=Path, default=Path(os.environ["APPDATA"]) / "IMM-Pan-Auto/imm_pan_auto.db")
    parser.add_argument("--verify-baidu", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        run(Path(folder), args.directory, args.legacy.resolve(), args.verify_baidu)
