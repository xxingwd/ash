import { formatDuration } from './format';
import { agentSourceSessionId, type HistoryCoverage, type TranscriptRow } from './session-state';
import type { LiveItem, SessionItem } from './session-wire';

export type ProcessGroup = {
  key: string;
  members: TranscriptRow[];
  collaborationCount: number;
  sealed: boolean;
  partial: boolean;
  running: boolean;
  executionClosed: boolean;
  elapsedMs?: number;
};
export type TranscriptEntry =
  | { key: string; kind: 'item'; row: TranscriptRow }
  | { key: string; kind: 'process'; group: ProcessGroup };

function isCollaboration(item: SessionItem | LiveItem) {
  return item.kind === 'message' && agentSourceSessionId(item.source) !== null;
}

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
  let elapsed: number | undefined = 0;
  const closeExecution = (elapsedMs?: number, continuing = false) => {
    if (latestProcess) {
      elapsed = elapsed === undefined || elapsedMs === undefined ? undefined : elapsed + elapsedMs;
      if (continuing) return;
      latestProcess.executionClosed = true;
      latestProcess.elapsedMs = elapsed;
    }
    latestProcess = undefined;
    seal();
  };
  const startProcess = (key: string): ProcessGroup => {
    const process: ProcessGroup = {
      key,
      members: [],
      collaborationCount: 0,
      sealed: false,
      partial: !knownStart,
      running: false,
      executionClosed: false,
    };
    elapsed = 0;
    latestProcess = process;
    pending.push(process);
    entries.push({ key: `process:${key}`, kind: 'process', group: process });
    return process;
  };

  for (const [index, row] of rows.entries()) {
    const closedBefore = closedThrough(row.position);
    while (coverage.ranges[range] && coverage.ranges[range][1] < row.position) range++;
    const span = coverage.ranges[range];
    const sameRange = !!(span && previous && span[0] <= previous.position);
    const { kind, item } = row.value();
    const breakBefore = kind !== 'recovering' && item.break_before;
    const agent = isCollaboration(item);
    // An agent handoff can start another execution inside the same visual process.
    const continuing = sameRange && agent && !!group;
    if (closedBefore !== undefined)
      closeExecution(
        coverage.elapsedAt?.get(closedBefore) ??
          (breakBefore && sameRange ? coverage.elapsedBefore?.get(row.position) : undefined),
        continuing,
      );
    if (!sameRange) {
      group = undefined;
      latestProcess = undefined;
      pending = [];
      knownStart = span?.[0] === 0n;
    }
    if (breakBefore && (closedBefore === undefined || !sameRange))
      closeExecution(coverage.elapsedBefore?.get(row.position), continuing);
    const next = rows[index + 1];
    const intermediate =
      group?.collaborationCount &&
      kind === 'committed' &&
      item.kind === 'message' &&
      item.submission === null &&
      next &&
      next.position <= span?.[1] &&
      isCollaboration(next.value().item);
    if (item.kind === 'error' || (item.kind === 'message' && !agent && !intermediate)) {
      // An empty/temporarily recovering assistant slot is still a stable
      // transcript row; it is not proof that the preceding process sealed.
      if (
        kind !== 'recovering' &&
        (item.kind === 'error' || item.submission !== null || item.content[0].text.trim())
      )
        seal();
      else group = undefined;
      entries.push({ key: `item:${row.id}`, kind: 'item', row });
    } else {
      group ??= startProcess(row.id);
      group.members.push(row);
      if (agent) group.collaborationCount++;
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
  let tools = 0;
  const messages = group.collaborationCount;
  const editedFiles = new Set<string>();
  let editedFilesUnknown = false;
  for (const row of group.members) {
    const { kind, item } = row.value();
    kinds.add(item.kind);
    if (item.kind !== 'tool') continue;
    tools++;
    if (kind !== 'committed' || item.phase !== 'finished') continue;
    const target = item.resource;
    if (target?.kind === 'edit' || (target?.kind === 'file' && !target.read)) editedFiles.add(target.path);
    else if (item.name === 'edit' || item.name === 'write') editedFilesUnknown = true;
  }
  const labels = group.partial ? ['已加载'] : [];
  if (messages) labels.push(`${messages} 条协作消息`);
  if (tools) {
    labels.push(`${tools} 次工具调用`);
    if (editedFilesUnknown) labels.push('编辑文件数未知');
    else if (editedFiles.size) labels.push(`编辑 ${editedFiles.size} 个文件`);
  } else if (kinds.size === 1 && kinds.has('reasoning')) labels.push('思考');
  else if (kinds.size === 1 && kinds.has('summary')) labels.push('上下文压缩');
  else if (kinds.size === 1 && kinds.has('context')) labels.push('上下文更新');
  else if (!messages) labels.push('执行过程');
  if (group.executionClosed)
    labels.push(group.elapsedMs === undefined ? '执行耗时未知' : `耗时 ${formatDuration(group.elapsedMs)}`);
  return labels;
}
