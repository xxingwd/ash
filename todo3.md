# 文档模块、插件 crate 与工具分层实施计划

日期：2026-10-27。状态：待实施。本文定义最终目标结构和实施清单，不表示下列改动已经完成。

## 1. 目标

Ash 需要一套可以被 Web 和 Agent 共同使用的文档操作能力。它看起来像文件系统接口，但后端可以是本地目录、S3 或其他文档协议。项目文档和全局文档通过来源配置区分；文档本身不引入另一套消息、会话或 Agent 生命周期。

本计划同时确定插件与工具的分层：

- 大功能以独立 crate 提供服务、状态和一个 `Extension` 接入点。
- 小动作以现有 `Tool` 表达，由所属模块或 `ash-tools` 组装。
- 后端只实现文档操作，不承担 Agent 上下文、权限、调度或 Web 展示。
- 插件是编译期组装的内部模块，不建设动态加载、市场、热卸载或第三方 SDK。

## 2. 最终结论

### 2.1 文档模块是操作服务，不是资源管理系统

文档路径就是定位身份，内容保存在后端。不要引入独立的 `Resource`、Document ID、文档版本表或第二份内容日志。服务只维护来源配置、能力和必要的连接/缓存。

```text
source + relative path
          ↓
      Documents
          ↓
  local / S3 / other backend
```

文档库只表达“某个来源在全局或某个项目可见”。文件的创建、读取、编辑、移动和删除仍是后端事实。

### 2.2 文档服务与 Agent 插件分开

`Documents` 同时被 Web 和 Agent 使用；`DocumentsExtension` 只负责把可用来源和文档工具接入统一准备流程。Web 不通过模型工具调用文档，Agent 也不绕过文档服务直接操作后端。

```text
Web RPC ───────────────┐
                       ├─ Documents ─ DocumentBackend
Agent Tool ────────────┘
                              ├─ LocalBackend
                              ├─ S3Backend
                              └─ OtherBackend
```

### 2.3 Skill、AGENTS 和 MCP 是并列插件

它们可以使用文档服务读取内容，但不合并成一个“通用文档插件”：

- Skill 负责发现、frontmatter 校验、同名覆盖、按需加载和工具激活。
- AGENTS 负责规则发现、目录适用范围、顺序和上下文正文。
- MCP 负责进程/连接、工具发现、完整 schema 和远端调用。
- Documents 负责文件式操作和来源配置。

共享的是读写入口和 `Extension` 接入协议，保留各领域语义。

## 3. crate 结构与依赖方向

最终目标的 workspace 结构如下：

```text
ash-core
  ├─ Tool、ToolContext、ToolOutput
  ├─ Extension、PrepareContext、Observation
  └─ 共享 ID、错误和上下文类型

ash-tools
  └─ 小型内置工具：read、edit、write、grep、glob、bash、webfetch

ash-documents
  ├─ Documents 服务
  ├─ DocumentBackend 接口
  ├─ 来源、路径、能力和操作结果类型
  └─ DocumentsExtension 与文档工具适配

ash-documents-local
  └─ 本地目录后端

ash-documents-s3
  └─ S3 后端

ash-instructions
  └─ AGENTS 规则发现与读取插件

ash-skills
  └─ Skill 发现、解析、加载与激活插件

ash-mcp
  └─ MCP 连接、工具发现与调用插件

ash-agent
  └─ 执行循环、模型上下文和准备结果消费

ash-app
  └─ App 装配、配置、SQLite、Runtime、Web/CLI 公开操作
```

依赖必须保持单向：

```text
ash-app → ash-agent → ash-core
ash-app → ash-documents → ash-core
ash-app → ash-skills / ash-instructions / ash-mcp → ash-core
ash-app → ash-documents-local / ash-documents-s3 → ash-documents
ash-tools → ash-core
```

插件 crate 不依赖 `ash-app`。App 提供配置和受限宿主参数；插件不能反向访问 Runtime、Store 或任意服务查找器。只有跨 crate 的稳定契约放在 `ash-core`，具体配置和领域结构留在所属 crate。

每个功能模块可以单独成 crate，但不按每个操作拆 crate。`list`、`read`、`write`、`move` 是 Documents 内部的工具和服务方法，不应各自成为插件。

## 4. 大模块与小工具的统一方式

### 4.1 大模块

大模块同时提供两层：

```text
Documents
  ├─ 领域服务：list/read/write/mkdir/copy/move/delete
  ├─ 后端连接和配置
  ├─ 能力检查与路径校验
  └─ DocumentsExtension
       ├─ 来源上下文
       └─ Tool：document_list、document_read、...
```

`Extension::prepare` 返回当前候选上下文和工具；实际执行时工具调用同一个 `Documents` 服务。工具只负责 schema、参数转换和结果投影，不重复实现后端逻辑。

### 4.2 小工具

现有 `ash-tools` 中的文件、Shell、搜索和 Web 工具继续直接实现 `Tool`。它们不需要伪装成大型插件，也不需要连接管理器。需要批量接入时使用一个很薄的固定工具集合适配器，返回 `Vec<Arc<dyn Tool>>`。

```text
small Tool → ToolSetExtension → Observation.tools
large module → DomainExtension → Observation.contexts + tools
```

不得增加平行的 `PluginTool`、`DocumentTool` 或“内部工具” trait。模型可见动作只有一个 `Tool` 契约。

## 5. 共享 Extension 契约

沿用 `todo.md` 的内部准备协议；它是宿主与内置模块之间的组合协议，不是第三方插件 SDK：

```rust
#[async_trait::async_trait]
pub trait Extension: Send + Sync {
    async fn prepare(
        &self,
        context: &PrepareContext<'_>,
    ) -> Result<Observation, AshError>;
}

pub struct Observation {
    pub contexts: Vec<ContextUpdate>,
    pub tools: Option<Vec<Arc<dyn Tool>>>,
}
```

约束如下：

- `prepare` 只观察和准备候选能力，不投递消息、不修改历史、不执行 Agent 委派。
- `contexts` 使用封闭的强类型枚举，不使用任意字符串 key 或任意 JSON 状态。
- 每个上下文类别返回完整观察值；未观察和显式清空必须区分。
- `tools: None` 表示本次未刷新；`Some(empty)` 表示撤销该来源的工具。
- 宿主统一进行 diff、Context Part 确认和工具启用；插件不自行追加上下文文本。
- 工具定义和实际执行来自同一观察结果，schema 不能丢失。
- 模块可缓存连接和解析结果，但不能缓存“某个 Agent 已经看过什么”作为事实。

Documents 的上下文只包含来源名称、范围、能力和必要的使用说明，不包含完整目录树和正文。正文通过 `document_read` 的工具结果读取。

## 6. Documents 领域接口

### 6.1 来源

来源是一个显式配置项：

```rust
struct DocumentSource {
    id: SourceId,
    name: String,
    scope: SourceScope,
    backend: Arc<dyn DocumentBackend>,
    capabilities: Capabilities,
}

enum SourceScope {
    Global,
    Project(ProjectId),
}
```

同一个来源只在它声明的范围内可见。当前会话可见的来源由 App 根据全局配置和项目配置计算，Documents 不自行推断项目关系。

### 6.2 路径

所有后端接收规范化的相对 `DocumentPath`，不能直接把 Agent 输入当作本地系统路径或 S3 key：

- 拒绝空路径、`.`、`..` 穿越和非法分隔符。
- 来源根目录由后端配置决定，操作路径不能改变来源根。
- 本地后端在来源根内解析为 OS 路径；S3 后端解析为 bucket/prefix 下的 key。
- 路径大小写、Unicode 和尾部斜杠规则由公共类型统一定义。

来源配置是路径解析边界，不等同于对任意宿主文件系统的权限校验；现有工具的绝对路径语义不在本文中悄悄改变。

### 6.3 操作

`Documents` 对 Web 和 Agent 提供同一组操作：

```text
stat(source, path)
list(source, directory, cursor, limit)
read(source, path, range)
write(source, path, content, mode, expected)
mkdir(source, path)
copy(source, from, to, overwrite)
move(source, from, to, overwrite)
delete(source, path, recursive)
```

写入模式至少区分：

```text
Create       目标必须不存在
Replace      允许替换当前内容
Update       必须匹配 expected revision
```

`expected` 是后端提供的修改标识（例如本地元数据摘要或 S3 ETag），用于阻止用户和 Agent 互相覆盖。它不是 Ash 自己维护的历史版本表。

后端能力用位集合或强类型枚举声明：只读、写入、目录、复制、移动、递归删除、范围读取等。服务在调用前检查能力，Web 和 Agent 根据能力隐藏或拒绝不支持的操作。

## 7. 后端契约与操作语义

### 7.1 `DocumentBackend`

后端接口只表达存储操作，建议形状如下：

```rust
#[async_trait::async_trait]
pub trait DocumentBackend: Send + Sync {
    fn capabilities(&self) -> Capabilities;

    async fn stat(&self, path: &DocumentPath, ctx: &OperationContext)
        -> Result<Entry, DocumentError>;
    async fn list(&self, path: &DocumentPath, cursor: Option<&str>, limit: usize,
        ctx: &OperationContext) -> Result<ListPage, DocumentError>;
    async fn read(&self, path: &DocumentPath, range: Option<ByteRange>,
        ctx: &OperationContext) -> Result<ByteStream, DocumentError>;
    async fn write(&self, path: &DocumentPath, input: ByteStream, mode: WriteMode,
        expected: Option<&Revision>, ctx: &OperationContext) -> Result<Entry, DocumentError>;
    async fn mkdir(&self, path: &DocumentPath, ctx: &OperationContext)
        -> Result<(), DocumentError>;
    async fn copy(&self, from: &DocumentPath, to: &DocumentPath, overwrite: bool,
        ctx: &OperationContext) -> Result<MutationResult, DocumentError>;
    async fn move_entry(&self, from: &DocumentPath, to: &DocumentPath, overwrite: bool,
        ctx: &OperationContext) -> Result<MutationResult, DocumentError>;
    async fn delete(&self, path: &DocumentPath, recursive: bool,
        ctx: &OperationContext) -> Result<MutationResult, DocumentError>;
}
```

具体流类型、分页类型和错误类型留在 `ash-documents`，不要让每个后端自定义一套近似接口。

### 7.2 本地后端

- 使用来源根目录和规范化 `DocumentPath`，不重新解释用户路径。
- 阻塞文件 IO 放在 blocking worker；分块读写检查取消和 deadline。
- 写入使用临时文件加原子替换，目标版本不匹配时拒绝覆盖。
- 拒绝特殊文件、符号链接逃逸和不支持的文件类型；保留现有 `ash-tools` 的路径安全语义。
- `move` 在同一文件系统内使用系统重命名；跨设备时明确返回复制后删除语义或不支持，不伪装为原子移动。

### 7.3 S3 后端

- key 使用来源 prefix 模拟目录；空目录是否持久化由能力声明决定。
- `list` 使用 delimiter/prefix 分页，不能把整个桶下载后在内存中模拟目录。
- `read` 使用对象流和范围读取；大文件不能转成 Agent 文本一次性返回。
- `write` 支持条件写入；ETag 或后端版本用于 `Update` 的 expected 检查。
- `move` 通常是 copy 后 delete；单对象和递归目录的完成性、失败位置和是否可重试必须通过 `MutationResult` 明确表达。
- 大对象复制使用后端支持的 multipart 方式，不能让 Documents 服务假定单次复制大小无限。

### 7.4 取消、超时和未知结果

每个操作接收独立的 `OperationContext`，包含取消令牌和可选 deadline；不要把完整 `ToolContext` 传入后端。操作必须区分：

- 尚未开始：可以安全取消。
- 已完成：返回成功事实，重试必须幂等。
- 部分完成：返回已完成项和失败项，不能只返回“失败”。
- 结果未知：网络断开或超时发生在远端提交之后时，返回 `UnknownOutcome`，禁止立即重复可能有副作用的操作。

关闭 App 时先停止新操作，再取消并等待文档操作，最后释放连接。一次来源故障不能清空或重启其他来源。

## 8. Web、Agent 与既有模块接入

### 8.1 Web

`ash-web` 增加文档来源、目录、读取、上传、保存、移动和删除的公开 DTO/RPC。上传下载与预览不能经过模型工具文本输出；文本编辑器保存时调用 Documents 的 `write(Update, expected)`。

Web 根据 `media_type` 和能力选择预览/编辑组件：文本和 Markdown 先提供编辑，图片/PDF/音视频提供预览，未支持类型提供下载和替换。预览转换结果是缓存，可丢失并重建，原文件仍由后端负责。

### 8.2 Agent

`DocumentsExtension` 在准备阶段提供来源目录和能力摘要，并注册：

```text
document_stat
document_list
document_read
document_write
document_mkdir
document_copy
document_move
document_delete
```

工具参数必须包含来源标识和相对路径；工具结果包含来源、路径、修改标识和有限大小的文本摘要。大文件使用明确的范围/流读取，不把二进制强行转成字符串。

工具执行时重新验证来源、路径、能力和 expected revision。历史 Context 只能说明过去观察到的来源，不能授权已禁用或已删除的来源。

### 8.3 Skill、AGENTS 与 MCP

- Skill 与 AGENTS 可以通过 Documents 的只读接口读取配置来源，但发现范围、优先级、解析和适用关系仍由各自 crate 实现。
- Skill 的 `SKILL.md` 和附属文件可以通过 Web 预览；保存时仍必须经过 Skill frontmatter 校验和重载流程。
- AGENTS 文件变更后由 `ash-instructions` 在下一准备边界产生上下文更新，不把普通文档自动当成规则。
- MCP 的工具继续由 `ash-mcp` 管理；若 MCP server 暴露可读写文档，使用一个 MCP-backed `DocumentBackend` 适配器，不能让 Documents 重启或复制 MCP 连接。
- MCP 远端工具和文档操作保持区分：资源读取不等于执行工具，工具 schema 继续完整保留。

## 9. 配置与所有权

App 全局持有插件实例和后端连接；会话只在准备时取得当前可用工具快照。

建议配置分为：

```text
documents.sources[]
  id
  name
  scope: global | project
  backend: local | s3 | ...
  backend_config
  enabled
  read_only
```

凭据由 App 的安全配置读取，不能写入 Context、Tool schema、日志或前端快照。配置替换只刷新受影响的来源；同一后端的无关来源和 MCP/Skill 连接继续存活。

初始化必须是可回滚的：某个后端连接失败时释放已经建立但未交给 App 的连接，并返回带来源 ID 的配置错误。模块关闭必须等待其操作和监听任务，不能留下无所有者的后台任务。

## 10. 实施顺序

### A. 固化契约

- [ ] 在 `ash-core` 确定 `Extension`、`Observation`、`ContextUpdate` 和 `Tool` 组合边界。
- [ ] 新增 `ash-documents`，定义 `SourceId`、`DocumentPath`、`Capabilities`、`Entry`、`Revision`、分页、流和 typed errors。
- [ ] 明确 `OperationContext`、`WriteMode`、`MutationResult` 和 `UnknownOutcome` 的序列化/非序列化边界。
- [ ] 更新 `DESIGN.md`、`PROTOCOL.md`、`MIGRATING.md`，说明文档来源、Web RPC 和 Agent 工具的行为。

### B. 实现后端

- [ ] 实现并测试 `ash-documents-local`，复用已有路径安全和取消边界，但不复制一套权限规则。
- [ ] 实现并测试 `ash-documents-s3`，覆盖分页、范围读取、条件写入、单对象移动和递归移动。
- [ ] 给每个后端写能力矩阵，缺失能力返回明确错误，不通过空结果伪装支持。
- [ ] 验证失败、取消、超时和未知结果，不在未确认时自动重试写入/移动/删除。

### C. 接入 App 与插件

- [ ] App 读取文档配置，按全局/项目范围组装来源，持有 `Documents` 和各后端。
- [ ] 实现 `DocumentsExtension`，接入 `todo.md` 的 prepare/diff/Context Part 流程。
- [ ] 将 AGENTS、Skill、MCP 拆为独立 crate 时保留现有行为：发现顺序、名称覆盖、完整 MCP schema、按需 Skill 激活和规则撤销。
- [ ] 小工具继续由 `ash-tools` 提供，通过固定工具集合接入，不新增重复 trait。
- [ ] 校验配置变更不会重启无关来源或插件连接。

### D. Web 与 Agent 闭环

- [ ] 增加文档来源/目录/读取/上传/保存/移动/删除 RPC 和强类型 DTO。
- [ ] 增加文本编辑、预览、下载和能力状态显示；保持滚动条覆盖式显示，不改变内容宽度。
- [ ] 增加 Agent 文档工具，确认工具 schema 与实际执行参数一致。
- [ ] 覆盖用户保存和 Agent 保存的 expected 冲突；冲突时返回当前修改标识和可比较内容（文本可提供 diff）。
- [ ] 完成重连、来源禁用、项目切换、权限错误和操作取消的前端回归。

### E. 清理与验收

- [ ] 删除重复的文档读写、S3 特殊分支和 Web/Agent 各自实现的路径解析。
- [ ] 不保留旧工具和新文档工具的长期双写入口；迁移完成后统一命名和来源参数。
- [ ] 更新配置说明、Agent 工具说明和迁移文档，标明兼容性影响。

## 11. 测试与验收

### 11.1 后端行为

- [ ] list/read/write/mkdir/copy/move/delete 在本地后端与 S3 后端的可观察结果一致。
- [ ] 路径穿越、空路径、特殊文件、符号链接和非法来源均被拒绝。
- [ ] Create/Replace/Update 的覆盖和 expected revision 行为稳定。
- [ ] 目录移动、跨设备移动、S3 copy-delete 失败和部分完成结果可解释。
- [ ] 大文件流式读取、范围读取、取消和 deadline 不阻塞 Runtime。
- [ ] 远端提交后连接断开返回 `UnknownOutcome`，重试不会静默重复副作用。

### 11.2 插件与工具

- [ ] 每个大模块只通过一个 `Extension` 接入，工具执行复用领域服务。
- [ ] 小工具的 definition schema 与执行器一致，工具集合不重复注册名称。
- [ ] Context 未变化不追加；来源新增、修改、禁用和清空能产生正确更新。
- [ ] 配置刷新只影响相关来源；关闭和部分初始化失败不遗留连接或任务。
- [ ] Skill、AGENTS、MCP 的既有行为和文档来源接入互不污染。

### 11.3 Web 与协议

- [ ] Web 只通过 Documents 服务读写，Agent 只通过 Documents 工具读写。
- [ ] 文件预览/编辑按媒体类型和能力选择，二进制不进入工具文本结果。
- [ ] 用户编辑冲突、重连、来源离线、移动后路径更新和删除后面板状态正确。
- [ ] RPC、DTO、前端生成类型、工具 schema 和文档说明一致。

最后运行：

```sh
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

## 12. 明确不做的事

- 不建设动态 Rust 库加载、脚本插件 ABI、插件市场、manifest 版本协商或热卸载。
- 不为普通文档引入独立 Resource 层、Document ID、历史版本表、事件总线或第二份事实日志。
- 不让每个小操作成为一个 crate 或一个生命周期管理器。
- 不让插件依赖 `ash-app`、直接修改 Runtime 或自行调度 Agent。
- 不把完整目录、正文、凭据或后端连接句柄写入 Context Part 或前端快照。
- 不把 MCP 工具调用、Skill 激活、AGENTS 规则和普通文档编辑混成同一类业务语义。
- 不用“移动成功/失败”两个布尔值掩盖复制后删除、部分完成和未知结果。
