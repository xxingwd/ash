# Ash Desktop

Ash Desktop 在 Windows 上用 Tauri 和 WebView2 打开 Ash Web 界面。桌面窗口与浏览器通过同源 HTTP 和 WebSocket 共用同一个服务、项目、会话和运行中的任务。构建需要 Rust、Visual Studio C++ 生成工具、Node.js 和 npm。安装 WebView2 Runtime 后可直接运行编译好的 `ash-desktop.exe`。

本地模式在桌面进程内启动 Web 服务，无需额外的命令行窗口。应用顶部空白区域可拖动窗口，双击切换最大化。右上角提供最小化、最大化和关闭按钮。浏览器仍使用自己的窗口控件。

模型请求、模型列表和桌面更新默认使用系统代理。连接本机模型的 `localhost`、`127.0.0.0/8` 和 `::1` 地址时直连。

## 下载和更新

从 [main Release](https://github.com/xxingwd/ash/releases/tag/main) 下载并按 [Windows 校验步骤](../../README.md#windows) 验证文件。

Windows 桌面端只发布 `ash-desktop-setup.exe`。默认安装在当前用户的 `%LOCALAPPDATA%\Ash Desktop`，创建开始菜单入口，桌面快捷方式可选且默认不勾选。缺少 WebView2 时，安装器会下载微软的运行时。免安装可用 Windows CLI 运行 `ash web --host 127.0.0.1`。

启动 15 秒后在后台检查更新，此后每 4 小时检查一次。有新构建时，侧栏「设置」右侧才会显示「更新」。点击并确认后，按钮显示下载进度，Tauri 验证安装包和版本签名。验证通过后可选择以下操作。

- **立即重启** 会关闭本地服务并释放数据目录锁，安装后重新打开窗口。
- **退出时安装** 会继续当前会话，下次正常关闭窗口时安装且不重启。也可提前点击「重启更新」。下载完成前退出会取消下载。

`--connect` 只更新本机窗口，远端服务独立维护。正常卸载清理程序、快捷方式、安装记录和 WebView2 缓存，可另外勾选清除 WebView2 配置。升级和卸载都保留 `~/.ash` 中的配置、数据库和会话。新版本启动后清理已安装版本的临时更新包。

开发构建可直接运行 EXE，不启用自动更新。在 PowerShell 中用 `./ash-desktop.exe --version | Out-String` 读取构建标识，可与 Release 的 `version.txt` 比对。

## 发布签名

首次发布前，在 GitHub 仓库的 Actions Secrets 中设置 `TAURI_SIGNING_PRIVATE_KEY`，内容为与 `tauri.conf.json` 中公钥配对的 Tauri 私钥文件全文。当前流程使用无口令密钥。请离线备份私钥，禁止提交到 Git。丢失私钥后，已安装的客户端无法信任新密钥签发的更新。

工作流按 `main` 提交构建，自动把运行序号编码为 Tauri 所需的递增版本，将完整提交 SHA 写入版本元数据。仅当序号更高且提交不同才提示更新，无需手动维护版本号。保持 `Release main` 工作流的运行序号连续。签名只用于 Tauri 更新校验，不提供 Windows Authenticode 发布者认证。

CI 用内置公钥验签，通过后先上传带提交和构建编号的安装包，最后发布 `latest.json`。缺少密钥或验签失败会阻止发布。

## 本机使用

在仓库根目录运行以下命令。桌面窗口会自动打开，也可以在浏览器访问 `http://127.0.0.1:8787/`。
用 `./scripts/desktop.ps1 build` 编译后，也可直接运行 `./target/debug/ash-desktop.exe`，参数相同。

```powershell
./scripts/desktop.ps1 run
./scripts/desktop.ps1 run --port 8090 --data-dir C:/ash-test
```

本地服务默认读取 `~/.ash/model.yaml` 和同目录下的 SQLite。数据目录依次由 `--data-dir`、
`ASH_DESKTOP_DATA_DIR` 和默认路径决定。目录缺少 `model.yaml` 时会生成占位配置，
进入设置页配置真实供应商和模型，配置示例见 [模型与扩展配置](../../README.md#模型与扩展配置)。
每个数据目录由一个服务持有。
桌面和浏览器共享服务端数据，草稿与部分界面偏好存在各自的客户端配置和站点地址下。
默认固定端口便于 WebView 重启后恢复本地数据。用 `--port 0` 可申请临时端口，实际地址会打印到控制台。
关闭桌面窗口会停止内置服务。`task dev` 和 `task dev:desktop` 默认共用数据目录，如需同时运行，请用 `--connect` 连接已启动的 Web 服务。

桌面内置服务与 `ash web` 默认使用相同的任务、项目管理和 Git 工作树插件，以及 `code-mode-only` 工具模式。
当前数据库为 schema 62，启动时会备份并升级 schema 54 至 61。更早的数据库不能直接打开，详见[迁移说明](../../MIGRATING.md)。

## 开发

在仓库根目录运行 `task dev:desktop`，使用 `~/.ash-dev` 和端口 `8787` 启动 Tauri 开发模式。
任务通过 npm 运行 `@tauri-apps/cli`（首次按需下载），监听 `ash-desktop` 及其 workspace
依赖的 Rust 改动，自动重建并重启窗口。前端改动仍内嵌进二进制，随下一次重建生效。
`./scripts/desktop.ps1 run` 保持普通 `cargo run`，适合不监听改动的运行或配合 `--connect`。

## 通过 HTTPS 访问桌面内置服务

内置服务只绑定 IPv4 回环地址，直接访问请使用 `127.0.0.1` 和监听端口。
启动时用 `--proxy-host` 指定客户端发送的公开 Host。HTTPS 使用非标准端口时，例如 `8443`，
填写 `ash.example.com:8443`。配置代理时使用固定本地端口。
将同机的 HTTPS 反向代理指向 `http://127.0.0.1:8787`，对整个站点和 WebSocket 启用认证，
并保留原始 Host 和 Origin。以下命令对应公开地址 `https://ash.example.com/`。

```powershell
./scripts/desktop.ps1 run --port 8787 --proxy-host ash.example.com
```

## 独立运行服务

用现有 CLI 启动服务。浏览器直接访问它，桌面也可以通过 `--connect` 加入。可填写本机 HTTP 地址或远程 HTTPS 地址，此模式下服务进程独立于窗口运行。

```powershell
cargo run --locked -p ash-cli -- web --host 127.0.0.1 --port 8080
./scripts/desktop.ps1 run --connect http://127.0.0.1:8080
```

交互式项目终端在服务宿主上运行。Windows 内置服务暂不支持创建项目终端，可通过 `--connect` 连接 Linux 宿主使用。
定时任务的 `exec_command` 使用 Git Bash。非标准安装位置可通过 `ASH_SCHEDULE_BASH` 指定 `bash.exe` 的绝对路径。

## 验证

`cargo test --locked -p ash-web --test embedded_server` 覆盖本地和代理 Host、两条 WebSocket
共享项目数据以及宿主发出关闭信号后释放连接。
