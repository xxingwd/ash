import { Button } from '@kobalte/core/button';
import { Popover } from '@kobalte/core/popover';
import { TextField } from '@kobalte/core/text-field';
import { createEffect, createMemo, createSignal, Show } from 'solid-js';
import type { GitBranch } from '../git-branch';
import { baseLabel, branchNameError, branchLabel, branchTitle, currentGitBranch } from '../git-branch';
import { errorDetails } from '../api';
import { createAbortableResource } from '../resource';
import { readGitBranches } from '../workspace-api';
import { SelectField } from './select-field';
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
          class={`picker-menu ${styles.menu}`}
          aria-label="新会话分支"
          onOpenAutoFocus={(event) => {
            if (props.branch?.kind === 'new') event.preventDefault();
          }}
        >
          <ScrollArea>
            <NewBranchForm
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
  directory: string;
  initial?: Extract<GitBranch, { kind: 'new' }>;
  onSave: (branch: GitBranch) => void;
}) {
  const [editing, setEditing] = createSignal(!!props.initial);
  const [name, setName] = createSignal(props.initial?.name ?? '');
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
  const selected = () => base() ?? options()[0]?.value;
  const missing = () => {
    const saved = base();
    const data = available();
    return saved && saved !== 'HEAD' && data && !data.branches.includes(saved) ? saved : undefined;
  };
  const value = () => name().trim();
  const nameError = createMemo(() => branchNameError(value(), available()?.branches ?? []));
  const canSave = () => !!available() && !missing() && !!value() && !nameError();
  let nameInput!: HTMLInputElement;
  let baseChanged = false;
  createEffect(() => {
    if (editing()) {
      nameInput.focus({ preventScroll: true });
      nameInput.select();
    }
  });

  function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!canSave()) return;
    const ref = selected();
    props.onSave({ kind: 'new', name: value(), ...(ref === 'HEAD' ? {} : { base: ref }) });
  }

  return (
    <form class={styles.editor} onSubmit={submit}>
      <Show
        when={editing()}
        fallback={
          <Button class={styles.action} type="button" onClick={() => setEditing(true)}>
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
            disabled={!canSave()}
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
        <SelectField
          submenu={
            <>
              <Icon name="git" />
              分支
            </>
          }
          label="基准分支"
          searchLabel="搜索分支"
          valueLabel={baseLabel}
          placeholder="选择"
          options={options()}
          value={selected()}
          onChange={(ref) => {
            baseChanged = true;
            setBase(ref);
            setEditing(true);
          }}
          onCloseAutoFocus={(event) => {
            if (!baseChanged) return;
            baseChanged = false;
            event.preventDefault();
            nameInput.focus({ preventScroll: true });
          }}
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
