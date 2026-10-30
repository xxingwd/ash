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
    case 'agents':
      return 'Agent 概览已更新';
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
    case 'agents':
      return (
        update.agents
          .map(
            (agent) =>
              `${agent.name} · ${agent.running ? '运行中' : '空闲'}${agent.queued ? ` · ${agent.queued} 条排队` : ''}\n${agent.session_id}`,
          )
          .join('\n\n') || '没有相关 Agent'
      );
  }
}
