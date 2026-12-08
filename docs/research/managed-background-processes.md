# Coding agent 后台命令管理调研

调查时间：2026-12-04。目标是防止 Ash 启动的后台进程失去归属，而非比较沙箱。竞品仅查阅工作区 `tmp/` 一手源码及配套文档，未运行其程序；Ash 行为另做了独立 shell 复验，未改实现。以下路径均相对仓库根目录；`tmp/` 是本地临时素材，不保证随仓库发布。快照 Git HEAD：Codex `970111f6cb62`，OpenCode `d5bb993278fb`，Kimi Code `eb1205c40`，DeepSeek Harness `22ddee3792`。`tmp/claude-code-main` 没有 Git 元数据，其 README 明确称它是 2026-03-31 source-map 暴露源码的**非官方镜像**，不代表当前 Claude Code 或已验证的官方发布版本（`tmp/claude-code-main/README.md:1`）。因此 Claude 结论仅适用于该镜像所示代码。不同项目的“session”与“agent”不必然一一对应。

## 结论先行

- **后台是受管理的生命周期，而不是简单加 `&`。** OpenCode 和 Claude 都有显式后台参数、任务 ID、输出文件及完成通知；Codex 提供可跨工具调用交互的进程会话。转入后台与普通 turn 中断、最终 owner 停止应是不同事件。
- **身份不等于 PID。** 为任务分配独立 ID 并记录 owner 与来源；会话/子 agent 销毁时按明确策略处理。Claude 对子 agent 退出做定向回收；Codex 有会话服务所持有的进程池和单独的全部清理入口；OpenCode 的底层 shell 是 location 范围，session 关联由上层 job 和 tool 维护，不能凭 shell ID 自行推断其会话策略。
- **进程组、进程树是尽力回收，不是隔离边界。** 已 `setsid`、变组、daemonize 或交由外部服务启动的进程可能脱离原来的管理范围；父 shell 正常退出也不能证明所有后代已退出。跨平台语义和非正常崩溃须单独定义、验证。
- **输出读取完成、主进程退出、完整后代回收是三个不同事件。** 限流/截断、输出保留与磁盘配额、继承管道的后代、关闭竞态都需要独立设计；不能仅用“返回 exit code”证明后台任务已消失。

## Codex：unified exec 会话池

- **身份和启动。** `UnifiedExecProcessManager` 持有带锁的进程表；条目有独立 `process_id`、工具 `call_id`、cwd、TTY、environment、session 弱引用及最近使用时间（`tmp/codex/codex-rs/core/src/unified_exec/mod.rs:128`, `tmp/codex/codex-rs/core/src/unified_exec/mod.rs:173`, `tmp/codex/codex-rs/core/src/unified_exec/mod.rs:194`）。manager 位于 session services（`tmp/codex/codex-rs/core/src/state/service.rs:56`），不是仅挂在当前工具调用上。
- **输出和交互。** `exec_command` 接受 yield 与可选 TTY；TTY 受功能开关限制（`tmp/codex/codex-rs/core/src/tools/handlers/unified_exec/exec_command.rs:236`, `tmp/codex/codex-rs/core/src/tools/handlers/unified_exec/exec_command.rs:405`）。后续 `write_stdin` 通过终端会话 ID 和 `chars` 交互/等待（`tmp/codex/codex-rs/core/src/tools/handlers/unified_exec/write_stdin.rs:27`, `tmp/codex/codex-rs/core/src/unified_exec/mod.rs:128`）。输出分别维护待消费与 transcript 的 head/tail 缓冲；单缓冲上限 1 MiB，模型输出还有 token 限制（`tmp/codex/codex-rs/core/src/unified_exec/process.rs:42`, `tmp/codex/codex-rs/core/src/unified_exec/mod.rs:73`）。初次工具调用结束后仍有后台 drain；本地对于后代继续持有输出管道使用有界退出后 drain（`tmp/codex/codex-rs/core/src/unified_exec/process.rs:57`, `tmp/codex/codex-rs/core/src/unified_exec/process.rs:82`）。这不是无限完整日志。
- **取消和回收。** 列表只列未退出进程并返回 item ID、进程 ID、命令、cwd；单独终止会处理已退出但继承管道尚打开的情况，还会防止 ID 复用误删（`tmp/codex/codex-rs/core/src/unified_exec/process_manager.rs:1876`, `tmp/codex/codex-rs/core/src/unified_exec/process_manager.rs:1895`）。另有 drain 进程表、逐一终止的入口；协议分派中 `Interrupt` 和 `CleanBackgroundTerminals` 是不同操作（`tmp/codex/codex-rs/core/src/unified_exec/process_manager.rs:1841`, `tmp/codex/codex-rs/core/src/session/handlers.rs:497`）。进程对象 drop 也调用 terminate（`tmp/codex/codex-rs/core/src/unified_exec/process.rs:700`）。上限 64 是软上限，淘汰时避开正在交互的条目，存在短时超过上限的情况（`tmp/codex/codex-rs/core/src/unified_exec/mod.rs:77`, `tmp/codex/codex-rs/core/src/unified_exec/process_manager.rs:1768`）。此处没有证明所有宿主退出路径都会调用该清理入口。
- **OS 边界。** Unix 新组执行时设置 `process_group(0)`；pipe 终止向组发信号；Windows 路径可用 Job object 或进程级终止（`tmp/codex/codex-rs/utils/pty/src/child_command.rs:259`, `tmp/codex/codex-rs/utils/pty/src/pipe.rs:35`）。源码还有按条件设置 Linux parent-death signal（`tmp/codex/codex-rs/utils/pty/src/child_command.rs:300`）；这些机制不等同于对已脱组、重启或外部服务进程的普遍保证。远端 exec-server 终止是另一条路径（`tmp/codex/codex-rs/core/src/unified_exec/process.rs:243`）。

## OpenCode：location shell + session job

- **身份和归属。** `Shell` 自述为 location-owned、非交互式服务；每次创建一条命令及 shell ID，底层不存 session/message/permission 语义，由调用方关联（`tmp/opencode/packages/core/src/shell.ts:61`）。工具层将 session ID 放到 shell metadata 和环境变量，再以 shell ID 创建 job，并记录 session、shell ID、命令等恢复信息（`tmp/opencode/packages/core/src/tool/plugin/shell.ts:199`, `tmp/opencode/packages/core/src/tool/plugin/shell.ts:239`）。job registry 是进程内、有 scope 的注册表；可恢复后台工作另存 durable notification marker，这**不等于**重启后恢复活进程（`tmp/opencode/packages/core/src/job.ts:172`）。
- **日志、交互与超时。** 显式 `background` 立即返回 shell ID 和输出文件，默认无限时；前台默认 2 分钟，后台转出时清除 timeout；完成通知发回 session（`tmp/opencode/packages/core/src/tool/plugin/shell.ts:23`, `tmp/opencode/packages/core/src/tool/plugin/shell.ts:157`, `tmp/opencode/packages/core/src/tool/plugin/shell.ts:254`）。stdin 是 `ignore`，stdout/stderr 合并写文件；提供按 cursor 读取，非交互式而不是 Codex 的 stdin/PTY 模型（`tmp/opencode/packages/core/src/shell.ts:302`, `tmp/opencode/packages/core/src/shell.ts:208`）。进程内最多保留 25 个已退出记录，文件时间保留策略为 7 天（`tmp/opencode/packages/core/src/shell.ts:30`）。
- **回收。** 前台等待中断会取消 job，job scope 关闭；job 的运行逻辑被中断时移除 shell（`tmp/opencode/packages/core/src/tool/plugin/shell.ts:222`, `tmp/opencode/packages/core/src/tool/plugin/shell.ts:260`, `tmp/opencode/packages/core/src/job.ts:412`）。shell 管理 fiber 持有 scope 至 done；remove 使等待结束，触发 scope 释放；超时先记录结果再独立发起 kill，避免定时器自身被取消而漏掉（`tmp/opencode/packages/core/src/shell.ts:167`, `tmp/opencode/packages/core/src/shell.ts:371`, `tmp/opencode/packages/core/src/shell.ts:442`）。观察到工具链和 location teardown 的 scoped 机制，但未确认每一种 session 删除或宿主崩溃都能回收全部作业。
- **OS 边界。** 非 Windows 用 detached spawn；先向负 PID 组发 SIGTERM，3 秒后升级 SIGKILL，失败回退单进程；Windows 用 `taskkill /T /F`（`tmp/opencode/packages/core/src/shell.ts:309`, `tmp/opencode/packages/util/src/cross-spawn-spawner.ts:358`）。源码专门处理 detached 后代持有管道导致 `close` 不来（`tmp/opencode/packages/util/src/cross-spawn-spawner.ts:469`）。这些均是尽力处理，不能推断脱组后代必然被终止。

## Claude 镜像：agent-owned 本地 shell task

- **身份和输出。** Bash 有 `run_in_background`，返回 background task ID，提示通过文件读输出并等待通知（`tmp/claude-code-main/src/tools/BashTool/BashTool.tsx:241`, `tmp/claude-code-main/src/tools/BashTool/BashTool.tsx:607`）。后台 task 注册时保存 task ID、toolUseId、可选 agentId、命令、状态和 shell handle，并注册 cleanup；退出后更新状态、通知并处理输出缓存（`tmp/claude-code-main/src/tasks/LocalShellTask/LocalShellTask.tsx:182`）。Bash 的 stdout/stderr 直接写同一文件 fd，stdin 为 pipe；不因此推断对模型提供了通用持续交互接口（`tmp/claude-code-main/src/utils/Shell.ts:315`）。
- **中断和退出。** 该快照区分用户提交新消息导致的 `interrupt` 与其他 abort：前者不立即 kill，以便调用方后台化；后台化移除前台超时监听（`tmp/claude-code-main/src/utils/ShellCommand.ts:186`, `tmp/claude-code-main/src/utils/ShellCommand.ts:349`）。子 agent 的 `finally` 调用按 agentId 筛选的 shell 回收，明确意在防止后台 shell 长于 agent；主线程的 agentId 可为空，不能由此推出其与子 agent 同样的退出策略（`tmp/claude-code-main/src/tools/AgentTool/runAgent.ts:844`, `tmp/claude-code-main/src/tasks/LocalShellTask/killShellTasks.ts:48`, `tmp/claude-code-main/src/tasks/LocalShellTask/guards.ts:27`）。
- **边界。** Bash provider 设置 detached，但 kill 调用的是 `tree-kill(pid, SIGKILL)`，不是这里直接调用 killpg；结果立即 resolve，未在此等待树内每个进程确认退出（`tmp/claude-code-main/src/utils/shell/bashProvider.ts:75`, `tmp/claude-code-main/src/utils/ShellCommand.ts:337`）。选择监听 shell `exit` 而不是 `close`，明确允许继承 fd 的孙进程仍在时返回（`tmp/claude-code-main/src/utils/ShellCommand.ts:263`）。后台直接写文件可撑满磁盘，代码每 5 秒检查文件大小并在超限时终止（`tmp/claude-code-main/src/utils/ShellCommand.ts:52`, `tmp/claude-code-main/src/utils/ShellCommand.ts:239`）。树枚举与重父进程、脱组及竞争的覆盖范围没有在本次验证。

## DeepSeek Harness：最接近 Ash 所需的参考

- **显式托管。** `bash(run_in_background: true)` 返回 `jobId`，以调用者 agent 为 owner 并保留调用 ID；进程在注册表完成准入之后才由 starter 创建。无对应管理工具可供 owner 查停时，注册表拒绝启动。管理入口是 `job_list` / `job_output` / `job_kill`（`tmp/deepseek-harness/packages/shell/tool-bash/src/index.ts:262`、`:498`；`tmp/deepseek-harness/packages/jobs/jobs/src/index.ts:56`；`tmp/deepseek-harness/packages/jobs/tool-jobs/src/index.ts:432`、`:540`、`:560`）。默认还支持前台超时后转后台；调用者主动取消前台等待时会停任务，这两者不是一回事（`tmp/deepseek-harness/packages/shell/tool-bash/src/index.ts:298`、`:511`）。
- **按 owner 回收，不把直接子进程退出当成全部回收。** 精确到活的 Agent 实例绑定清理，实例销毁会取消、等待完成并删除其任务；注册表销毁也清理全部任务。生产者取消异常时只可将记录标为失败，源码明确承认可产生孤儿（`tmp/deepseek-harness/packages/jobs/jobs-local/src/index.ts:640`、`:689`）。OS 执行模块等受管范围退出才释放 handle：Linux 探测可用时用用户 systemd scope，Windows 普通命令用 Job Object，回退到进程组／进程树时会警告脱离范围的后代没有回收保证（`tmp/deepseek-harness/packages/subprocess/subprocess-local/src/index.ts:220`、`:237`）。

## Kimi Code：任务面板和默认关闭策略

- `Bash(run_in_background: true)` 将 `ProcessTask` 注册为 detached 并返回 task ID；前台也能继续等待同一个任务或把它转后台。如果注册失败，启动路径会尝试终止已创建的进程（`tmp/kimi-code/packages/agent-core-v2/src/agent/tools/os/bash/bashTool.ts:231`）。模型有 `TaskList` / `TaskOutput` / `TaskStop` / `WaitFor`；预览有上限，完整输出另存，面向 UI 的服务器接口按 session 列出／查询／取消任务（`tmp/kimi-code/docs/en/reference/tools.md:114`；`tmp/kimi-code/docs/en/reference/server-api.md:1295`）。任务列表在线可查不等于活进程可从磁盘重新挂接。
- 会话关闭路径调用 `stopAllOnExit`：默认抑制完成通知后停任务，显式 `keepAliveOnExit` 才跳过。进程任务收到取消发送 SIGTERM，任务管理器等待宽限期后可触发 SIGKILL（`tmp/kimi-code/packages/agent-core-v2/src/session/agentLifecycle/agentLifecycleService.ts:632`；`tmp/kimi-code/packages/agent-core-v2/src/agent/task/taskService.ts:754`、`:818`；`tmp/kimi-code/packages/agent-core-v2/src/agent/tools/os/bash/process-task.ts:58`、`:89`）。这是关闭路径，不是对任意 host crash 或跨平台进程范围的保证。

## Ash 对照与建议

**现状（由并行 Ash 调查提供）：** `ToolContext` 已含 session/turn/part 来源（`crates/ash-core/src/tool.rs:24`）；harness 逐 execution 组装工具（`crates/ash-app/src/harness.rs:198`）。Bash 单次建立进程组和临时文件，正常等待后 disarm，超时/取消针对当前组（`crates/ash-tools/src/bash.rs:73`, `crates/ash-tools/src/bash.rs:160`）。按 turn cancel 和按 root stop 是不同操作（`crates/ash-app/src/app.rs:726`），runtime 已有 Stop/关机入口（`crates/ash-app/src/runtime.rs:1482`, `crates/ash-app/src/runtime.rs:1680`）。项目的手动 tmux 终端被设计为归档/App 关闭后保留（`DESIGN.md:646`），不能直接拿其生命周期当 agent 后台任务语义。

**Linux 独立复验：** 用 Python `subprocess.Popen` 模拟 `bash -c`、新进程组（`process_group=0`）及普通临时文件捕获输出，运行一个 `sleep 0.3` 后写临时 marker 的后台子任务。不传 `nohup`，Bash 返回 0 时 marker 尚不存在，随后才出现，短任务自行退出。它验证 Bash 退出与后代完成可以分离，不是针对 Ash 可执行文件的集成测。Ash 的 Bot 定时脚本已有进程组回收和有界 drain，可参考其思路（`crates/ash-app/src/schedules/script.rs:117`）；其脱组后代测试还需要显式补清该后代（同文件 `:343`、`:385`），不能作为全树回收承诺。

**建议，非现有实现：** `ash-app` 的 Runtime 持有后台任务模块；模型工具与 App 入口共用这个模块，不让 Web、单次 bash 工具或 SQLite 各自维护任务表。最小接口是显式 `bash(background: true)` 返回 `JobId`，以及 list/logs/stop。系统从可信执行上下文绑定 owning Session、root scope、workspace 快照和 turn/part 来源，不接受模型随意传入 owner。不必首版引入 PTY、自动转后台、跨重启续跑或记录活 PID。

- **任务寿命：** 启动确认后可跨 Turn、页面断开或刷新；取消一个 Turn 不影响此前已启动的任务。停止 root、归档或删除 owner 和 App 正常关机时，应先禁止受影响范围的新启动，再停现有任务并等待回收；root 操作覆盖其子 agent。不要把未确认启动、已接管的活任务、命令返回但仍有后代三种情况混为一谈。首版任务完成只更新状态／日志，不默认唤醒模型另起 Turn。
- **进程寿命：** 普通前台 Bash 保留现有超时语义，正常返回时也不留下同组后代；有意长跑的程序通过托管启动，并应以前台模式运行而不是用 `nohup … &` 或让程序自行 daemonize。对于组级停止，先 SIGTERM 再按宽限期升级；释放进程身份前结束对它的发信号操作，不能在重启后根据旧 PID 补杀。进程组只覆盖普通后代；如要求根进程退出或 host crash 后仍强制清理整个受管范围，需要另外评估平台托管，不能把 `systemd` scope 本身等同于绑定 Ash 宿主寿命。
- **验证清单：** 启动和取消／归档并发、Bash 正常先退出、孙进程持有输出句柄、忽略 SIGTERM 与升级、Stop 范围隔离、重复 Stop、输出洪泛与带游标截断、正常关机。进程脱组、宿主强杀以及 Windows/macOS 要单独验，不从 Linux 进程组语义推断。
