export type GitBranch = { kind: 'current' } | { kind: 'new'; name: string; base?: string };

export const currentGitBranch: GitBranch = { kind: 'current' };

export function isGitBranch(value: unknown): value is GitBranch {
  if (value === null || typeof value !== 'object' || Object.getPrototypeOf(value) !== Object.prototype)
    return false;
  const branch = value as Record<string, unknown>;
  if (branch.kind === 'current') return Object.keys(branch).length === 1;
  if (branch.kind !== 'new') return false;
  return (
    Object.keys(branch).every((key) => key === 'kind' || key === 'name' || key === 'base') &&
    (branch.base === undefined ||
      (typeof branch.base === 'string' && /^refs\/(heads|remotes)\/\S+$/.test(branch.base))) &&
    typeof branch.name === 'string' &&
    branch.name.length > 0 &&
    branch.name.trim() === branch.name
  );
}

export function branchLabel(branch: GitBranch | undefined): string {
  if (!branch || branch.kind === 'current') return '当前分支';
  return `新分支 ${branch.name}`;
}

export function baseName(ref: string): string {
  return ref.replace(/^refs\/(heads|remotes)\//, '');
}

export function baseLabel(ref: string): string {
  return ref.startsWith('refs/remotes/') ? `${baseName(ref)} · 远端` : baseName(ref);
}

export function branchTitle(branch: GitBranch | undefined): string {
  if (!branch || branch.kind === 'current') return '使用当前目录，或新建分支并在发送时创建独立工作树';
  return `基于 ${branch.base ? baseLabel(branch.base) : '当前 HEAD'} 创建 ${branch.name}，发送时建立独立工作树`;
}
