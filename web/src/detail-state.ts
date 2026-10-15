import { createSignal } from 'solid-js';
import type { PreviewTarget } from './inspector';

/** Selection and retained content belong to a panel instance. */
export function createDetails(initial?: PreviewTarget) {
  const [entries, setEntries] = createSignal<PreviewTarget[]>(initial ? [initial] : []);
  const [selected, setSelected] = createSignal<PreviewTarget | undefined>(initial);
  const select = (target: PreviewTarget) => {
    const key = (value: PreviewTarget) =>
      value.kind === 'url'
        ? value.url
        : value.kind === 'edit'
          ? JSON.stringify([value.kind, value.path, value.edits])
          : JSON.stringify([value.kind, value.path, 'staged' in value ? value.staged : null]);
    const existing = entries().find((entry) => key(entry) === key(target));
    const entry =
      existing?.kind === 'file' && target.kind === 'file' && existing.line !== target.line
        ? target
        : (existing ?? target);
    setEntries((previous) => [...previous.filter((item) => item !== existing), entry].slice(-4));
    setSelected(entry);
  };
  const path = () => {
    const target = selected();
    return target && 'path' in target ? target.path : undefined;
  };
  return { entries, selected, select, path };
}
