/** Cover smaller than this is browser chrome, not the software keyboard. */
export const KEYBOARD_COVER = 150;

export function keyboardFrame(input: {
  full: number;
  height: number;
  offset: number;
  editing: boolean;
  wasOpen: boolean;
}): { open: false } | { open: true; height: number; offset: number } {
  const covered = input.full - input.height - input.offset;
  // Focus can leave the field before the keyboard finishes closing. Keep the visible
  // frame until the viewport recovers so a pressed action cannot move before release.
  if ((!input.editing && !input.wasOpen) || covered <= KEYBOARD_COVER) return { open: false };
  return { open: true, height: input.height, offset: input.offset };
}

function editingField() {
  const active = document.activeElement;
  return active instanceof HTMLElement && active.matches('input, textarea, [contenteditable]');
}

/** Pin the shell to the visible area so the composer sits on the keyboard, not above a leftover inset. */
export function installViewportSync() {
  const root = document.documentElement;
  let full = window.innerHeight;
  let wasOpen = false;
  const sync = () => {
    const viewport = window.visualViewport;
    const height = viewport?.height ?? window.innerHeight;
    const offset = viewport?.offsetTop ?? 0;
    const editing = editingField();
    if (!editing && !wasOpen) full = Math.max(window.innerHeight, height + offset);
    const frame = keyboardFrame({ full, height, offset, editing, wasOpen });
    wasOpen = frame.open;
    if (frame.open) {
      root.style.setProperty('--app-height', `${Math.round(frame.height)}px`);
      root.style.setProperty('--app-offset', `${Math.round(frame.offset)}px`);
      root.dataset.keyboard = '';
    } else {
      root.style.removeProperty('--app-height');
      root.style.removeProperty('--app-offset');
      delete root.dataset.keyboard;
      if (height + offset > full) full = height + offset;
    }
  };
  const reset = () => {
    full = window.visualViewport?.height ?? window.innerHeight;
    sync();
  };
  sync();
  window.visualViewport?.addEventListener('resize', sync);
  window.visualViewport?.addEventListener('scroll', sync);
  window.addEventListener('resize', sync);
  window.addEventListener('focusin', sync);
  window.addEventListener('focusout', sync);
  screen.orientation?.addEventListener('change', reset);
  return () => {
    window.visualViewport?.removeEventListener('resize', sync);
    window.visualViewport?.removeEventListener('scroll', sync);
    window.removeEventListener('resize', sync);
    window.removeEventListener('focusin', sync);
    window.removeEventListener('focusout', sync);
    screen.orientation?.removeEventListener('change', reset);
  };
}
