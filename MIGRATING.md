# 从新数据目录启动 Ash

本次是破坏性更新。Ash 只使用 **SQLite schema 54 和 RPC 25**。不提供旧库导入、升级或降级。会话、附件、队列、Bot、定时任务及其运行记录均从空库开始。

schema 54 新增 `plugin_state`，按根会话和插件名保存带版本的 JSON 状态。自动续跑消息的正文和预览保存来源 `plugin` 及连续次数 `attempt`。schema 53 及更早的数据库会被只读拒绝，原文件保持不变。

schema 53 为脚本通知和后台结果保存来源 `script` 与 `parent_tool_id`，后台子调用可以晚于父项所在批次提交。运行中的脚本和 `store()` 的内容不随重启恢复。

schema 52 新增命令完成通知。消息正文与预览共同保存 `source: "command_finished"` 及原命令的 `command_id`，复制历史和重启都不会恢复命令或重发通知。

公开工具 Item 保留父调用关系。`items.body.member.parent_tool_id` 与 `items.preview.parent_tool_id` 必须一致。直接调用填 `null`，脚本子调用填所属 `exec` 的 Item ID。

## 启动

1. 为新版选择独立的数据目录，按 [README](README.md) 配置其中的 `model.yaml`。可沿用 `model.yaml`、`engines.yaml` 和 `extensions.json` 等配置，勿复制数据库及其日志文件。
2. 用新目录启动服务，例如 `ash web --data-dir "$HOME/.ash-new" --host 127.0.0.1`。非交互命令同样接受 `--data-dir`。不指定目录时仍使用默认目录。
3. 使用随服务端构建的 Web 客户端。浏览器草稿保存在同源 IndexedDB，独立于服务端数据库。使用新的浏览器配置文件可获得空白的本地状态。

## 存储边界

`App::load`、`App::load_with_harness`、`App::open` 和 `App::open_with_harness` 使用同一[数据库入口](crates/ash-app/src/storage/database.rs)。持有 `ash.lock` 后，缺失或空白的 `ash.sqlite3` 直接执行[当前建库 SQL](crates/ash-app/src/storage/schema.sql)。已有库必须通过只读版本和结构检查才会打开写连接、恢复或调度。版本不符或结构异常时启动失败，程序不会重置已有库。手动修改 `user_version` 无法转换数据。

## 接口变化

- Linux 默认 Harness 用 `exec_command` 和 `write_stdin` 替换 `bash`、`terminal_exec` 和 `terminal_list`。同步修改自定义 Profile、Skill 和脚本中的工具名及参数。每次启动使用独立 Shell，旧 ID 不能复用。Code Mode 脚本直接读取命令结果字段，移除对命令返回值的 `JSON.parse(result.text)`。详见 [AI 命令会话](docs/ai-processes.md)。
- 直接构造 Rust 的 `ToolDefinition` 或 `ToolOptions` 时，文本工具填写 `output_schema: None`。结构化工具可用 `ToolOptions::with_json_output::<T>()` 声明 Code Mode 返回类型，执行时用 `ToolOutput::json` 返回同一类型。
- Rust 扩展统一通过 `prepare` 提供快照。原来实现 `before_tools` 的扩展需要改为在 `revalidate_before_tools()` 返回 `true`，在 `prepare` 中根据 `PrepareBoundary::ToolBatch` 执行复查。默认跳过复查，保留已确认的状态。
- Rust 宿主通过 `ContextItem.changes` 读取变化类型。RPC 25 保留 `context.text`，由 Web 服务端根据这些类型生成公开简介。
- `initialize` 只接受 `protocol_version: 25`。消息及队列条目删除 `reply_to`，协作来源直接包含 `session_id` 与 `item_id`。工具 Item 删除恒为假的 `waiting_for_agent`，进度事件只更新阶段和预览。详见[协议](PROTOCOL.md)。
- Rust 宿主使用 `App` 提交、观察和读取 Item。旧 Turn 存储类型与预览宿主入口已删除。引擎的 `ItemBody::Message` 直接携带一项 `MessageContent`。用户输入仍可包含多段文字与图片。
