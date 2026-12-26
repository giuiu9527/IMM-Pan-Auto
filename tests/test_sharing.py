import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from app import db
from app.baidu.client import BaiduPanClient
from app.core import sharing


class ShareTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        path = patch.object(db, "DB_PATH", Path(temp.name) / "test.db")
        path.start()
        self.addCleanup(path.stop)
        db.init_db()
        self.aid = db.add_account("test", {})
        self.client = BaiduPanClient({})
        self.client._share_request = Mock()

    def test_merged(self):
        items = [{"fs_id": i, "server_filename": str(i)} for i in (1, 2)]
        self.client._share_request.return_value = dict(shareid=11, shorturl="link", ctime=100)
        rows, errors = sharing.run_batch(self.client, self.aid, [items], period=7, pwd="a2bc")
        self.assertEqual(errors, [])
        self.assertEqual(rows[0]["expires"], 100 + 7 * 86400)
        data = self.client._share_request.call_args.kwargs["data"]
        self.assertEqual(data["fid_list"], "[1, 2]")
        self.assertEqual(data["pwd"], "a2bc")
        self.assertEqual(data["view_cnt"], 0)
        with self.assertRaises(ValueError):
            self.client.create_share(items, 7, "bad!")
        self.client._share_request.assert_called_once()

    @patch("app.core.sharing.time.sleep")
    def test_independent_partial_failure_and_cancel(self, _sleep):
        self.client._share_request.side_effect = [
            RuntimeError("受限"), dict(shareid=12, shorturl="link"), {},
        ]
        groups = [[dict(fs_id=i, server_filename=f"item{i}")] for i in (1, 2)]
        rows, errors = sharing.run_batch(self.client, self.aid, groups, period=1)
        self.assertEqual(errors, ["item1：受限"])
        self.assertEqual(len(rows), 1)
        code, limit = db.share_details(self.aid)[12]
        self.assertEqual(limit, 0)
        self.assertRegex(code, r"^[a-z0-9]{4}$")
        self.assertEqual(sharing.share_text(rows), f"link?pwd={code}")
        self.assertEqual(sharing.run_batch(self.client, self.aid, [rows]), (rows, []))
        self.assertEqual(db.share_details(self.aid), {})
        self.client._share_request.assert_called_with("cancel", data={"shareid_list": "[12]"})

    def test_history_pages_and_account_isolation(self):
        other = db.add_account("other", {})
        db.set_share_code(other, 2, "aaaa")
        db.set_share_code(self.aid, 1, "bbbb")
        self.client._share_request.side_effect = [
            dict(list=[dict(shareId=1, ctime=1, typicalPath="/folder/test", shortlink="url1")], nextpage=1),
            dict(list=[dict(shareId=2, ctime=2, shortlink="url2")], nextpage=0),
        ]
        rows = sharing.history(self.client, self.aid)
        self.assertEqual(sharing.share_text(rows), "url1?pwd=bbbb\nurl2")
        db.delete_account(self.aid)
        self.assertEqual(db.share_details(self.aid), {})
        self.assertEqual(db.share_details(other), {2: ("aaaa", None)})

    @patch("app.core.sharing.time.sleep")
    def test_copies_and_limits(self, _sleep):
        items = [dict(fs_id=i, server_filename=str(i)) for i in (1, 2)]
        self.assertEqual(len(sharing.make_groups(items, True, 3)), 6)
        groups = sharing.make_groups(items, False, 3)
        self.client._share_request.side_effect = [
            dict(shareid=i, shorturl=f"https://pan.baidu.com/s/1Aa{i}") for i in (1, 2, 2)
        ]
        rows, errors = sharing.run_batch(self.client, self.aid, groups, period=365, limit_one=True)
        self.assertEqual(len(rows), 2)
        self.assertIn("重复", errors[0])
        data = self.client._share_request.call_args.kwargs["data"]
        self.assertEqual((data["period"], data["view_cnt"]), (365, 1))
        self.assertEqual(db.share_details(self.aid)[1][1], 1)
        self.assertEqual(sharing.find_shares(rows, sharing.share_text(rows)), rows)
        self.assertEqual(sharing.find_shares(rows, "https://pan.baidu.com/s/1Aa2?pwd=abcd"), rows[1:])
        self.assertEqual(sharing.find_shares(rows, "https://pan.baidu.com/s/1aa2"), [])

    def test_auto_fill_replaces_pwd(self):
        row = dict(link="https://pan.baidu.com/s/1Ab?x=2&pwd=aaaa#here", pwd="1234")
        self.assertEqual(sharing.share_link(row), "https://pan.baidu.com/s/1Ab?x=2&pwd=1234#here")
