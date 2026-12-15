import { createMemo, For, onCleanup, Show } from 'solid-js';
import type { ComposerAttachment } from '../composer-input';
import { createListMotion } from '../list-motion';
import { FileIcon } from './file-icon';
import { Icon } from './icon';
import { IconButton } from './icon-button';

/** Attachments keep their keyed nodes while entering or settling into a removed item's gap. */
export function ComposerAttachments(props: {
  scope: unknown;
  items: readonly ComposerAttachment[];
  disabled: boolean;
  onRemove: (attachment: ComposerAttachment) => void;
}) {
  let list: HTMLDivElement | undefined;
  const keys = new WeakMap<HTMLElement, ComposerAttachment>();
  const motion = createListMotion(
    () => list,
    (node) => keys.get(node)!,
  );
  onCleanup(() => motion.dispose());
  const items = createMemo(() => {
    const items = [...props.items];
    motion.beforeUpdate(props.scope, items);
    return items;
  });
  return (
    <Show when={items().length}>
      <div
        ref={(node) => {
          list = node;
          onCleanup(motion.bind(node));
        }}
        class="composer-attachments"
      >
        <For each={items()}>
          {(attachment) => (
            <div
              ref={(node) => keys.set(node, attachment)}
              class={attachment.kind === 'image' ? 'composer-image' : 'composer-file'}
            >
              {attachment.kind === 'image' ? (
                <img src={`data:${attachment.media_type};base64,${attachment.data}`} alt="待发送图片" />
              ) : (
                <>
                  <FileIcon path={attachment.name} />
                  <span title={attachment.name}>{attachment.name}</span>
                </>
              )}
              <IconButton
                type="button"
                class="icon-button"
                aria-label={attachment.kind === 'image' ? '移除图片' : `移除 ${attachment.name}`}
                disabled={props.disabled}
                onClick={() => props.onRemove(attachment)}
              >
                <Icon name="close" />
              </IconButton>
            </div>
          )}
        </For>
      </div>
    </Show>
  );
}
