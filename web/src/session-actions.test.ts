import 'fake-indexeddb/auto';
import { IDBFactory } from 'fake-indexeddb';
import { afterEach, beforeEach, expect, it, vi } from 'vite-plus/test';
import type { SessionMutationRpc } from './session-actions';

let actions: typeof import('./session-actions');
let recovery: typeof import('./recovery');
beforeEach(async () => {
  vi.resetModules();
  vi.stubGlobal('indexedDB', new IDBFactory());
  actions = await import('./session-actions');
  recovery = await import('./recovery');
});
afterEach(() => {
  vi.unstubAllGlobals();
});

it('reuses a durably recorded copy target after a lost reply and leaves the source draft intact', async () => {
  const source = 'source';
  const draft = { text: 'unsent source draft', mode: 'followup', attachments: [] } as const;
  await recovery.writeRecovery(await recovery.readRecovery('flatDraft', 'branch:source:branch'), {
    ...draft,
    attachments: [],
  });
  let fail = true;
  const call = vi.fn<SessionMutationRpc['call']>(async (_method, params) => {
    expect((await recovery.readRecovery('copy', source)).value).toEqual(params);
    if (fail) throw new Error('lost copy reply');
    return null;
  });
  await expect(actions.copySession({ call }, source, () => true)).rejects.toThrow('lost copy reply');
  const pending = (await recovery.readRecovery('copy', source)).value!;
  expect(pending.session_id).not.toBe(source);
  fail = false;
  await expect(actions.copySession({ call }, source, () => true)).resolves.toBe(pending.session_id);
  expect(call.mock.calls).toEqual([
    ['session/copy', pending],
    ['session/copy', pending],
  ]);
  expect((await recovery.readRecovery('copy', source)).value).toBeNull();
  expect((await recovery.readRecovery('flatDraft', 'branch:source:branch')).value).toEqual(draft);
  const next = await actions.copySession({ call }, source, () => true);
  expect(next).not.toBe(pending.session_id);
});

it('never sends a copy after the source view goes away during recovery storage', async () => {
  const call = vi.fn<SessionMutationRpc['call']>();
  const current = vi.fn().mockReturnValueOnce(true).mockReturnValue(false);
  await expect(actions.copySession({ call }, 'source', current)).resolves.toBeUndefined();
  expect(call).not.toHaveBeenCalled();
  expect((await recovery.readRecovery('copy', 'source')).value).toMatchObject({
    source_session_id: 'source',
  });
});

it('uses the detail revision and the explicit desired archive state on both writes', async () => {
  const call = vi.fn<SessionMutationRpc['call']>().mockResolvedValue(null);
  await actions.setSessionArchived({ call }, 'source', true, '17');
  await actions.setSessionArchived({ call }, 'source', false, '18');
  expect(call.mock.calls).toEqual([
    ['session/setArchived', { session_id: 'source', archived: true, expected_revision: '17' }],
    ['session/setArchived', { session_id: 'source', archived: false, expected_revision: '18' }],
  ]);
});

it('keeps only the selected draft in memory without discarding another branch’s saved input', async () => {
  const { draftCache } = await import('./session-draft');
  const drafts = draftCache();
  const old = drafts.open('branch:s:old', 's');
  await old.save({ text: 'old draft', attachments: [], mode: 'followup' });
  const other = drafts.open('branch:other:current', 'other');
  const next = drafts.open('branch:s:new', 's');
  expect(next).not.toBe(old);
  expect(drafts.open('branch:s:new', 's')).toBe(next);
  expect(drafts.open('branch:other:current', 'other')).toBe(other);
  expect(drafts.open('branch:s:old', 's')).not.toBe(old);
  expect((await recovery.readRecovery('flatDraft', 'branch:s:old')).value?.text).toBe('old draft');
});

it('preserves a fork identity across reload and restores the edit after a definite rejection', async () => {
  const { createDraft } = await import('./session-draft');
  const { RpcClient, RpcError } = await import('./rpc-client');
  const key = 'branch:s:before';
  const edit = { anchor_item_id: 'original', expected_head: '9007199254740993' };
  const draft = createDraft(key);
  await draft.save({ text: 'edited', attachments: [], mode: 'followup', edit });
  const rpc = new RpcClient();
  const call = vi
    .spyOn(rpc, 'call')
    .mockRejectedValueOnce(new RpcError('lost'))
    .mockRejectedValueOnce(new RpcError('changed', 'Conflict'));
  const target = { session: 's', branch: 'before' };
  await draft.submit(rpc, target, () => true);
  const waiting = (await recovery.readRecovery('flatDraft', key)).value!;
  expect(waiting.edit).toBeUndefined();
  expect(waiting.pending?.request).toMatchObject({ kind: 'fork', ...edit });
  const reloaded = createDraft(key);
  await vi.waitFor(() => expect(reloaded.ready()).toBe(true));
  await reloaded.submit(rpc, target, () => true);
  expect(call.mock.calls[0][0]).toBe('session/fork');
  expect(call.mock.calls[1]).toEqual(call.mock.calls[0]);
  expect(reloaded.input().edit).toEqual(edit);
  expect(reloaded.input().pending).toBeUndefined();
  expect(reloaded.input().text).toBe('edited');
});
