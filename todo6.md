# Rust 与数据流简化审查（2026-10-20）

本轮审查当前工作区，延续 todo5.md 已完成的 MessageState、Scheduler 和完整消息写入边界。目标是数据流直白、减少冗余状态和判断，不以增加抽象或覆盖极端输入为目标。本轮只新增审查文档，不修改生产逻辑；工作区其他并行改动保留。

依据：Rust best practices 的借用、Option/Result 与测试规则，refactoring 的行为保持、小步重构、消除临时数据和职责集中规则；前端另按 frontend-review 检查状态、异步结果和 DOM 生命周期。

## 结论与执行顺序

本轮补齐 7 个 crate 的其余生产模块、Web 前端组件和公共函数、构建与发布入口的审查。以下均为待办，尚未修复；“已复现”表示验证了当前行为，“源码确认”表示能从调用链证明冗余，但尚未验证重构后的实现。

优先顺序：先单独修复 B1～B3 的行为问题；结构优化先做 R1～R4，再做 R6～R9。R5 要比较实际实现后决定；末尾小项不单开重构工程。复杂度验收看是否删除中间表示、重复查询和同步关系，而不只统计函数或分支数量。

## 已复现的行为问题

### B1. [P1] 根目录含 SKILL.md 的技能仓库无法正常安装

- 位置：`ash-app/src/skills.rs::find_skills` → `ash-agent/src/skill.rs::Skill::parse`。
- 普通场景：一个 Git 仓库直接在根目录提供 `SKILL.md`，名称为 `browser-installed-skill`。安装器固定克隆到暂存目录 `repository/`，随后按“已安装技能”规则要求名称等于父目录名 `repository`，导致拒绝。
- 证据：独立 fixture 下 `web/settings.test.js:281` 稳定失败；额外记录 HTTP 响应确认 `POST /api/settings/skills` 返回 400，错误为 `skill name must match its directory: …/repository/SKILL.md`。不是网络超时，也不是极端输入。集合仓库中名称与子目录一致的技能不受此问题影响。
- [ ] 分开“校验导入 manifest 内容”和“校验已安装目录布局”。导入阶段验证名称、描述和工具配置，复制到 `<目标>/<技能名称>/` 后仍遵守目录名规则；不要全局移除路径校验，也不要加布尔参数在多个调用点切换校验含义。
- [ ] 增加根目录单技能仓库的安装回归；保留集合安装、全量预校验、复制失败回滚和重复名称拒绝的测试，再跑 settings 浏览器用例。
- 收益：修复正常导入路径，也使 manifest 的内容规则与安装布局的职责更清楚。

### B2. [P2] HTTPS 反代的正常同源请求被拒绝

- 位置：`ash-web/src/lib.rs::same_origin`；前端 `rpc.ts` 与 `terminal-panel.tsx` 已按 HTTPS 选择 WSS。
- 场景：浏览器访问 `https://ash.example`，代理保留 Host 与 Origin。中间件硬编码 Origin scheme 必须是 `http`，同一 host 的 HTTPS 请求也返回 403。跨域 fetch/WS 都走这一层。
- 证据：隔离服务请求 `Host: ash.example`，`Origin: http://ash.example` 返回 200；`Origin: https://ash.example` 返回 403；不同 host 的 HTTP Origin 返回 403。记录在 `/tmp/ash-todo6-origin.json`。验证的是代理转发到后端后的 HTTP 请求，未搭建真实 TLS 代理。
- [ ] 明确受信任的外部 origin/代理边界，让受支持的 HTTPS 同源访问通过，同时保留不同 host/port、非法 Origin 和 `Sec-Fetch-Site: cross-site` 的拒绝规则；不能简单删除同源检查或盲信任外部转发头。
- 收益：支持正常 HTTPS 部署。这是行为修复，不应混在“减少判断”提交中。

### B3. [P2] 旧模型列表响应覆盖新导航上下文

- 位置：`web/src/controller.ts::loadModels`。
- 场景：旧会话触发模型列表刷新，请求未返回时新建草稿；草稿先显示新默认模型，旧请求返回后又改成旧会话模型。RPC 支持并行请求，不保证先发先回。
- 证据：真实浏览器加载生产 Solid 页面，仅对 RPC 返回顺序做控制，观察到 `New model → Old model`。脚本 `/tmp/ash-todo6-model-race.mjs`，结果 `/tmp/ash-todo6-model-race.log`。服务端存储未被这个响应修改，受影响的是当前选择器及后续发送时读取的选择。
- [ ] 在请求边界捕获导航上下文，返回时仅应用仍属于当前上下文的结果；优先复用已有 `navigation` 版本。还要覆盖同一上下文内多次刷新倒序返回，必要时仅在这里保留一次请求序号，避免扩展成全局状态框架。
- [ ] 回归“旧会话刷新 → 新草稿 → 旧响应返回”，并验证切换模型、preferences 广播和重连仍能更新当前列表。
- 收益：结果归属明确；少让各调用方猜测异步返回后页面是否还是原页面。该问题是普通慢请求与导航交错，发生率未测量，不写成“必然高频”。

## 已确认、建议优先实施

### R1. 工具执行原位更新 Part

- 位置：`crates/ash-agent/src/engine.rs` 的 `Runner::output` / `tool`。
- 现状：借用 Part 后克隆为新 Part，并行任务返回结果集合，再按 ID 在原批次查找覆盖。
- 建议：任务直接持有批次中互不重叠的 `&mut Part`，更新原位置。保留每批 8 项、并行执行和原 Part 顺序，以及对外发送进度时必要的快照。
- 收益：去掉执行副本、结果回填集合和按 ID 查找分支；所有权更直接，不增加状态类型。
- 证据：源码可证明；已确认相关 Engine 回归可用。尚未实施前后编译及对比。
- 验证：混合文本/工具的顺序、并行执行、取消后确认结果、重复 call ID 在副作用前拒绝、提交失败不继续下一次模型请求。

### R2. 确认事务返回已提交的全部消息

- 位置：`storage/messages.rs::confirm`、`storage.rs::Store::confirm`、`runtime.rs::engine_event`。
- 现状：Store 已读取并消费输入，但只返回执行消息；Runtime 为发布变化，又按 consumed ID 逐条查库，还要为后续使用克隆 consumed。
- 建议：事务成功后返回执行消息与本次已消费输入，Runtime 直接发布这些结果。输入消费信息在 Store 两层之间统一为一个具名结构，避免 tuple → Consumption 的临时集合转换。
- 收益：数据按“事务提交 → 更新 Active/释放预留 → 发布提交结果”单向流动，减少重复读取和参数留存。返回结构只表示一次提交的结果，不增加运行状态。
- 证据：源码可证明。必须保留 Store 对预留、收到的输入内容/来源、Part 归属和分支的独立校验，不能从已有 payload 推导“自动允许消费”。
- 验证：确认与消费共同回滚、成功后消费消息内容精确、跨分支消费拒绝、预留仅在成功提交后释放、图片/Copy/重开回归。

### R3. Yield 判断直接借用结果

- 位置：`engine.rs::Runner::output`、`ash-core/src/message.rs::Part::tool_call`。
- 现状：只为读 `control`，先投影为拥有数据的 ToolCall，克隆名称、参数和整个 ToolOutput。
- 建议：直接模式匹配 `PartBody::Tool` + `ToolProgress::Finished` + 成功结果，读取 control。
- 收益：去掉临时数据表示和无意义克隆；无需为一个调用点新增泛用接口。
- 证据：源码可证明；不据此宣称已测得性能瓶颈。
- 验证：Continue/Yield、错误与未完成工具的处理保持一致。

### R4. 会话视图直接消费已读取的 Session

- 位置：`runtime.rs::view` / `views`。
- 现状：`views` 查出完整 Session 列表后，只传 ID 给 `view`，后者再次读取同一 Session。
- 建议：共用一个接受 Session 的视图组装入口；单条查询先读取 Session，列表路径直接传已有值。
- 收益：移除列表中每项的重复 Session 读取，明确数据来源。不增加缓存、批量查询框架或第二套事实源。
- 证据：源码可证明；queued、usage、last_result 仍需各自读取，不能把删除一次 Session 查询说成解决了全部列表查询开销。
- 验证：项目/root 过滤、SessionView 动态字段与排序保持一致。

## 待验证后决定

### R5. 将待发布标记归属 Active

- 位置：`runtime.rs` 的 `dirty_messages`、`schedule_update`、`flush_messages`。
- 现状：独立 MessageId 集合需要在尾部变化、确认、完成、刷新之间与 active 同步，刷新又按消息 ID 反查 Active。
- 候选：用 Active 自身的待发布标记代替外部集合，定时刷新遍历活动项；保留独立刷新时刻。
- 收益假设：少一个跨容器同步关系；业务状态信息并没有消失，不宣称“状态种类减少”。
- 决定条件：确认/完成与定时刷新交错、旧消息事件、空尾部清理和重连快照均保持正确，整体实现确实更短更清楚再做。

## 扩展审查中确认的结构优化

### R6. Explorer 的在途请求只保留一份集合

- 位置：`web/src/components/explorer.tsx::load`。
- 现状：`pending: Set<string>` 和 `requests: Map<string, AbortController>` 同时登记、删除相同目录 key；前者用于 busy 渲染，后者用于取消和防止旧请求清理新请求。
- [ ] 让一份响应式请求 Map 同时提供 busy 与取消信息，删除单独的 pending Set 和配套写入。
- 收益：减少一个事实源及两处双写；已从源码核对 key 的增加/删除和判断用途。不是声称目前已经出现 busy 不一致。
- 验证：并行展开、刷新、重复目录请求、卸载取消；必须保留 `当前 controller === 本次 controller` 的完成归属检查。注意 effect 内读取新的响应式 Map 不能导致 load 自身反复触发。

### R7. 截断结果不用同时存 bool 和原因

- 位置：`ash-tools/src/truncate.rs::Truncation`、`bash.rs::render_tail_window`。
- 现状：全部构造路径都是 `truncated=false / limited_by=None` 或 `true / Some(reason)`；`truncated` 完全可由原因是否存在推导。
- [ ] 删除 truncated 字段，使用 `limited_by.is_some()` / `is_none()`。
- 收益：实际删除一个冗余状态和不一致组合，无需新增 enum、trait 或配置；收益小但确定。
- 验证：行数截断、字节截断、完整输出、UTF-8 和超长单行。`partial_line` 是另一个事实，应保留；完整命令输出超过窗口时，窗口自身仍可能没有再次触发 tail 截断，不能混淆两层含义。

### R8. RPC 参数按方法表达必填字段

- 位置：`ash-web/src/rpc.rs` 的 `Model`、`model/setDefault`、`session/setModel`。
- 现状：两个方法共用带可选 session_id / expected_revision 的参数结构，后者随后逐项补必填检查。
- [ ] 用分别对应两个方法的小参数结构，session/setModel 直接要求 SessionId 与 revision；沿用已有反序列化与 revision 解析边界。
- 收益：把已知的必填条件交给类型和解析器，删除业务分派中的缺字段分支；不引入新的领域状态。需显式检查既有 RPC 错误码/错误内容是否属于稳定契约，不能以清理名义静默改变。
- 验证：合法调用及缺字段、非法 ID/revision、未知字段；保持现有线上参数形状。

### R9. Anthropic 思考增量直接追加到已有 String

- 位置：`ash-protocol/src/anthropic.rs::content_block_delta` 的 thinking_delta / signature_delta。
- 现状：每个增量先 `as_str().to_string()` 复制已有全文，再 push，再写回 JSON String。工具参数的增量已经直接累积。
- [ ] 在现有 JSON block 中获取可变 String 原位追加，保持缺失/非字符串时当前的处理语义；保留 provider 原始 block 中不认识的字段。
- 收益：正常流式思考路径减少反复复制和替换；不需要增加镜像 DTO 再序列化回 JSON。源码可证明额外复制，未测量性能提升比例。
- 验证：多个 thinking/signature 片段、空/缺省字段、多个 block、未知 block、未关闭的思考流和 continuation 重放。

## 可以顺手做、无需扩大范围的小项

| 位置 | 源码确认的冗余 | 最小改法与价值 |
| --- | --- | --- |
| `ash-core/src/tool.rs::ToolOutput::model_input` | 已拥有临时 Input，仍 `.content.iter().cloned()` 再复制一次 | 直接移动临时 `.content`；保留消息边界和最终输出所需的那次复制。 |
| `ash-web/src/dto.rs` 的 Content/Input/Part/ToolResult 转换 | 附件先 clone 成临时 core::Input，随后重新逐项转换；图片转换散落 | 稳定的 `From<&core::Content>` 统一单项翻译，直接遍历附件。外部 DTO 扁平结构继续承担协议职责。 |
| `ash-tools/src/write.rs::write_file` | 入口已经拥有完整 content，借用传下去后为 blocking 闭包重新复制 | 将拥有的 String 移交 IO 层，先取长度用于反馈；保留同一取消、deadline、原子写入和权限语义。 |
| `ash-agent/src/skill.rs` 的技能加载工具 | 按名称找到技能生成正文后，又按相同名称查一次工具列表 | 先解析出同一个 `&Skill`，再生成正文与工具列表；无需构造通用 registry。 |
| `ash-agent/src/mcp.rs::discover_tools` | async 方法只投影已经发现的缓存元数据，没有 await | 改为同步投影，网络发现仍在 connect；小幅降低异步概念，性能收益不作承诺。 |
| `ash-web/src/settings.rs::DiscoverRequest` | protocol 为任意 String，随后再校验成 anthropic bool | 评估复用已有 `ash_protocol::Protocol`；注意反序列化错误状态是否兼容，端点/分页/认证的协议差异仍真实存在。 |

## 仍需补验证，不计为已确认缺陷

- `controller.ts::branch` 的成功/确定失败路径无条件清空 `ui.pendingBranch`，导航恢复草稿时又会从另一会话读取 pendingBranch。源码上存在旧请求清理当前会话标记的可能；本轮未构造出完整浏览器回归，先验证“分支请求延迟 → 导航到带待确认操作的另一会话 → 旧请求结束”，再决定修复范围。优先按请求/会话归属清理，不要扩大 actionBusy 状态机。
- R5 的 dirty 标记移动已确认可消除跨容器同步，但还没有实现对照，不宣称总行数或分支必然下降。

## 审查后明确不建议做

- 不合并协议里的“收到 stop 原因”和“确认流完整结束”；正常连接中断会区分这两种事实。Responses 的 wire ID/index 别名、已发送集合和 reasoning/refusal 跟踪也各有用途。
- 不删除文件工具操作前、等待锁后及分块 IO 中的取消/deadline 检查；不把工作目录变成权限沙箱，不改绝对路径、外部路径和 symlink 的既有行为。
- 不把 Active、stopping、删除等待和 drain 全部硬塞进一个会话 enum；它们能合法共存，改写只会增加组合分支。Scheduler 也不因“容器多”就换算法。
- 不把 RPC 订阅的 pending、响应 barrier 和 generation 合并掉；它们分别保障快照响应顺序、事件发送与重连归属。前端订阅引用计数、已打开面板、当前标签与可见性同样不是一个事实。
- 不将内部 MessageState 直接替换现有外部扁平 DTO，也不为几处模式匹配增加一整套 visitor/泛型状态机。
- 不把“重新打开 Markdown 默认阅读模式”当成此次缺陷；`web/workspace.test.js` 明确约定这一行为。修改偏好属于另一个产品行为变更。
- 不将格式差异、函数长、clone 关键字或分支数量本身作为重构依据；不因低概率坏磁盘、异常系统时钟或任意损坏数据库加入大批防御层。

## 覆盖范围

以下是源码审查覆盖，不是声称每个平台和外部服务均已运行验证。对既有重点路径做复核，对其余生产文件逐模块检查职责、输入输出、状态归属及错误/取消边界；测试主要用于核对行为契约和回归，未把所有测试断言逐行当作新的生产实现审查。

| 范围 | 已覆盖的生产代码 |
| --- | --- |
| ash-core | conversation / message / model / tool / domain / event / error / types / paths 及导出；所有权、状态转换与模型投影。 |
| ash-protocol | Anthropic、Completions、Responses、pending_calls、SSE、ModelConfig 和 HTTP 适配入口；请求构建、增量合并与终止条件。 |
| ash-tools | read / write / edit / glob / grep / bash / image / webfetch / path / timeout / truncate 及注册入口；路径、进程、输出上限、取消和副作用边界。 |
| ash-agent | agent / engine / context / MCP / profile / prompt / repository / skill / frontmatter 及导出；执行、压缩、工具激活和指令发现。 |
| ash-app | App 命令入口、Runtime、collaboration、context、copy、domain、observation、models、project、settings、skills、persistence、storage/messages、images 与 SQL 约束；事务到事件的数据流。 |
| ash-web | RPC、DTO、同源边界、资源/文件/Git、终端、设置、静态资源与构建脚本；生成的 protocol.ts 对照现有契约。 |
| ash-cli | 参数、主入口、run/web 模式、更新入口和版本构建脚本；没有执行真实更新或发布。 |
| 前端状态与公共函数 | controller / state / store / rpc / subscriptions、actions/api、resource、panels/detail-state、terminal-state、overlay、layout、快捷键、字体/主题、Markdown/高亮/工具显示/路径和文件树函数。 |
| 前端组件 | 会话与输入框、侧栏/Agent、模型和设置、菜单/弹窗/抽屉、WorkspaceTab、文件树/Explorer/Git、资源详情/预览/差异/源码、终端及拖拽/滚动组件。并行新增的 ResourceBrowser 和 WorkspaceTab 已纳入复核。 |
| 配套入口与样式 | Cargo workspace、Web package/TS/Vite、index/theme.js、Taskfile、release.sh 和 release workflow；CSS 重点检查隐藏/保留、滚动容器、响应式、焦点与当前组件选择器关系，没有进行整套视觉重设计。 |

## 本轮实际验证

- `cargo test --workspace`：381 passed，1 ignored，0 failed。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`：通过。
- `npm test`：11 个测试文件、59 项通过；`npm run typecheck`：通过。
- 实际浏览器：workspace、terminal 通过；panels、reconnect 在各自全新 fixture 中通过。先复用同一个 fixture 跑整组会受到 Git 目录和模型设置改写的影响，因此不将那次失败直接认定为产品问题。
- 并行任务更新 WorkspaceTab 后，再次运行 Rust/前端单测、fmt、clippy、类型检查，结果同上；重新构建 fixture 后 `node workspace-tabs.test.js` 通过，覆盖长标题、关闭按钮可见性、键盘关闭与保留 iframe。
- settings 在独立 fixture 下仍于技能安装失败；额外拦截 HTTP 响应定位为 B1。不能写“浏览器全绿”。
- B2 直接请求正常路由验证；B3 浏览器控制 RPC 响应顺序复现。两者均未修改生产代码以制造结果。
- 日志：`/tmp/ash-todo6-tests.log`、`/tmp/ash-todo6-web-tests.log`、`/tmp/ash-todo6-typecheck.log`、`/tmp/ash-todo6-fmt.log`、`/tmp/ash-todo6-clippy.log`、`/tmp/ash-todo6-browser-*.log`、`/tmp/ash-todo6-fresh-*.log`、`/tmp/ash-todo6-settings-probe.log`；最后一轮检查为 `/tmp/ash-todo6-final-*.log`。

真实供应商/MCP 服务、TLS 反代与 Windows 没有做集成运行验证。这里对优化价值的判断来自当前正常路径和已确认的冗余，不把测试通过等同于不存在其他缺陷。
