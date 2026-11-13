import type { InputOrigin, Message, Part } from './protocol';
import type { readGroups } from './tool-display';

export function isUserInputOrigin(origin: InputOrigin | null | undefined) {
  return origin?.kind === 'user' || origin?.kind === 'channel';
}

export function canRegenerateInputOrigin(origin: InputOrigin | null | undefined) {
  return origin?.kind === 'user';
}

export function channelOrigin(origin: InputOrigin | null | undefined) {
  return origin?.kind === 'channel' ? origin : null;
}

export function sourceSessionId(origin: InputOrigin | null) {
  switch (origin?.kind) {
    case 'agent':
      return origin.source.session_id;
    case 'agent_finished':
      return origin.execution.session_id;
    case 'request_cancelled':
      return origin.request.session_id;
    default:
      return undefined;
  }
}

export function sourceFallback(origin: InputOrigin | null) {
  switch (origin?.kind) {
    case 'agent':
      return 'Agent';
    case 'agent_finished':
      return '完成';
    case 'request_cancelled':
      return '取消';
    default:
      return 'Agent';
  }
}

export function visiblePart(part: Part, reads?: ReturnType<typeof readGroups>) {
  switch (part.body.kind) {
    case 'text':
    case 'reasoning':
      return !!part.body.text.trim();
    case 'tool':
      return reads?.get(part.id)?.length !== 0;
    default:
      return true;
  }
}

export function hasProcessContent(
  message: Pick<Message, 'parts' | 'overview'>,
  reads?: ReturnType<typeof readGroups>,
) {
  const outside = new Set(message.overview.outside);
  const hidden = message.parts.filter((part) => !outside.has(part.id) && !visiblePart(part, reads)).length;
  // Unloaded parts remain candidates; only known invisible parts can rule out a process.
  return message.overview.process_count > hidden;
}

export function isCompacting(part?: Part) {
  return part?.body.kind === 'summary' && part.body.progress.kind === 'running';
}

export function partIsActive(part: Part | undefined, lastId: string | undefined, running: boolean): boolean {
  if (!running || !part) return false;
  switch (part.body.kind) {
    case 'reasoning':
      return !part.body.finished;
    case 'tool':
      return part.body.progress.kind !== 'finished';
    case 'summary':
      return part.body.progress.kind === 'running';
    default:
      return part.id === lastId;
  }
}

/** Fold only the completed prefix. A group containing live work retains its first Step. */
export function partitionParts(
  parts: readonly Part[],
  outsideIds: readonly string[],
  reads?: ReturnType<typeof readGroups>,
  receiptIds: readonly string[] = [],
) {
  const process: string[] = [];
  const outside: string[] = [];
  const mandatory = new Set(outsideIds.filter((id) => !receiptIds.includes(id)));
  let retained = false;
  for (const part of parts) {
    if (!visiblePart(part, reads)) continue;
    const group = reads?.get(part.id);
    retained ||= mandatory.has(part.id) || !!group?.some((call) => mandatory.has(call.partId));
    (retained ? outside : process).push(part.id);
  }
  return { process, outside };
}
