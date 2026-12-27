use anyhow::{Context, Result, bail, ensure};
use imm_pan_native::*;
use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde_json::{Value as V, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub const INTERVALS: [(&str, i64); 7] = [
    ("5m", 300),
    ("15m", 900),
    ("30m", 1800),
    ("hourly", 3600),
    ("6h", 21600),
    ("daily", 86400),
    ("1m", 60),
];
pub fn period(t: &V) -> i64 {
    let base = INTERVALS
        .iter()
        .find(|(k, _)| t["interval"] == *k)
        .map_or(86400, |(_, n)| *n);
    (base << number(t, "fail_count").clamp(0, 6)).min(base.max(3600))
}
pub fn legacy() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("IMM_NATIVE_IMPORT") {
        return Some(path.into());
    }
    if std::env::var_os("IMM_NATIVE_DATA").is_some() {
        return None;
    }
    Some(data_dir().ok()?.parent()?.join("imm_pan_auto.db"))
}
pub fn open() -> Result<Connection> {
    let c = Connection::open(data_dir()?.join("native.db"))?;
    c.busy_timeout(Duration::from_secs(8))?;
    c.execute_batch("PRAGMA cache_size=-1024; PRAGMA temp_store=FILE;")?;
    Ok(c)
}
pub fn init(c: &mut Connection, source: Option<&Path>) -> Result<()> {
    c.execute_batch(include_str!("schema.sql"))?;
    if setting(c, "native_initialized", "")?.is_empty() {
        if let Some(path) = source.filter(|p| p.is_file()) {
            let mut url = reqwest::Url::from_file_path(path)
                .map_err(|_| anyhow::anyhow!("旧数据库路径无效"))?;
            url.set_query(Some("mode=ro"));
            c.execute("ATTACH DATABASE ?1 AS legacy", [url.as_str()])?;
            let tx = c.transaction()?;
            {
                let mut s = tx.prepare(
                    "SELECT id,provider,username,cookies,is_active FROM legacy.accounts",
                )?;
                let mut rows = s.query([])?;
                while let Some(row) = rows.next()? {
                    let cookie = row.get::<_, String>(3)?;
                    tx.execute(
                        "INSERT INTO accounts VALUES(?,?,?,?,?)",
                        params![
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            protect(cookie.as_bytes(), true)?,
                            row.get::<_, i64>(4)?
                        ],
                    )?;
                }
            }
            for t in [
                "tasks",
                "transferred",
                "rename_rules",
                "app_settings",
                "share_codes",
                "logs",
            ] {
                let mut s=tx.prepare(&format!("SELECT name FROM pragma_table_info('{t}','main') INTERSECT SELECT name FROM pragma_table_info('{t}','legacy')"))?;
                let cols = s
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .join(",");
                if !cols.is_empty() {
                    let suffix = if t == "logs" {
                        " ORDER BY id DESC LIMIT 5000"
                    } else {
                        ""
                    };
                    tx.execute_batch(&format!(
                        "INSERT INTO main.{t}({cols}) SELECT {cols} FROM legacy.{t}{suffix};"
                    ))?;
                }
            }
            let n = tx.execute("UPDATE tasks SET enabled=0", [])?;
            log(
                &tx,
                0,
                "info",
                &format!("已从旧版导入 {n} 个任务，全部暂停。请先退出旧版，再逐项启用。"),
            )?;
            set(&tx, "native_initialized", "imported")?;
            tx.commit()?;
            c.execute_batch("DETACH DATABASE legacy")?;
        } else {
            set(c, "native_initialized", "empty")?
        }
    }
    c.execute_batch("BEGIN IMMEDIATE;
       INSERT INTO logs(ts,task_id,level,message) SELECT unixepoch(),task_id,'warn','上次同步中断，下次执行将核对目标目录。' FROM runs;
       UPDATE tasks SET last_run=0 WHERE id IN (SELECT task_id FROM runs);
       DELETE FROM runs; COMMIT;")?;
    Ok(())
}
pub fn rows(c: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<Vec<V>> {
    let mut stmt = c.prepare(sql)?;
    let keys = stmt
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut cursor = stmt.query(p)?;
    let mut out = vec![];
    while let Some(r) = cursor.next()? {
        let mut v = json!({});
        for (i, k) in keys.iter().enumerate() {
            v[k] = match r.get_ref(i)? {
                ValueRef::Text(x) => json!(std::str::from_utf8(x)?),
                ValueRef::Integer(n) => json!(n),
                _ => V::Null,
            }
        }
        out.push(v)
    }
    Ok(out)
}
pub fn setting(c: &Connection, k: &str, default: &str) -> Result<String> {
    Ok(
        c.query_row("SELECT value FROM app_settings WHERE key=?", [k], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or_else(|| default.into()),
    )
}
pub fn set(c: &Connection, k: &str, v: &str) -> Result<()> {
    c.execute("INSERT OR REPLACE INTO app_settings VALUES(?,?)", [k, v])?;
    Ok(())
}
pub fn log(c: &Connection, id: i64, level: &str, msg: &str) -> Result<()> {
    use std::sync::LazyLock;
    static RX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)https?://\S+|(?:cookie|bduss|stoken|bdstoken|pwd|提取码)[=:：\s]+\S+",
        )
        .unwrap()
    });
    let safe = RX
        .replace_all(msg, "[已隐藏]")
        .chars()
        .take(4096)
        .collect::<String>();
    c.execute(
        "INSERT INTO logs(ts,task_id,level,message,run_id) VALUES(?1,?2,?3,?4,
            (SELECT started FROM runs WHERE task_id=?2 AND phase!='排队中'))",
        params![now(), id, level, safe],
    )?;
    if c.last_insert_rowid() % 50 == 0 {
        c.execute("DELETE FROM logs WHERE id <= (SELECT id FROM logs ORDER BY id DESC LIMIT 1 OFFSET 5000)",[])?;
    }
    Ok(())
}
pub fn status(c: &Connection) -> Result<V> {
    let accounts = rows(
        c,
        "SELECT id,provider,username,is_active FROM accounts ORDER BY id",
        [],
    )?;
    let mut tasks = rows(
        c,
        "SELECT t.id,t.note,t.kind,t.interval,t.enabled,t.account_id,t.target_dir,t.last_run,t.fail_count,t.entity_name,t.rename_on,t.ad_skip,a.username,a.provider,r.phase FROM tasks t LEFT JOIN accounts a ON a.id=t.account_id LEFT JOIN runs r ON r.task_id=t.id ORDER BY t.id DESC",
        [],
    )?;
    for t in &mut tasks {
        t["due"] = json!(number(t, "last_run") + period(t))
    }
    let stats = rows(
        c,
        "SELECT saved,(SELECT count(*) FROM logs WHERE level='error' AND ts>unixepoch()-86400) AS errors FROM totals WHERE id=1",
        [],
    )?;
    Ok(
        json!({"accounts":accounts,"tasks":tasks,"stats":stats[0],"imported":setting(c,"native_initialized","")?=="imported",
        "auto":setting(c,"native_auto","0")?,"pid":std::process::id(),"legacy":crate::windows::legacy_active()}),
    )
}
pub fn account(c: &Connection, id: i64) -> Result<(String, V)> {
    let (provider, b) = c
        .query_row(
            "SELECT provider,cookies FROM accounts WHERE id=?",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .context("请先添加或选择账号")?;
    Ok((provider, serde_json::from_slice(&protect(&b, false)?)?))
}
pub fn add(c: &Connection, provider: &str, name: &str, cookie: &V) -> Result<i64> {
    ensure!(!name.is_empty(), "登录未完成");
    if provider == "quark" && name == "夸克账号" {
        ensure!(
            !c.query_row(
                "SELECT EXISTS(SELECT 1 FROM accounts WHERE provider=? AND username=?)",
                [provider, name],
                |r| r.get::<_, bool>(0)
            )?,
            "无法区分新旧夸克账号，已保留原账号。请稍后重新验证。"
        );
    }
    let id=c.query_row("INSERT INTO accounts(provider,username,cookies,is_active) VALUES(?,?,?,NOT EXISTS(SELECT 1 FROM accounts)) ON CONFLICT(provider,username) DO UPDATE SET cookies=excluded.cookies RETURNING id",
        params![provider,name,protect(&serde_json::to_vec(cookie)?,true)?],|r|r.get(0))?;
    Ok(id)
}
pub fn task(c: &Connection, id: i64) -> Result<V> {
    rows(c, "SELECT * FROM tasks WHERE id=?", [id])?
        .pop()
        .context("任务不存在")
}
pub fn rules(c: &Connection) -> Result<Vec<V>> {
    rows(
        c,
        "SELECT rule_type,pattern,replacement,enabled FROM rename_rules WHERE task_id IS NULL ORDER BY ordering,id",
        [],
    )
}
pub fn seen(c: &Connection, id: i64, key: &str) -> Result<bool> {
    Ok(
        c.prepare_cached("SELECT EXISTS(SELECT 1 FROM transferred WHERE task_id=? AND fs_key=?)")?
            .query_row(params![id, key], |r| r.get(0))?,
    )
}
pub fn mark(c: &Connection, id: i64, key: &str, name: &str) -> Result<()> {
    c.prepare_cached("INSERT OR IGNORE INTO transferred(task_id,fs_key,name,ts) VALUES(?,?,?,?)")?
        .execute(params![id, key, name, now()])?;
    Ok(())
}
pub fn save_task(c: &mut Connection, t: &V) -> Result<i64> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut id = number(t, "id");
    let account_id = number(t, "account_id");
    let (provider, _) = account(&tx, account_id)?;
    let dir = text(t, "target_dir");
    let link = text(t, "link");
    let kind = text(t, "kind");
    let entity = text(t, "entity_id");
    let interval = text(t, "interval");
    ensure!(
        INTERVALS.iter().any(|(v, _)| *v == interval) && (id > 0 || interval != "1m"),
        "同步间隔无效"
    );
    crate::drive::valid_dir(&dir, provider == "quark")?;
    match kind.as_str() {
        "share" => {
            crate::drive::parse_link(&link, provider == "quark")?;
        }
        "friend" | "group" if provider == "baidu" && !entity.is_empty() => {
            if !link.is_empty() {
                let reference: V = serde_json::from_str(&link)?;
                ensure!(
                    !text(&reference, "msg_id").is_empty() && !text(&reference, "fs_id").is_empty(),
                    "请选择文件夹"
                );
            }
        }
        _ => bail!("请先选择好友或群"),
    }
    if id == 0 {
        tx.execute("INSERT INTO tasks(created_at) VALUES(?)", [now()])?;
        id = tx.last_insert_rowid();
    } else {
        let old = task(&tx, id)?;
        ensure!(
            interval != "1m" || old["interval"] == "1m",
            "仅原有的每分钟任务可以保留该频率"
        );
        ensure!(!running(&tx, id)?, "任务正在执行，请稍后编辑");
        if number(&old, "account_id") != account_id
            || text(&old, "target_dir") != dir
            || text(&old, "link") != link
            || text(&old, "entity_id") != entity
            || text(&old, "kind") != kind
        {
            reset(&tx, id)?;
        }
    }
    tx.execute("UPDATE tasks SET account_id=?,kind=?,link=?,pwd=?,target_dir=?,interval=?,rename_on=?,note=?,enabled=?,entity_id=?,entity_name=?,ad_skip=? WHERE id=?",
        params![account_id,kind,link,text(t,"pwd"),dir,interval,number(t,"rename_on")!=0,text(t,"note"),number(t,"enabled")!=0,entity,text(t,"entity_name"),number(t,"ad_skip")!=0,id])?;
    tx.commit()?;
    Ok(id)
}
pub fn running(c: &Connection, id: i64) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE task_id=?)",
        [id],
        |r| r.get(0),
    )?)
}
pub fn reset(c: &Connection, id: i64) -> Result<()> {
    ensure!(!running(c, id)?, "任务执行中");
    if let Some(path) = c
        .query_row("SELECT path FROM stages WHERE task_id=?", [id], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    {
        // A reset can change the account or destination. Never clean up the old
        // path using a different account, even if both have the same layout.
        log(
            c,
            id,
            "warn",
            &format!("已保留未完成的中转目录，请手动核对：{path}"),
        )?;
        c.execute("DELETE FROM stages WHERE task_id=?", [id])?;
        c.execute("DELETE FROM stage_batches WHERE task_id=?", [id])?;
    }
    c.execute("DELETE FROM transferred WHERE task_id=?", [id])?;
    c.execute("DELETE FROM pending_rename WHERE task_id=?", [id])?;
    c.execute("UPDATE tasks SET last_run=0,fail_count=0 WHERE id=?", [id])?;
    Ok(())
}
