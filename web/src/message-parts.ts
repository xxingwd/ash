import type { InputOrigin, Message, Part } from './protocol';
import type { readGroups } from './tool-display';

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

/** Inactive steps fold together; live work and the final answer stay outside. */
export function partitionParts(
  parts: readonly Part[],
  outsideIds: readonly string[],
  reads?: ReturnType<typeof readGroups>,
) {
  const process: string[] = [];
  const outside: string[] = [];
  const visible = new Set(outsideIds);
  for (const part of parts) {
    if (!visiblePart(part, reads)) continue;
    (visible.has(part.id) ? outside : process).push(part.id);
  }
  return { process, outside };
}
