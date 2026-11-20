# Harness 定义与运行时资源装配

App 的默认装配和受信 Rust 消费者复用同一 Runtime、Runner、队列、许可、取消和确认路径。
Harness 只决定装入哪些能力，不是另一种执行后端，也不负责 Workflow／Goal 的推进。

```sh
cargo run -p ash-app --example harness
cargo test -p ash-app --test harness
```

公开示例在独立临时 SQLite 中注入确定性模型，两套不同 Profile／指令／工具组合经过真实工具往返，
取得已确认事实；没有网络调用，不加载用户数据库。

## 固定定义：沿用 AgentConfig 快照

D02 的最小选择为既有 `ash_agent::AgentConfig`：已解析的模型路由、完整可选 Profile、固定系统指令。
Profile 包含自身指令及工具／Skills／MCP 选择，新配置入口必须验证并规范化为严格工具选择。
Session 已将此值保存到 config，重开和 Copy／Fork 沿既有规则读取，不按今天的 builtin 或新的宿主
默认 Profile 重写过去。无需新增 Harness 注册表、持久闭包或另一份默认配置。

受信 Rust 创建入口：

```rust,no_run
use ash_agent::{AgentConfig, Profile};
use ash_app::App;
use ash_core::{ModelId, ProjectId, SessionId};

async fn create(app: &App, project: ProjectId) -> Result<(), ash_core::AshError> {
    let profile = Profile::parse("inspector", "---\ndescription: Inspect supplied evidence\ntools: inspect\nskills: []\nmcp_servers: []\n---\nOnly inspect the supplied task.")?;
    let config = AgentConfig::new(
        ModelId::new("provider/model"),
        Some(profile),
        Some("Return concrete evidence, not a completion claim.".into()),
    );
    app.create_session_with_config(SessionId::new(), project, config).await
}
```

此方法创建普通根 Session，不伪造工具调用或 Bot 身份；完整 config 的模型必须已配置。相同 SessionId
和配置的精确重试沿用 Store 幂等检查，改配置冲突。它不会修改普通／子默认模型；原 `create_session`
仍提供内置 Profile／默认模型的便利用法，Bot 和子 Agent 创建的权限、模式及默认选择不变。
这不是新增 RPC 参数：持有 App 的受信宿主才可注入配置和执行资源。

## 可替换资源：Harness

- `App::open(config, models)` 保留原默认行为，等价于以 `Harness::default()` 打开。
- `App::open_with_harness(config, models, harness)` 显式接收宿主能力，和模型资源注入分开。
- `Harness::default()` 保留文件／Shell 工具及 Instructions、Skills、MCP、Collaboration 来源。
- `Harness::custom(tools, extensions)` 只装入显式能力，不构造默认来源、不读取产品 AGENTS／
  Skills／MCP 设置、不自动授予文件／协作工具。仍使用注册项目的工作目录和 Environment 投影。
- `with_tools`／`with_extensions` 可以向任一装配追加受信能力。最终工具名、来源和 Profile 选择
  沿既有准备／确认校验；追加资源不绕过严格 Profile，也不从 JSON 反序列化可执行对象。

运行时 Arc 工具／扩展不会序列化。重开 App 时，宿主必须重新提供被定义引用的资源；缺失工具应在
第一次执行准备时明确失败，不调用模型，也不因随后补上资源而重放已经终止的输入。
角色未提供的合法词汇由来源自己的 `Extension::tool_names()` 声明；声明在来源实际贡献工具后生效，
只免于未知名称检查，不安装执行器或授予授权。App Collaboration 显式声明七个角色共享名称，
中立能力层不再硬编码协作工具；没有来源／声明时，严格缺失工具仍明确失败。仅把自定义来源 ID
命名为 collaboration 不再得到豁免，默认根／子角色的可用工具差异不变。详见[来源词汇](context-updates.md#来源词汇与角色可用性)。

同一个 Harness 的注入工具和 Extension Arc 供并发执行共享。能力选择、已加载技能、模型上下文及
确认状态仍归每个 Runner；自定义扩展自身必须遵守 Send＋Sync、PrepareContext 身份／目录／取消
和更新协议，按实际调用者区分缓存，不能把当前会话存入无归属的共享可变字段。
显式扩展若自行访问外部配置或网络，那仍是扩展作者提供的能力，不是 custom 模式承诺的沙箱。

自定义装配是宿主范围资源，不持久化自定义二进制或在下次打开时猜测选择。用默认宿主重开自定义
Session 不保证运行能力一致；严格资源选择只会拒绝缺失项，不会替调用者恢复未知扩展。

## 准备与启动所有者

1. Runtime 仍唯一拥有输入准入、claim、Stop 屏障和活动 execution 身份。
2. Runtime 把准入路径已读取的 workspace 和执行角色传给 claim 后的执行任务。Bot 的有效启用状态和外部
   会话标记一次读取，Harness 不再查询这些事实；`harness::Resources::prepare_execution` 只读取选中历史。
   Models 从同一路由及已准备客户端解析模型名、预算和 continuation 标签。
3. 普通会话和本地 Bot 在同一阻塞任务中复验注册目录、装配工具和 PromptContext。外部 Bot 会话保留
   工作区元数据，但不会读取该目录或装入本地能力；有当前渠道输入时仅提供绑定原请求的 `bot_reply`。
   Instructions／Skills／MCP 的文件刷新仍使用原有异步准备边界，不把同步 IO 搬回 Runtime 分发。
4. 取消与 setup 竞争；错误按原 claim 终态确认，不重新排队或重放效果。准备成功后复用 engine::run，
   没有自定义确认循环、第二调度器或新的自动恢复资格。

前述文件读取原本已移出 Runtime 同步命令路径；本次抽清并复用该边界，不把它宣传为重新实现。
一个来源长期准备不会锁住 Runtime 命令分发；测试同时推进另一会话并完成 Stop。内存 SDK 继续只
消费显式传入的 Agent／资源，不反向依赖 App 配置。

## 兼容与范围

- Harness 装配不改变 AgentConfig 持久形状或 builtin 默认路径，也不新增 RPC 参数。当前 schema 和 RPC 版本见 [DESIGN.md](../DESIGN.md)，旧数据库须按[迁移指南](../MIGRATING.md)离线升级。
- Profile 始终使用严格工具选择。快照仍写 `strict_tools: true`；缺省也使用严格规则，显式 `false` 不再接受。
- 只开放完整配置和宿主提供的资源，不扩大模型可选子 Profile、协作关系或文件路径权限。
- 后续[工作区引用](workspaces.md)独立提供已有 Project 执行位置，不引入通用来源工厂、第二执行后端、可插拔压缩策略或持久 Workflow。
  Workflow／Git 流程和 RESULT-03—05 继续待定。

测试与实际执行结果在 [统一 TODO](../todo.md)／本轮迭代记录中维护；定向示例不是 live-provider 或
全平台验证，不操作运行中的服务和用户数据。
