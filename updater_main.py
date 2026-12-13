"""IMM-Pan-Auto 独立更新器入口 → 打包成 update.exe，放在主程序旁边。

主程序运行时不能覆盖自己，所以检查 / 下载 / 校验 / 安装都在这个独立小程序里做
（协议见 app/update_client.py，界面见 app/ui/updater_window.py）。
"""
import sys


def main() -> int:
    from PySide6.QtWidgets import QApplication
    from PySide6.QtGui import QFont

    from app.single_instance import SingleInstance, UPDATER_MUTEX_NAME, UPDATER_SERVER_NAME
    from app.theme import APP_QSS
    from app.ui.updater_window import UpdaterWindow

    app = QApplication(sys.argv)
    app.setApplicationName("IMM-Pan-Auto Updater")

    guard = SingleInstance(
        app,
        server_name=UPDATER_SERVER_NAME,
        mutex_name=UPDATER_MUTEX_NAME,
    )
    if not guard.try_acquire():
        return 0

    app.setFont(QFont("Microsoft YaHei UI", 10))
    app.setStyleSheet(APP_QSS)

    win = UpdaterWindow()
    guard.command.connect(
        lambda cmd: (win.showNormal(), win.raise_(), win.activateWindow()) if cmd == "show" else None
    )
    win.show()
    try:
        return app.exec()
    finally:
        guard.release()


if __name__ == "__main__":
    raise SystemExit(main())
