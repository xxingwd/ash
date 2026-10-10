# 协作

根会话管理直属子 Session；父子共用消息接受、FIFO 调度与持久化实现。

| 工具 | 参数 | 行为 |
| --- | --- | --- |
| `agent` | `profile="default"`、`prompt?` | 根创建子会话，可选任务进入输入队列 |
| `message` | `agent`、`message` | 根向直属子名称 / ID 投递；子向 `parent` 投递；正文支持字符串或结构化 Input |
| `agent_status` | `agent?` | 根查询子状态、排队数和最后执行状态 |
| `wait_agent` | `agents?: string[]` | 根等所选目标全部停止，收取这些目标的待处理消息，继续当前 turn |
| `remove` | `agent` | 根删除空闲且无排队输入的直属子会话 |

先派发任务，再单独等待。`wait_agent {}` 固定本次开始时的全部直属子代理；显式空数组与未知目标报错，重复目标去重。停止表示 Idle 且队列为空、发送中的持久化接受已收尾，或 Closed；不表示业务成功。停止但无待处理消息时返回 `no_messages`，不会继续等回复。默认 wait-all 会等较慢代理；依赖协作应选合适目标，避免相互等待。

发送只等待目标持久化接受，不等执行或回复，不打断当前工作。成功执行没有自动结果报告；模型自行决定是否发送进度、问题与结果。失败、取消等由 runtime 发送带代理身份与状态的 System 通知，区别于代理正文。跨 Session 采用 best-effort：已接受消息可恢复；接受前崩溃可能丢失，无跨会话事务、补投或 exactly-once 承诺。

平时所有输入逐条 FIFO 自动执行。运行中的 `wait_agent` 只取所选代理 ID 的 Agent / System 消息；用户、其他代理与无关通知保留原序，不提前结束等待。工具结果保留每条来源、名称、ID 与图片；返回不暴露内部 MessageId / TurnId。收取先由 actor 预留，Step 与消费 ID 同行提交后确认删除；取消、写入失败或未提交恢复原序。重复等待不会重复取到已消费消息。

JSONL 保存接受与执行事实，`state.json` 保存身份、人名与角色。旧 User / Agent / ChildResult 和单输入 turn 记录可读；缺失身份的旧 ChildResult 只保留 legacy 名称，不从同名新代理推断身份。新记录需新版读取器。恢复将未完成 turn 记为 interrupted，保留未消费队列，不重放工具副作用。Fork/undo 不复制收件箱与协作关系。

App 保活根会话；界面切换不关闭任务，显式关闭 / shutdown 收尾整棵树。所有代理共用文件系统，取消不撤销文件修改。

使用示例见 [README.md](README.md#协作)，完整契约见 [DESIGN.md](DESIGN.md#collaboration)。
