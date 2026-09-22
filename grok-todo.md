# Ash 重构清单（grok-todo）

> 2026-09-22，基于当前工作区源码复核，不是对 `todo.md` / `ds-todo.md` / `mimo-todo.md` 的抄录。
> 全仓约 **33,272** 行。按 `#[cfg(test)]` 与独立 `tests.rs` 粗分：生产约 **20.5k**，测试约 **12.8k**。
> 行号会随并行修改漂移，动工前按函数名重新定位。
>
> 优先级：
>
> 1. **大幅减少代码量**；
> 2. **让数据与控制流更简单、更不容易出错**；
> 3. 更 Rust 化：非法状态不可表达、穷尽匹配、纯转换与副作用分开、少重复。
>
> **交互、终端观感、模型可见输出、能力增删、公开 API、持久化/协议契约，未经同意不实施。**
> 目标是行为不变的重构。估算是静态净减，不是承诺。

## 结论

- 没有“一次重构砍掉一半代码”的机会。行为不变的生产代码可争取净减约 **−700 ~ −1,050 行（约 3.4%~5.1%）**。
- 测试脚手架另可减约 **−330 ~ −460 行，不删覆盖**。这是全仓最大的单块减量，但不是生产逻辑简化。
- 真正值得做的不是拆大文件，而是消灭“同一事实多份真相”：
  - `jsonl` 多套读取器，且完整恢复对同一文件 decode 两遍；
  - TUI 分区清单写多遍、`BlockStore` 用下标手工分界、工具展示三套 match；
  - session 的 idle/active 双分派；
  - collab 的 `save`/`publish` 双策略、取树样板、可 panic 索引；
  - 三协议请求骨架同构，但 item 形状必须保持独立。
- 只拆 `jsonl.rs` / `engine.rs` / `control.rs` / `app.rs` 而不合并真相，净行数约 0，不计收益。

## 第一优先级：减代码量

### P1. TUI 结构性重复：约 −200 ~ −320 生产行

这是当前最大的“高收益、低行为风险”区域。目标是逐像素、逐文案不变。

#### P1a. viewport 六分区数组化：−55 ~ −90

- 证据：`ash-tui/src/viewport.rs`
  - `ScreenRows` / `ScreenAreas` / `ScreenPart` 各维护同一组 6 个分区；
  - `rows_mut`、`screen_height`、`layout_screen` 再各写一遍分区清单；
  - `prompt_window` 与 `menu_window` 的可见窗口起点计算同构。
- 做法：`#[repr(usize)] enum ScreenPart` + `[u16; N]` / `[Rect; N]` + 一张 `PARTS` 策略表；窗口起点收成一个纯函数。
- 必须保持：收缩顺序、移除顺序、间距、composer/menu 嵌套切分、一列终端布局。
- 安全网：`screen_layout_handles_saturated_transcript_heights`、`screen_layout_keeps_the_composer_in_a_one_row_terminal`。

#### P1b. `BlockStore` 改双 `Vec`：−35 ~ −45

- 证据：`ash-tui/src/inline.rs` 的 `BlockStore` 用 `blocks + committed_len`。
  `remove_turn` 先数再 `retain` 再回减；`take_*` / `restore_*` 是 `split_off` + 偏移舞蹈。
- 做法：`committed: Vec<LiveBlock>` + `pending: Vec<LiveBlock>`。commit 是 `append`，take/restore 是 `mem::take`，删除是两次 `retain`。
- 必须保持：提交顺序、pending 后缀、取消后残留规则。

#### P1c. `tool_display` 三份 match 改一张表：−30 ~ −45

- 证据：`ash-tui/src/tool_display.rs`
  - `ToolKind::from_name`；
  - `tool_display_for`；
  - `tool_detail`；
  - `tool_display_for_result` 的 Bash 臂与兜底臂返回同一值。
- 做法：按工具名查一张 `ToolSpec { display, detail }`，新增工具只加一行。
- 红线：失败 Bash 仍保持命令行高亮；label 仍是工具名本身，不做大小写变化。

#### P1d. `LiveBlock` 谓词收口：−30 ~ −50

- 证据：`live_block.rs` 的 `is_streaming_assistant` / `is_running_reasoning` / `is_running` /
  `is_streamed_for_turn` / `is_unfinished_response_for_turn` 各自手写 kind 白名单。
- 做法：`LiveBlockKind` 上两个穷尽方法：`is_live()`、`is_streamed()`。调用点只再加 turn/id 过滤。
- 收益主要是编译器覆盖，不是大段删除。新增 kind 时取消/结算不再静默漏清。
- 不要把 running/finished reasoning 的两套渲染器硬合成一个。header（`Thinking` vs `Thought`）、折叠行数、正文来源都不同；最多抽一层 buffer 装配，且文案必须逐字不变。

#### P1e. app 菜单键处理去重：−30 ~ −50

- 证据：`ash-tui/src/app.rs` 的 `handle_session_key` 与 `handle_fork_key` 近逐字克隆；
  `picker_key_action` 与 `handle_completion_key` 各自处理 Esc/Up/Down/Ctrl+p/n。
- 做法：一个 `MenuNav` + 一个键映射。确认项仍由调用点取 session id 或 turn id。
- 红线：快捷键、关闭菜单、后台动作、确认后发送的 `UiCommand` 逐项不变。这是内部去重，不是改交互。

### P2. jsonl 读取面单遍 fold：−90 ~ −160 生产行

- 证据：`ash-agent/src/jsonl.rs`
  - `receipt_recorded`、`read_init`、`read_name`、`RecordValidator`、`scan_file`、`replay_file` 各自解释 `Record`；
  - `replay_file` 先调用 `scan_file`，再从 checkpoint 边界重读并 decode 第二遍；
  - replay 又重复了 validator 已有的“Init 位置 / step 在 turn 外 / end 无 start”检查；
  - `list_roots` 对每个会话至少扫两遍。
- 做法：一次顺序 fold 产出
  `{init, name, definition, conversation, valid_len, boundary, archived_stats}`。
  列表、receipt、完整恢复是同一读取器的投影，不是六套状态机。
- **前置（硬性）**：先补腐坏矩阵并锁定现有错误文案：
  - 完整坏记录；
  - 不完整尾行；
  - 开放 turn 截断；
  - Init 不在首行；
  - 空 title；
  - 身份不匹配；
  - duplicate turn id；
  - checkpoint inside open turn；
  - 列表中段坏记录今天可跳过，合并后不得突然变严。
- 内存：若单遍在遇到最终 checkpoint 前持有全部 turn，峰值会高于现状。要保持峰值，就做“元数据一遍 + 尾段完整 decode”，收益降到 −60 ~ −100。
- 风险：中高，持久化契约。错误文案或可恢复性变化必须先同意。

### P3. agent engine/session 重复投影：−40 ~ −70 生产行

- 证据：
  - `engine.rs` 的 `commit_without_tools` 与 `execute_tools` 对 `ContentBlock` 做两遍 Text/Thought/ToolCall 投影；后者还先 clone 出 `(id, name, arguments)` 再重建；
  - `ResponseAccumulator::{finish, cancelled, failed}` 三份同构收尾；
  - 自动压缩“估算 → 压缩 → 再估算 → 不更小则丢弃”在 `engine.rs::prepare_request` 与 `session.rs::compact` 各写一遍。session 侧还把 `system_prompt()` 重建两次。
- 做法：
  - `ContentBlock::into_item()`，工具结果在执行后填回，不先拆 tuple；
  - accumulator 收成 `into_response(self, Outcome)`；
  - `plan_compaction(...) -> Option<Plan>`。engine 带 current input/steps，session 只带历史。两侧只负责提交。
- 红线：不改 usage 累加、`Context` 去重、`after >= before` 丢弃、工具调用只在 `EndTurn` 后执行。

### P4. protocol 共享请求骨架，不共享 item 形状：−40 ~ −80 生产行

- 证据：`anthropic.rs` / `completions.rs` / `responses.rs` 的 `build_request` 都是
  “摘要 → 历史 turn → step → tools → model/stream envelope → 条件 system/max_tokens”。
  item JSON 形状明显不同，不能抽统一 message DTO。
- 做法：只抽 envelope 装配：摘要插入点、tools 非空才写入、system/max_tokens 的字段名由各协议提供。
  `push_step` 留在各协议。
- 前置：三个 `build_request` 先做 `insta` JSON 快照，重构后逐字节相同。
- 红线：不引入第二套 provider message IR。`DESIGN.md` 明确反对。
- 可选小项：SSE 尾部循环与三处事件 match 去重，约 −20；协议错误提取 helper，约 −15。文案与 tracing 字段不变。

### P5. ash-tools 只收稳定骨架：−40 ~ −70 生产行

- 证据：
  - `glob.rs` 与 `grep.rs` 重复 `OverrideBuilder` 构造和 `file_walker + ensure_running + is_file`；
  - `grep.rs::file_matches` 第三次构造 matcher，且 root 是 parent，与目录扫描的 root 不同，**不能统一掉**；
  - `read` / `edit` / `write` 重复“取消检查 → workspace path → spawn_blocking → 再取消检查 → open”。
- 做法：`pattern_matcher(root, pattern, error_prefix)` 与 `walk_files(...)`；文件操作收成一次 `ensure_running` + blocking 边界。
- 不能合并：glob 的 limit 是文件数，grep 是匹配行数；`SearchPath` 会 canonicalize，`WorkspacePath` 不会。符号链接、权限、取消时机必须保持。
- 红线：`cannot read file` / `cannot open file` / `cannot write file` 等错误前缀逐字保留。

### P6. 测试脚手架瘦身：−330 ~ −460 测试行

- 证据：
  - `viewport.rs` 测试里 `ViewportInput { ... }` 手写约 19 次；
  - `row_text` 在 `viewport.rs`、`live_block.rs`、`inline_surface.rs`、`history_block.rs` 各写一份。
- 做法：`fn test_input() -> ViewportInput<'static>` + `..test_input()`；共享一个 `pub(crate)` 测试助手。
- 禁止顺手删断言。这项单独统计，不与生产净减混算。

### P7. 小收敛，合计 −80 ~ −140 生产行

只做能明显减少重复、且不制造新抽象层的项：

| 项 | 证据 | 约净减 | 约束 |
| --- | --- | --- | --- |
| session 双 dispatch 合一 | `dispatch_active` / `dispatch_idle` 同一 6 臂 match | −12 ~ −18 | active 时 View/Undo/Fork/Compact 仍是 Busy |
| collab 工具构造 | 四个工具重复 weak upgrade + timeout + encode | −25 ~ −40 | schema 与 description 逐字节不变；receipt 二次解析保留 |
| frontmatter | `skill.rs` 与 `profile.rs` 同形解析 | −15 ~ −25 | `Config` 文案逐字保留 |
| 截断理由 | `read.rs` 与 `bash.rs` 的 `LimitKind` 文案 | −8 ~ −12 | 模型可见脚注不变 |
| `SessionEvent` 只读投影 | app/cli/session 各自列变体 | −10 ~ −20 | 只加 `turn_id()` 一类访问器，不改事件形状 |

## 第二优先级：让流转更清晰、更不容易出 bug

这些项减行不一定最大，但能消掉下一轮最可能的分叉。

### F1. session：一个命令分派，一份 busy 策略

- 现状：`dispatch_active` 与 `dispatch_idle` 是两份实现。改命令时容易只修一边。
- 做法：`dispatch(command, policy)`。`NameIfUnnamed` 与 `Submit` 共用；View/Undo/Fork/Compact 由 policy 拒绝或执行。
- 风险低。与 P7 第一项是同一改动，按减量计入 P7，按正确性计入这里。

### F2. collab：发布结果与节点访问单点化

- 现状：
  - `store::save` 把 `SaveError::Published` 吞成 `Ok(())` 并置 `closing`；
  - `create_inner` 直接走 `publish`，失败文案是另一套；
  - message/start/finish 等路径的“失败回滚”对 Published 分支读起来像还会回滚内存；
  - `ensure_tree` 之后多处再 lock + `"missing tree"`；
  - `state.rs::line` 与 `control.rs` 有裸索引 / `expect`。`forward_event` 跑在 spawned task 里，panic 会被 tokio 吞掉，表现为子代理事件丢失、`receive` 挂起。
- 做法：
  - `enum Saved { Durable, PublishedUnsynced }`，调用点不能再把“已发布”误当成“可回滚”；
  - `line/node -> Option`；能证明存在的用 `ok_or`，可能过期的早退；
  - 缺失树错误只构造一次。
- 红线：rename 成功后绝不回滚内存；`closing` 仍暂停新提交；两条 Published 文案逐字保留。
- 不要先上大而全的 `with_tree`。锁作用域一错就会改变取消与并发语义。锁范围不能原样保持时，只做缺失错误构造器和 `Option` 访问。

### F3. engine 与 session 的 step 提交顺序写成显式阶段

- 现状：`session.rs::run_queued_turn` 的四路 `select!` 同时泵 execution、live event、commit、后续 command。正确性依赖“commit 前排空 live、commit 失败后停掉 commit 分支”等隐式顺序。
- 做法：把循环体拆成小函数，阶段写成 `Streaming -> StepPending -> Committed | Failed`。不改通道协议。
- 行数可能持平。收益是提交失败、能力快照、事件发布的顺序可单测。
- 必须保持：`TurnStep` fsync 之后才发 `StepCommitted`；失败 step 不安装工具；取消且无工具结果、无后续 turn 时不写记录。

### F4. CLI 交互循环按事件归约，不改快捷键

- 现状：`ash-cli/src/modes.rs::InteractiveController::run` 的 `tokio::select!` 同时处理 title、session event、subagent event 和全部 `UiCommand`。
- 做法：`on_session_event` / `on_subagent_event` / `apply_command`。`Exit`、重订阅、`turns.reset()` 仍留在副作用边界。
- 预计可读性净减 −40 ~ −80，不一定是大删除。
- 红线：不改退出、恢复、fork/undo 文案和命令顺序。

### F5. 协议停止状态用枚举，不靠双 `Option`

- 现状：anthropic 的 announced/completed stop 是两个可同时存在的 `Option`；responses 用多集合手工同步 call key。
- 做法：`enum Phase { Streaming, Announced(reason), Done(reason) }`；responses 的 call registry 收成一个小类型。
- 前置：先补 responses 的 index/item_id 合并路径测试。现在这条分支覆盖弱。
- 红线：EOF、未完成 tool call、重试分类保持现有测试语义。

## 更 Rust 化的批次原则

- 用枚举和 `Option`/`Result` 表达阶段与缺失，不用哨兵布尔在多个函数间穿线。`start_written: bool` 这类状态优先收进 writer。
- 展示策略、命令参数、截断理由用数据表或穷尽 match，不维护多份字符串白名单。
- 纯规划与 IO 分开：布局、compaction 是否采纳、请求 envelope 构造保持纯函数；fs、进程、事件发送留在边界。
- 不为了 DRY 造共享层。协议 item、工具 limit、路径 canonicalize 语义不同，就留在各自模块。
- 删除只为转发存在的包装；但宏转发如果降低可搜索性，就不做。`Tool` 装饰器宏因此不进主清单。

## 必须你同意才做

| 项目 | 为什么不能直接做 | 大约能减 |
| --- | --- | --- |
| 删除 MCP 整块 | `mcp.rs` 在产品 crate 中无调用，但是公开 API + `rmcp` 依赖。删或真正接入都是能力决策 | −190 生产 / −115 测试 |
| 删除未接线 Agent/Runtime API | `with_tool_timeout`、`with_tools`、`session_tree`、`delete_session_tree`、`tree`、`delete_tree` 仓内几乎无产品调用。若外部 embedder 依赖，则是兼容变化 | −120 ~ −150 生产 |
| bash 输出简化 | 超长单行改字节口径会改脚注；stdout/stderr 合并会从“先 stdout 后 stderr”变成交织 | −100 左右 |
| markdown 表格降级 | 网格渲染约 230 行，但是可见展示能力 | −230 |
| 删除流式 markdown cache | 约 −90，但上一轮基准显示全量重解析有明显回归 | −90，可能不可接受 |
| 改快捷键、折叠行数、窄屏前缀、标题长度 | 都是交互或观感 | 不定 |

这些默认不做。批准某一项后单独开、单独验收，不与行为不变重构混在一个提交里。

## 明确不做

- 不引入统一 provider message DTO/IR。
- 不把三个 Decoder 完全表驱动。丢失 `match event_type` 的穷尽性。
- 不把 glob/grep/read/bash 的 limit 和读行合成一个通用工具基类。
- 不合并 `Session` 与 `AgentControl` 的锁或所有权。唯一写者边界是对的。
- 不改 `Conversation/Turn/Step` 类型树、`ToolContext` 取消优先、路径非沙箱语义。
- 不用 ratatui `Viewport::Inline` 替换 `inline_surface.rs`。固定高度会丢掉逐帧高度和原生 scrollback，这是交互降级。
- 不为导航把大文件拆成空包装目录。
- 不靠删除测试覆盖来减行数。

## 建议顺序

1. **批 1，低风险减量**：P1b `BlockStore`、P1c `tool_display`、F1/P7 session 单分派、P6 测试 fixture、F2 的 `Option` 节点访问。
2. **批 2，TUI 结构**：P1a viewport、P1d LiveBlock 谓词、P1e 菜单键。每步跑 TUI 测试；截图或流式观感有差异就停。
3. **批 3，agent**：P3 投影与 compaction 规划；F3 只拆函数、不改协议；P2 jsonl 最后单独做，且先补腐坏矩阵。
4. **批 4，protocol/tools**：P4 先补 JSON 快照再抽 envelope；P5 只收 matcher/walk/open 骨架。
5. **批 5，collab**：F2 的 `Saved` 结果类型和工具构造收口。跑故障注入与 receipt 测试。
6. **同意项**：MCP、死 API、bash 输出、表格、cache，逐项单独决定。

## 验收

每批固定执行：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

附加要求：

- jsonl：坏记录、尾行、开放 turn、checkpoint、重复恢复、能力快照、列表对坏记录的宽严度。
- collab：发布前失败回滚、发布后暂停、节点消失不 panic、receipt 新旧字段。
- protocol：三协议 request JSON 快照、EOF、未完成 tool call、重试分类。
- tools：取消、超时、权限、符号链接、limit 与脚注。
- TUI：布局、取消残留、流式与最终渲染一致。任何可见差异都附截图并视为未完成。
- 收益按生产净行数记录。测试 fixture 删除单独统计。
