use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn api(dir: &Path, cmd: &str, args: Value) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_IMM-Pan-Auto"))
        .args(["--api", cmd])
        .env("IMM_NATIVE_DATA", dir)
        .env_remove("IMM_NATIVE_IMPORT")
        .env("IMM_NATIVE_NO_TRAY", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(args.to_string().as_bytes())
        .unwrap();
    let res = child.wait_with_output().unwrap();
    assert!(res.status.success());
    serde_json::from_slice(&res.stdout).unwrap()
}

#[test]
fn detached_bootstrap_and_ipc() {
    let profile = tempfile::tempdir().unwrap();
    let dir = profile.path();
    let status = api(dir, "status", json!({}));
    assert!(status["ok"] == true && status["data"]["accounts"] == json!([]));
    let repeat = api(dir, "status", json!({}));
    let save = api(dir, "save_settings", json!({"ad_keywords":"广告,关注"}));
    let settings = api(dir, "settings", json!({}));
    let preview = api(
        dir,
        "rename_preview",
        json!({"names":["test.png"],"rules":[{"rule_type":"prefix","replacement":"已处理-"}]}),
    );
    let quit = api(dir, "quit", json!({}));
    assert_eq!(status["data"]["pid"], repeat["data"]["pid"]);
    assert_eq!(save["ok"], true);
    assert_eq!(settings["data"]["ad_keywords"], "广告,关注");
    assert_eq!(
        preview["data"][0],
        json!({"old":"test.png","new":"已处理-test.png"})
    );
    assert_eq!(quit["ok"], true);
}
