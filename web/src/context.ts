import type { ContextUpdate } from './protocol';

export function contextLabel(update: ContextUpdate): string {
  switch (update.kind) {
    case 'instructions':
      return '指令已更新';
    case 'skill_catalog':
      return '技能目录已更新';
    case 'active_skill':
      return '激活技能已更新';
    case 'mcp_catalog':
      return 'MCP 目录已更新';
  }
}

export function contextTag(update: ContextUpdate): string {
  switch (update.kind) {
    case 'instructions':
      return '指令';
    case 'skill_catalog':
    case 'active_skill':
      return '技能';
    case 'mcp_catalog':
      return 'MCP';
  }
}

export function contextPreview(update: ContextUpdate): string {
  switch (update.kind) {
    case 'instructions':
      return update.files[0]?.path || '已撤销';
    case 'skill_catalog':
      return update.entries[0]?.name || '没有可用技能';
    case 'active_skill':
      return update.skill?.name || '已撤销';
    case 'mcp_catalog':
      return update.servers[0]?.name || '没有 MCP';
  }
}

export function contextText(update: ContextUpdate): string {
  switch (update.kind) {
    case 'instructions':
      return update.files.map((file) => `${file.path}\n${file.body}`).join('\n\n') || '之前的指令已撤销';
    case 'skill_catalog':
      return (
        update.entries.map((entry) => `${entry.name}：${entry.description}`).join('\n') || '没有可用技能'
      );
    case 'active_skill':
      return update.skill ? `${update.skill.name}\n${update.skill.body}` : '之前激活的技能已撤销';
    case 'mcp_catalog':
      return (
        update.servers
          .map(
            (server) =>
              `${server.name}：${server.description}\n${server.instructions}\n${server.tools.map((tool) => `${tool.name}：${tool.description}`).join('\n')}`,
          )
          .join('\n\n') || '没有已启用的 MCP 服务器'
      );
  }
}
