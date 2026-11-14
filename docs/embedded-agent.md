# 独立内存 Agent SDK

`ash_agent::memory` 在 Tokio runtime 中直接组合现有 `Agent`、`ModelClient`、模型上下文和共享许可，
不要求 App、Project、SQLite、Web 或全局配置。默认执行循环与持久 App 共用，不另建 Runner／调度器。

可运行示例与外部调用者测试：

```sh
cargo run -p ash-agent --example memory
cargo test -p ash-agent --test memory
```

示例只使用公开 API，确定性模型执行一次工具往返，断言完整已确认工具事实、最终正文、累计 usage、
类型化认证失败和取消。它不是 live-provider 验证，不请求真实模型或外部平台。

## 最小调用

```rust,no_run
use ash_agent::{engine::Limits, memory, Agent};
use ash_core::{CancellationToken, Input, ModelClient, ModelContext, ModelId};
use std::sync::Arc;
use tokio::sync::Semaphore;

async fn execute(model: Arc<dyn ModelClient>) -> Result<(), Box<dyn std::error::Error>> {
    let context = ModelContext::default().with_current(Input::from("inspect the input"), vec![]);
    let limits = Limits {
        models: Arc::new(Semaphore::new(1)),
        tools: Arc::new(Semaphore::new(1)),
    };
    let request = memory::RunRequest::new(context, CancellationToken::new(), limits);
    let agent = Agent::new(ModelId::new("configured-route"), vec![]);
    let (mut handle, mut observer) = memory::run(model, agent, request)?;
    // observer.next().await / observer.snapshot() 只提供观察，不应答控制请求。
    let _latest = observer.snapshot();
    let result = handle.wait().await?;
    if let Some(error) = result.error {
        // match AshError::Protocol / App / Tool / Config / Cancelled，而不是匹配展示文案。
        return Err(error.into());
    }
    let _confirmed_parts = result.parts;
    Ok(())
}
```

模型、工具、指令、Profile、扩展及上下文预算通过现有公开类型装配。调用者可显式提供
SessionId／MessageId，也可使用 `RunRequest::new` 分配；这些身份无需 SQLite 行。初始输入必须
是 ModelContext 的 current exchange；缺失时启动前报错。SDK 不读取今天的项目资源补造既有历史。

## 结果、观察与控制

- `RunResult.parts` 是按确认顺序保存的完整已确认输出，含必要的内部上下文事实；不包含被放弃的
  临时文本。它不是网页 DTO，不应直接向不可信客户端序列化内部 Provider 或宿主信息。
- `RunResult.outcome` 保持原有 MessageResult／usage 形状；`error: Option<AshError>` 单独保留运行时
  原始错误类型。正常停止、Yield、取消、中断、截断仍从 outcome.result 判断，业务是否完成不能
  仅由正常终态推导。工具返回的业务错误仍是工具 Part 事实，不等于整次执行错误。
- 引擎 `run_with_failure` 与原 `run` 调用同一执行实现。模型协议错误、准备／预算失败、Inspect／
  Commit 等宿主确认错误不再统一字符串化后供 SDK 猜测；持久 App 仍使用既有结果序列化。
  Inspect 宿主错误展示不再带错误的 Provider `invalid upstream response` 包装。
- `Observer` 是 latest-value watch，最多保留一个临时快照；慢观察者可跳过中间版本，无人观察也不
  阻塞确认。预览最多 128 项、共享 64 KiB UTF-8 文本／工具名预算，不复制图片、工具参数／结果正文
  或 Provider 数据。完整事实只在宿主确认状态及最终 result 中；不能以预览当作恢复日志。
- 确认、取消或失败撤销临时尾部；结束前再发布空尾部的最终快照和最终 confirmed 数／usage，然后
  关闭观察。消费者应把每个 temporary 快照当作替换，而不是累计追加或确认凭据。
- `handle.cancel()` 取消本次运行，不反向取消传入的父 token；父 token 取消会传播到运行。
  取消不回滚已发生的文件或网络效果。工具／模型许可沿现有执行器边界释放。
- 丢弃 observer 不改变执行。丢弃 handle 请求取消，单个 supervisor 继续排空确认并等待工具清理；
  需要显式等待释放时用 `discard().await`。`wait(&mut self)` 的等待 future 可取消，保留句柄稍后再等，
  但完成后的 JoinHandle 不可重复 poll。
- `close_host()` 关闭确认宿主并取消执行，待应答请求明确失败，已确认事实仍保留；最终 typed 错误为
  StorageUnavailable。任务 panic／JoinError 独立返回，不伪装执行成功。

## 确认与资源边界

内存宿主检查相同执行身份、Part 唯一性／顺序／可确认性、已完成内容不可修改、工具身份及合法状态
变换、usage 覆盖和摘要真实覆盖范围。候选整体合法才确认安装，拒绝后不再继续请求模型。
Stage 的无回复故障作为 sticky typed host error 保留，不能被随后的取消结果掩盖。
稳定 Part 变换校验供内存与 App 两个真实宿主复用；Web 操作、UTF-16 偏移、持久预留与输入队列仍属
App，不进入内存观察接口。

临时完整候选有 8 MiB 限额，观察预览另有更小限额。完整已确认 Parts 累积在内存直到最终返回，不能
宣称整个运行恒定内存；调用者控制上下文容量和共享并发。窗口估计、累计 usage、并发许可不混同。
这一最小版本不提供执行累计费用硬上限，也不把未知 Provider 用量补成零。

## 当前不提供

运行中输入注入、持久多轮 Session／Branch 管理、持久 Workflow／Goal、跨重启恢复、文件沙箱或
外部效果事务回滚均不在此 API 的保证范围。`Inbox` 内部应答为空，调用者无法通过观察接口绕过宿主
确认或获得协作权限。需要持久宿主及可信多 Agent 操作时使用 App 对应能力，而不是伪造 ToolContext。

本地验证覆盖模型／工具取消、共享许可、无人观察、部分文本撤销、Stage／Commit／Inspect 拒绝、
宿主关闭与最终事实；跨重启崩溃保证属于 App 的独立测试，不由内存宿主声称。
