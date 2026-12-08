import * as AlertDialog from '@kobalte/core/alert-dialog';
import { Button } from '@kobalte/core/button';
import { untrack, type JSX } from 'solid-js';

interface ConfirmDialogProps {
  id?: string;
  open: boolean;
  busy: boolean;
  disabled?: boolean;
  error: string;
  title: string;
  children: JSX.Element;
  confirmLabel: string;
  busyLabel: string;
  danger?: boolean;
  onClose: () => void;
  onCloseAutoFocus: () => void;
  onSubmit: JSX.EventHandlerUnion<HTMLFormElement, SubmitEvent>;
}

export function ConfirmDialog(props: ConfirmDialogProps) {
  let cancel!: HTMLButtonElement;
  return (
    <AlertDialog.Root
      open={props.open}
      onOpenChange={(open) => {
        if (!open && !props.busy) props.onClose();
      }}
      translations={{ dismiss: '取消' }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay class="dialog-overlay" />
        <AlertDialog.Content
          id={props.id}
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
            <AlertDialog.Title>{props.title}</AlertDialog.Title>
            <AlertDialog.Description class="empty-copy">{props.children}</AlertDialog.Description>
            <p class="form-error" role="alert" hidden={!props.error}>
              {props.error}
            </p>
            <div class="dialog-actions">
              <AlertDialog.CloseButton ref={cancel} class="secondary-button" disabled={props.busy}>
                取消
              </AlertDialog.CloseButton>
              <Button
                class={props.danger ? 'secondary-button danger-text' : 'primary-button'}
                type="submit"
                disabled={props.busy || props.disabled}
              >
                {props.busy ? props.busyLabel : props.confirmLabel}
              </Button>
            </div>
          </form>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
