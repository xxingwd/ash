import * as AlertDialog from '@kobalte/core/alert-dialog';
import * as Dialog from '@kobalte/core/dialog';
import { Button } from '@kobalte/core/button';
import { TextField } from '@kobalte/core/text-field';
import { v4 as newId } from 'uuid';
import { createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from 'solid-js';
import { errorDetails } from '../api';
import {
  botModel,
  botName,
  botProfile,
  botProfileTemplate,
  botRevision,
  channelCallback,
  channelDraft,
  channelValue,
  createBot,
  deleteBot,
  deleteChannel,
  deliveryLabels,
  deliveryNeedsWarning,
  deliveryRetryable,
  loadBot,
  loadBotResources,
  loadBots,
  loadChannels,
  loadDeliveries,
  mergeBotFacts,
  profileDraft,
  profileValue,
  retryDelivery,
  saveChannel,
  setBotRunning,
  updateBot,
  upsertBot,
  type BotConfiguration,
  type BotResources,
  type BotView,
  type ChannelKind,
  type ChannelConfiguration,
  type ChannelDelivery,
  type ProfileValue,
} from '../bots-api';
import {
  facts,
  header,
  isRunning,
  openedProject,
  phaseLabel,
  projectName,
  projectRegistry,
  projects,
  ui,
} from '../store';
import { actions } from '../actions';
import { subscriptions } from '../subscriptions';
import { SelectField } from './select-field';
import { CheckField } from './check-field';
import { FormField } from './form-field';
import { Icon, Spinner } from './icon';
import { IconButton } from './icon-button';
import { ScrollArea } from './scroll-area';
import { SidebarToggle } from './sidebar-toggle';
import styles from './bots.module.css';

type BotDialogState =
  | { kind: 'create'; projectId: string }
  | { kind: 'edit'; bot: BotView; profile: ProfileValue };

type ChannelDialogState = { channel?: ChannelConfiguration; botId: string };

type ConfirmTarget = { kind: 'bot'; bot: BotView } | { kind: 'channel'; channel: ChannelConfiguration };

function requestError(cause: unknown) {
  return errorDetails(cause).message;
}

function profileSummary(profile: ProfileValue | null) {
  if (!profile) return '未配置 Profile';
  return `${profile.name} · ${profile.description}`;
}

function botStatus(bot: BotView) {
  if (!bot.enabled) return '已停用';
  if (isRunning(bot)) return phaseLabel(bot);
  return '空闲';
}

function channelTransportLabel(channel: ChannelConfiguration) {
  switch (channel.transport.kind) {
    case 'local':
      return '本地';
    case 'feishu':
      return '飞书';
    case 'qq':
      return 'QQ';
    case 'weixin':
      return '微信';
  }
}

function channelName(channels: readonly ChannelConfiguration[], id: string) {
  return channels.find((channel) => channel.id === id)?.name ?? id;
}

function feishuTransport(channel: ChannelConfiguration) {
  return channel.transport.kind === 'feishu' ? channel.transport : null;
}

function confirmDescription(target: ConfirmTarget) {
  return target.kind === 'bot'
    ? `删除「${botName(target.bot)}」及其频道配置？Bot 的会话及子 Agent 记录将被永久删除。已经开始的平台发送可能仍会完成。`
    : `删除频道「${target.channel.name}」？待发送、失败和历史的投递记录及未完成回复路由会一并删除；已经开始的平台发送可能仍会完成。`;
}

export function BotsPage(props: { onOpen: (bot: BotView) => void }) {
  const [bots, setBots] = createSignal<BotView[]>([]);
  const [profiles, setProfiles] = createSignal<ProfileValue[]>([]);
  const [channels, setChannels] = createSignal<ChannelConfiguration[]>([]);
  const [selectedId, setSelectedId] = createSignal<string | null>(null);
  const [loaded, setLoaded] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal('');
  const [message, setMessage] = createSignal('');
  const [dialog, setDialog] = createSignal<BotDialogState | null>(null);
  const [channelDialog, setChannelDialog] = createSignal<ChannelDialogState | null>(null);
  const [confirm, setConfirm] = createSignal<ConfirmTarget | null>(null);
  let request: AbortController | undefined;
  const configRequests = new Map<string, AbortController>();
  const configFailures = new Set<string>();
  onCleanup(() => {
    request?.abort();
    for (const active of configRequests.values()) active.abort();
  });

  async function load() {
    request?.abort();
    const active = new AbortController();
    request = active;
    configFailures.clear();
    setBusy(true);
    setError('');
    setMessage('');
    try {
      const [data, nextChannels] = await Promise.all([loadBots(active.signal), loadChannels(active.signal)]);
      active.signal.throwIfAborted();
      setBots((current) => data.bots.reduceRight((items, bot) => upsertBot(items, bot), current));
      setProfiles(data.profiles);
      setChannels(nextChannels);
      setLoaded(true);
      setSelectedId((current) => {
        const ids = liveBots().map((bot) => bot.id);
        return current && ids.includes(current) ? current : (ids[0] ?? null);
      });
    } catch (cause) {
      if (!active.signal.aborted) setError(requestError(cause));
    } finally {
      if (request === active) {
        request = undefined;
        setBusy(false);
      }
    }
  }
  onMount(() => void load());

  const liveBots = createMemo(() => {
    projects.version();
    return bots()
      .map((bot) => mergeBotFacts(bot, facts.sessions.get(bot.id)))
      .filter((bot): bot is BotView => bot !== null);
  });
  const ids = createMemo(() => liveBots().map((bot) => bot.id));
  const selected = createMemo(() => liveBots().find((bot) => bot.id === selectedId()) ?? null);
  const projectChoices = createMemo(() => {
    projects.version();
    return ui.projects.map((project) => ({ value: project.id, label: projectName(project) }));
  });

  function deleted(id: string) {
    return facts.sessionPresence(id) === 'deleted';
  }

  // REST owns editable config only. New membership arrives through the shared project observation.
  createEffect(() => {
    if (!subscriptions.isReady({ kind: 'projects' })) {
      for (const active of configRequests.values()) active.abort();
      configRequests.clear();
      configFailures.clear();
      return;
    }
    projects.version();
    if (!loaded()) return;
    const configured = new Set(bots().map((bot) => bot.id));
    for (const [id, active] of configRequests) {
      if (deleted(id)) {
        active.abort();
        configRequests.delete(id);
      }
    }
    for (const session of facts.sessions.values()) {
      if (
        session.bot_enabled == null ||
        !subscriptions.isReady({ kind: 'project', project_id: session.project_id }) ||
        configured.has(session.id) ||
        configRequests.has(session.id) ||
        configFailures.has(session.id)
      )
        continue;
      const active = new AbortController();
      const id = session.id;
      configRequests.set(id, active);
      void loadBot(id, active.signal)
        .then((bot) => {
          active.signal.throwIfAborted();
          if (configRequests.get(id) === active && !deleted(id))
            setBots((current) => upsertBot(current, bot));
        })
        .catch((cause: unknown) => {
          if (!active.signal.aborted && configRequests.get(id) === active) {
            configFailures.add(id);
            setError(requestError(cause));
          }
        })
        .finally(() => {
          if (configRequests.get(id) === active) configRequests.delete(id);
        });
    }
  });
  // A local create response can precede its RPC fact; keep its intended selection until observed.
  createEffect(
    on(selected, (current, previous) => {
      if (!current && previous && selectedId() === previous.id) setSelectedId(null);
    }),
  );
  createEffect(() => {
    projects.version();
    const editing = dialog();
    if (editing?.kind === 'edit' && deleted(editing.bot.id)) setDialog(null);
    const channel = channelDialog();
    if (channel && deleted(channel.botId)) setChannelDialog(null);
    const target = confirm();
    if (target && deleted(target.kind === 'bot' ? target.bot.id : target.channel.bot_id)) setConfirm(null);
  });

  function saved(bot: BotView) {
    setBots((current) => upsertBot(current, bot));
    setSelectedId(bot.id);
    setError('');
    setMessage('Bot 配置已保存。');
  }

  function savedChannel(channel: ChannelConfiguration) {
    setChannels((current) =>
      current.some((item) => item.id === channel.id)
        ? current.map((item) => (item.id === channel.id ? channel : item))
        : [...current, channel],
    );
    setError('');
    setMessage(`频道「${channel.name}」已保存。`);
    setChannelDialog(null);
  }

  async function toggleBot(bot: BotView, action: 'resume' | 'pause') {
    if (busy()) return;
    const active = new AbortController();
    request = active;
    setBusy(true);
    setError('');
    setMessage('');
    try {
      const result = await setBotRunning(bot.id, action, active.signal);
      active.signal.throwIfAborted();
      setBots((current) => upsertBot(current, result));
      setMessage(action === 'resume' ? 'Bot 已恢复。' : 'Bot 已暂停。');
    } catch (cause) {
      if (!active.signal.aborted) setError(requestError(cause));
    } finally {
      if (request === active) {
        request = undefined;
        setBusy(false);
      }
    }
  }

  async function remove(target: ConfirmTarget) {
    const active = new AbortController();
    request = active;
    setBusy(true);
    setError('');
    try {
      if (target.kind === 'bot') {
        const live = facts.sessions.get(target.bot.id);
        const bot = live ? { ...target.bot, revision: live.revision } : target.bot;
        await deleteBot(bot.id, botRevision(bot), active.signal);
        active.signal.throwIfAborted();
        // Keep the paired config until RPC removes membership; a response-first DELETE must not
        // rediscover its still-observed Session and issue a doomed config GET.
        setChannels((current) => current.filter((channel) => channel.bot_id !== bot.id));
        setSelectedId((current) => (current === bot.id ? null : current));
        setMessage(`Bot「${botName(target.bot)}」已删除。`);
      } else {
        await deleteChannel(target.channel.id, active.signal);
        active.signal.throwIfAborted();
        setChannels((current) => current.filter((channel) => channel.id !== target.channel.id));
        setMessage(`频道「${target.channel.name}」已删除。`);
      }
      setConfirm(null);
    } catch (cause) {
      if (!active.signal.aborted) {
        setConfirm(null);
        setError(requestError(cause));
      }
    } finally {
      if (request === active) {
        request = undefined;
        setBusy(false);
      }
    }
  }

  return (
    <main id="main-content" class={`center-workspace ${styles.page}`} tabIndex="-1">
      <header class={styles.header}>
        <SidebarToggle side="left" />
        <h1>Bots</h1>
        <span class={styles.count} aria-label={`${ids().length} 个 Bot`}>
          {ids().length}
        </span>
        <Show when={!loaded() && busy()}>
          <Spinner />
        </Show>
        <span class={styles.headerActions}>
          <IconButton
            class="icon-button"
            type="button"
            aria-label="刷新 Bot 与频道"
            tooltip="刷新 Bot 与频道"
            disabled={busy()}
            onClick={() => void load()}
          >
            <Icon name="refresh" />
          </IconButton>
          <Button
            class="primary-button"
            type="button"
            disabled={busy() || !loaded() || !projectChoices().length}
            title={!projectChoices().length ? '先打开一个项目' : '创建 Bot'}
            onClick={() => {
              const projectId = openedProject()?.id ?? projectChoices()[0]?.value;
              if (projectId) setDialog({ kind: 'create', projectId });
            }}
          >
            <Icon name="plus" />
            新建 Bot
          </Button>
        </span>
      </header>
      <Show when={error()}>
        <p class={`form-error ${styles.feedback}`} role="alert">
          {error()}
        </p>
      </Show>
      <Show when={message()}>
        <p class={`${styles.success} ${styles.feedback}`} role="status">
          {message()}
        </p>
      </Show>
      <Show
        when={loaded()}
        fallback={
          <div class={styles.loading}>
            <Show
              when={busy()}
              fallback={
                <Button class="secondary-button" onClick={() => void load()}>
                  重新加载
                </Button>
              }
            >
              <Spinner />
              正在加载 Bot…
            </Show>
          </div>
        }
      >
        <div class={styles.layout}>
          <aside class={styles.listPanel}>
            <ScrollArea class={styles.list} aria-label="Bot 列表">
              <For
                each={ids()}
                fallback={
                  <p class={`empty-copy ${styles.empty}`}>
                    还没有 Bot。新建一个 Bot，为它配置 Profile、模型和外部频道。
                  </p>
                }
              >
                {(id) => {
                  const bot = createMemo(() => liveBots().find((item) => item.id === id));
                  return (
                    <Show when={bot()}>
                      {(current) => (
                        <Button
                          class={styles.row}
                          classList={{ [styles.selected]: selectedId() === id }}
                          type="button"
                          data-bot={id}
                          aria-current={selectedId() === id ? 'true' : undefined}
                          onClick={() => setSelectedId(id)}
                        >
                          <span class={styles.rowMain}>
                            <span class={styles.rowName} data-bot-name>
                              {botName(current())}
                            </span>
                            <span class={styles.rowProfile}>{current().profile ?? '未配置 Profile'}</span>
                          </span>
                          <span
                            class={styles.rowState}
                            data-state={isRunning(current()) ? 'running' : 'idle'}
                          >
                            <Show when={isRunning(current())}>
                              <Spinner />
                            </Show>
                            {botStatus(current())}
                          </span>
                        </Button>
                      )}
                    </Show>
                  );
                }}
              </For>
            </ScrollArea>
          </aside>
          <section class={styles.detailPanel} aria-label="Bot 详情">
            <ScrollArea class={styles.detail} tabIndex={0}>
              <Show
                when={selected()}
                fallback={
                  <p class={`empty-copy ${styles.empty}`}>选择左侧的 Bot 查看配置、频道与投递状态。</p>
                }
              >
                {(bot) => (
                  <>
                    <header class={styles.detailHeading}>
                      <div class={styles.detailTitle}>
                        <h2>{botName(bot())}</h2>
                        <span class={styles.detailState}>{botStatus(bot())}</span>
                      </div>
                      <div class={styles.detailActions}>
                        <Button
                          class="secondary-button"
                          type="button"
                          onClick={() => props.onOpen(bot())}
                          aria-label={`打开 ${botName(bot())} 的会话`}
                        >
                          <Icon name="message" />
                          打开会话
                        </Button>
                        <Button
                          class="secondary-button"
                          type="button"
                          aria-label={bot().enabled ? '暂停 Bot' : '恢复 Bot'}
                          disabled={busy()}
                          onClick={() => void toggleBot(bot(), bot().enabled ? 'pause' : 'resume')}
                        >
                          <Icon name={bot().enabled ? 'stop' : 'send'} />
                          {bot().enabled ? '暂停' : '恢复'}
                        </Button>
                        <IconButton
                          class="icon-button"
                          type="button"
                          aria-label="编辑 Bot 配置"
                          tooltip="编辑 Bot 配置"
                          disabled={busy()}
                          onClick={() =>
                            setDialog({
                              kind: 'edit',
                              bot: bot(),
                              profile: botProfile(bot()),
                            })
                          }
                        >
                          <Icon name="pencil" />
                        </IconButton>
                        <IconButton
                          class="icon-button danger-text"
                          type="button"
                          aria-label="删除 Bot"
                          tooltip="删除 Bot"
                          disabled={busy()}
                          onClick={() => setConfirm({ kind: 'bot', bot: bot() })}
                        >
                          <Icon name="trash" />
                        </IconButton>
                      </div>
                    </header>
                    <BotOverview bot={bot()} channels={channels()} />
                    <BotChannels
                      bot={bot()}
                      channels={channels().filter((channel) => channel.bot_id === bot().id)}
                      busy={busy()}
                      onAdd={() => setChannelDialog({ botId: bot().id })}
                      onEdit={(channel) => setChannelDialog({ channel, botId: bot().id })}
                      onDelete={(channel) => setConfirm({ kind: 'channel', channel })}
                    />
                    <BotDeliveries botId={bot().id} channels={channels()} />
                  </>
                )}
              </Show>
            </ScrollArea>
          </section>
        </div>
      </Show>
      <Show when={dialog()}>
        {(state) => (
          <BotDialog
            state={state()}
            profiles={profiles()}
            projects={projectChoices()}
            onClose={() => setDialog(null)}
            onSaved={(bot) => {
              setDialog(null);
              saved(bot);
            }}
          />
        )}
      </Show>
      <Show when={channelDialog()}>
        {(state) => (
          <ChannelDialog
            state={state()}
            bots={liveBots().filter(
              (bot) =>
                state().channel !== undefined || !channels().some((channel) => channel.bot_id === bot.id),
            )}
            onClose={() => setChannelDialog(null)}
            onSaved={savedChannel}
          />
        )}
      </Show>
      <Show when={confirm()}>
        {(target) => (
          <ConfirmAction
            title={target().kind === 'bot' ? '删除 Bot' : '删除频道'}
            description={confirmDescription(target())}
            confirmLabel="删除"
            busy={busy()}
            onCancel={() => setConfirm(null)}
            onConfirm={() => void remove(target())}
          />
        )}
      </Show>
    </main>
  );
}

function BotOverview(props: { bot: BotView; channels: ChannelConfiguration[] }) {
  const project = createMemo(() => projectRegistry.get(props.bot.project_id));
  const children = createMemo(() => {
    projects.version();
    return [...facts.sessions.values()].filter(
      (session) => session.parent_id === props.bot.id && !session.archived,
    ).length;
  });
  const profile = () => props.bot.config.profile;
  const tools = () => (profile()?.tools == null ? '继承宿主默认' : `${profile()!.tools!.length} 个`);
  const skills = () => (profile()?.skills == null ? '继承默认' : `${profile()!.skills!.length} 个`);
  const mcp = () => (profile()?.mcp_servers == null ? '继承默认' : `${profile()!.mcp_servers!.length} 个`);
  return (
    <>
      <dl class={styles.meta}>
        <div>
          <dt>项目</dt>
          <dd>{project() ? projectName(project()!) : props.bot.project_id}</dd>
        </div>
        <div>
          <dt>模型</dt>
          <dd title={`当前解析模型：${props.bot.model}`}>{botModel(props.bot) ?? '跟随普通默认'}</dd>
        </div>
        <div>
          <dt>Profile</dt>
          <dd>{profileSummary(profile())}</dd>
        </div>
        <div>
          <dt>子 Agent</dt>
          <dd>{children()}</dd>
        </div>
        <div>
          <dt>工具</dt>
          <dd>{tools()}</dd>
        </div>
        <div>
          <dt>技能 / MCP</dt>
          <dd>
            {skills()} / {mcp()}
          </dd>
        </div>
      </dl>
      <p class={styles.note}>
        频道输入由外部发送者进入这个 Bot 的根会话，与网页输入共享历史和子
        Agent；界面会标记外部来源与发送者，不把它当作子 Agent 消息。
      </p>
    </>
  );
}

function BotChannels(props: {
  bot: BotView;
  channels: ChannelConfiguration[];
  busy: boolean;
  onAdd: () => void;
  onEdit: (channel: ChannelConfiguration) => void;
  onDelete: (channel: ChannelConfiguration) => void;
}) {
  return (
    <section class={styles.section} aria-label="频道">
      <div class={styles.sectionHeading}>
        <h3>频道</h3>
        <Show when={!props.channels.length}>
          <Button
            class="text-button"
            type="button"
            disabled={props.busy}
            onClick={props.onAdd}
            aria-label={`为 ${botName(props.bot)} 添加频道`}
          >
            <Icon name="plus" />
            添加频道
          </Button>
        </Show>
      </div>
      <p class={styles.note}>每个 Bot 最多配置一个频道；多个频道请分别创建 Bot。</p>
      <Show when={props.channels.length}>
        <p class={styles.note}>停用不会解除绑定。更换需先删除旧频道，其投递记录和未完成回复路由也会删除。</p>
      </Show>
      <div class={styles.channelList}>
        <For
          each={props.channels}
          fallback={<p class="empty-copy">还没有频道。频道负责接收外部请求并投递回复。</p>}
        >
          {(channel) => (
            <article class={styles.channel} data-channel={channel.id}>
              <div class={styles.channelMain}>
                <div class={styles.channelTitle}>
                  <strong>{channel.name}</strong>
                  <span class={styles.tag} data-state={channel.enabled ? 'on' : 'off'}>
                    {channel.enabled ? '启用' : '停用'}
                  </span>
                  <span class={styles.tag}>{channelTransportLabel(channel)}</span>
                </div>
                <p class={styles.channelMeta}>
                  会话 {channel.conversation} · 允许 {channel.allowed_senders.length} 个发送者
                </p>
                <Show when={feishuTransport(channel)}>
                  {(transport) => (
                    <p class={styles.channelMeta}>
                      回调路径 <code>{channelCallback(channel.id)}</code> · App ID {transport().app_id}
                    </p>
                  )}
                </Show>
              </div>
              <div class={styles.channelActions}>
                <IconButton
                  class="icon-button"
                  type="button"
                  aria-label={`编辑频道 ${channel.name}`}
                  tooltip="编辑频道"
                  disabled={props.busy}
                  onClick={() => props.onEdit(channel)}
                >
                  <Icon name="pencil" />
                </IconButton>
                <IconButton
                  class="icon-button danger-text"
                  type="button"
                  aria-label={`删除频道 ${channel.name}`}
                  tooltip="删除频道"
                  disabled={props.busy}
                  onClick={() => props.onDelete(channel)}
                >
                  <Icon name="trash" />
                </IconButton>
              </div>
            </article>
          )}
        </For>
      </div>
    </section>
  );
}

function BotDeliveries(props: { botId: string; channels: ChannelConfiguration[] }) {
  const selectedBotId = createMemo(() => props.botId);
  const [items, setItems] = createSignal<ChannelDelivery[]>([]);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal('');
  const [retryTarget, setRetryTarget] = createSignal<ChannelDelivery | null>(null);
  const [filter, setFilter] = createSignal('');
  const [next, setNext] = createSignal<string | null>(null);
  let request: AbortController | undefined;
  onCleanup(() => request?.abort());
  async function load(more = false) {
    request?.abort();
    const botId = props.botId;
    const active = new AbortController();
    request = active;
    setLoading(true);
    setError('');
    try {
      const result = await loadDeliveries(
        botId,
        active.signal,
        filter(),
        more ? (next() ?? undefined) : undefined,
      );
      active.signal.throwIfAborted();
      if (request !== active || props.botId !== botId) return;
      setItems((current) =>
        more
          ? [...current, ...result.items.filter((item) => !current.some((old) => old.id === item.id))]
          : result.items,
      );
      setNext(result.next);
    } catch (cause) {
      if (!active.signal.aborted && request === active && props.botId === botId)
        setError(requestError(cause));
    } finally {
      if (request === active && props.botId === botId) {
        request = undefined;
        setLoading(false);
      }
    }
  }
  createEffect(
    on([selectedBotId, filter], () => {
      setItems([]);
      setNext(null);
      setRetryTarget(null);
      void load();
    }),
  );
  async function retry(delivery: ChannelDelivery) {
    if (loading() || !items().some((item) => item.id === delivery.id)) return;
    request?.abort();
    const botId = props.botId;
    const active = new AbortController();
    request = active;
    setLoading(true);
    setError('');
    try {
      const updated = await retryDelivery(delivery, active.signal);
      active.signal.throwIfAborted();
      if (request !== active || props.botId !== botId) return;
      setItems((current) => current.map((item) => (item.id === updated.id ? updated : item)));
      setRetryTarget(null);
    } catch (cause) {
      if (!active.signal.aborted && request === active && props.botId === botId)
        setError(requestError(cause));
    } finally {
      if (request === active && props.botId === botId) {
        request = undefined;
        setLoading(false);
      }
    }
  }
  return (
    <section class={styles.section} aria-label="投递记录">
      <div class={styles.sectionHeading}>
        <h3>投递</h3>
        <span>{items().length}</span>
        <SelectField
          label="投递状态"
          value={filter()}
          options={[
            { value: '', label: '全部状态' },
            ...Object.entries(deliveryLabels).map(([value, label]) => ({ value, label })),
          ]}
          onChange={setFilter}
        />
        <IconButton
          class="icon-button"
          type="button"
          aria-label="刷新投递记录"
          tooltip="刷新投递记录"
          disabled={loading()}
          onClick={() => void load()}
        >
          <Icon name="refresh" />
        </IconButton>
      </div>
      <Show when={error()}>
        <p class="form-error" role="alert">
          {error()}
        </p>
      </Show>
      <Show when={loading() && !items().length}>
        <p class={styles.loadingMessage}>
          <Spinner />
          正在加载投递记录…
        </p>
      </Show>
      <div class={styles.deliveryList}>
        <For each={items()} fallback={<p class="empty-copy">还没有投递记录。</p>}>
          {(delivery) => (
            <article class={styles.delivery} data-delivery={delivery.id}>
              <div class={styles.deliveryHeading}>
                <strong>{channelName(props.channels, delivery.channel_id)}</strong>
                <span class={styles.tag} data-state={delivery.state}>
                  {deliveryLabels[delivery.state]}
                </span>
              </div>
              <p class={styles.deliveryMeta}>
                会话 {delivery.conversation} · 外部 ID {delivery.external_id} · 尝试 {delivery.attempts}
              </p>
              <p class={styles.deliveryText}>{delivery.text}</p>
              <Show when={delivery.error}>
                <p class="form-error">{delivery.error}</p>
              </Show>
              <Show when={delivery.receipt}>
                <p class={styles.deliveryMeta}>回执 {delivery.receipt}</p>
              </Show>
              <Show when={deliveryRetryable(delivery)}>
                <Button
                  class="secondary-button"
                  type="button"
                  disabled={loading()}
                  onClick={() => setRetryTarget(delivery)}
                >
                  <Icon name="refresh" />
                  重试投递
                </Button>
              </Show>
            </article>
          )}
        </For>
      </div>
      <Show when={next()}>
        <Button class="secondary-button" disabled={loading()} onClick={() => void load(true)}>
          加载更早投递
        </Button>
      </Show>
      <Show when={retryTarget()}>
        {(delivery) => (
          <ConfirmAction
            title="重试投递"
            description={
              deliveryNeedsWarning(delivery())
                ? '这次投递的结果未知，平台可能已经发送成功。重试可能产生重复消息，请确认后再继续。'
                : '重新发送这条回复。失败原因会写回新的投递结果。'
            }
            confirmLabel="重试"
            busy={loading()}
            cancelLabel="取消"
            onCancel={() => setRetryTarget(null)}
            onConfirm={() => void retry(delivery())}
          />
        )}
      </Show>
    </section>
  );
}

function BotDialog(props: {
  state: BotDialogState;
  profiles: ProfileValue[];
  projects: { value: string; label: string }[];
  onClose: () => void;
  onSaved: (bot: BotView) => void;
}) {
  const state = props.state;
  const revision = state.kind === 'edit' ? botRevision(state.bot) : null;
  const sourceProfile = () => (state.kind === 'edit' ? state.profile : botProfileTemplate(props.profiles));
  const [projectId, setProjectId] = createSignal(
    props.state.kind === 'edit' ? props.state.bot.project_id : props.state.projectId,
  );
  const [name, setName] = createSignal(props.state.kind === 'edit' ? botName(props.state.bot) : '协作 Bot');
  const [template, setTemplate] = createSignal(sourceProfile().name);
  const [profile, setProfile] = createSignal(profileDraft(sourceProfile()));
  const [model, setModel] = createSignal(
    props.state.kind === 'edit' ? (botModel(props.state.bot) ?? '') : '',
  );
  const [enabled, setEnabled] = createSignal(props.state.kind === 'edit' ? props.state.bot.enabled : true);
  const [pendingCreate, setPendingCreate] = createSignal<{
    id: string;
    projectId: string;
    config: BotConfiguration;
  } | null>(null);
  const frozen = () => busy() || pendingCreate() !== null;
  const [resources, setResources] = createSignal<BotResources>();
  const [resourcesBusy, setResourcesBusy] = createSignal(false);
  const [resourcesError, setResourcesError] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal('');
  const returnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  let resourceRequest: AbortController | undefined;
  let saveRequest: AbortController | undefined;
  onCleanup(() => {
    resourceRequest?.abort();
    saveRequest?.abort();
    restoreDialogFocus(returnFocus);
  });
  async function loadResources(id: string) {
    resourceRequest?.abort();
    const active = new AbortController();
    resourceRequest = active;
    setResources(undefined);
    setResourcesBusy(true);
    setResourcesError('');
    try {
      const result = await loadBotResources(id, active.signal);
      active.signal.throwIfAborted();
      if (resourceRequest !== active || projectId() !== id) return;
      setResources(result);
    } catch (cause) {
      if (!active.signal.aborted) setResourcesError(requestError(cause));
    } finally {
      if (resourceRequest === active) {
        resourceRequest = undefined;
        setResourcesBusy(false);
      }
    }
  }
  createEffect(on(projectId, (id) => void loadResources(id)));
  const profileNames = createMemo(() => props.profiles.map((value) => value.name));
  const profileOptions = createMemo(() => [
    { value: '', label: '选择模板…' },
    ...profileNames().map((value) => ({ value, label: value })),
  ]);
  const modelOptions = createMemo(() => {
    header.version();
    const current = model();
    const choices =
      ui.models?.choices.map((choice) => ({
        value: choice.id,
        label: choice.name ? `${choice.name} · ${choice.provider}` : choice.id,
      })) ?? [];
    if (current && !choices.some((choice) => choice.value === current))
      choices.unshift({ value: current, label: current });
    return [{ value: '', label: '跟随普通默认' }, ...choices];
  });
  const toolNames = createMemo(() => {
    const selected = profile().tools;
    return [...new Set([...(resources()?.tools ?? []), ...selected])];
  });
  const skillNames = createMemo(() => {
    const selected = profile().skills;
    return [...new Set([...(resources()?.skills.map((skill) => skill.name) ?? []), ...selected])];
  });
  const mcpNames = createMemo(() => {
    const selected = profile().mcpServers;
    return [...new Set([...(resources()?.mcp_servers.map((server) => server.name) ?? []), ...selected])];
  });
  function update(patch: Partial<ReturnType<typeof profile>>) {
    setProfile((current) => ({ ...current, ...patch }));
  }
  function toggle(array: 'tools' | 'skills' | 'mcpServers', value: string, checked: boolean) {
    const values = profile()[array];
    update({
      [array]: checked ? [...values, value] : values.filter((item) => item !== value),
    });
  }
  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (busy()) return;
    const active = new AbortController();
    saveRequest = active;
    setBusy(true);
    setError('');
    try {
      const pending = pendingCreate();
      const value: BotConfiguration = pending?.config ?? {
        name: name().trim(),
        profile: profileValue(profile()),
        model: model().trim() || null,
        enabled: enabled(),
      };
      if (!value.name) throw new Error('Bot 名称不能为空。');
      if (!projectId()) throw new Error('请选择项目。');
      if (state.kind === 'create') {
        const creation = pending ?? { id: newId(), projectId: projectId(), config: value };
        setPendingCreate(creation);
        const bot = await createBot(creation.projectId, creation.id, creation.config, active.signal);
        active.signal.throwIfAborted();
        props.onSaved(bot);
      } else {
        const bot = await updateBot(state.bot, value, revision!, active.signal);
        active.signal.throwIfAborted();
        props.onSaved(bot);
      }
    } catch (cause) {
      if (!active.signal.aborted) {
        const error = errorDetails(cause);
        if (error.status >= 400 && error.status < 500) setPendingCreate(null);
        setError(error.message);
      }
    } finally {
      if (saveRequest === active) {
        saveRequest = undefined;
        setBusy(false);
      }
    }
  }
  return (
    <Dialog.Root
      open
      onOpenChange={(open) => !open && !frozen() && props.onClose()}
      translations={{ dismiss: '关闭' }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content id="bot-dialog" class="dialog-content" data-layout="form" aria-modal="true">
          <form class={styles.dialogForm} onSubmit={save} aria-busy={busy()} noValidate>
            <div class="dialog-title-row">
              <Dialog.Title>{props.state.kind === 'create' ? '新建 Bot' : '编辑 Bot'}</Dialog.Title>
              <Dialog.CloseButton
                class="icon-button"
                type="button"
                aria-label="关闭 Bot 配置"
                disabled={frozen()}
              >
                <Icon name="close" />
              </Dialog.CloseButton>
            </div>
            <Dialog.Description class="sr-only">
              Bot 使用现有 Session 与 Profile，配置名称、模型、工具、技能和 MCP 服务。
            </Dialog.Description>
            <ScrollArea class={styles.dialogBody} tabIndex={0} aria-label="Bot 配置">
              <div class={styles.formGrid}>
                <Show when={props.state.kind === 'create'}>
                  <SelectField
                    label="项目"
                    fieldLabel="项目"
                    value={projectId()}
                    options={props.projects}
                    disabled={frozen()}
                    onChange={setProjectId}
                  />
                </Show>
                <FormField
                  label="Bot 名称"
                  accessibleLabel="Bot 名称"
                  value={name()}
                  disabled={frozen()}
                  onChange={setName}
                >
                  <TextField.Input placeholder="例如 协作 Bot" />
                </FormField>
                <SelectField
                  label="模型"
                  fieldLabel="模型"
                  value={model()}
                  options={modelOptions()}
                  disabled={frozen()}
                  onChange={setModel}
                  onOpenChange={(open) => open && void actions.refreshModels()}
                />
                <CheckField
                  class={styles.formCheck}
                  label="启用 Bot"
                  checked={enabled()}
                  disabled={frozen()}
                  onChange={setEnabled}
                >
                  启用 Bot
                </CheckField>
              </div>
              <div class={styles.profileHeading}>
                <strong>Profile</strong>
                <SelectField
                  label="Profile 模板"
                  value={template()}
                  options={profileOptions()}
                  disabled={frozen()}
                  onChange={(value) => {
                    const selected = props.profiles.find((item) => item.name === value);
                    if (selected) {
                      setTemplate(value);
                      setProfile(profileDraft(selected));
                    }
                  }}
                />
              </div>
              <div class={styles.formGrid}>
                <FormField
                  label="Profile 名称"
                  accessibleLabel="Profile 名称"
                  value={profile().name}
                  disabled={frozen()}
                  onChange={(value) => update({ name: value })}
                >
                  <TextField.Input placeholder="bot" />
                </FormField>
                <FormField
                  label="描述"
                  accessibleLabel="Profile 描述"
                  value={profile().description}
                  disabled={frozen()}
                  onChange={(value) => update({ description: value })}
                >
                  <TextField.Input />
                </FormField>
              </div>
              <FormField
                label="指令"
                accessibleLabel="Profile 指令"
                value={profile().instructions}
                disabled={frozen()}
                onChange={(value) => update({ instructions: value })}
              >
                <TextField.TextArea rows="7" spellcheck={false} />
              </FormField>
              <Show when={resourcesError()}>
                <p class="form-error" role="alert">
                  {resourcesError()}{' '}
                  <Button class="text-button" type="button" onClick={() => void loadResources(projectId())}>
                    重试
                  </Button>
                </p>
              </Show>
              <Show when={resourcesBusy()}>
                <p class={styles.loadingMessage}>
                  <Spinner />
                  正在读取项目资源…
                </p>
              </Show>
              <ProfileSelections
                label="工具白名单"
                inherit={profile().inheritTools}
                onInherit={(value) => update({ inheritTools: value })}
                names={toolNames()}
                selected={profile().tools}
                onToggle={(value, checked) => toggle('tools', value, checked)}
                disabled={frozen()}
                empty="项目没有发现可用工具。"
              />
              <ProfileSelections
                label="技能"
                inherit={profile().inheritSkills}
                onInherit={(value) => update({ inheritSkills: value })}
                names={skillNames()}
                selected={profile().skills}
                onToggle={(value, checked) => toggle('skills', value, checked)}
                disabled={frozen()}
                empty="项目没有发现技能。"
              />
              <ProfileSelections
                label="MCP 服务"
                inherit={profile().inheritMcp}
                onInherit={(value) => update({ inheritMcp: value })}
                names={mcpNames()}
                selected={profile().mcpServers}
                onToggle={(value, checked) => toggle('mcpServers', value, checked)}
                disabled={frozen()}
                empty="项目没有配置 MCP 服务。"
              />
            </ScrollArea>
            <Show when={error()}>
              <p class={`form-error ${styles.dialogFeedback}`} role="alert">
                {error()}
              </p>
            </Show>
            <Show when={pendingCreate() && !busy()}>
              <p class={`${styles.formHint} ${styles.dialogFeedback}`} role="status">
                创建结果尚未确认。草稿已锁定，请重试原请求以确认结果，不会创建第二个 Bot。
              </p>
            </Show>
            <div class="dialog-actions">
              <Button class="secondary-button" type="button" disabled={frozen()} onClick={props.onClose}>
                取消
              </Button>
              <Button class="primary-button" type="submit" disabled={busy()}>
                <Show when={busy()}>
                  <Spinner />
                </Show>
                {busy() ? '正在保存…' : pendingCreate() ? '重试创建 Bot' : '保存 Bot'}
              </Button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function ProfileSelections(props: {
  label: string;
  inherit: boolean;
  onInherit: (value: boolean) => void;
  names: string[];
  selected: string[];
  onToggle: (value: string, checked: boolean) => void;
  disabled: boolean;
  empty: string;
}) {
  return (
    <section class={styles.selection} aria-label={props.label}>
      <div class={styles.selectionHeading}>
        <strong>{props.label}</strong>
        <CheckField
          label={`继承默认${props.label}`}
          checked={props.inherit}
          disabled={props.disabled}
          onChange={props.onInherit}
        >
          继承默认
        </CheckField>
      </div>
      <Show when={!props.inherit}>
        <ScrollArea class={styles.selectionOptions} aria-label={`${props.label}选项`} tabIndex={0}>
          <div class={styles.selectionGrid}>
            <For each={props.names} fallback={<p class="empty-copy">{props.empty}</p>}>
              {(name) => (
                <CheckField
                  label={name}
                  checked={props.selected.includes(name)}
                  disabled={props.disabled}
                  onChange={(checked) => props.onToggle(name, checked)}
                >
                  {name}
                </CheckField>
              )}
            </For>
          </div>
        </ScrollArea>
      </Show>
    </section>
  );
}

function ChannelDialog(props: {
  state: ChannelDialogState;
  bots: BotView[];
  onClose: () => void;
  onSaved: (channel: ChannelConfiguration) => void;
}) {
  const initial = channelDraft(props.state.channel, newId);
  const immutable = () => props.state.channel !== undefined;
  initial.botId = props.state.channel?.bot_id ?? props.state.botId;
  const [draft, setDraft] = createSignal(initial);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal('');
  const returnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  let request: AbortController | undefined;
  onCleanup(() => {
    request?.abort();
    restoreDialogFocus(returnFocus);
  });
  function update(patch: Partial<typeof initial>) {
    setDraft((current) => ({ ...current, ...patch }));
  }
  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (busy()) return;
    const active = new AbortController();
    request = active;
    setBusy(true);
    setError('');
    try {
      const channel = await saveChannel(channelValue(draft()), active.signal);
      active.signal.throwIfAborted();
      props.onSaved(channel);
    } catch (cause) {
      if (!active.signal.aborted) setError(requestError(cause));
    } finally {
      if (request === active) setBusy(false);
    }
  }
  return (
    <Dialog.Root
      open
      onOpenChange={(open) => !open && !busy() && props.onClose()}
      translations={{ dismiss: '关闭' }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content id="channel-dialog" class="dialog-content" data-layout="form" aria-modal="true">
          <form class={styles.dialogForm} onSubmit={save} aria-busy={busy()} noValidate>
            <div class="dialog-title-row">
              <Dialog.Title>{props.state.channel ? '编辑频道' : '新建频道'}</Dialog.Title>
              <Dialog.CloseButton class="icon-button" type="button" aria-label="关闭频道配置">
                <Icon name="close" />
              </Dialog.CloseButton>
            </div>
            <Dialog.Description class="sr-only">
              频道配置 Bot、传输方式和来源白名单。外部凭据只保存环境变量名。
            </Dialog.Description>
            <ScrollArea class={styles.dialogBody} tabIndex={0} aria-label="频道配置">
              <div class={styles.formGrid}>
                <SelectField
                  label="Bot"
                  fieldLabel="Bot"
                  value={draft().botId}
                  options={props.bots.map((bot) => ({ value: bot.id, label: botName(bot) }))}
                  disabled={busy() || immutable()}
                  onChange={(value) => update({ botId: value })}
                />
                <FormField
                  label="频道名称"
                  accessibleLabel="频道名称"
                  value={draft().name}
                  disabled={busy()}
                  onChange={(value) => update({ name: value })}
                >
                  <TextField.Input placeholder="例如 飞书项目群" />
                </FormField>
                <SelectField
                  label="传输"
                  fieldLabel="传输"
                  value={draft().kind}
                  options={[
                    { value: 'local', label: '本地' },
                    { value: 'feishu', label: '飞书 Webhook' },
                    { value: 'qq', label: 'QQ 官方 Bot' },
                    { value: 'weixin', label: '微信官方 Bot' },
                  ]}
                  disabled={busy() || immutable()}
                  onChange={(value) => update({ kind: value as ChannelKind })}
                />
                <FormField
                  label="会话标识"
                  accessibleLabel="会话标识"
                  value={draft().conversation}
                  readOnly={immutable()}
                  disabled={busy()}
                  onChange={(value) => update({ conversation: value })}
                >
                  <TextField.Input placeholder="必须与外部请求完全一致" />
                </FormField>
              </div>
              <Show when={immutable()}>
                <p class={styles.formHint}>
                  Bot、传输凭据和会话标识不可更改。更换需先删除旧频道，其投递记录和未完成回复路由也会删除。
                </p>
              </Show>
              <FormField
                label="允许的发送者"
                accessibleLabel="允许的发送者"
                value={draft().allowedSenders}
                disabled={busy()}
                onChange={(value) => update({ allowedSenders: value })}
              >
                <TextField.TextArea rows="3" spellcheck={false} />
              </FormField>
              <p class={styles.formHint}>
                每行一个发送者 ID
                或逗号分隔；不会使用最近会话或猜测的发送者。同一账号只应保留一个启用的频道配置。
              </p>
              <Show when={draft().kind === 'qq'}>
                <div class={styles.formGrid}>
                  <FormField
                    label="QQ App ID"
                    accessibleLabel="QQ App ID"
                    value={draft().appId}
                    readOnly={immutable()}
                    disabled={busy()}
                    onChange={(value) => update({ appId: value })}
                  >
                    <TextField.Input />
                  </FormField>
                  <FormField
                    label="QQ App Secret 环境变量"
                    accessibleLabel="QQ App Secret 环境变量"
                    value={draft().appSecretEnv}
                    readOnly={immutable()}
                    disabled={busy()}
                    onChange={(value) => update({ appSecretEnv: value })}
                  >
                    <TextField.Input placeholder="例如 QQ_BOT_SECRET" />
                  </FormField>
                </div>
                <p class={styles.formHint}>
                  会话填写 <code>c2c:OPENID</code> 或 <code>group:OPENID</code>。QQ 官方 Bot
                  使用原生长连接，不需要公网回调地址。
                </p>
              </Show>
              <Show when={draft().kind === 'weixin'}>
                <div class={styles.formGrid}>
                  <FormField
                    label="微信 Bot ID"
                    accessibleLabel="微信 Bot ID"
                    value={draft().botIdValue}
                    readOnly={immutable()}
                    disabled={busy()}
                    onChange={(value) => update({ botIdValue: value })}
                  >
                    <TextField.Input />
                  </FormField>
                  <FormField
                    label="Bot Token 环境变量"
                    accessibleLabel="微信 Bot Token 环境变量"
                    value={draft().botTokenEnv}
                    readOnly={immutable()}
                    disabled={busy()}
                    onChange={(value) => update({ botTokenEnv: value })}
                  >
                    <TextField.Input placeholder="例如 WEIXIN_BOT_TOKEN" />
                  </FormField>
                </div>
                <p class={styles.formHint}>
                  会话按用户 ID 精确匹配，发送者也必须在白名单内。微信官方 Bot
                  使用原生长连接，不需要公网回调地址。
                </p>
              </Show>
              <Show when={draft().kind === 'feishu'}>
                <div class={styles.formGrid}>
                  <FormField
                    label="App ID"
                    accessibleLabel="飞书 App ID"
                    value={draft().appId}
                    readOnly={immutable()}
                    disabled={busy()}
                    onChange={(value) => update({ appId: value })}
                  >
                    <TextField.Input />
                  </FormField>
                  <FormField
                    label="Bot open_id"
                    accessibleLabel="飞书 Bot open_id"
                    value={draft().botOpenId}
                    readOnly={immutable()}
                    disabled={busy()}
                    onChange={(value) => update({ botOpenId: value })}
                  >
                    <TextField.Input />
                  </FormField>
                  <FormField
                    label="App Secret 环境变量"
                    accessibleLabel="App Secret 环境变量"
                    value={draft().appSecretEnv}
                    readOnly={immutable()}
                    disabled={busy()}
                    onChange={(value) => update({ appSecretEnv: value })}
                  >
                    <TextField.Input placeholder="例如 FEISHU_BOT_SECRET" />
                  </FormField>
                  <FormField
                    label="Verification Token 环境变量"
                    accessibleLabel="Verification Token 环境变量"
                    value={draft().verificationTokenEnv}
                    readOnly={immutable()}
                    disabled={busy()}
                    onChange={(value) => update({ verificationTokenEnv: value })}
                  >
                    <TextField.Input placeholder="例如 FEISHU_VERIFICATION_TOKEN" />
                  </FormField>
                </div>
                <p class={styles.formHint}>
                  回调路径 <code>{channelCallback(draft().id)}</code>
                  。界面只保存环境变量名，不保存密钥；群聊仅在被 @ 时转发。
                </p>
              </Show>
              <CheckField
                class={styles.formCheck}
                label="启用频道"
                checked={draft().enabled}
                disabled={busy()}
                onChange={(value) => update({ enabled: value })}
              >
                启用频道
              </CheckField>
            </ScrollArea>
            <Show when={error()}>
              <p class={`form-error ${styles.dialogFeedback}`} role="alert">
                {error()}
              </p>
            </Show>
            <div class="dialog-actions">
              <Button class="secondary-button" type="button" disabled={busy()} onClick={props.onClose}>
                取消
              </Button>
              <Button class="primary-button" type="submit" disabled={busy()}>
                <Show when={busy()}>
                  <Spinner />
                </Show>
                {busy() ? '正在保存…' : '保存频道'}
              </Button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

/** Closing/unmounting a dialog returns focus unless another dialog has taken over. */
function restoreDialogFocus(target: HTMLElement | null) {
  queueMicrotask(() => {
    if (document.querySelector('[role="dialog"]')) return;
    const destination =
      target?.isConnected && target.checkVisibility() ? target : document.getElementById('main-content');
    destination?.focus({ preventScroll: true });
  });
}

function ConfirmAction(props: {
  title: string;
  description: string;
  confirmLabel: string;
  cancelLabel?: string;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  return (
    <AlertDialog.Root
      open
      onOpenChange={(open) => !open && !props.busy && props.onCancel()}
      translations={{ dismiss: '取消' }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay class="dialog-overlay" />
        <AlertDialog.Content class="dialog-content" aria-modal="true">
          <AlertDialog.Title>{props.title}</AlertDialog.Title>
          <AlertDialog.Description class="empty-copy">{props.description}</AlertDialog.Description>
          <div class="dialog-actions">
            <AlertDialog.CloseButton class="secondary-button" type="button" disabled={props.busy}>
              {props.cancelLabel ?? '取消'}
            </AlertDialog.CloseButton>
            <Button
              class="secondary-button danger-text"
              type="button"
              disabled={props.busy}
              onClick={props.onConfirm}
            >
              <Show when={props.busy}>
                <Spinner />
              </Show>
              {props.confirmLabel}
            </Button>
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
