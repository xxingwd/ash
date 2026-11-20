# 输入 winner 顺序与投影验收映射

本文是当前 App／投影／协议实现的测试事实映射，不新增输入模式、权限或取消策略。`Followup`、`Steer`、`Inject` 是处理语义；输入来源、delivery 与输入 id 仍由共享类型和存储维护。

## 公开消费者的确定性 winner 矩阵

`crates/ash-app/tests/input_races.rs` 仅调用公开 `App` API，使用 custom Harness、确定性模型与通知 gate。除临时应用数据库外不访问宿主数据，不依赖真实提供商、全局配置或固定 sleep。

| 先后关系 | 可观察结果 | 公开回归 |
| --- | --- | --- |
| queued Followup → withdraw → promote | 撤销胜出；promote 返回 Conflict，原 Followup 模式保留；原执行结束后零新增模型请求、零 Received | `withdrawal_wins_before_promotion_and_never_starts_the_withdrawn_task` |
| queued Followup → promote → 再次 promote／原提交 retry | 同执行重复 promote 是无 revision 增量的精确重放；原 Followup 提交重试成功，改成 Steer 提交则 Conflict；有效模式为 Steer | `promotion_replay_reservation_and_consumption_have_one_canonical_receipt` |
| promote → receive reservation → withdraw／promote | 真实 reservation 已建立、receipt 尚未确认时，withdraw 为 Busy、promote 为 Conflict，不开始下一模型调用 | 同上；公开 Extension 的 ModelRequest 准备 hook 持有 reservation 后通知测试 |
| receipt 确认消费 → promote／withdraw／原提交 retry | consumed 输入不能再 promote（Conflict）或 withdraw（Busy）；原提交 retry 不重复消费；输入映射为唯一 Received 和唯一 live `ModelItem::Input` | 同上；模型第二次请求 gate 证明确认已结束 |
| queued → Stop → promote | promote 失败，pending Followup 保留；原提交 retry 和读取／drain 均不隐式 resume | `stop_wins_on_either_side_of_promotion_without_implicitly_resuming_pending_work` |
| queued → promote → Stop → promote | 未消费的 promotion 恢复原 Followup 模式；同样保持暂停，模型调用总数不增加 | 同上，独立 fixture 覆盖另一 winner 顺序 |
| queued → 错误 execution promote → 正确 execution promote → withdraw | 错 execution 不改变模式、revision 或 pending；正确执行仍可 promote；promotion 尚未 reservation 时 withdraw 仍能胜出并恢复原模式 | `an_incorrect_execution_cannot_mutate_or_reserve_another_executions_followup` |

这些测试固定顺序的线性化事实，而非反复运行一个无 gate 的随机竞态。Stop 用取消结束持有的模型流；`drain` 与调用计数证明没有自主重启，不以“等一会没响应”推断。

## Closing 与确认原子性的已有精确证据

公开 App 没有暴露“关闭 inbox 后、execution 尚未退出”的测试 hook。为测试该内部瞬间而扩 API 或猜测 observer 时序没有收益；保留既有就近 Runtime 测试：

- `runtime::tests::promotion_rejects_a_closed_or_different_execution_without_changing_the_input`：直接固定错误 execution 与 Receiving::Closing，promote Conflict 且原输入模式不变。
- `runtime::tests::closing_receiving_preserves_reports_and_followups_on_both_sides_of_the_boundary`：Closing 前后进入的任务／报告保持 pending，不能再 reserve；原调度语义保留。
- `runtime::tests::a_reserved_input_cannot_be_withdrawn_and_only_its_receipt_can_confirm_it`：reservation 后撤销 Busy；部分／错误 receipt 不能确认整个输入批；正确 receipt 才能消费。
- `runtime::tests::stopping_accepts_original_promoted_submission_retry_but_rejects_conflicts_and_new_inputs`：Stop barrier 期间只接收原提交精确重试，不接收冲突或新工作。

存储层还固定了输入和 receipt 的事务边界：

- `storage::messages::tests::confirmation_and_consumption_roll_back_together_and_terminal_messages_reject_writes`：确认与消费同事务回滚，终态 execution 拒绝后续输出。
- `repeated_promotion_is_a_replay_without_a_revision_or_payload_read`、`promoted_followup_keeps_original_identity_for_replay_and_reverts_on_finish`：promotion 的原提交 identity、无效重放与结束回滚。
- `recovery_reverts_unconsumed_promotions`、`finish_and_recovery_preserve_withdrawn_original_modes`：重开／恢复不会把尚未消费的临时模式当成原提交。

## live／history 与协议投影

App 的 `context::projection_resolved` 在 `PartBody::Received` 位置从 canonical input id 解析 `ModelItem::Input`，不复制一份聊天正文作为另一输入源。输入来源包装由 `Message::model_input` 生成；模式不改变 user 输入角色。模型请求中工具结果、received input 及其图片仍保持确定顺序。

现有 App 证据：

- `busy_followup_waits_while_steer_is_received_and_overview_survives_reload`：busy 时 Followup 等待、Steer 被消费；live overview 与 reload 一致。
- `persisted_receipts_include_only_users_in_original_queue_order`、`public_overview_orders_multiple_receipts_before_final_text`：持久化 receipt 及公开概要顺序。
- `copy_maps_consumption_reply_provenance_and_structured_received_inputs`：复制重新映射消费与回复身份，不丢失结构化输入。
- `context::tests::received_input_projection_uses_one_batch_query_for_a_mixed_image_batch`：24 个混合 User／Agent 来源的 text＋image 输入经真实 Store 同批消费，SQL trace 确认 canonical input header 只有一次批量查询；模型投影顺序、来源包装、每份图片恰一次，队列为空。定向 1/1 通过，不以读代码代替 N+1 验证。
- 新 public reservation 用例同时核对唯一历史 `Received` 的 part id 与 consumed 的 `PartRef`、唯一 live `ModelItem::Input`。

协议层 `crates/ash-protocol/src/lib.rs` 的 `every_input_origin_keeps_user_role_images_and_order_when_replayed_by_all_protocols` 覆盖 User、Goal、Channel、Agent、AgentFinished、RequestCancelled 六种来源，对 OpenAI Completions、OpenAI Responses、Anthropic 三种适配器分别验证：

- 输入来源包装仍位于 user 消息；六种输入的 text／image／text 原顺序不变。Goal是宿主显式授权
  的typed续跑来源，不冒充新用户请求或Agent来源授权；schema27／RPC14显式兼容。
- 已关闭工具结果在收到输入之前、最终文本在所有输入之后。
- canonical Message 序列化恢复不改变 model input；live 与历史重放生成相同请求正文，每项内容只出现一次。

`received_inputs_follow_closed_tools_and_preserve_images_in_every_protocol` 另覆盖工具闭合后的 received input 图片顺序。以上是确定性协议构造证据，不声称真实提供商接收、模型服从或网络计费行为。

## 聚焦运行

```sh
CARGO_TARGET_DIR=$PWD/target CARGO_BUILD_JOBS=4 cargo test -p ash-app --test input_races --locked
CARGO_TARGET_DIR=$PWD/target CARGO_BUILD_JOBS=4 cargo clippy -p ash-app --test input_races --locked -- -D warnings
```

既有 Closing／存储／投影及三适配器测试按上述名称定位，由对应层的验证运行验收；没有为了公开 API 测试重复制造内部状态或存储行。
