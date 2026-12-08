# StepCode、DeepSeek Harness、OpenCode：会话数据模型对比

本文对比的是**会话、历史、实时与 UI 的数据模型**，不是 LLM。StepCode 依据用户提供的打包代码还原，未找到可独立核对的本地检出。DeepSeek Harness（DSH）核对 `tmp/deepseek-harness` 的 `22ddee3792`；OpenCode 核对完整检出 `tmp/opencode` 的 `d5bb993278`（本地 `package.json` 为 `2.1.4`），不混用 `tmp/opencode-v2.0.28` 的部分前端源码。只静态核对，未启动服务或做性能测试。参见[更广的项目对照](ash-session-protocol-comparison.md)。

## 一张表看差别

| 维度 | StepCode（按还原） | DeepSeek Harness | OpenCode（此版 Web 路径） |
| --- | --- | --- | --- |
| 基本单位 | `SessionEntry`：消息、压缩、分支摘要、自定义条目等。 | `SessionEvent`：按 `seq` 排序的持久事实。一次助手生成另有实时 `attemptId`。 | `SessionMessage`：按消息分页的投影对象；助手消息内是 `text / reasoning / tool` 内容块。后台另有持久事件与消息投影。 |
| 首次 / 历史 | `SessionSnapshot.entries` 加会话状态、队列等；`entries` 事件可增量追加或 reset。未独立验证分页、大小边界。 | `follow()` 首帧给 `records + cursor + hasMore + projections`，可带当前生成基底；旧页用 `throughSeq / beforeSeq` 读日志窗口。 | `message.list` 返回 `data + cursor`；客户端先取最新一页，向前翻页按消息 ID 合并。消息页不是事件原文。 |
| 实时文本 | SSE `agent` 带 `revision`、消息更新和文字片段，`appendedTo` 描述追加基底。 | `assistant-stream` 走 `start / chunk / end`；用 `attemptId` 和 chunk `index` 定位，持久事实另用日志 `seq`。 | `text.started / delta / ended`；事件 schema 携带 `assistantMessageID` 和块序号 `ordinal`，客户端更新现有助手消息中的活动文字块。思考有同类事件。 |
| 前端归并 | 历史投影为 `timelineItems`，实时进 `liveItems`；共用渲染组件，但临时消息和正式条目可能换 ID。 | 同一事件窗口进入 Conversation assembler，建立稳定 Context；Chat 和 Trajectory 从同一事实分别投影，可有不同展示模型。 | 最新页、旧页和实时 reducer 都更新 `session.message[sessionID]`，按消息 ID 找目标，不需要把助手正文从独立的 live 列表搬进历史列表。 |
| 最终校准 | `message_end / agent_end` 收临时展示；`entries` 到达后用正式条目对账。不能把前者直接当作落盘确认。 | Attempt `end` 显式给 `committed(eventType, seq)` 或 `abandoned`，可以把临时生成与确定的持久事件关联；不是每片 token 一条独立持久事件。 | `delta` 只实时发，`ended` 是带完整值的持久事件；UI 用完整 `text` 覆盖先前的拼接值。这里是内容块完成，不等于整个会话结束。 |
| 侧边状态 / 重连 | 快照还包含队列、子 Agent、待交互事项等；有单独 SSE 更新。`revision` 可用来拒绝旧快照，不证明任意乱序可恢复。 | 控制状态用自己的 baseline + projection updates；任务按会话看名册、按 JobId 读输出。重连重建持久窗口和当前助手基底，不靠旧 token 逐片重放。 | 收到 `server.connected` 后刷新活动状态；inbox 独立读并合入在途更新。另有持久日志跟随，但不补发仅实时的文本 delta。 |

## 同一句话「你好世界」怎么落到页面上

- **StepCode：临时条目与正式条目对账。** `message_update` 把「你好」和「世界」拼到 `message-live`。`message_end` 可先把结果合进时间线，随后 `entries` 以正式 Entry 校准。`message-live` 与 `message-${entryId}` 并非同一个身份；共用 UI 组件并不免除交接逻辑。依据：用户提供的 `Cx / oS / zx`、`Qx` 和 `hb` 还原；并非独立复现。
- **DSH：生成尝试与持久事件关联。** `start(A)` 建立一次生成，`chunk(A, index, …)` 更新当前展示；`end(A, committed(seq=N))` 指向一个 `assistant/message` 或 `assistant/attempt` 事件，或者标记 `abandoned`。有界历史窗口和这次尝试的实时基底可以同时带回，仍用不同坐标表示。[帧定义](../../tmp/deepseek-harness/packages/api/session-controller/src/types.ts#L476-L552) · [监听与快照切点](../../tmp/deepseek-harness/packages/api/session-controller/src/history.ts#L145-L203) · [持久与实时如何共用投影](../../tmp/deepseek-harness/docs/subsystems/web-client.zh.md#L36-L72)
- **OpenCode：更新同一个消息块。** 先建助手消息 `M`，`text.started` 建空块、`text.delta` 追加、`text.ended` 用「你好世界」替换其内容。旧页的消息和实时更新进入同一个集合；并不意味着旧回包可以覆盖新状态。[助手消息和内容块](../../tmp/opencode/packages/schema/src/session-message.ts#L170-L206) · [助手消息字段](../../tmp/opencode/packages/schema/src/session-message.ts#L221-L245) · [持久与实时事件](../../tmp/opencode/packages/schema/src/session-event.ts#L396-L469) · [前端文字合并](../../tmp/opencode/packages/client/src/solid/data.ts#L998-L1011) · [前端历史安装与翻页](../../tmp/opencode/packages/client/src/solid/data.ts#L1758-L1845)

### 三个容易混淆的点

1. **OpenCode 有持久事件，不代表 UI 直接渲染或逐条回放事件。** SQLite 有独立 `session_message` 投影表（按会话、序列索引）和 `session_inbox`；历史公开响应是消息对象与游标。其 Web 代码还指出，消息与 pending 的初读不是一个原子快照：输入可以恰在两读之间被认领，两边都漏掉。收到连接事件后的状态补读、inbox 在途补丁，与持久日志跟随是不同路径。[投影表和队列表](../../tmp/opencode/packages/core/src/session/sql.ts#L84-L123) · [消息查询](../../tmp/opencode/packages/protocol/src/groups/message.ts#L23-L42) · [返回投影](../../tmp/opencode/packages/protocol/src/groups/message.ts#L103-L115) · [竞态说明](../../tmp/opencode/packages/client/src/solid/data.ts#L664-L716) · [队列补读](../../tmp/opencode/packages/client/src/solid/data.ts#L1533-L1564) · [持久日志跟随](../../tmp/opencode/packages/core/src/bus.ts#L834-L875)
2. **可恢复会话不等于所有状态只能从正文恢复。** DSH 的 `control` 是另一个基线加替换值的流；后台任务用名册和单任务输出流，输出有单独游标及 `lossy` 语义。这并不承诺进程重启后任务一定继续。StepCode 的侧边状态也不是都塞在 `entries`；OpenCode 将 inbox 与消息分开，只是认领这类跨两者的变化需要特别保证一致。[控制帧](../../tmp/deepseek-harness/packages/api/session-controller/src/types.ts#L554-L570) · [任务名册和输出流](../../tmp/deepseek-harness/packages/api/job-controller/src/types.ts#L14-L90)

3. **结束、写入和崩溃持久性不是一回事。** DSH 的 attempt `committed` 对齐了一个日志事件，`turn/end` 本身并不等待 `flush`；OpenCode 的 `session.text.ended` 是持久事件类型，不是整个 Turn 的终态，也不能凭事件名推出数据库的崩溃耐久性。[DSH 的 Turn 结束语义](../../tmp/deepseek-harness/packages/core/session/src/types.ts#L287-L300) · [DSH 写入与 flush](../../tmp/deepseek-harness/docs/subsystems/persistence.zh.md#L357) · [OpenCode 流式结束与步骤结束](../../tmp/opencode/packages/schema/src/session-event.ts#L349-L375)

## Ash 应该借哪一层

**展示合并选 OpenCode，确认语义借 DSH，详情覆盖范围借 StepCode。** 这不是把三个协议拼到一起：

- **同一份展示状态。** 保留 Ash 的 `turn / item / row` 与 `item_detail`。历史读页和实时批次按各自语义进入同一份状态；`row` 管位置、分组和统计，`item` 管内容。不要既维护 `timelineItems` 又维护 `liveItems`，也不改成 DSH 的事件日志真源或 OpenCode 的助手消息大对象。
- **显式确认，而非另建一条对账流。** 从第一次实时展示就用最终 `ItemId`。文字只发 `text_delta`；工具等小对象按 ID 更新。确认时用权威值更新该 Item；收尾时最后确认／撤回、目录变化和 Turn 终态同批生效。如此获得 DSH 明确确认／放弃的语义，不需要复制它的 attempt wire 结构。
- **一个有界详情基线，状态各有类型。** 当前会话、活动正文、队列首窗、子会话摘要可以在同一详情快照里更新，不意味着都是 Item。重点保证队列项认领与正文插入同批；未来任务以自己的 ID 订阅，重日志按需读。全局订阅仍只需要摘要。
- **分页游标、流序号、文本基底分开。** 重连重新取当前详情，按历史边界补已提交的多轮缺口；首版不提供任意 delta 回放。迟到的历史页能补以前未知的范围，不能覆盖较新的对象或撤回；活跃分页不应仅因无关 token 而反复重试。

这四条是对 Ash 的设计建议，不是以上项目都提供的保证。它们都不要求修改 Ash 的 SQLite 持久结构。后续会话提案见[扁平会话设计](../flat-session-design.md)。
