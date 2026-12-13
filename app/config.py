"""全局配置与路径。

版本号唯一来源是仓库根目录的 `VERSION` 文件（打包时随 datas 进入 `_internal/VERSION`）。
构建（exe 的 VERSIONINFO）、包名、update.json 全部从它读，见 `IMM-Pan-Auto.spec` 与 `ci/win/*.ps1`。
"""
import os
import sqlite3
import sys
from pathlib import Path

APP_NAME = "IMM-Pan-Auto"
APP_TITLE = "IMM-Pan-Auto · 网盘自动转存"
_LEGACY_APP_NAME = "Pan-Auto"


def _read_version() -> str:
    candidates = []
    if getattr(sys, "frozen", False):
        base = Path(getattr(sys, "_MEIPASS", Path(sys.executable).parent))
        candidates += [base / "VERSION", Path(sys.executable).parent / "VERSION"]
    candidates.append(Path(__file__).resolve().parents[1] / "VERSION")
    for p in candidates:
        try:
            v = p.read_text(encoding="utf-8").strip()
            if v:
                return v.lstrip("vV")
        except OSError:
            continue
    return "0.0.0"


APP_VERSION_PLAIN = _read_version()     # 3.0.10（比较 / 打包 / 清单用）
APP_VERSION = "V" + APP_VERSION_PLAIN   # V3.0.10（界面显示用）

# 用户数据目录：%APPDATA%\IMM-Pan-Auto （Windows）
_base = os.environ.get("APPDATA") or str(Path.home())
DATA_DIR = Path(_base) / APP_NAME
DATA_DIR.mkdir(parents=True, exist_ok=True)

DB_PATH = DATA_DIR / "imm_pan_auto.db"


def _migrate_legacy_db() -> None:
    """从旧名 Pan-Auto 的数据目录自动无损迁移数据库（使用 SQLite backup API，WAL 安全）。"""
    if DB_PATH.exists():
        return
    legacy_db = Path(_base) / _LEGACY_APP_NAME / "pan_auto.db"
    if not legacy_db.exists():
        return
    tmp_db = DB_PATH.with_suffix(".db.migrating")
    try:
        src = sqlite3.connect(legacy_db, timeout=10.0)
        dst = sqlite3.connect(tmp_db, timeout=10.0)
        try:
            src.backup(dst)
        finally:
            dst.close()
            src.close()
        tmp_db.replace(DB_PATH)
    except Exception:  # noqa: BLE001
        try:
            tmp_db.unlink(missing_ok=True)
        except OSError:
            pass


_migrate_legacy_db()

# 主题色（取自参考 UI 的蓝色调）
COLOR_PRIMARY = "#2f6bff"
COLOR_PRIMARY_DARK = "#1d4ed8"
COLOR_SIDEBAR_ACTIVE_BG = "#eaf2ff"
COLOR_CONTENT_BG = "#f5f7fb"
COLOR_BORDER = "#e5e9f0"

# 默认转存节流参数（防风控）
DEFAULT_MIN_DELAY = 3.0   # 每次转存之间最小间隔（秒）
DEFAULT_MAX_DELAY = 8.0   # 最大间隔（秒），实际取区间内随机值
