//! The only HTTP boundary. GETs may be retried; unknown write outcomes must be reconciled.
use anyhow::{Context, Result, bail, ensure};
use imm_pan_native::*;
use regex::Regex;
use reqwest::{
    Url,
    blocking::{Client, RequestBuilder},
    cookie::Jar,
};
use serde_json::{Value as V, json};
use std::{
    io::Read,
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};

const BD: &str = "https://pan.baidu.com";
const QK: &str = "https://drive-pc.quark.cn/1/clouddrive";
pub fn valid_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\\', '\0']),
        "文件名无效：{name}"
    );
    Ok(())
}
pub fn valid_dir(path: &str, q: bool) -> Result<()> {
    let path = if q { display(path) } else { path };
    ensure!(
        path.starts_with('/')
            && !path.contains(['\\', '\0'])
            && !path.split('/').any(|p| matches!(p, "." | "..")),
        "请输入以 / 开头的网盘目录"
    );
    Ok(())
}
pub fn display(path: &str) -> &str {
    path.strip_prefix("quark://")
        .and_then(|p| p.split_once('|'))
        .map_or(path, |(_, p)| p)
}
pub fn join(path: &str, name: &str) -> String {
    format!("{}/{name}", path.trim_end_matches('/'))
}
pub fn name(f: &V) -> String {
    text(f, "server_filename")
}
pub fn folder(f: &V) -> bool {
    number(f, "isdir") != 0
}
pub fn id(f: &V) -> String {
    text(f, "fs_id")
}
pub fn pick(x: &V, keys: &[&str]) -> String {
    keys.iter()
        .map(|k| text(x, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}
fn capture(s: &str, p: &str) -> String {
    Regex::new(p)
        .unwrap()
        .captures(s)
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}
pub fn parse_link(s: &str, q: bool) -> Result<(String, String)> {
    let code = capture(s, r"(?:pwd=|passcode=|提取码[:：]?\s*)([a-zA-Z0-9]+)");
    let key = if q {
        capture(s, r"pan\.quark\.cn/s/([a-zA-Z0-9_-]+)")
    } else {
        capture(
            s,
            r"pan\.baidu\.com/(?:s/1?|share/init\?surl=)([a-zA-Z0-9_-]+)",
        )
    };
    ensure!(!key.is_empty(), "分享链接和所选网盘不匹配");
    Ok((key, code))
}
fn transport(e: reqwest::Error) -> anyhow::Error {
    if e.is_timeout() {
        anyhow::anyhow!("请求超时")
    } else {
        anyhow::anyhow!("{}", e.without_url())
    }
}
fn response(r: RequestBuilder) -> Result<Vec<u8>> {
    let mut b = vec![];
    r.send()
        .and_then(|r| r.error_for_status())
        .map_err(transport)?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut b)?;
    ensure!(b.len() <= 16 * 1024 * 1024, "单页响应过大");
    Ok(b)
}
fn checked(d: V, q: bool, op: &str) -> Result<V> {
    let code = if q {
        number(&d, "code")
    } else {
        number(&d, "errno")
    };
    let ok = if q {
        d.is_object()
            && (d["code"].is_number() || d["code"] == "0" || d["status"] == 200)
            && matches!(number(&d, "status"), 0 | 200)
    } else {
        d["errno"].is_number() || d["errno"] == "0"
    };
    if !ok || code != 0 {
        let reason = match code {
            -4 | -6 => "登录已失效，请重新登录",
            -9 if op.starts_with("/share/") => "分享授权已过期或提取码无效",
            -9 => "目录不存在",
            -8 => "同名文件已存在",
            31034 => "操作频繁，请稍后重试",
            -1 => "分享失效或已取消",
            0 => "未收到有效的网盘响应",
            _ => "网盘操作失败",
        };
        bail!(
            "{op}：{reason}（{code}）{}",
            pick(&d, &["show_msg", "err_msg", "message", "errmsg", "msg"])
        )
    }
    Ok(d)
}
pub struct Drive {
    pub q: bool,
    pub username: String,
    token: String,
    client: Client,
    jar: Arc<Jar>,
    base: String,
}
impl Drive {
    pub fn connect(provider: &str, cookies: &V) -> Result<Self> {
        ensure!(matches!(provider, "baidu" | "quark"), "未知网盘");
        let q = provider == "quark";
        let jar = Arc::new(Jar::default());
        let domain = if q { "quark.cn" } else { "baidu.com" };
        let base = if q { QK } else { BD };
        let url = Url::parse(base)?;
        for (key, val) in cookies.as_object().context("Cookie 格式无效")? {
            // BDCLND is specific to one share. Never replay a previous browser
            // session's grant alongside the server's fresh share/verify cookie.
            if !q && key.eq_ignore_ascii_case("BDCLND") {
                continue;
            }
            let value = val.as_str().unwrap_or_default();
            if !key.contains([';', '=', '\r', '\n']) && !value.contains([';', '\r', '\n']) {
                jar.add_cookie_str(
                    &format!("{key}={value}; Domain=.{domain}; Path=/; Secure"),
                    &url,
                );
            }
        }
        let client=Client::builder().cookie_provider(jar.clone())
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36")
            .connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(25)).pool_max_idle_per_host(2).build()?;
        let mut s = Self {
            q,
            username: String::new(),
            token: String::new(),
            client,
            jar,
            base: base.into(),
        };
        if q {
            for op in ["https://pan.quark.cn/account/info", "/member"] {
                if let Ok(d) = s.get(op, json!({})) {
                    for v in [&d["data"], &d["result"], &d] {
                        s.username = pick(
                            v,
                            &[
                                "nickname",
                                "nick_name",
                                "username",
                                "user_name",
                                "mobile",
                                "user_id",
                                "uid",
                            ],
                        );
                        if !s.username.is_empty() {
                            break;
                        }
                    }
                }
                if !s.username.is_empty() {
                    break;
                }
            }
            if s.username.is_empty() {
                s.list("/")?;
                s.username = "夸克账号".into()
            }
        } else {
            let d = s.get(
                "/api/gettemplatevariable",
                json!({"fields":"[\"bdstoken\",\"username\",\"loginstate\"]"}),
            )?;
            s.token = text(&d["result"], "bdstoken");
            s.username = text(&d["result"], "username");
            ensure!(
                !s.token.is_empty() && !s.username.is_empty(),
                "登录未完成或已失效"
            )
        }
        Ok(s)
    }
    pub fn raw(&self, op: &str, mut p: V, body: Option<V>, referer: &str) -> Result<V> {
        let url = if op == "https://pan.quark.cn/account/info" {
            op.into()
        } else {
            format!("{}{op}", self.base)
        };
        let common = if self.q {
            json!({"pr":"ucpro","fr":"pc","uc_param_str":""})
        } else if op == "/share/list" {
            json!({"channel":"chunlei","web":1,"clienttype":0,"app_id":250528})
        } else {
            json!({"channel":"chunlei","web":1,"clienttype":0,"app_id":250528,"json":1,"bdstoken":self.token})
        };
        p.as_object_mut()
            .unwrap()
            .extend(common.as_object().unwrap().clone());
        let referer = if self.q {
            "https://pan.quark.cn/"
        } else {
            referer
        };
        for attempt in 0..3 {
            crate::checkpoint()?;
            let r = match &body {
                None => self.client.get(&url),
                Some(data) if self.q => self.client.post(&url).json(data),
                Some(data) => self.client.post(&url).form(data),
            }
            .query(&p)
            .header("Referer", referer);
            let r = if self.q {
                r.header("Origin", "https://pan.quark.cn")
            } else {
                r
            };
            let r = if op.ends_with("transfer") {
                r.timeout(Duration::from_secs(90))
            } else {
                r
            };
            match response(r).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?)) {
                Ok(v) => return Ok(v),
                Err(_) if body.is_none() && attempt < 2 => {
                    sleep(Duration::from_millis(900 * (attempt + 1)))
                }
                Err(e) => bail!("{op}：{e}"),
            }
        }
        unreachable!()
    }
    pub fn get(&self, op: &str, p: V) -> Result<V> {
        checked(self.raw(op, p, None, "https://pan.baidu.com/")?, self.q, op)
    }
    pub fn post(&self, op: &str, p: V, body: V) -> Result<V> {
        checked(
            self.raw(op, p, Some(body), "https://pan.baidu.com/disk/home")?,
            self.q,
            op,
        )
    }
    pub fn baidu(&self) -> Result<()> {
        ensure!(!self.q, "该功能仅支持百度网盘");
        Ok(())
    }
    fn q_children(&self, fid: &str, path: &str) -> Result<Vec<V>> {
        let mut out = Vec::new();
        for page in 1..=50 {
            let d=self.get("/file/sort",json!({"pdir_fid":fid,"_page":page,"_size":200,"_fetch_total":1,"_fetch_sub_dirs":0,"_sort":"file_type:asc,updated_at:desc"}))?;
            let items = d["data"]["list"]
                .as_array()
                .or_else(|| d["list"].as_array())
                .context("夸克目录响应异常")?;
            for item in items {
                let mut f = quark_item(item)?;
                let display = join(path, &name(&f));
                let id = id(&f);
                f["path"] = if folder(&f) {
                    json!(format!("quark://{id}|{display}"))
                } else {
                    json!(id)
                };
                f["display_path"] = json!(display);
                out.push(f);
            }
            if items.len() < 200 {
                return Ok(out);
            }
        }
        bail!("夸克目录超出分页上限")
    }
    fn q_resolve(&self, path: &str, create: bool) -> Result<String> {
        if let Some(fid) = path
            .strip_prefix("quark://")
            .and_then(|v| v.split_once('|'))
            .map(|p| p.0)
        {
            ensure!(!fid.is_empty(), "无效目录");
            return Ok(fid.into());
        }
        let mut fid = "0".to_string();
        for part in path.split('/').filter(|v| !v.is_empty()) {
            let children = self.q_children(&fid, "/")?;
            if let Some(f) = children.iter().find(|f| folder(f) && name(f) == part) {
                fid = id(f)
            } else if create {
                let d = self.post(
                    "/file",
                    json!({}),
                    json!({"pdir_fid":fid,"file_name":part,"dir_path":"","dir_init_lock":false}),
                )?;
                fid = text(&d["data"], "fid");
                ensure!(!fid.is_empty(), "夸克创建目录后未返回 fid");
            } else {
                bail!("目录不存在：{part}")
            }
        }
        Ok(fid)
    }
    pub fn list(&self, path: &str) -> Result<Vec<V>> {
        valid_dir(path, self.q)?;
        if self.q {
            return self.q_children(&self.q_resolve(path, false)?, display(path));
        }
        let mut out = vec![];
        for page in 1..=50 {
            let d = self.get(
                "/api/list",
                json!({"dir":path,"order":"name","desc":0,"num":1000,"page":page}),
            )?;
            let items = d["list"].as_array().context("未返回目录列表")?;
            for f in items {
                out.push(item(f)?)
            }
            if items.len() < 1000 {
                return Ok(out);
            }
        }
        bail!("目录超过分页上限，停止处理：{path}")
    }
    pub fn exists(&self, path: &str) -> Result<bool> {
        self.baidu()?;
        valid_dir(path, false)?;
        if path == "/" {
            return Ok(true);
        }
        let d = self.raw(
            "/api/list",
            json!({"dir":path,"num":1,"page":1}),
            None,
            "https://pan.baidu.com/",
        )?;
        if number(&d, "errno") == -9 {
            return Ok(false);
        }
        checked(d, false, "检查目录")?;
        Ok(true)
    }
    pub fn ensure(&self, path: &str) -> Result<String> {
        valid_dir(path, self.q)?;
        if self.q {
            return self.q_resolve(path, true);
        }
        let path = if path == "/" {
            "/"
        } else {
            path.trim_end_matches('/')
        };
        if !self.exists(path)? {
            let d = self.raw(
                "/api/create",
                json!({"a":"commit"}),
                Some(json!({"path":path,"isdir":1,"rtype":0,"block_list":"[]"})),
                "https://pan.baidu.com/",
            )?;
            if number(&d, "errno") != -8 {
                checked(d, false, "创建目录")?;
            } else {
                ensure!(self.exists(path)?, "目标路径已被占用")
            }
        }
        Ok(path.to_string())
    }
    pub fn wait(&self, d: V) -> Result<V> {
        let task = if self.q {
            text(&d["data"], "task_id")
        } else {
            text(&d, "taskid")
        };
        if task.is_empty() || task == "0" {
            return Ok(d);
        }
        let start = Instant::now();
        for i in 0..150 {
            if start.elapsed().as_secs() > 120 {
                break;
            }
            sleep(Duration::from_millis(800));
            if self.q {
                let v = self.get("/task", json!({"task_id":task,"retry_index":i}))?;
                if number(&v["data"], "status") == 2 {
                    return Ok(d);
                }
            } else {
                let v = self.get("/share/taskquery", json!({"taskid":task}))?;
                if v["status"] == "success" {
                    return Ok(d);
                }
                if v["status"] == "failed" {
                    bail!("异步文件操作失败：{}", pick(&v, &["errno", "error_code"]))
                }
            }
        }
        bail!("网盘任务超时，请核对实际结果")
    }
    pub fn manage(&self, op: &str, paths: &[String], dest: &str) -> Result<V> {
        ensure!(!paths.is_empty(), "未选择文件");
        if self.q {
            ensure!(op == "delete", "夸克不支持该操作");
            let ids = paths
                .iter()
                .map(|p| {
                    p.strip_prefix("quark://")
                        .and_then(|s| s.split_once('|'))
                        .map_or(p.as_str(), |x| x.0)
                })
                .collect::<Vec<_>>();
            ensure!(
                ids.iter()
                    .all(|x| !x.is_empty() && *x != "0" && !x.contains('/')),
                "文件 ID 无效"
            );
            self.wait(self.post(
                "/file/delete",
                json!({}),
                json!({"action_type":2,"filelist":ids,"exclude_fids":[]}),
            )?)?;
            return Ok(json!({"errno":0}));
        }
        let mut files = vec![];
        for p in paths {
            valid_dir(p, false)?;
            let base = p.rsplit('/').next().unwrap_or_default();
            valid_name(base)?;
            files.push(match op {
                "rename" => {
                    valid_name(dest)?;
                    json!({"path":p,"newname":dest})
                }
                "copy" | "move" => {
                    valid_dir(dest, false)?;
                    json!({"path":p,"dest":dest,"newname":base})
                }
                "delete" => json!(p),
                _ => bail!("未知文件操作"),
            });
        }
        self.file_manager(op, files)
    }
    // Rename as part of the move. Retrying a half-finished directory merge
    // must never apply a prefix or suffix a second time in the staging area.
    pub fn move_as(&self, files: &[(String, String)], dest: &str) -> Result<()> {
        self.baidu()?;
        valid_dir(dest, false)?;
        let mut items = Vec::with_capacity(files.len());
        for (path, new) in files {
            valid_dir(path, false)?;
            valid_name(new)?;
            items.push(json!({"path":path,"dest":dest,"newname":new}));
        }
        self.file_manager("move", items)?;
        Ok(())
    }
    fn file_manager(&self, op: &str, files: Vec<V>) -> Result<V> {
        let d = self.post(
            "/api/filemanager",
            json!({"opera":op,"async":2,"onnest":"fail"}),
            json!({"filelist":json!(files).to_string()}),
        )?;
        self.wait(d)
    }
    pub fn rename(&self, f: &V, new: &str) -> Result<()> {
        valid_name(new)?;
        if self.q {
            self.wait(self.post(
                "/file/rename",
                json!({}),
                json!({"fid":id(f),"file_name":new}),
            )?)?;
        } else {
            self.manage("rename", &[text(f, "path")], new)?;
        }
        Ok(())
    }
    pub fn create_exclusive(&self, path: &str) -> Result<String> {
        self.baidu()?;
        valid_dir(path, false)?;
        let res = self.post(
            "/api/create",
            json!({"a":"commit"}),
            json!({"path":path,"isdir":1,"rtype":0,"block_list":"[]"}),
        )?;
        let fid = id(&res);
        ensure!(
            !fid.is_empty() && fid != "0",
            "中转目录缺少标识，已停止操作：{path}"
        );
        Ok(fid)
    }
    pub fn open_share(&self, link: &str, pwd: &str) -> Result<V> {
        let (key, inline) = parse_link(link, self.q)?;
        let pwd = if pwd.is_empty() { inline.as_str() } else { pwd };
        if self.q {
            let d = self.post(
                "/share/sharepage/token",
                json!({}),
                json!({"pwd_id":key,"passcode":pwd}),
            )?;
            let stoken = text(&d["data"], "stoken");
            ensure!(!stoken.is_empty(), "夸克分享不可用");
            return Ok(json!({"shareid":key,"stoken":stoken}));
        }
        let referer = format!("{BD}/s/1{key}");
        if !pwd.is_empty() {
            let d = checked(
                self.raw(
                    "/share/verify",
                    json!({"surl":key,"t":now()*1000}),
                    Some(json!({"pwd":pwd,"vcode":"","vcode_str":""})),
                    &referer,
                )?,
                false,
                "提取码校验",
            )?;
            let sk = text(&d, "randsk");
            use reqwest::cookie::CookieStore;
            let has_grant = self
                .jar
                .cookies(&Url::parse(&referer)?)
                .and_then(|h| {
                    h.to_str()
                        .ok()
                        .map(|s| s.split(';').any(|p| p.trim().starts_with("BDCLND=")))
                })
                .unwrap_or(false);
            if !sk.is_empty() && !has_grant {
                let encoded = sk
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
                            (b as char).to_string()
                        } else {
                            format!("%{b:02X}")
                        }
                    })
                    .collect::<String>();
                self.jar.add_cookie_str(
                    &format!("BDCLND={encoded}; Domain=.baidu.com; Path=/; Secure"),
                    &Url::parse(BD)?,
                );
            }
        }
        let html =
            String::from_utf8_lossy(&response(self.client.get(&referer).header("Referer", BD))?)
                .into_owned();
        let sid = capture(&html, r#""shareid"\s*:\s*"?(\d+)"#);
        let mut uk = capture(&html, r#""share_uk"\s*:\s*"?(\d+)"#);
        if uk.is_empty() {
            uk = capture(&html, r#""uk"\s*:\s*"?(\d+)"#)
        }
        ensure!(
            !sid.is_empty() && !uk.is_empty(),
            "分享链接失效、提取码有误或页面格式已变"
        );
        Ok(json!({"shareid":sid,"uk":uk,"ref":referer}))
    }
    pub fn share_page(&self, m: &V, path: &str, page: usize) -> Result<(Vec<V>, bool)> {
        let d = if self.q {
            self.get("/share/sharepage/detail",json!({"pwd_id":m["shareid"],"stoken":m["stoken"],"pdir_fid":"0","_page":page,"_size":200,"_fetch_total":1,"_sort":"file_type:asc,updated_at:desc","force":0}))?["data"].take()
        } else {
            let mut p = json!({"uk":m["uk"],"shareid":m["shareid"],"order":"name","desc":0,"page":page,"num":1000,"showempty":0,"root":i32::from(path.is_empty())});
            if !path.is_empty() {
                p["dir"] = json!(path)
            }
            self.get("/share/list", p)?
        };
        let items = d["list"].as_array().context("分享目录格式有误")?;
        let files = items
            .iter()
            .map(|x| if self.q { quark_item(x) } else { item(x) })
            .collect::<Result<_>>()?;
        Ok((files, items.len() >= if self.q { 200 } else { 1000 }))
    }
    pub fn save(&self, m: &V, files: &[V], dest: &str) -> Result<()> {
        if self.q {
            let d=self.post("/share/sharepage/save",json!({}),json!({"fid_list":files.iter().map(id).collect::<Vec<_>>(),
                "fid_token_list":files.iter().map(|f|text(f,"share_fid_token")).collect::<Vec<_>>(),"to_pdir_fid":dest,
                "pwd_id":m["shareid"],"stoken":m["stoken"],"pdir_fid":"0","pdir_save_all":false,"exclude_fids":[],"scene":"link"}))?;
            self.wait(d)?;
        } else {
            let ids = files
                .iter()
                .map(|f| id(f).parse::<u64>())
                .collect::<Result<Vec<_>, _>>()?;
            let d = self.raw(
                "/share/transfer",
                json!({"shareid":m["shareid"],"from":m["uk"]}),
                Some(json!({"fsidlist":json!(ids).to_string(),"path":dest})),
                &text(m, "ref"),
            )?;
            let failures = array(&d["info"])
                .iter()
                .filter(|i| number(i, "errno") != 0)
                .take(5)
                .map(|f| format!("{}：{}", text(f, "fsid"), number(f, "errno")))
                .collect::<Vec<_>>();
            ensure!(
                failures.is_empty(),
                "百度部分转存失败：{}",
                failures.join("、")
            );
            checked(d, false, "百度转存")?;
        }
        Ok(())
    }
}
fn quark_item(f: &V) -> Result<V> {
    let id = pick(f, &["fid", "file_id", "id"]);
    let name = pick(f, &["file_name", "name", "title"]);
    valid_name(&name)?;
    ensure!(!id.is_empty(), "缺少文件 ID");
    Ok(
        json!({"server_filename":name,"fs_id":id,"fid":id,"size":number(f,"size"),"provider":"quark",
        "isdir":i32::from(f["file_type"]==0||number(f,"dir")!=0||folder(f)),"share_fid_token":text(f,"share_fid_token")}),
    )
}
pub fn item(f: &V) -> Result<V> {
    let fid = pick(f, &["fs_id", "fsid", "fid"])
        .parse::<u64>()
        .context("文件 ID 无效")?;
    let name = pick(f, &["server_filename", "filename", "name"]);
    valid_name(&name)?;
    Ok(
        json!({"server_filename":name,"fs_id":fid,"size":number(f,"size"),"isdir":i32::from(folder(f)),"path":text(f,"path")}),
    )
}

#[cfg(test)]
impl Drive {
    pub fn mock(url: String) -> Self {
        Self {
            base: url,
            q: false,
            username: "test".into(),
            token: String::new(),
            client: Client::builder().no_proxy().build().unwrap(),
            jar: Default::default(),
        }
    }
}
