# Turn／Item 前端对齐审查

日期：2026-11-17。范围：`feat/harness-environment` 当前工具展示、详情读取与 Debug 索引。
本文记录实际发现与验证，不替代唯一任务清单 `todo.md`，不启动已暂缓的新产品能力。

## 本批修复

- **工具参数摘要缺失**：实时、内存和 SQLite 的 `ItemPreview::Tool` 都丢弃了已有
  `ToolPreview.description`。恢复最多 160 个 Unicode 字符的摘要并同步 Rust DTO／生成 TS；
  无资源的 bash／grep／glob／MCP 显示摘要，有资源的工具保留相对路径、行号及导航。
  摘要由生产者提供，不保证脱敏；概览仍不读取完整 input/result 或图片字节。
- **输出误显示 Result JSON**：公开详情实际是 `{Ok:{text,attachments,...}}`／`{Err:string}`，
  旧渲染器只认直接 text/error。现按当前契约显示正文、错误、webfetch Markdown 和附件；
  图片使用原 attachments 索引读取独立资源，复制输出不包含包装对象。执行后的 JSON null
  输入可正常显示，Preparing 不伪造参数。
- **重复的详情生命周期**：工具、正文、思考／摘要共用 `createItemDetail`，统一可见需求、
  租约释放、错误与显式重试；没有恢复旧 toolInput/toolResult 缓存或全量参数预取。
- **Debug 排序和游标错位**：移除客户端 created_at／ID 重排；服务端页顺序为准。刷新逐页
  追至旧范围相接再合并，保留最老游标；到头仍不相接则替换范围，失败保留原索引并可重试。
- **工具回归失效**：`web/tools.test.js` 已由旧 Message／Part、合并 Read 与退役 RPC fixture
  改为当前 ToolDetail 的真实组件回归。没有把旧脚本返回 v15 握手当作完成契约迁移。

## 重连与 Debug 验证

### 断线期间的阅读范围恢复（CHECK-04）

断线使旧历史、目录、成员和详情租约失效。同实例、同分支的已完成主历史暂时只读保留，新观察
从尾页有界向前补齐。补不齐时报告原因，只显示重新验证的历史。浏览器夹具延迟中间页，验证
原正文节点与选区不丢失。

对已完成且被新历史证明完整可见的 Turn，目录和成员作为固定页继续使用，详情重新获取租约，
不卸载正在读的已确认内容。`web/tool-reconnect.test.js` 用独立真实 SQLite/RPC 分别延迟新快照
和详情基线，验证节点、焦点与精确选区保持，并验证离线取消后的活动轮按新快照重建。分支前缀
与活动临时内容不承诺离线连续；未单独注入重连后的详情读取错误。

### Debug 固定事实与实时事实的覆盖顺序（已修复）

Debug 读取器拥有所选范围的固定索引，不把其 Turn 写回实时投影。实时执行状态可向前合并，
但不会覆盖 Debug 的分支端点和独立统计。定向测试先复现刷新后仍显示待处理，修复后在独立
真实 SQLite/RPC Chromium 夹具验证：刷新显示已撤回，原展开节点仍在。迟到固定页不回退实时
完成状态由单元测试验证。

## 长过程上翻后的流式锚点（已修复）

用当前 App／SQLite／RPC 和 Chromium 复现：同一 Item 在后续工具批次中从 −98px 移到 −226px。浏览器探针确认原生滚轮结束后，`process-viewport` 仍反复执行展开恢复；目录和 Turn 更新重算派生展开状态，即使结果没有改变。恢复帧重置阅读意图，并可能跳过紧随其后的滚动记录。

恢复现在只由组真正打开或已加载成员确实向前扩展触发。只按展开变化恢复的对照修好了流式追加，但真实前插时旧首项短暂离开虚拟窗口，使原锚点补偿失效；因此保留按首项身份识别前插的恢复路径，不对尾部追加执行。最终版沿用原断言：长流程同一节点持续在 −18px；延迟前页安装后原节点、UTF-16 选区及偏移保留（32→31px）。未改样式、滚动容器、分页协议或租约。独立 `scroll-area` 未认领定位标记问题不在本次修复范围。

## 删除的旧协议脚本与待迁移覆盖缺口

以下旧脚本依赖已退役的 Message／Part、`session/process` 或 `session/debugMessages`，不再是可运行的当前契约；删除不代表其所有行为已被新测试覆盖：

- `debug.test.js`：Debug 切换标签／会话后的滚动、展开状态持久化、移动端布局及 JSON 对齐，仍需当前 Turn/Item 专项验证。当前 `turn-debug.test.js` 覆盖实际分页、懒详情、选区和分支竞态；同连接观察失败重试由 `debug-reader.test.ts` 覆盖，旧 `debug-subscription.test.js` 已删除。
- `process.test.js`、`process-viewport.test.js`：压缩状态与耗时、流式未完成 Markdown 完成态、长过程焦点／选区迁移等细粒度场景需逐项评估当前语义并补测；旧单层折叠及高度策略不再是契约。当前 `timeline.test.js`、`tools.test.js` 与真实 `turn-cutover.test.js` 已覆盖主要组、工具和阅读连续性，但不声称等价覆盖全部旧场景。
- `process-pagination.test.js`、`process-ranges.test.js`：缓存压力下的分页前插、已卸载阅读锚点恢复及端点边界需要按当前三层范围重新测试；尤其断线后范围恢复仍是上文已复现的未解决问题，不得将旧脚本删除解读为问题解决。
- `transcript-motion.test.js`：旧 Message／Part 实现的 transcript 高度动画几何、动画中途反转及 reduced-motion 断言不再针对现行实现；若重新引入相同动画，需按新 UI 契约独立验证。现有 timeline 的节点连续性不等于覆盖旧动画几何。

### 其余历史浏览器脚本

后续已将剩余 Web 浏览器脚本迁到 RPC 19 Turn/Item 并删除旧夹具。此项迁移不代表浏览器全套通过，
也不代表旧大脚本中的细粒度场景已逐项等价覆盖；当前失败和覆盖缺口见 [简化清单](code-simplification-todo.md#第二批较大收益)。

## 实际验证

- Web 单测：49 个文件、452 项通过；Node helper／lint 测试 51 项通过。
- Web typecheck、代码／样式 lint、生产 build 通过，保留现有大 chunk 提示。
- Rust 4 项聚焦回归覆盖实时、内存、SQL 和 DTO；后续 App 相关测试组 16 项、Web lib 全部
  118 项通过（合计 134 项），App／Web lib Clippy 通过，保留已有依赖提示。
  扩展的 App／Web lib 串行全量运行超过本次 180 秒工具期限，未完成，不计通过；日志为
  `/tmp/ash-tool-review/rust-libs.log`，不以部分输出代替完整收据。
- `test:tools`：1440／375／320／812px × 亮暗主题，摘要不触发详情、大参数完整复制、Preparing
  → Running → Finished、输入节点／选区／焦点、错误、显式重试、Markdown 和图片附件通过。
- 隔离真实 App／SQLite／RPC 的 `turn-cutover.test.js` 通过：历史补页、流式选区、120 次工具、
  过程滚动锚点、详情租约、主视图／看板切换及精确分支。
- 同一独立服务的 `turn-debug.test.js` 通过：完整 148 项／分支前缀 1 项，统计、按需详情、
  延迟页面与 scope 切换；新 Debug 合并边界另有 11 项单测。
- 未验证真实触屏、其他浏览器、真实 Provider／平台；上述成功不覆盖前述断线复现失败。
