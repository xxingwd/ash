# 引擎执行与确认验收映射

本文记录当前实现及确定性测试证据，不定义新调度器、插件协议或第二份任务清单。实现位于 `crates/ash-agent/src/engine.rs`；下列测试名均为可直接筛选的 Rust 测试。

## 执行循环与所有权

`run_with_failure` 为一次执行建立 `Runner`；Runner 持有执行内 `State`、取消令牌、累计用量、已确认尾部和响应边界。`State` 持有模型上下文、能力快照和压缩计划，不复制宿主的会话调度或持久化所有权。

`run_loop` 的主路径为：接收并确认输入／准备来源 → 准备最终请求与预算准入 → 必要时压缩 → 调用模型 → 收集响应 → 工具批或最终响应 → 验证候选并请求确认 → 继续或结束。取消、失败、截断、正常 Stop 和 Yield 保持不同结果。

`State::transition` 构造并校验候选；`Runner::confirm` 先等待 committer 成功，之后才安装候选 State 和更新确认游标。发布预览不等于确认。

已有证据：

- `rejected_commit_preserves_context_and_capabilities`、`invalid_candidates_never_reach_the_committer`：拒绝／非法候选不安装状态。
- `rejected_commit_prevents_the_next_model_call`、`rejected_context_commit_prevents_any_model_request_or_candidate_effect`：拒绝确认不会继续模型或候选效果。
- `final_response_closes_the_inbox_without_requesting_unread_reports`：最终响应关闭 inbox，不为晚到报告再开一轮。

## 最终请求、估计与实际尝试

`prepare_request` 从适配器取得 `PreparedModelRequest`，估计、预算校准和准入针对该准备结果；`call_limited` 调用同一对象的 `stream`，transport retry 不重新 prepare。自动压缩后的候选请求也在确认前 prepare 并验证，确认后发送原准备对象。

实际尝试额度在取得模型许可、通过编码 payload 校验后、调用适配器 `prepared.stream()` **之前**扣减。同步返回 `Err` 也耗一次；该事实不表示网络已发送、已接收或已计费。普通请求最多 `MAX_RETRIES + 1` 次适配器调用；summary 的 transport retry 和更小输入恢复共享 `MAX_SUMMARY_ATTEMPTS`。

准备错误直接结束；token／payload 准入失败不开始 stream，也不排队等待模型容量。模型许可在
每次调用完成后、重试退避之前释放；等待取消不耗实际尝试。每次容量获取现在有独立
`MODEL_CAPACITY_TIMEOUT` **120秒**上限；不包含准备、模型流或重试退避，不是整个执行的总期限。
等待超时通过 `AshError::Config` 保留可downcast的 `engine::ModelCapacityTimeout`，不扣调用额度、
不自动重试该次准入，也不推定Provider用量。许可池关闭仍是StorageUnavailable，取消仍是Cancelled。
准备/预算的有限恢复规则保持原样，未把同步prepare改为网络超时或异步可取消接口。

`run_with_failure` 的 `ExecutionReport.stats` 及内存宿主 `RunResult.stats` 返回本次执行的
`ModelCallStats`：preparations、preparation_failures、request_rejections、capacity_requests、
capacity_wait_ms、capacity_timeouts、attempts。Runner单独持有这些进程内统计，不写入Usage、
预算checkpoint、Message/Part或数据库。capacity_requests包含立即成功的准入；等待毫秒按
Tokio时钟逐次截去亚毫秒后累加，取消/关闭/超时都结算，排除退避与适配器流。request_rejections
统计候选/输入/payload/gain检查失败，一个候选可能经过多次检查；不是独立用户请求数。
Observer没有新增实时统计字段，持久App仍只消费原Outcome，不声称已有持久指标/计费账本。
零attempt额度明确拒绝；实际stream前再查取消，取消就绪时优先于同刻的许可或到期。

已有证据：

- `prepared_budget_controls_admission_and_retries_reuse_preparation`：一次准备、多次 transport attempt，预算不通过时零 stream。
- `retry_keeps_usage_without_committing_the_failed_attempts_content`：累计真实报告的用量，失败尝试正文不进入确认内容。
- `summary_transport_retries_and_smaller_inputs_share_three_actual_attempts`：summary 三次实际尝试的共享上限。
- `compaction_starts_the_request_validated_before_confirmation`、`rejected_summary_commit_never_starts_the_validated_request`：确认前后的 prepared 对象及发送边界。

本次补足 `engine/tests/attempts.rs`：

- `immediate_adapter_failure_consumes_the_last_attempt_without_claiming_usage`：立即 adapter 错误扣完最后额度、原错误分类保留、许可释放，未报告的用量不推定。
- `retry_backoff_releases_the_model_permit_and_cancellation_starts_no_extra_attempt`：首次 future 悬挂即检查退避前许可已释放；取消不再开始下一尝试。
- `cancellation_while_waiting_for_model_capacity_does_not_consume_an_attempt`：占满许可并直接 poll，取消后尝试预算不变、零 adapter 调用。
- `preparation_token_and_encoded_payload_failures_never_start_the_adapter`：准备失败、输入预算超限、编码 payload 超限分别保留其错误，均零 adapter 调用且无许可泄漏。

以上新增测试不用固定 sleep；等待／退避测试直接 poll future 验证状态。后续RESULT-06补验
使用Tokio暂停时间验证timeout=120000ms、cancel=2000ms、临界前119999ms放行、cancel与
permit/deadline同刻就绪、关闭许可池、无额度/payload前置拒绝、两次独立deadline与退避排除。
`ash-agent/tests/model_capacity.rs` 从公开SDK消费真实timeout/取消报告，确认慢Observer不阻塞、
取消等待不泄漏或窃取下一run的共享许可。summary原回归另断言3准备/3容量请求/3实际尝试，
不把transport retry与缩小输入恢复混算成额外summary额度。

## 工具批次、MCP 目标与结果边界

`execute_tool_batches` 保持按原 Parts 顺序分成每批 8 项；批内并发，整批结束后才进入下一批。结果仍写回原 Part 槽位。执行前检查本响应重复 tool id，避免重复效果。

`execute_tool` 先通过 `Capabilities::execution_tool` 解析真实目标和参数，再取得该目标的 timeout／permit 策略；不是使用 `mcp_call` 包装器的策略。`ToolContext::run` 将等待工具许可及实际执行都放入同一取消／deadline 范围。结果在确认前截断并校验能力效果；文本头尾共享预算，UTF-8 边界和附件保留。

已有证据：

- `mcp_calls_apply_the_target_timeout_policy`、`mcp_calls_apply_the_target_permit_policy`：真实 MCP 目标的 deadline 有无及关闭许可池时的策略差异。
- `tool_batches_preserve_part_order_and_wait_at_original_chunk_boundaries`：原批次边界、并发及回写顺序。
- `tool_batches_finish_cancelled_calls_including_later_chunks`、`duplicate_tool_ids_fail_before_executing_effects`：取消后续批次及重复 id 的效果边界。
- `shares_head_and_tail_budget_across_text_blocks_in_original_order`、`aligns_shared_head_and_tail_boundaries_to_utf8`、`limits_text_after_images_without_losing_the_image`：共享截断预算、UTF-8 和图片保留。
- `tool_images_use_content_bytes_and_reject_oversized_results_before_confirmation`：附件按实际内容字节准入。

`tool_calls_yielded` 现在直接借用 `PartBody::Tool` 中已完成的成功结果读取 `control`，不再通过 `Part::tool_call` 为判断 Yield 克隆整份 ToolCall／ToolOutput；执行语义不变。公开测试 `yielding_tool_confirms_its_fact_without_another_model_request` 验证成功 Yield 先确认事实再结束，不多调用模型。

## 压缩候选与确认

压缩策略和纯转换仍在 `compaction.rs`，没有为了拆分而迁移代码。Runner 只协调这些阶段：

1. `run_loop`／`conversation_response` 判定本地压力或实际 ContextLimit 触发；`current_compaction` 固定可覆盖范围。
2. `compact_text` 在有限额度内生成 summary，避免相同输入的无效重试，必要时尝试更小输入。
3. 应用原计划覆盖游标后，`preparation_for`以ModelRequest重新观察候选动态来源，合并pending
   并刷新tools/新baseline；Core/Profile仍拒变，不按摘要重建事实。
4. `compacted_state`验证刷新后候选的结构、完整请求预算/payload和压缩收益；`compact_prepared`
   将成功Summary/ContextBaseline同确认。来源失败也确认SummaryFailed，不能假装来源已撤销。
5. `confirm`成功后才安装新上下文和游标；保留未覆盖尾部，失效旧continuation，并返回此前用
   新capabilities验证的prepared请求。手动压缩不生成普通回复，失败不安装context/tools/plan。

已有证据：

- `compaction_atomically_promotes_latest_context_or_preserves_original`、`rejected_summary_commit_preserves_projection_and_compaction_plan`：summary／baseline 同确认及拒绝后的原状态。
- `partial_execution_uses_the_real_confirmed_boundary_and_preserves_recent_and_appended_text`、`automatic_compaction_can_cover_a_confirmed_prefix_of_the_current_execution`：覆盖游标与保留尾部。
- `no_gain_confirms_summary_failure_without_installing_the_candidate`、`compaction_does_not_publish_a_finished_summary_when_the_reduced_request_still_overflows`：收益及候选准入失败不伪装成功。
- `actual_context_rejection_allows_one_compaction_recovery_but_not_another`：实际 context rejection 最多一次压缩恢复。
- `rejected_manual_compaction_does_not_install_prepared_tools_or_context`、`manual_compaction_failure_preserves_extension_continuations_without_current_exchange`：手动压缩确认和失败续接边界。
- `manual_compaction_refreshes_dynamic_sections_but_keeps_fixed_definition_until_confirmation`：动态
  Section更新、固定Core/Profile不变，Summary+Baseline确认前不能安装候选。
- `compaction_cannot_adopt_a_changed_fixed_core_or_profile_definition`、
  `failed_post_summary_observation_keeps_the_confirmed_context_tools_and_plan`：固定来源变化/晚到
  来源错误保留原上下文、能力和计划：固定Core/Profile改变在初次准备即拒绝、零摘要调用；
  摘要后来源错误则只确认SummaryFailed。超大新工具仍在完整候选预算被拒。
- `crates/ash-app/tests/goal_compaction.rs`：真实公开App对摘要前/期间Goal编辑、Clear/完成，
  自动压缩时人工优先及有限grant/重开做组合验证；摘要故意保留旧Goal prose，不得替代Store。
- `consecutive_confirmed_compactions_merge_facts_and_user_constraints_into_later_requests`：连续确认后的交接内容进入后续请求；该确定性用例不声称真实模型摘要质量。

## 持久App观察的关闭与资源所有权

App Observer是有界FIFO（128项/64MiB），与内存SDK latest-value watch不同。显式终止原因
优先于尚未交付的队列：无论关闭已在recv前发生，还是唤醒正在等待的recv，都先close+排空
并释放queued payload/字节许可，再返回一次Closed，之后None。调用方已取得的事件仍归它
持有，直到drop才释放自己的许可；终止不强行收走消费者所有权。正常release_observer或
sender丢弃而没有终止原因时仍可读完已排队事实，不能将其全部当作错误丢弃。

证据：`observation::tests`的pendingclose/preclose/cancelrecv/dropwatcher四项回归验证队列
Arc/permit即时释放、已交付所有权和取消安全。`tests/observation_lifecycle.rs`两项公开App
验证unread超载不取消真实held模型/不阻confirmed输出，重新订阅拿到相同最终事实；以及
根/子已有活动、队列与Active Goal期间drop/release/unsubscribe/reconnect不改变工作资格，
Stop后队列仍暂停、Goal未armed。模型调用数和输入ID有精确断言，不以‘没有日志’推断未执行。

App/wire本身不冒领浏览器销毁/DOM/阅读锚点保证；后续真实浏览器补验见下节，组合证据在
Linux桌面Chromium范围闭合COMPAT-08。观察不是恢复日志或控制入口，临时撤销与已确认
Parts仍走原不同操作，运行事实由Store保存。

真实wire补验位于`crates/ash-web/src/rpc_lifecycle_tests.rs`：本机随机端口执行真实WebSocket
握手/JSON-RPC批次（subscribe+compact），摘要模型gate到达证明App已接纳，RPC应答尚未完成。
分别abrupt TCP drop和取消WebState范围，要求gate仍关闭时生产serve就已返回；Done严格在
serve等待所有请求/观察/写任务并release_observer后发送，不abort连接伪造完成。App引用数
回到连接前基线，原execution仍Running；释放gate后恰好一个Compaction/Finished Summary，
不会因丢失回复取消或重跑。模型接纳不等于证明writer此刻正阻塞在某一内部barrier。

新连接初始化/订阅拿到同ID DTO；另一路关闭Web范围后重建WebState，在Stop+Inject待处理
输入和Active-but-unarmed Goal下重连/只读，SessionView/队列ID/Goal/模型调用数保持，drain
也不恢复工作。WebState取消不是App shutdown，正常Close与abruptdrop分别覆盖。测试只启
临时127.0.0.1:0 listener，不接用户服务，不代表浏览器组件清理验收；writer各发送/终止通知/
close期限仍独立，并非承诺全连接收尾固定10秒。

## 浏览器观察归属与销毁（COMPAT-08）

`npm --prefix web run test:observation-lifecycle`连接独立真实SQLite/App/RPC浏览器fixture，
Playwright仅延迟真实服务回包，不捏造业务事件。两个独立browser contexts覆盖：

- B的真实subscribe response/snapshot被gate保留，切回A并确认B面板实际detached后才放行；
  A的正文/输入节点、选区端点/offset、草稿、scrollTop及段落坐标保持，迟到subscription确实
  发送unsubscribe并收到服务端ack。重连只恢复仍挂载的A。新快照后等待composer恢复可写
  （viewReady依赖订阅初始快照安装），再经两RAF检查，不以代理收到包冒充浏览器已处理。
- 两独立context观察同一真实held执行和两个排队输入。A离线、B通过自己的浏览器RPC撤回
  其一并Stop，保留另一个queued；A恢复删除旧行且保留正文/选区/草稿/阅读位置。恢复/销毁
  不产生send/resume/arm，服务端消息/执行/队列/Session/Goal全事实保持，Active Goal仍无
  grant，剩余输入ID未消费。读取比较只排除每次新生成的history.range_id/queue_range_id，
  不忽略持久业务字段。关闭另一个context后再查服务端，不能只用‘没看到请求’证明没执行。

既有`reconnect.test.js`和`session.test.js`在同一独立真实后端本轮实际重跑：断线撤回、DOM/
选区/草稿保留、页面关闭后精确核验丢失回复、Copy/归档/删除及共享面板只恢复仍挂载scope。
`message-actions.test.js`用协议fixture补验临时尾部Remove与确认后节点稳定，不能冒称其
事件来自真实模型。旧data-step定位/未展开process/缺真实reply_to的fixture已修正，原断言
保留；320/375/1440宽亮暗与模拟触摸路径通过，不等于物理触屏验收。

本轮无生产TS/组件/CSS改动：样式所有权无新增穿透规则；现有桌面最终截图已检查，交互证据
以节点/选区/焦点与阅读数据和wire/server事实为主，不以截图替代。该证据组合闭合COMPAT-08，
CHECK-04完整流式receipt竞争及物理触屏、其他OS/浏览器仍是独立限制；不宣称全浏览器套件
全绿，也不吸收根仓库并行的过程布局变化。运行方法见[Web说明](../web/README.md)。

## CLI子进程输出、退出与释放

`crates/ash-cli/tests/ctrl_c.rs`通过真实`ash`二进制和独立异步本机HTTP/SSE peer验证入口，
不是仅调用Printer单测。每例临时HOME/XDG目录、cwd和显式--data-dir，随机127.0.0.1端口，
不读取用户配置或请求真实Provider；stdout/stderr并发读取，子进程/peer有界等待，失败drop
清理自身资源，不留原测试固定sleep30秒的未join服务线程。

- 成功的两次Textdelta只打印一次已确认回答和最终换行；usage在stderr。独立覆盖--log默认
  debug（移除RUST_LOG）与显式RUST_LOG=debug（不传--log），真实debug日志仅stderr，不混进
  stdout。模型/工具正文不是通过日志确认的，日志不是恢复权威。
- 认证失败退出非零，stdout不打印回复，SQLite终态Failed、无running/queued或assistant文本。
- Linux Ctrl-C在真实HTTP已发送临时SSEdelta、执行仍Running时发SIGINT，要求非零/cancelled，
  未确认文本既不在stdout也不在持久Part，server读取到模型TCP关闭；不是用发送signal本身
  证明清理完成。退出后重新打开同App目录/关闭，验证数据锁释放而非只读SQL可读。
- 省略prompt时stdin只取第一行，第二行不进入真实模型请求；成功后drain已收尾，输出与
  Store已确认Text一致。每次结束都检查没有running/queued，并可重新取得宿主数据目录。

生产更改仅tracing writer明确stderr，Printer仍以Confirm PartId到Store读文本并去重，drain
后export补齐；Ctrl-C原先先stop、外层总是awaitshutdown，不因观察关闭而取消业务。不新增
特定工具语义、schema/RPC或截断/其它终态退出码契约。CLI/SIGINT证据限本Linux，Web部分
沿前述真实Chromium归属/选区/草稿/锚点回归；不据此声称Windows信号或全浏览器套件通过。

## 活动执行的发布标记（CLEAN-06）

`ActiveExecution.update_pending`与本次执行的临时Parts/live_usage一起生灭；Runtime只保存共享
首次待发更新的50ms deadline，不另维护dirty MessageId集合。实际对照的收益是消除两个容器
之间的身份同步、完成时显式remove以及flush按MessageId反查active，不是为了减少字段数量。
flush先收集并取走标记的SessionId，再逐个构造/发布update；临时Vec不作为持久索引，不同时
缓存所有执行的完整overview。活动上限仍32非等待/64总数，不据此宣称性能基准收益。

标记不能由ActiveParts.pending/bytes或尾部是否为空推导：合法usage-only Change、无观察者
的变更也可能需要state/overview发布。Stage/Change/Tool仅在原成功位置标记，不改变旧消息
Change/Tool忽略、Stage冲突、失败apply或Commit错误语义。首次deadline不被后来事件续期；
64KiB及时flush、Commit前/完成排空事件后且移除active前/订阅及读取页基线前flush均保持。
不同执行的HashMap遍历不承诺全局顺序，收口不改变消息内部Confirm/Remove/终态顺序。

`runtime::publication_tests`复用原Runtime/Store测试fixture，表征空尾部usage仍有元数据、
新观察前旧流先flush、Append先于Confirm且不重复、完成前临时尾部发布/撤销与终态、旧执行
事件隔离。定时用例在暂停时钟上检查首deadline不延长，并显式调用和timer相同的flush处理器；
它不是执行真实Runtime select loop或浏览器时间线的证明。原完整process baseline/Append/
Confirm/Remove/Finished有序回归及公开App观察/重连测试继续复用，不增加公共API或新平台
保证。schema27/RPC14、50ms/64KiB限制、执行/停止/Goal权限、持久Part/Usage语义不变。

## 聚焦验证命令

在独立 worktree 中运行，不使用共享 target：

```sh
CARGO_TARGET_DIR=$PWD/target CARGO_BUILD_JOBS=4 cargo test -p ash-agent --lib engine::tests --locked
CARGO_TARGET_DIR=$PWD/target CARGO_BUILD_JOBS=4 cargo test -p ash-agent --test memory yielding_tool --locked
CARGO_TARGET_DIR=$PWD/target CARGO_BUILD_JOBS=4 cargo clippy -p ash-agent --lib --tests --locked -- -D warnings
CARGO_TARGET_DIR=$PWD/target CARGO_BUILD_JOBS=4 cargo test -p ash-cli --test ctrl_c --locked -- --test-threads=4
CARGO_TARGET_DIR=$PWD/target CARGO_BUILD_JOBS=4 cargo test -p ash-app --lib runtime::publication_tests --locked
```

本映射分别标明内存引擎、临时App存储、真实本机wire/浏览器及CLI子进程证据；不将其提升为真实提供商网络可达性、计费、模型质量、所有浏览器或其他OS信号的验收。
