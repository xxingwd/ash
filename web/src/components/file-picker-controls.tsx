import { FileField } from '@kobalte/core/file-field';
import { useContext } from 'solid-js';
import { Icon } from './icon';
import { IconButton } from './icon-button';

export function FilePickerControls(props: { label?: string }) {
  const context = useContext(FileField.Context);
  return (
    <>
      <FileField.HiddenInput
        tabIndex={-1}
        onChange={(event) => {
          const input = event.currentTarget;
          // Kobalte processes the change after this handler; release its File cache afterwards.
          queueMicrotask(() => {
            input.value = '';
            for (const file of Array.from(context?.acceptedFiles ?? [])) context?.removeFile(file);
          });
        }}
      />
      <FileField.Trigger
        as={IconButton}
        class="icon-button"
        type="button"
        aria-label={props.label ?? '添加文件'}
        tooltip={props.label ?? '添加文件'}
      >
        <Icon name="attach" />
      </FileField.Trigger>
    </>
  );
}
