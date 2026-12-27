use anyhow::{Result, ensure};
use imm_pan_native::*;
use std::{
    mem::{size_of, zeroed},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{LibraryLoader::GetModuleHandleW, Registry::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};
const TRAY: u32 = WM_APP + 9;
pub fn legacy_active() -> bool {
    let username = ["LOGNAME", "USER", "LNAME", "USERNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "user".into());
    let name = username.replace(
        |c: char| !c.is_ascii_alphanumeric() && !"_.-".contains(c),
        "_",
    );
    ["GUI", "Headless"].iter().any(|kind| unsafe {
        let key = wide(&format!("Local\\IMM-Pan-Auto-{kind}-Mutex-{name}"));
        let h = windows_sys::Win32::System::Threading::OpenMutexW(0x00100000, 0, key.as_ptr());
        if h.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        CloseHandle(h);
        true
    })
}

pub fn autostart(on: bool) -> Result<()> {
    ensure!(
        std::env::var_os("IMM_NATIVE_DATA").is_none(),
        "隔离模式下未启用开机启动"
    );
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = wide("IMM-Pan-Auto-Native");
    let exe = wide(&format!(
        "\"{}\" --headless",
        std::env::current_exe()?.display()
    ));
    unsafe {
        let rc = if on {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                exe.as_ptr().cast(),
                (exe.len() * 2) as u32,
            )
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr())
        };
        ensure!(
            rc == 0 || (!on && rc == ERROR_FILE_NOT_FOUND),
            "注册开机启动失败：{rc}"
        );
    }
    Ok(())
}
fn show() {
    if !notify_gui(false) {
        let _ = launch("IMM-Pan-Auto");
    }
}
static TASKBAR: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
fn icon(window: HWND) -> NOTIFYICONDATAW {
    unsafe {
        let mut icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: TRAY,
            hIcon: LoadIconW(GetModuleHandleW(null_mut()), 1usize as _),
            ..zeroed()
        };
        if icon.hIcon.is_null() {
            icon.hIcon = LoadIconW(null_mut(), IDI_APPLICATION)
        }
        let tip = wide("IMM-Pan-Auto  ·  后台同步");
        icon.szTip[..tip.len()].copy_from_slice(&tip);
        icon
    }
}
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            n if n != 0 && TASKBAR.get() == Some(&n) => {
                Shell_NotifyIconW(NIM_ADD, &icon(hwnd));
            }
            TRAY if l as u32 == WM_LBUTTONUP => show(),
            TRAY if l as u32 == WM_RBUTTONUP => {
                let menu = CreatePopupMenu();
                let mut p = zeroed();
                GetCursorPos(&mut p);
                AppendMenuW(menu, MF_STRING, 1, wide("打开 IMM-Pan-Auto").as_ptr());
                AppendMenuW(menu, MF_STRING, 2, wide("停止后台同步并退出").as_ptr());
                SetForegroundWindow(hwnd);
                let id = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                    p.x,
                    p.y,
                    0,
                    hwnd,
                    null_mut(),
                );
                DestroyMenu(menu);
                match id {
                    1 => show(),
                    2 => {
                        notify_gui(true);
                        crate::shutdown()
                    }
                    _ => {}
                }
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
            }
            WM_DESTROY => {
                Shell_NotifyIconW(NIM_DELETE, &icon(hwnd));
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
        0
    }
}
pub struct Tray {
    hwnd: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Tray {
    pub fn new() -> Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || unsafe {
            let class = wide(&scope());
            let h = GetModuleHandleW(null_mut());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: h,
                lpszClassName: class.as_ptr(),
                ..zeroed()
            };
            RegisterClassW(&wc);
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                h,
                null_mut(),
            );
            if window.is_null() {
                return;
            }
            let _ = TASKBAR.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
            // Explorer may not yet have created the notification area at logon.
            // TaskbarCreated will register it once the shell is ready.
            Shell_NotifyIconW(NIM_ADD, &icon(window));
            let _ = tx.send(window as usize);
            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        Ok(Self {
            hwnd: rx
                .recv()
                .map_err(|_| anyhow::anyhow!("系统托盘初始化失败"))?,
            thread: Some(thread),
        })
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
