# Ash 会话流：本地项目源码对照与综合建议

状态：针对两份早期会话提案的对照研究，不是实施计划。后续提案见[扁平会话设计](../flat-session-design.md)。只静态阅读本地检出与第一方文档；没有启动项目、抓包或比较性能。结论限于所列版本和客户端，不代表产品全部接口。`tmp/` 是本地参考检出，不进 Ash 仓库；版本与文件行号一并记录，便于复核。

## 结论

**保留「两种接入，一份状态，一套渲染」，但把一致性要求放到真正需要一起变化的数据上。** 历史按范围分页；活动内容从一致的快照接有序增量；会话摘要、队列、审批、任务等保留独立类型与范围。认领输入、确认入库等跨区域变化必须同批发布，不意味着每次 token、队列读或后台日志都要共用同一个数据版本。

最值得先验证的是**活动分页与实时流的交界**。简版会话设计用 `Stamp` 让客户端归并旧页；从零稿的备选则要求服务端把活动页插到精确 `at_seq`。前者容易把版本判断扩散到多个读者，后者若只因无关文字增长就重读旧工具组，可能让长输出期间一直翻不了页。本报告推荐实验「一个有序交付入口、按实际读取依赖判定页是否仍有效」；这是 Ash 的取舍，不是已被任何上游替 Ash 验证的算法。

| 参考项目 | 最值得借鉴 | 不要类推 |
| --- | --- | --- |
| ZCode V4 | 小对象替换、文字追加、快照和增量进同一个投影 Store | `rowId`、把 Turn 只当标签，以及全套续传机制 |
| Codex App Server | 分层历史读取、稳定 Item 身份、未决请求单独恢复 | `item/completed` 等于持久提交，或者已经验证闭源桌面 UI |
| OpenCode | 分页与活动内容接同一展示层；队列与正文分读会有认领竞态 | 加两个请求就能得到原子初始视图 |
| DeepSeek Harness | 快照切点、控制状态和任务日志各有恢复坐标 | Ash 也必须重做持久事件日志 |
| Kimi Code | 按 Agent 和细粒度订阅、短期续传有明确上限 | 持久回放所有瞬态 delta |
| Pi、jcode、Claude Code CLI | 区分临时生成、历史恢复和独立任务 | 本地 RPC、附着终端或 print 流等同于多客户端 Web 分页协议 |

优先参考顺序：**ZCode / Codex 看结构，OpenCode 看竞态，DSH / Kimi 看恢复与任务边界**。Pi、jcode、Claude Code CLI 用于验证边界，而非当作 Ash Web 协议蓝本。

## 1. 从源码能确认什么

盘点范围为 `tmp/` 的参考项目；`ash-schema10` 是 Ash 迁移样本，`process-*`、`ui-review` 等是本地验证产物，不当作独立产品。`opencode-v2.0.28` 是另一份源码快照，不能与当前 `opencode` 检出混引；`claude-code-main` 是非官方镜像，Claude 的对外行为以公开文档为准。

### Codex App Server：历史、通知、控制请求各有确切职责

检出 [`970111f6c`](https://github.com/openai/codex/tree/970111f6cb62cc02fe36a82ea7d71b37a2889c97)。

- **历史有分层。** `thread/read` 可只读元数据，`thread/turns/list` 分页并可选择 Item 投影深度，`thread/items/list` 可用 Turn 内 Item 锚点；这两种分页被显式标注可并发。`thread/resume` 还可实验性附带首个 Turn 页，并将活动 Turn 合入该页。**出站有界不等于存储扫描有界**：这条分页实现仍从 rollout 重建历史以处理回滚等事实，不能从响应大小推出 IO 成本。见 [RPC 注册](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/common.rs#L877-L906)、[页类型](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/v2/thread.rs#L1723-L1809)、[分页读取实现](../../tmp/codex/codex-rs/app-server/src/request_processors/thread_processor.rs#L3323-L3343)、[恢复合入活动轮](../../tmp/codex/codex-rs/app-server/src/request_processors/thread_lifecycle.rs#L760-L812)。
- **正文直推，其他对象不必同一种更新方式。** `item/started`、`item/completed` 携带 `ThreadItem`，`item/agentMessage/delta` 用 `threadId / turnId / itemId` 定位。线程状态通知带状态值；实验性 `thread/queue/changed` 只带 `threadId`，队列用独立分页读取。见 [事件名](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/common.rs#L1977-L2027)、[Item 通知](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/v2/item.rs#L1345-L1355)、[完成与正文 delta](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/v2/item.rs#L1423-L1453)、[队列条目与页](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/v2/thread.rs#L935-L979)、[队列提示](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/v2/thread.rs#L2179-L2184)。
- **恢复的是当前事实和未决请求，不等于回放全部 token。** 恢复响应之后会重送该线程仍 pending 的服务端请求；审批请求还可有独立于 Item 的 `approvalId`（一个 Item 可对应多个回调）。实验性 `thread/timeline/list` 另从存储返回普通／realtime 条目和 Turn 边界，不应把它当成通用通知续传。`process/spawn` 的连接级 handle 也不是可跨连接恢复的会话任务 ID。见 [恢复发包顺序](../../tmp/codex/codex-rs/app-server/src/request_processors/thread_lifecycle.rs#L935-L966)、[请求重送实现](../../tmp/codex/codex-rs/app-server/src/outgoing_message.rs#L463-L482)、[审批类型](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/v2/item.rs#L1560-L1580)、[实验性时间线 DTO](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/v2/thread.rs#L1880-L1947)、[独立进程范围](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/v2/process.rs#L19-L34)。

**可借鉴：**有界时间线和显式稳定身份；按状态是否需要立即显示选择直推或失效提示。不照搬它的事件命名、命令输出流或审批重送承诺，也不将 `item/completed` 直接解释成 Ash 的入库确认。这里验证的是 App Server 和开源 TUI 的职责，[TUI](../../tmp/codex/codex-rs/tui/src/chatwidget.rs#L1246-L1258)也区分历史 cell 和活动 cell，不能据此断言桌面客户端的 reducer。

### OpenCode：Web 快照与实时合并，以及分读队列的实证反例

检出 [`d5bb993278`](https://github.com/anomalyco/opencode/tree/d5bb993278fb64730f49fc6a9ffc315f3262f6f4)，本地 `package.json` 标为 `2.1.4`。

- 消息 API 可传方向、游标和限制并返回前后页游标；客户端先读最新一页，向前翻时去重合并。实时 reducer 对模型步骤／正文处理 start、delta、end，结束值可替换临时文字。见 [请求与响应](../../tmp/opencode/packages/client/src/effect/api/api.ts#L1373-L1395)、[最新与翻页](../../tmp/opencode/packages/client/src/solid/data.ts#L1758-L1782)、[旧页合并](../../tmp/opencode/packages/client/src/solid/data.ts#L1817-L1845)、[正文 reducer](../../tmp/opencode/packages/client/src/solid/data.ts#L930-L1011)。
- `server.connected` 后重新读活动会话，用在途生命周期事件覆盖快照；队列 inbox 也保留在途更新再应用于响应，避免复活已交付输入。**源码明确指出独立读 pending 和消息有窗口漏洞：认领可让两个快照都漏掉该输入**；新会话暂跳过这两次初读。这些代码没有证明通用断线回放或跨资源原子快照。见 [重连活动状态](../../tmp/opencode/packages/client/src/solid/data.ts#L664-L690)、[竞态说明与处理](../../tmp/opencode/packages/client/src/solid/data.ts#L707-L716)、[inbox 补读](../../tmp/opencode/packages/client/src/solid/data.ts#L1533-L1564)。

- **别混用版本和事件面。** 当前检出另有按 aggregate 订阅、捕获水位、补日志并交付 `log.synced` 的路径。文字／思考的 `Delta` 是仅实时传输的事件，`Ended` 提供持久的完整值，所以日志重放并不补发每个 token。`tmp/opencode-v2.0.28` 只保留部分前端源码；该目录能确认 `server.connected` 区分首次连接和重连、优先刷新正在用的目录，不能用它证明后端存储与 SSE 实现。见 [事件持久性](../../tmp/opencode/packages/schema/src/session-event.ts#L396-L467)、[当前日志跟随](../../tmp/opencode/packages/core/src/bus.ts#L834-L875)、[2.0.28 版本字段](../../tmp/opencode-v2.0.28/package.json#L2-L5)、[2.0.28 前端连接处理](../../tmp/opencode-v2.0.28/packages/app/src/runtime/server/server-sync/connection.ts#L4-L28)。

**可借鉴：**先建记录再追加，完成值校准；迟到回包不得把新状态覆盖回去。Ash 可以用同一基线和批次直接解决输入跨队列／正文的交接，不把各组件自己的在途合并扩散成多套规则。

### DSH：持久历史、瞬态控制、任务输出可以分开恢复

检出 [`22ddee379`](https://github.com/deepseek-ai/deepseek-harness/tree/22ddee3792402c3e70ec5f86a63c3e3e895a2f60)。

- `follow()` 先注册事件监听，再读取快照切点；开头返回有界持久记录窗口和游标，按需带助手实时基底。控制流另有完整 baseline 和后续替换帧。这套机制以 DSH 的持久日志为基础；不能推断 Ash 也需要把 token 做成永久事件。见 [follow 捕获顺序](../../tmp/deepseek-harness/packages/api/session-controller/src/history.ts#L120-L203)、[控制流](../../tmp/deepseek-harness/packages/api/session-controller/src/control.ts#L39-L59)、[Web 投影说明](../../tmp/deepseek-harness/docs/subsystems/web-client.zh.md#L35-L75)。
- 后台任务按会话订阅任务名册，按 JobId 单独看日志。输出流以字节位置恢复；保留窗口内的输出被淘汰时显式标 `lossy`，终态在当前流输出排完后交付。不等于任务一定能跨 Host 重启恢复。见 [JobList / JobFollow](../../tmp/deepseek-harness/packages/api/job-controller/src/types.ts#L14-L90)。

- Web 的同一个 assembler 分别提供 `replaceWindow` 和 `append`：重建窗口时重建位置索引，尾部有连续事件时只增量更新受影响对象。控制帧与内容流可以有各自职责，组件不必分别理解落盘日志和模型增量。[客户端合并实现](../../tmp/deepseek-harness/packages/client/ui-conversation/src/client/conversation/assembler.ts#L220-L275)

**可借鉴：**快照切点与实时基底分清；任务摘要进详情范围，体量大、独立保留的日志另开按需读取。借恢复职责，不移植日志存储或投影注册框架。

### Pi：本地 SDK 的简单模型，不等于 Web 同步协议

检出 [`d5b3de22d`](https://github.com/earendil-works/pi/tree/d5b3de22d0e24a3e9c38a9410d3329b099717283)。

- 本地 RPC 用 stdin/stdout JSON lines。`get_messages` 直接取整份消息，`get_state` 独立读 streaming、compacting 和待处理数量；队列控制另有 `steer`、`follow_up`、`clear_queue`。内部 reducer 用 `streamingMessage` 暂存，`message_end` 再转入 messages。这没有提供多客户端分页或断线回放契约。见 [RPC 传输](../../tmp/pi/packages/coding-agent/src/modes/rpc/rpc-mode.ts#L50-L62)、[状态与队列命令](../../tmp/pi/packages/coding-agent/src/modes/rpc/rpc-mode.ts#L416-L463)、[消息读取](../../tmp/pi/packages/coding-agent/src/modes/rpc/rpc-mode.ts#L668-L674)、[Agent reducer](../../tmp/pi/packages/agent/src/agent.ts#L568-L612)。

- 持久历史是带父链的 JSONL 条目，不是 RPC 的 UI 消息数组。在这条事件路径上，`message_end` 先送扩展和监听器，之后才尝试追加条目。至少对 Pi 不能把「收到结束」当作「持久化已成功」；Ash 的确认批次必须以存储提交结果为准。见 [SessionManager](../../tmp/pi/packages/coding-agent/src/core/session-manager.ts#L1160-L1195)、[通知与写入顺序](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L1142-L1168)。

**可借鉴：**瞬态状态与存储历史分开。不要拿整段 messages 重读或内部临时消息切换替代 Ash 的分支分页与稳定 ItemId。

### Kimi Code：按订阅粒度交付，断流时有限追赶

检出 [`eb1205c40`](https://github.com/MoonshotAI/kimi-code/tree/eb1205c4023a5ed719bf62f2257c67cbe56a0aba)。

- **有两套恢复坐标。** 常规 WS 的 durable 事件用会话 `{seq, epoch}` 追赶，超出缓冲或游标失效就重新取快照；常规 volatile delta 不走该回放。`subscribe_v2` 的 transcript 另按 Agent 选择 `off / turn / block / delta`，有自己的基线、增量和 `transcript_since`。其增量追赶使用运行态内存中每个 Agent 最多 2,000 批的日志，不等于通用持久事件回放。见 [Server API](../../tmp/kimi-code/docs/en/reference/server-api.md#L2402-L2410)、[转录日志实现](../../tmp/kimi-code/packages/kap-server/src/services/transcript/transcriptService.ts#L256-L299)。
- 历史按 Turn 分页；活动视图可用增量补洞，覆盖不足则重读，并尝试恢复已加载的历史窗口。见 [转录分页与追赶路由](../../tmp/kimi-code/packages/kap-server/src/routes/transcript.ts#L120-L255)、[检查界面恢复路径](../../tmp/kimi-code/apps/kimi-inspect/src/components/ChatView.tsx#L240-L325)。

- 可恢复的 wire journal 与面向展示的 transcript 各有类型；后者把任务状态折成可引用的事实。提交队列有自己的 prompt ID，恢复队列会重建 waiter；不能据此承诺所有崩溃时点的任务都可恢复，子 Agent 恢复路径也明确提示未完成工具的结果可能丢失。[wire 持久化](../../tmp/kimi-code/packages/agent-core-v2/src/wire/wireService.ts#L105)、[展示投影](../../tmp/kimi-code/packages/transcript/src/history/foldFacts.ts#L312-L330)、[重建队列](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L501)、[子 Agent 恢复说明](../../tmp/kimi-code/packages/agent-core-v2/src/agent/task/taskService.ts#L1604)。

**可借鉴：**范围决定要推多细，摘要订阅不必收到正文；是否做短期追赶，可与封存历史分开决定。Ash 首版已有重新取基线的正常路径，只有重取成本或断线体验测出问题，才考虑加有界批次缓冲，不先铺两套续传协议。

### jcode：当前会话快照与附着恢复

- **jcode** [`3ec247e0`](https://github.com/1jehuang/jcode/tree/3ec247e0b02f52c6481e4106f6cd74c3cc616db5)：内部 daemon/TUI 可用已渲染历史前缀校验，吻合才只补后缀；运行轮次继续执行是选择项，重附取持久历史再接未来事件，不补漏掉的 delta，也不保证跨 daemon 退出。公开 SDK 的 `globalEvents` 各会话分开接入，无跨会话总序，不回放断开期间事件，缓冲满则报错。见 [内部协议](../../tmp/jcode/crates/jcode-protocol/src/wire.rs#L176-L193)、[前缀比较](../../tmp/jcode/crates/jcode-app-core/src/server/client_state.rs#L480-L508)、[公开 SDK 契约](../../tmp/jcode/sdk/typescript/README.md#L344-L365)。Ash 可借鉴「已确认范围才补后缀」和显式溢出，不需要整段历史指纹；不可把内部 `history_base` 当公开 SDK 分页接口。
- 持久会话有独立 `compaction_state`；soft interrupt 则是在安全点消费的内存输入队列，不等同于可跨进程恢复的未执行历史。见 [会话结构](../../tmp/jcode/crates/jcode-base/src/session.rs#L103-L125)、[soft interrupt 队列](../../tmp/jcode/crates/jcode-agent-runtime/src/lib.rs#L1-L16)。

### ZCode V4：最接近 Ash 讨论稿的线上形状

检出 [`3c5b2276`](https://github.com/zai-org/ZCode/tree/3c5b227649371507ddc4eb46ac5133afe6db1cab)。

- **一份投影，不是整份历史。** `ConversationSnapshot` 把窗口化 `rows`、会话控制、队列、待处理交互、子 Agent、后台工作和 workflow 摘要放在同一份有水位的快照里。实时用 `row.upserted` 做结构替换、`row.delta` 追加内容；控制状态按类型替换。`turnId` 是 row 上的标签，Ash 不必丢掉自己的 Turn 层。见 [快照](../../tmp/ZCode/packages/shared/src/zcode-protocol-v4/snapshot.ts#L488-L528)、[行模型约定](../../tmp/ZCode/packages/shared/src/zcode-protocol-v4/rows.ts#L1-L8)、[增量类型](../../tmp/ZCode/packages/shared/src/zcode-protocol-v4/delta.ts#L106-L131)。
- **基底有明确契约。** 帧带主题、`subscriptionId` 和 `(fromSeq,toSeq]`；客户端只在 `fromSeq` 接上本地水位时应用，不猜缺失事件。同一个投影 Store 处理快照和增量，冷页合并使用行 ID。客户端只有真持有基底时才能带 `{logEpoch,seq}` 请求续接，否则用快照。见 [订阅参数](../../tmp/ZCode/packages/shared/src/zcode-protocol-v4/transport.ts#L110-L130)、[帧类型](../../tmp/ZCode/packages/shared/src/zcode-protocol-v4/transport.ts#L163-L190)、[投影 Store](../../tmp/ZCode/packages/ui/src/v4/conversationProjectionStore.ts#L1-L8)、[旧页合并](../../tmp/ZCode/packages/ui/src/v4/conversationProjectionStore.ts#L1053-L1073)。
- **能订阅不等于会持久化。** V4 的队列明确在 CLI 进程退出时不保留，这点和 [Ash 的持久化待执行队列](../../PROTOCOL.md#L235-L237)不同。后台命令日志单独读取有界文件快照，不塞进会话快照。已结束子 Agent 的目录刷新保留之前加载的容量，避免新增一条就挤掉阅读中的旧条目。见 [队列契约](../../tmp/ZCode/packages/shared/src/zcode-protocol-v4/snapshot.ts#L213-L228)、[日志 DTO](../../tmp/ZCode/packages/shared/src/background-bash-output.ts#L3-L13)、[子 Agent 页](../../tmp/ZCode/packages/ui/src/hooks/useSessionSubagents.ts#L92-L175)。

**可借鉴：**类型化小对象替换、文字单独追加、先校验基底再合并。不要引入它的队列丢失语义、`rowId` 或额外续传路径来换取表面的协议相似。

### Claude Code：终端流与可恢复会话不是同一份数据

本地是[非官方来源的源码镜像](../../tmp/claude-code-main/README.md#L1-L21)，不用于证明当前产品的私有协议。镜像中的 REPL 把正在生成的文本作为独立显示状态，并明确过滤不应落盘的进度记录；这只说明这个样本的 TUI 分工。公开 CLI 文档则分别定义 `stream-json` 的可选 partial、子 Agent 归属 ID、JSONL 会话恢复及后台工作结束行为；它们不能推出 Web 会话的多客户端同步或重放保证。见 [REPL 文本状态](../../tmp/claude-code-main/src/screens/REPL.tsx#L1458-L1473)、[进度与持久边界](../../tmp/claude-code-main/src/screens/REPL.tsx#L1598-L1607)、[CLI 流与子 Agent](https://code.claude.com/docs/en/headless#stream-responses)、[会话恢复](https://code.claude.com/docs/en/headless#continue-conversations)、[后台工作](https://code.claude.com/docs/en/headless#background-tasks-at-exit)。

### 已有对照：Vercel AI SDK 与 StepCode

[Vercel 源码对照](ash-history-live-message-model.md#vercel-ai-sdk-怎么做)已核对 `text-start/delta/end`、工具 part 的身份以及应用负责持久化／恢复。StepCode 这里仅使用用户提供的打包代码还原：快照建立、`agent` 临时更新、`entries` 权威对账、同一套组件渲染。没有独立核实其顺序保证，不用它证明 exactly-once；Ash 有稳定 ItemId，可把最终对账做成同一 Item 的确认更新，而不从 `liveItems` 搬进 `timelineItems`。

## 2. 综合成 Ash 的一套方案

```text
历史分页 / 活动快照 ── 按范围填入 ─┐
                                 ├─→ 同一份会话状态 ─→ 时间线 / 队列 / Agent 树
会话详情批次 ─────── 按身份更新 ─┘
全局摘要订阅 ─────────────────────→ 会话列表
详情、资源、任务日志 ──────────────→ 按需显示
```

两种极端都不选：**全部变更提示后反查**，会把高频正文和跨区认领的校准成本推给客户端；**全部变化做成可回放的持久事件**，则要同时设计保留、回放、清理和断代。首版只直接推当前视图需要的变化，需要一起展示的事实同批提交，重连恢复当前状态而不是每一个中间状态。

| 层 | 建议定下来的职责 | 后期怎么扩展 |
| --- | --- | --- |
| 封存历史 | `turn / item / row` 用游标分页；`item_detail` 点开才取。封存 `head` 表示分支上**连续确认**的边界，不等于最大完成顺序。 | 加搜索、锚点、导出不影响流。若 T2 早于 T1 完成，`head` 不跳过 T1；将来引入并行时另定义完成但尚未纳入连续历史的窗口，首版不提前做。 |
| 会话详情 | 一次有范围的 watch；快照包含同一切点的活动窗口、队列首窗、会话与可见子会话摘要。实时直接更新已知 ID，正文／思考可追加；权威封存或撤回同批发布。 | `task`、`approval` 需要时各有自己的 ID、初始状态和移除／结束语义。任务不受 Turn 结束限制；审批可引用 Item，不用等于 Item。可加入详情订阅，不触发历史重算。 |
| 全局摘要 | 全局流只承载会话摘要、列表关系；不推正文、队列内容、任务日志。 | 摘要与详情同源，但各有范围和序号。只在确需共享缓存时定义实体版本；不同 watch 的 `seq` 不比较。 |
| 大数据／冷数据 | 资源、完整参数、任务日志独立按需读。高频正文不使它们无条件刷新。 | 任务实时日志真有需求时用独立按字节位置的流，定义丢失范围；会话消息无需接收 stdout。 |

**默认操作少而强类型。** 低频小对象按 ID 替换，已加载集合按范围替换或显式增删，正文靠明确目标的 `text_delta`。不引入 `data: any`、任意 JSON Patch 或通用事件日志。工具组依然只用 `row` 的边界和统计；未封口标题引用同一份 Item，封口后只看统计。

### 哪些要一起生效

| 场景 | 交付规则 |
| --- | --- |
| 首次认领／取消待执行输入 | 认领时按同一切点移出队列、更新 `turn/item/row`，保留 `ItemId`；取消待执行输入不凭空追加正文。 |
| 活动内容收尾 | SQLite 确认的 `item`、封口目录、`turn` 终态同批；没确认的临时项显式撤回。不能用「流已经结束」替代持久化结果。 |
| 普通文字增长 | 只更新正文，不重算目录、队列或 Agent 树；引起行类型或组边界变化时才携带对应目录变动。 |
| 子 Agent 状态、后台任务进度 | 各自按 `session` 或未来的 `task` ID 更新；摘要可订阅，正文和日志不随父会话状态自动下发。 |
| 压缩 | 活动 Turn 可说明正在压缩；已经产生的摘要仍用 `summary` Item。不要把模型上下文压缩直接等同于用户历史删除。 |

### 哪些坐标不能混用

- 历史游标回答「这个分支已确认到哪里」，用于多轮补洞和分页；`position` 回答 Turn 内顺序。
- watch 的代次／批次序号回答「本订阅有没有少一批」，只在同一个范围和代次内比较。
- 文本追加基底回答「这个片段要拼在哪份预览上」。即使批次连续，另一份截断预览也不能替换追加基底；无法证明时发完整 `item` 或重取基线，不拼出错误正文。

队列是否直推不必一次定成产品全局规则：**当前详情的有界队列首窗随快照，认领时同批更新首窗与时间线**；后续页按需读。仅列表计数、未观察的队列或不需要原子呈现的低频读可用轻量失效。不能用一个 `queue_changed` 含糊代替当前详情从排队移到正文的权威变化。

## 3. 活动分页：保留有序入口，去掉无关重试

考虑：旧工具组 G1 的成员不变，页读取从 `seq=42` 开始；返回前，另一条消息收到 `seq=43..87` 的文字。若依据整个 watch 水位，G1 会过期；但这一页与新的文字没有交集。

建议先做**服务端按读取依赖验证，成功页仍有序交付**。不要在多个 UI 读者分别实现合并或把每个字段都发出版本号：

1. 读页时从一致投影得到页数据与内部读依赖：scope、当前权限、页边界／成员／顺序，以及实际返回的对象。`seq` 只是传输次序，不是该依赖。确认范围必须与页面同步读出，不能用「数据库请求完成时的最新序号」冒充版本。
2. 进入发布者时，先核对 watch 与读取范围。若页结构和返回对象仍有效，直接把结果插到**当前已发布**水位之后，`at_seq` 表示安装边界；不要求和开始读取时的全流序号相等。若只有本页实体的数据更新，只有能从同一视图取得当前值并重新校验预算时才替换后交付，否则重读本页；不能标成当前版却发送旧值。如果影响成员、可见范围或游标，重投影或返回明确的 `stale_cursor / stale_view`，不伪造空页。
3. 客户端只在同 scope 的顺序接入点安装成功页，更新成员覆盖与对象，不重置本地开合。快照只代替声明过的窗口；没读的范围保持未知。断线重取当前基线并以封存游标补多轮缺口，不尝试复播旧 token。服务端不能证明连续时显式收流。

与现稿相比，线上不必增加新的版本字段；真正的新工作是服务端能够廉价判断依赖，而不是用全会话指纹重算。首个实验可用队列版本、目录／组结构版本和返回对象的修改标记，分别确认它们何时推进；这些是实现候选，不是要为所有字段创建时钟。若活动页依赖太细或相关目标持续更新也导致饥饿，再比较**按实体版本合并页**，或者**单次有界快照租约**；不要同时交付三条正常路径。停用原设计里的「精确读序号重试」是推荐方向，不表示新算法已证实可行。

## 4. 先验证什么

| 案例 | 必须观测的结果 |
| --- | --- |
| 旧组翻页，另一条消息持续增长 | 页能及时安装；不为无关 token 重读或阻塞正文；同页若真有较新值不回退。 |
| 快照正在读时认领、组分页途中拆组 | 同一输入从队列到正文只出现一次；旧页不能复活撤回记录，也不能越过分支可见边界。 |
| 断线跨两轮、后台任务仍跑／审批仍待答复 | 按历史边界补齐连续封存范围，活动快照重建动态对象；子会话、任务、审批的结束状态不由父 Turn 推断。 |
| 高速生产遇慢客户端 | 有界缓冲，超限明确重建；不能静默跳过 delta 或让分页一直重试。记录页延迟、重试率、流延迟和缓冲峰值。 |

当前仅做了源码及契约对照；上表是拟实施验收，不是已有测试结果。旧设计稿作为待评审基线，不改现网协议、数据库或运行实现。
