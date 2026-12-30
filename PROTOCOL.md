# Ash Web 协议 v25

客户端与服务端同步升级。请求解码与响应投影见 [RPC](crates/ash-web/src/rpc.rs) 和 [会话处理器](crates/ash-web/src/session_transport.rs)。Web 使用 [Item 类型](web/src/session-wire.ts) 和 [生成的共享类型](web/src/protocol.ts)。数据库版本要求见[切换说明](MIGRATING.md)。

## 传输和身份

浏览器和 Tauri WebView 都通过 `/rpc` 使用 JSON-RPC 2.0。PTY、文件、Git 和设置走独立资源。
Origin 存在时必须是 HTTP(S) 且 authority 与 Host 一致。服务拒绝 `Sec-Fetch-Site: cross-site`，
并使用请求的 Host 校验来源。桌面内置服务还校验 Host 是否为实际监听地址或 `--proxy-host`
配置的公开地址。远程访问的认证由部署入口提供。 [部署方式](crates/ash-desktop/README.md)

`/rpc` 握手时可协商 `permessage-deflate`。协商成功后，服务端对至少 1024 字节的出站 JSON 消息启用压缩，双向均不跨消息复用压缩上下文。未协商该扩展的连接使用普通文本帧。入站消息大小限制同样适用于解压后的正文。

连接后发送初始化请求。版本不匹配返回 `-32602`，未知方法返回 `-32601`。业务请求使用具名参数和独立的请求 ID。请求 ID 只关联回执，重试身份由业务参数决定。

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_version":25}}
```

记录返回的 `instance_id` 和 `protocol_version`。会话 ID、分支 ID、输入 Item ID 和执行 ID 各自标识不同对象。序号、位置、版本及队列顺序使用十进制字符串，避免损失整数精度。

## 打开目录和会话

1. 调用 `watch/open`，参数为 `{"kind":"catalog"}`。响应包含 `watch_id`、`seq`、项目、会话摘要和 Bot 列表。
2. 按目标会话的 `selected_branch_id` 调用 `watch/open`，传入 `kind:"session"`、`session_id`、`branch_id`。也可用 `session/read {session_id}` 直接取摘要。
3. 用响应中的 `state` 建立基线，保留 `live_items` 作为进行中的内容。状态包含历史上界、队列首页、协作成员、任务、执行状态等。通过 `session/history` 读取已确认的 Item。
4. 按 `watch_id` 和 `seq` 应用 `watch.events` 的事件批次。不同观察之间没有统一顺序。观察关闭会收到 `watch.closed`。断线后重新初始化并打开观察，使用新快照补齐历史。离开时调用 `watch/close {watch_id}`。

业务回执和事件可以先后到达。客户端只向当前观察应用事件，取消观察不会取消执行。

消息和队列条目的协作来源为 `{"kind":"agent","session_id":"…","item_id":"…"}`，标识发送方及其来源 Item。完成报告使用 `agent_finished`。插件续跑输入使用 `{"kind":"plugin"}`，由宿主以 `followup` 入队。连续次数和插件状态保留在宿主内部。脚本通知和后台结果使用 `{"kind":"script","parent_tool_id":"…"}`，关联发起的 exec Item。Linux 命令通知使用 `{"kind":"command_finished","command_id":"…"}`，由宿主写入原分支队列。其中 `command_id` 对应命令工具的 `session_id`。消息和队列条目均无 `reply_to`。工具的 `tool.progress` 事件携带 `item_id`、`phase` 和 `preview`，资源回执随已确认的工具 Item 返回。

Code Mode 的每次子调用都有独立的工具 Item、进度和详情。实时与历史工具 Item 的可选字段 `parent_tool_id` 指向所属 `exec` 的 Item ID，与模型提供的 `call_id` 分开。直接调用省略该字段。父子项可能跨历史页，按 ID 关联。

首次准备的上下文基线没有公开 Item。后续变化通过 `context.added` 发布，历史使用相同的 `kind: "context"` 和 `text`。同批变化合并显示，例如“项目指令已移除，技能已更新”。简介不含指令正文、文件路径或自定义扩展标识，客户端直接展示，不解析文案。

## 历史和详情

`session/history` 需要 `session_id` 和 `branch_id`。响应含 `items`、`through`、`more`，有耗时记录时还可含 `elapsed_before`。

| 参数 | 读取范围 |
| --- | --- |
| 省略 `through` | 读取时的当前历史上界 |
| `through: null` | 固定在空历史，后续追加的 Item 不会进入该页 |
| `through: "42"` | 固定到位置 42，包含该位置 |
| `before` 或 `after` | 严格早于或晚于指定位置。二者互斥，均省略则读最近一页 |
| `limit` | 1 到 50，默认 50 |

打开会话时将 `state.history_head` 原值传给 `through`。向前补页保持同一上界，传入已读最早位置作为 `before`。重连补缺口可用已读位置作为 `after`，以新快照上界为准。进行中的消息按 `item_id`、正文槽位 `index` 和 UTF-8 偏移 `from_bytes` 接收增量。

- `session/itemDetail {session_id, branch_id, item_id}` 按需读取正文、思考、工具或摘要详情。
- `session/copyTarget {session_id, branch_id, anchor_item_id}` 返回可复制的目标或 `null`。
- Linux 上的 `GET /api/session/command?session_id=...&item_id=...` 提供命令的只读观察。两个 ID 分别指 Ash 会话和工具 Item。返回当前状态和最近 4 KiB 的 `output`，查不到对应的受管命令时返回 `null`。响应禁止缓存，不推进模型输出游标。字段见 [AI 命令会话](docs/ai-processes.md)。
- 图片提交使用 base64。读取使用 `/api/session/attachment`，由服务端核验所属会话、Item 和内容槽位。

## 输入和执行

| 方法 | 参数及结果 |
| --- | --- |
| `session/start` | `session_id, project_id, model, input_item_id, input`，可选 `git_branch, child_model`。创建会话并提交首条输入，返回 `session_id, branch_id, input_item_id` |
| `session/create` | `session_id, project_id`，可选 `model, git_branch, child_model`。只创建会话 |
| `session/send` | `branch_id, input_item_id, input, mode`。接纳成功返回 `null` |
| `session/input` | `session_id, branch_id, anchor_item_id`。只读返回该轮首条用户输入的完整 `{content}`，保留文字和图片顺序。单独调用，不能批量请求 |
| `session/fork` | `branch_id, anchor_item_id, expected_head, input_item_id, input`。从该轮用户输入之前继续，原子切换历史并按 `followup` 入队，返回 `null` |
| `session/queue` | `session_id, branch_id, after, version`。沿当前队列的 `next` 和版本补页，返回 `entries, next, version` |
| `session/promote` | `branch_id, input_item_id, execution_id`。将排队输入补充到指定执行 |
| `session/withdraw` | `session_id, input_item_id`。撤回后返回原始 `input` 和 `mode` |
| `session/cancelInput` | `session_id, execution_id, input_item_id`。取消指定执行持有的输入 |
| `session/cancel` | `session_id, execution_id`。取消对应执行 |
| `session/stop`、`session/resume` | `session_id`。停止或恢复调度 |
| `session/compact` | `session_id, expected_revision`。请求压缩上下文 |

`git_branch` 仅在创建会话时指定。省略或传 `{"kind":"current"}` 使用项目当前目录。传 `{"kind":"new","name":"feat/example","base":"refs/heads/main"}` 从指定的本地分支或远端跟踪分支创建新分支及独立工作树。`base` 为完整的 `refs/heads/…` 或 `refs/remotes/…` 引用，省略时使用项目 HEAD。创建时从本机解析起点，不执行 fetch。新分支名必须未被使用，禁止指定目标路径。重试须沿用原选择、名称和基准引用。创建回执保持不变。绑定到工作树的会话摘要包含 `worktree: {branch, directory}`，普通会话省略该字段。Git 分支与会话历史的 `selected_branch_id` 相互独立。

`input.content` 是有序文字和图片数组。`mode` 取 `followup`、`steer` 或 `inject`。接纳成功后仍需观察消费和执行结果。断线时在途写入结果未知，重试首发或发送必须复用原身份和原参数。相同身份携带不同内容会被拒绝。

编辑历史仅限普通根会话。客户端用用户消息的 Item ID 定位，用打开编辑时的 `history_head` 十进制字符串作为 `expected_head`。提交时原路径和历史末尾必须仍匹配，执行已结束且队列为空。相同请求可原样重试。目录通知中的 `selected_branch_id` 改变后重新打开会话观察，旧观察终止。旧记录仍保留，工作区和工具产生的外部效果不随之回滚。

## 目录和设置

- 项目操作包括 `project/create`、`project/rename`、`project/remove` 和 `project/reorder`。项目列表随目录观察提供。
- `worktree/verify {session_id}` 按执行前的规则检查会话目录与分支，成功返回 null，不改动文件或会话。
- `worktree/unused {project_id}` 返回无引用的独立工作树 `{worktree_id, directory, branch}[]`，不包含锁定、分离或可修剪的条目。
- `worktree/remove {project_id, worktree_id, branch}` 仅移除无引用、干净且分支仍匹配的 Ash 工作树，保留分支。工作树 ID 为创建会话的 UUID。项目仍有终端时拒绝移除。成功返回 null。
- `session/rename`、`session/setArchived`、`session/delete` 和 `session/setModel` 携带目标及期望版本。`session/archiveBatch` 逐项提供版本。`session/archived` 支持按 `after` 补页。
- `session/copy {source_session_id, session_id, anchor_item_id?}` 使用独立的目标会话 ID。省略锚点时复制整个会话。传入已结束一轮的末条完整助手回复 ID 时，仅复制当前路径到该回复及其收尾记录，不带后续消息和队列。新会话初始暂停。重试复用同一目标和锚点。
- `session/setModel {session_id, model, expected_revision}` 在目标会话空闲时切换主模型。支持普通会话、Bot 和已有直属子 Agent。对 Bot 的修改同时更新显式模型配置。修改指定成员时使用该成员自己的 `session/read` 版本。
- 创建普通会话时，`child_model` 可指定新建子 Agent 的模型，从首轮开始生效。省略或传入 `null` 时跟随默认设置。`session/start` 重试时校验创建时的模型选择，后续切换不改变原回执。
- `session/setChildModel {session_id, model, expected_revision}` 设置根会话新建 Agent 的模型，`model` 必填，显式 `null` 清除本会话设置。会话摘要的可选 `child_model` 仅在设置覆盖时出现。空闲会话队列中仅有等待附加的 `agent_finished` 完成报告时仍可切换。两个切换方法成功均返回 `null`，新版本和模型选择由会话观察推送。
- `model/list` 提供可选模型。Web 使用 `model/defaults`、`model/setDefault` 和 `model/setChildDefault` 管理默认值。Bot 和定时任务的请求由 [Web 客户端](web/src/bot-management.ts) 定义。

## 文件预览与原始下载资源

`GET /api/workspace/git/branches?directory=...` 返回已注册项目的 `{current, branches, dirty}`。`dirty` 表示有暂存、未暂存或未跟踪改动。列表包含本地和远端跟踪分支的完整引用，排除符号别名和标签。分离 HEAD 时 `current` 为 `null`。

`GET /api/workspace/file?directory=...&path=...` 返回原始字节，不再返回 FilePreview JSON／Base64；
`download=1` 返回浏览器 attachment。二者共用注册项目校验、路径解析和普通文件安全打开，保留
绝对路径、工作目录外路径及普通 symlink 语义；拒绝目录、FIFO／设备，不把目录类型当作沙箱授权。
只有 file 查询接受 download 参数，tree／Git 查询仍严格拒绝额外参数。

预览在发响应头前有界读取并核对实际长度，超过 2 MiB 返回 413；读取期间增长超限或长度变化明确
失败。下载不受预览限额或 10 秒整体期限限制，打开／读取前缀阶段仍有超时，之后按不超过 64 KiB
的分块流式传输；断连释放文件，服务关闭取消读取。声明 Content-Length 以已打开文件 metadata 为准，
读取期间增长不多发、缩短以流错误结束，不伪造完整成功。

响应包含准确长度、Content-Type、`Cache-Control: no-store`、`X-Content-Type-Options: nosniff`，
以及无 allow-same-origin 的 CSP sandbox，HTML／SVG 不能作为可信同源页面执行。
Content-Disposition 使用安全 basename 和 UTF-8 filename*；预览使用 inline，下载使用 attachment。
文本按 UTF-8／二进制边界解码，图片使用受同一预览限额保护的直链；主动内容维持受限 iframe。
下载交浏览器管理，不通过 fetch→Blob 整文件缓冲；预览失败、超大或二进制仍可下载。
不支持目录 ZIP、Range、多选任务或前端完整文件缓存，不保证预览后零重复传输。

此 HTTP 返回类型是前后端同步破坏性切换；旧前端 JSON 读取不能用于新资源，部署须一起更新。
该资源切换本身不改变输入附件格式。

## 模型发现资源

`POST /api/settings/models/discover` 接受 `{provider,base_url?,api_key?,protocol}`，protocol 使用
与配置一致的严格词汇：`openai`、`openai-responses`、`anthropic`。API key 可使用显式值或已保存
的供应商凭据，不回传凭据。默认 host 来自协议，显式 base_url 保留路径并在去掉末尾 `/` 后
请求 `/v1/models`；拒绝非 HTTP(S) 地址和 URL 内嵌用户名／密码，不跟随重定向。

OpenAI 两协议使用 Bearer auth，不使用 Anthropic 分页字段；Anthropic 使用 `x-api-key` 和
`anthropic-version`，以 `limit=1000`、`after_id` 遍历，最多20页。分页缺失／重复游标或超过上限
明确失败，不返回截断成功；完成后按 id 排序去重。单请求20秒、整体30秒限制保持。

协议现直接解码为 `ash_protocol::Protocol`：未知字符串返回 JSON 字段校验 **422**（原手动解析
为400），错误正文采用 Axum 的解码提示，不再是固定“未知模型协议” JSON。协议为 null／数字
由枚举解码器归类为 **400**，缺失字段／未知额外字段为 **422**，均在凭据查找和网络访问之前
拒绝。有效协议下的凭据、地址、远端状态／响应格式与分页错误仍为400，错误消息不包含远端
响应正文或API key。该历史 HTTP 校验变化当时不修改 SQLite 或 RPC v13 DTO，调用方应以失败状态而非
固定中文文案判断无效协议。

## Project terminal resources

The additive RPC methods `terminal/list {project_id}`, `terminal/create {project_id, terminal_id, session_id?}`
and `terminal/stop {project_id, terminal_id}` use project identity and UUID terminal identity.
An optional session must own a verified worktree in this project. New shells start there. Existing shells keep their directories.
List returns `Terminal[]`; create returns `Terminal {id, project_id, title}`. Create retries with the
same live identity return the existing terminal; stop of an already-ended terminal is successful.
Missing projects and cross-project attach targets are rejected. The live list is empty after an App restart.

`/api/workspace/terminal?project_id=...&terminal_id=...` attaches to an existing terminal.
The first frame must be JSON `{"type":"resize","cols":100,"rows":30}` (2–500 columns,
1–200 rows), within 5 seconds. The server sends `{"type":"ready"}`, then
`{"type":"size","cols":100,"rows":30}` and a binary ANSI screen snapshot. Later binary frames
are generated display updates, not raw shell output; a new `size` precedes updates at changed
geometry. The most recently attached browser controls size. Authorized attachments can send binary
input. Binary output uses chunks of at most 8 KiB and a 64 KiB unacknowledged window. After xterm
consumes bytes the same connection sends `{"type":"ack","bytes":N}`. Zero/over-credit ACK is rejected.
A stalled or lagging connection can be closed without blocking or ending the host PTY; reconnect
gets a fresh snapshot. On terminal exit or explicit stop the server sends `{"type":"detached"}`.
Hidden panels detach without ending the shell; unexpected disconnects have three bounded retries.
Deploy client and server together; this WebSocket resource does not negotiate its framing separately
from RPC. See [terminal integration](docs/terminal-integration.md).
Use `terminal/stop` for explicit termination, affecting every attached browser.
Terminal list reads on panel open, project restoration, focus and RPC reconnection refresh local tabs.
