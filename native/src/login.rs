#![windows_subsystem = "windows"]
use anyhow::Result;
use imm_pan_native::*;
use serde_json::json;
use std::time::{Duration, Instant};
use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    window::WindowBuilder,
};

fn run() -> Result<()> {
    let Some(_lock) = Instance::acquire("Login")? else {
        return Ok(());
    };
    let events = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("登录百度网盘  ·  验证通过后自动关闭")
        .with_inner_size(tao::dpi::LogicalSize::new(960., 700.))
        .build(&events)?;
    let web = wry::WebViewBuilder::new()
        .with_url("https://pan.baidu.com/")
        .with_incognito(true)
        .with_navigation_handler(|s| {
            reqwest::Url::parse(&s).is_ok_and(|url| {
                url.scheme() == "https"
                    && url
                        .host_str()
                        .is_some_and(|h| h == "baidu.com" || h.ends_with(".baidu.com"))
            })
        })
        .build(&window)?;
    let mut next = Instant::now() + Duration::from_secs(2);
    let mut pending = false;
    let (send, receive) = std::sync::mpsc::channel();
    events.run(move |event, _, control| {
        *control = ControlFlow::WaitUntil(next);
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *control = ControlFlow::Exit,
            Event::MainEventsCleared if Instant::now() >= next => {
                next = Instant::now() + Duration::from_secs(2);
                if let Ok(ok) = receive.try_recv() {
                    if ok {
                        *control = ControlFlow::Exit;
                        return;
                    }
                    pending = false;
                    window.set_title("还未验证成功，请完成登录或检查网络");
                    next = Instant::now() + Duration::from_secs(5);
                }
                if !pending && let Ok(list) = web.cookies_for_url("https://pan.baidu.com/") {
                    let mut cookies = json!({});
                    for c in list {
                        cookies[c.name()] = json!(c.value())
                    }
                    if cookies["BDUSS"].is_string() {
                        pending = true;
                        let tx = send.clone();
                        std::thread::spawn(move || {
                            let result =
                                rpc("add_account", json!({"provider":"baidu","cookies":cookies}));
                            let _ = tx.send(result.is_ok());
                        });
                    }
                }
            }
            _ => {}
        }
    })
}
fn main() {
    if let Err(e) = run() {
        message(
            &format!("无法打开百度登录窗口，请检查 Microsoft Edge WebView2 运行时。\n{e}"),
            false,
        );
    }
}
