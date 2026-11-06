# 会话按需加载、执行快照退役与协作答复边界

日期：2026-11-03。状态：实现与隔离验收完成。
已完成执行级快照与总 diff 的运行链路退役、schema 14 → 15 离线迁移，以及最终回复关闭收信边界。
当前代码使用 SQLite schema 15；真实用户数据库已于 2026-11-03 按用户指令完成此次迁移。
轻量消息概览、过程分页、范围投影与折叠组件生命周期已落地，Web 协议统一使用 v8。
下列勾选对应当前源码和隔离验收；不包含真实用户库迁移或运行服务部署。

## 实施记录

- `7d9007e`：执行快照/总 diff 退役、schema 15 离线迁移、最终回复关闭收信。
- `b76196d`：概览、过程分页与按需组件的阶段检查点。
- `b1f10d8`：过程分页与协议 v8 检查点。
- `6f431ce`：保留会话阅读锚点、分页屏幕位置与多面板共享过程正文。
- 范围释放时清理服务端身份跟踪；新可见但已加载的 Part 不重发正文；Confirm 不重读。
  前端共享读者、不可变页缓存、撤销、断线冻结及锚点恢复已补充回归；补齐范围保留明确入口。
- 已修复检查点遗留：崩溃恢复测试误用概览判断持久输出；终态事务返回消息头导致答复概览丢失；
  空过程容器提前完成末尾定位；补旧页未暂停末尾跟随；跨未加载范围误合并工具。
- Resume 权限在成功认领后恢复 Active，后到的 Passive 通知不凭上次 Resume 自动启动执行。
- 隔离浏览器已验证近千隐藏 Part：概览 757 字节、折叠仅 1 个 Part、首次最多 50 个 Part，
  补一页共 2 次过程请求，缓存重开不重读；缓存压力淘汰后，第 3 次请求按原锚点恢复，
  位置误差小于 2px，最终答复 DOM 和选区保留；桌面/窄屏及亮暗主题通过。
- 混合千 Part 存储夹具包含大 Context、思考、工具、摘要、Received、图片、失败和空白末条 Text，
  概览仅 7 行查询结果且无 full-scan；逐页还原身份顺序完整。
- 已通过浏览器 process-pagination、process、thinking、disclosures、read-regressions、unified-input、
  agent-tools、render、stability、branches、真实后端 reconnect 和工作区 Git/编辑/终端回归。
  scroll 的过程恢复与字体高度回归已通过。最新一轮相关矩阵均已通过，包含 tools 的跨页分组、
  新增工具与焦点回归；原超时来自 RPC 夹具未记录快照已投递的 Part，已修正夹具。
- 新增 Runtime 顺序回归：请求排队期间的 append/工具完成进入基线；基线尚未被读者处理时，
  后续 append、Confirm、Remove 和终态仍按序到达，Confirm 不重复发送已加载正文。
- 重连回归验证：撤销的可见临时尾部和过程临时 Part 不复活，已确认缓存对象身份保留。
- 当前已通过 `cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、
  Rust 格式、前端类型/单元测试与构建；离线迁移和修复脚本共 28 项测试通过。
  协作最终答复边界测试曾间歇超时，增加失败诊断后保留原 5 秒限制；移除临时观测后连续 200 次和
  最新全量测试通过。超时根因尚未确认，此处记录为未复现的测试时序风险，不宣称已修复；
  没有放宽超时、跳过测试或留下生产观测代码。各项完成依据列于第 9 节。
  上述隔离验收期间未迁移真实库；随后按用户指令迁移并恢复本地后端，记录见下文。

## 1. 本次确定的目标

1. 会话初始读取轻量概览和直接可见内容；折叠的过程不下载完整步骤，不创建其正文组件。
2. 展开过程时分页读取步骤，保留原顺序；工具参数、结果和 Received 输入正文复用已有详情读取。
3. 完全退役每次执行的 Git 快照、文件副本、净变更统计与会话下方总 diff；删除整条实现链路。
4. 收紧协作消息接收时机：只在正常发生的模型请求前收信，最终回复结束就关闭本轮接收；移除自动 Agent 概览注入，复用 `list_agents` 查询状态。

只采用「轻量消息概览 + 有界过程分页」，不另建思考、Context、摘要各自的正文详情 API。
折叠是前端阅读状态，服务端只解释概览和具体范围的读取需求，不保存 UI 的 open/closed。
不新增通用加载框架、第二份消息正文、后台快照服务或可重新开启的功能开关。

### 删除和保留的边界

| 功能 | 决定 |
| --- | --- |
| 执行开始/结束时建立 Git baseline、私有 index/object directory、计算净 diff | 整体删除 |
| 非 Git 场景复制 write/edit 目标作为兜底快照 | 整体删除，不能替代 Git 快照继续运行 |
| Message.changes、MessageUpdate.changes、终态文件列表和历史 patch | 从当前领域、存储和读写协议整体删除 |
| 会话底部文件变更卡片、CLI 的执行文件统计 | 删除，包括状态、样式、请求、缓存及专属测试 |
| 工作区中用户主动打开的 Git 状态、diff 面板及通用 DiffViewer | 保留；不与执行绑定，不替用户自动拍快照 |
| 单次 Edit 的准确 LineChanges / ToolOutput.changes / ToolPreview.changes | 保留；它描述该次工具修改，不是执行级净 diff，不调用执行快照 |
| 工具真实文件读写、工作目录和路径语义、取消与超时 | 保留 |
| 模型重放、摘要、Received、Copy/Fork/Edit | 保留事实与确认语义，仅移除已退役的文件变更附属数据；历史 Agent 概览按第 8 节处理 |
| 协作消息与完成通知 | 保留邮箱、来源、正文及事务确认；按第 8 节调整接收时机，最终回复结束后不因通知续写 |
| 旧迁移脚本中解析历史 message_file_changes 的代码 | 仅保留在离线历史升级边界；当前运行时无兼容读取 |

“删除干净”包括类型、参数、包装器、任务、目录创建、表/触发器、RPC、DTO、前端、测试和文档。
不以 feature flag、空 changes、总是返回 None、禁用按钮或永不调用的旧模块代替删除。
不得全局删除名为 changes/snapshot/targets 的符号：观察快照、BranchChange、工具预览和工作区 Git 各有独立职责。

## 2. 改造前证据与约束

- `storage/messages.rs::public_messages` 读取消息全部公开 Part.payload；工具参数/结果已拆开，但思考、Context、摘要仍带完整正文。
- `conversation.tsx::Transcript` 为全部 Part 建立组件，再移动到过程容器；仅隐藏容器没有省去初始化成本。
- `step.tsx` 中部分折叠内容 forceMount，折叠仍可能挂载 Markdown、高亮与滚动观察器。
- 真实库只读抽样：单次执行可达 979 个 Part、公开 payload 约 0.98 MiB。消息分页不等于执行内分页。
- 既有工具详情已具备共享缓存、并发/容量限制、确认与失效处理；Received 已按展开读取输入消息。
- 文件变更记录不只依赖 Git：还有 `file_changes/copy.rs` 兜底和 RecordingTool 包装，必须一起移除。
- 当前 `message_parts(message_id, position)` 已有唯一索引。先验证查询计划，再决定是否需要额外索引。

## 3. 读取与展示契约

### 3.1 消息概览

- [x] 历史翻页与会话首屏只包含 Message 身份、来源、投递/执行状态、用量、必要步骤统计、过程是否存在及直接可见 Part。
- [x] 用户输入保持现有语义；已完成消息的最终回复直接可读。失败/取消摘要的可见错误提示也不能因过程未加载而消失。
- [x] 过程中的中间 Text、思考、Context、摘要正文不进入折叠首屏；不列出整次执行的所有 Part ID 来冒充轻量概览。
- [x] 工具计数、状态标签、复制/重新生成能力由明确的概览事实决定，不能再遍历“已经完整加载的 parts”推断。
- [x] 复制仍取原约定的最后一个 Text；空白末条不回退到中间 Text。复制目标不能因部分步骤尚未加载而改变。
- [x] 概览与分页中的同一 Part 只有一个身份和权威内容；直接可见 Part 不能在过程里重复出现。
- [x] 使用 Rust enum / TypeScript discriminated union 表达未加载、已加载范围及失败；不让空 parts/text 同时表示“尚未读取”和“确实为空”。

### 3.2 过程分页

- [x] 用具体的执行过程读取请求扩展现有 App/观察读取入口；不借 session/message 全量读取实现分页。
- [x] 按持久 Part 顺序使用 keyset 游标；游标绑定会话、Message 和确认边界，不能跨执行套用。
- [x] 默认每页至多 50 个公开 Part，页目标 256 KiB；单 Part 超过目标时单独成页，并受现有 8 MiB 单项硬限制。常量集中定义，不新增用户配置。
- [x] 单项超过硬限制返回明确错误，不静默截断，不返回永远无法前进的空页。
- [x] 同时返回已加载范围及 before/after（或等价的明确游标），支持先读最近页、向前翻旧步骤；页内始终按原始顺序展示。
- [x] 首次展开默认定位过程末尾；已有阅读位置恢复到原锚点。接近过程顶部补读前页，也提供可操作的重试/加载入口。
- [x] 每页携带正常展示所需的公开 Part 内容；不为每个思考/Context/摘要再产生一个请求。
- [x] 相邻页和概览的重叠按 PartId 合并；不能按索引替换已确认节点或误删当前页未包含的事实。
- [x] 工具读取分组处理跨页边界：不因边界缺席吞掉步骤、重复显示或为了分组扫描全部历史。

### 3.3 流式执行与范围衔接

- [x] 当前正在展示的流式尾部继续使用现有增量操作，不每次 append 重读或重建。
- [x] 没有过程读取者时，只向概览投递轻量状态和必要可见尾部；不为折叠步骤持续传输整段正文。
- [x] 扩展已有观察范围的需求表达，区分消息概览和具体 Part 范围；不同面板分别保留需求，共享实际读取。
- [x] 展开由同一 Runtime 顺序建立分页基线与增量边界，接续基线之后的操作；明确与现有观察序号/注册代次的关系。
- [x] 覆盖“请求已发出但基线未到时”产生 append、工具结束、Confirm、Remove 和执行终态的情况，不遗漏、不重复、不复活撤销 Part。
- [x] Confirm 只改变已加载事实的耐久性和概览统计，不触发完整过程或工具详情重新下载。
- [x] 临时 Part 替换/撤销、停止、重试、切分支、切会话、删除和断线使旧范围按身份失效；迟到响应不得安装到新目标。
- [x] 重连按保留锚点恢复必要范围；未加载的折叠过程不因重连全部补齐。
- [x] 协作输入和完成通知继续走统一 Received 链路；展示分页不改变消费顺序或确认事务，协作投递语义按第 8 节调整。

### 3.4 组件与缓存

- [x] Transcript 仅为直接可见内容和已加载且需要显示的过程范围创建组件；未展开历史过程不创建隐藏的 Markdown 子树。
- [x] 复用现有 Kobalte、ScrollArea、阅读状态和 DOM 放置机制，移除本功能中仅用于隐藏重正文的无条件 forceMount。
- [x] 收起释放过程读取需求和重组件；展开选择、滚动锚点与跟随状态独立保留。
- [x] 复用现有事实缓存与范围租约，已确认过程页可缓存；容量按字节计量，优先淘汰无人使用的范围。
- [x] 活跃读者持有的范围不被悄悄淘汰；多个面板中一个收起不撤销其他面板的需求。
- [x] 不保留第二套“完整消息 parts”影子缓存，不为每个折叠块增加独立全局资源管理器。
- [x] 稳定的直接可见正文、操作控件不因过程开关重建；保留焦点、选区与屏幕锚点。
- [x] 工具详情与 Received 沿用原有按需入口；折叠外层过程后释放嵌套读取者。

## 4. 完整删除执行快照与 changes

### 4.1 Core / Agent / Tools

- [x] 删除 `ash-core/src/message.rs` 的执行级 FileChanges、FileChange、FileChangeStatus、FileChangeStats、Message.changes、校验和导出。
- [x] 删除这些类型对应的序列化快照与专属测试；消息合法性测试保留其余有效断言。
- [x] 核对 `Tool::targets` 及 write/edit 的实现和测试：若唯一职责是快照前复制，连 trait hook 一起删除，不保留空实现。
- [x] 核对 `Agent::map_tools`：目前生产调用方为 Recording；若移除后没有独立职责，删除该方法与相关无效包装能力。
- [x] 保留 LineChanges 和工具自身的 Edit 统计；不得以相同字段名为由删掉真实文件写入、预览或取消控制。

### 4.2 App / Runtime

- [x] 整体删除 `crates/ash-app/src/file_changes/`：mod.rs、git.rs、copy.rs、path.rs。
- [x] 删除 `file_change_tests.rs` 与 lib.rs 模块注册，迁移仍有意义的通用取消/终态断言到所属测试。
- [x] 删除 Recording、RecordingTool、StoredFileChange、begin_recording、collect_changes、wrap_write_and_edit。
- [x] 删除执行开始/完成的 Git 探测、baseline、文件复制、diff 计算、临时目录及该功能专属的 shutdown token、超时、日志和任务。
- [x] 删除 CompletedExecution 中 changes 包装；若无其他职责，直接使用 engine::ExecutionOutcome，不保留单字段中间层。
- [x] Store 终态提交签名去掉 changes；所有正常、取消、错误、恢复和手动压缩调用点一起收敛。
- [x] 删除 App/Command 的 FileChangePatch 读取链路和 MessageView/MessageUpdate 的执行级 changes。
- [x] 保留执行终态与子 Agent 完成通知的同事务保证；移除记录收集后不延后终态，不漏通知。

### 4.3 存储与旧数据

- [x] 当前建库 SQL 删除 message_file_changes 表及专属触发器；删除写入、还原、概要统计、patch 读取及 Copy 查询。
- [x] 删除 public_bytes 对执行文件列表/patch 概要的计量；概览、过程页、详情各按实际响应预算计算，不能继续拿完整消息字节数拒绝轻量页。
- [x] 核对 persistence.rs、copy.rs、恢复、导出和测试 fixture，不保留无用 changes 参数、空表或查询。
- [x] 本批 schema 14 → 15 的离线迁移删除已退役表及触发器，重算需要变化的派生计量；普通消息、Part、来源、图片、工具详情、摘要覆盖点和队列原样保留。
- [x] 明确旧执行净 diff/patch 从当前库退役，保存在迁移前完整备份；不为展示旧卡片保留运行时类型或兼容 API。
- [x] 旧 10→11→12→13→14 迁移脚本仍可处理历史表；当前版本旧库需继续迁移至 15，不让旧脚本依赖新版建库 SQL而悄悄损坏历史升级链。
- [x] 特别检查 migrate-schema14.py 当前读取 messages.sql 的耦合；固定历史目标 schema 或采取同等简洁的版本隔离，补连续迁移测试。
- [x] 不自动删除真实 data-dir 的备份、既有 file-changes 目录或用户文件；程序不再创建该目录，磁盘遗留清理单独列明。
- [x] 先以隔离库验证迁移与回滚；本 TODO 不代表现在执行真实 schema 15 迁移或重新部署。

### 4.4 RPC / CLI / Web

- [x] 删除 `session/fileChange` 的参数类型、路由、响应、DTO 及生成 TypeScript。
- [x] 删除 CLI Printer 的 summaries、文件统计、专属换行状态和相关测试；保留按确认 Part 打印正文、最终补读及身份去重。
- [x] 删除 `web/src/components/file-changes.tsx`、conversation 引用、pane-state 的 FileChangeReading 及仅服务此功能的 store imports。
- [x] 删除 `.file-change*` / `.file-changes*` 专属样式、aria 标识、无用翻译和引用；不删除通用 DiffViewer 与工作区 Git 样式。
- [x] 删除 web/file-changes.test.js、npm 的 test:file-changes、相关文档入口。
- [x] 清理 JS/TS fixture 中的执行级 changes 和专属断言；helper 明确拒绝旧执行字段，不静默转换。工具结果的 LineChanges 仍合法。
- [x] 核对依赖的实际引用，只移除已无消费者的依赖；例如 diff、tempfile、Git 调用设施仍可能被其他功能使用。

## 5. 实施顺序与交付边界

### P0：固定契约与复现夹具

- [x] 建立近千 Part 的执行夹具，包含大思考/Context、连续工具、摘要、Received、图片、失败与空白末条 Text。
- [x] 记录折叠首屏的查询、响应字节、创建组件/DOM 数和展开请求数；不只记录总耗时。
- [x] 固定概览字段、过程游标、页边界、未加载状态及基线/增量衔接；明确最大单项行为。
- [x] 检查所有 message.parts 消费者，区分“当前已加载范围”和“完整执行”，避免旧完整性假设继续存在。
- [x] 固定第 8 节的接收边界：覆盖工具期间、最终回复流式生成期间、关闭接收期间及空闲时收到通知或主动任务的场景。

### P1：退役执行快照与收紧协作接收

- [x] 完成第 4 节所有删除；先让每条消息的正常执行与终态路径恢复直接、简洁。
- [x] 完成 schema 15 迁移脚本和隔离测试；现有真实库先保持不动。
- [x] 完成第 8 节的 Engine/Runtime 接收调整：最终回复结束后只关闭接收，不领取待处理输入来续写；保留主动任务在下一轮启动的能力。
- [x] 删除自动 Agent 概览查询、Context 注入和协作扩展逐轮强制刷新的专属逻辑；复用现有 `list_agents`、工具注册及前端状态推送，保留其他插件的 Context 更新机制。
- [x] 更新当前架构文档，旧 todo/历史版本说明标注退役，不伪造过去已经不存在此功能。

### P2：服务端概览与过程范围

- [x] 完成数据库限定列/限定范围的查询、App 类型和 Runtime 范围需求。
- [x] 查询先选边界与预算，再加载公开 payload；不能先 load_parts/public_messages 全量读取后切片。
- [x] 验证已有索引和 EXPLAIN QUERY PLAN；不要为纯显示状态增加持久表或完整概要副本。
- [x] 完成基线/增量衔接、范围释放与只向需求范围发布正文。

### P3：前端按需过程

- [x] 前端首屏、展开、分页、流式尾部、缓存与回收按第 3 节统一实现。
- [x] 修正 partitionParts、toolCount、phaseLabel、messageText、复制/重新生成等对完整 parts 的假设。
- [x] 保留消息分页与执行内分页各自职责；不把过程加载更多误接到会话历史翻页。
- [x] 保持稳定 PartId、DOM 与读者生命周期；更新受影响的 fixture，不增加旧协议兼容层。

### P4：统一切换与验证

- [x] 本批 Web 协议 v7 → v8：同时完成概览/过程范围和 changes 退役，只维护最终一套协议。
- [x] 运行 export_protocol 生成 TS；旧协议拒绝连接，检查前后端与测试 fixture 一致。
- [x] 更新 DESIGN.md、PROTOCOL.md、COLLABORATION.md 中涉及终态与协作接收的描述、MIGRATING.md、web/README.md 及协作工具提示词。
- [x] 提交前按第 6、8 节验收，并记录实际完成项及未验证项；不能仅靠类型检查宣布全部完成。

## 6. 必须通过的验收

| 场景 | 结果 |
| --- | --- |
| 近千 Part 执行保持折叠 | 首屏无过程正文和完整 ID 列表，过程正文组件不创建；负担不随隐藏正文线性增长 |
| 初次展开 | 只读最近一页，条数/字节有界，默认末尾，页内顺序正确 |
| 连续补页 | 无重复/缺失/空页死循环，向前插入保留可见锚点与屏幕位置 |
| 单条大 Part | 独占一页或明确硬限制错误，不伪造空内容或静默截断 |
| 收起后再展开 | 有缓存时不重复下载；缓存淘汰后按锚点恢复，状态与真实内容一致 |
| 两个面板看同一过程 | 读取共享，一个关闭不撤销另一个；最终关闭释放需求 |
| 展开与流式更新并发 | 基线前后 append/Confirm/Remove/终态均不丢、不重、不复活 |
| 折叠时持续执行 | 不为不可见过程传输正文；概览状态、统计及直接可见尾部正确 |
| 工具分组跨分页边界 | 不重复、不吞步骤、不为补分组读取整次执行 |
| 工具/Received 嵌套详情 | 仍按需读取，外层收起释放读者，复制准确 |
| 用户上翻、选区、键盘焦点 | 分页、展开、统计更新不抢焦点、不跳回底部、不重建无关正文 |
| 切换/重连/删除/Stop | 旧代次响应隔离；不因重连补齐折叠过程，不唤醒待处理输入 |
| 发送消息或执行工具 | 不创建执行快照目录，不运行记录 baseline/diff 的 Git 命令，无 RecordingTool |
| 执行正常/取消/失败/恢复 | 正文、用量、终态和完成通知正确；无 changes、文件卡片或 CLI 总统计 |
| 最终回复生成期间及结束后收到报告 | 当前回复正常结束，未消费报告留待下一轮；不因邮箱非空再次请求模型 |
| 关闭接收时已有主动任务 | 任务不进入已结束的旧执行，不丢失唤醒意图；旧执行结束后可启动新一轮 |
| Agent 状态与插件更新 | 状态面板和现有 list_agents 正常；不再自动注入 Agent 概览，Skills/MCP 等更新保持正常 |
| 工作区 Git 与单次 Edit | 用户主动 Git 查看仍可用，Edit 自身统计、写入、取消与超时不受影响 |
| 14→15 及旧版本连续升级 | 消息/Part/来源/图片/工具输入结果/摘要游标/队列一致，退役数据有完整备份，失败整事务回滚 |
| 当前 API/生成类型 | 无执行 changes、session/fileChange、FileChanges 等退役入口；旧 fixture 明确失败 |

检查命令：

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
npm --prefix web run typecheck
npm --prefix web test
npm --prefix web run build
python3 -m unittest discover -s scripts -p 'test_*.py'
git diff --check
```

浏览器使用隔离 host/Vite/Chromium，至少运行新增概览/过程分页回归，以及 process、thinking、
disclosures、render、scroll、read-regressions、unified-input、agent-tools、reconnect、branches、
stability 和工作区 Git/工具预览相关场景。覆盖桌面/窄屏、亮暗主题、焦点、选区与真实滚动行为。

最后按符号审查生产代码和 fixture：Recording/StoredFileChange/FileChanges/session/fileChange/
message_file_changes/FileChangeCard/FileChangeReading 不得残留在当前运行链路。
历史离线迁移、明确标注的历史文档可保留；不可把搜索零命中当作误删独立功能的理由。

## 7. 完成定义

折叠确实不加载完整过程，展开确实只读取有界范围，流式和重放事实一致，缓存与 DOM 生命周期清楚；
执行级快照和 changes 从运行链路整体消失，没有隐藏开关、兜底快照、空参数链或旧字段适配。
协作消息仅在正常发生的下一次模型请求前消费；最终回复结束即关闭本轮接收，通知留在邮箱，主动任务仍可唤醒下一轮。
模型执行与展示读取各守职责，所有实现有一个权威来源；不以扩大抽象层数换取局部代码变短。

## 8. Agent 消息与答复边界

背景：最新会话中，子 Agent 完成消息在父 Agent 已输出答复后被消费，导致同一 Assistant 消息继续生成。消费前后还连续记录了主 Agent 队列数为 1 和 0 的两次概览更新，前者在发送时已过时。

### 投递策略

- [x] 子 Agent 完成、失败以及通过 `send_message` 主动发送的普通消息进入收件 Agent 邮箱；消息保留来源、状态和实际正文，沿用统一 Received 及持久化确认链路。普通消息仍为 Passive，显式任务仍为 Active，不新增投递模式。
- [x] 仅在正常发生的下一次模型请求前消费待处理消息，与已完成的工具结果共同进入模型上下文；不打断正在生成的流，不因邮箱非空额外发起模型请求。
- [x] 模型正常结束且没有工具调用时，关闭本轮接收；所有尚未消费的消息留待下一轮，包括最终回复生成期间已经到达的消息。普通消息和完成通知不自动启动新一轮，也不续写刚完成的 Assistant 消息。
- [x] 用户或调度方明确提交的主动任务保留唤醒语义；关闭旧执行接收时不领取这些任务，也不丢失其唤醒意图，旧执行结束后可启动新一轮。
- [x] `wait_agent` 可由邮箱活动唤醒；实际消息由邮箱统一投递，避免工具结果和通知重复携带正文。
- [x] 完成、失败与取消等终态及通知保持可靠的事务和恢复语义；并发消费、重试和重启不丢失、不重复投递。

### 答复边界与状态

- [x] 使用现有正常响应结束信号和无工具调用条件判定本轮完成，不以任意 Text 判定最终答复；本次不新增 provider 消息阶段字段或持久化阶段模型。失败、截断、取消和 Yield 保持各自终态语义。
- [x] 移除 Engine 在无工具调用的正常响应结束后通过 `receive(Finish)` 领取输入并继续循环的行为；结束路径只关闭本轮接收，不消费邮箱。
- [x] 复用 Runtime 现有 `Receiving::Open / Closing`，由 Runtime 顺序处理接收关闭与邮箱入队；下一次模型请求前已领取的输入按原事务确认，未领取的输入一律留在邮箱。不得仅按消息到达时间保证其在本轮消费，不另建接收状态机。
- [x] 关闭接收与调度保持职责清楚：阻止输入进入旧执行，同时保留排队的 Active 任务及其下一轮唤醒能力；不得无条件禁用调度而吞掉主动任务的唤醒意图。
- [x] 移除自动注入模型的 Agent 概览及其 Context 更新，复用已有 `list_agents` 工具按需查询当前状态；删除专属自动查询、贡献转换和协作扩展逐轮强制刷新的逻辑，保留协作工具注册，不另建状态查询工具。
- [x] 仅调整 Collaboration 的动态概览贡献，Skills、MCP 等其他插件的准备、刷新及 Context 更新机制保持正常。
- [x] Agent 状态仍实时推送给前端面板；父 Agent 空闲时，子 Agent 完成状态及结果对用户可见，不依赖模型消费通知。
- [x] 更新协作契约、协议和相关提示词；明确历史概览记录的读取、重放与迁移处理，不静默破坏既有会话。

### 验收

- [x] 子 Agent 在工具执行期间完成：下一次模型请求收到一次结果，顺序正确，不出现概览更新。
- [x] 子 Agent 在最终回复流式生成期间完成：当前回复正常结束，报告保持待处理；不会因其在响应结束前到达就再次请求模型。
- [x] 子 Agent 在关闭接收前后并发完成：尚未领取的报告均留待下一轮；已确认 Received 不重复，最终答复后不追加 AI 文本。
- [x] 关闭接收前、关闭过程中及关闭后提交 Active 任务：均不进入已经结束的旧执行，旧执行结束后仍可启动新一轮；通知与主动任务并存时不丢失、不重复消费。
- [x] 父 Agent 空闲时完成：前端可见结果，模型不会被普通通知唤醒；下一轮恰好消费一次。
- [x] `wait_agent`、主动任务唤醒、失败和恢复路径分别验证；消息不重复，状态面板与 `list_agents` 返回当前状态。
- [x] Collaboration 不再自动写入概览，协作工具仍可用；Skills/MCP 等插件更新、历史概览读取与模型重放按明确契约回归。

### 历史 Agent Context 退役（schema 16 源码与离线工具已完成）

- [x] 核对 `ContextUpdate::Agents` 无实时生产者，但仍参与历史重放及压缩 baseline；以显式 schema 切换退役，不直接删除旧数据。
- [x] 新增 `migrate-schema16.py`，将历史 Context 保留为原 PartId 的非实时 Text，将 baseline 中的 Agents 保存为紧邻前置 Text；验证摘要覆盖点、重放、复制、预算、备份与事务回滚。未操作真实用户数据库。
- [x] 统一删除 `ContextUpdate::Agents` / `ContextKind::Agents`、投影与预算分支、Copy 身份映射、Web DTO/生成协议及展示分支，运行时拒绝旧类别；保留 `list_agents`、`wait_agent` 和 Web 会话概览。旧类别仅在离线迁移及拒绝测试中识别。

## 9. 历史验收依据与边界（schema 15 / 协议 v8）

| 覆盖范围 | 当前源码与验证依据 |
| --- | --- |
| 3.1、P0：轻量首屏、完整输入、最终答复、错误摘要、复制和能力 | `read_model.rs` 与 `storage/messages/overview.rs` 明确概览事实和 outside；存储测试 `overview_projects_bounded_content_without_loading_images_or_provider_data`、`mixed_large_process_preserves_overview_capabilities_and_every_public_fact` 验证活动/持久概览一致、空白末条不回退、失败摘要可见、混合千 Part 的 7 行结果及零 full-scan。`message-parts.test.ts` 验证未加载中间 Text 不升级为最终答复。 |
| 3.2：有界查询、游标、顺序与大项 | `storage/messages/process.rs` 先选位置和预算再取公开 payload；`process_pages_bound_payload_reads_and_keep_every_part_in_execution_order` 遍历全量身份验证无缺失重复，首读最多 50 项且不加载私有正文；相邻大项和硬限制、跨消息/撤销游标由同模块对应测试覆盖。`history_queue_and_parts_queries_use_indexes` 核对索引。 |
| 3.2、3.4：默认末尾、补页、缓存淘汰后恢复、稳定正文 | `process-pagination.test.js` 实际驱动 1000 个隐藏步骤：折叠 1 个 Part、0 个思考组件、0 次过程请求、概览 757 字节；展开与补页共 2 次请求。缓存重开无请求；加入 98 个无人使用范围制造实际缓存压力，确认旧正文被淘汰后按保存的 Part 锚点重读，屏幕位置误差小于 2px，答复节点和选区仍在。1440/375、亮暗主题均通过。 |
| 3.3：基线、增量、确认、撤销及终态 | Runtime 的 `process_baseline_and_later_operations_share_the_runtime_order` 在同一串行边界验证排队时更新进入基线，未处理基线时的后续 append/Confirm/Remove/终态仍按序交付。`observation.rs` 的三项范围测试验证折叠不传隐藏正文、共享范围不重发、确认不重读、撤销身份不复活。 |
| 3.3、3.4：共享读者、唯一事实、失效和回收 | `state.test.ts` 验证重叠页使用同一已确认对象、两面板的最后读者释放、基线在途时另一读者保留正文、字节/范围淘汰、确认与撤销、重连清除临时尾部；`subscriptions.test.ts` 覆盖共享读取、代次隔离、删除和断线恢复。`Projection` 只有一份 Part 正文，范围仅存身份；`Transcript` 的 mapArray 仅为 outside 和展开过程创建组件，卸载触发工具/Received 的 onCleanup 释放。 |
| 3.2–3.4、P3：分组、交互与既有功能 | `tool-display.test.ts` 验证未加载间隙不跨组、相邻页合组；tools 浏览器覆盖 80 条分组读取及追加第 81 条、按可见性取详情和焦点。process、thinking、disclosures、render、scroll、stability、branches、read-regressions、unified-input、agent-tools 通过；真实后端 reconnect 与全新临时项目 workspace 覆盖会话切换、选区、字体高度、详情回收、Git/Edit/PTY。已复核生产 `message.parts` 消费者：均处理当前已加载事实，完整用户输入仍由输入契约保证。 |
| 4、P1：执行快照退役及迁移 | 当前 Core/App/Agent/Tools/CLI/Web 无 Recording、FileChanges、执行 changes 或 fileChange RPC 实现；删去的 RPC 仅保留拒绝测试。`test-helpers.test.js` 明确拒绝旧执行字段并保留工具行统计。schema 15 迁移的整链事实比较、备份 patch、预览不写、回滚及不可变触发器测试通过；schema 14 SQL 独立冻结。工作区 Git 和单次 Edit 浏览器/Rust 回归保留。 |
| 8：投递、最终回复边界和主动任务 | Engine 仅在正常模型请求前 receive，无工具正常结束只 close；Runtime Open/Closing 顺序收口。`a_child_report_arriving_after_parent_completion_waits_for_the_next_active_input`、`reports_arriving_during_a_final_response_wait_while_active_tasks_start_a_new_execution`、`closing_receiving_preserves_reports_and_active_tasks_on_both_sides_of_the_boundary`、`resume_authorizes_one_passive_execution_and_preserves_future_active_tasks` 覆盖工具/流式/关闭前后/空闲场景：报告恰好消费一次、不续写旧执行、主动任务启动新执行。 |
| 8：等待、事务、恢复和插件 | `one_local_input_releases_all_waits_and_late_waits_without_consuming_it`、等待超时/取消测试验证唤醒不夹带正文；`tests/requests.rs` 验证多个输入一份通知、拒绝收据、终态与通知同事务、通知目标分支。崩溃恢复和终态回归通过。Collaboration 仅在 Start 注册工具；`historical_agent_context_is_replayed_without_rebuilding_it_from_live_state` 证明历史可重放且新执行不追加概览，现有 Skills/MCP 准备、revision、启停和能力刷新测试通过。 |
| P4：统一协议与文档 | 已执行 `export_protocol`，生成文件无额外差异；真实 WebSocket 测试拒绝 v7、接受 v8，旧 RPC 拒绝测试通过。DESIGN/PROTOCOL/COLLABORATION/MIGRATING/web README 和工具提示词与当前语义一致。Rust workspace 测试、Clippy、fmt，前端类型检查、186 项单元测试及 2 项夹具测试、格式和构建，Python 28 项测试全部通过。 |

上述 Rust 全量测试默认保留 1 项显式忽略的历史性能夹具；本次查询预算和索引验收使用正常执行的专项测试，
不依赖该忽略项。协作边界的历史间歇超时按实施记录保留，200 次复查未复现。
浏览器矩阵使用 Chromium 模拟视口，不代表真实手机硬件验证。实现验收未包含真实迁移或部署；
后续用户明确要求迁移，已完成下述本地操作，未删除遗留目录或推送远端。

### 用户授权后的本地迁移（2026-11-03）

`~/.ash/ash.sqlite3` 已从 schema 14 升级至 15，迁移前优雅停止旧后端。完整备份为
`~/.ash/ash.sqlite3.before-schema15-ee30e131a9db45259937458426be5881.bak`（权限 0600）。
376 个会话、486 个分支、3539 条消息、68247 个 Part、124 张图片全部保留；
所有 8 张保留表的逐行摘要迁移前后一致，仅 public_bytes 按新契约重算。完整性、外键和预算检查通过，
备份保留 schema 14 及 1924 条旧执行 diff。新版后端恢复在 127.0.0.1:8081，协议 v8 握手、
11 个项目列表及最近根会话读取成功；既有前端 5178 返回 HTTP 200。

## 10. 审查修复验收（schema 16 / 协议 v9，未部署）

- [x] MCP 工具正文与所有文本附件共用 64 KiB 全局头尾预算，保留图片/文本顺序、UTF-8 边界及唯一截断提示；真实 MCP structuredContent 和图后 9 MiB 文本的确认/下一模型请求回归通过。
- [x] 扩展配置保存按序列化大小计入 Runtime 命令共享预算；单条超额、并发合计超额、拒绝不写盘及完成后预算释放均有回归。
- [x] Preparing 首次发布已有名称与有界预览，前端等待提示与 inputReadable 命名正确，仍按协议返回 NotReady；桌面/窄屏、亮/暗浏览器验证保留节点、焦点及选区。
- [x] 过程范围合并同末端的新鲜终止/续页事实；恢复范围、窄终止页、空终止页和反向续页单测及完整过程分页浏览器矩阵通过，不再保留假 gap。
- [x] schema 16 加入 messages_session 索引；Debug 原 SQL 查询计划无临时排序，随历史增长的分页 VM 工作量保持有界，真实后端 Debug 全浏览器场景通过。
- [x] 借用式 model_tool 查找收口；三个 provider 使用同一 canonical JSON Schema fixture，验证真实请求规范化且共享定义不变。未扩大参数持久化模型或引入 registry/actor。
- [x] 历史 Agents Context 离线退役工具与保真回归完成；归档 wire 统一为 session/setArchived，不保留 setMark 别名；旧 v8 客户端与 schema 15 正常启动明确拒绝。

验证：Rust workspace 595 passed、1 项原有 ignored；严格 Clippy、fmt、diff 检查通过。
Web 205 项 Vitest、2 项 helper、类型/格式/生产构建通过；Python 迁移整链 29 项通过。
全量测试后将并发预算夹具改为小数据，定向回归再次通过；没有改变生产预算。
真实会话浏览器脚本已通过归档/取消归档，后续旧重连订阅断言未通过；看板动作脚本在归档菜单点击前节点移除超时，未计为全通过。
上述两条完整脚本仍需独立排查，不以 Mock 或单元检查替代；本轮所有写入使用临时 fixture，未迁移真实用户目录或重启原服务。
