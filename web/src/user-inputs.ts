import type { Message } from './protocol';
import { rpc, RpcError } from './rpc';
import { facts, messages } from './store';

type Request = { promise: Promise<void>; resolve: () => void; reject: (error: unknown) => void };
const pending = new Map<string, Map<string, Request>>();
const inflight = new Map<string, Request>();

async function read(session: string, ids: string[]): Promise<void> {
  try {
    const result = await rpc.call<Message[]>('session/inputs', { session_id: session, input_ids: ids });
    for (const message of result) facts.put(message);
    messages.publish();
    requestAnimationFrame(() => facts.trim());
  } catch (error) {
    if (error instanceof RpcError && error.kind === 'PayloadTooLarge' && ids.length > 1) {
      const middle = Math.ceil(ids.length / 2);
      await read(session, ids.slice(0, middle));
      await read(session, ids.slice(middle));
    } else throw error;
  }
}

/** Coalesce visible receipt inputs by session; readers retain the resulting shared facts. */
export function readUserInputs(session: string, ids: readonly string[]): Promise<void> {
  const requests = ids
    .filter((id) => {
      const message = facts.messages.get(id);
      return (
        !message ||
        message.overview.outside.some((partId) => !message.parts.some((part) => part.id === partId))
      );
    })
    .map((id) => {
      const key = JSON.stringify([session, id]);
      const existing = inflight.get(key);
      if (existing) return existing.promise;
      let batch = pending.get(session);
      if (!batch) {
        pending.set(session, (batch = new Map()));
        queueMicrotask(() => {
          const current = pending.get(session);
          if (!current) return;
          pending.delete(session);
          const entries = [...current];
          for (let i = 0; i < entries.length; i += 32) {
            const chunk = entries.slice(i, i + 32);
            void read(
              session,
              chunk.map(([id]) => id),
            )
              .then(
                () => chunk.forEach(([, request]) => request.resolve()),
                (error) => chunk.forEach(([, request]) => request.reject(error)),
              )
              .finally(() => chunk.forEach(([id]) => inflight.delete(JSON.stringify([session, id]))));
          }
        });
      }
      let resolve!: () => void, reject!: (error: unknown) => void;
      const promise = new Promise<void>((yes, no) => {
        resolve = yes;
        reject = no;
      });
      const request = { promise, resolve, reject };
      batch.set(id, request);
      inflight.set(key, request);
      return promise;
    });
  return Promise.all(requests).then(() => undefined);
}
