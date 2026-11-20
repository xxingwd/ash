# QQ 官方机器人通道

QQ 通道用腾讯官方 WebSocket 网关接收私聊 `C2C_MESSAGE_CREATE`，通过官方 OpenAPI
发送被动文本回复。它不处理群聊，不暴露入站回调，也不使用非官方个人号协议。

## 配置

在 **Bot → 信息 → 渠道配置 → 添加渠道** 保存 QQ App ID 和 App Secret：

```json
{
  "transport": {"kind": "qq", "app_id": "<App ID>"},
  "credential": "<App Secret>"
}
```

- App ID 和 App Secret 来自 [QQ 开放平台](https://q.qq.com/) 的同一个机器人应用。凭证保存成功不等于网关已连接。
- 任何能在 QQ 上私聊该机器人的用户都可以使用 Bot。
- 正文按正式 QQ 私聊事件解析；`message_type` 可缺省，附件、卡片和引用消息不入队。
- 第一次发私聊文字时创建会话，标题用 `author.username`（缺省则用 `author.user_openid`）。同一 QQ 应用下同一 OpenID 复用会话，内部路由为 `c2c:<user_openid>`，不使用昵称或数字 QQ 号。
- 每个 QQ 应用只维护一条出站 WSS。轮换凭证会重连。暂停 Bot 仍可排队但不执行、不领取投递；移除账号停止收发但不删除历史。
- 此前的群聊历史保留；不再接收群消息，也不会发送旧群聊的待投递记录。

## 官方端点与网关

| 用途 | 方法与地址 |
| --- | --- |
| 获取访问令牌 | `POST https://api.bot.qq.com/app/getAppAccessToken`，JSON `{ "appId", "clientSecret" }` |
| 获取网关 | `GET https://api.bot.qq.com/gateway` |
| 私聊回复 | `POST https://api.bot.qq.com/v2/users/{user_openid}/messages` |

网关查询和回复都使用 `Authorization: QQBot {access_token}`。生产 HTTP 不跟随重定向；平台返回的网关只接受官方 `wss://*.qq.com`（443 端口、无用户名或密码）。

网关 Hello 后用 `GROUP_AND_C2C_EVENT`（`1 << 25`）鉴权：腾讯把私聊和群聊放在同一个订阅位，Ash 会忽略其中的群聊事件。`READY` 后按平台间隔发送心跳；同一进程内的重连可以用最新确认的序号 Resume。入站成功持久化或明确永久拒绝后才推进序号；暂时存储错误会保留序号重连。恢复序号不跨进程持久化。

## 回复

回复使用原始消息的 `msg_id`、每条入站消息单独计数的 `msg_seq`（1 到 4），以及原事件所属私聊。可解析的原消息时间戳超出 60 分钟窗口时不发送。平台明确拒绝记为失败；超时、连接失败或未拿到有效回执记为结果未知，不自动重发。只支持纯文本，不支持主动消息、卡片和媒体。
