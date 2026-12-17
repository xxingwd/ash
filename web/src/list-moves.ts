import { preserveSelection } from './reading';

/** Keep focus during both move paths in Solid’s keyed list reconciliation. */
export function preserveListMoves(host: HTMLElement) {
  // Keep the original implementation; every call below supplies its receiver explicitly.
  // oxlint-disable-next-line typescript/unbound-method
  const insert = host.insertBefore;
  // oxlint-disable-next-line typescript/unbound-method
  const replace = host.replaceChild;
  host.replaceChild = function <T extends Node>(node: Node, old: T): T {
    // A row moving down can be detached and reinserted later in the same render.
    const active = document.activeElement;
    const restore = active instanceof HTMLElement && old.contains(active);
    const removed = replace.call(this, node, old) as T;
    if (restore)
      queueMicrotask(() => {
        if (this.contains(active) && document.activeElement === document.body)
          active.focus({ preventScroll: true });
      });
    return removed;
  };
  host.insertBefore = function <T extends Node>(node: T, anchor: Node | null): T {
    if (!node.isConnected || !this.isConnected || node.nodeType === Node.DOCUMENT_FRAGMENT_NODE)
      return insert.call(this, node, anchor) as T;
    preserveSelection(this, () => {
      if (this.moveBefore) this.moveBefore(node, anchor);
      else {
        const active =
          document.activeElement instanceof HTMLElement && node.contains(document.activeElement)
            ? document.activeElement
            : null;
        insert.call(this, node, anchor);
        active?.focus({ preventScroll: true });
      }
    });
    return node;
  };
}
