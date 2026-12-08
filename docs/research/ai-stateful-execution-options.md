# AI 有状态执行组件调查

调查时间：2026-12-04。范围是可供 Ash Rust 工具复用的有状态执行组件，不是沙箱产品总览。Ash 当前模型工具一次运行一条 `bash -c`、不做 sandbox；Web 终端另用 `portable-pty` 包装 tmux attach（由主调查确认）。原始调查基于候选项目的一手文档和源码；后续临时探针实测见文末。

## 结论

**有面向 agent 的执行产品，但没有发现一个同时满足 Rust 原生、三大桌面 OS 等级一致、真实本地进程和现成有状态 agent REPL 的单一库。**最值得区分的是三种状态：文件系统、shell 变量/函数/cwd、解释器内存；保留其中一种不代表另外两种也保留。

- 要保留本机真实命令与 Bash：先评估长期存活的本机 shell 进程，PTY 可复用现有 Rust 底座，但需要自己设计命令边界与生命周期。Windows 的 shell 和外部工具需要另外解决。
- 要 Rust 内嵌 shell 引擎：`brush-core` 值得做验证，Windows 是预览，不等于 Bash 兼容性在三平台相同。
- 要 agent 虚拟文件操作：`just-bash` 很贴题，但不是本机通用命令执行器，也不跨 `exec` 保留 shell 状态。
- 可以接受远程 Linux 和服务依赖：E2B 提供真正有状态的解释器上下文及 VM，但不是跨 OS 的本机执行库。

## 候选

### Vercel just-bash

[官方 README](https://github.com/vercel-labs/just-bash/blob/main/packages/just-bash/README.md) 将其描述为面向 AI agent 的 TypeScript 虚拟 Bash 环境，软件为 beta。每次 `exec()` 的**环境变量、函数、工作目录重置**，同一个实例共享文件系统。默认是内存 FS；`OverlayFs` 读取真实目录但写入内存，`ReadWriteFs` 可直接写真实目录。

命令由项目模拟，Python 是可选 CPython/WASM、JS 是可选 QuickJS；不是通用本机进程执行器。官方明确建议需要任意二进制时使用完整 VM；宿主可以注册自定义 TypeScript 命令，但它们运行于宿主进程，属于宿主扩展，不代表内置任意进程执行。其防护不是 VM 隔离；网络默认关闭，启用真实文件系统或宿主扩展会改变能力边界。[来源：README 的 filesystem、custom commands、security model](https://github.com/vercel-labs/just-bash/blob/main/packages/just-bash/README.md#security-model)。

**OS 承诺**：文档说明 Node >=20.19，核心可在浏览器运行，真实磁盘适配及 Python/JS/SQLite 等需要 Node；所查 README 未给 Linux/macOS/Windows 的支持等级或逐 OS 测试承诺，不能由 TypeScript 推断三平台均等支持。[来源](https://github.com/vercel-labs/just-bash/blob/main/packages/just-bash/README.md#browser-support)。

### brush-shell / brush-core

[项目 README](https://github.com/reubeno/brush) 把 brush 定位为 Rust Bash 兼容 shell；`brush-shell` 是完整二进制，`brush-core` 是可嵌入的 shell runtime，支持外部真实命令及 Rust 自定义 builtin。可保留 `Shell` 实例并调用 [`run_string(&mut self, ...)`](https://docs.rs/brush-core/latest/brush_core/struct.Shell.html#method.run_string)：该对象拥有变量、函数及工作目录等状态，适合作为会话引擎候选；具体连续执行及终止后状态应验证。注意 [`run_dash_c_command`](https://docs.rs/brush-core/latest/brush_core/struct.Shell.html#method.run_dash_c_command) 文档预期执行后不再复用，不能用它推断 REPL 行为。

**实际平台等级**：官方将 Linux x86_64/aarch64 和 macOS aarch64 列为 supported；Windows x86_64/aarch64 是 **Preview**，提供预构建二进制、CI 构建及静态检查和少量专门测试，功能仍有缺口；Linux/macOS 才有完整兼容测试。Unix 工具在 Windows 上也不是自动存在。[来源：平台表](https://github.com/reubeno/brush#platforms)。[兼容性文档](https://github.com/reubeno/brush/blob/main/docs/reference/compatibility.md) 列有 `select`、`wait -n` 和部分 signal trap 等缺口，不能视为 GNU Bash 的完全替代。它不是面向 agent 的安全沙箱；真实进程和文件权限取决于宿主。

### portable-pty

[官方 API](https://docs.rs/portable-pty/0.9.0/portable_pty/) 提供系统 PTY 抽象：创建 PTY、启动指定子进程、读写、调整大小、等待或终止；[源码](https://github.com/wezterm/wezterm/blob/main/pty/src/lib.rs) 显示 Unix 和 Windows 的原生实现选择，Windows 使用 ConPTY。它是 Rust 的跨平台**终端/进程基础设施**，不是 shell、agent REPL 或隔离机制；具体运行 bash、PowerShell 等依赖所选程序在该 OS 上可用。

将持久 shell 放进 PTY 可以保留 shell 自身状态，但终端字节流不自动提供每条命令的结构化 stdout/stderr、退出状态、完成标记、取消及并发语义。提示符/回显、前后台任务、交互程序、退出及重连都需要协议和测试；PTY 与非 PTY 管道的行为也不同。不能因为 Windows 具备 ConPTY，就认为 GNU Bash 及 Unix 工具或 tmux 在 Windows 可用。

### E2B Code Interpreter

[E2B](https://docs.e2b.dev/) 面向 agent 提供隔离云 sandbox；[Code Interpreter 上下文](https://docs.e2b.dev/code-interpreting/contexts) 可复用默认或自建 context 连续运行代码，重启 context 会清除其状态，支持多上下文。[持久化文档](https://docs.e2b.dev/sandbox/persistence) 说明暂停/恢复可保留文件系统及内存，包括进程与变量；但有生命周期、套餐与费用限制。[命令](https://docs.e2b.dev/commands)和 [PTY](https://docs.e2b.dev/sandbox/pty) 是另外的 API，不应把单次命令 API 等同于持久 shell 会话。

**执行平台**是远程隔离 Linux VM，而非调用端 Windows/macOS/Linux 的本地进程；官方示例 SDK 是 Python 和 JS/TS，Rust 集成路径未在本次确认。代码、文件和结果需跨服务边界传输；是否适用取决于网络、凭据、成本和数据政策。[生命周期](https://docs.e2b.dev/sandbox)、[文件上传](https://docs.e2b.dev/filesystem/upload)。

## 下一步验证

如果需求是本机持久 shell，先比较 `brush-core` 的同一 `Shell` 连续 `run_string` 与现有 PTY 加真实 shell：针对变量/函数/cwd、真实工具、独立结果归属、长输出、超时/取消、后台进程和异常退出测试 Linux/macOS/Windows。需要先明确会话隔离和系统重启后的预期；以上源码阅读不证明这些行为已经可用，也不构成安全保证。

## Linux 临时探针：brush-core 与历史形态（2026-12-04）

**范围和安全口径。**只读打开本机 Ash 历史 SQLite，对 `body.kind=tool`、`body.name=bash` 的记录取**无排序前 5000 条**，提取 `progress.input.command`，在内存中使用整串白名单正则判断；不是随机抽样或总体统计。只接受 `pwd`、简单 `ls`、单文件 `cat`、简单 `head`、简单 `rg` 形态，拒绝 shell 控制符、引号、展开等其他内容；历史内容、路径及参数未输出或保存，也未送入 shell。该样本只有 **6/5000** 条匹配：`pwd` 1、`ls` 1、`cat` 4，其余全部未分类。故这些结果**不代表实际全量工作负载覆盖率**。前 5000 条都是 finished 且 `input.command` 为文本；数据随运行变化，不保证复算相同数量。

在工作区外独立临时 crate `/tmp/ash-brush-probe.RuTE1E` 中固定 `brush-core = 0.6.0`、`brush-builtins = 0.3.0`，注册 `BashMode` builtins；探针实际调用 `Shell::run_string` 而非 CLI。基线是 GNU bash 5.3.20 的 `bash --noprofile --norc -c`。运行在 Linux x86_64，rustc 1.100.0-nightly；用临时夹具目录作为 cwd/HOME，清空环境后仅设置 HOME、PATH、LANG、LC_ALL，PATH 只放指向系统 `ls`、`cat`、`grep` 的链接，每个调用 Python subprocess 限时 5 秒。测试使用我们自己生成的 `foo.txt`、目录名和命令，**不包含任何历史命令原文、参数或数据**。

| 用例 | 来源 | stdout / stderr / 返回码对比 |
| --- | --- | --- |
| `pwd`、`ls`、`cat foo.txt` | 三种历史匹配形态各重建一例 | 三项完全一致，返回 0 |
| `cat missing.txt` | 合成 | 三项完全一致，返回 1 |
| `cat foo.txt \| grep beta`、`false` | 合成 | 三项完全一致，返回码分别 0、1 |
| `does-not-exist` | 合成 | stdout、返回码 127 一致；stderr 不同：bash 为 `command not found` 行格式，brush 为 `error: command not found: ...` |

`cat`、`ls`、`grep` 来自受控 PATH 的真实系统程序，并非由 `brush-core` 自带；额外将 PATH 设为不存在目录，`cat foo.txt` 双方均返回 127，错误文本格式不同。上述测试没有执行实际用户文件、网络、命令重定向、脚本、sudo、eval 或 source。

**状态语义不同**：对同一个 brush `Shell` 连续 `run_string` 执行合成的 `cd sub; MARK=demo` 和 `pwd; echo "$MARK"`，第二次看到 `sub` 和 `demo`；对同样两次调用分别启动 `bash -c`，第二次看到原目录和空变量。这是预期的能力变化，也意味着不能在不改变语义的情况下直接替代现有一次一条模式。探针没有验证完整 Ash 超时、取消、进程组及后台任务清理，也没有证明 shell 状态可持久化到进程重启后。

**跨平台**：本机安装了 `x86_64-pc-windows-gnu` Rust target，上述独立 crate 的 `cargo check --target x86_64-pc-windows-gnu` 成功；这仅检查编译，不链接或运行 Windows 二进制。没有 macOS target 或 Windows/macOS runner，因此只在 Linux 实际执行，不声称 Windows/macOS 功能等价；Windows 仍按[官方平台分级](https://github.com/reubeno/brush#platforms)为 Preview。

**复验入口**（临时目录可能被系统清理；它不属于仓库）：`python3 /tmp/ash-brush-probe.RuTE1E/compare.py` 重新生成上述同机对比输出；`cargo check --manifest-path /tmp/ash-brush-probe.RuTE1E/Cargo.toml --target x86_64-pc-windows-gnu` 重做目标检查。前者只读取临时夹具，不访问历史数据库。探针和依赖的临时 Cargo.lock 固定了本次解析结果；若临时目录消失，需要重新建立夹具和源码，不能将历史记录直接作为测试输入。

## just-bash 补充实测

主调查另在临时目录使用官方 npm 公共源 `npm install --ignore-scripts` 安装 `just-bash@3.6.2`，Node v26.11.1：虚拟 `foo.txt` 内容为 `Alpha` 时，`rg -n alpha foo.txt` 输出 `1:Alpha`；同次 `exec` 设置 `MARK=demo`、`cd sub` 并写入虚拟 `retained.txt` 后，下一次变量变为 unset、cwd 回到 `/project`，但文件仍可读为 `kept`；`cargo --version` 返回 127。`rg` 的 smart-case 默认与 GNU ripgrep 不同，见[官方说明](https://github.com/vercel-labs/just-bash/blob/main/packages/just-bash/README.md#ripgrep-compatibility)。这是 npm 版本实测，不等同于下述源码主分支的版本一致性保证。

源码另核对主分支提交 [`e52a90acbae813372db807639dd74bca8fd05873`](https://github.com/vercel-labs/just-bash/tree/e52a90acbae813372db807639dd74bca8fd05873)：[`Bash.exec`](https://github.com/vercel-labs/just-bash/blob/e52a90acbae813372db807639dd74bca8fd05873/packages/just-bash/src/Bash.ts#L709) 经 Lexer/Parser 构造 AST，由 TypeScript interpreter 运行并调用命令注册表和虚拟文件系统；例如 [`cat`](https://github.com/vercel-labs/just-bash/blob/e52a90acbae813372db807639dd74bca8fd05873/packages/just-bash/src/commands/cat/cat.ts#L119) 是实现的命令，而非隐式调用本机二进制。

### 补测：对话中见到的命令形态

与上面的 5000 条严格白名单统计分开：依据本次对话见到的 `sed -n` 和 `rg -n` 形态，另外构造 `sample.txt` 为 `alpha\nbeta\n`，只用固定新路径、范围和查询词。增加合成对照 `grep -n`，在同一受控环境下逐条对比：`sed -n '1,2p' sample.txt`、`rg -n 'alpha' sample.txt`、`grep -n 'alpha' sample.txt` 的 stdout、stderr 和退出码全部相同，均为 0；将后两者查询词改为 `absent` 后均无输出、退出码均为 1。使用 PATH 中真实的 GNU sed 4.10、ripgrep 15.2.0、GNU grep 3.12；结果验证 Linux 的调用链，不代表 Windows 自带这些工具。临时目录未清理前可运行 `python3 /tmp/ash-brush-probe.RuTE1E/extra.py` 复验。
