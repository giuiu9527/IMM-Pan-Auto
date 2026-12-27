use crate::{
    db,
    drive::*,
    rules::{self, Ads},
};
use anyhow::{Context, Result, bail, ensure};
use imm_pan_native::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value as V, json};
use std::{thread::sleep, time::Duration};

fn file_list(r: &V) -> Vec<V> {
    for k in ["file_list", "filelist", "files", "list"] {
        if let Some(a) = r[k].as_array().or_else(|| r[k]["list"].as_array()) {
            return a.clone();
        }
    }
    vec![]
}
fn parse_messages(d: &V, default: &str) -> Vec<V> {
    let records = &d["records"];
    let msgs = records
        .as_array()
        .or_else(|| records["msg_list"].as_array())
        .or_else(|| records["list"].as_array());
    let mut out = vec![];
    for m in msgs.into_iter().flatten() {
        let mid = pick(m, &["msg_id", "id", "mid"]);
        if mid.is_empty() {
            continue;
        }
        let mut from = pick(m, &["from_uk", "uk", "sender_uk"]);
        if from.is_empty() {
            from = default.into()
        }
        let mut ts = pick(m, &["ctime", "msg_ctime", "time", "create_time"])
            .parse::<i64>()
            .unwrap_or_default();
        if ts > 1_000_000_000_000 {
            ts /= 1000
        }
        let mut files = file_list(m);
        if files.is_empty()
            && let Ok(v) = serde_json::from_str(&pick(m, &["content", "msg", "message"]))
        {
            files = file_list(&v)
        }
        for raw in files {
            if let Ok(mut f) = item(&raw) {
                f["from_uk"] = json!(from);
                f["msg_id"] = json!(mid);
                f["ctime"] = json!(ts);
                out.push(f)
            }
        }
    }
    out
}
impl Drive {
    pub fn contacts(&self, groups: bool) -> Result<Vec<V>> {
        self.baidu()?;
        let mut out = vec![];
        for start in (0..10000).step_by(50) {
            let (op, mut p) = if groups {
                ("/mbox/group/list", json!({}))
            } else {
                ("/mbox/relation/getfollowlist", json!({"type":2}))
            };
            p["start"] = json!(start);
            p["limit"] = json!(50);
            let d = self.get(op, p)?;
            let list = d["records"]
                .as_array()
                .or_else(|| d["list"].as_array())
                .context("好友或群列表格式异常")?;
            for v in list {
                let id = if groups {
                    pick(v, &["gid", "group_id"])
                } else {
                    pick(v, &["uk", "friend_uk", "mbox_uk"])
                };
                if id.is_empty() {
                    continue;
                }
                let mut name = pick(v, &["gname", "uname", "nick_name", "name"]);
                if name.is_empty() {
                    name = id.clone()
                }
                out.push(if groups {
                    json!({"gid":id,"name":name,"count":number(v,"member_count")})
                } else {
                    json!({"uk":id,"name":name,"avatar":pick(v,&["avatar_url","avatar"])})
                });
            }
            if list.len() < 50 {
                return Ok(out);
            }
        }
        bail!("好友或群列表超出分页上限")
    }
    pub fn messages(&self, gid: &str, uk: &str) -> Result<Vec<V>> {
        self.baidu()?;
        ensure!(!gid.is_empty() || !uk.is_empty(), "请选择好友或群");
        let d = if gid.is_empty() {
            self.get(
                "/mbox/msg/getrecord",
                json!({"to_uk":uk,"page":1,"num":50,"desc":1}),
            )?
        } else {
            self.get(
                "/mbox/group/listshare",
                json!({"gid":gid,"limit":50,"type":2,"desc":1}),
            )?
        };
        Ok(parse_messages(&d, uk))
    }
    pub fn msg_folder(&self, gid: &str, r: &V) -> Result<Vec<V>> {
        self.baidu()?;
        let mut out = vec![];
        for page in 1..=200 {
            let mut p = json!({"from_uk":r["from_uk"],"msg_id":r["msg_id"],"fs_id":r["fs_id"],"type":2,"num":100,"limit":100,"page":page,"desc":1});
            if !gid.is_empty() {
                p["gid"] = json!(gid)
            }
            let d = self.get("/mbox/msg/shareinfo", p)?;
            for raw in d["records"].as_array().context("共享文件夹响应异常")? {
                let mut f = item(raw)?;
                f["msg_id"] = r["msg_id"].clone();
                f["from_uk"] = r["from_uk"].clone();
                out.push(f)
            }
            if number(&d, "has_more") == 0 {
                return Ok(out);
            }
        }
        bail!("共享文件夹超出分页上限")
    }
    fn receive(&self, gid: &str, r: &V, stage: &str) -> Result<bool> {
        let fid = id(r).parse::<u64>()?;
        let mut p = json!({"from_uk":r["from_uk"],"msg_id":r["msg_id"],"type":2,"async":1});
        if !gid.is_empty() {
            p["gid"] = json!(gid)
        }
        let d = self.raw(
            "/mbox/msg/transfer",
            p,
            Some(json!({"fsidlist":format!("[{fid}]"),"path":stage,"ondup":"newcopy"})),
            "https://pan.baidu.com/disk/main",
        )?;
        if number(&d, "errno") == 12
            && number(&d, "total") == 0
            && number(&d, "target_file_nums") == 0
        {
            return Ok(false);
        }
        ensure!(
            d["errno"] == 0,
            "消息转存失败（{}）{}",
            d["errno"],
            text(&d, "show_msg")
        );
        for _ in 0..12 {
            if !self.list(stage)?.is_empty() {
                return Ok(true);
            }
            sleep(Duration::from_millis(750))
        }
        bail!("转存后中转目录仍为空，下次将重新核对")
    }
    pub fn manual(&self, a: &V) -> Result<V> {
        self.baidu()?;
        let target = text(a, "target_dir");
        let gid = text(a, "gid");
        let ids = array(&a["fs_ids"]);
        ensure!(!ids.is_empty(), "请选择要转存的文件");
        self.ensure(&target)?;
        let path = join(
            &target,
            &format!("_pan_auto_manual_{}", chrono::Utc::now().timestamp_micros()),
        );
        let fid = self.create_exclusive(&path)?;
        let result = (|| -> Result<usize> {
            let mut r = a.clone();
            r["fs_id"] = ids[0].clone();
            if !self.receive(&gid, &r, &path)? {
                return Ok(0);
            }
            if let Some(items) = a["items"].as_array() {
                let mut count = 0;
                for f in items {
                    let filename = name(f);
                    valid_name(&filename)?;
                    let rel = text(f, "path");
                    let parts = rel.split('/').filter(|s| !s.is_empty()).collect::<Vec<_>>();
                    let mut parent = path.clone();
                    for i in 0..parts.len().saturating_sub(1) {
                        let candidate = join(&path, &parts[i..parts.len() - 1].join("/"));
                        if self.exists(&candidate)? {
                            parent = candidate;
                            break;
                        }
                    }
                    let source = join(&parent, &filename);
                    let files = self.list(&parent)?;
                    ensure!(
                        files
                            .iter()
                            .any(|v| name(v) == filename && folder(v) == folder(f)),
                        "未找到所选文件：{filename}"
                    );
                    if folder(f) {
                        count += self.merge(&source, &join(&target, &filename), &[])?
                    } else if !self.list(&target)?.iter().any(|i| name(i) == filename) {
                        self.manage("move", &[source], &target)?;
                        count += 1;
                    }
                }
                Ok(count)
            } else {
                self.merge(&path, &target, &[])
            }
        })();
        self.remove_owned(&path, &fid)?;
        Ok(json!({"errno":0,"moved":result?}))
    }
    pub fn scan(&self, root: &str, ads: &Ads, recursive: bool) -> Result<Vec<V>> {
        let mut pending = vec![root.to_owned()];
        let mut count = 0;
        let mut result = vec![];
        while let Some(p) = pending.pop() {
            count += 1;
            ensure!(
                count <= 1000 && result.len() < 20000,
                "广告扫描达到上限，请缩小范围"
            );
            for mut f in self.list(&p)? {
                if let Some(to) = ads.target(&name(&f), folder(&f)) {
                    ensure!(result.len() < 20000, "扫描结果超过 20000 项，请缩小范围");
                    f["newname"] = json!(to);
                    f["dir"] = json!(p);
                    result.push(f)
                } else if recursive && folder(&f) {
                    ensure!(pending.len() + count < 1000, "目录超过 1000 个，请缩小范围");
                    pending.push(text(&f, "path"))
                }
            }
        }
        Ok(result)
    }
    fn purge_stage(&self, stage: &str, ads: &Ads) -> Result<()> {
        self.baidu()?;
        let paths = self
            .scan(stage, ads, true)?
            .iter()
            .map(|f| text(f, "path"))
            .collect::<Vec<_>>();
        ensure!(
            paths.iter().all(|p| p.starts_with(&format!("{stage}/"))),
            "中转目录路径异常"
        );
        for batch in paths.chunks(50) {
            self.manage("delete", batch, "")?;
        }
        Ok(())
    }
    fn merge(&self, source: &str, dest: &str, rules: &[V]) -> Result<usize> {
        let mut stack = vec![(source.to_string(), dest.to_string())];
        let mut moved = 0;
        while let Some((src, dst)) = stack.pop() {
            self.ensure(&dst)?;
            let mut existing = self
                .list(&dst)?
                .iter()
                .map(|f| (name(f), folder(f)))
                .collect::<std::collections::HashMap<_, _>>();
            let mut paths = vec![];
            for f in self.list(&src)? {
                let path = join(&src, &name(&f));
                let new = rules::apply(&name(&f), rules)?;
                ensure!(text(&f, "path") == path, "中转文件路径不匹配");
                if let Some(isdir) = existing.get(&new) {
                    ensure!(*isdir == folder(&f), "文件与目录重名：{new}");
                    if *isdir {
                        stack.push((path, join(&dst, &new)))
                    }
                    continue;
                }
                paths.push((path, new.clone()));
                existing.insert(new, folder(&f));
            }
            for batch in paths.chunks(50) {
                self.move_as(batch, &dst)?;
                moved += batch.len()
            }
        }
        Ok(moved)
    }
    fn extract(&self, stage: &str, target: &str, relative: &str, rules: &[V]) -> Result<usize> {
        let parts = relative
            .split('/')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>();
        for p in &parts {
            valid_name(p)?;
        }
        ensure!(
            relative.is_empty() || !parts.is_empty(),
            "所选目录指向分享根，未执行整包转存"
        );
        for i in 0..parts.len() {
            let src = join(stage, &parts[i..].join("/"));
            if self.exists(&src)? {
                return self.merge(&src, &join(target, parts.last().unwrap()), rules);
            }
        }
        // A selected leaf must never accidentally publish the entire message.
        ensure!(
            parts.is_empty(),
            "无法定位所选文件夹，已阻止整包写入：{relative}"
        );
        self.merge(stage, target, rules)
    }
    fn stage_exists(&self, path: &str, fid: &str) -> Result<bool> {
        let (parent, base) = path.rsplit_once('/').context("中转目录无效")?;
        ensure!(
            base.starts_with("_pan_auto_") && !fid.is_empty(),
            "中转目录标识无效"
        );
        let entries = self.list(if parent.is_empty() { "/" } else { parent })?;
        if let Some(f) = entries.iter().find(|f| name(f) == base) {
            ensure!(
                folder(f) && id(f) == fid,
                "中转目录已更换，未执行清理：{path}"
            );
            return Ok(true);
        }
        Ok(false)
    }
    fn remove_owned(&self, path: &str, fid: &str) -> Result<()> {
        if self.stage_exists(path, fid)? {
            self.manage("delete", &[path.to_owned()], "")?;
        }
        Ok(())
    }
    /// A successful receive is durable before moving anything. Resume that exact
    /// batch after a crash; never fetch another copy or mark later additions seen.
    fn finish_stage(
        &self,
        c: &Connection,
        task: i64,
        target: &str,
        ads: Option<&Ads>,
        rules: &[V],
    ) -> Result<usize> {
        let prev = c
            .query_row(
                "SELECT path,fs_id FROM stages WHERE task_id=?",
                [task],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((path, fid)) = prev else {
            return Ok(0);
        };
        ensure!(
            path.rsplit_once('/')
                .is_some_and(|(parent, base)| parent == target.trim_end_matches('/')
                    && base.starts_with(&format!("_pan_auto_tmp_{task}_"))),
            "中转目录位置不符，请核对：{path}"
        );
        let batch = c
            .query_row(
                "SELECT relative,items,merged FROM stage_batches WHERE task_id=?",
                [task],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional()?;
        let mut moved = 0;
        if let Some((relative, items, false)) = batch
            && self.stage_exists(&path, &fid)?
        {
            if let Some(filter) = ads {
                self.purge_stage(&path, filter)?;
            }
            moved = self.extract(&path, target, &relative, rules)?;
            let tx = c.unchecked_transaction()?;
            for (key, name) in serde_json::from_str::<Vec<(String, String)>>(&items)? {
                db::mark(&tx, task, &key, &name)?;
            }
            tx.execute("UPDATE stage_batches SET merged=1 WHERE task_id=?", [task])?;
            tx.commit()?;
        }
        self.remove_owned(&path, &fid)?;
        let tx = c.unchecked_transaction()?;
        tx.execute("DELETE FROM stage_batches WHERE task_id=?", [task])?;
        tx.execute("DELETE FROM stages WHERE task_id=?", [task])?;
        tx.commit()?;
        Ok(moved)
    }
    pub fn sync_messages(
        &self,
        c: &Connection,
        t: &V,
        ads: Option<&Ads>,
        rules: &[V],
    ) -> Result<usize> {
        let tid = number(t, "id");
        let entity = text(t, "entity_id");
        let kind = text(t, "kind");
        let gid = if kind == "group" { entity.as_str() } else { "" };
        let target = text(t, "target_dir");
        self.baidu()?;
        valid_dir(&target, false)?;
        let mut saved = self.finish_stage(c, tid, &target, ads, rules)?;
        let link = text(t, "link");
        let mut relative = String::new();
        let files = if !link.is_empty() {
            let leaf: V = serde_json::from_str(&link)?;
            let mut all = self.msg_folder(gid, &leaf)?;
            ensure!(all.len() <= 8000, "共享目录过大，请选择更小的子目录");
            relative = all
                .iter()
                .find_map(|f| text(f, "path").rsplit_once('/').map(|(s, _)| s.to_owned()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| pick(&leaf, &["path", "server_filename"]));
            ensure!(
                !relative.is_empty() || all.is_empty(),
                "无法确定所选文件夹路径"
            );
            let mut i = 0;
            let mut calls = 1;
            while i < all.len() {
                if folder(&all[i]) && ads.is_none_or(|a| a.target(&name(&all[i]), true).is_none()) {
                    calls += 1;
                    ensure!(
                        calls <= 800 && all.len() <= 8000,
                        "共享目录过大，请选择更小的子目录"
                    );
                    all.extend(self.msg_folder(gid, &all[i])?);
                    ensure!(all.len() <= 8000, "共享目录过大，请选择更小的子目录");
                }
                i += 1
            }
            all
        } else {
            self.messages(gid, &entity)?
        };
        let mut batches = std::collections::BTreeMap::new();
        for f in files {
            let key = format!("{kind}_{entity}_{}", id(&f));
            if db::seen(c, tid, &key)? {
                continue;
            }
            if ads.is_some_and(|a| a.target(&name(&f), folder(&f)).is_some()) {
                let skip = format!("ad_{key}");
                if !db::seen(c, tid, &skip)? {
                    db::mark(c, tid, &skip, &name(&f))?;
                    db::log(c, tid, "skip", &format!("命中广告词，已跳过：{}", name(&f)))?;
                }
                continue;
            }
            batches
                .entry((text(&f, "from_uk"), text(&f, "msg_id")))
                .or_insert_with(Vec::new)
                .push((key, f))
        }
        for (idx, (_, batch)) in batches.into_iter().enumerate() {
            crate::checkpoint()?;
            if idx > 0 {
                sleep(Duration::from_secs(3));
            }
            self.ensure(&target)?;
            let stage = join(
                &target,
                &format!(
                    "_pan_auto_tmp_{tid}_{}",
                    chrono::Utc::now().timestamp_micros()
                ),
            );
            let fid = self.create_exclusive(&stage)?;
            c.execute("INSERT INTO stages VALUES(?,?,?)", params![tid, stage, fid])?;
            let sent = self.receive(gid, &batch[0].1, &stage)?;
            if sent {
                let items = batch
                    .iter()
                    .map(|(key, f)| (key, name(f)))
                    .collect::<Vec<_>>();
                c.execute(
                    "INSERT INTO stage_batches(task_id,relative,items) VALUES(?,?,?)",
                    params![tid, relative, serde_json::to_string(&items)?],
                )?;
            } else {
                let tx = c.unchecked_transaction()?;
                db::log(&tx, tid, "skip", "网盘提示已存在（12），已跳过该消息")?;
                for (key, f) in batch {
                    db::mark(&tx, tid, &key, &name(&f))?;
                }
                tx.commit()?;
            }
            saved += self.finish_stage(c, tid, &target, ads, rules)?;
        }
        Ok(saved)
    }
    // The self-test owns only this freshly created directory. Original files are read or copied only.
    pub fn selftest(&self) -> Result<()> {
        let mut queue = std::collections::VecDeque::from(["/".to_owned()]);
        let mut file = None;
        for _ in 0..24 {
            let Some(p) = queue.pop_front() else { break };
            let files = self.list(&p)?;
            file = files
                .iter()
                .filter(|f| !folder(f) && number(f, "size") < 20_000_000)
                .min_by_key(|f| number(f, "size"))
                .cloned();
            if file.is_some() {
                break;
            }
            queue.extend(
                files
                    .iter()
                    .filter(|f| folder(f))
                    .take(10)
                    .map(|f| text(f, "path")),
            );
        }
        let test = format!(
            "/_pan_auto_selftest_{}",
            chrono::Utc::now().timestamp_micros()
        );
        let fid = self.create_exclusive(&test)?;
        let result = (|| -> Result<()> {
            let f = if let Some(f) = file {
                f
            } else {
                let empty = join(&test, "sample");
                self.ensure(&empty)?;
                json!({"path":empty,"server_filename":"sample"})
            };
            let stage = join(&test, "stage");
            let leaf = join(&stage, "leaf");
            let dest = join(&test, "out");
            self.ensure(&stage)?;
            self.ensure(&leaf)?;
            self.ensure(&leaf)?;
            self.ensure(&join(&leaf, "__ad_test__"))?;
            self.manage("copy", &[text(&f, "path")], &leaf)?;
            self.purge_stage(&stage, &Ads::new(&json!({"ad_keywords":"__ad_test__"}))?)?;
            self.ensure(&dest)?;
            self.extract(&stage, &dest, "/private/leaf", &[])?;
            self.manage("copy", &[text(&f, "path")], &leaf)?;
            self.extract(&stage, &dest, "/private/leaf", &[])?;
            let final_items = self.list(&join(&dest, "leaf"))?;
            ensure!(
                final_items.len() == 1 && name(&final_items[0]) == name(&f),
                "合并去重校验失败"
            );
            self.manage("delete", std::slice::from_ref(&stage), "")?;
            ensure!(!self.exists(&stage)?, "中转目录未清理");
            Ok(())
        })();
        self.remove_owned(&test, &fid)
            .with_context(|| format!("请检查测试目录 {test}"))?;
        ensure!(!self.exists(&test)?, "测试目录未清理：{test}");
        result
    }
}
