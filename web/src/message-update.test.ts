import { describe, expect, it, vi } from 'vite-plus/test';
import { Projection } from './state';
import type { Change, ItemDetail, ItemOverview, ReadPage } from './protocol';

const message = (): ItemDetail => ({
  id: 'item',
  turn_id: 'turn',
  position: 0,
  durability: 'temporary',
  body: {
    kind: 'message',
    source: { kind: 'assistant' },
    content: [{ kind: 'text', text: '中🙂', truncated: false }],
    submission: null,
    reply_to: null,
  },
});
const overview = (
  body: ItemOverview['body'],
  durability: ItemOverview['durability'] = 'temporary',
): ItemOverview => ({ id: 'item', turn_id: 'turn', position: 0, durability, body });
function update(item: ItemOverview): Change {
  return { kind: 'item_update', update: { session_id: 'session', turn_id: 'turn', item } };
}
function append(offset: number, text: string): Change {
  return {
    kind: 'item_detail_update',
    session_id: 'session',
    turn_id: 'turn',
    item_id: 'item',
    operation: { kind: 'text_append', content_index: 0, utf16_offset: offset, text },
  };
}
function install(facts: Projection, detail: ItemDetail) {
  facts.page('session', { kind: 'item_detail', range_id: 'lease', detail } as ReadPage);
}

describe('atomic item updates', () => {
  it('separates assistant text changes from placement and visibility changes', () => {
    const facts = new Projection();
    const body: Extract<ItemOverview['body'], { kind: 'message' }> = {
      kind: 'message',
      source: { kind: 'assistant' },
      content: [{ kind: 'text', text: '中🙂', truncated: false }],
      submission: null,
      reply_to: null,
      has_detail: false,
    };
    const first = overview(body);
    const next = overview({ ...body, content: [{ kind: 'text', text: '中🙂再见', truncated: false }] });
    expect(facts.apply(update(first))).toBeUndefined();
    expect(facts.apply(update(next))).toBe('item-content');
    expect(facts.items.get(first.id)).toBe(next);

    const live = {
      sessionId: 'session',
      range: {
        range_id: 'history',
        branch_id: 'branch',
        turn_ids: ['turn'],
        visible_cursor: null,
        visible_ends: [null],
        messages_complete: false,
        before: null,
        after: null,
      },
      ids: new Set<string>(),
      live: true,
    };
    facts.ranges.set('history', live);
    expect(facts.apply(update(next))).toBeUndefined();
    expect(live.ids.has(next.id)).toBe(true);
    expect(facts.apply(update(next))).toBe('item-content');
    for (const changed of [
      { ...next, position: 1 },
      { ...next, turn_id: 'different-turn' },
      { ...next, durability: 'confirmed' as const },
      overview({ ...body, content: [] }),
      overview({ ...body, source: { kind: 'user' } }),
    ]) {
      expect(facts.apply(update(changed))).toBeUndefined();
      facts.apply(update(next));
    }
  });

  it('only invalidates reasoning placement when its phase or location changes', () => {
    const facts = new Projection();
    const body = { kind: 'reasoning', text: 'first', elapsed_seconds: 0, finished: false } as const;
    expect(facts.apply(update(overview(body)))).toBeUndefined();
    expect(facts.apply(update(overview({ ...body, text: 'first second' })))).toBe('item-content');
    expect(facts.apply(update(overview({ ...body, finished: true })))).toBeUndefined();
  });

  it('keeps zero-second finished reasoning in the overview without downloading details', () => {
    const facts = new Projection();
    facts.apply(update(overview({ kind: 'reasoning', text: '思考🙂', elapsed_seconds: 0, finished: true })));
    expect(facts.items.get('item')?.body).toMatchObject({
      text: '思考🙂',
      elapsed_seconds: 0,
      finished: true,
    });
    expect(facts.details.size).toBe(0);
  });
  it('appends at a UTF-16 boundary while the overview confirms the same identity', () => {
    const facts = new Projection(),
      original = message();
    install(facts, original);
    expect(facts.apply(append(3, '再见👋'))).toBe('item-content');
    facts.apply(
      update(
        overview(
          {
            kind: 'message',
            source: { kind: 'assistant' },
            content: [{ kind: 'text', text: '中🙂再见👋', truncated: false }],
            submission: null,
            reply_to: null,
            has_detail: false,
          },
          'confirmed',
        ),
      ),
    );
    expect(facts.details.get('item')?.body).toMatchObject({ content: [{ text: '中🙂再见👋' }] });
    expect(facts.items.get('item')?.durability).toBe('confirmed');
    expect(original.body).toMatchObject({ content: [{ text: '中🙂' }] });
  });
  it('leaves a valid baseline intact and requests a reread on an incorrect offset', () => {
    const facts = new Projection(),
      invalid = vi.fn();
    facts.invalid = invalid;
    install(facts, message());
    facts.apply(append(2, 'wrong'));
    expect(invalid).toHaveBeenCalledWith('session', 'session', 'item');
    expect(facts.details.get('item')?.body).toMatchObject({ content: [{ text: '中🙂' }] });
  });
  it('preserves untouched item identity when another item changes', () => {
    const facts = new Projection(),
      first = overview({ kind: 'context', text: 'one' }, 'confirmed');
    facts.apply(update(first));
    facts.apply(update({ ...first, id: 'other', position: 1 }));
    expect(facts.items.get('item')).toBe(first);
  });
  it('finishes a tool with metadata without downloading its input or output', () => {
    const facts = new Projection();
    facts.apply(
      update(
        overview({
          kind: 'tool',
          name: 'bash',
          description: 'pwd',
          call_id: 'call',
          phase: 'finished',
          resource: null,
          waiting_for_agent: false,
        }),
      ),
    );
    expect(facts.items.get('item')?.body).toMatchObject({ kind: 'tool', phase: 'finished' });
    expect(facts.details.size).toBe(0);
  });
});
