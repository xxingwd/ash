# Prompt 模块化与上下文更新 TODO

## 目标方案

统一采用：**初始全量 system，窗口内追加 user 更新，压缩时重建 system。**

已在 `feat/prompt-context` worktree 实现以下设计；实现清单与验证结果见下文。旧数据库升级与默认嵌入式构建的限制见末尾。

```text
首次请求
  全部模块快照 → 组装并确认 system 基线 → 用户任务 → 模型

后续请求
  获取当前快照 → 与最后确认状态比较
    无变化：直接请求
    有变化：确认并追加 user ContextUpdate → 模型

压缩
  已确认的最新模块状态 → 重建 system
  已确认的对话历史     → 生成摘要
  新 system + 摘要 + 未覆盖尾部 → 原子确认新窗口
```

## 核心约束

- **统一来源**：Core、Profile、Environment、Instructions、Collaboration、Skills、MCP 使用同一贡献机制，不再各走一条拼装路径。
- **首次完整**：环境、技能指导／目录／已激活正文等进入初始 system；工具定义仍在协议 `tools` 字段，不重复写入 system。
- **窗口内只追加**：普通更新不改旧 system、不改历史，通过 user 消息明确替换或撤销指定段落。
- **每次模型调用前对齐**：包括同一任务的工具续轮；不依赖输入队列，不新增 Followup／Steer／Inject 类型，也不打断已经发出的请求。
- **Profile 固定**：使用会话保存的完整定义，不按名称重新解析，不允许切换。
- **压缩不重新发现世界**：使用已确认状态重建，不读取当前文件替换历史，不让摘要模型改写模块内容。
- **权限有边界**：system 明确哪些段落允许由宿主更新；Core 约束和固定 Profile 不能被普通更新覆盖。来源标签不是安全隔离，普通用户文本不能冒充宿主更新。
- **保持实现精简**：复用现有 Message／Part、候选状态和确认机制，不另建一套 Prompt 日志或通用服务框架。

## 1. 定义统一模块快照

- [x] 确定稳定的模块 ID、段落 key 和组装顺序。
- [x] 快照包含完整 Prompt 段落，以及可选的完整工具候选集。
- [x] 保留环境、规则文件、技能、MCP 等类型化数据，不全部退化成字符串。
- [x] 明确空值撤销、重复身份报错、读取失败不等于撤销；来源不能修改其他来源的贡献。
- [x] 区分固定段落与可更新段落，不引入复杂的刷新策略框架。
- [x] 明确工具句柄刷新与模型可见内容变化的区别，避免无意义的历史更新。

## 2. 迁移现有 Prompt 来源

- [x] 将 Core、固定 Profile、Environment 纳入模块贡献。
- [x] 将 Collaboration 指导从 Wait 工具迁出，工具只描述自身调用契约。
- [x] 将 Skills 指导、目录、已激活正文和工具归入同一快照。
- [x] 将 Instructions、MCP 接入同一组装流程。
- [x] 删除 `Tool::instructions()` 及相关特殊拼装路径。

## 3. 统一请求前准备与确认

- [x] 每次模型调用前获取所有模块当前快照；缓存和失效由模块内部负责，不要求每次全量扫描资源。
- [x] 始终对比最后成功确认状态，避免确认失败后漏掉更新。
- [x] 统一校验内容、工具能力与请求预算，再确认生效；内容、能力及对应状态保持一致。
- [x] 有队列输入时，与输入接收一同确认；队列为空时也能独立确认更新。
- [x] 暂保留现有工具前 AGENTS 复查，不扩展成工具前全模块刷新；明确其与新接口的衔接方式。

## 4. 实现基线与增量持久化

- [x] 初始全量内容组装并保存为 system 基线。
- [x] 保存结构化快照及实际模型文本，避免恢复时被新版 renderer 改写。
- [x] 普通变化保存为带来源、段落身份和替换／撤销语义的更新。
- [x] 由受信任的持久化记录识别更新，不能靠解析用户输入中的标签认定。
- [x] 恢复时重放已保存内容，不重新读取当前资源构造旧前缀。

## 5. 实现压缩重建

- [x] 从已确认历史折叠最新模块状态，生成新 system。
- [x] 模块内容不交给摘要模型总结。
- [x] 明确压缩覆盖边界，避免遗漏或重复应用尾部更新。
- [x] 新基线、摘要及窗口切换原子确认；失败保留旧窗口。
- [x] 持久失效旧窗口 continuation。

## 6. 补齐协议与恢复边界

- [x] 明确各协议对工具定义变化的处理，不能声称整包请求始终严格前缀追加。
- [x] 持久记录 continuation 失效，修复恢复后旧状态复活的问题。
- [x] 保留模型响应边界，避免 adapter 跨响应重新聚合旧尾项。
- [x] 确定旧会话兼容策略，不给历史补入“今天的环境”。

## 7. 回归与文档

- [x] 首次请求：所有模块完整进入 system，工具定义不重复。
- [x] 同任务下一调用：队列为空也能追加变化；无变化不追加。
- [x] 覆盖确认失败后重试、撤销、恢复，以及压缩后的状态一致性。
- [x] 覆盖工具变化、跨日环境变化、Skill 激活／停用及 AGENTS 更新。
- [x] 验证普通用户消息中的标签不能改变结构化模块状态或工具能力；不将标签声明为模型提示词注入的安全隔离。
- [x] 验证固定 Profile 不受资源重载或恢复影响。
- [x] 同步架构、协议、迁移文档及受影响的 DTO／前端展示。

## 实施顺序

先确定快照与持久化契约，再迁移组装和更新路径，最后接入压缩及协议兼容。不要只改 Prompt 拼接而留下恢复不一致。

## 实现与验证记录

- 实现位置：`.worktrees/prompt-context`，分支 `feat/prompt-context`；以创建时当前工作区的未提交快照为基线，未提交、未操作用户数据库。
- `Extension::id()` 仅用于归属；普通请求调用 `prepare()` 获取完整快照，工具前检查使用独立 `before_tools()`，目前只有 Instructions 启用。
- `ContextRecord` 保存 typed 值、冻结正文及冻结更新消息；`ContextBaseline` 保存完整 system。恢复不重新渲染旧文本，压缩从已确认的冻结正文重建新 system。
- Skills/MCP 使用模块内部缓存和显式 refresh；不新增文件 watcher。AGENTS 每次准备观察 bounded 文件，环境日期每次模型调用前采样。
- SQLite 使用 schema 20，Web 使用协议 v11；旧 schema 启动时拒绝，且不改写数据库。不提供伪造历史环境的自动迁移。

验证通过：

- `cargo test -p ash-core -p ash-agent -p ash-protocol -p ash-tools -p ash-app`：675 项通过，1 项性能 fixture 忽略。
- `cargo test -p ash-web --no-default-features --lib -- --skip browser_resource_paths_fall_back_to_the_embedded_app`：32 项通过；明确跳过需要嵌入资源的测试。
- 上述五个核心 crate 的 `cargo clippy --all-targets -- -D warnings`，以及 ash-web API-only 的同类检查。
- `cargo fmt --all -- --check`、`git diff --check`。
- Web `npm run typecheck`、`npm test`（239 项 Vitest + 2 项 Node helper 测试），以及输出至临时目录的 `npm run build`。
- `web/prompt-context.test.js` Chromium 回归：Section／Environment 展示、展开状态、DOM 身份及焦点保留。
- 使用确定性模型与隔离数据库验证；未请求真实模型提供商。

## 仍需注意

- [ ] 如需保留旧数据库并升级，另行设计明确的离线迁移／legacy 表示。旧数据缺少完整冻结 system、历史环境及响应边界，现有 schema19 迁移脚本不能把数据库升级到 schema20。
- [ ] 默认 `cargo test --workspace` 的干净嵌入式构建仍被基线中的 Mermaid 资源打包问题阻塞：Vite 引用 `mermaid-frame.html`，但 `crates/ash-web/build.rs` 没有将其复制到隔离构建目录。本任务未修改该无关路径，因此 CLI／默认 embedded-ui 的全量验证未完成。
