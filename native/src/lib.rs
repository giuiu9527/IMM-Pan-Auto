use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{env, path::PathBuf, ptr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LocalFree},
    Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, Cryptography::*,
        SECURITY_ATTRIBUTES,
    },
    System::Threading::CreateMutexW,
    UI::WindowsAndMessaging::*,
};

pub fn version() -> &'static str {
    include_str!("../../VERSION").trim()
}
pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub fn message(s: &str, ask: bool) -> bool {
    unsafe {
        let mut window = gui_window(false);
        let mut pid = 0;
        if !window.is_null() {
            GetWindowThreadProcessId(window, &mut pid);
            if pid != std::process::id() {
                window = ptr::null_mut();
            }
        }
        MessageBoxW(
            window,
            wide(s).as_ptr(),
            wide("IMM-Pan-Auto").as_ptr(),
            MB_SETFOREGROUND
                | if ask {
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING
                } else {
                    MB_OK | MB_ICONINFORMATION
                },
        ) == IDYES
    }
}
pub fn sibling(name: &str) -> Result<PathBuf> {
    Ok(env::current_exe()?.with_file_name(format!("{name}.exe")))
}
pub fn launch(name: &str) -> Result<std::process::Child> {
    use std::process::{Command, Stdio};
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation},
        System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
    };
    // Windows can inherit the caller's original anonymous pipes as additional
    // handles even when the child's standard streams point at NUL. An --api
    // caller must see EOF immediately, independently of the engine lifetime.
    for kind in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            let handle = GetStdHandle(kind);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
    Ok(Command::new(sibling(name)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?)
}
pub fn data_dir() -> Result<PathBuf> {
    if let Some(p) = env::var_os("IMM_NATIVE_DATA") {
        ensure!(
            PathBuf::from(&p).is_absolute(),
            "IMM_NATIVE_DATA 必须是绝对路径"
        );
        return Ok(p.into());
    }
    Ok(
        PathBuf::from(env::var_os("APPDATA").context("未找到 APPDATA")?)
            .join("IMM-Pan-Auto")
            .join("Native"),
    )
}
pub fn scope() -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    data_dir()
        .ok()
        .map(|p| p.to_string_lossy().to_lowercase())
        .hash(&mut h);
    format!("IMM-Pan-Auto-Native-{:x}", h.finish())
}
// Mark the GUI with the current profile. Development, update tests, and the
// user's normal instance can share a window title, but must not close each other.
fn gui_window(register: bool) -> windows_sys::Win32::Foundation::HWND {
    unsafe {
        let prop = wide(&scope());
        let title = wide("IMM-Pan-Auto  ·  网盘自动转存");
        let mut window = ptr::null_mut();
        loop {
            window = FindWindowExW(ptr::null_mut(), window, ptr::null(), title.as_ptr());
            if window.is_null() {
                return window;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            if register && pid == std::process::id() {
                SetPropW(window, prop.as_ptr(), pid as usize as HANDLE);
                return window;
            }
            if !register && pid != 0 && GetPropW(window, prop.as_ptr()) as usize == pid as usize {
                return window;
            }
        }
    }
}
pub fn register_gui() {
    gui_window(true);
}
pub fn notify_gui(close: bool) -> bool {
    let window = gui_window(false);
    if window.is_null() {
        return false;
    }
    unsafe {
        if close {
            return PostMessageW(window, WM_CLOSE, 0, 0) != 0;
        }
        if IsIconic(window) != 0 {
            ShowWindowAsync(window, SW_RESTORE);
        }
        SetForegroundWindow(window);
    }
    true
}
pub struct Instance(HANDLE);
impl Instance {
    pub fn acquire(kind: &str) -> Result<Option<Self>> {
        let name = wide(&format!("Local\\{}-{kind}", scope()));
        unsafe {
            let h = CreateMutexW(ptr::null(), 0, name.as_ptr());
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            ensure!(!h.is_null(), "无法创建单实例互斥锁");
            let guard = Self(h);
            Ok((!exists).then_some(guard))
        }
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

// DPAPI binds both credentials and pipe payloads to the signed-in Windows user.
pub fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    unsafe {
        let mut out = std::mem::zeroed();
        let ok = if encrypt {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        ensure!(ok != 0, "Windows 数据保护操作失败，请确认当前 Windows 用户");
        let data = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(data)
    }
}

fn pipe() -> String {
    format!(r"\\.\pipe\{}", scope())
}
pub const MAX_FRAME: usize = 16 * 1024 * 1024;
pub fn listener(first: bool) -> Result<NamedPipeServer> {
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true);
    unsafe {
        let mut sd = ptr::null_mut();
        ensure!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide("D:P(A;;GA;;;OW)").as_ptr(),
                1,
                &mut sd,
                ptr::null_mut()
            ) != 0,
            "无法限制管道权限"
        );
        let mut attr = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let server = options.create_with_security_attributes_raw(
            pipe(),
            (&mut attr as *mut SECURITY_ATTRIBUTES).cast(),
        );
        LocalFree(sd);
        Ok(server?)
    }
}
pub async fn read_frame(s: &mut (impl tokio::io::AsyncRead + Unpin)) -> Result<Value> {
    let n = s.read_u32_le().await? as usize;
    ensure!((1..=MAX_FRAME).contains(&n), "管道消息过大");
    let mut b = vec![0; n];
    s.read_exact(&mut b).await?;
    Ok(serde_json::from_slice(&protect(&b, false)?)?)
}
pub async fn write_frame(s: &mut (impl tokio::io::AsyncWrite + Unpin), v: &Value) -> Result<()> {
    let mut b = protect(&serde_json::to_vec(v)?, true)?;
    if b.len() > MAX_FRAME {
        b = protect(
            br#"{"ok":false,"error":"Result too large; narrow the selection"}"#,
            true,
        )?;
    }
    s.write_u32_le(b.len() as u32).await?;
    s.write_all(&b).await?;
    Ok(())
}
pub async fn request(cmd: &str, args: Value, start: bool) -> Result<Value> {
    let mut launched = false;
    for _ in 0..120 {
        match ClientOptions::new().open(pipe()) {
            Ok(mut c) => {
                // Never replay a command once bytes may have reached the server.
                let v = tokio::time::timeout(
                    Duration::from_secs(if cmd == "status" { 8 } else { 900 }),
                    async {
                        write_frame(&mut c, &json!({"cmd":cmd,"args":args})).await?;
                        read_frame(&mut c).await
                    },
                )
                .await
                .context("后台响应超时，请刷新核对执行结果")??;
                if v["ok"] != true {
                    bail!("{}", v["error"].as_str().unwrap_or("后台请求失败"))
                }
                return Ok(v["data"].clone());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && start && !launched => {
                launch("IMM-Core").context("请将 IMM-Core.exe 放在同一目录")?;
                launched = true;
            }
            Err(e) if e.raw_os_error() == Some(231) || launched => {}
            Err(e) => return Err(e.into()),
        }
        tokio::time::sleep(Duration::from_millis(100)).await
    }
    bail!("无法连接同步引擎")
}
pub fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}
pub fn rpc(cmd: &str, args: Value) -> Result<Value> {
    runtime()?.block_on(request(cmd, args, true))
}
pub fn api(cmd: &str) {
    let output = (|| -> Result<Value> {
        let mut input = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin().lock(), &mut input)?;
        let args = if input.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&input)?
        };
        runtime()?.block_on(request(cmd, args, cmd != "quit"))
    })();
    let failed = output.is_err();
    println!(
        "{}",
        match output {
            Ok(data) => json!({"ok":true,"data":data}),
            Err(e) => json!({"ok":false,"error":e.to_string()}),
        }
    );
    if failed {
        std::process::exit(1)
    }
}
pub fn text(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(x) => x.clone(),
        Value::Number(x) => x.to_string(),
        _ => String::new(),
    }
}
pub fn number(v: &Value, k: &str) -> i64 {
    v[k].as_i64()
        .or_else(|| v[k].as_str()?.parse().ok())
        .unwrap_or(if v[k] == true { 1 } else { 0 })
}
pub fn array(v: &Value) -> &[Value] {
    v.as_array().map(|a| a.as_slice()).unwrap_or_default()
}
