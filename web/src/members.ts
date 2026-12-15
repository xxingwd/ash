import type { SessionSummary } from './session-wire';
import { creationOrder } from './session-order';

export type MemberTreeData = {
  byId: ReadonlyMap<string, SessionSummary>;
  children: ReadonlyMap<string, readonly string[]>;
  roots: readonly string[];
};

export function memberTree(self: SessionSummary, members: readonly SessionSummary[]): MemberTreeData {
  const byId = new Map(
    members.filter((member) => member.root_id === self.root_id).map((member) => [member.id, member]),
  );
  byId.set(self.id, self);
  const ordered = [...byId.values()].sort(creationOrder);
  const children = new Map<string, string[]>();
  const roots: string[] = [];
  for (const member of ordered) {
    const parent = member.parent_id;
    if (parent === null || !byId.has(parent)) roots.push(member.id);
    else {
      const siblings = children.get(parent);
      if (siblings) siblings.push(member.id);
      else children.set(parent, [member.id]);
    }
  }
  return { byId, children, roots };
}
