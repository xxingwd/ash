# AI 命令执行中的管道、PTY 与 SSH：源码调查

调查时间：2026-12-04。仅静态阅读工作区 `tmp/` 检出，未启动项目、运行测试、连接 SSH 或抓包。路径相对本仓库根目录；`tmp/` 是临时素材，不保证随仓库分发。Codex 快照 `970111f6cb62`、DeepSeek Harness（DSH）`22ddee3792`、OpenCode `d5bb993278fb`、Pi `d5b3de22d`、jcode `3ec247e`。这里描述所查实现及组合，不能推断用户当前运行的配置、模型实际如何选工具，也不能证明所有操作系统、沙箱或远端失败场景均有相同行为。

## 结论

“AI-only”“SSH”“状态可复用”和“PTY”是不同维度。DSH 的普通 bash/pwsh 每次新建非 PTY 子进程；另有按 Agent 复用的 persistent bash/pwsh，它们确实用 PTY 和命令标记。SSH provider 同时支持这两种执行：OpenSSH 控制连接本身禁用终端，但远端 helper 可另外创建 PTY。Codex 则默认非 TTY，按请求可切换 PTY；返回进程 ID 可继续读取，不意味着持久 shell 状态或 stdin 一定可写。OpenCode 的模型 shell 与终端服务也是不同路径。

## DSH：普通工具与持久工具

- **普通 bash/pwsh 是每次调用一个 shell，不靠 PTY 分隔命令。** Bash executor 构造 `bash -c <command>`，PowerShell executor 构造 `pwsh -Command`；两者均通过 `ctx.subprocess.spawn`，stdin 在指定数据时输入否则 ignore，stdout 和 stderr 分别 collect（`tmp/deepseek-harness/packages/shell/bash-local/src/index.ts:153-165,185-188,259`；`tmp/deepseek-harness/packages/shell/pwsh-local/src/index.ts:188-212,303`）。状态不会因工具调用而保留在一个长活 shell 中；结果由子进程输出与退出状态构成，而非提示符识别。工具上层可让执行转后台并由 job 工具管理，不改变这条传输路径（`tmp/deepseek-harness/packages/shell/tool-bash/src/index.ts:498-514`）。
- **persistent 工具重用真正的终端。** persistent bash 以 `Agent` 为 key 缓存终端 ID，首次按 owner 和工作目录调用 `ctx.terminals.spawn`，同 owner 的命令串行排队；tool 要求调用中有 owner（`tmp/deepseek-harness/packages/shell/tool-bash-persistent/src/index.ts:244-262,400-436`）。PowerShell 同样按 owner 创建（`tmp/deepseek-harness/packages/shell/tool-pwsh-persistent/src/index.ts:267-285`）。终端 backend 调 `ctx.subprocess.spawnTerminal`，设置尺寸和 `TERM=dumb`；本地 provider 通过 `node-pty` 分配（`tmp/deepseek-harness/packages/terminal/terminal-bash/src/index.ts:184-189,198-214`；`tmp/deepseek-harness/packages/subprocess/subprocess-local/src/index.ts:288-307,318-326`）。所以无人工终端参与仍可使用 PTY；当前 backend 的 `dumb` 也不等于没有 PTY。
- **命令边界由应用协议恢复，而非终端 EOF。** Bash 每次产生随机 UUID 的开始/结束标记，单行包装为 `printf`、`eval`、捕获 `$?`、再输出结束标记和状态；读取 scrollback 查完整状态行（`tmp/deepseek-harness/packages/shell/tool-bash-persistent/src/index.ts:66-102,317-342,371-373`）。初始化以 `stty -echo; set +H` 禁止 echo 和历史展开（`:270-278`）。PowerShell 使用类似 nonce 与 `Invoke-Expression`，并针对 PSReadLine 回显锚定和清理输出（`tmp/deepseek-harness/packages/shell/tool-pwsh-persistent/src/index.ts:65-70,73-99,106-122`）。cwd、变量等状态才得以在同一个 shell 进程中延续；但后台输出仍可混入共享流，标记不是独立 stdout/stderr 通道或隔离边界。
- **完成不总等于正常结束标记。** Bash 若 shell 已退出，或终端证明再次读 stdin 而标记尚未出现，会返回退出信息或部分输出；超时/取消重置 shell（`tmp/deepseek-harness/packages/shell/tool-bash-persistent/src/index.ts:323-331,350-389`）。pwsh 也有对应分支（`tmp/deepseek-harness/packages/shell/tool-pwsh-persistent/src/index.ts:365-400`）。因此不能把此包装视为任何交互程序、任意控制字符或后台并发输出都能可靠归因的协议；本次没有运行实测。
- **组合不同，不能笼统说 DSH 默认某一种。** Web `standard` preset 选择普通 bash 或 pwsh，按平台禁用另一种（`tmp/deepseek-harness/packages/bundle/web-app/presets/standard.patch.yml:21-26`）；`minimal` preset 则隔离 terminals 并选择 persistent bash 或 pwsh（`tmp/deepseek-harness/packages/bundle/web-app/presets/minimal.patch.yml:34-49,60-68`）。这是仓库配置，不证明当前实例选了哪个 preset。

## DSH：SSH 是外层传输，不决定远端进程是否 PTY

OpenSSH 管理连接启动带 `-T`、`-M`，helper 的 stdin/stdout/stderr 是 pipe，RPC 使用 stdin/stdout（`tmp/deepseek-harness/packages/ssh/ssh/src/index.ts:299-309`）。这里的 `-T` 禁用 **SSH exec 会话的终端分配**，并不阻止远端 helper 自己分配 PTY。

`subprocess-ssh` 普通 `spawn` 向 helper prepare，连接各独立流之后再 start；stdout/stderr 独立，stdin/control 按请求接入（`tmp/deepseek-harness/packages/ssh/subprocess-ssh/src/index.ts:114-147,274-281`）。`spawnTerminal` 在同一 prepare 请求中显式传递 terminal 大小、类型和 activity 选项，连接 terminal 输出流，输入、resize、信号等用 RPC（`:284-320`）。helper 等各数据端点连接，再依据是否有 terminal 参数调用远端 `spawnTerminal` 或普通 `spawn`，后者分别接 stdout/stderr（`tmp/deepseek-harness/packages/ssh/ssh/src/helper-processes.ts:146-150,172-208,220-223`）。由此可沿同一 provider seam 在远机执行普通 shell 或 persistent PTY；具体哪些插件被装配仍由组合决定。

管理连接断开时源码将远端结果及清理标为未知（`tmp/deepseek-harness/packages/ssh/ssh/src/index.ts:305-309`）。本次没有验证网络故障时的实际回收或重连表现；也不能将单次 exec 成功、PTY 断开或 shell 退出等同全部后代已回收。

## Codex：单命令进程会话，默认 pipe、可选 PTY

`exec_command` 的 `tty` 缺省为 false（`tmp/codex/codex-rs/core/src/tools/handlers/unified_exec.rs:64-71,104-105`），开启 TTY 还受功能开关约束（`tmp/codex/codex-rs/core/src/tools/handlers/unified_exec/exec_command.rs:236-239`）。本地 unified exec 把 `stdin_open` 设为 tty；非 Windows restricted-token 分支按 tty 选 PTY，否则按 stdin_open 选 pipe / 无 stdin 的 pipe（`tmp/codex/codex-rs/core/src/unified_exec/process_manager.rs:1459-1468`；`tmp/codex/codex-rs/sandboxing/src/spawn.rs:105-138`）。Windows restricted-token 是单独分支，不能直接套用该分支的内部实现（`:55-98`）。

后续 `write_stdin` 对非 TTY 的非空输入只特判 Ctrl-C 为 interrupt，其他输入报 stdin closed；TTY 才写入进程（`tmp/codex/codex-rs/core/src/unified_exec/process_manager.rs:1014-1025`）。进程管理器和 session services 持有进程表（`tmp/codex/codex-rs/core/src/unified_exec/mod.rs:173-203`；`tmp/codex/codex-rs/core/src/state/service.rs:56`），因此一个尚未结束的命令能跨工具调用读取/交互；这不是 DSH 那种将多条独立命令包装后投入同一 persistent shell 的证据。远端 exec-server 与 SSH 桌面链路还有各自边界，不能由本地分支推断其所有默认值。

## OpenCode 对照：模型 shell 与终端分别管理

模型 shell 服务明确是 location-owned、非交互式，每次 create 启动一个命令，合并输出到文件并以 ID/cursor 读取，不持有 session/message/permission 语义（`tmp/opencode/packages/core/src/shell.ts:61-67`）；实际 spawn 使用 `stdin: "ignore"`（`:302-317`）。工具层把 session 与 shell/job 关联（`tmp/opencode/packages/core/src/tool/plugin/shell.ts:199,239`）。另一个 Pty 服务创建交互 shell、设置 `TERM=xterm-256color` 并保存终端 ID、buffer、subscriber（`tmp/opencode/packages/core/src/pty.ts:166-203`），底层 node-pty 支持 write 和 resize（`tmp/opencode/packages/core/src/pty/pty.node.ts:8-26`）。这说明同一产品内存在两条不同服务，不证明某个具体 UI 或插件没有其他终端访问路径。

## Pi 与 jcode：管道也不等于复用 shell

- **Pi** 的普通执行每次 `spawn` 新子进程。部分 shell 配置把命令从 stdin 送入，但写完即关闭；stdout/stderr 走管道并汇入同一个 `onData`，返回单次退出码。可替换的 `BashOperations.exec` 明确允许接远程后端（如 SSH），接口本身没有持久终端句柄（`tmp/pi/packages/coding-agent/src/core/tools/bash.ts:71-94,96-122,138-148`）。
- **jcode** 的普通命令把 stdout/stderr 分开接管道；当调用环境提供 stdin 请求通道时才显式配置子进程的 stdin 管道，并由任务识别读入状态、等待输入回复。这说明一次执行可以用管道做有限交互，并不表示跨多次调用复用 shell。超时可把仍在跑的任务交给后台管理器，返回 `task_id` 和输出文件（`tmp/jcode/crates/jcode-app-core/src/tool/bash.rs:916-939,956-988,997-1015,1112-1122`）。
