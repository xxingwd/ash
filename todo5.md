# todo2 实现审查与后续改进

审查日期：2026-10-20。

## 修复与价值复核（2026-10-20）

以下正文保留修复前的审查证据；当前状态以本节为准。`todo3.md`、`todo4.md` 是历史评审，不能把其中的测试数字和问题列表直接当成当前状态。

已修复且有正常使用价值：

- 自动压缩：删除会过期的 `Compaction.retained`，确认摘要后只从最新上下文移除覆盖前缀。回归覆盖先执行工具、随后达到压缩阈值，验证文本、思考、工具结果保留且 continuation 失效。长会话使用工具时可触发，不属于极端边界。
- 重连队列：Session Snapshot 清理当前选中分支中已消失的 queued 输入，保留其他分支缓存和现存 Part 身份。状态单测及真实 SQLite + WebSocket 浏览器回归通过，包含离线期间另一客户端撤回，以及正文节点、选区、草稿和请求次数检查。
- 图片预算：输入校验共用 `Input::validate` / `MAX_INPUT_BYTES`，工具输出按内容字节和结构开销计算，覆盖附件及收到的 Agent 输入。3 MiB 图片可确认并进入下一次模型请求；超预算图片在确认前拒绝。原实现对 3 MiB 图片的 JSON 整数数组计量约为 12 MiB，确实会误拒绝常见截图。
- 嵌套图片存储：原实现没有丢图，但会把嵌套二进制写入 JSON，存在体积和分配成本。并行任务已统一 BLOB 存储，本轮保留并一起验证；现有消费/Copy 回归扩展为总计 4 MiB 图片，确认关闭重开及 Copy 后内容与引用正确。三种 Provider 的工具图片与结构化输入转换用例也通过。
- 可读性：抽出执行准备函数，保留取消竞争和错误收尾；Reservation 的执行属主改名为 owner；Usage 单调性判断集中；parts_received 去掉逐 Part 的临时 Vec。更新旧测试命名和 README，明确 Usage 本地计时语义，并修正文档中的未接线分页承诺。

暂不实施或纠正原评审判断：

- Copy 的 running → finished 写入位于同一事务，插入 Part 的数据库触发器要求 running/queued。它不是非原子写入缺陷；仅为消除外观上的两步写入而重设计 Store，当前收益不足。
- 混合时区/时间精度、Runtime 全部状态收成 enum、Message 泛型状态机，以及 ProviderRoute 新类型，尚未证明会改善当前常用路径，不扩大本轮修改。
- `prepare_branch` 取消前预检和事务内复检各有作用，不直接删除任一层。`is_stopping` 实际同时使用 id 和 root_id，不能仅按 id 简化。
- reasoning_tokens 未支持；generation_ms 保持现有本地统计字段并写清 0 的语义，不为对齐旧草图改动协议和数据库。ts-rs 的属性解析提示不等于运行时 Serde 校验失效。
- 原评审把持久化实现、代码风格和潜在风险混在同一优先级并不准确；可读性改进不需要等待故障发生，行为修复则依据具体触发条件，不声称所有建议都是高概率故障。

合并状态验证：Rust workspace **376 passed / 1 ignored**；Web **59 passed**；Rust fmt / clippy、Web typecheck / format / build 通过；浏览器 reconnect、stability、queue、images、session 均通过。后续迭代器整理和图片嵌套预算扩展另跑对应回归及 clippy 通过。并行图片存储使用 schema 5，按现有契约拒绝 schema 4，不自动迁移。

## 结构简化落实（2026-10-20）

按后续确认，评估同时考虑代码可读性、概念数量和维护成本，不能只按缺陷触发概率决定是否值得改。已落实：

- Message 的 `role + kind + queue_order + queue + execution` 改为普通 `MessageState::User / Assistant / Compaction` 枚举，用户变体携带入队序号与 Delivery，执行变体携带 Execution。role/kind 从变体推导，删除对应组合校验；仍保留内容、引用、FIFO 和状态转换等必要校验。没有引入泛型状态机。
- Runtime 的调度资格、轮转顺序和唤醒标记集中到 Scheduler，启用、暂停和轮转通过同一入口维护。活动执行、停止屏障和删除回复仍各自表达独立事实。
- Store 以完整 Message 为写入契约，在事务内依次写入可写消息头、Parts/图片，再恢复 Delivery 或封存 Execution。Copy 按父链深度一轮写入，无须克隆消息或将领域状态临时改回 queued/running。保留现有事务与触发器，整理 Message 写入 SQL 和参数映射。
- 分支预检返回 `Replay / Apply`，稳定的重新生成/编辑资格检查共用函数；取消前预检与事务复检均保留。`BranchAction::branch_id` 和 `SendMessage` 明确各自含义。
- 修复 Stop 与待处理 regenerate 的组合：先落实分支操作，再清理停止范围内的调度资格并释放屏障，使重新生成的输入保留为 queued。新增公开 API + SQLite 回归，用 gate 固定取消收尾窗口；临时恢复旧处理顺序时同一用例失败，恢复修复后通过。

数据库布局及平铺 Web DTO 保持原契约，核心 Rust Message 字段及其直接 Serde 表示改为 state；架构说明与 todo2 已同步。新增角色状态序列化/反序列化、完整消息写入与封存、用量保留及事务回滚用例。现有并行图片和前端清理改动保留并一起验证。

此前结构改动的全量验证：Rust workspace **379 passed / 1 ignored**，Web **59 passed**；Rust fmt / clippy、Web typecheck / format / build 通过。浏览器 reconnect、stability、queue、images、session 均通过（真实 App/SQLite/WebSocket fixture，模型为确定性替身）。旧文档上一轮的 476 是加总误写，原始日志实际为 376，已更正。

## 写入边界进一步简化（2026-10-20）

后续实验证明，无须调整 schema 或触发器，就能在事务内按父链深度逐条写入完整消息：父引用按顺序满足，Delivery.by 的前向引用由现有 deferred 外键在提交时校验。这修正了此前“统一完整消息插入必须重做写入契约”的宽泛判断；直接插终态行后再追加内容仍会被触发器拒绝，但 Store 可以在内部完成这些阶段。

- Copy 从 139 行减至 75 行，删除预插全部用户消息的循环，以及完整消息克隆、状态降级和重复角色/执行判断。
- 私有 `insert_message` 要求 `Transaction`，统一保存完整状态、Parts、图片与非零用量。写入失败由调用方传播并回滚事务；内容封存约束保持有效。
- Context 直接匹配 MessageState 并取得 Delivery；认领输入直接匹配 User + Queued，避免先推导角色或 pending，再重新拆状态。没有新增状态枚举、泛型状态机或包装层。
- 新回归覆盖认领输入的前向引用、Finished assistant/compaction 与图片往返、封存后禁止追加、Running 用量保留和继续确认，以及内容落库后失败时消息头/Part/图片一同回滚。现有 Copy 引用重映射、幂等、关闭重开及中途失败回归均通过。

本次验证：Rust workspace **381 passed / 1 ignored**，Web **59 passed**，Rust fmt / clippy 通过。真实 App/SQLite/WebSocket fixture 的浏览器 session（含 Copy）与 images 回归通过。

## 剩余建议的价值验证（2026-10-20，修复后复查）

以下保留结构改动前的价值验证；当前实施情况以“结构简化落实”节为准。该次复查只验证尚未实施的建议，没有据此修改生产逻辑。结论结合当前调用路径、隔离实验和针对性回归；不把能构造非法值等同于常用路径会产生非法值。

### 1. Runtime 整体状态重设计：暂不做，存在值得小修的具体组合

`active` 表示任务仍存在，`stopping` 表示范围停止屏障，`deletions` 保存删除完成后的回复，它们在删除活动会话时合法共存。停止还可以作用于 root 及其子会话；一个会话的互斥 `Paused | Ready | Stopping` 不能直接取代全部事实。收进同一 struct 可以改善导航，但仍需维护跨会话关系，不能仅凭 map 数量认定更鲁棒。

隔离程序通过公开 App API 和真实 SQLite 复现了一个具体缺口：

1. 先完成一次回复，再启动第二次执行。
2. 请求重新生成第一条回复，等待第二次执行取消收尾。
3. 在此期间请求 Stop；用同一控制 inbox 的后续请求确认 Stop 已被处理，然后释放取消收尾。
4. Stop 返回后，待处理的重新生成重新启用调度，确实发起第三次模型请求。

连续三次结果均为 `enabled=true, active=true, calls=3, regenerate_ok=true`，而“停止后保持暂停”的断言失败。根因是 `settle()` 先移除停止屏障，再由 `settle_branches()` 的 regenerate 分支调用 `enable()`。这证明需要明确停止与待处理分支操作的优先级，尚不能证明需要重写整个 Runtime。

限制：实验只用 gate 固定取消收尾的时间窗口；当前 Web 主停止按钮调用的是 `session/cancel`，不是 `session/stop`。该缺口属于公开 API 的并发组合，不应宣称普通单窗口操作大概率遇到。建议局部修复并补回归，收益高于整体状态重设计。

### 2. Message 角色 enum / 泛型状态机：当前收益偏低；构造器可局部考虑

隔离测试枚举三种角色与 queue/execution 有无的 12 种组合，现有 `validate()` 正确拒绝其中 9 种不合法组合；数据库实验也拒绝没有 execution 的 assistant。核心 Message 的 8 个现有行为测试通过。App 接收 Input 和业务操作，不接收客户端构造的整份核心 Message。

角色 enum 能加强编译期约束，这是长期维护价值；但读取数据库、跨消息引用、FIFO、分支选择等仍需运行时校验，不会因换 enum 一并消失。当前无法证明整体换型比现有结构更简洁。私有字段也会连带改写跨 crate 的读取和持久化。

assistant 创建位于 `Branch::claim()`，同时维护输入认领和分支游标，不宜为了消除字段字面量拆散转换。compaction 构造器可把约束移回核心，属小幅维护收益；目前只有一个生产创建点，没有已出现的默认字段漂移，不是必须立即做的去重。

### 3. Store 通用终态插入：暂不值得；写入契约和 SQL 排版值得明确

直接用当前 schema 插入已结束消息的 Part，SQLite 报 `message does not accept parts`。图片还有独立的同类触发器。Copy 不仅对 assistant 使用 running → finished，也对用户消息先插 queued 内容，再恢复原 Delivery，因此“通用插入任意合法 Message”涉及整套内容封存契约。

现有 Copy 回归 4 项通过、1 项 release 性能用例忽略，覆盖独立身份、重试、事务回滚和结构化引用。没有测得普通 Copy 的性能瓶颈，也没有非原子缺陷证据。省去 UPDATE 是潜在优化，尚不足以抵消重做触发器和写入入口的成本。

较小且有价值的做法：明确 `insert_message` 只接受可插入内容的初态，对 Finished 显式拒绝，避免 `_ => (None, None)` 隐藏限制；整理超长 SQL 和参数映射。复查时 storage.rs 仍有 8 行、messages.rs 有 4 行超过 200 字符，这部分可读性问题属实，无须等待故障才整理。

### 4. Timestamp：反例属实，当前正常路径收益低

UTC 自动精度的 10 个样本覆盖整秒、纳秒、微秒、毫秒及跨秒，字符串顺序与时间顺序一致。混合偏移实验则证明：`01:00:00+01:00` 到 `00:00:01+00:00` 实际经过一秒，现有 `finish()` 却因字典序拒绝。

但当前 App 时间戳统一来自 `storage::now()` 的 `Utc::now().to_rfc3339()`，公开发送/分支接口不接收外部时间戳。把所有 String 改成 Timestamp/epoch 会影响数据库及 DTO；按暂不考虑极端输入的约束，优先级低。固定 UTC 格式或在未来增加导入入口时归一化，比现在全局换型更合适。更换时间类型也不会自动解决系统时钟回拨。

### 5. ProviderRoute：有局部表达问题，没有证实当前请求错发

隔离测试确认 Engine 的调用方式确实用 Part 自己的 protocol/model 自比较：带错误 model 的 Part 仍能生成 Continuation；传入真实目标 model 时则被拒绝。这个检查在该调用点没有独立校验作用。

当前 Part 来自同次执行的模型响应，历史投影传入真实目标；Anthropic 和 Responses 适配器还按真实 protocol/model 过滤。适配器签名/加密续接及不兼容载荷的 3 项现有测试通过，没有证实当前会把旧模型私有内容发给新模型。

新增 ProviderRoute 只能减少同类型参数误传，若仍从 Part 本身构造该值，自比较问题照旧。更有价值的是局部明确“历史兼容过滤”和“本轮响应转换”的职责，避免无意义的校验；目前不需要扩展整个 ModelClient 接口来支持这个新类型。

### 6. 其余小建议

| 建议 | 价值判断 |
| --- | --- |
| `prepare_branch` 的 bool 改 `Replay / Apply` 小枚举 | 值得小改。只有一个 Runtime 处理点，但 true 表示只观察、false 表示取消并应用；名字能直接说明会不会产生副作用。 |
| 分支预检与事务校验去重 | 值得只共享稳定的角色/编辑资格判断。两阶段检查均应保留；不能把预检改成读取完整正文/图片，现有测试专门保证 regenerate 的读取不随原回复正文增长。 |
| `BranchAction::id` 改 `branch_id`；请求参数 `Message` 改 `SendMessage` | 低成本、小幅可读性收益，可顺手整理；不属于故障修复。 |
| `Active` 改 `ActiveExecution`；`copy::history` 改 `remap_history` | 可选，模块和字段上下文已说明大部分语义，收益低于前两项，不必全仓库追求统一改名。 |
| reasoning_tokens / 可选 generation_ms | 当前无明确消费需求；generation_ms 是本地计时，改 Option 无法自动增加 Provider 统计。保留已明确的语义即可。 |
| 删除 messages_source 索引 | 搜索未发现按该 JSON 表达式检索；30,000 条记录、30 条来源消息的 SQLite 实验中，队列和通信查询均未采用该索引，ANALYZE 后也相同。是低优先级清理候选，尚未证明可观性能收益，不为它单独改 schema 版本。 |

本轮证据：隔离 Rust 程序的 4 项类型/时间/Provider 实验通过，Stop 组合回归按预期失败且重复 3 次确认；当前源码的 Copy 4 项、核心 Message 8 项、Provider 3 项、活动分支切换 1 项针对性测试通过。隔离源码及结果在 `/tmp/ash-remaining-review-zwdz72yo` 和 `/tmp/ash-remaining-review-current.log`，未向仓库加入失败测试。本轮没有重新运行全 workspace 或浏览器回归，前一节的全量数字属于上一轮验证。

## 总体结论

Message + Part 的核心重构已落到生产路径，整体方向正确，事实源和执行身份比旧模型更集中。但尚不能认为 `todo2.md` 已完整验收：本轮确认了自动压缩上下文丢失、Snapshot 恢复残留队列项、工具图片预算与持久化不完整三个问题，另外 Usage 契约与设计不一致。

命名基本符合 Rust 规则；Rust 枚举、所有权、共享不可变数据和公开 DTO 隔离使用较合理。不过 `AGENTS.md` 强调的“小而清晰、低冗余、数据流简单”尚未严格做到，重点是减少会过期的派生状态和职责混杂的过程，而不是继续增加抽象。

本轮仅审查和验证，未修改仓库实现。

## 一、优先修复的行为问题

### 1. [P1] 执行中自动压缩丢失本轮已确认的工具上下文

- [x] 修复自动压缩使用旧 retained 上下文覆盖最新执行上下文的问题。
- [x] 增加“先确认工具结果，随后才达到阈值触发自动压缩”的回归测试。

相关位置：

- `crates/ash-app/src/context.rs:44`
- `crates/ash-agent/src/engine.rs:347`
- `crates/ash-agent/src/engine.rs:468`

#### 根因与影响

`Compaction.retained` 在执行开始、加载上下文时就生成了。后续确认的工具调用结果只追加到 `self.context.model`，不会进入这份已保存的副本。

如果执行开始时未达到压缩阈值，几轮工具执行后才触发压缩，代码会执行：

```rust
self.context.model = plan.retained.with_summary(text);
```

这会以执行开始时的旧副本覆盖最新上下文。数据库历史没有丢失，但下一次模型请求失去了本轮已经确认的工具调用与结果，可能重复操作或作出错误判断；外部工具副作用可能已经发生。

#### 验证证据

通过仓库公开 Engine API 的隔离程序复现，依赖版本使用仓库 Cargo.lock：

```text
committed parts: ["tool"]
committed parts: ["summary"]
after auto compaction: current output items = 0, tool calls = 0
```

#### 修复方向

压缩计划应保存稳定的覆盖边界，而不是一份会过期的完整 retained 上下文。实际压缩时，从最新上下文保留覆盖点之后的内容。

至少保证：

- 本轮后来确认的文本、思考、工具调用与结果不会被旧副本覆盖；
- 摘要确认后才替换上下文；
- 保留内容的 Provider continuation 按摘要改变前缀的规则失效；
- 不重复执行已确认工具。

### 2. [P2] Snapshot 不能独立恢复队列，重连后可能残留已撤回输入

- [x] 对 Session Snapshot 的权威范围进行差集清理。
- [x] 增加“离线期间撤回排队输入，重连后仅凭 Snapshot 恢复”的回归测试。

相关位置：

- `web/src/state.ts:29`
- `crates/ash-app/src/runtime.rs:1299`

#### 触发场景

1. 客户端 A 缓存一条 queued 输入。
2. A 断线。
3. 客户端 B 撤回该输入。
4. A 重连，收到不含该输入的新 Session Snapshot。
5. A 仍从本地缓存展示旧 queued 输入。

#### 根因与证据

服务端 Snapshot 包含当前路径和当前队列，已撤回的普通用户输入不在其中。前端 `Projection.install()` 只更新和插入，没有清理快照范围内已经不存在的旧队列项。

直接调用现有 Projection 已复现：

```text
serverQueued: 0
clientQueued: ["queued"]
```

现有测试验证了“收到终态后不会被旧 queued 覆盖”，没有覆盖“漏掉终态事件后，仅凭新 Snapshot 恢复”。

#### 修复方向

至少清理该 Session 当前选中分支中、权威 Snapshot 已不包含的旧 queued 消息。

保留其他分支历史缓存，以及仍存在消息和 Part 的稳定身份；不能通过清空整个 Store 或卸载整段消息 DOM 解决。

### 3. [P2] 工具图片仍按 JSON 整数数组计费，嵌套图片也未统一 BLOB 持久化

- [x] 工具输出预算改为实际内容字节及结构开销，不序列化整个 Parts 计量。
- [x] 图片持久化覆盖 ToolOutput 附件和结构化 Agent 输入等嵌套路径（并行任务实现）。
- [x] 增加工具返回较大图片的预算、确认与持久化回归。

相关位置：

- `crates/ash-agent/src/engine.rs:327`
- `crates/ash-app/src/storage/messages.rs:647`

#### 根因与影响

输入预算已经避免二进制 JSON 整数数组，但工具输出仍使用：

```rust
serde_json::to_vec(&parts)?.len()
```

工具结果中的 `Content::Image` 会把原始字节序列化成 JSON 整数数组，错误放大预算，同时产生额外分配。

检查发生在工具执行之后、确认之前，因此可能出现工具已执行，但整批结果没有确认的情况。

Store 也只抽取顶层 `PartBody::Image` 到 BLOB；嵌套在 `ToolOutput.attachments` 和结构化 Agent 输入中的图片仍随 Tool payload 写入 JSON。`todo2.md` 中“图片原始 BLOB 持久化”的完成描述目前不能无条件覆盖所有图片路径。

#### 验证证据

使用现有核心类型构造一个携带 3 MiB 图片字节的 Tool Part，按 Engine 当前方式计量：

```text
tool image raw bytes = 3145728
output budget calculation = 12583216 bytes
rejected by 8 MiB limit = true
```

工具图片是否能被 Provider 正确发送不能只由 Composer 图片测试证明，应单独覆盖。

## 二、Usage 契约与设计对齐

- [x] 明确 reasoning_tokens 的支持及缺省语义。
- [x] 明确 generation_ms 是 Provider 报告还是本地测量，并使类型、名称、注释和文档一致。
- [ ] 对无法获得的统计使用明确的可选语义，不用 0 混淆“未知”和“测得为零”。

相关位置：

- `crates/ash-core/src/conversation.rs:121`
- `crates/ash-agent/src/engine.rs:690`

`todo2.md` 约定可选 `reasoning_tokens` 和 Provider 报告的 `generation_ms`，当前实现却是：

- 没有 `reasoning_tokens`；
- `generation_ms` 为非可选 `u64`；
- 数值来自本地首个输出到结束的计时，不是 Provider 报告。

本地计时本身可以有价值，但不应与 Provider 统计混用同一个语义。可以补齐原契约，或明确调整设计并为本地测量选择准确名称。

## 三、AGENTS.md 命名与风格审查

### 命名基本合规，局部业务含义可以更准确

以下为可选的局部改进，不属于行为缺陷，不要求跨仓库大规模改名：

- [ ] `runtime::Active` → `ActiveExecution`，准确说明其生命周期职责。
  - 位置：`crates/ash-app/src/runtime.rs:315`。
- [x] `collaboration::Message` → `SendMessage` 或同等清晰的请求参数名，避免与核心 Message 混淆。
  - 位置：`crates/ash-app/src/collaboration.rs:120`。
- [x] `BranchAction::id()` → `branch_id()`，明确返回的是目标 BranchId。
  - 位置：`crates/ash-app/src/domain.rs:106`。
- [ ] `copy::history()` → `remap_history()`，说明其身份重映射行为。
  - 位置：`crates/ash-app/src/copy.rs:7`。

### 格式通过，但执行准备过程仍过于密集

- [x] 整理执行准备和启动流程，让入口直观表达“准备执行 → 与取消竞争 → 运行或收尾”。

位置：`crates/ash-app/src/runtime.rs:1018`。

该任务闭包同时负责模型准备、上下文加载、取消竞争、Engine 启动和错误收尾，内部表达密集。即使 `cargo fmt` 通过，也没有完全达到“小而清晰”的要求。

适合抽取有业务名字的准备函数，不应机械拆分所有长 match，也不应仅按文件长度把 Runtime 拆成更多目录。

## 四、Rust 表达方式和数据流改进

### 已做好的部分

- `Delivery`、`MessageExecution`、`ToolProgress` 分别表达投递、执行和工具内容，没有重新制造状态大枚举。
- `Message::confirm()` 和 `finish()` 集中表达重要状态转换。
- 图片使用 `Arc<[u8]>`，消息使用 `Arc<Message>` 共享，避免无必要的二进制复制。
- `Committer::finish(self, …)` 消耗提交能力，意图明确。
- Provider 私有字段不在公开 DTO 类型中，不依赖逐输出点手工删字段。
- Store 负责持久事务，Runtime 负责调度与临时尾部，Engine 负责模型与工具循环，主要职责边界合理。

主链路已能够直线理解：

```text
Send → 入队 → 原子领取并创建 assistant
→ 加载上下文 → 模型/工具 → 原子确认 → 结束 → 再调度
```

### 值得做的小范围改进

- [x] 减少会过期的派生状态，优先解决 `Context.model` 与 `Compaction.retained` 的重复保存。
- [x] 把 Usage 单调性判断收敛到明确的方法，避免 `Message::confirm()` 和 `finish()` 各自重复字段比较，未来扩展统计时漏改一处。
  - 位置：`crates/ash-core/src/message.rs:373`、`:407`。
- [x] 为 `prepare_branch()` 的“幂等重放 / 需要应用”结果考虑小枚举，替代难以从调用处理解的 `Result<bool>`。
  - 位置：`crates/ash-app/src/storage/messages.rs:1011`。
- [x] 简化 `parts_received()`：避免在 flat_map 内生成临时 Vec、最后再收集一次，直接组合迭代器。
  - 位置：`crates/ash-app/src/storage/messages.rs:814`。

### 不建议做的事情

- 不为“充分利用 Rust”而把 Message 改成复杂泛型状态机。
- 不因角色与可选字段存在组合约束就推翻本次明确接受的 Message 结构；优先加强构造、转换和边界校验。
- 不新增通用事件框架、消息总线或多层空包装。
- 不把文本相似但业务意义不同的逻辑强行抽成共享层。
- 不用清空缓存、重建 DOM 或全量刷新掩盖 Snapshot 恢复问题。

## 五、本轮实际验证

通过：

- `cargo test --workspace`：原审查记录通过；当前实测数量与结果见前文“结构简化落实”。
- `cargo fmt --all -- --check`。
- `cargo clippy --workspace --all-targets -- -D warnings`。
- `npm --prefix web test`：58 个测试通过。
- `npm --prefix web run typecheck`。
- 自动压缩、Snapshot 队列残留、工具图片预算三个隔离复现。

注意：

- Rust 检查仍输出 ts-rs 对 `deny_unknown_fields` 的属性解析提示，以及 nix 的 future-incompatibility 提示。
- 本轮未重跑完整浏览器回归，未重新测量 release 性能 fixture。
- 压缩和图片预算复现程序放在 `/tmp`，不是已纳入仓库的回归测试；修复时应将针对性测试放在被测模块附近。
- 本文位置引用对应审查时的源码，后续修改可能使行号变化。

## 六、建议落地顺序

1. 修复执行中自动压缩覆盖最新上下文，补行为回归。
2. 修复 Snapshot 权威队列恢复，补状态单测及相关重连浏览器回归。
3. 修复工具图片预算和嵌套图片持久化，补工具图片全链路回归。
4. 对齐 Usage 语义与设计文档。
5. 做少量命名、不变量去重和执行准备流程整理。
6. 更新 `todo2.md` 完成记录，以修复后实测结果重新验收。

保留现有架构，不再启动一轮大重构。先修行为边界，再整理表达方式，比继续添加抽象更符合 `AGENTS.md` 的“少即是多”。
