import { Tooltip, TooltipTrigger } from './tooltip';
import { createEffect, createSignal, onCleanup } from 'solid-js';
// Kobalte 0.13's compound Dialog/AlertDialog exports mutate the same Root function.
// Named namespace exports keep ordinary dialogs' Content independent of AlertDialog.
import * as Dialog from '@kobalte/core/dialog';
import { Button } from '@kobalte/core/button';
import { TextField } from '@kobalte/core/text-field';
import { projectDialogOpen, setProjectDialogOpen, restoreOverlayFocus } from '../overlays';
import { errorDetails } from '../api';
import type { Project } from '../protocol';
import { Icon } from './icon';
import { shortcutKeys } from '../shortcuts';
import { For } from 'solid-js';

export function ProjectDialog(props: {
  add: (input: Pick<Project, 'directory' | 'name'>, signal: AbortSignal) => Promise<void>;
}) {
  const [directory, setDirectory] = createSignal('');
  const [name, setName] = createSignal('');
  const [error, setError] = createSignal('');
  const [invalid, setInvalid] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  let submission: AbortController | undefined;
  let returnFocus: HTMLElement | null = null;
  createEffect(() => {
    if (projectDialogOpen()) {
      returnFocus = document.activeElement as HTMLElement;
      setError('');
      setInvalid(false);
    } else {
      submission?.abort();
      submission = undefined;
      setBusy(false);
    }
  });
  onCleanup(() => submission?.abort());
  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy()) return;
    if (!directory().trim()) {
      setError('请输入项目目录。');
      setInvalid(true);
      return;
    }
    const request = new AbortController();
    submission = request;
    setBusy(true);
    setError('');
    setInvalid(false);
    try {
      await props.add({ directory: directory().trim(), name: name().trim() || null }, request.signal);
      request.signal.throwIfAborted();
      setProjectDialogOpen(false);
      setDirectory('');
      setName('');
    } catch (cause) {
      if (!request.signal.aborted) {
        const detail = errorDetails(cause);
        setError(detail.message);
        setInvalid(detail.status >= 400 && detail.status < 500);
      }
    } finally {
      if (submission === request) {
        submission = undefined;
        setBusy(false);
      }
      if (!request.signal.aborted && invalid() && projectDialogOpen())
        document.getElementById('project-directory')?.focus();
    }
  }
  return (
    <Dialog.Root
      translations={{ dismiss: '关闭' }}
      open={projectDialogOpen()}
      onOpenChange={setProjectDialogOpen}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content
          id="project-dialog"
          class="dialog-content"
          aria-modal="true"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            restoreOverlayFocus(returnFocus);
          }}
        >
          <form id="project-form" onSubmit={submit} aria-busy={busy()}>
            <div class="dialog-title-row">
              <Dialog.Title id="project-dialog-title">打开项目</Dialog.Title>
              <Tooltip content="关闭打开项目">
                <TooltipTrigger as={Dialog.CloseButton} class="icon-button" aria-label="关闭打开项目">
                  <Icon name="close" />
                </TooltipTrigger>
              </Tooltip>
            </div>
            <Dialog.Description class="empty-copy">从已有目录开始一个工作区。</Dialog.Description>
            <TextField
              class="dialog-field"
              value={directory()}
              onChange={(value) => {
                setDirectory(value);
                setError('');
                setInvalid(false);
              }}
              required
              disabled={busy()}
              validationState={invalid() ? 'invalid' : 'valid'}
            >
              <TextField.Label for="project-directory">项目目录（必填）</TextField.Label>
              <TextField.Input id="project-directory" placeholder="例如 /home/you/projects/app" />
              <TextField.Description id="project-help" class="empty-copy">
                输入服务器上的已有目录。仅显示你手动添加的项目。
              </TextField.Description>
              <TextField.ErrorMessage id="project-error" class="form-error" forceMount role="alert">
                {error()}
              </TextField.ErrorMessage>
            </TextField>
            <TextField class="dialog-field" value={name()} onChange={setName} disabled={busy()}>
              <TextField.Label for="project-label">项目名称（可选）</TextField.Label>
              <TextField.Input id="project-label" />
            </TextField>
            <div class="dialog-actions">
              <Dialog.CloseButton id="cancel-project" class="secondary-button">
                取消
              </Dialog.CloseButton>
              <Button id="save-project" class="primary-button" type="submit" disabled={busy()}>
                {busy() ? '正在打开…' : '添加项目'}
              </Button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
export function ShortcutsList() {
  return (
    <>
      <dl class="shortcut-list">
        <For
          each={[
            { label: '打开命令面板', keys: shortcutKeys('commandPalette') },
            { label: '打开全局设置', keys: shortcutKeys('settings') },
            { label: '显示 / 隐藏项目侧栏或当前文件／Git 树', keys: shortcutKeys('toggleNavigation') },
            { label: '显示 / 隐藏工作区侧栏', keys: shortcutKeys('toggleWorkspace') },
            { label: '显示 / 隐藏终端', keys: shortcutKeys('toggleTerminal') },
            { label: '显示 / 隐藏底部面板', keys: shortcutKeys('toggleTerminal', 1) },
            { label: '新建终端', keys: shortcutKeys('newTerminal') },
            { label: '新建终端（备用）', keys: shortcutKeys('newTerminal', 1) },
            { label: '发送消息', keys: ['Enter'] },
            { label: '换行', keys: ['Shift', 'Enter'] },
            { label: '关闭弹窗与侧栏', keys: ['Esc'] },
          ]}
        >
          {(shortcut) => (
            <div>
              <dt>{shortcut.label}</dt>
              <dd>
                <For each={shortcut.keys}>{(key) => <kbd>{key}</kbd>}</For>
              </dd>
            </div>
          )}
        </For>
      </dl>
      <p class="empty-copy">正在输入中文时，Enter 仅用于确认输入。</p>
    </>
  );
}
