# Ash Desktop

Ash Desktop 在 Windows 上用 Tauri 和 WebView2 打开 Ash Web 界面。桌面窗口与浏览器通过同源 HTTP 和 WebSocket 共用同一个服务、项目、会话和运行中的任务。构建需要 Rust、Visual Studio C++ 生成工具、Node.js 和 npm。安装 WebView2 Runtime 后可直接运行编译好的 `ash-desktop.exe`。

本地模式在桌面进程内启动 Web 服务，无需额外的命令行窗口。应用顶部空白区域可拖动窗口，双击切换最大化。右上角提供最小化、最大化和关闭按钮。浏览器仍使用自己的窗口控件。

模型请求、模型列表和桌面更新默认使用系统代理。连接本机模型的 `localhost`、`127.0.0.0/8` 和 `::1` 地址时直连。

## 下载和更新

从 [main Release](https://github.com/xxingwd/ash/releases/tag/main) 下载 `ash-desktop.exe`，放到可写目录，按 [Windows 校验步骤](../../README.md#windows) 验证后双击运行。需要 Windows x64 和 WebView2 Runtime。程序不创建安装记录或快捷方式。默认数据仍在 `~/.ash`，WebView2 缓存由系统管理。

从旧安装版迁移时，先关闭旧窗口，将新 EXE 放在旧安装目录之外。原安装版可在 Windows 设置中卸载，保留 `~/.ash`。旧版更新器不能直接切换到单文件版。

发布构建启动 15 秒后在后台检查更新，此后每 4 小时检查一次。只有发现新构建才在「设置」右侧显示「更新」。点击并确认下载后，按钮显示进度。验证通过后可选择以下操作。

- **立即重启** 关闭本地服务，释放数据目录锁，替换当前 EXE，按原启动参数重新打开窗口。
- **退出时更新** 保留当前会话，下次正常关闭窗口时替换 EXE。也可提前点击「重启更新」。下载完成前退出会取消下载。

`--connect` 只更新本机窗口，远端服务独立维护。没有写权限时可手动下载到其他目录。

## 发布签名

GitHub Actions Secret `TAURI_SIGNING_PRIVATE_KEY` 保存与 [更新公钥](../ash-update/public.key) 配对的 Tauri 私钥文件全文。请离线备份私钥，禁止提交到 Git。签名用于应用内更新校验，不提供 Windows Authenticode 发布者认证。

工作流对提交 SHA、构建序号和三个文件的 SHA-256 共同签名。CI 使用客户端内置公钥验签，上传三个二进制，最后写入包含签名清单的 Release 说明。请保留说明末尾的 HTML 注释和 `Release main` 工作流运行序号的连续性。

CLI 和桌面端通过 GitHub API 获取清单，验签后从固定的官方 Release 地址下载对应程序。下载内容分块写入程序目录的临时文件，同时计算 SHA-256。如果下载期间发布了新构建，客户端会重新获取一次签名清单，只有新清单的构建序号更高且摘要匹配时才接受该文件。替换前会再次核对磁盘上的文件。Linux 保留执行权限并原子替换。Windows 先移开正在运行的文件，替换失败时尝试还原，成功后通过临时进程清理旧文件。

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
