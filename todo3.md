# Message + Part 评审（对照 todo2.md 与 AGENTS.md）

评审对象是 2026-10-20 已接入生产路径的 Message / Part / Branch 实现，不是设计稿本身。结论来自核心类型、schema、Store、Runtime、协议边界和前端事实源；没有重跑 workspace 测试。

## 结论

行为切换已经落地，但没有严格达到 `AGENTS.md` 要求的「非法状态不可表达」和「小函数、数据流直白」。

不需要再加事件回放、JSON Patch、Operation、Run 或消息总线。缺的不是抽象，而是把已经存在的不变量从 SQL 触发器和 Runtime actor 标志位收回到类型和一条写入路径里。

## 完成度

生产路径已经切到 Message / Part / Branch：

- Turn、Entry、Preview 不再是领域模型。schema 4 拒绝旧库，不自动覆盖。
- 领取与创建 assistant 同事务；取消后继续 FIFO；Failed / Interrupted 暂停队列；重启记 Interrupted 且不激活调度。
- Fork 只新增 Branch 游标；重新生成和撤回编辑复用这条路径；Copy 独立复制并重映射引用。
- continuation 按 route / protocol / model 匹配，切模型用 `provider_floor` 失效旧前缀，公开 DTO 没有 `provider` 字段。
- 图片以 `Arc<[u8]>` 保存，SQLite 用 BLOB，Web DTO 在边界做 base64。Composer 有选择、粘贴、拖拽。

尚未对齐：

- `README.md` 仍在讲 Turn / Entry，以及「Fork 复制到新 Session」。`PROTOCOL.md`、`MIGRATING.md`、`DESIGN.md`、`COLLABORATION.md` 已经切换，用户文档没有。
- 设计里的 `Usage.reasoning_tokens` 和 `generation_ms: Option<u64>` 没有落地。现在 `generation_ms` 是 `u64`，未报告和 0 无法区分。Provider 适配器也只读取 input / output tokens。
- `QueueMode` 没有类型。调度是 Runtime 里按 `SessionId` 保存的 `enabled` 集合，进程内、且只覆盖当前选中分支。和「只有选中分支会跑」在今天等价，但不是设计里的 `BranchQueue`。
- 前端事实源已经是 `Map<MessageId, Message>`，但 `web/src/components/conversation.tsx` 仍用 `allEntries`、`data-entry`、`Step`。这是命名残留，不是第二套模型。

测试名也还停在旧模型上，例如 `cancelling_active_turn_wakes_the_next_queued_input`、`saving_models_updates_the_live_catalog_and_preserves_an_active_turn`。`AGENTS.md` 要求测试名描述可观察行为。

## 命名和风格

核心名字大体稳定：`Delivery`、`MessageResult`、`PartBody`、`ToolProgress` 按职责命名。跨层不一致的是 `MessageExecution` / 公开 DTO 的 `Execution`，以及 Runtime 的 `Active` / 设计里的 `ActiveExecution`。

风格没有守住「小函数、一个函数只做一件事」：

- `crates/ash-app/src/runtime.rs` 的 `impl Runtime` 约 1400 行。`handle` 一个 match 约 250 行，`settle`、`send_input`、`completed`、`engine_event` 都超过 40 行。
- Store 把不少 SQL 压成超过 300 字符的单行，例如 `crates/ash-app/src/storage.rs:535` 的 `queued_count`，以及 `messages.rs` 里的 `insert_message`、`finish`、`copy` 更新语句。
- 字符串本身超过 `rustfmt` 宽度后，整句不再被格式化，所以 `move|c|c.query_row(...)` 能通过 `cargo fmt --check`，但不符合仓库要求的可读性。

## Rust 特性

用得好的部分：投递、执行、Part、工具进度都是 enum；图片是 `Arc<[u8]>`；取消是 `CancellationToken`；Store 用事务而不是事后补状态。`ash-app` 的存储和 Runtime 路径里没有 `unwrap`。公开 DTO 在类型上没有 provider 字段，不是序列化后再手工删。

没用够的地方更关键。`Message` 把角色约束退化成三个 `Option`：

```rust
// crates/ash-core/src/message.rs
pub struct Message {
    pub queue_order: Option<QueueOrder>,
    pub queue: Option<Delivery>,
    pub execution: Option<MessageExecution>,
    // ...
}
```

`validate()` 在运行时补编译器本该做的事，而且字段全是 `pub`，调用方可以绕过它。时间也是 `String`，单调性靠 RFC3339 字典序。设计文档接受了扁平 `Message`，但实现没有再用类型把构造窗口收紧。

写入路径还丢了穷尽匹配：

```rust
// crates/ash-app/src/storage/messages.rs
let (execution, started) = match &m.execution {
    Some(MessageExecution::Running { started_at, .. }) => (Some("running"), Some(started_at)),
    _ => (None, None),
};
```

`Finished` 被静默写成「没有执行」。Copy 因此必须先伪装成 `Running` 插入，再 `UPDATE` 成结束态。这是第二条写入协议，不是同一条数据流。`message_row` 和 `insert_message` 也各自手写一遍 `"queued"` / `"claimed"` / `"consumed"` / `"withdrawn"`。

## 数据流

概念边界是清楚的：历史是 `parent_id`，内容是 `parts`，队列是 user `Delivery`，执行结果是 `Execution`，临时尾部只活在 `Active.temporary_parts`。schema 触发器是最稳的一层：父边不可改、同 Session 只能有一个 `running`、已结束消息拒绝 Part、用量不能下降。

运行时数据流不够直。调度状态拆在 `enabled`、`order`、`schedule`、`stopping`、`branch_pending`、`settle_pending` 里。今天安全，是因为只有 Runtime 这一个 actor 会改选中分支，而且切换前会 `disable`。这个不变量没有落在一个类型上。后面只要有一条路径改了 `selected_branch_id` 却忘了暂停，就会把另一个分支的队列领走。`claim_head` 会拒绝非选中分支，所以这是调度正确性依赖调用顺序，不是类型保证。

流式也是三处策略叠在一起：Runtime 每 50ms 发完整 Message，客户端 `Projection.put` 再用 `JSON.stringify` 决定是否复用 Part，同时还丢弃「已结束后又变回 running」的更新。权威替换本身是对的，但这三层都不在类型里。

## 收紧项

按收益排序。每一项都保持现有可观察行为，不引入新协议或新事实源。

1. 让 `insert_message` 能写入任意合法 `Message`，包括 `Finished`。Copy 不再演一遍 running-then-finish。读行和写行共用同一套列映射，`"queued"` / `"claimed"` 只出现一次。SQL 按语句拆开，恢复 rustfmt 能处理的宽度。
2. 用角色 enum 替换 `queue` / `execution` 的可选组合，至少把构造收成私有函数，外部只能通过 `Message::input`、`Branch::claim`、`confirm`、`finish` 得到合法值。数据库 CHECK 继续当最后一道门，不要当唯一一道门。扁平公开 DTO 可以保留。
3. 把会话调度收成一个 enum，例如 `Paused | Ready | Stopping`。`queued_count` 已经只数选中分支，这个 enum 应明确 Ready 只作用于当前选中分支。切分支、stop、失败和重启都只改这一个状态。
4. 提交前的体积检查不要 `serde_json::to_vec(&parts)`。`Arc<[u8]>` 会变成 JSON 整数数组，和输入侧已经避开的问题是同一类。`Input::byte_len` 的算法可以直接复用到 Part。
5. 删掉 README 和仍以 turn 命名的测试说法。前端的 `Step`、`conversation-entry`、`data-step` 仍被样式和浏览器测试使用，不能当死代码删。只清掉没有读者的旧属性，见下面「冗余」。

`Usage` 是否补 `reasoning_tokens` 和可选 `generation_ms` 是产品决定，不是这次正确性缺口。若要补，必须同时改 Provider 适配器、schema 和公开 DTO，不能只在核心类型上加字段。

## 不改的边界

- 不恢复 Turn / Entry / Preview，不加 Part delta、事件回放或消息总线。
- 不把 `QueueMode` 持久化。重启后全部暂停仍是正确行为。
- 不把前端 DOM 窗口变成服务端历史淘汰。
- 不自动迁移旧 schema。
- 不删 `Step`、`conversation-entry`、`data-step`。它们仍是渲染和浏览器回归的钩子。
- 不合并公开 DTO 与核心 enum。协议边界再写一遍是有意的。

## 冗余

下面是第二轮扫到的死代码和重复路径，不是设计上还需要的第二层。Turn / Entry 作为领域类型已经不在。

死代码：

- `crates/ash-app/src/storage/messages.sql` 的 `messages_source` 索引没有任何查询使用。Agent 输入是在内存里按 `source` 过滤的，这个 JSON 索引只增加写入成本。
- `web/src/components/conversation.tsx` 同一节点上的 `data-entry` 和 `data-message` 是同一个 id。测试用的是 `id` 和 `data-step`，`data-entry` 没有读者。
- 同一节点上的 `data-kind="input"|"output"` 也没有样式或测试使用。角色已经在 `role` 和 class 上。

重复路径：

- `prepare_branch` 先检查 assistant / user 角色、祖先和 revision，`regenerate` / `edit` / `fork_in` 在真正写入时又检查一遍。预检是为了取消前拒绝，但角色和祖先判断被抄了两份，两边以后会分叉。
- `insert_message` 不能写 `Finished`。Copy 只好先插成 `Running`，再 `UPDATE` 成结束态。同一条消息有两条写入协议。这一条已经在收紧项 1。
- `crates/ash-app/src/context.rs` 手写了 `<agent_message>` 包裹，`ReceivedInput::model_input` 已经有同样的标签。来源消息和工具结果里的收到消息，格式现在是两处维护。

`history_window` 只在测试里，而且已经是 `cfg(test)`，不算漏删。
