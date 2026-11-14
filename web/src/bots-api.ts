import { api } from './api';
import type { Session } from './protocol';

/** The REST endpoint returns the app SessionView, not the flattened RPC Session. */
export type BotViewWire = {
  session: Omit<Session, 'model' | 'profile' | 'revision'> & {
    revision: number;
    config: BotSessionConfig;
  };
  enabled: boolean;
  model_override: string | null;
};

/** Config and revision remain the same REST snapshot, even when display facts advance. */
export type BotView = Session & {
  enabled: boolean;
  model_override: string | null;
  config: BotSessionConfig;
};

export type BotSessionConfig = {
  profile: ProfileValue;
  model: string;
};

/**
 * A Profile value is owned by the Bot's Session. Unknown keys are preserved so a
 * newer host can keep strict or selection markers while this client edits known fields.
 */
export type ProfileValue = {
  name: string;
  description: string;
  instructions: string;
  tools?: string[] | null;
  skills?: string[] | null;
  mcp_servers?: string[] | null;
  [key: string]: unknown;
};

export type BotConfiguration = {
  name: string;
  profile: ProfileValue;
  model: string | null;
  enabled: boolean;
};

export type BotsResponse = { bots: BotView[]; profiles: ProfileValue[] };

function normalizeBot(raw: BotViewWire): BotView {
  const config = raw.session.config;
  return {
    ...raw.session,
    revision: String(raw.session.revision),
    model: config.model,
    profile: config.profile.name,
    bot_enabled: raw.enabled,
    enabled: raw.enabled,
    model_override: raw.model_override,
    config,
  };
}

export type ChannelTransport =
  | { kind: 'local' }
  | {
      kind: 'feishu';
      app_id: string;
      app_secret_env: string;
      verification_token_env: string;
      bot_open_id: string;
    }
  | { kind: 'qq'; app_id: string; app_secret_env: string }
  | { kind: 'weixin'; bot_token_env: string; bot_id: string };

export type ChannelConfiguration = {
  id: string;
  name: string;
  bot_id: string;
  transport: ChannelTransport;
  conversation: string;
  allowed_senders: string[];
  enabled: boolean;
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

export type SkillEntry = { name: string; description: string };
export type McpEntry = { name: string; enabled: boolean };
export type BotResources = { skills: SkillEntry[]; mcp_servers: McpEntry[]; tools: string[] };

export async function loadBots(signal: AbortSignal): Promise<BotsResponse> {
  const response = await api<{ bots: BotViewWire[]; profiles: ProfileValue[] }>('/api/bots', {
    signal,
  });
  botProfileTemplate(response.profiles);
  return { bots: response.bots.map(normalizeBot), profiles: response.profiles };
}

export async function loadBot(id: string, signal: AbortSignal) {
  return normalizeBot(await api<BotViewWire>(`/api/bots/${encodeURIComponent(id)}`, { signal }));
}

export async function createBot(
  projectId: string,
  id: string,
  config: BotConfiguration,
  signal: AbortSignal,
) {
  const response = await api<BotViewWire>('/api/bots', {
    method: 'POST',
    signal,
    body: { id, project_id: projectId, config },
  });
  return normalizeBot(response);
}

export async function updateBot(
  bot: BotView,
  config: BotConfiguration,
  revision: number,
  signal: AbortSignal,
) {
  const response = await api<BotViewWire>(`/api/bots/${encodeURIComponent(bot.id)}`, {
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

export async function saveChannel(config: ChannelConfiguration, signal: AbortSignal) {
  await api<null>(`/api/channels/${encodeURIComponent(config.id)}`, {
    method: 'PUT',
    signal,
    body: config,
  });
  return config;
}

export async function deleteChannel(id: string, signal: AbortSignal) {
  return api<null>(`/api/channels/${encodeURIComponent(id)}`, { method: 'DELETE', signal });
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

export async function loadBotResources(projectId: string, signal: AbortSignal) {
  return api<BotResources>(`/api/bots/resources?project_id=${encodeURIComponent(projectId)}`, { signal });
}

export function botRevision(bot: BotView) {
  const revision = Number(bot.revision);
  if (!Number.isSafeInteger(revision) || revision < 0) throw new Error('Bot 版本无效，请刷新后重试。');
  return revision;
}

export function botModel(bot: BotView) {
  return bot.model_override;
}

export function botProfile(bot: BotView) {
  return bot.config.profile;
}

export function botProfileTemplate(profiles: readonly ProfileValue[]) {
  const profile = profiles.find((profile) => profile.name === 'bot');
  if (!profile) throw new Error('服务器未提供内置 bot Profile，请修复服务端后重新加载。');
  return profile;
}

export function botName(bot: BotView) {
  return bot.title?.trim() || bot.config.profile.name || bot.name || 'Bot';
}

/** RPC owns membership; newer facts update presentation without advancing the config revision. */
export function mergeBotFacts(bot: BotView, live: Session | undefined): BotView | null {
  if (!live || live.bot_enabled === null) return null;
  if (BigInt(live.revision) < BigInt(bot.revision)) return bot;
  return {
    ...bot,
    ...live,
    revision: bot.revision,
    enabled: live.bot_enabled ?? bot.enabled,
  };
}

export function upsertBot(bots: readonly BotView[], bot: BotView) {
  return bots.some((current) => current.id === bot.id)
    ? bots.map((current) =>
        current.id === bot.id && BigInt(bot.revision) >= BigInt(current.revision) ? bot : current,
      )
    : [bot, ...bots];
}

export type ProfileDraft = {
  source: ProfileValue;
  name: string;
  description: string;
  instructions: string;
  inheritTools: boolean;
  tools: string[];
  inheritSkills: boolean;
  skills: string[];
  inheritMcp: boolean;
  mcpServers: string[];
};

export function profileDraft(profile: ProfileValue): ProfileDraft {
  return {
    source: profile,
    name: profile.name,
    description: profile.description,
    instructions: profile.instructions,
    inheritTools: profile.tools == null,
    tools: [...(profile.tools ?? [])],
    inheritSkills: profile.skills == null,
    skills: [...(profile.skills ?? [])],
    inheritMcp: profile.mcp_servers == null,
    mcpServers: [...(profile.mcp_servers ?? [])],
  };
}

function uniqueNames(names: readonly string[]) {
  const seen = new Set<string>();
  return names.map((name) => name.trim()).filter((name) => name && !seen.has(name) && seen.add(name));
}

export function profileValue(draft: ProfileDraft): ProfileValue {
  const name = draft.name.trim();
  if (!/^[a-z0-9_-]+$/.test(name)) throw new Error('Profile 名称只能包含小写字母、数字、- 和 _。');
  if (!draft.description.trim()) throw new Error('Profile 描述不能为空。');
  if (!draft.instructions.trim()) throw new Error('Profile 指令不能为空。');
  const value: ProfileValue = {
    ...draft.source,
    name,
    description: draft.description.trim(),
    instructions: draft.instructions,
    tools: draft.inheritTools ? null : uniqueNames(draft.tools),
  };
  if (draft.inheritSkills) delete value.skills;
  else value.skills = uniqueNames(draft.skills);
  if (draft.inheritMcp) delete value.mcp_servers;
  else value.mcp_servers = uniqueNames(draft.mcpServers);
  return value;
}

export type ChannelKind = ChannelTransport['kind'];

export type ChannelDraft = {
  id: string;
  name: string;
  botId: string;
  kind: ChannelKind;
  conversation: string;
  allowedSenders: string;
  enabled: boolean;
  appId: string;
  appSecretEnv: string;
  verificationTokenEnv: string;
  botOpenId: string;
  botTokenEnv: string;
  botIdValue: string;
};

export function channelDraft(
  channel?: ChannelConfiguration,
  newId: () => string = () => crypto.randomUUID(),
): ChannelDraft {
  const feishu = channel?.transport.kind === 'feishu' ? channel.transport : null;
  const qq = channel?.transport.kind === 'qq' ? channel.transport : null;
  const weixin = channel?.transport.kind === 'weixin' ? channel.transport : null;
  return {
    id: channel?.id ?? newId(),
    name: channel?.name ?? '',
    botId: channel?.bot_id ?? '',
    kind: channel?.transport.kind ?? 'local',
    conversation: channel?.conversation ?? '',
    allowedSenders: channel?.allowed_senders.join('\n') ?? '',
    enabled: channel?.enabled ?? true,
    appId: feishu?.app_id ?? qq?.app_id ?? '',
    appSecretEnv: feishu?.app_secret_env ?? qq?.app_secret_env ?? '',
    verificationTokenEnv: feishu?.verification_token_env ?? '',
    botOpenId: feishu?.bot_open_id ?? '',
    botTokenEnv: weixin?.bot_token_env ?? '',
    botIdValue: weixin?.bot_id ?? '',
  };
}

export function allowedSenders(value: string) {
  return uniqueNames(value.split(/[\n,]/));
}

export function channelValue(draft: ChannelDraft): ChannelConfiguration {
  const id = draft.id.trim();
  const name = draft.name.trim();
  const conversation = draft.conversation.trim();
  const senders = allowedSenders(draft.allowedSenders);
  if (!id) throw new Error('频道 ID 不能为空。');
  if (!name) throw new Error('频道名称不能为空。');
  if (!draft.botId) throw new Error('请选择 Bot。');
  if (!conversation) throw new Error('必须填写唯一的会话标识。');
  if (!senders.length) throw new Error('必须至少允许一个发送者。');
  if (draft.kind === 'qq' && !/^(c2c|group):\S+$/.test(conversation))
    throw new Error('QQ 会话必须写成 c2c:OPENID 或 group:OPENID。');
  const transport: ChannelTransport = (() => {
    switch (draft.kind) {
      case 'local':
        return { kind: 'local' };
      case 'feishu':
        return {
          kind: 'feishu',
          app_id: required(draft.appId, '飞书 App ID'),
          app_secret_env: required(draft.appSecretEnv, 'App Secret 环境变量'),
          verification_token_env: required(draft.verificationTokenEnv, 'Verification Token 环境变量'),
          bot_open_id: required(draft.botOpenId, 'Bot open_id'),
        };
      case 'qq':
        return {
          kind: 'qq',
          app_id: required(draft.appId, 'QQ App ID'),
          app_secret_env: required(draft.appSecretEnv, 'QQ App Secret 环境变量'),
        };
      case 'weixin':
        return {
          kind: 'weixin',
          bot_token_env: required(draft.botTokenEnv, '微信 Bot Token 环境变量'),
          bot_id: required(draft.botIdValue, '微信 Bot ID'),
        };
    }
  })();
  return {
    id,
    name,
    bot_id: draft.botId,
    transport,
    conversation,
    allowed_senders: senders,
    enabled: draft.enabled,
  };
}

function required(value: string, label: string) {
  const trimmed = value.trim();
  if (!trimmed) throw new Error(`${label}不能为空。`);
  return trimmed;
}

export function channelCallback(id: string) {
  return `/channels/feishu/${encodeURIComponent(id)}`;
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
