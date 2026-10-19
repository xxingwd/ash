import { diffLines } from 'diff';
import type { Edit } from './inspector';
import type { Entry, Json, ToolCall } from './protocol';

export type Tool = { name: string; arguments: Record<string, Json> };

/** Shorten paths inside the working directory; keep outside paths absolute. Display only. */
export function displayPath(path: string, directory?: string) {
  if (!path || !directory?.startsWith('/')) return path;
  const normalize = (absolute: string) => {
    const parts: string[] = [];
    for (const part of absolute.split('/')) {
      if (part === '..') parts.pop();
      else if (part && part !== '.') parts.push(part);
    }
    return `/${parts.join('/')}`;
  };
  const root = normalize(directory);
  const full = normalize(path.startsWith('/') ? path : `${root}/${path}`);
  const prefix = root === '/' ? root : `${root}/`;
  return full === root ? '.' : full.startsWith(prefix) ? full.slice(prefix.length) : full;
}

/** Count only changed lines in this call's replacements, excluding shared context. */
export function editChanges(edits: readonly Edit[]) {
  return edits.reduce(
    (total, edit) => {
      for (const change of diffLines(edit.oldText, edit.newText)) {
        if (change.removed) total.deletions += change.count;
        if (change.added) total.additions += change.count;
      }
      return total;
    },
    { deletions: 0, additions: 0 },
  );
}

/** Decode UTF-8 text for display while retaining URL separators and ASCII escapes. */
export function displayUrl(url: string) {
  return url.replace(/(?:%[89a-f][0-9a-f])+/gi, (encoded) => {
    try {
      return decodeURIComponent(encoded);
    } catch {
      return encoded;
    }
  });
}

export function stringArg(tool: Tool, key: string) {
  const value = tool.arguments[key];
  return typeof value === 'string' ? value : undefined;
}

export function readLine(tool: Tool) {
  const offset = tool.arguments.offset;
  return typeof offset === 'number' && Number.isInteger(offset) && offset > 0 ? offset : undefined;
}

export function readRange(tool: Tool) {
  const start = readLine(tool);
  const limit = tool.arguments.limit;
  if (!start && typeof limit !== 'number') return '';
  const first = start ?? 1;
  return typeof limit === 'number' && Number.isInteger(limit) && limit > 0
    ? `:${first}–${first + limit - 1}`
    : `:${first}`;
}

export function previewTool(value: Json): Tool {
  if (!value || typeof value !== 'object' || Array.isArray(value))
    return { name: '工具执行', arguments: { value } };
  const args = value.arguments;
  return {
    name: typeof value.name === 'string' ? value.name : '工具执行',
    arguments: args && typeof args === 'object' && !Array.isArray(args) ? args : value,
  };
}

/** Group consecutive reads in the same turn, including across Entry boundaries. */
export function readGroups(entries: readonly Entry[], boundaries: ReadonlySet<string> = new Set()) {
  const groups = new Map<string, ToolCall[]>();
  let group: ToolCall[] | undefined;
  let turn: string | undefined;
  for (const entry of entries) {
    // Previously visible groups stay in place when earlier history is revealed.
    if (boundaries.has(entry.id)) group = undefined;
    if (entry.body.kind !== 'output') {
      group = undefined;
      turn = undefined;
      continue;
    }
    if (entry.body.turn_id !== turn) group = undefined;
    turn = entry.body.turn_id;
    for (const item of entry.body.items) {
      if (item.kind === 'text' && !item.text) continue;
      if (item.kind === 'tool_call' && item.call.name === 'read') {
        if (group) {
          group.push(item.call);
          groups.set(item.call.id, []);
        } else {
          group = [item.call];
          groups.set(item.call.id, group);
        }
      } else group = undefined;
    }
  }
  return groups;
}
