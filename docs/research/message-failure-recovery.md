# 本地 Agent 子项目：消息失败、取消和回收

范围：`tmp/` 下的 Agent／客户端源码。只读本地源码和仓库测试断言，未联网、未运行子项目测试。引用对应本地检出，不推断新版行为。`ash-schema10`、`process-*`、`ui-review` 等是本仓库迁移／验证材料，不计作独立 Agent 实现。

本文将「失败回收」拆成三件事：**把输入退回编辑器**、**重试模型请求**、**重启后把未完成历史收尾**。能做其中一项，不代表能做另外两项。下文的「记入日志」也不等于每次写入都同步刷盘。

## DeepSeek Harness：失败流可审计，取消和队列分别记账

本地提交 `22ddee3792`。以下持久化行为以挂载 session persistence 为前提；不挂载时是内存会话，参见 [持久化生命周期](../../tmp/deepseek-harness/packages/core/agent-loop/README.md#L110-L116)。

- **执行失败 / 取消落在 `turn/end`。** 正常异常写 `{kind: 'error', error: {message, code, …}}`；由取消信号导致写 `{kind: 'aborted', reason: cause}`。结束事件本身不等待 flush。见 [Turn 的终态写入](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L395-L418)、[事件与 flush 契约](../../tmp/deepseek-harness/packages/core/session/src/types.ts#L281-L303)。
- **普通失败的半截输出不进模型历史。** 已启动的失败流另记 `assistant/attempt`（内嵌紧凑原始 stream），不是正式 `assistant/message`。若策略返回 `retry`，重试同一步而不重复追加用户消息。主动 abort 时，已有可保留内容则写 `assistant/message` 并带 `interrupted: true`；没有则写 attempt。测试覆盖「失败半截仍在 attempt，成功回复只含重试后的输出」，以及「重试等待中按取消，不把失败半截升格成正式消息」。见 [首次输入入历史](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L455-L472)、[stream 收尾/重试](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L481-L556)、[测试](../../tmp/deepseek-harness/packages/core/agent-loop/tests/cancel.spec.ts#L692-L775)、[attempt 定义](../../tmp/deepseek-harness/packages/core/session/src/types.ts#L349-L363)。
- **排队输入被撤掉，不伪造 Turn。** 队列持久化为 `agent/inbox/spliced`；清队列/移除带 `removedCount`、`outcome: 'canceled'`，认领不带这个 outcome。`cancel()` 默认清队列，可用 `keepInbox` 保留。`foldConsumedWork` 区分「未执行就被丢弃」和「已认领后失败」；`preStep` 先认领再准备，若此时失败，可能还没写 `user/message`，代码不会把这份输入自动退回队列；内容仍在原始入队事件。见 [队列投影](../../tmp/deepseek-harness/packages/core/agent-loop/src/inbox.ts#L30-L62)、[认领](../../tmp/deepseek-harness/packages/core/agent-loop/src/inbox.ts#L96-L112)、[落盘字段](../../tmp/deepseek-harness/packages/core/agent-loop/src/inbox.ts#L205-L223)、[取消选项和认领窗口](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L184-L190)、[preStep](../../tmp/deepseek-harness/packages/core/agent-loop/src/agent.ts#L276-L305)、[记账归并](../../tmp/deepseek-harness/packages/core/agent/src/consumed-work.ts#L69-L108)。
- **重启修日志，不自动重放孤儿工具。** 恢复拿写句柄后，向有效日志尾部追加合成工具结果、`step/end`（若缺）、`turn/end {kind:'interrupted'}`。未记录启动和已启动无结果分别标 `TOOL_NOT_STARTED`、`TOOL_OUTCOME_UNKNOWN`；后者明确提示有副作用的操作先查外部事实，不能盲目重试。见 [恢复写入](../../tmp/deepseek-harness/packages/core/agent-loop/src/index.ts#L784-L809)、[合成规则](../../tmp/deepseek-harness/packages/core/session/src/repair.ts#L20-L97)、[修复测试](../../tmp/deepseek-harness/packages/core/session/tests/repair.spec.ts#L125-L165)。

## Claude Code 本地快照：早期取消可退回编辑器

`tmp/claude-code-main` 的 [README](../../tmp/claude-code-main/README.md#L1-L17) 明确这不是官方仓库；这里只说明本地快照中的实现，不把它当成当前发行版的承诺。

- **有真正的「回收输入」案例，但不是自动重投。** 仅用户主动取消、该输入后没有实质助手文本、工具调用或另一条真实用户消息、输入框为空、未开启新请求、队列为空、也没在看其他 Agent 时，才撤回这次提交：REPL 把会话截到该用户消息之前，并将原文、模式和粘贴图片填回输入框。这个路径修改的是 REPL 状态和命令历史；不调用 transcript 的按 UUID 删除，也没写一个持久草稿，不能当作物理删除或重启后草稿仍在。见 [触发条件](../../tmp/claude-code-main/src/screens/REPL.tsx#L2996-L3022)、[实质回复的判定](../../tmp/claude-code-main/src/components/MessageSelector.tsx#L794-L825)、[会话截断](../../tmp/claude-code-main/src/screens/REPL.tsx#L3656-L3676)、[恢复输入](../../tmp/claude-code-main/src/screens/REPL.tsx#L3709-L3739)、[异步 transcript 记录](../../tmp/claude-code-main/src/hooks/useLogMessages.ts#L48-L99)。
- **普通错误和用户取消不是同一个消息。** 模型异常产出带 `isApiErrorMessage` 的合成 assistant 错误，并给未配对工具调用补结果；主动取消时，REPL 将可见流文字追加成 assistant 消息，查询生成器产出合成 user 中断标记（因提交新内容而发的 `interrupt` 跳过标记）。REPL 正常走 `useLogMessages`，存的是消息记录，不是以上 DSH 形状的 Turn 终态；SDK 路径另在发请求前记录用户消息（bare 模式不等，部分模式显式 flush）。见 [错误](../../tmp/claude-code-main/src/query.ts#L977-L996)、[中断](../../tmp/claude-code-main/src/query.ts#L1011-L1051)、[REPL 保留半截](../../tmp/claude-code-main/src/screens/REPL.tsx#L2118-L2129)、[REPL 调用日志 hook](../../tmp/claude-code-main/src/screens/REPL.tsx#L3829)、[SDK 接受时记录](../../tmp/claude-code-main/src/QueryEngine.ts#L430-L463)。
- **恢复时修消息序列。** 反序列化先清理未配对工具调用、孤儿 thinking 和纯空白回复，再识别未完成轮；对中途断掉的轮次补一条合成 `Continue from where you left off.`。这是从已保存 transcript 重建上下文，不是找回没写入的 delta，也不等同于恢复输入框的草稿。见 [恢复处理](../../tmp/claude-code-main/src/utils/conversationRecovery.ts#L186-L239)。

## Codex：失败写在 Turn，历史保留已完成的 item

本地提交 `970111f6c`。

- **失败：** 流式 delta 是通知，完成的 `ResponseItem` 才记入对话。采样错误可进入 `TurnComplete.error`，app-server 映射为 `Failed`；rollout 持久化 `TurnComplete`，不单存 transient `Error` 通知。所以失败前已完成的 item 可以留下，不等于每个收到的 token 都能恢复。[item 保存](../../tmp/codex/codex-rs/core/src/stream_events_utils.rs#L317-L352) · [终态](../../tmp/codex/codex-rs/core/src/tasks/mod.rs#L873-L889) · [rollout 过滤](../../tmp/codex/codex-rs/rollout/src/policy.rs#L78-L162)
- **取消：** `TurnAborted` 是独立事件。若原因是 `Interrupted` 且配置启用，还会追加模型可见的 interruption marker 并在通知前尝试 flush。已入历史的用户输入没有因 abort 被撤回；当前任务尚未接纳的 pending 输入则可能被清掉，两者不是同一个队列。[输入何时记入](../../tmp/codex/codex-rs/core/src/session/turn.rs#L951-L1000) · [pending 清理](../../tmp/codex/codex-rs/core/src/tasks/mod.rs#L700-L725) · [abort 结算](../../tmp/codex/codex-rs/core/src/tasks/mod.rs#L975-L1032) · [marker 测试](../../tmp/codex/codex-rs/core/tests/suite/abort_tasks.rs#L369)
- **恢复：** 普通 resume 重建历史，无活动任务时 app-server 把残留 `InProgress` 投影成 `Interrupted`，读历史不触发模型。另有显式 `recover_turn_if_idle`，能复用原 Turn ID、不额外提交 user；模型输入归一化会给孤立工具调用合成结果，而不是重跑工具填洞。[历史重建](../../tmp/codex/codex-rs/core/src/session/rollout_reconstruction.rs#L492-L520) · [读侧投影](../../tmp/codex/codex-rs/app-server/src/request_processors/thread_lifecycle.rs#L1074-L1088) · [显式 recover](../../tmp/codex/codex-rs/core/src/codex_thread.rs#L470-L503) · [工具配对](../../tmp/codex/codex-rs/core/src/context_manager/normalize.rs#L21-L85)

## OpenCode：输入单独确认，服务端能续跑中断会话

完整检出 `d5bb993278`（2.1.4）。另有 `tmp/opencode-v2.0.28`，只有部分前端源码，不能用 2.1.4 的服务端行为代替它。

- **输入：** `InboxEnqueued` 是接受，`InboxDelivered` 才消耗队列并生成历史消息；`InboxCancelled` 是撤队列，不是停止执行。执行取消后按参数选择只唤醒合适的 steer，普通排队输入仍可留待后续。[inbox](../../tmp/opencode/packages/core/src/session/inbox.ts#L125-L224) · [消息投影](../../tmp/opencode/packages/core/src/session/projector.ts#L669-L719) · [停止与唤醒](../../tmp/opencode/packages/core/src/session/execution.ts#L147-L170)
- **失败 / 取消：** 普通模型错误写 `Step.Failed`，外层是 `Execution.Failed`；用户中断写 `Execution.Interrupted(reason=user)`，已开始的 step 作 aborted 收尾，把未结工具标失败。部分已产出内容可以保留；转回模型时不直接传错误卡，非空正文可保留，失败/未完成的推理不带原生签名。无持久输出的可重试错误可以透明重试；已有输出的可恢复流中断用新助手消息接续，不把旧输出当没发生。[Step 收尾](../../tmp/opencode/packages/core/src/session/runner/step.ts#L136-L280) · [执行终态](../../tmp/opencode/packages/core/src/session/execution.ts#L108-L142) · [重试分岔](../../tmp/opencode/packages/core/src/session/runner/llm.ts#L288-L351) · [模型投影](../../tmp/opencode/packages/core/src/session/runner/to-llm-message.ts#L143-L219)
- **重启：** execution 开始同事务写 claim；成功、普通失败和主动取消释放，正常关服特意保留；硬崩溃也可能留下。托管 server 启动扫描，有持久尝试预算，补中断残留的状态后接续，预算耗尽转失败。它恢复的是执行意图，不是原进程；不保证外部副作用恰好一次。[claim 生命周期](../../tmp/opencode/packages/core/src/session/execution.ts#L73-L142) · [预算与重启](../../tmp/opencode/packages/core/src/session/execution/restart.ts#L37-L99) · [启动扫描](../../tmp/opencode/packages/core/src/session/execution/restart.ts#L192-L230) · [旧工具收尾](../../tmp/opencode/packages/core/src/session/runner/llm.ts#L355-L408) · [恢复测试](../../tmp/opencode/packages/core/test/session-execution.test.ts#L244-L330)
- **2.0.28 的发送失败回收（仅客户端证据）：** 测试模拟网络失败、重试仍未获接受确认，恢复原草稿、文件引用和图片。另一个测试模拟「响应丢了，但 durable inbox 已接受」，同 ID 重试但不把输入退回编辑器，避免生成一条新的逻辑提交。[未确认恢复](../../tmp/opencode-v2.0.28/packages/app/src/composer/submit.test.ts#L374-L428) · [已确认不退回](../../tmp/opencode-v2.0.28/packages/app/src/composer/submit.test.ts#L467-L490)

## Pi：JSONL 保留失败消息，模型投影另行过滤

本地提交 `d5b3de22d`。

- **失败 / 取消：** 执行达到 `message_end` 即可持久化 assistant（含已收到的部分内容、`stopReason=error|aborted` 和 `errorMessage`），失败助手的工具不会执行。硬杀发生在 `message_update` 与 `message_end` 之间则没有经过这个写入点。下一次构造模型请求时，常规 provider 转换会跳过整条 error/aborted assistant；瞬时错误进入实际重试路径还会追加 `context_edit(null)` 排除该失败助手及匹配结果，然后继续，不新造一条用户消息。[循环结算](../../tmp/pi/packages/agent/src/agent-loop.ts#L250-L275) · [会话写入](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L1120-L1167) · [模型投影](../../tmp/pi/packages/ai/src/api/transform-messages.ts#L185-L255) · [退避后继续](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L1979-L2009) · [context edit](../../tmp/pi/packages/coding-agent/src/core/agent-session.ts#L1240-L1272)
- **回收 / 恢复：** TUI 取消可把尚未消费的 steer/follow-up 退回编辑器，消费后的 user 已进入 JSONL，不是同一件事。重开读持久分支，跳过无法解析的行；没有从该日志重建旧 active Run 或内存队列的常规路径。[输入先于采样](../../tmp/pi/packages/agent/src/agent-loop.ts#L219-L251) · [退等待队列](../../tmp/pi/packages/coding-agent/src/modes/interactive/interactive-mode.ts#L4701-L4755) · [首用户消息即写入](../../tmp/pi/packages/coding-agent/src/core/session-manager.ts#L1160-L1210) · [读取有效记录](../../tmp/pi/packages/coding-agent/src/core/session-manager.ts#L616-L663) · [首条消息测试](../../tmp/pi/packages/coding-agent/test/session-manager/file-operations.test.ts#L455-L474) · [损坏行测试](../../tmp/pi/packages/coding-agent/test/session-manager/file-operations.test.ts#L83-L104)

## jcode：失败后可以回填，但不撤销已保存的消息

本地提交 `3ec247e`。

- **失败回收：** 用户文本／图片先作为 user message 保存。TUI 遇到 Turn error 时，只有编辑器为空才从 `last_submitted_input` 回填原文本；不覆盖现有草稿，也不从历史删除原消息。源码测试覆盖两种分支。服务端 live-turn 还可记 replay-display error，供历史显示，不作为模型对话。[保存输入](../../tmp/jcode/crates/jcode-app-core/src/agent/turn_execution.rs#L276-L306) · [回填](../../tmp/jcode/crates/jcode-tui/src/tui/app/model_context.rs#L1232-L1264) · [测试](../../tmp/jcode/crates/jcode-tui/src/tui/app/tests/commands_accounts_02/part_02.rs#L275-L300) · [服务端提示](../../tmp/jcode/crates/jcode-app-core/src/server/live_turn.rs#L188-L233) · [消息角色](../../tmp/jcode/crates/jcode-app-core/src/agent/messages.rs#L3-L10)
- **取消 / 重试：** 本地取消有内容时可保存半截 assistant，附中断提示；服务端 retry rollback 清本次尝试的临时文本、推理、工具，最终流错误可能直接返回、跳过该轮 assistant 保存。[本地取消](../../tmp/jcode/crates/jcode-tui/src/tui/app/turn.rs#L386-L431) · [服务端流回滚与错误](../../tmp/jcode/crates/jcode-app-core/src/agent/turn_streaming_mpsc.rs#L853-L904) · [常规保存点](../../tmp/jcode/crates/jcode-app-core/src/agent/turn_streaming_mpsc.rs#L1225-L1267)
- **恢复：** 服务端还活着时，远端断连可以重新附着原 Turn，测试中模型只调用一次。受控 reload 可以保存输入和续做提示；硬崩溃的分组恢复则新建会话、只复制文本，不复活旧流或工具。[断连测试](../../tmp/jcode/tests/e2e/disconnect.rs#L330-L369) · [受控 reload](../../tmp/jcode/crates/jcode-tui/src/tui/app/tui_lifecycle_runtime.rs#L400-L441) · [硬崩溃恢复](../../tmp/jcode/crates/jcode-base/src/session/crash.rs#L345-L405)

## Kimi Code：事件日志记录失败，用户取消的半截回复可进下一次上下文

本地提交 `eb1205c40`。

- **持久化：** machine 记录输入从队列进入历史，然后才记录 `turnStarted`；结算有 `turnEnded`，失败保留错误文本。Loop 中途出错会把 partial 写入 wire 并发 `step.end(error)`；取消补配对工具结果，并发 `step.end(interrupted)`。用户主动取消后，测试确认部分正文和一条中断提醒进入下一次模型请求；程序主动 abort 不加这条提醒，不应把普通失败的 wire 记录一概当成会重放的上下文。[machine](../../tmp/kimi-code/packages/agent-core-v2/src/human/agent/machine.ts#L729-L802) · [partial 结算](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L2071-L2108) · [上下文归并](../../tmp/kimi-code/packages/agent-core-v2/src/agent/contextMemory/loopEventFold.ts#L157-L209) · [普通错误测试](../../tmp/kimi-code/packages/agent-core-v2/test/agent/loop/loop.test.ts#L390-L418) · [取消后的模型请求](../../tmp/kimi-code/packages/agent-core-v2/test/agent/loop/loop.test.ts#L1953-L1972)
- **回收 / 恢复：** 可召回仍在 TUI 队列的输入；已写进历史的消息可由用户选择 `/undo`，成功后回填原文，不是所有执行失败自动退回或自动重投。重开按 journal 恢复历史与队列，不复活原模型流；空队列时的工具链 continuation 有显式 `input.continue` 条件。[发送与队列交互](../../tmp/kimi-code/apps/kimi-code/src/tui/kimi-tui.ts#L2163-L2248) · [Undo 回填](../../tmp/kimi-code/apps/kimi-code/src/tui/commands/undo.ts#L185-L214) · [恢复顺序](../../tmp/kimi-code/packages/agent-core-v2/src/session/agentLifecycle/agentLifecycleService.ts#L345-L369) · [继续条件](../../tmp/kimi-code/packages/agent-core-v2/src/human/agent/machine.ts#L598-L646)

## ZCode：执行结果与提交 ACK 恢复是两套状态

本地提交 `3c5b2276`。

- **失败 / 取消：** 接受的用户正文单独保存，甚至有「模型创建失败但先保全已接受输入」的分支。失败追加带 `inputId` 的 `TurnError`；取消追加 `TurnComplete(resultType: cancelled)`。活进程中的执行错误可以暂停后续队列，取消也可把未注入的 guide 降回队列，不能把后续输入都当作随此轮失败。[输入保存](../../tmp/ZCode/apps/zcode-cli/packages/core/src/runtime/methods/turn.ts#L348-L384) · [收尾与队列](../../tmp/ZCode/apps/zcode-cli/packages/core/src/runtime/methods/turn.ts#L985-L1070) · [失败结算](../../tmp/ZCode/apps/zcode-cli/packages/core/src/runtime/helpers/turn-errors.ts#L143-L221)
- **重启 / 断连：** 冷 resume 从已保存内容重建历史，为未完成工具补中断结果，显式丢弃遗留 pending steer，不自动重投。V4 另外用 `sourceCommandId`、队列／历史和重连查询对账发送命令；特定 discarded 情形会出现用户可操作的恢复入口，不是所有模型失败都自动重发。[冷恢复](../../tmp/ZCode/apps/zcode-cli/packages/core/src/runtime/methods/resume.ts#L135-L177) · [丢弃 pending steer](../../tmp/ZCode/apps/zcode-cli/packages/core/src/runtime/methods/resume.ts#L229-L262) · [工具恢复](../../tmp/ZCode/apps/zcode-cli/packages/core/src/agent/session-history-hydrator.ts#L216-L239) · [V4 对账](../../tmp/ZCode/packages/ui/src/v4/pendingCommandRegistry.ts#L244-L282) · [恢复入口](../../tmp/ZCode/packages/ui/src/v4/PendingCommandRecoveryBanner.tsx#L12-L44) · [历史投影测试](../../tmp/ZCode/apps/zcode-cli/packages/bootstrap/tests/transcript-hydration.test.ts#L663-L751)

## Ash：可以借回收交互，不必复制别人的存储模型

**现状。** 正在执行时，普通错误是 `TurnResult::Failed(error)`，主动取消是 `Cancelled`；Store 把结果写进 `TurnState::Finished`。启动恢复将残留 `Running` 收为 `Interrupted`，不重新执行原 Turn。`Withdrawn` 只用于撤回仍排队的首条用户输入，不删除正文。正常终态后 Runtime 清理未确认的实时内容，已确认历史不因失败或取消一起删掉。[引擎结果映射](../../crates/ash-agent/src/engine.rs#L341-L361) · [最终事务](../../crates/ash-app/src/storage/transactions.rs#L877-L928) · [重启收尾](../../crates/ash-app/src/storage/turn_history.rs#L246-L287) · [撤队列](../../crates/ash-app/src/storage/transactions.rs#L556-L584) · [实时清理](../../crates/ash-app/src/runtime.rs#L1209-L1243)

**建议，不是现有行为：**

1. **提交未确认：** 保住原草稿；响应丢失时按原提交 ID 查认领结果或用同 ID 重试请求。确认已接受就不要自动恢复并新建第二条提交。直接参考 OpenCode 的两个客户端测试。
2. **已接受后失败／取消：** 保留原输入和结构化 Turn 终态；需要再编辑时显式「恢复到输入框」，不偷偷删除历史、覆盖用户正在编辑的草稿或自动发起下一轮。若将来做 Esc 自动退回，应限定在没有实质输出、没有已启动工具、没有新草稿或更新请求的早期窗口。
3. **重启：** 优先收尾 `Interrupted`。不要为了填齐历史盲重跑没有结果的工具；未启动和结果未知是两种事实。若将来引入 OpenCode 式自动续跑，需要单列执行 claim、重试预算和外部副作用策略，不应借「恢复草稿」入口隐式实现。

## 协议补查：已经显示的实时尾巴，客户端怎么收尾？

这里的「撤回」专指助手**输出预览**退场，不是撤回用户输入，也不是删除历史。区分三种做法：明确指出撤哪份预览、用最终对象覆盖增量、只通知终态后由客户端自行收尾。以下仍是静态查证。

| 项目 | 协议或事件与实际客户端行为 |
| --- | --- |
| **Ash（对照）** | 结算 Turn 后，按 `items_removed {session_id, turn_id, item_ids}` 精确撤掉尚未确认的预览；Web 移除概览和详情。`turn_changed` 是单独的状态通知。[协议](../../PROTOCOL.md#L223-L229) · [发出撤回](../../crates/ash-app/src/runtime.rs#L1209-L1256) · [前端处理](../../web/src/controller.ts#L285-L303) |
| **Codex** | App Server 用 `item/agentMessage/delta`、`item/completed`、`turn/completed`，核对的正常中断／失败路径没有按 ID 的撤回通知。中断发送 `turn/completed(Interrupted)`；内置 TUI 自己收尾，会把累计的答案文本收进本地滚屏，同时清除纯预览状态。这不是补发 `item/completed`，而且本地滚屏不等于持久历史。[通知定义](../../tmp/codex/codex-rs/app-server-protocol/src/protocol/common.rs#L2005-L2023) · [取消通知](../../tmp/codex/codex-rs/app-server/src/bespoke_event_handling.rs#L1592-L1620) · [TUI 终态](../../tmp/codex/codex-rs/tui/src/chatwidget/protocol.rs#L489-L504) · [收尾和错误](../../tmp/codex/codex-rs/tui/src/chatwidget/turn_runtime.rs#L332-L353) · [滚屏收尾](../../tmp/codex/codex-rs/tui/src/chatwidget/streaming.rs#L86-L125) |
| **DeepSeek Harness** | **明确按尝试结算。** `assistant-stream end` 带 `attemptId` 和 `committed(seq,eventType)` 或 `abandoned`。客户端的 `settle-assistant` 按 attempt 移除临时行；`abandoned` 不带替代条目，失败或中断则可换成持久 `assistant/attempt` / `assistant/message(interrupted)`。普通成功消息的临时行可保留到 `step/end`。撤的是实时表示，不是把持久失败记录抹掉。[协议](../../tmp/deepseek-harness/packages/api/session-controller/src/types.ts#L512-L533) · [客户端结算](../../tmp/deepseek-harness/packages/api/session-controller/src/client/sessions/assistant-stream.ts#L170-L217) · [实际移除与替换](../../tmp/deepseek-harness/packages/client/ui-conversation/src/client/conversation/assembler.ts#L286-L318) |
| **OpenCode 2.1.4** | **在同一个消息块上收尾。** 已开启输出的流在退出时 `flush()`，发 `session.text.ended`（当前完整值）；前端把该值覆盖到原文字块。`session.step.failed` 只更新已有助手消息的错误／完成态，不删除其正文；活跃执行另有中断通知。无输出时可以原地重试，已有输出的可恢复错误则结算旧消息再接续。`tmp/opencode-v2.0.28` 只有前端子集，不把 2.1.4 的 runner 结算推给 2.0.28。[流收尾](../../tmp/opencode/packages/core/src/session/runner/step.ts#L135-L149) · [文字最终值](../../tmp/opencode/packages/core/src/session/runner/publish-llm-event.ts#L218-L241) · [前端覆盖与错误](../../tmp/opencode/packages/client/src/solid/data.ts#L978-L1012) · [重试分支](../../tmp/opencode/packages/core/src/session/runner/step.ts#L189-L205) · [已有输出后接续](../../tmp/opencode/packages/core/src/session/runner/step.ts#L261-L271) |
| **Pi** | **用最终消息结算而非逐 ID 撤回。** `message_update` 更新正在流式显示的组件；`message_end` 携 `error` / `aborted` 的助手消息时，TUI 原位显示最终内容，未完成工具卡变为错误。`agent_end` 只清理仍悬挂的流式组件；并不撤回已被 `message_end` 结算的回复。RPC 模式转发会话事件。[TUI 更新与结算](../../tmp/pi/packages/coding-agent/src/modes/interactive/interactive-mode.ts#L3481-L3557) · [agent_end 清理](../../tmp/pi/packages/coding-agent/src/modes/interactive/interactive-mode.ts#L3610-L3623) · [RPC 事件转发](../../tmp/pi/packages/coding-agent/src/modes/rpc/rpc-mode.ts#L350-L361) |
| **Claude Code 本地快照** | **早期取消与 fallback 是两条路。** Esc 把可见的 `streamingText` 先加入消息，再重置预览；若没有实质回应也符合条件，REPL 才回退并恢复输入。内部流式 fallback 会产生 `tombstone`，REPL 据此精确移除上一尝试的孤儿消息并从 transcript 删除；公开 SDK 路径跳过该内部控制信号，不能把它当通用 RPC 撤回通知。普通模型失败走错误消息及本地加载状态收尾。[主动取消](../../tmp/claude-code-main/src/screens/REPL.tsx#L2118-L2129) · [预览清理](../../tmp/claude-code-main/src/screens/REPL.tsx#L1567-L1577) · [转为错误](../../tmp/claude-code-main/src/query.ts#L980-L996) · [fallback 墓碑](../../tmp/claude-code-main/src/query.ts#L709-L728) · [REPL 删除](../../tmp/claude-code-main/src/screens/REPL.tsx#L2646-L2648) · [SDK 跳过](../../tmp/claude-code-main/src/QueryEngine.ts#L757-L760) |
| **jcode** | **重试明确撤回。** 流中断后从头采样时发 `RetryRollback {attempt,max}`；remote TUI 撤回这次尝试的 live buffer、工具占位、甚至已经放入显示历史的本次尝试片段。普通错误走独立的 `Error` 处理，不能当成收到同一个回滚事件；本地用户取消有另一条路径，会保留部分正文并加中断提示。[服务端](../../tmp/jcode/crates/jcode-app-core/src/agent/turn_streaming_mpsc.rs#L853-L900) · [远端 TUI 回滚](../../tmp/jcode/crates/jcode-tui/src/tui/app/remote/server_events.rs#L1217-L1235) · [本地取消](../../tmp/jcode/crates/jcode-tui/src/tui/app/turn.rs#L386-L431) |
| **Kimi Code** | **结算而不是撤行。** `turn.ended` 到达后 TUI 先 flush 再结束 Turn；中途错误／取消已经产生的正文可随 partial 写入事件。`turn.step.retrying` 仅转入等待、显示退避；v2 下次 `turn.step.started` 会 flush 并结算旧文字缓冲，不是清空旧尝试的撤回命令。[终态处理](../../tmp/kimi-code/apps/kimi-code/src/tui/controllers/session-event-handler.ts#L382-L405) · [下次开始](../../tmp/kimi-code/apps/kimi-code/src/tui/controllers/session-event-handler.ts#L428-L441) · [重试](../../tmp/kimi-code/apps/kimi-code/src/tui/controllers/session-event-handler.ts#L475-L497) · [模型流 partial 结算](../../tmp/kimi-code/packages/agent-core-v2/src/agent/loop/loopService.ts#L2071-L2108) |
| **ZCode** | **有专用恢复事件，两个客户端处理不同。** 恢复断流时发 `stream_recovery_tail_discarded`，带旧 attempt／assistant 和恢复锚点。TUI 直接清 live text；桌面 V4 不删行，旧文本／思考标 `interrupted`，仅尚在输入流里的工具占位标 `cancelled`，新尝试用新身份。最终取消／失败也各走 `TurnComplete` / `TurnError` 的终态结算，不等同于发送这条恢复事件。[发送](../../tmp/ZCode/apps/zcode-cli/packages/core/src/runtime/methods/streaming-recovery.ts#L151-L194) · [TUI](../../tmp/ZCode/apps/zcode-cli/packages/tui/src/app-events.ts#L326-L333) · [V4 重试](../../tmp/ZCode/apps/zcode-cli/packages/bootstrap/src/zcode-protocol-v4/product-projection.ts#L2547-L2559) · [V4 终态](../../tmp/ZCode/apps/zcode-cli/packages/bootstrap/src/zcode-protocol-v4/product-projection.ts#L2277-L2459) |

最贴近 Ash 的是 DeepSeek Harness：两者都明确告诉客户端退掉哪份临时表示。区别是 Ash 按 Item ID 做纯撤回；DeepSeek 按 attempt 做结算，并可同时带持久替代记录。jcode 和 ZCode 的显式信号主要解决重新采样时旧尾巴如何退场，不能据此推断所有 Cancel／Error 都删尾巴。
