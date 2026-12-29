import * as Dialog from '@kobalte/core/dialog';
import { Button } from '@kobalte/core/button';
import { Show, untrack, type JSX } from 'solid-js';

interface ConfirmDialogProps {
  id?: string;
  open: boolean;
  busy: boolean;
  disabled?: boolean;
  error: string;
  title: string;
  children: JSX.Element;
  fields?: () => JSX.Element;
  confirmLabel: string | undefined;
  busyLabel: string;
  danger?: boolean;
  onClose: () => void;
  onCloseAutoFocus: () => void;
  onSubmit: JSX.EventHandlerUnion<HTMLFormElement, SubmitEvent>;
}

export function ConfirmDialog(props: ConfirmDialogProps) {
  let cancel!: HTMLButtonElement;
  const dismiss = props.fields ? '关闭' : '取消';
  return (
    <Dialog.Root
      open={props.open}
      onOpenChange={(open) => {
        if (!open && !props.busy) props.onClose();
      }}
      translations={{ dismiss }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content
          id={props.id}
          role={props.fields ? 'dialog' : 'alertdialog'}
          class="dialog-content"
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            // Focus dispatches synchronously; avoid subscribing to a parent focus trap.
            untrack(() => cancel.focus());
          }}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            props.onCloseAutoFocus();
          }}
        >
          <form onSubmit={props.onSubmit} aria-busy={props.busy}>
            <Dialog.Title>{props.title}</Dialog.Title>
            <Dialog.Description class="empty-copy">{props.children}</Dialog.Description>
            {props.fields?.()}
            <p class="form-error" role="alert" hidden={!props.error}>
              {props.error}
            </p>
            <div class="dialog-actions">
              <Dialog.CloseButton ref={cancel} class="secondary-button" disabled={props.busy}>
                {dismiss}
              </Dialog.CloseButton>
              <Show when={props.confirmLabel}>
                <Button
                  class={props.danger ? 'secondary-button danger-text' : 'primary-button'}
                  type="submit"
                  disabled={props.busy || props.disabled}
                >
                  {props.busy ? props.busyLabel : props.confirmLabel}
                </Button>
              </Show>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
