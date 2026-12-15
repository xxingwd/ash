import { createDelayedLoading } from '../delayed-loading';
import * as Dialog from '@kobalte/core/dialog';
import { Button } from '@kobalte/core/button';
import { For, Show, type JSX } from 'solid-js';
import { CheckField } from './check-field';
import { Icon, Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import styles from './bots.module.css';

export function BotEditorDialog(props: {
  title: string;
  busy: boolean;
  frozen: boolean;
  saveDisabled?: boolean;
  saveLabel: string;
  uncertainty?: string;
  error: string;
  onClose: () => void;
  onSubmit: (event: SubmitEvent) => void;
  children: JSX.Element;
}) {
  const visibleBusy = createDelayedLoading(() => props.busy);
  return (
    <Dialog.Root
      open
      onOpenChange={(open) => !open && !props.frozen && props.onClose()}
      translations={{ dismiss: '关闭' }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content id="bot-dialog" class="dialog-content" data-layout="form" aria-modal="true">
          <form
            class={styles.dialogForm}
            onSubmit={(event) => props.onSubmit(event)}
            aria-busy={props.busy}
            noValidate
          >
            <div class="dialog-title-row">
              <Dialog.Title>{props.title}</Dialog.Title>
              <Dialog.CloseButton
                class="icon-button"
                type="button"
                aria-label="关闭 Bot 配置"
                disabled={props.frozen}
              >
                <Icon name="close" />
              </Dialog.CloseButton>
            </div>
            <Dialog.Description class="sr-only">
              Bot 使用宿主托管的工作区。配置名称、模型、启用状态和额外项目。
            </Dialog.Description>
            <ScrollArea class={styles.dialogBody} tabIndex={0} aria-label="Bot 配置">
              {props.children}
            </ScrollArea>
            <Show when={props.error}>
              <p class={`form-error ${styles.dialogFeedback}`} role="alert">
                {props.error}
              </p>
            </Show>
            <Show when={props.uncertainty && !props.busy}>
              <p class={`${styles.formHint} ${styles.dialogFeedback}`} role="status">
                {props.uncertainty}
              </p>
            </Show>
            <div class="dialog-actions">
              <Button
                class="secondary-button"
                type="button"
                disabled={props.frozen}
                onClick={() => props.onClose()}
              >
                取消
              </Button>
              <Button class="primary-button" type="submit" disabled={props.busy || props.saveDisabled}>
                <Show when={visibleBusy()}>
                  <Spinner />
                </Show>
                {visibleBusy() ? '正在保存…' : props.saveLabel}
              </Button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

export function BotFormGrid(props: { children: JSX.Element }) {
  return <div class={styles.formGrid}>{props.children}</div>;
}

export function BotOverviewLayout(props: { status: string; actions: JSX.Element; children: JSX.Element }) {
  return (
    <section class={styles.information} aria-label="Bot 详情">
      <div class={styles.detailHeading}>
        <div class={styles.detailTitle}>
          <h2>Bot 配置</h2>
          <span>{props.status}</span>
        </div>
        <div class={styles.detailActions}>{props.actions}</div>
      </div>
      {props.children}
    </section>
  );
}

export function BotOverviewFields(props: {
  workspace: { name?: string | null; directory: string };
  model: string | null;
  resolvedModel: string;
  childrenCount: number;
  projects: readonly string[];
}) {
  return (
    <>
      <dl class={styles.meta}>
        <div>
          <dt>工作区</dt>
          <dd title={props.workspace.directory}>
            {props.workspace.name?.trim() || props.workspace.directory}
          </dd>
        </div>
        <div>
          <dt>模型</dt>
          <dd title={`当前解析模型：${props.resolvedModel}`}>{props.model ?? '跟随普通默认'}</dd>
        </div>
        <div>
          <dt>子 Agent</dt>
          <dd>{props.childrenCount}</dd>
        </div>
        <div>
          <dt>额外项目</dt>
          <dd title={props.projects.join('、')}>
            {props.projects.length ? props.projects.join('、') : '无；自身工作区始终可用'}
          </dd>
        </div>
      </dl>
      <p class={styles.note}>
        委派项目限制这个 Bot 可发现的业务项目范围；自身工作区始终可用。Bot
        的工具仍可读取绝对路径和工作区外路径，因此这里不是文件系统沙箱。
      </p>
    </>
  );
}

export function ResourceSelections(props: {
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
export function restoreDialogFocus(target: HTMLElement | null) {
  queueMicrotask(() => {
    const openDialogs = [...document.querySelectorAll<HTMLElement>('[role="dialog"]')];
    if (openDialogs.some((dialog) => dialog.checkVisibility() && (!target || !dialog.contains(target))))
      return;
    const destination =
      target?.isConnected && target.checkVisibility() ? target : document.getElementById('main-content');
    destination?.focus({ preventScroll: true });
  });
}
