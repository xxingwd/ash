# 会话关键链路：统一复审与实施清单

范围：Ash Web 的创建、发送、停止、换模型、复制、切换和历史读取；沿浏览器 → WebSocket → Runtime → Store → 观察事件分段。本次复审基线为 RPC 19／schema 42（初版基于 schema 41）。已实施项见勾选和验证记录；其余仍是候选。验证只使用隔离夹具，不访问或迁移用户数据库，不重启服务。

后续架构目标与实施顺序见[会话架构重构主 TODO](session-architecture-todo.md)；本页保留复审证据和已完成修复。

## 结论与边界

- **操作禁用不是互斥锁。** Web 的 `inflight`、`sessionMutations` 是交互防重与冲突提示；按实际操作对象和生命周期收窄，而不是让「会话忙」成为通用条件。服务端仍负责跨客户端的权限、版本和冲突裁决。
- **回执不等于执行，也不等于观察到结果。** 持久化写入的确认边界是事务提交。客户端必须可区分明确未完成与结果未知；后者保留原身份和参数。Runtime 继续对准入、停止屏障、Goal 授权、发布顺序负责。
- **已装正文、写入所需身份、实时观察是三件事。** 缓存只承载已确认的同会话／同分支内容；不能拿缓存猜当前分支或运行 Turn。观察 FIFO、快照／分页基线及租约代次、授权和内存预算不删。
- 保留 SQLite 数据目录锁、单写者、事务及本地 IndexedDB CAS。不新增通用锁管理器、不为减行数增加状态镜像、不默认拆 Runtime。首发已采用 `session/start`，并覆盖丢回执同身份重试、明确拒绝、晚回执和草稿保留；不把旧 `session/create` 恢复当成新首发路径。

## 补充复审：偶发加载慢与「会话观察已释放」

- [x] **L1 过期读取不应在新会话报错。** 挂住 A 的队列刷新再切到 B，旧版会在 B 弹出「会话观察已释放」；释放的是订阅，不是会话或执行。现在只有发起读取的观察、分支和显示目标仍有效时才报告错误，不靠匹配文案。隔离 Chromium 验证旧取消和迟到错误静默，而 B 自己的队列失败仍显示。
- [x] **L2 当前快照失败不应继续转圈。** 旧版侧栏打开会话收到 `StorageUnavailable` 后，仍显示加载且没有原地重试。现在失败归共享观察的当前代次；正文沿用现有读取错误样式提供原地重试，不卸载旧正文或输入框。真实 `NotFound` 仍走不可用反馈，重连时单个会话的基线错误不阻断其他会话的订阅恢复。新增 Chromium `npm --prefix web run test:session-observation` 验证键盘重试、单次请求、同一连接以及草稿和输入节点保留；现有会话路由、看板导航、历史重连、首发关键路径通过。订阅和 Debug 定向单测 36 项通过；文件行定位失败已另行修复。
- [ ] **L3 分开度量「首屏正文」和「恢复可操作」。** 已知项目从侧栏打开时，订阅和草稿恢复已并行，但窗格挂载仍等 `visitSession`；未知项目归属的深链接／恢复上次会话仍先等快照识别归属，再读 IndexedDB。后台恢复也有等待；不能把这些都算成数据库慢。按热切回、冷侧栏、冷深链、断线重连分开记录点击→订阅发出→快照→草稿恢复→正文 DOM→发送／停止可用，匹配现有缓存预算及身份检查；不要通过延长超时、保留所有订阅或跳过草稿 CAS 掩盖长尾。定位：[`侧栏打开`](../web/src/controller.ts#L511)、[`深链接`](../web/src/controller.ts#L658)、[`恢复读取`](../web/src/session-view.ts#L159)、[`观察就绪`](../web/src/pane-target.ts#L44)。尚未量化真实部署中的占比。

## 第一批：正确性与已复现的交互阻塞

| 项 | 现状与证据 | 改法和验收 |
| --- | --- | --- |
| [x] S0 删除目标会话不能删除后来编辑的项目草稿 | 修复前，首发 ACK 挂起时删除会话会清空 `ash.input.<project>/`。现在只退休匹配的创建请求和目标会话恢复记录，保留项目视图、草稿及其 CAS；迟到 ACK 不再接管项目视图。 | IndexedDB 回归覆盖目标已／未单独打开、正文和附件、重复删除、延迟恢复，以及在草稿转移事务期间收到删除。浏览器场景见 `npm --prefix web run test:composer`。 |
| [x] S1 普通发送的提交／回执边界 | `session/send` 在持久提交后回 ACK；存储结果不确定返回 `OutcomeUnknown`。只有新输入才推进、发布和解除 Goal 自动驱动，顺序仍由 Runtime 持有。 | SQLite 故障注入验证会话投影失败不否定已提交的输入；原样重试不再发布。 |
| [x] S2 停止不受发送锁或历史读取牵连 | Composer 和控制入口同用确切活动 `TurnId`，不依赖发送锁或历史读取；停止在途仍防重。 | 隔离 Chromium 挂起发送 ACK 时，确认发出的停止 RPC 携带原活动 TurnId。 |
| [x] S3 换会话模型不刷新全局目录 | 成功换会话模型后不再等待 `model/list`，连接和打开选择器仍可刷新。 | Chromium 验证换模型后无额外目录请求，仍可向正确分支发送。 |
| [x] S4 复制只在复制期间限制源会话 | 复制和清理待确认记录后释放源锁，仍按原导航意图打开目标。 | Chromium 分别控制复制回执和目标草稿加载，验证源菜单无需等待目标。 |

定位：[`删除恢复清理`](../web/src/session-view.ts#L378)、[`Composer`](../web/src/components/composer.tsx#L415)、[`selectModel` / `duplicateSession`](../web/src/controller.ts#L866)、[`取消确切 Turn`](../crates/ash-app/src/runtime.rs#L3149)、[`普通发送`](../crates/ash-app/src/runtime.rs#L1633)、[`发送事务`](../crates/ash-app/src/storage.rs#L742)、[`RPC 错误映射`](../crates/ash-web/src/rpc.rs#L509)。

## 第二批：收敛重复路径，不重做状态机

- [x] **S5 普通发送的保存合并。** 新发送把草稿和原请求写入一次 IndexedDB CAS 事务；原样重试不再写入，事务失败不发送 RPC。隔离 Chromium 与恢复单测覆盖事务失败、重试和迟到回执。
- [ ] **S6 按操作收窄就绪规则。** 现已按会话隔离 `sessionMutations`，无关会话不共享操作禁用；同一会话的 `interactionLocked` 仍汇总 send/model/action 与 mutations；`viewReady` 表示观察是否到位，不等于每个命令都依赖历史。先在 S2/S3/S4 这些已知入口分别删掉误用；只有同一规则在 UI 和入口都需要时才共享。发送新请求需要权威的目标分支；不能因为历史读取不是必要条件就直接用旧缓存分支。分支切换、Edit、Compact、批量归档是否可并发须逐个对照服务端约束，暂不引入冲突矩阵、通用锁框架或全量重构 `controller.ts`。定位：[`store.ts`](../web/src/store.ts#L128)、[`pane-target.ts`](../web/src/pane-target.ts#L44)。
- [ ] **S6a 操作身份不从显示视图反推。** 首发已发布 Session 但 ACK 未到时，独立打开目标会创建 `sessionViews[id]`；`findSessionView` 优先返回它，原项目视图的首发 ticket 不再被按 ID 读取。**代码证据**：两份 view 会给同一个 SessionId 不同的 busy 结果；尚不把所有可并发操作算成缺陷。实施时只把真正冲突的操作按稳定目标关联，不能合并两个草稿、也不能把整行重新锁死。用慢 ACK 约束删除清理、明确哪些操作允许并发。定位：[`findSessionView`](../web/src/session-view.ts#L149)、[`sessionInteractionLocked`](../web/src/store.ts#L138)。
- [x] **S6b 隔离项目级恢复故障。** 已有会话不再读取项目首发记录。旧空会话待确认记录保留并只在恢复受影响项目时提示，不自动重放；隔离 Chromium 验证同项目既有会话仍能打开。
- [x] **S7 合并读取时重复的归属查询。** Timeline／GroupItems 在同一个 Store 读任务内检查协作根和分支可见性，保留禁止／缺失错误、观察租约以及临时 Item 合并。未做延迟基准。
- [x] **S8 合并普通发送的第一段预检。** 一次 Store 任务读取分支、会话、Bot 线程归属和输入身份。Runtime 仍在读取工作区权限／引用前处理 Busy，提交事务仍独立复验；保留旧请求的重放例外。不改首发回执优先于当前模型校验的顺序。

## 第三批：先测量、再选一项

| 待测项 | 已核对的代码路径 | 如果实测命中 |
| --- | --- | --- |
| 列表／单会话发布的投影成本 | `sessions_with_facts` 单次 Store job 内按 Session 查分支、workspace、队列、Bot、usage；非活动会话再读 `head_preview`，usage 汇总整个会话的 Turn。单会话 `publish_session` 已跳过没有接收者时的完整投影，不重复开一个「无订阅跳过」任务。 | 先批量查简单投影，预览和 usage 分开量化；不先引入持久聚合表。也确认大项目订阅与前台会话的排队，而非只算返回 JSON 字节数。 |
| 历史分页的实际读取量 | 长分支 `Anchor`／`After` 走精确祖先遍历，`Latest`／`Before` 才可能命中有序快路径；响应有页上限不等于工作量有界。 | 确认当前调用量及实际慢路径，再以 exact 为 oracle 比对分支继承、ThroughItem、分页游标、循环和不可见游标。 |
| payload 计量与编码 | App 观察计量与 Web 传输计量各有目标（App 的普通 Change 已按事件共享计量）；Web 构造 JSON Value，再计数和输出两次编码。 | 先量 CPU／峰值内存，评估一次有界编码，同时保留现有每连接预算、帧上限、背压/FIFO。不要为少一次遍历预先为每个拥塞连接分配满上限字符串。 |
| 大历史与调度批次压住控制命令 | Runtime 等待快照／页；`dispatch` 又可能在接收控制的 `select!` 前遍历待调度批次。前端解禁只能让 Stop 发得出，不能保证后端接纳快。 | 先分辨长 SQL、Runtime 排队、Store 排队和 admission 批次。若批次是原因，限制每轮工作并验证无丢醒、无饥饿及 Stop/Goal/capacity 的顺序；若主要是读争用，先减查询工作，再考虑有界的已确认只读通道和顺序屏障。不要一开始换 actor 或读连接池。 |

定位：[`会话投影`](../crates/ash-app/src/storage/read_api.rs#L217)、[`使用量`](../crates/ash-app/src/storage.rs#L909)、[`历史快路径选择`](../crates/ash-app/src/storage/turn_reads.rs#L630)、[`Web 编码`](../crates/ash-web/src/rpc.rs#L150)、[`Runtime 驱动`](../crates/ash-app/src/runtime.rs#L759)、[`观察顺序契约`](../DESIGN.md#observation-and-clients)。

## 统一验收

1. **先固化并发场景**：用隔离 Chromium 分别挂起 send 回执、`model/list`、复制／目标快照；覆盖按 Enter 与点击、主窗格／看板、不同会话和同一会话双窗格。只比较实际要改变的 disabled、RPC、归属和阅读状态，不改样式。不把完整 `navigation.test.js` 的 Markdown 行锚超时算作通过或当成首发退化；此前未做旧版基线隔离。
2. **然后验证提交语义**：隔离真实 WebSocket/SQLite，区分按键、发 RPC、持久 commit、ACK、首个相关事件、首次 DOM；对比先后顺序，而不仅测总耗时。验证回执丢失／发布失败后仍能按原身份确认，不把另一次取到事实的观察当写入失败；没有重复执行或错误导航。
3. **最后做性能对照**：相同生产构建和夹具，分别改变长历史、分支形态、项目会话数、并发观察者／待调度会话数。报告请求/Store job/SQL 数、排队与执行时间、序列化与尾延迟；以无并发和有并发成对对照。合成前端脚本不测 SQLite；`read_profile` 现有 followup 计时不是 WebSocket ACK，`--copy` 只接受已单独迁移到当前 schema 的临时副本，不计入迁移时间。以[基准指南](web-performance-benchmark.md)和隔离 `browser_fixture` 为起点，不使用用户数据。

剩余的通用操作并发规则（S6／S6a）仅在有明确冲突证据时分项处理。L3 为后续性能对照分段，按实测选择读工作量、编码或调度公平性，不捆绑 schema／协议形状或 UI 样式重做。
