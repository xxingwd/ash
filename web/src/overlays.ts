import { createSignal } from 'solid-js';
import type { ArchiveBatch } from './actions';

export type DrawerName = 'projects' | 'agents';
export const [drawer, setDrawer] = createSignal<DrawerName | null>(null);
type SessionDialogTarget = {
  id: string;
  title: string;
  returnFocus: HTMLElement | null;
};
export const [renameSessionTarget, setRenameSessionTarget] = createSignal<SessionDialogTarget | null>(null);
export const [deleteSessionTarget, setDeleteSessionTarget] = createSignal<SessionDialogTarget | null>(null);
export const [archiveBatchTarget, setArchiveBatchTarget] = createSignal<{
  batch: ArchiveBatch;
  title: string;
  returnFocus: HTMLElement | null;
  projectFocus: HTMLElement | undefined;
} | null>(null);
export const [projectDialogOpen, setProjectDialogOpen] = createSignal(false);
export type SettingsTab =
  | 'appearance'
  | 'notifications'
  | 'shortcuts'
  | 'models'
  | 'profiles'
  | 'extensions'
  | 'archived';
export const [settingsOpen, setSettingsOpen] = createSignal(false);
export const [settingsTab, setSettingsTab] = createSignal<SettingsTab>('appearance');
export const [commandPaletteOpen, setCommandPaletteOpen] = createSignal(false);
export const [imagePreviewOpen, setImagePreviewOpen] = createSignal(false);
export function openSettings(tab: SettingsTab = 'appearance') {
  closeDrawer(false);
  setSettingsTab(tab);
  setSettingsOpen(true);
}
let commandOrigin: HTMLElement | null = null;
export function takeCommandOrigin() {
  const origin = commandOrigin;
  commandOrigin = null;
  return origin;
}
export function openCommandPalette(origin?: HTMLElement | null) {
  const active = document.activeElement;
  commandOrigin = origin ?? (active instanceof HTMLElement && active !== document.body ? active : null);
  closeDrawer(false);
  setCommandPaletteOpen(true);
}
export function modalOpen() {
  return (
    projectDialogOpen() ||
    settingsOpen() ||
    commandPaletteOpen() ||
    imagePreviewOpen() ||
    !!renameSessionTarget() ||
    !!deleteSessionTarget() ||
    !!archiveBatchTarget()
  );
}
export const [notice, setNotice] = createSignal('');
let restoreDrawerFocus = true;
export function closeDrawer(restoreFocus = true) {
  restoreDrawerFocus = restoreFocus;
  setDrawer(null);
}
export function shouldRestoreDrawerFocus() {
  return restoreDrawerFocus;
}
export function openDrawer(name: DrawerName) {
  restoreDrawerFocus = true;
  setDrawer(drawer() === name ? null : name);
}
export function openProjectDialog() {
  setProjectDialogOpen(true);
}

let primaryInput: HTMLTextAreaElement | null = null;

/** The primary composer registers its own field. Callers do not search the document. */
export function bindPrimaryInput(input: HTMLTextAreaElement) {
  primaryInput = input;
  return () => {
    if (primaryInput === input) primaryInput = null;
  };
}

export function focusPrimaryInput(options?: FocusOptions) {
  primaryInput?.focus(options);
}

export function restoreOverlayFocus(previous: HTMLElement | null) {
  if (modalOpen()) return;
  const candidates = [
    previous,
    drawer() ? document.querySelector<HTMLElement>('.drawer-panel [data-close-drawer]') : null,
    primaryInput,
    document.getElementById('show-settings'),
    document.getElementById('toggle-projects'),
  ];
  const target = candidates.find(
    (element) =>
      element?.isConnected &&
      element.checkVisibility() &&
      !element.closest('[inert]') &&
      !element.hasAttribute('disabled'),
  );
  target?.focus({ preventScroll: true });
}
