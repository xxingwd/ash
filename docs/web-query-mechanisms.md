# Ash Web 查询机制：历史、实时与其他页面

这是当前工作区的实现说明，不是新的协议设计。重点是弄清楚：**什么时候发起读取、返回什么、变化后重读哪里**。字段的规范定义见 [Web 协议](../PROTOCOL.md) 和 [生成的 Web 类型](../web/src/protocol.ts)；后续方案见[扁平会话设计](flat-session-design.md)，不属于本文描述的现行接口。

## 1. 先区分内容、通知和读取

| 层级 | 作用 | 例子 |
| --- | --- | --- |
| 内容模型 | 描述存储或展示的会话事实 | `TurnView` 表示一轮的状态和统计；`ItemOverview` 表示某条内容的简要信息；`ItemDetail` 表示按需读取的详情。 |
| WS 通知 | 告知哪些事实可能变了，不携带新正文 | `items_changed` 带会话、Turn 和 Item ID；`timeline_changed` 带受影响的 Turn ID。 |
| WS JSON-RPC 请求／响应 | 客户端主动读实际数据，初次读取和实时补读都可走这条连接 | `session/history`、`session/itemOverviews`、`session/timeline`。 |
| HTTP 资源查询与专用 WebSocket | 读取不属于聊天正文的数据；不沿用会话 `Change` | 文件、Git、设置、Bot 配置走 HTTP；终端清单走 RPC，终端数据走独立 WebSocket。 |

公开的 `ItemOverview.body` 有 **5 种**：`message`（用户、助手或协作消息，文字／图片是其子类型）、`reasoning`（思考）、`tool`（工具）、`context`（上下文变更）、`summary`（上下文摘要）。历史和实时共用这套类型，区别在每个接口返回的范围，以及 Item 是已确认的 `confirmed`，还是运行中的 `temporary`。订阅只注册通知，不推初始快照；服务端的普通会话读取不需要先注册订阅。见 [内容类型](../web/src/protocol.ts#L145-L177)、[订阅处理](../crates/ash-web/src/rpc.rs#L1012-L1017)和[直接读取约定](../PROTOCOL.md#L211-L233)。

## 2. 历史：按需要逐层打开

| 层级 | 什么时候读 | 接口与返回 |
| --- | --- | --- |
| 历史窗口 | 进入会话并知道选中分支时先读 `latest`；滚到已加载窗口边缘再按 `before`／`after` 补页。`anchor` 用于定位、精确刷新和重连恢复。 | `session/history` → `HistoryPage { range, turns, items }`。客户端当前每次显式请求 5 个 Turn，协议允许 1–20；不是一口气加载全部历史。 |
| 一轮执行目录 | 已完成的 Turn 默认折叠，打开后才冷读；正在运行的 Turn 默认打开。 | `session/timeline` → 分页后的直接行及过程组摘要。服务端按所选分支可见范围决定组边界，完整一组不会被目录页切开。 |
| 一个过程组的成员 | 点开组后读尾页，组内滚动再按游标补页。 | `session/groupItems` → `ItemPage`，每页最多 50 项。组边界由目录提供；成员是 `ItemOverview`，不是完整工具输出。 |
| 单条内容详情 | 展开工具、读取被截断的内容、复制需要全文等操作时按需读取。 | `session/itemDetail` → `ItemDetail`。工具详情包含完整输入和可用结果；图片字节另走附件资源，不进历史页。 |

`session/history` 的 `items` **实际只选 1 类 Item：`message`**，包括符合条件的初始提交与真正末尾的助手文字／图片概览。若末尾是工具，不为首屏往回挑一段较早助手正文；复制目标由独立的 `copy_items` 给出，也不预读正文。`turns` 是状态、时间、统计等元数据，`range` 是分支可见边界和分页游标。包含活动 Turn 的历史页可以合入有界的临时消息预览，但不会因此返回所有实时工具。见 [历史 SQL](../crates/ash-app/src/storage/turn_reads.rs#L679-L722)、[临时预览合并](../crates/ash-app/src/storage/read_api.rs#L30-L75)和[复制、目录、成员契约](../PROTOCOL.md#L198-L209)。

历史范围和前端 DOM 渲染窗口是两回事。`HistoryReader` 对相同会话、分支、观察代次和游标的在途读取去重；切分支或范围失效后不安装迟到结果。确认后的工具详情可在有界缓存中复用，临时详情不跨最后一个读者或断线保留。见[历史页去重](../web/src/history-reader.ts#L46-L98)、[客户端批次大小](../web/src/pane-state.ts#L8)、[滚动触发](../web/src/components/conversation.tsx#L103-L166)、[详情缓存契约](../web/README.md#L90-L102)。

## 3. 实时：推变更通知，客户端补读实际内容

当前会话的正文链路有 **5 种**通知。推送的 Item 内容类型是 **0 种**，并非 5 种 Item 各有一条专用推送。

| 通知 | 消息里有什么 | 前端怎么处理 |
| --- | --- | --- |
| `history_changed` | `session_id` | 历史结构变了，重读该会话 `latest`，按历史窗口规则合并；不是每次正文更新都走这里。 |
| `turn_changed` | `session_id`、`turn_id` | 刷新该轮状态、用量或统计等。若该 Turn 已在窗口，用 `session/history` 的 `anchor`、`limit: 1` 精确重读。 |
| `timeline_changed` | `session_id`、`turn_id` | 目录结构、可见性或组状态／统计已变化，由需要该目录的 Reader 重读。只追加既有正文的文本不必重读整个目录。 |
| `items_changed` | `session_id`、`turn_id`、`item_ids` | 有历史范围、缓存命中或读者需求时，自动调用 `session/itemOverviews`。若某条详情有读者，也可单独重新验证。回包是最新的完整**概览**，不是 token delta，也不是完整工具详情。 |
| `items_removed` | `session_id`、`turn_id`、`item_ids` | 清除撤回的临时 Item，通知详情读者并使目录失效；避免较早的在途响应把已撤回数据加回去。 |

入口：[控制器分发](../web/src/controller.ts#L283-L301)、[单轮刷新](../web/src/history-reader.ts#L178-L228)、[目录读取条件](../web/src/timeline-reader.ts#L125-L139)、[Item 缓存和撤回](../web/src/session-content.ts#L324-L371)。

### 请求频率与重连

- **不是定时轮询，也不保证一条通知等于一次 RPC。** 后端常规流式发布约有 50 ms 的调度合并窗口；前端按 Turn 用集合去重，每批最多 32 个 Item。同一轮请求在途时继续记下新变更，并在完成后再读；仍可能连续读取同一条增长中的正文概览。50 ms 是实现里的调度时间，不是实测网络频率或对每类事件的全局上限。见[后端流式发布](../crates/ash-app/src/runtime.rs#L1277-L1356)和[前端合批](../web/src/history-reader.ts#L112-L167)。
- **折叠组仍可能收到实时补读。** 折叠挡的是 `session/groupItems` 的成员分页，不挡当前运行 Turn 的按 ID 补读。反过来，中途打开会话或错过事件时，不能假定旧工具的 ID 一定会再推一遍。初次读取和断线补齐要按查询范围处理，不靠通知重放。见[组分页条件](../web/src/timeline-reader.ts#L194-L210)与[概览接纳条件](../web/src/session-content.ts#L324-L355)。
- **重连重新注册需要的范围并重新查事实。** 同实例同分支可以先保留已读的历史窗口；重新读取 `latest`，旧阅读窗口未被覆盖时尝试锚点页，两个窗口之间仍有缺口就按正常分页补齐。不是一次性回放丢失的事件。实例 ID 变化时清理原投影；旧连接、旧分支或过期版本的回包不覆盖新目标。见[连接恢复](../web/src/controller.ts#L1305-L1367)、[历史恢复](../web/src/history-reader.ts#L232-L303)和[协议的恢复边界](../PROTOCOL.md#L245-L249)。

**通知计数口径：**正文刷新核心 5 种；会话订阅可接收 10 种（再加 `queue_changed`、`branches_changed`、`session_changed`、`session_deleted`、`sessions_changed`）；整个 Web `Change` 枚举 13 种（再加 `project_changed`、`projects_changed`、`archives_changed`）。这个总数不含模型提供商内部事件或 WS 的 `observation/closed` 控制通知。见 [Change 定义](../crates/ash-web/src/dto.rs#L496-L540)、[作用域分发](../crates/ash-app/src/observation.rs#L261-L319)和 [WS 消息处理](../web/src/rpc-client.ts#L64-L86)。

### 当前工具组标题

当前工作区的分组级 `tool_preview` 由目录返回，折叠时也能显示。见[当前标题读取](../web/src/components/conversation.tsx#L954)。后续封口与标题规则见[扁平会话设计](flat-session-design.md#4-前端保留什么)。

## 4. 侧栏、会话详情和队列

| 位置 | 初次或手动读取 | 后续变化怎么读 |
| --- | --- | --- |
| 项目列表 | `project/list`；应用保留 `projects` 订阅。 | `project_changed`／`projects_changed` 触发全局项目目录读，不重读当前会话正文。 |
| 项目下的会话列表 | 针对被观察的项目并行读 `project/read` 和 `project/sessions`；后者只返回根会话。 | 该项目单个根会话变更按 ID `session/read`；批量变更会刷新项目列表。列表短暂缺项不直接当删除，用 `session/read` 的 `NotFound` 或精确删除通知确认。 |
| 会话标题与分支 | `session/read` → `session/branches` → `session/read` 核对 revision，再安装同一版本的会话与分支。项目归属另查 `project/read`。 | 当前会话或分支变化刷新元数据；分支换了，历史和队列按新分支查询，不从旧分支拼接。若选中分支已知，可提前发起历史和队列读取，不用等待协作树。 |
| 右侧 Agent 树、协作成员 | `session/collaboration` 独立读取同根会话列表，同根的观察共享在途读取。 | 成员变更按 `session/read` 读单个 ID。协作输入实际内容仍在接收会话的队列／历史，不是 Agent 树再取一份聊天记录。 |
| 待处理队列 | `session/queue`，按选中 Branch 和 `after` 游标读 `QueuePage`；不是历史页的一部分。 | `queue_changed` 后复查已加载范围，继续翻页用 `next`；旧分支、已撤回或已被认领的队列记录不会被旧回包装回。 |

代码：[项目与会话初次读取](../web/src/subscriptions.ts#L556-L628)、[元数据通知分发](../web/src/subscriptions.ts#L639-L689)、[Agent 成员与单行读](../web/src/subscriptions.ts#L229-L288)、[历史与队列启动](../web/src/controller.ts#L394-L415)、[队列 Reader](../web/src/queue-reader.ts)、[协作契约](../web/README.md#L8-L23)。

## 5. 其他页面和资源

| 位置 | 传输和查询 | 读取时机、缓存与刷新 |
| --- | --- | --- |
| 归档设置 | RPC `session/archived`，返回归档会话和归档子 Agent。 | 面板打开且 RPC 就绪时读；收到全局 `archives_changed` 或手动重试再读，不从侧栏的根会话列表猜归档状态。[归档面板](../web/src/components/settings-sessions.tsx#L21-L59) |
| 模型选择和默认模型 | RPC `model/list` 获取运行时目录；`model/defaults` 读取主模型／子 Agent 默认值。 | 启动加载目录，缓存于界面状态；模型设置按需要查默认值和目录。配置中的提供商、凭据和发现不是这份目录：设置页用 HTTP `/api/settings/models`，显式发现用 `POST /api/settings/models/discover`。[运行时目录](../web/src/controller.ts#L864-L872) · [模型设置](../web/src/components/settings-models.tsx#L79-L96) · [提供商配置](../web/src/settings-api.ts#L36-L38) · [模型发现](../web/src/components/settings-models.tsx#L312-L327) |
| 扩展与 Skills | HTTP `/api/settings/extensions` 和 `/api/settings/skills?directory=…`。 | 面板初始化读配置和适用 Skills；手动刷新只读当前标签所需数据。[扩展面板](../web/src/components/settings-extensions.tsx#L82-L112) |
| Debug | RPC `session/debugTurns` → `session/debugItems` → `session/debugItemDetail`。 | 面板打开读索引，点开 Turn／Item 再逐层读。仅查持久的 `confirmed` 事实，不混入实时临时预览；可选指定分支或读当前会话的全部持久分支。索引按会话、分支和服务端实例缓存，变更提示不自动覆盖正在看的索引。[协议](../PROTOCOL.md#L239-L243) · [Debug Reader](../web/src/debug-reader.ts#L25-L128) · [面板详情](../web/src/components/debug-panel.tsx#L196-L235) |
| 文件树 | HTTP `/api/workspace/tree`。 | 面板初始化或切换目录时读根和已展开路径；展开未缓存的目录才读其子项。手动刷新重读展开路径；切换目标会取消过期请求。[文件树](../web/src/components/explorer.tsx#L20-L64) · [资源查询](../web/src/workspace-api.ts#L19-L37) |
| 文件预览、Git 与差异 | HTTP `/api/workspace/file`、`/api/workspace/git`、`/api/workspace/git/log`、`/api/workspace/git/commit`、`/api/workspace/git/diff` 等；编辑预览用 HTTP `POST /api/workspace/edit-diff`。 | Git 状态随面板或目标读取，历史进入后才读日志；选中文件或提交才读预览／差异。用手动刷新或面板动作重查，不依赖会话变更通知。文件预览另有字节上限。[Git 面板](../web/src/components/git.tsx#L43-L64) · [文件与差异请求](../web/src/workspace-api.ts#L19-L150) |
| 项目终端 | RPC `terminal/list` 读终端清单；具体终端通过独立 WebSocket `/api/workspace/terminal` 附着。 | 打开或恢复终端区，以及创建／停止／退出后复查清单。终端连接发送和接收的是输入输出、尺寸等终端数据，不是聊天通知；断线重连附着同一终端，不等于重建 Shell。[清单状态](../web/src/terminal-state.ts#L21-L78) · [恢复与刷新](../web/src/terminal-state.ts#L116-L161) · [终端连接](../web/src/terminal-connection.ts#L115-L190) |
| Bot 与渠道 | HTTP `/api/bots`、`/api/channels`；单项配置、账号和投递记录在 Bot 专用 HTTP 接口。 | Bot 页面激活时读取配置和渠道；同一界面用项目／会话观察合并运行事实，不用聊天通知覆盖可编辑配置。账号、投递记录在相关界面读取；投递按筛选和游标分页。[Bot 页面](../web/src/components/bots.tsx#L129-L281) · [账号](../web/src/components/bot-settings.tsx#L100-L111) · [投递接口](../web/src/bots-api.ts#L213-L225) |

## 6. 从现象定位请求

- **刚打开会话**：先看元数据和 `session/history latest`、`session/queue`；协作成员另读，不应把三者算成同一个历史查询。
- **运行中正文频繁更新**：看 `items_changed` 后的 `session/itemOverviews`，并分开统计服务端通知数、客户端调用数和响应字节。如果看到 `session/history anchor`，区分它是不是 `turn_changed` 触发的单轮状态读。
- **只打开一条旧工具**：先看原有目录和成员是否已缓存。新请求可能是 `session/timeline`、`session/groupItems` 或 `session/itemDetail`，取决于实际展开到了哪一级。
- **切到 Git、设置或终端**：分别查看 HTTP 资源请求、设置 RPC／HTTP、终端清单 RPC／专用 WS，不用会话订阅的事件类型来计数。

以上是按源码核对的触发条件和类型，不是浏览器抓包结果；实际请求频率、流量和延迟需要单独测量。
