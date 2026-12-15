import {
  modalOpen,
  commandPaletteOpen,
  setCommandPaletteOpen,
  openCommandPalette,
  openSettings,
  drawer,
} from './overlays';
import { toggleSide } from './layout';
import { toggleTerminal, newTerminal } from './terminal-state';
import { isMenuOpen, closeContextMenu } from './components/context-menu';
import { registerShortcut, shortcuts, type ShortcutScope } from './shortcuts';

function shortcutScope(target: EventTarget | null): ShortcutScope {
  const scope =
    target instanceof Element
      ? target.closest('[data-shortcut-scope]')?.getAttribute('data-shortcut-scope')
      : undefined;
  return scope === 'workspace' || scope === 'conversation' || scope === 'terminal' ? scope : 'global';
}

export function installWorkspaceShortcuts(hasProject: () => boolean, hasWorkspace = () => true) {
  const terminalEnabled = () => hasProject() && !drawer();
  const dispose = [
    registerShortcut({
      command: 'commandPalette',
      scope: 'global',
      run: () => {
        if (commandPaletteOpen()) setCommandPaletteOpen(false);
        else openCommandPalette(closeContextMenu(false));
      },
    }),
    registerShortcut({ command: 'settings', scope: 'global', run: () => openSettings() }),
    registerShortcut({ command: 'toggleNavigation', scope: 'global', run: () => toggleSide('left') }),
    registerShortcut({
      command: 'toggleWorkspace',
      scope: 'global',
      enabled: hasWorkspace,
      run: () => toggleSide('right'),
    }),
    registerShortcut({
      command: 'toggleTerminal',
      scope: 'global',
      enabled: terminalEnabled,
      run: toggleTerminal,
    }),
    registerShortcut({ command: 'newTerminal', scope: 'global', enabled: terminalEnabled, run: newTerminal }),
  ];
  function keydown(event: KeyboardEvent) {
    const command = shortcuts.match(event);
    if (!command) return;
    // Command search can dismiss itself or open over a menu; other overlays own their keys.
    if (command === 'commandPalette') {
      if (modalOpen() && !commandPaletteOpen()) return;
    } else if (modalOpen() || isMenuOpen()) return;
    if (!shortcuts.run(command, shortcutScope(event.target))) return;
    event.preventDefault();
    event.stopPropagation();
  }
  // Capture before xterm so application shortcuts never become shell input.
  window.addEventListener('keydown', keydown, true);
  return () => {
    window.removeEventListener('keydown', keydown, true);
    dispose.forEach((release) => release());
  };
}
