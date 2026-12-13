"""单实例保护 + 进程间小命令（Windows 内核命名互斥锁 + QLocalServer 命名管道）。

为什么不能只靠 QLocalServer：
- Windows 上 `QLocalServer.listen()` 底层用 `PIPE_UNLIMITED_INSTANCES` 创建命名管道，
  即使已有进程在监听同名管道，第二个进程调用 `listen()` 仍会返回 True。
- 当两个实例并发启动（双击过快、开机自启与手动点击撞车）或前一个实例正在启动/忙碌
  导致 `send_command("show")` 暂时连不上时，旧代码会直接落入 `listen()` 并放行多开。

现在改为：
1. 先用 Windows 内核命名互斥锁（`CreateMutexW`，`Local\\...`）做原子级排他判定：
   同一会话下严格只允许一个进程拿到锁；拿不到（`ERROR_ALREADY_EXISTS` / `ERROR_ACCESS_DENIED`）
   则短暂重试发送 `show` 唤起已有实例，随后**无条件退出**，绝不放行第二个实例。
   进程崩溃或被强杀时，操作系统内核自动释放互斥锁，不会留下死锁文件。
2. 拿到互斥锁后再开启 `QLocalServer` 接收 `show` / `quit` 命令；更新器在覆盖文件前
   先往管道写 `quit` 让主程序正常退出（自己收托盘、停调度器），等不到再 taskkill。
"""
from __future__ import annotations

import ctypes
import getpass
import re
import sys
import time
from ctypes import wintypes

from PySide6.QtCore import QObject, Signal
from PySide6.QtNetwork import QLocalServer, QLocalSocket


def _safe_user() -> str:
    raw = getpass.getuser() or "user"
    return re.sub(r"[^0-9A-Za-z_.-]", "_", raw) or "user"


_USER = _safe_user()
SERVER_NAME = f"IMM-Pan-Auto-GUI-{_USER}"
MUTEX_NAME = f"Local\\IMM-Pan-Auto-GUI-Mutex-{_USER}"
UPDATER_SERVER_NAME = f"IMM-Pan-Auto-Updater-{_USER}"
UPDATER_MUTEX_NAME = f"Local\\IMM-Pan-Auto-Updater-Mutex-{_USER}"
HEADLESS_MUTEX_NAME = f"Local\\IMM-Pan-Auto-Headless-Mutex-{_USER}"

# Windows 上 QLocalServer 的实际管道名，供不带 Qt 的进程直接 open() 写命令
PIPE_PATH = "\\\\.\\pipe\\" + SERVER_NAME
# 兼容旧版 Pan-Auto（3.0.x）的管道名：更新器覆盖升级时也能优雅退出旧版主程序
LEGACY_PIPE_PATH = "\\\\.\\pipe\\" + f"PanAuto-GUI-{getpass.getuser() or 'user'}"

_ERROR_ACCESS_DENIED = 5
_ERROR_ALREADY_EXISTS = 183


class ProcessMutex:
    """进程级内核互斥锁（Windows CreateMutexW；非 Windows 退化为总是成功）。"""

    def __init__(self, name: str):
        self.name = name
        self._handle: int = 0

    def acquire(self) -> bool:
        """原子获取互斥锁；已被其他实例持有返回 False。"""
        if sys.platform != "win32":
            return True
        if self._handle:
            return True
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        create_mutex = kernel32.CreateMutexW
        create_mutex.argtypes = [wintypes.LPVOID, wintypes.BOOL, wintypes.LPCWSTR]
        create_mutex.restype = wintypes.HANDLE
        close_handle = kernel32.CloseHandle
        close_handle.argtypes = [wintypes.HANDLE]
        close_handle.restype = wintypes.BOOL

        ctypes.set_last_error(0)
        handle = create_mutex(None, False, self.name)
        err = ctypes.get_last_error()
        if not handle:
            # ERROR_ACCESS_DENIED：已存在且由更高权限进程（如管理员）持有
            return False
        if err == _ERROR_ALREADY_EXISTS:
            close_handle(handle)
            return False
        self._handle = int(handle)
        return True

    def release(self) -> None:
        if sys.platform == "win32" and self._handle:
            try:
                kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
                kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
                kernel32.CloseHandle.restype = wintypes.BOOL
                kernel32.CloseHandle(wintypes.HANDLE(self._handle))
            except Exception:  # noqa: BLE001
                pass
            self._handle = 0


def send_command(
    cmd: str,
    timeout_ms: int = 1500,
    server_name: str = SERVER_NAME,
) -> bool:
    """给已运行的实例发一条命令（show / quit）。没有实例在跑返回 False。"""
    sock = QLocalSocket()
    sock.connectToServer(server_name)
    if not sock.waitForConnected(timeout_ms):
        return False
    sock.write((cmd.strip() + "\n").encode("utf-8"))
    sock.waitForBytesWritten(timeout_ms)
    sock.flush()
    sock.disconnectFromServer()
    return True


class SingleInstance(QObject):
    """持有本进程的内核互斥锁与 QLocalServer；收到命令后发 `command(str)` 信号。"""

    command = Signal(str)

    def __init__(
        self,
        parent=None,
        server_name: str = SERVER_NAME,
        mutex_name: str = MUTEX_NAME,
    ):
        super().__init__(parent)
        self._server_name = server_name
        self._mutex_name = mutex_name
        self._mutex = ProcessMutex(mutex_name)
        self._server: QLocalServer | None = None

    def try_acquire(self) -> bool:
        """成为唯一主实例返回 True；已有实例则尝试通知它显示窗口并严格返回 False。"""
        if not self._mutex.acquire():
            # 前一个实例可能刚启动还没来得及 listen，短暂重试几次发送 show
            for _ in range(6):
                if send_command("show", timeout_ms=400, server_name=self._server_name):
                    break
                time.sleep(0.25)
            return False

        # 已持有内核互斥锁，确保没有其他实例：清掉可能残留的旧管道名再监听
        QLocalServer.removeServer(self._server_name)
        self._server = QLocalServer(self)
        self._server.newConnection.connect(self._on_connection)
        if not self._server.listen(self._server_name):
            self._server = None
        return True

    def _on_connection(self):
        if self._server is None:
            return
        while self._server.hasPendingConnections():
            sock = self._server.nextPendingConnection()
            if sock is None:
                continue
            sock.readyRead.connect(lambda s=sock: self._read(s))
            sock.disconnected.connect(sock.deleteLater)

    def _read(self, sock: QLocalSocket):
        data = bytes(sock.readAll()).decode("utf-8", "ignore")
        for line in data.splitlines():
            cmd = line.strip().lower()
            if cmd:
                self.command.emit(cmd)

    def release(self):
        if self._server is not None:
            self._server.close()
            QLocalServer.removeServer(self._server_name)
            self._server = None
        self._mutex.release()


def graceful_quit_running_instance_raw(timeout: float = 1.0) -> bool:
    """不依赖 Qt 事件循环：直接写命名管道发「quit」（供 update.exe 用）。"""
    if sys.platform != "win32":
        return False
    sent = False
    for pipe_path in (PIPE_PATH, LEGACY_PIPE_PATH):
        try:
            with open(pipe_path, "r+b", buffering=0) as f:
                f.write(b"quit\n")
            sent = True
        except OSError:
            continue
    return sent
