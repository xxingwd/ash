# Message + Part 重构方案

这次重构允许删除 Turn、Entry 和 Preview 的公开及持久化模型。输入顺序、流式输出、工具调用、取消、失败、重连、复制、Agent 协作和已有图片能力保持；按本次产品决定，Fork 收敛到整个 Message，不再支持执行中间的 Output/Part 边界，assistant 增加重新生成按钮。图片 Composer 作为独立功能补齐。

## 最终决定

会话历史只由 Message 组成。Message 直接拥有有序的 Part，前端直接渲染消息列表，不再创建 Turn、InteractionView、ActionMessage 或其他交互层实体。

执行身份就是正在执行的 assistant Message 的 MessageId。取消、流式更新、工具授权、Agent 来源和统计都指向同一个身份。运行时可以有一个私有 ActiveExecution 保存取消 token、模型客户端和当前临时内容，但它不进入数据库和协议。

数据库可以把 Part 单独存表以便增量写入；这是存储实现，不是第二种领域实体。协议使用嵌套的 Message.parts，客户端只维护一张 messages 表。

## 核心类型

    struct Message {
        id: MessageId,
        session_id: SessionId,
        role: Role,                         // user | assistant | system
        kind: MessageKind,                  // normal | compaction
        parts: Vec<Part>,
        history_seq: Option<HistorySeq>,   // 已进入模型历史后才有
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
        Summary { text: String, covered_through: HistorySeq },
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

    struct SessionQueue {
        session_id: SessionId,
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

Runtime 的 Queue 只维护可调度 Session 的轮转和 Enabled/Paused 模式；Store 提供三个原子操作：enqueue(message)、peek_head(session)、claim_head(session)。claim_head 必须再次在事务内校验 FIFO 头、没有活动执行、消息未撤回且未被消费，然后同时创建 assistant Message 和设置 Claimed。这样即使 Runtime 重复唤醒或进程在领取后崩溃，也不会重复执行。

Agent 发送的 user Message 和用户发送的 user Message 完全进入同一条 SessionQueue、使用同一个 queue_order 和同一个 FIFO 规则。Agent 来源只影响 source、权限和展示，不影响排队。wait_agent 的临时 reservation 不改变 Delivery；Queue 遇到被 reservation 的头部时暂不领取，也不绕过它领取后面的消息，reservation 取消或工具提交后重新唤醒 Queue，进程重启时所有 reservation 自动消失。

Queue 不需要定时扫描。以下事件统一调用 wake(session_id)：

- 新 user 或 Agent Message 入队；
- assistant 执行正常结束或取消；
- reservation 被确认或释放；
- resume 打开 QueueMode。

wake 只设置一个调度标记；Runtime 在下一轮检查 peek_head，没有头部时移除 ready 标记。调度和数据变更在同一个 Runtime 顺序边界内完成，不允许漏掉唤醒。读取、Snapshot、订阅、重连都只恢复客户端数据，绝不启用队列。进程启动时所有 Session 的 QueueMode 初始为 Paused；复制出来的会话也初始为 Paused。

Failed 和 Interrupted 后暂停该 Session 的 Queue，保留后面的输入，避免配置错误导致整条队列逐条失败。resume 或真正的新消息入队可以重新启用调度；重复确认同一个 MessageId 不能启用调度。reservation 释放只唤醒已经 Enabled 的 Session，不能越过 stop 或失败留下的暂停。

取消和暂停必须是两个不同的命令：

- session/cancel { message_id } 只取消这个活动 assistant Message。QueueMode 不变，执行结束后自动 wake(session_id)，所以后面的 queued Message 会继续执行。
- session/stop { root_id } 暂停 root 及子 Session 的 Queue，取消活动执行但保留所有 queued Message。stop 完成后，session/resume 或新的有效提交才可以重新启用；stop 正在收尾时拒绝新提交。

此前 Web 的取消按钮误用 session/stop，导致“两条消息，取消第一条后第二条不触发”；当前已改为 session/cancel。重构保留这个修复。暂停整个 Agent 树的操作继续使用 session/stop。回归测试覆盖：取消第一条后第二条自动领取；stop 后第二条保持排队；resume 后第二条领取；失败后第二条保持排队。

## Message 和 Part 的语义

一次普通提交产生两个 Message：

1. 客户端先创建 user Message，并以其 MessageId 作为幂等提交 ID。
2. 调度器领取后，在同一事务中创建 assistant Message，设置 user 的 Claimed，并让 assistant 的 reply_to 指向 user。
3. assistant 的所有文本、思考和工具调用按输出顺序追加到同一个 Message.parts 数组。
4. 结束时只更新 assistant 的 Execution；不再创建 Output、Summary 或 Preview 实体。

未领取的 user Message 没有 assistant Message，因此它自然是队列项。取消或中断一个没有任何 Part 的执行，仍保留一个有结束结果的 assistant Message；前端渲染结果行，但因为没有可操作 Part，不显示空 action bar。

history_seq 仍然和 queue_order 分开。排队中的输入没有 history_seq，领取时才进入模型历史；前端可按现有规则把排队输入显示在历史之后。它们分别是持久历史顺序和 FIFO 顺序，与 Part 编号无关。

Part 顺序只由数组位置表达，不增加 seq、response_seq、Step 或响应分组实体。Provider 适配器也按此顺序转换：遇到 Tool Part 时写出该调用及其结果，再处理下一个 Part；只做目标协议要求的相邻内容封装。不再尝试恢复旧 Step 的批量工具调用分组，也不增加工具依赖图。这是本次明确接受的请求重建方式变化，需要用各 Provider 的工具请求构造用例验证；不能声称与旧请求逐字等价。

## 流式内容与确认

Running Message 可以同时有已确认前缀和临时尾部；不能由 Running 推断所有 Part 都未确认。

- SQLite 中只存在已确认 Parts；Runtime 的 temporary_parts 只保存当前尝试的未确认尾部。
- 对外 Message.parts 等于已确认前缀加临时尾部。普通 Part 身份在确认前后不变；失败尝试的 PartId 作废，重试生成新的 PartId。
- 一次确认原子写入完整模型输出和工具结果、消费关联、Provider 私有数据及用量，再清空对应临时尾部。下一轮请求只在确认后开始。
- 模型重试、取消或失败时撤掉尚未确认的尾部，保留已确认前缀，并发布完整的 message_upsert。已执行过的外部工具副作用不能因此自动重放。
- 客户端收到 message_upsert 后，以服务端给出的完整 parts 数组为准：缺失 Part 删除，保留 Part 按 ID 更新。不能只追加，也不能只合并已存在的 ID。
- Snapshot 与 Change 共用同一顺序发布边界；旧连接的事件不得污染新 Snapshot。终结后忽略该执行的迟到流式事件。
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

确认 Part 时一起保存私有载荷。失败尝试的私有数据随临时尾部一起丢弃。续接只使用 route/protocol/model 匹配且上下文前缀未改变的数据；摘要替换前缀后，旧前缀产生的续接数据全部失效。切模型或提供商时清除上下文中的旧续接数据，不能切回后自动复用。Copy/Fork 不复制私有载荷，只从可读历史重建上下文；不能用 Reasoning.text 伪造签名或加密块。正常重启可以使用匹配的已确认载荷，不能一概当临时缓存丢弃。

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

## Copy、Fork 和摘要

Fork 只接受 Message 边界，不提供 Part 或旧 Output 边界参数。这是明确的能力取舍，不再为精确到执行中间的 Fork 增加字段。普通 Copy 仍复制全部持久历史、排队和撤回事实；来源有活动执行时返回 Busy，不复制临时尾部。

- 用户 Message 的“从这里分支”：复制该用户输入之前的完整历史，打开新 Session，把该输入恢复为可编辑草稿；点击发送后才执行。
- assistant 的“重新生成”：复用同一个分支实现，复制其关联 user Message 之前的历史，把原用户输入（包含图片）作为新 Message 入队，然后执行。旧 Session 和原回答保留。
- 重新生成按钮使用刷新图标，指向明确的 user Message；没有对应输入的 system/compaction Message 不提供此操作。重试请求复用同一个新 SessionId 和提交 MessageId，避免重复分支和重复入队。
- 普通 Fork 不启用调度；重新生成包含用户明确发起的新提交，因此可以启用新 Session 的队列。

复制过程中为每个 Message 和 Part 分配新 ID，并完整重映射 reply_to、source、消费关系、工具结果中的结构化消息引用和摘要覆盖范围。不能全局替换任意工具参数或正文中的 ID 字符串。引用没有被复制的 Message 时保留历史来源；不能留下指向不存在本地执行的 Claimed 关系。选取前缀时一并保留其中工具结果已消费的输入消息。

摘要是 kind=compaction 的 system Message，或当前 assistant Message 中的 Summary Part。两者都必须记录 covered_through，确认后才能替换模型上下文前缀。浏览器历史不会因为摘要而删除原始 Message。

Copy 保留完整 assistant Message 的实际结束结果、已确认 Parts 和统计。Fork 不从 assistant 中间截断，因此不新增 Truncated 路径；任何已取消或失败的 Message 仍按其实际结果复制。摘要只有在其插入点及覆盖前缀都位于复制范围内时才保留。

## SQLite 设计

消息相关表只有一套事实源；项目、设置等无关表保持原职责：

    messages(
      id, session_id, role, kind, history_seq, reply_to, source,
      queue_order, delivery_kind, delivery_by, delivery_at,
      execution_kind, started_at, finished_at, result, usage,
      created_at
    )
    message_parts(
      id, message_id, position, kind, payload, provider, covered_through
    )
    sessions(...)

position 只用于数据库恢复数组顺序，不进入核心 Part 或公开 DTO，不承载响应分组、执行阶段或 Fork 边界。provider 只供内部载荷读写，查询公开 DTO 时不读取它。实现可以把 Delivery 和 Execution 拆成内部列或约束表，但协议和核心仍只暴露一个 Message。不要保留 turns、entries、previews 三套并行事实源，也不要把所有 Parts 塞进一个可整体替换的 JSON 字段。

必须有数据库约束或同等事务检查：

- 每个 Session 最多一个 Execution::Running 的 assistant 或 compaction Message。
- Part(message_id, position) 和 PartId 唯一。
- history_seq、queue_order、时间和用量单调。
- Claimed、Consumed 的引用目标存在且不可跨 Session 误用。
- 终结 Message 不再接受 Part 或用量写入。

启动时把所有 Running Message 一次性改为 Interrupted；不恢复模型调用，也不重放外部工具副作用。删除 Session 时先取消并等待 ActiveExecution，再原子删除消息和 Parts；其他 Session 的历史 MessageRef 保留为不可执行引用。

## Runtime 和协议

Runtime 只维护：

    struct ActiveExecution {
        message_id: MessageId,
        cancel: CancellationToken,
        model: ModelClient,
        temporary_parts: Vec<Part>,
    }

执行循环只有一条主路径：

    领取 user Message
    → 创建 assistant Message(Execution::Running)
    → 准备上下文
    → 请求模型
    → 确认 Text/Reasoning 或 Tool Part
    → 继续下一轮或结束 Execution

取消只触发 token；当前模型或工具退出后统一写入 Finished { result: Cancelled }，然后唤醒同一 SessionQueue。stop 禁止新的领取并取消现有执行，resume 重新启用调度；Pending user Message 不丢失。cancel 和 stop 不能共用前端入口或后端命令。

Snapshot 直接返回 messages；消息 Change 只保留 message_upsert 和 message_delete，不设计 Part delta 协议。message_upsert 携带该 Message 的完整当前状态，流式期间按现有批处理节奏合并发布；无需重发整个会话。已存在的项目、Session 元数据与删除通知继续保留。完整 Snapshot 永远可以恢复客户端，不依赖之前收到的流式事件，也不改变服务端调度状态。

请求边界同步改为：

- session/send { message_id, parts, in_reply_to }
- session/cancel { message_id }
- fork { message_id }
- regenerate { assistant_message_id, destination_session_id, input_message_id }
- Agent 工具参数使用 MessageRef

本次不提供旧数据库、旧协议的兼容层；新版本只使用新 schema 和 DTO。遇到旧 schema 明确拒绝打开，要求使用新的 data-dir；不自动删除或覆盖原数据库。协议文档、CLI 和前端在最终交付中一起切换，不保留长期双写或双读。

## 落地顺序

最终交付采用整体切换。下面是实现依赖顺序，不是逐步发布或逐步改库顺序；不再承诺每个跨层中间编辑都可以启动。准备工作和局部纯函数测试保持可验证，最终全链路完成后才替换运行中的版本：

1. 在 ash-core 定义上述类型、不变量和纯状态转换测试；先固定取消、队列、Agent、Copy/Fork、摘要和图片的可观察行为。
2. 定义新 SQLite schema 和 Store，用独立临时数据库验证队列领取、确认和恢复，不切换旧版本仍在使用的数据库；不迁移临时 Preview。
3. 重写 Store：领取、提交、取消、恢复、消费和用量确认全部以 MessageId/PartId 为参数，并删除 Turn/Entry 查询。
4. 重写 Runtime/Engine/Committer/ToolContext/Reservation，保留一个 ActiveExecution，所有提交保持原子事务。
5. 重写 Web DTO、RPC 协议和前端 Store；客户端只维护 Map<MessageId, Message>，组件直接渲染 Message。
6. 实现 Message 级 Copy/Fork 和重新生成，切换 CLI、Provider 和 Agent 上下文，并更新协作文档；图片 Composer 单独验收。
7. 删除旧类型、旧事件和查询分支，运行完整测试与 Web 回归；最终使用新 data-dir 启动验收，再整体交付。

重构期间不新增通用事件回放、JSON Patch、Operation、Run、InteractionView 或消息总线。每个抽象都必须直接解决当前的持久化、调度、协作或渲染问题。

## 不变量和验收

- 同一个 user MessageId 重试只确认同一提交；内容变化返回冲突。
- user Message 在领取前没有 assistant Message；领取与创建 assistant 是一个事务。
- 用户和 Agent Message 共用同一 SessionQueue；没有第二条 Agent 队列。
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
- Fork 只有 Message 边界；重新生成复用分支流程，保留原会话，不提供 Part Fork。
- 图片选择、粘贴、拖拽、Provider 转换和不支持错误均可见且不丢数据。
- cargo test --workspace
- cargo fmt --all -- --check
- cargo clippy --workspace --all-targets -- -D warnings
- Web typecheck、构建、消息渲染、队列、稳定 DOM、图片和协作回归测试。

这份设计的边界很窄：Message 是历史身份，Part 是内容，Delivery 是输入投递事实，Execution 是 assistant 的运行结果，ActiveExecution 是运行时句柄。除此之外不再引入一层代表“这次交互”的对象。
