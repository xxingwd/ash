# Bots 与消息通道

Bot 是普通根 Session 上的通用助手：简单请求可直接处理，有收益时才委派直属子 Agent。
同一 Runtime 负责排队、执行、取消、确认及原请求回复；没有 BotRuntime、第二套 Agent 引擎或
持久工作流。工作区、产品归属和 root/parent 控制域是三个事实，不因跨目录而扩权。

一个 Bot 可接入多个独立外部会话，并保留原有网页会话。每个外部会话有独立执行根、历史、队列
和回复路由；共用 Bot 的模型选择和固定 Project，不自动跨会话发送。

## 使用

1. 启动 Web，点击左侧 **Bot**；无业务项目也可创建。新 Bot 在
   `data/bots/<id>/workspace` 拥有稳定自有位置，内部 Project 默认不进入业务项目导航。
2. 点击 Bot 直接进入原会话，在右侧 **信息** 配置名称、启停、模型与额外允许项目，并在 **Profile** 查看内置说明、提示词、工具、Skills 与 MCP。
   模型可跟随普通默认或显式覆盖。Profile 为只读，实例全局资源不会自动授予 Bot。
   self 始终可用；额外列表为空不开放其他项目。目录授权仅约束托管委派，不是文件系统沙箱。
   右侧 **文件** 复用普通会话的文件浏览器，根目录是 Bot 自己的 Project；它不出现在普通项目导航中。
   这是 Ash 本地管理界面的访问能力，不是给外部频道的文件权限。
3. 在 **Bot → 信息 → 渠道配置** 查看已配置账号。QQ／飞书填 App ID 和应用凭证；微信可用官方 iLink 扫码接入，也可手填 Bot ID 和 Token。
   QQ、飞书和微信均仅接收私聊。任何能在平台上私聊该账号的人都可以使用 Bot，建议使用专用账号。
   首条有效私聊文字会创建独立会话并入队。同一频道账号下，同一平台发送者一直复用该会话。新会话用事件中的用户名作标题；没有用户名时显示平台发送者 ID。
   移除账号停止该账号收发，保留历史。
4. 在左侧打开对应会话，中间看历史，右侧看固定回复去向与最近一次成功收信。
   外部会话在网页只读，发消息请回到平台。已保存的凭证不回显，可经频道账号设置轮换。
5. 在投递列表检查结果。明确失败可重试；**结果未知**需要单独确认，可能重复送达。
   重试投递不会再执行 Agent 或工具。

通道传输宿主随 `ash web` 启动；非交互 `run` 不建立平台连接。Web 管理/API/RPC 是可信
本地控制面，不是公网认证服务。飞书和 QQ 由 Ash 主动建立 WebSocket 连接，微信 iLink
由 Ash 主动发起 HTTPS 长轮询。内网部署不需要配置公网回调或暴露 `/api`、`/rpc` 和终端接口，
但 Ash 主机必须可以出站访问相应平台的 API 和网关。非本机管理请经受信任的 HTTPS 入口并限制访问。
Ash 将手填或扫码取得的凭证保存在宿主 SQLite 中（Unix 数据库文件权限为 `0600`，未做应用层加密）；
备份也可能包含凭证。请保护数据目录和备份，只让可信用户管理 Ash 或执行其工具。

### 数据目录与升级

当前 schema 为 **35**，支持按[迁移指南](../MIGRATING.md)升级旧库，RPC **v16**，历史与入站身份使用 Turn／canonical Item；
渠道接受收据返回 `input_item_id`，原请求和投递 ledger 的身份保留，不从来源恢复执行资格。
27 是 typed Goal 续跑输入的历史兼容门槛；
26新增可选根Goal状态（Active本身不续跑），
25 保存 Bot 自有 Project 标记和额外工作区 grants，
24 保存 Session 固定引用，23 保存程序协作身份，模型覆盖仍来自 22。`configuration.model`
（null／string）与 `session.config.model` 分别表达跟随意图和已解析实际模型；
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
python3 scripts/migrate-schema24.py --data-dir /path/to/data
python3 scripts/migrate-schema24.py --data-dir /path/to/data --apply
python3 scripts/migrate-schema25.py --data-dir /path/to/data
# 已有 Bot 增加通用本地能力，需先审阅并显式接受；不可转换的自定义约束仍会拒绝：
python3 scripts/migrate-schema25.py --data-dir /path/to/data --apply --accept-bot-policy-change
python3 scripts/migrate-schema26.py --data-dir /path/to/data
python3 scripts/migrate-schema26.py --data-dir /path/to/data --apply
python3 scripts/migrate-schema27.py --data-dir /path/to/data
python3 scripts/migrate-schema27.py --data-dir /path/to/data --apply
# 到 schema27 后，使用当前显式预检和带新备份文件的 apply；不会自动升级：
cargo run -p ash-migrate --locked -- --data-dir /path/to/data
cargo run -p ash-migrate --locked -- --data-dir /path/to/data --apply --backup /path/to/new-backup.sqlite3
```

迁移沿用离线锁、0600 备份和事务检查。25 不移动旧根／子／Copy 的目录，不把业务目录标为
Bot 自有；只在显式接受策略变化且原严格策略可转换时更新未来定义及原始创建配置。自定义
Profile／system_prompt 不能表达时明确拒绝；历史 Context/baseline 不回写。完整链仍需逐级
`18 → 19 → 20 → 21 → 22 → 23 → 24 → 25 → 26 → 27`，再显式离线转换至 35。
停止 Ash 及所有外部 SQLite 客户端后才操作，备份路径必须尚不存在；35 保留实际 Bot、渠道、
投递和原请求事实。26 只增 Goal 表，27 只升级 payload 门槛，
均不改Bot策略；有限Goal续跑目前仅普通非Bot根使用，Bot仍沿原enablement/渠道调度，
详情和回退规则见 [MIGRATING](../MIGRATING.md)。

Bot worktree 曾把另一套布局也标记为 schema 20：它已经包含 Bot 表，但没有 web schema 20
的 `projects.sort_order` 和统一 context 边界。该异构 schema 20 不会被运行时接受，也不会
被 `migrate-schema21.py` 当作 web schema 20 自动导入或救援；请保留在独立数据目录，或
人工核对后迁移。不要同时用两个宿主打开一个数据目录。

## 内部 Profile 与托管工作区范围

普通 Session 的 Profile 系统不变。同一 Bot 的主会话和外部私聊都使用当前版本内置的 `bot` Profile 和该 Bot 的项目配置，不设渠道专用 Profile。子 Agent 按其选定的内置 Profile 执行。

- `tools`／`skills`／`mcp_servers` 都是显式列表，空数组不选择资源。不存在或被全局禁用的选定资源在执行准备时失败，刷新可以撤销资源，不扩大工具选择上限。
- `allowed_projects`：额外可托管委派的已有 Project 身份；self 从固定绑定推导，始终可用。
  普通项目模型根只有当前工作区，子不继承 Bot 的全部额外范围，也不能创建孙代。
- `list_workspaces` 返回稳定元数据和当前项；`spawn_agent.workspace` 省略继承创建时位置，
  显式选择须经当前授权。`query_workspace_agents` 只给有限摘要；可见不等于可控制，
  list_agents／send／followup／wait／interrupt 的关系限制仍由原 root/parent 事实决定。
- 撤销或归档额外 Project 不强杀已活动执行，但禁止新建、后续派任务、排队启动和手动压缩；
  目录预检外出返回后最终接纳重查范围。取消、进度、终态报告和原请求路由仍可收尾。查询不检查文件或启动模型。
- 删除 Bot 按整棵控制树取消／删除关系，不删除业务目录。自有 Project 有独立 Copy 引用时仍可
  导航；默认保留目录和所有权标记，不执行自动 filesystem GC。Bot 已删除且无任何产品／工作区／
  grants 引用、无存活终端时，可用[显式离线回收](bot-workspace-cleanup.md)释放空自有 workspace
  及其元数据；非空目录保留，不递归删除模型产物，也不接管旧 Bot 或业务目录。

内置 `bot` Profile 只开放子 Agent 协作和工作区查询，不提供文件、Shell、网页抓取、Skills 或 MCP 工具。
子任务默认使用 `default`，也可选 `explore` 或 `review`，按各自的工具清单执行，不能创建孙代。
子 Agent 的 cwd 和项目授权不是文件系统沙箱，文件和 Shell 仍按宿主权限运行。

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
- 成功完成的外部私聊把最后一段助手正文作为回复。宿主在终态事务内按原始渠道输入入队；也可根据可信子任务完成报告找到唯一的原始请求。每个原请求至多一条自动回复，不根据模型正文猜测目的地。
- 网页输入、失败/取消、空结果以及思考和工具输出不直接外发；已生成的历史回复不补发。
- Bot 对渠道任务的委派必须带 request_id，即使渠道唯一，也要区分并发请求和乱序报告。
  网页可查看外部会话；不会把网页输入或消息正文中的平台身份当作可信渠道来源。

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
- 新 Bot 默认启用。失败或取消只结束当前执行，不停用 Bot，也不会自动重试已经开始的请求。
  重启保留手动启停设置；已启用的 Bot 继续处理未开始的队列，手动禁用的 Bot 保持禁用。
- 报告入队与是否授权执行是两件事；报告、平台重投、UI 刷新不会解除暂停。
- Bot 暂停仍接收并持久排队，但不启动模型或认领新的出站；频道账号独立控制收发。
  移除频道账号会停止收发。已经开始的发送仍可能送达，不能撤销网络副作用。
  宿主关闭时取消的在途发送标为 Unknown。
  平台断线后的补发能力受其协议限制，不能承诺断线期间零丢失。
- 重启后 Sending 标为 Unknown，绝不盲目重发；Pending 仅在对应 Bot 启用时继续投递。
- Claimed/Consumed 输入不回队，Resume 不重做认领的工作或工具副作用。

## 可靠 IO 与安全边界

入站以 `(channel_id, external_message_id)` 原子去重并保存内容及来源；重复请求必须与
原始不可变内容相符，否则冲突。只有持久成功后才确认；长轮询游标在整批处理之后 CAS
持久推进，不能先推进后写消息。同一个 QQ/微信账号只建立一个接收连接，按 conversation
精确分流到各自会话。创建会话与接收首条已授权消息原子入库，出站投递前重新核对账号和发送者授权。
微信游标属于账号，删除一条会话不会改变账号接收位置。微信缺失凭证或永久 HTTP
鉴权错误会停用 worker，等待宿主重建或进程重启；QQ 对凭证和连接错误统一采用最高 30 秒的
指数退避，不会每秒重新建连。已有渠道的账号和目标会话不可修改；更新凭证不需要重建绑定。
同一平台账号共享手填的凭证，轮换会重建接收连接；它不会重置微信的账号游标。

出站意图有稳定发送身份、目标、请求引用、状态、尝试次数和回执，网络在 Runtime/事务外。
Pending → Sending → Sent / Failed / Unknown；同一发送的已知失败可重试，未知结果需人工
确认。网络尝试结束后的结果写入可单独重试，绝不为补记结果重复发送；平台响应先限制
字节数再解析，结果详情按 UTF-8 截断至 8 KiB。三个平台均只请求官方 HTTPS 地址且不跟随
HTTP 重定向。平台幂等窗口有限，不能承诺跨平台端到端 exactly-once。
会话绑定的账号和目标不可改写；移除账号只停止该账号收发，不删除历史。删除外部会话同时删除
该会话的投递记录；已经开始的网络发送不能撤销。
平台 reply_context（例如微信 context_token）仅留在宿主，不序列化给浏览器或模型工具结果。

平台消息和子 Agent 报告是内容，不是授权来源。

## 多会话的工作区边界

- Bot 拥有一个固定的 Project。所有会话共用 Project 身份和默认工作目录；Ash 管理界面的「文件」
  可以浏览这个 Project，它并不进入普通项目导航。
- 外部会话独立保存历史、摘要、附件和任务，但和主会话使用相同工具，可把子任务派到 Bot 已授权的项目。
  任何能私聊渠道账号的人都能触发委派；子 Agent 按其 Profile 使用文件或 Shell 等工具。
  接入外部渠道时，应在不含敏感数据和宿主凭证的隔离环境中运行。
- 原消息的回复目标在接收时固定。网页输入不会发往外部，模型只能给当前请求提交纯文本回复，
  无法指定其他目标。投递失败不会改发。停收可以移除频道账号；删除会话会删除该会话的
  历史与投递记录，不删除共用的工作区。删除 Bot 前须先删除其外部会话。
- 已启用、已保存凭证与已连接不是同一回事。最近收信只统计成功入库的私聊消息，
  不代表实时连接状态。
- 旧手动绑定及环境变量凭证不参与当前收发；未配置现行渠道账号的 Bot 需先添加账号。
  schema 34 移除发送者白名单，保留渠道账号、凭证与历史。历史群聊和旧飞书聊天 ID 路由只读，不再执行或投递；新飞书私聊按发送者建立会话。回退使用变更前的完整备份。

## 平台

- 飞书：官方 WebSocket 接收事件，OpenAPI 发送文本回复。填应用 App ID 和 App Secret，
  只处理 `p2p` 私聊；事件不提供用户名，按 `sender.sender_id.open_id` 建会话并用该 ID 作标题。
  启用应用的机器人能力和消息收发权限，在飞书开放平台「事件与回调」选择「使用长连接接收事件」，
  订阅 `im.message.receive_v1` 并发布应用配置。如果平台要求检测连接，先启动带该启用渠道的 Ash，
  再保存平台配置。允许 Ash 出站访问 `open.feishu.cn` 和平台下发的 WSS 网关；无需公网入口。
  回复 `uuid` 仅在飞书的有限窗口内去重。
- [QQ 官方机器人](channels-qq.md)：原生 WSS/C2C 私聊，不使用非官方个人号协议。
- [微信 iLink Bot](channels-weixin.md)：与 OpenClaw／小龙虾微信机器人使用的腾讯官方 iLink
  协议相同，通过 HTTPS 长轮询接收，需要已获得的官方 bot token/context；不等于任意个人微信号、群或任意主动推送。企业微信是独立产品协议，
  不能冒充为此 adapter。

真实平台联调仍需要用户自己的应用、权限、平台准入和凭证；自动测试使用本地协议替身，
不会登录账号、安装插件或向真实联系人发送消息。

投递查询按状态筛选并以游标分页，每页最多 200 条，管理页可加载更早记录，失败或未知记录不会因新投递增加而失去入口。
出站最多并行处理 4 次投递；同一渠道最多一条 Sending，等待结果落库后才认领下一条。
资源目录扫描在 App 的阻塞任务中执行，Runtime 只提供项目快照，不等待文件系统扫描。
