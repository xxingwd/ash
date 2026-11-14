# Ash

Ash 是 Rust 编写的 coding agent：支持 Anthropic Messages、OpenAI Chat Completions 和
Responses 的流式模型接口，文件/shell 工具、持久会话、直属子 Agent 协作，以及内嵌 Web 界面。

Ash 使用 SQLite + 单 Runtime + WebSocket JSON-RPC。Session 保存持久数据，Branch 指向共享
Message 历史，Part 保存有序内容；Agent 只在消息执行时存在。页面状态和输入调度均由事件推进。
目前提供 Web 与非交互 CLI，TUI 将作为普通 RPC 客户端实现。

数据库仅支持新建库和同版本 schema，不自动迁移。数据边界见 [MIGRATING.md](MIGRATING.md)。

## Bots 与消息通道

Web 的 **Bots** 入口管理项目协调者、统一 Profile 和消息通道。Bot 复用同一 Agent 与
Session/Runtime，异步委派直属子 Agent，按原请求显式回复；暂停和重启不会被报告自动解除。
每个 Bot 最多一个渠道：Local 本地消息、飞书原生 HTTPS 回调、QQ 官方 WSS 或微信 iLink
Bot 长轮询。多个渠道分别创建 Bot，不自动跨渠道转发或通知。
平台账号需要自己的准入和凭证；密钥使用环境变量引用。Bot 可显式覆盖或跟随普通默认模型，
全局设置分别维护普通／子 Agent 默认，新草稿选择只影响本地待创建会话。
使用、schema 23 显式迁移及信任边界见 [Bots 与消息通道](docs/bots.md)。已有旧 schema 数据
需停机按版本逐级离线迁移；不会在服务启动时自动升级。

Web 草稿和待确认操作存于 IndexedDB，保留精确重试身份，存储失败不发送新请求；多标签页
冲突明确提示，不覆盖其他页的新草稿。浏览器存储不是永久备份，升级边界见 [MIGRATING](MIGRATING.md)。

## 可嵌入 SDK

Rust 应用可通过 `ash_agent::memory` 注入模型、工具和初始上下文，独立运行、观察、取消并取得完整
已确认结果，无需 App／Web／SQLite。运行时保留类型化失败；观察不会承担确认控制。
使用方式与保证边界见 [独立内存 Agent SDK](docs/embedded-agent.md)，可运行
`cargo run -p ash-agent --example memory` 查看公开 API 的确定性工具往返示例。

持有 App 的受信 Rust 程序还可使用 [程序协作入口](docs/programmatic-collaboration.md)，
以稳定 OperationId 创建／派发／查询／等待／中断直属子 Agent，不伪造模型工具调用；示例
`cargo run -p ash-app --example collaboration` 使用独立临时数据目录。

## 文件资源

Web 文件预览和下载使用同一个安全打开入口：预览保留 2 MiB 上限，下载由浏览器流式保存，不受
预览大小限制；标题栏、文件行和文件菜单均提供下载。HTML／SVG 保持沙箱隔离，目录仍不是沙箱。
这是 HTTP 资源响应由 JSON／Base64 切至原始字节的前后端同步变更，见 [协议](PROTOCOL.md)。

## 下载与发布

[`main` Release](https://github.com/xxingwd/ash/releases/tag/main) 跟随 `main` 分支滚动更新。
推送分支或在 Actions 中手动运行 `Release main` 后，CI 完成检查和构建，再将
`refs/tags/main` 移到构建的 commit，并创建或更新同一个 Release，无需手动打 tag。

目前提供 Linux x86_64 静态 musl 二进制，Web 界面随二进制内嵌：

```bash
curl -fL https://github.com/xxingwd/ash/releases/download/main/ash-linux-x86_64.tar.gz -o ash-linux-x86_64.tar.gz
curl -fL https://github.com/xxingwd/ash/releases/download/main/version.txt -o version.txt
curl -fL https://github.com/xxingwd/ash/releases/download/main/SHA256SUMS -o SHA256SUMS
sha256sum -c SHA256SUMS
tar -xzf ash-linux-x86_64.tar.gz
install -Dm755 ash "$HOME/.cargo/bin/ash"
```

`version.txt` 是此次构建的完整 commit SHA，可通过固定地址查询最新发布的版本：

```bash
curl -fsSL https://github.com/xxingwd/ash/releases/download/main/version.txt
```

分支和 tag 都叫 `main`；手动操作 Git 时使用 `refs/heads/main` 或 `refs/tags/main`
明确引用。仓库的 Release 必须允许修改，关联 tag 的规则也需允许 CI 更新该 tag。

`ash --help`、`ash --version` 无需模型配置。`--version` 显示包版本和构建 commit，本地开发构建显示 `dev`。
`ash --update` 强制检查并询问安装；非交互安装使用 `ash --update --yes`，更新参数不能与 `run`、`web` 混用。
更新成功后退出，重新启动运行新版本。初期只保留显式更新入口。
自动更新使用 `update.json` 的完整 commit、target 和 SHA-256，清单引用带 commit 的产物；普通开发构建不自动检查。
当前更新库固定依赖 Git commit，未来发布到 crates.io 后可以切换为版本依赖。

## 模型与扩展配置

全局配置位于 ~/.ash/model.yaml，扩展位于 ~/.ash/extensions.json；项目登记、非敏感偏好和
会话事实存于 ~/.ash/ash.sqlite3。一个数据目录只能有一个执行宿主；Web 已启动时，独立 CLI
使用同一目录会明确报错。旧 state.json、sessions/ 和历史 JSONL 不读取、不自动删除。
可用 `--data-dir /path/to/new-data` 显式选择新的数据起点，配置也从该目录读取。
切换步骤见 [MIGRATING.md](MIGRATING.md)。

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

启动选择依次为 --model、数据库中的有效默认模型、排序后的第一个模型。配置在启动时加载，
Web 保存模型配置后更新可用模型，后续执行使用新配置，活动 Message 保留原执行环境。模型选择只在会话无活动 Message 时修改，含装配和压缩阶段。

## 运行

```bash
ash --help
ash web --host 127.0.0.1 --port 8080
ash run -m gateway/your-model-id "inspect this project"
cargo run -p ash-cli -- run "inspect this project"
```

没有子命令时显示帮助。run 输出已确认的文本 Part，等待根范围执行/队列完成；
Ctrl+C 停止范围并退出。临时尾部不会混入 stdout。文件工具以工作目录解析相对路径，允许
绝对路径及目录外访问；shell 使用进程权限执行。工作目录不是沙箱。

Web 通过“打开项目”登记已有服务器目录。登记是服务端持久事实，多个浏览器共享；移除项目仅
隐藏导航，重新打开相同目录恢复原登记。首条非空输入才创建 Session，未发送草稿留在浏览器。
页面断开不取消任务；后台断开后，前台重连以新快照同步，不自动发草稿或恢复停止的队列。
开发使用 task dev，生产构建预览使用 task preview，详见 [web/README.md](web/README.md)。

Web 域名访问无需额外配置；反向代理须保留浏览器的 Host 和 Origin，以通过原有同源检查。
同源检查不是身份认证，也不能防止 DNS rebinding。Web 默认监听所有网卡，局域网或公网访问
仍需通过防火墙、受认证的反向代理或其他外部访问控制限制。不要把文件、命令和终端能力
直接暴露给不可信网络。

## 会话与恢复

Session 保存配置、分支和标记；Message 保存输入、回复或压缩结果，Part 保存正文、思考、
工具调用、图片和摘要。send 成功即已持久入队；认领前可撤回用户输入，认领后按 assistant
MessageId 取消。stop 等待根范围收尾并保留排队输入；resume 显式继续处理。

Copy 全量复制会话到独立新 Session，重映射内部引用并清除私有模型续接数据。Fork 在同一
Session 内创建共享历史的 Branch，保留原分支后缀及其队列。重新生成在触发输入前分支并发送
新输入。编辑已认领输入在其前分支；编辑已消费输入按所选路径的接收 Part，物化该输入之前的
已确认执行前缀，使用新身份并标记为 preserved，不计作一次新执行。编辑返回包含图片的草稿，
不自动发送，原始输入及消费事实保持不变。这些操作不回滚文件 / 命令，也不重发历史协作消息；
复制后的队列默认停止。
会话只有正常与归档两种状态；归档控制导航，取消归档不自动运行。删除会话会停止并永久删除会话及子 Agent，设置中的“归档会话”支持取消归档和永久删除。

宿主重启把未完成 Message 记为 Interrupted，保留已确认 Part 和排队输入；不会重跑工具或自动
启动队列。外部工具效果与 SQLite 不构成分布式事务，崩溃前已发生但尚未提交的效果可能存在。

上下文使用最新摘要 + 未覆盖后缀，覆盖边界以 Message 身份及可选的已确认 Part 身份表示。
自动压缩按约 16% 可用输入预算保留近期原文，并按完整交互／回复边界调整；超长执行可压缩
已确认前缀，不无条件保留整个当前交换。完整候选通过预算与收益校验，且 Summary 与冻结
上下文 baseline 原子确认后才替换内存投影。模型调用前检查预算，达到阈值时自动压缩；
空闲时也可手动压缩。模型上下文压缩不删除持久历史。
会话订阅先返回最近一页、队首页、活动消息与分支概览，历史和过程按需分页，工具参数及结果在
展开时读取；基线与后续变化经同一观察流安装。客户端共享已加载事实，可淘汰无读者的缓存，
需要时从服务端补读；草稿、折叠与阅读锚点按各自视图生命周期保留。
模型上下文预算不限制用户能继续读取的历史。
当前策略、数据流、限制与源码入口见 [消息摘要与上下文压缩](docs/compaction.md)。

## 项目规则、角色、Skills 与 MCP

提示词按全局 ~/.agents/AGENTS.md、当前工作目录的 AGENTS.md 顺序装配，不扫描父目录；
没有用户主目录时跳过全局文件。每次执行使用新的 Agent 和上下文，有界缓存仅复用项目环境/模型等资源。
读取、截断和错误行为见 [AGENTS.md](docs/agents.md)。
--profile 支持 default、explore、review；角色选择工具，不构成安全隔离。

Skills 从内置、~/.agents/skills、工作目录 .agents/skills 发现，同名后者覆盖前者。Skill 的
SKILL.md 包含 name、description 和可选 tools；名称为不超过 64 字符的小写字母、数字及单连字符，
并与所在目录同名。按需 skill({"name":"..."}) 加载，--skill 可指定启动技能，模型由 --model 或
会话、Bot 设置选择。每次执行重新装配环境，AGENTS.md 更新在后续执行生效；Web 可重新加载技能，无需重启宿主。
发现、加载和安装见 [Skills](docs/skills.md)。
Web 的扩展设置管理 MCP 服务器和禁用技能；MCP 连接、工具和缓存属于资源边界。

## 协作

根使用 `spawn_agent({"name":"变更审查","message":"review the changes","profile":"review"})`
创建直属子，`name` 必填，返回 `agent_id`；
`send_message({"agent_id":"...","message":"..."})` 向父或直属子投递。
`wait_agent({"agent_ids":["..."]})` 等待输入或任一目标就绪，只返回原因和状态，不返回报告正文；
子 Agent 的完成报告自动进入父级 inbox，无需通过 wait 消费。
消息保留源 Session / Message / Part 和可选回复引用，可直接用于通信视图。

多个 Session 不相互持有内存实体。等待不占模型/普通工具额度；消费与工具 Part 同事务确认，
取消释放未确认预留。没有伪造的成功/失败消息；结果通过真实 Message 执行事实呈现。
详细契约见 [COLLABORATION.md](COLLABORATION.md)。

## 架构与迁移计划

全部待办按职责模块统一维护在 [todo.md](todo.md)，执行顺序、产品功能、验收和已完成记录分别列出。

当前架构见 [DESIGN.md](DESIGN.md)。通用 Agent SDK、可组合 Harness、Git 工作流与 Goal 的
[目标架构规范](docs/agent-sdk-harness.md) 定义后续职责与契约；规划中的能力尚未全部实现。

## 开发检查

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
npm --prefix web ci
npm --prefix web run check
python3 -m unittest scripts/test_frontend_build.py -v
```

浏览器 fixture 和资源回归命令见 [web/README.md](web/README.md)。架构约束见
[DESIGN.md](DESIGN.md)，网络契约见 [PROTOCOL.md](PROTOCOL.md)。
当前交付单用户本地宿主、多客户端与 Agent 看板；不包含账号、多租户或多执行宿主。
