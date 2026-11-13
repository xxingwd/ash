**扩展、上下文与文件变更整合说明及本地项目对照**

核对日期：2026-10-28。Ash 以 `.worktrees/extensions-context` 的未提交实现为准；参考项目来自主目录
`tmp/codex`、`tmp/opencode`、`tmp/pi`、`tmp/kimi-code` 的本地源码快照。本文区分已实现行为与建议，
没有把参考项目的做法直接改入 Ash，也不代表对它们最新线上版本的评价。

**改了什么，以及概念怎么对应**

这次同时完成执行准备、协作行为和文件变更记录三部分。统一的核心是可解释的数据流和事实来源，
而不是让所有功能都变成插件或拼接成一个系统提示词。

| 概念 | 当前职责 | 不承担的职责 |
| --- | --- | --- |
| Agent | 固定配置、基础工具、环境与来源定义 | 本轮已加载技能和动态执行能力 |
| Runner State | Capabilities、模型投影、来源版本和压缩计划 | 另一份持久事实或共享会话 actor |
| ToolEffect | 类型化技能加载效果，提交前验证并纳入候选状态 | 反读工具名/JSON 参数、历史回放时重新激活 |
| Extension | 在明确执行边界观察领域资源，贡献上下文及候选工具 | 动态插件加载、消息投递、直接改历史 |
| PrepareBoundary | Start / ModelRequest / ToolBatch | 新增公开的执行阶段 |
| PrepareOutput | 按来源封闭的完整观察变体及可选工具集 | 任意类别拼接、自行提交、绕过 Profile |
| EffectiveContext | 从历史折叠出的每类最新值、diff 与回放 | 第二份持久事实或更新日志 |
| ValidatedTransition | 绑定已验证的 Parts 与对应候选 State | 独立传递互不关联的提交内容与状态 |
| ContextUpdate | Instructions、SkillCatalog、ActiveSkill、McpCatalog、Agents 五类完整观察值 | 任意字符串 key、通用 JSON 插件状态 |
| Context Part | 当前执行 Message 中按时间追加、可持久化回放的宿主上下文变化 | 用户排队输入、独立 context Message |
| ContextBaseline Part | 初始及成功压缩后的完整有效上下文，内部持久化且不进入 DTO | Summary 内部字段、公开 Context 更新 |
| Profile | 固定行为指引和能力选择配置 | AGENTS.md 规则文件 |
| Tool::targets | 从类型化参数声明明确文件目标，供文件记录使用 | 从 shell 正文猜路径、文件访问授权或触发 AGENTS 发现 |
| Message.changes | 本次执行的文件净变更摘要，patch 单独读取 | 模型 Context、操作归因证明 |

`Agents` 是协作 Agent 概览，`Instructions` 才是 AGENTS.md。AGENTS 读取与准备现集中在 instructions.rs，
直接复用共享 InstructionFile；协作来源命名为 Collaboration，内容类别保持 Agents。

装配也收敛到 App 的显式来源列表：PromptContext 只负责工作环境，不隐式安装 Instructions。
Skill::prepare 一次生成目录、持续正文和加载器，删除未被 App 使用的静态安装路径；工具刷新拆为
来源替换、基础选择和 Skill 能力启用。Agent 仅保存固定定义；Runner 为每次执行创建独立 State。
来源观察、类型化 ToolEffect 和 Parts 投影先形成候选 State，容量与能力校验均在提交前完成；
确认成功后只替换状态。摘要压缩沿同一路径，成功时将含保留尾部变化的完整最新有效 Context 提升为
baseline，与 Finished Summary 原子提交；旧窗口更新只从模型投影移除，持久历史不变。失败或取消保留
原上下文，提交失败不会提前改变投影或消耗计划。Summary 不再保存 context。64 KiB 策略保持不变。

App 拥有 Instructions / Skills / Mcp 资源。协作适配器通过受限命令读取 Runtime 的当前会话事实。
Runner 协调准备，Store 提交持久事实，协议层仅把同一份事实翻译为供应商请求。

```mermaid
flowchart LR
  A[Instructions / Skills / MCP / Collaboration] --> B[Extension.prepare]
  H[已确认 State] --> C[候选 State / 归属、能力、投影与容量校验]
  B --> C
  T[工具结果 / ToolEffect] --> C
  C --> D[Committer / SQLite 确认]
  D --> E[一次替换已验证 State]
  E --> F[协议适配器 / 模型请求]
```

没有变化不重复追加；没有观察的类别不变；显式空值撤销该类别。错误保持为错误，不伪装成空目录。
工具定义相同、连接句柄变化时仍替换执行器；真实工具定义变化才使不兼容的私有 continuation 失效。
执行开始观察全部来源；后续模型请求前观察 Agent 概览和 revision 已变化的来源；工具批次前重新观察全局与 cwd 规则。
Skill / MCP 没有逐请求无条件重读，磁盘变化也不是 watcher 实时生效。

对应代码：`crates/ash-core/src/context.rs`、`ash-agent/src/extension.rs`、`ash-agent/src/engine.rs`、
`ash-app/src/extensions.rs`、`ash-app/src/collaboration.rs`、`ash-app/src/runtime.rs`。

**给模型的提示词实际上怎么组织**

| 位置 | 内容 | 表达方式 |
| --- | --- | --- |
| system | 配置的系统提示词、Profile、环境、当前工具的使用指引 | 段落与 Markdown；环境使用 environment_context 标签 |
| Context Part / baseline | 动态规则、目录、启动指定的持续 Skill、协作概览 | 结构化保存；baseline 渲染为 context 标签，后续变化渲染为 context_update 标签 |
| tool result | 运行中 skill 工具加载的正文、MCP 调用结果、同步协作回复 | 保留各工具的结果语义；不是所有文本都变成 Context |
| tools 参数 | 工具名、描述、完整参数 schema | 提供商原生工具定义，不用 XML 代替 schema |

五类动态 Context 共用类别标签。初始和压缩后的 baseline 使用 `<context kind="...">`；
后续变化使用 `<context_update kind="...">` 并保留既有前缀。例如以下更新的路径和正文为示意：

```text
<context_update kind="instructions">
This replaces all previous context of this category. An empty value revokes it. Historical tool results remain facts.
These instructions apply to the current working environment. Global instructions appear first, followed by cwd instructions. When they conflict, cwd instructions take precedence. Direct user instructions take precedence over these files.

Instructions from /home/user/.agents/AGENTS.md:
全局规则……

Instructions from /workspace/AGENTS.md:
当前 cwd 规则……
</context_update>
```

其余类别用 skill_catalog / active_skill / mcp_catalog / agents。目录主要是 Markdown 列表，
激活 Skill 正文包含名称、来源和相对资源路径基准，MCP 包含服务说明、instructions 与工具目录。
运行中加载 Skill 则返回 `<skill_content name="...">`，其资源列表使用 `<skill_files>`。

所以当前采用的是“类 XML 分段标签 + Markdown/原文”，没有 XML parser，也不保证整体是合法 XML。
路径、名称、描述等元数据统一转义 `& < > " '`，环境与 Skill 工具结果共用同一函数；AGENTS、Skill
正文及 MCP instructions 保留原文。转义只影响模型文本，不改存储内容、工具参数或实际路径。
程序识别 Context 依靠 Rust enum、宿主 Part 类型和序列化数据，不通过扫描这些标签恢复事实。
动态 Context 在供应商请求中投影为 user-role 内容；它仍是宿主上下文，不是新用户输入或新授权。
XML 标签不会赋予消息 system/developer 优先级。

系统提示词也不是永远不变：环境、Profile 或可用工具使用指引变化仍会改变它。此次迁出的主要是
动态 AGENTS 正文、Skill 目录/持续正文和 MCP 目录。缓存收益需要实际请求观测，不能仅凭结构保证。

**AGENTS.md 的发现与适用方式**

1. 执行开始读取 `~/.agents/AGENTS.md` 和 `<cwd>/AGENTS.md`；没有用户目录时跳过全局文件。
2. 工具批次前仍只重新观察这两份来源，明确目标不会扩展规则范围。
3. 顺序是全局、cwd；每份保留来源路径和原文，不解析 Markdown 为另一种规则语言。
4. 文件变化按 Instructions 整类替换；压缩内部保留结构化有效值，Fork/Copy/重启沿原消息事实恢复。

目前不向上发现 cwd 之外的项目祖先规则，不支持 AGENTS.override.md / CLAUDE.md 等别名，也不从 shell
正文推导目标。每份 AGENTS 上限 64 KiB。外部路径访问继续允许，但不会触发额外规则读取。

AGENTS 和 Skill 的来源边界现在一致：全局配置加当前 cwd。Skill 仍然只把名称和描述放进目录，
正文按需加载；同名 cwd Skill 覆盖全局 Skill。安装器为发现 Git 仓库中的技能可以递归查找，
这属于安装过程，不改变运行时发现范围。

**协作与文件记录的影响**

协作采用 spawn_agent / send_message / followup_task / wait_agent / list_agents / interrupt_agent。
输入分 Active 与 Passive，工具结果只返回元数据；正文通过执行边界的 Received 引用统一接收。
等待不消费正文，超时或取消不取消子执行。子终态与 Passive 完成通知同事务提交，Stop/重启
暂停不会被通知解除。完整契约见 [COLLABORATION.md](../COLLABORATION.md)。

文件记录是执行任务的独立职责：启动时建立私有 Git 基线；无 Git 时记录明确 write/edit 目标的修改前内容。
工具包装覆盖整个已安装目录，包括 Profile 暂未启用、随后被 Skill 激活的工具，普通 Extension 刷新不会绕开记录。
执行终态、文件记录和协作结果输入在同一 SQLite 事务提交。Copy 独立复制记录和 patch，Fork 共享原消息；
重启不事后补算中断执行。Web 展示摘要并按需取 patch，CLI 输出计数。

Git 记录表示执行时间区间内的净差异，不证明每一行都由该 Agent 独占修改；同时运行的 Agent 或用户修改同一目录
可能进入同一时间区间的差异。无 Git 时不承诺记录任意 bash 写入。快照不携带完整 patch，文件摘要不进入模型上下文。

SQLite 当前 schema 10，旧 schema（含 9）原样拒绝且不修改，使用新的 data-dir；RPC v2 前后端需一起使用。
旧 schema 离线迁移脚本已移除，不凭今天的文件给历史补造规则或 diff。
所有实现仍在 worktree，当前运行服务没有随此次整合自动切换。

**与 tmp 中项目的对应关系**

| 参考源码 | 本地实现观察 | Ash 可取之处及差异 |
| --- | --- | --- |
| Codex：core/src/context/world_state/agents_md.rs；core/src/context/user_instructions.rs | 持久快照比较、相同不发、变更替换和明确撤销；AGENTS 用 INSTRUCTIONS 标记，含 directory | 与 Ash 的 Context diff 方向一致；其片段带类型元信息。Ash 选择同一 Message 的 typed Part |
| Codex：core/src/agents_md.rs；ext/extension-api/src/contributors.rs | 项目根到 cwd 的规则发现；多个 contributor 与不同上下文作用域 | Ash 的单 prepare 接口更小，发现范围明确限定为全局与 cwd |
| OpenCode：core/src/instructions/index.ts；session/instruction-state.ts | 统一 Source、规范 JSON、read/render、Unavailable 与 Removed、持久 baseline/fold | 与 Ash 最接近；Ash 以封闭 enum 和原消息历史替代任意 key 与额外 instruction-state 表。Ash 读取失败直接阻止准备，不等同于其临时不可用保留旧值 |
| OpenCode：core/src/config/plugin/instruction.ts | 全局/祖先/配置来源和 watcher；会区分临时不可用与删除 | Ash 用执行边界观察，组件较少，不能宣称同等即时刷新 |
| Pi：coding-agent/src/core/system-prompt.ts、skills.ts、resource-loader.ts | AGENTS 包 project_instructions 标签，Skill 用 available_skills XML 字段并转义；先目录后按需读正文，支持祖先继承 | 类 XML + Markdown、Skill 目录与按需正文适合 Ash；Ash 不采用祖先继承 |
| Kimi：agent-core-v2/src/agent/profile/context.ts；agentsMdReminder/agentsMdReminderService.ts | 组装系统规则、Git 根到 cwd 祖先文件、监听变化；对近期工具访问路径补规则提醒 | Ash 只观察全局与 cwd，在工具前确认这两份来源的变化，不引入路径触发的嵌套发现 |

以上路径均位于主目录 tmp/<项目> 的相应源码树内；这里比较具体机制，不按项目整体复杂度排名。

**最终收敛与验证**

本轮已明确 AGENTS 只看全局配置与 cwd，模型文本包含 cwd 规则优先于全局、直接用户要求优先于
文件规则的说明。Skills 使用相同的发现边界，同名由 cwd 覆盖全局，正文仍按需加载。
不实现项目根识别、祖先遍历或按工具目标发现嵌套规则。

命名、元数据转义及目录总量边界已补齐。默认系统指令说明 Context 替换、文件规则优先级与来源性质。
Runner 对当前有效 Skill/MCP/Agent 目录渲染文本设置合计 64 KiB 上限，包含保留类别、标签和转义后
字节；超限在提交和工具应用前报错，不静默丢弃条目。这个上限不涵盖整份历史或正文，也不代替模型
请求预算。Context 多次整类替换仍会累计在历史中，由既有压缩机制处理。

普通 Skill 工具结果与 ActiveSkill Context 保留各自生命周期；不新增通用资源框架、XML parser
或插件生命周期注册表。此前整合验收为 Rust 485 passed / 1 ignored、前端 116 个用例、
离线恢复 4 个用例及文件变更/Context/看板浏览器回归；这些结果证明已覆盖的程序行为，不能证明模型必然遵守
目录规则，也没有验证提示词 token 成本和缓存命中率。

两层来源收敛后的验证：Rust workspace 487 passed / 1 ignored；Clippy（-D warnings）、rustfmt、
git diff --check、前端类型检查与 116 个单元测试通过。本轮未修改 Web 交互，未重跑浏览器回归。

完整架构收敛后的验证：Rust workspace 492 passed / 1 ignored；Clippy（-D warnings）、rustfmt、
git diff --check、前端类型检查与 116 个单元测试通过。新增回归覆盖元数据转义、正文原样保留、
保留目录参与总量检查、超限不提交 Context，以及减少启用项后重试成功。本轮未重跑浏览器回归。

装配入口与工具选择局部整理后的验证：Rust workspace 494 passed / 1 ignored，Clippy（-D warnings）、
rustfmt 与 git diff --check 通过。新增回归覆盖环境与来源设置顺序独立、选择目录外 Active Skill 被拒绝；
前述规则、能力、事务及恢复测试保持通过。本轮未修改前端，未重跑前端和浏览器测试。

Review 修复后的验证：Rust workspace 516 passed / 1 ignored，Clippy（-D warnings）、rustfmt、
git diff --check、前端类型检查、116 个单元测试和 build 通过。回归覆盖固定工具跨来源刷新、完整目录
Profile 校验、候选状态拒绝提交、同步回复与普通 FIFO 分流，以及 Git 覆盖范围、rename patch 和
非 Git 空文件存在性变更。文件变更浏览器用例使用 80 条消息证明正文实际卸载，检查展开、patch 缓存、
进行中的读取及独立 pane 的状态隔离；文件变更和滚动浏览器回归通过。浏览器使用模拟 RPC 驱动真实
组件，后端由 Rust 测试验证；未重跑完整浏览器套件或真实模型端到端测试。

web 同步完成后，执行器继续使用显式 State 和已校验转换，同时接入模型借用、工具原位并发、请求
准备复用及步骤边界发布。默认子模型选择遵循当前全局配置；Skill 安装与已安装目录发现分别校验。
当时 web 同步快照的最终验收记录为：Rust 533 passed / 1 ignored，前端 154 个单元测试和
18 个相关浏览器脚本通过。该结果不代表之后并行修改已自动进入本 worktree；后续任务与历史基线
统一维护在 [todo.md](../todo.md#completed)。
