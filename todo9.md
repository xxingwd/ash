# 前缀稳定的上下文追加

日期：2026-10-21。状态：待实施。本文只确定语义，不改生产代码。不改 `todo7.md`、`todo8.md`。

## 目标

会话中途修改 `AGENTS.md`、技能目录或临时启用 MCP 时，不改写已经可复用的请求前缀。系统提示词和 `tools` schema 在会话内保持不变。变化只追加到历史末尾；没变不发，变了发一条新事实，删除也发移除说明。模型以最后一条同类事实为准。

技能正文和 MCP 完整 schema 不进前缀。正文仍由 `skill` 工具返回；MCP 参数由一个 schema 固定的工具转发。

## 和现有消息模型的冲突

不能把这些事实写成 User 消息。User 消息有队列顺序和 delivery，会成为一轮输入；`context.rs` 用 User 消息切压缩边界；界面也会把它显示成用户输入。

也不能写成现有的 system/compaction。压缩消息表示摘要执行，而且 `messages` 的检查约束只允许：

- `user` + `normal`
- `assistant` + 有执行状态
- `system` + `compaction`

见 `crates/ash-app/src/storage/messages.sql`。把上下文伪装成其中任何一种都会和队列、压缩或约束冲突。

MCP 也不能照搬 Claude Code / Codex 的 `defer_loading`。Ash 的工具目录同时服务多种协议，供应商不认这个字段时，后注册的原生工具仍会改变下一次 `tools` 前缀。

## 做法

新增 `system` + `context` 消息。它不是用户输入，也不是压缩：

- 不分配 `queue_order`，没有 delivery，没有 execution。
- 不进入待发送队列，不触发一轮执行。
- 复制和 Fork 时按普通历史前缀复制。
- 界面可以显示为上下文更新，不显示为用户发言。

请求投影按历史顺序包含它，但不把它算作 `context.rs` 的输入切分点。压缩覆盖旧前缀后，在摘要之后重放当前仍然有效的最后一份 `AGENTS.md`、技能目录和 MCP 名称清单。普通轮次不因为这些内容重建系统提示词。

系统提示词只保留身份、环境、固定工具说明和技能使用规则。`Agent::configure` 不再把仓库指令和技能目录重新拼进系统提示词。从系统提示词移除和写入第一条 context 消息必须同一次完成。

### AGENTS.md

第一次追加完整适用指令。内容变化时追加“这份替换之前所有 AGENTS.md”和新全文。删除或不再适用时只追加“之前的指令不再适用”。新进入的子目录只追加那一层。

示例：`tmp/codex/codex-rs/core/src/context/world_state/agents_md.rs`，`tmp/opencode/packages/core/src/instruction-context.ts`，`tmp/deepseek-harness/packages/context/agent-instructions/README.md`。

### Skill

context 消息只包含排序后的名字和截断后的描述。目录变化时追加一份完整名单，并写明它取代上一份；空名单也要追加，用来停用旧名字。`--skill` 改为追加同一段 `<skill_content>`，不再写入 `## Active skill`。`skill` 工具继续返回正文。

示例：`tmp/deepseek-harness/packages/skill/tool-skill/README.md`，`tmp/claude-code-main/src/utils/messages.ts`，`tmp/codex/codex-rs/ext/skills/src/world_state.rs`，`tmp/opencode/packages/core/src/skill/guidance.ts`。

### MCP

工具列表只增加一个 schema 永远不变的 `mcp` 工具，参数是 server、tool、arguments。新服务器只在 context 消息里追加名字和短描述；完整 schema 留在服务端校验，错误通过工具结果返回。服务器说明也走 context 消息。连接仍可按项目共享，共享连接不等于把每个远端工具注册进 `tools`。

示例：`tmp/claude-code-main/src/utils/messages.ts` 的 `deferred_tools_delta`，`tmp/codex/codex-rs/core/src/tools/spec_plan.rs` 的 deferred 第三方工具。这里只借用“名字追加、schema 不进前缀”，不引入供应商专用字段。

## 待办

- [ ] 扩展 `messages.kind`，允许 `system/context`；补齐读写、投影、复制和界面类型。不把上下文写入 user 或 compaction。
- [ ] `AGENTS.md` 和技能目录改为 context 消息；系统提示词不再拼接这两类正文。
- [ ] 压缩后重放仍有效的最后一份上下文，避免摘要吃掉规则。
- [ ] 用固定 `mcp` 工具替代按远端工具动态注册 schema。临时启用只追加名字。
- [ ] 回归：相同内容不追加；修改只新增一条替换；删除和空目录会停用旧事实；这些消息不入队、不改变压缩切分；MCP schema 不进入 `tools`。
