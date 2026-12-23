# Item 会话的宿主能力

`App::open(config, models)` 打开 v50 数据目录。使用 `App::open_with_harness(config, models, harness)` 为普通会话提供工具和扩展。默认宿主加载内置能力。使用 `Harness::custom` 时只注入调用方指定的工具和扩展，不自动加载工作区指令、技能或 MCP。Bot 与子会话使用各自的能力边界。

使用 `App::create_session_with_config` 固定模型、Profile 和系统指令。相同 ID 重试必须匹配完整定义。运行时执行器不写入数据库，重启需要重新注入。Profile 指定的工具缺失时，执行在调用模型前失败。再次启动和恢复不会重放这条消息。

扩展通过 `prepare` 返回自己当前的上下文和工具，两者可独立提供。自定义 `Section` 使用扩展的 `id()` 作为 `source`，在同一来源下用非空、唯一的 `key` 区分段落。完整快照省略旧段落会撤销它。`tools: None` 保留本次执行已有的工具贡献，`Some` 完整替换该来源的工具。工具选择由 Profile 约束，示例见 [harness.rs](../crates/ash-app/examples/harness.rs)。

需要在工具执行前复查的扩展实现 `revalidate_before_tools()` 并返回 `true`。Engine 在 `ToolBatch` 边界调用同一个 `prepare`。未选择复查的来源保留原值。内置项目指令、Skills 和 MCP 都启用复查。

Engine 统一比较已确认的上下文。首次准备把有效值写入私有基线和系统提示词，之后只追加变化。重启回放使用冻结内容，下一次观察再与当前扩展比较。固定指令写入会话定义，`core` 和 `profile` 由 Agent 提供。

发送时通过 `app.read_session(id)` 读取已选分支，以 `send` 提交带稳定 ID 的输入。首条输入与普通会话一起创建可用 `app.start_session`。使用 `app.drain` 等待当前授权的工作结算，使用 `app.stop` 停止整个根会话及其成员。

- `cargo run -p ash-app --example harness` 验证两个 Profile 的工具隔离。
- `cargo run -p ash-app --example collaboration` 验证已接收的来源消息、并行创建子会话、幂等回执和跟进。
- `cargo test -p ash-app --test harness` 检查工具重注入、扩展准备和取消。
