# Ash 重构待办（mimo-todo）

> 2026-09-22 基于当前工作区（含未提交改动）审阅。
> 全仓 **33,272 行**；按 `#[cfg(test)]` 与 `tests.rs` 边界估算：**生产约 20,475 / 测试约 12,797**。
> 行号会随并行修改漂移，动工前按函数名重新定位。
>
> 优先级按你的要求：
>
> 1. **大幅减少代码量**；
> 2. **让数据与控制流更简单清晰、更不易出错**；
> 3. 更 Rust 化（强类型、穷尽匹配、小纯函数、少重复、副作用集中）。
>
> **交互、终端视觉、模型可见输出、能力增删、公开 API/持久化契约变化，未经你同意不实施。**

## 结论

- 没有“一次重构砍掉一半代码”的机会；真正的大头是**测试脚手架**和**同一事实的多套实现**。
- 行为不变的生产代码可争取净减约 **−880 ~ −1,250 行（约 4.3%~6.1%）**；
  测试脚手架还可减约 **−330 ~ −460 行，不删覆盖**。
- 最值得先做的不是拆大文件，而是消灭这些“双真相 / 多真相”：
  - `jsonl` 多套读取器；
  - TUI 的 `Vec + committed_len`、分区多清单、工具展示多 match；
  - session 的 idle/active 双分派；
  - collab 的 `save/publish` 双策略与多处取树样板；
  - 三协议重复 envelope、工具截断/路径处理的平行实现。
- 拆分 `jsonl.rs`、`engine.rs`、`control.rs` 成多文件本身只改善导航，**净行数约 0**，不计重构收益。

---

## 第一优先级：减代码量

按「预计净减 × 重复消除程度 / 风险」排序。

### R1. 删除未接线 API 与悬空能力候选：约 −120 ~ −320 生产行

#### R1a. 仓内零消费者的 ash-agent API【若属公开 embedder 契约，删除前需确认】

- 证据：
  - `ash-agent/src/agent.rs`：`with_tool_timeout`、`with_tools`、`pushing_tools`；
  - `ash-agent/src/runtime.rs`：`session_tree`、`delete_session_tree`；
  - `ash-agent/src/jsonl.rs`：`tree`、`delete_tree`；
  - `ash-agent/src/lib.rs`：`skill_tool` re-export。
- 产品路径基本无调用；会话删除链“实现了但没接线”，读者无法判断正统入口。
- 做法：删除，或明确标成内部/示例 API；不要保留“半接线”的第二入口。
- 预计：**−120 ~ −150 生产行**。
- 风险：低；若外部 embedder 依赖公开 API，则是兼容变化，**需你同意**。

#### R1b. MCP 悬空整块【能力删除，必须你同意】

- 证据：`ash-agent/src/mcp.rs` + `lib.rs` re-export；产品 crate 对
  `load_mcp_tools` / `McpManager` / `McpServerConfig` 零调用；workspace 仍拉 `rmcp`。
- 二选一：
  1. 删除整块与依赖；
  2. 真正接入：配置来源、命名空间、连接失败上报、工具安装进入 Agent 定义。
- 不建议保留“有实现、无状态流转”的假模块。
- 预计删除：**约 −190 生产 / −115 测试 + rmcp 依赖树**。
- 风险：能力与公开 API 变化，**必须你拍板**。

### R2. TUI 结构性重复收口：约 −285 ~ −460 生产行

这是当前最大的“高收益、低交互风险”区域。

#### R2a. `BlockStore` 单 `Vec + committed_len` 改双分区

- 证据：`ash-tui/src/inline.rs` 的 `BlockStore`；
  `split_off` / `append` / 手算 `committed_len` / 相对下标偏移反复出现。
- 做法：
  `struct BlockStore { committed: Vec<LiveBlock>, pending: Vec<LiveBlock> }`；
  commit = `append`，take/restore = `mem::take`，remove_turn = 两次 `retain`。
- 预计：**−35 ~ −45 行**。
- 风险：低；保持提交/回滚顺序与事件效果一致。
- 交互/视觉：否。

#### R2b. viewport 六分区数组化 + 窗口算法合一

- 证据：`ash-tui/src/viewport.rs`
  - `ScreenRows` / `ScreenAreas` / `ScreenPart` / `SHRINK_ORDER` / `REMOVE_ORDER`；
  - `rows_mut`、`layout_screen`、`screen_height` 多处重复同一分区清单；
  - `prompt_window` 与 `menu_window` 是同一窗口算法的两个返回类型。
- 做法：`#[repr(usize)] enum ScreenPart` + 定长数组 + 单一 `PARTS` 表；
  两个 window 合成 `visible_window(total, cursor, max_visible)`。
- 预计：**−55 ~ −90 行**。
- 风险：低；必须保持收缩/移除顺序、间距、窄终端布局。
- 交互/视觉：目标是**逐像素不变**；若截图有差异则停止并回退。

#### R2c. `tool_display` 三份平行 match 改单张规格表

- 证据：`ash-tui/src/tool_display.rs`
  - `ToolKind::from_name`；
  - `tool_display_for`；
  - `tool_detail`；
  - `tool_display_for_result` 还有明显冗余分支。
- 做法：`ToolSpec { renderer, grouping, detail_kind }` 常量表；工具名只解析一次。
- 预计：**−30 ~ −45 行**。
- 风险：低；文案与 Bash 失败态特殊规则必须逐字保持。
- 交互/视觉：否。

#### R2d. `LiveBlock` kind 白名单与渲染分支收敛

- 证据：`ash-tui/src/live_block.rs`
  - 多个 `is_streaming_assistant` / `is_running_*` / `is_streamed_*` 手写白名单；
  - `render_tool` / bash / edit / write 大量早返回与展示态重复；
  - reasoning 两套渲染器共享骨架但重复装配。
- 做法：
  - 在 `LiveBlockKind` 上实现穷尽的 `is_live` / `is_streamed`；
  - 工具展示由策略生成有序行，再共用换行、截断、折叠路径；
  - 仅共享可证明相同的装配层，不强行统一不同 header/折叠语义。
- 预计：**−75 ~ −130 行**。
- 风险：中低；`Thinking`/`Thought` 文案、折叠行数、取消后残留规则不可变。
- 交互/视觉：目标不变；任何观感变化都**需你同意**。

#### R2e. app 菜单键与事件归约去重

- 证据：`ash-tui/src/app.rs`
  - session/fork/picker 多段近逐字键处理；
  - `update_session` 多臂重复 `accepts_live_event` 守卫与全变体兜底。
- 做法：
  - `MenuNav { Up, Down, Confirm, Cancel, ... }` + 单一键映射；
  - `SessionEvent::turn_id()` 或内部归一函数收口作用域判断；
  - 事件处理拆为“事件 → 状态/RenderPlan”的纯归约，通知/IO 留外层。
- 预计：**−80 ~ −130 行**。
- 风险：低-中；必须补“作用域外事件无副作用”测试。
- 交互：快捷键行为必须逐键保持；若想改交互，**需你同意**。

TUI 本组预计合计：**−285 ~ −460 行**。

### R3. jsonl 读取面从多套解析改单遍 fold：约 −120 ~ −180 行

- 证据：`ash-agent/src/jsonl.rs`
  - `open()` 路径会先 scan、再 replay，同批记录 decode 两遍；
  - `receipt_recorded`、`read_init`、`read_name`、`RecordValidator`、`scan_file`、`replay_file`
    各自维护一部分真相；
  - 完整记录腐坏、开放 turn 截断、Title/Definition/统计分别在多处判断。
- 做法：
  - 单次顺序 fold 产出
    `{init, name, definition, conversation, valid_len, boundary, archived_stats}`；
  - 列表、receipt、完整恢复改为 `Projection::{Full, Summary, Receipts}`；
  - `Record` 只枚举一次。
- 预计：**−120 ~ −180 行**。
- 风险：**中高，持久化契约**；必须先补腐坏矩阵，错误文案与截断边界逐字锁定。
- 前置测试：
  - 完整坏记录；
  - 不完整尾行；
  - 开放 turn；
  - Init 位置/身份不匹配；
  - duplicate turn id；
  - checkpoint inside open turn；
  - 列表中段坏记录不得突然变严。
- 交互：否；但若错误文案/可恢复性变化，属于持久化契约变化，**需你同意**。

### R4. agent engine/session 的重复投影与压缩规划合一：约 −50 ~ −70 行

- 证据：
  - `engine.rs::commit_without_tools` 与 `execute_tools` 对 `ContentBlock` 投影两遍；
  - `ResponseAccumulator::{finish,cancelled,failed}` 三份同构收尾；
  - 自动压缩“估算 → 是否压缩 → 提交”在 `engine.rs` 与 `session.rs` 各写一遍。
- 做法：
  - `ContentBlock::into_item()`；
  - accumulator 统一 `into_response(outcome)`；
  - `plan_compaction(estimate, scope) -> Option<plan>`，两侧只负责执行/提交。
- 预计：**−50 ~ −70 行**。
- 风险：低-中；不要改 usage 累计、Context 事件去重、`after >= before` 等既有语义。
- 交互：否。

### R5. protocol 三适配器共享 envelope 与错误/解码样板：约 −80 ~ −130 行

- 证据：
  - `anthropic.rs` / `completions.rs` / `responses.rs` 各有 `build_request` + `push_step`；
  - 摘要、历史 turn、tool result、attachments、model/stream envelope 结构同构；
  - SSE 解码有重复的缺字段、`InvalidResponse`、usage 提取样板。
- 做法：
  - 只共享“envelope 与通用投影”，协议 item 形状仍由各适配器负责；
  - `require_str/require_u64` 或轻量线结构统一错误构造；
  - 每协议停止状态用 `enum Phase` 表达，避免双 `Option`/四容器靠约定。
- 预计：**−80 ~ −130 行**。
- 风险：中；这是 provider wire 与重试分类边界。
- 前置：三个 `build_request` 输出先做 JSON 快照，重构后逐字节相同。
- 红线：**不引入第二套统一 message DTO/IR**，与 `DESIGN.md` 冲突。
- 交互：否；模型请求兼容性必须保持。

### R6. ash-tools 的截断、路径、遍历样板收口：约 −95 ~ −165 行

- 证据：
  - `read` / `bash` / `truncate` 存在多套行数与尾部截断收尾；
  - glob/grep 多处 `OverrideBuilder` 构造；
  - read/edit/write 重复“取消检查 → 路径 → spawn_blocking → 打开”前奏；
  - instructions 另做一套 path/canonicalize/ancestors。
- 做法：
  - 统一 `finalize_tail(...) -> {text, partial_line, limited_by, total_lines}`；
  - `pattern_matcher` / `walk_files` 共享骨架；
  - 文件操作用一个 `run_file_op` 收口一次取消检查与 blocking 边界；
  - instructions 复用同一路径解析工具。
- 预计：**−95 ~ −165 行**。
- 风险：中；limit 口径、错误前缀、取消时机、符号链接/权限语义不同，不能硬合并。
- 交互：若只保持现有输出，则否；任何脚注/错误文案变化都是**模型可见，需你同意**。

### R7. markdown / 测试脚手架等结构性减行：约 −350 ~ −550 行

#### R7a. markdown 表格事件重复臂合一

- 证据：`markdown.rs::handle_table_event` 与主 `run` 重复 Emphasis/Link/Code 等处理。
- 做法：表格只决定文本落点，其余 inline 事件走同一臂。
- 预计：**−35 ~ −45 行**；风险中低，先补表格逐行断言。

#### R7b. 测试脚手架瘦身【不删测试覆盖】

- 证据：
  - `viewport.rs` 测试中 `ViewportInput` 手写构造多次；
  - `row_text` 在多个测试模块重复。
- 做法：`test_input()` + update 语法；共享 `pub(crate)` 测试助手。
- 预计：**−330 ~ −460 测试行**。
- 风险：低；禁止顺手删断言。

#### R7c. 其他小收敛

- session 双 dispatch、日志 match 同型臂；
- frontmatter/skill/profile 解析共用 helper；
- 标题截断/规范化只在边界做一次；
- 空包装、常量构造器、重复错误格式化。
- 预计合计：**−100 ~ −180 行**。

---

## 第二优先级：让流转更清晰、更不易出 bug

这些项行数收益可能不如 R1/R2，但对正确性更重要。

### F1. session actor：一个命令分派，一份 busy 策略

- 证据：`ash-agent/src/session.rs::dispatch_active` 与 `dispatch_idle`
  是同一个 6 臂 `Command` match 的两份实现，仅 busy 时是否拒绝不同。
- 做法：
  `dispatch(command, BusyPolicy::{IdleOnly, Queueable})`；
  submit 两类动作共用，view/undo/fork/compact 由 policy 决定。
- 收益：
  - 减约 **−12 ~ −20 行**；
  - 修改命令时只改一处，消除“只修 idle 分支”。
- 风险：低；保持 active 时 `View/Undo/Fork/Compact = Busy`。

### F2. CLI `InteractiveController::run` 拆成命令/事件归约

- 证据：`ash-cli/src/modes.rs` 巨型 `tokio::select!` 同时处理：
  title、session event、subagent event、8 路 `UiCommand`、session adopt。
- 做法：
  - `apply_command(cmd) -> Option<SessionChange>`；
  - `on_session_event` / `on_subagent_event`；
  - pending/shutdown 收口成单个函数。
- 收益：约 **−80 ~ −120 可读性行**；命令语义可单测。
- 风险：低；注意 `Exit`、`adopt_session` 时 `turns.reset()` 与重订阅顺序。
- 交互：不改快捷键、提示文案与退出语义；任何变化**需你同意**。

### F3. collab：取树、加锁、持久化处置单点化

- 证据：`ash-collab/src/control.rs`
  - 多处 `ensure_tree` + `lock` + `"missing tree"`；
  - `store::save` 与 `store::publish` 对 `Published` 有两种处置；
  - 多处“改状态 → save → 失败回滚”样板；
  - 若干裸索引/`expect` 位于 spawned task，panic 会静默丢事件。
- 做法：
  - `with_tree(identity, |tree| ...)` 统一取树/锁/缺失错误；
  - `enum CommitResult { Durable, PublishedButPaused }` 明确两种失败；
  - `line/node` 返回 `Option/Result`，过期节点早退，不 panic；
  - 可选：`weak_json_tool` 收口四个 collab 工具构造样板。
- 收益：
  - 约 **−80 ~ −150 行**；
  - 发布前回滚 / 发布后暂停 / 保留节点的规则只有一处真相。
- 风险：中；必须跑 collab 故障注入与 receipt 测试。
- 红线：rename 成功后不回滚内存；receipt 提交顺序不变。
- 交互：否；错误文案若变化需确认。

### F4. TUI 事件循环与渲染保持“一个业务状态所有者”

- 证据：`AppState` 拥有会话/turn/menu/blocks，方向正确；
  问题在 `update_session`、key handler、render plan 混杂副作用。
- 做法：
  - 纯函数层：`SessionEvent/KeyEvent -> (AppState patch, RenderPlan, LoopAction)`；
  - 副作用层：通知、terminal IO、controller send 留在外层；
  - LiveBlock 只负责块状态，不在多处重复 kind 白名单。
- 收益：逻辑更容易单测，漏事件/重复渲染类 bug 更少。
- 风险：中低；不改变事件接受条件、滚动与提交顺序。
- 交互：不改；任何按键/视觉变化**需你同意**。

### F5. engine ↔ session 的 step 提交协议显式状态机

- 证据：`StepCommitter` 通过 mpsc+oneshot 往返；
  session 四路 `select!` 同时泵 execution/live/commit/command，
  正确性依赖“先排空 live、commit 失败后停止 commit 分支”等隐式顺序。
- 做法：至少写成显式阶段：
  `Streaming -> StepPending -> Committed | Failed`；
  小函数化四路 select，commit 成功后一次性应用能力快照与事件。
- 收益：行数可能持平，但控制流明显更可推理。
- 风险：中高；涉及 `StepCommitted` 事件、JSONL fsync、Agent 快照确认。
- 前置：保留并强化
  “step 已持久化并发布后才 finish”“失败 step 不安装能力”等测试。
- 交互：否；持久化/事件顺序不能变。

### F6. 协议解码停止状态用类型表达

- 证据：
  - anthropic 的 `announced_stop/completed_stop` 双 `Option`；
  - completions 对 pending call 的 finalize 特殊；
  - responses 多集合手工同步。
- 做法：`enum Phase { Streaming, Announced(reason), Done(reason) }`；
  Responses 的 call key 收进一个小 registry；
  未完成 call 的 EOF 策略显式列成枚举。
- 收益：非法组合不可表达，三协议差异可测。
- 风险：中；流 EOF/重试语义是模型行为边界。
- 交互：否；必须保持现有测试锁定语义。

---

## 更 Rust 化的小批次

这些不是主减量来源，但能持续降低噪音：

- [ ] 用 `Option<Result<_>>` / `let ... else` 替代“哨兵布尔 + 手工穿线”。
- [ ] 展示策略、命令参数、截断理由尽量用数据表/枚举，不靠多份字符串 match。
- [ ] 错误构造集中在边界 helper，内部保留可匹配类型；不要继续堆 `ToolError::Execution(format!(...))` 字符串袋。
- [ ] 纯规划函数与 IO 副作用分开：路径解析、布局计算、请求体构造尽量纯；fs/process/event send 收口在外层。
- [ ] 删除仅 `PhantomData`、纯转发包装、只为 `display` 存在的空结构；但不为去重制造更难读的共享层。
- [ ] 给 `SessionEvent` 增加统一的 `turn_id()` 之类的只读投影，避免 app/cli/session 各维护一份变体清单。
- [ ] 标题、frontmatter、路径 canonicalize 等“边界策略”只实现一次；文件兼容宽严度不变。

---

## 需要你单独同意的项目

以下默认**不做**，除非你明确批准：

| 项目 | 原因 |
| --- | --- |
| 删除 MCP 整块或接入 MCP | 能力/依赖/公开 API 变化 |
| 删除未接线 Runtime/Agent 公共 API | 若外部 embedder 视为兼容契约 |
| 改 bash/read 工具脚注、错误文案、stdout/stderr 交织方式 | 模型可见输出变化 |
| markdown 表格降级、删流式 cache、任何 TUI 观感降级 | 视觉/交互变化 |
| 改快捷键、菜单导航、折叠规则、窄屏布局 | 交互变化 |
| 改 JSONL 错误文案、截断规则、`AgentSnapshot` 字段、state.json 形状 | 持久化契约 |
| 结构化改造 `ToolFinished` / `ToolCall.result` 错误类型 | 事件与持久化形状可能变化 |
| 调整标题长度上限或把生成标题扩展到非交互模式 | 展示/行为变化 |

若你批准其中某项，应单独开一项、单独验收；不与 A 档行为不变重构混在一起。

---

## 明确不建议做

- 只为导航把 `jsonl.rs` / `engine.rs` / `control.rs` 拆成多个文件却不合并真相。
- 引入统一 provider message DTO/IR：违反 `DESIGN.md`，会抹平协议差异。
- 把三个 Decoder 完全数据表化：丢失 `match event_type` 的穷尽性。
- 合并 glob/read/grep 的所有“读取/limit”逻辑：文件数、匹配行数、行/字节截断语义不同。
- 合并 `Session` 与 `AgentControl` 的所有权或锁：唯一写者边界是对的。
- 改掉 `Conversation/Turn/Step` 类型树、`ToolContext` 取消优先、路径非沙箱语义。
- 为省行数改 ratatui inline viewport 或丢原生 scrollback：会变成可见交互降级。
- 删除测试覆盖来“减代码”；只允许抽公共 fixture/helper。

---

## 推荐实施顺序

### 批 1：低风险减量，先拿行数

1. R1a 死 API 决策/删除（若你确认公开 API 可动）。
2. R2a `BlockStore`。
3. R2c `tool_display` 规格表。
4. F1 session 双 dispatch 合并。
5. R7b 测试 fixture 收口。
6. collab 裸索引/`expect` 改 `Option/Result`（行数中性但防静默 panic）。

### 批 2：TUI 结构减量

1. R2b viewport 数组化；
2. R2d LiveBlock 谓词/渲染收敛；
3. R2e app 菜单键与事件归约；
4. R7a markdown 表格事件合一。

每步跑 TUI 相关测试；任何截图/流式观感变化立即停。

### 批 3：agent 流转

1. R4 engine/session 投影与 compaction 规划合一；
2. F2 CLI controller 拆分；
3. F5 step 提交状态机显式化；
4. R3 jsonl 单遍 fold——**最后单独合入**，先补腐坏矩阵。

### 批 4：protocol / tools

1. R5 协议 envelope + Phase 类型化，先做 JSON 快照；
2. R6 工具截断/路径/遍历收口；
3. 协议错误提取与 SSE 小去重。

### 批 5：collab

1. F3 `with_tree`、`CommitResult`、工具构造收口；
2. 跑全部故障注入/receipt 测试；
3. 若不能保持锁作用域，只做最小“missing tree 构造器”收口，不硬抽象。

### 批 6：B 档逐项拍板

MCP、bash 输出、表格降级、cache 删除、公开 API 删除等，每项单独 PR/截图/前后对比。

---

## 验收

每批固定执行：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

附加要求：

- jsonl：坏记录、尾行、开放 turn、checkpoint、重复恢复、能力快照。
- collab：Published 前后失败、节点消失、receipt 新旧字段、并发 receive。
- protocol：三协议 request JSON 快照、EOF/未完成 call、错误重试分类。
- tools：取消、超时、权限、符号链接、limit 与脚注文案。
- TUI：布局、取消残留、流式与最终渲染一致性；可见变化附终端截图。
- 重构收益按**生产净行数**记录；测试 fixture 删除单独统计，不与生产减量混算。
