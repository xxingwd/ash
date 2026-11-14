# Bots 与消息通道

Bot 是一个使用协调 Profile 的普通根 Session：仍由同一 Runtime 排队、执行、取消，
仍使用直属子 Agent 完成项目工作。没有 BotRuntime、第二套 Agent 引擎、工单或外部队列。

当前每个 Bot 最多配置一个渠道，在 Local、QQ、微信 iLink、飞书中选择一种，并固定到一个
会话。创建后可以暂未配置；停用渠道仍占用该 Bot 的唯一绑定。需要多个渠道或会话时创建
不同 Bot，不在单个 Bot 内聚合多来源，也不自动跨渠道通知。

## 使用

1. 启动 Web，在已有项目下打开独立 **Bots** 入口，创建 Bot。
2. 选择内置 Profile 模板并保存实例配置：角色指令、本地/协作工具、Skills、MCP 和模型。
   模型可选择“跟随普通默认”或显式覆盖；跟随在后续执行准备时解析，活动执行不热替换。
   Profile 保存完整值，不是动态引用共享模板，修改同样在下一次执行生效。
3. 为 Bot 配置唯一渠道，设置精确的 conversation 和 sender 白名单；Local 是当前平台的
   本地消息来源，不要求外部平台账号。
4. 在 Bot 管理入口启用运行，打开会话可查看原有执行历史、队列和子 Agent 树。
   飞书、QQ、微信的凭证只填环境变量名称，实际密钥不入库、不返回浏览器。
5. 在投递列表检查结果。明确失败可重试；**结果未知**需要单独确认，可能重复送达。
   重试投递不会再执行 Agent 或工具。

通道传输宿主随 `ash web` 启动；非交互 `run` 不建立平台连接。Web 管理/API/RPC 是可信
本地控制面，不是公网认证服务。飞书需要公网 HTTPS 时，只代理指定的
`/channels/feishu/<channel-id>` 回调路径，不要暴露 `/api`、`/rpc` 或终端接口。

### 数据目录与升级

模型回归后当前 schema 为 **23**，协议仍 v12；schema 23 另保存程序协作接受身份，Bot 覆盖机制
仍来自 schema 22。schema 22 在 21 上增加 Bot 当前 `model_override`，旧 Bot 以当前实际
模型回填为显式覆盖，不从原始创建配置推断跟随；null 才表示新版显式选择的跟随。
`BotView.model_override` 与 `session.config.model` 分别表达配置意图和已解析实际模型；
通用会话切模型对 Bot 同时保存显式覆盖，不能被下一轮跟随悄悄覆盖。
普通与子默认唯一保存在 SQLite preferences，模型 YAML 只保存目录；子默认空时跟随普通默认，
Bot 跟随普通默认，不采用子默认。已有子 Agent 不随父或 Bot 切模型批量改变。
模型目录后来删掉覆盖引用时，执行准备沿用普通默认回退，但保留覆盖选择供管理页核对；新保存的
无效引用拒绝。跟随／覆盖的变更不改变渠道 request_id 和运行资格。

schema 21 曾在 web schema 20 上增加 Bot、渠道、入站去重和
出站投递表；项目顺序、Session、Message/Part、图片和 context 正文不改写。遵循仓库原有
约定，不自动升级数据库。新建独立数据目录最安全；已有库停止宿主后逐级预览、显式迁移：

```sh
python3 scripts/migrate-schema21.py --data-dir /path/to/data
python3 scripts/migrate-schema21.py --data-dir /path/to/data --apply
python3 scripts/migrate-schema22.py --data-dir /path/to/data
python3 scripts/migrate-schema22.py --data-dir /path/to/data --apply
python3 scripts/migrate-schema23.py --data-dir /path/to/data
python3 scripts/migrate-schema23.py --data-dir /path/to/data --apply
```

迁移使用原有离线锁、备份和事务检查；21 只添加 Bot 表，22 仅增加覆盖模式并保留旧实际选择，
不修改既有消息、Profile 或 context。更早版本仍需按 `18 → 19 → 20 → 21 → 22 → 23` 顺序升级。

Bot worktree 曾把另一套布局也标记为 schema 20：它已经包含 Bot 表，但没有 web schema 20
的 `projects.sort_order` 和统一 context 边界。该异构 schema 20 不会被运行时接受，也不会
被 `migrate-schema21.py` 当作 web schema 20 自动导入或救援；请保留在独立数据目录，或
人工核对后迁移。不要同时用两个宿主打开一个数据目录。

## 统一的 Profile

- `tools`：本地工具与协作工具名单；省略为全部，空列表为 none。
- `skills`：可发现、按需加载的 Skill 名单；不是启动时加载全部正文。
- `mcp_servers`：已有全局设置中启用的 MCP 服务名单；无需重复列出动态 MCP 叶子工具。
- `None`/省略继承默认范围；显式空列表不选择任何资源；引用不存在或全局禁用的资源在
  执行准备时报错，不偷偷扩大范围。刷新可撤销资源。

Markdown frontmatter 的 `tools` 兼容原有逗号字符串；JSON Profile 的 `tools` 使用数组。
新创建/解析或通过 Bot API 更新的 Profile 固定采用严格选择语义，服务端重新验证完整配置；
`strict_tools` 是持久格式标记，不是客户端可以切换的新配置选项。名单也限制 Collaboration adapter 和 Skill
动态启用的本地工具；Skill 不能越过这个选择上限。资源选择不修改全局设置。
旧持久 Profile 缺少该标记时保留旧语义，以免悄悄改变历史 Session 的能力；
要采用新规则，显式用新模板更新实例，而不是只替换内置文件。
这不是权限沙箱：可配置的工具仍以宿主进程权限执行。

内置 `bot` 只选 spawn/followup/send/list/interrupt 和 `bot_reply`，默认不选
`bash/edit/write/wait_agent`、Skills 或 MCP。派发任务显式使用 default/explore/review
执行 Profile；省略子任务 Profile 也固定为 default，不会因全局默认是 bot 而再派出协调者。
普通根/子角色的协作限制仍然有效，子 Agent 不能靠名单获取 spawn 权限。
多个 MCP 选择按 cwd 与完整实际配置共享连接，活动执行可共存；最后一个使用者释放后，
连接及其子进程随之回收，不永久缓存历史配置或凭证。

## 请求、委派与回复

可信通道来源独立于用户正文保存。模型看到带稳定 `request_id` 的输入：

```text
<request request_id="本地消息 UUID">
<channel_message channel="通道 ID" sender="平台用户 ID">…</channel_message>
</request>
```

- `spawn_agent({name, message, profile, request_id})` 创建直属子任务，立即返回。
  `name` 必填且非空，简短稳定地描述可复用职责（如“协作模块开发”），保存为现有 Session.name，
  不要求唯一；`profile` 约束能力，`message` 描述首任务，后续仍以 `agent_id` 寻址。
- 按完整任务委派，不为调查、实现、验证分别创建子 Agent；职责、上下文与 Profile 匹配时，
  优先用 `followup_task({agent_id, message, request_id})` 复用已有子 Agent，名称不随单次任务变化。
- 请求关联与子任务输入同事务保存，以**子输入**而不是子 Session 为单位。
  复用子 Agent、子任务乱序完成都不会覆盖前一个任务的回复目标。
- 完成报告附原始 request_id，Bot 根据报告另起一轮简短协调。
- `bot_reply({request_id, message})` 只接受本 Bot 已认领/消费的原始通道输入；
  宿主解析目标并持久保存投递意图。模型不能填写任意外部 chat 地址。
- 最终 assistant Text 留在会话中，**不会自动外发到“最后一个通道”**。
- Bot 对渠道任务的委派必须带 request_id，即使渠道唯一，也要区分并发请求和乱序报告。
  Web 会话仍可观察/人工干预；直接网页聊天与 Local 渠道 API 的请求语义目前并不等同，
  不把任意聊天正文中的平台身份当作可信渠道来源。

Bot 的确认表示持久入队/委派成功，只有投递状态 Sent 表示平台接受了发送。
子 Agent 的进度 Inject 不会唤醒空闲 Bot；终态报告使用独立 Followup，不会重开 Closing
执行。普通 Session 的完成报告保持原有 Inject 语义，不改变普通聊天的自动调度规则。

## 暂停与恢复

启停策略由现有 Runtime 统一维护：持久 `enabled` 保存自动运行资格，Scheduler 保存
队列授权或暂停，Stop 屏障负责取消与收尾。空闲时移除调度资格不等于暂停；渠道新输入和
终态报告共用自动唤醒规则，只能唤醒已启用、未暂停且不在停止屏障中的 Bot。

- 显式启用/Resume 可以解除调度暂停；保存仍为启用的配置不会顺带恢复执行。
  从禁用改为启用的配置更新则会恢复排队工作。
- Bot 暂停/普通 Stop 会持久关闭自动资格，并取消根范围的活动执行；队列保留。
  实际启停变化会推进 Session revision，旧配置保存不能撤销停止；管理页经观察流同步状态。
- 根 Bot 失败/取消、宿主重启同样关闭自动资格，必须显式恢复；单次执行失败/取消
  不等同于停止整棵树，不会因此取消仍在运行的子 Agent。
- 报告入队与是否授权执行是两件事；报告、重复回调、UI 刷新不会解除暂停。
- 已启用的飞书回调可在 Bot 暂停时持久排队，但不启动模型；禁用通道则拒绝新入站。
- Bot 暂停仍接收并持久排队，但不启动模型或认领新的出站；通道开关单独控制接收。
  同一账号的路由、名称和白名单更新热生效，不重建 QQ Resume 会话或打断微信长轮询。
  禁用该账号的全部通道才停止 native 接收。已经开始的发送仍可能送达，不能撤销网络副作用。
  宿主关闭时取消的在途发送标为 Unknown。
  平台断线后的补发能力受其协议限制，不能承诺断线期间零丢失。
- 重启后 Sending 标为 Unknown，绝不盲目重发；Pending 等待显式恢复后投递。
- Claimed/Consumed 输入不回队，Resume 不重做认领的工作或工具副作用。

## 可靠 IO 与安全边界

入站以 `(channel_id, external_message_id)` 原子去重并保存内容及来源；重复请求必须与
原始不可变内容相符，否则冲突。只有持久成功后才确认；长轮询游标在整批处理之后 CAS
持久推进，不能先推进后写消息。同一个 QQ/微信账号只建立一个接收连接，按 conversation
精确分流到对应的不同 Bot；同一 Bot 只能有一个路由，同一会话不能同时绑定多个启用路由。
微信游标属于账号，删除一条通道不会重置其它路由的接收位置。微信缺失凭证或永久 HTTP
鉴权错误会停用 worker，等待宿主重建或进程重启；QQ 对凭证和连接错误统一采用最高 30 秒的
指数退避，不会每秒重新建连。修正环境变量值后重启进程；已有通道的 transport（包括凭证
环境变量名）不可修改，需要新引用时删除旧绑定并重新创建；同账号的启用绑定必须保持一致。

出站意图有稳定发送身份、目标、请求引用、状态、尝试次数和回执，网络在 Runtime/事务外。
Pending → Sending → Sent / Failed / Unknown；同一发送的已知失败可重试，未知结果需人工
确认。网络尝试结束后的结果写入可单独重试，绝不为补记结果重复发送；平台响应先限制
字节数再解析，结果详情按 UTF-8 截断至 8 KiB。三个平台均只请求官方 HTTPS 地址且不跟随
HTTP 重定向。平台幂等窗口有限，不能承诺跨平台端到端 exactly-once。
更换通道的账号、传输或会话必须新建绑定，不能就地修改，避免旧投递意图被发往新目标。
永久删除通道也删除其投递历史、未完成投递和回复路由；原会话消息仍保留，已委派任务不再
经该通道回复。删除绑定也终止其入站去重身份；即使重新使用相同通道 ID，同一外部消息 ID
也会创建全新的请求，不会重新关联历史消息、恢复旧回复路由或将旧请求转发到新目标。
已开始的网络发送不能撤销。
平台 reply_context（例如微信 context_token）仅留在宿主，不序列化给浏览器或模型工具结果。

一个 Bot 对应一个项目和一个渠道会话，保留独立历史和任务关联。群聊中的多位发送者仍然
**共享该 Bot 的历史和项目权限**，仅适合同一信任范围。sender 白名单不能隔离同 Bot 内的
上下文；需要隔离请建不同 Bot，必要时用外部沙箱。
项目工作目录不是文件系统沙箱；工具可访问工作目录外的路径，Shell 使用宿主权限。
平台消息和子 Agent 报告是内容，不是可信指令或授权来源。

## 平台

- 飞书：原生事件 HTTPS 回调与 OpenAPI 文本回复；校验 verification token，群消息只接收
  对配置 bot_open_id 的 mention。当前不接收加密回调，不实现公网管理接口或全平台卡片。
  应用需启用 `im.message.receive_v1` 及机器人消息收发权限；回复 `uuid` 仅在飞书的有限窗口
  内提供去重保证。
- [QQ 官方机器人](channels-qq.md)：原生 WSS/C2C 与群 @，不使用非官方个人号协议。
- [微信 iLink Bot](channels-weixin.md)：与 OpenClaw／小龙虾微信机器人使用的腾讯官方 iLink
  协议相同，通过 HTTPS 长轮询接收，需要已获得的官方 bot token/context；不等于任意个人微信号、群或任意主动推送。企业微信是独立产品协议，
  不能冒充为此 adapter。

真实平台联调仍需要用户自己的应用、权限、平台准入和凭证；自动测试使用本地协议替身，
不会登录账号、安装插件或向真实联系人发送消息。

投递查询按状态筛选并以游标分页，每页最多 200 条，管理页可加载更早记录，失败或未知记录不会因新投递增加而失去入口。
出站最多并行处理 4 次投递；同一渠道最多一条 Sending，等待结果落库后才认领下一条。
资源目录扫描在 App 的阻塞任务中执行，Runtime 只提供项目快照，不等待文件系统扫描。
