import type { TurnStats } from './protocol';

export function turnStatsLabels(stats: TurnStats, emptyTools?: string): string[] {
  const labels: string[] = [];
  if (stats.tool_calls > 0) labels.push(`${stats.tool_calls} 次工具调用`);
  else if (emptyTools) labels.push(emptyTools);
  if (stats.edited_files === null) labels.push('编辑文件数未知');
  else if (stats.edited_files > 0) labels.push(`编辑 ${stats.edited_files} 个文件`);
  if (stats.coverage === 'loaded') labels.push('已加载');
  return labels;
}
