# 扁平会话 Item：模型失败、半截输出与重试的源码对照

只静态查阅 `tmp/` 的本地检出和仓库内测试断言；未运行项目或测试，未联网，也未读写真实会话数据。本文补充[消息失败、取消和回收](message-failure-recovery.md)：着重区分 **错误记在哪个对象、部分输出何时成为持久记录、哪份历史实际发给模型**。这里的「自动重试」指当前运行再次发出模型请求；用户新提交、收尾修复、进程重启后的续跑不是同一操作。「落库」泛指写入项目自己的持久记录，不承诺每次写入即同步刷盘。

## DeepSeek Harness：失败尝试可审计，不冒充助手消息

本地 `22ddee3792`。会话挂载 persistence 才有磁盘写入；无后端时同一套事件只留在内存。[后端与写句柄生命周期](../../tmp/deepseek-harness/packages/core/agent-loop/README.md#L114-L116)

- **错误与半截写在不同事件。** 已启动的普通失败流写 `assistant/attempt {turn, step, stream}`；若是流迭代抛异常，记录后重抛；若是流返回 `finish.kind=error|aborted`，先记 attempt 再询问恢复策略。尚未启动的同步失败不生成 attempt。最终未恢复的执行异常在 `turn/end.reason={kind:'error', error:…}` 保存结构化错误（未知异常为 `UNKNOWN`）；本地取消信号导致的终止则写 `{kind:'aborted', reason}`。因此不能把 `assistant/attempt` 一概当作带错误字段的对话消息，也不能只凭 `finish.kind='aborted'` 推定是用户取消。[attempt 类型](../../tmp/deepseek-harness/packages/core/session/src/types.ts#L343-L363) · [流异常和结算](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L481-L556) · [Turn 终态](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L395-L418)
- **模型上下文不含普通失败 attempt。** 请求由 `session.deriveMessages()` 构造，投影不接受 attempt 或 Turn 终态。收到本地取消信号时，有可保留内容则另写 `assistant/message(interrupted:true)` 并追加到模型历史（不包含未派发的 tool call），无可保留内容才写 attempt；退避中取消不会把之前已失败的 attempt 升格为消息。[请求派生](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L719-L737) · [消息投影](../../tmp/deepseek-harness/packages/core/session/src/surface.ts#L108-L151) · [取消结算](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L495-L523) · [退避取消和成功重试测试](../../tmp/deepseek-harness/packages/core/agent-loop/tests/cancel.spec.ts#L692-L775)
- **重试同一个 step，不重交用户输入。** `agent/request-error` 只在上述流终态失败分支调用，默认无动作；返回 `retry` 才回到同一步的请求循环。挂载 `llm-retry` 时，普通策略按 provider 的错误码、预算和可接受等待挑选（缺省为最多 5 次重试；默认含限流、服务器、超时、传输及空响应），另有无次数上限的 `always`；插件写 `llm/retry`，可取消退避结束才写 `llm/retry-started`。原用户输入只在首尝试纳入，运行时上下文仍可能刷新。重启只修复残缺日志尾部，不从该记录盲目重派工具。[策略默认](../../tmp/deepseek-harness/packages/llm/llm/src/retry-policy.ts#L14-L24) · [策略执行](../../tmp/deepseek-harness/packages/llm/llm-retry/src/index.ts#L159-L249) · [首尝试与重试](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L434-L472) · [重启收尾](../../tmp/deepseek-harness/packages/core/agent-loop/src/index.ts#L784-L809)

## Pi：失败状态与半截内容同属一个 assistant，模型投影再过滤

本地 `d5b3de22d`。以下指 coding-agent 常规 JSONL 会话和标准 provider 投影。

- **最终失败消息本身带错误。** 流动期间是 `message_update`；provider 发 `done` 或 `error` 时，统一取最终 `AssistantMessage` 发 `message_end`。会话在此点写 `type:'message'` entry，消息可同时有半截 content、`stopReason:error|aborted`、`errorMessage`；文件会话追加 JSONL，不逐个保存 delta。未到 `message_end` 的实时内容没有经过这条写入路径。低层见到 `error|aborted` 会发 `turn_end` / `agent_end` 并返回，不执行该失败消息里的工具。`stopReason='length'` 是另外的分支，不能混同。[增量／最终消息](../../tmp/pi/packages/agent/src/agent-loop.ts#L421-L465) · [低层终止](../../tmp/pi/packages/agent/src/agent-loop.ts#L250-L280) · [会话接收](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L1142-L1167) · [JSONL 写点和 entry](../../tmp/pi/packages/coding-agent/src/core/session-manager.ts#L1172-L1212)
- **原始历史可保留，模型不看该失败 assistant。** 常规 provider `transformMessages` 整条跳过 `error|aborted` assistant，而不是只滤 `errorMessage`。实际进入自动重试时，会先找失败 assistant 和属于它的匹配工具结果，对各条追加 `context_edit(targetId, null)`，刷新上下文投影，再开始可中断的退避；不把原始 entry 删除。因这个顺序，退避期间取消也不撤销已写的 context edit；禁用／耗尽时不靠这个分支写 edit，标准 provider 依然滤掉失败 assistant。[provider 过滤](../../tmp/pi/packages/ai/src/api/transform-messages.ts#L209-L233) · [持久上下文排除](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L1239-L1272) · [请求使用投影](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L787-L811) · [预算、排除和退避顺序](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L3818-L3868)
- **低层结束不等于整次重试结束。** 上层 `AgentSession` 在低层返回之后按已启用的设置、剩余预算和瞬时错误判定继续，不再创建一条 user；默认启用、最多 3 次重试。常规分类要求 `stopReason:'error'` 且错误文案命中可重试模式，排除额度等错误；上下文溢出走单独的 compaction 路径。取消不触发此自动重试，预算耗尽报告 `auto_retry_end(success:false,finalError)`。[自动继续及最终失败](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L1979-L2014) · [分类与 compaction 分界](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L3765-L3773) · [分类代码](../../tmp/pi/packages/ai/src/utils/retry.ts#L266-L271) · [默认值](../../tmp/pi/packages/coding-agent/src/core/settings-defaults.ts#L18-L23)

## Kimi Code：wire 保存失败半截，机器重试不把它再发给模型

本地 `eb1205c40`；以下指 `agent-core-v2` machine-backed loop。机器日志与用于 transcript 的 context/wire 投影不能混读。[机器日志接线](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L201-L223) · [context 事件入口](../../tmp/kimi-code/packages/agent-core-v2/src/agent/contextMemory/contextMemoryService.ts#L58-L73)

- **失败的半截与错误原因分开。** Delta 先累积，进入 `retrying`、`recovering` 或失败结算时，把可保留的缓冲内容写成 `content.part` 并补 `step.end(finishReason:'error')`；空内容滤掉，推理部分还有截断规则。重试等待有 `TurnStepRetrying` 通知。真正结束的底层 machine turn 会记 `turnEnded`，失败带 `errorMessage`；外层 `TurnEnded` 的失败上报另有结构化 `error`。用户取消属于独立 `cancelled/interrupted` 路径，可补齐中止工具结果。[累积](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L1500-L1528) · [失败/退避通知](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L1655-L1708) · [半截结算](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L1818-L1853) · [机器日志终态](../../tmp/kimi-code/packages/agent-core-v2/src/human/agent/machine.ts#L764-L803) · [取消收尾和外层终态](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L2071-L2108) · [结构化错误通知](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L2144-L2165)
- **自动重试使用旧的有效机器历史。** 远端失败先尝试专门恢复策略；否则按错误种类／HTTP 状态、预算判断是否退避（此机器策略默认 `maxAttemptsPerStep=10`，含首次；支持 `Retry-After`）。重试先回滚流 accumulator，再进入请求；普通请求的输入是原有 machine history 加本 Turn 已产生的正式条目，而不是 wire 的失败 `content.part`。没有可用恢复时进入 failed；等待中收到 abort 则停止。外层还能用注册的错误 handler 处理最终失败；若 handler 声明 retry，它显式从 `context.get()` 重建机器历史，此举不能套用普通自动重试的输入结论。[默认、分类和预算](../../tmp/kimi-code/packages/agent-core-v2/src/human/llm/requester/retry.ts#L3-L65) · [请求历史](../../tmp/kimi-code/packages/agent-core-v2/src/human/agent/turn.ts#L294-L300) · [回滚、退避和终止](../../tmp/kimi-code/packages/agent-core-v2/src/human/agent/turn.ts#L632-L727) · [外层错误 handler](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L2023-L2062)
- **不能反推“所有失败半截永不入上下文”。** context/wire fold 对 `step.end(error|interrupted)` 不立即封闭当前 assistant，仍能接收相同 step 的内容，下次 step/settle 可以封存非空内容。机器取消另有 `salvageAborted`，把符合条件的部分加入 `produced`；测试证实，用户主动取消后下一次请求带半截正文和一条中断提醒，而程序主动 abort 不加该提醒。普通失败持久化测试只确认 wire；这与“普通自动重试不重放旧半截”并不冲突。[context fold](../../tmp/kimi-code/packages/agent-core-v2/src/agent/contextMemory/loopEventFold.ts#L117-L178) · [取消保留分支](../../tmp/kimi-code/packages/agent-core-v2/src/human/agent/turn.ts#L401-L417) · [普通失败 wire 测试](../../tmp/kimi-code/packages/agent-core-v2/test/agent/loop/loop.test.ts#L390-L418) · [程序取消无提醒](../../tmp/kimi-code/packages/agent-core-v2/test/agent/loop/loop.test.ts#L1868-L1893) · [用户取消后模型输入的测试](../../tmp/kimi-code/packages/agent-core-v2/test/agent/loop/loop.test.ts#L1953-L1972)

## StepCode：未定位到可核对的本地源码

按 `tmp/` 目录名及项目元数据查找，未找到可确认的 StepCode 检出。`tmp/ZCode` 明确是 ZCode，CLI 在 `apps/zcode-cli/`，不把它当 StepCode。[ZCode 本地 README](../../tmp/ZCode/README.md#L14-L33)。[前次 StepCode 研究](stepcode-dsh-opencode-session-models.md)也注明仅据用户提供的打包代码还原；不能用其中的 `message_update` / `message_end` / `entries` 前端对账证明服务端失败落盘、自动重试、终止或模型上下文行为。本次这些格均记为未验证。

## OpenCode 2.1.4：已有输出时结算旧消息，再开新消息继续

完整检出 `d5bb993278`。流关闭时发 `session.text.ended` 的最终文字；投影写入 SQLite，前端用最终文字覆盖原槽。`session.step.failed` 另更新同一助手消息的完成态和错误，不删除其文字。[文字结算](../../tmp/opencode/packages/core/src/session/runner/publish-llm-event.ts#L218-L241) · [SQLite 投影](../../tmp/opencode/packages/core/src/session/projector.ts#L754-L772) · [客户端更新](../../tmp/opencode/packages/client/src/solid/data.ts#L978-L1011)

- **没有输出**时，可重试错误走 `Retry`，保留助手消息身份（可先建助手行显示退避）。**已有输出**且是可恢复流中断、工具没有拒绝或中断时，可走 `Continue`，先结算旧消息，再用新助手 ID 和显式提示继续。模型投影仍可包含旧的非空文字，但不会重用失败消息的一般 provider 元数据，未完成推理也不保留原生签名。不是所有错误都会接续。[重试分岔](../../tmp/opencode/packages/core/src/session/runner/step.ts#L182-L205) · [有输出的条件](../../tmp/opencode/packages/core/src/session/runner/step.ts#L261-L278) · [新助手 ID](../../tmp/opencode/packages/core/src/session/runner/llm.ts#L288-L311) · [模型投影](../../tmp/opencode/packages/core/src/session/runner/to-llm-message.ts#L155-L218)
- `tmp/opencode-v2.0.28` 的本地快照只覆盖部分客户端。能确认发送未获接受时回收草稿、已持久接受但响应丢失时同身份重试，不是模型半截输出的服务端证据。[发送测试](../../tmp/opencode-v2.0.28/packages/app/src/composer/submit.test.ts#L374-L490)

## Codex：持久化已完成的 Item，错误归执行终态

本地检出 `970111f6c`。流式 delta 用于实时呈现，完成的输出 Item 由 `handle_output_item_done` 记录到对话。`TurnComplete.error` 携带终态错误，rollout 持久化 `TurnComplete` 及符合历史模式的 `ItemCompleted`。客户端临时文本可能已经画出来，但不等于收到的每个 delta 可在重开时恢复。TUI 自己结算中断时的滚屏，不应当成服务端落库。[完成输出](../../tmp/codex/codex-rs/core/src/stream_events_utils.rs#L385-L410) · [执行终态](../../tmp/codex/codex-rs/core/src/tasks/mod.rs#L873-L889) · [rollout 策略](../../tmp/codex/codex-rs/rollout/src/policy.rs#L127-L155) · [TUI 收尾](../../tmp/codex/codex-rs/tui/src/chatwidget/streaming.rs#L86-L125)

## jcode、ZCode：重试从头来时，需要明确处理旧尾部

- **jcode** 的 `RetryRollback` 会清本次流的文字、推理和临时工具，再通知客户端回滚；普通终态错误并不是同一个事件。[服务器](../../tmp/jcode/crates/jcode-app-core/src/agent/turn_streaming_mpsc.rs#L853-L900) · [远端 TUI](../../tmp/jcode/crates/jcode-tui/src/tui/app/remote/server_events.rs#L1217-L1235)
- **ZCode** 的 `stream_recovery_tail_discarded` 让 TUI 清掉 live text，桌面 V4 则把旧文字／思考标为 `interrupted`，并取消仅处于输入流中的工具占位；已实际提交的工具由执行器收尾。这是客户端投影，不能据此断言桌面可见旧内容已持久化。[TUI](../../tmp/ZCode/apps/zcode-cli/packages/tui/src/app-events.ts#L326-L333) · [桌面 V4](../../tmp/ZCode/apps/zcode-cli/packages/bootstrap/src/zcode-protocol-v4/product-projection.ts#L2547-L2559)
- Claude Code 的非官方本地快照也有内部 fallback 墓碑；用户主动取消另可保留半截文字。两者不是一套公开撤回协议。[普通取消](../../tmp/claude-code-main/src/screens/REPL.tsx#L2118-L2129) · [fallback 墓碑](../../tmp/claude-code-main/src/query.ts#L709-L728) · [SDK 跳过内部事件](../../tmp/claude-code-main/src/QueryEngine.ts#L757-L760)

## Ash 建议：结束事件结算 Item，不把重试建模成 Item 状态

**保留 OpenCode 的「已有输出先结算，再用新身份」与 Pi 的「显示历史不等于模型上下文」，不要引入 Turn、尝试表或撤回日志。** 先保持原有五类 Item，事件依然各自定义。只为有实质内容、已保存但不完整的助手正文加 `message.body.incomplete?: true`；如果同时要保留半截 Thinking，才在该类型加同义标记。该标记不区分取消与传输失败：界面若首版只需显示「未完成」，不必给正文再加一套结果枚举。

| 情况 | 最小处理 |
| --- | --- |
| 尚未发布有实质内容的 Item，遇到可重试的采样错误 | 后端内部有限重试，不启动空 Item，不重复提交用户输入。耗尽则记录终态原因；没有内容不造空消息。 |
| 已展示半截正文，然后发生断流或主动取消 | 能提交时保存原 Item，标记 `incomplete: true`，以 `message.ended` 发送与历史相同的最终 Item。模型投影跳过不完整的正文，不回放它的 provider 续接凭据；保留此前独立完成的消息及合规的工具调用／结果。安全重试从有效上下文开始，新输出用新 ID，不重新执行旧工具。 |
| 工具或压缩已经有可保存的结果 | 沿用自身的 `phase` 与对应 `*.ended`。有用的工具错误可作为配对的正式工具结果；未知外部副作用不是可以自动重试的失败。 |
| 整次执行最终失败、取消或中断 | 原因保留在已有的私有分支收尾标记，最近结果由 `session.updated` 投影；不在每个 Item 填相同错误。重试后成功不需要把短暂上游错误都升格成正文。 |
| 崩溃或存储提交结果不明 | 不保证恢复未提交的文字；关闭无可信基线的 watch 并重读。不能发假 `ended`，也不能违背副作用安全约束来重建旧流。 |

正常收尾由 `message.ended`（直接入列的消息用 `message.added`）、`tool.ended` 等各自负责编排和落库对账，不再加独立 `confirmed` / `removed`。前提是运行时不要推送最终无法结算的空槽或假工具：尚未形成可保存调用时，不打开正式工具 Item；正常取消仍需为已发布的真实工具或非空正文结算。否则必须保留某种撤回／重置语义，不能让旧临时项悬挂。此处是评审建议，未写入正式协议或实现。
