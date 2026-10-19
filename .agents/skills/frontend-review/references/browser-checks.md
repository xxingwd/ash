# 浏览器回归方法

## 选择验证边界

优先复用项目已有浏览器测试。渲染与交互问题可以模拟传输边界，但必须驱动真实组件并使用当前协议；持久化、永久删除、复制、恢复、多客户端同步及配置写入使用隔离的真实后端 fixture。不能仅通过 mock 的返回值证明数据库或后端行为正确。

明确哪些内容预期改变，哪些必须保留。先复现故障或证明旧实现为何违反不变量，再添加能抓住该行为的回归。若先运行失败用例，确认失败来自目标行为，而非选择器、不可见节点或 fixture 数据错误。

## 必要的观测

| 对象 | 观测方法 | 要避免的假阳性 |
| --- | --- | --- |
| DOM 身份 | 操作前保存 ElementHandle／节点引用，操作后比较引用和 `isConnected` | 同样的文本或节点数量不能证明原节点还在 |
| 中间重建 | MutationObserver 记录已保存节点及其祖先是否被移除 | 最终节点已恢复时，单次最终检查会漏掉闪烁 |
| 原子切换 | 观察每批 DOM 变化后选中行、标题和正文是否一致 | 只在请求完成后检查会漏掉中间空态和错配 |
| 焦点 | 核对 `document.activeElement` 仍是原控件或合理目标 | 更新后手动再 focus 会掩盖失焦 |
| 选区 | 保存文字、锚点／焦点节点及 offset，检查仍指向预期内容 | 只比较选中文字可能漏掉节点重建与范围变化 |
| 阅读位置 | 同时检查 `scrollTop`、可见锚点节点及其屏幕坐标 | 仅比较 scrollTop 会漏掉上方插入引起的内容位移 |
| 展开与草稿 | 核对 details.open、手动折叠、表单值、输入光标和已加载范围 | 重新打开面板或重填输入后再断言不能证明连续性 |
| 请求与订阅 | 在 RPC／网络边界统计连接、订阅、查询及业务写请求 | UI 看似稳定仍可能反复订阅、重试或重复提交 |
| 布局 | boundingBox、实际 computed style、页面溢出与截图 | CSS 声明不能证明级联后的尺寸正确 |

保存节点的示例（按项目测试框架调整）：

```js
const before = await row.elementHandle();
await row.focus();
await triggerBackgroundUpdate();
await waitForExpectedUpdate();
assert.ok(await before.evaluate(node => node.isConnected && node === document.activeElement));
```

慢请求用可控 Promise／网络拦截暂停到所需阶段，分别检查请求中与完成后。使用状态断言或框架稳定点等待；必要时等待动画帧确认渲染，动画帧本身不能证明异步 IO 已完成。不要用固定大延时让竞态“碰巧通过”。

选择可见的目标区域，例如正文中的文本 Step；折叠思考或隐藏 Tab 中可能有同名文字。fixture 数据必须符合真实状态与身份契约；待处理输入与执行历史的不同位置应按当前产品语义断言。

## 连续性回归矩阵

| 场景 | 关键断言 |
| --- | --- |
| 删除／归档非当前会话 | 仅目标范围消失；其余行、当前正文、草稿和阅读位置稳定；无额外重连 |
| 删除当前会话 | 取消与失败保留原会话；成功时标题、选中行与正文协调切换，无旧内容回闪 |
| 重命名和状态推送 | 原列表项及聚焦控件保留，名称／状态更新；手动折叠不重置 |
| 点击当前项 | 目标未变时不重新订阅、重载或重置阅读位置；窄屏抽屉按预期关闭 |
| 标签页恢复／重连 | 必要观察恢复；正文节点、工具展开、选区与草稿保留；不隐式发送／恢复队列 |
| Agent／归档／命令列表更新 | 同一业务项节点保留；焦点、搜索词与仍有效的键盘选中项稳定 |
| 待处理变执行 | 队列与正文展示符合契约、无重复或丢失；排序变化不遮掉已加载记录 |
| 流式输出与完成 | 稳定前缀不重建；布局与控件占位协调；检查完成态是否丢选区或展开状态 |
| 历史展开与并发新回复 | 原可见锚点及屏幕位置稳定；保留已加载内容；不重复展开或丢记录 |
| 用户暂停跟随 | 滚轮、触控、键盘、滚动条和选区场景不被拉回底部；显式返回后恢复跟随 |
| 弹窗、抽屉和设置 | IME 不误提交，Esc 只关闭最上层；关闭后合理还原焦点；换分类保留表单 |
| 工作区资源和终端 | 切换 Tab／无关会话状态变化不重建查看器或 shell；真实目标变化取消旧 IO |

## 视觉与可访问性矩阵

相关可见修改检查桌面 1440×960、窄屏 375×812；涉及紧凑布局再检查 320×568、横屏 812×375，以及实际断点两侧。覆盖亮暗主题、键盘操作、减少动画偏好与字号放大。不要将模拟窄屏视口等同于真实触控设备验证。

检查输入焦点前后几何不变，按钮与折叠入口键盘焦点可见，触屏目标至少 44×44px、输入字号至少 16px。检查页面横向溢出、抽屉背景隔离、弹层叠放与标题可访问名称。颜色对比度以真实前景／背景组合测量，普通文字至少 4.5:1；截图不能独立证明对比度或完整可访问性。

## Ash 的执行入口

从仓库根目录执行。先读 `web/package.json` 和 `web/README.md`，确认脚本与当前 fixture 契约；这里是定位入口，不冻结依赖版本或机器上的浏览器路径。

```sh
npm --prefix web run typecheck
npm --prefix web test
npm --prefix web run format:check
npm --prefix web run build
```

对实际修改选择相关浏览器脚本，不默认重复运行全部测试：

| 入口 | 范围 |
| --- | --- |
| `test:stability` | DOM、列表、焦点、选区、重连及流式连续性 |
| `test:session`、`test:browser` | 会话写操作、身份、复制、归档／删除及多客户端恢复 |
| `test:history`、`test:queue`、`test:composer` | 历史窗口、待处理输入、发送／停止和草稿 |
| `test:sidebar`、`test:ui`、`test:render`、`test:tools` | 导航、响应式、消息与工具展示 |
| `test:workspace`、`test:panels` | 文件／Git、面板保活与终端交互 |
| `test:settings`、`test:fonts`、`test:theme` | 表单、字体和主题 |

真实后端 fixture 使用独立临时目录，只替换模型为确定性实现：

```sh
# 独立终端运行；端口冲突时用 ASH_WEB_FIXTURE_PORT 指定空闲端口。
cargo run -p ash-web --example browser_fixture

# 另一个终端按 fixture 输出填写 URL 与临时项目路径。
export ASH_WEB_TEST_URL=http://127.0.0.1:8092
export ASH_WEB_TEST_PROJECT=/tmp/ash-browser-EXAMPLE/workspace
# 如需自定义浏览器，设置 ASH_WEB_BROWSER_PATH 为本机实际可运行的 Chromium。
npm --prefix web run test:stability
```

`web/test-helpers.js` 提供真实组件所需的 RPC fixture 与等待工具。模拟当前 JSON-RPC WebSocket DTO，不恢复历史 REST／SSE 接口。Vite 调试时确认 `/rpc` 与资源 `/api` 都代理到上述隔离后端；生产嵌入资源需要重建后才能反映修改。

配置测试只操作 fixture 的模型／技能配置；`test:settings` 最后运行或使用单独 fixture。截图放在忽略的 `tmp/ui-review/`。结束后清理自己启动的 fixture、浏览器与开发服务器，不能终止用户正在运行的服务或提交日志、数据库和生成资源。
