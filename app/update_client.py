"""在线更新协议（客户端侧，纯逻辑，不含界面）。

方案按 `D:\\Test Code\\软件包更新方式.md`（123 云盘直链版）：
网盘目录 `IMM-软件/IMM-Pan-Auto` 下固定存放 `update.json` + 最新版 zip + 同名 `.sha256`。
客户端写死 `update.json` 直链 → 读清单按段比版本 → 下载 zip 到 %TEMP% → 校验 SHA-256 →
按完整路径结束主程序 → 写 .bat → `cmd.exe /c` 启动 → 退出；.bat 解压、xcopy 覆盖、重启主程序。

主程序只负责启动旁边的 `update.exe`（`launch_updater`）；下载/安装都在 `update.exe`
（`updater_main.py` → `app/ui/updater_window.py`）里做，因为主程序运行时不能覆盖自己。
"""
from __future__ import annotations

import ctypes
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Callable, Optional

from app.config import APP_NAME, APP_VERSION_PLAIN

# ★ 123 云盘清单直链（写死，按 D:\Test Code\软件包更新方式.md 第 2 节）
MANIFEST_URL = (
    "https://1836258598.cdn.123clouddisk.com/1836258598/"
    "IMM-%E8%BD%AF%E4%BB%B6/IMM-Pan-Auto/update.json"
)
# 开发调试可用环境变量把清单地址指到本地 http.server（发布包里不要设置它）
_ENV_OVERRIDE = "IMM_PAN_AUTO_UPDATE_BASE"
_LEGACY_ENV_OVERRIDE = "PAN_AUTO_UPDATE_BASE"

MAIN_EXE_NAME = "IMM-Pan-Auto.exe"
LEGACY_MAIN_EXE_NAME = "Pan-Auto.exe"
UPDATER_EXE_NAME = "update.exe"
ARCHIVE_PREFIX = "IMM-Pan-Auto-v"
ARCHIVE_SUFFIX = "-portable.zip"

REQUEST_TIMEOUT = 15


class UpdateError(RuntimeError):
    pass


def manifest_url() -> str:
    """返回当前生效的清单直链（开发调试可通过 IMM_PAN_AUTO_UPDATE_BASE 覆盖）。"""
    env = (os.environ.get(_ENV_OVERRIDE) or os.environ.get(_LEGACY_ENV_OVERRIDE) or "").strip()
    if env:
        if env.lower().endswith(".json"):
            return env
        return env.rstrip("/") + "/update.json"
    return MANIFEST_URL


def is_configured() -> bool:
    return bool(manifest_url())


def app_dir() -> Path:
    """主程序所在目录（打包版 = exe 目录；源码版 = 仓库根）。"""
    if getattr(sys, "frozen", False):
        return Path(sys.executable).resolve().parent
    return Path(__file__).resolve().parents[1]


def main_exe_path() -> Path:
    return app_dir() / MAIN_EXE_NAME


# ---- 版本 ----
def parse_version(text: str) -> tuple[int, ...]:
    """'v3.0.1' → (3, 0, 1)。按段转整数，非数字段取前导数字，缺段补 0。"""
    s = (text or "").strip().lstrip("vV")
    parts = []
    for seg in s.split("."):
        digits = ""
        for ch in seg:
            if ch.isdigit():
                digits += ch
            else:
                break
        parts.append(int(digits) if digits else 0)
    while len(parts) < 3:
        parts.append(0)
    return tuple(parts)


def is_newer(remote: str, local: str) -> bool:
    return parse_version(remote) > parse_version(local)


def _exe_file_version(path: Path) -> str:
    """读 exe 的 VERSIONINFO（GetFileVersionInfoW）；读不到返回空串。"""
    if sys.platform != "win32" or not path.exists():
        return ""
    try:
        from ctypes import wintypes

        ver = ctypes.WinDLL("version.dll")
        size = ver.GetFileVersionInfoSizeW(str(path), None)
        if not size:
            return ""
        buf = ctypes.create_string_buffer(size)
        if not ver.GetFileVersionInfoW(str(path), 0, size, buf):
            return ""
        ptr = ctypes.c_void_p()
        length = wintypes.UINT()
        if not ver.VerQueryValueW(buf, "\\", ctypes.byref(ptr), ctypes.byref(length)):
            return ""

        class VS_FIXEDFILEINFO(ctypes.Structure):
            _fields_ = [
                ("dwSignature", wintypes.DWORD),
                ("dwStrucVersion", wintypes.DWORD),
                ("dwFileVersionMS", wintypes.DWORD),
                ("dwFileVersionLS", wintypes.DWORD),
                ("dwProductVersionMS", wintypes.DWORD),
                ("dwProductVersionLS", wintypes.DWORD),
            ]

        ffi = ctypes.cast(ptr, ctypes.POINTER(VS_FIXEDFILEINFO)).contents
        ms, ls = ffi.dwFileVersionMS, ffi.dwFileVersionLS
        return f"{ms >> 16}.{ms & 0xFFFF}.{ls >> 16}"
    except Exception:  # noqa: BLE001
        return ""


def local_version() -> str:
    """本地版本：优先主程序 exe 的 VERSIONINFO，其次 VERSION 文件，最后编译进来的常量。"""
    v = _exe_file_version(main_exe_path())
    if v and v != "0.0.0":
        return v
    for p in (app_dir() / "_internal" / "VERSION", app_dir() / "VERSION"):
        try:
            t = p.read_text(encoding="utf-8").strip().lstrip("vV")
            if t:
                return t
        except OSError:
            pass
    return APP_VERSION_PLAIN


# ---- 网络 ----
def _http_get(url: str, timeout: float = REQUEST_TIMEOUT) -> bytes:
    req = urllib.request.Request(
        url,
        headers={"User-Agent": f"{APP_NAME}-updater", "Cache-Control": "no-cache"},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.read()
    except urllib.error.HTTPError as e:
        raise UpdateError(f"HTTP {e.code}：{url}") from e
    except (urllib.error.URLError, OSError) as e:
        raise UpdateError(f"网络请求失败：{getattr(e, 'reason', e)}") from e


def _is_http_url(url: str) -> bool:
    u = urllib.parse.urlsplit(url)
    return u.scheme in ("http", "https") and bool(u.netloc)


def fetch_manifest() -> dict:
    """读 update.json 并校验必要字段；缺 version 或 archive_url 一律拒绝（不猜）。"""
    url = manifest_url()
    raw = _http_get(url)
    try:
        data = json.loads(raw.decode("utf-8-sig"))
    except (ValueError, UnicodeDecodeError) as e:
        raise UpdateError("更新清单不是合法 JSON") from e
    if not isinstance(data, dict):
        raise UpdateError("更新清单格式错误")

    version = str(data.get("version") or "").strip()
    archive_url = str(data.get("archive_url") or "").strip()
    checksum_url = str(data.get("checksum_url") or "").strip()
    if not version or not archive_url:
        raise UpdateError("更新清单缺少 version 或 archive_url，已拒绝")
    if not _is_http_url(archive_url):
        raise UpdateError("更新清单里的 archive_url 不是合法的 HTTP(S) 地址")
    if checksum_url:
        if not _is_http_url(checksum_url):
            raise UpdateError("更新清单里的 checksum_url 不是合法的 HTTP(S) 地址")
    else:
        checksum_url = archive_url + ".sha256"

    filename = urllib.parse.unquote(
        urllib.parse.urlsplit(archive_url).path.rsplit("/", 1)[-1]
    )
    if not filename or "/" in filename or "\\" in filename or ".." in filename:
        raise UpdateError("更新清单里的包文件名不合法")

    return {
        "version": version.lstrip("vV"),
        "archive": filename,
        "archive_url": archive_url,
        "checksum_url": checksum_url,
        "notes": str(data.get("notes") or ""),
        "published_at": str(data.get("published_at") or ""),
        "force": bool(data.get("force")),
        "manifest_url": url,
    }


def check() -> dict:
    """{'local','remote','has_update','notes','archive','archive_url','checksum_url','force',...}"""
    m = fetch_manifest()
    local = local_version()
    return {
        **m,
        "local": local,
        "remote": m["version"],
        "has_update": is_newer(m["version"], local),
    }


def download_dir() -> Path:
    d = Path(tempfile.gettempdir()) / "IMM-Pan-Auto-update"
    d.mkdir(parents=True, exist_ok=True)
    return d


def download_archive(
    archive: str,
    archive_url: str,
    progress: Optional[Callable[[int, int], None]] = None,
    cancelled: Optional[Callable[[], bool]] = None,
) -> Path:
    """下载 zip 到 %TEMP%\\IMM-Pan-Auto-update\\（先写 .part，完成再改名）。返回 zip 路径。"""
    dest = download_dir() / archive
    part = dest.with_suffix(dest.suffix + ".part")
    req = urllib.request.Request(archive_url, headers={"User-Agent": f"{APP_NAME}-updater"})
    try:
        with urllib.request.urlopen(req, timeout=REQUEST_TIMEOUT) as r, open(part, "wb") as f:
            total = int(r.headers.get("Content-Length") or 0)
            done = 0
            while True:
                if cancelled and cancelled():
                    raise UpdateError("已取消")
                chunk = r.read(256 * 1024)
                if not chunk:
                    break
                f.write(chunk)
                done += len(chunk)
                if progress:
                    progress(done, total)
    except urllib.error.HTTPError as e:
        part.unlink(missing_ok=True)
        raise UpdateError(f"下载失败 HTTP {e.code}（更新包可能仍在同步，请稍后再试）") from e
    except (urllib.error.URLError, OSError) as e:
        part.unlink(missing_ok=True)
        raise UpdateError(f"下载失败：{getattr(e, 'reason', e)}") from e
    except UpdateError:
        part.unlink(missing_ok=True)
        raise
    if dest.exists():
        dest.unlink()
    part.rename(dest)
    return dest


def sha256_of(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_archive(zip_path: Path, checksum_url: str) -> None:
    """下载 .sha256（`hex  文件名` 格式，只取第一个空格前），不一致删 zip 并报错。"""
    raw = _http_get(checksum_url)
    expected = raw.decode("ascii", "ignore").strip().split()[0].lower() if raw.strip() else ""
    if len(expected) != 64:
        zip_path.unlink(missing_ok=True)
        raise UpdateError("校验文件 .sha256 格式不对，已拒绝安装")
    actual = sha256_of(zip_path)
    if actual != expected:
        zip_path.unlink(missing_ok=True)
        raise UpdateError("更新包校验失败（SHA-256 不一致），已拒绝安装")


# ---- 安装 ----
def _win_flags() -> int:
    return getattr(subprocess, "CREATE_NO_WINDOW", 0) if sys.platform == "win32" else 0


def _pids_by_exe_path(exe_path: Path) -> list[int]:
    """按完整路径查询正在运行的进程 PID，避免误杀其他目录的同名实例。"""
    if sys.platform != "win32":
        return []
    target = str(exe_path.resolve()).replace("'", "''")
    ps = (
        f"Get-CimInstance Win32_Process | "
        f"Where-Object {{ $_.ExecutablePath -and ($_.ExecutablePath -ieq '{target}') }} | "
        f"ForEach-Object {{ $_.ProcessId }}"
    )
    p = subprocess.run(
        ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", ps],
        capture_output=True, text=True, creationflags=_win_flags(), stdin=subprocess.DEVNULL,
    )
    pids = []
    for line in (p.stdout or "").splitlines():
        line = line.strip()
        if line.isdigit():
            pids.append(int(line))
    return pids


def kill_main_program(grace_seconds: float = 6.0) -> None:
    """先请主程序正常退出（它会自己收掉托盘图标、停调度器），等不到再按完整路径强杀。"""
    if sys.platform != "win32":
        return
    from app.single_instance import graceful_quit_running_instance_raw

    exes = [main_exe_path(), app_dir() / LEGACY_MAIN_EXE_NAME]

    def _running_pids() -> list[int]:
        found: list[int] = []
        for exe in exes:
            found.extend(_pids_by_exe_path(exe))
        return found

    if not _running_pids():
        return
    if graceful_quit_running_instance_raw():
        deadline = time.time() + grace_seconds
        while time.time() < deadline:
            if not _running_pids():
                return
            time.sleep(0.3)
    for pid in _running_pids():
        subprocess.run(
            ["taskkill", "/F", "/PID", str(pid)],
            capture_output=True, creationflags=_win_flags(), stdin=subprocess.DEVNULL,
        )


def build_install_bat(zip_path: Path, target_dir: Path) -> str:
    """生成安装脚本内容（CRLF）。

    注意：`for /d %%I` 必须恰好两个 %，`del "%~f0"` 一个 %（照 软件包更新方式.md 7.3）。
    用 str.replace 填占位符，避免 format/百分号转义搞混。
    """
    app_str = str(target_dir).rstrip("\\")
    app_ps = app_str.replace("'", "''")
    zip_ps = str(zip_path).replace("'", "''")
    template = (
        "@echo off\r\n"
        "chcp 65001 >nul\r\n"
        "echo IMM-Pan-Auto - 自动更新安装程序\r\n"
        "echo.\r\n"
        "ping 127.0.0.1 -n 3 >nul\r\n"
        "echo 正在关闭旧进程...\r\n"
        "powershell -NoProfile -ExecutionPolicy Bypass -Command \""
        "Get-CimInstance Win32_Process | "
        "Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith('@APP_PS@\\', [System.StringComparison]::OrdinalIgnoreCase) } | "
        "ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }\" 2>nul\r\n"
        "ping 127.0.0.1 -n 2 >nul\r\n"
        "echo.\r\n"
        "echo 正在解压更新包...\r\n"
        "set \"WORK_DIR=%TEMP%\\imm-pan-auto-update-work-%RANDOM%\"\r\n"
        "mkdir \"%WORK_DIR%\" 2>nul\r\n"
        "powershell -NoProfile -ExecutionPolicy Bypass -Command \"Expand-Archive -Path '@ZIP_PS@' -DestinationPath '%WORK_DIR%' -Force\" >> \"@APP@\\update.log\" 2>&1\r\n"
        "if errorlevel 1 (\r\n"
        "    echo 解压失败！>> \"@APP@\\update.log\"\r\n"
        "    echo 解压失败，详情见 update.log\r\n"
        "    ping 127.0.0.1 -n 3 >nul\r\n"
        "    exit /b 1\r\n"
        ")\r\n"
        "echo 正在应用更新...\r\n"
        "for /d %%I in (\"%WORK_DIR%\\*\") do (\r\n"
        "    xcopy /Y /E /H /C /I \"%%I\\*\" \"@APP@\\\" >> \"@APP@\\update.log\" 2>&1\r\n"
        ")\r\n"
        "rmdir /S /Q \"%WORK_DIR%\" 2>nul\r\n"
        "echo.\r\n"
        "echo 更新完成！正在启动... >> \"@APP@\\update.log\"\r\n"
        "ping 127.0.0.1 -n 2 >nul\r\n"
        "start \"\" \"@APP@\\@MAIN_EXE@\"\r\n"
        "del \"@ZIP@\" 2>nul\r\n"
        "(goto) 2>nul & del \"%~f0\"\r\n"
    )
    return (
        template.replace("@ZIP@", str(zip_path))
        .replace("@ZIP_PS@", zip_ps)
        .replace("@APP@", app_str)
        .replace("@APP_PS@", app_ps)
        .replace("@MAIN_EXE@", MAIN_EXE_NAME)
    )


def write_install_bat(zip_path: Path, target_dir: Path) -> Path:
    """写 .bat 到 %TEMP%：UTF-8 无 BOM + 首行 @echo off + chcp 65001。

    实测（cmd /c 真跑）：带 BOM 时 cmd 把首行读成 "﻿@echo off" 报「不是内部或外部命令」，
    echo 关不掉；不带 BOM 时 `@echo off` 生效，chcp 65001 之后中文输出和 update.log 都正常。
    """
    bat = Path(tempfile.gettempdir()) / f"imm-pan-auto-update-{int(time.time() * 1000)}.bat"
    bat.write_bytes(build_install_bat(zip_path, target_dir).encode("utf-8"))
    return bat


def launch_bat(bat: Path) -> None:
    """★ .bat 不能被 CreateProcess 直接启动，必须经 cmd.exe /c；失败上抛给界面提示。"""
    try:
        subprocess.Popen(
            ["cmd.exe", "/c", str(bat)],
            creationflags=getattr(subprocess, "CREATE_NEW_CONSOLE", 0),
            close_fds=True,
            cwd=str(bat.parent),
        )
    except OSError as e:
        raise UpdateError(f"无法启动安装脚本：{e}") from e


def install(zip_path: Path) -> Path:
    """按完整路径结束主程序 → 写 bat → cmd /c 启动。返回 bat 路径；调用方随后应退出自己。"""
    target = app_dir()
    kill_main_program()
    bat = write_install_bat(zip_path, target)
    launch_bat(bat)
    return bat


# ---- 主程序侧：启动更新器 ----
def launch_updater() -> tuple[bool, str]:
    """主程序「检查更新」按钮只做这一件事：启动旁边的 update.exe（源码版启动 updater_main.py）。"""
    try:
        if getattr(sys, "frozen", False):
            exe = app_dir() / UPDATER_EXE_NAME
            if not exe.exists():
                return False, f"找不到 {UPDATER_EXE_NAME}，请手动下载最新版本覆盖安装"
            subprocess.Popen([str(exe)], cwd=str(app_dir()), close_fds=True)
        else:
            script = app_dir() / "updater_main.py"
            subprocess.Popen([sys.executable, str(script)], cwd=str(app_dir()), close_fds=True)
        return True, ""
    except OSError as e:
        return False, f"启动更新器失败：{e}"
