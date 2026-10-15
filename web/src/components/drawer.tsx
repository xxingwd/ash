import { children, onCleanup, onMount, Show, type JSX } from 'solid-js';
import { Dialog } from '@kobalte/core/dialog';
import { drawer, closeDrawer, shouldRestoreDrawerFocus, type DrawerName } from '../overlays';

export function Drawer(props: { name: DrawerName; class: string; label: string; children: JSX.Element }) {
  // Resolve once: moving between the desktop rail and modal preserves keyed rows and tabs.
  const content = children(() => props.children);
  const open = () => drawer() === props.name;
  onMount(() => {
    const resize = () => {
      if (open() && innerWidth > (props.name === 'projects' ? 700 : 1050)) closeDrawer();
    };
    window.addEventListener('resize', resize);
    onCleanup(() => window.removeEventListener('resize', resize));
  });
  return (
    <Show
      when={open()}
      fallback={
        <aside class={props.class} aria-label={props.label}>
          {content()}
        </aside>
      }
    >
      <Dialog
        open
        onOpenChange={(value) => {
          if (!value) closeDrawer();
        }}
      >
        <Dialog.Portal>
          <Dialog.Overlay id="drawer-backdrop" class="drawer-backdrop" />
          <Dialog.Content
            as="aside"
            class={`${props.class} drawer-panel drawer-${props.name}`}
            aria-label={props.label}
            aria-modal="true"
            onOpenAutoFocus={(event) => {
              event.preventDefault();
              document
                .querySelector<HTMLElement>('.drawer-panel [data-close-drawer]')
                ?.focus({ preventScroll: true });
            }}
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              if (shouldRestoreDrawerFocus())
                document.getElementById(`toggle-${props.name}`)?.focus({ preventScroll: true });
            }}
          >
            {content()}
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog>
    </Show>
  );
}
