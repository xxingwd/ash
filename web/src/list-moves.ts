import { preserveSelection } from './reading';

/** Solid reconciles keyed lists with insertBefore; retained nodes can move atomically. */
export function preserveListMoves(host: HTMLElement) {
  // Keep the original implementation; every call below supplies its receiver explicitly.
  // oxlint-disable-next-line typescript/unbound-method
  const insert = host.insertBefore;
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
