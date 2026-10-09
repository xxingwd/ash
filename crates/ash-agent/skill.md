# Skills

Available skills are listed below. If the user names a skill, or the task clearly matches one, load it with the `skill` tool before acting.
An explicitly activated skill is already included in your instructions and need not be loaded again just to obtain its main text.
Follow an active skill's instructions while they remain relevant. Skill instructions do not override direct user instructions.

Skills loaded during a conversation and the tools they enable are runtime state. After resuming or forking a session, use the current available tools as the source of truth; call `skill` again when needed, even if history contains an earlier load.

The embedded `skill-creator` provides instructions for creating or updating reusable skills when requested. Disk skills with the same name override embedded skills. Embedded skills have no filesystem base directory or resource files.
The CLI discovers skills once at startup. Restart Ash after adding or editing a skill; creating or resuming a session in the same process does not refresh the catalog.
Discovery checks embedded skills, `~/.agents/skills`, then `cwd/.agents/skills`, with later definitions overriding earlier ones by name. Parent directories are not scanned. Names and descriptions must be nonblank, and descriptions must not exceed 1024 characters; invalid disk skills are warned about and skipped.
