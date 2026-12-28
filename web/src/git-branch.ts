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

/** Mirror the Git provider's naming rules for inline feedback. Git rechecks on creation. */
export function branchNameError(name: string, refs: readonly string[]) {
  if (!name) return;
  if (name === 'HEAD' || name === '@' || name.startsWith('-')) return '请换一个分支名称。';
  if (/[\s~^:?*[\]\\]|\.\.|@\{/.test(name) || /\p{Cc}/u.test(name))
    return '分支名不能包含空格、连续的点或 Git 保留字符。';
  if (
    name.endsWith('.') ||
    name.split('/').some((part) => !part || part.startsWith('.') || /\.lock$/i.test(part))
  )
    return '请检查斜杠、点和 .lock 后缀。';
  const target = 'refs/heads/' + name;
  if (refs.includes(target)) return '本地已存在同名分支。';
  if (refs.some((ref) => ref.startsWith(target + '/') || target.startsWith(ref + '/')))
    return '分支路径与已有本地分支冲突。';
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
