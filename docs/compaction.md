# 消息摘要与上下文压缩

更新日期：2026-11-14。本文描述当前源码策略；不代表运行中的服务已经更新，也不代表完成了真实
Provider 的摘要质量、缓存、费用或延迟基准。持久化与公开契约以 [DESIGN.md](../DESIGN.md)、
[PROTOCOL.md](../PROTOCOL.md) 和 [MIGRATING.md](../MIGRATING.md) 为准。

## 策略与预算

压缩只替换模型上下文投影，不删除原始 Message、Part、工具结果或图片，不重跑历史工具或重投
协作消息。界面折叠不改变模型输入，累计 Usage 也不表示当前上下文占用。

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
| 自动触发 | 输入占用达到 80% B；手动压缩不受触发线限制 |
| 近期原文 | 约 16% B，按完整交互／回复边界调整，不是固定轮数或压后总量 |
| 成功候选 | 完整请求不超过 70% B，且相对压前完整请求至少节省 10% |
| 摘要输出上限偏好 | `clamp(B / 8, 1, 4096)` token；最终预留由协议配置与兼容性约束解析 |
| 摘要工具正文 | 总粗预算 `min(B / 4, 8192)` token，各正文分摊头尾字节额度；每档缩至前档 1/4 |
| 恢复上限 | 最多三档缩容，缩容与暂时错误共用最多三次实际摘要调用 |

这些参数是当前确定性 fixture 的策略起点，不是已实测的全模型最佳值。摘要输出上限不是无条件
覆盖原生配置：显式模型上限保持优先级，协议适配器负责原生字段和 thinking 预算兼容性；最终
输出预留可能高于上述偏好，须按实际 wire 请求重新检查摘要预算。最终准入仍检查完整请求中的
system、工具 schema、摘要、近期原文和协议开销，不能只检查摘要长度。

## 覆盖范围与交接内容

模型上下文由最新有效摘要与未覆盖后缀构成。成功 Summary 的 `covered_through` 指向所选父链
中的 Message；可选 `covered_part` 进一步表示同一 Message 内的已确认 Part 边界，覆盖包含
该 Part。没有 `covered_part` 时覆盖整个 Message。PartId 是持久身份，不是内存 Item 下标。

- 历史压缩按近期预算从新到旧保留连续原文后缀；超长执行还可选择已确认的回复边界，不无限
  保留整个当前 exchange。最新不可拆交互可以超过近期目标，因此 16% 不是硬截断线。
- 切点不拆未闭合工具批次；计划后的保留尾部及之后追加的内容继续保留。阈值压力优先已有
  历史计划，硬超限优先可用的执行内计划，再回退历史计划。
- 空闲 `session/compact` 与自动压缩共用摘要生成、候选校验和原子确认；仅有一个已完成的
  exchange 时，手动压缩可以覆盖它（包括含图交换）。手动操作完成后不自动续跑正常回答。
- 图片不作为范围选择的屏障。原始输入、接收输入及工具附件中的图片在摘要 JSON 中用编号标记
  位置，并作为同一次请求的真实图片内容发送给当前模型；标记不是文件路径或工具回读引用。
  摘要模型须支持这些图片输入；不支持或图片仍超出请求预算时明确失败，保留原投影，不静默剥图。

摘要输入是旧摘要与所选前缀的 JSON 投影及其编号图片附件，保留用户要求、文本、思考、工具调用身份、参数、
结果和结构化协作输入，排除私有 continuation。工具正文只在摘要输入投影中按 UTF-8 头尾裁剪，
标明省略字节；不改写原工具结果。旧摘要、用户约束和调用元数据不随工具正文额度一起裁掉。
受保护内容（包括原图）仍超预算时停止，不在恢复中盲目扩大覆盖范围或静默丢弃约束。
三档缩容发生在范围选择之后；含图历史同样可进入此流程，而不是在选范围时提前跳过。
接收 batch 的 token 超限报告实际估算和可用输入预算，与 payload 字节超限分开。
成功摘要只保留提炼的视觉事实，不保证原图所有细节无损留在活跃上下文；原图仍在持久历史中，
但没有新增通用模型回读入口。

总结使用独立提示词、当前模型和空工具列表，不能执行工具；要求使用对话语言，围绕以下交接
章节合并旧摘要：目标与硬约束、已完成工作与决策、当前状态、验证与未解决问题、下一步、文件／
符号／证据引用。只接受正常完整结束、非空且不带工具调用的文本，截断不能当作成功摘要。

## 数据流与原子确认

```text
选中父链的已确认事实 + 有效模型／能力配置
  → protocol 准备最终请求
  → 匹配校准检查点，或完整估算
  → 无压力：发送已验证请求
  → 有压力／手动：选择安全前缀
      → 构造有限摘要输入 → 独立预算检查 → 有限调用／缩容
      → 将交接摘要应用于最新上下文，保留未覆盖尾部
      → 从冻结 Context 段落重建 system，校验完整正常候选及收益
      → Summary + ContextBaseline + 累计用量原子确认
      → 确认成功后安装；自动执行复用同一已验证正常请求
```

有效 Instructions、Skills、MCP 和环境由已确认的冻结 Context 恢复，不靠摘要文本重建规则。
手动压缩也必须准备实际有效的工具声明，不能以空 schema 校验后在下一次正常请求才补入工具；
准备能力不意味着重读并替换已冻结的 Instructions。成功 baseline 保存包括保留尾部变化的最新
有效 Context 和完整 system 字节，重启直接恢复这些字节。

Summary 以同一 PartId 从临时 Running 转为已确认 Finished、Failed 或 Cancelled；只有 Finished
携带正文和覆盖范围并替换投影。生成失败、无收益、取消或确认拒绝都不安装候选。即使原请求在
软阈值下仍能发送，压缩失败后本次也停止并报告原因，不偷偷回退原请求。Provider 上下文拒绝由
协议层归一为类型化错误，执行器只据此有限恢复，不把确定的容量错误当作普通网络重试。

确认后的基准与输入消费沿既有事务语义处理：不消费尚未确认的 batch，不回滚已确认接收事实，
失败和摘要调用的真实用量仍累计。重开不重发摘要或自动重试已终止执行。Fork 只读取选中父链，
不继承分支未来摘要；Copy 重映射内部 Message／Part 覆盖引用。原始历史保持可读。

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

保持前缀稳定有利于缓存，但完整压缩允许重建窗口。当前总结使用独立 JSON 输入，不承诺复用
正常请求缓存；也不声称重建 system 必然使所有缓存失效。缓存、费用及延迟须真实 Provider
实测，不能从本地 token 估算或合成摘要得出结论。

## 限制与验证入口

- 工具返回的真实文件路径可用于回读，但数据库仍有原文不等于模型可读取。bash 超限输出保留
  完整临时文件并给出路径；OS 清理或人工删除后引用失效，不能把它作为关键事实唯一的永久副本。
- 确定性测试验证预算、有限恢复、原子安装、路径隔离和工具回读，不证明所有真实模型在多次
  摘要后都保留语义。真实摘要质量、缓存命中、费用和端到端延迟基准仍未运行。
- 当前没有独立 microcompact、后台预摘要、原生 Provider compact、通用 tokenizer 或全模型
  视觉公式表；不通过只改内存或删除历史来绕过恢复语义。
- 内部 checkpoint 使用已有 Part payload，本身不额外升级 schema／协议；当前服务端为 schema 23／v12。
  新版可读旧的无 budget 标记，不代表旧二进制可读新 payload。降级需匹配旧备份，详见迁移说明。

| 入口 | 职责 |
| --- | --- |
| [ash-core/estimate.rs](../crates/ash-core/src/estimate.rs)、[budget.rs](../crates/ash-core/src/budget.rs) | 共享估算类型、视觉／中性回退、预算及前缀校准 |
| [ash-protocol/estimate.rs](../crates/ash-protocol/src/estimate.rs)、[lib.rs](../crates/ash-protocol/src/lib.rs)、[usage.rs](../crates/ash-protocol/src/usage.rs) | 最终请求估算、发送与 Provider 用量归一化 |
| [ash-agent/compaction.rs](../crates/ash-agent/src/compaction.rs) | 压力、范围选择、交接请求及候选变换 |
| [ash-agent/engine.rs](../crates/ash-agent/src/engine.rs) | 调用、重试、取消、校验、确认及运行中基准 |
| [ash-app/context.rs](../crates/ash-app/src/context.rs)、[storage/messages.rs](../crates/ash-app/src/storage/messages.rs) | 选中路径投影、覆盖读取与恢复、事务存储 |
| [engine/tests/budget.rs](../crates/ash-agent/src/engine/tests/budget.rs) | 预算、收益、缩容、执行内范围及用量回归 |
| [tests/compaction_readback.rs](../crates/ash-app/src/tests/compaction_readback.rs) | 重开／分支后的真实工具回读与失效反馈 |

实施状态、参数与历史验收记录见 [统一 TODO 的压缩基线](../todo.md#completed)，
后续策略与真实 Provider 评估见其中的 [压缩模块](../todo.md#module-compaction)。
