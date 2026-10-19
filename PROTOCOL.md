# Ash Web 协议 v1

状态：2026-10-16 已实现 Copy / Fork、完整状态订阅和 Undo 删除，Rust DTO 与生成的 TypeScript 契约一致。任务及验收见 [todo.md](todo.md)。不保留旧客户端兼容分支，前后端必须一起替换。

本文只规定网络边界。领域、事务和复制规则见 [DESIGN.md](DESIGN.md)，不在网络层建立另一套业务状态机。

## 1. 传输与身份

一个应用 WebSocket，路径 `/rpc`，信封采用 JSON-RPC 2.0。PTY 使用独立连接，文件 / Git / 宿主设置保留资源接口和同源检查。初期为本地单用户宿主、多个客户端，不宣称多租户。

客户端发送 request，服务端返回 response 或 `event` notification。request id 只关联一次网络调用；SessionId / TurnId / EntryId 是业务身份；subscription_id 只标识本连接的观察。连接重建后不复用旧订阅。

参数使用具名对象。服务端按标准处理字符串 / 整数 / null request id、解析错误和 batch；业务方法必须带 id，没有 id 的业务 notification 不执行、不响应。Ash 自己只发单条 request，不为初期业务设计 batch 编排器。

每个文本消息是一份完整 JSON-RPC 对象或标准 batch。WebSocket 分片交给库处理；不自研大消息拼接、command/result 信封、ack、网络序号、事件重放或异步操作回执。

Rust DTO 放在 ash-web，明确转换为公开视图，排除 API 凭据、私有 continuation、任务与内部资源。TypeScript 由 Rust 契约生成。业务 revision / queue_order / history_seq 使用十进制字符串；ID 是不透明 UUID 字符串。

## 2. 普通同步操作

```json
{
  "jsonrpc": "2.0",
  "id": "req-1",
  "method": "session/send",
  "params": {
    "session_id": "session-a",
    "entry_id": "input-a",
    "input": { "content": [{ "kind": "text", "text": "检查这个项目" }] }
  }
}
```

```json
{ "jsonrpc": "2.0", "id": "req-1", "result": null }
```

`result:null` 表示持久入队完成，不等待模型执行，也不等待另一条已接受事件。页面事实由订阅更新；response 不负责构造另一份乐观服务器状态。

浏览器在发送前保存本次提交的 EntryId 和确切输入。同 ID 同请求只确认旧事实，不重复入队；异内容冲突。传输结果未知不能生成新 ID 假装重试。再次主动发送相同正文属于新输入，使用新 ID。

| 方法                                       | 参数与结果                                       | 行为                                           |
| ------------------------------------------ | ------------------------------------------------ | ---------------------------------------------- |
| initialize                                 | `{protocol_version:1}` → `{protocol_version:1}`  | 验证版本，不激活会话；不协商任意业务容量限制   |
| project/list、read、create、rename、remove | 项目身份 / 目录 / 名称                           | 列表完整；remove 只隐藏导航，不删除项目和会话  |
| model/list、model/setDefault               | 模型目录 / 默认模型                              | 不返回凭据                                     |
| session/create                             | session_id、project_id、配置 → null              | 预分配目标身份，提交后成功                     |
| session/read                               | session_id → snapshot                            | 完整公共会话状态；与订阅快照使用同一投影构造   |
| session/entry                              | entry_id → Entry                                 | 单条持久事实，供正常查询和发送身份确认         |
| session/send                               | session_id、entry_id、input、in_reply_to? → null | 来源由宿主确定，同步持久入队                   |
| session/withdraw                           | session_id、entry_id → null                      | 仅撤回未认领、未预留的 Pending 用户输入        |
| session/copy                               | source_session_id、session_id → null             | 全量复制到预分配的新 SessionId，提交完成后返回 |
| session/fork                               | source_session_id、session_id、point → null      | 指定历史前缀复制，提交完成后返回               |
| session/cancel                             | session_id、turn_id → null                       | 取消确切活动 Turn，包含装配阶段                |
| session/stop                               | root_id → null                                   | 停止根范围调度和执行，等待收尾，保留 Pending   |
| session/resume                             | root_id → null                                   | 继续尚未处理的输入，不重跑已处理输入           |
| session/compact                            | session_id、expected_revision → null             | 等待摘要提交完成，失败直接返回错误             |
| session/rename                             | session_id、title、expected_revision → null       | 修改显示名称，名称去除首尾空白且不能为空；不触发执行 |
| session/setModel、session/setMark          | session_id、精确字段、expected_revision → null   | mark 仅为 archived，清标记不激活     |
| session/delete                             | session_id、expected_revision → null             | 停止并永久删除会话及子 Agent、Entry 和 Turn；提交后返回 |
| subscription/subscribe                     | scope → subscription_id、snapshot                | 原子建立完整快照与后续变化                     |
| subscription/unsubscribe                   | subscription_id → null                           | 停止观察，不取消执行                           |

删除 `session/undo`，不提供 Redo、移动消息指针、operation/read 或 stream/ack。完整快照不依赖 session/history、session/pending、session/content 或 collaboration/entries 补齐；这些旧分页 / 正文补读路径与旧 cursor 合约一并删除，避免维护两条页面数据路径。

同一连接可以有多个在途调用，按 request id 关联响应，不保证响应顺序。接收循环不能 await copy / fork / compact / stop 的业务结果。单 writer 保证发送顺序；必要的取消和提交不能被一个长 RPC 的接收等待堵住。复制可能耗时，不通过固定短请求超时把未完成复制伪装成业务失败。

## 3. Copy 与 Fork

Copy 复制所选 Session 的全部持久 Turn / Entry、配置和历史统计，包含 Summary、Pending 与已撤回输入。Fork 只复制所选历史前缀及其实际消费的输入，不复制该位置之后的历史或无关 Pending。两个操作都不更改源会话。

Fork point 是明确的 tagged union：

```json
{ "kind": "before", "entry_id": "input-c" }
```

```json
{ "kind": "through", "entry_id": "output-b" }
```

- before：严格位于该 Entry 之前；“从这里重新开始”选输入的 before。
- through：截至该 Entry，包含它；“从这里分支”使用该位置继续。
- 位置必须属于 source_session_id 的已提交历史；不是 token 偏移或截断 JSON。

初期从无活动 Turn 的源会话复制；有 Pending 不影响 Copy。新会话为独立 root，初始未归档，不自动启用调度。操作不复制执行任务、临时预览、缓存或其他子 Agent；既有跨会话消息是历史来源，不授予对原父子 Agent 的操作权。

目标 SessionId 由客户端在调用前保存。Session 的可选 origin 保存源 ID 与 point（Copy 为 null），用于来源导航和相同创建请求确认。重复相同目标 / 来源 / 位置返回已有结果；冲突返回 Conflict，不因源会话后来追加内容再次复制。没有新的 CopyId 或操作回执。

成功前，事务已经完成目标 Session、Turn、Entry 和内部引用重映射。源 ID 不变，目标内部 Turn / Entry 使用新 ID。大复制允许较久，失败不留下半份可见会话。提交后发布新 Session 概览，进入新会话再建立其完整订阅。

“从这里重新开始”只需调用 fork(before)，打开新 Session，并在本地编辑器填回原输入。不会自动发送，不修改旧输入，不删除源会话。

`session/delete` 校验请求 revision，取消并等待选中会话范围内的活动工作后，事务删除其会话、Entry 和 Turn。其他独立会话的复制历史和通信正文保留，来源引用可能指向已删除记录。每个删除的会话发布 `{kind:"session_deleted",session_id}`；客户端清理对应缓存和订阅，重连时以项目完整快照移除已删除会话。永久删除不提供恢复接口。

## 4. 完整快照与变化

观察范围只保留实际需要的三种：

| scope.kind | 字段       | 完整内容                                       |
| ---------- | ---------- | ---------------------------------------------- |
| projects   | 无         | 所有项目登记、非敏感偏好与后续变化             |
| project    | project_id | 项目信息、所有会话概览与后续变化               |
| session    | session_id | 该会话全部公共事实、当前执行状态和相关协作视图 |

Session 快照包含全部历史 / Pending / 已撤回 Entry、全部 Turn、元数据 / 标记 / 配置、当前活动 / 预览 / 调度 / 停止状态、用量、相关 Agent 概览和真实收发通信记录。协作所需的公共来源身份也在投影内，不让组件再查询拼装。前端按 ID 合并同一事实。

不再拆 session 与 collaboration 两个必需订阅，才能得到一份完整会话。其他 Agent 的完整历史由它自己的 Session 订阅取得；主子切换和固定面板使用同一契约。

示意结果如下，可读占位符实际须传合法 UUID；数组省略具体成员，不代表只返回首屏：

```json
{
  "jsonrpc": "2.0",
  "id": "req-subscribe-1",
  "result": {
    "subscription_id": "sub-1",
    "snapshot": {
      "scope": { "kind": "session", "session_id": "session-a" },
      "projects": [],
      "sessions": [],
      "entries": [],
      "turns": [],
      "previews": []
    }
  }
}
```

snapshot 不带 next_cursor、has_more 或内容引用。entries 含完整公共正文和附件；sessions 含当前会话及相关 Agent 概览。完整不包括私有模型 continuation 和宿主秘密。

建立观察与捕获快照在 Runtime 同一修改顺序内完成。服务端在观察 FIFO 中先遇 Snapshot、再发送该注册之后的变化；旧变化的匹配注册在发布时已经固定。单 writer 按同一顺序发出 subscribe response 和 event，客户端先安装快照，再应用增量。

```json
{
  "jsonrpc": "2.0",
  "method": "event",
  "params": {
    "subscription_id": "sub-1",
    "event": { "kind": "preview", "preview": {} }
  }
}
```

示意省略 preview 字段；具体 DTO 由 Rust 生成。Change 的种类为 project、preferences、session、entry、turn、preview。各项包含直接更新 Store 所需的规范状态，不要求每次收到通知后查询。删除专为 Undo 提供的 history_reset。

preview 是服务端聚合的当前输出展示状态，客户端替换同 ID 预览；最终 Entry 替换对应预览，Turn 终结清理未提交预览。预览合并只在有变化待发时运行，可以按约 50ms 合并；不扫描数据库，不越过持久事实重排。会话订阅不会因为只看首屏而漏掉其他状态。

## 5. 客户端所有权与恢复

客户端只维护一个规范 Store，以及本地草稿 / 未确认输入 / 选择 / 滚动状态。所有组件的订阅由同一位置管理，固定 Agent 面板使用相同入口。相同 scope 的观察可以共享；最后一个使用者退出时释放。

重连后重新 initialize、订阅仍被使用的范围、安装完整快照，然后继续变化。旧连接 / 旧订阅回调不写入新视图。普通 read 不覆盖更晚订阅状态。重连不自动 send、resume、copy、fork 或执行其他业务操作。

不因项目数超过 12 自动淘汰订阅，不因会话数超过 200 隐藏数据，不截取 50 条 Pending / 32 个 Turn，不清理客户端 512 条之外的事实。DOM 按需渲染和批量更新可以优化，不能把 Store 中的事实丢掉。项目标记通过普通状态变化同步；会话只有正常和归档；侧栏显示正常会话，设置中的归档会话提供取消归档和永久删除。

标准 JSON-RPC 错误保留标准码；业务错误使用明确 enum 的 data.kind。传输断开不证明事务失败。send 结果未知时确认原 EntryId；copy / fork 结果未知时确认原目标 SessionId。没查到不能证明旧请求永远不会提交，安全再次提交仍使用原身份。

基础关闭、写入错误和取消按正常连接生命周期处理。不增加网络 replay、通用自动重发或复杂慢消费者协议。首次完整快照不得被旧的出站单消息 / 页面缓存 / scope 数量限制静默截断，或因此反复重连。先满足完整性，再基于实际测量优化；初始化不发布任意配额清单。

## 6. 契约生成与验收

Rust DTO 位于 crates/ash-web/src/dto.rs，分派位于 rpc.rs。修改后执行 `cargo run -p ash-web --example export_protocol`，由锁定的格式化工具生成 web/src/protocol.ts。Rust 契约测试比较生成声明，序列化测试核对实际形状，不能仅改手写 TS。

必须验证完整大快照、快照先于变化、重叠观察顺序、旧连接隔离、主子切换与固定面板重连、同步入队去重、复制 / 分支原子性，以及同连接长 RPC 期间仍能接收控制请求。取消旧的截断 / 淘汰 / Undo / cursor 验收，替换成完整数据和 Copy / Fork 验收。
