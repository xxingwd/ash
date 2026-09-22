# Ash 架构重构清单（ds-todo）

> 来源：2026-09-22 新一轮（4 个探索子代理并行精读 + 主审逐条复核关键论断）。
> 基线：工作区当前状态（含未提交改动），全仓 **33,272 行 = 生产 ≈14.4k / 测试 ≈18.9k**
> （口径：`#[cfg(test)]` 与 `tests.rs` 边界；ash-tui 4,877/8,255、ash-agent 2,523/4,344、
> ash-collab 1,632/1,166、ash-protocol 1,605/1,427、ash-tools 1,563/2,832、ash-core 1,249/386、ash-cli 940/473）。
> `cargo clippy --workspace --all-targets` 当前零警告；所有 crate 生产代码仅 1 处 `expect` + 6 处裸索引
> （全在 ash-collab，见 A-安全 0），无其他 `unwrap/expect/panic!`。
> 旧 `todo.md`（9-20 轮）已完成项不再重复；未完成项已按当前代码复核并并入本文（末尾有映射）。
> 目标口径：**保持功能、交互、协议与持久化行为不变**。任何模型可见输出、终端观感、能力增删都归 B 档，需单独批准。
> 标记：✅ = 主审已读码核实；⚠️ = 子代理估算/结构观察，动工前需复核。

## 0. 结论

1. **不存在「一个重构砍掉一半代码」的机会。** A 档（行为不变）可落地的生产代码净减合计约
   **−900 ~ −1,350 行**（14.4k 的 6%~9%），另可瘦身测试代码 **−400 ~ −500 行**；B 档（需批准的能力删除/展示降级）
   最多再减 **−400 ~ −500 生产行**。
2. **减量最大的四条**：ash-agent 未接线 API 删除（A1，−120~−130，零风险）、jsonl 读取面单遍 fold
   （A2，−120~−180，需先补腐坏矩阵）、viewport 六分区数组化（A3，−55~−85）、LiveBlock 谓词/渲染收敛（A4，−75~−110）。
3. **收益重点不是行数，而是「同一事实只有一份真相」**：jsonl 读取面 6 套读取器、viewport 分区清单写 4 遍、
   LiveBlock 6 个手写 kind 白名单、collab `save` 的 Published 双策略、protocol 三适配器 envelope 同构——
   这些是下一轮 bug 的主要温床。
4. 唯一需要立即处理的安全性问题是 collab 的 5 处裸索引/`expect`（panic 发生在 spawned task 中会被静默吞掉，
   表现为子代理事件永久丢失），行数收益近 0，但建议优先。

## 1. A 档：无交互、无模型可见变化，可直接做

按「净减行数 × 简化程度 / 风险」排序。

### A1. 删除 ash-agent 未接线的公面 API：−120 ~ −130 生产 / −12 ~ −14 测试 ✅

- 证据（全仓 grep `refs=1`，仅定义处）：`ash-agent/src/agent.rs:235` `with_tool_timeout`、
  `:241` `with_tools`、`:252` `pushing_tools`（仅自身测试调用）；`runtime.rs:119` `session_tree`、
  `:134` `delete_session_tree`；`jsonl.rs:482` `tree`、`:490-537` `delete_tree`（唯一测试引用 `jsonl.rs:1212` 一行断言）；
  `lib.rs:23` `skill_tool` re-export。
- 实质：会话删除链（Runtime → store → 无 UI 消费者）已实现却不接线；`Agent` 有 6 个工具变更入口，
  读者无法判断哪个是正统。
- 形态：纯删除；`delete_tree` 的加锁 + 目录同步语义若将来接线，可从 git 取回。
- 风险/验证：极低。`cargo test --workspace` + clippy 即可；需确认 `jsonl.rs:1212` 所在用例的清理意图另有表达。
- 唯一待确认：如果这些是给外部 embedder 预留的公开 API，需一句确认（仓内零消费者）。

### A2. jsonl 读取面 6 套读取器合并为单遍 fold + 投影：−120 ~ −180 生产（中高风险）✅机制

- 证据：`jsonl.rs` 读取面约 481 行——`receipt_recorded:361`、`open:399`、`summaries:539`、`read_init:866`、
  `read_name:899`、`RecordValidator:621`、`replay_file:693`、`scan_file:769`；`open()` 先 `scan_file` 再
  `replay_file`，**同一批行 decode 两遍**（`replay_file:697` 调用 `scan_file`），且 `replay_file:710-745` 重复实现了
  `RecordValidator` 已有的三条腐坏检查——哪遍先到决定报什么错，两遍判定并不等价；
  `list_roots` 对每个会话开两次文件扫两遍；`open()` 截断修复另写一条写入路径（`:424-452`），绕过 writer 的 `failed` 簿记。
- 实质：同一份事实（Init/Title/Definition/checkpoint 边界/统计/腐坏分类/截断长度）由 6 个读取器各自维护状态。
- 形态：单次顺序 fold 产出 `{init, name, definition, conversation, valid_len, last_boundary, archived_stats}`，
  `Record` 只枚举一次；receipt 扫描与列表投影改为同一读取器的模式（`Projection::{Full, Summary, Receipts(ids)}`）。
- **前置（硬性）**：先补腐坏矩阵——缺 `turn end without start`、`Init` 出现在首行之后、title 为空、身份不匹配、
  **列表中段坏记录仍可列出**（今天 `read_name` 用 `if let Ok` 跳过不可解析行，合并后不得变严）。
  截断边界语义（完整前缀 ∩ 开放 turn 起点）与错误文案必须由测试逐字锁定。
- 内存权衡：单遍峰值 = 「最后一个 checkpoint 之前的全部 turn」；若文件末尾只有一个 checkpoint 会短暂持有整段历史
  （旧清单 A10 复核结论成立）。若必须保持现状峰值，退化为「元数据投影一遍 + 尾段完整 decode」，收益降到 −60 ~ −100。
- 风险/验证：中高，分批合入：(a) `read_name` 并入 `read_init`（−25，低风险）；(b) `RecordValidator` 溶解进单遍；
  (c) 单遍 replay + 投影模式。测试：`complete_invalid_record_is_corrupt`、`incomplete_tail_is_truncated_on_open`、
  `open_turn_is_discarded_and_truncated_on_open`、`duplicate_turn_id_is_corrupt`、`checkpoint_inside_open_turn_is_corrupt`。

### A3. viewport 六分区「4 处平行清单 + 2 个六字段结构体」数组化：−55 ~ −85 生产 ✅

- 证据：`ash-tui/src/viewport.rs:270-313`（`ScreenRows`/`ScreenAreas`/`ScreenPart`/`SHRINK_ORDER`/`REMOVE_ORDER`）、
  `:315-338`（`rows_mut` 6 臂 match + shrink/remove）、`:358-378`（`screen_height` 手工 5 元组）、
  `:380-429`（`layout_screen` 再列一遍 5 元组 + 6 臂赋值 match）；`prompt_window:436` 与 `menu_window:908`
  是同一窗口算法（`start` 计算逐字相同，仅返回类型不同）。
- 形态：`#[repr(usize)] enum ScreenPart` + `ScreenRows([u16; N])` / `ScreenAreas([Rect; N])` +
  单一 `const PARTS: [(ScreenPart, Policy); N]` 迭代；两个 window 合并为一个 `visible_window(total, cursor, max_visible)`。
- 风险/验证：低。安全网：`screen_layout_handles_saturated_transcript_heights`、
  `screen_layout_keeps_the_composer_in_a_one_row_terminal`、`places_status_composer_and_status_after_short_content`。

### A4. LiveBlock 收敛三件套：−75 ~ −110 生产 ✅a/✅b/⚠️c

- **a) 6 个手写 kind 白名单谓词 → 2 个穷尽 match**（−30~−40）：`live_block.rs:135/145/162/172/252/283` 的
  `is_streaming_assistant`/`is_running_reasoning`/`is_running_tool`/`is_running`/`is_streamed_for_turn`/
  `is_unfinished_response_for_turn` 全是独立白名单，新增 kind 不会被编译器提醒，取消/结算时旧块会漏清。（✅a）
  改 `impl LiveBlockKind { fn is_live(&self); fn is_streamed(&self) }` 各一个穷尽 match，谓词塌缩为 `belongs_to_turn && kind.is_streamed()`。
- **b) 删除不可达分支**（−30~−45，其中 −18 是确定性死代码）✅：`render_uncached:388` 的
  `Reasoning { Running }` 臂 `:414-427`（18 行）在生产中不可达——唯一生产调用点 `:370` 的 else 分支恰恰排除了
  Running reasoning（已被 `source` 匹配捕获），该臂只由测试 `:1312` 直接调用保活；顺带 `StreamingMarkdownCache::default() + update + render_running_reasoning`
  在 `:348-357` 与 `:418-427` 重复一份。
- **c) reasoning 两套渲染器收敛**（⚠️ 估算 −15~−25，非 −25~−35）：`render_running_reasoning:464-494` 与
  `render_thought:496-551` 共享样式、尾部空行裁剪与 Buffer 填充骨架，但 header（`Thinking (Xs)` vs
  `Thought for Xs` / `Thought for Xs — expanded`）、正文来源（增量 cache vs 全量 markdown）与缩进方式
  （`render_markdown_lines` 的 bullet 前缀 vs 手工 `"  "` 缩进）都不同；可共享的只有
  `reasoning_buffer(header, body, style, width)` 一层装配。收益比子代理估计低，属可选。
  **红线：header 文案与折叠行数（running 显示 `Thinking (Xs)` + ≤5 行；finished collapsed 单行）必须逐字不变**，
  否则升级为 B 档。
- 风险/验证：中低。用例：`cancellation_keeps_finalized_text_until_the_turn_settles`、
  `cancellation_removes_a_running_tool_until_it_has_a_result`、`completed_thoughts_render_as_a_single_summary_line`、
  `expanded_thoughts_reveal_the_full_reasoning_text`、`streaming_markdown_matches_full_render_after_each_append`；
  另跑 ignored benchmark `benchmark_streaming_markdown`（release）确认无性能回退。

### A5. 三个协议适配器共享请求 envelope：−40 ~ −60 生产（中风险）✅结构

- 证据：`responses.rs:13-55`、`anthropic.rs:26-74`、`completions.rs:13-56` 三段 `build_request` 逐段同构
  （summary 消息 → `context_turns/push_step` → tools → `json!({model, stream:true})` + system/max_tokens 条件装配）；
  可共享的是 **envelope**，不可共享的是 item 形状。
- 形态：`trait Envelope { fn input_message/…; fn step(&mut Vec<Value>, &Step); fn tool(..); fn finish_system(..) }`
  + 一个泛型 `build_request<E: Envelope>`，三个模块各留 `impl`；对外签名不变。
- 红线：**不得引入第二套统一 message DTO/IR**（DESIGN.md 明确反对）。
- 前置：先把三个 `build_request` 的完整输出固化为 `insta` JSON 快照（现有单测只断言部分下标，顺序漂移会漏网），
  重构后逐字节相等。

### A6. `BlockStore` 用两个 `Vec` 取代 `committed_len` 手工簿记：−35 ~ −45 生产 ✅

- 证据：`ash-tui/src/inline.rs:63-144`（77 行 impl）：`remove_turn:116-121` 先数再 `retain` 再回减；
  `take_pending/take_committed/restore_committed:124-142` 的 `split_off`/`append` 舞蹈；外部 `:590` 直接
  `state.blocks.blocks.extend(pending)`；`pending_position` 返回相对下标，调用方要自己加偏移。
- 形态：`struct BlockStore { committed: Vec<LiveBlock>, pending: Vec<LiveBlock> }`：
  `commit_pending()` = `committed.append(&mut pending)`，`take_*`/`restore_*` 退化为 `mem::take`/赋值，
  `remove_turn` 两行 `retain`。
- 风险/验证：低。`block_store_rebuild_success_preserves_pending_suffix`、
  `block_store_removes_a_turn_from_committed_and_pending_blocks`、app.rs 的 commit/discard/rebuild 用例。

### A7. markdown 表格事件处理与主循环的重复臂统一：−35 ~ −45 生产（中风险）✅

- 证据：`markdown.rs:403-488` `handle_table_event` 与 `:625-758` `run` 重复 Emphasis/Strong/Strikethrough、
  Link、Code 三组臂；文本落点分两套（`push_table_text:369` vs `push_text:256`）。
- 形态：`self.table.is_some()` 决定落点，单一 `push_inline_text`；其余事件走共享臂；
  `let Some(table) = self.table.as_mut() else { return false }` 消掉 6 处重复 `if let Some`。
- 前置：表格行为现无快照，先补逐行文本断言（`renders_simple_tables`、`tables_honor_column_alignment`、
  `table_cells_keep_inline_style_and_text_adjacency`、`narrow_tables_stay_within_the_content_width` 已有）。

### A8. `tool_display` 三份平行 match → 单张规格表：−30 ~ −45 生产 ✅

- 证据：`tool_display.rs:9-43` `ToolKind`（13 变体 + `from_name`）、`:90-113` `tool_display_for`、
  `:115-123` `tool_display_for_result`（Bash 臂与兜底臂返回同一值，纯冗余）、`:152-169` `tool_detail` 再 match 一遍。
- 形态：`struct ToolSpec { display, error_display: Option<..>, detail: DetailArg }` + `const TOOLS` 数据表 +
  单次 `extract`；删除 `ToolKind`/`from_name`。新增工具 = 加一行。
- 风险/验证：低。策略测试已锁定（含 `tool_display_for_result("bash", true)` 保持 Bash 渲染）。

### A9. collab 4 个工具构造脚手架收口：−30 ~ −45 生产 ✅

- 证据：`control.rs:243-320` 四个工具各写一遍 `self.downgrade() + weak.clone() + upgrade()? + ToolTimeout::Disabled + encode(...)`
  12-15 行模板；`ReceiveTool:865-895` 除 `committed` 外是纯转发。
- 形态：一个私有 `weak_json_tool<A>(...)` 构造器收口「weak → upgrade → execute → encode」；
  `names::*Args → api::*Args` 的字段改名与 `ReceiveTool::committed` 的二次解析必须保留（receipt 边界，非冗余）。
- 红线：四个工具的 `parameters_schema`、description 必须逐字节不变（`agent_schema_rejects_old_names_and_invalid_profiles` 等锁定）。
- 待验证：`define_tool_with_timeout` 的泛型边界（子代理未编译验证）。

### A10. agent engine/session 收敛：−50 ~ −70 生产 ✅

- 证据/形态：
  1. `engine.rs:365-384`（`commit_without_tools` 的 Text/Thought/ToolCall 投影）与 `:418-452`（`execute_tools` 同一映射第二遍，
     且先 clone 出 `(id,name,arguments)` 再 `into_iter` 重建）→ `impl ContentBlock { fn into_item(self) -> Option<Item> }`（−30~−40）；
  2. `ResponseAccumulator::finish/cancelled/failed`（`:707-741`）三个逐字同构 → `into_response(self, Outcome)`（含在上面估算内）；
  3. compaction 接受策略在 `engine.rs:286-318` 与 `session.rs:699-731` 各写一遍，且 `session.rs:706,722` 两次重建整段
     system prompt（含 AGENTS.md 正文）→ 单一 `plan_compaction(...)`，engine 传 current input/steps + 整请求 tokens，
     session 传 `None` + 历史 tokens；`system_prompt()`/`tool_definitions()` 各取一次（−20~−30）。
- 风险/验证：低-中（`Context` 事件去重语义保持）。用例：`truncated_response_drops_tools_but_keeps_reported_usage`、
  `bounds_parallel_tool_execution_without_reordering_results`、`context_is_published_for_each_model_request`、
  `cancellation_during_automatic_compaction_is_not_a_failure`、`compact_request_has_only_the_fixed_prompt`。

### A11. ash-tools 遍历骨架与文件操作前奏收口：−45 ~ −65 生产 ✅

- 证据：
  - glob/grep 共享 `OverrideBuilder + file_walker + ensure_running + is_file` 骨架：`glob.rs:80-99`、`grep.rs:165-207`，
    `grep.rs:230-241` `file_matches` 第三次构造 matcher（root=parent，与目录分支 root=搜索根是**真实语义差异**，不能"统一"）。
  - `read.rs:157-175`、`edit.rs:59-77`、`write.rs:54-67` 重复「克隆参数 → ensure_running → workspace.path →
    run_tool_blocking → 闭包内 ensure_running → OpenOptions → open」；`run_tool_blocking:262-274` 自身第一步已是
    `ensure_running`，read/edit/write/glob 在进入前后各再调一次（单次调用最多 3 次）。
- 形态：`path.rs` 暴露 `pattern_matcher(root, pattern)` 与 `walk_files(...)`（错误前缀作为参数）；
  `WorkspacePath` 增 `open_read`/`run_file_op` 收口一次 `ensure_running` + `spawn_blocking`。
- 红线：三处错误前缀（`cannot read file` / `cannot open file` / `cannot write file`）逐字保留；
  root 语义、`follow_links(false)`、取消必须在打开文件前生效（`cancelled_read_does_not_open_the_file`）；
  `edit` 的 permissions 必须仍在读内容前取得。

### A12. collab `save`/`publish` 的 Published 双策略收口：−25 ~ −35 生产 ✅

- 证据：`store.rs:10-22` `save` 把 `SaveError::Published` 吞成 `Ok(())` 并置 `closing=true`；
  `control.rs:108-119` `create_inner` 绕过 `save` 用 `store::publish` 对同一事件做另一套处置；
  5 处调用点的「失败回滚」（`control.rs:451,495,523,636,748`）对 Published 分支是死代码，但读代码看不出来。
- 形态：显式 `enum Saved { Durable, PublishedUnsynced(..) }` + 两个收口函数
  （`save_or_pause` 供 message/start/finish/settle/received；`save_or_report_retained` 保留 create 的模型可见文案）。
- 红线：**rename 成功后绝不回滚内存**；`closing=true` 仍由 store 层设置；两条 Published 文案逐字保留。
  用例：`published_creation_sync_failure_retains_recoverable_agent_and_pauses_submission`、
  `published_replacement_is_not_rolled_back_and_pauses_new_work`。

### A13. TUI app.rs 菜单键处理与事件作用域收敛：−45 ~ −75 生产 ⚠️机制已核实

- 证据：`app.rs:851-884` 与 `:886-919` 是 34 行 × 2 近逐字克隆（只差取项字段、BackgroundAction、UiCommand）；
  `picker_key_action:921-947` 与 `handle_completion_key:959-990` 各自实现 Esc/Up/Down/Ctrl+p/n；
  `menu.rs:119-124` `close_sessions` 唯一调用者是被克隆段，而 `close_picker` 已覆盖 Sessions → 可删；
  `update_session:604-727` 8 个臂重复 `accepts_live_event` 守卫 + 11 变体兜底臂；`ash-core/src/event.rs` 没有
  `SessionEvent::turn_id()`，导致 `app.rs:369-394`、`modes.rs:430-442`、`session.rs:516-570` 各自维护变体清单。
- 形态：`enum MenuNav` + 单一键位映射 + `handle_picker_key<T,A>`；`SessionEvent::turn_id() -> Option<TurnId>`
  收口作用域判断后删兜底臂（主收益是穷尽性，新增事件不再被静默丢弃）。
- 前置：逐个变体补「作用域外必须无副作用」的表驱动测试。
- 风险：低-中；`PickerAction::Confirm` 顺带改 `items().get(index)` 消除索引 panic 面。

### A14. ash-cli 事件收尾与 fork/undo 元组收敛：−20 ~ −35 生产 ✅

- 证据：`modes.rs:487-500` 同一事件先 `matches!` 再 match 两遍；`fork_session` 用 4 元组携带 3 条文案，
  两分支后续处理完全相同（`:880-905`）。
- 形态：`fn finished_turn(&SessionEvent) -> Option<TurnId>`（Finished/Discarded 单点）；
  `enum HistoryChange { LastTurn, At(TurnId) }` 携带 `missing/failure/restore_failure` 文案。
- 红线：TUI 用户可见文案逐字保留；`cancel_active` 仍只取消队首；Discarded 必须出队。

### A15. 其余低风险小收敛（合计 −150 ~ −220 生产）

| 项 | 证据 | 净减 | 备注 |
| --- | --- | --- | --- |
| session 命令分派合一 | `session.rs:442-457` vs `:459-509` 同一 6 臂 match 两份；fork 结果映射写两遍 | −12~−18 | 单表 + busy guard |
| session commit 失败类型化 + 排水收敛 | `:352-357` 错误 `to_string()` 后包回 `Config`；`try_recv` 排水写 3 次；`commit_step` 两次 `writer()` | −10~−15 | 错误类型不丢 |
| session 日志分派压缩 | `:514-573` 60 行 tracing match，同型臂可合并 | −10~−15 | 字段名/级别不变 |
| inline 尾部/包装/重放收敛 | `:766-786` 两个 footer 几乎相同；`:679-689` 3 个一行包装；`:561-620` 两条重放路径 | −15~−25 | 文案不变 |
| history_block 三前缀渲染器 | `:87-139` 同构，仅 prefix 样式/文案不同 | −15~−20 | 窄宽对齐有测试 |
| sse 事件处理三 match 合一 + 尾部循环去重 | `sse.rs:21-40/115-137` 三处 match；`:78-100` 驱动循环重复体 | −25~−28 | tracing 字段名不变 |
| protocol 附件渲染复用 `content_value` | `responses.rs:103-118`、`completions.rs:107-133` 与 `lib.rs:102-121` 同映射 | −24 | 附件必须保持数组 |
| `SessionIdentity` 改枚举 | `identity.rs:5-56` 注释不变式 + 两个 bool；手写 Deserialize | −25~−35 | 扁平序列化格式必须不变（不能 `untagged`） |
| responses decoder 双集合收敛 | `responses.rs:130-137` `calls/emitted_calls/output_keys` 手工同步，合并分支无测试 | −15~−25 | **先补合并路径测试** |
| 协议错误提取模板 | 9 处 `ok_or_else(InvalidResponse)` + 3 处 `from_str.map_err` | −15~−20 | 文案逐字保留 |
| anthro `announced_stop`/`completed_stop` 合一 | `anthropic.rs:120-129/253/267`，两者从不同时 Some | −5 | 零行为变化 |
| `model_config::insert_value` 重复取 object + Protocol 元数据 | `model_config.rs:124-139`；`lib.rs:46-63/148-186` 三处 match Protocol | −12~−18 | URL/auth 有测试 |
| skill/profile frontmatter 解析单点化 | `skill.rs:329-338` 字符串相等分流错误；`profile.rs:31-53` 同形；`load_skill:214/221` 查两遍 | −20~−35 | `Config` 文案逐字保留 |
| `usage_event` 常量与 `Cow` 零收益包装 | `pending_calls.rs:4-8`；`lib.rs:123-129` | −12 | 顺带删 1 个测试 |
| tools 截断理由串单点化 | `read.rs:306-313` 与 `bash.rs:449-455` 同一 `LimitKind → 文案` | −10 | 文案逐字保留 |

### A-安全 0. collab 裸索引/`expect` 收敛（行数中性，建议优先）✅

- 证据：`state.rs:239-246` `&self.nodes[target]` + `expect("validated target")`；
  `control.rs:147/501/598/674/1040` 五处裸索引。`forward_event`（`:575-610`）运行在 `tokio::spawn` 任务里，
  节点消失窗口会 panic，**panic 被 tokio 吞掉 → 事件转发静默死亡 → `receive` 挂起/超时**，极难定位。
- 形态：`Tree::line/line_mut/node/node_mut -> Option<&_>`；能证明存在的调用点 `ok_or_else(...)?`，
  可能过期的（forward_event/label）用 `let Some(..) else { return }` 早退。
- 验证：`cargo test -p ash-collab`；补一条「事件转发中途节点消失」的定向测试。

### A-测试 1. 测试脚手架瘦身：−330 ~ −460 测试行 ⚠️

- `viewport.rs:958-1875` 中 `ViewportInput` 手写 **19 次 × ≈18 行** → `fn test_input() -> ViewportInput<'static>`
  + `..test_input()`：**−250~−350 测试行**，且新增字段不再改 19 处。
- `row_text` 在 6 个测试模块各写一份（`viewport.rs:932`、`live_block.rs:1733/1763/1959`、`inline_surface.rs:680`、
  `history_block.rs:182`）→ 共享 `pub(crate)` 测试工具：**−80~−110 测试行**。
- 备注：测试代码也是「代码量」大头（18.9k 行），这两项零行为风险，但不要顺手删覆盖。

## 2. B 档：需要拍板的产品/能力取舍（这里才有更大的单项减量）

- [ ] **B1. 删除 MCP 整块：−192 生产 / −115 测试 + `rmcp` 依赖树。**
  `ash-agent/src/mcp.rs` + `lib.rs:17` re-export；已核实全仓仅 mcp.rs 内部与 re-export 引用，ash-cli/ash-tui/ash-collab
  零调用，README/DESIGN 未提及。若 MCP 在路线图上，应反向做「接入 + server 命名空间 + 连接失败上报」，而不是保留悬空实现。
- [ ] **B2. markdown 表格网格降级为记录式/首行回退：−233 生产。** 展示能力下降，需前后截图确认。
- [ ] **B3. 流式 markdown 增量 cache 去留：删则 −90 生产。** 用 release benchmark
  `benchmark_streaming_markdown`（128 KiB / 513 帧，上轮约 0.31s）决策；若保留，`update_markdown_buffer` 的脏行管道可单独评估。
- [ ] **B4. `title.rs` 私有流收集器并入 engine 的 `ModelResponse` 收集器：−15 ~ −20。**
  两个「如何消费模型流」的真相：title 对含工具调用的流报错、engine 静默丢弃并按截断处理。统一必须选定一种语义。
- [ ] **B5. bash 输出层简化：−104 生产。** ① 超长单行分支改字节口径（−68，页脚文案变化）；
  ② stdout/stderr 合并捕获文件、删 `render_files`（−36，两流由「先 stdout 后 stderr」变交织）。均为模型可见输出。

## 3. 已核实、明确不建议做（避免下一轮白工）

- 不引入统一的 provider message DTO/IR：违反 DESIGN.md，净收益仅 −20~−40 且漂移风险更高。
- 不把三个 Decoder 合并为数据表驱动：丢失 `match event_type` 的穷尽性。
- 不用 ratatui `Viewport::Inline` 替 `inline_surface.rs`：库实现无法表达逐帧变化的高度（`insert_before` 对 Fixed 是 no-op，
  Inline 高度无公开 setter），替换 = 可见交互降级。
- 不合并 `ash-core` 的 `model/types/identity` 模块、不为省 10 行合并 `StorageError`/`SessionError`。
- 不动 `TurnResult::Failed(String)`、`ToolOutput.receipt` 形状、`Conversation::stats` 的派生方式：都是持久化/热路径契约。
- 不为省行数引入 `PathLike` 之类路径抽象，或删掉 `Protocol` 的 serde/strum 名称表。
- 三种「读行」实现（bash/read/grep）与 glob/grep 的 limit 口径（文件数 vs 匹配行数）语义不同，不合并。
- `bash.rs` 前后向换行扫描不做「方向参数化」合并（可读性下降）；要么按 A15/B5 直接删/重写。

## 4. 顺带发现的小冗余（非缺陷）

- `bash.rs:83` `Command::kill_on_drop(true)` 与 `ManagedChild::drop → kill_processes` 重复：`ManagedChild` 永远拥有 `Child`，
  可删 `kill_on_drop` 并留注释（−2~−6；进程组终止测试须全绿）。
- `read/edit/write` 的 `ensure_running` 三重调用（A11 顺带收敛）。
- `responses.rs` 的 index/item_id 合并分支无测试覆盖（A15 前置：先补测试再改）。
- `grep.rs:52-62` 的 `PartialEq` 只用于 `==`，可换 `matches!`（纯风格，可选）。
- `Agent` 值语义每 turn/step 整份深拷贝（含 ≤64 KiB AGENTS.md 正文）：改 `Arc<Agent>` 行数近中性（−3~−8），
  收益是每 step 少一份深拷贝；注意必须保留「先 clone→apply→成功才换入」的原子性。

## 5. 建议批次与验收

1. **批 1（零风险）**：A1 死 API 删除、A6 BlockStore、A8 tool_display、A-安全 0、A13 菜单键部分、
   A14 cli、A15 的 session 分派/日志、bash `kill_on_drop`。
2. **批 2（渲染收敛）**：A3 viewport（与每帧借用的 `RenderCtx` 一起）、A4、A7（先补表格断言）。
3. **批 3（agent 结构）**：A10；A2 jsonl（先补腐坏矩阵，分 (a)(b)(c) 三次合入）。
4. **批 4（protocol/tools）**：A5（先补 insta 快照）、A11、A15 的 protocol 项。
5. **批 5（collab）**：A9、A12；`with_tree` 收口（−30~−50）因锁语义敏感放最后，若不能保持锁作用域就只保留
   「missing tree」构造器这一最小收口。
6. **批 6（测试瘦身）**：A-测试 1。
7. **B 档逐项单独拍板、单独 PR**，各自附截图/前后对比，不计入纯重构收益。

每批完成后固定检查：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

涉及持久化时额外覆盖完整坏记录、不完整尾行、开放 turn、checkpoint、能力变化与重复恢复；涉及文件/进程时保留取消、
超时、权限和路径语义；可见 TUI 变化附终端截图并检查流式与最终渲染一致性。

## 6. 与旧 `todo.md`（9-20 轮）的映射

- 已完成、不要重做：旧 A1（markdown 第二轨道）、A2（PartialInsert）、A3①③（HttpAdapter/测试死设置）、
  A5 的一致性缺陷（Published 回滚语义）、A6②（tempfile 原子写）、A9 输出显示部分。
- 旧 A3②（协议工具结果/附件渲染）→ A15；旧 A4（session/engine 收敛）→ A10/A15；
  旧 A5（collab 取树/迁移/回滚）→ A9/A12/A-安全 0；旧 A6①③（tools 路径/遍历）→ A11/A15；
  旧 A7 → A3；旧 A8（Tool 转发宏，−55 跨 crate）本轮保留为**可选**：宏会降低可搜索性，未列入主清单；
  旧 A9 输入编辑光标字符口径未改（本轮不借重构改交互）；旧 A10 → A2。
- 旧 B1~B4 并入本文 B1~B5；旧 C 档结论全部保留在本文第 3 节。
