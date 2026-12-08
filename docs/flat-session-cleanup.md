# 扁平会话：旧代码清理清单

> 静态源码评审，未实施。这里的「删」均指对应新接口接通并验证后删除，不是当前 RPC 22 下可直接移除的代码。新契约见[设计稿](flat-session-design.md)，切换门槛见[架构评审](flat-session-architecture-review.md)。本文的「分支」包含代码条件路径和首版隐藏的会话分支操作，不涉及删除 Git 分支或历史数据。

## 一、能整段替换的后端读路径

| 旧代码分支与职责 | 切换后怎么处理 | 不能一起删的东西 |
| --- | --- | --- |
| [`history_page`](../crates/ash-app/src/storage/read_api.rs#L313) 先采样临时尾巴，再读 SQLite，用 `durable_tail` 决定是否 `overlay_history_preview`；叠加还会改写 `has_output`／用量并保留首输入、替换历史末尾。 | **删临时覆盖分支**：`capture_history_preview`、`overlay_history_preview` 和用来裁决覆盖的额外 SQL。历史只查固定 `through` 的已确认 Item；临时尾巴只由 watch 给。 | 快照与发布的切点测试不能删；原来「持久值胜过旧样本」改为「快照和确认事件不重复，迟到历史不改实时基线」。 |
| [`turn_reads::history`](../crates/ash-app/src/storage/turn_reads.rs#L683) 每个 Turn 选首输入和真正末尾的助手消息，另查消息数量、`copy_items` 与 `visible_ends`。 | **删按 Turn 挑正文、`messages_complete` 和每页复制候选**；直接按可见分支范围读取有界 Item 页。不再为组内简介读第二个历史入口。 | 固定可见截点、分页完整性和字节上限；最后可复制文字仍由 `copyTarget` 依据真实收尾范围决定，不能从当前页猜。 |
| [`ProcessRead::items`](../crates/ash-app/src/storage/read_api.rs#L140) 混合存储与临时槽；[`read_process`](../crates/ash-app/src/storage/read_api.rs#L411) 因临时项被确认或撤销重开快照，最多三次；`timeline`/`group` 分别选目录行和组内成员。 | **删公开目录／组读整链**：`ProcessRead`、目录选页／组边搜索／组成员分页以及 `TimelinePage`、`TimelineRow::Group` 等旧 DTO。前端在连续已加载 Item 上重建显示分组，后端不为分组重读活动数据。 | 先移植 `timeline::classify` 中仍影响可见性的规则（见[分类函数](../crates/ash-app/src/storage/timeline.rs#L55)）；私有 Item 过滤留在后端，用户气泡、空思考等显示规则按评审稿落在前端。文件数只算有证据的成功编辑，不能用组页或详情的缺失作零。 |
| [`item_overviews`](../crates/ash-app/src/storage/read_api.rs#L453) 按失效 ID 分配预算、在存储／临时项间择一，检查同位置冲突；`item_detail` 另读单项。 | **删概览补读，保留单项详情**。实时和历史用同一个有界公开投影；详情可在当前有效的活动基线或已提交路径读，不改列表 Item。 | 字符边界、大小上限、授权、继承前缀可见性、临时转确认时的详情竞态。附件按 Item 和原内容下标读取，不从历史页加载附件本体。 |
| [`turn_reads::queue`](../crates/ash-app/src/storage/turn_reads.rs#L1035) 从 pending Turn 联接首 Item，排序靠正文 JSON 的 `queue_order`，再拼 `turns + items`。 | **替换队列读形态**：同一有序投影供 `queue.updated` 首窗和 `session/queue` 后续页；按分支、队列版本和游标读，不造 pending Turn。 | `next`、总量、暂停、有效模式及原始提交模式；页预算和版本冲突。队列顺序不是正文位置，领取不是消费。 |

## 二、可合并的执行与发布分支

| 旧代码分支与职责 | 推荐改动 | 合并前检查 |
| --- | --- | --- |
| [`Store::confirm`](../crates/ash-app/src/storage.rs#L1618) 每次确认后在事务中重读整轮 Item；[`Runtime`](../crates/ash-app/src/runtime.rs#L1038) 又按 changed IDs 找新增内容、比较 `timeline_before/after`，择发四类失效提示。 | **发布本次提交的增量**：事务给出本次新增的公开 Item、影响到的队列／状态，按提交次序发布；删除确认前后组形状比较与 `HistoryChanged`／`TimelineChanged`／`ItemsChanged`／`TurnChanged` 失效组合。先迁走 `active.confirmed` 的所有读者，再移除整轮重读。 | 不能机械把整个 `confirmed` 缓存换成 `last_position`。逐一替代其头位置、输出曾出现、消费／收据、运行上下文和必要的预算事实；控制事实不拿 UI 的历史头代替。 |
| [`ActiveParts::view`](../crates/ash-app/src/active_parts.rs#L72)、[`views_for`/`timeline_facts`](../crates/ash-app/src/active_parts.rs#L459) 依赖 parts 前缀和 `Received` 项数反复算位置；`take_changes` 把修改还原成脏 ID，`flush_messages` 又分批推删除和失效。 | **收敛成有身份的位置分配 + 类型化输出变更**。公开基线首次发布前定位置；去掉 `timeline_facts/timeline_changed` 及只为概览回查维护的脏 ID／删除队列；同一文字槽的连续增量仍可批合。 | 不删 Agent 内部 `Part`、收到输入的证据、执行队列或限流。临时值仍需限字节；前项没结算时后项不能因完成快而先确认。只在新入口确定已有快照可用后，才删旧 `observed` 分支。 |
| [`call_limited`](../crates/ash-agent/src/engine.rs#L959) 在开始和等待重试前各清一次 parts；[`finish`](../crates/ash-app/src/runtime.rs#L1223) 清临时项后发 `ItemsRemoved`，再逐个失效历史、队列和摘要。 | **替换公开撤回路径，不是删掉重试状态机**。未发布的尝试可以丢弃；已发布的半截用原 ID 结算；重试阶段只发 `execution.updated`，恢复清掉提示，最终失败有 `error.added`，主动停止无错误 Item。提交成功后再发收尾报文。 | 保留可取消退避、尝试上限、EOF 与正常长度限制的区别、精确执行校验及异步存储失败语义。保留已有成功工具结果，未知副作用不重放；已结算半截不进入 Provider 请求。 |
| [`Watcher::matching`](../crates/ash-app/src/observation.rs#L261) 逐类匹配 `projects`、`project`、`session`，同根时部分正文失效也跨成员发。 | **集中按订阅归属路由**：目录只收目录投影；详情收目标分支正文与自身状态，同根其他会话只影响成员摘要。不继续维护「某个旧 `Change` 要送往哪些 Scope」的表。 | 保留鉴权、删除／失权、每 watch 背压及生命周期；目录行移出不能代替删除事件。新 watch 注册、提交次序和首屏交付是新增的不变量，不是把旧路由重命名。 |
| [`confirmation_batch`](../crates/ash-app/src/runtime.rs#L140) 从 `PartBody::Received` 拆 consume、promoted、receipt IDs，确认时另做 [同一输入移入正式 Turn、删除 pending Turn](../crates/ash-app/src/storage/transactions.rs#L818)。 | **删容器搬运，不删消费校验**。队列移除与原输入赋正文位置一次提交；持久的消费证明只在实际接受后推进。移除用 pending Turn 的创建／删除表示排队和迁移的写法。 | Followup／Steer／Inject、预留与提升、撤回、Stop、已提交结果未知都可能交错。原请求身份、实际消费、执行授权须分别核对；续跑、Bot 和 Goal 继续要这些事实。 |

## 三、Web：删通知后的补偿，留用户可见状态

| 旧分支 | 删／合并点 | 保留点 |
| --- | --- | --- |
| [`Subscriptions` 注册后刷新](../web/src/subscriptions.ts#L681)，[`readMembers`](../web/src/subscriptions.ts#L231) 等成员首读、去重、等待元数据、逐成员回查与合并。 | 用 `watch/open` 安装快照，状态按独立事件直接安装。可删 `changedSessions` 回查队列、共享成员读取票据和由目录／项目提示驱动的会话元数据回查。 | 直达未知会话的读取、目标和代次校验、单 watch 失效恢复、目录与详情两份数据责任；看板不额外持有详情。 |
| [`controller.change`](../web/src/controller.ts#L285) 把每类失效再派发给 `HistoryReader`、队列和详情；[`HistoryReader.invalidateItems`](../web/src/history-reader.ts#L113) 累计脏／删 ID，等历史刷新后才决定补概览并重试过期回包。 | `watch.events` 批次按类型应用，统一一次向界面发布。删 Turn 刷新、脏 ID 循环、延迟 trim 撤回和概览可见性回查；按需详情仅在相应项终态或详情事实变化时更新。 | 首屏晚到、前翻、断线补齐仍是不同输入；复用同一页读并拒绝旧代次。仍区分最新确认头与已覆盖范围；已确认 Item 不被旧临时值覆盖。 |
| [`QueueReader`](../web/src/queue-reader.ts#L65) 首窗失效重读并重铺已读窗口，Composer 从 pending Turn 拼输入；[`confirmInput`](../web/src/controller.ts#L335) 从 Item 的 Turn 查会话再重放同请求核对。 | 只留首窗替换和版本化后续页；用队列／正文输入 ID 对齐，不再联接 Turn。ACK 不插行；删除「回查首窗才知道认领」的补偿。 | **保留**未知发送结果时原 ID／参数校验。被提升后的有效模式不等于原提交模式；状态推送仅可作为核对触发条件，不能擅自换 ID 或把展示等同于幂等证明。 |
| [`Conversation` 的目录等待读取](../web/src/components/conversation.tsx#L477) 与[组成员读取](../web/src/components/conversation.tsx#L961)，[`SessionContent` 离线缓存](../web/src/session-content.ts#L423) 分别检测完整 Turn、缓存目录页／组页，再批量丢临时 Item。 | 一个 Item 范围缓存替代三套页。断线只保留本分支已确认内容与覆盖范围，重开快照替换临时基线；本地分组不跨缺口。 | 同 ID 节点归属和连接态移动、过程与主视口各自阅读锚点、手动折叠与补页的错误反馈。删除的是旧数据层，不是 DOM 窗口管理。 |
| [编辑后元数据先于分叉信息到达](../web/src/controller.ts#L207) 时，从旧 Turn 父链猜可保留前缀；[`retainEditPrefix`](../web/src/session-content.ts#L238) 复制已加载完整祖先。 | 首版无在线历史编辑或隐式分叉：**整段删除**这条 UI 验证／缓存搬运路径，删除相应重放和自动跨分支刷新。 | 即使未来开放分支，一个详情 watch 仍绑定精确分支，不自动把旧游标、写入或草稿改投到新分支。整会话复制是另外的保留能力。 |

另外两条容易漏掉的旧路径：

- **目录二次读取和组请求状态**：[`timeline-reader.ts:87`](../web/src/timeline-reader.ts#L87) 以 `latest` 比对目录锚点，失败时按阶段重试；[组读取](../web/src/timeline-reader.ts#L180) 另按两个端点管理请求和安装条件。整条目录／组 IO、对应 spinner 和重试状态一起退役。展开已加载的组只展开简介；显式展开具体 Item 才按需读详情。
- **重连和可见性**：[`history-reader.ts:262`](../web/src/history-reader.ts#L262) 的 `latest → Turn anchor` 与 [`session-content.ts:615`](../web/src/session-content.ts#L615) 的 Turn 父链图不再需要。重连保留未结束回复中已提交的部分，按最后已覆盖确认位置补齐。去掉[多路证明 Item 可见](../web/src/session-content.ts#L730)的分支和[正文末行回退](../web/src/components/conversation.tsx#L512)，不能从页尾猜封口或最终正文。缓存继续有界；保留[多读者 pin](../web/src/session-content.ts#L98)，淘汰发生时标出未加载边界，不把两段误接起来。

## 四、首版隐藏的会话分支操作

- **入口到事务一起退役**：移除 [`session/branches`](../crates/ash-web/src/rpc.rs#L824)、[`session/fork`、`session/regenerate`、`session/edit`、`branch/select`](../crates/ash-web/src/rpc.rs#L888) 及 [App 分支改写入口](../crates/ash-app/src/app.rs#L649)。[`history_api.rs:18`](../crates/ash-app/src/storage/history_api.rs#L18) 的分支操作指纹、重放／预检、`edit_draft`、`select_in` 和 `admit_branch_change`／`commit_branch_change` 可一起删；旧 `fork[_in]`、`input_prefix`、`edit[_in]`、`regenerate[_in]` 不进入新运行时。**不能整个删 `history_api.rs`**：压缩认领和整会话复制仍使用其中的事务入口。
- **只删分支专用协调**：[`BranchBarrier`、`BranchAdmission`](../crates/ash-app/src/storage/history_api.rs#L180) 及[等待原执行退役](../crates/ash-app/src/storage/history_api.rs#L284)只服务旧在线改分支。移除 `LiveControl.branches`、`ExecutionSignals.retired` 及依赖它们的分支专用等待，连同只由它触发的 `GoalDisarmReason::Branch`。保留根域权限、Stop／Drain 的结算与停止屏障、执行取消和 signal 回收。
- **旧路径解码留给离线迁移**：保留当前分支选择、隐藏分支、游离内容、队列和引用。旧库[只存分叉端点，没有明确的父分支字段](../crates/ash-migrate/src/schema_45.sql#L159)，不能从指纹猜父分支；从旧历史路径推导并逐分支核对。既有迁移仍需要旧 Turn 类型，移入 `ash-migrate` 的版本私有类型，不留运行时回退。Goal 的[精确证据解析](../crates/ash-app/src/storage/goals.rs#L205)仍可验证隐藏分支的合法证据，但普通公开读写不因此放宽。
- **整会话复制单独保留**：[`session/copy`](../crates/ash-web/src/rpc.rs#L881) 不是导出选中历史。旧 [`copy_in`](../crates/ash-app/src/storage/turn_history.rs#L365) 复制源会话所属的全部分支与内容，包括隐藏／游离历史、排队／撤回输入；重映射内部引用，外部来源不变，清除 Provider 续接数据，不复制 Goal、运行授权或子会话。保持游离内容不可见、复制的队列不自动启动、同目标回执幂等、事务失败整体回滚。Bot **线程**不能作复制源，不能扩大成禁止复制 Bot 根会话（[复制校验](../crates/ash-app/src/storage/history_api.rs#L509)）。
- **Debug 与测试**：旧三种 Turn Debug RPC 同批退役；保留当前分支的普通诊断读取。旧在线编辑和分支切换测试里的半截、隐分支、游离历史改作离线夹具，不保留旧入口充当夹具构造器；平移[复制的独立性、引用和回执测试](../crates/ash-app/src/tests.rs#L2844)。

## 五、落地顺序及回归

1. **先锁定行为再动接口。** 同协议内若有必要，先用现有测试钉住认领、取消、复制和恢复；不要先做一轮全仓库改名或加临时适配层。
2. **按替代接口成组删除。** 先证明分支迁移与固定前缀，再接入 App 有序提交／观察。客户端接通快照和批次后，同批删失效回查、Turn 目录／组读取与旧分支入口；不双读双写。Rust 和 TS 查旧符号的剩余生产调用者，区分迁移专用、旧夹具与运行时入口。
3. **迁移测试的行为断言，不照搬旧报文。** [`runtime_publication_tests.rs`](../crates/ash-app/src/runtime_publication_tests.rs#L99) 的重连、迟到事件和超限保留，历史覆盖与组形状测试换成快照切点、确认前缀和本地聚合；[`input_races.rs`](../crates/ash-app/tests/input_races.rs#L203) 的提升、撤回与停止竞态和 [`crash_windows.rs`](../crates/ash-app/tests/crash_windows.rs#L14) 的不重放必须保留。Web 更新 fixture 后跑 history、queue、receipt、process、stability，并检查网络请求数及实际节点、选区和焦点。

本轮只检查源码和文档，没有改运行时代码、样式、真实数据库或运行实现测试。各项能否删除最终以新接口等价覆盖、迁移对照及回归结果为准。
