# Web 性能基准

## 当前入口（RPC 20）

`scripts/benchmark-web.mjs` 只构建本仓库内的 `web`（Solid）；不再依赖已移出的 `web-new`。安装 `web` 的依赖和 Playwright Chromium 后，可用以下命令做快速验证。若使用已有 Chromium，可设置 `ASH_WEB_BROWSER_PATH` 指向其可执行文件。

```sh
node scripts/benchmark-web.mjs --runs 1 --updates 3 --cpu 1 --interval 16 \
  --out "$(mktemp -d /tmp/ash-web-benchmark.XXXXXX)"
```

脚本仍测量历史打开、纯文本流、Markdown 流、会话状态和单任务突发五种场景。它只启动本地静态资源服务器，使用 RPC 20 合成快照与读取页，不启动 Ash 后端、不连数据库、不调用模型。历史固定载入 20 个 Turn；由于正文按视口挂载，分别报告 `loadedTurns` 和 `renderedTurns`。长回复使用有界 Item 预览和直接详情查询；流式更新模拟 Item 概览和详情变化提示，客户端按需查询最新详情，验证累计尾文本、稳定段落节点和输入焦点／草稿。会话状态场景仍使用 200 个会话，验证最新标题。下方旧结果使用不同客户端和数据协议，不能作为当前 RPC 20 的可比基线。

## 后端读取剖析

`cargo run --release -p ash-web --example read_profile -- 400 1 512` 使用隔离的合成数据测量真实后端读取。`--copy <临时目录> [--serve]` 仅接受已单独迁移至当前 schema 的临时副本；旧版本会在 App 打开前拒绝，因此 `open_ms` 不包含自动迁移。不得使用用户数据。副本需包含可读取的工具历史；App 打开和关闭可能修改该副本。

## 历史报告：Web / Web New（2026-11-12）

本报告比较当时工作树的两个**实际客户端实现**：`web`（Solid 1.9.17）和 `web-new`（React 19.3.1，未启用 React Compiler）。它不是纯框架跑分；两边的 Markdown、组件库、状态广播和布局实现不同。

## 测量方法

历史入口：当时工作树中的 `scripts/benchmark-web.mjs`。只新增 benchmark 和报告，没有修改应用代码。

- 在 `/tmp` 复制两个客户端的源码快照，复用已安装依赖，在快照中执行各自生产构建；不覆盖工作树中的源码、`dist` 或 TypeScript 构建缓存。
- 同一个 Chromium、1440 × 960、浅色、减少动画偏好。每个样本使用全新浏览器上下文，禁用浏览器缓存；本地静态服务器以 gzip 提供文本资源，不模拟公网带宽。
- 仅替换 WebSocket 边界，真实 JSON-RPC 解码、共享 Projection、客户端 store、组件和 Markdown 渲染均执行。禁止额外 API／外网访问，不连接日常后端、不调用模型。
- 初始快照统一为 **20 条已加载消息**：19 条短历史和一条活动回复。两边都实际挂载 20 个消息节点。真实默认 history_limit 分别为 5 和 20；本实验刻意对齐负载，**不测默认渐进分页、数据库或完整后端打开链路**。
- 两边保留默认宽屏信息面板，内容宽度和具体 DOM 不强行改造成相同；比较的是现有产品实现。
- 每个场景／客户端先预热一次，不计入正式样本；正式轮次交替客户端顺序。流式测量前等待资源、字体和初始滚动稳定。
- 稳定性验证包括：最终累计文本／最新 revision 到达 DOM、第一段稳定正文节点不被替换、草稿及输入焦点保留、无未处理页面错误／意外 RPC。
- 失败样本与截图保留，仍继续执行其他场景；失败样本**不进入性能汇总**，汇总同时给出成功／失败次数。出现失败时脚本最终退出码为 1，而非假装全绿。

### 五个负载

| 场景 | 数据与操作 |
| --- | --- |
| `history-open` | 打开固定 20 条短历史的生产页面 |
| `stream-prose` | 活动回复预置 160 个纯文本段落，再追加 100 个文本块 |
| `stream-markdown` | 预置 55 组标题、链接、中文、列表、TypeScript 高亮和表格，在独立尾段追加 100 个文本块 |
| `session-status` | 200 个会话，保持正文不变，推送当前会话的 100 次标题／用量／revision 更新 |
| `stream-burst` | 与纯文本场景相同的初始正文，在同一个 JS task 中同步注入 100 个独立通知 |

定时场景为每个事件预先安排独立的绝对到达时间，不等上一条 DOM 更新后才发下一条。主延迟包含计划到达至实际投递的排队时间，另保留实际投递至 DOM 的处理延迟，避免卡顿时自动降低负载而低估延迟。

`stream-burst` 是**单任务批量处理微基准**，不等于 100 次真实网络 WebSocket task，也不能与定时场景混合计算一个综合分数。

### 指标定义

- **页面就绪**：从 navigation time origin 到目标正文和输入框出现后的两个 RAF。不是 Lighthouse TTI、INP，也不保证所有代码高亮与字体已完成。
- **主线程任务耗时**：CDP `TaskDuration` 的差值，包含脚本、GC、样式／布局等主线程工作及测量器本身。定时／突发场景只测更新窗口；历史场景单独测启动窗口。不是操作系统 CPU 使用率。
- **更新 P95**：计划到达至 MutationObserver 观察到累计正文／不小于该 revision 的最新状态。允许框架合并中间状态；它是 DOM 新鲜度，不是每个中间状态都被单独绘制，也不是实际屏幕呈现时间。
- **实际投递后 P95**：不含投递之前排队的部分，不能单独用它表示用户等待。
- **长任务**：与更新窗口相交的 ≥50 ms 主线程任务。RAF 间隔仅为辅助证据；不将两帧空闲窗口当作历史打开时间，也不以单次 burst 估算持续 FPS。
- **JS 加载量**：资源／字体稳定后 Resource Timing 的 `.js` `encodedBodySize` 之和，含实际加载的预加载和懒加载依赖；不是仅看入口 chunk，也不是所有构建产物总和。
- **堆内存**：计时结束后主动 GC，再读取 JSHeapUsedSize；只作辅助信息，不是进程 RSS 或全部 DOM／浏览器内存。
- **DOM 增删**：MutationObserver 的直接 addedNodes／removedNodes 计数，不递归计算被增删子树的所有后代。第一段保留不等于所有节点均未变化。

轮次级耗时使用中位数，事件延迟 P95 汇总成功样本中的事件。样本来自同一共享宿主机，未做 CPU 绑核或置信区间估计。

## 环境与执行

- Linux x86_64，AMD Ryzen 7 5700X（8 核／16 逻辑 CPU）。
- Node v26.11.1；Chromium 158.0.8127.18。
- 压力组：4× renderer CPU 降速，100 updates × 16 ms，约 62.5 次／秒，每侧每场景 7 轮。
- 常规节拍组：不降速，100 updates × 50 ms，20 次／秒，每侧每场景 3 轮。

`PROTOCOL.md:299` 描述 Runtime 约 50 ms 的发布缓冲（生命周期／读取屏障等会提前 flush）。因此 16 ms 组明确属于压力场景，不代表默认服务端发布节奏；4× CPU 降速也不是某一真实手机型号的等价模拟。

当时的运行命令（仅用于复现历史工作树；输出目录应使用新的路径）：

```sh
node scripts/benchmark-web.mjs \
  --runs 7 --updates 100 --cpu 4 --interval 16 \
  --out /tmp/ash-web-benchmark-stress

node scripts/benchmark-web.mjs \
  --runs 3 --updates 100 --cpu 1 --interval 50 \
  --out /tmp/ash-web-benchmark-normal
```

产物包含源码快照和 SHA-256、工作树状态、构建日志、资源清单、逐轮／逐事件原始数据、独立预热结果、失败截图及汇总。生成资源不加入仓库。

## 测量结果

两组使用相同应用源码快照：

- `web` SHA-256：`55e0f48d236d51b004253b3a8c7ce73c74698903880d45123779c0d82815c49c`
- `web-new` SHA-256：`3b0c906bec6e49129577422c48f9b3b42cf5c1ca01930550b03448f76d0dde55`

### 原速、50 ms 节拍（每侧每场景 3 轮）

单位均为 ms；主线程耗时为整个 100 次更新窗口的累计值，不是每次更新值。除单任务 burst 外，输入历时约 5 秒。全部 30 个正式样本及 10 个预热样本有效。

| 场景 | Solid 主线程 | React 主线程 | React / Solid | Solid 更新 P95 | React 更新 P95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 160 段纯文本追加 | 596.1 | 1619.7 | 2.72× | 21.5 | **16.6** |
| 55 组 Markdown 追加 | 1174.8 | 2067.8 | 1.76× | **29.5** | 35.2 |
| 200 会话、当前状态更新 | 472.0 | 1380.2 | 2.92× | 20.7 | **15.7** |
| 单任务 100 次突发 | 15.5 | 81.0 | 5.21× | **25.6** | 76.0 |

固定 20 条短历史的页面就绪：**Solid 168.7 ms，React 359.9 ms**；启动主线程耗时分别为 176.6／339.0 ms。

**含义：**正常节拍下两者都跟得上。Solid 端计算预算较小，但不等于所有事件的可见延迟都更低：旧端按 RAF 发布可能等待下一帧，React 端立即通知在轻负载的纯文本／状态更新中取得更低的 P95。不能把主线程耗时倍数直接说成“交互快几倍”。

### 4× CPU、16 ms 压力节拍（每侧每场景 7 轮）

除 burst 外，计划输入历时 1.6 秒。下表只汇总有效样本；Markdown 的 React 性能值是 **6 个成功样本条件下**的结果。

| 场景 | Solid 主线程 | React 主线程 | React / Solid | Solid 更新 P95 | React 更新 P95 | 有效轮次 Solid / React |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| 160 段纯文本追加 | 1333.8 | 5996.1 | 4.50× | 43.9 | 4160.2 | 7/7、7/7 |
| 55 组 Markdown 追加 | 1863.9 | 7594.7 | 4.07× | 297.0 | 5755.7 | 7/7、**6/7** |
| 200 会话、当前状态更新 | 1124.6 | 4982.5 | 4.43× | 25.6 | 3268.0 | 7/7、7/7 |
| 单任务 100 次突发 | 55.5 | 315.3 | 5.68× | 48.7 | 311.0 | 7/7、7/7 |

固定 20 条短历史的页面就绪：**Solid 614.9 ms，React 1262.0 ms**；启动主线程耗时分别为 708.8／1467.4 ms。

定时更新窗口的墙钟历时中位数：

| 场景 | Solid | React |
| --- | ---: | ---: |
| 纯文本 | 1649.2 | 5996.7 |
| Markdown | 1880.6 | 7603.5 |
| 状态推送 | 1633.6 | 4985.7 |

**排队不能省略：**压力组纯文本的 React 实际投递后 P95 为 64.0 ms，看似不夸张，但事件投递迟到 P95 已达 4107.8 ms；从计划到达计的 4160.2 ms 才能体现积压。Markdown 中 Solid 也超出帧预算（更新 P95 297 ms、长任务中位数 18 个），并非完全流畅。

### 加载量与辅助观察

| 固定短历史页面，资源稳定后 | Solid | React | React / Solid |
| --- | ---: | ---: | ---: |
| 实际加载 JS，gzip bytes | 219621（214.5 KiB） | 732017（714.9 KiB） | 3.33× |
| 实际加载 CSS，gzip bytes | 19895（19.4 KiB） | 71258（69.6 KiB） | 3.58× |
| GC 后 JS heap（压力组中位数） | 9.1 MiB | 16.6 MiB | 约 1.83× |

React 实际首载包括 `resources` chunk **118664 gzip bytes**，尽管当前显示的是信息 Tab；入口主 JS 本身为 452647 gzip bytes，Solid 入口为 138217 bytes。**不能只比较入口 chunk 就代替页面总加载量。**本地 gzip 传输无带宽限制，表中就绪时间不预测公网首屏时间。

Markdown 初始原文同为 12955 个 UTF-16 code units，正文段落宽度分别为 752／760 px，后续测量窗口末的整页 DOM 约为 2913／4049 个节点。100 次追加中，旧端记录约 5 次 addedNodes、0 次 removedNodes；React 记录 660／165 次。两者在有效样本中均保留第一段正文和输入草稿／焦点，故 DOM 变更计数本身不是稳定性失败，也不能据此断言整篇重建。

### 失败与可复核产物

- 完整压力组：Solid **35/35** 正式样本有效；React **34/35**。React `stream-markdown` 第 5 轮在全部投递后等待最终 DOM 标记超时（额外等待阈值 10 秒），截图仍为原始 Streaming tail，未出现追加内容。该轮不进入任何性能均值／中位数；根因未定位，不能仅凭超时断言 React 框架缺陷。
- 压力组 10 次独立预热均有效。常规组两端均 **15/15** 正式样本有效，10 次预热均有效。
- 较早一次中止的压力试跑还在 React `stream-prose` 第 6 轮捕获 **minified error #185（Maximum update depth exceeded）**，最后文本已到达 DOM 后因未处理错误判失败；完整重跑未再复现同一错误。因此它是一次待复现的压力异常，不将它计入完整 7 轮的分母，也不把先前成功数据拼入最终结果。暂无证据证明根因属于 store、滚动 effect 或第三方组件。

产物位置：

- 完整压力组：`/tmp/ash-web-benchmark-20261112-cpu4-complete/{summary,raw,warmups,environment}.json`
- 常规节拍组：`/tmp/ash-web-benchmark-20261112-native50/{summary,raw,warmups,environment}.json`
- 压力超时截图：`/tmp/ash-web-benchmark-20261112-cpu4-complete/failure-react-stream-markdown-1794463675664.png`
- 早期中止试跑：`/tmp/ash-web-benchmark-20261112-cpu4.log`，以及 `/tmp/ash-web-benchmark-20261112-cpu4/failure-react-stream-prose.png`

**结论：当前 React 实现在正常节拍下响应可用，但资源／主线程预算明显更高，压力场景的余量和稳定性弱于旧 Solid 实现。优化应先针对当前状态更新扩散和依赖加载，而不是据此得出 React 必须重写成 Solid 的结论。**

## 已确认的代码路径与优化方向

以下是代码事实与待验证假设的区分，不是对 CPU 差值的精确归因。

1. **收敛流事件的状态更新范围。** `web-new/src/store.ts:447` 的 message_update 调用 `facts.apply(event)` 后执行 `publish(factState())`；`factState()` 重建 sessions、messages、branches、所有会话 history paths、processes 和 queues。`publish()` 通知全部 listeners；`useAsh()` 订阅整个根快照，App、Conversation、MessageView、PartView 和资源面板均有订阅。`memo(MessageView)` 不能阻止自身外部 store 订阅更新。应先保持未变化 entity/slice 的身份、增量维护路径和分区订阅，再评估通知合帧，而非只给组件继续套 memo。
2. **不要把 trim 的 RAF 当作通知合帧。** React store 的 RAF 只调 `facts.trim()`。旧端 `web/src/controller.ts:89` 则按脏通道 RAF 合并，并在 Solid batch 中发布。两者是具体实现差别；尚未做消融，不能承诺只改 RAF 就消除差距。
3. **资源按 Tab 再分包。** 宽屏默认打开信息面板，`resourceVisited` 随之为 true，立即触发 lazy Resources。`web-new/src/resources.tsx:22` 静态导入文件、Git、网页、Agent 和文件预览；Git／源码预览又静态引入 Pierre diffs。故未访问文件／Git Tab 时也加载它们的依赖。应保留已访问 Tab 的生命周期，只将首次功能加载拆开，不用卸载保活面板换跑分。
4. **Markdown 成本需要单独消融。** 活跃文本每次变化都会把当前完整 text 传给 Streamdown，定制 remark 插件遍历收到的 AST，运行时设置 `isAnimating` 并采用 streaming 渲染模式。尚未证明 Streamdown 每次全量解析、某插件占主要 CPU，或全部历史 Markdown 都昂贵重算。先收敛订阅，再单独测试 Markdown／动画／高亮／滚动，不能把差值全归因于 React 核心。

## 验证与交付

- 两侧隔离生产构建成功。
- 完整正式测量共 100 个样本：99 个有效、1 个超时失败；另有 20 个有效预热样本。失败没有混入性能统计。
- 最终脚本额外 smoke：`--runs 1 --updates 2 --cpu 1 --interval 50`，五场景／两客户端共 10 个正式样本及 10 个预热样本通过；产物 `/tmp/ash-web-benchmark-final-smoke`。
- `node --check scripts/benchmark-web.mjs`、Prettier 检查及 `git diff --check` 通过。
- 未修改应用实现、依赖清单或现有测试；只新增脚本与本报告。测试自建浏览器和本地静态服务已关闭。

## 范围之外

没有修改性能瓶颈，没有执行完整功能回归；没有测试真实网络、数据库、模型速度、原生移动设备、Firefox／Safari、滚动暂停与全量选区矩阵，也没有做 React Compiler 或依赖库替换的消融。没有由本次测试宣称整体视觉、样式工程或可访问性验收通过。
