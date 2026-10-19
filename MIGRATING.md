# Clean-slate 切换

状态：Copy / Fork、完整会话订阅和 Undo 删除已在源码实现并完成隔离验证；验收与本地切换记录见 [todo.md](todo.md)。这不表示已经发布到远程 Release。

这是源码、数据结构和产品语义的破坏性替换，不保留旧 API 包装、旧业务读取器、双写或客户端降级分支。

| 删除 / 替换                                                                 | 新入口                                                         |
| --------------------------------------------------------------------------- | -------------------------------------------------------------- |
| Session actor / Control / WeakSession / attach_session / with_runtime       | App 的 ID 方法，Runtime 与 Store 私有                          |
| Conversation / Accepted / Submission / JSONL journals / state.json 业务状态 | SQLite Session / Turn / Entry 与 preferences                   |
| ash-collab                                                                  | ash-app 内部协作、关系引用和消费事务                           |
| ash-tui、默认交互启动和旧 slash commands                                    | 初期 Web / CLI，未来 TUI 作为 RPC 客户端                       |
| 会话 REST / SSE / 状态轮询                                                  | /rpc JSON-RPC：完整快照后持续推送变化                          |
| Undo / Redo / undo-fork / 消息指针与历史后缀失效                            | Copy 全量新会话，Fork 指定历史前缀；从这里重新开始使用 Fork    |
| 首屏快照 / history cursor / content_ref / 页面补读                          | 完整公共会话快照和全部相关变化                                 |
| 固定数量截断、项目订阅淘汰和页面事实淘汰                                    | 完整状态，统一订阅管理，按需优化渲染                           |
| 接受回执与操作 ID                                                           | send / copy / fork 等正常 Result<()>；业务身份用于确认已有事实 |

## 数据起点

保留 model.yaml、extensions.json、AGENTS.md、skills、凭据和真实工作目录。业务数据库使用
ash.sqlite3，目录锁使用 ash.lock；一个数据目录只有一个执行宿主。旧 JSON/JSONL 不读取、
导入或自动删除。新设计不为当前开发 SQLite schema 增加 ALTER / 导入器 / 兼容分支；实施时
当前 schema 版本为 3；schema 2 自动事务升级，原 discarded 会话转为归档以保留历史，移除 discarded 字段并允许通信来源指向已删除记录。未知或不兼容 schema 原样拒绝，不能当作空库覆盖。

CLI 使用 `ash --data-dir /path/to/new-data web`，嵌入使用新的 AppConfig.data_dir；只复制必要模型 / 扩展配置，再重新登记项目。正式切换使用明确的新数据起点，原库与
旧文件保留备份；不能在实现 Copy / Fork 时顺便清理用户实际业务库。Copy / Fork 只复制当前
受支持 schema 内的会话，不充当旧格式迁移工具。

切换步骤：

1. 完成 todo.md 中 N01–N12 和隔离浏览器验收，构建同版本二进制与内嵌前端。
2. 停止旧执行宿主，保留业务库和配置备份；不要只覆盖可执行文件却继续使用旧进程。
3. 启动新宿主，取得目录锁并使用新 schema 数据起点；重新登记已有项目目录。
4. 打开新前端，建立完整快照；验证双客户端、Copy / Fork、源会话保留、停止 / 继续和重启恢复。
5. 记录实际运行构建和验证结果，清除旧页面缓存。旧客户端不受支持。

本地切换记录（2026-10-16）：当前开发服务已使用 `~/.ash-v2` 的 schema 2 新库，
旧 `~/.ash` 和此前备份 `~/.ash-backup-20261016-155949` 保留。安装文件替换前另存备份，
8081 宿主已重启并核对 executable，项目重新登记；重启后持久化与 5178 代理访问正常。
实际检查及构建指纹见 todo.md；没有推送或发布远程 Release。

## 嵌入 API

App::load(AppConfig) 加载宿主配置；App::open(config, Arc<Models>) 支持嵌入，仍使用真实 SQLite
和同一 Runtime。先创建项目，预分配 SessionId 调 create_session，预分配 EntryId 调 send。
同输入重试使用原 EntryId，不另造操作身份。

新增 copy_session(source, destination) 与 fork_session(source, destination, point)，共用内部
事务复制。目标 SessionId 在调用前分配并保存，成功返回 Result<()>；重试确认同一目标。
ForkPoint 为 Before / Through(EntryId)。新会话独立，源会话不截断、不丢弃；不复制活动任务。
删除 undo 方法、history_revision 与 history_reset，保留 Pending 用户输入 withdraw。

观察使用 observer + subscribe，先安装完整 Snapshot 再应用 Change。session/read 返回相同
完整公共投影，entry 用于单条事实确认；不依赖 history / pending / content 的分页补读。
不把查询循环用于观察，drain 等执行完成，退出显式 await shutdown。

ModelClient、模型流式适配和文件 / 进程工具仍可嵌入。ModelContext 是输入与有序输出 Item 的执行
投影，已移除 Step 响应分组；不能拿其内部 serde 当作网络协议。DTO 见 [PROTOCOL.md](PROTOCOL.md)。

## 2026-10-17 本地数据重置

用户明确要求删除旧数据、不做兼容。默认 `~/.ash` 的 schema 1 数据库、旧 sessions /
history.jsonl / projects.json / state.json 已删除；临时 `~/.ash-v2` 也已删除。保留默认
目录的 model.yaml 等配置，停止旧宿主后，以默认目录重新创建 schema 2 空库并登记当前项目。
当前 8081 后端不带 --data-dir 参数，5178 Vite 已重新启动。页面、WebSocket 和初始化均验证
通过。此前关于保留原业务库、使用 ~/.ash-v2 的切换记录仅是历史记录，已被本次重置替代。
