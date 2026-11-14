# 协作契约

Session 保存 parent_id/root_id；单 Runtime 独占投递、调度、等待、取消和权限校验。
Agent 只在执行 Message 时运行，空闲会话仍可持久接收输入。Message 保存正文，Received Part
保存本地输入的接收位置；工具结果只返回操作信息，不夹带其他 Agent 的报告。

## 受信程序入口

持有 App 的受信 Rust 程序通过 `App::collaboration(owner, source)` 使用 typed 创建、Followup／Inject、
查询、等待与中断；与模型工具共用同一关系／事务／调度内核，不伪造 ToolContext 或工具 Part。
source 是 owner 的真实已接受输入，只作因果来源；授权来自私有宿主句柄，不从消息正文或 ID 推导。
宿主代表 Session 发起操作，来源投影不证明模型生成了请求。当前不向 RPC 开放任意宿主身份构造。

宿主 mutation 使用 owner 范围的 OperationId，同身份同参数返回原收据、改参冲突；接受 ledger
持久至 owner 删除，target 删除不清收据，重放不重建子 Agent、不重新启动或改投当前 Branch。
创建／首输入／Bot 原请求关联同事务；中断绑定接受时的 execution，重放不能取消后续任务。
程序 wait 是有界进程内等待，不占模型／工具许可、不改变执行并发账本，取消不取消目标；持久
Workflow 等待另行建模。完整公开 API、保留期与示例见 [程序协作](docs/programmatic-collaboration.md)。

## 工具

| 工具 | 参数 | 行为 |
| --- | --- | --- |
| spawn_agent | name、message、profile?（default/explore/review）、request_id? | 根创建直属子，必带名称和首任务；省略 Profile 固定使用 default，不继承协调 Profile；事务返回 agent_id/message_id |
| send_message | agent_id、message | 向父或直属子投递 Inject 输入；入队即返回 |
| followup_task | agent_id、message、request_id? | 根向直属子投递 Followup 输入；可继续使用已有子 Agent |
| wait_agent | agent_ids?、timeout? | 等待输入或任一目标就绪；返回原因和状态，不消费正文 |
| list_agents | 空对象 | 查询自己、父和直属子；不启用调度 |
| interrupt_agent | agent_id | 根停止直属子并等待收尾，保留会话、历史和排队输入 |
| bot_reply | request_id、message | 仅已注册 Bot 根可用；宿主解析已认领的原始通道请求，持久保存回复意图，不猜测目标 |

普通根可用六个工具；子仅可用 send_message、wait_agent、list_agents。新 Profile 的工具选择
仍可从角色上限中收窄，不能扩权。Bot 默认不选 wait；完成报告自动授权另起协调轮次。
工具根据可信 ToolContext
构造来源，每次调用验证当前执行与关系。历史来源、Copy 和 Agent 概览不赋予控制权。
根不能向无关会话发送，子不能继续创建子树。所有 Agent 共用工作目录，不提供文件归属或隔离。

spawn_agent 的 name 必填且非空，简短稳定地表达可复用职责（如“协作模块开发”），写入现有
Session.name，不要求唯一；profile 约束能力，message 描述首任务。后续寻址仍使用 agent_id，
名称不替代身份，也不新增 purpose 或数据库字段。

spawn 的会话和首输入身份、send/followup 的输入身份由当前工具 PartId 稳定导出；同一调用重试
返回同一事实，改变参数会冲突。不同工具调用创建不同输入，不接受模型指定来源或通知返回地址。

## 委派策略

协作提示词要求按实际收益选择委派，而不是因为工具可用就创建子 Agent。考虑任务交接、重复探索和
结果整合的成本；普通执行 Profile 将简单、紧耦合和阻塞眼前下一步的工作留在本地。Bot 等纯协调
Profile 仍委派项目工作，但按完整任务组织，不机械地为调查、实现、验证各建一个子 Agent。

相关工作与已有子的职责、上下文及 Profile 匹配时，优先 followup_task 复用；职责不同或需要独立
视角时再创建新子。名称描述职责，不照抄单次任务或按阶段命名。委派时提供清晰边界与必要上下文，
不重复执行已委派的工作，并行修改避免文件交叠。
父继续处理不交叠的工作，仅在下一步需要报告时等待；Bot 保持不等待、由报告触发后续协调的策略。
这些是模型的决策指引，不改变工具权限、调度或数量限制。

## 输入与调度

| 投递方式 | 空闲时 | 执行中 |
| --- | --- | --- |
| Followup | 授予调度资格，作为下一次执行的首输入 | 保留在队列，等待下一次执行 |
| Steer | 授予调度资格，作为下一次执行的首输入 | 下一次正常模型请求前接收 |
| Inject | 持久保留，等待可启动的输入或显式 Resume | 下一次正常模型请求前接收 |

用户、CLI 输入、spawn 首任务和 followup_task 默认为 Followup；send_message 与普通会话执行完成通知为 Inject。
已注册 Bot 根的终态报告作为 Followup 持久入队，但仅在 Bot 启用且没有 Stop/失败/重启暂停时
授予调度资格。进度消息保持 Inject；Closing 不重新打开。Bot 委派必带原始 request_id，
关联与子任务输入同事务保存，报告按执行实际认领/消费的任务恢复请求引用，复用子 Agent 不覆盖路由。
详见 [Bots](docs/bots.md)。
来源 InputOrigin 和投递 InputMode 分开建模。运行中只能接收 Steer 和 Inject，Inject 不启动其他任务。
用户可将已排队的 Followup 提升为 Steer，提升绑定当前执行；执行结束或恢复时未消费的提升回退
为 Followup。原始提交模式不可变，同身份重试仍按原始请求比较。显式 Resume 一次性允许只含
Inject 的队列启动；存在非 Inject 输入时优先以最早的非 Inject 为首输入，否则以最早 Inject 启动。

工具批次闭合后、请求模型前，执行按 QueueOrder 预留有界输入；Received 仅引用本地 MessageId。
候选状态包含输入和最新有效 Context，预算校验及必要压缩成功后，Received、Parts、用量和
Consumed 关联在同一事务确认。确认失败释放预留，正文仍 Queued；确认成功后不重复接收。
首输入沿历史主链认领，后续输入在执行内接收，不各自启动一个新执行。

正常无工具最终回复经 Runtime 串行收口，从 Open 变为 Closing，不再读取待接收输入或请求模型。
最终回复生成期间到达的输入保留在队列中；Followup 和 Steer 授权下一轮，Inject 不重开执行。
取消、失败、截断或显式 Yield 不因新输入隐式重试。Stop 和重启暂停不会被通知回调解除。
Resume 明确授权处理已有输入，包括只有 Inject 的情况。CLI drain 不等待空闲 Inject 队列。

LoopControl::Yield 保留为公开工具扩展能力；内置协作工具当前不产生它。它在工具批次确认后结束
当前执行，不承担等待或接收报告的职责，历史 MessageResult::Yielded 保持原语义。
MessageResult::Preserved 只用于 Edit 物化的历史前缀，明确不是执行结果；旧执行记录及其
Delivery、时间和用量均不迁移、不改写。

ContextUpdate 继续按已有 prepare 生命周期维护可覆盖状态，不进入邮箱，不因读取而清除。
wait 不替换插件机制；准备观察、revision、能力更新及确认路径继续使用现有 Extension。
Collaboration 只在执行开始安装协作工具，不再每轮注入 Agent 概览；当前状态由 list_agents 或 wait_agent 查询。
历史 ContextUpdate::Agents 仅通过 schema 15 → 16 离线迁移转换为明确标注非实时的历史 Text；
运行时不再保留该类别，不从当前会话状态重建历史概览。

## 等待

wait_agent 是执行内临时注册，不持久化。timeout 默认 30 秒，允许 1–300 秒；显式目标固定为
注册时的直属子，最多 200 个且不重复；不传目标时固定选择当时运行或有非 Inject 输入的直属子。
目标删除返回 deleted；旧结果不会覆盖目标当前 running/queued 状态。

返回 reason 为 input_available、target_ready、timed_out 或 no_targets，附目标状态元数据。
当前会话任意待接收输入会结束它的全部等待，包括同一工具批次稍后注册的等待；正文随后经
Received 统一接收。任一目标就绪即可结束，继续等其余目标时需再次调用 wait_agent。

等待不占模型或普通工具许可。最多 32 个等待执行和 32 个可运行执行，总活动执行不超过 64；
同一执行的并行等待共享一个名额。取消、超时和执行结束只移除等待，不取消子执行；Stop、
interrupt_agent 等显式操作才控制目标执行。重启不恢复旧等待。

## 完成通知

每个普通子执行产生一次 Inject AgentFinished 输入，不按收到的每条请求分别回送。
执行终态与通知入队为同一个 SQLite 事务，通知身份由执行 MessageId 稳定生成。
返回最终文本、图片和工具附件的有界内容，省略时明确标记，不回送推理和完整工具日志。
执行结束不代表业务成功。手动压缩不产生通知。

完成事务使用父会话当时所选分支；已经投递的通知保留在原分支，不随选择迁移。
父会话已删除时不建立悬空通知。恢复只处理本次从 Running 封口为 Interrupted 的执行，
不扫描全部历史补发。原始来源删除不会删除已投递正文，也不撤销其历史来源标记。

## 历史与展示

快照提供有界消息、队列和通信预览；Received 只含身份。消息概览的 user_receipts 只投影真实
用户输入的接收 Part、位置和身份，Web 按会话批量读取并直接展示这些用户输入；纯 Agent 接收
仍在过程内按需展开，正文与图片仍属于原输入。通信预览、主链历史和 Received 引用共享同一
Message 事实；消费更新不重投递，重连不重新入队。
来源展示使用 typed origin，不能解析正文 XML 猜测作者。

Fork 共享同 Session 历史，队列不转移。Regenerate 仅允许原首输入为本人输入的执行，并只重新
入队该首输入；后续已接收输入不重排。Edit 本人已消费输入时，在消费执行父节点后分支，按所选
路径的接收 Part 精确保留该输入之前的已确认前缀；同一 receipt 只保留位于其前的输入，前缀为
空时不物化 assistant Message。新前缀使用全新 Message/Part 身份、不携 provider、usage 为零，
终态 Preserved 表示历史物化而非一次执行，且开始与结束时间相同、不虚构耗时。原输入及其
Delivery 不动，旧分支、后续输入和消费关联保持原样；编辑只返回草稿，不重新入队。通知首输入
的执行不能重新生成。编辑 Claimed 首输入仍在其之前分支并返回草稿，同样不改写原执行。

Copy 生成独立根，复制完整持久事实并重映射本地 Message/Part/Branch、Received 和摘要游标；
外部来源只保留历史身份，不复制控制权、子树、调度资格和等待。删除原来源后副本仍能重放图片。
所有历史操作均不回滚已经发生的文件修改和外部效果。

## 调用示例

根可并行调用 `spawn_agent({"name":"输入链路审查","message":"检查输入确认链路","profile":"review"})` 与
`spawn_agent({"name":"模型协议探索","message":"检查模型适配器","profile":"explore"})`；每次返回
`{"agent_id":"<SessionId>","message_id":"<MessageId>"}`，仅表示创建及投递成功。
随后调用 `wait_agent({"agent_ids":["<A>","<B>"],"timeout":30})`。
若返回 `{"reason":"input_available","agents":[{"agent_id":"<A>","state":"idle"},
{"agent_id":"<B>","state":"running"}]}`，正文会经 Received 进入下一模型请求；
之后只对 B 再次等待。最终业务是否通过仍由报告正文与证据判断。
省略可选参数即可使用默认值，不能用空字符串代替未提供的 profile。
