# 会话、观察与 Item 读取收敛 TODO

目标：替换重复实现，优先同时减少执行工作和维护代码；不以新增缓存、通知或订阅换低频收益。本轮保持 SQLite 单写者、单 Runtime、RPC 形状、订阅范围和 schema 不变。验证仅使用临时／合成数据。按生产和测试分别看行数，不把并行修改算进本轮。

| 项 | 实现目标 | 不变量和验收 |
| --- | --- | --- |
| [x] R1 平铺 Item 页 | 先选身份再用组页的物化器，仅预览入页的 live Item；移除第二套预算转换。 | 保留 public parts（包括 timeline 排除的空白项）、持久优先、所有游标方向及 UTF-8／共享字节预算、flat tail 和 group 约束。对照持久／临时重叠和长队列。 |
| [x] R2 Timeline 输入 | 删 Runtime 的重复 live cursor 向量，目录使用原始 live facts，组员用已验证窗口；仅在可删生产分支时隔离 oracle mask。 | 保留 exact 测试 oracle、尾组／旧组端点、隐藏空洞和临时／持久重叠；跑 bounded 对照。 |
| [x] R3 快照安装 | 收成一个 Watcher 安装历史／队列租约入口；分支替换尽量复用同次操作中的公共项目、成员、分支和队列读取。 | 保留独立观察状态与回执顺序、不同限制下独立生成的历史页／预算／范围，不切片代替，不加跨操作缓存。验证自定义 history limit 和分支替换。 |
| [x] R4 Runtime 重读 | Stop 已含根时不再追加根；分支预检把已有 root 带到后续，不为同一个 ID 再读 Session。 | 保留缺失和子级处理、事务内复验、重放、取消及 Stop barrier 顺序。 |
| [x] W1 冷会话加载 | 会话快照直接提供可见归属项目，删主会话／看板的二次等待。 | `/projects/:id` 仍用项目目录；隐藏 Bot 仍查 owner、503 保留 URL 可重试；看板保持无权／缺失反馈。模拟项目目录迟到，断言会话只订阅一次。 |
| [x] W2 订阅退役 | 最后释放和主动 forget 共用带身份检查的销毁路径。 | 既有 observation 只通知和退订一次；晚到的订阅回执仍退订，不影响重建观察。测在途读取和 stale handle。 |
| [x] W3 路由反馈 | 将 loading/missing/error 放到拥有它的 primary surface，删平行字段和分散清空。 | 验证失败→Bots、Back、同一目标重试和切看板；原有草稿/焦点行为不变。 |
| [x] W4 Bot 频道刷新 | 删 `channelsLoaded`；显式刷新按按钮含义刷新 Bot 和频道。 | 保留两个请求各自的取消、错误和 loading，频道失败不阻断 Bot。 |
| [x] W5 正文尾项 | 同一 Turn 派生一次尾项，完整目录时不扫描历史。 | 不用复制目标替代显示尾项；保留分支、空白、工具结尾和保留节点／选区语义。跑 timeline 浏览器回归。 |
| [ ] D1 Bot 解析契约（待后续决策） | 评估统一按 Session/root 解析 Bot，替代两处相反的 404 回退。 | 涉及公开 REST 行为；先确定旧入口兼容和隐藏线程语义，不在本轮暗改。 |

后续跨 Web／Runtime／Store 的发送、停止、恢复与读取优化统一记在[会话关键链路复审](session-critical-path-review.md)。本页保留已完成的读取收敛及验证记录。

刻意不合并：普通历史／队列／Debug 的排序，平铺／组页的 lease，路由临时观察／面板持有者，已装正文／实时操作就绪，显示尾项／复制目标。保留 schema、部署和真实数据库不变。

## 实施结果

- **生产代码净减 87 行**：相对本轮开始时的工作树，R1–R2 净减 77 行，R3–R4 净增 10 行，W1–W5 净减 20 行。不计测试、夹具、文档及已有并行改动。R3 的行数增加来自按历史限制独立装配时共享公共事实，不是新增状态或缓存。
- **R1–R2**：平铺页、组成员和目录使用同一个预算转换；Debug 有界读取也复用该转换，但不读临时项。合成回归中，65 个活动候选只为入页的 50 个构造预览，保留空白思考 Item、UTF-8 边界和尾页追加推送。这是构造次数，不是延迟基准。exact oracle 继续独立选页。
- **R3–R4**：快照通过 `Watcher::install_snapshot` 安装租约；同一次分支替换中项目、会话摘要、分支和队列各取一次，按不同限制分别生成历史。新回归覆盖同一观察器里的不同历史限制、切分支后的队列以及 Stop 对根会话仅发布一次。
- **W1–W5**：旧版已复现旧句柄取消替换观察的读取、缺失提示误留在 Bots 两个问题。修复后验证新读取不受影响、仅退订一次、Back 恢复缺失反馈。模拟项目目录迟到时，普通会话和看板先显示正文，隐藏 Bot 仍能处理 503、按原 URL 重试并取消过时查找。频道 503 不阻断 Bot 列表；显式刷新各发一次请求。完整目录不再扫描历史寻找显示尾项，不改复制契约。

## 验证记录

- `npm --prefix web run check`：483 单测、51 项辅助测试、类型／格式／lint 和生产构建通过。隔离 Chromium 通过 `session-route.test.js`、`bots.test.js --mock`、`timeline.test.js`、`test:board` 和 `test:sidebar`；时间线夹具已补齐 v16 会话快照的归属项目。未修改样式，未做全站视觉验收。
- `cargo test --locked --offline -p ash-web --lib -- --test-threads=4`：142 通过；`cargo test --locked --offline -p ash-app --lib -- --test-threads=4`：411 通过、3 忽略；App `observation_lifecycle`：5 通过。首次同时跑两套 Rust 库测试有 3 个超时，分别单跑和最终限并发整包复跑均通过。
- `cargo fmt --all -- --check`、`ash-app` 全目标严格 Clippy、`git diff --check` 通过。未跑全 workspace，不访问真实库，也未提交。
