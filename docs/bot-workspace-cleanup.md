# Bot 自有工作区的显式离线回收

删除 Bot 仍只取消整棵控制树、删除会话和关系，不隐含删除磁盘文件。新建 Bot 的自有位置固定为
`<data-dir>/bots/<ProjectId>/workspace`；ProjectId 与创建时的 Bot SessionId 使用同一个 UUID。
旧 Bot 迁移后的位置不移动，也不被接管为可回收目录。

对于已经删除 Bot、且不再引用的**空**自有工作区，可显式回收：

```sh
# 停止使用此数据目录的 Ash；project-id 取原 BotView.workspace.id，而非随意目录。
python3 scripts/cleanup-bot-workspace.py --data-dir /path/to/data --project-id <UUID>
# 核对预览后再应用，一次只处理一个明确身份：
python3 scripts/cleanup-bot-workspace.py --data-dir /path/to/data --project-id <UUID> --apply
```

工具适用于 Unix、schema 25／26／27／28／35／40／41／42，需 Python3 和 tmux。它只检查既有
Project／Session／工作区引用，不恢复旧消息表或增加扫描。它不是数据库版本升级，不新增RPC或工具
能力，不会在启动、页面关闭或删除 Bot 时自动运行，也没有递归删除／`delete_contents` 开关。
预览可以只读打开运行中的库，但不承诺预览事实在之后仍有效；apply 要求独占 `ash.lock`，在写
事务内重新核对。Ash 未停时 apply 拒绝，不为清理重启或杀死任何服务。

## 回收条件

- Project 必须有 `bot_workspaces` 标记，且 `bot_id IS NULL`。活 Bot、无标记业务 Project、旧 Bot
  和创建失败但未接纳的目录均不回收；不会从路径形状推导所有权。
- `sessions.project_id`、`session_workspaces.project_id`、`bot_allowed_projects.project_id` 必须
  都无引用。包括非选中、归档、独立 Copy、普通根及其他协作树，不使用限制200项的展示查询。
- 此数据目录对应的私有 tmux server 中不能有该 Project 的终端。查询只使用 App 同样的
  data-dir UUIDv5 socket 身份；不连默认 server，不停止任何终端。无法检查／超时就拒绝。
- 注册目录必须精确匹配上述规范路径。以目录 FD 和 `O_NOFOLLOW` 打开 bots、UUID、workspace
  各层，拒绝 symlink／非目录；写事务内重新打开并比较各层 `st_dev/st_ino`，初检缺失后出现或
  备份期间替换目录均拒绝。删除只对重新打开父目录的 `workspace` 项使用 `rmdir`。
- 目录非空就失败，原文件和元数据保留。需要保留的模型产物应先由用户自行归档或移动；工具
  不判断文件是否“有价值”，也不因父 Bot 已删而销毁它们。

清理只移除空 workspace、其所有权标记与 Project 行。保留 bots/UUID 父目录及其中其他文件，
不重排其他 Project 身份、目录或会话事实。已有 missing workspace 也可完成元数据回收。

## 失败与重试

成功 apply 前使用现有备份机制创建0600 SQLite备份。正常可预检的拒绝不创建备份；若预检后
新文件进入目录，最终 `rmdir` 仍拒绝非空目录。数据目录锁阻止正常 App 接纳新引用，SQLite
`BEGIN IMMEDIATE` 排除并发 SQL 写入；不声称能约束任意外部进程／直接篡改数据库的管理员。

先删除空目录，后提交标记／Project删除，提交时检查外键与完整性。文件操作不能随 SQLite
回滚：若空目录已移除而元数据提交失败，数据库回滚保留标记和身份，下次同命令接受 missing
目录并重试完成。备份是数据库备份，不会恢复目录权限等文件系统属性；已完成后的重复命令
无 Project 时返回“nothing to reclaim”，不新建目录或第二份备份。

这不是通用 GC：受管 Git worktree、运行／审查／反馈租约、非空产物生命周期、在线回收和
无所有权标记的失败创建遗留资源仍未实现，继续归 ENV／Workflow 的各自范围。
