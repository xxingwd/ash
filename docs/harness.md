# Item 会话的宿主能力

`App::open(config, models)` 打开 v54 数据目录。使用 `App::open_with_harness(config, models, harness)` 为普通会话提供工具和扩展。默认宿主加载内置能力。使用 `Harness::custom` 时只注入调用方指定的工具和扩展，不自动加载工作区指令、技能或 MCP。Bot 与子会话使用各自的能力边界。

使用 `App::create_session_with_config` 固定模型、Profile 和系统指令。相同 ID 重试必须匹配完整定义。运行时执行器不写入数据库，重启需要重新注入。Profile 指定的工具缺失时，执行在调用模型前失败。再次启动和恢复不会重放这条消息。

扩展通过 `prepare` 返回自己当前的上下文和工具，两者可独立提供。自定义 `Section` 使用扩展的 `id()` 作为 `source`，在同一来源下用非空、唯一的 `key` 区分段落。完整快照省略旧段落会撤销它。`tools: None` 保留本次执行已有的工具贡献，`Some` 完整替换该来源的工具。工具选择由 Profile 约束，示例见 [harness.rs](../crates/ash-app/examples/harness.rs)。

需要在工具执行前复查的扩展实现 `revalidate_before_tools()` 并返回 `true`。Engine 在 `ToolBatch` 边界调用同一个 `prepare`。未选择复查的来源保留原值。内置项目指令、Skills 和 MCP 都启用复查。

Engine 统一比较已确认的上下文。首次准备把有效值写入私有基线和系统提示词，之后只追加变化。重启回放使用冻结内容，下一次观察再与当前扩展比较。固定指令写入会话定义，`core` 和 `profile` 由 Agent 提供。

发送时通过 `app.read_session(id)` 读取已选分支，以 `send` 提交带稳定 ID 的输入。首条输入与普通会话一起创建可用 `app.start_session`。使用 `app.drain` 等待当前授权的工作结算，使用 `app.stop` 停止整个根会话及其成员。

- `cargo run -p ash-app --example harness` 验证两个 Profile 的工具隔离。
- `cargo run -p ash-app --example collaboration` 验证已接收的来源消息、并行创建子会话、幂等回执和跟进。
- `cargo test -p ash-app --test harness` 检查工具重注入、扩展准备和取消。

## 插件与共享任务

`ash_app::plugin::Plugin` 的生命周期与一次 App 打开和关闭一致。嵌入方按需注册，重启时重新提供相同的插件。CLI 在 `ash web` 和 `ash run` 中默认注册 Task。

```rust
let harness = ash_app::Harness::default().with_plugin(ash_task::TaskPlugin);
let app = ash_app::App::open_with_harness(config, models, harness).await?;
```

1. 按注册顺序调用 `setup`。插件名必须非空且唯一。通过 `Context` 注册工具、共享扩展或按 Profile 构造的执行级扩展。默认的 `workspace` 插件在这里注册项目指令、Skills 和 MCP。
2. 普通会话执行结算、启动时恢复被中断的执行、用户显式恢复后，宿主对空闲分支调用 `on_idle`。按注册顺序取第一个 `Some(Continuation)`。每个回调限时 10 秒，宿主在入队前复查分支、队列、停止状态、权限和插件版本。回调可能被取消，不能假定一定会执行下一轮。
3. 按逆序调用 `shutdown`。若初始化失败，已尝试初始化的插件也会逆序清理。

`Context::storage()` 按插件名和根会话隔离状态。工具用 `load` 读取快照，用 `save` 根据原版本提交最多 1 MiB 的 JSON。并发冲突返回错误，调用方重新读取后再决定如何修改。复制会话只复制已提交的消息，不复制插件状态。

| 工具 | 行为 |
| --- | --- |
| `task_create` | 创建 `pending` 任务，可用 `parent_id` 拆分工作 |
| `task_update` | `start` 认领或恢复，`assign` 由根会话分配，`edit` 编辑，`block` 填写原因，`complete` 或 `cancel` 关闭 |
| `task_get` / `task_list` | 查看单项或共享列表 |

例如，`task_update` 接受 `{"id":1,"change":{"action":"start"}}` 或 `{"id":1,"change":{"action":"block","reason":"等待用户确认范围"}}`。

分配会使任务回到 `pending`，接手者需调用 `start`。子会话可认领无主任务，之后只能改自己的任务。关闭父任务前先处理未关闭的子任务。
Task 仅在本会话当前分支仍有 `in_progress` 工作，且正常结束、达到输出上限、中断、超时、崩溃恢复或显式恢复时请求续跑。它不从对话推断等待状态。需要用户决定时先调用 `block`，答复后再 `start`。每条自动续跑链最多追加三轮，达到上限保留任务。新输入、显式恢复或崩溃恢复重新计数。正常重启不会扫描任务列表并唤醒所有会话。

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

App 按会话的当前分支在内存中保存数据，最多 1024 个键，键和 JSON 值合计最多 4 MiB。复制、切换分支、重启不会继承缓存。独立内存 SDK 的缓存随一次运行释放。不要把缓存用于长期保存数据。

前台和后台共享 2 分钟截止时间、32 MiB QuickJS 内存、64 次子调用、1 MiB 工具名与参数、64 KiB 文本和 8 张共 4 MiB 的图片预算。每个脚本最多 8 个后台回调和 64 次通知。进程最多同时运行 4 个脚本。取消、超时或执行异常中断时，未完成的回调不会重新启动。子工具自身的超时策略继续生效。
