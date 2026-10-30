# Ash Web 协议 v2

Message/Part 是当前唯一业务模型；这次破坏性替换要求前后端同时更新，不兼容旧 Turn/Entry
客户端。具体字段以 ash-web/src/dto.rs 和生成的 web/src/protocol.ts 为准。架构见
[DESIGN.md](DESIGN.md)，数据起点见 [MIGRATING.md](MIGRATING.md)。

## 传输和身份

应用 WebSocket 为 `/rpc`，使用标准 JSON-RPC 2.0。PTY、文件/Git/设置保留资源入口与同源检查。
request id 只关联一次网络调用，SessionId、BranchId、MessageId、PartId 是业务身份；
subscription_id 只在当前连接有效。revision 和 queue_order 是十进制字符串，ID 为不透明 UUID。
Part 顺序直接使用数组，不暴露 seq、response_seq 或 history_seq。

业务方法要求具名参数和 request id；没有 id 的业务 notification 不执行。标准 parse/batch/error
信封按 JSON-RPC 处理。不同调用可同时在途；接收循环不能因 compact/stop/copy/fork 等待结果而
停止接收控制请求。单 writer 按序发出响应、event 和 snapshot notification。

Rust 显式转换公开 DTO，永不发送 ProviderData、凭据、运行任务、资源缓存或锁。图片在 DTO
使用 media_type 和 base64 data；数据库使用原始 BLOB。完整快照不受首屏数量限制。

## 操作

| 方法 | 参数 → 结果 |
| --- | --- |
| initialize | `{protocol_version:2}` → `{protocol_version:2}` |
| project/list、read、create、rename、remove | 项目身份/目录/名称；remove 只隐藏导航 |
| model/list、model/setDefault | 模型目录/默认模型，不返回凭据 |
| session/create | session_id、project_id、model? → null |
| session/read | session_id → Snapshot |
| session/message | message_id → 持久 Message，用于普通查询和提交身份确认 |
| session/send | branch_id、message_id、input、in_reply_to? → null |
| session/withdraw | session_id、message_id → null，仅未认领且未预留的用户输入 |
| session/cancel | session_id、message_id → null，取消确切活动 assistant Message |
| session/stop | root_id → null，停止根范围调度并等待执行收尾，保留队列 |
| session/resume | root_id → null，显式继续尚未处理的输入 |
| session/compact | session_id、expected_revision → null，等待摘要完成 |
| session/copy | source_session_id、session_id → null，独立全量副本 |
| session/fork | session_id、branch_id、after_message_id?、expected_revision → BranchChange |
| session/regenerate | session_id、assistant_message_id、branch_id、input_message_id、expected_revision → BranchChange |
| session/edit | session_id、user_message_id、branch_id、expected_revision → BranchChange |
| branch/select | session_id、branch_id、expected_revision → BranchChange |
| session/rename | session_id、title、expected_revision → null |
| session/setModel、session/setMark | session_id、精确字段、expected_revision → null；mark 仅 archived |
| session/delete | session_id、expected_revision → null，取消并永久删除会话及子 Agent |
| subscription/subscribe | scope → `{subscription_id,snapshot}` |
| subscription/unsubscribe | subscription_id → null，不取消执行 |

send 结果只证明持久入队，模型尚可未运行。客户端发送前保存 MessageId、BranchId 和确切 Input；
同身份同请求返回成功，不重复入队。改内容冲突，主动再发相同正文需要新 ID。异分支请求也冲突。
传输结果未知时保留并确认原身份，读取未查到不能证明原请求以后不会提交。

Fork 在当前 Session 的祖先 Message 后创建 Branch，不复制记录。after_message_id=null 表示空
前缀。Regenerate 在触发用户输入前分支并重新入队；Edit 在用户输入前分支并返回草稿。
BranchChange 为 `{snapshot,draft:Input|null}`。客户端预先保存新 BranchId；Regenerate 还保存新
MessageId。重试使用同一身份，不能重复入队或重新选择旧分支。Select/Fork/Edit 本身不启动执行。
已执行历史保留在原分支；队列不跨分支移动。活动执行先取消、收尾，再原子切换。旧 revision 或
非法目标必须在取消前拒绝。

Copy 全量复制所有分支、消息和 Part，生成独立新 Session、新内部身份，保留历史和用量，清除
私有 continuation。副本默认未归档、调度关闭，无原 Agent 关系权限。目标 SessionId 对应 origin
使未知结果可幂等确认。长复制允许等待，失败不留下部分副本。

## Message 和状态

用户消息携带不可变 queue_order，以及 Queued/Claimed/Consumed/Withdrawn 的 Delivery。机器人
或压缩消息携带 Running/Finished Execution，含用量和终态。没有公开 Turn 或临时预览实体。
模型准备、工具等待、重试都属于同一 Message。取消后可继续队列，Failed/Interrupted 暂停。
Stop 保留队列；读取、订阅、重连、取消归档和副本创建均不启用执行；重启默认关闭调度。

Usage 的 input_tokens / output_tokens 来自 Provider；generation_ms 是本地从首次输出到响应结束的
累计毫秒数，包含重试与压缩调用。0 表示没有计时输出或不足 1 ms，字段不表示 Provider 报告值。
Running Message 的推送和快照包含当前已收到的累计用量，更新频率取决于 Provider 的 Usage 事件。
流式用量随临时内容投影，确认或结束执行时持久化；取消会保留已产生的用量。

Part 是 Text/Image/Reasoning/Tool/Summary/Context。Tool 持有 provider call_id、名称及 Preparing、Running
或 Finished progress；Finished 结果包含文本、图片附件和收到的结构化 Agent 输入。
Summary 只有必需的 progress，为 Running（started_at）、Finished（text、covered_through、elapsed_seconds）、Failed
（elapsed_seconds、error）或 Cancelled（elapsed_seconds）。手动和自动压缩共用该状态；运行中
通过完整 message_upsert 的临时尾部发布，结束后以同一 PartId 确认。摘要正文仅在成功后出现，
不提供百分比进度。Failed/Cancelled 不截断上下文或替换之前的成功摘要。
Context 是 `{kind:"context",update:ContextUpdate}`，由宿主确认，默认折叠展示。update.kind 为
instructions、skill_catalog、active_skill、mcp_catalog、agents，分别携带 files、entries、skill、
servers、agents；每次完整替换该类别，空值撤销，历史内容保持不变。初始有效上下文和成功压缩后的
完整最新有效上下文保存在内部 ContextBaseline Part，不暴露为公开 Part 或 Summary DTO。
后续变化追加 Context Part，不重写已有前缀。成功压缩将包括保留尾部变化的最新有效上下文作为
baseline 与 Finished Summary 原子确认；旧窗口更新仅从模型投影移除，持久历史保留。失败或取消
保留原上下文。模型请求中的 baseline 使用 `<context kind="...">`，后续更新使用
`<context_update kind="...">`；Summary 不保存 context。服务端和客户端须统一使用协议 v2，v1
初始化会拒绝。协作模型工具契约见 [COLLABORATION.md](COLLABORATION.md)。

来源/回复使用 `{session_id,message_id,part_id:null|PartId}`，来源由 Runtime 注入。

## 快照与变化

scope 是 projects、project(project_id) 或 session(session_id)。Snapshot 统一为
`{scope,projects,sessions,branches,messages}`。会话快照包含所选路径、所选队列、分支游标、相关
Agent 概览和真实通信；不加载无关分支的正文。切分支时重新给出当前路径的完整快照。
Session 的 `updated_at` 是持久化的创建时间、消息入队时间和有效执行结束时间的最大值，
创建时与 `created_at` 相同；系统时钟回拨不使它倒退。普通完成与启动恢复的有效结束时间均不早于执行开始时间。
所有服务端时间都是固定 9 位纳秒精度的 UTC ISO-8601 字符串（`YYYY-MM-DDTHH:mm:ss.fffffffffZ`）；客户端按字符串排序，展示时再转本地时区。
读取、流式内容和元数据更新不改变它，子 Agent 活动不改变父会话时间。
客户端安装快照时清理所选分支中已不在快照内的旧 queued 输入，保留其他分支缓存与稳定 Part 身份。

订阅注册与快照捕获共享 Runtime 的串行边界，先安装 subscribe response 的 Snapshot，再处理
后续 event。项目概览和会话订阅可重叠；旧通知的注册集合在发布时固定。Change 为
project、preferences、session、session_deleted、branch、message_upsert。Session 视图的
current_step 是运行中执行或所选分支头的最后一个非 Context Part，复用已有 Part 协议，不另存活动概览。
客户端可据此和现有执行字段派生通用的粗粒度 Agent 显示状态；状态不限于看板使用，
也不要求准确聚合每个并发工具的瞬时状态。
项目 scope 在快照和 session 变化里收到当前 Step。current_step 仅在步骤切换、工具或压缩
阶段变化、内容确认以及执行结束等事件发生时更新；同一步骤内的文字、工具参数追加、思考计时
和流式用量变化不触发 Session 推送，不设置概览刷新定时器。开始、完成、停止以及队列、元数据
等数据变化沿用 Session 事件；队列变化不属于执行状态。完整 message_upsert 继续按约 50ms
合并且只发送给会话 scope。前端卡片复用会话 Step 的渲染。

```json
{"jsonrpc":"2.0","method":"event","params":{"subscription_id":"sub-1","event":{"kind":"message_upsert","message":{}}}}
```

上例省略实际 Message 字段。message_upsert 是完整权威替换：客户端用新 parts 数组替换旧数组，
不能只追加。新数组没有的临时尾部必须删除，已确认部分保留相同 PartId。服务端约 50ms 合并
流式展示更新；取消、失败和重试撤掉尚未确认的尝试，终态不会保留失败文本。

已有会话订阅在分支切换后还会收到：

```json
{"jsonrpc":"2.0","method":"snapshot","params":{"subscription_id":"sub-1","snapshot":{"scope":{"kind":"session","session_id":"session-a"},"projects":[],"sessions":[],"branches":[],"messages":[]}}}
```

真实 ID 须合法 UUID。该通知只恢复客户端路径，不能启用服务端调度。重连重新 initialize 并
订阅仍在使用的 scope，包括固定 Agent 面板；不自动发送业务命令。旧连接回调不写入新视图。
不增加 replay、ack、JSON patch、独立通信流、操作回执或历史正文补读协议。

业务错误 data.kind 使用明确枚举。断线为未知结果，不等价于事务失败。永久删除发出各个
session_deleted，其他会话保留已投递通信和独立副本。未认领输入可撤回；已发送输入编辑通过
Branch 完成，不修改既有正文，也不回滚外部工具效果。

## 契约与验收

运行 `cargo run -p ash-web --example export_protocol` 生成 TypeScript，不手工维护第二套字段。
契约测试同时校验生成结果、真实 JSON、base64 图片和私有数据隔离。验证大快照、长 RPC 控制、
幂等提交、跨客户端分支同步、停止/继续、重启不执行、DOM/选区/展开状态和历史阅读位置。

## 执行文件变更

Assistant Message 可携带可选 `changes`：文件总数、文本增删行数和最多 500 条文件概要。
每项统计为 lines / binary / oversized / unavailable；缺省表示没有记录，不能用全零冒充。
快照不含 patch；`session/fileChange { message_id, position } → { patch: string | null }`
按概要数组的位置读取不可变 patch。记录与执行完成原子发布，不进入模型输入。
