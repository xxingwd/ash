# Message/Part 破坏性切换

生产路径已统一到 Message/Part/Branch；不保留旧 Turn/Entry Store、DTO、客户端投影或双读双写。
这是源码与数据库的同步替换，不表示远程发布或实际用户数据重置。实现和验收见 [todo2.md](todo2.md)。

## 数据边界

当前 SQLite schema 为 4。仅支持新建库或同版本库；旧版本和未知版本原样拒绝，不自动覆盖、
删除、导入或迁移。旧 JSON/JSONL 也不读取或自动删除。保留 model.yaml、extensions.json、
AGENTS.md、skills、凭据和真实工作目录。

切换部署时停止旧宿主，备份旧数据，以显式新 data-dir 启动同版本二进制与前端，复制必要配置并
重新登记项目。不要让运行中的旧进程继续服务新页面；不要把业务重构当作删除实际数据的授权。
本轮只用独立临时目录验证，没有切换用户运行中的服务。

## API 替换

| 原入口/模型 | 当前入口/模型 |
| --- | --- |
| Turn / Entry / Preview | Message / Part；Execution、Delivery 属于 Message |
| TurnId / EntryId / HistorySeq | MessageId / PartId / BranchId；数组顺序，无公开历史 seq |
| send(session,entry,input) | send(branch,message,input)，发送前持久保存确切身份与内容 |
| ForkPoint Before/Through、新建 Session | fork 同 Session 的 Branch，after_message_id 指向共享历史 |
| fork_session | fork / regenerate / edit / select_branch，返回 Snapshot 和可选草稿 |
| Copy / Fork 共用物理复制 | Copy 才物理复制，Fork 只插游标 |
| Snapshot entries/turns/previews | Snapshot messages/branches，完整 Message 替换流式尾部 |
| session/entry | session/message |
| ToolContext turn_id/entry_id/tool_call_id | ToolContext message_id/part_id |

App::load/App::open 仍使用真实 SQLite 和同一 Runtime。先创建项目和 Session，通过 session 查询
selected_branch_id，再预分配 MessageId 调 send。读取、订阅、重连不执行；未知结果重试原身份。
CLI 观察相同 Message，只输出已持久确认的文本 Part，不把临时重试文本写到标准输出。

Copy 创建独立 Session，重映射 Branch/Message/Part 的内部引用，清除 continuation。Fork 不复制
历史、不改变原分支队列；重新生成在触发输入前分支并重新发送；撤回编辑在输入前分支返回草稿。
这些操作不撤销外部工具效果。活动分支切换先校验再取消/收尾，其他客户端接收完整路径 Snapshot。

启动时 Running 消息恢复为 Interrupted，所有调度默认关闭，不恢复临时尾部或重放工具。仍使用
单目录锁、WAL、FULL、事务消费、退出时 await shutdown；独立副本和已投递正文不随来源删除。
模型配置、技能、MCP、文件/Git、终端和更新入口继续使用原职责边界。

验证 workspace tests、fmt、clippy、前端类型/单元/构建、真实后端浏览器回归和隔离查询性能。
生成 DTO 使用 `cargo run -p ash-web --example export_protocol`；协议见 [PROTOCOL.md](PROTOCOL.md)。
