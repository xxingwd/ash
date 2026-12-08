# Turn 内容目录与三层渲染

历史交付记录（2026-11-17）：harness 工作树的内容读取与渲染，当时未变更 schema 28 或模型协议。现行契约见 [Web 客户端](../web/README.md)与 [Web 协议](../PROTOCOL.md)，后续需求见[路线图](../ROADMAP.md)。

## 交付

1. **Turn 概览**：history 只取初始提交及真正末尾 assistant 文本／图片的有界概览。完成态折叠不读取目录、组成员或详情；图片元数据不含图像字节。
2. **内容目录**：`session/timeline` 先在当前分支可见范围内按轻量 SQL 事实分组，再按最多 50 个目录行分页。assistant 非空 Text、用户 Steer／已消费 Followup 与初始提交直接显示；其它相邻公开内容聚合，空白与私有位置空洞不制造分组边界。原始顺序不变。
3. **成员与详情**：`session/groupItems` 校验真实组边界并分页，只加载展开的组；工具完整参数／结果继续使用单项详情租约。组计数来自服务端完整可见区间，成功编辑文件按工作区与规范化路径去重。

目录、成员、详情使用独立观察租约。目录不把折叠组成员变成已加载事实，也不订阅它们的正文。`timeline_changed` 用于结构、可见性、状态与统计变化；普通正文追加更新原 Item 节点，不按 token 重读目录。已观察过的运行目录在完成时仍处理最后的目录更新，即使外层已自动收起，避免同帧到达的最终正文被隐藏。

## 渲染与简化

- 普通 Turn 概览提供当前分支可见的整轮工具／文件统计；外层标题在折叠和部分加载目录时仍使用该统计，不显示 Token。历史只汇总当页的已确认工具元数据；活动执行随确认批次递增，临时调用及撤销不改变计数。分支前缀标注「已加载」。重新生成仍独立使用 `has_output`；组与 Debug 的统计不覆盖整轮统计。不增加统计 RPC 或 schema 迁移。
- 外层没有重复的“执行过程”前缀，有折叠入口时箭头置后；内层是紧凑的组统计文字及尾随小箭头，不再复用整条状态栏与全宽分隔线。已证明没有可折叠内容时移除入口及空布局间距。
- 删除被替代的前端 `transcript-items`／`process-groups`／`process-ranges` 分类与分组推断；对应行为由后端 SQL／活动投影测试和真实组件目录回归覆盖，不保留两套分组规则。
- ItemId 仍持有内容组件；分组仅持有展示身份。重叠组合并继承展开身份，保留退休宿主一个布局交接周期，在已连接父节点之间移动原内容。最终正文使用同一行宿主，不在完成时重建一份。
- 折叠组不挂载冷成员组件；大组沿用 TanStack 窗口化，保护焦点、选区与阅读锚点。成员需求进入既有共享缓存预算。下一次读取等待同一观察尚未完成的范围释放，等待后重新检查观察与分支。
- 运行中的分组默认收起，标题预览组内最后一次工具调用及其状态，即使更早的工具仍在运行。点击才读取成员；工具批次更新不会重置手动开合。
- 工具参数／输出文本由 `tool-call.module.css` 负责自然高度、换行和状态颜色；移除被替代的全局工具文本限高规则。过程容器继续负责限高和覆盖式纵向滚动条，没有新增滚动列。

## 验证

- App lib：442 passed，2 ignored；Web Rust lib：119 passed。
- `cargo fmt --all -- --check` 与 Web／App lib Clippy 通过；保留 ts-rs serde 属性提示与 nix future-incompatibility 提示。
- Web：47 个文件、443 单测通过；Node helper／lint 51 项通过。typecheck、代码／样式 lint、生产 build 通过；保留既有大 chunk 提示。
- `npm --prefix web run test:timeline`：隔离 Vite／真实 App／原生 DTO，1440／375 宽、亮暗、完成／运行共 8 组合通过；另有部分目录、组前扩合并、正文完成态迁移、原子完成及纯正文 5 场景通过。断言目录／成员／详情请求、同一 DOM、焦点、精确选区与 focusout；不把合法原子 moveBefore 的 removedNodes 记录误当成断连。
- `test:tools`：1440／375／320／812 × 亮暗 8 组合通过，覆盖参数、输出、错误、按需详情、复制、Markdown、附件与无横向溢出。
- 隔离真实 SQLite／App／RPC `turn-cutover.test.js` 默认与 prefix 阶段通过：实际历史补页、流式选区、120 次工具、上翻锚点、虚拟窗口、详情租约、视图切换、精确 fork 和延迟前插页。历史翻阅使用真实上滚意图而非只赋值 scrollTop；prefix 固定 TurnId，不用随 DOM 窗口变化的 last 文本匹配作身份。

- Turn 简化后另跑真实 `turn-cutover.test.js` 默认阶段及 `turn-debug.test.js`：120 次工具、详情租约、精确分支，以及 detached 148 项／partial 分支的独立 Debug stats 与 RPC 返回值对比通过。此前 prefix 回归记录保留，本轮未重复运行未改变的前插路径。

截图与日志在本机 `/tmp/ash-timeline-review/`、`/tmp/ash-turn-cutover-ui-review/`，不提交生成物。视觉已检查桌面／窄屏亮暗；本次工具文本样式所有权通过，未对全仓历史跨组件样式作通过承诺。交互连续性在上述场景通过，未验证真实触屏、其它浏览器或实际外部 Provider。

## 架构审查整改

- 读取调度集中在 `web/src/timeline-reader.ts`，用 idle／loading／failed 表达页面状态。latest 失败不再继续 anchor；失败不会被可选补页清掉，不自动循环重试。错误与重试入口放在外层折叠内容之外，完成后后台刷新失败仍然可见；目标、分支和观察变化使旧请求失效。
- `item-placement.tsx` 唯一负责稳定节点放置；`process-viewport.ts` 负责虚拟窗口、分页边界与阅读连续性，拥有自己的 CSS Module。`ProcessGroup` 保留开合状态、reader 接线及界面，不重新实现内容分组或租约缓存。
- 同一有效 observation 的范围释放连续两次失败时，通过现有断线／重连流程销毁服务端观察，避免静默遗留租约后继续分配。旧 observation 的迟到失败不重置新连接。此恢复路径不意味着既有断线阅读 DOM 问题已解决。
- Store 只接收临时项身份与轻量分类，在当前分支可见范围内选页；Runtime 单次遍历，仅投影该页选中的临时项。中间结果由私有 `SelectedItem`／`SelectedRow` 表达，不使用伪内容占位。持久事实、Part 和预览共用纯分类判定；Items／GroupItems 租约在各自请求分支明确产生，不再依赖请求布尔标记。
- Markdown 的 `detail` 变体负责紧凑排版与自然代码高度，移除过程／工具／思考祖先穿透代码的相关规则。代码渲染消费 Markdown 所有的 `--markdown-code-max-height`、`--markdown-code-padding`、`--markdown-code-margin`；业务调用方选择语义变体，不覆盖内部 CSS。
- History Turns 的活跃正文与 usage 推送保留既有消费者契约，不将“界面不常驻展示”误作“无需传递”。没有新增框架、持久分组、协议或 schema 变更。

整改后验证：App lib 443 passed／2 ignored，Web Rust lib 119 passed，fmt 与 App／Web all-targets Clippy 通过；一次协作时间敏感测试超时，定向与全量重跑通过。Web 48 文件／453 测试及 51 项 Node helper／lint 通过，typecheck、lint、build 通过。目录浏览器原 8 个组合／5 个附加场景及两个刷新失败／重试场景通过；工具 8 组合验证 Markdown 代码的实际 max-height 与 padding。真实 SQLite／App／RPC 的 cutover、Debug 和延迟 prefix 合并均重新通过，prefix 保持同节点、精确选区，锚点相对位置 34.797 → 34.656 px。prefix 脚本改为先选完整分支、按输入定位 Turn，再展开检查 120 次调用，不依赖已移除的外层计数。日志 `/tmp/ash-cleanup-{browser2,tools,cutover,debug,prefix2,units2,lint3,build2}.log`。

样式工程在上述整改边界通过，非全仓通过声明；视觉覆盖桌面／窄屏亮暗，交互覆盖上述真实节点／阅读回归，未验证真实触屏和其它浏览器。

## 无用代码清理

生产入口静态依赖检查确认旧 `context.ts`、`thought.ts`、`message-parts.ts` 只被自己的测试调用，`transcript-motion.ts` 无调用方；连同三个孤立单测删除，并移除 Bots 测试里调用死 helper 的断言、手工拼装 DTO 后自证形状的测试。PaneReading／TurnReading 中只初始化或只写不读的 thoughts、historyStart、scrolls、processInteracted 与无人调用的 inputText 也已移除。清理后 155 个生产 TS／TSX 模块均从主入口可达；closeRecovery 虽只由测试调用，但负责真实数据库连接释放，保留。

样式删除以真实模板、动态类名及 CSS Module 消费为依据，移除旧 Context／Thought／Summary、工具聚合、过程补页等 26 条无匹配规则及分组中的死选择器；另删除两个旧设置标题类的 4 条规则、未使用的 reveal／file.failed／data-motion 规则，以及与工具模块重复的 tool-error 全局声明。保留动态生成的 tool-output、resize-left/right 及第三方 xterm 规则，不以纯文本未命中作为删除依据。

Rust 删除同模式双重匹配、恒传 None 的 items_bounded 包装层和死参数、确认后立即被覆盖的位置累加、完整游标匹配已证明的重复 turn 检查；实际范围、权限、取消、暂存位置与租约回归保留。前端重复布尔转换及 disabled 按钮的重复点击判断已删。disposed 经故障注入证明有实际作用：latest 返回与 anchor 续体之间卸载时必须禁止开始新读取；保留关闭状态，并在读取入口拒绝，回归先红后绿。

7 个退役协议浏览器脚本及无效 npm 入口已删除；这不代表旧覆盖全部迁移或断线问题已修复。清理后 Web 45 文件／445 单测及 51 项 Node helper／lint、typecheck、lint、build 通过；目录全矩阵／失败重试场景和工具 8 组合通过，日志 `/tmp/ash-deslop-final-{tests,lint,build,timeline,tools}.log`。Rust App 443 passed／2 ignored、Web 119 passed，fmt 与 App／Web all-targets Clippy 通过；确认、竞态、观察与崩溃窗口等 38 项集成测试通过。本轮没有访问用户数据库、重启用户服务或提交代码。

二次清查：Babel AST 逐项核对属性读写后，删除无生产调用的 jumpToItem → jumpTo → history／mountTurn／居中滚动整条链路及 stopFollowing 死 helper，保留 PaneJump、anchor 与 restoreAnchor 的正常阅读恢复；删除 BotOverview 未读 channels 参数、内部 FilePreview 未消费的 path／binary 字段、两个未序列化且无消费者的 Rust ToolInputResponse／ToolResultResponse 旧类型。28 个 CSS Module 未发现其它死本地类；仅额外删除两个项目与 PhotoSwipe 均未读取的 preloader 变量，动态 Git 轨道和第三方 RAII／样式接口保留。

真实 prefix 回归暴露分支切换时旧 ItemStep 在销毁前解引用不可见 Item：已由 Item 的存在性决定非 keyed Show 生命周期，移除不成立的非空断言，不复制旧正文或创建空对象。新增原生 branch-prefix 场景先红后绿，既有节点、选区及焦点断言保持；真实 prefix 含切回原分支重新通过。图片预览旧 Message／Part fixture 无法运行，已迁移为专属原生 Turn／Item fixture，保留原有快捷键、流式节点、附件、延迟解码、嵌套弹窗及 owner disposal 断言，8 组合通过，没有删除有价值的覆盖。

二次验证：Web 445 单测／51 辅助测试、typecheck、lint、build、目录与工具矩阵、显式返回滚动动画、真实 cutover／prefix／文件预览与下载均通过；Rust App 443 passed／2 ignored、Web 119 passed、workspace all-targets check、App／Web all-targets Clippy 通过。日志 `/tmp/ash-deslop-deep-*`、`/tmp/ash-image-migration.log`、`/tmp/deslop3-*.log`；图片、浏览器、后端 fixture 均隔离，未操作用户数据或服务。

## 未扩大范围

当时未完成同实例断线后阅读范围恢复的完整验收，Debug 的固定结果与实时状态也不按本文作为现行契约。未实施已暂缓的 Workflow、共享预算账本、Artifact／验收器、受管 Git worktree 回收或 Gemini 原生协议。未提交或推送代码。
