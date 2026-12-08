# Ash Web 中英文排版：一手参考调查

调查时间：2026-12-07。核对 GitHub Primer、IBM Carbon、VS Code 官方文档／固定提交及 W3C 规范；Primer 另核对 11.10.0 发布包。这一部分是外部证据，不代表 Ash 的当前实现或浏览器验收结果。下文 `px` 对照值以 `1rem = 16px` 为名义基准，不是固定用户浏览器的根字号。

## GitHub Primer：字号、行高、字重按角色组合

- [Primer Typography Foundations](https://primer.style/product/getting-started/foundations/typography/) 建议用 `rem` 字号、按角色定义无单位行高，通过 `font` 简写 token 组合字重、字号、行高、字体。强调层级靠排版而非只靠颜色；视觉字号也不应反过来决定 HTML 标题级别。
- [Typography Primitives](https://primer.style/product/primitives/typography/) 与 [基础 token](https://github.com/primer/primitives/blob/c69c03777f705fc25d89aa941e162cb51c6e2a06/src/tokens/base/typography/typography.json5#L114-L157)、[功能 token](https://github.com/primer/primitives/blob/c69c03777f705fc25d89aa941e162cb51c6e2a06/src/tokens/functional/typography/typography.json5#L262-L396) 一致：常规界面正文为 `.875rem / 1.5`，大正文 `1rem / 1.5`，小正文 `.75rem / 1.625`；代码块为 `.8125rem / 1.5`，行内代码为 `.9285em`，相对所处段落字号。源码还为 [UI/正文与等宽代码](https://github.com/primer/primitives/blob/c69c03777f705fc25d89aa941e162cb51c6e2a06/src/tokens/functional/typography/font-stack.json5#L14-L55) 分开定义字体栈。可借鉴的是角色配对，具体字库不是 Ash 的选型依据。
- **4px 是节奏参考，不是所有实际行高的断言。** Foundations 提到行高与 4px 网格对齐；[11.10.0 发布包](https://registry.npmjs.org/@primer/primitives/-/primitives-11.10.0.tgz) 中 `dist/css/{base,functional}/typography/typography.css` 保留了以上无单位比例：按 16px 根字号，三种普通案例分别有 14 × 1.5 = 21px、12 × 1.625 = 19.5px、13 × 1.5 = 19.5px。不能据此要求所有行盒、容器高度或滚动坐标是 4px 的倍数。

## IBM Carbon：同字号可以有紧凑与阅读两种行高

- [Carbon Type Sets](https://www.carbondesignsystem.com/elements/typography/type-sets/) 的 Productive 用于信息密集的产品，基准 14px；Expressive 基准 16px，可用于更有表达性的网页内容。Productive 的 `body-compact-01` 为 14/18px（短段落与组件），`body-01` 为 14/20px（较长段落），`label-01` 为 12/16px，不能代正文；与两种正文配对的标题仍是 14px，但用 600 字重而非把字号都抬高。
- [Sass 样式映射](https://github.com/carbon-design-system/carbon/blob/a8bedf3ce5859f63fc47749bb3ced0b72e6d9065/packages/type/scss/_styles.scss#L101-L159) 证实 compact 与长正文共用同一档字号，行高写作 `1.28572` 与 `1.42857`；[字号尺度](https://github.com/carbon-design-system/carbon/blob/a8bedf3ce5859f63fc47749bb3ced0b72e6d9065/packages/type/scss/_scale.scss#L12-L40) 把名义像素转换为 `rem`。官方说 Productive 标题 *fixed*，是指字号不跟断点变化，不是禁止浏览器缩放。对 Ash，更有参考价值的是区分紧凑控件与长文本，而非给不同面板各做一把字号尺。

## VS Code：工作台、对话与等宽工具各有职责

- [工作台 CSS](https://github.com/microsoft/vscode/blob/8b65c0c9f7713671336e55ef4feb00e355dbaf09/src/vs/workbench/browser/media/style.css#L10-L60) 的 `.monaco-workbench` 为 `13px / 1.4em`，且按平台及 `:lang()` 指定 CJK UI 字体回退，例如简中 macOS 用 PingFang SC、Windows 用 Microsoft YaHei、Linux 列出 Source Han Sans SC/CN，另有独立等宽字体栈。不能把一个 CSS 基准当作 VS Code 全产品字号，也不应把 Electron 工作台的 `px` 原样搬到 Ash Web。
- [对话 CSS 的字号变量](https://github.com/microsoft/vscode/blob/8b65c0c9f7713671336e55ef4feb00e355dbaf09/src/vs/workbench/contrib/chat/browser/widget/media/chat.css#L10-L30) 相对对话容器基准定义 `em` 档位；[Markdown 规则](https://github.com/microsoft/vscode/blob/8b65c0c9f7713671336e55ef4feb00e355dbaf09/src/vs/workbench/contrib/chat/browser/widget/media/chat.css#L945-L953) 采用中档和 `1.5em` 行高，终端命令请求改走等宽字体。
- [VS Code 无障碍文档](https://code.visualstudio.com/docs/configure/accessibility/accessibility#_zoom) 将整窗缩放持久化为 `window.zoomLevel`；[编辑器字号](https://github.com/microsoft/vscode/blob/8b65c0c9f7713671336e55ef4feb00e355dbaf09/src/vs/editor/common/config/editorOptions.ts#L2193-L2202) 与[编辑器行高](https://github.com/microsoft/vscode/blob/8b65c0c9f7713671336e55ef4feb00e355dbaf09/src/vs/editor/common/config/editorOptions.ts#L3529-L3546)、[终端字号与行高](https://github.com/microsoft/vscode/blob/8b65c0c9f7713671336e55ef4feb00e355dbaf09/src/vs/workbench/contrib/terminal/common/terminalConfiguration.ts#L223-L239) 则有各自设置。这里的借鉴是工作台缩放与工具渲染度量职责不同；不是建议 Ash 第一版新增多套面板字号设置。

## W3C：用可观察结果验收，不把阈值当默认样式

| 条款 | 规范含义 | 对工作台的验证 |
| --- | --- | --- |
| [WCAG 2.2 1.4.4 Resize Text（AA）](https://www.w3.org/TR/WCAG22/#resize-text) · [解释](https://www.w3.org/WAI/WCAG22/Understanding/resize-text.html) | 字幕及文字图像之外，文字能在不依赖辅助技术时放大至 200%，不损失内容或功能。解释明确支持至少一种机制即可，浏览器整页缩放可以满足；标准不指定使用 `rem`，也不强制产品自建字号设置。 | 实测浏览器 200% 和中间档的侧栏、标题、输入、工具输出、对话框；不能以 computed `font-size` 或应用内滑块的倍率代替整体验证。 |
| [WCAG 2.2 1.4.10 Reflow（AA）](https://www.w3.org/TR/WCAG22/#reflow) · [解释](https://www.w3.org/WAI/WCAG22/Understanding/reflow.html) | 对通常纵向滚动的内容，等效 320 CSS px 宽下不能丢内容或功能，不应要求双向滚动；只豁免使用或理解上确实需要二维布局的部分。1280 CSS px 窗口的 400% 缩放是例子，不等同 1.4.4 的 200%。 | 普通对话、设置、导航和操作要能重排；需保留二维结构的局部内容单独判断，不能把整个工作台当豁免。 |
| [WCAG 2.2 1.4.12 Text Spacing（AA）](https://www.w3.org/TR/WCAG22/#text-spacing) · [解释](https://www.w3.org/WAI/WCAG22/Understanding/text-spacing.html) | 对适用的文字样式，同时覆盖行高 `1.5`、段后至少 `2em`、字距至少 `.12em`、词距至少 `.16em`，不改其他样式，内容和功能不丢失。允许略去语言／文字系统不使用的属性。此项不是默认排版处方，也不要求应用实现自己的间距设置。 | 以用户样式覆盖，用中英文混排样本检查切边、重叠、焦点可见、操作可达性。必要时让紧凑控件长高／折行；省略信息应能通过焦点或激活查全。 |

技术上，[CSS Values 4 的 `rem`](https://www.w3.org/TR/css-values-4/#rem) 以根元素字号为基准，[CSS Inline 3 的无单位 `line-height`](https://www.w3.org/TR/css-inline-3/#propdef-line-height) 以当前元素字号乘比例，计算值继承的是比例；一个明确的行高值不保证有图标、子行内元素或不同基线的实际混排行盒等高。[CSS Fonts 4 §5](https://www.w3.org/TR/css-fonts-4/#font-matching-algorithm) 按文本字符／字簇及字形支持回退，所以只看计算后的 `font-family` 列表不能证明中英字形实际用了哪款字体。混排应实看平台回退、中文标点、加粗字形、路径、数字和终端中文字符；[W3C《中文排版需求》行首行尾禁则](https://www.w3.org/TR/clreq/#prohibition_rules_for_line_start_end) 可作为标点换行样本参考，不是 WCAG 新增条款。

## 对 Ash 的直接启发（设计推导，非外部标准）

- 用少量**语义文字角色**集中维护字号、行高、字重；紧凑标签、控件、长文、等宽内容的职责不同，却可以共享同一套基本尺度。中英文不各自叠字号修补；先验证真实字体回退、标点和对齐，再判断是否需要调整。
- 把无单位的用户文本缩放、以 `rem` 表达的文字尺度与 `.25rem` 的垂直间距节奏分开讨论。`.25rem` 可规范设计者能控制的 `gap`、padding 与段距默认值；不要求字形、自然换行后的内容、输入高度或 ScrollTop 按网格取整，也不把面板宽度当作字体倍率输入。窄窗适配靠布局重排，并可保留有明确输入可用性理由的移动端基准差异。
- 流式与完成态应共用排版角色；改变字级后要用中英文、窄窗、亮暗主题和浏览器缩放检查裁切、溢出及控件可达性，并在重排时观察滚动锚点、选区和焦点是否保留。以上是实施后的验收建议，本次外部调查不等于通过。

## Ash 当前实测

用当前工作树、真实 Vite 前端与 mock session 在 Chromium 测量；视口为 `1440×960` 与 `375×812`（窄屏模拟触摸），字体加载完成后取 computed style。未读取用户数据，未更改页面 CSS。表内为默认浏览器字号下的 px；行框不等于字行的 `line-height`。

| 区域 | 桌面：字号 / 行高 | 窄屏：字号 / 行高 | 补充 |
| --- | --- | --- | --- |
| 最终回复、过程里的普通正文 | 14 / 23.8 | 14 / 23.8 | 共用 Markdown `1.7` 行高 |
| `Worked`、工具标题 | 13 / 19.5 | 13 / 19.5 | 可见行框都是 24px |
| 代码块文字 | 12 / 21.6 | 12 / 21.6 | 等宽；字号比工具预览还小 |
| 编辑框 | 14 / 26 | 16 / 24 | 桌面样例保留两行高度，移动端为一行 |
| 侧栏会话 | 13 / 19.5 | 未展开抽屉测量 | 桌面行框 30px、字重 500 |
| 设置外观 | 正文/小标题 14，选择器 13 | 未测 | 源码的辅助描述为 12 / 1.6 |

项目已有 12/13/14/16px 四级全局字号，以及独立的界面字体栈和代码字体栈。外观设置通过 `ash.fonts` 分别保存中英文字体选择，并更新全局 `--font-family`；这不是文字缩放。正文、侧栏和资源区仍有直接写的 `rem`，只调整现有字号变量不会让所有地方一起变化。代码依据：[共享尺寸、Markdown 与编辑框](../../web/src/styles.css)、[工具行](../../web/src/components/tool-row.module.css)、[状态行](../../web/src/components/message-status.module.css)、[侧栏](../../web/src/components/sidebar.module.css)、[设置](../../web/src/settings.css)、[字体选择](../../web/src/font-preferences.ts)和[字体偏好应用](../../web/src/fonts.ts)。

## 推荐基线（候选，尚未应用）

| 角色 | 默认字号 / 行高 | 用法 |
| --- | --- | --- |
| 辅助 | 12 / 18–20 | 时间、文件次数及设置说明；不承担主要信息 |
| 紧凑标签 | 13 / 约 20 | 导航、工具名、`Worked`；过程标题外层仍是 24，字行不必强改成 24 |
| 界面正文 | 14 / 21–22 | 表单、对话框、资源说明 |
| 执行过程正文 | 14 / 24 | 可自然换行，普通字行占 6 格；条目间窄屏 1 格、桌面 2 格 |
| 最终回复 | 桌面 15 / 24，窄屏 16 / 26 | 长文阅读，独立于过程网格；Markdown 标题用 600 区分层级，不把设置页做成文档页 |
| 面板与设置标题 | 16 / 24 | 重要面板标题，600；普通表单标题不必全部升级 |
| 命令、代码、参数 | 13 / 20–22 | 使用现有等宽栈；展示中英混排的人类说明仍用正常界面字体 |

默认保留 Inter 与苹方／微软雅黑／思源黑体候选字体栈及用户选择，不新增全量 CJK 字体下载；普通说明不升级为等宽字体，仅给命令、参数、代码等保留等宽，耗时数字继续使用等宽数字。正式落地时在实际平台验证字体缺字回退、500/600 字重和亮暗主题的辅助文字对比度。

字号设置只保存一个无单位比例（如 1、1.125、1.25），由共享角色字号以及 `0.25rem × 比例` 的过程网格消费；保留浏览器字体/页面缩放，不用 CSS `zoom` 或缩放整页。独立控件的最小触控面积不缩小，文字变大时容器可增高。网格只约束过程的紧凑标题行框、普通正文行高与条目间距，不强制表格、代码块、图片、展开详情或整个站点凑整，不计算宽度，不量化滚轮；段落开头仍是独立的自动定位问题。

实施顺序：先在外观现有预览与会话上比较候选字号，确认紧凑过程和最终回复的层级；再迁移侧栏、设置、资源区中相同语义的直接字号声明。将现有 `test:fonts`、`test:theme`、`test:process-status` 与浏览器 200% 缩放、窄屏/横屏、回底和阅读锚点验证作为实现检查项。候选字号并未在本次调研替换或验收。
