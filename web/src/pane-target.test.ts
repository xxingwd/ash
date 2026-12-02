import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import { sendReady, branchReady, cancellableTurn } from './pane-target';
import { rpc } from './rpc';
import { subscriptions } from './subscriptions';
import type { Session } from './protocol';
import type { SessionView } from './session-view';

const session = { id: 's', selected_branch_id: 'b', active_turn_id: 'turn', stopping: false } as Session;
const view = () =>
  ({
    sessionId: 's',
    disposed: false,
    pendingBranch: null,
    uncertain: null,
    inflight: { action: null, model: null, send: null },
    target: () => ({ kind: 'session', id: 's' }),
  }) as unknown as SessionView;
afterEach(() => vi.restoreAllMocks());
describe('send target readiness', () => {
  it('allows the cached exact target independently of observation refresh, preserving exact stop', () => {
    vi.spyOn(rpc, 'connected', 'get').mockReturnValue(true);
    vi.spyOn(subscriptions, 'isReady').mockReturnValue(false);
    const owner = view();
    expect(branchReady(owner, session)).toBe(true);
    expect(sendReady(owner, session)).toBe(true);
    expect(cancellableTurn(owner, session)).toBe('turn');
    expect(cancellableTurn(owner, { ...session, id: 'other' })).toBeNull();
  });
  it('blocks pending branch operations, mismatched identities and stale uncertain submissions', () => {
    vi.spyOn(rpc, 'connected', 'get').mockReturnValue(true);
    const owner = view();
    expect(sendReady(owner, { ...session, id: 'other' })).toBe(false);
    expect(sendReady({ ...owner, pendingBranch: {} } as SessionView, session)).toBe(false);
    expect(sendReady({ ...owner, uncertain: { session: 's', branch: 'old' } } as SessionView, session)).toBe(
      false,
    );
    expect(
      sendReady({ ...owner, uncertain: { session: 'other', branch: 'b' } } as SessionView, session),
    ).toBe(false);
    expect(sendReady({ ...owner, uncertain: { session: 's', branch: 'b' } } as SessionView, session)).toBe(
      true,
    );
  });
  it('allows only the holder to recheck the send after persisting its receipt identity', () => {
    vi.spyOn(rpc, 'connected', 'get').mockReturnValue(true);
    const owner = view();
    const ticket = {};
    owner.inflight.send = ticket;
    expect(sendReady(owner, session)).toBe(false);
    expect(sendReady(owner, session, {})).toBe(false);
    expect(sendReady(owner, session, ticket)).toBe(true);
    expect(branchReady(owner, session)).toBe(false);
  });
  it('requires a live connection and an exact selected branch', () => {
    vi.spyOn(rpc, 'connected', 'get').mockReturnValue(false);
    expect(sendReady(view(), session)).toBe(false);
    vi.spyOn(rpc, 'connected', 'get').mockReturnValue(true);
    expect(sendReady(view(), null)).toBe(false);
    expect(sendReady(view(), { ...session, selected_branch_id: '' })).toBe(false);
    expect(sendReady(view(), { ...session, stopping: true })).toBe(false);
  });
});
