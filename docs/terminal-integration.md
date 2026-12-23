# Web 项目终端

`ash-app` 持有每个活 Web 终端的项目归属、`TerminalId`、PTY、shell、画面和有界滚动历史。创建显式提交 ID；同一存活身份重试不会再启动 shell。列表和 attach 不启动进程。工作目录取项目绑定路径，不是沙箱。Linux 默认 `/bin/bash`，可在 Ash 进程环境中用 `ASH_PROJECT_TERMINAL_SHELL=/absolute/path/to/shell` 覆盖（只填可执行文件路径，不带参数）；不读取宿主 `SHELL`。配置只影响新建的 Web 项目终端，不改变 AI 命令会话和 Bot 定时脚本。

`ash-web` 只负责 WebSocket：[终端协议](../PROTOCOL.md#project-terminal-resources)是首帧尺寸 → ready → 宿主实际尺寸 → 画面快照及后续更新。快照与增量订阅由同一宿主任务接续；客户端断线重连时重新取快照，不自动重放输入。浏览器只渲染宿主生成的画面，终端查询由宿主解释器回答。不会转发剪贴板、标题和显式超链接 OSC，浏览器仍能识别可见的 URL 文本。

- 最新接入的连接决定终端尺寸；较早的连接仍能查看和输入，但其 resize 不生效。隐藏或失联不关闭终端，重新连接后可重新提交尺寸。
- ACK 表示浏览器消费了画面字节，不表示 shell 收到或执行命令。慢连接落后到无法连续补读时断开并重新接入，不阻塞宿主 PTY。
- 明确结束、shell 退出和正常关停会回收 PTY。Linux 同时回收该终端的本地进程树，包括脱离原进程组或会话的后台任务。回收机制及系统要求见 [Linux 命令会话](ai-processes.md#linux-配置限制与验证)。归档项目、停止 Agent、切换 Tab 不会停止 Web 终端。正常重启不恢复活 shell 或历史画面；不录制键盘、不重放命令。关闭本地 SSH 不代表远端进程全都结束。
- [AI 管道命令会话](ai-processes.md)是独立模块：没有 Web PTY 接管、共享权限或通用后台列表。

迁移前请结束旧 tmux 终端。新版没有旧终端导入、双栈或自动清理，详见[切换说明](../MIGRATING.md)。

验证入口：`cargo test -p ash-web --test terminal_protocol`、`node web/terminal.test.js` 和独立临时 App 的 `terminal-persistence.test.js`。不要对真实用户服务或数据库运行写入测试。
