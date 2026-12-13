# IMM-Pan-Auto 在线更新与发版步骤

方案完全按 `D:\Test Code\软件包更新方式.md`（123 云盘直链 + 独立 `update.exe`）。**那份文件是唯一标准**，和本文冲突时以它为准。

## 一、结构

| 东西 | 位置 | 说明 |
|---|---|---|
| 版本号唯一来源 | `VERSION` | `app/config.py`、`IMM-Pan-Auto.spec`（exe VERSIONINFO）、打包名、`update.json` 全从它读 |
| 更新协议（客户端逻辑） | `app/update_client.py` | 写死 123 云盘清单直链 `MANIFEST_URL`；读清单、按段比版本、下载、SHA-256 校验、按完整路径结束主程序、写 `.bat`、`cmd /c` 启动 |
| 独立更新器 | `updater_main.py` + `app/ui/updater_window.py` → `update.exe` | 与主程序共用 `_internal`，由 `IMM-Pan-Auto.spec` 一起打出 |
| 主程序按钮 | `app/ui/main_window.py` → `check_for_updates_manual` | 只做一件事：启动旁边的 `update.exe`（源码版启动 `updater_main.py`）。启动时另有静默检查，只在状态栏提示 |
| 打包 | `ci/win/package.ps1` | 清空旧构建 → PyInstaller → 校验两个 exe 的 VERSIONINFO = VERSION → `dist/IMM-Pan-Auto-v<版本>-portable.zip` + `.sha256` |
| 发布（薄壳） | `ci/win/publish.ps1` | 调通用脚本 `D:\Test Code\123pan-更新工具\publish_123pan.js` 上传到 `IMM-软件/IMM-Pan-Auto`，并按规范第 6 节跑三条 curl 自检 |
| 一键发版 | `release.ps1 -Version x.y.z` | 写 VERSION → 提交推送 → 打包 → 发布 |

## 二、网盘目录与直链

- 网盘目录：`IMM-软件/IMM-Pan-Auto`（纯英文，写死在 `ci/win/publish.ps1`）
- 清单直链（写死在 `app/update_client.py`）：
  `https://1836258598.cdn.123clouddisk.com/1836258598/IMM-%E8%BD%AF%E4%BB%B6/IMM-Pan-Auto/update.json`

```
IMM-软件/IMM-Pan-Auto/
├─ update.json
├─ IMM-Pan-Auto-v<当前>-portable.zip
└─ IMM-Pan-Auto-v<当前>-portable.zip.sha256
```

- 通用发布脚本默认保留最近 3 个旧版本包，更旧的自动清理（`--keep 0` 不清理）。
- **旧版本迁移提示**：`≤3.0.8` 的旧版客户端还指向已废弃的旧更新地址，无法自动升级，必须手动安装一次 `≥3.0.9`。

## 三、每次发版

```powershell
# 1. 把本次改动写进 RELEASE_NOTES.md 最上面一节（发布脚本默认取这一节放进 update.json 的 notes）
# 2. 一键发版（写 VERSION -> 提交推送 -> 打包 -> 发布到 123 云盘并自检）
.\release.ps1 -Version 3.0.9

# 也可以单独操作：
.\ci\win\package.ps1
.\ci\win\publish.ps1 -Check     # 只看不改：检查网盘账号、目录、文件列表、有无错位目录
.\ci\win\publish.ps1 -New       # 首次发布建目录时加一次即可
.\ci\win\publish.ps1            # 发布当前 VERSION 对应的 zip
```

发布后必须确认（`ci/win/publish.ps1` 会自动执行这三条验证）：

```powershell
curl.exe -s "https://1836258598.cdn.123clouddisk.com/1836258598/IMM-%E8%BD%AF%E4%BB%B6/IMM-Pan-Auto/update.json"
curl.exe -s -r 0-3 "<archive_url>"          # 应以 PK 开头
curl.exe -s "<checksum_url>"                # 与本地 Get-FileHash 一致
```

**脚本报成功 ≠ 客户端能更新**，重要版本发完应再用旧版实际点一次「检查更新」确认能更新并重启到新版本。

## 四、客户端流程（update.exe）

1. 读本地版本：优先 `IMM-Pan-Auto.exe` 的 VERSIONINFO，读不到退回 `_internal/VERSION`，再退回编译进去的常量。
2. `GET` 清单直链（超时 15 秒）；缺 `version` 或 `archive_url` 一律拒绝。
3. 去 `v` 前缀按 `.` 拆成整数逐段比（不比字符串）。
4. 有新版本 → 显示 `当前 → 新版本` + `notes`，用户点「立即更新」（清单带 `"force": true` 或启动带 `--auto` 时自动开始）。
5. 下载 zip 到 `%TEMP%\IMM-Pan-Auto-update\`（先 `.part` 再改名），显示进度，可取消。
6. `GET` `.sha256` 比对（取第一个空格前的 64 位小写 hex），不一致删 zip 报错拒绝安装。
7. 先通过命名管道（`app/single_instance.py`）请主程序正常退出（收托盘、停调度器），6 秒内没退再**按主程序完整路径**强杀，避免误杀其他目录的同名实例。
8. 写临时 `.bat`（UTF-8 无 BOM + `@echo off` + `chcp 65001`），经 **`cmd.exe /c`** 启动，自己退出。
9. `.bat`：等旧进程退出（同样按目标目录前缀精准清理残留进程）→ `Expand-Archive` 解压到 `%TEMP%` 临时目录 → `xcopy /Y /E /H /C /I` 覆盖程序目录 → `start IMM-Pan-Auto.exe` → 删 zip 和自己。输出记录在程序目录 `update.log`。

本地调试：设环境变量 `IMM_PAN_AUTO_UPDATE_BASE=http://127.0.0.1:8765/` 指向本机 `python -m http.server` 目录（放 `update.json`、zip、`.sha256`），即可不碰线上走完整流程。

## 五、铁律

- `.bat` 不能被 `Popen([bat])` 直接启动，必须 `cmd.exe /c`；`for /d %%I` 恰好两个 `%`，`del "%~f0"` 一个 `%`。改了 `build_install_bat` 模板必须把生成出来的字节写成 `.bat` 用 `cmd /c` 真跑一遍。
- 打包脚本先删 `dist\IMM-Pan-Auto` 再构建，并校验 exe 时间戳与 VERSIONINFO，防历史残留；包里不能有 `update.log`、用户配置或凭据。
- 发布顺序（包 → `.sha256` → 轮询直链 → 最后覆盖 `update.json`）由通用脚本保证，不要绕开通用脚本自写上传逻辑。
