"""百度网盘分享：按项串行提交，每次成功后立即保存提取码。"""
import re
import secrets
import time
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

from app import db


def share_link(row):
    if not row["pwd"] or not row["link"]:
        return row["link"]
    parts = urlsplit(row["link"])
    params = dict(parse_qsl(parts.query, keep_blank_values=True))
    params["pwd"] = row["pwd"]
    return urlunsplit(parts._replace(query=urlencode(params)))


def share_text(rows):
    return "\n".join(share_link(row) for row in rows if row["link"])


def find_shares(rows, query):
    """支持粘贴多条链接。短链标识区分大小写，忽略提取码和附加参数。"""
    query = query.strip()
    if not query:
        return rows
    keys = set(re.findall(r"pan\.baidu\.com/s/([\w-]+)", query, re.ASCII))
    keys.update("1" + x for x in re.findall(r"pan\.baidu\.com/share/init\?surl=([\w-]+)", query, re.ASCII))
    if keys:
        return [r for r in rows if urlsplit(r["link"]).path.rsplit("/", 1)[-1] in keys]
    return [r for r in rows if query.casefold() in r["name"].casefold()
            or query == str(r["id"]) or query in r["link"]]


def make_groups(items, separate, copies):
    return [group for group in ([[item] for item in items] if separate else [items])
            for _ in range(copies)]


def history(client, account_id):
    rows = client.list_shares()
    details = db.share_details(account_id)
    for row in rows:
        code, limit = details.get(row["id"], ("", None))
        row["pwd"] = row["pwd"] or code
        row["view_limit"] = limit
    return rows


def run_batch(client, account_id, groups, *, period=None, pwd="", limit_one=False,
              progress=None, stopped=None):
    """period=None 表示取消分享；返回已确认成功的记录和逐项错误。"""
    done, errors = [], []
    seen_ids, seen_links = set(), set()
    for i, group in enumerate(groups):
        if stopped and stopped():
            break
        if progress:
            progress(f"正在{'取消' if period is None else '创建'}分享 {i + 1} / {len(groups)}")
        try:
            if period is None:
                row = group[0]
                client.cancel_share(row["id"])
                code = ""
            else:
                code = pwd or "".join(secrets.choice("abcdefghijkmnpqrstuvwxyz23456789") for _ in range(4))
                row = client.create_share(group, period, code, limit_one=limit_one)
                if row["id"] in seen_ids or row["link"] in seen_links:
                    errors.append("百度返回了重复链接，已停止创建，请刷新记录核对。")
                    break
                seen_ids.add(row["id"])
                seen_links.add(row["link"])
            done.append(row)
        except Exception as exc:
            name = group[0].get("server_filename") or group[0].get("name")
            errors.append(f"{name}：{exc}")
            if any(key in str(exc) for key in ("登录", "刷新分享记录", "31034", "频繁")):
                break
        else:
            try:
                db.set_share_code(account_id, row["id"], code, row.get("view_limit"))
            except Exception:
                errors.append(f"{row['name']}：本地提取码更新失败")
        if i + 1 < len(groups):
            time.sleep(0.6)
    return done, errors
