"""百度网盘文件管理与分享记录。"""
import re
import time
from pathlib import Path

from PySide6.QtCore import Qt, QThread, Signal, QItemSelectionModel
from PySide6.QtWidgets import (
    QApplication, QAbstractItemView, QFileDialog, QHeaderView, QHBoxLayout,
    QLabel, QLineEdit, QMenu, QMessageBox, QSpinBox, QStackedWidget, QTableWidget,
    QTableWidgetItem, QVBoxLayout, QWidget,
)

from app import db
from app.core import sharing
from app.netdisk import account_display_name, get_client_for_account
from app.ui.netdisk_browser import NetdiskBrowser
from app.ui.widgets import (
    ComboBox, PageHeader, SegmentBar, button, card, fmt_time, hint,
    page_root, setup_table,
)


class ShareWorker(QThread):
    progress = Signal(str)

    def __init__(self, account, action, groups=None, **options):
        super().__init__()
        self.account = account
        self.action = action
        self.groups = groups
        self.options = options
        self.rows = []
        self.errors = []

    def run(self):
        try:
            client = get_client_for_account(self.account)
            if client is None:
                raise RuntimeError("请先登录百度网盘")
            if self.action == "load":
                self.rows = sharing.history(client, self.account)
            elif self.action in ("copy", "export"):
                for i, row in enumerate(self.groups, 1):
                    if self.isInterruptionRequested():
                        return
                    self.progress.emit(f"正在查询提取码 {i} / {len(self.groups)}")
                    try:
                        pwd = client.share_password(row["id"])
                        if pwd:
                            self.rows.append(dict(row, pwd=pwd))
                    except RuntimeError as exc:
                        self.errors.append(str(exc))
                        break
                    if i < len(self.groups):
                        self.msleep(300)
            else:
                self.rows, self.errors = sharing.run_batch(
                    client, self.account, self.groups, **self.options,
                    progress=self.progress.emit, stopped=self.isInterruptionRequested,
                )
        except Exception as exc:
            self.errors.append(str(exc))


class FileSharePage(QWidget):
    def __init__(self):
        super().__init__()
        self._workers = []
        self.records = []
        root = page_root(self)
        self.header = PageHeader("文件管理", "浏览百度网盘，创建和管理分享链接")
        self.account = self.header.add_action(ComboBox())
        self.account.setFixedWidth(245)
        self.account.currentIndexChanged.connect(self._switch_account)
        self.stop_btn = self.header.add_action(button("停止批量操作"))
        self.stop_btn.hide()
        self.stop_btn.clicked.connect(self._interrupt)
        root.addWidget(self.header)
        self.tabs = SegmentBar([("files", "网盘文件"), ("history", "分享记录")])
        root.addWidget(self.tabs, 0, Qt.AlignLeft)
        self.stack = QStackedWidget()
        root.addWidget(self.stack, 1)
        files = card()
        self.stack.addWidget(files)
        layout = QVBoxLayout(files)
        layout.setContentsMargins(16, 16, 16, 16)
        layout.setSpacing(12)
        self.browser = NetdiskBrowser(show_modified=True)
        layout.addWidget(self.browser, 1)
        tools = QHBoxLayout()
        layout.addLayout(tools)
        select = button("全选")
        select.clicked.connect(self.browser.list.selectAll)
        tools.addWidget(select)
        self.count = QLabel()
        tools.addWidget(self.count)
        tools.addStretch()
        self.mode = ComboBox()
        self.mode.addItems(["合并分享", "逐项分享"])
        tools.addWidget(self.mode)
        self.period = ComboBox()
        for days, text in ((1, "1 天"), (7, "7 天"), (30, "30 天"), (365, "1 年"), (0, "永久")):
            self.period.addItem(text, days)
        self.period.setCurrentIndex(1)
        tools.addWidget(self.period)
        self.pwd = QLineEdit()
        self.pwd.setPlaceholderText("提取码（留空随机）")
        self.pwd.setFixedWidth(165)
        tools.addWidget(self.pwd)
        tools = QHBoxLayout()
        layout.addLayout(tools)
        self.limit = ComboBox()
        self.limit.addItems(["不限人数", "每条限 1 人"])
        tools.addWidget(self.limit)
        self.quantity = QLabel("生成数量")
        tools.addWidget(self.quantity)
        self.copies = QSpinBox()
        self.copies.setRange(1, 100)
        self.copies.setButtonSymbols(QSpinBox.PlusMinus)
        self.copies.setSuffix(" 条")
        self.copies.setMinimumSize(90, 34)
        tools.addWidget(self.copies)
        self.total = QLabel()
        tools.addWidget(self.total)
        tools.addStretch()
        self.mode.currentIndexChanged.connect(self._selection)
        self.copies.valueChanged.connect(self._selection)
        self.create = button("创建分享", "Primary")
        tools.addWidget(self.create)
        layout.addWidget(hint("链接自动携带提取码。选择「每条限 1 人」时，每位接收者请分配不同的链接。"))
        self.create.clicked.connect(self._create)
        listing = self.browser.list
        listing.itemSelectionChanged.connect(self._selection)
        listing.setContextMenuPolicy(Qt.CustomContextMenu)
        listing.customContextMenuRequested.connect(self._menu)

        history = card()
        self.stack.addWidget(history)
        layout = QVBoxLayout(history)
        layout.setContentsMargins(16, 16, 16, 16)
        lookup = QHBoxLayout()
        self.query = QLineEdit()
        self.query.setPlaceholderText("粘贴一条或多条分享链接反查，也可输入文件名或分享 ID")
        self.query.setClearButtonEnabled(True)
        self.query.returnPressed.connect(self._load)
        self.query.textChanged.connect(lambda: self._render())
        lookup.addWidget(self.query, 1)
        find = button("反查分享")
        find.clicked.connect(self._load)
        lookup.addWidget(find)
        layout.addLayout(lookup)
        tools = QHBoxLayout()
        layout.addLayout(tools)
        self.summary = QLabel()
        tools.addWidget(self.summary, 1)
        self.table = QTableWidget(0, 6)
        setup_table(self.table, selectable=True)
        self.table.setFocusPolicy(Qt.StrongFocus)
        self.table.setSelectionMode(QAbstractItemView.ExtendedSelection)
        self.table.setHorizontalHeaderLabels(["分享名称", "链接", "提取码", "人数限制", "创建时间", "有效期至"])
        for col in (0, 1):
            self.table.horizontalHeader().setSectionResizeMode(col, QHeaderView.Stretch)
        for col, width in enumerate((78, 86, 140, 140), 2):
            self.table.setColumnWidth(col, width)
        layout.addWidget(self.table, 1)
        self.copy = button("复制链接", "Primary")
        self.export = button("导出 TXT")
        self.cancel = button("取消分享", "Danger")
        for btn, slot in (
            (button("刷新"), self._load), (button("全选"), self.table.selectAll),
            (self.copy, lambda: self._output("copy")), (self.export, lambda: self._output("export")),
            (self.cancel, self._cancel),
        ):
            tools.addWidget(btn)
            btn.clicked.connect(slot)
        layout.addWidget(hint("复制和导出时每行一条链接，自动填入提取码。反查仅匹配当前账号，取消分享前请核对选中的链接。"))
        self.table.itemSelectionChanged.connect(self._selection)
        self.tabs.changed.connect(self._tab)
        self._selection()

    def on_shown(self):
        old = self.account.currentData()
        self.account.blockSignals(True)
        self.account.clear()
        for acc in db.list_accounts("baidu"):
            self.account.addItem(account_display_name(acc), acc["id"])
            if acc.get("is_active"):
                self.account.setCurrentIndex(self.account.count() - 1)
        index = self.account.findData(old)
        if index >= 0:
            self.account.setCurrentIndex(index)
        self.account.blockSignals(False)
        if old != self.account.currentData() or old is None:
            self._switch_account()

    def _switch_account(self):
        aid = self.account.currentData()
        self.records = []
        self.query.clear()
        self._render()
        self.pwd.clear()
        self.limit.setCurrentIndex(0)
        self.copies.setValue(1)
        self.browser.clear_account()
        self._busy(bool(self._workers))
        self.header.set_subtitle("浏览百度网盘，创建和管理分享链接" if aid else "请先到设置添加百度网盘账号")
        if aid and not self._workers:
            self._tab(self.tabs.current)

    def _tab(self, key):
        self.stack.setCurrentIndex(int(key == "history"))
        if key == "history":
            self._load()
        elif self.browser.account_id != self.account.currentData():
            self.browser.set_account(self.account.currentData())

    def _busy(self, busy):
        self.account.setEnabled(not busy)
        enabled = not busy and self.account.currentData() is not None
        self.stack.setEnabled(enabled)
        self.tabs.setEnabled(enabled)

    def _selection(self):
        n = len(self.browser.list.selectedItems())
        self.count.setText(f"已选 {n} 项")
        separate = bool(self.mode.currentIndex())
        self.quantity.setText("每项生成" if separate else "合并生成")
        total = (n if separate else int(n > 0)) * self.copies.value()
        self.total.setText(f"共 {total} 条链接")
        self.create.setEnabled(n > 0)
        n = len(self.table.selectionModel().selectedRows())
        self.summary.setText(f"共 {self.table.rowCount()} 条，已选 {n} 条")
        for btn in (self.copy, self.export, self.cancel):
            btn.setEnabled(n > 0)

    def _menu(self, pos):
        listing = self.browser.list
        item = listing.itemAt(pos)
        if not item:
            return
        if not item.isSelected():
            listing.clearSelection()
            item.setSelected(True)
        menu = QMenu(self)
        menu.addAction("创建分享", self._create)
        menu.exec(listing.viewport().mapToGlobal(pos))
        menu.deleteLater()

    def _confirm(self, title, text):
        box = QMessageBox(QMessageBox.Question, title, "", parent=self)
        box.setTextFormat(Qt.PlainText)
        box.setText(text)
        ok = box.addButton(title, QMessageBox.AcceptRole)
        back = box.addButton("返回", QMessageBox.RejectRole)
        box.setDefaultButton(back)
        box.exec()
        return box.clickedButton() == ok

    def _create(self):
        items = [i.data(Qt.UserRole) for i in self.browser.list.selectedItems()]
        if not items:
            return
        pwd = self.pwd.text().strip()
        if pwd and not re.fullmatch("[A-Za-z0-9]{4}", pwd):
            QMessageBox.warning(self, "提取码格式错误", "请输入 4 位英文字母或数字，或留空随机生成。")
            return
        groups = sharing.make_groups(items, self.mode.currentIndex(), self.copies.value())
        names = "\n".join(x["server_filename"] for x in items[:5])
        if len(items) > 5:
            names += "\n……"
        if self._confirm("创建分享", f"{self.account.currentText()}\n{names}\n\n"
                         f"共 {len(items)} 项，将生成 {len(groups)} 条链接，有效期：{self.period.currentText()}。"
                         f"\n{self.limit.currentText()}，链接自动携带提取码。文件夹内的内容也将一并分享。"):
            self._start("create", groups, period=self.period.currentData(), pwd=pwd,
                        limit_one=bool(self.limit.currentIndex()))

    def _selected(self):
        return [self.visible_rows[i] for i in sorted(x.row() for x in self.table.selectionModel().selectedRows())]

    def _output(self, action, lookup=True):
        rows = self._selected()
        if not rows:
            return
        missing = [row for row in rows if not row["pwd"] and row["link"]]
        if missing and lookup:
            self._start(action, missing)
            return
        if any(not row["link"] for row in rows):
            QMessageBox.warning(self, "缺少链接", "部分记录没有分享链接，请重新选择。")
            return
        if missing and not self._confirm("继续", f"{len(missing)} 条链接未查到提取码，仍要输出这些链接吗？"):
            return
        text = sharing.share_text(rows)
        if action == "copy":
            QApplication.clipboard().setText(text)
            self.header.set_subtitle(f"已复制 {len(rows)} 条链接，每行一条")
            return

        path, _ = QFileDialog.getSaveFileName(self, "导出选中的分享记录", "分享记录.txt", "文本文件 (*.txt)")
        if path:
            try:
                Path(path).write_text(text, encoding="utf-8-sig")
                self.header.set_subtitle(f"已导出至 {path}")
            except OSError as exc:
                QMessageBox.warning(self, "导出失败", str(exc))

    def _cancel(self):
        rows = self._selected()
        preview = "\n".join(r["link"] for r in rows[:4])
        if self._confirm("取消分享", f"确认取消选中的 {len(rows)} 条分享？原链接将失效，网盘文件会保留。\n\n{preview}"):
            self._start("cancel", [[r] for r in rows])

    def _load(self):
        self._start("load")

    def _start(self, action, groups=None, **options):
        if self._workers or self.account.currentData() is None:
            return
        self._busy(True)
        self.stop_btn.setVisible(bool(groups and len(groups) > 1))
        self.header.set_subtitle("正在读取分享记录…" if action == "load" else "正在提交…")
        worker = ShareWorker(self.account.currentData(), action, groups, **options)
        self._workers.append(worker)
        worker.progress.connect(self.header.set_subtitle)
        worker.finished.connect(self._finished)
        worker.start()

    def _interrupt(self):
        if self._workers:
            self._workers[0].requestInterruption()
            self.stop_btn.hide()
            self.header.set_subtitle("当前请求完成后停止")

    def _finished(self):
        worker = self._workers.pop()
        self.stop_btn.hide()
        self._busy(False)
        if worker.account != self.account.currentData():
            self._switch_account()
            return
        ids = {r["id"] for r in worker.rows}
        if worker.action in ("copy", "export"):
            codes = {r["id"]: r["pwd"] for r in worker.rows}
            selected = self._selected()
            for row in selected:
                if row["id"] in codes:
                    row["pwd"] = codes[row["id"]]
            self._render({r["id"] for r in selected})
            if worker.isInterruptionRequested():
                self.header.set_subtitle("已停止查询")
                return
            self.header.set_subtitle("查询提取码失败" if worker.errors else "提取码查询完成")
            self._output(worker.action, lookup=False)
            return
        if worker.action == "load":
            if not worker.errors:
                self.records = worker.rows
            msg = "刷新失败，保留上次结果" if worker.errors else "已从百度网盘读取分享记录"
            if not worker.errors and self.query.text().strip():
                msg = f"当前账号匹配 {len(sharing.find_shares(self.records, self.query.text()))} 条分享"
        else:
            self.records = [r for r in self.records if r["id"] not in ids]
            if worker.action == "create" and ids:
                self.records = worker.rows + self.records
                self.query.clear()
                self.tabs.set_current("history")
                self.stack.setCurrentIndex(1)
                self.pwd.clear()
                self.copies.setValue(1)
                self.limit.setCurrentIndex(0)
                self.browser.list.clearSelection()
            verb = "创建" if worker.action == "create" else "取消"
            msg = f"已{verb} {len(ids)} / {len(worker.groups)} 条分享"
            if worker.action == "create" and ids:
                msg += "，已选中本次结果。点击刷新查看全部记录"
        self._render(ids if worker.action == "create" else set())
        self.header.set_subtitle(msg)
        if worker.errors:
            box = QMessageBox(QMessageBox.Warning, "分享操作提示", msg, parent=self)
            box.setTextFormat(Qt.PlainText)
            box.setInformativeText("\n".join(worker.errors[:4]))
            if len(worker.errors) > 4:
                box.setDetailedText("\n".join(worker.errors))
            box.exec()

    def _render(self, selected=()):
        table = self.table
        table.blockSignals(True)
        table.clearSelection()
        self.visible_rows = sharing.find_shares(self.records, self.query.text())
        table.setRowCount(len(self.visible_rows))
        for i, row in enumerate(self.visible_rows):
            expiry = fmt_time(row["expires"], "%Y-%m-%d %H:%M") or "永久"
            if row["status"]:
                expiry = "不可用"
            elif row["expires"] and row["expires"] <= time.time():
                expiry = "已过期"
            limit = {0: "不限", 1: "1 人"}.get(row.get("view_limit"), "未知")
            link = sharing.share_link(row)
            short = row["link"].removeprefix("https://pan.baidu.com/s/").split("?")[0]
            values = (row["name"], short, row["pwd"] or "待查询", limit,
                      fmt_time(row["created"], "%Y-%m-%d %H:%M"), expiry)
            for j, value in enumerate(values):
                cell = QTableWidgetItem(value)
                cell.setToolTip(link if j == 1 else value)
                table.setItem(i, j, cell)
            if row["id"] in selected:
                table.selectionModel().select(table.model().index(i, 0),
                                              QItemSelectionModel.Select | QItemSelectionModel.Rows)
        table.blockSignals(False)
        table.scrollToTop()
        self._selection()

    def stop(self):
        for worker in self._workers + self.browser._workers:
            worker.requestInterruption()
            worker.wait()
