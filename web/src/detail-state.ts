import { createSignal } from 'solid-js';
import type { PreviewTarget } from './inspector';

export function createResourceView(line?: number) {
  return {
    line: createSignal(line),
    reading: createSignal(true),
    split: createSignal(false),
    scroll: { top: 0 },
    ready: createSignal(false),
  };
}
export type ResourceView = ReturnType<typeof createResourceView>;

/** Selection and retained content belong to a panel instance. */
export function createDetails() {
  const [entries, setEntries] = createSignal<PreviewTarget[]>([]);
  const selected = () => entries().at(-1);
  const views = new Map<PreviewTarget, ResourceView>();
  const view = (target: PreviewTarget) => {
    let created = views.get(target);
    if (!created) {
      created = createResourceView(target.kind === 'file' ? target.line : undefined);
      // A page has no resource fetch, so it can replace the current detail immediately.
      if (target.kind === 'url') created.ready[1](true);
      views.set(target, created);
    }
    return created;
  };
  const select = (target: PreviewTarget) => {
    const key = (value: PreviewTarget) =>
      value.kind === 'url'
        ? value.url
        : value.kind === 'edit'
          ? JSON.stringify([value.kind, value.path, value.edits])
          : value.kind === 'commit'
            ? JSON.stringify([value.kind, value.hash])
            : JSON.stringify([value.kind, value.path, 'staged' in value ? value.staged : null]);
    const existing = entries().find((entry) => key(entry) === key(target));
    const entry = existing ?? target;
    if (existing?.kind === 'file' && target.kind === 'file') {
      // Keep the resource owner stable while publishing the new line to its mounted viewer.
      existing.line = target.line;
      view(existing).line[1](target.line);
    }
    // Only completed details are worth retaining. Removing an obsolete pending entry
    // unmounts its resource owner, whose cleanup aborts the outstanding request.
    // Repeated selection of the same entry keeps that pending owner untouched.
    const next = [
      ...entries().filter((item) => item !== existing && views.get(item)?.ready[0]()),
      entry,
    ].slice(-4);
    // A retained viewer keeps its DOM and scroll, but reopening a file starts in reading mode.
    if (selected() !== entry && entry.kind === 'file') views.get(entry)?.reading[1](true);
    for (const target of views.keys()) if (!next.includes(target)) views.delete(target);
    setEntries(next);
  };
  const path = () => {
    const target = selected();
    return target && 'path' in target ? target.path : undefined;
  };
  const hash = () => {
    const target = selected();
    return target?.kind === 'commit' ? target.hash : undefined;
  };
  const clear = () => {
    views.clear();
    setEntries([]);
  };
  return { entries, selected, select, path, hash, view, clear };
}
