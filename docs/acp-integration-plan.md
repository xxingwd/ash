# ACP 首轮接入与 Runtime 统一计划（D11）

状态：实施计划，未交付。面向 Ash 作为 ACP Client；不是把 Ash Web RPC 换成 ACP。

## 1. 交付范围

- 新建普通根会话时可选 **Ash 原生、Claude Code、Codex**。外部两个均通过 ACP stdio 接入；优先用官方 Rust SDK 和已验证的适配器版本，首选稳定 v1。若实测稳定版缺能力，单独记录具体版本、差异和发布门槛，不静默依赖 v2 Preview。
- 两个外部引擎都必须通过：文本多轮、流式正文和工具状态、当前 Turn 的取消、排队下一轮、Ash 和 Agent 进程重启后接回**同一个外部上下文**。附件按有效能力开放。浏览器照常分页和按需读详情，不直接连接外部进程。
- 第一条开发切片用受控假 Agent 和只读真实 smoke，审批请求明确拒绝。面向用户交付最小逐次允许／拒绝，必须绑定有权操作该会话的宿主身份；现有部署若做不到该授权，不开放 Web 批准。可选的 `fs`／`terminal` 客户端执行能力先不声明，外部进程自身权限另行限制。
- 外部首版只支持单分支和 `Followup`。不开放 `Steer`、`Inject`、`Promote`、Fork／Edit／Regenerate、会话 Copy 为可执行上下文、本地手动压缩、Bot、Ash 协作树和 Goal 自动续跑。不承诺重新挂上崩溃前的在途工具，也不自动导入外部既有会话。原生能力不降级。

参考：[ACP v1 会话](https://agentclientprotocol.com/protocol/v1/session-setup.md)、[ACP v1 Prompt Turn](https://agentclientprotocol.com/protocol/v1/prompt-turn.md)、[Rust SDK](https://agentclientprotocol.com/libraries/rust.md)。候选版本是 [`@agentclientprotocol/claude-agent-acp` 0.112.0](https://github.com/agentclientprotocol/claude-agent-acp/blob/aa93ed06c1b0d54642727b9ab23b94f953c49cca/src/v1/acp-agent.ts#L1933-L1982) 和 [`@agentclientprotocol/codex-acp` 2.12.0](https://github.com/agentclientprotocol/codex-acp/blob/2a627def45e1d228cdb7fd9a7cd454ac81281e6f/src/CodexAcpServer.ts#L885-L921)：v1 源码均声明 `load`、`resume` 和 `close`，尚未实跑。借鉴 [Orca 的持久会话记录](https://github.com/stablyai/orca/blob/9850eff4026a09d4554962e817e3464557c3fd3e/src/shared/agent-session/lifecycle/agent-session-record.ts#L108)，不照搬它的 provider 链、第二份 journal 或各厂私有接入。

## 2. 统一的是宿主生命周期，不是执行循环

仓库现状（行号会变，以符号为准）：

- [`Runtime::dispatch`](../crates/ash-app/src/runtime.rs#L1727) 检查准入和 workspace，**在领取前解析模型**，再调用 `claim_authorized`。这一步也要分路径：仅 Native 解析原生模型；ACP 检查配置、支持状态和恢复阻断，不在 Runtime 循环内等待外部 I/O。
- [`Runtime::start`](../crates/ash-app/src/runtime.rs#L1813) 目前准备本地上下文并启动 `engine::run`；`JoinSet` 和 `completed` 目前拿的是 `engine::ExecutionOutcome`。这里是最小执行切口。
- 本地 [`EngineEvent`](../crates/ash-agent/src/engine.rs#L74) 包含 `Inbox`、`Inspect`、`Stage`、`Commit` 等 Runner 与宿主的握手。[`confirm_in` / `finish_in`](../crates/ash-app/src/storage/transactions.rs#L707) 已有事务内原语，不应为 ACP 另建 Store 或活动账本。

```text
Web / CLI → App → Runtime（准入、领取、任务身份、取消、事务、发布）
                    ├─ Native → 现有 Runner（模型、工具、inbox、上下文）
                    └─ ACP    → 适配器（进程、外部会话、prompt、反向请求）
                       ↓ 两路都回到 Runtime：有界预览、提交确认、整轮结果
                         Store → 现有 Turn / Item → Web 的快照、增量和分页
```

### 首轮最小接口（示意，不是公开 API）

| 边界 | 归属与约束 |
| --- | --- |
| 领取后启动 | `ash-app` 私有枚举分派到 `Native` 或 `Acp`。共用本轮身份（Session／Branch／Turn）、固定 workspace 和取消信号；只有需要的一侧才持有模型上下文、prompt 或外部会话绑定。不提前引入公共 `Backend` trait 或插件注册框架。 |
| 预览 | 两路走同一个 Runtime 临时输出和 `ItemId` 路径。ACP 投影在适配器内折叠分片、按工具 ID 打补丁；进入 Runtime 的事件绑定本轮身份及连接代次。预览可撤销，慢观察者与 Web 断线不应卡住执行。 |
| 确认 | 共享 Store 的 Item／Turn 事务和确认后的发布；**不共享“远端已经接收”的推断**。Native 保留原 `AcceptInput`／Inbox／Committer 的确认顺序；ACP 不伪造 `EngineEvent::AcceptInput` 或 `Received`，只提交由外部证据支持的内容。 |
| 收尾 | App 私有整轮结果让两个任务回到同一套 `completed`／Store 收尾。正常、已确认取消、准备失败、中断/结果未知分开；外部失败不能走原生模型重试。Native 的 `MessageResult` 在适配处转换，`ModelClient`、`Harness`、嵌入 API 不重写。 |

纯 ACP 线协议／类型转换放 `ash-protocol` 的独立模块；外部进程与会话调度、绑定读写、Turn 投影及权限归 `ash-app`，Web 只暴露产品 DTO。先做一次 Native-only 的等价提取并跑原生回归；由 ACP 的真实调用约束决定哪些预览/提交逻辑值得进一步合并。不把 `EngineEvent` 整套提升成通用接口。

## 3. 持久化、恢复和权限

### 两种身份

1. **Session 配置**：把现有 `AgentConfig` 包进带标签的 Native 分支；ACP 分支持久化服务端的稳定 `engine_id`（指向具体适配器及账号/状态目录的运行配置），复用现有 workspace 绑定。旧会话迁移为 Native，默认引擎变更不改旧会话；替换账号、状态目录或同 ID 指向不同 Agent 不能静默复用外部 ID。只存配置引用，不存密钥、完整环境变量、启动 PID。创建收据要比较原始引擎选择，同 SessionId 换引擎是冲突；成功的同请求重试不能因引擎后来离线而失败。现有 [`same_creation`](../crates/ash-app/src/storage/workspaces.rs#L47) 比较当前配置，新 ACP 创建须在运行配置校验或启动外部进程前按原始选择解决重放，不能把可变配置当作原始收据。
2. **外部绑定**：私有 `acp_session_bindings`，按 Ash SessionId 关联 opaque 外部 `sessionId`；配置选定但绑定尚未建立时才允许 `session/new`。首版单分支；未来分叉另设计 Branch 对应的独立外部上下文。一般的 Web 快照不暴露外部 ID。若 `new` 已在外部成功但 Ash 未收到/未保存 ID，可能留下孤立的外部空会话；因为尚未发 prompt，不能推断有一轮执行，也不需要自动发现并收养它。反过来，Ash 已保存 ID 也不表示对端已经落盘：[Claude](https://github.com/agentclientprotocol/claude-agent-acp/blob/aa93ed06c1b0d54642727b9ab23b94f953c49cca/src/v1/acp-agent.ts#L3126-L3159) 和 [Codex](https://github.com/agentclientprotocol/codex-acp/blob/2a627def45e1d228cdb7fd9a7cd454ac81281e6f/src/CodexAcpClient.ts#L658-L709) 都可能在首个 prompt 前尚无冷启动可恢复上下文。两者都要验收此断点；恢复失败时报告不可用，不自动换 ID。

### 发送、确认和恢复时序

```text
持久入队 → Runtime 领取 → new / 恢复同一外部会话 → 绑定已落库
    → 记录本 Turn 可能对外发送（先落库，再写 prompt） → 临时输出
    → 收到可判定终态 → 事务确认可保存的输出、Turn 结果和解除发送标记
```

- `session/send` 仍只证明 Ash 入队。ACP v1 写出 prompt 不等于已消费；成功的非取消终态可为这轮处理提供证据，不表示 Agent 承诺留存历史。仅收到 `cancelled` 或通信错误不推定输入已消费。首版对 ACP 用有界预览和终态确认：终态确认批次写入可保存的 Item、可证明的输入确认和执行结果；无终态时只保留此前已确认事实，不伪造成功工具结果。优先在同一 Store 事务复用 `confirm_in`、`finish_in` 及既有终态副作用；不能先发布 confirmed 再赌终态写入成功。
- 发送标记只记录**精确 Turn 可能已经跨边界**，不是第二份执行日志。可在绑定行放一个待判定 `TurnId`；与当前 Running Turn 校验后写入，并在已知终态的事务中清除。写前断线、写后未回包、回包后提交失败区分：前者若没有标记可确认未发送；后两者标记仍在时按结果未知处理。发生在标记之后、真实发送之前的崩溃宁可保守判未知，不能猜“没发”。
- 正常结束后重启：启动不主动补发、不据 `Active` 恢复调度。首次用户显式继续时，按绑定恢复：优先用已验证能保留上下文的 `resume`；仅支持 `load` 时把全量回放隔离在恢复阶段。已有本地历史不重复添加；首版不把回放自动混进当前 Turn、不用回放缺失推断未执行，不承诺补齐断线间的远端内容。
- 进程在 prompt 在途时断开：用现有 `Interrupted` 终态保留本地事实，并投影明确的“外部结果未知／需处理”状态。未判定标记必须阻止后续 prompt（包括旧队列、普通 Resume 和新输入绕过）；读取和撤回未领取输入仍可用。确认恢复或经明确的新会话操作才继续，不能把 reconnect、抓取到历史或启动成功当成验证。首版若无法证明原执行已结束并与上下文对齐，旧会话保持可读，用户显式新建才能继续；不做自动重跑、拼接或伪造 exactly-once。外部 ID 不存在、引擎未安装、账号不匹配则分别报告，保存本地历史和绑定。
- 正常关闭沿用 Runtime 的停止屏障：先停准入，再按宿主关闭策略完成或取消当前轮；`session/cancel` 不是回执。取消时给待审批请求返回 `cancelled`，等待对应 prompt 的终态，排空已归属的更新并提交，再释放资源；通信不可用时撤销本地待审批。取消超时可清理受管进程，但杀进程不证明外部副作用未发生；终态未知仍走上述阻断。用 Turn 与连接代次拒绝已经结束的任务、旧连接和恢复回放污染后续轮次；不得将同一连接的无法归属消息盲投当前 Turn，下一轮也不得与上一轮的取消/收尾重叠。
- 协议帧、累积正文、审批和进程并发均有上限；对过量输出明确中断或按既有预算标为截断，不静默掉确认事实。ACP 的会话累计/上下文用量不是 Ash 的单轮 token 数；未知不展示为“真实 0”，不能伪造工具输入、成功写文件数或模型计量。

### 宿主信任边界

外部进程只从服务端受信配置启动，命令与参数分离，不由浏览器传命令/凭据；stdout 为协议，stderr 仅作有界、脱敏诊断。每条审批绑定精确 Session、Turn、连接代次、请求 ID，服务端校验审批身份和动作，客户端不得传任意 option 或替 Agent 确认；重复、过期或断线响应不能作用于新请求。审批不是 Agent 沙箱，部署需要以 OS/容器权限限制进程和凭据范围。不自动接受外部 URL/路径或向本地模型注入外部回放。App/Runtime 仍拥有取消、资源清理和授权。

## 4. 实施顺序与退出条件

| 阶段 | 变更与退出条件 |
| --- | --- |
| **0. 能力实测** | 用隔离 workspace、临时 Ash 数据目录和测试账号，为 Claude、Codex 各记录命令、适配器版本、ACP 协议版本、认证、稳定能力、`load`/`resume` 选择、进程退出行为；直接通过 SDK 用小 fixture 验证重启续聊，不把 README 能力当通过。至少一个实现没有通过时是发布阻断，不静默宣称另一种恢复语义。 |
| **1. Native-only 提取** | `ash-app` 中分离整轮启动与原生准备、把任务结果接到 App 收尾；不变更 SQLite、Web 和用户行为。沿现有 Turn、队列、事务、取消、compaction/Goal 回归，确保原生拒绝提交时不继续执行。 |
| **2. 存储与假 ACP 贯通** | 做 schema 迁移、持久化绑定与发送标记；旧配置变为 Native。以 stdio 假 Agent 从 App 跑两轮、工具通知、取消、重启、`load` 重放、连接断开和几类 crash window。测试必须从现有订阅读到同一 Turn/Item，而不是只断言解析器输出。外部引擎暂不在生产 UI 开放。 |
| **3. 两个真实引擎与权限** | 对 Claude、Codex 各验认证、两轮、外部进程与 Ash 真重启、取消和实际工具状态；通过同一个 ACP 通路，差异先用协议能力或明确的适配器配置处理。仅当实验证明通用实现不足，才在适配边界加有测试的窄兼容逻辑。完成服务端审批处理（仅测试入口即可）、错误分型和诊断脱敏。 |
| **4. Web 和上线** | 服务端新增引擎目录和绑定/可用操作投影；`session/create` 冻结引擎选择，浏览器草稿与原创建请求一起保存；已建会话只显示绑定引擎，原生才显示原生模型选择。后端先验证 `send`、分支写入、Goal/Bot/协作等入口，前端再按有效能力收起入口；做逐次审批时用既有交互控件，不为外部引擎另建聊天渲染。继续使用现有 `send` 和订阅读路径。公开契约更新 `PROTOCOL.md`、生成 TS；迁移更新 `MIGRATING.md`，保留源库备份并走隔离 v35 夹具，实施时从实际基线分配版本。稳定后记入 D11，停在这个边界，不顺带做 `ash acp`。 |

### 验收用例

- **真实双引擎**：首轮告诉 Agent 一个只存在会话中的随机标记，分别覆盖正常关闭和**已确认首轮之后**的进程崩溃，在全新 Ash 和 Agent 进程中用同一 Ash 会话发起下一轮，让它复述，核对外部 ID 未变、订阅历史无重复。不能从工作区或 prompt 重新注入标记蒙混通过。独立覆盖浏览器刷新期间不重启外部执行、恢复后下一轮仍能正常取消。
- **幂等与崩溃**：创建回执丢失后同 ID 同配置可复查，换引擎冲突；绑定落库失败时没有 prompt；发送边界、终态提交边界前后分别崩溃，重启不误发；丢失外部会话不新建，旧历史、排队事实和原生会话完整。
- **流式与取消**：同一 `toolCallId` 只产生一个 Item；无 `messageId` 的文本分块按合规顺序归并；迟到旧连接事件、重复回复、取消与正常终态竞态不污染下一轮；重复回放不能增长本地历史；慢观察者、订阅读取、权限等待不堵 Runtime。
- **能力与权限**：客户端直调不支持的写操作也拒绝且不入队，合法 `Followup` 保持原身份；异常内容、超限帧、超时、Agent 退出、旧审批 ID 不误判成功或批准；凭据及原始环境不出现在 DTO、聊天、日志和 fixture。
- **原生和升级**：重点跑 `ash-app` 现有 `turn_engine`、`turn_transactions`、`input_races`、`crash_windows`、`observation_lifecycle`、`harness` 和 Goal/compaction 回归，另补 ACP 测试与 `ash-migrate` 旧库夹具。落地时按仓库要求跑 workspace 测试、fmt、Clippy；Web 跑类型、构建和创建重试/刷新/历史补页的真实组件测试。真实 Claude/Codex 运行单独记录，不把假 Agent 测试当兼容通过。
