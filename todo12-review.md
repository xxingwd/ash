# todo12 实现审查

审查日期：2026-11-02。范围是当前工作区相对 `2b24770` 的会话读取、工具预览、详情读取、流式状态和 schema 11/12 迁移改动。工作区还包含侧栏等其他改动；这里不把所有未提交文件都归入 todo12，也不评价没有证据的归属。

初次审查结论：方向成立，但尚未达到 AGENTS.md 要求的低冗余、强类型、行为保持和清理完成标准。以下一至六节保留修复前的证据；后续修复与最终验证见第七节。

## 一、需要先修复的行为问题

### 1. [P2，浏览器复现] 历史加载错误跨会话残留，并阻止新会话自动补齐

位置：`web/src/components/conversation.tsx:59`、`:90`、`:116`、`:154`、`:195`。

`historyError` 属于复用的 Conversation 组件，没有随会话、分支或 observation 切换而重置；自动加载又以 `historyError()` 为停止条件。A 加载历史失败后切到 B，A 的错误仍显示，B 的首屏补齐不再触发。恢复 anchor 和填补 gap 的 catch 也没有与当前目标核对，迟到的旧请求同样可以设置错误。

复现：两个会话各有 30 条短消息，初始返回 5 条；令 A 的历史请求失败，再切到 B。结果：A 的错误仍可见，B 历史请求数为 0，仅显示 5 条，容器高度和 scrollHeight 都为 804，没有继续补满内容。

改法：让加载中、错误和请求有效性共同归属于会话/分支/观察身份。切换身份时创建新的局部加载状态；anchor、before 和 gap 的完成处理核对同一身份。不能只在一个 catch 中清空错误，那无法解决迟到回包再次污染状态的问题。

### 2. [P2，类型实测与调用路径确认] 工具结果预算在活动状态和持久化后含义不同

位置：`crates/ash-app/src/runtime.rs:900`、`crates/ash-app/src/storage/messages.rs:506`、`crates/ash-web/src/dto.rs:520`。

Runtime 使用 `ToolOutput::byte_len()`，包含图片字节，但没有按 JSON 转义后的实际长度计量。SQLite 使用 `result_payload` 的 UTF-8 JSON 长度，图片 BLOB 已移走。Web 返回的图片也是资源地址。因此同一个结果的可读性会随其读取路径改变。

使用当前 Rust 类型测得，限制为 8,388,608 B：

| 结果 | Runtime 所用大小 | 数据库所用大小 | 结果 |
| --- | ---: | ---: | --- |
| 小正文 + 9 MiB 图片 | 9,437,375 | 95 | 活动路径拒绝，数据库路径接受 |
| 小正文 + 含 2 MiB NUL 的文本附件 | 2,097,334 | 12,582,972 | 活动路径接受，数据库路径拒绝 |

这是计量差异的实测，未把它包装成完整后端端到端测试。分支是否接受由上述代码比较直接确定；外层 RPC 仍有自己的响应上限。

改法：先定义工具详情的公开内容预算，明确计量 JSON 内容、资源元数据与响应封装的关系，再让活动和数据库路径使用一致的规则。图片字节继续走独立附件预算。不能把内存估算、持久化 JSON 和网络大小共用一个名称而分别计算。

### 3. [P2，浏览器复现] 覆盖式滚动条重复处理滚轮

位置：`web/src/components/scroll-area.tsx:92`、`:131`。

原生 `track.addEventListener('wheel', ...)` 和 JSX `onWheel` 都修改 `viewport.scrollTop`，一次事件执行两次。工具详情新使用此公共组件，因此也继承了问题。该重复监听本身是已有代码，不能说是本轮新写的 handler。

复现：工具结果展开后，在 `.scroll-track` 派发 `deltaY=50` 的滚轮事件，实际 scrollTop 增加 100。

改法：保留一套事件处理；保留像素、行、页单位转换、Ctrl 手势规则和清理。增加覆盖滑块滚轮的行为测试。

### 4. [P2，迁移函数复现] 旧 Edit 的行数统计与现行语义不一致

位置：`scripts/migrate-schema12.py:14`，对照 `crates/ash-tools/src/edit.rs:94` 和 `:273`。

当前 Edit 对写入前后的实际文件计算一次差异。迁移脚本却逐个对 `oldText/newText` 做 diff，然后相加。同一行的两次替换会重复统计，使用的差异算法也不同，不能保证等价。

复现：`first second` 一行，分别把 `first` 替换为 `one`、`second` 替换为 `two`。现有 Rust 测试明确要求 `+1/-1`；迁移函数实际生成 `+2/-2`。

改法：优先使用已经保存的准确统计。旧记录无法可靠还原该次工具的完整前后内容时，`changes` 应为 None。不要拿消息级净变更替代单次工具统计，也不要通过另一套算法猜出“精确”值。这影响展示，不构成已发现的正文丢失证据。

### 5. [P2，代码和模块加载确认] Emacs Lisp 高亮被悄悄替换成纯文本

位置：`web/vite.config.ts:15`、`web/src/plain-lisp.ts:1`。

构建 alias 把原语法映射到 `patterns: []` 的空注册，浏览器导入确认 pattern 数量为 0。这样保留了语言标识，却移除了原有语法高亮。这不是保持行为的重构，也不是删除兼容代码。

改法：恢复真实语法；需要优化时，围绕实际体积和加载路径调整按需加载或显式支持语言列表。是否放弃某个语言应是可见的产品取舍，不能藏在保持标识的替代模块里。

### 6. [P2，浏览器复现] 迟到的 Edit 参数响应覆盖用户随后打开的资源

位置：`web/src/components/tool-call.tsx:115`、`:134`、`:140`。

点击 Edit A 后等待参数，随后点击 Edit B。B 先返回并显示；A 迟到后仍调用 inspect，将当前面板切回 A。浏览器实测最后点击 `b.txt`，A 回包后显示的却是 `a.txt`。这是本次按需读取引入的异步激活窗口，不能只保证组件没有卸载。

`call.partId !== part` 比较的是同一个已捕获对象与从它读取的常量，不是当前激活操作。AbortController 也只在组件销毁时取消。

改法：资源激活意图应由对应资源宿主或工作区统一管理。打开异步资源时登记操作身份，只允许最新操作完成激活；跨卡片的后一次点击也应使前一次激活失效。仅在每个 ToolDetail 内各维护一个序号，不能解决跨卡片覆盖问题。缓存请求能否复用与响应能否改变当前面板是两件事。

## 二、逐层结构审查

| 层次 | 已成立的设计 | 不满足简洁性或强类型要求的部分 | 建议 |
| --- | --- | --- | --- |
| core 预览契约 | ToolPreview 表达展示事实，通用预览不遍历/序列化整个大参数 | Part 顶层可选 tool_preview 允许非工具携预览、工具无预览；多个消费者默认补空 | 将预览归入工具内容的类型中；Preparing 的空预览显式建模，避免全局 Option 兜底 |
| 工具实现 | read/edit/write/bash/grep/glob/webfetch 各自提供预览；Edit 执行后计算真实差异 | with_tool_preview 又增加一个透传全部 Tool 方法的包装器 | 现状可工作；若继续精简，可把预览回调并入已有函数工具构造配置，减少包装和方法转发，避免新建通用插件框架 |
| Agent 工具 | Agent 语义留在拥有该语义的工具实现里 | 不应把工具自己的结果解析再搬回中心工具名分支 | 保留工具拥有预览的方向；用类型化执行事实进一步减少文本解析要另行评估，不必因此扩大本次重构 |
| Engine | Runtime 拥有正在运行的完整 Part，公开更新不带参数与结果 | apply 和 streamed 各实现一套 ModelEvent 分支；EOF/Stop 的收尾重复 | 共用事件到 PartChange 的转换，正常执行和压缩各用自己的接收端；共用结束流程 |
| ActiveParts | PartId、UTF-16 偏移、确认屏障有明确意义 | Preparing 参数 append 的生产链已不存在；stage 多次检查重叠的顺序条件 | 删去不可达参数 append 分支及专门支持它的偏移和测试；只保留独立不变量检查 |
| App 公开读模型 | 完整执行事实与公开读取事实分开，正确 | ToolSummary.targets 已无业务消费者；投影在多个位置重复 | 删除旧 targets 传递链；共用稳定的公开工具投影 |
| Runtime 详情读取 | 输入、输出、图片各自读取有合理语义 | 多次重复查找 Part 和判断 durability；结果预算不一致 | 抽取小的 Part 查询结果，携带 durability；保留各操作领域错误，不做过重泛化 |
| SQLite 公开读取 | 历史 SQL 只选择 id/message_id/payload，不选完整输入、输出、Provider 或 BLOB | 写入和内部还原依靠 JSON Value 拆装，先创建大对象再删除 | 用类型化存储投影直接写小 payload，完整字段直接写各自列；内部读取明确还原各变体 |
| Copy/Fork/Export | 仍需完整事实；Fork 复用原消息和 Copy 写入事实有不同职责 | 不能因 UI 不需要完整参数就删除这些内部读路径 | 保留，不把内部完整读误判成按需读取失败 |
| Web DTO/RPC | DTO 不再从工具名推导展示，协议 v5 明确拒绝旧协议 | Delivery/Execution 已有 From 实现，Message 转换仍重复 match；targets 仍机械透传 | 复用现有 From；删除废字段后同步生成协议和快照 |
| 前端详情缓存 | 跨面板共享、并发和容量有上限；确认不自动重下载，设计合理 | ToolResults 已同时管理输入输出，却另暴露 toolInputs 门面；泛型类型与 RPC 方法靠调用者约定 | 统一命名为工具详情缓存，暴露明确 retainInput/retainResult；若保留泛型，类型应由方法映射决定 |
| ToolDetail | 工具名展开、资源文字跳转；展开且接近视口才发详情请求，方向正确 | opened/expanded/forceMount/hidden/内层 Show 叠加；仅展开时创建的 ToolResult 又传 enabled=expanded | 交由现有 Collapsible 生命周期控制挂载和 lease，删除等价状态和恒真条件，保留节点/选区回归 |
| 分页 | Web 首批 5 条、按视口每次补 5 条、近顶部预取成立 | 加载状态没有随请求身份一起管理，错误会泄漏 | 先修问题 1；保留串行加载和阅读锚点保护 |
| 离线迁移 | 停服锁、备份、事务、完整性与不可变触发器保护有用途 | schema12 导入整个 schema11 实现来复用 IO；测试继承旧测试类再把方法置 None | 抽取小的迁移 IO/备份公共模块和 fixture 构造；每版迁移、每组测试独立声明 |
| 文档与测试 | 已有大参数隔离和多视口测试 | 测试夹具仍转换旧形状；部分文档前后相互矛盾 | 更新为当前协议的 fixture，补真实边界场景；改写旧描述而非只在尾部追加正确段落 |

### 存储投影是最值得优先简化的实现

位置：`crates/ash-app/src/storage/messages.rs:144`、`:1166`；`crates/ash-app/src/read_model.rs:132`；`crates/ash-app/src/active_parts.rs:111`。

写入流程先 split 出 body，再 `serde_json::to_value(&body)`，因此完整输入和结果先进入一个临时 JSON Value；然后用摘要覆盖结果、删除 input、补入 preview，完整输入还会 clone 后另行 encode。最终的公开列确实小，但中间仍制造了不需要的大对象。

`payload["progress"].as_object_mut().unwrap()` 把 Rust 类型保证降成了动态 JSON 形状假设。改为 `if let` 或吞错并不能解决设计问题。应直接由类型构造待存储的公开内容，各私有字段单独序列化，避免先完整展开再删掉。

反向读取也先操作 JSON 键，移除 preview、插入 input、替换 result、补 image data，再反序列化。空预览还会被 `filter(default)` 变回 None。这是为两个等价表示做的额外适配；统一工具预览类型后可以连同默认空值往返一起消除。

这不要求独立详情表；目前同一 message_parts 行分列已经能隔离读取。没有证据支持为了这次精简再次拆表。

### Engine 的两套逻辑不能直接删掉一套

位置：`crates/ash-agent/src/engine.rs:789`、`:879`、`:947`、`:956`。

`events=None` 的 apply 路径供内部压缩使用，streamed 路径向 Runtime 发送变更，两者都不是旧版本兼容代码。问题是两套独立演化的事件解释，不是没有调用者。

建议让同一个转换器生成 Put/Append/FinishReasoning 等操作，正常路径发给 Runtime，压缩路径应用到局部内容。保留真实的所有权区别，减少重复分支。不要恢复旧的“每个片段克隆整段内容”模式。

### 可明确清理的遗留链路

1. `ToolSummary.targets`：`read_model.rs:43` 还在收集、排序、去重，Storage、ActiveParts 和 DTO 仍处理；前端搜索结果只剩生成声明与测试数据，业务跳转已读 `preview.resource`。`success` 仍有失败样式消费者，应保留。字段涉及已持久化公开摘要，移除时应明确存储/协议变更处理，不能偷加运行时旧形状 fallback。
2. `ActiveParts` 的 Preparing 参数 append：`:174` 登记偏移，`:254` 接受 append，`:266`、`:274` 又专门排除公开发送。当前协议适配器在 `PendingCall::finish` 后才发送完整 ToolCall，Engine 只对 Text/Reasoning 生成 Append。因此删除这一整条无生产者支路更直接；Preparing 阶段本身仍需要保留。
3. 重复 JSON 字节计数 writer：`engine/channel.rs:62`、`active_parts.rs:335`、`observation.rs:187`、`ash-web/src/rpc.rs:71`。四处相同 IO 计数结构可以共用一个小工具；预算策略和错误仍留在各自边界，避免创造“预算框架”。
4. DTO 重复转换：`dto.rs:1009`、`:1015` 可以使用 `:341`、`:365` 已有的 From 实现。
5. `Projection.unobserve(_sessionId)`：`web/src/state.ts:34` 不使用身份，只 trim。可以让调用点直接表达 trim，避免一个似乎有会话语义的空转接层。
6. CSS 残留：`a.tool-block`、`.tool-file.tool-error .tool-file-label` 已与当前工具 DOM 不符；`.tool-section > .tool-error` 也不再命中被 ScrollArea 包裹的错误。应随 DOM 契约一起清理，不能只检查 TS 导出是否未使用。

## 三、哪些是兼容代码，哪些必须保留

| 项目 | 判断 |
| --- | --- |
| Runtime 自动读取 schema10/11 | 已去掉；只接收新建库或 schema12，其他版本拒绝启动 |
| Web 旧协议协商或回落 | 未发现；客户端和服务端都要求协议5 |
| 运行时根据旧工具名推导通用展示 | 主路径已切到工具拥有的 ToolPreview；离线迁移按历史工具语义转换不属于运行时兼容 |
| migrate-schema11/12.py | 有真实升级用途，不能为了“无兼容代码”直接删除；应整理耦合和错误统计 |
| test-helpers.js 的 normalize | 仍接受带完整 input/result 的旧消息形状，自动拆出 RPC 内容、补 preview；这是测试适配层，应改用当前 wire DTO 和显式详情 fixture |
| fixturePreview 的集中工具名判断 | 复制了后端预览规则，还保留 `message` 等旧名字；会让浏览器测试依赖模拟推导而不是正式协议契约 |
| Reasoning.finished 的数据库默认值 | 已确认消息的派生事实，当前存储没有单独保存该标志；不是旧版本兼容，不应一概删除 |
| HistoryLimit 默认20，Web请求5 | 宿主约束与客户端需求不同，是当前协议的合法能力，不是兼容分支 |
| NotReady/Temporary/Confirmed 与断线失效 | 当前生命周期状态，不能当兼容逻辑删除 |
| App 内部完整历史、图片和参数读取 | 执行、复制和导出必需；只有公开读路径必须排除重字段 |

## 四、测试和文档还没有跟上实现

`web/tools.test.js` 大幅压缩后覆盖了新布局、按需读取和分组，但原来的部分键盘 Enter/Space、逐调用错误语义等检查没有完整保留。旧的独立详情按钮断言确实应该删除；仍适用的交互保证应该迁到新按钮上。不能把全部旧断言都当作废代码。

浏览器测试依赖 normalize 自动补新字段，可能掩盖业务 fixture 不符合当前协议。建议少量后端真实 DTO 联调 + 直接使用协议5结构的浏览器 fixture，不再让测试工具重演一套后端展示算法。现有脚本一行多个操作、长匿名过程和密集分号也不符合小而清晰、易读的仓库要求；当前 Prettier 检查没有覆盖这些根目录 JS 脚本。

`scripts/test_migrate_schema12.py:15` 继承 schema11 测试类，再把四个 test 方法设为 None，只是为了借 setUp。新加一个父测试就可能被无意继承；应共享 fixture 构造函数，而非继承用例。

`DESIGN.md:207` 仍称公开 MessageView 保留完整 arguments，与后文参数分列相矛盾；`web/README.md:419` 也保留了旧的完整 arguments 描述。`todo12-performance.md` 明确区分了旧阶段和 Debug 合成测量，不能把那些数据说成当前真实远程首屏性能结论。参数隔离成立，端到端延迟仍需要 Release、真实会话、冷/热缓存与浏览器主线程数据。

## 五、建议的收敛顺序

1. 修复会话错误归属、结果预算一致性、重复滚轮、迁移统计、语法高亮退化和异步 Edit 激活竞态。先保住可观察行为。
2. 收紧工具预览类型，删除 targets 与 Preparing append 支路；同步协议、存储契约和 fixture，不增加旧形状兜底。
3. 共用公开工具投影；Storage 直接序列化正确的小对象，消除大 JSON 临时对象与键名拼装。保持现有分列结构。
4. 合并 Engine 的稳定事件转换和结束处理，保留正常执行与压缩的不同内容所有者。
5. 精简详情缓存接口及 Collapsible 状态，清理 DTO/CSS/薄转接和重复计数器；每项都有节点身份、选区或行为验证后再删。
6. 整理迁移公共 IO、独立测试 fixture，更新矛盾文档；最终做真实数据 Release 性能验证。

不建议继续加独立详情表、中心工具名分发表、更多层 presentation 框架或无消费者的新缓存。当前最有价值的改进是减少重复表示和状态，保持已经正确的数据隔离与工具语义归属。

## 六、本轮验证

| 检查 | 本轮结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | 通过；仍有 ts-rs 属性解析提示和 nix future-incompatibility 提示，不能说所有工具输出零警告 |
| `cargo test --workspace --locked` | ash-app 7 项 Elapsed 超时，171 通过、1 忽略；没有继续执行完全部 workspace 测试 |
| `cargo test --workspace --locked -- --test-threads=4` | 完整运行：569 通过、0 失败、1 忽略。默认并发超时的根因未单独定位，不能据此宣称默认全量验证通过 |
| Web `npm test` | 28 个文件、176 项通过 |
| Web typecheck / format:check | 通过；format:check 仅覆盖其脚本定义的 src、配置和 HTML，不覆盖根目录浏览器 JS 脚本 |
| schema11/12 迁移测试 | 7 项通过 |
| 工具详情浏览器回归 | 首次 page.goto 30 秒超时；重跑在 1440/375/320/812 与明暗主题矩阵通过 |
| 参数状态与 DOM 连续性浏览器回归 | 桌面/手机、明暗主题通过 |
| 渐进历史浏览器回归 | 首批5、补齐、串行、近顶部预取、锚点和切换后的迟到页通过；原测试不覆盖错误残留 |
| 新增审查探针 | 历史错误残留、双倍滚轮、迟到 Edit 覆盖均复现；预算差异与迁移重复统计实测确认；空 Lisp 语法模块加载确认 |

针对性复现证据与常规测试必须分别看待：常规测试通过并不能推翻上述已复现的问题。本轮未重新测量真实 `~/.ash` 的端到端性能；测试使用隔离目录与 18094/18095 端口。审查探针和日志留在 `/tmp/ash-todo12-review/`，仓库内临时探针会移除，测试服务会关闭。用户原有 8081 后端不由本轮关闭。


## 七、审查问题修复（2026-11-02）

上述六项 P2 均已修复。代码整理继续采用原有分列存储，没有引入独立详情表或中心工具名展示分发表。

| 审查项 | 最终实现与验证 |
| --- | --- |
| 历史错误／忙状态跨会话残留 | 加载状态归属会话、分支、observation 和 pane reading 身份；历史、anchor、gap 只更新所属状态。浏览器覆盖 A 失败 → B 补页，以及 B 迟到失败 → C 补页 |
| 活动与持久化结果预算不同 | 两者按同一份无图片字节的结果元数据 JSON 计量。单元和 SQLite 回归覆盖 9 MiB 图片可读、2 MiB NUL 文本因 JSON 转义超预算而拒绝 |
| 重复滚轮 | 只保留原生监听；浏览器验证像素、行、页和 Ctrl 手势 |
| 迁移 Edit 统计错误 | schema12 迁移只使用已保存的真实 changes；schema13 同时修正已迁移记录，无准确来源则省略。没有从替换块或消息级净变更猜算 |
| Lisp 高亮退化 | 删除空语法模块和 alias，恢复真实语法；浏览器验证 grammar patterns 非空 |
| 迟到 Edit 覆盖资源 | 工作区拥有资源打开意图，后一次异步／同步打开和现有 Tab 选择都会取消旧意图。跨卡片浏览器回归与工作区隔离单测通过 |
| 可选顶层预览 | required preview 只属于 PartBody::Tool，并以 Box 避免撑大所有 Part；前端预览同样必需 |
| targets 旧链路 | 删除 ToolSummary.targets 的计算、存储、DTO 和前端声明。文件变更记录器的 Tool::targets 是仍有消费者的路径契约，保留 |
| 大 JSON 投影往返 | Storage 直接构造 typed public content，输入单独编码，结果借用文本生成无图片字节元数据；恢复时匹配 typed variant，未先构造完整 JSON 再删键 |
| Engine 重复 reducer | 同一事件转换生成 PartChange；常规执行交给 Runtime，压缩应用到局部内容。Stop／EOF 共用结束处理，取消和失败仍保留各自语义 |
| ActiveParts 重复逻辑 | 清除无生产者的 Preparing append／offset 支路；复用一次公开投影；精简 stage 校验并清理被删除 Part 的附属状态 |
| 预览包装与字节计数 | 预览回调进入现有函数工具的 ToolOptions；删除完整 Tool 转发包装器；四处 writer 共用 core ByteCount，预算规则仍留在边界 |
| 详情读取和缓存 | Runtime 共用活动 Part 与 durability 查找；ToolDetails 明确 retainInput／retainResult，返回类型由方法决定，删除 toolInputs 门面 |
| 折叠与遗留代码 | 使用 Kobalte Content 生命周期，删除重复 opened／forceMount／hidden／inner Show／enabled；删除未使用 ResourceHost、unobserve 转接和死 CSS；DTO 复用已有 From |
| 测试适配层 | 删除 normalize 旧消息转换、集中 fixturePreview 和 Reasoning 启发式；直接声明当前 public DTO，私有详情单独登记。复制工具 fixture 时共享 progress 的私有事实，身份仍按会话／消息／Part 注册 |
| 迁移测试结构 | 公共模块只提供锁、备份、事务、检查和预算重算；各迁移独立。共享 setup fixture，不继承测试用例后禁用方法；覆盖错误回滚和触发器恢复 |
| 测试与文档 | 浏览器 JS 纳入 Prettier；保留 Enter／Space、逐调用错误、复制、选区、焦点与滚动回归；修正文档中的完整参数描述，当前 schema13／协议6 明确拒绝旧版本 |

迁移必须离线执行 `scripts/migrate-schema13.py`。真实库本轮保持 schema12，现有 8081 后端未停止或切换。
只对 SQLite backup API 创建的隔离副本执行了 12 → 13：342 个会话、3,277 条消息、66,620 个 Part、
124 张图片、1,815 条文件变更；所有私有参数／结果、Provider、图片字节和 patch 摘要一致，完整性和外键检查通过。

最终验证记录：默认并发 `cargo test --workspace --locked` 完整通过，571 passed、1 ignored（原有 Release 性能 fixture）；
工作区 Clippy（all-targets/all-features，-D warnings）和 rustfmt 通过；生成的 TypeScript 契约测试通过。
Web 29 个文件、180 项单测通过，typecheck、包含根目录 JS 的 format:check 和生产构建通过。
schema11/12/13 共 11 项迁移测试通过。浏览器覆盖 tools、tool-input、agent-tools、read-regressions、
progressive-history、render、thinking、process、scroll、stability、workspace、board、overview、history、pagination、large-message、
disclosures、message-actions。工具矩阵覆盖 1440／375／320／812px 与明暗主题。

早期在构建、浏览器和 Rust 检查同时运行时出现过 App 测试的短等待超时；安静环境的默认全量运行通过。
FIFO 回归中后续普通写入的测试期限由 1 秒与前一阶段统一为 3 秒，仍验证锁释放和有界执行；生产期限未变。
ts-rs 仍输出不支持 deny_unknown_fields 的属性解析提示，nix 仍有 future-incompatibility 提示；没有关闭或隐藏这些检查。

Release 与真实副本的浏览器测量详见 [todo12-performance.md](todo12-performance.md) 最后的追加记录。
