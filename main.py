"""IMM-Pan-Auto — 网盘自动转存/同步桌面工具

入口：正常启动 GUI；带 --baidu-login 时以子进程模式跑 WebView2 登录；
带 --headless 时只跑后台定时调度器，不建任何窗口；
带 --api <cmd> 时作为一次性 JSON 桥接调用既有协议函数。
"""
import sys


def _run_login() -> int:
    """子进程模式：用系统 WebView2 打开百度登录，抓 Cookie 后退出。"""
    from app.baidu.webview_login import run
    return run()


def _run_api(command: str) -> int:
    """One-shot JSON bridge (see app/api_bridge.py).

    Reads one JSON object of arguments from stdin, calls the matching
    existing IMM-Pan-Auto function, prints exactly one JSON object
    `{"ok": true, "data": ...}` or `{"ok": false, "error": "..."}` to
    stdout, then exits.
    """
    import json

    from app.db import init_db
    from app import api_bridge

    stdin_bytes = sys.stdin.buffer.read()

    def emit(payload: dict) -> None:
        sys.stdout.buffer.write(json.dumps(payload, ensure_ascii=False).encode("utf-8"))
        sys.stdout.buffer.write(b"\n")
        sys.stdout.buffer.flush()

    init_db()
    try:
        raw = stdin_bytes.decode("utf-8")
        args = json.loads(raw) if raw.strip() else {}
        data = api_bridge.dispatch(command, args)
        emit({"ok": True, "data": data})
        return 0
    except Exception as e:  # noqa: BLE001
        emit({"ok": False, "error": str(e)})
        return 1


def _run_headless() -> int:
    """无界面模式：只初始化数据库、跑后台调度器，不创建任何窗口。

    用内核命名互斥锁做单实例保护，避免多个调度器同时轮询同一个数据库。
    """
    from PySide6.QtCore import QCoreApplication

    from app.db import init_db
    from app.core.scheduler import Scheduler
    from app.single_instance import HEADLESS_MUTEX_NAME, ProcessMutex

    app = QCoreApplication(sys.argv)

    guard = ProcessMutex(HEADLESS_MUTEX_NAME)
    if not guard.acquire():
        print("IMM-Pan-Auto headless already running, exiting.")
        return 0

    init_db()
    scheduler = Scheduler()
    scheduler.start()
    try:
        return app.exec()
    finally:
        scheduler.stop()
        scheduler.wait(3000)
        guard.release()


def main() -> int:
    if "--baidu-login" in sys.argv:
        return _run_login()
    if "--headless" in sys.argv:
        return _run_headless()
    if "--api" in sys.argv:
        idx = sys.argv.index("--api")
        command = sys.argv[idx + 1] if idx + 1 < len(sys.argv) else ""
        return _run_api(command)

    # Windows：设置 AppUserModelID 让任务栏显示自定义图标
    if sys.platform == "win32":
        import ctypes
        ctypes.windll.shell32.SetCurrentProcessExplicitAppUserModelID("IMM.PanAuto.App")

    from PySide6.QtWidgets import QApplication
    from PySide6.QtCore import Qt, QTimer
    from PySide6.QtGui import QFont

    from app.config import APP_NAME
    from app.db import init_db
    from app.theme import APP_QSS
    from app.ui.main_window import MainWindow

    QApplication.setHighDpiScaleFactorRoundingPolicy(
        Qt.HighDpiScaleFactorRoundingPolicy.PassThrough
    )
    app = QApplication(sys.argv)
    app.setApplicationName(APP_NAME)
    # 托盘常驻时隐藏主窗口后，不能因为弹出的提示框关闭就触发整个程序退出
    app.setQuitOnLastWindowClosed(False)

    # 单实例：内核互斥锁原子判定，已有一份在跑就唤到前台并退出（杜绝多开）
    from app.single_instance import SingleInstance

    guard = SingleInstance(app)
    if not guard.try_acquire():
        return 0

    # 清掉上次被强杀留下的幽灵托盘图标
    from app.tray_cleanup import refresh_tray_icons

    refresh_tray_icons()

    # 字体：更平滑的渲染
    font = QFont("Microsoft YaHei", 10)
    font.setHintingPreference(QFont.HintingPreference.PreferNoHinting)
    font.setStyleStrategy(QFont.StyleStrategy.PreferAntialias)
    app.setFont(font)

    app.setStyleSheet(APP_QSS)

    init_db()

    window = MainWindow()
    guard.command.connect(window.on_ipc_command)
    window.show()
    QTimer.singleShot(1500, window.check_updates_on_startup)
    try:
        return app.exec()
    finally:
        guard.release()


if __name__ == "__main__":
    raise SystemExit(main())
