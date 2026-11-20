# 装配、来源与资源生命周期验收映射

日期：2026-11-15。目标树：`.worktrees/harness-environment`。本次为静态审核，唯一新增本文；没有修改生产代码或其他文档，没有构建、运行测试、启动服务或访问用户数据。测试名均已核对当前源码；执行结果与审查结论分开记录，不建立第二份任务清单。

## 可关闭范围

| 项目 | 本次可支持的准确结论 | 不包含的承诺 |
| --- | --- | --- |
| ASM-05 | **当前内置来源及已有 Project 装配范围可关闭**：固定定义/活动目录不随设置热切；配置在后续执行或明确刷新边界生效；动态更新以确认事实追加，不重写冻结 system/历史 Context。 | 不验证任意第三方 Extension 是否诚实使用 PrepareContext；不表示 Git 受管环境的身份/代际已实现。 |
| ASM-07 | **当前 typed 来源协议范围可关闭**：来源 id/Section kind 归属检查、完整工具快照替换、稳定排序、Skill/执行器刷新、候选确认后安装；历史效果不重放，没有任意 JSON 效果解释器。 | 重复/空来源 id、重复 Section key 的精确table-driven回归已由主线程通过（来源模块6/6），不从源码推断实测。 |
| ASM-08 | **职责边界可关闭**：Extension 提供准备观察/工具资源，业务上下文可用 Section(source,key)；调度仍由 Runtime、事实仍由 Store/确认路径拥有。 | Goal 产品尚不存在；不声称实现/验证 Goal 生命周期或 Goal 自动推进。可信 Rust 插件不是沙箱。 |
| ASM-09 | **当前 MCP 连接/缓存与执行内派生状态范围可关闭**：缓存弱持有，目录/配置隔离，同配置并发复用，失败重配不破坏旧资源，旧快照持有到自身释放，最后句柄释放能结束真实服务且不误关其他连接。 | 不承诺任意注入插件的自定义共享状态隔离；不证明刷新时已执行的远端 RPC 跨刷新取消语义；不包含 Git 资源租约或进程被强杀后的外部资源回收。 |
| OPS-12 | **默认根/直属子及已有 Project 工作区范围可关闭**：依赖/provenance/共享目录不增加权限；模型和宿主共用关系校验，子不能创建孙子、兄弟不能互相投递，数量与 Profile 规则保持。 | 不开放深层拓扑，不预建深层报告/Copy/等待/取消/恢复设计，不将宿主 API 作为模型授权参数。 |
| COMPAT-08 | **仅后端/内存 SDK 观察边界有充分证据；整项暂不支持关闭**：观察有界、慢消费者不阻塞确认、取消/释放与执行句柄分离、临时撤销和确认事实分离。 | 浏览器重连/页面销毁不启动或恢复工作本轮未重验；不能用 mock、服务端命令阅读或历史记录替代当前浏览器端到端验收。 |

这里的“可关闭”是对任务中当前已有机制的范围审核，不表示本次独立重跑全部套件。ASM-05/07/08/09 不需要新增插件平台或 Goal 产品才可说明现有边界；未实现产品继续独立保留。COMPAT-08 的前端组合不能随这些内部项自动勾选。

## 1. 从准备观察到确认安装的稳定契约

| 边界 | 生产位置 | 证据与限制 |
| --- | --- | --- |
| 固定/动态来源共用观察入口 | `crates/ash-agent/src/agent.rs::sources`；`src/extension.rs::observe` | core/profile/environment 与注入来源统一观察；先观察完整候选，再比对已确认 effective context，不让来源自行消费差异。 |
| 来源必须唯一且非空 | `ash-agent/src/extension.rs:45` 的 source set；`:66` 的 contribution kind set | 空 id、重复 id 立即 Config；一个来源重复同 kind/Section(source,key) 立即 Config。该检查在准备函数内，不从历史标签授予来源身份。主线程新增 `extension::tests::duplicate_sources_and_duplicate_section_keys_cannot_overwrite_confirmed_facts` 逐项验证三类拒绝与原confirmed不变，来源模块6/6已通过。 |
| 来源不能写别人的类别/Section | `extension.rs::observe` 检查 `update.source() == extension.id()`；`ash-core/src/context.rs::ContextUpdate::{source,kind}` | `extension::tests::sources_cannot_contribute_another_sources_sections` 用 instructions 来源提交 McpCatalog，断言明确失败。不同自定义 Section key 可并存，但不能跨 source。 |
| core/profile 值冻结 | `extension.rs::observe` 的 core/profile 比较 | 新定义只可在后续执行 Start 经确认的新 baseline 切换，旧冻结事实不改；ModelRequest/显式ToolBatch typed 值不同时 Config。值相同则 pending 为空，不以今天 renderer 重写旧 record.text/model_text。`fixed_prompt_observations_preserve_frozen_rendering_when_typed_values_are_unchanged` 与新增 `engine/tests/definition.rs` 四项验证冻结/切换/拒绝确认边界。 |
| 未观察与撤销不同 | `ash-core/src/context.rs::{PrepareOutput,Extension::before_tools}`；`extension.rs::observe` | before_tools 返回 None＝无观察；tools None＝不改已有工具；Some(empty)＝撤销该来源执行器；完整 Section 观察中缺失旧 Section 生成撤销，不删除别人的贡献。 |
| 工具贡献归来源而不是按产品名特判 | `ash-agent/src/capabilities.rs::{refresh,profile_tools,policy}` | 工具快照以 source id 替换；跨来源重复实际工具名拒绝。`tool_names()` 只豁免合法未提供名称，不装执行器，不绕 strict Skill/模型调用选择。 |
| 候选与确认一起提交 | `ash-agent/src/engine.rs::{preparation,State::transition,confirm}` | 准备在 State clone 上进行，transition 校验 typed items；`committer.commit` 成功后才替换 `self.state`。失败不能安装新 Context/能力。 |
| 历史不是效果执行源 | `engine.rs::run_with_failure` 新建 Capabilities；`State::transition` 只处理本次提交 Parts；`ash-app/src/context.rs::load` 负责历史投影 | 历史 ToolOutput 可以保留为事实，但不扫描旧历史恢复 loaded_skills/执行器；上下文 catalog 不是权限或执行器注册表。 |

重要回归映射：

- `ash-agent/src/extension.rs::tests::every_request_observes_current_state_without_consuming_the_difference`：同一未确认观察重复读取不丢失差异；确认后才不再 pending，ToolBatch 无观察不触发来源 prepare。
- `ash-agent/src/engine.rs::tests::{rejected_commit_preserves_context_and_capabilities,invalid_candidates_never_reach_the_committer,rejected_context_commit_prevents_any_model_request_or_candidate_effect}`：失败候选不改已确认状态，不提前请求模型或执行候选效果。
- `engine.rs::tests::confirmed_typed_effects_enable_tools_without_inspecting_tool_names_or_arguments`：当前确认的 SkillLoaded 可启用工具；相同 catalog 交给新 Capabilities 不恢复上次加载，执行选择不从工具名/参数字符串猜测。
- `crates/ash-agent/tests/tool_declarations.rs::empty_contributions_withdraw_executors_without_reviving_them_from_loaded_skill_effects`：第一次工具真正执行且确认 SkillLoaded，撤销后第二次同名调用 unknown，计数恰好1、后续模型工具列表为空。不是仅检查 Arc 数或 catalog 文案。
- `tool_declarations.rs::{arbitrary_source_vocabulary_accepts_optional_names_without_creating_executors,collaboration_source_id_without_a_declaration_has_no_special_profile_privileges,vocabulary_is_inactive_until_the_source_contributes_tools,strict_profiles_still_reject_names_outside_the_declared_vocabulary,legacy_json_profiles_keep_old_missing_tool_selection_errors}`：来源声明、缺 executor、alias 无特殊权限与 legacy 兼容分开。

`ToolEffect` 当前为 typed `SkillLoaded`，`Capabilities::{requested_tools,find_loadable,apply_output}` 仍要求注册执行器和 strict 已选集合。`Section` 是模型上下文，不是 arbitrary JSON 效果执行器，也不提供 scheduler/Goal 状态 mutation 通道。

## 2. ASM-05／07：冻结事实、正常刷新点与目录一致

### 定义和活动环境

- `ash-app/src/harness.rs::Resources::{agent,prepare_execution}` 为每次执行解析固定 workspace、完整 Session.config、模型路由/预算；`PromptContext` 持有这次执行的目录，本地工具也由同一目录构造。来源得到借用 `PrepareContext::working_directory`，没有改变执行目录的返回字段。
- `ash-app/tests/harness.rs::{reopening_keeps_definition_snapshots_but_reinjects_current_runtime_resources,missing_reinjected_tools_fail_terminally_without_model_calls_or_input_replay}`：定义持久、执行资源重新注入，缺资源在模型IO前终态失败，随后补上不重放终态输入。
- `ash-app/src/tests.rs::saving_models_updates_the_live_catalog_and_preserves_an_active_execution`：设置保存不替换已运行的模型；同文件 `model_switch_back_keeps_existing_continuations_invalid_without_mutating_parts` 保留旧 Parts 不回写。
- `ash-app/tests/workspaces.rs::{resource_selection_preserves_ownership_topology_and_observation_scope,parallel_workspaces_use_one_directory_for_environment_tools_instructions_and_skills}`：两个独立绑定中 Environment、read/write/bash、AGENTS、同名 Skill 的路径/正文各自一致；产品归属和协作域不跟目录走。
- `workspaces.rs::{a_symlink_redirect_of_the_registered_workspace_is_rejected_without_following_another_project,losing_a_bound_directory_fails_preparation_without_model_calls_or_owner_fallback}`：后续执行中 missing/规范路径重定向明确失败，不把 fallback 到 owner 当兼容。它们不承诺活动执行期间对任意 OS 文件系统变更提供沙箱或inode租约。

### Rules、Skills、MCP 的刷新边界

| 来源 | 边界与快照规则 | 已核对测试 |
| --- | --- | --- |
| Instructions | 每次正常 prepare/before_tools 重读 global 与 cwd；不向子目录扩大发现范围。Rules 变化导致整批旧决策工具不执行，先确认更新后重新决策。 | `ash-agent/src/instructions.rs::tests::model_requests_observe_external_edits_and_removal`；`ash-app/src/tests/extensions.rs::{nested_rules_do_not_extend_the_working_directory_scope,changed_cwd_rules_require_a_new_decision_before_any_batch_effect,deleting_rules_revokes_their_context_once_and_stable_executions_do_not_append}`。 |
| Skills | 每个 scope 按目录保存快照；Start 重新发现，reload/相关设置增加 revision，下一正常边界观察。已在途批次持有的 loader 仍用原快照，下一模型请求看到新 catalog/执行器。 | `ash-app/src/extensions.rs::tests::{skill_snapshots_are_directory_local_and_refresh_observes_disabled_skills,profiles_select_skills_without_changing_shared_resources,scoped_extensions_share_invalidation_without_sharing_selection}`；`ash-app/tests/workspace_refresh.rs::skill_refresh_observes_each_bound_directory_at_the_next_normal_boundary`。 |
| MCP | 每个 scope 保存观察快照；匹配目录/完整配置的连接可共享，revision 后该 scope 下一正常边界换代，其他 scope 仍持旧连接直到自己刷新/结束。 | `extensions.rs::tests::{active_mcp_scopes_share_connections_across_unchanged_refreshes,changed_mcp_configuration_isolated_until_each_scope_refreshes,mcp_returns_its_snapshot_until_refresh_and_keeps_the_mcp_policy}`；`ash-app/tests/workspace_mcp.rs::active_workspace_mcp_refresh_preserves_inflight_handles_and_reuses_only_matching_resources`。 |

`workspace_refresh.rs::changing_one_workspaces_rules_blocks_its_entire_old_batch_without_affecting_the_other` 在两个首模型请求都已经记录、尚未返回工具前修改 first AGENTS，释放 gate 后确认 first 两个旧 write/bash 均报 “Not executed: instructions changed”、两个文件不存在、新决定写成功；second 两个工具真实成功。`drain` 和明确终态使零 effects 断言不只是瞬时采样。

Skill 刷新用例在同样门闩边界修改同名 Skill 并 reload；两次 loader 返回分别旧/新正文，目录始终属于本 scope，另一目录保持原正文。**不应声称 reload 会追溯重写已在途工具调用或冻结 system。**

### 历史/冻结 system 和执行器排序

- `ash-app/src/tests/prompt.rs::rejected_tool_batches_keep_the_system_fixed_and_reset_continuations_after_restart`：实际模型请求横跨旧规则/新规则、后续执行与重开；system 字节始终等于初始含旧 Rules/ActiveSkill 的值，新规则只在 context updates 中。旧 continuation 不复活。
- `ash-agent/src/engine.rs::tests::chronological_update_preserves_confirmed_baseline`：提交动态更新后 baseline 保留初始值；`ash-app/src/tests/extensions.rs::compaction_reload_fork_and_copy_preserve_context_facts_and_revocation` 核对压缩/加载/Copy/Fork/重开中原事实和撤销，不用今天文件重建历史。
- `ash-agent/src/capabilities.rs::tests::{source_refresh_replaces_executors_and_revokes_tools_without_reordering_survivors,loaded_skill_tools_follow_current_source_availability_and_implementations,refreshing_loaded_and_active_skills_preserves_tool_definition_order}`：旧顺序幸存者稳定，执行器可替换，撤销后 loaded Skill 不保活无来源工具，恢复仅使用当前真实执行器。
- `ash-agent/src/engine.rs::tests::mcp_refresh_replaces_executor_without_changing_tool_prefix_or_continuations`、`ash-app/src/tests/extensions.rs::stable_tools_preserve_continuations_across_executions_and_restart_but_revocation_invalidates`：仅实现替换不重排定义；工具集合真正撤销时 continuation 失效，不修改历史 Provider Parts。

## 3. ASM-08：观察不是调度授权

`ash-core/src/context.rs::{PrepareContext,PrepareOutput,Extension}` 只暴露身份/目录/取消/准备边界输入，以及 typed ContextUpdate/ToolContribution 输出。Section(source,key) 已有实现和归属校验，不需要为了下一种业务消息再增加核心产品 enum。

`ash-agent/src/engine.rs::preparation` 观察来源、校验并提交候选；它不创建 Session、不消费 App 队列、不改 Scheduler。App 的 `runtime.rs::request_progression`、`progression.rs` 和 Store 的 claim/finish 继续独占启动授权和持久事实；`ash-app/src/harness.rs` 只是决定注入来源/工具，没有第二执行循环。Rules/Skills/MCP 的上下文更新不能替代 Resume 或解除 Stop/重启暂停。

Goal 当前未实施；能够审核的是“当前 Extension 接口/内置实现没有 Goal 生命周期写入口，且不用 Section 文本推断许可”，不是“Goal 功能验收完成”。可信 Rust 注入者能捕获自己持有的 App/网络句柄，因此这不是进程内安全隔离；应按来源职责使用已有可信操作，不声称类型接口能约束任意恶意 Rust 插件。

## 4. ASM-09：资源所有权与真实关闭证据

### 所有权链

- `ash-app/src/project.rs::McpResources`：共享表保存 `Arc<Mutex<Weak<McpManager>>>`，键序列化规范目录输入与完整服务器配置（包括 env）；同键初始化串行，失败不替换其他键。`clear` 清缓存索引，不强制销毁仍被执行持有的连接；`prune` 移除无活跃 manager 的槽。
- `ash-app/src/extensions.rs::{McpSnapshot,Mcp::with_profile,Drop for Mcp}`：每执行 scope 独立目录/revision 快照，快照持强 manager，scope 结束清除快照；不同 Profile 共享资源缓存而不是可变选择状态。
- `ash-agent/src/mcp.rs::{McpManager,McpConnection,McpToolAdapter}`：manager/工具适配器共享连接；工具强引用连接，连接持 RunningService。结束一个 manager 不破坏仍活着的工具；最后真实持有者释放才关闭服务。
- `ash-agent/src/engine.rs::run_with_failure` 新建每执行 State/Capabilities/ModelContext；共享 Agent/Harness Arc 不共享 loaded_skills 或 ModelContext。来源自身的可变缓存仍须按 PrepareContext 身份分区。

### 证据矩阵

| 验收点 | 测试 | 实际断言能力 |
| --- | --- | --- |
| 目录/配置键和失败隔离 | `ash-app/src/project.rs::tests::connections_remain_shared_across_directories_and_failed_reconfiguration` | 不同目录不同 manager，同目录同配置复用；坏配置失败后原配置仍取原 manager，另一目录不变；clear 后新请求换代。该层使用空服务器验证缓存机制，不伪称真实网络服务。 |
| 缓存不保活/并发只创建一份 | 同模块 `dropped_managers_are_not_kept_by_the_cache`、`concurrent_requests_reuse_one_manager_for_the_same_configuration` | 弱引用升级失败证明缓存不拥有 manager；并发同键同 manager。真实 service 关闭另由下行证明。 |
| scope 快照和无效配置 | `ash-app/src/extensions.rs::tests::{mcp_returns_its_snapshot_until_refresh_and_keeps_the_mcp_policy,changed_mcp_configuration_isolated_until_each_scope_refreshes}` | 未 refresh 仍读旧快照；refresh 后观察坏配置报错，修复后可重新准备；一个scope刷新不替换另一个scope持有物。 |
| 未变化配置不重启，撤销/完成释放 | 同模块 `active_mcp_scopes_share_connections_across_unchanged_refreshes`、`revoked_mcp_configuration_releases_its_manager`、`finished_mcp_scopes_release_connections_while_resources_remain_alive` | 真实stdio fixture启动次数、manager身份、弱引用生命周期；保持上层资源活着不延长已结束scope连接。 |
| 两目录＋同目录两个scope真实刷新 | `ash-app/tests/workspace_mcp.rs::active_workspace_mcp_refresh_preserves_inflight_handles_and_reuses_only_matching_resources` | 三执行、两个目录，真实stdio进程记录cwd/token/PID和calls；旧handle仍可调、新配置各目录仅创建一次，另一个同目录scope复用已换代连接。 |
| **最后工具引用实际关闭service** | `ash-agent/src/mcp.rs::tests::the_last_tool_handle_closes_its_mcp_connection_without_closing_other_runs` | 两个真实in-process duplex MCP server。drop首manager后工具仍可调用；drop其工具后弱引用失效，并timeout内await首server JoinHandle正常完成。另server仍未结束且真实调用成功；释放另工具/manager后再await其server结束。**不是仅Arc计数或sleep判断。** |
| 跨执行能力不共享 | `engine.rs::tests::confirmed_typed_effects_enable_tools_without_inspecting_tool_names_or_arguments`；`ash-app/tests/harness.rs::two_definitions_share_one_host_and_preserve_typed_tool_and_context_facts` | 新 Capabilities 不继承旧加载状态；同宿主两个定义各自真实工具往返与typed Context/工具事实分开。 |

最新“最后工具引用”用例的 **1/1 通过来自主线程反馈**，本次已检查实现与断言但未独立运行。其他测试的本轮执行结果由主线程集成记录维护，本文不另报通过总数。

刷新用例的旧 gate 卡在模型返回 mcp_call 之前，所以“inflight”是**模型在途、旧快照/handle仍被该执行持有**；它不测远端RPC已经处理请求时刷新或取消。当前结论足以说明资源持有/换代/最后引用关闭，不放大为任意网络中断保证。

## 5. OPS-12：关系不随任务/工作区扩权

生产约束集中在 `ash-app/src/collaboration.rs::{collaboration_create,collaboration_deliver,authorize_relation}`、`src/operations.rs::{validate_invocation,prepare_workspace,authorize_interrupt}` 和 Store创建事务：

- create 只允许根调用者，默认树总量仍200；新子保留 caller.project_id/root_id，创建workspace引用不是改变产品归属或权限关系。
- Followup 只根→直属子；Inject 可沿明确父子关系，兄弟/无关 Session 不因同目录、同request或历史provenance互相授权。Interrupt 仍只根→直属子；Tool invocation还须当前活动执行/Part，Host source须真实归属消息。
- 宿主请求关联和 workspace选择不绕上述限制；两阶段目录预检结束后最终接纳再重验身份/暂停/Stop。已接受的旧操作回放不是新工作授权。

已核对测试：

| 场景 | 证据 |
| --- | --- |
| provenance不能借用，无关Session无权限；子不能创建孙子/Followup父；允许向父Inject进度 | `ash-app/src/tests/operations.rs::host_sources_and_relationships_do_not_grant_tool_or_unrelated_session_permissions`。 |
| 当前树总量/空职责名限制 | 同模块 `program_creation_preserves_the_existing_root_tree_limit`，以临时SQL fixture补齐现有树，再经公开host.create验证Overloaded；不是新深层拓扑API。 |
| request关联不能伪造、保留原route | 同模块 `bot_host_tasks_require_an_accepted_original_request_and_preserve_its_route`。 |
| 不同workspace依然同产品/父子控制域，兄弟/同目录陌生者不能Inject | `ash-app/tests/workspaces.rs::resource_selection_preserves_ownership_topology_and_observation_scope`。 |
| 模型创建的子继承固定workspace且不开放子spawn | `ash-app/tests/workspace_mcp.rs::model_spawn_inherits_the_fixed_workspace_without_changing_product_or_authority`。 |
| Stop/Delete按root而不是共享目录，保留用户文件/无关执行 | `ash-app/tests/workspaces.rs::stop_and_delete_follow_roots_not_shared_resource_projects_and_preserve_user_files`。 |
| 目录预检期间Stop不能迟到创建 | `ash-app/tests/workspaces.rs::a_stop_during_explicit_child_workspace_preflight_prevents_late_acceptance`；释放门闩后Busy、零新模型调用；显式Resume后同OperationId才可接纳。 |

这些证据支持“默认不扩权”，不是支持任意深度拓扑。若未来开放深层，报告/Copy/等待/取消/恢复须在真实消费者阶段重新设计；本轮不激活。

## 6. COMPAT-08：观察证据与未重验的前端边界

`ash-app/src/observation.rs::Watcher::new` 使用128项有界队列及64MiB字节预算；慢观察者可被关闭，不让确认等待观察消费。`Observer::recv` 独立投影Closed；`App::{unsubscribe,release_observer}` 只释放观察，Runtime相应命令不授予Scheduler许可。SDK Observer是watch最新快照，RunHandle才拥有取消/宿主生命周期控制。

| 已有后端/SDK保证 | 已核对回归 |
| --- | --- |
| 慢观察不阻塞执行或丢完整确认结果 | `ash-app/src/tests.rs::an_overloaded_observer_closes_without_blocking_execution`：40轮真实执行后观察Closed(Overloaded)，已确认usage仍完整；`ash-agent/tests/memory.rs::slow_observer_keeps_bounded_preview_but_result_keeps_full_confirmed_text`：慢watch不丢84000字节最终确认正文。 |
| 临时预览有界/撤销不伪造确认 | `memory.rs::temporary_text_preview_is_utf8_bounded_and_never_confirmed`；`non_retryable_failure_revokes_observed_partial_text_before_observer_ends`：确认事实不含失败半段，末快照临时为空且usage保留；`ash-app/src/observation.rs::tests::removal_revokes_a_temporary_identity_before_its_position_is_reused`。 |
| 观察释放与执行取消分开 | `memory.rs::dropping_run_handle_cancels_but_dropping_observer_does_not`；`cancel_drops_pending_model_and_releases_model_permit`；`cancel_waits_for_tool_cleanup_and_keeps_confirmed_cancelled_tool_fact`；`closing_host_ends_pending_execution_with_typed_host_failure`。取消模型/工具、关闭宿主、丢弃观察并非同一操作。 |
| 查询/重开不能自动授权 | `ash-app/tests/workspaces.rs::reopening_with_a_missing_workspace_preserves_history_and_requires_a_new_execution_after_repair`；`ash-app/src/tests/bots.rs::failed_bot_keeps_a_late_child_report_paused_through_queries_until_enabled`。包含drain后计数/排队输入/暂停断言，不仅瞬时采样。 |

**仍缺本轮直接实证：**浏览器断线重连、页面销毁/订阅释放与有待处理输入/部分预览的完整组合，没有在此次只读审核重跑。SDK的drop Observer不取消不是浏览器关闭应取消Session的规则；服务端释放观察亦不应被误写成Resume。真实浏览器DOM、选区、草稿、焦点、阅读锚点与订阅重新建立的行为不能由上述Rust测试推出。保留COMPAT-08整项未关闭，前端验收与旧历史通过记录分别说明。

## 审核结束

本文给的是当前实现/测试映射和精确可关闭范围，无生产修复、新插件、Goal产品、深拓扑或浏览器完成声明。来源唯一性精确回归后续已通过；活跃远端RPC跨刷新和完整浏览器重连/销毁等未覆盖边界已显式区分，不藏在“全部通过”里。完成本文后停止编辑；最终集成测试结果由主线程汇总。
