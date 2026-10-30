# 流事件整理与工具参数展示

状态：已实现。保留现有事件与协议，只修展示、做局部行为保持型整理；不替代 DESIGN.md 或 PROTOCOL.md。

## 保持的边界

- ModelEvent 仍为 Text、Reasoning、Continuation、ToolCall、Usage、Stop 六种；错误走流的 Result。
- Provider 参数碎片仍由 PendingCall 累积，收齐后才发完整 ToolCall。
- Agent → Runtime 仍为 Tail（替换临时尾部）、Tool（按 Part ID 更新）、Commit（带确认回执）。
- Runtime → Web 仍使用现有 Change、快照和完整 message_upsert；客户端不重放 token delta。
- Commit 仍需等待确认；任务 Outcome 仍表示最终执行结果。

不新增工具 start/delta、ModelCallKey、Reset/Upsert、审批、工具输出流或通用 reducer。

## 工具参数展示

Preparing 已带完整原始 input_text，之前前端将其一律映射为 {}，导致参数摘要要等 Running 才出现。

现在前端分别处理摘要与详情：

- 合法 JSON 对象用于现有参数摘要。
- Preparing 详情和复制保留原始输入，包括空串、畸形 JSON 和非对象 JSON；不伪装成空参数。
- Running、Finished 继续使用结构化 input；DTO 如实标注为 Json，非对象值不会当作参数对象访问。
- 工具展示适配统一提供 inputText；删除可选原文的格式化回退函数，以及未完成调用的虚构成功结果。
  详情文本按需生成，未展开的结构化参数不提前格式化。
- 同一 Part 的工具卡片、焦点和手动展开状态保持连续；完成时允许现有的保状态节点移动。

这修复参数收齐后的展示，不提供模型生成参数过程中的实时流，也不改变执行边界的 JSON 校验。

## Agent 内部整理

### 工具批内原位写回

execute_tool_batches 使用已有 futures::StreamExt::for_each_concurrent，直接借用互不重叠的可变 Part，
工具函数原位更新，不再入口克隆并返回整个 Part；移除完成结果 Vec、逐项 ID 查找和重复工具过滤。
并发数量直接由八个 Part 的批大小限制，不重复配置第二个上限；事件发布仍保留所需的独立快照。

仍按 parts.chunks_mut(8) 分批：每八个 **Part**，不是每八个工具。批内并发、原数组顺序、批间屏障、
工具生命周期发布和整批后的确认时机不变。不改为跨批 buffer_unordered 滚动并发，也不提前丢弃工具 future。

### 内容转换与发布分开

ResponseAccumulator::apply(event, route) 同步处理事件，不发送消息；update 是小型异步包装，保留：

- 新 Part 和用量事件立即发布。
- 同一 Part 追加按原有 50ms 门槛发布。
- 发送前更新思考耗时，发送后记录 last_published。
- Stop 的最终尾部发布以及 EOF、错误、取消的原有收尾规则。

本地 &mut 累积不需要改成不可变 fold。Part ID 和时间仍在现有方法中生成，不为形式纯粹引入中间事件、
时钟框架、dirty 集合或共享锁；Tail 仍复制完整临时尾部，不宣称消除复制或显著降低总代码量。

## 取消与事务

保留现有 biased select! 的取消优先级。不直接替换为 CancellationToken::run_until_cancelled：
二者在操作与取消同时就绪时的选择不同。不使用 take_until 混淆取消与 EOF，不用 filter_map(Result::ok)
吞掉错误，不因 drop Commit 的等待 future 而假定数据库事务已撤销。

## 验证

新增回归覆盖：

- Preparing 的合法、畸形、空和非对象 JSON，原始详情与缓存；Running/Finished 非对象输入及无结果语义。
- 真实前端组件 Preparing → Running → Finished 的卡片身份、焦点、展开状态与复制。
  浏览器使用模拟 RPC 驱动当前协议，覆盖 1440px / 375px、亮 / 暗主题，不写用户配置。
- 同步内容转换、文字/思考合并、Provider route 和用量单调性。
- 混合工具与非工具 Part 的批间屏障、并发、顺序、身份及跨批取消收尾。

已通过：

- cargo test --workspace --locked（包含 Agent 67 项与 Web 20 项，原有忽略测试保持忽略）。
- cargo clippy -p ash-agent -p ash-web --all-targets --locked -- -D warnings。
- cargo fmt --all -- --check。
- npm --prefix web test：153 个测试。
- npm --prefix web run typecheck、build、format:check。
- npm --prefix web run test:tool-input：四组视口/主题浏览器回归。

- npm --prefix web run test:tools：工具预览、文件/行号/diff/网页交互、复制、键盘、稳定分组、主题与窄屏回归。

Grep 标题遵循 docs/web-tools.md 的专项约定，保留 pattern、path、include。
修正了与该约定和现有单测冲突的浏览器断言，并继续验证展开输入中保留完整 include 参数；未修改生产标题逻辑。

未运行性能基准；不据此推断吞吐、内存或真实 Provider 的时序收益。

## 与 Context 架构整合

上述 web 重构已整合进 extensions-context。Runner 借用模型客户端，同时继续持有显式 State；
工具批使用同一候选 Capabilities，Context 和工具效果通过 ValidatedTransition 校验，存储确认后才
替换当前状态。压缩先对候选上下文准备并检查后续请求，确认成功后复用已准备请求。

Runtime 的 current_step 从临时尾部和已确认 Parts 派生，跳过 Context；Context 仍通过同一条
Message upsert 展示在可折叠过程区。初始化的 Context 提交有真实修订通知，不能当作模型 token 推送。
ToolProgress.input 的 Json 类型和原文展示保持 web 的定义，协作等待识别使用 send_message /
create_agent 的 sync 模式及 cancel_request；旧 wait_agent 不再使用。
