import type { Message, Part, ToolResult, ToolSummary, ToolPreview } from './protocol';
export type Tool = { name: string; preview: ToolPreview };
export type ToolCall = Tool & { id: string; partId: string; inputReadable: boolean; summary?: ToolSummary };
const calls = new WeakMap<Part, ToolCall>();
export function toolOf(part: Part): ToolCall | undefined {
  const b = part.body;
  if (b.kind !== 'tool') return;
  const saved = calls.get(part);
  if (saved) return saved;
  const progress = b.progress;
  const call: ToolCall = {
    id: b.call_id,
    partId: part.id,
    name: b.name,
    inputReadable: progress.kind !== 'preparing',
    preview: progress.preview,
    summary: progress.kind === 'finished' ? progress.result : undefined,
  };
  calls.set(part, call);
  return call;
}

/** Tool results contain status and tool output; input bodies have their own Steps. */
export function toolOutputText(result: ToolResult) {
  return result.kind === 'error' ? result.error : result.text;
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

/** Collapsed header text. Bash cwd and other secondary arguments stay in the expanded input. */
export function headerLabel(tool: Tool, directory?: string) {
  const preview = tool.preview;
  const resource = preview.resource;
  const path = resource && (resource.kind === 'file' || resource.kind === 'edit') ? resource.path : undefined;
  let text = path ? displayPath(path, directory) : preview.description;
  if (resource?.kind === 'file' && resource.read) {
    const first = resource.line ?? 1;
    if (resource.limit) text += `:${first}–${first + resource.limit - 1}`;
    else if (resource.line) text += `:${first}`;
  }
  if (resource?.kind === 'url') text = displayUrl(resource.url);
  return {
    text,
    title: path ?? (resource?.kind === 'url' ? resource.url : preview.description),
    changes: preview.changes ?? undefined,
  };
}

/** Consecutive reads join a group once running; the first member owns the group key. */
export function readGroups(messages: readonly Message[]) {
  const groups = new Map<string, ToolCall[]>();
  for (const message of messages) {
    let group: ToolCall[] | undefined;
    let previous: number | undefined;
    for (const part of message.parts) {
      if (previous !== undefined && part.position !== previous + 1) group = undefined;
      previous = part.position;
      if ((part.body.kind === 'text' || part.body.kind === 'reasoning') && !part.body.text) continue;
      if (part.body.kind !== 'tool' || part.body.progress.kind === 'preparing') {
        group = undefined;
        continue;
      }
      const call = toolOf(part);
      if (!call || call.preview.resource?.kind !== 'file' || !call.preview.resource.read) {
        group = undefined;
        continue;
      }
      if (group) {
        group.push(call);
        groups.set(part.id, []);
      } else {
        group = [call];
        groups.set(part.id, group);
      }
    }
  }
  return groups;
}
