# 协作契约

Session 只保存 parent_id/root_id；Runtime 负责认领、调度、停止、等待和预留。Agent 仅在执行
Message 时存在；冷会话也能收到持久输入。Message/Part 与人类输入共用事实和队列。

| 工具 | 参数 | 行为 |
| --- | --- | --- |
| agent | message、profile? | 根使用当前默认模型创建直属子并投递首条输入，返回 session_id |
| message | session_id、message、in_reply_to? | 向父或直属子投递，不等待执行/回复 |
| agent_status | 空对象 | 查询自己、父和直属子当前状态 |
| wait_agent | session_ids | 等选中直属子的已调度工作结束，接收未消费回复 |
| remove_agent | session_id | 停止并等待直属子收尾，永久删除其会话和历史 |

来源为 MessageRef(session_id,message_id,part_id)，由当前 ToolContext 注入，不让模型伪造。
in_reply_to 指向 MessageId。来源工具 Part 可能尚未确认，发送事实仍独立持久；历史来源不是权限。
根可创建直属子，子不能继续创建子树。共享工作目录不构成文件系统隔离。

Send 成功表示用户角色的 Message 已提交目标所选 Branch 队列，运行中的父不被打断。输入按
共享 FIFO 执行，或由 wait_agent 预留后在确认工具结果时消费。预留的队首阻塞后续输入，不跳过
它领取下一条。完成、失败、取消直接更新 assistant Message，不伪造新的系统消息。

wait_agent 对明确目标去重，等待工作结束，不依赖正文匹配，不轮询、不占模型或普通工具额度。
Runtime 预留回复；确认事务核对真实输入及来源，把工具 Part、结构化 ReceivedInput、消费关联
和用量一起提交。取消/失败释放未确认预留，已确认消费不恢复 Queued。Agent 图片正文和工具
图片附件保留结构化内容，可继续构造模型请求。

取消单次执行会唤醒后续队列；Failed/Interrupted 暂停；Stop 禁用根范围调度并保留排队输入。
Resume 或新输入显式恢复；读取、订阅、重连、取消归档和 Copy 不激活 Agent。重启把 Running
恢复为 Interrupted，默认不调度，不重放外部效果。来源删除不删除其他会话的已投递正文。

## 展示与分支

Session 完整快照同时包含所选路径、队列、分支游标、相关 Agent 概览和真实收发通信。后续消息
投递/消费直接更新同一 Message；不需要独立通信日志或按通知补读。固定面板仍共享同一订阅入口。
主子导航只切换 SessionId；重新连接不把快照中的通信当作再次投递。

Fork 是同 Session 的共享历史 Branch，队列不转移，现有 Agent 关系也不复制。活动执行先取消并
收尾再切换；原来的其他分支和已投递通信保留。Regenerate 在原输入前分支并入队，Edit 在其前
分支返回草稿。任何操作都不撤销已发送通信、文件或命令效果。

Copy 才创建独立根，复制该会话的全部持久分支/消息/Part，重映射内部身份和结构化接收引用；
外部来源保留历史身份，不授权副本控制原父/子 Agent。不会递归复制子树或启用副本队列。
具体事务和协议见 [DESIGN.md](DESIGN.md)、[PROTOCOL.md](PROTOCOL.md)。
