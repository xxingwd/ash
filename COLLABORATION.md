# 协作契约

状态：2026-10-16 已实现完整会话订阅、Copy / Fork 与引用重映射；事件投递和消费事务的验收见 [todo.md](todo.md)。

Session 只保存 parent_id / root_id 引用；Runtime 负责认领、调度、停止、等待与消息预留。
Agent 仅在 Turn 运行时存在，冷会话收到新消息也能从持久队列启动。不互持 Session 内存实体。

| 工具         | 参数                              | 行为                                                |
| ------------ | --------------------------------- | --------------------------------------------------- |
| agent        | message、profile?、model?         | 根创建直属子会话并持久投递首条输入，返回 session_id |
| message      | session_id、message、in_reply_to? | 向父或直属子投递，不等待执行或回复                  |
| agent_status | 空对象                            | 查询自己、父与直属子当前状态，不按固定数量截断      |
| wait_agent   | session_ids                       | 等指定直属子的已调度工作结束，接收尚未消费的回复    |
| remove_agent | session_id                        | 停止直属子活动工作，等待收尾并永久删除其会话与历史     |

目标使用 ID。初期根创建直属子，子不能继续创建子树。Agent Input 保留来源 TurnId、Output
EntryId、ToolCallId 和可选回复引用；源 Output 可能尚未确认。来源由当前工具上下文注入，
模型不能伪造。共享工作目录不构成文件系统隔离。

send 成功表示 Input 已提交。父会话运行中不会被消息打断；输入等待 FIFO 执行或由 wait_agent
消费。模型明确调用 message 才产生投递事实；执行失败、取消和成功通过真实 Turn 展示，
不伪造成系统消息。

wait_agent 显式选择目标并去重，等待这些工作结束，不以收到特定正文为条件。等待不占模型 /
普通工具调用额度，不轮询。Runtime 预留符合条件的回复，Output、工具结果、消费关联和用量
同事务确认；取消 / 失败释放未确认预留，已消费输入不恢复成 Pending。

stop 停止根范围工作与调度，保留 Pending；resume 明确继续未处理输入。宿主重启把未终结
Turn 标为 Interrupted，不自动重放工具或执行队列。会话仅有正常与归档；读取、订阅、
取消归档和复制均不激活 Agent。永久删除会话不删除其他会话中已经投递的通信正文，来源引用可以指向已删除记录。

## 状态展示

订阅 Session 得到完整会话、相关 Agent 概览和与本会话有关的真实收发通信。后续关系、状态、
投递、回复和消费变化直接更新同一 Store；默认面板和固定 Agent 面板使用同一订阅入口。
不要求额外 collaboration scope、独立消息流或按事件补查才能完成会话状态。

通信记录直接使用 Input / Output / Turn 引用，展示发送者、接收者、正文、回复及消费状态。
不建 CommunicationEvent / Delivery / Receipt 表。主子切换只是订阅另一个 SessionId。
界面动画只对新变化播放，不把重连快照中的旧消息当作再次投递。

## Copy 与 Fork

Copy 全量复制所选 Session，Fork 复制选定历史前缀；都创建独立新根，不改变源会话。来源
origin 只是溯源，不是 parent_id，不授权副本继续操作原来的父 / 子 Agent。

副本中的内部 Turn / Entry 和结构化消息引用一起重映射。跨会话历史引用保留原身份；已有
消息和工具结果只作为历史展示 / 上下文，不重新发送、重新消费或恢复成 Pending。两个操作
不递归克隆子 Agent 树；当前会话的数据复制与执行拓扑分开。

删除 Undo 与历史后缀失效。已执行对话的“从这里重新开始”通过 Fork before Input 完成；
原会话及其后续数据全部保留。未认领用户输入仍可 withdraw。任何操作都不回滚文件 / 命令
效果或撤销已经到达其他 Session 的消息。完整规则见 [DESIGN.md](DESIGN.md)。
