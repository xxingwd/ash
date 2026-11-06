> 历史方案保留供追溯。当前实现以 todo14.md 为准；其中执行级文件快照、总 diff、旧协议及自动 Agent 概览注入已退役，不能据此恢复旧运行链路。第 6.3 节的 Edit 整轮锚点方案已由 DESIGN.md 的保留前缀契约取代。

# 统一输入与协作：架构设计及实施清单

审查日期：2026-11-02。本文以当前工作区代码为准，包括尚未提交的修改，不以 HEAD 为基准。
实施前基线为 SQLite schema 13 / Web 协议 v6；本次切换为 schema 14 / 协议 v7。
P0–P6 已落地并完成下面记录的自动化验收。未迁移真实数据库，未部署或重启现有服务。
上述为实现验收时的状态；后续经用户授权已完成真实库迁移，见文末记录。
原始问题没有可读取的交互日志，本次按明确的失败现象构造可控制模型与临时数据库夹具，不把推测写成历史事实。

## 1. 设计结论

保留现有 Message / Part / Branch、单 Runtime、SQLite worker 和候选状态 → 确认 → 安装状态的链路。
Stage / Commit 是否合并属于有验证条件的结构整理，见 3.4；不把通道形式当作业务契约。
把「输入接收」从协作工具返回值中提出来，成为执行循环的通用能力。
协作工具只负责创建、投递、等待和控制；具体消息统一通过独立的接收记录进入模型上下文。

只保留两种投递方式：

| 方式 | 目标空闲 | 目标执行中 | 典型来源 |
| --- | --- | --- | --- |
| Active，主动输入 | 启用调度，开始执行 | 下一个安全边界接收 | 用户发送、spawn 首条任务、followup_task |
| Passive，被动输入 | 持久保留，不启动执行 | 下一个安全边界接收 | send_message、子执行完成通知 |

安全边界指模型请求前，以及正常完成前的收口检查。已有工具调用及其结果必须先闭合；
普通消息不取消正在进行的模型请求或普通工具；wait_agent 可因输入就绪正常结束，见第 5 节。
本次不增加流式抢占机制。
取消、错误、截断、显式 Yield 等终止路径不因为新消息而隐式重试；未消费的消息继续保留。

自然结束后才到达的被动消息，等待下次主动输入；主 Agent 想继续等结果，就调用 wait_agent。
Stop 和恢复后的暂停不会被被动消息解除。主动发送或显式 Resume 按既有规则恢复调度。
Resume 允许处理已有输入，包括只有被动消息的情况；这是一次明确的用户操作，不能由后台回调代行。

ContextUpdate 仍是有身份、有覆盖规则的状态更新：空闲时不启动，执行时在既有 prepare 边界刷新。
它和被动输入具有相同的“不唤醒”特征，但不变成待消费消息，不经过邮箱，不能被读一次就清除。

### 1.1 简化目标与统一数据流

本次同时整理输入处理、确认流程、历史投影和 Runtime 状态归属。判断标准是减少特殊路径、
重复状态和跨层解释，而非减少类型数量或统一所有领域差异。不新增 crate 或通用处理框架。

```text
用户操作 / 协作工具 / 宿主通知
    → Runtime 校验来源、权限与目标
    → Store 事务入队 → 发布事实，按投递方式更新调度
    → 执行边界预留有界输入
    → 构造包含有效 Context 的候选状态，校验预算并按需压缩
    → 事务确认 Received、Parts 与用量
    → 安装已验证状态 → 请求模型
```

- 一个事实有一个权威来源：输入 Message 保存正文，Received 保存接收位置，Scheduler 保存调度授权。
- 一个执行拥有自己的接收阶段和未确认批次；生命周期结束统一清理，不靠多个全局集合拼装状态。
- 各种内容分别准备，共用具体的确认路径；不引入回调流水线、通用事务框架或第二套确认机制。
- 实时追加与重启重放共用历史解释规则；公开读模型与模型上下文保留各自用途和预算。
- 首输入作为历史锚点、后续输入作为 Received 引用是必要的结构差异；内容转换和来源包装统一。

用户发送、spawn、followup、普通消息和完成通知复用事务内入队核心；可信来源构造与权限入口各自明确。
完成通知仍在子执行终态事务内入队，不为复用公开发送 API 而拆成第二次事务。

## 2. 代码审查发现

以下是当前实现的约束或与新目标的差距。当前 sync/async 行为有既有契约，不能把所有差距都称为现有 bug。

| 位置 | 当前事实 | 改造必须解决的问题 |
| --- | --- | --- |
| `ash-core/src/context.rs`、`ash-app/src/collaboration.rs` | ReplyMode 为 none/sync/async；工具投递、等待、结果预留互相耦合 | 改为工具各司其职，删除 ReplyMode |
| `ash-core/src/domain.rs`、`tool.rs` | ReceivedInput 是 ToolOutput.messages 内的完整输入副本 | 通用接收不应依附某个工具，也不应再次保存正文 |
| `ash-core/src/message.rs` | consume 要求 agent source 和工具 Part 引用 | 用户、Agent、以后宿主输入都应能由独立接收 Part 确认 |
| `ash-agent/src/engine.rs::run_loop` | 只准备 Context、调用模型、执行工具；没有通用输入接收 | 新增明确的模型请求前接收及正常结束握手 |
| `ash-app/src/runtime.rs::send_input` | 新输入入库后统一 enable | 主动与被动必须有不同的唤醒行为 |
| `storage/messages.rs::claim_head` | 只取队首，一个输入认领一个 assistant Message | 被动队首不能自行启动；轮中输入不应再各自启动一次执行 |
| `runtime.rs::commit`、`storage/messages.rs::confirm_batch` | 工具确认与预留输入消费同事务，方向正确，但仅限工具 | 保留事务保证，替换消费载体及校验条件 |
| `storage/requests.rs::finish_in` | 通过 execution.parent_id 查唯一请求并回送结果 | 同一执行可接收多条输入后，不能继续“一条请求对应一个执行结果” |
| `collaboration.rs::settle_waits` | sync 等待失效会取消对应子请求 | 新 wait_agent 取消只结束等待，不取消子执行 |
| `collaboration.rs::publish_request_notifications` | settle 扫描结果队列，借助 notified 集合发布并可能启用父会话 | 改为事务返回新增事实后发布；完成通知不启用调度 |
| `runtime.rs::completed` | 引擎 task 返回后收尾；没有输入接收关闭握手 | 单纯“结束前查一下队列”仍会漏掉检查和结束之间的输入 |
| `runtime.rs` 的执行容量与 waits | 等待父执行不占可运行执行额度，有总量限制 | 删除 sync 时必须保留等待让出容量，否则父全在等、子无法启动 |
| `copy.rs`、`storage/images.rs`、`tool_result.rs` | 显式处理嵌套 ReceivedInput 及图片 | 新接收引用必须贯穿 Copy、重放、图片、预算；不能只改运行路径 |
| 三个模型适配器 | Item::Context 已能切开 assistant 输出，按顺序插入输入 | 复用已有编码结构，补充普通输入 Item，保持 tool call/result 合法顺序 |
| `ash-app/src/read_model.rs`、Web DTO | 已有有界摘要、分页、按需读取完整工具内容 | 新消息不能重新把大正文和图片塞回 Session 快照 |
| Web tool preview、agent-status | waiting_for_agent 来自旧同步工具 | 切换到显式 wait_agent，投递成功与工作完成分别显示 |
| `ash-cli/src/modes.rs`、Runtime drain | 依赖调度启用状态判断完成 | 待处理被动消息不能使 CLI 永远等待或隐式重开主执行 |
| `docs/context-updates.md` | 仍写 schema 10 / 协议 v2 | 更新为当前文档引用，避免多份“当前版本”漂移 |
| `runtime.rs::commit` | Store 成功后仍有可失败的内存确认、读取与发布准备 | 提交前验证 Runtime 候选状态，事务返回必要事实；提交成功不能被展示失败重新解释为未提交 |
| `ash-app/src/context.rs`、`engine.rs` | 历史恢复与执行内追加分别处理 baseline、Items 和 continuation | 共享纯投影规则，验证两条路径的模型上下文等价 |
| `Scheduler` 的 enabled / activated | 启用状态、唤醒资格与队列调度相关 | 显式封装主动输入与 Resume 授权，避免继续叠加布尔值和集合 |
| `storage/requests.rs::cancel_agent_request`、`delete_targets_in` | 尚无执行的旧请求也会生成取消通知 | 为合法历史取消事实提供表示与迁移路径，不能伪造执行身份 |

另外，最初看到的总 diff 是共享工作目录的执行期间净变化，不是 Agent 独占文件归属。
本方案不把协作调度改造误当作文件归属或工作目录隔离方案，也不把未证实的取消来源写成确定结论。

## 3. Rust 类型与事实模型

### 3.1 把投递方式、来源、消费状态分开

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    Active,
    Passive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputOrigin {
    User,
    Agent { source: MessageRef },
    AgentFinished {
        execution: MessageRef,
        result: MessageResult,
    },
    // 仅保留旧请求在执行前取消的历史事实，新协作工具不创建此来源。
    RequestCancelled { request: MessageRef },
}
```

这是语义草图，落地时沿用仓库现有 derive 和序列化约定。AgentFinished 由可信宿主构造，
不接受模型指定 execution、result 或返回目标。以后有实际宿主通知时，为具体事实增加枚举分支，
例如 HostNotice；本次不预建空的通知框架、任意字符串 producer 或插件注册表。

RequestCancelled 表示旧系统排队撤回、执行前删除目标产生的取消通知，固定 Passive，状态固定为取消。
它只由迁移、历史读取和 Copy 保留，不恢复旧请求路由或取消 API，也不把 request 冒充 assistant 执行。
旧来源已删除时允许保留历史 MessageRef；来源引用不赋予控制权，不要求来源实体仍存在。

MessageState 的输入分支统一持有 order、mode、origin、delivery，建议由 User 改名 Input，
避免把所有通知在领域上称为用户发言。模型协议需要的 user role 由协议层映射，不代表真实作者。
移除输入来源的重复表示：现有 Message.source 归并到 InputOrigin；关联 reply_to 保留，只表达引用。
可索引的 SQL 来源列是投影，不是第二份独立可修改的事实。

来源不推导投递方式：Agent 普通消息也可能由 followup_task 主动投递。
“通知来源”“Passive”“Queued”分别描述谁发的、能否唤醒、是否消费，不能合成一个枚举或三个布尔值。
通过私有字段和按用途命名的构造函数限制写入口：完成通知固定为 Passive，Agent 来源取自 ToolContext，
用户来源只能由公开用户发送入口构造；读取端用穷尽 match 校验，禁止 serde 默认值掩盖旧字段缺失。

### 3.2 独立接收 Part，正文只存一份

新增领域 Part：`PartBody::Received { input_ids: Vec<MessageId> }`。
它引用接收会话本地、已经持久化的输入；同一 Part 内按 QueueOrder 严格递增，不为空、不重复。
构造和校验集中在一个函数；不为此引入跨项目通用 NonEmpty 容器。

接收 Part 保存消费位置，原输入的 Part 保存正文和图片。模型投影时批量解析本地引用，
生成 `Item::Input(Arc<Input>)`；必要的可信来源包装由一个纯函数生成，不能靠解析正文 XML 判断来源。
用于构造 State 的已解析批次与待确认 Part 必须一致，禁止确认后再次读取出不同内容。

Delivery 保留现有 Queued / Claimed / Consumed / Withdrawn：

- Claimed：作为本次执行首输入，沿用现有历史主链锚点。
- Consumed：由本次执行的 Received Part 引用，进入执行内的精确位置。
- Queued：还未被确认接收；单纯查询、通知或 wait 返回都不会改变它。
- Withdrawn：用户主动撤回尚未接收的本人输入；Agent 控制不再伪装成精确请求撤回。

既有首输入仍沿主链重放；后续输入通过 Received 重放。不要把所有 Message 全部换成新事件日志。
Core 的 Part → Item 投影保持纯函数：App 先解析引用，传入解析值；Core 不访问 Store。
使用明确的已解析批次类型承载引用及内容，避免同位置的两个裸 Vec 依赖调用方维护对应关系。

### 3.3 Core、Agent、App 的边界

| 层 | 唯一职责 |
| --- | --- |
| ash-core | 输入方式、可信来源、Delivery、Received Part、模型 Input Item 及纯校验/转换 |
| ash-agent | 在安全边界请求输入；构造候选 State；经现有 Committer 确认后替换 State |
| ash-app Runtime | 串行校验执行身份、权限、当前分支、Stop 状态；授予输入批次；调度及终止握手 |
| ash-app Store | 同事务保存 Part、消费关系、用量；完成执行及完成通知；批量重放读取 |
| ash-protocol | Input/Context/assistant/tool 的有序 provider 编码 |
| ash-web / CLI | 展示事实、发起明确操作；不决定哪些消息唤醒或被消费 |

沿用 EngineEvent + oneshot 添加窄的 Inbox 请求，不增加 Core 运行时 trait。
Inbox 请求只描述“模型请求前取输入”和“正常结束前取输入或关闭接收”，不携带任意回调。
批次预留由 Runtime 内对应的 ActiveExecution 持有，绑定 execution MessageId；引擎不能自行消费 SQLite 队列。
本次不增加额外 watch 通道：Runtime 已能在新输入入队后结算 wait_agent；边界请求直接读取持久事实。

候选状态先验证，Commit 成功后以不可失败的赋值替换本地 State。
接收确认事务、内存替换和对外发布继续使用既有一条路径，不建立第二套确认机制。

### 3.4 Runtime 所有权与确认边界

| 所有者 | 状态与职责 |
| --- | --- |
| Runtime | 串行协调命令、执行事件、事务结果与停止屏障 |
| Scheduler | 调度授权、可运行判断、公平顺序和唤醒；不保存第二份输入队列 |
| ActiveExecution | 当前执行身份、取消、临时 Parts、接收阶段、未确认输入批次 |
| 等待模块 | waiter 登记、期限、唤醒与取消；关联来源执行和工具 Part |
| 观察模块 | 订阅、读取范围、增量合并与发布，不修改执行或调度事实 |
| Store | 持久校验、事务写入、批量读取与事务结果 |

保持单 Runtime；以上为内部职责边界，不各自运行 actor。先封装状态归属，再按职责拆文件。
等待模块可由简单类型和函数组成，不预建 WaitManager。确有查询需要时可增加派生索引，
但执行预留的权威状态只保存一份，释放由同一生命周期入口完成。

Engine 与 Runtime 都在 Store 提交前完成各自候选状态的验证。Store 返回本次确认必需的事实，
避免提交后逐条重读输入来拼发布内容；提交成功后安装内存状态不得再进行可失败的领域转换。
发布失败按观察链路失效/重建处理，不能让已持久成功的操作变成“未提交”或重新消费输入。
进程在提交后退出仍使用持久历史恢复，不承诺跨进程内存安装与 SQLite 的原子性。

评估 Stage 是否有独立的流式展示、背压或资源交接职责：若只负责为紧随其后的 Commit 暂存同一批次，
可合并为携带不可变批次的单个 Commit 请求；否则保留并封装在 Committer 内。
无论选哪种形式，都保留暂存展示与持久确认的区别、通道字节上限和停止/失败语义。

### 3.5 投影与命名

App 读取历史并批量解析引用；共享的纯投影逻辑解释输入、Part、ContextBaseline、Summary 和 continuation。
实时追加与重启重放复用这些规则，Agent 保留执行及候选状态职责，Protocol 只做 provider 编码。
不把数据库访问搬进 Core，也不把公开读模型强行改成完整领域对象。

| 名称 | 约定 |
| --- | --- |
| Message / Part / Branch / Runtime / Store / Scheduler | 保留，避免无收益的全仓重命名 |
| MessageState::User | 改为 Input；真实来源与 provider role 分离 |
| InputMode / InputOrigin / Received | 保留；Received 的身份列表命名 input_ids |
| Active | 改为 ActiveExecution，明确生命周期归属 |
| engine::Context / Compaction | 分别使用 ExecutionContext / CompactionPlan，区分模型上下文与压缩计划 |
| Outcome / MessageResult | 执行返回值用 ExecutionOutcome；MessageResult 保留为持久终态，不再增加同义 Result 类型 |
| agent_id / agent_ids | 保留模型工具表面的名称，值直接使用 SessionId，不新增 AgentId 或映射表 |
| Input::user | 普通文本构造优先使用已有 From；不要暗示 Agent/宿主正文来自用户 |
| Item | 模型模块内保留；不为了统一前缀机械改名 |

新增模块按职责命名，例如 input、projection；不扩充笼统的 domain/utils，也不为了目录对称增加空包装。

## 4. 调度与竞态的最终规则

### 4.1 开始与接收

1. 入队在 SQLite 确认后返回；相同身份、相同内容幂等，相同身份改变参数为 Conflict。
2. 主动输入启用调度；被动输入仅发布持久事实并唤醒相关等待者，不 enable。
3. 空闲启动要求存在主动输入，或者本次显式 Resume 已授权处理积压输入。
4. 启动时按 FIFO 取首条可接收输入作历史锚点，可先处理排在主动输入前面的被动消息。
   存在主动输入的启动授权和首条认领必须在同一 Store 事务中核实，不靠有竞态的 count 再 claim。
5. 同一执行后续按 QueueOrder 接收当前分支的积压输入；用户执行中发送也复用这个入口。
6. 一条输入只有一个确认消费位置；已经进入当前执行的主动输入不再启动第二次执行。
7. 批次受数量、字节、模型上下文预算约束；保持顺序，不静默截断正文、不跳过超限项。
   单条合法输入也可能让当前上下文超限，优先走现有压缩；仍失败则显式报错并保留未确认输入。
   此保证适用于轮中尚未确认的批次；首输入已在 claim 事务成为历史锚点，启动失败时保留该历史事实，
   封存失败执行，不把首输入退回队列。两者的模型内容预算规则相同，持久生命周期不同。
8. 一个边界使用有界批次和固定的队列水位，不持续追赶新到消息；避免消息流饿死模型请求。
   未装入的更高水位输入保留，后续边界继续处理。

启动授权不要求每个有界批次都包含主动输入，但不得消耗授权后丢下尚未处理的主动输入：
执行自然结束时仍存在主动输入就必须接收并继续，或者明确让它启动后续执行。
被动积压本身不制造无限新执行；只有原主动授权或显式 Resume 的执行可以接收它。

现有队列的撤回、修改草稿操作只对未预留的 Queued 输入有效；预留期间返回 Busy/Conflict，
不能让提交前已校验的内容被修改。预留不是第三种持久投递状态，失败或取消后释放。

调度授权和队列中是否有可运行工作分别判断，由 Scheduler 封装；不向调用方暴露需要自行组合的
enabled / activated / resume 等布尔值。普通主动授权只允许存在 Active 时启动；显式 Resume
授权允许处理当前所选分支的 Passive 积压。两者在队列耗尽后结束，后到 Passive 不继承授权。
Stop、失败/中断、切分支和重启清除相应授权；真正的新 Active 或显式 Resume 才重新授权。
暂停期间到达的 Passive 只入库；Stop 屏障存续期间的新 Active 也不能越过屏障启动。
dispatch、Session 派生状态和 CLI drain 使用相同的可运行判断；queued 数量只表示队列事实。

### 4.2 正常结束必须由 Runtime 关闭接收

不能用“引擎最后查一次队列”代替协议。设计两个明确的执行接收阶段：Open / Closing，
由 Runtime 所有，绑定 execution MessageId。无需为整个 Runtime 再建一个大状态机框架。

引擎正常 EndTurn 后请求 Finish：

- 若有可接收的输入，返回批次；引擎确认 Received，再继续模型循环。
- 若没有，由 Runtime 串行把当前执行标为 Closing，再允许引擎返回。
- Closing 后到达的主动输入进入后续执行；被动输入留待下次。禁止向 Closing/Finished 执行补 Part。
- 关闭后仍允许提交已经授予的同执行批次吗？不允许：Finish 只在无未决预留/提交时授予关闭。
- Stop、模型失败、task panic 等终止直接关闭本执行，释放未确认批次；不会重新进入模型循环。

新输入入队和 Finish 请求都由同一 Runtime 串行处理，因此存在清楚的先后边界。
完成状态落库较晚、文件 diff 收集较慢，都不改变这条接收边界。Closing 不是持久化的工作任务。
重启看到 Running 仍按既有规则封存为 Interrupted，不恢复旧接收器。

### 4.3 确认与故障窗口

一次接收：查询/预留 → 解析并生成候选 State → 有效 Context 与预算校验/必要压缩 → Commit → 安装 State。
Stage 若保留，只是 Committer 内的资源交接步骤。详细模型请求准备顺序见 6.2。
Commit 同事务验证并保存 Received、输入消费关系、用量；核对会话、分支、执行、顺序和预留身份。

- 提交前取消或失败：不消费输入，释放预留。
- 提交后进程崩溃或回执丢失：消费事实已经存在，重放 Received，不再投递第二次。
- Commit 成功后 Engine 与 Runtime 都只安装已验证状态；观察发布失败不改变提交结论。
- 新输入、撤回、切分支、删除与旧批次提交碰撞：由执行/分支身份拒绝旧操作，不重新解释目标。
- 已确认输入进入失败执行后保留历史事实，不退回 Queued，也不承诺模型或外部工具恰好执行一次。

## 5. 协作工具最终表面

| 工具 | 参数重点 | 语义 |
| --- | --- | --- |
| spawn_agent | message 必填、profile 可选 | 同事务创建直属子与首条 Active 输入；立即返回宿主生成的身份 |
| send_message | agent_id、message | Passive 投递；返回已入库身份，不等待执行、不返回报告正文 |
| followup_task | agent_id、message | Active 投递；空闲启动，忙时在安全边界接收，不隐式中断 |
| wait_agent | agent_ids 可选、timeout 可选 | 等待相关消息或状态变化；立即检查已有事实；仅返回变化元数据 |
| list_agents | 无或现有必要范围参数 | 读取自己、父和直属子的状态；无调度副作用 |
| interrupt_agent | agent_id | 根对直属子执行 Stop 并等收尾，保留历史及排队输入 |

spawn 首条任务必填，去掉“创建空 Agent 再补一次发送”的主路径；子会话持续存在，可多次 followup。
保持当前只允许根创建直属子，不借这次改造扩展任意嵌套子树。
发送与读取沿用父/直属子授权范围，不因 list 展示或历史引用扩大权限。
子可发消息给父；为了避免相互启动的循环，本次 followup_task 仅允许根发给直属子。
interrupt_agent 同样仅允许根控制直属子；子不能借一个消息工具中断父。

wait_agent 只等待，不投递任务、不消费正文、不取消子、不自动 Resume 目标。
等待者登记与首次检查在 Runtime 内完成，避免丢唤醒。明确采用当前状态检查，不新增持久观察游标：

- 显式 agent_ids 固定本次目标范围；已终止且没有待运行 Active 的目标立即返回状态。
  历史 last_result 不能覆盖正在执行或排队的 followup；工具返回不等于该 Agent 今后不会再运行。
- 省略 agent_ids 时，在登记时选取当前有执行或待运行 Active 的直属子，不随之后创建的子扩展。
  没有目标且没有本地待接收输入时返回 no_targets；不订阅历史上全部已完成的子。
- 返回元数据必须说明哪些目标终止、哪些仍在执行/排队/暂停。重复显式等待同一个终态仍立即返回；
  提示词和示例要求下一次只等剩余目标，或省略参数重新选取，不循环等待原完整列表。
- 暂停且无法自行推进的目标返回 paused，而不伪装成完成；非法/已删除的显式目标返回明确结果。
- 来源执行所在分支一旦有可接收输入，就以 input_available 正常结束该执行的**所有** wait，
  不受各 waiter 的 agent_ids 过滤。登记时已有输入也遵守此规则；既包括用户输入，也包括 Agent 提问和通知。

所有 wait 正常结束后先闭合工具结果，再统一接收正文；普通工具继续按既有取消/超时规则运行。
例如并行 wait(A)、wait(B) 时，A 的提问必须使两者都返回，不能因 B 尚未完成阻止父执行回答 A。
同一工具批次中稍后登记的 wait 也会看到尚未消费的输入，不能重新进入等待。
工具输出只含触发原因、Agent/执行/消息身份、状态；报告正文由紧随其后的统一接收进入一次。
超时是正常等待结果；取消 wait 只移除这个 waiter。所有等待绑定来源 execution 和 tool Part。
等待不持有模型、普通工具 permit，并延续现有“等待执行让出可运行容量 + 等待总量上限”。
用一个 Runtime 定时分支驱动最早到期时间，不为每次等待创建常驻轮询任务。

工具参数使用独立的 Deserialize + JsonSchema 结构和穷尽匹配的内部工具枚举；
以同一类型生成 schema 和解析参数，去掉未知工具落入默认删除/查询分支的字符串分派。
profile 省略即默认，显式值只接受已知 Profile；schema 暴露真实选项。非法空 UUID 仍报错，
不要用吞错或“所有空字符串都视为 None”替代清楚的工具契约。

消息身份从可信调用 PartId 确定性导出；同一次调用重试不重复提交。创建幂等继续保留 agent_creations。
删除模型传 request_id、reply_mode 及精确请求取消；调用方应使用宿主返回的 agent_id。
不同工具调用表示不同发送，不承诺把两次独立模型决策自动识别成同一条业务消息。
删除工具仍保留在 App/UI 的显式会话管理操作中，不暴露给模型作为常规协作工具。
公开读请求已有的 request_id / CancelRead 是另一种身份，用于取消按需读取，必须保留；
清理旧协作字段应按类型和调用路径实施，不能全仓机械删除同名字段。

## 6. 完成通知与 Context

### 6.1 按执行回送一次

每个普通子执行终态生成一条父会话 Passive 完成通知，以子 assistant MessageId 标识执行。
一条执行接收五条消息，仍只有一份完成结果；普通消息、接收 Part 和 wait 本身不产生应答任务。
压缩不是普通子执行，不生成协作完成通知。
提示词规定最终报告直接作为子执行最终输出，由宿主回送；send_message 用于中途进度、提问和协调。
若模型主动发送报告后又输出同一报告，那仍是两次明确表达；不增加正文相似度去重或隐式吞消息。
保证的是每个完成事实只投递/接收一次，而不是猜测两段相似文本是否代表同一业务含义。

终态与完成通知在同一事务写入；通知 ID 从执行身份与固定用途确定性导出，并受唯一约束保护。
失败、取消、中断也有类型化状态；正文只带最终结果及必要的结构化附件，不拷贝完整工具日志。
超预算时使用明确的有界结果预览和可读取的执行引用，不得让通知过大导致子执行永远无法收尾。
目标仍存在时，引用用于按需读取；本地已投递的正文/附件在源删除后仍可读。

沿用当前分支语义：通知绑定**完成事务发生时父会话的所选分支**，来源始终保留真实子执行身份。
已经入队的通知不随后续切分支移动。Fork 不复制待处理队列；本次不引入跨分支共享邮箱。
父已删除时正常封存子执行，不创建悬空投递。旧通知不因重启或重连再次发布为新投递。

去掉 agent_requests 的运行时“请求 → 结果模式”职责。所需身份、来源与完成关联由 Message 事实表达，
执行 → 通知幂等不再需要一个独立任务表；保留 agent_creations 的创建幂等用途。
迁移后删除旧 agent_requests 表及运行时代码，不长期保留一套历史专用协作实现。

### 6.2 Context 保留原有语义

保留 Instructions / SkillCatalog / ActiveSkill / McpCatalog / Agents 等所有者边界，
以及 ContextBaseline、EffectiveContext、去重、规范化、工具集合变更校验。
Start、ModelRequest、ToolBatch 的既有准备语义不合并成一次模糊的“收通知”。
工具调用已提出时，指令变化如何关闭未执行调用，继续由现有准备逻辑处理。

模型请求前顺序固定：预留有界输入 → observe/prepare 有效 Context 的候选值 → 构造候选模型请求
→ 校验预算/必要压缩 → 确认候选 Context 与 Received → 安装状态 → 请求模型。
候选模型请求使用候选工具集合、来源包装与图片计算预算，不能用旧 State 的工具定义或粗略正文长度准入。
候选 Parts 保留“Received → 本次 Context 更新”的投影顺序；观察 Context 与确认 Context 是不同步骤。

必要压缩只覆盖已确认历史，不把预留输入或未确认 Context 写进摘要和 baseline。压缩成功并确认后，
基于压缩后的已确认状态重新构造输入/Context 候选；压缩失败或候选仍超限则释放输入预留并显式失败。
已经成功确认的压缩保留，但失败的输入批次仍为 Queued。不得先确认 Received 再用预算失败作补偿撤销。
模型请求自身在提交后失败属于执行失败，已确认输入保持历史事实；不与提交前预算拒绝混淆。
接收逻辑不能藏在“extensions 非空才执行”的 prepare 分支，否则无扩展 Agent 永远接收不到消息。
Context 变化无需成为每个会话常驻的订阅任务；空闲会话下次执行重新准备即可。
Agents Context 只放身份和精简状态，不承载报告正文，不把查看状态当作消费确认。

### 6.3 多输入执行的历史操作

继续以完整 Message 为分支边界，不新增 Part 分支或输入时刻快照。

- Fork 在选定的完整 Message 之后共享历史，包括其中 Received 指向的不可变输入；不复制待处理队列。
- Regenerate 仍在执行首输入之前创建分支，只重新入队首输入并生成新身份。
  原执行轮中接收的其他输入不自动重新投递；否则会重放用户已经处理过的要求和旧 Agent 完成通知。
  对多输入执行，API 文档及操作说明必须明确“重新执行首输入”，不能宣称复现整个原执行。
- Edit 首输入沿用原规则。Edit 轮中消费的本人输入时，在消费执行的首输入之前创建分支，
  返回所编辑输入的完整内容作为草稿；原执行的首输入、输出和其他轮中输入都不进入新分支后缀。
  Agent 消息及宿主通知不作为可编辑的本人输入；跨到其他分支消费的输入不能借当前路径编辑。
- Regenerate/Edit 都不修改原输入或旧消费事实；新执行重新产生的协作工具调用使用新 PartId，
  可能创建新子或再次投递，不能以旧调用身份抑制新决策，也不回滚已经发生的外部效果。

这些规则需在 P0 写成具体 A → 执行 → 接收 B → 输出的输入/输出示例，并贯穿 App、协议和操作可用性。

## 7. 分阶段 TODO

以下按职责记录本次实施结果；勾选表示代码或契约已落地，行为验收证据见第 10 节。
准备性重构与行为切换分开，
遵循现有 Rust 与 refactoring 技能的原则；不靠临时双栈与长期 feature flag 维持两种协作模型。
新增枚举/字段及其穷尽匹配、删除旧字段的所有消费者，需要在同一个跨层切换提交内完成，
不能机械地先提交一个无法编译的 Core。迁移准备、纯函数抽取和回归夹具可以提前独立提交。

### P0：冻结契约和回归证据

- [x] 更新 COLLABORATION.md，固定两种投递、六个工具、wait、Stop、Resume、完成通知、分支规则。
- [x] 更新 DESIGN.md 的输入事实、执行边界、确认和恢复约束，明确没有常驻 Session actor。
- [x] 按已知失败现象制作确定性的离线回归场景（不使用真实会话库）：重复报告、空参数、主结束后报告、Stop 后迟到消息。
- [x] 写出工具参数与返回 JSON 示例，严格区别投递成功、目标状态、执行完成和业务成功。
- [x] 固定 wait 默认目标、当前状态检查、剩余目标示例、timeout 的单位/默认值/上下限，以及所有 wait 的 input_available 返回。
- [x] 固定多输入执行的 Regenerate/Edit 契约，示例包含首输入 A、轮中输入 B、分支边界和外部投递行为。
- [x] 准备合法旧取消通知、来源删除和 Copy 历史的迁移夹具；核实可用元数据，不能将合法旧数据一律视为损坏。
- [x] 确认本次切换版本；当前基线若未变化则 schema 14 / 协议 v7，禁止覆盖并行开发占用的版本。

### P0.1：准备性重构

- [x] 按 3.4 封装执行、Scheduler、等待与观察状态；先改变所有权和调用边界，再拆文件，不新增 actor 或管理框架。
- [x] 将当前 Active 明确为 ActiveExecution；后续接收阶段和预留批次归该执行所有，辅助索引不保存第二份权威状态。
- [x] 抽取已有实时追加与历史重放的共同纯投影规则，保留各自 IO 边界；建立等价行为测试作为切换安全网。
- [x] 为 Runtime 提交路径准备候选内存状态与具体事务返回值，减少提交后可失败的领域转换和逐条重读。
- [x] 核实 Stage 的展示、背压和资源交接职责；只有确认没有独立语义时才合并 Commit，并验证暂停、取消及字节上限。
- [x] 按 3.5 做有意义的命名整理；不新增 AgentId、通用 Repository、事件总线或可配置事务流水线。

准备性重构保持现有行为，协作语义变化在后续跨层切换实施；阶段按职责划分，不要求逐项产生独立提交。

### P1：Core 与模型上下文

- [x] 在 core 中增加 InputMode、InputOrigin；把输入元数据纳入 MessageState::Input，删除重复 source 表示。
- [x] 用 RequestCancelled 保留旧无执行取消事实；新工具无该来源的构造入口，历史读取和 Copy 可保留。
- [x] 保留 Input 为纯模型内容，不把调度、权限、sender 或数据库身份混入 Content。
- [x] 新增 Received Part、已解析输入批次和 Item::Input；穷尽更新所有 match、序列化和校验。
- [x] 改造 consume：校验真实 Received 引用，而非 source.is_some 或 Tool Part；用户输入同样适用。
- [x] 明确 Claimed 与 Consumed 各自唯一历史位置；首输入与轮中输入不会重复进入 ModelContext。
- [x] 移除 ReplyMode 和 ToolOutput.messages；ReceivedInput 若复用作临时投影则改名并去掉持久副本职责。
- [x] 所有由输入来源、投递方式、状态派生的展示值由方法生成，不存重复 boolean。
- [x] 增加有针对性的序列化内联快照；确认拒绝非法组合、重复引用和空接收批次。

### P2：Store、读取、重放与迁移

- [x] 修改 messages.sql 的输入状态、来源、投递方式、Part 类型和 CHECK / 外键约束。
- [x] 建立匹配当前分支 pending Active 查询、FIFO 队列、完成通知幂等的必要索引，不做全库扫描。
- [x] 实现带启动授权的 claim 事务；Passive 队首不会自行启动，也不会阻塞后续 Active 的启动授权。
- [x] 改造 confirm_batch：Received、消费关系、用量同事务；批次内容与预留身份逐项核对。
- [x] 新增批量读取接收引用的路径；普通历史和摘要恢复都能解析 off-tree 输入，不做逐条 N+1 查询。
- [x] 统一 Received 与首输入的内容投影；实时追加、重启重放共享 baseline、Summary、continuation 和来源解释规则。
- [x] 用户、Agent、完成通知共用事务内 enqueue；创建/终态与对应输入原子提交，权限仍由明确入口校验。
- [x] 修改 finish/recover/delete：子终态与完成通知同事务；通知失败不得留下半完成状态。
- [x] 去掉 agent_requests 运行时读写、request_notifications 扫描及旧请求取消 API。
- [x] 调整图片读写及位置映射；Received 引用沿用原输入图片 BLOB，不再嵌套复制到工具输出。
- [x] 调整 read_model、tool_result、详情读取及所有字节预算；普通快照只发必要引用和有界预览。
- [x] 更新 Copy 身份重映射：输入引用、消费 Part、origin、reply_to、上下文、图片全部一致。
- [x] Fork 共享已确认历史和 Received 指向的不可变本地输入；不搬运未消费队列，不重投消息。
- [x] 按 6.3 实现 Regenerate/Edit：明确轮中输入不会自动重投，编辑轮中本人输入以消费执行的首输入之前为边界。
- [x] 添加一次性离线迁移脚本，复用 scripts/migration.py 的锁、预览、备份、事务及检查机制。
- [x] 迁移旧工具内 ReceivedInput 为紧邻闭合工具批次之后的 Received Part；重定向消费位置，保留原 Part 身份。
- [x] 对旧重复正文逐项核对；不一致则带身份报错并回滚，禁止用默认值或猜测悄悄修复。
- [x] 重排 Part position 并重算消息字节/摘要元数据、图片位置；不改丢失正文，不额外复制 BLOB。
- [x] 用旧请求元数据区分任务输入与结果通知：旧 queued 普通投递保持 Active，旧结果通知转 Passive。
- [x] 不把历史 none 简单映射为 Passive：旧 none 原本会启动目标；不补造历史上不存在的完成通知。
- [x] 将旧 mode/request 关联转换为来源事实后删除旧表；Copy/来源删除无路由时仅接受已验证旧宿主封装与结构化来源组合，不单凭正文猜测。
- [x] 迁移排队撤回/执行前删除目标的通知为 RequestCancelled；已有执行终态映射 AgentFinished，不伪造执行或丢弃正文。
- [x] 对 Copy、来源删除导致元数据不足的合法历史逐类制定可验证映射；无法无损映射的类别须在切换前解决，不以通用迁移报错替代设计。
- [x] 对无法唯一确定来源的旧记录提供明确迁移错误和定位，不新增永久 Unknown 来源来掩盖数据问题。
- [x] 迁移完成检查 foreign_key_check、integrity_check、消息/图片数量、正文哈希、幂等重跑和 schema 拒绝行为。

### P3：Runtime 与引擎接收

- [x] 添加窄的 EngineEvent Inbox 请求、类型化返回结果；不让 App 依赖 Core 内的异步 runtime trait。
- [x] ActiveExecution 持有接收阶段和批次预留，绑定不可变执行/分支身份；终止路径统一释放。
- [x] input 入队后按 InputMode 决定 enable；两种模式都发布事实并结算等待。
- [x] run_loop 在每次模型请求前接收；正常 EndTurn 使用 Finish 握手，必要时继续当前执行。
- [x] 模型已有工具调用时先闭合调用与结果，再接收；不插入破坏 provider 顺序的半途消息。
- [x] 明确 max bytes、批次数量和队列水位；每个边界有界，不无限 drain 新到输入。
- [x] 按 6.2 在 Commit 前用候选 Context、工具集合和输入完成预算；压缩失败不消费预留输入。
- [x] Engine 与 Runtime 提交后只安装已验证状态；事务返回发布必需事实，观察失败不改变提交结论。
- [x] 正常关闭接收后再到达的 Active 能启动后续执行；Passive 留存，禁止往旧执行补写。
- [x] 取消、提交失败、engine panic、task join error、分支切换、会话删除均释放未确认预留。
- [x] Stop barrier 优先于迟到入队/完成回调；完成通知入库也不能 enable。
- [x] Resume 显式授权处理积压 Passive；授权生命周期沿用一次启用周期，队列耗尽后退出。
- [x] Scheduler 封装授权及失效条件；正常调度和 Resume 不靠新增 enabled/activated 布尔组合解释。
- [x] 拆开 pending 输入数量与“是否有可运行工作”；Session 状态和 drain 不再由总 queued_count 猜测。
- [x] CLI drain 等待根范围实际已授权工作收尾；不会为收集迟到报告偷偷重开主 Agent。
- [x] 删除 notified 集合和全量通知扫描；Store 事务返回新增事实，确认后沿现有 publish 发布。

### P4：协作工具与等待

- [x] 用工具枚举和 typed args/result 替换字符串默认分支；schema 从同一参数类型生成。
- [x] 实现 spawn_agent：创建、首任务入队、幂等记录同事务；继续使用既有默认模型选择规则。
- [x] 实现 send_message / followup_task，共用底层 enqueue，不共享含糊的 reply_mode 参数。
- [x] 保留可信 ToolContext 注入来源：Engine 用正在执行的工具 Part 构造上下文，Runtime 每次重新验证执行及会话关系，不接受模型指定来源。
- [x] 实现 wait_agent 的已有事实检查、等待登记、定时到期、输入到达唤醒及取消清理。
- [x] 当前分支有待接收输入时，正常结束来源执行全部 wait；后来登记的并行 wait 同样立即返回，普通工具不被隐式取消。
- [x] 默认只选择登记时尚在工作/有待运行 Active 的直属子；显式终态检查返回剩余目标，排队 followup 不被旧 last_result 误判完成。
- [x] wait_agent 不接收正文；工具完成后统一边界只生成一次 Received。
- [x] 多个并行 wait 可共享执行等待额度，但每个 waiter 有独立 Part/截止时间；重复通知不重复消费。
- [x] 保留等待让出可运行容量及总量上限；目标启动不被全是等待者的父执行饿死。
- [x] list_agents 仅返回精简状态；interrupt_agent 对直属子 Stop 并等待收尾，不删除历史。
- [x] profile schema 使用已知合法值；提示词明确省略可选参数，不用空字符串伪造 None。
- [x] 删除 create_agent/cancel_request/agent_status/remove_agent 的旧模型入口及全部 sync/async 提示。
- [x] 更新工具预览和结构化身份结果；前端不用反向解析结果正文 JSON 推导唯一业务身份。
- [x] 更新系统提示、技能中协作示例和测试夹具；引导“spawn 多个 → wait → 收集”，避免重复追问已完成任务。
- [x] 示例明确最终结果由宿主回送，避免“先 send 完整报告，再 final 重复报告”；测试进度消息与终态通知的不同语义。

### P5：协议、压缩和历史一致性

- [x] Responses、Chat Completions、Anthropic 三适配器增加 Item::Input，复用现有 Context 切分输入结构。
- [x] 保证多工具调用/result 全部闭合后才出现新输入，正文、来源包装、图片顺序一致。
- [x] 更新 continuation/model/tool hash 校验，验证插入输入后的 provider continuation；不无条件清空所有续接信息。
- [x] 更新 context_bytes、token 估算及压缩触发，包含新输入的文本、图片和来源包装。
- [x] 验证压缩覆盖前缀含 Received 时保留消费事实，未覆盖尾部仍能精确重放，baseline 恢复不丢失。
- [x] 压缩不生成完成通知，不消费当前未确认输入，不把 ContextUpdate 摘要成一次性通知。
- [x] 为跨适配器的有序投影补充行为测试，不逐个镜像内部实现细节。
- [x] 同一确认前缀分别经实时追加和 Store 重放得到等价模型上下文，覆盖 Received、图片、baseline、压缩及 continuation。

### P6：App、Web、CLI 与文档

- [x] 更新公开 App 方法、错误类型及事件 DTO；同步变更 RPC、Rust DTO、TypeScript 判别联合。
- [x] 明确 breaking handshake，新旧协议互相拒绝，不在客户端加旧字段兼容猜测。
- [x] 普通用户、Agent 消息、完成通知都以用户气泡展示；非用户来源用可点击发送方，不伪装成用户本人。
- [x] Received 作为独立过程记录显示在实际接收位置；详情按需加载，默认有界，不挂靠假工具。
- [x] 通信列表继续展示原输入与消费状态，同一 Message 身份更新；不得另造一份永久消息日志。
- [x] 更新工具显示名、Agent 链接、等待状态、队列操作及 board attention 状态。
- [x] 区分 pending、active、waiting、stopped；被动未读数量不是“正在执行”，不阻止正常完成提醒。
- [x] 保持 Message/Part DOM 身份，局部更新，不因邮箱变化重建会话、清空详情缓存或刷新整个侧栏。
- [x] 验证流式输出时滚动、折叠、焦点、选区和图片懒加载不受新接收节点影响。
- [x] 更新 CLI 最终输出、drain、错误和 Ctrl+C；空闲 Passive 不使 run 挂住，不自动作为用户输入打印。
- [x] 浏览器通知继续是展示层：不写输入、不驱动 Agent、不代表服务器 Web Push。
- [x] 更新 PROTOCOL.md、MIGRATING.md、docs/context-updates.md、web/README.md 及相关工具文档。
- [x] 全仓搜索旧字段/工具并分类删除；历史迁移说明可以保留旧名，运行路径不能保留旧模式。

## 8. 必须通过的行为验收

用可控制的假模型、屏障和 Tokio 虚拟时间复现，不使用真实模型或 sleep 猜测调度顺序。

| 场景 | 必须观察到的结果 |
| --- | --- |
| 主空闲，子普通报告/完成 | 只入库；主没有新增执行；下次主动输入收到一次 |
| 主模型调用中收到 Passive | 当前调用不中断；工具闭合后的下一请求收到一次 |
| 主工具批次中收到 Active 用户输入 | 不创建第二个并行主执行；边界确认后当前执行看到输入 |
| 正常结束检查前到达消息 | 纳入当前执行，继续生成 |
| 关闭接收后到达消息 | 主动进入后续执行，被动留存；无丢失、无旧 Part 补写 |
| 同一执行接收多条任务 | 每条有唯一接收位置；终态只生成一个完成通知 |
| 主调用 wait，子已有报告或已完成 | 立即结束等待；正文经接收入口进入一次 |
| 子在登记 wait 的瞬间完成 | 不丢唤醒，不依赖下一次任意 Runtime 事件 |
| 用户输入到达正在 wait 的主 | wait 结束，主能处理用户输入；子继续运行 |
| 并行 wait(A)、wait(B)，A 提问且 B 依赖 A | 两个 wait 均以 input_available 返回，父在工具闭合后收到提问；不等 B 超时 |
| 输入到达后同批次又登记一个 wait | 新 wait 立即返回，输入仍只通过 Received 消费一次 |
| A 已完成、B 仍运行，连续等待 | 默认范围只选 B；显式包含 A 会报告终态及剩余目标，示例按剩余集合继续 |
| 子有旧终态又收到 followup | 新 Active 排队/执行状态优先，wait 不把旧 last_result 当成新任务完成 |
| 默认无目标或显式目标已暂停 | 返回 no_targets / paused；不制造后台唤醒或永不结束的等待 |
| wait 超时或被取消 | 无隐式子取消；预留/等待额度/截止时间无泄漏 |
| 可运行容量被父等待者占满 | 子仍可启动；第一个超额 waiter 返回明确 Overloaded |
| Stop 后子迟到完成 | 结果可入库；主及已暂停子均不因回调恢复执行 |
| 显式 Resume 且只有 Passive 积压 | 可处理现有积压；处理完没有后续消息则退出，不无限开启 |
| Commit 前取消/失败 | 输入仍待处理，未出现确认 Received |
| 输入与新 Context 联合超预算，压缩失败 | Received 未确认，输入仍 Queued；首输入已 claim 的启动失败保留独立历史事实 |
| 压缩成功但候选输入仍超限 | 已确认摘要保留，输入仍 Queued，无补偿撤销或重复消费 |
| Commit 后、回执前崩溃 | 重启从 Received 重放，不重复消费，不自动恢复旧执行 |
| 提交成功后观察发布失败 | 提交事实不回滚、不变成未提交；观察链路失效后可由新 baseline 重建 |
| 终态事务前后崩溃 | 终态和通知全有或全无；恢复补封存只产生一次通知 |
| 切分支、删除与旧批次竞态 | 旧身份操作被拒绝；不向新分支/其他执行补写 |
| 源 Agent 删除、Fork、Copy、重启 | 已确认正文和图片仍在，引用一致；Copy 无原 Agent 控制权 |
| A 启动、轮中接收 B 后 Regenerate | 只以新身份入队 A，不重新投递 B，旧分支完整保留 |
| 编辑轮中消费的本人输入 B | 在消费执行首输入之前创建分支，草稿为 B；无 Part 分支，不修改原 A/B 或消费关系 |
| 压缩前后包含多次输入与 Context | 模型事实顺序、最新 Context、未覆盖尾部一致，无重复报告 |
| 同一确认历史实时追加与重启重放 | 模型内容、来源、图片顺序、有效 Context 和兼容 continuation 等价 |
| 连续入队和大正文/图片 | 每次边界有界；无饿死、无静默丢弃、快照无完整大 payload |
| 工具重试与重复完成 | 同身份原样返回；不同参数 Conflict；无重复创建/投递 |
| 根结束但子稍后返回 | 子工作收尾，父收到待处理通知；CLI 可退出，父无自动新轮次 |
| 旧数据离线迁移 | 正文/图像/来源/消费位置守恒；失败整事务回滚，原库有备份 |
| 旧排队请求取消或执行前删除目标 | 保留 RequestCancelled 与原请求引用，不伪造 assistant 执行；来源已删除仍可读 |
| 旧 Copy 历史缺失请求路由元数据 | 使用已验证的该类映射保留合法历史；不得静默猜测来源或直接丢弃记录 |

实施后执行：

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Web 在 web/ 下执行 `npm run typecheck`、`npm test`、`npm run build`；
按 web/README.md 运行受影响的 agent-tools、queue、context、notifications、branches、
reconnect、read-regressions、scroll 浏览器回归及新增协作场景。迁移使用离线临时数据目录执行测试，
不把本机真实会话库当验收夹具，不在审查阶段自动迁移运行中的数据。

## 9. 完成标准与控制范围

完整交付必须同时满足：轮中可接收、空闲不误唤醒、结束竞态确定、确认可恢复、历史可重放、
复制/压缩/图片一致、工具契约简单、前端显示真实来源、旧模型与旧字段从运行路径删除。
只重命名工具，或只增加一个 input channel，不能算完成。

结构验收同时要求：预留与接收阶段归当前执行所有；调度授权只由 Scheduler 解释；
Engine/Runtime 共用提交约束；实时追加与重放共用纯投影规则；正文与领域事实不重复存储。
新增一种普通宿主通知只需定义可信来源和事务内入队入口，不应再穿透工具结果、等待和三套协议重写消费逻辑。
候选重构以可观察行为、所有权和中间状态是否更清楚为判断；Stage 合并、拆文件或增加类型本身不算交付成果。

迁移保留的 RequestCancelled 是必要历史事实，不是旧协作运行机制。对元数据不足的合法旧历史，
P0 的无损映射方案是迁移交付前置条件；禁止靠永久 Unknown、仅凭正文猜测或放弃正常历史库绕过；离线旧宿主封装的受限识别见第 10 节。

不增加通用事件总线、会话常驻 actor、第二套任务/Turn/Job、任意依赖图、第二份正文存储、
新的消息订阅协议或 provider 特殊协作工具。普通未来通知复用 Input 的持久投递和接收入口，
需要刷新的环境状态复用 Context；到有真实来源时再增加具体类型。

共享目录下文件变更的归属、隔离 worktree、自动拆分任务和通知策略配置不属于本批交付。
它们不能作为输入确认链路的前置抽象，也不能用本次改造推断已有共享目录写入已经安全隔离。

## 10. 实施与验收记录（2026-11-02）

| 阶段 | 落地结果 |
| --- | --- |
| P0 / P0.1 | 固定契约；ActiveExecution 拥有预留和接收阶段；Scheduler 封装 Active/Resume 授权；提交前验证内存候选值 |
| P1 / P2 | InputMode / InputOrigin / Received / Item::Input；正文只有 Message 一份；事务确认、批量重放、图片、Copy、Edit/Regenerate 与离线迁移 |
| P3 / P4 | 模型请求前接收和 Finish 收口；六个工具；Runtime 临时 wait、独立截止时间、取消清理与等待容量 |
| P5 | 三适配器有序输入；保留兼容 continuation；长执行可压缩已确认 Part 前缀，保留未覆盖尾部 |
| P6 | App / RPC / DTO / TypeScript / CLI 对齐；来源展示、Received 按需详情、操作权限及文档更新 |

实施中的明确选择：

- Stage 保留。它负责可观察临时尾部、字节背压和不可变批次交接，Commit 按身份确认；合并会改变现有职责，未为减少通道种类而合并。
- 长执行 Summary 增加 covered_part，与 covered_through 组成确认前缀游标。摘要与 baseline 原子提交；当前预留输入不进入摘要，预算仍超限时保持 Queued。
- 工具 Part 来源由 Engine 的 execute_tool 构造，Runtime 命令不公开给模型。跨通道的临时展示事件不作为工具调用权限事实；Runtime 重新验证执行身份、停止和关系。
- schema 13 的合法 Copy/已删除来源可能没有 agent_requests，且终态仅保存在旧宿主封装中。迁移仅在结构化来源与 reply_to 同会话、无 Part、请求身份吻合、精确旧封装及完整 Rust 终态同时成立时转换；有路由则额外核对路由。模糊记录带身份失败并回滚。运行时完全不解析正文来源。
- 历史迁移将接收记录放在整个工具批次闭合之后，避免把 user 输入插入未闭合的 call/result 中间；只删除工具中的重复图像 BLOB，保留独立附件和 canonical 输入图像。

验证证据：

- `cargo test --workspace -- --test-threads=1` 通过；App 包含迟到报告、结束握手、并行 wait、预留保护、事务回滚、完成分支、重放与 Copy。崩溃窗口集成测试通过。既有性能 fixture 继续忽略。
- 另用 `TMPDIR=/dev/shm` 运行完整 workspace 测试，避开宿主磁盘 fsync 拥塞；只影响测试临时目录。Core 的 Received 内联快照、Agent 长执行自动压缩和接收字节预算回归通过。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`，以及 Web 类型检查、179 个单元测试、生产构建通过。已有 ts-rs 属性解析及依赖未来兼容提示不属于新增 lint。
- 全部离线 Python 迁移测试通过，覆盖预览、备份、幂等、完整性、旧取消/Copy/来源删除、嵌套消息与图像去重、不一致回滚。
- 隔离 host + Vite/Chromium 运行 agent-tools、unified-input、queue、context、notifications、branch、reconnect、read-regressions、scroll、stability 回归通过；覆盖桌面/窄屏、来源、懒读、折叠清理、DOM 身份、焦点、选区与重连。依赖开发模块导入的脚本使用 Vite 开发入口。

这些结果不代表真实 Provider 的线上成本/时延基准，也不证明共享工作目录中每一行文件变更的独占归属。

### 审查后收尾

[todo13-review.md](todo13-review.md) 的 7 项已修复：摘要按 Part 覆盖位置保留尾部、Received 不遮住步骤预览、完成通知查询有界内容、CLI 按确认 Part 读取、拒绝旧工具结果夹具字段、共用容器重置、移除调度领取的全局预留参数链。
Yield 明确保留为公开扩展能力，历史事实与离线迁移语义不变。完整 workspace 582 项测试通过、1 项既有性能用例忽略；前端 179 项单元测试加 1 项夹具契约测试、25 项迁移测试，以及 tools/render/agent-tools/unified-input/scroll/read-regressions/stability 浏览器回归通过。详情见审查文档的修复与复验记录。

### 实际数据库迁移

2026-11-02 经用户授权，正常停止旧后端，使用 SQLite backup 副本执行 13 → 14 迁移，
逐表核对和完整性/外键检查通过后持有目录锁替换正式 `~/.ash/ash.sqlite3`。
358 个会话、3,415 条消息、124 条图片及 16 条待处理输入保留；新增 119 条 Received。
原库 0600 备份为 `~/.ash/ash.sqlite3.before-schema14-2deb859c2dbe4ce8b0456f5d9d31dd08.bak`。
后端保持关闭，未执行待处理输入；配置和真实工作目录未修改。详细记录见 MIGRATING.md。
