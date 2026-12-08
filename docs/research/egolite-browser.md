# ego(lite) 浏览器有哪些优势？

调查日期：2026-12-08。核对了官方产品页、下载页、技术文档、隐私政策、发布记录与公开的 `ego-browser` 源码和测试。**未安装或运行浏览器、Skill 或其测试，也未复跑任何跑分**。下文区分公开实现、厂商功能说明与厂商自测。

## 结论

**ego(lite) 最有价值的地方，是让你已有的 Codex、Claude Code 或 Cursor 在本机使用已登录的网页，同时在独立的 Space 里跑任务，不打断你用自己的标签页。** 典型用途是读取已授权的后台报表、跨几个站点整理资料，或在测试环境验证登录后的页面。它的优势是这几项能力的组合，不是已证实更省内存、更快打开普通网页，也不是登录保护或人工审批的替代品。[官网](https://lite.ego.app/zh-cn) · [Space 文档](https://lite.ego.app/document/zh/docs/space)

## 产品身份与发布状态

- **ego(lite)** 是 CITRO LABS PTE. LIMITED 的独立桌面 Chromium 浏览器；**`ego-browser`** 是连接外部 Agent 的 Skill 与脚本运行工具。官网指向官方 GitHub [`citrolabs/ego-lite`](https://github.com/citrolabs/ego-lite)，该仓库又指回官网文档。隐私政策的覆盖范围提到扩展，但官网把这里讨论的产品作为桌面程序分发；核对 [Chrome 网上应用店搜索](https://chromewebstore.google.com/search/ego%20lite)时未找到可与官方项目相互印证的同名扩展页。勿把能导入 Chrome 扩展、Agent Skill 和浏览器本体混为一谈。[下载页](https://lite.ego.app/zh-cn/download) · [隐私政策](https://lite.ego.app/privacy)
- 截至本次查阅，官方提供 **macOS（Intel / Apple Silicon）及 Windows Beta**，Linux 仍在路线图。桌面版免费下载、无需注册；外部 Agent／模型费用另计。可复用技能、在浏览器内承载任意 harness 的 Browser ACP 仍列为进行中，不计为已交付。GitHub [`v2.3.0`](https://github.com/citrolabs/ego-lite/releases/tag/v2.3.0) 的发布附件是 `ego-browser-v2.3.0.zip`，不是桌面安装包。仓库 README 的 MIT 声明适用于仓库内容，**不是整个浏览器的开源声明**；本次未找到定制 Chromium 浏览器完整源码，不能从 SDK 推断全部浏览器内部行为。[下载页](https://lite.ego.app/zh-cn/download) · [路线图](https://lite.ego.app/roadmap) · [GitHub 许可证说明](https://github.com/citrolabs/ego-lite#license)

## 优势与证据

| 优势 | 核对结果与边界 |
| --- | --- |
| **复用登录，少做登录脚本** | [官方说明](https://lite.ego.app/zh-cn/download)支持选择性跳过 Chrome 数据迁移；选择迁移时，可复制 Cookie、会话、书签、密码、扩展、标签页和配置。迁移是复制，**不会和原 Chrome 持续同步**。[Space 文档](https://lite.ego.app/document/zh/docs/space)只说已登录网站“通常”可直接访问；站点仍可要求重新验证。此项为厂商功能说明，未实测迁移兼容性。 |
| **并行工作，随时查看或接管** | [Space 文档](https://lite.ego.app/document/zh/docs/space)描述为同一浏览器进程内的多个任务 BrowserContext，标签页及 Cookie／storage 分开，但可利用已有登录环境。[上游 Space 测试](https://github.com/citrolabs/ego-lite/blob/v2.3.0/package/ego-browser/scripts/real-browser-e2e/cases/task-space.mjs#L1-L34)覆盖空间创建、复用、切换、接管和关闭；它不等于对凭证隔离、焦点或并发上限的独立验证。**工作区隔离不等于阻止 Agent 用已授权账号操作。** |
| **一段脚本组合多步，外部 Agent 可接入** | [公开运行器](https://github.com/citrolabs/ego-lite/blob/v2.3.0/package/ego-browser/src/run.ts#L76-L118)确实支持一次运行整段 Node.js 脚本，可将导航、点击、填写、等待等操作合并到一次 Agent 工具调用中；这可能减少模型往返，并不等于所有浏览器操作只发生一次内部通信。“任何 Agent”有前提：能在本机执行命令并访问该浏览器，且相应权限可用。[快速开始](https://lite.ego.app/document/zh/docs/quick-start) · [自定义 Agent 接入](https://lite.ego.app/document/zh/docs/custom-agent-harness) |
| **针对复杂网页的文本快照** | [快照文档](https://lite.ego.app/document/zh/docs/snapshot)描述基于无障碍树的精简文本和元素引用，便于模型直接对控件操作，不必始终发送整页 HTML。[公开 SDK 快照实现](https://github.com/citrolabs/ego-lite/blob/v2.3.0/package/ego-browser/src/driver/observe.ts#L59-L86)确实调用浏览器提供的原生接口并登记引用；[上游跨站 iframe 测试](https://github.com/citrolabs/ego-lite/blob/v2.3.0/package/ego-browser/scripts/real-browser-e2e/cases/page-oopif.mjs#L25-L60)明确检查快照、点击与填写。官网还称覆盖 Shadow DOM 等复杂结构；当前证据不能推广到所有站点、所有框架或所有网页内容，图片文字、复杂 canvas、受限 iframe 可能缺失，页面更新后引用也可能失效。 |

复用登录和文本快照并非独家能力：[Playwright 官方文档](https://playwright.dev/docs/auth)支持保存并复用认证状态，[agent-browser 官方仓库](https://github.com/vercel-labs/agent-browser)也提供文本快照、元素引用和会话持久化。ego(lite) 的区别在于把从日常浏览器迁移登录态、前后台并用、内核快照和外部 Agent 接入做成同一个桌面产品。固定、可重复的 CI 测试仍可优先用 [Playwright](https://playwright.dev/docs/browsers)；只读公开资料时，普通搜索或网页读取通常就够了。[Space 文档](https://lite.ego.app/document/zh/docs/space)

## “最快”有多少证据？

[官网数据](https://lite.ego.app/zh-cn)与 [官方 README 的 Real-World Bench 说明](https://github.com/citrolabs/ego-lite#benchmarks)显示，这是一轮厂商自测：五种 Agent 浏览器工具比较 31 个真实网站任务；使用同一个 `pi`、同一个 `gpt-5.6-sol`（max 思考强度）、同一评分者按逐题标准评分，满足所有要求才算完整成功。

| 工具 | 每任务平均耗时 | 完整成功率 | 每任务平均成本 |
| --- | ---: | ---: | ---: |
| ego-browser | 398 秒 | 93.5% | $1.64 |
| chrome-devtools-cli | 587 秒 | 61.3% | $4.95 |
| agent-browser | 605 秒 | 62.9% | $2.66 |
| browser-harness | 615 秒 | 77.4% | $2.43 |
| playwright-cli | 648 秒 | 71.0% | $3.42 |

按表中四个对照工具耗时分别作分母，ego-browser **少用约 32%–39% 的时间**（对照耗时 ÷ 398 秒约为 1.47–1.63，官网写“快 47%–63%”，两者分母不同）。这测的是 Agent 完成任务的总耗时，不是 Chromium 打开网页的性能；成本也不是浏览器收费，而是该测试的任务运行成本。该组发布材料未提供足够信息核对完整原始轨迹、工具版本及重复试验方差，本次没有独立复现，不能推广为市场“最快”、日常更省资源，或宣称每项任务都更便宜。

两个有用的补充，也都是厂商自测：

- [厂商另一轮 7 模型／28 任务测试](https://lite.ego.app/article/browser-use-benchmark)显示差距随任务和模型变化。单应用任务各方案接近，`playwright-cli` 的整体单次尝试平均费用略低；ego-browser 在该测试中按成功结果分摊失败成本后更便宜。不能把不同基准的百分比合并。
- [Space 文档的 6 并发 `about:blank` 对照](https://lite.ego.app/document/zh/docs/space)给出增量内存约 0.9 GB 对 15 GB、启动约 0.6 秒对 2.5 秒；对照是 **6 个使用 Chrome 配置副本的独立浏览器实例**，不是普通 Chrome 日常使用，也不是其他工具使用共享进程的 6 个上下文。这个小测试说明资源模型的方向，不是重网页的并发保证。

## 权限、隐私与试用建议

[隐私政策](https://lite.ego.app/privacy)说，浏览器数据可保存在设备上，外部 AI 可利用已登录会话读取页面；通过接口提供的网页内容或操作结果会交给外部工具处理，受对方隐私政策约束。启用“帮助改进 ego(lite) 的功能和性能”时，Citro 也可能收集任务原始信息、执行记录、相关网页内容、操作结果及 URL；另有独立的搜索建议与崩溃上报设置。**本机运行不等于页面数据不会发给模型或厂商。** 官方空间文档要求敏感步骤时交还给用户，这不能当作对所有高风险动作的技术强制；[快速开始](https://lite.ego.app/document/zh/docs/quick-start)建议某些 Agent 开放本机执行权限，应谨慎评估扩大后的权限范围。

如果你已经常用 Codex／Claude Code 做后台报表、已登录资料调研或测试站点操作，值得用**独立的低权限测试账号**试两三个只读任务，不必先把个人主配置全部迁过去。用相同任务、模型和权限与现有工具对照，记录完整成功率、用时、模型成本和人工接管次数；验证无误后再决定是否长期使用。涉及发布、删除、支付或敏感资料，保留人工复核，不要把 Space 当安全边界。
