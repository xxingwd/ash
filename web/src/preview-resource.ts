import { createMemo, createSignal, type Accessor } from 'solid-js';
import { createDelayedLoading } from './delayed-loading';
import { createAbortableResource } from './resource';
import { previewTargetKey, type PreviewTarget } from './resource-target';

type ReadablePreview = Exclude<PreviewTarget, { kind: 'url' }>;

/** Keep the last successful result for this target without suspending the mounted viewer. */
export function createPreviewResource<S extends ReadablePreview, T>(
  source: Accessor<S>,
  read: (target: S, signal: AbortSignal) => Promise<T>,
) {
  const target = createMemo(
    () => {
      const target = source();
      return { target, key: previewTargetKey(target) };
    },
    undefined,
    { equals: (previous, next) => previous.key === next.key },
  );
  const [saved, setSaved] = createSignal<{ key: string; value: T }>();
  const [result, { refetch }] = createAbortableResource(target, async ({ target, key }, signal) => {
    const value = await read(target, signal);
    if (!signal.aborted) setSaved({ key, value });
    return value;
  });
  const value = () => {
    const current = saved();
    return current?.key === target().key ? current.value : undefined;
  };
  const pending = () => result.loading;
  const error = () => (pending() ? undefined : result.error);
  const initialLoading = createDelayedLoading(() => pending() && value() === undefined);
  return { value, error, pending, initialLoading, refetch };
}
