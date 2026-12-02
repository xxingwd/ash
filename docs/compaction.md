# 消息摘要与上下文压缩（schema 40／RPC 19）

更新日期：2026-11-17。本文描述当前 Turn／Item 源码策略；schema 27 的 Message／Part 是迁移来源，
不是默认 App 的在线存储。本文不代表运行中的服务已经更新，也不代表完成了真实
Provider 的摘要质量、缓存、费用或延迟基准。持久化与公开契约以 [DESIGN.md](../DESIGN.md)、
[PROTOCOL.md](../PROTOCOL.md) 和 [MIGRATING.md](../MIGRATING.md) 为准。

## 策略与预算

压缩只替换模型上下文投影，不删除原始 Turn、Item、工具参数／结果或图片，不重跑历史工具或重投
协作输入。输入是具有独立 ItemId 的 canonical Message Item，执行身份是 TurnId；执行内临时 Part
不是持久 Message／Part。`turn_context::project` 直接消费选中路径上的 `(Turn, Vec<Item>)`；
入站 Item 由 `turn_parts::input` 保留可信来源包装和图文顺序，Channel 的 request ID 使用原
canonical ItemId，不以 TurnId 或临时 PartId 代替。界面折叠不改变模型输入，累计 Usage 也不表示
当前上下文占用。

预算以协议翻译、过滤和最终模型配置之后的 prepared request 为依据，估算、校验和同次重试发送
复用同一份请求。HTTP JSON 形状估算属于 `ash-protocol`；`ash-core` 提供共享类型、视觉规则及
非 HTTP 客户端的中性投影回退，不解释具体 wire JSON。

```text
B = 共享窗口 − 最终输出预留 − 安全余量
正常请求：有效实测前缀 + 新增内容估算，或完整输入估算
摘要请求：独立计算输入、输出预留及传输大小
```

安全余量在窗口至少 1024 token 时取窗口的 1%，上限 1024；小窗口不额外扣减。输出预留只扣
一次，未知预留保持未知，不凭空补固定上限。图片按模型、detail 和尺寸估算视觉 token，不按
Base64 长度计为文本；未知模型或尺寸采用明确近似。payload 字节限制独立检查，不能代替 token
预算。所有本地估算都不是精确 tokenizer，也不能保证 Provider 一定接受请求。

| 参数 | 当前内部策略 |
| --- | --- |
| 自动触发 | 输入占用达到 80% B 或请求 payload 超限时尝试无模型剪枝；剪枝失败且距硬线不足 5% B、payload 超限或 Provider 报超限时选择安全摘要范围。手动压缩不受触发线限制 |
| 无模型剪枝 | 已闭合的成功工具结果正文超过 8 KiB 时，保留 UTF-8 头部约 4 KiB 和尾部约 1 KiB；候选须不超过 75% B、通过 payload 校验且前缀费用分至少 95 |
| 近期原文 | 约 16% B，按完整交互／回复边界调整，不是固定轮数或压后总量 |
| 成功候选 | 完整请求不超过 70% B，且相对压前完整请求至少节省 10% |
| 摘要输出上限偏好 | `clamp(B / 8, 1, 4096)` token；最终预留由协议配置与兼容性约束解析 |
| 摘要工具正文 | 总粗预算 `min(B / 4, 8192)` token，各正文分摊头尾字节额度；每档缩至前档 1/4 |
| 恢复上限 | 最多三档缩容，缩容与暂时错误共用最多三次实际摘要调用 |

这些参数是当前确定性 fixture 的策略起点，不是已实测的全模型最佳值。摘要输出上限不是无条件
覆盖原生配置：显式模型上限保持优先级，协议适配器负责原生字段和 thinking 预算兼容性；最终
输出预留可能高于上述偏好，须按实际 wire 请求重新检查摘要预算。最终准入仍检查完整请求中的
system、工具 schema、摘要、近期原文和协议开销，不能只检查摘要长度。

## 自动摘要前的工具结果剪枝

收到请求时先测完整投影。出现压力时，从最靠后的已闭合工具结果起向前扩展，最多测四个
候选；这样优先处理末尾尚未发送的工具结果。用户输入、上下文更新、工具参数、错误、附件和图片
不改；当前轮只处理到最后一个已确认的回复边界。省略说明标实际字节数，不伪造文件引用；
改动之后依赖旧输入的 Provider 私有续传不进入候选。

费用以协议投影的连续相同块估算，和同一参照下的未剪请求比较。参照为执行内上一次成功的
正常请求；没有该参照时，保守把原请求全算命中。无适配器前缀估算不接受轻剪。剪枝失败而原
请求有至少 5% B 余量且 payload 合格时，保留原请求。Provider 报超限时可以试一次此前未评估
的轻剪；仍不可发送时，从原始已确认上下文选择安全摘要范围。

剪枝只作用于请求投影，不进入压缩状态、不写 Summary、不推进覆盖游标、不改历史或数据库格式。
实测用量检查点按实际发出的版本记录，不能用剪枝版的用量校准原文。

## 覆盖范围与交接内容

模型上下文由最新有效摘要与未覆盖后缀构成。持久 `ItemBody::Summary` 的 Finished 状态以
`covered: TurnCursor` 指定覆盖端点：`EndOfTurn { turn_id }` 覆盖已结束 Turn 的固定末端，
`ThroughItem { turn_id, item_id }` 覆盖到该 Item（含该项）。Item 位置只用于排序，不代替稳定身份。
端点必须由实际加载的选中父路径证明：不能引用自身、未来 Item、旁支，或把仅加载到某 Item 的
前缀扩大成整个 Turn；正在运行的 Turn 也不能用固定 `EndOfTurn` 代替动态头。

唯一 `CompactionPlan` 保存 `covered`、`prefix` 和 `execution`：历史半轮同样可能使用
`ThroughItem`，但不因此成为当前 exchange 的压缩。应用计划时按 `execution` 区分历史前缀与
当前执行前缀，不凭游标形状推断。

- 历史压缩按近期预算从新到旧保留连续原文后缀；超长执行还可选择已确认的回复边界，不无限
  保留整个当前 exchange。最新不可拆交互可以超过近期目标，因此 16% 不是硬截断线。
  同 Turn 的未覆盖输入／输出及后续追加内容仍保留；遍历期间保留覆盖后的 owner，最终才移除
  已结束且完全覆盖、没有剩余输出的 continuation exchange，不制造空的历史输入。
- 切点不拆未闭合工具批次；计划后的保留尾部及之后追加的内容继续保留。阈值压力优先已有
  历史计划，硬超限优先可用的执行内计划，再回退历史计划。
- 空闲 `session/compact` 与自动压缩共用摘要生成、候选校验和原子确认；仅有一个已完成的
  exchange 时，手动压缩可以覆盖它（包括含图交换）。手动操作创建独立 Compaction Turn，不造
  用户输入 Item，完成后不自动续跑正常回答。空 Compaction 或尚未生成 Summary 就失败的执行
  仍保留真实 Turn、结果、父游标和用量，不伪造成功摘要或额外模型 exchange。
- 图片不作为范围选择的屏障。原始输入、接收输入及工具附件中的图片在摘要 JSON 中用编号标记
  位置，并作为同一次请求的真实图片内容发送给当前模型；标记不是文件路径或工具回读引用。
  摘要模型须支持这些图片输入；不支持或图片仍超出请求预算时明确失败，保留原投影，不静默剥图。

摘要输入是旧摘要与所选前缀的 JSON 投影及其编号图片附件，保留用户要求、文本、思考、工具调用身份、参数、
结果和结构化协作输入，排除私有 continuation。摘要输入的工具正文另按 UTF-8 头尾裁剪，
标明省略字节；不改写原工具结果。旧摘要、用户约束和调用元数据不随工具正文额度一起裁掉。
受保护内容（包括原图）仍超预算时停止，不在恢复中盲目扩大覆盖范围或静默丢弃约束。
三档缩容发生在范围选择之后；含图历史同样可进入此流程，而不是在选范围时提前跳过。
接收 batch 的 token 超限报告实际估算和可用输入预算，与 payload 字节超限分开。
成功摘要只保留提炼的视觉事实，不保证原图所有细节无损留在活跃上下文；原图仍在持久历史中，
但没有新增通用模型回读入口。

总结使用独立提示词、当前模型和空工具列表，不能执行工具；要求使用对话语言，围绕以下交接
章节合并旧摘要：目标与硬约束、已完成工作与决策、当前状态、验证与未解决问题、下一步、文件／
符号／证据引用。只接受正常完整结束、非空且不带工具调用的文本，截断不能当作成功摘要。


Ash Runtime 成功摘要还会附带一个有界的历史原文引用区。只从选中分支、覆盖游标以内的
已确认 Item 选取：优先最新用户输入和最初的需求，再补较早输入及最多两轮已正常结束且可
确认的最终答复。保留渠道与发送者标签，不重复投递、也不把引用当作新指令。超过预算的
整条引用不发送，由交接摘要保留要点；图像原件仍按上述规则进入摘要调用并留在原始历史。
先验收不带引用的摘要，再用收益门槛剩余空间选择引用；引用区最多 `min(B / 4, 16 KiB)`
序列化字节。若带引用的完整候选未通过实际协议估算或传输大小验收，则只安装已验收的摘要，
不会为引用额外调用模型。引用与摘要同存，压后发送和重开使用同一份文本，不改变数据库格式。

## 数据流与原子确认

手动压缩先以ModelRequest观察候选工具快照，使压前完整估算也计实际schema；这不安装上下文
或工具。摘要后仍重新观察动态来源，避免等待期间的变化被丢失；如果新工具导致最终收益不足，
仍按原门槛拒绝，不把准备开销漏计为“压缩收益”。

```text
选中父链的已确认事实 + 有效模型／能力配置
  → protocol 准备最终请求
  → 匹配校准检查点，或完整估算
  → 无压力：发送已验证请求
  → 有压力：试轻剪，空间与费用均合格则直接发送
  → 轻剪不合格但原请求仍有余量：原样发送
  → 原请求余量不足／Provider 超限无法轻剪恢复／手动：选择安全前缀
      → 构造有限摘要输入 → 独立预算检查 → 有限调用／缩容
      → 交接摘要附上有界历史原文引用，应用于原快照并保留未覆盖尾部
      → ModelRequest重观察动态来源，刷新候选Context／工具声明
      → 以候选冻结段落重建system，校验完整正常请求及收益
      → Summary + ContextBaseline + 累计用量原子确认
      → 确认成功后安装；自动执行复用同一已验证正常请求
```

Instructions、Skills、MCP、环境和Goal不靠摘要文本重建。摘要调用完成后，以ModelRequest边界
从当前来源重观察动态事实，将pending Context和实际工具声明纳入**同一成功候选**；不能用旧
schema或空schema验完后再补工具。Core/Profile仍固定并拒变；动态Instructions/Section可在
新窗口更新，而不是要求等下一模型循环。相同 typed 值沿用原冻结正文，历史 Items 不回写。
先按原覆盖游标应用压缩，再 rebasing，避免清除 Context 模型项改变覆盖位置；来源失败不静默
当作撤销，不确认半个成功 Summary。新的 ContextBaseline Item 保存本候选的完整 Context/system，重开直接
恢复保存字节、不重读今日外部环境改写过去；下一正常执行再观察来源。

Goal有独立结构化Store事实：摘要即使写着旧目标，手动摘要前/期间Edit/Clear/Complete也应
在候选观察中投影当前目标或撤销Section。已接纳自动根执行可以收尾，人工介入撤未来grant，
摘要调用不算新根轮；无进展/轮数到限仍等待人工，重启不从摘要/baseline恢复自动资格。普通
用户约束仍可留在原始消息，不要求全部变成Goal字段。公开组合回归见
`crates/ash-app/tests/goal_compaction.rs`，有限授权契约见[Goal](goals.md)。

Summary 在执行内以临时 Part 展示 Running 状态，由 `turn_parts::body` 转为持久 Summary Item；
只有已确认 Finished 携带正文和 `TurnCursor`，并替换投影。引擎临时 SummaryProgress 中的旧
MessageId／PartId 字段不是另一套持久覆盖模型，宿主在确认边界解析为真实 Turn／Item 端点。
生成失败、无收益、取消或确认拒绝都不安装成功候选。即使原请求在软阈值下仍能发送，压缩失败后
本次也停止并报告原因，不偷偷回退原请求。Provider 上下文拒绝由
协议层归一为类型化错误，执行器只据此有限恢复，不把确定的容量错误当作普通网络重试。

输入消费与摘要确认各有明确边界：submit、准入、Stage 或 baseline 确认都不单独证明首输入已消费。
普通请求的候选模型上下文通过准备、token／payload 检查并取得真实模型容量后，执行器等待宿主
`AcceptInput` 原子确认；这表示模型投影接纳，**不是 Provider 收件或执行回执**。首次有额外输入时，
先完成该接纳再确认批次，持同一模型许可进入首个请求，不重复等待容量，也不改变最终响应后的
Closing 读取边界。若期间需要先做摘要，则释放所持普通请求许可，让摘要独立准入；摘要后普通
请求重新准入，避免单槽容量自锁。摘要请求使用自身预算与容量，不冒充普通首输入接纳。

执行内 `Received` 只标记已解析批次，不生成持久 Receipt Item：事务移动原 canonical 输入 Item，
保留它的身份、来源和顺序。若 Summary 端点落在该批次，宿主通过本次执行的精确映射解析到批次
末尾输入 Item；不能把临时 receipt ID 当作已存在的持久 Item，或根据正文猜测消费。确认拒绝不
移动未确认输入，也不回滚先前已确认事实；失败与摘要调用的真实用量仍累计，不把累计值当作
某次请求的输入占用。

重开不重发摘要或自动重试已终止执行。Fork 只读取选中父路径及其有界端点，不继承分支未来摘要；
Copy 重映射内部 Turn／Item 和覆盖游标。普通后续输入仍是新的 canonical Item，自动摘要不另造
来源输入或授权。原始工具参数、结果、附件和历史保持可读。

## 用量校准、未知值与缓存

Provider `ModelUsage` 是单次实际 attempt 的累计快照，不是 delta。`None` 表示未报告，`Some(0)`
才是明确零；最终事件缺字段不擦除早先已报告字段。OpenAI 输入总数已含缓存；Anthropic 普通
输入需加一次 cache read／creation 才得到总输入。归一后 cache 是总输入子集，reasoning 是总
输出子集，都不能再次相加。缓存输入仍占窗口，公开累计 Usage 的零不能证明 Provider 报告了零。

只有合格、完整的主对话响应可把自身 attempt 的输入统计写入内部 `ResponseEnd.budget`；摘要、
丢弃的重试输出和不完整响应不更新主对话基准。checkpoint 与输出和接收事实同事务确认，不从
`Runner.usage` 累计值反推，也不把全部 output token 无条件加到下一次输入。

checkpoint 绑定路由／模型、prepared 协议及最终配置、system、summary、工具、已发送前缀
指纹和估算版本。仅在匹配前缀追加时使用“实测输入 + 新增估算”；编辑、配置／版本变化、
压缩、baseline 或 continuation reset 后回到完整估算，后续合格响应可建立新基准。版本 2 曾
修订视觉规则；当前估算器版本 3 还将 Anthropic structured-output `output_config.format`
纳入计费输入的本地粗估，而非输出预留。版本 1／2 checkpoint 均失效并回退完整重估，
不改写旧记录，也不需要数据库 schema 迁移。

`storage/turn_history.rs` 先按分支 `provider_floor: ProviderBoundary` 过滤不可复用的私有数据：
`ThroughItem` 截至该 Item（含该项），`ThroughTurn` 截至该 Turn，并阻止运行中该轮后续确认数据
跨边界复用；继承的其他分支数据、有效摘要覆盖前缀也不复用。随后 `turn_context::project` 仅在
route／protocol／model 全部匹配时投影 continuation。过滤只作用于读取投影，不回写历史 Item。
ContextBaseline、摘要和 continuation reset 继续使相关 continuation／预算检查点失效。

保持前缀稳定有利于缓存，但完整压缩允许重建窗口。当前总结使用独立 JSON 输入，不承诺复用
正常请求缓存；也不声称重建 system 必然使所有缓存失效。缓存、费用及延迟须真实 Provider
实测，不能从本地 token 估算或合成摘要得出结论。

### 离线费用评测

`cargo test --locked -p ash-protocol compaction_prefix_cache_comparison -- --nocapture`
在同一份热前缀与相同的后续步骤上，对比不压缩、靠后剪枝和固定切点的摘要压缩。只计协议投影的
连续相同整块前缀，命中按普通输入价的 0.1 倍。每步折合输入成本为 `未命中 + 0.1 × 命中`；
累计成本另加一次冷摘要输入的估算，报告首次不高于不压缩方案的步数。首步若只看正常请求，
省下的输入 token 至少要抵消 `0.9 × 少命中的 token`，才不会因剪枝反而变贵。

费用分以相同步数的不压缩累计成本为固定基准：`clamp(100 × (1 − (候选成本 − 基准成本) / 基准成本), 0, 100)`。
不比基准贵得 100 分，95 分表示最多贵 5%；同分时仍看实际节省率。轻剪第 1 步及第 5 步
都须至少 95 分；深压在含冷摘要输入的第 5 步须至少 95 分，首步分数另报。该样本不做
真实请求，不含输出、缓存写入、重试或过期费用，也不替代窗口硬限制。

## 限制与验证入口

- 工具返回的真实文件路径可用于回读，但数据库仍有原文不等于模型可读取。bash 超限输出保留
  完整临时文件并给出路径；OS 清理或人工删除后引用失效，不能把它作为关键事实唯一的永久副本。
- 确定性测试验证预算、有限恢复、原子安装、路径隔离和工具回读，不证明所有真实模型在多次
  摘要后都保留语义。真实摘要质量、缓存命中、费用和端到端延迟基准仍未运行。
- 当前不持久化剪枝决定，也没有后台预摘要、原生 Provider compact、通用 tokenizer 或全模型
  视觉公式表；不通过只改内存或删除历史来绕过恢复语义。
- checkpoint 保存在目标 ResponseEnd Item 的 budget 中，不是额外的输入消费或 Provider 回执。
  历史 schema 24／RPC 12 是早期压缩基线，schema 27 的 Message／Part 是迁移来源；当前默认
  在线模型为 schema 40／RPC 19。新二进制接受无 budget 标记的目标历史，不代表旧二进制可读
  新模型。降级需匹配旧备份，详见迁移说明。

| 入口 | 职责 |
| --- | --- |
| [ash-core/estimate.rs](../crates/ash-core/src/estimate.rs)、[budget.rs](../crates/ash-core/src/budget.rs) | 共享估算类型、视觉／中性回退、预算及前缀校准 |
| [ash-protocol/estimate.rs](../crates/ash-protocol/src/estimate.rs)、[lib.rs](../crates/ash-protocol/src/lib.rs)、[usage.rs](../crates/ash-protocol/src/usage.rs) | 最终请求估算、发送与 Provider 用量归一化 |
| [ash-agent/compaction.rs](../crates/ash-agent/src/compaction.rs) | 压力、范围选择、交接请求及候选变换 |
| [ash-agent/engine.rs](../crates/ash-agent/src/engine.rs) | 调用、重试、取消、校验、确认及运行中基准 |
| [ash-app/turn_context.rs](../crates/ash-app/src/turn_context.rs)、[turn_parts.rs](../crates/ash-app/src/turn_parts.rs) | 从有界 Turn／Item 路径投影模型上下文，转换执行内 Part 与 Summary 端点，不持久化 Message／Receipt |
| [storage/turn_history.rs](../crates/ash-app/src/storage/turn_history.rs)、[transactions.rs](../crates/ash-app/src/storage/transactions.rs) | 选中父路径、provider 边界、覆盖证明与原子确认 |
| [engine/tests/budget.rs](../crates/ash-agent/src/engine/tests/budget.rs) | 预算、收益、缩容、执行内范围及用量回归 |
| [tests/compaction_readback.rs](../crates/ash-app/src/tests/compaction_readback.rs) | 重开／分支后的真实工具回读与失效反馈 |

目标投影与转换的 12 个用例（`turn_context` 9 项、`turn_parts` 3 项），以及
`compaction_readback` 的 3 项图片／历史回读用例已有实际通过记录；引擎最终持许可机制的
库测试为 226／226 通过，涵盖首输入接纳成功／拒绝／取消、预排输入进入首个请求且仅一次容量
准入，以及单槽摘要不自锁。相关入口见表内模块及 [tests/turn_engine.rs](../crates/ash-app/tests/turn_engine.rs)。
这些是确定性本地回归，不等于全 workspace 最终验收或真实 Provider 摘要质量、缓存和计费证据，
也不替换下列历史基线记录。

实施状态、参数与历史验收记录见 [统一 TODO 的压缩基线](../todo.md#completed)，
后续策略与真实 Provider 评估见其中的 [压缩模块](../todo.md#module-compaction)。
