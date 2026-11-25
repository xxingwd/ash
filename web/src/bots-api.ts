import { api } from './api';
import type { Project, Session } from './protocol';

export type BotProfile = {
  description: string;
  instructions: string;
  tools: string[];
  skills: string[];
  mcp_servers: string[];
};

export type BotConfigurationInput = {
  name: string;
  model: string | null;
  allowed_projects: string[];
  enabled: boolean;
};

export type BotConfiguration = BotConfigurationInput & { profile: BotProfile };

type BotSession = Pick<
  Session,
  'id' | 'title' | 'model' | 'revision' | 'active_turn_id' | 'stopping' | 'current_step' | 'bot_enabled'
>;
export type BotThread = {
  session_id: string;
  channel_id: string;
  name: string;
  last_received_at?: string | null;
};

type BotViewWire = {
  session: Omit<BotSession, 'model' | 'revision' | 'bot_enabled'> & {
    config: { model: string };
    revision: number;
  };
  configuration: BotConfiguration;
  workspace: Project;
  threads?: BotThread[];
};
export type BotView = {
  session: BotSession;
  configRevision: number;
  threads: BotThread[];
  configuration: BotConfiguration;
  workspace: Project;
};

export type BotsResponse = { bots: BotView[] };

function presentSession({
  id,
  title,
  model,
  revision,
  active_turn_id,
  stopping,
  current_step,
  bot_enabled,
}: BotSession): BotSession {
  return { id, title, model, revision, active_turn_id, stopping, current_step, bot_enabled };
}

function normalizeBot({ session, configuration, workspace, threads = [] }: BotViewWire): BotView {
  return {
    session: presentSession({
      ...session,
      model: session.config.model,
      revision: String(session.revision),
      bot_enabled: null,
    }),
    configRevision: session.revision,
    configuration,
    workspace,
    threads,
  };
}

export type AccountTransport =
  | { kind: 'feishu'; app_id: string }
  | { kind: 'qq'; app_id: string }
  | { kind: 'weixin'; bot_id: string };

export type ChannelConfiguration = {
  id: string;
  name: string;
  bot_id: string;
  transport: AccountTransport;
  conversation: string;
};

export type DeliveryState = 'pending' | 'sending' | 'sent' | 'failed' | 'unknown';

export type ChannelDelivery = {
  id: string;
  channel_id: string;
  input_id: string;
  external_id: string;
  conversation: string;
  text: string;
  state: DeliveryState;
  attempts: number;
  receipt: string | null;
  error: string | null;
};

export async function loadBots(signal: AbortSignal): Promise<BotsResponse> {
  const response = await api<{ bots: BotViewWire[] }>('/api/bots', { signal });
  return { bots: response.bots.map(normalizeBot) };
}

export async function loadBot(id: string, signal: AbortSignal) {
  return normalizeBot(await api<BotViewWire>(`/api/bots/${encodeURIComponent(id)}`, { signal }));
}

export async function loadBotForSession(sessionRootId: string, signal: AbortSignal) {
  return normalizeBot(
    await api<BotViewWire>(`/api/bot-sessions/${encodeURIComponent(sessionRootId)}/bot`, { signal }),
  );
}

export type BotAccount = { transport: AccountTransport; credential_saved: boolean };

export function accountIdentifier(transport: AccountTransport) {
  return transport.kind === 'weixin' ? transport.bot_id : transport.app_id;
}

export function accountKey(transport: AccountTransport) {
  return `${transport.kind}:${accountIdentifier(transport)}`;
}

function accountsPath(botId: string) {
  return `/api/bots/${encodeURIComponent(botId)}/accounts`;
}

export function loadBotAccounts(botId: string, signal: AbortSignal) {
  return api<{ accounts: BotAccount[] }>(accountsPath(botId), { signal });
}

export function saveBotAccount(
  botId: string,
  body: { transport: AccountTransport; credential?: string },
  signal: AbortSignal,
) {
  return api<BotAccount>(accountsPath(botId), { method: 'POST', body, signal });
}

export function removeBotAccount(botId: string, key: string, signal: AbortSignal) {
  return api<null>(`${accountsPath(botId)}/${encodeURIComponent(key)}`, { method: 'DELETE', signal });
}

export type WeixinLogin = { id: string; qr_url: string };
export type WeixinLoginStatus = {
  status: 'waiting' | 'scanned' | 'expired' | 'confirmed';
  account?: BotAccount;
};

function weixinLoginPath(botId: string) {
  return `/api/bots/${encodeURIComponent(botId)}/weixin-login`;
}

export function startWeixinLogin(botId: string, signal: AbortSignal) {
  return api<WeixinLogin>(weixinLoginPath(botId), { method: 'POST', signal });
}

export function loadWeixinLogin(botId: string, id: string, signal: AbortSignal) {
  return api<WeixinLoginStatus>(`${weixinLoginPath(botId)}/${encodeURIComponent(id)}`, { signal });
}

export function cancelWeixinLogin(botId: string, id: string, signal: AbortSignal) {
  return api<null>(`${weixinLoginPath(botId)}/${encodeURIComponent(id)}`, { method: 'DELETE', signal });
}

export async function createBot(id: string, config: BotConfigurationInput, signal: AbortSignal) {
  const response = await api<BotViewWire>('/api/bots', {
    method: 'POST',
    signal,
    body: { id, config },
  });
  return normalizeBot(response);
}

export async function updateBot(
  bot: BotView,
  config: BotConfigurationInput,
  revision: number,
  signal: AbortSignal,
) {
  const response = await api<BotViewWire>(`/api/bots/${encodeURIComponent(bot.session.id)}`, {
    method: 'PUT',
    signal,
    body: { expected_revision: revision, config },
  });
  return normalizeBot(response);
}

export async function setBotRunning(id: string, action: 'resume' | 'pause', signal: AbortSignal) {
  const response = await api<BotViewWire>(`/api/bots/${encodeURIComponent(id)}/${action}`, {
    method: 'POST',
    signal,
    body: {},
  });
  return normalizeBot(response);
}

export async function deleteBot(id: string, revision: number, signal: AbortSignal) {
  return api<null>(
    `/api/bots/${encodeURIComponent(id)}?expected_revision=${encodeURIComponent(String(revision))}`,
    { method: 'DELETE', signal },
  );
}

export async function loadChannels(signal: AbortSignal) {
  return api<ChannelConfiguration[]>('/api/channels', { signal });
}

export type DeliveryPage = { items: ChannelDelivery[]; next: string | null };
export async function loadDeliveries(botId: string, signal: AbortSignal, state = '', before?: string) {
  const query = new URLSearchParams();
  if (state) query.set('state', state);
  if (before) query.set('before', before);
  return api<DeliveryPage>(`/api/bots/${encodeURIComponent(botId)}/deliveries?${query}`, { signal });
}

export async function retryDelivery(delivery: ChannelDelivery, signal: AbortSignal) {
  return api<ChannelDelivery>(`/api/deliveries/${encodeURIComponent(delivery.id)}/retry`, {
    method: 'POST',
    signal,
    body: { allow_unknown: deliveryNeedsWarning(delivery) },
  });
}

export function botRevision(value: number | string) {
  const revision = Number(value);
  if (!Number.isSafeInteger(revision) || revision < 0) throw new Error('Bot 版本无效，请刷新后重试。');
  return revision;
}

export function botModel(bot: BotView) {
  return bot.configuration.model;
}

export function botEnabled(bot: BotView) {
  return bot.session.bot_enabled ?? bot.configuration.enabled;
}

export function botName(bot: BotView) {
  return bot.configuration.name.trim() || bot.session.title?.trim() || 'Bot';
}

/** Observations update presentation, not the configuration snapshot used for editing. */
export function mergeBotFacts(bot: BotView, live: Session | undefined): BotView {
  if (!live || BigInt(live.revision) < BigInt(bot.session.revision)) return bot;
  return { ...bot, session: presentSession(live) };
}

export function upsertBot(bots: readonly BotView[], bot: BotView) {
  return bots.some((current) => current.session.id === bot.session.id)
    ? bots.map((current) =>
        current.session.id === bot.session.id && bot.configRevision >= current.configRevision ? bot : current,
      )
    : [bot, ...bots];
}

export function uniqueNames(names: readonly string[]) {
  const seen = new Set<string>();
  return names.map((name) => name.trim()).filter((name) => name && !seen.has(name) && seen.add(name));
}

export const deliveryLabels: Record<DeliveryState, string> = {
  pending: '待发送',
  sending: '发送中',
  sent: '已发送',
  failed: '失败',
  unknown: '结果未知',
};

export function deliveryRetryable(delivery: ChannelDelivery) {
  return delivery.state === 'failed' || delivery.state === 'unknown';
}

export function deliveryNeedsWarning(delivery: ChannelDelivery) {
  return delivery.state === 'unknown';
}
