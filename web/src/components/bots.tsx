import { createDelayedLoading } from '../delayed-loading';
import * as AlertDialog from '@kobalte/core/alert-dialog';
import * as Dialog from '@kobalte/core/dialog';
import { Button } from '@kobalte/core/button';
import { TextField } from '@kobalte/core/text-field';
import { v4 as newId } from 'uuid';
import {
  createContext,
  createEffect,
  createMemo,
  createSignal,
  For,
  on,
  onCleanup,
  Show,
  useContext,
  type JSX,
} from 'solid-js';
import { ApiError, errorDetails } from '../api';
import { formatLocalTime } from '../time';
import {
  botEnabled,
  botModel,
  botName,
  botRevision,
  createBot,
  deleteBot,
  deliveryLabels,
  deliveryNeedsWarning,
  deliveryRetryable,
  loadBot,
  loadBotForSession,
  loadBots,
  loadChannels,
  loadDeliveries,
  mergeBotFacts,
  retryDelivery,
  setBotRunning,
  uniqueNames,
  updateBot,
  upsertBot,
  type BotConfigurationInput,
  type BotProfile,
  type BotThread,
  type BotView,
  type ChannelConfiguration,
  type ChannelDelivery,
} from '../bots-api';
import { facts, header, isRunning, phaseLabel, projectName, projects, sessionChildren, ui } from '../store';
import { actions } from '../actions';
import { subscriptions } from '../subscriptions';
import { SelectField } from './select-field';
import { CheckField } from './check-field';
import { FormField } from './form-field';
import { Icon, Spinner } from './icon';
import { IconButton } from './icon-button';
import { ScrollArea } from './scroll-area';
import styles from './bots.module.css';
import { BotAccounts } from './bot-settings';
import { BotSchedules } from './bot-schedules';

type BotDialogState = ({ kind: 'create' } | { kind: 'edit'; bot: BotView }) & { opener: HTMLElement };

type ConfirmTarget = { kind: 'bot'; bot: BotView } | { kind: 'thread'; thread: BotThread };

function requestError(cause: unknown) {
  return errorDetails(cause).message;
}

function workspaceLabel(workspace: BotView['workspace']) {
  return workspace.name?.trim() || workspace.directory;
}

function botStatus(bot: BotView) {
  if (!botEnabled(bot)) return '已停用';
  if (isRunning(bot.session)) return phaseLabel(bot.session);
  return '空闲';
}

function channelTransportLabel(channel: ChannelConfiguration) {
  switch (channel.transport.kind) {
    case 'feishu':
      return '飞书长连接';
    case 'qq':
      return 'QQ';
    case 'weixin':
      return '微信';
  }
}

function channelName(channels: readonly ChannelConfiguration[], id: string) {
  return channels.find((channel) => channel.id === id)?.name ?? id;
}

function confirmDescription(target: ConfirmTarget) {
  if (target.kind === 'thread')
    return `永久删除外部会话「${target.thread.name}」及其历史、频道绑定与投递记录？不会删除 Bot 或其他会话；已在发送的消息可能仍会送达。`;
  return `删除「${botName(target.bot)}」及其频道账号？Bot 的会话及子 Agent 记录将被永久删除。已经开始的平台发送可能仍会完成。`;
}

function createBotManagement(active: () => boolean) {
  const [bots, setBots] = createSignal<BotView[]>([]);
  const [channels, setChannels] = createSignal<ChannelConfiguration[]>([]);
  const [listLoading, setListLoading] = createSignal(false);
  const [listError, setListError] = createSignal('');
  const [channelsLoading, setChannelsLoading] = createSignal(false);
  const [channelsError, setChannelsError] = createSignal('');
  const [loaded, setLoaded] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal('');
  const [message, setMessage] = createSignal('');
  const [dialog, setDialog] = createSignal<BotDialogState | null>(null);
  const [confirm, setConfirm] = createSignal<ConfirmTarget | null>(null);
  let request: AbortController | undefined;
  let listRequest: AbortController | undefined;
  let channelRequest: AbortController | undefined;
  const configRequests = new Map<string, AbortController>();
  const configFailures = new Set<string>();
  const workspaceObservations = new Map<string, ReturnType<typeof subscriptions.retain>>();
  onCleanup(() => {
    request?.abort();
    listRequest?.abort();
    channelRequest?.abort();
    for (const active of configRequests.values()) active.abort();
    for (const observation of workspaceObservations.values()) observation.release();
    workspaceObservations.clear();
  });

  async function load() {
    listRequest?.abort();
    const request = new AbortController();
    listRequest = request;
    configFailures.clear();
    setListLoading(true);
    setListError('');
    try {
      const data = await loadBots(request.signal);
      request.signal.throwIfAborted();
      setBots((current) => data.bots.reduceRight((items, bot) => upsertBot(items, bot), current));
      setLoaded(true);
    } catch (cause) {
      if (!request.signal.aborted) setListError(requestError(cause));
    } finally {
      if (listRequest === request) {
        listRequest = undefined;
        setListLoading(false);
      }
    }
  }
  createEffect(
    on(active, (enabled) => {
      if (enabled) {
        void load();
        void refreshChannels();
        return;
      }
      listRequest?.abort();
      channelRequest?.abort();
      setBots([]);
      setLoaded(false);
      setChannels([]);
      setDialog(null);
      setConfirm(null);
      setMessage('');
      setError('');
    }),
  );

  async function refreshChannels() {
    channelRequest?.abort();
    const request = new AbortController();
    channelRequest = request;
    setChannelsLoading(true);
    setChannelsError('');
    try {
      const data = await loadChannels(request.signal);
      request.signal.throwIfAborted();
      setChannels(data);
    } catch (cause) {
      if (!request.signal.aborted) setChannelsError(requestError(cause));
    } finally {
      if (channelRequest === request) {
        channelRequest = undefined;
        setChannelsLoading(false);
      }
    }
  }

  const liveBots = createMemo(() => {
    projects.version();
    return bots()
      .filter((bot) => facts.sessionPresence(bot.session.id) !== 'deleted')
      .map((bot) => ({
        ...mergeBotFacts(bot, facts.sessions.get(bot.session.id)),
        threads: bot.threads.flatMap((thread) => {
          if (facts.sessionPresence(thread.session_id) === 'deleted') return [];
          const title = facts.sessions.get(thread.session_id)?.title;
          return [title ? { ...thread, name: title } : thread];
        }),
      }));
  });
  const ids = createMemo(() => liveBots().map((bot) => bot.session.id));
  const find = (id: string) => liveBots().find((bot) => bot.session.id === id);
  const projectChoices = createMemo(() => {
    projects.version();
    return ui.projects.map((project) => ({ value: project.id, label: projectName(project) }));
  });

  // Bot sessions stay out of the business project tree, so observe their own workspaces here.
  createEffect(() => {
    const workspaces = new Set(active() && loaded() ? liveBots().map((bot) => bot.workspace.id) : []);
    for (const [id, observation] of workspaceObservations)
      if (!workspaces.has(id)) {
        observation.release();
        workspaceObservations.delete(id);
      }
    for (const id of workspaces) {
      if (workspaceObservations.has(id)) continue;
      const observation = subscriptions.retain({ kind: 'project', project_id: id });
      workspaceObservations.set(id, observation);
      void observation.ready.catch((cause: unknown) => {
        if (workspaceObservations.get(id) === observation) setListError(requestError(cause));
      });
    }
  });

  function deleted(id: string) {
    return facts.sessionPresence(id) === 'deleted';
  }

  // REST owns editable config only. New membership arrives through the shared project observation.
  createEffect(() => {
    if (!active() || !subscriptions.isReady({ kind: 'projects' })) {
      for (const active of configRequests.values()) active.abort();
      configRequests.clear();
      configFailures.clear();
      return;
    }
    projects.version();
    if (!loaded()) return;
    const configured = new Set(
      bots().flatMap((bot) => [bot.session.id, ...bot.threads.map((thread) => thread.session_id)]),
    );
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
        .catch((cause: unknown) => {
          if (!(cause instanceof ApiError) || cause.status !== 404) throw cause;
          return loadBotForSession(id, active.signal);
        })
        .then((bot) => {
          active.signal.throwIfAborted();
          if (configRequests.get(id) !== active || deleted(id)) return;
          setBots((current) => upsertBot(current, bot));
          if (bot.session.id !== id) void refreshChannels();
        })
        .catch((cause: unknown) => {
          if (!active.signal.aborted && configRequests.get(id) === active) {
            configFailures.add(id);
            setListError(requestError(cause));
          }
        })
        .finally(() => {
          if (configRequests.get(id) === active) configRequests.delete(id);
        });
    }
  });
  createEffect(() => {
    projects.version();
    const editing = dialog();
    if (editing?.kind === 'edit' && deleted(editing.bot.session.id)) setDialog(null);
    const target = confirm();
    if (target) {
      const id = target.kind === 'bot' ? target.bot.session.id : target.thread.session_id;
      if (deleted(id)) setConfirm(null);
    }
  });

  function saved(bot: BotView) {
    setBots((current) => upsertBot(current, bot));
    setError('');
    setMessage('Bot 配置已保存。');
  }

  async function toggleBot(bot: BotView, action: 'resume' | 'pause') {
    if (busy()) return;
    const active = new AbortController();
    request = active;
    setBusy(true);
    setError('');
    setMessage('');
    try {
      const result = await setBotRunning(bot.session.id, action, active.signal);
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
        const bot = target.bot;
        const live = facts.sessions.get(bot.session.id);
        const revision = mergeBotFacts(bot, live).session.revision;
        await deleteBot(bot.session.id, botRevision(revision), active.signal);
        active.signal.throwIfAborted();
        // Keep the paired config until RPC removes membership; a response-first DELETE must not
        // rediscover its still-observed Session and issue a doomed config GET.
        setMessage(`Bot「${botName(target.bot)}」已删除。`);
      } else {
        await actions.deleteSession(target.thread.session_id);
        active.signal.throwIfAborted();
        // RPC owns member removal. Clear only the deleted thread's local channel.
        setChannels((current) => current.filter((channel) => channel.bot_id !== target.thread.session_id));
        setMessage(`外部会话「${target.thread.name}」已删除。`);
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

  return {
    ids,
    find,
    loaded,
    listLoading,
    listError,
    load,
    refreshChannels,
    channels,
    channelsLoading,
    channelsError,
    busy,
    error,
    message,
    setDialog,
    setConfirm,
    toggleBot,
    dialogs: () => (
      <>
        <Show when={dialog()}>
          {(state) => (
            <BotDialog
              state={state()}
              projects={projectChoices()}
              onClose={() => setDialog(null)}
              onSaved={(bot) => {
                const creating = state().kind === 'create';
                setDialog(null);
                saved(bot);
                if (creating) actions.openBot(bot.workspace, bot.session.id);
              }}
            />
          )}
        </Show>
        <Show when={confirm()}>
          {(target) => (
            <ConfirmAction
              title={target().kind === 'bot' ? '删除 Bot' : '删除外部会话'}
              description={confirmDescription(target())}
              confirmLabel="删除"
              busy={busy()}
              onCancel={() => setConfirm(null)}
              onConfirm={() => void remove(target())}
            />
          )}
        </Show>
      </>
    ),
  };
}

const BotContext = createContext<ReturnType<typeof createBotManagement>>();
export const useBots = () => useContext(BotContext)!;

export function BotManagement(props: { active: boolean; children: JSX.Element }) {
  const management = createBotManagement(() => props.active);
  return (
    <BotContext.Provider value={management}>
      {props.children}
      {management.dialogs()}
    </BotContext.Provider>
  );
}

export function BotInformation(props: { botId: string; sessionRootId: string }) {
  const manager = useBots();
  const channelsPending = () => manager.listLoading() || manager.channelsLoading();
  const visibleChannelsLoading = createDelayedLoading(channelsPending);
  const externalRoot = createMemo(() =>
    props.sessionRootId !== props.botId ? props.sessionRootId : undefined,
  );
  return (
    <>
      <Show when={externalRoot()} keyed fallback={<WebBotInformation botId={props.botId} />}>
        {(sessionRootId) => {
          const thread = () =>
            manager.find(props.botId)?.threads.find((item) => item.session_id === sessionRootId);
          const channel = () =>
            manager
              .channels()
              .find((item) => item.id === thread()?.channel_id && item.bot_id === sessionRootId);
          return (
            <section class={styles.information} aria-label="外部会话详情">
              <div class={styles.detailHeading}>
                <div class={styles.detailTitle}>
                  <h2>{thread()?.name ?? '外部会话'}</h2>
                  <span>网页只读</span>
                </div>
                <Show when={thread()}>
                  {(current) => (
                    <IconButton
                      aria-label="删除外部会话"
                      tooltip="删除外部会话"
                      class="icon-button danger-text"
                      disabled={manager.busy()}
                      onClick={() => manager.setConfirm({ kind: 'thread', thread: current() })}
                    >
                      <Icon name="trash" />
                    </IconButton>
                  )}
                </Show>
              </div>
              <Show when={manager.error()}>
                <p class="form-error" role="alert">
                  {manager.error()}
                </p>
              </Show>
              <Show
                when={channel()}
                fallback={
                  <Show when={!manager.channelsError() && (!channelsPending() || visibleChannelsLoading())}>
                    <p class={styles.note} role="status">
                      {channelsPending() ? '正在加载回复去向…' : '当前回复去向不可用。'}
                    </p>
                  </Show>
                }
              >
                {(current) => (
                  <dl class={styles.meta}>
                    <div>
                      <dt>频道</dt>
                      <dd>
                        {current().name} · {channelTransportLabel(current())}
                      </dd>
                    </div>
                    <div>
                      <dt>固定回复去向</dt>
                      <dd>{current().conversation}</dd>
                    </div>
                    <div>
                      <dt>最近收到</dt>
                      <dd>
                        <Show when={thread()?.last_received_at} fallback="尚未收到">
                          {(timestamp) => (
                            <time dateTime={timestamp()}>{formatLocalTime(new Date(timestamp()))}</time>
                          )}
                        </Show>
                      </dd>
                    </div>
                  </dl>
                )}
              </Show>
              <Show when={manager.channelsError()}>
                <p class="form-error" role="alert">
                  {manager.channelsError()}
                </p>
                <Button class="text-button" onClick={() => void manager.refreshChannels()}>
                  重试加载频道
                </Button>
              </Show>
              <Show when={thread()?.channel_id} keyed>
                {(channelId) => (
                  <BotDeliveries
                    botId={sessionRootId}
                    channelId={channelId}
                    channels={channel() ? [channel()!] : []}
                  />
                )}
              </Show>
            </section>
          );
        }}
      </Show>
      <Show when={manager.find(props.botId)?.session.id} keyed>
        {(botId) => (
          <>
            <BotAccounts botId={botId} />
            <BotSchedules botId={botId} />
          </>
        )}
      </Show>
    </>
  );
}

function WebBotInformation(props: { botId: string }) {
  const manager = useBots();
  const bot = () => manager.find(props.botId);
  return (
    <section class={styles.information} aria-label="Bot 详情">
      <Show when={bot()}>
        {(current) => (
          <>
            <div class={styles.detailHeading}>
              <div class={styles.detailTitle}>
                <h2>Bot 配置</h2>
                <span>{botStatus(current())}</span>
              </div>
              <div class={styles.detailActions}>
                <Button
                  class="secondary-button"
                  type="button"
                  aria-label={botEnabled(current()) ? '暂停 Bot' : '恢复 Bot'}
                  disabled={manager.busy()}
                  onClick={() =>
                    void manager.toggleBot(current(), botEnabled(current()) ? 'pause' : 'resume')
                  }
                >
                  <Icon name={botEnabled(current()) ? 'stop' : 'send'} />
                  {botEnabled(current()) ? '暂停' : '恢复'}
                </Button>
                <IconButton
                  class="icon-button"
                  aria-label="编辑 Bot 配置"
                  tooltip="编辑 Bot 配置"
                  disabled={manager.busy()}
                  onClick={(event) =>
                    manager.setDialog({ kind: 'edit', bot: current(), opener: event.currentTarget })
                  }
                >
                  <Icon name="pencil" />
                </IconButton>
                <IconButton
                  class="icon-button danger-text"
                  aria-label="删除 Bot"
                  tooltip={current().threads.length ? '请先删除外部会话' : '删除 Bot'}
                  disabled={manager.busy() || current().threads.length > 0}
                  onClick={() => manager.setConfirm({ kind: 'bot', bot: current() })}
                >
                  <Icon name="trash" />
                </IconButton>
              </div>
            </div>
            <Show when={manager.error()}>
              <p class="form-error" role="alert">
                {manager.error()}
              </p>
            </Show>
            <Show when={manager.message()}>
              <p class={styles.success} role="status">
                {manager.message()}
              </p>
            </Show>
            <BotOverview bot={current()} />
          </>
        )}
      </Show>
    </section>
  );
}

function BotOverview(props: { bot: BotView }) {
  const children = () => sessionChildren(props.bot.session.id).length;
  const projectNames = createMemo(() => {
    projects.version();
    return props.bot.configuration.allowed_projects.map(
      (id) => ui.projects.find((project) => project.id === id)?.name || id,
    );
  });
  return (
    <>
      <dl class={styles.meta}>
        <div>
          <dt>工作区</dt>
          <dd title={props.bot.workspace.directory}>{workspaceLabel(props.bot.workspace)}</dd>
        </div>
        <div>
          <dt>模型</dt>
          <dd title={`当前解析模型：${props.bot.session.model}`}>{botModel(props.bot) ?? '跟随普通默认'}</dd>
        </div>
        <div>
          <dt>子 Agent</dt>
          <dd>{children()}</dd>
        </div>
        <div>
          <dt>额外项目</dt>
          <dd title={projectNames().join('、')}>
            {projectNames().length ? projectNames().join('、') : '无；自身工作区始终可用'}
          </dd>
        </div>
      </dl>
      <p class={styles.note}>
        委派项目限制这个 Bot 可发现的业务项目范围；自身工作区始终可用。Bot
        的工具仍可读取绝对路径和工作区外路径，因此这里不是文件系统沙箱。
      </p>
      <BotProfileSummary profile={props.bot.configuration.profile} />
    </>
  );
}

const profileResources = [
  { key: 'tools', label: '工具' },
  { key: 'skills', label: '技能' },
  { key: 'mcp_servers', label: 'MCP 服务' },
] as const;

function BotProfileSummary(props: { profile: BotProfile }) {
  return (
    <section class={styles.section} aria-label="Bot Profile">
      <div class={styles.sectionHeading}>
        <h3>Bot Profile</h3>
        <span>内置 · 只读</span>
      </div>
      <dl class={styles.meta}>
        <div>
          <dt>描述</dt>
          <dd class={styles.profilePreview}>{props.profile.description || '无'}</dd>
        </div>
        <div>
          <dt>指令</dt>
          <dd class={styles.profilePreview}>{props.profile.instructions || '无'}</dd>
        </div>
        <For each={profileResources}>
          {(resource) => (
            <div>
              <dt>{resource.label}</dt>
              <dd class={styles.profilePreview}>{props.profile[resource.key].join('、') || '无'}</dd>
            </div>
          )}
        </For>
      </dl>
    </section>
  );
}

function BotDeliveries(props: { botId: string; channelId?: string; channels: ChannelConfiguration[] }) {
  const selectedBotId = createMemo(() => props.botId);
  const [items, setItems] = createSignal<ChannelDelivery[]>([]);
  const [loading, setLoading] = createSignal(false);
  const [loaded, setLoaded] = createSignal(false);
  const visibleLoading = createDelayedLoading(() => loading() && !loaded());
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
      const page = result.items.filter((item) => !props.channelId || item.channel_id === props.channelId);
      setItems((current) =>
        more ? [...current, ...page.filter((item) => !current.some((old) => old.id === item.id))] : page,
      );
      setNext(result.next);
      setLoaded(true);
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
      setLoaded(false);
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
      <Show when={visibleLoading()}>
        <p class={styles.loadingMessage}>
          <Spinner />
          正在加载投递记录…
        </p>
      </Show>
      <div class={styles.deliveryList}>
        <For
          each={items()}
          fallback={
            <Show when={loaded() && !error()}>
              <p class="empty-copy">还没有投递记录。</p>
            </Show>
          }
        >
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
  projects: { value: string; label: string }[];
  onClose: () => void;
  onSaved: (bot: BotView) => void;
}) {
  const state = props.state;
  const editing = state.kind === 'edit' ? state.bot : null;
  const configuration = editing?.configuration;
  const revision = editing ? botRevision(editing.configRevision) : null;
  const workspaceId = editing?.workspace.id ?? null;
  const [name, setName] = createSignal(configuration?.name ?? '协作 Bot');
  const [model, setModel] = createSignal(configuration?.model ?? '');
  const [enabled, setEnabled] = createSignal(configuration?.enabled ?? true);
  const [allowedProjects, setAllowedProjects] = createSignal([...(configuration?.allowed_projects ?? [])]);
  const [pendingCreate, setPendingCreate] = createSignal<{
    id: string;
    config: BotConfigurationInput;
  } | null>(null);
  const frozen = () => busy() || pendingCreate() !== null;
  const [busy, setBusy] = createSignal(false);
  const visibleBusy = createDelayedLoading(busy);
  const [error, setError] = createSignal('');
  const returnFocus = state.opener;
  let saveRequest: AbortController | undefined;
  onCleanup(() => {
    saveRequest?.abort();
    restoreDialogFocus(returnFocus);
  });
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
  const projectOptions = createMemo(() => {
    projects.version();
    const options = props.projects.filter((project) => project.value !== workspaceId);
    for (const id of allowedProjects())
      if (id !== workspaceId && !options.some((project) => project.value === id))
        options.push({ value: id, label: id });
    return options;
  });
  function toggled(values: string[], value: string, checked: boolean) {
    return checked ? [...values, value] : values.filter((item) => item !== value);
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
      const value: BotConfigurationInput = pending?.config ?? {
        name: name().trim(),
        model: model().trim() || null,
        allowed_projects: uniqueNames(allowedProjects()).filter((id) => id !== workspaceId),
        enabled: enabled(),
      };
      if (!value.name) throw new Error('Bot 名称不能为空。');
      if (state.kind === 'create') {
        const creation = pending ?? { id: newId(), config: value };
        setPendingCreate(creation);
        const bot = await createBot(creation.id, creation.config, active.signal);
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
              Bot 使用宿主托管的工作区。配置名称、模型、启用状态和额外项目。
            </Dialog.Description>
            <ScrollArea class={styles.dialogBody} tabIndex={0} aria-label="Bot 配置">
              <div class={styles.formGrid}>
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
              <Show when={editing}>
                {(bot) => (
                  <p class={styles.formHint}>
                    工作区：{workspaceLabel(bot().workspace)} · 自身资源始终可用。
                  </p>
                )}
              </Show>
              <ResourceSelections
                label="额外项目"
                options={projectOptions()}
                selected={allowedProjects()}
                onToggle={(value, checked) =>
                  setAllowedProjects((current) => toggled(current, value, checked))
                }
                disabled={frozen()}
                empty="没有可委派的业务项目。"
                hint="自身工作区始终可用；额外项目为空不会扩大权限。工具仍可访问绝对路径和工作区外路径。"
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
                <Show when={visibleBusy()}>
                  <Spinner />
                </Show>
                {visibleBusy() ? '正在保存…' : pendingCreate() ? '重试创建 Bot' : '保存 Bot'}
              </Button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function ResourceSelections(props: {
  label: string;
  options: { value: string; label: string }[];
  selected: string[];
  onToggle: (value: string, checked: boolean) => void;
  disabled: boolean;
  empty: string;
  hint?: string;
}) {
  return (
    <section class={styles.selection} aria-label={props.label}>
      <div class={styles.selectionHeading}>
        <strong>{props.label}</strong>
      </div>
      <Show when={props.hint}>
        <p class={styles.formHint}>{props.hint}</p>
      </Show>
      <ScrollArea class={styles.selectionOptions} aria-label={`${props.label}选项`} tabIndex={0}>
        <div class={styles.selectionGrid}>
          <For
            each={props.options.map((option) => option.value)}
            fallback={<p class="empty-copy">{props.empty}</p>}
          >
            {(value) => {
              const option = () => props.options.find((item) => item.value === value)!;
              const selected = () => props.selected.includes(value);
              return (
                <CheckField
                  label={option().label}
                  checked={selected()}
                  disabled={props.disabled}
                  onChange={(checked) => props.onToggle(value, checked)}
                >
                  {option().label}
                </CheckField>
              );
            }}
          </For>
        </div>
      </ScrollArea>
    </section>
  );
}

/** Closing/unmounting a dialog returns focus unless another dialog has taken over. */
function restoreDialogFocus(target: HTMLElement | null) {
  queueMicrotask(() => {
    const openDialogs = [...document.querySelectorAll<HTMLElement>('[role="dialog"]')];
    if (openDialogs.some((dialog) => dialog.checkVisibility() && (!target || !dialog.contains(target))))
      return;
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
  const visibleBusy = createDelayedLoading(() => props.busy);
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
              <Show when={visibleBusy()}>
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
