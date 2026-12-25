# AI 命令会话

Linux 默认 Harness 只向获准的角色提供两个命令工具。每次 `exec_command` 都启动独立的 Shell，工作目录和变量只影响本次命令。需要连续执行的脚本可以包含多行。长任务可以一直用管道，只有程序需要交互输入或检测终端时才开 PTY。

## 调用

| 工具 | 输入 | 行为 |
| --- | --- | --- |
| `exec_command` | `cmd` 必填，另可传 `cwd`、`shell`、`login`、`tty`、`yield_time_ms`、`timeout_ms`、`max_output_tokens`、`wait_for`、`notify` | 启动并收集。默认使用管道，stdin 立即 EOF。 |
| `write_stdin` | `session_id` 必填，另可传 `chars`、`yield_time_ms`、`max_output_tokens`、`wait_for`、`close` | 不传 `chars` 或传空串均为轮询。非空字符原样写入 PTY，不补换行。 |

`cwd` 默认使用绑定工作区，可传绝对路径或相对工作区的目录，支持 `..` 和符号链接。进程使用宿主权限，工作目录不提供隔离。

`shell` 可为本次调用指定可执行文件的绝对路径。即使设置了 `cwd`，也不接受相对 Shell 路径。默认传 `-c`，显式设置 `login: true` 后传 `-lc`。所选 Shell 需要支持对应参数，登录配置可能改变环境、工作目录或产生额外输出。

`yield_time_ms` 只控制本次等待。默认持续收集，直到等待结束或进程退出并读完尾部。设置 `wait_for` 后可以提前返回。启动默认 10000 ms，输入默认 250 ms，两者范围均为 250–30000 ms。空轮询默认 5000 ms，范围 5000–300000 ms。超出范围会取边界值。另可设置正整数 `timeout_ms` 限制进程总运行时长，跨调用生效。

```json
{"cmd":"cargo test --workspace","yield_time_ms":500}
```

首次等待结束后若收到 `session_id`，在同一 Ash 会话中用它轮询。下面的 UUID 仅作示例。

```json
{"session_id":"2b7cb4c1-5457-46e9-8ec3-73d16129b2e4","yield_time_ms":15000}
```

- 管道和 PTY 均接受单独一个 `"\u0003"`。管道向命令进程组发送 SIGINT，PTY 写入 Ctrl+C。程序可以捕获或忽略中断。
- `close: true` 强制回收本地进程树，不能同时传非空输入。普通输入写入超时后可能已部分送达，宿主不会自动重发。
- 交互程序可用 `{"cmd":"python3 -q","tty":true,"yield_time_ms":250}` 启动，后续通过 `chars` 显式提交换行。PTY 只保留正常屏幕文本，忽略备用屏幕和终端控制序列，不模拟 TUI。交互回显由程序和终端设置决定。异步输出按收集窗口归属，不能推断每条 REPL 输入的完成时刻。

## 等待输出与完成通知

两种工具都可传 `wait_for`。字符串按字面匹配，`{"regex":"port=[0-9]+"}` 使用 Rust 正则语法。先检查本次尚未消费的缓冲内容，再检查后续输出。命中即返回 `matched: true`，未命中就退出或等到本次等待结束时返回 `matched: false`。不传时省略该字段。不能与 `close` 同用。

模式编译前限制为 4096 字节（字面量按转义后计算）。流式匹配保留最多 16 KiB 的跨读取重叠区，超长正则匹配可能跨出这个范围。处理已截断的历史缓冲时分开检查首尾，不跨省略段拼接。匹配只说明看到了文本，服务可能仍在启动，PTY 的输入回显也会参与匹配。

```js
const server = await tools.exec_command({
  cmd: "npm run dev",
  wait_for: "Local:",
  yield_time_ms: 15000
})
text({ready: server.matched, status: server.status, id: server.session_id})
```

首次收集结束并返回 `session_id` 后，命令才对模型可见并接受 `write_stdin`。每次准备请求时，模型都能看到自己会话的命令状态和待领取的退出结果。交互锁被占用时显示 `in_use`，此时应等待当前操作结束，避免重复轮询。Web 在首次收集期间也可按工具调用查看预览。

`notify` 默认关闭。设置 `notify: true` 后，已返回 `session_id` 的命令在结束且结果仍未领取时，向原会话、原分支发送一次 `command_finished`。运行中的 Agent 在可接收输入的边界获得补充消息，空闲 Agent 由 Followup 唤醒。通知只包含命令 ID 和终态，不带日志，也不消费输出。

直接返回终态、前台轮询已收尾、强制关闭、停止、归档、撤权和切换分支都不会另发唤醒。通知依赖宿主存活，不延长单次 CLI 或 Code Mode 脚本的寿命。重启后保留已提交的消息和未过期日志，进程 ID 不再可用。

## 结果和完整日志

直接调用返回 JSON 文本。Code Mode 直接返回对象，例如 `const result = await tools.exec_command({cmd:"pwd"})`，可读取 `result.output` 和 `result.exit_code`。两个命令工具共用同一个输出契约。脚本可用 `ALL_TOOLS.find(t => t.name === "exec_command").output_schema` 查看公共字段及 `oneOf` 中各状态的必填字段。

| 状态 | 字段与后续操作 |
| --- | --- |
| `running` | `session_id` 和宿主 `pid`，只用前者控制。 |
| `exited` | `exit_code`，非零也返回结构化结果。 |
| `signaled` | `signal` 为终止信号编号。 |
| `timed_out`、`cancelled` | 分别表示达到运行时限、主动关闭。 |

所有正常响应都包含本次合并输出 `output`、绝对日志路径 `output_path`、本次等待耗时 `wall_time_seconds`、`truncated` 和按本次原始字节数除以 4 向上取整的 `original_token_count`。日志的零基半开区间 `[start_byte, end_byte)` 对应本次消费的所有字节，包括预览省略的中段。各调用的区间连续，空输出可以是零长度。

每个命令在后台持续读取，内存待消费缓冲最多保留开头和结尾各 512 KiB。默认预览预算为 10000 个估算 token，另受 Agent 的 64 KiB 序列化结果限制。每次调用只领取新输出，截掉的部分不会重新排队。用 `grep` 搜索日志或用 `read` 按行回读。按字节回读时传 `path`、`start_byte` 和 `end_byte`，不可混用 `offset` 与 `limit`。每次最多 51200 字节，范围必须落在文件内且包含完整 UTF-8 字符。管道日志保留合并字节，PTY 日志保存过滤后的文本。日志写入失败会报错。

Web 展开工具详情时每 500 ms 查询最近 4 KiB 和状态，不推进模型游标。关闭详情会停止查询。已确认的工具结果保留当次观察，不随后台进程改写。

## Linux 配置、限制与验证

- 新命令默认使用 `/bin/bash -c`。可将 `ASH_AGENT_TERMINAL_SHELL` 设为支持 `-c` 的可执行文件绝对路径。默认设置 `TERM=dumb`、`NO_COLOR=1` 和常用分页器为 `cat`。与 [Web 项目终端](terminal-integration.md) 和 Bot 定时脚本分开配置。
- 每个 Ash 会话最多 16 个受管命令，整个 App 最多 64 个。子 Agent 按自己的会话计算。首次收集中、运行中和结束待领取的命令都占名额。会话满时只回收本会话的条目，仅全局满时可跨会话回收。优先回收最久未用且已结束的空闲条目，无法回收时拒绝新建。回收后原 ID 失效，未过期日志仍可回读。相同 ID 的写入和轮询串行，不同命令可并行。
- 进程可跨轮次使用。模型准备上下文时会收到本会话正在运行和已结束待领取的 ID。最终结果只领取一次。停止会话、归档、删除、撤销授权及 App 关停均沿用归属范围清理。重启后不恢复进程。
- 日志目录为 `<data-dir>/agent-terminal-logs/<session-id>/`，权限为 0700，文件名为 `output.log`。新命令启动时按需清理，每个 App 最多每小时一次。清理已回收命令的日志，先删除修改时间超过 7 天的文件，再从最旧的开始将总量降至 1 GiB。仍在运行和结束待领取的命令不参与清理。该限额不限制正在写入的日志。日志和交互参数可能含敏感信息，同一宿主账户不提供隔离。
- 每个命令使用独立 Linux 子进程回收器，要求内核支持 `close_range(CLOSE_RANGE_CLOEXEC)` 并可读取 `/proc/thread-self/children`。回收范围包括脱离原进程组的本地后代。SSH 远端和外部服务管理器启动的独立进程不在范围内。

```sh
cargo test -p ash-app --lib agent_terminal --locked --offline
cargo test -p ash-app --lib non_tty_ssh_reuses --locked --offline -- --ignored
```

第二条需要本机 OpenSSH 和能接受当前测试账户的 `/usr/sbin/sshd`。夹具使用临时密钥和 stdio ProxyCommand，不监听端口。它检查本地 PTY 连接非 TTY 远端 Shell 时的状态复用、断开及本地回收。
