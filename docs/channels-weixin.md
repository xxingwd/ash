# WeChat iLink Bot channel

Ash supports Tencent's official **WeChat iLink Bot** protocol (the WeChat
OpenClaw / “小龙虾” integration) as a native channel. This is not WeCom / 企业微信,
not a reverse-engineered personal WeChat client, and not an OpenClaw plugin host.
Ash uses the official API documented by Tencent:

- <https://github.com/Tencent/openclaw-weixin/blob/main/docs/protocol_zh_CN.md>

The adapter is deliberately narrow:

- native HTTPS long polling for inbound text (`POST /ilink/bot/getupdates`);
- native HTTPS text delivery (`POST /ilink/bot/sendmessage`);
- direct, user-originated text only;
- no public inbound endpoint and no media upload/download;
- no group, proactive, typing or lifecycle-call promises.

## Getting the Bot token

Open **Bot → Info → Channel configuration → Add channel**, select WeChat, and use **Scan to connect**.
Scan the official iLink QR code using the WeChat app and confirm on the phone. Ash stores the returned Bot ID
and token on the host; the browser never receives the token.

You can also paste an existing iLink Bot ID and token. Tokens are sent only to the official iLink endpoint as
`Authorization: Bearer <token>` and never returned in account responses. Leave the token blank when editing
an existing account. Reconnecting the same account updates its credential without changing its owner.

## Configuration

The API endpoint is fixed to `https://ilinkai.weixin.qq.com`. There is no
persisted base URL or arbitrary endpoint override.

Save the account under **Bot → Info → Channel configuration**:

```json
{
  "transport": {"kind": "weixin", "bot_id": "<iLink Bot account id>"},
  "credential": "<Bot Token>"
}
```

Anyone who can message the account in WeChat can use the Bot. The first valid
private text creates its session. Within an account, the platform `from_user_id`
is both the route and the display name because iLink does not provide a reliable
nickname in its inbound event.

## Inbound behavior

One long-poll task runs per iLink Bot account, owned by a single Ash Bot.
Rotating the credential replaces the worker without resetting the account cursor.
Removing the account stops polling and preserves session history. Pausing the Ash
Bot keeps the connection open and persists incoming messages, while Bot execution
and outbound delivery remain paused.

Each request sends:

- `AuthorizationType: ilink_bot_token`
- `Authorization: Bearer <token>`
- `X-WECHAT-UIN: base64(decimal random uint32)`
- `iLink-App-Id: bot`
- `iLink-App-ClientVersion: <0x00MMNNPP as decimal>`
- JSON body `{ "get_updates_buf": "<cursor>", "base_info": { ... } }`

The response cursor (`get_updates_buf`) is stored durably per account, identified
by `weixin:<iLink Bot account id>`, not by channel id or token environment name.
Deleting a channel or rotating its credential does not reset the
account cursor. The worker advances it with a compare-and-set only after every
accepted message in the batch has been persisted (unsupported messages or
messages for stale routes are deliberately skipped). If persistence is interrupted,
the cursor is not advanced; the platform replays the batch and the App's
channel-input deduplication returns the existing message for the same external
id.

Either `ret == -14` or `errcode == -14` means the account session is paused,
including `{ "ret": -1, "errcode": -14 }`; the worker waits one hour before
polling again. Other transport errors use bounded exponential backoff. A missing
or empty token, or a fatal request rejection such as HTTP 401/403, is logged once
without the token value. The worker then makes no more requests and waits for
host cancellation rather than exiting into a restart loop. Enter a new Bot Token
in the channel and save to restart the account worker. Editing unrelated route
metadata does not restart a disabled account connection.

Production traffic uses HTTPS only and never follows redirects. Response bodies
are capped at 64 KiB. Requests have deadlines (long polls use the platform's
bounded poll interval plus a margin), and cancellation interrupts in-flight
polls, backoff and the one-hour pause.

### Accepted messages

A platform message is accepted only when all of the following hold:

- `message_type == 1` (user; `2` is a Bot message);
- `group_id` is absent or empty;
- `message_id` (or an item `msg_id` fallback) canonicalizes to a non-empty
  string, whether the platform sent a JSON number or string;
- `from_user_id` is non-empty;
- if `to_user_id` is present, it exactly matches the configured `bot_id`;
- every item is a text item (`type == 1`) with non-empty text;
- the resulting input passes the core input size validation.

The adapter deliberately skips:

- Bot-originated messages;
- group messages;
- image, voice, file, video, tool-call and mixed text-plus-attachment messages;
- empty text and messages without a usable id;
- messages whose identifiers or reply context exceed local persistence limits.

Skipped messages do not block the durable cursor. Temporary persistence errors
leave it unchanged so the platform can replay the batch. Pausing the Ash Bot
does not prevent durable inbound collection.

### Reply context

Every accepted inbound input stores the platform `context_token` in
`ChannelInput.reply_context`. Storage copies it to the delivery record as
`ChannelDelivery.reply_context`. Outbound sending uses that exact token from
the original input; it never reads a Bot-global "latest" token and never
substitutes another conversation's token. This is private reply capability data:
it is not included in browser delivery DTOs or exposed as Agent tool output.
If no token was received, the request
is sent without `context_token`; operators should treat that as a platform
limitation, not as permission to infer one.

## Outbound behavior

The delivery worker claims one pending delivery for an enabled channel and Bot,
then sends:

```json
{
  "msg": {
    "from_user_id": "",
    "to_user_id": "<delivery.conversation>",
    "client_id": "<delivery.id>",
    "message_type": 2,
    "message_state": 2,
    "context_token": "<delivery.reply_context>",
    "item_list": [
      { "type": 1, "text_item": { "text": "<delivery.text>" } }
    ]
  },
  "base_info": { "channel_version": "0.1.0", "bot_agent": "Ash/0.1.0" }
}
```

`delivery.id` is the stable platform `client_id`, so an explicit retry can be
correlated. The success receipt is the platform `message_id` when returned,
otherwise the delivery id. Only native text is sent; empty text and text beyond
the local delivery limit are rejected locally.

Delivery classification:

- HTTP/request failure with an unknown result: `unknown` (never retried
  automatically);
- HTTP 4xx, or a non-zero `ret`/`errcode` from a reachable service: `failed`
  (a known reject);
- HTTP 5xx, an unparseable success body, or a lost response: `unknown`;
- HTTP success with no business error: `sent`.

Error details contain the HTTP status and platform `errmsg`, never the Bot token
or request headers.

## Operational limits

- The adapter does not implement automatic token refresh, `notifyStart` /
  `notifyStop`, typing indicators, `getConfig`, media upload/download, or
  proactive messages.
- Inbound direct text is the only supported message shape. Attachments are not
  passed to the Agent.
- Group conversations are skipped; the official protocol's group fields do not
  by themselves establish safe routing or delivery behavior.
- The API URL is fixed in the binary. Custom or reverse-engineered endpoints are
  outside the persisted configuration contract.
- A channel is only as reachable as the official iLink session and token; Ash
  does not guarantee access to arbitrary personal contacts.
