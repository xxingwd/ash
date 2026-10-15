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

export const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
export const primaryKey = isMac ? '⌘' : 'Ctrl';
export function installWorkspaceShortcuts(hasProject: () => boolean) {
  function keydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || event.repeat) return;
    const primary = isMac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
    if (
      primary &&
      !event.altKey &&
      !event.shiftKey &&
      event.key.toLowerCase() === 'k' &&
      (!modalOpen() || commandPaletteOpen())
    ) {
      event.preventDefault();
      event.stopPropagation();
      if (commandPaletteOpen()) setCommandPaletteOpen(false);
      else {
        closeContextMenu(false);
        openCommandPalette();
      }
      return;
    }
    if (modalOpen() || isMenuOpen()) return;
    let command: (() => void) | undefined;
    if (primary && event.key === ',' && !event.altKey && !event.shiftKey) command = () => openSettings();
    else if (primary && event.key.toLowerCase() === 'b' && !event.shiftKey)
      command = () => toggleSide(event.altKey ? 'right' : 'left');
    else if (drawer()) return;
    else if (
      hasProject() &&
      event.ctrlKey &&
      !event.metaKey &&
      !event.altKey &&
      (event.code === 'Backquote' || event.key === '`')
    )
      command = event.shiftKey ? newTerminal : toggleTerminal;
    else if (hasProject() && primary && event.key.toLowerCase() === 'j' && !event.altKey && !event.shiftKey)
      command = toggleTerminal;
    else if (
      hasProject() &&
      event.ctrlKey &&
      event.altKey &&
      !event.metaKey &&
      !event.shiftKey &&
      event.key.toLowerCase() === 't'
    )
      command = newTerminal;
    if (!command) return;
    event.preventDefault();
    event.stopPropagation();
    command();
  }
  // Capture before xterm so panel shortcuts never become shell input; Ctrl+C remains untouched.
  window.addEventListener('keydown', keydown, true);
  return () => window.removeEventListener('keydown', keydown, true);
}
