"""概览页：账号 / 任务状态一眼看清 + 快捷入口 + 最近运行动态。"""
from PySide6.QtWidgets import (
    QWidget,
    QVBoxLayout,
    QHBoxLayout,
    QGridLayout,
    QLabel,
    QFrame,
    QSizePolicy,
)
from PySide6.QtCore import Qt, Signal

from app import db
from app import theme
from app.netdisk import provider_label
from app.ui.icons import make_pixmap
from app.ui.widgets import (
    page_root, PageHeader, label, fmt_ago, fmt_time, ElidedLabel, card, button,
    StatusPill, hline,
)

_LEVEL_META = {
    "ok": ("成功", "success"),
    "info": ("信息", "info"),
    "skip": ("跳过", "warning"),
    "warn": ("警告", "warning"),
    "error": ("失败", "danger"),
}


class StatCard(QFrame):
    def __init__(self, icon: str, color: str, title: str):
        super().__init__()
        self.setObjectName("StatCard")
        lay = QHBoxLayout(self)
        lay.setContentsMargins(16, 14, 16, 14)
        lay.setSpacing(12)
        ic = QLabel()
        ic.setFixedSize(42, 42)
        ic.setAlignment(Qt.AlignCenter)
        r, g, b = int(color[1:3], 16), int(color[3:5], 16), int(color[5:7], 16)
        ic.setStyleSheet(f"background:rgba({r},{g},{b},0.12); border-radius:11px;")
        ic.setPixmap(make_pixmap(icon, color, 20))
        lay.addWidget(ic)
        col = QVBoxLayout()
        col.setSpacing(2)
        self.value = QLabel("—")
        self.value.setObjectName("StatValue")
        col.addWidget(self.value)
        t = ElidedLabel(title, "StatLabel")
        col.addWidget(t)
        lay.addLayout(col, 1)

    def set(self, value: str):
        self.value.setText(value)


class QuickCard(QFrame):
    clicked = Signal(str)

    def __init__(self, icon: str, title: str, desc: str, target: str):
        super().__init__()
        self.setObjectName("QuickCard")
        self.target = target
        self.setCursor(Qt.PointingHandCursor)
        self.setMinimumHeight(74)
        lay = QHBoxLayout(self)
        lay.setContentsMargins(16, 12, 16, 12)
        lay.setSpacing(12)
        ic = QLabel()
        ic.setFixedSize(40, 40)
        ic.setAlignment(Qt.AlignCenter)
        ic.setStyleSheet(f"background:{theme.PRIMARY_SOFT}; border-radius:10px;")
        ic.setPixmap(make_pixmap(icon, theme.PRIMARY, 20))
        lay.addWidget(ic)
        box = QVBoxLayout()
        box.setSpacing(2)
        t = QLabel(title)
        t.setStyleSheet("font-size:14px; font-weight:600;")
        d = ElidedLabel(desc, "Hint")
        box.addWidget(t)
        box.addWidget(d)
        lay.addLayout(box, 1)
        arrow = QLabel()
        arrow.setPixmap(make_pixmap("chevron-right", theme.MUTED_2, 16))
        lay.addWidget(arrow)

    def mouseReleaseEvent(self, e):
        if e.button() == Qt.LeftButton:
            self.clicked.emit(self.target)
        super().mouseReleaseEvent(e)


class HomePage(QWidget):
    navigate = Signal(str)

    def __init__(self):
        super().__init__()
        root = page_root(self, margins=(24, 20, 24, 20), spacing=16)

        self.header = PageHeader("概览", "")
        new_btn = button("新建同步任务", "Primary", "plus")
        new_btn.clicked.connect(lambda: self.navigate.emit("auto"))
        self.header.add_action(new_btn)
        root.addWidget(self.header)

        # 统计卡
        stats = QHBoxLayout()
        stats.setSpacing(12)
        self.stat_tasks = StatCard("sync", theme.PRIMARY, "同步任务（启用 / 全部）")
        self.stat_files = StatCard("check-circle", theme.SUCCESS, "累计已同步文件")
        self.stat_last = StatCard("clock", theme.WARNING, "最近一次同步")
        self.stat_err = StatCard("alert", theme.DANGER, "24 小时内异常")
        for s in (self.stat_tasks, self.stat_files, self.stat_last, self.stat_err):
            s.setSizePolicy(QSizePolicy.Expanding, QSizePolicy.Fixed)
            stats.addWidget(s, 1)
        root.addLayout(stats)

        head = QLabel("快捷入口")
        head.setObjectName("SectionTitle")
        root.addWidget(head)

        grid = QGridLayout()
        grid.setSpacing(12)
        items = [
            ("sync", "自动同步", "分享链接 / 群文件夹定时增量转存", "auto"),
            ("users", "好友 / 群文件", "手动挑选好友、群里发来的文件转存", "friends"),
            ("edit", "批量重命名", "按关键字规则批量改名", "rename"),
            ("eraser", "广告清理", "配置广告词规则或手动扫描删除", "adclean"),
            ("target", "广告插入", "把自己的广告文件复制到多个文件夹", "ad"),
            ("logs", "运行记录", "查看每次同步的成功 / 跳过 / 失败", "logs"),
        ]
        for i, (ic, t, d, tg) in enumerate(items):
            c = QuickCard(ic, t, d, tg)
            c.clicked.connect(self.navigate.emit)
            grid.addWidget(c, i // 3, i % 3)
        root.addLayout(grid)

        # 最近运行动态（填补原版底部大空白，打开概览就能看到最近同步结果）
        recent_card = card()
        rc_lay = QVBoxLayout(recent_card)
        rc_lay.setContentsMargins(18, 14, 18, 14)
        rc_lay.setSpacing(8)
        rc_head = QHBoxLayout()
        rc_head.addWidget(label("最近运行动态", "SectionTitle"), 1)
        more_btn = button("查看全部记录", "Link")
        more_btn.clicked.connect(lambda: self.navigate.emit("logs"))
        rc_head.addWidget(more_btn)
        rc_lay.addLayout(rc_head)

        self.recent_host = QVBoxLayout()
        self.recent_host.setSpacing(6)
        rc_lay.addLayout(self.recent_host)
        rc_lay.addStretch(1)
        root.addWidget(recent_card, 1)

        self.refresh()

    def on_shown(self):
        self.refresh()

    def _clear_recent(self):
        while self.recent_host.count():
            it = self.recent_host.takeAt(0)
            w = it.widget()
            if w:
                w.setParent(None)
                w.deleteLater()

    def refresh(self):
        try:
            acc = db.get_active_account()
            n = db.account_count()
            st = db.task_counts()
            logs = db.list_logs(limit=5)
        except Exception:  # noqa: BLE001
            return
        if acc and acc.get("username"):
            extra = f"，共 {n} 个账号" if n > 1 else ""
            self.header.set_subtitle(
                f"当前账号：{acc['username']}（{provider_label(acc.get('provider'))}）{extra}"
            )
        else:
            self.header.set_subtitle("还没有登录网盘账号，请先到「设置」添加")
        self.stat_tasks.set(f"{st['enabled']} / {st['total']}")
        self.stat_files.set(f"{st['transferred']:,}")
        self.stat_last.set(fmt_ago(st["last_run"]))
        self.stat_err.set(str(st["errors_24h"]))

        self._clear_recent()
        if not logs:
            empty = label("暂无运行记录，添加同步任务后会在这里展示最近动态。", "Hint")
            empty.setContentsMargins(0, 12, 0, 12)
            self.recent_host.addWidget(empty)
            return
        for idx, row in enumerate(logs):
            if idx > 0:
                self.recent_host.addWidget(hline())
            item_w = QWidget()
            il = QHBoxLayout(item_w)
            il.setContentsMargins(0, 4, 0, 4)
            il.setSpacing(10)
            ts = label(fmt_time(row.get("ts"), "%m-%d %H:%M:%S"), "Hint")
            ts.setFixedWidth(104)
            il.addWidget(ts)
            lvl_text, lvl_kind = _LEVEL_META.get(row.get("level"), ("信息", "muted"))
            pill = StatusPill(lvl_text, lvl_kind)
            pill.setFixedWidth(50)
            il.addWidget(pill)
            msg = ElidedLabel(row.get("message") or "")
            il.addWidget(msg, 1)
            self.recent_host.addWidget(item_w)
