import { describe, expect, it } from 'vitest';
import type { Part } from './protocol';
import { partIsActive, partitionParts } from './message-parts';

const text = (id: string, text = id): Part => ({
  id,
  position: 0,
  durability: 'confirmed',
  body: { kind: 'text', text },
});

describe('partial message process folding', () => {
  it('does not promote the last loaded intermediate text while the final part is unloaded', () => {
    expect(partitionParts([text('middle')], ['answer'])).toEqual({ process: ['middle'], outside: [] });
  });
  it('keeps the directly visible answer outside when older pages arrive', () => {
    const answer = text('answer');
    expect(partitionParts([answer], ['answer'])).toEqual({ process: [], outside: ['answer'] });
    expect(partitionParts([text('middle'), answer], ['answer'])).toEqual({
      process: ['middle'],
      outside: ['answer'],
    });
  });
  it('does not promote earlier text when the actual final text is blank', () => {
    expect(partitionParts([text('middle'), text('blank', '  ')], ['blank'])).toEqual({
      process: ['middle'],
      outside: [],
    });
  });
  it('omits a completed read only when its loaded group absorbs it', () => {
    const read: Part = {
      id: 'read',
      position: 0,
      durability: 'confirmed',
      body: {
        kind: 'tool',
        call_id: 'call',
        name: 'read',
        progress: {
          kind: 'finished',
          preview: { description: '', resource: null, changes: null },
          result: { success: true },
        },
      },
    };
    expect(partitionParts([read], [], new Map([['read', []]]))).toEqual({ process: [], outside: [] });
    expect(partitionParts([read], [])).toEqual({ process: ['read'], outside: [] });
  });
  it('uses a reasoning completion fact even when it is the newest loaded part', () => {
    const thought: Part = {
      id: 'thought',
      position: 0,
      durability: 'temporary',
      body: { kind: 'reasoning', text: 'done', elapsed_seconds: 0, finished: true },
    };
    expect(partIsActive(thought, thought.id, true)).toBe(false);
    expect(partitionParts([thought], [])).toEqual({ process: ['thought'], outside: [] });
  });
});
