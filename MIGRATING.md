# Ash 启动时自动迁移数据库

当前使用 **SQLite schema 62 和 RPC 25**。停止旧宿主后，用新版 Ash 和原来的数据目录启动即可。Web、非交互 CLI 及嵌入式 App 共用[数据库入口](crates/ash-app/src/storage/database.rs)。迁移脚本随程序编译，无需单独运行。

| 启动时的数据库 | 处理方式 |
| --- | --- |
| 缺失或空白 | 直接按 [schema.sql](crates/ash-app/src/storage/schema.sql) 建库 |
| schema 54 至 61 | 校验旧结构，备份并逐版迁到 62 |
| schema 62 | 校验后直接打开，不重复迁移或备份 |
| 未标版本的非空库、其他版本或结构不匹配 | 停止启动并保留原库。请使用匹配的 Ash 版本核对，勿手改 `user_version` |

## 备份和恢复

启动先取得 `ash.lock`，只读核对版本及该版本的表、索引、视图和触发器。升级时 Ash 在数据目录中用 SQLite 备份接口保存旧库，包括已提交到 WAL 的记录。请预留一份完整数据库和迁移事务所需的磁盘空间。

全部步骤共用一个写事务。提交前检查新结构和外键，保留名为 `ash.before-v<原版本>-<随机串>.sqlite3` 的备份。备份或迁移失败会中止启动并回滚事务。排除原因后可重新启动。只有升级成功后才进入正常的恢复和调度流程。

备份包含会话等私有数据，请妥善保管。备份只覆盖数据库，配置和工作树需另外保留。如需退回旧版本，请停止宿主，保留当前数据目录，在独立目录恢复相应配置，将升级前的备份复制为 `ash.sqlite3`，使用对应旧版启动。不要混用其它快照的 WAL 或 SHM 文件。备份不含升级后的新写入。

## 各版本的数据处理

| 脚本 | 变化 |
| --- | --- |
| [054.sql](crates/ash-app/src/storage/migrations/054.sql) | 已发布结构的基线，用于在内存中重建旧版结构 |
| [055.sql](crates/ash-app/src/storage/migrations/055.sql) | 插件状态保留原根会话及修订号。Task 按任务 ID 拆分，其它插件文档保存在根共享作用域的 `state` 键 |
| [056.sql](crates/ash-app/src/storage/migrations/056.sql) | 定时任务间隔转为 `trigger`，保留任务 ID、下次执行时间、修订号及运行记录。提示词任务保留启停状态 |
| [057.sql](crates/ash-app/src/storage/migrations/057.sql) | 新增项目 Agent 创建记录 |
| [058.sql](crates/ash-app/src/storage/migrations/058.sql) | 新增派活报告关联 |
| [059.sql](crates/ash-app/src/storage/migrations/059.sql) | 增加 Git 分支和工作树绑定及目录索引。已有会话继续使用原项目目录 |
| [060.sql](crates/ash-app/src/storage/migrations/060.sql) | 新增 `session_child_models` 保存每个根会话的新 Agent 模型选择。原有会话和 Bot 均沿用原默认策略 |
| [061.sql](crates/ash-app/src/storage/migrations/061.sql) | 在首条消息回执中记录创建时的子模型。旧回执保留空值，已切换的会话模型保持不变 |
| [062.sql](crates/ash-app/src/storage/migrations/062.sql) | 在 `session_workspaces` 记录创建分支时选择的基准引用。已有工作树绑定不变，基准引用留空 |

**旧 Bash 定时任务迁移后默认停用。** 原命令转换为 Code Mode 的 `tools.exec_command` 调用，原启用状态、通知策略和超时写在代码注释中。原无限超时改为 30 秒。旧通知模式无法精确复现，默认只记录结果。请在 Bot 的「信息 → 定时任务」检查代码、超时和所需的 `notify(...)` 后重新启用。

## 新增迁移

1. 递增 [SCHEMA_VERSION](crates/ash-app/src/storage/database.rs)。即使只改动持久化 JSON 格式，也要提供转换脚本。
2. 在 [migrations](crates/ash-app/src/storage/migrations/) 新增目标版本的 SQL，例如 `062.sql`，并在 [STEPS](crates/ash-app/src/storage/migrations/mod.rs) 末尾追加 `include_str!("062.sql")`。步骤数量与版本差在编译期核对。保留已发布脚本不变，事务和版本号由宿主管理。
3. 更新新库的 `schema.sql` 和本文。迁移后的 `sqlite_schema` 必须与直接建库一致，包括 SQLite 保存的建表语句文本。
4. 在 [迁移测试](crates/ash-app/src/storage/migrations/tests.rs) 中加入覆盖新旧数据的样例，运行 `cargo test -p ash-app`。使用临时目录验证升级、重启、备份及失败回滚。

## 历史接口调整

插件 Rust API 随 schema 55 切换。原 `Storage::load/save` 调用方在 `prepare` 里通过 `Execution::session()` 或 `Execution::root()` 取得存储句柄，再调用 `get/put/remove`。原 `IdleContext::state` 拆成 `session` 和 `root` 两份只读快照。

schema 53 为脚本通知和后台结果保存来源 `script` 与 `parent_tool_id`，后台子调用可以晚于父项所在批次提交。运行中的脚本和 `store()` 的内容不随重启恢复。

schema 52 新增命令完成通知。消息正文与预览共同保存 `source: "command_finished"` 及原命令的 `command_id`，复制历史和重启都不会恢复命令或重发通知。

公开工具 Item 保留父调用关系。`items.body.member.parent_tool_id` 与 `items.preview.parent_tool_id` 必须一致。直接调用填 `null`，脚本子调用填所属 `exec` 的 Item ID。

## Rust 宿主装配

自定义宿主从 `Harness::new()` 开始，使用 `with_tools`、`with_extensions` 和 `plugin` 注册能力。原先的 `Harness::custom`、`with_plugin` 和 `HostTools` 已移除。需要保留定时执行时显式注册 `Schedules::All` 或 `Schedules::Prompts`。默认宿主继续启用完整调度。

每个 App 独立构造 Harness。插件在 `setup(&mut self, ...)` 中注册 `ctx.on_idle(handler)`，在 `prepare` 中装配执行级扩展。文件工具改用 `ash_tools::file_tools`，网络工具单独调用 `ash_tools::webfetch()`。详见[插件装配](docs/harness.md#插件与共享任务)。RPC 仍为 25。

## 接口变化

- Linux 默认 Harness 用 `exec_command` 和 `write_stdin` 替换 `bash`、`terminal_exec` 和 `terminal_list`。同步修改自定义 Profile、Skill 和脚本中的工具名及参数。每次启动使用独立 Shell，旧 ID 不能复用。Code Mode 脚本直接读取命令结果字段，移除对命令返回值的 `JSON.parse(result.text)`。详见 [AI 命令会话](docs/ai-processes.md)。
- 直接构造 Rust 的 `ToolDefinition` 或 `ToolOptions` 时，文本工具填写 `output_schema: None`。结构化工具可用 `ToolOptions::with_json_output::<T>()` 声明 Code Mode 返回类型，执行时用 `ToolOutput::json` 返回同一类型。
- Rust 扩展统一通过 `prepare` 提供快照。原来实现 `before_tools` 的扩展需要改为在 `revalidate_before_tools()` 返回 `true`，在 `prepare` 中根据 `PrepareBoundary::ToolBatch` 执行复查。默认跳过复查，保留已确认的状态。
- Rust 宿主通过 `ContextItem.changes` 读取变化类型。RPC 25 保留 `context.text`，由 Web 服务端根据这些类型生成公开简介。
- `initialize` 只接受 `protocol_version: 25`。消息及队列条目删除 `reply_to`，协作来源直接包含 `session_id` 与 `item_id`。工具 Item 删除恒为假的 `waiting_for_agent`，进度事件只更新阶段和预览。详见[协议](PROTOCOL.md)。
- Rust 宿主使用 `App` 提交、观察和读取 Item。旧 Turn 存储类型与预览宿主入口已删除。引擎的 `ItemBody::Message` 直接携带一项 `MessageContent`。用户输入仍可包含多段文字与图片。
