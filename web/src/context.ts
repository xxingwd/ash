import type { ContextUpdate } from './protocol';

export function contextLabel(update: ContextUpdate): string {
  switch (update.kind) {
    case 'section':
      return '提示词已更新';
    case 'environment':
      return '环境已更新';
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
    case 'section':
      return '提示词';
    case 'environment':
      return '环境';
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
    case 'section':
      return `${update.source}/${update.key}${update.text === null ? ' · 已撤销' : ''}`;
    case 'environment':
      return update.environment.cwd;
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
    case 'section':
      return update.text === null ? '之前的提示词段落已撤销' : update.text;
    case 'environment': {
      const environment = update.environment;
      return `工作目录：${environment.cwd}\n日期：${environment.date}\nUTC 偏移：${environment.utc_offset}\n系统：${environment.os}\n架构：${environment.arch}`;
    }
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
