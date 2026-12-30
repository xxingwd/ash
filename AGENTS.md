# 仓库指南

## 项目结构与模块组织

Ash 是位于 `crates/` 下的 Rust 2021 workspace。`ash-core` 定义共享类型；`ash-protocol` 实现模型流式适配器；`ash-tools` 包含文件和 shell 工具；`ash-agent` 负责执行、提示词、技能与 MCP；`ash-app` 负责公开 App 入口、私有 Runtime、SQLite 和协作；`ash-web` 负责 JSON-RPC WebSocket、资源接口与前端；`ash-cli` 提供独立 Web 服务和非交互命令；`ash-desktop` 提供 Windows Tauri 窗口并可启动或连接同一 Web 服务。初期不包含 TUI crate，未来 TUI 作为普通 RPC 客户端实现。测试与被测模块放在一起。架构约束见 `DESIGN.md`，网络协议见 `PROTOCOL.md`，协作契约见 `COLLABORATION.md`，数据库迁移见 `MIGRATING.md`。

## 构建、测试与开发命令

- `cargo run -p ash-cli -- run "inspect this project"` 运行一次非交互式请求。
- `./scripts/desktop.ps1 run` 在 Windows 启动 Tauri 桌面端。详见 [Ash Desktop](crates/ash-desktop/README.md)。
- `task dev:desktop` 使用 `~/.ash-dev`（8787）以 Tauri 开发模式启动桌面端，监听 Rust 改动自动重建并重启。
- `cargo test --workspace` 运行所有 workspace 测试。
- `task test` 默认运行 `cargo test --workspace`；`task test -- <cargo-test 参数>` 将参数原样传给 Cargo，例如 `task test -- -p ash-app <test_name> -- --exact` 精确运行单个测试。
- `task dev` 使用 `~/.ash-dev` 启动 Web 后端（8081）和 Vite（5179）；`task dev:test` 使用 `~/.ash-test`（8082/5180）；`task prod` 使用 `~/.ash` 以 release 模式启动 Web 服务（8080）。可通过 `DATA_DIR`、`API_PORT`、`DEV_WEB_PORT` 覆盖默认值。
- Web 服务和桌面内置服务会在持有数据目录锁后生成缺失的 `model.yaml`，已有配置不会覆盖。首次使用请在设置页配置真实模型。非交互 `ash run` 需要已有配置。
- `cargo fmt --all -- --check` 校验标准 Rust 格式。
- `cargo clippy --workspace --all-targets -- -D warnings` 将所有 lint 警告视为错误。

## 编码风格与命名约定

新增或修改 TUI 应用及其命令行入口、版本、发布和自动更新接入时，读取并遵守全局 [`tui-app-standard`](../../.agents/skills/tui-app-standard/SKILL.md) Skill（`~/.agents/skills/tui-app-standard/SKILL.md`）。修改终端样式时读取 [`terminal-theme`](../../.agents/skills/terminal-theme/SKILL.md) Skill（`~/.agents/skills/terminal-theme/SKILL.md`）；Web 样式不受终端主题规则约束。

### 工程原则

- 坚持“少即是多”：不以大量代码、抽象或配置换取边际收益；优先能解决当前问题的最小完整设计。
- 避免过度防御性编程：在负责判断的边界校验一次，通过后把已解析的类型和对象传给内部函数，不重复验字段、不按同一个 ID 回查。权限、版本等可能在等待期间变化的条件，在实际使用或提交的边界判断。
- 必需数据缺失立即报错：Web 抛出明确错误，Rust 返回明确的 `Err`，由请求或视图边界处理。不填默认值、不返回空成功、不吞错误、不降级。正常的空列表、未加载和可选值用类型表达。
- 替换接口、协议或实现时，同批迁移调用方并删除旧路径；不留兼容分支、适配层、回退或双读双写。数据库切换见下节。
- 优先强类型、低冗余、可读性和优雅性；类型即文档，编译器是第一位评审者。
- 优先小而清晰的函数，不堆砌超长过程式逻辑；一个函数只做一件事，函数名说明一切。
- 优先稳定、直接、可解释的抽象；按职责命名，名字直白、短、稳定。
- DRY 是硬约束，但不要为了去重制造更难读的共享层；只抽取稳定重复的部分，强业务语义留在领域内。
- 新增抽象之前，先判断它是否真的减少了重复、复杂度或心智负担。
- 对外结构优先简单、扁平、易导航；不要堆砌多层空目录和空包装。

### 数据库版本与启动迁移

- 从 SQLite schema 54 开始支持逐版自动升级。改动表、索引、约束、持久化配置或 JSON 格式时，同批递增 `crates/ash-app/src/storage/database.rs` 的 `SCHEMA_VERSION`，在 `storage/migrations/` 新增以目标版本命名的三位数 SQL 脚本，按顺序追加到 `migrations/mod.rs` 的 `STEPS`。同步维护 `storage/schema.sql` 和 `MIGRATING.md`。保留已发布的基线和迁移脚本原样。
- 启动持有数据目录锁，只读检查版本和对应结构。新库直接建最新结构。受支持的旧库先备份，在单个事务中逐版迁移，校验最终结构及外键后提交，再恢复或启动任务。脚本不自行管理事务或修改 `user_version`。未知版本或结构不符时拒绝启动，不重置已有库。
- 用临时目录覆盖新建、每个受支持版本升级、数据保留、重复启动、备份、失败回滚和异常版本／结构拒绝。核对迁移结果与全新库一致，拒绝时原文件不变。不在真实数据目录试跑。

### 函数式风格

- 优先纯函数式的数据转换，输入输出明确；副作用集中在边界层（IO、外部调用、状态变更处）。
- 优先组合，谨慎使用继承式或过重的面向对象抽象；用 `map`/`filter`/`fold` 表达流程，少写命令式循环。
- 优先不可变数据流，状态显式传递，让代码可预测、可测试、易推理。

### Rust 语言特性

- 充分利用强类型与代数类型：用 `enum` 建模状态，用 `Option`/`Result` 建模可能性与错误，让非法状态不可表达。
- 充分利用所有权与借用：明确「谁拥有、谁借用、借用多久」，在无 GC 的前提下实现内存安全。
- 充分利用模式匹配：用 `match` 穷尽处理所有分支，让编译器强制覆盖，而不是运行时检查与 `unwrap`。
- 充分利用零成本抽象：迭代器、闭包、泛型、trait 提升表达力，同时不牺牲性能。

### 仓库约定

使用默认 `rustfmt` 输出（四空格缩进）。遵循 Rust 命名约定：模块、函数、测试用 `snake_case`；类型与 trait 用 `PascalCase`；常量用 `SCREAMING_SNAKE_CASE`。协议相关的翻译逻辑放在 `ash-protocol`，共享抽象放在 `ash-core`，终端状态不要进入 agent 层。优先使用 typed errors 与可取消的异步代码，避免 panic 或阻塞操作。

## Web 界面设计规范

Web 界面遵循「简约、紧凑、协调、符合直觉」：内容优先，减少视觉噪声，提高信息密度，同时保留清晰的文字和操作反馈。设计、修改或审查 Web 前端时，读取并遵守全局 [`frontend-review`](../../.agents/skills/frontend-review/SKILL.md) Skill（`~/.agents/skills/frontend-review/SKILL.md`）。

完整视觉与交互规范统一维护在 [Web 界面设计规范](../../.agents/skills/frontend-review/references/web-design.md)（`~/.agents/skills/frontend-review/references/web-design.md`），更新链路、节点身份、滚动、焦点与回归方法见 [浏览器回归方法](../../.agents/skills/frontend-review/references/browser-checks.md)（`~/.agents/skills/frontend-review/references/browser-checks.md`）。设计探索结合已安装的 `ui-ux-pro-max` Skill，以本项目规范为准，不直接套用与工作区无关的营销页设计。

- **协作导航（RPC 25）**：右侧会话概览只显示协作成员树，不再展示按发送方分组的消息列表；协作输入在接收会话的队列与 Item 历史中查看。此项以 [Web 客户端契约](web/README.md) 为准。
- **组件选型**：遵循「现有组件库／已有封装 → 成熟第三方库 → 自行实现」的顺序。优先使用项目现有组件库（Web 当前为 Kobalte）及已有封装；下拉选择、菜单、弹窗、标签页等已有对应组件时，不另写一套交互，也不以原生控件绕过统一外观与交互。现有组件库不支持时，先评估第三方库，优先选择质量高、下载量多、维护活跃且与技术栈兼容的方案；只有没有合适的高质量、高使用量第三方实现时才自行实现，并说明选型依据。基础语义元素、布局和业务逻辑不必为了套组件而增加无意义封装。

会话正文使用主区域纵向滚动；连续非正文内容归入「执行过程」，过程展开区用覆盖式滚动条自由滚动，限高规则见下文 Web 客户端契约。运行时默认展开并跟随末尾，手动上翻／选区暂停跟随，执行完成自动收起，摘要入口保留且箭头置后；组内思考、摘要及工具详情仍自然展开，不各自限高。标题按公开事实显示工具调用及成功编辑／写入的去重文件数，不完整历史明确标注「已加载」。历史与过程按各自阅读边界自动补页，不显示常驻“更早的步骤／记录”或补齐入口，只在失败时提供重试。统一非正文聚合、大组窗口化及阅读状态以 `web/README.md` 的当前契约为准。

滚动条不得改变内容宽度。原生滚动条出现或消失会挤占布局；可滚动区域使用覆盖式滑块，滑块落在已有右侧留白内，不另占一列。静止时隐藏滑块，滚动时再显示。会话折叠框遵循这一规则。

## 测试指南

单元测试一般与模块放在一起；在被修改代码附近添加有针对性的 `#[test]` 或 `#[tokio::test]` 用例。按可观察行为命名测试，例如 `edits_files_outside_the_workspace`。对稳定的序列化契约使用 `insta::assert_json_snapshot!`（内联快照）；审查变更后的快照内容，不要机械地接受它们。新的默认路径行为应有回归测试。

## 提交与 Pull Request 规范

使用简洁的祈使句主题，可选加 crate 作用域，例如 `ash-tools: reject special files without blocking writes`。保持提交聚焦。Pull Request 应说明行为变更、指出受影响的 crate、关联相关 issue，并列出验证命令。对可见的 TUI 变更附上终端截图，并说明配置或协议兼容性影响。

## 安全与配置

绝不提交 API 密钥、提供商令牌、日志或生成的文件。工作目录是相对路径的解析基准，不是文件系统沙箱；文件工具允许绝对路径和工作目录外的路径，shell 使用当前进程权限执行。修改文件或进程执行相关代码时，保留明确的路径语义以及取消/超时行为，不要将路径类型误当成权限校验。需要隔离时应在外部执行环境中配置。
