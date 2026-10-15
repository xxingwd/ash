import type { Item, Json, ToolCall } from './types';

export type EditFragment = { oldText: string; newText: string };
export type GrepMatch = { path: string; line: number; text: string };

export function stringArg(args: Record<string, Json>, key: string): string | undefined {
  const value = args[key];
  return typeof value === 'string' ? value : undefined;
}

export function numberArg(args: Record<string, Json>, key: string): number | undefined {
  const value = args[key];
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined;
}

export function displayLabel(name: string): string {
  return name ? name.charAt(0).toUpperCase() + name.slice(1) : name;
}

export function shortPath(path: string): string {
  const trimmed = path.replace(/\\/g, '/').replace(/\/+$/, '');
  return trimmed.split('/').filter(Boolean).at(-1) || trimmed || path;
}

export function collapseWhitespace(value: string): string {
  return value.split(/\s+/).filter(Boolean).join(' ');
}

/** Drop credentials, query, and fragment the way the terminal summary does. */
export function displayUrl(url: string): string {
  const withoutQuery = (url.split('#')[0] ?? url).split('?')[0] ?? url;
  const separator = withoutQuery.indexOf('://');
  if (separator < 0) return withoutQuery;
  const scheme = withoutQuery.slice(0, separator);
  const rest = withoutQuery.slice(separator + 3);
  const slash = rest.indexOf('/');
  const authority = slash < 0 ? rest : rest.slice(0, slash);
  const path = slash < 0 ? '' : rest.slice(slash);
  const host = authority.slice(authority.lastIndexOf('@') + 1);
  return `${scheme}://${host}${path}`;
}

export function editsOf(value: Json | undefined): EditFragment[] {
  if (!Array.isArray(value)) return [];
  return value.filter(
    (edit): edit is EditFragment =>
      !!edit &&
      typeof edit === 'object' &&
      !Array.isArray(edit) &&
      typeof edit.oldText === 'string' &&
      typeof edit.newText === 'string',
  );
}

function linesOf(value: string): string[] {
  if (!value) return [];
  const lines = value.split(/\r?\n/);
  if (lines.at(-1) === '') lines.pop();
  return lines;
}

export function lineCount(value: string): number {
  return linesOf(value).length;
}

export type DiffLine = { kind: 'add' | 'remove' | 'context' | 'sep'; text: string };

function diffLines(before: string, after: string): DiffLine[] {
  const oldLines = linesOf(before);
  const newLines = linesOf(after);
  if (oldLines.length * newLines.length > 8_000) {
    return [
      ...oldLines.map((text) => ({ kind: 'remove' as const, text })),
      ...newLines.map((text) => ({ kind: 'add' as const, text })),
    ];
  }
  const rows = oldLines.length;
  const columns = newLines.length;
  const scores = Array.from({ length: rows + 1 }, () => new Uint32Array(columns + 1));
  for (let row = rows - 1; row >= 0; row--) {
    for (let column = columns - 1; column >= 0; column--) {
      scores[row][column] =
        oldLines[row] === newLines[column]
          ? scores[row + 1][column + 1] + 1
          : Math.max(scores[row + 1][column], scores[row][column + 1]);
    }
  }
  const lines: DiffLine[] = [];
  let row = 0;
  let column = 0;
  while (row < rows && column < columns) {
    if (oldLines[row] === newLines[column]) {
      lines.push({ kind: 'context', text: oldLines[row] });
      row++;
      column++;
    } else if (scores[row + 1][column] >= scores[row][column + 1]) {
      lines.push({ kind: 'remove', text: oldLines[row++] });
    } else lines.push({ kind: 'add', text: newLines[column++] });
  }
  while (row < rows) lines.push({ kind: 'remove', text: oldLines[row++] });
  while (column < columns) lines.push({ kind: 'add', text: newLines[column++] });
  return lines;
}

/** Line diff of this edit call, with `@@` between replacement blocks. */
export function editDiff(edits: EditFragment[]): DiffLine[] {
  return edits.flatMap((edit, index) => [
    ...(index ? [{ kind: 'sep' as const, text: '@@' }] : []),
    ...diffLines(edit.oldText, edit.newText),
  ]);
}

/** Count inserted and deleted lines, ignoring unchanged context. */
export function changeCounts(edits: EditFragment[]): { added: number; removed: number } {
  return editDiff(edits).reduce(
    (total, line) => ({
      added: total.added + (line.kind === 'add' ? 1 : 0),
      removed: total.removed + (line.kind === 'remove' ? 1 : 0),
    }),
    { added: 0, removed: 0 },
  );
}

export function firstLine(text: string): string {
  return (
    text
      .split(/\r?\n/)
      .find((line) => line.trim())
      ?.trim() ?? ''
  );
}

export function parseGrep(text: string): { summary: string; matches: GrepMatch[] } | null {
  const lines = text.split(/\r?\n/);
  const summary = lines[0] ?? '';
  if (summary !== 'No matches found' && !/^Found \d+ matching lines(?: \(more available\))?$/.test(summary))
    return null;
  const matches: GrepMatch[] = [];
  let path = '';
  for (const line of lines.slice(1)) {
    if (!line || line.startsWith('[Results truncated')) continue;
    const match = /^ {2}Line (\d+): (.*)$/.exec(line);
    if (match && path) {
      matches.push({ path, line: Number(match[1]), text: match[2] ?? '' });
      continue;
    }
    if (line.endsWith(':') && !line.startsWith(' ')) {
      path = line.slice(0, -1);
      continue;
    }
    return null;
  }
  return { summary, matches };
}

export function parseGlob(text: string): { summary: string; paths: string[] } | null {
  const lines = text.split(/\r?\n/);
  const summary = lines[0] ?? '';
  if (summary !== 'No files found' && !/^Found \d+ files$/.test(summary)) return null;
  const paths = lines.slice(1).filter((line) => line && !line.startsWith('['));
  return paths.some((line) => line.startsWith(' ')) ? null : { summary, paths };
}

export function messageBody(value: Json | undefined): string {
  if (typeof value === 'string') return value;
  if (!value || typeof value !== 'object' || Array.isArray(value) || !Array.isArray(value.content)) return '';
  return value.content
    .map((part) =>
      part && typeof part === 'object' && !Array.isArray(part) && typeof part.Text === 'string'
        ? part.Text
        : '',
    )
    .filter(Boolean)
    .join('\n');
}

export function listedAgents(value: Json | undefined): string {
  if (!Array.isArray(value)) return 'all agents';
  const names = value.filter((item): item is string => typeof item === 'string' && item.length > 0);
  return names.length ? names.join(', ') : 'all agents';
}

export type ToolGrouping = 'always' | 'collapsed' | 'never';

/** Match the terminal: reads always aggregate; collaboration tools aggregate until expanded. */
export function toolGrouping(name: string, failed: boolean): ToolGrouping {
  if (failed) return 'never';
  if (name === 'read') return 'always';
  if (['skill', 'agent', 'message', 'remove', 'wait_agent', 'wait'].includes(name)) return 'collapsed';
  return 'never';
}

export function toolDetail(name: string, args: Record<string, Json>): string {
  switch (name) {
    case 'read':
      return shortPath(stringArg(args, 'path') ?? '');
    case 'skill':
      return stringArg(args, 'name') ?? '';
    case 'agent':
      return stringArg(args, 'profile') || 'default';
    case 'agent_status':
    case 'list':
      return stringArg(args, 'agent') || 'all agents';
    case 'wait':
    case 'wait_agent':
      return listedAgents(args.agents);
    case 'message':
    case 'remove':
      return stringArg(args, 'agent') ?? '';
    default:
      return '';
  }
}

export function uniqueDetails(details: string[]): string {
  const seen = new Set<string>();
  return details.filter((detail) => detail && !seen.has(detail) && seen.add(detail)).join(', ');
}

export function toolOf(item: Item): ToolCall | undefined {
  return 'ToolCall' in item ? item.ToolCall : undefined;
}

export type GroupSegment<T> =
  | { kind: 'entry'; id: string; entry: T }
  | { kind: 'group'; id: string; name: string; grouping: ToolGrouping; entries: T[] };

/** Collapse consecutive successful tools the way the terminal transcript does. */
export function groupEntries<T extends { key: string; item: Item }>(entries: T[]): GroupSegment<T>[] {
  const segments: GroupSegment<T>[] = [];
  let index = 0;
  while (index < entries.length) {
    const tool = toolOf(entries[index].item);
    const grouping = tool ? toolGrouping(tool.name, !!tool.result && 'Err' in tool.result) : 'never';
    if (!tool || grouping === 'never') {
      segments.push({ kind: 'entry', id: entries[index].key, entry: entries[index] });
      index++;
      continue;
    }
    let end = index + 1;
    while (end < entries.length) {
      const next = toolOf(entries[end].item);
      if (
        !next ||
        next.name !== tool.name ||
        toolGrouping(next.name, !!next.result && 'Err' in next.result) === 'never'
      )
        break;
      end++;
    }
    if (end === index + 1) segments.push({ kind: 'entry', id: entries[index].key, entry: entries[index] });
    else {
      segments.push({
        kind: 'group',
        id: `group:${tool.id}`,
        name: tool.name,
        grouping,
        entries: entries.slice(index, end),
      });
    }
    index = end;
  }
  return segments;
}
