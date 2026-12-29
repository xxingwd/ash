import { Button } from '@kobalte/core/button';
import { Popover } from '@kobalte/core/popover';
import { TextField } from '@kobalte/core/text-field';
import { createEffect, createMemo, createSignal, Show } from 'solid-js';
import type { GitBranch } from '../git-branch';
import { baseLabel, branchNameError, branchLabel, branchTitle, currentGitBranch } from '../git-branch';
import { errorDetails } from '../api';
import { createAbortableResource } from '../resource';
import { readGitBranches } from '../workspace-api';
import { BaseBranchMenu } from './base-branch-menu';
import { Icon, Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import { IconButton } from './icon-button';
import styles from './branch-picker.module.css';

export function BranchPicker(props: {
  directory: string;
  branch?: GitBranch;
  disabled?: boolean;
  onChange: (branch: GitBranch) => void;
}) {
  let menu!: HTMLDivElement;
  const [open, setOpen] = createSignal(false);
  createEffect(() => {
    if (props.disabled) setOpen(false);
  });
  function save(branch: GitBranch) {
    if (props.disabled) return;
    props.onChange(branch);
    setOpen(false);
  }
  return (
    <Popover placement="top-start" gutter={8} open={open()} onOpenChange={setOpen}>
      <Popover.Trigger
        class="branch-trigger"
        aria-label="选择新会话分支"
        title={branchTitle(props.branch)}
        disabled={props.disabled}
      >
        <Icon name="git" />
        <span>{branchLabel(props.branch)}</span>
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          ref={menu}
          class={`picker-menu ${styles.menu}`}
          aria-label="新会话分支"
          onOpenAutoFocus={(event) => {
            if (props.branch?.kind === 'new') event.preventDefault();
          }}
        >
          <ScrollArea>
            <NewBranchForm
              anchor={() => menu}
              directory={props.directory}
              initial={props.branch?.kind === 'new' ? props.branch : undefined}
              onSave={save}
            />
          </ScrollArea>
        </Popover.Content>
      </Popover.Portal>
    </Popover>
  );
}

function NewBranchForm(props: {
  anchor: () => HTMLElement;
  directory: string;
  initial?: Extract<GitBranch, { kind: 'new' }>;
  onSave: (branch: GitBranch) => void;
}) {
  const [name, setName] = createSignal(props.initial?.name);
  const editing = createMemo(() => name() !== undefined);
  const [base, setBase] = createSignal(props.initial?.base);
  const [refs, { refetch }] = createAbortableResource(() => props.directory, readGitBranches);
  const available = () => (refs.state === 'ready' ? refs() : undefined);
  const options = createMemo(() => {
    const data = available();
    if (!data) return [];
    const current = data.current ?? 'HEAD';
    return [
      { value: current, label: data.current ? `${baseLabel(current)} · 当前` : 'HEAD · 分离状态' },
      ...data.branches.filter((ref) => ref !== current).map((value) => ({ value, label: baseLabel(value) })),
    ];
  });
  const selected = createMemo(() => {
    const ref = base();
    return ref ? options().find((item) => item.value === ref) : options()[0];
  });
  const missing = () => available() && !selected() && base();
  const value = () => name()?.trim() ?? '';
  const nameError = createMemo(() => branchNameError(value(), available()?.branches ?? []));
  const draft = createMemo<GitBranch | undefined>(() => {
    const ref = selected()?.value;
    if (!ref || !value() || nameError()) return;
    return { kind: 'new', name: value(), ...(ref === 'HEAD' ? {} : { base: ref }) };
  });
  let nameInput!: HTMLInputElement;
  function chooseBase(ref: string) {
    setBase(ref);
    if (editing()) nameInput.focus({ preventScroll: true });
    else setName('');
  }
  createEffect(() => {
    if (editing()) {
      nameInput.focus({ preventScroll: true });
      nameInput.select();
    }
  });

  function submit(event: SubmitEvent) {
    event.preventDefault();
    const branch = draft();
    if (branch) props.onSave(branch);
  }

  return (
    <form class={styles.editor} onSubmit={submit}>
      <Show
        when={editing()}
        fallback={
          <Button class={styles.action} type="button" onClick={() => setName('')}>
            <Icon name="plus" />
            新建工作树
          </Button>
        }
      >
        <div class={styles.row}>
          <Show when={props.initial}>
            <IconButton aria-label="改用当前分支" onClick={() => props.onSave(currentGitBranch)}>
              <Icon name="undo" />
            </IconButton>
          </Show>
          <TextField
            class="form-field"
            value={name()}
            onChange={setName}
            validationState={nameError() ? 'invalid' : 'valid'}
          >
            <TextField.Label class="sr-only">分支名称</TextField.Label>
            <TextField.Input
              ref={nameInput}
              placeholder="新分支名称"
              autocomplete="off"
              spellcheck={false}
              autocapitalize="none"
              onKeyDown={(event) => {
                if (event.key === 'Enter' && event.isComposing) event.preventDefault();
              }}
            />
          </TextField>
          <IconButton
            type="submit"
            aria-label="确认新分支"
            tooltip="确认 · 发送时创建独立工作树"
            disabled={!draft()}
          >
            <Icon name="check" />
          </IconButton>
        </div>
      </Show>
      <Show
        when={available()}
        fallback={
          <Button
            class={styles.action}
            type="button"
            aria-busy={refs.loading}
            disabled={refs.loading}
            aria-label={refs.loading ? '正在读取分支' : '重新读取分支'}
            onClick={() => void refetch()}
          >
            <Icon name="git" />
            {refs.loading ? '分支' : '重新读取分支'}
            <span class={styles.status}>
              <Show when={refs.loading} fallback={<Icon name="refresh" />}>
                <Spinner />
              </Show>
            </span>
          </Button>
        }
      >
        <BaseBranchMenu
          anchor={props.anchor}
          options={options()}
          selected={selected()}
          onChange={chooseBase}
        />
      </Show>
      <Show when={editing() && available()?.dirty}>
        <span class={styles.hint} role="status">
          原目录有未提交的改动，新工作树不会包含这些改动。
        </span>
      </Show>
      <Show when={nameError()}>
        <span class="form-error" role="alert">
          {nameError()}
        </span>
      </Show>
      <Show when={refs.error}>
        {(cause) => (
          <span class="form-error" role="alert">
            {errorDetails(cause()).message}
          </span>
        )}
      </Show>
      <Show when={missing()}>
        {(ref) => (
          <span class="form-error" role="alert">
            基准分支 {baseLabel(ref())} 已不存在，请重新选择。
          </span>
        )}
      </Show>
    </form>
  );
}
