# 项目终端关键差异整合（BASE-09）

日期：2026-11-15。范围仅限旧 `feat/project-terminals` 分支中与当前实现冲突的 critical 安全/生命周期差异：首帧尺寸、ready、输出流控 ACK、重连和隐藏 detach。本文不把 TERM-01—06 可选增强标为已交付，也不复制旧分支的调查结论。

## 1. 权威与资源身份

- `ash-app` 是终端管理权威：`terminal/list`、`terminal/create`、`terminal/stop` 和 attach 目标查询都经过 `crates/ash-app/src/terminal.rs`。
- `ash-web` 只拥有 attach-client PTY 与 WebSocket 转发；不采用旧分支的 Web 侧 tmux manager。
- 创建必须显式提供 `TerminalId`；重复创建同一存活身份返回既有终端。list 和 attach 只查询存活 tmux session，**不会隐式创建 Shell**。
- 当前 session 名为 `{project}_{terminal}`，tmux socket 名由 canonical data directory 的 UUIDv5 派生，并带私有 `-L` socket。
- 这与旧分支的目录 SHA256 socket、`ash-{project}-{terminal}` 身份不兼容。不自动 rename、kill、import 或复用旧 tmux 资源，也不承诺透明续接。
- 显式 `terminal/stop` 才 kill 目标 session；WebSocket close、隐藏终端、刷新、项目切换和 App shutdown 只释放 attach client。App shutdown 不自动恢复命令。

## 2. WebSocket 子协议

URL：`/api/workspace/terminal?project_id={project}&terminal_id={terminal}`。升级前 App 校验项目与存活终端；未知或跨项目目标返回错误。

连接顺序：

1. 客户端必须先发送首个文本控制帧：
   `{"type":"resize","cols":2..500,"rows":1..200}`。
2. 服务端最多等待 5 秒；缺失或非法首帧发送 `{"type":"error","message":"首帧必须提供有效终端尺寸"}`，不启动 PTY。
3. PTY 以首帧尺寸启动 tmux attach，随后服务端发送 `{"type":"ready"}`。new client 在 ready 前保持 `connecting`，不把 WebSocket open 当作终端可用。
4. 二进制帧双向对应 PTY 输出/输入。客户端只在 ready 后把输入视为可发送。
5. 客户端在 xterm 消费完一段输出后发送 `{"type":"ack","bytes":n}`。服务端只接受 `1 <= n <= pending`；非法 ACK 关闭本次 attach。
6. 服务端输出窗口为 64 KiB（读块 8 KiB）。窗口不可读时停止读取 PTY；10 秒内没有 ACK 进展则只关闭 attach。deadline 只在窗口不可读时武装，并在每次有效 ACK 后按剩余空间重置，不是覆盖所有后端写入的常驻定时器。
7. ready 后仍可发送 resize；客户端不发送 0×0 或越界尺寸。
8. attach client 结束时发送 `{"type":"detached"}`；启动失败或首帧失败发送 `error`。两者之后服务端关闭 WebSocket，tmux session 保持运行。

### ready 与 ACK 的含义

- `ready` 只表示服务端已启动 attach client，不表示 tmux Shell 已完成 prompt/tty 初始化。
- ACK 只表示该连接上的 xterm 已消费对应二进制字节，不表示 tmux 或 Shell 已确认执行。
- 流控不改变 tmux 的滚动历史和进程生命周期；它只限制单个 slow/background client 占用服务端内存。

### ready 前输入

new client 在 `connecting` 阶段最多排队 64 KiB 输入，ready 后按序 flush；disconnect、最终错误或超过上限时丢弃尚未发送的输入。这样不把 WebSocket open 当作可写 Shell，也避免正常连接窗口内直接丢掉用户首击键。隐藏后重新 attach 不重放已经发送过的输入。

## 3. 重连与隐藏 detach

- 只有在 ready 之后才把意外 close/error 视为可重试断线；最多 3 次，间隔 500 ms、1 s、2 s。
- ready 会重置重试预算；WebSocket open 不会重置。这样服务端持续不 ready 的断连不会无限重连。
- `online` 事件可以在 active 且当前无连接时立即重新 attach；不会让 hidden 终端复活。
- 手动“重新连接”走同一 attach 路径，只替换连接，不创建 Shell。
- terminal tab 只有在 `terminalOpen && activeTerminal === tab.id` 时保持连接；隐藏 dock 或切到其他 tab 会断开本 tab 的 attach，重新显示时再 attach 既有 session。
- 后台恢复不抢焦点：ready 只有在用户焦点仍停留在连接发起时的元素上才恢复 xterm focus。
- 终端不共享 Agent 的取消 scope；关闭终端或隐藏面板不取消 Agent 请求。

## 4. 协议兼容边界

后端与前端必须同代部署；这里没有把新的 terminal WebSocket 子协议说成“RPC v12 未变化的透明兼容”。

| 组合 | 行为 |
| --- | --- |
| new client + new server | 首帧 resize → ready → 二进制 I/O + 消费 ACK；隐藏 detach 与有限重连按本文工作。 |
| old client + new server | old panel 在 open 后仍会先发 resize，且忽略不认识的 `ready` 文本，所以轻量输出可继续显示；old client 不发 ACK，未 ACK 输出填满 64 KiB 窗口后服务端在 10 秒关闭 attach。old client 会把 close 显示为连接错误。 |
| new client + old server | old server 不发送 ready，并把 ACK 等非 resize 控制视为非法而关闭；new client 会在 10 秒 ready 超时后重试，最终报错。因此新前端不能安全连接旧后端。 |

因此 `PROTOCOL.md` 的 terminal resource 段和 `MIGRATING.md` 的终端迁移说明必须由主线程同步更新；旧浏览器页面需要刷新到同一代前端。

## 5. 回归证据与未验收边界

已加入并实际通过的 focused checks：

- `web/src/terminal-connection.test.ts`：首帧 resize 与 ready 门控、ready 前输入排队、ACK 只回产生输出的原连接、ready 后重置重试预算且连续失败最多 3 次、隐藏 disconnect 取消重试、online 恢复 active error。
- `crates/ash-web/src/terminal.rs::tests::output_waits_for_consumption_and_rejects_invalid_credit`：64 KiB 窗口、8 KiB 释放、非法 credit 拒绝。
- `crates/ash-web/tests/terminal_protocol.rs::ready_ack_reattach_and_explicit_stop_use_one_isolated_shell`（`#[ignore]`，显式 `--ignored`）：真实隔离 tmux。测试用 App 临时 data_dir 派生私有 socket，设置 `/bin/sh` 与 `default-command=/bin/sh` 后 respawn；通过真实 loopback Axum 路由和 WebSocket 首帧 resize→ready，输出超过 64 KiB 的 `seq` 并逐块 ACK，发送真实命令写临时 marker，核对终端输出与 marker 内容；断开后 list 仍有终端，reattach 不新建 session、pane PID 不变且 Shell 变量 `PERSIST` 保留；最后显式 stop 清空列表。RAII 只在它自己的 socket 上 `kill-server`。

实测命令与结果：

```sh
BUILD_JOBS=4 CARGO_TARGET_DIR=$PWD/target \
  cargo test -p ash-web --test terminal_protocol -- --ignored --nocapture
# 1 passed
```

`web/terminal.test.js` 使用 Playwright `routeWebSocket` 假服务：首个 resize 后发送 ready，记录 ACK，验证隐藏 detach、重连和 DOM 保留。它不启动真实 tmux，也不访问用户默认 tmux socket。

该真实用例是外部 tmux 依赖，默认 `#[ignore]`，不让 CI 自动联系宿主 tmux；显式运行也只使用 App 的临时 data_dir 私有 socket。加上原有两个 ignored 用例，workspace 当前为 3 个 ignored。

未验收：

- `crates/ash-app/src/terminal.rs` 的 ignored `terminal_process_survives_app_restart_and_archive_until_explicit_stop` 本次未运行；新协议的 restart 后 reattach 尚未合并进该用例。
- 未实测真实中文、全屏 TUI、双浏览器同时 attach、触摸设备和物理终端；TERM-06 不勾选。
- OSC 52/OSC 9、搜索、连字、终端 appearance、rename/history、旧 ACK 的完整旧矩阵均未迁入；终端样式不做重设计。

若将来做真实终端 fixture，只能使用独立临时 data directory/隔离 socket；禁止连接用户默认 tmux socket，禁止对用户 5179/8081 服务或数据库做写/重启，也不自动清理旧树资源。

## 6. 本次实现文件

- `crates/ash-web/src/terminal.rs`：首帧尺寸 gate、ready、ACK 窗口、超时、detached。
- `web/src/terminal-connection.ts`：连接状态机、ACK 归属、有限重连、隐藏 detach。
- `web/src/terminal-connection.test.ts`：新增 focused 回归。
- `web/src/components/terminal-panel.tsx`、`web/src/components/terminal-dock.tsx`：按可见性 attach/detach，不创建或停止 tmux session。
- `web/terminal.test.js`：fake WebSocket 合约与隐藏/重连断言。
- `crates/ash-web/tests/terminal_protocol.rs`：显式运行的真实隔离 tmux 新协议集成回归。