# Ash Clean-slate 设计与实施 TODO

状态：2026-10-16 本轮已实现并验收 Copy / Fork、完整会话订阅、统一订阅恢复、发送身份持久化、标记恢复和 Undo 删除。M1–M4 已完成；当前本地运行版本已切换为 schema 2。未提交、推送或发布远程 Release。

目标是最小复杂度，不是最小改动。不考虑旧 API、旧会话格式和当前开发库兼容，不打补丁、不保留双路径。应用架构见 [DESIGN.md](DESIGN.md)，网络边界见 [PROTOCOL.md](PROTOCOL.md)，协作见 [COLLABORATION.md](COLLABORATION.md)，切换见 [MIGRATING.md](MIGRATING.md)。[todo2.md](todo2.md) 保留为讨论背景，不是并行规格。

## 1. 已确认的最终选择

| 议题         | 目标                                                         |
| ------------ | ------------------------------------------------------------ |
| 持久事实     | SQLite；一个数据目录、一个执行宿主                           |
| 执行         | App 公开入口，私有 Runtime 排序和调度，按 Turn 装配 Agent    |
| 领域         | Session / Turn / Entry；Step 仅执行内部概念                  |
| 通知         | 完整状态快照，随后直接应用全部相关变化；没有业务轮询         |
| 客户端       | 一个规范 Store，组件读状态；未来 TUI 使用相同 RPC            |
| 网络         | WebSocket + JSON-RPC 2.0；资源 HTTP 与 PTY 独立              |
| Copy         | 全量物理复制所选会话，形成独立新 Session                     |
| Fork         | 按选定历史位置物理复制前缀，形成独立新 Session               |
| 重新开始     | Fork 到该输入之前，在新会话编辑器填回正文，用户再发送        |
| Undo / Redo  | 删除，不保留消息指针或历史后缀失效机制                       |
| Pending 撤回 | 保留，只针对尚未认领 / 消费预留的用户输入                    |
| 发送         | 同步持久入队，Result<()>；同一次输入永久使用同一个 EntryId   |
| 初期范围     | 本地单用户、多客户端；不预造账号、看板、定时任务或多宿主框架 |

```mermaid
flowchart TB
  Web[Web / 未来 TUI] <-->|RPC 操作 / 完整快照与变化| Wire[ash-web]
  Wire --> App[App]
  CLI[非交互 CLI] --> App
  App --> Runtime[Runtime：唯一业务修改顺序]
  Runtime --> Store[SQLite worker]
  Runtime --> Engine[按 Turn 装配执行]
  Engine --> External[模型 / 工具 / MCP]
  Engine -->|确认提交 / 按 ID 协作| Runtime
  Store --> DB[(SQLite 事实)]
```

当前视图由事实和活动执行派生，不新增 ViewManager、BranchManager、消息日志或状态复制服务。取消 / 提交 / 订阅一致性是必要不变量；极端资源压力、分布式故障组合和账单级统计不做首期平台设计。

## 2. 最小领域与数据所有权

Session 保存项目、配置、parent_id / root_id、archived / discarded、revision 和可选 origin。Turn 保存一次输入执行或压缩的结果与已确认用量。Entry 为 Input / Output / Summary，包含真实来源 / 回复 / 消费关联。Pending 先属于 Session，认领才关联 Turn。

- 不建 Branch / Message / Operation / Receipt / Step 表，不保留 Accepted / Submission 同义对象。
- QueueOrder 与 HistorySeq 仍分开，使用 Rust newtype；InputProcessing 仍用 enum。
- Entry 正文和顺序不可变；用户 withdraw 可以标记 Pending 的 discarded_at。删除 Undo 专属历史失效写入、history_revision 和 history_reset。
- Session.parent_id / root_id 只表达 Agent 执行关系，不能拿来表达复制来源。
- origin 仅是 Session 上的可选小字段：源 SessionId、ForkPoint?；None 的 point 表示全量 Copy。用于回到来源和同目标请求确认，不用于加载共享历史、统计继承或授权。
- Runtime 保存执行责任、调度许可、取消、停止屏障、消息预留与观察。空闲 Agent / 上下文 / 历史缓存不是正确性前提。
- Store 是具体 SQLite 实现；不因 Copy / Fork 再建 Repository trait 或新 crate。

## 3. Copy / Fork 的确定语义

### 3.1 两个入口，一套复制实现

| 入口                                      | 复制范围                                                             | 目标状态                     |
| ----------------------------------------- | -------------------------------------------------------------------- | ---------------------------- |
| copy(source, destination)                 | 所选 Session 全部持久 Turn / Entry，包括 Summary、Pending 和撤回标记 | 独立新根会话，不自动运行     |
| fork(source, destination, Before(entry))  | 该历史 Entry 之前的完整前缀及被前缀 Output 消费的输入                | 独立新根会话，从此另走新路径 |
| fork(source, destination, Through(entry)) | 截至该历史 Entry，包含它及被前缀 Output 消费的输入                   | 同上                         |

ForkPoint 只用 Before / Through 两种 enum 变体。位置是已提交 Entry，不是 token 偏移。Output 本身包含完整模型 / 工具交换，不能截断正文或只复制工具调用的一半。Before 第一条输入允许空前缀，因而不另设“空分支”服务。

```text
原 S1：A → B → C → D → E       所有内容保留
Copy S2：A′ → B′ → C′ → D′ → E′
Fork S3（Through C）：A″ → B″ → C″ → 新输入 → 新结果
```

源会话和分支点之后的内容都不删除、不标记丢弃，两个会话可独立继续。用户自己决定是否归档旧会话。

### 3.2 复制事务

1. 校验目标 SessionId；若已存在，先核对 origin，同一请求确认已有副本，异来源 / 位置冲突。重试不重新读取后来变长的源会话再复制一份。
2. 在同一 SQLite 事务中确定来源和复制范围；初期要求来源无活动 Turn，Pending 允许存在。不克隆运行中的模型任务。
3. 新会话复制项目 / 配置 / 标题，使用新创建时间，清除 archived / discarded；parent_id=None、root_id=自身。
4. 为复制记录分配新 TurnId / EntryId，建立临时映射；正确设置目标 next_queue / next_history。顺序值可以保留，后续分配从目标最大值之后开始。
5. 复制正文、摘要和附件；重映射副本内部来源 / 回复 / 消费 / Turn 关联，以及工具结果中的结构化 ReceivedInput。历史 ToolCallId 保留，普通文字和任意工具 JSON 不做字符串替换。
6. 集合之外的真实消息来源保留原身份作为历史引用，不重新投递，不复制或控制原父子 Agent。Fork 仅额外包含其已复制 Output 实际消费的输入，不把它们恢复成 Pending。
7. Fork 只使用截断点内写入且覆盖合法前缀的 Summary；未来摘要不允许混入。重建模型请求，不复用源执行的私有 continuation / 缓存。
8. 完整 Turn 复制历史用量；切断某个 Turn 的后续 Output 时，副本使用既有 Truncated 终态、用量为零，避免伪造精确前缀统计。源 Turn 的实际用量完整保留；初期不做跨副本账单去重。
9. 提交整个副本后发布新 Session 状态、返回 Result<()>。任何错误回滚全部目标数据。复制 Pending 不添加调度许可，之后必须用户 send / resume。

复制单个 Session，不递归复制其子 Agent 树；历史通信内容和引用保留。复制会话数据，不复制工作目录、Git 分支或外部副作用。不引入写时复制、共享历史前缀、分支树、CopyTask、操作票据或进度实体。允许一次复制较久；SQLite worker 负责数据工作，网络接收不能等待该 RPC 才读下一条。

### 3.3 页面动作

- 复制会话：copy，成功后打开目标 Session。
- 从这里分支：fork Through 所选 Entry，成功后打开目标 Session。
- 从这里重新开始：fork Before 所选 Input，成功后在目标编辑器填回原正文 / 附件；不自动发送，编辑后使用新的 EntryId。
- 复制 / 分支目标 ID 必须在 RPC 前保存；结果未知后确认相同目标，不生成第二份副本。
- 输入框待发送草稿不属于源会话数据库，不能被服务端 Copy 偷偷当作持久输入。
- 删除“撤回本轮”、Undo 快捷键和全部服务端 Undo 实现。Pending 的“撤回输入”保留，认领后不能偷换为 Fork 或 cancel。

## 4. 完整状态订阅

订阅 Session 就获得完整公共会话状态：所有 Entry / Turn、Pending、元数据 / 配置 / 标记、当前活动与预览、用量 / 调度 / 停止状态、相关 Agent 概览及真实收发通信。Copy 后包含副本来源。公开不等于暴露 API 密钥或私有 provider continuation。

- 一次完整快照，后续全部相关变化。无需再拼 session/history、session/pending、session/content 或 collaboration/entries。
- scope 保留 projects / project / session；会话协作不是另一个必需 scope。相关 Agent 概览变化、与会话有关的收发 / 消费变化，都要路由到该 Session 订阅。
- projects 返回所有项目，project 返回所有会话概览；不偷偷只返回 200 个或按项目数淘汰观察。
- Snapshot 捕获和观察登记在同一业务边界；单 FIFO / writer 保证先快照后变化；旧变化不能匹配新注册。
- 预览由服务端解释模型流并聚合成当前状态；持久 Entry 按相同 EntryId 替换预览，结束清理未提交预览。不持久保存每一个 token。
- Store 统一合并事实；组件读状态，不能自行消费模型流、查询补状态或建立各自的重连流程。
- 订阅在一个客户端位置管理，共用 scope；重连恢复仍被使用的范围。固定 Agent 面板和当前会话使用同一机制。
- 断线重新订阅，完整快照替换该范围状态，旧 socket 回调失效。不自动发送草稿、复制会话或恢复执行。

删除当前 12 项目淘汰、200 会话截断、50 Pending / 历史首屏、32 Turn、512 Entry / 16 MiB 浏览器淘汰，以及为了满足 256 KiB 出站限制而清空正文的路径。完整快照不得因旧 cap 永远无法建立。初始化不再发布任意连接 / scope / 详情配额表。

保留基本取消、连接关闭、事务原子性和错误处理；不新做慢消费者协议、ack、网络序号、持久事件日志、泛型 JSON patch 或能力协商。按约 50ms 合并有变化的预览、按动画帧批量渲染和虚拟 DOM 窗口可以继续使用，但不能丢弃客户端事实。

## 5. 发送与其他执行语义

send 同步提交后返回 Result<()>。同一次输入使用同一 EntryId，SQLite 唯一约束及事务去重保证只入队一次。浏览器在网络调用前保存完整发送身份，成功或确认已有事实后清理；不能只在 catch 中补写。

本地草稿可编辑，已经发送但尚未确认的输入内容保持不变；解决它后才将编辑后的内容作为新输入发送。没查到不等于旧请求不可能再提交，同身份重试才安全。不新增回执、补偿队列或通用自动重发。

保留事件驱动 FIFO、认领即 Turn、装配可取消、确认后继续模型调用、失败暂停后续 Pending、stop / resume、真实消息等待 / 消费。恢复只修复未结束 Turn 为 Interrupted，默认不重跑工具和 Pending。Agent 间只保存引用，不相互持有内存实体。

归档 / 丢弃两个独立标记补齐页面入口、查看列表和恢复操作；丢弃停止相关工作，恢复标记不自动执行。重试失败输入只是填回编辑器再创建新输入，不新增 retry 服务。

## 6. 按依赖实施

### M1 — 数据与复制

- [x] 新 schema / Rust 类型：移除 Undo 专属 history_revision，保留 Pending 撤回需要的 discarded_at；增加 Session.origin 和 ForkPoint。
- [x] 一个事务复制实现支撑 copy / fork；新 ID 映射、内部引用、ReceivedInput、顺序、摘要 / 终态 / 用量规则一起完成。
- [x] App / Runtime 暴露 ID 方法，目标 ID 幂等；完成后发布新 Session，不激活源或目标，不新增管理层。
- [x] 完成 N01–N05 的真实 SQLite 测试，再接网络；不直接复制数据库文件或通过模型重放历史。

### M2 — 完整状态与协议

- [x] session/read 与 subscribe 复用完整公共投影；项目 / 会话 / 历史 / Pending / Turn 不再 LIMIT 截断。
- [x] Session 观察包含协作变化，删除额外 collaboration scope 与页面补读必需接口；移除 cursor / content_ref 合约。
- [x] 修改 Snapshot / Change 与路由；删除 history_reset、Undo dispatch、Undo 事务与 App API，不留兼容别名。
- [x] 新增 session/copy / session/fork，长调用不堵接收；initialize 只返回版本，不返回任意容量配额。
- [x] 清除导致全量快照失败的单消息 / 页面状态限制，重新生成 TS DTO 和序列化契约；完成 N06–N08。

### M3 — 客户端闭环

- [x] 统一订阅所有权，当前会话 / 主子切换 / 固定面板共享机制，重连自动恢复正在使用的观察。
- [x] Store 安装完整快照、按 ID 更新变化；删除 12 项目淘汰、512 Entry 等事实淘汰、分页补读与正文补读。
- [x] 发送前持久保存 EntryId + 输入；结果未知使用原身份确认，不重建消息，补齐 N09。
- [x] Copy / Fork / 从这里重新开始的动作与新目标 ID 本地持久化；移除 Undo 文案 / 快捷键 / 菜单；完成 N10。
- [x] 协作面板展示来源 / 目标、回复与消费关联；标记入口及恢复列表、失败输入填回编辑器统一使用现有事实。

### M4 — 清理、验收与切换

- [x] 更新所有受支持调用方和 fixtures，删除 cursor / content_ref / Undo 旧断言，不能把旧行为测试通过当作新功能验收。
- [x] 完成 N01–N12；运行 Rust / 前端检查，保留文件 / Git / PTY / 配置 / 取消行为回归。
- [x] 用临时新数据库运行完整浏览器 / 双客户端 / Copy / Fork / 重启流程，不改动用户实际项目或凭据。
- [x] 同版本二进制与前端一起切换；新 schema 使用新数据起点，未知 schema 明确拒绝，不自动删除或导入现有业务库。
- [x] 记录实际命令与新结果，重新核对运行中的宿主是否已经使用新二进制；不得只覆盖磁盘文件就声称切换完成。

不要求兼容中间态可发布；不新增 feature flag / legacy / fallback。代码、前端和协议一起替换，实施状态只有实际验证后才勾选。

## 7. 新验收门槛

| 编号 | 必须证明的行为                                                                                                   |
| ---- | ---------------------------------------------------------------------------------------------------------------- |
| N01  | Copy 包含超过原查询上限的完整历史、Summary、附件、撤回输入与 Pending；源原样保留                                 |
| N02  | Before / Through 正确，首条 Input 前可为空；分支点之后仍在源会话，新分支能独立续写                               |
| N03  | 新 Session / Turn / Entry 身份独立；消费 / 回复 / ReceivedInput 内部映射正确，跨会话引用不获得操作权、不重发消息 |
| N04  | 同一目标重复 Copy / Fork 不再创建副本，源后来变化不覆盖副本；冲突 / 中途失败不留半份目标                         |
| N05  | Fork 不使用未来 Summary；截断 Turn 为 Truncated；Pending 不因复制运行，源与副本后续互不修改                      |
| N06  | 完整订阅覆盖旧 200 会话、50 Pending、32 Turn、512 Entry、256 KiB 消息等阈值，不静默缺数据或反复断开              |
| N07  | 快照先于变化，无覆盖窗口；已订阅会话收到自身所有状态与相关协作变化，组件不靠补查                                 |
| N08  | 主子切换、固定面板、后台 / 前台及重连都得到完整新状态，旧连接不能污染新 Store                                    |
| N09  | 同步入队幂等；模拟请求已提交但页面来不及处理响应，刷新 / 重试仍使用原 EntryId，无重复执行                        |
| N10  | UI Copy 全量 / Fork 选点 / 从这里重新开始正确；旧会话可打开，原输入填回新草稿且不自动发送                        |
| N11  | Pending 撤回、stop / resume、归档 / 丢弃和恢复可用；复制不回滚文件、不启动历史协作任务                           |
| N12  | 没有 Undo / Redo / 指针 / 后缀失效或旧分页补读依赖；无会话轮询，文件 / Git / PTY / CLI / 恢复无回归              |

大数据用例只证明原限制已经移除，不把新的测试规模变成另一套产品配额。测试使用真实临时 SQLite、可控外部模型和必要浏览器，避免真实模型账单或修改实际工作区。

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
npm --prefix web run format:check
npm --prefix web run typecheck
npm --prefix web test
npm --prefix web run build
```

另外按 web/README.md 使用隔离 fixture 运行 browser、ui、render、panels、workspace、settings、fonts、theme 回归。本轮实际覆盖见第 9 节。

## 8. 与 todo2.md 的取舍

采纳单入口、SQLite、按 ID 协作、双顺序、摘要边界、事务确认和删除事实副本。TUI 延后、同目录单宿主保持已确认范围。Fork / Undo 采用本文件最新决定：Copy 全量、Fork 前缀、删除 Undo；todo2 或此前讨论中的其他表述不再约束实施。

不保留临时轮询、旧业务内存后端、JSONL 兼容器、透传目录 trait，也不为未知未来功能预造平台。完整状态订阅优先于此前容量 / 分页 / 慢消费者预设计。

## 9. 本轮实施与验收记录

### N01–N12 的实际覆盖

| 验收 | 实现与验证 |
| ---- | ---------- |
| N01 | `copy_preserves_all_facts_and_independent_identity_beyond_old_limits`：582 条 Entry、261 个 Turn、60 个 Pending，以及 Summary、图片附件和撤回标记完整复制，源事实保留。 |
| N02 | Before 首条 Input 得到空前缀，Through Input / Before Output 截断 Turn，Through Output 保留完整 Turn；App 与浏览器验证源后缀保留、新分支可独立继续。 |
| N03 | SQLite 测试验证新 Session / Turn / Entry ID、内部消费 / 回复 / ReceivedInput 映射；普通 JSON / 文字 / ToolCallId 不改写。复制子 Agent 成为独立根，不克隆子树或重发消息。 |
| N04 | 相同目标在源追加后仍返回既有副本；异来源冲突；事务中途注入 SQL 失败后目标、Turn 和 Entry 全部回滚。浏览器检查 Copy 身份在请求前保存。 |
| N05 | 未来 Summary 不进入 Fork；部分 Turn 使用 Truncated 且用量为零；全量 Copy 保留已确认用量。复制 Pending 保持空闲，源活动时拒绝复制。 |
| N06 | 实际 App 快照覆盖 205 个项目 / 超过 200 个会话、582 条 Entry、261 个 Turn、60 个 Pending；20 个 Session 观察不受旧配额限制。WebSocket 测试完整返回超过 256 KiB 的多字节正文。前端保留 600 条事实。 |
| N07 | Runtime 串行登记与捕获快照，RPC writer 屏障保证先响应快照再变化；真实多子 Agent 测试仅订阅 Session 即收到成员和四条真实通信。慢观察不阻塞执行或截断事实。 |
| N08 | 订阅管理单元测试覆盖共享、引用计数、断线恢复、旧回调隔离和 25 个项目；浏览器验证当前 Session 与固定 Agent 面板同时重连，前后台切换恢复。 |
| N09 | 浏览器拦截已提交 send 的响应与随后事件并关闭页面；新页面快照确认原 ID，重复同 ID 不增事实、不重复执行。传输前已持久化 ID 与原正文，无自动业务重发。 |
| N10 | 浏览器验证完整 Copy 菜单、Fork / 从这里重新开始、新会话草稿不自动发送、原会话仍可访问和独立续写。 |
| N11 | 浏览器验证 withdraw / stop / resume、归档与丢弃列表及恢复、失败输入仅填回编辑器。App 验证恢复标记不启动队列；历史协作不执行、不回滚文件。 |
| N12 | Undo API / 数据 / 页面动作和旧补读依赖删除；仅保留 Pending 撤回。文件 / Git / PTY / 设置 / CLI SIGINT 和三处 SIGKILL 崩溃窗口回归通过，无业务轮询。 |

### 检查结果

- `cargo fmt --all -- --check`：通过。
- `cargo test --workspace`：329 个测试通过，无失败。
- `cargo clippy --workspace --all-targets -- -D warnings`：通过。
- Web `format:check`、`typecheck`、`test`、`build`：通过；10 个 Vitest 文件、44 个测试。
- 隔离真实宿主：`test:browser`、`test:session`、`test:ui`、`test:render`、`test:panels`、`test:workspace`、`test:settings`、`test:fonts`、`test:theme`、`test:sidebar` 全部通过。
- `test:concurrency` 在独立宿主通过；1 / 10 客户端空闲观察无新增业务事件、CPU tick 均为 0。本机 debug 入队约 1.9–33ms，终态约 313 / 622ms，仅为本地冒烟数据，不是容量承诺。
- 前端预览按动画帧只发布受影响的视图；DOM 可使用本地窗口，事实无淘汰、无分页网络查询。
- Cargo 将内嵌资源构建到独立 OUT_DIR，前端独立生产构建使用 web/dist；不再相互删除编译输入。
- 生成 DTO 全文契约测试及 `git diff --check` 通过。没有添加旧协议兼容路径、lint ignore 或测试跳过。

本机未安装 go-task，Taskfile 的可选 DATA_DIR 参数未执行 task dry-run；等价 CLI 命令及实际宿主已验证。

验证使用临时 SQLite 和确定性模型，不调用真实付费模型。settings 测试修改模型目录，需最后运行或使用独立 fixture。外部依赖仍有 ts-rs 的 serde 宏提示、nix 未来兼容提示和 Vite 语法包体积提示，未屏蔽它们。

### 本地切换

- 旧 `~/.ash` 数据库、配置和工作目录未删除、未导入；新数据库使用 `~/.ash-v2/ash.sqlite3`（schema 2），只复制必要配置，目录权限 0700。
- 新增 CLI `--data-dir`；使用新目录启动，未知 schema 明确报错，不能覆盖原库。安装前保留旧可执行文件备份。
- 本地安装二进制 SHA-256：`135692712bf5a7bd6c192f3f00d9092143965c12fadd4eba680536932feaccb4`。
- 8081 已停止旧宿主并启动新安装二进制；新库重新登记当前项目。停机再启动后项目仍在，目录锁正常释放；运行进程的 executable 与安装文件匹配。
- Vite `0.0.0.0:5178` 代理 `127.0.0.1:8081`；localhost 与局域网 `http://192.168.0.65:5178` 的页面和初始化后 RPC 均验证通过。8081 同时提供同版本内嵌前端。
- 未做 Git 提交、推送、远程发布，也未启动真实模型任务。

初期仍不包含 TUI、多用户账号、看板、定时任务、分布式宿主和极端慢消费者策略；这些是明确排除范围，不是本轮遗漏。

## 2026-10-17 本地数据重置

用户明确要求删除旧数据、不做兼容。默认 `~/.ash` 的 schema 1 数据库、旧 sessions /
history.jsonl / projects.json / state.json 已删除；临时 `~/.ash-v2` 也已删除。保留默认
目录的 model.yaml 等配置，停止旧宿主后，以默认目录重新创建 schema 2 空库并登记当前项目。
当前 8081 后端不带 --data-dir 参数，5178 Vite 已重新启动。页面、WebSocket 和初始化均验证
通过。此前关于保留原业务库、使用 ~/.ash-v2 的切换记录仅是历史记录，已被本次重置替代。
