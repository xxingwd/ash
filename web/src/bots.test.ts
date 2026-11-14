import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import {
  botModel,
  botName,
  botProfile,
  botProfileTemplate,
  botRevision,
  mergeBotFacts,
  channelDraft,
  channelValue,
  deliveryNeedsWarning,
  deliveryRetryable,
  loadBots,
  profileDraft,
  profileValue,
  upsertBot,
  type BotView,
  type ChannelConfiguration,
  type ChannelDelivery,
  type ProfileValue,
} from './bots-api';
import { canRegenerateInputOrigin, isUserInputOrigin, sourceSessionId } from './message-parts';

const baseProfile: ProfileValue = {
  name: 'bot',
  description: 'coordinate',
  instructions: 'delegate',
  tools: ['read', 'send_message'],
  skills: [],
  mcp_servers: [],
  strict_tools: { marker: 'keep-me' },
};

const bot = {
  id: 'bot-1',
  project_id: 'project-1',
  parent_id: null,
  root_id: 'bot-1',
  selected_branch_id: 'branch-1',
  name: 'root',
  title: 'Coordinator',
  model: 'fixture/model',
  profile: 'bot',
  archived: false,
  revision: '42',
  origin: null,
  created_at: '2026-10-16T00:00:00Z',
  updated_at: '2026-10-16T00:00:00Z',
  active_message_id: null,
  active_started_at: null,
  last_result: null,
  queued: 0,
  dispatch_enabled: true,
  bot_enabled: true,
  stopping: false,
  usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
  current_step: null,
  enabled: true,
  model_override: 'fixture/model',
  config: { profile: baseProfile, model: 'fixture/model' },
} satisfies BotView;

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

describe('bot configuration', () => {
  it.each([null, 'fixture/explicit'])(
    'normalizes the nested wire shape without rewriting override %s',
    async (model_override) => {
      const {
        enabled: _enabled,
        config: _config,
        model: _model,
        profile: _profile,
        model_override: _override,
        ...session
      } = bot;
      vi.stubGlobal(
        'fetch',
        vi.fn().mockResolvedValue(
          new Response(
            JSON.stringify({
              bots: [
                {
                  session: {
                    ...session,
                    revision: 42,
                    config: { profile: baseProfile, model: 'fixture/model' },
                  },
                  enabled: true,
                  model_override,
                },
              ],
              profiles: [baseProfile],
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          ),
        ),
      );
      const result = await loadBots(new AbortController().signal);
      expect(result.bots[0]).toMatchObject({
        id: 'bot-1',
        revision: '42',
        model: 'fixture/model',
        profile: 'bot',
        enabled: true,
        model_override,
        config: { profile: baseProfile, model: 'fixture/model' },
      });
    },
  );

  it('uses the direct SessionView config while preserving the Bot enabled flag', () => {
    expect(botRevision(bot)).toBe(42);
    expect(botModel(bot)).toBe('fixture/model');
    expect(botName(bot)).toBe('Coordinator');
    expect(botProfile(bot)).toEqual(baseProfile);
    expect(botModel({ ...bot, model_override: null })).toBeNull();
  });

  it('fails explicitly when the server omits its builtin bot Profile', () => {
    expect(() => botProfileTemplate([{ ...baseProfile, name: 'default' }])).toThrow(/内置 bot Profile/);
  });

  it.each([null, 'fixture/explicit'])(
    'merges RPC facts without lending their revision or rewriting override %s',
    (model_override) => {
      const configured = { ...bot, model_override };
      const { config: _config, enabled: _enabled, model_override: _override, ...session } = bot;
      const live = {
        ...session,
        revision: '45',
        title: 'Remote title',
        model: 'fixture/new-model',
        bot_enabled: false,
      };
      const view = mergeBotFacts(configured, live)!;
      expect(botName(view)).toBe('Remote title');
      expect(botModel(view)).toBe(model_override);
      expect(view.model).toBe('fixture/new-model');
      expect(view.enabled).toBe(false);
      expect(view.config).toBe(bot.config);
      expect(view.model_override).toBe(model_override);
      expect(botRevision(view)).toBe(42);
      expect(mergeBotFacts(configured, { ...live, revision: '41' })).toBe(configured);
    },
  );

  it('never infers visible membership from REST when the RPC Bot is missing', () => {
    expect(mergeBotFacts(bot, undefined)).toBeNull();
    expect(mergeBotFacts(bot, { ...bot, revision: '45', bot_enabled: null })).toBeNull();
  });

  it('does not overwrite a newer editable config with a slow REST snapshot', () => {
    const newer = { ...bot, revision: '45', config: { ...bot.config, model: 'fixture/new' } };
    expect(upsertBot([newer], bot)).toEqual([newer]);
  });

  it('preserves unknown Profile markers while editing known selections', () => {
    const draft = profileDraft(baseProfile);
    draft.description = 'updated';
    draft.inheritSkills = true;
    draft.inheritMcp = false;
    draft.mcpServers = ['github'];
    const value = profileValue(draft);
    expect(value).toMatchObject({
      name: 'bot',
      description: 'updated',
      instructions: 'delegate',
      tools: ['read', 'send_message'],
      mcp_servers: ['github'],
      strict_tools: { marker: 'keep-me' },
    });
    expect('skills' in value).toBe(false);
  });

  it('distinguishes inherited, empty, and explicit resource selections', () => {
    const inherited = profileValue(
      profileDraft({ ...baseProfile, tools: null, skills: undefined, mcp_servers: undefined }),
    );
    expect(inherited.tools).toBeNull();
    expect('skills' in inherited).toBe(false);
    expect('mcp_servers' in inherited).toBe(false);

    const none = profileDraft(baseProfile);
    none.tools = [];
    none.skills = [];
    none.mcpServers = [];
    expect(profileValue(none)).toMatchObject({
      tools: [],
      skills: [],
      mcp_servers: [],
    });
  });

  it('rejects invalid profile identity and command text', () => {
    const draft = profileDraft(baseProfile);
    draft.name = 'Bad Name';
    expect(() => profileValue(draft)).toThrow(/Profile 名称/);
    draft.name = 'bot';
    draft.instructions = '   ';
    expect(() => profileValue(draft)).toThrow(/指令/);
  });

  it('upserts by stable bot id', () => {
    const updated = { ...bot, title: 'Renamed' };
    expect(upsertBot([bot], updated)).toEqual([updated]);
    expect(upsertBot([], bot)).toEqual([bot]);
  });
});

describe('channel configuration', () => {
  const local = {
    id: 'channel-1',
    name: 'local',
    bot_id: 'bot-1',
    transport: { kind: 'local' },
    conversation: 'room-1',
    allowed_senders: ['sender-1'],
    enabled: true,
  } satisfies ChannelConfiguration;

  it('round-trips local channels and parses comma or newline senders', () => {
    const draft = channelDraft(local);
    draft.allowedSenders = 'alice\nbob, alice';
    expect(channelValue(draft)).toMatchObject({
      transport: { kind: 'local' },
      conversation: 'room-1',
      allowed_senders: ['alice', 'bob'],
    });
  });

  it('requires an explicit conversation and at least one sender', () => {
    const draft = channelDraft(local);
    draft.conversation = ' ';
    expect(() => channelValue(draft)).toThrow(/会话标识/);
    draft.conversation = 'room-1';
    draft.allowedSenders = '\n, ';
    expect(() => channelValue(draft)).toThrow(/发送者/);
  });

  it('serializes Feishu env references without raw secrets', () => {
    const draft = channelDraft({
      ...local,
      transport: {
        kind: 'feishu',
        app_id: 'cli_1',
        app_secret_env: 'FEISHU_SECRET',
        verification_token_env: 'FEISHU_TOKEN',
        bot_open_id: 'ou_bot',
      },
    });
    expect(channelValue(draft).transport).toEqual({
      kind: 'feishu',
      app_id: 'cli_1',
      app_secret_env: 'FEISHU_SECRET',
      verification_token_env: 'FEISHU_TOKEN',
      bot_open_id: 'ou_bot',
    });
  });

  it('validates QQ conversation addressing and Weixin credentials', () => {
    const qq = channelDraft(local);
    qq.kind = 'qq';
    qq.appId = 'qq_app';
    qq.appSecretEnv = 'QQ_SECRET';
    qq.conversation = 'room-1';
    expect(() => channelValue(qq)).toThrow(/c2c:OPENID/);
    qq.conversation = 'group:OPENID';
    expect(channelValue(qq).transport).toEqual({
      kind: 'qq',
      app_id: 'qq_app',
      app_secret_env: 'QQ_SECRET',
    });

    const weixin = channelDraft(local);
    weixin.kind = 'weixin';
    weixin.botTokenEnv = 'WEIXIN_TOKEN';
    weixin.botIdValue = 'bot_1';
    weixin.conversation = 'user_1';
    expect(channelValue(weixin).transport).toEqual({
      kind: 'weixin',
      bot_token_env: 'WEIXIN_TOKEN',
      bot_id: 'bot_1',
    });
  });
});

describe('channel origin and deliveries', () => {
  it('treats channel input as external user input rather than an Agent source', () => {
    const origin = { kind: 'channel' as const, channel_id: 'channel-1', sender: 'alice' };
    expect(canRegenerateInputOrigin(origin)).toBe(false);
    expect(canRegenerateInputOrigin({ kind: 'user' })).toBe(true);
    expect(isUserInputOrigin(origin)).toBe(true);
    expect(
      isUserInputOrigin({ kind: 'agent', source: { session_id: 's', message_id: 'm', part_id: null } }),
    ).toBe(false);
    expect(sourceSessionId(origin)).toBeUndefined();
  });

  it('offers retry only for failed or unknown delivery states and warns on unknown', () => {
    expect(deliveryRetryable(delivery)).toBe(true);
    expect(deliveryNeedsWarning(delivery)).toBe(true);
    expect(deliveryRetryable({ ...delivery, state: 'sent' })).toBe(false);
    expect(deliveryNeedsWarning({ ...delivery, state: 'failed' })).toBe(false);
  });
});
