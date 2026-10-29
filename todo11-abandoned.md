# 轻量会话事件与工具详情懒加载

状态：待实施。本文是当前关于 SessionView、会话消息、事件流和工具结果传输的最终实施清单。
完整工具结果仍由服务端持久化和 Runtime 管理；普通快照与事件只传输状态和结构，用户展开工具时再按 PartId 查询详情。

## 1. 最终架构

```text
模型／工具执行
      ↓
Runtime 保存完整事实
      ├─ SessionUpdated：轻量会话状态
      └─ MessageUpdated：轻量消息结构
                 ↓
          前端按 ID 更新事实
                 ↓
          展开工具时 session/part 查询
```

- [ ] `ash-core` 保留完整 `Message`、`Part` 和 `ToolOutput`，不改变数据库事实模型。
- [ ] `SessionView` 只表达会话状态、队列、用量、执行生命周期和轻量当前步骤。
- [ ] `MessageView` 只表达消息结构和工具阶段，不携带工具完整输入、输出、附件或大型 JSON。
- [ ] 完整工具结果只通过详情查询返回，不进入普通事件、快照或重连恢复。
- [ ] 状态事件和详情查询分离：事件负责同步，查询负责读取。
- [ ] 不建设通用事件总线、JSON Patch、事件回放、ACK 窗口或页面专用事件体系。

## 2. 公开数据模型

- [ ] 新增轻量 `CurrentStep`／`StepPreview`，包含 `id`、类型、工具名、阶段和详情定位。
- [ ] `SessionView.current_step` 不再暴露完整 `Part`。
- [ ] 工具摘要只保留 `PartId`、`MessageId`、名称和阶段。
- [ ] 普通文本、思考和摘要按界面需要提供有限预览；不允许无限增长的预览字段。
- [ ] 新增 `MessageView`，避免把内部完整 `ash_core::Message` 直接转换为 Web DTO。
- [ ] 工具摘要中不使用“空 result”表示未加载；未加载和空结果必须有明确区别。
- [ ] 重新生成 `web/src/protocol.ts`，不手工维护第二套协议字段。

## 3. 事件契约

- [ ] 内部 `EngineEvent` 继续服务 Runtime，可携带完整临时 Part，不直接暴露给客户端。
- [ ] 对外 Change 收敛为：
  - [ ] `SessionUpdated(SessionView)`
  - [ ] `MessageUpdated(MessageView)`
  - [ ] `BranchUpdated(Branch)`
  - [ ] `SessionDeleted(SessionId)`
- [ ] 项目和看板订阅只接收轻量 `SessionUpdated`。
- [ ] 打开的会话接收 `SessionUpdated` 和 `MessageUpdated`。
- [ ] 同一步骤的文本可以流式更新；工具阶段只发送状态变化。
- [ ] 工具结果不通过 `MessageUpdated`、`SessionUpdated` 或任何快照传输。
- [ ] 快照安装完成后才能处理后续事件；切分支继续发送权威快照。
- [ ] 事件顺序、订阅释放和重连代次保持现有一致性保证。

## 4. 工具详情查询

- [ ] 在 App 增加按 `session_id + message_id + part_id` 查询工具详情的 API。
- [ ] 查询先检查 Message 和 Part 的归属及访问权限。
- [ ] 活动执行中的工具从 Runtime 临时状态读取，已完成工具从 SQLite 读取。
- [ ] Web 增加 `session/part` RPC 查询。
- [ ] 查询响应可以返回完整输入、输出、错误、附件和 Agent 消息。
- [ ] 详情查询不触发广播，不刷新整个 Session 或 Message。
- [ ] 详情响应带有当前 Part 身份，防止旧请求覆盖新会话或新分支。
- [ ] 暂不按结果大小选择直传或懒加载；所有工具详情统一懒加载。
- [ ] 若单个详情仍然过大，后续再增加分块读取或虚拟渲染。

## 5. 后端实现

- [ ] Runtime 内部继续维护完整临时工具 Part。
- [ ] `view()` 生成轻量当前步骤，而不是把完整工具结果放进 SessionView。
- [ ] `ash-web/src/dto.rs` 显式完成完整领域对象到轻量 Web 投影的转换。
- [ ] 普通 Message DTO 转换时删除工具结果传输路径。
- [ ] 项目快照、会话快照、分支快照和重连快照统一使用轻量消息结构。
- [ ] 保留 CLI、服务端导出和内部读取完整工具结果的能力。
- [ ] 检查所有 `Change::MessageUpsert`、`snapshot.messages` 和 `current_step` 的调用方。
- [ ] 删除“事件中缺少 result 就代表结果被删除”的隐含假设。

## 6. 前端实现

- [ ] `Projection` 保存 `MessageView` 和工具摘要，不保存默认工具结果。
- [ ] 新增按 `PartId` 共享详情请求的加载器。
- [ ] `ToolDetail` 默认只显示工具名、阶段和必要短标签。
- [ ] 用户展开时才请求 `session/part`。
- [ ] 请求中显示 loading，失败时显示错误和重试操作。
- [ ] 详情响应只更新对应工具卡片，不重新计算整个 Session。
- [ ] 看板卡片、右侧会话面板和正式会话共用同一个详情加载器。
- [ ] 会话切换、分支切换、删除和重连时丢弃过期详情响应。
- [ ] 保留草稿、滚动、选区、工具展开状态等本地交互状态。
- [ ] 不为看板单独维护 Agent 状态或工具结果副本。

## 7. 必要回归

### 后端与协议

- [ ] 项目快照不包含工具结果。
- [ ] 会话快照不包含工具结果。
- [ ] `SessionUpdated` 和 `MessageUpdated` 不包含工具结果。
- [ ] 工具准备中、执行中、完成、失败和取消状态都能正确推送。
- [ ] 活动工具和已完成工具都能通过 `session/part` 查询。
- [ ] 错误 Session、Message 或 Part 不能读取详情。
- [ ] 重连和切分支后仍能查询正确详情。
- [ ] 快照先于事件，旧连接和过期订阅不能写入当前状态。

### 前端与浏览器

- [ ] 工具未展开时不产生详情请求。
- [ ] 展开工具只请求对应 Part。
- [ ] 重复展开不会产生无意义的并发请求。
- [ ] 工具状态更新不重建无关卡片和正文节点。
- [ ] 查询失败可以重试，失败状态不会伪装成空结果。
- [ ] 快速切换会话时旧详情不会覆盖新会话。
- [ ] 看板和会话正文的大工具输出场景不出现大消息广播。
- [ ] 工具展开状态、选区、滚动和草稿保持连续。

## 8. 验收命令

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo test --workspace`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `npm --prefix web run format:check`
- [ ] `npm --prefix web test`
- [ ] `npm --prefix web run build`
- [ ] 看板、会话、工具展开、重连和分支切换浏览器回归。
- [ ] 使用包含大量工具输出的 fixture 对比快照大小、事件大小、解析耗时和前端内存。

## 9. 明确不做

- [ ] 不把完整工具结果重新放回 SessionView。
- [ ] 不在项目订阅中发送完整 Message 或工具详情。
- [ ] 不按结果大小维护直传和懒加载两套协议。
- [ ] 不增加 `ToolUpdated`、`BoardUpdated`、`AgentStatusUpdated` 等页面事件。
- [ ] 不为完整 SessionView 建立额外缓存和失效体系。
- [ ] 不为解决大结果传输提前引入通用 Patch、Replay、ACK 或事件日志。
