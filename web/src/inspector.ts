import { openPanel } from './panels';
export type Edit = { oldText: string; newText: string };
export type PreviewTarget =
  | { kind: 'file'; directory: string; path: string; line?: number }
  | { kind: 'url'; url: string }
  | { kind: 'edit'; directory: string; path: string; edits: Edit[] }
  | { kind: 'git'; directory: string; path: string; staged: boolean };

/** Link and tool actions open bound instances without changing application context. */
export function inspect(target: PreviewTarget) {
  switch (target.kind) {
    case 'file':
      return openPanel({
        kind: 'explorer',
        source: { mode: 'bound', directory: target.directory, path: target.path },
        line: target.line,
      });
    case 'url':
      return openPanel({ kind: 'web', url: target.url });
    case 'git':
    case 'edit':
      return openPanel({ kind: 'diff', target });
  }
}

/** Only well-formed edit fragments can enter the diff viewer. */
export function editsOf(value: import('./protocol').Json | undefined): Edit[] {
  if (!Array.isArray(value)) return [];
  return value.filter(
    (edit): edit is Edit =>
      !!edit &&
      typeof edit === 'object' &&
      !Array.isArray(edit) &&
      typeof edit.oldText === 'string' &&
      typeof edit.newText === 'string',
  );
}
