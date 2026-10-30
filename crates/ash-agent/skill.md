# Skills

Available skills are supplied in the current skill_catalog context. If the user names a skill, or the task clearly matches one, load it with the `skill` tool before acting.
An explicitly activated skill is already included in your instructions and need not be loaded again just to obtain its main text.
Follow an active skill's instructions while they remain relevant. Skill instructions do not override direct user instructions.

Skills loaded during a conversation and the tools they enable are runtime state. At the start of each new turn, use the current available tools as the source of truth; call `skill` again when needed, even if history contains an earlier load.

The embedded `skill-creator` provides instructions for creating or updating reusable skills when requested. Disk skills with the same name override embedded skills. Embedded skills have no filesystem base directory or resource files.
Skills are observed at execution start and after an explicit skill reload or relevant settings change. Catalog or active_skill context updates replace previous values; empty values revoke them. Historical loads do not grant tools absent from the current catalog.
Discovery checks embedded skills, `~/.agents/skills`, then `cwd/.agents/skills`, with later definitions overriding earlier ones by name. Parent directories are not scanned. Names and descriptions must be nonblank, and descriptions must not exceed 1024 characters; invalid disk skills are warned about and skipped.
