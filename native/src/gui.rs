#![windows_subsystem = "windows"]
use anyhow::{Context, Result, bail, ensure};
use imm_pan_native::*;
use serde_json::{Value as V, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{cell::RefCell, process::Command, rc::Rc, time::Duration};
slint::slint! {#[edition="1.19"] export {MainWindow, Entry, TaskRow} from "../ui/app.slint";}
const INTERVALS: [&str; 7] = ["5m", "15m", "30m", "hourly", "6h", "daily", "1m"];
const LABELS: [&str; 7] = [
    "每 5 分钟",
    "每 15 分钟",
    "每 30 分钟",
    "每小时",
    "每 6 小时",
    "每天",
    "每 1 分钟（旧版）",
];
const RULES: [(&str, &str); 5] = [
    ("替换", "replace"),
    ("删除", "remove"),
    ("正则", "regex"),
    ("前缀", "prefix"),
    ("后缀", "suffix"),
];
const LEVELS: [&str; 6] = ["", "error", "warn", "ok", "skip", "info"];

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(v)).into()
}
fn icons() -> ModelRc<slint::Image> {
    let paths = [
        "M3 10 12 3 21 10V21H15V14H9V21H3Z",
        "M21 4V10H15M3 20V14H9M4 9A8.5 8.5 0 0 1 18 6L21 10M3 14L6 18A8.5 8.5 0 0 0 20 15",
        "M2 7V5Q2 3 4 3H9L12 6H20Q22 6 22 8V18Q22 20 20 20H4Q2 20 2 18ZM2 10H22",
        "M13 7A4 4 0 1 0 5 7A4 4 0 1 0 13 7M2 21V19Q2 14 7 14H11Q16 14 16 19V21M17 4A4 4 0 0 1 17 11M19 15Q22 16 22 21",
        "M12 4H5Q3 4 3 6V19Q3 21 5 21H18Q20 21 20 19V12M10 11L19 2L22 5L13 14L9 15ZM16 5L19 8",
        "M12 2L21 6V11Q21 18 12 22Q3 18 3 11V6ZM8 12L11 15L16 9",
        "M14 2H5V22H19V7ZM14 2V7H19M8 11H16M8 15H16M8 19H13",
        "M4 3V10M4 14V21M1 14H7M12 3V6M9 6H15M12 10V21M20 3V13M20 17V21M17 17H23",
        "M10 14A5 5 0 0 0 17 14L21 10A5 5 0 0 0 14 3L12 5M14 10A5 5 0 0 0 7 10L3 14A5 5 0 0 0 10 21L12 19",
        "M8 8H21V21H8ZM4 16H3V3H16V4M11 14H18M14.5 10.5V17.5",
    ];
    model(paths.iter().map(|path|{
        let svg=format!(r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><path fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" d="{path}"/></svg>"#);
        slint::Image::load_from_svg_data(svg.as_bytes()).unwrap_or_default()
    }).collect())
}
fn time(ts: i64) -> String {
    if ts == 0 {
        return "尚未执行".into();
    }
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
fn level(v: &V) -> &str {
    match text(v, "level").as_str() {
        "error" => "错误",
        "ok" => "成功",
        "warn" => "警告",
        "skip" => "跳过",
        _ => "信息",
    }
}
fn title(t: &V) -> String {
    let mut n = text(t, "note");
    if n.is_empty() {
        n = text(t, "entity_name")
    }
    if n.is_empty() {
        n = match text(t, "kind").as_str() {
            "group" => "群文件",
            "friend" => "好友文件",
            _ => "分享链接",
        }
        .into()
    }
    format!("#{}   {n}", number(t, "id"))
}
fn share_link(v: &V) -> String {
    let mut s = text(v, "link");
    let code = text(v, "pwd");
    if !s.is_empty() && !code.is_empty() && !s.contains("pwd=") {
        s += if s.contains('?') { "&pwd=" } else { "?pwd=" };
        s += &code
    }
    s
}
fn format_rules(list: &[V]) -> String {
    list.iter()
        .map(|r| {
            let k = RULES
                .iter()
                .find(|(_, en)| r["rule_type"] == *en)
                .map_or("替换", |x| x.0);
            let from = text(r, "pattern");
            let to = text(r, "replacement");
            let prefix = if r["enabled"] == 0 { "# " } else { "" };
            match k {
                "前缀" | "后缀" => format!("{prefix}{k} {to}"),
                "删除" => format!("{prefix}{k} {from}"),
                _ => format!("{prefix}{k} {from} => {to}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn parse_rules(raw: &str) -> Result<Vec<V>> {
    raw.lines().filter(|s|!s.trim().is_empty()).map(|line|{
        let (line,enabled)=line.strip_prefix("# ").map_or((line,1),|s|(s,0));
        let (ty,body)=line.split_once(' ').context("每行以规则类型和空格开头，如：删除 广告")?;
        let (_,en)=RULES.iter().find(|(k,_)|*k==ty).context("仅支持替换、删除、正则、前缀、后缀")?;
        let (pattern,replacement)=match ty{
            "前缀"|"后缀"=>("",body),"删除"=>(body,""),
            _=>body.split_once(" => ").or_else(||body.split_once(" =>")).context("格式：替换 原词 => 新词")?
        };
        Ok(json!({"rule_type":en,"pattern":pattern,"replacement":replacement,"enabled":enabled}))
    }).collect()
}

#[derive(Default)]
struct State {
    snapshot: V,
    draft: V,
    entries: Vec<V>,
    indices: Vec<usize>,
    checked: std::collections::HashSet<usize>,
    stack: Vec<V>,
    groups: bool,
    picking: Option<i32>,
    previous_dir: SharedString,
    pending_dir: String,
    loaded_dir: String,
    plan_request: V,
}
thread_local! {
    static STATE:RefCell<State>=RefCell::new(State::default());
    static POLLING:std::cell::Cell<bool>=const {std::cell::Cell::new(false)};
    static REQUEST:std::cell::Cell<u64>=const {std::cell::Cell::new(0)};
}
fn feedback(u: &MainWindow, s: impl Into<SharedString>) {
    u.set_notice(s.into());
    u.set_error(false)
}
fn error(u: &MainWindow, s: impl Into<SharedString>) {
    u.set_notice(s.into());
    u.set_error(true)
}
fn handle(u: &MainWindow, f: impl FnOnce(&mut State) -> Result<()>) {
    if let Err(e) = STATE.with_borrow_mut(f) {
        error(u, format!("{e:#}"))
    }
}
fn send(u: &MainWindow, cmd: &str, args: V) {
    if u.get_busy() {
        return;
    }
    let poll = cmd == "poll";
    if poll && POLLING.replace(true) {
        return;
    }
    if !poll {
        u.set_busy(true);
        REQUEST.set(REQUEST.get().wrapping_add(1));
    }
    let seq = REQUEST.get();
    if !poll {
        feedback(
            u,
            match cmd {
                "status" => "正在连接同步引擎…",
                "run" => "正在提交任务…",
                "add_account" => "正在验证网盘账号…",
                "load" | "list_dir" => "正在读取目录…",
                _ => "正在处理，请稍候…",
            },
        )
    }
    let weak = u.as_weak();
    let op = cmd.to_owned();
    std::thread::spawn(move || {
        let result = runtime().and_then(|rt| {
            rt.block_on(request(
                if poll { "status" } else { &op },
                args,
                !poll && op != "quit",
            ))
        });
        let _ = weak.upgrade_in_event_loop(move |u| {
            if poll {
                POLLING.set(false);
                if seq != REQUEST.get() || u.get_busy() {
                    return;
                }
            } else {
                u.set_busy(false)
            }
            match result {
                Ok(data) => handle(&u, |s| s.received(&u, &op, data)),
                Err(e) => {
                    if poll || op == "status" {
                        u.set_online(false)
                    }
                    if op == "autostart" {
                        u.set_autostart(!u.get_autostart())
                    }
                    error(
                        &u,
                        if poll {
                            "后台已停止。点击刷新可重新连接。".into()
                        } else {
                            format!("{e:#}")
                        },
                    )
                }
            }
        });
    });
}
impl State {
    fn accounts(&self) -> &[V] {
        array(&self.snapshot["accounts"])
    }
    fn account(&self, u: &MainWindow) -> Result<i64> {
        let a = self
            .accounts()
            .get(u.get_account() as usize)
            .context("请到「账号与设置」添加网盘账号")?;
        Ok(number(a, "id"))
    }
    fn update(&mut self, u: &MainWindow, data: V) {
        let old = self.account(u).ok();
        let changed = self.snapshot["accounts"] != data["accounts"];
        if self.snapshot == data {
            return;
        }
        self.snapshot = data;
        if changed {
            let names = self
                .accounts()
                .iter()
                .map(|a| {
                    format!(
                        "{}   {}",
                        if a["provider"] == "quark" {
                            "夸克"
                        } else {
                            "百度"
                        },
                        text(a, "username")
                    )
                    .into()
                })
                .collect();
            let index = self
                .accounts()
                .iter()
                .position(|a| Some(number(a, "id")) == old)
                .or_else(|| self.accounts().iter().position(|a| a["is_active"] == 1))
                .unwrap_or(0);
            u.set_accounts(model(names));
            u.set_account(index as i32)
        }
        let tasks = array(&self.snapshot["tasks"]);
        let enabled = tasks.iter().filter(|t| t["enabled"] == 1).count();
        let errors = number(&self.snapshot["stats"], "errors");
        u.set_summary(format!("{} 个账号    /    {enabled} 个任务已启用    /    已记录 {} 项    /    近 24 小时 {errors} 条错误",self.accounts().len(),number(&self.snapshot["stats"],"saved")).into());
        u.set_legacy(self.snapshot["legacy"] == true);
        u.set_core_status(if u.get_legacy() {
            "旧版正在运行，请先退出旧版再同步。".into()
        } else if enabled == 0 && self.snapshot["imported"] == true && !tasks.is_empty() {
            "导入的任务已暂停，请逐项启用。".into()
        } else {
            format!("共 {} 个", tasks.len()).into()
        });
        u.set_autostart(self.snapshot["auto"] == "1");
        u.set_tasks(model(
            tasks
                .iter()
                .map(|t| {
                    let busy = t["phase"].is_string();
                    let enabled = t["enabled"] == 1;
                    let failed = number(t, "fail_count") > 0;
                    let state = if busy {
                        text(t, "phase")
                    } else if !enabled {
                        "已暂停".into()
                    } else if number(t, "due") <= now() {
                        "等待执行".into()
                    } else {
                        format!(
                            "{} {}",
                            if failed { "重试" } else { "下次" },
                            time(number(t, "due"))
                        )
                    };
                    let interval = INTERVALS
                        .iter()
                        .position(|k| t["interval"] == *k)
                        .map_or("未知", |i| LABELS[i]);
                    TaskRow {
                        tid: number(t, "id") as i32,
                        title: title(t).into(),
                        sub: format!("{}    {}", text(t, "username"), text(t, "target_dir")).into(),
                        period: interval.into(),
                        state: state.into(),
                        last: time(number(t, "last_run")).into(),
                        busy,
                        failed,
                        enabled,
                    }
                })
                .collect(),
        ))
    }
    fn show_rows(&mut self, u: &MainWindow, data: Vec<V>) {
        self.entries = data;
        self.checked.clear();
        u.set_detail("".into());
        self.filter(u);
    }
    fn filter(&mut self, u: &MainWindow) {
        let q = u.get_filter().to_lowercase();
        let page = u.get_page();
        self.indices = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, x)| {
                (page == 6
                    || q.is_empty()
                    || ["server_filename", "name", "id", "link", "newname"]
                        .iter()
                        .any(|k| text(x, k).to_lowercase().contains(&q)))
                .then_some(i)
            })
            .collect();
        self.checked
            .retain(|i| self.indices.binary_search(i).is_ok());
        u.set_selected(-1);
        self.render(u)
    }
    fn render(&self, u: &MainWindow) {
        let p = u.get_page();
        u.set_picked(self.checked.len() as i32);
        u.set_rows(model(
            self.indices
                .iter()
                .map(|i| {
                    let f = &self.entries[*i];
                    let dir = number(f, "isdir") != 0;
                    let mut r = Entry {
                        checked: self.checked.contains(i),
                        ..Default::default()
                    };
                    match p {
                        6 => {
                            r.title = format!(
                                "{}   {}   {}",
                                level(f),
                                if number(f, "task_id") == 0 {
                                    "".into()
                                } else {
                                    format!("#{}", number(f, "task_id"))
                                },
                                text(f, "message")
                            )
                            .into();
                            r.sub = time(number(f, "ts")).into();
                            r.tone = if f["level"] == "error" {
                                1
                            } else if f["level"] == "ok" {
                                2
                            } else {
                                0
                            };
                        }
                        8 => {
                            r.title = text(f, "name").into();
                            r.sub = share_link(f).into();
                            r.end = if number(f, "status") != 0 {
                                r.tone = 1;
                                "已失效".into()
                            } else if number(f, "expires") > 0 && number(f, "expires") <= now() {
                                r.tone = 1;
                                "已过期".into()
                            } else {
                                time(number(f, "created")).into()
                            };
                        }
                        3 if self.stack.is_empty() => {
                            r.title = text(f, "name").into();
                            r.sub = if self.groups {
                                format!("群号 {}", text(f, "gid"))
                            } else {
                                format!("好友 {}", text(f, "uk"))
                            }
                            .into();
                            r.openable = true;
                        }
                        4 | 5 => {
                            let new = text(f, "newname");
                            r.title = if new.is_empty() {
                                r.tone = 1;
                                format!("删除：{}", text(f, "server_filename"))
                            } else {
                                format!("{}   改为   {new}", text(f, "server_filename"))
                            }
                            .into();
                            r.sub = if f["display_path"].is_string() {
                                text(f, "display_path")
                            } else {
                                text(f, "path")
                            }
                            .into();
                        }
                        _ => {
                            r.title = text(f, "server_filename").into();
                            r.openable = dir;
                            r.sub = if dir {
                                "文件夹".into()
                            } else {
                                let n = number(f, "size");
                                if n < 1024 {
                                    format!("{n} B")
                                } else if n < 1048576 {
                                    format!("{} KB", n / 1024)
                                } else {
                                    format!("{:.1} MB", n as f64 / 1048576.)
                                }
                            }
                            .into();
                            if number(f, "ctime") > 0 {
                                r.end = time(number(f, "ctime")).into()
                            }
                        }
                    };
                    r
                })
                .collect(),
        ))
    }
    fn set_form(&mut self, u: &MainWindow, t: V) {
        u.set_editing(number(&t, "id") as i32);
        u.set_note(text(&t, "note").into());
        let source = match t["kind"].as_str() {
            Some("group" | "friend") => t["entity_name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("已选择的消息来源"),
            _ => "",
        };
        u.set_source(source.into());
        u.set_link(text(&t, "link").into());
        u.set_pwd(text(&t, "pwd").into());
        u.set_target(t["target_dir"].as_str().unwrap_or("/我的资源").into());
        u.set_active(t["enabled"] == 1 || (t["enabled"].is_null() && !u.get_legacy()));
        u.set_ad(t["ad_skip"] == 1);
        u.set_rename(t["rename_on"] == 1);
        let choices = if t["interval"] == "1m" { 7 } else { 6 };
        u.set_frequencies(model(
            LABELS[..choices].iter().map(|s| (*s).into()).collect(),
        ));
        u.set_interval(
            INTERVALS
                .iter()
                .position(|k| t["interval"] == *k)
                .unwrap_or(3) as i32,
        );
        if let Some(i) = self
            .accounts()
            .iter()
            .position(|a| a["id"] == t["account_id"])
        {
            u.set_account(i as i32)
        }
        self.draft = t;
        u.set_page(1);
    }
    fn page(&mut self, u: &MainWindow, page: i32) -> Result<()> {
        u.set_page(page);
        u.set_filter("".into());
        u.set_links("".into());
        u.set_cookie("".into());
        u.set_can_back(false);
        self.stack.clear();
        self.picking = None;
        u.set_picking(false);
        self.loaded_dir.clear();
        self.show_rows(u, vec![]);
        feedback(u, "就绪");
        u.set_empty_text(
            match page {
                3 => "选择「我的群」或「好友」",
                4 => "选择目录后预览名称变化",
                5 => "选择目录后扫描广告",
                6 => "暂无匹配记录",
                8 => "点击刷新分享读取记录",
                _ => "输入路径后打开目录",
            }
            .into(),
        );
        match page {
            0 => send(u, "status", json!({})),
            1 => self.set_form(u, json!({"kind":"share"})),
            2 | 9 => {
                u.set_directory("/".into());
                if !self.accounts().is_empty() {
                    self.load(u)?
                }
            }
            3 => u.set_trail("".into()),
            4 | 5 => send(u, "settings", json!({})),
            6 => {
                u.set_severity(0);
                self.load(u)?
            }
            7 => send(u, "status", json!({})),
            8 if !self.accounts().is_empty() => self.load(u)?,
            _ => {}
        }
        Ok(())
    }
    fn load(&mut self, u: &MainWindow) -> Result<()> {
        let p = u.get_page();
        if p == 6 {
            send(
                u,
                "logs",
                json!({"level":LEVELS[u.get_severity() as usize],"query":u.get_filter().as_str()}),
            );
            return Ok(());
        }
        let a = self.account(u)?;
        let path = u.get_directory().trim().to_string();
        let (cmd, arg) = match p {
            2 | 9 => {
                self.loaded_dir.clear();
                self.pending_dir = path.clone();
                ("list_dir", json!({"account_id":a,"path":path}))
            }
            3 => {
                u.set_can_back(!self.stack.is_empty());
                u.set_trail(
                    self.stack
                        .iter()
                        .map(|v| {
                            if v["name"].is_string() {
                                text(v, "name")
                            } else {
                                text(v, "server_filename")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" / ")
                        .into(),
                );
                let mut arg = json!({"account_id":a});
                if let Some(first) = self.stack.first() {
                    if self.groups {
                        arg["gid"] = first["gid"].clone()
                    } else {
                        arg["friend_uk"] = first["uk"].clone()
                    }
                    if self.stack.len() > 1 {
                        let f = self.stack.last().unwrap();
                        for k in ["fs_id", "msg_id", "from_uk"] {
                            arg[k] = f[k].clone()
                        }
                        ("list_msg_folder", arg)
                    } else {
                        (
                            if self.groups {
                                "list_group_files"
                            } else {
                                "list_friend_files"
                            },
                            arg,
                        )
                    }
                } else {
                    (
                        if self.groups {
                            "list_groups"
                        } else {
                            "list_friends"
                        },
                        arg,
                    )
                }
            }
            4 | 5 => {
                let arg = plan_request(u, a)?;
                self.plan_request = arg.clone();
                (if p == 4 { "rename_plan" } else { "ad_scan" }, arg)
            }
            8 => ("history", json!({"account_id":a})),
            _ => ("status", json!({})),
        };
        if p != 8 {
            u.set_filter("".into())
        }
        self.show_rows(u, vec![]);
        send(u, cmd, arg);
        Ok(())
    }
    fn received(&mut self, u: &MainWindow, cmd: &str, data: V) -> Result<()> {
        match cmd {
            "poll" | "status" => {
                u.set_online(true);
                self.update(u, data);
                if cmd == "status" {
                    feedback(u, "同步引擎已连接")
                }
            }
            "task" => {
                self.set_form(u, data);
                feedback(u, "编辑后点击保存任务")
            }
            "inspect_source" => feedback(
                u,
                format!(
                    "链接可用，根目录首批读取 {} 项。未执行转存。",
                    number(&data, "count")
                ),
            ),
            "settings" => {
                u.set_rules(format_rules(array(&data["rules"])).into());
                u.set_keywords(text(&data, "ad_keywords").into());
                u.set_whitelist(text(&data, "ad_whitelist").into());
                u.set_disposition(i32::from(data["ad_action"] != "skip"));
                u.set_fallback(text(&data, "ad_action_text").into());
                feedback(u, "修改全局规则后请点击保存。预览只读取文件。")
            }
            "save_settings" => feedback(u, "全局规则已保存"),
            "save_task" | "toggle" | "run" | "reset" | "delete_task" | "add_account"
            | "delete_account" | "autostart" => {
                if cmd == "save_task" {
                    u.set_page(0)
                }
                if cmd == "add_account" {
                    u.set_cookie("".into())
                }
                feedback(
                    u,
                    match cmd {
                        "run" => "已加入同步队列",
                        "reset" => "已重置本地去重记录",
                        "add_account" => "已验证并添加账号",
                        "save_task" => "任务已保存",
                        _ => "已更新",
                    },
                );
                send(u, "poll", json!({}))
            }
            "clear_logs" => self.load(u)?,
            "quit" => slint::quit_event_loop()?,
            "share" => {
                let links = array(&data)
                    .iter()
                    .filter_map(V::as_str)
                    .collect::<Vec<_>>()
                    .join("\n");
                u.set_links(links.clone().into());
                copy(&links)?;
                feedback(u, "分享链接已复制")
            }
            "cancel_share" | "apply_preview" => {
                self.show_rows(u, vec![]);
                feedback(u, format!("完成 {data} 项，请重新读取列表。"))
            }
            "insert" => feedback(u, format!("已复制 {data} 项，已跳过同名文件")),
            "transfer_group_files" | "transfer_friend_files" => {
                feedback(u, format!("转存完成，新增 {} 项。", number(&data, "moved")))
            }
            _ => {
                let V::Array(rows) = data else {
                    bail!("返回数据格式错误")
                };
                if cmd == "list_dir" {
                    self.loaded_dir = std::mem::take(&mut self.pending_dir);
                }
                u.set_empty_text("没有匹配的项目".into());
                let len = rows.len();
                self.show_rows(u, rows);
                feedback(u, format!("共 {len} 项"))
            }
        }
        Ok(())
    }
}
fn copy(s: &str) -> Result<()> {
    ensure!(!s.is_empty(), "请先选择记录");
    arboard::Clipboard::new()?.set_text(s)?;
    Ok(())
}
fn ad_settings(u: &MainWindow) -> V {
    json!({"ad_keywords":u.get_keywords().as_str(),"ad_whitelist":u.get_whitelist().as_str(),"ad_action":if u.get_disposition()==0{"skip"}else{"replace"},"ad_action_text":u.get_fallback().as_str()})
}
fn plan_request(u: &MainWindow, account: i64) -> Result<V> {
    let mut args = json!({"account_id":account,"folder":u.get_directory().trim()});
    if u.get_page() == 4 {
        args["rules"] = json!(parse_rules(&u.get_rules())?);
        args["include_files"] = json!(u.get_include_files());
        args["include_dirs"] = json!(u.get_include_dirs());
    } else {
        args["settings"] = ad_settings(u);
    }
    Ok(args)
}
fn diagnostic(v: &V) -> String {
    format!(
        "{}  {}  #{}\n{}\n{}",
        time(number(v, "ts")),
        level(v),
        number(v, "task_id"),
        text(v, "message"),
        text(v, "detail")
    )
}
fn export(body: &str) -> Result<String> {
    ensure!(!body.is_empty(), "未选择可导出的记录");
    let dir = data_dir()?.join("导出");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(format!(
        "IMM-{}.txt",
        chrono::Local::now().format("%Y%m%d-%H%M%S-%3f")
    ));
    std::fs::write(&file, body)?;
    Command::new("explorer.exe").arg(dir).spawn()?;
    Ok(format!("已导出至 {}", file.display()))
}
impl State {
    fn action(&mut self, u: &MainWindow, cmd: &str, n: i32) -> Result<()> {
        if u.get_busy() {
            return Ok(());
        }
        let p = u.get_page();
        if matches!(cmd, "insert" | "share" | "open") && matches!(p, 2 | 9) {
            ensure!(
                self.loaded_dir == u.get_directory().trim() && !self.loaded_dir.is_empty(),
                "目录已修改，请先打开该目录"
            );
        }
        if cmd == "apply_preview" {
            ensure!(
                self.plan_request == plan_request(u, self.account(u)?)?,
                "目录、账号或规则已更改，请重新预览"
            );
        }
        let row = || {
            self.indices
                .get(n as usize)
                .copied()
                .context("找不到所选项目")
        };
        let selected = || {
            self.indices
                .iter()
                .filter(|i| self.checked.contains(i))
                .map(|i| self.entries[*i].clone())
                .collect::<Vec<_>>()
        };
        match cmd {
            "page" => self.page(u, n)?,
            "refresh" => {
                if p == 6 {
                    self.load(u)?
                } else {
                    send(u, "status", json!({}))
                }
            }
            "error" => {
                message(&u.get_notice(), false);
            }
            "task" | "toggle" | "run" | "reset" | "delete_task" | "inspect_source" => {
                let prompt = match cmd {
                    "reset" => "清除此任务的去重记录？下次将重新检查全部文件，网盘中的文件会保留。",
                    "delete_task" => "删除该同步任务及本地去重记录？网盘文件会保留。",
                    _ => "",
                };
                if prompt.is_empty() || message(prompt, true) {
                    send(u, cmd, json!({"id":n}))
                }
            }
            "task-log" => {
                u.set_page(6);
                u.set_severity(0);
                u.set_filter(format!("#{n}").into());
                self.show_rows(u, vec![]);
                self.load(u)?
            }
            "save_task" => {
                let a = self.account(u)?;
                let t = &self.draft;
                let mut v = json!({"id":u.get_editing(),"account_id":a,"kind":t["kind"],"entity_id":t["entity_id"],"entity_name":t["entity_name"],"target_dir":u.get_target().trim(),
                    "interval":INTERVALS.get(u.get_interval() as usize).context("请选择同步频率")?,"link":u.get_link().trim(),"pwd":u.get_pwd().trim(),"note":u.get_note().trim(),
                    "enabled":u.get_active(),"rename_on":u.get_rename(),"ad_skip":u.get_ad()});
                if t["kind"].is_null() {
                    v["kind"] = json!("share")
                }
                if u.get_editing() > 0
                    && (v["account_id"] != t["account_id"]
                        || v["target_dir"] != t["target_dir"]
                        || text(&v, "link") != text(t, "link"))
                    && !message("更改账号、来源或目标后将重建去重记录。继续保存？", true)
                {
                    return Ok(());
                }
                send(u, cmd, v)
            }
            "account" => {
                if p == 1 && u.get_source() != "" {
                    self.set_form(u, json!({"kind":"share"}))
                } else if p != 1 {
                    self.page(u, p)?
                }
            }
            "browse-account" => {
                u.set_account(n);
                self.page(u, 2)?
            }
            "login" => {
                launch("IMM-Login")?;
            }
            "update" => {
                launch("update")?;
            }
            "quit" | "clear_logs" => {
                if message(
                    if cmd == "quit" {
                        "停止后台并关闭窗口？进行中的网盘请求将先完成收尾。"
                    } else {
                        "清空新版的全部运行记录？"
                    },
                    true,
                ) {
                    send(u, cmd, json!({}))
                }
            }
            "add_account" => send(
                u,
                cmd,
                json!({"provider":if u.get_provider()==0{"baidu"}else{"quark"},"cookies":u.get_cookie().trim()}),
            ),
            "delete_account" => {
                if message("移除这个账号及其登录凭据？", true) {
                    send(u, cmd, json!({"id":self.accounts()[n as usize]["id"]}))
                }
            }
            "autostart" => send(u, cmd, json!({"on":u.get_autostart()})),
            "choose-dir" => {
                self.account(u)?;
                self.previous_dir = u.get_directory();
                self.page(u, 2)?;
                self.picking = Some(p);
                u.set_picking(true);
            }
            "use-dir" | "cancel-dir" => {
                let use_dir = cmd == "use-dir";
                ensure!(
                    !use_dir
                        || (self.loaded_dir == u.get_directory().trim()
                            && !self.loaded_dir.is_empty()),
                    "请先打开目标目录"
                );
                let page = self.picking.take();
                u.set_picking(false);
                if page.is_none() {
                    self.set_form(u, json!({"kind":"share"}))
                }
                if let Some(4 | 5) = page {
                    u.set_directory(if use_dir {
                        self.loaded_dir.clone().into()
                    } else {
                        self.previous_dir.clone()
                    });
                } else if use_dir {
                    u.set_target(self.loaded_dir.clone().into());
                }
                self.show_rows(u, vec![]);
                u.set_filter("".into());
                u.set_page(page.unwrap_or(1));
                u.set_empty_text("请选择目录并重新预览".into());
                feedback(u, "就绪");
            }
            "parent" => {
                let current = u.get_directory();
                let part = current
                    .trim_end_matches('/')
                    .rsplit_once('/')
                    .map_or("", |p| p.0);
                u.set_directory(if part.is_empty() { "/" } else { part }.into());
                self.load(u)?
            }
            "groups" | "friends" => {
                self.groups = cmd == "groups";
                self.stack.clear();
                self.load(u)?
            }
            "back" => {
                self.stack.pop();
                self.load(u)?
            }
            "schedule" => {
                let first = self.stack.first().context("请先打开群或好友")?;
                let path = if self.stack.len() > 1 {
                    self.stack.last().unwrap().to_string()
                } else {
                    String::new()
                };
                let task = json!({"kind":if self.groups{"group"}else{"friend"},"entity_id":first[if self.groups{"gid"}else{"uk"}],"entity_name":u.get_trail().as_str(),
                    "note":u.get_trail().as_str(),"link":path,"target_dir":u.get_target().as_str(),"account_id":self.account(u)?});
                self.set_form(u, task)
            }
            "save_settings" => {
                let settings = if p == 4 {
                    json!({"rules":parse_rules(&u.get_rules())?})
                } else {
                    ad_settings(u)
                };
                send(u, cmd, settings)
            }
            "load" => self.load(u)?,
            "search" if p == 6 => self.load(u)?,
            "filter" | "search" => self.filter(u),
            "select" if p == 6 => {
                let f = &self.entries[row()?];
                u.set_selected(n);
                let mut body = diagnostic(f);
                if number(f, "run_id") > 0 {
                    for entry in self
                        .entries
                        .iter()
                        .filter(|x| x["run_id"] == f["run_id"] && x["id"] != f["id"])
                        .take(10)
                    {
                        body += &format!("\n{}", diagnostic(entry))
                    }
                }
                u.set_detail(body.into())
            }
            "all" => {
                if self.checked.len() == self.indices.len() {
                    self.checked.clear()
                } else {
                    self.checked.extend(self.indices.iter().copied())
                }
                self.render(u)
            }
            "select" if p == 3 && self.stack.is_empty() => {
                self.stack.push(self.entries[row()?].clone());
                self.load(u)?
            }
            "check" | "select" => {
                let i = row()?;
                if !self.checked.insert(i) {
                    self.checked.remove(&i);
                }
                let rows = u.get_rows();
                if let Some(mut entry) = rows.row_data(n as usize) {
                    entry.checked = self.checked.contains(&i);
                    rows.set_row_data(n as usize, entry);
                }
                u.set_picked(self.checked.len() as i32)
            }
            "open" => {
                let f = self.entries[row()?].clone();
                if p == 3 {
                    self.stack.push(f)
                } else {
                    u.set_directory(
                        if f["display_path"].is_string() {
                            text(&f, "display_path")
                        } else {
                            text(&f, "path")
                        }
                        .into(),
                    )
                }
                self.load(u)?
            }
            "receive" => {
                let items = selected();
                let first = items.first().context("请勾选文件")?;
                ensure!(items.iter().all(|f|f["msg_id"]==first["msg_id"]&&f["from_uk"]==first["from_uk"]),"请每次勾选同一条消息里的文件");
                let args = json!({"account_id":self.account(u)?,"gid":self.stack.first().context("请先打开群或好友")?["gid"],"from_uk":first["from_uk"],"msg_id":first["msg_id"],"fs_ids":items.iter().map(|f|&f["fs_id"]).collect::<Vec<_>>(),"items":items,"target_dir":u.get_target().trim()});
                send(
                    u,
                    if self.groups {
                        "transfer_group_files"
                    } else {
                        "transfer_friend_files"
                    },
                    args,
                )
            }
            "insert" => {
                let targets = u
                    .get_destinations()
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect::<Vec<_>>();
                let paths = selected()
                    .iter()
                    .map(|f| text(f, "path"))
                    .collect::<Vec<_>>();
                if message(
                    &format!("将 {} 项复制到 {} 个目录？", paths.len(), targets.len()),
                    true,
                ) {
                    send(
                        u,
                        cmd,
                        json!({"account_id":self.account(u)?,"targets":targets,"paths":paths}),
                    )
                }
            }
            "apply_preview" | "cancel_share" => {
                let items = selected();
                ensure!(!items.is_empty(), "请勾选项目");
                let del = items
                    .iter()
                    .filter(|v| text(v, "newname").is_empty())
                    .count();
                let prompt = if p == 8 {
                    format!("取消所选的 {} 个分享？", items.len())
                } else {
                    format!(
                        "确认处理 {} 项？将删除 {del} 项并改名 {} 项。删除文件夹会同时删除里面的全部内容。\n{}",
                        items.len(),
                        items.len() - del,
                        items
                            .iter()
                            .take(4)
                            .map(|v| text(v, "path"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                };
                if message(&prompt, true) {
                    send(
                        u,
                        cmd,
                        json!({"account_id":self.account(u)?,"items":items,"allow_delete":p==5}),
                    )
                }
            }
            "share" => {
                let mut code = u.get_passcode().trim().to_string();
                if code.is_empty() {
                    use windows_sys::Win32::Security::Cryptography::*;
                    let mut bytes = [0u8; 4];
                    ensure!(
                        unsafe {
                            BCryptGenRandom(
                                std::ptr::null_mut(),
                                bytes.as_mut_ptr(),
                                4,
                                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                            )
                        } == 0,
                        "无法生成随机提取码"
                    );
                    code = bytes
                        .iter()
                        .map(|b| b"abcdefghijkmnpqrstuvwxyz23456789"[usize::from(*b % 32)] as char)
                        .collect()
                }
                let items = selected();
                if message(
                    &format!(
                        "确认分享选中的 {} 项？链接会自动复制到剪贴板。",
                        items.len()
                    ),
                    true,
                ) {
                    send(
                        u,
                        cmd,
                        json!({"account_id":self.account(u)?,"items":items,"period":([1,7,30,365,0][u.get_duration() as usize]),"pwd":code,"limit_one":u.get_once(),"separate":u.get_separate()}),
                    )
                }
            }
            "copy-detail" => {
                copy(&u.get_detail())?;
                feedback(u, "诊断内容已复制，请检查文件名和目录后再发送。")
            }
            "copy" | "export" => {
                let body = if p == 6 {
                    self.entries
                        .iter()
                        .map(diagnostic)
                        .collect::<Vec<_>>()
                        .join("\r\n")
                } else {
                    selected()
                        .iter()
                        .map(share_link)
                        .collect::<Vec<_>>()
                        .join("\r\n")
                };
                if cmd == "copy" {
                    copy(&body)?;
                    feedback(u, "分享链接已复制")
                } else {
                    feedback(u, export(&body)?)
                }
            }
            _ => bail!("该操作不可用"),
        }
        Ok(())
    }
}

fn main() {
    if let Err(e) = start() {
        message(&format!("{e:#}"), false);
    }
}
fn start() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--after-update") => {
            if let Some(folder) = std::env::args().nth(2).filter(|s| {
                s.strip_prefix(".native-update-")
                    .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            }) {
                let dir = std::env::current_exe()?.with_file_name(folder);
                std::thread::spawn(move || {
                    for _ in 0..60 {
                        if std::fs::remove_file(dir.join("installer.exe")).is_ok() {
                            let _ = std::fs::remove_dir(dir);
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(250))
                    }
                });
            }
        }
        Some("--api") => {
            api(&std::env::args().nth(2).unwrap_or_default());
            return Ok(());
        }
        Some("--headless") => {
            launch("IMM-Core")?;
            return Ok(());
        }
        Some("--baidu-login") => {
            launch("IMM-Login")?;
            return Ok(());
        }
        _ => {}
    }
    let Some(_single) = Instance::acquire("GUI")? else {
        for _ in 0..20 {
            if notify_gui(false) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        return Ok(());
    };
    let ui = MainWindow::new()?;
    ui.set_icons(icons());
    ui.set_version(format!("Rust   ·   V{}", version()).into());
    let weak = ui.as_weak();
    ui.on_action(move |cmd, n| {
        if let Some(u) = weak.upgrade() {
            handle(&u, |s| s.action(&u, &cmd, n))
        }
    });
    let timer = slint::Timer::default();
    let weak = ui.as_weak();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(5),
        move || {
            if let Some(u) = weak.upgrade()
                && u.get_online()
                && !u.get_busy()
            {
                send(&u, "poll", json!({}))
            }
        },
    );
    send(&ui, "status", json!({}));
    ui.show()?;
    slint::Timer::single_shot(Duration::from_millis(20), register_gui);
    slint::run_event_loop()?;
    Ok(())
}
