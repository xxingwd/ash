# Ash

Ash 是 Rust 编写的 coding agent：支持 Anthropic Messages、OpenAI Chat Completions 和
Responses 的流式模型接口，文件/shell 工具、持久会话、直属子 Agent 协作，以及内嵌 Web 界面。

新版本使用 SQLite + 单 Runtime + WebSocket JSON-RPC。Session 是持久数据，Agent 只在回合
执行时存在；页面状态和输入调度均由事件推进。初期提供 Web 与非交互 CLI，TUI 延后作为普通
RPC 客户端实现。旧 actor、JSONL 业务存储、会话 REST/SSE 和旧 TUI 已删除。

当前源码已实现 Copy / Fork、完整会话订阅并删除 Undo；验收记录见 [todo.md](todo.md)。
这是破坏性替换，SQLite schema 为 3，自动升级 schema 2，不导入更早旧会话；本地验证不等于远程 Release 已发布。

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
        name: Coding Model
        context_window: 200000
        options:
          reasoning:
            effort: high
          max_output_tokens: 8192
```

模型 key 是 API 的真实模型 ID，引用格式为 provider/model。name 仅用于显示；protocol 必填，
支持 anthropic、openai 和 openai-responses。base_url 是服务根地址，适配器追加 /v1/messages、
/v1/chat/completions 或 /v1/responses，不要重复填写 /v1。API 密钥可使用完整的 {env:VARIABLE}
引用；只要求实际选择的模型凭据有效。未知配置字段和无效参数明确报错。

启动选择依次为 --model、数据库中的有效默认模型、排序后的第一个模型。配置在启动时加载，
Web 保存模型配置后更新可用模型，后续 Turn 使用新配置，活动 Turn 保留原执行环境。模型选择只在会话无活动 Turn 时修改，含装配和压缩阶段。

## 运行

```bash
ash --help
ash web --host 127.0.0.1 --port 8080
ash run -m gateway/your-model-id "inspect this project"
cargo run -p ash-cli -- run "inspect this project"
```

没有子命令时显示帮助，不启动旧 TUI。run 按确认的 Output 输出，等待根范围执行/队列完成；
Ctrl+C 停止范围并退出。未确认预览不会混入 stdout。文件工具以工作目录解析相对路径，允许
绝对路径及目录外访问；shell 使用进程权限执行。工作目录不是沙箱。

Web 通过“打开项目”登记已有服务器目录。登记是服务端持久事实，多个浏览器共享；移除项目仅
隐藏导航，重新打开相同目录恢复原登记。首条非空输入才创建 Session，未发送草稿留在浏览器。
页面断开不取消任务；后台断开后，前台重连以新快照同步，不自动发草稿或恢复停止的队列。
开发使用 task dev 或见 [web/README.md](web/README.md)。

## 会话与恢复

Session 保存配置、引用和标记；Turn 表示一次已认领执行；Entry 为 Input / Output / Summary。
send 成功即已持久入队，无 Accepted 或操作回执。认领前可撤回用户输入；认领后按 TurnId
取消。stop 等待根范围收尾并保留 Pending；resume 只继续这些未处理输入。

Copy 全量复制会话，Fork 复制到所选历史位置，都创建独立新 Session，原会话及
分支点之后的记录完整保留。“从这里重新开始”使用 Fork before Input，在新会话填回草稿，
不自动发送。删除 Undo / Redo，不移动历史指针。复制不自动运行 Pending，不回滚文件 / 命令，
也不重发历史协作消息。
会话只有正常与归档两种状态；归档控制导航，取消归档不自动运行。丢弃会话会停止并永久删除会话及子 Agent，设置中的“归档会话”支持取消归档和永久删除。

宿主重启把未完成 Turn 记为 Interrupted，保留已提交输出和 Pending；不会重跑工具或自动
启动队列。外部工具效果与 SQLite 不构成分布式事务，崩溃前已发生但尚未提交的效果可能存在。

上下文使用最新 Summary + 未覆盖后缀，覆盖边界与摘要插入顺序分离。当前交换和最近完整交换
不被摘要吞掉；摘要确认后才替换内存前缀。模型调用前检查上下文预算，达到阈值时自动压缩；
空闲时也可手动压缩。订阅返回完整公共会话状态，后续只推变化；没有首屏截断、补读依赖
和客户端事实淘汰。模型上下文预算不限制用户能看到的历史，渲染优化不应丢弃状态。

## 项目规则、角色、Skills 与 MCP

提示词按全局 ~/.ash/AGENTS.md、Git 根到工作目录的 AGENTS.md 顺序装配；没有 Git 根时只读
工作目录。每个 Turn 使用新的 Agent 和上下文，有界缓存仅复用项目环境/模型等资源。
--profile 支持 default、explore、review；角色选择工具，不构成安全隔离。

Skills 从内置、~/.agents/skills、工作目录 .agents/skills 发现，同名后者覆盖前者。Skill 的
SKILL.md 包含 name、description 和可选 tools；按需 skill({"name":"..."}) 加载，--skill 可
指定启动技能。每个 Turn 重新装配环境，磁盘技能或 AGENTS.md 更新在后续执行生效；Web 可重新加载技能，无需重启宿主。
Web 的扩展设置管理 MCP 服务器和禁用技能；MCP 连接、工具和缓存属于资源边界。

## 协作

根使用 agent({"message":"review the changes","profile":"review"}) 创建直属子，返回
session_id；message({"session_id":"...","message":"..."}) 向父或直属子投递。
wait_agent({"session_ids":["..."]}) 等所选已调度工作结束，在工具结果中接收未消费回复。
消息保留源 Turn / Output / ToolCall 和可选回复引用，可直接用于通信视图。

多个 Session 不相互持有内存实体。等待不占模型/普通工具额度；消费与 Output 同事务确认，
取消释放未确认预留。没有伪造的成功/失败消息；结果通过真实 Turn 事实呈现。
详细契约见 [COLLABORATION.md](COLLABORATION.md)。

## 开发检查

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
npm --prefix web run format:check
npm --prefix web run typecheck
npm --prefix web test
npm --prefix web run build
```

浏览器 fixture 和资源回归命令见 [web/README.md](web/README.md)。架构约束见
[DESIGN.md](DESIGN.md)，网络契约见 [PROTOCOL.md](PROTOCOL.md)，实施记录见 [todo.md](todo.md)。
当前交付单用户本地宿主、多客户端；不包含账号、多租户、看板或多执行宿主。
