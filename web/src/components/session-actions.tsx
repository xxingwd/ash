import { sessionLabel } from '../store';
import { createEffect, createSignal, onCleanup } from 'solid-js';
import * as Dialog from '@kobalte/core/dialog';
import { Button } from '@kobalte/core/button';
import { TextField } from '@kobalte/core/text-field';
import { copySession, setSessionArchived, sharedWorktreeNotice } from '../session-actions';
import type { SessionWorkspace } from '../session-workspace';
import type { SessionSummary } from '../session-wire';
import { ConfirmDialog } from './confirm-dialog';
import type { Command } from './command-palette';
import type { RowMenuAction } from './context-menu';
import { restoreOverlayFocus, setNotice } from '../overlays';
import { boardPath, sessionPath } from '../navigation';
import { RpcError } from '../rpc-client';

type Action = 'rename' | 'copy' | 'archive' | 'restore' | 'delete' | 'batch';
const actions = {
  rename: { label: '重命名', busy: '正在保存…', detail: '修改会话在项目列表中的显示名称。' },
  delete: { label: '删除会话', busy: '正在删除…', detail: '会话及其子 Agent 的记录将被删除，无法恢复。' },
  batch: { label: '归档此会话及以下会话', busy: '正在归档…', detail: '归档本项目的会话。' },
  copy: {
    label: '复制会话',
    busy: '正在复制…',
    detail: '复制为独立会话，不改动原会话或草稿。若上次复制未确认，将继续同一次请求。',
  },
  archive: {
    label: '归档会话',
    busy: '正在归档…',
    detail: '会话将从目录移出，内容与草稿保留。可在归档会话列表中恢复。',
  },
  restore: { label: '恢复会话', busy: '正在恢复…', detail: '将此会话恢复到目录。' },
};
type Revision = { session_id: string; expected_revision: string };
type Batch = { projectId: string; ids: readonly string[]; projectFocus?: HTMLElement };
type Target = { value: Action; id: string; label: string; path: string; epoch: number; batch?: Batch };

/** One action owner for all copies of a row and the current session's palette commands. */
export function createSessionActions(workspace: SessionWorkspace, path: () => string) {
  const rpc = workspace.rpc;
  const [target, setTarget] = createSignal<Target>();
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal('');
  type Ack = { kind: 'archive'; archived: boolean } | { kind: 'rename'; title: string } | { kind: 'delete' };
  const [acks, setAcks] = createSignal<ReadonlyMap<string, Ack>>(new Map());
  const [name, setName] = createSignal('');
  const [batchVersions, setBatchVersions] = createSignal<Revision[]>();
  const [stale, setStale] = createSignal(false);
  let nameInput!: HTMLInputElement;
  let returnFocus: HTMLElement | null = null;
  let alive = true;
  onCleanup(() => {
    alive = false;
  });
  const detail = (id: string) => {
    const current = workspace.detail();
    return workspace.detailReady() && current?.session.id === id ? current : undefined;
  };
  const row = (id: string) => detail(id)?.session ?? workspace.lookup(id);
  createEffect(() => {
    const pending = acks();
    if (!pending.size || !workspace.ready()) return;
    const remaining = new Map(pending);
    for (const [id, ack] of pending) {
      const current = row(id);
      if (
        ack.kind === 'delete'
          ? !current
          : ack.kind === 'rename'
            ? current?.title === ack.title
            : current
              ? current.archived === ack.archived
              : ack.archived
      )
        remaining.delete(id);
    }
    if (remaining.size !== pending.size) setAcks(remaining);
  });
  const ordinaryRoot = (session: SessionSummary) =>
    !session.parent_id &&
    workspace.projects().some((project) => project.id === session.project_id && !project.archived);
  const eligible = (value: Action, session: SessionSummary | undefined) => {
    if (!session || session.status !== 'idle' || session.archived !== (value === 'restore')) return false;
    if (value === 'rename' || value === 'delete' || value === 'batch') return ordinaryRoot(session);
    return true;
  };
  const allowed = (id: string, value: Action) =>
    workspace.ready() &&
    rpc.identity() !== undefined &&
    !busy() &&
    !acks().has(id) &&
    (workspace.sessionId() !== id || workspace.detailReady()) &&
    eligible(value, row(id));
  function choose(id: string, value: Action, opener: HTMLElement | null = null, batch?: Batch) {
    const session = row(id);
    const epoch = rpc.identity();
    if (target() || epoch === undefined || !session || !allowed(id, value)) return;
    if (batch && !batch.ids.every((id) => allowed(id, 'batch'))) return;
    returnFocus = opener;
    setError('');
    setStale(false);
    setBatchVersions(undefined);
    const selected = {
      value,
      id,
      label: sessionLabel(session),
      path: path(),
      epoch,
      batch,
    };
    setName(selected.label);
    setTarget(selected);
    if (batch) void prepareBatch(selected, batch);
  }
  const current = (selected: Target) =>
    alive && target() === selected && path() === selected.path && rpc.identity() === selected.epoch;
  createEffect(() => {
    const selected = target();
    if (selected && path() !== selected.path) setTarget(undefined);
    else if (selected && rpc.identity() !== selected.epoch) {
      setStale(true);
      if (!busy()) setError('连接已变化，请关闭后重新确认。');
    }
  });
  // Read the revision from the active pane or the direct, bounded session projection.
  async function revision(id: string, value: Action, projectId?: string): Promise<Revision> {
    const observed = detail(id);
    const session =
      observed?.session ??
      (await rpc.call<SessionSummary & { revision: string }>('session/read', { session_id: id }));
    const expected_revision = observed?.revision ?? ('revision' in session ? session.revision : undefined);
    if (session.id !== id || !eligible(value, session) || (projectId && session.project_id !== projectId))
      throw new Error('会话状态已变化，请重新确认。');
    if (typeof expected_revision !== 'string' || !/^\d+$/.test(expected_revision))
      throw new Error('未取得会话版本，请重新读取。');
    return { session_id: id, expected_revision };
  }
  async function prepareBatch(selected: Target, batch: Batch) {
    setBusy(true);
    try {
      const versions: Revision[] = [];
      for (const id of batch.ids) {
        if (!current(selected)) return;
        versions.push(await revision(id, 'batch', batch.projectId));
      }
      if (current(selected)) setBatchVersions(versions);
    } catch (issue) {
      if (alive && target() === selected) {
        setStale(true);
        setError(issue instanceof Error ? issue.message : String(issue));
      }
    } finally {
      if (alive) setBusy(false);
    }
  }
  async function submit() {
    const selected = target();
    if (!selected || stale() || !current(selected) || !allowed(selected.id, selected.value)) return;
    const matches = () => current(selected);
    const title = name().trim();
    if (selected.value === 'rename' && !title) {
      setError('请输入会话名称。');
      nameInput.focus();
      return;
    }
    const batch = selected.batch;
    const versions = batchVersions();
    if (batch && (!versions || !batch.ids.every((id) => allowed(id, 'batch')))) return;
    const deleted = selected.value === 'delete' ? workspace.knownSessionFamily(selected.id) : [];
    setError('');
    setBusy(true);
    try {
      if (selected.value === 'copy') {
        const id = await copySession(rpc, selected.id, matches);
        if (id && matches()) {
          setTarget(undefined);
          workspace.open(workspace.board() ? boardPath(id) : sessionPath(id));
        }
      } else if (batch && versions) {
        await rpc.call<null>('session/archiveBatch', { project_id: batch.projectId, sessions: versions });
        if (alive && rpc.identity() === selected.epoch)
          setAcks(
            (prior) =>
              new Map([
                ...prior,
                ...batch.ids.map((id) => [id, { kind: 'archive', archived: true }] as const),
              ]),
          );
        if (matches()) {
          returnFocus = batch.projectFocus ?? null;
          setTarget(undefined);
        }
      } else {
        const params = await revision(selected.id, selected.value);
        if (!matches()) return;
        let ack: Ack;
        switch (selected.value) {
          case 'rename':
            await rpc.call<null>('session/rename', { ...params, title });
            ack = { kind: 'rename', title };
            break;
          case 'delete':
            await rpc.call<null>('session/delete', params);
            ack = { kind: 'delete' };
            break;
          case 'archive':
          case 'restore': {
            const archived = selected.value === 'archive';
            await setSessionArchived(rpc, params.session_id, archived, params.expected_revision);
            ack = { kind: 'archive', archived };
            break;
          }
          default:
            throw new Error('无效的会话操作。');
        }
        if (alive && rpc.identity() === selected.epoch) {
          setAcks((prior) => new Map(prior).set(selected.id, ack));
          if (matches()) setTarget(undefined);
          if (selected.value === 'delete') {
            try {
              await workspace.forgetDeletedSessions(deleted);
            } catch (issue) {
              setNotice(`会话已删除，但本地草稿清理失败：${String(issue)}`);
            }
          }
        }
      }
    } catch (issue) {
      if (alive && target() === selected) {
        if (
          selected.value === 'batch' &&
          issue instanceof RpcError &&
          ['Conflict', 'NotFound', 'Forbidden', 'OutcomeUnknown'].includes(issue.kind)
        ) {
          setStale(true);
          setError(
            issue.kind === 'OutcomeUnknown'
              ? '无法确认归档结果，请在「设置 → 归档会话」中查看。'
              : '会话列表已变化，请关闭后重新选择归档范围。',
          );
        } else setError(issue instanceof Error ? issue.message : String(issue));
      }
    } finally {
      if (alive) setBusy(false);
    }
  }
  const values = (id: string): Action[] => {
    const session = row(id);
    if (session?.archived) return ['restore'];
    return session && ordinaryRoot(session) ? ['rename', 'copy', 'archive', 'delete'] : ['copy', 'archive'];
  };
  function menu(id: string, batch?: Batch): RowMenuAction[] {
    const available = values(id);
    if (batch && available.includes('delete')) available.splice(available.indexOf('delete'), 0, 'batch');
    return available.map((value) => ({
      id: value === 'copy' ? 'copy-session' : value,
      label: actions[value].label,
      disabled:
        !!target() ||
        !allowed(id, value) ||
        (value === 'batch' && !batch?.ids.every((id) => allowed(id, 'batch'))),
      run: (opener) => setTimeout(() => choose(id, value, opener, value === 'batch' ? batch : undefined), 0),
    }));
  }
  const description = (id: string, value: Action) => {
    const tree = value === 'copy' && row(id)?.worktree;
    return tree ? sharedWorktreeNotice(tree.branch) : actions[value].detail;
  };
  const commands = (): Command[] => {
    const id = workspace.sessionId();
    if (!id || !detail(id)) return [];
    return values(id).map((value) => ({
      id: `session-action:${value}`,
      label: actions[value].label,
      detail: description(id, value),
      disabled: !!target() || !allowed(id, value),
      run: () => choose(id, value),
    }));
  };
  const labels = () => actions[target()?.value ?? 'copy'];
  const disabled = () =>
    !target() ||
    stale() ||
    !current(target()!) ||
    !allowed(target()!.id, target()!.value) ||
    (target()?.batch && (!batchVersions() || !target()!.batch!.ids.every((id) => allowed(id, 'batch'))));
  const close = () => setTarget(undefined);
  const restoreFocus = () => restoreOverlayFocus(returnFocus);
  const onSubmit = (event: SubmitEvent) => {
    event.preventDefault();
    void submit();
  };
  const dialog = () => (
    <>
      <Dialog.Root
        open={target()?.value === 'rename'}
        onOpenChange={(open) => {
          if (!open && !busy()) close();
        }}
        translations={{ dismiss: '关闭' }}
      >
        <Dialog.Portal>
          <Dialog.Overlay class="dialog-overlay" />
          <Dialog.Content
            id="rename-session-dialog"
            class="dialog-content rename-session-dialog"
            aria-modal="true"
            onOpenAutoFocus={(event) => {
              event.preventDefault();
              nameInput.focus();
              nameInput.select();
            }}
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              restoreFocus();
            }}
          >
            <form onSubmit={onSubmit} aria-busy={busy()}>
              <Dialog.Title>重命名会话</Dialog.Title>
              <Dialog.Description class="sr-only">修改会话在项目列表中的显示名称。</Dialog.Description>
              <TextField
                class="dialog-field"
                value={name()}
                onChange={(value) => {
                  setName(value);
                  setError('');
                }}
                disabled={busy()}
                validationState={error() ? 'invalid' : 'valid'}
              >
                <TextField.Label>会话名称</TextField.Label>
                <TextField.Input
                  ref={nameInput}
                  autocomplete="off"
                  onKeyDown={(event) => {
                    if (event.key === 'Enter' && event.isComposing) event.preventDefault();
                  }}
                />
                <TextField.ErrorMessage class="form-error" forceMount role="alert">
                  {error()}
                </TextField.ErrorMessage>
              </TextField>
              <div class="dialog-actions">
                <Dialog.CloseButton class="secondary-button" aria-label="取消" disabled={busy()}>
                  取消
                </Dialog.CloseButton>
                <Button class="primary-button" type="submit" disabled={busy() || disabled()}>
                  {busy() ? '正在保存…' : '保存'}
                </Button>
              </div>
            </form>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
      <ConfirmDialog
        id={target()?.value === 'delete' ? 'delete-session-dialog' : undefined}
        open={!!target() && target()?.value !== 'rename'}
        busy={busy()}
        disabled={disabled()}
        error={error()}
        title={
          target()?.value === 'delete'
            ? '永久删除会话'
            : target()?.value === 'batch'
              ? '批量归档会话'
              : labels().label
        }
        confirmLabel={
          target()?.value === 'delete'
            ? '永久删除'
            : target()?.value === 'batch'
              ? '确认归档'
              : labels().label
        }
        busyLabel={labels().busy}
        danger={target()?.value === 'delete'}
        onClose={close}
        onCloseAutoFocus={restoreFocus}
        onSubmit={onSubmit}
      >
        {target()?.value === 'delete'
          ? `永久删除“${target()?.label}”？会话及其子 Agent 的记录将被删除，无法恢复。${row(target()!.id)?.worktree ? '工作树、未提交的改动和 Git 分支会保留。' : ''}`
          : target()?.value === 'batch'
            ? `从「${target()?.label}」起，将归档本项目的 ${target()?.batch?.ids.length} 个会话（含未展开的更多会话）。可在设置中取消归档。`
            : target() && `「${target()?.label}」：${description(target()!.id, target()!.value)}`}
      </ConfirmDialog>
    </>
  );
  return { commands, menu, dialog };
}
