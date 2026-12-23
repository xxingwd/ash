# 执行准备与 Context

本文描述已实现的准备链路，历史验收见[迭代记录](iteration-baseline.md)。

App 持有 Instructions、Skills、Mcp 领域模块；协作适配器读取 Runtime 当前事实。模块通过一个
Extension trait 返回 PrepareOutput，Runner 是唯一协调者。Runtime 不读取规则文件、发现技能
或连接 MCP；这些工作在执行任务及其阻塞工作线程中完成。

来源使用稳定字符串标识：core、profile、environment、instructions、skills、mcp、collaboration、goal，
自定义来源不需要扩展中央枚举。AGENTS 的读取与准备集中在
`ash-agent/src/instructions.rs`，直接使用共享 InstructionFile；AGENTS.md 与协作 Agent 状态无关。
当前状态通过 list_agents / wait_agent 查询。旧 Agents Context 已退役，仅由离线迁移转为非实时历史 Text。

App 在单一装配点显式提供扩展来源列表。`with_prompt_context` 只设置 cwd；Agent 将环境、固定
Core/Profile 配置也适配为相同的 section contribution，不通过另一条 system 拼接路径注入。
默认宿主使用 `Instructions::workspace()` 读取项目规则。`Skill::prepare` 从同一份已发现目录
生成 SkillCatalog、ActiveSkill 和加载器，不再提供提前安装能力的静态 install_skills 路径。
`Agent` 只保存固定 AgentConfig、基础工具目录、环境快照和来源列表。
Runner 的 `State` 独占本轮 Capabilities、模型上下文和压缩计划。Capabilities
保存来源工具、有效执行器和本轮已加载技能；每次执行独立创建，不反向修改 Agent 定义。

```text
固定 Agent + 已确认 State + 来源观察 / 工具结果
  → 候选 State：来源替换、Context diff、类型化效果、模型投影
  → 校验归属、重名、Profile、技能能力、有效目录及内容容量
  → 按最终工具定义保留有效 continuation
  → Committer / SQLite 确认 Parts
  → 一次替换已验证 State
  → 下一模型请求
```

来源工具与投影共同进入候选状态；没有 Context diff 的句柄刷新也走相同的校验和替换流程。
每次请求准备观察来源的完整当前快照，资源缓存与失效由来源自己持有；观察、校验或提交失败
不会消费待确认差异，下次准备仍与已确认 Context 比较。

工具通过 `ToolOutput.effects` 返回 `ToolEffect::SkillLoaded { name, tools }`。Runner 只处理
明确的效果，不按工具名或 JSON 参数识别技能。成功结果的全部工具引用在确认前校验，候选
状态同时记录技能名和启用能力；未注册的引用不能留下部分激活。效果不序列化、不进入 RPC，
历史回放不会重新激活它们。持续 ActiveSkill 仍由本次来源准备计算能力。

Parts 的字节限制、append_current、有效目录 64 KiB、完整投影 8 MiB 与 continuation 更新都在
提交前完成，并封装为私有 ValidatedTransition，绑定待确认 Parts 与对应候选 State。提交失败丢弃整个候选值；提交成功后仅替换 State，不再运行可能失败的本地变换。
摘要压缩也先验证替换后的投影，再确认 Finished Summary；失败保留原上下文及压缩计划，并
沿原有 Summary 生命周期记录失败或取消。

## 观察与替换

PrepareBoundary 只有 Start、ModelRequest、ToolBatch。执行开始和每个模型请求前观察全部来源；
工具批次前只对 `revalidate_before_tools()` 返回 `true` 的来源再次调用 `prepare`。
Instructions 复查项目规则，Skills 和 MCP 按修订号刷新，普通日期变化不会触发工具批次拒绝。没有轮询、文件 watcher、通用事件
总线或每会话常驻 Agent。

PrepareOutput 是 `sections: Vec<ContextUpdate>` 与可选 `tools: ToolContribution`。每个来源返回
自己拥有的完整 section 快照，宿主验证 update 的来源与 Section 的 source/key 唯一性。
一次完整观察中省略曾有的可撤销 section 会产生显式撤销；未观察来源仍保留原值。初次为空
无需记录。Core/Profile 在窗口内固定，Environment 携带明确类型化字段。历史由内部 baseline 与
按时间追加的 ContextRecord 构成；执行期 EffectiveContext 只保留每个身份的最新值，集中负责
语义 diff、类别访问和压缩回放，不是另一份持久事实。重复来源、越权类别及工具重名都会拒绝。
列表排序后比较类型化语义值，无变化不提交；新版 renderer 不因字节变化重写历史记录。
读取失败保留为错误，不能冒充空目录或撤销。

PrepareOutput.tools 的 None 表示未刷新，Some 完整替换该来源候选集，并显式指定独立于调度的
能力选择策略（Selected、Always、Skill 或 Mcp），不从来源标识推断策略。新 Profile 下，
Selected/Always 遵守工具名单，Skill 加载器和 Mcp 执行器分别遵守技能与服务范围；旧持久
Profile 保留 Always/Skill 自动启用及 Mcp 按工具名单选择的语义。
Runner 在执行开始、完整目录到齐后统一校验 Profile；显式安装到 Agent 的基础工具不因来源刷新
丢失。后续按固定选择、Profile、持续激活技能和本次执行已加载技能计算可用工具。候选工具不等于全部开放。完整 schema 保留在
普通模型工具定义中；MCP 完整 schema 通过 `mcp_search` 按名称或关键词获取，再使用固定的
`mcp_call { name, arguments }` 入口调用。MCP 执行器仍在 Capabilities 中按 Profile 和技能选择，
不逐一加入模型的 tools 数组；目录说明不代替参数定义。两个入口的定义不包含动态目录或 schema，
名称、描述与服务说明变化通过 McpCatalog 更新通知，保留已有模型工具前缀。
仅 schema 改变不产生目录 diff；下一次搜索读取当前 schema，调用错误时应重新搜索。
空查询仅返回名称和简述；非空查询返回完整定义。搜索结果使用带 kind 的 catalog/schemas
枚举，超过 64 KiB 时明确报错，避免被通用工具输出截断破坏 JSON。
搜索和调用仅访问本轮已选择的 MCP 能力，刷新后使用新执行器；搜索结果保留历史事实，
不会重新启用已撤销的能力。仅句柄变化也必须应用；仅模型可见工具定义变化才
失效对应 continuation，不按 Arc 地址比较。私有 provider 数据保存有效工具定义的 SHA-256，
新执行和重启后用它校验 continuation，稳定工具集不会因 Agent 重新创建而误失效。候选状态在校验及必要的 Context 确认后生效。

Runner 对完整有效值中的 SkillCatalog 和 McpCatalog 渲染文本设置合计 64 KiB 上限，
包含保留而未刷新类别及标签、转义后的实际字节。超限在 Context 提交和候选工具应用前返回配置错误；
不静默截断目录或开放一份与目录不一致的工具集。可减少启用的 Skill/MCP 或缩短名称后重新执行。
这是当前有效目录的文本字节限制，不是历史总量或模型 token 限制；正文及完整工具 schema 仍受
现有请求预算约束，AGENTS 仍有每份 64 KiB 的读取上限。

## 来源词汇与角色可用性

`Extension::tool_names()` 是装配来源的固定本地工具词汇，默认空；实际可执行工具仍只能来自
基础目录或已观察的 ToolContribution。只有该来源已经贡献过 `Some(ToolContribution)` 时，它的
声明才参与严格 Profile 的完整名称检查。核心能力层不再认识协作工具常量或特判来源 ID。

- 未知名称／拼写错误仍为准备失败，模型不被调用。
- 合法但当前角色不提供的声明名称可以留在 Profile 中；没有执行器就不进入模型工具目录，
  强行调用也只是未知工具错误，声明不提供任何授权或 Skill 扩权。
- `tools: None` 为未观察：首次没有工具贡献时不能靠声明掩盖缺失；已观察后保留旧候选。
- `Some` 完整替换实际工具；`Some(empty)` 可撤销全部执行器，但固定词汇仍表示这些名称合法。
  因此“名称合法”和“当前可用”分开，已加载 Skill／历史 ToolEffect 不能复活被撤销执行器。
- 已提供但不在 Profile 名单内的普通工具不启用；声明不会扩大工具选择或改写历史。

App 的 Collaboration 来源自己声明根／子／Bot 角色共享的九个合法名称（含工作区只读查询），并仅提供当前角色的
实际执行器；词汇从本层 ToolKind 名称导出。SDK 的自定义来源可以用其它名称做同样选择，不需要
把产品工具名塞进 ash-agent。仅把来源 ID 命名为 `collaboration` 不再隐式获得旧名称豁免。
来源声明是注入的运行时定义，不写入 Context、AgentConfig 或持久历史，不新增任意 JSON 效果。

公开 `ash-agent/tests/tool_declarations.rs` 验证合法不可用／强行调用、来源缺失或未观察、拼写错误、
执行器撤销；原 App 的 Bot／普通根／子角色回归保持。词汇机制自身不改持久协议；
该机制首版对应 schema 27／RPC 14；现行版本见[迁移指南](../MIGRATING.md)。
旧 Extension 实现因默认方法保持源码兼容；依赖核心对 `collaboration` 名称特判的自定义宿主须改为
显式声明，不能继续依靠字符串冒充装配事实。

## Goal 状态来源

默认内置Harness的goal/current Section仅读根当前结构化目标，Start/ModelRequest及批前观察；
清除或Copy无Goal时显式textNone撤销旧投影。更新仍经候选确认，不改旧baseline/历史，不从
摘要猜状态。根read_goal/update_goal工具执行权限由真实角色及严格Profile选择决定，最终
操作另做修订CAS；可见性不授权，准备钩子不调度。samebatch工具可以并发，GoalPause/Block
不撤销已开始效果；业务状态接受和工具结果确认不是同一个事务。详见[Goal](goals.md)。

## 新定义的执行窗口

AgentConfig 在一次执行内不可变。若宿主明确更新持久定义（例如离线转换旧 Bot 的固定 Profile），
后续执行 Start 观察到不同的 core/profile 时，必须先确认新的 ContextBaseline，再请求模型。
reset_baseline 使用现有语义清除旧 context updates／opaque continuation／预算校准，不改旧 Parts、
旧 baseline 或历史冻结正文。相同 typed 值保持旧字节，不能把今天 renderer 更新当作定义变化。
ModelRequest 与显式 ToolBatch 观察仍拒绝固定值改变；压缩不能把第三方来源变成固定定义所有者。
确认失败不安装新窗口、不中途调用模型。`engine/tests/definition.rs` 的四项门闩／拒绝回归与
`ash-app/tests/bot_migration.rs` 的真实旧 baseline 迁移先红后绿回归覆盖此边界。

## 唯一事实与模型投影

宿主首次准备时将有效值保存为内部 `ItemBody::ContextBaseline { values, system }`。
values 是 `ContextRecord { update, text, model_text }` 数组，text 为确认时冻结的模型段落正文，system 是窗口
完整冻结前缀。后续变化以 `ItemBody::Context { update: ContextRecord }` 按时间追加到当前执行的
Message，保留已有请求前缀。二者均经 Committer 持久化，不增加 context Message、队列输入或
独立上下文日志。Baseline 不进入公开 DTO。公开 Context 按批保存去重后的变化类型，Web 据此显示中文简介。
项目指令更新和移除使用不同类型。自定义扩展只显示“扩展上下文已更新”，不公开来源名、键、路径或正文。模型不能流式生成这些宿主 Part。

统一 renderer 按 Core、Profile、Environment、Instructions、Collaboration、Skills、MCP 和
自定义来源排序，把初始有效段落放入 system。运行中变化只追加 Context；正常 skill 加载依然
返回真实 ToolOutput。Section 使用 source/key 身份，text=None 撤销，Some("") 是显式空正文；
Environment 保存 cwd/date/utc_offset/os/arch 的观察值。

system 段落使用 `<context kind="...">`；后续 Context 变为 ModelItem::Context，使用冻结 text 渲染为
`<context_update kind="...">`。三个模型协议共用文本投影，适配器只负责编码，不再各自拼接
提示词。工具调用和结果先闭合，再写后续 Context。确认只证明输入准备已持久化，不表示远端
模型已经处理。历史规则、正文和工具结果从不回写。
内部 ResponseEnd 保存模型回复边界，ContinuationReset 清除其前的私有 continuation 并保留
reset 标记；两者均不生成模型正文、不进入公开过程计数，也不改变最后 Text 的展示与复制。

提示词使用固定分段标签与内部 Markdown，三个协议共用一份 Context 投影。环境、来源路径、
名称、描述和 Skill 资源路径统一转义 `& < > " '`；AGENTS、Skill 正文和 MCP instructions
保留原文。转义只用于模型文本，不修改存储值、工具参数或实际文件路径。这里不引入 XML parser，
正文仍可能包含标签，程序身份与事实始终由 Rust 类型和宿主 Part 决定。

默认宿主通过与其他扩展相同的准备流程读取项目根目录的 AGENTS.md。首次有效指令随私有
基线进入 system，已建立基线后新增、修改或删除才追加 Context。工具目标不改变规则范围。
工具批次前若发现规则变化，整批工具以“未执行”结果与新 Context 一起确认，让模型重新决定。
文件范围与错误语义见 [AGENTS.md](agents.md)。

## 资源与恢复

MCP 模块按工作目录及实际配置复用连接，配置替换不影响仍持有旧句柄的已启动请求；新准备
使用新目录和完整 schema。失败初始化不保留半连接，进程随连接释放，App 收尾后关闭资源。
Skill 发现保留内置、全局、当前 cwd 覆盖及错误语义，目录与加载器来自同次观察。技能重载只失效
Skills，配置保存只失效发生变化的领域；重载不会无故重启 MCP。

成功压缩先按已确认覆盖游标压缩原快照，之后以ModelRequest边界重新观察动态来源（包括
Store中的结构化Goal），与候选最新effective合并、刷新capabilities，再验证完整token/payload/
收益。新baseline与Finished Summary一次确认，成功前不安装；固定Core/Profile仍拒变，不
借手动压缩的Start采用新定义，不把第三方动态Section当固定来源。摘要期间来源改变可以在
这次边界被重投影，不需等下一正常模型循环；同typed值仍保留原冻结正文，旧Parts不回写。

Summary只保存摘要正文、覆盖位置和耗时，不保存context，也不作为Goal恢复权威。新system
由本次候选冻结段落组装；恢复直接读取保存的system字节，不以新版renderer重新生成。
旧窗口的Context更新从模型投影移除，持久历史保持不变。来源观察失败、候选验证失败、取消
或提交失败保留原模型上下文/capabilities/压缩计划；失败不伪装来源撤销，Summary不先Finished
再刷新。先应用coverage再rebasing，避免清除Context items改变执行前缀的位置。
Fork只取所选前缀；Copy保留冻结正文和baseline system，不解析历史文本中的Agent身份，
也不复制资源或协作权限。
恢复旧历史不读取今天的文件重写过去。下一次新执行才观察当前外部状态。

统一 Prompt 窗口最初随 SQLite schema 20、Web 协议 v11 切换；当前schema为27、协议为v14，
schema 23 及更早库拒绝启动，须先通过离线脚本迁移，不能用今天的环境补造缺失历史。
前端 Context 默认折叠，通过原 Part 身份和展开状态
展示，不将目录正文当成正在运行的步骤。协议与兼容边界见 [PROTOCOL.md](../PROTOCOL.md)、
[MIGRATING.md](../MIGRATING.md)。协作结果交付见 [COLLABORATION.md](../COLLABORATION.md)。

## 统一输入接收与等待

轮中输入接收复用上述候选状态、来源准备和确认过程；Received 保存消息引用，Context 仍保存
可覆盖的状态。当前执行只接收 steer 和 inject；followup 等待下一执行。已排队用户 followup
可提升为当前执行的 steer，未消费时回退，原始提交模式不变。inject 不自动唤醒空闲会话；
显式 Resume 可一次性授权仅有 inject 时启动。wait_agent 只等待 Runtime 的临时唤醒条件，不消费输入、不替代 Extension，
也不改变 Skill/MCP 能力启用方式。版本与迁移以 [MIGRATING.md](../MIGRATING.md) 和
[PROTOCOL.md](../PROTOCOL.md) 为准。
