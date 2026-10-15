# Ash

Ash 是一个 Rust 编写的命令行 coding agent。目前主链路包括：

- Anthropic Messages、OpenAI Chat Completions、OpenAI Responses 三种协议
- 真正的 SSE 增量输出
- 连续对话与工具调用历史
- 默认启用 `read`、`glob`、`grep`、`bash`、`edit`、`write`、`webfetch` 七个内置工具
- 独立子 Agent 的并行委派、结果接收与恢复
- 保留终端原生 scrollback 的 inline TUI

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
正常 TUI 启动只读缓存，后台默认每 24 小时检查；发现更新显示提示，下次启动在进入终端前询问。
选择稍后延后 24 小时，检查失败不打断使用；更新成功后退出，重新启动运行新版本。
自动更新使用 `update.json` 的完整 commit、target 和 SHA-256，清单引用带 commit 的产物；普通开发构建不自动检查。
当前更新库固定依赖 Git commit，未来发布到 crates.io 后可以切换为版本依赖。

## 模型配置

全局模型配置位于 `~/.ash/model.yaml`，运行时偏好位于 `~/.ash/state.json`。
会话存于其下按工作目录划分的 `sessions/`，历史记录在 `~/.ash/history.jsonl`。不读取项目配置。示例：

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

供应商负责共享地址和认证；模型条目的 key 就是发送给 API 的真实模型 ID，也用于 `provider/model` 引用。
`name` 仅用于界面显示，可省略，默认显示模型 key；不再单独填写 `model_id`。
每个模型还可配置上下文窗口和原生请求参数。每个模型的 `protocol` 必填，支持 `anthropic`、`openai`
和 `openai-responses`。`base_url` 沿用 Ash 的服务根地址语义，由适配器追加
`/v1/messages`、`/v1/chat/completions` 或 `/v1/responses`，不要重复填写 `/v1`。
密钥支持完整字符串形式的 `{env:VARIABLE}` 引用；仅选中的模型要求对应变量存在。
未知配置字段、无效协议、空模型 ID、非正上下文窗口和受保护的请求参数会报错。

启动模型依次取 `-m/--model` > `state.json` 的有效 `model` > 按完整标识排序的第一个模型。
没有状态或保存的模型已删除时，默认选择列表第一个。最近记录仅用于列表展示，不参与默认选择。
模型目录在进程启动时加载，修改 `model.yaml` 后需重启服务；运行中的请求继续使用已加载的配置。
空供应商（`models: {}`）会被跳过；整个目录至少需要一个模型。
`model.yaml` 只保存供应商与模型定义，不接受顶层的 `model` 字段。
命令行显式指定不存在的模型会报错。配置解析或校验失败时直接报错。
使用 YAML 模型目录时，配置和命令行均使用完整的 `provider/model`：

```bash
export GATEWAY_API_KEY=...
cargo run -p ash-cli -- --model gateway/your-model-id
```

交互模式输入 `/model` 打开列表，输入文字过滤名称和供应商，
↑/↓ 或 Ctrl+P/Ctrl+N 选择，Enter 确认，Esc 取消。输入 `/mo` 可使用现有 Tab 命令补全。
列表标记当前模型和最近使用的模型；无匹配时可以继续修改搜索词。
切换仅在空闲时允许，保留当前会话历史，同时更新后续请求的连接、参数和上下文窗口。
切换成功后，`/new` 和 Web 新建会话沿用所选模型；`/resume` 使用会话保存的最新配置，
会话、子代理或启动 Skill 引用的模型已被删除时，统一回退到排序后的第一个模型并更新上下文窗口，保留会话历史；
分叉和撤销也使用这一规则。仅修改已有模型的上下文窗口时，恢复会话会使用新窗口；
只要求实际使用的模型凭据有效。独立子代理的角色默认模型使用应用启动时的选择，不随根会话切换。
终端与 Web 共用 `~/.ash/state.json` 中的运行时偏好，不改写 YAML。当前状态格式为：

```json
{
  "model": "gateway/your-model-id",
  "recent_models": ["gateway/your-model-id"]
}
```

`model` 用于下次启动与新建会话，`recent_models` 用于选择列表排序，最多保存十个模型。
保存的模型已从配置删除时默认选择列表第一个。尚无 `state.json` 时使用空偏好，
下一次新建会话或切换模型时写入状态文件。应用不读取 `ash.yaml` 或 `model.json`。
读取或解析状态失败会使启动失败，不覆盖原文件。
保存采用临时文件、同步与原子替换；保存失败时当前切换仍生效，并提示无法记住下次启动的选择。

模型相关 CLI 参数只保留 `-m/--model`，可放在 `run` 前或后。协议、地址、上下文窗口和请求参数
统一在 YAML 中配置；不再读取 `ASH_MODEL`、`ASH_PROTOCOL`、`ASH_BASE_URL`、`ASH_API_KEY`、
`ASH_MAX_CONTEXT_TOKENS` 或 `ASH_MODEL_CONFIG` 作为隐式覆盖。密钥只读取 YAML 显式引用的环境变量。
没有配置模型时会提示配置文件路径，不再回退到内置模型或环境变量模式。

## 运行

配置好 `model.yaml` 并设置其中引用的密钥变量后：

```bash
ash                                  # 使用默认模型
ash -m gateway/your-model-id                 # 指定启动模型
ash run -m gateway/your-model-id "inspect this project"
```

使用源码运行时，将 `ash` 替换为 `cargo run -p ash-cli --`。
`--skill`、`--profile` 和 `run --log` 继续用于对应的非模型功能。

模型上下文窗口默认是 1M token，可通过 YAML 中模型的 `context_window` 设置。
Ash 使用每 4 个 UTF-8 字节约 1 token 的轻量估算，不引入 tokenizer
依赖；该估算用于模型调用前的 context preflight 和自动压缩判断。压缩后仍超过预算时，会保留
已提交的步骤并结束当前 Turn，不再发送超预算的业务请求。Turn 结束后的 `Worked`
行显示本轮所有模型请求返回的输入、输出 token、生成速度和实际工具调用数；服务端未返回
usage 时不会用本地估算回填。

估算输入达到模型上限的 80% 时，Ash 会在正式请求前自动压缩模型上下文。压缩器使用固定
system prompt，在一次不带工具、未指定业务输出上限的独立请求中摘要全部已完成 Turn；当前
正在运行的 input 和 steps 始终留在摘要外。再次压缩只发送旧摘要之后新增的 Turn。原始
JSONL 和会话标题保持完整；内存 `Conversation` 在 checkpoint 落盘后立即释放其覆盖的 Turn，
只保留摘要与之后的 Turn。摘要 prompt 会限制工具文本且不携带附件；工具刚执行完写入会话前
仍有 64 KiB 的运行时上限。交互模式下可用 `/compact` 在空闲时主动更新 checkpoint；压缩
等待期间仍可取消、关闭和查询历史。

单次输出模式：

```bash
cargo run -p ash-cli -- run "inspect this project"
cargo run -p ash-cli -- run --log "inspect this project"  # 额外输出 debug 日志到 stderr，便于排查
```

非交互模式按已提交的 step 输出文本，而不是立即输出每个流式 delta，避免网络重试时将被丢弃的
响应混入 stdout。完成后会向 stderr 输出本轮 token、工具调用和耗时摘要。交互模式仍显示实时预览，
重试时会清除当前未提交的响应。

非交互 `run` 会等待主、子会话的执行、输入队列和消息投递全部完成，并输出消息触发的后续主 turn。
每个已完成 turn 的输出独立换行，避免后续自动回复与上一轮文字粘连。
成功子 turn 由子代理按需调用 `message` 向父会话报告；异常通过 System 通知进入父收件箱。
父会话空闲时，收到的输入按 FIFO 启动后续 turn；运行中可通过 `wait_agent` 收取排队消息。
交互模式持续显示这些后续 turn。

Session 信箱和命令入口不设条数上限。异步 `submit` 在输入持久化后确认接受，
每条输入按 FIFO 执行独立 turn；CLI 在等待接受时保持控制命令与事件可响应。

Session 的 `snapshot()` 同步读取个人状态与统计，`events()` 接收真实执行事件。
快照读取不等待模型或磁盘操作；事件不重放过去的片段。关闭后快照仍可读，事件流在排空缓冲后结束。
TUI 立即接收流式文本，换行与提交边界立即绘制；未换行预览和主、子状态按 350ms 节奏刷新，
标题动画按 100ms 节奏推进，统一等待最近的显示截止时间。全部空闲后停止周期唤醒。

## 项目上下文

Ash 启动时会构建一份精简的系统上下文，包含：

- 内置的 coding agent 工作约定
- 选定角色的职责和工作原则（`--profile`，默认 `default`）
- 当前目录、shell、日期、时区、操作系统和架构
- 已安装工具所属模块提供的说明，包括协作与 Skills 的可选项
- 全局 `~/.ash/AGENTS.md`
- 从 Git 项目根目录到当前目录依次生效的 `AGENTS.md`

规则在启动时按全局、项目根到 cwd 的顺序加入提示词；恢复会从当前文件重新读取。找不到 Git 项目根时只读取 cwd。文件工具不额外发现或检查 `AGENTS.md`，这也不是文件系统沙箱。

### Agent 角色

内置角色位于 `crates/ash-agent/agents/{default,explore,review}.md`，以 Markdown 正文定义
角色指令，frontmatter 只声明非空 `description` 和可选的逗号分隔 `tools` 字符串，不配置模型。
这些文件编译进二进制，当前不从用户 / 项目目录覆盖或热加载。

- `default`：通用开发，默认七个常规工具。
- `explore`：代码定位与关系梳理，初始工具去掉 `write` / `edit`。
- `review`：核实正确性与回归风险，初始工具与 `explore` 相同。

例如 `cargo run -p ash-cli -- --profile review run "review the current changes"`。
角色的工具选择不是安全沙箱：`explore` / `review` 仍可使用 `bash`，显式启用的 Skill 也可增加工具。

普通委派调用 `agent({"profile":"review","prompt":"review the changes"})`；省略 `profile`
使用 `default`，省略 `prompt` 只创建、不执行。后续通过返回的 `agent` 人名调用 `message`；
子代理按需通过 `message` 向 `parent` 报告结果。
角色定义在创建时固定，恢复也不替换为新版同名角色。

可选角色名称与用途由 `agent` 工具根据实际定义自动注入，不在主模块维护另一份名单。
子代理仅安装 `message`，可向 `parent` 发送消息；创建和管理子代理由根会话负责。
Skill 不能重新开放已从子代理工具目录移除的协作工具。

嵌入时使用 `AgentControl::runtime()` 创建主、子 Session，能力策略会按各自身份统一应用于
新建、恢复和 fork。`Runtime::new`、`with_initializer` 与 `initialize` 统一接收配置和
SessionIdentity。`history()` 返回同一执行边界的会话历史与快照，`compact(token)` 显式接收
取消令牌。协作业务锁、通知和内存目录按 root 持有，显示查询只读内存，显示标签由 TUI 格式化。

### Skills

项目 Skill 使用 `.agents/skills/<name>/SKILL.md`，用户 Skill 使用
`~/.agents/skills/<name>/SKILL.md`。发现顺序是内置 Skill、home 用户 Skill、cwd 的
Skill；不扫描父目录或自动定位 Git 根。后加载的同名 Skill 覆盖先加载的，因而 cwd
优先级最高。每个 Skill 目录只读取一层子目录里的 `SKILL.md`，不递归发现 Skill，
也不读取散落的 `.md` 文件。

内置 `skill-creator` 用于创建或更新可复用 Skill，通过 `include_str!` 随二进制发布，
按需调用 `skill({"name":"skill-creator"})` 加载正文。它没有磁盘基础目录或资源文件；
磁盘上的同名 Skill 可以覆盖它。App 在项目执行环境首次组装时发现 Skill；同一环境中新建、恢复或 fork 不刷新技能目录，修改后需重建应用环境（CLI 中重新启动 Ash）。

Skill 格式示例：

```markdown
---
name: review
description: Review changes for correctness
tools:
  - read
  - bash
---
Review the relevant code and report concrete findings.
```

`name` 和 `description` 必填且不能全为空白，`description` 最多 1024 个字符。
无效的磁盘 Skill 会告警并跳过，不阻断其他 Skill 的发现。

使用 `--skill review` 会在启动时加载完整 Skill 指令，并保留可选的模型覆盖行为。
Skill 的 `tools` 现在是对角色初始工具集的追加，不再限制已有工具；省略或空列表不增加工具，
重复名称复用既有实现，未知名称使装配失败。启动 Skill 同样应用于本次 CLI 装配的普通子代理定义。

未显式启用 Skill 时，系统上下文只提供可用 Skills 的名称和描述。模型在任务
匹配时调用 `skill({"name":"review"})`，再获得完整指令、Skill 基础目录和最多 10 个资源
文件路径。对启动时已激活的 Skill，工具只返回资源信息与已加载提示，不重复正文。
`skill` 也是 Agent 层的运行时工具。调用会为当前 Session 追加声明的已注册工具；工具结果持久化后，下一次模型请求才看见新工具。同批调用不能提前使用它们，其他 Session 不受影响。重复激活幂等，未知工具使整次安装失败。运行中不修改模型。Skill 启用状态和追加的工具只保留在内存中；恢复或 fork 后由模型按需重新调用 `skill`。当前启动参数显式指定的 Skill 仍正常安装。

## 会话历史

交互会话按“一会话一文件”保存为 JSONL。CLI 按规范化后的当前工作目录划分会话，
目录为 `~/.ash/sessions/<工作目录 SHA-256>/`，文件名就是 Session ID。同一工作目录
可以列出和恢复自己的会话；其他工作目录不能列出、恢复或删除这些会话。
直接存放在 `~/.ash/sessions/` 的旧布局记录不属于当前格式，不会被读取或迁移。

```text
<session-id>.jsonl
```

普通新会话在第一条输入持久化接受时创建文件；带非空历史的 fork 会立即写入新文件。
子会话在创建时先写首行，再发布协作状态，因此尚未执行任务也能恢复固定角色。
首行 `Init` 保存身份、创建时间、标题及必填的 `config`（固定角色正文、显式提示、模型和上下文预算）。切换模型时追加 `Config`，恢复使用最新配置。根会话标题直接取首次用户输入；子会话取创建时的任务，未指定任务时使用 `New agent`。均不调用模型生成标题。
接受写 `MessageAccepted`，逐条执行写 `MessageStart`，Step 与批量消息消费写在同一 `InboxStep`，最后写 `TurnEnd`；step 同步落盘后才向下一次请求发布新的运行时能力。旧输入 / turn 记录保持可读，新写入需要新版读取器。
`Checkpoint` 保存压缩摘要和必填的累计统计。恢复会截断未封口的 turn；完整空行、未知记录、未知字段（包括嵌套内容和配置）及缺少必需字段的记录都会失败。输入历史中的非法 JSON 行也会使交互启动失败。

Skill 启用状态、动态工具、模块说明和 `AGENTS.md` 内容不单独持久化，也不从历史工具调用重建。
新建、恢复和 fork 共用初始化流程：先确定会话配置，再选择 profile 工具、安装当前启动配置的 Skill 入口与主从工具，并重新生成环境、读取启动目录规则。fork 沿用当前模型配置，临时启用的工具不带入新会话。
模型 ID 随会话保存。协议、密钥、上下文容量和供应商连接由当前配置解析。提示词、工具输出及聊天仍属于持久化内容，不应将敏感数据放入其中。
启动和恢复时读取全局与项目规则，每份 `AGENTS.md` 最多读取 64 KiB。
旧协作存储没有兼容入口或迁移层；新的 `state.json` 保存角色名以选择当前运行配置，固定角色正文只在子会话首行。

协作关闭会取消并等待所有子任务，随后关闭子 Session、释放文件锁。上层删除应使用
`AgentControl::delete_session_tree` 同时清理个人日志和协作状态，调用前先关闭根 Session。
内置 `edit` 与 `write` 在进程内串行执行，避免读改写丢更新；该锁不协调 shell 或外部进程。
对已存在的符号链接修改目标文件并保留链接；断开的符号链接明确报错。

`/new` 和 `/clear` 使用相同逻辑：切换到使用应用默认模型的新 Session，并清空当前终端 scrollback。原 Session 继续由 App 保活，不因切换而关闭。`/status` 显示当前会话的模型、协议和工作目录。`/exit` 退出
Ash。`/resume` 会用所选 JSONL 的最新摘要和之后的消息重建内存与终端 scrollback。
`/undo` 会把最近一轮（上一条用户输入及其回答）从模型会话历史和终端 viewport 中移除，
并把该输入恢复到输入框，便于修改后重新提交。`/fork` 会列出当前会话的历史用户输入；
选中后创建一个新的 fork Session，继承该输入之前的消息，并把所选输入恢复到输入框。
原 Session 的内存历史和 JSONL 都不会改变。`/resume` 重用已运行实例；退出通过 App shutdown 关闭所有保留的会话树。
共享 `ash-app` 管理配置、模型、项目登记和执行环境；项目目录与名称保存到 `~/.ash/projects.json`，会话仍使用既有目录哈希映射。
通过 `/new` 或 `/clear` 建立的 Session 会立即获得 ID，但在第一条用户消息发出前不会
创建文件；会话列表中的创建时间取第一次持久化记录，会话名称取第一条有效用户消息。
`/model`、`/resume` 和 `/fork` 共用一行一个选项的选择菜单。筛选词显示在现有输入框位置，支持键入、粘贴、左右移动和删除；方向键选择，Enter 确认，Esc 或 Ctrl+C 退出。无匹配时可继续编辑，退出后保留原输入草稿。输入框的跨进程
历史单独保存在 `~/.ash/history.jsonl`。

## Web 界面

```bash
cargo run -p ash-cli -- web --port 8080
```

默认监听 `0.0.0.0:8080`，本机访问 `http://127.0.0.1:8080`，其他机器通过服务器 IP 访问。
`--port 0` 可自动分配端口。Web 与 CLI/TUI 复用 `ash-app` 和同一套 Session 运行时；
前端使用 SolidJS、TypeScript 和 Vite，编译时需要 Node/npm；运行时页面、图标、字体与代码高亮资源全部嵌入二进制，无 CDN 依赖。Web 项目列表初始为空，手动打开服务器上的已有目录；
列表保存在当前浏览器，不自动导入 CLI 项目。移出列表不会删除文件、历史或停止任务。

界面已接入真实 API：左侧登记项目与创建/恢复会话；中间显示历史、思考、流式回复和
可展开的工具参数/结果，并支持排队发送、停止及会话右键菜单中的压缩；右侧显示根会话与直属 Agent 的
实时状态、队列和当前输入。消息流从会话输入与已提交工具结果提取事实，不根据空闲状态推断消息消费。
对话、导航和状态面板各自限制在视口内；阅读历史时保留滚动位置，“回到底部”恢复跟随。
默认主题跟随系统，支持手动选择亮色/暗色并保存偏好；系统主题变化会实时生效。
项目名旁的 `+` 打开本地草稿，首次发送非空消息时才创建会话；草稿按项目保留，刷新不创建空会话。
项目与会话支持右键、长按及 `Shift+F10` 菜单。浏览器切换页面保留服务端执行，不需要关闭会话。

SSE 重连先替换历史基线，再应用增量事件。浏览器断线不取消已接受的消息，发送结果不确定时
重试相同消息会复用提交 ID。被其他进程占用的会话返回明确提示，重连最多尝试三次。子 Agent 的完整执行轨迹、Explorer 与 Git 面板尚未接入。
接口与前端验证方式见 [`web/README.md`](web/README.md)。

## 协作

根会话按任务需要创建独立子代理、派发任务并交换消息。

| 工具 | 参数 | 作用 |
| --- | --- | --- |
| `agent` | `profile="default"`, `prompt?` | 根创建子代理；可选 prompt 启动第一项任务 |
| `message` | `agent`, `message` | 根按子名称 / ID 投递，子按 `parent` 投递；正文支持字符串或结构化 Input |
| `agent_status` | `agent?` | 查询子执行状态与排队数 |
| `wait_agent` | `agents?: string[]` | 根等目标全部停止，收取目标的待处理消息，继续当前 turn |
| `remove` | `agent` | 根删除空闲且无排队输入的子会话 |

例如 `agent({"profile":"review","prompt":"独立审查这次修改，需要时用 message 向 parent 发送发现"})` 返回稳定人名，后续使用实际名称，profile 不是地址。发送只等目标持久化接受，不等执行或回复；不打断当前任务。成功子 turn 没有自动报告，由模型自行决定何时发送消息；异常通过明确的 System 通知进入父收件箱。取消不撤销文件修改。

`wait_agent({"agents":["Alice","Bob"]})` 等所选代理；`wait_agent({})` 固定调用开始时的全部直属子代理。空数组与未知目标报错。目标 Idle 且无队列、投递已收尾，或 Closed 时视为停止；不等于业务成功。每个目标返回 `received` / `no_messages`；停止但没消息也立即返回，不要求回复。

等待只收所选代理的待处理 Agent / System 消息，保留来源、身份与图片；用户和其他代理输入仍排队，不提前结束等待。返回工具 Step 提交后继续当前 turn，不通过 Yield 开新 turn。平时输入照常逐条 FIFO 执行。先派发，再单独等待；依赖协作选择适当目标，避免互相等待。

投递采用 best-effort：目标接受后可恢复，接受前崩溃可能丢失，不提供跨 Session 事务或补投。状态保存于项目会话目录的 `collab/<root-id>/state.json`，仅包含身份、人名与角色。消息接受及消费由各自 JSONL 保存；批量预留未提交时回滚原序。恢复保留未消费队列，中断 turn 记为 interrupted，不重放副作用。

App 显式关闭或退出时收尾所有根 / 子会话；界面切换保留执行。所有代理共用文件系统，不提供 worktree 隔离。旧消息与单输入 turn 记录可读，旧多层协作关系格式仍不兼容。

详细契约见 [COLLABORATION.md](COLLABORATION.md)、[DESIGN.md](DESIGN.md)。

## 终端行为

终端失焦时，主会话正常完成且没有排队或提交中的输入，会通知一次「会话名 · 已完成」。
通知统一直接发送 OSC 9，不回退到 BEL 响铃；实际显示由终端支持和设置决定。
取消、失败、历史回放、后台命名和单个子代理完成不会触发通知。不支持焦点报告的终端默认保持静默。

交互界面使用 Ratatui inline viewport，不进入 alternate screen，也不捕获鼠标。终端原生
滚动、选择和复制因此保持可用。尚未完成的流式 Thought、工具与回答存在于本轮 live
viewport；它按实际内容高度增长，填满首屏后在首屏内部跟随最新内容。

收到已经持久化的 `StepCommitted` 后，UI 会用完整 Step 替换当前预览，并立即写入终端
scrollback；`Finished` 只补齐可能遗漏的 Step 和本轮 footer，不重复输出已经提交的内容。
完成历史随后释放渲染缓存，不参与逐帧渲染。resume、fork 和压缩都把当前内存
`Conversation`（可选摘要及其后的 Turn）转换成相同的历史块；resize 使用同一历史块渲染器
按新尺寸清空并重放当前内存内容。日常滚动、选择和复制仍由终端模拟器负责。`/new`、
`/clear` 会同时清除语义历史、可见屏幕和 scrollback，`/resume` 和完成的 `/fork`
则从对应 Session 消息重新渲染历史。

模型提供思考摘要时，`Thinking (Xs)` 和完整思考正文会随 transcript 持续向下滚动。
正文、工具调用或本轮结束后，思考区折叠为一行 `• Thought for Xs`。OpenAI Chat
Completions 兼容接口会识别 `reasoning_content`、`reasoning` 和 `thinking` 字段，
Responses 接口只展示 reasoning summary，不展示原始 reasoning text。
Responses 请求用根会话 ID 作为 `prompt_cache_key`；Anthropic 请求使用顶层
`cache_control: {"type": "ephemeral"}`，不使用会话 ID。这些提示不保证缓存命中。

工具调用使用语义化单行摘要，不直接打印参数 JSON。折叠状态下没有结果正文的连续同名
工具（如 `read`、`skill`、`agent`、`message`）会聚成一个摘要；展开后需要显示正文的
工具会恢复为独立调用。`glob`、`grep` 折叠时显示结果数量，`webfetch` 显示 HTTP 状态和
字符数，因此不参与聚合；三者展开时都显示完整结果。`bash` 始终显示实际命令，不猜测
Shell 意图。聚合只影响展示，底层工具调用、结果和会话记录仍保持独立。

工具输出、bash 命令续行和思考区默认只显示少量行（折叠模式，5 行预算，超长时保留
头尾加省略号）。按 `Ctrl-O` 可全局展开全部内容，再次按恢复折叠；展开状态跨会话保持。
`read` 的成功输出在两种模式下都不显示。

- `Enter`：空闲时提交新一轮；任务运行时向同一 Session 队列提交下一轮
- 输入 `/`：显示斜杠命令补全；继续输入会按命令名或别名过滤
- 补全菜单中 `↑` / `↓`（或 `Ctrl-P` / `Ctrl-N`）：切换选择
- 补全菜单中 `Tab`：补全命令；`Enter`：执行当前选择；空闲时 `Esc`：关闭菜单
- `↑` / `↓`：输入历史
- `PageUp` / `PageDown`：按页浏览当前 live turn
- `Ctrl-Home` / `Ctrl-End`：跳到当前 live turn 顶部或底部
- `Ctrl-O`：在所有可见工具输出与思考区之间切换折叠（5 行预览）与完整展开
- 鼠标滚轮和终端原生快捷键：浏览已完成的 scrollback
- 任务运行时按一次 `Esc`：撤回未完成的响应块并中断当前轮；已经提交的 Step 保留在历史中，
  尚无完成 Step 且没有后续排队任务时撤销整轮并把原问题恢复到输入框
- 任务运行且输入框为空时 `Ctrl-C`：取消当前 Turn；有草稿时先清空输入
- 空闲且输入框为空时 `Ctrl-C` 或 `Ctrl-D`：退出
- `exit`：退出

运行中提交的消息会创建独立 Turn，由 Session 按接收顺序执行。排队输入只在对应 Turn
真正开始时进入终端历史，不会切断当前流式回答。`Esc` 不会反向撤销已经由
工具写入文件系统的修改。斜杠命令始终显示；运行中输入 `/new`、`/clear`、`/resume`、
`/undo`、`/fork` 或 `/compact` 时，命令不会发出，输入会保留，界面不显示额外状态。
`/status` 同样会被阻止，只有 `/exit` 会直接结束程序。`/undo` 会移除最近一轮并恢复其输入，
但不会撤销工具副作用。`/fork` 不会修改原 Session；它会从所选输入之前的历史创建新
Session，随后重放继承的历史并恢复该输入。

## 开发检查

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

当前架构和约束见 [DESIGN.md](DESIGN.md)。

Rust 嵌入 API 的兼容性影响和迁移方式见 [MIGRATING.md](MIGRATING.md)。
