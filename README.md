# Ash

Ash 是 Rust 编写的 coding agent：支持 Anthropic Messages、OpenAI Chat Completions 和
Responses 的流式模型接口，文件/shell 工具、持久会话、直属子 Agent 协作，以及内嵌 Web 界面。

Ash 使用 SQLite + 单 Runtime + WebSocket JSON-RPC。Session／Branch 管理共享历史，持久内容按
Turn 和有序 Item 保存；消息 Item 内含文字或图片 Content，Agent 只在执行 Turn 时存在。
目前提供 Web 与非交互 CLI，TUI 将作为普通 RPC 客户端实现。

新库直接创建 schema 45；启动只接受当前结构，旧库须停服后显式离线预检、备份并迁移。数据边界见 [MIGRATING.md](MIGRATING.md)。

## Bots 与消息通道

Web 的独立 **Bots** 入口管理通用助手与消息通道，无业务项目也可创建。Bot 复用同一 Agent 与
Session/Runtime，使用固定自有工作区，按显式范围委派直属子 Agent并按原请求回复；暂停和重启
不会被报告自动解除。配置仅保留名称、启停、模型、Skills、MCP 和额外允许项目，不编辑完整
Profile。工作区范围只约束托管协作，不是文件系统沙箱。
同一 Bot 可接入多个独立的 QQ、飞书或微信 iLink 会话，共用固定工作区；
历史及回复路由隔离。平台接入仅需出站网络，不需要公网回调；任何能私聊已配置平台账号的用户都可触发 Bot；其新聊天第一条有效消息自动建会话，接入前应配置平台准入并隔离运行环境。
平台账号需要自己的准入和凭证；可在 Web 渠道表单直接保存密钥，保存后不回显。Bot 可显式覆盖或跟随普通默认模型，
全局设置分别维护普通／子 Agent 默认，新草稿选择只影响本地待创建会话。
使用、数据版本及信任边界见 [Bots 与消息通道](docs/bots.md)。已有旧 schema 数据
schema 27 以下需先停机按历史步骤迁移；受支持的旧版本也须显式离线升级。删除 Bot 不隐含删除产物；已退役、
无引用及终端的空自有工作区可用[离线清理工具](docs/bot-workspace-cleanup.md)显式回收，非空或
旧业务目录保留。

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
可信 Rust 调用方还可用 [工作区引用](docs/workspaces.md) 让同一协作树在不同已注册 Project 目录执行，
保留原产品归属、权限和停止范围；模型入口只在自身／Bot 额外允许范围内选择，普通根不因此
获得跨目录托管授权。固定引用始于 schema 24，通用 Bot 与 grants 需 schema 25 离线迁移。

持有 App 的受信 Rust 程序还可使用 [程序协作入口](docs/programmatic-collaboration.md)，
以稳定 OperationId 创建／派发／查询／等待／中断直属子 Agent，不伪造模型工具调用；示例
`cargo run -p ash-app --example collaboration` 使用独立临时数据目录；
[进程内协调示例](docs/coordinator.md) 展示有界拆解、并行、已确认机器结果、复用与取消，不承诺
持久 Workflow 或外部效果自动恢复。

## 可选目标状态

根 Session 可保存一个带修订的 [Goal](docs/goals.md)，程序 API、RPC 与根模型工具共用事务
管理内容、进度、暂停／活动／阻塞和完成主张。Clear 留修订且不删历史，Copy 不复制目标；
状态以 Section 投影，不靠摘要猜目标。**Active 不自动启动或续跑**，完成主张不是独立验证。
运行 `cargo run -p ash-app --example goals --locked` 可验证临时模型的完整公开调用。普通非Bot根
还可用 `arm_goal` 显式授权有轮数／无进展／时长上限的进程内续跑，Stop、人工输入和目标编辑
撤资格，重启／Fork／Copy不自动恢复；`cargo run -p ash-app --example goal_continuation --locked`
演示两轮后明确等待人工。当前使用 schema 47／RPC 21，跨层累计成本账本和Workflow仍未交付。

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

启动选择依次为 --model、数据库中的有效默认模型、排序后的第一个模型。Web 保存模型目录只更新
YAML，不覆盖默认偏好；如果默认模型暂时不在目录中，使用第一个模型，原模型重新加入时恢复使用。
后续执行使用新配置，活动 Turn 保留原执行环境。模型选择只在会话无活动 Turn 时修改，含装配和压缩阶段。

## 运行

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
开发使用 task dev，生产构建预览使用 task preview，详见 [web/README.md](web/README.md)。

Web 域名访问无需额外配置；反向代理须保留浏览器的 Host 和 Origin，以通过原有同源检查。
同源检查不是身份认证，也不能防止 DNS rebinding。Web 默认监听所有网卡，局域网或公网访问
仍需通过防火墙、受认证的反向代理或其他外部访问控制限制。不要把文件、命令和终端能力
直接暴露给不可信网络。

## 会话与恢复

Session 保存配置、分支和标记；Turn 保存一次执行的生命周期、消费检查点与真实用量，
有序 Item 保存消息、思考、工具、上下文和摘要。普通输入与助手正文都是消息 Item，混合文字／
图片属于其 Content。send 成功表示原输入及 Pending Turn 已持久入队，不等于已消费或有启动
资格；未准入时可按 ItemId 撤回用户输入，运行后按 TurnId 取消执行。stop 等待根范围收尾并
保留排队输入；resume 显式继续处理。

Copy 复制单个会话到独立根 Session，重映射内部引用并清除私有模型续接数据；不复制子树、当前
Goal 或运行资格。Fork 在同一 Session 内共享精确的 TurnCursor 前缀，保留原分支后缀及队列。
重新生成在目标轮的首输入前分支并创建新输入。编辑已消费输入保留其之前的已确认前缀，返回
包含原图的草稿，不自动发送、不复制物化一轮 preserved 执行。原始输入、消费、provider 和真实
usage 仍是唯一事实；这些操作不回滚文件／命令或重发历史协作消息，复制后的队列默认停止。
会话只有正常与归档两种状态；归档控制导航，取消归档不自动运行。删除会话会停止并永久删除会话及子 Agent，设置中的“归档会话”支持取消归档和永久删除。

宿主重启把未完成 Turn 记为 Interrupted，保留已确认 Item 和排队输入；不会重跑工具或自动
启动队列。外部工具效果与 SQLite 不构成分布式事务，崩溃前已发生但尚未提交的效果可能存在。

上下文使用最新摘要 + 未覆盖后缀，覆盖边界使用 EndOfTurn 或精确 ThroughItem 的 TurnCursor。
自动压缩按约 16% 可用输入预算保留近期原文，并按完整交互／回复边界调整；超长执行可压缩
已确认前缀，不无条件保留整个当前交换。完整候选通过预算与收益校验，且 Summary 与冻结
上下文baseline原子确认后才替换内存投影。摘要生成后以ModelRequest重新观察动态来源／结构化
Goal，和实际工具定义一起校验新候选；固定Core/Profile仍拒变，旧历史不回写，不从摘要恢复
续跑授权。模型调用前检查预算，达到阈值时自动压缩；
空闲时也可手动压缩。模型上下文压缩不删除持久历史。
会话订阅先返回最近一页、队首页、活动 Turn 与分支概览，历史和 Item 按需分页，工具参数及结果在
展开时读取；基线与后续变化经同一观察流安装。客户端共享已加载事实，可淘汰无读者的缓存，
需要时从服务端补读；草稿、折叠与阅读锚点按各自视图生命周期保留。
模型上下文预算不限制用户能继续读取的历史。
当前策略、数据流、限制与源码入口见 [消息摘要与上下文压缩](docs/compaction.md)。

## 项目规则、角色、Skills 与 MCP

提示词按全局 ~/.agents/AGENTS.md、当前工作目录的 AGENTS.md 顺序装配，不扫描父目录；
没有用户主目录时跳过全局文件。每次执行使用新的 Agent 和上下文，有界缓存仅复用项目环境/模型等资源。
读取、截断和错误行为见 [AGENTS.md](docs/agents.md)。
--profile 支持 default、explore、review；角色选择工具，不构成安全隔离。

Ash 不预装 Skill，只从 `~/.agents/skills` 和工作目录的 `.agents/skills` 发现用户安装的技能，同名后者覆盖前者。Skill 的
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
协作输入保留来源 Session／Turn／Item 和可选回复引用，可在接收会话的队列及历史中查看。

多个 Session 不相互持有内存实体。等待不占模型/普通工具额度；消费与工具输出同事务确认，
取消释放未确认预留。没有伪造的成功/失败消息；结果由真实 Turn 终态及 Item 呈现。
详细契约见 [COLLABORATION.md](COLLABORATION.md)。

## 架构与迁移计划

后续产品需求见 [ROADMAP.md](ROADMAP.md)。会话改造的设计与切换范围见[扁平会话设计](docs/flat-session-design.md)和[旧代码清理清单](docs/flat-session-cleanup.md)，尚未实施。

当前架构见 [DESIGN.md](DESIGN.md)。通用 Agent SDK、可组合 Harness、Git 工作流与 Goal 的
[候选架构参考](docs/agent-sdk-harness.md)记录此前讨论的职责与约束，不是实施清单。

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
