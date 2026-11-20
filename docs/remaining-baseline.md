# 剩余实施基线：证据与差异去向

审计日期：2026-11-15。范围为 BASE-04／06／07／09 的静态证据映射，不是第二份任务清单，也不是功能全部交付证明。唯一任务状态仍由根 `todo.md` 维护。本次只写本文，没有构建、执行迁移、运行浏览器、启动服务或访问用户数据库；下列测试名表示已检查的源码入口，不表示本次重新运行通过。

后续变更：2026-11-17 清理了已无生产调用的 `message-parts.ts` 及退役协议测试；下表保留当时的差异接收记录，不作为当前文件存在性清单，现状见 [内容渲染记录](timeline-rendering.md#无用代码清理)。

## 1. 快照与判定方法

审计目标是 `.worktrees/harness-environment`（HEAD `2b28ef5`）的实际文件；并发实施会继续改变其未提交内容。旧树仅执行只读 Git 查询和源文件比较，全部原修改保留。

| 旧树 | HEAD／分支 | 未提交路径 | 与目标同路径内容比较 | 分支独有提交 |
| --- | --- | --- | --- | --- |
| `.worktrees/bot` | `5ef7359`／`feat/bot` | 110：90 tracked、20 untracked | 11 相同、98 不同、1 无同路径文件 | 0 |
| `.worktrees/project-terminals` | `2a45519`／`feat/project-terminals` | 8：7 tracked、1 untracked | 0 相同、5 不同、3 无同路径文件 | `8bb19f1`、`92ceaf0`、`2a45519` |
| `.worktrees/gemini-protocol` | `bbc83f4`／`feat/gemini-protocol` | 17：15 tracked、2 untracked | 1 相同、15 不同、1 无同路径文件 | 0 |

复核命令是各树 `git status --porcelain=v1 -z`、`git diff -- <path>`、目标树 `git diff --name-status HEAD...feat/<name>`，以及实际工作区文件比较。计数不包括 ignored 文件。没有读取密钥、环境文件、日志、数据库或生成目录。祖先关系只用于找分支独有提交的路径集合；功能结论来自差异内容和现实现，不来自“HEAD 已包含”。终端的 committed 差异与未提交差异合并后共 **38** 个路径，见第 5 节；Bot 与 Gemini 没有分支独有提交，其本次差异全集分别为上述 110／17 路径。

状态词：**adopted**＝该旧功能实际保留（可有后续修改）；**equivalent**＝同一职责由当前机制替代或旧接口明确不采用；**pending**＝旧功能仍有未吸收/未验收差异，不宣称等价；**deferred**＝已有明确暂缓决定。状态按功能而非按字节判定，一个路径可混合状态。每行的“证据”是目标树路径/符号，除非明确写“旧树”。

**闭合边界：**本文补齐旧树差异全集的逐路径去向，并记录当前树变更归属，可作为 BASE-07 的盘点证据。BASE-09 的 Bot 对照有具体替代/不采用依据；终端协议与生命周期仍有 pending 差异及未运行的真实集成回归，不能把“已盘点”写成“全部已迁入且验收”。不删除旧树，不清理其 tmux 资源，不声称旧 Bot 数据已导入。Bot 通用助手新产品未实施；这里的既有项目协调型 Bot 不是其等价替代。

## 2. BASE-06：D01—D11 的实际决策与启动边界

| 决策 | 已作出的具体选择 | 证据与最迟决策时点 |
| --- | --- | --- |
| D01 内存宿主 | 直接注入 Agent／ModelClient／ModelContext／Limits，保留 MessageId；只接初始 current input。内部宿主处理确认，watch 是有界可替换预览，最终结果含完整确认事实。 | `crates/ash-agent/src/memory.rs::{run,RunRequest,RunHandle,Host}`；`docs/embedded-agent.md`。公开 SDK 示例阶段已落实，不预建持久 inbox。 |
| D02 Harness 定义 | 完整 `AgentConfig` 快照持久化；模型/Profile/指令固定，Tool/Extension 每次打开由可信宿主注入，不序列化闭包或新增定义注册表。 | `ash-app/src/app.rs::{open_with_harness,create_session_with_config}`、`src/harness.rs`、`tests/harness.rs`；`docs/harness.md`。App 装配入口阶段已落实。 |
| D03 环境绑定 | Session 持久引用已有 Project 资源；`project_id` 仍产品归属，parent/root 仍协作域；子创建时复制引用，活动执行固定目录。精确重试先回放，FS 预检在 Runtime 外，最终接纳重验；失效不回退。 | `ash-app/src/{workspace,harness}.rs`、`storage/workspaces.rs`、`tests/workspaces.rs`；`docs/workspaces.md`。已有 Project 首版已落实；Git 资源代际/所有权/恢复/租约仍未决定为实现，最迟在受管资源接入前。 |
| D04 可信宿主控制域 | `App::collaboration(owner, source)` 返回私有字段句柄；source 是 provenance，不是模型可构造授权。OperationId 按 owner 作用域保存，target 删除仍回原收据，owner 删除结束作用域。 | `ash-app/src/operations.rs`、`storage/requests.rs`、`tests/operations.rs`；`docs/programmatic-collaboration.md`。程序协作已落实；不等于持久 Workflow 身份已实现。 |
| D05 推进策略 | 小型纯 `progression` 决策，Runtime 唯一改变 Scheduler 许可，Store 完成事务原子决定报告/父当前分支/原 request 路由。没有第二队列或驱动 trait。 | `ash-app/src/progression.rs`、`runtime.rs::request_progression`、`storage/requests.rs::finish_in`；`docs/progression.md`。Bot 策略提取阶段已落实；Goal 自动续跑不在此决定内。 |
| D06 结果兼容 | `run_with_failure` 保留运行时 typed AshError，原 MessageResult 持久序列化不变；Inspect/确认错误不伪装 Provider 错误。 | `ash-agent/src/engine.rs::{run_with_failure,ExecutionReport}`、`memory.rs`；`docs/embedded-agent.md`。SDK 结构化结果已落实，版本化 Artifact 未交付。 |
| D07 Workflow 存储 | **deferred**：用户已暂缓 Workflow。没有为目录整齐新增 Run/Step 表。 | `docs/agent-sdk-harness.md` D07；恢复需求确认后、最小持久流程实现前选择，不能现在标为存储已实现。 |
| D08 Goal | **尚需真实消费者选择**：没有 Goal 绑定/数量/验收级别的已交付产品决定；当前 Session/协作/摘要不是 Goal。 | 同文 D08；最迟在 Goal 首个消费者实现前收窄范围。此状态不是默认同意自动续跑。 |
| D09 累计预算 | **尚需真实消费者选择**：已有单次请求 prepared/estimate、Limits 与 usage，不代表跨执行并发预留和跨范围归属已落定。 | `ash-core/src/model.rs`、`ash-agent/src/engine.rs`、`ash-protocol/src/lib.rs::prepare`；同文 D09。最迟在首个跨执行限额接入前决定可靠计量与 unknown 语义。 |
| D10 Git 外部效果授权 | **deferred**：Git Workflow 暂不实施；不因 shell 能执行 git 就认为 PR/远端自动反馈授权存在。 | 同文 D10；恢复需求确认后、远端效果接入前选择。合并仍需单独明确。 |
| D11 外部执行后端 | **尚需真实消费者选择**：当前注入 ModelClient/Harness 不是 ACP 完整执行器后端。 | 同文 D11；第二执行后端接入前决定事件、确认、取消和结果边界，不预建泛化 backend trait。 |

BASE-06 可记录为“11 个决策的现状、已选方案及最迟边界明确”，不可改述成“11 个设计/产品均已实现”。D07/D10 保持 Workflow 31 项待定；本审计不启动这些项。

## 3. BASE-04：旧输入验收 → 当前证据与真正剩余边界

以下对应旧输入 A／B／C／D／F 及 E 验收场景（原编号对照保留在 `todo.md` 旧条目逐项表）。同一机制复用测试，不为每条旧文案制造镜像测试。

| 原验收语义 | 当前证据（符号所在文件） | 本次核对后的边界 |
| --- | --- | --- |
| A1—A5、B1—B5、C2—C5：三模式、启动和接收分开，followup 不挡后续 steer/inject，QueueOrder 保序 | `ash-app/src/runtime.rs::{followup_waits_while_steer_and_inject_are_received_in_queue_order,resume_authorizes_one_injected_execution_and_preserves_future_followups}`；`src/tests.rs::{busy_followup_waits_while_steer_is_received_and_overview_survives_reload,inject_alone_does_not_start_an_idle_session}`；`storage/messages/tests.rs::receivable_input_requires_the_supplied_running_execution` | 已有定向机制证据；不是所有状态×模式×客户端竞争的完整矩阵。 |
| A6/A8/A10、B6—B8、C7—C10、E6—E8：固定目标提升、原提交不可变、重复和 Stop 窗口幂等 | `src/tests.rs::queued_followup_promotion_is_pinned_and_retry_keeps_original_mode`；`runtime.rs::{repeated_promotion_does_not_publish_or_advance_revision,promotion_rejects_a_closed_or_different_execution_without_changing_the_input,stopping_accepts_original_promoted_submission_retry_but_rejects_conflicts_and_new_inputs}` | 错误 execution、重复不增 revision/推送、Stop 后原 retry、结束清除 promotion 已覆盖；不能仅凭此称 promote 与 claim/consume/withdraw/Closing 的所有先后赢家均已实测。 |
| C6/C9/C11、E9：reservation、确认消费、失败不丢输入 | `runtime.rs::a_reserved_input_cannot_be_withdrawn_and_only_its_receipt_can_confirm_it`；`storage/messages/tests.rs::{a_failed_claim_rolls_back_the_input_and_branch_cursor,confirmation_and_consumption_roll_back_together_and_terminal_messages_reject_writes,consumption_cannot_take_agent_input_from_another_branch}` | Runtime 串行准入和 SQL 原子失败已测；真实进程被 kill 于 claim/确认窗口并重开尚无本次实测。 |
| A7/A9、D2—D4/D10、E1—E5/E11：仅 inject、显式 Resume、关闭与暂停屏障 | `runtime.rs::{scheduler_wake_does_not_authorize_a_paused_queue,closing_receiving_preserves_reports_and_followups_on_both_sides_of_the_boundary}`；`tests.rs::stop_preserves_pending_without_reviving_claimed_input_or_reactivating_on_read`；`tests/bots.rs::{restart_keeps_a_persisted_queued_report_disabled_until_enabled,failed_bot_keeps_a_late_child_report_paused_through_queries_until_enabled}` | 查询、重开、报告不授权已有证据；graceful 重开/直接 recovery 和真实崩溃故障注入分开记录。 |
| C12、提升撤回/恢复/Copy | `storage/messages/tests.rs::{withdrawing_promoted_followup_restores_original_mode,finish_and_recovery_preserve_withdrawn_original_modes,recovery_reverts_unconsumed_promotions,confirmation_rejects_followup_until_promoted_and_preserves_its_effective_mode,copying_consumed_promotion_preserves_original_mode_and_maps_execution}`；`tests.rs::{copy_maps_consumption_reply_provenance_and_structured_received_inputs,editing_a_received_user_input_keeps_its_trigger_without_requeuing_others}` | 不能把这些漏报为“完全无测试”；尚需完整先后组合时只补缺失赢家，不重做模型切换。 |
| D5—D9、E10：wait 当前可接收资格、协作来源、原请求报告 | `runtime.rs::one_local_input_releases_all_waits_and_late_waits_without_consuming_it`；`tests/requests.rs::{injected_input_cannot_start_work_but_does_not_block_a_later_followup,completion_uses_the_parent_branch_selected_at_commit_and_never_moves_later,finalization_and_result_enqueue_roll_back_together}`；`tests/bots.rs::child_progress_inject_does_not_wake_an_idle_bot_but_terminal_followup_does` | 普通/Agent/Channel 来源不互相授予权限；Bot 终态报告允许的唤醒仍要求当前 enabled/无暂停。 |
| D11—D12、E12（CHECK-03）：三适配器 user-role、来源包装、顺序、图片与历史 | `ash-protocol/src/lib.rs::{received_inputs_follow_closed_tools_and_preserve_images_in_every_protocol,every_protocol_projects_context_in_order_and_keeps_full_tool_schema,adjacent_tools_are_serialized_as_ordered_call_result_pairs,completed_responses_keep_their_encoded_prefix_when_another_response_arrives}`；`ash-core/src/message.rs::channel_input_projects_trusted_identity_and_a_stable_reply_reference` | received 测试以 Agent 来源和图片核对三协议字符串次序/唯一性；尚不是 User/Channel/AgentFinished/RequestCancelled 的实际 role 数组与 current→history/reload 全组合证明。适配器函数存在不等于真实 Provider 联调。 |
| F2/F3/F5/F7：旧模式和事实保持（CHECK-05） | `scripts/test_migrate_schema17.py::{test_preserves_facts_rowids_receipts_and_backup,test_schema_matches_frozen_schema17}`：queued active→steer、consumed passive→inject、Received/Provider/provider_floor/rowid 对照；`test_migrate_schema19.py::test_repairs_only_withdrawn_followup_promotions_including_copied_histories` | 已有事实级 fixture，不能声称旧模式完全无迁移覆盖；schema17 目前单 Session/Branch，未覆盖暂停分支、空队列和迁移后经当前 App 提升/原提交 retry 的组合。 |
| F1/F4/F6/F8—F10：版本链、离线安全和运行兼容 | `scripts/migrate-schema17.py`、`test_migrate_schema17.py::{test_preview_and_failure_preserve_schema_and_facts,test_running_ash_blocks_apply}`；`test_migrate_schema18.py::test_full_historical_upgrade_chain_reaches_schema18`、`test_migrate_schema19.py::test_full_historical_upgrade_chain_reaches_schema19`；后续 20/21/22/23/24 各自冻结边界测试 | 当前应逐级到 schema24，不回写旧 migration 目标；未把所有历史 fixture 贯穿到当前 App 的行为链当作已跑。用户真实库迁移/服务切换不属授权，不做。 |
| B3/B9/B10：公开入口与协议拒旧 | `ash-web/src/tests.rs::{input_rpc_requires_a_mode_and_batch_reads_only_inputs_from_the_requested_session,websocket_snapshot_precedes_changes_and_send_returns_only_null}`；`ash-web/src/rpc.rs::dispatch` 初始化 v12；`ash-cli/src/modes.rs`、`ash-app/src/operations.rs` | 当前入口不是旧 active/passive API；来源由可信边界构造，浏览器不传 Agent 授权。 |

**真正保留的验收边界：**CHECK-01 的完整赢家先后矩阵、CHECK-03 的全来源/role/历史组合、CHECK-05 的迁移后运行链路，及 CHECK-04 的真实后端多客户端、故障注入和阅读连续性。已有 mock 浏览器回归、合成窄屏和单进程 SQL 测试不能证明真实触屏、真实 kill 窗口或物理平台行为。此处不是发现上述实现必然有 bug，而是没有足够证据关闭完整验收。并发新增测试需在最终整合时重新映射，不把此快照作为永久缺口声明。

## 4. Bot：110 个未提交路径逐项去向

证据组（下表缩写只为减少重复，不是新的抽象/任务编号）：

- **B-cap**：`ash-agent/src/{profile,capabilities,agent}.rs` 保留 strict Profile/legacy 快照语义；`ash-app/src/extensions.rs` 使用来源 id＋ToolContribution/ToolPolicy、Profile 选择、目录局部快照，替代旧 ExtensionKind。`project.rs::McpResources` 与旧树逐字相同，弱缓存只复用匹配目录/配置。
- **B-host**：`ash-app/src/{bots,collaboration,operations,progression,runtime}.rs`、`storage/{bots,requests}.rs` 保留 request_id 关联/原子完成与 Bot 停止；新增可信程序操作、职责名称和完整定义装配，不迁回旧硬编码。
- **B-store**：`storage/bots.rs` 的 `recreating_a_channel_for_the_same_bot_never_redirects_old_requests`、`recreating_a_channel_for_another_bot_accepts_a_fresh_request`、`failed_channel_receipts_roll_back_and_committed_replays_survive_restart`；当前持久去重映射＋新 MessageId 替代旧渠道名派生 UUID。schema21/22/23/24 替代旧异构20，`scripts/test_migrate_schema21.py::test_rejects_bot_worktree_schema_twenty_before_backup` 明确拒绝旧库。
- **B-web**：`ash-web/src/{bots,channels,qq,weixin,channel_regressions}.rs`；当前 GET 单 Bot/专用 delete_bot 加在原 REST/渠道上。四个渠道文件与旧树相同；源码保留本地服务替身/去重/重连回归，不等于真实平台实测。
- **B-ui**：`web/src/components/bots.tsx`＋`bots.module.css`、`bots-api.ts`、`bots.test.ts`、`web/bots.test.js`；RPC 观察拥有成员身份，REST 只给配置，旧回复不复活已删 Bot，配置 revision 不借实时 revision。保留创建/编辑/Profile/渠道/投递界面，增加 model_override 意图。通用助手表单/无项目 Bot 未实现。
- **B-v12**：旧浏览器 fixtures 唯一变化为初始化 10→11；当前同路径保留场景并使用 v12，`web/src/rpc.ts` 与 Rust `rpc.rs` 同步拒旧。不是需要迁回旧断言的功能缺口。
- **B-cli**：保留当前 `--model`／`--skill`、`AppConfig::{model,skill}` 和显式模型优先；**不采用**旧 Bot 分支删除参数的行为。`ash-cli/src/main.rs::model_selection_works_before_and_after_run`、App 模型选择测试与启动 Skill 测试是当前兼容依据。

下表每行均指旧树相对其 HEAD 的实际差异/未跟踪文件，而非笼统给整目录盖章。

| 旧路径 | Git | 去向 | 功能与当前证据 |
| --- | --- | --- | --- |
| `COLLABORATION.md` | `M` | equivalent | B-host：原请求/暂停契约保留，增加可信宿主调用和职责 name。 |
| `Cargo.lock` | `M` | adopted | 渠道依赖已在当前 ash-web Cargo.toml/锁文件；不从旧锁整体回滚其他依赖。 |
| `MIGRATING.md` | `M` | equivalent | B-store：旧18→异构20不采用；当前19→20 context、20→21 Bot，各版本显式离线迁移。 |
| `PROTOCOL.md` | `M` | equivalent | B-v12/B-web：Session.bot_enabled/Channel 来源保留，当前v12不是旧v11。 |
| `README.md` | `M` | equivalent | B-web/B-ui：Bot/平台入口保留，模型/CLI说明按当前唯一默认与覆盖规则。 |
| `crates/ash-agent/agents/explore.md` | `M` | adopted | 与旧树相同；显式协作工具选择保留，角色实际可用性由来源决定。 |
| `crates/ash-agent/agents/review.md` | `M` | adopted | 与旧树相同；显式协作工具选择保留。 |
| `crates/ash-agent/skills/skill-creator/SKILL.md` | `M` | equivalent | B-cap刷新/strict skill说明保留；B-cli不采用“无CLI参数”的旧文案。 |
| `crates/ash-agent/src/agent.rs` | `M` | equivalent | B-cap；strict_skill_effects_cannot_install_unlisted_tools保留。 |
| `crates/ash-agent/src/capabilities.rs` | `M` | equivalent | B-cap；旧产品名常量改为来源tool_names声明；known-role和loader两case泛化改名，strict/legacy/MCP回归保留。 |
| `crates/ash-agent/src/engine.rs` | `M` | equivalent | 旧差异仅legacy测试构造；当前同名测试仍在，Runner确认/SDK另有后续修改。 |
| `crates/ash-agent/src/profile.rs` | `M` | adopted | 与旧树相同；Profile skills/mcp_servers/strict_tools、旧serde legacy与builtin bot保留。 |
| `crates/ash-app/src/app.rs` | `M` | equivalent | Bot接入/保存默认保留；B-cli保留显式配置优先；当前新增open_with_harness不回迁旧入口。 |
| `crates/ash-app/src/collaboration.rs` | `M` | equivalent | B-host：bot_reply/request关联保留；宿主/工具认证共用领域动作，名称声明移装配。 |
| `crates/ash-app/src/config.rs` | `M` | equivalent | B-cli：明确不采用删model/skill字段。 |
| `crates/ash-app/src/domain.rs` | `M` | adopted | SessionView.bot_enabled仍由当前Runtime/DTO提供，后续观察读取布局不回滚。 |
| `crates/ash-app/src/extensions.rs` | `M` | equivalent | B-cap：每Profile选择和缺来源报错保留，CLI startup skill仍兼容；旧ExtensionKind不采用。 |
| `crates/ash-app/src/lib.rs` | `M` | adopted | pub Bot配置/渠道类型与bots模块导出保留；当前新增Harness公开入口。 |
| `crates/ash-app/src/models.rs` | `M` | equivalent | B-cli：不采用删显式model优先级；当前普通/子默认与Bot覆盖机制替代旧仅saved→first。 |
| `crates/ash-app/src/project.rs` | `M` | adopted | 与旧树相同；McpResources配置/目录键＋弱引用＋并发初始化测试保留。 |
| `crates/ash-app/src/runtime.rs` | `M` | equivalent | B-host/B-cap：Bot命令、暂停/唤醒保留；Harness/progression/独立workspace替代旧Resources硬装配。 |
| `crates/ash-app/src/storage.rs` | `M` | equivalent | B-store：submit_in与标题持久保留；当前schema24拒旧、事务创建引用，不迁回旧schema20。 |
| `crates/ash-app/src/storage/messages.rs` | `M` | adopted | communications仅agent/agent_finished/request_cancelled保留；Channel不伪装内部Agent通信。 |
| `crates/ash-app/src/storage/requests.rs` | `M` | equivalent | B-host：Bot completion Followup/原request路由保留；原子creation/receipt与当前父分支事务替代旧分离入口。 |
| `crates/ash-app/src/tests.rs` | `M` | adopted | 旧树此文件全部测试函数在当前仍存在；旧legacy构造/Channel来源行为由同名case保留，非宣称全断言字节相同。 |
| `crates/ash-app/src/tests/extensions.rs` | `M` | adopted | 旧全部测试函数仍在；strict Skill启动选择、来源撤销、continuation回归保留。 |
| `crates/ash-cli/src/main.rs` | `M` | equivalent | B-cli：明确不采用global_model_and_skill_flags_are_rejected；现保留解析测试。 |
| `crates/ash-cli/src/modes.rs` | `M` | equivalent | B-cli：继续把cli.model/skill传入AppConfig。 |
| `crates/ash-cli/tests/ctrl_c.rs` | `M` | equivalent | Ctrl-C子进程回归保留，当前仍传-m local/hang；不迁回旧删参数的测试。 |
| `crates/ash-core/src/domain.rs` | `M` | adopted | 与旧树相同；InputOrigin::Channel及来源投影定义保留。 |
| `crates/ash-core/src/message.rs` | `M` | adopted | Channel request包装/escape、Bot AgentFinished可Followup和RequestCancelled模式验证保留。 |
| `crates/ash-web/Cargo.toml` | `M` | adopted | 与旧树相同；渠道客户端所需依赖保留。 |
| `crates/ash-web/examples/read_profile.rs` | `M` | equivalent | 示例AppConfig保持当前model/skill兼容；不迁回仅为删字段所作的调整。 |
| `crates/ash-web/src/dto.rs` | `M` | equivalent | bot_enabled/Channel来源生成保留；当前独立读取DTO、v12与来源ContextRecord替代旧形状。 |
| `crates/ash-web/src/lib.rs` | `M` | adopted | B-web：Bots/Channels routes、inbound/outbox启动收尾保留，另有当前get/delete安全边界。 |
| `crates/ash-web/src/rpc.rs` | `M` | equivalent | B-v12：11被当前12替代，严格拒旧而非兼容解释。 |
| `crates/ash-web/src/tests.rs` | `M` | adopted | 旧全部测试函数仍在；channel_rest_and_feishu_webhook_enforce_local_origin_and_token_boundaries保留并新增Bot GET/DELETE回归。 |
| `docs/skills.md` | `M` | equivalent | B-cap刷新/选择语义保留；B-cli保留CLI启动skill，不采用旧“无此参数”文案。 |
| `web/board-menu.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/board-navigation.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/board.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/branch.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/command.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/composer.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/concurrency.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/controller.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/debug-subscription.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/debug.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/followup-render.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/history.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/navigation.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/notifications.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/overview.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/package.json` | `M` | adopted | test:bots仍存在；当前测试工具链后续改动不从旧锁/依赖整体覆盖。 |
| `web/pagination.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/progressive-history.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/promotion.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/queue.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/read-regressions.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/receipt-stream.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/receipt.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/received-edit.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/scroll.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/sidebar.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/src/actions.ts` | `M` | adopted | showBots公开动作仍有定义和controller实现。 |
| `web/src/app.tsx` | `M` | adopted | BotsPage独立surface和所属项目导航保留。 |
| `web/src/board.test.ts` | `M` | adopted | bot_enabled:null Session fixture保留；当前wire事实另有后续字段。 |
| `web/src/components/command-palette.tsx` | `M` | adopted | 管理Bots动作仍调用actions.showBots。 |
| `web/src/components/conversation.tsx` | `M` | adopted | canRegenerateInputOrigin仅User；Channel输入不开放重新生成。 |
| `web/src/components/form-field.tsx` | `M` | adopted | readOnly受控字段能力仍在共享FormField。 |
| `web/src/components/input-detail.tsx` | `M` | adopted | channelOrigin显示外部来源，内部Agent跳转与Steer标签分开。 |
| `web/src/components/sidebar.tsx` | `M` | adopted | Bots导航及session/board/bots当前身份仍分开。 |
| `web/src/controller.ts` | `M` | equivalent | B-ui：Bots路由、Channel不发内部通信通知保留；DATA后的异步草稿/导航权威替代旧同步saveDraft。 |
| `web/src/debug-reader.test.ts` | `M` | adopted | bot_enabled:null Session fixture保留。 |
| `web/src/main.tsx` | `M` | equivalent | 旧全局bots.css import不采用；B-ui样式在Bots组件import CSS Module。 |
| `web/src/message-parts.ts` | `M` | adopted | isUserInputOrigin包含Channel、regenerate仅User、channelOrigin三个helper保留。 |
| `web/src/navigation.test.ts` | `M` | adopted | /bots解析及/bots/one未知路径断言保留。 |
| `web/src/navigation.ts` | `M` | adopted | 与旧树相同；botsPath和route分支保留。 |
| `web/src/protocol.ts` | `M` | equivalent | 当前生成Channel/bot_enabled类型保留，协议形状由当前Rust DTO生成，不回旧v11文件。 |
| `web/src/rpc.test.ts` | `M` | equivalent | B-v12：握手及拒旧回归仍在，用12替代11。 |
| `web/src/rpc.ts` | `M` | equivalent | B-v12：当前初始化与响应检查均为12。 |
| `web/src/store.test.ts` | `M` | adopted | bot_enabled:null两个fixture保留，当前store后续重构另有投影测试。 |
| `web/src/store.ts` | `M` | equivalent | Surface含bots保留；当前事实/read ownership由store/state等拆分，不迁回旧整文件。 |
| `web/src/styles.css` | `M` | equivalent | 三surface布局/Channel标记保留于当前样式所有者；旧Bot全局皮肤由bots.module.css替代，未做视觉实测。 |
| `web/stability.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/submission.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/test-helpers.js` | `M` | equivalent | bot_enabled fixture保留，初始化帮助函数按B-v12升级。 |
| `web/transcript-styles.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/ui.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `web/unified-input.test.js` | `M` | equivalent | B-v12：旧差异仅握手fixture 10→11，当前同路径场景使用12；无其他旧新增断言需搬运。 |
| `crates/ash-agent/agents/bot.md` | `??` | equivalent | 项目协调Bot模板保留，增加稳定职责name/复用指导；不称通用助手已交付。 |
| `crates/ash-app/src/bots.rs` | `??` | equivalent | B-host；当前另有Get/Delete/model_override，替代旧仅list/update视图。 |
| `crates/ash-app/src/storage/bots.rs` | `??` | equivalent | B-store；旧send_task_in由deliver_operation原子关联替代；recovery/Unknown/cursor等回归保留。 |
| `crates/ash-app/src/storage/bots.sql` | `??` | equivalent | 原6表保留＋22的model_override；版本布局按当前冻结迁移，不直接复用旧20。 |
| `crates/ash-app/src/tests/bots.rs` | `??` | adopted | 旧全部测试函数仍在；双请求乱序/原路由/Stop重启屏障另有本轮新增。 |
| `crates/ash-web/src/bots.rs` | `??` | adopted | B-web：原管理接口保留，DELETE专用Bot入口防止删除普通Session。 |
| `crates/ash-web/src/channel_regressions.rs` | `??` | adopted | 与旧树相同；平台替身、路由/账号重连/失败语义回归保留。 |
| `crates/ash-web/src/channels.rs` | `??` | adopted | 与旧树相同；same-origin之外仅受控平台webhook，inbound/outbox权威保留。 |
| `crates/ash-web/src/qq.rs` | `??` | adopted | 与旧树相同；网关/seq进程内确认/重连；文档不误称跨进程seq持久恢复。 |
| `crates/ash-web/src/weixin.rs` | `??` | adopted | 与旧树相同；账号cursor/鉴权停用等待/transport替换语义保留。 |
| `docs/bots.md` | `??` | equivalent | B-host/B-store/B-ui当前契约，改正旧schema20/无name/模型意图说明。 |
| `docs/channels-qq.md` | `??` | equivalent | 代码保留，文档改正内存seq与不可变transport/退避边界，不声称旧描述已实现。 |
| `docs/channels-weixin.md` | `??` | equivalent | 代码保留，文档明确transport环境引用不可原地改，替换绑定/重启而非route编辑恢复。 |
| `scripts/migrate-schema20.py` | `??` | equivalent | 明确不采用旧18→Bot20。当前此文件为19→20 Context；Bot表在21，见B-store。 |
| `scripts/test_migrate_schema20.py` | `??` | equivalent | 旧Bot添加/锁/回滚测试职责迁至test_migrate_schema21.py；当前20专测Context事实转换。 |
| `web/bots.test.js` | `??` | adopted | B-ui；原真实fixture管理/渠道/投递场景保留，新增mock及慢REST删除/DOM断言；本次未运行。 |
| `web/src/bots-api.ts` | `??` | equivalent | B-ui；保留Profile/渠道/投递请求，model_override和RPC成员权威替代旧视图合并。 |
| `web/src/bots.css` | `??` | equivalent | 当前无同路径；业务样式在web/src/components/bots.module.css，不重新引入全局皮肤。 |
| `web/src/bots.test.ts` | `??` | equivalent | B-ui；旧两视图case被null/explicit覆盖参数化替代，增加成员删除/慢REST断言，其余原case保留。 |
| `web/src/components/bots.tsx` | `??` | equivalent | B-ui；原编辑/渠道/投递交互保留，生命周期/样式所有权采用当前实现；未声称完整浏览器通过。 |

测试映射补充：对旧 `agent.rs`、App `tests.rs`、`tests/extensions.rs`、`tests/bots.rs`、Web `tests.rs` 的函数名集合逐项比较，当前没有丢失旧测试函数；Capabilities 的产品名case与loader case由泛化来源/policy case替代。这是查找回归入口的证据，不以“同名函数存在”代替断言语义审查或本轮运行。CLI删除参数的旧case明确拒绝采用，不算丢失兼容覆盖。

## 5. 项目终端：38 个 committed／dirty 联合路径

旧分支的三个独有提交不是可直接覆盖当前树的补丁：它把管理权放在 Web，当前则公开在 App。保留当前 `ash-app/src/terminal.rs::{terminals,create_terminal,stop_terminal,attach_terminal}` 与 RPC；不迁回第二管理权威。基本创建幂等、项目隔离、tmux 事实和显式 stop 属 equivalent，不意味着旧协议/增强也已采用。

**资源身份明确不兼容：**现 `Terminals::new` 使用数据目录 UUIDv5 socket，session 为 `{project}_{terminal}`；旧 `terminal/tmux.rs` 是目录 SHA256 socket 与 `ash-{project}-{terminal}`。不承诺透明续接，不自动 rename/kill/import 旧 tmux 资源。当前 App 测试 `terminal_process_survives_app_restart_and_archive_until_explicit_stop` 是忽略的真实 tmux 回归入口；本次未运行。

| 旧路径 | 差异来源 | 去向 | 功能与当前证据 |
| --- | --- | --- | --- |
| `.github/workflows/release.yml` | committed | pending | 旧release环境添加tmux/ncurses-term；当前未加入，不声称发布CI已有真实终端覆盖。 |
| `Cargo.lock` | committed | equivalent / pending | App现有tmux/PTY基础依赖已满足；旧Web SHA256/rustix具体实现不采用。新增addon等随TERM需求整合，不整体覆盖锁。 |
| `DESIGN.md` | committed | equivalent / pending | ProjectId/显式创建/tmux资源事实由App terminal.rs实现；Web manager权威不采用，rename/history/ready等尚无。 |
| `MIGRATING.md` | committed + M | pending | 旧分支的首帧resize/ready/detached、ACK成对切换未在当前生效；不把旧迁移说明搬成当前契约。 |
| `PROTOCOL.md` | committed + M | equivalent / pending | 基本显式project/terminal身份已用App RPC替代旧HTTP管理；ready/ACK/rename/history未实现。 |
| `README.md` | committed | equivalent / pending | 当前App tmux保活/显式stop已有代码与忽略测试；旧3.3+/terminfo和增强端到端主张本次未验证。 |
| `crates/ash-web/Cargo.toml` | committed | equivalent | 管理功能留App；不为旧Web私有Tmux引入sha2/uuid/rustix。未来附件收尾若采用需按当前所有权选依赖。 |
| `crates/ash-web/src/dto.rs` | committed | equivalent / pending | ash-core::Terminal、当前Rpc参数是现权威；旧TerminalRename/Ready/ACK事件未生成，不谎称已有该协议。 |
| `crates/ash-web/src/lib.rs` | committed | equivalent | 旧HTTP create/list/delete管理不采用；当前Rpc terminal/list/create/stop共用App，Web只upgrade attach，保留现权威。 |
| `crates/ash-web/src/terminal.rs` | committed + M | equivalent / pending | 当前Pty/ChildGuard隔离attach、不杀tmux；旧先尺寸后启动/ready/detached、输入超时、有限收尾与ACK窗口仍有差异。 |
| `crates/ash-web/src/terminal/tests.rs` | committed | pending | 旧14个manager/attachment测试需适配App/当前资源名；现App terminal_process_survives_app_restart_and_archive_until_explicit_stop仅覆盖其基础子集。 |
| `crates/ash-web/src/terminal/tmux.rs` | committed | equivalent / pending | App Terminals替代基本create/list/stop/attach/锁/timeout；旧rename/history/配置和资源命名方案未采用，不能说全部等价。 |
| `docs/project-terminals-review.md` | committed | pending | 仅旧分支调查/实测记录，不是当前验收；细节与TERM可选需求保留，不复制旧通过结果。 |
| `todo10.md` | committed | equivalent | 旧任务说明已归唯一todo.md TERM与基线；不重新引入第二任务清单，也不据原勾选判断当前增强交付。 |
| `web/README.md` | committed | equivalent / pending | 基础生命周期映射App；旧重连/隐藏detach/搜索/OSC/appearance支持说明不能当当前行为，旧回归入口保留。 |
| `web/package-lock.json` | committed | pending | 旧Search/Ligatures addon依赖未在当前采用；按需求选择并验证，不因有锁项声称已集成。 |
| `web/package.json` | committed | pending | 旧test:terminal-projects与两addon尚未迁入；当前基础terminal/workspace测试不能替代全部旧矩阵。 |
| `web/src/app.tsx` | committed | equivalent / pending | 当前按ProjectId bindTerminalProject保留跨Session共享；旧watchTerminalProject的focus/online发现行为未全迁入。 |
| `web/src/components/icon-button.tsx` | committed | pending | 旧tooltipPlacement调用钩子当前没有；只为选定终端增强服务，不强行扩公共组件。 |
| `web/src/components/panel-tab.tsx` | committed | adopted | 当前closeLabel支持明确“结束终端”语义，不把detach混为stop；后续组件样式已变化。 |
| `web/src/components/session-layout.tsx` | committed | equivalent | 当前TerminalDock由自身tabs中project_id传目标，App绑定项目；不依赖SessionId/directory创建。 |
| `web/src/components/settings-dialog.tsx` | committed | pending | 终端字号/字重/行高/连字配置未迁入；普通字体主题设置不能当等价终端appearance。 |
| `web/src/components/terminal-dock.tsx` | committed | equivalent / pending | 基本tabs/resize/new/stop/hide保留；旧rename/history与取消表单交互尚无。 |
| `web/src/components/terminal-panel.tsx` | committed + M | equivalent / pending | xterm/fit/WebGL/链接/基础主题已有；旧受控连接状态机、隐藏detach、search/ligatures/OSC52/9/ACK consumed回调未迁入。 |
| `web/src/components/tooltip.tsx` | committed | pending | 旧placement能力服务增强UI；当前公共Tooltip接口无此钩子，不为盘点自行补上。 |
| `web/src/controller.ts` | committed | equivalent | RPC重连refreshTerminals对应旧连接恢复发现的基础职责；完整online/focus机制见terminal-state差异。 |
| `web/src/protocol.ts` | committed + M | equivalent / pending | 现生成Terminal含project_id；旧TerminalRename/Control::Ack/Ready/Detached不是当前生成协议。 |
| `web/src/terminal-appearance.ts` | committed | pending | 当前无同路径/等价终端appearance模块；字体、ANSI调色与偏好是TERM可选增强。 |
| `web/src/terminal-connection.test.ts` | ?? | pending | 旧未跟踪ACK只回原connection测试；当前无connection模块/ACK，保留未跟踪文件不可删旧树。 |
| `web/src/terminal-connection.ts` | committed + M | pending | 当前无该模块；旧ready确认/有限重连/隐藏disconnect/ACK代次机制不是panel现有onopen等价物。 |
| `web/src/terminal-state.test.ts` | committed | pending | 当前无同路径测试；旧REST资源发现/切项目迟到/rename/slowstop case需适配RPC，不声称已迁入。 |
| `web/src/terminal-state.ts` | committed | equivalent / pending | 当前generation/request屏障、列表/选中偏好、显式UUID创建和stop保留；旧稳定列表/rename/history/watch自动发现未全吸收。 |
| `web/src/workspace.css` | committed | equivalent / pending | 现终端底部布局/基础xterm适配保留；search/rename/增强控件样式随未实现能力保留旧树，不做视觉等价承诺。 |
| `web/terminal-projects.test.js` | committed + M | pending | 旧真实isolated tmux/双attach/重连/输入阻塞/新ACK流控矩阵当前无同路径；未运行，不把旧分支结果迁为当前结果。 |
| `web/terminal.test.js` | committed | equivalent / pending | 当前基础terminal mock回归仍在；旧visible附件/rename/search/外观新增断言需随相应功能采用。 |
| `web/test-helpers.js` | committed | equivalent / pending | 当前RPC fixture/终端基础帮助保留；旧REST terminal资源helper不直接迁回第二管理入口。 |
| `web/theme.test.js` | committed | equivalent / pending | 当前普通主题回归保留；旧终端完整ANSI/选中/显示增强断言依赖TERM集成，不声称已验证。 |
| `web/workspace.test.js` | committed | equivalent / pending | 当前资源/TUI基础套件保留；旧HTTP资源/ready/detached/共享Shell增强矩阵尚待按RPC适配。 |

这些 pending 不是要求本次启动 TERM-01—06。它们记录旧实现确有功能、现实现尚不等价的边界；若以后采用，必须按现 App 权威、资源身份和同一代前后端成对接入。尤其 ACK 不能只迁客户端或只迁服务端；旧 ready 不等于 tmux 自身已经挂接确认，旧 ACK 仅表示 xterm 已消费对应连接的字节。

## 6. Gemini：17 个未提交路径，暂缓与共享部分分开

沿用已明确的 BASE-08 决定：原生 Gemini 暂缓至独立协议整合，不启动、不丢弃 worktree 未跟踪实现。当前 `Protocol` 仍为 Anthropic Messages／OpenAI Completions／OpenAI Responses。旧适配器使用的 prepared request、估计、usage缺失补零与错误分类和当前不同，未来必须按当前同一请求准备/发送/估计、typed usage/errors重新接入；不能只复制 `gemini.rs` 后声称兼容。

| 旧路径 | Git | 去向 | 功能与当前证据 |
| --- | --- | --- | --- |
| `Cargo.lock` | `M` | equivalent / deferred | shared tool_schema所需schema依赖已在当前；Gemini特有接线暂缓，不整体回滚锁。 |
| `README.md` | `M` | equivalent / deferred | 模型endpoint覆盖说明已在当前；Gemini原生支持主张不采用，当前仍只列三协议。 |
| `crates/ash-app/src/models.rs` | `M` | equivalent / deferred | 当前Provider.endpoint/validate_url和URL回归保留通用部分；Protocol::Gemini注册暂缓。 |
| `crates/ash-core/src/tool.rs` | `M` | adopted | 当前canonical nullable工具schema不做provider降级；optional_tool_parameters_preserve_nullable_types_and_execution保留。 |
| `crates/ash-protocol/Cargo.toml` | `M` | adopted | schemars依赖用于当前tool_schema，通用职责已吸收，不代表Gemini可用。 |
| `crates/ash-protocol/src/anthropic.rs` | `M` | adopted | 当前tool_schema::parameters边界转换保留，不修改共享定义。 |
| `crates/ash-protocol/src/completions.rs` | `M` | adopted | 当前tool_schema::parameters保留通用转换。 |
| `crates/ash-protocol/src/lib.rs` | `M` | equivalent / deferred | 当前endpoint/auth/baseURL与canonical schema回归保留；Gemini enum/auth/path/decode/Sessionheader分支暂缓，prepared/估计契约已有后续不同实现。 |
| `crates/ash-protocol/src/model_config.rs` | `M` | deferred | Gemini contents/systemInstruction/system_instruction保护字段未加入三协议配置；随原生协议整合审查，当前配置有自己的output reserve规则。 |
| `crates/ash-protocol/src/responses.rs` | `M` | adopted | 当前tool_schema::parameters保留通用转换。 |
| `crates/ash-protocol/src/sse.rs` | `M` | deferred | 旧Gemini finish后usage专门case不在当前；需接当前typed usage/stream finalize，不直接复制旧补零契约。 |
| `crates/ash-web/src/settings.rs` | `M` | deferred | Gemini原生/v1beta模型发现/鉴权分支未整合；当前三协议发现不等价。 |
| `crates/ash-web/src/tests.rs` | `M` | equivalent / deferred | endpoint保存/URL拒错已由当前设置回归保留；Gemini模型列表fixture未整合。 |
| `web/src/components/settings-models.tsx` | `M` | adopted | 旧差异为通用Model endpoint字段/编辑器，当前modelDraft/ModelEditor保留并扩展。 |
| `web/src/settings-api.ts` | `M` | equivalent / deferred | 当前Model/ModelDraft.endpoint保留；Protocol类型无Gemini，新增协议选项暂缓。 |
| `crates/ash-protocol/src/gemini.rs` | `??` | deferred | 当前无文件；旧native streamGenerateContent、thoughtSignature/工具/图像实现全部保留旧树，未交付。 |
| `crates/ash-protocol/src/tool_schema.rs` | `??` | adopted | 与旧未跟踪文件逐字相同；共享schema适配已在当前，不能据此宣称Gemini已整合。 |

## 7. 目标树当前未提交路径归属

以下是本审计写入时的目标树快照，排除本文自身；主线程与其他子任务仍在实施，不冻结它们，也不把待完成文件当已验收。启动盘点时为43个路径，随后增加的并发路径在此注明。目标树HEAD已有DATA/MODEL/SDK/OPS/FILE等现实现；第4—6节逐功能引用这些实现，不将它们的祖先关系当吸收证明。

| 当前路径 | Git | 功能归属／证据解释 |
| --- | --- | --- |
| `COLLABORATION.md` | `M` | 程序协作／命名／推进／工作区授权契约；保留非模型宿主边界。 |
| `DESIGN.md` | `M` | Harness、来源确认、推进与已有Project工作区的现实现说明。 |
| `MIGRATING.md` | `M` | schema24显式离线引用迁移；原Bot异构20仍拒绝。 |
| `PROTOCOL.md` | `M` | 当前RPC v12契约及内部提取不扩协议的边界。 |
| `README.md` | `M` | 仅已交付SDK/Harness/程序协作/工作区范围，不宣称Git产品。 |
| `crates/ash-agent/src/capabilities.rs` | `M` | ASM06来源词汇声明与strict缺失校验；B-cap旧实现由当前泛化来源替代。 |
| `crates/ash-agent/src/engine.rs` | `M` | 初始SDK/Yield后续改动与并发attempts验收入口；本审计不重复Engine开发。 |
| `crates/ash-agent/src/skill.rs` | `M` | 并发实施的Skills变更；不把待完成编辑推断成已验证能力。 |
| `crates/ash-app/src/app.rs` | `M` | Harness定义和工作区两阶段公开创建。 |
| `crates/ash-app/src/bots.rs` | `M` | Bot ingress走共用progression；model意图与Bot注册边界保持。 |
| `crates/ash-app/src/collaboration.rs` | `M` | 词汇声明在App；子创建固定workspace与共用可信准入。 |
| `crates/ash-app/src/lib.rs` | `M` | Harness等公开导出。 |
| `crates/ash-app/src/operations.rs` | `M` | 可信Rust程序操作/OperationId及显式workspace预检与最终接纳。 |
| `crates/ash-app/src/runtime.rs` | `M` | 共用progression/准备命令/最终准入和Stop/暂停；不搬旧Web/工具控制权。 |
| `crates/ash-app/src/storage.rs` | `M` | schema24初始化/拒旧，创建固定workspace引用。 |
| `crates/ash-app/src/storage/bots.rs` | `M` | 完成/调度策略共用；原Bot持久权威保留。 |
| `crates/ash-app/src/storage/messages.rs` | `M` | Copy同事务复制workspace引用，原消息事实不重放。 |
| `crates/ash-app/src/storage/requests.rs` | `M` | 报告mode纯规则、child创建/operation receipt/workspace原子性。 |
| `crates/ash-app/src/tests.rs` | `M` | 现集成fixture适配，旧输入测试保留。 |
| `crates/ash-app/src/tests/bots.rs` | `M` | 三条迟到报告/Inject/父分支回归；不代替Bot新产品验收。 |
| `crates/ash-app/src/tests/operations.rs` | `M` | 宿主操作与实际子树/权限回归适配。 |
| `crates/ash-core/src/context.rs` | `M` | Extension默认tool_names声明，实际执行器仍只来自ToolContribution。 |
| `crates/ash-protocol/src/lib.rs` | `M` | 并发协议验收变更；现三协议，Gemini仍暂缓。 |
| `crates/ash-tools/src/bash.rs` | `M` | 并发输出截断清理；属于原shell语义，非Bot/终端分支整合证据。 |
| `crates/ash-tools/src/truncate.rs` | `M` | 并发截断状态低冗余清理和测试，非新环境/Git能力。 |
| `crates/ash-web/src/dto.rs` | `M` | 来源工具词汇/当前生成契约；内部Harness不暴露宿主授权给模型。 |
| `docs/agent-sdk-harness.md` | `M` | D02/D03/D05落实与D07/D10暂缓，目标不能反推交付。 |
| `docs/bots.md` | `M` | 当前Project协调Bot/原路由/停止与工作区边界，不称通用助手交付。 |
| `docs/compaction.md` | `M` | 冻结上下文/来源更新及SDK确认边界说明。 |
| `docs/context-updates.md` | `M` | 来源声明/工具实际快照/历史事实不授予执行器。 |
| `docs/iteration-baseline.md` | `M` | 历史和本轮验证分阶段记录；本审计不把其中通过数当本次运行。 |
| `docs/programmatic-collaboration.md` | `M` | 可信Session句柄、原子收据与workspace接纳。 |
| `todo.md` | `M` | 唯一任务状态由主线程维护；本审计未修改。 |
| `crates/ash-agent/src/engine/tests/attempts.rs` | `??` | 并发子任务独占Engine验收；仅登记路径，不读取未完成内容或宣称已通过。 |
| `crates/ash-agent/tests/tool_declarations.rs` | `??` | ASM06公开词汇回归入口；不以文件存在替代其执行证据。 |
| `crates/ash-app/examples/harness.rs` | `??` | 离线两个真实定义/工具组合，复用App/Runtime的公开示例。 |
| `crates/ash-app/src/harness.rs` | `??` | 默认/显式来源装配，共用执行准备路径。 |
| `crates/ash-app/src/progression.rs` | `??` | 纯输入意图/自动唤醒/完成暂停规则。 |
| `crates/ash-app/src/storage/workspaces.rs` | `??` | 持久固定引用与创建身份/replay元数据校验。 |
| `crates/ash-app/src/workspace.rs` | `??` | 解析固定目录身份，missing/symlink重定向失败不fallback。 |
| `crates/ash-app/tests/harness.rs` | `??` | 公开双定义、重开资源注入、缺工具终态、默认兼容及非阻塞准备。 |
| `crates/ash-app/tests/workspace_mcp.rs` | `??` | 真实stdio进程cwd、固定子继承、配置换代/同目录复用；不证明已执行远端RPC跨刷新。 |
| `crates/ash-app/tests/workspace_refresh.rs` | `??` | 两目录Rules旧批零effects、Skills旧句柄与正常边界刷新。 |
| `crates/ash-app/tests/workspaces.rs` | `??` | 归属/控制域/并行工具cwd、Copy/reopen、missing/symlink、Stop最终接纳。 |
| `docs/engine-verification.md` | `??` | 并发Engine验收记录；不将未完成结果纳入本审计通过声明。 |
| `docs/harness.md` | `??` | D02公开装配/strict资源快照保证与限制。 |
| `docs/progression.md` | `??` | D05控制权/报告事务和回归映射。 |
| `docs/workspaces.md` | `??` | D03已有Project保证、同项目假设审计、Git/生命周期未交付边界。 |
| `scripts/fixtures/workspaces-source-schema23.sql` | `??` | schema23冻结迁移源，临时fixture不是用户库。 |
| `scripts/migrate-schema24.py` | `??` | 离线preview/lock/private backup/transaction与引用回填；本次未执行。 |
| `scripts/test_migrate_schema24.py` | `??` | 目录引用回填/事实保持/坏shape/回滚/幂等测试入口。 |

## 8. 此审计的可用结论

- BASE-04 的旧输入条目已按机制映射至具体测试/迁移入口，真正未闭合的矩阵与真实平台边界保留在第3节；不能仅因盘点完成就关闭 CHECK-01/03/04/05。
- BASE-06 的D01—D11都有明确现状、依据和决策期限；D01—D06已有最小实现选择，D07/D10暂缓，D08/D09/D11等待真实消费者，不伪造“全部设计已实现”。
- BASE-07 的110＋38＋17旧树差异路径有完整去向，当前树并发修改也逐路径登记；没有遗漏旧终端三个独有提交或旧树untracked实现。范围是当前可见tracked/untracked差异，不含ignored资源和用户数据。
- BASE-09 的Bot旧功能已按采用/替代/不采用建立证据；终端的App管理权和命名方案明确保留，但ready/ACK/重连/增强及真实回归尚有pending。若验收要求采用全部旧终端功能，本文不能独自关闭该项；若任务只要求现功能盘点及去向，须明确记录这些pending，不改写为等价完成。

本次验证仅包含Git差异全集校对、文件内容/符号核对与本文路径覆盖检查；没有新增测试通过数。视觉、样式最终级联、DOM/焦点/选区与真实浏览器/触屏均未在本次验收。没有commit、checkout、安装依赖、旧树写入、服务切换、数据库导入或用户环境变更。

## 9. 本次盘点后的整合结果（同日后续，不覆盖原快照）

前述 pending 是盘点时的事实，不是永久结论。后续已完成通用 Bot schema25／RPC13 的配置、
自有位置和 grants、撤权准入、原路由及浏览器创建／编辑／深链验收；旧目录不迁移，异构旧库仍
不直接导入，无法表达的 Profile/system_prompt 明确拒绝。现版本不再只是项目协调型 Bot。

终端关键 ready／输出消费 ACK／有限重连／隐藏 detach 已在当前 App 所有权模型下迁入，
真实私有 tmux socket 回归验证 resize→ready、超过64KiB输出 ACK、Shell变量/进程跨detach保留
和显式 stop。旧树的搜索、重命名、字体/appearance及各类OSC等仍未采用／按需，未删旧实现。
这些是 BASE-09 对采用部分的补验，不意味着终端38路径全部等价吸收，TERM增强仍未勾选。

CHECK-01／02 新公开 winner 顺序／SQL批量读取，CHECK-03 三适配器五来源的真实数组role与
live/history同正文、CHECK-06 分支慢响应跨会话归属均有新增证据，见[输入验收](input-verification.md)。
旧模式迁移的新增多分支／空队列与回滚见[迁移验收](migration-verification.md)，完整当前版本链
须以其后独立公开测试结果为准，不从本静态盘点推导。所有执行结果按[迭代基线](iteration-baseline.md)
分阶段记录；当前 TODO 的勾选不改写前述原快照和未完成的真实平台边界。

### D08 后续落地补充（schema27／RPC14）

前表D08仍是静态盘点时的待定状态，不回写为当时已实现。此后首个消费者已明确为根Session
单目标，状态服务之外，普通非Bot根可显式arm进程内有限续跑：轮数/无进展/时长到限等待人工，
Active不授权、重启/Fork/Copy不恢复，Store原子typedGoal输入+认领，不留queued自动孤儿。
具体权限/人工优先/迟到回调和证据边界见[Goal](goals.md)，当前状态仍只由唯一TODO与迭代
记录维护。之后GOAL-10又补齐通用压缩候选重观察/结构化Goal重投影、摘要期间编辑/人工/限额/
失败/重开组合回归，不从旧摘要恢复授权。D09跨层成本账本、D11第二执行后端及Workflow/Git
仍未交付；不要把此补充当成旧树全部功能合并或全部设计决策关闭。
