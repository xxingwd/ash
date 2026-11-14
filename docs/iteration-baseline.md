# 首轮迭代基线与 worktree 整合记录

日期：2026-11-14（第 1—7 节基线为 2026-11-13）。实施清单仍唯一维护于 [todo.md](../todo.md)；本文保存 BASE 的代码核对、实际验证和整合去向，不另设任务勾选框，不替代生产契约。

## 1. 起点与保证范围

- 起点：`web` 分支的 `344da37`（`Checkpoint bot integration, context budgets, and web improvements`）。该提交保存原工作区 335 个文件的改动，包括 Bot／渠道、压缩预算、Web 改进和统一 TODO，没有把其他 worktree 的未提交修改包含进来。
- 新迭代分支：`feat/browser-recovery`，从上述提交创建；分支创建后工作区干净。
- 提交前检查了变更路径、常见凭证格式及文件大小，未发现命中；这是有限静态检查，不是全面安全审计。未推送远端，未清理其他 worktree，未迁移用户数据库。
- 第 1—7 节固定 checkpoint 时点的 BASE 与 worktree 事实；后续 DATA／MODEL、SDK／OPS 与 FILE 的实际交付和验证见第 8 节以后，不将目标规范当作已实现能力。

## 2. 实际测试基线

环境：Linux x86_64；rustc `1.100.0-nightly (e7769602a 2026-08-24)`；Cargo `1.100.0-nightly`；Node `v26.11.1`；npm `12.2.0`。本机 tmux 为 3.8，但本轮未运行需要真实 tmux 的忽略测试。

| 命令／入口 | 本轮结果 | 范围与限制 |
| --- | --- | --- |
| `git diff --check` | 通过 | checkpoint 提交前全部工作区改动 |
| `cargo fmt --all -- --check` | 通过 | Rust workspace |
| `cargo test --workspace` | 973 通过，2 忽略，0 失败 | 包含 `ash-app/tests/crash_windows.rs` 的 3 项和 CLI Ctrl-C 集成测试；忽略项未运行 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过 | 有 ts-rs 解析 `deny_unknown_fields` 提示和 nix 0.28.0 future-incompatibility 提示，不宣称依赖完全无告警 |
| `cd web && npm run check` | 通过 | 类型／格式／代码与样式检查、37 个单测文件的 321 项测试、Node helper／lint 的 51 项测试及生产构建；构建仍有大 chunk 提示 |
| `cd web && node controller.test.js` | 通过 | mock RPC：旧模型响应、branch／copy 恢复归属、草稿切换、删除隔离及确认反馈 |
| `cd web && node submission.test.js` | 8 个场景通过 | mock RPC：原身份／分支／模式、提升、旧模式归一、慢确认、Unknown 不循环与推送竞争 |

浏览器测试使用独立 loopback 动态端口的 Vite 服务及 Playwright mock RPC，不启动 App、不读取用户数据目录；通过 `ASH_WEB_TEST_URL` 指定地址，测试后关闭服务。默认 Playwright headless shell 缺失导致首次启动失败，之后以 `ASH_WEB_BROWSER_PATH` 指定缓存中的 Chromium 1248 完整浏览器，两套脚本通过。未安装浏览器或切换生产服务。

未覆盖：全量浏览器套件、真实触屏、多客户端真实后端竞争、真实 Provider／平台传输、Bot-worktree 数据导入及终端端到端生命周期。以上结果是 checkpoint 基线，不是未来 IndexedDB 或其他 worktree 实现的验收。

## 3. 执行链、IO 与状态所有者（BASE-02）

```text
App 命令
  → Runtime::handle / dispatch
  → Store::claim_authorized（先持久认领）
  → Runtime::start（注册唯一 ActiveExecution，启动独立执行任务）
      → Resources::prepare_execution
          → Store 读取 Session／Project／历史
          → Resources::agent 的 spawn_blocking 装配文件工具、PromptContext
          → context::load 重建已确认上下文
      → ash_agent::engine::run / Runner
          → 模型／工具／来源观察及候选校验
          → EngineEvent::{Stage,Inspect,Commit,Inbox,CloseInbox,...}
  → Runtime::engine_event / commit
  → Store 工作线程 / SQLite 事务
  → 确认回复成功后 Runner 安装候选
  → Runtime::completed / Store::finish_execution
  → 终态与必要完成报告同事务确认，再发布观察
```

| 状态／副作用 | 当前所有者与代码入口 | 保持边界 |
| --- | --- | --- |
| 命令、活动任务、停止、调度许可 | `crates/ash-app/src/runtime.rs` 的 Runtime／Scheduler／ActiveExecution | 控制域内一份权威；订阅者不认领执行 |
| 准备与模型／工具调用 | Runtime `start` 启动的任务；`Resources::agent`、`prepare_execution`；`crates/ash-agent/src/engine.rs` | 实际模型／工具 IO 不在命令分发内执行；文件装配使用 blocking worker，不据此宣称所有配置路径已去耦 |
| 执行内 State／Capabilities／ModelContext | `engine.rs` 的 Runner | 派生状态，校验并确认成功后安装；不是第二份持久日志 |
| 持久消息、输入、Parts、usage、baseline | `crates/ash-app/src/storage.rs` 的 Store 专用线程，`storage/messages.rs` | SQLite 提交是持久事实源；不由观察层补写 |
| 文件、子进程和外部网络效果 | 工具／协议／环境实现 | 可能先于结果确认发生，SQLite 失败不能撤销或证明其未发生 |
| 浏览器草稿与恢复身份 | checkpoint 为 `web/src/session-view.ts`、`controller.ts`、`preferences.ts` | 基线仍用 localStorage；后续已迁移至 `recovery.ts`／IndexedDB，见第 8 节；不当作服务端事实或启动授权 |

## 4. 输入、确认与控制矩阵（BASE-03）

本表记录现状，不改变三种输入模式或 Bot 推进政策。完整规则以 [COLLABORATION](../COLLABORATION.md) 为准。

| 边界 | 权威／确认依据 | 不得混淆的状态 |
| --- | --- | --- |
| 接受输入 | Runtime `send_user_input` → Store `send_mode`／`enqueue`，校验原身份、正文、分支与原模式；提交后发布 | 接受成功不是模型已启动或已消费；停止期间只允许原身份交权威比较，不接受新身份 |
| 启动资格 | Runtime Scheduler；Followup／Steer 可授予资格，Inject 本身不授予；显式 Resume 可授权已有队列 | 持久队列不等于临时启动许可，读取／重连不解除暂停 |
| 认领 | Runtime `dispatch` 调用 Store `claim_authorized`，以当前分支和许可原子认领 | 认领先于执行任务启动；崩溃后不能把 Claimed 当 queued 重放副作用 |
| 轮内预留 | Runtime `receive_inputs`，仅 Open、未取消、无停止屏障且无未确认预留时接受；Store `inbox` 取有界输入 | reservations 属临时控制，尚未消费；Followup 仅在绑定提升等契约条件满足时进入当前执行 |
| 提升／撤回 | Runtime 核对活动 execution、Open 与 reservations；Store 事务核对 queued 事实 | 提升不改原提交身份；不得转投另一 execution；已经预留不能绕过确认边界撤回 |
| 消费／输出确认 | Runtime `commit` 核对 staged PartId、usage、Received 与预留映射；Store `confirm_batch` 事务 | Received／consumed、Parts／usage、Summary／baseline 守原子边界；失败不安装候选、不提前消费 |
| Closing | Runtime `close_inbox` 把活动接收状态置为 Closing | 当前执行不重开，迟到输入留队，按模式和宿主许可处理后续执行 |
| 终态／报告 | Runtime `completed` → Store `finish_header`；`requests::finish_in` 在同一事务读取父当前分支并产生必要报告 | 普通完成报告 Inject，Bot 终态报告 Followup；进度不是空闲协调授权，终态不由 Web 回调补写 |
| Stop／恢复 | Runtime `pause_session`／`stop_scope`／`resume`，Bot 自动资格必要时持久关闭 | Stop 取消并等待范围收尾；失败、重启、报告、查询不自动解除暂停；取消不回滚已发生的外部效果 |

上述矩阵由代码路径和既有测试核对；BASE-04 的旧验收逐项映射、真实多客户端竞争仍未完成。

## 5. 兼容敏感点（BASE-05）

- 数据库当前 schema **21**。正常启动拒绝旧 schema，不自动迁移；Bot worktree 的异构 schema 20 不是主线 schema 20，当前迁移不承诺导入。见 [MIGRATING](../MIGRATING.md)、[Bots](bots.md)。本轮不运行迁移。
- WebSocket RPC 当前协议 **11**，`initialize` 明确检查；生成 `web/src/protocol.ts` 的契约测试本轮通过。DATA 只改浏览器存储，不因存储版本改变服务端协议版本。
- `MessageResult::Failed(String)` 当前持久存储和引擎运行时结果都丢失 typed 错误类别；RESULT-01／02 随 SDK 处理，不能让浏览器存储迁移顺带改变持久结果。
- `InputOrigin` 属可信来源；浏览器不能伪造渠道／Agent 权限。原始输入模式与提升后的有效投递意图分别保存，旧 uncertain 缺 mode 仍需按 Steer 核验，不生成新消息身份。
- Session／Branch 的选定分支、revision、Copy／Fork／Edit／Regenerate 身份及原操作参数必须保留。操作回复丢失不表示服务端没有执行；Unknown 保留原记录，不能自动新建或重放副作用。
- Bot 的 request_id、原通道路由、终态报告和停止许可不能由普通草稿或标签文本推导。DATA 不改变 Bot 配置、渠道资格或出站状态机。
- CLI 继续保留当前 model／skill 入口；本轮不采用旧 Bot 分支删除参数的变更。Ctrl-C 集成测试通过不代表新 CLI 行为已交付。

## 6. worktree 主要差异盘点（BASE-07／09，尚未全量验收）

以下为 `344da37` 时点的只读盘点。提交差额为“当前基线独有／该分支独有”；文件比较覆盖各 worktree 全部未提交路径，但仅对主要模块做了语义核对，不等于全部测试和交互已映射。

| worktree／分支 | HEAD | 提交差额 | 未提交路径 | 与当前同路径逐字比较 |
| --- | --- | --- | --- | --- |
| `.worktrees/bot`／`feat/bot` | `5ef7359` | 4／0，HEAD 已包含 | 110：90 tracked＋20 untracked | 29 相同、80 不同、1 当前无同路径文件 |
| `.worktrees/gemini-protocol`／`feat/gemini-protocol` | `bbc83f4` | 6／0，HEAD 已包含 | 17：15 tracked＋2 untracked | 1 相同、15 不同、1 当前无同路径文件 |
| `.worktrees/project-terminals`／`feat/project-terminals` | `2a45519` | 1／3，分叉 | 8：7 tracked＋1 untracked | 5 不同、3 当前无同路径文件 |

### Bot：主要实现已吸收或被后续实现替代

- `ash-web/src/{channels,qq,weixin,channel_regressions}.rs` 与 Bot worktree 逐字相同；`ash-app/src/storage/{bots.sql,requests.rs}`、`project.rs` 和 Agent Profile 等主要文件亦相同。不据此宣称真实平台联调通过。
- 当前 Bot 管理增加单 Bot 查询与专用删除；渠道删除后重建先查持久去重映射，再为新绑定生成新 MessageId，并有重建／回滚／重启回归。保留当前实现，不迁回旧分支从渠道和 external_id 派生旧消息身份的方案。
- schema 21 与来源快照／ToolContribution／ToolPolicy 替代旧 Bot 分支的异构 schema 20 和 ExtensionKind 接口。子 Agent 责任命名、复用指导和 CSS Module 界面亦有当前后续实现，不用旧整文件覆盖。
- 旧分支删除 CLI model／skill 参数的变化本轮不采用，保留当前公开行为。
- 尚未闭合：80 个不同文件中的全部测试断言、CLI／模型选择差异和全部表单交互没有逐项功能映射；BASE-07／09 保持未完成，不删除 Bot worktree。

### 项目终端：基础管理已替代，协议和增强仍有差异

- 当前 `ash-app/src/terminal.rs`＋RPC 已替代分支 Web 私有 manager／HTTP 基础管理职责；保留 App 作为管理入口，不迁回 Web 权威。
- **外部资源身份不兼容**：当前 socket 使用规范目录派生 UUID、session 为 `{project}_{id}`；分支使用目录 SHA256、`ash-{project}-{id}`。不承诺旧终端资源透明续接，不清理分支 tmux 资源；采用分支行为时保留当前身份或明确迁移／不迁移策略。
- 未吸收：按首帧实际尺寸启动并等待服务端 ready、detached 语义、有限自动重连／隐藏 detach、消费 ACK 流控、卡住输入 timeout 及 child 收尾差异。ACK 前后端必须成对整合，不单迁一端。
- Rename、tmux copy-mode、本地搜索、连字、OSC／剪贴板等属于 TERM 可选增强，保留分支供逐项评估，不因分支存在代码而宣称端到端支持。
- 分支的 `web/terminal-projects.test.js`、`web/src/terminal-connection.test.ts` 和 `ash-web/src/terminal/tests.rs` 仅登记为待适配回归入口，本轮未运行。BASE-07／09 保持未完成，不能据此删除终端 worktree。

## 7. Gemini 去向（BASE-08）

**决定：暂缓至独立的 Gemini 原生协议整合迭代，不纳入本轮 DATA，不列为当前已支持协议。**该决定仅确定排期，不放弃实现、不清理资源；恢复实施时须在主任务清单另列实际交付任务，不能用已完成的去向决策代替功能验收。

- 保留 `feat/gemini-protocol`（HEAD `bbc83f4`）及 `.worktrees/gemini-protocol` 的 17 项未提交修改。`gemini.rs` 与分支的 `tool_schema.rs` 为未跟踪文件；分支名不保存它们，未另行保存前不得删除 worktree。
- 共用 `tool_schema.rs` 与当前逐字相同，登记为已吸收；原生 `streamGenerateContent`、鉴权、工具、图像、reasoning／thoughtSignature、模型发现和设置入口尚未整合。
- 分支仍用 wire JSON `bytes/4` 与旧 PreparedModelRequest，usage 缺失值补零且错误分类较旧；未来必须接入当前 prepared request／estimate／budget key／output reserve／ModelUsage 和 typed 错误契约，再跑定向回归，不能直接复制旧适配器。
- 当前 `ash-protocol/src/lib.rs` 仍只有 Anthropic、Completions、Responses 三种协议。后续采用或改变暂缓决定时更新本节及主任务状态，不把 HEAD 已包含当成功能已交付。

## 8. DATA 与 MODEL-03 实施记录

日期：2026-11-14。本节是基线之后的功能交付，不回写第 2 节历史测试计数。

### 实现与决策

- 使用 production `idb 8.0.4`，一个懒加载共享连接、IndexedDB `ash-recovery` v1／`recovery` 仓库，typed 五类记录；`fake-indexeddb 6.2.8` 仅用于开发测试。
- 多标签页选择事务 revision CAS：共享目标的过期保存／清理报冲突，保留本地内存，不自动覆盖或抢占；null tombstone 阻止旧保存复活。不增加跨标签页调度器或第二份服务端历史。
- 旧 localStorage 按 key 惰性迁移，提交后才删仍未改变的源。有效 IDB 现值／墓碑优先，残留损坏旧源保留并明确提示。旧 uncertain 缺 mode 按 Steer 恢复；损坏操作不静默变成新请求。
- view 准备去重并校验导航代次／删除状态；同一 view 的保存／转移／确认串行。创建转移、成功发送的身份＋草稿清理、分支返回草稿＋确认各为单事务，失败前不改变内存归属；旧 autosave 不复活已确认草稿。
- 重复 session_deleted 共享 cleanup。异步从主会话进入同 owner 的看板时，surface／workspace tab／通知显式同批发布，避免旧主视图将 conversation 校正回 info。
- DATA 不变更 SQLite schema 21／RPC v11、附件协议或服务端队列；pagehide 只尽力提交，升级前须关闭只使用 localStorage 的旧版本标签页，禁止失败后静默降级。
- 同批独立交付 MODEL-03：新草稿的可选 `model` 随草稿保存，空草稿也保留选择；不再调用全局 model/setDefault。首次提交冻结原 CreateRequest.model，已有 Session 仍只改自身。后续 MODEL 其余能力已继续交付，见第 9 节。

### 验证与边界

- storage 单测直接使用真实 fake-indexeddb 请求／事务；生命周期 blocked 仅向真实 OpenDBRequest 注入事件，blocking／terminated 使用真实升级／关闭触发。事务故障覆盖请求 success 后才 abort，不能把 request 完成当 tx.done。
- `recovery.test.ts` 覆盖迁移、损坏、配额、CAS、墓碑、多记录原子性和大快照；`session-recovery.test.ts` 覆盖发送／分支原子确认、失败回滚、旧 autosave、慢恢复删除、重复删除和新增附件保留；`session-view／board／store` 复用既有 view／workspace 身份测试。
- mock RPC 的真实 Chromium 回归：`controller.test.js`、`recovery.test.js`、`submission.test.js`、`composer.test.js`、`branch.test.js`。覆盖事务失败不发 RPC、原请求重试、主视图／看板归属、双标签冲突、DOM／焦点／选区与局部模型选择；mock 服务代理指向不可用 loopback 地址，不连接全局后端。
- 隔离真实 `browser_fixture`＋Vite 代理下，`recovery-real.test.js` 两场景通过：丢回复后关页、新页以同 MessageId 核验，SQLite 仅一条原输入且恢复记录同事务清理；双标签旧 revision 提交不发 create/send，胜出磁盘草稿与另一页内存均保留。测试后关闭服务并清理自己创建的数据目录。
- Rust／前端在 DATA 初验时已通过，后续含 MODEL／SDK／OPS／FILE 的整体树验证见第 12 节，不将较早计数当作最终检查。
- **已确认的基线失败**：完整 `session.test.js` 到归档设置横向适配断言 `Archived conversations fit the settings panel` 失败；将 `344da37` 原前端通过 git archive 放到临时目录、独立服务及真实 fixture 运行，同一断言亦失败。未改弱该断言或顺带改样式；它不是 DATA 引入的回归，不能宣称全量浏览器套件通过。
- 平台为本机 Linux／Chromium 1248。未验证真实触屏、其他浏览器、真实关页最终防抖一定提交或真实 Provider；没有把 mock、模拟 viewport 或合成 pagehide 当作这些保证。

## 9. MODEL：唯一默认权威与 Bot 覆盖

- SQLite preferences 继续为普通／子默认唯一持久权威；不同时引入 YAML 默认。保留 CLI 显式启动模型的既有持久更新行为，新增 child_model 空时跟随普通默认。
- 新子不继承父当前模型，默认变更不改已有普通会话／子 Agent。Bot 保存当前 nullable model_override，在后续执行／手动压缩解析跟随；活动请求保持旧快照，模型切换复用 continuation floor。
- `session/setModel` 对 Bot 同事务固定显式覆盖；catalog 后来删失仍沿用执行准备回退，保留覆盖／子默认选择供修正；新无效引用拒绝。
- schema 22 离线迁移旧 Bot 当前实际模型为显式覆盖，原 creation_spec 和旧事实不重写。RPC 参数按方法拆分，协议 v12、DTO 已导出；后续 OPS 为 schema 23，v12 不变。
- 前端两个默认设置入口与 Bot 跟随／覆盖读取必有字段，不从实际 model 猜测模式；目录刷新共用 actions.refreshModels，保存只读一次目录、不新增项目广播。
- `model-defaults.test.js`、Bots mock／表单反馈／样式隔离、controller／recovery Chromium 回归通过；真实独立 browser_fixture 的 settings.test.js 通过，覆盖 Provider 保存、脱敏密钥、MCP／Skills、键盘和响应式主题。局域网 HTTP 无 randomUUID 已改用现有 uuid.v4 并补单测。
- 迁移仅临时 fixtures，未操作用户目录。旧版前后端需同步更新，已启动旧宿主不会因代码改动自动升级。

## 10. SDK／RESULT：独立内存运行

- 公开 `ash_agent::memory` 注入已有 Agent／ModelClient／初始 current context／取消／Limits，无 App／Project／SQLite。运行句柄封装确认应答，观察者只读有界临时预览，完整已确认 Parts 从最终结果返回。
- 新 `run_with_failure` 与旧 engine::run 共用 Runner，运行时保留 AshError，旧持久 MessageResult 不变；Inspect 的宿主错误不再字符串化为伪协议错误，仅真实协议可重试错误进入原重试策略。
- Host sticky 拒绝优先于取消，候选拒绝不安装；临时尾部在确认／退出撤销，最终 watch 快照以 outcome 真实 usage／confirmed 数结算，慢／无人观察不阻塞。
- `parts::{validate_part_update,validate_stage_order}` 是内存和 App 两个真实宿主共用的纯验证；预算／UTF16／UI状态／预留仍属各宿主，不发布巨型 Host trait。
- 外部 consumer 测试 14 项和公开 memory example 通过，覆盖工具往返、typed 错误、取消、无人观察、宿主关闭、Inspect／Commit 拒绝与预览撤销。仅进程内确认、不暴露轮中注入、不承诺外部效果回滚或持久多轮，见 [SDK](embedded-agent.md)。

## 11. OPS：受信程序和模型共用领域操作

- App 私有字段句柄表达受信程序代表 owner Session，真实已接受 user 输入仅因果来源，模型工具仍经活动 execution／取消校验；不伪造 ToolContext 或 Part、不开放 RPC 自构宿主身份。
- typed create／followup／inject／list／wait／interrupt 共用关系校验和 Store／Runtime 操作，保持根／直属子、Profile、数量、同项目和 Bot 原 request_id 约束。
- schema 23 分开 host OperationId 与 tool PartId，接受 ledger 保存完整参数与原收据至 owner 删除；target 删除不清收据，重试不重建／唤醒目标，也不因今天的默认或 Branch 变化改投。创建／首输入／Bot 关联原子确认。
- 中断绑定接受时 execution，重放不取消新任务；有界宿主 wait 与活动工具 wait 分开，不消耗子任务许可、不改变 at_capacity 账本。补实证红绿回归：128 个 wait 接收端丢弃后，新有效 wait 容量检查前回收，避免假性过载。
- 公开 collaboration example 在临时库无网络完成并行创建、精确重放、投递、查询、等待和中断；程序操作回归覆盖改参／关系越权／丢回复／target删除重启／Bot 路由／Stop／等待关闭。持久 Workflow、深层拓扑和跨工作区未交付，见 [程序协作](programmatic-collaboration.md)。

## 12. 集成验证与 FILE 交付

- `cargo test --workspace -- --test-threads=4`：本批初验 **1,028 passed、0 failed、2 ignored**；其后保留并行压缩图片改动的完整工作树再验 **1,032 passed、0 failed、2 ignored**。`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 均通过，保留既有 ts-rs 解析／nix future-compatibility 提示。并行改动不冒领为本批 SDK／OPS／FILE 交付。
- 默认高并行的 workspace 检查曾两次超过工具 300 秒期限（一次停在 Web、一次慢 Copy）；不能计为通过。慢 Copy 单独运行 1.83 秒通过，限制测试并发后的全 workspace 通过；未删除／ignore 相关测试。
- 全部 schema 迁移 Python 测试 **72 passed**，repair **13 passed**；两个公开 Rust 示例均已实际运行通过。全部使用临时目录，未迁移用户库、未提交／推送、未清理其他 worktree。
- FILE 后端 11 项通过：raw 字节／准确头／中文安全文件名、空／大文件、真实增长／短读、关闭取消／断连释放、路径／symlink／FIFO／设备与同源检查。短读断言核对 IO UnexpectedEof 原因链，不匹配展示字符串。
- FILE 真实 `file-download.test.js` 完整通过：标题栏／文件行／菜单原生保存、UTF-8 文件名、空／二进制／超大／错误预览下载、HTML parent 访问阻断、SVG 实际解码／刷新、亮暗桌面／窄屏／模拟触摸、键盘、DOM／焦点／选区与取消。原生 image 首次 probe 结束不能算 ready，须实际 load/error；未完成切目标移除旧 owner，已解码图保留节点。移除 img 不宣称一定中止浏览器网络传输。
- 前端 raw 接口 mock 的 board 17 场景与 resource-icons 通过。完整 workspace 套件已过文件／Markdown／HTML／Git／失败重试／DOM／窄屏段，末尾终端关闭后即时断言旧 tab selected 失败；navigation 在订阅释放计数断言期望 1、实际 2 失败。未削弱这两项断言，未将它们确认为原基线同样失败；保留为范围外待查，不宣称全量浏览器通过。
- 最终 `npm --prefix web run check` 通过：**41 个文件／418 个 Vitest 单测、51 个 Node helper／lint 测试**；格式、类型、代码／样式 lint 和生产构建通过，保留大 chunk 提示。既有 panels 保留历史测试按完成资源设置 ready=true，保留原数量／对象身份断言，pending 淘汰由新增 detail-state 回归独立验证。
- 样式工程：FILE 下载复用现有共享 icon-button／Tooltip／Kobalte 菜单；外部行几何归 FileTree 私有模块，默认选择布局归 ModelsSettings 私有模块，无跨组件皮肤覆盖。长按菜单在触发项所属 dialog 中挂 Portal，避免被模态抽屉隔离；Kobalte 关菜单后以 microtask 激活原生 anchor，实测触摸长按菜单下载字节一致。视觉与交互在上述实际浏览器矩阵范围通过；模拟触摸不等于真实物理触屏，未扩称其他浏览器或平台。
- 收尾已停止自建 Vite 5198 和 browser_fixture、清理自己的临时数据目录；用户服务未停止。分支仍为 feat/browser-recovery、HEAD 为 checkpoint 344da37，本批改动未提交或推送。
