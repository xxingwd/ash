# 首轮迭代基线与 worktree 整合记录

日期：2026-11-14（第 1—7 节基线为 2026-11-13）。本文保存 BASE 的代码核对、实际验证和整合去向，不替代生产契约。文中的旧任务编号与勾选数是当时的记录；当前功能需求见[路线图](../ROADMAP.md)。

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

## 13. 独立 worktree：Harness 装配

起点：用户要求提交并合并到 web 后，上一批保存为 `2b28ef5`，web 快进至同一提交；运行根目录未改源码内容。新分支 `feat/harness-environment`／`.worktrees/harness-environment` 从该 web 创建，本节及后续修改只在此 worktree；本轮未提交、未合并或推送，根目录 web 保持干净。

### 设计与实现

- ASM-01 的准备任务／阻塞 IO 边界原本已存在；本次将具体 Resources／PreparedExecution 提取到 `harness.rs`，区分事实读取、环境解析、Agent 资源装配与上下文构造，不复制 Runner／Scheduler。
- D02 沿用完整 AgentConfig 的已解析定义快照，新增 `create_session_with_config` 验证严格 Profile、有效模型并复用 Store 精确重试；无新名称注册表、持久闭包或 schema。默认 create_session／Bot／子 Agent 行为保持。
- `open_with_harness` 支持原默认能力和显式 Tool／Extension 注入；custom 不构造产品 Instructions／Skills／MCP／Collaboration，但保留 Project 目录／Environment。重开重新注入资源，缺失严格选择明确失败而不重放原输入。
- 独立审查及红绿回归确认旧 Capabilities 无条件豁免协作工具缺失；现只在实际 Collaboration 来源已安装时保留角色豁免。未安装来源的自定义 App／直接 SDK 不再静默去掉必需工具后请求模型；legacy Profile 行为不变。
- 公开 harness example 在同一 App／Runtime 中组合两套 Profile、固定指令及工具，真实往返并取得已确认工具事实。慢 Extension 准备不阻塞另一会话／查询／Stop。运行时资源的共享 Arc 只提供能力，执行私有上下文与确认状态仍属 Runner。
- schema 23／RPC v12／AgentConfig 持久形状不变，不启动 ENV、压缩插件或待定 Workflow；使用与限制见 [Harness](harness.md)。

### 实际验证

- 所有命令 cwd 为新 worktree，显式 `CARGO_TARGET_DIR=$PWD/target`、`CARGO_BUILD_JOBS=4`，没有链接根目录 target／node_modules／dist 或用户数据库。Web 工具通过本地 `npm ci --no-audit --no-fund --cache ../target/npm-cache` 独立安装，锁文件未变；未启动任何服务。
- 公开 `cargo test -p ash-app --test harness --locked` **10/10**、`cargo run -p ash-app --example harness --locked` 通过。
- `cargo test -p ash-agent -p ash-app --all-targets --locked -- --test-threads=4`：**568 passed、2 ignored**；包含原有 App／Agent／crash 回归及新公开测试。定向 Clippy 通过。
- 最终默认特性 `cargo test --workspace --locked -- --test-threads=4`：**1,043 passed、0 failed、2 ignored**。`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 通过；保留既有 ts-rs 属性解析和 nix future-compatibility 提示。
- 中途关闭内嵌 UI 的 Web lib 检查曾为 96 通过／2 失败：静态资源测试仍期望内嵌页面、DTO 格式化依赖尚未安装。未改弱断言；安装独立工具、恢复默认特性后 Web 原 98 项全过。首次全 workspace 编译连测试超过工具 300 秒期限，不计通过；产物就绪后的完整重跑通过。
- 未重跑浏览器套件或真实 Provider；本轮没有 Web 源码、HTTP／RPC DTO 或数据库迁移变更。未将旧浏览器失败记录当作已修复。收尾只读核对运行根目录仍为干净 web，所有实际写入均限新 worktree。

## 14. 独立 worktree：推进策略与准入

本轮继续在 `.worktrees/harness-environment`／`feat/harness-environment`，沿用第 13 节隔离边界，保留此前未提交的 ASM 改动。未提交／合并／推送，未构建根目录产物、重启服务或迁移用户数据库。

- POL-01—09／D05：将现有模式／来源→推进意图、Bot 自动唤醒条件、完成报告模式、终态暂停规则集中为内部纯 `progression`。Runtime 仍唯一授予 Scheduler 许可并在 dispatch 检查当前状态、Store claim；无新驱动 trait、活动 Map、调度器或队列。
- 用户输入、协作输入、完成报告与可信通道只在 fresh 接受后提出意图；查询、重订阅、重复请求不创造启动资格。持久 enablement、进程权限、Stop 屏障分开，Resume／Closing／FIFO／预留／提升／撤回不重写。
- 终态及必要报告仍在同一 Store 事务，父当前选定 Branch、稳定报告 ID、Bot 原 request／任务关联都未移到事件处理器；只把报告模式判断改为纯函数。
- 4 项纯规则回归覆盖来源×模式、自动准入／暂停／Stop、报告模式与授权分离、所有 MessageResult（包括不同 Stopped 原因）的暂停行为。
- 3 项真实 Bot 回归：自身模型失败后迟到报告保持暂停，host.list／重订阅不唤醒，显式 enable 只处理报告而不重试旧输入；idle Bot 收到真实子宿主 Inject 进度不请求模型，合法后续任务完成可唤醒并消费进度；父 Bot 切换分支后完成报告落当前分支且保留原 request 路由。复用现有确定性模型，仅增加默认关闭的失败开关，通过 gate／drain 屏障计数，不用固定 sleep 或直接 Store 造输入。
- 独立源码审查与旧版本对照指出提取曾把 Bot 查询提前到所有完成／已停止 dispatch；已恢复原短路读取，避免增加终态已提交后的可失败读取。新增策略不改变错误传播／发布收尾边界。
- 回归映射及准确保证见 [推进策略](progression.md)，同步 DESIGN／COLLABORATION／D05 和唯一 TODO。POL 是现有行为保持与结构边界验收，不代表 CHECK 的全部输入竞争、ENV、Goal 自动续跑或持久 Workflow 已实现。Workflow 31 项仍待定。

实际命令与结果（全部 cwd 为新 worktree，`CARGO_TARGET_DIR=$PWD/target`、`CARGO_BUILD_JOBS=4`）：

- 新 3 项 Bot 回归分别 focused 通过；`cargo test -p ash-app --lib progression::tests --locked` **4/4** 通过。
- `cargo test -p ash-app --all-targets --locked -- --test-threads=4`：**361 passed、2 ignored**。
- `cargo test --workspace --locked -- --test-threads=4`：**1,050 passed、0 failed、2 ignored**。首轮含重编译检查在 180 秒工具期限内未跑完，未计通过；完整重跑通过，未 ignore／删除慢测试。详细日志 `/tmp/ash-progression-workspace-final.log`。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`git diff --check` 通过；保留原 ts-rs 属性解析和 nix future-compatibility 提示，Clippy 日志 `/tmp/ash-progression-clippy.log`。
- schema 23／RPC v12／持久形状不变；未重跑浏览器／真实 Provider／真实消息平台，未声称旧浏览器失败已修复。根目录只读核对为干净 web、HEAD `2b28ef5`，运行进程仍使用原根目录来源。

## 15. 独立 worktree：已有 Project 工作区首版

继续只在 `.worktrees/harness-environment`／`feat/harness-environment`，保留前两轮 ASM／POL 未提交改动；本轮未提交／合并／推送。工作区选择是已注册 Project 资源引用，不启动待定 Git／Workflow。

### 实现与边界

- D03／ENV-01：逐项核对产品 Project、parent/root、项目／会话快照和推送、Web 归并与导航、Copy、Stop、删除的同归属假设。保留 Session.project_id 和同产品 Project 子树约束，用独立 `session_workspaces` 表固定执行资源；Project.directory 为唯一路径真值，不新建目录注册表或第二份 cwd。盘点与公开 API 见 [工作区](workspaces.md)。
- 原根创建默认归属目录；原 host.create 和真实模型 spawn 在事务中复制父固定工作区。可信 Rust 新增 App::create_session_in_workspace／Collaboration::create_in_workspace 显式选择，App::workspace 仅查询元数据，不做 FS 或启用执行。模型 schema／RPC DTO／Scope 未改，仍为 v12；Web 暂无资源选择和跨目录侧栏。
- 根 Session／Branch／绑定、子创建／首输入／原 Bot request 关联／绑定／OperationId 在原事务接纳。workspace 参与完整宿主指纹，改参冲突；精确重试先比较／重放，不因今天目录删除而否认旧创建，不重建已删 target。
- 独立审查发现最初将 spawn_blocking(resolve).await 放入 Runtime 命令链仍会占住分发，以及先 FS 再比较破坏根创建精确重试；已改为轻量 Prepare 命令→调用方在 Runtime 外预检→最终命令重验并原子接纳。默认模型创建只继承引用、首次执行验证，不额外等待文件系统。无新调度器或许可账本。
- 执行准备只读取固定引用，解析目录再装配工具／PromptContext；Instructions／Skills／MCP／模型 Environment 使用同一目录。目录缺失或 canonical 路径被重定向时报错，不退回归属项目；不保证冻结所有文件内容或同路径 inode。活动绑定不因别的会话选择而变化，原刷新边界保持。
- Copy 在原事务保存引用到独立根，不复制子树／资源所有权／启动资格；Stop 和删除仍按 root，不影响资源 Project 下无关会话，删除仅释放 SQL 引用，不删除用户目录或修改。绝对／目录外路径、普通文件 symlink、取消与超时仍使用原工具规则。
- 本轮只勾 ENV-01／03／04／05／06／08／11。ENV-02 的受管资源类型／所有权、ENV-07 仓库／实际资源代际、ENV-09 受管 worktree 恢复、ENV-10 资源租约与释放、ENV-12 完整刷新／恢复矩阵仍未交付；已实现子项不替代整项验收。Workflow 31 项继续待定。

### 升级与实证

- SQLite schema **24**：新库建立 session_workspaces；旧 23 在 recover 前拒绝并提示 `migrate-schema24.py`。离线脚本只新增表并按所有旧 Session.project_id 回填，源形状／锁／0600 备份／回滚／幂等／外键与完整性检查齐备，不访问目录、不改历史或恢复授权。此前版本脚本继续输出固定各自版本。
- 新迁移 **9/9**；全部 schema Python **81/81**、repair **13/13**。真实 Rust App 的旧迁移链回归由临时 schema 22 依次运行 23、24，再重开核对历史和宿主操作；23 中间态仍拒绝启动。只是临时 fixture，未迁移用户数据。
- `tests/workspaces.rs` **8/8**（独立重复运行亦通过）：双环境真实 read/write/bash、AGENTS／同名 Skills、归属／关系／订阅隔离、重开／Copy、精确重试／换目录冲突、失效目录、Stop／删除。另用 Tokio 单 blocking worker 被 gate 占满，证明根与子 preflight 时项目查询仍可响应；无固定 sleep。
- Unix `tests/workspace_mcp.rs` **2/2**：两个真实 stdio MCP 子进程从不同工作区报告 cwd，与模型 Environment 一致且 owner 目录无启动标记；真实 spawn_agent 默认继承父引用并保留子角色权限上限。
- `cargo test -p ash-app --all-targets --locked -- --test-threads=4`：**372 passed、2 ignored**。
- 最终 `cargo test --workspace --locked -- --test-threads=4`：**1,061 passed、0 failed、2 ignored**；日志 `/tmp/ash-workspaces-workspace-final.log`。首次全量含重编译超 300 秒未完成，期间旧 Edit 并发测试记录 FAILED、无完整失败正文；该测试立即单独重跑 1/1 通过，随后完整全量重跑全过。未删／ignore／削弱其断言，超时轮不计通过。
- 格式、`cargo clippy --workspace --all-targets --locked -- -D warnings`、diff whitespace 检查通过；保留原 ts-rs serde 属性提示和 nix future-compatibility 提示。Clippy 曾指出新增测试 MutexGuard 显式 drop 仍被视为跨 await，现以词法作用域释放，定向 10 项重验全过。日志 `/tmp/ash-workspaces-clippy.log`、`/tmp/ash-workspaces-public-final.log`。
- 所有 Cargo 使用本 worktree 的独立 target／4 build jobs，测试数据为临时目录；根目录 HEAD 仍为 web／`2b28ef5`，5179／8081 原进程未重启。收尾只读 status 发现根目录并行新增未跟踪 `docs/web-process-rendering.md`，未读取、修改或纳入本轮；不能再称根目录整体干净。本轮无 Web 源码／样式变更，未重跑浏览器或真实 Provider／消息平台，不声称旧浏览器失败已修复。

## 16. 独立 worktree：已有 Project 的刷新／恢复验收

2026-11-15 继续在 `.worktrees/harness-environment`／`feat/harness-environment`，保留前几轮未提交改动。本轮只新增／扩展公开测试及验收文档，不修改生产代码、schema 24／RPC v12 或默认刷新行为，不引入 Git 受管资源／Workflow。

- ENV-12 在已有 Project 范围完成验收；ENV-02／07／09／10 的受管资源、代际、仓库恢复和释放仍未实现，31 项 Workflow 待定不变。
- 新 `tests/workspace_refresh.rs` **2 项**：模型首请求进入门闩后只改一个资源目录的 AGENTS，确认该目录旧 write／bash 整批拒绝且无副作用，新决定可执行，另一目录正常执行旧批；owner／祖先规则不误继承。同名 Skill 则核对旧 loader 的旧内容、显式 reload 后下一正常边界的独立 catalog／新 loader，不把 Skills 刷新混同 AGENTS 的 before_tools 强校验。
- `tests/workspace_mcp.rs` 增 **1 项**，现 **3 项**：两个真实 stdio 目录、三个 Session，用启动／调用日志的 cwd、PID、配置 token 和模型 Environment 对照，证明同目录连接共享、新旧配置换代、另一目录隔离、另一个模型请求尚在途时持有的旧句柄仍可使用。门闩不是卡在远端 tools/call 执行中，不宣称已经开始执行的 MCP RPC 跨刷新不中断。
- `tests/workspaces.rs` 增 **3 项**，现 **11 项**：正常关闭后目录失效，重开／读取／drain 不启动 pending Inject，明确 Resume 后准备失败且零模型调用，修复目录后 Resume 不重放旧 claim、新输入可执行且历史完全不改；canonical 注册路径被 symlink 重定向到另一合法项目时明确拒绝且零模型调用，精确重试和元数据仍保留原引用；唯一 blocking worker 被占满时，子显式预检经过 Prepare 后 Stop，迟到解析不能提交，显式恢复后同 OperationId 才首次成功接纳。
- 复用既有双目录工具／规则／Skills、一致环境、Copy、Stop／删除隔离回归。独立只读 review 核对新的 gates／drain／调用计数／副作用断言，未发现阻塞验收的假阳性；明确正常关闭重开不等于本轮新增的 kill/crash 注入。

实际验证（全部使用本 worktree cwd、独立 `CARGO_TARGET_DIR=$PWD/target`、`CARGO_BUILD_JOBS=4`、临时数据）：

- `cargo test -p ash-app --test workspaces --test workspace_refresh --test workspace_mcp --locked -- --test-threads=4`：**16/16**，随后完整公开套件重复三次仍全部通过；无固定 sleep、未删／ignore 旧断言。日志 `/tmp/ash-env-refresh-public.log`、`/tmp/ash-env-refresh-repeat-{1,2,3}.log`。
- `cargo test --workspace --locked -- --test-threads=4`：**1,067 passed、0 failed、2 ignored**，本轮一次完整通过；日志 `/tmp/ash-env-refresh-workspace.log`。
- `cargo fmt --all -- --check`、`git diff --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 通过；保留既有 ts-rs serde 属性解析／nix future-compatibility 提示。日志 `/tmp/ash-env-refresh-workspace-clippy.log`。
- Python 迁移／repair 本轮未改、未重跑，上一轮 81／13 不冒称为本轮实测；浏览器／真实 Provider／真实消息平台未重跑，既有浏览器问题未宣称修复。
- 未提交／合并／推送、未迁移用户库、未启动或重启任何服务。根目录仍为 web／`2b28ef5`，5179／8081 原进程启动时间保持；只读 status 看见 `docs/web-process-rendering.md` 和 `docs/web-process-rendering-evaluation.md` 两个并行未跟踪文件，未读取、修改或纳入本轮，不能称根目录整体干净。

## 17. 独立 worktree：装配来源声明工具词汇

继续在 `.worktrees/harness-environment`／`feat/harness-environment`，保留前轮未提交内容，本次只闭合 ASM-06，不扩大 ASM-07／09 或未完成 ENV／Workflow。

- 中立 `ash-agent::Capabilities` 删除 `COLLABORATION_TOOLS` 和 `source_tools.contains_key("collaboration")` 特判。`ash-core::Extension` 新增有默认空实现的 `tool_names`，作为来源固定的合法本地词汇；App Collaboration 从本层 ToolKind.name 导出原七个名称，不维护另一份字面映射。
- 严格 Profile 名称检查要求来源已组装且已贡献工具快照，再读取声明。合法但角色不可用的名字可留在配置，但没有执行器、不进入模型 tools、强行调用返回 unknown。来源 ID 不赋予特权；首次 tools=None 没有声明豁免，Some(empty) 撤销实际执行器而不抹去固定词汇。未选工具、strict Skill 校验、排序、来源刷新和 legacy 选择路径不改。
- 固定词汇不序列化到 Context、AgentConfig 或历史，历史 ToolEffect 不激活能力。SDK 自定义来源可声明其它产品词汇而不修改核心，现有 Extension 因默认方法保持源码兼容；依赖旧 collaboration 名称特判的自定义宿主需改为显式声明。schema 24／RPC v12／持久 Profile 形状不变，App 默认角色／授权范围不变。
- 新泛化来源 unit 在旧能力实现先红（optional 名称被拒绝），替换后通过。原两个角色合法缺失 unit fixture 改为显式声明，保留原模型可用名单和错误断言，没有放宽测试期待。能力层共 **29/29**。
- 新公开 `ash-agent/tests/tool_declarations.rs` **6/6**：任意来源合法不可用名称、真实 read 往返与强行 optional 调用无执行器、collaboration ID 无声明不豁免、未观察来源／拼写错误零模型调用、Some(empty) 撤销后已确认 SkillLoaded＋catalog 不复活旧工具，以及 legacy strict=false 缺失错误保持。撤销由实际工具执行计数触发，不依赖 prepare 调用次数。
- 独立源码 review 未发现声明、执行选择或权限因果偏移，核对当前来源事实而非历史声明、不绕过 strict Skill、默认 App 角色保持；未借 review 声称覆盖所有自定义插件行为。完整契约见 [来源词汇](context-updates.md#来源词汇与角色可用性)，同步 DESIGN／Harness／MIGRATING 和唯一 TODO。

验证全部使用新 worktree 的独立 target、4 build jobs 和临时数据：

- `cargo test -p ash-app --all-targets --locked -- --test-threads=4`：**378 passed、2 ignored**；日志 `/tmp/ash-tool-declarations-app.log`。
- 最终 `cargo test --workspace --locked -- --test-threads=4`：**1,074 passed、0 failed、2 ignored**；日志 `/tmp/ash-tool-declarations-workspace-final.log`。首次含重编译全量超过工具 300 秒期限，未完成不计通过；完整重跑通过，未 ignore／删除慢测试或弱化断言。
- `cargo fmt --all -- --check`、`git diff --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 通过，保留既有 ts-rs／nix 提示。Clippy 日志 `/tmp/ash-tool-declarations-clippy.log`。
- 本轮未修改迁移／Web 源码，Python／浏览器／真实 Provider／消息平台未重跑；不冒称以前的结果为本轮实测。未提交、合并、推送、迁移用户库或重启服务；收尾只读 status 发现根目录已出现并行 Web／read_model／协议及测试的 tracked 改动，另有未跟踪文档／浏览器测试；根 HEAD 仍为 web／2b28ef5、原 5179／8081 启动时间不变。这些根目录内容未读取、修改、整合或覆盖，不能称根目录干净，也不把其行为变化归因于本 worktree。

## 18. 批量推进：引擎、输入、资源、协调与终端差异

用户要求连续推进，而非每完成一个小项停下。所有开发/依赖/构建/测试仍在独立
`.worktrees/harness-environment`／`feat/harness-environment`，保留此前未提交内容；不提交、合并、
推送、迁移用户库或切换用户服务。Workflow／Git／RESULT-03—05 31项继续待定。

- 引擎仅按真实需要小改：Yield借用工具结果，新增4个attempt边界回归，现有Runner、prepared
  请求、每批8项、MCP真实目标timeout/permit、压缩确认/收益/有限恢复复用，见[引擎验收](engine-verification.md)。
  模型许可等待可取消但无新独立墙钟期限/等待计量事件，RESULT-06不整项冒领。
- 工具截断删除truncated重复状态，保留limited_by/partial_line/UTF8及完整输出文件；Skill只find
  同名项一次，正文与typed effect共用借用。write原已移动拥有的String，无需重写。
  拥有的临时Input投影已move，借用ToolOutput的必要克隆不删除；DTO单项Content转换稳定抽取，
  混合图文输入回转与附件URL顺序新增回归。Runtime列表复用Session已读行，SQLtrace先红2次重读、
  修后0次；确认边界保留Runtime候选镜像+Store事务，不为去重创造确认后失败。
- 输入新4项公开winner回归以真实模型/Extension gates固定promote/withdraw/reserve/consume/Stop
  的顺序，精确重试与原提交模式保持。真实Store24份混合User/Agent图文消费一次批量查询，模型
  顺序、图片恰一次且不留队列；三协议五来源逐项验证user-role、闭合工具次序及live/history等价。
  迁移17另补2项多分支/空队列和中途回滚，未把最小SQLfixture冒称选中/暂停运行时覆盖。
- CHECK-06当前未发现生产缺陷，仅补2项fake-IDB和真实组件/隔离后端回归：A branch响应挂起时
  切B，A成功/明确失败只清自身；B pending对象/IDB/草稿/DOM及订阅保持。真实后端用相同branch
  成功和未知branch NotFound，不以mock的Conflict代替真实DB结果。见[输入验收](input-verification.md)。
- 进程内协调示例/3项公开回归完成拆解→并行乱序→已确认ToolOutput机器结果→复用子→汇总，
  任务/轮次/等待常量有界，部分工具失败不丢兄弟结果，Stop/interrupt/越权行为复用原宿主。
  首次示例发现汇总重复后只追加第二轮，未引入Artifact或第二调度器；不承诺持久Workflow/Git。
- BASE审计逐路径覆盖Bot110、终端38、Gemini17个旧差异；D01—11各自记录已选/待定/消费者
  边界，见[差异基线](remaining-baseline.md)。终端关键差异随后迁入：首resize→ready、64KiB
  ACK窗口/8KiB分块、输入/停滞超时、最多3次重连、隐藏detach不kill tmux。新增4个前端unit、
  后端流控unit及mock浏览器回归，并显式运行真实私有tmux socket用例1/1，>64KiB输出ACK、
  实际marker写入、同Shell变量/进程跨detach保留和stop均通过。不是用户默认socket；TERM增强、
  中文/TUI/双浏览器/真实触屏仍未实测，不因关键整合完成清理旧worktree。
- 来源新增拒绝空/重名id/重复Section key回归、末工具句柄关闭真实MCP duplex服务并保留另一
  连接可调用，结合现配置刷新/弱缓存/候选确认/历史不replay证据，闭合当前ASM与OPS12默认拓扑。

此阶段首次完整通过为Rust **1,095/0/2**，Web **424单测+51 Node**、类型/lint/格式/构建通过，
迁移 **83**、repair **13**；日志`/tmp/ash-batch-workspace-verified.log`、`/tmp/ash-batch-web-check.log`、
`/tmp/ash-batch-migrations.log`和`/tmp/ash-batch-repair.log`。前两次workspace超过工具300秒未完成，
不计通过，后续完整通过未删除/ignore慢断言。终端真实集成后来新增为默认ignore的显式用例，
所以之后总忽略数增加1，不是把失败测试改为ignore。后续Bot大批的当前完整结果见第19节。

## 19. 通用 Bot：schema25／RPC13、授权与离线转换

本轮实现是产品行为变化，不伪装成结构清理；仍只在独立worktree和临时数据执行。

### 实现和确认边界

- 新Bot无需业务Project，自有稳定`data/bots/<SessionId>/workspace`；复用Project目录真值与
  session_workspaces，新增bot_workspaces所有权标记、bot_allowed_projects额外授权。旧Bot
  位置不迁移或标为自有。内部owner不进入业务导航，独立Copy引用时可导航；删除释放SQL，
  目录/marker安全保留，不宣称自动GC/租约已实现。
- 配置只含name/model/skills/mcp_servers/allowed_projects/enabled，内部装配严格通用Profile；
  普通Profile系统不变。self始终可用、空额外列表不扩权。bot_reply仍验证原可信request_id，
  显式回复才产生原渠道投递，不靠最终自然语言猜路由。
- list_workspaces和query_workspace_agents给有限元数据；SQL LIMIT200且稳定排序，复用已读
  Session，controllable取消关系和can_start_work当前范围分开。普通模型根只当前位置，Bot根
  额外允许，子不继承全部grants/不spawn。普通可信根已有跨资源权保持；Bot树可信操作也检查
  当前范围。预检在Runtime外，最终接受重查。撤权不强杀活动执行，禁止新建/followup/排队
  启动，取消/Inject/终态报告和原路由仍可收尾。工作区不是文件系统沙箱。
- RPC13 Session增加workspace_id，公开Workspace元数据和产品Project身份分开；v12初始化
  拒绝。Bot REST Create{id,config}和View{session,configuration,workspace}移除旧profile/
  project_id与模板，旧payload明确拒绝。生成TS已从Rust重导出，版本fixture同步；不是仅改文档。
- 前端复用既有表单/Kobalte/模块样式，创建/编辑简化配置；保持草稿、焦点及配置revision与
  RPC展示事实分开。修复实际新导航缺口：hidden owner不在business registry时，当前导航代次
  做一次session/read+owner Bot元数据核对，view保留owner metadata供显示fallback，不新建另一
  registry，不把子workspace_id当产品owner。浏览器覆盖打开/刷新深链，不自动发送或恢复队列。

### 迁移及实际红绿修复

- 新离线`migrate-schema25.py`固定版本源表/legacy与generic Profile快照，先预览，存在Bot时
  apply必须显式`--accept-bot-policy-change`接受增加本地文件/Shell能力。自定义Profile、非严格
  语义、不可表达的system_prompt明确拒绝，确认开关不绕过约束；原配置与creation_spec分别
  检查，原model覆盖/启停/创建身份保持，不把当前编辑覆盖原请求。历史、图片、routes、queues、
  baseline、目录引用不重写，不创建/清理用户文件；锁/0600备份/回滚/幂等沿用共同框架。
- 独立review抓到fixture字段不是实际AgentConfig序列化：instructions应为system_prompt。
  已改真实字段，标准冻结BASE或None允许且保留，自定义明确拒绝；Rust测试核对冻结Profile/
  BASE与当前canonical定义相等，防脚本与运行时双权威漂移。旧22/23脚本同时补关闭其临时
  只读in-memory验证连接，不改输出版本/schema转换。
- 真实App旧历史迁移新增红例：旧协调Profile已执行并保存baseline→迁25→新显式输入，原实现
  在模型前Failed(fixed session prompt cannot change)。修复只允许新执行Start确认新baseline
  开窗口，沿reset_baseline既有规则清opaque续接/校准；中轮仍拒core/profile变化，旧Parts/
  frozen正文不改。迁移两项实际App测试2/2，engine definition四项4/4、引擎69/69；拒绝确认
  状态/游标不变且零模型调用，不增加SQL历史改写或新的Part形状。
- App新Bot公开7项通过：无项目真实文件操作、自有隐藏位置、继承/显式允许拒绝/原request路由、
  在途撤权与queued不启动、missing位置精确创建重试不重建、不启用、Copy/reopen/delete保留
  用户资源、模型元数据可见不等于可控、preflight等待时撤权最终拒绝且原操作可首次再接受。
- Web新增REST旧字段拒绝/no-project资源/原创建重放与协议12拒绝13接受回归；现QQ/微信/
  飞书outbox fixture继续通过。旧generic能力期待有意更新为逐项包含，原Skills/MCP选择和
  全局不修改断言保留，不以去掉断言解决模型panic。

### 已完成的完整验证与范围

- 后台600秒上限的完整workspace实际退出0，**1,111 passed、0 failed、3 ignored**，29个
  target；日志`/tmp/ash-bot-workspace-background.log`和`.exit`。此前工具300秒超时与旧期待
  不计通过：App child工具原6现在8/子原3现在5须加只读工作区查询；旧extension fixture的
  generic本地工具期待修正，之后全量通过。未弱化角色禁止/资源范围/原子确认断言。
- `cargo clippy --workspace --all-targets --locked -- -D warnings`通过，日志
  `/tmp/ash-bot-clippy.log`；保留既有ts-rs属性解析和nix futurecompatibility提示。
- Web完整check通过：**421单测+51 Node测试**，格式/代码lint/类型/stylelint/构建通过；日志
  `/tmp/ash-bot-web-complete.log`。较前阶段少3个是移除完整Profile产品接口后改写相应测试，
  不是丢弃一个已确认失败：null模型/原revision/配置不受RPC展示覆盖继续逐项验证。
- 迁移Python **90**通过（含新增schema25七项），repair前阶段本轮**13**通过；日志
  `/tmp/ash-bot-all-migrations.log`、`/tmp/ash-batch-repair.log`。
- 真实tmux新协议另显式1/1通过，日志`/tmp/ash-bot-terminal-real.log`；默认ignore表明外部
  依赖，不称全平台支持。真实浏览器Bot创建/编辑/额外项目/资源/打开/刷新/渠道、无业务导航
  混入/草稿保留通过；mock生命周期+跨workspace子metadata深链通过。form反馈四布局×两主题、
  样式隔离1440/375/320/812×两主题通过。812上下文菜单pointer detach旧问题未修，样式场景
  用既有Enter激活路径；此限制与通过范围分别记录，不宣称pointer缺陷已解决。
- branch ownership的mock/真实success/failure复跑通过。真实跨工作区子模型spawn后再打开
  浏览器因fixture模型不委派，只有Rust真实工具和浏览器mock metadata两端证据，不冒称完整
  同一浏览器链已测。未实测真实触屏/其它浏览器/真实Provider或平台账号；历史全量浏览器问题
  不因这些定向通过消失。

根目录后来出现并行tracked AGENTS／read_model／observation／Web／协议改动，仍只读status，
没有吸收、覆盖或提交它们；根HEAD仍为web/2b28ef5。用户5179／8081原进程启动时间保持。
本线程只启动独立fixture8093与Vite5299（5199已有未知服务，未使用或终止）；fixture升级时
只重建自身临时数据，未对真实库apply。收尾需清理本线程自己的进程，不能kill用户服务或默认tmux。

后续输入历史完整链用例若新增，需另行记录其最终运行结果/计数，不倒写为以上1111已含它。

## 20. 最后整合补验与隔离收尾

- CHECK-05补齐公开版本链：`tests/input_migration.rs` include冻结schema16消息表及16→18
  未变化App表，真实逐级执行17—25脚本，每步version/FK/integrity检查，再当前App打开。
  覆盖queued active/passive→Steer/Inject、consumed执行/Part、非选中分支debug读取不混history、
  running恢复Interrupted但队列不自启、Frozen兼容正文、原提交模式重试、提升幂等与原Followup
  身份保持。Bots为空不绕过策略确认；本线程单独运行**1/1通过**，详见[输入迁移](input-migration.md)。
- 最终并发复跑确实出现一次既有`interrupting_a_child_preserves_its_session_and_history`失败：
  5秒drain超时，App阶段350通过/1失败/2忽略、93.52秒，不是历史/权限断言失败。
  `/tmp/ash-complete-workspace-final.log`和`.exit`保留exit101，未将失败忽略/删除/放宽。
  精确运行+20次重复共21/21通过（0.12—0.26秒），只读诊断见
  `/tmp/ash-interrupt-focused.log`、`/tmp/ash-interrupt-repeat.log`。原fixture子立即完成、无active
  gate，故通过本身不证明固定active-interrupt清理时序；当前证据不足断言生产竞态不存在。
  另有完整串行验证隔离并发测试负载，最终结果单独记录，不能抹去这次波动。
- fixed definition修复经独立只读review，未发现确认/权限/回放问题；manual compact忽略
  preparation(Start)观察updates且走原compact_state确认，不会借Start中途安装新core/profile；
  自动compact不重新观察固定来源。第三方同id仍拒，内置AgentConfig单次运行按值固定。
- 最后全目标Clippy通过，包含新input_migration；cargo fmt --all -- --check及git diff --check
  通过，领域/入口文档本地链接无缺失；RPC13新增明确拒绝12的客户端unit7/7再过。
  repair重跑13/13。新版read_profile示例初始化同步13，不留会真实失败的12示例。
- Web最终完整check复跑**421单测+51 Node**，类型/lint/stylelint/格式/构建通过，日志
  `/tmp/ash-final-web-check.log`；较大构建chunk提示仍在，不冒称无所有工具警告。
- 本线程fixture PID2639219经INT正常关闭且临时目录自行清理，5299的npm/vp/Vite后代在核对
  /proc cwd和命令后关闭；8093/5299已不监听。用户5179／8081原PID和启动时间保持，根web
  HEAD仍2b28ef5，根并行改动未碰；无commit/merge/push或用户库迁移。

TODO仍唯一清单；当前逐项统计213唯一任务，历史映射542行。勾选数量在最终证据审计后记录，
Workflow31项不变，不把暂缓项或真实平台边界虚假清空。

### 最终结果与清单审计

完整串行workspace实际退出0：**1,112通过、0失败、3忽略，30个target**，包含新input_migration；
日志`/tmp/ash-final-workspace-serial.log`、`.exit`。这是隔离并发测试负载的最终运行，不抹去前述
testthreads4那次5秒超时；原测试fixture未来仍可用active gate增强确定性，未篡改超时时间或断言。
最终全目标Clippy、格式/diff检查、Web421+51、迁移90与repair13通过；外部tmux另显式1/1。

独立只读清单审计后，COMPAT-04／05因原文包含尚未实现Goal／Workflow的复制/删除契约恢复未勾选；
现有Session/Bot证据不能替代整项未来契约。BOT-01的稳定位置和创建已实现，但当前只释放SQL关系、
保留目录和所有权标记，实际GC未做，亦保守恢复未勾选，不改原验收要求。BOT-11防误删仍已验证。
CLEAN-03原要求是重审稳定重复而不是强制改返回形状，保留必要双重确认状态符合要求。

最终`todo.md` **213唯一任务／143完成／70未完成**；70项含Workflow31项暂缓，其余39项为真实
未实现、消费者待确认或外部验收边界。历史映射542行、无重复任务ID，本批相对原93项新增关闭50项。
剩余中明确包括Bot目录GC、Git受管资源/租约、Goal/累计预算、真实Provider质量、触屏和完整多客户端
重连/生命周期，以及按需终端/策略增强；不以用户希望连续执行为由虚假清空或擅自启动Workflow。

## 21. 继续推进：模型发现强类型与确定性 active-interrupt 回归

本批只在独立`harness-environment` worktree继续，未修改前端、用户数据或原5179／8081服务，
未提交／合并／推送，Workflow31项仍暂缓。

- CLEAN-13：DiscoverRequest.protocol直接使用既有`ash_protocol::Protocol`，删除String的二次
  from_str及anthropic布尔影子；认证继续经Protocol::apply_auth，分页按真实协议分支。端点、
  base路径、显式／保存凭据、排序去重、20页和20秒单次／30秒整体限制保持，不增新协议枚举。
- 新增`ash-web/src/tests/model_discovery.rs`4项本地loopback回归，连原saved-key用例5/5通过：
  三协议显式密钥与认证头隔离、带路径/尾斜线端点、OpenAI不跟随Anthropic has_more字段、
  Anthropic limit/after_id精确查询及跨页去重、缺失/重复/20页上限、无效地址拒绝和远端错误正文
  不泄露fixture key；不向真实供应商请求。已有协议默认host测试继续由ash-protocol覆盖。
- 明确HTTP兼容变化而非假装无行为变更：未知协议字符串原手动返回400/固定中文JSON，现由
  enum JSON校验返回422/Axum解码提示；null/数字为400，缺失/未知字段为422，均早于凭据查找。
  定向测试初次误判非字符串为422实际失败，按枚举解码器真实400分类修正并固化断言；不是生产
  请求已成功却忽略异常。有效协议的地址/认证/远端/分页错误仍400。详见PROTOCOL模型发现资源。
  SQLite版本25、RPC13和生成DTO不变，不为HTTP字段校验再扩RPC。
- 上一轮interrupt测试的时序缺口已补：仅该case内用专用模型，两个child模型流真实poll、持
  DropGuard并注册finish waiter后才释放started Semaphore；parent等两个启动信号后发interrupt，
  工具结果确认后的下一模型请求断言只有target流已Drop，另一流仍在，再允许兄弟结束。
  原snapshot三会话/child interrupted历史断言保持，新增Cancelled终态、父子关系、两条子
  历史原输入保留与两个流资源最终释放。未改共用Collaborative或生产取消路径，无sleep，
  原5秒超时不延长。focused通过后额外连续20次通过，单次约0.12—0.13秒。这增加对真实active
  清理边界的证明，不声称上轮负载超时必然为生产缺陷或已证明所有负载绝不超时。
- 全目标Clippy、cargo fmt和git diff --check通过（日志`/tmp/ash-next-clippy.log`），保留原ts-rs
  属性解析/nix未来兼容提示；模型发现focused日志`/tmp/ash-discovery-typed-tests.log`。
  本次不涉及Web组件或样式，不重复把前批Web/平台测试算作本批新运行。

唯一TODO清单由143→144完成；213任务、69未完成（Workflow31暂缓，其余38），历史542行保持。
完整workspace本批运行结果在结束后单独补记，不提前声明通过。

本批完整`cargo test --workspace --locked -- --test-threads=4`实际退出0：**1,116通过、0失败、
3忽略，30个target**，含新四项发现回归和确定性中断用例；日志`/tmp/ash-next-workspace.log`及
`.exit`。没有改串行参数掩盖本次并发结果，亦不抹去第20节历史失败事实。根用户服务PID/启动时间
只读核对未变，本轮未启动临时服务。无新增清理用户目录、提交或上线操作。

## 22. Bot 自有空工作区的显式离线回收

本轮补齐 BOT-01 的实际清理入口，不启动 Workflow／Git，不把未实现的通用资源回收一起勾选。
删除 Bot、正常启动、读取和页面关闭仍不触发 filesystem GC；没有新增 RPC／HTTP／模型工具。

### 交付与安全边界

- 新 `scripts/cleanup-bot-workspace.py --data-dir <dir> --project-id <UUID>` 先只读预览，显式
  `--apply` 才处理一个指定身份。只接受 schema25、真实bot_workspaces标记且owner为空的退役
  Project；路径精确匹配 canonical data/bots/<ProjectUUID>/workspace，旧 Bot／业务目录和
  无标记的失败创建遗留不接管。CLI默认不会使用路径推测所有权，不删除父UUID目录或任何文件。
- 对 sessions.project_id、session_workspaces.project_id、bot_allowed_projects.project_id
  做完整SQL EXISTS检查，不用展示LIMIT200。活动／归档／Copy／其他树引用均保留；存活私有
  tmux终端另作检查，不以Runtime无active冒充没有终端，不连接/终止默认tmux。
- 选择离线边界而非扩散Runtime回收状态：apply复用ash.lock排除正常App准入，SQLite写事务
  排除并发SQL写入并重查引用；无需给每个create/copy/register入口新增fence。预览仅快照，
  不授予回收许可。tmux缺失、超时或未知错误失败关闭；命令需要tmux，但默认测试不依赖它。
- 每层使用O_NOFOLLOW目录FD，空检查后只rmdir workspace。nonempty明确拒绝，模型产物由
  用户决定归档/移动，不递归删除。实际目录成功移除后才删除marker/Project并做FK/integrity
  检查；成功前有0600数据库备份。SQL失败保留标记，可接受missing目录重试，精确完成重复不
  增备份。文件系统不随SQLite回滚，也不声称备份能恢复目录权限属性。
- 独立review发现一个真实一致性窗口：备份期间父路径替换/缺失后重建时，旧FD的安全删除
  不一定对应当前路径，可能丢新目录marker。已补事务内重新NOFOLLOW打开/检空，并比较data、
  bots、UUID、workspace每层dev/ino；部分missing也保留祖先身份。替换、新文件、missing后
  出现均失败保留元数据。review复核通过，不宣称能与任意外部文件系统篡改完全原子。

### 实际验证

- 新 `scripts/test_cleanup_bot_workspace.py` **13/13**：退役/引用/无标记/非法ID、业务和非空
  文件保持、symlink各层、初检missing、锁/schema/终端失败、0600备份/重复、SQL故障后missing
  重试，backup hook四种替换/晚到文件和新增SQL引用。源schema复用冻结迁移fixture，未内嵌
  第二份当前schema。大小写非法ID采用固定含字母UUID，避免随机UUID全数字令测试条件漂移。
- 新公开 `ash-app/tests/bot_workspace_cleanup.rs` 默认生命周期 **1/1**：真实App创建Bot/
  Copy/删除后引用阻止、再次打开/删除Copy、只读预览/应用/重试/重开，确认workspace和Project
  已回收，业务history/Session元数据/文件不变、总模型调用仍1。仅子进程PATH的tmux stub精确
  校验私有socket和完整查询参数；不改全局PATH/HOME，不要求默认测试安装tmux。
- 真实外部依赖case标记ignore并显式运行 **1/1**：私有socket直接exec /bin/sleep 60，不用
  宿主交互shell/rc。Bot/Copy都删后，live终端仍阻止清理且原panePID/@cleanup_evidence/
  目录/marker保持；测试显式只停本私有UUIDsession后回收成功，重新App打开NotFound、零模型
  调用。初轮set-option使用=target导致测试选择错误，改私有socket中完整UUID名字后通过；
  失败记录保留，不误称生产GC修复。已知失败/最终私有测试进程均清理，不影响用户server。
- 完整workspace四线程实际退出0：**1,117通过、0失败、4忽略，31个target**；较上轮多1个
  默认公开测试和1个需要tmux的显式ignore，不是把失败改ignore。日志
  `/tmp/ash-bot-empty-cleanup-workspace.log`与`.exit`；真实case本线程显式复跑日志
  `/tmp/ash-bot-empty-cleanup-real-terminal.log`。
- 全部Python `test_*.py` **121/121**（迁移90、repair13、构建脚本5、cleanup13），日志
  `/tmp/ash-bot-empty-cleanup-all-python-final.log`；全目标Clippy通过
  `/tmp/ash-bot-empty-cleanup-clippy.log`。cargo fmt、diff检查及新增领域文档本地链接检查通过。
  既有ts-rs/nix提示仍保留。本轮没有Web组件/样式变更，未冒领前批浏览器结果为新运行。

[清理说明](bot-workspace-cleanup.md)、Bots／工作区／DESIGN／MIGRATING／PROTOCOL／README及
目标D03已同步，schema25／RPC13及生成DTO不变。BOT-01按稳定位置、创建与**显式空目录清理**
闭合，非空目录安全保留是明确策略，不是静默成功；ENV-10的通用租约、失败创建资源与Git回收
仍未交付，Workflow31项继续暂缓。

唯一TODO现 **213任务／145完成／68未完成**，其中31项暂缓、其余37项依赖/平台/消费者边界；
历史映射542行、编号唯一。本轮所有apply都针对临时fixture；未清理用户目录、未迁移用户库、
未触碰根并行改动或5179／8081服务，没有commit／merge／push。

## 23. Goal 状态服务首版：schema26、共享CAS与明确的非自动边界

本轮不再只做局部清理，按D08实现可独立使用的根目标状态。只在独立worktree构建/临时数据
验证，未开始Workflow/Git；自动驱动、armed和共享限额没有因Active字段而偷偷上线。

### 交付与范围

- `goals.rs`／`storage/goals.rs`：每根Session一个可选Goal，内容/进度与Paused/Active/Blocked/
  Completed主张组成状态，独立revision。Create默认暂停、Edit内容改变清派生状态，同内容Edit
  保留状态但仍增修订，Clear留tombstone防ABA；没有完整Goal事件日志或第二状态缓存/调度器。
- App::goal/update_goal、根read_goal/update_goal及RPC13新增goal/read/goal/update共用最终Store
  CAS。根/子权限、currentToolContext来源、取消/Stop和已确认Evidence检查不从模型文本推导。
  RPC修订用十进制字符串，普通程序/工具JSON用u64；未修改旧Session/Message/Snapshot形状。
- Completed仅有来源可追溯的claim，不带verified；证据提交时只接受Store已确认的自身/直属子
  Message/Part，拒queued/withdrawn、跨根、伪造session归属和不存在/未确认Part。运行中已确认
  Parts可引用，不强等整个执行终态。证据引用不保证跨会话永久删除仍可读，不当Artifact租约。
- `updated_by`必须分清：工具ToolContext可信派生的是业务操作来源，当前Running Part可能仍
  是temporary，Goal事务可早于工具结果确认；不要求/伪造其已Storeconfirmed，也不把它当验收
  证据。人/程序控制面为None。独立review前后两次均核对该边界，未发现最终authority/CAS问题。
- 默认内置Harness的goal/current来源观察当前结构化状态，Start/ModelRequest/before_tools下
  更新/撤销沿原候选确认链；clear、Copy无Goal时textNone撤销旧投影，旧baseline/Parts不改。
  Custom Harness不强构造。严格Bot/explore/review工具名单不扩，默认通用根可选用新工具；
  goal来源和工具同名注入仍按唯一性拒绝，兼容说明没有宣称无默认能力变化。
- Goal本身所有读写均不enqueue、Resume、授予Scheduler或取消执行。批前观察已变可阻尚未
  开始的旧批，**同批update_goal与write/bash仍并发**，Pause/Block/Clear不撤销已开始效果；
  最终Goal变更靠CAS，下一正常边界投影，不改引擎。Fork等同Session操作保留当前Goal，Copy
  不复制Goal/tombstone，重开只加载事实，无续跑资格。当前无Goal推送/编辑UI。

### 真实问题与最小修复

- 新回归发现Serde内部tag的unit变体即使deny_unknown_fields仍接受额外verified字段。新未发布
  GoalAction的Pause/Activate/Clear改为empty struct变体，JSON不变、Rust调用用`{}`，非法字段
  真正拒绝；没有引入重复Wire枚举/自定义parser。GoalState读侧unit不作为mutation入口。
- MessageRef原已拥有typed UUID，core已依赖schemars；仅加JsonSchema派生供真实Goal工具消费，
  不改既有序列化/反序列化或为新功能全局加deny_unknown_fields。GoalArgs/Action schema由相同
  类型内联生成，未保留手抄字段或surrogate层。
- 原始文本各16/4KiB有界不等于JSON编码必小：control字符转义可能让read_goal机器JSON被通用
  工具64KiB预算截断。新增完整GoalRecord JSON **64KiB**上限，在任何SQL写前ByteCount计长，
  超限PayloadTooLarge且状态/修订不变，不改原始文本上限、不静默截断、不改engine。
  两项Store回归检查control膨胀/组合字段、恰好65536字节、source/evidence和revision位数增长。
- 首次全workspace只因三处旧拒旧测试仍断言expected25失败，App阶段355通过/3失败/2忽略；
  改断言为26，仍核查原版本/历史未写及升级链。不是删测试/ignore/放宽历史断言。
  新迁移Python首次还发现“合法新表/索引应列为增量”的测试期待错误；约束测试改UPDATE以
  排除重复PK掩盖JSON/revision约束的假阳性。各问题明确区分测试fixture与生产边界。

### 迁移、示例与验证

- 新schema26仅增加goals FK表；新库直接26，schema25启动在recover前明确拒绝，离线脚本26
  先预览、ash.lock/0600备份/事务+FK/integrity、失败回滚和完成幂等；旧25脚本固定不重写。
  原Bot根/子目录、原配置策略/收据/渠道/历史不动。Bot清理工具明确支持25/26，Goal没有额外
  Project字段，现有Session引用和FK级联仍保护资源。不修改旧Bot generic冻结Profile。
- 旧Bot两项真实迁移继续24→25→26再App打开，已执行旧baseline的新输入仍通过；程序协作
  22→23→24→25→26逐级校验/拒未升级，输入冻结fixture16→26每步校验后当前App消费/提升。
- `tests/goals.rs`公开7项初轮及额外三轮通过：CAS/ABA/normalize/同Edit；先queued再Stop后
  Goal状态/查询/重开不grant（只显式Resume启动）；真实publiccollab子证据/rootonly/跨根拒；
  真实read/update工具来源/正常投影/Clear撤销/旧history不变；Copy/Fork；同batch旧CAS一胜及
  伪target拒；真实25→26后GoalCRUD及原history/Session不改/不自动调用模型。
- Goal单元**8/8**、schema组**8/8**、WebRPC+DTO新增**2/2**。后者含真实WS状态操作/数值
  revision与伪身份字段拒绝、完成证据回传、Clear不删历史/0隐式执行，以及大于JS安全整数的
  inline序列化快照。RPC控制面保持既有本地信任边界，不新增多用户身份认证。
- `cargo run -p ash-app --example goals --locked`真实公开临时示例通过：Activate后零调用，
  显式输入一次、已确认文本引用提出claim、Clear历史仍完整，日志`/tmp/ash-goal-example.log`。
- 最终完整四线程workspace实际退出0：**1,135通过、0失败、4忽略，32个target**，日志
  `/tmp/ash-goal-workspace-verified.log`及`.exit`。中间另一次启动命令前台Python超过工具120秒，
  Rust完成日志虽已1135/0/4但退出收据未写，不用它冒充退出证明；独立重跑取得明确exit0。
- 全Python `test_*.py` **125/125**（新26迁移4项），日志`/tmp/ash-goal-all-python-final.log`
  和`.exit`；先前前台超时那次只跑部分，不计通过。全目标Clippy通过
  `/tmp/ash-goal-clippy-final.log`，保留既有ts-rs属性/nix未来兼容提示。
- Rust重导出TS已实际执行，Web完整check **421单测+51 Node**及类型/格式/lint/stylelint/构建
  通过，日志`/tmp/ash-goal-web-check.log`；构建chunk/耗时提示仍在。没有组件/样式/DOM生命周期
  修改，不把这些检查说成新增Goal UI或真实触屏验收。既有浏览器未闭合边界仍保留。

Goal领域说明、README、DESIGN、PROTOCOL、COLLABORATION、MIGRATING与D08同步。
唯一TODO **213任务／149完成／64未完成**；GOAL-01/02/04/09按普通状态与轻量主张范围闭合，
GOAL-03/05—08/10及BUDGET完整驱动矩阵仍未完成，COMPAT-04/05仍含未来契约保持未勾选；
Workflow31项暂缓不变，其余33项继续依真实消费者/平台/依赖评估，历史映射542行保留。
本轮没有对用户库迁移、没有启动/重启用户服务、没有提交/合并/推送，根并行改动不触碰。

## 24. RESULT-06：模型容量等待有界，准备／准入与实际调用分账

用户继续推进。核对Goal自动驱动依赖后，先补已有明确缺口：模型许可等待此前只可取消、无
独立期限/计量。本轮不借“Active”隐式开启续跑，不提前关闭Goal/BUDGET/Workflow契约。

### 实现与兼容

- 共享engine每次获取模型许可有固定 `MODEL_CAPACITY_TIMEOUT=120s`。只含capacity acquisition，
  不含同步prepare、模型流、退避或整个执行；正常调用和摘要都走同一call_limited。无新增
  Limits必填字段/全局配置。过期/取消不扣attempt，不自动重试准入，也不推定Provider用量。
- payload检查提前到许可等待前，零attempt额度明确以typed ModelAttemptsExhausted拒绝。
  biased取消优先于同刻可用许可/到期，取得permit后、invoke前再检查取消；等待所有出口统一
  用Tokio Instant计时，capacity_wait_ms按每次截去亚毫秒后饱和累加；closed pool仍返回
  StorageUnavailable，不误记timeout。attempt只在prepared.stream之前扣减/统计，立即错误也算。
  modelpermit在response结束后、retrybackoff前释放，既有累计Usage/确认边界不改变。
- `ModelCallStats`由Runner单独拥有：preparations、preparation_failures、request_rejections、
  capacity_requests、capacity_wait_ms、capacity_timeouts、attempts。production prepare路径
  共用薄包装，候选/summary准入检查失败另记；不是另一套预算公式。capacity_requests包括
  立即成功，request_rejections是检查失败而非去重用户任务，计数不推定网络发送/Provider接收/
  费用，不把缺失统计当已报告0。准备错误直接结束，预算恢复沿原有限策略；没有为同步prepare
  引入未经验证的异步/网络deadline承诺。
- ExecutionReport及memory::RunResult新增最终stats，超时保留AshError::Config中可downcast的
  ModelCapacityTimeout。Observer不新增实时计量/事件，App仍只消费原Outcome，数据不进Usage、
  BudgetCheckpoint、Message/Part、SQLite或RPC。新struct字段影响穷尽解构/手工构造SDK报告，
  MIGRATING明确记源码变化与120秒新失败边界；schema26/RPC13不变、不迁库/重导出DTO。
- 独立只读设计/最终review均核对全部等待出口计量、取消/permit生命周期、唯一stream计数点
  和失败报告出口，未发现最终具体问题。没有为指标增加新EngineEvent、原子计数器或影子存储。

### 实际验证

- 引擎attempts **10/10**：原4项补统计断言、6项确定性边界，覆盖120000ms typedtimeout/
  attemptbudget和Usage保持、取消等待2000ms、取消与readypermit/deadline同刻优先、closedpool、
  临界前119999ms放行/释放、invalidpayload/零额度在容量满时仍前置拒绝。
- 其中retrycase证明两次**各119999ms**都可成功，累计capacity_wait=239998ms，独立120s期限
  不误变成整个run期限，中间backoff不计等待；两次attempt/两次capacityrequest且无timeout。
  使用Tokio暂停时间/poll/advance，不真实sleep120秒；test-util仅ash-agent devdependency。
- 新公开 `tests/model_capacity.rs` **2/2**：真实SDK超时最终error/stats可读，慢Observer不阻塞，
  waiter取消后同Semaphore下一run成功无偷取/泄漏；取消最终2000ms、0adapter/0推定Usage。
  日志 `/tmp/ash-capacity-attempts-focused.log`、`/tmp/ash-capacity-sdk-final.log`。
- 原summary transport重试/缩小输入共享3attempt用例另加stats：3prepare、3capacity请求、
  3adapter尝试、0准备失败/0本地reject/0capacitytimeout，保留原失败Summary确认/原context/
  真实输入缩小断言。实际单独通过 `/tmp/ash-capacity-summary-stats.log`。
- 公开memory示例增加2prepare/2adapter/2capacity、零失败/超时的断言，实际运行通过
  `/tmp/ash-capacity-memory-example.log`，typed认证失败和取消仍保留。
- 完整workspace四线程退出0：**1,143通过、0失败、4忽略，33个target**，日志
  `/tmp/ash-capacity-workspace.log`及`.exit`。新增6个unit+2个SDK，与上轮1135→1143一致。
  全目标Clippy通过 `/tmp/ash-capacity-clippy-workspace.log`；fmt、diff及改动文档本地链接检查
  通过，既有ts-rs属性/nixfuturecompat提示未冒称清零。全量期间未出现新测试失败。
- 本轮没有前端、协议或Python脚本变化，未重跑前批Web421+51或Python125，不把旧结果算本轮。
  DESIGN、MIGRATING、SDK、engine-verification与目标规范N14同步准确边界。

唯一TODO现 **213任务／150完成／63未完成**，RESULT-06关闭；Workflow31项仍暂缓，其他32项
按实际依赖/消费者/平台评估。Goal自动驱动/armed/共享限额仍未交付，不据本地统计提前勾选
BUDGET或GOAL-03/05—08/10。历史映射542行/编号唯一。全部改动仍未提交，不操作用户数据库/
配置，不合并/推送，不触碰根并行改动或重启5179/8081服务。

## 25. Goal 显式有限续跑：schema27／RPC14 与原子自动输入

本轮交付可用行为而非仅计数：普通非Bot根可由可信App/RPC显式arm有限grant，Runtime唯一
准入，持久Active本身仍不授权。Workflow/Git31项继续暂缓，没有新增流程引擎、费用账本或UI。

### 实现与决定

- `goal_driver.rs`保存进程内grant：当前Goal修订/原Branch、精确in_flight MessageId、已准入
  轮数/连续无进展数和单调deadline。GoalPolicy显式要求1—16轮、1—max_rounds无进展、1—3600
  秒。arm/disarm/continuation是可信App/RPC，不给模型arm工具，不与Bot既有调度叠加。
- 模型仅当前精确自动执行的Progress可前移grant修订；其他状态操作/外部Progress/编辑撤权。
  新鲜人工输入作用于根/子都按root撤权，冲突/精确重放不误撤新授权；撤回不恢复资格。
  Stop、活动取消、实际分支操作、归档（含产品/执行资源）、删除和关闭撤未来；no-op/幂等
  分支重放不造效果，Copy不复制Goal/grant，重启无grant。旧轮仍在途拒覆盖，防迟到回调污染。
- Runtime先普通dispatch，每根及最终claim前让行缓冲commands/controls。全树active或后代排队
  输入先行；Store对全部分支做SQL检查不依赖展示LIMIT。根人工/普通startable/非选中输入阻
  自动准入，当前分支Inject Agent/AgentFinished/RequestCancelled报告可留给自动轮消费。
  原人工Inject仍要原显式Resume/Followup等，不为Goal悄悄跳过或清空队列。
- Store::claim_goal最终同事务重验GoalActive/修订/Branch/角色/两种Project归档/树idle/队列/
  deadline，插入typed `InputOrigin::Goal {revision}`并认领runningassistant。抽原claim_in只
  共享稳定队列认领部分，不重做普通输入策略。失败/过期全回滚，未claim不扣轮数；崩溃原
  Running恢复Interrupted，输入已认领，不残留queued“继续”供重启/Resume误启。
- 轮数是根自动执行准入数，不是适配器attempt/子任务数/Token/费用。一轮可有多个工具/模型
  重试/摘要或子调用。总轮数/无进展/时长到限时processDisarmed(reason)等待人工，**不自动
  改Goal为Blocked/Completed或取消在途效果**，也不silent fallback覆盖接近64KiB的Goal事实。
  deadline只约束新准入，ModelCapacity120秒又是另一个边界。没有跨层硬成本预算或验证器。
- arm回复未知不能盲重试：没有新OperationId收据，已结束后再arm是新授权；先读status/历史
  核对。重启None只证明现在未授权，不能推定旧执行没有发生。当前无grant专用推送/Goal面板。

### 审查发现及真实修复

- 独立设计review先要求精确inflight、防根/子人工介入漏撤，以及到期不能被繁忙只读通道阻塞；
  代码按此落地，Store worker进入调用方Tokio Handle使最终deadline与Runtime同钟，含pausedtime。
- 最终实码review发现两个真实调度问题：驱动内过期后deadline从timer移除，旧drain可能无
  进一步settle而永挂；多根batch沿用入口空通道检查，首根Storeawait期间的第二根Stop可能
  被越过。已改为驱动返回后立即settle；每根开始和最终claim前重查缓冲命令，保留pending让出。
  wake仅存在Armed时置pending，避免无Goal的普通请求额外驱动。review复核两fix无新授权问题。
- 新 `runtime_goal_tests.rs` 两项定向真实Runtime回归：Store阻塞跨deadline后无额外命令也能
  drain收尾/0自动输入；首Storeawait期间真实缓冲第二根Stop，驱动不认领任何根，命令仍交主
  循环处理。firstgreen及额外三轮通过。没有擅自revert生产做红测，不伪称有红日志。

### 测试/迁移/兼容

- 公开 `tests/goal_continuation.rs` **9/9**及额外三轮：进度2轮到限、无进展、完成不被限额
  覆盖、人工优先、Stop、真实childactive/queued先行、编辑/实际Fork/Copy/重启、期限只撤未来/
  不杀在途、无效policy/子/Bot权限/外部Progress。子人工Inject撤根、withdraw不复活、精确
  同ID重放不撤新grant/不复活撤回输入也实际覆盖，真实模型序列有精确断言。
- 首批新测试的5红来自fixture：stall>round非法、Stop已等待收尾却断言inflight、选择相同
  分支no-op、duplicatearm可能已有inflight应Busy，以及人为Inject/子报告未消费确实应阻止
  Goal。按实际契约修fixture，不删队列、不放宽超时或改生产迎合；删keep_awake忙循环，
  deadline只在explicit advance窗口pause，真实SQLiteIO时resume。初红/诊断与最终日志分别为
  `/tmp/ash-goal-continuation-focused.log`、`...-queue-diagnostic.log`、`...-final.log`。
- Store两项回归：staleGoal/Branch、humanInject和注入assistantinsert故障均不留自动输入，
  原Session修订/队列保持；成功typedGoal输入与assistant同认领，重开Interrupted且0queued；
  Store队列里跨期限用同Tokio时钟拒绝，不扣任何自动轮。日志
  `/tmp/ash-goal-driver-store-claim.log`、`/tmp/ash-goal-driver-store-deadline.log`。
- core新来源不假装新User/Agent，source()None，文本/图片顺序不变。扩原协议矩阵为**六**来源，
  三adapter继续user-role与live/history等价；Core来源1项及RPC新增3项（当前GoalRPC共5项）验证
  最大u64字符串/权限/非法policy/伪origin拒绝/真实heldmodel disarm。前端只映射“Goal续跑”，
  无CSS/组件重建/新控制按钮。旧13拒绝，客户端和fixtures/正式生成TS同步14。
- schema27不是新关系表：新来源payload旧reader不能理解，所以有显式版本门槛。迁移27只
  核原26形状并升user_version，旧所有行/对象/文件不改；preview、0600备份、锁、事务/FK/
  integrity、失败回滚、幂等3项Python回归通过。当前26正常启动在recover前拒绝；旧25/26
  拒绝测试都核DDL/version不改。Bot24→25→26→27两例、程序协作22→27、输入冻结16→27
  每步均检查后当前App实际消费。Bot清理显式支持25/26/27，不新建grant。
- 首轮完整App阶段 **362通过/2失败/2忽略**：两处旧Store测试仍期待26；已改27，并把25/26
  拒旧循环保留全部DDL/version断言。首全目标Clippy另报新example的manual_is_multiple_of，
  改惯用写法后通过；没有删测试、改ignore或用弱断言掩盖失败。
- 最终workspace四线程退出0：**1,160通过、0失败、4忽略，34个target**，日志
  `/tmp/ash-goal-driver-workspace-final.log`及`.exit`。比上轮1143多17：Core1、RPC3、Store2、
  Runtime2、公开driver9。全目标Clippy最终通过 `/tmp/ash-goal-driver-clippy-final.log`，
  fmt/diff及领域文档本地链接检查通过；保留既有ts-rs属性/nixfuturecompat提示。
- 全Python `test_*.py` **128/128**（新迁移3项），日志`/tmp/ash-goal-driver-python-all.log`。
  Web完整 **422单测+51 Node**及type/lint/style/fmt/build通过，日志
  `/tmp/ash-goal-driver-web-final.log`；大chunk提示仍在。此轮没有浏览器/触屏实测，不冒领
  Goal新UI或旧DOM/滚动矩阵关闭。源码/已有来源函数单测不代替触屏证据。
- `cargo run -p ash-app --example goal_continuation --locked`实际通过：Active后0调用，无普通
  Followup，显式arm后2根轮/4适配器调用/2个typedGoal历史输入，RoundLimit后inflightNone；
  `/tmp/ash-goal-driver-example-final.log`。schema27真实私有tmux回收保护另显式运行 **1/1**，
  `/tmp/ash-goal-driver-real-cleanup27.log`；只直接exec受控sleep，未碰默认tmux/用户shell配置。

GOAL-03/05/06/07/08按明确的普通根有限驱动范围闭合，GOAL-10完整压缩竞态组合仍未闭合；
BUDGET跨层共享账本、Workflow/Git、Artifact/独立验证继续未交付。唯一TODO **213任务/
155完成/58未完成**，其中31项暂缓、其他27项按依赖/消费者/平台评估，历史映射542行未丢。
README、DESIGN、PROTOCOL、COLLABORATION、MIGRATING、Goal/D08/输入与旧审计补充均同步；
旧审计快照不回写当时事实。本轮所有应用/迁移只在临时fixture，未迁移用户库、未访问用户
配置、未重启5179/8081、未使用未知5199服务，独立worktree改动仍未提交/合并/推送。

## 26. GOAL-10：压缩候选重观察与结构化目标竞态

本轮关闭Goal最后一项组合验收，不新增共享成本账本/Workflow/Git。schema27／RPC14不变。
唯一TODO现 **213任务/156完成/57未完成**（31暂缓、其他26按依赖/实际消费者评估）；542历史
映射行保持。所有执行限独立worktree/target/临时fixture，未迁移用户库或重启用户服务。

### 真实缺口与最小修复

公开App最小红测证明：已确认大历史中Goal rev2 Active，外部Edit成rev3 Paused后手动压缩，
Finished Summary的新baseline竟仍是旧rev2；摘要期间Edit/Clear/Complete也可能确认并把旧
Goal直接用于下一模型请求。日志`/tmp/ash-goal-compaction-manual-red.log`及
`/tmp/ash-goal-compaction-gates-red.log`保留，未以读代码或合成摘要断言代替红测。

原因有二：manual preparation(Start)丢pending更新，仅准备capabilities；摘要await后直接用旧
state构造prepared continuation。修复仅在通用Runner：抽可接受候选State的preparation_for，
摘要成功后**先**按原coverage应用压缩，**再**ModelRequest重观察动态来源/结构化Goal，合并
pending与新工具声明，完整validate/requestprepare/payload/gain，Summary+Baseline同确认后
安装。先coverage再reset避免清Context items改变执行前缀位置；无Goal专用engine分支、额外
Boundary/影子状态或持久字段。来源错误进入SummaryFailed/原状态，不伪撤销，不半确认成功。
Core/Profile仍固定拒变，动态Instructions/Section进入本次新窗口是明确行为变化；同typed值
沿原冻结正文，旧已确认Parts不回写。手动压缩初次ModelRequest仅准备候选工具快照，用于
压前完整请求估算；pending仍不安装，摘要后再次观察才纳入最终候选。这不是原Start偷换定义。
此观察不是Goal最终写授权，也不撤在途外部效果。

### 验证与失败记录

- 引擎focused manual **8/8**、完整Agent lib **220/220**。新增两项测试覆盖Core/Profile各自
  变化在初次ModelRequest即拒绝（零摘要调用/零候选Parts），摘要后来源失败保留context/tools/plan；改原dynamic-frozen测试为“动态更新/
  固定定义不变/同确认前不安装”。原先6项focused中1旧动态冻结期待失败，首完整Agent为
  217通过/1失败；不是删除断言，而是保留原caps/确认边界并补fixed两来源约束。超大新工具
  schema最终完整预算拒绝、拒绝commit不安装、prepared对象确认后复用等既有测试仍通过。
- 公开 `tests/goal_compaction.rs` **4/4**并额外三轮通过：单seed手动当前目标投影；Notify
  gate摘要期间Edit/Clear/Complete三参数行；自动摘要中Clear+人工Followup优先且只一个
  自动根轮；正常/空摘要失败两参数行均保持Goal事实，预算NoProgress或ExecutionEnded等待
  人工，重开无grant/新增模型调用。每条核旧Parts不变、新baseline/紧接普通请求的Goal，摘要
  故意保留OLD Goal prose但绝不能当权威。失败只1摘要/0后续普通请求，成功摘要也不加根轮。
- 自动fixture初轮60KiB单个近期exchange即使过80%线，原保留规则可能得到prefix0；加到
  overflow也不制造可拆前缀。这是不可拆近期约16%契约，不是新生产缺陷。改真实48KiB旧
  exchange+14KiB近期exchange，以真实estimate/Usage触阈值并保留近期后实际压旧前缀；不
  伪造token/max估算、不改80/16/70参数、不给超时加时、不换route掩盖压力。自动成功链精确
  核2seed+1已准入Goal+1人工普通调用，1summary和1typedGoal输入；失败链只有2seed普通调用。
- targeted日志：`/tmp/ash-goal-compaction-engine-focused.log`、`...-agent-final.log`、
  `...-focused.log`、`...-repeat.log`、`...-clippy.log`；初自动诊断另留`...-auto-diagnostic.log`
  与`...-overflow-diagnostic.log`。独立只读review复核candidate/capabilities/coverage/失败
  原子性未发现残留问题；review没有独立构建，不把其结论当测试执行。

最终全量Rust结果见本节收尾。首轮完整App **363通过/1失败/2忽略**，原手动压缩用例报告
before9877/candidate8938，实际缩减939小于10%所需988。原因删初始准备后，压前漏掉工具声明，
压后新capabilities却计入；已恢复上述ModelRequest候选工具准备，使压前也计实际schema，不
放宽10%/70%门槛、不修改原App测试。原回归定向1/1和8项manual引擎测试再次通过。晚到来源
失败fixture使用真实summary调用计数保证“初观察成功、摘要后失败”，没有把早失败冒充晚竞态。

公开精确空摘要`summary_calls==1`收紧后，批量repeat第二轮遇工具120秒deadline，无完整退出
收据不计通过；此版本cargo首轮4/4及直接testbin4/4另有明确记录，生产预算修复后主线程也
实际重跑4/4。前一节的Python/Web/真实tmux数字是前轮结果，本轮未改这些实现，也未重跑其
全部检查，不冒称新验证。fmt、文档本地链接、唯一TODO计数和diff检查已过；
全目标Clippy通过（保留既有ts-rs属性解析/nixfuturecompat提示）。MIGRATING/README/DESIGN/
压缩/上下文/Goal/引擎验收/D08/审计补充已同步新准备边界，不改旧审计/历史映射的当时事实。

收尾：分开重跑取得明确退出0，workspace四线程 **1,166通过/0失败/4忽略，35个target**，
`/tmp/ash-goal-compaction-workspace-receipted.log`及`.exit`；全目标Clippy退出0，
`/tmp/ash-goal-compaction-clippy-receipted.log`及`.exit`。比上轮1160多6（引擎2+公开组合4）。
中间一次publicfocused4/4已绿，但同条命令后续等待编译锁时触工具deadline，原background
全量虽有1166/0/4完整日志而无.exit，未当成最终通过，另独立重跑才取上列收据；未延长任何
用例的业务超时、删断言或增加ignore。没有Python/Web/真实Provider质量/触屏新验收；运行
中的5179/8081原PID/启动时间只读核对保持，未动未知5199。未commit/merge/push。

## 27. COMPAT-08 后端补验：观察终止释放与被动重连

本轮修真实资源缺陷，不为清清单冒领浏览器验收；COMPAT-08继续未勾。唯一TODO仍213任务/
156完成/57未完成（31 Workflow/Git暂缓、其余26），542历史映射行未改。schema27/RPC14/
公开DTO/方法不变，没有新观察账本、Drop隐式宿主命令或第二调度器。

### 缺陷、修复与红绿

`Observer::recv`原有两条显式关闭路径：开始时已见Some(reason)会close并排空队列；原先已在
等待、被watch.changed唤醒的路径却只close并设closed_seen。之后recv永远None，Observer仍
存活时已排队Observed及Arc<OwnedSemaphorePermit>不可读取也不能释放，预算池上限64MiB。
不能把这个计量额度当整个进程RAM硬上限，也不声称红测实际分配了64MiB。

定向真红先把recv poll至Pending，再排两项Change并发终止；收到Closed后不dropObserver就
断言额度恢复，旧实现剩67107580而预期67108864，`/tmp/ash-observation-close-red.log`。
初次测试编译曾把Project.name写成String而非Option，已修正后才取此断言失败，不把编译错误
当行为红测。修复仅将watch成功通知回到loop顶部统一terminal路径：先关闭并排空、释放queued
引用/许可，再一次Closed，后续None。正常sender消失无终止原因仍允许drainbufferedfacts；
取消recvfuture不消费下一项，已交付事件仍由调用方持有，不强行释放消费者所有权。

### 验证

- `observation::tests` **7/7**（新增4项）：pendingclose立即释放队列Arc/全部预算；preclose只
  丢待发队列而保留已交付事件所有权；取消recv后重读同一Arc、drop才还额度；正常dropWatcher
  读完buffered事件后None而不伪Closed。原3项仍覆盖隐藏过程、Confirm与临时Remove身份撤销。
  日志`/tmp/ash-observation-close-focused.log`。独立只读review确认loop不跨await持watch借用，
  不改变取消/正常收尾语义；review没有构建，不作为另一次测试执行。
- 新公开`tests/observation_lifecycle.rs` **2/2**及额外三轮通过：真实held模型期间neverread初
  snapshot及131次rename，每次事务后查title/revision确实提交；超载不取消/阻塞模型，释放
  gate后完整confirmedText仍在Store，新snapshot等于同Message公开终态，无额外modelcall；
  late原Observer只ClosedOverloaded一次后None。
- 第二公开用例真实held根+子活动且各有手动Followup队列，GoalActive但未arm。Observer的
  drop/release/unsubscribe不改两SessionView/calls；Stop后Project/root/child重连快照逐次
  不改变paused根子状态/队列输入ID、GoalRecord或Nonegrant，也不新增调用。使用Notify，不
  sleep、不靠日志缺失推断未执行。公开日志`/tmp/ash-observation-lifecycle-focused.log`、
  `...-repeat.log`及`...-clippy.log`，默认不依赖外部Provider/浏览器或终端服务。
- 最终四线程workspace明确exit0：**1,172通过/0失败/4忽略、36个target**，比前轮1166多6
  （4unit+2public），`/tmp/ash-observation-workspace-final.log`及`.exit`。完整全目标Clippy
  exit0：`/tmp/ash-observation-clippy-final.log`及`.exit`。fmt/diff、本轮文档链接、唯一任务
  计数通过；保留既有ts-rs属性解析及nixfuturecompat提示。一次100秒等待命令到期时全量仍
  运行，后取得实际.exit0，不把等待超时当测试失败或提前算通过。

DESIGN、PROTOCOL、MIGRATING、引擎验收与唯一TODO已同步终止/正常释放/消费者所有权边界。
没有Web/TS/CSS/Python实现改动，本轮不重跑其前轮验收数字、不声称浏览器DOM/销毁/阅读锚点/
真实触屏或多客户端链路已验。已有Web断线/订阅generation测试仅静态核对不是本轮新运行；
COMPAT-08整项保持未勾。本轮不改用户数据/配置、不起服务、不使用未知5199；5179/8081原
PID/启动时间只读核对仍保持，未commit/merge/push。

## 28. COMPAT-08 wire补验：真实断线、Web范围取消与已接纳操作

本轮只新增测试及契约证据，无生产行为修复。schema27/RPC14/128项与64MiB观察预算/DTO均不
变；`rpc.rs`仅添加cfg(test)私有测试模块。COMPAT-08仍未勾，213任务/156完成/57未完成及
542历史映射行保持，31项Workflow/Git继续暂缓。不以通信测试冒领浏览器销毁/选区/触屏验收。

### 新证据

`crates/ash-web/src/rpc_lifecycle_tests.rs`使用真实127.0.0.1:0 listener、TCP WebSocket
upgrade和JSON-RPC14。test-only路由包装生产`serve(socket,state).await`，返回后才发Done，
因此Done包含生产requests.abort_all+join、observer/writer等待和App release_observer；不
abort连接任务伪造结束，也不添加生产埋点/通用tracking层。测试guard只清理自己的token/
listener，成功路径先等Done再停listener，不操作用户服务或默认tmux。

- abrupt TCP drop：真实batch中同时订阅和请求手动压缩；实际摘要模型Notify gate到达才
  认为Runtime已接纳。保持gate关闭时丢弃TCP，要求旧serve完成，App引用计数回连接前基线，
  关闭child连接不能反向cancel Web parent范围，App独立查询仍可用/同execution仍Running。
  再放gate并drain，恰好1个Compaction/1个Finished Summary，正常调用仍仅seed的1次，不
  取消/重跑业务；新WS初始化/订阅的sameMessage DTO等于App公开事实。
- WebState shutdown：仅取消Web范围，客户端实际收到Close并flush协议应答；保持摘要gate
  关闭时仍等到真实serve退出。App保持同execution，放gate后正常完成，Web关闭不等于App
  Stop/Shutdown。随后对同根Stop、保留Inject输入、设GoalActive但不arm，再创建新WebState/
  新WS；订阅/session-read/drain后SessionView全等、queued同ID未消费、GoalRecord不变、
  grantNone、摘要及普通调用数都未增加。正常Close握手与abrupt TCP断开各有独立路径。

模型gate只证明业务已接纳/RPC批次应答尚未完成，不伪称能直接观测writer此刻正停在哪个
内部barrier。引用计数回基线支持连接/request handles释放，不单凭它宣称已检查所有内部表；
Done实际经过release_observer提供收尾路径证据。writer发送/terminal通知/close原各自10秒
边界未改，不承诺整个serve统一10秒或立即退出。模型使用真实请求估计/完整校准Usage，大
seed确认后才手动压缩，未伪造预算或摘要成功。没有真实Provider/平台账号操作。

### 验证

2/2首次与强化断言后均通过，强化版额外repeat三轮全过（约0.1秒级），日志
`/tmp/ash-ws-lifecycle-focused.log`、`...-strengthened.log`、`...-repeat.log`。没有先失败的
生产缺陷，不虚构红测；独立只读review验证Done/ownership/cleanup与测试限定合理，没有构建。

完整workspace四线程明确exit0：**1,174通过/0失败/4忽略、36个target**（比上轮多2个wire
case），`/tmp/ash-ws-lifecycle-workspace.log`及`.exit`；全目标Clippy明确exit0：
`/tmp/ash-ws-lifecycle-clippy.log`及`.exit`。fmt/diff、修改文档本地链接、唯一任务/历史行
检查通过；保留既有ts-rs属性解析/nixfuturecompat提示。DESIGN/PROTOCOL/引擎验收/TODO
同步业务与连接生命周期区别，不新增API或迁移步骤。

本轮无前端/Python实现变化，未重跑Web/Python/浏览器既有结果，也不把旧静态订阅generation
审查当实测。COMPAT-08剩余浏览器销毁、多客户端慢响应与完整阅读状态链继续待验收；任务
数未变。不迁移用户库/读取用户配置，不动5179/8081/未知5199；未commit/merge/push。

## 29. COMPAT-08 闭合：真实浏览器迟到订阅、双客户端与页面销毁

本轮补齐前两节未冒领的浏览器链路，按明确Linux桌面Chromium范围关闭COMPAT-08；
CHECK-04完整流式receipt竞争/物理触屏等继续未勾。唯一TODO现213任务/157完成/56未完成，
31 Workflow/Git暂缓、其余25依依赖/消费者评估，542历史映射行保持。没有生产TS/Rust/
组件/CSS/协议改动，schema27/RPC14和现有观察预算不变，不为单测增加新宿主接口或日志账本。

### 独立真实服务与新增场景

本worktree自己的target实际构建browser_fixture，用临时`/tmp/ash-browser-V51DeL` SQLite/
项目目录和确定性模型运行真实App+RPC；仅监听8093，独立Vite5299代理到它。没有连接用户
5179/8081或未知5199。`web/observation-lifecycle.test.js`（新npm脚本test:observation-lifecycle）
在两个独立Chromium contexts间竞争，Playwright只延迟真实服务response/snapshot，不伪造
业务事件。该脚本第二客户端动作使用Vite `/src/rpc.ts`，运行入口明确需要隔离Vite/host，
不是任意线上写测试；仅变更其新建Session，finally停止这些测试Session。

1. 延迟B的真实订阅response+snapshot；确认B面板先实际挂载、后切回A并detached，再放行
   迟到包。A正文/输入节点身份、MutationObserver零移除、选区端点/offset、草稿、scrollTop
   和可见段落Y（±1px）全部保持；收到对应late subscription的unsubscribe和服务端null ack。
   断线后只恢复仍持有的A scope，wire无send/resume/arm。独立review指出首版只等代理记录
   packet还不等于UI安装，已补composer可写（viewReady→subscriptions.isReady在初snapshot
   安装后成立）+两RAF后再intact，最终强化版子与主线程各实际exit0，不用sleep掩盖竞态。
2. 双独立context观察同一真实held模型和两个queued输入；A离线，B通过自己的浏览器WS撤回
   其一并Stop，另一个仍queued=1。A离线仍可见stale行，恢复后撤回行消失/剩余行保留且原
   阅读状态不变。消息/执行/会话/队列/Goal完整事实收敛，GoalActive但grantNone；wire无
   隐式send/resume/arm，关闭B context后再读服务端仍同事实，不能仅用‘没发请求’推定没执行。
   初次wholeSnapshot深等因每次读取产生的新rangeID失败，修为只排history.range_id及
   queue_range_id，其他字段/游标全部保留；这两者是观察资源租约而非持久执行事实。

### 既有测试修正与额外证据

- 原`reconnect.test.js`在真实后端实际exit0，保正文节点/选区/草稿、断线期间他端withdraw
  后收敛，无隐式提交/Resume。原`session.test.js`实际exit0：先持久身份、丢回复/pageclose/
  新页核对同提交、Copy UI/Archive恢复/Delete、无关会话DOM和bound panel只恢复持有scope。
  不把这次定向绿扩称全部浏览器套件绿或抹去历史其它失败。
- `message-actions.test.js`为临时尾部Remove/Confirm的**协议mock**补证。旧脚本先超时于
  `data-step=text`，改稳定Part标识后仍不可见；实际DOM证明tool位于text后，整条正文按
  当前契约属于尚未展开process，所以改为真实点击展开后再取稳定节点/几何。再暴露tool-only
  regenerate栏不存在：样本的reply_to为null，生产正确不提供该操作；为样本补真实已有
  input-entry的用户引用，不改生产权限，不删原断言。最终原完整脚本exit0，保临时追加/撤销/
  完成节点、copy/focus、无空操作栏，以及1440/375/320宽亮暗/键盘/模拟触摸断言。
  没有把mock包冒称真实Provider流或物理触屏；真实多客户端仍由前述真实App/RPC测试证明。

### 验证、设计与收尾

新脚本初次完整绿、一次repeat及UI-ready强化版均有明确退出0，主线程最终独立重跑取
`/tmp/ash-observation-browser-lifecycle-verified.log`及`.exit=0`。子日志
`/tmp/ash-browser-observation-lifecycle{,-repeat,-final}.log`；既有脚本日志
`/tmp/ash-observation-browser-{reconnect,session,message-actions-final}.log`。失败定位另存
`...-message-actions.log`、`...-message-actions-fixed.log`、`...-message-actions-dom.log`及
`...-message-actions-current.log`，不能将测试locator/fixture错误谎称已修生产缺陷。

完整`npm run check`明确exit0：**422单测+51 Node**以及类型/lint/格式/stylelint/构建通过，
`/tmp/ash-observation-browser-web-check.log`及`.exit`；有既有大chunk提示，未顺带改打包。
新/改JS语法检查、3文件格式、git diff和Rust fmt、领域文档链接及唯一计数检查通过。一次
从workspace根直接vp fmt因包定位错误返回Package not found，改在web cwd原命令通过，非
隐藏业务失败。本轮无Rust源码变化，不重新声称1174 Rust或Python前轮数字是本轮重跑；
只重新构建并实际运行本轮fixture。没有真实Provider信息保真/缓存/成本基准。

样式工程：没有新样式规则、内联调色或组件边界穿透，测试只用已存在公开DOM/语义控制，
本轮无新增违规；不把根仓库并行的过程限高/布局改变吸入worktree。视觉：实际检查
`/tmp/ash-observation-lifecycle.png`的1440×800桌面结束状态（选区/草稿/剩余队列可见），以及
旧message-actions脚本亮暗/宽度截图断言；不凭静态图证明竞态。交互：实际节点、选区、范围/
订阅、wire及服务端事实共同验证，不用截图代替。物理触屏/其他OS/Firefox/WebKit/全receipt
竞争未验，继续作为CHECK-04与平台限制，不重复绑回COMPAT-08阻止有范围交付。

独立只读review确认强化同步点/facts两租约排除/无隐式工作证据充分，未构建或冒认主线程
测试执行。TODO/引擎验收/Web README同步关闭范围，旧迭代快照保持当时事实。最后按PID及
监听归属只清本轮browser_fixture4190209、Vite4190503/4190523，正常SIGINT使App drain并
RAII删除临时data/project目录；8093/5299已无监听，原5179/8081及未知5199原PID/启动时间
只读核对不变。未迁移用户库/访问用户配置/commit/merge/push。

## 30. COMPAT-09 闭合：CLI确认输出、诊断分流与真实退出收尾

本轮从剩余项选取有明确产品入口的CLI，未实施Workflow/Git或共享费用账本。COMPAT-09按
已验Linux CLI与第29节桌面Chromium归属/阅读证据闭合，不把CHECK-04完整receipt竞争/
物理触屏与其它平台一并勾选。唯一TODO213任务/158完成/55未完成（31暂缓、其余24），
542历史映射行保持；schema27/RPC14、MessageResult及应用执行/取消语义不变。

### 真红与根因修复

`run --log`帮助承诺stderr，但`tracing_subscriber::fmt()`未指定writer，默认stdout。
新增真实子进程测试证明CLI成功exit0时stdout前夹11条DEBUG连接/SSE结构统计，然后才是
`confirmed reply\n`；精确回答比较红，而非只在源码猜测。日志
`/tmp/ash-cli-lifecycle-log-red.log`。生产修复仅`crates/ash-cli/src/main.rs`的
`.with_writer(std::io::stderr)`，保留RUST_LOG优先级及--log默认级别，不新增日志框架/业务字段。
普通错误级别日志亦因此不混入回答。README/DESIGN/MIGRATING同步输出边界；依赖旧stdout
混排日志的脚本应改读stderr，数据无需迁移。完整诊断COMPAT-07仍未勾，不以此声称所有错误
正文/模型/工具日志都已全面脱敏或新增持久attempt账本。

### 四项真实子进程回归

重写`crates/ash-cli/tests/ctrl_c.rs`，去掉旧固定30秒睡眠、未join HTTP线程及无期限child.wait。
现在用Tokio本机随机端口HTTP/SSE peer，临时HOME/XDG/cwd与显式data-dir，真实CARGO_BIN_EXE
二进制，stdout/stderr并发读取、有界等待、child kill-on-drop及peer join/abort收尾。
Cargo仅dev依赖serde_json，--offline经授权更新现有依赖元数据，Cargo.lock仅ash-cli列表
新增该依赖一行，无新版本/网络依赖获取。

- 成功的两个Textdelta在drain后只输出一次已确认回答+换行；分别--log且移除RUST_LOG，及
  RUST_LOG=debug且不传--log，均有真实DEBUG和usage12/3在stderr，stdout精确相同。测试
  凭证sentinel不出现在stderr；这只是所测fixture边界，不扩称完整诊断脱敏保证。
- 本地HTTP401认证失败非零退出，保留协议错误中的unauthorized材料；错误正文不保证原始
  数字401，故不以数值字符串代替typed错误处理。stdout仅既有末尾换行、无assistant回复，
  Store为Failed/无running或queued/无assistant text，退出后App可重新打开同数据目录。
- Linux SIGINT在HTTP已发送并flush临时SSEdelta、DB仍Running时触发；非零/cancelled，空
  stdout，无临时持久Part，无running/queued，peer实际read到模型TCP EOF。发送成功不证明
  Runner已消费delta，文档只声称真实流已发出并且未被确认，不增加侵入式消费ack或sleep。
- 无prompt的真实CLI只读stdin第一行，第二行不进入实际模型请求；成功输出/确认文本一致。
  所有用例在检查Store已经终态后重新App::load/shutdown取得同一宿主锁，不用只读SQLite
  可读冒充宿主资源释放。原生产Printer仍按ConfirmPartId从Store读取/去重，drain后export
  补遗漏观察；Ctrl-C先stop且外层始终shutdown，无需另写执行循环或改失败传播。

### 验证及范围

4/4定向通过、额外三轮通过，见`/tmp/ash-cli-lifecycle-{focused,repeat,clippy}.log`。
主线程`cargo test --workspace --locked -- --test-threads=4`实际**1177通过/0失败/4忽略、36target**，
明确exit0：`/tmp/ash-cli-lifecycle-workspace.log`及`.exit`。独立只读审查无另一已证明的Linux
生产bug，但指出Linux专用常量/枚举变体/字段/辅助方法在其它平台可能产生dead_code；随后
仅这些声明及相关分支加cfg，Linux行为不变，最终定向4/4再次exit0（`...-final-focused.log`
及`.exit`）。全量收据来自cfg修饰前的相同Linux行为版本，不谎称交叉编译已执行。

随后最终全目标`cargo clippy --workspace --all-targets --locked -- -D warnings`实际exit0：
`/tmp/ash-cli-lifecycle-workspace-clippy.log`及`.exit`；Rust fmt、diff、任务计数/唯一ID/历史映射及
修改文档本地链接校验通过。保留既有ts-rs属性解析及nix future-compatibility提示。首次
--locked红尝试因新增dev依赖需同步锁文件而在前置阶段拒绝，该记录不冒充业务红；随后
--offline真红才用于日志修复。没有改收益/超时/重试规则以换取通过。

本轮无生产Web TS/组件/CSS修改，未重新跑Web/Python/tmux，引用第29节浏览器证据而非冒认
新执行。只读review认可Linux输出/确认/收尾及条件式验收范围；真实Provider账单/质量、
Windows信号/其它OS或浏览器、物理触屏仍未验，CHECK-04与COMPAT-07保留。MIGRATING另将
已过时的COMPAT-08浏览器待验措辞指向第29节证据，不改历史版本叙述。没有启动常驻fixture
或碰5179/8081/未知5199；本机端口与进程只读核对，原服务保持，无测试CLI/peer残留，
未操作用户库/配置、commit/merge/push。

## 31. CLEAN-06：发布待发标记归活动执行

本轮只做有实际对照的结构收口，不新增产品能力或伪造迟到事件缺陷。旧Runtime维护active与
独立dirty_messages集合，二者按同一MessageId同步，完成时额外remove，flush对每个dirtyID
再次遍历active寻找。新`ActiveExecution.update_pending`与临时Parts/live_usage一起生灭，
Runtime只保原共享deadline；flush取走标记、收集最多64个SessionId，再逐个原位构造/发布，
不同时缓存所有完整overview，也不建立新持久索引。只有权归属/查找改变，不据复杂度表达
声称性能基准提升；独立review先确认比旧实现清晰，满足CLEAN-06的条件，而非按容器数清理。

三类事件仍仅在Stage成功/Change完成apply并记usage/Tool成功之后置位。只读或旧Message的
Change/Tool不标记，旧Stage仍Conflict；异常/确认失败语义不变。空尾部/operations空也可能
有用量或元数据更新，不能从ActiveParts.pending或bytes推导是否待发。首次50ms期限不因
后来事件延期；64KiB及时flush，commit前、completed排空events后且移除active前，以及
subscribe/read基线前的flush屏障全部保留。完成不再额外维护dirty集合。没有wire/DTO/页面/
持久Part/Usage/执行许可/schema27/RPC14变化，不将HashMap遍历误称全局发布顺序。

新增`runtime_publication_tests.rs`四项characterization，复用cfg(test)的inbox_fixture，不增
公开宿主入口：重连先flush旧流、轻量snapshot及显式过程页分别取得temporary/confirmed；
Append在Confirm前且二次flush不重复；取消完成先发布尾部再Remove/Finished，之后不复活；
仅usage更新也发元数据、25+25ms暂停时钟验证首deadline不续期；同Session持久结束旧执行
后新Store claim，旧ID的Change/Tool/Stage不污染当前内容/用量/staged/timer。最后一例复用
fixture的惰性task槽位，非真实生产任务身份重绑定；定时用例显式调用同flush处理器，未
冒称实际运行select loop或浏览器时间线。完整既有process baseline/Append/Confirm/Remove/
Finished及公开App/wire/CLI回归另外复用全量运行。

新测试先在原实现4/4通过（`/tmp/ash-publication-before.{log,exit}`）；最初两次样本预期不符
分别为把新outside Part基线误当Insert、要求轻量snapshot携带已进process的旧正文，按真实
Watcher投影改用parts+durability/overview及显式read过程页强断言，不改生产加载规则。另一次
编译错误为写了不存在的AppendText，修成现有Append/Utf16 offset，不算生产缺陷。主线程
将随机unknownID强化成真实同Session已持久旧ID，再在旧实现4/4通过，随后迁移字段，原
同一组四项再次4/4通过，明确exit0：`/tmp/ash-publication-{old-final,new-focused}.{log,exit}`。

领域契约记录于DESIGN/引擎验收；没有改前端、配置、Provider协议、缓存、预算、停止或Goal
规则，没有新增日志/公共API/迁移。独立只读终审确认三个标记点、所有屏障及查找/生命周期
一致，未替主线程冒认执行。没有启动常驻测试服务、接用户库/配置或操作5179/8081/未知5199；
不commit/merge/push。完整workspace/全目标Clippy收据及本轮计数在下段记录。

最终实际`cargo test --workspace --locked -- --test-threads=4`为**1181通过/0失败/4忽略、36target**，
明确exit0，`/tmp/ash-publication-workspace.{log,exit}`；全目标
`cargo clippy --workspace --all-targets --locked -- -D warnings`实际exit0，
`/tmp/ash-publication-clippy.{log,exit}`。均用本worktree自己的target和CARGO_BUILD_JOBS=4，
长命令timeout600且读取最终.exit，不以工具未返回或中间日志代替结果。Rust fmt/diff、本地
文档链接/唯一任务ID/历史映射检查通过；保留原ts-rs属性解析与nix future-compatibility提示。
CLEAN-06已勾，当前**159/213完成、54未完成（31暂缓、其余23）**，542历史行不改状态。
本轮无Web/Python/tmux修改或重跑，不冒认新浏览器/物理触屏证据，CHECK-04/COMPAT-07仍开。

## 32. TURN 新目标整体复核（规划审查，未实施模型切换）

用户指出TODO已有消息结构重构更新。本轮重读发现用户最新清单已追加TURN-01—07，审查
起点即**220任务/159完成/61未完成**（31 Workflow/Git暂缓、其余30含TURN），不是继续沿旧
213项推进局部CLEAN。本轮没有新增任务ID或勾选TURN；第31节1181测试收据只证明当前
Message/Part基线，不表示Turn目标通过。历史542映射行保留原状态。

结合core/message/conversation/domain/types、App Store/Runtime/context/copy/progression、
read_model/DTO、客户端Projection/subscriptions/detail/reading以及根目录并行Web的实际契约，
两路只读审查与主线程对照后确认：Turn应接走Assistant/独立Compaction的执行生命周期，
输入成为带可信来源与Content的Message Item，Text/Image进入Content，其余类型保持明确。
Delivery/Received的旧连接结构可删，但Pending、消费检查点与确认语义不能删。Input参数与
当前conversation::Item/ModelContext是入口/执行内投影，不是第二份持久日志，不应机械改名。

TURN-01原条补明三个必须落定的具体案例，不另建平行任务表：Pending被提升/并入活动轮后
如何消解且保原提交/FIFO/精确重试；旧MessageId的输入/执行身份与PartId的工具/正文/图片
引用怎样分别映射，尤其Content选择范围/附件URL/Goal证据/Bot请求/协作收据；Preserved
非执行前缀与Item粒度分支如何表达，不能伪造一次成功执行或复制真实usage。独立/自动压缩、
冻结baseline、ResponseEnd/ContinuationReset及覆盖范围仍需迁移，不能仅加兼容别名回避。

读取层实际缺口：当前MessageOverview.tool_count是整条执行Message的工具数，process_count
不是UI可见组数；历史页批量SQL与live内存已有入口。尚缺整轮成功edit/write去重文件聚合与
一致发布，不是缺工具参数。公开ToolPreview.resource及success可作来源；路径字符串/环境/
别名与缺元数据的统计范围必须说明，不追读隐藏详情补标题。TURN-05补明有界概览与正文
预算，避免把旧process页完整Text/Reasoning当‘概览’；工具/文件计数可派生，真实token/
耗时仍是不可反推的事实，不能顺带删掉。

根目录当前web分支有并行未提交改动，仅只读核对，未整段复制或覆盖。TURN-06补明需要
保持的三类契约：统一非正文分组与18行/54dvh覆盖滚动区，公开成功文件的局部统计及已加载
限定，窗口化/可见与保护内容驱动需求/稳定节点与阅读锚点。根目录README约595—645行及
process-summary实现是并行产品行为依据，不等于它已迁入本worktree。整轮总计不贴到每个
局部组，也不重建第二份Projection缓存；订阅代次、临时/确认/撤销、范围租约、工具详情及
实例隔离分别保持原所有者。未作视觉/样式/交互或弱网实测，不把只读审查当新浏览器验收。

文档修正仅todo与目标规范：K07模块性质改为保不变量、按TURN替换事实模型；增加当前到
目标映射；明确TURN-01/05/06具体边界；旧POL‘Goal未交付’限定为当时记录，BASE的
‘持久Goal未完成’改为当前已交付状态与进程grant、无重启授权/独立验证的准确范围。目标
规范N04的AssistantMessageId表述限定为当前SDK基线，顶部声明TURN是替换而非叠加旧容器。
DESIGN/PROTOCOL继续描述真实schema27/RPC14，不预占版本、不伪称新API已存在。

下一主线是TURN-01的具体类型/状态/身份与消费/前缀矩阵；然后在TURN-02—06内按单根单
分支‘首输入+Pending→明确授权→消息Item输出/确认→终态→概要/概览/详情’检验一致的事实
模型，再覆盖steer/分支/Bot/Goal及TURN-07受影响保证。不是再开一套长期双写/第二Runtime，
也不因这次审查直接迁移用户库、合并或部署。

本轮纯文档核对，未重跑Rust/Web/Python/tmux；实际验证为任务编号/220计数/31暂缓范围/
542历史行/本地链接与锚点/diff一致性检查。未修改生产源码、根目录并行改动、用户配置或
数据库，未启动服务、操作5179/8081/未知5199，未commit/merge/push。

## 33. TURN-01 具体契约与模型投影命名准备

用户明确要求基于第32节开始修改。本轮完成TURN-01的具体契约及其必要代码准备，**不是
Turn存储/Runtime/RPC已切换**：当前仍schema27/RPC14，不导出闲置的Turn/Item包装，不
预占版本。TODO只勾TURN-01，现220任务/160完成/60未完成；31 Workflow/Git继续暂缓，
其余29项含TURN-02—07。542历史映射行原样保留，不把旧模型测试当新模型验收。

[Turn契约](turn-model.md)落定：

- Pending/Running/Finished/未执行Withdrawn的字段约束；Pending表达队列但不授权，
  撤回保原Item/body/提交身份且不再准入，不假装执行过的Cancelled。
- 原模式/来源/branch/FIFO不可因提升改变；Runtime临时pin/reserve，成功消费与候选/usage/
  检查点同事务移动canonicalItem并消解空Pending，不复制正文或持久化第二套投递状态。
  首输入与Pending原子创建，历史前驱准入时确定，队列顺序不是轮内模型接收顺序；明确
  Inject-only/Resume优先级和rawSteer与promotedFollowup的不同恢复语义。
- 真实执行TurnRef、移动后不固定owner的ItemRef、精确Content selector、固定EndOfTurn/
  ThroughItem cursor，以及内联Slice/Received原输入selection分别表达。Goal工具来源用
  InvocationRef保留原Turn和未确认toolItem的已知关联，不要求其永远能解引用；来源绝不
  代替已确认evidence。只保ItemID会丢原执行关联，因此此处明确保受信调用原tuple。
- 轮内编辑/Fork用历史cursor，不再造Preserved执行/复制Items；旧前缀须从parentClaimed
  反查原执行并逐项证明，仅允许原已规定的cloneID/provider/receipt截断/summary重映射。
  原真实usage保原轮，部分slice不冒称新执行/部分token。空失败独立压缩允许稳定的完整
  Finished端点，不补造Summary。wholePreserved evidence只映精确slice，Received引用只映
  原输入选择，不扩大成原整轮/此前全部内容；自动摘要仍属于原Turn，独立压缩有真实Turn。

两路只读审查先后找出并处理撤回owner、合法未确认Goal来源、空失败压缩、wholePreserved
证据四类具体反例；主线程补明Invocation必须保原执行关联和删除Received后的精确引用。
这些选择内联表达必要语义，不新增Slice/Receipt实体、批次表或永久旧ID别名注册表。

代码直接把core/conversation的执行内Item更名为ModelItem，ModelContext/预算/Part投影/
App context及其测试、Runner/压缩/收件、三个协议适配器/估计/测试、公开memory/harness/
coordinator示例全部真实消费者同步；不保留Item别名、不改Iterator/Stream关联类型Item，
不改variant/serdeJSON/模型请求/历史内容/控制权。新增内联snapshot及roundtrip确认Input/
Text/Thought/ResponseEnd/ContinuationReset的JSON标签不因Rust类型名变化而改变。

新增真实Store前提用例`crates/ash-app/src/tests/turn_model.rs`四项（定向4/4）：

1. 消费/撤回两独立Store路径，promotion后SQL原模式仍followup，原ID/body重试不新建
   输入或队列；消费owner/receipt与Withdrawn正文各自保持。
2. 一个Received消费两个human输入，编辑第二个获得Preserved：parentClaimed反查原完整
   执行，逐项验证前缀正文/新PartID/provider清除、receipt原批次的精确前缀、zeroUsage；
   原执行/原消费owner完整不变。Goal Complete同时接受wholePreserved及其receiptPart的
   精确证据，二者均不可拓宽成原whole执行/原完整receipt。
3. 空独立Compaction先Running后Failed，零Part仍是分支head；重开后完整执行/历史不丢。
4. Goal.updated_by引用未确认工具Part可合法提交，Complete用同ref精确NotFound且CAS不变；
   Cancelled/重开后无该Part但provenance仍保存，不能按缺Item丢弃或伪造证据。

上述是schema27真实迁移前提，不是虚构Turn实现后自测。首次snapshot失败仅因serde_json
Map按键排序，实际Thought字段为elapsed_seconds在text前；检查variant/value后修正测试
内联快照顺序，未改serde行为。Store新fixture初版的count类型及finish返回header-only误用
分别改i64/显式message全量读取，保留前缀与原事实强断言；不是生产缺陷红例。

最终实际验收（全部取得退出码）：

- `CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=4 cargo test --workspace --locked -- --test-threads=4`：
  **1186通过/0失败/4忽略，36 target，exit0**。新增共5项：4 Store前提+1 JSON契约。
- `cargo clippy --workspace --all-targets --locked -- -D warnings`（同target/jobs）：exit0；
  Rust fmt与diff check通过。保留既有ts-rs属性解析和nix future-compatibility提示。
- Core/Agent/Protocol lib定向438/0/0；Store前提最终全量包含强化的Received证据断言。
- `cargo run -p ash-agent --example memory --locked`、`cargo run -p ash-app --example harness --locked`、
  `cargo run -p ash-app --example coordinator --locked`（同target/jobs）顺序执行exit0；只用
  确定性模型及自有临时数据，覆盖公开SDK/装配/协调消费者，不连接真实Provider或外部平台。
- 最终收据：`/tmp/ash-turn-model-workspace-final.{log,exit}`、
  `/tmp/ash-turn-model-clippy-final.{log,exit}`、`/tmp/ash-turn-model-examples.{log,exit}`。
  先前定向收据为`/tmp/ash-turn-model-mechanisms-final.{log,exit}`与
  `/tmp/ash-turn-model-premises-final.{log,exit}`，后者在最终Received证据加强前，最终代码
  以完整workspace收据为准。未改Web实现，未重跑浏览器/Python/tmux，不声称新模型弱网/UI通过。

DESIGN/迁移/SDK/context/input验收文档同步ModelItem真实API边界；旧Message/Part/Delivery/
Received生产契约不提前改成尚未运行的Turn描述。根目录并行Web未搬运/覆盖，未动用户数据库、
配置或迁移，未启动服务/操作5179/8081/未知5199，未commit/merge/push。下一阶段按已定
契约实施TURN-02—04事实与执行联合替换，不重新开始旧模型CLEAN，也不以完成01冒领剩余六项。

## 34. TURN-02 前置：目标事实与只读离线转换预检

用户继续要求实现。本轮将TURN-01的契约接到真实转换消费者，而非再加闲置类型或在线
第二存储：`ash-core/src/turn.rs`提供Turn/Item/Content/来源/引用/cursor/result/state，
`ash-app/src/turn_migration.rs`纯转换原Message/Part，`migration::inspect`持锁读取并校验
候选，独立`ash-turn-migration --data-dir <existing>`只打印脱敏计数。**没有apply能力，
没有turns/items生产表，没有切Runtime/schema27/RPC14。**TURN-02仍未勾选，计数保持
220任务/160完成/60未完成，31 Workflow/Git暂缓，542历史映射行保留。

### 实际边界与消费者

- 核心强类型区分真实执行/未执行Pending/Withdrawn、精确内容/selection/slice/调用来源；
  无Preserved执行结果、无Received Item。ModelItem仍是模型投影，不恢复旧名别名或让新
  内容实体进入旧Runner。Item与Turn有独立强类型ID，合并旧命名空间若碰撞明确拒绝。
- converter保原消息/混合图文顺序、provider与工具私有输入/输出，Received按实际接收顺序
  只放canonical输入，旧receipt仅映精确selection。Preserved经同源trigger/已结束原轮、
  逐项正文/克隆ID/截断/selfSummary证明后映slice，不生成另一个执行或重复usage。
- 原始读取复用stored_message_row和完整Parts/图片批量装载，不取effectiveSteer或摘要
  截断模型投影。全部Session/Branch、原depth/steer_by、branch request/provider_floor/
  next_queue在一致事务读取；核原深度/归属及Queued/Consumed两种promotion语义，不能
  把消费后仍保留的finished执行pin当成应清除的未消费提升。
- 读取器不调用Store::open：canonicalize已有目录，打开已有ash.lock/独占锁到转换结束，
  RO SQLite事务读取；缺目录/锁/库明确失败，不创建/恢复，不设置WAL。SQLite可能使用
  既有sidecar，不以immutable漏读已提交WAL，也不声称目录字节绝不变化。
- 校验版本、支持的精确sqlite_master DDL/索引/trigger、FK/integrity；严格保留字面量，
  不把不同CHECK语义归一化。格式等价但未证明的历史27 DDL可能保守拒绝，未宣称全27
  覆盖。输出不含消息、参数、provider、配置或底层解码正文，只有计数/固定错误原因。
- Report固定scope=turn_item_conversion_only/apply_supported=false；Goal/协作/host操作/
  Bot/渠道/工作区/Project/preferences等非空域只报unconverted计数，branch请求/provider
  边界元数据尚未转换为新表。运行中原事实只读，不取消/恢复/授权。旧首次Claimed不能
  证明独立消费检查点，缺确凿Received记录时单列unproven_initial_consumption，不填假
  收据、不推断Provider接收、不把原首输入重新排队。因此尚不能整库apply。

### 审查找出的真实缺口与修正

读取器初版报告数组错用bot_project_grants并漏channels/channel_cursors，已按真实schema
改bot_allowed_projects并补齐域；schema既已验证就直接COUNT，删除“不存在则0”的静默
兜底。初版SQL归一化会改字面量语义，改为保守原文比较，新增不同CHECK字面量/缺trigger
的拒绝用例，不能仅凭user_version=27通过。

converter独立只读审查发现三项可生成错误候选的缺口，均修正并补反例：

1. Summary覆盖不可仅看目标存在：partial须当前执行且在本Summary之前；whole须同
   Session实际parent祖先，visited拒循环。拒自覆盖、后续项、旁支/跨Session；合法父
   完整执行覆盖仍通过，公开候选再检查嵌套cursor的域/位置。
2. Preserved不能仅因正文相似就丢记录：必须零usage/零时长/provider清除，来源真实
   Assistant已结束且精确trigger关系。非零usage/时长、运行中来源、错trigger等拒绝。
3. 首输入和canonical receipt消费须同Branch（不禁止Preserved跨分支共享历史），不能把
   同Session别分支输入解释成真实消费。单次owners索引同时拒合并后ID碰撞，不按HashMap
   遍历顺序猜owner；未据此声称性能提升或真实规模benchmark通过。

终审确认上述三项闭合，无补丁引入的确定反例；仍只审已交付转换范围，未把尚未实现的
全库apply当成通过条件，也未因此宣称全切换已完成。

### 实际验收与失败记录

本段新增17个测试：core类型约束2、converter9、只读效果4、binary参数1及真实CLI子进程1。
此前真实Store前提用例进一步接publicinspect：实际批次编辑Preserved读出1真实Turn/6个
canonical Items/1前缀，Goal明确列未转换；未扩大计数为新测试。只读测试核全部源表/DDL/
版本前后相等，保Running/promotion不recover，恢复图片BLOB和工具/provider私有数据到
候选但不出现在Report。真实子进程拒活动宿主和--apply，shutdown后输出scope/apply=false
JSON，仍schema27且无turns表；所有数据均为自有临时fixture，无用户数据库调用。

- converter定向9/9：`/tmp/ash-turn-converter-review.{log,exit}`；exit0。
- App migration过滤17/17（含4个既有schema用例）：
  `/tmp/ash-turn-inspection-combined.{log,exit}`；真实Store前提4/4：
  `/tmp/ash-turn-inspection-real-prefix.{log,exit}`，均exit0。
- 首次`cargo test --workspace --locked -- --test-threads=4`实际exit101，App为388通过/
  1失败/2忽略；既有`a_child_report_arriving_after_parent_completion_waits_for_the_next_followup`
  在tests.rs:3978等待父执行结束的原5秒期限Elapsed，尚未跑完后续targets。
  未修改该测试/断言/期限/Runtime，单独连续3次分别约0.13/0.14/0.14秒通过；随后用相同
  4线程命令完整复验**1203通过/0失败/4忽略，38 targets，exit0**。根因未定位，不把复验
  写成修复时序问题、不隐藏首次失败，不以中间日志或局部通过冒充完整退出。
- 最终完整收据：`/tmp/ash-turn-inspection-workspace-repeat.{log,exit}`；首次失败保留
  `/tmp/ash-turn-inspection-workspace.{log,exit}`；3次单测为
  `/tmp/ash-turn-inspection-late-report-{1,2,3}.{log,exit}`。
- `cargo clippy --workspace --all-targets --locked -- -D warnings` exit0，收据
  `/tmp/ash-turn-inspection-clippy.{log,exit}`。Rustfmt/diff检查通过；保留既有ts-rs属性
  解析/nix future-compatibility提示，不冒称依赖警告已修。
- 命令均用`CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=4`。显式运行新binary的
  `--help`exit0，见`/tmp/ash-turn-inspection-help.{log,exit}`；真正preflight成功/锁冲突/
  apply拒绝由完整workspace中的隔离子进程测试证明，未对用户目录运行inspect。

同步Turn/迁移/SDK/架构文档的实际边界与TODO部分进展；当前在线契约仍Message/Part。
未修改Web实现/生成DTO，未重跑浏览器/Python/tmux，不声称新模型弱网/阅读体验验收通过。
未迁用户库、未动根目录并行Web、未启常驻服务或操作5179/8081/未知5199，未commit/merge/
push。下一阶段仍需把所有持久关联与历史/消费边界接到新存储和同一Runtime；不能把这次
预检当作TURN-02/03完成、重复输入日志或长期双写的理由。

## 35. TURN-02 部分实施：目标 SQLite 事实存取与 Goal 引用转换

用户要求继续并尽量并行。本轮主线程独占目标SQL／存取、只读快照与inspect整合，两个
实现子代理分别负责Goal转换／真实Store组合及独立SQLite测试，另一路只读审查SQL；
约定文件所有权，Cargo顺序执行，未同时编辑同文件。**在线Store／Runtime仍未切换，
源库仍schema27／RPC14，没有apply，也没有新旧双写。**本段交付不是整项TURN-02完成。

### 实际落地

- `turn_storage.sql`定义目标turns/items/item_images/goals；`turn_storage.rs`作为storage
  子模块复用已有私有DB helpers，不复制decoder、不扩大公开API或新增Store actor。
  inspect在独立内存SQLite创建目标表，以IMMEDIATE事务一次导入空候选库，延迟FK于提交
  核验；失败回滚全部候选，重复导入拒绝不碰已有事实，再读回全部强类型事实严格相等。
- state/body保存唯一JSON事实，索引/FK字段用generated列派生；区分Pending/Withdrawn
  与执行事实。SQL整体IS TRUE避免缺字段/NULL通过CHECK；EndOfTurn单独校parent Turn，
  ThroughItem/first/consumed再校Item/owner/Session，空失败独立Compaction仍可持久化。
- 图片按真实Message Content或Tool附件索引分离BLOB，JSON只留空data占位，媒体/alt/
  文本顺序不变；恢复时缺失/多余/重复JSON字节均拒。工具输入/结果与provider私有事实
  参与完整比对，但不进报告。候选存取不是新的模型投影或持久别名注册表。
- 原GoalRecord/Goal/GoalState只增默认引用泛型R=MessageRef，不另抄Goal生命周期；现有
  API/JSON保持。目标R=Reference保revision/tombstone、正文/进度及全部状态；updated_by
  保真实执行关联的Invocation，即使最终无确认工具也不补造Item。完成证据仍按原根/
  直属子和已确认规则，精确转换Content/Received Selection/Preserved Slice，不拓宽范围。
- 原装载Goal行与正常Store共用decoder；消息转换接受借用输入，供Goal解析原事实而非
  克隆整库或保存第二永久映射。inspect走源快照→转换→目标SQLite写读验证，只返回
  target_images/converted_goal_records/target_storage_verified等计数。Goal不再列未转换；
  协作/host操作、Bot/渠道、工作区/Project/preferences及原分支元数据仍不冒称已切换。
  apply_supported仍false，首输入缺独立消费检查点仍明确单列，不授权/恢复/新增执行。

### SQL 审查与真实红绿

首9个独立SQLite测试通过后，只读审查发现两处实际保护缺口，新增反例先跑旧SQL：

1. move guard的NOT(condition)遇缺submission键会得到NULL，且缺oldfirst/position0/
   同Branch/originalBranch核验。最初测试因自动提交的FK失败干扰UPDATE判断，已修正为
   显式事务内检查UPDATE本身并回滚；最终红例证明5种非法移动均被旧guard接受。
2. 仅BEFORE UPDATE不能阻止文本Item DELETE→重插；INSERT OR REPLACE也可在
   recursive_triggers=OFF时绕过隐式删除保护，图片BLOB同样可被替换。

修正move条件为IS NOT TRUE，并核原Pending首Item/位置0/同Session同Branch/原提交Branch/
非assistant；保持id/body/provider不变，合法移动后只删除空Pending。新增Item删除保护和
INSERT前同ID/同位置冲突保护、图片INSERT前同key冲突保护，不依赖recursive_triggers。
独立回归14项由旧SQL10通过/4失败变成14通过；合法移动+删除空Pending+commit完整保真，
非法移动/删除/REPLACE拒绝。终审确认两项闭合，无补丁引入的确定问题。

### 组合验证与中间失败

新增测试22项：目标SQLite14、Goal纯转换5、真实Store→inspect→候选物理存储3。此前
sourcePremises4项继续复用，Preserved/Receipt完成证据现也接真实目标Goal存读。

- 真实Goal CAS Create/Progress/Activate/Clear后revision4/tombstone，0消息/轮次/Item，
  目标Goal1；未确认工具来源在取消后保Invocation，只有原输入Item、不补造工具；根Goal
  引用直属子确认输出，目标记录与全部源表/DDL/version前后完全一致，私有内容不入报告。
- 直属子组合fixture初次失败：误断父queued=0，但原Store.finish本就同事务生成一个
  Inject终态报告。未改生产语义或删掉报告来过测；明确断原队列1/typed AgentFinished
  原执行来源、inspect后全库不变，并把源3消息→2目标Turn/3Item计数纳入真实预期。
  这是纠正fixture假设，不把已存在Inject误当启动许可或重复生成的通知。
- 首次新模块编译因root模块不能访问storage私有helpers失败，改为storage子模块复用，
  不复制helpers。Goalfixture的AgentConfig用显式构造。最终全目标Clippy指出一处测试
  多余to_vec（转换已支持借用），删除该克隆后检查通过，没有加allow掩盖。

实际收据（所有Cargo统一CARGO_TARGET_DIR="$PWD/target"、CARGO_BUILD_JOBS=4）：

- 旧SQL最终红：`/tmp/ash-turn-storage-invariants-red-final.{log,exit}`，exit101，14项
  10通过/4失败；初版红保留`/tmp/ash-turn-storage-invariants-red.{log,exit}`，不把受自动
  提交FK干扰的中间判断冒充UPDATE guard证明。
- 修复后SQL14/14：`/tmp/ash-turn-storage-invariants-green.{log,exit}`，exit0；最初9项
  收据`target/turn-storage-tests.{log,exit}`。Goal纯转换5/5：
  `/tmp/ash-goal-converter-focused.{log,exit}`及repeat，均exit0。
- 组合migration过滤25/25（含4旧schema用例）：
  `/tmp/ash-turn-storage-goal-combined-final.{log,exit}`；源前提4/4：
  `/tmp/ash-turn-storage-source-premises.{log,exit}`，均exit0。失败fixture收据保留
  `/tmp/ash-turn-storage-goal-combined.{log,exit}`（exit101）。
- 首次完整workspace1225通过/0失败/4忽略，38 targets，exit0：
  `/tmp/ash-turn-storage-workspace.{log,exit}`。Clippy首失败保留
  `/tmp/ash-turn-storage-clippy.{log,exit}`（exit101），修正后全目标检查exit0：
  `/tmp/ash-turn-storage-clippy-final.{log,exit}`。最终源码再次完整复验**1225通过/0失败/
  4忽略，38 targets，exit0**，收据`/tmp/ash-turn-storage-workspace-final.{log,exit}`。
  memory/harness/coordinator三个公开示例顺序实际运行均成功，
  `/tmp/ash-turn-storage-examples.{log,exit}`为exit0；只用确定性模型和自有临时数据。
  Rustfmt/diff、任务计数/唯一性/暂缓范围/历史映射与修改文档本地链接/锚点检查通过。
  保留既有ts-rs属性解析及nix future-compatibility提示，不冒称依赖警告已修。

TODO保持220唯一任务/160完成/60未完成，31 Workflow/Git继续暂缓，542历史映射行保留。
同步DESIGN/MIGRATING/Goal/Turn契约和唯一TODO的当前范围。没有迁移用户库或在源库建
目标表，没有预占schema/RPC版本；没有Web/DTO/浏览器/tmux/Python新验收，未碰根目录
并行Web或运行服务/5179/8081/未知5199，未commit/merge/push。下一步仍须实际接入同一
Runtime并完成剩余关联/分支与恢复、正式迁移和读取/RPC/Web切换，不能把候选物理存取
说成整项TURN-02/03已交付或在线历史写入屏障已完善。

## 36. TURN-02 部分实施：分支历史／私有续接屏障与 host 操作收据

用户继续，保留三路并行：主线程负责分支转换／目标库／源快照与整合，子代理负责typed
host操作转换、独立Branch测试和只读语义审查，按文件分工、顺序运行Cargo。**本段仍为
独立候选库，不写用户源库、不apply、不切在线Runtime/schema27/RPC14，不建在线双写。**

### 实际实现

- 核心TurnBranch保原branch请求JSON、FIFO next_queue、精确fork/head和provider失效
  边界。TurnHead分Running真实执行与固定历史cursor，不把运行中head伪装成已完成末端。
  branch_migration按完整原parent/depth链核Session、连续深度、fork祖先及全部原分支输入
  （含撤回/消费）的queue_order；原next_queue必须大于已提交序号，不从当前已加载队列猜。
- provider_floor不能直接换historycursor：旧屏障按整条Message.depth禁私有续接，Running
  轮之后追加确认也应继续禁。ProviderBoundary::ThroughTurn可指运行中/空真实轮；若旧
  depth落首输入，映ThroughItem，不把随后原Assistant输出一锅屏蔽。只允许-1映None，
  其他值沿完整原head链精确定位；低于-1、空head非负、超head/链外明确拒绝，不clamp。
  新Fork/Edit/Copy原floor默认重置的事实保留；跨分支继承、摘要导致的私有数据失效仍是
  独立规则，不能因floorNone复活provider。这里只存屏障，新模型投影仍待TURN-04切换。
- 目标新增branches/host_operations表，与Turn/Item/图片/Goal同一个空候选事务存读；
  Branch nullable端点分别有Turn FK及Item/owner/Session复合FK，避免NULL跳过全部约束。
  writer在写前另核每Turn的Branch存在且同Session，固定End须Finished，live head须属于
  当前Branch的Running；不宣称裸SQL已覆盖尚未接入的Session/归档/全部引用域。
- old write辅助只在cfg(test)给前一阶段无Branch实验图显式构造fixture Branch，仍走同一
  write_candidate校验；生产只消费完整Candidate，不增加兼容writer/Store actor。全量
  转换后inspect仍核源Session.selected_branch有效，不冒称Session/Project已持久切换。
- host操作类型用必要默认泛型复用，原公开CreateAgent/AgentTask/AgentReceipt默认仍旧
  MessageId及原JSON；HostOperation/Action/Receipt默认也不变。转换保OperationId、owner、
  原参数/图文Input/profile/workspace及确定性幂等身份，来源与投递收据映稳定Item身份，
  不指向会消解的Pending Turn；中断收据保None或精确真实TurnRef。
- 重新核源owner整输入、原动作/收据/确定性ID/模式/来源/正文关系；Pending/Withdrawn
  来源合法，不当成授权；request_id只映原owner渠道输入。目标当前名称/模型/profile不
  拿来重建历史spec。源request/receipt JSON严格往返，拒serde会忽略的未知字段，不能
  因typed解码丢掉幂等参数；已删除历史目标无法证明时明确unsupported，不丢收据/补造。
- Report新增target_branches/converted_host_operations，host_operations不再列未转换域；
  仍只脱敏计数/scope=turn_item_conversion_only/apply_supported=false。agent_creations、
  Bot/渠道、工作区/Project/preferences、完整Session及首输入消费检查点缺失仍未闭合。

### 审查与修正

只读追踪确认模型切换（含Bot设置）按各head.depth写floor；正常旧head只前进，Fork/Edit
另建默认-1分支、Copy另清provider，因此未找到需要clamp越界floor的合法写入路径。
审查还发现Branch输入匹配误用字段queue_order（实际order），首次编译即修正；目标已存
Branch但Turn owner未受writer核验，补uniqueBranch map/逐Turn同Session检查，并由独立
测试覆盖缺失/跨域owner失败且无部分落库。终审两项闭合，无补丁引入的确定反例。

operation测试初次坏origin fixture指不存在Part，先被Turn converter拒；改用真实存在但
不等于原whole Hostsource的Content引用，实际命中操作关联拒绝，不放宽生产约束。未把
编译错误或提前拒绝当作测试通过，也未修改用户数据/旧Runtime来迎合新测试。

### 实际验收

本轮新增16项：Branch转换/物理存储8、host操作转换5、真实Store组合3。

- Branch 8/8 actualexit0：`target/turn-branch-tests.{log,exit}`；覆盖空/Running/Finished/
  partial fork、请求/队列往返、claimed-input与运行中整轮provider边界区别、错误边界及
  缺失/跨Session owner拒绝回滚。host操作5/5 actualexit0：
  `/tmp/ash-operation-converter-focused.{log,exit}`；含9种篡改、Consumed后Item身份稳定、
  RequestChannel与workspace参数、Interrupt None/真实Turn，以及input/Preserved/缺失执行拒。
- 真实组合：Running时变模型写floor，随后新确认仍映ThroughTurn；投递输入被认领/完成
  后原receipt稳定，Interrupt仍指原attempt，原Child完成Inject通知保留不重放，Store重开
  后精确replay不改队列；源未知JSON键失败且无敏感值泄露。inspect前后全源表/DDL/version
  深比较相同。组合migration过滤33/33（含4个既有schema用例），actualexit0：
  `/tmp/ash-turn-branch-operation-combined.{log,exit}`。
- 最终完整`cargo test --workspace --locked -- --test-threads=4`：**1241通过/0失败/
  4忽略，38 targets，exit0**，收据`/tmp/ash-turn-branch-workspace.{log,exit}`。
- 全目标Clippy `--locked -- -D warnings` exit0：
  `/tmp/ash-turn-branch-clippy.{log,exit}`；保留既有ts-rs属性/nix兼容提示，不冒称依赖
  警告已修。memory/harness/coordinator三个公开示例顺序运行成功，收据
  `/tmp/ash-turn-branch-examples.{log,exit}`为0；只用确定性模型和自有临时数据。
- Cargo统一CARGO_TARGET_DIR="$PWD/target"、CARGO_BUILD_JOBS=4，实际取得完整退出码，
  未用中途日志充当全量通过。Rustfmt/diff、任务唯一性/160完成220总计/31暂缓/542历史行
  以及修改文档的本地链接/锚点检查通过。TODO整项TURN-02仍不勾选，完成数不虚增。

同步Turn契约、DESIGN/MIGRATING/COLLABORATION及唯一TODO当前边界。未操作用户数据库、
默认配置或运行服务，未动根目录并行Web/5179/8081/未知5199，无本轮浏览器/触屏/tmux/
Python新验收；未commit/merge/push。下一步仍需剩余持久关联及同一Runtime的真正在线
切换、正式迁移和读取/RPC/Web验收，不能把本段精确候选转换当成生产重构已完成。

## 37. 基础范围收窄与剩余19表关联、真实工具身份碰撞

用户确认“重型额外功能后期，先做基础重构”。唯一TODO新增当前范围：TURN-02—07，另
7项仅保本次受影响的既有行为；共享预算/终端增强/策略实验/Git协调/资源租约回收等16项
后排，原31项Workflow/Git继续暂缓。编号/复选状态不改，不把后移算完成；Bot/Goal的
既有持久关联仍须迁，不能因此漏数据。主线程负责基础数据/整合，子代理分别负责创建
记录、Bot渠道和独立审查，文件分工与Cargo锁顺序明确，未并行编辑同一文件。

### 实际补齐

- 源/目标现19张表均有对应：共享base.sql复用projects/preferences/sessions原DDL，
  workspaces.sql同样复用；不为数据搬运复制另一套Session/Project模型。原sort_order、
  全部内部/归档项目、独立工作区绑定和任意TEXT偏好（含未知key/NUL）实际存读，不用
  公开项目过滤、不从Session.project_id猜执行目录、不访问业务目录或清理资源。
- Foundation保Session.config/origin的原字符串列和typed解释，写读后完整比较，不因
  serde忽略Origin未来字段而丢数据。Copy origin是历史来源，不强绑现存Session；源已删
  仍合法。parent/root/selected Branch是真关系，导入事务defer_foreign_keys处理UUID
  顺序中子先父后及root/Branch环；新完整候选无默认环境或授权fallback。
- agent_creations保原fingerprint/来源唯一性/初始输入；Tool从原InputOrigin证明真实
  调用轮，Host核原操作与输入收据，初始输入已认领/结束不复活Pending。旧input_id=NULL
  无法证明就拒绝，哪怕能找到相同UUID也不猜；不补造已确认工具或创建状态。
- Bot八表完整保原creation_spec/config、enabled、model override、工作区（含空bot_id
  孤儿）、grants、渠道输入/委派映射、外部route快照、投递状态/次数/回执/错误/时间及
  cursor。Sending/Unknown不recover/重发，不将enabled/grants变成进程启动权；渠道删除
  后重建相同ID归另一Bot时，旧Message历史不重归新路由。
- 完整Candidate在一次独立SQLite事务写入/完整回读；Source14张非消息领域表还与目标
  真实行数逐表比较，在typed/原JSON保真之后才允许unconverted_domains=[]。该空列表
  **不等于可apply**：固定scope=turn_item_conversion_only/apply_supported=false，正式
  Runtime/消费恢复/协议切换仍未完成。无源库写入/用户库预检/在线双写/新schema版本。

### 正常生产历史的碰撞，不再当作“坏数据”拒绝

只读核对collaboration.rs确认工具创建及工具投递均用原Part UUID作为新输入Message ID，
spawn还用作child Session ID；父Tool确认后Part保持同UUID。因此上阶段“跨namespace碰撞
明确拒绝”会拒绝正常协作历史，不能长期保留为方案。

现先收集全输入身份，保持所有输入Item UUID及提交幂等身份；只有冲突输出Part按固定
UUIDv5(NAMESPACE_OID,"ash.turn_item.part/{PartId}")映射。普通来源/摘要/证据、Goal及
Creation/未知工具Invocation共用函数；预收集已知Parts/来源身份并校派生ID占用，未确认
工具无实际Item行时也不能误认另一已有身份。两种输入迭代顺序结果相同；最终Item唯一性
仍校，不复制正文、不建永久alias。原collision拒绝用例改为强断输入/输出分离且精确固定
ID，另新增派生未确认来源占用别的输出身份的拒绝用例，未通过放宽唯一性过测。

Creation在源端证明rawPart==child==initial；目标只保child==initialItem，不再错误要求
映射后Tool ID等于child。真正切Runtime时须按已有Creation source Invocation→child/input
关联重试，不能用新Tool ID重算旧UUID；新在线Item也不能继续复用工具/输入两个实体ID。
独立审查确认此修正必要且映射一致；identity查重与Bot输入owner检查改一次HashSet/
HashMap索引，避免整库迁移反复全表扫描，不宣称真实规模性能benchmark已通过。

### 实际验证与中间问题

新增20项：Bot纯转换5+物理snapshot1，Creation转换5+snapshot1，真实Store组合7
（基础3/Bot2/Creation2），派生未确认身份冲突1；此前collision用例改正不计新增。

- 真实工具创建及参数重试、未确认Goal来源随后Tool确认/结束→close直接inspect，父Tool
  固定v5与子输入原UUID精确分离，Goal/Creation指同父轮工具；目标2Turn/3Item，源全部
  行/DDL/version深相等。Bot真实Sending/cursor及删除重绑也核全源事实不变、无平台发送。
- 基础组合覆盖sort_order、独立绑定、归档项目、NUL偏好、父后子排序、源已删Copy origin
  与原origin私有未来字段；所有私密fixture不入报告。未知legacy初始输入明确Conversion
  拒绝，原库不变。
- Bot 5/5与snapshot1/1 actualexit0：`target/bot-migration-tests.{log,exit}`和
  `target/bot-snapshot-tests.{log,exit}`；Creation5/5及snapshot1/1 actualexit0：
  `/tmp/ash-creation-converter-focused.{log,exit}`、
  `/tmp/ash-creation-snapshot-focused.{log,exit}`。初版闲置SCHEMA常量删掉，未加allow。
- migration过滤51/51 actualexit0：`/tmp/ash-turn-foundation-combined.{log,exit}`。
  目标存储22项首跑21/1：原missing_submission裸SQL fixture没有新基础Session/Branch，
  在初始化commit先触新FK，尚未命中待测UPDATE。只补显式基础fixture与延迟FK，保持
  缺submission键和非法移动强断，不改SQL保护；复验22/22 actualexit0，收据
  `/tmp/ash-turn-foundation-storage-final.{log,exit}`，初失败storage收据保留。
- 完整workspace两次均**1261通过/0失败/4忽略，38 targets，exit0**，收据
  `/tmp/ash-turn-foundation-workspace.{log,exit}`和workspace-final。第二次覆盖最终
  生产索引实现；随后Clippy指出两处Bot测试多余clone，改借用切片后相关5/5复验exit0
  `/tmp/ash-turn-foundation-bot-borrow.{log,exit}`，无生产行为改动。
- 全目标Clippy最终exit0：`/tmp/ash-turn-foundation-clippy-verified.{log,exit}`；此前
  clippy/clippy-final失败收据保留（均只该2处test clone）。保留既有ts-rs/nix依赖提示。
  memory/harness/coordinator三公开示例顺序成功：
  `/tmp/ash-turn-foundation-examples.{log,exit}`为0，只用确定性模型/自有临时数据。
- 所有Cargo使用CARGO_TARGET_DIR="$PWD/target"、CARGO_BUILD_JOBS=4，取得实际退出码。
  完整表形、FK/私有字段/路由与最后索引变更经独立只读复核无新增确定问题。Rustfmt/
  diff、任务唯一性/160完成220总计/60未完成、原31暂缓及本轮16后排、542历史映射行和
  修改文档本地链接/锚点检查保持。TURN-02—07未提前勾选。

同步DESIGN/MIGRATING/COLLABORATION/Turn契约和唯一TODO。未新开发预算、终端、策略
插件、Workflow/Git或资源回收；未改Web/生成DTO，未做本轮浏览器/触屏/tmux/Python新验收。
未碰用户数据目录、根目录并行Web、默认配置、5179/8081/未知5199或运行服务，未commit/
merge/push。下一关键路径是同一Store/Runtime真正切换及消费恢复/原身份重试/正式迁移，
然后读取/RPC/Web和旧结构删除；不能因19表候选覆盖完成声称基础重构已全部交付。

## 38. 目标SQLite真实增量事务与同引擎确认切片

这轮从“候选空库转换”前移到可执行存储边界，未继续扩展离线框架或后排产品功能。
`ash_app::turns`导出`storage::transactions`对调用者明确持有Connection的同步事务：
initialize/submit/admit/confirm/withdraw/finish及只读get_turn/get_item/items/pending。
没有新增actor、调度器、模型循环或模式开关；默认App仍Message/Part、schema27/RPC14。
这些接口不打开默认路径、不grant、不recover，也不把新事实复制成旧Message包装。

### 具体写入边界

- initialize仅显式普通root/Project与空库、版本0：目标schema与基础行/Branch同事务；
  已有表/非零版本先拒，非UTF8项目路径等基础写失败连schema一起回滚。不操作用户库。
- submit把首Item/Pending/原Branch FIFO同提交。Item和提交语义是重试键，Turn ID为首次
  分配提案；原Pending已移动消解或撤回后，精确重试返回原Item当前owner，不复活队列。
  来源/mode/reply/正文不能改，原文字图片一次保存；Inject不因此启动或更新活跃排序时间。
- admit须可信调用者明确Queued或Resume：Followup/Steer先、仅Resume才取剩余Inject；
  单次SQL候选查询不为选择队列遍历加载所有图片。复用原Pending Turn而不新造Assistant
  ID，准入时绑定固定历史parent；同Session已有Running返回Busy。模式不是进程执行许可。
- confirm核next-position CAS/同owner/顺序/终结内容/usage不倒退；Steer/Inject按实际接收
  顺序移动canonical Item，再删空Pending，不复制正文或持久化Received。移动、输出/
  BLOB、累计usage及consumed_through同事务，成功才可ACK原engine。
- admit/baseline/Stage不证明首输入消费；可信调用者显式accept_initial才记模型投影确认，
  不推断Provider接收/扣费。未确认初始输入时不允许提前接收后续输入；普通Followup仍留
  独立Pending，Runtime的promotion/Closing/reservations后续接，不能改Submission代替pin。
- withdraw仅User Pending首项，保原内容与提交，无执行usage；精确重复不增revision。
  finish记录真实结果/累计usage/原checkpoint及Branch固定End，同事务完成；精确重试
  不重复记结果。打开/重开只读，无自动恢复、补发或重新授予执行资格。
- 候选导入与增量写入共享原turn_storage的insert_item/read_item及图片BLOBcodec，没有
  第二份数据表示。确认拒无效图片/成功Tool附件、未终结Tool/Summary、Summary未来/旁支/
  跨Session覆盖；Summary只能同轮较早Item或实际祖先可见边界，partial parent不能扩大
  成整轮End。失败回滚包括此前已移动/删除Pending、已插输出和用量/checkpoint。

### 现有引擎，不是另造Runner

外部`tests/turn_engine.rs`直接使用`engine::run_with_failure`、Events和具体Committer。
测试宿主仅Stage/Change临时内存、Commit对应目标SQL后ACK原Parts；模型上下文从已存
首Item投影，不造持久Message。确定性客户端Text chunks+Usage11/4+EndTurn成功后核
provider/正文/真实用量与Finished，文件重开事实相同且不存在messages表。baseline从不
ack输入，只有客户端明确记录接纳请求后才单独确认初输入；这不声明Provider送达。

失败case在含正文Commit故意提交stale位置，真实事务拒绝并把typedConflict回原engine，
engine产出Failed；目标只保已成功ACK的前缀，无未确认回复，实际11/4 usage保到Finished，
初始消费检查点仍None。该fixture宿主只是证明同engine可用，**不是生产Runtime适配器**。

### 独立审查与实际红/绿

职责：主线程实现/整合真实事务与共享codec；子代理分别独占外部事务测试、同engine及
初始化/摘要/图片验证；独立只读审查。不并行编辑同一文件，Cargo顺序运行。

初批外部事务6/6、同engine2/2通过。审查找到三处旧行为回归，均先写用例取得真实旧红：

1. running_head错误调用writable：已准入后归档会把confirm/finish也拒绝，留下永久Running。
   修为在途仅核同Session/真实Running head；submit/admit仍检查归档。Session和Project
   归档两路均核已发生事实可确认/结束，新准入仍阻止。
2. submit只禁Assistant而漏通知mode：RequestCancelled+Followup可排队唤醒。恢复原core
   规则RequestCancelled仅Inject、AgentFinished仅Followup/Inject；非法提交无行数变化。
3. withdraw可撤Goal/Channel等非User。明确限定User+Submission；不把系统输入当用户撤回。

`/tmp/ash-turn-transaction-review-red.{log,exit}`为0通过/3失败、exit101。每用例首个
分支失败，未虚称红阶段已运行后续所有模式；修后全部分支和原6项合计9/9、exit0：
`/tmp/ash-turn-transaction-review-green.{log,exit}`。原6绿收据保留
`/tmp/ash-turn-transactions-focused.{log,exit}`。没有改旧Runtime或放宽事务断言绕过问题。

同engine2/2最终exit0、零warning：`/tmp/ash-turn-engine-focused.{log,exit}`；首轮仅
unused import删掉后实复跑。初始化/验证4/4、exit0零warning：
`/tmp/ash-turn-validation-focused.{log,exit}`，含全SQL/DDL/version深比较：非UTF8失败无表、
已有version73库完全不变、Summary同批次较早项及Finished父轮合法、未来/selfEnd拒、
无效图片/Tool附件后回滚**已移动Steer及先插正常正文**和所有用量/检查点。

独立终审确认三修闭合及Summary/图片/初始化事务边界无新增确定问题；不以review代替
测试。新增外部测试共15项（事务9、同engine2、验证4），均只用自有临时/内存SQLite与
确定性模型，不请求真实Provider或外部平台。

本轮未实现：默认Runtime接入/完整模型历史投影、Closing/Stop/promotion/崩溃恢复、
Fork/Copy/Regenerate、旧创建身份重试、Bot/Goal准入及原子报告、正式apply/备份回滚、
分层读取/RPC/Web或旧Message/Part/Delivery删除。没有据此勾TURN-02/03—07；新接口
不能被当成另一个App产品或旧新在线双写选项。契约见Turn模型第9节，下一步继续同一
Runtime的联合替换，不再以增加离线候选域代替执行切换。

### 最终完整回执

- `CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=4 cargo test --workspace --locked -- --test-threads=4`：
  **1276通过/0失败/4忽略，41 targets，exit0**；收据
  `/tmp/ash-turn-lifecycle-workspace.{log,exit}`。此前1261为第37节基线，不挪用成新结果。
- 同环境`cargo clippy --workspace --all-targets --locked -- -D warnings`：exit0，收据
  `/tmp/ash-turn-lifecycle-clippy.{log,exit}`。保留既有ts-rs属性解析/nix未来兼容提示，
  不冒称修了外部依赖。本轮没有Clippy失败后隐瞒收据。
- memory/harness/coordinator三个公开示例顺序运行exit0：
  `/tmp/ash-turn-lifecycle-examples.{log,exit}`；只确定性模型/自有临时数据。
- fmt/diff通过；唯一TODO仍160完成/220条/60未完成，原31暂缓+16后排、542历史行不变；
  修改文档本地链接/锚点核验通过。TURN-02—07继续未勾选，不让事务fixture冒充完整产品。

同步唯一TODO、DESIGN/MIGRATING、Turn契约和embedded文档说明。未对用户库执行inspect/
apply，未访问运行服务或默认配置，未触5179/8081/未知5199、根目录并行Web、默认tmux；
未commit/merge/push，未做本轮浏览器/触屏/Python新验收，不开发16项后排新增功能。

<a id="turn-cutover-acceptance"></a>

## 39. TURN-02—07 默认 App／RPC／Web 联合切换与整链验收

2026-11-17，本节接续第38节。第34—38节的候选转换／事务切片和“默认App未切换”是当时
边界；本轮已经替换默认生产路径，而非追加一个候选库、测试宿主或第二 Runtime。

### 唯一事实与执行边界

- 默认 Store 创建并打开 schema28，RPC 严格要求15、拒绝14及更早版本。Session／Branch →
  Turn → Item；输入与助手正文是消息 Item，混合文字／图片保持 Content 原序。
- 复用原 Store actor、Runtime、Scheduler、engine。首输入/Pending 同事务，原 Pending Turn
  被准入；准备、预算／payload及真实模型许可成功后明确 AcceptInput，再确认补充输入，首个
  stream 复用同一许可。基线／Stage 不假确认消费；这不是 Provider 回执。保持原 Closing
  边界，迟到报告留待后续任务，不为补预排输入多发一次模型请求。
- canonical 输入 Item 移动、空 Pending 消解、位置 CAS、消费检查点、输出／图片、provider
  及累计 usage 同事务；失败不丢输入，成功才 ACK。finish、分支固定端点和父完成报告同事务。
  归档可阻新准入但不阻在途确认，空终结通知合法，普通来源仍拒空输入。
- 真实历史按 EndOfTurn／ThroughItem 截取，再解码保留范围；不读取丢弃后缀的损坏 provider
  或图片。Summary 仅压已确认前缀，独立空 Compaction 仍是真实 Turn；Copy 清续接私有数据、
  不复制当前 Goal／grant／子树／Bot资格，保留独立历史用量与资源绑定。
- 启动只把未结束 Turn 记为 Interrupted，结束时间钳制到开始时间，不回拨 Session activity；
  不重排未知首输入、不重跑工具、不恢复执行授权。发送结果未知的 Bot 投递保持 Unknown
  边界；源码来源／Invocation 只是归因，不升级成已确认证据或权限。

### 迁移与读取

19张来源表及14张非消息领域表的原始事实仍完整校验；冻结 schema27 解码进入
`ash_core::legacy`，不在根命名空间重新导出旧持久 Message／Branch／Delivery。正常启动拒旧，
转换必须停止 Ash 和外部 SQLite 客户端，显式预检、新备份和 apply；不操作默认用户库。
官方16／21起点产生的五个精确对象DDL变体按准确文本允许，未知约束或触发器仍拒绝。
SQLite一致快照备份包含WAL，物理回读、FK／integrity、fsync和同目录原子发布；受控临时文件
核验inode和路径身份，不声称对任意有权限的本地攻击者提供完整沙箱。

公开读取改为 Turn 概要 → 最多50个有界 Item 概览 → 单项详情（8MiB）；历史上限20，首屏
必要消息正文与概览各有明确预算。图片BLOB、provider、工具私有全文不进入概览；全文仅按需
读。SQL批量统计与活动内存统计同口径，成功 edit/write 文件按固定workspace及词法路径去重，
缺资源时明确未知。部分前缀使用 Loaded，不伪装完整总数。

Debug all 模式显式读取同 Session 的持久事实（包括不可达旧分支），branch 模式严格遵守
ThroughItem 和队列边界，不授予执行权、不改变所选分支。scope统计独立于canonical事实，
避免主页面部分统计覆盖Debug完整范围。私有 `rowid_ordered` 仅证明导航顺序；已证明连续段
走索引有限seek，旧排队导致的非单调或脱链分支走精确慢路，最坏 O(path)，不偷换插入顺序。
30→430层与400个sibling／ANALYZE的定向 VM 回归通过；缺列／索引的schema28重开已验证。

### 删除与回归保持

删除旧在线 `context.rs`、`copy.rs`、`storage/messages.rs` 及其 edit／overview／process 子模块；
旧过程、消息详情及工具输入／结果RPC不留兼容别名。模型内部 `ModelItem`、临时 Part 和执行局部
MessageId 不成为第二持久层。Web 删除旧消息／工具详情缓存，使用唯一 Turn／Item 投影、共享
详情需求和 UTF-16 gap 回读，连续非正文过程仍是视觉投影而非持久实体。

旧84个测试函数逐项留[来源与目标映射](turn-regression-map.md)，不把旧SQL表名或客户端Part操作
改名假装原样通过；对仍有意义的行为补真实事务、IO、时钟、确认不可变、分支组合及删除用例。
原手动性能测试保持同名 ignored，并额外显式运行：1MiB图片、1001共享完成轮、2000空Fork及
1000 sibling，历史facts全等、图片未复制，查询／行／fullscan前后为4004／3004／0。
`/tmp/ash-turn-cutover-path-performance-retry.{log,exit}` 为1通过／exit0，debug构建耗时188.76秒，
不是release性能承诺。未删除或新增ignore换绿；默认workspace仍4个原有／迁移保留的忽略项。

### 实际验证收据

- `CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=4 cargo test --workspace --locked -- --test-threads=1`：
  **1283通过／0失败／4忽略，41 targets，exit0**，
  `/tmp/ash-turn-cutover-workspace-serial.{log,exit}`。包括App、三协议适配器、CLI真实子进程、
  Bot／Goal／协作／MCP／工作区、16→28完整迁移、24/25来源迁移和三个真实崩溃窗口。
- 同环境 `cargo clippy --workspace --all-targets --locked -- -D warnings`：exit0，
  `/tmp/ash-turn-cutover-clippy-serial.{log,exit}`。ts-rs属性解析和nix未来兼容依赖提示仍在，
  不冒称外部依赖零提示。此前8处Clippy失败和修复日志分别保留，不覆盖成通过。
- 最终正式协议生成：`/tmp/ash-turn-cutover-export-final.{log,exit}` exit0；没有手改生成TS。
  memory／harness／coordinator三个公开示例实跑exit0：
  `/tmp/ash-turn-cutover-examples-final.{log,exit}`。
- 最终 Web typecheck 317文件0错误；Vitest **49文件445项**和Node **51项**通过；代码lint／
  stylelint零错误警告、build通过。收据 `/tmp/ash-turn-cutover-web-final.exit`=0及对应
  `web-{typecheck,tests,lint,build}-final.log`。build常规大chunk提示不当作优化已完成。
- `cargo fmt --all -- --check`、`git diff --check` 及修改文档的本地链接检查通过。

此前并行whole运行保留两项5秒测试超时的失败收据：
`/tmp/ash-turn-cutover-workspace-complete.log`。逐项以原期限实跑分别0.17秒、3.14秒通过，
随后采用串行全workspace验证，**没有延长期限、跳过测试或降低断言**。本节仅使用最终exit0
作为整体验收，不把早先生产编译、候选转换或部分测试通过挪作最终结果。

### 真实浏览器与弱网

仅运行自己的临时SQLite＋确定性模型fixture，127.0.0.1动态端口；结束后停止所有自有fixture。
真实v15握手拒14／13／0且拒绝后仍无业务权限，15成功。完整前端没有伪造RPC事实：

- `/tmp/ash-turn-v15-browser-full.log`：36轮正文历史自动补页、新输入实时出现、UTF-16文字
  节点／选区、取消、120次真实read、18行／54dvh过程限高、覆盖滚动条、上滚暂停、完成收起、
  primary→board preview→primary详情租约释放、精确ThroughItem分支及390px窄屏通过。
- `/tmp/ash-turn-v15-browser-prefix-final.log`：真实before页合并改变过程组首Item，原节点无
  移除、选区anchor／focus和偏移不变，视口位置34.80→34.45px，滚动补偿0→1745。
- `web/turn-debug.test.js` 在最终v15嵌入产物上通过：完整148项／当前前缀1项，统计分别
  120 Complete／0 Loaded，按需详情、索引／Item补页、选区焦点、延迟原始页面的scope切换，
  主正文节点均保持；没有额外send／selectBranch、pageerror或console error。
  截图在 `/tmp/ash-turn-v15-ui-review/` 与 `/tmp/ash-turn-debug-{items,branch}.png`，不入仓库。

原连接新Turn漏显示、Debug统计被部分范围覆盖两处真实浏览器问题均先复现，再由共同状态
投影根因修复并复测；不用重载或静态截图掩盖。明确未验证真实触屏设备和group split独立场景；
同页双pane不存在生产入口，不用两个浏览器页面冒充共享JS租约验证，相关引用计数有单元测试。

`read_profile` 仅自有临时数据、真实WebSocket和TCP按字节限速：400Turn×4工具，参数512→8192
字节时 snapshot **24876**、history **23580**、items **1856**字节不变，单项详情7698→15378。
32KiB/s下40Turn的snapshot约833ms、history740ms、items61ms、detail477ms，均成功；日志
`/tmp/ash-turn-cutover-profile-{small,large,slow}.{log,exit}`。这些是debug fixture的边界／
弱网测量，非真实Provider成本、缓存效果或release性能承诺。只合成seed标明零usage，不拿它
补生产真实用量；请求流测试仍校验实际报告的usage。

唯一TODO为 **166完成／220唯一任务／54未完成**，542历史映射行和原31暂缓＋16后排不变；
只勾本次TURN-02—07，不把相关ENV／COMPAT／CHECK专项或暂缓功能算完成。未访问用户数据库、
默认配置、运行服务、5179／8081／未知5199或默认tmux，未commit／merge／push。

<a id="diagnostics-increment"></a>

## 40. COMPAT-07 增量：结构化身份与日志内容边界（整项仍未关闭）

在已验收的schema28／RPC15路径上增加诊断，不新增持久事实、Runtime、队列、恢复或授权。
Runtime成功路径在Store返回后记录排队、准入、输入接收、确认及结束；确认条目逐项记录ItemId，
不把任意长ID数组写入单条日志。引擎的execution_id／part_id保留临时身份，默认App分别映射
TurnId／ItemId的同UUID；嵌入宿主不被迫使用持久Turn。补充输入从Pending转入运行Turn时，
沿同一ItemId关联排队与确认，不能把原Pending Turn误作最终执行身份。

模型准备／准入拒绝、容量等待、实际适配器调用、重试退避和工具调用分开；尝试编号是当前
执行内的调用计数，不证明供应商接收或收费。模型返回固定分类stopped／truncated／cancelled／
failed，不把取消或截断写成成功。Store确认失败只记录acknowledged=false，不从错误variant
推断提交没有发生；日志不是恢复事实源，缺日志也不能证明无外部效果。

独立只读审查发现并修复：SSE解码失败直接格式化供应商错误正文；工具ID／名称、未知stop
reason及Responses输出type／name被当作结构日志但仍可携带任意内容。改为固定类别、计数和
字节数，返回错误、事件、真实usage不变。App详情投影错误日志只带类型化身份，不格式化
可能包含私有内容的错误。CLI的--log默认从全局debug收窄到Ash模块debug、依赖error，
防止已识别的rmcp debug畸形帧原文进入默认诊断；显式RUST_LOG仍优先。

**边界**：显式依赖日志和嵌入宿主subscriber不由本补丁脱敏；默认依赖error也不是通用安全
保证。现有进程内agent_wait仅补开始／正常解除结构日志，未专项覆盖等待取消／超时、确认
结果未知／回复丢失故障及所有业务关联；不据此关闭COMPAT-07，不增加未来Workflow字段。
所有测试只用自有临时SQLite、确定性模型和动态端口，不操作用户服务／配置／数据库。

### 实际验证与清理

- 最终 `CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=4 cargo test --workspace --locked -- --test-threads=1`：
  **1286通过／0失败／4原有忽略，42 targets，exit0**，收据
  `/tmp/ash-diagnostics-workspace-final.{log,exit}`。新增Runtime、协议日志、CLI默认过滤器三项
  回归均通过；没有删除测试、增加ignore或放宽期限换绿。
- Runtime回归实际覆盖限流重试、成功及失败完成、成功工具及输出效果校验失败、同一输入重放，
  Inject从原Pending迁入运行Turn并消解空Pending；精确断言session／turn／item关联和工具
  failed字段、模型返回分类，不以日志替代持久事实检查。请求、输出、参数、错误含私密标记，
  确认这些标记未进入捕获的诊断。协议回归另核对上游错误、任意工具ID／名称、停止原因与
  Responses output字段不进入日志，同时原错误、模型事件和usage返回不变。
- 全目标 `cargo clippy --workspace --all-targets --locked -- -D warnings`：exit0，
  `/tmp/ash-diagnostics-clippy-final.{log,exit}`。既有ts-rs属性解析与nix未来兼容提示仍在，
  不冒称外部依赖零提示。
- 最终轮相关8个源码文件冻结校验全部一致：`/tmp/ash-diagnostics-source{.sha256,-check.log}`。
  首轮完整验证也为1286通过／0失败／4忽略，但最终验收以上述final收据为准；早期CLI过滤器
  测试缺少tracing测试依赖的编译失败仍留在`/tmp/ash-diagnostics-protocol.log`，补声明后复验。
- `cargo fmt --all -- --check`、`git diff --check`及修改文档的本地链接检查通过；没有Web样式、
  协议生成物、数据库schema或RPC版本变更，不把Rust回归冒称浏览器／真实触屏验证。

用户明确要求释放空间后，仅删除本工作树未跟踪、可再生成的`target/debug/incremental`：
清理前确认没有本工作树编译器写入，测试可执行文件和收据保留，运行中的完整验证未受影响。
初次释放约56GiB，最终验证重建的约7.1GiB增量缓存也在验证结束后清理；target约119→64GiB，
文件系统可用空间约700MiB→54GiB。没有运行git clean／reset或清理其它工作树、用户数据。

当时唯一TODO为166／220完成、54未完成，COMPAT-07整项和原暂缓范围不变；未commit／merge／push。

<a id="resource-wait-increment"></a>

## 41. 剩余待办恢复实施：MCP目录身份与进程内等待诊断

用户明确允许剩余事项在不过度防御的前提下继续实施：原Workflow／Git／RESULT31项及16项后排
能力不再整体冻结，按真实用例和依赖分批推进。实施许可不等于交付，不授权本会话commit／
push／PR／merge或操作用户服务、数据库与默认配置；Gemini独立协议整合不在本批范围。

### 已有Project的MCP缓存身份

原连接键只有目录路径与完整配置。真实stdio回归先复现：旧执行仍持有MCP进程时，将工作目录
移到previous、在相同路径创建新目录，新请求仍复用旧进程并读到original而非replacement。
现在键为目录路径＋实际目录身份＋完整配置，仍沿用单键Mutex合并初始化、Weak引用与prune／
clear，不新建资源注册表或文件监听。顺序替换后新调用方使用新目录进程，旧调用方仍可使用
原进程；普通文件编辑不导致重连。

初版用只读目录句柄，独立审查发现额外read权限要求。以非root UID1000、0111目录实际复现
PermissionDenied后修复：Unix只读取metadata的dev／ino，不打开／冻结目录或保留目录FD。
空MCP配置及真实stdio首次连接均在仅搜索权限目录下测试；non-Unix沿same-file原生句柄，
其权限与运行行为本批未实测，不冒称跨平台修复。该依赖已有锁定包，不引入新下载版本。

目录身份只是复用提示，不是沙箱、持久仓库身份或文件系统事务；未解决恰在进程启动时并发
替换的原子绑定，不让已运行执行自动迁移目录，Git受管资源及仓库代际仍待实现。ENV-07继续
未勾，不靠增加任意重试、重复校验或猜测版本来掩盖缺失契约。

### 现有等待诊断

host／tool等待开始与解除使用固定分类，host沿wait_id／来源Session／Item关联，tool沿
execution_id／part_id关联。host取消复用原CancelWait路径，在等待模块记录后移除原等待；
不新增状态、Drop守卫、持久等待或事件总线。HostWait::log和提前构造对象减少重复参数。
工具回复通道关闭只记caller_gone，不猜是取消还是超时；shutdown直接清理的等待不保证
另有解除日志。公开宿主API回归覆盖无目标、真实超时、取消、延迟目标就绪与私密标记不入日志。

COMPAT-07仍未关闭：tool等待的完整动态日志矩阵、shutdown、未知提交结果与所有业务关联
尚需对应专项，不从host回归推出其余路径已验收。

### 验证收据

- 目录替换首次红收据：`/tmp/ash-environment-cache-red.{log,exit}`，exit101，确实读到旧内容。
- 初版目录身份绿收据：`/tmp/ash-environment-cache-green.{log,exit}`，4／4，exit0；仅说明初版
  顺序替换与原缓存测试通过，不能覆盖随后发现的目录权限回归。
- 权限红收据：`/tmp/ash-environment-permissions-red.{log,exit}`，exit101，非root的0111目录。
- `/tmp/ash-environment-focused.{log,exit}`：wait_diagnostics1项、workspace_mcp3项、
  workspace_refresh2项通过；AGENTS整批旧工具阻止与Skills边界回归均实跑，不以静态检查代替。
- 最终 `CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=4 cargo test --workspace --locked -- --test-threads=1`：
  **1289通过／0失败／4原有忽略，43 targets，exit0**，
  `/tmp/ash-resource-wait-workspace.{log,exit}`。最终目录权限、真实stdio替换和公开host等待
  回归均通过；没有删除测试、增加ignore或放宽期限换绿。
- 同环境全目标 `cargo clippy --workspace --all-targets --locked -- -D warnings`：exit0，
  `/tmp/ash-resource-wait-clippy.{log,exit}`。ts-rs属性解析及nix未来兼容提示仍在，未掩盖依赖提示。
- 最终冻结的6个源码／manifest校验全部一致：`/tmp/ash-resource-wait-source{.sha256,-check.log}`。
  `cargo fmt --all -- --check`、`git diff --check`及修改文档本地链接检查通过；无Web样式、
  RPC／schema变更，不冒认新浏览器或non-Unix验证。

唯一TODO仍为166／220完成、54未完成：当前是已实现范围内的具体修复与诊断增量，不把ENV-07／
COMPAT-07整项或其余许可启动的任务提前勾选。没有清理其它工作树或访问用户数据库／配置／
运行服务，未commit／merge／push。
