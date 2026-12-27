#![windows_subsystem = "windows"]
//! Only accept a complete four-binary native package on the shared update channel.
use anyhow::{Context, Result, bail, ensure};
use imm_pan_native::*;
use reqwest::{Url, blocking::Client};
use serde_json::{Value as V, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Seek, Write},
    path::Path,
    process::Command,
    time::Duration,
};

const URL: &str = "https://1836258598.cdn.123clouddisk.com/1836258598/IMM-%E8%BD%AF%E4%BB%B6/IMM-Pan-Auto/update.json";
const FILES: [&str; 4] = [
    "IMM-Pan-Auto.exe",
    "IMM-Core.exe",
    "IMM-Login.exe",
    "update.exe",
];
fn validate(url: &str) -> Result<()> {
    let u = Url::parse(url)?;
    ensure!(
        u.scheme() == "https"
            || (u.scheme() == "http"
                && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
        "更新链接必须使用 HTTPS"
    );
    Ok(())
}
fn numbers(v: &str) -> Result<Vec<u32>> {
    let mut n = v
        .trim()
        .trim_start_matches(['V', 'v'])
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(
        (2..=4).contains(&n.len()) && n.iter().all(|x| *x <= 65535),
        "无效版本号"
    );
    n.resize(4, 0);
    Ok(n)
}
fn file_version(path: &Path) -> Result<Vec<u32>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::*;
    let w = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<u16>>();
    unsafe {
        let len = GetFileVersionInfoSizeW(w.as_ptr(), std::ptr::null_mut());
        ensure!(
            len > 0 && len < 1048576,
            "组件缺少版本信息：{}",
            path.display()
        );
        let mut buffer = vec![0u8; len as usize];
        ensure!(
            GetFileVersionInfoW(w.as_ptr(), 0, len, buffer.as_mut_ptr().cast()) != 0,
            "组件版本读取失败"
        );
        let mut info = std::ptr::null_mut();
        let mut size = 0;
        ensure!(
            VerQueryValueW(
                buffer.as_ptr().cast(),
                wide("\\").as_ptr(),
                &mut info,
                &mut size
            ) != 0
                && !info.is_null()
                && size as usize >= std::mem::size_of::<VS_FIXEDFILEINFO>(),
            "组件格式异常"
        );
        let info = info.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        let hi = info.dwFileVersionMS;
        let lo = info.dwFileVersionLS;
        Ok(vec![hi >> 16, hi & 65535, lo >> 16, lo & 65535])
    }
}
fn extract<R: Read + Seek>(reader: R, dir: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(reader)?;
    let mut copied = vec![];
    for i in 0..archive.len() {
        let f = archive.by_index(i)?;
        let path = f.enclosed_name().context("压缩包路径不安全")?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if !FILES.contains(&name) {
            continue;
        }
        ensure!(
            !copied.iter().any(|v| v == name) && f.is_file() && f.size() < 128 * 1024 * 1024,
            "更新包文件异常"
        );
        let mut dst = File::create_new(dir.join(name))?;
        let size = f.size();
        let n = std::io::copy(&mut f.take(size + 1), &mut dst)?;
        ensure!(n == size && n > 0, "更新组件不完整");
        dst.sync_all()?;
        copied.push(name.to_string());
    }
    ensure!(
        copied.len() == FILES.len(),
        "该版本不是完整的 Rust 包，已保留当前版本。"
    );
    Ok(())
}
fn install(home: &Path, stage: &Path) -> Result<()> {
    let backup = stage.join("previous");
    fs::create_dir(&backup)?;
    let mut old = vec![];
    let changed = (|| -> Result<()> {
        for filename in FILES {
            fs::rename(home.join(filename), backup.join(filename))
                .with_context(|| format!("请关闭占用 {filename} 的程序后重试"))?;
            old.push(filename);
            fs::rename(stage.join(filename), home.join(filename))?;
        }
        Command::new(home.join(FILES[0]))
            .arg("--after-update")
            .arg(stage.file_name().context("更新目录无效")?)
            .spawn()?;
        Ok(())
    })();
    if let Err(e) = changed {
        for filename in old.into_iter().rev() {
            fs::rename(backup.join(filename), home.join(filename))
                .with_context(|| format!("回滚未完成，备份位于 {}", backup.display()))?;
        }
        return Err(e);
    }
    fs::remove_dir_all(backup)?;
    Ok(())
}
fn update() -> Result<()> {
    let Some(_lock) = Instance::acquire("Update")? else {
        return Ok(());
    };
    let url = std::env::var("IMM_PAN_AUTO_UPDATE_BASE")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.ends_with(".json") {
                s
            } else {
                format!("{}/update.json", s.trim_end_matches('/'))
            }
        })
        .unwrap_or_else(|| URL.to_string());
    validate(&url)?;
    let http = Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() >= 6 || validate(a.url().as_str()).is_err() {
                a.stop()
            } else {
                a.follow()
            }
        }))
        .build()?;
    let data: V =
        serde_json::from_reader(http.get(url).send()?.error_for_status()?.take(256 * 1024))?;
    let remote = text(&data, "version");
    let archive = text(&data, "archive_url");
    let checksum = text(&data, "checksum_url");
    ensure!(
        !remote.is_empty() && !archive.is_empty() && !checksum.is_empty(),
        "更新清单缺少版本、安装包或校验文件地址"
    );
    validate(&archive)?;
    validate(&checksum)?;
    let home = std::env::current_exe()?.parent().unwrap().to_path_buf();
    let current = file_version(&home.join(FILES[0])).unwrap_or(numbers(version())?);
    let expected = numbers(&remote)?;
    if expected <= current {
        message(&format!("当前版本 {}，没有可用更新。", version()), false);
        return Ok(());
    }
    if !message(
        &format!(
            "当前版本 {}.{}.{}，发现新版本 {remote}。校验完成后将关闭主窗口并停止同步，安装后自动重启。继续？\n{}",
            current[0],
            current[1],
            current[2],
            text(&data, "notes")
        ),
        true,
    ) {
        return Ok(());
    }
    let mut check = String::new();
    http.get(checksum)
        .send()?
        .error_for_status()?
        .take(4096)
        .read_to_string(&mut check)?;
    let hash = check.split_whitespace().next().context("校验值为空")?;
    let stage = home.join(format!(
        ".native-update-{}",
        chrono::Utc::now().timestamp_micros()
    ));
    fs::create_dir(&stage)?;
    let result = (|| -> Result<()> {
        let mut file = File::options()
            .create_new(true)
            .write(true)
            .read(true)
            .open(stage.join("package.zip"))?;
        let mut stream = http
            .get(archive)
            .timeout(Duration::from_secs(240))
            .send()?
            .error_for_status()?
            .take(256 * 1024 * 1024);
        let mut hasher = Sha256::new();
        let mut buf = [0; 65536];
        loop {
            let n = stream.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])?;
        }
        ensure!(
            hash.eq_ignore_ascii_case(&format!("{:x}", hasher.finalize())),
            "安装包 SHA-256 校验失败"
        );
        file.rewind()?;
        extract(file, &stage)?;
        for name in FILES {
            ensure!(
                file_version(&stage.join(name))? == expected,
                "组件 {name} 版本和清单 {remote} 不一致，已取消更新"
            );
        }
        let _login = Instance::acquire("Login")?.context("请先关闭登录窗口")?;
        let helper = stage.join("installer.exe");
        fs::copy(std::env::current_exe()?, &helper)?;
        let runtime = runtime()?;
        if Instance::acquire("Core")?.is_none() {
            runtime.block_on(request("prepare_update", json!({}), false))?;
        }
        notify_gui(true);
        // Windows allows a running executable to be renamed, but not overwritten.
        // Install from a separate copy after this process has exited.
        Command::new(helper).arg("--install").spawn()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    result
}
fn finish() -> Result<()> {
    let exe = std::env::current_exe()?;
    let stage = exe.parent().unwrap();
    let home = stage.parent().context("安装位置无效")?;
    ensure!(
        exe.file_name().is_some_and(|n| n == "installer.exe")
            && stage
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(".native-update-")),
        "安装位置无效"
    );
    for _ in 0..100 {
        if let (Some(_updater), Some(_gui), Some(_core), Some(_login)) = (
            Instance::acquire("Update")?,
            Instance::acquire("GUI")?,
            Instance::acquire("Core")?,
            Instance::acquire("Login")?,
        ) {
            drop(_gui);
            drop(_core);
            install(home, stage)?;
            let _ = fs::remove_file(stage.join("package.zip"));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250))
    }
    bail!("请先关闭主窗口和登录窗口，再重新检查更新")
}
fn main() {
    let result = if std::env::args().nth(1).as_deref() == Some("--install") {
        finish()
    } else {
        update()
    };
    if let Err(e) = result {
        message(&format!("更新未完成：{e:#}"), false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_manifest_and_local_override() {
        assert!(validate(URL).is_ok());
        assert!(validate("http://127.0.0.1:8765/update.json").is_ok());
        assert!(validate("http://example.com/file.zip").is_err());
        assert!(numbers("v3.0.11").unwrap() > numbers("3.0.9").unwrap());
        assert!(numbers("3.0.xxx").is_err());
    }
    #[test]
    fn rejects_wrong_package_or_duplicate_entries() -> Result<()> {
        for count in [2, 4, 5] {
            let stage = tempfile::tempdir()?;
            let reader = std::io::Cursor::new(vec![]);
            let mut out = zip::ZipWriter::new(reader);
            for i in 0..count {
                out.start_file(
                    format!("bin{i}/{}", FILES[i % 4]),
                    zip::write::SimpleFileOptions::default(),
                )?;
                out.write_all(b"fixture")?;
            }
            assert_eq!(extract(out.finish()?, stage.path()).is_ok(), count == 4)
        }
        Ok(())
    }
    #[test]
    fn rollback_missing_file() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stage = root.path().join("staging");
        fs::create_dir(&stage)?;
        for f in FILES {
            fs::write(root.path().join(f), b"old")?;
        }
        fs::write(stage.join(FILES[0]), b"updated")?;
        assert!(install(root.path(), &stage).is_err());
        for f in FILES {
            assert_eq!(fs::read(root.path().join(f))?, b"old");
        }
        Ok(())
    }
}
