# MCP 发现链路审查

范围：本次 MCP 改动的全部新增代码、能力投影、Runner 查找/执行/确认、搜索结果、测试与文档，
以及直接关联的 Profile、技能加载、Context、MCP 连接和协议边界。
工作区还存在其他改动；本报告不把它们归为本次实现，也不代表对全部工作区变更的认证。

## 发现与修复

- P1：空查询和宽泛查询返回全部 schema，超过 Runner 的 64 KiB 文本限额后会被截断为无效
  JSON。空查询改为名称与简述目录；非空查询返回完整定义；序列化后先检查相同的输出限额，
  超限返回明确错误，不返回残缺 schema。测试覆盖大 schema、目录和稳定序列化契约。
- P2：`model_tools()` 每次遍历都重新按 MCP 来源查找并过滤，执行、预览、提示词和定义各自
  重复计算。现在在能力变化时生成一次模型入口投影，读取只是借用迭代器。
- P2：旧 `tools()` 只为测试保留，却混淆“已选择能力”和“模型入口”。统一改为
  `selected_tools()` / `model_tools()`，测试也验证明确的语义，不保留旧名称转发。
- P2：文档声称所有 schema 变化都通过 McpCatalog 通知，但目录没有 schema 字段。
  已改为名称、描述和服务说明变化产生目录 diff；仅 schema 改变由下次搜索读取，
  旧搜索结果保持历史事实，调用失败后重新搜索。
- P3：`discover_tools()` 没有 await，仅转换连接初始化时取得的工具元数据。移除不必要的
  async 和所有调用处 await，不保留异步兼容包装。

## 当前数据流与职责

```text
App MCP 资源（连接、配置、revision）
  → PrepareOutput::Mcp（目录 + 执行器候选）
  → Runner 候选 State
      → Context diff → McpCatalog / baseline
      → Capabilities：Profile + 技能 → selected_tools
      → model_tools：普通工具 + 固定 mcp_search / mcp_call
  → 验证、确认 → 替换 State
  → 模型搜索 → 当前 schema 作为真实 ToolOutput
  → mcp_call → 同一选择快照的 MCP 执行器 → 现有工具结果确认链路
```

source_tools 是可供选择的来源全集，selected_tools 是本轮可用能力，model_tools 是派生入口，
三者职责不同；没有增加新的持久事实源、全局可变注册表、邮箱消息或网络协议。
派生入口只在候选能力变更处重建；闭包共享不可变 Arc 快照，失败候选不替换已确认 State。
Runner 仍统一处理取消、两分钟默认期限、工具并发许可和结果容量；实际 MCP 适配器没有自定义
超时/许可策略。图片附件和 MCP 错误沿现有 ToolOutput / ToolError 返回。

Search/Call 参数由 Deserialize + JsonSchema 定义，未知字段拒绝；SearchResult 用枚举区分
Catalog/Schemas。两个入口使用固定长度数组，不引入可变入口数量、协议探测或直接调用降级。
生产代码未新增 unwrap、panic、阻塞 IO、依赖锁或假设性重试。

## MCP 重构阶段确认的兼容性遗留（历史）

本节记录 MCP 重构阶段的判断，不代表当前实现。后续 schema 16 已退役 Agents Context：旧 Part 转为保留原 PartId 的历史 Text，相关类型、Copy、DTO、目录预算与展示分支均已删除。离线迁移与版本边界见 [MIGRATING.md 的 schema 16 记录](../MIGRATING.md#历史2026-11-03-审查修复schema-16--协议-v9)。

当时 `ContextUpdate::Agents` / `ContextKind::Agents` / `AgentSummary` 无实时生产者，仅为历史数据服务：

- `ash-core/src/context.rs`：类型、类别、排序、文本投影及测试；
- `ash-agent/src/extension.rs`：历史 Agents 仍计入有效目录限额；
- `ash-app/src/copy.rs`：复制历史 Context/baseline 时重映射 Agent 身份；
- `ash-app/src/tests/extensions.rs`：验证历史重放且不产生新的实时概览；
- `ash-web/src/dto.rs`、生成的 `web/src/protocol.ts`：公开历史 Context 的类型；
- `COLLABORATION.md`、`docs/context-updates.md`、`todo14.md`：保留及退役契约。

当时不能直接删枚举，否则已有序列化 Context 无法反序列化；需要同步处理持久 Context/baseline、压缩投影、Copy、DTO 与迁移版本。MCP 重构本身未包含这次迁移，后续已通过 schema 16 完成退役，而非保留运行时兼容解析。

旧的直接 MCP Tool Part 继续作为历史调用事实重放；新模型调用只查 model_tools，未增加旧名字
重定向到 mcp_call 的兼容分支。旧 continuation 的工具定义哈希与新入口不同，自然失效。
供应商 schema 归一化仍位于 ash-protocol，属于当前 API 适配，不是 MCP 历史兼容代码。

## 明确边界

- 这是跨协议的固定入口方案，不是供应商原生 deferred/tool_reference。没有声称原生支持。
- 名称、描述或 schema 的增删不会改动两个入口定义；普通工具与系统提示词变化仍可影响缓存。
- 关键词搜索按名称/描述包含关系匹配，多个词须全部匹配；不保证同义词或跨语言召回。
  空查询列目录、精确名称取定义提供确定的发现路径。
- 单工具 schema 超过 64 KiB 时明确失败；没有加入分页、大结果文件或其他尚无当前需求的机制。
- McpCatalog 是服务目录；实际搜索、调用仍受本轮能力选择约束，目录本身不授予调用权限。

## 验证

- 最终 `cargo test --workspace --quiet -- --test-threads=2` 通过，1 个已有忽略用例；
  Agent 102、App 175、工具 140 个测试通过，其他 workspace 测试及 doc tests 通过。
- `cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo fmt --all -- --check`、`git diff --check` 通过。
- 首轮默认并发测试中，ash-tools 有 3 个文件操作用例失败，其中两个报 DeadlineExceeded；
  工具测试独立低并发重跑全部通过，最终低并发 workspace 也通过，未修改超时或跳过失败用例。
- 一次重跑被共享工作区并发修改中的 board.ts 前端语法错误阻断；该文件随后由其他修改修正，
  最终构建通过。本审查没有改动该文件。
- 仍有既有 ts-rs serde 属性解析提示与 nix future-incompatibility 提示。
