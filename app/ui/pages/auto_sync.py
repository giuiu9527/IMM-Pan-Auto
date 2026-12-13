"""自动同步页（V4.0）：全宽任务列表 + 状态筛选搜索 + 独立新建/编辑任务弹窗。

去掉旧版常驻左侧窄表单，把完整宽度留给任务列表，彻底解决任务名、路径与频率下拉截断问题。
"""
import json

from PySide6.QtWidgets import (
    QWidget,
    QDialog,
    QVBoxLayout,
    QHBoxLayout,
    QLineEdit,
    QCheckBox,
    QTableWidget,
    QHeaderView,
    QMessageBox,
    QStackedWidget,
    QSizePolicy,
    QMenu,
    QPushButton,
    QButtonGroup,
)
from PySide6.QtCore import Qt, QThread, Signal, QTimer

from app import db
from app import theme
from app.core.transfer import (
    run_task, next_run_ts, running_task_ids, is_task_running,
    INTERVAL_CHOICES, INTERVAL_SECONDS, interval_label,
    ad_keywords, ad_action, ad_action_text, ad_replacements,
)
from app.netdisk import account_display_name
from app.ui.icons import make_icon
from app.ui.netdisk_browser import NetdiskBrowser
from app.ui.group_picker import GroupPickerPopup
from app.ui.widgets import (
    ComboBox,
    card, field_group, hint, button, square_button, icon_button, input_with_button,
    SegmentBar, PageHeader, scroll_wrap, setup_table, table_frame,
    actions_cell, pill_cell, fmt_time, InfoBox, two_line_cell, page_root,
    EmptyState, hline, ElidedLabel,
)

DEFAULT_INTERVAL = "hourly"
DEFAULT_TARGET = "/来自好友的分享"


def _short_time(ts) -> str:
    """今天只显示 时:分，明天写「明天 时:分」，其它日期带 月-日。"""
    import time as _t

    if not ts:
        return ""
    day = _t.strftime("%Y%m%d", _t.localtime(ts))
    if day == _t.strftime("%Y%m%d"):
        return fmt_time(ts, "%H:%M")
    if day == _t.strftime("%Y%m%d", _t.localtime(_t.time() + 86400)):
        return "明天 " + fmt_time(ts, "%H:%M")
    return fmt_time(ts)


def _ad_status_summary() -> tuple[str, bool]:
    """返回 (广告规则摘要文案, 是否已保存自定义词)。"""
    kws = ad_keywords()
    custom = db.get_setting("ad_keywords", None) is not None
    action, text = ad_action(), ad_action_text()
    if action == "skip":
        how = "命中后跳过"
    else:
        n_rep = len(ad_replacements())
        fallback = f"整名改「{text}」" if text else "删掉命中词"
        how = f"改名（{n_rep} 词替换，余{fallback}）" if n_rep else f"改名（{fallback}）"
    src = f"{len(kws)} 个自定义广告词" if custom else f"默认词表 {len(kws)} 词（未自定义）"
    return f"广告过滤：{src} · {how}", custom


class TransferWorker(QThread):
    finished_task = Signal(dict)

    def __init__(self, task: dict):
        super().__init__()
        self.task = task

    def run(self):
        self.finished_task.emit(run_task(self.task))


class TaskFormDialog(QDialog):
    """新建 / 编辑同步任务弹窗（宽敞布局，内置网盘目录选择页，无滚动裁切）。"""

    open_ad_settings = Signal()

    TARGET_HINT_GROUP = "群文件夹会落到「保存位置/文件夹名」，多次同步就地更新，不再生成副本"

    def __init__(self, parent=None, task: dict | None = None):
        super().__init__(parent)
        self.editing_id = task["id"] if task else None
        self._editing_kind = task.get("kind", "share") if task else None
        self.mode = "share"
        self.group_ref = None
        self._pickers = []
        self.saved_data: dict | None = None

        self.setWindowTitle("编辑同步任务" if self.editing_id else "新建同步任务")
        self.setMinimumSize(560, 560)
        self.resize(580, 620)

        root = QVBoxLayout(self)
        root.setContentsMargins(0, 0, 0, 0)
        root.setSpacing(0)

        self.stack = QStackedWidget()
        self.stack.addWidget(self._build_form_view())
        self.stack.addWidget(self._build_folder_view())
        root.addWidget(self.stack, 1)

        self._load_accounts()
        if task:
            self._populate(task)
        else:
            self._refresh_ad_status()

    def _build_form_view(self) -> QWidget:
        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(24, 20, 24, 18)
        lay.setSpacing(14)

        head = PageHeader(
            "编辑同步任务" if self.editing_id else "新建同步任务",
            "填好后加入计划，后台会按频率自动增量转存",
        )
        lay.addWidget(head)

        body = QWidget()
        bl = QVBoxLayout(body)
        bl.setContentsMargins(0, 0, 4, 8)
        bl.setSpacing(12)

        form = card()
        fl = QVBoxLayout(form)
        fl.setContentsMargins(18, 16, 18, 18)
        fl.setSpacing(14)

        self.seg = SegmentBar([("share", "分享链接"), ("group", "群文件夹")], "share")
        self.seg.changed.connect(self._set_tab)
        fl.addWidget(self.seg)

        # 账号 + 频率并排两列，大幅节省纵向高度
        row1 = QHBoxLayout()
        row1.setSpacing(12)
        self.account = ComboBox()
        row1.addWidget(field_group("转存到哪个账号", self.account), 3)
        self.interval = ComboBox()
        for key in INTERVAL_CHOICES:
            self.interval.addItem(interval_label(key), key)
        self.interval.setCurrentIndex(self.interval.findData(DEFAULT_INTERVAL))
        row1.addWidget(field_group("同步频率", self.interval), 2)
        fl.addLayout(row1)

        self.input_stack = QStackedWidget()
        self.input_stack.setSizePolicy(QSizePolicy.Preferred, QSizePolicy.Maximum)
        self.input_stack.addWidget(self._build_share_input())
        self.input_stack.addWidget(self._build_group_input())
        fl.addWidget(self.input_stack)

        self.target = QLineEdit(DEFAULT_TARGET)
        self.target.setPlaceholderText("/来自好友的分享")
        pick = square_button("folder", "浏览网盘选择文件夹")
        pick.clicked.connect(self._pick_folder)
        self.target_group = field_group(
            "保存位置", input_with_button(self.target, pick), self.TARGET_HINT_GROUP
        )
        self.target_group.hint_label.setVisible(False)
        fl.addWidget(self.target_group)

        self.note = QLineEdit()
        self.note.setPlaceholderText("便于识别，如：2026前端全栈课程更新")
        fl.addWidget(field_group("任务备注（可选）", self.note))

        opts = card("CardFlat")
        ol = QVBoxLayout(opts)
        ol.setContentsMargins(14, 12, 14, 12)
        ol.setSpacing(8)
        self.rename_on = QCheckBox("同步后按「批量重命名」里的规则自动改名")
        ol.addWidget(self.rename_on)
        self.ad_skip = QCheckBox("自动处理广告文件")
        self.ad_skip.setChecked(True)
        ol.addWidget(self.ad_skip)
        ad_row = QHBoxLayout()
        ad_row.setContentsMargins(24, 0, 0, 0)
        self.ad_status = hint("")
        ad_row.addWidget(self.ad_status, 1)
        ad_link = button("设置广告词", "Link")
        ad_link.clicked.connect(self._jump_ad_settings)
        ad_row.addWidget(ad_link, 0, Qt.AlignTop)
        ol.addLayout(ad_row)
        fl.addWidget(opts)

        bl.addWidget(form)
        bl.addStretch()
        lay.addWidget(scroll_wrap(body), 1)

        lay.addWidget(hline())
        btn_row = QHBoxLayout()
        btn_row.setSpacing(10)
        btn_row.addWidget(hint("频率过高易触发频控，建议 30 分钟以上"), 1)
        cancel_btn = button("取消", "Ghost")
        cancel_btn.clicked.connect(self.reject)
        btn_row.addWidget(cancel_btn)
        save_btn = button(
            "保存修改" if self.editing_id else "加入同步计划",
            "Primary",
            "check" if self.editing_id else "plus",
        )
        save_btn.clicked.connect(self._on_save)
        btn_row.addWidget(save_btn)
        lay.addLayout(btn_row)
        return page

    def _build_share_input(self) -> QWidget:
        w = QWidget()
        lay = QHBoxLayout(w)
        lay.setContentsMargins(0, 0, 0, 0)
        lay.setSpacing(12)
        self.link = QLineEdit()
        self.link.setPlaceholderText("https://pan.baidu.com/s/xxxx?pwd=xxxx")
        lay.addWidget(field_group("分享链接", self.link), 3)
        self.pwd = QLineEdit()
        self.pwd.setPlaceholderText("带 ?pwd= 可留空")
        self.pwd.setMaxLength(8)
        lay.addWidget(field_group("提取码（可选）", self.pwd), 1)
        return w

    def _build_group_input(self) -> QWidget:
        w = QWidget()
        lay = QVBoxLayout(w)
        lay.setContentsMargins(0, 0, 0, 0)
        lay.setSpacing(6)
        self.group_display = QLineEdit()
        self.group_display.setReadOnly(True)
        self.group_display.setPlaceholderText("点右侧按钮选择群，再进入要同步的文件夹")
        btn = square_button("users", "选择百度群和文件夹", theme.PRIMARY)
        btn.clicked.connect(self._open_group_picker)
        lay.addWidget(field_group(
            "群 / 群文件夹",
            input_with_button(self.group_display, btn),
            "选整群 = 同步群里所有新文件；选具体文件夹 = 只保留该文件夹内容（含深层新增）",
        ))
        return w

    def _build_folder_view(self) -> QWidget:
        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(24, 20, 24, 18)
        lay.setSpacing(12)
        head = PageHeader("选择保存位置", "双击进入文件夹，选好后点「使用此文件夹」")
        back = button("返回表单", "Ghost")
        back.clicked.connect(lambda: self.stack.setCurrentIndex(0))
        head.add_action(back)
        lay.addWidget(head)
        c = card()
        cl = QVBoxLayout(c)
        cl.setContentsMargins(14, 12, 14, 12)
        cl.setSpacing(10)
        self.browser = NetdiskBrowser()
        cl.addWidget(self.browser, 1)
        row = QHBoxLayout()
        row.addStretch()
        use = button("使用此文件夹", "Primary", "check")
        use.clicked.connect(self._use_folder)
        row.addWidget(use)
        cl.addLayout(row)
        lay.addWidget(c, 1)
        return page

    def _load_accounts(self):
        self.account.clear()
        for acc in db.list_accounts():
            self.account.addItem(account_display_name(acc), acc["id"])

    def _refresh_ad_status(self):
        text, custom = _ad_status_summary()
        self.ad_status.setText(text)
        self.ad_status.setStyleSheet("" if custom else f"color:{theme.WARNING};")

    def _jump_ad_settings(self):
        self.reject()
        self.open_ad_settings.emit()

    def _set_tab(self, mode: str):
        self.mode = mode
        self.input_stack.setCurrentIndex(0 if mode == "share" else 1)
        self.target_group.hint_label.setVisible(mode != "share")

    def _open_group_picker(self):
        acc_id = self.account.currentData()
        if acc_id is None:
            QMessageBox.warning(self, "提示", "请先在「设置」添加并选择百度账号")
            return
        acc = db.get_account(acc_id)
        if not acc or (acc.get("provider") or "baidu") != "baidu":
            QMessageBox.warning(self, "提示", "群文件夹同步仅支持百度网盘账号，请先选择百度账号")
            return
        pop = GroupPickerPopup(acc_id, self)
        pop.picked.connect(self._on_group_picked)
        pop.destroyed.connect(lambda _=None, p=pop: self._pickers.remove(p) if p in self._pickers else None)
        gp = self.group_display.mapToGlobal(self.group_display.rect().bottomLeft())
        pop.move(gp)
        pop.show()
        self._pickers.append(pop)

    def _on_group_picked(self, ref: dict):
        self.group_ref = ref
        self.group_display.setText(ref.get("display", ref.get("gname", "")))

    def _pick_folder(self):
        acc_id = self.account.currentData()
        if acc_id is None:
            QMessageBox.warning(self, "提示", "请先在「设置」添加并选择账号")
            return
        self.stack.setCurrentIndex(1)
        self.browser.account_id = acc_id
        self.browser.load(self.target.text().strip() or "/")

    def _use_folder(self):
        self.target.setText(self.browser.current_dir())
        self.stack.setCurrentIndex(0)

    def _populate(self, task: dict):
        idx = self.account.findData(task["account_id"])
        if idx >= 0:
            self.account.setCurrentIndex(idx)
        self.target.setText(task["target_dir"] or "/")
        self.note.setText(task["note"] or "")
        self.rename_on.setChecked(bool(task["rename_on"]))
        self.ad_skip.setChecked(bool(task.get("ad_skip")))
        iv = self.interval.findData(task["interval"])
        if iv < 0:
            self.interval.addItem(interval_label(task["interval"]), task["interval"])
            iv = self.interval.count() - 1
        self.interval.setCurrentIndex(iv)
        if task.get("kind", "share") == "share":
            self.seg.set_current("share")
            self._set_tab("share")
            self.link.setText(task["link"] or "")
            self.pwd.setText(task.get("pwd") or "")
        elif task.get("kind") == "friend":
            # 好友任务保留原 kind，避免编辑后被错误改成群任务
            self.seg.set_current("group")
            self._set_tab("group")
            self.seg.setEnabled(False)
            self.group_ref = {
                "gid": task.get("entity_id"),
                "gname": task.get("entity_name"),
                "display": task.get("entity_name"),
                "kind": "friend",
            }
            self.group_display.setText(f"好友：{task.get('entity_name') or task.get('entity_id') or ''}")
        else:
            self.seg.set_current("group")
            self._set_tab("group")
            ref = {
                "gid": task.get("entity_id"),
                "gname": task.get("entity_name"),
                "display": task.get("entity_name"),
            }
            try:
                fr = json.loads(task.get("link") or "")
                if isinstance(fr, dict) and fr.get("fs_id"):
                    ref.update({
                        "fs_id": fr["fs_id"],
                        "msg_id": str(fr["msg_id"]),
                        "from_uk": str(fr.get("from_uk", "")),
                    })
            except (ValueError, TypeError):
                pass
            self.group_ref = ref
            self.group_display.setText(task.get("entity_name") or "")
        self._refresh_ad_status()

    def _on_save(self):
        account_id = self.account.currentData()
        if account_id is None:
            QMessageBox.warning(self, "提示", "请先在「设置」添加并选择账号")
            return
        target = (self.target.text().strip() or "/")
        if not target.startswith("quark://"):
            target = target.replace("\\", "/")
            if not target.startswith("/"):
                target = "/" + target
            if len(target) > 1:
                target = target.rstrip("/")
        common = {
            "account_id": account_id,
            "target_dir": target,
            "interval": self.interval.currentData(),
            "rename_on": 1 if self.rename_on.isChecked() else 0,
            "ad_skip": 1 if self.ad_skip.isChecked() else 0,
            "note": self.note.text().strip(),
            "enabled": 1,
        }
        if self.mode == "share":
            link = self.link.text().strip()
            if not link:
                QMessageBox.warning(self, "提示", "请填写分享链接")
                return
            data = {**common, "kind": "share", "link": link, "pwd": self.pwd.text().strip()}
        else:
            if not self.group_ref:
                QMessageBox.warning(self, "提示", "请先选择要同步的群 / 群文件夹")
                return
            ref = self.group_ref
            if ref.get("kind") == "friend":
                data = {
                    **common,
                    "kind": "friend",
                    "entity_id": str(ref["gid"]),
                    "entity_name": ref.get("display") or ref.get("gname"),
                    "link": "",
                    "pwd": "",
                    "note": common["note"] or f"好友：{ref.get('display') or ref.get('gname')}",
                }
            else:
                folder = ""
                if ref.get("fs_id"):
                    folder = json.dumps({
                        "fs_id": ref["fs_id"],
                        "msg_id": ref["msg_id"],
                        "from_uk": ref.get("from_uk", ""),
                    })
                data = {
                    **common,
                    "kind": "group",
                    "entity_id": str(ref["gid"]),
                    "entity_name": ref.get("display") or ref.get("gname"),
                    "link": folder,
                    "pwd": "",
                    "note": common["note"] or f"群：{ref.get('display') or ref.get('gname')}",
                }
        self.saved_data = data
        self.accept()


class AutoSyncPage(QWidget):
    tasks_changed = Signal()
    open_ad_settings = Signal()   # 「设置广告词」→ 主窗口切到广告清理页

    def __init__(self):
        super().__init__()
        self.scheduler = None  # 主窗口注入，新增任务后可立即唤醒扫描
        self._workers = []
        self._filter_state = "all"

        root = page_root(self, margins=(24, 20, 24, 18), spacing=14)

        # ---- 顶栏：标题 + 搜索 + 立即扫描 + 新建任务 ----
        self.header = PageHeader("自动同步", "暂无任务")
        self.search = QLineEdit()
        self.search.setPlaceholderText("搜索任务名、账号或路径…")
        self.search.setFixedWidth(210)
        self.search.setClearButtonEnabled(True)
        self.search.textChanged.connect(self.reload_tasks)
        self.header.add_action(self.search)

        scan = button("立即扫描到期", "Ghost", "zap")
        scan.setToolTip("让后台调度器马上检查一遍哪些任务到期")
        scan.clicked.connect(self.wake_scheduler)
        self.header.add_action(scan)

        add_btn = button("新建同步任务", "Primary", "plus")
        add_btn.clicked.connect(lambda: self.open_task_dialog(None))
        self.header.add_action(add_btn)
        root.addWidget(self.header)

        # ---- 状态筛选芯片 + 广告词生效状态 ----
        bar = QHBoxLayout()
        bar.setSpacing(8)
        self._chip_group = QButtonGroup(self)
        self._chip_group.setExclusive(True)
        self._chips: dict[str, QPushButton] = {}
        for key, text in [("all", "全部"), ("active", "正常"), ("error", "有异常"), ("paused", "已暂停")]:
            c = QPushButton(text)
            c.setObjectName("Chip")
            c.setCheckable(True)
            c.setCursor(Qt.PointingHandCursor)
            c.clicked.connect(lambda _=False, k=key: self._set_filter(k))
            self._chip_group.addButton(c)
            self._chips[key] = c
            bar.addWidget(c)
        self._chips["all"].setChecked(True)

        self.ad_status = ElidedLabel("", "Hint")
        self.ad_status.setAlignment(Qt.AlignRight | Qt.AlignVCenter)
        bar.addWidget(self.ad_status, 1)
        ad_link = button("设置广告词", "Link")
        ad_link.clicked.connect(self.open_ad_settings.emit)
        bar.addWidget(ad_link)
        root.addLayout(bar)

        # ---- 全宽任务表 / 空态 ----
        self.list_stack = QStackedWidget()
        self.empty = EmptyState("sync", "还没有同步任务", "点右上角「新建同步任务」，支持分享链接和群文件夹定时增量同步")
        self.list_stack.addWidget(self.empty)

        self.table = QTableWidget(0, 4)
        self.table.setHorizontalHeaderLabels(["任务（账号 · 保存位置）", "同步频率", "运行状态", "操作"])
        setup_table(self.table, row_height=58)
        hh = self.table.horizontalHeader()
        hh.setSectionResizeMode(0, QHeaderView.Stretch)
        hh.setSectionResizeMode(1, QHeaderView.Fixed)
        hh.setSectionResizeMode(2, QHeaderView.Fixed)
        hh.setSectionResizeMode(3, QHeaderView.Fixed)
        self.table.setColumnWidth(1, 144)
        self.table.setColumnWidth(2, 146)
        self.table.setColumnWidth(3, 124)
        self.list_stack.addWidget(table_frame(self.table))
        root.addWidget(self.list_stack, 1)

        root.addWidget(InfoBox(
            "「立即同步」只转新增；「重新同步」会清掉该任务的去重记录再全量拉取。"
            "任务连续失败会自动延长等待时间，成功后恢复。"
        ))

        self._refresh_ad_status()
        self.reload_tasks()

    def _set_filter(self, state: str):
        self._filter_state = state
        self.reload_tasks()

    def on_shown(self):
        self._refresh_ad_status()
        self.reload_tasks()

    def refresh_accounts(self):
        self.reload_tasks()

    def _refresh_ad_status(self):
        text, custom = _ad_status_summary()
        self.ad_status.setText(text)
        self.ad_status.setStyleSheet("" if custom else f"color:{theme.WARNING};")

    def wake_scheduler(self):
        if self.scheduler is not None:
            self.scheduler.wake_now()
        self.header.set_subtitle("已通知后台调度器立即扫描到期任务")

    # ---- 新建 / 编辑弹窗 ----
    def open_task_dialog(self, task: dict | None):
        dlg = TaskFormDialog(self, task=task)
        dlg.open_ad_settings.connect(self.open_ad_settings.emit)
        if dlg.exec() != QDialog.Accepted or not dlg.saved_data:
            return
        data = dlg.saved_data
        if task is None:
            db.add_task(data)
            tip = "任务已加入自动同步计划，后台稍后会自动执行第一次同步。"
        else:
            db.update_task(task["id"], data)
            tip = "任务已更新。"
        db.add_log("info", f"{'更新' if task else '新增'}同步任务：{data.get('note') or data.get('link')}")
        self.reload_tasks()
        self.tasks_changed.emit()
        if self.scheduler is not None:
            self.scheduler.wake_now()
        QMessageBox.information(self, "已保存", tip)

    # ---- 任务列表 ----
    def reload_tasks(self):
        all_tasks = db.list_tasks()
        running = running_task_ids()

        c_all = len(all_tasks)
        c_active = sum(1 for t in all_tasks if t["enabled"] and not int(t.get("fail_count") or 0))
        c_err = sum(1 for t in all_tasks if t["enabled"] and int(t.get("fail_count") or 0) > 0)
        c_paused = sum(1 for t in all_tasks if not t["enabled"])
        self._chips["all"].setText(f"全部 ({c_all})")
        self._chips["active"].setText(f"正常 ({c_active})")
        self._chips["error"].setText(f"有异常 ({c_err})")
        self._chips["paused"].setText(f"已暂停 ({c_paused})")

        q = self.search.text().strip().lower()
        tasks = []
        for t in all_tasks:
            fails = int(t.get("fail_count") or 0)
            if self._filter_state == "active" and (not t["enabled"] or fails):
                continue
            if self._filter_state == "error" and (not t["enabled"] or not fails):
                continue
            if self._filter_state == "paused" and t["enabled"]:
                continue
            if q:
                hay = " ".join([
                    str(t.get("note") or ""),
                    str(t.get("entity_name") or ""),
                    str(t.get("link") or ""),
                    str(t.get("account_name") or ""),
                    str(t.get("target_dir") or ""),
                ]).lower()
                if q not in hay:
                    continue
            tasks.append(t)

        enabled_total = sum(1 for t in all_tasks if t["enabled"])
        self.header.set_subtitle(
            f"启用 {enabled_total} / 共 {c_all} 个任务" if c_all else "暂无任务，点右上角新建"
        )

        if not tasks:
            self.empty.desc.setText(
                "当前筛选条件下没有匹配的任务" if c_all
                else "点右上角「新建同步任务」，支持分享链接和群文件夹定时增量同步"
            )
            self.list_stack.setCurrentIndex(0)
            return

        self.list_stack.setCurrentIndex(1)
        self.table.setRowCount(0)
        self.table.setRowCount(len(tasks))
        for r, t in enumerate(tasks):
            kind = t.get("kind", "share")
            name = t["note"] or t.get("entity_name") or t["link"] or "-"
            kind_text = {"share": "分享", "friend": "好友", "group": "群文件"}.get(kind, kind)
            sub = f"{kind_text} · {t.get('account_name') or '账号已删除'} · 保存至 {t['target_dir'] or '/'}"
            self.table.setCellWidget(r, 0, two_line_cell(
                name, sub, "link" if kind == "share" else "users",
                theme.PRIMARY if kind == "share" else "#7C3AED",
            ))

            freq = ComboBox()
            freq.setObjectName("Compact")
            freq.setFixedWidth(116)
            freq.setCursor(Qt.PointingHandCursor)
            keys = list(INTERVAL_CHOICES)
            if t["interval"] in INTERVAL_SECONDS and t["interval"] not in keys:
                keys.insert(0, t["interval"])
            for key in keys:
                freq.addItem(interval_label(key), key)
            fi = freq.findData(t["interval"])
            freq.setCurrentIndex(fi if fi >= 0 else 0)
            freq.setToolTip("修改该任务的同步频率，选择后立即生效")
            freq.activated.connect(
                lambda _=0, tid=t["id"], cb=freq: self.change_interval(tid, cb.currentData())
            )
            cell = QWidget()
            cl = QHBoxLayout(cell)
            cl.setContentsMargins(6, 0, 6, 0)
            cl.setAlignment(Qt.AlignVCenter | Qt.AlignLeft)
            cl.addWidget(freq)
            self.table.setCellWidget(r, 1, cell)

            fails = int(t.get("fail_count") or 0)
            tip = ""
            if t["id"] in running:
                stxt, kind_ = "运行中", "primary"
                tip = "正在同步，完成后自动刷新"
            elif not t["enabled"]:
                stxt, kind_ = "已暂停", "muted"
                tip = "定时同步已暂停（点右边的播放按钮恢复）"
            elif fails:
                nxt = next_run_ts(t)
                stxt, kind_ = f"{_short_time(nxt)} 重试", "danger"
                tip = f"已连续失败 {fails} 次，将在 {_short_time(nxt)} 重试（失败越多等待越久）"
            else:
                nxt = next_run_ts(t)
                if nxt:
                    stxt, kind_ = f"下次 {_short_time(nxt)}", "success"
                    tip = f"下次同步时间：{fmt_time(nxt, '%Y-%m-%d %H:%M')}"
                else:
                    stxt, kind_ = "等待首次同步", "info"
                    tip = "新任务会在调度器下一轮扫描时立即同步"
            pc = pill_cell(stxt, kind_)
            pc.setToolTip(tip)
            self.table.setCellWidget(r, 2, pc)

            run_b = icon_button("refresh", theme.PRIMARY, "立即同步（只转新增）")
            run_b.clicked.connect(lambda _=False, tt=dict(t): self.run_now(tt))
            toggle_b = icon_button(
                "pause" if t["enabled"] else "play",
                theme.WARNING if t["enabled"] else theme.SUCCESS,
                "暂停定时同步" if t["enabled"] else "恢复定时同步",
            )
            toggle_b.clicked.connect(lambda _=False, tid=t["id"], en=t["enabled"]: self.toggle(tid, en))
            more_b = icon_button("more", theme.TEXT_2, "更多：编辑 / 重新同步 / 删除")
            more_b.clicked.connect(lambda _=False, tt=dict(t), b=more_b: self._show_more_menu(tt, b))
            self.table.setCellWidget(r, 3, actions_cell([run_b, toggle_b, more_b]))

    def _show_more_menu(self, task: dict, anchor: QWidget):
        menu = QMenu(self)
        a_edit = menu.addAction(make_icon("edit", theme.TEXT_2, 16), "编辑任务")
        a_resync = menu.addAction(make_icon("refresh", theme.WARNING, 16), "重新同步（全量）")
        menu.addSeparator()
        a_del = menu.addAction(make_icon("trash", theme.DANGER, 16), "删除任务")
        chosen = menu.exec(anchor.mapToGlobal(anchor.rect().bottomLeft()))
        if chosen is a_edit:
            self.open_task_dialog(task)
        elif chosen is a_resync:
            self.resync_now(task)
        elif chosen is a_del:
            self.on_delete(task["id"])

    def toggle(self, task_id: int, currently_enabled: int):
        db.set_task_enabled(task_id, not currently_enabled)
        self.reload_tasks()
        self.tasks_changed.emit()

    def change_interval(self, task_id: int, interval: str):
        db.set_task_interval(task_id, interval)
        db.add_log("info", f"已将任务同步频率改为「{interval_label(interval)}」", task_id)
        self.reload_tasks()
        self.tasks_changed.emit()

    def on_delete(self, task_id: int):
        if QMessageBox.question(self, "删除任务", "确定删除该任务？已同步的文件不会被删除。") == QMessageBox.Yes:
            db.delete_task(task_id)
            self.reload_tasks()
            self.tasks_changed.emit()

    def resync_now(self, task: dict):
        if task.get("account_id") is None or db.get_account(task["account_id"]) is None:
            QMessageBox.warning(self, "账号不可用", "该任务绑定的账号已删除，请重建任务")
            return
        if QMessageBox.question(
            self, "重新同步",
            "将清除该任务的「已转记录」并重新转存全部文件。\n"
            "已存在于目标目录的同名文件会被跳过，不会产生副本。\n\n确定？",
        ) != QMessageBox.Yes:
            return
        n = db.clear_transferred(task["id"])
        db.add_log("info", f"重新同步「{task.get('note') or task.get('entity_name') or ''}」：已清除 {n} 条去重记录", task["id"])
        self.run_now(task)

    def run_now(self, task: dict):
        if task.get("account_id") is None or db.get_account(task["account_id"]) is None:
            QMessageBox.warning(self, "账号不可用", "该任务绑定的账号已删除，请重建任务")
            return
        if is_task_running(task.get("id")):
            QMessageBox.information(self, "正在运行", "该任务正在同步中，请稍候。")
            return
        worker = TransferWorker(task)
        worker.finished_task.connect(self._on_transfer_done)
        worker.finished.connect(lambda w=worker: self._workers.remove(w) if w in self._workers else None)
        self._workers.append(worker)
        worker.start()
        QTimer.singleShot(300, self.reload_tasks)
        self.header.set_subtitle("同步已在后台执行，完成后会弹窗提示，进度见「运行记录」")

    def _on_transfer_done(self, result: dict):
        if result.get("busy"):
            self.reload_tasks()
            return
        msg = f"新增 {result['transferred']}，跳过 {result['skipped']}，改名 {result['renamed']}"
        if result.get("error"):
            QMessageBox.warning(self, "同步完成（含错误）", msg + f"\n错误：{result['error']}")
        else:
            QMessageBox.information(self, "同步完成", msg)
        self.reload_tasks()
