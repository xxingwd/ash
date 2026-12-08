# Ash 扁平会话设计 · 完整评审稿

> 提案，未实施。替代此前的 Turn 会话提案。首版移除底层 Turn，历史与实时一起切换到扁平 Item；聚合归前端。**每个会话只展示并操作当前分支，暂不提供分支选择或分叉入口。** 沿用 WebSocket JSON-RPC，不改现有界面样式。协议可破坏性切换，旧数据不能丢。

| 事实 | 谁提供 |
| --- | --- |
| 内容、顺序与可见范围 | 同一分支的 `Item`；`id` 管身份，`position` 管顺序 |
| 全局可见会话的基础状态，包括子 Agent | `catalog`，供菜单、看板和导航使用 |
| 当前会话的实时正文、执行、重试、队列、后台任务与子 Agent 摘要 | `session` 的 `live_items` 和 `state`；已确认历史只走 `session/history` |
| 最终执行失败或无法恢复的中断 | 已落库的 `error` Item，按位置出现在历史；重试只在 `session` 状态；主动停止只记执行终态 |
| 工具参数和结果、完整思考、压缩摘要正文 | 一次 `session/itemDetail` 按 `item_id` 读取 |
| 分组、折叠、阅读位置、选区、焦点、草稿 | 前端本地状态；不是数据库对象或推送事件 |

**协议总则：统一订阅与批次，不统一事件载荷。** `catalog` 供全局导航，`session` 供当前详情；各模块发自己的带类型报文。同一项变化需要一起可见时放进同一个 `watch.events`，不塞进通用 `changes` 字段。历史、详情和发送仍走普通 RPC。

**不引入**公开 `Run`、服务端过程目录、事件账本或任务日志订阅。除明确延后的能力外，保留[现有 Web 交互](../web/README.md)。模块切分、关联调用方和切换门槛见[架构评审与切换清单](flat-session-architecture-review.md)。

## 0. 首版分支范围

- **前端：** 聊天页没有分支列表、选择器或热切换。暂不提供从历史分叉、编辑旧消息、重新生成；不以覆盖历史或隐式新建分支代替。普通发送、取消、文字复制，以及切换到另一个会话或子 Agent 都照常。
- **协议：** 不发布 `session/branches`、`session/fork`、`session/edit`、`session/regenerate`、`branch/select`。保留 `branch_id` 作为历史位置所属范围和读写目标校验，不用请求里的值改变当前分支。不设 `branch.changed` 事件，不把已开的订阅改绑到别处。
- **数据：** 新会话创建一条初始分支；旧会话保留原来的 `selected_branch_id`，不重置到第一条分支。非当前分支的历史、截点、引用和待执行队列保留在原处，但不出现在首版普通界面，也不参与认领。不合并、不清理、不挪到当前分支。

## 1. 内容格式：Item 带简介，展开读详情

[`Item`](../GLOSSARY.md) 是单条独立内容。实时更新里的 `item` 是一条，历史页里的 `items` 是 `Item[]`；SQLite 的 `items` 也是复数表名，一行一条。不另定义 `Items` 对象。

```ts
import type {
  InputMode, ItemPhase, Json, MessageContentView, Project, Session, Submission,
  ToolResource, StopReasonPreview, Usage,
} from '../web/src/protocol';

type Id = string;
type Position = string; // 分支内的十进制整数，按数值比较；允许空洞
type BranchScope = { session_id: Id; branch_id: Id };
type HistoryRef = BranchScope & { through: Position | null; after?: Position }; // after 可限定精确切片
type ItemRef = { session_id: Id; item_id: Id; content_index?: number };
type Reference =
  | { kind: 'item'; target: ItemRef }
  | { kind: 'slice'; target: HistoryRef }
  | { kind: 'selection'; session_id: Id; items: Id[]; truncated?: true }
  | { kind: 'invocation'; session_id: Id; tool_item_id: Id; execution_id: Id };
type ExecutionResultPreview =
  | { kind: 'yielded' | 'cancelled' | 'interrupted' | 'truncated' }
  | { kind: 'stopped'; reason: StopReasonPreview }
  | { kind: 'failed'; text: string; truncated: boolean };
type MessageSource =
  | { kind: 'assistant' | 'user' }
  | { kind: 'channel'; channel_id: Id; sender: string }
  | { kind: 'scheduled_task'; schedule_id: Id; scheduled_at: string }
  | { kind: 'goal'; revision: string }
  | { kind: 'agent'; source: Reference }
  | { kind: 'agent_finished'; session_id: Id; execution_id: Id; result: ExecutionResultPreview }
  | { kind: 'request_cancelled'; request: Reference };
type ErrorInfo = { code: string; message: string }; // 稳定代码 + 有界、已脱敏的文案
type MessageFields = {
  source: MessageSource; content: MessageContentView[];
  submission: Submission | null; reply_to: Reference | null;
};
type Message = { kind: 'message'; incomplete?: true } & MessageFields;
type Reasoning = { kind: 'reasoning'; phase: 'running' | 'finished' | 'incomplete';
  preview: string; elapsed_seconds: number };
type Tool = { kind: 'tool'; call_id: Id; name: string; phase: ItemPhase; preview: string;
  resource: ToolResource | null; waiting_for_agent: boolean };
type Summary = { kind: 'summary'; phase: 'running' | 'finished' | 'failed' | 'cancelled'; preview: string };
type ErrorFields = { kind: 'error' } & ErrorInfo;
type ItemKey = { id: Id; position: Position; break_before?: true; usage?: Usage };
type EndPhase = 'finished' | 'failed' | 'cancelled';
type ActiveToolPhase = 'preparing' | 'running';
type Item = ItemKey & (Message | { kind: 'context'; text: string } | ErrorFields
  | (Reasoning & { phase: 'finished' | 'incomplete' })
  | (Tool & { phase: EndPhase }) | (Summary & { phase: EndPhase }));
type LiveItem = ItemKey & ((Omit<Message, 'incomplete'> & { open_text: number[] })
  | (Reasoning & { phase: 'running' })
  | (Tool & { phase: ActiveToolPhase }) | (Summary & { phase: 'running' }));
type ItemDetail = { item_id: Id } & (
  | { kind: 'tool'; input?: Json; result?: Json }
  | { kind: 'reasoning'; text: string }
  | { kind: 'summary'; result: { text: string; covered: HistoryRef } | { error: string } | null }
  | { kind: 'message'; texts: { index: number; text: string }[] }
);
```

`kind` 与内容字段同层，不再包正文对象。历史及 `added`／`ended` 携带已确认的 `Item`；快照中的 `live_items` 及流式事件携带临时基线，只有流式消息有 `open_text`，空数组表示没有可追加槽。两者共用内容字段，是否落库由入口确定，不再传单独标志。`break_before` 是确切的分组分界，不是分页边缘。

`ExecutionResultPreview` 是收尾简介，不是公开的执行对象。引用语义区分 Item、固定历史截点和调用来源；调用来源不自动算完成证据。前端不能通过角色、正文或相邻项猜来源。文字与图片引用沿用当前内容形状，资源本体走原有资源读取。

**列表里的「摘要」就是 `preview` 简介。** 工具、思考、压缩摘要都用同一规则，不再给简介加一种对象、事件或查询。`summary` 仍是上下文压缩这一种 Item，不是承载各种简介的容器。

| Item | 历史、首屏与实时里的简介 | 详情里的内容 |
| --- | --- | --- |
| `tool` | 名称、阶段和短说明，如「读取 README」 | 完整 `input`、`result`，大附件走资源读取 |
| `reasoning`（Thinking） | 短摘录、耗时和结束状态 | 完整思考正文 |
| `summary`（上下文压缩） | 阶段和短摘录，如「上下文已压缩」 | 完整压缩正文、覆盖截点或错误 |

普通 `message` 直接传聊天正文；只有文本槽标了 `truncated: true` 才需要按需补全文，比如复制全文。`texts` 按原 `content` 下标返回这些槽的完整文字，不重传图片、来源或提交信息，不另加 `has_detail`。`context` 只展示有界 `text`，首版不提供详情；完整结构化数据仍在后端用于模型上下文。`SessionSummary` 只是会话列表行，与 Item 不混用。

`error` 是执行最终失败或无法恢复的中断留下的独立 Item。即使没有助手输出也能落库，不造空消息。`code`、`message` 已脱敏、有界，直接随 Item 传输。错误尾注不进模型；失败的半截正文以 `incomplete: true` 保存，思考以 `phase: 'incomplete'` 保存，两者及其 provider 续接数据均跳过模型投影。此前已独立完成的内容及配对工具结果保留。主动停止只持久保存 `cancelled` 收尾事实，不插历史行。

历史工具 Item 例如：

```json
{
  "id": "I4", "position": "4", "kind": "tool", "call_id": "C4", "name": "read",
  "phase": "finished", "preview": "读取 README", "resource": null, "waiting_for_agent": false
}
```

同一个 `session/itemDetail({session_id, branch_id, item_id}) → ItemDetail` 用于展开三类详情或补被截断的正文。返回的 `kind` 必须与 Item 的 `kind` 一致；不携带 Item 状态，不写回列表。工具参数或结果尚无值时省略相应字段，参数或结果本身是 JSON `null` 时保留。压缩成功返回正文和覆盖范围，失败返回错误，运行中或取消且无内容时 `result: null`；阶段以 Item 为准。可见但不支持详情的目标（`context`、`error` 或没有截断槽的 `message`）返回参数错误，不返回假详情。

详情读取校验授权与当前分支可见性。运行中读的是当时的值；已展开项遇到阶段变化、Thinking 结束或确认时可合并补读，不因每次简介变化而查询。聚合和计数都不查询。临时响应按当前观察代次和单项请求代次安装；项进入终态、观察代次变化或已发起更新的详情读取时，不能安装更早的回包。确认详情可有界缓存，临时详情不跨重连复用。

## 2. 两种订阅与查询入口

| 需要什么 | WebSocket 方法 | 返回／后续事件 |
| --- | --- | --- |
| `catalog`：应用全局 | `watch/open({kind: 'catalog'})` | 可见项目和根／子 Agent 摘要；后续收 `projects.updated`、`sessions.updated`，不传正文 |
| `session`：当前详情 | `watch/open({kind: 'session', session_id, branch_id})` | `live_items` 和完整 `state`；后续收本范围的 Item 与状态事件，**不附带已确认的历史页** |
| 结束订阅 | `watch/close({watch_id})` | `null`；不停止执行 |
| 直达会话且还没目录数据 | `session/read({session_id})` | 当前分支等基础信息；通常直接用目录的 `selected_branch_id` |
| 历史首屏／前翻／断线补缺 | `session/history({session_id, branch_id, before?, after?, through?, limit?})` | 已确认 Item 页，不注册订阅 |
| 展开或补全文 | `session/itemDetail({session_id, branch_id, item_id})` | 只返回 Item 缺的内容，不注册订阅 |
| 队列首窗之外 | `session/queue({session_id, branch_id, after, version})` | `QueuePage`；`after` 取上一页的 `next`。版本已变返回 `Conflict`，不加回已消费项 |

```ts
type WatchScope = { kind: 'catalog' } | ({ kind: 'session' } & BranchScope);
type WatchHead = { watch_id: Id; seq: string };
type SessionSnapshot = WatchHead & { live_items: LiveItem[]; state: SessionState };
type CatalogSnapshot = WatchHead & { projects: Project[]; sessions: SessionSummary[] };
type QueueEntry = Omit<MessageFields, 'submission'> & { id: Id; submission: Submission; mode: InputMode };
type Queue = {
  paused: boolean; total: number; version: string; next: string | null;
  entries: QueueEntry[];
};
type QueuePage = Pick<Queue, 'version' | 'entries' | 'next'>;
type TaskSummary = { id: Id; title: string; phase: 'queued' | 'running' | 'finished'
  | 'failed' | 'cancelled' | 'interrupted' };
type RetryState = {
  attempt: number;      // 正在等待或执行的尝试，首次请求算 1
  max_attempts: number;
  error: ErrorInfo;     // 上一次失败的原因，不是最终结果
} | null;
type SessionState = {
  session: SessionSummary; revision: string; execution_id: Id | null;
  queue: Queue; members: SessionSummary[]; tasks: TaskSummary[];
  history_head: Position | null; tail_closed: boolean; retry: RetryState;
};
type SessionSummary = Pick<Session, 'id' | 'project_id' | 'parent_id' | 'root_id'
  | 'selected_branch_id' | 'name' | 'title' | 'model' | 'archived'
  | 'created_at' | 'updated_at' | 'usage' | 'queued' | 'child_count'
  | 'current_step' | 'active_started_at'> & {
  status: 'idle' | 'running' | 'stopping'; last_result: ExecutionResultPreview | null;
};
```

- `watch/open` 返回 JSON-RPC `result`；同一连接上用 `watch.events` 接收后续批次，用 `watch/close({watch_id})` 退订，不停止执行。以 `seq: "0"` 返回快照，随后从 `"1"` 连续编号；快照和第一批从同一观察切点交付，服务端先发该 watch 的快照响应、再发第一批；客户端在处理响应时安装路由和快照，不能在两者之间漏变更。`seq` 只在一个 watch 内比较；配置写入的 `revision` 与它无关，不随 token 增长。
- **`branch_id` 是精确目标。** 首版公开正文订阅、历史、队列、详情与发送只接受目标会话的当前分支；按 Item 定位的正文操作也校验当前分支可见性。先做权限和归属检查；若目标是同会话但非当前分支，返回 `Conflict`，不回空列表、不换成当前分支执行。前端可刷新会话元数据，但不把旧读的游标、旧提交或草稿自动改投到另一分支。重放已完成的幂等提交只返回原回执，不再触发认领。
- **全局摘要看 `catalog`。** 首次给可见会话列表与有序项目列表；后续目录独立接收 [`projects.updated` 和 `sessions.updated`](#31-事件合同)。`current_step` 是有界简介，合并高频更新，不发正文、队列成员、工具结果或 token。目录移出不等于会话删除，不清草稿。项目配置、Bot 配置、频道线程和资源读取仍用各自入口。
- **当前详情只看它的 `session`。** `state.session` 是自身摘要，`state.members` 是同根其余可见成员（含需要展示的根、祖先和后代）。右侧把自身与成员按 `parent_id` 建树，用 `created_at + id` 稳定排序。比如打开 `R → A → B` 的 `B`，快照就能显示从 `R` 开始的树，但 `live_items` 只有目标分支尚未确认的 Item。点 `A` 只换 `session`，全局 `catalog` 不动，同根树保留界面节点与折叠状态。
- **同一份摘要结构，两种使用范围。** 菜单／看板从 `catalog` 读，当前会话和右侧树从 `session` 读，不把两路结果混成相互覆盖的缓存。快照一次给齐当前状态，不等各类事件凑首屏；自身摘要、成员、队列、任务、执行与尾部封口之后各有自己的更新报文。确认头只随快照交付，之后由已确认 Item 推进。执行中的 `execution_id` 只在详情中，空闲为 `null`。每个 watch 独立校验序号；快照或批次超限明确报错，不截断成假全量。
- 队列条目是待执行输入，不是正文 Item：沿用原输入 ID，不带 `position`；认领才用同 ID 发 `message.added`。`queue.version` 在该队列快照变化时推进，不受正文流影响；`next` 为 `null` 才表示到队尾。`tasks` 仅列有权限查看的任务摘要，没有来源返回 `[]`。任务可以跨前台执行存活；终端活着不等于某命令在跑。明确投递通知且被认领时才入历史，不把任务状态或日志变成聊天 Item。

### 订阅示例

应用打开全局目录；点开 `B` 后，打开 `B` 的 `b1` 分支。服务端分别分配 `watch_id`，两条 `seq` 独立：

```json
[
  { "jsonrpc": "2.0", "id": 1, "method": "watch/open", "params": { "kind": "catalog" } },
  { "jsonrpc": "2.0", "id": 2, "method": "watch/open",
    "params": { "kind": "session", "session_id": "B", "branch_id": "b1" } }
]
```

两个对象分别发送。第一个结果给 `projects` 和 `sessions`，第二个结果给当前会话的 `live_items` 和 `state`（包括右侧协作树）。队列和成员之后分别用 `queue.updated` 和 `members.updated` 推新值，都在 `session` watch 上，不另开订阅、不发读取请求。

例如第二个结果的 `state.history_head` 为 `"40"`，首屏历史执行下面的普通 RPC：

```json
{"jsonrpc":"2.0","id":3,"method":"session/history","params":{"session_id":"B","branch_id":"b1","through":"40"}}
```

首屏只需这一页；等待期间继续应用实时批次。订阅先建立并固定切点，切点以内由历史 RPC 负责，切点以后由实时批次负责。即使 I41 在历史回包前确认，也不会因为首屏固定在 40 而漏掉。没有历史时 `history_head: null`，无需做空首屏查询。

## 3. 历史、实时与断线恢复

```ts
type HistoryPage = { items: Item[]; through: Position | null; more: boolean };
type ItemOf<K extends Item['kind']> = Extract<Item, { kind: K }>;
type LiveOf<K extends LiveItem['kind']> = Extract<LiveItem, { kind: K }>;

type MessageEvent =
  | { type: 'message.started' | 'message.updated'; item: LiveOf<'message'> }
  | { type: 'message.delta'; item_id: Id; index: number; from_bytes: number; delta: string }
  | { type: 'message.added' | 'message.ended'; item: ItemOf<'message'> };
type ReasoningEvent =
  | { type: 'reasoning.started'; item: LiveOf<'reasoning'> }
  | { type: 'reasoning.progress'; item_id: Id; preview: string; elapsed_seconds: number }
  | { type: 'reasoning.ended'; item: ItemOf<'reasoning'> };
type ToolEvent =
  | { type: 'tool.started'; item: LiveOf<'tool'> }
  | { type: 'tool.progress'; item_id: Id; phase: ActiveToolPhase; preview: string;
      resource: ToolResource | null; waiting_for_agent: boolean }
  | { type: 'tool.ended'; item: ItemOf<'tool'> };
type SummaryEvent =
  | { type: 'summary.started'; item: LiveOf<'summary'> }
  | { type: 'summary.progress'; item_id: Id; preview: string }
  | { type: 'summary.ended'; item: ItemOf<'summary'> };
type ContextEvent = { type: 'context.added'; item: ItemOf<'context'> };
type ErrorEvent = { type: 'error.added'; item: ItemOf<'error'> };

type SessionEvent = MessageEvent | ReasoningEvent | ToolEvent | SummaryEvent | ContextEvent | ErrorEvent
  | { type: 'session.updated'; session: SessionSummary; revision: string }
  | { type: 'members.updated'; members: SessionSummary[] }
  | { type: 'queue.updated'; queue: Queue }
  | { type: 'tasks.updated'; tasks: TaskSummary[] }
  | { type: 'execution.updated'; execution_id: Id | null; retry: RetryState }
  | { type: 'tail.updated'; closed: boolean };
type CatalogEvent =
  | { type: 'projects.updated'; projects: Project[] }
  | { type: 'sessions.updated'; sessions: SessionSummary[]; removed: Id[] };
type Batch<E> = WatchHead & { events: E[] }; // watch.events 的 params
type WatchClosed = { watch_id: Id; reason: 'Overloaded' | 'NotFound' | 'Forbidden' | 'StorageUnavailable' };
```

**历史。** 页只返回已确认且入列的公开 Item，按 `position` 升序。首版每页默认和最多 50 个 Item，并受字节预算约束；大内容走详情或资源读取，不跳过必经项。`through` 是指定分支的包含上界；省略时固定到该次读取的已确认头并回传，`null` 读空。`before` 向旧记录翻，`after` 向新记录补，都是排他位置且互斥；都省略读最近一页。`more` 只回答该方向还有没有，下一次以本页首项／末项继续并固定 `through`。位置可跳号，是否连得上由分页的关系证明，不靠位置相差 1。服务端验证截点；位置必须和分支一起解释，兄弟分支的同值位置不代表同一项。

### 3.1 事件合同

所有事件都装进 `watch.events { watch_id, seq, events }`。`type` 直接表明归属和动作，如 `tool.progress` 或 `queue.updated`；各类型直接定义自己的字段，不套通用 `payload`、`changes` 或 `item.*`。不提供按事件名选订的第三种入口。一个批次按数组顺序应用，全部应用后才对 UI 可见。跨 watch 没有共同序号，也不要求目录与详情同帧更新。

| 订阅 | 状态事件 | 字段与应用方式 |
| --- | --- | --- |
| `catalog` | `projects.updated` | `projects`：完整有序的可见项目列表，整表替换。 |
| `catalog` | `sessions.updated` | `sessions`：变动的完整摘要行，按 ID 写入；`removed`：移出目录的 ID，与 `sessions` 不重叠。两字段均给出，没变化的部分用 `[]`。 |
| `session` | `session.updated` | `session`、`revision`：一起替换自身摘要与配置版本，不携带成员、队列或执行详情。 |
| `session` | `members.updated` | `members`：完整的同根其余可见成员摘要，替换成员集合。 |
| `session` | `queue.updated` | `queue`：完整的新首窗、总数、暂停状态和翻页版本；旧版本附加页失效。 |
| `session` | `tasks.updated` | `tasks`：完整可见任务摘要，替换任务集合，不含日志。 |
| `session` | `execution.updated` | `execution_id`、`retry`：一起替换当前执行身份与实时重试；没有活动执行时两者都是 `null`。自身的运行阶段仍由 `session.status` 提供。 |
| `session` | `tail.updated` | `closed`：替换快照里的 `tail_closed`；没有新 Item 也能改变封口。不带确认头、不触发回查。 |

- 状态报文直接带值；**批次里没出现的事件不修改对应状态**。完整集合的 `[]` 表示清空，`retry: null` 表示清除提示。整块替换是数据语义，不要求重建列表节点。
- Item 事件中，`started` 建立临时基线，`progress` 发该类型的有界进度，`added` 加入已落库的 Item，`ended` 用已落库的最终值收尾。没有对应行为就没有对应事件。正文 Item 首次发布后 `id`、`position`、`kind` 不变；已确认项不可修改。增量需要该 watch 的同类型临时基线（可来自快照），没有基线不能猜。顶层 `*.ended` 携带完整公开投影，可以替换临时基线，也能直接入列。
- 正常路径没有独立的确认或撤回事件。只发布能收尾的实质内容，不造空消息、空思考或未成形的工具占位；已发布的 Item 用自己的结束事件结算。认领用 `message.added`、`queue.updated` 同批；自身摘要、执行状态或尾部封口若也改变，就同批发各自报文。撤回未认领输入不产生正文事件。
- **确认头由 Item 推导。** 快照的 `history_head` 是观察切点的最后一个已确认公开位置。切点之后，每个新确认的公开 Item 都必须通过 `added`／顶层 `ended` 交付一次，按位置严格递增；在较早已发布的临时位置结算前，不得提交或发布更晚的公开位置。允许永久空洞，不允许事后回填。批次缺失或交付失败就重开 watch。临时项、队列、私有标记和 `tail.updated` 不推进头；迟到历史响应既不推进实时头，也不覆盖临时基线。
- `watch.closed` 是独立的控制通知；批次 `seq` 只在一个 watch 内连续，不是历史位置。

### 3.2 每类 Item 怎么发

| 内容 | 事件 | 载荷与时机 |
| --- | --- | --- |
| `message` | `message.started`、`message.updated` | `started` 首次发流式助手消息的临时基线；新增内容槽、图片、截断或其他结构变化时，`updated` 整条替换临时基线。只入队的用户、渠道或协作输入不发这两种事件。 |
| `message` | `message.delta` | 只作用于 `open_text` 声明的槽。`index` 是 `content` 下标；`from_bytes` 等于当前槽的 UTF-8 字节数。继续生成但槽结构变化（含提前关槽或因预算截断）用 `message.updated` 给完整新基线；顶层 `message.ended` 直接关全部槽。偏移错误、无基线或追加到已关闭槽时重开 watch。 |
| `message` | `message.added`、`message.ended` | 认领输入与非流式正文直接用 `added`。流式正文用 `ended` 发已落库最终值，并关闭余下槽；保留的半截正文带 `incomplete: true`。 |
| `reasoning`（Thinking） | `reasoning.started`、`reasoning.progress`、`reasoning.ended` | 开始发 `phase: 'running'`；进度只替换 `preview` 和耗时，不推思考 token。`ended` 携带已落库的 `finished` 或 `incomplete` Item。 |
| `tool` | `tool.started`、`tool.progress`、`tool.ended` | 只为已成形的调用发 `started`；带名称、调用 ID 和 `preparing / running`。进度只更新阶段、简介、资源和等待状态；`ended` 发已落库终态 `finished / failed / cancelled`。参数和结果只走详情。结果未知须明确标示，不自动重跑；工具结束不封口整个工具组。 |
| `context` | `context.added` | 可见上下文更新落库后发一次短文本；不存在临时项、增量或结束事件。不推内部模型上下文。下一条更新是新 Item。 |
| `summary`（上下文压缩） | `summary.started`、`summary.progress`、`summary.ended` | 开始带 `running`；有简介变化才发 `progress`。`ended` 发已落库终态 `finished / failed / cancelled`，不发压缩全文、覆盖范围或错误详情。 |
| `error` | `error.added` | 执行最终失败或无法恢复的中断落库后直接入列。主动停止、重试期间或重试成功不产生此 Item。工具或压缩本身的错误留在对应 Item；只有导致整次执行失败才记执行级错误。 |

顶层 `*.ended` 直接携带已确认结果，提交未完成不提前发；结束不等于成功。**整个会话执行结束**用 `execution.updated` 清除活动身份和重试，通过 `session.updated` 更新自身摘要，封口有变化时再用 `tail.updated`；与本次落库的 Item 事件同批。

### 3.3 自动重试和最终结果

- **重试中：** Runtime 可有限、可取消地重试可恢复的请求，保留原执行和原输入，从有效上下文继续，不重放结果未知的工具。`execution.updated` 带原 `execution_id` 和新的 `retry`，用上一次已脱敏的错误解释为何在重试；再失败且还可继续时替换为下一次尝试和最新原因。重连到仍存活的 Runtime 时，快照携带当前值。重试状态、次数和中间错误不写 SQLite、不进入历史或 `catalog`。不另开订阅或手动重试入口。
- **恢复成功：** 后端确认失败的步骤已经恢复，发 `execution.updated`，保留 `execution_id` 并给出 `retry: null`。不持久化前几次的错误、重试过程或恢复成功提示。后续工具和正文仍按普通事件推送；这不代表整次执行结束，队列不会因为清掉 `retry` 就提前消费。
- **最终失败：** 不可重试或用尽预算而使执行失败时，保存一条 `error`，内容取最终原因（可与重试时不同）。它与此前未结算的输出、确认头以及执行收尾同事务提交，再同批推 `error.added`、清除活动状态的 `execution.updated` 和适用的 `tail.updated`。无正文也能记错误，不造空消息。正常的模型输出长度限制不自动算执行失败；连接提前结束且耗尽安全重试才按中断失败处理。公开错误用类型化原因映射短文案，不直接发送原始 Provider 错误；子 Agent 完成报告的模型投影也不能转发原始错误。发送、翻页或详情等 RPC 自身错误仍返回 JSON-RPC `error`，不入历史。
- **主动停止或重启：** 停止时取消等待或当前尝试，持久保存 `cancelled` 收尾并清除 `retry`，不写 `error`，不为停止额外插一行。进程重启不恢复临时输出和重试；对仍有活动身份的执行，按真实中断原因收尾并保存相应的 `error`，不复原崩溃前的临时错误。能提交的半截输出按原 ID 结算，新输出用新 ID。

### 3.4 断线恢复

**重连。** 重开 watch 取新的完整状态、活动基线和确认头；不重放 token 或状态事件。队列翻页只在快照中的 `queue.version` 仍匹配时有效；目录与详情各自用自己的新快照对账。从旧窗口最后已覆盖的**确认位置** `after` 补到新快照的 `history_head`，没有旧确认位置时读取新的历史首屏。已覆盖前缀和新活动尾部之间未补齐，不合组。旧临时项若不在新基线，不能继续当活动项；若历史补页里确认了同 ID 则合并，否则丢弃旧代次的临时基线；这不是删除历史。重试提示以新快照的 `retry` 为准，不把提示补写成历史。旧分支或旧观察代次的回包不安装。重复批次忽略，序号缺口或文字基底错误重开。过载、删除、失权或服务端丢失可用基线时关闭受影响 watch，仍连接时发 `watch.closed`；不静默跳批，不关闭无关 watch。

### 3.5 示例：认领、流式正文与各类收尾

队列中的 `I1` 已持久入队但不带 `position`。以下认领批次以同一 ID 把它移入正文；此例 `I1` 是队列中唯一一项，阶段与尾部状态也一并更新：

```json
{
  "jsonrpc": "2.0", "method": "watch.events",
  "params": {
    "watch_id": "W1", "seq": "1",
    "events": [
      {
        "type": "message.added",
        "item": {
          "id": "I1", "position": "1", "break_before": true, "kind": "message",
          "source": {"kind": "user"},
          "content": [{"kind": "text", "text": "检查 README", "truncated": false}],
          "submission": {
            "original_branch_id": "b1", "original_mode": "followup", "queue_order": "1",
            "created_at": "2026-12-07T00:00:00Z"
          },
          "reply_to": null
        }
      },
      {
        "type": "queue.updated",
        "queue": {"paused": false, "total": 0, "version": "2", "next": null, "entries": []}
      },
      {
        "type": "session.updated", "revision": "1",
        "session": {
          "id": "B", "project_id": "P", "parent_id": "A", "root_id": "R", "selected_branch_id": "b1",
          "name": "检查器", "title": null, "model": "example/model", "archived": false,
          "created_at": "2026-12-07T00:00:00Z", "updated_at": "2026-12-07T00:00:01Z",
          "usage": {"input_tokens": 0, "output_tokens": 0, "generation_ms": 0},
          "queued": 0, "child_count": 0, "current_step": null, "last_result": null, "status": "running",
          "active_started_at": "2026-12-07T00:00:01Z"
        }
      },
      {"type": "execution.updated", "execution_id": "E1", "retry": null},
      {"type": "tail.updated", "closed": false}
    ]
  }
}
```

稍后 `I5` 的文字槽 0 以「已」（3 字节）开始，下一批追加，再用顶层结束事件关槽并确认它，但执行仍在继续。两条通知分别发送：

```json
[
  {
    "jsonrpc": "2.0", "method": "watch.events",
    "params": {
      "watch_id": "W1", "seq": "11",
      "events": [
        {
          "type": "message.started",
          "item": {
            "id": "I5", "position": "5",
            "open_text": [0],
            "kind": "message",
            "source": {"kind": "assistant"},
            "content": [{"kind": "text", "text": "已", "truncated": false}],
            "submission": null, "reply_to": null
          }
        }
      ]
    }
  },
  {
    "jsonrpc": "2.0", "method": "watch.events",
    "params": {
      "watch_id": "W1", "seq": "12",
      "events": [
        {"type": "message.delta", "item_id": "I5", "index": 0, "from_bytes": 3, "delta": "完成检查。"},
        {
          "type": "message.ended",
          "item": {
            "id": "I5", "position": "5", "kind": "message",
            "source": {"kind": "assistant"},
            "content": [{"kind": "text", "text": "已完成检查。", "truncated": false}],
            "submission": null, "reply_to": null
          }
        }
      ]
    }
  }
]
```

此时 `session/history(..., through: '5')` 在同一预览预算下已经读得到同值 I5。若其他历史读取先拿到确认值，前端仍保留实时拼接基底直到对应确认批次，不能在确认值上再追加一次。

以下仅展示各独立场景的事件数组，线上仍由 `watch.events` 携带 `watch_id` 和 `seq`。工具结束直接发确认值，Thinking 也以已落库的最终简介收尾。压缩成功也只推简介，正文在详情中。

```json
{
  "tool": [
    [
      {
        "type": "tool.started",
        "item": {
          "id": "I6", "position": "6", "kind": "tool", "call_id": "C6", "name": "read", "phase": "preparing",
          "preview": "准备读取 README", "resource": null, "waiting_for_agent": false
        }
      }
    ],
    [
      {
        "type": "tool.progress", "item_id": "I6", "phase": "running", "preview": "读取 README",
        "resource": null, "waiting_for_agent": false
      }
    ],
    [
      {
        "type": "tool.ended",
        "item": {
          "id": "I6", "position": "6", "kind": "tool", "call_id": "C6", "name": "read", "phase": "finished",
          "preview": "已读取 README", "resource": null, "waiting_for_agent": false
        }
      }
    ]
  ],
  "reasoning": [
    [
      {
        "type": "reasoning.started",
        "item": {
          "id": "I7", "position": "7", "kind": "reasoning", "preview": "核对结果", "elapsed_seconds": 1,
          "phase": "running"
        }
      }
    ],
    [{"type": "reasoning.progress", "item_id": "I7", "preview": "检查引用", "elapsed_seconds": 2}],
    [
      {
        "type": "reasoning.ended",
        "item": {
          "id": "I7", "position": "7", "kind": "reasoning", "preview": "检查引用", "elapsed_seconds": 2,
          "phase": "finished"
        }
      }
    ]
  ],
  "context": [[{"type": "context.added", "item": {"id": "I8", "position": "8", "kind": "context", "text": "工作目录已更新"}}]],
  "summary": [
    [
      {
        "type": "summary.started",
        "item": {"id": "I9", "position": "9", "kind": "summary", "phase": "running", "preview": "正在压缩上下文"}
      }
    ],
    [{"type": "summary.progress", "item_id": "I9", "preview": "正在整理已完成的步骤"}],
    [
      {
        "type": "summary.ended",
        "item": {"id": "I9", "position": "9", "kind": "summary", "phase": "finished", "preview": "上下文已压缩"}
      }
    ]
  ]
}
```

展开 I9 时，`session/itemDetail` 只补内容（示例）：

```json
{ "item_id": "I9", "kind": "summary", "result": {
  "text": "已核对 README；下一步验证配置。",
  "covered": { "session_id": "B", "branch_id": "b1", "through": "8" }
} }
```

### 3.6 示例：重试中、成功与最终失败

下列 JSON 仅展示各批次的 `events`。`retrying` 批次开始第 2 次尝试；之后是两个互斥的结局。成功分支仍在执行 `E1`，略去普通输出；失败分支以 `idle` 收尾，队列没变就不发 `queue.updated`。最终错误可以与之前的临时错误不同。

```json
{
  "retrying": [
    {
      "type": "execution.updated", "execution_id": "E1",
      "retry": {"attempt": 2, "max_attempts": 2, "error": {"code": "timeout", "message": "模型请求超时"}}
    }
  ],
  "success": [{"type": "execution.updated", "execution_id": "E1", "retry": null}],
  "failure": [
    {
      "type": "error.added",
      "item": {
        "id": "I10", "position": "10", "kind": "error", "code": "provider_unavailable",
        "message": "模型服务暂不可用"
      }
    },
    {"type": "execution.updated", "execution_id": null, "retry": null},
    {
      "type": "session.updated", "revision": "1",
      "session": {
        "id": "B", "project_id": "P", "parent_id": "A", "root_id": "R", "selected_branch_id": "b1",
        "name": "检查器", "title": null, "model": "example/model", "archived": false,
        "created_at": "2026-12-07T00:00:00Z", "updated_at": "2026-12-07T00:00:10Z",
        "usage": {"input_tokens": 320, "output_tokens": 16, "generation_ms": 280},
        "queued": 0, "child_count": 0, "current_step": null,
        "last_result": {"kind": "failed", "text": "模型服务暂不可用", "truncated": false},
        "status": "idle", "active_started_at": null
      }
    },
    {"type": "tail.updated", "closed": true}
  ]
}
```

### 3.7 示例：目录、协作成员和任务各自更新

另一个场景：当前详情打开根会话 `R`，`A` 是其唯一可见成员。`A` 开始运行时，目录更新该行，详情替换成员集合。以下两条通知分别发送，`W0` 是目录、`W2` 是详情；详情批次里的任务更新是独立报文，不携带 `A` 的正文或队列。

```json
[
  { "jsonrpc": "2.0", "method": "watch.events", "params": { "watch_id": "W0", "seq": "3", "events": [
    { "type": "sessions.updated", "removed": [], "sessions": [
      { "id": "A", "project_id": "P", "parent_id": "R", "root_id": "R", "selected_branch_id": "a1",
        "name": "检查器", "title": null, "model": "example/model", "archived": false,
        "created_at": "2026-12-07T00:00:00Z", "updated_at": "2026-12-07T00:00:02Z",
        "usage": { "input_tokens": 0, "output_tokens": 0, "generation_ms": 0 },
        "queued": 0, "child_count": 0, "current_step": null, "last_result": null,
        "status": "running", "active_started_at": "2026-12-07T00:00:02Z" }
    ] }
  ] } },
  { "jsonrpc": "2.0", "method": "watch.events", "params": { "watch_id": "W2", "seq": "1", "events": [
    { "type": "members.updated", "members": [
      { "id": "A", "project_id": "P", "parent_id": "R", "root_id": "R", "selected_branch_id": "a1",
        "name": "检查器", "title": null, "model": "example/model", "archived": false,
        "created_at": "2026-12-07T00:00:00Z", "updated_at": "2026-12-07T00:00:02Z",
        "usage": { "input_tokens": 0, "output_tokens": 0, "generation_ms": 0 },
        "queued": 0, "child_count": 0, "current_step": null, "last_result": null,
        "status": "running", "active_started_at": "2026-12-07T00:00:02Z" }
    ] },
    { "type": "tasks.updated", "tasks": [{ "id": "T1", "title": "检查构建", "phase": "running" }] }
  ] } }
]
```

项目列表变化只发 `projects.updated`，例如 `{ "type": "projects.updated", "projects": [{ "id": "P", "directory": "/work/ash", "name": "Ash", "archived": false }] }`。归档或权限变化导致目录行不再可见，只需在 `sessions.updated.removed` 列出其 ID；当前详情是否还能订阅，由该 watch 的权限与目标单独判定。

## 4. 前端保留什么

| 保留 | 首版规则 |
| --- | --- |
| 用户气泡、来源、正文、思考、工具、压缩摘要 | 照旧渲染；内容节点按 Item ID，范围按分支管理。正文更新只通知对应节点，不让协作树或看板重建正文。 |
| 执行过程运行中默认展开，结束收起；工具组默认折叠 | 前端只在已读连续范围内聚合。同组最后一条工具即使已完成也继续作标题，**封口才显示统计**。独立输入、非空正文、明确 `break_before`、执行级 `error` 或已知真实尾部的 `tail_closed` 才能封口；页尾、工具完成、落库或临时重试提示不能。新执行只有首项入列才建立新尾部。 |
| 重试和失败提示 | `retry` 有值就在当前输出下显示「请求超时 · 正在重试（第 2/3 次）」；没输出时接在对应输入或执行过程后，不造气泡。重试输出用新 ID 接在后面，不重建旧正文。成功清掉提示，不生成历史卡片；最终失败同批换成 `error`，主动停止只更新最新执行状态（「已停止」），历史不插行。历史提示按位置渲染，不算进工具统计，不用 `last_result` 给旧消息补造结果。 |
| 历史与过程按需加载、工具大组窗口化 | 一个 Item 分页入口；折叠只控制渲染，不承诺成员预览从未下载。未读全标「已加载」，文件仅在已有预览能证明成功编辑时计数或显示未知。不为计数拉完整工具详情，不承诺未读范围的精确统计。 |
| 文字复制、展开、跟随、草稿、焦点和选区 | 保留现有操作与锚点。前翻和断线补齐只重算相接范围。复制不从最后加载的一页猜目标。 |
| 消息与状态独立更新 | 前端按 `type` 分派，同一批应用完再渲染。只变队列、成员或任务时不重建正文，不为状态事件回查，目录和详情不互相覆盖。 |
| 切换会话／打开子 Agent | 只换 `session` 订阅；`catalog` 保持。迟到的正文和详情按会话与观察代次丢弃，同根协作树保留折叠状态。不是在本会话里切分支。 |

## 5. 写入 RPC 与协议切换

| 普通 RPC | 参数 → 结果 / 规则 |
| --- | --- |
| `session/start` | `{session_id, project_id, model, input_item_id, input}` → `{session_id, branch_id, input_item_id}`；原子创建会话、初始分支及首个 Followup |
| `session/send` | `{branch_id, input_item_id, input, in_reply_to?, mode}` → `null`；只确认持久入队。`input` 沿用 `{content:[text 或 image]}`，`mode` 显式为 `followup / steer / inject`。 |
| `session/promote` | `{branch_id, input_item_id, execution_id}` → `null`；只提升未消费的 Followup，原始提交模式不变 |
| `session/withdraw`／`session/cancelInput` | `{session_id, input_item_id}` → `null`；前者仅撤回未领取且未预留项，后者取消当前持有该输入的执行 |
| `session/cancel` | `{session_id, execution_id}` → `null`；只取消精确匹配的当前执行 |
| `session/stop`／`session/resume` | `{root_id}` → `null`；仍以根管理调度及收尾，不消费非当前分支队列，退订不影响执行 |
| `session/compact` | `{session_id, expected_revision}` → `null`；保留压缩操作，进度和结果通过普通 `summary` Item 投影 |
| `session/copy`（整会话复制） | `{source_session_id, session_id}` → `null`；保留独立复制能力，不提供源会话内分叉。复制源会话所属的分支与内容（含隐藏分支、游离内容和排队／撤回输入），不改变其可见性；重映射内部 ID、截点和选中分支，保留外部来源。清除 Provider 续接数据，不复制 Goal、子会话或运行授权，复制来的队列不自动启动。源会话运行时仍拒绝；复制范围与幂等性用旧行为夹具对照。 |
| `session/copyTarget`（文字复制） | `{session_id, branch_id, anchor_item_id}` → `{item_id, index}` 或 `null`；取当前分支已完成输出的最后助手 Text（不含 `incomplete`），之后即使还有工具或图片也不改目标，遇最后 Text 空白不往前回退。已在本地拿到完整槽就直接复制；截断才用 `session/itemDetail` 补对应槽。 |

发送回执与推送不保证谁先到。前端只从 `session` 安装队列／正文，不凭回执插行。同一 `input_item_id` 及原分支、模式、来源和请求内容（含回复引用）完全相同才返回原结果；不同内容或目标是 `Conflict`；结果不明返回 `OutcomeUnknown`，保留原请求身份核对，不换 ID 重发。来源由可信入口赋予，客户端不能假冒协作、定时等宿主来源。

**版本与旧接口。** JSON-RPC `initialize` 严格核对新版本；当前实现是 [RPC 22](../crates/ash-web/src/rpc.rs#L30)，提案不先占用版本号。替换旧 `subscription/subscribe`／`unsubscribe` 及会话失效事件（`items_changed`、`queue_changed`、`turn_changed`、`timeline_changed` 等），删除 `session/itemOverviews`、`session/timeline`、`session/groupItems`、`session/collaboration` 和旧 Turn Debug 三个 RPC（`session/debugTurns`、`session/debugItems`、`session/debugItemDetail`）。首版当前分支正文诊断复用普通读取；隐藏分支与游离内容由离线验证，不能用扁平 Item 反造 Turn 调试数据。`session/queue` 只留按需翻页，不是收队列变化的入口。项目导航的变更随 `catalog`；项目配置、资源和 Bot 普通 RPC 不改，不开第三种订阅。

标准参数错误仍用 JSON-RPC 错误，业务错误用 `error.data.kind`。读超限返回 `PayloadTooLarge`／`ItemTooLarge`，不得装成空结果；订阅出站背压溢出明确关闭该 watch。授权撤回与会话删除也关闭相应 watch；仅从目录移出不能当作删除。保留现有帧上限和有界队列，不增加重放日志、通用 ACK 或 JSON Patch。

## 6. 后端 SQLite 存储

### 6.1 表、归属与索引

下表列出新模型和旧表的改动，不是迁移脚本。**每条已入列的 Item 直接存所属分支和位置；分支只记固定的祖先截点。** 不另建 `timeline` 表，不给 Item 加 `parent_id`，不复制共享前缀的正文或引用行。

| 表 | 关键字段与约束 |
| --- | --- |
| `sessions`（保留） | 继续存身份、协作关系、选中分支、配置修订、调度资格及会话用量汇总。增加可空的活动执行字段 `execution_id, execution_branch_id, started_at, consumed_through` 和最近结果；活动分支必须属于该会话。无 `runs` 表，活动执行不是 Item 的外键。 |
| `branches`（保留） | `id, session_id, parent_branch_id?, fork_position?`；子分支只继承父分支截至 `fork_position` 的固定前缀，含截点；无父分支时两字段都为空，有父分支时 `0` 表示空前缀。父分支必须属同一会话且无环。保留各分支的 `next_position, history_head, next_queue, queue_version, provider_floor?`。`history_head` 是可见历史中最后一个已确认的公开 Item 位置，可以来自祖先或为空；不是分叉点、最后预留位置或 provider 游标。 |
| `items` | `id` 主键，`session_id, branch_id, position?, kind, visibility, body, preview?, provider?, usage?`。`branch_id` 是实际写入该 Item 的分支，必须属于同一会话；`UNIQUE(branch_id,position)`。待认领或已撤回输入没有正文位置，认领才给原行赋位置。`body` 是权威内容；公开 Item 的 `preview` 是同事务生成的有界公开投影，历史、实时确认和队列都用它。私有 Item 可保存模型所需的上下文或预算事实，不出现在公开历史。确认内容和位置不可变；`error` 作为公开 Item 存在同表，不新增错误、重试或提示卡表；无 `turn_id` 或必填执行身份。保留 `UNIQUE(id,session_id)` 供同会话约束。 |
| `branch_marks`（私有） | `(branch_id, position)` 主键，只存没有 Item 的精确截点或收尾事实，如空轮尾、消费截点和复制定位。与同分支的 Item 共用位置分配器，不重号；不是 Item 引用表，不拥有 Item，也不公开为 Item 类型。 |
| `queue` | `(branch_id, queue_order)` 主键，含 `session_id, item_id, mode, promoted_for?`；同一输入只能有一条待执行记录。原分支、模式、序号及提交身份保留在输入记录，提升不改原始数据。撤回留下原身份及撤回事实，不把它放进历史。认领预留由 Runtime 持有；预留、撤回、认领在同会话写入顺序上互斥。 |
| `item_images` 等附件 | 保留 `(item_id, content_index)` 或既有资源键；图片索引为原内容数组下标。一个新 Item 的附件和正文同事务提交；历史不读 BLOB。附件生命周期跟内容和仍有效的引用，不跟某一分支的目录行。 |
| 提交及协作账本（保留） | `session_starts`、删除墓碑、`host_operations`、`agent_creations`、渠道和 Bot 投递账本继续各自负责幂等和可追溯性。引用改用 Item、精确切片或调用来源；不统一成新的通用事件表。输入消费的证据与发送回执分开。 |

- **分支历史 = 父分支的固定前缀 + 本分支追加的后缀。** A 直接存 `I1(1), I2(2)`；B 从 A 的 `1` 分叉，只存 `I3(2)`，读 B 得到 `I1, I3`。继承项保留原 ID 和位置，不必属于请求分支本身。父分支之后追加不进入 B。本分支写入的位置大于自己的分叉点；位置用正的 SQLite `INTEGER`，协议用十进制字符串。位置公开前先持久推进 `next_position`；崩溃留下的空洞不复用。
- 保留 `sessions(project_id,id)`、`sessions(root_id,id)` 等索引。普通历史直接走 `items(branch_id,position)`，可加公开且 `position IS NOT NULL` 的部分索引。只有继承分支要解析祖先前缀；同一个 Store 解析结果也用于详情、历史引用与模型上下文的可见性。按 Item ID 读取详情时不能只校验所属分支等于请求分支。目录、队列和历史都不加载完整工具结果。
- 私有标记沿相同的分支截点继承；`break_before` 从当前可见路径的分界投影，复制按可见的收尾标记定位。`tail_closed` 取实际尾部的分界和活动项，不由分页结束推断。对外协议不增加 Item 的内部归属字段，`branch_id` 仍是请求范围。

历史向前翻页时，在同一读事务内校验请求目标和游标。普通分支只有一个范围；继承分支沿父链拆成互不重叠的范围，每往父级把上界收紧到当前分叉点与已有上界的较小值。由近到远读取这些范围，达到整页预算即停，最后按位置升序回传。单个范围的查询形状如下，`lower` 是排他下界，`upper` 是处理 `before` 和 `through` 后的包含上界：

```sql
SELECT position, id, preview, usage
FROM items
WHERE branch_id = :owner_branch_id AND visibility = 'public'
  AND position > :lower AND position <= :upper
ORDER BY position DESC
LIMIT :remaining_plus_one;
```

向后补齐用同一组范围，以 `after` 收紧下界，从远到近按位置升序读。条数和字节预算对**整页**生效，不能跳过中间的 Item。分界可从同次读中的标记投影；`itemDetail` 才按目标读权威 `body` 或当前执行的活动值。二者都不是订阅租约。

### 6.2 写事务与发布次序

| 操作 | 提交边界 |
| --- | --- |
| **入队** | 确认原请求身份及权限后，保存 Item、附件和提交身份，分配队列序号、插入队列、推进队列版本，在同一次事务落库。`session/start` 还原子保存会话、初始分支和首发回执。成功后才能回 ACK、发布新队列；不要求两者先后固定。 |
| **认领** | 在执行允许的输入边界，重验当前分支、预留、执行身份及停止屏障；同一事务移除队列项、给**原 Item**赋正文位置并更新版本、历史头和适用的控制进度。准备失败不消费；已入列不等于模型已消费，消费进度单独按持久 `consumed_through` 更新。不要把内存通知当消费证明。 |
| **活动输出** | 预留位置后只在 Runtime 维护临时 Item、文字槽和详情；token 合并后推送，不写 SQLite。已有更早的临时位置未结算时，先结算它们，再提交后项，保证历史固定前缀不会事后插入。 |
| **自动重试** | 次数、退避进度和中间错误只留在 Runtime，并经当前 `session` 投影；不写入 `items`、`sessions` 或 `branch_marks`。已展示的半截输出能提交时以 `incomplete` 结算，结算与显示重试同批；不把临时错误一起保存。 |
| **确认或收尾** | 校验 `execution_id` 后，同一事务写权威内容、有界投影、附件及 Item 的分支与位置，推进 `history_head`，同时更新本批对应的 provider／预算事实与控制进度。整次执行收尾时，同事务保存适用的 `error`、私有关闭标记与必须配套的业务回执，再清理活动身份。成功、主动停止都不写 `error`；停止无新公开 Item 时确认头不变。仅在提交成功后发结束事件、`error.added` 和适用的 `tail.updated`；同批清除实时重试状态。 |

`ash-app` 负责**同一个观察切点**：Store 提交结果和 Runtime 的临时变化按同一写入顺序进入发布路径；开 watch 时在这一顺序上注册并取状态（含活跃重试）、临时基线和已确认头。已经计入头部的 Item 不再列为临时，切点必须涵盖已提交但尚未发布的结果，以及渠道、定时任务等直接写入；不能在旧 Runtime 基线和新 SQLite 结果之间取快照。已提交的入列和收尾事件总带完整公开 Item，不依赖临时基线。网络编码和发送不持有数据库事务。提交结果不明不发假确认；无法维持切点就关闭该 watch，客户端重新读取持久事实。不加持久 outbox 或重放表。

**发布范围和批次。** 目录变化生成 `projects.updated` 或 `sessions.updated`；同根协作、队列、任务、执行状态、尾部封口分别生成各自的详情事件。它们共用发布路径，但不把这些事实再拼成一个通用补丁。认领、收尾等不可拆分的变化按同一次提交或状态转换形成一个详情批次；即使它们由不同模块产生，也不能各自提前通知。只改变目录投影时不推进详情的 `seq`。

### 6.3 续跑、预算与重启

- `provider_floor`、内部 Summary／reset 和 Item 上的 provider 数据仍是私有事实，按分支、精确截点与 provider 路由验证可用性。请求结束的预算校准保留自己原有的请求身份和前缀指纹；不能用 `history_head` 或用量汇总代替。迁移不能证明原续接有效时，保留事实但不复用该续接；预算按现有完整估算路径处理，不重签指纹。
- 启动校验 schema 后、允许调度前，清理崩溃遗留的活动身份并按实际中断结果收尾，保留最后已知的消费截点、已提交内容和未认领队列。进程内预留、未落库文本、自动重试、订阅和旧调度授权不恢复。不因中断自动重跑工具、任务、已认领输入，也不把不确定的外部副作用标为完成。关闭服务器后不保留 token 重放能力。
- 任务摘要仍从已有任务所有者读取，进程句柄和日志不塞进 SQLite 会话表；需要持久化的渠道、调度及运行回执留在既有业务表。会话汇总用量保留；Item 用量不是完整计费账本。

## 7. 迁移与验收

1. **离线转换。** 当前迁移基线是 [schema 47](../crates/ash-migrate/src/lib.rs#L62)。沿旧 Turn 父链逐边兑现包含端点的 `ThroughItem` 与 `EndOfTurn`，先恢复每个分支的精确路径，再确定父分支、固定截点及本分支后缀；不按 `turn.branch_id` 或时间展平。保留原 `selected_branch_id`，包含所有隐藏分支。空轮尾和私有截点转标记，不造消息。旧的游离历史保留内容与可重建的来源，在迁移和诊断中可核对，不混入当前分支。引用的旧切片用同一位置映射转成精确范围。**实施门槛：** 用旧库夹具验证每条旧路径都能无损表示成「固定前缀 + 本分支后缀」。若遇到合法旧路径不能表达，先停下评审存储设计，不猜截点、不替换源库，也不在运行时双读。
2. **核对难迁的事实。** 比较旧版与新版逐分支的有序公开 Item、完整模型上下文、provider floor、预算校准与消费截点，不能把未知消费当成功。原始队列顺序、模式、撤回状态、幂等回执和墓碑保留；附件按原索引逐字节比对。Goal 的证据、清空后的 revision、来源与旧授权分开处理，不恢复续跑授权。调用来源可以指向从未落盘的工具 Item：保留其来源身份，不补造 Item、不加要求其存在的外键。入队回执不升级成已消费证据。无法等价转换的持久引用让迁移失败，不按邻项猜。
3. **同批切换。** `ash-core` 定义类型，`ash-app` 的 Store 和 Runtime 管顺序、写入与恢复，同一投影供 `ash-web` 的历史与实时使用。Web/CLI 等现有调用方同时换协议；首版 Web Debug 不提供旧分支选择，迁移验证由离线夹具逐分支读取。删除 `turns` 和旧读取路径，不双读双写。按[离线规则](../AGENTS.md#数据库版本与离线迁移)递增并注册版本；停服、预检、保留源库备份、校验新库后才替换。拒绝旧客户端及不匹配的 schema，不在真实库试跑。

| 验收场景 | 通过条件 |
| --- | --- |
| 认领、取消与队列翻页竞态 | `message.added` 与 `queue.updated` 同批，确认头随新增 Item 推进；任意可见帧里原 ID 不同时在队列和正文；旧版本页不能把已消费项加回。取消同批结算已发布的输出和执行状态，无新公开 Item 时头不变。 |
| 长执行插话；提交重试；Stop 后还有迟到结果 | 同 ID、来源不变；不漏不重；迟到写入被拒绝；执行未结束也能重读确认前缀。 |
| 快照与认领／收尾／直接写入竞争 | 每个提交只由快照切点内或后续批次一路负责；快照响应先于首批。不跨 watch 共享 `seq`，单 watch 超限不关闭其他 watch。 |
| 并行工具反序完成与插话认领 | 不串行工具执行，但公开确认不能越过较早已发布的未结算位置；固定 `through` 的历史前缀不变。稀疏位置及大于 JS 安全整数的位置按数值比较。 |
| 首屏历史慢于新确认；分页切中工具组；断线在同一回复中 | 同一切点前后无漏项或重复；旧历史不能覆盖新状态，不跨缺口合组、不提前封口。 |
| 提交失败或结果不明，随后重连 | 无假确认；同 ID 重试不重排队；仅已存内容进入历史。 |
| 工具／思考／压缩摘要与复制 | 三类只推简介和必要状态；详情回包不覆盖 Item。复制取正确的最后 Text，只在该槽截断时补全文。 |
| 六类 Item 的实时收尾 | 正文能按 UTF-8 偏移拼装，结束事件与历史投影一致；半截输出只以 `incomplete`（消息标志或思考阶段）保留；无独立确认或撤回事件。 |
| 自动重试成功／多次失败后耗尽 | 活跃重连看到当前次数和上一次原因。成功只清提示，历史没有中间错误或成功提示；耗尽只保存一条最终失败，原因用最终错误而非上一次，清状态和推进确认头同批。 |
| 重试期间主动停止／崩溃 | 停止不显示成最终失败；重启不恢复内存重试、不重放工具，不把临时错误误当作最终原因。 |
| 隐藏分支有历史与待执行输入 | 当前分支仍是迁移前的选中分支；普通界面只显示该分支。指定旧分支的新读写明确失败，恢复调度也不消费其队列。 |
| 子 Agent 树、看板与后台任务变化 | 单个 `session` 快照建立实时尾部和右侧树，另查历史首屏；`members.updated`、`tasks.updated` 直接更新各自集合；目录只按 `sessions.updated` 更新摘要，不回查、不接收他会话正文。同根切换不重订目录；这些更新不重建正文，不丢焦点、选区或草稿。 |
| 协作、Goal、Bot 与 CLI | 已认领不能冒充已消费；保留原调用来源、精确跨度和回执。CLI 的 stdout 有序完整不重复，终态存在时命令退出行为正确。 |
| 旧版夹具、迁移失败、重启 | 每个旧分支的可见序列与精确前缀逐项一致；源库仍可恢复；重启不重放副作用。 |

## 8. 后续如何开放分支

| 顺序 | 新增能力 | 对现有流的影响 |
| --- | --- | --- |
| 1 | **查看旧分支**：开放分支列表和明确的只读历史，发送区不可用；不改变服务端选中分支。 | 复用按分支的 `session/history` 和详情，不开该旧分支的实时流。原分支仍可执行。 |
| 2 | **在此分支继续**：恢复 `branch/select`；执行收尾后用户显式确认。服务端在同一事务校验空闲、目标与版本，再更新选中分支。 | 切换成功后以目标 `branch_id` 打开新快照，丢弃旧观察结果；不把旧 watch 改绑到新分支，不迁移队列／草稿，也不自动启动。 |
| 3 | **从这里开启新会话**：在已确认截点创建独立会话，原会话不动。需要保留重试时，可做明确的「在新会话中重试」，按保存的来源定位输入。 | 两边分别订阅，无须迁移活动执行，不把会话分叉当成文件回滚。 |

**其他延后项。** 保留 `Session.usage` 汇总；可选 `item.usage` 一次模型请求最多归一个确定的可见输出，无输出不造占位、未知不补零。已加载 Item 只能汇总部分用量；暂不做实时用量或账本。任务管理、日志订阅／恢复、服务端组目录和未读范围精确汇总都不在首版。
