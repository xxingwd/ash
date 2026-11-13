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
- no QR login, no token exchange, no credential storage;
- no public inbound endpoint and no media upload/download;
- no group, proactive, typing or lifecycle-call promises.

## Getting the Bot token

Use an existing iLink Bot session to obtain the Bot token and Bot account id.
Ash does not start a QR login flow. Put the token in an environment variable and
reference only that variable name in the channel configuration:

```bash
export ASH_WEIXIN_BOT_TOKEN='...'
```

The variable must contain a non-empty token whenever the Weixin worker starts.
The token is sent as `Authorization: Bearer <token>` and is never written to the
channel configuration, delivery records or logs. Changing the environment
requires a process restart. An existing binding's transport, including the token
environment-variable name, is immutable. To change that reference, delete the old
binding and create a replacement, keeping all enabled bindings on that account
consistent. Reconcile replaces the worker when the resulting account transport
changes; route-only edits do not reload credentials.

## Configuration

`ChannelTransport::Weixin` has exactly two fields:

```json
{
  "kind": "weixin",
  "bot_token_env": "ASH_WEIXIN_BOT_TOKEN",
  "bot_id": "<iLink Bot account id>"
}
```

The API endpoint is fixed to `https://ilinkai.weixin.qq.com`. There is no
persisted base URL or arbitrary endpoint override.

A complete channel binding looks like:

```json
{
  "id": "wechat-direct",
  "name": "WeChat direct",
  "bot_id": "<Ash SessionId of the Bot>",
  "transport": {
    "kind": "weixin",
    "bot_token_env": "ASH_WEIXIN_BOT_TOKEN",
    "bot_id": "<iLink Bot account id>"
  },
  "conversation": "<sender from_user_id>",
  "allowed_senders": ["<sender from_user_id>"],
  "enabled": true
}
```

`conversation` and `allowed_senders` are exact, case-sensitive identities. The
App, not the adapter, authorizes every inbound input: the message's
`conversation` must equal the channel's `conversation`, and its `sender` must be
one of `allowed_senders`. A mismatch is skipped by the long-poll worker rather
than treated as an Agent request.

For a direct chat, the adapter sets both `conversation` and `sender` to the
platform `from_user_id`. Configure that exact value. Messages carrying a
non-empty `group_id` are skipped because one configured direct conversation
cannot safely address a group; group delivery is not claimed here.

## Inbound behavior

One long-poll task runs per iLink Bot account, shared by enabled channel
bindings owned by different Ash Bots. Each Ash Bot has at most one channel,
including disabled bindings. Bindings on the same account must use the same transport credential
references. The host is the sole lifecycle owner: route additions, removals and
metadata edits update the worker's route snapshot without interrupting its
in-flight long poll or resetting its account cursor. Changing the account
transport replaces the worker; disabling or deleting all its channel bindings
stops it. Each input uses the latest route snapshot and is routed only to the
exact matching `conversation`; unbound conversations are skipped, never
broadcast.

`channel.enabled` controls inbound collection. Pausing the Ash Bot does not
close its account connection: enabled channels still receive and persist inputs
for later processing, while Bot execution and outbound delivery remain paused.

Each request sends:

- `AuthorizationType: ilink_bot_token`
- `Authorization: Bearer <token>`
- `X-WECHAT-UIN: base64(decimal random uint32)`
- `iLink-App-Id: bot`
- `iLink-App-ClientVersion: <0x00MMNNPP as decimal>`
- JSON body `{ "get_updates_buf": "<cursor>", "base_info": { ... } }`

The response cursor (`get_updates_buf`) is stored durably per account, identified
by `weixin:<iLink Bot account id>`, not by channel id or token environment name.
Deleting a channel or rotating its credential reference does not reset the
account cursor. The worker advances it with a compare-and-set only after every
accepted message in the batch has been persisted (unsupported, unbound or
unauthorized inputs are deliberately skipped). If persistence is interrupted,
the cursor is not advanced; the platform replays the batch and the App's
channel-input deduplication returns the existing message for the same external
id.

Either `ret == -14` or `errcode == -14` means the account session is paused,
including `{ "ret": -1, "errcode": -14 }`; the worker waits one hour before
polling again. Other transport errors use bounded exponential backoff. A missing
or empty token, or a fatal request rejection such as HTTP 401/403, is logged once
without the token value. The worker then makes no more requests and waits for
host cancellation rather than exiting into a restart loop. Correct the
credential environment value and restart the process. To use another environment
variable name, delete and recreate the affected bindings with consistent account
transport references; reconcile replaces the worker when that transport changes.
Editing route metadata does not restart a disabled account connection.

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

Skipped messages are not errors. They are ignored so they cannot block the
durable cursor. A `Forbidden` result from the App (conversation or sender not
authorized) is also skipped deliberately. If the App rejects persistence
because a channel was disabled during the batch, the cursor stays in place;
the retry uses the host's current routes and skips that removed binding. Pausing
the Ash Bot does not prevent durable inbound collection.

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

- The adapter does not implement QR login, token refresh, `notifyStart` /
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
