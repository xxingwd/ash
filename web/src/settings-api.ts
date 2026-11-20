import { createSignal, onCleanup } from 'solid-js';
import { api, errorDetails } from './api';

import type { ProviderDefinition } from './settings-config';
export * from './settings-config';

export function useSettingsRequest() {
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal('');
  const [message, setMessage] = createSignal('');
  let active: AbortController | undefined;
  onCleanup(() => active?.abort());
  async function run<T>(operation: (signal: AbortSignal) => Promise<T>): Promise<T | undefined> {
    if (busy()) return;
    const request = new AbortController();
    active = request;
    setBusy(true);
    setError('');
    setMessage('');
    try {
      const result = await operation(request.signal);
      request.signal.throwIfAborted();
      return result;
    } catch (cause) {
      if (!request.signal.aborted) setError(errorDetails(cause).message);
    } finally {
      if (active === request) {
        active = undefined;
        setBusy(false);
      }
    }
  }
  return { busy, error, message, setError, setMessage, run };
}

export async function loadProviders(signal: AbortSignal) {
  return api<Record<string, ProviderDefinition>>('/api/settings/models', { signal });
}

export type BuiltinProfile = {
  name: string;
  description: string;
  instructions: string;
  tools: string[] | null;
  skills?: string[];
  mcp_servers?: string[];
};

export async function loadBuiltinProfiles(signal: AbortSignal) {
  return api<{ profiles: BuiltinProfile[] }>('/api/profiles', { signal });
}
