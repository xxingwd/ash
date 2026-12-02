# 推进策略与 Runtime 准入

schema 44 把启动资格与待执行输入放进同一个 SQLite 事务。Runtime 不再维护会话资格表；
它只持有执行、停止屏障与唤醒信号。读取、订阅和重放不能授予资格。

## 模式不等于授权

| 新接纳来源 | Followup | Steer | Inject |
| --- | --- | --- | --- |
| 用户输入 | 授予 Queued | 授予 Queued | 只排队 |
| 受信 Agent／宿主投递 | 授予 Queued | 只排队 | 只排队 |
| 完成报告或定时输入 | 仅唤醒符合条件的已启用 Bot | 只排队 | 只排队 |

可信通道也只会自动唤醒已启用且未暂停的 Bot。真实子任务的普通进度不授予启动资格。
停止屏障默认禁止冲突的新用户写和认领，分支切换在实际提交时暂停，Regenerate 的新输入在同一事务内授权。

`idle`、`paused`、`queued` 和 `resume` 都是会话资格，不是队列副本。认领在同一事务复核选中分支、
唯一活动执行、实际待办与资格。Queued 选最早符合条件的 Followup／Steer；Resume 在无这两类输入时可
启动最早的 Inject，首次成功认领就转 Queued。Bot 持久启用与这些资格、Stop 屏障分别判断。
重启清除上一进程资格，只恢复启用且已有合格工作的 Bot；普通会话的待办保留但不自动运行。
Goal 独立检查时间、轮数、预算和暂停状态，不借用普通队列资格。

## 终态与迟到输入

| 原执行结果 | 普通 Session | Bot |
| --- | --- | --- |
| Failed／Interrupted | 暂停队列 | 保留 Bot 的后续资格 |
| Cancelled | 保留原已授权的后续队列推进 | 按既有 Bot 取消规则收尾 |
| Stopped／Yielded／Truncated | 不额外授予或撤销许可 | 不额外授予或撤销许可 |
| Preserved | 历史物化结果，不是新执行 | 历史物化结果，不是新执行 |

“不隐式重试”指原 claim／输入／副作用不会被新通知重新执行，**不等于取消全部已授权的后续输入**。
例如普通会话取消当前执行后，已有新 Followup 仍可启动；Yield／截断后的报告也只表达子执行的
原始结果，不证明任务完成。轮次继续还是业务验收仍由调用方决定。
普通会话的失败暂停与执行终态同事务落盘。精确 Stop 只取消该 Turn；队列 Stop 才撤销后续资格。

Closing 后不重开当前 inbox。迟到报告和输入按原模式保留在队列；未确认输入的 claim、预留、
提升、撤回和 FIFO 规则不归推进策略重写，仍由 Store／ActiveExecution 守住。

## 报告的事务边界

`storage.rs::finish_execution` 在同一事务中调用 `storage/transactions.rs::finish_in` 和
`storage/requests.rs::finish_in`，读取父 Session 当前选定分支和 Bot 身份，生成稳定 UUID v5 报告，
并保存终态与通知。不能在 Runtime
预读父分支，也不能事后由事件处理器补关键事实。普通父报告模式为 Inject，Bot 父为 Followup；
Bot 原 request_id／任务关联仍由原事务查询和约束保存。

事务返回后，Runtime 只发布已提交的事实和唤醒信号；报告插入失败会与终态一起回滚。
父后续再切分支不迁移已提交报告；删除父沿已有外键／域收尾规则清理，不另造幽灵协调会话。

## 回归证据

以下都是测试入口和保证范围，不是第二份任务清单。目标状态仍只在 [统一 TODO](../todo.md) 维护。

| 边界 | 现有／新增测试（crate ash-app） |
| --- | --- |
| 来源×模式、enablement／pause／Stop、终态矩阵 | `storage::dispatch::tests` 事务回归 |
| Inject 与显式 Followup | `tests::requests::injected_input_cannot_start_work_but_does_not_block_a_later_followup` |
| wake 不造授权、Resume 不永久放开 Inject | `runtime::step_tests::dispatch_wake_does_not_authorize_a_paused_queue`；`resume_authorizes_one_injected_execution_and_preserves_future_followups` |
| 终态和报告回滚、当前父分支 | `tests::requests::finalization_and_result_enqueue_roll_back_together`；`completion_uses_the_parent_branch_selected_at_commit_and_never_moves_later` |
| Bot 原路请求与乱序完成 | `tests::bots::bot_delegates_concurrent_requests_and_answers_out_of_order_reports`；`storage::bots::tests::bot_completion_report_is_a_followup_with_the_original_request_route` |
| Stop／分支暂停／重启 | `tests::bots::stop_between_child_completion_and_report_does_not_resume_the_bot`；`restart_keeps_a_persisted_queued_report_disabled_until_enabled`；`branch_paused_bot_ignores_ingress_and_configuration_until_explicitly_enabled` |
| **新增：失败后迟到报告／host.list／重订阅不唤醒** | `tests::bots::failed_bot_keeps_a_late_child_report_paused_through_queries_until_enabled` |
| **新增：空闲 Bot 的普通进度不唤醒、终态 Followup 可唤醒** | `tests::bots::child_progress_inject_does_not_wake_an_idle_bot_but_terminal_followup_does` |
| **新增：Bot 切分支后的完成报告与原 request 路由** | `tests::bots::bot_child_report_uses_the_selected_parent_branch_and_original_request_route` |
| Closing／FIFO／预留 | `runtime::step_tests::closing_receiving_preserves_reports_and_followups_on_both_sides_of_the_boundary`；`followup_waits_while_steer_and_inject_are_received_in_queue_order`；`a_reserved_input_cannot_be_withdrawn_and_only_its_receipt_can_confirm_it` |
| 查询／重试不恢复、删除父 | `tests::stop_preserves_pending_without_reviving_claimed_input_or_reactivating_on_read`；`tests::operations::dropped_operation_reply_keeps_committed_identity_without_starting_it_again`；`tests::bots::deleting_a_bot_cancels_its_active_tree_and_preserves_other_sessions` |

新增 Bot 测试通过真实公开协作入口、门控子模型和 `drain` 屏障核对调用计数，不靠固定 sleep，
不直接向 Store 插入伪输入。完整竞争测试仍由 CHECK 系列单独跟踪：这里的提取和回归不代表
用户输入提升／claim／withdraw／Closing 的全排列已验完，也不声称覆盖所有平台或真实消息渠道。

## 后续调用方边界

若以后交付 Goal／Workflow，驱动应调用已有受信领域操作提出新输入／Resume 等显式意图，不能
持有第二份活动 Map、通过查询恢复资格或改写已确认来源。Goal 仅可按独立的显式有限授权续跑；当前没有持久 Workflow
状态或通用策略注册接口；Workflow／Git 流程／RESULT-03—05 仍待定。
