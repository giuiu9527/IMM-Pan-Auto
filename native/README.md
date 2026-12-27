# IMM-Pan-Auto · Rust 版（Windows x64）

将 `IMM-Pan-Auto-v<版本>-portable.zip` 完整解压到可写目录，双击 `IMM-Pan-Auto.exe`。四个程序需要放在一起。正式包静态链接 MSVC 运行库，无需安装 Python、Rust 或 Qt。百度网页登录需要 [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)。

## 从旧版切换

1. 等转存完成后再更新。Python 版 3.0.10 / 3.0.11 可在底部状态栏点击「检查更新」；Rust 预览版从「账号与设置 → 检查更新」进入。更新器会退出旧程序、安装并重启。如果手动解压，请先在旧版托盘菜单中退出。旧版的开机启动项建议在切换前关闭。
2. 第一次启动时，新版只读打开 `%APPDATA%\IMM-Pan-Auto\imm_pan_auto.db`，将账号、任务、去重记录、规则、分享码和最近的运行记录导入 `%APPDATA%\IMM-Pan-Auto\Native\native.db`。**从 Python 版导入的任务全部暂停**。两个数据库此后独立，旧版后续的修改不会自动合并。已用过 Rust 预览版的用户沿用现有 `native.db`，保留任务开关。
3. 先在「同步概览」编辑一个任务，核对账号和保存位置。分享任务可以点「检查已保存链接」，只读检查首批目录。点「同步」只执行一次；点「启用」才会按频率执行。检测到旧版主窗口或后台仍在运行时，新版会阻止任务开始。
4. 关闭主窗口会退出界面进程。`IMM-Core.exe` 留在托盘，继续执行已启用的任务。单击托盘图标重新打开窗口；右键选择「停止后台同步并退出」可完全退出。开机启动在「账号与设置」里单独开启，启动的是后台。
5. 要退回旧版，请先停止新版后台并关闭新版的开机启动。两个版本访问的是同一个真实网盘；已完成的移动、删除、改名等操作不会随版本切换回滚。

首次打开时如没有旧库，可在「账号与设置」使用百度网页登录，或者添加百度、夸克的 Cookie。账号 Cookie 通过当前 Windows 用户的 DPAPI 加密。分享链接、提取码、文件名和导出的文本仍属于敏感数据，请勿公开数据库或导出目录。

## 运行和功能边界

- 百度分享递归扫描，按文件增量转存；大批次分组处理。写请求超时后，先核对目标里真正出现的文件。已有同名文件保留。分享目录上限为 400 个子目录。
- 百度好友和群支持手动转存、定时同步和选择消息内子文件夹。消息列表读取最近 50 条，选定文件夹会检查深层新增，限制为 800 次目录读取和 8000 项。百度可能整条消息一起转存，因此中转过程会临时占用额外网盘空间。中途断开后，已确认的中转批次可在下一次执行时继续合并。
- 广告词和改名规则在对应页面点「保存全局规则」后生效。自动同步按新规则处理新内容，消息任务只跳过广告。**已有内容须在「广告清理」里扫描、勾选并确认**，修改词表不会自动删除历史文件。改名正则使用 Rust `regex`，不支持 Python 的环视等全部语法。
- 夸克使用 Cookie 登录，处理分享根目录的条目，不递归检测已转存文件夹内部的新增；真实夸克账号的端到端流程仍待验证。好友群、创建和管理分享、广告插入仅支持百度。
- 通过「账号与设置 → 检查更新」读取 123 云盘清单。更新器校验 SHA-256、四个组件及其版本，拒绝旧版 Python 包。检查更新前请关闭登录窗口，并等同步队列完成。

## 开发与验证

在项目根目录运行，需 Windows x64、Rust MSVC、Visual Studio C++ 构建工具和 Windows SDK。打包脚本使用仓库根目录的版本文件和应用图标。

```powershell
Push-Location native
cargo fmt --all --check
cargo clippy --release --locked --all-targets -- -D warnings
Pop-Location
.\ci\win\package.ps1
```

打包脚本在 `native` 下运行 Cargo，加载 `.cargo/config.toml`，执行 Rust 测试、构建并检查版本。输出 `dist\IMM-Pan-Auto-v<版本>-portable\`、同名 ZIP 和 `.sha256`，不覆盖同版本产物。发布流程见 [在线更新说明](../docs/UPDATE.md)。

下列测试使用临时数据目录，需要 Python、Pillow 和 psutil。界面测试会打开测试窗口，截图模式会短暂移动鼠标。更新测试使用本机回环 HTTP 服务和临时安装副本。

```powershell
$version = (Get-Content -Encoding UTF8 .\VERSION -Raw).Trim()
$app = "dist\IMM-Pan-Auto-v$version-portable"
python -X utf8 native\tests\smoke.py --directory $app --fixture --compact --screens native\target\shots
python -X utf8 native\tests\edit_smoke.py --directory $app
python -X utf8 native\tests\smoke.py --directory $app --fixture --cycles 20 --reads 3000 --idle 90
python -X utf8 native\tests\update_smoke.py "$app.zip"
python -X utf8 native\tests\upgrade_smoke.py dist\IMM-Pan-Auto-v3.0.11-portable.zip "$app.zip"
```

`--idle` 的单位为秒，记录关闭界面后的私有内存、工作集、句柄、线程和进程 CPU 用时。测试账号无法连接真实网盘，用于验证失败退避和手动、自动调度。短测不覆盖持续多日的网络波动、超大目录或用户电脑的睡眠唤醒。

### 3.0.11 预览版的本机实测

下表为 Windows x64 打包版的同一个后台进程，启用了托盘，使用 3 个离线测试任务。每个数值为该时点的采样值。

| 时点 | 私有内存 | 工作集 | 句柄 | 线程 |
| --- | ---: | ---: | ---: | ---: |
| 启动 | 2.00 MiB | 13.91 MiB | 165 | 6 |
| 开关主窗口 20 次，并通过托盘回调重新打开 | 2.19 MiB | 14.29 MiB | 167 | 6 |
| 再读取状态 1500 次 | 2.37 MiB | 14.48 MiB | 170 | 5 |
| 读取状态累计 3000 次 | 2.66 MiB | 14.75 MiB | 170 | 5 |
| 再验证任务失败恢复、自动调度，空闲 90 秒 | 2.41 MiB | 15.32 MiB | 168 | 5 |

空闲 90 秒期间，系统计数器未记录到可测的后台 CPU 用时增量。窗口打开时，独立界面进程采样为私有内存 12.32 MiB、工作集 34.41 MiB，关窗后该进程退出。另一次不启用托盘的真实百度只读测试中，读取两条分享、个人目录、群和好友列表后，后台私有内存为 3.30 MiB、工作集为 18.05 MiB。这些是短时采样，不代表转存峰值或 7/30 天稳定性结论。

### 隔离与真实账号检查

`IMM_NATIVE_DATA` 指定绝对路径可隔离数据、单实例锁和通信管道。指定后默认不导入用户数据；如需测试导入，可将 `IMM_NATIVE_IMPORT` 指向测试用旧库。`IMM_NATIVE_NO_TRAY=1` 可用于离屏验证。

真实账号检查均需手动执行，不属于默认打包测试：

- `python -X utf8 native\tests\import_smoke.py --directory $app` 只读导入真实旧库到临时目录，结束后清除。加 `--verify-baidu` 会联网读取百度分享根目录、个人网盘根目录、群和好友列表，不发起转存。
- `& "$app\IMM-Core.exe" --selftest` 需要旧库里的有效百度账号，会在该账号下创建唯一隔离目录、复制测试项、验证过滤和合并，再按目录 ID 核对并清理。
