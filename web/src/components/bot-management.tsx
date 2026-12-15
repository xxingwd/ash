import { Button } from '@kobalte/core/button';
import { TextField } from '@kobalte/core/text-field';
import { createEffect, createMemo, createSignal, For, on, onCleanup, Show, type Accessor } from 'solid-js';
import { v4 as newId } from 'uuid';
import { errorDetails } from '../api';
import { createDelayedLoading } from '../delayed-loading';
import {
  createBot,
  deleteBot,
  listBots,
  presentBot,
  readBot,
  setBotEnabled,
  updateBot,
  type BotView,
  type BotSessionFact,
  type BotSettings,
} from '../bot-management';
import { preserveListMoves } from '../list-moves';
import type { Models, Project } from '../protocol';
import { SessionStatus } from './session-status';
import { BotList, BotListRow } from './bot-list';
import {
  BotEditorDialog,
  BotFormGrid,
  BotOverviewFields,
  BotOverviewLayout,
  ResourceSelections,
  restoreDialogFocus,
} from './bots';
import { CheckField } from './check-field';
import { ConfirmDialog } from './confirm-dialog';
import { BotSchedulePanel } from './bot-schedule-panel';
import { FormField } from './form-field';
import { Icon } from './icon';
import { IconButton } from './icon-button';
import { SelectField } from './select-field';

type Editor = { id: string; revision: string | null; config: BotSettings };
type Deletion = { bot: BotView; opener: HTMLElement };

export function createBotManagement(props: {
  connection: Accessor<number | undefined>;
  instance: () => string;
  botVersion: Accessor<number | undefined>;
  facts: Accessor<readonly BotSessionFact[]>;
  scheduleVersion: (id: string) => string | undefined;
  detail: Accessor<BotSessionFact | undefined>;
  projects: Accessor<readonly Project[]>;
  models: Accessor<Models | undefined>;
  onDeleted: (id: string) => void;
  onCreated?: (id: string) => void;
}) {
  const [rows, setBots] = createSignal<BotView[]>();
  const [confirmed, setConfirmed] = createSignal<number>();
  const facts = createMemo(() => new Map(props.facts().map((row) => [row.session.id, row])));
  const bots = createMemo(() =>
    rows()?.map((bot) => presentBot(bot, facts().get(bot.session.id) ?? props.detail())),
  );
  const [editing, edit] = createSignal<Editor>();
  const [uncertain, setUncertain] = createSignal<Editor>();
  const [loading, setLoading] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [listError, reportList] = createSignal('');
  const [actionError, reportAction] = createSignal('');
  const [deleteTarget, setDeleteTarget] = createSignal<Deletion>();
  const [deleteError, reportDelete] = createSignal('');
  const [deleteBlocked, setDeleteBlocked] = createSignal<ReadonlySet<string>>(new Set());
  let lease: AbortController | undefined;
  let instance: string | undefined;
  let attempted: string | undefined;
  let requestedVersion: number | undefined;
  let editorOpener: HTMLElement | null = null;
  let deleteOpener: HTMLElement | null = null;
  const current = (request: AbortController) => lease === request && !request.signal.aborted;
  const busy = () => props.connection() === undefined || loading() || saving();
  const blocked = () => busy() || props.botVersion() === undefined || confirmed() !== props.botVersion();
  const find = (id: string | undefined) => bots()?.find((bot) => bot.session.id === id);
  const stale = (bot: BotView) => {
    const live = props.detail();
    return live?.session.id === bot.session.id && BigInt(live.revision) > BigInt(bot.revision);
  };
  const ids = createMemo(() => bots()?.map((bot) => bot.session.id) ?? []);
  async function refresh(explicit = false) {
    const request = lease;
    const version = props.botVersion();
    if (!request || version === undefined || busy()) return;
    requestedVersion = version;
    setLoading(true);
    reportList('');
    try {
      const { bots: rows } = await listBots(request.signal);
      if (!current(request)) return;
      const prior = bots();
      setBots(rows);
      setConfirmed(version);
      for (const bot of prior ?? []) {
        const id = bot.session.id;
        if (!rows.some((row) => row.session.id === id)) props.onDeleted(id);
      }
      if (explicit) {
        setDeleteBlocked(new Set<string>());
        attempted = undefined;
      }
    } catch (issue) {
      if (current(request)) reportList(errorDetails(issue).message);
    } finally {
      if (current(request)) setLoading(false);
    }
  }
  createEffect(
    on(props.connection, (epoch) => {
      setLoading(false);
      setSaving(false);
      setConfirmed(undefined);
      attempted = undefined;
      requestedVersion = undefined;
      if (epoch === undefined) return;
      if (instance !== props.instance()) {
        instance = props.instance();
        setBots(undefined);
        edit(undefined);
        setUncertain(undefined);
        setDeleteTarget(undefined);
        setDeleteBlocked(new Set<string>());
      }
      const request = new AbortController();
      lease = request;
      onCleanup(() => {
        lease = undefined;
        request.abort();
      });
    }),
  );

  // A new catalog cut or committed Bot mutation invalidates the REST list.
  createEffect(() => {
    const version = props.botVersion();
    if (version !== undefined && !busy() && requestedVersion !== version) void refresh();
  });

  // A newer selected watch revision invalidates the REST configuration of that
  // known Bot only. Runtime-only changes require no further HTTP reads.
  createEffect(() => {
    const live = props.detail();
    if (!live || blocked()) return;
    const bot = rows()?.find((row) => row.session.id === live.session.id);
    if (!bot || !stale(bot)) return;
    const key = `${live.session.id}:${live.revision}`;
    const request = lease;
    if (!request || attempted === key) return;
    attempted = key;
    setLoading(true);
    void readBot(live.session.id, request.signal)
      .then((row) => {
        if (current(request)) install(row);
      })
      .catch((issue: unknown) => {
        if (current(request)) reportList(errorDetails(issue).message);
      })
      .finally(() => {
        if (current(request)) setLoading(false);
      });
  });

  function begin(opener: HTMLElement, bot?: BotView) {
    if (blocked() || editing() || deleteTarget() || (bot && stale(bot))) return;
    editorOpener = opener;
    reportAction('');
    if (bot) {
      const { name, model, allowed_projects, enabled } = bot.configuration;
      edit({
        id: bot.session.id,
        revision: bot.revision,
        config: { name, model, allowed_projects, enabled },
      });
    } else {
      edit(
        uncertain() ?? {
          id: newId(),
          revision: null,
          config: { name: '协作 Bot', model: null, allowed_projects: [], enabled: true },
        },
      );
    }
  }
  function closeEditor() {
    if (saving()) return;
    edit(undefined);
    reportAction('');
    restoreDialogFocus(editorOpener);
    editorOpener = null;
  }
  const frozen = () => !!uncertain() && editing()?.id === uncertain()?.id;
  const patch = (config: Partial<BotSettings>) => {
    if (!blocked() && !frozen())
      edit((draft) => draft && { ...draft, config: { ...draft.config, ...config } });
  };
  function install(updated: BotView) {
    const id = updated.session.id;
    setBots((prior) =>
      prior?.some((bot) => bot.session.id === id)
        ? prior.map((bot) => (bot.session.id === id ? updated : bot))
        : [...(prior ?? []), updated],
    );
  }
  async function mutate(
    run: (signal: AbortSignal) => Promise<BotView>,
    done?: (row: BotView) => void,
    pendingCreate?: Editor,
  ) {
    const request = lease;
    if (!request || blocked()) return;
    const previous = uncertain();
    if (pendingCreate) setUncertain(pendingCreate);
    setSaving(true);
    reportAction('');
    try {
      const row = await run(request.signal);
      if (!current(request)) return;
      if (pendingCreate) setUncertain(undefined);
      install(row);
      setSaving(false);
      done?.(row);
    } catch (issue) {
      if (!current(request)) return;
      const error = errorDetails(issue);
      if (pendingCreate && error.status > 0 && error.status < 500) setUncertain(previous);
      reportAction(error.status === 409 ? `${error.message}；请刷新列表后重新打开设置。` : error.message);
    } finally {
      if (current(request)) setSaving(false);
    }
  }
  function toggle(bot: BotView) {
    if (editing() || deleteTarget() || stale(bot)) return;
    void mutate((signal) => setBotEnabled(bot.session.id, !bot.configuration.enabled, signal));
  }
  function askDelete(bot: BotView, opener: HTMLElement) {
    if (blocked() || bot.configuration.enabled || stale(bot) || deleteBlocked().has(bot.session.id)) return;
    reportDelete('');
    deleteOpener = opener;
    setDeleteTarget({ bot, opener });
  }
  function canConfirmDelete() {
    const target = deleteTarget()?.bot;
    if (!target) return false;
    const latest = find(target.session.id);
    return (
      !!latest &&
      !latest.configuration.enabled &&
      !stale(latest) &&
      latest.revision === target.revision &&
      !deleteBlocked().has(target.session.id)
    );
  }
  async function remove() {
    const target = deleteTarget()?.bot;
    const request = lease;
    if (!target || !request || blocked() || !canConfirmDelete()) return;
    const id = target.session.id;
    setSaving(true);
    reportDelete('');
    try {
      await deleteBot(id, target.revision, request.signal);
      if (!current(request)) return;
      setBots((rows) => rows?.filter((entry) => entry.session.id !== id));
      setSaving(false);
      setDeleteTarget(undefined);
      props.onDeleted(id);
    } catch (issue) {
      if (!current(request)) return;
      setDeleteBlocked((ids) => new Set([...ids, id]));
      reportDelete(`${errorDetails(issue).message}；请关闭确认窗口并刷新列表后再试。`);
    } finally {
      if (current(request)) setSaving(false);
    }
  }
  function save(event: SubmitEvent) {
    event.preventDefault();
    const draft = editing();
    if (!draft || !draft.config.name.trim()) return;
    const payload = { ...draft, config: { ...draft.config, name: draft.config.name.trim() } };
    const revision = payload.revision;
    if (revision === null)
      void mutate(
        (signal) => createBot(payload.id, payload.config, signal),
        (bot) => {
          closeEditor();
          props.onCreated?.(bot.session.id);
        },
        payload,
      );
    else void mutate((signal) => updateBot(payload.id, payload.config, revision, signal), closeEditor);
  }
  const restoreDeleteFocus = () => {
    restoreDialogFocus(deleteOpener);
    deleteOpener = null;
  };
  return {
    projects: props.projects,
    models: props.models,
    scheduleVersion: props.scheduleVersion,
    find,
    ids,
    bots,
    loading,
    saving,
    blocked,
    busy,
    stale,
    canConfirmDelete,
    listError,
    actionError,
    refresh,
    begin,
    editing,
    closeEditor,
    frozen,
    patch,
    toggle,
    save,
    deleteTarget,
    deleteError: () =>
      deleteError() ||
      (deleteTarget() && !canConfirmDelete() ? 'Bot 已变化，请关闭确认窗口后重新检查。' : ''),
    deleteBlocked,
    askDelete,
    remove,
    restoreDeleteFocus,
    closeDelete: () => setDeleteTarget(undefined),
  };
}

type Manager = ReturnType<typeof createBotManagement>;

export function BotMenu(props: {
  manager: Manager;
  selectedId?: string;
  onOpenSession: (id: string) => void;
  unread: (id: string) => boolean;
}) {
  const manager = props.manager;
  const loading = createDelayedLoading(() => manager.loading() && !manager.bots());
  return (
    <BotList
      onRefresh={() => void manager.refresh(true)}
      refreshLabel="刷新 Bot"
      refreshing={manager.busy()}
      createDisabled={manager.blocked() || !manager.bots()}
      onCreate={(opener) => manager.begin(opener)}
    >
      <Show when={manager.listError()}>
        <p class="form-error" role="alert">
          {manager.listError()}
        </p>
      </Show>
      <Show when={loading()}>
        <p class="empty-copy" role="status">
          正在加载 Bot…
        </p>
      </Show>
      <Show when={manager.bots()}>
        <div class="session-list recent-sessions" ref={preserveListMoves}>
          <For each={manager.ids()} fallback={<p class="empty-copy">还没有 Bot。点击 + 新建 Bot。</p>}>
            {(id) => {
              const bot = () => manager.find(id)!;
              const selected = () => props.selectedId === id;
              return (
                <BotListRow
                  id={id}
                  name={bot().configuration.name}
                  selected={selected()}
                  current={selected()}
                  enabled={bot().configuration.enabled}
                  status={
                    <SessionStatus
                      unread={props.unread(id)}
                      busy={
                        bot().session.status === 'running'
                          ? '运行中'
                          : bot().session.status === 'stopping'
                            ? '正在停止'
                            : undefined
                      }
                    />
                  }
                  onOpen={() => props.onOpenSession(id)}
                />
              );
            }}
          </For>
        </div>
      </Show>
    </BotList>
  );
}

export function BotInformation(props: { manager: Manager; botId?: string }) {
  const manager = props.manager;
  const visibleId = () => manager.find(props.botId)?.session.id;
  return (
    <Show when={visibleId()} keyed>
      {(id) => {
        const bot = () => manager.find(id)!;
        const enabled = () => bot().configuration.enabled;
        const status = () =>
          !enabled()
            ? '已停用'
            : bot().session.status === 'running'
              ? '运行中'
              : bot().session.status === 'stopping'
                ? '正在停止'
                : '空闲';
        const canDelete = () => !enabled() && !manager.deleteBlocked().has(id);
        const blocked = () => manager.blocked() || manager.stale(bot());
        return (
          <>
            <BotOverviewLayout
              status={status()}
              actions={
                <>
                  <Button
                    class="secondary-button"
                    type="button"
                    aria-label={enabled() ? '暂停 Bot' : '恢复 Bot'}
                    disabled={blocked()}
                    onClick={() => manager.toggle(bot())}
                  >
                    <Icon name={enabled() ? 'stop' : 'send'} />
                    {enabled() ? '暂停' : '恢复'}
                  </Button>
                  <IconButton
                    aria-label="编辑 Bot 配置"
                    disabled={blocked()}
                    onClick={(event) => manager.begin(event.currentTarget, bot())}
                  >
                    <Icon name="pencil" />
                  </IconButton>
                  <IconButton
                    class="danger-text"
                    aria-label="删除 Bot"
                    tooltip={
                      enabled()
                        ? '请先暂停 Bot'
                        : manager.deleteBlocked().has(id)
                          ? '请刷新列表后再试'
                          : '删除 Bot'
                    }
                    disabled={blocked() || !canDelete()}
                    onClick={(event) => manager.askDelete(bot(), event.currentTarget)}
                  >
                    <Icon name="trash" />
                  </IconButton>
                </>
              }
            >
              <Show when={manager.actionError() && !manager.editing()}>
                <p class="form-error" role="alert">
                  {manager.actionError()}
                </p>
              </Show>
              <BotOverviewFields
                workspace={bot().workspace}
                model={bot().configuration.model}
                resolvedModel={bot().session.model}
                childrenCount={bot().session.child_count}
                projects={bot().configuration.allowed_projects.map(
                  (id) => manager.projects().find((project) => project.id === id)?.name || id,
                )}
              />
            </BotOverviewLayout>
            <BotSchedulePanel botId={id} version={manager.scheduleVersion(id)} />
          </>
        );
      }}
    </Show>
  );
}

export function BotDialogs(props: { manager: Manager }) {
  const manager = props.manager;
  const target = () => manager.deleteTarget()?.bot;
  return (
    <>
      <Show when={manager.editing()}>
        <BotEditor manager={manager} />
      </Show>
      <ConfirmDialog
        open={!!target()}
        busy={manager.saving() && !!target()}
        disabled={manager.blocked() || !manager.canConfirmDelete()}
        error={manager.deleteError()}
        title="永久删除 Bot"
        confirmLabel="永久删除"
        busyLabel="正在删除…"
        danger
        onClose={manager.closeDelete}
        onCloseAutoFocus={manager.restoreDeleteFocus}
        onSubmit={(event) => {
          event.preventDefault();
          void manager.remove();
        }}
      >
        将永久删除「{target()?.configuration.name}
        」的主会话、历史、等待队列、定时任务及运行记录。不会删除工作区文件。
      </ConfirmDialog>
    </>
  );
}

function BotEditor(props: { manager: Manager }) {
  const manager = props.manager;
  const draft = () => manager.editing()!;
  const config = () => draft().config;
  const disabled = () => manager.blocked() || manager.frozen();
  const modelOptions = createMemo(() => {
    const models = manager.models();
    const model = models?.choices.find(({ id }) => id === models.current);
    const options = model ? [{ value: model.id, label: `${model.name} · ${model.provider}` }] : [];
    const bound = config().model;
    if (bound && !options.some(({ value }) => value === bound))
      options.unshift({ value: bound, label: bound });
    return [{ value: '', label: '跟随普通默认' }, ...options];
  });
  const projectOptions = createMemo(() => {
    const available = manager.projects().filter(({ archived }) => !archived);
    const missing = config().allowed_projects.filter((id) => !available.some((project) => project.id === id));
    return [
      ...available.map((project) => ({ value: project.id, label: project.name || project.directory })),
      ...missing.map((id) => ({ value: id, label: `项目不可用（${id}）` })),
    ];
  });
  return (
    <BotEditorDialog
      title={draft().revision === null ? '新建 Bot' : '编辑 Bot'}
      busy={manager.saving()}
      frozen={manager.saving()}
      saveDisabled={manager.blocked() || !config().name.trim()}
      saveLabel={manager.frozen() ? '重试创建 Bot' : '保存 Bot'}
      uncertainty={
        manager.frozen()
          ? '创建结果尚未确认。草稿已锁定，请重试原请求以确认结果，不会创建第二个 Bot。'
          : undefined
      }
      error={manager.actionError()}
      onClose={manager.closeEditor}
      onSubmit={manager.save}
    >
      <BotFormGrid>
        <FormField
          label="Bot 名称"
          accessibleLabel="Bot 名称"
          value={config().name}
          disabled={disabled()}
          onChange={(name) => manager.patch({ name })}
        >
          <TextField.Input placeholder="例如 协作 Bot" />
        </FormField>
        <SelectField
          label="模型"
          fieldLabel="模型"
          options={modelOptions()}
          value={config().model ?? ''}
          disabled={disabled()}
          onChange={(model) => manager.patch({ model: model || null })}
        />
        <CheckField
          label="启用 Bot"
          checked={config().enabled}
          disabled={disabled()}
          onChange={(enabled) => manager.patch({ enabled })}
        >
          启用 Bot
        </CheckField>
      </BotFormGrid>
      <ResourceSelections
        label="额外项目"
        options={projectOptions()}
        selected={config().allowed_projects}
        disabled={disabled()}
        empty="没有可委派的业务项目。"
        hint="自身工作区始终可用；额外项目为空不会扩大权限。工具仍可访问绝对路径和工作区外路径。"
        onToggle={(id, checked) =>
          manager.patch({
            allowed_projects: checked
              ? [...config().allowed_projects, id]
              : config().allowed_projects.filter((value) => value !== id),
          })
        }
      />
    </BotEditorDialog>
  );
}
