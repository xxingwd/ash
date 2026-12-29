import { ConfirmDialog } from './confirm-dialog';
import { Button } from '@kobalte/core/button';
import { createMemo, createResource, createSignal, Show } from 'solid-js';
import type { Project } from '../protocol';
import type { RpcClient } from '../rpc-client';
import { restoreOverlayFocus } from '../overlays';
import { SelectField } from './select-field';
import { toast } from './feedback';

type Tree = { worktree_id: string; directory: string; branch: string };

export function WorktreeCleanup(props: {
  project: Project;
  focus: HTMLElement | null;
  rpc: RpcClient;
  close: () => void;
}) {
  const project_id = props.project.id;
  const [trees, { refetch, mutate }] = createResource(() =>
    props.rpc.call<Tree[]>('worktree/unused', { project_id }),
  );
  const [selected, setSelected] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal('');
  const rows = () => (trees.state === 'ready' ? trees() : []);
  const target = createMemo(() => rows().find((t) => t.worktree_id === selected()));
  async function remove(event: SubmitEvent) {
    event.preventDefault();
    const tree = target();
    if (!tree || busy()) return;
    setBusy(true);
    setError('');
    try {
      const { worktree_id, branch } = tree;
      await props.rpc.call<null>('worktree/remove', { project_id, worktree_id, branch });
      setSelected('');
      mutate(rows().filter((t) => t.worktree_id !== worktree_id));
      toast(`已移除工作树，保留分支 ${branch}`);
    } catch (issue) {
      setError(String(issue));
    } finally {
      setBusy(false);
    }
  }
  return (
    <ConfirmDialog
      open
      title="清理工作树"
      busy={busy()}
      error={error()}
      danger
      confirmLabel={target() && '确认移除工作树'}
      busyLabel="正在移除…"
      onSubmit={(event) => void remove(event)}
      onClose={props.close}
      onCloseAutoFocus={() => restoreOverlayFocus(props.focus)}
      fields={() => (
        <>
          <Show when={trees.loading}>
            <p role="status">正在读取工作树…</p>
          </Show>
          <Show when={trees.error}>
            <p role="alert" class="form-error">
              {String(trees.error)}
            </p>
            <Button class="text-button" type="button" onClick={() => void refetch()}>
              重试
            </Button>
          </Show>
          <Show when={trees.state === 'ready'}>
            <Show when={rows().length} fallback={<p role="status">没有可清理的工作树</p>}>
              <SelectField
                label="选择工作树"
                placeholder="选择要移除的工作树"
                value={selected()}
                disabled={busy()}
                options={rows().map((tree) => ({ value: tree.worktree_id, label: tree.branch }))}
                onChange={(id) => {
                  setSelected(id);
                  setError('');
                }}
              />
              <Show when={target()}>
                {(tree) => <p class="empty-copy">确认移除目录 {tree().directory} ？此操作无法撤销。</p>}
              </Show>
            </Show>
          </Show>
        </>
      )}
    >
      {props.project.name || props.project.directory} · 仅显示没有会话或项目引用的 Ash 工作树。移除目录后保留
      Git 分支。
    </ConfirmDialog>
  );
}
