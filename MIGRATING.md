# Message/Part 破坏性切换

生产路径已统一到 Message/Part/Branch；不保留旧 Turn/Entry Store、DTO、客户端投影或双读双写。
这是源码与数据库的同步替换，不表示远程发布或实际用户数据重置。

## 数据边界

当前 SQLite schema 为 15。正常启动仅支持新建库或同版本库；旧版本（包括 schema 14）和未知版本
原样拒绝，不自动覆盖、删除、导入或迁移。旧 JSON/JSONL 也不读取或自动删除。
保留 model.yaml、extensions.json、AGENTS.md、skills、凭据和真实工作目录。

schema 15 退役执行级文件快照和总 diff，删除 `message_file_changes` 及其触发器，重算公开消息预算。
工具自身的准确增删行统计、实际文件修改和工作区手动 Git 功能保留。
停止使用目标目录的全部 Ash 进程后，先用 `python3 scripts/migrate-schema15.py --data-dir /path/to/data-dir`
预览，再加 `--apply` 显式执行。脚本取得目录锁并创建完整 SQLite 备份，再在事务中迁移；
退役 patch 仅保留在迁移前备份中，失败全部回滚。schema 14 的历史迁移目标 SQL 已冻结在
`scripts/fixtures/messages-schema14.sql`，旧版本须按原升级链先到 14 再升级到 15。
2026-11-03 已按用户指令将本机 `~/.ash/ash.sqlite3` 从 14 迁移至 15，完整备份和逐表一致性核验记录见 todo14.md；本地新版后端已恢复。过程分页使用 Web 协议 v8；v7 客户端拒绝连接，部署须同时更新前后端。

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
不提供 schema 8 → 9 的自动迁移。
Web 协议继续使用 v2，Message 增加可选 changes，新增 session/fileChange 只读接口。

schema 10 使用内部 `ContextBaseline` Part 保存初始有效上下文及压缩后的完整最新有效上下文；
后续变化仍追加可见的 `Context` Part，不重写既有前缀。成功压缩将包含保留尾部变化的最新
有效上下文提升为 baseline，并与 Finished Summary 原子确认；旧窗口更新仅从模型投影移除，
持久历史不删除。失败或取消保留原上下文。Summary 不再保存 context，baseline 不进入公开 DTO，
模型中 baseline 使用 `<context kind="...">`，后续更新使用 `<context_update kind="...">`。
无旧格式兼容或自动迁移；schema 9 原样拒绝，需显式使用新 data-dir。

若数据库已标记为 schema 10，但读取摘要仍报 `unknown field context`，可使用一次性离线修复：
先运行 `python3 scripts/repair-summary-context.py --data-dir ~/.ash` 预览，停止 Ash 后加
`--apply` 执行。脚本使用同一目录锁，先通过 SQLite backup API 备份，再在事务内将旧摘要的
`context` 拆成紧随摘要的 `ContextBaseline`，保留原 Part ID、附件和覆盖位置。空 context
也保留为空 baseline；已有相同 baseline 时复用，冲突则拒绝。失败回滚，成功后可重复运行。
备份路径会打印到终端。此脚本只修复支持 baseline 的 schema 10 混合数据，不升级旧 schema，
正常启动仍不包含兼容读取或自动迁移。

## 历史：schema 13 与协议 v6

工具预览成为内部 Tool 内容的必需字段，非工具 Part 不再允许携带预览。公开 ToolSummary
只保留 success，删除没有消费者的 targets。已确认 Reasoning 的 finished 明确保存，不再依赖
反序列化默认值。完整参数、结果仍在原行的 input_payload、result_payload，图片仍是独立 BLOB。

已有 schema 12 库使用离线迁移：

```sh
python3 scripts/migrate-schema13.py --data-dir ~/.ash
# 停止使用此数据目录的 Ash 后执行：
python3 scripts/migrate-schema13.py --data-dir ~/.ash --apply
```

迁移取得 ash.lock，创建权限 0600 的 SQLite 完整备份，再在事务内删除 targets、补充已确认
Reasoning.finished，并修正旧版猜算的 Edit 统计：只保留 result_payload 中保存的真实 changes；
没有原始统计时为 null。其余身份、私有参数/结果、图片、Provider 和 patch 保持不变。
外键与完整性检查通过后提交，失败全部回滚，重复执行不改动。
旧 schema 10/11 依次完成 10 → 11 → 12 → 13；该历史版本仅支持 schema 13 和协议 v6；当前需继续升级至 schema 15 / v8，前后端同步更新。
工具详情预算统一为移除图片字节后的结果元数据 JSON 长度，活动态和数据库态含义一致；
图片资源与外层 RPC 响应仍各自执行附件和传输预算。

## 历史：schema 12 与协议 v5

schema 12 进一步将完整工具参数保存到同一 message_parts 行的 input_payload；payload 保存有界
ToolPreview 与完成概要，result_payload 保持完整输出。没有新增详情表，没有双写完整参数。
内部模型上下文、CLI、复制与导出会还原全部输入/输出；公开历史、快照与活动增量只读取预览。

已有 schema 11 数据使用显式离线迁移：

```sh
python3 scripts/migrate-schema12.py --data-dir ~/.ash          # 只预览
# 停止正在使用此数据目录的 Ash 后执行：
python3 scripts/migrate-schema12.py --data-dir ~/.ash --apply
```

脚本复用公共迁移模块的 ash.lock、0600 SQLite 备份和事务流程；补充工具预览、重算 public_bytes，
保留身份、参数、结果、图片、Provider 与 patch；通过外键与完整性检查后提交，失败回滚。
schema 10 先执行前述修复（若需要）和 10 → 11，再执行 11 → 12。当前版本仍需继续执行 12 → 13 → 14，不自动迁移。
历史 Edit 只采用结果中已保存的准确统计，没有统计时省略；新的 Edit 在文件工作线程中从
实际文件前后内容计算，同一行的多次替换不会重复计数。统计最多计算 100 ms，超预算省略可选统计，
文件写入仍遵循原有取消、超时和原子提交契约。

协议 v5 的 ToolProgress、start_tool、finish_tool 使用 preview；session/toolInput 提供完整参数，
session/toolResult 保持输出入口。前后端需要一起更新。工具名展开详情，资源文本跳转；Edit
跳转只补读参数，历史 Read 输出通过展开获取，与当前工作区文件明确区分。
初始历史请求最近 5 条，按视口继续补充；宿主保持单页 20 条及字节预算上限。

2026-11-02 经用户授权，真实 `~/.ash` 已完成 11 → 12；迁移前生成 0600 SQLite 完整备份。
335 个会话、3,187 条消息、66,233 个 Part 及全部关联表与备份的还原摘要一致，
完整性与外键检查通过；16 条待处理输入保留，后端保持关闭。具体备份路径见 todo12.md 文末。

## 历史：schema 11 与协议 v4

schema 11 将 Finished 工具的完整结果移到同一 message_parts 行的可空 result_payload；payload 仅携
完整参数与统一生成的成功/目标概要。Provider 列、part_images BLOB 和历史 patch 保持独立；
part_images 新增 media_type，messages 新增派生 public_bytes 供读取前预算。没有独立结果表或完整/轻量双写。

已有干净 schema 10 库可使用显式离线迁移，不需要丢弃会话：

```sh
python3 scripts/migrate-schema11.py --data-dir ~/.ash          # 只预览
# 停止旧 Ash 后执行：
python3 scripts/migrate-schema11.py --data-dir ~/.ash --apply
```

脚本使用同一 ash.lock，先通过 SQLite backup API 创建权限 0600 的备份，然后在一个事务内拆分
结果、补附件媒体类型与公开字节预算，校验外键和完整性并恢复不可变触发器。失败回滚 DDL 与数据；
schema 11 重复执行不再改动。Part/Message/Branch 身份、原始参数/结果、图片字节、Provider、Context、
协作路由和文件 patch 保留。旧 Summary.context 混合数据必须先按前文修复，不在迁移时丢弃上下文。
此脚本仅支持 10 → 11，正常启动没有兼容读取、自动回填或自动迁移。

协议 v4 的 subscribe 响应仅返回 subscription_id，初始快照和补页经观察流交付。默认读取最近
20 条历史和队首 20 条；工具结果按身份展开读取；普通流式与确认改为 MessageUpdate。前后端必须
统一更新，旧 v1/v2/v3 客户端拒绝初始化。CLI、模型上下文与 Copy/Fork 保留完整内部读取语义。
部署前停止旧进程、备份并迁移，再启动同版本宿主与页面；不能让旧进程继续使用 schema 11。
2026-11-01 经用户明确授权，实际 `~/.ash` 已完成 10 → 11 迁移并恢复协议 v4 宿主。迁移前备份为
`~/.ash/ash.sqlite3.before-schema11-f0571b4785a24ec0851b27d07c7e325e.bak`（0600）。
333 个会话、66,103 个 Part、124 个图片记录、协作路由与 1,775 条文件变更逐表校验一致，
外键与完整性检查通过；没有自动执行保留的待处理输入。

## API 替换

| 原入口/模型 | 当前入口/模型 |
| --- | --- |
| Turn / Entry / Preview | Message / Part；Execution、Delivery 属于 Message |
| TurnId / EntryId / HistorySeq | MessageId / PartId / BranchId；数组顺序，无公开历史 seq |
| send(session,entry,input) | send(branch,message,input)，发送前持久保存确切身份与内容 |
| ForkPoint Before/Through、新建 Session | fork 同 Session 的 Branch，after_message_id 指向共享历史 |
| fork_session | fork / regenerate / edit / select_branch，返回 Snapshot 和可选草稿 |
| Copy / Fork 共用物理复制 | Copy 才物理复制，Fork 只插游标 |
| Snapshot entries/turns/previews | Snapshot messages/branches + 有界范围，MessageUpdate 更新流式内容 |
| session/entry | session/message |
| ToolContext turn_id/entry_id/tool_call_id | ToolContext message_id/part_id |

App::load/App::open 仍使用真实 SQLite 和同一 Runtime。先创建项目和 Session，通过 session 查询
selected_branch_id，再预分配 MessageId 调 send。读取、订阅、重连不执行；未知结果重试原身份。
CLI 观察相同 Message，只输出已持久确认的文本 Part，不把临时重试文本写到标准输出。

Copy 创建独立 Session，重映射 Branch/Message/Part 的内部引用，清除 continuation。Fork 不复制
历史、不改变原分支队列；重新生成在触发输入前分支并重新发送；撤回编辑在输入前分支返回草稿。
这些操作不撤销外部工具效果。活动分支切换先校验再取消/收尾，其他客户端接收所选路径的有界 Snapshot。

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

## 历史记录：todo12 第一阶段（已由 schema 11 / 协议 v4 替代）

Session.current_step 改为有界 StepPreview，卡片不再消费完整 Part。session/fileChange 必须携带
session_id，并在 Store 验证消息归属。前后端一起升级为协议 v3；v1/v2 握手原样拒绝。
本阶段 SQLite 仍为 schema 10，不改写、迁移或重置已有同版本库。
历史仍是完整快照和 message_upsert；分页、工具结果物理拆分和 MessageUpdate 尚未切换。

## schema 13 → 14：统一输入

正常启动不会迁移用户数据库。停止使用该 data-dir 的全部进程后，先预览，再显式执行：

```sh
python3 scripts/migrate-schema14.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema14.py --data-dir /path/to/data-dir --apply
```

脚本先生成 schema 13 备份，再于单事务重建消息表、校验外键和完整性。保留 Message/Part
身份、分支、工具参数、ProviderData、图片 BLOB 和文件变更。失败回滚；不修改设置或工作目录。
工具结果中的历史嵌套消息转为闭合工具批次之后的 Received；校验 canonical 正文和消费关联，
只删除工具中重复的图片，不删除原输入或独立工具附件。普通旧请求为 Active。

旧完成通知改为 Passive AgentFinished；执行前取消保留为 RequestCancelled，不伪造执行。
迁移优先核对旧路由元数据；Copy 或已删除来源没有路由时，必须同时满足旧宿主的精确封装、
来源/关联身份和合法终态形状。无法判定的记录报告身份并中止，禁止猜测或静默丢弃。
此封装识别仅用于离线迁移；运行时只读强类型来源，不解析正文 XML。

删除 agent_requests；agent_creations 继续保存创建幂等身份。重启不恢复旧工具等待，也不批量
重发历史结果。数据库升级与 Web 协议 v7 必须同时部署。实现验收阶段未迁移真实用户数据；后续实际迁移见下。

2026-11-02 经用户授权，实际 `~/.ash/ash.sqlite3` 已完成 schema 13 → 14。
正常停止旧宿主后，在 SQLite backup API 创建的副本上执行离线脚本，校验通过后持有
`ash.lock` 替换正式库。替换前逐表核对原库与迁移前副本，防止覆盖快照之后的新数据。
原库备份为 `~/.ash/ash.sqlite3.before-schema14-2deb859c2dbe4ce8b0456f5d9d31dd08.bak`（0600）。
358 个会话、3,415 条消息、124 条图片及 16 条待处理输入保留；Part 从 67,309 增至 67,428，
新增 119 条 Received。项目、会话、分支、配置偏好、创建幂等和文件变更逐表一致；消息身份与
状态、工具参数、Provider 和独立图像字节核对一致。完整性与外键检查通过，后端保持关闭。
未自动执行待处理输入，模型配置、扩展配置和实际工作目录未修改。
