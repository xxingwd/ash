import type { Part } from './protocol';
import type { readGroups } from './tool-display';

export function visiblePart(part: Part, reads?: ReturnType<typeof readGroups>) {
  switch (part.body.kind) {
    case 'text':
    case 'reasoning':
      return !!part.body.text.trim();
    case 'tool':
      return (
        part.body.name !== 'read' ||
        part.body.progress.kind !== 'finished' ||
        reads?.get(part.id)?.length !== 0
      );
    default:
      return true;
  }
}

export function isCompacting(part?: Part) {
  return part?.body.kind === 'summary' && part.body.progress.kind === 'running';
}

export function partIsActive(part: Part | undefined, lastId: string | undefined, running: boolean): boolean {
  if (!running || !part) return false;
  switch (part.body.kind) {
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
  running: boolean,
  reads?: ReturnType<typeof readGroups>,
) {
  const process: string[] = [];
  const outside: string[] = [];
  const last = parts.at(-1);
  for (const part of parts) {
    if (!visiblePart(part, reads)) continue;
    const visible =
      partIsActive(part, last?.id, running) ||
      (!running && part === last && part.body.kind === 'text') ||
      (part.body.kind === 'summary' &&
        (part.body.progress.kind === 'failed' || part.body.progress.kind === 'cancelled'));
    (visible ? outside : process).push(part.id);
  }
  return { process, outside };
}
