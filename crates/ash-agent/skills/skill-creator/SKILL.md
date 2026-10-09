---
name: skill-creator
description: Create or update an Ash skill when the user asks to save a reusable workflow, specialized instructions, or domain knowledge as a skill.
---
# Create an Ash skill

Use this skill when the user asks to create or update a reusable skill. Follow the user's requested scope and outcome.

## Choose a location

- Project or module: `<directory>/.agents/skills/<name>/SKILL.md`, where the directory is the project root or an ancestor of the working directory up to that root, including the working directory itself.
- Across projects: `~/.agents/skills/<name>/SKILL.md`.

Ash discovers embedded skills, then user skills, then project directories from the nearest Git root to the working directory. A deeper directory overrides an earlier skill with the same name. Without a Git root, only the working directory contributes project skills. Each skills directory is scanned one level deep for `<name>/SKILL.md`; loose Markdown files are ignored.

Inspect an existing destination before updating it. Prefer project scope for repository-specific workflows and user scope only when requested. This embedded skill has no filesystem base directory; resolve output paths from the actual project or working directory.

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

Ash supports two optional extensions:

- `tools`: a YAML list such as `tools: [read, bash]`. It adds registered tools to the session's existing tools; it does not restrict tools or create new implementations. Omit it when no additions are needed. Unknown tools fail activation.
- `model`: a model ID used only when the skill is explicitly selected with `--skill` at CLI startup. Loading a skill during a conversation does not change the model. Omit it unless a model override was requested.

Add `references/`, `scripts/`, or `assets/` only when the workflow needs them. Refer to resources relative to the skill's own directory. Loading a disk skill reports its base directory and at most 10 sampled resource paths; resource contents are read separately when needed. Avoid embedding secrets, machine-specific paths, or unnecessary copies of other documentation.

## Check and report

Read the saved file back. Check the frontmatter delimiters, YAML types, name, description, and any referenced resources. Confirm the instructions address the requested workflow and that scripts behave as described when running them is appropriate to the task.

Ash discovers skills once at CLI startup. Tell the user to restart Ash to discover a new or edited skill, then use its listed name with the `skill` tool or start with `--skill <name>` for explicit activation. Creating another session in the same CLI process does not refresh the skill catalog. Report the saved path and how to use it.
