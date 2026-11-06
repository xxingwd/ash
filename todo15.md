# 统一输入模式、队列提升与用户消息展示

日期：2026-11-04。状态：schema 17 / 协议 v10 已实现，全量检查及直接相关隔离回归通过；广义验收的剩余边界见第 9 节。

三种输入模式、队列提升及用户接收展示已实现；下方勾选表示对应实现或有针对性的检查已完成，
不代表广义验收全部通过。工作区包含此前已有改动，以下仅记录本方案。本次未迁移真实用户数据库，
也未切换或重启运行服务。

最终决定：A7 显式 Resume 可一次授权仅含 inject 的队列启动；存在非 inject 时优先最早非 inject，
否则启动最早 inject，通知本身不自动唤醒。A8 提升绑定确切当前执行，未接收即结束或恢复时清除
`steer_by` 并回退 followup，不转投其他执行。持久 `input_mode` 始终保存不可变原始提交模式，
有效模式由可空 `steer_by` 投影，提升后原 followup 重试仍按原始请求比较。
用户接收边界由有界 `MessageOverview.user_receipts` 定位，实际正文通过 `session/inputs` /
`public_inputs` 按会话批量读取并复用消息缓存；纯 Agent 接收仍按需显示在过程内。

## 1. 已确定的产品与架构边界

### 1.1 三种输入模式

| 模式 | Agent 空闲时 | Agent 执行中 |
| --- | --- | --- |
| `followup` | 启动新执行 | 保持排队，当前执行结束后作为下一执行的独立任务 |
| `steer` | 通用 API 允许启动新执行 | 在下一次模型请求前接收，继续当前执行 |
| `inject` | 持久留队，不主动启动 | 在下一次模型请求前接收，作为附带信息 |

- 三种模式共用输入结构、持久队列、确认链路和执行循环，不建立三套消息系统。
- 用三值强类型表达投递意图，不并存可互相矛盾的 `mode + target + wakeup` 配置。
- 来源、投递模式、消费状态、展示方式相互独立，不按 `role: user` 推断真人来源。
- 不抢占模型流，不向已经发出的 HTTP 请求追加输入；当前完整工具批次结束后再接收。
- 最终回复关闭接收窗口后，不因迟到输入重新打开本次执行。
- `steer` 不等于紧急停止；需要立即取消执行时仍使用 Stop。
- 不增加持久化 Turn 表、通用事件总线或新的渠道插件框架。
- `ContextUpdate` 保持按类别替换环境状态；用户输入、Agent 通信和完成通知仍是追加事实。

### 1.2 入口默认值

| 入口 | 模式 | 说明 |
| --- | --- | --- |
| 用户普通发送 | `followup` | 包括空闲时首次发送 |
| CLI 请求 | `followup` | 包括首次请求 |
| `spawn_agent` 首任务 | `followup` | 启动子 Agent 的独立任务 |
| `followup_task` | `followup` | 不并入目标当前执行 |
| `send_message` | `inject` | 空闲目标不被唤醒 |
| `agent_finished` | `inject` | 父 Agent 已结束时只留队 |
| 队列中“补充当前任务” | `followup → steer` | 独立原子操作，绑定当前 execution |

用户路径保持「普通发送 → 排队 → 必要时补充当前任务」，第一版不增加输入框三模式选择器。
操作不叫“立即执行”，因为它不会打断模型生成或正在执行的工具。
父 Agent 需要自动汇总子结果时，应保持执行并使用 `wait_agent`；不靠完成通知暗中续跑。

## 2. 阶段 A：先固定契约与状态表

涉及：`DESIGN.md`、`COLLABORATION.md`、`PROTOCOL.md`、`docs/context-updates.md`。

- [x] A1. 写清 API 调用、执行启动、执行内接收、关闭接收四个边界，统一 execution / model request / tool batch 术语。
- [x] A2. 固定空闲、执行中、Closing、Stopped、Failed、重启恢复各状态对三种模式的处理表。
- [x] A3. 明确同一可接收集合内按 `QueueOrder` 排序；排队的 followup 不阻挡其后的 steer / inject 被当前执行接收。
- [x] A4. 明确启动任务必须来自可启动输入：先到 inject、后到 followup 时，followup 是起始任务，inject 只能附带。
- [x] A5. 明确通用 steer 的空闲启动语义与“提升指定当前执行”的区别；提升不能退化成启动另一执行。
- [x] A6. 固定提升前置条件、授权、目标 execution、成功结果及竞争失败结果；明确重复提升如何幂等返回。
- [x] A7. 实现前确认 Resume：只有 inject 时如何恢复；若允许处理通知，必须作为显式 Resume 授权，不得把 inject 当普通自动启动任务。
- [x] A8. 实现前确认提升后的关闭竞争：提升成功但接收前目标执行终止时，输入保留在哪里、模式如何处理；不得静默丢失或注入后来启动的另一任务。
- [x] A9. 明确 Stop / 错误暂停 / 重启屏障如何解除；后台 inject、完成通知和重连不得自行解除。
- [x] A10. 确定原始提交身份与后续投递意图变更的最小存储表达，保证合法提升不会破坏原提交重试的幂等性。

阶段验收：状态表可以直接用于编写测试；A7、A8 有明确决定后再实现对应调度和迁移，不在代码中自行兜底。

## 3. 阶段 B：领域类型、公开入口与幂等

涉及：`crates/ash-core/src/domain.rs`、`ash-app/src/{app,domain,runtime}.rs`、
`ash-web/src/{rpc,dto}.rs`、`ash-cli/src/modes.rs`。

- [x] B1. 将 `InputMode::{Active, Passive}` 替换为 `Followup / Steer / Inject`，补齐序列化契约测试。
- [x] B2. App 提供三种明确操作，复用统一内部提交路径；避免三个复制实现，也不只把旧枚举机械改名。
- [x] B3. Web 提交协议显式表达模式；保留服务端可信构造的 user origin，不允许浏览器伪造 Agent 来源。
- [x] B4. 新增独立“补充当前任务”命令，参数至少定位 branch、原 MessageId 和预期当前 execution。
- [x] B5. 提升命令不接收第二份正文或附件，不创建新 MessageId，不以重新提交同一消息来改模式。
- [x] B6. 同 ID 不同原始正文、附件、来源或模式必须冲突；同一原始提交重试返回已有结果。
- [x] B7. 已合法提升后重试最初 followup 提交，仍识别为同一次提交，不能降级回 followup 或报告伪冲突。
- [x] B8. 停止窗口禁止新提交，已有身份仍交存储权威比较；原请求成功，正文或模式冲突有定向测试。
- [x] B9. 用户、CLI、协作、重新生成、编辑后重发等生产入口逐项列出模式；衍生执行操作明确采用何种语义，不由旧默认值决定。
- [x] B10. 生成并更新浏览器 DTO，升级协议版本；旧客户端明确拒绝，不默默解释成新默认行为。

阶段验收：没有生产路径依赖旧 Active / Passive；提交幂等与提升幂等分别有测试。

## 4. 阶段 C：持久队列、启动选择与原子提升

涉及：`ash-app/src/storage.rs`、`storage/messages.rs`、`storage/messages.sql`、`storage/requests.rs`。

- [x] C1. 更新 mode 的 CHECK、默认值及查询索引；核对非输入行上的现有默认字段，避免数据库重建时误改其语义。
- [x] C2. 分开“有可启动任务”和“当前执行有可接收输入”的查询，不再共用旧 active / 任意 queued 判断。
- [x] C3. 启动选择不再采用“存在主动输入就 claim 全局 FIFO 队首”；从符合启动条件的输入中按序选择任务。
- [x] C4. 当前执行只接收 steer / inject；followup 留给下一执行，不能混入 Received。
- [x] C5. 保留批次条数与字节预算；不能为查找可接收输入扫描或加载全部队列正文。
- [x] C6. Runtime 串行边界检查 reservation 和接收状态；存储事务核验 queued、原模式和目标执行仍匹配。
- [x] C7. 提升保留 MessageId、QueueOrder、正文、附件、来源和创建时间；只变更经契约允许的投递事实。
- [x] C8. 保留原 immutable identity trigger；原始模式和正文不开放修改，只通过独立 steer_by 记录合法提升。
- [ ] C9. 提升与 claim、consume、withdraw、Closing 竞争时只有一个有效结果；失败不补发消息、不转投新任务。
- [x] C10. 事务提交后再发布队列与模式变化，客户端不能看到未提交成功的状态。
- [x] C11. 保留 reservation → 预算/压缩 → Received + Parts + consumed + usage 的确认边界；失败不提前消费、不重复投影。
- [x] C12. 核对 Copy / Fork / Edit / Regenerate 对新模式、原提交身份和目标执行约束的处理，不能带入失效控制引用。

阶段实现已落地；提升与崩溃窗口的广义竞态验收仍按第 8 节跟踪。

## 5. 阶段 D：执行循环、调度、等待与协作

涉及：`ash-agent/src/engine.rs`、`engine/inbox.rs`、`ash-app/src/{runtime,waiting,collaboration}.rs`。

- [x] D1. 每次正常模型请求前，只拉取当前执行符合条件的 steer / inject，完整工具批次之后再进入接收边界。
- [x] D2. 当前执行结束后，按启动授权和暂停状态调度下一个 followup；连续 followup 各有独立 execution。
- [x] D3. 仅 inject 留队时不创建执行；已有 followup 启动时按约定把 inject 一并带入，不把通知认作起始任务。
- [x] D4. 最终回答关闭 inbox 后的迟到输入不再进入本次执行；显式覆盖“入队”和“关闭接收”的竞争。
- [x] D5. `wait_agent` 的 `input_available` 改为“本执行可接收”，仅有 followup 时不反复唤醒等待。
- [x] D6. 同步调整等待默认目标资格、子执行完成和通知排队的判断，避免把通知已入队误判成已被父处理。
- [x] D7. `spawn_agent` / `followup_task` 固定 followup，`send_message` / 完成通知固定 inject；模型工具不开放任意模式和来源伪造。
- [x] D8. 保留父子 Agent 权限与来源引用验证，不能借 steer 的启动能力绕过已有权限。
- [x] D9. 父执行仍在等待时可接收子完成通知；父已结束时只排队，后续任务才处理。
- [x] D10. Stop、失败恢复、重启恢复和显式 Resume 统一执行阶段 A 的状态表，删除旧主动/被动授权分支。
- [x] D11. 保持模型投影为原生 user-role 消息：真人正文不包装，Agent 消息和通知保留来源包装；不改成 ContextUpdate。
- [ ] D12. 对三种模型适配器验证接收位置与顺序，不拼接到上一条 user 正文，不向模型发送 UI 折叠标题。

阶段验收：followup 不被当前执行吞掉，inject 不意外唤醒，steer 不抢占在途请求，wait 不忙循环。

## 6. 阶段 E：用户消息投影与前端队列操作

涉及：`ash-app/src/read_model.rs`、`storage/messages/overview.rs`、
`web/src/{protocol,controller,state,store,message-parts}.ts`、
`web/src/components/{conversation,step,input-detail}.tsx` 及实际队列组件。

### 6.1 服务端读取与历史投影

- [x] E1. 保留 Received 的原位置引用；consumed 输入不硬塞进主 parent 链，不破坏 depth / cursor / 历史分页。
- [x] E2. 为直接可见用户输入提供有界的来源和定位信息，不靠客户端偶然缓存或逐条详情请求才识别真人。
- [ ] E3. 实时概览与持久化 SQL 概览采用相同规则；首屏、历史补页和重连得到一致的用户可见结果。
- [x] E4. 同步概览字节预算、范围读取、正文按需加载和缓存释放；不能通过给每个 Received 加载全部内容实现可见性。
- [ ] E5. 混合真人/Agent 来源的 Received 分类展示，保留输入顺序和图片；同一输入不能在队列与正文重复出现。

### 6.2 消息展示

- [x] E6. 有 origin 的输入都用用户气泡。Followup 留在过程外；轮中 Steer 留在过程窗口并标「补充」，收起时隐藏。不再使用“接收了 N 条输入”。
- [x] E7. 调整 process / outside 的分区及有序展示，不能只取消 Received 内层折叠而仍被外层隐藏。
- [x] E8. 一个执行可被用户输入视觉分段，但仍共享一个执行身份、用量和操作归属，不重复 Stop、复制、重新生成。
- [x] E9. Agent、完成、取消同样用用户气泡，前缀是可点击的发送方，不另做通知卡片。
- [ ] E10. 保留 MessageId / PartId 对应的稳定节点、共享详情缓存、阅读锚点、选区、焦点及草稿。

### 6.3 队列与提交状态

- [x] E11. 普通发送默认 followup。队列与正文共用前缀：用户 Followup 无前缀，Steer 标「补充」，其他来源显示可点击发送方。不写「下一轮 / 被动信息」，不增加三模式选择器。
- [ ] E12. 仅在有匹配当前执行、目标输入仍可提升时提供“补充当前任务”；键盘和触屏均可操作。
- [x] E13. 操作绑定用户点击时的 execution，不能在响应延迟期间自动改绑后来启动的任务。
- [x] E14. 显示提交中及竞争失败反馈；由服务端确认更新模式，不把失败操作乐观显示为已接收。
- [x] E15. uncertain submission 保存原始模式、正文和消息身份；重试不读取后来变化的 UI 默认值。
- [ ] E16. 响应/推送不同顺序、多客户端同时提升、断线后核验，均收敛到同一事实，不重复发送或恢复旧模式。
- [x] E17. 继续保留独立 Stop 与草稿；提示 steer 在下一接收边界生效，不暗示即时取消。

阶段验收：用户输入在实时、历史、重连路径都可直接阅读；提升操作不重复消息、不误投执行、不重建无关正文。

前端模拟传输回归已覆盖混合来源、批量读取、过程分页、队列操作及流式 receipt 连续性。
运行中接收和正文追加保持稳定前缀、用户气泡、选区、草稿与阅读位置；完成后按原设计折叠过程，
外侧用户气泡不卸载，重开可恢复阅读位置。模拟环境不能代替真实后端多客户端提升竞争或真实触屏验收。

## 7. 阶段 F：离线迁移与破坏性切换

涉及：`scripts/`、schema fixture、`MIGRATING.md`、协议版本与生成类型。

- [x] F1. 开始迁移实现前复核最新版本；若基线仍为 16 / v9，新增 16 → 17 离线迁移及下一协议版本，不改写旧迁移。
- [x] F2. 冻结 schema 16 fixture；迁移覆盖 mode CHECK、索引、触发器及原始提交/提升所需的最小事实。
- [x] F3. 旧 active → steer、passive → inject；新用户默认 followup 仅作用于新调用，不据历史来源重判旧模式。
- [x] F4. 明示旧模式映射不能完全保留旧调度算法，特别是旧 passive 队首曾可被授权 claim；不宣称行为完全兼容。
- [x] F5. 保留历史 MessageId、PartId、Received、claimed / consumed 归属与顺序，不重放输入、不补发完成通知。
- [x] F6. 保留目录锁、预览、显式 apply、权限受限备份、事务回滚、版本拒绝和重复执行安全行为。
- [x] F7. 历史模型投影未变，保留 provider continuation 和 provider_floor；迁移逐表事实比较覆盖私有数据及失效边界。
- [ ] F8. 覆盖迁移前 queued 输入、已有 consumed 关联、空队列、暂停分支、历史模式字段及提升后的提交幂等。
- [x] F9. 更新启动版本检查、升级说明和独立恢复目录的回退方法；正常启动不自动迁移，不保留双读双写路径。
- [x] F10. 真实用户库迁移和服务切换留作单独明确授权的操作，不纳入本清单的隔离验收。

## 8. 验收矩阵

### 8.1 核心 / App / 存储

- [ ] 空闲 followup 启动；忙碌 followup 等下一独立执行；多个 followup 各按序执行。
- [ ] 空闲通用 steer 按契约启动；忙碌 steer 在下一模型请求前恰好接收一次。
- [ ] inject 单独留队不启动；先 inject 后 followup 时，任务起点仍为 followup。
- [ ] followup 位于队首不阻挡当前执行接收后续 steer / inject；可接收输入按队列顺序投影。
- [ ] 在途模型请求不变；完整工具批次完成才接收；Closing 后的输入不进入已关闭执行。
- [ ] 提升与 claim / consume / withdraw / Stop / Closing 竞争结果明确；错误 execution 不得成功。
- [ ] 提升成功后目标终止遵守 A8；不会把该补充内容交给无关后续任务。
- [ ] 同 ID 不同初始模式冲突；合法提升后原始提交重试成功；重复提升不产生第二份事实。
- [ ] reservation、确认提交失败及进程崩溃窗口不丢消息、不重复消费、不留下孤立 Received。
- [ ] 等待期间只有 followup 不唤醒；inject 可被当前执行接收；父结束后通知不自动续跑。
- [ ] Stop / 失败 / 重启屏障不被通知解除；显式 Resume 符合状态表。
- [ ] 三种适配器的 user-role、来源包装、顺序、图片和历史重放正确；ContextUpdate 语义不变。

### 8.2 前端 / 真实后端隔离 fixture

- [ ] 普通发送排到下一轮；“补充当前任务”成功后在本轮出现，队列和正文不重复。
- [ ] 用户 steer、混合来源 Received、历史补页和重连均显示正常用户气泡。
- [ ] 慢响应、重复点击、执行切换、多客户端竞争、断线重试不误投或重复提交。
- [ ] 流式接收和视觉分段保留正文节点、选区、焦点、工具展开、草稿与阅读锚点。
- [ ] 验证折叠首屏请求数、单页字节预算和按需加载，避免逐输入 N+1 或隐藏正文全量加载。
- [ ] 桌面/窄屏、亮/暗主题、键盘/触屏下操作可发现、反馈清晰、无横向溢出；滚动条不占列宽。

## 9. 验证记录、未验证边界与命令

- `npm --prefix web test`：205 个 Vitest + 2 个 helper 测试通过；typecheck、build、format:check 通过。
- Runtime 定向 `runtime::step_tests`：15 项通过，含停止窗口提升后原提交重试、冲突及新输入拒绝。
- `cargo test --workspace -- --test-threads=4`：614 项通过、1 项性能 fixture 忽略，含 ash-app 198 项通过。
  默认高并行全量曾出现两个 5 秒限时用例失败（usage 更新、最终回复边界）；两项分别重跑及较低并行全量均通过，未调整超时或生产逻辑掩盖失败。
- `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`、`git diff --check` 通过。
- Python 全迁移测试 33 项通过；补强 schema 17 私有 provider 数据保留 fixture 后，schema 17 的 4 项再次通过。
- 模拟传输浏览器回归：submission（8 场景）、receipt（含流式接收/追加/完成）、queue、stability、history、process-pagination、unified-input、composer 通过。
  history / process-pagination 曾因并行修改源码触发 HMR 整页重载而失败；隔离实验复现该测试干扰，静态源码下重跑通过，未据此修改生产缓存。
- 真实隔离后端：session（丢响应后重载去重、Copy、归档恢复、永久删除、绑定 Agent 重连）及 reconnect 通过。
  未知提交只在已观察到该 ID 后，使用原 branch / ID / input / mode 向服务端幂等核验；Conflict 保留草稿，慢响应和重复推送不循环发送。
- 真实后端多客户端同时提升的完整竞态矩阵、真实触屏及全矩阵视觉验收未完成；三种提供商的组合接收场景未逐一做新的端到端验证。
- 本次未迁移真实用户库、未切换用户服务。生产升级须单独取得明确授权并按 `MIGRATING.md` 操作。

以下命令是检查入口，并非全部已通过的声明。

```sh
# 先运行受影响模块的定向测试和新增迁移测试，再执行：
cargo test -p ash-web generated_types_match_checked_in_browser_contract
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

npm --prefix web run typecheck
npm --prefix web test
npm --prefix web run build
npm --prefix web run format:check

# 浏览器使用隔离 fixture，至少覆盖以下直接相关入口：
npm --prefix web run test:unified-input
npm --prefix web run test:queue
npm --prefix web run test:receipt
npm --prefix web run test:submission
npm --prefix web run test:session
npm --prefix web run test:composer
npm --prefix web run test:history
npm --prefix web run test:process-pagination
npm --prefix web run test:reconnect
npm --prefix web run test:stability

git diff --check
```

原定实施批次如下，保留作追踪参考；各项当前状态以以上清单与验证记录为准：

1. **契约先行**：完成 A，补出关键行为测试，尤其是任务起点、暂停屏障和提升关闭竞争。
2. **后端纵向落地**：B + C + D，连同 F 中的 schema / 协议变更；先验证无前端也能正确调度和提升。
3. **用户可见链路**：完成 E，更新生成类型和 fixture，验证实时/历史/重连的一致展示。
4. **迁移与收尾验收**：完成 F 和验收矩阵，跑全量检查，更新实际结果及尚未解决的问题。

完成定义：三种模式及默认入口均生效；提升不丢、不重、不串执行；用户消息不再被过程折叠隐藏；
离线迁移和隔离回归通过；旧模式的生产分支删除；文档、协议、生成类型与实际实现一致。
