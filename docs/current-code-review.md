# 代码审查与修复记录（2026-11-03—04）

2026-11-03 初审基线：`bbc83f4`，开始审查时工作区干净。初次审查仅增加报告，未修改生产实现；后续处理见下节。临时探针已删除；验证使用临时数据目录。

初审结论（2026-11-03；相关问题已在后续修复）：Message/Part/Branch、单 Runtime、SQLite 事实源这条主线成立，未发现生产路径继续读写 Turn/Entry 或旧 schema。初审时仍存在配置副作用绕过 Runtime、供应商兼容处理越层、重复的工具选择模型，以及可收窄的字符串接口。优先做局部收敛，不需要重建架构。以下初审发现、源码行号和验证数字均对应当时基线，不代表当前实现；修复状态见“再审修复”和“后续处理”，当前存储与协议边界见 [MIGRATING.md](../MIGRATING.md)。

## 再审修复（2026-11-04）

再审确认的 1 项 P1 与 2 项 P2 已按用户授权修复，保持既有架构与公开预算：

| 项目 | 修复及回归依据 |
| --- | --- |
| 完成消息超限关闭整个 Runtime | completed 仅隔离 MessageTooLarge，关闭覆盖该消息的观察者，继续已提交终态的队列、会话、协作通知与调度收尾。新增 5 MiB 引号输出、单 Part 合规但总消息超限测试，覆盖无观察者、队列继续及无关会话和项目观察者保持有效；旧实现两项均失败。 |
| Anthropic 非法空 text block | 仅在协议内容投影过滤空字符串，不改变共享工具输出或截断器，不 trim 非空文本。新增四项请求回归覆盖 image-only、跨块截断后的空块顺序、空成功结果与空错误；纯空工具结果保留 content: [] 和 is_error。 |
| 过程窗重挂载锚点漂移 | 只在 host 真正移除前保存，待恢复位置尚未应用时不覆盖稳定状态。此前 scroll 回归由 120 跳到 156，修复后通过，并新增可见 Part ID 和相对 offset 断言；保留收起前保存及首帧暂停保护。 |

本轮验证：

- `cargo test --workspace -- --test-threads=4` 完整重跑：630 passed / 1 ignored。首次全量的 `cancellation_replaces_the_temporary_tail_with_confirmed_tool_parts` 触发既有 5 秒超时，随后 exact 单项及完整重跑通过；未改期限，不据此宣称超时稳定性问题已根治。
- `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`、`git diff --check` 通过。
- Web typecheck、format:check、build，212 项 Vitest 和 2 项 Node fixture 测试通过。
- 独立 Vite + 模拟 RPC 驱动真实组件：scroll、receipt、receipt-stream、process-pagination、process-ranges 通过；过程分页／范围覆盖桌面与窄屏、亮暗主题。独立服务已关闭。
- Python 脚本 41 项通过。既有 ts-rs、nix future-incompatibility 及前端大 chunk 提示仍在。
- 未验证真实供应商端到端、真实触控设备或完整多客户端竞态矩阵；未迁移真实数据库、切换用户服务或提交。

## 六项收敛（2026-11-04）

本轮继续处理用户授权的六项问题，保留单 Runtime/Store、显式离线迁移与既有事实／pane 状态边界：

| 项目 | 当前实现与回归依据 |
| --- | --- |
| Debug 分支分页成本 | 按 branch fork 边界计算继承前缀范围，经 `messages_branch` 索引分别读取有限候选，再按 insertion rowid 合并取页；不再逐页递归并排序整条消息祖先链。覆盖深历史成本、非单调 rowid、嵌套 Fork、排除继承后缀及 Copy 后分页。被排除的后缀仍可能增加扫描量，不宣称恒定成本。 |
| 提升输入迟到错误归属 | 提升与取消显式捕获 origin pane/view，复用 `mutateSession`；只有来源仍显示时报告失败。浏览器等待真实 RPC Promise 失败后，断言 B 不显示 A 的错误且保留 composer 节点／草稿，并覆盖同源错误、重试与成功后不能重复提升。 |
| 过时架构说明 | DESIGN 改为按保存的 branch、message ID、input 与原始 mode 重试幂等 `session/send`；事实仍仅由 observation 安装。旧 uncertain 缺 mode 的 `steer` 兼容仅保留在本地恢复边界。 |
| Copy 重复 ID 映射 | `CopiedHistory` 返回已生成的 MessageId 映射，存储复制直接复用以恢复提升关系，不再按位置 zip 重建。 |
| MCP 双执行路径 | `mcp_call` 仅携带定义，没有转发或错误占位 executor；从当前已选择 MCP 工具解析真实目标后，由 Runner 统一处理权限、超时与取消。保持 schema、定义顺序与默认完成预览的 changes 元数据。 |
| consumed DTO 弱类型 | Web DTO 的 `Delivery::Consumed.by` 使用必带 `part_id` 的 `PartRef`，同步生成 TypeScript；一般 `MessageRef` 仍允许无 Part。合法 JSON 形状不变，新增编译期字段类型断言及内联快照。 |

分支索引同步纳入尚未部署的 schema 18 新库定义与 17 → 18 离线迁移；未增加启动时隐式补索引或第二条迁移路径，未迁移真实用户数据库。

验证：

- `cargo test --workspace` 完整重跑：658 passed / 1 ignored；包含 MCP 完成预览、consumed DTO 快照、生成协议一致性及分支分页回归。唯一 ignored 为既有性能 fixture。
- 此前 `cargo test --workspace -- --test-threads=4` 达到 300 秒工具期限，停在 overloaded observer 用例；该项 exact 重跑及最终默认并行度完整重跑均通过。最终运行没有改动 TMPDIR、放宽期限或跳过用例，不据此宣称超时稳定性问题已根治。
- `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`、`git diff --check` 通过。首次 fmt 检查发现一处新增函数签名换行，修正后复查通过。
- Web typecheck、format:check、build、218 项 Vitest 与 2 项 Node fixture 测试通过。
- 独立 Vite + 模拟 RPC 驱动真实组件：queue、promotion、receipt、receipt-stream 通过；队列覆盖窄屏和亮暗主题，promotion 在真实 Promise 失败后检查错误归属与无关会话连续性。自建开发服务已关闭。
- Python 全部脚本测试 48 项通过，包含 schema 18 新库／迁移一致性、备份、锁、回滚及完整历史链。
- 既有 ts-rs 属性解析、nix future-incompatibility 和前端大 chunk 提示仍存在。未验证真实供应商端到端、非 Chromium 浏览器、真实触控设备或完整多客户端竞态矩阵。

未提交、未迁移真实用户数据库或切换用户服务。

## 后续处理（2026-11-04）

对当前未提交修改再次审查后，用户授权处理的 7 项问题均已修复：

| 项目 | 当前实现与回归依据 |
| --- | --- |
| 重复提升副作用 | 存储返回 Changed / Replay；同绑定重放不写库、不加载正文、不增加 revision，Runtime 不重复发布。覆盖存储 revision/查询与 Runtime 观察通知。 |
| 分页暂停错误窗口 | “更早的步骤”直接暂停首段，删除遍历后遗留的共享 process 变量。浏览器断言首段暂停、其他段保持跟随。 |
| 收起破坏阅读位置 | placement 在 DOM 脱离前保存，保存位置不再改变活动段，dispose 不保存；统一所有段的 processSegments。覆盖收起、离开、重开及缓存淘汰后的锚点恢复。 |
| nullable 语义变化 | protocol 仅裁剪 schema 元数据，不删除可选属性的 null；三适配器覆盖自定义与 define_tool 的 nullable schema。 |
| MCP 非法图片 | Content::validate 共享 MIME/非空约束；直接及嵌入资源图片失败返回 ToolError，不叠加普通输入的大小上限。 |
| Stop 重复读取正文 | 预查改为 SELECT EXISTS；enqueue 先拒绝 header 已确定的冲突，再加载正文。覆盖无效 payload 不影响存在性或提前冲突判断。 |
| Debug 重试无效 | 无 observation 时重试其 ready，建立后再读索引；索引读取失败不重新订阅。单测与浏览器覆盖原连接重试、去重和过期失败。 |

内部 StoredMessage 保留原始提交模式与提升目标，只在输出边界投影有效模式，enqueue / confirm / Copy 不再补查或反向还原模式。
浏览器旧 uncertain 缺 mode 的兼容仅留在本地恢复边界，内部发送始终使用必需 mode；保留未知结果恢复，避免重复提交。
更新旧 active/passive 测试与工具说明，以及迁移版本、过程分段文档。新库与 schema17 离线迁移使用 messages_startable_queue；
已存在 schema17 的等价旧索引不要求为名称升级。历史 schema fixtures 和离线迁移保留原术语，不构成运行时双读兼容。

验证：

- `cargo test --workspace -- --test-threads=4`：624 passed / 1 ignored；`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- 首次全量尝试中两个已有 5 秒期限的协作用例失败，整条命令随后达到 300 秒工具期限；两项 exact 重跑及完整四线程重跑通过。未放宽期限或跳过用例，不将该结果描述为稳定性问题已解决。
- Web typecheck、format:check、build、212 个 Vitest 测试及 2 个 Node fixture 测试通过。
- 浏览器 receipt、receipt-stream、process、process-pagination、process-ranges、submission、Debug 通过；过程相关测试覆盖桌面/窄屏与明暗主题，Debug 也使用隔离真实 SQLite/RPC fixture 验证。
- Python 全部脚本测试 41 项通过；`git diff --check` 通过。
- 既有 ts-rs 属性解析、nix future-incompatibility 和前端大 chunk 提示仍存在。未验证真实触控设备、真实模型供应商或完整多客户端竞态矩阵。

未提交、未迁移真实用户数据库或切换用户服务。

## 后续处理（2026-11-03）

用户授权处理后，以下 11 项均已落实。下文问题和行号保留初次审查时的证据，不表示当前仍未修复。
源码/API 与客户端存储的行为变化见 [MIGRATING.md](../MIGRATING.md)，架构边界已同步到 [DESIGN.md](../DESIGN.md)。

| 项目 | 当前实现与回归依据 |
| --- | --- |
| 1 配置排序 | SaveExtensions 完整进入 Runtime；校验、原子写盘、来源失效后才应答。覆盖关闭后保存不改文件、调用方放弃应答仍完成失效。 |
| 2 MCP 内容 | 转换有序文本、base64 图片、文本/图片资源与资源链接，结构化结果保留为 JSON 文本；不支持的二进制/音频明确报错。覆盖多文本分隔、图片顺序、结构化结果和非法 base64。 |
| 3 schema 越层 | core 保留标准 schema；protocol 的 tool_schema 模块供三个适配器在构造请求时使用。覆盖标准 nullable、递归引用、提供商转换与原始定义不变。 |
| 4 双工具模型 | 删除 Agent 的工具名镜像和旧安装/替换/移除 builder；Capabilities 从 catalog 与来源一次选择执行能力。覆盖重复名拒绝、Profile 选择、来源刷新、执行器身份和技能能力。 |
| 5 依赖安装 | Cargo 在独立 OUT_DIR/frontend 中复制源码、安装和构建；两份 package 清单绑定安装标记，变化时 npm ci。不会重装开发服务的 web/node_modules。 |
| 6 旧草稿 | 删除 ash.draft.* 读取、复制和删除路径；只恢复当前 ash.input.*。测试确认旧键不恢复也不删除。 |
| 7 通用 mark | App/Command/Runtime/Web 动作使用 set_archived；现有 session/setMark 在 RPC 边界解码为单一 Archived 枚举。 |
| 8 非法消费状态 | Delivery::Consumed 使用必带 PartId 的 PartRef；存储与复制显式处理必需身份，合法 JSON 和 SQL 形状不变。覆盖缺失/null 拒绝与合法往返。 |
| 9 重复校验 | 保存和连接共同调用 McpServerConfig::validate；重复名称仍在配置集合边界检查。 |
| 10 错误来源 | Config/Storage 保留 boxed source，配置上下文也保留根因；App 配置 API 统一返回 AshError。覆盖配置 JSON 与 Profile YAML 错误来源。 |
| 11 滚动条 | 模型发现列表复用 ScrollArea；长列表浏览器回归覆盖 240px 限高、隐藏原生滚动条、PageDown、覆盖滑块和宽度稳定。 |

其他线索也已逐项处置：RPC 测试改为当前 branch_id/message_id/input；删除 protocol 对 core 模型类型的再导出；
上游缺失 call id 改为 InvalidResponse。RefreshExtensions 已由 SaveExtensions 取代；RefreshSkills 仍表示显式重新加载磁盘技能，
与配置保存职责不同，复用同一 Skills::refresh，不再保留重复的保存后刷新命令。

保留显式离线迁移、Message/App/DTO/provider 各自的投影边界，以及 Runtime 单一状态所有者。
未按文件行数机械拆分 Runtime/Web，也未增加第二 actor、事实缓存、通用插件框架或属性注册表；这些是初次审查明确排除的泛化重写方向。

最终验证：

- Rust 按分组覆盖完整 workspace，共 **570 passed，1 ignored**：`cargo test --workspace --exclude ash-app -- --test-threads=8` 为 395 passed；App 库测试 172 passed / 1 ignored；`cargo test -p ash-app --test crash_windows -- --test-threads=1` 为 3 passed；App 及其他 crate 的 doc tests 通过。
- App 库测试最终使用 `TMPDIR=<临时 /dev/shm 目录> cargo test -p ash-app --lib -- --test-threads=2`。普通磁盘上的全量运行曾在 interrupting_a_child、parallel_children、reports_arriving 三个协作用例的固定 5 秒期限触发超时，当时有明显磁盘 I/O 等待；同一实现的全部 App 测试在内存临时目录完成（4.23 秒）。没有修改期限或跳过这些用例。普通磁盘崩溃窗口测试另外通过；不把这一结果等同于普通磁盘全量单次通过。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`git diff --check` 通过。已有 ts-rs serde 属性解析提示和 nix future-incompatibility 提示仍存在。
- Web typecheck、format:check、build 通过；184 个 Vitest 测试与 2 个 Node fixture 测试通过。构建仍提示大 chunk。
- 离线迁移脚本 28 个测试通过；仅使用临时数据。
- 浏览器 stability 的 9 个场景通过；settings 脚本通过，包含真实配置持久化、长模型列表键盘滚动、节点身份、320px 窄屏与明暗主题。查看了桌面/窄屏截图。使用本机 headless Chromium 1243，未验证全部浏览器或真实触控设备。
- 使用真实 build.rs 与隔离 npm 替身执行构建探针：已有 node_modules 无标记、清单不变、lockfile 变化、安装失败不更新标记及重试均通过。正常嵌入前端构建也已通过。

未切换实际运行服务或迁移真实用户数据；本轮临时浏览器 fixture 已关闭。

## 前端开发服务回归修复

后续用户反馈 Vite 无法解析 `@kobalte/core/checkbox`，在运行中的 5179 服务复现 HTTP 500。
包文件实际存在；触发 Vite 配置重载后立即恢复 200，真实浏览器也恢复正常。
前一版安装标记修复仍对共享 `web/node_modules` 执行 npm ci，替换了运行数日的 Vite 正在使用的依赖，
这是本次修改遗漏的开发服务影响。现已将 Cargo 安装和构建全部移入自身 `OUT_DIR/frontend`；
复制源码时清除已删除文件，依赖仅按该副本的清单失效。

新增 `scripts/test_frontend_build.py`：用会实际删除 node_modules 的 npm 替身执行真实 build.rs，
覆盖开发依赖保留、安装缓存、lockfile 变更、安装失败和重试、源码删除与更新。2 个测试通过。
真实 Cargo 构建前后开发依赖 inode/mtime 不变，5179 模块仍为 200；真实浏览器应用就绪，
没有页面异常、HTTP 500 或 Vite 错误浮层。

## 范围和证据

覆盖七个 Rust crate 的职责、接口和主要调用链、SQL schema、Web 事实/订阅/交互状态、构建入口、离线迁移及测试。重点沿 enqueue → claim → execution → candidate → commit → observation → frontend projection 跟踪。

“已复现”表示执行了针对性探针；“源码确认”表示可由实现直接推出；“重构建议”不等于现有生产事故。浏览器验证仅代表列出的场景和本机 headless Chromium，不代表所有浏览器、真实触控设备或全部并发顺序。

## 优先处理的问题

### 1. P1：扩展配置在 Runtime 接受操作前已经写盘（已复现）

位置：`crates/ash-app/src/settings.rs:87`，`crates/ash-app/src/app.rs:87`。

`save_extension_configuration` 在独立 blocking task 中读取、比较并替换文件，之后才通过 `App::call` 检查关闭状态并发送 `RefreshExtensions`。因此失败响应不代表未修改配置；写盘后取消调用还可能跳过失效通知。多个保存调用也未由 Runtime 排序。

隔离探针：新建临时 App → shutdown → 保存包含 disabled skill 的配置。结果为 `result_is_err=true, file_written=true`。未接触真实配置。

建议：像 SaveModels 一样，把完整保存操作提交给 Runtime；由同一处理路径完成读取、校验、替换和 revision 递增。blocking IO 仍放工作线程。不要仅在方法开头加 closing 检查，那样仍存在检查后关闭的窗口。

### 2. P2：MCP 成功结果仍是纯文本降级路径（源码确认）

位置：`crates/ash-agent/src/mcp.rs:76`。

所有 content block 经 `as_text` 转成字符串；图片及其他非文本内容变成 `[non-text content]`，`structured_content` 也未使用。多个文本块直接拼接，无分隔。例如两个块 `one` / `two` 会成为 `onetwo`。本项目的 ToolOutput、模型投影、图片 BLOB、Web 附件已经支持结构化内容，这里提前丢失内容，使后续链路无法恢复。

建议：在 MCP 边界显式匹配 block 类型，将支持的图片映射到 Content::Image；保留文本分隔。为结构化结果确定明确表示，当前 ToolOutput 没有通用 structured 字段，不宜随意新增一套平行结果模型。不支持的资源类型应明确说明，不能一概替换成功能相同的占位串。

### 3. P2：供应商 schema 兼容处理位于 ash-core（源码确认）

位置：`crates/ash-core/src/tool.rs:324`、`:343`、`:364`。

`define_tool_with_options` 无条件执行 schema 归一化，其中明确为了 “some providers misparse nullable type arrays” 将可选属性的 `[T, null]` 改成 `T`。该变化作用于所有消费者，并改变了原始类型 schema 的含义。这是当前仍保留的供应商兼容行为，不是旧数据库兼容。

建议：core 保留工具的标准 schema；供应商要求的变换放到 ash-protocol 的请求构造边界。先区分普通元数据裁剪与供应商特殊处理，不要为迁移代码位置直接删除所有归一化行为。现有 `optional_tool_parameters_use_plain_types_without_changing_execution` 等测试也需按边界调整。

### 4. P2：Agent 保留另一套工具安装/选择模型（重构建议）

位置：`crates/ash-agent/src/agent.rs:21`、`:98`、`:146`、`:156`、`:180`；`crates/ash-agent/src/capabilities.rs:41`。

Agent 同时保存 `catalog: Vec<Arc<dyn Tool>>` 与 `tools: Vec<String>`，通过名称再次查找执行器；另有 installing_tools、pushing_tools、restrict_tools。当前仓库这些三个公开变更方法的调用均在测试中，App 生产装配仅使用 new/configure/environment/extensions。Runner 的 Capabilities 又执行来源合并、Profile 选择、技能启用和顺序保留。

因此这里维护两套选择规则和若干只为公开 builder 行为存在的测试。它属于旧 API/冗余概念候选，不能把全部 catalog 和当前能力都删掉：可用工具全集与执行时已启用工具本来具有不同语义。

建议：先确定公开 Rust API 是否需要保留这些方法；若接受源码破坏性清理，删除无生产消费者的 builder，让 Agent 只保存固定配置与基础 catalog，由 Capabilities 统一选择。保留面向实际执行行为的测试，重写仅维护旧 builder 语义的测试。

### 5. P2：嵌入前端构建不验证已安装依赖是否匹配 lockfile（源码确认）

位置：`crates/ash-web/build.rs:18`、`:28`。

package-lock.json 变化会重新运行 build.rs，但是否执行 npm ci 仅取决于 node_modules 目录是否存在。已有目录来自旧分支/旧 lockfile 时，Cargo 直接使用旧依赖构建：可能失败，也可能生成与当前 lockfile 不一致的资源。

建议：安装流程绑定 lockfile/安装标记；或明确由构建前置步骤执行 npm ci，并在 Cargo 边界检查安装状态。避免为了省一次安装把“目录存在”等同于“依赖正确”。本轮是在现有依赖环境通过构建，未模拟切换 lockfile。

## 兼容遗留和类型收敛

### 6. P3：浏览器仍在迁移旧草稿 key（源码确认）

位置：`web/src/session-view.ts:175`、`:182`；`web/src/session-view.test.ts:71`。

restoreInput 同时读取当前 `ash.input.project/session` 与旧 `ash.draft.session-or-project`，并处理 pending creation 的旧键、复制成功后删除旧值。测试明确维护一次性迁移语义。

这是本轮确认的旧客户端存储兼容代码。它迁移的是相同 JSON 形状的旧键，不是恢复旧纯文本草稿；与 MIGRATING.md 对“旧纯文本不恢复”的说明没有直接冲突。

建议：如果当前目标是彻底去掉兼容期，可移除旧键读取、迁移、删除分支及对应迁移测试，只恢复当前格式。删除迁移支持会使尚未升级浏览器的旧草稿无法恢复，属于需要明确记录的行为变化，不能冒充纯内部重构。

### 7. P3：只有 archived 的通用 mark 接口（重构建议）

位置：`crates/ash-app/src/app.rs:460`、`crates/ash-app/src/runtime.rs:2934`、`crates/ash-web/src/rpc.rs:387`。

String mark 从 RPC 穿过 App/Command，最后只接受字符串 `archived`。前端已经收窄为 `'archived'`。当前没有证据证明它是旧版本兼容，但它确实为单一业务动作保留了无必要的通用概念和运行时错误分支。

建议：直接命名为 set_archived；若保留现有 wire 接口，至少在 RPC 解码边界转成单一枚举，内部不继续传 String。不要引入通用属性注册表。

### 8. P3：消费关联允许构造缺少 PartId 的非法状态（重构建议）

位置：`crates/ash-core/src/message.rs:25`、`:36`、`:661`。

MessageRef 服务于消息/Part 两种粒度，因此 part_id 为 Option 是合理的；但 Delivery::Consumed 使用它时必须有 PartId，consume 只能运行时检查 is_none。公开字段及反序列化也能构造缺少消费者 Part 的状态。

建议：仅在必需 Part 身份的消费位置采用明确的 Part 引用类型，其余一般引用保持原样。所有权和跨会话合法性仍由领域/事务校验，不能期望 newtype 替代它们。若改变持久化形状，需要同步 schema/离线迁移；优先评估保持相同 JSON 形状的收窄方式。

### 9. P3：MCP 名称校验重复实现（源码确认）

位置：`crates/ash-app/src/settings.rs:36`、`crates/ash-agent/src/mcp.rs:261`。

同一字符规则在配置保存与连接初始化各写一遍。两个入口都需要校验，但规则本身不需要两份实现。

建议：让 McpServerConfig 提供共用校验，由两个边界调用；重复名集合校验留在配置集合边界。不要为了一个稳定规则新增通用验证框架。

### 10. P3：全局错误枚举仍过早丢失来源（重构建议）

位置：`crates/ash-core/src/error.rs:12`；`crates/ash-app/src/storage.rs:28`；`crates/ash-app/src/settings.rs:3`。

Storage(String)、Config(String) 加上大量 to_string 映射，使数据库/配置错误在很早的位置失去 source；公开 App 配置 API 又使用 anyhow::Result，而主要 App 操作使用 AshError。虽然顶层已经采用 enum，错误边界尚不统一。

建议：按实际恢复需求补少量领域错误，保留底层 source，到 RPC/CLI 才格式化。无需为每一条文案创建 enum variant；公共 core 也不应为了保留来源直接依赖 rusqlite。此项是诊断和 API 一致性问题，不能据此断言正常路径存在错误。

### 11. P3：模型发现列表漏用覆盖式滚动封装（源码确认；布局影响待实测）

位置：`web/src/components/settings-models.tsx:355`、`web/src/settings.css:596`。

remote-model-list 是普通 div，加 max-height 与 overflow:auto，没有使用 ScrollArea；统一隐藏原生滚动条的规则只适用于 scroll-viewport。在非系统覆盖式滚动条环境中，会出现滚动条占据内容宽度，不符合 AGENTS.md。Select、设置主体、命令面板已接入 ScrollArea，不应把它们仅因有 overflow:auto 判为问题。

建议：复用已有 ScrollArea。没有测量 Windows 或强制经典滚动条环境，因此不声称本机已经复现宽度跳变。

## 其他清理线索

- `web/src/rpc.test.ts:135` 的 session/send 参数仍为 `entry_id`。此测试只验证未知结果和连接替换，mock 不检查业务参数，因此仍通过；应替换成当前协议参数，防止测试继续传播旧示例。
- `ash-protocol/src/lib.rs:142` 对 core 模型类型的再导出，在当前仓库没有跨 crate 消费者。它是可收窄的公共 API 候选，现有证据不足以断定当初为兼容而加。
- `PendingCall::finish` 在供应商未返回 call id 时随机生成 ToolCallId（`ash-protocol/src/pending_calls.rs:96`）。这属于宽松供应商适配，不是 Turn/Entry 遗留。保留前应有具体供应商依据；不能只因名称是 fallback 就删除，亦未在本轮证明某个真实供应商因此调用失败。
- RefreshSkills 与 RefreshExtensions 中的 skills 路径重复；可在问题 1 收敛保存/刷新命令时合并，不必单独造一个刷新框架。

## 架构和数据流判断

1. 当前主链条清晰：App → typed Command → Runtime → Store；模型/工具在执行任务运行；候选 State 验证 → durable commit → 替换执行状态 → typed MessageUpdate → Web projection。已确认事实和临时内容有清楚边界。
2. MessageState、Execution、Delivery、SummaryProgress、ValidatedTransition、非 Clone Committer 等已经实质利用 Rust 的代数类型和所有权，不是缺少 Rust 特性。问题主要在少数边界仍用 String/Option/重复集合承载已知约束。
3. Runtime 的命令分发约 493 行，整个文件约 3,867 行（包含约 820 行测试）；engine 3,498 行中多数也是测试，生产部分约 1,285 行。不能按总行数直接判定巨型生产过程。可把观察/读取、会话命令等实现按职责整理，仍由同一 Runtime 持有状态；不引入第二 actor、事件总线或泛化 Command 注册表。
4. Web conversation 约 1,365 行，controller 约 960 行，主要维护分页、增量、局部交互及动作确认。若拆分，优先抽取纯转换和稳定交互边界，不增加另一套 facts、全局刷新或 DOM 恢复缓存。
5. core Message、App MessageView、Web DTO、provider Item 是存储/模型/公开读取/传输的不同表示，不是看到相似字段就应合并。这里的转换有保密、预算和 wire 类型要求。ModelContext 也不是应删除的第二历史日志。
6. scripts 的 schema 迁移、冻结 fixtures、repair-summary-context 都在显式离线路径；初审基线的生产版本仅支持 schema 15，RPC 只接受 v8（不是当前版本，后续切换见 [MIGRATING.md](../MIGRATING.md)）。旧数据迁移能力仍有用途，不能作为“旧代码”整批删掉。历史 todo/审查文档也不等于运行时代码。

## 验证

- `cargo test --workspace`：564 passed，1 ignored。
- `cargo fmt --all -- --check`：通过。
- `cargo clippy --workspace --all-targets -- -D warnings`：通过。仍有 ts-rs serde 属性解析提示与依赖 nix 的 future-incompatibility 提示，不代表上述检查失败。
- Web typecheck、format:check、build：通过。构建有大 chunk/插件耗时提示。
- `npm --prefix web test`：186 个 Vitest 测试和 2 个 Node fixture 测试通过。
- `python3 -m unittest discover -s scripts -p 'test_*.py'`：28 passed。
- 扩展配置关闭后写入：隔离探针复现，见问题 1。
- `test:stability`：隔离 fixture 提供页面、mock RPC 驱动真实组件，9 个场景通过，覆盖重复导航、Agent/归档状态更新、命令列表、队列转历史、标签页恢复和流式选区。使用本机已有 headless Chromium 1243；默认 Playwright 浏览器缺失，备用完整 Chrome 还缺 libcups，均属于启动环境问题，切换可运行的 headless 二进制后通过。未运行全部浏览器脚本或验证全部视觉/触控场景。

建议顺序：先修配置排序和 MCP 内容损失；再收敛 Agent 能力和 schema 变换边界；随后清理旧草稿、mark、重复校验与测试参数；最后按实际维护负担整理 Runtime/Web 长文件。边界收窄涉及公开 Rust API 或持久化时，分别记录兼容性影响，避免混进声称完全保持行为的重构。
