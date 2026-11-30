# Ash 统一 TODO：按模块组织

更新：2026-11-17。本文是仓库唯一任务清单。**模块是主目录，实施顺序是独立视图**：先说明 Agent 有哪些稳定职责，再列 Harness／SDK 如何装配交付、Workflow 如何组织、Bot／Git／Web 如何使用。

当前行为以 [DESIGN](DESIGN.md)、[PROTOCOL](PROTOCOL.md)、[COLLABORATION](COLLABORATION.md)、[MIGRATING](MIGRATING.md) 及领域文档为准；[Agent SDK／Harness 目标规范](docs/agent-sdk-harness.md) 定义迁移目标。本文未勾选项仍待交付，既有实现保留为基线。当前已交付 DATA、MODEL、SDK／RESULT-01／02／06、OPS、FILE、ASM、POL、ENGINE-01—04、进程内 MULTI-01—05、通用 BOT-01—15（目录回收为显式离线、空目录限定），以及已有 Project 工作区 ENV-01／03—06／08／11／12、Goal 状态、有限续跑与压缩竞态 GOAL-01—10；当前使用 **schema 40／RPC 19**，TURN-01—07 已完成事实模型、默认 Store／Runtime、分层读取和 Web 的联合替换。已勾选的兼容项仅对应实际交付范围，跨层预算及 Workflow／Git 不因有限续跑或兼容勾选而成为已交付产品。实际验证与限制见[迭代记录](docs/iteration-baseline.md)。

**排期更新（2026-11-17，覆盖此前继续实施的安排）**：以下五类统一保留为**后续待办，暂不推进、暂无排期**；待用户明确重新安排后再启动，不因依赖就绪或任务未完成自动实施。

| 后续待办 | 对应范围 |
| --- | --- |
| 持久 Workflow、Git／PR 自动工作流 | FLOW-01—13、GIT-01—15、MULTI-06 的固定 Git 集成 |
| 跨执行的共享费用／预算账本 | BUDGET-01—06 |
| 版本化 Artifact 与独立验收器 | RESULT-03—05；Goal 完成主张仍不等于验证通过 |
| 完整受管 Git worktree 生命周期与自动资源回收 | ENV-02／07／09／10 尚未交付的受管资源部分；保留已有 Project／MCP 修复与显式离线空目录回收 |
| Gemini 原生协议整合 | 保留 `.worktrees/gemini-protocol` 的现有实现，后续独立安排；BASE-08 的已完成状态仅表示去向已记录 |

上述任务保留原编号、未勾选状态及已有实现，不回退已交付能力、不删除工作树。历史迭代中的继续实施记录仅表示当时安排，以本次排期为准。未包含的事项按实际需求和原授权处理，不以清空清单为目标，也不授权 commit／push／PR／merge 或操作用户服务、配置和数据库。

**当前实施范围**：TURN-01—07 已完成；已有目录的 MCP 缓存身份与进程内等待诊断增量已交付，ENV-07／COMPAT-07 整项仍未关闭。当前优先现有功能测试、问题修复与必要验收，不继续扩展上述五类待办。现有 usage／授权／取消／路径／恢复保证不降低；真实触屏与外部平台能力只有实际具备环境并验证后才算完成。

原任务编号保留以便追踪；SDK／ASM／POL 等前缀是任务族，不能再当作同一层级的架构模块。每条复选任务只在一个主归属出现，跨模块依赖通过引用表达。模块划分不预定 crate、trait 或独立模型调用数量。

**模型收敛（已交付）**：[TURN-01—07](#turn-model) 已将默认 App 收敛为 Session／Branch → Turn → Item，复用原 Store actor、Runtime、Scheduler 和 engine。输入与助手正文使用消息 Item；原输入同事务移动，统计查询时派生，过程分组仅为 UI 投影。默认新库为 schema 40，RPC 19 明确拒绝旧客户端。支持的旧库由启动流程持锁备份、迁移并校验，也可显式离线预检或应用迁移，详见[迁移指南](MIGRATING.md)。旧持久类型仅在 `ash-migrate` 的私有迁移模块解码，旧在线 Message／Part 存储及过程接口已删除。联合切换的历史验收和限制见[迭代记录第39节](docs/iteration-baseline.md#turn-cutover-acceptance)。

架构简化实施进度另见[代码简化 TODO](docs/code-simplification-todo.md)。

导航：[层次与关系](#architecture) · [核心模块](#modules) · [Harness／SDK](#assembly) · [编排能力](#orchestration) · [产品与入口](#products) · [执行顺序](#order) · [实施与验收](#acceptance) · [已完成记录](#completed) · [旧任务映射](#mapping) · [旧条目逐项对照](#legacy-items)

<a id="architecture"></a>

## 1. 层次、模块与装配关系

| 视角 | 回答的问题 | 具体内容 |
| --- | --- | --- |
| 核心机制模块 | 一次 Agent 执行由哪些能力组成 | 模型协议、循环、工具、上下文、压缩、Skills／MCP／能力选择，以及预算、结果和观察 |
| 宿主模块 | 谁拥有会话事实、执行位置和启动控制 | 会话／输入／确认、Runtime 调度、可信协作、Environment |
| Harness | 如何把所需机制与宿主能力装成可运行 Agent | 定义／Profile、模型、工具、来源、策略和资源装配；复用默认 Loop |
| SDK | 调用者如何独立使用这些能力 | 公开类型、运行／取消句柄、内存宿主、App 能力及可编译示例；是交付边界 |
| 编排能力 | 如何把多次执行组合成工作 | Workflow 步骤／等待、Goal 跨轮次推进、代码／模型动态协调 |
| 产品与入口 | 为哪种用户场景提供能力 | Bot、Git 工作流、CLI／RPC／Web；浏览器恢复、模型设置、文件／终端界面 |

调用关系：**入口选择或构造 Harness／编排 → 可信宿主接受操作 → Harness 运行 Agent Loop → Loop 使用模型、工具、上下文和压缩等机制 → 宿主确认事实 → 产品观察结果或编排决定下一步**。SDK 对外开放需要的组合，调用者无需穿过所有产品与编排层。

核心模块目录：

| 模块 | 职责 | 现有基础 | 本轮工作性质 |
| --- | --- | --- | --- |
| [K01 执行循环](#module-loop) | 一次执行内的步骤与终止 | Runner／State | 按阻碍整理控制流 |
| [K02 模型与协议](#module-model) | 准备请求、发送、流翻译、错误／usage 归一 | ModelClient／PreparedModelRequest／Protocol | 复用与计量边界 |
| [K03 工具执行](#module-tools) | 调用、批次、timeout、取消、输出 | Tool／ToolContext／ash-tools | 复用与局部清理 |
| [K04 上下文与 Prompt](#module-context) | 当前工作上下文、冻结基线、来源投影 | ModelContext／ContextRecord／Extension | 保持与开放投影 |
| [K05 压缩](#module-compaction) | 触发、范围、摘要、候选变换与收益验证 | compaction／Summary／baseline | 已实现；按需替换策略 |
| [K06 Skills／MCP／能力](#module-capabilities) | 能力选择、加载、刷新、连接与生命周期 | Capabilities／Skill／McpManager | 去产品耦合，保留 typed 契约 |
| [K07 会话、输入与确认](#module-session) | 历史记忆、队列事实、收据、持久确认 | Session／Branch／Message／Part／Store | 保持已交付保证；按 TURN 替换事实模型 |
| [K08 Runtime 调度与控制](#module-runtime) | 准入、许可、停止、预留与推进资格 | Runtime／Scheduler／ActiveExecution | 集中策略，权威不复制 |
| [K09 可信操作与协作](#module-collaboration) | 创建、投递、等待、查询、取消及权限 | collaboration／waiting／requests | 向程序开放相同能力 |
| [K10 执行环境](#module-environment) | 目录／资源绑定与生命周期 | Project.directory／PromptContext／工具 cwd | 解耦产品归属与位置 |
| [K11 预算与用量](#module-budget) | 窗口、尝试、消耗、共享限额 | Estimate／checkpoint／Usage／Semaphore | 基础已存在，共享治理按需 |
| [K12 结果与产物](#module-result) | 可判断的执行结果和版本证据 | ExecutionOutcome／MessageResult | 增加结构化结果与 Artifact |
| [K13 观察与诊断](#module-observation) | 过程输出、确认事实与查询／追踪 | EngineEvent／观察协议／tracing | 区分控制和观察，关联业务事实 |

这些是代码职责模块。压缩可以调用模型，Skills／MCP 可以贡献工具，但不因模块独立就默认新增一个 Agent、Actor 或调度器。状态所有权明确不等于必须放在一个文件；跨模块原子事务继续由宿主保证。

<a id="modules"></a>

## 2. 核心 Agent 与宿主模块

<a id="module-loop"></a>

### 2.1 K01：执行循环

**职责**：驱动单次执行的请求、响应、工具批次、输入接收和结束；调用具体机制并协调确认，不决定 Git／Bot 的业务下一步。

**状态所有者**：Runner 持有本次执行内 State；活动任务注册、排队启动与停止资格属于 K08。

**代码落点**：ash-agent/src/engine.rs 的 run／Runner／State／ValidatedTransition。

**现状与工作性质**：已有完整执行循环；只在实际修改受阻时提取职责，不预先重写默认引擎。

- [x] ENGINE-01：按真实改动需要明确 Agent Loop 的请求→响应→工具→接收→结束控制流；Runner 唯一持有执行内 State、取消与用量快照，调用各机制，不复制宿主调度、上下文或能力所有者。

**边界与验收**：一次执行可包含多次模型尝试、工具和压缩；这些不等于 Goal 轮次或 Workflow 步骤。拒绝确认后不继续请求模型。

<a id="module-model"></a>

### 2.2 K02：模型与协议

**职责**：把中立请求准备为 Provider 请求，发送并归并流，归一错误、continuation 与 usage；提供最终请求估计。

**状态所有者**：适配器持有请求／流局部状态；K01 持有执行内累积，K11 定义计量口径；产品默认模型选择在第 5 节。

**代码落点**：ash-core/src/model.rs、ash-protocol/src/{lib,anthropic,completions,responses,estimate,usage}.rs。

**现状与工作性质**：可注入 ModelClient 和 prepared request 已有；新增 Harness 复用协议，不在上层解析 Provider 私有 JSON。

- [x] ENGINE-02：准备、估计、验证和发送同一 PreparedModelRequest；重试保持错误分类、消耗和许可释放，保留 Parts 顺序、Stop 边界及 continuation。
- [x] RESULT-06：模型尝试从调用适配器起计数，立即失败也耗额度；准备／预算失败和等待许可另计并有界，网络发送／接收／计费不能由本地次数推定。

**边界与验收**：准备／估计／校验／发送针对同一请求，本地适配器调用、网络实际发送、Provider 接收与费用统计区分；即时失败也耗尝试额度。

<a id="module-tools"></a>

### 2.3 K03：工具执行

**职责**：按已确认能力执行工具批次，处理参数、timeout、取消、输出截断和运行时 typed 效果。

**状态所有者**：工具持有本次调用状态与输出；许可由 K08 发放，能力清单由 K06 管理，结果确认由 K07 承担。

**代码落点**：ash-core/src/tool.rs、ash-agent/src/engine.rs 的 execute_tool_batches／tool、ash-tools/src/。

**现状与工作性质**：工具原位执行与每批 8 项已实现；局部借用／截断清理按邻近改动需要处理。

- [x] ENGINE-03：工具保持每批 8 项及既有并发／顺序，MCP 使用真正目标的 timeout／permit；输出截断保留 UTF-8、附件和共享头尾预算。
- [x] CLEAN-01：引擎修改时将 Yield 判断改为借用，不为读取 control 克隆完整 ToolCall／ToolOutput。
- [x] CLEAN-05：工具输出修改时去除 truncated／limited_by 冗余，保留 partial_line 及完整命令输出与预览窗口两层截断语义。
- [x] CLEAN-08：ToolOutput::model_input 修改时，直接移动已拥有临时 Input 的 content，移除 iter().cloned() 的重复复制；保留消息边界与最终输出需要的快照。
- [x] CLEAN-10：write_file 修改时，将已拥有的 String 移交阻塞 IO 层，先取长度用于反馈，避免重新复制；保持取消、deadline、原子写入和权限语义。

**边界与验收**：批次并发不扩大副作用并行范围，MCP 真正目标的 timeout／permit 生效；cwd 仍是路径基准，不是安全沙箱。

<a id="module-context"></a>

### 2.4 K04：上下文与 Prompt

**职责**：维护当前模型工作上下文，准备固定／动态来源，冻结 system baseline，按确认事实应用更新和业务 Section 投影。

**状态所有者**：本次执行持有 ModelContext／Capabilities 派生状态；持久 ContextRecord／baseline 由 K07 确认；来源只拥有自己的类别或 Section。

**代码落点**：ash-core/src/context.rs、ash-agent/src/{context,prompt,instructions,extension}.rs、ash-app/src/context.rs。

**现状与工作性质**：Prompt 模块化已完成，继续作为核心能力；Goal／Workflow 的可选投影在此接入，不重做上下文管理框架。

- [x] ASM-05：配置仅在后续解析或明确刷新点生效，不改冻结 system／历史 Context，不重定向活动环境。
- [x] ASM-08：Extension 只贡献准备观察，不修改 Goal 生命周期或调度执行；新业务上下文优先用 Section(source,key)。

**边界与验收**：已确认历史不被今天的文件／renderer 重写；未观察、撤销和失败不同，普通用户标签不构成状态身份或权限。

<a id="module-compaction"></a>

### 2.5 K05：压缩

**职责**：根据预算决定触发，选择已确认覆盖范围，构造摘要请求与候选变换，验证完整上下文、收益和恢复边界。

**状态所有者**：compaction 只产生策略决策／候选；K01 驱动与取消，K02 调模型，K11 测量，K07 确认 Summary／baseline，成功后 K04 安装。

**代码落点**：ash-agent/src/compaction.rs、engine.rs 的 compact、engine/tests/{budget,handoff,manual_compaction}.rs。

**现状与工作性质**：预算、近期保护、有限摘要与回读已实现。模块是既有核心；只有替换策略和真实 Provider 实验按需求启动。

- [x] ENGINE-04：压缩分清触发、范围、生成、候选、校验、确认，保留 Summary／baseline 同确认、覆盖游标、尾部、收益、有限恢复和续接失效。
- [ ] CLEAN-07：确有摘要质量／成本问题时，用可复现任务评估真实 Provider 信息保真、缓存、费用和延迟，再决定复用前缀或其他策略；合成 fixture 不作真实质量证明。

**边界与验收**：压缩不授予续跑资格，不消费未确认输入；确认失败不安装，冻结来源不交给摘要模型改写。默认参数和历史测量见完成记录。

<a id="module-capabilities"></a>

### 2.6 K06：Skills／MCP／能力与扩展资源

**职责**：解析 Profile 的能力选择，装载／撤销 Skills 与 MCP 工具，按来源刷新执行器和上下文，管理连接及资源引用。

**状态所有者**：每次执行独立 Capabilities／已加载状态；共享连接由资源管理器持有；来源不能修改别人的贡献。

**代码落点**：ash-agent/src/{capabilities,skill,mcp,mcp_discovery,extension}.rs、ash-app/src/extensions.rs。

**现状与工作性质**：已有 typed 资源与刷新机制；ASM-06 已将产品工具词汇声明移至装配来源，中立能力层不再硬编码 Bot／协作工具名，不把 Skills、MCP 或业务控制都退化成任意插件事件。

- [x] ASM-06：将 COLLABORATION_TOOLS／bot_reply 的已知名称声明移至装配层，区分未知、合法未选、角色禁用和来源撤销，保持历史 Profile 选择行为。
- [x] ASM-07：来源只更新所属 Context／Tools，保持工具排序、已加载 Skill 与执行器刷新；历史 ToolEffect 不重放，不引入任意 JSON 效果执行器。
- [x] ASM-09：连接持有、缓存、失效和最后引用关闭清楚；不同运行不共享已加载能力或可变 ModelContext，单任务结束不误关共享资源。
- [x] CLEAN-11：技能加载相邻修改时只解析一次同名 Skill，复用同一个借用生成正文和工具清单，不为此新增 registry。

**边界与验收**：声明、选择、角色范围和执行授权分清；刷新不重放历史 ToolEffect，不误关其他运行共享连接，不静默恢复禁用能力。CLEAN-12 已按当前代码核实为同步缓存投影，见已完成记录，不再排期。

ASM-06 实证：`Extension::tool_names()` 默认空，固定词汇仅在来源已贡献工具快照时参与严格名称校验；App 自己声明七个角色工具，中立层不识别名称或特殊来源 ID。合法不可用不生成执行器、撤销后已确认 SkillLoaded 不复活工具，legacy 缺失名称仍按原规则失败。新增泛化来源 unit 先红后绿，能力层 29 项及公开 SDK 6 项通过，原 App 全目标 378 通过／2 忽略；完整 workspace 1,074 通过／2 忽略、格式与全目标 Clippy 通过。只新增有默认实现的 trait 方法，不改 schema 24／RPC v12／持久 Profile；兼容说明和范围见 [来源词汇](docs/context-updates.md#来源词汇与角色可用性)及迭代记录第 17 节。

<a id="module-session"></a>

### 2.7 K07：会话、历史记忆、输入与持久确认

**职责**：保存 Session／Branch 的 Turn 历史、canonical Item、原始提交、消费检查点、baseline 与真实用量。提升和预留仅属运行时，不复制正文或持久化第二套投递状态。

**状态所有者**：持久宿主由 Store／SQLite 拥有已确认事实；内存宿主仅在存活期确认。临时预留／活动许可属于 K08，不另建第二套消息日志。

**代码落点**：ash-app/src/{domain,storage,turn_context,read_model}.rs、storage/{transactions,turn_history,turn_reads}.rs、ash-core/src/{turn,conversation}.rs；冻结的旧事实解码为 ash-core/src/legacy.rs。

**现状与工作性质**：三种输入模式、冻结上下文和事务已实现；以下 CHECK／CLEAN 保留现有模型的验收记录与剩余缺口；新增 Turn／Item 收敛按 TURN 任务交付，不把有意改变模型伪装成局部清理。

- [x] CHECK-01：核对提升与认领／消费／撤回／Closing 的完整竞争、错误 execution、重复提升及提升后原始提交重试。
- [x] CHECK-02：核对普通／混合来源、图片、实时与 SQL 概览、历史补页和重连的一致投影与预算，不逐输入 N+1，不重复出现在队列和正文。
- [x] CHECK-03：核对三种模型适配器的 user-role、来源包装、接收顺序与历史回放；已有协议测试映射后仅补真实缺口。
- [ ] CHECK-04：真实隔离后端多客户端提升／断线／慢响应竞争，覆盖流式 receipt 的 DOM／选区／草稿／阅读锚点；真实触屏与模拟窄屏分别记录。已复现展开工具参数在断线重连、详情延迟时节点重建；须联合修复阅读范围恢复与临时项对账，不能仅固定详情缓存，见[前端对齐审查](docs/frontend-turn-review.md)。
- [x] CHECK-05：保留旧模式迁移的 queued／consumed／暂停分支／提交幂等 fixture；迁移链从当前版本推导，不重复对用户库执行历史迁移。
- [x] CHECK-06：先复现旧 todo6 提到的 branch 归属疑点：分支请求延迟时导航到另一有待确认操作的会话，再让旧请求成功／确定失败；核对 ui.pendingBranch 只按原请求和会话清理。此项尚未确认缺陷，不先扩大 actionBusy 状态机；与 DATA-13／DATA-14 共用归属回归。
- [x] CLEAN-03：确认边界修改时重审 Runtime 从 reservations 派生输入与 Store 提交的稳定重复；旧“确认后逐条查询”已不适用，不机械改返回形状。

**边界与验收**：收据与消费、Parts 与用量、Summary 与 baseline、终态与必要报告各守原子边界；队列事实不自动等于启动授权，历史操作不复制控制权。

<a id="turn-model"></a>

#### 2.7.1 TURN：轮次与内容原子收敛（已完成联合切换）

**目标**：采用 Session／Branch → 有序 Turn → 有序 Item。Turn 唯一承担执行生命周期；用户输入、当前 Agent 正文和外部消息使用带可信来源的 Message Item，文字／图片属于消息内部 Content；思考、工具、上下文与摘要保留各自强类型。首条输入与 Pending Turn 原子创建，经授权准入开始执行；followup 建下一轮，steer 加入指定活动轮，不把它们做成消息类型。

**减法约束**：不再并存同职责的 Turn 与 Assistant Message，不新增独立 Input 内容实体、通用投递框架、Turn—Item 多对多层、统计表或持久化视觉过程组。输入参数 DTO 不等于新的持久实体；内部模型上下文序列与公开 Item 职责分开。只保存不可反推的执行／内容／消费事实，概览和统计由查询生成，气泡与过程聚合由 UI 决定。

**历史里程碑（schema28／RPC15 联合切换）**：在本 worktree 既有 ASM／POL／BOT／GOAL／SDK 上替换，没有第二执行引擎、调度器、队列或旧新双写。schema28 默认 Store／Runtime、精确历史与模型投影、Turn／Item 分层读取、RPC15／Web 已联通；保留并迁移已有数据关联、用量、授予／暂停／取消及恢复边界。当时已有库必须显式停机预检、备份和迁移，未对用户数据库执行操作；未合并、提交或部署。第34—38节是此前候选与事务切片的历史阶段，当前流程以[迁移指南](MIGRATING.md)为准。

**本次重审的替换边界**（目标映射，不是新增 API 或第二份任务表）：

| 当前结构 | 目标去向 | 不可随删结构一起丢失的事实 |
| --- | --- | --- |
| Assistant／独立 Compaction Message 的执行状态 | Turn 唯一承载生命周期、结果与真实 usage | 自动压缩仍属当前执行，独立压缩与非执行保留前缀须分清 |
| 持久用户／外部输入 Message | 带可信来源与有序 Content 的 Message Item | 原提交身份、模式、FIFO 和精确重试；不是新建持久 Input 正文实体 |
| Text／Image Part | Message Item 内的 Content | 混合图文顺序、附件读取身份及旧证据引用的精确范围 |
| Reasoning／Tool／Context／Summary 等 Part | 各自强类型 Item | 冻结 baseline、响应边界、覆盖位置、私有 continuation 与确认后不可变 |
| Delivery／Received 连接输入与执行的结构 | Pending Turn 与必要消费检查点 | 已提交不等于已消费；候选内容／消费／usage 同确认，创建 Pending 不等于启动授权 |
| `conversation::Input`／内部模型 `ModelItem`／ModelContext | 入口参数与执行内模型投影 | 它们不是重复持久内容；已直接更名区分新公开 Item，不留旧名别名 |

- [x] TURN-01：明确 Turn／Item／Message／Content 最小类型与状态矩阵；执行状态只归 Turn，消息来源不等于模型 role，followup／steer／inject 是准入意图而非内容类型。列出 Message／Part／Delivery／Received 各职责替换或删除位置，区分独立压缩、自动压缩、非真实执行的历史保留前缀；具体落定 Pending 被提升／并入活动轮后的归宿、旧输入／执行 ID 分流和 Text／Image Part 合入 Content 后的精确引用映射、保留前缀的非执行形状，不以兼容别名回避这些决策；避免新增等价包装和全局机械改名。
- [x] TURN-02：将基础存储收敛为 turns／items 及附件，保留稳定身份、轮内顺序、分支历史和已确认不可变约束。Pending Turn 自身表达待执行队列，历史前驱在准入时确定；定义轮内编辑／Fork／Copy／Regenerate 的前缀和引用重映射，保留真实用量及外部效果。迁移当前 worktree 实际 schema／请求身份／来源／覆盖关系，拒绝静默丢失旧排队输入或复制执行资格。
- [x] TURN-03：复用 Runtime／progression，原子创建首条输入和 Pending Turn；steer 校验目标及 Open／Closing，在安全边界消费，持久消费检查点与候选内容／用量同事务确认，不把“已提交”当“已消费”。覆盖 FIFO、多 Pending、提升／撤回、迟到输入、取消与崩溃；普通用户可授予启动资格，Inject／进度／查询／重连不能因创建了 Pending Turn 自动唤醒，Bot／Goal 继续遵守暂停、grant、修订与原子报告规则；替换后删除重复认领／投递状态，不保留第二套队列。
- [x] TURN-04：模型上下文按接收顺序投影 Items，普通输入与 steer 使用相同输入内容类型；各 Provider 在 ash-protocol 转换 role／工具调用和结果，不要求一个 Item 对应一条 API message。保留可信来源包装、冻结 baseline、摘要覆盖、响应边界、撤销／确认及私有 continuation；同步 SDK／CLI／协作／Bot／Goal 的身份引用和幂等参数，不把模型投影再当持久消息实体。
- [x] TURN-05：查询按“Turn 概要 → 有界 Item 概览页 → 单项详情”分层，复用观察 FIFO、游标、范围需求及共享缓存；概览只含身份／顺序／状态和有界公开预览，不把当前 process 页的完整 Text／Reasoning 直接改名为概览。首屏必要正文明确预算，全文、工具参数／输出和图片按需读取，不为展示标题下载全部过程。历史 SQL 对目标页批量聚合，运行中按同口径内存计算工具调用数及成功 edit/write 的去重目标文件数；明确执行环境与目标路径的去重口径、公开资源元数据缺失时的统计范围／未知，不从输出文案猜路径或展开私有详情补数。工具／文件计数可派生，但真实 token／尝试耗时仍保存为事实；不按 token 重扫，不建持久统计表；统计与执行状态在一致边界发布，标题不使用已加载局部数量冒充总计。
- [x] TURN-06：公开 DTO／RPC 和 Web 改读 Turn／Item，首屏提供必要正文与完整概要，展开过程读取概览，点击单项读取详情；状态栏不再叠加一层过程入口。用户／AI 气泡、连续非正文聚合和开合仅为 UI 投影，整轮统计不重复贴到局部组；逐项复用根目录并行 Web 的正文主滚动、统一非正文分组、18 行／54dvh 覆盖滚动区、组内自然展开与大组窗口化契约，不回退到本 worktree 旧单一 process 窗口。内容节点身份独立于视觉分组；需求随可见／保护内容和阅读层级释放，重连及补页保留节点、选区、焦点和滚动，不传隐藏详情全文增量、不引入第二份客户端事实缓存。
- [x] TURN-07：按新模型重验 CHECK／POL／OPS／BOT／GOAL／SDK／COMPAT 实际受影响路径，覆盖提交重试／改参冲突、steer／Closing／Stop 竞争、消费失败、确认前后崩溃、分支前缀与混合图文／来源、三模型适配器 live/history、统计 SQL／内存一致、分页与断线。隔离弱网测首屏／过程／详情延迟及字节；交付时同步 DESIGN／PROTOCOL／COLLABORATION／MIGRATING、生成 DTO 和领域文档，记录删除了哪些重复实体／状态，测试后再勾选，不把旧验收当本次通过。

**TURN-01 交付范围**：[契约](docs/turn-model.md)落定 Pending／Running／Finished／未执行 Withdrawn、原始提交与提升后同事务移动 Item／消解空 Pending、独立与自动压缩、EndOfTurn／ThroughItem cursor、非执行分支前缀、精确 Content／Slice／Received 选择与未确认工具来源引用。四项真实 schema27 Store 前提回归覆盖消费／撤回重试、Preserved 定位及精确证据、空失败压缩和 Goal 来源不等于证据；内部模型类型直接改为 `ModelItem`，JSON variants 保持，无 `Item` 别名或新持久包装。最终 workspace1186通过／0失败／4忽略，全目标 Clippy通过。这只关闭类型／状态契约与必要命名准备，不关闭 TURN-02—07 或声称已完成新模型 Runtime／Web；详见迭代记录第33节。

**TURN-02 历史阶段（第37节；非当前状态）**：当前schema27的19表已接候选转换与独立SQLite原子存读，含基础Session／Project／偏好／工作区、Turn／Item／图片、Goal／Branch、host操作／创建记录和Bot八表。源／目标14张非消息领域表逐表核实际行数，且全部typed事实／原私有JSON列完整回读一致后，才返回unconverted_domains=[]；仍固定conversion-only／apply_supported=false，不改源库、不recover、不在线双写。正常工具创建／投递导致Part与输入同UUID的问题已显式处理：保输入ID，冲突输出用固定v5，普通来源／Goal／Creation统一映射，无永久alias。缺legacy初始输入无法证明则拒，不猜；Sending／Unknown不恢复或补发。首输入未知消费检查点、临时提升恢复及真正在线Store／Runtime／协议／Web切换仍未完成。[完整边界](docs/turn-model.md#8-离线转换预检已实现不提供-apply)。第34—36节保留此前分段与1241通过收据；本轮新增20项，两次完整workspace1261通过／0失败／4忽略，全目标Clippy、相关测试复验及三个公开示例通过；具体19表验证／碰撞修正与收据见第37节。生产仍schema27／RPC14，TURN-02—07不提前勾选。

**TURN-02／03 历史切片（第38节；非当前状态）**：`ash_app::turns`已实现调用者Connection上的真实增量事务（不打开默认数据目录）：空库DDL／基础行原子初始化、首输入＋Pending、明确Queued／Resume准入、位置CAS确认、原输入移动／空Pending消解、正文／BLOB／累计usage／显式消费检查点同提交、User撤回和Finished／Branch端点。复用同schema／codec，不建第二Runtime或Message包装。外部测试直接用同engine Stage／Commit，经SQL成功后ACK；baseline不假确认输入，CAS拒绝则原engine收到typed错误、未确认输出不落库。审查发现归档阻在途确认、通知非法mode可入队、非User可撤回三处，已真实旧红后修绿；Summary／图片／初始化失败均有全事务回滚验证。生产Runtime／完整上下文／Closing／Stop／恢复／协作重试／BotGoal联合替换及正式apply／分层读取／RPCWeb仍待；不得把测试宿主当默认App已切换。新增15项外部测试随完整workspace1276通过／0失败／4忽略（41 targets），全目标Clippy、fmt／diff及三个公开示例通过。验证与边界见迭代第38节和[事务契约](docs/turn-model.md#9-目标存储事务与同引擎切片已实现默认app未切换)。

**完成门槛（已按第39节验收）**：一轮只有一个执行身份，内容只有一套 Item 事实；普通输入、排队与 steer 不复制正文，消费与模型回放不遗漏／重复。统计无需详情，UI 分组不成为存储实体；现有安全及恢复边界不因删抽象而消失。TURN-01 已固化具体契约，TURN-02—04 已完成事实与执行替换，TURN-05—06 已接读取／界面，TURN-07 已完成本次受影响路径的确定性跨层验收。workspace **1283通过／0失败／4忽略**、全目标 Clippy、最终 Web **445＋51测试**、typecheck／lint／build及隔离 v15 浏览器回归均通过；原忽略性能用例另已手动跑绿。实测日志、边界和删除清单见[第39节](docs/iteration-baseline.md#turn-cutover-acceptance)。验收时原31项暂缓和16项后排、其余未勾选项不因这次替换而视为交付；当前实施授权见本文开头。没有对用户库迁移，也没有 commit／merge／push。

<a id="module-runtime"></a>

### 2.8 K08：Runtime 调度、推进与控制

**职责与所有者**：Runtime 唯一拥有本控制域的活动执行、Scheduler、许可、预留、取消、等待和停止屏障；推进策略只提出意图。持久输入事实属于 K07，协作权限操作属于 K09。

类别：先结构保持，新产品行为另交付。前置：OPS。入口：progression／request_progression、dispatch／completed／pause_session／resume 与 requests::finish_in；D05 和实际保证见 [推进策略](docs/progression.md)，规范 N08、N09、N11、N19。

- [x] POL-01：落定 D05，列清可信通道、用户输入、协作消息、完成报告、查询和恢复何时允许推进，模式与授权分别表达。
- [x] POL-02：把稳定策略判断集中为小边界，Runtime 实际授予资格；驱动不持有另一份活动 Map、Scheduler 或并发账本。
- [x] POL-03：终态与必要报告同事务，通知身份稳定；在完成事务读取父当前选定 Branch，不能预读后异步落错分支。
- [x] POL-04：保留原 request_id、投递和子任务关联原子性；普通报告 Inject、Bot 终态 Followup，进度不启动空闲协调轮次。
- [x] POL-05：区分 Bot 持久 enablement、进程启动许可和停止屏障，暂停／失败／Stop／重启暂停不由报告或查询解除。
- [x] POL-06：Closing 不重开，迟到输入按当前模式排队；失败、取消、截断、Yield 不因新通知隐式重试。
- [x] POL-07：保持 Followup／Steer／Inject、FIFO、预留、提升绑定、撤回与 Resume 的当前契约，未确认输入不因压缩或失败丢失。
- [x] POL-08：驱动提出推进意图，宿主按当前状态一致准入，观察重连／重复事件不创造授权。
- [x] POL-09：复用 Bot／输入回归，覆盖报告与 Stop、乱序请求、重启队列、删除父、分支切换及重复输入，结构提取不改默认行为。

验收：报告正确路由，停止屏障保持，新增 Goal／Workflow 接入点明确，关键事实不移到事件后补写。

实测：4 项纯规则矩阵和 3 项真实 Bot 链路新增回归，复用原报告回滚／分支／乱序请求／Stop／重启／Closing／FIFO／预留／提升／Resume／查询与幂等／删除父测试，映射见 [推进策略](docs/progression.md)。App 全目标 361 通过、2 忽略；完整 workspace 1,050 通过、2 忽略，格式／全目标 Clippy 通过。保留完成／dispatch 的原短路读取和全部原子边界，无默认行为、schema 23／RPC v12 变更；未补的用户输入竞争组合仍归 CHECK，不因策略结构验收冒领完成；该阶段尚未交付 Goal／Workflow，当前Goal状态与有限续跑见GOAL，Workflow 尚未实现，现保留为后续待办、暂不推进。

按需局部清理：

- [x] CLEAN-02：App 读模型修改时让列表复用已读 Session，消除 views→view 的重复查询；不借机新增缓存／批量框架。
- [x] CLEAN-06：dirty_messages 归属仅在有更清晰的实际实现对照后移动；覆盖确认／完成与定时刷新交错、旧消息事件、空尾部和重连快照，不按容器数量启动清理。旧 todo6 的其余小项已分别归回 CLEAN-08—CLEAN-13。

实际对照后将发布标记归ActiveExecution，与临时Parts/live_usage同生灭；Runtime只保共享首次
50ms deadline，去掉重复MessageId集合、完成时同步remove及flush反查。四项characterization
在旧/新实现分别通过，覆盖usage-only空尾部、Append→Confirm、完成撤销与终态、新观察基线/
过程页及同Session已结束旧ID隔离；首次deadline、64KiB即时刷新和确认/完成/快照屏障不变。
完整workspace1181通过/0失败/4忽略、全目标Clippy通过；仅结构收口，不冒称修迟到行为、
新增全局顺序或浏览器验收。细节见[引擎验收](docs/engine-verification.md)。

<a id="module-collaboration"></a>

### 2.9 K09：可信领域操作与多 Agent 协作

**职责与所有者**：可信领域入口拥有调用身份、关系权限、操作幂等和协作语义；Runtime 执行控制，Store 保证事务。工作流与模型是调用者，不各写一套协作内核。

类别：结构＋程序入口；OPS-01—11 已交付，当前仍限定根／直属子、同环境。公开调用、身份与保留期见 [程序协作](docs/programmatic-collaboration.md)。前置：BASE；可与 SDK 独立推进。入口：App／Runtime／collaboration／waiting／requests；规范 N08—N11。

- [x] OPS-01：定义 typed 创建、Followup／Inject 投递、查询、等待与中断输入／结果，移除领域规则对 ToolOutput JSON 的依赖。
- [x] OPS-02：落定 D04 的工具、用户／宿主、工作流身份来源与控制范围，可信身份只能由相应宿主入口构造。
- [x] OPS-03：身份、历史 provenance、展示信息与授权分开，程序不伪造 ToolContext／工具 Part，模型不自报可信权限。
- [x] OPS-04：定义操作身份、范围、保留期；同身份同参数返回原事实，改参数冲突；持久操作跨重启去重，内存操作声明存活期保证。
- [x] OPS-05：创建沿用 PartId 映射和数量限制，Session／首输入／必要 Bot request_id 关系同事务，重试不重复占名额。
- [x] OPS-06：投递保留模式、来源与原请求关联，复用子 Agent 不覆盖旧任务路由；接受结果不冒充业务完成。
- [x] OPS-07：查询保留自身／父／直属子范围，不授权启动或消费报告；工作区摘要可见不等于可控制无关 Session。
- [x] OPS-08：临时工具 wait 与工作流持久等待分开，等待不占子执行需要的普通工具／模型许可。
- [x] OPS-09：中断保留权限、停止屏障、收尾和排队输入语义，重新检查失效执行、删除目标与资源限额。
- [x] OPS-10：模型工具只做 schema／解码／可信操作／编码，公开 App 路径共用实现；保留默认根／直属子、Profile 与数量限制。
- [x] OPS-11：公开程序示例完成创建、投递、查询、等待与取消，覆盖重复请求、改参数、无关 Session、过期调用和丢回复。
- [x] OPS-12：任务依赖不扩大权限关系；若开放深层拓扑，另行设计报告、Copy、等待、取消及恢复，不混入结构提取。

验收：代码和模型通过同一组操作执行，权限与状态变更只有一份实现。

<a id="module-environment"></a>

### 2.10 K10：执行环境与工作区绑定

**职责与所有者**：环境解析／资源实现拥有目录与资源绑定；Session／任务保存可重建选择，活动执行取得稳定绑定。Project 是产品归属，Bot 范围是授权配置，Git worktree 是具体资源，三者不复制环境解析。

**后续待办，暂不推进**：ENV-02／07／09／10 的受管 Git worktree 生命周期、恢复与自动资源回收部分保留未勾选；已有 Project 工作区、MCP 修复与显式离线空目录回收保持。

类别：结构＋新增绑定。前置：ASM；可信选择接 OPS。入口：Session／Project／workspace、session_workspaces、Runtime／extensions、Prompt／工具路径。已有 Project 首版 API、D03 盘点和剩余边界见 [工作区](docs/workspaces.md)；规范 N07、N17、N20。

- [x] ENV-01：落定 D03，盘点 project_id、父子／根关系、项目快照、订阅、导航、Copy、停止、删除中的同项目假设。
- [ ] ENV-02：定义最小可重建环境／工作区引用，区分 Bot 自有、已有项目与 Git 受管资源；避免目录注册表或 project_id／cwd 双重真值。
- [x] ENV-03：解析环境到工作目录与实际资源，默认未指定仍用当前 Project.directory，默认路径变化有回归。
- [x] ENV-04：子创建采用显式工作区或父当前工作区，创建时解析固定；继承位置不等于继承全部项目范围、渠道回复或子树创建权限。
- [x] ENV-05：可信操作校验显式选择及环境存在性，工作区参与幂等参数；模型不能构造可信句柄，失效不静默换目录。
- [x] ENV-06：文件、搜索、shell、PromptContext、AGENTS、Skills、MCP cwd 使用同一解析环境；确需差异时显式声明。
- [ ] ENV-07：缓存键包含环境与实际资源版本；保留 AGENTS 既有发现范围和规则变化后整批工具不执行行为。
- [x] ENV-08：环境身份／目录在执行内稳定，资源内容可按边界刷新；父／Project 配置变化不迁移已有子或重写历史。
- [ ] ENV-09：持久化恢复所需绑定和仓库依据，重启识别目录缺失、仓库变化及 worktree 消失，再获得启动许可。
- [ ] ENV-10：定义资源引用和释放时点；运行、待验收产物或反馈仍引用时不清理，创建失败可核对已经创建的资源。
- [x] ENV-11：保留绝对／目录外路径、symlink、取消与超时，区分受管资源和用户目录，不删除用户修改或无关资源。
- [x] ENV-12：公开 API 覆盖两个环境并行、配置刷新、恢复／取消／删除与目录失效，核对工具、规则、Skills、MCP 和模型 Environment 一致（已有 Project 范围；受管资源仍归 ENV-02／07／09／10）。

验收：同一协作树支持不同执行位置，默认行为保持，Bot 和 Git 共用解析，不把工作区作为沙箱。

首版实测：新增 schema 24 的 Session→Project 资源引用，与产品归属／root 权限分开；可信 Rust 根／子可显式选择，模型 spawn 默认继承且不开放选择参数。8 项公开工作区测试及 2 项 Unix MCP／模型 spawn 测试通过，覆盖同树双环境／真实工具与规则／Skills／真实 stdio cwd、幂等／目录失效／Copy／重启／订阅／Stop／删除、阻塞线程池占满时查询仍可响应。App 全目标 372 通过、2 忽略；完整 workspace 1,061 通过、2 忽略；离线迁移 81／repair 13 通过，格式／Clippy 通过。未迁移用户库，根目录服务未动，详细见迭代记录第 15 节。

后续 ENV-12 验收补 6 项公开回归：双环境 AGENTS 整批旧工具无副作用／同名 Skills 下一正常边界刷新，真实 MCP 同目录连接旧／新快照复用与跨目录隔离，正常关闭后目录失效／修复不重放，symlink 重定向明确拒绝，以及 Stop 与迟到显式预检的准入竞争。当前公开工作区共 16 项通过，完整 workspace 1,067 通过、2 忽略，格式／全目标 Clippy 通过；本轮不改生产代码或 schema，schema 24／RPC v12 保持。恢复不是新的 crash 注入，MCP 不是执行中远端 RPC 跨刷新不断连的保证，见第 16 节记录。

**剩余边界不冒领**：ENV-02已有Project引用，但Git受管资源类型／所有权尚无实现；ENV-07已补已有目录的MCP缓存身份，仓库／受管资源代际仍待验收，ENV-09的仓库变化／受管worktree恢复、ENV-10的受管资源租约／释放亦未交付。没有Web工作区选择器或跨目录文件侧栏；这些未勾项保持原编号，不因已有Project回归通过而全部关闭。

<a id="module-budget"></a>

### 2.11 K11：预算、用量与共享资源

**现状与所有者**：请求预算与 usage 已有；Protocol 提供估计／统计，Runner 持有确认后的预算基准，Runtime 拥有共享准入。以下任务只针对新增累计治理。

**后续待办，暂不推进**：BUDGET-01—06 的跨执行共享费用／预算账本暂无排期。已有请求预算、usage、有限尝试、并发、传输及取消保证保持，不因暂缓新增治理而降低。

- [ ] BUDGET-01：落定 D09，分别定义请求窗口、传输字节、执行累计、Goal／Workflow 共享消耗和并发，选择可可靠计量的硬限额。
- [ ] BUDGET-02：共享预留／准入／结算／取消释放只有一个所有者，并发竞争不各自透支同一余额。
- [ ] BUDGET-03：按稳定尝试事实区分增量／累计，在各范围内去重；同一消耗可进入不同上层视图，但不能在单范围或累计快照中重复记账。
- [ ] BUDGET-04：保留重试、摘要、失败、中断的已报告用量；未知不是零，不以本地次数推定 Provider 接收或收费，不宣称精确费用硬上限。
- [ ] BUDGET-05：轮数／步骤尝试准入扣减明确，过期预留不计执行；额度耗尽阻止新准入，是否取消在途由策略声明。
- [ ] BUDGET-06：覆盖并发子任务、嵌套业务范围、摘要／重试、未知统计、迟到结果和取消释放；校准只用完整兼容成功观测。

<a id="module-result"></a>

### 2.12 K12：执行结果与版本化产物

**职责与所有者**：执行器报告真实结束与错误；业务领域保存 Artifact 和验收关联。业务完成不由一次正常执行终态自动决定，结果／产物不是新的调度器。

类别：新增；持久／RPC 变化显式处理。RESULT-01／02 的最小运行时结果契约随 SDK 阶段交付，不依赖后续 Artifact 或持久格式迁移；**RESULT-03—05 为后续待办，暂不推进**；恢复实施时再结合真实程序验证场景确定步骤验收和 Artifact 的最小范围。规范 N14—N17。

- [x] RESULT-01：落定 D06，运行时保留正常停止、Yield、取消、中断、截断与 typed 失败类别；随 SDK 明确公开结果和 Failed(String) 持久格式的边界，不必为保留运行时类型提前修改持久格式。
- [x] RESULT-02：保留协议／工具／预算／确认／未知外部效果的必要类别与来源，SDK 调用者及流程不用匹配展示文案；Preserved 不当真实执行成功。
- [ ] RESULT-03：区分执行结束、步骤验收、Goal 达成与流程完成，机器可判断，最终自然语言仅是材料之一。
- [ ] RESULT-04：定义最小 Artifact，关联来源步骤／执行、仓库／环境、产物身份、内容版本与读取方式，不只保存易变路径。
- [ ] RESULT-05：测试／审查绑定实际内容；有相关暂存、未暂存或未跟踪文件时 HEAD 不足，内容变化使旧证据失效。

验收：业务可判断结果和验收对象，产物有真实版本依据，错误语义不靠文案或历史状态猜测。

<a id="module-observation"></a>

### 2.13 K13：观察、事件输出与诊断

**职责**：提供临时输出、确认变化、查询与追踪，关联执行和业务身份；让调用者能观察运行和已确认事实。

**状态所有者**：事实由对应领域／K07 持有，观察层仅投影；需应答的确认控制消息与普通订阅分别表达，不能由订阅者承接调度权威。

**代码落点**：ash-agent/src/engine.rs 的 EngineEvent、ash-app/src/{observation,read_model}.rs、ash-web RPC／订阅。

**现状与工作性质**：观察与控制目前共用部分内部传输；SDK 对外应清晰区分，诊断关联按已实现能力增加。

- [ ] COMPAT-07：诊断沿用 Session／Branch／Turn／Item 及必要业务关联，区分排队、准入、尝试、确认、等待和未知效果；日志不作恢复权威，不包含凭证或无界请求。

当前诊断增量：Runtime在持久提交后记录queued／admitted／input_accepted／confirmed／finished，
引擎区分容量等待、适配器尝试、重试和工具调用；execution_id／part_id是引擎临时边界，默认App
分别与TurnId／ItemId同UUID，不恢复旧持久Message／Part。确认失败仅表示未成功应答，不证明无效果。
协议日志不格式化供应商错误、工具ID／名称、未知stop reason或output类型原文；CLI默认--log
只为Ash开启debug。现有host等待已补开始／固定解除原因和公开API回归，tool通道关闭只记
caller_gone，不猜取消或超时。显式RUST_LOG与嵌入宿主的依赖日志仍须操作者控制；未知结果
故障、全部业务关联、tool等待及shutdown清理专项未闭合，不提前关闭COMPAT-07。收据见
[诊断增量验收](docs/iteration-baseline.md#diagnostics-increment)及
[资源／等待增量验收](docs/iteration-baseline.md#resource-wait-increment)。
- [x] COMPAT-08：观察有界可取消，慢订阅不阻塞确认；重连、页面销毁不启动／恢复工作，临时撤销与确认事实分别可见。

后端补验：Observer显式终止统一在Closed前丢弃待发事件并释放额度，正常release仍可读完队列，
取消recv不丢事件。4项所有权单测与2项公开App回归验证慢观察者不取消真实在途执行/不阻确认，
重连不消费Stop后的根/子队列、不把Active Goal当授权。另有2项真实TCP/WebSocket回归：
批次订阅+已接纳压缩等待中断开TCP或关闭Web范围，生产serve完整收尾且App仍完成原执行；
新连接重读同ID事实，不重放压缩，也不启动暂停队列。浏览器真实SQLite/RPC补齐迟到订阅
响应/快照在面板释放后忽略并退订、只恢复仍挂载scope，以及两个独立客户端撤回/Stop/断线/
销毁后的事实收敛；正文节点/选区端点/草稿/阅读锚点保留，剩余输入仍queued且GoalActive无
armed。旧message-actions fixture补实际process展开与真实用户reply_to，临时尾部撤销/确认
保稳定节点回归通过。以Linux桌面Chromium范围闭合COMPAT-08；CHECK-04的完整receipt竞争/
真实触屏及其他平台继续待验，不借此声称全浏览器全绿。详见[引擎验收](docs/engine-verification.md)。

**边界与验收**：慢观察者与无人观察不阻塞确认；重连、重复事件和页面销毁不创建工作，日志不是恢复事实源。

<a id="assembly"></a>

## 3. Harness 装配与 SDK 交付

这两项横跨核心模块：Harness 决定选用和组合哪些机制，SDK 决定调用者如何获得公开能力；它们不与压缩、工具等机制按同一粒度并列，也不要求每种入口复制执行器。

### 3.1 SDK：公开可嵌入运行与内存宿主

类别：结构＋新增公开入口；SDK-01—11 已交付，运行范围见 [独立内存 SDK](docs/embedded-agent.md)，不含持久多轮或运行中输入注入。前置：BASE。入口：ash-agent 的 lib／agent／engine 及 channel／inbox；规范 N04、N06、N08、N11。

- [x] SDK-01：用公开类型列出注入模型／工具／定义／初始上下文／取消／限制→启动→观察→等待结果的最小调用。
- [x] SDK-02：从 TestReceiver 提炼内存宿主，完整处理 Stage／Commit／Inspect 和临时输出，不搬测试断言。
- [x] SDK-03：落定 D01 的初始／执行中输入形状，不支持的能力明确拒绝或不暴露，不让调用者手写应答循环。
- [x] SDK-04：分配或接受 SessionId／MessageId／PartId，不要求登记 Project、SQLite Session 或加载全局产品配置。
- [x] SDK-05：明确候选／Parts 所有权和确认顺序；内存确认只承诺进程存活，不宣传持久恢复或外部效果回滚。
- [x] SDK-06：公开可等待结果与取消，结果满足 RESULT-01／02 的最小运行时契约，示例能按类型判断失败而非匹配文案；定义丢运行句柄、丢观察者、宿主关闭的行为和资源释放。
- [x] SDK-07：区分临时输出、撤销／替换和已确认内容，观察 API 不直接承担内部控制应答。
- [x] SDK-08：输出有界，慢观察者／无人观察不阻塞确认；宿主关闭使待应答请求明确结束。
- [x] SDK-09：独立模型工具往返示例只依赖公开 API，证明无需 App／Web／SQLite，可得到工具事实、最终输出与累计用量。
- [x] SDK-10：覆盖取消模型／工具、确认失败、不再请求模型及状态不安装；和 App 确认安全网对照。
- [x] SDK-11：只抽取内存宿主与 App 间稳定重复，不先发布巨型 Host trait；独立宿主不改变 App 单数据域权威。

验收：外部 Rust 应用完成真实公开调用，调用者不理解 EngineEvent 应答细节也能运行与取消。

### 3.2 Harness：定义、资源与策略装配

前置：SDK；ASM-01—10 已交付，使用与资源／定义边界见 [Harness](docs/harness.md)。协作装配调用 K09，环境由 K10 解析。核心 Context／Capabilities 自身的行为维护在 K04／K06，此处只负责选择与组合。代码入口：Agent／Profile、harness::Resources、prepare_execution／start；规范 N02、N03、N07。

- [x] ASM-01：拆清事实读取、环境解析、模型／能力装配和启动，阻塞文件／配置读取移出 Runtime 命令分发。
- [x] ASM-02：落定 D02 的持久定义选择；保存可重建配置／版本而非闭包、连接或 dyn 对象，默认装配继续可直接使用。
- [x] ASM-03：公开受控自定义 Profile／指令／工具／扩展组合，保留默认文件工具、Instructions、Skills、MCP、Collaboration。
- [x] ASM-04：资源注入与产品配置加载分开，不因 App 启动强制加载所有可选来源，也不让独立 SDK 读取全局配置。
- [x] ASM-10：用同一 Runtime 演示两种真实装配，不复制 Runner／Scheduler；模型／工具可注入，D11 外部执行后端不接入。
- [ ] ENGINE-05：有实际消费者才开放摘要模型／提示词、触发／保留、重试或批次选择；策略不能绕过不变量，不为单一函数造插件 trait。

验收：同一宿主用两种真实工具／指令组合运行，不复制 Runner、队列、许可或提交；不同 Profile 不自动变成不同执行后端。

实测：`cargo run -p ash-app --example harness --locked` 公开双组合工具往返通过；`tests/harness.rs` 10 项通过，覆盖定义重开、严格选择、注入资源缺失、不读取损坏的未启用来源、配置精确重试／冲突、慢准备期间其他会话／查询／Stop。严格协作工具缺失的默认豁免已收窄到实际安装的 Collaboration source，定向红绿回归及全部原 App 回归通过。工作树的完整 workspace 为 1,043 通过、2 忽略，格式／Clippy 通过；schema 23／协议 v12／持久形状不变。验证全部使用新 worktree 的独立 target 和临时数据，不触碰运行中的 web 目录；详细记录见迭代基线第 13 节。ENGINE-05 仍按真实消费者需要启动，不为本次装配提前开放压缩插件。

<a id="orchestration"></a>

## 4. 编排能力

这些能力消费核心模块和公开可信操作，决定多次执行如何协同。它们不拥有第二套执行生命周期。Workflow 是持久业务过程；Goal 管理可跨轮次目标；动态协调可以由代码或模型实现，是否持久取决于使用场景。

### 4.1 FLOW：持久 Workflow／Orchestrator（后续待办，暂不推进）

**状态：FLOW-01—13 尚未交付，暂无排期，待用户明确重新安排。**从Agent→程序验证→等待→完成的顺序流程推导最小事实与恢复契约，不因依赖已交付就预建任意DAG或第二套执行内核。

类别：新增。前置：OPS、RESULT；环境按场景接 ENV，推进接 POL。先在 App 清晰领域模块实现，不先建任意 DAG crate；规范 N05、N11、N16、N20。

- [ ] FLOW-01：落定 D07，从顺序 Git 流程推导运行／步骤／尝试身份、状态、来源任务、控制范围与有限策略，不把会话树当任务依赖图。
- [ ] FLOW-02：步骤支持 Agent、直接程序操作、验证、人工／外部等待，不强迫普通程序伪装模型调用。
- [ ] FLOW-03：通过 OPS 启动并保存步骤尝试与真实执行关联，旧尝试结果不能覆盖新尝试，不复制执行权威状态。
- [ ] FLOW-04：程序步骤在 Runtime 分发外运行，取消／超时／输出预算／子进程收尾明确，结果带稳定操作及尝试身份。
- [ ] FLOW-05：步骤成功依赖对应证据，失败按有限策略修复、重试或阻塞，步骤重试不混同模型重试。
- [ ] FLOW-06：持久等待保存条件与恢复关联，区分进程内 Future／工具 wait；外部事件校验来源、去重、运行／步骤／尝试及产物版本。
- [ ] FLOW-07：接受事件、步骤结果与后续意图一致提交，实际启动通过宿主准入；暂停期间可记事实但不能解除暂停或直接启动。
- [ ] FLOW-08：Agent 终态与完成交接同事务记录，或可按已关联终态幂等补齐，覆盖终态已提交但回调未执行即崩溃。
- [ ] FLOW-09：覆盖意图已提交尚未启动、启动后回复丢失及恢复重复分发；使用稳定身份，不靠内存完成事件维持进度。
- [ ] FLOW-10：明确暂停是否取消活动步骤，终止不回滚外部效果，补偿另有授权；迟到结果不能解除终止或推进旧版本。
- [ ] FLOW-11：重启加载事实，识别等待／中断／未知结果，核对环境和外部状态后经明确恢复资格继续，不从最后一句回答猜位置。
- [ ] FLOW-12：查询／观察来自业务事实，Session／流程删除、产物保留及环境引用释放有规则，订阅断开不改业务生命周期。
- [ ] FLOW-13：持久新增事实复用 Store 工作线程／Runtime 及离线迁移，公开验证 Agent→程序验证→等待→重复／迟到事件→完成和等待重启。

验收：恢复后能解释流程停在哪里、发生过什么、凭什么继续；业务完成与实际执行交接可靠。

### 4.2 GOAL：可选目标状态与跨轮次续跑

启动条件：真实请求需要跨执行追踪目标与持续推进；固定步骤流程和普通单轮无需创建 Goal。前置：OPS、POL、必要 RESULT／ASM，规范 N18。状态服务与显式有限续跑已交付：根单个目标、共享CAS/Section/轻量完成主张，普通非Bot根按进程grant在有限轮数／无进展／时长内准入。Active不等于armed，Stop／人工输入／目标或实际分支编辑撤未来资格；重开／Copy不复制授权。首版里程碑（D08、schema27／RPC14）及可运行例子见[Goal](docs/goals.md)。GOAL-10补齐摘要前/期间目标编辑、Clear/完成、自动压缩时人工优先、无进展/失败及重开未授权组合；摘要后通用ModelRequest重观察动态来源，结构化Goal与新工具schema纳入同一候选确认，历史冻结Parts不回写。跨层BUDGET成本账本仍未交付。

- [x] GOAL-01：落定 D08 的绑定范围、数量和验收级别，定义内容／修订／进度／阻塞及活动、暂停、完成等最小生命周期。
- [x] GOAL-02：用户命令、工具、程序共用可信创建／读／编辑／暂停／恢复／阻塞／完成／清除；过期修订冲突，清除不删历史。
- [x] GOAL-03：分清状态服务、操作、续跑驱动和完成判定；状态挂载不自动调度，不先造四套插件。
- [x] GOAL-04：使用 Section 投影已确认目标和验收事实，明确准备边界；模型可见性不替代操作提交时的权限／修订检查。
- [x] GOAL-05：持久 active 与进程 armed 分开，默认重启／Fork／Copy 不复制续跑资格；恢复来自显式可信操作。
- [x] GOAL-06：在授权控制范围允许的空闲点准入，检查目标修订、后代工作、暂停／Stop 和限额；人工输入优先，不让自动轮次长期占 FIFO。
- [x] GOAL-07：丢弃过期预留不算已执行轮次；编辑／取消／旧工具批次重新校验，明确暂停或重问策略，不承诺撤销已开始外部效果。
- [x] GOAL-08：区别取消执行、暂停、清除与停止范围，限额／无进展按有限策略阻塞或等待人工，不无限注入“继续”。
- [x] GOAL-09：完成主张与验证证据分开，普通目标可采用明确轻策略；Git 绑定内容证据，独立验证器按场景选用。
- [x] GOAL-10：压缩从结构化 Goal 重投影，不强制所有普通用户约束结构化；覆盖编辑竞态、人工优先、压缩、限额、重启未授权和完成。

### 4.3 MULTI：动态代码／模型协调

启动条件：需要运行时拆解、并行和汇总，OPS 不能仅被模型工具消费。独立进程内示例无需先实现持久 FLOW。

- [x] MULTI-01：实现代码／模型协调者的拆解→并行→汇总→下一步示例，共用创建／投递／查询／等待／取消操作。
- [x] MULTI-02：返回机器可用结果与产物，相关工作复用合适子 Session，不读取其他执行私有可变上下文。
- [x] MULTI-03：显式分配环境及共享目录冲突策略、任务数／并发／预算／等待／失败传播规则，等待不耗尽子任务所需许可。
- [x] MULTI-04：保留默认根／直属子拓扑；更深层仅在真实需要时连同权限、报告、取消、Copy 与恢复一起变更。
- [x] MULTI-05：区分进程内与持久编排保证；覆盖乱序、部分失败、父暂停／停止、子取消、重复消息、迟到报告与资源释放。
- [ ] MULTI-06：和固定 Git 共用执行／压缩／确认／用量能力，动态决策不产生另一套内核或隐式扩权。

<a id="products"></a>

## 5. 产品功能与入口

本节是底座的使用场景和界面能力。Bot 组合 Harness、可信协作和工作区配置；Git 是一个具体 Workflow；Web／CLI／RPC 是入口。浏览器恢复存储与全局模型设置具有独立产品价值，不定义 Agent 核心分层。

### 5.1 BOT：通用助手与工作区产品

类别：显式产品变更。前置：MODEL、OPS、ENV、ASM、POL 的必要部分。入口：Bot 配置／存储／工具／界面。当前行为见 [Bots](docs/bots.md)。

- [x] BOT-01：定义 Bot 自有目录的稳定位置、创建与清理，取消必须挂靠业务 Project；已有历史位置不能随迁移改变。
- [x] BOT-02：配置保留名称、启停、渠道、可选模型、Skills、MCP 与额外允许项目列表；自身工作区始终可用，空列表不开放其他项目。
- [x] BOT-03：移除 Bot 完整 Profile 编辑／模板选择和复杂工具名单，内部复用装配；普通 Profile 系统保持，旧自定义配置须有显式转换规则。
- [x] BOT-04：Bot 管理入口独立于业务项目导航，无项目也能执行、回复、委派自身工作区；项目列表仅表示额外访问。
- [x] BOT-05：角色指导改为通用助手，简单请求可直接处理，不强制所有业务委派；bot_reply 和可信原请求绑定独立于项目访问。
- [x] BOT-06：spawn_agent 增加可选工作区选择，省略使用创建时默认；list_workspaces 返回可用稳定身份、名称和当前项。
- [x] BOT-07：提供按工作区查询 Agent 摘要，保持 list_agents 自身／父／直属子的默认范围，明确可见与可控的差别。
- [x] BOT-08：普通项目根默认仅当前工作区，子默认仅自身；Bot 额外项目范围不向子无条件传播；followup／send／wait／interrupt 不改变已有工作区。
- [x] BOT-09：创建、后续派任务及启动按适用边界重查范围，保存 Session／首输入／request_id 的一致性，保留根子拓扑和数量限制。
- [x] BOT-10：落定撤权时在途是否停止，至少禁止新建／后续派任务及不合资格的排队启动；保留取消已有子和收尾报告能力。
- [x] BOT-11：分别定义归档、目录失效、删除和导航隐藏；跨工作区协作树 Stop／删除仍完整，删除 Bot 不误删业务项目目录。
- [x] BOT-12：列表／详情／协作树展示工作区归属；检查跨项目快照、事件、导航、Copy 和历史，父子不必出现在同一项目快照。
- [x] BOT-13：表单复用现有组件和资源选择，订阅与配置更新保留草稿、焦点、选区和阅读位置；权限变化与普通配置刷新区分。
- [x] BOT-14：制定旧 Bot 根／子目录、Profile 自定义与模型配置的离线转换；不可转换明确提示，不静默丢弃或扩大能力。
- [x] BOT-15：覆盖无项目、默认继承、显式允许／拒绝、父配置变化、创建重试冲突、原请求路由、撤权竞态、恢复、停止及删除；同步协议／迁移／产品文档。

验收：Bot 可以作为通用助手，项目是可选能力；共用 SDK／协作机制，权限、位置、配置和渠道职责分清。

### 5.2 GIT：基于 Git 的具体工作流（后续待办，暂不推进）

**状态：GIT-01—15 尚未交付，暂无排期，待用户明确重新安排。**包含受管worktree、实现／测试／审查、推送／PR／反馈；实现和测试使用受控仓库／假远端，不影响现有手动Git功能，也不授予任何真实远端操作权限。

类别：新增集成。前置：ENV、POL、RESULT、FLOW；操作从真实请求与流程配置获得授权，不因 TODO 存在自动操作远端。规范 N07、N11、N15—N17。

- [ ] GIT-01：定义本地任务／Issue／Webhook 的稳定身份、仓库、目标分支和请求范围，明确 commit／push／PR／反馈／合并各自授权。
- [ ] GIT-02：实现受管理 worktree 的创建、绑定和重试复用，记录仓库与基准 SHA，准备失败保留可核对资源状态。
- [ ] GIT-03：检查已有修改、目录归属和资源引用；不用 reset／clean 丢弃用户工作，不能误清理其他 worktree。
- [ ] GIT-04：实现 Agent 绑定定义、环境与输入，返回执行及变更／提交版本，不把两个 Agent 当成文件隔离。
- [ ] GIT-05：测试可直接执行项目命令，保存命令、环境、退出码、输出引用和实际内容版本。
- [ ] GIT-06：审查绑定同一内容与验收要求，记录问题、来源及结论；修复后使不适用证据失效并重新验证，修复轮数有限。
- [ ] GIT-07：落定内容快照／指纹，包含相关暂存、未暂存和未跟踪文件；控制验收期间写入，避免并行改动使证据指向错误内容。
- [ ] GIT-08：提交／发布前核对已验证内容和最终 commit；先提交再验证也可，内容等价但身份变化的映射规则明确，避免机械重测或偷换证据。
- [ ] GIT-09：push 保存远端、分支、操作身份与预期提交，超时／未知先查远端，不盲目重试或假定未发生。
- [ ] GIT-10：PR 创建使用稳定业务关联，已有匹配复用；超时先核对，持久记录 PR／远端／提交／目标分支与步骤引用。
- [ ] GIT-11：反馈等待接收评论／审查／CI，校验来源、去重和提交版本；旧提交 CI 不放行新内容，暂停期间事件不唤醒。
- [ ] GIT-12：反馈修复经过有限修改、测试、审查闭环，状态区分失败、阻塞、成功、取消和等待人工，产物可追溯。
- [ ] GIT-13：最小流程不默认合并；确有合并需求时单列授权、版本竞态与恢复，不顺带扩大远端操作范围。
- [ ] GIT-14：只有无运行／审查／反馈／产物引用时按规则清理受管 worktree，未知结果与失败保留调查依据。
- [ ] GIT-15：受控仓库和假远端覆盖准备后崩溃、效果后未确认、PR 超时、重复 Webhook、等待重启和取消后迟到结果，不向真实平台发测试 PR。

验收：任务→环境→实现→测试→审查→按授权交付→反馈恢复闭合，内容证据匹配，未知效果不重复执行。

### 5.3 MODEL：默认模型与产品局部覆盖

类别：新增配置与显式产品变更；MODEL-01—08 已交付。入口：App 模型／配置／设置、Runtime 新建、Bot 配置、前端模型选择器。普通／子默认唯一保存在 SQLite preferences，模型 YAML 仍只保存目录；新草稿局部选择，Bot nullable 当前覆盖，不从 creation_spec 猜测跟随。

- [x] MODEL-01：定义普通全局默认、子 Agent 默认和 Bot 可选覆盖，选择唯一配置权威并校验引用；不维持配置文件和旧偏好两份相互冲突的真值。
- [x] MODEL-02：全局设置提供两个默认入口；子默认未设置时用普通默认，不自动继承父模型。
- [x] MODEL-03：新草稿选择保存在待创建状态，不再修改全局默认；已有会话切模型只修改自身。
- [x] MODEL-04：Bot 区分跟随默认与显式覆盖；跟随应在后续执行解析，不能创建时写死却仍展示跟随。
- [x] MODEL-05：父／Bot 切模型不改全局或已有子；全局变化不批量改旧普通会话与子 Agent。
- [x] MODEL-06：活动执行不热换请求，保留版本、模型切换与 continuation 兼容性；明确被删模型的错误／现有回退规则。
- [x] MODEL-07：RPC 参数按具体方法表达必填身份和 revision，检查错误码／参数兼容，和模型选择变更一起处理旧 Model 共用参数冗余。
- [x] MODEL-08：覆盖设置、草稿、创建、Bot 跟随／覆盖、父子互不串改及倒序列表响应，更新配置／API／界面文档。
- [x] CLEAN-13：设置发现接口相邻修改时评估用 ash_protocol::Protocol 替代 DiscoverRequest.protocol 的任意 String 与二次布尔转换；核对反序列化错误兼容，保留端点、分页和认证的真实协议差异。

验收：默认只在明确的全局入口改变，局部选择归属清楚，跟随语义与实际解析一致。

### 5.4 DATA：Web 草稿和操作恢复存储

优先级：高；已交付。入口：web/src/recovery.ts、preferences.ts、session-view.ts、controller.ts 及相关 action／测试。实现：idb 薄封装、一个有类型的 recovery 对象仓库；多标签页采用事务 revision CAS 和 tombstone，故障不降级。

本节为 DATA 阶段历史验收；当前 Web 已退役 localStorage 导入与缺失 mode 回退，见 [MIGRATING.md](MIGRATING.md)。

迁移 ash.input／uncertain／create／copy／branch 五类记录；主题、布局等轻量偏好继续 localStorage，完整历史仍在服务端 SQLite。暂保留 Base64 输入结构，不同时重构附件协议、附件仓库或完整离线缓存。

- [x] DATA-01：引入本地 idb，建立单连接、版本化 schema 和 recovery 仓库；用强类型区分五类记录，提供必要读取／保存／删除／事务转移。
- [x] DATA-02：写入普通快照而非 Solid Proxy，利用结构化克隆；等待事务提交（tx.done），事务中不等待 RPC 或无关 IO。
- [x] DATA-03：处理升级阻塞、版本变更、连接异常关闭，旧标签页关闭连接并提示刷新；不自动退回 localStorage。
- [x] DATA-04：从 preferences 移出业务恢复存储，偏好读写保持轻量，存储错误不能静默当作保存成功。
- [x] DATA-05：旧数据迁移先提交再删源，失败保留源；重复迁移不覆盖新记录，覆盖提交成功但源未删即退出的窗口。
- [x] DATA-06：保留原 Session／Message／Branch、创建模型和精确参数；旧 uncertain 缺 mode 仍按 steer 恢复，不重生成身份。
- [x] DATA-07：损坏操作记录明确报错，不能当不存在继续新建请求；不恢复／删除已废弃 ash.draft，明确旧标签页仍写旧记录的升级边界。
- [x] DATA-08：pendingCreation、草稿读写改异步，在 view 准备完成后发布到主会话／看板；同目标并发准备复用进行中的工作。
- [x] DATA-09：慢恢复检查导航代次、view 存活和目标归属，不覆盖新输入、不复活已删除 view，保留离线编辑与缓存草稿隔离。
- [x] DATA-10：completeSession 在同一事务保存目标草稿、删除源草稿并清理创建记录；成功后再改内存归属，失败保留原身份／草稿。
- [x] DATA-11：create／send／copy／branch 均先持久化原操作再 RPC，保存失败阻止提交；重试复用原身份和输入快照。
- [x] DATA-12：未知结果保留恢复记录，明确成功／拒绝按原契约清理；重连不增加自动离线重放。
- [x] DATA-13：按原请求身份及 owner 清理，异步响应／推送不能删新草稿或新记录；清理失败可见。
- [x] DATA-14：同一 view 的保存、转移、确认、删除顺序明确；删除阻止旧任务回写，迟到结果不重建已删草稿。
- [x] DATA-15：编辑时防抖保存最新快照，切换／提交等边界等待必要保存；pagehide／隐藏只尽力补存，不承诺关页一定完成。
- [x] DATA-16：保存失败明确提示未保存，区分配额、不支持及其他错误，不以容量估算代替实际结果。
- [x] DATA-17：评估 fake-indexeddb；建立异步 seed／read／clear／wait-commit 工具，替换业务 localStorage 断言及故障注入，保留偏好测试。
- [x] DATA-18：覆盖事务失败不发 RPC、原子转移、重复迁移、源保留、写入乱序、慢导航和主会话／看板隔离。
- [x] DATA-19：覆盖接近 8 MiB 输入上限的大图／多图、丢回复后重开、原请求核验、推送先后与新草稿不被清理。
- [x] DATA-20：实际浏览器验证恢复、发送与连续性；合成 pagehide 后等待事务不能证明真实关页可靠，DOM／焦点／已有 workspace 保持。
- [x] DATA-21：更新 Web 存储说明与迁移边界，运行相关单测、类型、构建和浏览器套件，记录真实验证平台；不改服务端协议版本。

- [x] DATA-22：落定同版本多标签页对同一目标的草稿及操作记录所有权，选择独立草稿、单写入者或版本冲突检测等最小方案；保存／转移／清理校验适用的 owner 与版本，过期写入不得覆盖新草稿或重建已清理记录。用两个标签页覆盖并行编辑、提交、恢复、迟到防抖写入及关闭，不把事务原子性当成冲突解决。

验收：存储失败不发送新操作；重开后保留精确身份；大图不受 localStorage 配额限制，恢复不串目标或吞草稿；同版本多标签页的过期写入／清理不覆盖或删除其他标签页的新状态。

实测：Linux／Chromium 1248；单张 1664×1664 PNG 为 8,310,950 字节，双张 1176×1176 PNG 合计 8,302,874 字节，均通过 UI 上传、IDB 恢复、实际图像解码与发送字节一致性。定向浏览器套件及真实隔离 SQLite／RPC 的丢回复、双标签竞争通过。DATA 初验时前端完整 check 为 401 个单测＋51 个 Node helper／lint 测试通过、Rust workspace 973 通过和 2 忽略；后续含 MODEL／SDK／OPS／FILE 的完整工作树最终为 418 个 Web 单测＋51 个 Node 测试、1,032 个 Rust 测试通过和 2 忽略，格式／类型／样式／构建及 Clippy 通过，细节见迭代记录。

限制：未验证真实触屏、其他浏览器或关页最后一次防抖必定提交；完整 session 浏览器套件仍有已在原 checkpoint 复现的归档设置布局失败，未改弱断言，不宣称全量浏览器套件全绿。详细命令／证据见迭代记录第 8 节；升级前关闭旧版本标签页，见 MIGRATING。

参考边界：[IndexedDB](https://developer.mozilla.org/en-US/docs/Web/API/IndexedDB_API/Using_IndexedDB)、[存储配额](https://developer.mozilla.org/en-US/docs/Web/API/Storage_API/Storage_quotas_and_eviction_criteria)、[pagehide 限制](https://developer.mozilla.org/en-US/docs/Web/API/Window/pagehide_event)、[idb 事务](https://github.com/jakearchibald/idb)。

### 5.5 FILE：文件预览与下载

价值：明确用户功能；FILE-01—10 已交付。与 SDK 无硬依赖，DATA 后即可选择窗口。入口：ash-web/workspace.rs、workspace-api.ts、预览／Explorer。第一版仅单文件。

- [x] FILE-01：将 GET /api/workspace/file?directory=...&path=... 的 JSON／Base64 替换为原始流；预览与 download=1 共用路径解析／安全打开逻辑，但分别应用预览读取限额与下载响应头，不要求二者只在响应头上有差异。
- [x] FILE-02：复用注册项目和同源检查，保留绝对／目录外／普通 symlink 语义，安全打开普通文件，拒绝 FIFO／设备／目录而不阻塞。
- [x] FILE-03：设置准确长度、内容类型、可变文件缓存策略；HTML／SVG 主动内容配合 nosniff／沙箱，不作为可信同源页面执行。
- [x] FILE-04：attachment 使用安全基础文件名和 UTF-8 filename*，覆盖中文／空格／特殊字符；预览失败也可下载。
- [x] FILE-05：下载不受 2 MiB 预览限制或 10 秒整体期限约束，保留打开阶段超时、断连／关闭取消与资源释放；传输失败不伪造完整成功。
- [x] FILE-06：workspace-api 统一 URL；文本解码、二进制识别、图片直链、受限 HTML iframe 保持，删除旧 Base64 接口依赖。
- [x] FILE-07：文本／图片保留 2 MiB 预览边界；服务端对预览流限制实际读取字节，打开后检查长度并覆盖读取期间文件增长，超限明确失败而不伪造完整预览；前端文本读取同时校验声明与实际字节、超限取消，图片直链不能仅靠 Content-Length 或前端预检查保证上限。大文件／二进制提示明确且可下载。
- [x] FILE-08：标题栏和 Explorer 复用资源头／Kobalte／提示组件添加下载，交给浏览器管理，不 fetch→Blob 全缓冲；触屏可达。
- [x] FILE-09：快速切换／关闭取消旧请求，下载不重建文件树／预览，不改变当前目标、焦点、选区和阅读位置。
- [x] FILE-10：覆盖字节一致、响应头、空／大／特殊文件、读取期间文件增长、图片直链预览限额与无预览限额下载、路径语义、错误与中途断开；浏览器实际核对保存、沙箱、桌面／窄屏／键盘／触屏并同步 HTTP 契约。

不纳入首版：目录 ZIP、多选打包、Range、自建下载任务和前端文件缓存。是否重复传输由缓存策略决定，不承诺预览后零重复传输。

验收证据：后端 11 项文件／流／取消／路径测试通过；独立真实 fixture 下 file-download 浏览器验证原生保存字节／UTF-8 文件名、大文件／错误预览下载、HTML／SVG 沙箱、直链图片刷新、桌面／窄屏亮暗／键盘／模拟触摸及 pending 图片卸载、已加载 DOM／焦点／选区保持。ready 详情保留，未完成详情换目标后取消；Explorer busy／controller 完成归属由单 Map 维护。完整 workspace 套件末尾终端选择、navigation 退订计数仍有未解决失败，不将定向通过扩称全量浏览器全绿；见迭代记录第 12 节。

Explorer 的相邻清理仅在文件功能改动确有收益时实施：

- [x] CLEAN-04：Explorer／下载改动时评估合并 pending Set 和请求 Map，保留响应式 busy、卸载取消和 controller 完成归属，不引入 effect 自触发。

### 5.6 TERM：终端增强

状态：tmux 基础托管与保活已经实现，只维护生命周期回归；下列增强按实际阻碍选取，不阻塞 Agent 底座。

- [ ] TERM-01：有命名管理需求时补重命名，保持 TerminalId／项目归属，不新增 SQLite 终端事实源。
- [ ] TERM-02：提供明确的 tmux copy-mode 历史入口；需要本地搜索时评估 xterm SearchAddon，区分本地 buffer 与 tmux 历史。
- [ ] TERM-03：按需增加 OSC 8／文件链接和终端目录元信息，复用资源查看器；终端 cd 不改变 Agent 环境。
- [ ] TERM-04：有实际显示需求时完善字体／连字、统一配色和 WebGL 回退；主题／字体不重连进程，隐藏不 resize 0×0。
- [ ] TERM-05：OSC 0/2、7／1337、52、9 等逐项验证应用→tmux→attach→xterm 路径、必要 passthrough 和浏览器权限，不照参考项目宣称支持。
- [ ] TERM-06：增强时使用隔离 tmux socket／fixture，检查双浏览器输入与 resize、中文／TUI／选区／焦点和关闭归属，记录支持／需配置／未支持能力。

保持：项目终端不随 Session 取消／归档／切换而销毁；查询与挂接不创建 Shell；detach 不杀 server；归档项目保留，永久删除若新增入口需先清理且失败明确；主机／容器／tmux 退出不自动重跑 Shell。图像协议、移动辅助键盘、租约、输出日志与多后端暂不规划。

### 5.7 CLI／RPC／Web 与通道适配

已有入口继续使用 App／宿主公开能力。新增功能只在需要公开时扩 RPC／HTTP，不另写 Loop、协作调度或预算公式。CLI 退出码／Ctrl-C／drain、Web 状态归属与通道 Unknown／去重的验收统一在第 7 节。文件／终端界面不进入 Agent 核心；Bot 外部发送仍依赖可信 request_id 与原路由。

- [x] CLEAN-09：DTO 的 Content／Input／Part／ToolResult 转换相邻修改时，评估用 From<&core::Content> 统一稳定的单项翻译，直接遍历附件，移除临时 core::Input 克隆；保留对外扁平 DTO 契约，不把内部 MessageState 直接暴露出去。

<a id="order"></a>

## 6. 执行顺序与交付边界

| 顺序 | 交付 | 任务前缀 | 完成门槛 |
| --- | --- | --- | --- |
| 0 | 固定基线与剩余验收缺口 | BASE | 记录工作区及测试基线；核对各 worktree 的提交及未提交功能去向，不重做已完成机制 |
| 1（已交付） | 浏览器恢复存储 | DATA | 大图／草稿可恢复，操作身份先保存后发送，未知结果重试不变身份 |
| 2（已交付） | 模型默认与局部覆盖 | MODEL | 新草稿选择不改全局默认，普通／子 Agent 默认与 Bot 覆盖不串改 |
| 3（已交付） | 最小 SDK 与可信协作 | SDK、OPS、RESULT-01／02 | 独立内存运行与程序协作均有公开调用示例；失败可按类型判断，确认和授权规则不复制 |
| 4 | 共用装配、环境与推进策略 | ASM、ENV、POL | 默认行为保持，环境绑定可解析，资源刷新明确，Bot 与 Git 共用底座 |
| 5a | Bot 通用助手与工作区产品 | BOT | 无业务项目也能使用；跨工作区选择、撤权、报告和生命周期闭合 |
| 已交付 | Turn／Item 替换重复消息与执行容器 | TURN | TURN-01—07已完成默认事实、执行、读取、Web和跨层验收 |
| 5b（后续待办，暂不推进） | Git 的持久流程基础 | RESULT-03—05、FLOW、GIT 的环境准备 | 从顺序用例验收版本证据、有限尝试、可恢复等待和完成交接 |
| 6（后续待办，暂不推进） | Git 完整闭环 | GIT | 实现→测试→审查→按授权推送／PR→反馈恢复，不重复外部副作用 |
| 按需／部分暂缓 | Goal、动态编排、累计治理 | GOAL、MULTI、BUDGET | 保留已交付 Goal／进程内协调；MULTI-06 与 BUDGET 后续待办、暂不推进 |
| 独立支线 | 文件预览／下载、终端增强 | FILE、TERM | 按用户需要选择窗口，不作为 SDK 或 Git 的硬前置 |

依赖关系：

- BASE 后，SDK 与 OPS 可以分别推进；SDK 同阶段交付 RESULT-01／02 的最小运行时结果契约，不依赖 Artifact、完整协作、Goal、Workflow 或费用账本。
- ASM 在 SDK 后可先行；协作装配接 OPS。ENV 使用装配边界，POL 使用可信操作。
- BOT 依赖 MODEL、共用环境和可信操作；Bot 表单及全部产品功能不阻塞 Git。
- TURN 是 K07 主责、跨 K08／K13 与入口的目标模型替换；先对齐已交付的 POL／OPS／BOT／GOAL 及根目录并行 Web 契约，不等待尚未实现的Workflow／Git或未来累计治理，不重开旧勾选项冒充新增工作；本次受影响保证由 TURN-07 重新验收。
- FLOW／GIT 及 RESULT-03—05 当前为后续待办、暂不推进；恢复时依赖关系仍为 FLOW 依赖 OPS 与必要 RESULT，Git 再组合 ENV、POL。未交付 Workflow 不阻止已有 ASM／ENV／POL 的维护；跨执行共享费用治理暂缓不降低现有有限尝试、并发及输出边界。
- DATA 与 MODEL 是优先产品交付，不是 SDK 的技术依赖；独立实施窗口可并行，避免同时改同一文件和迁移。
- FILE 无需等待全部架构迁移。核心机制的按需提取、兼容和回归随实际影响同步，不另设全量清理前置。

这里的阶段不改变模块归属：例如阶段 4 会同时修改装配、Context、Capabilities、Runtime 和 Environment，但任务仍留在对应模块。模块能力已存在不等于每个模块都要再重构；首先交付真实消费者需要的最小组合。


<a id="acceptance"></a>

## 7. 实施准备、兼容与验收

BASE 是实施准备；兼容、验证和证据随各模块变更完成，不是核心架构的独立能力层，也不重复计算为产品功能。

### 7.1 BASE：实施基线与任务核实

类别：实施准备。入口：现有生产契约、Agent／App 测试和本文件。首轮起点、执行／确认矩阵、兼容敏感点及 worktree 去向见 [迭代基线](docs/iteration-baseline.md)；该记录不构成第二份任务清单。

- [x] BASE-01：记录实施起点 commit、相关未提交变更与实际测试结果，保留用户已有工作。
- [x] BASE-02：画清 prepare_execution→engine::run→EngineEvent→Runtime→Store，标出 IO、任务边界和状态所有者。
- [x] BASE-03：固定接受输入、启动授权、认领、预留、消费确认、Closing、终态及报告入队的事务／控制矩阵。
- [x] BASE-04：将旧输入验收逐项映射现有测试，只保留缺口；优先提升与 claim／consume／withdraw／Stop／Closing、真实多客户端和崩溃竞争。
- [x] BASE-05：记录 schema、MessageResult、InputOrigin、Session／Branch、Bot／RPC 和 CLI 的实际兼容敏感点，不照旧文档重做切换。
- [x] BASE-06：按目标规范 D01—D11 记录具体设计选择与最迟决策阶段；已有授权内的常规设计不增加逐项审批。
- [x] BASE-07：盘点当前及各 worktree 的提交、未提交改动与功能差异，逐项记录已吸收、被替代、待整合或暂缓及其依据；提交祖先关系不作为功能整合证明，不先清理 worktree 或覆盖已有修改。
- [x] BASE-08：明确 feat/gemini-protocol 中 Gemini 原生协议的去向；采用则核对适配器与当前 prepared request／估计／usage／错误、模型发现和设置契约，补齐整合及定向回归；暂缓则记录范围与保留位置。未整合前不列为已交付协议，也不因分支历史已包含而删除未提交实现。当前决定暂缓至独立协议整合迭代，保留 worktree 全部未提交实现，依据见迭代基线；本项完成只表示去向明确，不表示 Gemini 已交付。
- [x] BASE-09：逐项核对 feat/bot、feat/project-terminals 的最新改动与当前 Bot／渠道、App 终端实现；记录迁入、等价替代或不采用的依据及剩余缺口，采用部分复用现有回归并补真实差异，保留未处理改动。此项只核对／整合现有功能，不提前实施 BOT 通用助手或 TERM 可选增强。

验收：关键状态能指出唯一所有者，副作用能指出确认及恢复依据，能区分结构提取、新增能力和有意改变行为。

当前进度：BASE-01—09 已完成实施基线／决策／功能去向记录；Bot 110、项目终端 38、Gemini 17 个旧差异路径逐项映射见[审计](docs/remaining-baseline.md)。终端关键 ready／ACK／重连／隐藏 detach 差异已迁入并通过真实私有 tmux 协议回归；可选增强仍未采用，不宣称旧树全部字节／功能已合并。Gemini 原生协议整合与 Workflow 均保留为后续待办、暂不推进；不清理旧worktree。输入矩阵、引擎、资源装配、Bot 和进程内协调已按本次证据关闭对应项；真实触屏、受管 Git 资源、累计限额及独立 Goal 验证仍不冒领；持久 Goal 状态与进程内有限续跑已交付，但重启不恢复授权，范围见 GOAL。

### 7.2 跨模块兼容与产品验收

- [x] COMPAT-01：每阶段列出新增／改变的 API、schema、来源、权限和默认行为；内部提取无需 RPC 时不扩协议，公开变化同步 DTO／错误／生成类型。
- [x] COMPAT-02：新增环境／Bot／流程／目标数据定义版本、离线预览／备份／apply／事务回滚和拒旧路径；旧代码不直接读新 schema。当前启动会持锁迁移受支持的旧库；离线操作与拒绝条件见[迁移指南](MIGRATING.md)。
- [x] COMPAT-03：核对 Message／Part／Branch、Delivery、Usage、baseline 和摘要游标，不改历史用量，不重放工具或扫描旧历史补发新通知。
- [ ] COMPAT-04：明确 Fork／Copy／Edit／Regenerate／分支切换对环境、Goal、Workflow 与证据的影响，不复制控制权、独占资源或自动续跑资格。
- [ ] COMPAT-05：删除 Session／Bot／Goal／Workflow 的取消、等待、事实保留与资源释放一致，不误删共享或用户资源。
- [x] COMPAT-06：同步 DESIGN／PROTOCOL／COLLABORATION／MIGRATING 及领域说明，README 只列交付能力；更新目标规范 D 决策，本文件记录实际测试／示例。
- [x] COMPAT-09：触及 CLI 时验证退出码、Ctrl-C、drain、只输出已确认内容及释放；触及 Web 时按 frontend-review 验证状态归属、阅读、焦点和滚动连续性。
- [x] COMPAT-10：实际外部集成用受控 fixture 验证授权、去重、超时、Unknown 与恢复，测试不向真实仓库／用户发送内容或切换生产服务。

### 本批交付范围与仍未完成的边界

- ENGINE-01—04／CLEAN-01 以现有机制和新增 attempts／definition 确认回归验收，不做预先大拆引擎；完整映射见[引擎验收](docs/engine-verification.md)。RESULT-06 已补每次模型容量获取120秒独立期限、取消优先及完整退出结算；ExecutionReport／内存RunResult的ModelCallStats区分准备、准入拒绝、等待与适配器调用，不进Usage／持久遥测、不推定Provider收费，summary/transport重试共用计量点。此固定期限不是整个执行／Goal累计预算。
- ASM-05／07／08／09 与 OPS-12 的范围见[装配验收](docs/assembly-verification.md)：当前固定定义／typed 来源／MCP 生命周期及根直属拓扑已闭合，不代表深层拓扑或Git资源已实现。新定义仅在新执行 Start 经 baseline 确认切换；拒绝确认零模型调用，旧冻结历史不回写。
- CHECK-01／02／03／06 见[输入验收](docs/input-verification.md)：公开 winner 顺序、SQL 一次批量读取 24 个混合图文输入、三适配器五种来源的 live/history role/顺序，以及真实隔离后端分支慢响应跨会话归属已测。CHECK-04 的完整真实多客户端／触屏矩阵仍未关闭；CHECK-05 另用冻结fixture逐级运行16→27，再经当前App验证恢复不自启、收据/非选中队列和原提交/提升重试，不用mock替代真实版本链。
- CLEAN-02 以 SQL trace 先红（每个 Session 再读一次）后绿（0 次）验收；CLEAN-05 去除 truncated 重复状态保留 partial_line；CLEAN-11 只 find 同名 Skill 一次、正文与 effect 共用借用；CLEAN-09 稳定单项 Content 翻译抽取且混合附件顺序不变。CLEAN-08 的已拥有临时投影已用 into_iter；`ToolOutput::model_input(&self)` 必需的借用克隆不删除。CLEAN-10 原 write 已 move String 且先取长度，无需重写；CLEAN-03 确认前 Runtime 候选镜像须与 Store 原子确认并存以避免确认后派生失败，旧逐输入再查路径已不存在，保留现接口不制造新共享层。
- MULTI-01—05 仅为[进程内有界协调](docs/coordinator.md)，有机器结果、乱序完成、复用、部分失败、取消和原权限回归；无持久 Workflow，MULTI-06 的固定 Git 集成仍未验收。
- BOT-01—15 的自有位置／简化配置／额外 grants／模型工作区工具／撤权准入／深链 UI／离线转换已交付。BOT-01 后续补齐[显式离线空目录回收](docs/bot-workspace-cleanup.md)：Bot 已删、无全部 Session 产品／工作区引用或 grants、无私有终端、路径身份匹配且为空时，持数据锁／写事务回收目录及元数据；非空产物、旧 Bot／业务目录和 UUID 父目录保留，默认删除不触发清理。没有在线自动／递归 GC；受管资源租约和失败创建遗留仍归 ENV-10。原位置、渠道请求、已确认历史和原创建身份保留；旧自定义约束不可转换就拒绝。见[Bot](docs/bots.md)、[迁移](MIGRATING.md)。
- GOAL-01—10 见[Goal](docs/goals.md)：根单目标、CAS/tombstone、共享状态操作/Section/轻量完成主张，及普通非Bot根显式有限续跑。grant不持久，只有当前精确自动执行的Progress可前移修订；人工根/子输入、Stop/cancel、编辑/实际分支/归档/删除撤未来，重放不误撤新授权。最终同事务重验/typed Goal入队/认领，不留自动queued孤儿，过期不扣轮数；树busy和普通队列优先，轮数/无进展/时长到限等待人工而不改Goal事实或强杀在途。9公开+2真实Runtime+2Store回归及RPC/三协议来源矩阵覆盖，完整GoalRecord仍64KiB提交上限。新增4项公开压缩组合（含Edit/Clear/Complete/摘要失败的参数行）与2项引擎失败路径测试：摘要后先按coverage应用原快照，再通用ModelRequest重观察动态来源；新baseline/capabilities完整校验并同Summary确认，失败保原状态，不从摘要推断Goal或续跑许可。普通用户约束不强制结构化。跨层BUDGET费用账本及Git内容验证仍未交付；一个根轮次不等于一次适配器调用或对子任务的成本上限。
- BASE-09 已有功能去向与关键终端差异完成整合；ready/消费 ACK/有限重连/隐藏 detach 使用私有 tmux socket 真实验收，非默认 socket。TERM-01—06 的可选命名／搜索／OSC／字体／真实触屏／双浏览器等仍不冒领。见[终端整合](docs/terminal-integration.md)。
- COMPAT-01—03／06／10 是上述**已交付阶段**的 API/schema/历史/文档/受控平台 fixture 验收。COMPAT-04／05 含尚未实现的 Workflow 复制／删除及未来资源/证据契约，保持整项未勾选；现有Session／Bot／Goal有限续跑的Copy/Fork/Delete已有定向回归，不据此提前关闭未来契约。COMPAT-08另由App/wire与Linux桌面Chromium的销毁/迟到订阅/双客户端回归闭合，边界见观察模块。COMPAT-09由真实CLI子进程及前述Web阅读归属证据按已测Linux范围闭合：日志writer改stderr，成功/认证失败/SIGINT/stdin首行、确认输出去重、模型连接及宿主锁释放已有回归；不冒称全平台/全浏览器套件绿。COMPAT-07完整诊断及CHECK-04真实触屏/完整流式receipt竞争保持未勾。

### 7.3 总验收矩阵

每行仅在相关能力交付时验收；已存在回归先复用。完成后填写测试／示例入口和保证范围，不能以正常路径一次通过替代失败与恢复验证。

| 场景 | 正常验收 | 必须覆盖的边界 | 对应任务 |
| --- | --- | --- | --- |
| 恢复存储 | 大图／草稿及原身份重开恢复 | 事务失败、乱序、旧版本标签、同版本多标签并发、删除、未知结果 | DATA |
| 模型选择 | 默认／局部／Bot 覆盖一致 | 父子不串改、旧响应、活动执行 | MODEL |
| 内存 SDK | 注入模型／工具完成公开调用，结果可按类型判断 | 无 App／SQLite、typed 失败不退化为文案、取消、确认失败、无人观察 | SDK、RESULT-01／02 |
| 程序协作 | 创建／投递／查询／等待／取消 | 无假 ToolContext、权限、重复及改参数冲突 | OPS |
| 多装配与环境 | 同 Runtime 两装配／两 worktree | 不扩权，目录失效、刷新、并行与清理引用 | ASM、ENV |
| Bot | 无项目可用，按允许范围委派 | 请求乱序、撤权、暂停、重启、报告与删除 | BOT、POL |
| 压缩／输入 | 冻结基线与收据正确确认 | 候选失败、图片、尾部、重开／Fork、竞争 | ENGINE、CHECK |
| Turn／Item 收敛 | 首条输入创建轮次、steer 进入当前轮，概要／过程／详情分层 | 原身份重试、消费水位、启动授权、保留前缀、派生统计、弱网与稳定阅读状态 | TURN |
| 持久流程（待实施） | Agent→程序→等待→完成 | 旧尝试、终态交接、意图启动和等待重启 | FLOW |
| Git 工作流（待实施） | 内容证据关联PR／反馈 | dirty 内容变化、并行写入、外部 Unknown | RESULT-03—05、GIT |
| Goal | 多轮／暂停／证据完成 | 修订、人工优先、额度、压缩、重启未授权 | GOAL |
| 动态编排 | 并行拆解／结果汇总 | 部分失败、父停止、迟到报告、资源耗尽 | MULTI |
| 共享限额 | 并发准入与结算一致 | 摘要／重试、未知统计、嵌套去重、取消释放 | BUDGET |
| 客户端／历史 | 观察重连和历史操作一致 | 不复制授权、不重放效果、慢观察者隔离 | COMPAT |
| 文件／终端 | 浏览器保存与进程状态正确 | 主动内容、断连、大文件；隔离 attach 生命周期 | FILE、TERM |

### 7.4 已有安全网入口

- ash-agent/src/engine.rs 及 engine/tests/{budget,handoff,manual_compaction}.rs：提交拒绝、工具顺序／取消、能力确认、摘要预算、冻结基线与连续压缩。
- ash-app/src/runtime.rs、tests/requests.rs、tests/bots.rs：输入／停止许可、预留、收据、终态与报告回滚、Bot 请求路由及重启未授权。
- ash-app/src/tests/compaction_readback.rs：真实 read 工具在重开／Fork 后读回文本／图像，引用删除反馈失败。
- ash-app/tests/crash_windows.rs：认领后、外部效果后、已确认输出后崩溃；lib 测试不自动包含该套件。
- web/controller.test.js、session-view.test.ts 及相关 receipt／queue／submission／session 浏览器用例：请求身份、异步归属、恢复和节点连续性。

### 7.5 每个补丁的完成条件

明确对应任务 ID 与真实阻碍；结构提取、行为变化和迁移意图可区分；保持可编译可审查，新增抽象有消费者。先运行相称的定向检查，交付代码阶段运行 workspace 测试、fmt、Clippy；Web 变化补类型／构建及相关实际浏览器回归，测试命令以当前 package scripts 为准。纯文档只校验引用、编号和一致性，不新建镜像测试。

记录实际命令、数量、未覆盖平台与外部效果；通过后才勾选，不靠改变原本正确断言掩盖行为变化。不提交密钥、日志、临时数据库或生成资源，不自动迁移用户数据库、推送、合并或发送消息。

### 7.6 必须保持的共用约束

1. 候选历史／上下文先验证、确认后安装；临时输出、缓存、许可不逐一持久化。业务事实使用自己的事务，不机械复用 Stage／Commit 消息。
2. 输入收据与消费、Parts 与用量、Summary 与 baseline、终态与必要报告保持原子边界。外部文件／网络效果不能由 SQLite 回滚。
3. 环境身份与目录在执行期间稳定；Instructions、Skills、MCP 可在明确准备边界经校验确认刷新，不能把稳定绑定理解成冻结全部句柄。
4. 工作区访问名单只约束选择与协作操作，不构成文件系统沙箱；绝对路径、目录外访问、取消和超时语义保持。
5. 普通完成报告 Inject，当前 Bot 必要终态报告可 Followup；进度、查询、重连、通知不解除暂停／Stop／重启屏障。
6. Bot 从固定项目协调者改为通用助手、移除业务项目挂靠及简化配置，是显式产品变更；先保持原行为的结构提取与新行为分开交付。
7. 工具角色选择、资源可用范围与运行时授权分别表达；简化 Bot 表单不删除 SDK 的自定义 Profile 能力。
8. 新表与协议按实际交付分阶段迁移，每个中间版本可运行；不为少升一次 schema 捆绑成大改动，也不沿用旧计划的版本号。

<a id="completed"></a>

## 8. 已完成记录与历史证据

以下是既有实现和历史验收记录，不是待重做任务；历史记录不代表当前全量验证。2026-11-14 DATA／MODEL-03 的本轮实测见迭代记录第 8 节及第 5 节交付说明。具体当前行为继续以生产契约为准。

| 能力 | 已有实现／证据 | 后续保持 |
| --- | --- | --- |
| 浏览器恢复与局部模型 | DATA 五类 IndexedDB 记录、事务确认／迁移、revision CAS／墓碑及 MODEL-03 已交付；真实大 PNG、丢回复与双标签回归通过 | 不自动离线重放，失败不发新 RPC，未知结果保留身份；不因此宣称子默认／Bot 跟随已实现 |
| 输入模式与队列 | Followup／Steer／Inject、不可变原模式、绑定 execution 的提升、Received 与消费确认、Closing／Resume 已实现 | 不丢、不重、不串执行，报告不解除停止；旧 todo15 不是当前 Bot 路由规范 |
| Prompt 模块化 | Extension 快照、ContextRecord 冻结 typed 值／正文、初始 baseline、窗口内 Context 追加、压缩重建已实现 | 来源所有权、未观察／撤销／失败区别；旧 system 不被今天资源或 renderer 改写 |
| 压缩与预算 | 最终 prepared request 估算、视觉与字节分离、usage 归一、响应预算 checkpoint、近期保护、有限摘要与原子安装已实现 | 当前估算器 v3；不把累计消耗当窗口，不把合成摘要当真实质量证据 |
| tmux 基础 | 私有 socket、显式创建／列表／挂接／结束、创建幂等、项目隔离与 App 重启保活已有实现及隔离记录 | 查询不创建 Shell、detach 不杀 server、隐藏与结束分开、不随会话销毁 |
| 技能根目录安装 | find_skills 使用 from_markdown，有 installs_a_repository_root_skill_under_its_manifest_name | 导入内容与已安装布局分开校验，保留集合预检与失败回滚 |
| HTTPS 同源 | same_origin 已允许 http／https，有 HTTPS 反代／WebSocket 测试 | host／port、非法 Origin 与跨站拒绝保持，不因此宣称所有 TLS 部署实测 |
| 异步模型／分支归属 | loadModels 校验请求序号，只更新目录；controller 测试含模型选择与跨会话 pending 保留 | 不与 MODEL 的新草稿／全局默认产品变更混淆 |
| MCP 缓存投影（CLEAN-12） | 已核实 ash-agent/src/mcp.rs 的 discover_tools 为同步缓存投影，网络发现仍在连接初始化；调用方 ash-app/src/extensions.rs 无需 await | 静态核对，不代表本轮重跑功能测试或实测性能提升；不再作为待实施改动 |
| 工具／Provider 局部优化 | chunks_mut(8) 原位工具执行；Anthropic append_json_string 原位追加 | 不按旧 todo6 再实施 R1／R9 |

输入验收的剩余任务已放回 K07，会话和确认能力不因验收未全部完成而被描述成尚未实现。

### 8.1 压缩策略和历史验证依据

当前默认内部参数：80% 触发；近期原文以可用输入预算 B 的 16% 规划并按安全边界调整；完整候选不超过 70% B，且至少缩减压前的 10%。摘要偏好上限 clamp(B/8,1,4096)，工具正文预算 min(B/4,8192)，恢复每档为 1/4，缩容与暂时错误共享最多三次适配器调用。以最终请求检查为准，不将保留比例当最终压缩比。

保持已确认历史Instructions正文；压缩新窗口在摘要后明确ModelRequest边界重观察动态来源，固定Core/Profile仍拒变，图像无可靠回读时保留／停止，真实文件引用可取回但临时路径不承诺永久保留、Summary／baseline 确认失败不安装。完整行为与源码索引见 [压缩文档](docs/compaction.md)、[上下文文档](docs/context-updates.md)。

已记录的确定性摘要 fixture（B=4000）：纯文本 10131→1261，大工具 8315→1016，长执行 6024→2267；分别距离触发线 1939／2184／933。它们使用本地共享估算口径，不能证明真实模型质量或账单。重试 fixture 的总输入 1006 与最终主对话 checkpoint 的 7 分别表示累计消耗和最终尝试基准，不能混用。临时工具输出文件可回读，但 OS 清理或人工删除后不再可用。

历史记录用于追溯，不是本次测试结论：

| 历史轮次 | 当时记录 | 实际限制 |
| --- | --- | --- |
| 输入模式收口，2026-11-04 | workspace 614 通过／1 忽略；Web 单测、部分隔离浏览器和迁移检查有记录 | 多客户端完整竞争、真实触屏和各 Provider 组合未全部实测 |
| Prompt 模块化收口 | workspace／Clippy／格式、53 项历史与新迁移及相关浏览器有通过记录；副本读取 815 个会话视图、8,273 条消息 | 对应当时 schema／代码，不可当今天的迁移起点 |
| tmux 生命周期，2026-11-10 | tmux 3.8 隔离验证含同 PID 保活；浏览器和相关前端检查有通过记录 | 全量 workspace 浏览器套件当时有无关断言失败，不宣称全绿；主机退出不保活 |
| 压缩 v2／v3，2026-11-12 | 最终 v3 workspace 962 通过／2 忽略，fmt／Clippy 通过；v2 为 957／2 | Provider 质量、缓存、账单、延迟未实测；存在历史测试偶发超时记录 |
| SDK 代码 review，2026-11-13 | cargo test -p ash-agent -p ash-app --lib：Agent 189、App 318 通过，App 2 忽略 | 不含 workspace／Web 全量或 crash_windows 集成套件；目标能力未因此交付 |

<a id="mapping"></a>

## 9. 旧计划归并与审查追溯

以下旧文件已合并并移除，不再作为第二任务入口。表中名称仅用于旧对话／任务号定位；本文件保留的任务编号是后续状态更新依据，模块归属以第 2 节为准。

| 旧来源 | 归并位置 | 处置 |
| --- | --- | --- |
| todo.md 文件预览／下载 | FILE | 保留完整单文件交付与验收，范围不扩展 |
| todo.md Prompt 模块化 | 已完成基线、COMPAT、ASM／ENGINE 相关不变量 | 完成项不再开工，当前详细机制在领域文档 |
| todo6.md B1—B3、R1、R9 | 已完成基线 | 已有源码和测试入口，原修复不再排期 |
| todo6.md R2—R8 及小项 | CLEAN、MODEL-07 | 按当前实现重审；重复状态和查询只在真实需要处清理 |
| todo10.md | 已完成终端基线、TERM | 基础不重做，按需增强与必要生命周期回归保留 |
| todo15.md | CHECK、POL、COMPAT、已完成基线 | 保留验收缺口，删除过期版本号与统一 Inject 的调度假设 |
| todo-context-compaction.md | 已完成基线、ENGINE、CLEAN-07 | P1—P3 不重做，参数／限制及历史结果保留，真实实验按需 |
| todo-indexeddb.md | DATA | 存储、迁移、异步恢复、发送、清理、生命周期和验证合并交付 |
| todo-bot-workspaces.md W／C／B／M／L／D／T | ENV／OPS／ASM／MODEL／BOT／COMPAT | 通用环境与可信操作只一份，产品配置／撤权另有明细 |
| todo-agent-sdk-harness.md B／S／O／A／E／P | BASE／SDK／OPS／ASM／ENV／POL | 保留核心目标、公开入口与行为保持要求 |
| todo-agent-sdk-harness.md H／R／W／G | ENGINE／RESULT／BUDGET／FLOW／GIT | 结果与证据先落地，共享治理与引擎策略按需 |
| todo-agent-sdk-harness.md Q／M／X／C／V／PATCH | GOAL／MULTI／ASM／COMPAT／统一验收 | 扩展归回装配，诊断／验证随补丁，检查模板不重复算功能 |
| todo-roadmap.md | 执行顺序、共用边界、归并记录 | 已吸收统筹内容，不再保留“索引到多份清单”的结构 |

### 9.1 核心代码 review 对应任务

| 发现 | 源码依据 | 新任务 |
| --- | --- | --- |
| Engine 已可独立驱动，但缺少公开内存装配 | EngineEvent／Committer／Execution、TestReceiver | SDK |
| Resources 和内置 Profile 固定装配 | Resources::agent／new_session／start | ASM |
| 协作入口绑定 ToolContext／JSON | collaboration／waiting／requests | OPS |
| 环境从 Project.directory 解析，子继承 project_id | prepare_execution／spawn | ENV、BOT、GIT |
| Bot 推进与完成路由分散 | dispatch／completed／wake_bot、requests::finish_in | POL |
| 重试／工具批次固定，压缩已有独立模块 | engine／compaction | ENGINE、BUDGET；不重写已完成功能 |
| 执行结果文案不足以承载业务验收 | ExecutionOutcome／MessageResult | RESULT、FLOW、GIT |
| 缺结构化 Goal，核心含产品工具名单 | Capabilities／Extension | GOAL、ASM |

复审修正继续生效：权威限定控制域；目录绑定与资源刷新分开；本地尝试以适配器调用计；流程完成交接可恢复；Git 验证指向真实内容；Goal 操作检查修订；幂等声明保留期，预算按范围去重。它们是设计约束，不表示已确认对应线上故障。

### 9.2 参考资料归属

外部术语和一手资料统一见 [目标规范 N24](docs/agent-sdk-harness.md#n24-来源与维护)；本地 tmp 项目是调查快照，不宣称线上最新版。Pi、DeepSeek、OpenCode、Kimi、Codex、ZCode 的 Loop／压缩／委派边界用于对照，不能变成无消费者的全量兼容目标。文件流可参考 tmp/opencode 的 fs／media handlers，终端可参考 ../tshell 的 xterm 插件与元信息小函数，不搬完整平台。

本次统一文档的完成范围：合并任务和状态、去重、定义依赖／验收、更新全部现存文档引用并移除旧清单。后续功能状态只在本文更新，当前实现细节继续维护在相应生产文档。

### 9.3 本轮从阶段目录改为模块目录

模块重排保留了当时全部 203 个新版任务编号，每条只出现一次；这只证明新版重排没有掉编号，不等于旧文件原文已逐项完整保留。随后旧条目复核将六个被笼统合并的小项展开为 CLEAN-08—CLEAN-13，并补 CHECK-06 的待验证疑点，形成 210 条任务。此次复审新增 DATA-22、BASE-07—BASE-09，并将已实现的 CLEAN-12 移至已核实基线，达到 213 条执行任务。2026-11-16 追加 TURN-01—07、完成 TURN-01 契约与命名准备后，当时共220条执行任务，160条已勾选、60条未完成；其中Workflow相关31条当时待定、暂不实施，其余 29 条含待交付的模型收敛任务及按依赖／真实消费者或外部验收条件评估的原任务，不代表全部已启动。既有完成状态不代表 Turn 模型已验收；小项按实际收益处理，不为清空清单制造插件、预算或重写。

跨模块任务以主责任归档：请求尝试计数放回 K02，来源投影放回 K04，摘要候选放回 K05，Skills／MCP 刷新放回 K06，收据／历史验收放回 K07，推进控制放回 K08，可信协作放回 K09，环境放回 K10，累计治理放回 K11，业务结果放回 K12，观察／追踪放回 K13。SDK／Harness、编排、产品与实施保障分别单列，优先级不再充当模块层级。

<a id="legacy-items"></a>

### 9.4 旧条目逐项对照与压缩明细补回

前面的归并表说明计划去向，本节保留合并前九份清单中的 **542 条原复选条目**（含 todo10 的七条编号复选项），便于直接核对，避免只留下新版任务总数。以下使用普通表格存档，**不构成第二份执行清单，不在此更新状态**；实施和勾选仍只在前文对应模块进行。“原已勾／原未勾”仅表示旧文当时的记录，不证明当前已完成或仍未完成；旧方案与现行契约冲突时，以现行契约及前文明确的目标变更为准，尤其是 Bot 终态报告路由与历史 schema 号。

旧 todo6 中未用复选框记录的建议另列如下；六个“小项”和 branch 待验证疑点已恢复为明确任务，而非只保留“其他局部清理”一句话。

| 旧建议 | 当前去向与处置 |
| --- | --- |
| B1 根目录 Skill 安装、B2 HTTPS 同源、B3 模型列表旧响应 | 已完成基线；保留对应回归，不重复修复 |
| R1 工具执行原位更新 | 已完成基线；保留批次 8 项、顺序、取消与确认行为 |
| R2 确认事务返回完整提交结果 | CLEAN-03；旧逐条查询描述已不适用，按当前确认边界重审 |
| R3 Yield 借用 | CLEAN-01；按相邻引擎改动处理 |
| R4 Session 读取复用 | CLEAN-02；不扩大成缓存或批量框架 |
| R5 dirty 标记归属 Active | CLEAN-06；先比较实际实现，不预设更简单 |
| R6 Explorer 请求集合 | CLEAN-04；保留响应式 busy 与 controller 归属 |
| R7 截断 bool／原因冗余 | CLEAN-05；保留 partial_line 和两层截断区别 |
| R8 RPC 必填参数类型 | MODEL-07；保持错误与参数契约 |
| R9 Anthropic 增量原位追加 | 已完成基线；保留未知字段与 continuation 行为 |
| ToolOutput 临时 content 移动 | CLEAN-08；按相邻工具改动处理 |
| DTO 附件转换去临时克隆 | CLEAN-09；保留外部扁平 DTO |
| write_file 已有 String 移交 IO | CLEAN-10；保留取消／原子写入等语义 |
| Skill 同名重复查找 | CLEAN-11；复用同一借用，不新增 registry |
| MCP 缓存投影去无效 async | CLEAN-12 已核实完成，见已完成记录；网络发现仍是异步 |
| DiscoverRequest.protocol 强类型 | CLEAN-13 已完成：协议 enum 直接解码，三协议本地认证／分页和拒绝状态已测；未知字符串400→422及非字符串400详见 PROTOCOL 模型发现资源 |
| branch 旧响应清理当前 pendingBranch 疑点 | CHECK-06；先复现，不宣称已确认缺陷 |

旧 todo6 的“不建议做”继续作为实施边界：stop 原因与完整流结束保留区别；Responses 别名及已发送／reasoning 跟踪不机械合并；文件操作各阶段的取消／deadline 不删除；Active、stopping、删除等待与 drain 不硬塞一个 enum；订阅 pending／barrier／generation 与面板引用／可见性不合并；不以内部 MessageState 取代外部 DTO。重新打开 Markdown 默认阅读模式是既有行为；不按 clone 数量、函数长度或假设性坏磁盘启动重构。

旧 todo10 的终端显示细节归 TERM 保留：背景／前景／光标／选区及 ANSI 16 色、亮暗主题；字体／字号／字重／行高与连字开关，优先评估 xterm ligatures 插件；字体加载／padding／缩放后 fit，覆盖式滚动条不挤占宽度；保留中文、Ctrl+C、复制粘贴、鼠标、alternate screen、256 色／truecolor。链接与 OSC 项分别验证，OSC 52 不提供任意剪贴板读取，OSC 9 复用通知。多端采用 tmux window-size latest，仅可见且有效尺寸发送 resize；scrollback／选区／主题仍是浏览器本地状态。区分内层 tmux terminfo 与外层 xterm，交互终端不继承日志 NO_COLOR；需要 Shell 配合或 passthrough 的能力写明条件，不重复注入初始化脚本。终端 IO 有界且可取消，慢／断线 attach 不阻塞其他客户端。

<details>
<summary>todo.md：61 条原条目</summary>

| 旧定位 | 原记录 | 条目原文 | 当前归并位置 |
| --- | --- | --- | --- |
| 原 L18 | 原未勾 | 将 `crates/ash-web/src/workspace.rs` 中的文件预览 JSON 响应替换为原始字节流，前后端同步切换。 | [FILE-01—FILE-10](#products) |
| 原 L19 | 原未勾 | 复用现有注册项目校验、路径解析和同源检查；保留绝对路径、工作目录外路径及普通文件符号链接的现有语义。 | [FILE-01—FILE-10](#products) |
| 原 L20 | 原未勾 | 复用普通文件安全打开能力，拒绝目录、FIFO、设备等特殊文件，避免打开或读取时阻塞。 | [FILE-01—FILE-10](#products) |
| 原 L21 | 原未勾 | 设置准确的 `Content-Length`；按内容类型返回响应，HTML、SVG 等主动内容不得作为可信同源页面直接执行，配套设置 `nosniff` 及必要的沙箱响应策略。 | [FILE-01—FILE-10](#products) |
| 原 L22 | 原未勾 | `download=1` 设置 `Content-Disposition: attachment`，提供安全的基础文件名与 UTF-8 `filename*`，覆盖中文、空格和特殊字符。 | [FILE-01—FILE-10](#products) |
| 原 L23 | 原未勾 | 下载不受预览的 2 MiB 限制和 10 秒整体期限影响；保留打开文件阶段的超时，以及服务关闭、连接断开时的取消和资源释放。 | [FILE-01—FILE-10](#products) |
| 原 L24 | 原未勾 | 在发送响应头前处理不存在、无读取权限等错误；传输途中失败按流错误结束，不伪造完整下载成功。 | [FILE-01—FILE-10](#products) |
| 原 L25 | 原未勾 | 明确可变文件的缓存策略，刷新预览后能读取修改后的内容，不使用永久不可变缓存。 | [FILE-01—FILE-10](#products) |
| 原 L29 | 原未勾 | 在 `web/src/workspace-api.ts` 统一生成预览／下载 URL，删除对旧文件 JSON／Base64 响应的依赖。 | [FILE-01—FILE-10](#products) |
| 原 L30 | 原未勾 | 文本从原始响应解码，继续交给现有源码／Markdown 查看器；保留 UTF-8 与二进制识别行为。 | [FILE-01—FILE-10](#products) |
| 原 L31 | 原未勾 | 图片直接使用文件 URL，避免 Base64 包装；HTML 继续通过现有受限 iframe 沙箱预览。 | [FILE-01—FILE-10](#products) |
| 原 L32 | 原未勾 | 预览保留 2 MiB 大小限制；文本读取同时校验响应长度与实际读取字节数，超过限制及时取消，避免完整缓冲大文件。 | [FILE-01—FILE-10](#products) |
| 原 L33 | 原未勾 | 超大文件及不支持预览的二进制显示明确提示，并保持下载入口可用；图片同样遵守预览大小限制。 | [FILE-01—FILE-10](#products) |
| 原 L34 | 原未勾 | 快速切换、关闭预览时取消过期请求，保留既有滚动位置、阅读模式及选区行为。 | [FILE-01—FILE-10](#products) |
| 原 L38 | 原未勾 | 文件预览标题栏添加下载图标，复用 `ResourceHeader`、现有控件样式与提示；下载不依赖预览请求成功。 | [FILE-01—FILE-10](#products) |
| 原 L39 | 原未勾 | Explorer 文件行提供“下载”操作，菜单复用 Kobalte，触屏提供可点击入口；下载不触发打开文件或折叠目录。 | [FILE-01—FILE-10](#products) |
| 原 L40 | 原未勾 | 两个入口共用下载 URL，通过链接交给浏览器下载管理，不先 `fetch → Blob` 缓冲整个文件。 | [FILE-01—FILE-10](#products) |
| 原 L41 | 原未勾 | 下载操作不刷新文件树，不重建预览，不改变当前文件、焦点和阅读位置。 | [FILE-01—FILE-10](#products) |
| 原 L45 | 原未勾 | 后端回归：原始字节一致、下载响应头和文件名编码、空文件、大于 2 MiB 文件、错误路径、特殊文件及既有路径语义。 | [FILE-01—FILE-10](#products) |
| 原 L46 | 原未勾 | 前端回归：文本／Markdown／HTML／图片预览、二进制及超大文件下载、预览失败后下载、快速切换时的取消行为。 | [FILE-01—FILE-10](#products) |
| 原 L47 | 原未勾 | 浏览器实际验证两个下载入口及文件保存结果，覆盖中文文件名、二进制、大文件；验证 HTML／SVG 不获得同源脚本执行能力。 | [FILE-01—FILE-10](#products) |
| 原 L48 | 原未勾 | 检查桌面／窄屏、亮暗主题、键盘和触屏操作，验证下载前后焦点与阅读位置连续。 | [FILE-01—FILE-10](#products) |
| 原 L49 | 原未勾 | 同步 `PROTOCOL.md`、`web/README.md` 及受影响测试，说明文件接口从 JSON 切换为原始响应的契约变化。 | [FILE-01—FILE-10](#products) |
| 原 L50 | 原未勾 | 运行相关 Rust 测试、格式／Clippy 检查及 Web 类型、构建和浏览器回归检查。 | [FILE-01—FILE-10](#products) |
| 原 L100 | 原已勾 | 确定稳定的模块 ID、段落 key 和组装顺序。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L101 | 原已勾 | 快照包含完整 Prompt 段落，以及可选的完整工具候选集。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L102 | 原已勾 | 保留环境、规则文件、技能、MCP 等类型化数据，不全部退化成字符串。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L103 | 原已勾 | 明确空值撤销、重复身份报错、读取失败不等于撤销；来源不能修改其他来源的贡献。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L104 | 原已勾 | 区分固定段落与可更新段落，不引入复杂的刷新策略框架。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L105 | 原已勾 | 明确工具句柄刷新与模型可见内容变化的区别，避免无意义的历史更新。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L109 | 原已勾 | 将 Core、固定 Profile、Environment 纳入模块贡献。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L110 | 原已勾 | 将 Collaboration 指导从 Wait 工具迁出，工具只描述自身调用契约。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L111 | 原已勾 | 将 Skills 指导、目录、已激活正文和工具归入同一快照。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L112 | 原已勾 | 将 Instructions、MCP 接入同一组装流程。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L113 | 原已勾 | 删除 `Tool::instructions()` 及相关特殊拼装路径。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L117 | 原已勾 | 每次模型调用前获取所有模块当前快照；缓存和失效由模块内部负责，不要求每次全量扫描资源。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L118 | 原已勾 | 始终对比最后成功确认状态，避免确认失败后漏掉更新。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L119 | 原已勾 | 统一校验内容、工具能力与请求预算，再确认生效；内容、能力及对应状态保持一致。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L120 | 原已勾 | 有队列输入时，与输入接收一同确认；队列为空时也能独立确认更新。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L121 | 原已勾 | 暂保留现有工具前 AGENTS 复查，不扩展成工具前全模块刷新；明确其与新接口的衔接方式。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L125 | 原已勾 | 初始全量内容组装并保存为 system 基线。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L126 | 原已勾 | 保存结构化快照及实际模型文本，避免恢复时被新版 renderer 改写。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L127 | 原已勾 | 普通变化保存为带来源、段落身份和替换／撤销语义的更新。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L128 | 原已勾 | 由受信任的持久化记录识别更新，不能靠解析用户输入中的标签认定。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L129 | 原已勾 | 恢复时重放已保存内容，不重新读取当前资源构造旧前缀。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L133 | 原已勾 | 从已确认历史折叠最新模块状态，生成新 system。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L134 | 原已勾 | 模块内容不交给摘要模型总结。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L135 | 原已勾 | 明确压缩覆盖边界，避免遗漏或重复应用尾部更新。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L136 | 原已勾 | 新基线、摘要及窗口切换原子确认；失败保留旧窗口。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L137 | 原已勾 | 持久失效旧窗口 continuation。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L141 | 原已勾 | 明确各协议对工具定义变化的处理，不能声称整包请求始终严格前缀追加。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L142 | 原已勾 | 持久记录 continuation 失效，修复恢复后旧状态复活的问题。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L143 | 原已勾 | 保留模型响应边界，避免 adapter 跨响应重新聚合旧尾项。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L144 | 原已勾 | 确定旧会话兼容策略，不给历史补入“今天的环境”。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L148 | 原已勾 | 首次请求：所有模块完整进入 system，工具定义不重复。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L149 | 原已勾 | 同任务下一调用：队列为空也能追加变化；无变化不追加。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L150 | 原已勾 | 覆盖确认失败后重试、撤销、恢复，以及压缩后的状态一致性。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L151 | 原已勾 | 覆盖工具变化、跨日环境变化、Skill 激活／停用及 AGENTS 更新。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L152 | 原已勾 | 验证普通用户消息中的标签不能改变结构化模块状态或工具能力；不将标签声明为模型提示词注入的安全隔离。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L153 | 原已勾 | 验证固定 Profile 不受资源重载或恢复影响。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |
| 原 L154 | 原已勾 | 同步架构、协议、迁移文档及受影响的 DTO／前端展示。 | [已完成 Prompt 基线；K04／K06／COMPAT 保持](#completed) |

</details>

<details>
<summary>todo6.md：9 条原条目</summary>

| 旧定位 | 原记录 | 条目原文 | 当前归并位置 |
| --- | --- | --- | --- |
| 原 L22 | 原未勾 | 分开“校验导入 manifest 内容”和“校验已安装目录布局”。导入阶段验证名称、描述和工具配置，复制到 `&lt;目标&gt;/&lt;技能名称&gt;/` 后仍遵守目录名规则；不要全局移除路径校验，也不要加布尔参数在多个调用点切换校验含义。 | [已完成基线；不重复排期](#completed) |
| 原 L23 | 原未勾 | 增加根目录单技能仓库的安装回归；保留集合安装、全量预校验、复制失败回滚和重复名称拒绝的测试，再跑 settings 浏览器用例。 | [已完成基线；不重复排期](#completed) |
| 原 L31 | 原未勾 | 明确受信任的外部 origin/代理边界，让受支持的 HTTPS 同源访问通过，同时保留不同 host/port、非法 Origin 和 `Sec-Fetch-Site: cross-site` 的拒绝规则；不能简单删除同源检查或盲信任外部转发头。 | [已完成基线；不重复排期](#completed) |
| 原 L39 | 原未勾 | 在请求边界捕获导航上下文，返回时仅应用仍属于当前上下文的结果；优先复用已有 `navigation` 版本。还要覆盖同一上下文内多次刷新倒序返回，必要时仅在这里保留一次请求序号，避免扩展成全局状态框架。 | [已完成基线；不重复排期](#completed) |
| 原 L40 | 原未勾 | 回归“旧会话刷新 → 新草稿 → 旧响应返回”，并验证切换模型、preferences 广播和重连仍能更新当前列表。 | [已完成基线；不重复排期](#completed) |
| 原 L97 | 原未勾 | 让一份响应式请求 Map 同时提供 busy 与取消信息，删除单独的 pending Set 和配套写入。 | [CLEAN-04](#products) |
| 原 L105 | 原未勾 | 删除 truncated 字段，使用 `limited_by.is_some()` / `is_none()`。 | [CLEAN-05](#module-tools) |
| 原 L113 | 原未勾 | 用分别对应两个方法的小参数结构，session/setModel 直接要求 SessionId 与 revision；沿用已有反序列化与 revision 解析边界。 | [MODEL-07](#products) |
| 原 L121 | 原未勾 | 在现有 JSON block 中获取可变 String 原位追加，保持缺失/非字符串时当前的处理语义；保留 provider 原始 block 中不认识的字段。 | [已完成基线；不重复排期](#completed) |

</details>

<details>
<summary>todo10.md：7 条原条目</summary>

| 旧定位 | 原记录 | 条目原文 | 当前归并位置 |
| --- | --- | --- | --- |
| 原 L89 | 原未勾 | 用隔离 socket 验证普通 attach：刷新/断线、Ash 重启保活、多端输入、`window-size latest`、TUI 恢复、历史入口和 OSC 路径，确定必要 tmux 版本与配置。 | [TERM-01—TERM-06；基础完成，增强按需](#products) |
| 原 L90 | 原未勾 | 实现按项目管理的私有 tmux 模块；公开最少的 create/list/rename/stop 操作与按 TerminalId 挂接的 WebSocket。复用既有 RPC 和项目事实更新方式，重连重新列举，删除旧的 directory 隐式启动 Shell 路径。 | [TERM-01—TERM-06；基础完成，增强按需](#products) |
| 原 L91 | 原未勾 | 前端终端列表改读后端事实，按 ProjectId 保存本地选中状态、按 TerminalId 保留节点；替换目录变化时直接 `resetTerminals` 的逻辑，区分隐藏面板和结束终端。 | [TERM-01—TERM-06；基础完成，增强按需](#products) |
| 原 L92 | 原未勾 | 接入统一配色与字体连字，完善 WebGL、链接、OSC、剪贴板和搜索；按实际已支持、需配置、待实现记录能力，不能把 tshell 中存在视为 Ash 已实现。 | [TERM-01—TERM-06；基础完成，增强按需](#products) |
| 原 L93 | 原未勾 | 验证同项目不同会话共享终端、跨项目隔离、删除会话不结束终端、删除项目清理和重连不重复创建；使用真实 Shell 变量、长任务及 TUI 验证同一进程保活。 | [TERM-01—TERM-06；基础完成，增强按需](#products) |
| 原 L94 | 原未勾 | 验证双浏览器输入与 resize、桌面/窄屏、亮暗主题、中文与连字、选区/焦点、WebGL 回退及 OSC；测试仅使用隔离数据目录和 tmux server，结束后清理测试资源。 | [TERM-01—TERM-06；基础完成，增强按需](#products) |
| 原 L95 | 原未勾 | 更新 DESIGN、PROTOCOL、README 和生成 DTO；涉及实际协议切换时遵守 MIGRATING，以实际合入版本为准，不沿用旧规划的 schema 号。运行受影响的 Rust 测试、fmt、clippy，以及前端 typecheck、单测、build 和终端浏览器回归。 | [TERM-01—TERM-06；基础完成，增强按需](#products) |

</details>

<details>
<summary>todo15.md：89 条原条目</summary>

| 旧定位 | 原记录 | 条目原文 | 当前归并位置 |
| --- | --- | --- | --- |
| 原 L57 | 原已勾 | A1. 写清 API 调用、执行启动、执行内接收、关闭接收四个边界，统一 execution / model request / tool batch 术语。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L58 | 原已勾 | A2. 固定空闲、执行中、Closing、Stopped、Failed、重启恢复各状态对三种模式的处理表。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L59 | 原已勾 | A3. 明确同一可接收集合内按 `QueueOrder` 排序；排队的 followup 不阻挡其后的 steer / inject 被当前执行接收。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L60 | 原已勾 | A4. 明确启动任务必须来自可启动输入：先到 inject、后到 followup 时，followup 是起始任务，inject 只能附带。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L61 | 原已勾 | A5. 明确通用 steer 的空闲启动语义与“提升指定当前执行”的区别；提升不能退化成启动另一执行。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L62 | 原已勾 | A6. 固定提升前置条件、授权、目标 execution、成功结果及竞争失败结果；明确重复提升如何幂等返回。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L63 | 原已勾 | A7. 实现前确认 Resume：只有 inject 时如何恢复；若允许处理通知，必须作为显式 Resume 授权，不得把 inject 当普通自动启动任务。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L64 | 原已勾 | A8. 实现前确认提升后的关闭竞争：提升成功但接收前目标执行终止时，输入保留在哪里、模式如何处理；不得静默丢失或注入后来启动的另一任务。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L65 | 原已勾 | A9. 明确 Stop / 错误暂停 / 重启屏障如何解除；后台 inject、完成通知和重连不得自行解除。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L66 | 原已勾 | A10. 确定原始提交身份与后续投递意图变更的最小存储表达，保证合法提升不会破坏原提交重试的幂等性。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L75 | 原已勾 | B1. 将 `InputMode::{Active, Passive}` 替换为 `Followup / Steer / Inject`，补齐序列化契约测试。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L76 | 原已勾 | B2. App 提供三种明确操作，复用统一内部提交路径；避免三个复制实现，也不只把旧枚举机械改名。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L77 | 原已勾 | B3. Web 提交协议显式表达模式；保留服务端可信构造的 user origin，不允许浏览器伪造 Agent 来源。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L78 | 原已勾 | B4. 新增独立“补充当前任务”命令，参数至少定位 branch、原 MessageId 和预期当前 execution。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L79 | 原已勾 | B5. 提升命令不接收第二份正文或附件，不创建新 MessageId，不以重新提交同一消息来改模式。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L80 | 原已勾 | B6. 同 ID 不同原始正文、附件、来源或模式必须冲突；同一原始提交重试返回已有结果。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L81 | 原已勾 | B7. 已合法提升后重试最初 followup 提交，仍识别为同一次提交，不能降级回 followup 或报告伪冲突。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L82 | 原已勾 | B8. 停止窗口禁止新提交，已有身份仍交存储权威比较；原请求成功，正文或模式冲突有定向测试。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L83 | 原已勾 | B9. 用户、CLI、协作、重新生成、编辑后重发等生产入口逐项列出模式；衍生执行操作明确采用何种语义，不由旧默认值决定。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L84 | 原已勾 | B10. 生成并更新浏览器 DTO，升级协议版本；旧客户端明确拒绝，不默默解释成新默认行为。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L92 | 原已勾 | C1. 更新 mode 的 CHECK、默认值及查询索引；核对非输入行上的现有默认字段，避免数据库重建时误改其语义。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L93 | 原已勾 | C2. 分开“有可启动任务”和“当前执行有可接收输入”的查询，不再共用旧 active / 任意 queued 判断。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L94 | 原已勾 | C3. 启动选择不再采用“存在主动输入就 claim 全局 FIFO 队首”；从符合启动条件的输入中按序选择任务。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L95 | 原已勾 | C4. 当前执行只接收 steer / inject；followup 留给下一执行，不能混入 Received。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L96 | 原已勾 | C5. 保留批次条数与字节预算；不能为查找可接收输入扫描或加载全部队列正文。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L97 | 原已勾 | C6. Runtime 串行边界检查 reservation 和接收状态；存储事务核验 queued、原模式和目标执行仍匹配。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L98 | 原已勾 | C7. 提升保留 MessageId、QueueOrder、正文、附件、来源和创建时间；只变更经契约允许的投递事实。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L99 | 原已勾 | C8. 保留原 immutable identity trigger；原始模式和正文不开放修改，只通过独立 steer_by 记录合法提升。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L100 | 原未勾 | C9. 提升与 claim、consume、withdraw、Closing 竞争时只有一个有效结果；失败不补发消息、不转投新任务。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L101 | 原已勾 | C10. 事务提交后再发布队列与模式变化，客户端不能看到未提交成功的状态。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L102 | 原已勾 | C11. 保留 reservation → 预算/压缩 → Received + Parts + consumed + usage 的确认边界；失败不提前消费、不重复投影。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L103 | 原已勾 | C12. 核对 Copy / Fork / Edit / Regenerate 对新模式、原提交身份和目标执行约束的处理，不能带入失效控制引用。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L111 | 原已勾 | D1. 每次正常模型请求前，只拉取当前执行符合条件的 steer / inject，完整工具批次之后再进入接收边界。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L112 | 原已勾 | D2. 当前执行结束后，按启动授权和暂停状态调度下一个 followup；连续 followup 各有独立 execution。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L113 | 原已勾 | D3. 仅 inject 留队时不创建执行；已有 followup 启动时按约定把 inject 一并带入，不把通知认作起始任务。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L114 | 原已勾 | D4. 最终回答关闭 inbox 后的迟到输入不再进入本次执行；显式覆盖“入队”和“关闭接收”的竞争。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L115 | 原已勾 | D5. `wait_agent` 的 `input_available` 改为“本执行可接收”，仅有 followup 时不反复唤醒等待。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L116 | 原已勾 | D6. 同步调整等待默认目标资格、子执行完成和通知排队的判断，避免把通知已入队误判成已被父处理。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L117 | 原已勾 | D7. `spawn_agent` / `followup_task` 固定 followup，`send_message` / 完成通知固定 inject；模型工具不开放任意模式和来源伪造。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L118 | 原已勾 | D8. 保留父子 Agent 权限与来源引用验证，不能借 steer 的启动能力绕过已有权限。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L119 | 原已勾 | D9. 父执行仍在等待时可接收子完成通知；父已结束时只排队，后续任务才处理。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L120 | 原已勾 | D10. Stop、失败恢复、重启恢复和显式 Resume 统一执行阶段 A 的状态表，删除旧主动/被动授权分支。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L121 | 原已勾 | D11. 保持模型投影为原生 user-role 消息：真人正文不包装，Agent 消息和通知保留来源包装；不改成 ContextUpdate。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L122 | 原未勾 | D12. 对三种模型适配器验证接收位置与顺序，不拼接到上一条 user 正文，不向模型发送 UI 折叠标题。 | [CHECK-03；POL-07／POL-09；已实现部分见完成基线](#module-session) |
| 原 L134 | 原已勾 | E1. 保留 Received 的原位置引用；consumed 输入不硬塞进主 parent 链，不破坏 depth / cursor / 历史分页。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L135 | 原已勾 | E2. 为直接可见用户输入提供有界的来源和定位信息，不靠客户端偶然缓存或逐条详情请求才识别真人。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L136 | 原未勾 | E3. 实时概览与持久化 SQL 概览采用相同规则；首屏、历史补页和重连得到一致的用户可见结果。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L137 | 原已勾 | E4. 同步概览字节预算、范围读取、正文按需加载和缓存释放；不能通过给每个 Received 加载全部内容实现可见性。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L138 | 原未勾 | E5. 混合真人/Agent 来源的 Received 分类展示，保留输入顺序和图片；同一输入不能在队列与正文重复出现。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L142 | 原已勾 | E6. 有 origin 的输入都用用户气泡。Followup 留在过程外；轮中 Steer 留在过程窗口并标「补充」，收起时隐藏。不再使用“接收了 N 条输入”。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L143 | 原已勾 | E7. 调整 process / outside 的分区及有序展示，不能只取消 Received 内层折叠而仍被外层隐藏。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L144 | 原已勾 | E8. 一个执行可被用户输入视觉分段，但仍共享一个执行身份、用量和操作归属，不重复 Stop、复制、重新生成。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L145 | 原已勾 | E9. Agent、完成、取消同样用用户气泡，前缀是可点击的发送方，不另做通知卡片。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L146 | 原未勾 | E10. 保留 MessageId / PartId 对应的稳定节点、共享详情缓存、阅读锚点、选区、焦点及草稿。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L150 | 原已勾 | E11. 普通发送默认 followup。队列与正文共用前缀：用户 Followup 无前缀，Steer 标「补充」，其他来源显示可点击发送方。不写「下一轮 / 被动信息」，不增加三模式选择器。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L151 | 原未勾 | E12. 仅在有匹配当前执行、目标输入仍可提升时提供“补充当前任务”；键盘和触屏均可操作。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L152 | 原已勾 | E13. 操作绑定用户点击时的 execution，不能在响应延迟期间自动改绑后来启动的任务。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L153 | 原已勾 | E14. 显示提交中及竞争失败反馈；由服务端确认更新模式，不把失败操作乐观显示为已接收。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L154 | 原已勾 | E15. uncertain submission 保存原始模式、正文和消息身份；重试不读取后来变化的 UI 默认值。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L155 | 原未勾 | E16. 响应/推送不同顺序、多客户端同时提升、断线后核验，均收敛到同一事实，不重复发送或恢复旧模式。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L156 | 原已勾 | E17. 继续保留独立 Stop 与草稿；提示 steer 在下一接收边界生效，不暗示即时取消。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L168 | 原已勾 | F1. 开始迁移实现前复核最新版本；若基线仍为 16 / v9，新增 16 → 17 离线迁移及下一协议版本，不改写旧迁移。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L169 | 原已勾 | F2. 冻结 schema 16 fixture；迁移覆盖 mode CHECK、索引、触发器及原始提交/提升所需的最小事实。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L170 | 原已勾 | F3. 旧 active → steer、passive → inject；新用户默认 followup 仅作用于新调用，不据历史来源重判旧模式。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L171 | 原已勾 | F4. 明示旧模式映射不能完全保留旧调度算法，特别是旧 passive 队首曾可被授权 claim；不宣称行为完全兼容。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L172 | 原已勾 | F5. 保留历史 MessageId、PartId、Received、claimed / consumed 归属与顺序，不重放输入、不补发完成通知。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L173 | 原已勾 | F6. 保留目录锁、预览、显式 apply、权限受限备份、事务回滚、版本拒绝和重复执行安全行为。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L174 | 原已勾 | F7. 历史模型投影未变，保留 provider continuation 和 provider_floor；迁移逐表事实比较覆盖私有数据及失效边界。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L175 | 原未勾 | F8. 覆盖迁移前 queued 输入、已有 consumed 关联、空队列、暂停分支、历史模式字段及提升后的提交幂等。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L176 | 原已勾 | F9. 更新启动版本检查、升级说明和独立恢复目录的回退方法；正常启动不自动迁移，不保留双读双写路径。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L177 | 原已勾 | F10. 真实用户库迁移和服务切换留作单独明确授权的操作，不纳入本清单的隔离验收。 | [CHECK-05；COMPAT 迁移约束](#module-session) |
| 原 L183 | 原未勾 | 空闲 followup 启动；忙碌 followup 等下一独立执行；多个 followup 各按序执行。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L184 | 原未勾 | 空闲通用 steer 按契约启动；忙碌 steer 在下一模型请求前恰好接收一次。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L185 | 原未勾 | inject 单独留队不启动；先 inject 后 followup 时，任务起点仍为 followup。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L186 | 原未勾 | followup 位于队首不阻挡当前执行接收后续 steer / inject；可接收输入按队列顺序投影。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L187 | 原未勾 | 在途模型请求不变；完整工具批次完成才接收；Closing 后的输入不进入已关闭执行。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L188 | 原未勾 | 提升与 claim / consume / withdraw / Stop / Closing 竞争结果明确；错误 execution 不得成功。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L189 | 原未勾 | 提升成功后目标终止遵守 A8；不会把该补充内容交给无关后续任务。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L190 | 原未勾 | 同 ID 不同初始模式冲突；合法提升后原始提交重试成功；重复提升不产生第二份事实。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L191 | 原未勾 | reservation、确认提交失败及进程崩溃窗口不丢消息、不重复消费、不留下孤立 Received。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L192 | 原未勾 | 等待期间只有 followup 不唤醒；inject 可被当前执行接收；父结束后通知不自动续跑。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L193 | 原未勾 | Stop / 失败 / 重启屏障不被通知解除；显式 Resume 符合状态表。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L194 | 原未勾 | 三种适配器的 user-role、来源包装、顺序、图片和历史重放正确；ContextUpdate 语义不变。 | [CHECK-01—CHECK-05／POL-07；已实现部分见完成基线](#module-session) |
| 原 L198 | 原未勾 | 普通发送排到下一轮；“补充当前任务”成功后在本轮出现，队列和正文不重复。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L199 | 原未勾 | 用户 steer、混合来源 Received、历史补页和重连均显示正常用户气泡。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L200 | 原未勾 | 慢响应、重复点击、执行切换、多客户端竞争、断线重试不误投或重复提交。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L201 | 原未勾 | 流式接收和视觉分段保留正文节点、选区、焦点、工具展开、草稿与阅读锚点。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L202 | 原未勾 | 验证折叠首屏请求数、单页字节预算和按需加载，避免逐输入 N+1 或隐藏正文全量加载。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |
| 原 L203 | 原未勾 | 桌面/窄屏、亮/暗主题、键盘/触屏下操作可发现、反馈清晰、无横向溢出；滚动条不占列宽。 | [CHECK-02／CHECK-04；已实现部分见完成基线](#module-session) |

</details>

<details>
<summary>todo-context-compaction.md：45 条原条目</summary>

| 旧定位 | 原记录 | 条目原文 | 当前归并位置 |
| --- | --- | --- | --- |
| 原 L15 | 原已勾 | `ash-agent/src/compaction.rs` 集中压力检测、计划优先级、摘要请求构造和候选上下文变换。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L16 | 原已勾 | Runner 保留调用、取消、重试、验证及原子确认；保留历史／执行内压缩与后追加尾部保护，兼容 `engine::CompactionPlan` 路径。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L61 | 原已勾 | 删除 Base64 长度参与文本 token 的路径；已知视觉模型按尺寸、detail、缩放规则估算，未知模型采用明确近似，不冒充精确公式。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L62 | 原已勾 | 用户图、工具附件与子代理图共用规则，覆盖多图与尺寸未知；只计算最终可见 system、schema、文本和兼容 continuation，排除已过滤内容及重复 reasoning。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L63 | 原已勾 | 集中估算及 HTTP／非 HTTP 回退契约；估算、验证、发送复用同一份 prepared request，同次请求重试不重新翻译 payload；保留独立字节限制。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L64 | 原已勾 | 归一化 provider 流内快照／增量与总输入。Anthropic 普通输入、cache read、cache creation 和 OpenAI 已含缓存的输入不能采用同一加法；缓存／推理细项不能重复计入总量，缓存输入仍占窗口。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L65 | 原已勾 | 区分完整可校准统计与中途统计；每个实际 attempt 的已报告消耗只结算一次，失败／取消／重试不丢真实消耗，也不补造缺失值。保留累计 Usage 的绝对值确认方式，不猜测补写历史缓存量。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L79 | 原已勾 | 检查点绑定发送时输入估算、有效实测量、请求范围、模型／路由身份和估算版本；仅证明前缀／追加关系成立时复用，不凭 session 相同或计数增长复用。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L80 | 原已勾 | 新增估算只覆盖基准后的实际保留输出、工具结果与已接收输入，不能直接加全部 output token。压缩、前缀重建、模型／路由／工具变化和 continuation 失效时失效或重建基准。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L81 | 原已勾 | 检查点来自最终确认响应自己的 attempt，不从 `Runner.usage` 反推；不覆盖发送后才新增的工具结果。摘要只计累计消耗，丢弃的重试输出和不完整响应也不得更新主对话基准。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L82 | 原已勾 | 正常发送、追加输入、摘要调用和压缩后验证统一预算口径；正确处理模型输入限制、共享窗口、输出预留与安全余量，避免重复扣减。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L83 | 原已勾 | 优先评估在内部 `ResponseEnd` 携带 typed 检查点，与输出、输入消费、累计 usage 同事务确认，成功后才安装。保留“追加 ResponseEnd → 执行工具 → 统一确认”的语义，不拆事务。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L84 | 原已勾 | 重开、编辑、复制、分支切换仅恢复选中父路径适用基准；缺失或版本不兼容时完整重估。来源与边界由内部 checkpoint 和协议文档解释；公开界面保持累计消耗，不新增“最近请求即下一请求”的展示。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L98 | 原已勾 | 统一触发线、硬上限与第 5 节参数；按 R 选范围，切点不拆 tool-call/result，保护最新要求和继续工作所需信息。R 不是机械截断上限，调整后复测。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L99 | 原已勾 | 超长单轮可选已确认执行内切点，不无限保留最新一轮；保护规划后的尾部和待接收输入，历史与执行内路径使用同一预算规则。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L100 | 原已勾 | 摘要输入的大工具正文设独立预算，头尾保留、标注省略，留下调用身份、必要参数、状态、关键错误和真实可用的回读引用；不改变原结果存储。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L101 | 原已勾 | 交接摘要固定覆盖目标／硬约束、已完成工作／决策、当前状态、验证／未解决问题、下一步、文件／符号／证据引用；合并旧摘要，剔除重复过程和无关日志。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L102 | 原已勾 | 有效 system／技能由冻结事实重建 baseline，不依赖模型摘要恢复。图片省略不冒充视觉理解，关键视觉信息须按下述回读契约保留。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L103 | 原已勾 | 先核查现有大结果限额、外置和读取入口。引用须能被实际工具解析，验证重开／分支有效性、临时文件生命周期及读取失败反馈；“数据库仍有原文”不等于模型可读取。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L104 | 原已勾 | 无可用回读入口时，不以占位引用作为关键信息的唯一保留方式：保留必要内容／近期图片，无法满足预算则明确失败，不扩大为新通用存储系统。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L105 | 原已勾 | 最终候选通过完整预算、内容完整性及收益检查；区分固定 system／工具、摘要和近期占用，固定开销超预算时直接报告原因。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L106 | 原已勾 | 摘要输入超限时逐档缩短工具正文和冗余日志；按已确认安全边界预先选择范围，不在恢复中盲目扩展图片／用户约束覆盖。跳过重复 prompt，每次发送须实际改变候选；受保护输入和旧摘要仍装不下则明确停止。三档候选与最多三次实际模型调用均有界，缩容与暂时错误共享实际调用额度，避免嵌套放大。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L107 | 原已勾 | 拒绝空、错误、带工具调用及未完整结束的摘要；收益判定与终止行为遵守第 4、5 节。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L122 | 原已勾 | 对每个终止分支保留已确认事实和真实消耗；未确认接收的 batch 不消费，已确认接收的输入不回滚为未读，恢复沿用既有执行语义。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L123 | 原已勾 | 同一次执行中无收益／额度耗尽即退出，不循环重试相同范围。后续仅由显式重试／恢复，或上下文、模型、工具配置有实际变化后的新执行重新判断；重开／后台事件不自动重试终止执行。不为此增加跨执行失败注册表。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L124 | 原已勾 | 将表内结果落实到 typed 决策／错误与测试，区分软阈值、硬预算、输入缩容、生成截断、无收益和提交失败。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L130 | 原已勾 | 固定代表性确定性 fixture：纯文本多轮、多图、大工具结果、超长单轮、system／工具固定开销大和摘要恢复。指定保留的约束、关键事实和继续执行结果，不依赖真实用户数据库。保留旧实现的估算／触发边界回归，不宣称具有实施前真实 LLM 任务质量基线。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L131 | 原已勾 | 用同组 fixture 确定触发线、近期比例、摘要／工具正文预算、压缩后余量、最小收益及总重试上限；集中为内部策略参数，不先暴露一组用户配置。提交选值依据和确定性边界测试。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L132 | 原已勾 | 将“合理收益”写成可执行谓词：硬预算满足、最终总量实际缩减、低于触发线且满足选定余量；把“没有明显新增内容”改为同一模型／工具及相同已确认内容下不再次压缩。固定开销占比导致不可达时按第 4 节失败，不无限追加 LLM 尝试。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L144 | 原已勾 | 图片：相同尺寸的不同编码／文件大小不因 Base64 产生巨大预算差；多来源、多图、未知尺寸回退一致。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L145 | 原已勾 | Usage：未知／零、快照／增量、缓存／推理包含关系正确；估算、校准和累计不混用。失败／取消／重试／摘要各自结算，基准不污染。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L146 | 原已勾 | 确认恢复：检查点与输出同事务，失败不安装；重开、编辑、复制、分支及模型／工具／continuation 变化正确失效或恢复。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L147 | 原已勾 | 范围：不同窗口、超长单轮、工具配对、用户约束、精确错误、后追加尾部与待接收 batch 的 token／字节上限路径均有用例；已有历史计划与执行内计划同时可选时，验证阈值优先已有计划、超限优先执行内计划，以及当前执行不可选时的历史计划回退。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L148 | 原已勾 | 总量与收益：分别覆盖固定开销大、摘要过长、近期交互过大；计入重建 system／工具，边界调整后复测。多截图“先压旧历史、再读图”不因误估反复压缩。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L149 | 原已勾 | 内容与回读：裁剪保留头尾与省略说明，原历史不变；经摘要中的引用实际取回必要文本／图片并继续任务，覆盖重开、分支和引用失效反馈。多次摘要不丢指定关键约束。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L150 | 原已勾 | 恢复终止：第 4 节每行有预期结果测试；覆盖无收益、截断、额度耗尽、软阈值失败、硬超限及确认拒绝，不发送非法请求或消费未确认 batch。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L151 | 原已勾 | 记录同组用例的压缩前后占用、再次触发前的新增量和摘要消耗；可获得时补缓存量与延迟，不把估算费用冒充真实账单或将缓存实测作为正确性测试前提。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L164 | 原已勾 | 手动压缩准备实际有效工具 schema，完整候选预算计入它们；保留冻结 Instructions 和 Summary／ContextBaseline 原子确认，不额外续跑。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L165 | 原已勾 | 最终 wire JSON 估算从 Core 移到 Protocol；视觉规则修订曾将估算器版本从 1 升到 2。本次 v3 补齐 Anthropic structured-output `output_config.format` 的计费输入粗估，不算入输出预留；v1／v2 checkpoint 均失效并完整重估，不改写历史或升级 schema。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L166 | 原已勾 | Provider 上下文容量拒绝在 Protocol 归一为 typed 错误，Runner 不解析原始错误 JSON。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L167 | 原已勾 | 多次真实 Summary 安装及后续请求的确定性交接回归，核验指定约束／状态／引用经过完整链路保留；不以单次 prompt 或合成摘要文字断言冒充全链路验证。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L168 | 原已勾 | 非空内部 checkpoint 使用内联 JSON snapshot 固定序列化契约，并审查字段与版本。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L169 | 原已勾 | 重写陈旧压缩文档，同步 README 的 Message＋可选 Part 边界及 16% B 近期保留，补齐未知／零、缓存、预算及降级限制。不宣称完成 live benchmark。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L175 | 原已勾 | 对持久化／公开契约变更同步 `DESIGN.md`、`PROTOCOL.md`、`MIGRATING.md` 和快照；展示变更补前端回归。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |
| 原 L176 | 原已勾 | 审查修复后先通过受影响模块与集成测试，再执行 `cargo fmt --all -- --check`、`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`；记录实际验证结果和阻塞项。 | [压缩完成基线；K02／K04／K05／K11 保持](#completed) |

</details>

<details>
<summary>todo-indexeddb.md：52 条原条目</summary>

| 旧定位 | 原记录 | 条目原文 | 当前归并位置 |
| --- | --- | --- | --- |
| 原 L33 | 原未勾 | 引入项目本地 `idb` 依赖，不通过 CDN 加载。 | [DATA-01—DATA-21](#products) |
| 原 L34 | 原未勾 | 使用一个数据库连接入口和版本化 schema，创建 `recovery` 对象仓库。 | [DATA-01—DATA-21](#products) |
| 原 L35 | 原未勾 | 用明确类型区分草稿、发送、创建、复制和分支恢复记录，避免 `any` 或无约束对象。 | [DATA-01—DATA-21](#products) |
| 原 L36 | 原未勾 | 保留现有记录语义，提供必要的读取、保存、删除和事务化转移操作，不增加无用途的索引或抽象层。 | [DATA-01—DATA-21](#products) |
| 原 L37 | 原未勾 | 写入普通数据快照，不直接写 Solid store/Proxy；利用结构化克隆，不无条件增加 JSON 编解码。 | [DATA-01—DATA-21](#products) |
| 原 L38 | 原未勾 | 写入操作等待事务提交完成；显式事务以 `tx.done` 为完成边界，不仅等待单次请求成功。 | [DATA-01—DATA-21](#products) |
| 原 L39 | 原未勾 | 事务中不等待 RPC、文件读取或其他无关异步工作。 | [DATA-01—DATA-21](#products) |
| 原 L40 | 原未勾 | 处理数据库升级阻塞、版本变更和连接异常关闭；旧连接响应版本变更并关闭，向用户明确提示需要刷新或关闭旧标签页。 | [DATA-01—DATA-21](#products) |
| 原 L41 | 原未勾 | `preferences.ts` 仅保留轻量偏好读写，移走 `persistSubmission()` 的业务持久化职责。 | [DATA-01—DATA-21](#products) |
| 原 L47 | 原未勾 | 迁移上表五类当前记录，不恢复或删除已废弃的 `ash.draft.*`。 | [DATA-01—DATA-21](#products) |
| 原 L48 | 原未勾 | IndexedDB 事务提交成功后，才删除相应 localStorage 旧记录；失败时保留源数据。 | [DATA-01—DATA-21](#products) |
| 原 L49 | 原未勾 | 迁移可重复执行，不覆盖 IndexedDB 中更新的记录；处理提交后尚未清除源记录就退出的情况。 | [DATA-01—DATA-21](#products) |
| 原 L50 | 原未勾 | 保留原消息、会话、分支身份、创建模型和精确输入参数，不在迁移时重新生成请求 ID。 | [DATA-01—DATA-21](#products) |
| 原 L51 | 原未勾 | 保留既有兼容规则：旧 uncertain 缺失 `mode` 时恢复为 `steer`；新记录明确保存原模式。 | [DATA-01—DATA-21](#products) |
| 原 L52 | 原未勾 | 损坏或无法迁移的操作恢复记录明确报错，不将其当作不存在并继续生成新身份提交。 | [DATA-01—DATA-21](#products) |
| 原 L53 | 原未勾 | 明确旧版本标签页仍可能写 localStorage 的升级边界，避免旧记录回流覆盖新状态。 | [DATA-01—DATA-21](#products) |
| 原 L59 | 原未勾 | 将 `pendingCreation()`、草稿恢复和保存改为异步存储访问。 | [DATA-01—DATA-21](#products) |
| 原 L60 | 原未勾 | 在导航准备边界等待目标 view 恢复完成，再发布到主会话或看板预览；渲染层只读取已准备的 view。 | [DATA-01—DATA-21](#products) |
| 原 L61 | 原未勾 | 为异步导航检查目标代次和存活状态，迟到恢复不能覆盖新输入、切换当前目标或复活已删除 view。 | [DATA-01—DATA-21](#products) |
| 原 L62 | 原未勾 | 同一目标的并发准备复用进行中的工作，避免重复创建 view 或恢复覆盖。 | [DATA-01—DATA-21](#products) |
| 原 L63 | 原未勾 | 保留项目新输入与各会话草稿隔离、离线编辑和缓存 view 的本地修改。 | [DATA-01—DATA-21](#products) |
| 原 L64 | 原未勾 | `completeSession()` 在同一事务中完成目标草稿保存、源草稿删除和创建记录清理。 | [DATA-01—DATA-21](#products) |
| 原 L65 | 原未勾 | 草稿转移提交成功后才更新内存归属；失败保留原草稿与创建身份，不替换既有 view/workspace。 | [DATA-01—DATA-21](#products) |
| 原 L66 | 原未勾 | 调整受影响的异步 action 契约和错误处理，不为迁移扩大无关组件职责。 | [DATA-01—DATA-21](#products) |
| 原 L72 | 原未勾 | create/send/copy/branch 均等待恢复记录事务提交完成，再调用对应 RPC；保存失败阻止此次提交并提示。 | [DATA-01—DATA-21](#products) |
| 原 L73 | 原未勾 | 重试复用原身份和输入快照，不读取后来修改的草稿重新构造请求，不因重连增加自动重放行为。 | [DATA-01—DATA-21](#products) |
| 原 L74 | 原未勾 | 结果未知保留记录，明确成功或明确拒绝按既有契约处理；清理失败可见，不静默当作持久化成功。 | [DATA-01—DATA-21](#products) |
| 原 L75 | 原未勾 | 清理按原请求身份执行，异步完成不能删除新的恢复记录或用户后续草稿。 | [DATA-01—DATA-21](#products) |
| 原 L76 | 原未勾 | 保留响应与订阅推送先后顺序下的确认逻辑，以及 originating view/pane 的操作归属。 | [DATA-01—DATA-21](#products) |
| 原 L77 | 原未勾 | 对同一 view 的保存、转移、确认和删除保持明确顺序，防止旧快照晚到覆盖新草稿。 | [DATA-01—DATA-21](#products) |
| 原 L78 | 原未勾 | 删除会话时清理对应本地记录并阻止旧任务回写；迟到响应不得重建已删除草稿。 | [DATA-01—DATA-21](#products) |
| 原 L84 | 原未勾 | 正常编辑期间持续保存草稿，防抖最终写入最新快照，输入事件不等待大数据持久化。 | [DATA-01—DATA-21](#products) |
| 原 L85 | 原未勾 | 切换、提交和迁移等需要保存完成的边界显式协调存储操作。 | [DATA-01—DATA-21](#products) |
| 原 L86 | 原未勾 | `visibilitychange` 隐藏时和 `pagehide` 仅尽力补存，不把关页事件视作可靠提交保证。 | [DATA-01—DATA-21](#products) |
| 原 L87 | 原未勾 | 草稿保存失败明确提示“草稿未保存”，不再静默吞掉错误或承诺刷新后一定恢复。 | [DATA-01—DATA-21](#products) |
| 原 L88 | 原未勾 | 区分配额不足、存储不可用和其他存储错误；IndexedDB 失败时不自动回退 localStorage。 | [DATA-01—DATA-21](#products) |
| 原 L89 | 原未勾 | 不以容量估算代替实际写入错误处理，也不把 IndexedDB 当作永久备份。 | [DATA-01—DATA-21](#products) |
| 原 L95 | 原未勾 | 单测环境提供 IndexedDB 测试能力；评估开发依赖 `fake-indexeddb`，事务与真实关页行为仍由浏览器回归验证。 | [DATA-01—DATA-21](#products) |
| 原 L96 | 原未勾 | 共用异步 seed/read/clear/wait-commit 测试工具，初始化数据完成后再启动应用恢复。 | [DATA-01—DATA-21](#products) |
| 原 L97 | 原未勾 | 将相关 localStorage 直接断言和 `Storage.setItem` 故障注入替换为新存储边界，保留偏好类 localStorage 测试。 | [DATA-01—DATA-21](#products) |
| 原 L98 | 原未勾 | 验证事务失败不发 RPC、转移原子性、重复迁移、失败保留源记录和原请求身份。 | [DATA-01—DATA-21](#products) |
| 原 L99 | 原未勾 | 验证写入顺序、删除与排队写竞态、慢恢复下的快速切换及主会话/看板预览隔离。 | [DATA-01—DATA-21](#products) |
| 原 L100 | 原未勾 | 验证接近现有 8 MiB 输入限制的大图片和多图，不再仅使用 1×1 PNG；恢复及发送不依赖 localStorage 配额。 | [DATA-01—DATA-21](#products) |
| 原 L101 | 原未勾 | 验证回复丢失后重新开页恢复原请求，服务端没有重复消息或重复创建。 | [DATA-01—DATA-21](#products) |
| 原 L102 | 原未勾 | 保留原模式与旧模式兼容、确认推送不误清新草稿、创建期间切换和编辑等已有回归。 | [DATA-01—DATA-21](#products) |
| 原 L103 | 原未勾 | 真实生命周期测试不将“合成 pagehide 后等待事务”当作关页可靠性的证明。 | [DATA-01—DATA-21](#products) |
| 原 L104 | 原未勾 | 验证输入框 DOM、焦点和已有 workspace 不因异步恢复或创建转移而无谓重建。 | [DATA-01—DATA-21](#products) |
| 原 L108 | 原未勾 | 更新 `web/README.md` 的存储职责、恢复、错误和页面生命周期说明。 | [DATA-01—DATA-21](#products) |
| 原 L109 | 原未勾 | 更新 `MIGRATING.md`，说明旧记录迁移与兼容边界，不改变服务端协议版本。 | [DATA-01—DATA-21](#products) |
| 原 L110 | 原未勾 | 运行 `npm --prefix web run typecheck`、`npm --prefix web test`、`npm --prefix web run format:check`、`npm --prefix web run build`。 | [DATA-01—DATA-21](#products) |
| 原 L111 | 原未勾 | 对照当前 package scripts 运行相关浏览器套件：`test:images`、`test:composer`、`test:controller`、`test:submission`、`test:session`、`test:branches`、`test:board`；真实写操作使用隔离后端 fixture。 | [DATA-01—DATA-21](#products) |
| 原 L112 | 原未勾 | 记录实际验证结果与未验证平台；不以构建通过代替事务、故障恢复或浏览器生命周期验收。 | [DATA-01—DATA-21](#products) |

</details>

<details>
<summary>todo-bot-workspaces.md：56 条原条目</summary>

| 旧定位 | 原记录 | 条目原文 | 当前归并位置 |
| --- | --- | --- | --- |
| 原 L28 | 原未勾 | W-01：盘点 Session.project_id、Project、执行准备、项目查询、订阅、Copy、停止和删除中的单项目假设。 | [ENV／BOT-01；共用环境解析](#module-environment) |
| 原 L29 | 原未勾 | W-02：确定最小强类型工作区引用，区分 Bot 自有工作区与已有项目工作区；避免同时保存可互相冲突的项目身份和 cwd。 | [ENV／BOT-01；共用环境解析](#module-environment) |
| 原 L30 | 原未勾 | W-03：实现工作区解析和查询，复用现有 Project 身份与目录；第一版不另建重复的目录注册表。 | [ENV／BOT-01；共用环境解析](#module-environment) |
| 原 L31 | 原未勾 | W-04：确定 Bot 自有工作目录的稳定位置、创建时机和清理规则，不使用虚假的业务项目挂靠。 | [ENV／BOT-01；共用环境解析](#module-environment) |
| 原 L32 | 原未勾 | W-05：Session 明确保存工作区绑定，将 parent_id／root_id 与执行位置解耦；允许经授权的跨工作区父子关系。 | [ENV／BOT-01；共用环境解析](#module-environment) |
| 原 L33 | 原未勾 | W-06：执行准备按当前 Session 的工作区创建文件／Shell 工具、装载项目指令、发现 Skills 并设置 MCP cwd，不复制父 Agent 的整套执行环境。 | [ENV／BOT-01；共用环境解析](#module-environment) |
| 原 L34 | 原未勾 | W-07：父级配置变化不隐式迁移已有 Session；工作区失效时报明确错误，不回退到其他目录。 | [ENV／BOT-01；共用环境解析](#module-environment) |
| 原 L35 | 原未勾 | W-08：与 SDK／Harness 执行环境任务对齐，避免分别实现两套环境绑定与解析。 | [ENV／BOT-01；共用环境解析](#module-environment) |
| 原 L39 | 原未勾 | C-01：明确宿主侧协作上下文：可信调用者、当前工作区、可访问范围和父子关系。配置来源区分项目会话与 Bot，工具接口保持统一。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L40 | 原未勾 | C-02：普通项目根 Agent 默认仅当前工作区；Bot 默认自身工作区，并从 Bot 配置读取额外允许项目；子 Agent 默认仅自身工作区。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L41 | 原未勾 | C-03：给现有 spawn_agent 增加可选 workspace_id；省略时解析调用者当前工作区，显式指定时验证可访问范围。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L42 | 原未勾 | C-04：在可信领域操作与存储事务边界校验跨工作区创建，不能只依赖提示词、工具入口或过期的执行快照。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L43 | 原未勾 | C-05：工作区选择进入创建幂等契约；同一工具调用改变目标应冲突，保留 Session、首输入和 Bot request_id 关联的原子保存。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L44 | 原未勾 | C-06：新增 list_workspaces，返回当前可用工作区的稳定身份与名称，标明当前默认项；未开放项目访问时仍可查询自身工作区。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L45 | 原未勾 | C-07：提供按工作区查询 Agent 摘要的能力，复用 Session 与 Runtime 状态读取；明确区分直属子和其他会话。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L46 | 原未勾 | C-08：保留 list_agents 原有自己／父／直属子语义；确定工作区查询使用独立工具还是可选参数，避免无意扩大默认查询范围。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L47 | 原未勾 | C-09：followup_task／send_message／wait_agent／interrupt_agent 继续使用 agent_id 与原协作关系，不增加更换工作区语义。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L48 | 原未勾 | C-10：创建、查询和后续派任务重新检查适用的访问范围；查看摘要不授予对无关会话的派任务、停止或接管权限。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L49 | 原未勾 | C-11：保留根／子角色上限、创建数量限制、输入模式、取消／超时和自动报告语义；不因跨工作区开放子 Agent 创建子树。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L50 | 原未勾 | C-12：保持 bot_reply 和可信渠道请求关联独立于项目工作区访问；不配置项目访问也能回复渠道和处理自身工作区任务。 | [OPS；BOT 工作区授权](#module-collaboration) |
| 原 L54 | 原未勾 | B-01：Bot 配置保留名称、启停和渠道；支持可选模型、Skills、MCP，以及协作的额外可访问项目工作区列表。 | [BOT 配置／装配](#products) |
| 原 L55 | 原未勾 | B-02：移除 Bot 页面／公开配置接口的完整 Profile 编辑与模板选择；不再让用户配置复杂本地／协作工具名单。 | [BOT 配置／装配](#products) |
| 原 L56 | 原未勾 | B-03：Bot 内部能力装配与普通 Profile 系统解耦；不以工作区配置修改普通会话的 Profile 定义或行为。 | [BOT 配置／装配](#products) |
| 原 L57 | 原未勾 | B-04：取消 Bot 必须绑定业务项目的创建约束；未配置任何项目时，也能创建 Bot、执行及在自身工作区委派。 | [BOT 配置／装配](#products) |
| 原 L58 | 原未勾 | B-05：调整 Bot 的固定项目协调提示，避免要求所有业务都必须委派；配置了项目访问也只是多一种可用能力。 | [BOT 配置／装配](#products) |
| 原 L59 | 原未勾 | B-06：Bot 管理入口不依赖先进入某个业务项目；项目名单只用于额外访问选择，不混作 Bot 自身工作区。 | [BOT 配置／装配](#products) |
| 原 L63 | 原未勾 | M-01：配置文件增加默认模型与子 Agent 默认模型，验证引用存在；字段名在实现时统一确定。 | [MODEL-01—MODEL-08](#products) |
| 原 L64 | 原未勾 | M-02：全局设置页提供两个默认模型的修改入口，明确与会话选择不同，统一配置文件和设置写入的权威来源。 | [MODEL-01—MODEL-08](#products) |
| 原 L65 | 原未勾 | M-03：新普通会话使用全局默认模型；新子 Agent 使用子 Agent 默认模型，未配置子模型则回退到全局默认，不自动继承父模型。 | [MODEL-01—MODEL-08](#products) |
| 原 L66 | 原未勾 | M-04：已有会话切模型只修改自身；新会话创建前的选择保存在待创建会话状态，不再调用全局默认修改接口。 | [MODEL-01—MODEL-08](#products) |
| 原 L67 | 原未勾 | M-05：Bot 模型保存为可选覆盖，区分跟随全局默认与显式指定；未指定时不能仅在创建时写死默认值却继续显示跟随默认。 | [MODEL-01—MODEL-08](#products) |
| 原 L68 | 原未勾 | M-06：Bot／父会话切模型不修改全局默认、子模型默认或已有子 Agent；全局默认变化不批量改写已有普通会话和子 Agent。 | [MODEL-01—MODEL-08](#products) |
| 原 L69 | 原未勾 | M-07：保持现有模型切换、活动执行与 provider continuation 的兼容边界，明确跟随默认的 Bot 在下一次执行生效，不热换在途请求。 | [MODEL-01—MODEL-08](#products) |
| 原 L73 | 原未勾 | L-01：确定项目访问撤销时在途任务是否停止；至少禁止新建和后续派任务，保留停止已有子 Agent及收尾报告的能力。 | [BOT 生命周期／界面；ENV／OPS 共用](#products) |
| 原 L74 | 原未勾 | L-02：明确已排队未执行任务的撤权检查时点，不能只校验提交时范围而漏掉后续启动。 | [BOT 生命周期／界面；ENV／OPS 共用](#products) |
| 原 L75 | 原未勾 | L-03：Bot／项目归档、工作目录不可用与删除的行为分别定义；不让导航隐藏自动等同于权限撤销或文件删除。 | [BOT 生命周期／界面；ENV／OPS 共用](#products) |
| 原 L76 | 原未勾 | L-04：保留按协作树停止和删除的整体边界，明确跨工作区子 Agent 的影响；删除 Bot 不误删业务项目目录。 | [BOT 生命周期／界面；ENV／OPS 共用](#products) |
| 原 L77 | 原未勾 | L-05：Agent 列表、详情与协作树展示所属工作区；工作区内其他会话与自己的直属子有明确身份区别。 | [BOT 生命周期／界面；ENV／OPS 共用](#products) |
| 原 L78 | 原未勾 | L-06：检查跨项目父子关系对项目快照、会话树、事件匹配、导航、Copy 和历史读取的影响，不要求父与子必须出现在同一项目快照。 | [BOT 生命周期／界面；ENV／OPS 共用](#products) |
| 原 L79 | 原未勾 | L-07：Bot 配置表单使用已有组件和资源选择封装；变更订阅与状态合并时保留草稿、焦点、选区和阅读位置。 | [BOT 生命周期／界面；ENV／OPS 共用](#products) |
| 原 L83 | 原未勾 | D-01：设计持久格式与显式离线迁移，保持原普通会话的项目工作区、历史、队列和父子关系不变。 | [COMPAT；BOT 旧配置转换](#acceptance) |
| 原 L84 | 原未勾 | D-02：明确旧 Bot 根工作区与旧子 Agent 项目绑定的转换，不能让已有历史会话隐式换目录。 | [COMPAT；BOT 旧配置转换](#acceptance) |
| 原 L85 | 原未勾 | D-03：制定旧 Bot 完整 Profile 配置的转换规则；不可转换的自定义指令／工具配置明确提示，不静默丢弃或扩大能力。 | [COMPAT；BOT 旧配置转换](#acceptance) |
| 原 L86 | 原未勾 | D-04：更新 DESIGN.md、PROTOCOL.md、COLLABORATION.md、MIGRATING.md 和 docs/bots.md，删除所有 Agent 必须共用工作目录等旧假设。 | [COMPAT；BOT 旧配置转换](#acceptance) |
| 原 L87 | 原未勾 | D-05：更新公开 DTO、工具 schema、前端类型和调用示例，说明默认继承、固定绑定、查看／控制及非沙箱边界。 | [COMPAT；BOT 旧配置转换](#acceptance) |
| 原 L91 | 原未勾 | T-01：普通项目 Agent 默认在当前项目创建子 Agent，行为与原来一致。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L92 | 原未勾 | T-02：Bot 无项目配置仍可执行、回复及创建子 Agent，子 Agent 默认使用 Bot 当前工作区。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L93 | 原未勾 | T-03：显式选择已允许项目后，子 Agent 的目录、项目指令、Skills 和 MCP cwd 全部来自目标工作区。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L94 | 原未勾 | T-04：不存在／无权访问的工作区被拒绝，不静默回退；子 Agent 不继承 Bot 的全部范围。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L95 | 原未勾 | T-05：父配置变化不改变已有子 Agent 的工作区；followup 保持原目录与历史。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L96 | 原未勾 | T-06：创建重试不重复建会话或首输入；同身份换目标冲突；渠道任务与报告仍关联原请求。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L97 | 原未勾 | T-07：跨工作区派任务、消息、等待、报告、停止与删除正确；不相关会话可见摘要不意味着可控制。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L98 | 原未勾 | T-08：覆盖授权撤销、排队任务、在途执行、重启恢复与收尾路径。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L99 | 原未勾 | T-09：覆盖两个全局模型默认、会话选择、Bot 跟随／覆盖和已有子 Agent 模型互不串改。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L100 | 原未勾 | T-10：迁移保留历史事实及已有工作区，迁移前预览、备份、失败回滚和重复执行行为可验证。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |
| 原 L101 | 原未勾 | T-11：按影响范围运行 Rust 测试、格式和 lint，以及前端类型／构建与浏览器交互回归，记录实际结果后再勾选。 | [总验收；BOT／ENV／OPS／MODEL 定向验收](#acceptance) |

</details>

<details>
<summary>todo-agent-sdk-harness.md：218 条原条目</summary>

| 旧定位 | 原记录 | 条目原文 | 当前归并位置 |
| --- | --- | --- | --- |
| 原 L13 | 原已勾 | DOC-01：完成核心执行链、宿主、协作、Bot 与接入边界审查，归纳 R1—R8，见第 19 节。 | [历史 review／规范记录；COMPAT-06 维护证据](#mapping) |
| 原 L14 | 原已勾 | DOC-02：查阅 Anthropic、LangChain／Deep Agents、Pi、OpenAI Agents SDK 与 DeepSeek Goal 的一手资料，校正 Harness 定义，见规范 N24。 | [历史 review／规范记录；COMPAT-06 维护证据](#mapping) |
| 原 L15 | 原已勾 | DOC-03：形成目标规范 v0.1，覆盖职责、身份、确认、环境、预算、Goal、工作流与恢复约束。 | [历史 review／规范记录；COMPAT-06 维护证据](#mapping) |
| 原 L16 | 原已勾 | DOC-04：把审查结论拆成下面的阶段、独立任务与验收矩阵。 | [历史 review／规范记录；COMPAT-06 维护证据](#mapping) |
| 原 L17 | 原未勾 | DOC-05：随实现记录每阶段实际交付、测试证据、公开 API 与生产契约变更，不能只勾“已讨论”。 | [历史 review／规范记录；COMPAT-06 维护证据](#mapping) |
| 原 L18 | 原已勾 | DOC-06：再次对照代码复审，形成规范 v0.2；修正权威范围、刷新、计量、恢复交接和版本证据，见第 21 节。 | [历史 review／规范记录；COMPAT-06 维护证据](#mapping) |
| 原 L53 | 原未勾 | B-01：记录开始实施时的 commit、相关未提交变更与测试基线；保留用户已有改动，不能把当前工作区视作干净基线。 | [BASE-01—BASE-06](#acceptance) |
| 原 L54 | 原未勾 | B-02：画出当前 `Resources::prepare_execution → engine::run → EngineEvent → Runtime::commit/completed → Store` 调用图，标出每次 IO 与任务边界。 | [BASE-01—BASE-06](#acceptance) |
| 原 L55 | 原未勾 | B-03：列出 AgentConfig、Agent、Capabilities、ModelContext、ActiveExecution、Scheduler、Reservation 的创建者、写入者与销毁时点。 | [BASE-01—BASE-06](#acceptance) |
| 原 L56 | 原未勾 | B-04：列出接受输入、授予启动资格、认领、接收、确认消费、Closing、执行终态和报告入队的事务／控制边界。 | [BASE-01—BASE-06](#acceptance) |
| 原 L57 | 原未勾 | B-05：记录 EngineEvent 每个变体是否需要应答、是否可丢弃、是否改变权威事实，作为 SDK 观察与控制拆分依据。 | [BASE-01—BASE-06](#acceptance) |
| 原 L58 | 原未勾 | B-06：盘点公开 API 的实际消费者：CLI、RPC、通道、模型协作工具、测试；区分生产入口和仅测试可见入口。 | [BASE-01—BASE-06](#acceptance) |
| 原 L59 | 原未勾 | B-07：列出 schema、MessageResult、InputOrigin、Session／Branch、Bot 配置与 RPC DTO 的兼容敏感点。 | [BASE-01—BASE-06](#acceptance) |
| 原 L60 | 原未勾 | B-08：固定现有取消、超时、暂停、Stop、Resume、重启和 Copy／Fork 行为表，后续结构提取逐项对照。 | [BASE-01—BASE-06](#acceptance) |
| 原 L61 | 原未勾 | B-09：为规范 D01—D11 建立决策记录入口，注明默认倾向和最迟决策阶段；实现中更新对应条目。 | [BASE-01—BASE-06](#acceptance) |
| 原 L62 | 原未勾 | B-10：确认迁移安全网覆盖真实已确认事实与外部效果窗口；缺口只补行为测试，不为每个新包装添加镜像测试。 | [BASE-01—BASE-06](#acceptance) |
| 原 L70 | 原未勾 | S-01：用现有公开类型写一份最小调用过程：构造模型和工具、初始输入、轻量身份、限制、启动、输出、等待结果；记录目前必须手写的宿主代码。 | [SDK-01—SDK-11](#assembly) |
| 原 L71 | 原未勾 | S-02：从测试宿主中提炼内存确认实现，完整处理 Stage、Commit、Inspect 和临时输出，避免把测试断言和生产行为一起搬入。 | [SDK-01—SDK-11](#assembly) |
| 原 L72 | 原未勾 | S-03：落定 D01：内存运行是否只提供首次输入，运行中输入如何提供；不支持的能力明确返回或不暴露。 | [SDK-01—SDK-11](#assembly) |
| 原 L73 | 原未勾 | S-04：让内存宿主分配或接受稳定 SessionId／MessageId／PartId，不要求持久 Project 或 SQLite Session 行。 | [SDK-01—SDK-11](#assembly) |
| 原 L74 | 原未勾 | S-05：明确确认返回前后谁持有 Parts 和候选 State；保持一次确认的唯一所有者，不让订阅者替执行器应答。 | [SDK-01—SDK-11](#assembly) |
| 原 L75 | 原未勾 | S-06：提供可等待的运行结果和取消入口，记录丢弃句柄、丢弃观察者、宿主关闭各自的行为。 | [SDK-01—SDK-11](#assembly) |
| 原 L76 | 原未勾 | S-07：定义公开过程输出如何区分临时片段、撤销／替换和已确认内容；不要直接导出内部控制消息作为普通事件。 | [SDK-01—SDK-11](#assembly) |
| 原 L77 | 原未勾 | S-08：保持输出通道有界，明确慢观察者与无人观察时的处理，执行不能等待一个永远不会应答的普通订阅者。 | [SDK-01—SDK-11](#assembly) |
| 原 L78 | 原未勾 | S-09：文档化进程内确认保证，不承诺持久恢复、外部副作用回滚或自动 exactly-once。 | [SDK-01—SDK-11](#assembly) |
| 原 L79 | 原未勾 | S-10：使用注入的模型和工具运行，不读取 Ash 全局配置，不启动 Web，不登记 Project，不打开 SQLite。 | [SDK-01—SDK-11](#assembly) |
| 原 L80 | 原未勾 | S-11：用公开 API 验证一次模型工具往返，结果包含工具事实、最终输出与累计用量。 | [SDK-01—SDK-11](#assembly) |
| 原 L81 | 原未勾 | S-12：验证取消模型等待、取消工具等待、宿主关闭、确认失败的收尾；确认失败后不安装状态、不再请求模型。 | [SDK-01—SDK-11](#assembly) |
| 原 L82 | 原未勾 | S-13：将最小示例作为可编译的 example 或外部集成测试，示例只能依赖公开 API。 | [SDK-01—SDK-11](#assembly) |
| 原 L83 | 原未勾 | S-14：对照 App 宿主找出确实重复的提交／输入／临时输出逻辑，只为稳定重复增加接口；不先发布巨型 Host trait。 | [SDK-01—SDK-11](#assembly) |
| 原 L91 | 原未勾 | O-01：为创建 Agent、投递 Followup／Inject、查询、等待和取消列出领域输入与结果，去掉对 ToolOutput JSON 的反向依赖。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L92 | 原未勾 | O-02：落定 D04：分别建模模型工具调用、用户／宿主入口与工作流调用的可信身份来源，明确谁能构造它们。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L93 | 原未勾 | O-03：区分调用来源、控制范围、历史 provenance 与展示身份；模型参数不能携带可直接生效的授权。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L94 | 原未勾 | O-04：定义稳定的操作幂等身份、适用范围与记录保留期；持久操作重启后仍去重，内存操作声明存活期保证；现有工具 PartId 映射保持，程序调用不伪造工具 Part。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L95 | 原未勾 | O-05：提取 typed 创建操作，保留创建 Session 与首输入同事务，以及同身份重试不重复占创建名额。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L96 | 原未勾 | O-06：提取 typed 投递操作，保留输入模式、原始来源、Bot request_id 关联和同参数重试语义。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L97 | 原未勾 | O-07：提取查询结果，保留当前父／自身／直属子可见范围；普通查询不启用队列、不消费报告。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L98 | 原未勾 | O-08：提取等待语义，区别执行内临时 wait 与工作流持久等待；二者不假装具有相同恢复保证。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L99 | 原未勾 | O-09：提取中断／取消操作，保留权限、停止屏障、等待收尾与排队输入保留行为。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L100 | 原未勾 | O-10：让现有模型工具只负责 JSON schema、参数解码、调用可信操作及结果编码，删除重复状态变更实现。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L101 | 原未勾 | O-11：向公开 App／宿主能力暴露程序调用路径，返回带类型的接受结果或运行引用，明确不是业务完成回执。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L102 | 原未勾 | O-12：集中现有根／直属子、数量、Profile 和控制关系规则，默认不扩权；不在这次提取中增加任意深度拓扑。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L103 | 原未勾 | O-13：同一幂等身份改参数必须冲突；调用者丢弃回复后重试仍得到同一已接受事实。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L104 | 原未勾 | O-14：补公开 API 的代码编排示例，完成创建、投递、等待结果及取消，不调用私有 ToolKind，不构造假 ToolContext。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L105 | 原未勾 | O-15：验证失效执行上下文、无关 Session、停止范围、删除目标及并发重复请求均保持明确错误和不变事实。 | [OPS-01—OPS-12](#module-collaboration) |
| 原 L113 | 原未勾 | A-01：把 Resources 中读取会话事实、选择模型、解析环境、装配工具／来源和启动执行分成清晰步骤。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L114 | 原未勾 | A-02：落定 D02：持久配置引用什么定义／装配选择；运行时如何解析成工具和资源句柄；不序列化闭包或 dyn 执行器。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L115 | 原未勾 | A-03：保留当前文件工具、基础指令、Profile、Instructions、Skills、MCP、Collaboration 作为默认装配。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L116 | 原未勾 | A-04：公开或提供受控的 Agent 定义选择入口，避免普通程序会话只能调用 `Profile::builtin`。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L117 | 原未勾 | A-05：支持有明确来源的自定义 Profile／指令组合，校验名称与选择项；持久历史保存固定选择，不在恢复时静默换角色。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L118 | 原未勾 | A-06：让基础工具与扩展清单可按调用场景装配，不因“通过 App 启动”就强制加载所有文件和 MCP 资源。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L119 | 原未勾 | A-07：区分工具声明上限、Profile 选择与实际执行授权，禁止换装配后恢复被角色禁用的能力。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L120 | 原未勾 | A-08：明确资源注入与配置文件加载的边界；独立 SDK 可直接注入，产品默认仍加载现有配置。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L121 | 原未勾 | A-09：配置更新只影响后续解析或明确刷新点，不改写冻结 system／历史 Context，不重定向活动环境；保留来源在准备边界经确认刷新执行器的能力。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L122 | 原未勾 | A-10：同步文件读取与配置解析留在阻塞工作边界，模型和工具执行不进入 Runtime 命令处理的长等待。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L123 | 原未勾 | A-11：用相同 Runtime 演示两个不同工具／指令装配，证明没有复制 Runner、队列、许可或提交逻辑。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L124 | 原未勾 | A-12：只有真实出现不同执行模型时再决定 D11 和执行后端契约；本阶段不为“多 Harness”先制造空实现。 | [ASM；K04／K06 中的来源与配置任务](#assembly) |
| 原 L132 | 原未勾 | E-01：落定 D03：Environment 在任务、Session、执行之间如何绑定与复用；活动执行取得稳定环境身份／目录绑定，区别于可刷新的来源内容与连接。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L133 | 原未勾 | E-02：建立最小环境描述，先覆盖解析后的工作目录、资源来源和必要生命周期，不预建通用容器调度平台。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L134 | 原未勾 | E-03：Project 继续表达产品归属；允许任务环境目录与 Project.directory 不同，不能靠新建假 Project 才能控制目录。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L135 | 原未勾 | E-04：默认未指定环境时保持当前 Project.directory 行为；默认路径变化必须有回归测试。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L136 | 原未勾 | E-05：子任务支持在受信任操作中选择或继承环境，明确继承规则和可用资源，不让模型声明任意可信环境句柄。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L137 | 原未勾 | E-06：文件读写、搜索、shell 和 PromptContext 使用同一解析后的工作目录。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L138 | 原未勾 | E-07：AGENTS、Skills、MCP 的发现与缓存键使用相应环境；在两 worktree 下不混用项目局部资源。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L139 | 原未勾 | E-08：资源缓存只共享可共享的连接与失效信息，不共享执行的已加载能力或可变 ModelContext。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L140 | 原未勾 | E-09：持久化恢复所需的环境绑定和仓库依据，恢复时目录缺失、仓库变化、worktree 已移除均明确处理。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L141 | 原未勾 | E-10：Git 集成支持准备受管理 worktree，记录仓库、基准提交与绑定关系；重试复用同一事实或报冲突。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L142 | 原未勾 | E-11：准备失败时记录已经创建的资源，允许可靠收尾或下次核对，不把失败等同于“什么都没发生”。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L143 | 原未勾 | E-12：定义环境持有与释放时点，执行、待验收产物或等待反馈仍引用时不清理 worktree。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L144 | 原未勾 | E-13：区分受管理环境与用户已有工作目录；清理不能删除用户修改、共享目录或无关 worktree。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L145 | 原未勾 | E-14：保留绝对路径、目录外路径、相对路径解析、取消和超时语义；环境路径不是权限或沙箱校验。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L146 | 原未勾 | E-15：公开 API 回归两个环境并行执行，分别验证文件工具、shell、AGENTS、Skills 与模型 Environment 一致。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L147 | 原未勾 | E-16：验证配置／Project 更新期间活动执行仍使用原绑定；取消、重启和删除运行正确释放或保留资源引用。 | [ENV-01—ENV-12；GIT 环境准备](#module-environment) |
| 原 L155 | 原未勾 | P-01：列出所有 Bot 特例：装配 Reply 工具、报告内容、Followup／Inject 选择、唤醒、失败暂停、取消、Stop、Resume、重启。 | [POL-01—POL-09](#module-runtime) |
| 原 L156 | 原未勾 | P-02：落定 D05：推进／路由决策需要哪些可信事实，哪些必须在完成事务内重新读取或校验。 | [POL-01—POL-09](#module-runtime) |
| 原 L157 | 原未勾 | P-03：把“执行终态”与“报告发给谁”“输入如何投递”“允许自动启动吗”“业务完成了吗”分别表达。 | [POL-01—POL-09](#module-runtime) |
| 原 L158 | 原未勾 | P-04：将 Bot 的报告路由和自动推进规则集中到明确领域边界，Runtime 仍实际发放资格和调度。 | [POL-01—POL-09](#module-runtime) |
| 原 L159 | 原未勾 | P-05：保持终态与完成通知同事务，保留确定性通知身份与恰当的重试／恢复去重。 | [POL-01—POL-09](#module-runtime) |
| 原 L160 | 原未勾 | P-06：保持完成事务读取父当前选定 Branch 的语义；不能预读后异步回调写入导致报告落错分支。 | [POL-01—POL-09](#module-runtime) |
| 原 L161 | 原未勾 | P-07：保持 Bot request_id 关联与子任务投递同事务，复用子 Agent 不覆盖旧任务返回路由。 | [POL-01—POL-09](#module-runtime) |
| 原 L162 | 原未勾 | P-08：保持普通完成报告 Inject、Bot 终态报告 Followup 的现有行为；进度消息不能启动空闲协调轮次。 | [POL-01—POL-09](#module-runtime) |
| 原 L163 | 原未勾 | P-09：保持人工暂停、失败暂停、Stop 与重启暂停不能由报告、配置刷新或普通查询解除。 | [POL-01—POL-09](#module-runtime) |
| 原 L164 | 原未勾 | P-10：区分 Bot 持久 enablement、进程内启动许可和停止屏障；不折叠成一个通用 enabled 字段。 | [POL-01—POL-09](#module-runtime) |
| 原 L165 | 原未勾 | P-11：保持 Closing 不重新打开，最终回复期间到达的报告与后续输入按现有模式排队。 | [POL-01—POL-09](#module-runtime) |
| 原 L166 | 原未勾 | P-12：驱动先提出下一步意图，宿主在当前状态下校验并接受；驱动不持有活动执行 Map、Semaphore 或另一份 Scheduler。 | [POL-01—POL-09](#module-runtime) |
| 原 L167 | 原未勾 | P-13：验证报告入队与 Stop 竞态、Bot 重启有排队报告、输入重复提交、乱序任务完成和删除父 Session。 | [POL-01—POL-09](#module-runtime) |
| 原 L168 | 原未勾 | P-14：复用既有 Bot 回归，将纯策略提取与“新增 Goal／Workflow 继续规则”分开审查。 | [POL-01—POL-09](#module-runtime) |
| 原 L176 | 原未勾 | H-01：明确 Runner 唯一持有的执行状态、确认能力、取消与用量，内部提取不得复制这些所有者。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L177 | 原未勾 | H-02：提取模型请求准备与准入，始终对最终 PreparedModelRequest 估计、校验并发送同一有效请求。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L178 | 原未勾 | H-03：提取有限请求尝试与退避，保持错误分类、取消、许可释放和累计用量；默认重试次数不变。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L179 | 原未勾 | H-04：提取流响应归并，保留 Parts 顺序、推理耗时、工具调用去重、Stop 边界及 continuation 兼容性。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L180 | 原未勾 | H-05：提取工具批次执行，保持现有 chunk 边界与并发行为，不把原来可能顺序的效果意外全并行。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L181 | 原未勾 | H-06：保持 MCP 真正目标的 timeout／permit 策略，不能只应用网关工具的策略。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L182 | 原未勾 | H-07：提取输出截断与临时预览转换时，保留文本／附件顺序、UTF-8 边界、共享 head／tail 预算与图像。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L183 | 原未勾 | H-08：压缩保持独立的触发、范围、摘要、候选与校验边界；Runner 继续拥有调用和确认顺序。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L184 | 原未勾 | H-09：真实需要时开放摘要模型／提示词、触发／保留偏好、请求重试与工具批次配置；默认值先完全保持。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L185 | 原未勾 | H-10：明确可配置策略不能绕过覆盖游标、有效上下文、输入预算、确认和来源权限不变量。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L186 | 原未勾 | H-11：保持 Summary 与完整最新 ContextBaseline 共同确认、尾部更新保留及 continuation 失效规则。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L187 | 原未勾 | H-12：保持真实 ContextLimit 只按约定恢复，摘要有限实际尝试与较小输入候选共用正确额度。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L188 | 原未勾 | H-13：以现有请求／批次／压缩行为测试验证提取；没有第二策略消费者时不发布只包一层函数的插件 trait。 | [ENGINE；K01—K06／K11 的相应机制](#modules) |
| 原 L196 | 原未勾 | R-01：落定 D06：执行结果保留哪些机器可判断的失败类别，如何与已有 `MessageResult::Failed(String)` 共存或切换。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L197 | 原未勾 | R-02：运行时保留协议、工具、取消、预算、确认和外部结果未知等必要类别与来源，不让流程靠匹配展示文案分支。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L198 | 原未勾 | R-03：明确正常停止、Yield、截断、失败、中断与取消的结果，不将 Preserved 投影为真实执行成功。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L199 | 原未勾 | R-04：区分执行完成、步骤验收、Goal 完成与 Workflow 完成，逐个指定可接受的证据。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L200 | 原未勾 | R-05：为实际 Git 场景定义最小 Artifact 引用，关联来源步骤／执行、仓库／环境、版本和读取方式。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L201 | 原未勾 | R-06：测试和审查绑定实际内容版本；有相关未提交／未跟踪文件时不能只记 HEAD；后续内容变化使旧证据失效，不沿用易变路径充当版本证明。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L202 | 原未勾 | R-07：分别定义窗口预算、传输字节、单执行累计限制、多执行 Goal／Workflow 限制和共享并发。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L203 | 原未勾 | R-08：落定 D09：先支持哪些可可靠计量的硬限额，缺失用量、估算费用和未报告消耗怎样表达。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L204 | 原未勾 | R-09：为共享限额定义唯一预留／准入／结算所有者，明确并发尝试、取消和失败后的释放与计量。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L205 | 原未勾 | R-10：重试、摘要、中断与失败的已报告用量计入对应范围；区分增量与累计快照，用稳定尝试身份在各范围内去重，嵌套 Goal／Workflow 不重复记账。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L206 | 原未勾 | R-11：明确 Goal 轮数和 Workflow 步骤尝试的准入扣减时点，过期的排队预留不计为已执行工作。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L207 | 原未勾 | R-12：当前 Provider 未报告或成本未知时保持未知，文档不能声称精确的费用硬上限。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L208 | 原未勾 | R-13：限额耗尽阻止新的准入并记录明确结果；是否取消活动调用由策略明示，不悄悄伪造成功。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L209 | 原未勾 | R-14：验证两个并发子执行共享预算、摘要与重试消耗、过期结果、取消释放及未知统计，保证总限额不被竞争绕过。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L210 | 原未勾 | R-15：模型尝试从调用适配器起计数，立即错误也消耗额度；区分准备失败、等待许可、实际发送与 Provider 统计，不能因无法确认发送而无限重试。 | [RESULT；K02 尝试计数／K11 BUDGET](#module-result) |
| 原 L218 | 原未勾 | W-01：落定 D07：根据 Git 顺序流程与反馈等待定义最小 WorkflowRun／Step 身份、状态与记录形状。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L219 | 原未勾 | W-02：每个运行保存来源任务、目标仓库／分支、环境、当前步骤、必要预算和控制范围。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L220 | 原未勾 | W-03：步骤明确 Agent 执行、直接程序操作、验证与外部等待等职责，不强制所有步骤使用模型。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L221 | 原未勾 | W-04：区分步骤与步骤尝试，运行结果携带活动尝试身份；旧尝试不能覆盖新尝试。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L222 | 原未勾 | W-05：通过 O 操作启动 Agent 并关联执行事实，不复制一份“另一个真实执行状态”。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L223 | 原未勾 | W-06：直接程序操作在 Runtime 分发外运行，明确取消、超时、输出预算与子进程收尾。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L224 | 原未勾 | W-07：步骤成功依赖对应证据；失败可按有限策略修改、重试或阻塞，不能只看模型回复。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L225 | 原未勾 | W-08：定义等待条件和可恢复关联，不能把一个进程内 Future 或 Tool wait 宣称为持久等待。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L226 | 原未勾 | W-09：外部事件验证来源、去重身份、运行／步骤、尝试与产物版本；重复和迟到事件结果明确。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L227 | 原未勾 | W-10：已接受事件、步骤结果和后续推进事实保持一致提交，实际下一执行仍通过 Runtime 准入。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L228 | 原未勾 | W-11：暂停阻止后续推进；是否同时取消活动步骤由操作明确；新事件不能自动解除暂停。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L229 | 原未勾 | W-12：取消保留已发生效果与产物，终止后不再启动下一步，补偿操作另有明确授权和身份。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L230 | 原未勾 | W-13：重启后识别运行／等待／中断／未知外部结果，从已提交事实核对，再由显式恢复入口继续。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L231 | 原未勾 | W-14：定义查询与观察视图，状态来自结构化记录，订阅断开不改变运行状态。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L232 | 原未勾 | W-15：定义运行删除、Session 删除、产物保留与环境释放之间的规则，避免悬空控制或提前清理。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L233 | 原未勾 | W-16：新增存储经现有 Store 工作线程与 Runtime 写入，明确 schema 和离线迁移，不引入平行消息日志。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L234 | 原未勾 | W-17：公开 API 回归 Agent → 程序验证 → 外部等待 → 新事件 → 完成，并覆盖等待期间重启和重复事件。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L235 | 原未勾 | W-18：保存步骤尝试与 Agent 执行的可靠关联；终态提交时记录交接事实，或按已关联终态幂等补齐，覆盖执行已结束但业务回调未运行即崩溃的窗口。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L236 | 原未勾 | W-19：步骤结果与后续意图一致提交，实际启动在提交后经 Runtime 准入；覆盖意图已提交尚未启动、启动后回复丢失、恢复重复分发，不能只依赖内存回调。 | [FLOW-01—FLOW-13](#orchestration) |
| 原 L244 | 原未勾 | G-01：定义输入任务：本地请求或 Issue／Webhook，保存稳定事件身份、仓库、目标分支与请求范围。 | [GIT-01—GIT-15](#products) |
| 原 L245 | 原未勾 | G-02：落定 D10：本流程允许哪些外部操作，分别说明 commit、push、PR 创建、反馈跟进与合并的授权来源。 | [GIT-01—GIT-15](#products) |
| 原 L246 | 原未勾 | G-03：准备并绑定受管理 worktree，保存基准 SHA；同任务重试复用或明确冲突，不能重复造目录。 | [GIT-01—GIT-15](#products) |
| 原 L247 | 原未勾 | G-04：检查已有修改和资源归属，不能通过 reset／clean 丢弃用户工作来“准备干净环境”。 | [GIT-01—GIT-15](#products) |
| 原 L248 | 原未勾 | G-05：装配实现 Agent 的角色、工具、环境与输入，输出执行引用和变更／提交版本。 | [GIT-01—GIT-15](#products) |
| 原 L249 | 原未勾 | G-06：测试步骤可以直接运行项目命令，保存命令、环境、退出码、输出引用和被测试版本。 | [GIT-01—GIT-15](#products) |
| 原 L250 | 原未勾 | G-07：审查步骤绑定明确版本和验收要求，记录问题／结论与来源，避免把自然语言“looks good”当无条件通过。 | [GIT-01—GIT-15](#products) |
| 原 L251 | 原未勾 | G-08：修复后使旧测试／审查证据失效，重新执行必要验证；限制修改回合与资源消耗。 | [GIT-01—GIT-15](#products) |
| 原 L252 | 原未勾 | G-09：提交前核对工作目录与目标版本，保存 commit SHA；验证失败时不进入发布步骤。 | [GIT-01—GIT-15](#products) |
| 原 L253 | 原未勾 | G-10：推送保存远端、分支、操作身份和预期提交；结果未知时查询远端，不盲目重复执行后续动作。 | [GIT-01—GIT-15](#products) |
| 原 L254 | 原未勾 | G-11：PR 创建使用可核对的任务关联／操作身份，已有匹配 PR 时复用；超时恢复先查询，不重复创建。 | [GIT-01—GIT-15](#products) |
| 原 L255 | 原未勾 | G-12：保存 PR 外部引用、目标分支、提交版本和关联步骤，区分宿主已接受意图与平台已成功执行。 | [GIT-01—GIT-15](#products) |
| 原 L256 | 原未勾 | G-13：反馈等待保存明确条件，接收评论／审查／CI 事件时验证来源、去重身份与对应提交。 | [GIT-01—GIT-15](#products) |
| 原 L257 | 原未勾 | G-14：迟到的旧提交 CI 通过不能放行新提交；暂停期间反馈可记录但不能直接唤醒下一步。 | [GIT-01—GIT-15](#products) |
| 原 L258 | 原未勾 | G-15：用有限策略处理反馈修复、重新测试与重新审查，不把普通模型重试计作业务修复轮次。 | [GIT-01—GIT-15](#products) |
| 原 L259 | 原未勾 | G-16：定义失败、阻塞、成功、取消与等待人工的可查询状态，展示可追溯证据，不只展示最后一次模型回答。 | [GIT-01—GIT-15](#products) |
| 原 L260 | 原未勾 | G-17：最小流程不默认自动合并；若实现合并，单列授权、版本核对、竞态和恢复任务。 | [GIT-01—GIT-15](#products) |
| 原 L261 | 原未勾 | G-18：结束后按产物保留和资源引用规则清理受管理 worktree；失败和未知结果保留必要调查依据。 | [GIT-01—GIT-15](#products) |
| 原 L262 | 原未勾 | G-19：使用受控 Git 仓库及假的远端适配验证主流程与重复调用，不为了测试向真实仓库创建 PR 或发消息。 | [GIT-01—GIT-15](#products) |
| 原 L263 | 原未勾 | G-20：覆盖准备后崩溃、外部效果后未确认、PR 创建超时、重复 Webhook、反馈等待重启和取消期间迟到结果。 | [GIT-01—GIT-15](#products) |
| 原 L264 | 原未勾 | G-21：落定测试／审查使用的内容快照或指纹，覆盖相关暂存、未暂存及未跟踪文件；控制验收期间写入，核对发布 commit 与已验证内容，记录内容等价映射的采用条件。 | [GIT-01—GIT-15](#products) |
| 原 L272 | 原未勾 | Q-01：落定 D08：Goal 绑定范围、单范围数量、完成主张接受方式与所需验收级别，不复制某项目全部限制。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L273 | 原未勾 | Q-02：定义目标内容、修订、活动／暂停／阻塞／完成等最小生命周期与操作返回，不复用 MessageResult 当 Goal 状态。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L274 | 原未勾 | Q-03：目标变更通过可信操作和 Runtime 提交，查询返回已确认状态；过期修订更新必须冲突。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L275 | 原未勾 | Q-04：实现创建、读取、编辑、暂停、恢复、阻塞、完成和清除当前目标的语义，清除不删除历史事实。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L276 | 原未勾 | Q-05：用户命令、程序 API 和模型工具使用相同目标操作，分别校验权限，模型不能直接自报恢复授权。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L277 | 原未勾 | Q-06：目标状态服务单独挂载时不自动调度；续跑驱动消费已确认目标和宿主当前许可。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L278 | 原未勾 | Q-07：通过已有 Section 投影最新目标、修订、进度、约束和验收依据；目标真值不放在摘要或 UI Todo 中。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L279 | 原未勾 | Q-08：明确投影频率与准备边界，目标更新和工具执行前的可见性一致，不将 `Extension::prepare` 变为状态变更入口。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L280 | 原未勾 | Q-09：持久 active 与进程内 armed／准入许可分离，重启／Fork／Copy 默认不自动恢复推进资格。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L281 | 原未勾 | Q-10：续跑只在控制范围允许的空闲点预留，校验目标身份／修订、暂停／Stop、后代工作与预算条件。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L282 | 原未勾 | Q-11：人工输入优先于尚未准入的自动轮次；避免自动消息长期占据 FIFO 前列或饥饿人工请求。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L283 | 原未勾 | Q-12：准入前后按需要校验修订与控制状态，过期预留丢弃不扣已执行轮数，不启动旧目标。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L284 | 原未勾 | Q-13：明确取消当前执行、暂停目标、清除目标和停止范围的区别与收尾，取消不自动重启下一轮。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L285 | 原未勾 | Q-14：有限轮数、Token、时间等使用已定义的预算所有者；额度耗尽留下明确阻塞／结果，不继续无限循环。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L286 | 原未勾 | Q-15：区分模型完成主张与验收证据；Git 目标按版本绑定测试／审查，普通目标可以采用明确的较轻策略。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L287 | 原未勾 | Q-16：相同阻塞如何识别、何时等待人工或停止由具体策略定义，不靠重复注入“继续”掩盖无进展。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L288 | 原未勾 | Q-17：压缩后从结构化状态重新投影目标；保留约束与证据，防止摘要遗漏改变完成条件。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L289 | 原未勾 | Q-18：验证目标编辑与排队续跑竞态、人工暂停、预算耗尽、重启 active 未授权、压缩和最终完成。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L290 | 原未勾 | Q-19：验证普通单轮请求无需 Goal，固定 Git 工作流可独立运行，Goal 作为可选组合不成为所有入口的必需项。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L291 | 原未勾 | Q-20：在可信 Goal 变更／推进操作的提交边界校验目标修订，明确旧修订工具批次的暂停或重新决策策略；上下文投影不代替授权校验，不声称可撤销已开始的外部效果。 | [GOAL-01—GOAL-10](#orchestration) |
| 原 L299 | 原未勾 | M-01：写协调者拆解 → 并行执行 → 汇总证据 → 继续／完成的公开调用过程，与固定 Git 流程对照复用点。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L300 | 原未勾 | M-02：代码协调者和模型协调者使用相同创建／投递／查询／等待／取消操作，不复制一套通信工具。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L301 | 原未勾 | M-03：动态任务返回机器可用结果与产物引用，协调者不读取另一执行的私有可变上下文。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L302 | 原未勾 | M-04：明确相关工作复用子 Session，独立视角或不同职责再创建，沿用当前委派成本与边界指引。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L303 | 原未勾 | M-05：并行任务分配环境与资源范围，显式处理共享目录冲突，不把“两个 Agent”当成文件隔离。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L304 | 原未勾 | M-06：声明任务数、并发、共享预算、等待、失败传播及资源释放规则；等待不耗尽子执行所需许可。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L305 | 原未勾 | M-07：保持默认根／直属子拓扑；若实际需要更深层，单列权限、报告、取消、数量与恢复变更后再开放。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L306 | 原未勾 | M-08：区分进程内动态编排示例与持久 Workflow；只有后者按 W 记录运行与恢复位置。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L307 | 原未勾 | M-09：验证部分失败、结果乱序、父暂停、子取消、预算耗尽、重复投递和迟到报告的行为。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L308 | 原未勾 | M-10：以相同内核和 Runtime 运行固定 Git 流程与动态协调示例，检查新增编排未复制压缩、用量或提交代码。 | [MULTI-01—MULTI-06](#orchestration) |
| 原 L316 | 原未勾 | X-01：将核心能力校验中硬编码的 `COLLABORATION_TOOLS`／`bot_reply` 知识改为装配层明确声明。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L317 | 原未勾 | X-02：区分已知但角色不可用、未选中、来源撤销和未知名称，保持配置错误与默认权限行为。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L318 | 原未勾 | X-03：保留 Profile tools／skills／mcp_servers 的现有选择和历史兼容，不借通用化恢复被禁用的工具。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L319 | 原未勾 | X-04：来源替换只影响所属工具和上下文，保持工具顺序、执行器刷新与已加载技能的一致性。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L320 | 原未勾 | X-05：保持 `ToolEffect::SkillLoaded` 的 typed 效果与确认规则，不为 Goal／Workflow 增加任意 JSON 效果执行器。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L321 | 原未勾 | X-06：长期资源的持有、缓存、失效、关闭和最后引用释放可解释，单任务结束不误关其他执行共用连接。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L322 | 原未勾 | X-07：观察输出沿用稳定 Session／Message／Part 关联，必要时加入已实现的 Workflow／Step／Goal 修订关联。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L323 | 原未勾 | X-08：诊断能区分排队／准入／实际尝试／确认／外部结果未知，日志和 tracing 不成为恢复事实源。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L324 | 原未勾 | X-09：慢观察者关闭、订阅释放和页面断开不阻塞确认、不取消无关执行、不重新授权队列。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L325 | 原未勾 | X-10：新增日志、产物引用和错误输出不包含 API 密钥、平台凭证或不受控的大请求内容。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L326 | 原未勾 | X-11：只为真实领域建立小边界，不扩成任意生命周期事件总线、动态插件加载平台或全局服务定位器。 | [K04／K06 扩展；K13 观察与诊断](#modules) |
| 原 L334 | 原未勾 | C-01：每阶段写清实际新增／改变的公开 API、schema、输入来源、结果类型、权限和默认行为。 | [COMPAT；实施与验收](#acceptance) |
| 原 L335 | 原未勾 | C-02：内部提取不需要公开 RPC 时不扩协议；确需暴露才同步 DTO、错误、分页／订阅与类型生成。 | [COMPAT；实施与验收](#acceptance) |
| 原 L336 | 原未勾 | C-03：新 Goal／Workflow／Environment 数据定义 schema 版本和完整离线迁移路径，保留当前启动不自动迁移规则。 | [COMPAT；实施与验收](#acceptance) |
| 原 L337 | 原未勾 | C-04：迁移前后核对旧 Message／Part／Branch、Delivery、Usage、基线和 summary 游标，不改写历史用量与效果。 | [COMPAT；实施与验收](#acceptance) |
| 原 L338 | 原未勾 | C-05：分别定义 Fork、Copy、Edit、Regenerate、分支切换对新引用的影响，不复制控制权和自动续跑许可。 | [COMPAT；实施与验收](#acceptance) |
| 原 L339 | 原未勾 | C-06：删除 Session／Bot／Workflow／Goal 时按各自契约取消、等待和清理，避免悬空目标或错误删除共享资源。 | [COMPAT；实施与验收](#acceptance) |
| 原 L340 | 原未勾 | C-07：说明旧版本对新 schema 的拒绝与回退限制；回滚代码不宣称可以直接打开新数据库。 | [COMPAT；实施与验收](#acceptance) |
| 原 L341 | 原未勾 | C-08：当前实现交付一项后同步 DESIGN，对外行为同步 PROTOCOL／COLLABORATION／领域文档，README 只列已交付能力。 | [COMPAT；实施与验收](#acceptance) |
| 原 L342 | 原未勾 | C-09：目标规范保持目标与现状区分，更新 D 决策和本清单证据；历史审查文档保留日期，不伪装成当前契约。 | [COMPAT；实施与验收](#acceptance) |
| 原 L343 | 原未勾 | C-10：公开示例覆盖独立 SDK、代码协作、不同环境、最小 Git 与 Goal 组合，不依赖测试私有入口。 | [COMPAT；实施与验收](#acceptance) |
| 原 L344 | 原未勾 | C-11：Rust 变更运行对应 crate／模块测试，交付前运行 workspace 测试、格式与 Clippy。 | [COMPAT；实施与验收](#acceptance) |
| 原 L345 | 原未勾 | C-12：触及 CLI 时验证退出码、Ctrl-C、drain、仅输出已确认内容与资源释放。 | [COMPAT；实施与验收](#acceptance) |
| 原 L346 | 原未勾 | C-13：触及 Web 时按 frontend-review 规范执行类型、构建、受影响测试和实际浏览器回归，保证阅读／焦点／滚动连续性。 | [COMPAT；实施与验收](#acceptance) |
| 原 L347 | 原未勾 | C-14：增加外部集成时使用本地 fixture／受控后端验证授权、去重、超时、未知结果和恢复，不把真实平台调用当单元测试。 | [COMPAT；实施与验收](#acceptance) |
| 原 L348 | 原未勾 | C-15：记录本轮实际执行的命令、通过数量与未覆盖范围；本文件的勾选不能替代验证证据。 | [COMPAT；实施与验收](#acceptance) |
| 原 L373 | 原未勾 | V-ALL：为 V01—V14 记录实际覆盖位置和保证范围；未覆盖项写明限制，不用正常路径成功替代竞态与恢复验证。 | [总验收矩阵](#acceptance) |
| 原 L377 | 原未勾 | PATCH-01：明确本补丁对应任务 ID、类别和实际阻碍，避免同时重命名、搬文件、改协议和加业务行为。 | [每个补丁的完成条件](#acceptance) |
| 原 L378 | 原未勾 | PATCH-02：代码仍可编译，状态所有者与提交顺序未被复制，新增抽象有真实消费者。 | [每个补丁的完成条件](#acceptance) |
| 原 L379 | 原未勾 | PATCH-03：默认行为保持或有明确变更说明；不能靠更新原本正确的断言掩盖行为变化。 | [每个补丁的完成条件](#acceptance) |
| 原 L380 | 原未勾 | PATCH-04：执行相称的行为／契约验证；没有因低影响重排增加重复测试，也不以只测私有实现代替公开 API 验收。 | [每个补丁的完成条件](#acceptance) |
| 原 L381 | 原未勾 | PATCH-05：同步本阶段涉及的生产契约、迁移和公开示例；保留未交付项状态。 | [每个补丁的完成条件](#acceptance) |
| 原 L382 | 原未勾 | PATCH-06：记录验证命令、结果和限制；不提交密钥、日志、临时数据库或生成产物。 | [每个补丁的完成条件](#acceptance) |

</details>

<details>
<summary>todo-roadmap.md：5 条原条目</summary>

| 旧定位 | 原记录 | 条目原文 | 当前归并位置 |
| --- | --- | --- | --- |
| 原 L121 | 原未勾 | ALL-01：实施前记录代码与测试基线，将 todo15 未完成项映射到现有测试，只补真实缺口；不根据旧勾选状态重做模式与队列。 | [执行顺序；BASE／DATA 优先交付](#order) |
| 原 L122 | 原未勾 | ALL-02：交付 IndexedDB 的存储、旧记录迁移、异步恢复与发送确认完整链路，保留精确原身份；不只替换 setItem 调用。 | [执行顺序；BASE／DATA 优先交付](#order) |
| 原 L123 | 原未勾 | ALL-03：落定并交付全局／子 Agent 默认、会话局部选择和 Bot 跟随／覆盖；复用同一模型解析边界。 | [执行顺序；BASE／DATA 优先交付](#order) |
| 原 L124 | 原未勾 | ALL-04：交付公开内存运行示例和程序协作入口，各自保留确认与权限保证；不先公开巨型生命周期接口。 | [执行顺序；BASE／DATA 优先交付](#order) |
| 原 L125 | 原未勾 | ALL-05：统一 Environment 与 Bot 工作区的事实关系和迁移方案，完成通用装配／环境底座；分别接入 Bot 产品与 Git worktree。 | [执行顺序；BASE／DATA 优先交付](#order) |

</details>
