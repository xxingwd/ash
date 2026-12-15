import { FileField } from '@kobalte/core/file-field';
import { TextField } from '@kobalte/core/text-field';
import { Show, type JSX } from 'solid-js';
import { submitComposerOnEnter, type ComposerAttachment } from '../composer-input';
import { createDelayedLoading } from '../delayed-loading';
import { ComposerAttachments } from './composer-attachments';
import { FilePickerControls } from './file-picker-controls';
import { Icon, Spinner } from './icon';
import { IconButton } from './icon-button';

type ComposerFormProps = {
  ids?: { form: string; input: string; send: string };
  formRef?: (node: HTMLFormElement) => void;
  inputRef?: (node: HTMLTextAreaElement) => void;
  hidden?: boolean;
  phase?: 'idle' | 'running' | 'cancelling';
  busy: boolean;
  text: string;
  disabled?: boolean;
  readOnly?: boolean;
  onChange: (text: string) => void;
  inputNotice?: JSX.Element;
  attachments: {
    scope: unknown;
    items: readonly ComposerAttachment[];
    disabled: boolean;
    onRemove: (attachment: ComposerAttachment) => void;
  };
  picker: {
    label?: string;
    accept?: string[];
    maxFiles: number;
    disabled: boolean;
    onFiles: (files: File[]) => void;
  };
  controls?: JSX.Element;
  primary: { label: string; disabled: boolean; working?: boolean };
  stop?: { primary: boolean; disabled: boolean; onClick: () => void };
  onSubmit: (event: SubmitEvent) => void;
};

/** Owns the composer DOM and interactions; callers own draft and request state. */
export function ComposerForm(props: ComposerFormProps) {
  const stopPrimary = () => props.stop?.primary ?? false;
  const visibleWorking = createDelayedLoading(() => !!props.primary.working);
  return (
    <form
      ref={props.formRef}
      class="composer"
      classList={{ hidden: props.hidden }}
      id={props.ids?.form}
      data-phase={props.phase}
      aria-busy={props.busy}
      onPaste={(event) => {
        const files = Array.from(event.clipboardData?.files ?? []);
        if (files.length) {
          event.preventDefault();
          props.picker.onFiles(files);
        }
      }}
      onDragOver={(event) => {
        if (event.dataTransfer?.types.includes('Files')) event.preventDefault();
      }}
      onDrop={(event) => {
        event.preventDefault();
        props.picker.onFiles(Array.from(event.dataTransfer?.files ?? []));
      }}
      onSubmit={(event) => props.onSubmit(event)}
    >
      <TextField
        value={props.text}
        disabled={props.disabled}
        readOnly={props.readOnly}
        onChange={props.onChange}
      >
        <TextField.Label class="sr-only" for={props.ids?.input}>
          向 Ash 发送消息
        </TextField.Label>
        <TextField.TextArea
          ref={props.inputRef}
          onKeyDown={submitComposerOnEnter}
          id={props.ids?.input}
          placeholder="向 Ash 发送消息…"
          rows="1"
        />
        <TextField.Description class="sr-only">Enter 发送，Shift + Enter 换行。</TextField.Description>
      </TextField>
      {props.inputNotice}
      <ComposerAttachments
        scope={props.attachments.scope}
        items={props.attachments.items}
        disabled={props.attachments.disabled}
        onRemove={(attachment) => props.attachments.onRemove(attachment)}
      />
      <div class="composer-footer">
        <div class="composer-controls">
          <FileField
            multiple
            maxFiles={props.picker.maxFiles}
            accept={props.picker.accept}
            disabled={props.picker.disabled}
            onFileAccept={(files) => props.picker.onFiles(files)}
          >
            <FilePickerControls label={props.picker.label} />
          </FileField>
          {props.controls}
        </div>
        <div class="composer-actions">
          <Show when={props.stop && !stopPrimary()}>
            <IconButton
              type="button"
              class="icon-button composer-stop"
              aria-label="停止执行"
              tooltip="停止执行"
              disabled={props.stop?.disabled}
              onClick={() => props.stop?.onClick()}
            >
              <Icon name="stop" />
            </IconButton>
          </Show>
          <IconButton
            id={props.ids?.send}
            onClick={(event) => {
              if (stopPrimary()) {
                event.preventDefault();
                props.stop?.onClick();
              }
            }}
            class="send-button"
            classList={{ 'is-stop': stopPrimary() }}
            type={stopPrimary() ? 'button' : 'submit'}
            data-action={stopPrimary() ? 'stop' : 'send'}
            tooltip={stopPrimary() ? props.primary.label : `${props.primary.label} · Enter`}
            aria-label={props.primary.label}
            disabled={props.primary.disabled}
          >
            <Show
              when={visibleWorking() || (stopPrimary() && !props.primary.working)}
              fallback={<Icon name={stopPrimary() ? 'stop' : 'send'} />}
            >
              <Spinner />
            </Show>
          </IconButton>
        </div>
      </div>
    </form>
  );
}
