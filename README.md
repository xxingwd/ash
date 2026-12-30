# Ash

Ash 是 Rust 编写的 coding agent：支持 Anthropic Messages、OpenAI Chat Completions 和
Responses 的流式模型接口，文件/shell 工具、持久会话、直属子 Agent 协作，以及内嵌 Web 界面。

Ash 使用 SQLite、单 Runtime 和 WebSocket JSON-RPC 25。Session 管理配置和分支，Branch 共享有序的 Item 前缀。执行期间按需装配 Agent。目前提供浏览器界面、Windows Tauri 桌面端与非交互 CLI。桌面和浏览器可以连接同一个 Ash 服务。

新目录直接创建 schema 62。已有 schema 54 至 61 的数据库在启动时[自动备份并迁移](MIGRATING.md)，可沿用原数据目录。旧 Bash 定时任务迁移后需审核并重新启用。

在 Web 的 Bot 或普通根会话中，点击输入框下方的模型名。新建普通会话时可在发送第一条消息前选好主模型和子模型。菜单默认打开「主模型」，右侧的「子 Agent 模型」可设置新建 Agent 使用的模型，也能单独切换已有直属子 Agent 的模型。详见[模型选择](docs/bots.md#模型选择)。

## Git 工作树

Web 新建会话默认使用项目当前目录。点「当前分支」打开菜单。点「新建工作树」输入新分支名，按 Enter 或点勾确认。默认从当前分支创建，点第二行「分支」可改选其他本地分支或本机已有的远端跟踪分支。发送首条消息时，Ash 从所选分支的最新本地提交创建独立工作树，保留原目录的分支及未提交改动。需要已安装 Git，且项目目录是有提交的仓库根目录。

在命令面板中搜索「工作树」、分支名或目录即可打开对应的会话。点击会话标题旁的分支名可查看和复制工作树路径。

Bot 的 `create_project_agent` 也支持同样的[工作区选择](docs/workspaces.md)。删除会话会保留工作树和分支。

## Code Mode

`ash web` 和 `ash run` 的普通会话默认启用 `code-mode-only`，模型只看到 JavaScript 工具 `exec`。
使用 `--tool-mode code-mode` 可同时开放直接调用，使用 `--tool-mode direct` 可关闭脚本入口。

```sh
ash web --host 127.0.0.1
ash run "列出当前可用工具，再读 Cargo.toml 概括项目结构"
```

模型可用 `{"code":"text(ALL_TOOLS.map(t => t.name))"}` 查询当前 Profile 可用的工具。
每条定义含 `name`、`description` 和 `parameters_schema`。例如，在提供 `read` 的会话中，
可将下面的脚本放进 `exec` 的 `code` 字段。

```js
const files = await Promise.all(["Cargo.toml", "README.md"].map(path => tools.read({ path })))
text(files.map(file => file.text.slice(0, 200)))
```

每次调用使用独立的进程内 QuickJS 运行时，不提供 Node.js、模块导入或定时器。
前台用 `text()`、`image()` 汇总结果。`notify()` 可以单独发送进度，`background()` 在前台成功后运行回调，完成或失败时自动向会话投递一次结果。每次子调用都有独立记录。

```js
background(async () => {
  const result = await tools.read({ path: "README.md" })
  store("readme", result.text)
  text({ characters: result.text.length })
})
text("已安排读取 README.md")
```

同一分支后续的 `exec` 可通过 `load("readme")` 读取已保存的内容。缓存只在当前进程内有效。
脚本可以使用已开放工具的全部权限，包括文件和 shell 权限。需要进程隔离时请在外部配置。
限制与 SDK 接入见 [Harness 装配](docs/harness.md#工具调用模式)。

## Bots 与草稿

Web 的 **Bots** 入口管理助手配置与主会话。外部消息通道已经退役。

Web 草稿和待确认操作存于 IndexedDB，保留精确重试身份，存储失败不发送新请求；多标签页
冲突明确提示，不覆盖其他页的新草稿。浏览器存储不是永久备份，升级边界见 [MIGRATING](MIGRATING.md)。

## 可嵌入 SDK

Rust 应用可通过 `ash_agent::memory` 注入模型、工具和初始上下文，独立运行、观察、取消并取得完整
已确认结果，无需 App／Web／SQLite。运行时保留类型化失败；观察不会承担确认控制。
使用方式与保证边界见 [独立内存 Agent SDK](docs/embedded-agent.md)，可运行
`cargo run -p ash-agent --example memory` 查看公开 API 的确定性工具往返示例。

持久宿主可通过 [Harness 装配](docs/harness.md) 使用完整 AgentConfig 创建会话，并独立注入工具和
扩展。默认装配保持现有功能；显式装配不加载未启用的产品来源。运行
`cargo run -p ash-app --example harness` 可验证两套工具／指令组合共用同一个 App／Runtime。

受信宿主通过 `App` 创建直属子 Agent 和发送消息。
运行 `cargo run -p ash-app --example collaboration` 可在独立临时目录验证并行创建与重复请求。

## 文件资源

Web 文件预览和下载使用同一个安全打开入口：预览保留 2 MiB 上限，下载由浏览器流式保存，不受
预览大小限制；标题栏、文件行和文件菜单均提供下载。HTML／SVG 保持沙箱隔离，目录仍不是沙箱。
这是 HTTP 资源响应由 JSON／Base64 切至原始字节的前后端同步变更，见 [协议](PROTOCOL.md)。

## 下载与发布

[`main` Release](https://github.com/xxingwd/ash/releases/tag/main) 跟随 `main` 分支滚动更新。
推送到 GitHub 的 `main` 会触发 `Release main`。前端检查、Linux 构建和 Windows 构建并行，
全部通过且提交仍是分支最新提交时才更新同名 tag 和 Release。
在其他分支手动运行工作流只生成 Actions 构建产物，可先下载试用。

| 平台 | 下载 | 更新方式 |
| --- | --- | --- |
| Linux x86_64 | [静态 CLI](https://github.com/xxingwd/ash/releases/download/main/ash-linux-x86_64.tar.gz) | `ash --update` |
| Windows x64 | [CLI](https://github.com/xxingwd/ash/releases/download/main/ash-windows-x86_64.exe) | 退出后替换 `ash.exe` |
| Windows x64 | [桌面安装版](https://github.com/xxingwd/ash/releases/download/main/ash-desktop-setup.exe) | 启动时自动检查，也可选「检查更新…」，确认后安装并重启 |
| Windows x64 | [桌面便携版](https://github.com/xxingwd/ash/releases/download/main/ash-desktop-windows-x86_64.exe) | 退出后替换 `ash-desktop.exe`，需要 WebView2 Runtime |

所有程序都内嵌 Web 界面。发布构建用 `main` 的完整提交 SHA 标识，无需递增版本号。
`-V` 和 `--version` 都输出程序名和提交 SHA，可与
[version.txt](https://github.com/xxingwd/ash/releases/download/main/version.txt) 比较。
未设置 `ASH_BUILD_COMMIT` 的本地构建显示 `dev`。[SHA256SUMS](https://github.com/xxingwd/ash/releases/download/main/SHA256SUMS)
记录上述下载文件、安装包签名和 `version.txt` 的 SHA-256。

### Linux

```bash
base=https://github.com/xxingwd/ash/releases/download/main
curl -fLO "$base/ash-linux-x86_64.tar.gz"
curl -fLO "$base/SHA256SUMS"
grep '  ash-linux-x86_64\.tar\.gz$' SHA256SUMS | sha256sum -c - &&
  tar -xzf ash-linux-x86_64.tar.gz &&
  install -Dm755 ash "$HOME/.cargo/bin/ash"
```

`ash --update` 检查并询问是否安装，非交互安装使用 `ash --update --yes`。更新完成后重启程序。
CI 先上传按提交和构建编号命名的归档，最后发布 `update.json`。更新器按目标平台选择归档并校验 SHA-256。
分支和 tag 同名，操作 Git 时请明确使用 `refs/heads/main` 或 `refs/tags/main`。仓库需允许工作流更新该 tag 和 Release。

### Windows

推荐首次运行 `ash-desktop-setup.exe` 安装到当前用户。以后由 [Tauri Updater](https://v2.tauri.app/plugin/updater/) 检查、下载并验证更新。发布前需[配置签名密钥](crates/ash-desktop/README.md#发布签名)。

下载到单独的目录，在 PowerShell 中校验后安装。便携版或 CLI 请将文件名换成上表对应的文件名。

```powershell
$base = 'https://github.com/xxingwd/ash/releases/download/main'
$file = 'ash-desktop-setup.exe'
Invoke-WebRequest "$base/$file" -OutFile $file
Invoke-WebRequest "$base/SHA256SUMS" -OutFile SHA256SUMS
$hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash
if ((Get-Content -LiteralPath SHA256SUMS) -notcontains "$hash  $file") { throw 'SHA-256 mismatch' }
```

Windows 便携版不自动安装更新。替换程序时保留原数据目录，升级前请查看[迁移说明](MIGRATING.md)。
使用 `--connect` 时，远端服务单独更新。

## 模型与扩展配置

全局配置位于 ~/.ash/model.yaml，扩展位于 ~/.ash/extensions.json；项目登记、非敏感偏好和
会话事实存于 ~/.ash/ash.sqlite3。每个数据目录由一个执行宿主持有。桌面连接正在运行的
Web 服务时使用 `--connect`。旧 state.json、sessions/ 和历史 JSONL 不读取、不自动删除。
可用 `--data-dir /path/to/new-data` 显式选择新的数据起点，配置也从该目录读取。
`ash web` 和桌面内置服务会自动创建缺失的 `model.yaml`，已有文件保持不变。
首次使用请进入设置页添加真实模型。添加后，占位示例会从可选模型中消失。
`ash run` 需要已有模型配置。
升级步骤见 [MIGRATING.md](MIGRATING.md)。

```yaml
providers:
  gateway:
    base_url: https://api.example.com
    api_key: "{env:GATEWAY_API_KEY}"
    models:
      your-model-id:
        protocol: openai-responses
        endpoint: https://api.example.com/v1/responses
        name: Coding Model
        context_window: 200000
        options:
          reasoning:
            effort: high
          max_output_tokens: 8192
```

模型 key 是 API 的真实模型 ID，引用格式为 provider/model。name 仅用于显示；protocol 必填，
支持 anthropic、openai 和 openai-responses。base_url 是服务根地址，适配器追加 /v1/messages、
/v1/chat/completions 或 /v1/responses，不要重复填写 /v1。模型可选的 endpoint 是完整请求地址；
配置后覆盖供应商地址和协议默认路径，适用于自定义网关。请求格式与鉴权仍由 protocol 决定。
地址仅接受不含用户名、密码和 fragment 的 HTTP(S) URL。API 密钥可使用完整的 {env:VARIABLE}
引用；只要求实际选择的模型凭据有效。未知配置字段和无效参数明确报错。
`options` 使用所选协议的原生字段，并优先于请求级输出上限偏好。`openai` 默认将请求级上限
映射为 `max_completion_tokens`；仅支持旧字段的网关可显式配置 `options.max_tokens`，适配器
不会额外注入竞争字段。不要同时配置两种上限；摘要同样按最终请求的实际输出预留检查预算。

启动选择依次为 --model、数据库中的有效默认模型、排序后的第一个模型。Web 保存模型目录只更新
YAML，不覆盖默认偏好；如果默认模型暂时不在目录中，使用第一个模型，原模型重新加入时恢复使用。
后续执行使用新配置，正在运行的执行保留原环境。模型选择只在会话空闲时修改，含装配和压缩阶段。

## 运行

### Windows 桌面

在仓库根目录运行 `./scripts/desktop.ps1 run`，桌面会打开内置服务的工作区。
本机浏览器可同时访问 `http://127.0.0.1:8787/`。如果服务需要在关闭桌面窗口后继续运行，
用 `ash web` 单独启动，再用 `./scripts/desktop.ps1 run --connect http://127.0.0.1:8080` 打开桌面。
开发桌面端时运行 `task dev:desktop`，使用 `~/.ash-dev` 和 8787 端口，Rust 改动会自动重建并重启。
端口、数据目录及代理参数见 [Ash Desktop](crates/ash-desktop/README.md)。

### 命令行与独立 Web 服务

```bash
ash --help
ash web --host 127.0.0.1 --port 8080
ash run -m gateway/your-model-id "inspect this project"
cargo run -p ash-cli -- run "inspect this project"
```

没有子命令时显示帮助。run 输出已确认的助手消息 Item 文本，等待根范围执行/队列完成；
Ctrl+C停止范围、等待App收尾并以非零退出；模型失败同样非零。省略prompt时只读取stdin第一行。
stdout仅输出已确认助手文本（按ItemId去重，成功drain后补齐历史），临时尾部不会混入；usage、
错误和`--log`／`RUST_LOG`启用的诊断均去stderr，管道消费者不需剥离调试日志。Linux真实子进程
回归见[引擎验收](docs/engine-verification.md)。`--log`默认仅为Ash模块开启结构化debug诊断，
不启用可能打印原始MCP帧等内容的依赖debug日志；显式`RUST_LOG`仍优先，开启依赖日志前须
自行评估敏感内容风险。日志不作执行恢复或供应商收件／计费依据。文件工具以工作目录解析相对路径，允许
绝对路径及目录外访问；shell 使用进程权限执行。工作目录不是沙箱。

Web 通过“打开项目”登记已有服务器目录。登记是服务端持久事实，多个浏览器共享；移除项目仅
隐藏导航，重新打开相同目录恢复原登记。首条非空输入才创建 Session，未发送草稿留在浏览器。
页面断开不取消任务；后台断开后，前台重连以新快照同步，不自动发草稿或恢复停止的队列。
开发使用 `task dev`（`~/.ash-dev`，8081/5179），隔离测试使用 `task dev:test`（`~/.ash-test`，8082/5180）。
`task preview` 预览前端构建，`task prod` 在本机 8080 端口启动 release 服务，默认使用 `~/.ash`。

`ash web` 直接提供模型与扩展配置、工作区文件、Git 和终端，所有能访问服务的客户端均可使用。
`ash web` 默认监听 `0.0.0.0:8080`。桌面内置服务默认监听 `127.0.0.1:8787`，通过域名代理时
用 `--proxy-host` 指定代理的公开地址。反向代理应保留浏览器的 Host 和 Origin，并对 HTTP 和
WebSocket 应用相同的访问控制。
同源检查不能替代身份认证。请勿将文件、命令和终端能力直接暴露给不可信网络。

## 会话与恢复

会话的消息、工具调用和执行结果按 Item 记录。提交成功表示输入已入队。连接中断时用原输入 ID 和相同请求重试。撤回排队输入与取消运行中的执行是两个独立操作。

Web 使用 `watch/open` 订阅目录和会话，重连后重新读取快照。向上阅读时通过 `session/history` 按固定上界补页，展开详情时再读取工具参数、结果和附件。

启动前先检查数据库版本和结构。重启后的恢复只使用已持久化的事实。版本要求见[升级说明](MIGRATING.md)。

## 项目规则、角色、Skills 与 MCP

默认宿主只读取注册项目根目录的 `AGENTS.md`。首次准备时，项目指令进入私有基线和系统提示词，
会话里没有加载提示。后续新增、修改或删除才产生上下文更新。
读取、截断和错误行为见 [AGENTS.md](docs/agents.md)。
--profile 支持 default、explore、review；角色选择工具，不构成安全隔离。

Linux 上用 `exec_command` 在独立 Shell 中执行脚本或命令。长任务返回 `session_id`，用 `write_stdin` 轮询增量输出、发送输入或关闭。默认使用管道，交互程序可设 `tty: true`。结果含进程状态和完整日志路径。可传 `wait_for` 等待输出标记，或传 `notify: true` 在后台命令结束后唤醒 Agent。Code Mode 直接读取返回对象的字段。
关闭终端、停止会话、归档、删除或退出宿主会回收本地进程树，系统要求见 [AI 命令会话](docs/ai-processes.md)。Web 项目终端有单独的 PTY 和生命周期。

Ash 不预装 Skill，只从 `~/.agents/skills` 和工作目录的 `.agents/skills` 发现用户安装的技能，同名后者覆盖前者。Skill 的
SKILL.md 包含 name、description 和可选 tools；名称为不超过 64 字符的小写字母、数字及单连字符，
并与所在目录同名。按需 skill({"name":"..."}) 加载，--skill 可指定启动技能，模型由 --model 或
会话、Bot 设置选择。Web 可重新加载技能，无需重启宿主。
发现、加载和安装见 [Skills](docs/skills.md)。
Web 的扩展设置管理 MCP 服务器和禁用技能；MCP 连接、工具和缓存属于资源边界。

## 协作

启用协作后，根会话调用 `spawn_agent({"name":"变更审查","task":"检查并发风险"})` 创建直属子会话。
使用返回的 `agent_id` 调用 `send_message({"target":"<agent_id>","message":"补充重试场景"})`。
子会话可省略 `target` 向父级发送消息。协作消息和完成报告在接收会话的队列与历史中查看。
程序入口与权限边界见 [COLLABORATION.md](COLLABORATION.md)。

## 架构与迁移计划

后续产品需求见 [ROADMAP.md](ROADMAP.md)。会话改造的设计与切换范围见[扁平会话设计](docs/flat-session-design.md)和[旧代码清理清单](docs/flat-session-cleanup.md)。

当前架构见 [DESIGN.md](DESIGN.md)。通用 Agent SDK、可组合 Harness、Git 工作流与 Goal 的
[候选架构参考](docs/agent-sdk-harness.md)记录此前讨论的职责与约束，不是实施清单。

## 共享任务

`ash run` 和 `ash web` 默认注册 [Task 插件](docs/harness.md#插件与共享任务)。根会话和子会话共享任务列表，可以拆分任务、认领、分配和标记完成。会话空闲时，插件只请求继续当前分支上自己已认领且仍在进行的任务。等用户答复时应先标为 `blocked` 并写明原因。用户主动停止后，需要显式恢复或发送新输入才会继续。

## 开发检查

```bash
cargo fmt --all -- --check
cargo test --workspace
# Also exercise the test-only pause between durable claim and task spawn.
cargo test -p ash-app --test crash_windows --features crash-test-fixture
cargo clippy --workspace --all-targets -- -D warnings
npm --prefix web ci
npm --prefix web run check
python3 -m unittest scripts/test_frontend_build.py -v
```

浏览器 fixture 和资源回归命令见 [web/README.md](web/README.md)。架构约束见
[DESIGN.md](DESIGN.md)，网络契约见 [PROTOCOL.md](PROTOCOL.md)。
当前交付单用户本地宿主、多客户端与 Agent 看板；不包含账号、多租户或多执行宿主。
