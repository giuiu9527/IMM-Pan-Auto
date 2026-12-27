use crate::{db, drive::*, rules};
use anyhow::{Context, Result, bail, ensure};
use imm_pan_native::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value as V, json};
use std::{collections::HashSet, thread::sleep, time::Duration};

fn strings(v: &V) -> Vec<String> {
    array(v)
        .iter()
        .filter_map(|x| x.as_str().map(String::from))
        .collect()
}
fn share_history(c: &Connection, d: &Drive, account: i64) -> Result<Vec<V>> {
    d.baidu()?;
    let mut out = vec![];
    let mut seen = HashSet::new();
    for page in 1..=100 {
        let res = d.get(
            "/share/record",
            json!({"page":page,"num":100,"order":"ctime","desc":1}),
        )?;
        let rows = res["list"].as_array().context("未返回分享列表")?;
        let previous = out.len();
        for row in rows {
            let sid = pick(row, &["shareId", "shareid"]);
            if sid.is_empty() || !seen.insert(sid.clone()) {
                continue;
            }
            let path = pick(row, &["typicalPath", "name"]);
            let label = path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default();
            let mut pwd = text(row, "passwd");
            if pwd.is_empty() || pwd == "0" {
                pwd = c
                    .query_row(
                        "SELECT code FROM share_codes WHERE account_id=? AND share_id=?",
                        params![account, sid],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or_default()
            }
            let count = array(&row["fsIds"]).len();
            let label = if label.is_empty() {
                sid.as_str()
            } else {
                label
            };
            let label = if count > 1 {
                format!("{label} 等 {count} 项")
            } else {
                label.into()
            };
            let mut expires = number(row, "lastExpireTime");
            if expires == 0 && number(row, "expiredTime") > 0 {
                expires = number(row, "ctime") + number(row, "expiredTime");
            }
            out.push(json!({"id":sid,"name":label,"pwd":pwd,"link":text(row,"shortlink"),"created":number(row,"ctime"),"expires":expires,"status":number(row,"status")}))
        }
        if res["nextpage"] == 0
            || rows.is_empty()
            || (res["nextpage"].is_null() && rows.len() < 100)
        {
            return Ok(out);
        }
        ensure!(previous < out.len(), "分享记录分页异常")
    }
    bail!("分享记录超出上限")
}
fn share(c: &Connection, d: &Drive, a: &V) -> Result<V> {
    d.baidu()?;
    let period = number(a, "period");
    let pwd = text(a, "pwd");
    ensure!(
        matches!(period, 0 | 1 | 7 | 30 | 365)
            && pwd.len() == 4
            && pwd.bytes().all(|b| b.is_ascii_alphanumeric()),
        "请输入 4 位字母或数字提取码"
    );
    let ids = array(&a["items"])
        .iter()
        .map(|f| id(f).parse::<u64>())
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(!ids.is_empty(), "请选择文件");
    let mut links = vec![];
    let limit = number(a, "limit_one");
    for group in ids.chunks(if a["separate"] == true { 1 } else { ids.len() }) {
        if !links.is_empty() {
            sleep(Duration::from_millis(650))
        }
        let r=d.post("/share/set",json!({}),json!({"fid_list":json!(group).to_string(),"schannel":4,"channel_list":"[]","period":period,"pwd":pwd,"view_cnt":limit,"eflag_disable":"true"}))?;
        let sid = text(&r, "shareid");
        let link = pick(&r, &["shorturl", "link"]);
        ensure!(
            !sid.is_empty() && !link.is_empty(),
            "未返回分享链接，请刷新分享记录"
        );
        c.execute(
            "INSERT OR REPLACE INTO share_codes VALUES(?,?,?,?)",
            params![number(a, "account_id"), sid, pwd, limit],
        )?;
        let url = format!(
            "{link}{}pwd={pwd}",
            if link.contains('?') { "&" } else { "?" }
        );
        ensure!(!links.contains(&url), "返回链接重复，已停止");
        links.push(url);
    }
    Ok(json!(links))
}
pub fn run(c: &Connection, d: &Drive, cmd: &str, a: &V) -> Result<V> {
    let account = number(a, "account_id");
    let folder_path = text(a, "folder");
    Ok(match cmd {
        "list_dir" => json!(d.list(a["path"].as_str().unwrap_or("/"))?),
        "list_groups" | "list_friends" => json!(d.contacts(cmd == "list_groups")?),
        "list_friend_files" if a["uk"].is_string() || a["uk"].is_number() => {
            // The original --api bridge groups friends' files by message. The
            // desktop list requests a flat result with the friend_uk parameter.
            let mut grouped: Vec<V> = vec![];
            for file in d.messages("", &text(a, "uk"))? {
                if grouped.last().is_none_or(|m| m["msg_id"] != file["msg_id"]) {
                    grouped.push(json!({"msg_id":file["msg_id"],"from_uk":file["from_uk"],"ctime":file["ctime"],"files":[]}));
                }
                grouped.last_mut().unwrap()["files"]
                    .as_array_mut()
                    .unwrap()
                    .push(file);
            }
            json!(grouped)
        }
        "list_group_files" | "list_friend_files" => {
            json!(d.messages(&text(a, "gid"), &text(a, "friend_uk"))?)
        }
        "list_msg_folder" => json!(d.msg_folder(&text(a, "gid"), a)?),
        "transfer_friend_files" | "transfer_group_files" => d.manual(a)?,
        "delete_files" => d.manage("delete", &strings(&a["paths"]), "")?,
        "copy_files" => d.manage("copy", &strings(&a["paths"]), &text(a, "target_dir"))?,
        "insert" => {
            let paths = strings(&a["paths"]);
            let dirs = strings(&a["targets"]);
            ensure!(
                !dirs.is_empty() && !paths.is_empty(),
                "请选择文件并填写目标目录"
            );
            let mut n = 0;
            for target in dirs {
                let present = d.list(&target)?;
                let fresh = paths
                    .iter()
                    .filter(|s| {
                        !present.iter().any(|f| {
                            text(f, "server_filename") == s.rsplit('/').next().unwrap_or_default()
                        })
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                if !fresh.is_empty() {
                    d.manage("copy", &fresh, &target)?;
                    n += fresh.len()
                }
            }
            json!(n)
        }
        "ad_scan" => {
            let mut opts = if a["settings"].is_object() {
                a["settings"].clone()
            } else {
                rules::settings(c)?
            };
            if a["keywords"].is_array() {
                opts["ad_keywords"] = json!(strings(&a["keywords"]).join("\n"));
                opts["ad_whitelist"] = json!(strings(&a["whitelist"]).join("\n"))
            }
            let root = if folder_path.is_empty() {
                "/"
            } else {
                &folder_path
            };
            let mut matches = d.scan(root, &rules::Ads::new(&opts)?, a["recursive"] != false)?;
            if a["keywords"].is_array() {
                for f in &mut matches {
                    f["name"] = f["server_filename"].clone();
                    f["isdir"] = json!(folder(f));
                }
            }
            json!(matches)
        }
        "rename_plan" | "rename_run" => {
            let list = if let Some(r) = a["rules"].as_array() {
                r.to_owned()
            } else {
                db::rules(c)?
            };
            let files = d.list(&folder_path)?;
            let mut names = files.iter().map(name).collect::<HashSet<_>>();
            let mut changes = vec![];
            for f in &files {
                if (folder(f) && a["include_dirs"] == false)
                    || (!folder(f) && a["include_files"] == false)
                {
                    continue;
                }
                let to = rules::apply(&name(f), &list)?;
                if to == name(f) {
                    continue;
                }
                ensure!(names.insert(to.clone()), "改名后重名：{to}，已停止");
                let mut v = f.clone();
                v["newname"] = json!(to);
                changes.push(v);
            }
            if cmd == "rename_plan" {
                json!(changes)
            } else {
                let mut count = 0;
                for f in &changes {
                    let to = text(f, "newname");
                    d.rename(f, &to)?;
                    count += 1;
                    db::log(c, 0, "ok", &format!("改名：{} → {to}", name(f)))?;
                    sleep(Duration::from_millis(600));
                }
                json!({"total":files.len(),"renamed":count,"error":""})
            }
        }
        "apply_preview" => {
            let mut count = 0;
            for f in array(&a["items"]) {
                crate::checkpoint()?;
                let to = text(f, "newname");
                ensure!(!to.is_empty() || a["allow_delete"] == true, "未确认删除");
                let path = text(f, "path");
                let parent = if d.q {
                    text(f, "display_path")
                } else {
                    path.clone()
                };
                let parent = parent.rsplit_once('/').context("目录信息失效")?.0;
                let dir = if parent.is_empty() { "/" } else { parent };
                let current = d.list(dir)?;
                let found = current
                    .iter()
                    .find(|x| id(x) == id(f) && name(x) == name(f))
                    .context("文件已变化，请重新预览")?;
                if to.is_empty() {
                    d.manage("delete", &[text(found, "path")], "")?;
                } else if to != name(f) {
                    ensure!(!current.iter().any(|x| name(x) == to), "重名：{to}");
                    d.rename(found, &to)?;
                }
                count += 1;
                db::log(c, 0, "ok", &format!("已处理：{}", name(f)))?;
                sleep(Duration::from_millis(600));
            }
            json!(count)
        }
        "share" => share(c, d, a)?,
        "history" => json!(share_history(c, d, account)?),
        "cancel_share" => {
            d.baidu()?;
            let ids = array(&a["items"])
                .iter()
                .map(|f| text(f, "id").parse::<u64>())
                .collect::<Result<Vec<_>, _>>()?;
            ensure!(!ids.is_empty(), "请选择要取消的分享");
            d.post(
                "/share/cancel",
                json!({}),
                json!({"shareid_list":json!(ids).to_string()}),
            )?;
            for sid in &ids {
                c.execute(
                    "DELETE FROM share_codes WHERE account_id=? AND share_id=?",
                    params![account, sid.to_string()],
                )?;
            }
            json!(ids.len())
        }
        _ => bail!("不支持的命令：{cmd}"),
    })
}
