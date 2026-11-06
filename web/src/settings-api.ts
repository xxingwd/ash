import { createSignal, onCleanup } from 'solid-js';
import { api, errorDetails } from './api';

export type Protocol = 'openai' | 'openai-responses' | 'anthropic';
export const protocols: { id: Protocol; label: string }[] = [
  { id: 'openai', label: 'OpenAI Chat Completions' },
  { id: 'openai-responses', label: 'OpenAI Responses' },
  { id: 'anthropic', label: 'Anthropic Messages' },
];
export type ModelDefinition = {
  protocol: Protocol;
  endpoint: string | null;
  name: string | null;
  context_window: number | null;
  options: Record<string, unknown>;
  optionsText?: string;
};
export type ProviderDefinition = {
  base_url: string | null;
  api_key?: string | null;
  has_api_key: boolean;
  models: Record<string, ModelDefinition>;
};
export type McpServer = {
  name: string;
  command: string;
  args: string[];
  env: Record<string, string> | null;
  enabled: boolean;
};
export type ExtensionConfiguration = { mcp_servers: McpServer[]; disabled_skills: string[] };
export type Skill = { name: string; description: string };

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

export function readModelOptions(value: string): Record<string, unknown> {
  const options: unknown = JSON.parse(value || '{}');
  if (!options || typeof options !== 'object' || Array.isArray(options))
    throw new Error('模型参数需要是 JSON 对象。');
  return options as Record<string, unknown>;
}

export async function loadProviders(signal: AbortSignal) {
  return api<Record<string, ProviderDefinition>>('/api/settings/models', { signal });
}
