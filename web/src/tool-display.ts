import { diffLines } from 'diff';
import type { Edit } from './inspector';
import type { Message, Part, Json, ToolResult } from './protocol';
export type ToolCall = { id: string; name: string; arguments: Record<string, Json>; result: ToolResult };
const calls = new WeakMap<Part, ToolCall>();
export function toolOf(part: Part): ToolCall | undefined {
  const b = part.body;
  if (b.kind !== 'tool') return;
  const saved = calls.get(part);
  if (saved) return saved;
  const call: ToolCall = {
    id: b.call_id,
    name: b.name,
    arguments: b.progress.kind === 'preparing' ? {} : b.progress.input,
    result:
      b.progress.kind === 'finished'
        ? b.progress.result
        : { kind: 'ok', text: '', attachments: [], messages: [] },
  };
  calls.set(part, call);
  return call;
}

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

/** Consecutive reads are grouped within their owning Message. */
export function readGroups(messages: readonly Message[], boundaries: ReadonlySet<string> = new Set()) {
  const groups = new Map<string, ToolCall[]>();
  for (const message of messages) {
    let group: ToolCall[] | undefined;
    if (boundaries.has(message.id)) group = undefined;
    for (const part of message.parts) {
      if ((part.body.kind === 'text' || part.body.kind === 'reasoning') && !part.body.text) continue;
      const call = toolOf(part);
      if (call?.name === 'read' && part.body.kind === 'tool' && part.body.progress.kind === 'finished') {
        if (group) {
          group.push(call);
          groups.set(part.id, []);
        } else {
          group = [call];
          groups.set(part.id, group);
        }
      } else group = undefined;
    }
  }
  return groups;
}
