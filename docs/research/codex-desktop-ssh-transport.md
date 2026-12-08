# ChatGPT/Codex Desktop SSH message transport

Research date: 2026-12-04. Scope: the SSH remote-project app-server connection, not model-provider traffic or account-based Remote Control.

## Conclusion

In the inspected official **Linux x64 Desktop build 26.1123.101703**, the selected SSH branch constructs a **WebSocket over the byte streams of an SSH command**, not app-server's newline-delimited stdio protocol. The remote command is `codex app-server proxy`; it relays the bytes to the remote app-server's Unix control socket. The app-server performs a WebSocket HTTP Upgrade on that socket, and the RPC messages travel in WebSocket frames. The `ws://codex-app-server/rpc` hostname is a logical WebSocket URL: the inspected client supplies the SSH stream as `createConnection`, so it is not evidence of DNS or a TCP app-server listener for this RPC path.

This is a **static inspection of one distributed build and one selected branch**, corroborated by open-source server code and user reports, not a live SSH capture or a guarantee for other Desktop platforms, versions, or connection modes. The source code and official documentation alone describe capabilities; the Desktop bundle is the evidence for what this client branch actually chooses.

## Direct client evidence: official distributed bundle

OpenAI's [Linux installation documentation](https://learn.chatgpt.com/docs/linux/linux-app#download-the-right-package) links the [official x64 Debian package](https://persistent.oaistatic.com/codex-app-prod/linux/deb/latest/chatgpt_amd64.deb). A read-only inspection of the package identified control version `26.1123.101703`, HTTP ETag `"0x8DF50E6715003B6"`, and SHA-256 `96e9fe1a07d7d818fba7fd01645a5ff8ec4a9bc717cb72028cdf586d98ffa731`. The `latest` URL is mutable; these identify the examined download, not future contents. Locations below are approximate character offsets in extracted `resources/app.asar` JavaScript:

1. `.vite/build/early-bootstrap-916-a10132c76362bf99.js`, around 3,479,844: configured SSH host branch selects/logs `[ssh-websocket-v0] selected app-server transport`.
2. `.vite/build/app-server-host-485-2b0aea17ed8fc939.js`, around 327,862–328,500: `ensureRemoteAppServer` constructs a login-shell bootstrap beginning `nohup <codex> -c features.code_mode_host=true app-server --listen unix:// </dev/null >... 2>&1 &`, unless startup is explicitly skipped. The ellipsis represents omitted log-path and command details, not a literal command to run.
3. Same file, around 332,212 onward: `createSshProxyStream` runs remote `exec <codex> app-server proxy`, with local `ssh -T ...` spawned using piped stdin/stdout.
4. Same file, around 318,512 onward: `connectToRemoteAppServer` constructs a WebSocket for `ws://codex-app-server/rpc`, whose `createConnection` returns the SSH proxy stream.

**Inference from the connected code paths:** WebSocket handshake and frame bytes flow through SSH subprocess stdin/stdout to the remote proxy, then through the control socket. This is not the same thing as spawning `codex app-server` in its default JSONL stdio mode. Static code does not prove a particular connection successfully ran, nor exclude additional SSH channels or forwards for other functionality.

## Server-side corroboration and protocol boundaries

The following links pin the open-source implementation to commit [`113012ddfc2eaedf216227253a0d9881b4fd4a67`](https://github.com/openai/codex/tree/113012ddfc2eaedf216227253a0d9881b4fd4a67); this is a source snapshot, not a claim that it exactly matches the inspected Desktop's remote CLI version.

- The CLI calls `app-server proxy` a byte relay, resolves an optional `--sock` or the default control socket, and invokes the proxy ([command definition](https://github.com/openai/codex/blob/113012ddfc2eaedf216227253a0d9881b4fd4a67/codex-rs/cli/src/main.rs#L635-L644), [socket selection](https://github.com/openai/codex/blob/113012ddfc2eaedf216227253a0d9881b4fd4a67/codex-rs/cli/src/main.rs#L1542-L1551)). [The proxy implementation](https://github.com/openai/codex/blob/113012ddfc2eaedf216227253a0d9881b4fd4a67/codex-rs/cli/src/app_server_proxy.rs) connects to the Unix socket and copies stdin to socket and socket to stdout; it does not convert JSONL to WebSocket.
- [The Unix control socket acceptor](https://github.com/openai/codex/blob/113012ddfc2eaedf216227253a0d9881b4fd4a67/codex-rs/app-server-transport/src/transport/unix_socket.rs#L154-L245) performs a WebSocket upgrade before handing the connection to the WebSocket handler. [Transport selection and default socket path](https://github.com/openai/codex/blob/113012ddfc2eaedf216227253a0d9881b4fd4a67/codex-rs/app-server-transport/src/transport/mod.rs#L67-L163) distinguish Unix and TCP WebSocket listeners.
- [OpenAI's app-server protocol documentation](https://learn.chatgpt.com/codex/app-server#protocol) states that `stdio://` is newline-delimited JSON, `ws://` uses a JSON-RPC message per WebSocket text frame, and `unix://` accepts WebSockets using the standard HTTP Upgrade handshake. It describes supported transports, not which one Desktop selects. Its independent CLI `--remote` example is likewise not evidence of Desktop's chosen path.

Conceptually, for the inspected branch:

```text
Desktop WebSocket client (logical ws://codex-app-server/rpc)
  ↕ HTTP Upgrade, then WebSocket frames over custom stream
local ssh -T stdin/stdout ↔ SSH connection ↔ remote codex app-server proxy
  ↕ raw bytes
remote app-server Unix control socket ↔ WebSocket handler ↔ JSON-RPC
```

## Isolated proxy check

An independent local test used `codex-cli 0.171.0` with an isolated `CODEX_HOME`: it launched `app-server --listen unix://`, sent an HTTP WebSocket upgrade for `GET /rpc` through `app-server proxy` stdin, and received `HTTP/1.1 101 Switching Protocols` on stdout. A subsequent masked WebSocket text frame containing `initialize` received a WebSocket text frame with `id=1` and a result. This verifies the proxy/control-socket exchange in that local setup, **not** a live Desktop or SSH connection.

## Corroborating reports, not first-party confirmation

These reports appear in OpenAI's issue tracker but are user observations, not OpenAI product specifications:

- [Desktop issue #24542](https://github.com/openai/codex/issues/24542) reports a macOS Desktop SSH non-TTY process tree running `codex app-server proxy` alongside `codex app-server --listen unix://` and the default control socket. This supports the process topology in that reporter's environment; it does not itself prove wire framing.
- [Desktop issue #63615](https://github.com/openai/codex/issues/63615) reports an SSH WebSocket `pong_timeout` and a separate successful WebSocket control through `codex app-server proxy`; this is consistent with WebSocket framing, but is a report about another build, not a packet capture here.
- [iOS issue #23102](https://github.com/openai/codex/issues/23102) reports a ChatGPT iOS SSH flow that finally uses `nc -U` directly against the control socket. It is a different client and observed command: do not attribute `nc -U` to the inspected Desktop branch or assume all clients use the proxy.
- [Issue #33750](https://github.com/openai/codex/issues/33750) distinguishes SSH-managed app-server startup from account-based Remote Control daemon management. These are different connection/lifecycle paths; neither a cloud relay nor TCP port forwarding should be inferred merely from the SSH project feature.

## Verification limits

No live Desktop connection, packet capture, authentication flow, or macOS/Windows bundle was tested for this note. The upstream source snapshot may differ from the CLI installed on a given remote. Exact bootstrap arguments, socket ownership, compression, reconnection, and ancillary tunnels can change with versions and settings; confirm the relevant build before relying on them.
