import { batch, createSignal } from 'solid-js';
import { focusPrimaryInput } from './overlays';

export type TerminalTab = { id: string; title: string };
export const [terminalTabs, setTerminalTabs] = createSignal<TerminalTab[]>([]);
export const [activeTerminal, setActiveTerminal] = createSignal('');
export const [terminalOpen, setTerminalOpen] = createSignal(false);
export const [terminalFocus, setTerminalFocus] = createSignal(0);
let nextId = 0;
function savedHeight() {
  try {
    return Number(localStorage.getItem('ash:terminal-height')) || 280;
  } catch {
    return 280;
  }
}
export const [terminalHeight, setTerminalHeight] = createSignal(savedHeight());
export function resizeTerminal(value: number, available: number) {
  setTerminalHeight(Math.max(120, Math.min(value, Math.max(120, available - 240))));
}
export function saveTerminalHeight() {
  try {
    localStorage.setItem('ash:terminal-height', String(terminalHeight()));
  } catch {
    /* Storage may be disabled. */
  }
}
export function newTerminal() {
  const number = ++nextId,
    tab = { id: `terminal:${number}`, title: `终端 ${number}` };
  setTerminalTabs((tabs) => [...tabs, tab]);
  setActiveTerminal(tab.id);
  setTerminalOpen(true);
  focusTerminal();
}
export function focusTerminal() {
  setTerminalFocus((value) => value + 1);
}
export function selectTerminal(id: string) {
  setActiveTerminal(id);
  focusTerminal();
}
export function hideTerminal() {
  setTerminalOpen(false);
  focusPrimaryInput({ preventScroll: true });
}
export function toggleTerminal() {
  if (terminalOpen()) hideTerminal();
  else {
    if (!terminalTabs().length) newTerminal();
    else {
      setTerminalOpen(true);
      focusTerminal();
    }
  }
}
export function closeTerminal(id: string) {
  const tabs = terminalTabs(),
    index = tabs.findIndex((tab) => tab.id === id);
  if (index < 0) return;
  const restoreFocus = !!document.activeElement?.closest('.terminal-dock');
  const remaining = tabs.filter((tab) => tab.id !== id);
  batch(() => {
    if (activeTerminal() === id && !restoreFocus) setTerminalFocus(0);
    setTerminalTabs(remaining);
    if (activeTerminal() === id) {
      setActiveTerminal(tabs[index + 1]?.id ?? tabs[index - 1]?.id ?? '');
      if (restoreFocus) focusTerminal();
    }
    if (!remaining.length) {
      if (restoreFocus) hideTerminal();
      else setTerminalOpen(false);
    }
  });
}
export function resetTerminals() {
  setTerminalTabs([]);
  setActiveTerminal('');
  setTerminalOpen(false);
  nextId = 0;
}
