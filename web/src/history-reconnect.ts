import type { Projection } from './state';
import type { Subscriptions } from './subscriptions';

type HistoryRecovery = {
  facts: Pick<
    Projection,
    | 'offlineHistories'
    | 'historyRecovery'
    | 'historyRecovering'
    | 'sessions'
    | 'finishHistoryRecovery'
    | 'trim'
  >;
  subscriptions: Pick<Subscriptions, 'identity' | 'history'>;
  active: () => boolean;
  report: (error: unknown) => void;
  publish: (sessionId: string) => void;
};

// At most the normal retained-history budget. Do not join an unproven old prefix
// to the latest snapshot when the intervening history cannot be read.
export async function restoreHistory(
  { facts, subscriptions, active, report, publish }: HistoryRecovery,
  sessionIds: Iterable<string> = facts.offlineHistories(),
) {
  // Capture all identities before the first await; a stopped pass must not adopt
  // a later connection when it moves on to another session.
  const sessions = Array.from(sessionIds, (sessionId) => ({
    sessionId,
    identity: subscriptions.identity(sessionId),
  }));
  for (const { sessionId, identity } of sessions) {
    if (!active()) return;
    if (!identity || subscriptions.identity(sessionId) !== identity) continue;
    const plan = facts.historyRecovery(sessionId);
    if (!plan) continue;
    const current = () =>
      active() &&
      subscriptions.identity(sessionId) === identity &&
      facts.historyRecovering(sessionId) &&
      facts.sessions.get(sessionId)?.selected_branch_id === plan.branchId;
    let before = plan.before;
    let covered = plan.covered;
    try {
      for (let page = 0; !covered && before && current() && page < 12; page++) {
        const response = await subscriptions.history(
          sessionId,
          plan.branchId,
          { kind: 'before', turn_id: before },
          20,
        );
        if (!current()) break;
        covered = response.page.range.turn_ids.includes(plan.oldest);
        before = response.page.range.before;
      }
      if (current() && !covered) report(new Error('无法接续原阅读范围，已定位到本次重新读取的历史。'));
    } catch (error) {
      if (current()) report(error);
    } finally {
      if (current()) {
        facts.finishHistoryRecovery(sessionId);
        facts.trim();
        publish(sessionId);
      }
    }
  }
}
