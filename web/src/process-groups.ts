import { formatDuration } from './format';
import type { HistoryCoverage, TranscriptRow } from './session-state';

export type ProcessGroup = {
  key: string;
  members: TranscriptRow[];
  sealed: boolean;
  partial: boolean;
  running: boolean;
  executionClosed: boolean;
  elapsedMs?: number;
};
export type TranscriptEntry =
  | { key: string; kind: 'item'; row: TranscriptRow; continuation: boolean }
  | { key: string; kind: 'process'; group: ProcessGroup };

/** Aggregate only process rows proven contiguous by the loaded coverage. */
export function processGroups(
  rows: readonly TranscriptRow[],
  coverage: HistoryCoverage,
  running: boolean,
  mounted?: ReadonlyMap<string, ProcessGroup>,
) {
  const entries: TranscriptEntry[] = [];
  let group: ProcessGroup | undefined;
  let latestProcess: ProcessGroup | undefined;
  let pending: ProcessGroup[] = [];
  let previous: TranscriptRow | undefined;
  let range = 0;
  let cut = 0;
  // Closed tails arrive in position order, so each cut is visited once.
  function closedThrough(before?: bigint) {
    if (!previous) return;
    while (cut < coverage.closedTails.length) {
      const tail = coverage.closedTails[cut];
      if (before !== undefined && tail >= before) break;
      cut++;
      if (tail >= previous.position && coverage.ranges[range]?.[1] >= tail) return tail;
    }
  }
  let knownStart = false;

  const seal = () => {
    for (const pendingGroup of pending) pendingGroup.sealed = true;
    pending = [];
    group = undefined;
    knownStart = true;
  };
  const closeExecution = (elapsedMs?: number) => {
    if (latestProcess) {
      latestProcess.executionClosed = true;
      latestProcess.elapsedMs = elapsedMs;
    }
    latestProcess = undefined;
    seal();
  };
  const processRow = (row: TranscriptRow) => {
    if (!group) {
      group = {
        key: row.id,
        members: [],
        sealed: false,
        partial: !knownStart,
        running: false,
        executionClosed: false,
      };
      latestProcess = group;
      pending.push(group);
      entries.push({ key: `process:${group.key}`, kind: 'process', group });
    }
    group.members.push(row);
  };

  for (const row of rows) {
    const closedBefore = closedThrough(row.position);
    while (coverage.ranges[range] && coverage.ranges[range][1] < row.position) range++;
    const span = coverage.ranges[range];
    const sameRange = !!(span && previous && span[0] <= previous.position);
    const { kind, item } = row.value();
    const breakBefore = kind !== 'recovering' && item.break_before;
    if (closedBefore !== undefined)
      closeExecution(
        coverage.elapsedAt?.get(closedBefore) ??
          (breakBefore && sameRange ? coverage.elapsedBefore?.get(row.position) : undefined),
      );
    if (!sameRange) {
      group = undefined;
      latestProcess = undefined;
      pending = [];
      knownStart = span?.[0] === 0n;
    }
    if (breakBefore) closeExecution(coverage.elapsedBefore?.get(row.position));
    if (item.kind === 'message' || item.kind === 'error') {
      // An empty/temporarily recovering assistant slot is still a stable
      // transcript row; it is not proof that the preceding process sealed.
      if (
        kind !== 'recovering' &&
        (item.kind === 'error' || item.submission !== null || item.content[0].text.trim())
      )
        seal();
      else group = undefined;
      entries.push({
        key: `item:${row.id}`,
        kind: 'item',
        row,
        continuation: sameRange && !closedBefore && !breakBefore,
      });
    } else {
      processRow(row);
    }
    previous = row;
  }

  const tailClose = closedThrough();
  if (tailClose !== undefined) closeExecution(coverage.elapsedAt?.get(tailClose));

  if (running && group && !group.sealed) group.running = true;

  // Reuse the rightmost previously mounted group when a page bridges a gap:
  // it owns the already visible tail. A split never reuses a key twice.
  for (const entry of entries) {
    if (entry.kind !== 'process') continue;
    const retained = entry.group.members.findLast((member) => mounted?.has(member.id));
    if (!retained) continue;
    entry.key = `process:${retained.id}`;
    entry.group.key = retained.id;
  }
  return {
    entries,
    groups: new Map(
      entries.flatMap((entry) => (entry.kind === 'process' ? [[entry.group.key, entry.group] as const] : [])),
    ),
  };
}

export function processLabels(group: ProcessGroup): string[] {
  const kinds = new Set<TranscriptRow['kind']>();
  const tools = new Set<string>();
  const editedFiles = new Set<string>();
  let editedFilesUnknown = false;
  for (const row of group.members) {
    const { kind, item } = row.value();
    kinds.add(item.kind);
    if (item.kind !== 'tool') continue;
    tools.add(item.call_id);
    if (kind !== 'committed' || item.phase !== 'finished') continue;
    const target = item.resource;
    if (target?.kind === 'edit' || (target?.kind === 'file' && !target.read)) editedFiles.add(target.path);
    else if (item.name === 'edit' || item.name === 'write') editedFilesUnknown = true;
  }
  const labels = group.partial ? ['已加载'] : [];
  if (tools.size) {
    labels.push(`${tools.size} 次工具调用`);
    if (editedFilesUnknown) labels.push('编辑文件数未知');
    else if (editedFiles.size) labels.push(`编辑 ${editedFiles.size} 个文件`);
  } else if (kinds.size === 1 && kinds.has('reasoning')) labels.push('思考');
  else if (kinds.size === 1 && kinds.has('summary')) labels.push('上下文压缩');
  else if (kinds.size === 1 && kinds.has('context')) labels.push('上下文更新');
  else labels.push('执行过程');
  if (group.executionClosed)
    labels.push(group.elapsedMs === undefined ? '执行耗时未知' : `耗时 ${formatDuration(group.elapsedMs)}`);
  return labels;
}
