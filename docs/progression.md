# 推进策略与 Runtime 准入

D05 首版是内部纯规则，不是公开驱动插件或第二个调度器。`progression.rs` 只决定输入意图、
当前自动唤醒条件、完成报告模式及终态暂停条件；持久事实仍属 Store，Scheduler／活动执行／
许可／停止屏障仍只属于 Runtime。默认行为不变，无 schema、RPC 或持久队列形状变更。

## 模式不等于授权

各领域入口先完成认证、关系校验和输入事务，只在 fresh 输入上提出意图：

| 已接受来源 | Followup | Steer | Inject |
| --- | --- | --- | --- |
| 用户输入 | 请求现有 Queued 启动许可 | 请求现有 Queued 启动许可 | 只排队 |
| 受信 Agent／宿主投递 | 请求现有 Queued 启动许可 | 只排队 | 只排队 |
| 子执行完成报告 | 请求自动唤醒 Bot | 只排队 | 只排队 |

可信通道的新请求与 Bot Followup 完成报告都只能自动唤醒**持久 enabled 且进程未暂停、无 Stop／
分支／关闭屏障**的 Bot。普通父收到的完成报告为 Inject，不启动空闲父。普通进度即使来自真实
子任务，也不会因 provenance 而变成启动许可。受信 App／工具的协作权限检查不由此纯规则替代。

`Runtime::request_progression` 将意图应用到现有 Scheduler，不安装活动 execution。实际 dispatch
再次检查当前屏障、Bot enablement 和容量，并用 Scheduler 当前 permission 在 Store 事务内 claim；
迟到命令不能凭之前读过的状态直接启动。停止中的 dispatch 保留先拒绝、再跳过无关 Bot 查询的顺序。
显式用户／协作新 Followup 的既有启用语义不改；disabled Bot 最终仍被 dispatch 拒绝。

读 Session、Bot 列表、受信 host.list、订阅／重连、重复请求和完成事件本身没有推进入口。
精确操作重试只返回原收据，不因为重放而重新执行。数据队列不是进程启动资格。

## 三种控制事实不能合并

- **Bot 持久 enablement**：跨重启保存；失败／中断／Bot 取消暂停会撤销，显式 enable／Resume 才恢复。
- **进程 Scheduler permission**：决定是否有资格检查可启动输入；重启不从“有 queued 输入”推导它。
  `Scheduler::wake` 只请求再检查，不给暂停队列权限。
- **停止屏障**：Stop／分支变更／关闭在活动执行清理完成前阻止启动。启用、报告或查询不能绕过。

Resume 保留原普通根／子作用域校验与 `StartPermission::Resume`：可授权一次 Inject 起始执行，
不永久把所有未来 Inject 当成 Followup。Bot enable 走同一 Resume 路径，不另建恢复调度账本。

## 终态与迟到输入

| 原执行结果 | 普通 Session | Bot |
| --- | --- | --- |
| Failed／Interrupted | 暂停队列 | 暂停队列并撤销持久 enablement |
| Cancelled | 保留原已授权的后续队列推进 | 暂停并撤销持久 enablement |
| Stopped／Yielded／Truncated | 不额外授予或撤销许可 | 不额外授予或撤销许可 |
| Preserved | 历史物化结果，不是新执行 | 历史物化结果，不是新执行 |

“不隐式重试”指原 claim／输入／副作用不会被新通知重新执行，**不等于取消全部已授权的后续输入**。
例如普通会话取消当前执行后，已有新 Followup 仍可启动；Yield／截断后的报告也只表达子执行的
原始结果，不证明任务完成。轮次继续还是业务验收仍由调用方决定。
只有 Cancelled 在完成清理时额外读取 Bot 身份；保留原错误传播和短路读取，不给所有终态新增
Store 失败点。Failed／Interrupted 的持久暂停仍通过原 `pause_session` 实现。

Closing 后不重开当前 inbox。迟到报告和输入按原模式保留在队列；未确认输入的 claim、预留、
提升、撤回和 FIFO 规则不归推进策略重写，仍由 Store／ActiveExecution 守住。

## 报告的事务边界

`storage.rs::finish_execution` 在同一事务中调用 `storage/transactions.rs::finish_in` 和
`storage/requests.rs::finish_in`，读取父 Session 当前选定分支和 Bot 身份，生成稳定 UUID v5 报告，
并保存终态与通知。不能在 Runtime
预读父分支，也不能事后由事件处理器补关键事实。普通父报告模式为 Inject，Bot 父为 Followup；
Bot 原 request_id／任务关联仍由原事务查询和约束保存。

事务返回后，Runtime 只发布已经保存的通知并按当前状态检查意图；报告插入失败会与终态一起回滚。
父后续再切分支不迁移已提交报告；删除父沿已有外键／域收尾规则清理，不另造幽灵协调会话。

## 回归证据

以下都是测试入口和保证范围，不是第二份任务清单。目标状态仍只在 [统一 TODO](../todo.md) 维护。

| 边界 | 现有／新增测试（crate ash-app） |
| --- | --- |
| 来源×模式、enablement／pause／Stop、终态矩阵 | `progression::tests` 四项纯规则回归 |
| Inject 与显式 Followup | `tests::requests::injected_input_cannot_start_work_but_does_not_block_a_later_followup` |
| wake 不造授权、Resume 不永久放开 Inject | `runtime::step_tests::scheduler_wake_does_not_authorize_a_paused_queue`；`resume_authorizes_one_injected_execution_and_preserves_future_followups` |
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
持有第二份活动 Map、通过查询恢复资格或改写已确认来源。当前没有 Goal 自动续跑、持久 Workflow
状态或通用策略注册接口；Workflow／Git 流程／RESULT-03—05 仍待定。
