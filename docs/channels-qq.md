# QQ 官方机器人通道

QQ 通道使用腾讯官方机器人开放平台的 **WebSocket 网关**接收 `GROUP_AT_MESSAGE_CREATE` 与
`C2C_MESSAGE_CREATE`，通过官方 OpenAPI 发送被动文本回复。它不暴露入站签名 Webhook，
也不使用任何非官方个人号协议、群控或注入方案。

## 配置

```json
{
  "id": "qq-main",
  "name": "QQ 群",
  "bot_id": "<Bot SessionId>",
  "transport": {
    "kind": "qq",
    "app_id": "<AppID>",
    "app_secret_env": "ASH_QQ_APP_SECRET"
  },
  "conversation": "group:<group_openid>",
  "allowed_senders": ["<member_openid>"],
  "enabled": true
}
```

- `conversation` 必须精确匹配一种路由：
  - `group:<group_openid>`：只接收该群的 @机器人 消息；
  - `c2c:<user_openid>`：只接收该用户与机器人的单聊消息。
- `allowed_senders` 是平台 OpenID 的精确白名单：群聊使用事件的
  `author.member_openid`，单聊使用 `author.user_openid`。两者不做名称、昵称或前缀匹配。
- `app_secret_env` 只保存环境变量名，密钥不进入数据库、日志或浏览器。
- 一个通道对应一个 Bot，每个 Bot 也最多一个通道（停用仍占用绑定）。同一个 QQ AppID 的
  启用通道可分别属于不同 Bot，共用一个 WSS receiver，按事件的
  `conversation` 精确分流到对应绑定；未绑定的群/用户正常跳过，绝不广播到其他通道。
  同账号的绑定必须使用相同的 `app_secret_env`，且同一会话不能重复绑定。
  如需上下文隔离，应给不同会话绑定不同 Bot，不要依赖发送人白名单隔离共享上下文。

通道宿主随 `ash web` 启动，以 QQ 账号为单位维护连接。通道名称、白名单、路由增删及
单个通道的启停通过 watch 热更新，不重建账号连接，也不清空同一进程内存中的
`session_id` 或已确认处理的 `seq`（入站成功持久入队后才推进；明确拒绝或跳过也会确认）。
仅账号 transport 改变，或该账号已没有启用通道时，才停止旧 worker；再次启动时
建立新会话。非交互 `run` 不建立平台连接。

暂停 Bot 不会关闭入站连接：启用的通道仍持久接收并排队，但暂停期间不执行 Bot、也不
投递其 outbox。禁用通道才停止接收该路由；同账号其他启用路由不受影响。

已有绑定的 transport（包括 `app_secret_env`）不可修改。需要更换凭证环境变量名时，删除旧
绑定再创建替代绑定，并保持同账号启用绑定的引用一致；只修改环境变量值则重启进程使其
生效。缺失/空凭证、令牌服务拒绝与连接错误均采用 1/2/4/8/16/30 秒退避重试，直到恢复或
宿主取消；QQ 不采用微信永久鉴权错误的停用等待策略。

## 官方端点

实现固定使用当前官方域名，不接受用户填写任意 API/WebSocket 主机：

| 用途 | 方法与地址 |
| --- | --- |
| 获取访问凭证 | `POST https://api.bot.qq.com/app/getAppAccessToken`，JSON `{ "appId", "clientSecret" }` |
| 获取网关 | `GET https://api.bot.qq.com/gateway`，`Authorization: QQBot {access_token}` |
| 群聊回复 | `POST https://api.bot.qq.com/v2/groups/{group_openid}/messages` |
| 单聊回复 | `POST https://api.bot.qq.com/v2/users/{user_openid}/messages` |

`access_token` 默认有效期 7200 秒；worker 在到期前 60 秒刷新。发送时同样使用
`Authorization: QQBot {access_token}`。旧文档中的 `bots.qq.com` / `api.sgroup.qq.com`
是官方 SDK 的历史别名，不作为配置项暴露。

平台返回的网关地址只接受 `wss://*.qq.com`（443 端口、无 userinfo）；不会降级到 `ws://`
或连接任意第三方主机。生产 HTTP 客户端只允许 HTTPS、不跟随重定向；token、网关与
发送响应体都限制为 64 KiB。测试替身通过私有构造函数使用本地回环地址，生产路径没有该入口。

## 网关生命周期

1. 取 token，调用 `/gateway` 得到平台 WSS 地址。
2. 连接后处理 `op 10 Hello` 的 `heartbeat_interval`（毫秒），发送 `op 2 Identify`：
   - `token`: `QQBot {access_token}`
   - `intents`: `GROUP_AND_C2C_EVENT`（`1 << 25`）
   - `shard`: `[0, 1]`
   - `properties`: `$os` / `$browser` / `$device`
3. 收到 `READY` 保存 `session_id` 与 `s`；之后按周期发送 `op 1 Heartbeat`，
   `d` 为最后处理的 `s`。`op 11` 为 ACK。
4. 断线后若仍有内存会话，发送 `op 6 Resume`（token、session_id、seq）。连接显式区分
   Identify、Resume 和 Ready 阶段：平台在 `RESUMED` **之前**补发的事件也会按最新路由
   持久入队，成功后才推进 seq；`RESUMED` 结束恢复阶段。恢复期间的路由热更新不会
   把 Resume 退回到 Identify。
5. `op 7 Reconnect`：保留会话，关闭连接并按 1/2/4/8/16/30 秒指数退避重连。
6. `op 9 Invalid Session`：丢弃 session_id 与 seq，重新 `Identify`。
   close code `4004` 丢弃 token；`9001` / `9005` 丢弃会话。
7. token 与网关 HTTP 请求各自有 30 秒总超时（包含读取响应体），WSS 连接超时 15 秒，
   等待 Hello 超时 15 秒。Identify/Resume 的鉴权 deadline 为独立的 30 秒，不等待
   下一次心跳 tick；网关写入超时 10 秒。
8. 心跳连续一个周期未收到 ACK、鉴权未完成或上述阶段失败都会关闭当前连接并重试；
   退避上限 30 秒，由通道宿主的取消令牌随时终止。

序号不落盘：平台不承诺持久事件历史，进程重启后新建会话，不伪造无法恢复的 `seq`。
只有**同一次进程内的长连接重连**才使用 Resume 补发。平台断线期间的事件可能丢失，
这是协议边界，不是宿主可以补足的保证。

## 入站语义

- 只接受 `message_type == 0` 的文本消息（兼容平台数字或字符串 `"0"`）；平台省略
  `message_type` 时，仅当
  `content` 存在且没有 `attachments`、`ark_data`、`msg_elements` 才按文本处理。
  `author.bot == true`、空正文、缺少
  `group_openid` / `member_openid` / `user_openid`、未知事件类型直接跳过。
- 群消息的 `content` 由平台保证已去掉 @机器人 前缀；实现仍会 `trim`。不会解析
  `mentions` 或把 @ 文本当作指令。
- `external_id` 使用事件 `d.id`（消息 ID）。`reply_context` 只保存原始事件时间戳；
  群聊/单聊类型直接由精确 conversation 路由决定：

  ```json
  {"created_at":"2026-07-21T10:00:00+08:00"}
  ```

  该 JSON 完全由事件推导，重复推送得到完全相同的指纹，因此
  `(channel_id, external_id)` 的 App 幂等可以安全折叠平台重推。
- 先调用 `App.receive_channel` 持久入队，**成功后才推进网关 `s`**。权限拒绝
  （`Forbidden`）、通道禁用（`Busy`）、重复身份冲突、超限等永久拒绝会记录并跳过，
  同时推进序号，避免单个坏事件永久堵住连接；除此之外的错误均保留序号并重连，
  包括数据库 `Storage`、IO、`Overloaded`、`StorageUnavailable`、`OutcomeUnknown`。
  不会因为基础设施错误未列入暂时错误白名单而误确认消息。
- 每条事件按 watch 中最新的 conversation 绑定分流，取得该路由的快照后再调用 App，
  不持有 watch 借用跨越数据库等待。未绑定会话正常跳过，绝不广播。
- 入站不会启动已暂停的 Bot；暂停期间仍持久排队，执行与出站投递授权仍由原有 Runtime
  决定。通道禁用后不再接收该路由；只有账号全部路由禁用才停止整个 worker。

## 被动回复与发送结果

QQ 被动回复受平台窗口和次数限制：

| 会话 | 窗口 | 每条入站消息最多回复 |
| --- | --- | --- |
| 群聊 `group:` | 5 分钟 | 5 次 |
| 单聊 `c2c:` | 60 分钟 | 4 次 |

发送请求体固定为：

```json
{
  "content": "<文本>",
  "msg_type": 0,
  "msg_id": "<入站事件 d.id>",
  "msg_seq": 1
}
```

- `msg_id` 是原始入站消息 ID，不是投递 ID。
- `msg_seq` 来自 `ChannelDelivery.sequence`：存储按 `input_id` 分配
  `max(sequence)+1`，群聊上限 5、单聊上限 4；同一入站消息的多次回复不会复用同一序号。
  超出范围在本地直接失败，不发出请求。
- 发送前检查 `reply_context.created_at` 的被动窗口；已过期直接 `Failed`，不调用平台。
  时间戳缺失或无法解析时交给平台判定，不做猜测性重写。
- 平台成功响应中的 `id` 作为 `receipt`；HTTP 2xx 但响应体带非 0 `code` 视为明确拒绝
  （`Failed`）；没有 `id` 也没有错误码时视为 `Unknown`，因为无法确认平台已创建消息。
- `4xx`（含 400、401、403、429）是确定拒绝，记为 `Failed`，不自动重发；
  `408`、`5xx`、连接失败、超时是结果未知，记为 `Unknown`。只有人工显式
  `retry-unknown` 才允许承担重复送达风险；`Failed` 重试仍使用相同 `msg_id`/`msg_seq`，
  保留平台可用的去重身份。但不承诺跨平台去重窗口的 exactly-once 或 at-most-once，
  对结果未知投递的人工重试仍可能重复送达。
- token 获取失败发生在发送之前，记为 `Failed`（确定未发送），不会产生 `Unknown`。

发送只支持纯文本；不发送 Markdown、ARK、图文卡片、键盘、媒体、主动消息或
`event_id` 被动回复。需要这些能力时应作为独立扩展，不要在本适配器里猜字段。

## 依赖与集成

`ash-web` 需要：

```toml
chrono.workspace = true
tokio-tungstenite = { version = "0.29", features = ["rustls-tls-webpki-roots"] }
```

`tokio-tungstenite` 0.29 与 `Cargo.lock` 一致；默认特性不含 TLS，`rustls-tls-webpki-roots`
用于 `wss`。`reqwest` 复用宿主构建的受限生产 HTTP 客户端。

宿主接线：

- `channels::start_inbound` 的 reconcile 按 `ChannelTransport::account_id()` 分组，
  对同 QQ AppID 的全部启用绑定建立 `watch::Receiver<Vec<ChannelConfiguration>>`，调用
  `qq::receive(app, routes, cancellation)`。同 transport 的绑定配置热更新到 watch；
  transport 改变或账号无启用绑定时才取消旧 worker，不因其他路由的元数据修改丢失会话。
  Bot 暂停不移除其入站路由。
- `channels::deliver` 对 `ChannelTransport::Qq` 调用
  `qq::deliver(client, delivery, configuration)`；发送错误分类写入既有 outbox 状态机。
- 不需要为 QQ 注册 HTTP 路由；不存在 `/channels/qq/...` 回调入口。

## 测试覆盖

- 群/单聊事件字段映射、`author.bot` 与非文本拒绝、精确 conversation 路由。
- `reply_context` 从事件时间戳稳定生成，重复推送指纹一致。
- 5 分钟 / 60 分钟被动窗口与 5 / 4 次回复配额。
- 网关 URL 必须为 `wss://*.qq.com`、443、无 userinfo；OpenID 路径转义。
- 本地 HTTP 替身验证 token 请求、`QQBot` 头、`msg_id`/`msg_seq` 请求体和回执。
- 4xx → `Failed`、5xx/无回执/连接失败 → `Unknown`、过期与超配额不发请求。
- 本地 WebSocket 替身验证 Hello → Identify → READY → 入站持久化 → 断线 →
  Resume 携带同一进程内已确认入站持久化成功后的内存 `seq` → 群/单聊补发 → `RESUMED` 的真实顺序。
- 恢复阶段入队失败不推进 seq；另一路由元数据热更新后再次 Resume 仍携带旧 seq。
  已知业务拒绝与数据库/IO 等基础设施错误明确区分。
- Resume 发出后、补发开始前更新另一路由名称并加入新路由，连接保持同 session 且新路由
  正确接收补发；未绑定路由跳过。鉴权 30 秒 deadline 不依赖 120 秒心跳。

测试不会请求真实平台 token，不登录 QQ，也不向真实联系人发送消息。真实联调仍需要用户
自己的机器人 AppID/AppSecret、平台准入以及群/单聊场景权限。
