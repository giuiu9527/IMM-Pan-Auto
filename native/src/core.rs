#![windows_subsystem = "windows"]
mod db;
mod drive;
mod messages;
mod rules;
mod sync;
#[cfg(test)]
mod tests;
mod tools;
mod windows;

use anyhow::{Context, Result, ensure};
use imm_pan_native::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value as V, json};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, task, time::timeout};

static STOP: AtomicBool = AtomicBool::new(false);
static WAKE: Notify = Notify::const_new();
static EXIT: Notify = Notify::const_new();
static NETWORK: Mutex<()> = Mutex::new(());
fn shutdown() {
    STOP.store(true, Ordering::Release);
    WAKE.notify_one();
    EXIT.notify_one();
}
fn checkpoint() -> Result<()> {
    ensure!(
        !STOP.load(Ordering::Acquire),
        "后台正在停止，未完成部分下次继续"
    );
    Ok(())
}

fn client(c: &Connection, account: i64) -> Result<drive::Drive> {
    let (provider, cookies) = db::account(c, account)?;
    drive::Drive::connect(&provider, &cookies)
}
fn next(c: &mut Connection) -> Result<Option<(V, bool)>> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let manual = tx
        .query_row(
            "SELECT task_id FROM runs WHERE phase='排队中' ORDER BY started,task_id LIMIT 1",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let id = if let Some(id) = manual {
        id
    } else {
        let due = db::rows(
            &tx,
            "SELECT id,last_run,interval,fail_count FROM tasks WHERE enabled=1 ORDER BY coalesce(last_run,0),id",
            [],
        )?;
        let Some(t) = due
            .iter()
            .find(|t| number(t, "last_run").saturating_add(db::period(t)) <= now())
        else {
            return Ok(None);
        };
        number(t, "id")
    };
    let task = db::task(&tx, id)?;
    tx.execute(
        "INSERT OR REPLACE INTO runs VALUES(?,?,'同步中')",
        params![id, chrono::Utc::now().timestamp_micros()],
    )?;
    tx.commit()?;
    Ok(Some((task, manual.is_some())))
}
fn step() -> Result<bool> {
    // A running legacy scheduler is not a network failure. Leave due times
    // unchanged so the engine can resume as soon as the old version exits.
    if windows::legacy_active() {
        return Ok(false);
    }
    let _guard = NETWORK.lock().unwrap_or_else(|e| e.into_inner());
    checkpoint()?;
    let mut c = db::open()?;
    let Some((t, manual)) = next(&mut c)? else {
        return Ok(false);
    };
    let id = number(&t, "id");
    let started = std::time::Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ensure!(
            !windows::legacy_active(),
            "检测到旧版仍在运行，本次未转存，请先退出旧版"
        );
        let drive = client(&c, number(&t, "account_id"))?;
        sync::run(&c, &t, &drive)
    }))
    .unwrap_or_else(|_| Err(anyhow::anyhow!("任务发生内部异常，请检查数据")));
    let tx = c.transaction()?;
    let secs = started.elapsed().as_secs();
    if result.is_err() && STOP.load(Ordering::Acquire) {
        db::log(
            &tx,
            id,
            "warn",
            "后台停止，本次未完成，下次执行将核对网盘内容。",
        )?;
        tx.execute("DELETE FROM runs WHERE task_id=?", [id])?;
        tx.commit()?;
        return Ok(false);
    }
    match &result {
        Ok(n) if manual || *n > 0 => db::log(
            &tx,
            id,
            "ok",
            &format!("同步完成，新增 {n} 项，用时 {secs} 秒"),
        )?,
        Err(e) => db::log(&tx, id, "error", &format!("同步失败（{secs} 秒）：{e:#}"))?,
        _ => {}
    }
    tx.execute("UPDATE tasks SET last_run=?,fail_count=CASE WHEN ? THEN 0 ELSE min(fail_count+1,30) END WHERE id=?",params![now(),result.is_ok(),id])?;
    tx.execute("DELETE FROM runs WHERE task_id=?", [id])?;
    tx.commit()?;
    Ok(true)
}
async fn scheduler() {
    while checkpoint().is_ok() {
        match task::spawn_blocking(step).await {
            Ok(Ok(true)) => continue,
            Ok(Ok(false)) => {}
            other => {
                if let Ok(c) = db::open() {
                    let _ = db::log(&c, 0, "error", &format!("调度异常：{other:?}"));
                }
            }
        }
        let _ = timeout(Duration::from_secs(30), WAKE.notified()).await;
    }
}
fn dispatch(cmd: &str, a: &V) -> Result<V> {
    checkpoint()?;
    let mut c = db::open()?;
    let id = number(a, "id");
    match cmd {
        "status" => return db::status(&c),
        "prepare_update" => {
            let _guard = NETWORK
                .try_lock()
                .map_err(|_| anyhow::anyhow!("请等待网盘操作结束后重试"))?;
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            ensure!(
                !tx.query_row("SELECT EXISTS(SELECT 1 FROM runs)", [], |r| r
                    .get::<_, bool>(0))?,
                "请等待同步队列完成后重试"
            );
            shutdown();
        }
        "task" => return db::task(&c, id),
        "settings" => return rules::settings(&c),
        "logs" => {
            let k = text(a, "query");
            let level = text(a, "level");
            return Ok(json!(db::rows(
                &c,
                "SELECT id,ts,task_id,level,message,detail,run_id FROM logs WHERE (?1='' OR level=?1) AND (?2='' OR instr(lower(message),lower(?2)) OR instr(lower(detail),lower(?2)) OR '#'||task_id=?2) ORDER BY id DESC LIMIT 400",
                params![level, k]
            )?));
        }
        "clear_logs" => {
            c.execute("DELETE FROM logs", [])?;
        }
        "save_task" => {
            checkpoint()?;
            ensure!(
                number(a, "enabled") == 0 || !windows::legacy_active(),
                "请先退出旧版，或取消「保存后启用」"
            );
            let saved = db::save_task(&mut c, a)?;
            WAKE.notify_one();
            return Ok(json!(saved));
        }
        "inspect_source" => {
            let _guard = NETWORK
                .try_lock()
                .map_err(|_| anyhow::anyhow!("其他任务正在运行"))?;
            let t = db::task(&c, id)?;
            let d = client(&c, number(&t, "account_id"))?;
            ensure!(t["kind"] == "share", "请选择分享链接任务");
            let meta = d.open_share(&text(&t, "link"), &text(&t, "pwd"))?;
            let (items, more) = d.share_page(&meta, "", 1)?;
            return Ok(json!({"count":items.len(),"more":more}));
        }
        "run" | "toggle" | "reset" | "delete_task" => {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            checkpoint()?;
            let current = db::task(&tx, id)?;
            if cmd == "run" || (cmd == "toggle" && current["enabled"] == 0) {
                ensure!(!windows::legacy_active(), "请先退出旧版，避免重复调度");
            }
            ensure!(!db::running(&tx, id)?, "任务正在运行或排队");
            match cmd {
                "run" => {
                    tx.execute("INSERT INTO runs VALUES(?,?,'排队中')", params![id, now()])?;
                }
                "toggle" => {
                    tx.execute("UPDATE tasks SET enabled=1-enabled WHERE id=?", [id])?;
                }
                "reset" => db::reset(&tx, id)?,
                _ => {
                    db::reset(&tx, id)?;
                    tx.execute("DELETE FROM rename_rules WHERE task_id=?", [id])?;
                    tx.execute("DELETE FROM tasks WHERE id=?", [id])?;
                }
            }
            tx.commit()?;
            WAKE.notify_one()
        }
        "delete_account" => {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            ensure!(
                tx.query_row("SELECT count(*) FROM tasks WHERE account_id=?", [id], |r| r
                    .get::<_, i64>(0))?
                    == 0,
                "请先删除或转移该账号的任务"
            );
            tx.execute("DELETE FROM accounts WHERE id=?", [id])?;
            tx.execute("DELETE FROM share_codes WHERE account_id=?", [id])?;
            tx.execute("UPDATE accounts SET is_active=1 WHERE id=(SELECT min(id) FROM accounts) AND NOT EXISTS(SELECT 1 FROM accounts WHERE is_active=1)",[])?;
            tx.commit()?;
        }
        "autostart" => {
            let on = number(a, "on") != 0;
            windows::autostart(on)?;
            db::set(&c, "native_auto", if on { "1" } else { "0" })?;
        }
        "save_settings" => {
            let tx = c.transaction()?;
            rules::Ads::new(a)?;
            for key in ["ad_keywords", "ad_whitelist", "ad_action", "ad_action_text"] {
                if a.get(key).is_some() {
                    db::set(&tx, key, &text(a, key))?
                }
            }
            if let Some(list) = a["rules"].as_array() {
                rules::apply("示例.mp4", list)?;
                tx.execute("DELETE FROM rename_rules WHERE task_id IS NULL", [])?;
                for (i, r) in list.iter().enumerate() {
                    tx.execute("INSERT INTO rename_rules(rule_type,pattern,replacement,ordering,enabled) VALUES(?,?,?,?,?)",params![text(r,"rule_type"),text(r,"pattern"),text(r,"replacement"),i,r["enabled"]!=0&&r["enabled"]!=false])?;
                }
            }
            tx.commit()?;
        }
        "rename_preview" => {
            let mut out = vec![];
            for n in array(&a["names"]) {
                out.push(json!({"old":n,"new":rules::apply(n.as_str().unwrap_or_default(),array(&a["rules"]))?}))
            }
            return Ok(json!(out));
        }
        "add_account" => {
            let provider = text(a, "provider");
            let mut cookies = a["cookies"].clone();
            if let Some(raw) = cookies.as_str() {
                let mut obj = json!({});
                for entry in raw.split(';') {
                    if let Some((key, value)) = entry.trim().split_once('=') {
                        obj[key.trim()] = json!(value.trim())
                    }
                }
                cookies = obj;
            }
            ensure!(
                cookies.as_object().is_some_and(|v| !v.is_empty()),
                "Cookie 为空或格式有误"
            );
            let d = drive::Drive::connect(&provider, &cookies)?;
            return Ok(json!(db::add(&c, &provider, &d.username, &cookies)?));
        }
        _ => {
            let _guard = NETWORK
                .try_lock()
                .map_err(|_| anyhow::anyhow!("网盘正在处理其他任务，请稍后再试"))?;
            checkpoint()?;
            let account = number(a, "account_id");
            let d = client(&c, account)?;
            let res = tools::run(&c, &d, cmd, a);
            if let Err(e) = &res {
                db::log(&c, 0, "error", &format!("{cmd}：{e:#}"))?
            }
            return res;
        }
    }
    Ok(json!(true))
}
async fn serve(mut s: tokio::net::windows::named_pipe::NamedPipeServer) -> Result<()> {
    let req = timeout(Duration::from_secs(8), read_frame(&mut s)).await??;
    let cmd = text(&req, "cmd");
    let quit = cmd == "quit";
    let result = if quit {
        Ok(json!(true))
    } else {
        task::spawn_blocking(move || dispatch(&cmd, &req["args"])).await?
    };
    let res = match result {
        Ok(v) => json!({"ok":true,"data":v}),
        Err(e) => json!({"ok":false,"error":format!("{e:#}")}),
    };
    timeout(Duration::from_secs(20), write_frame(&mut s, &res)).await??;
    // Wait for the reader to close its handle before disconnecting the server end.
    let _ = timeout(
        Duration::from_secs(3),
        tokio::io::AsyncReadExt::read_u8(&mut s),
    )
    .await;
    if quit {
        shutdown()
    }
    Ok(())
}
async fn run() -> Result<()> {
    let Some(_instance) = Instance::acquire("Core")? else {
        return Ok(());
    };
    std::fs::create_dir_all(data_dir()?)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data_dir()?.join("core.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    db::init(&mut db::open()?, db::legacy().as_deref())?;
    let mut server = listener(true)?;
    let _tray = if std::env::var_os("IMM_NATIVE_NO_TRAY").is_none() {
        Some(windows::Tray::new()?)
    } else {
        None
    };
    let worker = tokio::spawn(scheduler());
    let mut clients = task::JoinSet::new();
    while checkpoint().is_ok() {
        tokio::select! {
            _=EXIT.notified()=>break,
            _=clients.join_next(),if !clients.is_empty()=>{},
            res=server.connect(),if clients.len()<12=>{
                res?;
                let next=listener(false)?;
                clients.spawn(serve(server));server=next;
            }
        }
    }
    drop(server);
    while clients.join_next().await.is_some() {}
    worker.await?;
    Ok(())
}
fn selftest() -> Result<()> {
    let path = db::legacy().context("未找到旧版账号库")?;
    let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let cookies: String = c.query_row(
        "SELECT cookies FROM accounts WHERE provider='baidu' ORDER BY is_active DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    drive::Drive::connect("baidu", &serde_json::from_str(&cookies)?)?.selftest()
}
fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--api") => api(&std::env::args().nth(2).unwrap_or_default()),
        Some("--selftest") => match selftest() {
            Ok(()) => println!("OK"),
            Err(e) => {
                eprintln!("{e:#}");
                std::process::exit(1)
            }
        },
        _ => {
            if let Err(e) = runtime().and_then(|rt| rt.block_on(run())) {
                if std::env::var_os("IMM_NATIVE_NO_TRAY").is_some() {
                    eprintln!("{e:#}");
                } else {
                    message(&format!("同步引擎启动失败：{e:#}"), false);
                }
                std::process::exit(1)
            }
        }
    }
}
