# Message + Part 重构方案

这次重构允许删除 Turn、Entry 和 Preview 的公开及持久化模型。输入顺序、流式输出、工具调用、取消、失败、重连、复制、Agent 协作和已有图片能力保持；按本次产品决定，Fork 收敛到整个 Message，不再支持执行中间的 Output/Part 边界，assistant 增加重新生成按钮。图片 Composer 作为独立功能补齐。

## 最终决定

会话历史只由 Message 组成。Message 直接拥有有序的 Part，前端直接渲染消息列表，不再创建 Turn、InteractionView、ActionMessage 或其他交互层实体。

执行身份就是正在执行的 assistant Message 的 MessageId。取消、流式更新、工具授权、Agent 来源和统计都指向同一个身份。运行时可以有一个私有 ActiveExecution 保存取消 token、模型客户端和当前临时内容，但它不进入数据库和协议。

历史是一棵同 Session 内的 Message 树，parent_id 是真正的上下文前驱，reply_to/source 仅表示回复和来源。Branch 只持有 fork_message_id、head_message_id；Session 记录 selected_branch_id。前端仍平铺渲染选中分支的 Message 路径，不渲染树形交互层。

数据库把 Part 单独存表以便增量写入；协议使用嵌套的 Message.parts，客户端按 MessageId 保存消息。公共历史前缀只有一份，不为 Fork 复制 Message、Part、图片或统计。

## 核心类型

    struct Message {
        id: MessageId,
        session_id: SessionId,
        branch_id: BranchId,                // 创建/入队所属分支，不代表公共前缀独占
        parent_id: Option<MessageId>,       // 历史前驱，领取时确定后不可修改
        role: Role,                         // user | assistant | system
        kind: MessageKind,                  // normal | compaction
        parts: Vec<Part>,
        queue_order: Option<QueueOrder>,   // user Message 固定的入队序号
        queue: Option<Delivery>,            // 仅 user Message 使用
        execution: Option<Execution>,      // assistant / compaction 使用
        reply_to: Option<MessageRef>,
        source: Option<MessageRef>,
        created_at: Timestamp,
    }

    enum Delivery {
        Queued,
        Claimed { by: MessageId },          // 对应的 assistant Message
        Consumed { by: MessageRef },        // Agent 输入被哪个工具调用消费
        Withdrawn { at: Timestamp },
    }

    enum Execution {
        Running {
            started_at: Timestamp,
            usage: Usage,
        },
        Finished {
            started_at: Timestamp,
            finished_at: Timestamp,
            result: MessageResult,
            usage: Usage,
        },
    }

    enum MessageResult {
        Yielded,
        Stopped(StopReason),
        Cancelled,
        Interrupted,
        Truncated,                         // 保留现有上游 EOF 截断结果
        Failed { message: String },
    }

    struct Part {
        id: PartId,
        body: PartBody,
    }

    enum PartBody {
        Text { text: String },
        Image { media_type: String, data: Bytes, alt: Option<String> },
        Reasoning { text: String },
        Tool {
            call_id: ToolCallId,
            name: String,
            progress: ToolProgress,
        },
        Summary { text: String, covered_through: MessageId },
    }

    enum ToolProgress {
        Preparing { input_text: String },
        Running { input: Json },
        Finished { input: Json, result: Result<ToolOutput, String> },
    }

Execution 只有运行中和已结束两种形态；模型准备、请求、工具执行、提交和取消不是公开状态。MessageResult 只描述结束原因。Delivery 只描述用户输入的投递事实，不能与执行结果复用一个状态枚举。ToolProgress 仅表达工具 Part 的实际内容形态，不扩展为 Message 状态；ToolOutput 保留现有文本、图片附件、结构化 Agent 消息和控制结果，不能缩成只剩显示文本。

queue 和 execution 都是可选字段，但由角色和数据库约束保证合法组合：

- user Message 必须有 queue 和不可变 queue_order，不能有 execution；Claimed、Consumed、Withdrawn 后仍保留原 queue_order。
- assistant Message 必须有 execution，不能有 queue。
- system Message 只用于摘要或压缩，可有 execution。
- Claimed.by 必须指向同一 Session 中 reply_to 指向该 user 的 assistant Message。
- Finished 的时间单调不早于 started_at，usage 只能增加。

这样不会出现 status=queued/running/streaming/tool_waiting/cancelling 等状态爆炸。界面只需根据角色、Delivery 和 Execution 得到“排队中”“执行中”或结束结果。

## Queue 是调度抽象，不是另一种消息

需要抽象 Queue，但它只负责“哪个 user Message 现在可以领取”，不拥有消息内容，也不拥有执行生命周期：

    struct BranchQueue {
        branch_id: BranchId,
        mode: QueueMode,
        // ready sessions 的轮转顺序由 Runtime 持有
    }

    enum QueueMode {
        Enabled,
        Paused,
    }

持久事实仍在 Message 上：

- queue_order 是 user Message 入队时分配的不可变 FIFO 序号。
- Delivery::Queued 表示它还没有被普通执行领取。
- Delivery::Claimed { by } 表示已创建对应 assistant Message。
- Delivery::Consumed { by } 表示 Agent 输入已被某个工具调用消费。
- Delivery::Withdrawn 表示未领取输入被撤回。

Runtime 的 Queue 维护选中分支的 FIFO 和 Enabled/Paused 模式，跨 Session 公平调度；Store 提供 enqueue(message)、peek_head(branch)、claim_head(branch)。claim_head 在事务内校验分支仍被选中、该 Session 没有活动执行、FIFO 头未被预留/撤回/消费，然后把 user.parent_id 设置为 Branch.head_message_id，创建以 user 为 parent 的 assistant，并推进同一 Branch 的 head_message_id、设置 Claimed。这样即使 Runtime 重复唤醒或进程在领取后崩溃，也不会重复执行。

Agent 发送的 user Message 和用户发送的 user Message 完全进入同一条分支队列、使用同一分支内同一个 queue_order 和同一个 FIFO 规则。Agent 来源只影响 source、权限和展示，不影响排队。wait_agent 的临时 reservation 不改变 Delivery；Queue 遇到被 reservation 的头部时暂不领取，也不绕过它领取后面的消息，reservation 取消或工具提交后重新唤醒 Queue，进程重启时所有 reservation 自动消失。

队列项记录自己的 branch_id；切分支不会改写或转移它。非选中分支的队列保留，不自动执行。Agent 新消息发到目标 Session 当前选中分支，并在投递事务中固定归属；已投递消息不会跟随之后的分支切换。

Queue 不需要定时扫描。以下事件统一调用 wake(branch_id)：

- 新 user 或 Agent Message 入队；
- assistant 执行正常结束或取消；
- reservation 被确认或释放；
- resume 打开 QueueMode。

wake 只设置一个调度标记；Runtime 在下一轮检查 peek_head，没有头部时移除 ready 标记。调度和数据变更在同一个 Runtime 顺序边界内完成，不允许漏掉唤醒。读取、Snapshot、订阅、重连都只恢复客户端数据，绝不启用队列。进程启动时所有分支的 QueueMode 初始为 Paused；新 Fork 分支和复制出来的会话也初始为 Paused。

Failed 和 Interrupted 后暂停所属分支的 Queue，保留后面的输入，避免配置错误导致整条队列逐条失败。resume 或真正的新消息入队可以重新启用调度；重复确认同一个 MessageId 不能启用调度。reservation 释放只唤醒已选中且 Enabled 的分支，不能越过 stop 或失败留下的暂停。

取消和暂停必须是两个不同的命令：

- session/cancel { message_id } 只取消这个活动 assistant Message。所属分支 QueueMode 不变，执行结束后自动 wake(branch_id)，所以同一分支后面的 queued Message 会继续执行。
- session/stop { root_id } 暂停 root 及子 Session 的 Queue，取消活动执行但保留所有 queued Message。stop 完成后，session/resume 或新的有效提交才可以重新启用；stop 正在收尾时拒绝新提交。

此前 Web 的取消按钮误用 session/stop，导致“两条消息，取消第一条后第二条不触发”；当前已改为 session/cancel。重构保留这个修复。暂停整个 Agent 树的操作继续使用 session/stop。回归测试覆盖：取消第一条后第二条自动领取；stop 后第二条保持排队；resume 后第二条领取；失败后第二条保持排队。

## Message 和 Part 的语义

一次普通提交产生两个 Message：

1. 客户端提交当前 branch_id 和新 user MessageId 作为幂等身份；queued user 暂不进入历史，parent_id 为空。排队后到领取前，图片和正文已持久化。
2. 调度器领取后，在同一事务中把 user 接到分支 head，再创建以 user 为 parent 的 assistant，更新分支 head 和 user 的 Claimed；assistant.reply_to 仍指向 user。不得在后续消息间插入或重写已有 parent。
3. assistant 的所有文本、思考和工具调用按输出顺序追加到同一个 Message.parts 数组。
4. 结束时只更新 assistant 的 Execution；不再创建 Output、Summary 或 Preview 实体。

未领取的 user Message 没有 assistant Message，因此它自然是队列项。取消或中断一个没有任何 Part 的执行，仍保留一个有结束结果的 assistant Message；前端渲染结果行，但因为没有可操作 Part，不显示空 action bar。

历史顺序由 parent_id 路径决定，depth 只作为数据库内部字段用于排序和祖先校验，不再把会话全局 history_seq 当成上下文顺序。queue_order 是分支队列不可变的 FIFO 序号，领取前没有历史 parent；队列显示在当前分支历史之后。Part 不增加顺序字段。

Part 顺序只由数组位置表达，不增加 seq、response_seq、Step 或响应分组实体。Provider 适配器也按此顺序转换：遇到 Tool Part 时写出该调用及其结果，再处理下一个 Part；只做目标协议要求的相邻内容封装。不再尝试恢复旧 Step 的批量工具调用分组，也不增加工具依赖图。这是本次明确接受的请求重建方式变化，需要用各 Provider 的工具请求构造用例验证；不能声称与旧请求逐字等价。

## 流式内容与确认

Running Message 可以同时有已确认前缀和临时尾部；不能由 Running 推断所有 Part 都未确认。

- SQLite 中只存在已确认 Parts；Runtime 的 temporary_parts 只保存当前尝试的未确认尾部。
- 对外 Message.parts 等于已确认前缀加临时尾部。普通 Part 身份在确认前后不变；失败尝试的 PartId 作废，重试生成新的 PartId。
- 一次确认原子写入完整模型输出和工具结果、消费关联、Provider 私有数据及用量，再清空对应临时尾部。下一轮请求只在确认后开始。
- 模型重试、取消或失败时撤掉尚未确认的尾部，保留已确认前缀，并发布完整的 message_upsert。已执行过的外部工具副作用不能因此自动重放。
- 客户端收到 message_upsert 后，以服务端给出的完整 parts 数组为准：缺失 Part 删除，保留 Part 按 ID 更新。不能只追加，也不能只合并已存在的 ID。
- Snapshot 与 Change 共用同一顺序发布边界；旧连接的事件不得污染新 Snapshot。终结后忽略该执行的迟到流式事件。
- 上游 EOF 的重试耗尽时保留现有 Truncated 行为：将最后一次尝试中可读的文本、思考和已闭合的私有块显式确认，再结束为 Truncated；未完成工具调用不执行、不提交。重试期间仍撤掉失败尝试的尾部。Truncated 是结束原因，不新增运行状态，也不自动暂停队列。
- 崩溃后临时尾部自然丢弃，保留确认内容，Running 结束为 Interrupted。

因此不需要逐 Part 的 streaming/confirmed 状态，也不需要额外公开确认水位。工具的 Preparing/Running 是内容反馈；进入持久历史的工具必须有完整调用及结果。确认、尾部撤销与 DOM 身份复用分别由 Store、Runtime 和客户端负责。

## Provider 私有数据

展示数据与续接数据分开。Message 可以公开模型名称用于显示，但 Anthropic signature、redacted thinking 和 Responses encrypted reasoning 放在对应 Part 的私有 provider 字段：

    struct ProviderData {
        route: String,       // 提供商配置身份
        protocol: String,
        model: String,       // 实际 API model
        data: Json,          // 只有该适配器解释
    }

该字段属于内部持久化记录，不进入公开 Part DTO、Web Snapshot、Change 或 CLI 展示。不能仅靠通用 metadata 然后在每个输出点手工删字段；公开 DTO 在类型上根本没有该字段。

私有 block 挂在其对应的 Reasoning 或其他 Part 上，按 Parts 顺序重建；只有私有载荷而没有可读文本时，保留不可见的 Reasoning Part。它没有 UI 操作，不生成空文本或操作栏。不再按模型响应分组保存。

确认 Part 时一起保存私有载荷。失败尝试的私有数据随临时尾部一起丢弃。续接只使用 route/protocol/model 匹配且上下文前缀未改变的数据；摘要替换前缀后，旧前缀产生的续接数据全部失效。切模型或提供商时清除上下文中的旧续接数据，不能切回后自动复用。Fork 不修改公共前缀上的私有载荷；新分支使用继承前缀时不带入其续接数据，只从可读历史重建上下文，新分支自产生的载荷正常使用。Copy 不复制私有载荷；不能用 Reasoning.text 伪造签名或加密块。正常重启可以使用匹配的已确认载荷，不能一概当临时缓存丢弃。

## 统计和状态渲染

统计只放在 Execution：

    struct Usage {
        input_tokens: u64,
        output_tokens: u64,
        reasoning_tokens: Option<u64>,
        generation_ms: Option<u64>,
    }

started_at 和 finished_at 用于完整执行耗时；generation_ms 只表示 Provider 报告的生成耗时，不能混成同一个字段。tool_calls 等计数由 Parts 派生，不重复持久化。

前端直接遍历：

    MessageRow(message)
      └─ PartView(message.parts)

用户、assistant、system 都是同一种列表元素。reply_to、source 和 kind=compaction 只影响标签、引用和样式，不创建额外的 UI 容器。操作按钮根据消息是否存在可操作 Part 和结束结果决定，不能依赖一个空的 action message。

流式发布完整 Message；客户端按 MessageId + PartId 复用仍存在的节点，同时删除服务端已撤掉的临时尾部。权威替换数据不等于卸载整个 Message DOM。

## 图片

图片是普通 Image Part，不转成文本占位符：

- 核心保存 MIME 类型和原始字节；SQLite 使用 BLOB 或资源表，不保存 base64 字符串。
- Web DTO 使用 base64 或资源引用，转换只发生在边界。
- OpenAI Chat Completions、OpenAI Responses 和 Anthropic 继续按各自协议发送 image block。
- 摘要上下文可以省略字节，只留下媒体类型和“图片已省略”的文本提示；历史 Message 仍保留原始 Part。
- Web Composer 增加文件选择、粘贴和拖拽，草稿在未确认前保留字节或本地引用。
- 上传校验 MIME allowlist、单图大小和整条 Message 大小；失败时保留原 Message 并显示错误。
- Provider 不支持图片时返回明确错误，不静默丢弃 Part。
- 图片渲染使用稳定 PartId、alt、尺寸约束和懒加载。

当前核心、Web DTO、Provider 已有图片传输和历史渲染能力，迁移重点是把它们统一到 Image Part，再补齐 Composer 入口。

## Agent 协作

Agent 不再引用 Turn 或 Entry：

- ToolContext 使用 message_id 和当前 part_id。
- Agent 输入的 source 是 MessageRef { session_id, message_id, part_id }。
- wait_agent 的 reservation 使用接收方 assistant message_id。
- 被消费的 Agent user Message 进入 Delivery::Consumed { by: MessageRef }。
- 上下文标记改为 source_message、source_part 和 tool_call_id。
- 权限仍由 Session 的 parent/child 关系决定，不能从 MessageId 推导。

发送、回复、等待、取消、失败、消费和冷会话唤醒的行为不变。跨 Session 的 MessageRef 是历史引用；来源 Session 删除后仍能展示引用 ID，不能因外键级联而破坏目标会话。

## Fork、重新开始与撤回编辑

Fork 是在当前会话的消息树上建立一个分支游标，不创建新 Session，不复制历史。保留最小 Branch：

    struct Branch {
        id: BranchId,
        session_id: SessionId,
        fork_message_id: Option<MessageId>, // 公共前缀末端；空表示会话起点
        head_message_id: Option<MessageId>, // 新分支开始时等于 fork_message_id
    }

同一个操作只用一个事务创建 Branch 并选择它；后续发送只向新分支追加消息。Branch 不保存执行生命周期、Parts、统计或副作用，不是新的 Turn。根分支的 fork_message_id 为空。

历史操作共用“定位父消息 → fork → 可选入队”路径：

- 从消息 M 分支：新 Branch 的 fork_message_id/head_message_id 都为 M；暂不调用模型。
- assistant 重新生成/刷新：定位其触发 user U，从 U.parent_id 分出新 Branch，把 U 的原输入（含图片）作为新 user Message 入队。公共历史不复制，只创建本次重发的输入和回答。原回答仍在旧分支。
- 已发送用户消息的撤回编辑：从 U.parent_id 分出新 Branch，原输入恢复为本地草稿；用户调整后再发送。旧 U、旧回答、旧工具副作用都保留，不删除或逆转历史。
- 尚未领取的输入撤回：维持原有 Delivery::Withdrawn，只操作队列并恢复草稿，不必创建历史分支。

Fork 的请求携带新 branch_id、选中分支的 expected_revision 和目标 MessageId；重复请求校验固定的分叉来源，不能重复创建分支或把正在使用的 head 重置回起点。重新开始的重发还携带固定的新 input_message_id，以一个事务完成分支建立和入队；重复确认不重新启用队列。

分叉目标必须在原选中路径上，不能跨 Session。空起点、没有回答的 user、取消/失败的 assistant 都能作为合法的 Message 边界；不支持 Part Fork。切换或建立分支前先取消并等待同 Session 的活动执行结束，保留已确认内容、释放预留，再用事务切换。Runtime 在开始取消前校验 expected_revision，并在收尾期间阻止该 Session 的新提交、切分支和配置修改；取消确认引起的内部 revision 增加由该操作承接，最终 Store CAS 使用收尾后的 revision，不能拿取消前的旧值必然冲突，也不能无条件刷新版本掩盖外部修改。迟到的结束事件必须按实际 branch_id 归属收尾，不能推进或唤醒新分支。单个 Session 仍最多一个活动执行。

查看其他分支时读取不启动执行；显式切换到另一个分支也保持 Paused，继续或新提交才启用。旧分支的待执行输入保留在旧队列，切回后可继续；不会被改接到新分支。CLI 新会话使用根分支，已有会话默认使用当前选中分支，Agent 权限仍属于 Session，不从 Branch 推导。

统计按实际 assistant Message 记账一次；Fork 不重复记账公共前缀，Session 总用量包含所有分支实际执行的用量。当前分支用量由其路径聚合，不能将两者混成一个数字。

“复制会话”是单独的产品操作，仍可生成独立 Session 并复制数据；Fork/重新开始/撤回编辑绝不调用 Copy 的实现。删除 Session 删除其全部分支和自有消息；本阶段不提供会误删公共前缀的分支物理删除。

## 摘要与上下文

上下文只来自 selected Branch 的 parent 路径，绝不按 Session 全局插入顺序扫描消息。Summary.covered_through 改用 MessageId，并校验它是该路径上已确认的祖先边界；Part 仍不提供中间覆盖边界。

手动压缩追加 system Message，自动压缩可以确认当前 assistant 的 Summary Part。选取路径上最近的适用摘要及覆盖点之后的原始消息，确认摘要后才能替换模型上下文。共享前缀上的摘要可继承，其他分支新生成的摘要不可见。分叉到摘要之前自然不会选到该摘要；原路径不会因此改变。

## SQLite 设计

消息相关表只有一套事实源；项目、设置等无关表保持原职责：

    messages(
      id, session_id, branch_id, parent_id, depth, role, kind, reply_to, source,
      queue_order, delivery_kind, delivery_by, delivery_at,
      execution_kind, started_at, finished_at, result, usage,
      created_at
    )
    message_parts(
      id, message_id, position, kind, payload, provider, covered_through
    )
    branches(id, session_id, fork_message_id, head_message_id, next_queue, request)
    sessions(..., selected_branch_id)

next_queue 和 request 仅为 Store 的分配计数及幂等请求指纹，不进入 Branch DTO。request 区分普通 Fork、重新生成（原 assistant + 新输入 ID）和撤回编辑（原 user），避免同一个 branch_id 被另一种操作误用。

position 只用于数据库恢复数组顺序，不进入核心 Part 或公开 DTO，不承载响应分组、执行阶段或 Fork 边界。provider 只供内部载荷读写，查询公开 DTO 时不读取它。实现可以把 Delivery 和 Execution 拆成内部列或约束表，但协议和核心仍只暴露一个 Message。不要保留 turns、entries、previews 三套并行事实源，也不要把所有 Parts 塞进一个可整体替换的 JSON 字段。

必须有数据库约束或同等事务检查：

- 每个 Session 最多一个 Execution::Running 的 assistant 或 compaction Message。
- Part(message_id, position) 和 PartId 唯一。
- 历史 parent 一经确认不可修改；depth=parent.depth+1，父消息已存在且属于同 Session，新消息 ID 不得等于父 ID，因此不能成环。
- queue_order 在同分支唯一且不可变，时间和用量单调。
- Claimed、Consumed 的引用目标存在且不可跨 Session 误用。
- 终结 Message 不再接受 Part 或用量写入。

启动时把所有 Running Message 一次性改为 Interrupted；不恢复模型调用，也不重放外部工具副作用。删除 Session 时先取消并等待 ActiveExecution，再原子删除消息和 Parts；其他 Session 的历史 MessageRef 保留为不可执行引用。

## 查询与写入性能

只维护邻接表及必要索引，不建立全量祖先闭包表、不复制公共前缀、不因 Fork 更新祖先计数。一次分支创建只新增一个 Branch、更新 Session 选择游标；额外成本与历史长度无关。取消等待与权限/目标路径校验单独计入耗时，不把整个操作虚称 O(1)。

必要索引：

- messages(id) 主键：沿 parent 向上每一步索引查找。
- messages(session_id, parent_id, id)：查询某个消息的直接后继/分支选择，不扫描整树。
- messages(branch_id, queue_order) WHERE delivery_kind='queued'：分支队头读取和计数。
- branches(session_id, id)：分支列表与归属验证。
- message_parts(message_id, position)：批量装配顺序 Parts；kind='summary' 的部分索引支持摘要定位。
- messages(session_id) WHERE execution_kind='running' 唯一：跨分支仍限制同 Session 一个活动执行。

读取路径用 WITH RECURSIVE 从 Branch.head 沿主键/parent 回溯，结束于根或指定已知祖先；只能访问选中路径。普通页面重连完整恢复当前路径需要 O(当前路径长度+实际内容量)，与未选中分支数无关。浏览历史窗口可以从已知锚点向父节点继续读取；不使用 OFFSET 扫描，不强制每次从最远祖先遍历全树。完整订阅数据仍保留，DOM 窗口不等于服务端丢弃历史。

祖先定位先用 Session 归属和 depth 排除不可能目标，再从 head 回溯到目标 depth 验证，复杂度与两点距离有关；不能只比较 depth 就认定祖先。模型上下文从 head 回溯，在最近有效 Summary 的覆盖边界停止；不读取别的分支，也不加载摘要前的图片或工具正文。先批量拿路径 headers，再批量拿所需 Parts，禁止按消息逐条发 SQL 造成 N+1。

性能验证使用独立 SQLite fixture：长单链、深处分叉、大量兄弟分支、图片和排队消息。用 EXPLAIN QUERY PLAN 验证主键、parent、队列和 Part 索引；记录读取路径行数、Parts 行数、SQL 次数及耗时。重点验证固定路径长度时，新增无关分支不会增加路径读取数量；重复 Fork 不新增公共前缀数据。计时只报告实测环境结果，不承诺凭空的固定毫秒目标。

## Runtime 和协议

Runtime 只维护：

    struct ActiveExecution {
        message_id: MessageId,
        branch_id: BranchId,
        cancel: CancellationToken,
        model: ModelClient,
        temporary_parts: Vec<Part>,
    }

执行循环只有一条主路径：

    领取 user Message
    → 接入 user，创建 assistant Message(Execution::Running)，推进所属 Branch.head
    → 准备上下文
    → 请求模型
    → 确认 Text/Reasoning 或 Tool Part
    → 继续下一轮或结束 Execution

取消只触发 token；当前模型或工具退出后统一写入 Finished { result: Cancelled }，然后唤醒同一 BranchQueue。stop 禁止新的领取并取消现有执行，resume 重新启用调度；Pending user Message 不丢失。cancel 和 stop 不能共用前端入口或后端命令。

Snapshot 返回选中分支的完整路径 messages、分支游标和当前队列；消息 Change 只保留 message_upsert 和 message_delete，不设计 Part delta 协议。message_upsert 携带该 Message 的完整当前状态，流式期间按现有批处理节奏合并发布；无需重发整个会话。已存在的项目、Session 元数据与删除通知继续保留。完整 Snapshot 永远可以恢复客户端，不依赖之前收到的流式事件，也不改变服务端调度状态。

请求边界同步改为：

- session/send { branch_id, message_id, parts, in_reply_to }
- session/cancel { message_id }
- fork { session_id, branch_id, after_message_id, expected_revision }
- regenerate { assistant_message_id, branch_id, input_message_id, expected_revision }
- edit { user_message_id, branch_id, expected_revision }：分叉并返回原输入，恢复草稿
- branch/select { branch_id, expected_revision }：切换并暂停，不启动执行；目标已选中时幂等确认，不打断现有执行
- Agent 工具参数使用 MessageRef

本次不提供旧数据库、旧协议的兼容层；新版本只使用新 schema 和 DTO。遇到旧 schema 明确拒绝打开，要求使用新的 data-dir；不自动删除或覆盖原数据库。协议文档、CLI 和前端在最终交付中一起切换，不保留长期双写或双读。

## 落地顺序

最终交付采用整体切换。下面是实现依赖顺序，不是逐步发布或逐步改库顺序；不再承诺每个跨层中间编辑都可以启动。准备工作和局部纯函数测试保持可验证，最终全链路完成后才替换运行中的版本：

1. 在 ash-core 定义上述类型、不变量和纯状态转换测试；先固定取消、队列、Agent、Copy/Fork、摘要和图片的可观察行为。
2. 定义新 SQLite schema 和 Store，用独立临时数据库验证队列领取、确认和恢复，不切换旧版本仍在使用的数据库；不迁移临时 Preview。
3. 重写 Store：领取、提交、取消、恢复、消费和用量确认全部以 MessageId/PartId 为参数，并删除 Turn/Entry 查询。
4. 重写 Runtime/Engine/Committer/ToolContext/Reservation，保留一个 ActiveExecution，所有提交保持原子事务。
5. 重写 Web DTO、RPC 协议和前端 Store；客户端只维护 Map<MessageId, Message>，组件直接渲染 Message。
6. 实现消息树 Fork、重新生成和撤回编辑，并保持 Copy 为独立功能，切换 CLI、Provider 和 Agent 上下文，并更新协作文档；图片 Composer 单独验收。
7. 删除旧类型、旧事件和查询分支，运行完整测试与 Web 回归；最终使用新 data-dir 启动验收，再整体交付。

重构期间不新增通用事件回放、JSON Patch、Operation、Run、InteractionView 或消息总线；Branch 仅承担已有消息树的游标与队列作用域。每个抽象都必须直接解决当前的持久化、调度、协作或渲染问题。

## 不变量和验收

- 同一个 user MessageId 重试只确认同一提交；内容变化返回冲突。
- user Message 在领取前没有 assistant Message；领取与创建 assistant 是一个事务。
- 用户和 Agent Message 共用目标分支的 FIFO；没有第二条 Agent 队列，旧分支排队输入不会流入新分支。
- cancel 当前 assistant 后，FIFO 中下一条消息自动执行；stop 后队列保持暂停，resume 后继续。
- Failed/Interrupted 后后续输入保留排队；读取、订阅和重连不恢复调度，重启后 QueueMode 为 Paused。
- 一个 Session 同时最多一个 Running assistant/compaction Message。
- 文本、思考、工具、图片都按 Part 顺序显示；一个执行只显示一份统计。
- 无输出取消会显示结果行，不显示空 action bar；上下文忽略空 assistant Message。
- 流式更新不重建已显示 Part 的 DOM、选区、焦点或滚动位置。
- 重试和取消删除未确认尾部，保留已确认工具结果；没有失败尝试文本残留或工具副作用自动重放。
- Provider 按 Parts 数组顺序重建请求；签名和加密推理按 Part 私有保存，公开 DTO 不泄露载荷。
- 摘要、切模型和 Copy/Fork 正确失效私有 continuation；恢复匹配的正常历史时不丢失已确认载荷。
- Agent 发送、等待、回复、消费、取消释放和冷会话恢复保持现有语义。
- Copy/Fork、删除、重连、启动恢复和失败不会丢失消息、图片或历史引用。
- Fork 只新增 Branch 游标、不复制消息；重新开始/撤回编辑共用它，历史与原工具副作用保持。
- 分支隔离、并发切换冲突、重复请求、迟到提交、摘要归属和查询计划都有回归测试。
- 图片选择、粘贴、拖拽、Provider 转换和不支持错误均可见且不丢数据。
- cargo test --workspace
- cargo fmt --all -- --check
- cargo clippy --workspace --all-targets -- -D warnings
- Web typecheck、构建、消息渲染、队列、稳定 DOM、图片和协作回归测试。

这份设计的边界很窄：Message + parent 是历史，Part 是内容，Branch 是路径游标及队列作用域，Delivery 是投递事实，Execution 是 assistant 的运行结果，ActiveExecution 是运行时句柄。前端仍只按消息平铺渲染。

## 实施进度（2026-10-19）

- 基线已提交为 `673fdf4`，现有 Runtime、Web 功能和取消后继续队列的修复保留。
- 已增加目标 Message / Part / Branch 核心类型及状态转换测试；Message 用 parent_id 连接历史，Part 没有顺序字段，queue_order 在领取、消费或撤回后不变。
- 新消息树 SQL 和事务已在独立临时库实现并验证：Fork 共享前缀、分支队列隔离、领取、确认及消费原子性、取消结果、恢复中断、重新生成与撤回编辑、请求幂等、版本冲突、摘要路径、图片 BLOB 和会话级联删除。
- 新 Store 目前通过 `storage::messages` 的测试模块编译，不接管当前 Runtime 或业务数据库。它是整体切换前的准备代码，不是已上线功能；Engine / Runtime / 协作引用 / DTO / 前端的 Message 身份替换仍待完成。
- 已移除核心 Step 类型、Engine 包装、上下文重建中的响应分组和 Provider 二次结果扫描；模型上下文直接保存有序 Item，三个 Provider 都按调用→结果→下一项转换。多工具、调用间文本、工具图片、错误、私有 reasoning 与 Agent 协作回归通过；只改变已接受的请求重建方式，不把历史消息重放为工具执行。
- 全量测试发现并修复旧 Store 的关库竞态：子进程在 fork 到 exec 之间继承文件描述符时，仅关闭父进程描述符不能立即释放目录锁。现在先关 SQLite，再显式解锁，最后确认关闭；有确定性回归用例。
- 再次复核补齐删除路径的外键索引：摘要覆盖引用、分支 fork/head 和消息消费归属不能在每次删除时扫描整张 Part 表或同 Session 的全部兄弟记录。查询计划回归检查这些引用均使用对应索引。
- Part 到模型请求的投影现在同时校验 route、protocol 和 model，避免不同提供商使用相同 API model 时带入私有载荷。切模型后持续失效、Copy 清除载荷以及公开 DTO 隔离仍需随 Runtime 和 RPC 一起接入；此检查不能替代它们。
- 重新生成只读取原 assistant 的头部和触发输入，不再解码原输出的全部 Parts；Agent 消费确认也不读取被消费输入的正文。重新生成的读取行数在原输出为 1 / 256 个 Part 时保持一致，有独立回归。

复核结论仍为**尚未完成整体切换**：当前生产入口没有安装新 schema，没有调用新 Store；Runtime / Engine / Agent 工具仍使用 TurnId、EntryId，Web Snapshot 与客户端仍维护 turns、entries、previews。共享分支、完整 Message 替换临时尾部、重新生成/编辑入口、图片 Composer 以及新协议下的队列和浏览器回归不能标记为已交付。下一阶段先完成服务端 Message 身份和队列切换，再同步 DTO 与前端，并移除旧模型；最终须从公开入口验收。

已执行的 release 性能 fixture 使用 SQLite 内存数据库：当前路径 2,002 条 Message、2,001 个 Part、一张 1 MiB 图片。先创建 2,000 个空分支，确认 Message / Part / 图片存储量完全不变；再加入 1,000 个带新输出及排队输入的兄弟分支，总分支数为 3,002。

读取同一条路径前后均为 **3 条 SQL、4,004 行结果、0 次 full-scan step**；补齐外键索引后本机复测完整读取约 **14.2 ms / 15.1 ms**，创建前述 2,000 个空分支约 **125 ms**。SQL VM step 为 214,244 / 214,245，随索引规模出现微小差异；不把固定路径的读取行数误说成索引查找绝对零成本。该结果不代表文件数据库的磁盘同步耗时，也不代表完整 Runtime 的请求延迟。

复现命令：

    cargo test -p ash-app --release storage::messages::tests::unrelated_branches_do_not_increase_path_reads_or_copy_large_images --lib -- --ignored --nocapture

当前验证通过：`cargo test --workspace`、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、Web typecheck / build。后续整体切换后仍需补全新协议与浏览器行为验收，不能以这批独立 Store 测试替代。
