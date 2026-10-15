# Ash 架构重构与执行 TODO

状态：目标规格，尚未实现。基于 2026-10-15 工作区及 `tmp/` 中参考项目的审查。本文件是本轮实施依据；不把现有 DESIGN.md 描述的实现误当作重构完成后的设计。

本轮允许破坏性重构，不兼容旧会话、旧存储、旧 Rust API、旧 HTTP/SSE 或旧 Web 客户端。新版本直接使用新 schema 与协议；不做 JSONL 导入、双写、兼容适配层或新旧版本协同运行。旧数据保留原处，不自动删除或转换；打开旧格式会话明确返回不支持 / 不存在。

仍需解决的产品语义 `DEC-UNDO`：本文采用“SessionId 不变，旧回合保留并标记 discarded”。此前“保留旧的”是否指完整会话副本尚未确认，不能记成用户已经确认。实现 Undo 前固定这一点；其余任务可独立推进。不需要旧数据兼容不等于该产品歧义已经解决。

## 1. 最终架构

**持久事实、按需执行、可丢弃缓存、独立观察。** SessionId 是访问入口；是否有内存实例是实现细节。业务正确性不能依赖缓存命中，正在执行的工作必须有唯一所有者。

```text
独立 TUI / CLI ───────────────┐
Web / 协同 TUI ── JSON-RPC ───┼── App：身份、项目、环境、根生命周期
定时任务 / 平台入口（后续）───┘              │
                                      Runtime
                           按 SessionId 串行接受和提交
                           按需执行 / 缓存 / 观察
                              │                │
                     AgentControl          Agent / engine
                     关系与投递规则         模型与工具执行
                              └──────┬─────────┘
                                  Store
                         SQLite：唯一持久业务状态
```

图中是职责，不是新增五层包装。保留现有 App、Runtime、AgentControl、Agent；新增具体 SQLite 存储实现。一个 App 使用一个 Runtime 管理其可访问的全部 Session，不能为每个项目、浏览器或用户再复制一个会话登记表。

### 1.1 核心决定

- 会话、输入、步骤、消息消费、配置、标记和幂等结果保存在 SQLite；JSONL 不再是运行时路径。
- Runtime 按 SessionId 接受命令，执行期间只有一个执行者；无工作时没有必须常驻的执行任务。
- 历史、列表与消息查询直接读存储；执行上下文和共享资源可缓存，缓存满了允许淘汰可释放对象。
- 订阅绑定持久 SessionId，不绑定一代执行 task；缓存回收、执行结束都不强迫观察者重新启动 Agent。
- 有序事实与最新状态各用合适的通道；变化驱动业务同步，不定时查询状态。
- Web 使用一条应用 WebSocket 和 JSON-RPC 2.0；TUI 使用同一业务接口，远程协同时走同一协议。
- 关闭结束本次运行；新的合法消息可再次唤醒。查看、重连和清除标记不会唤醒。
- 当前只做单机执行所有权；多人共用同一 App。多机器执行、高可用、分布式租约不提前实现。

不引入 AgentId、WorkerId、SessionVersion、Branch、通用实体注册中心、事件总线框架、Repository 接口、通用工作流引擎或多数据库后端。

### 1.2 三类状态

| 数据 | 权威位置 | 能否直接丢弃内存副本 |
| --- | --- | --- |
| 已接受输入、步骤、消费关联、配置、关系、标记、版本 | SQLite | 可以，从存储重建 |
| 正在执行的 future、工具进程、取消、未提交消费预留 | 当前执行所有者 | 不可以；必须完成或取消并收尾 |
| 上下文缓存、已发布快照、页面历史、模型 / 工具装配缓存 | 内存投影 / 资源缓存 | 满足资源释放条件后可以 |

“无状态”在本方案中指入口不依赖常驻会话对象、持久事实不以缓存为准。它不意味着每个 token 写库，也不意味着运行中的 shell / 模型请求可以任意中断和重放。

## 2. 实体、类型与模块做减法

### 2.1 只保留真实业务身份

| 概念 | 表达 | 约束 |
| --- | --- | --- |
| 项目 | 现有 Project | 明确执行目录与配置边界；多人协作时复用为权限范围 |
| Agent 实例 / 会话 | SessionId + SessionIdentity | 同一概念；根 / 子由 root_id、parent_id 表达 |
| 接受消息 | MessageId + SessionInput | 身份不依赖文本、数组下标或工具结果猜测 |
| 回合与步骤 | TurnId、回合内步骤序号 | 保留已有 Turn / Step / Item 结构 |
| 幂等键 | 将现有 SubmissionId 统一重命名为 OperationId | 全部业务修改共用这一种键；删除旧别名，不新增平行类型 |
| 配置 | AgentConfig / profile | 配置与运行状态分开；不额外建 Agent 实例身份 |
| 用户 / 任务 | UserId / TaskId | 实际多人 / 看板功能落地时引入，不预建组织、泳道、工作流层级 |

`Session` 对外成为轻量句柄：SessionId 与所属 Runtime 引用；不拥有一份可修改会话数据，不直接固定绑定执行 task 的 sender。取得句柄不创建 actor、不连接 MCP、不执行输入。句柄存活不阻止该会话的空闲缓存被回收。

### 2.2 状态类型保留理由

| 类型 | 决策 |
| --- | --- |
| SessionPhase | 唯一“当前执行阶段”投影：Idle、Running、Cancelling、Compacting、Closing；从当前工作推导，删除业务层 Closed |
| TurnResult | 保留，表达一次历史执行的结果；与当前阶段不同，不强行合并 |
| ExecutionStatus | 删除独立维护的领域镜像；列表 / 消息展示标签由 TurnResult 的统一投影函数生成 |
| SessionMarks | 只含 archived、discarded 两个独立 bool；允许同时存在，不建立通用标签系统 |
| 消息处理关联 | 一个 enum：Pending、Turn(TurnId)、Step { turn_id, index }、Cancelled；回合完成结果从 TurnResult 读取 |
| 访问能力 | 按当前锁与权限返回 Allowed / ReadOnly(reason)；与是否有缓存、是否运行分开，不再使用 Live / Static 表示执行权限 |
| 内部运行条目 | 使用 Option 表示无执行 / 无缓存；确有不同资源形状时才加私有 enum，不复制一套公开 Phase |

SessionPhase::Idle 仅表示此刻没有执行；可能仍有待调度输入，不能拿它推导任务完成。Closing 是收尾中的投影，不是持久化禁止接收消息的状态。discarded 才是本轮明确的业务拒绝条件，权限不足、成员已移除和其他进程持锁也可拒绝。

标记和历史有效性分开：会话 discarded 不等于某个回合被 Undo；archived 不等于压缩。现有 `archived_stats` 更名为准确表示压缩前累计统计的名字。

### 2.3 模块边界

| 模块 | 唯一职责 |
| --- | --- |
| ash-core | 实际跨 crate 使用的 ID、输入、Turn / Step、结果、快照和 typed errors；不成为所有结构的集中堆放处 |
| ash-storage（新增） | 具体 SQLite Store、schema、强类型查询 / 事务、数据库 worker；不依赖上层业务 crate |
| ash-agent | AgentConfig、上下文、engine；Runtime 的会话命令顺序、执行登记、缓存、提交与观察 |
| ash-collab | AgentControl 的关系规则、投递权限、wait / drain、成员创建 / 归档；调用同一 Runtime，不持第二份运行状态 |
| ash-app | 项目、身份入口、模型目录、环境装配、整树执行权和 App 生命周期；不再用 Session 强引用保活每个 actor |
| ash-web | JSON-RPC、连接身份、订阅、背压、公开 DTO；不维护业务状态机 |
| ash-tui / web | 草稿、选中项、滚动、渲染、有限数据缓存 |
| ash-protocol | 模型提供商适配；不承载 Web RPC |
| ash-cli | 宿主启动、参数与退出 |

Runtime 是现有类型的职责收敛，不额外增加 SessionManager、AgentManager、ExecutionService、CacheService 等透传层。AgentControl / App 可以保存关系 ID、根 lease 和自己负责的元数据，但运行条目的唯一登记在 Runtime。

## 3. Rust 实现约束

### 3.1 所有权与串行边界

- Runtime 的 map 只用于查找 / 插入轻量条目。全局锁只覆盖短操作，取出条目后释放，不能跨数据库、MCP、模型 IO。
- 每个 Session 有一个短命令 / 提交串行边界。校验、短存储事务、缓存采用、发布按同一顺序执行；等待模型 / 工具时不持有该边界。
- 模型 / 工具的执行 future 独占当前运行上下文；通过明确的步骤提交接口交回结果。新输入可以入队，取消和关闭可以到达，不能被整轮模型调用堵住。
- 执行所有权不 Clone；Session handle 可 Clone。写入口要求相应串行边界与有效树 lease，不能凭拿到 Store 引用任意修改会话。树 lease 内部可用 Arc 保活，已接受存储工作持有保活引用，防止 task 退出后数据库还在写而其他进程接管；保活引用不等于绕过 Runtime 的独立写入口。
- immutable Turn、Step、快照与大内容用 Arc 共享。不要为方便修改把整个 Agent 包成 `Arc<Mutex<Agent>>`。
- `watch<Arc<SessionSnapshot>>` 保存最新发布投影，有序 channel 保存事件；两者都只能从同一提交 / 执行所有者发布。快照不是另一份可独立修改的业务状态。
- 关闭必须显式 await：停止接受相应工作、取消并等待执行、排空存储、释放资源。Drop 只做资源兜底，不能承诺异步完成。

本轮固定采用 per-session async mutex + 执行 task，删除旧的常驻 Session 命令 actor。没有任意插件可写 Store 的入口。这个选择不要求重写 provider / 工具执行算法。

普通请求在进入串行边界前通过数量 / 字节准入，不能让无限量 future 排队等 mutex。取消 / 关闭保留独立的有限准入额度；取消令牌可及时触发，最终事实仍按提交顺序处理。控制请求不绕过数据权限，也不能打断已开始的数据库 COMMIT。

锁顺序固定为短树登记 / 关闭屏障检查，然后目标 Session 串行边界，再提交数据库任务；全局登记锁不得与后两者同时持有。树屏障设置后释放其锁，再等待子任务收尾；不能持树锁等待还需该锁的执行者。跨会话投递先固定来源信息，释放来源 Session 锁，再进入目标；不用同时锁住两棵会话树。

登记条目只在仍是 map 中同一条目且没有工作、观察者和命令引用时清理；旧 task 收尾不能删除后来登记的执行者。禁止 Runtime → task → Runtime 的未释放强引用环；App shutdown 明确 join，执行退出移除自身登记。

模型 / 工具预览也经过同一会话的短发布边界分配 seq，与基线捕获、步骤提交有确定顺序；预览不写库，不能由 engine 绕过发布边界直接给 Web 另发一条流。

### 3.2 用类型消除真实错误，不用类型制造新框架

- ID 使用现有 newtype，禁止混用 SessionId、MessageId、TurnId、OperationId 和 RPC id。
- `enum` 表达互斥的输入来源、处理关联和错误；`Option` 表达确实可缺失的数据，不堆叠相互约束的 Option。
- phase 从运行内容、取消令牌及关闭屏障推导；队列数来自持久队列投影，结果来自 TurnResult。禁止同时维护 status、is_running、is_idle、is_closed。
- 数字版本的含义通过所属结构和字段表达；不要给每个内部计数器都建一层服务或泛型包装。确有跨边界混用风险再加 newtype。
- 使用穷尽 match 和小的纯转换函数。输入校验、状态转换、SQL IO、网络 DTO 转换各在明确边界，避免一段几百行的 dispatch 包办所有逻辑。
- 单一存储使用具体 Store；保留确有替换实现的 ModelClient、Tool 等 trait。不为唯一实现增加 Repository / Backend / Factory 三层接口。
- 类型放到使用者所属模块，默认私有 / pub(crate)；真正跨 crate 共享才放 ash-core。
- `Session<Idle>` 不适用于异步共享句柄；其他用户可改变阶段，执行前仍须校验。不要堆 Prepared / Committed / Applied typestate 链。
- 如需防止提交前发布，只增加一个私有提交结果边界；不能由调用方凭空构造“已提交”事实。
- 用 thiserror 等已有 typed error 风格；上下文在边界附加。业务控制不能依赖字符串匹配、unwrap 或泛化为一个 anyhow 错误。

### 3.3 序列化与 DTO

存储、领域、Web 只在形状确实不同的地方转换：SQL 行不是 domain 对象，公开 DTO 不能包含凭据 / provider continuation。共享不变结构直接复用 serde / schema；不要给每层复制一个字段相同的 Session 类型。

Rust 是网络契约源，用当前已有 schema 能力导出并校验 TypeScript 类型；若选择生成器，只维护一种生成路径。状态 variant 变化必须让 Rust match、TS discriminated union 和契约测试同时暴露遗漏。

AgentConfig 当前引用 ash-agent 的 Profile：配置载荷在存储中使用带格式版本的私有序列化内容，由 ash-agent 解码验证，不让 ash-storage 反向依赖 ash-agent，也不因此搬迁整个 Agent 到 core。

## 4. 消息、执行与缓存

### 4.1 一条接受路径

```text
已校验来源 + SessionId + OperationId + 输入
              ↓
检查权限、成员关系、树锁、关闭屏障
              ↓
在同一 Session 串行边界内查幂等回执并提交输入
              ↓ COMMIT
采用缓存 / 快照变化并发布 MessageAccepted
              ↓
合并唤醒：存在执行者就通知，否则登记唯一执行 task
              ↓
从持久收件箱读取，执行并逐步骤提交
```

App / AgentControl 负责调用者范围；Runtime 负责该会话的接受和执行顺序。所有来源最终走同一条输入事务，不能 Web 一套、TUI 一套、Agent 工具再一套。

- 同键同参先返回旧结果；同键异参拒绝。回执检查必须先于 expected_revision / 当前执行阶段检查，避免成功操作重试被误拒绝。
- 接受输入和回执在同一事务；回复 MessageId 表示已接受，不表示执行开始或完成。
- 用户 / Agent 新消息可唤醒不存在的执行实例；观察和重连不能。旧成功提交的网络重试只返回回执，不重新唤醒一个被用户关闭的运行。
- 唤醒是幂等信号，收件箱才是工作事实。任务结束与新消息接受使用同一串行边界检查，保证没有“检查为空后退出”造成的丢唤醒。
- 客户端取消等待不取消已接受操作。初始化失败时输入仍在，发布失败信息并允许明确恢复；不能将数据库已接受说成未接受。
- 冷启动只加载配置与必要上下文，不恢复完整终身历史，不批量创建所有子 actor。恢复同一个 SessionId，不创建替代身份。
- 启动恢复按明确的执行范围进行：独立 TUI 的目标会话、或服务配置指定的项目 / 根。一次查询 Pending 并调度，之后靠变化通知；不能因为启动浏览服务就运行全部历史队列。

### 4.2 每个 Session 一次执行

Runtime 中的执行登记包含当前 task、取消能力和必要运行数据；空闲时为 None。并发输入按持久接受顺序入队，不产生多个执行者。每次接受与当前步骤的收件消费沿用现有 FIFO / 预留契约。

运行中的 wait_agent 仍可消费所选 Agent 消息，消费关联必须与工具步骤同事务提交。取消 / 提交失败撤销预留；处理过的输入不会因为运行缓存释放而重新入队。

AgentControl 的 wait / drain 等待事实变化，不能持有 Session 锁等待另一 Agent；也不能持有全局执行并发额度，让等待中的父任务占满额度而子任务无法运行。限制模型 / 工具实际执行资源，不用“所有存在的 Session 数”冒充并发执行数。

### 4.3 缓存规则

| 缓存 | 内容与键 | 回收条件 |
| --- | --- | --- |
| 会话上下文 | SessionId + 已采用 revision；配置、有效上下文、必要统计 | 非执行中的可重建数据；容量满时淘汰 |
| 项目环境 | 项目 / 明确执行目录 + 配置身份；模型客户端、工具装配、MCP | 没有正在使用的执行；资源关闭完成再释放名额 |
| 观察投影 | ID、最新不可变摘要、少量活动预览 | 无订阅且无发布需求；不持有执行任务 |
| UI 页面 | 按 ID 的分页数据、Markdown、高亮 | 有界淘汰；草稿与可重新下载数据分开 |

执行中的 future / 子进程不属于可淘汰缓存。后台工作、提交、消费预留或必要协作等待未结束时必须保留其执行所有者。缓存容量不足可不缓存空闲结果，不能驱逐活跃工具来凑容量。

正确性基线是“缓存容量设为 0，行为仍正确”。默认先按容量回收，避免新增空闲扫描器；以后需要时间淘汰则用按变化安排的一次截止时间。缓存不会持有第二份 durable queue，不对其中的 mutable Session 做 write-back。

所有持久修改在提交后更新或失效相关缓存。重新取得跨进程执行权时校验数据库 revision；不能复用另一个进程写入前的旧上下文。同一进程内配置、Undo、压缩、步骤提交的失效规则由 Runtime 统一处理。

### 4.4 操作语义

| 操作 | 确切行为 |
| --- | --- |
| submit | 持久接受输入，可按需启动；根 / 子调用权限仍按明确入口控制 |
| cancel | 针对指定当前 TurnId 取消；不删除排队输入、不改变会话标记；迟到取消不能伤及下一轮 |
| close | 关闭本次整树运行、保留未执行 Pending；收尾后为 Idle，允许未来的新业务消息唤醒 |
| resume | 显式继续该目标已有 Pending；不是读 / 订阅的前置步骤；不自动重跑已中断工具 |
| archived | 整理属性，默认列表隐藏；不取消、不阻断已授权消息 |
| discarded | 关闭后禁止新接受 / 唤醒，原数据与 Pending 保留；清除标记本身不启动 |
| cache eviction | 释放可重建缓存，不是 close，不暂停任务、不产生业务完成事件 |

close 附带被操作的根运行 generation 与 OperationId；这里的 generation 只是本次运行的防陈旧标记，不是新增业务实体。每次整树激活分配不复用的随机值，跨进程重启也不能碰巧匹配旧请求；由快照提供，未激活时为 None。旧请求不能关闭之后重新开始的一棵树。cancel 通过 TurnId 达到同样效果。应用关闭仍拒绝所有新工作直到退出。

根 close / discarded 建立整树关闭屏障，阻止新投递、成员创建和重新激活；已有执行收尾和数据库工作结束后才能释放树锁。其他无关根不共用这个慢锁。

执行暂时 Idle 不自动释放 App 持有的树 lease；显式 close / 宿主 shutdown 才结束该次树所有权。之后的新消息重新尝试取锁，失败则只读拒绝。空闲缓存淘汰既不保活执行也不改变这一所有权规则。

## 5. 订阅与持久会话解耦

### 5.1 观察不是运行保活

Session handle 的 observe 订阅持久会话。Runtime 管理轻量观察条目，输出基线、最新状态和有序增量；没有执行 task 时也能订阅本 App 的后续修改。根 / 子使用同一个接口。

- 首次订阅仅创建轻量接收状态，读取必要数据库基线；不装配模型 / MCP，不运行 Pending。
- 执行结束、上下文淘汰或下一次执行开始不结束该逻辑订阅。没有“actor 不在所以不能观察”的限制。
- 观察者只拿接收端与 Arc 快照；不持有执行 JoinHandle、取消令牌或可写存储。所有观察者离开也不取消执行。
- 其他进程持树锁时按已知状态降为静态只读，不承诺跨进程实时事件。锁状态只在明确访问 / 命令边界检查；不为了自动发现另一个进程启动而加轮询。
- 同一 App 内的多个用户可按权限订阅 / 输入；执行锁限制的是进程所有权，不是给某个浏览器独占会话。

### 5.2 原子基线

1. 进入该会话的短串行边界，注册 receiver，捕获状态与历史页的一致边界。
2. 返回同一结果中的基线、覆盖位置和 receiver；采用基线前不应用后续增量。
3. 基线后的事实按顺序应用；watch 状态可以合并，临时文字可以按连续范围合批。
4. 缺口或滞后明确使观察失效并重取基线，不静默跳过事实。

基线快照 / 分页数据在短一致性读取后变成不可变值；不得持有数据库读事务等网络发送。Idle / Closing 的状态更新不能提前丢弃尚未处理的正文。正常执行结束保持逻辑订阅；真正 App 退出 / 访问失效才结束订阅。

一条订阅使用唯一 subscription_id 和单调 seq；重新订阅换 ID。删除额外“actor generation + observer generation + subscription epoch”套叠。根运行 generation 只用于控制命令防陈旧，与网络订阅无关。

历史 cursor 包含 SessionId、history_revision、过滤条件和首次读取上界。正常追加不破坏旧页；Undo 修改有效历史后旧 cursor 返回 StaleCursor。摘要压缩不删除原始正文。

### 5.3 投影与通信流

- SessionSummary 由会话数据和执行状态投影；CollaborationView 由关系及目标摘要组合。它们不是新的写入源。
- 只有实际摘要字段改变才更新概览，不随 token 序列化整棵树。
- 消息事实保存 MessageId、目标、真实来源以及可选源回合 / 工具调用 / 回复消息关联。accepted、作为回合执行、在步骤中消费都能查询。
- 前端以稳定 ID 对账，不能用文本判断是不是自己的 pending。通信动画是有界的表现，重连不重播全历史。
- Web 的摘要与详情分别更新，不允许较旧摘要覆盖当前正文状态；每个组件读取同一个 store 的 slice。

跨 Session 概览按各项 revision / 事件顺序更新，不承诺所有 Agent 在同一物理时刻的执行快照。关系创建 / 归档由同一数据库事务保证；不能为追求不存在的全树 token 原子视图而锁住全部执行者。

## 6. SQLite、事务与恢复

### 6.1 一种存储实现

每个 Ash 数据目录一份新业务库。使用 rusqlite + bundled SQLite、WAL、foreign_keys=ON、synchronous=FULL。由有界专用阻塞 worker 拥有连接，短读 / 写任务串行处理；不让同步 SQLite 调用堵住 Tokio worker。

每次业务事务都是短事务；模型、工具、MCP、长内容编码、网络发送都在事务外。读历史必须分页，维护 WAL 时不能保留长读事务。数据库 busy 有明确期限，不用循环扫描运行状态。

事务锁不能替代执行锁：同一个 root_id 的树只能由一个进程执行。App 持有树级 RAII lease，Runtime 的已接受执行 / 存储工作保活它。Session 缓存不是 lease 所有者；释放缓存不偷偷转移执行权。元数据短操作也须取得相应写入能力。

### 6.2 数据与约束

| 数据 | 必要内容 / 约束 |
| --- | --- |
| sessions | SessionId、项目、root / parent、配置、标记、revision、history_revision；父子同项目同 root，身份不可随缓存变化 |
| messages | MessageId、目标、来源、输入、接受顺序、处理关联；目标内顺序唯一 |
| turns / steps | 归属会话 / 回合、稳定顺序、输入关联、内容、结果、真实用量、opaque continuation；有效性与原内容分开 |
| summaries | 摘要、准确覆盖范围、有效性；Undo 可判断相交而失效 |
| collaboration | 成员身份、名称 / profile、当前关系 / 归档；关系归档不级联删除历史 |
| operation receipts | 调用者范围 + 目标 + OperationId 唯一、规范化参数摘要、结果；和效果同事务提交 |
| projects / preferences | 现有服务端项目登记与应用默认选择；浏览器导航 / 草稿继续是客户端状态 |

数据表不是新增服务。复杂内容可用受校验的 JSON / blob；要用于关系、排序、版本检查的字段必须有列和约束。运行缓存、网络批次、动画、future 与取消令牌不入库。

不需要一个持久化全量事件总线：可查询的业务事实存在相应表，发送通知由提交结果产生。UI 网络事件不建立可无限增长的重放日志。

### 6.3 提交与幂等

```text
校验来源范围 → 查旧回执 → 串行校验与事务复核
       → COMMIT → 采用 / 失效缓存 → 发布 → 回执
```

- 同一 OperationId 同参返回原结果；异参返回 Conflict 的明确子原因。用户身份属于幂等范围，不能借相同键读取他人的提交回执。
- revision 是所属对象的持久修改版本，不是 token 序号。history_revision 只在既有历史有效性变化时增加；不增加通用版本管理服务。
- submit 不要求 expected_revision；Undo、配置、标记、项目修改要求，避免多个用户静默覆盖。
- 长操作同键在本进程复用执行结果等待者。提交之后应用内存 / 发布不能等待外部 IO；若失败则使相关观察失效，重新读数据库，不能继续用旧状态写入。
- 已接受工作不能因为 caller future 被 drop 而半途丢掉；边界必须将工作交给明确的所有者。
- JS 可能溢出的版本 / 序号线上使用十进制字符串。未知提交结果用原键查询，不能当作肯定失败换键重复操作。

幂等保证针对业务提交，不承诺模型调用 / 外部工具 exactly-once。压缩等长操作在进程内合并同键执行，完成结果写回执；进程退出后查不到最终回执，只能报告结果未知，不能因客户端自动重连再次调用模型。普通输入接受和纯元数据事务可用原键安全重试；有外部效果的未知长操作需显式决定后续动作，不能套同一个自动重试策略。

| 操作 | 必须同事务提交 |
| --- | --- |
| 接受输入 | 消息 Pending、幂等回执、会话 revision |
| 开始回合 | 回合、消息 Turn 关联、revision |
| 提交步骤 | 步骤、真实用量、相关消息 Step 消费关联、revision |
| 完成 / 中断 | 回合终态、未计入的统计、revision；不得重复累计 |
| 手动压缩 | 摘要与覆盖范围、已报告用量、revision、结果回执；失败也保留已确认用量 |
| Undo | 有效后缀 discarded、相交摘要失效、history_revision / revision、回执 |
| 元数据修改 | 指定字段、revision、回执；不得整体覆盖其他字段 |
| 创建子实例 | 新会话身份 / 配置、成员关系、创建回执；提交后可唤醒 |
| 移除成员 | 收尾后的关系归档 / 不可投递、目录版本、回执；不物理删除 |

### 6.4 恢复与部分失败

恢复持久事实，不序列化整块运行内存。已开始而未结束的回合按 Interrupted 处理，已提交步骤保留；外部副作用可能已经发生，禁止自动重跑未知结果工具。未消费 Pending 在明确唤醒时按原顺序继续。

静态读取不能补写 Interrupted、修复文件或更新最近使用时间；写入恢复必须取得树 lease。数据库严重故障 / 提交未知时停用受影响写路径，再依据存储确认结果。

close / discarded 的关闭与最后元数据事务不能伪装成单个数据库事务：持树关闭屏障与 lease，先收尾，再提交标记与回执。若最后写标记失败，则明确报告“执行已结束，标记未完成”；不虚报 discarded，不在启动时擅自补写。旧键先查询结果，确认未提交后以当前版本发起新修改。

全新 schema 自带版本检查。发现未知新版本拒绝写入；不为当前不存在的多代 schema 建通用迁移框架。回退旧二进制不能读取新格式，需要恢复对应新版本备份；本轮不提供无损降级。

## 7. Undo、标记与协作语义

- 默认 Undo 撤回最后一个有效回合；指定 TurnId 时撤回目标及其后的全部有效回合。无有效回合返回 NoChange，目标不属于当前有效历史返回 Conflict。
- 同一 SessionId 继续使用；旧 turns / steps / 消息关联保留，后续新输入取得新 MessageId / TurnId。不创建 Branch、SessionVersion 或第二个同 ID actor。
- 要求目标会话无当前执行、Pending 和消费预留；取消是独立操作，不能在 Undo 中隐式清队列。
- Undo 不撤销文件 / shell 效果，不收回其他 Agent 已收到的消息，不复活已消费输入，不回滚当前模型配置，不减少真实累计消耗。
- 子活动不因根 Undo 回滚；根 / 子控制权限按既有业务规则。不能把“可查看子会话”自动解释为“可修改子会话历史”。
- 摘要覆盖被撤回内容则失效；使用仍有效摘要与保留正文重建上下文。没有适用摘要时从保留事实重建，不隐式调用 LLM 修补；超预算交给正常上下文处理。
- 发布 HistoryInvalidated，所有观察者重新采用基线；只有发起者得到草稿候选，不能覆盖之后的新编辑，也不自动提交。
- 保留独立显式 Fork，生成新 SessionId，只复制所选有效历史与配置，不复制待处理输入或协作运行关系；继承历史的用量不作为新执行再次累计。Fork 不能再充当 Undo 的内部实现。
- archived / discarded 独立设置与清除，使用 set(mark, value)，不用 toggle。默认列表隐藏任一标记的根，可显式筛选；已打开页面仍显示真实状态。
- 根 discarded 阻止整树新接受 / 唤醒，不需要给每个子节点复制同一标记。移除成员按明确收尾契约关闭并归档关系，不能删除唯一历史。
- message / wait_agent / drain 保留父子范围、FIFO 和预留后提交确认语义。成员投递不存在时拒绝；缓存不存在时按需加载，二者不能混淆。

## 8. Web、TUI 与多人协作

### 8.1 同一运行时，不同宿主

独立 TUI / CLI 内嵌 App；Web 服务持有 App，浏览器断线不关闭执行。协同 TUI 作为客户端连接同一服务，退出只断开观察。独立进程碰到其他进程持树锁时只读、无该树实时事件、不能输入或改标记。

本轮核心先交付统一运行时与 Web/TUI 语义。多人账户、远程 TUI、定时任务、看板分为明确后续功能；本节固定接入边界，不提前实现空用户管理 / 调度服务。

### 8.2 多人接入需要的最小新增语义

- 多个用户共享一个 SessionId 时共享一个执行者，不按用户各建同名 Agent 缓存。
- 用户认证在 App 边界确定 UserId；权限以现有 Project 为范围，最小成员角色满足查看 / 执行 / 管理。身份不能来自客户端自报，也不能拿同源检查当用户认证。
- 消息保留真实来源，自动任务保留触发来源与授权范围；不得把所有请求都当成超级用户 System。
- 权限校验覆盖读历史、提交、订阅、内容引用、取消 / Undo / 配置及回执查询。缓存命中不绕过授权；权限撤销后停止相应推送。
- 共享实例的执行目录、工具权限、凭据来源明确，不能随最后一次访问用户改变。输入并发排队，元数据修改校验版本。
- 各客户端草稿、选择、滚动独立；共享看板等业务状态提交到存储。仅多人同时输入不需要 CRDT；以后真正共同编辑同一文档再单独设计。
- 同一 Agent 的串行执行不能防止不同 Agent 同时修改同一文件。共享开发默认先明确使用同一工作区还是隔离 worktree；需要并行修改时以执行环境隔离 / 合并规则解决，不能声称数据库事务能回滚文件系统。

多用户不要求立刻多机器。一个 App + SQLite 可以承载多个客户端；若将来扩展多节点，必须增加明确执行路由和带 fencing 的所有权转移，不能让每个节点缓存后各跑一次相同 Session。网络层也有连接状态，“入口无业务状态”不等于任意节点自动共享实时执行。

### 8.3 定时任务、全局 Agent、看板

定时任务到期提交同一消息入口；用持久触发身份去重，同库时任务推进与输入接受同事务。暂停定时任务是停止产生新输入，不给 Agent 再加一套 enabled / stopped 状态。进程启动恢复任务截止时间，之后等待最近 deadline，不固定轮询所有会话。

全局 Agent 是应用配置引用的固定 SessionId，有明确共享 / 执行范围；不要求永久驻留。看板只需 TaskId、业务状态、revision 和消息 / 回合关联，不能从 Session Idle 推导任务完成。任务正式落地后再增加表，不提前建 Board、Lane、Workflow、Assignment。

## 9. Web 协议与资源上限

### 9.1 连接与方法

新增 `/rpc` WebSocket，首个请求 `initialize { protocol_version: 1 }`；返回版本与 limits，不执行任何会话。同步 Vite 代理与生产路径。删除旧会话 HTTP/SSE，不做适配；PTY 保持独立连接，文件 / Git / 配置资源按明确请求读取。

| 方法族 | 契约 |
| --- | --- |
| project/list、read、create、rename、remove、subscribe | 服务端目录与摘要；客户端侧栏移除仍是本地导航操作，不删除文件 / 执行 |
| session/create、read、history、content | 创建持久身份或查询；read 不启动执行，分页 / 内容引用有上限 |
| session/submit、resume | 新消息接受并唤醒 / 明确继续已有队列；不要求先调用 read / resume |
| session/cancel、close | 取消目标 TurnId / 结束目标根运行 generation；不能作用于后来替换的执行 |
| session/compact、undo、setMark、setModel | 明确业务操作、OperationId、适用的 expected_revision；冷会话操作不以先运行 Pending 为前提 |
| session/fork | 独立显式 Fork，不能复用 Undo 空参数 |
| session/subscribe、collaboration/subscribe、collaboration/messages | 持久会话 / 协作观察和消息事实页；无需存在执行 task |
| model/list、model/setDefault | 目录与默认选择，不返回凭据 |
| operation/read | 查已完成结果或 unknown；不是客户端定时轮询器 |
| subscription/unsubscribe | 幂等取消观察，不取消执行 |
| stream/update、stream/ack、subscription/resyncRequired | 有界批次、累计处理确认、明确失效重同步 |

遵循 JSON-RPC 2.0 信封、result / error 二选一、请求 ID 原样返回与标准错误码；支持最多 32 项标准 batch，批内不保证顺序。通知不回响应，业务修改要求 request id；无 id 修改通知不执行。客户端使用字符串 request id，不能混用 OperationId。

业务错误使用 -32000 + typed `data.kind`：Busy、Conflict、ReadOnly、Forbidden、NotFound、Discarded、ChildSession、StaleCursor、Overloaded、PayloadTooLarge、PartialClose、StorageUnavailable、OutcomeUnknown。Unknown method / malformed request 使用标准码。执行 task 不存在不是 Inactive 错误；App 已退出属于入口不可用，不是永久会话 Closed。

### 9.2 批次与观察

records 是 Rust tagged enum / TS discriminated union：baseline_begin、baseline_chunk、baseline_end、state、event、end。每条带 subscription_id；event 带连续 from_seq / to_seq，state 带其覆盖的 through_seq。不再叠加一份 actor generation。

- subscribe 响应先返回身份，后发基线；只有 baseline_end 完成才把整份基线标为 synced。
- 基线分块、增量和预览受相同数据预算；逐块编码固定的不可变视图，不预先排队全量历史。
- 客户端 reducer 接受块后即可 ack，不等待整份基线或 DOM，否则大基线可能卡死窗口。
- 缺口 / lag / Undo 历史失效时终止该代增量，重取新基线；执行结束 / 缓存淘汰不结束订阅。
- end 只表示 App / 订阅关闭或访问失效，不代表一轮 Agent 完成；轮结束是普通事实。
- 已失效订阅的数据被丢弃后，连接层仍推进对应 batch 的累计 ack，不能堵住其他订阅。

batch_id 只在连接内单调递增。ack 只表示 reducer 已连续处理，不表示持久化或 exactly-once。重复 / 较旧 ack 无害，超过已发送范围拒绝；服务端按自己的编码字节统计扣预算。重连取新基线，不重放未 ack 网络日志，不触发 resume。

state 的 through_seq 是排序屏障：客户端先采用它依赖的事实，再展示该状态；不能因 watch 合并而静默跳过正文。事件区分已提交业务事实与未提交流式预览，只有前者可作为历史结果。预览覆盖范围可合批，发生丢失则明确重同步，不能把缺口伪装成空字符串。

### 9.3 初始容量预算

这些是集中定义、可通过测量调整的初始值，不是新增几十个用户配置项。任何修改同步更新测试；不能用 item 数代替大内容字节约束。

| 资源 | 初始预算 / 超限行为 |
| --- | --- |
| 会话上下文缓存 | 最多 64 项 / 64 MiB 可计量内容；执行中上下文另有模型预算，不列入可淘汰空闲缓存 |
| 空闲环境缓存 | 最多 16 项；先淘汰无人使用的环境并等待 MCP 资源关闭，不能用淘汰打断活跃调用 |
| 单会话等待的普通命令 | 128 项 / 8 MiB；另预留有限控制容量；接受前过载拒绝，已落盘输入不丢 |
| 持久 Pending 的内存窗口 | 最多 64 条，按接受顺序补充，不一次加载全部 |
| 数据库 worker 等待队列 | 128 个任务 / 16 MiB 载荷；必要提交等待或明确失败，不能丢 |
| Web 入站 | 单消息 1 MiB，最多 32 项 batch，单连接最多 16 个并发普通调用 |
| stream/update | 编码后 64 KiB 或 128 records；有数据时最多合批等待 16ms |
| 每连接已发未确认 | 1 MiB 且最多 32 batches |
| 每订阅 / 每连接待发送 | 512 KiB / 8 MiB；超限明确失效，不阻塞执行者 |
| 控制通道 | 单连接 128 KiB / 64 项独立预算，控制消息也限流 |
| 订阅 | 单连接最多 64，正文详情最多 4 |
| 历史 / 消息页 | 默认 50、最多 200 项且最多编码后 256 KiB，大内容返回引用 |
| 无进展 / 重同步 | 有在途数据且 30 秒 ack 无进展则断开；连续自动重同步最多一次，再失败暂停详情 |
| App 的 Web 总预算 | 最多 128 连接、待发 64 MiB、在途 32 MiB；达到任一上限限制新增负载 |
| Web 正文缓存 | 最多 4 个详情，每详情 1,000 项且合计解码文本 16 MiB；超限驱逐历史页 |
| Web 摘要 / 动画 | 摘要 2,000 项 / 4 MiB；动画最多 100 条，完成 / 超时清理 |

大型历史响应占数据预算，不走预留控制通道绕过限制；不同订阅按字节公平调度。未提交预览有界，最终完整结果从持久内容查询。内容引用指向当时的事实，不指向可能已变化的工作区文件。

Web reducer 与绘制分开；隐藏页仍可处理并确认，冻结则有界断开再重同步。虚拟列表、Markdown / 高亮缓存与图片资源都要测量；文本字节上限不等于整个进程 RSS 上限。

TUI 等待输入、提交结果、事实、watch 和后台事件；动画只安排绘制，不查询 App / Session。删除状态 tick 和 updater 250ms try_iter，保留可取消超时、重连退避和必要 deadline。

## 10. 必须保持的不变量

实现与审查以这些条件为准；“使用了 SQLite / WebSocket”本身不算达标。

| 编号 | 不变量 |
| --- | --- |
| INV01 | 一个 SessionId 对应一个持久实例；缓存、页面、执行重启不创造第二个业务身份 |
| INV02 | 每棵树跨进程只有一个写入 / 执行所有者；每个 Session 同时最多一个执行者 |
| INV03 | 已接受消息有持久身份、顺序与回执；处理关联和步骤原子提交，不按文本或内存队列推断消费 |
| INV04 | SQLite 是持久事实唯一权威；COMMIT 前不发布成功，提交未知不擅自重试外部副作用 |
| INV05 | 缓存容量为零仍正确；缓存命中不能绕过权限、关系、版本或 lease 检查 |
| INV06 | 观察、重连、清标记不执行 Pending；新消息 / 明确 resume 可唤醒冷会话 |
| INV07 | 执行完成 / 缓存淘汰不结束逻辑订阅；基线与增量无缺口、无混代，失效必须显式通知 |
| INV08 | close 只结束目标运行，cancel 只影响目标回合；旧请求不得影响后继运行 |
| INV09 | Undo 不改变 SessionId，不删除旧事实，不重新消费旧输入，不撤销外部副作用 |
| INV10 | archive、discarded、历史有效性、当前阶段、访问能力含义不同；没有重复可写状态机 |
| INV11 | 所有输入、存储任务、订阅、网络批次、预览和 UI 缓存都受数量 / 字节预算约束 |
| INV12 | TUI / Web / Agent 消息走相同业务规则；没有周期业务状态查询、重连自动执行或跨客户端草稿覆盖 |

## 11. 实施顺序与可验收任务

每项完成必须同时提供代码、对应验收与文档更新。顺序按依赖，不以 crate 名字把同一数据流拆成多次独立实现。允许重写 API，禁止为缩小 diff 留下第二条权威路径。中间分支可暂时只编译已迁移目标；发布入口必须一次切到完整新实现，不运行新旧双轨。

### A：冻结边界和共享契约

- [ ] A01 — 固定本文产品契约和拆除清单。依赖：无。明确 close / cancel / resume、冷读取、discarded、默认项目选择、根 / 子权限；解决 DEC-UNDO 后才进入 F01。明确保留现有显式 Fork 功能，但它不是 Undo。记录允许改变的行为，保留路径 / 工具取消等无关语义。验收：V01、V09。
- [ ] A02 — 收敛共享类型。依赖：A01。SubmissionId 一次更名为 OperationId，定义接受结果 / 处理关联 / 标记 / typed errors；精简 Phase 和 ExecutionStatus 镜像。删除无用途别名，不把 AgentConfig / Profile 整体迁入 core。验收：V01、V03。
- [ ] A03 — 固定可执行的线协议 schema 与 fixtures。依赖：A02。明确每个方法参数、结果、错误、权限、幂等范围、版本要求；记录事件字段与消息来源 / 源回合 / 工具调用关联。Rust 生成 TS，双方验证同一组合法与非法样例；枚举未知值明确拒绝并提示版本不匹配。验收：V12。

### B：具体 SQLite Store

- [ ] B01 — 新建 ash-storage 与最小 schema。依赖：A02。具体 Store、schema 版本、外键 / 唯一约束 / 索引、新数据目录入口；独立数据库 worker 有界且可关闭，参数固定为第 6 节。不开 legacy JSONL 读取器。验收：V02、V18。
- [ ] B02 — 输入、回合和步骤事务。依赖：B01。实现接受 / 幂等回执、FIFO 查询、开始回合、步骤加消费、完成 / Interrupted、用量；同参重试返原结果，异参冲突。取消等待不丢已交给 worker 的工作。验收：V03、V04。
- [ ] B03 — 持久历史与元数据。依赖：B02。实现分页游标、内容引用、摘要覆盖、配置 / 标记 CAS、子身份与关系事务、项目 / 默认设置；返回必要变更供 Runtime 发布，Store 不自行发 UI 事件。验收：V03、V10、V11。
- [ ] B04 — 根树 lease 与恢复。依赖：B02。锁资源保活到最后一个已接受存储任务结束；写入恢复需 lease，静态读无写入。仅对明确执行范围扫描一次 Pending；已开始未完成回合中断，不重跑未知工具。验收：V04、V08、V18。

### C：统一 Runtime、按需执行和缓存

- [ ] C01 — 唯一登记与轻量 Session 句柄。依赖：B04。一个 App 一个 Runtime；SessionId 查询与句柄取得不装配模型、不启动 task；使用短 per-session gate 和有界准入，关闭 / 取消预留容量；明确锁顺序与条目回收。验收：V05、V06、V08。
- [ ] C02 — 接受、合并唤醒与唯一执行者。依赖：C01、B02。所有来源共用事务；COMMIT 后采用 / 发布再唤醒；运行退出与新提交同边界，不丢唤醒。同键重试不重启被关闭运行。验收：V03、V05、V07。
- [ ] C03 — engine 提交边界。依赖：C02。运行 task 独占上下文，模型 / 工具不持 session gate；步骤、消费、统计都经 Store 事务采用；发布者唯一。提交失败停止相关写路径，释放未确认预留。验收：V04、V07、V11。
- [ ] C04 — cancel / close / shutdown。依赖：C03。目标 TurnId / 根运行 generation 校验，树屏障阻止创建 / 投递，收尾后 Pending 留存、lease 有序释放；App 显式 join，浏览器断线不触发 shutdown。验收：V07、V08、V10。
- [ ] C05 — 可丢弃缓存与环境装配。依赖：C03。上下文按 revision 校验、容量淘汰；同键冷加载合并，不跨项目持总锁等待 MCP；失败初始化可清理再试。容量为零正确，环境有使用者时不释放。验收：V05、V18。
- [ ] C06 — 删除旧执行路径。依赖：C04、C05。删常驻 Session actor、WeakSession 作为可访问性判断、App / AgentControl 的重复执行状态、JSONL 运行路径与持久内存双写。更新调用点，不增加 adapter 续命。验收：V01、V19。

### D：观察、摘要与历史一致性

- [ ] D01 — 原子 observe。依赖：C03、B03。在串行边界取得一致基线 / 覆盖位置 / receiver；冷读不执行，基线有限，增量按序。观察条目独立于执行 task，watch 与 events 只由同一发布边界产生。验收：V06、V11。
- [ ] D02 — 摘要与协作观察。依赖：D01。只有摘要字段变化才发布 SessionSummary / CollaborationView；根 / 子统一订阅，后台子活动在根 Idle 时仍主动到达。展示状态从事实推导。验收：V06、V11、V17。
- [ ] D03 — Lag、历史失效与访问结束。依赖：D02。统一基线重取与 receiver 释放；HistoryInvalidated 不能只让发起者刷新。旧订阅消息不混入新代，执行结束仍可继续观察后继输入。验收：V06、V09、V11。

### E：协作投递走同一路径

- [ ] E01 — 成员生命周期。依赖：C04、B03。身份 / 配置 / 关系 / 创建回执同事务，已存在但无缓存的成员可访问；创建遇树关闭屏障拒绝。移除先收尾再归档关系，不物理删除历史；提交失败如实返回部分结果。验收：V08、V10、V15。
- [ ] E02 — message / wait_agent / drain。依赖：E01、C03。来源在服务端固定；消息可唤醒冷目标，保留父子权限、FIFO、预留后提交语义。等待先注册通知再检查事实，不能占锁或全部执行额度阻塞子任务。验收：V04、V15。
- [ ] E03 — 通信流事实。依赖：E02、D02。消息、回复 / 源回合关联与消费状态可分页查询并推送；稳定 MessageId 对账。单目标接受保证幂等；多目标发送返回逐目标结果，不假称跨目标全部原子成功。验收：V03、V15。

### F：同 ID Undo 与独立标记

- [ ] F01 — Undo 存储与上下文。依赖：A01、B03、C03。前置：DEC-UNDO 已固定。单事务标记有效后缀、失效相交摘要、递增版本和写回执；重建有效上下文、保留真实用量与原始事实。验收：V09。
- [ ] F02 — Undo 观察与 UI 结果。依赖：F01、D03。发布 HistoryInvalidated；所有观察者更新；只给调用者返回草稿候选与对应操作身份。旧响应不覆盖新编辑，不自动提交。验收：V09、V14。
- [ ] F03 — 标记、列表与关系归档。依赖：C04、B03、E01。archive / discarded 四种组合；版本化 set；discarded 关闭树后提交，最终事务失败报告 PartialClose；清标记不自动运行。验收：V10。
- [ ] F04 — 显式 Fork 与旧入口清理。依赖：F01、F03。显式新 SessionId，仅复制选定有效历史 / 配置，创建时重映射复制对象身份并保留来源关联，继承用量不重复累计；不复制 Pending、回执或协作关系。删 Undo 调 Fork 的路径和旧 ForkPlan 混用。验收：V09、V19。

### G：JSON-RPC 与客户端事件驱动

- [ ] G01 — WebSocket 路由与 RPC dispatcher。依赖：A03、C06、E03、F03。initialize、版本拒绝、标准 batch / 错误、调用来源校验、幂等操作、取消调用等待与业务取消分离；接入 Web 同源策略与 Vite 代理，暴露服务前明确访问控制边界。验收：V12。
- [ ] G02 — 有界发送与 ack。依赖：G01、D03。分块基线、订阅顺序、through_seq、字节 / 项目额度、控制预算、公平调度、无进展 deadline；不等待浏览器 ack 才允许执行者提交。超限失效可恢复，不建立持久网络重放日志。验收：V11、V13、V18。
- [ ] G03 — Web 客户端 store / reducer。依赖：G02、F02。以 MessageId / OperationId 对账 pending；统一摘要、详情、来源与访问状态。reducer 确认和 DOM 绘制分开，unknown 操作保留草稿，用原键查询 / 重试；重连只订阅。验收：V13、V14。
- [ ] G04 — Agent 切换、消息渲染与大历史。依赖：G03。根 / 子同页面能力，切换不触发运行；有界详情、分页、虚拟化、Markdown 缓存与最多 100 条通信动画；不在初始化 / 重连时回放旧动画。验收：V14、V18。
- [ ] G05 — TUI 事件入口。依赖：C06、D03、E03、F02。统一 observe / typed 操作，lag 采用原子基线；输入、watch、facts、updater 通过事件唤醒。删除业务 tick / try_iter 定时查询；保留终端恢复、取消、必要绘制 deadline。遵守 tui-app-standard 与终端主题约束。验收：V14、V17、V19。
- [ ] G06 — 移除旧网络与 UI 同步路径。依赖：G04、G05。删除会话 SSE / 旧 HTTP / EventSource、status timer、recoverStream 自动 resume、按文本 settlePending；保留 PTY、文件 / Git / 设置的明确资源请求。所有公开文档与客户端一起切换。验收：V17、V19。

### H：故障、性能与发布收口

- [ ] H01 — 跨进程故障验证。依赖：G06、F04。用临时库和真实子进程验证事务故障窗口、lease 生命周期、启动范围、外部副作用未知、不兼容版本拒绝；不能只 mock Result。验收：V04、V08、V09、V10、V16。
- [ ] H02 — 有界性能与慢消费者。依赖：H01。执行第 12 节负载矩阵，记录资源 / 延迟 / 长任务；逐项证明预算生效、无饥饿、无按 token 重发整树；禁止只看单浏览器顺畅。验收：V13、V17、V18。
- [ ] H03 — 全仓回归与依赖审查。依赖：H02。运行检查命令，删除不再需要的 crate feature / 旧测试 fixture；逐条审查 timers、状态来源、重复 ID / Phase / Manager。保留本任务无关工具与终端行为。验收：V01、V19。
- [ ] H04 — 最终文档与完成证据。依赖：H03。同步 DESIGN.md、COLLABORATION.md、MIGRATING.md、README.md、web/README.md 与用户可见 API；明确新格式、旧数据保留但不读取、锁只读、恢复 / Undo / 部分失败边界。每项任务链接实现与验证结果，不能将设计文字当成完成证据。验收：V01–V19。

### 后续功能，不混入本轮核心重构

- [ ] FUT01 — 用户账户与 Project 角色：以实际部署方式确定认证、授权、凭据归属与撤权推送；入口统一并不代表已经支持安全多租户。
- [ ] FUT02 — 远程 TUI：复用第 9 节协议与同一 reducer 语义，远端断开不关闭服务执行；不要求 TUI 接入浏览器组件实现。
- [ ] FUT03 — 定时任务与全局 Agent：持久触发身份、明确范围、deadline 调度、同输入事务；不创建永久驻留 Agent 或周期遍历会话。
- [ ] FUT04 — 协作看板：最小 TaskId / 状态 / revision / Agent 关联；业务状态与运行 Phase 分开，多人更新走版本冲突处理。

## 12. 验收与故障矩阵

### 12.1 行为场景

| 编号 | 必须证明的行为 |
| --- | --- |
| V01 | 只有一套 Session 身份 / 执行登记 / 持久权威；状态与错误穷尽匹配；重复 Phase / Manager / ID 别名已删；接口和文档一致 |
| V02 | 全新数据库建表、外键、唯一性、版本拒绝、分页索引、worker 队列上限 / 排空；同步 DB 不占 Tokio worker；旧目录完全未修改 |
| V03 | 两客户端同文本不同键得到不同 MessageId；同键同参重复 / 并发 / 重连只接受一次；异参冲突；回执优先于旧版本冲突，但不绕过当前权限；版本和序号超 JS 安全整数仍无损 |
| V04 | 输入 / 回执、步骤 / 消费、终态 / 用量原子；提交前后进程退出、IO 失败、caller 取消分别验证；外部工具已生效而 step 未提交不自动重跑；静态读不修复数据库 |
| V05 | 缓存容量 0 / 1 / 默认行为等价；并发冷消息只创建一个执行者；初始化失败可再试；淘汰 / 重取 lease 后 revision 校验；旧执行清理不删新条目；不驱逐活跃工具 / 预留 |
| V06 | 无执行 task 时可读取 / 订阅且不启动 MCP / 模型；首次基线与并发提交无缝；Idle → 新消息 → 执行 → Idle 观察不断；执行 / 缓存退出不结束订阅，解除全部观察不取消工作 |
| V07 | 新接受与执行退出同时发生不丢唤醒；cancel 只取消指定 TurnId 且 Pending 可继续；close 保留 Pending、停止整树；旧 submit 重试 / 重连不重启，新消息或显式 resume 才恢复 |
| V08 | 两进程同 root 只能一方写 / 执行；他方只读无事件不能输入；不同 root 不互相阻塞；旧 close generation 不影响后继运行；shutdown 时 worker 未完 lease 仍在；显式 close 后才可接管 |
| V09 | 同 ID Undo、指定有效后缀、空历史 NoChange、非有效目标 Conflict、忙 / Pending 拒绝；摘要污染消除、累计用量不减、旧输入不复活；旧 cursor 失效；显式 Fork 与 Undo 完全独立 |
| V10 | 标记四种组合、分别清除、默认过滤与默认项目语义；archive 不取消；discarded 关闭整树再成功；最终标记 / 归档事务失败报告实际执行已结束；清除不自动运行；历史保留 |
| V11 | 手动压缩、模型变化、后台子活动、消息消费对所有观察者一致；事实顺序与 state 屏障正确；大基线分块期间允许变更且不持长读事务；lag / Undo 失效后基线不混代 |
| V12 | JSON-RPC 初始化、协议版本、合法 / 非法 ID、标准错误、空 / 混合 batch、通知、未知 method / variant、大帧与并发限制；无 id 修改不执行；来源不可伪造，DTO 无密钥 / continuation；Rust 与 TS 同 fixture |
| V13 | 重复 / 旧 / 越界 ack，零窗口，大基线，溢出，迟到旧订阅包，一个订阅刷屏，控制队列满，无 ack，隐藏 / 冻结页面；预算有限、其他订阅能进展、执行不等待浏览器 |
| V14 | 两浏览器草稿独立；unknown 不清草稿；迟到 Undo 不覆盖新编辑；其他客户端 Undo 不改本地草稿；根 / 子切换不启动；归档 / 模型 / 历史同步；TUI / Web 业务结果相同 |
| V15 | 冷成员消息可唤醒，失效成员拒绝；父子投递权限、FIFO、wait / drain 通知注册顺序与预留语义不变；父等待不占锁 / 耗尽额度；来源与消费关联可查询；多目标部分成功有逐目标回执 |
| V16 | 新格式创建 / 重启 / 未知版本 / 只读权限 / 损坏注入；恢复范围外 Pending 不执行；进程退出后的 Interrupted 与已提交步骤一致；旧 JSONL 不读、不导入、不删除；不把恢复当工具重放 |
| V17 | 空闲 60 秒无会话状态探测请求；根 Idle / 子活动仍有推送；TUI tick 不读业务；observer / bridge / subscription 退出后释放；保留动画、退避、deadline 有具体用途 |
| V18 | 第 12.3 节全部负载：资源预算、延迟、CPU、RSS / heap、队列 / 在途字节、WAL 与浏览器长任务有数据；运行时长不导致无限增长，大历史不挤占控制通道 |
| V19 | workspace fmt / test / clippy 与 Web 格式 / 类型 / 单元 / 构建 / 浏览器套件通过；CLI 顺序、终端退出恢复、PTY / 文件 / Git / 设置无无关回归；无旧协议或双写生产路径 |

### 12.2 必测故障窗口

使用临时数据目录与子进程，绝不在用户真实会话上注入故障。精确设置 barrier / failpoint 控制交错，不用随机 sleep 充当并发正确性证明。

| 注入位置 | 期望结果 | 禁止结果 |
| --- | --- | --- |
| 接受 COMMIT 前失败 | 消息 / 回执均不存在，可用原键再提交 | UI 当成已接受、清掉未确认草稿 |
| 接受 COMMIT 后、发布 / 唤醒前退出 | 消息可查询，原键回执不变；明确恢复范围可处理 Pending | 第二次接受同输入、启动时执行所有历史 |
| step 与消费关联写入之间失败 | 同事务回滚；预留按收尾契约释放 | 孤立 step 或孤立消费记录 |
| 外部工具完成、step COMMIT 前退出 | 回合恢复为 Interrupted，说明效果可能已发生 | 自动重跑 / 宣称回滚文件系统 |
| 最终用量 COMMIT 后、发布前退出 | 查询得到唯一累计结果 | 恢复重复累计用量 |
| Undo 标记、摘要失效与回执之间失败 | 整体回滚 | 半撤回或使用污染摘要 |
| Undo COMMIT 后、失效通知前退出 | 新读使用新 history_revision，原键返回原结果 | 重复 Undo、使用旧有效历史 |
| close 收尾后、discarded COMMIT 前失败 | 执行 Idle，标记未完成，明确 PartialClose | 假报成功或静默补写标记 |
| 移除成员收尾后、归档事务失败 | 关系按已提交值展示，关闭结果明确 | 删除唯一历史 / 假报关系已归档 |
| 基线发送中 disconnect / overflow | 未完成基线作废，显式重建订阅 | 两代基线拼接、跳过中间事实 |
| 调用 future 被取消、DB worker 仍处理 | 工作有独立所有者，完成 / 失败结果可确认 | 提前释放 lease、后台写入无人收尾 |
| 执行检查无 Pending 与新提交交错 | 接受后必有执行者或明确暂停 / 初始化失败状态 | 已接受却永久丢唤醒 |

### 12.3 性能验证

使用确定性 fake provider / 工具，记录代码版本、OS、CPU、内存、release 构建和浏览器版本。诊断采样不是产品业务轮询；日志只保存匿名 ID、计数、长度和延迟，不保存用户内容、密钥或生成数据库。

| 负载 | 参数 |
| --- | --- |
| 空闲 | 1 / 100 / 1,000 个摘要，60 秒无输入；不开每卡片正文订阅 |
| 多 Agent | 100 个实例摘要、20 个并行输出源，每源 100 个 256-byte 增量 / 秒；只打开 1 / 4 个正文详情 |
| 多客户端 | 1 / 10 个客户端观察同一组实例，另有慢客户端；分别记录执行与接收性能 |
| 历史 | 10,000 回合，单步骤 / 工具结果 1 MiB；默认基线有限，正文按需取引用 |
| 慢消费者 | 消费速率 10%、不 ack 45 秒、隐藏 / 冻结再恢复；预算与暂停机制按规格生效 |
| 长时 | 连续输出、切换、分页 / 淘汰 30 分钟；缓存稳定、无遗留长事务导致 WAL 无界增长 |
| 缓存与冷加载 | 容量 0 / 1 / 默认，多项目并行初始化；统计加载次数、重复装配、热点复用和持锁时间 |

硬条件：第 9.3 节所有预算生效；事实不能静默丢失；概览输出不与所有 Agent token 总量成正比；取消 / 关闭不被零数据窗口永久阻塞。根锁 / 同会话短事务的正常等待必须与错误的跨项目全局阻塞区分。

参考目标：在固定 fixture、本机 release 且资源尚有余量时，控制请求被接受 p95 ≤ 200ms，提交事实到 reducer p95 ≤ 200ms；它不是工具结束时间保证。记录超过 50ms 的浏览器主线程任务。超目标需定位或给出有测量依据的预算调整，不能仅写“机器不同”。

### 12.4 最终检查

仓库根：

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

`web/`，依赖缺失时按锁文件先执行 `npm ci`：

```bash
npm run format:check
npm run typecheck
npm test
npm run build
npm run test:browser
npm run test:ui
npm run test:render
npm run test:panels
npm run test:workspace
npm run test:settings
npm run test:fonts
npm run test:theme
```

浏览器套件按 `web/README.md` 启动隔离 fixture，设置 `ASH_WEB_TEST_PROJECT`、`ASH_WEB_TEST_URL`，必要时设置 `ASH_WEB_BROWSER_PATH`。没有 fixture 导致无法执行不算通过。补充真实双客户端与新协议背压场景。

以下搜索只帮助审查，不能简单删除所有 timer：

```bash
rg -n 'setInterval|setTimeout|interval\(|try_iter|recv_timeout|sleep\(' crates web/src
rg -n 'EventSource|statusTimer|recoverStream|resume|ForkPlan|write_snapshot' crates web/src
rg -n 'JsonlSessionStore|WeakSession|ExecutionStatus|SubmissionId' crates web/src
```

旧运行类型 / 协议仅可在描述本次破坏性变更的文档中出现，不保留兼容实现。不要用宽泛 allow / ignore 绕过检查；已有无关失败须提供基线与本轮结果的区分证据。

### 12.5 完成证据

每项任务在 PR / 提交中记录：实现位置、对应 INV / V、执行的检查与结果、相关故障 / 并发证据、必要性能数据、限制；在本文件对应任务补链接再打勾。所有任务初始未完成。

本轮完成条件：A01–H04 的全部任务完成，DEC-UNDO 固定，V01–V19 有证据，规范与实现一致。FUT01–FUT04 明确后续，不将账户、远程 TUI、看板、定时任务宣称为已交付。

## 13. 审查依据与参考取舍

### 13.1 Ash 当前代码的具体问题

下列是审查时工作区事实，实施时重新定位；不是依据目标设计推测出来的问题。

| 位置 | 当前问题 / 必须保留的行为 |
| --- | --- |
| [Runtime](crates/ash-agent/src/runtime.rs)、[Session](crates/ash-agent/src/session.rs) | 常驻命令 actor / WeakSession 与可访问性绑定；close 当前已承诺保留队列，这个语义继续保留 |
| [App](crates/ash-app/src/app.rs) | roots 强持有 Session，environment 总锁跨 MCP 初始化，session 入口偏根会话；需统一运行登记与根 / 子读入口 |
| [协作控制](crates/ash-collab/src/control.rs) | RootState / 目录重复状态、成员删除日志需收敛；drain 已有先注册通知再检查的正确做法，应保留 |
| [JSONL 存储](crates/ash-agent/src/jsonl.rs) | 已有 durable accept、消费关联与步骤同时记录、去重及恢复语义；替换存储必须保留正确行为，不保留旧格式 |
| [SessionSnapshot](crates/ash-core/src/snapshot.rs) | 当前运行阶段与历史结果不能混为一体，删除镜像时不能丢失历史结果语义 |
| [Web 服务](crates/ash-web/src/lib.rs) | 会话 SSE 与周期观察；停止 / 重连语义、根 / 子观察需要统一 |
| [Web controller](web/src/controller.ts) | status / 子面板轮询、recoverStream 自动 resume、按文本识别 pending，无法可靠处理多客户端同内容 |
| [TUI](crates/ash-tui/src/app.rs) | lag 恢复应统一到原子 observe；updater / 状态 tick 改成事件桥接 |
| Session 手动压缩 / set_model | 历史与模型变更未完整通知全部观察者；不能只修发起端刷新 |

### 13.2 tmp 项目的可借鉴边界

参考的是本地 checkout，不将它们当作已证明的通用最佳实践，也不把当前单用户认证误称为完整多租户支持。

| 项目 / 本地版本 | 看过的实现 | 本方案取舍 |
| --- | --- | --- |
| OpenCode `5d9cd9b25` | [run coordinator](tmp/opencode/packages/core/src/session/run-coordinator.ts)、[location execution](tmp/opencode/packages/core/src/session/execution/local.ts)、[store](tmp/opencode/packages/core/src/session/store.ts)、[location services](tmp/opencode/packages/core/src/location-services.ts) | 借鉴持久身份与短期执行分开、合并 wake、按 location 装配环境；其环境 idle TTL 不等于每个 Agent 永久驻留 |
| Codex `ea27864f9` | [thread manager](tmp/codex/codex-rs/core/src/thread_manager.rs)、[residency](tmp/codex/codex-rs/core/src/agent/control/residency.rs)、[thread observation](tmp/codex/codex-rs/app-server/src/thread_state.rs) | 借鉴活跃执行不可任意回收、观察连接单独管理；其 V2 子 Agent 回收策略不能概括成所有线程无状态 |
| Pi `1cedd3272` | [durable session](tmp/pi/packages/durable/src/session/session.ts)、[durable README](tmp/pi/packages/durable/README.md)、[session router](tmp/pi/packages/server/src/session-router.ts)、[server README](tmp/pi/packages/server/README.md) | 借鉴统一变更顺序、commit 后发布、并发打开合并；实验模块的完整 durable workflow / checkpoint 不引入，实验传输不代表已有多用户权限 |
| Kimi `eec9bbd94` | [session lifecycle](tmp/kimi-code/packages/agent-core-v2/src/workspace/sessionLifecycle/sessionLifecycleService.ts)、[event broadcaster](tmp/kimi-code/packages/kap-server/src/transport/ws/v1/sessionEventBroadcaster.ts) | 借鉴持久索引后按需 materialize、并发 resume 去重、观察广播；不增加完整网络日志或第二套 Session 身份 |

协议与数据库依据：[JSON-RPC 2.0](https://www.jsonrpc.org/specification)、[WebSocket API](https://developer.mozilla.org/en-US/docs/Web/API/WebSocket)、[SQLite 原子提交](https://www.sqlite.org/atomiccommit.html)、[WAL](https://www.sqlite.org/wal.html)、[synchronous](https://www.sqlite.org/pragma.html#pragma_synchronous)。JSON-RPC 只统一请求 / 响应信封，订阅、ack、重同步仍是 Ash 的明确应用契约；SQLite 事务不保证外部工具 exactly-once。

本文件是规划结果；本轮未实现运行时重构，未转换或删除现有会话。文档结构 / 引用检查与现有代码测试都不能作为未来架构已经正确实现的证据。

本轮文档检查通过：33 项实施任务的编号与依赖无环，12 条不变量、19 组验收引用完整，本地链接存在，Markdown 表格 / 代码块结构有效，列出的 npm scripts 与当前 package.json 一致。未为这次文档修改运行 Rust / Web 测试。
