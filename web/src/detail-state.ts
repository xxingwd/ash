import { createSignal } from 'solid-js';
import type { PreviewTarget } from './inspector';

export function createResourceView() {
  return { reading: createSignal(true), split: createSignal(false), scroll: { top: 0 } };
}
export type ResourceView = ReturnType<typeof createResourceView>;

/** Selection and retained content belong to a panel instance. */
export function createDetails() {
  const [entries, setEntries] = createSignal<PreviewTarget[]>([]);
  const selected = () => entries().at(-1);
  const views = new Map<PreviewTarget, ResourceView>();
  const view = (target: PreviewTarget) => {
    if (!views.has(target)) views.set(target, createResourceView());
    return views.get(target)!;
  };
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
    const next = [...entries().filter((item) => item !== existing), entry].slice(-4);
    if (existing && entry !== existing && views.has(existing)) views.set(entry, views.get(existing)!);
    for (const target of views.keys()) if (!next.includes(target)) views.delete(target);
    setEntries(next);
  };
  const path = () => {
    const target = selected();
    return target && 'path' in target ? target.path : undefined;
  };
  return { entries, selected, select, path, view };
}
