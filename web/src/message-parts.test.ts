import { describe, expect, it } from 'vitest';
import type { Part } from './protocol';
import { partIsActive, partitionParts } from './message-parts';

const text = (id: string, text = id): Part => ({ id, durability: 'confirmed', body: { kind: 'text', text } });
const tool = (id: string, finished = false): Part => ({
  id,
  durability: 'temporary',
  body: {
    kind: 'tool',
    call_id: id,
    name: 'bash',
    progress: finished
      ? {
          kind: 'finished',
          preview: { description: '', resource: null, changes: null },
          result: { success: true },
        }
      : { kind: 'running', preview: { description: '', resource: null, changes: null } },
  },
});

describe('message process folding', () => {
  it('keeps current text outside and folds it when the next step begins', () => {
    expect(partitionParts([text('first')], true)).toEqual({ process: [], outside: ['first'] });
    expect(partitionParts([text('first'), tool('work')], true)).toEqual({
      process: ['first'],
      outside: ['work'],
    });
  });

  it('keeps every unfinished parallel tool outside regardless of array position', () => {
    const parts = [tool('first'), tool('second', true), tool('third')];
    expect(partitionParts(parts, true)).toEqual({ process: ['second'], outside: ['first', 'third'] });
    expect(
      partitionParts(
        parts.map((part) => tool(part.id, true)),
        true,
      ),
    ).toEqual({
      process: ['first', 'second', 'third'],
      outside: [],
    });
  });

  it('ends the preceding visible thought when a private continuation starts', () => {
    const parts: Part[] = ['visible', ''].map((value, i) => ({
      id: String(i),
      durability: 'confirmed',
      body: { kind: 'reasoning', text: value, elapsed_seconds: 1, finished: true },
    }));
    expect(partIsActive(parts[0], parts.at(-1)?.id, true)).toBe(false);
    expect(partitionParts(parts, true)).toEqual({ process: ['0'], outside: [] });
  });

  it('keeps the final answer outside after completion without exposing earlier text', () => {
    expect(partitionParts([text('middle'), tool('work', true), text('answer')], false)).toEqual({
      process: ['middle', 'work'],
      outside: ['answer'],
    });
  });

  it('does not promote earlier text when the final part is empty', () => {
    expect(partitionParts([text('middle'), text('empty', '  ')], false)).toEqual({
      process: ['middle'],
      outside: [],
    });
  });

  it('omits completed reads absorbed into another read block', () => {
    const read = tool('read', true);
    if (read.body.kind === 'tool') read.body.name = 'read';
    expect(partitionParts([read], false, new Map([['read', []]]))).toEqual({ process: [], outside: [] });
    expect(partitionParts([read], false)).toEqual({ process: ['read'], outside: [] });
  });

  it('folds successful summaries and keeps running, failed and cancelled summaries visible', () => {
    const body = { kind: 'summary' as const };
    for (const progress of [
      { kind: 'running' as const, started_at: '2026-10-26T00:00:00Z' },
      { kind: 'failed' as const, elapsed_seconds: 1, error: 'failure' },
      { kind: 'cancelled' as const, elapsed_seconds: 1 },
    ]) {
      expect(
        partitionParts([{ id: 'summary', durability: 'confirmed', body: { ...body, progress } }], true),
      ).toEqual({
        process: [],
        outside: ['summary'],
      });
    }
    expect(
      partitionParts(
        [
          {
            id: 'summary',
            durability: 'confirmed',
            body: {
              ...body,
              progress: { kind: 'finished', text: 'summary', covered_through: 'history', covered_part: null, elapsed_seconds: 1 },
            },
          },
        ],
        true,
      ),
    ).toEqual({ process: ['summary'], outside: [] });
  });
});
