import { api } from './api';
import type { SessionSummary, SessionState } from './session-wire';
import type { Project } from './protocol';

export type BotSettings = {
  name: string;
  model: string | null;
  allowed_projects: string[];
  enabled: boolean;
};
export type BotView = {
  session: SessionSummary;
  revision: string;
  configuration: BotSettings;
  workspace: Project;
  dispatch_enabled: boolean;
};

const path = (id: string) => `/api/bots/${encodeURIComponent(id)}`;

export type BotSessionFact = Pick<SessionState, 'session' | 'revision'>;

/** The selected watch owns runtime presentation, not the editable configuration revision. */
export function presentBot(bot: BotView, live: BotSessionFact | undefined): BotView {
  return live?.session.id === bot.session.id && BigInt(live.revision) >= BigInt(bot.revision)
    ? { ...bot, session: live.session }
    : bot;
}

export function readBot(id: string, signal?: AbortSignal) {
  return api<BotView>(path(id), { signal });
}

export function listBots(signal?: AbortSignal) {
  return api<{ bots: BotView[] }>('/api/bots', { signal });
}

export function createBot(id: string, config: BotSettings, signal?: AbortSignal) {
  return api<BotView>('/api/bots', { method: 'POST', body: { id, config }, signal });
}

export function updateBot(id: string, config: BotSettings, revision: string, signal?: AbortSignal) {
  const expected_revision = Number(revision);
  if (
    !Number.isSafeInteger(expected_revision) ||
    expected_revision < 0 ||
    String(expected_revision) !== revision
  )
    throw new Error('无法安全提交 Bot 版本，请重新读取。');
  return api<BotView>(path(id), { method: 'PUT', body: { config, expected_revision }, signal });
}

export function deleteBot(id: string, revision: string, signal?: AbortSignal) {
  const query = new URLSearchParams({ expected_revision: revision });
  return api<null>(`${path(id)}?${query}`, { method: 'DELETE', signal });
}

export function setBotEnabled(id: string, enabled: boolean, signal?: AbortSignal) {
  return api<BotView>(`${path(id)}/${enabled ? 'resume' : 'pause'}`, { method: 'POST', signal });
}
