import { sessionLabel } from '../store';
import { Button } from '@kobalte/core/button';
import { createEffect, createMemo, createSignal, For, on, onCleanup, Show } from 'solid-js';
import { errorDetails } from '../api';
import { createDelayedLoading } from '../delayed-loading';
import { setSessionArchived } from '../session-actions';
import type { Project } from '../protocol';
import type { RpcClient } from '../rpc-client';
import { ArchivedSessionRow } from './archived-session-row';
import { ConfirmDialog } from './confirm-dialog';
import { Icon } from './icon';
import { IconButton } from './icon-button';

type ArchivedSession = {
  id: string;
  project_id: string;
  title: string | null;
  name: string;
  revision: string;
};
type ArchivePage = { sessions: ArchivedSession[]; next: string | null };
type ArchiveList = ArchivePage & { pages: number };

const dialog = () => document.getElementById('settings-dialog') ?? undefined;
const focusSettings = () => document.getElementById('close-settings')?.focus({ preventScroll: true });

export function ArchivedSessionsSettings(props: {
  rpc: RpcClient;
  projects: readonly Project[];
  active: boolean;
  version: number | undefined;
}) {
  const [archive, setArchive] = createSignal<ArchiveList>();
  const [pending, setPending] = createSignal(false);
  const [readError, setReadError] = createSignal<{ message: string; more: boolean }>();
  const [restoreError, setRestoreError] = createSignal('');
  const [mutating, setMutating] = createSignal(false);
  const [target, setTarget] = createSignal<ArchivedSession>();
  const [deleteError, setDeleteError] = createSignal('');
  const loading = createDelayedLoading(pending);
  const epoch = () => props.rpc.identity();
  const disabled = () => epoch() === undefined || pending() || mutating();
  let instance: string | undefined;
  let readEpoch: number | undefined;
  let refreshNeeded = false;
  let returnFocus: HTMLButtonElement | undefined;
  let disposed = false;
  onCleanup(() => {
    disposed = true;
  });
  const current = (connection: number) => !disposed && epoch() === connection;

  function refresh() {
    if (!refreshNeeded || !props.active) return;
    void load();
  }

  async function load(more = false) {
    const connection = epoch();
    const version = props.version;
    if (
      connection === undefined ||
      version === undefined ||
      (pending() && readEpoch === connection) ||
      mutating()
    )
      return;
    const prior = archive();
    if (more && !prior?.next) return;
    refreshNeeded = false;
    const fresh = () => current(connection) && props.version === version;
    readEpoch = connection;
    setPending(true);
    setReadError(undefined);
    const start = more ? prior!.next : null;
    const pages = more ? 1 : (prior?.pages ?? 1);
    const rows = new Map((more ? prior!.sessions : []).map((row) => [row.id, row]));
    let after = start;
    let loaded = 0;
    try {
      do {
        const page = await props.rpc.call<ArchivePage>('session/archived', after ? { after } : {});
        if (!fresh()) return;
        for (const row of page.sessions) rows.set(row.id, row);
        after = page.next;
        loaded++;
      } while (after !== null && loaded < pages);
      const focusedRow = document.activeElement?.closest('[data-session]')?.getAttribute('data-session');
      if (focusedRow && prior?.sessions.some((row) => row.id === focusedRow) && !rows.has(focusedRow)) {
        focusSettings();
      }
      setArchive({ sessions: [...rows.values()], next: after, pages: (more ? prior!.pages : 0) + loaded });
    } catch (cause) {
      if (fresh()) setReadError({ message: errorDetails(cause).message, more });
    } finally {
      if (current(connection)) {
        setPending(false);
        refresh();
      }
    }
  }
  createEffect(
    on([() => props.active, epoch, () => props.version], ([active, connection, version]) => {
      if (connection === undefined) {
        setPending(false);
        return;
      }
      if (instance !== props.rpc.instanceId) {
        instance = props.rpc.instanceId;
        setArchive(undefined);
        setTarget(undefined);
        setReadError(undefined);
        setRestoreError('');
      }
      if (active && version !== undefined) {
        refreshNeeded = true;
        refresh();
      }
    }),
  );

  function remove(id: string) {
    setArchive((list) => list && { ...list, sessions: list.sessions.filter((row) => row.id !== id) });
  }
  async function restore(row: ArchivedSession, button: HTMLButtonElement) {
    const connection = epoch();
    if (connection === undefined || disabled()) return;
    setMutating(true);
    setRestoreError('');
    try {
      await setSessionArchived(props.rpc, row.id, false, row.revision);
      if (current(connection)) {
        if (document.activeElement === button) focusSettings();
        remove(row.id);
      }
    } catch (cause) {
      if (!disposed) setRestoreError(errorDetails(cause).message);
    } finally {
      if (!disposed) {
        setMutating(false);
        refresh();
      }
    }
  }
  async function deleteSession(event: SubmitEvent) {
    event.preventDefault();
    const row = target();
    const connection = epoch();
    if (!row || connection === undefined || disabled()) return;
    setMutating(true);
    setDeleteError('');
    try {
      await props.rpc.call<null>('session/delete', {
        session_id: row.id,
        expected_revision: row.revision,
      });
      if (current(connection)) {
        remove(row.id);
        setTarget(undefined);
      }
    } catch (cause) {
      if (!disposed && target() === row) setDeleteError(errorDetails(cause).message);
    } finally {
      if (!disposed) {
        setMutating(false);
        refresh();
      }
    }
  }

  const rows = createMemo(() => new Map(archive()?.sessions.map((row) => [row.id, row])));
  const sessions = createMemo(() => [...rows().keys()]);
  const projects = createMemo(() => new Map(props.projects.map((project) => [project.id, project])));
  return (
    <div aria-busy={pending()}>
      <Show when={epoch() === undefined}>
        <p class="form-error" role="status">
          连接已断开
        </p>
      </Show>
      <Show when={loading()}>
        <p class="settings-empty" role="status">
          正在读取归档会话…
        </p>
      </Show>
      <Show when={readError()}>
        {(failure) => (
          <>
            <p class="form-error" role="alert">
              {failure().message}
            </p>
            <Button
              class="secondary-button"
              type="button"
              disabled={disabled()}
              onClick={() => void load(failure().more)}
            >
              重试
            </Button>
          </>
        )}
      </Show>
      <Show when={restoreError()}>
        <p class="form-error" role="alert">
          {restoreError()}
        </p>
        <Button
          class="secondary-button"
          type="button"
          disabled={disabled()}
          onClick={() => {
            setRestoreError('');
            void load();
          }}
        >
          重新读取
        </Button>
      </Show>
      <Show when={archive()}>
        <ul class="archived-sessions" aria-label="归档会话">
          <For each={sessions()} fallback={!archive()?.next && <li class="settings-empty">暂无归档会话</li>}>
            {(id) => {
              const initial = rows().get(id)!;
              const row = () => rows().get(id) ?? initial;
              const project = () => projects().get(row().project_id);
              const name = () => {
                const entry = project();
                return entry
                  ? entry.name || entry.directory.split(/[\\/]/).filter(Boolean).at(-1) || entry.directory
                  : '项目';
              };
              return (
                <ArchivedSessionRow
                  id={id}
                  title={sessionLabel(row())}
                  project={name()}
                  directory={project()?.directory}
                >
                  <IconButton
                    portalMount={dialog}
                    aria-label="取消归档"
                    tooltip="取消归档"
                    aria-disabled={disabled()}
                    onClick={(event) => void restore(row(), event.currentTarget)}
                  >
                    <Icon name="restore" />
                  </IconButton>
                  <IconButton
                    portalMount={dialog}
                    class="danger-text"
                    aria-label="永久删除"
                    tooltip="永久删除"
                    aria-disabled={disabled()}
                    onClick={(event) => {
                      if (disabled()) return;
                      returnFocus = event.currentTarget;
                      setDeleteError('');
                      setTarget(row());
                    }}
                  >
                    <Icon name="trash" />
                  </IconButton>
                </ArchivedSessionRow>
              );
            }}
          </For>
        </ul>
        <Show when={archive()?.next && !readError()}>
          <Button
            class="secondary-button"
            type="button"
            disabled={disabled()}
            onClick={() => void load(true)}
          >
            继续查找
          </Button>
        </Show>
      </Show>
      <ConfirmDialog
        id="delete-session-dialog"
        open={!!target()}
        busy={mutating()}
        disabled={disabled()}
        error={deleteError()}
        title="永久删除会话"
        confirmLabel="永久删除"
        busyLabel="正在删除…"
        danger
        onClose={() => setTarget(undefined)}
        onCloseAutoFocus={() => {
          if (returnFocus?.isConnected && returnFocus.checkVisibility())
            returnFocus.focus({ preventScroll: true });
          else focusSettings();
        }}
        onSubmit={(event) => void deleteSession(event)}
      >
        永久删除“{target() && sessionLabel(target()!)}”？会话及其子 Agent
        的记录将被删除，无法恢复。已有工作树和 Git 分支会保留。
      </ConfirmDialog>
    </div>
  );
}
