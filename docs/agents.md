# AGENTS.md

`AGENTS.md` 是普通 Markdown 项目说明，不提供工具或权限。宿主把观察到的规则保存为当前执行的
Instructions Context Part，确认后才用于模型输入，不再混入 system prompt。
读取与准备位于 `ash-agent/src/instructions.rs`，使用共享 InstructionFile，不维护平行的规则文件结构。

## 位置与顺序

执行开始读取 `~/.agents/AGENTS.md` 和 `<cwd>/AGENTS.md`。工作目录先规范化，不向上扫描父目录
或 Git 根，也不根据工具目标继续发现嵌套规则。`~/.ash`、`.agents/AGENTS.md`、小写文件名、
`AGENTS.override.md`、`CLAUDE.md` 等别名不参与发现。没有用户主目录时跳过全局文件。

规则顺序固定为全局、当前工作目录；同一文件只保留一份，不合并标题或删除段落。每份带
`Instructions from /absolute/path/AGENTS.md:` 和正文；来源路径说明来源，不是访问限制。工具访问
子目录不会改变规则范围，也不会触发额外来源读取。冲突时 cwd 规则优先于全局规则，用户直接
要求优先于文件规则；这些优先级也会提供给模型。
来源路径投影为模型文本时转义标签字符，文件正文保留原文，实际访问路径不受转义影响。

## 确认与错误

初次观察为空不追加；变化后完整替换 Instructions 类别，显式空列表撤销旧规则。历史 Part 不
修改。工具批次前重新观察相同的两份来源；规则变化使整批工具返回“未执行”，和 Context 一起
确认，由模型重新决定整批操作。读取错误使准备失败，不能当作规则消失。

文件必须是 UTF-8、可读取的普通文件。每份最多读取 64 KiB，截断点退到合法 UTF-8 边界，并加
`[truncated at 64 KiB; read the file for remaining instructions]`。缺失文件跳过；无法打开、特殊
文件或非法 UTF-8 返回含路径的错误。空文件保留来源与空正文。没有 frontmatter、变量替换、
条件段落或自动资源补读。

Context 沿原 Message upsert 在 Web 中默认折叠展示；模型流不能伪造宿主 Context。压缩保存
结构化有效值，不依赖自然语言摘要记住规则。历史回放不读取今天的文件，下一执行开始才重新
观察。详见 [执行准备与 Context](context-updates.md)。
