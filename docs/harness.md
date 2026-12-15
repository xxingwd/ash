# Item 会话的宿主能力

`App::open(config, models)` 打开 v48 数据目录。使用 `App::open_with_harness(config, models, harness)` 为普通会话提供工具和扩展。默认宿主加载内置能力。使用 `Harness::custom` 时只注入调用方指定的工具和扩展，不自动加载工作区指令、技能或 MCP。Bot 与子会话使用各自的能力边界。

使用 `App::create_session_with_config` 固定模型、Profile 和系统指令。相同 ID 重试必须匹配完整定义。运行时执行器不写入数据库，重启需要重新注入。Profile 指定的工具缺失时，执行在调用模型前失败。再次启动和恢复不会重放这条消息。

扩展上下文受 v48 记录类型限制。任意自定义 Section 会被拒绝。固定指令可写入会话定义。声明工具权限时使用 Profile，示例见 [harness.rs](../crates/ash-app/examples/harness.rs)。

发送时通过 `app.read_session(id)` 读取已选分支，以 `send` 提交带稳定 ID 的输入。首条输入与普通会话一起创建可用 `app.start_session`。使用 `app.drain` 等待当前授权的工作结算，使用 `app.stop` 停止整个根会话及其成员。

- `cargo run -p ash-app --example harness` 验证两个 Profile 的工具隔离。
- `cargo run -p ash-app --example collaboration` 验证已接收的来源消息、并行创建子会话、幂等回执和跟进。
- `cargo test -p ash-app --test harness` 检查工具重注入、扩展准备和取消。
