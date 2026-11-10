# Message/Part 破坏性切换

生产路径已统一到 Message/Part/Branch；不保留旧 Turn/Entry Store、DTO、客户端投影或双读双写。
这是源码与数据库的同步替换，不表示远程发布或实际用户数据重置。

## 当前：统一 Prompt 窗口：schema 20 / 协议 v11

Context Part 的 update 现在是内部 `ContextRecord {update,text,model_text}`：类型化语义与确认时冻结的模型
段落正文同时持久化。ContextBaseline 保存 records 和该窗口完整冻结的 system 字符串；
恢复不重新读取当前文件、当前日期或新版 renderer。新增 Section（source/key 身份）与类型化
Environment（cwd/date/utc_offset/os/arch），以及不公开的 ResponseEnd/ContinuationReset 边界。
公开 Context DTO 仍只暴露类型化 update，新增 section/environment 类别；Web 握手升至 v11，
v10 客户端明确拒绝，前后端必须同步更新。

正常启动只接受新库或 schema 20；旧库通过显式离线脚本迁移，不在运行时保留兼容解码。

```sh
python3 scripts/migrate-schema19.py --data-dir ~/.ash --apply # schema 18 → 19
python3 scripts/migrate-schema20.py --data-dir ~/.ash         # 预览 19 → 20
python3 scripts/migrate-schema20.py --data-dir ~/.ash --apply
```

停止使用目标目录的全部 Ash 进程后执行。脚本取得 ash.lock，创建 0600 SQLite 完整备份，
在单事务内转换并校验完整性和外键；失败回滚，重复执行不改动。20 的脚本使用 Rust 工具链
构建离线上下文转换器，需要在当前仓库中执行；不读取当前 AGENTS、技能或系统环境充当历史值。

这是数据兼容转换，并非原始提示词逐字重放。旧库没有冻结 system、历史 Environment 和完整的
内部回复/continuation reset 边界；旧类型化上下文转换为 ContextRecord 并冻结重建正文，baseline
增加 migration/schema19 Section 明确标记这些缺失事实。system 由这些记录重建；当前环境与
Core/Profile 在下一次执行时作为新观察记录。每个旧执行末尾追加 ContinuationReset，使旧模型
续传状态失效；原 provider 数据保留。未知内部回复边界不伪造为 ResponseEnd。
Message/Part/Branch 身份、旧 Part 位置及 rowid、输入队列、工具参数/结果、图片和配置保留。
部署需要同时更新协议 v11 的前后端。

2026-11-10 已按用户指令将本机 `~/.ash/ash.sqlite3` 从 18 经 19 升级至 20。
备份（权限均为 0600）：

- `~/.ash/ash.sqlite3.before-schema19-023155541ddc490ba67cebe865409a04.bak`
- `~/.ash/ash.sqlite3.before-schema20-11c3f661179b4a34a6aadcdfc6769f73.bak`

先在完整副本演练，并使用新版 App 读取 815 个会话视图和全部 8,273 条消息的完整及公开投影。
正式升级后对照 schema19 备份逐表核对：12 个项目、815 个会话、977 条分支、8,273 条消息、
289 条图片数据、376 条 Agent 创建记录及偏好完全一致；所有旧 Part 的 ID、rowid、位置、
私有参数/结果、provider 数据及非 Context 正文保留。128 条 Context 和 607 条 baseline 转换，
2,855 个旧执行追加 reset。完整性和外键检查通过；8081 后端已恢复并验证协议 v11 握手。

## 历史：项目顺序：schema 19

项目顺序现由服务端持久化，`projects.sort_order INTEGER` 只用于存储；公开 Project 结构不增加
字段，`projects` 返回的有序数组是权威顺序。新目录首次登记追加到末尾，重复登记、重命名、归档
及恢复不重置位置。重排将未归档项目移到另一个未归档项目前，空锚点表示末尾；事务中按现顺序
重写连续整数。不存在的源或锚点报 NotFound，归档项报 Conflict，自身锚点在验证后无操作。
重排不广播事件，发起页面立即调整本地顺序并保存，失败时恢复；其他已连接客户端在下次刷新或
重连时获得新顺序。默认模型修改仍持久化，但不再广播 Preferences；操作页面保存成功后主动
刷新模型列表，其他页面在连接初始化或打开模型选择器时按需读取。服务器默认模型仍为共享配置。

正常启动不会自动迁移 schema 18。停止使用目标 data-dir 的全部 Ash 进程后，先预览再应用：

```sh
python3 scripts/migrate-schema19.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema19.py --data-dir /path/to/data-dir --apply
```

脚本仅接受 schema 18，更早版本按历史链升级；重复运行 schema 19 无操作。应用时取得 `ash.lock`，
先创建权限 0600 的完整 SQLite 备份，再在单事务中增加排序列，按旧 `projects.rowid` 升序初始化
连续整数（包括归档项目），并清除旧宿主在已撤回 Followup 上遗留的 `steer_by`，检查外键和完整性
后提交，失败回滚。清理不依赖关联执行是否已结束；原始输入模式、投递状态、身份、回执与正文不变，
只移除已无效的临时提升。旧 rowid 只能近似首次登记顺序，不能还原从未持久化的历史用户排序，
且不代表旧版按目录名排序的显示顺序。旧应用结构冻结于 `scripts/fixtures/app-schema18.sql`；
除该无效提升外，消息、会话、图片、配置和 provider 数据不变。

需要回退迁移时停止全部使用该目录的进程，将脚本打印的 `ash.sqlite3.before-schema19-*.bak`
复制到独立恢复目录并命名为 `ash.sqlite3`，保留 0600 权限和必要配置，使用 schema 18 的匹配版本
显式指定该目录启动。不要覆盖使用中的数据库，不复制 `-wal` / `-shm`；备份后的新写入不合并回旧库。

### 已是 schema 19：修复撤回输入的旧提升

如果此前已升级至 schema 19，重新执行迁移不会清理旧提升。停止使用目标 data-dir 的全部 Ash
进程后，使用显式离线修复（包括从旧记录复制出的副本）：

```sh
python3 scripts/repair-withdrawn-promotions.py --data-dir /path/to/data-dir
python3 scripts/repair-withdrawn-promotions.py --data-dir /path/to/data-dir --apply
```

脚本仅支持 schema 19，预览打印待修复数量。`--apply` 取得 `ash.lock`，有匹配记录时先创建权限
0600 的 `ash.sqlite3.before-withdrawn-promotions-repair-*.bak`，再于单事务清空已撤回 Followup 的
`steer_by`，检查外键和完整性后提交；失败全部回滚。没有匹配记录时不创建备份、不修改数据库，
重复运行无操作。排队、已认领、已消费输入与显式 Steer/Inject 不变，不更改 schema 或 provider
continuation，也不授权执行。正常启动与读取不自动修复旧记录。

需要回退修复时，同样停止全部进程，将本次 `before-withdrawn-promotions-repair` 备份复制到
独立恢复目录并命名为 `ash.sqlite3`，保留 0600 权限和必要配置，用 schema 19 匹配版本显式
指定该目录启动；不要覆盖使用中的数据库或复制 `-wal` / `-shm`，备份后新写入不会合并。
本轮没有迁移或修复真实用户目录，也未切换运行服务。

## 历史：存储派生状态清理：schema 18 / 协议 v10

本次只升级数据库结构，不改变公开消息、通信分页或 Web 协议。停止使用目标 data-dir 的全部
Ash 进程，先预览，再显式应用：

```sh
python3 scripts/migrate-schema18.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema18.py --data-dir /path/to/data-dir --apply
```

脚本仅接受 schema 17；更早版本必须按历史迁移链依次升级。应用时取得 `ash.lock`，先创建权限
0600 的完整 SQLite 备份，再在单事务中删除 `messages.public_bytes`、`messages.source` 和
`messages_source` 索引，并新增 `messages_branch(branch_id)` 索引以支持调试列表按分支和
插入顺序取页，检查外键与完整性后提交。失败回滚，重复执行 schema 18 无操作；schema
17 结构冻结在 `scripts/fixtures/messages-schema17.sql`。消息 rowid、身份、顺序、回执、Parts、
图片和 provider 数据不变，也不因这次存储清理失效 continuation。公开预算继续按实际投影计算；
通信来源统一从 `InputOrigin` 派生，不再维护第二份来源事实。

需要回退时，停止使用该 data-dir 的全部进程，保留 schema 18 目录供排查；将脚本打印的
`ash.sqlite3.before-schema18-*.bak` 复制到独立恢复目录并命名为 `ash.sqlite3`，保留权限 0600，
复制必要配置，再用 schema 17 / 协议 v10 的匹配版本显式指定恢复目录启动。不要覆盖使用中的
数据库或复制 `-wal` / `-shm` 文件。备份后的新写入不会合并回旧库。本轮未迁移真实用户目录。

### MCP 工具身份

MCP 精确搜索与调用均区分大小写，关键词搜索仍忽略大小写。远端工具名接受 1–128 个 ASCII
字母、数字、`_`、`-`、`.`；本地名称不再套用 provider 工具声明的 64 字节限制。服务配置名仍只
接受 ASCII 字母、数字、`_`、`-`。本地名称为 `mcp_<服务名编码>__<远端名编码>`，两个分量均将
`_` 编为 `_u`、`.` 编为 `_d`，避免命名空间碰撞。例如远端 `admin.tools_list` 在服务 `my_api`
下成为 `mcp_my_uapi__admin_dtools_ulist`。旧的不含下划线或点号的分量名称不变。

Profile / Skill 中显式列出的 MCP 工具名需同步采用新目录中的名称；不增加旧名别名或调用降级。
历史工具 Part 保留原名称和结果，不重写历史事实；新的搜索与调用只使用当前目录名称。

## 历史：输入调度：schema 17 / 协议 v10

停止使用目标 data-dir 的全部 Ash 进程，先预览，再显式应用：

```sh
python3 scripts/migrate-schema17.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema17.py --data-dir /path/to/data-dir --apply
```

仅接受 schema 16；更早版本先依次执行历史迁移。应用时取得目录锁，创建权限 0600 的完整
SQLite 备份，在单事务中转换并检查完整性；失败回滚，重复执行 schema 17 无操作。schema 16
结构冻结在 `scripts/fixtures/messages-schema16.sql`。旧 active 映射为 steer、passive 映射为
inject，非输入消息原有默认值也按相同规则映射；保留消息身份、插入顺序和 Received 关联。
未对真实用户目录执行迁移或切换服务。

模式映射不代表旧调度算法完全兼容：旧队列存在主动输入授权时可能先 claim passive 队首；
新调度优先以最早非 inject 为独立任务起点，仅显式 Resume 可在没有其他任务时以 inject 启动。
本次不改变历史 Part、Received 顺序或模型正文投影，provider continuation 及其失效边界保持不变，
不重写或无差别失效历史 continuation；新输入仍按既有来源规则投影为 user-role。

新提交使用 followup、steer、inject；原始模式不可变，已排队用户 followup 可针对当前执行
提升，未消费时回退。协议 v10 要求 send 显式提供 mode，增加 session/promote，前后端必须
同步更新。调度与 Resume 语义见 [COLLABORATION.md](COLLABORATION.md)。
浏览器仅在恢复持久化待确认提交时，将 v10 之前缺少 mode 的记录归一为 steer；运行中的提交
始终带明确模式，并由服务端核验原始身份，不根据提升后的有效模式猜测提交结果。
新建及离线迁移库的可启动队列索引命名为 `messages_startable_queue`；已存在的 schema 17 库
可以保留同一谓词的旧索引名，无需为名称升级数据库。

需要回退时，停止使用该 data-dir 的全部新旧进程，保留当前 schema 17 目录供排查；将脚本输出的
`ash.sqlite3.before-schema17-*.bak` 复制到一个独立恢复目录并命名为 `ash.sqlite3`，保留权限 0600，
复制所需配置，再用 schema 16 / 协议 v9 的匹配二进制与前端显式指定该恢复目录启动。
不要把备份覆盖到仍在使用的数据库上，也不要从新目录复制 `-wal` / `-shm` 文件。
这不是逆向迁移：备份之后写入的新消息不会合并到旧库，须先确认可接受该数据边界。

## 历史：2026-11-03 审查修复：schema 16 / 协议 v9

本轮需要前后端同步更新，正常启动不自动迁移旧数据库。未对真实用户目录执行迁移或切换服务。
停止使用目标 data-dir 的全部 Ash 进程，先预览，再显式应用：

```sh
python3 scripts/migrate-schema16.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema16.py --data-dir /path/to/data-dir --apply
```

脚本仅接受 schema 15，取得目录锁并创建权限 0600 的完整 SQLite 备份后，在单事务中迁移。
已到 schema 16 时重复执行不改动；失败全部回滚。schema 15 的结构冻结在
`scripts/fixtures/messages-schema15.sql`；更早版本先按原迁移链到 15。

历史 `ContextUpdate::Agents` / `ContextKind::Agents` / `AgentSummary` 及其 Runtime、Copy、DTO、
Web 展示和目录预算分支删除，不再保留兼容解析。旧 Agents Context 以原 PartId 转为明确标注
“历史快照，非实时状态”的 Text，保留原始 JSON。Baseline 移除该类别，将其信息保留为紧邻
baseline 之前的历史 Text；baseline 身份、其余 Part 的相对顺序和摘要覆盖引用不变。
这是有意的模型投影变化：旧概览不再替换有效 Context 类别，而是普通历史文本，可随正常摘要覆盖。
迁移重算受影响消息公开预算，并失效相关分支的旧 provider continuation；保留原 provider 数据、
完整工具输入/结果和图片。不解析历史文本中的身份，也不在 Copy 时赋予控制权或重映射文本。

schema 16 新增会话消息索引，支持调试列表按会话内插入顺序分页，避免对完整会话排序。
协议 v9 拒绝 v8 和更早客户端；归档 RPC 改为
`session/setArchived { session_id, archived, expected_revision }`，删除 `setMark` 和 mark/value 参数。

其他修复不改变执行时机：Preparing 已有完整调用及有界预览，仍等待执行且详情返回 NotReady；
前端不再显示“正在生成参数”。扩展配置保存计入命令共享字节预算；工具正文与文本附件共享
64 KiB 的头尾截断预算，图片和文本顺序不变。过程范围恢复采用新页面的末端事实，清理假补齐入口。

## 历史：2026-11-03 接口与兼容代码清理（schema 15 / 协议 v8）

该阶段不改变 SQLite schema 15 或 Web 协议 v8，不需要迁移当时的合法数据。
消费关联改为 `PartRef`，JSON 字段保持不变；缺少 `part_id` 的非法消费关联不再可反序列化。

Rust API 收窄：Agent 删除 `installing_tools`、`pushing_tools`、`restrict_tools`、`tools` 和
`system_prompt`；基础工具通过 `Agent::new` 提供，Profile 和扩展能力由执行期 Capabilities 统一选择。
重复工具名在准备阶段报错，不再静默替换。`ash-protocol` 不再重导出 core 模型类型，调用方直接从
`ash_core` 导入。App 的归档方法为 `set_archived`；Web `session/setMark` 的 `archived` 参数不变。
App 配置 API 统一返回 `AshError`，其 Config/Storage 负载由字符串变为保留 source 的 boxed error。

共享工具定义保留标准 JSON Schema；提供商所需的元数据裁剪只在协议请求边界进行，
保留可选字段的 nullable 语义，属性缺失与显式 null 不互相替代。
MCP 图片复用普通输入的非空及 PNG/JPEG/GIF/WebP 格式校验，不附加普通输入的大小限制。
上游工具调用必须提供 call id，缺失时报 InvalidResponse，不再随机生成无法关联的 id。
MCP 图片及结构化结果进入现有工具内容链路；音频及不支持的二进制资源明确报错。

浏览器只读取 `ash.input.<project>/<session>` 草稿，停止迁移 `ash.draft.*`；旧键不自动删除，
仅存于旧键且未迁移的草稿不会恢复。当前格式草稿和待确认请求身份继续保留。

## 数据边界

当前 SQLite schema 为 20。正常启动仅支持新建库或同版本库；旧版本（包括 schema 19）和未知版本
原样拒绝，不自动覆盖、删除、导入或迁移。旧 JSON/JSONL 也不读取或自动删除。
保留 model.yaml、extensions.json、AGENTS.md、skills、凭据和真实工作目录。
编辑已消费输入的保留前缀与 `preserved` 终态只改变运行时物化和公开结果，不需要 schema 迁移，
也不迁移、重写或回填旧 Delivery、Execution 时间或 usage 记录；旧记录按原事实读取。

schema 15 退役执行级文件快照和总 diff，删除 `message_file_changes` 及其触发器，重算公开消息预算。
工具自身的准确增删行统计、实际文件修改和工作区手动 Git 功能保留。
停止使用目标目录的全部 Ash 进程后，先用 `python3 scripts/migrate-schema15.py --data-dir /path/to/data-dir`
预览，再加 `--apply` 显式执行。脚本取得目录锁并创建完整 SQLite 备份，再在事务中迁移；
退役 patch 仅保留在迁移前备份中，失败全部回滚。schema 14 的历史迁移目标 SQL 已冻结在
`scripts/fixtures/messages-schema14.sql`，旧版本须按原升级链先到 14 再升级到 15。
2026-11-03 曾按用户指令将本机 `~/.ash/ash.sqlite3` 从 14 迁移至 15，完整备份和逐表一致性核验记录见该次迁移的历史提交；
这是历史操作，不表示已升级到当前 schema 20。本轮没有迁移用户目录或重启服务；离线升级链为
15 → 16 → 17 → 18 → 19 → 20，最后一步的历史信息边界见本文顶部。

schema 6 为会话增加 `updated_at`。当前规则：创建或复制时初始化，仅新的 Followup / Steer
入队时与消息同事务更新，不区分输入来源，取现有时间与入队时间的最大值，不因时钟回拨而倒退。
Inject、执行结束和启动恢复不更新会话时间；执行结束时间仍不早于执行开始时间。
服务端时间统一为固定 9 位纳秒精度的 UTC ISO-8601 字符串。读取、流式输出和元数据修改不更新。
Web 侧栏（含项目分组与子 Agent 子树）与看板使用 `sessionOrder`：运行或停止中的会话优先，同层按
`updated_at` 降序、ID 稳定排序；看板内信息面板的 Agent 树使用 `creationOrder`：按 `created_at`
升序、ID 稳定排序，执行活动不改变其位置。活动不提升父会话。
旧库需要显式新 data-dir；启动和正常读写不保留历史时间聚合或兼容回填路径。

schema 5 将所有类型化图片统一保存到 `part_images` 的 BLOB，包括工具附件和结构化 Agent
输入；Part JSON 仅保存 MIME、文本和图片占位。读取所选消息后批量读取 Parts 与图片，不逐条
补查，不加载无关分支图片。schema 4 同样拒绝打开，需要显式新 data-dir。

2026-10-20 图片存储回归：确认失败回滚图片、重启恢复、Fork 共享图片、Copy 独立保留及来源删除
均有测试。release 隔离 fixture 的同一路径读取在扩展兄弟分支前后都是 4 条 SQL、4,005 行结果、
0 次 full-scan step，约 16.3 / 16.4 ms；2,000 个空分支约 130 ms。图片批量查询增加固定一条
SQL，查询次数不随消息数或分支数增长。该数字来自内存 SQLite，不代表磁盘延迟。

切换部署时停止旧宿主，备份旧数据，以显式新 data-dir 启动同版本二进制与前端，复制必要配置并
重新登记项目。不要让运行中的旧进程继续服务新页面；不要把业务重构当作删除实际数据的授权。
本轮只用独立临时目录验证，没有切换用户运行中的服务。

schema 7 将 Summary 统一为必需的 progress：Running 只有开始时间，Finished 才携带正文、
覆盖位置和耗时，Failed/Cancelled 保存终态耗时及对应错误。只有成功摘要的覆盖范围生效；
失败和取消记录保留原有模型历史。正常读写没有旧摘要默认值、双格式读取或自动迁移路径，前后端需同步更新，
旧库需使用新的 data-dir。

schema 8 当时增加 Context Part、Finished Summary 的内部 context 恢复值（该恢复格式已由 schema 10 取代），以及 Agent 请求和创建的
关联/幂等元数据；输入与结果正文仍存 Message/Part。模型协作工具同步替换为 create_agent、
send_message、cancel_request，移除旧 agent/message/wait_agent。Web initialize 改为协议 v2，
旧客户端拒绝连接；前后端必须一起更新。schema 7 不自动迁移，旧库需使用新的 data-dir。
历史未记录的 Context 不从当前文件补造。副本不复制请求路由或任何外部控制权。

schema 9 增加 `message_file_changes`，保存单次执行的文件净变更和按需读取的 patch。
文件变更与执行终态、协作结果入队在同一事务提交；不进入模型上下文，也不属于 Context 类别。
Copy 复制记录与 patch，Fork 共享原消息；重启不推测或补算中断执行的文件变更。旧 schema 8
原样拒绝，旧库需使用新的 data-dir。历史未记录的文件变更不补算。
不提供 schema 8 → 9 的自动迁移。
Web 协议继续使用 v2，Message 增加可选 changes，新增 session/fileChange 只读接口。

schema 10 使用内部 `ContextBaseline` Part 保存初始有效上下文及压缩后的完整最新有效上下文；
后续变化仍追加可见的 `Context` Part，不重写既有前缀。成功压缩将包含保留尾部变化的最新
有效上下文提升为 baseline，并与 Finished Summary 原子确认；旧窗口更新仅从模型投影移除，
持久历史不删除。失败或取消保留原上下文。Summary 不再保存 context，baseline 不进入公开 DTO，
模型中 baseline 使用 `<context kind="...">`，后续更新使用 `<context_update kind="...">`。
无旧格式兼容或自动迁移；schema 9 原样拒绝，需显式使用新 data-dir。

若数据库已标记为 schema 10，但读取摘要仍报 `unknown field context`，可使用一次性离线修复：
先运行 `python3 scripts/repair-summary-context.py --data-dir ~/.ash` 预览，停止 Ash 后加
`--apply` 执行。脚本使用同一目录锁，先通过 SQLite backup API 备份，再在事务内将旧摘要的
`context` 拆成紧随摘要的 `ContextBaseline`，保留原 Part ID、附件和覆盖位置。空 context
也保留为空 baseline；已有相同 baseline 时复用，冲突则拒绝。失败回滚，成功后可重复运行。
备份路径会打印到终端。此脚本只修复支持 baseline 的 schema 10 混合数据，不升级旧 schema，
正常启动仍不包含兼容读取或自动迁移。

## 历史：schema 13 与协议 v6

工具预览成为内部 Tool 内容的必需字段，非工具 Part 不再允许携带预览。公开 ToolSummary
只保留 success，删除没有消费者的 targets。已确认 Reasoning 的 finished 明确保存，不再依赖
反序列化默认值。完整参数、结果仍在原行的 input_payload、result_payload，图片仍是独立 BLOB。

已有 schema 12 库使用离线迁移：

```sh
python3 scripts/migrate-schema13.py --data-dir ~/.ash
# 停止使用此数据目录的 Ash 后执行：
python3 scripts/migrate-schema13.py --data-dir ~/.ash --apply
```

迁移取得 ash.lock，创建权限 0600 的 SQLite 完整备份，再在事务内删除 targets、补充已确认
Reasoning.finished，并修正旧版猜算的 Edit 统计：只保留 result_payload 中保存的真实 changes；
没有原始统计时为 null。其余身份、私有参数/结果、图片、Provider 和 patch 保持不变。
外键与完整性检查通过后提交，失败全部回滚，重复执行不改动。
旧 schema 10/11 依次完成 10 → 11 → 12 → 13；该历史版本仅支持 schema 13 和协议 v6。
后续需依次升级至 schema 20；重建历史上下文的限制见本文顶部。
工具详情预算统一为移除图片字节后的结果元数据 JSON 长度，活动态和数据库态含义一致；
图片资源与外层 RPC 响应仍各自执行附件和传输预算。

## 历史：schema 12 与协议 v5

schema 12 进一步将完整工具参数保存到同一 message_parts 行的 input_payload；payload 保存有界
ToolPreview 与完成概要，result_payload 保持完整输出。没有新增详情表，没有双写完整参数。
内部模型上下文、CLI、复制与导出会还原全部输入/输出；公开历史、快照与活动增量只读取预览。

已有 schema 11 数据使用显式离线迁移：

```sh
python3 scripts/migrate-schema12.py --data-dir ~/.ash          # 只预览
# 停止正在使用此数据目录的 Ash 后执行：
python3 scripts/migrate-schema12.py --data-dir ~/.ash --apply
```

脚本复用公共迁移模块的 ash.lock、0600 SQLite 备份和事务流程；补充工具预览、重算 public_bytes，
保留身份、参数、结果、图片、Provider 与 patch；通过外键与完整性检查后提交，失败回滚。
schema 10 先执行前述修复（若需要）和 10 → 11，再执行 11 → 12。当前版本仍需继续执行 12 → 13 → 14，不自动迁移。
历史 Edit 只采用结果中已保存的准确统计，没有统计时省略；新的 Edit 在文件工作线程中从
实际文件前后内容计算，同一行的多次替换不会重复计数。统计最多计算 100 ms，超预算省略可选统计，
文件写入仍遵循原有取消、超时和原子提交契约。

协议 v5 的 ToolProgress、start_tool、finish_tool 使用 preview；session/toolInput 提供完整参数，
session/toolResult 保持输出入口。前后端需要一起更新。工具名展开详情，资源文本跳转；Edit
跳转只补读参数，历史 Read 输出通过展开获取，与当前工作区文件明确区分。
初始历史请求最近 5 条，按视口继续补充；宿主保持单页 20 条及字节预算上限。

2026-11-02 经用户授权，真实 `~/.ash` 已完成 11 → 12；迁移前生成 0600 SQLite 完整备份。
335 个会话、3,187 条消息、66,233 个 Part 及全部关联表与备份的还原摘要一致，
完整性与外键检查通过；16 条待处理输入保留，后端保持关闭。具体备份路径见该次迁移的历史提交。

## 历史：schema 11 与协议 v4

schema 11 将 Finished 工具的完整结果移到同一 message_parts 行的可空 result_payload；payload 仅携
完整参数与统一生成的成功/目标概要。Provider 列、part_images BLOB 和历史 patch 保持独立；
part_images 新增 media_type，messages 新增派生 public_bytes 供读取前预算。没有独立结果表或完整/轻量双写。

已有干净 schema 10 库可使用显式离线迁移，不需要丢弃会话：

```sh
python3 scripts/migrate-schema11.py --data-dir ~/.ash          # 只预览
# 停止旧 Ash 后执行：
python3 scripts/migrate-schema11.py --data-dir ~/.ash --apply
```

脚本使用同一 ash.lock，先通过 SQLite backup API 创建权限 0600 的备份，然后在一个事务内拆分
结果、补附件媒体类型与公开字节预算，校验外键和完整性并恢复不可变触发器。失败回滚 DDL 与数据；
schema 11 重复执行不再改动。Part/Message/Branch 身份、原始参数/结果、图片字节、Provider、Context、
协作路由和文件 patch 保留。旧 Summary.context 混合数据必须先按前文修复，不在迁移时丢弃上下文。
此脚本仅支持 10 → 11，正常启动没有兼容读取、自动回填或自动迁移。

协议 v4 的 subscribe 响应仅返回 subscription_id，初始快照和补页经观察流交付。默认读取最近
20 条历史和队首 20 条；工具结果按身份展开读取；普通流式与确认改为 MessageUpdate。前后端必须
统一更新，旧 v1/v2/v3 客户端拒绝初始化。CLI、模型上下文与 Copy/Fork 保留完整内部读取语义。
部署前停止旧进程、备份并迁移，再启动同版本宿主与页面；不能让旧进程继续使用 schema 11。
2026-11-01 经用户明确授权，实际 `~/.ash` 已完成 10 → 11 迁移并恢复协议 v4 宿主。迁移前备份为
`~/.ash/ash.sqlite3.before-schema11-f0571b4785a24ec0851b27d07c7e325e.bak`（0600）。
333 个会话、66,103 个 Part、124 个图片记录、协作路由与 1,775 条文件变更逐表校验一致，
外键与完整性检查通过；没有自动执行保留的待处理输入。

## API 替换

| 原入口/模型 | 当前入口/模型 |
| --- | --- |
| Turn / Entry / Preview | Message / Part；Execution、Delivery 属于 Message |
| TurnId / EntryId / HistorySeq | MessageId / PartId / BranchId；数组顺序，无公开历史 seq |
| send(session,entry,input) | send(branch,message,input)，发送前持久保存确切身份与内容 |
| ForkPoint Before/Through、新建 Session | fork 同 Session 的 Branch，after_message_id 指向共享历史 |
| fork_session | fork / regenerate / edit / select_branch，返回 Snapshot 和可选草稿 |
| Copy / Fork 共用物理复制 | Copy 才物理复制，Fork 只插游标 |
| Snapshot entries/turns/previews | Snapshot messages/branches + 有界范围，MessageUpdate 更新流式内容 |
| session/entry | session/message |
| ToolContext turn_id/entry_id/tool_call_id | ToolContext message_id/part_id |

App::load/App::open 仍使用真实 SQLite 和同一 Runtime。先创建项目和 Session，通过 session 查询
selected_branch_id，再预分配 MessageId 调 send。读取、订阅、重连不执行；未知结果重试原身份。
CLI 观察相同 Message，只输出已持久确认的文本 Part，不把临时重试文本写到标准输出。

Copy 创建独立 Session，重映射 Branch/Message/Part 的内部引用，清除 continuation。Fork 不复制
历史、不改变原分支队列；重新生成在触发输入前分支并重新发送；编辑 Claimed 输入在其之前分支，
编辑 Consumed 输入在执行父节点后精确保留接收前缀并返回草稿。
这些操作不撤销外部工具效果。活动分支切换先校验再取消/收尾，其他客户端接收所选路径的有界 Snapshot。

启动时 Running 消息恢复为 Interrupted，所有调度默认关闭，不恢复临时尾部或重放工具。仍使用
单目录锁、WAL、FULL、事务消费、退出时 await shutdown；独立副本和已投递正文不随来源删除。
模型配置、技能、MCP、文件/Git、终端和更新入口继续使用原职责边界。

## 遗留接口清理

Change 只保留实际发布的事件，删除未使用的 `message_delete`；单条用户输入撤回更新其投递
状态，会话删除使用 `session_deleted`。前端直接导入生成的 `protocol.ts`，不保留旧类型别名、
未使用的预览转换器和 `shell` 工具名展示分支；当前命令工具为 `bash`。
浏览器草稿仅从 `ash.input.<project>/<session>` 恢复当前 `{text,attachments}` JSON 格式；
旧 `ash.draft.*` 键及旧纯文本草稿不再恢复。

Skill 名称统一为 1–64 字符的小写 ASCII 字母、数字及单连字符，不允许首尾或连续连字符，
磁盘 Skill 必须与目录同名。旧名称不再特殊放行；发现无效 Skill 时记录错误并跳过。
删除未使用的 Skill 模型覆盖字段和 `apply_overrides`，模型通过 CLI `--model` 或会话设置选择。
Agent 配置统一使用 `AgentConfig` / `configure`，删除重复的配置 builder、无调用者的
Profile 查询方法及宽松 MCP 加载包装。默认工具超时仍为两分钟，显式禁用超时的工具保持取消控制。
`Agent::with_prompt_context` 只设置工作环境，Instructions 等来源由 `with_extensions` 显式组装。
删除未被 App 使用的 Rust 静态 `ash_agent::install_skills`、`Skill::activate_tools` 与独立 loader
入口；改由 `Skill::prepare(skills, active_name)` 一次返回上下文与候选加载器，交给 Runner 确认后
应用。Skill 的目录与持续正文投影改为准备函数的内部细节。App/Web 的 Git 技能安装入口不变。
`Agent` 不再保存来源工具和已加载技能，执行能力由 Runner 私有 Capabilities 与 State 管理。
Rust 的 `ToolOutput.installed_tools` 替换为 `effects: Vec<ToolEffect>`；技能加载返回
`ToolEffect::SkillLoaded { name, tools }`，不再反读工具调用参数。这些运行期字段均不序列化，
现有数据库和 RPC 无需迁移。所有本地状态变换、目录/投影容量检查和摘要投影检查均提前到提交前；
持久化成功后只替换已验证状态，提交失败不推进能力、上下文、来源版本或压缩计划。
模型预算和重试统一使用 `prepare` 的结果，删除独立的 `estimate_request_tokens` trait 入口，
压缩请求也检查准备后的完整请求预算。扩展配置读取统一校验 MCP 名称和命令，运行时不再绕过校验。

验证 workspace tests、fmt、clippy、前端类型/单元/构建、真实后端浏览器回归和隔离查询性能。
生成 DTO 使用 `cargo run -p ash-web --example export_protocol`；协议见 [PROTOCOL.md](PROTOCOL.md)。

## 历史记录：todo12 第一阶段（已由 schema 11 / 协议 v4 替代）

Session.current_step 改为有界 StepPreview，卡片不再消费完整 Part。session/fileChange 必须携带
session_id，并在 Store 验证消息归属。前后端一起升级为协议 v3；v1/v2 握手原样拒绝。
本阶段 SQLite 仍为 schema 10，不改写、迁移或重置已有同版本库。
历史仍是完整快照和 message_upsert；分页、工具结果物理拆分和 MessageUpdate 尚未切换。

## schema 13 → 14：统一输入

正常启动不会迁移用户数据库。停止使用该 data-dir 的全部进程后，先预览，再显式执行：

```sh
python3 scripts/migrate-schema14.py --data-dir /path/to/data-dir
python3 scripts/migrate-schema14.py --data-dir /path/to/data-dir --apply
```

脚本先生成 schema 13 备份，再于单事务重建消息表、校验外键和完整性。保留 Message/Part
身份、分支、工具参数、ProviderData、图片 BLOB 和文件变更。失败回滚；不修改设置或工作目录。
工具结果中的历史嵌套消息转为闭合工具批次之后的 Received；校验 canonical 正文和消费关联，
只删除工具中重复的图片，不删除原输入或独立工具附件。普通旧请求为 Active。

旧完成通知改为 Passive AgentFinished；执行前取消保留为 RequestCancelled，不伪造执行。
迁移优先核对旧路由元数据；Copy 或已删除来源没有路由时，必须同时满足旧宿主的精确封装、
来源/关联身份和合法终态形状。无法判定的记录报告身份并中止，禁止猜测或静默丢弃。
此封装识别仅用于离线迁移；运行时只读强类型来源，不解析正文 XML。

删除 agent_requests；agent_creations 继续保存创建幂等身份。重启不恢复旧工具等待，也不批量
重发历史结果。数据库升级与 Web 协议 v7 必须同时部署。实现验收阶段未迁移真实用户数据；后续实际迁移见下。

2026-11-02 经用户授权，实际 `~/.ash/ash.sqlite3` 已完成 schema 13 → 14。
正常停止旧宿主后，在 SQLite backup API 创建的副本上执行离线脚本，校验通过后持有
`ash.lock` 替换正式库。替换前逐表核对原库与迁移前副本，防止覆盖快照之后的新数据。
原库备份为 `~/.ash/ash.sqlite3.before-schema14-2deb859c2dbe4ce8b0456f5d9d31dd08.bak`（0600）。
358 个会话、3,415 条消息、124 条图片及 16 条待处理输入保留；Part 从 67,309 增至 67,428，
新增 119 条 Received。项目、会话、分支、配置偏好、创建幂等和文件变更逐表一致；消息身份与
状态、工具参数、Provider 和独立图像字节核对一致。完整性与外键检查通过，后端保持关闭。
未自动执行待处理输入，模型配置、扩展配置和实际工作目录未修改。
