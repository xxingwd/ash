import type { Edit } from './edit-input';

export type PreviewTarget =
  | { kind: 'file'; directory: string; path: string; line?: number }
  | { kind: 'url'; url: string }
  | { kind: 'edit'; directory: string; path: string; edits: Edit[] }
  | { kind: 'git'; directory: string; path: string; staged: boolean }
  | { kind: 'commit'; directory: string; hash: string; subject: string };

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
      /^[\w.-]+\.(?:rs|tsx?|jsx?|json|ya?ml|toml|md|txt|css|html|py|sh|lock|svg|png|jpe?g|gif|webp)$/i.test(
        path,
      )
    )
  )
    return;
  return { path, ...(match[2] ? { line: Number(match[2]) } : {}) };
}
