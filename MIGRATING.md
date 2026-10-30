# Message/Part 破坏性切换

生产路径已统一到 Message/Part/Branch；不保留旧 Turn/Entry Store、DTO、客户端投影或双读双写。
这是源码与数据库的同步替换，不表示远程发布或实际用户数据重置。

## 数据边界

当前 SQLite schema 为 10。仅支持新建库或同版本库；旧版本（包括 schema 9）和未知版本
原样拒绝，不自动覆盖、删除、导入或迁移。旧 JSON/JSONL 也不读取或自动删除。
保留 model.yaml、extensions.json、AGENTS.md、skills、凭据和真实工作目录。

schema 6 为会话增加 `updated_at`：创建时初始化，新消息入队和执行结束时与消息同事务更新，
保留创建、入队和有效结束时间的最大值，不因时钟回拨而倒退；结束时间不早于执行开始时间。
服务端时间统一为固定 9 位纳秒精度的 UTC ISO-8601 字符串。读取、流式输出和元数据修改不更新。
根会话与归档列表按最近活动降序，子 Agent 按创建时间升序，活动不提升父会话。
旧库需要显式新 data-dir；启动和正常读写不保留历史时间聚合或兼容回填路径。

schema 5 将所有类型化图片统一保存到 `part_images` 的 BLOB，包括工具附件和结构化 Agent
输入；Part JSON 仅保存 MIME、文本和图片占位。读取所选消息后批量读取 Parts 与图片，不逐条
补查，不加载无关分支图片。schema 4 同样拒绝打开，需要显式新 data-dir。

2026-10-20 图片存储回归：确认失败回滚图片、重启恢复、Fork 共享图片、Copy 独立保留及来源删除
均有测试。release 隔离 fixture 的同一路径读取在扩展兄弟分支前后都是 4 条 SQL、4,005 行结果、
0 次 full-scan step，约 16.3 / 16.4 ms；2,000 个空分支约 130 ms。图片批量查询增加固定一条
SQL，查询次数不随消息数或分支数增长。该数字来自内存 SQLite，不代表磁盘延迟。

切换部署时停止旧宿主，备份旧数据，以显式新 data-dir 启动同版本二进制与前端，复制必要配置并
重新登记项目。不要让运行中的旧进程继续服务新页面；不要把业务重构当作删除实际数据的授权。
本轮只用独立临时目录验证，没有切换用户运行中的服务。

schema 7 将 Summary 统一为必需的 progress：Running 只有开始时间，Finished 才携带正文、
覆盖位置和耗时，Failed/Cancelled 保存终态耗时及对应错误。只有成功摘要的覆盖范围生效；
失败和取消记录保留原有模型历史。正常读写没有旧摘要默认值、双格式读取或自动迁移路径，前后端需同步更新，
旧库需使用新的 data-dir。

schema 8 当时增加 Context Part、Finished Summary 的内部 context 恢复值（该恢复格式已由 schema 10 取代），以及 Agent 请求和创建的
关联/幂等元数据；输入与结果正文仍存 Message/Part。模型协作工具同步替换为 create_agent、
send_message、cancel_request，移除旧 agent/message/wait_agent。Web initialize 改为协议 v2，
旧客户端拒绝连接；前后端必须一起更新。schema 7 不自动迁移，旧库需使用新的 data-dir。
历史未记录的 Context 不从当前文件补造。副本不复制请求路由或任何外部控制权。

schema 9 增加 `message_file_changes`，保存单次执行的文件净变更和按需读取的 patch。
文件变更与执行终态、协作结果入队在同一事务提交；不进入模型上下文，也不属于 Context 类别。
Copy 复制记录与 patch，Fork 共享原消息；重启不推测或补算中断执行的文件变更。旧 schema 8
原样拒绝，旧库需使用新的 data-dir。历史未记录的文件变更不补算。
仓库不再提供旧 schema 的离线迁移脚本。
Web 协议继续使用 v2，Message 增加可选 changes，新增 session/fileChange 只读接口。

schema 10 使用内部 `ContextBaseline` Part 保存初始有效上下文及压缩后的完整最新有效上下文；
后续变化仍追加可见的 `Context` Part，不重写既有前缀。成功压缩将包含保留尾部变化的最新
有效上下文提升为 baseline，并与 Finished Summary 原子确认；旧窗口更新仅从模型投影移除，
持久历史不删除。失败或取消保留原上下文。Summary 不再保存 context，baseline 不进入公开 DTO，
模型中 baseline 使用 `<context kind="...">`，后续更新使用 `<context_update kind="...">`。
无旧格式兼容或自动迁移；schema 9 原样拒绝，需显式使用新 data-dir。

## API 替换

| 原入口/模型 | 当前入口/模型 |
| --- | --- |
| Turn / Entry / Preview | Message / Part；Execution、Delivery 属于 Message |
| TurnId / EntryId / HistorySeq | MessageId / PartId / BranchId；数组顺序，无公开历史 seq |
| send(session,entry,input) | send(branch,message,input)，发送前持久保存确切身份与内容 |
| ForkPoint Before/Through、新建 Session | fork 同 Session 的 Branch，after_message_id 指向共享历史 |
| fork_session | fork / regenerate / edit / select_branch，返回 Snapshot 和可选草稿 |
| Copy / Fork 共用物理复制 | Copy 才物理复制，Fork 只插游标 |
| Snapshot entries/turns/previews | Snapshot messages/branches，完整 Message 替换流式尾部 |
| session/entry | session/message |
| ToolContext turn_id/entry_id/tool_call_id | ToolContext message_id/part_id |

App::load/App::open 仍使用真实 SQLite 和同一 Runtime。先创建项目和 Session，通过 session 查询
selected_branch_id，再预分配 MessageId 调 send。读取、订阅、重连不执行；未知结果重试原身份。
CLI 观察相同 Message，只输出已持久确认的文本 Part，不把临时重试文本写到标准输出。

Copy 创建独立 Session，重映射 Branch/Message/Part 的内部引用，清除 continuation。Fork 不复制
历史、不改变原分支队列；重新生成在触发输入前分支并重新发送；撤回编辑在输入前分支返回草稿。
这些操作不撤销外部工具效果。活动分支切换先校验再取消/收尾，其他客户端接收完整路径 Snapshot。

启动时 Running 消息恢复为 Interrupted，所有调度默认关闭，不恢复临时尾部或重放工具。仍使用
单目录锁、WAL、FULL、事务消费、退出时 await shutdown；独立副本和已投递正文不随来源删除。
模型配置、技能、MCP、文件/Git、终端和更新入口继续使用原职责边界。

## 遗留接口清理

Change 只保留实际发布的事件，删除未使用的 `message_delete`；单条用户输入撤回更新其投递
状态，会话删除使用 `session_deleted`。前端直接导入生成的 `protocol.ts`，不保留旧类型别名、
未使用的预览转换器和 `shell` 工具名展示分支；当前命令工具为 `bash`。
浏览器草稿仅恢复当前 `{text,attachments}` JSON 格式；旧纯文本草稿不再恢复。

Skill 名称统一为 1–64 字符的小写 ASCII 字母、数字及单连字符，不允许首尾或连续连字符，
磁盘 Skill 必须与目录同名。旧名称不再特殊放行；发现无效 Skill 时记录错误并跳过。
删除未使用的 Skill 模型覆盖字段和 `apply_overrides`，模型通过 CLI `--model` 或会话设置选择。
Agent 配置统一使用 `AgentConfig` / `configure`，删除重复的配置 builder、无调用者的
Profile 查询方法及宽松 MCP 加载包装。默认工具超时仍为两分钟，显式禁用超时的工具保持取消控制。
`Agent::with_prompt_context` 只设置工作环境，Instructions 等来源由 `with_extensions` 显式组装。
删除未被 App 使用的 Rust 静态 `ash_agent::install_skills`、`Skill::activate_tools` 与独立 loader
入口；改由 `Skill::prepare(skills, active_name)` 一次返回上下文与候选加载器，交给 Runner 确认后
应用。Skill 的目录与持续正文投影改为准备函数的内部细节。App/Web 的 Git 技能安装入口不变。
`Agent` 不再保存来源工具和已加载技能，执行能力由 Runner 私有 Capabilities 与 State 管理。
Rust 的 `ToolOutput.installed_tools` 替换为 `effects: Vec<ToolEffect>`；技能加载返回
`ToolEffect::SkillLoaded { name, tools }`，不再反读工具调用参数。这些运行期字段均不序列化，
现有数据库和 RPC 无需迁移。所有本地状态变换、目录/投影容量检查和摘要投影检查均提前到提交前；
持久化成功后只替换已验证状态，提交失败不推进能力、上下文、来源版本或压缩计划。
模型预算和重试统一使用 `prepare` 的结果，删除独立的 `estimate_request_tokens` trait 入口，
压缩请求也检查准备后的完整请求预算。扩展配置读取统一校验 MCP 名称和命令，运行时不再绕过校验。

验证 workspace tests、fmt、clippy、前端类型/单元/构建、真实后端浏览器回归和隔离查询性能。
生成 DTO 使用 `cargo run -p ash-web --example export_protocol`；协议见 [PROTOCOL.md](PROTOCOL.md)。
