# DeepSeek DSH 的远端数据流调查

调查对象是本机 DeepSeek DSH，而非 Debian distributed-shell 或 TideTerm。`~/.dsh/profiles/web/package.json` 引用 `@deepseek-ai/dsh-base` 和 `@deepseek-ai/dsh-web-app`；本地源码检出位于 `tmp/deepseek-harness`，提交 `22ddee3792402c3e70ec5f86a63c3e3e895a2f60`。以下源码路径均相对于该检出；这是该源码版本的能力和默认组合，不代表已经核实本机正在运行的具体配置。未读取用户会话、凭据或实际配置。

## 结论

**不是所有数据都单向传到远方。**要区分浏览器、运行 Harness 的主机、可选的 SSH 执行机，以及模型 API：

- 浏览器 ↔ Harness Host：浏览器发送用户命令，Host 返回权威状态、历史和实时事件；两端可在同一台机器，也可通过网络相连。这本身不是 SSH 执行功能。
- Harness Host ↔ SSH 执行机：可选 SSH provider 在远端操作文件、启动进程并收回结果；Harness、模型传输、会话存储仍在 Host 上。远端文件和命令效果留在执行机，但按需读取的内容和输出会返回 Host，作为工具结果时还可能进入模型请求。
- Harness Host ↔ 模型服务：请求会发送模型输入及工具相关信息，服务返回模型输出；另外随附配置默认会通过独立字段增量上传规范会话日志。关闭日志上传并不阻止常规模型上下文发送。

## 浏览器和 Host

Host 持有权威业务状态、持久化及变更顺序；浏览器维护状态镜像。用户命令从组件经 Remote 发到 Host，Session 历史、控制状态和 Workspace 增量沿反方向返回（`docs/subsystems/web-client.zh.md:9-20,28-32,40-54,66-75`）。浏览器 Remote 一元调用使用 HTTP POST，逻辑流复用 `/api/remote.mux` WebSocket；文件上传、下载另有精确 HTTP 路由（`packages/client/connection/README.zh.md:30-34`）。

Host 使用 HTTP，配置 TLS 则使用 HTTPS；监听 loopback 与监听某个网络接口有不同暴露范围，非 loopback 未配置 TLS 时仍是明文 HTTP（`docs/subsystems/web-server.zh.md:5,55-78`）。认证方面，启动 token 换取绑定 authority 的签名 cookie，Host RPC 和 WebSocket 都要求认证；Cookie 仅在监听器本身使用 TLS 时带 Secure（`packages/client/connection/README.zh.md:41-43,49`）。浏览器的 Session 显示顺序也有本地保存，不能理解为浏览器完全无状态（`docs/subsystems/web-client.zh.md:50-54`）。

## 可选 SSH 远端执行

SSH provider 是为 headless 或自定义组合提供的文件系统、子进程与沙箱实现，不是把整个 Harness 搬到远端（`packages/ssh/README.zh.md:10-12,23-29`）。文件身份、进程 cwd、可执行文件及工作区根都以 SSH 主机为准（`docs/subsystems/ssh.zh.md:5-11`）。因此执行位置在远端，文件读取、写入请求和结果以及进程输入、输出跨连接双向传输；不是把整个项目自动上传。是否将具体读出的内容提交给模型，取决于具体工具调用和模型请求。

管理 RPC 使用远端 helper 的 SSH exec 流；stdin、stdout、stderr、终端和可选控制流使用分别认证、经 SSH 转发的 Unix socket，各流独立 SSH 窗口但共享底层连接带宽与故障（`docs/subsystems/ssh.zh.md:13-17`）。helper 部署由运维方控制，配置引用已有 OpenSSH host alias、用户、密钥与 known-host 配置，并验证远端 helper 摘要（`docs/subsystems/ssh.zh.md:31-60`）。连接丢失使活动操作失效，不自动重放可能已经执行的操作（`docs/subsystems/ssh.zh.md:19-23`）。**普通 Web 工作区视图不会因替换 provider 自动支持远端**，需要单独集成（`docs/subsystems/ssh.zh.md:25-27`）。

## 存储与凭据

会话真源是 Host 的追加事件日志；随产品提供 JSONL 持久化 provider，`flush` 才是崩溃持久性屏障（`docs/subsystems/persistence.zh.md:5-11,67-85`）。SSH 文件执行不改变这一归属（`docs/subsystems/ssh.zh.md:5`）。UI 读取的是 Host 日志的窗口和投影，不等于所有日志在浏览器长期保存（`docs/subsystems/web-client.zh.md:40-48,66-71`）。

模型凭据由 Host 的 credentials provider 解析，设置中携带引用而非密钥；配置界面读取凭据状态时不返回值（`docs/subsystems/credentials.zh.md:5,18-35`）。本地 provider 管理 `$DSH_HOME/.credentials.yaml`，也可从进程环境和其他 env 层解析（`packages/credentials/credentials-local/src/index.ts:1-9`）。这不意味着用户通过浏览器设置凭据时凭据不会经过浏览器到 Host 的传输；也不应将模型凭据与 SSH 使用的 OpenSSH 身份混为一谈。

## 模型请求和日志上传

DeepSeek 适配器序列化 system、messages、工具及工具结果（`packages/llm/llm-deepseek/src/serialize.ts:90-168`），向 `/messages` 发起请求并加入扩展（`packages/llm/llm-deepseek/src/adapter.ts:118-148`）。因此本地运行 Harness 并不意味着模型上下文不离开主机；通过配置的网关时也要考虑网关可见性（`apps/cli/reference/README.zh.md:141`）。

此外，随附 profile 默认启用 `dsh_session_log`：在带存活 session ID 的官方 DeepSeek 请求中，按已确认水位增量发送完整规范事件后缀，默认单次字段上限 8 MiB；它是模型输入同级字段，不是 `messages` 的一部分（`packages/session/session-log-deepseek/README.zh.md:10-12,25-42,51-60`）。可在 Web「设置 → 通用」关闭或设 `enabled: false`；重新开启会继续发送未确认的后缀。它与 OpenTelemetry 反馈上传是独立设置（同文件 `:33-35`）。这只是该版本随附 profile 的默认，不能据此断言当前实例正在上传或服务端如何保存和使用数据。

## 验证范围

静态阅读上述第一方源码及其随仓库文档，没有启动服务、连接 SSH、抓包或读取个人数据；未验证实际部署参数、网络路径和服务端数据保留政策。
