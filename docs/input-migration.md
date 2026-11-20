# 历史输入状态迁移回归

`crates/ash-app/tests/input_migration.rs` 用**临时目录**验证 schema16 的输入队列事实经过真实
17→27 离线迁移后，仍能被当前公开 `App` 正确读取和继续操作。它不读取或迁移用户数据目录，也不修改
生产迁移脚本。

```sh
cargo test -p ash-app --test input_migration
```

## Fixture 来源

- 消息表来自冻结的 [`messages-schema16.sql`](../scripts/fixtures/messages-schema16.sql)。
- app 三表直接 include 冻结的 [`app-schema18.sql`](../scripts/fixtures/app-schema18.sql)；16→18 未改变这三表。
- 19 以后由现有离线脚本逐版本生成 `sort_order`、Bot 表、协作 ledger 与 workspace 绑定。
- 不在测试里伪造完整当前 schema，也不跳版本直接设置 `PRAGMA user_version=27`。

测试先断言 schema16 的 version／`foreign_key_check`／`integrity_check`，再对 17—27 每个脚本执行
`--apply`，并在**每一步**重新检查 version、FK 与 integrity；最终由当前 `App::open` 打开 schema27。
Bots 保持为空，因此 schema25 不需要 `--accept-bot-policy-change`。

## 覆盖事实

- `queued`：旧 `active` 映射为当前 `Steer`，旧 `passive` 映射为 `Inject`，重试后仍保持队列身份。
- `consumed`：保留原 assistant delivery 与 received Part 引用，不在迁移中重建归属。
- 非选中分支：选中分支之外的 queued 输入保留在 detached 输入中，可经 `debug_messages` 读取，
  不会混入选中分支 history。
- 暂停／中断分支：schema16 遗留的 running assistant 由当前恢复流程标为 `Interrupted`；已有 queued
  输入在打开后保持不调度，`drain` 不触发模型调用。调度器的进程内 pause 本来就不持久化，因此测试
  不伪造一个并不存在的数据库字段。
- Frozen：`context_baseline` 经 schema20 转换后仍包含历史 section，并带有 schema19 兼容说明。
- 提交幂等：迁移后的原始输入按存储后的有效模式重试成功；改用另一种模式重试会 Conflict。
- Promotion：打开当前 App 后，对新 Followup 执行 `promote_input` 得到 `Steer`，重复提升幂等；
  提升后重试最初 Followup 仍保持原提交身份，不会被降级或误报冲突。

## 边界

- 这是一个最小但真实的版本化 fixture，不是对全部历史数据形状的穷举；它验证的是输入队列、分支、
  Frozen 基线、恢复与当前提交／提升边界。
- 进程内动态编排、迟到报告、重复消息的全部组合仍由现有 Runtime/Host 测试覆盖，本测试不复制那套内核。
- 迁移接受记录不是执行日志；本测试不声明外部副作用可回滚或 Workflow 可恢复。
- 脚本与当前27版本链从仓库逐级执行，测试不缓存或改写生产迁移。