# 协作契约

Session 保存 parent_id/root_id。普通受信宿主投递在 SQLite 事务里校验来源、接收方、分支和路由，提交即接纳，不等待接收方运行。Runtime 管理实际执行、等待和取消。
Agent 只在执行 Turn 时运行，空闲会话仍可持久接收输入。`ItemBody::Message` 统一保存输入
与助手正文；工具结果只返回操作信息，不夹带其他 Agent 的报告。输入 ItemId 与执行 TurnId 不同。

## 受信程序入口

持有 App 的受信 Rust 程序通过 `App::collaboration(owner, source)` 使用 typed 创建、Followup／Inject、
查询、等待与中断；与模型工具共用同一关系／事务／调度内核，不伪造 ToolContext 或工具 Part。
source 是 owner 的真实已接受输入，只作因果来源；授权来自私有宿主句柄，不从消息正文或 ID 推导。
宿主代表 Session 发起操作，来源投影不证明模型生成了请求。当前不向 RPC 开放任意宿主身份构造。

宿主 mutation 使用 owner 范围的 OperationId，同身份同参数返回原收据、改参冲突；接受 ledger
持久至 owner 删除，target 删除不清收据，重放不重建子 Agent、不重新启动或改投当前 Branch。
创建／首输入／Bot 原请求关联同事务；中断在写事务中暂停目标并登记接受时的 Turn。Runtime 只收尾该范围；精确重放只等原收尾，不能取消后续任务。
程序 wait 不经通用 Runtime 邮箱；它是有界进程内登记，不占模型／工具许可、不改变执行并发账本，取消不取消目标；持久
Workflow 等待另行建模。完整公开 API、保留期与示例见 [程序协作](docs/programmatic-collaboration.md)。

## 工具

| 工具 | 参数 | 行为 |
| --- | --- | --- |
| spawn_agent | name、message、profile?（default/explore/review）、request_id?、workspace? | 根创建直属子，必带名称和首任务；省略 Profile 固定使用 default；省略 workspace 继承当前位置，显式值须经当前范围检查；事务返回 agent_id/input_item_id |
| send_message | agent_id、message | 向父或直属子投递 Inject 输入；入队即返回 |
| followup_task | agent_id、message、request_id? | 根向直属子投递 Followup 输入；可继续使用已有子 Agent |
| wait_agent | agent_ids?、timeout? | 等待输入或任一目标就绪；返回原因和状态，不消费正文 |
| list_agents | 空对象 | 查询自己、父和直属子；只返回 `id`、`name`、`relation`、`status`、`queued`，不启用调度 |
| interrupt_agent | agent_id | 根停止直属子并等待收尾，保留会话、历史和排队输入 |
| list_workspaces | 空对象 | 查询自身固定位置及 Bot 额外允许位置的有限元数据；不访问文件或启动资源 |
| query_workspace_agents | workspace | 按可见工作区查询最多 200 个摘要；可见不等于可控制，controllable 表达直属子可取消关系，can_start_work 另查当前范围 |

`list_agents` 的 `id` 可用于工具参数 `agent_id`。`relation` 为 `self`、`parent` 或 `child`；
`status` 为 `running`、`queued`、`paused`、`stopping` 或 `idle`。`queued` 是排队输入数。
模型工具不返回 Profile、系统提示词或完整会话数据。

`list_agents`、`list_workspaces`、`query_workspace_agents` 和 `read_goal` 各查一次已提交的
SQLite 快照，不经过 Runtime 命令邮箱。活动状态和资格提示在返回后可能变化；需要最新状态时重查，
不把列表当授权。查询仍检查调用 Turn 和可见范围；创建、投递、中断和 Goal 更新不以查询结果为准。

原六个协作操作保持；另有只读工作区查询工具。子仍不能 spawn/followup/interrupt，查询只在自身
范围，不继承 Bot 的额外 grants。Profile 可以收窄工具，不能扩大实际角色授权。Bot 只使用协作与工作区查询工具，
文件、Shell 和网页操作由子 Agent 执行；终态报告仍仅在当前启用且无暂停／停止屏障时授权另起执行。
工具根据可信 `ToolContext` 构造来源。创建、投递和 Goal 更新直接提交到 Store，不排 Runtime 命令；
Store 接纳时重验调用 Turn、停止屏障和该操作所需的权限。中断先提交目标暂停，再取消接纳时绑定的
精确 Turn；同一活动调用重放只等待原收尾。历史来源、Copy 和 Agent 概览不赋予控制权。
根不能向无关会话发送，子不能继续创建子树。默认子继承父创建时固定的工作区引用；可信 Rust
调用方可显式选择已有 Project 资源；普通模型根只选当前位置，Bot 根只选 self＋额外允许项目。
产品归属和控制树不变，目录预检后最终接纳仍重查授权，撤权禁止新工作但不阻止取消／报告。
工作区不是文件隔离或跨 Session 控制授权，详见[工作区](docs/workspaces.md)。

spawn_agent 的 name 必填且非空，简短稳定地表达可复用职责（如“协作模块开发”），写入现有
Session.name，不要求唯一；profile 约束能力，message 描述首任务。后续寻址仍使用 agent_id，
名称不替代身份，也不新增 purpose 或数据库字段。

spawn 的会话和首输入身份、send/followup 的输入身份由可信 Invocation 的稳定 v5 身份导出；
creation ledger 保存原调用与结果，同一调用重试返回同一事实，改变参数冲突，不重建子会话。
工具的临时身份可作来源归属，不证明已有持久工具 Item，也不授予权限；不同调用不接受模型
指定来源或通知返回地址。宿主 OperationId 与工具 Invocation 分别鉴权后共用事务和调度内核。

## 可选 Goal 事实

根可通过被Profile选中的 read_goal/update_goal 管理自身Goal；它们是独立目标来源工具，不是
新的协作关系或启动许可。参数不携caller/target，角色来自可信ToolContext；子不获得父Goal
访问权。完成主张的证据在同一CAS事务核对Store已确认的自身／直属子已确认 Item／Turn，不因同
工作区或展示可见就可引用其他根。updated_by是业务操作来源，可先于工具结果确认；不是
已确认或verified证明。Pause/Active/Block/Complete/Clear都不调度、取消执行或撤销同批副作用。
Copy不复制Goal，同Session的Fork保当前目标但撤销已有续跑资格。普通非Bot根可由可信App/RPC
显式arm有限授权，模型/子没有arm工具，工作区可见性不授予它。Runtime等待整个控制树idle和
已接受队列，自动输入用typed Goal来源并与claim原子保存；子任务实际调用不等同根续跑轮数。
对子的新鲜人工输入/活动取消也按root撤未来资格，精确重放不误撤新授权。Stop/分支/目标编辑/
归档/删除/重启同样不保留grant；到轮数/无进展/期限等待人工而不回滚已有效果。Bot继续原
渠道enablement调度，本阶段不与Goal grant叠加。详见[Goal](docs/goals.md)。

## 委派策略

协作提示词要求按实际收益选择委派，而不是因为工具可用就创建子 Agent。考虑任务交接、重复探索和
结果整合的成本；包括 Bot 在内的通用助手可本地处理简单任务，需要委派时按完整任务组织，
不机械地为调查、实现、验证各建一个子 Agent。

相关工作与已有子的职责、上下文及 Profile 匹配时，优先 followup_task 复用；职责不同或需要独立
视角时再创建新子。名称描述职责，不照抄单次任务或按阶段命名。委派时提供清晰边界与必要上下文，
不重复执行已委派的工作，并行修改避免文件交叠。
父继续处理不交叠的工作，仅在下一步需要报告时等待；Bot 不为收集终态报告而轮询或占住执行，
由报告按现有许可规则触发后续执行。
这些是模型的决策指引，不改变工具权限、调度或数量限制。

## 输入与调度

新输入在 SQLite 事务内接纳；能授予调度资格的来源与模式同事务更新 `dispatch_state`。
重放不授予资格，唤醒不授予资格；Bot 启用、分支暂停、停止屏障与 Goal 的有限授权相互独立。
认领时重新检查当前分支和资格；Resume 只额外允许一次认领，在提交认领时转为 Queued。

| 投递方式 | 空闲时 | 执行中 |
| --- | --- | --- |
| Followup | 授予调度资格，作为下一次执行的首输入 | 保留在队列，等待下一次执行 |
| Steer | 授予调度资格，作为下一次执行的首输入 | 下一次正常模型请求前接收 |
| Inject | 持久保留，等待可启动的输入或显式 Resume | 下一次正常模型请求前接收 |

用户、CLI 输入、spawn 首任务和 followup_task 默认为 Followup；send_message 与普通会话执行完成通知为 Inject。
已注册 Bot 根的终态报告作为 Followup 持久入队，但仅在 Bot 启用且没有 Stop/失败/重启暂停时
授予调度资格。进度消息保持 Inject；Closing 不重新打开。Bot 委派必带原始 request_id，
关联与子任务输入同事务保存，报告按执行实际认领/消费的任务恢复请求引用，复用子 Agent 不覆盖路由。
详见 [Bots](docs/bots.md)。
来源 MessageSource 和投递 InputMode 分开建模。运行中只能接收 Steer 和 Inject，Inject 不启动其他任务。
用户可将已排队的 Followup 提升为 Steer，提升绑定当前执行；执行结束或恢复时未消费的提升回退
为 Followup。原始提交模式不可变，同身份重试仍按原始请求比较。显式 Resume 一次性允许只含
Inject 的队列启动；存在非 Inject 输入时优先以最早的非 Inject 为首输入，否则以最早 Inject 启动。

输入先持久为拥有原始 ItemId 的 Pending Turn；准入让原 Turn 进入 Running，但并不等于已消费。
首输入只有在真实准备成功、取得模型 owned permit 并确认后才被接受，同一 permit 用于首次实际
stream；不存在伪造的 provider receipt。后续输入在工具批次闭合后按 QueueOrder 预留，候选状态、
预算和必要压缩先校验。确认事务原子移动 canonical Item、消解空 Pending Turn，并提交已确认输出、
provider、累计用量与 `consumed_through`。失败释放预留且输入仍待处理；成功后不重复接收。
模型侧 Received 是 engine 临时投影，不是第二份持久正文或在线队列表。

正常无工具最终回复经 Runtime 串行收口，从 Open 变为 Closing，不再读取待接收输入或请求模型。
最终回复生成期间到达的输入保留在队列中；Followup 和 Steer 授权下一轮，Inject 不重开执行。
取消、失败、截断或显式 Yield 不因新输入隐式重试。Stop 和重启暂停不会被通知回调解除。
Resume 明确授权处理已有输入，包括只有 Inject 的情况。CLI drain 不等待空闲 Inject 队列。

LoopControl::Yield 保留为公开工具扩展能力；内置协作工具当前不产生它。它在工具批次确认后结束
当前执行，不承担等待或接收报告的职责。Edit 用精确 ThroughItem 游标表示历史前缀，不伪造
Preserved 执行；原执行、输入、时间和用量均不改写。

ContextUpdate 继续按已有 prepare 生命周期维护可覆盖状态，不进入邮箱，不因读取而清除。
wait 不替换插件机制；准备观察、revision、能力更新及确认路径继续使用现有 Extension。
Collaboration 只在执行开始安装协作工具，不再每轮注入 Agent 概览；当前状态由 list_agents 或 wait_agent 查询。
历史 ContextUpdate::Agents 仅通过 schema 15 → 16 离线迁移转换为明确标注非实时的历史 Text；
运行时不再保留该类别，不从当前会话状态重建历史概览。

## 等待

wait_agent 是执行内临时注册，不持久化。timeout 默认 30 秒，允许 1–300 秒；显式目标固定为
注册时的直属子，最多 200 个且不重复；不传目标时固定选择当时运行或有非 Inject 输入的直属子。
目标删除返回 deleted；旧结果不会覆盖目标当前 running/queued 状态。

返回 reason 为 input_available、target_ready、timed_out 或 no_targets，附目标状态元数据。
当前会话任意待接收输入会结束它的全部等待，包括同一工具批次稍后注册的等待；正文随后在下一安全边界按 canonical Item 顺序接收。任一目标就绪即可结束，继续等其余目标时需再次调用 wait_agent。

等待不占模型或普通工具许可。最多 32 个等待执行和 32 个可运行执行，总活动执行不超过 64；
同一执行的并行等待共享一个名额。取消、超时和执行结束只移除等待，不取消子执行；Stop、
interrupt_agent 等显式操作才控制目标执行。重启不恢复旧等待。

## 完成通知

每个普通子执行产生一次 Inject AgentFinished 输入，不按收到的每条请求分别回送。
执行终态与通知入队为同一个 SQLite 事务，通知输入 ItemId 由执行 TurnId 稳定生成。
返回最终文本、图片和工具附件的有界内容，省略时明确标记，不回送推理和完整工具日志。
执行结束不代表业务成功。手动压缩不产生通知。

完成事务使用父会话当时所选分支；已经投递的通知保留在原分支，不随选择迁移。
父会话已删除时不建立悬空通知。恢复只处理本次从 Running 封口为 Interrupted 的执行，
不扫描全部历史补发。原始来源删除不会删除已投递正文，也不撤销其历史来源标记。

## 历史与展示

会话头、协作目录、分支、历史、过程、详情和队列均为普通读；订阅只提示哪个范围与身份变了。
图片按 SessionId／ItemId／content_index 单独读取。输入与助手消息共享 canonical Item，不暴露
永久 Received 表，也不从正文猜来源。活动 Item 更新可以合并，重连或撤回后重读受影响的窗口。
可信 Rust App 可导出完整事实，但这不是公开 RPC 的权限或载荷契约。

Fork 共享同 Session 历史且队列不转移；Regenerate 只对原首输入为本人输入的执行重新入队首输入。
Edit 已消费输入以 ThroughItem 精确保留之前的确认前缀并返回原输入草稿，不创建虚构执行或
重写原输入、后缀和用量。Copy 生成独立根，复制持久 Turn／Item／Branch、历史 token 用量、图片
及摘要游标并重映射内部引用；不复制 Goal／grant、Bot 执行资格、控制权、子树、调度许可或等待。
外部来源只保留历史身份；删除原来源后独立副本仍可读。历史操作不回滚外部效果。

来源以 Item／Turn／Invocation／Selection／Slice 精确表达。工具 Invocation 可引用尚未持久化的
临时工具身份，只用于归属；Goal 完成证据必须是已确认且在允许控制域内的事实，历史引用或工作区
可见性都不是授权。

## 调用示例

根可并行调用 `spawn_agent({"name":"输入链路审查","message":"检查输入确认链路","profile":"review"})` 与
`spawn_agent({"name":"模型协议探索","message":"检查模型适配器","profile":"explore"})`；每次返回
`{"agent_id":"<SessionId>","input_item_id":"<ItemId>"}`，仅表示创建及投递成功。
随后调用 `wait_agent({"agent_ids":["<A>","<B>"],"timeout":30})`。
若返回 `{"reason":"input_available","agents":[{"agent_id":"<A>","state":"idle"},
{"agent_id":"<B>","state":"running"}]}`，正文会作为确认后的输入 Item 进入下一模型请求；
之后只对 B 再次等待。最终业务是否通过仍由报告正文与证据判断。
省略可选参数即可使用默认值，不能用空字符串代替未提供的 profile。

## 启动迁移边界

默认在线模型是 schema 47／RPC 21，队列和启动资格均由 SQLite 持有；不保留并行的旧
Message／Part 队列或双写。schema 27 的冻结 Message／Part／delivery 解码位于 `ash-migrate` 的私有迁移模块，
只在显式离线迁移中转换；运行时不打开旧库。转换保留输入 Item 身份、历史原始参数、创建 ledger 和已接受收据；无证据的旧
来源或冲突拒绝，不能用当前名称、Profile、模型或启停状态猜测。工具与输入旧 UUID 碰撞时使用
确定性 v5 映射，不造永久别名。迁移或读取不自动发送、恢复调度或授予权限。
