import { describe, expect, it } from 'vite-plus/test';
import type { Message, Part } from './protocol';
import { hasProcessContent, partIsActive, partitionParts } from './message-parts';

const text = (id: string, text = id): Part => ({
  id,
  position: 0,
  durability: 'confirmed',
  body: { kind: 'text', text },
});

describe('process disclosure availability', () => {
  const message = (parts: Part[], outside: string[], count: number): Pick<Message, 'parts' | 'overview'> => ({
    parts,
    overview: {
      outside,
      process_count: count,
      user_receipts: [],
      tool_count: 0,
      copy: null,
      has_output: false,
      phase: 'working',
    },
  });

  it('does not offer a process consisting only of loaded blank text and reasoning', () => {
    const thought: Part = {
      id: 'thought',
      position: 0,
      durability: 'confirmed',
      body: { kind: 'reasoning', text: ' \n\u2003', elapsed_seconds: 0, finished: true },
    };
    const output = message([thought, text('blank', ''), text('answer')], ['answer'], 2);
    expect(hasProcessContent(output)).toBe(false);
  });

  it('keeps unloaded parts available even when all loaded process parts are blank', () => {
    expect(hasProcessContent(message([text('blank', ' \n'), text('answer')], ['answer'], 2))).toBe(true);
  });

  it('does not subtract blank outside parts from the hidden count', () => {
    expect(hasProcessContent(message([text('answer', ' ')], ['answer'], 1))).toBe(true);
  });

  it('enables a process as soon as a temporary blank part receives content', () => {
    const part = { ...text('stream', ' '), durability: 'temporary' as const };
    const output = message([part], [], 1);
    expect(hasProcessContent(output)).toBe(false);
    part.body = { kind: 'text', text: 'Now visible' };
    expect(hasProcessContent(output)).toBe(true);
  });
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
  it('retains a continuous suffix while parallel work is unfinished', () => {
    const parts = ['finished', 'running', 'later-finished', 'answer'].map((id, position) => ({
      ...text(id),
      position,
    }));
    expect(partitionParts(parts, ['running', 'answer'])).toEqual({
      process: ['finished'],
      outside: ['running', 'later-finished', 'answer'],
    });
    expect(partitionParts(parts, ['answer'])).toEqual({
      process: ['finished', 'running', 'later-finished'],
      outside: ['answer'],
    });
  });
  it('retains the group representative when a later member is outside', () => {
    const call = (id: string) => ({
      id,
      partId: id,
      name: 'read',
      preview: { description: id, resource: null, changes: null },
      inputReadable: true,
    });
    const reads = new Map([
      ['first', [call('first'), call('second')]],
      ['second', []],
    ]);
    const first: Part = {
      id: 'first',
      position: 1,
      durability: 'confirmed',
      body: {
        kind: 'tool',
        call_id: 'first',
        name: 'read',
        progress: { kind: 'running', preview: call('first').preview },
      },
    };
    expect(partitionParts([text('before'), first, text('after')], ['second'], reads)).toEqual({
      process: ['before'],
      outside: ['first', 'after'],
    });
  });
  it('does not let an input receipt retain completed output after it', () => {
    expect(
      partitionParts([text('receipt'), text('middle'), text('answer')], ['receipt', 'answer'], undefined, [
        'receipt',
      ]),
    ).toEqual({ process: ['receipt', 'middle'], outside: ['answer'] });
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
