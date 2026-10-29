import { createResource, onCleanup } from 'solid-js';
import type { Accessor } from 'solid-js';

// Abort obsolete requests at this IO boundary; views only describe their current resource.
export function createAbortableResource<S, T>(
  source: Accessor<S | false | undefined>,
  fetcher: (source: S, signal: AbortSignal) => Promise<T>,
) {
  let controller: AbortController | undefined;
  onCleanup(() => controller?.abort());
  const [resource, actions] = createResource(source, (value) => {
    controller?.abort();
    controller = new AbortController();
    return fetcher(value, controller.signal);
  });
  // Reading a resource suspends its Suspense boundary and throws after a failed
  // refresh; views keep the last loaded value until a newer response arrives.
  const lastValue = () => (resource.error ? undefined : resource.latest);
  return [resource, { ...actions, lastValue }] as const;
}
