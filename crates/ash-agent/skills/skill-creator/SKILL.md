---
name: skill-creator
description: Create or update an Ash skill when the user asks to save a reusable workflow, specialized instructions, or domain knowledge as a skill.
---
# Create an Ash skill

Use this skill when the user asks to create or update a reusable skill. Follow the user's requested scope and outcome.

## Choose a location

- Current working directory: `<cwd>/.agents/skills/<name>/SKILL.md`.
- Across projects: `~/.agents/skills/<name>/SKILL.md`.

Ash discovers embedded skills, then user skills, then skills in the current working directory. Later definitions override earlier skills with the same name. Parent directories are not scanned. Each skills directory is scanned one level deep for `<name>/SKILL.md`; loose Markdown files are ignored.

Inspect an existing destination before updating it. Prefer the current working directory for repository-specific workflows and user scope only when requested. This embedded skill has no filesystem base directory; resolve output paths from the actual working directory or user home.

## Write the skill

Choose a short lowercase name using letters, digits, and single hyphens. Keep it within 64 characters, with no leading or trailing hyphen, and use the same name for the directory and frontmatter.

```markdown
---
name: example-workflow
description: Explain what this workflow does and the tasks or requests that should activate it.
---
# Example workflow

Give concrete instructions, expected inputs, steps, and the checks that establish completion.
```

Both `name` and `description` are required. Write a nonempty description within 1024 characters that explains when to use the skill. Only the name and description are disclosed before activation; keep the body focused on reusable instructions rather than a transcript of the current task. Skill instructions remain subordinate to direct user instructions.

Ash supports an optional `tools` extension: a YAML list such as `tools: [read, bash]`. It requests registered tools for the current execution; it does not restrict tools or create new implementations. Profiles with `strict_tools: true` reject tools outside their selected capabilities, so a skill cannot expand that selection. Legacy profiles may add registered tools. Omit the field when no tools are needed. Unknown tools fail activation. Choose models through session or Bot settings, or CLI `--model`.

Add `references/`, `scripts/`, or `assets/` only when the workflow needs them. Refer to resources relative to the skill's own directory. Loading a disk skill reports its base directory and at most 10 sampled resource paths; resource contents are read separately when needed. Avoid embedding secrets, machine-specific paths, or unnecessary copies of other documentation.

## Check and report

Read the saved file back. Check the frontmatter delimiters, YAML types, name, description, and any referenced resources. Confirm the instructions address the requested workflow and that scripts behave as described when running them is appropriate to the task.

Ash discovers skills at execution start and after an explicit skill reload or relevant settings change. Use the listed name with the `skill` tool to load it on demand, or start with `--skill <name>` for explicit activation. For an ongoing execution, reload skills to discover a new or edited file without restarting the host. Report the saved path and how to use it.
