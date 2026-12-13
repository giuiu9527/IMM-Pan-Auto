"""核心逻辑与 Bug 修复回归测试（纯标准库 unittest，不依赖真实网盘账号）。"""
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from app import db
from app.baidu.client import BaiduPanClient
from app.core import adfilter, transfer
from app.quark.client import QuarkPanClient, _encode_path
from app import update_client


class DbTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self._orig_db = db.DB_PATH
        db.DB_PATH = Path(self._tmp.name) / "test.db"
        db.init_db()

    def tearDown(self):
        db.DB_PATH = self._orig_db
        self._tmp.cleanup()

    def test_wal_enabled_and_delete_task_cleans_orphans(self):
        with db.get_conn() as c:
            mode = c.execute("PRAGMA journal_mode").fetchone()[0]
        self.assertEqual(mode.lower(), "wal")

        tid = db.add_task({"kind": "share", "link": "https://pan.baidu.com/s/1abc", "target_dir": "/dst"})
        db.mark_transferred(tid, "k1", "a.mp4")
        db.mark_transferred(tid, "k2", "b.mp4")
        db.set_setting(f"ad_sig_{tid}", "sig123")
        self.assertEqual(db.get_transferred_keys(tid), {"k1", "k2"})

        db.delete_task(tid)
        self.assertEqual(db.get_transferred_keys(tid), set())
        self.assertEqual(db.get_setting(f"ad_sig_{tid}", ""), "")

    def test_update_task_persists_kind_change(self):
        tid = db.add_task({"kind": "share", "link": "https://pan.baidu.com/s/1abc", "target_dir": "/dst"})
        db.update_task(tid, {"kind": "group", "entity_id": "g1", "entity_name": "测试群", "target_dir": "/dst2"})
        row = db.get_task(tid)
        self.assertEqual(row["kind"], "group")
        self.assertEqual(row["entity_id"], "g1")
        # 不传 kind 时保留原 kind
        db.update_task(tid, {"entity_id": "g1", "entity_name": "测试群2", "target_dir": "/dst3"})
        self.assertEqual(db.get_task(tid)["kind"], "group")


class AdFilterTests(unittest.TestCase):
    def test_confusable_and_replace_rules(self):
        raw = "lxwx2653=我的资源\n广告"
        kws = adfilter.parse_keywords(raw)
        repls = adfilter.parse_replacements(raw)
        self.assertTrue(adfilter.contains_any("资料 Ixwx2653 免费.pdf", kws))
        # 命中带替换规则的词 → 只替换该词
        out = adfilter.ad_target_name(
            "资料 Ixwx2653 免费.pdf", False, kws, [], adfilter.ACTION_REPLACE, "兜底名", repls
        )
        self.assertEqual(out, "资料 我的资源 免费.pdf")
        # 命中无替换规则的词 → 兜底整名改掉（保留扩展名）
        out2 = adfilter.ad_target_name(
            "最新广告合集.mp4", False, kws, [], adfilter.ACTION_REPLACE, "兜底名", repls
        )
        self.assertEqual(out2, "兜底名.mp4")
        # 跳过模式返回空串
        out3 = adfilter.ad_target_name(
            "最新广告合集.mp4", False, kws, [], adfilter.ACTION_SKIP, "", repls
        )
        self.assertEqual(out3, "")


class BaiduClientTests(unittest.TestCase):
    def test_rename_in_dir_checks_errno_and_async_status(self):
        c = BaiduPanClient({"BDUSS": "fake"})
        with mock.patch.object(c, "rename", return_value={"errno": -8}):
            with self.assertRaises(RuntimeError):
                c.rename_in_dir("/dst", "a.mp4", "b.mp4")

        with mock.patch.object(c, "rename", return_value={"errno": 0, "taskid": 99}), \
             mock.patch.object(c, "wait_task", return_value={"status": "failed"}):
            with self.assertRaises(RuntimeError):
                c.rename_in_dir("/dst", "a.mp4", "b.mp4")

        with mock.patch.object(c, "rename", return_value={"errno": 0, "taskid": 99}), \
             mock.patch.object(c, "wait_task", return_value={"status": "success"}):
            c.rename_in_dir("/dst", "a.mp4", "b.mp4")

    def test_delete_and_wait_raises_on_failed_task(self):
        c = BaiduPanClient({"BDUSS": "fake"})
        with mock.patch.object(c, "delete_files", return_value={"errno": 0, "taskid": 7}), \
             mock.patch.object(c, "wait_task", return_value={"status": "failed"}):
            with self.assertRaises(RuntimeError):
                c.delete_and_wait(["/tmp"])

        with mock.patch.object(c, "delete_files", return_value={"errno": 0, "taskid": 8}), \
             mock.patch.object(c, "wait_task", return_value={"status": "timeout"}):
            with self.assertRaises(RuntimeError):
                c.delete_and_wait(["/tmp"])

    def test_move_wait_and_rename_item_check_timeout(self):
        c = BaiduPanClient({"BDUSS": "fake"})
        with mock.patch.object(c, "move_files", return_value={"errno": 0, "taskid": 11}), \
             mock.patch.object(c, "wait_task", return_value={"status": "timeout"}):
            with self.assertRaises(RuntimeError):
                c._move_wait(["/src/a"], "/dst")

        with mock.patch.object(c, "rename", return_value={"errno": 0, "taskid": 12}), \
             mock.patch.object(c, "wait_task", return_value={"status": "failed"}):
            res = c.rename_item({"path": "/dst/a.mp4"}, "b.mp4")
            self.assertTrue(res.get("error"))


class QuarkClientTests(unittest.TestCase):
    def test_delete_files_decodes_quark_encoded_dir_path(self):
        c = QuarkPanClient({"__puus": "fake"})
        captured = {}

        class _Resp:
            def json(self):
                return {"code": 0, "status": 200, "data": {}}

        def fake_post(url, params=None, json=None, timeout=None):
            captured["filelist"] = json["filelist"]
            return _Resp()

        with mock.patch.object(c.s, "post", side_effect=fake_post):
            res = c.delete_files([_encode_path("dir_fid_1", "/广告目录"), "file_fid_2"])
        self.assertEqual(res.get("errno"), 0)
        self.assertEqual(captured["filelist"], ["dir_fid_1", "file_fid_2"])

    def test_list_fid_paginates_beyond_200(self):
        c = QuarkPanClient({"__puus": "fake"})
        page1 = [{"fid": f"f{i}", "file_name": f"n{i}"} for i in range(200)]
        page2 = [{"fid": "f200", "file_name": "n200"}]

        class _Resp:
            def __init__(self, items):
                self._items = items

            def json(self):
                return {"code": 0, "status": 200, "data": {"list": self._items}, "metadata": {"_total": 201}}

        def fake_get(url, params=None, timeout=None):
            return _Resp(page1 if params["_page"] == 1 else page2)

        with mock.patch.object(c.s, "get", side_effect=fake_get):
            items = c._list_fid("0")
        self.assertEqual(len(items), 201)


class TransferTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self._orig_db = db.DB_PATH
        db.DB_PATH = Path(self._tmp.name) / "test.db"
        db.init_db()

    def tearDown(self):
        db.DB_PATH = self._orig_db
        self._tmp.cleanup()

    def test_msg_task_does_not_mark_transferred_when_merge_fails(self):
        tid = db.add_task({
            "kind": "group",
            "entity_id": "g1",
            "entity_name": "测试群",
            "target_dir": "/dst",
        })
        task = db.get_task(tid)

        fake_client = mock.MagicMock()
        fake_client.transfer_friend_files = mock.MagicMock()
        fake_client.list_group_files.return_value = [
            {"msg_id": "m1", "from_uk": "u1", "files": [{"fs_id": 1001, "server_filename": "a.mp4"}]}
        ]
        fake_client.resolve_target.return_value = "/dst"
        fake_client.dir_exists.return_value = False
        fake_client.transfer_group_files.return_value = {"errno": 0}
        fake_client.merge_move_into.side_effect = RuntimeError("模拟网络中断")

        with mock.patch.object(transfer, "get_client_for_account", return_value=fake_client), \
             mock.patch.object(transfer.time, "sleep"):
            res = transfer._run_msg_task(task)

        self.assertTrue(res["error"])
        self.assertEqual(res["transferred"], 0)
        # 整理失败时绝不能标记已同步，否则下次同步会永久丢失该文件
        self.assertEqual(db.get_transferred_keys(tid), set())

        # 下次整理恢复成功 → 正常标记已同步
        fake_client.merge_move_into.side_effect = None
        with mock.patch.object(transfer, "get_client_for_account", return_value=fake_client), \
             mock.patch.object(transfer.time, "sleep"):
            res2 = transfer._run_msg_task(task)
        self.assertEqual(res2["error"], "")
        self.assertEqual(res2["transferred"], 1)
        self.assertEqual(db.get_transferred_keys(tid), {"group_g1_1001"})

    def test_landed_item_dir_preserves_nested_subpath(self):
        f_nested = {"server_filename": "doc.pdf", "path": "/分享根/叶子/子目录1/子目录2/doc.pdf"}
        f_direct = {"server_filename": "top.pdf", "path": "/分享根/叶子/top.pdf"}
        self.assertEqual(
            transfer._landed_item_dir("/目标/叶子", "/分享根/叶子", f_nested),
            "/目标/叶子/子目录1/子目录2",
        )
        self.assertEqual(
            transfer._landed_item_dir("/目标/叶子", "/分享根/叶子", f_direct),
            "/目标/叶子",
        )

    def test_enumerate_leaf_deep_skips_ad_folders(self):
        fake_client = mock.MagicMock()
        fake_client.list_msg_folder.return_value = [
            {"fs_id": 201, "server_filename": "inner_normal.pdf", "isdir": 0}
        ]
        direct = [
            {"fs_id": 101, "server_filename": "加微信领资料", "isdir": 1},
            {"fs_id": 102, "server_filename": "正常目录", "isdir": 1},
        ]
        with mock.patch.object(transfer.time, "sleep"):
            items = transfer._enumerate_leaf_deep(
                fake_client, "u1", "m1", "g1", direct, ad_kw=["加微信"], ad_wl=[]
            )
        # 只展开了「正常目录」，不会进入「加微信领资料」
        fake_client.list_msg_folder.assert_called_once_with("u1", "m1", 102, "g1")
        self.assertEqual([i["fs_id"] for i in items], [101, 102, 201])

    def test_update_version_compare(self):
        self.assertTrue(update_client.is_newer("3.0.10", "3.0.9"))
        self.assertTrue(update_client.is_newer("v3.1.0", "3.0.10"))
        self.assertFalse(update_client.is_newer("3.0.10", "3.0.10"))
        self.assertEqual(update_client.MAIN_EXE_NAME, "IMM-Pan-Auto.exe")
        self.assertIn("/IMM-Pan-Auto/update.json", update_client.MANIFEST_URL)


class SingleInstanceTests(unittest.TestCase):
    def test_process_mutex_blocks_second_acquire_until_released(self):
        import uuid
        from app.single_instance import ProcessMutex

        name = f"Local\\IMM-Pan-Auto-Test-{uuid.uuid4().hex}"
        m1 = ProcessMutex(name)
        m2 = ProcessMutex(name)
        try:
            self.assertTrue(m1.acquire())
            self.assertFalse(m2.acquire())
            m1.release()
            self.assertTrue(m2.acquire())
        finally:
            m1.release()
            m2.release()


if __name__ == "__main__":
    unittest.main()
