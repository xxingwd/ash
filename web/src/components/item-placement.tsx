import { children, createEffect } from 'solid-js';
import { preserveSelection } from '../reading';
import styles from './item-placement.module.css';

export type ItemNodes = Map<string, ReturnType<typeof children>>;

export function itemElements(content: ReturnType<typeof children> | undefined): HTMLElement[] {
  return content ? content.toArray().filter((node): node is HTMLElement => node instanceof HTMLElement) : [];
}

/** Move stable content between connected hosts before retiring obsolete wrappers. */
export function placeItems(parent: HTMLElement, nodes: Node[], keepOthers = false) {
  const retained = new Set(nodes);
  let cursor = parent.firstChild;
  for (const node of nodes) {
    while (cursor && !retained.has(cursor)) cursor = cursor.nextSibling;
    if (cursor === node) {
      cursor = node.nextSibling;
      continue;
    }
    if (node.isConnected && parent.isConnected && 'moveBefore' in parent) parent.moveBefore(node, cursor);
    else parent.insertBefore(node, cursor);
  }
  if (!keepOthers) for (const node of Array.from(parent.childNodes)) if (!retained.has(node)) node.remove();
}

export function ItemPlacement(props: {
  ids: readonly string[];
  nodes: ItemNodes;
  active?: boolean;
  staging?: boolean;
}) {
  let host!: HTMLDivElement;
  createEffect(() => {
    if (props.active === false) return;
    preserveSelection(host.closest('.conversation-entry') ?? host, () =>
      placeItems(
        host,
        props.ids.flatMap((id) => itemElements(props.nodes.get(id))),
        props.staging,
      ),
    );
  });
  return <div class={styles.host} ref={host} />;
}
