# 受信程序协作入口

`ash_app::App::collaboration(owner_session_id, source_item_id)` 为持有 App 的受信 Rust 程序构造
字段私有的 Session 范围操作句柄。程序与模型工具共用创建、投递、关系检查、等待及中断内核，不伪造
ToolContext、活动执行或工具 Part，不另建 Scheduler。公开示例使用临时 SQLite 和确定性模型：

```sh
cargo run -p ash-app --example collaboration
cargo test -p ash-app --lib operations
```

## 身份和权限

构造句柄所用 source 是 owner 的真实已接受用户输入 `ItemId`；内部归因使用
`ItemRef { session_id, item_id, content_index: None }`。它表示因果来源，不证明请求由模型生成，
也不是授权凭据。受信权限来自程序持有 App；此入口不向 RPC 客户端开放，不将外部传来的
Session／Item ID 自动升级成受信调用者。

内部 `Invocation::Tool` 继续要求活动 execution、取消状态和 Stop 检查，并以
`InvocationRef { session_id, turn_id, tool_item_id }` 记录工具调用来源；模型提供的参数不能赋予
宿主权限。`Invocation::Host` 每次重新检查 owner／source 是否存在和所属关系。宿主代表 Session
委派，因此沿用 Agent 来源投影；操作
ledger 明确保存宿主操作身份，不创建虚构模型调用历史。若未来需要独立 Host 作者展示，须另行设计
来源与协议，不能把当前展示当成模型生成证明。

- 只有根 Session 可创建直属子或派发 Followup；Profile 只开放 Default／Explore／Review。
- Followup 为直属子排入新任务，不中断当前执行；Inject 仅投递给父或直属子，不启动空闲执行。
- `list()` 只返回自身、父和直属子；可见不等于可控制无关 Session。
- 创建数量、同项目默认环境、子模型默认、原始 Bot request_id 与报告路由沿用现有契约。
- 暂停／禁用／Stop 屏障不因新宿主创建或派任务解除；查询、等待及原请求重放也不解除屏障。
- 普通会话报告仍 Inject，Bot 必要终态仍 Followup。来源引用、模式和启动资格不混同。

## Typed 操作

| 操作 | 输入与结果 | 主要边界 |
| --- | --- | --- |
| `create` | OperationId、CreateAgent → AgentReceipt | name、Input、内置 Profile、可选 request_id；创建／首输入／Bot 关联原子确认 |
| `followup` | OperationId、target、AgentTask → AgentReceipt | 固定 Followup，复用 Session 上下文，不能重定向旧任务路由 |
| `inject` | OperationId、target、Input → AgentReceipt | 固定 Inject，不授予启动许可，不接受任意伪造来源 |
| `list` | → Vec\<SessionView\> | 读取关系内事实，不消费报告、不启动工作 |
| `wait` | WaitAgents、CancellationToken → WaitResult | 有界、进程内、可取消；不给订阅者确认控制权 |
| `interrupt` | OperationId、target → () | 绑定接受时的 execution，复用停止屏障并等待收尾 |

接受收据只证明操作已持久确认，不证明输入已被消费、模型已执行、任务完成或目标仍存在。
`AgentReceipt` 的 `agent_id` 是目标 Session，`input_item_id` 是原始输入 Item；Channel 接收返回的
`ChannelReceipt.input_item_id` 同样是输入 Item，而非执行 ID。需要读取时可用
`app.item(receipt.input_item_id)`；执行身份则使用实际 Turn 的 `TurnId`／`TurnRef`，不得将输入
Item ID、工具 Item ID 或 Turn ID 互相当作同一身份。工作流持久等待与业务结果／Artifact
属于后续能力，不能由一个临时 Future 冒充。

以下片段假定 `app`、owner Session 和其选中 Branch 已由受信程序创建；完整可运行版本见
[`collaboration` 示例](../crates/ash-app/examples/collaboration.rs)。

```rust
use ash_app::{AgentProfile, CreateAgent, OperationId};
use ash_core::ItemId;

let source = ItemId::new();
let branch = app.session(owner).await?.session.selected_branch_id;
app.inject(branch, source, "比较两种方案".into(), None).await?;
let host = app.collaboration(owner, source).await?;
let operation = OperationId::new(); // 可恢复调用须先持久保存
let request = CreateAgent {
    name: "reviewer".into(),
    input: "检查方案 A".into(),
    profile: Some(AgentProfile::Review),
    request_id: None,
};
let receipt = host.create(operation, request.clone()).await?;
assert_eq!(host.create(operation, request).await?, receipt);
let input_item = app.item(receipt.input_item_id).await?;
// input_item.turn_id 是当前持久归属；它不是 receipt.input_item_id。
```

## 幂等和恢复

`OperationId` 由调用者分配，作用域为 `(owner_session_id, operation_id)`。请求中保存真实 source、
操作种类、目标、完整输入、Profile 选择和 Bot request_id；同身份同参数返回原收据，改参数返回
Conflict。调用者在可恢复外部流程中需先保存 OperationId，再调用，不能丢回复后分配新 ID。

`host_operations` 是操作接受记录，不是第二份执行日志。它与创建／首输入或投递／Bot
任务关联同事务写入；重放先查原事实，不重新解析今天的模型默认，不因目标切换 Branch 而转投。
宿主调用键与工具调用的 `InvocationRef` 分别保存，`agent_creations` 不把 OperationId 塞入假工具 Item。
Bot 子任务的 `request_id` 是原始请求的 `ItemId`；报告仍归属于该原请求，不以子任务输入或执行
Turn 替代它。

保证保留至 owner 被永久删除；删除 target 不删除 owner 的收据。重放不会重建已删子、不重复占
名额、不唤醒旧队列；原收据可以指向已经删除的目标，读取时明确 NotFound。owner 删除后旧句柄
失效，不能声称永久去重。重启保留接受事实，但不重建自动运行资格或已认领任务的外部副作用。

中断记录保存接受时的 execution（`TurnId`）。重复请求只收尾该 execution，不能取消后续新任务。
`App::stop(root_id)` 作用于根 Session 树并等待活动执行收尾；它保留待处理输入，不把取消当作消费。
文件和网络效果仍不能由 SQLite 回滚，取消和中断不是补偿授权。

## 等待、关闭和资源

宿主等待登记与工具 execution-scoped wait 分开，宿主等待不伪造当前 execution，也不计入 Runtime
为“正在等待的活动 Session”提供的并发扣减。等待不持有普通工具／模型许可，最多 128 个宿主等待；
已 drop 的接收端在容量检查前回收，不让无效登记造成假性过载。

等待集合在注册时固定；返回部分就绪后再等待剩余目标，或重新选择默认集合。超时沿用 1—300 秒，
取消等待不取消子任务。owner 删除、宿主关闭、失效来源和取消有明确结束，不能挂起命令分发。
重启不恢复进程内等待，持久 Workflow 后续须保存自己的业务条件和恢复关联。

## 迁移与验证

当前持久模型为 Turn／Item、schema 35。启动在持有目录锁时自动识别、备份并迁移受支持的旧库；迁移
成功才进入恢复。也可以用 `ash-migrate` 停机预检或指定备份路径。版本范围、旧 Bot 策略变化和恢复边界
见 [MIGRATING](../MIGRATING.md)。

定向测试覆盖重复／改参／丢回复、默认模型改变后重放、Branch 切换、target 删除及重启、关系越权、
Bot 原请求路由、Stop 与旧中断、可取消等待、owner 删除和容量／许可释放。公开例子完成并行创建、
投递、查询、等待与中断；这不等于 Workflow／Goal、深层拓扑或跨 Session 的工作区权限已交付；已有 Project 执行位置现可用 [create_in_workspace](workspaces.md) 显式绑定，不扩大协作控制域。
