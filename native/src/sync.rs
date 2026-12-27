use crate::{
    db,
    drive::*,
    rules::{self, Ads},
};
use anyhow::{Context, Result, bail, ensure};
use imm_pan_native::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value as V;
use std::{
    collections::{HashMap, HashSet},
    thread::sleep,
    time::Duration,
};

fn unique(s: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(s) {
        return s.into();
    }
    let (stem, ext) = s
        .rfind('.')
        .filter(|i| *i > 0)
        .map_or((s, ""), |i| s.split_at(i));
    (2..)
        .map(|i| format!("{stem} ({i}){ext}"))
        .find(|n| !taken.contains(n))
        .unwrap()
}
struct Sync<'a> {
    c: &'a Connection,
    drive: &'a Drive,
    tid: i64,
    meta: V,
    ads: Option<Ads>,
    rules: Vec<V>,
    saved: usize,
    failed: usize,
    dirs: usize,
    batches: usize,
}
impl Sync<'_> {
    fn progress(&self, s: &str) -> Result<()> {
        self.c.execute(
            "UPDATE runs SET phase=? WHERE task_id=?",
            params![s, self.tid],
        )?;
        Ok(())
    }
    fn mark(&self, key: &str, original: &str) -> Result<()> {
        db::mark(self.c, self.tid, key, original)?;
        self.c.execute(
            "DELETE FROM pending_rename WHERE task_id=? AND fs_key=?",
            params![self.tid, key],
        )?;
        Ok(())
    }
    fn save_page(&mut self, dest: &str, mut todo: Vec<(V, String, String)>) -> Result<()> {
        if todo.is_empty() {
            return Ok(());
        }
        let target = self.drive.ensure(dest)?;
        let mut existing = self
            .drive
            .list(dest)?
            .into_iter()
            .map(|f| (name(&f), f))
            .collect::<HashMap<_, _>>();
        let mut taken = existing.keys().cloned().collect::<HashSet<_>>();
        // A renamed item must leave every other incoming source name available
        // while the server is still writing the originals.
        taken.extend(todo.iter().map(|(f, _, _)| name(f)));
        todo.sort_by_key(|(f, _, to)| name(f) != *to);
        let mut fresh = vec![];
        let mut origins = HashSet::new();
        for (f, key, desired) in todo {
            let orig = name(&f);
            ensure!(
                origins.insert(orig.clone()),
                "同一批次存在重名文件，请检查：{dest}/{orig}"
            );
            let pending = self
                .c
                .query_row(
                    "SELECT source_id,desired FROM pending_rename WHERE task_id=? AND fs_key=?",
                    params![self.tid, key],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            if let Some((sid, to)) = pending {
                if let Some(found) = existing.get(&orig).filter(|i| id(i) == sid) {
                    ensure!(
                        !existing.contains_key(&to),
                        "待改名文件的目标被占用：{dest}/{to}"
                    );
                    self.drive.rename(found, &to)?;
                    if let Some(f) = existing.remove(&orig) {
                        existing.insert(to.clone(), f);
                    }
                    taken.insert(to);
                    self.mark(&key, &orig)?;
                    continue;
                }
                if existing.get(&to).is_some_and(|i| id(i) == sid) {
                    self.mark(&key, &orig)?;
                    continue;
                }
                bail!("待改名文件已移动，请核对：{dest}/{orig}")
            }
            if let Some(found) = existing.get(&orig).or_else(|| existing.get(&desired)) {
                ensure!(folder(found) == folder(&f), "文件和目录重名：{dest}/{orig}");
                self.mark(&key, &orig)?;
                continue;
            }
            let to = if desired == orig {
                desired
            } else {
                unique(&desired, &taken)
            };
            taken.insert(to.clone());
            taken.insert(orig);
            fresh.push((f, key, to))
        }
        for batch in fresh.chunks(100) {
            crate::checkpoint()?;
            if self.batches > 0 {
                sleep(Duration::from_secs(3))
            }
            self.batches += 1;
            self.progress(&format!("已转存 {} 项", self.saved))?;
            let items = batch.iter().map(|(f, _, _)| f.clone()).collect::<Vec<_>>();
            // Never retry a POST based solely on its response. Verify remote names even on timeout.
            let result = self.drive.save(&self.meta, &items, &target);
            let mut landed = HashMap::new();
            for attempt in 0..3 {
                if attempt > 0 {
                    sleep(Duration::from_millis(900))
                }
                landed = self
                    .drive
                    .list(dest)?
                    .into_iter()
                    .map(|f| (name(&f), f))
                    .collect();
                if items.iter().all(|f| landed.contains_key(&name(f))) {
                    break;
                }
            }
            let mut missing = vec![];
            let mut changes = vec![];
            // Persist every pending rename in a single commit before the first
            // remote rename. One failed rename must not orphan the rest of the batch.
            let tx = self.c.unchecked_transaction()?;
            for (f, key, to) in batch {
                let orig = name(f);
                let Some(found) = landed.get(&orig).filter(|v| folder(v) == folder(f)) else {
                    missing.push(orig);
                    continue;
                };
                if *to != orig {
                    tx.execute(
                        "INSERT OR REPLACE INTO pending_rename VALUES(?,?,?,?)",
                        params![self.tid, key, id(found), to],
                    )?;
                    changes.push((found, key, to, orig));
                } else {
                    db::mark(&tx, self.tid, key, &orig)?;
                    self.saved += 1;
                }
            }
            tx.commit()?;
            for (found, key, to, orig) in changes {
                self.drive
                    .rename(found, to)
                    .with_context(|| format!("改名失败：{dest}/{orig}"))?;
                self.mark(key, &orig)?;
                self.saved += 1;
            }
            if !missing.is_empty() {
                self.failed += missing.len();
                let why = result
                    .err()
                    .map_or("未在目标中找到文件".to_string(), |e| e.to_string());
                db::log(
                    self.c,
                    self.tid,
                    "error",
                    &format!(
                        "{dest}：失败 {} 个文件，{}。{why}",
                        missing.len(),
                        missing
                            .iter()
                            .take(5)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("、")
                    ),
                )?;
            }
        }
        Ok(())
    }
    fn share(&mut self, target: &str) -> Result<usize> {
        let mut stack = vec![(String::new(), target.to_string(), false)];
        let mut baseline_markers = vec![];
        while let Some((path, dest, baseline)) = stack.pop() {
            self.dirs += 1;
            ensure!(self.dirs <= 401, "本次已处理 400 个子目录，请缩小分享范围");
            self.progress(&format!("扫描第 {} 个目录", self.dirs))?;
            for page in 1..=50 {
                crate::checkpoint()?;
                if self.dirs > 1 || page > 1 {
                    sleep(Duration::from_millis(200))
                }
                let (files, more) = self.drive.share_page(&self.meta, &path, page)?;
                let mut todo = vec![];
                let tx = self.c.unchecked_transaction()?;
                for f in files {
                    let key = format!("{}_{}", text(&self.meta, "shareid"), id(&f));
                    let orig = name(&f);
                    let ad = self.ads.as_ref().and_then(|a| a.target(&orig, folder(&f)));
                    if ad.as_deref() == Some("") {
                        let k = format!("ad_{key}");
                        if !db::seen(&tx, self.tid, &k)? {
                            db::mark(&tx, self.tid, &k, &orig)?;
                            db::log(
                                &tx,
                                self.tid,
                                "skip",
                                &format!("命中广告词，已跳过：{orig}"),
                            )?;
                        }
                        continue;
                    }
                    let done = db::seen(&tx, self.tid, &key)?;
                    let to = ad.unwrap_or_else(|| orig.clone());
                    valid_name(&to)?;
                    if folder(&f) && !self.drive.q {
                        let marker = format!("deep_{key}");
                        let old = done && !db::seen(&tx, self.tid, &marker)?;
                        if old {
                            baseline_markers.push((marker, orig.clone()))
                        }
                        let sub = text(&f, "path");
                        ensure!(!sub.is_empty() && sub != path, "分享子目录路径无效");
                        ensure!(
                            stack.len() + self.dirs <= 400,
                            "分享目录超过 400 个子目录，请缩小范围"
                        );
                        stack.push((sub, join(&dest, &to), baseline || old));
                    } else if !done {
                        if baseline {
                            db::mark(&tx, self.tid, &key, &orig)?
                        } else {
                            todo.push((f, key, rules::apply(&to, &self.rules)?))
                        }
                    }
                }
                tx.commit()?;
                self.save_page(&dest, todo)
                    .with_context(|| format!("处理目录 {dest} 时失败"))?;
                if !more {
                    break;
                }
                ensure!(page < 50, "单个分享目录超过分页上限");
            }
        }
        for (k, n) in baseline_markers {
            db::mark(self.c, self.tid, &k, &n)?
        }
        ensure!(
            self.failed == 0,
            "已转存 {} 项，失败 {} 个文件，详见对应目录记录",
            self.saved,
            self.failed
        );
        Ok(self.saved)
    }
}
pub fn run(c: &Connection, t: &V, d: &Drive) -> Result<usize> {
    let tid = number(t, "id");
    let ads = if number(t, "ad_skip") != 0 {
        Some(Ads::new(&rules::settings(c)?)?)
    } else {
        None
    };
    let rules = if number(t, "rename_on") != 0 {
        db::rules(c)?
    } else {
        vec![]
    };
    let target = text(t, "target_dir");
    valid_dir(&target, d.q)?;
    match text(t, "kind").as_str() {
        "share" => {
            let meta = d.open_share(&text(t, "link"), &text(t, "pwd"))?;
            Sync {
                c,
                drive: d,
                tid,
                meta,
                ads,
                rules,
                saved: 0,
                failed: 0,
                dirs: 0,
                batches: 0,
            }
            .share(&target)
        }
        "group" | "friend" => d.sync_messages(c, t, ads.as_ref(), &rules),
        _ => bail!("未知任务类型"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    // Local HTTP responses in order; the server has no access to user credentials.
    fn stub(script: Vec<(&'static str, V)>) -> (Drive, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let d = Drive::mock(format!("http://{}", listener.local_addr().unwrap()));
        let thread = std::thread::spawn(move || {
            for (op, body) in script {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.contains(op), "{line} expected {op}");
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let data = body.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{data}",
                    data.len()
                )
                .unwrap();
            }
        });
        (d, thread)
    }
    fn file(fid: usize, name: &str) -> V {
        json!({"fs_id":fid,"server_filename":name,"isdir":0,"path":format!("/{name}")})
    }
    fn engine<'a>(c: &'a Connection, d: &'a Drive) -> Sync<'a> {
        Sync {
            c,
            drive: d,
            tid: 5,
            meta: json!({"shareid":12,"uk":34,"ref":"https://pan.baidu.com/"}),
            ads: None,
            rules: vec![],
            saved: 0,
            failed: 0,
            dirs: 0,
            batches: 0,
        }
    }
    #[test]
    fn nested_baseline_is_consumed_once() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        db::init(&mut c, None)?;
        db::mark(&c, 5, "12_1", "dir")?;
        let parent =
            json!({"errno":0,"list":[{"fs_id":1,"server_filename":"dir","path":"/dir","isdir":1}]});
        let child = json!({"errno":0,"list":[file(2,"old")]});
        let new = json!({"errno":0,"list":[file(2,"old"),file(3,"new")]});
        let (d, server) = stub(vec![
            ("/share/list", parent.clone()),
            ("/share/list", child),
            ("/share/list", parent),
            ("/share/list", new),
            ("/api/list", json!({"errno":0,"list":[]})),
            ("/api/list", json!({"errno":0,"list":[]})),
            ("POST /share/transfer", json!({"errno":0})),
            ("/api/list", json!({"errno":0,"list":[file(42,"new")]})),
        ]);
        assert_eq!(engine(&c, &d).share("/")?, 0);
        assert!(db::seen(&c, 5, "deep_12_1")? && db::seen(&c, 5, "12_2")?);
        assert_eq!(engine(&c, &d).share("/")?, 1);
        assert!(db::seen(&c, 5, "12_3")?);
        server.join().unwrap();
        Ok(())
    }
    #[test]
    fn failed_write_reconciles_only_landed_files() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        db::init(&mut c, None)?;
        let listed = json!({"errno":0,"list":[file(9,"done"),file(10,"arrived")]});
        let (d, server) = stub(vec![
            (
                "/share/list",
                json!({"errno":0,"list":[file(1,"done"),file(2,"arrived"),file(3,"lost"),file(4,"广告")]}),
            ),
            ("/api/list", json!({"errno":0,"list":[file(9,"done")]})),
            ("POST /share/transfer", json!({"errno":12})),
            ("/api/list", listed.clone()),
            ("/api/list", listed.clone()),
            ("/api/list", listed),
        ]);
        let mut sync = engine(&c, &d);
        sync.ads = Some(Ads::new(&json!({"ad_keywords":"广告"}))?);
        assert!(sync.share("/").is_err());
        assert_eq!((sync.saved, sync.failed), (1, 1));
        assert!(
            db::seen(&c, 5, "12_1")?
                && db::seen(&c, 5, "12_2")?
                && !db::seen(&c, 5, "12_3")?
                && db::seen(&c, 5, "ad_12_4")?
        );
        server.join().unwrap();
        Ok(())
    }
    #[test]
    fn listing_errors_do_not_create_directories() {
        let (d, s) = stub(vec![
            ("/api/list", json!({"errno":31034})),
            ("/api/list", json!({"errno":0})),
        ]);
        assert!(d.ensure("/data").is_err());
        assert!(d.list("/data").is_err());
        s.join().unwrap()
    }
    #[test]
    fn group_folder_keeps_original_message() -> Result<()> {
        let (d, s) = stub(vec![
            (
                "GET /mbox/msg/shareinfo",
                json!({"errno":0,"records":[file(41,"nested")],"has_more":false}),
            ),
            (
                "GET /mbox/group/listshare",
                json!({"errno":0,"records":{"msg_list":[{"uk":34,"msg_id":"456","msg_ctime":1800000000000i64,"file_list":[file(123,"a")]}]}}),
            ),
        ]);
        let r = d.msg_folder("1", &json!({"fs_id":123,"from_uk":"34","msg_id":"456"}))?;
        assert_eq!(r[0]["msg_id"], "456");
        assert_eq!(r[0]["from_uk"], "34");
        let files = d.messages("1", "")?;
        assert_eq!(files[0]["ctime"], 1800000000);
        s.join().unwrap();
        Ok(())
    }
    #[test]
    fn share_reads_next_page_and_counts_only_content() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        db::init(&mut c, None)?;
        let mut items = vec![];
        for n in 1..=1000 {
            items.push(file(n, &format!("{n}.zip")));
            db::mark(&c, 5, &format!("12_{n}"), "old")?;
        }
        let (d, server) = stub(vec![
            ("page=1", json!({"errno":0,"list":items})),
            ("page=2", json!({"errno":0,"list":[file(1001,"new.zip")]})),
            ("/api/list", json!({"errno":0,"list":[]})),
            ("POST /share/transfer", json!({"errno":0})),
            ("/api/list", json!({"errno":0,"list":[file(45,"new.zip")]})),
        ]);
        assert_eq!(engine(&c, &d).share("/")?, 1);
        server.join().unwrap();
        db::mark(&c, 5, "deep_12_13", "dir")?;
        db::mark(&c, 5, "ad_12_14", "ad")?;
        db::mark(&c, 5, "12_1001", "duplicate")?;
        assert_eq!(db::status(&c)?["stats"]["saved"], 1001);
        db::reset(&c, 5)?;
        assert_eq!(db::status(&c)?["stats"]["saved"], 0);
        Ok(())
    }
    #[test]
    fn failed_first_rename_recovers_every_landed_file() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        db::init(&mut c, None)?;
        let source = json!({"errno":0,"list":[file(1,"A"),file(2,"B")]});
        let actual = json!({"errno":0,"list":[file(41,"A"),file(42,"B")]});
        let (d, server) = stub(vec![
            ("/share/list", source.clone()),
            ("/api/list", json!({"errno":0,"list":[]})),
            ("POST /share/transfer", json!({"errno":0})),
            ("/api/list", actual.clone()),
            ("POST /api/filemanager", json!({"errno":31034})),
            ("/share/list", source),
            ("/api/list", actual),
            ("POST /api/filemanager", json!({"errno":0})),
            ("POST /api/filemanager", json!({"errno":0})),
        ]);
        let mut s = engine(&c, &d);
        s.rules
            .push(json!({"rule_type":"prefix","replacement":"new-"}));
        assert!(s.share("/").is_err());
        assert_eq!(
            c.query_row("SELECT count(*) FROM pending_rename", [], |r| r
                .get::<_, i64>(0))?,
            2
        );
        engine(&c, &d).share("/")?;
        assert!(db::seen(&c, 5, "12_1")? && db::seen(&c, 5, "12_2")?);
        assert_eq!(
            c.query_row("SELECT count(*) FROM pending_rename", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        server.join().unwrap();
        Ok(())
    }
    #[test]
    fn resume_confirmed_message_without_receiving_twice() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        db::init(&mut c, None)?;
        c.execute_batch(
            r#"INSERT INTO stages VALUES(5,'/_pan_auto_tmp_5_1','17');
            INSERT INTO stage_batches VALUES(5,'','[["group_88_6","doc"]]',0);"#,
        )?;
        let stage = json!({"errno":0,"list":[{"fs_id":17,"server_filename":"_pan_auto_tmp_5_1","isdir":1}]});
        let (d, server) = stub(vec![
            ("/api/list", stage.clone()),
            ("/api/list", stage.clone()),
            (
                "/api/list",
                json!({"errno":0,"list":[{"fs_id":31,"server_filename":"doc","isdir":0,"path":"/_pan_auto_tmp_5_1/doc"}]}),
            ),
            ("opera=move", json!({"errno":0})),
            ("/api/list", stage),
            ("opera=delete", json!({"errno":0})),
            (
                "/mbox/group/listshare",
                json!({"errno":0,"records":{"msg_list":[{"uk":34,"msg_id":456,"file_list":[file(6,"doc")]}]}}),
            ),
        ]);
        let task = json!({"id":5,"entity_id":"88","kind":"group","target_dir":"/"});
        assert_eq!(d.sync_messages(&c, &task, None, &[])?, 1);
        assert!(db::seen(&c, 5, "group_88_6")?);
        assert_eq!(
            c.query_row("SELECT count(*) FROM stages", [], |r| r.get::<_, i64>(0))?,
            0
        );
        server.join().unwrap();
        Ok(())
    }
    #[test]
    fn never_deletes_replaced_stage() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        db::init(&mut c, None)?;
        c.execute_batch("INSERT INTO stages VALUES(5,'/_pan_auto_tmp_5_1','17')")?;
        let (d, server) = stub(vec![(
            "/api/list",
            json!({"errno":0,"list":[{"fs_id":99,"server_filename":"_pan_auto_tmp_5_1","isdir":1}]}),
        )]);
        let task = json!({"id":5,"entity_id":"88","kind":"group","target_dir":"/"});
        let e = d.sync_messages(&c, &task, None, &[]).unwrap_err();
        assert!(e.to_string().contains("已更换"));
        server.join().unwrap();
        Ok(())
    }
}
