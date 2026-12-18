# 数据模型与数据库迁移

## 隔离 Flat Preview：schema 0 → 1 → 2 → 3 → 4 → 5 → 6 → 7 → 8 → 9 → 10 → 11 → 12 → 13

此步骤仅支持预览目录内的 `flat-preview.sqlite3`，不读取或迁移正式的 `ash.sqlite3`。首选新建预览目录；要保留旧预览历史，停止预览进程和其它 SQLite 客户端，显式执行：

```sh
ash-migrate --flat-preview --data-dir /absolute/preview
ash-migrate --flat-preview --data-dir /absolute/preview --apply --backup /absolute/new-preview-backup.sqlite3
```

迁移在目录锁下验证旧版结构、复制并检验候选库，成功保存新备份后才替换；预览启动只接受当前版，不会自动迁移。schema 1 在收尾标记中记录同进程执行的单调时钟耗时（毫秒）。已有收尾记录和失去计时起点的重启恢复保留未知，不使用会话时间、推理耗时或恢复时刻推算。
schema 1 还增加独立的默认模型偏好表；旧预览没有这些偏好，不从正式数据库复制。图片附件上限提高至每张 8 MiB；已有附件原样保留，新增附件仍须对应原始图片槽，已存附件仍不可修改。

schema 2 只为已确认工具项增加可为空的宿主回执。旧工具项保留未知，迁移不从参数、文本结果或简介推断路径，也不会启用新工具。

schema 3 只升级隔离库的 Context Item JSON，不新增表。它把旧工作区观察绑定到同分支前一条已认领输入，并保留确认或未确认状态、Item ID、位置及已冻结的模型文本。无法证明输入和执行归属时拒绝替换源库。此版本支持输入接受前的私有上下文基线和更新批次，不会自动启用 Skills 或 MCP。

schema 4 新增绑定已确认收件标记的 Context Item，可在同一事务内保存补充输入、上下文更新与可选的供应商续接重置。schema 3 到 4 会检查旧上下文行的格式，保留其原始 JSON，不新增表，也不启用 Skills 或 MCP。

schema 5 新增工具响应后的 Context Item、独立的执行中 Context Item 和私有的仅续接重置记录。升级会检查旧收件 Context Item 是否绑定同分支同执行的确认标记，保留其原始 JSON。不修改正式数据库结构。

schema 6 为已确认工具结果增加私有附件槽位，图片数据沿用原 `item_images` BLOB。已有工具项原本为纯文本，确认正文、简介和可信宿主回执不重写。工具附件按原索引参与模型重放和会话复制；用户上传限制、公开工具详情形状和在线工具执行授权不变。schema 7 增加不可重写的撤回时刻。新撤回与移出队列在同一事务内提交；既有预览撤回时间保持未知。旧版预览必须显式离线升级后，才能用本版本恢复。

schema 8 在私有响应边界保存预算校准；读回后仍按估算器版本和请求前缀校验，基线变更或续接重置会使校准失效。另有独立的旧 Provider 原文归档，不参与模型重放，也不出现在公开详情。已有预览的两个新字段为空，旧边界和 Provider 字节不重写。

schema 9 保留旧摘要自己的秒级耗时，不用它代替整次执行的耗时。旧摘要若带独立冻结基线，私有基线仍保留原 Item ID；公开历史和摘要详情不返回该私有记录。升级不重写已有预览摘要，也不补造其耗时。

schema 10 增加私有的旧摘要失败原文；已有摘要保持不变。公开摘要仍只显示失败／取消状态，原文不会进入详情或模型重放。

schema 11 新增私有宿主操作和子 Agent 创建归档。既有预览升级时两张表为空；新版实时创建回执和准入规则不变。

schema 12 支持指向历史调用的 Agent 消息来源，引用保留原会话、执行和工具 Item ID，不要求工具 Item 存在。离线升级校验 schema 11 已有消息来源和简介一致，不改写正文或简介。

schema 13 允许已投递的 Agent 完成消息保存原图片槽。离线升级只变更附件插入约束，不重写已有正文、图片或槽位。

## Item 入口与隔离迁移演练（schema 48，RPC 24）

客户端和服务端需同步升级至 RPC 24。RPC 24 增加 `session/input`、`session/fork` 和 `session/copy` 的可选 `anchor_item_id`。Rust 调用方为 `App::copy_session` 的第三个参数传入 `None` 复制整会话，或传入 `Some(item_id)` 复制到指定回复。初始化拒绝 RPC 23 及更早客户端。已使用 schema 48 的数据库无需因协议升级再次迁移。

本分支的 `ash web` 与 `ash run` 使用 Item。新数据目录直接创建 v48，旧库需要离线升级。当前只在已停服的隔离 v47 夹具上演练，未完成所有 v47 数据类型的验收，见下方限制。不要把正在运行的目录或热复制的 SQLite 主文件用作夹具。

```sh
ash-migrate --to-v48 --data-dir "$HOME/.ash-temp/fixture-v47"
ash-migrate --to-v48 --data-dir "$HOME/.ash-temp/fixture-v47" --apply --backup "$HOME/.ash-temp/source-v47.sqlite3"
ash web --data-dir "$HOME/.ash-temp/fixture-v47" --host 127.0.0.1 --port 0
```

第一步只读预检。第二步在持锁事务中重新转换，校验新库和独立备份，在发布备份后原子替换。重复执行时验证 v48 且不再生成备份。不带版本选项的历史升级链仍终止于 v47。回退演练需停止夹具服务，在新的空目录中用备份作为 `ash.sqlite3`，配合旧版程序与原配置验证；保留 v48 目录，不能混用两版 WAL。原库中 Goal 和外部渠道业务数据只保留在备份里。

### 在隔离 v47 库预检和导出

以下命令只对已停止的隔离 v47 数据目录使用：保留其原有 `ash.lock`，停止所有 SQLite 客户端，预先创建源目录之外的输出目录。

```sh
ash-migrate --flat-candidate --data-dir /absolute/fixture-v47
ash-migrate --flat-candidate --data-dir /absolute/fixture-v47 \
  --candidate /absolute/isolated-output/ash.sqlite3 \
  --backup /absolute/isolated-output/source-v47.sqlite3
```

不带输出参数时完整预检，不生成文件。导出时两个新文件必须同时指定、不覆盖已有文件。候选和旧库备份来自同一个只读 SQLite 快照（包括已提交的 WAL 记录），分别重新打开并校验；先发布备份，再发布候选。若最终发布候选时文件系统报错，先前发布的备份可能保留，不能把这当成导出成功。报告只含版本、安装范围内的数量或失败阶段。候选是正式 Item 布局 **schema 48**，区别于开发预览 schema 13。命令不改写或安装源库，也不启动任务。

`ash-app` 收窄了 Rust 公开接口。直接使用 `session::SessionOwner`、`ClaimedInput`、`session_publication::SessionPublication` 或提交、发布类型的宿主，改用 `App::send`、`App::history` 和 `App::watch_session`。写入和发布由 App 内部统一处理。快照、事件和历史页仍可公开读取。这项调整不改变 RPC 24 或 schema 48。

正式 Item 库和开发预览库在通过预检后恢复使用 [WAL 和 FULL 同步](DESIGN.md)。SQLite 会记住 WAL 日志模式，应用的表结构、持久化配置和 JSON 格式不变，仍使用 Item 48 和预览 13。备份前请先正常停服，运行中只复制主文件可能漏掉仍在 `-wal` 中的提交。异常退出时保留同目录下的日志文件供恢复使用。

Rust 宿主使用 `App::load`（读取 `model.yaml`）或 `App::open`（注入模型集合）。它们持有 `ash.lock`，只打开 `ash.sqlite3`：新目录直接建 schema 48，已有库在任何可写打开或启动恢复前校验版本和完整结构。不接受 v47、未知版本或改名后的预览库，不在仅有预览库的目录再创建空库。默认命令使用同一启动入口。原 `App::load_item` 和 `App::open_item` 调用方去掉 `_item` 后缀。创建和观察会话使用 `app.create_session(...)` 和 `app.watch_session(...)`，原子首发使用 `app.start_session(...)`。旧 Turn 系列入口已删除。旧库的版本检查、解码与升级由 `ash-migrate` 负责。

安装仅在隔离库演练。不要用 `--flat-preview` 处理正式数据库。已在同一候选事务中导入并测试项目、首选项、墓碑、会话与分支基础记录、Bot 管理与定时账本、待处理队列、撤回记录和首发回执。旧 `queued`／`resume` 不赋予新运行资格；首发回执核对旧输入指纹和候选正文及 BLOB 后才写入。隔离 App 已验证重启后重试首发不重新入队，且原样读取定时历史；带错误回执的候选事务回滚。引用明确指向同一会话树中原消息的 Agent 输入可以迁入；不依赖写入顺序，写完后核对原分支、位置或待处理／撤回状态。没有等价表示的引用不能降级或丢弃。

隔离候选构建现能写入已证明首条输入被消费、输出有明确 `ResponseEnd` 的已结束会话：保留消息、推理、可无损表示的工具详情和附件、原 Item ID、分支截点及会话用量。已验证新 App 重启读回，主动恢复时模型收到原始输入图片、按顺序的工具结果与响应边界；没有触发外部模型。迁移不会把旧工具结果当成新的宿主资源授权。Bot 定时账本指向仍存在的消息却不匹配原会话／分支时拒绝提交；已删除的交付仍保留原审核身份。

已确认历史也能保留旧响应中的预算校准与独立续接重置；旧 Provider JSON 仅归档。能由旧响应边界、连续提交批次和最终消费截点证明的补充输入随历史重放，不重新入队。

已验证按原顺序迁入初始冻结基线、可定位到响应或收件确认的上下文观察，以及覆盖同分支直接父收尾的独立成功摘要。App 重启后保留公开摘要详情，模型按原边界重放上下文；遇到摘要时只重放压缩结果及冻结基线，不重放已覆盖的交换。不读取当前工作区来补造历史。

独立失败／取消摘要经原状态对账后保留历史和耗时，不替换模型前缀。可证明归属的在途根会话及创建来源可核对的直系子会话会在候选事务内收为中断；保留领取、已有消费和确认输出，不补造消费或响应结束，不安装执行租约，原有待处理输入保持暂停。旧 Provider 截点停在原事实，不扩到新收尾。迁移产生的子会话中断不补发父会话投递。

已支持对账后归档旧宿主创建、投递和中断回执的原始 JSON。目标已删除时仅保留旧操作和已占用的会话身份，不重建任务。能与原消息、首条输入和同根归属匹配的历史子会话可随父会话读取；原队列保持暂停，旧回执不授权重放、派发或修改子会话。

已投递的子 Agent 完成消息可保留其原 Item、执行 ID、终态和投递正文；已删除子会话只保留审核身份，不重建会话或补发报告。当前支持非空 Inject 报告的多段文本和图片，保留原顺序、槽位和 BLOB；已消费的报告随历史重放，不重新入队。仍存活的子会话必须与原父会话和原执行结果一致，终态须可直接映射。

工具创建的子会话保留原创建回执、首条输入及提交模式。旧记录直接引用已确认工具 Item 时保留原 Item 引用；只有调用身份时保留原执行及工具 ID，不新增工具记录、回执或派发资格。

已删除调用方留下的 Inject 可在原投递 ID 可核对、接收者是保留的根会话、原调用会话／执行／工具 Item 均已不存在且没有渠道任务绑定时迁入。只保留原引用及已占用的会话身份，不重建调用方或授予执行权限。较旧的自定义投递 ID 无法核对时仍拒绝。

这仍不是通用 v47 转换：无法核对的已删除调用方投递、普通 Agent 图片输入、空输入、无法无损表示的附件、带失败原文或 Bot Followup 的完成报告、渠道任务绑定及 `RequestCancelled`、无法确认归属或输出边界的在途子 Agent、执行中摘要，以及无法证明等价的截点仍未覆盖。遇到未实现的事实，候选事务报错回滚，不生成不完整的库。停服换库前必须在隔离旧库完整预检、生成可独立打开的源库备份、验证候选库并确认回退步骤。Goal 与外部渠道的排除范围见[扁平会话设计](docs/flat-session-design.md#7-迁移与验收)。

## 历史阶段：schema 47／RPC 21

schema 47 只改写定时脚本配置：删除 `action.interpreter`，运行时只用宿主配置的 Bash。原本使用 `sh` 的任务停用，脚本文本、通知配置、超时、下次执行时间和所有运行历史保留；原本使用 Bash 的任务不改变启停状态，Prompt 不变。改写的任务修订号加一。预检和应用报告中的 `disabled_sh_schedules` 只计入本次从启用变为停用的任务。请逐个检查这些脚本的 Bash 语义，再手动确认并启用；迁移不会执行或改写脚本正文。

RPC 21 不再接受 RPC 20；前端、服务端与嵌入资源一起升级。Bot 定时脚本 REST 配置不再接受 `interpreter`，请求和响应统一使用无解释器字段的新形状。

自定义 Rust `ModelClient` 使用 `PreparedModelRequest::with_estimate(RequestEstimate, …)`；每次准备必须提供输入估算，具体估算信息通过 `estimate()` 直接读取。不需要为此更改持久数据。

RPC 20 的订阅按 `{scope}` 登记和退订，ACK 只返回 `null`；不再发 `subscription_id` 或观察快照。
`event {scope,event}` 仅通知受影响的范围与对象身份。读 `project/list`、`project/read`、`project/sessions`、
`session/read`、`session/collaboration` 和 `session/branches` 获取元数据；会话头只返回目标 Session。
分支写回执改为 `{session,branches,draft}`，不再复用订阅或目录投影。
历史、队列、过程目录、组内项、概览、详情和 Debug 都走各自的直接查询，不注册观察。
删除观察分页 ACK、`page`、`cancelRead`、`releaseRange`、`history_limit`、基线和详情偏移补丁。
客户端（含嵌入 Web）、CLI 与服务端必须同步切换；运行时不接受 RPC 19。
历史上的会话读取切换见上文；当前会话行为以 [Web 协议](PROTOCOL.md#分页与变化)为准。

schema 45 将 schema 44 的 `session_tombstones` 与 `session_start_tombstones` 合并为前者的并集，删除后者及 `session_starts_tombstone` 触发器；现有首发回执保留。新库直接使用当前 schema SQL 创建；已有 schema 44 须停服并显式离线迁移，正常启动拒绝 44。

schema 44 为 `sessions` 增加持久调度资格 `dispatch_state`，取值为 `idle`、`paused`、`queued` 或 `resume`，默认为 `idle`。已有 schema 43 数据目录须停服后按下方路径离线升级至 47。该步骤为已有会话设置 `idle`，不会延续旧进程的调度授权。

schema 44 同时持久记录删除的 Session ID 并禁止复用，包括级联删除的会话；原有启动回执墓碑会迁入该记录。迁移前没有启动回执且已删除的会话 ID 无法从旧库恢复，调用方不得复用历史 ID。此约束不改变未删除会话的幂等重试语义。

schema 46 将定时任务配置和逐次运行分开保存；该中间版本用 `sh` 标记旧脚本，超时保持 30 秒。当前工具会继续升级到 47，不需要先回退。旧最近结果仅保留已有的一条，未记录的信息不推断；在途脚本记为中断，不重放已认领的一期。迁移不创建新任务，也不执行脚本。

schema 45 的全局会话删除记录和 ID 防复用约束保留；43 已知的首发会话删除记录迁入同一张表。45 的调度状态先原样迁入。迁移时将已暂停 Bot 持久停用并增加对应会话修订号，直至显式恢复；普通会话的旧 `queued`／`resume` 不作为新的启动授权，已入队输入保留。

schema 43 首次引入 `bot_schedules`、修订及最近结果。

schema 42 将旧配置一次性规范化：从持久 Profile 移除 `strict_tools` 标记（工具选择始终严格），
为旧 Bot 创建记录填补缺失的 `enabled: true`，并移除与唯一约束重复的 `items_turn` 索引。
已有 `enabled` 值不变，显式 `strict_tools: false` 仍拒绝升级。运行时不再读取这些旧表示。
自定义 Rust 扩展原用 `ToolPolicy::Always` 的声明继续使用 `ToolPolicy::Selected`。

RPC 19 增加 `session/start`，用于原子创建普通会话并将首条消息入队；`session/create` 保留原有空会话语义。新版 Web 需要包含新方法的服务端，随嵌入资源一起更新。
schema 41 新增首发回执与已删除首发会话的 ID 记录；该步骤不回填或改写既有会话、分支及历史。回执保存原请求身份及输入摘要，不重复保存正文或附件。永久删除会话同时删除回执，只保留用于拒绝迟到重试的会话 ID。

RPC 19 仅支持原生会话（RPC 18 已移除 ACP），并退役 `session/items`，不提供同名兼容入口。
客户端和服务端必须同步更新。过程读取改用 `session/timeline` 和 `session/groupItems`，已确认的
平铺历史使用 `session/debugItems`。这两条路径都不提供原平铺尾页跨过程组的实时追加租约。
RPC 18 → 19 的过程读取切换本身不改变数据库格式。schema 40 恢复与 schema 35 相同的原生表结构和 `AgentConfig` 格式；41 不重写原生配置，42 才进行上述规范化。

自定义 Rust Engine 宿主使用 `TurnId` 作为执行归属：`Events`、`Committer`、Engine 事件和
`ExecutionOutcome` 的归属参数／字段改为 `turn_id`，执行终态直接返回 `TurnResult`。
`ash_core::MessageResult` 已移除；旧终态编码只由 v27 离线迁移读取。
嵌入 SDK 的 `RunRequest`、扩展的 `PrepareContext` 和工具的 `ToolContext` 均改用
`turn_id: TurnId`，不再提供 `message_id`；`RunResult.outcome` 同样使用 `turn_id` 和 `TurnResult`。
在线输出使用 `PartBody::Output(ItemBody)`，`Part::new` 接收 `ItemBody`；通过类型匹配读取
内容或 `ItemSummary::Finished { covered: TurnCursor, .. }`，不再提供 `Part::content()` 和 `Part::summary()`。输入
收据仍是执行期标记，`InboxInput.id` 和 `Received.input_ids` 直接使用 `ItemId`。这些是 Rust
源码和临时 Part 序列化的破坏性变更，不改变 JSON-RPC 或 SQLite 的 Turn／Item 形状。

本版 Web 只读写 IndexedDB 的恢复记录，不再导入或清理旧 localStorage 中的草稿和待确认操作。
原有 IndexedDB 记录不迁库；提交恢复要求原始 `mode`，缺少该字段的记录保留原样、不自动重试。
Web 只自动重放带原始输入及 ItemId 的 `session/start` 请求。旧 `ash.create` 空会话未决记录不会自动重试或清除。
先关闭同站旧标签页并备份草稿；如果新页面提示旧版创建结果未知，核对提示中的会话 ID 后，使用「核对并清除记录」确认解除阻塞。此操作只移除本地待确认记录，不发送请求、不删除草稿或会话。
从只用 localStorage 的版本升级前，请在旧页面复制未保存草稿并核对待确认操作，再关闭旧标签页。
主题、布局等轻量偏好仍使用 localStorage。

从 schema 36–39 升级时，预检报告的 `removed_acp_sessions` 是将从**活动数据库**移除的 ACP
会话数量。迁移删除这些会话及其数据库内的分支、历史和关联记录，不将它们转换成可运行的原生
会话；原生会话、历史、配置及其他状态保留，原生配置解除外层封装。ACP 外部服务和文件不被
迁移器操作。`engines.yaml` 不再读取，但不会自动删除；如此前只配置过外部引擎，需要先配置
原生模型才能继续使用原生会话。源数据库（包括其中图片 BLOB 和被移除的历史）由现有完整备份保留；请勿清理
恢复所需的文件。原生历史中指向已删除会话的非外键来源身份保留原样，不代表会话仍存在。
存在无法安全保留原生数据的交叉依赖、错误的 ACP 绑定、未知配置或损坏外键时拒绝迁移。

启动取得 `ash.lock` 后，在只读连接上检查已有数据库的 `PRAGMA user_version` 和当前表结构。旧版、未知版本或结构不匹配时不会打开可写连接；即使上次进程退出时留下 WAL，拒绝启动也不会把它 checkpoint 到主库。通过检查后才打开 Store 并恢复。
正常启动不重复执行全库事实和完整性检查；离线预检会做这些检查，升级也会校验转换结果。
升级前请审阅预检计数和备份策略。

以下是独立离线工具的路径，运行时不会自动执行：

| 源版本 | 路径 |
| --- | --- |
| 27（已知 Message／Part schema） | 27 → 28 → 35 → 40 → 41 → 42 → 43 → 44 → 45 → 46 → 47 |
| 28–34（已知 Turn／Item schema） | 源版本 → 35 → 40 → 41 → 42 → 43 → 44 → 45 → 46 → 47 |
| 35–39 | 源版本 → 40 → 41 → 42 → 43 → 44 → 45 → 46 → 47 |
| 40 | 40 → 41 → 42 → 43 → 44 → 45 → 46 → 47 |
| 41 | 41 → 42 → 43 → 44 → 45 → 46 → 47 |
| 42 | 42 → 43 → 44 → 45 → 46 → 47 |
| 43 | 43 → 44 → 45 → 46 → 47 |
| 44 | 44 → 45 → 46 → 47 |
| 45 | 45 → 46 → 47 |
| 46 | 46 → 47 |
| 47 | 校验后不写入、不创建备份 |
| 27 以下 | 先用下文对应的历史脚本升到 27 |

离线迁移前请确保没有 Ash 进程或外部 SQLite 客户端访问数据目录。显式应用时必须指定不存在的备份路径；备份不会被自动清理。

在仓库根目录运行 `scripts/migrate-database.sh`。脚本通过 Cargo 调用仓库的 `ash-migrate` 离线迁移器，将数据库升级到当前仓库支持的版本。

```sh
# 预检：检测版本并试转换，不替换数据库
./scripts/migrate-database.sh --data-dir /explicit/stopped/data
# 应用：备份路径必须是不存在的新文件，父目录必须已存在
./scripts/migrate-database.sh --data-dir /explicit/stopped/data --apply --backup /explicit/new-backup.sqlite3
```

不提供默认路径。应用先在同一文件系统准备并校验目标，再备份源库（包括已提交 WAL），最后替换原库；备份不覆盖已有文件。预检只在内存中准备目标，不授予执行资格。未知结构、缺失约束或无法证明的旧引用会拒绝；不同分支的 Bot-worktree schema 20 不是正常升级链。迁移本身不启动模型、不重放请求、不运行恢复；迁移和校验成功后，需另行启动 App 才进入正常启动流程。回退时使用升级前的完整备份和匹配版本，不手改版本号。

schema 27 转换保留输入模式、队列、引用、图片和已确认历史；无法证明的消费位置保持未知。目标图片按 Item 和内容索引逐条回读并逐字节核验，不再额外保留全库目标图片副本；源快照、转换候选和预检的内存目标库仍可能随库大小增长。旧 `steer_by` 不转为持久授权。详细规则见 [Turn／Item](docs/turn-model.md)。旧渠道白名单、QQ 范围策略和凭证环境变量名称在迁移阶段移除；账号、已存入数据库的凭证及会话历史保留。只在环境变量中持有的凭证不会被迁移器读取；需要启用账号时请重新填写凭证。升级后，任何能在平台上私聊已配置机器人的用户都可以触发 Bot；旧群聊和旧飞书聊天 ID 路由仍只读，升级前请确认接受这一变化。

发送方会话已删除时，接收方历史仍保留原调用的身份。早期工具创建记录使用创建账本、子会话归属和初始输入的来源相互校验，保留旧的子会话 ID、输入 ID 和 `steer` 模式。

迁移器不承诺抵抗能并发篡改数据目录或访问已打开 SQLite 文件的本地进程。数据库与文件系统并非一个跨崩溃事务；如应用失败，检查备份和目标状态再恢复。

### 从 schema 45 离线转换到 schema 43

这是给仍需使用 schema 43 的旧版运行时的离线回退，不是升级到 47 的步骤；不能输入 schema 46 或 47 的库。可用此脚本保留 45 源库中的会话、历史、队列和首发回执。
转换把 schema 45 已删除的所有会话 ID 写入 schema 43 的 `session_start_tombstones`。包含 schema 43 防复用修复的旧运行时在普通
创建和首发创建时均拒绝重用这些 ID；但 schema 43 本身没有防重用的数据库触发器，未修补的旧版
schema 43 二进制只在首发创建时检查此表，普通创建仍可能重用 ID。因此须使用包含此修复的运行时，
且不能依赖外部 SQLite 写入维持该保护。schema 43 普通会话删除本身不会生成 tombstone；转换仅保留
回退前已有的删除记录及 schema 43 首发回执删除时产生的记录。
schema 43 无法表达持久调度状态。存在 `paused`、`queued` 或 `resume` 会话时，脚本会报错并保留源库。
转换完成后，旧版运行时按 schema 43 的调度规则处理现有队列。

停止使用该数据目录的 Ash 进程和 SQLite 客户端后，从仓库根目录执行。第一条命令预检，第二条命令备份后应用。备份路径须尚不存在。

```sh
./scripts/migrate-schema45-to-43.sh --data-dir ~/.ash
./scripts/migrate-schema45-to-43.sh --data-dir ~/.ash --apply --backup ~/.ash/ash.sqlite3.before-rollback-to-v43.sqlite3
```

## 历史阶段：schema 35／RPC 16

从 RPC 15 升级需同步更新客户端与服务端。RPC 16 不修改 schema 35 或持久数据，不需要为此执行数据库迁移。

- 退役右侧栏专用的协作历史投影：移除 `session/communications`、快照的 `communications` 字段、同名页和 `communication` 事件。协作输入仍可在接收会话的队列与 Turn／Item 历史中读取，推进规则不变。
- `subscription/subscribe` 和异步分页读取不可与其它方法混在同一批请求中。混合批次整批拒绝，不执行任何成员；请拆成独立请求或只含观察方法的批次。对应的回执先于快照或分页结果发送。
- 会话订阅的首份快照在 `projects` 中带回可见的归属项目，不返回其它项目；Bot 专属隐藏项目仍不公开。

## 历史阶段：Message／Part 与 Goal 续跑，schema27／RPC14

以下保留当时的升级链和阶段记录；“当前”“新库”和“不提供 apply”等时态仅描述当时，
现行版本与操作以上面的 schema 47／RPC 21 节为准。

### 显式有限 Goal 续跑，schema27／RPC14

Goal Active仍是事实。普通非Bot根只有通过 `App::arm_goal` 或 `goal/arm` 显式可信授权后，才
允许Runtime在控制树空闲/当前修订与分支匹配/无暂停Stop/有限策略允许时准入下一轮。策略显式
给轮数、连续无进展次数和授权秒数；到限/到期/失败等待人工，不把Goal自动改成完成或Blocked，
也不强取消已接纳执行。读取/重连/Resume不arm，授权不持久。Stop、实际分支操作、新鲜人工
输入（含对子会话）、Goal编辑和删除撤未来资格；进度仅当前精确自动execution可前移授权修订。
Copy不复制Goal或资格；重启仍仅恢复已确认事实。完整契约见[Goal](docs/goals.md)。

schema27的**关系表不变**，升级原因是新 `InputOrigin::Goal {revision}` JSON payload：旧二进制
无法理解该来源，不能标26继续共享库。离线迁移只验证原26形状并提升版本，不改任何旧行/表/
文件，不创建授权或排队输入。运行时在recover前拒26，停止使用目标目录的全部宿主后：

```sh
python3 scripts/migrate-schema27.py --data-dir /path/to/data
python3 scripts/migrate-schema27.py --data-dir /path/to/data --apply
```

沿既有ash.lock、0600备份、事务/FK/integrity、失败回滚和重复幂等。25先升26，再显式升27；
旧脚本目标版本固定，不跳链。新库直接27；降级只用对应旧备份，不篡改user_version伪装兼容。
自动输入与running assistant在最终校验后同事务插入/认领，过期/失败不留queued“继续”；重启
只封口Interrupted，不能靠旧消息来源重新获得资格。

RPC14新增goal/arm、goal/disarm、goal/continuation及相关DTO，公开InputOrigin增加Goal修订
（十进制字符串）。初始化明确拒13旧客户端，前后端必须同步升级并关闭旧标签页。现有草稿/
恢复操作不自动重发；普通session/send不接受伪造origin。Web仅展示“Goal续跑”来源，不冒充
用户/Agent，不增加自动重放、重生入口或新Goal控制面板。Bot空目录清理工具支持25/26/27，
不会因版本升级开始删除文件。未对用户数据库执行迁移，未重启用户服务。

### 压缩后的动态来源重投影（schema27／RPC14不变）

修复手动压缩丢失准备更新、及摘要等待期间Goal改变后仍确认/发送旧Goal的问题。压缩成功候选
现在先应用原覆盖游标，再以ModelRequest边界观察动态来源/当前结构化Goal，刷新上下文及工具
定义，完整验证预算/payload/收益，最后Summary与新baseline一次确认。固定Core/Profile仍拒变，
不是借手动Start采用今日定义；同typed值保原冻结正文，旧已确认Parts不回写。

因此动态Instructions/Section或工具配置在摘要生成期间改变，可能进入本次新窗口，而非等到
下一模型循环。来源失败确认SummaryFailed、保留原状态/能力/计划，不静默当作撤销；候选拒绝
不先安装工具/上下文。摘要模型里的旧Goal叙述不是状态权威，人工介入撤未来grant而不强撤
在途效果；摘要调用不增加自动根轮数，重开不按摘要恢复授权。不增持久字段、RPC方法、来源
类型或新PrepareBoundary；新旧数据无需额外迁移。详见[上下文](docs/context-updates.md)和
[Goal](docs/goals.md)。

### App观察终止的队列释放（schema27／RPC14不变）

修复App Observer已经在recv等待时收到终止通知，只关闭接收端但保留不可再读取事件及其字节
额度，直到整个Observer丢弃才释放的问题。显式终止原因现统一在返回一次Closed之前丢弃待发
队列；已交付事件仍由调用方持有/丢弃，不强行释放。正常release_observer或sender退出无终止
原因时仍读完buffered事实再None；取消一次recv等待不丢输入事件。

此修复不改变128项/64MiB限额、RPC通知格式、SQLite或运行资格，不为重连/订阅增加Resume。
完整前端销毁/慢响应与跨客户端生命周期后续已在Linux桌面Chromium范围按COMPAT-08补验；
后端测试本身不冒领浏览器验收，完整证据见[引擎验收](docs/engine-verification.md)。

### CLI诊断流分离（schema27／RPC14不变）

`ash run --log`与显式`RUST_LOG`的tracing输出现在明确写stderr。此前fmt默认stdout，可能把
连接/SSE结构日志混进已确认回答，和命令帮助的stderr承诺不一致；依赖旧stdout混排日志的
脚本需改为读取stderr。usage/错误沿原stderr，未增加诊断字段、凭证输出或自动重试策略。

真实子进程用临时HOME/显式data-dir/本机随机端口OpenAI SSE fixture验证成功与stdin第一行、
认证失败、Linux SIGINT，退出后SQLite无running/queued、未确认临时文本不进入stdout或
持久Part且数据目录锁可重新获取。只修日志writer，不改变截断/Yield等其它终态的既有CLI
解释，也不承诺撤销已发生的文件/网络效果。`RUST_LOG`仍优先于--log默认级别。

### 结构化诊断增量（schema28／RPC15不变）

`ash run --log`默认从全局debug收窄到Ash模块debug，其它依赖保留error；避免rmcp等依赖的
调试日志记录原始消息。显式`RUST_LOG`仍覆盖默认过滤器，嵌入宿主自行配置subscriber。
这不是对任意依赖／日志级别的脱敏保证，排障前须评估原始协议内容风险。

在线诊断关联Session／Branch／Turn／Item；engine的execution_id／part_id仅是临时边界，
默认App分别使用相同UUID映射TurnId／ItemId。模型尝试编号是当前执行的本地适配器调用计数，
不证明供应商接收、计费或无外部效果。确认失败仅表示没有成功应答；恢复仍读取Store事实。
协议日志不再输出上游错误正文、工具ID／名称、未知stop reason或output类型原文，错误／事件
本身的返回值不变。日志字段不是RPC或恢复协议，无新增表、权限、自动重试或恢复策略。

### 模型投影 Item 更名为 ModelItem（Rust API 变更，无数据升级）

执行内模型序列类型由 `ash_core::Item` 更名为 `ash_core::ModelItem`，ModelContext、准备／
估计、三种适配器、Runner、内存 SDK 与持久投影直接使用新名；不保留 `Item` 类型别名。
外部 Rust 调用者应更新导入／构造／模式匹配；variant 和 serde JSON 形状不变，Iterator／
Stream 的关联类型 `Item` 不变。新 `ash_core::Turn`／`Item` 现在由离线预检实际消费，
但不应把这些事实类型传给要求 `ModelItem` 的模型投影接口。

这是[Turn 契约](docs/turn-model.md)的命名边界准备，不表示 turns/items 已替换生产表或
Runtime。当前仍为schema27／RPC14，不运行数据库转换、不预占下一版本；不把此处更名
等同全局 Message／Part 重命名，也不增加第二写入路径。TURN-02—07仍需分别完成切换验收。

### 历史阶段：Turn／Item 只读转换预检（当时不提供 apply）

```sh
cargo run -p ash-migrate --locked -- --data-dir /explicit/stopped/data
```

必须显式指定已有目录并停止对应宿主。入口持既有ash.lock、用只读SQLite事务读取原始事实，
不执行Store recovery，不创建源目录／锁／库、不改源表或版本；仅在独立内存SQLite创建
目标19张候选表（含Session／项目／工作区／偏好、创建记录和Bot／渠道），以原子写入＋
完整回读比对验证，不接入旧Store双写。
只打印脱敏计数；固定`scope="turn_item_conversion_only"`、`apply_supported=false`。
Goal修订／tombstone／精确证据，Branch原请求／FIFO／独立provider屏障，以及host操作
稳定输入收据／真实中断轮次、agent_creations及Bot八表均已实际转换存读；源／目标14张
非消息域表逐表核行数后才可返回unconverted_domains=[]，仍不是整库apply资格。原私有
config/origin字符串、任意TEXT偏好、sort_order及独立资源绑定不重建／丢弃。首输入消费
检查点缺失和旧临时提升恢复语义仍待执行切换。ProviderBoundary不是历史cursor。
正常tool创建／投递的Part与输入同UUID历史已处理：输入ID保持，仅冲突输出Part按固定
命名空间v5映射，所有引用统一改；不建永久alias。旧创建重试须按原ledger关联查找，
不能用映射后的Tool ID重新推算旧child／初始输入。Sending／Unknown只保留事实，不补发。
`target_storage_verified`仅表示候选物理存取一致，
成功退出不等于全库可升级，`--apply`明确拒绝。
严格DDL检查对格式不同的历史schema27也可能保守拒绝；不能只改版本号绕过。完整保证、
SQLite WAL sidecar说明及未覆盖范围见[预检契约](docs/turn-model.md#8-历史阶段离线转换预检)。
本次仅在自有临时库验证，未对用户库执行预检或迁移；TURN-02—07生产切换仍待完成。

目标`ash_app::turns`现有真实增量事务及同引擎外部fixture，不只空库candidate导入。它操作
调用者显式持有的Connection，initialize的schema/基础行同事务，仅空库且版本0；不预占
正式schema版本。读/重开不recover，default App仍拒绝非旧schema27，不能把目标库当可用
App数据目录。首输入/准入/确认/结束与图片、Summary、归档及来源mode边界见
[目标事务契约](docs/turn-model.md#9-历史阶段目标存储事务与同引擎切片)。
这不是apply入口，不操作用户库，不宣布旧Runtime及RPC/Web已切换。

## 历史：可选 Goal 状态，schema26／协议v13

schema26 只新增根 Session 的 `goals(session_id,revision,goal,updated_by)`，不回填任何目标，不
改写旧消息、队列、模型配置、Bot／渠道、工作区或操作收据。每根最多一个当前目标，Clear
保留修订 tombstone，防过期写入。创建默认 Paused；Active 是事实，不是调度许可。读取、修改、
重开和迁移均不启动／恢复模型；本阶段没有自动续跑、预算驱动、Goal 面板或独立验证器。
Completed 表示带来源与受检引用的主张，不冒充 verified。完整契约见[Goal](docs/goals.md)。

schema25 正常启动在 recover 前拒绝，停用目标目录宿主后先预览／再显式应用：

```sh
python3 scripts/migrate-schema26.py --data-dir /path/to/data
python3 scripts/migrate-schema26.py --data-dir /path/to/data --apply
```

脚本只新增目标表，沿现有数据锁、0600备份、事务／外键／完整性检查，失败回滚、完成重复
不再备份。历史脚本仍固定输出原版本，完整链继续逐级到26，不改25的Bot策略确认要求。
新库直接26；降级只使用匹配旧版本的完整备份，不用旧二进制直接读新库。

RPC13 仅新增 `goal/read`／`goal/update` 及 GoalRecord 响应类型，Goal修订为十进制字符串；
旧 Session／Message／Snapshot形状与初始化不变。默认 Harness 为根新增 read_goal/update_goal
来源，仍受严格Profile选择；custom不强制构造，现Bot严格名单不自动获得新执行器。`goal`来源
及read_goal/update_goal名称若与现有自定义注入同名，按原唯一性规则拒绝，需改名或选custom
装配，不静默覆盖。工具来源可
指当前尚未确认结果的可信调用，不等同完成证据；证据必须提交时已存在于Store且在控制域内。
公开API／RPC／工具共用CAS，均不改变Scheduler。Copy不复制Goal；同Session的分支操作保留当前
Goal事实但不授予续跑资格；清除不删历史。Bot空目录清理工具同时支持schema25／26，仍不自动
清理非空目录。**本轮未对用户库迁移、未升级运行服务。**

## 模型容量等待与本地调用统计（本身不改变schema／RPC）

共享引擎的每次模型许可获取从无限可取消等待改为**最多120秒**。这只限制capacity acquisition，
不限制同步prepare、模型网络流、整个执行或Goal总时长。等待超时不扣实际attempt、不自动重试
等待；取消优先并结算已等待时间。SDK保留 `AshError::Config` 中可downcast的
`engine::ModelCapacityTimeout`；持久App仍用既有MessageResult::Failed文本和原暂停策略，不
新增HTTP/RPC业务错误类别。原来依赖排队超过120秒的调用方会看到明确失败，需核对宿主容量
或调整提交安排；没有暗中重试或新全局配置开关。

`ExecutionReport` 与 `memory::RunResult` 新增 `stats: ModelCallStats`，区分准备、请求检查、
容量请求/等待/超时和本地适配器调用；摘要和transport retry共用相同计量点。它不进Usage、
checkpoint、Message/Part或数据库，不证明Provider接受/计费；Observer不新增实时统计。
新增公开字段影响穷尽解构/手工构造报告的Rust调用方，按需读取stats或用`..`适配；
`Limits {models,tools}` 和现有模型/工具实现不变。没有数据库升级步骤，也不用因此重新生成
RPC或迁移用户数据。完整边界与公开消费见[SDK](docs/embedded-agent.md#模型容量等待)。

## 历史：通用 Bot 与工作区授权，schema 25／协议 v13

schema 25 新增 `bot_workspaces`（仅标记新 Bot 内部自有 Project）和 `bot_allowed_projects`
（显式额外 Project grants）。Session 既有 `session_workspaces` 仍是固定位置权威，不另存 cwd。
新 Bot 无需业务 Project，在 `data/bots/<id>/workspace` 创建自有位置；已有 Bot 根／子和独立
Copy 的位置不迁移、不接管外部目录，旧 Project 不因迁移隐藏。删除仅解除 SQL 关系，自有目录
和仍被引用的 Project 保留，不执行自动 filesystem GC；不要手工删除仍被会话引用的目录。
已经退役且无引用／终端的**空**自有工作区可显式离线回收，见[清理工具](docs/bot-workspace-cleanup.md)。
`cleanup-bot-workspace.py --data-dir <dir> --project-id <UUID>` 先只读预览，重复加 `--apply` 才
持锁、备份并回收一个明确身份；不改变 schema25／RPC13，不自动删除任何文件或父目录。
非空、旧 Bot 无所有权标记、业务项目、有 Copy／工作区／grants 引用或存活 tmux 终端均拒绝。
文件系统与 SQLite 不共同回滚；移除空目录后元数据提交失败，可按同身份重试完成，不恢复
目录属性。此命令不是迁移的一部分，运行时从不自动执行。

旧 schema 24 在正常启动前拒绝，离线先预览：

```sh
python3 scripts/migrate-schema25.py --data-dir /path/to/data
# 无 Bot 的库不需要下列确认；存在 Bot 时，先审阅能力变化再显式接受：
python3 scripts/migrate-schema25.py --data-dir /path/to/data --apply --accept-bot-policy-change
```

通用 Bot 内部固定 Profile 增加文件／Shell 与工作区查询能力，不等价于旧协调 Profile。
迁移仅接受冻结的原严格内置 Bot 策略，保留 skills/mcp 选择及标准 BASE/空 system_prompt；
自定义 tools、正文、非严格 Profile 或无法表达的固定 system_prompt 明确拒绝并报告 Bot ID。
必须先用匹配旧版本的配置入口核对约束或人工制定转换，不能让确认开关绕过不可转换条件。
当前配置和原始 creation_spec 分别检查／转换，原模型跟随/覆盖、启停意图和创建身份各自保留，
不把当前编辑结果写回原始请求。已确认消息、Context/baseline、图片、队列、渠道去重和路由不改。

脚本沿用锁、0600 完整备份、事务、外键与完整性检查；失败回滚，精确重复不再备份；无 Bot 时
仅演进表结构。此前脚本的目标版本仍固定，完整链为 `18 → 19 → 20 → 21 → 22 → 23 → 24 → 25`。
只用对应版本的完整旧备份降级，旧二进制不能打开 25。**未对用户库执行迁移或重启用户服务。**

RPC v13 的 Session DTO 新增 `workspace_id`，v12 初始化明确拒绝；Bot REST 同时改为
`CreateBot {id,config}`／`BotView {session,configuration,workspace}`，移除 project_id/Profile
编辑与模板列表。旧 REST payload 明确拒绝。schema、RPC 与 REST 是不同兼容边界，前后端必须
一起更新并关闭旧标签页；本地 IndexedDB 不自动重放操作。终端 WS 同步切至 resize→ready、
消费 ACK 与 detached，不能混用新旧终端前后端，详见[终端整合](docs/terminal-integration.md)。

## 历史：Session 工作区引用，schema 24／协议仍 v12

schema 24 新增 `session_workspaces(session_id,project_id)`，每个 Session 从自己现有的
`project_id` 回填执行资源引用。产品归属、parent/root、配置、历史、渠道、OperationId、队列及
Bot enablement 不改；不解析或改动项目文件、不恢复进程启动权限。后续显式绑定仅由受信 Rust
API 提供，不新增 RPC 参数、Session DTO 字段或浏览器选择器，协议保持 v12。

旧 schema 23 正常启动在 recover 前拒绝，须停止所有使用目标数据目录的宿主后预览／显式应用：

```sh
python3 scripts/migrate-schema24.py --data-dir /path/to/data
python3 scripts/migrate-schema24.py --data-dir /path/to/data --apply
```

脚本校验源表／约束，沿用离线锁、0600 完整备份、事务、外键／完整性检查；失败全部回滚，
重复执行不新增备份。更早库按 `18 → 19 → 20 → 21 → 22 → 23 → 24` 逐级升级，历史脚本的
输出版本仍固定。只能以匹配旧二进制的完整旧备份降级，旧 schema 23 二进制不能打开新库。
本轮所有迁移仅针对独立临时 fixture，**未升级用户库或重启正在运行的服务**。

执行位置与权限边界见 [工作区](docs/workspaces.md)。已绑定目录失效时下次执行准备明确失败，
不回退归属目录；已有创建的幂等结果不被今天的 FS 状态重新否决。没有受管 Git 资源创建／清理。

## Rust Harness 装配入口（其自身不改变 schema／协议 v12）

新增 `App::open_with_harness` 注入运行时工具／扩展，`create_session_with_config` 保存已有完整
AgentConfig 快照；原 App::open／内置 Profile 创建和 Bot／子默认保持。没有新持久字段或旧库回填，
不需要因这两个入口执行迁移；已有版本升级链仍按下文进行。

`Harness::custom` 不构造默认 Instructions／Skills／MCP／Collaboration，重开须重新提供引用能力。
严格 Profile 的角色不可用名称由装配来源 `Extension::tool_names()` 明确声明，且仅在来源实际
贡献工具快照后参与名称校验；默认 App Collaboration 声明仍保持原七个名称。中立能力层不再
硬编码协作名称或特殊来源 ID，没有来源／声明的自定义 App 或直接 SDK 选择缺失工具时明确失败。
仅名为 `collaboration` 的自定义来源不再隐式获得豁免，需显式声明。默认方法保持现有 Extension
实现源码兼容；声明不安装执行器、不绕过严格名单或执行授权，不改变 schema 24／RPC v12。
完整 API、资源存活期和保证范围见 [Harness](docs/harness.md)。

## 程序协作接受身份：schema 23 / 协议仍 v12

schema 23 为受信 Rust App 程序协作保存独立的宿主 OperationId，不伪造 ToolContext 或工具 Part。
`agent_creations` 保留旧工具 source_part／原始创建身份，另加 source_operation，二者互斥；
`host_operations` 以 owner／operation_id 保存完整请求和原收据，直至 owner 删除。
删除 target 后仍可重放原收据，但不会重建 target 或重新授予运行资格；该表不是执行日志或自动恢复队列。

schema 22 → 23 显式离线迁移：停掉所有使用目标目录的宿主，先预览再 apply，正常启动不自动升级。

```sh
python3 scripts/migrate-schema23.py --data-dir /path/to/data
python3 scripts/migrate-schema23.py --data-dir /path/to/data --apply
```

迁移仅演进创建身份表并增加接受 ledger，保留原有项目／消息／图片／工具来源／Bot 模型及渠道事实。
旧表约束、外键与统一 Context 边界须通过检查，失败回滚；已有异构 Bot-worktree 库不直接导入。
本轮仅临时 fixture 验证，未迁移用户库。更早库按 `18 → 19 → 20 → 21 → 22 → 23` 逐级升级，
每个历史脚本使用固定版本格式，不能因当前 schema 改动而产出混合版本。

无新增 RPC／wire 作者身份，协议保持 v12；受信句柄只由 App 公共 Rust 入口建立。
程序代表 owner Session 委派，真实输入引用只作 provenance，不证明请求由模型生成。
完整 API 和恢复保证见 [程序协作](docs/programmatic-collaboration.md)。

## 模型默认与 Bot 覆盖：schema 22 / 协议 v12

普通默认和可选子 Agent 默认统一保存在 SQLite preferences；model.yaml 仍只保存 Provider／模型目录，
不引入另一份默认真值。旧普通默认和 CLI `--model` 的现有启动选择／持久更新行为保持；新增子默认
未设置时使用普通默认，不继承父当前模型。默认变化不批量改旧普通会话或已有子 Agent。

schema 22 只给 `bots` 新增 nullable `model_override`。已有 Bot 一律从当前 `sessions.config.model`
回填为显式覆盖，保持实际既有行为，不从原始 creation_spec 猜测今天是否仍跟随；原始创建幂等身份、
消息、图片、Context、项目和渠道关联不改写。新版 Bot 创建／更新的 null 表示真正跟随普通默认，
在后续执行准备解析，活动执行不热换。session/setModel 对 Bot 表示显式覆盖，二者同事务保存。

schema 22 交付时正常启动拒绝 schema 21，当前版本还需继续升级至 24；均不自动迁移。先停止全部使用目标目录的宿主，备份后预览，再显式应用：

```sh
python3 scripts/migrate-schema22.py --data-dir /path/to/data
python3 scripts/migrate-schema22.py --data-dir /path/to/data --apply
```

更早版本按 `18 → 19 → 20 → 21 → 22 → 23` 升级，脚本保持各阶段既有格式；Bot-worktree 异构 schema 20
仍不能直接导入。迁移沿用离线锁、完整备份、事务与完整性检查，失败回滚，重复执行不改写。
本轮仅在临时 fixture 验证，**没有升级用户数据目录或重启服务**。降级须使用与旧二进制匹配的完整
备份和独立目录，不能用旧代码直接打开新 schema。

RPC 新增 model/defaults／model/setChildDefault，并明确分开全局默认和必填身份／revision 的会话切换
参数；Bot 管理资源返回 model_override。前后端必须同时升级至协议 v12，旧 v11 明确拒绝。
目录后来删除被引用模型时保留执行准备的默认回退，不静默修改子默认或 Bot 覆盖模式；保存新的
无效引用则拒绝。管理页会显示未解析的失效引用，用户可主动改为跟随。

## 文件资源响应：原始字节替代 JSON／Base64

`/api/workspace/file` 默认预览和 `download=1` 下载现在返回原始字节及准确 Content-Type／Length，
旧 FilePreview JSON 解码调用方须同步改用 raw reader，前后端一起更新。消息图片提交仍使用原格式，
不改变 SQLite schema／RPC 版本，也不重写现有附件数据。

预览实际读取保留 2 MiB 上限，超限 413；下载不受该预览限额／整体 10 秒期限约束，打开阶段仍限时，
原生浏览器管理流式保存。HTML／SVG 增加无 allow-same-origin 的 CSP sandbox 和 nosniff，
不是可信同源页面；绝对／目录外路径和普通 symlink 仍沿现有语义，不新增文件沙箱。
旧前端不能通过同一资源继续读取 JSON，请刷新到匹配版本；无旧接口并行降级。

## 历史阶段：浏览器恢复存储 IndexedDB v1（独立于服务端版本）

以下为当时的导入行为；当前版本已停止导入，见本文开头。

Web 将 `ash.input.*`、`ash.uncertain.*`、`ash.create.*`、`ash.copy.*`、`ash.branch.*` 五类业务恢复记录
迁入同源 IndexedDB `ash-recovery` 的 `recovery` 仓库；主题、布局等轻量偏好继续使用 localStorage，
服务端 SQLite 和 RPC 不因浏览器存储迁移而改变；后续 MODEL 升级到 schema 22／v12 见上一节。首次访问对应记录时惰性迁移：事务提交后才删除仍与读取时相同的
旧源；失败保留原数据并提示，已有新值或 tombstone 不被重复迁移覆盖。损坏数据不当作空记录重试。
旧 uncertain 缺 mode 仍按 Steer 恢复，Session／Message／Branch、模型和原操作参数保持不变；
已废弃的 `ash.draft.*` 不读、不删。没有 localStorage 降级或重连自动离线重放。

升级前关闭旧版本标签页，再刷新到新前端；旧页面只写 localStorage，不能通过 IndexedDB 的
version-change 通知强制停用。新标签页通过事务 revision 检查冲突，不自动覆盖其他页的新状态；
删除保留 tombstone，阻止迟到保存复活。发生冲突先复制当前未保存内容，再刷新核对。
发送确认的身份／草稿、分支恢复草稿／确认、创建时草稿转移分别原子提交。
新草稿局部模型选择随草稿保存，不再修改全局默认；已开始创建的重试仍使用原始模型。

降级到旧前端不会把 IndexedDB 记录回填到 localStorage；因此旧页面不能恢复升级后新增的草稿和
待确认操作。不要为了降级清除浏览器站点数据；先核对未确认操作，保留当前页面中的未保存内容。
pagehide 只做尽力保存，不承诺真实关页一定提交；浏览器驱逐／手动清除站点数据仍会丢失本地恢复
记录，不能把它当作服务器备份。本次实现不自动改写用户浏览器，实际迁移只在使用新前端访问时发生。

## 请求预算与压缩校准：不额外增加 schema / 协议版本

本次预算校准复用已有 `message_parts.payload` 中的内部 ResponseEnd，不新增表、列、历史日志或
公开 DTO，不需要数据库 schema 升级或数据迁移；该机制交付时为 schema 21／v11，当前模型
默认变更的 schema 22／v12 见顶部。
压缩仍只替换模型上下文投影，原消息、Part、工具结果和图片继续保存在既有历史中，不重写或
回填旧记录。原始 App 消息、内部调试和 export 可查看 checkpoint 来源；公共消息、过程页、
观察增量及 `session/debugMessages` 索引不暴露内部 budget，本次不新增 Web UI。

Rust 的 `PartBody::ResponseEnd` 从无字段变为 `{ budget: Option<BudgetCheckpoint> }`；构造无
checkpoint 的标记需用 `budget: None`，匹配可用 `{ .. }`。内部 JSON 的 `budget` 字段缺省为
None，None 不写入 JSON，因此新版仍可读取既有 `{"kind":"response_end"}`，无校准信息时采用
完整请求估算。新的 checkpoint 包含估算器版本、请求身份/前缀指纹、估算输入和观察输入，
随正常 Part 确认持久化，不从旧累计 usage 猜测或补造。恢复只沿所选父链读取 ResponseEnd；
baseline、成功 summary 和 continuation reset 使旧校准失效，后续有效 checkpoint 可再次恢复。
Fork/Copy/Edit 保留的校准数据仍须通过请求 scope 验证；编辑覆盖的前缀不可继续复用旧观察。
估算器版本现为 3：在版本 2 的视觉规则修订基础上，将 Anthropic structured-output
`output_config.format` 纳入计费输入的本地粗估，而非输出预留。版本 1／2 checkpoint 均失效并
自动回退完整重估，不改写旧 payload，不影响旧历史可读性，也不需要 schema 迁移；
后续合格响应再建立当前版本的校准。该粗估不代表真实 Provider 账单或效果已验证。

这只是新版读旧数据的兼容，不是双向兼容。旧二进制的 `deny_unknown_fields` 解码不能读取
带 `budget` 的新 ResponseEnd payload，即使数据库 schema 号相同也不能安全降级读取新写入。
需要回退时先停掉所有使用目录的进程，保留新数据目录，并用升级前的完整备份在独立目录运行
匹配旧二进制；不要覆盖运行中的数据库，不复制 `-wal` / `-shm`，备份后的新写入不会合并回旧库。
本次文档更新不代表已迁移真实用户数据、重启服务或完成 live-provider benchmark。

模型适配器的 `ModelEvent::Usage` 改为类型化 `ModelUsage` attempt 快照：未知不等于零，同一
attempt 的累计快照合并而非相加；cache 统计是总输入子集，reasoning 是总输出子集。执行 Usage
继续累计各次真实调用，但不能作为当前窗口占用。预算依赖最终 prepared 请求及其配置身份，
输出预留只扣一次，路由、配置、前缀或估算版本不匹配时放弃校准。自定义 ModelClient 应报告
解析后的输出预留和 prepared estimate/config identity，未报告的信息不伪造成观察值。
最终 HTTP wire JSON 的解释和估算归 `ash-protocol`；`ash-core` 只保留共享估算类型、视觉规则
及中性请求回退。Provider 容量拒绝由协议适配器归一为 `ProtocolError::ContextLimit`，执行器
不再解析原始 Provider 错误 JSON 或字符串判定容量恢复；自定义 `ModelClient` 同样需报告此
类型化错误，不能只返回带容量关键词的普通 `Upstream` / `InvalidRequest`。

摘要的输出上限是偏好，最终由协议层结合原生配置解析。Chat Completions 的请求级上限默认使用
`max_completion_tokens`；显式仅配置 `max_tokens` 的旧接口继续使用旧字段，不额外注入现代字段。
原生选项仍优先，不自动修正用户显式配置的相互冲突字段。Anthropic 未配置原生 `max_tokens` 时，
若较小摘要上限会破坏原本合法的手动 thinking 预算，保留普通请求的 8192 上限；不缩减 thinking
预算，也不修复原本已非法的配置。摘要准入按最终请求上限预留，不能仍按较小偏好计算。

自动压缩阈值为输入预算 B 的 80%，按约 16% B 保留近期原文；候选须降到不超过 70% B，且相对
压缩前完整请求至少节省 10%。近期范围按安全交互／回复边界调整，超长执行可覆盖同一
Message 内的已确认 Part 前缀；Summary 的可选 covered_part 缺省时仍表示覆盖整个 Message。
摘要最多三次实际 attempt；失败、取消或收益不足保留原上下文。手动压缩补齐实际有效的工具
schema 后验证完整候选，但不替换冻结 Instructions，仍原子确认 Summary 与 ContextBaseline，
不额外续跑。软阈值下失败也停止本次执行，不隐式回退原请求。
无可靠持久回读引用时，不摘要包含原始输入图片或工具图片附件的前缀；只能选图前安全前缀，
无法释放足够空间时明确失败并保留原图。详细规则见 [DESIGN.md](DESIGN.md#request-budgeting-and-compaction)。

## 协作工具：子 Agent 职责名称

`spawn_agent` 新增必填 `name`，用于简短、稳定地描述子 Agent 的可复用职责；名称去除首尾空白后
不得为空，不要求唯一。旧调用方、自定义提示词和测试夹具需要补充该参数，不能继续只传首任务。
`profile` 仍选择执行能力与约束，`message` 仍是首任务，后续操作仍以 `agent_id` 寻址。

名称写入已有 `Session.name` 并随 `list_agents` 返回，不增加 `purpose` 或数据库字段，亦不改变
Web 协议结构，无需增加 schema 迁移。已有会话名称及历史工具参数保持原样，不批量重命名或改写。

## 历史：Bot 与渠道持久化：schema 21

schema 21 在 web schema 20 上增加 `bots`、`channels`、`channel_inputs`、`bot_tasks`、
`channel_deliveries` 和 `channel_cursors`。Bot 仍是普通根 Session，不引入第二套执行生命周期。
新建数据库直接为 21；项目排序、Session、Message/Part、图片、私有参数/结果、Profile 与冻结
context 均不改写。渠道入站去重以同事务持久化的 `(channel_id, external_id)` 回执为准；新回执分配
新 MessageId，不再从可复用的渠道字符串 ID 推导。删除渠道后重建同名绑定会产生新请求，不能
将保留的历史消息重新绑定到新会话；删除前请求也不能通过新绑定回复。已有回执和 MessageId
保持不变，本次修复不增加 schema 或回填数据。

schema 21 版本正常启动只接受新库或 schema 21；当前版本还需继续升级至 22、23、24。web schema 20 在 recover 前明确拒绝并提示迁移；
先停止使用目标目录的全部 Ash 进程，再预览并显式应用：

```sh
python3 scripts/migrate-schema21.py --data-dir ~/.ash         # 预览 20 → 21
python3 scripts/migrate-schema21.py --data-dir ~/.ash --apply
```

更早版本按 `18 → 19 → 20 → 21` 顺序执行。schema 21 迁移沿用离线锁、0600 完整备份和单事务；
失败回滚，重复执行不改动。它只接受主 web schema 20，并拒绝 Bot worktree 曾使用的异构 schema 20
（已有 Bot 表、缺少 `projects.sort_order` 与统一 context 边界）；不自动导入或救援该数据，
需保留在独立数据目录或人工核对。

2026-11-12 已按用户指令将本机 `~/.ash/ash.sqlite3` 从 20 升级至 21。
迁移前确认无 Ash 进程或数据库文件占用，脚本取得目录锁并创建权限 0600 的完整备份：
`~/.ash/ash.sqlite3.before-schema21-e012f8b7839d436c8d9e1e8bf8e8991f.bak`。
迁移后与备份逐表按 rowid 顺序计算完整行摘要，原有 8 张表内容完全一致：12 个项目、
1,199 个会话、1,389 条分支、11,480 条消息、172,767 个 Part、545 条图片数据、
705 条 Agent 创建记录及 1 条偏好。新增 6 张 Bot/渠道表均为空；完整性和外键检查通过。
本次仅迁移该本机目录，未启动服务。

## 历史：统一 Prompt 窗口：schema 20 / 协议 v11

Context Part 的 update 现在是内部 `ContextRecord {update,text,model_text}`：类型化语义与确认时冻结的模型
段落正文同时持久化。ContextBaseline 保存 records 和该窗口完整冻结的 system 字符串；
恢复不重新读取当前文件、当前日期或新版 renderer。新增 Section（source/key 身份）与类型化
Environment（cwd/date/utc_offset/os/arch），以及不公开的 ResponseEnd/ContinuationReset 边界。
公开 Context DTO 仍只暴露类型化 update，新增 section/environment 类别；Web 握手升至 v11，
v10 客户端明确拒绝，前后端必须同步更新。

该版本发布时正常启动只接受新库或 schema 20；旧库通过显式离线脚本迁移，不在运行时保留兼容解码。

```sh
python3 scripts/migrate-schema19.py --data-dir ~/.ash --apply # schema 18 → 19
python3 scripts/migrate-schema20.py --data-dir ~/.ash         # 预览 19 → 20
python3 scripts/migrate-schema20.py --data-dir ~/.ash --apply
```

停止使用目标目录的全部 Ash 进程后执行。脚本取得 ash.lock，创建 0600 SQLite 完整备份，
在单事务内转换并校验完整性和外键；失败回滚，重复执行不改动。20 的脚本使用 Rust 工具链
构建离线上下文转换器，需要在当前仓库中执行；不读取当前 AGENTS、技能或系统环境充当历史值。

这是数据兼容转换，并非原始提示词逐字重放。旧库没有冻结 system、历史 Environment 和完整的
内部回复/continuation reset 边界；旧类型化上下文转换为 ContextRecord 并冻结重建正文，baseline
增加 migration/schema19 Section 明确标记这些缺失事实。system 由这些记录重建；当前环境与
Core/Profile 在下一次执行时作为新观察记录。每个旧执行末尾追加 ContinuationReset，使旧模型
续传状态失效；原 provider 数据保留。未知内部回复边界不伪造为 ResponseEnd。
Message/Part/Branch 身份、旧 Part 位置及 rowid、输入队列、工具参数/结果、图片和配置保留。
部署需要同时更新协议 v11 的前后端。

2026-11-10 已按用户指令将本机 `~/.ash/ash.sqlite3` 从 18 经 19 升级至 20。
备份（权限均为 0600）：

- `~/.ash/ash.sqlite3.before-schema19-023155541ddc490ba67cebe865409a04.bak`
- `~/.ash/ash.sqlite3.before-schema20-11c3f661179b4a34a6aadcdfc6769f73.bak`

先在完整副本演练，并使用新版 App 读取 815 个会话视图和全部 8,273 条消息的完整及公开投影。
正式升级后对照 schema19 备份逐表核对：12 个项目、815 个会话、977 条分支、8,273 条消息、
289 条图片数据、376 条 Agent 创建记录及偏好完全一致；所有旧 Part 的 ID、rowid、位置、
私有参数/结果、provider 数据及非 Context 正文保留。128 条 Context 和 607 条 baseline 转换，
2,855 个旧执行追加 reset。完整性和外键检查通过；8081 后端已恢复并验证协议 v11 握手。

## 历史：项目顺序：schema 19

项目顺序现由服务端持久化，`projects.sort_order INTEGER` 只用于存储；公开 Project 结构不增加
字段，`projects` 返回的有序数组是权威顺序。新目录首次登记追加到末尾，重复登记、重命名、归档
及恢复不重置位置。重排将未归档项目移到另一个未归档项目前，空锚点表示末尾；事务中按现顺序
重写连续整数。不存在的源或锚点报 NotFound，归档项报 Conflict，自身锚点在验证后无操作。
重排不广播事件，发起页面立即调整本地顺序并保存，失败时恢复；其他已连接客户端在下次刷新或
重连时获得新顺序。默认模型修改仍持久化，但不再广播 Preferences；操作页面保存成功后主动
刷新模型列表，其他页面在连接初始化或打开模型选择器时按需读取。服务器默认模型仍为共享配置。

正常启动不会自动迁移 schema 18。停止使用目标 data-dir 的全部 Ash 进程后，先预览再应用：

```sh
python3 scripts/migrate-schema19.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema19.py --data-dir /path/to/data-dir --apply
```

脚本仅接受 schema 18，更早版本按历史链升级；重复运行 schema 19 无操作。应用时取得 `ash.lock`，
先创建权限 0600 的完整 SQLite 备份，再在单事务中增加排序列，按旧 `projects.rowid` 升序初始化
连续整数（包括归档项目），并清除旧宿主在已撤回 Followup 上遗留的 `steer_by`，检查外键和完整性
后提交，失败回滚。清理不依赖关联执行是否已结束；原始输入模式、投递状态、身份、回执与正文不变，
只移除已无效的临时提升。旧 rowid 只能近似首次登记顺序，不能还原从未持久化的历史用户排序，
且不代表旧版按目录名排序的显示顺序。旧应用结构冻结于 `scripts/fixtures/app-schema18.sql`；
除该无效提升外，消息、会话、图片、配置和 provider 数据不变。

需要回退迁移时停止全部使用该目录的进程，将脚本打印的 `ash.sqlite3.before-schema19-*.bak`
复制到独立恢复目录并命名为 `ash.sqlite3`，保留 0600 权限和必要配置，使用 schema 18 的匹配版本
显式指定该目录启动。不要覆盖使用中的数据库，不复制 `-wal` / `-shm`；备份后的新写入不合并回旧库。

### 已是 schema 19：修复撤回输入的旧提升

如果此前已升级至 schema 19，重新执行迁移不会清理旧提升。停止使用目标 data-dir 的全部 Ash
进程后，使用显式离线修复（包括从旧记录复制出的副本）：

```sh
python3 scripts/repair-withdrawn-promotions.py --data-dir /path/to/data-dir
python3 scripts/repair-withdrawn-promotions.py --data-dir /path/to/data-dir --apply
```

脚本仅支持 schema 19，预览打印待修复数量。`--apply` 取得 `ash.lock`，有匹配记录时先创建权限
0600 的 `ash.sqlite3.before-withdrawn-promotions-repair-*.bak`，再于单事务清空已撤回 Followup 的
`steer_by`，检查外键和完整性后提交；失败全部回滚。没有匹配记录时不创建备份、不修改数据库，
重复运行无操作。排队、已认领、已消费输入与显式 Steer/Inject 不变，不更改 schema 或 provider
continuation，也不授权执行。正常启动与读取不自动修复旧记录。

需要回退修复时，同样停止全部进程，将本次 `before-withdrawn-promotions-repair` 备份复制到
独立恢复目录并命名为 `ash.sqlite3`，保留 0600 权限和必要配置，用 schema 19 匹配版本显式
指定该目录启动；不要覆盖使用中的数据库或复制 `-wal` / `-shm`，备份后新写入不会合并。
本轮没有迁移或修复真实用户目录，也未切换运行服务。

## 历史：存储派生状态清理：schema 18 / 协议 v10

本次只升级数据库结构，不改变公开消息、通信分页或 Web 协议。停止使用目标 data-dir 的全部
Ash 进程，先预览，再显式应用：

```sh
python3 scripts/migrate-schema18.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema18.py --data-dir /path/to/data-dir --apply
```

脚本仅接受 schema 17；更早版本必须按历史迁移链依次升级。应用时取得 `ash.lock`，先创建权限
0600 的完整 SQLite 备份，再在单事务中删除 `messages.public_bytes`、`messages.source` 和
`messages_source` 索引，并新增 `messages_branch(branch_id)` 索引以支持调试列表按分支和
插入顺序取页，检查外键与完整性后提交。失败回滚，重复执行 schema 18 无操作；schema
17 结构冻结在 `scripts/fixtures/messages-schema17.sql`。消息 rowid、身份、顺序、回执、Parts、
图片和 provider 数据不变，也不因这次存储清理失效 continuation。公开预算继续按实际投影计算；
通信来源统一从 `InputOrigin` 派生，不再维护第二份来源事实。

需要回退时，停止使用该 data-dir 的全部进程，保留 schema 18 目录供排查；将脚本打印的
`ash.sqlite3.before-schema18-*.bak` 复制到独立恢复目录并命名为 `ash.sqlite3`，保留权限 0600，
复制必要配置，再用 schema 17 / 协议 v10 的匹配版本显式指定恢复目录启动。不要覆盖使用中的
数据库或复制 `-wal` / `-shm` 文件。备份后的新写入不会合并回旧库。本轮未迁移真实用户目录。

### MCP 工具身份

MCP 精确搜索与调用均区分大小写，关键词搜索仍忽略大小写。远端工具名接受 1–128 个 ASCII
字母、数字、`_`、`-`、`.`；本地名称不再套用 provider 工具声明的 64 字节限制。服务配置名仍只
接受 ASCII 字母、数字、`_`、`-`。本地名称为 `mcp_<服务名编码>__<远端名编码>`，两个分量均将
`_` 编为 `_u`、`.` 编为 `_d`，避免命名空间碰撞。例如远端 `admin.tools_list` 在服务 `my_api`
下成为 `mcp_my_uapi__admin_dtools_ulist`。旧的不含下划线或点号的分量名称不变。

Profile / Skill 中显式列出的 MCP 工具名需同步采用新目录中的名称；不增加旧名别名或调用降级。
历史工具 Part 保留原名称和结果，不重写历史事实；新的搜索与调用只使用当前目录名称。

## 历史：输入调度：schema 17 / 协议 v10

停止使用目标 data-dir 的全部 Ash 进程，先预览，再显式应用：

```sh
python3 scripts/migrate-schema17.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema17.py --data-dir /path/to/data-dir --apply
```

仅接受 schema 16；更早版本先依次执行历史迁移。应用时取得目录锁，创建权限 0600 的完整
SQLite 备份，在单事务中转换并检查完整性；失败回滚，重复执行 schema 17 无操作。schema 16
结构冻结在 `scripts/fixtures/messages-schema16.sql`。旧 active 映射为 steer、passive 映射为
inject，非输入消息原有默认值也按相同规则映射；保留消息身份、插入顺序和 Received 关联。
未对真实用户目录执行迁移或切换服务。

模式映射不代表旧调度算法完全兼容：旧队列存在主动输入授权时可能先 claim passive 队首；
新调度优先以最早非 inject 为独立任务起点，仅显式 Resume 可在没有其他任务时以 inject 启动。
本次不改变历史 Part、Received 顺序或模型正文投影，provider continuation 及其失效边界保持不变，
不重写或无差别失效历史 continuation；新输入仍按既有来源规则投影为 user-role。

新提交使用 followup、steer、inject；原始模式不可变，已排队用户 followup 可针对当前执行
提升，未消费时回退。协议 v10 要求 send 显式提供 mode，增加 session/promote，前后端必须
同步更新。调度与 Resume 语义见 [COLLABORATION.md](COLLABORATION.md)。
浏览器仅在恢复持久化待确认提交时，将 v10 之前缺少 mode 的记录归一为 steer；运行中的提交
始终带明确模式，并由服务端核验原始身份，不根据提升后的有效模式猜测提交结果。
新建及离线迁移库的可启动队列索引命名为 `messages_startable_queue`；已存在的 schema 17 库
可以保留同一谓词的旧索引名，无需为名称升级数据库。

需要回退时，停止使用该 data-dir 的全部新旧进程，保留当前 schema 17 目录供排查；将脚本输出的
`ash.sqlite3.before-schema17-*.bak` 复制到一个独立恢复目录并命名为 `ash.sqlite3`，保留权限 0600，
复制所需配置，再用 schema 16 / 协议 v9 的匹配二进制与前端显式指定该恢复目录启动。
不要把备份覆盖到仍在使用的数据库上，也不要从新目录复制 `-wal` / `-shm` 文件。
这不是逆向迁移：备份之后写入的新消息不会合并到旧库，须先确认可接受该数据边界。

## 历史：2026-11-03 审查修复：schema 16 / 协议 v9

本轮需要前后端同步更新，正常启动不自动迁移旧数据库。未对真实用户目录执行迁移或切换服务。
停止使用目标 data-dir 的全部 Ash 进程，先预览，再显式应用：

```sh
python3 scripts/migrate-schema16.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema16.py --data-dir /path/to/data-dir --apply
```

脚本仅接受 schema 15，取得目录锁并创建权限 0600 的完整 SQLite 备份后，在单事务中迁移。
已到 schema 16 时重复执行不改动；失败全部回滚。schema 15 的结构冻结在
`scripts/fixtures/messages-schema15.sql`；更早版本先按原迁移链到 15。

历史 `ContextUpdate::Agents` / `ContextKind::Agents` / `AgentSummary` 及其 Runtime、Copy、DTO、
Web 展示和目录预算分支删除，不再保留兼容解析。旧 Agents Context 以原 PartId 转为明确标注
“历史快照，非实时状态”的 Text，保留原始 JSON。Baseline 移除该类别，将其信息保留为紧邻
baseline 之前的历史 Text；baseline 身份、其余 Part 的相对顺序和摘要覆盖引用不变。
这是有意的模型投影变化：旧概览不再替换有效 Context 类别，而是普通历史文本，可随正常摘要覆盖。
迁移重算受影响消息公开预算，并失效相关分支的旧 provider continuation；保留原 provider 数据、
完整工具输入/结果和图片。不解析历史文本中的身份，也不在 Copy 时赋予控制权或重映射文本。

schema 16 新增会话消息索引，支持调试列表按会话内插入顺序分页，避免对完整会话排序。
协议 v9 拒绝 v8 和更早客户端；归档 RPC 改为
`session/setArchived { session_id, archived, expected_revision }`，删除 `setMark` 和 mark/value 参数。

其他修复不改变执行时机：Preparing 已有完整调用及有界预览，仍等待执行且详情返回 NotReady；
前端不再显示“正在生成参数”。扩展配置保存计入命令共享字节预算；工具正文与文本附件共享
64 KiB 的头尾截断预算，图片和文本顺序不变。过程范围恢复采用新页面的末端事实，清理假补齐入口。

## 历史：2026-11-03 接口与兼容代码清理（schema 15 / 协议 v8）

该阶段不改变 SQLite schema 15 或 Web 协议 v8，不需要迁移当时的合法数据。
消费关联改为 `PartRef`，JSON 字段保持不变；缺少 `part_id` 的非法消费关联不再可反序列化。

Rust API 收窄：Agent 删除 `installing_tools`、`pushing_tools`、`restrict_tools`、`tools` 和
`system_prompt`；基础工具通过 `Agent::new` 提供，Profile 和扩展能力由执行期 Capabilities 统一选择。
重复工具名在准备阶段报错，不再静默替换。`ash-protocol` 不再重导出 core 模型类型，调用方直接从
`ash_core` 导入。App 的归档方法为 `set_archived`；Web `session/setMark` 的 `archived` 参数不变。
App 配置 API 统一返回 `AshError`，其 Config/Storage 负载由字符串变为保留 source 的 boxed error。

共享工具定义保留标准 JSON Schema；提供商所需的元数据裁剪只在协议请求边界进行，
保留可选字段的 nullable 语义，属性缺失与显式 null 不互相替代。
MCP 图片复用普通输入的非空及 PNG/JPEG/GIF/WebP 格式校验，不附加普通输入的大小限制。
上游工具调用必须提供 call id，缺失时报 InvalidResponse，不再随机生成无法关联的 id。
MCP 图片及结构化结果进入现有工具内容链路；音频及不支持的二进制资源明确报错。

浏览器只读取 `ash.input.<project>/<session>` 草稿，停止迁移 `ash.draft.*`；旧键不自动删除，
仅存于旧键且未迁移的草稿不会恢复。当前格式草稿和待确认请求身份继续保留。

## 历史：schema 24 的数据边界

当时 SQLite schema 为 24。正常启动仅支持新建库或同版本库；旧版本（包括 schema 21／22／23）和未知版本
原样拒绝，不自动覆盖、删除、导入或迁移。旧 JSON/JSONL 也不读取或自动删除。
保留 model.yaml、extensions.json、AGENTS.md、skills、凭据和真实工作目录。
编辑已消费输入的保留前缀与 `preserved` 终态只改变运行时物化和公开结果，不需要 schema 迁移，
也不迁移、重写或回填旧 Delivery、Execution 时间或 usage 记录；旧记录按原事实读取。

schema 15 退役执行级文件快照和总 diff，删除 `message_file_changes` 及其触发器，重算公开消息预算。
工具自身的准确增删行统计、实际文件修改和工作区手动 Git 功能保留。
停止使用目标目录的全部 Ash 进程后，先用 `python3 scripts/migrate-schema15.py --data-dir /path/to/data-dir`
预览，再加 `--apply` 显式执行。脚本取得目录锁并创建完整 SQLite 备份，再在事务中迁移；
退役 patch 仅保留在迁移前备份中，失败全部回滚。schema 14 的历史迁移目标 SQL 已冻结在
`scripts/fixtures/messages-schema14.sql`，旧版本须按原升级链先到 14 再升级到 15。
2026-11-03 曾按用户指令将本机 `~/.ash/ash.sqlite3` 从 14 迁移至 15，完整备份和逐表一致性核验记录见该次迁移的历史提交；
这是历史操作，不表示已升级到当前 schema 24。本轮没有迁移用户目录或重启服务；离线升级链为
15 → 16 → 17 → 18 → 19 → 20 → 21 → 22 → 23 → 24，各阶段边界见本文顶部。

schema 6 为会话增加 `updated_at`。当前规则：创建或复制时初始化，仅新的 Followup / Steer
入队时与消息同事务更新，不区分输入来源，取现有时间与入队时间的最大值，不因时钟回拨而倒退。
Inject、执行结束和启动恢复不更新会话时间；执行结束时间仍不早于执行开始时间。
服务端时间统一为固定 9 位纳秒精度的 UTC ISO-8601 字符串。读取、流式输出和元数据修改不更新。
Web 侧栏（含项目分组与子 Agent 子树）与看板使用 `sessionOrder`：运行或停止中的会话优先，同层按
`updated_at` 降序、ID 稳定排序；看板内信息面板的 Agent 树使用 `creationOrder`：按 `created_at`
升序、ID 稳定排序，执行活动不改变其位置。活动不提升父会话。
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
旧 schema 10/11 依次完成 10 → 11 → 12 → 13；该历史版本仅支持 schema 13 和协议 v6。
后续需依次升级至 schema 24；重建历史上下文的限制见本文顶部。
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
完整性与外键检查通过；16 条待处理输入保留，后端保持关闭。具体备份路径见该次迁移的历史提交。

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
历史、不改变原分支队列；重新生成在触发输入前分支并重新发送；编辑 Claimed 输入在其之前分支，
编辑 Consumed 输入在执行父节点后精确保留接收前缀并返回草稿。
这些操作不撤销外部工具效果。活动分支切换先校验再取消/收尾，其他客户端接收所选路径的有界 Snapshot。

启动时 Running 消息恢复为 Interrupted，所有调度默认关闭，不恢复临时尾部或重放工具。仍使用
单目录锁、WAL、FULL、事务消费、退出时 await shutdown；独立副本和已投递正文不随来源删除。
模型配置、技能、MCP、文件/Git、终端和更新入口继续使用原职责边界。

## 遗留接口清理

Change 只保留实际发布的事件，删除未使用的 `message_delete`；单条用户输入撤回更新其投递
状态，会话删除使用 `session_deleted`。前端直接导入生成的 `protocol.ts`，不保留旧类型别名、
未使用的预览转换器和 `shell` 工具名展示分支；当前命令工具为 `bash`。
浏览器草稿仅从 `ash.input.<project>/<session>` 恢复当前 `{text,attachments}` JSON 格式；
旧 `ash.draft.*` 键及旧纯文本草稿不再恢复。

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

## Native project terminals replace tmux

Save work and explicitly finish existing Ash terminal sessions **before** stopping the old version.
The new App does not adopt, reconnect to, or kill old tmux shells. If any remain, close them
explicitly using the old version or the verified Ash-private socket; never kill a default tmux server.
New Web terminals do not require tmux at runtime. The offline Bot workspace cleanup still checks for
legacy private tmux sessions and retains candidates when it cannot verify them.

Reload the Web client with the new backend. Browser refresh, tab changes and reconnection preserve
live terminals; stopping or restarting Ash ends them. Old terminal IDs no longer attach after a
restart. No database migration is needed and no commands are rerun.

On Linux, new Web terminals default to `/bin/bash` instead of inheriting `SHELL`. To keep a different
shell, set `ASH_PROJECT_TERMINAL_SHELL` to its absolute executable path in the Ash host environment.
AI command sessions use a separate `ASH_AGENT_TERMINAL_SHELL` setting; neither changes Bot scripts.

## Project terminals managed by tmux (2026-11-10)

The Web terminal now requires `tmux` on the Ash host (verified with tmux 3.8). Existing connection-owned
Shells cannot be adopted into tmux: finish their work before upgrading. New terminals use the canonical
Ash data directory to select a private tmux namespace; retain that directory and OS user on restart.
The terminal WebSocket resource now requires `project_id` and `terminal_id`; reload old browser pages
with the new frontend. This adds terminal RPC methods and a resource contract, without changing the
SQLite schema or existing conversation RPC shapes.

Ash shutdown detaches its clients. Supervisors must preserve the tmux server when restarting Ash;
a service manager that kills the entire process group/cgroup or stops the container also kills tmux.
Terminal processes do not survive host or tmux-server termination. No commands are automatically rerun.
