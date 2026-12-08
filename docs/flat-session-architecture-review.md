# 扁平会话：架构评审与切换清单

> 静态评审，尚未实施。协议与存储定义以[扁平会话设计](flat-session-design.md)为准；此处记录依赖、切换门槛与验证计划。具体旧函数、分支及删除条件见[旧代码清理清单](flat-session-cleanup.md)。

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
| **订阅和提交竞态。** 当前认领会异步提交，再由 Runtime 安装执行状态，[runtime.rs:587](../crates/ash-app/src/runtime.rs#L587)、[runtime.rs:611](../crates/ash-app/src/runtime.rs#L611)；观察器是注册后转发单项变化，[observation.rs:75](../crates/ash-app/src/observation.rs#L75)、[observation.rs:99](../crates/ash-app/src/observation.rs#L99)。 | Store 提交、Runtime 临时基线、watch 注册和首次快照用同一个逻辑切点。新 watch 先送 RPC 快照响应，再送本 watch 第一批。已提交未发布、在快照期间发生的直接写入都必须纳入同一顺序；不引入持久 outbox。 | 竞争打开 watch 与认领、收尾、定时写入；每个提交恰好由切点内或切点后一路负责。提交结果不明时不假确认；背压只关闭受影响 watch。 |
| **旧前缀被回填。** 当前临时位置依赖活动 parts 列表，持久位置按 Turn 分配，[active_parts.rs:73](../crates/ash-app/src/active_parts.rs#L73)、[transactions.rs:594](../crates/ash-app/src/storage/transactions.rs#L594)。并行工具可能反序完成，[engine.rs:1094](../crates/ash-agent/src/engine.rs#L1094)。 | 公布位置前确定其稳定身份；较早已发布位置未结算时不得提交更晚的公开位置。每个新确认 Item 都进入 watch 批次，包括 `error.added`；私有截点不推进公开头。因前置位置未结算，后完成的结果可先在执行侧等待，不等于必须串行执行工具。 | 测并行工具反序完成、插话认领、失败收尾、空输出停止；反复读同一 `through` 的前缀保持一致。测试稀疏位置和超过 JS 安全整数的游标；不凭相差 1 判断缺口。 |
| **流式重试抹掉已显示输出，或传播原始错误。** 当前重试会清 parts，收尾会移除临时项，[engine.rs:978](../crates/ash-agent/src/engine.rs#L978)、[runtime.rs:1223](../crates/ash-app/src/runtime.rs#L1223)；子 Agent 完成结果还会进入面向模型的文本，[requests.rs:63](../crates/ash-app/src/storage/requests.rs#L63)、[turn_parts.rs:47](../crates/ash-app/src/turn_parts.rs#L47)。 | 发布过且可结算的半截用原 ID 保存，新尝试用新 ID；公开错误从类型化原因映射脱敏、限长文案，不直接转发 Provider 或 SDK 的原始错误。子 Agent 的模型投影也不带原始错误，即使该错误出现在完成通知而不是 `kind: error`。区分传输提前结束、正常长度限制、显式取消；取消仍允许精确执行的收尾，同时拒绝迟到的成功写入。 | 分别测首字前失败、部分输出后重试成功、退避中取消、EOF 耗尽、正常长度限制、工具副作用未知；模型请求、父 Agent 和普通客户端都不泄露原始错误。 |
| **离线迁移表面成功却丢历史或模型上下文。** 旧路径使用包含端点的祖先截点；模型还依赖 Provider floor、摘要和预算基线，[turn_history.rs:23](../crates/ash-app/src/storage/turn_history.rs#L23)、[turn_context.rs:219](../crates/ash-app/src/turn_context.rs#L219)。 | 从 schema 47 每条真实可见路径重建可证明的固定前缀；保留空尾、私有截点、隐藏分支、未认领队列、附件、回执和引用。不能证明原续接凭据可用时保留事实但不用它构造续接。 | 对照旧库夹具和各 Provider 的请求投影：有序内容、工具配对、消费证据、缓存／预算指纹逐项比对。合法路径不能等价表示就停，不替换源库，不加运行期旧格式回退。 |

## Web：替换数据通路，保留交互

| 范围 | 删掉或替换 | 保留与验证 |
| --- | --- | --- |
| RPC、订阅与目录 | [rpc-client.ts:64](../web/src/rpc-client.ts#L64) 由 scope 路由改为 `watch_id`／`seq`；移除 [subscriptions.ts:231](../web/src/subscriptions.ts#L231) 的成员回查和变更行补读。看板不再为每行持有协作观察（[agent-board.tsx:59](../web/src/components/agent-board.tsx#L59)）。 | `catalog` 与详情独立缓存；目录移出不清草稿。安装快照时完成 watch 路由注册；单 watch 失效不重连整个连接。切同根成员不重开目录，隐藏的 DOM 缓存不持有后台正文 watch。 |
| 历史、队列与回执 | [history-reader.ts:113](../web/src/history-reader.ts#L113) 删除脏 ID 和 `itemOverviews` 补读；[queue-reader.ts:65](../web/src/queue-reader.ts#L65) 删除首窗失效刷新；[composer.tsx:116](../web/src/components/composer.tsx#L116) 不再从 pending Turn 拼队列。 | 历史首屏固定 `through`；历史分页和实时确认分别记已覆盖范围与最新头。按服务器队列版本拒绝旧页，保留同提交 ID 的结果不明恢复、回执与送达反馈；ACK 不插正文行。 |
| 正文渲染 | [conversation.tsx:477](../web/src/components/conversation.tsx#L477)、[conversation.tsx:961](../web/src/components/conversation.tsx#L961) 删除服务端目录和组读器；不把 Item 再包装成伪 Turn。 | 按 Item ID 保留现有节点和[连接态移动](../web/src/components/item-placement.tsx#L11)。本地只分组连续范围，组的最后工具仍作未封口标题；临时与确认用一套行渲染。浏览器检查选区端点、焦点、阅读锚点、草稿及手动折叠，不只比较屏幕最后的文字。 |
| 详情、复制与控制 | [session-details.ts:23](../web/src/session-details.ts#L23) 不再依赖 `durability` 或 Turn；[conversation.tsx:896](../web/src/components/conversation.tsx#L896) 不由 Turn 猜复制槽；[controller.ts:1262](../web/src/controller.ts#L1262) Stop 改成匹配执行 ID。 | 保留详情按需、观察代次与请求代次校验。最后 Text 为空不回退；仅截断时读全文。隐藏分支／编辑／重新生成入口，保留队列撤回、文字复制和 Stop；不顺带重写组件样式。 |

## 其他调用方：不是 Web 改完就能切换

| 调用方 | 同批调整与必须保留 |
| --- | --- |
| **Bot、渠道、定时任务** | [storage.rs:1633](../crates/ash-app/src/storage.rs#L1633) 当前收尾和子 Agent 报告／Bot 投递一起提交；[bots.rs:730](../crates/ash-app/src/storage/bots.rs#L730) 与 [bots.rs:842](../crates/ash-app/src/storage/bots.rs#L842) 用输入、消费进度、来源和输出范围。把这些替换成私有关闭标记或既有账本，不以显示头或物理认领代替消费。定时合并改查目标分支精确队列，保留 occurrence ID 和投递幂等（[schedules.rs:133](../crates/ash-app/src/storage/schedules.rs#L133)）。 |
| **Goal、协作、宿主工具** | 保持证据、来源、当前执行授权三者分离；合法但从未落盘的调用来源可以继续指向原调用，不补造 Item（[goals.rs:233](../crates/ash-app/src/storage/goals.rs#L233)）。[operations.rs:170](../crates/ash-app/src/storage/operations.rs#L170) 的重放不能命中替代执行。按新引用和执行身份同步宿主 DTO／面向模型的协作读接口，不改变信任域。 |
| **CLI、嵌入 App 与 examples** | [modes.rs:58](../crates/ash-cli/src/modes.rs#L58) 的 Turn 失效回查改用 App 的同一观察接口；[app.rs:638](../crates/ash-app/src/app.rs#L638) 的 `export_history` 停止返回 Turn 成对结构，迁移 examples 和 fixture。CLI 保持 stdout 有序、完整、不重复；需要全文才补 Detail；`drain` 后补齐确认尾部，保持 Ctrl-C、stderr 和终止退出语义。 |
| **复制整会话、Debug、导出** | `session/copy` 与 `copyTarget` 不同，建议保留整会话复制，用分支／Item／截点映射保持内部引用和外部来源，不复制运行授权；用旧夹具比对复制范围（[rpc.rs:881](../crates/ash-web/src/rpc.rs#L881)、[turn_history.rs:290](../crates/ash-app/src/storage/turn_history.rs#L290)）。旧三个 Turn Debug RPC（[rpc.rs:641](../crates/ash-web/src/rpc.rs#L641)）退役；首版正文诊断用当前分支读取，隐藏与游离旧库内容用离线审计，不复建 Turn 调试 DTO。 |
| **发布资料、生成类型及测试** | 切换时同批更新 `DESIGN.md`、`PROTOCOL.md`、`COLLABORATION.md`、`MIGRATING.md`、`web/README.md`，Rust DTO 与 TS 生成产物一起发布。先替换 [conversation fixture](../web/test-fixtures/conversation.js#L226) 与 [RPC fixture](../web/test-fixtures/rpc.js#L130)，让测试拒绝旧接口，不做旧报文转换。项目配置、资源、终端 I/O 和 Bot 普通 RPC 不因本轮被重构。 |

## 实施与验证顺序

1. 先准备旧库夹具、引用／消费对照和协议样例；用确定性竞态测试证明快照和确认序列。迁移不能通过就停，不改实际数据库。
2. 建好 App 的提交、恢复和发布接口，切换 Agent、Provider 投影及外围回执，再接 RPC 和 CLI。公开结果和私有执行证据分别验证。
3. Web 用新快照／批次 fixture 切换数据通路，删旧回查与组目录。对账、队列竞态和异常收尾先跑类型与数据测试，再跑 history／queue／markdown／process／stability 浏览器场景。样式工程和真实节点连续性在实施时单独验收。
4. 迁移、Rust/TS 类型、App/RPC/CLI/Web 及回归通过后才同批交付新 schema／协议；旧数据只经离线转换，旧客户端明确拒绝。本次未运行这些实现测试。
