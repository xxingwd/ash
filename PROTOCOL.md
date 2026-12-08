# Ash Web 协议 v22

客户端与服务端必须同步升级。`initialize` 仅接受版本 22，版本 21 及更早版本不会协商、降级或兼容。准确 JSON 字段及可选值以 `crates/ash-web/src/dto.rs`、`dto/read.rs` 和生成的 `web/src/protocol.ts` 为准；不要手改生成文件。架构见 [DESIGN.md](DESIGN.md)，旧库离线迁移见 [MIGRATING.md](MIGRATING.md)。

RPC 22 仅支持 Ash 原生会话。升级行为见[迁移指南](MIGRATING.md)。

历史变更（RPC 16）：退役右侧栏专用的协作历史投影：快照不再包含 `communications`，不再发送 `communications` 页或 `communication` 事件；`session/communications` 不保留别名，返回 `-32601`。协作输入仍通过会话的队列与 Turn／Item 历史公开，原有协作执行和持久数据不变。

## 传输和身份

应用 WebSocket 为 `/rpc`，使用 JSON-RPC 2.0；PTY、文件、Git 和设置使用独立资源。Origin 存在时仅接受 HTTP(S) 且 authority 与 Host 一致；`Sec-Fetch-Site: cross-site` 拒绝，不信任转发 Host 头。同源检查不是认证，也不能防 DNS rebinding；远程部署必须使用外部访问控制。

请求须有 id 和具名参数；无 id 的业务 notification 不执行。网络 request id 仅关联一次 RPC。SessionId、BranchId、TurnId、ItemId 是不同类型的不透明 UUID，不能互换；revision 和 queue_order 使用十进制字符串。Session 的 `project_id` 是产品归属，`workspace_id` 是固定资源身份，`root_id`／`parent_id` 标识协作控制域。不同请求可并发，长操作不会阻塞独立控制请求的收发；单 writer 发送已就绪的帧；失效提示可合并，不承诺跨请求或跨范围的事件顺序。连接断开意味着在途写入结果未知，不能当作事务失败。

允许混合 batch；最多 32 个成员。每连接最多 16 个在途请求，单条请求或整个 batch 各占一个名额；超过限制时返回一条 `id:null` 的 `Overloaded` 错误。订阅只注册范围、不发送基线；客户端在订阅成功后读取所需事实，并处理并发到达的失效事件。

读取结果和错误直接由各 RPC 返回；列表和活动状态是读取时的快照，不承诺返回瞬间仍相同。写入按接纳时的目标、版本和权限判定；事件可与请求回执并发到达。

Rust 显式转换公开 DTO；provider continuation、私有 provider 数据、凭据、内部 prompt 和图片字节不进入公开概览或详情。输入图片提交为 base64，读取使用按 SessionId、ItemId、content_index 核验的 HTTP 资源。

## 文件预览与原始下载资源

`GET /api/workspace/file?directory=...&path=...` 返回原始字节，不再返回 FilePreview JSON／Base64；
`download=1` 返回浏览器 attachment。二者共用注册项目校验、路径解析和普通文件安全打开，保留
绝对路径、工作目录外路径及普通 symlink 语义；拒绝目录、FIFO／设备，不把目录类型当作沙箱授权。
只有 file 查询接受 download 参数，tree／Git 查询仍严格拒绝额外参数。

预览在发响应头前有界读取并核对实际长度，超过 2 MiB 返回 413；读取期间增长超限或长度变化明确
失败。下载不受预览限额或 10 秒整体期限限制，打开／读取前缀阶段仍有超时，之后按不超过 64 KiB
的分块流式传输；断连释放文件，服务关闭取消读取。声明 Content-Length 以已打开文件 metadata 为准，
读取期间增长不多发、缩短以流错误结束，不伪造完整成功。

响应包含准确长度、Content-Type、`Cache-Control: no-store`、`X-Content-Type-Options: nosniff`，
以及无 allow-same-origin 的 CSP sandbox，HTML／SVG 不能作为可信同源页面执行。
Content-Disposition 使用安全 basename 和 UTF-8 filename*；预览使用 inline，下载使用 attachment。
文本按 UTF-8／二进制边界解码，图片使用受同一预览限额保护的直链；主动内容维持受限 iframe。
下载交浏览器管理，不通过 fetch→Blob 整文件缓冲；预览失败、超大或二进制仍可下载。
不支持目录 ZIP、Range、多选任务或前端完整文件缓存，不保证预览后零重复传输。

此 HTTP 返回类型是前后端同步破坏性切换；旧前端 JSON 读取不能用于新资源，部署须一起更新。
该资源切换本身不改变输入附件格式。

## Goal 状态方法

`goal/read {session_id}` 在独立只读事务中返回 `{session_id,revision,goal,updated_by}`，不登记观察或检查续跑资格；`goal/update {session_id,expected_revision,action}` 使用字符串 revision 进行 CAS。过期修订 Conflict；子会话不能更改根 Goal。状态为 paused、active、blocked 或 completed；completed 的 claim 和 `evidence: Reference[]` 是可追溯主张，不是验证结论。Reference 是 typed `turn`、`item`、`slice`、`selection` 或 `invocation`，结构见生成协议，证据须经服务端验证；不存在 MessageRef。人／程序控制面更新的 `updated_by` 为 null。清除保留 tombstone；具体 action 和限制见 [Goal](docs/goals.md)。

`goal/arm {session_id,expected_revision,policy}` 为非 Bot 根 Session 显式授予有限续跑，`policy={max_rounds,max_stalled_rounds,max_seconds}` 分别限制 1–16 轮、1–max_rounds 停滞轮、1–3600 秒。`goal/continuation {session_id}` 被动读取，`goal/disarm {session_id}` 撤销，后两者返回 `GoalContinuation|null`。continuation 的 `in_flight` 是 TurnId 或 null；status 为 armed 或 disarmed，reason 为 explicit、input、stop、branch、goal_changed、inactive、round_limit、no_progress、deadline 或 execution_ended。

Goal 状态读取、修改和 active 本身不入队、不 resume、不授权执行。授权为进程内状态，重启不恢复；到期或 disarm 不强停已经开始的 Turn。宿主续跑来源是 typed `{kind:"goal",revision}`，不能由 `session/send` 伪造。Fork 保留当前 Goal；Copy 不复制 Goal 或续跑授权。

## 模型发现资源

`POST /api/settings/models/discover` 接受 `{provider,base_url?,api_key?,protocol}`，protocol 使用
与配置一致的严格词汇：`openai`、`openai-responses`、`anthropic`。API key 可使用显式值或已保存
的供应商凭据，不回传凭据。默认 host 来自协议，显式 base_url 保留路径并在去掉末尾 `/` 后
请求 `/v1/models`；拒绝非 HTTP(S) 地址和 URL 内嵌用户名／密码，不跟随重定向。

OpenAI 两协议使用 Bearer auth，不使用 Anthropic 分页字段；Anthropic 使用 `x-api-key` 和
`anthropic-version`，以 `limit=1000`、`after_id` 遍历，最多20页。分页缺失／重复游标或超过上限
明确失败，不返回截断成功；完成后按 id 排序去重。单请求20秒、整体30秒限制保持。

协议现直接解码为 `ash_protocol::Protocol`：未知字符串返回 JSON 字段校验 **422**（原手动解析
为400），错误正文采用 Axum 的解码提示，不再是固定“未知模型协议” JSON。协议为 null／数字
由枚举解码器归类为 **400**，缺失字段／未知额外字段为 **422**，均在凭据查找和网络访问之前
拒绝。有效协议下的凭据、地址、远端状态／响应格式与分页错误仍为400，错误消息不包含远端
响应正文或API key。该历史 HTTP 校验变化当时不修改 SQLite 或 RPC v13 DTO，调用方应以失败状态而非
固定中文文案判断无效协议。

## Bot 管理资源

Bot 管理是同源 HTTP 资源，不增加另一种执行协议。聊天/历史/队列/子 Agent 仍使用上述 RPC。
`GET /api/bots` 返回 `{bots}`；BotView 为 `{session,configuration,workspace}`，session 是含完整
配置的原始 SessionView（Session 字段扁平），workspace 是固定资源 Project 元数据。
configuration 为 `{name,model,profile,allowed_projects,enabled}`；model 为 null 表示
跟随普通默认；`profile` 为 `{description,instructions,tools,skills,mcp_servers}`，三个列表均为显式选择，空数组表示不使用。额外工作区只存
ProjectId，self 始终可用，空列表不开放其他项目。`GET /api/bots/{id}` 返回单个 BotView，
不存在或不是 Bot 的 Session 返回 404；客户端按 Session 观察流维护成员与删除事实，仅按需
读取新成员配置，不以迟到的管理快照恢复已删除成员。`POST /api/bots` 使用
`{id,config:{name,model,profile,allowed_projects,enabled}}`，不再要求业务 project_id；
新 Bot 使用 `data/bots/<id>/workspace` 的内部 Project，自有位置不加入普通项目导航（已有独立
Copy 引用时仍可导航）。旧 `project_id`、顶层 `skills`／`mcp_servers` 或含内部字段的 Profile 按未知字段明确拒绝。
`PUT /api/bots/{id}` 使用
`{expected_revision,config}`。管理资源的 revision 使用原始 JSON 整数，和 RPC 的十进制字符串
分开处理。Session 观察 DTO 的 `bot_enabled` 对 Bot 为 true/false，普通会话为 null；
新 Bot 默认启用；重启保留手动启停设置，只恢复尚未开始的队列工作。单轮失败不停止 Bot。
创建请求的 id 与原始配置是不可变身份，同请求重放返回现状，不覆盖后续编辑或恢复运行资格。
`model:null` 持久保存为跟随普通默认，每次后续执行准备时解析；显式值保存为独立覆盖。
`configuration.model` 返回当前选择（string/null），`session.config.model` 是当前已解析的实际模型，不能从后者
推断跟随意图；活动执行不热换。`session/setModel` 定位 Bot 时同时保存显式覆盖。
旧 Bot 经 schema 22 离线迁移回填其当前实际模型为显式覆盖，原始 creation_spec 不变。
程序协作接受记录始于 schema 23，schema 24 保存固定工作区引用；schema 25 增加 Bot 自有
Project 标记和额外 grants。Session 持久形状及 Scope 仍不变，v13 的公开 Session DTO 增加
workspace_id。工作区托管范围不是文件系统沙箱；旧已确认历史/Prompt 不回写。详见[工作区](docs/workspaces.md)。
`POST /api/bots/{id}/pause|resume` 显式改变运行资格并推进 revision；DELETE 使用 expected_revision，
只删除已注册 Bot 及其子 Agent；普通 Session、不存在或已删除的 Bot 返回 404。DELETE 不回收
磁盘目录；退役且无引用／终端的空自有 workspace 可经[独立离线清理](docs/bot-workspace-cleanup.md)
显式回收，不新增 HTTP／RPC 清理入口，也不授权递归删除文件。
`GET /api/bots/resources?project_id=...` 返回 `default_profile`、可选工具、可发现 Skills 和全局 MCP 服务名，不返回密钥。`default_profile` 用于初始化新 Bot，不随全局资源变化。
project_id 可省略，供尚无业务项目/尚未创建 Bot 的资源预览；此路径不创建目录、Project 或 Shell。
额外项目撤权/归档后，活动执行可收尾，但新建、后续派任务与排队启动须按 Bot root 当前范围重新
检查；取消、进度与终态报告仍可收尾。模型 workspace 查询仅返回有限元数据，不扩大控制关系。

`GET /api/channels` 只读返回独立外部会话的路由元数据；`channel.bot_id` 是执行会话 ID，
不是拥有它的 Bot ID。外部会话的绑定不可改写，随会话删除。没有手动绑定和本地渠道输入 API。
`GET /api/bots` 和 `GET /api/bots/{id}` 的 `threads` 可含 `{session_id,channel_id,name,last_received_at?}`，
`GET /api/bot-sessions/{session_id}/bot` 反查外部会话的所属 Bot。外部模型仅获取本会话上下文。
`GET /api/bots/{id}/accounts` 返回 `{accounts:[{transport,credential_saved}]}`。
`POST` 用 `{transport,credential?}` 保存账号并返回单个账号视图。凭证只写、编辑时省略保留。
账号只归属一个 Bot。仅接收私聊；任何能在平台上私聊该账号的人均可触发 Bot。
同一账号下，同一平台发送者 ID 复用同一个内部会话，显示名使用事件用户名或回退为发送者 ID；历史群聊与旧飞书聊天 ID 路由不再处理新消息。
`DELETE /api/bots/{id}/accounts/{account_id}` 停止该账号收发但保留会话历史，`account_id` 为 `kind:id`。
第一条有效私聊消息与新会话、绑定原子入库；已有会话也必须关联当前账号的有效私聊路由。飞书及 QQ 用出站
WebSocket；微信用出站 HTTPS 长轮询。飞书和 QQ 的 `transport` 为 `{kind,app_id}`，微信为 `{kind:"weixin",bot_id}`。

微信扫码用 `POST /api/bots/{id}/weixin-login` 返回 `{id,qr_url}`，`GET /api/bots/{id}/weixin-login/{flow_id}` 查询扫码状态，`DELETE` 取消。
确认后服务端保存凭证并返回账号视图，不返回令牌。

`GET /api/bots/{id}/deliveries` 返回最多 200 条投递；`POST /api/deliveries/{id}/retry`
使用 `{allow_unknown:false}` 重试明确失败；Unknown 必须显式设置 true 并提示可能重复。
投递不成功不触发模型重跑。

定时任务由 `/api/bots/{id}/schedules` 管理；脚本配置只接受 `kind`、`script`、`notify` 和 `timeout_seconds`，不接受旧 `interpreter` 字段。脚本一律使用宿主配置的 Bash。任务、运行历史及确认要求见 [Bot 定时任务契约](docs/bots.md#bot-定时任务)。

输入来源为 `source:{kind:"channel",channel_id,sender}`，是宿主校验并持久保存的来源；
它不是 Agent Reference，没有 source session，不能按正文自称授予权限。
完整约束见 [docs/bots.md](docs/bots.md)。

## 操作

下表参数均为具名字段，`?` 表示可省略的 Option；revision 为十进制字符串。无结果的成功写操作返回 null。枚举及详细字段以生成 DTO 为准。

| 方法 | 参数 → 结果 |
| --- | --- |
| `initialize` | `{protocol_version:22}` → `{protocol_version:22,instance_id}` |
| `project/list`、`project/read` | `{}`；`{project_id}` → 项目列表／项目 （只读已提交的导航可见项目，不注册观察） |
| `project/create`、`project/rename` | `{directory,name?}`；`{project_id,name?}` |
| `project/reorder`、`project/remove` | `{project_id,before_project_id?}`；`{project_id}` → null |
| `terminal/list`、`terminal/create`、`terminal/stop` | `{project_id}`；后两者另带 `terminal_id`，见下方终端资源 |
| `model/list` | `{current?}` → 模型目录，不含凭据 |
| `model/defaults`、`model/setDefault`、`model/setChildDefault` | `{}` → defaults；`{model}` → null；子默认可为 null |
| `session/create`、`session/read` | `{session_id,project_id,profile?,model?}` → null；`{session_id}` → 单个 Session 元数据。`session/read` 为普通只读查询，不注册观察或等待 Runtime，运行状态叠加活动事实 |
| `session/branches`、`session/collaboration` | `{session_id}` → 该会话分支列表；`{session_id}` → 同根协作会话列表 |
| `project/sessions` | `{project_id}` → 该项目根会话列表 |
| `session/archived` | `{}` → 归档会话与归档子 Agent |
| `session/start` | `{session_id,project_id,model,input_item_id,input}` → `{session_id,branch_id,input_item_id}` |
| `goal/read`、`goal/update`、`goal/arm`、`goal/disarm`、`goal/continuation` | 见 Goal 一节 |
| `session/send` | `{branch_id,input_item_id,input,in_reply_to?,mode}` → null |
| `session/promote` | `{branch_id,input_item_id,turn_id}` → null |
| `session/withdraw`、`session/cancelInput` | `{session_id,input_item_id}` → null；分别撤回未领取输入、取消拥有该输入的活动执行 |
| `session/cancel` | `{session_id,turn_id}` → null，取消确切活动 Turn |
| `session/stop`、`session/resume` | `{root_id}` → null；停止根调度并等待收尾／显式继续 |
| `session/compact`、`session/delete` | `{session_id,expected_revision}` → null |
| `session/copy` | `{source_session_id,session_id}` → null，独立副本 |
| `session/fork` | `{session_id,branch_id,after_cursor?,expected_revision}` → BranchChange |
| `session/regenerate` | `{session_id,turn_id,branch_id,input_item_id,expected_revision}` → BranchChange |
| `session/edit` | `{session_id,item_id,branch_id,expected_revision}` → BranchChange |
| `branch/select` | `{session_id,branch_id,expected_revision}` → BranchChange |
| `session/setModel`、`session/rename`、`session/setArchived` | `{session_id,model\|title\|archived,expected_revision}` → null |
| `session/archiveBatch` | `{project_id,sessions:[{session_id,expected_revision}]}` → null |
| `subscription/subscribe` | `{scope}` → null；只注册失效通知，不推送基线 |
| `session/history` | `{session_id,branch_id,position,limit?}` → `HistoryPage` |
| `session/timeline` | `{observed_session_id,session_id,branch_id,turn_id,position}` → `TimelinePage` |
| `session/groupItems` | `{observed_session_id,session_id,branch_id,turn_id,group:{start,end},position}` → `ItemPage` |
| `session/itemDetail` | `{observed_session_id,session_id,branch_id,item_id}` → `ItemDetail` |
| `session/queue` | `{session_id,branch_id,after?}` → `QueuePage` |
| `session/debugTurns` | `{session_id,branch_id?,before?}` → `DebugTurnPage` |
| `session/debugItems` | `{session_id,branch_id?,turn_id,position}` → `ItemPage` |
| `session/debugItemDetail` | `{session_id,branch_id?,item_id}` → `ItemDetail` |
| `subscription/unsubscribe` | `{scope}` → null，不取消执行 |

项目作用域的会话状态与删除通知仅涉及根会话。会话作用域同时接收同根的成员变更。Session 的
`child_count` 是直接、未归档子 Agent 数量。会话详情先读取自身和分支，协作成员独立读取
`session/collaboration`。成员的后续变更按会话 ID 读取。归档设置响应全局的 `archives_changed`
提示，通过 `session/archived` 更新列表。

项目排序保存在服务端；`before_project_id:null` 表示末尾，保存后不广播排序事件。模型默认与子默认也不广播，其他客户端在重新读取时获取。新子 Agent 未指定模型时使用子默认，未配置则使用普通默认；修改默认不批量更改已有 Session。

`session/archiveBatch` 只归档客户端快照明确列出的会话，不重新计算列表或递归归档子会话。`sessions` 须非空且无重复，每项必须是该 `project_id` 下未归档的根会话，且仍匹配 `expected_revision`。会话或项目不存在返回 `NotFound`，跨项目或非根返回 `Forbidden`，已归档或版本过期返回 `Conflict`，待完成分支操作返回 `Busy`，空批次或重复身份返回 `InvalidParams`。整批在一个事务内保存，每项设置 `archived=true`、清除认领资格并增加 revision，不改变 `updated_at`；任何失败均不部分归档。和单条归档一样，提交后解除相应 Goal 的续跑授权，不取消已经运行的 Turn。

`session/start` 在一次事务中创建普通根会话、初始分支并将首条用户输入作为 Followup 入队。回执只确认持久入队，不承诺开始执行，不读取历史、不要求订阅。重试须原样提交原 SessionId、ProjectId、模型、Input ItemId 和输入；完整匹配返回原回执（包括原 BranchId），不再次入队或唤醒调度。不同请求、或该 ID 已由其他路径创建时冲突；原先经此方法创建的会话已删除时返回 `NotFound`，不会重建。`session/create` 仍可独立创建空会话。

`session/send` 的 `input={content:[{kind:"text",text}|{kind:"image",media_type,data}]}`，mode 必须显式为 `followup`、`steer` 或 `inject`。事务提交后即返回 null，不等待执行或会话投影；存储结果不确定时返回 `OutcomeUnknown`。保存原 BranchId、Input ItemId、原始 mode 和输入用于重试；同身份同请求幂等，变更内容、原 mode 或分支冲突。Followup 等待下一次执行；Steer／Inject 在活动执行安全边界接收，Inject 不自动唤醒空闲会话。Promote 针对确定 Turn 的排队用户 Followup，不改原始提交身份；未消费时可回退。`withdraw` 撤回未领取且未预留的用户输入；`cancelInput` 与 `cancel` 取消执行，不等于撤回。

Fork 以 `after_cursor:null` 表示空前缀，否则使用固定 TurnCursor；不复制历史。Regenerate 指定 Turn 和新 Input ItemId；Edit 指定 ItemId 并返回草稿。`BranchChange={session:Session,branches:Branch[],draft:Input|null}`；Fork、Edit 和 Select 不自行启动执行。写入前核验 revision 和目标；活动执行须先收尾才能切换。Copy 创建独立 Session 和内部身份，保留历史、分支及用量，不复制 Goal、续跑授权或原 Agent 控制关系，默认不自动调度。 Copy 的成功响应只确认副本已经提交，不等待目录发布；用同一目标 SessionId 重试不会重新复制。未知写入结果须按原身份确认，不能因一次未查到就生成新身份重试。

## Turn、Item 与分支

Turn 是输入排队或一次执行的身份；`state.kind` 为 `pending {first_item}`、`withdrawn {first_item,at}`、`running {execution,parent,started_at,usage,consumed_through}` 或 `finished`（增加 `finished_at,result`）。execution 为 conversation／compaction；result 的 kind 为 yielded、stopped、cancelled、interrupted、truncated、failed，精确结构见 DTO。Session 的 `active_turn_id` 和 GoalContinuation 的 `in_flight` 是 TurnId，不是输入 ItemId。

一个 canonical Item 只有一个内容事实及 ItemId。消费排队输入时其 owner Turn 可改变，但不重新创建正文或更改原始 `submission {original_branch_id,original_mode,queue_order,created_at}`；`source` 是 typed assistant、user、goal、scheduled_task、channel、agent、agent_finished 或 request_cancelled，不能从角色或正文猜授权。`scheduled_task` 为可信的自动输入，包含 UUID 字符串 `schedule_id` 和 Unix 毫秒十进制字符串 `scheduled_at`；它不是用户或频道输入。Item 的持久 `position` 在所属 Turn 中排序，不是数组身份；`durability` 为 temporary 或 confirmed，已 confirmed 的原始内容不可改。Message、reasoning、tool、context 和 summary 是 Item body 的不同 kind，并非旧 Message/Part 包装。

`TurnCursor` 为 `{kind:"through_item",turn_id,item_id}` 或 `{kind:"end_of_turn",turn_id}`；前者固定包含指定 Item 的前缀，后者固定结束于整个 Turn。Branch 的 `head` 为 null、`{kind:"running",turn_id}` 或 `{kind:"fixed",cursor}`；running head 不是固定 EndOfTurn。公开 Branch 仅含 id、session_id、fork、head，不公开内部 request 或 provider_floor。不能用整个 Turn 的数据推断部分分支前缀。

普通历史与运行 `TurnView` 携带可选的 `stats`，按当前分支可见范围汇总已确认的工具 Item；队列和 Debug 的共享 Turn 概览可省略。历史只汇总返回页的 Turn，不加载过程目录或完整工具详情。运行中确认批次递增统计，临时调用撤销不改变统计。`has_output` 仍独立表示可见工具或 assistant 非空 Text／Image 的存在性；用户输入、空白正文不算输出，临时输出撤销后可回落 false。`turn_changed {session_id,turn_id}` 仅提示当前状态、用量、输出资格或统计变化。已加载的 Turn 用 `session/history` 的 `anchor` 和 `limit:1` 重读；在途读期间收到提示则补读，不刷新整页。

`TurnStats` 同时用于普通 Turn、过程组和按需 Debug，各自独立。`tool_calls` 是统计范围的调用数；`edited_files` 按规范化路径对成功 edit／write 去重，缺失必要元数据时为 null。`coverage` 为 `complete` 或 `loaded`，后者表示分支只含原 Turn 的一段前缀，而不是目前加载了多少目录行。组统计不能相加充当整轮统计。完整 Debug 与分支前缀可以给出不同统计，Debug 统计独立保存，不能覆盖普通 Turn 或过程组的范围事实。canonical `state.usage` 仍是整次执行用量，供预算、持久记录及按需排查使用，主会话标题不显示 Token。

### 三层内容读取

底层仍是 Turn／Item；目录是派生读模型，不持久化 UI 分组或复制正文。

- history 首屏只投影初始输入，以及最后公开 Item 恰为 assistant Text／Image 时的有界概览（包括空白 Text 终止事实）；不会先读取隐藏 Agent 消息、整个执行过程或图片字节。纯图片仍归过程组，不因首屏提供元数据而直接展开。
- 已完成 Turn 的整轮复制从 history 的可选 `copy_items`（TurnId → ItemId）取得目标。目标是分支可见前缀内最后一段助手 Text 所在的 Item，即使之后还有工具或图片；若最后一段只有空白则没有目标，不回退到更早的 Text。目标不是正文或目录租约。Turn 收尾后，已加载窗口从重新读取的 `copy_items` 获取对应分支的目标，不覆盖其他分支的固定前缀。点击复制才通过现有 `session/itemDetail` 读取全文。
- `session/timeline` 返回 `TimelinePage {range,rows}`。row 为 `item {item:ItemOverview}` 或 `group {start,end,item_count,stats,active,tool_preview,failed}`；初始提交、非空 assistant Text、用户 Steer 和已消费的用户 Followup 为直接行，其余相邻公开内容聚合。`tool_preview` 为组内最后一次工具调用的 `{name,description,phase}`（按 Item 的位置选择，不按执行阶段排序；phase 使用 `ItemPhase`），没有工具时为 null；`active` 也涵盖思考和摘要。assistant 纯图片归组，空白消息／思考不制造边界。Followup 提升不改 `submission.original_mode`。
- 分组先按选中分支的精确可见前缀裁切，再对整个可见 Turn 的轻量事实计算；私有位置空洞不是分组边界。目录每页最多 50 行，完整逻辑组不被目录页切碎；直接行共享概览文字预算。组标题不读取工具完整参数／结果。
- `TimelineRange {session_id,turn_id,start,end,before,after}` 描述本次目录窗口，不证明成员已加载。`start/end` 是目录页的半开位置边界；游标针对完整目录行，anchor 可落在组内。空方向页保留反向边界游标，不等同整个目录为空。
- `session/groupItems` 的 start/end 是真实公开 Item 的闭区间游标。服务端验证组首、无直接行穿插、当前分支可见性，允许活动组仍有效的旧尾前缀；不会因客户端传入区间而授予可见性。只读取该组中需要的成员页，返回既有 ItemPage。其 ItemRange 半开边界包含本次读取已证明的私有位置空洞，不能用 position 相差一推断缺页。
- `timeline_changed {session_id,turn_id}` 表示目录结构、可见性、组状态或统计变化，客户端按需刷新；正文逐 token 追加不触发目录重读。`items_changed` 提示正文变化；保持目录结构不变时，只读需要更新的 Item 概览。
- `active` 表示组内存在尚未结束的工具、思考或摘要，`failed` 表示组内工具／摘要失败；不能把 active 当作 Turn 的执行状态。每组 stats 独立按其可见范围计算，不得复制整轮 stats 或把组计数相加当作去重文件总数。

## 分页与变化

`Scope` 为 projects、project 或 session。订阅不返回内容；已知目标可以立即读取，不依赖订阅回执。分支写回执只含目标会话、目标的分支列表和可选草稿；历史、队列、过程和详情不随写回执返回。通过 `session/read` 的 `project_id` 查可见的产品归属，Bot 专属隐藏项目不由 `project/read` 公开。

HistoryPosition 为 latest、before/anchor/after `{turn_id}`；limit 默认为 20，范围 1–20。ItemPosition 为 latest 或 before/anchor/after `{cursor:{turn_id,item_id,position}}`；ItemPage 最多 50 条，`ItemRange {start,end}` 是持久 position 的半开区间 `[start,end)`，包含可为非连续的位置，不是以 ItemId 或数组索引代替位置。before/after 是游标；页面和索引范围用于证明可见性，不应把所有其他分支事实拼入当前正文。

ItemOverview 的 message content 最多 64 项、单条文字概览最多 16 KiB，按页共享 256 KiB 文字预算；其他预览文本通常上限 512 字符，Reference selection 限 32 项。预算是概览内容分配，不是完整 JSON 帧上限；截断文本有 `truncated`，message 需要详情时有 `has_detail`。`MessageSourcePreview` 使用 typed source 和有界 ReferencePreview／result preview，其中 selection、失败文本及 other reason 等按 DTO 明示 truncated；channel 字符串等也有界，不能假定预览等于完整 source。ItemDetail 按需读取，序列化上限 8 MiB；超过返回 `ItemTooLarge`，不是静默截断成功。图片概览只有 content_index、媒体类型和 alt，不含字节；`GET /api/session/attachment?session_id=...&item_id=...&content_index=...` 核验身份后返回图片，旧 Part URL 不存在。

工具概览包含 `call_id,name,description,phase,resource,waiting_for_agent`。description 是工具生产者提供的摘要，最多 160 个 Unicode 字符；它不是完整参数，也不保证脱敏。概览不读取完整 input/result；无资源的命令、搜索及 MCP 调用可直接显示该摘要。`item_detail` 的工具 body 另含 `input` 与 `result`：Preparing 的两者为 null，Running 有输入、无结果，Finished 的结果为 `{Ok:{text,attachments,...}}` 或 `{Err:string}`。成功输入可以是 JSON null，不能仅以 input 为 null 判断尚未执行。图片附件仍按 ItemId 与原 attachments 索引从资源接口读取，不把图片字节塞回概览。

过程目录和组内项使用普通 RPC。两种读取都在 SQLite 只读快照中校验协作根、选中分支和 Turn 可见端点；仅对匹配的活动 Turn 合并有界临时预览，重叠时采用已提交记录。请求不要求订阅，不改变订阅范围，不创建租约。客户端丢弃旧分支、旧连接或已失效的读结果。

`event` notification 参数为 `{scope,event}`，`event` 为 `project_changed {project_id}`、`projects_changed`、`session_changed {session_id}`、`sessions_changed {project_id}`、`session_deleted {session_id}`、`branches_changed {session_id}`、`history_changed {session_id}`、`queue_changed {session_id}`、`turn_changed {session_id,turn_id}`、`items_changed`、`items_removed` 或 `timeline_changed`。元数据事件仅表示失效，客户端通过相应普通读取获取权威事实；`projects_changed` 表示项目目录顺序或可见性变化，`sessions_changed` 表示项目会话批量变化。连接和订阅释放不取消执行。

### Item 概览和详情直读

`session/itemOverviews {observed_session_id,session_id,branch_id,turn_id,item_ids}` 返回 `ItemOverview[]`。每次最多 32 个不同的 ItemId，按请求顺序去重，共用概览预算。查询在同一个 SQLite 快照中校验协作根、当前分支及 Turn 可见端点；只返回仍属于可见 Turn 的 Item，已撤回或不在范围内的 ID 不返回。持久记录优先；仅匹配当前运行头的临时预览可见。查询不要求订阅，不改变观察状态。

`session/itemDetail` 校验观察目标与 Item 所属会话在同一协作根、目标分支仍为选中分支，并检查 Item 可见端点。它不要求订阅，直接返回 `ItemDetail` 或普通 RPC 错误；超限不关闭连接。已提交内容优先；只有匹配当前运行头的临时 Item 才能从活动输出读取。`items_changed {session_id,turn_id,item_ids}` 只提示概览或详情可能有变化。仍显示这些 Item 的客户端按需直读；在途收到提示应合并补读，不用旧响应覆盖较新的确认或撤回。`items_removed` 提示临时 Item 已撤回。通知不携带正文、偏移或租约。

### 历史直读

`session/history` 返回 `HistoryPage {range,turns,items}` 或普通 RPC 错误，不要求订阅，不分配租约，不发 `page`。`range` 含 `branch_id,visible_cursor,visible_ends,turn_ids,before,after,messages_complete`。其中 `visible_ends` 与 `turn_ids` 一一对应，标示每个 Turn 的精确可见边界；`messages_complete` 仅表示相关消息概览是否完整。查询从 SQLite 读取已提交事实；若窗口包括所选分支可见的活动头，也可混入有界的临时预览。客户端丢弃旧目标结果；读中收到变化提示时复核，不用迟到结果覆盖执行终态。

### 队列直读

`session/queue` 不需要订阅，只读指定 Session 和 Branch 的已提交待执行记录，通过 RPC 返回 `QueuePage {branch_id,after,turns,items,next}` 或普通 RPC 错误。`after`／`next` 为十进制字符串游标，`next:null` 表示该次读取已到队尾。查询不分配租约、不发 `page`。`queue_changed {session_id}` 只提示重新读取；客户端应丢弃失效或分支切换前发起的旧读，不能把已撤回／认领的记录加回队列。

### Debug 固定读取

Debug 三条查询通过 RPC 直接返回持久 confirmed 事实或普通 RPC 错误，不需要会话订阅，不接受 `subscription_id`／`request_id`，不产生 `page` 通知或租约。`debugTurns` 按服务端索引顺序最新优先、每页最多 20 个，`before` 为 TurnId；客户端保留页面顺序，不按时间戳重排；每项有 Turn、独立 stats、visible_end、item_count 和可选首输入概览。`debugItems` 使用 ItemPosition，每页最多 50 项，`debugItemDetail` 仅返回经过滤的 confirmed 详情。

`branch_id:null` 在该 Session 内遍历所有持久事实，包括 detached 分支；指定 BranchId 只读取该分支精确路径前缀和该分支 queued／withdrawn 首输入。读取授权不授予执行、跨会话访问或切换产品分支权限。每页 stats 属于其所请求的范围：完整 Turn 统计不可被主分支 partial stats 替代，反之亦然。范围切换后必须丢弃迟到旧页，不能替换当前 Debug 索引或主会话正文。内部 `rowid_ordered` 是查询加速元数据，不是公开身份或排序承诺；非单调数据可走慢路径，用户可见范围语义不变。

### 错误与兼容性

JSON-RPC 解析和参数错误使用标准错误；业务错误使用 -32000，`data.kind` 为 Busy、Conflict、NotFound、Forbidden、Overloaded、PayloadTooLarge、ItemTooLarge、StorageUnavailable、OutcomeUnknown 或 ReadCancelled。观察队列受 128 条／64 MiB 限制，过载关闭观察而非静默跳事件；入站 WebSocket 消息和帧上限为 16 MiB，单条出站编码上限为 32 MiB。没有通用 replay、ACK、JSON Patch 或公开 provider continuation。

`session/items`、`session/message`、`session/inputs`、`session/process`、`session/detail`、`session/toolInput`、`session/toolResult`、`session/debugMessages` 已退役，不存在旧方法别名或双模式。旧 Message/Part 仅作为离线迁移输入，不是在线事实模型。运行 `cargo run -p ash-web --no-default-features --example export_protocol` 生成 TypeScript，并结合 DTO、真实 JSON、附件权限、直接读及流式回归验证契约。

## Project terminal resources

The additive RPC methods `terminal/list {project_id}`, `terminal/create {project_id, terminal_id}`
and `terminal/stop {project_id, terminal_id}` use project identity and UUID terminal identity.
List returns `Terminal[]`; create returns `Terminal {id, project_id, title}`. Create retries with the
same live identity return the existing terminal; stop of an already-ended terminal is successful.
Missing projects and cross-project attach targets are rejected. The live list is empty after an App restart.

`/api/workspace/terminal?project_id=...&terminal_id=...` attaches to an existing terminal.
The first frame must be JSON `{"type":"resize","cols":100,"rows":30}` (2–500 columns,
1–200 rows), within 5 seconds. The server sends `{"type":"ready"}`, then
`{"type":"size","cols":100,"rows":30}` and a binary ANSI screen snapshot. Later binary frames
are generated display updates, not raw shell output; a new `size` precedes updates at changed
geometry. The most recently attached browser controls size. Authorized attachments can send binary
input. Binary output uses chunks of at most 8 KiB and a 64 KiB unacknowledged window. After xterm
consumes bytes the same connection sends `{"type":"ack","bytes":N}`. Zero/over-credit ACK is rejected.
A stalled or lagging connection can be closed without blocking or ending the host PTY; reconnect
gets a fresh snapshot. On terminal exit or explicit stop the server sends `{"type":"detached"}`.
Hidden panels detach without ending the shell; unexpected disconnects have three bounded retries.
Deploy client and server together; this WebSocket resource does not negotiate its framing separately
from RPC. See [terminal integration](docs/terminal-integration.md).
Use `terminal/stop` for explicit termination, affecting every attached browser.
Terminal list reads on panel open, project restoration, focus and RPC reconnection refresh local tabs.

### Bot delivery pages

`GET /api/bots/{id}/deliveries` accepts optional `state` and `before` query parameters.
It returns `{items, next}` in newest-first order, up to 200 items per page. `next` is an opaque
string cursor or null; pass it as `before` with the same state filter. Filtering happens before
pagination so old failed/unknown sends remain available for explicit recovery.
