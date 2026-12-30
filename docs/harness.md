# Item 会话的宿主能力

`App::open(config, models)` 打开 v54 数据目录。使用 `App::open_with_harness(config, models, harness)` 为普通会话提供工具和扩展。默认宿主加载内置能力。使用 `Harness::new()` 时只注入调用方指定的工具和扩展，不自动加载工作区指令、技能或 MCP。Bot 与子会话使用各自的能力边界。

使用 `App::create_session_with_config` 固定模型、Profile 和系统指令。相同 ID 重试必须匹配完整定义。运行时执行器不写入数据库，重启需要重新注入。Profile 指定的工具缺失时，执行在调用模型前失败。再次启动和恢复不会重放这条消息。

扩展通过 `prepare` 返回自己当前的上下文和工具，两者可独立提供。自定义 `Section` 使用扩展的 `id()` 作为 `source`，在同一来源下用非空、唯一的 `key` 区分段落。完整快照省略旧段落会撤销它。`tools: None` 保留本次执行已有的工具贡献，`Some` 完整替换该来源的工具。工具选择由 Profile 约束，示例见 [harness.rs](../crates/ash-app/examples/harness.rs)。

需要在工具执行前复查的扩展实现 `revalidate_before_tools()` 并返回 `true`。Engine 在 `ToolBatch` 边界调用同一个 `prepare`。未选择复查的来源保留原值。内置项目指令、Skills 和 MCP 都启用复查。

Engine 统一比较已确认的上下文。首次准备把有效值写入私有基线和系统提示词，之后只追加变化。重启回放使用冻结内容，下一次观察再与当前扩展比较。固定指令写入会话定义，`core` 和 `profile` 由 Agent 提供。

发送时通过 `app.read_session(id)` 读取已选分支，以 `send` 提交带稳定 ID 的输入。首条输入与普通会话一起创建可用 `app.start_session`。使用 `app.drain` 等待当前授权的工作结算，使用 `app.stop` 停止整个根会话及其成员。

- `cargo run -p ash-app --example harness` 验证两个 Profile 的工具隔离。
- `cargo run -p ash-app --example collaboration` 验证已接收的来源消息、并行创建子会话、幂等回执和跟进。
- `cargo test -p ash-app --test harness` 检查工具重注入、扩展准备和取消。

## 插件与共享任务

每次打开 App 都会创建一组插件实例，由各会话共享。重新打开数据目录时需要重新装配。嵌入方可以从空宿主开始，逐个启用能力。

```rust
use ash_app::{plugin::{Collaboration, Schedules, WebFetch, Workspace}, Harness};

let harness = Harness::new()
    .with_settings()
    .plugin(Workspace::default())
    .plugin(WebFetch)
    .plugin(Collaboration)
    .plugin(Schedules::Prompts)
    .plugin(ash_task::TaskPlugin);
let app = ash_app::App::open_with_harness(config, models, harness).await?;
```

`with_settings()` 使用产品的角色与模型设置，独立于 Workspace。`Harness::default()` 启用这些设置及下表中的默认插件。Web 服务与非交互 CLI 共用 `ash_web::product_harness`，在此基础上注册 Task、ProjectManagement 和 GitWorktree。仅需要 Task 的嵌入方可用 `Harness::default().plugin(ash_task::TaskPlugin)`。

| 插件 | 默认宿主 | 职责 |
| --- | --- | --- |
| `Workspace` | 启用 | 项目指令、Skills、MCP 与文件读写和搜索 |
| `WebFetch` | 启用 | 提供 `webfetch` |
| `Terminal` | Linux 启用 | 提供 `exec_command` 和 `write_stdin` |
| `Collaboration` | 启用 | 按根会话与子会话身份绑定协作工具 |
| `Jobs` | 按需 | 通过 `Jobs::default().with_job(...)` 注册本地后台作业，Bot 不提供此工具 |
| `Schedules` | `All` | `Prompts` 只调度提示词，`All` 同时调度脚本。未安装时不执行定时任务 |
| `TaskPlugin` | CLI 启用 | 持久化共享任务并对空闲会话提出续跑请求 |
| `ProjectManagement` | CLI 启用 | 允许获授权的 Bot 创建项目 Agent、派活和接收报告 |
| `GitWorktree` | CLI 启用 | 为新分支创建工作树并在执行前验证绑定 |

嵌入方通过 `Harness::default().plugin(ash_worktree::GitWorktree)` 注册工作树提供者。调用 `App::create_session_with_options` 或 `App::start_session_with_options` 时，可通过 `SessionOptions` 指定 [Git 分支](workspaces.md)和新建子 Agent 的模型。默认目录无需该插件。未注册提供者时，请求新分支或执行已有工作树会话会报错。

### 生命周期

1. 按注册顺序调用 `Plugin::setup`，名称必须非空且唯一。通过 `Context` 注册共享工具、扩展和可选的 `on_idle` 回调。
2. 每次认领输入后，在独立执行任务里调用 `Plugin::prepare`。插件按工作目录、身份和 Profile 贡献本次工具和扩展。Bot 根只允许内置协作插件参与。Stop 可以取消准备，准备失败会结算该次执行，不重放输入。模型请求和工具批次前的动态刷新继续使用 `Extension::prepare`。
3. 普通会话执行结算、启动时恢复被中断的执行、用户显式恢复后，宿主只为注册了 `Context::on_idle` 的插件读取状态。按注册顺序取第一个 `Some(Continuation)`。每个回调限时 10 秒，入队前复查分支、队列、停止状态、权限和插件版本。
4. 按逆序调用 `Plugin::shutdown`。初始化失败时也会逆序清理已尝试初始化的插件。

### 空闲与内存

没有观察者、执行或运行中后台作业的正常会话会释放 `SessionOwner`。仅观察目录不会加载各会话。插件实例和注册信息随 App 保留，Task 列表按需从 SQLite 读取。每个会话最多保留 16 条已结束后台作业的摘要，空闲卸载后最多缓存最近 128 个有摘要的会话。Code Mode 的分支缓存另有进程预算，见下文。

### 插件数据

| 入口 | 范围 | 生命周期 |
| --- | --- | --- |
| `Context::storage()` | 当前插件在这个数据目录中的全局数据 | 跨会话、跨重启 |
| `Execution::session()` | 当前插件在本会话的私有数据 | 删除会话时清理 |
| `Execution::root()` | 当前插件在主会话和子会话之间的共享数据 | 删除根会话时清理 |
| `Execution::state::<T>()` | 按插件和类型隔离的 `Arc<T>` | 会话卸载时宿主释放引用 |

前三种入口都返回 `Storage`。在 `setup` 中取得的全局句柄可供后台工作使用。执行级句柄只在当前执行有效，工具可用 `for_tool(&ctx)` 绑定本次调用的取消信号。即使调用方是根会话，`session()` 和 `root()` 仍各自独立。复制会话只复制已提交的消息，插件状态另起一份。临时状态要求 `T: Default + Send + Sync + 'static`，插件自行保留的强引用会延长对象寿命。

`get`、`put`、`remove` 按键操作，单条 JSON 最多 1 MiB。缺失的键读取为 `None`。跨记录检查使用 `snapshot()` 和 `put_if_unchanged`，期间同一范围的任何写入都会造成版本冲突。调用方重新读取后再决定如何修改。空闲回调通过 `IdleContext.session` 和 `IdleContext.root` 读取同一时刻的两份快照。

### 共享任务

Task 以任务 ID 为键，每次提交只更新一条任务。创建和更新仍检查共享列表版本，保证父子约束在并发操作时成立。

| 工具 | 行为 |
| --- | --- |
| `task_create` | 创建 `pending` 任务，可用 `parent_id` 拆分工作 |
| `task_update` | `start` 认领或恢复，`assign` 由根会话分配，`edit` 编辑，`block` 填写原因，`complete` 或 `cancel` 关闭 |
| `task_get` / `task_list` | 查看单项或共享列表 |

例如，`task_update` 接受 `{"id":1,"change":{"action":"start"}}` 或 `{"id":1,"change":{"action":"block","reason":"等待用户确认范围"}}`。

分配会使任务回到 `pending`，接手者需调用 `start`。子会话可认领无主任务，之后只能改自己的任务。关闭父任务前先处理未关闭的子任务。
Task 仅在本会话当前分支仍有 `in_progress` 工作，且正常结束、达到输出上限、中断、超时、崩溃恢复或显式恢复时请求续跑。它不从对话推断等待状态。需要用户决定时先调用 `block`，答复后再 `start`。每条自动续跑链最多追加三轮，达到上限保留任务。新输入、显式恢复或恢复执行中断的会话时重新计数。

普通执行有空闲订阅者时，结算事务同时记录待处理的回调。续跑入队会在同一事务内清除标记，回调决定不续跑时由宿主清除。若进程在结算后、入队前退出，重启按原结束原因和续跑次数重新判断。同一个回调在崩溃后可能再次执行，应只返回续跑建议。停止、归档、切换分支、新执行或队列变更会使旧标记失效。正常重启不会扫描所有任务。若续跑已入队但还没被领取，重启后保留原消息，等待用户提交新输入或显式恢复，避免重复入队。

## 工具调用模式

CLI 的 `ash web` 和 `ash run` 默认选择 `code-mode-only`。直接嵌入 Rust SDK 时，`Agent` 和 `Harness` 默认使用 `ToolMode::Direct`。

用 `Harness::default().with_tool_mode(ToolMode::CodeModeOnly)` 配合 `App::load_with_harness(config, harness)` 加载配置中的模型。自带模型时使用 `App::open_with_harness`，内存 Agent 使用 `Agent::with_tool_mode`。模式由宿主在进程内选择，会话不保存该设置。重启后按当前宿主策略执行，已确认的工具记录保持原样。

| 模式 | 模型可见工具 |
|---|---|
| `ToolMode::Direct`（SDK 默认） | 原有工具入口 |
| `ToolMode::CodeMode` | 原有入口和 `exec` |
| `ToolMode::CodeModeOnly`（CLI 默认） | 仅 `exec`，直接请求底层工具会失败 |

每个批次在扩展复查后使用一份经 Profile 筛选的工具目录。列举和调用共用可见性规则，预览、参数解析和收尾复用同一条目。现有工具继续实现 `Tool`，无需单独注册 JavaScript 接口。

- 直接调用通过 `mcp_search` 和 `mcp_call` 访问 MCP 工具。网关预览只显示目标名称，具体参数在详情中查看。
- 脚本通过 `ALL_TOOLS` 查看实际执行器、输入契约 `parameters_schema` 和可选的结构化返回契约 `output_schema`，用 `tools[name](args)` 直接调用，预览由工具本身提供。脚本看不到网关入口，也不能递归调用 `exec`。
- 纯脚本模式免去 MCP 网关构建。两种调用方式都遵守目标工具的超时策略。

`await tools[name](args)` 默认返回含 `text` 和 `attachments` 的工具结果。用 `ToolOutput::json` 声明的结构化结果直接返回 JavaScript 值，包含 `exec_command` 和 `write_stdin`。工具可用 `ToolOptions::with_json_output::<T>()` 从序列化类型生成 `output_schema`。该字段供脚本发现，提供商的工具参数仍只包含输入契约。结构化结果不带附件，序列化后须在 64 KiB 内。普通文本不会被自动解析。脚本投影标记只在当次调用生效，直接调用与持久化仍使用同一份 JSON 文本。失败会拒绝 Promise。并发调用需等待全部结束，可用 `Promise.all` 或 `Promise.allSettled`。脚本退出时会取消仍在进行的子调用，已发生的副作用不会撤销。子调用按独立 Item 记录并关联父项，模型历史只回放外层调用与结果。

### 脚本输出与生命周期

| API | 行为 |
|---|---|
| `text(value)` | 字符串按原样输出，其他值转成 JSON 文本。多次调用以换行分隔。 |
| `image(value)` | 将工具的单个图片附件、base64 图片 data URL 或 MCP 图片块加入结果。 |
| `store(key, value)`、`load(key)` | 使用字符串键读写 JSON 值，每次读取返回独立副本，缺失键返回 `undefined`。 |
| `exit()` | 提前结束当前脚本或回调，保留已收集的输出。 |
| `notify(value)` | 把非空进度消息立即送入会话队列，模型在下一次接收输入时读取。 |
| `background(async () => { … })` | 前台成功后按注册顺序执行回调，保留闭包。每个回调独立收集输出，完成或失败后自动入队，无需轮询。 |

模型可以在后台回调运行时继续工作。若模型先结束回复，执行器保留收件箱，收到消息后继续推理。脚本消息标记为 `script`，携带原始 `exec` 的 Item ID。后台工具记录在脚本完成后由执行器在模型请求边界提交。回调内可用 `Promise.all` 并行调用工具，不能递归注册后台回调。

App 按会话的当前分支在内存中保存数据，最多 1024 个键，键和 JSON 值合计最多 4 MiB。所有活动和空闲分支共享 64 MiB 的进程预算，每个非空缓存另计 512 字节，每个键另计 128 字节。超限时拒绝新增或扩大写入，保留已有数据。复制、切换分支、重启不会继承缓存。独立内存 SDK 的缓存随一次运行释放。不要把缓存用于长期保存数据。

前台和后台共享 2 分钟截止时间、32 MiB QuickJS 内存、64 次子调用、1 MiB 工具名与参数、64 KiB 文本和 8 张共 4 MiB 的图片预算。每个脚本最多 8 个后台回调和 64 次通知。进程最多同时运行 4 个脚本。取消、超时或执行异常中断时，未完成的回调不会重新启动。子工具自身的超时策略继续生效。

### Bot 项目管理插件

嵌入方用 `Harness::default().plugin(ash_project_management::ProjectManagement)` 显式启用。移除注册并重启会停止提供工具，不删除已创建会话。

可信插件在 setup 调用 `Context::enable_for_bot` 声明额外工具名，在 prepare 中用 `Execution::projects()` 获取与当前 Bot 执行绑定的能力。工具只影响当前宿主装配的 Profile，不写入 Bot 持久配置。插件定义工具名称、参数、提示和输出，宿主维护授权检查和原子入队，不向插件提供 SQLite 连接或整个 App。

插件在 setup 中调用 `Context::enable_project_reports()` 后，本插件通过 Projects 提交的独立项目任务才会按输入建立终态回报关系。未启用时只返回入队凭据。回报复用既有 AgentFinished 消息和 Followup 队列，见[项目派活回报](../COLLABORATION.md#项目派活回报)。
