# Skills

Skill 是按名称加载的专用说明。发现时把名称、描述和工具声明放进 SkillCatalog Context；正文和附带文件由 `skill` 工具或启动参数显式加载。

磁盘技能与 AGENTS.md 使用相同的两层来源：全局配置和当前工作目录，不扫描父目录、Git 根或
工具目标目录。内置 Skill 作为默认项保留。

## 位置

| 范围 | 路径 | 缺失时 |
| --- | --- | --- |
| 内置 | 编译进二进制 | 始终存在 |
| 用户 | `~/.agents/skills/<name>/SKILL.md` | 跳过该范围 |
| 当前工作目录 | `<cwd>/.agents/skills/<name>/SKILL.md` | 跳过该范围 |

每个范围只向下看一层：目录中的每个子目录最多贡献一个 `SKILL.md`。散落的 Markdown、更深的嵌套目录，以及其他文件名都忽略。

同名 Skill 按内置、用户、当前目录的顺序覆盖，后者替换前者的全部定义。列表最终按名称排序。找不到用户主目录时跳过用户范围，不读取相对路径 `.agents/skills`。

当前目录的父目录即使有 `.agents/skills`，也不会被发现。从仓库子目录启动时，仓库根的 Skill 不会自动出现。

## 文件

```text
<name>/
├── SKILL.md
├── references/
├── scripts/
└── assets/
```

`SKILL.md` 以独占一行的 `---` 开始和结束。结束分隔符之后的正文会去掉首尾空白。正文里的 `---` 保留，不作为 frontmatter 的一部分。

```markdown
---
name: example-workflow
description: Explain when this workflow should be loaded.
tools: [read, bash]
---
# Example workflow

Give reusable steps and the checks that establish completion.
```

| 字段 | 要求 |
| --- | --- |
| `name` | 必填。1–64 个字符，只能是小写 ASCII 字母、数字和单个连字符，不能以连字符开头、结尾或连续使用 |
| `description` | 必填。去掉空白后不能为空，最多 1024 个字符 |
| `tools` | 可选。已注册工具名的 YAML 列表；省略或空列表均不安装工具 |

磁盘 Skill 的 `name` 必须与所在目录名相同。内置 Skill 没有目录，只校验 frontmatter。

`tools` 声明加载时需要的已注册工具，不创建工具实现，也不把会话限制为这份列表。新 Profile
使用 `strict_tools: true`：Skill 不能启用 Profile 工具选择之外的能力；未知工具名或被 Profile
排除的工具会使加载失败。保留的旧 Profile 语义允许 Skill 加入已注册工具。模型选择不在 Skill
中配置，通过 `--model`、会话或 Bot 设置选择。

## 发现与错误

单个 `SKILL.md` 无法读取、frontmatter 无效、名称不合法或描述超限时，记录警告并跳过该 Skill，不影响其他 Skill。

技能目录本身无法枚举时，整个发现失败，这次环境装配不会继续。目录不存在不是错误。

Web 扩展设置可以把 Skill 名称列入禁用列表。禁用发生在发现之后，被禁用的 Skill 不会进入当前目录上下文，也不能用 `skill` 工具加载。

## 提示词与加载

未加载时，模型从 SkillCatalog Context 看到名称和描述，例如：

```text
- `example-workflow`: Explain when this workflow should be loaded.
```

模型应在任务匹配描述时调用：

```json
{"name":"example-workflow"}
```

磁盘 Skill 的加载结果包含正文、Skill 根目录，以及最多 10 个资源文件路径。路径列表是采样，不是完整清单；符号链接不计入。资源内容不会自动读入，需要时由模型另行读取。内置 Skill 没有根目录和资源列表。

目录元数据、来源和资源路径使用与其他上下文相同的标签字符转义，Markdown 正文保持原文；
转义不会改变实际文件路径。当前有效 Skill/MCP/Agent 目录文本合计上限为 64 KiB，超限在准备
提交前报错，可减少启用项后重试，不静默截断目录。详见 [执行准备与 Context](context-updates.md)。

未知名称会返回错误，并列出当前可用名称。已经通过 `--skill` 激活的 Skill 再次加载时，不重复正文，只说明它已在 ActiveSkill Context 中。

`--skill <name>` 在会话启动时激活一个已发现的 Skill：正文通过持续 ActiveSkill Context 确认，其 `tools` 随确认一起生效。名称不存在或工具超出严格 Profile 选择时失败。Skill 指令不覆盖用户的直接要求。

加载 Skill 后安装的工具属于当前执行的运行时状态。新的一轮以当前可用工具为准；历史中曾经加载过，不代表本轮工具仍然存在。

## 生效时间

执行开始重新发现技能；运行中显式“重新加载技能”或相关设置变更会失效 Skills 模块，在下一次
模型请求准备时观察。目录、加载器和持续激活内容来自同次发现，不分别维护缓存。

未变化不追加 Context；新增、修改、删除和禁用通过完整目录替换表达。删除/禁用持续激活技能
会撤销对应 ActiveSkill 和当前能力；新执行中显式指定不存在的 `--skill` 仍返回错误。历史正文与
工具结果保留，过去安装过某工具不会恢复当前已不存在的能力。

技能重载只失效 Skills，不重启 MCP 连接，也不重建整个 Agent 环境。规则读取有自己的执行开始
及工具前边界。详见 [执行准备与 Context](context-updates.md)。

## 安装

Web 可以从 Git 地址安装 Skill。未指定项目时安装到 `~/.agents/skills`；指定项目时安装到该项目当前目录的 `.agents/skills`。

安装使用浅克隆，并关闭仓库钩子。在克隆的仓库中查找 `SKILL.md`，最深 6 层，跳过 `.git`、`node_modules` 和 `target`。仓库根目录可以直接包含一个 Skill，仓库名和临时克隆目录名不必等于技能名。安装前校验全部 manifest，集合中的名称必须唯一，且不能覆盖已有的同名目录；按技能名发布到目标目录，后续发现时校验目录名。失败会留下原目录，不保留不完整安装。

安装完成时会失效 Skills 模块，使下一准备边界能发现新 Skill。
