import { describe, expect, it } from 'vite-plus/test';
import { updateMessage } from './message-update';
import type { Message, MessageUpdate, PartOperation } from './protocol';

const message = (): Message => ({
  id: 'm',
  session_id: 's',
  branch_id: 'b',
  parent_id: null,
  role: 'assistant',
  kind: 'normal',
  overview: {
    user_receipts: [],
    outside: ['p'],
    process_count: 0,
    tool_count: 0,
    copy: null,
    has_output: true,
    phase: 'working',
  },
  queue_order: null,
  queue: null,
  reply_to: null,
  mode: 'followup',
  origin: { kind: 'user' },
  created_at: '',
  execution: {
    kind: 'running',
    started_at: '',
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
  },
  parts: [{ id: 'p', position: 0, durability: 'temporary', body: { kind: 'text', text: '中🙂' } }],
});
const publication = (operations: PartOperation[]): MessageUpdate => ({
  session_id: 's',
  message_id: 'm',
  state: null,
  overview: null,
  parts: [],
  operations,
});
describe('atomic message updates', () => {
  it('treats zero-second finished reasoning as immutable', () => {
    const original = message();
    original.parts = [
      {
        id: 'p',
        position: 0,
        durability: 'temporary',
        body: { kind: 'reasoning', text: '思考🙂', elapsed_seconds: 0, finished: false },
      },
    ];
    const finished = updateMessage(
      original,
      publication([{ kind: 'finish_reasoning', part_id: 'p', elapsed_seconds: 0 }]),
    );
    expect(() =>
      updateMessage(finished, publication([{ kind: 'append', part_id: 'p', offset: 4, text: 'late' }])),
    ).toThrow();
    expect(() =>
      updateMessage(finished, publication([{ kind: 'finish_reasoning', part_id: 'p', elapsed_seconds: 1 }])),
    ).toThrow();
    expect(finished.parts[0].body).toMatchObject({ text: '思考🙂', finished: true, elapsed_seconds: 0 });
  });
  it('appends at a UTF-16 boundary and confirms the same identity', () => {
    const original = message();
    const result = updateMessage(
      original,
      publication([
        { kind: 'append', part_id: 'p', offset: 3, text: '再见👋' },
        { kind: 'confirm', part_ids: ['p'] },
      ]),
    );
    expect(result.parts[0]).toEqual({
      id: 'p',
      position: 0,
      durability: 'confirmed',
      body: { kind: 'text', text: '中🙂再见👋' },
    });
    expect(original.parts[0].body).toEqual({ kind: 'text', text: '中🙂' });
  });
  it('rejects a complete batch when a later operation has the wrong baseline', () => {
    const original = message();
    expect(() =>
      updateMessage(
        original,
        publication([
          { kind: 'append', part_id: 'p', offset: 3, text: 'accepted only together' },
          { kind: 'append', part_id: 'p', offset: 2, text: 'wrong' },
        ]),
      ),
    ).toThrow('文本位置不符');
    expect(original.parts[0].body).toEqual({ kind: 'text', text: '中🙂' });
  });
  it('preserves untouched part identity and rejects mutation after confirmation', () => {
    const original = message();
    const result = updateMessage(original, publication([]));
    expect(result.parts[0]).toBe(original.parts[0]);
    const confirmed = updateMessage(original, publication([{ kind: 'confirm', part_ids: ['p'] }]));
    expect(() => updateMessage(confirmed, publication([{ kind: 'remove', part_ids: ['p'] }]))).toThrow();
  });
  it('finishes a tool with metadata without downloading input or output', () => {
    const original = message(),
      preview = { description: 'printf hello', resource: null, changes: null };
    original.parts = [
      {
        id: 'tool',
        position: 0,
        durability: 'temporary',
        body: { kind: 'tool', name: 'bash', call_id: 'call', progress: { kind: 'running', preview } },
      },
    ];
    const result = updateMessage(
      original,
      publication([
        {
          kind: 'finish_tool',
          preview: { description: 'pwd', resource: null, changes: null },
          part_id: 'tool',
          result: { success: true },
        },
      ]),
    );
    const body = result.parts[0].body;
    expect(body.kind === 'tool' && body.progress.kind === 'finished' && body.progress.preview).toEqual({
      description: 'pwd',
      resource: null,
      changes: null,
    });
  });
});
