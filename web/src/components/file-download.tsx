import { ContextMenu } from '@kobalte/core/context-menu';
import { Download } from 'lucide-solid';
import type { JSX } from 'solid-js';
import { fileUrl } from '../workspace-api';
import { MenuTrigger } from './context-menu';
import { Tooltip, TooltipTrigger } from './tooltip';

/** Native anchor: the browser owns streaming, cancellation and the destination file. */
export function FileDownload(props: {
  directory: string;
  path: string;
  ref?: (link: HTMLAnchorElement) => void;
}) {
  return (
    <Tooltip content="下载文件">
      <TooltipTrigger
        as="a"
        ref={props.ref}
        class="icon-button"
        href={fileUrl(props.directory, props.path, true)}
        download
        aria-label={`下载 ${props.path.split('/').at(-1)}`}
        onPointerDown={(event: PointerEvent) => {
          // Pointer downloads do not steal focus or collapse an existing text selection.
          if (event.button === 0) event.preventDefault();
        }}
        onClick={(event: MouseEvent) => event.stopPropagation()}
      >
        <Download aria-hidden="true" />
      </TooltipTrigger>
    </Tooltip>
  );
}

export function FileDownloadMenu(props: { children: JSX.Element; download: () => void; class?: string }) {
  let trigger!: HTMLDivElement;
  const focus = { restore: true };
  const focusTarget = () => trigger.querySelector<HTMLElement>('[role="treeitem"]');
  return (
    <ContextMenu modal={false} placement="right-start" flip slide shift={8} gutter={2}>
      <MenuTrigger
        class={props.class}
        focus={focus}
        focusTarget={focusTarget}
        ref={(element) => {
          trigger = element;
        }}
      >
        {props.children}
      </MenuTrigger>
      <ContextMenu.Portal mount={trigger?.closest<HTMLElement>('[role="dialog"]') ?? undefined}>
        <ContextMenu.Content
          class="context-menu"
          aria-label="文件操作"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            if (focus.restore) focusTarget()?.focus({ preventScroll: true });
          }}
        >
          <ContextMenu.Item
            as="button"
            type="button"
            onSelect={() => {
              // Let Kobalte close first: the retained row trigger suppresses the compatibility
              // click following a touch hold while its menu is open. Keep native user activation.
              queueMicrotask(props.download);
            }}
          >
            下载文件
          </ContextMenu.Item>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu>
  );
}
