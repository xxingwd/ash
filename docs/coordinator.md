# 进程内协调者示例

`examples/coordinator.rs` 展示受信宿主如何使用现有 `App::collaboration` 公开操作完成一次动态协调：
拆解任务、并行创建直属子、读取已确认的机器可读结果、复用子上下文执行 Followup，并汇总下一步。

```sh
cargo run -p ash-app --example coordinator
cargo test -p ash-app --test coordinator
```

示例只使用临时 SQLite 与临时目录，模型和工具均为确定性 fixture，不访问网络。

## 流程与结果

1. 宿主先登记两个 Project：产品工作目录与显式共享目录。
2. 通过 `create` 与 `create_in_workspace` 并行创建两个直属子；两者分别在各自固定的执行位置运行。
3. `wait` 等待直属子返回就绪状态，随后 `drain` 收尾整棵根树。
4. 子模型调用 `coordinator_finding` 工具，返回 `ToolOutput` 中的 JSON `Finding`。宿主只从
   `export_history` 的已确认 `PartBody::Tool` 结果读取这些 JSON，不解析最终自然语言。
5. 对左侧子执行 `followup`，复用其 Session 上下文完成第二轮；不创建新子或第二套通信通道。
6. 右侧子执行一个受控 `hold` 探针，由宿主 `interrupt` 取消；报告 JSON 中将其标为
   `cancelled_probe`，不计入已确认结果。
7. 最终打印 `CoordinatorReport` JSON：轮次、已确认 finding、被取消探针和 `next` 下一步。

示例内的显式约束是 `MAX_TASKS = 2`、`MAX_ROUNDS = 2`、`WAIT_TIMEOUT_SECONDS = 30`。它们是示例常量，
不是新的 registry、Workflow 或全局调度策略。

## 边界

- **拓扑**：只允许根与直属子；示例和回归都验证子不能继续创建孙代。更深拓扑需要另行列明权限、
  报告、取消、复制和恢复变更。
- **执行位置**：`create_in_workspace` 只固定文件执行目录，不转移产品所有权、权限或协作控制域。
  两个 Agent 仍可能写同一目录；示例工具只返回证据，不写文件。真实任务必须显式划分路径或
  workspace，不能把“两个 Agent”当作文件隔离。
- **等待**：`wait` 是有界、进程内、可取消的；注册等待不持有模型或工具许可，也不取消子任务。
  它不保证重启后恢复。
- **失败传播**：一个工具失败只作为该子的 `Err` 结果回到其模型；成功兄弟的结果保持可读。取消与
  父 Stop 只作用于对应执行／根树，不伪造其他结果的完成。
- **幂等**：重复的 `OperationId` 与相同参数返回原收据；改参数返回 Conflict。收据只证明接受，
  不证明模型执行或业务完成。
- **资源**：所有 App、Runtime、模型连接和临时目录在示例结束时关闭。没有崩溃恢复、重放外部
  副作用或进程内等待持久化保证。

## 与其他能力的关系

本示例复用同一个 `App`、`Runtime`、执行／确认／压缩／用量和工具结果链路，不复制 Runner、调度器或
全局预算。结果以已确认 `ToolOutput` 为可用事实；不引入 RESULT-03—05 的 Artifact 能力。

MULTI-06 要求的固定 Git 工作流尚未交付验收。这里只能声明动态协调与固定 Git 计划共用执行、压缩、
确认和用量底座；不能据此宣称固定 Git 流程本身已完成。

进程内动态协调不等于持久 Workflow：示例没有持久运行位置、恢复游标或自动继续。Late report、
重复消息、旧取消不误停新执行等既有行为由现有 Host/Runtime 测试覆盖，本示例不复制其内核。