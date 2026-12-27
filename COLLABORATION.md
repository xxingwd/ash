# 协作契约

会话用 `root_id` 和 `parent_id` 记录关系。根会话可创建直属子会话。双方通过持久输入传递消息。接纳消息、消费输入和完成执行是三个不同的时间点。

## 受信程序入口

宿主持有 `App`，通过 [App](crates/ash-app/src/app_sessions.rs) 操作会话。可运行 [collaboration 示例](crates/ash-app/examples/collaboration.rs) 验证并行创建、按原身份重试和投递。示例使用临时 SQLite 目录和确定性模型。

```sh
cargo run -p ash-app --example collaboration --locked
```

- `create_child(ChildRequest)` 接收来源、子会话 ID、首条输入 ID、名称、输入和可选工作区。成功返回 `ChildReceipt`。重复请求保留原身份和参数，不能换一个子会话 ID 来重试。
- `send_agent_message(AgentMessage)` 指定来源、接收方的会话及分支、输入 ID 和内容。宿主从真实会话取得来源，不能从消息正文推导授权。
- `watch_session(BranchScope)` 观察会话。`history` 按固定上界读已确认的 Item。`App::drain` 用于等待根范围的执行排空。嵌入式宿主退出前调用 `App::shutdown`。

[Task 插件](docs/harness.md#插件与共享任务) 管理根会话和直属子会话共享的工作列表。分配任务只更新列表，向子会话投递新工作仍使用协作输入。`Jobs` 提供宿主注册的后台作业，执行与取消由 Runtime 管理。

## 模型工具

[Collaboration 插件](crates/ash-app/src/host_tools.rs) 在每次执行准备时将工具绑定到调用方的真实身份。根可用 `spawn_agent`、`followup_task` 和 `interrupt_agent`。根和子都可用 `send_message`、`wait_agent` 和 `list_agents`。工具参数不携带调用方身份。普通子会话继承根角色的工具限制。Bot 根只做协作，子会话使用获准工作区的工具。

- `followup_task` 接收 `target` 和 `message`，为直属子会话排入独立的新任务。
- `wait_agent` 按 `target` 等待直属子会话或父会话，空闲时立即返回，最长等待 30 秒。`interrupt_agent` 只取消直属子会话的当前执行，保留队列和私有终端。两者订阅执行事件，结果中的 `reason` 标明结束原因。
- `list_workspaces` 列出有权使用的工作区。`query_workspace_agents` 按 `workspace` 筛选当前协作关系内的成员。授权不会让其他根会话可见。

根用 `spawn_agent` 创建子会话。名称和任务必填，`workspace` 可选，值为有权使用的项目 ID。默认使用当前绑定的工作区。授权范围用于托管协作，文件和 shell 工具的访问范围仍由宿主环境决定。

```json
{"name":"变更审查","task":"检查变更中的并发风险"}
```

创建结果含 `agent_id` 和 `input_id`。根调用 `send_message` 时将返回的子会话 ID 作为 `target`。子会话省略 `target` 时投递给父级。

```json
{"target":"<agent_id>","message":"请补充重试场景"}
```

```json
{"message":"已检查重复提交和重连场景"}
```

`send_message` 成功返回 `input_id`。工具绑定层用调用身份派生子会话和输入 ID。工具成功仅证明请求已接纳，接收方结果从执行事实读取。

## 入队与调度

所有输入进入接收方选中分支的队列。业务入口确定投递模式，Runtime 在下一次模型请求前或启动执行时领取输入。已发出的模型请求保持不变。

| 来源 | 模式 | 接收时机 |
| --- | --- | --- |
| 子会话首条任务或追加任务 | Followup | 启动新执行 |
| 主动发送的消息 | Steer | 运行中在安全边界接收，空闲时启动 |
| 执行失败或达到输出上限 | Steer | 提醒父会话处理异常 |
| 正常完成、取消或恢复时发现中断 | Inject | 随后续请求接收，单独到达不会启动执行 |

子会话结束和父会话报告入队在同一事务提交。父会话暂停或正在停止时，异常报告也用 Inject 保留。普通状态变化只更新观察结果。重复提交同一消息不再次调度。

## 模型上下文

构造模型请求时，协作消息前增加独立的文本段 `[agent session_id=<发送方>]`，完成报告前增加 `[agent_finished session_id=<子会话> execution_id=<执行>]`。首次领取、运行中接收和历史回放使用相同规则。标注只用于识别来源，授权始终依据受信的会话关系与来源记录。

公开消息正文、附件索引和重试参数保持原样。报告最多附带已确认公开回复的前 2048 个字符，超出时标明截断。

## 历史与展示

接收会话的队列和历史包含协作输入。`agent` 标明消息来源，`agent_finished` 携带子会话、执行身份与结果。完成、取消、中断和失败分别呈现。右侧概览只显示协作成员树。打开成员时切换到目标会话自己的观察和历史。

浏览器使用 [RPC 25](PROTOCOL.md) 读取这些事实。前端不能代表任意宿主构造协作来源。新版使用[独立数据目录](MIGRATING.md)。

## 项目 Agent（可选插件）

CLI 注册 [ProjectManagement](crates/ash-project-management/src/lib.rs)，只有 Bot 主会话获得以下工具。普通会话、子 Agent 和未安装插件的宿主不开放这些入口。

- `list_projects({})` 只列出 Bot 明确获准且未归档的业务项目，不包括 Bot 自有工作区。授权为空时结果为空。
- `create_project_agent({project_id, name, task, git_branch?})` 在已授权项目内创建独立根会话，并原子入队首条任务。默认沿用项目目录。传入 `git_branch: {"kind":"new","name":"feat/example"}` 可从项目 HEAD 创建独立工作树。后续派活和用户对话都使用同一工作树。
- `list_project_agents({project_id})` 仅返回此 Bot 通过同一插件创建的未归档会话概览，不返回聊天正文。项目授权不会开放其他 Bot 或用户创建的会话。
- `assign_task({agent_id, message})` 向原会话追加 Followup。与创建一样，返回的 agent_id 和 input_id 表示输入已提交，不表示执行完成或创建了协作 Task。插件按 input_id 另行回报本次执行的终态。

宿主在提交时核对真实执行身份、插件、创建关系和项目授权。撤权阻止新操作，不撤销已提交的工作。删除 Bot 只清除与项目 Agent 的创建关系，项目会话和历史仍保留。原有父子工具不因此获得跨根访问权。项目授权不是文件系统沙箱。

### 项目派活回报

ProjectManagement 在插件装配时显式启用回报。派活入队与记录回报目标同事务提交，首次领取输入时绑定执行 ID。该执行结束时，宿主将终态和一条发往原 Bot 分支的 AgentFinished Followup 同事务提交。Bot 空闲时可被唤醒，忙时排队，无需轮询。回报仅代表本次执行结束，不表示业务目标通过验收。

正常结束时附带已确认的最后回复摘录（最多 2048 个字符，截断有标记）。若执行中接收了额外输入，或执行失败、取消、受输出限制或中断，则只报告状态。普通用户对话不建立回报关系。重启恢复时，已领取但未结算的执行可回报中断，不重跑原任务。

投递需要原插件仍启用、Bot 可用且仍选中原分支、项目授权仍有效。撤权时清除未完成的回报关系，重新授权不会补发。已经入队的回报不会撤回。
