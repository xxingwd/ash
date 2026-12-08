import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import {
  botEnabled,
  botModel,
  botName,
  botRevision,
  createBot,
  loadBots,
  loadChannels,
  loadBotAccounts,
  saveBotAccount,
  removeBotAccount,
  mergeBotFacts,
  deliveryNeedsWarning,
  deliveryRetryable,
  uniqueNames,
  updateBot,
  upsertBot,
  type BotConfiguration,
  type BotConfigurationInput,
  type BotView,
  type BotAccount,
  type ChannelDelivery,
} from './bots-api';
import type { Project, Session } from './protocol';

const sessionBase: Omit<Session, 'revision'> = {
  id: 'bot-1',
  workspace_id: 'workspace-1',
  project_id: 'workspace-1',
  parent_id: null,
  root_id: 'bot-1',
  selected_branch_id: 'branch-1',
  name: 'root',
  title: 'Coordinator session',
  model: 'fixture/model',
  profile: 'bot',
  archived: false,
  origin: null,
  created_at: '2026-10-16T00:00:00Z',
  updated_at: '2026-10-16T00:00:00Z',
  active_turn_id: null,
  active_started_at: null,
  last_result: null,
  queued: 0,
  dispatch_enabled: true,
  bot_enabled: true,
  stopping: false,
  usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
  current_step: null,
  child_count: 0,
};
function wireSession(revision: number) {
  const { model, profile, ...fields } = sessionBase;
  return { ...fields, config: { model, profile }, revision };
}
const configInput: BotConfigurationInput = {
  name: 'Coordinator',
  model: 'fixture/model',
  allowed_projects: ['project-2'],
  enabled: true,
};
const configuration: BotConfiguration = {
  ...configInput,
  profile: {
    description: 'Coordinator',
    instructions: 'Coordinate work',
    tools: ['read'],
    skills: [],
    mcp_servers: [],
  },
};
const workspace: Project = {
  id: 'workspace-1',
  directory: '/fixture/bots/bot-1',
  name: 'Bot workspace',
  archived: false,
};
const bot: BotView = {
  session: {
    id: sessionBase.id,
    title: sessionBase.title,
    model: sessionBase.model,
    revision: '42',
    active_turn_id: null,
    stopping: false,
    current_step: null,
    bot_enabled: null,
  },
  configRevision: 42,
  threads: [],
  configuration,
  workspace,
};

const delivery: ChannelDelivery = {
  id: 'delivery-1',
  channel_id: 'channel-1',
  input_id: 'input-1',
  external_id: 'ext-1',
  conversation: 'c2c:user',
  text: 'reply',
  state: 'unknown',
  attempts: 1,
  receipt: null,
  error: 'timeout',
};

afterEach(() => vi.unstubAllGlobals());

function jsonResponse(value: unknown) {
  return new Response(JSON.stringify(value), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

describe('bot configuration', () => {
  it('normalizes the REST BotView without deriving top-level config fields', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(
        jsonResponse({
          bots: [
            {
              session: wireSession(42),
              configuration: { ...configuration, enabled: false },
              workspace,
            },
          ],
        }),
      ),
    );
    const result = await loadBots(new AbortController().signal);
    expect(result.bots[0].session.model).toBe('fixture/model');
    expect(fetch).toHaveBeenCalledWith(
      '/api/bots',
      expect.objectContaining({ signal: expect.any(AbortSignal) }),
    );
    expect(result.bots[0]).toEqual({
      session: bot.session,
      configRevision: 42,
      threads: [],
      configuration: { ...configuration, enabled: false },
      workspace,
    });
  });

  it('reads name and model from config and falls back to config before observing enabled state', () => {
    expect(botRevision(bot.configRevision)).toBe(42);
    expect(botModel(bot)).toBe('fixture/model');
    expect(botEnabled(bot)).toBe(true);
    expect(botName(bot)).toBe('Coordinator');
    expect(botName({ ...bot, configuration: { ...configuration, name: ' ' } })).toBe('Coordinator session');
    expect(
      botModel({
        ...bot,
        configuration: { ...configuration, model: null },
        session: { ...bot.session, model: 'other' },
      }),
    ).toBeNull();
  });

  it('merges RPC presentation facts without lending their revision or changing configuration', () => {
    const live: Session = {
      ...sessionBase,
      revision: '45',
      title: 'Remote title',
      model: 'fixture/new-model',
      bot_enabled: false,
    };
    const view = mergeBotFacts(bot, live)!;
    expect(view.session.title).toBe('Remote title');
    expect(view.session.model).toBe('fixture/new-model');
    expect(view.session.revision).toBe('45');
    expect(view.configuration).toBe(bot.configuration);
    expect(view.configuration.enabled).toBe(true);
    expect(botEnabled(view)).toBe(false);
    expect(botRevision(view.configRevision)).toBe(42);
    expect(mergeBotFacts(bot, { ...live, revision: '41' })).toBe(bot);
  });

  it('keeps the REST Bot when RPC facts are unavailable and ignores older facts', () => {
    expect(mergeBotFacts(bot, undefined)).toBe(bot);
    expect(mergeBotFacts(bot, { ...sessionBase, revision: '41' })).toBe(bot);
    expect(botEnabled(mergeBotFacts(bot, { ...sessionBase, revision: '41', bot_enabled: false }))).toBe(true);
    expect(botEnabled(mergeBotFacts(bot, { ...sessionBase, revision: '45', bot_enabled: null }))).toBe(true);
    const paused = { ...bot, configuration: { ...configuration, enabled: false } };
    expect(botEnabled(mergeBotFacts(paused, { ...sessionBase, revision: '42' }))).toBe(true);
  });

  it('upserts by stable session id and config revision', () => {
    const updated = { ...bot, session: { ...bot.session, title: 'Renamed' } };
    const newer = { ...bot, configRevision: 45, session: { ...bot.session, revision: '45', title: 'Newer' } };
    expect(upsertBot([bot], updated)).toEqual([updated]);
    expect(upsertBot([newer], bot)).toEqual([newer]);
    expect(upsertBot([], bot)).toEqual([bot]);
  });

  it('creates without writing a profile and reads the built-in profile', async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      jsonResponse({
        session: wireSession(1),
        configuration,
        workspace: { ...workspace, id: 'workspace-2' },
      }),
    );
    vi.stubGlobal('fetch', fetchMock);
    const created = await createBot('bot-2', configInput, new AbortController().signal);
    expect(created.configuration.profile).toEqual(configuration.profile);
    const [, init] = fetchMock.mock.calls[0];
    expect(init.method).toBe('POST');
    expect(JSON.parse(init.body)).toEqual({ id: 'bot-2', config: configInput });
    expect(JSON.parse(init.body)).not.toHaveProperty('project_id');
    expect(JSON.parse(init.body)).not.toHaveProperty('profile');
  });

  it('updates with config and expected_revision', async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      jsonResponse({
        session: wireSession(43),
        configuration,
        workspace,
      }),
    );
    vi.stubGlobal('fetch', fetchMock);
    const updated = await updateBot(bot, configInput, 42, new AbortController().signal);
    expect(updated.configuration.profile).toEqual(configuration.profile);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe('/api/bots/bot-1');
    expect(init.method).toBe('PUT');
    expect(JSON.parse(init.body)).toEqual({ expected_revision: 42, config: configInput });
    expect(JSON.parse(init.body)).not.toHaveProperty('revision');
  });

  it('deduplicates selected names', () => {
    expect(uniqueNames([' read ', 'send', 'read', ''])).toEqual(['read', 'send']);
  });
});

describe('channel accounts', () => {
  it('round-trips QQ accounts and returns only the saved credential flag', async () => {
    const account = {
      transport: { kind: 'qq', app_id: 'fixture' },
      credential_saved: true,
    } satisfies BotAccount;
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(Response.json(account))
      .mockResolvedValueOnce(Response.json({ accounts: [account] }))
      .mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(Response.json([]));
    vi.stubGlobal('fetch', fetchMock);
    const signal = new AbortController().signal;
    const update = {
      transport: account.transport,
      credential: 'fixture-secret',
    };
    expect(await saveBotAccount('bot-1', update, signal)).toEqual(account);
    expect(await loadBotAccounts('bot-1', signal)).toEqual({ accounts: [account] });
    await removeBotAccount('bot-1', 'qq:fixture', signal);
    expect(await loadChannels(signal)).toEqual([]);
    expect(fetchMock).toHaveBeenNthCalledWith(
      1,
      '/api/bots/bot-1/accounts',
      expect.objectContaining({ method: 'POST', body: JSON.stringify(update) }),
    );
    expect(fetchMock).toHaveBeenNthCalledWith(
      3,
      '/api/bots/bot-1/accounts/qq%3Afixture',
      expect.objectContaining({ method: 'DELETE' }),
    );
    expect(fetchMock).toHaveBeenNthCalledWith(4, '/api/channels', expect.objectContaining({ method: 'GET' }));
  });
});

describe('channel deliveries', () => {
  it('offers retry only for failed or unknown delivery states and warns on unknown', () => {
    expect(deliveryRetryable(delivery)).toBe(true);
    expect(deliveryNeedsWarning(delivery)).toBe(true);
    expect(deliveryRetryable({ ...delivery, state: 'sent' })).toBe(false);
    expect(deliveryNeedsWarning({ ...delivery, state: 'failed' })).toBe(false);
  });
});
