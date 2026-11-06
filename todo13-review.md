# 当前工作区审查（2026-11-02）

> 历史说明：Edit 对消费输入的整轮锚点判断已由 DESIGN.md 的保留前缀契约取代；以下正文保留当时审查记录。

后续状态：下列 7 项已修复。原审查发现和当时的验证记录保留，修复及新验收见文末；不再将“需要处理的问题”理解为当前未解决清单。

范围：当前工作区相对 HEAD 的输入接收、协作、读取模型、存储、模型适配、CLI 和 Web 改动，包括未跟踪的新模块。工作区同时包含 todo12、todo13 和侧栏改动，不能把全部差异都当作同一个功能。按 AGENTS.md、refactoring、rust-best-practices 和 frontend-review 检查。

结论：架构方向合理，但不能声称严格满足全部规范、实现已经最简或相关遗留已经清理干净。本轮形成审查结论，没有修改业务实现。两项针对性临时测试运行后已恢复原文件；下面区分实测、静态可证明和建议，不把潜在路径写成线上已发生的数据丢失。

## 需要处理的问题

### 1. P2：重放没有真正使用摘要的 Part 覆盖位置

位置：`crates/ash-app/src/context.rs:128`，对照 `crates/ash-core/src/conversation.rs:225` 和 `crates/ash-app/src/storage/messages.rs:1411`。

重放只判断 `covered_part.is_some()`，随后清空整个 output。数据库确认只要求 covered_part 属于该执行，并没有要求它恰好紧邻 Summary；ModelContext::compact_execution 则明确保留覆盖前缀之后的尾部。因此三个层次认可的契约不一致。

临时数据库测试：先确认 Text A，记录覆盖 A 的计划；再确认 Text B；最后确认指向 A 的 Summary。所有存储确认成功。实时 ModelContext 压缩后保留 B，context::load 重放后 B 消失。失败输出记录于 `/tmp/ash-review-summary-proof.log`。

这证明合法持久事实的两种投影不等价；尚未证明当前默认自动压缩路径会自然生成这个排列。现有 `long_execution_compaction_replays_receipts_and_preserves_the_uncovered_tail` 只验证 Summary 之后追加的尾部，未覆盖“覆盖点与 Summary 之间”的尾部。

建议：按 Part 身份记录对应模型投影边界，摘要只替换该边界之前的前缀，保留之后的内容。实时与重放共用这个纯转换规则。如果产品实际只允许覆盖紧邻前缀，应先收紧计划类型、提交验证与文档，再简化重放；不能用一个 Option 存在性判断代替游标。

### 2. P2：Received 会遮住活动会话最近的可展示步骤

位置：`crates/ash-app/src/runtime.rs:496`；对照 `crates/ash-app/src/preview.rs:69`、`crates/ash-app/src/storage/messages.rs:235`。

ActiveExecution::current_step 跳过 Context 和 ContextBaseline，遇到 Received 就停止查找；StepPreview::from_part 又明确把 Received 转成 None。数据库 head_preview 则跳过这三种 Part。

临时测试将已确认部分设为 `[Text("latest answer"), Received]`，期望继续显示 Text，实际得到 None。失败输出记录于 `/tmp/ash-review-step-proof.log`。接收输入之后、新正文出现之前，概览可能短暂显示“暂无输出”；相同事实在活动读取与数据库读取中结果不同。

建议：直接查找第一个能投影为 StepPreview 的 Part，或共用一个明确的可展示性判断，避免先选中不可展示 Part 再转成 None。仅在 current_step 中新增第三个排除项能修当前问题，但同类枚举以后仍容易漂移。

### 3. P2：子执行完成通知先整条还原，再执行有界裁剪

位置：`crates/ash-app/src/storage/requests.rs:31`，完整还原入口为 `storage/messages.rs::message/load_parts`。

finish_in 在终态事务内读取该执行的所有 Part、完整工具参数、结果、Provider 和图片 BLOB，然后才取最后一个 Text、裁剪正文并按附件预算停止。通知最终有界，生成通知的读取和内存成本却随整次长执行增长。整条还原还会读取与报告完全无关的工具参数和输出文本。

代码可证明该读取范围；本轮没有做峰值内存与事务时延基准。长执行会放大 SQLite 单线程上的终态事务成本，Runtime 同时在等待该事务，影响其他请求的处理时机。

建议：在同一个终态事务内，以专用查询读取最后一个 Text 和所需附件，先查附件长度，再按剩余预算读取 BLOB。保留终态与通知原子提交，去掉生成报告所不需要的完整执行还原。无需增加第二份持久正文或通用报告框架。

### 4. P2：CLI 在每条临时增量上重新读取完整持久消息

位置：`crates/ash-cli/src/modes.rs:88`。

每个 MessageUpdate 都调用 app.message，再交给 write_message 去重。现在的更新包括 append、思考耗时和工具阶段变化，这些更新经常没有新确认内容。app.message 返回完整内部事实，因此已有的工具参数、结果和图片会被重复读取，而 CLI 只打印确认后的内容。

这是代码可证明的冗余 IO，未在本轮测量真实终端吞吐。随着一次执行积累更多工具内容，每次后续流式更新的读取负担都会增长。

建议：只有确认操作或所需终态变化才触发持久内容读取；最好按新确认的 Part 身份读取打印内容。保持退出前补读和已打印身份去重，避免优化后漏掉完成事件。

### 5. P3：浏览器工具结果夹具还携带已删除的 messages 字段

位置示例：`web/tools.test.js:19`、`web/scroll.test.js:38`、`web/render.test.js:115`、`web/process.test.js:28`。

当前 ToolResult 已移除 messages，但多个 JS 夹具仍返回 `messages: []`；toolPart/mockRpc 保存并返回这些对象，没有拒绝旧结果字段。TypeScript 检查也不覆盖这些普通 JS 对象。它们不是运行时兼容分支，但属于尚未清理的旧契约残留，削弱“测试使用当前协议”的证据。

建议：只删除工具结果内的旧 messages 字段，不能批量删除 Snapshot.messages。让工具详情 fixture 构造器明确拒绝旧字段，或者用当前协议类型检查这些 fixture；不要在 helper 中静默删字段，以免再形成兼容转换层。

### 6. P3：活动 Part 的容器清理完全重复

位置：`crates/ash-app/src/active_parts.rs:299`、`:309`。

clear 和 discard_confirmed 都清空 parts、offsets、ended、sizes，并归零 bytes。两者应保留各自的领域名称，但内部容器重置可以共用；clear 先生成 Remove 操作再调用重置。不要把 pending/pending_bytes 一起清掉，待发布操作有独立生命周期。

### 7. P3：调度入口仍携带当前所有权下无效的全局预留集合

位置：`crates/ash-app/src/runtime.rs:1535`、`:1544`，`storage/messages.rs::claim_authorized`。

dispatch 已跳过所有 active 会话；Reservation 又只属于 ActiveExecution。随后却收集所有活动执行的输入 ID，传给一个非活动会话的分支领取查询。在当前“Message 身份全局唯一、输入不可跨分支移动、每会话最多一个执行”的约束下，这个集合无法命中被领取会话的队首。

建议：由当前所有权不变量承担这个保证，移除生产领取路径中无效的全局扫描与参数。保留 withdraw/cancel 和 Received 提交入口的实际预留保护；不能把“这一领取参数冗余”扩大成“预留机制无用”。

## 逐层判断

| 层次 | 判断与依据 | 建议 |
| --- | --- | --- |
| core 输入与来源 | InputMode、InputOrigin、Received 分离调度资格、可信来源和接收事实，职责清楚；来源不从正文推断 | 保留。RequestCancelled 是迁移后的历史事实，不是旧运行协议 |
| core 工具预览 | 预览由工具拥有，完整参数不靠中心工具名分支生成展示；bounded 限制描述与资源长度 | 保留，不引入新的通用包装器 |
| core 工具循环控制 | 仓库内生产工具已没有构造 LoopControl::Yield 的调用方，字段与 Engine 分支仍在；文档仍承诺显式 Yield | 这是需要明确取舍的公开扩展能力，不能仅凭内部无调用就认定兼容代码。若不再支持，应连字段、分支、文档一起退役；旧 MessageResult::Yielded 历史另处理 |
| Engine 事件解释 | 正常流与压缩共用事件收集转换，避免两套 ModelEvent 解释；通道有字节背压 | 方向合理。字节计量仍会遍历完整 Part，尤其图片 JSON 展开成本值得单独测量，不能当成本轮已证实的性能事故 |
| Engine 接收/提交 | 输入批次把 receipt 与有序内容绑定；候选状态验证先于确认；保留原预留批次后压缩 | 保留明确的事务边界；修正问题 1 的两套压缩投影契约 |
| Runtime 调度/等待 | 等待归运行期执行所有，持久输入归 Store，Scheduler 解释 Active/Resume，职责比旧路由明确 | 不为缩短文件增加常驻 actor；清理问题 7 的无效领取参数 |
| Runtime 临时/确认内容 | 暂存批次、确认屏障、临时增量各有实际用途 | Stage 与 Commit 不能因“看起来重复”直接合并；修复问题 2、6 |
| App 公开读取 | MessageView/PartView 排除私有结果、参数、Provider 和图片字节，公开与执行事实分开 | 保留，不把完整 Copy/Export 内部读误删 |
| SQLite 写入/还原 | 当前使用类型化 PartContent 投影和独立 input/result 列，已消除先构造巨大 JSON 再删除字段的旧实现 | 保留同一行分列，无证据支持为了简洁再次拆表 |
| SQLite 模型重放 | Receipts 批量解析，正文仍只有 canonical Message 一份 | 问题 1 必须处理；长执行的 covered_part 目前也未下推为加载边界，重放会先读被压缩内容再丢弃，后续应做受控查询优化 |
| SQLite 完成通知 | 终态、通知同事务，通知身份确定，重启不靠内存补投递 | 保留原子性，缩小问题 3 的读取范围 |
| Fork/Copy/Edit/Regenerate | Fork 复用事实，Copy 重映射 Message/Part/Received/摘要身份；编辑消费输入锚定到执行前 | 当前检查未发现需要恢复旧 Part 分支或旧协作路由的理由 |
| Web RPC/DTO | 协议 v7 明确协商，旧版本拒绝；DTO 与生成 TS 同步；详情和附件有独立预算 | 保留准确错误与资源身份校验，不把它们当作过度防御 |
| Web 状态/订阅 | loaded range 与 DOM 窗口分离，旧页面缺席不当删除；租约共享订阅，代次隔离迟到响应 | 当前针对性浏览器回归通过；不是所有浏览器/所有回归均已验证 |
| Web 工具详情 | 共享输入/输出缓存、并发与容量预算、展开按需读取、异步 Edit 激活意图统一 | 保留已有 Kobalte 和公共缓存，避免重新引入 toolInputs 透传门面 |
| Web 会话/侧栏 | 稳定 ID 驱动列表；折叠归局部偏好，覆盖滚动条复用公共组件 | 无需为单次审查重写 Solid 列表；moveBefore 的平台探测属于浏览器支持策略，不能机械按“兼容代码”删除 |
| CLI | 只打印确认内容和退出前补读是正确语义 | 修复问题 4 的临时更新全量还原 |
| 离线迁移 | 11/12/13/14 各阶段脚本与公共 IO 独立；备份、停服锁、事务和校验有实际作用 | 保留旧结构解析在离线边界。迁移失败回滚与来源校验不能删成静默降级 |

## 兼容性与清理边界

- 运行链路中未找到旧 ReplyMode、ReceivedInput、agent_requests 表、create_agent/cancel_request/remove_agent/agent_status 工具入口；旧工具结果 messages 的生产类型也已删除。不能据此证明不存在所有形式的兼容逻辑，但本次核心切换没有继续维护两套运行模型。
- scripts 中旧工具名、reply_mode、旧封装解析用于旧库的离线转换，应保留；运行时不调用这些解析。
- `web/src/session-view.ts:185` 仍有 ash.draft.* → ash.input.* 迁移，以及 completeSession 中的旧键清理。该文件不在当前 diff 中，所以这是工作区既有兼容逻辑，不应冒称本轮新增。若要求全仓库零旧草稿兼容，需要明确处理仍只存在旧键中的用户草稿，再一起清理相关测试。
- LoopControl::Yield 没有仓库内生产者，但它是公开 ToolOutput 能力且当前文档仍提及，先确认最终 API 取舍；不能把历史 Yielded 记录强行改成 EndTurn。
- `scripts/__pycache__/` 当前未跟踪，是生成物，不应进入提交。未替用户删除现有未跟踪文件。

## 更值得采用的实现方向

优先做三个局部改变：共用有覆盖边界的模型投影规则；让报告生成和 CLI 读取各自只拿所需事实；让临时状态容器共用内部重置。它们分别消除行为漂移、不必要的完整还原与确定的重复代码。

不建议把这次审查变成通用事件总线、第二套 Turn/Job、常驻会话 actor、通用工作流引擎或大规模拆目录。Runtime::handle 很长，但大部分是命令分派；函数行数本身不值得增加抽象。真正混合职责的报告生成与模型投影应按领域拆出清楚的纯函数/查询边界。

## 本轮验证

- `cargo fmt --all -- --check`、`git diff --check`：通过。
- `cargo clippy --workspace --all-targets -- -D warnings`：通过；ts-rs 属性解析/依赖未来兼容提示仍存在，不等于新增 Clippy 错误。
- `TMPDIR=/dev/shm cargo test --workspace -- --test-threads=1`：第一次 App 取消测试失败（预期 Cancelled）；该测试单独重跑通过，第二次完整 workspace 通过，合计 676 测试通过、1 个忽略。没有确定首次失败的根因，不将它描述为已修复或稳定无偶发问题。日志 `/tmp/ash-review-rust-tests.log`、`/tmp/ash-review-cancellation.log`、`/tmp/ash-review-rust-rerun.log`。
- Web `npm run typecheck`、`npm test`（179 项）、`npm run build`：通过。
- `python3 -m unittest discover -s scripts -p 'test_*.py'`：25 项通过。
- 本轮 Vite 入口、Playwright 与已安装 Chromium，使用 mock RPC，`unified-input.test.js`、`read-regressions.test.js`、`scroll.test.js`：通过；覆盖桌面/窄屏接收详情、折叠释放、正文节点连续性、历史错误隔离、异步 Edit 顺序、覆盖滑块滚轮和阅读/焦点/选区。未连接真实用户后端，未访问真实模型或迁移真实数据库。
- 两项审查临时测试故意保留现有实现，分别证明问题 1、2；运行后撤回测试，不计入上述通过项。没有宣称已跑全部浏览器套件、真实 Provider 或远程性能基准。

## 修复与复验

1. 摘要重放保留 Part 身份对应的投影位置，只去掉 covered_part 覆盖的前缀。永久回归覆盖摘要之前的未覆盖正文、Received 和 Context、无模型投影的覆盖点、连续摘要，以及 Copy/删除来源后的重放。
2. 活动执行直接用 find_map(StepPreview::from_part) 查找可展示步骤，Received/Context 不再遮挡已确认或临时步骤。
3. 完成通知在原终态事务内专门查询末条有界正文、附件顺序和字节长度，预算允许后才取附件正文或图像 BLOB。回归包含 NUL、Unicode、混合附件与超预算图片；SQL 跟踪确认只读取预算内的 3 个图像 BLOB，不还原完整执行及私有参数/Provider。
4. CLI 只响应 Confirm 操作读取指定的已确认文字 Part；工具阶段、思考耗时和 append 不触发消息读取。终态文件摘要直接使用事件，退出前补读和身份去重保留。新增 App::confirmed_text，不增加 Web 协议入口。
5. 清理工具结果夹具的 messages 字段，保留 Snapshot.messages；toolPart 明确拒绝旧字段，拒绝测试加入 npm test。
6. clear/discard_confirmed 共用内部 reset；pending 与 pending_bytes 仍由发布链路独立管理。
7. 移除调度全局预留扫描及 Store/SQL 领取参数链。执行内接收确认与撤回的预留保护继续保留；旧的虚构跨会话预留测试改为真实 FIFO 撤回语义测试。

LoopControl::Yield 保留为公开扩展能力，补充 Rust API 注释和 COLLABORATION.md 契约；离线迁移解析、RequestCancelled 历史事实和既有草稿键迁移保持原语义。

修复后验证：

- `TMPDIR=/dev/shm cargo test --workspace -- --test-threads=1`：582 项通过，1 项既有性能 fixture 忽略。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`git diff --check`：通过。
- Web 类型检查、179 项 Vitest 测试及 1 项 Node 夹具契约测试、生产构建：通过。
- 离线 Python 迁移测试：25 项通过。
- 隔离 host + Vite/Chromium：agent-tools、tools、render、unified-input、scroll、read-regressions、stability 全部通过。真实后端使用临时数据库和确定性模型，未修改用户数据库或部署现有服务。

本次没有测量真实 Provider 的成本、峰值内存或线上时延；读取范围的改善以查询和 BLOB 读取回归为证据。

## 后续结构精简

在七项修复之后，继续按“减少独立状态、转换和重复职责”检查并修改：

- `ActiveParts` 的 offsets/ended/sizes 合并为按 Part 身份维护的一份元数据；保持 pending 的独立发布生命周期。
- 历史输入直接建立 MessageId → 模型输入索引，删除按 Part 再建索引的一轮转换，并复用输入投影。
- 删除 Runtime 的四个 Scheduler 透传方法；活动工具详情共用身份与类型检查，保留原错误和大小预算语义。
- 订阅匹配共用范围查询，并复用 MessageUpdate 已有的覆盖判断。

相对本轮开始时的文件快照，6 个 Rust 文件净减少 53 行；测试未删减。Stage 原子校验、公开/内部读取边界、离线迁移、公开 Yield 能力及既有草稿迁移仍有独立职责，未作为冗余删除。整批工作区包含功能扩展，不能把其总净增量解释为纯重构成本。

验证：workspace 582 项通过、1 项忽略；fmt、Clippy（`-D warnings`）及 diff 空白检查通过。此次修改限于 Rust App 层，未重跑浏览器套件。
