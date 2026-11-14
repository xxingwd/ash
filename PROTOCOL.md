# Ash Web 协议 v12

Message/Part 是当前唯一业务模型；这次破坏性替换要求前后端同时更新，不兼容旧 Turn/Entry
客户端。具体字段以 ash-web/src/dto.rs 和生成的 web/src/protocol.ts 为准。架构见
[DESIGN.md](DESIGN.md)，数据起点见 [MIGRATING.md](MIGRATING.md)。

## 传输和身份

应用 WebSocket 为 `/rpc`，使用标准 JSON-RPC 2.0。PTY、文件/Git/设置保留资源入口与同源检查。
域名访问无需 Host 允许列表。Origin 存在时仅接受 HTTP(S) 且 authority 与 Host 一致，
`Sec-Fetch-Site: cross-site` 拒绝；不信任转发 Host 头。同源检查不是身份认证，也不能防止
DNS rebinding，远程部署仍需外部访问控制。
request id 只关联一次网络调用，SessionId、BranchId、MessageId、PartId 是业务身份；
subscription_id 只在当前连接有效。revision 和 queue_order 是十进制字符串，ID 为不透明 UUID。
Part.position 是执行内的持久位置；页内按 position 升序，不以数组索引代替身份。

业务方法要求具名参数和 request id；没有 id 的业务 notification 不执行。标准 parse/batch/error
信封按 JSON-RPC 处理。不同调用可同时在途；接收循环不能因 compact/stop/copy/fork 等待结果而
停止接收控制请求。单 writer 按序发出响应、event 和 snapshot notification。

Rust 显式转换公开 DTO，永不发送 ProviderData、凭据、运行任务、资源缓存或锁。输入提交仍使用 base64 图片；公开消息和工具结果只返回受身份校验的资源 URL。
数据库使用原始 BLOB，消息页不恢复图片、不读取工具结果或 Provider 列。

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
它不改变消息附件提交格式，不额外升级 SQLite 或 RPC 版本。

## Bot 管理资源

Bot 管理是同源 HTTP 资源，不增加另一种执行协议。聊天/历史/队列/子 Agent 仍使用上述 RPC。
`GET /api/bots` 返回 `{bots,profiles}`；BotView 为 `{session,enabled,model_override}`，session 是含完整配置值
的 SessionView，profiles 是内置模板，不是动态引用。`GET /api/bots/{id}` 返回单个 BotView，
不存在或不是 Bot 的 Session 返回 404；客户端按 Session 观察流维护成员与删除事实，仅按需
读取新成员配置，不以迟到的管理快照恢复已删除成员。`POST /api/bots` 使用
`{id,project_id,config:{name,profile,model,enabled}}`；`PUT /api/bots/{id}` 使用
`{expected_revision,config}`。管理资源的 revision 使用原始 JSON 整数，和 RPC 的十进制字符串
分开处理。Session 观察 DTO 的 `bot_enabled` 对 Bot 为 true/false，普通会话为 null；
暂停、恢复、失败和重启后的事实与其它 Session 变化经同一观察流推送。
创建请求的 id 与原始配置是不可变身份，同请求重放返回现状，不覆盖后续编辑或恢复运行资格。
`model:null` 持久保存为跟随普通默认，每次后续执行准备时解析；显式值保存为独立覆盖。
`model_override` 返回当前选择（string/null），`session.config.model` 是当前已解析的实际模型，不能从后者
推断跟随意图；活动执行不热换。`session/setModel` 定位 Bot 时同时保存显式覆盖。
旧 Bot 经 schema 22 离线迁移回填其当前实际模型为显式覆盖，原始 creation_spec 不变。
当前程序协作接受记录使用 SQLite schema 23；无新增 RPC 宿主身份入口，v12 不变。
`POST /api/bots/{id}/pause|resume` 显式改变运行资格并推进 revision；DELETE 使用 expected_revision，
只删除已注册 Bot 及其子 Agent；普通 Session、不存在或已删除的 Bot 返回 404。
`GET /api/bots/resources?project_id=...` 返回本地工具、可发现 Skills 和全局 MCP 服务名，不返回密钥。

`GET /api/channels` 返回通道数组；`PUT|DELETE /api/channels/{id}` 管理精确来源绑定。
每个 Bot 最多一个通道（停用仍占用绑定），Local、QQ、微信、飞书四选一；第二个通道返回
409，不替换既有绑定或回复路由。需要多个渠道或会话时创建不同 Bot。
`POST /api/channels/{id}/input` 只用于 Local，输入为原生 `{external_id,conversation,sender,input}`
（Content 使用 Rust 的 `{"Text":"..."}` 标签格式，不是 RPC 的浏览器 Content DTO）。
平台回调不能调用该控制入口；飞书只有 `/channels/feishu/{id}` 使用平台 token 认证。
QQ/微信使用宿主的原生出站长连接/长轮询，无公网管理入口。

`GET /api/bots/{id}/deliveries` 返回最多 200 条投递；`POST /api/deliveries/{id}/retry`
使用 `{allow_unknown:false}` 重试明确失败；Unknown 必须显式设置 true 并提示可能重复。
投递不成功不触发模型重跑。

输入新增 `origin:{kind:"channel",channel_id,sender}`，是宿主校验并持久保存的来源；
它不是 Agent MessageRef，没有 source session，不能按正文自称授予权限。
完整约束见 [docs/bots.md](docs/bots.md)。

## 操作

| 方法 | 参数 → 结果 |
| --- | --- |
| initialize | `{protocol_version:12}` → `{protocol_version:12,instance_id}` |
| project/list、read、create、rename、remove | 项目身份/目录/名称；remove 只隐藏导航 |
| project/reorder | project_id、before_project_id（null 表示末尾）→ null；保存项目顺序，不广播 |
| model/list | 模型目录，不返回凭据 |
| model/defaults | `{}` → `{model:string,child_model:string\|null}` |
| model/setDefault | `{model:string}` → null；普通默认 |
| model/setChildDefault | `{model:string\|null}` → null；null 跟随普通默认 |
| session/create | session_id、project_id、model? → null |
| session/read | session_id → Snapshot |
| session/message | session_id、message_id → 有界公开 Message；独立核验未知提交，不安装投影 |
| session/inputs | session_id、input_ids（1–32 个、不重复）→ 按请求顺序返回同会话输入 Message[]；不安装投影 |
| session/debugMessages | session_id、branch_id?、before? → DebugPage；会话消息索引，包含非当前分支与撤回／消费记录 |
| session/history | subscription_id、request_id、branch_id、position、limit? → null；页面经观察流交付 |
| session/queue | subscription_id、request_id、branch_id、after? → null；队首或后继页 |
| session/communications | subscription_id、request_id、before? → null；通信预览页 |
| session/process | subscription_id、request_id、session_id、message_id、position → null；有界过程页 |
| session/detail | subscription_id、request_id、session_id、message_id → null；同根消息基线 |
| session/toolInput | session_id、message_id、part_id → NotReady / Available（完整 JSON 参数） |
| session/toolResult | session_id、message_id、part_id → NotReady / Available |
| subscription/cancelRead | subscription_id、request_id → null；取消仍在等待读取的请求 |
| subscription/releaseRange | subscription_id、range_id → null；幂等释放基线 |
| session/send | branch_id、message_id、input、mode、in_reply_to? → null |
| session/promote | branch_id、message_id、execution_id → null；将排队用户 Followup 提升给确切当前执行 |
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
| session/setModel | session_id、model、expected_revision → null |
| session/setArchived | session_id、archived、expected_revision → null；不再接受 setMark |
| session/delete | session_id、expected_revision → null，取消并永久删除会话及子 Agent |
| subscription/subscribe | scope、history_limit? → `{subscription_id}`；初始 snapshot notification 经同一观察流安装 |
| subscription/unsubscribe | subscription_id → null，不取消执行 |

项目列表与 projects 快照数组按持久的 `sort_order` 升序返回；新项目按首次添加顺序追加，
同目录重新添加、重命名和移出列表不改变位置。`project/reorder` 在当前顺序上将一个未归档
项目放到另一个未归档项目前，null 表示移至末尾，自身为锚点时无操作；不存在返回 NotFound，
已归档返回 Conflict。保存成功后不发布排序事件；当前页面本地更新，其余客户端下次刷新或
重连读取新顺序。多个移动按后端实际处理顺序依次生效，不上传整份过时项目列表。

默认模型与模型配置同样不广播偏好事件。普通默认和可选子默认唯一持久权威为 SQLite preferences，
模型配置文件只保存 Provider／模型目录。默认设置保存后显式读取 `model/defaults`／`model/list`；
其他客户端在重新打开设置或模型选择器时读取，不批量更新已有普通会话或子 Agent。
新子 Agent 未指定模型时使用子默认，未设置时用普通默认，不继承父当前模型；创建重试不重新选模型。
新草稿选择属于客户端待创建状态，不调用全局默认接口，首次创建冻结具体模型。已有会话仍只改自身。
保存不存在的默认／覆盖引用会拒绝；目录后来删除引用时沿用执行准备的默认回退行为，子默认／Bot
覆盖选择不被静默改为跟随，管理界面保留不可用引用供用户核对。

send 结果只证明持久入队，模型尚可未运行。客户端发送前保存 MessageId、BranchId 和确切 Input；
同身份同请求返回成功，不重复入队。改内容或原始 mode 冲突，主动再发相同正文需要新 ID。异分支请求也冲突。
mode 为 followup、steer 或 inject；普通用户默认选择 followup，但 wire 参数必须显式提供。
Followup 留待下次执行，Steer 与 Inject 在当前执行的安全边界接收；Inject 不自动唤醒空闲会话。
Resume 一次性允许仅有 Inject 时启动，优先以最早非 Inject 为首输入，否则以最早 Inject 启动。
Promote 只针对排队用户 Followup 和当前 execution_id；提升绑定该执行，未消费时在结束或恢复时
回退为 Followup，不改变原始提交模式或其重试语义。
传输结果未知时保留并确认原身份，读取未查到不能证明原请求以后不会提交。

Fork 在当前 Session 的祖先 Message 后创建 Branch，不复制记录。after_message_id=null 表示空
前缀。Regenerate 在触发用户输入前分支并重新入队；Edit 对 Claimed 输入在其之前分支，对
Consumed 输入在执行父节点后分支，按所选路径的接收 Part 精确物化该输入之前的已确认前缀
（同一 receipt 只保留位于其前的输入），返回草稿而不重新入队。前缀是全新身份的 Finished
assistant Message，不携 provider、usage 为零、result 为 `preserved`，开始与结束时间相同，
不表示一次执行。
BranchChange 为 `{snapshot,draft:Input|null}`。客户端预先保存新 BranchId；Regenerate 还保存新
MessageId。重试使用同一身份，不能重复入队或重新选择旧分支。Select/Fork/Edit 本身不启动执行。
已执行历史保留在原分支；队列不跨分支移动。活动执行先取消、收尾，再原子切换。旧 revision 或
非法目标必须在取消前拒绝。

Copy 全量复制所有分支、消息和 Part，生成独立新 Session、新内部身份，保留历史和用量，清除
私有 continuation。副本默认未归档、调度关闭，无原 Agent 关系权限。目标 SessionId 对应 origin
使未知结果可幂等确认。长复制允许等待，失败不留下部分副本。

## Message 和状态

用户消息携带不可变 queue_order，以及 Queued/Claimed/Consumed/Withdrawn 的 Delivery。Consumed
的 `by` 指向原接收 Part；编辑产生的保留前缀可再次引用同一 canonical 输入，但不改变该输入
原有的 Delivery。机器人或压缩消息携带 Running/Finished Execution，含用量和终态。终态包括
`yielded`、正常停止、取消、中断、截断、失败和 `preserved`；`preserved` 只标记编辑物化的历史
前缀，不是一次执行，usage 为零且开始与结束时间相同，客户端不得据此虚构耗时。没有公开 Turn 或临时
预览实体。模型准备、工具等待、重试都属于同一 Message。取消后可继续队列，Failed/Interrupted
暂停。Stop 保留队列；读取、订阅、重连、取消归档和副本创建均不启用执行；重启默认关闭调度。

Usage 的 input_tokens / output_tokens 来自 Provider；generation_ms 是本地从首次输出到响应结束的
累计毫秒数，包含重试与压缩调用。0 表示没有计时输出或不足 1 ms，字段不表示 Provider 报告值。
Running Message 的推送和快照包含当前已收到的累计用量，更新频率取决于 Provider 的 Usage 事件。
流式用量随临时内容投影，确认或结束执行时持久化；取消会保留已产生的用量。

内部 `ModelUsage` 是单次实际模型 attempt 的累计快照，不是待累加的 delta；`None` 表示未报告，
`Some(0)` 才是明确的零，最终事件缺少字段不擦除先前快照已报告的值。cache read/creation 是总输入
的子集，reasoning 是总输出的子集，不能再次加到上下文占用。重试和压缩调用各自计入执行累计
Usage，但累计 Usage 不是当前请求窗口的占用值。公开 Usage DTO 保持现有数字字段，不因内部
未知值、cache 细节或 checkpoint 新增字段；不能从公开的零反推 Provider 明确报告了零。

Part 是 Text/Image/Reasoning/Tool/Summary/Context。Tool 持有 provider call_id、名称及 Preparing、Running
或 Finished progress。三个阶段都只带有界 preview；Finished 另带 `{success}` 概要。
preview 包含纯文本 description、可选 resource（file/edit/url/session）和可选 changes（additions/deletions）。
工具调用聚合完整名称与参数后才首次发布，同时生成有界 preview；Preparing 表示等待执行，而非等待参数生成。
工具定义预览语义并在完成时补充事实；泛化工具仅提供有界摘要，不依靠前端工具名判断。
Preparing 不推送原始参数；Running/Finished 的完整 JSON 参数通过 session/toolInput 读取，
Preparing 返回 NotReady，展开显示“等待执行”而非“正在生成参数”。输入和输出都按 SessionId/MessageId/PartId 核验；输入 JSON、无图片字节的
结果元数据 JSON 分别最多 8 MiB，响应封装另受 WebSocket 单帧预算约束。
输出、完整错误、图片附件和结构化 Agent 输入通过 session/toolResult 读取，不重复返回参数。
Available 携 part_id、durability 和 content；content.kind 为 ok（text、attachments）或 error（error）。
空成功与 NotReady 不同；错误归属为 Forbidden，非工具为 Conflict，不存在为 NotFound。
Part.durability 为 temporary / confirmed，与工具阶段正交；确认后公开内容不可变。
Reasoning 携 finished 与 elapsed_seconds，结束后不能继续追加，即使结束耗时为 0。
Summary 只有必需的 progress，为 Running（started_at）、Finished（text、covered_through、可选
covered_part、elapsed_seconds）、Failed（elapsed_seconds、error）或 Cancelled（elapsed_seconds）。
covered_through 指向所选路径中的 Message；covered_part 存在时覆盖到该 Message 内的已确认
Part（含该 Part），缺省则覆盖整个 Message。边界使用持久身份，不使用内存 Item 下标。
手动和自动压缩共用该状态；运行中
通过 MessageUpdate 的临时 Parts 发布，结束后以同一 PartId 确认。摘要正文仅在成功后出现，
不提供百分比进度。Failed/Cancelled 不截断上下文或替换之前的成功摘要。
Context 是 `{kind:"context",update:ContextUpdate}`，由宿主确认，默认折叠展示。update.kind 为
instructions、skill_catalog、active_skill、mcp_catalog，分别携带 files、entries、skill、servers；
另有 `section {source,key,text:string|null}` 与
`environment {environment:{cwd,date,utc_offset,os,arch}}`。每次完整替换该类别，Section 按
(source,key) 区分；null 撤销 Section，空字符串是显式空正文，其他可撤销类别仍使用原有空值。
Environment 展示记录中的历史环境，不从浏览器或当前宿主推断。旧 agents 类别仅由历史离线迁移
转为 Text，不再作为实时 Context 读取。公开 update 只含类型化语义，不暴露内部冻结正文或 system。
初始和成功压缩后的完整有效上下文保存为内部 ContextBaseline Part，包含 ContextRecord 数组
（类型化 update 与确认时冻结的段落 text）及完整冻结 system 字符串。它不暴露为公开 Part 或
Summary DTO。初始段落按统一顺序进入 system，后续变化追加 Context Part，不重写已有前缀。
成功压缩将包括保留尾部变化的最新有效上下文作为 baseline，与 Finished Summary 原子确认；
新 system 由冻结段落组装，恢复直接使用保存的 system 字节，不以新版 renderer 重写历史。
旧窗口更新仅从模型投影移除，持久历史保留。失败或取消保留原上下文。system 段落使用
`<context kind="...">`，后续更新使用 `<context_update kind="...">`；Summary 不保存 context。
内部 ResponseEnd/ContinuationReset 不发送公开 Part，不计入过程数量，也不影响最终 Text 的选择。
前者保留模型回复边界，后者使恢复投影丢弃其前的私有 continuation，并保留 reset 边界；均不产生模型正文。
ResponseEnd 的内部 JSON 可带可选 `budget` checkpoint，包含估算版本、请求 scope/前缀指纹、估算输入
和观察输入。字段缺省为无 checkpoint，无值时序列化仍为 `{"kind":"response_end"}`，新版可读旧记录。
它只作为匹配前缀的预算校准；后续 baseline、成功 summary 或 continuation reset 使旧值失效，
后续 ResponseEnd 可恢复新值。模型路由、prepared 协议/端点/最终配置、system/summary/tools 或
已测前缀不匹配时回到完整估算，不能复用编辑覆盖的 checkpoint。估算器版本 2 曾修订视觉规则；
当前版本 3 另将 Anthropic structured-output `output_config.format` 纳入计费输入的本地粗估，
不计入输出预留。版本 1／2 的 checkpoint 均失效并回退完整重估；旧记录不改写，
无需 schema 迁移或公开协议升级。
原始 App 消息、内部调试和 export 可检查该来源；公开 Message、过程页、快照和增量均隐藏它，
`session/debugMessages` 仍只返回索引，不加载 Parts。本次不新增 RPC、公开预算 DTO 或 Web UI。
该字段使用现有内部 Part payload，本身不额外升级 schema 或协议（当前程序协作变更为 schema 23／v12）；这不表示旧二进制
能读取新 payload，降级边界见 [MIGRATING.md](MIGRATING.md)。
服务端和客户端须统一使用协议 v12，v11 及更旧版本初始化会拒绝。
协作模型工具契约见 [COLLABORATION.md](COLLABORATION.md)。

来源/回复使用 `{session_id,message_id,part_id:null|PartId}`，来源由 Runtime 注入。

### 请求预算与压缩结果

预算使用模型最终 prepared 请求的输入估算；从共享窗口中扣除实际输出预留和安全余量得到 B，
不按历史 JSON 字节或累计 Usage 判断。自动压缩在 80% B 触发，近期原文按约 16% B 保留而非固定
轮数；长执行可覆盖同一 Message 的已确认 Part 前缀，而非无限保留整个当前 exchange。
成功候选须不超过 70% B 且相对压缩前完整请求至少节省 10%，摘要调用最多三次实际 attempt。
完整 prepared 请求仍须满足硬预算。手动压缩也按实际有效工具 schema 验证候选，保留冻结
Instructions，并沿用 Summary 与完整 ContextBaseline 的原子确认；手动操作不额外续跑。
协议适配器将 Provider 上下文拒绝归一为类型化错误，执行器据此有限恢复。失败、取消或收益
不足不替换已确认上下文，也不删除历史；软阈值下失败也停止本次执行，不隐式回退原请求。

图片不阻挡压缩前缀选择。摘要请求在 JSON 中标记输入／接收输入／工具附件图片的位置，并随同
发送对应原图供当前模型理解；编号不冒充工具回读引用。渐进缩容只裁剪工具正文，不静默剥图。
模型不接受图片或受保护内容仍超预算时失败，不安装摘要；接收输入的 token 超限报告估算与预算，
不冒充 payload 字节超限。成功摘要不保证无损保留原图所有细节，原图仍在持久历史中；没有新增
通用持久图片回读契约。
详细估算、校准与验收规则见 [DESIGN.md](DESIGN.md#request-budgeting-and-compaction)；这些规则
不代表已完成真实 Provider 的效果或性能 benchmark。

## 快照、分页与变化

scope 是 projects、project(project_id) 或 session(session_id)。Snapshot 携
`{scope,projects,sessions,branches,messages,history,queue_range_id,queue_next,communications}`。
### 消息概览与过程范围

Message.overview 明确 outside、process_count、tool_count、copy、has_output、phase 和 user_receipts；parts 只携直接可见正文。
user_receipts 是 `{part_id,position,input_ids}` 数组，仅列出实际用户输入的接收位置和身份；每项对应
一个 Received Part，不把 Agent 来源当作用户。活动执行由预留输入的来源维护同一投影；历史读取
直接投影所选路径的 Received Part 及其 `input_ids`，不以 canonical 输入仍指向原执行的 Delivery
为准，因此编辑保留前缀中的早先输入也能按新 receipt 身份出现。原始 Received 仍保存完整输入身份。含用户输入的 Received 在 outside，
Web 按会话分批通过 session/inputs 读取用户输入并复用既有消息事实缓存；纯 Agent 的 Received
仍按需置于过程内。界面以接收 Part 的稳定身份划分过程区段，后续接收不应重建先前区段。
用户输入完整可读，最终 Text 和失败/取消摘要保留在 outside；其他中间正文仅展开过程后读取。
copy 是最后一个非空白末条 Text 的 ProcessCursor；末条空白不回退到前一段。未加载复制目标时读取锚点页。

ProcessPosition 为 latest、before、anchor、after，后三者携 cursor。游标绑定 session_id、message_id、part_id
和 confirmed_through；临时 Part 确认后游标继续有效，撤销后失效。anchor 从目标向后取页，before 向前取页。
每页最多 50 个公开 Part，目标 256 KiB；超目标单项独占一页，超过 8 MiB 返回 MessageTooLarge。
SQL 先选择位置和字节预算，再读取选中公开 payload，不恢复工具参数、结果、Provider 或图片字节。
过程页携 range（range_id、session_id、message_id、start、end、before、after）与 parts；范围为半开区间。
after=null 的活动尾范围继续接收后续 Part；其他范围只接收区间内增量。

Runtime 顺序 flush、建立基线、登记需求、交付 page，随后投递该范围增量。无过程需求时只传概览和必要可见正文。
新可见 Part 仅在客户端尚未持有时携基线；Confirm 只确认已持有身份，不触发正文或工具详情重读。
多面板共享事实和读取，每个面板保留自己的过程需求；最后一个读者收起时释放范围和重组件。
已确认过程页按字节缓存，重叠按 PartId 合并；断线冻结已确认范围、撤销临时过程内容，按锚点恢复必要范围。

项目 scope 不加载消息。会话 scope 包含所选路径最近一页、队首一页、轻量活动基线、分支游标和同根概览；
通信仅携 160 Unicode 字符的预览。每类页最多 20 项；历史和队列还受 12 MiB 页面预算限制。
会话订阅的 history_limit 和历史读取的 limit 可取 1–20，省略时为 20；非法值拒绝受理。
history_limit 同样约束该观察后续的分支替换快照，不改变队列或活动概览。
Web 首次请求 5 条；正文挂载后按视口补齐，每次再取 5 条，铺满即停止。
向上翻阅进入距顶部半屏（最多 480 px）范围时提前取上一页，保持可见节点和阅读锚点。
未出现的历史表示未加载；重连不删除已读历史缓存，也不全量下载历史或通信。

HistoryPosition 为互斥的 latest / before / anchor / after；后三者携 message_id。
顺序取所选父链；游标必须仍可达，支持 Fork 继承的祖先，不按时间或 UUID 排序。
HistoryRange 携 range_id、branch_id、path_head、start_depth、message_ids、before、after。
范围身份仅在观察内有效，不是业务 ID 或永久事件版本。前后游标表达相邻边界；没有更多为 null。
字节不足时返回连续较短页；单条超过 8 MiB 时返回 MessageTooLarge 并携 message_id，不截断或跳过。
活动消息或完成发布超限只终止覆盖该消息的读取／观察，不停止执行或关闭宿主；
已确认的终态、队列调度和协作通知仍正常完成。

调试索引直接返回 `{messages,before}`，每页最多 20 条，按数据库插入顺序从新到旧；before 是
同一会话的 MessageId，不按 UUID 或时间排序。条目包含 id、session_id、branch_id、parent_id、state、
reply_to、created_at 和最多 160 Unicode 字符的文本 preview，不加载 Parts、Provider、工具参数或图片字节。
省略 branch_id 时覆盖会话全部记录；指定时覆盖该分支继承的父链和归属该分支的未挂接输入。
调试索引不安装消息投影或订阅范围；展开详情复用 detail、process、toolInput 和 toolResult，
沿既有观察流更新。新消息提示显式刷新索引，保留正在阅读的历史和位置。

读请求先登记 request_id，再发送 RPC；RPC null 只表示受理。Runtime 在读取前 flush 已接受的增量，
在同一串行边界捕获页面、加入该观察 FIFO 并登记范围。page notification 为
`{subscription_id,request_id,page}`，page.kind 为 history / queue / communications / message / process / error。
页面可能先于 RPC 响应；晚到的受理响应不重装页面。读取错误以同 request_id 的 error 结束。
队列页还携 branch_id、after、next；通信页携 entries、before；显式消息页携 range_id、message。
取消仅能移除尚未开始读取的请求，以 ReadCancelled 页面结束且不登记范围；已交付时取消幂等无效。
关闭发起面板后，只要共享观察有效，仍安装已交付页面；释放整条观察时结束全部在途请求。

初始 snapshot、page、event 经同一观察 FIFO 安装。subscribe RPC 先返回注册身份，writer 屏障保证
初始 snapshot 随后送达，客户端等到初始 snapshot 后才视为观察就绪。分支变化发送同样有界的新快照。
重连先校验协议和服务实例 instance_id，再重新建立仍在使用的 scopes；旧连接/注册/代次回调不能写入投影。
重访使用 anchor 页验证阅读位置；断开处显示补齐入口，避免把不连续的历史当作连续历史。

Change 为 project、session、session_deleted、branch、message_baseline、message_update、
queue_changed、communication。message_baseline 携显式 range_id，仅用于新激活等基线边界；
普通流式输出、确认、用量与执行完成使用 message_update，不反复发送整条 Message。
只有已持有相应范围或当前活动基线的会话观察收到消息增量；项目观察只收概览。
queue_changed 提示重新读取队首；communication 只更新预览，查看完整消息显式请求 detail。

MessageUpdate 携 session_id、message_id、可选 state/overview、新可见 Part 基线 parts 和有序 operations。客户端先完整校验，
再原子安装全部操作；失败只重建相应消息基线。操作为 insert、replace、append、start_tool、finish_tool、
finish_reasoning、confirm、remove。append.offset 以 UTF-16 code units 计数，必须等于当前原始字符串长度；
确认和撤销携 PartId 数组；start_tool 安装 preview，finish_tool 更新 preview 与成功/目标概要；
工具参数不进入 append、start_tool、finish_tool，也不进入历史和活动基线。
confirmed Part 不能再修改。重试、取消和失败撤掉未确认 Parts，保留已经确认的工具效果。
Runtime 只有一个约 50 ms 的发布缓冲，生命周期、读取屏障和确认前会提前 flush。

Session.active_started_at 是 active_message_id 对应执行的真实 started_at；无活动执行时两者均为 null。
入队、重命名和进度更新不重置该值；客户端可据此计算活动执行的墙钟耗时，而不是使用 updated_at。

Session.current_step 是有界 StepPreview：最多 160 Unicode 字符的纯文本、图片 alt、工具名/phase/
waiting_for_agent 或摘要 phase。没有参数、输出、图片字节或完整错误，不根据静默时长猜测等待状态。
卡片仅显示纯文本；会话面板才显示 Markdown 和工具详情。概览在步骤、阶段、确认及生命周期变化时发布，
不逐 token 更新，也没有另一个概览刷新定时器。updated_at 在创建或复制时初始化，之后仅在新的
Followup / Steer 入队时持久更新，不区分输入来源且时钟回拨不倒退。Inject（含通信和完成通知）、
执行结束与启动恢复均不更新；子 Agent 活动不提高父会话时间。
服务端时间固定为 9 位纳秒 UTC ISO-8601。

结果只在展开时请求；缓存以 instance_id / SessionId / MessageId / PartId 共享。确认沿用已读的临时结果，
撤销使迟到结果失效；重连保留确认结果，但先验证当前基线，实例变化清空。图片通过
`/api/session/attachment?session_id=…&message_id=…&part_id=…&position=…` 读取；
只能返回该历史 Part 的附件，不接受路径，不以当前文件替代历史字节。

观察队列为 128 项 / 64 MiB，WebSocket 出站为 128 项 / 64 MiB，编码前计数，单帧最多 32 MiB；
入站帧 16 MiB、并发 RPC 16、batch 32。工具结果 JSON 最大 8 MiB，单附件 16 MiB、资源并发 4。
慢观察者以 observation/closed（明确 kind 和 message）终止；MessageTooLarge 另带 message_id 定位超限 Message。
响应 batch 屏障不延迟终止通知。客户端展示错误，不无限重连，不影响执行或其他观察者。
每注册最多 128 个范围，在途页面最多 64；释放范围和观察不改变执行事实。

业务错误 data.kind 使用明确枚举。断线为未知结果，不等价于事务失败。永久删除发出 session_deleted，
其他会话保留已投递通信和独立副本。没有 replay、ACK 窗口、通用 JSON Patch 或公开 Provider continuation。

## 契约与验收

运行 `cargo run -p ash-web --no-default-features --example export_protocol` 生成 TypeScript，不手工维护第二套字段。
契约测试同时校验生成结果、真实 JSON、附件资源和私有数据隔离。验证大快照、长 RPC 控制、
幂等提交、跨客户端分支同步、停止/继续、重启不执行、DOM/选区/展开状态和历史阅读位置。

## 执行文件变更退役

Message.changes、MessageUpdate.changes 和 session/fileChange 已删除。
工具自身的 ToolPreview.changes 与工作区 Git 接口保留；过程按需分页已纳入下述版本契约。

## v8 统一输入与按需过程

输入的 wire role 仍为 user，领域来源由必需的 mode（现为 followup/steer/inject）与 origin 表达；
origin 为 user、agent { source }、agent_finished { execution, result } 或历史 request_cancelled
{ request }。非输入消息的这两个字段为 null。删除 Message.source 和 ToolResult.messages，
来源引用不等于作者是用户，也不赋予工具权限。

PartBody.received { input_ids } 仅保存同会话本地输入身份；用户正文通过 session/inputs 按需批量读取，Agent 正文继续按需读取。
消费进度继续由 queue.kind=consumed 及其 by 引用表达。Received 不夹带正文或图片 URL。
Summary.finished 增加 covered_part：null 表示完整历史覆盖；非 null 与 covered_through 一起
指向当前执行已确认前缀，之后的 Parts 仍按顺序重放。

该历史版本初始化要求 v8；当前使用 v12，不提供旧版本兼容解释，前端与服务端必须同时更新。

## Project terminal resources

The additive RPC methods `terminal/list {project_id}`, `terminal/create {project_id, terminal_id}`
and `terminal/stop {project_id, terminal_id}` use project identity and UUID terminal identity.
List returns `Terminal[]`; create returns `Terminal {id, project_id, title}`. Create retries with the
same live identity return the existing terminal; stop of an already-ended terminal is successful.
Missing projects and cross-project attach targets are rejected. tmux invocation failures remain
errors rather than an empty catalog; an instance with no live tmux server has an empty list.

`/api/workspace/terminal?project_id=...&terminal_id=...` attaches to an existing terminal.
The previous directory-based implicit Shell creation is removed. Binary input/output and JSON resize
controls retain their existing framing. A WebSocket close releases only its attach client.
An `exit` control means the attachment ended; clients refresh the live list to distinguish Shell exit
from a detached client. Use `terminal/stop` for explicit termination, affecting every attached browser.
Terminal list reads on panel open, project restoration, focus and RPC reconnection refresh local tabs.

### Bot delivery pages

`GET /api/bots/{id}/deliveries` accepts optional `state` and `before` query parameters.
It returns `{items, next}` in newest-first order, up to 200 items per page. `next` is an opaque
string cursor or null; pass it as `before` with the same state filter. Filtering happens before
pagination so old failed/unknown sends remain available for explicit recovery.
