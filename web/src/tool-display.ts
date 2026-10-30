import { diffLines } from 'diff';
import { editsOf, type Edit } from './inspector';
import type { Message, Part, Json, ToolProgress, ToolResult } from './protocol';
export type Tool = { name: string; arguments: Record<string, Json> };
export type ToolCall = Tool & { id: string; inputText: string; result?: ToolResult };
const calls = new WeakMap<Part, ToolCall>();
export function toolOf(part: Part): ToolCall | undefined {
  const b = part.body;
  if (b.kind !== 'tool') return;
  const saved = calls.get(part);
  if (saved) return saved;
  const progress = b.progress;
  const call: ToolCall = {
    id: b.call_id,
    name: b.name,
    arguments: inputArguments(progress),
    get inputText() {
      return progress.kind === 'preparing' ? progress.input_text : JSON.stringify(progress.input, null, 2);
    },
    result: progress.kind === 'finished' ? progress.result : undefined,
  };
  calls.set(part, call);
  return call;
}

function inputArguments(progress: ToolProgress): Record<string, Json> {
  try {
    const value: Json = progress.kind === 'preparing' ? JSON.parse(progress.input_text) : progress.input;
    return value && typeof value === 'object' && !Array.isArray(value) ? value : {};
  } catch {
    return {};
  }
}

/** Keep output and received Agent messages as plain, copyable text. */
export function toolOutputText(result: ToolResult) {
  if (result.kind === 'error') return result.error;
  return [result.text, result.messages.length ? JSON.stringify(result.messages, null, 2) : '']
    .filter(Boolean)
    .join('\n\n');
}

/** Format snake_case tool names for display without changing their identifiers. */
export function displayToolName(name: string) {
  return name
    .split('_')
    .filter(Boolean)
    .map((word) => word.charAt(0).toUpperCase() + word.slice(1))
    .join(' ');
}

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

/** Collapsed header text. Bash cwd and other secondary arguments stay in the expanded input. */
export function headerLabel(tool: Tool, directory?: string) {
  const raw = (key: string) => stringArg(tool, key);
  const located = () => {
    const path = raw('path');
    return path === undefined ? undefined : { path, text: displayPath(path, directory) };
  };
  switch (tool.name) {
    case 'bash': {
      const text = raw('command');
      return text === undefined ? undefined : { text, title: text };
    }
    case 'grep':
    case 'glob': {
      const pattern = raw('pattern');
      if (pattern === undefined) return;
      const path = located();
      const include = tool.name === 'grep' ? raw('include') : undefined;
      return {
        text: [pattern, path?.text, include].filter(Boolean).join(' '),
        title: [pattern, path?.path, include].filter(Boolean).join(' '),
      };
    }
    case 'read': {
      const path = located();
      return path && { text: `${path.text}${readRange(tool)}`, title: path.path };
    }
    case 'write': {
      const path = located();
      return path && { text: path.text, title: path.path };
    }
    case 'edit': {
      const path = located();
      const edits = editsOf(tool.arguments.edits);
      const changes = edits.length ? editChanges(edits) : undefined;
      if (!path && !changes) return;
      return { text: path?.text ?? '', title: path?.path ?? '', ...(changes ? { changes } : {}) };
    }
    case 'webfetch': {
      const url = raw('url');
      return url ? { text: displayUrl(url), title: url } : undefined;
    }
    case 'agent':
    case 'create_agent': {
      const text = raw('message');
      return text === undefined ? undefined : { text, title: text };
    }
    default: {
      const text = Object.entries(tool.arguments)
        .map(([key, value]) => `${key}: ${typeof value === 'string' ? value : JSON.stringify(value)}`)
        .join(' · ');
      return text ? { text, title: text } : undefined;
    }
  }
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

/** Consecutive reads are grouped within their owning Message. */
export function readGroups(messages: readonly Message[]) {
  const groups = new Map<string, ToolCall[]>();
  for (const message of messages) {
    let group: ToolCall[] | undefined;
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
