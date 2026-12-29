import type { Edit } from './edit-input';

export type PreviewTarget =
  | { kind: 'file'; directory: string; path: string; line?: number }
  | { kind: 'url'; url: string }
  | { kind: 'edit'; directory: string; path: string; edits: Edit[] }
  | { kind: 'git'; directory: string; path: string; staged: boolean }
  | { kind: 'commit'; directory: string; hash: string; subject: string };

export function previewTargetKey(target: PreviewTarget): string {
  switch (target.kind) {
    case 'url':
      return JSON.stringify([target.kind, target.url]);
    case 'file':
      return JSON.stringify([target.kind, target.directory, target.path]);
    case 'git':
      return JSON.stringify([target.kind, target.directory, target.path, target.staged]);
    case 'edit':
      return JSON.stringify([target.kind, target.directory, target.path, target.edits]);
    case 'commit':
      return JSON.stringify([target.kind, target.directory, target.hash]);
  }
}

// Parse output paths without treating identifiers, shell commands or URL schemes as files.
export function fileReference(value: string): { path: string; line?: number } | undefined {
  const text = value.trim();
  if (!text || /[\n\r\0]/.test(text) || text.startsWith('//')) return;
  const match = /^(.*?)(?::(\d+)(?::\d+)?)?$/.exec(text)!;
  const path = match[1];
  if (
    /[\s:]/.test(path) ||
    !(
      /[/\\]/.test(path) ||
      /^[\w.\p{Script=Han}-]+\.(?:rs|tsx?|jsx?|json|ya?ml|toml|md|txt|css|html|py|sh|lock|svg|png|jpe?g|gif|webp)$/iu.test(
        path,
      )
    )
  )
    return;
  return { path, ...(match[2] ? { line: Number(match[2]) } : {}) };
}
