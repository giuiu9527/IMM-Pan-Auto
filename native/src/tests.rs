use super::*;
use rusqlite::Connection;

#[test]
fn schedule_bounds_and_manual_queue() -> Result<()> {
    for (interval, failures, expected) in [
        ("1m", 0, 60),
        ("5m", 1, 600),
        ("5m", 20, 3600),
        ("daily", 2, 86400),
        ("6h", 10, 21600),
    ] {
        assert_eq!(
            db::period(&json!({"interval":interval,"fail_count":failures})),
            expected
        )
    }
    let mut c = Connection::open_in_memory()?;
    db::init(&mut c, None)?;
    c.execute_batch("INSERT INTO tasks(id,enabled,interval,last_run) VALUES(1,0,'5m',0),(2,1,'hourly',unixepoch());")?;
    assert!(next(&mut c)?.is_none());
    c.execute_batch("INSERT INTO runs VALUES(1,unixepoch(),'排队中')")?;
    let (task, manual) = next(&mut c)?.unwrap();
    assert!(manual);
    assert_eq!(task["id"], 1);
    assert!(db::reset(&c, 1).is_err());
    db::init(&mut c, None)?;
    assert!(!db::running(&c, 1)?);
    assert!(next(&mut c)?.is_none());
    Ok(())
}

#[test]
fn import_is_read_only_paused_encrypted_and_idempotent() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("旧版.db");
    let source = Connection::open(&path)?;
    source.execute_batch(
        "PRAGMA journal_mode=WAL;
        CREATE TABLE accounts(id,provider,username,cookies,is_active);
        INSERT INTO accounts VALUES(37,'baidu','fixture','{}',1);
        CREATE TABLE tasks(id,account_id,kind,interval,enabled,target_dir,link);
        INSERT INTO tasks VALUES(9,37,'share','5m',1,'/a','https://pan.baidu.com/s/1abc');
        CREATE TABLE transferred(task_id,fs_key,name,ts);
        INSERT INTO transferred VALUES(9,'a_34','f',1);",
    )?;
    let mut c = Connection::open_in_memory()?;
    db::init(&mut c, Some(&path))?;
    db::init(&mut c, Some(&path))?;
    assert_eq!(db::account(&c, 37)?.1, json!({}));
    assert!(
        c.query_row("SELECT length(cookies)>2 FROM accounts", [], |r| r
            .get::<_, bool>(0))?
    );
    assert_eq!(db::task(&c, 9)?["enabled"], 0);
    assert_eq!(
        source.query_row("SELECT enabled FROM tasks", [], |r| r.get::<_, i32>(0))?,
        1
    );
    assert!(db::seen(&c, 9, "a_34")?);
    let mut t = db::task(&c, 9)?;
    t["note"] = json!("name");
    db::save_task(&mut c, &t)?;
    assert!(db::seen(&c, 9, "a_34")?);
    t["target_dir"] = json!("/b");
    db::save_task(&mut c, &t)?;
    assert!(!db::seen(&c, 9, "a_34")?);
    let public = db::status(&c)?.to_string();
    assert!(!public.contains("cookies") && !public.contains("pan.baidu.com"));
    Ok(())
}
#[test]
fn path_and_link_validation() {
    assert!(drive::valid_dir("/a/../b", false).is_err());
    assert!(drive::valid_dir("quark://abc|/目录", true).is_ok());
    assert!(drive::valid_name("a/b").is_err());
    assert!(drive::parse_link("https://pan.quark.cn/s/1x", false).is_err());
    assert_eq!(
        drive::parse_link("分享 https://pan.baidu.com/s/1Xyz-A 提取码：9ab1", false).unwrap(),
        ("Xyz-A".into(), "9ab1".into())
    );
    assert_eq!(
        drive::parse_link("https://pan.baidu.com/share/init?surl=Ax&pwd=5BCD", false).unwrap(),
        ("Ax".into(), "5BCD".into())
    )
}
#[test]
fn diagnostic_limits() -> Result<()> {
    let mut c = Connection::open_in_memory()?;
    db::init(&mut c, None)?;
    for _ in 0..5100 {
        db::log(
            &c,
            2,
            "error",
            "https://pan.baidu.com/s/1example?pwd=1234 Cookie:sample",
        )?
    }
    let list = db::rows(&c, "SELECT message FROM logs", [])?;
    assert_eq!(list.len(), 5000);
    assert_eq!(list[0]["message"], "[已隐藏] [已隐藏]");
    Ok(())
}
