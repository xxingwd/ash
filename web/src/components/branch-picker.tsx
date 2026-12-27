import * as Dialog from '@kobalte/core/dialog';
import { Button } from '@kobalte/core/button';
import { TextField } from '@kobalte/core/text-field';
import { createEffect, createSignal, Show } from 'solid-js';
import type { GitBranch } from '../git-branch';
import { branchLabel, branchTitle, currentGitBranch } from '../git-branch';
import { restoreOverlayFocus } from '../overlays';
import { Icon } from './icon';
import { SelectField } from './select-field';
import styles from './branch-picker.module.css';

type Mode = GitBranch['kind'];

export function BranchPicker(props: {
  branch?: GitBranch;
  disabled?: boolean;
  onChange: (branch: GitBranch) => void;
}) {
  const [open, setOpen] = createSignal(false);
  const [mode, setMode] = createSignal<Mode>('current');
  const [name, setName] = createSignal('');
  const [error, setError] = createSignal('');
  let returnFocus: HTMLElement | null = null;
  let nameInput!: HTMLInputElement;
  const selected = () => props.branch ?? currentGitBranch;
  const close = () => setOpen(false);
  createEffect(() => {
    if (props.disabled) close();
  });
  function show(opener: HTMLElement) {
    if (props.disabled) return;
    const branch = selected();
    returnFocus = opener;
    setMode(branch.kind);
    setName(branch.kind === 'new' ? branch.name : '');
    setError('');
    setOpen(true);
  }
  function submit(event: SubmitEvent) {
    event.preventDefault();
    if (props.disabled) return;
    if (mode() === 'new') {
      const value = name().trim();
      if (!value) {
        setError('请输入分支名称。');
        nameInput.focus();
        return;
      }
      props.onChange({ kind: 'new', name: value });
    } else {
      props.onChange({ kind: 'current' });
    }
    setOpen(false);
  }
  return (
    <>
      <Button
        class="branch-trigger"
        aria-label="选择新会话分支"
        aria-haspopup="dialog"
        title={branchTitle(selected())}
        disabled={props.disabled}
        onClick={(event) => show(event.currentTarget)}
      >
        <Icon name="git" />
        <span>{branchLabel(selected())}</span>
      </Button>
      <Dialog.Root open={open()} onOpenChange={(next) => setOpen(next)} translations={{ dismiss: '关闭' }}>
        <Dialog.Portal>
          <Dialog.Overlay class="dialog-overlay" />
          <Dialog.Content
            id="branch-dialog"
            class="dialog-content"
            aria-modal="true"
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              restoreOverlayFocus(returnFocus);
            }}
          >
            <form onSubmit={submit}>
              <Dialog.Title>新会话分支</Dialog.Title>
              <Dialog.Description class="empty-copy">
                {mode() === 'new'
                  ? '基于项目当前 HEAD 创建独立 worktree，不切换原目录，也不包含未提交改动。'
                  : '沿用项目当前 Git 分支和目录。'}
              </Dialog.Description>
              <SelectField
                class={styles.select}
                fieldLabel="分支"
                label="分支"
                value={mode()}
                options={[
                  { value: 'current', label: '当前分支' },
                  { value: 'new', label: '新建分支' },
                ]}
                onChange={(value) => {
                  setMode(value as Mode);
                  setError('');
                }}
              />
              <Show when={mode() === 'new'}>
                <TextField
                  class="dialog-field"
                  value={name()}
                  onChange={(value) => {
                    setName(value);
                    setError('');
                  }}
                  validationState={error() ? 'invalid' : 'valid'}
                >
                  <TextField.Label for="branch-name">分支名称</TextField.Label>
                  <TextField.Input
                    ref={nameInput}
                    id="branch-name"
                    placeholder="例如 feat/new-session"
                    autocomplete="off"
                    onKeyDown={(event) => {
                      if (event.key === 'Enter' && event.isComposing) event.preventDefault();
                    }}
                  />
                  <TextField.ErrorMessage class="form-error" forceMount role="alert">
                    {error()}
                  </TextField.ErrorMessage>
                </TextField>
              </Show>
              <div class="dialog-actions">
                <Dialog.CloseButton class="secondary-button">取消</Dialog.CloseButton>
                <Button class="primary-button" type="submit">
                  保存
                </Button>
              </div>
            </form>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </>
  );
}
