# 扁平会话：架构评审与切换清单

> 以下为切换前的评审记录。分支的正式入口已使用 v48，运行中的服务保持原状。当前进度见[旧代码清理清单](flat-session-cleanup.md)，支持的迁移范围见[迁移指南](../MIGRATING.md)。

## 评审时的切换状态

- Web 只有 `index.html` → `main.tsx` → `App` 一条入口。项目、看板和 Bot 是原有导航，不是协议模式；目录与会话只读新 watch。常规 Web 构建已可由隔离新后端服务，收敛后不再提供候选页面入口。
- 隔离受控宿主已接回模型管理、扩展、文件／Git 与终端；免登录预览不授予这些宿主权限。隔离宿主不等于正式入口。
- `ash web`、`ash run` 和 `App::load` 均使用 v48 的 Item 入口。运行中的服务没有切换。旧版数据库只用于离线迁移验证，清理进度见[清单](flat-session-cleanup.md)。
- 离线规划现按源库父链和 `bot_threads` 确定渠道排除范围，保留消息／工具图片原字节、Provider 原始事实、续接下界和明确的消费截点。冻结旧库夹具已进入单一候选事务；尚未注册正式目标 schema 或完成任意 v47 库的整库对账。
- 候选库 schema 7 保留撤回时间，工具图片继续用 schema 6 的附件槽位与 BLOB。项目、会话与分支基础记录、Bot 配置与定时账本、待处理／撤回输入和首发回执已接在同一候选事务中；隔离 App 重启后校验旧首发重试不重入队，错误指纹会回滚整个候选事务。已验证明确消费首条输入且有响应结束标记的已确认历史，包括正文／推理／工具图像、分支截点和会话用量；新 App 重启后可在显式恢复时重放这些事实。schema 8 已保存预算校准与续接重置，并原样归档旧 Provider JSON（不授权续接）；可证明消费位置的补充输入按批重放。schema 9 已验证冻结 Context、响应／收件更新和覆盖直接父收尾的独立成功 Summary 的隔离重启重放。schema 10 保留独立失败／取消摘要，并在候选库内收尾已验证的在途根会话，不重新授予执行。仍需处理执行中摘要、不能证明等价的截点、剩余在途形态及协作回执。
- 切换门槛：正式启动须对原路径持锁预检、拒绝旧格式；受控入口须配置真实操作者认证，定时脚本不得因前端确认头获得宿主授权。同步切 CLI、Web、协议版本并清退旧调用方。不得通过重启当前服务、打开空预览库或运行时回退完成切换。

## 建议的职责划分

```text
Provider／工具 → ash-agent：运行步骤、分类失败、决定是否重试
                        ↓
ash-app Store + Runtime：认领、位置、有序提交、观察切点、私有执行证据
                        ├─ 历史／详情／队列页
                        └─ typed watch 批次 → ash-web（JSON-RPC）／ash-cli（App 接口）
                                                  ↓
                                       Web：按 ID 合并 → 本地分组 → 现有视图
```

`ash-core` 放共享内容、标识和引用语义；`ash-protocol` 仍管各 Provider 的输入和完成语义，不认识 Web 的 `error` 行。`ash-app` 只有一个公开历史投影，同时用于确认事件和历史页；完整模型输入、详情、内部协作证据不是该投影。`ash-web` 负责序列化、授权请求和交付，不自己拼第二套历史，也不让 Web 为每个事件依赖后端模块名。

## P0：切换前必须证明的四件事

| 风险与现行证据 | 新架构要求 | 构建验收 |
| --- | --- | --- |
| **订阅和提交竞态。** 当前认领会异步提交，再由 Runtime 安装执行状态，[runtime.rs:587](../crates/ash-app/src/runtime.rs#L587)、[runtime.rs:611](../crates/ash-app/src/runtime.rs#L611)；观察器是注册后转发单项变化，[observation.rs:75](../crates/ash-app/src/observation.rs#L75)、[observation.rs:99](../crates/ash-app/src/observation.rs#L99)。 | Store 提交、Runtime 临时基线、watch 注册和首次快照用同一个逻辑切点。新 watch 先送 RPC 快照响应，再送本 watch 第一批。已提交未发布、在快照期间发生的直接写入都必须纳入同一顺序；不引入持久 outbox。 | 竞争打开 watch 与认领、收尾、受信宿主直接写入；每个提交恰好由切点内或切点后一路负责。提交结果不明时不假确认；背压只关闭受影响 watch。 |
| **旧前缀被回填。** 当前临时位置依赖活动 parts 列表，持久位置按 Turn 分配，[active_parts.rs:73](../crates/ash-app/src/active_parts.rs#L73)、[transactions.rs:594](../crates/ash-app/src/storage/transactions.rs#L594)。并行工具可能反序完成，[engine.rs:1094](../crates/ash-agent/src/engine.rs#L1094)。 | 公布位置前确定其稳定身份；较早已发布位置未结算时不得提交更晚的公开位置。每个新确认 Item 都进入 watch 批次，包括 `error.added`；私有截点不推进公开头。因前置位置未结算，后完成的结果可先在执行侧等待，不等于必须串行执行工具。 | 测并行工具反序完成、插话认领、失败收尾、空输出停止；反复读同一 `through` 的前缀保持一致。测试稀疏位置和超过 JS 安全整数的游标；不凭相差 1 判断缺口。 |
| **流式重试抹掉已显示输出，或传播原始错误。** 当前重试会清 parts，收尾会移除临时项，[engine.rs:978](../crates/ash-agent/src/engine.rs#L978)、[runtime.rs:1223](../crates/ash-app/src/runtime.rs#L1223)；子 Agent 完成结果还会进入面向模型的文本，[requests.rs:63](../crates/ash-app/src/storage/requests.rs#L63)、[turn_parts.rs:47](../crates/ash-app/src/turn_parts.rs#L47)。 | 发布过且可结算的半截用原 ID 保存，新尝试用新 ID；公开错误从类型化原因映射脱敏、限长文案，不直接转发 Provider 或 SDK 的原始错误。子 Agent 的模型投影也不带原始错误，即使该错误出现在完成通知而不是 `kind: error`。区分传输提前结束、正常长度限制、显式取消；取消仍允许精确执行的收尾，同时拒绝迟到的成功写入。 | 分别测首字前失败、部分输出后重试成功、退避中取消、EOF 耗尽、正常长度限制、工具副作用未知；模型请求、父 Agent 和普通客户端都不泄露原始错误。 |
| **离线迁移表面成功却丢历史或模型上下文。** 旧路径使用包含端点的祖先截点；模型还依赖 Provider floor、摘要和预算基线，[turn_history.rs:23](../crates/ash-app/src/storage/turn_history.rs#L23)、[turn_context.rs:219](../crates/ash-app/src/turn_context.rs#L219)。 | 从 schema 47 每条真实可见路径重建 Store 私有的固定历史段截点，保持 Item 的写入归属，不依赖写入者当前头；保留空尾、私有截点、隐藏分支、未认领队列、附件、回执和引用。历史、详情和内部证据共用按写入分支与位置解析的范围；不改变公开协议。不能证明原续接凭据可用时保留事实但不用它构造续接。 | 对照旧库夹具和各 Provider 的请求投影：有序内容、工具配对、消费证据、缓存／预算指纹逐项比对。合法路径不能等价表示就停，不替换源库，不加运行期旧格式回退。 |

## Web：替换数据通路，保留交互

| 范围 | 删掉或替换 | 保留与验证 |
| --- | --- | --- |
| RPC、订阅与目录 | [rpc-client.ts:64](../web/src/rpc-client.ts#L64) 由 scope 路由改为 `watch_id`／`seq`；移除 [subscriptions.ts:231](../web/src/subscriptions.ts#L231) 的成员回查和变更行补读。看板不再为每行持有协作观察（[agent-board.tsx:59](../web/src/components/agent-board.tsx#L59)）。 | `catalog` 与详情独立缓存；目录移出不清草稿。安装快照时完成 watch 路由注册；单 watch 失效不重连整个连接。切同根成员不重开目录，隐藏的 DOM 缓存不持有后台正文 watch。 |
| 历史、队列与回执 | [history-reader.ts:113](../web/src/history-reader.ts#L113) 删除脏 ID 和 `itemOverviews` 补读；[queue-reader.ts:65](../web/src/queue-reader.ts#L65) 删除首窗失效刷新；[composer.tsx:116](../web/src/components/composer.tsx#L116) 不再从 pending Turn 拼队列。 | 历史首屏固定 `through`；历史分页和实时确认分别记已覆盖范围与最新头。按服务器队列版本拒绝旧页，保留同提交 ID 的结果不明恢复、回执与送达反馈；ACK 不插正文行。 |
| 正文渲染 | [conversation.tsx:477](../web/src/components/conversation.tsx#L477)、[conversation.tsx:961](../web/src/components/conversation.tsx#L961) 删除服务端目录和组读器；不把 Item 再包装成伪 Turn。 | 按 Item ID 保留现有节点和[连接态移动](../web/src/components/item-placement.tsx#L11)。本地只分组连续范围，组的最后工具仍作未封口标题；临时与确认用一套行渲染。浏览器检查选区端点、焦点、阅读锚点、草稿及手动折叠，不只比较屏幕最后的文字。 |
| 详情、复制与控制 | [session-details.ts:23](../web/src/session-details.ts#L23) 不再依赖 `durability` 或 Turn；[conversation.tsx:896](../web/src/components/conversation.tsx#L896) 不由 Turn 猜复制槽；[controller.ts:1262](../web/src/controller.ts#L1262) Stop 改成匹配执行 ID。 | 保留详情按需、观察代次与请求代次校验。最后 Text 为空不回退；仅截断时读全文。隐藏分支／编辑／重新生成入口，保留队列撤回、文字复制和 Stop；不顺带重写组件样式。 |

## 其他调用方：不是 Web 改完就能切换

Goal 和外部渠道不进入扁平首版。它们的业务状态留在源库备份，不提供新版兼容路由；旧实现摘要与重做方向见 [Roadmap](../ROADMAP.md)。**Bot 管理、Web 主会话和定时任务仍是切换门槛**；普通协作、终端和本地任务也继续保留。

| 调用方 | 同批调整与必须保留 |
| --- | --- |
| **Bot 管理与定时任务** | 将 Bot 的配置、工作区授权、Web 主会话、启停及定时任务接到扁平 Store／Runtime。保留触发身份、运行历史、脚本确认和取消边界；Prompt／脚本通知只写所属主会话，沿用原输入身份和队列语义，不以认领代替消费。保持管理接口与会话订阅分开，不加载渠道客户端，不将其接到旧 Store。 |
| **普通协作与宿主工具** | 将子 Agent 完成报告与收尾事实按需要一起持久化。保持证据、来源、当前执行授权三者分离；合法但从未落盘的调用来源仍指向原调用，不补造 Item。[operations.rs:170](../crates/ash-app/src/storage/operations.rs#L170) 的重放不能命中替代执行。按新引用和执行身份同步宿主 DTO／面向模型的协作读接口，不改变信任域。 |
| **CLI、嵌入 App 与 examples** | [modes.rs:58](../crates/ash-cli/src/modes.rs#L58) 的 Turn 失效回查改用 App 的同一观察接口；[app.rs:638](../crates/ash-app/src/app.rs#L638) 的 `export_history` 停止返回 Turn 成对结构，迁移 examples 和 fixture。CLI 保持 stdout 有序、完整、不重复；需要全文才补 Detail；`drain` 后补齐确认尾部，保持 Ctrl-C、stderr 和终止退出语义。 |
| **复制整会话、Debug、导出** | `session/copy` 与 `copyTarget` 不同，建议保留整会话复制，用分支／Item／截点映射保持内部引用和外部来源，不复制运行授权；用旧夹具比对复制范围（[rpc.rs:881](../crates/ash-web/src/rpc.rs#L881)、[turn_history.rs:290](../crates/ash-app/src/storage/turn_history.rs#L290)）。旧三个 Turn Debug RPC（[rpc.rs:641](../crates/ash-web/src/rpc.rs#L641)）退役；首版正文诊断用当前分支读取，隐藏与游离旧库内容用离线审计，不复建 Turn 调试 DTO。 |
| **发布资料、生成类型及测试** | 切换时同批更新 `DESIGN.md`、`PROTOCOL.md`、`COLLABORATION.md`、`MIGRATING.md`、`web/README.md`，Rust DTO 与 TS 生成产物一起发布。先替换 [conversation fixture](../web/test-fixtures/conversation.js#L226) 与 [RPC fixture](../web/test-fixtures/rpc.js#L130)，让测试拒绝旧接口，不做旧报文转换。项目配置、资源和终端 I/O 不因本轮被重构。 |

## 实施与验证顺序

1. 阶段一的[离线夹具](../crates/ash-migrate/src/flat_session_feasibility.rs)已验证：schema 47 可保留由 A 写入但仅在 B 路径可见的历史，私有段可读回原序列；另核对嵌套包含截点、空尾及选中／隐藏队列。v47 规划器自动生成范围与截点并经临时 SQLite 读回；该投影不是生产迁移实现。正式切换仍须核对完整引用／消费，并用确定性竞态测试证明快照和确认序列。迁移不能通过就停，不改实际数据库。
2. 建好 App 的提交、恢复和发布接口，切换 Agent、Provider 投影及外围回执，再接 RPC 和 CLI。公开结果和私有执行证据分别验证。
3. Web 用新快照／批次 fixture 切换数据通路，删旧回查与组目录。对账、队列竞态和异常收尾先跑类型与数据测试，再跑 history／queue／markdown／process／stability 浏览器场景。样式工程和真实节点连续性在实施时单独验收。
4. 按[设计 §7 同批交付](flat-session-design.md#7-迁移与验收)组织 schema＋迁移＋Store 与 App watch＋传输＋调用方；替代验证后再同批退役旧读写入口。迁移、Rust/TS 类型、App/RPC/CLI/Web 回归均通过才交付新 schema／协议；旧数据只经离线转换，旧客户端明确拒绝。阶段一未运行这些生产验收。
