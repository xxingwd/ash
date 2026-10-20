# Message + Part 复核（对照 todo2.md、todo3.md 与 AGENTS.md）

评审对象是 2026-10-20 已接入生产路径的 Message / Part / Branch 实现。与 [todo3.md](todo3.md) 同主题，但方法不同：todo3 明确「没有重跑 workspace 测试」，本文的每一条结论都来自读码加**实际执行**；与 todo3 重复的只做确认，不展开，本文重点是新增证据和新增发现。

## 本次实际执行的验证

| 命令 | 结果 |
| --- | --- |
| `cargo test --workspace` | 371 passed / 0 failed / 1 ignored（ignored 即 release 性能用例） |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过（仅 ts-rs 对 `deny_unknown_fields` 的构建警告与 nix 的未来不兼容提示） |
| todo2.md 给出的性能 fixture 命令 | 3 条 SQL、4004 行、0 次 full-scan step、VM step 214245 / 214246、读 15.8 / 16.1 ms、建 2000 空分支 131 ms |
| `npm test`、`tsc --noEmit`、`prettier --check`、`vite build` | 58 个单测通过，类型、格式、构建通过 |
| Playwright（自建 `browser_fixture` + vite dev） | `render`、`stability`、`queue`、`history`、`message-actions`、`composer`、`images`、`browser`、`session` 全部通过，含真实 SQLite + WebSocket 下的多客户端、Copy / Fork、图片上传 |

未执行：`tools`、`workspace`、`panels`、`settings`、`fonts`、`theme`、`sidebar`、`ui`、`concurrency`（与本次重构无直接因果；环境内 Playwright 浏览器版本不匹配，用 1243 headless shell 顶替）。文档声明的数字与实测一致，没有发现夸大。

## 结论

实现与 todo2.md 的设计高度一致，行为切换是真的落地了，不是文档先行。问题不在「缺抽象」，而在三类缝隙：**文档承诺了代码没有保证的东西**、**少数死代码 / 未接线能力**、**Runtime 用并行标志位而不是类型表达会话阶段**。

不需要再加事件回放、JSON Patch、Operation、Run 或消息总线。

## 已完成且经运行验证

- Turn / Entry / Preview 已从领域模型消失（仅剩 `workspace.rs`、`models.rs` 里无关的 `Entry` 局部结构）。schema 4 拒绝旧库并要求新 data-dir，不自动覆盖。
- 领取与创建 assistant 同事务；取消后同一分支 FIFO 继续；Failed / Interrupted 后暂停；重启记 Interrupted 且不激活调度；重启不重放工具副作用。
- Fork 只新增 Branch 游标，公共前缀只有一份；重新生成 / 撤回编辑复用同一路径；Copy 独立复制并重映射全部身份，且 `copy.rs` 是纯函数。
- 私有 continuation 按 Part 保存，公开 DTO 在类型上没有 `provider` 字段；切模型用 `branches.provider_floor` 失效旧前缀。
- 图片 `Arc<[u8]>` 内存、BLOB 落库、边界 base64；Composer 支持选择 / 粘贴 / 拖拽，草稿可恢复。
- `storage/messages.rs`、`runtime.rs`、`context.rs`、`copy.rs`、`ash-core/message.rs`、`engine.rs`、`dto.rs` 的非测试部分 **0 个 `unwrap` / `expect` / `panic!`**，错误全部走 `AshError` / `AppError`，取消走 `CancellationToken`。这是本次重构最值得保留的纪律。
- 测试与被测模块同址、按可观察行为命名（`cancelling_active_turn_wakes_the_next_queued_input`、`unrelated_branches_do_not_increase_path_reads_or_copy_large_images`）。

## 文档与实现的漂移

todo2.md 是设计记录，下列条目应回写文档，否则下次review会对不上：

- `Usage`：文档写 `reasoning_tokens: Option<u64>` 与 `generation_ms: Option<u64>`；实现是 `{ input_tokens, output_tokens, generation_ms: u64 }`（`ash-core/src/conversation.rs`）。todo3 已指出，本文确认仍未改。注意 `generation_ms: u64` 使「未报告」与「0」不可区分。
- `session/cancel`：文档写 `{ message_id }`，实际 RPC 与 PROTOCOL.md 一致是 `{ session_id, message_id }`（`ash-web/src/rpc.rs` 的 `MessageTarget`）。
- `BranchQueue` / `QueueMode`：文档作为类型承诺，实现用 `Runtime` 的 `enabled: BTreeSet<SessionId>` + `order: VecDeque<SessionId>` 表达，进程内、无类型名。
- 上下文标记：文档写「改为 `source_message`、`source_part` 和 `tool_call_id`」，实现是 `<agent_message session_id="…" message_id="…">`（`ash-core/src/domain.rs`、`ash-app/src/context.rs`）。
- Part 草图：文档的 `struct Part` 漏了 `provider` 字段，`PartBody::Reasoning` 漏了 `elapsed_seconds`。
- `README.md` 仍在讲 Turn / Entry / Preview 和「Fork 复制到新 Session」（todo3 已指出，本次复核确认第 75、97、98、101、107、118、123、131、134 行依旧）。

## 命名和风格（AGENTS.md 符合度）

符合的部分：核心命名稳定且按职责（`Delivery`、`MessageResult`、`PartBody`、`ToolProgress`、`Branch::claim`、`Message::confirm`）；fmt / clippy 干净；测试命名可观察；`copy.rs`、`context.rs` 的投影是纯函数。

不符合或需要处理的：

1. **魔法数重复**：8 MiB 输入预算在 `ash-app/src/app.rs:187` 和 `ash-app/src/runtime.rs:862` 各写一遍字面量。应在 `ash-core` 定义单一 `MAX_INPUT_BYTES`。`ash-agent/src/engine.rs` 的 `MAX_OUTPUT_BYTES` 语义不同，不应合并。
2. **测试专用生产代码**：`ash-app/src/storage/messages.rs:514` 的 `history_window` 标注 `#[cfg(test)]`，只有测试调用。todo2.md「查询与写入性能」一节把「从已知锚点向父节点继续读取」当成能力，但 RPC 未暴露、客户端只做 DOM 窗口。要么接线，要么从文档删除——现在是文档承诺了不存在的能力。
3. **死协议面**：`Change::MessageDelete`（`ash-app/src/domain.rs:80`）有定义、有 DTO、客户端 `Projection` 也处理，但 Runtime 从不发布。todo2.md 说「消息 Change 只保留 message_upsert 和 message_delete」，实际只有前者。建议删除该变体，或明确保留给谁。
4. **生产热路径读环境变量**：`ash-app/src/runtime.rs:921` 的 `pause_after_claim()` 在 `dispatch` 里读 `ASH_FAULT_AT` / `ASH_FAULT_READY`。作为 fault-injection 钩子应像 `fault_fixture` 那样显式标注，否则读者会以为生产行为受环境变量影响。
5. **测试名残留旧模型**：todo3 已指出 `cancelling_active_turn_wakes_the_next_queued_input`、`saving_models_updates_the_live_catalog_and_preserves_an_active_turn`。本次复核确认仍在（`ash-app/src/tests.rs:209`、`:1305`）。行为已经换成 Message，名字还停在 turn。
6. **ts-rs 不解析 `deny_unknown_fields`**：构建期警告说明生成的 TS 契约丢掉了这条约束。要么接受并在文档说明，要么补 ts-rs 的 attribute 配置。

## Rust 特性运用

已经用得好：`id!` 宏一次生成 newtype ID 的全部能力；`Arc<[u8]>` 让图片拷贝廉价；`Option<Delivery>` / `Option<MessageExecution>` 代替布尔状态位；`copy::history` 与 `Branch::claim` 是可测试的纯事务原语；schema 用 CHECK + trigger 兜底（`message_identity_update`、`message_parent_update` 尤其到位）。

没用够、且会咬人的三处：

1. **时间戳是 `String`，单调性靠字典序**。`ash-core/src/message.rs:407` 的 `finished_at < *started_at` 和 SQL 的 `CHECK(finished_at>=started_at)` 都是字典序比较。目前只因为 `chrono::Utc::now().to_rfc3339()` 固定输出 `+00:00`、且 `'+' < '.' < 数字` 才偶然正确；一旦混入非 UTC 偏移或不同精度来源就静默判错。todo2.md 原本写的是 `Timestamp`。应做 `Timestamp` newtype（内部归一化，或直接存 epoch 毫秒 `i64`），把格式假设变成类型保证。
2. **`Part::model_items(route, protocol, model)` 的三个 `&str` 被空转使用**。`ash-agent/src/engine.rs:342` 把 `protocol` / `model` 从**被检查的那个 part 自己的 provider 数据**取出来再传回去，于是 `data.protocol == protocol`、`data.model == model` 恒真——这条路径上协议 / 模型失效检查是死代码，只剩 route 生效。历史路径（`ash-app/src/context.rs`）传的是当前请求的真实值，所以行为目前正确，但这是「API 形状诱导误用」：应把三者收成 `ProviderRoute` newtype，并让 engine 显式持有当前请求的 route / protocol / model，两条路径共用同一套真实检查。
3. **`Message` 的 13 个字段在两处字面量构造**：`ash-core/src/message.rs:260`（assistant）与 `ash-app/src/storage/messages.rs:893`（compaction system message）。与 `Message::input()` 并列补 `Message::execution(...)` / `Message::compaction(...)` 构造器，字段默认值就只剩一个来源。

todo3 指出的「`insert_message` 把 `Finished` 静默写成没有执行，Copy 因此先伪装 running 再 UPDATE」本次复核确认仍存在（`ash-app/src/storage/messages.rs:630` 起的 match，以及 `copy` 里的两段式写入）。这是第二条写入协议，与「一次确认原子写入」的设计叙述相悖，是数据流层面最实的一个缺口。

## 数据流转

主线清晰：`RPC → App::call → Command`（单一 inbox）`→ Runtime::handle → Store`（SQLite 专属线程 actor）；执行侧 `engine task → EngineEvent → Runtime → Store 事务 + Change 广播 → watcher → WebSocket → 客户端 Projection`。客户端 `web/src/state.ts` 用「完整 upsert + 按 PartId 复用旧对象」同时满足权威替换与 DOM 稳定，`<For each={ids()}>` 以 part id 为 key，这个设计成立。

不够直的地方：

1. **一个 Session 的阶段要查四张表**：`active`、`stopping`、`branch_pending`、`deletions` 四个并行 `HashMap<SessionId, _>`，再加 `enabled` / `order`。`ash-app/src/runtime.rs:786` 的 `is_stopping(&Session)` 自己是四条件或，参数却只用到 `id` / `root_id`。应收敛成 `struct SessionState { active, stopping, branch_pending, deletion }` 一张表，让「stopping 与 branch_pending 互斥」这类关系进类型；调度抽 `struct Scheduler { enabled, order }` 也正好补上文档承诺未落地的 `QueueMode`。
2. **`Reservation` 里两个不同含义的 `message_id`**：`ash-app/src/collaboration.rs:355` 存的是**属主 assistant**，而 `ash-app/src/runtime.rs:1067` 用来比对 `request.message_id`，`claim_head` 的 `reserved.contains(&head.id)` 用的又是**被预留的 user 输入**（HashMap 的键）。两个语义共用一个字段名，是本次复核里最容易滋生 bug 的一处。应改名 `owner`，并在结构体上写明「键 = 被预留输入，字段 = 属主执行」。
3. **`settle_pending` 对每条命令都置位**（`ash-app/src/runtime.rs:504`），含 `projects`、`session/read` 等只读调用，导致每次 RPC 都跑一遍 `settle()`（stopping barrier 会触发 `store.sessions` 查询）。只有能改变调度状态的命令需要置位。
4. **`drive` 循环的 `?` 把单条异常升级成进程退出**：`engine_event` 里 consumed 输入查询的 `self.store.message(id).await?`、`completed` 里的 `store.finish(...)?` 与 `.ok_or(AppError::Conflict)?`，一出错就使 `drive` 返回 Err、整个 Runtime 关闭。存储通道断开可以 fail-fast，但「某条消息状态机意外」应当隔离失败。建议区分 fatal 与可恢复。
5. **服务端缺失图片上传校验**：todo2.md 的验收标准写了「MIME allowlist、单图大小、整条 Message 大小」，实际 allowlist 与单图上限只在浏览器（`web/src/components/composer.tsx:157`）和 `ash-tools/src/image.rs`（read 工具路径）；`session/send` 侧只查总 8 MiB。CLI / agent / 测试可以塞任意 `media_type` 的假图片进 8 MiB，直到 provider 报错。应把 allowlist 与单图上限下沉到 `ash-core::Input` 或 `Runtime::send_input`，浏览器那份降级为纯 UX。

## 前端两处小项

- `web/src/components/conversation.tsx:317` 与 `:416`：每个 part 渲染时 `props.message.parts.find((p) => p.id === id)!`，O(n²) 且非空断言；`:228` 的 `facts.messages.get(id)!` 同理。改为 `createMemo(() => new Map(parts.map((p) => [p.id, p])))` 即可同时消掉 `!`。
- `web/src/state.ts` 的 `Projection.put` 用 `JSON.stringify(old.body) === JSON.stringify(part.body)` 决定是否复用 Part 对象以保 DOM 身份。方向正确，但每次流式 upsert 都对每个 part 做整体序列化比较，长工具输出下是每帧固定成本。可先比 `kind` 与长度再决定深比较。

## 建议的修复顺序

保持现有可观察行为，不引入新协议或新事实源。前六项都是小改动，各自对应一条「文档承诺了但类型 / 代码没保证」的缝隙：

1. `ash-core` 定义 `MAX_INPUT_BYTES`，替换 `app.rs:187` 与 `runtime.rs:862` 的字面量。
2. `Reservation` 字段改名 `owner` 并补注释；顺手把 `is_stopping` 的参数收成 `SessionId`。
3. 图片 MIME allowlist 与单图上限下沉到 `ash-core` / `Runtime::send_input`。
4. 让 `insert_message` 能写入任意合法 `Message`（含 `Finished`），读行与写行共用同一套列映射，Copy 不再演 running-then-finish；`"queued"` / `"claimed"` 等字符串只出现一次。（todo3 同）
5. `Timestamp` newtype 取代裸 `String` 时间比较。
6. `ProviderRoute` newtype 收拢 `model_items` 的三个 `&str`，让 engine 传当前请求的真实 protocol / model。
7. 处理死代码：删除 `Change::MessageDelete`，`history_window` 要么接线要么删除，并同步 todo2.md 与 README。
8. 只有改变调度状态的命令才置位 `settle_pending`；区分 `drive` 循环里 fatal 与可恢复错误。
9. `conversation.tsx` 的 part 查找改 Map，去掉 `!`。

价值最大但改动面也最大的一项单独成轮：把 Runtime 的四个并行 Map 收敛为 `HashMap<SessionId, SessionState>`，调度收敛为 `Scheduler`（即文档里的 `QueueMode`），并按职责把 1748 行的 `runtime.rs` 拆成调度 / 分支切换 / 生命周期子模块。

## 不改的边界

- 不恢复 Turn / Entry / Preview，不加 Part delta、事件回放或消息总线。
- 不把 `QueueMode` 持久化；重启后全部暂停仍是正确行为。
- 不把前端 DOM 窗口变成服务端历史淘汰。
- 不自动迁移旧 schema。
- 不在没有 Provider 适配器、schema 和公开 DTO 配合的情况下单独给 `Usage` 加 `reasoning_tokens`。
