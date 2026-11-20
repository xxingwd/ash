# 历史输入模式迁移验收边界

日期：2026-11-15。本轮仅补 schema16→17 的离线临时 fixture，不修改生产 migration、冻结 schema、旧版本号或原有断言。没有操作用户库、运行服务或构建 Rust；没有新增第二份任务清单。

## 本轮新增证据

修改文件：`scripts/test_migrate_schema17.py`。

| 用例 | 实际数据与断言 |
| --- | --- |
| `test_multiple_branches_keep_queued_consumed_and_empty_queue_facts` | 同一 Session 下保留原分支 `b`，增加带 fork/head/request/provider_floor/next_queue 的 `retained` 和空队列分支 `empty`。包含 queued active、queued passive、consumed active、原有 consumed passive；两个消费引用各自对应历史执行和 Received Part。迁移只映射 active→steer、passive→inject，新增 steer_by 均为 null。 |
| `test_failed_branch_mode_rewrite_rolls_back_and_can_be_retried` | 调用真实 migration.apply 完成表重建、模式转换和索引恢复，确认 retained passive 已成为 inject 后注入错误。断言全部表事实和 schema 定义恢复原样、user_version 仍16；随后重试成功到17，再执行不变且不新增备份。 |

共同 fixture 还包含历史 Unicode 正文、独立图片 BLOB、原 Provider payload、原始 QueueOrder 和分支游标。`assert_mapped_branch_facts` 按 rowid 对照每一行，仅允许模式映射及新增 null steer_by；其他消息字段和所有其他表逐表相等，并验证外键和完整性。

成功用例明确核对：

- 原分支 queued active 仍是其原 MessageId，转换为 steer。
- retained 分支 queued active/passive 分别为 steer/inject，QueueOrder 仍为3/5，没有补齐空洞或重新排队。
- consumed active/passive 的 delivery_by、delivery_part 保持原执行/Received身份，没有把消费历史变回 queued。
- empty 分支没有被迁移制造待处理输入；其历史 fork/head 和 provider_floor 等事实保持。
- preview 不改事实、不产生备份；apply 的0600备份保留原schema16全部事实；第二次apply不改事实、不产生第二份备份。

失败用例保留第一次失败前的备份；成功重试生成另一份备份，之后schema17幂等调用不再增加备份。这是显式离线事务行为，不是运行时启动恢复。

## 保留原有证据

原四个测试及其断言未删除：

- `test_preserves_facts_rowids_receipts_and_backup`：原 queued/consumed、rowid、Provider、收据、备份、模式不可变约束。
- `test_schema_matches_frozen_schema17`：目标表、索引、trigger与冻结schema17一致。
- `test_preview_and_failure_preserve_schema_and_facts`：原最小fixture预览和失败回滚。
- `test_running_ash_blocks_apply`：目录锁拒绝迁移，不产生备份。

## 明确不作的保证

当前fixture的 `sessions` 只有 `id`，没有 `selected_branch_id`；因此只能称多分支/空队列保持，**不能称已验证非选中分支的运行选择语义**。调度暂停属于Runtime控制状态，不能为测试凭空增加数据库字段。新增fixture不会声称“持久暂停分支恢复已通过”，也不把 Finished执行或空队列当暂停的替代。

这两例没有覆盖完整 schema17→18→19→20→21→22→23→24 后经当前 App 的提交/提升/原始请求重试，也没有调用当前 Scheduler/Resume、注入真实崩溃或迁移真实用户库。CHECK-05 的完整关闭仍需相应链路证据；不能以本文件6项通过替代。旧active/passive的历史映射是兼容转换，不承诺完整保留旧调度算法。

## 实际验证

在 `.worktrees/harness-environment` 运行：

```sh
python3 -m unittest discover -s scripts -p 'test_migrate_schema17.py' -v
```

结果：**6/6通过（原4项＋新增2项）**。运行时使用工作树内专用临时目录作为 `TMPDIR`，设置 `PYTHONDONTWRITEBYTECODE=1`；fixture和备份随临时目录清理。只执行该文件；全迁移套件由主线程后续整合验证，不在此预报通过。

## 后续补齐：当前 App 的完整版本链

以上“仍需证据”保留为最初这6项Python回归的边界，不再代表当前缺口。后续新增
`crates/ash-app/tests/input_migration.rs` 用冻结的真实schema16消息表与16→18未变化的App表，
逐级执行17—25生产离线迁移，每步检查version/FK/integrity，再由当前公开App打开。
验证selected与非selected分支队列、consumed执行/Part归属、Frozen兼容正文、恢复Interrupted
但不自启、原提交模式精确重试，以及新Followup提升后的原身份重试；单独实际1/1通过。
它不伪造持久pause字段，不穷举所有旧数据，Bots为空也不绕过策略确认。细节见
[输入历史完整链](input-migration.md)，CHECK-05因此有了当前App链路证据。
