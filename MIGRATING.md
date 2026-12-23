# 从新数据目录启动 Ash

本次是破坏性更新。Ash 只使用 **SQLite schema 50 和 RPC 25**。不提供旧库导入、升级或降级。会话、附件、队列、Bot、定时任务及其运行记录均从空库开始。

schema 50 把公开 Context 的 `items.preview` 改为非空的变化类型数组，同批相同类型只存一次。私有基线和仅重置续接的记录没有预览。schema 49 的固定文本预览不符合新约束，启动时会拒绝打开旧库并保留原文件。

## 启动

1. 为新版选择独立的数据目录，按 [README](README.md) 配置其中的 `model.yaml`。保留旧目录原样，勿复制数据库及其日志文件。
2. 用新目录启动服务，例如 `ash web --data-dir "$HOME/.ash-new" --host 127.0.0.1`。非交互命令同样接受 `--data-dir`。不指定目录时仍使用默认目录。
3. 使用随服务端构建的 Web 客户端。浏览器草稿保存在同源 IndexedDB，独立于服务端数据库。使用新的浏览器配置文件可获得空白的本地状态。

## 存储边界

`App::load`、`App::open` 和 `App::open_with_harness` 使用同一[数据库入口](crates/ash-app/src/storage/database.rs)。持有 `ash.lock` 后，缺失或空白的 `ash.sqlite3` 直接执行[当前建库 SQL](crates/ash-app/src/storage/schema.sql)。已有库必须通过只读版本和结构检查才会打开写连接、恢复或调度。版本不符或结构异常时启动失败，程序不会重置已有库。手动修改 `user_version` 无法转换数据。

## 接口变化

- Rust 扩展统一通过 `prepare` 提供快照。原来实现 `before_tools` 的扩展需要改为在 `revalidate_before_tools()` 返回 `true`，在 `prepare` 中根据 `PrepareBoundary::ToolBatch` 执行复查。默认跳过复查，保留已确认的状态。
- Rust 宿主通过 `ContextItem.changes` 读取变化类型。RPC 25 保留 `context.text`，由 Web 服务端根据这些类型生成公开简介。
- `initialize` 只接受 `protocol_version: 25`。消息及队列条目删除 `reply_to`，协作来源直接包含 `session_id` 与 `item_id`。工具 Item 删除恒为假的 `waiting_for_agent`，进度事件只更新阶段和预览。详见[协议](PROTOCOL.md)。
- Rust 宿主使用 `App` 提交、观察和读取 Item。旧 Turn 存储类型与预览宿主入口已删除。引擎的 `ItemBody::Message` 直接携带一项 `MessageContent`。用户输入仍可包含多段文字与图片。
