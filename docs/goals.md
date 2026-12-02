# 可选 Goal 状态：事实不等于续跑许可

Goal 是一个根 Session 的可选、带修订的目标事实。普通请求无需创建 Goal；不把所有用户约束
结构化，也不把固定步骤改写成目标循环。当前交付**状态服务、可信操作、模型投影和显式有限续跑**。
续跑资格只在进程内，不是持久Workflow、目标费用账本或独立验收器。
当前默认 Store／Runtime 已使用 **schema 45 的 Turn／Item 事实，WebSocket 为 RPC20**；
Goal 引用不再使用旧 Message／Part 身份。升级前提见[迁移指南](../MIGRATING.md)。

## 绑定与生命周期

- 每个根 Session 最多一个当前 Goal，普通根和 Bot 根均可由可信 App/RPC 操作管理。子 Agent
  不能拥有、查询或修改父 Goal，也不因在同一工作区而获得权限。
- Goal 绑定 Session，不绑定 Branch。Fork、Edit、Regenerate、分支选择仍使用当前 Session
  的目标；不从某条旧历史恢复旧目标。Copy 不复制 Goal 或其 tombstone，目标副本初始为空；
  复制的旧历史保持原样，下次正常准备撤销旧 Goal 投影。
- `Create` 默认 Paused；`Activate` 只设持久 Active，**不调用 Scheduler、enqueue 或 Resume**。
  重开可读到 Active，但没有执行许可或自动输入。暂停、阻塞、完成、清除同样不取消当前执行，
  不撤销已经开始或同一并发批次的工具效果。取消执行／Stop 与 Goal 状态是独立操作。
- Completed 只表示有来源的**完成主张**及引用，不是 independently verified，也不等于测试／
  审查通过。Git 内容版本、Artifact、独立验证与受管资源租约仍未实现。

## 共享操作

公开 Rust API：

```rust,no_run
use ash_app::{App, GoalAction};
use ash_core::SessionId;

async fn configure(app: &App, root: SessionId) -> Result<(), ash_core::AshError> {
    let current = app.goal(root).await?;
    let goal = app.update_goal(root, current.revision, GoalAction::Create {
        content: "Inspect this project and record evidence".into(),
    }).await?;
    app.update_goal(root, goal.revision, GoalAction::Activate {}).await?;
    // Explicit followup/Resume remains necessary; Activate does not start a model.
    Ok(())
}
```

`GoalRecord<Reference> {session_id,revision,goal,updated_by}` 是当前权威读模型；
`GoalRecord`、`Goal`、`GoalState` 的默认引用类型均为 `ash_core::Reference`。`goal` 为
`Goal {content,progress,state}` 或 None。首次无记录 revision 为0。成功更新都递增 Goal 修订，
不修改 Session 修订、模型、队列或历史。过期 expected_revision 返回 Conflict；不要在未知结果后
盲重试写入，先读当前事实核对。没有额外操作收据或“永久 exactly-once”保证。

操作共用一个 Runtime→Store CAS 事务：

| JSON action.kind | 内容与效果 |
| --- | --- |
| create | `{content}`，只能在无当前目标时创建，初始 Paused、progress为空 |
| edit | `{content}`，内容改变则清 progress 并回到 Paused；规范化后内容相同则保留状态／进度，修订仍增加 |
| progress | `{progress}`，记录当前进度，不从自然语言推定状态或验证结果 |
| pause / activate | 无额外字段，仅设置 Paused / Active 事实 |
| block | `{reason}`，设置 Blocked 原因 |
| complete | `{claim,evidence}`，设置 Completed 主张及最多16个 `Reference`，逐项校验证据 |
| clear | 无额外字段，清当前 Goal、保留修订 tombstone，不删除会话历史 |

清除后再次 Clear 返回 Conflict；在 tombstone 的最新修订上 Create 可重建目标，旧修订不能
利用 clear/recreate ABA 覆盖新状态。content最多16KiB UTF-8，progress、reason、claim各4KiB；
必要文本非空，progress可清空。完整 GoalRecord JSON（含修订、来源和证据）还须不超过64KiB，
在SQL写入前计长；JSON转义膨胀或字段组合超限返回PayloadTooLarge，原状态／修订不变，保证
工具返回的机器记录不被64KiB文本预算截断。投影仍受现有上下文／传输上限，不静默截断。
当前只保留最新 Goal 与最后操作来源，不建立额外完整 Goal 事件日志。

完成 evidence 使用 typed `Reference`，范围为当前根及其直属子，提交时在同一 Store 事务中
校验真实身份、所属 Session 和可用边界：

- `Turn {target: TurnRef {session_id,turn_id}}` 引用真实 Running／Finished 执行；Pending／
  Withdrawn 不可作证据。引用执行身份不等于断言其中所有内容已确认，更不等于验证成功。
- `Item {target: ItemRef {session_id,item_id,content_index}}` 引用已确认 Item；可选
  `content_index` 必须精确落在 Message 内容或成功工具结果的附件范围。输入 Item 还必须已被
  `consumed_through` 覆盖，仅准入但尚未接受的初始输入不足以作证据。未完成工具、仍 Running
  的 Summary、队列／撤回输入及不存在的内容索引拒绝；运行中已确认内容不必等整个 Turn 结束。
- `Selection {session_id,items}` 是非空的精确 Item 选择，每一项分别验证；不建立第二内容所有者。
- `Slice {session_id,cursor}` 保留精确 `ThroughItem`／`EndOfTurn` 边界，必须能由该 Session
  某条持久 Branch 的真实 head／fork 前缀证明可见。`ThroughItem` 的末项也须已确认；固定
  `EndOfTurn` 必须已 Finished。切换 selected branch 不会自动使另一持久分支证明的旧引用失效，
  也不能把被截断的前缀拓宽成整个 Turn 或后续 suffix。
- `Invocation {target: InvocationRef {session_id,turn_id,tool_item_id}}` **仅表示调用来源，
  不能作为 Completed evidence**；不能因为工具 UUID 存在就冒充已确认 Item。

伪造所属关系、跨根引用及不可证明的边界均拒绝。证据可用性不承诺跨引用会话永久删除仍保持；
不把轻量引用当 Artifact 保留／验证契约。准确 JSON 结构见[协议](../PROTOCOL.md)。

## RPC 与工具

当前 RPC20 保留两个状态方法（首次新增于 RPC13）及续跑方法（首次新增于 RPC14）：

```json
{"method":"goal/read","params":{"session_id":"<root UUID>"}}
{"method":"goal/update","params":{"session_id":"<root UUID>","expected_revision":"0","action":{"kind":"create","content":"Inspect this project"}}}
```

RPC 的 GoalRecord.revision 与 expected_revision 都用十进制字符串，避免 JS 整数丢精度。
程序 API／工具 JSON 使用 Rust u64 数字。用户控制面不接受伪造 updated_by；它和既有 App/RPC
一样是可信本地控制面，不是新增多用户认证服务。

默认内置 Harness 为根提供 `read_goal({})`、
`update_goal({expected_revision,action})`，经现有严格 Profile 选择；自定义 Harness 不强制注入。
Bot／explore／review 等既有严格工具名单不会自动扩张，能看到 Goal 不等于有更新工具。默认来源
标识 `goal` 和工具名 read_goal/update_goal 现由本功能使用；现有 with_extensions/with_tools 若
占用同名会按既有唯一性校验明确失败，应改名或使用不自动装配内置源的 custom Harness，
不会静默覆盖自定义实现。模型
参数不能指定 caller 或目标 Session；工具从可信 ToolContext 取当前根，重查活 execution、
取消／Stop 和 Goal 修订。读写都不持普通工具许可，不等待子任务。

工具 `updated_by` 是可信 `ToolContext` 产生的 `Reference::Invocation`，保留 Session、Turn
及工具 Item 身份；它是 **attribution，不是证据或执行 authority**。领域 Goal 事务可能在
整个工具批次的结果确认之前已接受，甚至后续结果确认失败；此来源不保证工具 Item 已进入
确认历史。不会为“来源已确认”伪造 Running Item 或修改引擎确认顺序。人／程序操作的
`updated_by` 为 None，不从请求正文推断身份，也不因有来源引用授予额外权限。

## Context 与确认

内置来源 `goal` 只拥有 `Section(goal,current)`。Start、ModelRequest及批前 before_tools 读取
当前结构化 Goal；更新和撤销仍经引擎候选→确认→安装，历史冻结的 `ContextBaseline`／Items 不回写。
来源本身只观察，不改变目标或启动工作。Goal操作是否可接受仍由最终 CAS／权限检查决定，
不能用“模型看过这个修订”替代提交校验。

批前已观察到的 Goal 变化沿现有整批拒执行规则重新决策；**同一批的 update_goal 与 write/bash
可以并发**，变化不取消已开始效果。下一正常准备边界投影新事实；同修订的并发 Goal mutation
至多一胜。压缩在摘要生成后先应用既有覆盖游标，再以ModelRequest边界重读结构化Goal等动态
来源，将其与刷新后的工具定义一起验证，与Summary/新baseline一次确认。摘要正文可保留旧
目标叙述，但不是Goal权威；旧已确认 Items 不回写。人工输入/编辑撤grant，已接纳执行可收尾，
不把压缩当新自动轮，也不以重开/摘要推断授权。相关压缩竞态与限额组合有公开回归，不把
有限轮数当完整BUDGET共享账本。

Goal没有专用推送、Web编辑面板或CLI交互页；RPC操作返回当前事实，另读用goal/read。不为了本
阶段增加全局刷新、观察Scope或第二调度器。

## 显式有限续跑

普通**非Bot根**可通过可信App/RPC显式arm；Bot有自己的启停/渠道调度，本阶段不叠加第二套
自动资格。模型没有arm工具。持久Active仍只是状态，read、observe、普通Resume、重开都不
产生续跑资格。新 grant 要求当前Goal Active、预期修订匹配，Session/产品/资源项目未归档，
不在Stop/分支屏障中且根队列未暂停；此前Stop造成的暂停需先显式Resume，不由arm暗中解除。
已有armed或仍有旧自动轮在途时拒绝覆盖，不能重置额度绕过进行中的轮次。

```rust,no_run
use ash_app::{App, GoalPolicy};
use ash_core::SessionId;
async fn authorize(app: &App, root: SessionId) -> Result<(), ash_core::AshError> {
    let goal = app.goal(root).await?;
    app.arm_goal(root, goal.revision, GoalPolicy {
        max_rounds: 2, max_stalled_rounds: 2, max_seconds: 60,
    }).await?;
    app.drain(root).await?;
    let _final_status = app.goal_continuation(root).await?;
    Ok(())
}
```

- `max_rounds` 为1—16，`max_stalled_rounds` 为1—max_rounds，`max_seconds` 为1—3600，均显式
  传入。授权时长用单调时钟，只限**新准入**，不强停已接纳执行。模型许可另有120秒获取上限。
- `goal_continuation` 返回可选 `GoalContinuation {session_id,goal_revision,policy,rounds_started,
  stalled_rounds,in_flight,status}`；`in_flight` 是 `TurnId` 或 None，不是原输入 `ItemId`。
  status为armed或disarmed{reason}；重开为None，不从历史猜旧grant/剩余额度。
  读取不续期。`disarm_goal`只撤未来，不取消当前执行，None也不创建授权。
- RPC方法为 `goal/arm {session_id,expected_revision:string,policy}`、
  `goal/disarm {session_id}`、`goal/continuation {session_id}`；响应Goal修订仍是字符串。
  当前没有Goal续跑UI按钮或专用推送，客户端用操作响应／按需读取，不从消息标题重建资格。
  arm没有额外OperationId收据：在旧grant结束后再次arm是**新授权**而非幂等重放。回复未知时
  先读continuation/历史核对，不盲重试；重启后None只表示当前无授权，不能推定旧轮次没执行。

Runtime先处理普通调度，并在每根及最终认领前检查已缓冲人工/控制命令。整个root树仍有执行
或后代排队输入时只等待、不扣轮数；包括非选中分支队列，保守阻止越过旧工作。根有人工输入、
startable输入或非选中分支输入也等待；只有当前分支的Inject协作进度/完成/取消报告可留给
下一自动轮接收。人工Inject不会因此偷启动，需原显式Resume/Followup等；例子不能用清队列
替代这个契约。到期检查不依赖命令通道空闲，避免持续读取无限延长授权。

最终Store事务重验Goal修订/Active、原Branch、角色/归档、完整树idle、队列及deadline，再
原子提交带 `MessageSource::Goal {revision}` 的 canonical 输入 Item 及其 Followup 提交事实，
并把对应真实 Turn 从 Pending 准入为 Running。原输入身份是 ItemId，执行／grant 在途身份是
TurnId；模型内部即使投影为 user role，也不改变其 Goal 来源或变成人类请求。不会为版本身份
另建冗余 ledger。失败/过期整个事务回滚，未准入不耗轮数；已准入才 `rounds_started+1`。
崩溃时原 Running Turn 恢复为 Finished／Interrupted，原输入仍属于该 Turn，不留可被重启／
Resume 误启动的 queued“继续”。期间刚到、尚未被宿主接受的新 IO 不承诺能预知；
已缓冲请求在新准入前让行，不撤销已接纳的外部效果。

- 每轮EndTurn/Yield后仅比较结构化progress是否变化；没变则stalled+1，变化则归零。可以主张
  进度但这不是独立质量证明；始终另有总轮数上限，不能靠循环改progress无限续跑。
- 轮数耗尽、连续无进展、到期或失败/取消/中断/截断都会撤未来资格并明确原因，等待人工。
  **不擅自修改Goal为Blocked或Completed**，Active事实可保留；可信调用方可另行Block或显式
  给予一份新有限授权。Completed轻量主张仍由原Goal操作完成，不被限额判定覆盖。
- 只允许**当前授权中精确 `in_flight: TurnId`**发出的Goal Progress更新前移grant修订。其他
  Goal操作（包括同内容Edit/Activate、外部Progress）撤授权；旧修订工具仍由CAS拒绝。
  新鲜人工输入作用于根或子都会按root撤资格；冲突、精确重放和撤回不恢复/误撤后来授权。
  活动取消、Stop、实际分支变更/归档、删除和关闭也撤权；no-op/幂等分支重放不造新效果。
- Fork/Edit/Regenerate/选择实际分支保留Session当前Goal，但撤原grant。Copy既不复制Goal也不
  复制grant，源Copy读取不修改源grant。重启无grant；late回调不能碰新grant或增加其计数。
- `drain(root)`等待这份有限链及既有活动/调度收尾，预算/到期撤权后仍唤醒收尾；不会因为
  定时器已经移除而永挂。子报告/人工队列仍遵守原drain定义，不把它当“队列必已清空”。

轮数是自动根执行的**准入数**，不是适配器attempt、子任务数、Token或费用；一轮可以有多个
工具/模型重试/摘要，也可派子。此有限策略没有跨层共享成本账本、精确计费硬上限、独立
验证器或持久Workflow；这些BUDGET/RESULT/Git契约继续保留，不能由本地统计推定完成。

## 存储、升级与示例

当前 schema 45 的 `goals(session_id,revision,goal,updated_by)` 保存 `Reference` 形态的事实；
默认 Store／Runtime 已与 Turn／Item 联合切换，不是候选库或第二 Runtime。grant／计数仍只在
进程内，升级、正常重开和历史读取均不恢复续跑资格。当前 RPC20 明确拒绝 RPC19 及更早客户端，
前后端必须一起升级。

### 历史 schema26／27 与当前升级路径

schema26 首次新增 Goal 表。历史 schema27 保持该关系表不变，因新增
`InputOrigin::Goal {revision}` payload 而提高旧 Message／Part 读者的兼容门槛；这是历史记录，
不是当前的在线来源类型。旧 schema 必须停服并显式离线迁移；启动不会自动迁移。

停止使用明确目标目录的全部 Ash 宿主及外部 SQLite 客户端后，旧库须按
[迁移指南](../MIGRATING.md)的官方链逐级到 schema27。以下仅展示历史 25→26→27 步骤；
**完成这些脚本后仍不能直接用当前 App 打开**：

```sh
python3 scripts/migrate-schema26.py --data-dir /explicit/stopped/data
python3 scripts/migrate-schema26.py --data-dir /explicit/stopped/data --apply
python3 scripts/migrate-schema27.py --data-dir /explicit/stopped/data
python3 scripts/migrate-schema27.py --data-dir /explicit/stopped/data --apply
```

到达受支持的 schema27 后，再执行正式 27→28→35→40→41→42→43→44→45 预检及显式应用：

```sh
cargo run -p ash-migrate --locked -- --data-dir /explicit/stopped/data
cargo run -p ash-migrate --locked -- --data-dir /explicit/stopped/data --apply --backup /explicit/new-backup.sqlite3
```

`--apply` 必须同时指定 `--backup`；备份须为不存在的新文件，父目录须已存在，没有默认数据
目录。历史脚本沿用锁、0600 备份、事务／外键／完整性检查；正式离线迁移将冻结解码的旧
事实转换为目标库、完整回读校验后原子替换，不是保留旧表的在线双写。未知 DDL、无法证明的
身份／引用拒绝，不能只改版本号。停机、备份、失败状态与恢复边界以[迁移指南](../MIGRATING.md)
为准；迁移本身不运行 recovery 或授予执行权，之后正常启动才处理遗留 Running／Sending。

### 确定性示例与回归范围

```sh
cargo run -p ash-app --example goals --locked
cargo run -p ash-app --example goal_continuation --locked
cargo test -p ash-app --test goals --test goal_continuation --test goal_compaction --locked
```

示例只用临时数据和确定性模型，明确 Activate 后零调用、显式输入后才执行一次，用已确认
Item 引用提出完成主张，Clear 后历史仍完整。续跑例子无普通 Followup，只在显式 arm 后完成
两轮、四次适配器调用，到 RoundLimit 撤资格；typed Goal 输入 Item 保留在对应 Turn 历史。

本次确定性回归已实际通过：`goals` 7／7、`goal_continuation` 9／9、`goal_compaction` 4／4
（运行记录 `/tmp/ash-turn-cutover-workspace-acceptance.log`）。范围包含修订／tombstone、
状态与来源、显式有限准入、压缩期间 Edit／Block／Clear／Complete 的最新完整 Goal 基线、
人工输入优先、摘要失败不等于完成，以及重开不重建 grant。这些结果不代表整个 workspace
已验收、真实 provider 已验证，或已获授权迁移任何用户数据库。

## Turn／Item 引用转换与现行事实

schema27 的旧 `MessageRef` 只由离线冻结解码器读取；目标 `GoalRecord<Reference>` 保留修订、
tombstone、全部状态及正文／进度，引用与 Turn／Item 身份映射一致。`updated_by` 按调用来源
保留 Invocation，未确认工具不能被补造成已确认 Item 或变为完成证据。Completed 仍受原根／
直属子控制域和精确 Item 内容、Selection、Slice 边界校验，不拓宽历史引用。

转换预检的计数与目标存读核验本身不授予执行权，也不能代替正式 apply／完整验收；现行迁移
入口见[迁移指南](../MIGRATING.md)，事实与历史阶段说明见[Turn／Item 模型](turn-model.md)。
