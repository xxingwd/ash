> 历史方案保留供追溯。当前实现以 todo14.md 为准；其中执行级文件快照、总 diff、旧协议及自动 Agent 概览注入已退役，不能据此恢复旧运行链路。

# 项目共享终端与 tmux 托管

更新：2026-11-01。状态：待实施。本文件按最新讨论替代原「全局 Agent 会话与 tmux 持久终端」规划，只记录目标与验收，不表示生产代码已实现。

## 1. 范围

会话和终端都属于项目。一个项目可以有多个终端，同一项目下的所有会话共享这份终端列表；切换会话不切换、创建或销毁终端。终端不绑定 SessionId，不增加全局会话、全局终端、SessionScope、TerminalOwner 或新的会话工作目录机制。

tmux 持有 Shell/TUI、屏幕和历史。Ash 提供项目入口、终端列表及浏览器 xterm 界面，通过 PTY 挂接普通 tmux 客户端。浏览器刷新、断网、切换项目和 Ash 后端重启只断开客户端，Shell 继续运行。主机或 tmux server 退出后不自动重建 Shell，也不重新执行历史命令。

多个浏览器可以连接同一终端，共享输入和程序状态，直接采用 tmux 的同步方式。第一版不做单写锁、接管、租约、自定义输出快照或回放协议。其他 TODO 暂不纳入本任务。

## 2. 最小数据与职责

```text
Project
  ├─ Agent 会话（沿用现有模型）
  └─ TerminalId → 受管 tmux session → Shell/TUI
                        ↑
             PTY / WebSocket / xterm
```

- 一个 TerminalId 对应一个 tmux session，初期只使用其中一个窗口和 pane，不提供 tmux 布局编辑器。
- 使用本 Ash 数据目录专用的 tmux socket 和配置，不连接用户默认 server。socket 放在私有、长度适合的运行目录；同一数据目录重启后能定位同一 server。
- 资源命名携稳定的项目与终端身份，名称等少量展示元数据使用 tmux user options。tmux 是活终端列表的事实来源，第一版不新增 SQLite 终端表、退出记录或崩溃恢复状态机。
- 创建使用预分配 TerminalId；同一身份的重复创建只确认原资源，不再启动 Shell。读取、列举和挂接均不隐式创建资源。创建参数尽量放进同一次 tmux 创建操作，避免额外元数据双写。
- 初始目录取项目目录，终端内的 `cd` 只改变终端目录，不回写 Agent 或项目目录。
- `ash-app` 的私有 tmux 模块负责按项目创建、列举、挂接定位、重命名和结束。`ash-web` 负责 WebSocket、PTY 转发与连接清理；前端只保留选中项、面板尺寸、展开和显示偏好。
- 外部 tmux 调用沿用可取消、有超时的 IO 边界。归属检查只允许操作当前项目、本实例管理的确切资源；tmux 不可达必须报错，不能当作空列表或资源已删除。

不预建多后端 trait、独立终端 crate、守护进程、通用资源管理器或终端专属事件日志。

## 3. 连接与生命周期

| 操作 | 终端行为 |
| --- | --- |
| 同项目切换会话、分支或看板 | 继续使用同一项目终端；不重建 xterm 节点或连接 |
| 切换项目 | 显示目标项目的终端；原项目可 detach，Shell 保活 |
| 隐藏面板 | 保留进程；浏览器视图按已有面板生命周期处理 |
| 刷新、断网、Ash 后端重启 | 重新列举并挂接原 tmux session |
| 停止、归档、删除 Agent 会话 | 项目终端不受影响 |
| 归档项目 | 不结束终端；恢复项目后可以重新进入 |
| 显式结束终端 | 结束对应 tmux session，对所有已连接浏览器生效 |
| Shell 自然退出 | 通知已连接视图并刷新列表，不建立永久退出记录 |
| 永久删除项目 | 先结束该项目受管终端；失败则明确报错，不能遗留失去项目归属的资源 |
| tmux server 或主机退出 | 终端消失；打开项目不自动重新运行 Shell |

- 多端输入直接共享。明确采用 tmux `window-size latest` 的尺寸策略；仅可见且尺寸有效的视图发送 resize，隐藏面板不发送 0×0，避免前端反复 fit/resize。
- 不把多端同步理解为每个浏览器的历史滚动、选区、主题和字体也同步；这些仍是本地显示状态。
- 关闭整个面板只隐藏；终端标签的关闭操作明确表示「结束终端」，使用对应提示，避免误认为只关闭本地连接。
- 断线释放对应 attach 客户端与 PTY，不能 kill server 或目标 Shell；旧连接的关闭只清理自己。
- tmux 普通 attach 重绘恢复当前屏幕和 alternate screen；不承诺完整历史自动进入新 xterm 的本地 scrollback。提供可达的 tmux copy-mode 入口，历史搜索范围须明确。
- Ash 的正常 shutdown、服务重启与发布脚本不得连带杀死独立 tmux server；整个容器或主机停止不承诺保活。

## 4. 终端显示与 tshell 参考

当前 Ash 已有 xterm 6、FitAddon、WebLinksAddon、WebGL 及 context loss 回退、字体切换和动态 padding。保留并完善这些实现，不重复造一套终端抽象。参考 `../tshell` 的实际终端能力和小型纯函数，不移植其 WebRTC、云端、工作区协议或完整资源生命周期。

| 能力 | 计划 |
| --- | --- |
| 样式与配色 | 统一终端样式定义：背景、前景、光标、选区及 ANSI 16 色；支持亮暗主题；更新显示不重连进程 |
| 字体与连字 | 字体、字号、字重、行高与连字开关；优先使用 `@xterm/addon-ligatures`，配合具备连字的字体，实际验证 WebGL 与回退渲染 |
| 渲染与尺寸 | WebGL 优先，初始化失败或上下文丢失回退；字体加载、面板缩放和 padding 变化后正确 fit；覆盖式滚动条不挤占文字宽度 |
| 基础交互 | 中文输入、Ctrl+C、选择复制、粘贴、鼠标模式、滚轮、alternate screen、256 色与 truecolor |
| 链接 | 保留 WebLinks；增加 OSC 8 链接及按终端目录解析的项目文件链接，复用 Ash 资源查看器 |
| 标题与目录 | OSC 0/2 标题、OSC 7 目录、OSC 1337 的 CurrentDir；目录仅作终端元信息，不改变项目或 Agent 的执行目录 |
| 剪贴板 | OSC 52 写入与已有复制/粘贴统一处理；遵循浏览器权限，不提供任意剪贴板读取 |
| 通知 | OSC 9 复用已有通知反馈；浏览器系统通知作为可选能力，不阻塞终端 |
| 搜索 | 优先使用 `@xterm/addon-search` 搜索本地 buffer；tmux 历史通过 copy-mode 搜索，两者范围区分清楚 |

参考位置：

- `../tshell/web/src/terminal/xtermTerminal.ts`：插件加载、WebGL 回退、连字、OSC、链接与剪贴板。
- `../tshell/web/src/terminalPreferences.ts`、`theme.tsx`、`themeCatalog.ts`：字体偏好和配色。
- `../tshell/web/src/terminal/terminalMeta.ts`、`terminalClipboard.ts`：元信息解析与文本处理。

上述 OSC 必须经过「应用 → tmux → attach PTY → xterm」实际验证，不能按直连 PTY 的行为直接宣称全部支持。优先使用 tmux 原生标题、pane 当前目录、剪贴板及必要的 passthrough 配置；需要 Shell 配合的能力说明其条件，避免重复注入 Shell 初始化代码。passthrough 按实际需要配置，不假定所有 OSC 都会自动转发。

tmux 内部使用可用的 tmux terminfo，外层面向 xterm；验证 truecolor 与鼠标等能力，不把两层 TERM 混为一谈。保留交互终端不继承日志 `NO_COLOR` 的处理。

图像协议、移动端辅助键盘等其他 tshell 能力后续按需求追加，不作为这一轮的前置条件。

## 5. 实施顺序与验收

1. [ ] 用隔离 socket 验证普通 attach：刷新/断线、Ash 重启保活、多端输入、`window-size latest`、TUI 恢复、历史入口和 OSC 路径，确定必要 tmux 版本与配置。
2. [ ] 实现按项目管理的私有 tmux 模块；公开最少的 create/list/rename/stop 操作与按 TerminalId 挂接的 WebSocket。复用既有 RPC 和项目事实更新方式，重连重新列举，删除旧的 directory 隐式启动 Shell 路径。
3. [ ] 前端终端列表改读后端事实，按 ProjectId 保存本地选中状态、按 TerminalId 保留节点；替换目录变化时直接 `resetTerminals` 的逻辑，区分隐藏面板和结束终端。
4. [ ] 接入统一配色与字体连字，完善 WebGL、链接、OSC、剪贴板和搜索；按实际已支持、需配置、待实现记录能力，不能把 tshell 中存在视为 Ash 已实现。
5. [ ] 验证同项目不同会话共享终端、跨项目隔离、删除会话不结束终端、删除项目清理和重连不重复创建；使用真实 Shell 变量、长任务及 TUI 验证同一进程保活。
6. [ ] 验证双浏览器输入与 resize、桌面/窄屏、亮暗主题、中文与连字、选区/焦点、WebGL 回退及 OSC；测试仅使用隔离数据目录和 tmux server，结束后清理测试资源。
7. [ ] 更新 DESIGN、PROTOCOL、README 和生成 DTO；涉及实际协议切换时遵守 MIGRATING，以实际合入版本为准，不沿用旧规划的 schema 号。运行受影响的 Rust 测试、fmt、clippy，以及前端 typecheck、单测、build 和终端浏览器回归。

终端 IO 使用有界、可取消的既有传输方式；一个断线或慢客户端不能阻塞其他 attach。这里不增加 ACK 窗口、自定义终端快照同步或永久输出存储。
