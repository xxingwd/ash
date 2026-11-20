# Session 工作区引用（已有 Project 首版）

同一协作树可在不同已注册项目目录执行。产品归属、协作控制域与执行资源分别表达：

| 事实 | 权威 | 用途 |
| --- | --- | --- |
| `Session.project_id` | Session／Store | 产品列表、项目快照、订阅与导航归属 |
| `parent_id`／`root_id` | Session／Runtime | 直属关系权限、Stop／Resume／删除范围 |
| `session_workspaces.project_id` | Store，schema 24 | 创建时固定的执行资源引用 |
| `Project.directory` | 被引用 Project | 唯一持久目录真值，注册时 canonicalize |
| Environment／工具目录 | 执行准备快照 | 模型环境投影和具体能力使用的位置 |

不靠修改 Session.project_id 实现跨目录，不允许跨产品归属的父子关系，也没有新增目录注册表或
持久 cwd 副本。Bot 自有工作位置和其它已有 Project 都使用相同引用。Git 受管资源、仓库身份／
提交验证、资源租约及自动清理**未实现**，不能把已有目录引用当成受管 worktree 所有权。

## 同项目假设盘点（D03）

| 现有入口 | 首版保留的约束／处理 |
| --- | --- |
| `domain.rs::Session`／`storage.rs::create_session_in` | 产品 Project 与 parent/root 独立；仍拒绝跨产品 Project 子树和子再生子 |
| `collaboration.rs::collaboration_create`／`authorize_relation` | 子归属仍为 caller.project_id，控制仍限直属关系；只在创建事务保存独立资源引用 |
| `runtime.rs::snapshot`／`observation.rs::matching` | 项目快照／推送按 owner Project，会话范围按 root；资源 Project 不扩大订阅可见性 |
| `web/src/state.ts`／`components/sidebar.tsx` | 项目快照对同 owner 的会话做归并；侧栏子节点按同产品 Project 归属，不移动到资源项目 |
| `web/src/controller.ts`／`components/agent-panel.tsx` | 会话／Copy／Agent 导航仍定位 owner Project；没有把工作区显示误当授权来源 |
| `runtime.rs::stop_scope`／`resume`／`storage.rs::delete_session` | 依旧按 id/root 收尾，不按资源 Project 扫描或停止其它控制树 |
| `storage/history_api.rs::copy_session` | 复制为独立根并保持原 owner/config，事务内额外复制资源引用，不复制子树／控制权 |
| `project/remove`／`update_project` | 只归档元数据，不删除目录；没有 Project.directory 热更新入口 |

schema24 首版不更改前端归属；schema25／RPC13 的 Bot 管理与导航补充见[Bot](bots.md)，
工作区显示和产品导航保持不同事实，不把额外资源偷偷移入父的产品树。

## 可信 Rust API

```rust,no_run
use ash_agent::AgentConfig;
use ash_app::{App, CreateAgent, OperationId};
use ash_core::{ItemId, ProjectId, SessionId};

async fn bind(
    app: &App,
    owner_project: ProjectId,
    resource_project: ProjectId,
    config: AgentConfig,
    source: ItemId,
    child_task: CreateAgent,
) -> Result<(), ash_core::AshError> {
    let root = SessionId::new();
    app.create_session_in_workspace(root, owner_project, config, resource_project).await?;
    let branch = app.session(root).await?.session.selected_branch_id;
    app.followup(branch, source, "Accepted task for this root".into(), None).await?;
    let host = app.collaboration(root, source).await?;
    let child = host.create_in_workspace(OperationId::new(), child_task, resource_project).await?;
    let workspace = app.workspace(child.agent_id).await?;
    assert_eq!(workspace.id, resource_project);
    Ok(())
}
```

以上片段说明类型和调用关系；source 是通过 App 实际接受的输入，不凭一个已知 ID 推导授权。
`App::workspace(session)` 返回固定引用的 Project 元数据，不做文件 IO，也不
授予执行资格，目录失效时仍可用于诊断。持有 App 是可信边界，非 RPC 宿主身份参数。

- 原 `create_session`／`create_session_with_config` 根会话默认使用归属 Project，默认行为不变。
- 模型 `spawn_agent` 和可信 `Collaboration::create` 省略资源时，复制父已绑定引用；不是动态
  `FollowParent`。模型可显式传稳定 workspace ProjectId（不是任意目录）：普通根仅当前项，
  Bot 根额外选择 self＋当前 grants，子不能 spawn，也不继承父全部范围。
- 可信 `create_in_workspace` 可显式选择已注册 Project。子仍属于父的产品 Project 和 root；
  选择 B 不授权控制 B 下的无关 Session、回复 B 的渠道或创建更深子树。
- 新根／子创建、Branch／首输入／Bot 原请求关联、绑定和宿主操作收据各在原创建事务中完成。
  失败不留下半个 Session／绑定／操作收据；显式资源进入完整操作指纹，换资源重试为 Conflict。
- 绑定没有动态 setter。父或 Project 的名称／归档变化不改子执行位置；产品目录目前没有更新接口。
  如果以后开放可变目录或受管 Git 绑定，须另外定义资源版本与迁移，不能从“引用”推导热切换。

## 重试与文件预检

显式可信创建采用两阶段边界：

1. Runtime 只读校验身份、原操作重放／根配置精确比较，返回既有结果或待解析的 Project；
2. App／Collaboration 调用方在 Runtime **之外**通过阻塞工作线程检查目录；
3. 最终命令重新检查来源、关系、Stop／暂停、模型与操作身份，并在原事务接纳。

不会在 Runtime::handle 中等待文件系统预检。阻塞线程池全部被占用时，其它查询仍可响应；
预检尚未接纳的调用被丢弃不创造输入。最后接纳后的回复丢失仍按原幂等契约重试。

已有根的相同 ID／当前保存的完整定义／资源引用直接成功，改定义或资源先 Conflict；更改模型后，
旧模型配置的请求不再是精确重试。已有子 OperationId 先返回原收据，target／目录已删除也不重建或重放工作。**历史接纳事实不被今天的 FS 状态否决**。
首次显式创建的目录失效会拒绝接纳。默认继承没有创建时文件预检，保留原模型工具路径；它和所有
其它绑定一样，在第一次执行准备时验证可解析，失效则终止该 claim，不回退到归属 Project。

目录检查与后续执行不是文件系统事务；预检后仍可能被外部删除或改动。因此实际执行准备再次检查，
不承诺冻结目录内容、inode 或用户进程。canonical 路径被 symlink 重定向时拒绝解析，而不是默默
转向另一个目录。普通文件 symlink、绝对路径和工作目录外路径仍沿工具既有语义，工作区不是沙箱。

## 同一解析环境

Runtime 准入时通过 `Store::workspace(session)` 取得固定资源。普通会话和本地 Bot 由 Harness 在同一
阻塞任务中用 `workspace::validate_directory` 复验目录，并在该目录装配文件／搜索／Shell 工具和
PromptContext。Instructions、Skills、MCP 都接收 Runner 同一 `PrepareContext.working_directory`；
模型 Environment 也由同一 PromptContext 生成。外部 Bot 会话保留资源引用，但不读取该目录或装入本地能力。
自定义 Harness 的显式工具若自行捕获另一位置，属于宿主提供的差异，不能宣称由 App 自动重写。

活动执行持有本次绑定与目录，不因另一个会话选择资源而漂移；资源内容可按原准备边界刷新。
AGENTS 发现范围不扩为父目录递归扫描，规则变化后阻止整批旧工具的既有确认行为不变。
Skills快照按目录与显式revision刷新；MCP连接以目录路径、实际目录身份和完整服务器配置为键，
不会把顺序发生的同路径目录替换当成原资源。Unix身份使用metadata的dev／ino，不新增目录
read权限要求；non-Unix使用same-file原生句柄，本轮未验证其平台权限行为。普通文件编辑
不改变目录身份或强制重连，旧调用方继续持有原连接；新的Start／显式刷新才重新查询连接缓存。

身份读取与进程按路径启动不是文件系统事务，不宣称解决并发替换的原子绑定，也不让活动执行
自动切换到另一个目录。此缓存不是沙箱或持久恢复依据。AGENTS发现范围、Skills刷新边界与
整批旧工具阻止行为保留；Git受管资源及其仓库代际仍待对应功能实现与验收。

## Copy、观察与释放

Fork／Edit／Regenerate 在同 Session 内继续使用其绑定；历史已确认 Environment 不重写。
Copy 在原复制事务内复制工作区引用到独立根，不复制子树、渠道回复权、资源所有权或启动资格。
重开 App 不从“有绑定／有队列”推导启动资格；目录失效在下一次明确授权执行时报告。

- A 树的子在 B 目录执行，仍出现在 A 的项目快照、root 会话订阅及导航树中，不出现在 B 的列表。
- Stop／删除 A 根只处理 A 控制域，不停止或删除 B 产品下无关 Session。
- 删除 Session 级联释放其工作区 SQL 引用；不删除已有 Project、用户文件、未提交改动或 worktree。
- 项目归档不是目录删除；尚无自动创建或回收受管 Git 资源的路径。
- Bot 退役后可[显式离线回收](bot-workspace-cleanup.md)**空**自有 workspace：完整检查两种
  Session 引用、grants 和独立终端；默认删除不执行清理，不扫描或删除旧 Bot／业务目录。
  非空产物、无标记的失败创建遗留以及通用资源租约仍未实现回收。

Web 文件侧栏仍以产品归属 Project 为范围，未新增跨目录文件树。RPC v13 的 Session DTO
以 workspace_id 明确执行资源；模型的 list_workspaces/query_workspace_agents 查询有界元数据，
不授予跨根控制。Bot 的额外项目在管理页选择，普通 Session 仍无任意资源重绑定入口。
可信调用方可用 App::workspace 和已确认 Environment 核对实际位置；订阅 Scope 形状不变。
Bot 内部 owner 通过会话视图元数据恢复导航，不偷偷混入业务 Project 列表。

## 升级与验证范围

schema 23 正常启动会在 recover 前拒绝，须停用目标数据目录后运行：

```sh
python3 scripts/migrate-schema24.py --data-dir /path/to/data
python3 scripts/migrate-schema24.py --data-dir /path/to/data --apply
```

只新增工作区引用表并从每个旧 Session.project_id 回填，保留历史、队列、Bot enablement、原配置、
OperationId 和图片；不把目录有效性当作迁移成功条件，不恢复启动权限，不访问或清理项目文件。
旧版本升级链继续逐级到 25；24 仅演进固定引用，25 加 Bot 的自有标记与额外授权，旧位置不变。
已有 Bot 的通用能力转换需显式接受，备份／锁／事务／预览规则见[迁移](../MIGRATING.md)。

公开回归 `tests/workspaces.rs` 现 **12 项**，覆盖归属／权限／订阅隔离、双位置并行真实工具／规则／Skills、
Copy／重开、接纳幂等、目录缺失、Stop／删除，以及占满阻塞线程池时的查询响应。后续新增：

- 正常关闭后，目录缺失不妨碍读取原绑定和已确认历史，但重开／查询／drain 不产生授权。显式
  Resume 终结不可解析的 claim 且零模型调用；目录修复后 Resume 不重放它，只有新输入产生新执行。
- 注册的 canonical 路径被 symlink 重定向到另一合法 Project 时，新执行明确失败且零模型调用，
  新建被拒绝；历史创建的精确重试和诊断元数据仍保留原引用。不会跟随重定向或回退 owner。
- 子创建的显式目录预检等待 blocking worker 时 Stop，最终接纳重新检查并拒绝；没有迟到子任务／
  操作收据。显式恢复后同 OperationId 才能首次接纳，证明失败预检未提交或悄悄排队。
- 在目录预检尚未返回时丢弃调用，不占用 OperationId；后续可用同 ID 首次接纳。

`tests/workspace_refresh.rs` **2 项**验证双环境刷新：只改一个执行目录的 AGENTS 时，其整批旧
write／bash 均被拒绝、无文件副作用；新决定可执行，另一目录原批次不受影响，owner／祖先规则
不被误继承。显式 `reload_skills` 刷新每个目录的同名 Skill，已装配的旧 loader 可返回旧内容，
下一正常准备边界的 catalog／后续 loader 才使用新快照，不把刷新误写成工具批次强制撤销。

Unix `tests/workspace_mcp.rs` 现 **3 项**：真实 stdio MCP 子进程返回 cwd，与模型 Environment
比较；真实 `spawn_agent` 工具证明默认继承和角色限制。刷新回归用两目录／三个 Session 的真实
PID／token／工具输出，证明同目录旧／新连接复用、跨目录隔离及下一正常边界换代。模型请求尚
未返回时被持有的旧句柄仍可调用；**未测试已经开始执行的远端 MCP RPC 跨刷新不中断**。

以上共 **17 项公开回归**，独立复核门闩与 drain 证据后通过。离线迁移与真实 App 升级链另有
原回归；正常关闭后的重开不是新的 kill/crash 故障注入。ENV-12 在已有 Project 范围完成验收，
不宣称 Git 资源恢复／版本／释放、任意刷新竞争、浏览器交互、其它平台或真实 Provider 已验证。
未完成范围仍在 [统一 TODO](../todo.md) 的 ENV-02／07／09／10；Workflow／Git 流程继续待定，
不因这个引用底座而启动。
