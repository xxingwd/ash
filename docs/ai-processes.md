# AI 命令会话

Linux 默认 Harness 提供 AI 自己持有和复用的命令会话，和[用户 Web 项目终端](terminal-integration.md)不共享会话、权限或列表。AI 可在同一个 Bash 或已建立的非 TTY SSH 会话继续提交输入，但不接管终端画面。其他平台尚未提供这组工具。

## 模型接口

| 工具 | 契约 |
| --- | --- |
| `terminal_exec({command, id?, cwd?, background?})` | `command` 必填。省略 `id` 开新会话；`cwd` 省略时用绑定工作区，传入时与一次性 `bash` 的路径规则相同：相对路径以工作区为基准，接受绝对路径，并解析 `..` 和符号链接；目标须是目录。传入 `id` 时不能同时传 `cwd`，只向已有会话提交一行输入。`background` 默认 `false`：提交后短暂收集有界输出；`true` 在宿主接管且输入提交后立即返回。 |
| `terminal_exec({id, close: true})` | 关闭指定会话并回收本地进程树，完成后返回 `closed` 和日志路径。关闭时只传 `id` 和 `close`。传入 PID、已关闭或无权访问的 ID 会报错。 |
| `terminal_list()` | 只列出当前 AI 对话有权操作的受管会话；返回 `id`、会话状态、可用的宿主 `pid`、`launch_shell`、`stdout_path` 和 `stderr_path`。不是宿主进程表，也不列用户的 Web 终端。 |

- `id` 使用现有 [`TerminalId`](../crates/ash-core/src/types.rs#L46)，是复用和关闭的唯一标识。未知、已关闭或不可访问的 ID 不允许继续发输入，不自动新建或切回本地。新会话彼此隔离；同一 ID 保留自己的工作目录、变量和前台程序。
- `terminal_exec` 和 `terminal_list` 在用户可见结果中同时展示 `id` 和已知的 `pid`。`pid` 是 Ash 在执行宿主上持有的会话主进程 PID（例如启动的 Bash 或 PowerShell），不是当前命令或 SSH 远端进程的 PID。会话结束或没有可用 PID 时省略；PID 仅供查看和排查，不作为工具入参或操作依据。
- `agent_terminal` 扩展在模型写第一条命令前，通过 `agent_terminal / launch_shell` 上下文告知新会话将使用的启动路径；只对可识别的 Bash／PowerShell 名称提示对应语法，不猜自定义启动器。两个工具的会话结果都带 `launch_shell`，记录该会话实际启动的可执行文件，不代表谁此刻在读 stdin。全局环境上下文不变。
- **两种 `background` 值都保留会话。** 不拼接 `&`，不把 shell 内部开的后台进程登记成独立任务。`terminal_exec` 返回 `id`、会话状态、`stdout_path` 和 `stderr_path`。`running` 只表示会话存活；返回的输出可能含此前输入触发的内容，不保证某条命令已经退出、SSH 已登录或服务已就绪。
- `command` 是提交给当前输入接收者的一行文本：如果远端 shell 已接管输入，这行就去远端。如果程序正在读 stdin，它也可能把这行当数据。串行写入能防止两次输入交错，**不能判定当前接收者是 shell**。不识别提示符来宣称命令完成，不把结果写成逐命令退出码。
- 现有 [`bash` 工具](../crates/ash-tools/src/bash.rs#L73) 保留独立执行语义，适合需要单次完成结果的命令；它与 AI 命令会话、Bot 定时脚本各自独立。

```text
terminal_exec({command: "pwd", cwd: "subdir"})
→ {id: "2b7cb4c1-5457-46e9-8ec3-73d16129b2e4", pid: 12345, status: "running", ...}
terminal_exec({id: "2b7cb4c1-5457-46e9-8ec3-73d16129b2e4", command: "pwd"})
→ 继续在同一个会话中运行；输出可验证当前目录仍是 subdir
terminal_exec({id: "2b7cb4c1-5457-46e9-8ec3-73d16129b2e4", close: true})
→ {id: "2b7cb4c1-5457-46e9-8ec3-73d16129b2e4", status: "closed", ...}
```

## Linux 配置、限制与验证

- 只在 Linux 的默认 Harness 提供工具，仍由 Profile 决定模型可用的工具。自定义 Harness 不会被额外授予工具。其他平台不注册这两个工具；没有 PowerShell、Job Object 或原生 Windows 验收，不因此改变 App 启动和 Bot 定时脚本的 Bash 配置。
- 新会话默认 `/bin/bash`，可在 Ash 进程环境里设置 `ASH_AGENT_TERMINAL_SHELL`，指定其他能从非 TTY stdin 读取命令的 shell 的绝对可执行路径（不带参数）。只影响新开的 AI 命令会话，和 Web PTY、一次性 `bash`、Bot 定时脚本的配置分开。
- 每 App 最多 16 个受管会话（包括正在启动或回收的会话），每会话最多 8 条排队输入（另有当前写入的一条），每行最多 8 KiB，不允许嵌入 CR、LF 或 NUL。后台只确认写入，不等待输出；默认观测窗口为 200 ms，窗口结束不表示命令结束。写入一旦开始，单个调用超时或取消并不能确定该行是否已送达，宿主不会重发。
- 每个会话从启动起把 stdout 和 stderr 原样写到 `<data-dir>/agent-terminal-logs/<terminal-id>/{stdout,stderr}.log`，不污染工作树。`background: true` 返回两条绝对路径，不等待输出；Agent 用 `read` 读取文件，不必再发一行输入。日志属于整个会话，不按命令切分；命令也可以自行重定向。目录权限为 `0700`，同一宿主账户不是隔离边界。
- 普通调用从文件读取两路各最多 16 KiB 的新增尾部，并推进各自的预览位置；`truncated` 只表示预览截断，不删除或改写磁盘内容。文件在关闭、退出和 App 重启后保留，但不会重建活终端。首版不自动轮转或清理；应留意磁盘占用和日志中的敏感输出，可在终端结束后人工清理。
- 关闭会话、宿主 shell 退出或 Ash 关停时，Linux 会终止并回收该终端的本地进程树。后台任务、使用 `nohup` 或 `setsid` 的进程以及多次派生后被收养的子孙进程都在范围内。其他终端、SSH 远端和由外部服务管理器另行启动的进程不在范围内。
- 每个终端有独立的 Linux 子进程回收器，需要内核支持 `close_range(CLOSE_RANGE_CLOEXEC)` 并可读取 `/proc/thread-self/children`。

验证命令：

```sh
cargo test -p ash-app --lib agent_terminal --locked --offline
cargo test -p ash-app --lib non_tty_ssh_reuses --locked --offline -- --ignored
```

SSH 夹具按需运行，需要本机 `ssh`、`ssh-keygen` 和能接受当前测试账户的 `/usr/sbin/sshd`。夹具生成临时密钥，通过 stdio `ProxyCommand` 建立非 TTY SSH，不监听端口，不连接外部目标。已验证同一 ID 保留远端 shell 状态、断开后输入返回本地 shell、关闭时结束本地 SSH 客户端；不宣称远端独立进程被杀。

参考：[后台进程管理](research/managed-background-processes.md)、[管道／PTY 源码对照](research/ai-terminal-transports.md)、[本机微基准](research/terminal-pipe-vs-pty-benchmark.md)。
