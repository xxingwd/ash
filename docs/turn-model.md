# Turn／Item 事实模型契约

> 本文仅记录已退役的 Turn 模型。当前存储见[会话设计](flat-session-design.md)，版本要求见[切换说明](../MIGRATING.md)。

## 1. 唯一事实与身份

| 概念 | 所有事实 | 不拥有的内容 |
| --- | --- | --- |
| Session | 定义、产品／环境绑定、协作控制域、选定 Branch | 另一份执行状态或正文 |
| Branch | 历史端点、原始提交顺序的分配范围 | Git 分支或独立输入内容日志 |
| Turn | 一次待执行／已执行轮次、前驱、真实结果／用量、消费检查点 | Assistant Message 包装或视觉过程组 |
| Item | 属于一个 Turn 的稳定身份、有序强类型内容 | 自己的排队／执行生命周期 |
| Message Item | 可信作者／来源、有序 Content、可选原始提交元数据 | followup／steer 等消息子类型 |
| Content | Message 内的文字／图片及必要附件元数据 | 独立持久 Input 实体或另一执行身份 |
| ModelItem／ModelContext | 请求准备时派生的模型序列、窗口与续接状态 | 持久内容、队列、生命周期或完整历史统计 |

Item 全局稳定寻址，在一个 Session 内恰有一个所属 Turn；不设 Turn—Item 多对多表。
消息体保存一次。临时 reservation／候选可持引用或共享值，不因此创建第二份持久正文。
临时 AI 输出仍由 Runtime 持有，确认后才成为不可变 Item；已接受输入的内容可以已持久化，
但这不证明模型投影已消费、更不证明 Provider 收到请求。

引用是不同代数分支，不以可空字段拼出任意组合：

- **TurnRef**：`session_id + turn_id`，指整个轮次，不等于消息内容。
- **ItemRef**：`session_id + item_id + optional content_index`。不包含固定 owner TurnId，
  因为尚未消费的输入可能在确认时从 Pending Turn 移入活动轮；可查询当前 owner。
- **Content selector**：指不可变有序 Content 中的索引，不另设 Content 实体或 ID。
  引用图片不能悄悄扩大成整条消息；附件 URL 同样按 Item 与 Content selector 校验。
- **TurnCursor**：`EndOfTurn { turn_id } | ThroughItem { turn_id, item_id }`。前者只指已
  Finished 轮次的固定末端，允许独立压缩在尚无 Item 时就失败；后者是一个已确认、包含式
  Item 端点。Turn 的固定 parent 使用这一代数，不以可变的“当前最后一项”代替。
- **SliceRef**：`session_id + TurnCursor`，内联表示已证明的历史选中范围，不新增 Slice
  实体或执行。通用引用区分 Turn／Item／Slice；whole Preserved 引用不能扩大成原整轮引用。
- **Item selection**：内联的有序非空 ItemRef 列表，用于旧 Received Part 所指的精确消费
  批次；只含该 receipt 的原 input_ids，不含前后工具／其它输入。不是新增 Receipt 实体、
  多对多归属或独立身份；Preserved receipt 的截断只映射其已证明的输入子集。
- **InvocationRef**：`session_id + turn_id + tool_item_id`，仅表达受信工具调用来源，保留
  当前 ToolContext 已知的执行与调用身份。它不是 Item 所属关系或必须已确认的外键；
  即使该工具 Item 最终未确认，来源仍能指出原调用 Turn，不能只保 ItemId 丢失关联。

Branch 的当前活动头可以指 Running Turn 供 live 观察，但这不等于已固化的 EndOfTurn；
后继 parent／固定分支端点须使用合法 cursor。分支操作按原控制路径先停止／封口活动执行，
再得到稳定末端；空失败轮也保留真实身份、结果与前驱，不补造 Item 或跳过该执行。

一个 Turn 可包含多次模型调用／重试、工具批次、输入接收和自动摘要；它不是一次 Provider
message 或 Workflow step。模型协议继续在 ash-protocol 翻译角色及工具交换，不要求一个
Item 对应一条 API message。`Input` 作为入口／模型内容参数仍可使用，不成为持久 Input 表。

## 2. Turn 状态矩阵

以下是状态字段约束；当前公开事实模型使用这些状态：

| 状态 | 必要事实 | 可进入历史／执行 | 允许变化 |
| --- | --- | --- | --- |
| Pending | 首 Message Item；原始提交元数据；parent 尚未绑定 | 表达队列，不构成运行资格 | 授权准入、撤回、临时提升绑定 |
| Running | Conversation／Compaction 种类、固定 parent、开始时间、已确认 usage／消费检查点 | 只能由 Runtime 最终准入 | 候选确认、结束；Open／Closing 是活动控制态 |
| Finished | 原运行种类、原开始时间、结束时间、真实 result／usage／检查点 | 真实执行的不可变结果 | 不回 Pending；新尝试须明确新身份 |
| Withdrawn | 原 Message Item／提交身份、撤回时间 | 未运行、不入队、不显示 Worked | 精确重试仍返回本事实，不重新创建队列 |

Pending／Withdrawn 没有虚构开始时间、执行结果或零值 usage 来冒充执行过的 Cancelled。
Withdrawn 保留 Item owner 和原正文，不能删除 Turn 留孤儿，也不能继续以 Pending 参与调度。
Stop 不撤回普通队列；关闭、暂停和重启不把 Pending 的存在转换为启动许可。

Running 的 Conversation 有首条输入；独立手动压缩经明确操作直接建立 Compaction Running，
没有伪造的用户消息或普通队列。自动 Summary 是原 Conversation 内的 Item，不新增 Turn。
完成的失败／取消／截断／Yield 仍按原策略处理；此模型切换不顺带改退出码或自动重试策略。

首条输入和 Pending Turn 在同一事务创建。Pending 不把提交时的 branch head 当成未来
历史前驱；准入事务才读取当前合法分支端点并固定 parent。首条输入若已进入一个最终失败／
中断的真实 Turn，未前移消费检查点也不是把它自动重新排队的许可；正文留在该终结轮次。

## 3. 原始提交、提升与消费

Message Item 的可选原始提交元数据保存 `original_branch_id / original_mode / queue_order /
created_at`，作者／来源与正文也不可因提升改变。它用于精确重试与来源，不是一套独立队列。
Pending 排序由其首消息的原 queue_order 派生，不在 Turn 和另一输入实体各保存一份队列事实。
候选选择仍服从当前许可：普通 queued 准入只选可启动的 Followup／Steer；明确 Resume 优先
选择这些输入，仅在无此类输入时才允许 Inject-only 队列。不是无条件按最早 Pending 启动。
先提交的 Inject 可在较后 Followup 已准入后于安全边界接收；轮内位置按实际接收顺序，
不把 ingress queue_order 当成模型历史顺序或消费水位。

普通提交以稳定 ItemId 为幂等身份。首次 Pending TurnId 可由该 ItemId 的 UUID 在独立强类型
命名空间确定；不是把 TurnId 声明成 ItemId 的类型别名，也不为原 Pending 新设别名记录。
重放比较原 branch／mode／来源／reply-to／正文，返回同一 Item 的当前事实与 owner，不能
把“当前 owner 已改变”误判为改变原请求，或重新创建已经消解的 Pending。

| 操作／先后 | 接受／候选阶段 | 确认后的事实 |
| --- | --- | --- |
| 普通 Followup | 首 Item＋Pending；根据来源提出启动意图 | Runtime 授权后准入 Running；不因排队直接执行 |
| Steer／Inject 向当前 Open 轮次接收 | Pending 保正文，Runtime 临时 pin／reserve 原 Item | 消费确认时移动原 Item 到当前轮的有序位置 |
| 已排 Followup 提升 | pin 当前精确 Running Turn，不改原提交 Followup | 同上；不是复制正文或启动第二轮 |
| 候选／消费确认失败 | 不改变 owner／检查点，不删除 Pending | 原输入仍在原 Pending，遵守当前停止／暂停许可 |
| Closing／目标结束先胜出 | 不准新 reservation；释放未确认 pin | 原始模式保留；是否下轮准入仍看原规则与当前授权 |
| 尚未 reservation 的输入撤回 | Pending → Withdrawn | 原身份可重放，不再参与队列 |

reservation 已建立时仍拒绝撤回（Busy）与重复提升（Conflict），不能通过移动 owner 绕过
原取消／预留边界；只有成功的消费事务或原有释放路径能结束 reservation。

成功接收提交在**同一 Store 事务**完成：验证活动 Turn／Open 资格及 reservation → 验证原
Item／顺序／候选 → 将原 Item 移入活动 Turn → 删除从未执行且已空的 Pending → 确认其余
候选 Item／usage／消费检查点。移动只改变未消费输入的归属与流位置，不改正文、ItemId 或
原始提交元数据；确认后内容及顺序不可改，不复制输入或保留第二套认领／投递状态。

`consumed_through` 指向模型投影已接纳的最后一个入站 Message Item，是确认事实，不是
Provider 接收回执。首输入进入初始候选时也要确认这一边界；后续接收按同一检查点推进。
尚在其它 Pending 中的输入不通过序号比较被误算为已消费；候选内容和检查点不能分开提交。

raw Steer 与被提升的 Followup 不合并为一种“持久模式”：raw Steer 目标结束后仍保持原
Steer 意图，可按既有规则参与后续准入；未消费的提升回到原 Followup。Inject、进度、查询、
重连不解除暂停或重启屏障。Bot 的 enablement／grants 与 Goal 的修订／有限进程 grant 继续
由同一 Runtime 复查，最终准入与必要报告保持原子；消解空 Pending 不扣已执行轮数。

已消解、从未运行的 Pending TurnRef 查询可以 NotFound，不能静默跳转到另一真实执行。
稳定 ItemRef 可以查询当前 owner。原操作收据与 Bot／协作请求使用稳定 Item 身份核对，不
因丢回复、提升或 owner 变化而重复派发；已有输入重放从不赋予新启动资格。

## 4. 内容、来源与公开边界

Message 的作者／来源至少区分本 Agent 正文、人类、渠道、Goal 宿主输入、其它 Agent 消息、
Agent 结束及请求取消通知；真实引用来自受信入口，不从文本标签或模型参数推导授权。
本 Agent 正文投影为 assistant；入站普通输入／Steer／Inject 使用相同消息内容类型，来源
包装与模型 role 由适配规则生成。来源不等于角色，消息的模式不改变 Provider user role。

目标 Item 的 body 保留 Message、Reasoning、Tool、Context、Summary，以及内部 baseline／
响应结束／continuation-reset 等必要强类型。Tool 的公开 preview 与私有参数／输出分开，
Provider continuation 留在所属 Item 的私有数据，不能进入公共概览或成为事实来源。

初次迁移不强行归并所有连续 AI Text／Image：旧输出 Part 可各成为带单个 Content 的
Message Item，保留稳定节点和精确引用；入站旧 Message 则用一个 Message Item 保其全部
有序 Content。气泡可在 UI 组合，不以视觉分组要求新增持久容器。不能为减少行数改变响应／
上下文／工具顺序，或让文字与图片附件重排；Image 的现有必要元数据不能因换类型丢失。

## 5. 分支前缀与真实用量

Fork 及轮内 Edit 使用已确认的 TurnCursor。保留原 Turn 的历史前缀时，只建立新分支端点／
后继 parent cursor，不插入一个假的成功 Turn，不复制一套 Item。查询按 cursor 返回选中
slice；不完整 slice 不是新执行，不能显示自己的 Worked／执行耗时或新增 usage。

原 Turn 保留其真实开始／结束／usage。部分前缀不能按字符／Item 数估算 token，不能直接
把原整轮 token 当成该前缀消耗。原触发输入和 cursor 范围内早先接收的消息仍按原轮的历史
exchange 投影一次，不能当成后继 Turn 的新首输入。后继首输入只来自自己的 Item。

旧 Preserved 的转换先从其 parent 触发输入的 Claimed owner 定位原真实执行，再按原位置
验证前缀；不得仅凭正文相似猜来源。允许差异限旧实现明确规定的 PartId 重编号、provider
清除、最后 Received 的原输入批次截断，以及自身摘要覆盖引用的对应重映射。只有证明前缀
关系才生成 cursor 和旧克隆 ID → 原 Item／Content 的迁移映射，不创建 Preserved 执行。
不能证明时，离线预检明确报告未支持事实并拒绝 apply，不丢弃、猜映射或静默改成执行成功。

普通 Fork 共享已确认 Item；独立 Copy 按现有边界复制为独立会话并统一重映射内部引用，
不复制启动权／Goal grant／资源所有权。Copy 的真实历史用量依原契约保留；非执行前缀不
重复贡献用量。分支继承／Copy 的 provider 失效边界继续生效，不能因去掉旧克隆恢复签名。

Summary 覆盖是已确认 cursor，包含式边界具体到 Turn／Item；内部模型窗口仍保存响应边界
和冻结 baseline。成功 Summary 与新 baseline 同确认后安装；失败／取消不安装，不消费
未确认输入。不把入站 Item 的提交时刻当作其进入模型历史的位置。

## 6. schema27 身份与引用转换

| 旧身份／事实 | 目标 | 校验 |
| --- | --- | --- |
| 真实 Assistant／独立 Compaction MessageId | 同 UUID 的 TurnId | 不为两者再创建持久 Assistant Message |
| queued／withdrawn 输入 MessageId | 同 UUID 的 Message ItemId＋首次 Pending／Withdrawn Turn | 保留原提交及正文；不是创建真实执行 |
| Claimed 首输入 MessageId | Message ItemId，归原真实 Turn | 原请求重放仍查 Item，历史前驱不重复计入 |
| 消费于 Received 的输入 MessageId | 同 UUID 的 Message ItemId，放到接收位置 | 展开 input_ids 原顺序，只存一次正文 |
| 输入 Text／Image PartId | 对应 ItemRef＋Content index | 保选择范围／图片身份，不扩大成整条输入 |
| 输出 Text／Image／除 Received 外的其它 PartId | 通常同 UUID 的 ItemId；与输入身份冲突时使用固定命名空间 UUIDv5 | 输入幂等身份不变，所有来源／证据／摘要引用统一映射，不复制正文 |
| Received PartId 引用 | 按原 input_ids 排列的内联 Item selection | 删除旧 receipt 容器但保精确批次；不能拓宽为整轮／此前全部内容 |
| Preserved Message／克隆 PartId | 已证明的原 TurnCursor／Item／Content 引用 | 不新增执行、不重复输入／usage |
| Reply／Agent 来源／请求／Goal／摘要引用 | TurnRef、ItemRef／Content selector、Item selection 或内联 SliceRef | 按旧实体角色解析，不能全局改字段名；whole Preserved 只映到其已证明范围 |

旧 Summary 的 covered_part 若指 Received，覆盖端点是该批次最后一个已接收 Message Item；
引用该 Received 本身作为证据则只选择该批输入，不把历史覆盖前缀当证据范围。前者是覆盖
cursor，后者是内容引用；验证 selection 的每个 Item 在原轮已确认消费、同轮有序且属于合法
控制域，不把“可读取输入正文”当成它已经消费。迁移器用旧 receipt 确认事实建立精确选择，
不猜批次；目标不另存 batch ID 或第二套消费收据来重复证明迁移时已确认的选择。

**provenance 与已确认证据必须分开验证。** 当前 Goal 操作可先提交，`updated_by` 工具 Part
尚未确认，之后甚至永远不存在于持久 Parts 中。这是合法来源，不是可修复的外键损坏。
来源保留 InvocationRef 的原 TurnId 与稳定工具 ItemId，允许暂未／最终无法解引用；不删除
来源，不造一个已确认工具 Item，也不通过只保 ItemId 丢掉已知执行关联。其它受信来源引用
同样按其原确认边界解释。相反，Completed evidence 必须解析到当前控制域
内的已确认 Turn／Item／精确 Content／Item selection／已证明 Slice；未确认／不存在的引用不能成为完成证据。
旧 evidence 若指整个 Preserved，保留其精确 slice cursor，不能改成包含原后续输出的整个
TurnRef，也不能把合法前缀证据静默删掉。InvocationRef 本身不能证明已确认；Slice 仍须
验证确认边界和控制域，不取得新权限。

映射在离线工具中有来源／目标验证与诊断，不保留第二套在线 Message／Turn 双写或永久
别名注册表。已有 schema27 的约束、真实正文／图片、模式、消费、已确认内容和必要引用
必须逐类转换；结构切换的中间版本为 schema 28，最终目标为 schema 40，停机、锁、预览、备份和拒旧规则见迁移指南，
不自动操作用户库。

## 7. 读取与后续切换门槛

当前读取使用 Turn 概要、Item 有界概览和单项详情；工具／文件统计不展开私有详情，完整性不足
明确声明范围／未知。真实 token／耗时是事实而非内容派生值。路径去重必须有环境与目标
口径，不能把字符串相同当成 inode 相同。首屏必要正文另受预算约束，不以概览重传全文。

复用原单 Runtime、确认路径、观察 FIFO、共享事实缓存、订阅代次、范围租约和实例隔离。
根目录并行 Web 的统一非正文分组、覆盖滚动区、窗口化、可见／保护内容需求与稳定阅读
锚点是后续需保持的产品契约；本文件不宣称已整合或完成新模型浏览器验收。

下列曾是联合替换的阶段门槛，并非对当前在线实现的否定：单根单分支的首输入＋Pending →
明确准入 → 消息输出／确认 → Finished → 概要／概览／详情，再覆盖 Steer、分支、Bot、
Goal 和恢复。当前实现和验收范围应以代码及实际测试为准，不能由本契约文档代替。
