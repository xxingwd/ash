export type GitBranch = { kind: 'current' } | { kind: 'new'; name: string };

export const currentGitBranch: GitBranch = { kind: 'current' };

export function isGitBranch(value: unknown): value is GitBranch {
  if (value === null || typeof value !== 'object' || Object.getPrototypeOf(value) !== Object.prototype)
    return false;
  const branch = value as Record<string, unknown>;
  if (branch.kind === 'current') return Object.keys(branch).length === 1;
  if (branch.kind !== 'new') return false;
  return (
    Object.keys(branch).every((key) => key === 'kind' || key === 'name') &&
    typeof branch.name === 'string' &&
    branch.name.length > 0 &&
    branch.name.trim() === branch.name
  );
}

export function branchLabel(branch: GitBranch | undefined): string {
  if (!branch || branch.kind === 'current') return '当前分支';
  return `新分支 ${branch.name}`;
}

export function branchTitle(branch: GitBranch | undefined): string {
  if (!branch || branch.kind === 'current') return '使用项目当前 Git 分支和目录';
  return `基于当前 HEAD 创建独立 worktree：${branch.name}`;
}
