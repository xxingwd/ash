import { api, ApiError } from './api';
import type { PreviewTarget } from './resource-target';

export type DirectoryEntry = { name: string; path: string; directory: boolean; symlink: boolean };
export type DirectoryTree = { path: string; entries: DirectoryEntry[]; truncated: boolean };
export type GitFile = { path: string; previous: string | null; index: string; worktree: string };
export type GitStatus = { root: string; files: GitFile[] };
export type GitCommit = {
  hash: string;
  parents: string[];
  author: string;
  committed_at: number;
  subject: string;
  refs: string[];
};
export type GitLog = { root: string; commits: GitCommit[]; next_cursor: string | null };
type GitCommitDetail = { commit: GitCommit; diff: string };
export type FilePreview = { text: string | null; image: string | null };
export type DiffPreview = { path: string; diff: string };
function resourceUrl(name: string, directory: string, path = '') {
  return `/api/workspace/${name}?${new URLSearchParams({ directory, path })}`;
}
export function readTree(directory: string, path: string, signal: AbortSignal) {
  return api<DirectoryTree>(resourceUrl('tree', directory, path), { signal });
}
export function readGit(directory: string, signal: AbortSignal, path = '') {
  return api<GitStatus>(resourceUrl('git', directory, path), { signal });
}
export function readGitBranches(directory: string, signal: AbortSignal) {
  return api<{ current: string | null; branches: string[]; dirty: boolean }>(
    `/api/workspace/git/branches?${new URLSearchParams({ directory })}`,
    { signal },
  );
}
export function readGitLog(directory: string, cursor: string | null, signal: AbortSignal) {
  const query = new URLSearchParams({ directory, limit: '50' });
  if (cursor !== null) query.set('cursor', cursor);
  return api<GitLog>(`/api/workspace/git/log?${query}`, { signal });
}
function readGitCommit(directory: string, hash: string, signal: AbortSignal) {
  return api<GitCommitDetail>(`/api/workspace/git/commit?${new URLSearchParams({ directory, hash })}`, {
    signal,
  });
}
const previewLimit = 2 * 1024 * 1024;
let imageRevision = 0;

export function fileUrl(directory: string, path: string, download = false) {
  return `${resourceUrl('file', directory, path)}${download ? '&download=1' : ''}`;
}

async function previewBytes(response: Response, controller: AbortController) {
  const tooLarge = () => {
    controller.abort();
    return new Error('文件超过 2 MiB 预览限制，请下载查看。');
  };
  const reader = response.body?.getReader();
  if (!reader) return new Uint8Array();
  const chunks: Uint8Array[] = [];
  let length = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      length += value.byteLength;
      if (length > previewLimit) {
        const error = tooLarge();
        await reader.cancel().catch(() => {});
        throw error;
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const bytes = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return bytes;
}

export async function readFile(
  target: Extract<PreviewTarget, { kind: 'file' }>,
  signal: AbortSignal,
): Promise<FilePreview> {
  const controller = new AbortController();
  const url = fileUrl(target.directory, target.path);
  const response = await fetch(url, {
    signal: AbortSignal.any([signal, controller.signal]),
    cache: 'no-store',
  });
  if (Number(response.headers.get('Content-Length')) > previewLimit) {
    controller.abort();
    await response.body?.cancel().catch(() => {});
    throw new Error('文件超过 2 MiB 预览限制，请下载查看。');
  }
  if (
    response.ok &&
    /^image\/(png|jpeg|gif|webp|svg\+xml)(?:;|$)/i.test(response.headers.get('Content-Type') ?? '')
  ) {
    // Do not buffer or Base64-wrap images. Cancel this header probe and let <img> load the
    // URL; the server enforces actual preview bytes on that request too. no-store plus a
    // per-read revision ensures an explicit refresh reloads a mutable file's image.
    await response.body?.cancel();
    controller.abort();
    return { text: null, image: `${url}#preview-${++imageRevision}` };
  }
  const bytes = await previewBytes(response, controller);
  if (!response.ok) {
    let message = `请求失败（${response.status}），可尝试下载文件。`;
    try {
      const error = JSON.parse(new TextDecoder().decode(bytes)) as { error?: string };
      if (error.error) message = error.error;
    } catch {
      // Raw HTTP errors need not contain the API's JSON error envelope.
    }
    throw new ApiError(message, response.status);
  }
  let text: string | null = null;
  if (!bytes.includes(0)) {
    try {
      text = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
    } catch {
      // Non-UTF-8 bytes are downloadable, but not a source-code preview.
    }
  }
  return { text, image: null };
}
export function readDiff(
  target: Extract<PreviewTarget, { kind: 'git' | 'edit' | 'commit' }>,
  signal: AbortSignal,
): Promise<DiffPreview> {
  switch (target.kind) {
    case 'git':
      return api<DiffPreview>(
        `${resourceUrl('git/diff', target.directory, target.path)}&staged=${target.staged}`,
        { signal },
      );
    case 'commit':
      return readGitCommit(target.directory, target.hash, signal).then((detail) => ({
        path: target.hash,
        diff: detail.diff,
      }));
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
