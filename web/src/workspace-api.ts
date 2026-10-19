import { api } from './api';
import type { PreviewTarget } from './inspector';

export type DirectoryEntry = { name: string; path: string; directory: boolean; symlink: boolean };
export type DirectoryTree = { path: string; entries: DirectoryEntry[]; truncated: boolean };
export type GitFile = { path: string; previous: string | null; index: string; worktree: string };
export type GitStatus = { root: string; files: GitFile[] };
export type FilePreview = { path: string; text: string | null; image: string | null; binary: boolean };
export type DiffPreview = { path: string; diff: string };
export function resourceUrl(name: string, directory: string, path = '') {
  return `/api/workspace/${name}?${new URLSearchParams({ directory, path })}`;
}
export function readTree(directory: string, path: string, signal: AbortSignal) {
  return api<DirectoryTree>(resourceUrl('tree', directory, path), { signal });
}
export function readGit(directory: string, signal: AbortSignal, path = '') {
  return api<GitStatus>(resourceUrl('git', directory, path), { signal });
}
export function readFile(target: Extract<PreviewTarget, { kind: 'file' }>, signal: AbortSignal) {
  return api<FilePreview>(resourceUrl('file', target.directory, target.path), { signal });
}
export function readDiff(
  target: Extract<PreviewTarget, { kind: 'git' | 'edit' }>,
  signal: AbortSignal,
): Promise<DiffPreview> {
  switch (target.kind) {
    case 'git':
      return api<DiffPreview>(
        `${resourceUrl('git/diff', target.directory, target.path)}&staged=${target.staged}`,
        { signal },
      );
    case 'edit':
      return api<DiffPreview>('/api/workspace/edit-diff', {
        method: 'POST',
        body: { directory: target.directory, path: target.path, edits: target.edits },
        signal,
      });
  }
}

export function readPath(directory: string, path: string, signal: AbortSignal) {
  return api<{ path: string; directory: boolean }>(resourceUrl('path', directory, path), { signal });
}
